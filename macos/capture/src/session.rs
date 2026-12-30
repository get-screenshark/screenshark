//! One recording on macOS: the ScreenCaptureKit stream and its video track, the audio tracks,
//! the cursor and input events, and the files that describe them, laid out as the Swift app's
//! recordings were.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSArray;
use objc2_screen_capture_kit::{SCContentFilter, SCWindow};
use screenshark_capture::{CursorLibrary, EventLog, RecordingClock, RecordingFolder, now};
use screenshark_core::package::{RecordingMetadata, Timestamp};
use screenshark_core::{Point, Rect, Size};

use crate::app_audio::AppAudio;
use crate::camera::{self, CAMERA_FPS, CameraSession, CameraStream};
use crate::cursor::CursorTracker;
use crate::focus::FocusTracker;
use crate::input::InputMonitor;
use crate::screen::{Handlers, ScreenStream, StreamConfig};
use crate::sources::{self, display_scale};
use crate::track::{Codec, VideoTrack};
use crate::{AudioWriter, CaptureError};

/// What to record (ids from [`crate::sources`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    Display(u32),
    Window(u32),
    /// Part of a display, in global points.
    Area {
        display: u32,
        rect: Rect,
    },
}

/// How to record.
#[derive(Debug, Clone)]
pub struct RecordingOptions {
    pub target: Target,
    pub frame_rate: u32,
    pub codec: Codec,
    /// The camera to record too (an AVCaptureDevice unique ID).
    pub camera: Option<String>,
    /// Highest camera resolution to record (720, 1080, 1440 or 2160).
    pub max_camera_height: u32,
    /// The microphone to record (an AVCaptureDevice unique ID), if any.
    pub microphone: Option<String>,
    /// Record the computer's sound.
    pub system_audio: bool,
    /// Record only these apps' sound (bundle identifiers; their helpers count too). `None`
    /// records every app's.
    pub system_audio_apps: Option<Vec<String>>,
    /// More windows to keep out of a display or area recording (the app's own are always
    /// left out).
    pub exclude_windows: Vec<u32>,
    /// Keep the desktop's icons (Finder's windows below the others) out of display and area
    /// recordings.
    pub exclude_desktop_icons: bool,
}

impl RecordingOptions {
    /// Records `target` at 60 fps in HEVC, with no audio.
    pub fn new(target: Target) -> Self {
        Self {
            target,
            frame_rate: 60,
            codec: Codec::Hevc,
            camera: None,
            max_camera_height: 1080,
            microphone: None,
            system_audio: false,
            system_audio_apps: None,
            exclude_windows: Vec::new(),
            exclude_desktop_icons: false,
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

/// What a target resolves to.
struct Resolved {
    filter: Retained<SCContentFilter>,
    source_rect: Option<CGRect>,
    /// The recorded region, in global points.
    rect: Rect,
    scale: f64,
    name: String,
    display_id: Option<u32>,
    window_id: Option<u32>,
}

fn cg_rect(r: Rect) -> CGRect {
    CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h))
}

fn resolve(options: &RecordingOptions) -> Result<Resolved, CaptureError> {
    let content = sources::shareable(false)?;
    // SAFETY: plain reads of ScreenCaptureKit's objects, and its documented initializers.
    unsafe {
        let displays = content.displays();
        let display = |id: u32| {
            displays
                .iter()
                .find(|d| d.displayID() == id)
                .ok_or_else(|| CaptureError::Capture("that display is no longer connected".into()))
        };
        // The app's own windows, and any others asked for, stay out of display recordings.
        let own = std::process::id() as i32;
        let excluded: Vec<Retained<SCWindow>> = content
            .windows()
            .iter()
            .filter(|w| {
                let app = w.owningApplication();
                app.as_ref().is_some_and(|a| a.processID() == own)
                    || options.exclude_windows.contains(&w.windowID())
                    || (options.exclude_desktop_icons
                        && w.windowLayer() < 0
                        && app.is_some_and(|a| {
                            a.bundleIdentifier().to_string() == "com.apple.finder"
                        }))
            })
            .collect();
        let excluded = NSArray::from_retained_slice(&excluded);
        let display_filter = |d: &objc2_screen_capture_kit::SCDisplay| {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                d,
                &excluded,
            )
        };
        let names = |id: u32| {
            sources::displays()
                .ok()
                .and_then(|ds| ds.into_iter().find(|d| d.id == id))
                .map_or_else(|| format!("Display {id}"), |d| d.name)
        };
        match options.target {
            Target::Display(id) => {
                let d = display(id)?;
                let f = d.frame();
                Ok(Resolved {
                    filter: display_filter(&d),
                    source_rect: None,
                    rect: Rect::new(f.origin.x, f.origin.y, f.size.width, f.size.height),
                    scale: display_scale(id),
                    name: names(id),
                    display_id: Some(id),
                    window_id: None,
                })
            }
            Target::Area { display: id, rect } => {
                let d = display(id)?;
                let f = d.frame();
                let bounds = Rect::new(f.origin.x, f.origin.y, f.size.width, f.size.height);
                let inside = intersection(rect, bounds)
                    .ok_or_else(|| CaptureError::Capture("the area is off the display".into()))?;
                Ok(Resolved {
                    filter: display_filter(&d),
                    source_rect: Some(cg_rect(Rect::new(
                        inside.x - bounds.x,
                        inside.y - bounds.y,
                        inside.w,
                        inside.h,
                    ))),
                    rect: inside,
                    scale: display_scale(id),
                    name: "Area".into(),
                    display_id: Some(id),
                    window_id: None,
                })
            }
            Target::Window(id) => {
                let w = content
                    .windows()
                    .iter()
                    .find(|w| w.windowID() == id)
                    .ok_or_else(|| CaptureError::Capture("that window has closed".into()))?;
                let info = sources::window(&w)
                    .ok_or_else(|| CaptureError::Capture("that window can't be recorded".into()))?;
                // The display the window is mostly on sets the pixel scale.
                let center = (
                    info.frame.x + info.frame.w / 2.0,
                    info.frame.y + info.frame.h / 2.0,
                );
                let scale = displays
                    .iter()
                    .find(|d| {
                        let f = d.frame();
                        center.0 >= f.origin.x
                            && center.0 < f.origin.x + f.size.width
                            && center.1 >= f.origin.y
                            && center.1 < f.origin.y + f.size.height
                    })
                    .map_or(2.0, |d| display_scale(d.displayID()));
                Ok(Resolved {
                    filter: SCContentFilter::initWithDesktopIndependentWindow(
                        SCContentFilter::alloc(),
                        &w,
                    ),
                    source_rect: None,
                    rect: info.frame,
                    scale,
                    name: info.app,
                    display_id: None,
                    window_id: Some(id),
                })
            }
        }
    }
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// A recording in progress.
pub struct Recording {
    folder: RecordingFolder,
    clock: Arc<RecordingClock>,
    events: Arc<EventLog>,
    cursors: Arc<Mutex<CursorLibrary>>,
    screen: Arc<VideoTrack>,
    stream: Option<ScreenStream>,
    /// Some apps' sound, from a stream of its own.
    app_audio: Option<AppAudio>,
    cursor: Option<CursorTracker>,
    /// Clicks and keys; `None` without Input Monitoring permission.
    input: Option<InputMonitor>,
    /// Keyboard focus and the caret; `None` without Accessibility permission.
    focus: Option<FocusTracker>,
    /// The camera and its track, when recording one.
    camera: Option<(CameraStream, Arc<VideoTrack>)>,
    is_window: bool,
    meta: RecordingMetadata,
    state: State,
    snapshots: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    /// Flags added while recording (recording time, s).
    markers: Vec<f64>,
    microphone: Option<Arc<AudioWriter>>,
    system_audio: Option<Arc<AudioWriter>>,
    /// The microphone's latest peak (0…1, as f32 bits), for a level meter.
    microphone_level: Arc<std::sync::atomic::AtomicU32>,
}

impl Recording {
    /// Starts capturing `options.target` and waits for its first frame, ready to
    /// [`start`](Self::start). Files go to `folder`.
    pub fn prepare(folder: &Path, options: &RecordingOptions) -> Result<Self, CaptureError> {
        std::fs::create_dir_all(folder).map_err(|e| CaptureError::Io(e.to_string()))?;
        let r = resolve(options)?;
        let even = |points: f64| ((points * r.scale).round() as u32) & !1;
        let (width, height) = (even(r.rect.w).max(2), even(r.rect.h).max(2));

        let clock = Arc::new(RecordingClock::new());
        let events = Arc::new(EventLog::new(clock.clone(), Point::new(r.rect.x, r.rect.y)));
        let cursors = Arc::new(Mutex::new(CursorLibrary::new(folder.join("cursors"))));
        let screen = Arc::new(VideoTrack::new(
            &folder.join("screen.mov"),
            width,
            height,
            options.frame_rate,
            options.codec,
            clock.clone(),
        )?);
        let audio = |file: &str, channels: u16| {
            Arc::new(AudioWriter::new(folder.join(file), channels, clock.clone()))
        };
        let microphone = options
            .microphone
            .as_ref()
            .map(|_| audio("microphone.m4a", 1));
        let system_audio = options.system_audio.then(|| audio("system.m4a", 2));
        let level = Arc::new(std::sync::atomic::AtomicU32::new(0));
        // Only some apps' sound comes from a second stream; the screen's then records none.
        let app_audio_apps = options
            .system_audio_apps
            .clone()
            .filter(|_| options.system_audio);
        let screen_audio = system_audio.clone().filter(|_| app_audio_apps.is_none());

        let (first_tx, first_rx) = mpsc::channel();
        let first = Mutex::new(Some(first_tx));
        let track = screen.clone();
        let handlers = Handlers {
            screen: Some(Box::new(move |sample| {
                if let Some(tx) = first.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    let _ = tx.send(());
                }
                track.sample(sample);
            })),
            system: screen_audio.map(|w| {
                Box::new(move |host: f64, samples: &[f32]| w.samples(host, samples))
                    as Box<dyn Fn(f64, &[f32]) + Send + Sync>
            }),
            microphone: microphone.clone().map(|w| {
                let level = level.clone();
                Box::new(move |host: f64, samples: &[f32]| {
                    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    level.store(peak.to_bits(), Ordering::Relaxed);
                    w.samples(host, samples);
                }) as Box<dyn Fn(f64, &[f32]) + Send + Sync>
            }),
        };
        let stream = ScreenStream::start(
            StreamConfig {
                filter: r.filter,
                source_rect: r.source_rect,
                width: width as usize,
                height: height as usize,
                frame_rate: options.frame_rate,
                system_audio: options.system_audio && app_audio_apps.is_none(),
                microphone: options.microphone.clone(),
            },
            handlers,
        )?;
        if first_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            stream.stop();
            return Err(CaptureError::Stream(
                "no frames from the screen capture".into(),
            ));
        }
        let app_audio = match (app_audio_apps, &system_audio) {
            (Some(apps), Some(writer)) => {
                let writer = writer.clone();
                match AppAudio::start(apps, r.rect, move |host, samples| {
                    writer.samples(host, samples)
                }) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        stream.stop();
                        return Err(e);
                    }
                }
            }
            _ => None,
        };

        let meta = RecordingMetadata {
            version: 1,
            created_at: Timestamp::now(),
            duration: 0.0,
            capture_rect: r.rect,
            point_scale: r.scale,
            screen_size: Size::new(f64::from(width), f64::from(height)),
            frame_rate: options.frame_rate,
            display_id: r.display_id,
            window_id: r.window_id,
            source_name: r.name,
            focus_tracked: None,
            markers: None,
            screen_file: "screen.mov".into(),
            camera_file: None,
            microphone_file: microphone.as_ref().map(|_| "microphone.m4a".into()),
            system_audio_file: system_audio.as_ref().map(|_| "system.m4a".into()),
            events_file: "events.json".into(),
            cursors_file: "cursors.json".into(),
        };
        // The camera, recorded to its own file on the same clock.
        let camera = match &options.camera {
            Some(id) => {
                let codec = options.codec;
                let track_clock = clock.clone();
                let path = folder.join("camera.mov");
                match camera::record(id, options.max_camera_height, |(w, h)| {
                    Ok(Arc::new(VideoTrack::new(
                        &path,
                        w & !1,
                        h & !1,
                        CAMERA_FPS,
                        codec,
                        track_clock,
                    )?))
                }) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        stream.stop();
                        if let Some(a) = app_audio {
                            a.stop();
                        }
                        return Err(e);
                    }
                }
            }
            None => None,
        };
        let mut meta = meta;
        if camera.is_some() {
            meta.camera_file = Some("camera.mov".into());
        }
        let cursor = CursorTracker::start(events.clone(), cursors.clone(), r.window_id);
        let input = InputMonitor::start(events.clone());
        let focus = FocusTracker::start(events.clone());
        meta.focus_tracked = Some(focus.is_some());
        Ok(Self {
            folder: RecordingFolder::new(folder),
            clock,
            events,
            cursors,
            screen,
            stream: Some(stream),
            app_audio,
            cursor: Some(cursor),
            input,
            focus,
            camera,
            is_window: r.window_id.is_some(),
            meta,
            state: State::Prepared,
            snapshots: None,
            markers: Vec::new(),
            microphone,
            system_audio,
            microphone_level: level,
        })
    }

    /// Whether the source went away (the recorded window closed, the display was unplugged,
    /// or the system's own Stop button was used).
    /// The recorded camera's session, to show its picture while it's recorded.
    pub fn camera(&self) -> Option<CameraSession> {
        self.camera.as_ref().map(|(stream, _)| stream.session())
    }

    pub fn source_ended(&self) -> bool {
        self.stream.as_ref().is_some_and(ScreenStream::has_ended)
    }

    /// Whether this records a single window.
    pub fn is_window(&self) -> bool {
        self.is_window
    }

    /// Whether clicks and keys are being recorded.
    pub fn records_input(&self) -> bool {
        self.input.is_some()
    }

    /// The microphone's latest peak level (0…1), for a level meter.
    pub fn microphone_level(&self) -> Option<f32> {
        self.microphone
            .as_ref()
            .map(|_| f32::from_bits(self.microphone_level.load(Ordering::Relaxed)))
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
        self.screen.prime();
        if let Some((_, track)) = &self.camera {
            track.prime();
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
            self.screen.repeat(self.clock.elapsed(t));
            if let Some((_, track)) = &self.camera {
                track.repeat(self.clock.elapsed(t));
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
        if let Some(a) = self.app_audio.take() {
            a.stop();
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
        // Freeze the clock so late samples are dropped.
        let t = now();
        self.clock.pause(t);
        let duration = self.clock.elapsed(t);
        self.stop_snapshots();
        self.stop_capture();
        // Audio is optional too: a track that heard nothing is left out.
        let finish_audio = |track: Option<Arc<AudioWriter>>, file: &str| -> bool {
            let Some(writer) = track else {
                return false;
            };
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
            Some((stream, track)) => {
                stream.stop();
                matches!(track.finish(duration), Ok(Some(_)))
            }
            None => false,
        };
        let written = self
            .screen
            .finish(duration)?
            .ok_or(CaptureError::NothingRecorded)?;
        let mut meta = self.metadata(duration);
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
        if let Some((stream, track)) = self.camera.take() {
            stream.stop();
            let _ = track.finish(0.0);
        }
        for writer in [self.microphone.take(), self.system_audio.take()]
            .into_iter()
            .flatten()
        {
            if let Ok(w) = Arc::try_unwrap(writer) {
                let _ = w.finish(0.0);
            }
        }
        let _ = self.screen.finish(0.0);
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
