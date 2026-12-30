//! The sound of only some apps, as the Swift app recorded it: a second, sound-only stream whose
//! filter includes just those apps (the screen's stream then records no sound). Apps are
//! chosen by bundle identifier, so their helper processes (`com.google.Chrome.helper`, which
//! is where a browser's sound comes from) count too, and the filter follows them as they open
//! and quit during the recording.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::NSArray;
use objc2_screen_capture_kit::{SCContentFilter, SCRunningApplication};
use screenshark_core::Rect;

use crate::CaptureError;
use crate::screen::{Handlers, ScreenStream, StreamConfig};
use crate::sources;

/// How often the running apps are looked at again.
const WATCH: Duration = Duration::from_secs(1);

type Samples = Arc<dyn Fn(f64, &[f32]) + Send + Sync>;

/// Whether an app with `bundle` belongs to one of `chosen` (it is one, or one's helper).
pub(crate) fn belongs(bundle: &str, chosen: &[String]) -> bool {
    chosen.iter().any(|c| {
        !c.is_empty()
            && (bundle == c
                || bundle
                    .strip_prefix(c.as_str())
                    .is_some_and(|rest| rest.starts_with('.')))
    })
}

/// What's recorded now: the stream (once one of the apps runs) and the processes it includes.
struct Capture {
    stream: Option<ScreenStream>,
    pids: Vec<i32>,
}

/// Some apps' sound, while it runs.
pub(crate) struct AppAudio {
    capture: Arc<Mutex<Capture>>,
    stop: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

impl AppAudio {
    /// Starts recording the sound of the apps `bundles` (and their helpers) through `samples`
    /// (stereo, 48 kHz), from the display under `near` (global points).
    pub fn start(
        bundles: Vec<String>,
        near: Rect,
        samples: impl Fn(f64, &[f32]) + Send + Sync + 'static,
    ) -> Result<Self, CaptureError> {
        let samples: Samples = Arc::new(samples);
        let capture = Arc::new(Mutex::new(Capture {
            stream: None,
            pids: Vec::new(),
        }));
        // The first look decides whether the recording can start.
        refresh(&bundles, near, &samples, &capture)?;
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (capture, stop) = (capture.clone(), stop.clone());
            std::thread::Builder::new()
                .name("app-audio".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::park_timeout(WATCH);
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        // Later failures keep what's recording. A pool per look: this thread
                        // has none.
                        objc2::rc::autoreleasepool(|_| {
                            let _ = refresh(&bundles, near, &samples, &capture);
                        });
                    }
                })
                .map_err(|e| CaptureError::Capture(e.to_string()))?
        };
        Ok(Self {
            capture,
            stop,
            watcher: Some(watcher),
        })
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.watcher.take() {
            w.thread().unpark();
            let _ = w.join();
        }
        let stream = self
            .capture
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stream
            .take();
        if let Some(s) = stream {
            s.stop();
        }
    }
}

/// Points the stream at the chosen apps running now, starting it once there are any.
fn refresh(
    bundles: &[String],
    near: Rect,
    samples: &Samples,
    capture: &Mutex<Capture>,
) -> Result<(), CaptureError> {
    // Hidden and minimized apps play sound too.
    let content = sources::shareable_with(true, false)?;
    // SAFETY: plain reads of ScreenCaptureKit's objects, and its documented initializer.
    unsafe {
        let own = std::process::id() as i32;
        let apps: Vec<Retained<SCRunningApplication>> = content
            .applications()
            .iter()
            .filter(|a| a.processID() != own && belongs(&a.bundleIdentifier().to_string(), bundles))
            .collect();
        let mut pids: Vec<i32> = apps.iter().map(|a| a.processID()).collect();
        pids.sort_unstable();
        let mut capture = capture.lock().unwrap_or_else(PoisonError::into_inner);
        // A stream ScreenCaptureKit stopped (its display went away) is started again.
        if capture.stream.as_ref().is_some_and(ScreenStream::has_ended) {
            if let Some(s) = capture.stream.take() {
                s.stop();
            }
            capture.pids.clear();
        }
        if pids == capture.pids && (capture.stream.is_some() || pids.is_empty()) {
            return Ok(());
        }
        // The display under the recording, as the Swift app chose it (any display hears the
        // same sound).
        let displays = content.displays();
        let display = displays
            .iter()
            .find(|d| {
                let f = d.frame();
                near.x < f.origin.x + f.size.width
                    && f.origin.x < near.x + near.w
                    && near.y < f.origin.y + f.size.height
                    && f.origin.y < near.y + near.h
            })
            .or_else(|| displays.firstObject())
            .ok_or_else(|| CaptureError::Capture("no display to record sound from".into()))?;
        let filter = SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::from_retained_slice(&apps),
            &NSArray::new(),
        );
        match &capture.stream {
            Some(stream) => stream.update_filter(&filter)?,
            // None of them is running yet: nothing to hear.
            None if pids.is_empty() => {}
            None => {
                let samples = samples.clone();
                capture.stream = Some(ScreenStream::start(
                    StreamConfig {
                        filter,
                        source_rect: None,
                        // The smallest picture, as rarely as allowed: only its sound is kept.
                        width: 2,
                        height: 2,
                        frame_rate: 1,
                        system_audio: true,
                        microphone: None,
                    },
                    Handlers {
                        screen: None,
                        system: Some(Box::new(move |host, s| samples(host, s))),
                        microphone: None,
                    },
                )?);
            }
        }
        capture.pids = pids;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::belongs;

    #[test]
    fn apps_and_their_helpers() {
        let chosen = vec!["com.google.Chrome".to_string(), "com.spotify.client".into()];
        assert!(belongs("com.google.Chrome", &chosen));
        assert!(belongs("com.google.Chrome.helper", &chosen));
        assert!(belongs("com.google.Chrome.helper.Renderer", &chosen));
        assert!(belongs("com.spotify.client", &chosen));
        assert!(!belongs("com.google.Chromecast", &chosen));
        assert!(!belongs("com.google", &chosen));
        assert!(!belongs("org.mozilla.firefox", &chosen));
        assert!(!belongs("anything", &[String::new()]));
    }
}
