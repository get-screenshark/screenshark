//! The ScreenCaptureKit stream: the screen as BGRA frames without the cursor, and optionally
//! the computer's sound and a microphone on the same stream (as the Swift app captured them).
//! A stream can also be for sound alone (some apps' sound, see `crate::app_audio`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFArray, CGRect};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use crate::CaptureError;
use crate::clock::host_from_media;
use crate::pcm;

/// `kCVPixelFormatType_32BGRA`.
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// What the stream captures.
pub(crate) struct StreamConfig {
    pub filter: Retained<SCContentFilter>,
    /// Part of the display to capture, in points relative to it (an area recording).
    pub source_rect: Option<CGRect>,
    /// Output size in pixels.
    pub width: usize,
    pub height: usize,
    pub frame_rate: u32,
    pub system_audio: bool,
    /// A microphone's AVCaptureDevice unique ID.
    pub microphone: Option<String>,
}

type Frames = Box<dyn Fn(&CMSampleBuffer) + Send + Sync>;
type Samples = Box<dyn Fn(f64, &[f32]) + Send + Sync>;

/// Where the stream's samples go.
pub(crate) struct Handlers {
    /// Each complete screen frame; `None` for a stream kept for its sound.
    pub screen: Option<Frames>,
    /// The computer's sound, stereo.
    pub system: Option<Samples>,
    /// The microphone, mono.
    pub microphone: Option<Samples>,
}

pub(crate) struct Ivars {
    handlers: Handlers,
    ended: Arc<AtomicBool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Output` doesn't implement Drop.
    #[unsafe(super = NSObject)]
    #[name = "OSCScreenStreamOutput"]
    #[ivars = Ivars]
    pub(crate) struct Output;

    // SAFETY: no requirements.
    unsafe impl NSObjectProtocol for Output {}

    // SAFETY: the signatures are ScreenCaptureKit's.
    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            // SAFETY: reading a valid sample.
            if !unsafe { sample.is_valid() } {
                return;
            }
            // A pool per sample: the queue drains its own only when it goes idle, which a
            // 60 fps stream rarely lets it do, so each frame's autoreleased objects would pile up.
            objc2::rc::autoreleasepool(|_| {
                let handlers = &self.ivars().handlers;
                match kind {
                    SCStreamOutputType::Screen => {
                        if let Some(screen) = &handlers.screen
                            && is_complete(sample)
                        {
                            screen(sample);
                        }
                    }
                    SCStreamOutputType::Audio => deliver(handlers.system.as_ref(), sample, 2),
                    SCStreamOutputType::Microphone => {
                        deliver(handlers.microphone.as_ref(), sample, 1)
                    }
                    _ => {}
                }
            });
        }
    }

    // SAFETY: the signature is ScreenCaptureKit's.
    unsafe impl SCStreamDelegate for Output {
        /// A closed window, an unplugged display or the system's Stop button.
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, _error: &NSError) {
            self.ivars().ended.store(true, Ordering::Relaxed);
        }
    }
);

impl Output {
    fn new(handlers: Handlers, ended: Arc<AtomicBool>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { handlers, ended });
        // SAFETY: NSObject's plain initializer.
        unsafe { msg_send![super(this), init] }
    }
}

fn deliver(handler: Option<&Samples>, sample: &CMSampleBuffer, channels: usize) {
    let Some(handler) = handler else {
        return;
    };
    // SAFETY: reading a valid sample's timestamp.
    let host = host_from_media(unsafe { sample.presentation_time_stamp() });
    if let Some(samples) = pcm::samples(sample, channels) {
        handler(host, &samples);
    }
}

/// Whether a screen sample is a whole new frame (ScreenCaptureKit also sends idle and
/// blank ones).
fn is_complete(sample: &CMSampleBuffer) -> bool {
    // SAFETY: reading a valid sample; the attachments array is a CFArray of CFDictionaries,
    // toll-free bridged to their Foundation types.
    unsafe {
        if sample.image_buffer().is_none() {
            return false;
        }
        let Some(attachments) = sample.sample_attachments_array(false) else {
            return false;
        };
        let attachments: &CFArray = &attachments;
        let array =
            &*(attachments as *const CFArray).cast::<NSArray<NSDictionary<NSString, AnyObject>>>();
        let Some(info) = array.firstObject() else {
            return false;
        };
        info.objectForKey(SCStreamFrameInfoStatus)
            .and_then(|s| s.downcast::<NSNumber>().ok())
            .is_some_and(|s| s.integerValue() == SCFrameStatus::Complete.0)
    }
}

/// A running capture.
pub(crate) struct ScreenStream {
    stream: Retained<SCStream>,
    output: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
    ended: Arc<AtomicBool>,
    kinds: Vec<SCStreamOutputType>,
}

// SAFETY: SCStream may be started and stopped from any thread; `Output` only reads its
// ivars, whose closures are Send + Sync.
unsafe impl Send for ScreenStream {}

fn wait(start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes nil or a valid error.
        let result = match unsafe { error.as_ref() } {
            None => Ok(()),
            Some(e) => Err(e.localizedDescription().to_string()),
        };
        let _ = tx.send(result);
    });
    start(&done);
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "ScreenCaptureKit didn't answer".to_string())?
}

impl ScreenStream {
    /// Starts capturing.
    pub fn start(config: StreamConfig, handlers: Handlers) -> Result<Self, CaptureError> {
        let ended = Arc::new(AtomicBool::new(false));
        // The screen output even for sound alone: without one, ScreenCaptureKit complains about
        // every frame it has nowhere to send.
        let mut kinds = vec![SCStreamOutputType::Screen];
        if handlers.system.is_some() {
            kinds.push(SCStreamOutputType::Audio);
        }
        if handlers.microphone.is_some() {
            kinds.push(SCStreamOutputType::Microphone);
        }
        let output = Output::new(handlers, ended.clone());
        let queue = DispatchQueue::new("screenshark.screen", None);
        // SAFETY: ScreenCaptureKit calls with valid objects; the output and queue live as long
        // as the stream (they're kept in `Self`).
        unsafe {
            let c = SCStreamConfiguration::new();
            c.setWidth(config.width);
            c.setHeight(config.height);
            if let Some(r) = config.source_rect {
                c.setSourceRect(r);
            }
            c.setMinimumFrameInterval(CMTime::new(1, config.frame_rate as i32));
            c.setQueueDepth(8);
            c.setPixelFormat(BGRA);
            c.setColorSpaceName(kCGColorSpaceSRGB);
            // The editor redraws a smoothed cursor, so keep it out of the video.
            c.setShowsCursor(false);
            c.setCapturesAudio(config.system_audio);
            c.setExcludesCurrentProcessAudio(true);
            c.setSampleRate(48_000);
            c.setChannelCount(2);
            if let Some(mic) = &config.microphone {
                c.setCaptureMicrophone(true);
                c.setMicrophoneCaptureDeviceID(Some(&NSString::from_str(mic)));
            }
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &config.filter,
                &c,
                Some(ProtocolObject::from_ref(&*output)),
            );
            for &kind in &kinds {
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*output),
                        kind,
                        Some(&queue),
                    )
                    .map_err(|e| CaptureError::Capture(e.localizedDescription().to_string()))?;
            }
            wait(|done| stream.startCaptureWithCompletionHandler(Some(done)))
                .map_err(CaptureError::Capture)?;
            Ok(Self {
                stream,
                output,
                _queue: queue,
                ended,
                kinds,
            })
        }
    }

    /// Whether the source went away (a closed window, an unplugged display).
    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    /// Captures what `filter` picks from now on.
    pub fn update_filter(&self, filter: &SCContentFilter) -> Result<(), CaptureError> {
        // SAFETY: a plain call on the live stream.
        wait(|done| unsafe {
            self.stream
                .updateContentFilter_completionHandler(filter, Some(done))
        })
        .map_err(CaptureError::Capture)
    }

    pub fn stop(self) {
        // SAFETY: plain calls on the live stream.
        unsafe {
            let _ = wait(|done| self.stream.stopCaptureWithCompletionHandler(Some(done)));
            // Let go of the output, so the stream doesn't keep it and its writers alive.
            for &kind in &self.kinds {
                let _ = self
                    .stream
                    .removeStreamOutput_type_error(ProtocolObject::from_ref(&*self.output), kind);
            }
        }
    }
}
