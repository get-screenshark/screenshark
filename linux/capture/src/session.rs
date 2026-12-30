//! One recording on Linux: the screen cast, its video writer, the cursor and pointer events,
//! and the files that describe them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use screenshark_capture::{CursorLibrary, EventLog, RecordingClock, RecordingFolder, now};
use screenshark_core::package::{RecordingMetadata, Timestamp};
use screenshark_core::{Point, Rect, Size};
use screenshark_raster::Image;

use crate::AudioWriter;
use crate::CaptureError;
use crate::audio::{AudioSource, AudioStream};
use crate::camera::{CAMERA_FPS, CameraStream};
use crate::input::InputMonitor;
use crate::portal::{ScreenCast, SourceKind};
use crate::screen::{ScreenSink, ScreenStream};
use crate::writer::VideoWriter;

/// How to record.
#[derive(Debug, Clone)]
pub struct RecordingOptions {
    pub frame_rate: u32,
    /// From an earlier recording, to skip the source picker.
    pub restore_token: Option<String>,
    /// Offer only displays or only windows in the picker.
    pub source: Option<SourceKind>,
    /// The camera to record too (a [`crate::Camera`] id).
    pub camera: Option<String>,
    /// Highest camera resolution to record (720, 1080, 1440 or 2160).
    pub max_camera_height: u32,
    /// The microphone to record ([`AudioSource::Microphone`]), if any.
    pub microphone: Option<AudioSource>,
    /// The computer's sound to record ([`AudioSource::System`] or some apps', [`AudioSource::Apps`]), if any.
    pub system_audio: Option<AudioSource>,
    /// Record this part of the desktop (x, y, width, height in logical pixels) instead of
    /// asking for a display or window.
    pub area: Option<(i32, i32, i32, i32)>,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            frame_rate: 60,
            restore_token: None,
            source: None,
            camera: None,
            max_camera_height: 1080,
            microphone: None,
            system_audio: None,
            area: None,
        }
    }
}

/// Where a recording is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Prepared,
    Recording,
    Paused,
}

/// Shared with the PipeWire thread.
struct Sink {
    writer: Arc<VideoWriter>,
    events: Arc<EventLog>,
    cursors: Arc<Mutex<CursorLibrary>>,
    /// Logical width of the source, to turn stream pixels into points.
    logical_width: Option<f64>,
    /// Pixels per point, known from the first frame.
    scale: Arc<Mutex<Option<f64>>>,
    first_frame: Option<mpsc::Sender<(u32, u32)>>,
    last_position: Option<(i32, i32)>,
}

impl Sink {
    fn scale(&self) -> f64 {
        self.scale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(1.0)
    }
}

impl ScreenSink for Sink {
    fn frame(&mut self, host: f64, image: Image) {
        if let Some(tx) = self.first_frame.take() {
            let scale = self
                .logical_width
                .filter(|w| *w > 0.0)
                .map_or(1.0, |w| f64::from(image.width) / w);
            *self.scale.lock().unwrap_or_else(PoisonError::into_inner) = Some(scale);
            let _ = tx.send((image.width, image.height));
        }
        self.writer.frame(host, image);
    }

    fn cursor(&mut self, host: f64, position: (i32, i32), image: Option<(Image, (i32, i32))>) {
        let scale = self.scale();
        if let Some((image, hotspot)) = image {
            let hot = Point::new(f64::from(hotspot.0), f64::from(hotspot.1));
            let id = self
                .cursors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .add(&image, hot, scale);
            // A new cursor shape gets a sample of its own, as on the Mac.
            if let Ok(id) = id
                && self.events.set_cursor(id)
            {
                self.events.synthetic_move(host);
            }
        }
        if self.last_position != Some(position) {
            self.last_position = Some(position);
            let p = Point::new(f64::from(position.0) / scale, f64::from(position.1) / scale);
            self.events.move_to(host, p);
        }
    }
}

/// A recording in progress.
pub struct Recording {
    folder: RecordingFolder,
    clock: Arc<RecordingClock>,
    events: Arc<EventLog>,
    cursors: Arc<Mutex<CursorLibrary>>,
    writer: Arc<VideoWriter>,
    stream: Option<ScreenStream>,
    /// Clicks and keys; `None` without access to the input devices.
    input: Option<InputMonitor>,
    cast: ScreenCast,
    meta: RecordingMetadata,
    state: State,
    snapshots: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    /// Flags added while recording (recording time, s).
    markers: Vec<f64>,
    /// The camera and its writer, when recording one.
    camera: Option<(CameraStream, Arc<VideoWriter>)>,
    /// The microphone and the computer's sound, with their writers, when recording them.
    microphone: Option<(AudioStream, Arc<AudioWriter>)>,
    system_audio: Option<(AudioStream, Arc<AudioWriter>)>,
    /// Keeps the screen on while recording.
    awake: Option<Awake>,
}

/// Keeps the screen from blanking or locking, and the computer from suspending, until
/// dropped. GNOME's session manager first: it lets go by itself if the app crashes, while
/// an inhibition through the portal outlives its app (the portal keeps it until it's
/// restarted). The portal elsewhere, called directly: ashpd's `inhibit` waits for a reply
/// the portal never sends.
struct Awake {
    connection: ashpd::zbus::Connection,
    held: Held,
}

/// What holds the inhibition.
enum Held {
    /// GNOME's cookie.
    Session(u32),
    /// The portal's request.
    Portal(ashpd::zbus::zvariant::OwnedObjectPath),
}

/// Suspending (4) and going idle (8), in both APIs.
const SUSPEND_AND_IDLE: u32 = 4 | 8;

impl Awake {
    fn start() -> Option<Self> {
        use ashpd::zbus::zvariant::Value;
        pollster::block_on(async {
            let connection = ashpd::zbus::Connection::session().await.ok()?;
            let gnome = connection
                .call_method(
                    Some("org.gnome.SessionManager"),
                    "/org/gnome/SessionManager",
                    Some("org.gnome.SessionManager"),
                    "Inhibit",
                    &("com.getscreenshark", 0u32, "Recording", SUSPEND_AND_IDLE),
                )
                .await
                .ok()
                .and_then(|reply| reply.body().deserialize().ok());
            let held = match gnome {
                Some(cookie) => Held::Session(cookie),
                None => {
                    let options = std::collections::HashMap::from([("reason", Value::from("Recording"))]);
                    let reply = connection
                        .call_method(
                            Some("org.freedesktop.portal.Desktop"),
                            "/org/freedesktop/portal/desktop",
                            Some("org.freedesktop.portal.Inhibit"),
                            "Inhibit",
                            &("", SUSPEND_AND_IDLE, options),
                        )
                        .await
                        .ok()?;
                    Held::Portal(reply.body().deserialize().ok()?)
                }
            };
            Some(Self { connection, held })
        })
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        let connection = self.connection.clone();
        let held = std::mem::replace(&mut self.held, Held::Session(0));
        std::thread::spawn(move || {
            let _ = pollster::block_on(async {
                match held {
                    Held::Session(cookie) => {
                        connection
                            .call_method(
                                Some("org.gnome.SessionManager"),
                                "/org/gnome/SessionManager",
                                Some("org.gnome.SessionManager"),
                                "Uninhibit",
                                &(cookie,),
                            )
                            .await
                    }
                    Held::Portal(request) => {
                        connection
                            .call_method(
                                Some("org.freedesktop.portal.Desktop"),
                                &request,
                                Some("org.freedesktop.portal.Request"),
                                "Close",
                                &(),
                            )
                            .await
                    }
                }
            });
        });
    }
}

impl Recording {
    /// Asks the user what to record (unless `options.restore_token` still holds), starts the
    /// stream and waits for its first frame, ready to [`start`](Self::start). Files go to
    /// `folder`.
    pub fn prepare(folder: &Path, options: &RecordingOptions) -> Result<Self, CaptureError> {
        std::fs::create_dir_all(folder).map_err(|e| CaptureError::Io(e.to_string()))?;
        let mut cast = match options.area {
            Some((x, y, w, h)) => ScreenCast::area(x, y, w, h)?,
            None => ScreenCast::pick(options.restore_token.as_deref(), options.source)?,
        };
        let fd = cast.take_fd();
        if fd.is_none() && cast.kind != SourceKind::Area {
            return Err(CaptureError::Portal("no PipeWire connection".into()));
        }

        let clock = Arc::new(RecordingClock::new());
        let events = Arc::new(EventLog::new(clock.clone(), Point::new(0.0, 0.0)));
        let cursors = Arc::new(Mutex::new(CursorLibrary::new(folder.join("cursors"))));
        let writer = Arc::new(VideoWriter::new(
            folder.join("screen.mov"),
            options.frame_rate,
            clock.clone(),
        ));
        let scale = Arc::new(Mutex::new(None));
        let (first_tx, first_rx) = mpsc::channel();
        let sink = Sink {
            writer: writer.clone(),
            events: events.clone(),
            cursors: cursors.clone(),
            logical_width: cast.size.map(|(w, _)| f64::from(w)),
            scale: scale.clone(),
            first_frame: Some(first_tx),
            last_position: None,
        };
        let stream = ScreenStream::start(fd, cast.node, sink)?;
        let (w, h) = first_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| CaptureError::Stream("no frames from the screen cast".into()))?;
        let scale = scale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(1.0);

        let (lw, lh) = cast
            .size
            .map_or((f64::from(w) / scale, f64::from(h) / scale), |(a, b)| {
                (f64::from(a), f64::from(b))
            });
        let (x, y) = cast
            .position
            .map_or((0.0, 0.0), |(a, b)| (f64::from(a), f64::from(b)));
        let meta = RecordingMetadata {
            version: 1,
            created_at: Timestamp::now(),
            duration: 0.0,
            capture_rect: Rect::new(x, y, lw, lh),
            point_scale: scale,
            screen_size: Size::new(f64::from(w & !1), f64::from(h & !1)),
            frame_rate: options.frame_rate,
            display_id: None,
            window_id: None,
            source_name: match cast.kind {
                SourceKind::Display => "Display".into(),
                SourceKind::Window => "Window".into(),
                SourceKind::Area => "Area".into(),
            },
            focus_tracked: None,
            markers: None,
            screen_file: "screen.mov".into(),
            camera_file: None,
            microphone_file: None,
            system_audio_file: None,
            events_file: "events.json".into(),
            cursors_file: "cursors.json".into(),
        };
        // The camera, recorded to its own file on the same clock (like the Mac's camera.mov).
        let camera = match &options.camera {
            Some(id) => {
                let writer = Arc::new(VideoWriter::new(
                    folder.join("camera.mov"),
                    CAMERA_FPS,
                    clock.clone(),
                ));
                let w = writer.clone();
                let (first_tx, first_rx) = mpsc::channel();
                let mut first = Some(first_tx);
                let stream =
                    CameraStream::start(id, options.max_camera_height, move |host, image| {
                        if let Some(tx) = first.take() {
                            let _ = tx.send(());
                        }
                        w.frame(host, image);
                    })?;
                // Cameras take a moment to wake up; start with a picture, as the screen does.
                let _ = first_rx.recv_timeout(Duration::from_secs(5));
                Some((stream, writer))
            }
            None => None,
        };
        // Audio tracks on the same clock (the Mac's microphone.m4a and system.m4a).
        let audio = |source: &AudioSource,
                     file: &str,
                     channels: u16|
         -> Result<(AudioStream, Arc<AudioWriter>), CaptureError> {
            let writer = Arc::new(AudioWriter::new(folder.join(file), channels, clock.clone()));
            let w = writer.clone();
            let stream =
                AudioStream::start(source.clone(), u32::from(channels), move |host, samples| {
                    w.samples(host, samples)
                })?;
            Ok((stream, writer))
        };
        let microphone = options
            .microphone
            .as_ref()
            .map(|s| audio(s, "microphone.m4a", 1))
            .transpose()?;
        let system_audio = options
            .system_audio
            .as_ref()
            .map(|s| audio(s, "system.m4a", 2))
            .transpose()?;
        let mut meta = meta;
        if camera.is_some() {
            meta.camera_file = Some("camera.mov".into());
        }
        if microphone.is_some() {
            meta.microphone_file = Some("microphone.m4a".into());
        }
        if system_audio.is_some() {
            meta.system_audio_file = Some("system.m4a".into());
        }
        let input = InputMonitor::start(events.clone());
        Ok(Self {
            folder: RecordingFolder::new(folder),
            clock,
            events,
            cursors,
            writer,
            stream: Some(stream),
            input,
            cast,
            meta,
            state: State::Prepared,
            snapshots: None,
            awake: None,
            markers: Vec::new(),
            camera,
            microphone,
            system_audio,
        })
    }

    /// Whether the desktop ended the screen cast (its "stop sharing" control).
    pub fn source_ended(&self) -> bool {
        self.stream.as_ref().is_some_and(ScreenStream::has_ended) || self.cast.closed_by_desktop()
    }

    /// Whether this records a single window (whose cast never shows other windows).
    pub fn is_window(&self) -> bool {
        self.cast.kind == SourceKind::Window
    }

    /// The microphone's latest peak level (0…1), for a level meter.
    pub fn microphone_level(&self) -> Option<f32> {
        self.microphone.as_ref().map(|(s, _)| s.level())
    }

    /// Whether clicks and keys are being recorded (needs access to the input devices).
    pub fn records_input(&self) -> bool {
        self.input.is_some()
    }

    /// The token that skips the picker next time.
    pub fn restore_token(&self) -> Option<&str> {
        self.cast.restore_token.as_deref()
    }

    /// Whether the cursor is drawn into the video (the desktop can't send it separately), so
    /// the editor mustn't draw one of its own.
    pub fn cursor_in_video(&self) -> bool {
        self.cast.cursor_in_video
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Recording time so far.
    pub fn elapsed(&self) -> f64 {
        self.clock.elapsed(now())
    }

    /// Starts recording.
    pub fn start(&mut self) {
        if self.state != State::Prepared {
            return;
        }
        let t = now();
        self.clock.start(t);
        self.writer.prime();
        if let Some((_, w)) = &self.camera {
            w.prime();
        }
        // Place the cursor from the first frame.
        self.events.synthetic_move(t);
        self.awake = Awake::start();
        self.state = State::Recording;
        self.start_snapshots();
    }

    /// Flags the current moment (shown on the editor's ruler); returns how many flags there are.
    pub fn add_marker(&mut self) -> usize {
        if self.state != State::Prepared {
            self.markers.push(self.elapsed());
        }
        self.markers.len()
    }

    pub fn pause(&mut self) {
        if self.state == State::Recording {
            self.clock.pause(now());
            self.state = State::Paused;
        }
    }

    pub fn resume(&mut self) {
        if self.state == State::Paused {
            let t = now();
            self.clock.resume(t);
            // The screen may have changed while paused; show its current state right away.
            self.writer.repeat(self.clock.elapsed(t));
            if let Some((_, w)) = &self.camera {
                w.repeat(self.clock.elapsed(t));
            }
            self.events.synthetic_move(t);
            self.state = State::Recording;
        }
    }

    fn metadata(&self, duration: f64) -> RecordingMetadata {
        RecordingMetadata {
            duration,
            markers: (!self.markers.is_empty()).then(|| self.markers.clone()),
            ..self.meta.clone()
        }
    }

    /// Saves progress every 3 s so a crash loses little.
    fn start_snapshots(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (folder, events, cursors, clock) = (
            self.folder.clone(),
            self.events.clone(),
            self.cursors.clone(),
            self.clock.clone(),
        );
        let meta = self.meta.clone();
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                for _ in 0..30 {
                    std::thread::sleep(Duration::from_millis(100));
                    if flag.load(Ordering::Relaxed) {
                        return;
                    }
                }
                let meta = RecordingMetadata {
                    duration: clock.elapsed(now()),
                    ..meta.clone()
                };
                let cursors = cursors
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .snapshot();
                let _ = folder.snapshot(&meta, &events.snapshot(), &cursors);
            }
        });
        self.snapshots = Some((stop, thread));
    }

    fn stop_snapshots(&mut self) {
        if let Some((stop, thread)) = self.snapshots.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    }

    /// Stops capture and writes the final files; returns their description.
    pub fn stop(mut self) -> Result<RecordingMetadata, CaptureError> {
        // Freeze the clock so late frames are dropped.
        let t = now();
        self.clock.pause(t);
        let duration = self.clock.elapsed(t);
        self.stop_snapshots();
        if let Some(stream) = self.stream.take() {
            stream.stop();
        }
        if let Some(input) = self.input.take() {
            input.stop();
        }
        // Audio is optional too: a track that heard nothing is left out.
        let finish_audio = |track: Option<(AudioStream, Arc<AudioWriter>)>, file: &str| -> bool {
            let Some((stream, writer)) = track else {
                return false;
            };
            stream.stop();
            let ok = Arc::try_unwrap(writer).is_ok_and(|w| matches!(w.finish(duration), Ok(true)));
            if !ok {
                let _ = std::fs::remove_file(self.folder.path.join(file));
            }
            ok
        };
        let microphone_ok = finish_audio(self.microphone.take(), "microphone.m4a");
        let system_ok = finish_audio(self.system_audio.take(), "system.m4a");
        // The camera's frames are optional: without any, the project has no camera.
        let camera_ok = match self.camera.take() {
            Some((stream, writer)) => {
                stream.stop();
                let r = match Arc::try_unwrap(writer) {
                    Ok(w) => Some(w.finish(duration)),
                    Err(_) => None,
                };
                matches!(r, Some(Ok(Some(_))))
            }
            None => false,
        };
        let writer = Arc::try_unwrap(self.writer)
            .map_err(|_| CaptureError::Stream("the screen stream still holds the writer".into()))?;
        let written = writer
            .finish(duration)
            .map_err(|e| CaptureError::Io(e.to_string()))?
            .ok_or(CaptureError::NothingRecorded)?;
        let mut meta = RecordingMetadata {
            duration,
            markers: (!self.markers.is_empty()).then(|| self.markers.clone()),
            ..self.meta.clone()
        };
        meta.screen_size = Size::new(f64::from(written.size.0), f64::from(written.size.1));
        if !microphone_ok {
            meta.microphone_file = None;
        }
        if !system_ok {
            meta.system_audio_file = None;
        }
        if !camera_ok {
            meta.camera_file = None;
            let _ = std::fs::remove_file(self.folder.path.join("camera.mov"));
        }
        let cursors = self
            .cursors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot();
        self.folder
            .finish(&meta, &self.events.snapshot(), &cursors)
            .map_err(|e| CaptureError::Io(e.to_string()))?;
        Ok(meta)
    }

    /// Abandons the recording and deletes its files.
    pub fn cancel(mut self) {
        self.clock.pause(now());
        self.stop_snapshots();
        if let Some(stream) = self.stream.take() {
            stream.stop();
        }
        if let Some(input) = self.input.take() {
            input.stop();
        }
        if let Some((stream, writer)) = self.camera.take() {
            stream.stop();
            if let Ok(w) = Arc::try_unwrap(writer) {
                let _ = w.finish(0.0);
            }
        }
        for (stream, writer) in [self.microphone.take(), self.system_audio.take()]
            .into_iter()
            .flatten()
        {
            stream.stop();
            if let Ok(w) = Arc::try_unwrap(writer) {
                let _ = w.finish(0.0);
            }
        }
        if let Ok(writer) = Arc::try_unwrap(self.writer) {
            let _ = writer.finish(0.0);
        }
        let _ = std::fs::remove_dir_all(&self.folder.path);
    }

    /// The folder being recorded into.
    pub fn folder(&self) -> &Path {
        &self.folder.path
    }

    /// The description so far (for display).
    pub fn current_metadata(&self) -> RecordingMetadata {
        self.metadata(self.elapsed())
    }

    #[doc(hidden)]
    pub fn folder_path(&self) -> PathBuf {
        self.folder.path.clone()
    }
}
