//! Recording audio through PipeWire: a microphone, or what apps play. Apps' sound is linked
//! into a sink of our own (`app_streams`) rather than taken from the default output's monitor,
//! so it can be some apps only and never has this app's own sounds. The samples go to an
//! [`AudioWriter`](screenshark_capture::AudioWriter).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

use screenshark_capture::now;
use screenshark_media::audio::SAMPLE_RATE;
use pipewire as pw;
use pw::spa;

use crate::CaptureError;
use crate::app_streams::{AppsSink, roundtrip};

/// A microphone (a PipeWire audio source).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Microphone {
    /// The node's name, to target it.
    pub id: String,
    pub name: String,
}

/// The microphones available now, virtual ones (such as noise-suppressed) too; empty if
/// PipeWire isn't running.
pub fn microphones() -> Vec<Microphone> {
    list_sources().unwrap_or_default()
}

/// An app playing sound now (for recording only some apps' sound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioApp {
    /// What it's chosen by: its program, which stays the same from run to run, or its name
    /// when PipeWire doesn't know the program.
    pub id: String,
    pub name: String,
}

/// Apps playing sound now, each once, this one left out.
pub fn audio_apps() -> Vec<AudioApp> {
    crate::app_streams::apps().unwrap_or_default()
}

/// Audio sources, by name and description.
fn list_sources() -> Result<Vec<Microphone>, pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let found = Rc::new(RefCell::new(Vec::new()));
    let found2 = found.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else { return };
            if !matches!(
                props.get("media.class"),
                Some("Audio/Source" | "Audio/Source/Virtual")
            ) {
                return;
            }
            let Some(id) = props.get("node.name") else {
                return;
            };
            let name = props
                .get("node.description")
                .or_else(|| props.get("node.nick"))
                .unwrap_or(id);
            found2.borrow_mut().push(Microphone {
                id: id.to_string(),
                name: name.to_string(),
            });
        })
        .register();
    roundtrip(&mainloop, &core)?;
    let list = found.borrow().clone();
    Ok(list)
}

/// What to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSource {
    /// A microphone by node name, or the default one.
    Microphone(Option<String>),
    /// Everything apps play, except this app's own sounds.
    System,
    /// Only these apps' sound, by [`AudioApp::id`] (matching program or name, ignoring case):
    /// all their streams, including ones that start while recording.
    Apps(Vec<String>),
}

/// A running capture; stops when dropped.
pub struct AudioStream {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
    /// The latest peak level 0…1, for level meters.
    level: Arc<AtomicU32>,
}

impl AudioStream {
    /// Captures `source` as `channels` channels at 48 kHz and calls `on_samples` with each
    /// buffer (interleaved) and the host time of its first sample.
    pub fn start(
        source: AudioSource,
        channels: u32,
        on_samples: impl FnMut(f64, &[f32]) + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let level = Arc::new(AtomicU32::new(0));
        let meter = level.clone();
        let thread = std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || {
                if let Err(e) = run(source, channels, on_samples, quit_rx, &ready_tx, &meter) {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                quit,
                thread: Some(thread),
                level,
            }),
            Ok(Err(e)) => Err(CaptureError::Stream(format!("audio: {e}"))),
            Err(_) => Err(CaptureError::Stream("the audio thread ended".into())),
        }
    }

    /// The latest peak level, 0…1.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    source: AudioSource,
    channels: u32,
    mut on_samples: impl FnMut(f64, &[f32]) + 'static,
    quit: pw::channel::Receiver<()>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
    level: &Arc<AtomicU32>,
) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    // Apps' sound, from a sink of our own that only they are linked into.
    let sink = match &source {
        AudioSource::Microphone(_) => None,
        AudioSource::System => Some(AppsSink::new(&mainloop, &core, None, channels)?),
        AudioSource::Apps(apps) => Some(AppsSink::new(
            &mainloop,
            &core,
            Some(apps.clone()),
            channels,
        )?),
    };
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => match source {
            AudioSource::Microphone(_) => "Communication",
            _ => "Music",
        },
        *pw::keys::NODE_NAME => "screenshark",
        *pw::keys::APP_NAME => "ScreenShark",
    };
    if let AudioSource::Microphone(Some(id)) = &source {
        props.insert("target.object", id.as_str());
    }
    if let Some(sink) = &sink {
        props.insert("target.object", sink.name.as_str());
        // Its monitor: what's played into it.
        props.insert("stream.capture.sink", "true");
        // Nothing else (such as a microphone) if it isn't there.
        props.insert("node.dont-fallback", "true");
    }
    let stream = pw::stream::StreamBox::new(&core, "screenshark-audio", props)?;
    let ch = channels as usize;
    let meter = level.clone();
    let _listener = stream
        .add_local_listener()
        .process(move |stream, _: &mut ()| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let bytes = data.chunk().size() as usize;
            let Some(raw) = data.data() else { return };
            let raw = &raw[..bytes.min(raw.len())];
            let samples: Vec<f32> = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            if samples.is_empty() {
                return;
            }
            let frames = samples.len() / ch;
            // The buffer's first sample was captured about its own length ago.
            let host = now() - frames as f64 / f64::from(SAMPLE_RATE);
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            meter.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
            on_samples(host, &samples);
        })
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(channels);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        position[0] = libspa_sys_channel(MONO);
    } else {
        position[0] = libspa_sys_channel(FL);
        position[1] = libspa_sys_channel(FR);
    }
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|_| pw::Error::CreationFailed)?
    .0
    .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or(pw::Error::CreationFailed)?];
    // DONT_RECONNECT: when the source goes, record silence rather than whatever PipeWire
    // would move the stream to (the default microphone).
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::DONT_RECONNECT,
        &mut params,
    )?;
    let main = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| main.quit());
    let _ = ready.send(Ok(()));
    mainloop.run();
    Ok(())
}

const MONO: u32 = 2;
const FL: u32 = 3;
const FR: u32 = 4;

/// SPA channel positions (`SPA_AUDIO_CHANNEL_*`).
fn libspa_sys_channel(c: u32) -> u32 {
    c
}
