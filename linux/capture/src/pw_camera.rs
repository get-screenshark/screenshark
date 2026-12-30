//! Cameras through PipeWire, beside the V4L2 ones: those only libcamera drives (MIPI cameras
//! such as Intel IPU6 laptops', whose V4L2 nodes give raw sensor data), and in a sandbox all
//! of them, through the camera portal. Frames come out as BGRA, like the V4L2 path's.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use ashpd::desktop::camera::{
    Camera as CameraPortal, CameraAccessOptions, OpenPipeWireRemoteOptions,
};
use screenshark_capture::now;
use screenshark_raster::Image;
use pipewire as pw;
use pw::spa;
use pw::spa::buffer::meta::{MetaHeader, MetaHeaderFlags, MetaVideoCrop};
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::VideoFormat;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use pw::spa::utils::dict::DictRef;
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

use crate::CaptureError;
use crate::camera::{CAMERA_FPS, Camera, decode_mjpeg, yuv, yuyv_to_bgra};

/// Ids of PipeWire cameras are this and the node's name (V4L2 ids are device paths).
pub(crate) const PREFIX: &str = "pipewire:";

/// How long listing waits for PipeWire (the app lists cameras on its UI thread at launch).
const LIST_TIMEOUT: Duration = Duration::from_secs(1);
/// How long to wait for the portal; the first time, the desktop may be asking the user.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a camera may take to agree on a format.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// The cameras PipeWire offers that `listed` (the V4L2 ones) doesn't already have.
pub(crate) fn cameras(listed: &[Camera]) -> Vec<Camera> {
    let devices: Vec<PathBuf> = listed
        .iter()
        .filter_map(|c| std::fs::canonicalize(&c.id).ok())
        .collect();
    let wanted = {
        let devices = devices.clone();
        move |props: &DictRef| !v4l2_path(props).is_some_and(|p| is_listed(&p, &devices))
    };
    list(wanted)
        .into_iter()
        // A V4L2 camera works best opened directly (MJPEG at full size). libcamera drives
        // USB cameras too, so the same one can also show up under its name.
        .filter(|n| match &n.device {
            Some(path) => !is_listed(path, &devices),
            None => !listed.iter().any(|c| c.name == n.title),
        })
        .filter(|n| best(&n.formats, u32::MAX).is_some())
        .map(|n| Camera {
            id: format!("{PREFIX}{}", n.name),
            name: n.title,
        })
        .fold(Vec::new(), |mut list: Vec<Camera>, c| {
            // Streaming targets a node by name, so one entry per name.
            if !list.iter().any(|l| l.id == c.id) {
                list.push(c);
            }
            list
        })
}

/// Whether `path` is one of `devices` (canonical paths).
fn is_listed(path: &Path, devices: &[PathBuf]) -> bool {
    std::fs::canonicalize(path).is_ok_and(|p| devices.contains(&p))
}

/// Camera nodes `wanted` accepts, from the first place that shows any.
fn list(wanted: impl Fn(&DictRef) -> bool + Clone + 'static) -> Vec<Node> {
    let run = || -> Result<Vec<Node>, pw::Error> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        for remote in remotes() {
            let Ok(core) = connect(&context, remote) else {
                continue;
            };
            let nodes = find(&mainloop, &core, wanted.clone())?;
            if !nodes.is_empty() {
                return Ok(nodes);
            }
        }
        Ok(Vec::new())
    };
    run().unwrap_or_default()
}

fn connect(
    context: &pw::context::ContextRc,
    remote: Option<OwnedFd>,
) -> Result<pw::core::CoreRc, pw::Error> {
    match remote {
        Some(fd) => context.connect_fd_rc(fd, None),
        None => context.connect_rc(None),
    }
}

/// Where to look for cameras, in order: the camera portal's PipeWire remote when we use it,
/// then PipeWire itself (in a sandbox that shows none, leaving the V4L2 cameras).
fn remotes() -> Vec<Option<OwnedFd>> {
    let portal = use_portal().then(portal_remote).flatten();
    portal.into_iter().map(Some).chain([None]).collect()
}

/// Whether to go through the camera portal. A sandbox has to. Outside one, PipeWire shows
/// every camera anyway, and the portal would ask the user ("Allow Apps to Use the Camera?")
/// on the first listing, for nothing. `OSC_CAMERA_PORTAL=1` forces it, `=0` skips it.
fn use_portal() -> bool {
    match std::env::var("OSC_CAMERA_PORTAL").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => ashpd::is_sandboxed(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Unasked,
    Asking,
    Granted,
    Denied,
}

/// The portal's answer, asked once per process: the desktop may ask the user, and asking
/// again while that's up would ask twice.
static ACCESS: (Mutex<Access>, Condvar) = (Mutex::new(Access::Unasked), Condvar::new());

/// A PipeWire connection that shows the cameras, from the camera portal once access is
/// granted. Each connection needs its own.
fn portal_remote() -> Option<OwnedFd> {
    let (state, answered) = &ACCESS;
    let mut access = state.lock().unwrap_or_else(PoisonError::into_inner);
    if *access == Access::Unasked {
        *access = Access::Asking;
        // ashpd shares one D-Bus connection across the process, and zbus ties it to tokio if a
        // tokio runtime is current when it's made (as in the app's `spawn_blocking`). The
        // recording thread has none and would panic on it, so ask from a thread of our own.
        std::thread::spawn(|| {
            let answer = pollster::block_on(async {
                let portal = CameraPortal::new().await?;
                // Without a camera, wait to ask until there is one.
                if !portal.is_present().await? {
                    return Ok(Access::Unasked);
                }
                let request = portal
                    .request_access(CameraAccessOptions::default())
                    .await?;
                request.response()?;
                Ok::<_, ashpd::Error>(Access::Granted)
            });
            let (state, answered) = &ACCESS;
            *state.lock().unwrap_or_else(PoisonError::into_inner) =
                answer.unwrap_or(Access::Denied);
            answered.notify_all();
        });
    }
    let (access, _) = answered
        .wait_timeout_while(access, PORTAL_TIMEOUT, |a| *a == Access::Asking)
        .unwrap_or_else(PoisonError::into_inner);
    if *access != Access::Granted {
        return None;
    }
    drop(access);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let fd = pollster::block_on(async {
            let portal = CameraPortal::new().await.ok()?;
            portal
                .open_pipe_wire_remote(OpenPipeWireRemoteOptions::default())
                .await
                .ok()
        });
        let _ = tx.send(fd);
    });
    rx.recv_timeout(PORTAL_TIMEOUT).ok().flatten()
}

/// A camera node and the formats it offers.
#[derive(Clone)]
struct Node {
    /// `node.name`, which stays the same across restarts.
    name: String,
    title: String,
    /// The V4L2 device behind it, if any.
    device: Option<PathBuf>,
    formats: Vec<Formats>,
}

/// The V4L2 device a node's properties name, if any.
fn v4l2_path(props: &DictRef) -> Option<PathBuf> {
    props
        .get("api.v4l2.path")
        .or_else(|| props.get("object.path")?.strip_prefix("v4l2:"))
        .map(PathBuf::from)
}

/// A node's name for people, without the session manager's " (V4L2)" or " (libcamera)".
fn title(props: &DictRef) -> String {
    let description = props.get("node.description").map(|d| {
        d.trim_end_matches(" (V4L2)")
            .trim_end_matches(" (libcamera)")
            .trim()
    });
    description
        .filter(|d| !d.is_empty())
        .or_else(|| props.get("node.nick"))
        .unwrap_or("Camera")
        .to_string()
}

/// The camera nodes on `core` that `wanted` accepts, with their formats.
fn find(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    wanted: impl Fn(&DictRef) -> bool + 'static,
) -> Result<Vec<Node>, pw::Error> {
    let registry = core.get_registry_rc()?;
    // Each node with its listener and proxy (dropped in that order), which must live until
    // its formats are in.
    type Bound = (Rc<RefCell<Node>>, pw::node::NodeListener, pw::node::Node);
    let bound: Rc<RefCell<Vec<Bound>>> = Rc::default();
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (registry, bound) = (registry.clone(), bound.clone());
            move |global| {
                let Some(props) = global.props else { return };
                let is_camera = global.type_ == pw::types::ObjectType::Node
                    && props.get("media.class") == Some("Video/Source")
                    && props.get("media.role") == Some("Camera");
                let Some(name) = props
                    .get("node.name")
                    .filter(|_| is_camera && wanted(props))
                else {
                    return;
                };
                let Ok(proxy) = registry.bind::<pw::node::Node, _>(global) else {
                    return;
                };
                let node = Rc::new(RefCell::new(Node {
                    name: name.to_string(),
                    title: title(props),
                    device: v4l2_path(props),
                    formats: Vec::new(),
                }));
                let listener = proxy
                    .add_listener_local()
                    .info({
                        let node = node.clone();
                        move |info| {
                            if let Some(path) = info.props().and_then(v4l2_path) {
                                node.borrow_mut().device = Some(path);
                            }
                        }
                    })
                    .param({
                        let node = node.clone();
                        move |_, id, _, _, param| {
                            if id == ParamType::EnumFormat
                                && let Some(f) = param.and_then(formats)
                            {
                                node.borrow_mut().formats.push(f);
                            }
                        }
                    })
                    .register();
                proxy.enum_params(0, Some(ParamType::EnumFormat), 0, u32::MAX);
                bound.borrow_mut().push((node, listener, proxy));
            }
        })
        .register();

    // The first round trip brings the nodes (bound as they come), the second their formats.
    let pending = Rc::new(Cell::new(core.sync(0)?));
    let (done, second) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    let _core_listener = core
        .add_listener_local()
        .done({
            let (core, main) = (core.clone(), mainloop.clone());
            let (pending, done, second) = (pending.clone(), done.clone(), second.clone());
            move |id, seq| {
                if id != pw::core::PW_ID_CORE || seq != pending.get() {
                    return;
                }
                if !second.replace(true)
                    && let Ok(seq) = core.sync(0)
                {
                    pending.set(seq);
                    return;
                }
                done.set(true);
                main.quit();
            }
        })
        .error({
            let main = mainloop.clone();
            move |id, _, _, _| {
                if id == pw::core::PW_ID_CORE {
                    main.quit();
                }
            }
        })
        .register();
    let timer = mainloop.loop_().add_timer({
        let main = mainloop.clone();
        move |_| main.quit()
    });
    let _ = timer.update_timer(Some(LIST_TIMEOUT), None);
    mainloop.run();
    let nodes = bound
        .borrow()
        .iter()
        .map(|(node, _, _)| node.borrow().clone())
        .collect();
    Ok(nodes)
}

/// What we can take from a camera.
#[derive(Clone, Copy, PartialEq)]
enum Format {
    Raw(VideoFormat),
    Mjpg,
}

impl Format {
    /// Preference among formats at the same size: least work to convert first.
    fn rank(self) -> u8 {
        match self {
            Format::Raw(VideoFormat::BGRx | VideoFormat::BGRA) => 9,
            Format::Raw(VideoFormat::RGBx | VideoFormat::RGBA) => 8,
            Format::Raw(
                VideoFormat::xRGB | VideoFormat::xBGR | VideoFormat::ARGB | VideoFormat::ABGR,
            ) => 7,
            Format::Raw(VideoFormat::BGR | VideoFormat::RGB) => 6,
            Format::Raw(VideoFormat::YUY2) => 5,
            Format::Raw(VideoFormat::NV12) => 4,
            Format::Raw(VideoFormat::I420) => 3,
            Format::Raw(_) => 0,
            Format::Mjpg => 1,
        }
    }
}

/// One `EnumFormat` entry: some formats, at some sizes and frame rates.
#[derive(Clone)]
struct Formats {
    formats: Vec<Format>,
    sizes: Sizes,
    rates: Rates,
}

#[derive(Clone)]
enum Sizes {
    List(Vec<Rectangle>),
    Range {
        min: Rectangle,
        max: Rectangle,
        step: Rectangle,
    },
}

#[derive(Clone)]
enum Rates {
    /// The camera doesn't say.
    Any,
    List(Vec<Fraction>),
    Range {
        min: Fraction,
        max: Fraction,
    },
}

/// The values a pod property allows: a fixed value or a choice of them.
fn values<T: Copy + spa::pod::CanonicalFixedSizedPod>(
    value: &Value,
    fixed: impl Fn(&Value) -> Option<T>,
    choice: impl Fn(&ChoiceValue) -> Option<&Choice<T>>,
) -> Option<ChoiceEnum<T>> {
    if let Some(v) = fixed(value) {
        return Some(ChoiceEnum::None(v));
    }
    match value {
        Value::Choice(c) => choice(c).map(|c| c.1.clone()),
        _ => None,
    }
}

/// Reads an `EnumFormat` (or a negotiated `Format`) entry, keeping what we can convert.
fn formats(pod: &Pod) -> Option<Formats> {
    let Ok((_, Value::Object(object))) = PodDeserializer::deserialize_any_from(pod.as_bytes())
    else {
        return None;
    };
    let prop = |key: FormatProperties| {
        object
            .properties
            .iter()
            .find(|p| p.key == key.as_raw())
            .map(|p| &p.value)
    };
    let id = |v: &Value| match v {
        Value::Id(id) => Some(*id),
        _ => None,
    };
    let ids = |v: &Value| {
        let ids = values(v, id, |c| match c {
            ChoiceValue::Id(c) => Some(c),
            _ => None,
        });
        match ids {
            Some(ChoiceEnum::None(id)) => vec![id],
            Some(ChoiceEnum::Enum {
                default,
                alternatives,
            }) => [default].into_iter().chain(alternatives).collect(),
            _ => Vec::new(),
        }
    };
    // A negotiated format may still wrap its values in a choice of one.
    let first = |v: &Value| ids(v).first().copied();
    if prop(FormatProperties::MediaType).and_then(first) != Some(Id(MediaType::Video.as_raw())) {
        return None;
    }
    let subtype = prop(FormatProperties::MediaSubtype).and_then(first)?;
    let formats: Vec<Format> = if subtype == Id(MediaSubtype::Raw.as_raw()) {
        ids(prop(FormatProperties::VideoFormat)?)
            .into_iter()
            .map(|id| Format::Raw(VideoFormat::from_raw(id.0)))
            .filter(|f| f.rank() > 0)
            .collect()
    } else if subtype == Id(MediaSubtype::Mjpg.as_raw()) {
        vec![Format::Mjpg]
    } else {
        return None;
    };
    let rectangle = |v: &Value| match v {
        Value::Rectangle(r) => Some(*r),
        _ => None,
    };
    let sizes = values(prop(FormatProperties::VideoSize)?, rectangle, |c| match c {
        ChoiceValue::Rectangle(c) => Some(c),
        _ => None,
    });
    let one = Rectangle {
        width: 1,
        height: 1,
    };
    let sizes = match sizes? {
        ChoiceEnum::None(r) => Sizes::List(vec![r]),
        ChoiceEnum::Enum {
            default,
            alternatives,
        } => Sizes::List([default].into_iter().chain(alternatives).collect()),
        ChoiceEnum::Range { min, max, .. } => Sizes::Range {
            min,
            max,
            step: one,
        },
        ChoiceEnum::Step { min, max, step, .. } => Sizes::Range { min, max, step },
        ChoiceEnum::Flags { .. } => return None,
    };
    let fraction = |v: &Value| match v {
        Value::Fraction(f) => Some(*f),
        _ => None,
    };
    let rates = prop(FormatProperties::VideoFramerate).and_then(|v| {
        values(v, fraction, |c| match c {
            ChoiceValue::Fraction(c) => Some(c),
            _ => None,
        })
    });
    let rates = match rates {
        Some(ChoiceEnum::None(f)) => Rates::List(vec![f]),
        Some(ChoiceEnum::Enum {
            default,
            alternatives,
        }) => Rates::List([default].into_iter().chain(alternatives).collect()),
        Some(ChoiceEnum::Range { min, max, .. } | ChoiceEnum::Step { min, max, .. }) => {
            Rates::Range { min, max }
        }
        _ => Rates::Any,
    };
    (!formats.is_empty()).then_some(Formats {
        formats,
        sizes,
        rates,
    })
}

/// A format, size and frame rate to ask a camera for.
#[derive(Clone, Copy)]
struct Mode {
    format: Format,
    size: Rectangle,
    rate: Option<Fraction>,
}

fn fps(f: &Fraction) -> f64 {
    f64::from(f.num) / f64::from(f.denom.max(1))
}

/// The rate to ask for (none if the camera doesn't say) and whether it reaches 30 fps.
fn rate(rates: &Rates) -> (Option<Fraction>, bool) {
    let target = f64::from(CAMERA_FPS) - 0.1;
    match rates {
        Rates::List(list) if !list.is_empty() => {
            // The slowest that keeps up, or else the fastest there is.
            let fast = list
                .iter()
                .filter(|f| fps(f) >= target)
                .min_by(|a, b| fps(a).total_cmp(&fps(b)));
            match fast {
                Some(f) => (Some(*f), true),
                None => (
                    list.iter()
                        .max_by(|a, b| fps(a).total_cmp(&fps(b)))
                        .copied(),
                    false,
                ),
            }
        }
        Rates::Range { min, max } if fps(max) > 0.0 => {
            if fps(max) < target {
                (Some(*max), false)
            } else if fps(min) > f64::from(CAMERA_FPS) {
                (Some(*min), true)
            } else {
                (
                    Some(Fraction {
                        num: CAMERA_FPS,
                        denom: 1,
                    }),
                    true,
                )
            }
        }
        _ => (None, true),
    }
}

/// The largest size in a range at or under `max_height`, in the shape of the largest.
fn fit(min: Rectangle, max: Rectangle, step: Rectangle, max_height: u32) -> Rectangle {
    if max.height <= max_height {
        return max;
    }
    let h = max_height.max(min.height);
    let w = (u64::from(max.width) * u64::from(h) / u64::from(max.height.max(1))) as u32;
    let snap = |v: u32, lo: u32, s: u32| lo + (v.saturating_sub(lo) / s.max(1)) * s.max(1);
    Rectangle {
        width: snap(w.min(max.width).max(min.width), min.width, step.width),
        height: snap(h, min.height, step.height),
    }
}

/// As the V4L2 path picks: the largest size at or under `max_height`, at 30 fps if it can,
/// uncompressed winning ties; the smallest size if none fits.
fn best(formats: &[Formats], max_height: u32) -> Option<Mode> {
    let mut best: Option<((bool, bool, i64, u8), Mode)> = None;
    for entry in formats {
        let (rate, fast) = rate(&entry.rates);
        let sizes = match &entry.sizes {
            Sizes::List(list) => list.clone(),
            Sizes::Range { min, max, step } => vec![fit(*min, *max, *step, max_height), *min],
        };
        for size in sizes {
            for &format in &entry.formats {
                let fits = size.height <= max_height;
                let area = i64::from(size.width) * i64::from(size.height);
                let key = (fits, fast, if fits { area } else { -area }, format.rank());
                if best.as_ref().is_none_or(|(k, _)| key > *k) {
                    best = Some((key, Mode { format, size, rate }));
                }
            }
        }
    }
    best.map(|(_, mode)| mode)
}

fn property(key: FormatProperties, value: Value) -> Property {
    Property {
        key: key.as_raw(),
        flags: PropertyFlags::empty(),
        value,
    }
}

/// The one format we ask the camera for.
fn format_param(mode: &Mode) -> Object {
    let subtype = match mode.format {
        Format::Raw(_) => MediaSubtype::Raw,
        Format::Mjpg => MediaSubtype::Mjpg,
    };
    let mut properties = vec![
        property(
            FormatProperties::MediaType,
            Value::Id(Id(MediaType::Video.as_raw())),
        ),
        property(
            FormatProperties::MediaSubtype,
            Value::Id(Id(subtype.as_raw())),
        ),
    ];
    if let Format::Raw(f) = mode.format {
        properties.push(property(
            FormatProperties::VideoFormat,
            Value::Id(Id(f.as_raw())),
        ));
    }
    properties.push(property(
        FormatProperties::VideoSize,
        Value::Rectangle(mode.size),
    ));
    if let Some(rate) = mode.rate {
        properties.push(property(
            FormatProperties::VideoFramerate,
            Value::Fraction(rate),
        ));
    }
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties,
    }
}

/// Asks for a metadata block of `meta_type`, `size` bytes.
fn meta_param(meta_type: u32, size: usize) -> Object {
    Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property {
                key: spa::sys::SPA_PARAM_META_type,
                flags: PropertyFlags::empty(),
                value: Value::Id(Id(meta_type)),
            },
            Property {
                key: spa::sys::SPA_PARAM_META_size,
                flags: PropertyFlags::empty(),
                value: Value::Int(size as i32),
            },
        ],
    }
}

fn serialize(object: Object) -> Option<Vec<u8>> {
    Some(
        spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &Value::Object(object),
        )
        .ok()?
        .0
        .into_inner(),
    )
}

/// A started camera: what stops it, its thread and the frame size.
pub(crate) type Started = (pw::channel::Sender<()>, JoinHandle<()>, (u32, u32));

/// Streams PipeWire camera node `node`.
pub(crate) fn start(
    node: &str,
    max_height: u32,
    on_frame: impl FnMut(f64, Image) + Send + 'static,
) -> Result<Started, CaptureError> {
    let remotes = remotes();
    let (quit, quit_rx) = pw::channel::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(u32, u32), String>>();
    let node = node.to_string();
    let thread = std::thread::Builder::new()
        .name("camera".into())
        .spawn(move || {
            if let Err(e) = run(remotes, &node, max_height, on_frame, quit_rx, &ready_tx) {
                let _ = ready_tx.send(Err(e));
            }
        })
        .map_err(|e| CaptureError::Stream(e.to_string()))?;
    // The size is known once the camera agrees on a format.
    match ready_rx.recv_timeout(START_TIMEOUT) {
        Ok(Ok(size)) => Ok((quit, thread, size)),
        result => {
            let _ = quit.send(());
            let _ = thread.join();
            Err(CaptureError::Stream(match result {
                Ok(Err(e)) => format!("camera: {e}"),
                _ => "the camera didn't start".into(),
            }))
        }
    }
}

struct State<F> {
    on_frame: F,
    /// The negotiated format and size.
    format: Option<(Format, Rectangle)>,
    /// Tells `start` the size, once.
    ready: Option<mpsc::Sender<Result<(u32, u32), String>>>,
    /// When the next frame is wanted: a camera faster than we record (some offer only
    /// 60 fps) would otherwise cost a conversion for each frame nobody keeps.
    due: f64,
}

fn run(
    remotes: Vec<Option<OwnedFd>>,
    node: &str,
    max_height: u32,
    on_frame: impl FnMut(f64, Image) + 'static,
    quit: pw::channel::Receiver<()>,
    ready: &mpsc::Sender<Result<(u32, u32), String>>,
) -> Result<(), String> {
    let err = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(err)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(err)?;
    // Stopping may come while still looking for the camera.
    let stopped = Rc::new(Cell::new(false));
    let _quit = quit.attach(mainloop.loop_(), {
        let (main, stopped) = (mainloop.clone(), stopped.clone());
        move |()| {
            stopped.set(true);
            main.quit();
        }
    });
    let mut found = None;
    for remote in remotes {
        let Ok(core) = connect(&context, remote) else {
            continue;
        };
        let name = node.to_string();
        let nodes = find(&mainloop, &core, move |p| p.get("node.name") == Some(&name));
        if stopped.get() {
            return Ok(());
        }
        if let Some(camera) = nodes.map_err(err)?.into_iter().next() {
            found = Some((core, camera));
            break;
        }
    }
    let (core, camera) = found.ok_or("the camera isn't connected")?;
    let mode = best(&camera.formats, max_height).ok_or("the camera has no format we can use")?;

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Camera",
    };
    props.insert("target.object", node);
    let stream =
        pw::stream::StreamBox::new(&core, "screenshark-camera", props).map_err(err)?;
    let _listener = stream
        .add_local_listener_with_user_data(State {
            on_frame,
            format: None,
            ready: Some(ready.clone()),
            due: 0.0,
        })
        .state_changed({
            let main = mainloop.clone();
            move |_, state, old, new| {
                let was_live = matches!(
                    old,
                    pw::stream::StreamState::Streaming | pw::stream::StreamState::Paused
                );
                match new {
                    pw::stream::StreamState::Error(e) => {
                        if let Some(ready) = state.ready.take() {
                            let _ = ready.send(Err(e));
                        }
                        main.quit();
                    }
                    // The camera went away.
                    pw::stream::StreamState::Unconnected if was_live => main.quit(),
                    _ => {}
                }
            }
        })
        .param_changed(|stream, state, id, param| {
            if id != ParamType::Format.as_raw() {
                return;
            }
            let Some(f) = param.and_then(formats) else {
                return;
            };
            let (Some(&format), Sizes::List(sizes)) = (f.formats.first(), &f.sizes) else {
                return;
            };
            let Some(&size) = sizes.first() else { return };
            state.format = Some((format, size));
            // Timestamps, cropping, and buffers in memory we can map (not GPU memory).
            let header = meta_param(
                spa::sys::SPA_META_Header,
                std::mem::size_of::<spa::sys::spa_meta_header>(),
            );
            let crop = meta_param(
                spa::sys::SPA_META_VideoCrop,
                std::mem::size_of::<spa::sys::spa_meta_region>(),
            );
            let buffers = Object {
                type_: SpaTypes::ObjectParamBuffers.as_raw(),
                id: ParamType::Buffers.as_raw(),
                properties: vec![Property {
                    key: spa::sys::SPA_PARAM_BUFFERS_dataType,
                    flags: PropertyFlags::empty(),
                    value: Value::Choice(ChoiceValue::Int(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Flags {
                            default: (1 << spa::sys::SPA_DATA_MemFd)
                                | (1 << spa::sys::SPA_DATA_MemPtr),
                            flags: vec![],
                        },
                    ))),
                }],
            };
            if let (Some(h), Some(c), Some(b)) =
                (serialize(header), serialize(crop), serialize(buffers))
                && let (Some(h), Some(c), Some(b)) = (
                    Pod::from_bytes(&h),
                    Pod::from_bytes(&c),
                    Pod::from_bytes(&b),
                )
            {
                let _ = stream.update_params(&mut [b, h, c]);
            }
            if let Some(ready) = state.ready.take() {
                let _ = ready.send(Ok((size.width, size.height)));
            }
        })
        .process(|stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let arrival = now();
            let Some((format, size)) = state.format else {
                return;
            };
            let header = buffer
                .find_meta::<MetaHeader>()
                .map(|h| (h.flags(), h.pts()));
            if header.is_some_and(|(flags, _)| flags.contains(MetaHeaderFlags::CORRUPTED)) {
                return;
            }
            // Drivers stamp frames on the monotonic clock, as `now` reads it; anything else
            // (a timestamp on another clock) falls back to the arrival time.
            let host = header
                .map(|(_, pts)| pts as f64 / 1e9)
                .filter(|t| (0.0..1.0).contains(&(arrival - t)))
                .unwrap_or(arrival);
            // About `CAMERA_FPS` a second, tolerating jitter.
            let period = 1.0 / f64::from(CAMERA_FPS);
            if host + period / 4.0 < state.due {
                return;
            }
            state.due = (state.due + period).max(host + period / 2.0);
            let crop = buffer
                .find_meta::<MetaVideoCrop>()
                .map(MetaVideoCrop::meta_region)
                .filter(|r| r.is_valid())
                .map(|r| (r.position(), r.size()));
            let mut planes: Vec<(&[u8], usize)> = Vec::new();
            for data in buffer.datas_mut() {
                let chunk = data.chunk();
                if chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED) {
                    return;
                }
                let (offset, length) = (chunk.offset() as usize, chunk.size() as usize);
                let stride = chunk.stride().max(0) as usize;
                let Some(bytes) = data.data() else { break };
                let end = (offset + length).min(bytes.len());
                planes.push((&bytes[offset.min(end)..end], stride));
            }
            let Some(image) = convert(format, size, &planes) else {
                return;
            };
            let image = match crop {
                Some((at, crop)) => cropped(image, (at.x, at.y), crop),
                None => image,
            };
            (state.on_frame)(host, image);
        })
        .register()
        .map_err(err)?;

    let format = serialize(format_param(&mode)).ok_or("couldn't describe the format")?;
    let mut params = [Pod::from_bytes(&format).ok_or("couldn't describe the format")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::DONT_RECONNECT,
            &mut params,
        )
        .map_err(err)?;
    if !stopped.get() {
        mainloop.run();
    }
    Ok(())
}

/// One frame to opaque BGRA. `planes` are the buffer's data blocks with their strides (0 when
/// the camera didn't say).
fn convert(format: Format, size: Rectangle, planes: &[(&[u8], usize)]) -> Option<Image> {
    let (w, h) = (size.width as usize, size.height as usize);
    let &(data, stride) = planes.first()?;
    if w == 0 || h == 0 || data.is_empty() {
        return None;
    }
    let packed = |bpp: usize, order: [usize; 3]| {
        packed_to_bgra(
            data,
            if stride > 0 { stride } else { w * bpp },
            w,
            h,
            bpp,
            order,
        )
    };
    let image = match format {
        Format::Mjpg => decode_mjpeg(data)?,
        Format::Raw(VideoFormat::BGRx | VideoFormat::BGRA) => packed(4, [0, 1, 2])?,
        Format::Raw(VideoFormat::RGBx | VideoFormat::RGBA) => packed(4, [2, 1, 0])?,
        Format::Raw(VideoFormat::xRGB | VideoFormat::ARGB) => packed(4, [3, 2, 1])?,
        Format::Raw(VideoFormat::xBGR | VideoFormat::ABGR) => packed(4, [1, 2, 3])?,
        Format::Raw(VideoFormat::BGR) => packed(3, [0, 1, 2])?,
        Format::Raw(VideoFormat::RGB) => packed(3, [2, 1, 0])?,
        Format::Raw(VideoFormat::YUY2) => {
            let stride = if stride > 0 { stride } else { w * 2 };
            if data.len() < stride * (h - 1) + w * 2 {
                return None;
            }
            yuyv_to_bgra(data, size.width, size.height, stride as u32)
        }
        Format::Raw(f @ (VideoFormat::NV12 | VideoFormat::I420)) => {
            let ys = if stride > 0 { stride } else { w };
            let nv12 = f == VideoFormat::NV12;
            // Planes come as data blocks of their own, or one after another in the first.
            let chroma_stride = if nv12 { ys } else { ys.div_ceil(2) };
            let chroma_size = chroma_stride * h.div_ceil(2);
            let plane = |i: usize| match planes.get(i) {
                Some(&(p, s)) => Some((p, if s > 0 { s } else { chroma_stride })),
                None => {
                    let start = ys * h + (i - 1) * chroma_size;
                    Some((data.get(start..)?, chroma_stride))
                }
            };
            let (y, u, v) = if nv12 {
                let (uv, s) = plane(1)?;
                ((data, ys), (uv, s, 2), (uv.get(1..)?, s, 2))
            } else {
                let ((u, us), (v, vs)) = (plane(1)?, plane(2)?);
                ((data, ys), (u, us, 1), (v, vs, 1))
            };
            yuv420_to_bgra(y, u, v, w, h)?
        }
        Format::Raw(_) => return None,
    };
    (image.width == size.width && image.height == size.height).then_some(image)
}

/// Packed RGB, `bpp` bytes a pixel with blue, green and red at `order`, to opaque BGRA.
fn packed_to_bgra(
    src: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    bpp: usize,
    [b, g, r]: [usize; 3],
) -> Option<Image> {
    let row = w * bpp;
    if stride < row || src.len() < stride * (h - 1) + row {
        return None;
    }
    let mut bytes = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for px in src[y * stride..y * stride + row].chunks_exact(bpp) {
            bytes.extend_from_slice(&[px[b], px[g], px[r], 255]);
        }
    }
    Some(Image {
        width: w as u32,
        height: h as u32,
        bytes,
    })
}

/// 4:2:0 YUV (BT.601, limited range, as the V4L2 path reads it) to opaque BGRA. `y` is the
/// luma plane and its stride; `u` and `v` are chroma planes with their strides and bytes per
/// sample (NV12 interleaves them, I420 has a plane for each).
fn yuv420_to_bgra(
    y: (&[u8], usize),
    u: (&[u8], usize, usize),
    v: (&[u8], usize, usize),
    w: usize,
    h: usize,
) -> Option<Image> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let fits = |(p, s, step): (&[u8], usize, usize)| p.len() > s * (ch - 1) + (cw - 1) * step;
    if y.1 < w || y.0.len() < y.1 * (h - 1) + w || !fits(u) || !fits(v) {
        return None;
    }
    let mut out = vec![255u8; w * h * 4];
    for (row, out) in out.chunks_exact_mut(w * 4).enumerate() {
        let luma = &y.0[row * y.1..][..w];
        let us = u.0[row / 2 * u.1..].iter().step_by(u.2);
        let vs = v.0[row / 2 * v.1..].iter().step_by(v.2);
        // Two pixels share each chroma sample.
        for (((pair, out), &cu), &cv) in luma.chunks(2).zip(out.chunks_mut(8)).zip(us).zip(vs) {
            for (&l, px) in pair.iter().zip(out.as_chunks_mut::<4>().0) {
                yuv(i32::from(l), i32::from(cu), i32::from(cv), px);
            }
        }
    }
    Some(Image {
        width: w as u32,
        height: h as u32,
        bytes: out,
    })
}

/// The part of `image` the camera marked as the picture, when that's a proper part of it.
fn cropped(image: Image, (x, y): (i32, i32), size: Rectangle) -> Image {
    let (x, y) = (x.max(0) as u32, y.max(0) as u32);
    let inside = x.saturating_add(size.width) <= image.width
        && y.saturating_add(size.height) <= image.height;
    if !inside
        || size.width == 0
        || size.height == 0
        || (size.width, size.height) == (image.width, image.height)
    {
        return image;
    }
    let (row, x0) = (size.width as usize * 4, x as usize * 4);
    let mut bytes = Vec::with_capacity(row * size.height as usize);
    for r in y as usize..(y + size.height) as usize {
        let start = r * image.width as usize * 4 + x0;
        bytes.extend_from_slice(&image.bytes[start..start + row]);
    }
    Image {
        width: size.width,
        height: size.height,
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_packed_rgb() {
        // One red pixel as RGB, xRGB and BGRx, with row padding.
        let size = Rectangle {
            width: 1,
            height: 2,
        };
        let rgb = [255u8, 0, 0, 9, 255, 0, 0, 9];
        let img = convert(Format::Raw(VideoFormat::RGB), size, &[(&rgb, 4)]).unwrap();
        assert_eq!(img.bytes, [0, 0, 255, 255, 0, 0, 255, 255]);
        let xrgb = [0u8, 255, 0, 0, 0, 255, 0, 0];
        let img = convert(Format::Raw(VideoFormat::xRGB), size, &[(&xrgb, 0)]).unwrap();
        assert_eq!(&img.bytes[..4], [0, 0, 255, 255]);
        let bgrx = [0u8, 0, 255, 7, 0, 0, 255, 7];
        let img = convert(Format::Raw(VideoFormat::BGRx), size, &[(&bgrx, 0)]).unwrap();
        assert_eq!(&img.bytes[4..], [0, 0, 255, 255]);
    }

    #[test]
    fn converts_planar_yuv() {
        // 2×2 white (Y 235), neutral chroma: NV12 in one block, I420 in three.
        let size = Rectangle {
            width: 2,
            height: 2,
        };
        let white = |img: Image| {
            img.bytes
                .chunks(4)
                .all(|p| p[0] >= 254 && p[1] >= 254 && p[2] >= 254 && p[3] == 255)
        };
        let nv12 = [235u8, 235, 235, 235, 128, 128];
        assert!(white(
            convert(Format::Raw(VideoFormat::NV12), size, &[(&nv12, 2)]).unwrap()
        ));
        let (y, u, v) = ([235u8; 4], [128u8], [128u8]);
        let planes = [(&y[..], 2), (&u[..], 1), (&v[..], 1)];
        assert!(white(
            convert(Format::Raw(VideoFormat::I420), size, &planes).unwrap()
        ));
        // Too short: no picture rather than a panic.
        assert!(convert(Format::Raw(VideoFormat::NV12), size, &[(&nv12[..5], 2)]).is_none());
    }

    #[test]
    fn reads_negotiated_formats() {
        // As two streams negotiate it: every value a choice of one.
        let one = |id| {
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::None(Id(id)),
            )))
        };
        let size = Rectangle {
            width: 640,
            height: 480,
        };
        let object = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::Format.as_raw(),
            properties: vec![
                property(FormatProperties::MediaType, one(MediaType::Video.as_raw())),
                property(
                    FormatProperties::MediaSubtype,
                    one(MediaSubtype::Raw.as_raw()),
                ),
                property(
                    FormatProperties::VideoFormat,
                    one(VideoFormat::NV12.as_raw()),
                ),
                property(
                    FormatProperties::VideoSize,
                    Value::Choice(ChoiceValue::Rectangle(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::None(size),
                    ))),
                ),
            ],
        };
        let bytes = serialize(object).unwrap();
        let f = formats(Pod::from_bytes(&bytes).unwrap()).unwrap();
        assert!(f.formats == [Format::Raw(VideoFormat::NV12)]);
        assert!(matches!(&f.sizes, Sizes::List(s) if s == &[size]));
        assert!(matches!(f.rates, Rates::Any));
    }

    #[test]
    fn picks_modes() {
        let r = |width, height| Rectangle { width, height };
        let f = |num| Fraction { num, denom: 1 };
        let formats = [
            Formats {
                formats: vec![Format::Raw(VideoFormat::YUY2)],
                sizes: Sizes::List(vec![r(640, 480), r(1920, 1080)]),
                rates: Rates::List(vec![f(30), f(15)]),
            },
            Formats {
                formats: vec![Format::Mjpg],
                sizes: Sizes::List(vec![r(1280, 720)]),
                rates: Rates::List(vec![f(60), f(30)]),
            },
        ];
        let m = best(&formats, 1080).unwrap();
        assert!(m.size == r(1920, 1080) && m.format == Format::Raw(VideoFormat::YUY2));
        assert!(m.rate == Some(f(30)));
        let m = best(&formats, 720).unwrap();
        assert!(m.size == r(1280, 720) && m.format == Format::Mjpg && m.rate == Some(f(30)));
        // Nothing small enough: the smallest.
        assert!(best(&formats, 240).unwrap().size == r(640, 480));
        // A range is fitted in its own shape.
        let range = [Formats {
            formats: vec![Format::Raw(VideoFormat::BGRx)],
            sizes: Sizes::Range {
                min: r(64, 64),
                max: r(2560, 1440),
                step: r(8, 2),
            },
            rates: Rates::Range {
                min: f(1),
                max: f(60),
            },
        }];
        let m = best(&range, 720).unwrap();
        assert!(m.size == r(1280, 720) && m.rate == Some(f(30)));
    }
}
