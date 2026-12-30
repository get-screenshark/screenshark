//! Apps' playback streams in the PipeWire graph: which apps are playing, and a sink of our own
//! that the chosen apps' streams are linked into as they come and go. Recording its monitor
//! hears those apps and nothing else, never this app's own sounds (which the default output's
//! monitor would include), and no microphone if the apps go away.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use pipewire as pw;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;

use crate::audio::AudioApp;

/// Who plays a stream, from its node's or its client's properties.
#[derive(Debug, Clone, Default)]
struct Owner {
    pid: Option<u32>,
    /// The program, which stays the same from run to run (names can be translated).
    binary: Option<String>,
    name: Option<String>,
}

impl Owner {
    fn read(props: &DictRef) -> Self {
        let text = |key: &str| props.get(key).filter(|v| !v.is_empty()).map(str::to_string);
        Self {
            pid: props
                .get(*pw::keys::APP_PROCESS_ID)
                .and_then(|p| p.parse().ok()),
            binary: text(*pw::keys::APP_PROCESS_BINARY),
            name: text(*pw::keys::APP_NAME),
        }
    }

    /// The node's details, with what it lacks from its client's (native clients put the
    /// process on the client only).
    fn or(self, client: &Owner) -> Owner {
        Owner {
            pid: self.pid.or(client.pid),
            binary: self.binary.or_else(|| client.binary.clone()),
            name: self.name.or_else(|| client.name.clone()),
        }
    }

    /// What it's chosen by ([`AudioApp::id`]): its program, or else its name.
    fn key(&self) -> Option<&str> {
        self.binary.as_deref().or(self.name.as_deref())
    }

    /// Whether it's the app chosen as `key`, by program or name, ignoring case.
    fn is(&self, key: &str) -> bool {
        let key = key.to_lowercase();
        [&self.binary, &self.name]
            .into_iter()
            .flatten()
            .any(|v| v.to_lowercase() == key)
    }
}

struct Client {
    /// The process on the other end of its connection, as PipeWire saw it.
    pid: Option<u32>,
    /// `None` until PipeWire sends the client's details.
    owner: Option<Owner>,
    _proxy: pw::client::Client,
    _listener: pw::client::ClientListener,
}

/// An app's playback stream.
struct Stream {
    client: Option<u32>,
    /// `None` until PipeWire sends the node's details.
    owner: Option<Owner>,
    /// A loopback's or filter's output, replaying streams that are linked themselves.
    replays: bool,
    _proxy: pw::node::Node,
    _listener: pw::node::NodeListener,
}

/// An audio port (monitors left out).
struct Port {
    node: u32,
    channel: String,
    output: bool,
}

/// Our sink (by name until it shows up) and the links into it.
struct Target {
    name: String,
    id: Option<u32>,
    /// The apps to link, by [`AudioApp::id`]; `None` for every app but this one.
    apps: Option<Vec<String>>,
    /// By (app's output port, sink's input port); dropping one unlinks it.
    links: HashMap<(u32, u32), pw::link::Link>,
}

/// What the registry says about apps' streams, kept up to date by [`watch`].
struct Graph {
    core: pw::core::CoreRc,
    registry: pw::registry::RegistryRc,
    clients: HashMap<u32, Client>,
    streams: HashMap<u32, Stream>,
    ports: HashMap<u32, Port>,
    target: Option<Target>,
}

impl Graph {
    fn new(core: &pw::core::CoreRc, target: Option<Target>) -> Result<Self, pw::Error> {
        Ok(Self {
            core: core.clone(),
            registry: core.get_registry_rc()?,
            clients: HashMap::new(),
            streams: HashMap::new(),
            ports: HashMap::new(),
            target,
        })
    }

    /// The app playing a stream, once PipeWire has said; `None` until then, for this app's own
    /// sounds, and for loopbacks and filters.
    fn app(&self, node: u32) -> Option<Owner> {
        let stream = self.streams.get(&node).filter(|s| !s.replays)?;
        let client = stream.client.and_then(|c| self.clients.get(&c));
        let owner = match client {
            Some(c) => stream.owner.clone()?.or(c.owner.as_ref()?),
            None => stream.owner.clone()?,
        };
        let me = Some(std::process::id());
        (owner.pid != me && client.and_then(|c| c.pid) != me).then_some(owner)
    }

    /// Links a stream's ports into our sink's, channel by channel, if it's one we want (and
    /// isn't linked yet).
    fn link(&mut self, node: u32) {
        let Some(target) = &self.target else { return };
        let Some(sink) = target.id else { return };
        let Some(app) = self.app(node) else { return };
        if !target
            .apps
            .as_ref()
            .is_none_or(|apps| apps.iter().any(|a| app.is(a)))
        {
            return;
        }
        let ports = |n: u32, output: bool| {
            self.ports
                .iter()
                .filter(move |(_, p)| p.node == n && p.output == output)
        };
        let mut pairs = Vec::new();
        for (&out, from) in ports(node, true) {
            for (&input, to) in ports(sink, false) {
                if feeds(&from.channel, &to.channel) && !target.links.contains_key(&(out, input)) {
                    pairs.push((out, input));
                }
            }
        }
        for (out, input) in pairs {
            let props = pw::properties::properties! {
                *pw::keys::LINK_OUTPUT_NODE => node.to_string(),
                *pw::keys::LINK_OUTPUT_PORT => out.to_string(),
                *pw::keys::LINK_INPUT_NODE => sink.to_string(),
                *pw::keys::LINK_INPUT_PORT => input.to_string(),
                // Gone with us, even if we crash.
                *pw::keys::OBJECT_LINGER => "false",
            };
            if let (Ok(link), Some(target)) = (
                self.core
                    .create_object::<pw::link::Link>("link-factory", &props),
                &mut self.target,
            ) {
                target.links.insert((out, input), link);
            }
        }
    }

    fn link_all(&mut self) {
        let nodes: Vec<u32> = self.streams.keys().copied().collect();
        for node in nodes {
            self.link(node);
        }
    }

    fn remove(&mut self, id: u32) {
        self.clients.remove(&id);
        self.streams.remove(&id);
        self.ports.remove(&id);
        if let Some(t) = &mut self.target {
            if t.id == Some(id) {
                t.id = None;
            }
            // PipeWire removed the link with the port; this drops our proxy.
            t.links.retain(|&(out, input), _| out != id && input != id);
        }
    }
}

/// Whether an app's channel goes into a channel of our sink: the same one, or every one from
/// or into mono.
fn feeds(from: &str, to: &str) -> bool {
    from == to || from == "MONO" || to == "MONO"
}

/// Follows the registry into `graph` (and links what it should) until dropped.
fn watch(graph: &Rc<RefCell<Graph>>) -> pw::registry::Listener {
    let (added, removed) = (Rc::downgrade(graph), Rc::downgrade(graph));
    let registry = graph.borrow().registry.clone();
    registry
        .add_listener_local()
        .global(move |global| {
            if let Some(graph) = added.upgrade() {
                add(&graph, global);
            }
        })
        .global_remove(move |id| {
            if let Some(graph) = removed.upgrade() {
                graph.borrow_mut().remove(id);
            }
        })
        .register()
}

fn add(graph: &Rc<RefCell<Graph>>, global: &pw::registry::GlobalObject<&DictRef>) {
    let Some(props) = global.props else { return };
    let id = global.id;
    let number = |key: &str| props.get(key).and_then(|v| v.parse::<u32>().ok());
    let mut g = graph.borrow_mut();
    match global.type_ {
        // Native clients name their process only here.
        ObjectType::Client => {
            let Ok(proxy) = g.registry.bind::<pw::client::Client, _>(global) else {
                return;
            };
            let weak = Rc::downgrade(graph);
            let listener = proxy
                .add_listener_local()
                .info(move |info| {
                    let Some(props) = info.props() else { return };
                    let Some(graph) = weak.upgrade() else { return };
                    if !info
                        .change_mask()
                        .contains(pw::client::ClientChangeMask::PROPS)
                    {
                        return;
                    }
                    let mut g = graph.borrow_mut();
                    if let Some(c) = g.clients.get_mut(&id) {
                        c.owner = Some(Owner::read(props));
                    }
                    let nodes: Vec<u32> = g
                        .streams
                        .iter()
                        .filter(|(_, s)| s.client == Some(id))
                        .map(|(n, _)| *n)
                        .collect();
                    for node in nodes {
                        g.link(node);
                    }
                })
                .register();
            g.clients.insert(
                id,
                Client {
                    pid: number(*pw::keys::SEC_PID),
                    owner: None,
                    _proxy: proxy,
                    _listener: listener,
                },
            );
        }
        ObjectType::Node => {
            let name = props.get(*pw::keys::NODE_NAME);
            if let Some(t) = &mut g.target
                && name == Some(t.name.as_str())
            {
                t.id = Some(id);
                g.link_all();
                return;
            }
            if props.get(*pw::keys::MEDIA_CLASS) != Some("Stream/Output/Audio") {
                return;
            }
            // The registry has the app's name but not its process.
            let Ok(proxy) = g.registry.bind::<pw::node::Node, _>(global) else {
                return;
            };
            let weak = Rc::downgrade(graph);
            let listener = proxy
                .add_listener_local()
                .info(move |info| {
                    let Some(props) = info.props() else { return };
                    let Some(graph) = weak.upgrade() else { return };
                    if !info.change_mask().contains(pw::node::NodeChangeMask::PROPS) {
                        return;
                    }
                    let mut g = graph.borrow_mut();
                    if let Some(s) = g.streams.get_mut(&id) {
                        s.owner = Some(Owner::read(props));
                        s.replays = props.get("node.link-group").is_some();
                    }
                    g.link(id);
                })
                .register();
            g.streams.insert(
                id,
                Stream {
                    client: number(*pw::keys::CLIENT_ID),
                    owner: None,
                    replays: false,
                    _proxy: proxy,
                    _listener: listener,
                },
            );
        }
        ObjectType::Port => {
            if props.get(*pw::keys::PORT_MONITOR) == Some("true") {
                return;
            }
            let (Some(node), Some(channel)) = (
                number(*pw::keys::NODE_ID),
                props.get(*pw::keys::AUDIO_CHANNEL),
            ) else {
                return;
            };
            let output = props.get(*pw::keys::PORT_DIRECTION) == Some("out");
            g.ports.insert(
                id,
                Port {
                    node,
                    channel: channel.to_string(),
                    output,
                },
            );
            if g.target.as_ref().is_some_and(|t| t.id == Some(node)) {
                g.link_all();
            } else {
                g.link(node);
            }
        }
        _ => {}
    }
}

/// Runs `mainloop` until PipeWire has answered everything asked so far.
pub(crate) fn roundtrip(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
) -> Result<(), pw::Error> {
    let done = Rc::new(Cell::new(false));
    let pending = core.sync(0)?;
    let (done2, main2) = (done.clone(), mainloop.clone());
    let _listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                done2.set(true);
                main2.quit();
            }
        })
        .register();
    while !done.get() {
        mainloop.run();
    }
    Ok(())
}

/// Apps with a playback stream now, each once, this one left out.
pub(crate) fn apps() -> Result<Vec<AudioApp>, pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let graph = Rc::new(RefCell::new(Graph::new(&core, None)?));
    let _listener = watch(&graph);
    // The first answer ends the list of what's there; the second, the details asked for then.
    roundtrip(&mainloop, &core)?;
    roundtrip(&mainloop, &core)?;
    let g = graph.borrow();
    let mut apps: Vec<AudioApp> = g
        .streams
        .keys()
        .filter_map(|&node| g.app(node))
        .filter_map(|app| {
            let id = app.key()?.to_string();
            Some(AudioApp {
                name: app.name.unwrap_or_else(|| id.clone()),
                id,
            })
        })
        .collect();
    apps.sort_by_key(|a| a.id.to_lowercase());
    apps.dedup_by(|a, b| a.id.to_lowercase() == b.id.to_lowercase());
    apps.sort_by_key(|a| a.name.to_lowercase());
    Ok(apps)
}

/// A sink of our own that apps' playback streams are linked into while it lives; record its
/// monitor (by [`name`](Self::name)). Gone when dropped, or with our connection.
pub(crate) struct AppsSink {
    pub name: String,
    _listener: pw::registry::Listener,
    _graph: Rc<RefCell<Graph>>,
    _node: pw::node::Node,
}

impl AppsSink {
    /// Adds a sink `channels` wide and links into it the streams of `apps` (by
    /// [`AudioApp::id`]), or of every app but this one for `None`: those playing now and any
    /// that start later. Returns once the sink is in the graph.
    pub fn new(
        mainloop: &pw::main_loop::MainLoopRc,
        core: &pw::core::CoreRc,
        apps: Option<Vec<String>>,
        channels: u32,
    ) -> Result<Self, pw::Error> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "screenshark.system-audio.{}.{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let props = pw::properties::properties! {
            *pw::keys::FACTORY_NAME => "support.null-audio-sink",
            *pw::keys::NODE_NAME => name.as_str(),
            *pw::keys::NODE_DESCRIPTION => "ScreenShark system audio",
            // Not an output for the desktop's sound settings to offer, or to make the default.
            *pw::keys::MEDIA_CLASS => "Audio/Sink/Internal",
            *pw::keys::NODE_VIRTUAL => "true",
            // Gone with our connection, even if we crash.
            *pw::keys::OBJECT_LINGER => "false",
            "audio.position" => if channels == 1 { "MONO" } else { "FL,FR" },
            // A port per channel to link apps to, and monitor ports to record.
            "adapter.auto-port-config" => "{ mode = dsp monitor = true position = preserve }",
        };
        let node = core.create_object::<pw::node::Node>("adapter", &props)?;
        let graph = Rc::new(RefCell::new(Graph::new(
            core,
            Some(Target {
                name: name.clone(),
                id: None,
                apps,
                links: HashMap::new(),
            }),
        )?));
        let listener = watch(&graph);
        roundtrip(mainloop, core)?;
        Ok(Self {
            name,
            _listener: listener,
            _graph: graph,
            _node: node,
        })
    }
}
