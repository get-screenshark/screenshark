//! One recording on Windows: the screen capture and its video writer, the cursor and input
//! events, the camera and audio tracks, and the files that describe them, laid out as the Mac
//! app's recordings are.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use screenshark_capture::{
    CursorLibrary, EventLog, RecordingClock, RecordingFolder, VideoWriter, now,
};
use screenshark_core::package::{RecordingMetadata, Timestamp};
use screenshark_core::{Point, Rect, Size};
use screenshark_raster::Image;

use crate::AudioWriter;
use crate::CaptureError;
use crate::audio::{AudioSource, AudioStream};
use crate::camera::{CAMERA_FPS, CameraStream};
use crate::cursor::CursorTracker;
use crate::focus::FocusTracker;
use crate::input::InputMonitor;
use crate::screen::{ScreenSink, ScreenStream, Source};
use crate::sources::{self, PixelRect};

/// What to record (handles and rectangles from [`crate::sources`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Display(isize),
    Window(isize),
    /// Part of a display, in physical desktop pixels.
    Area {
        display: isize,
        rect: PixelRect,
    },
}

/// How to record.
#[derive(Debug, Clone)]
pub struct RecordingOptions {
    pub target: Target,
    pub frame_rate: u32,
    /// The camera to record too (a [`crate::Camera`] id).
    pub camera: Option<String>,
    /// Highest camera resolution to record (720, 1080, 1440 or 2160).
    pub max_camera_height: u32,
    /// The microphone to record ([`AudioSource::Microphone`]), if any.
    pub microphone: Option<AudioSource>,
    /// The computer's sound to record ([`AudioSource::System`] or one app), if any.
    pub system_audio: Option<AudioSource>,
}

impl RecordingOptions {
    /// Records `target` at 60 fps with no camera or audio.
    pub fn new(target: Target) -> Self {
        Self {
            target,
            frame_rate: 60,
            camera: None,
            max_camera_height: 1080,
            microphone: None,
            system_audio: None,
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

/// Shared with the capture thread.
struct Sink {
    writer: Arc<VideoWriter>,
    first_frame: Option<mpsc::Sender<(u32, u32)>>,
}

impl ScreenSink for Sink {
    fn frame(&mut self, host: f64, image: Image) {
        if let Some(tx) = self.first_frame.take() {
            let _ = tx.send((image.width, image.height));
        }
        self.writer.frame(host, image);
    }
}

/// What a target resolves to.
struct Resolved {
    source: Source,
    crop: Option<PixelRect>,
    /// Top-left of the recorded region, in physical desktop pixels.
    origin: (i32, i32),
    scale: f64,
    name: String,
    follow: Option<isize>,
}

fn resolve(target: Target) -> Result<Resolved, CaptureError> {
    let display = |id: isize| {
        sources::displays()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| CaptureError::Capture("that display is no longer connected".into()))
    };
    match target {
        Target::Display(id) => {
            let d = display(id)?;
            Ok(Resolved {
                source: Source::Monitor(id),
                crop: None,
                origin: (d.bounds.x, d.bounds.y),
                scale: d.scale,
                name: d.name,
                follow: None,
            })
        }
        Target::Window(id) => {
            let frame = sources::window_frame(id)
                .ok_or_else(|| CaptureError::Capture("that window has closed".into()))?;
            let pid = {
                let mut pid = 0u32;
                // SAFETY: writes one u32.
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                        windows::Win32::Foundation::HWND(id as *mut std::ffi::c_void),
                        Some(&mut pid),
                    )
                };
                pid
            };
            Ok(Resolved {
                source: Source::Window(id),
                crop: None,
                origin: (frame.x, frame.y),
                scale: sources::monitor_scale(sources::display_of_window(id)),
                name: sources::process_name(pid).unwrap_or_else(|| "Window".into()),
                follow: Some(id),
            })
        }
        Target::Area { display: id, rect } => {
            let d = display(id)?;
            let inside = rect
                .intersection(&d.bounds)
                .ok_or_else(|| CaptureError::Capture("the area is off the display".into()))?;
            Ok(Resolved {
                source: Source::Monitor(id),
                crop: Some(PixelRect {
                    x: inside.x - d.bounds.x,
                    y: inside.y - d.bounds.y,
                    width: inside.width,
                    height: inside.height,
                }),
                origin: (inside.x, inside.y),
                scale: d.scale,
                name: "Area".into(),
                follow: None,
            })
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
    cursor: Option<CursorTracker>,
    /// Clicks and keys; `None` if Windows refused the hooks.
    input: Option<InputMonitor>,
    /// Keyboard focus and the caret; `None` without UI Automation.
    focus: Option<FocusTracker>,
    is_window: bool,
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
}

impl Recording {
    /// Starts capturing `options.target` and waits for its first frame, ready to
    /// [`start`](Self::start). Files go to `folder`.
    pub fn prepare(folder: &Path, options: &RecordingOptions) -> Result<Self, CaptureError> {
        std::fs::create_dir_all(folder).map_err(|e| CaptureError::Io(e.to_string()))?;
        let r = resolve(options.target)?;
        let scale = r.scale;
        let to_points = |px: i32| f64::from(px) / scale;

        let clock = Arc::new(RecordingClock::new());
        let events = Arc::new(EventLog::new(
            clock.clone(),
            Point::new(to_points(r.origin.0), to_points(r.origin.1)),
        ));
        let cursors = Arc::new(Mutex::new(CursorLibrary::new(folder.join("cursors"))));
        let writer = Arc::new(VideoWriter::new(
            folder.join("screen.mov"),
            options.frame_rate,
            clock.clone(),
        ));
        let (first_tx, first_rx) = mpsc::channel();
        let sink = Sink {
            writer: writer.clone(),
            first_frame: Some(first_tx),
        };
        let stream = ScreenStream::start(r.source, r.crop, options.frame_rate, sink)?;
        let (w, h) = first_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| CaptureError::Stream("no frames from the screen capture".into()))?;

        let meta = RecordingMetadata {
            version: 1,
            created_at: Timestamp::now(),
            duration: 0.0,
            capture_rect: Rect::new(
                to_points(r.origin.0),
                to_points(r.origin.1),
                f64::from(w) / scale,
                f64::from(h) / scale,
            ),
            point_scale: scale,
            screen_size: Size::new(f64::from(w & !1), f64::from(h & !1)),
            frame_rate: options.frame_rate,
            display_id: None,
            window_id: None,
            source_name: r.name,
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
        let cursor = CursorTracker::start(events.clone(), cursors.clone(), scale, r.follow);
        let input = InputMonitor::start(events.clone(), scale);
        let focus = FocusTracker::start(events.clone(), scale);
        meta.focus_tracked = Some(focus.is_some());
        Ok(Self {
            folder: RecordingFolder::new(folder),
            clock,
            events,
            cursors,
            writer,
            stream: Some(stream),
            cursor: Some(cursor),
            input,
            focus,
            is_window: r.follow.is_some(),
            meta,
            state: State::Prepared,
            snapshots: None,
            markers: Vec::new(),
            camera,
            microphone,
            system_audio,
        })
    }

    /// Whether the source went away (the recorded window closed).
    pub fn source_ended(&self) -> bool {
        self.stream.as_ref().is_some_and(ScreenStream::has_ended)
    }

    /// Whether this records a single window.
    pub fn is_window(&self) -> bool {
        self.is_window
    }

    /// The microphone's latest peak level (0…1), for a level meter.
    pub fn microphone_level(&self) -> Option<f32> {
        self.microphone.as_ref().map(|(s, _)| s.level())
    }

    /// Whether clicks and keys are being recorded.
    pub fn records_input(&self) -> bool {
        self.input.is_some()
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

    fn stop_capture(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.stop();
        }
        if let Some(cursor) = self.cursor.take() {
            cursor.stop();
        }
        if let Some(input) = self.input.take() {
            input.stop();
        }
        if let Some(focus) = self.focus.take() {
            focus.stop();
        }
    }

    /// Stops capture and writes the final files; returns their description.
    pub fn stop(mut self) -> Result<RecordingMetadata, CaptureError> {
        // Freeze the clock so late frames are dropped.
        let t = now();
        self.clock.pause(t);
        let duration = self.clock.elapsed(t);
        self.stop_snapshots();
        self.stop_capture();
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
        self.stop_capture();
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
