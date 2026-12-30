//! The camera with AVCaptureSession, as the Swift app recorded it: the largest format up to a
//! height that runs at 30 fps (landscape and 16:9 first), in the camera's own YUV, to a
//! hardware-encoded camera.mov on the recording clock. A running camera can also be shown live
//! in a view ([`CameraSession::show`]), drawn by macOS itself.

use std::sync::Arc;

use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_app_kit::NSView;
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceFormat, AVCaptureDeviceInput,
    AVCaptureOutput, AVCaptureSession, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVCaptureVideoPreviewLayer,
    AVLayerVideoGravityResizeAspectFill,
};
use objc2_core_foundation::CGRect;
use objc2_core_graphics::CGColor;
use objc2_core_media::{
    CMClock, CMClockOrTimebase, CMSampleBuffer, CMSyncConvertTime, CMTime,
    CMVideoFormatDescriptionGetDimensions,
};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_foundation::{NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString};
use screenshark_raster::Image;

use crate::CaptureError;
use crate::track::VideoTrack;

/// The camera's frame rate.
pub const CAMERA_FPS: u32 = 30;

/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`, the camera's own (for recording).
const YUV_420V: u32 = u32::from_be_bytes(*b"420v");
/// `kCVPixelFormatType_32BGRA` (for previews drawn by the app).
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

type OnFrame = Box<dyn Fn(&CMSampleBuffer, f64) + Send + Sync>;

pub(crate) struct Ivars {
    session: Retained<AVCaptureSession>,
    on_frame: OnFrame,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Frames` doesn't implement Drop.
    #[unsafe(super = NSObject)]
    #[name = "OSCCameraFrames"]
    #[ivars = Ivars]
    pub(crate) struct Frames;

    // SAFETY: no requirements.
    unsafe impl NSObjectProtocol for Frames {}

    // SAFETY: the signature is AVFoundation's.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Frames {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            // A pool per frame, as for the screen (see `crate::screen`).
            objc2::rc::autoreleasepool(|_| {
                let ivars = self.ivars();
                // Frames are stamped on the session's clock, which isn't always the host clock.
                // SAFETY: CoreMedia time conversion between live clocks.
                let host = unsafe {
                    let pts = sample.presentation_time_stamp();
                    match ivars.session.synchronizationClock() {
                        Some(clock) => {
                            let from: &CMClockOrTimebase = (*clock).as_ref();
                            let host_clock = CMClock::host_time_clock();
                            let to: &CMClockOrTimebase = (*host_clock).as_ref();
                            crate::clock::host_from_media(CMSyncConvertTime(pts, from, to))
                        }
                        None => crate::clock::host_from_media(pts),
                    }
                };
                (ivars.on_frame)(sample, host);
            });
        }
    }
);

/// A running camera.
pub struct CameraStream {
    session: Retained<AVCaptureSession>,
    /// Who gets its frames, when they're read.
    _frames: Option<(Retained<Frames>, DispatchRetained<DispatchQueue>)>,
    /// Frame size in pixels.
    pub size: (u32, u32),
}

// SAFETY: AVCaptureSession may be stopped from any thread.
unsafe impl Send for CameraStream {}

fn dimensions(format: &AVCaptureDeviceFormat) -> (u32, u32) {
    // SAFETY: reading a live format's description.
    let d = unsafe { CMVideoFormatDescriptionGetDimensions(&format.formatDescription()) };
    (d.width.max(0) as u32, d.height.max(0) as u32)
}

/// The best format up to `max_height` that runs at 30 fps.
fn best_format(
    device: &AVCaptureDevice,
    max_height: u32,
) -> Option<Retained<AVCaptureDeviceFormat>> {
    // SAFETY: plain reads of the device's formats.
    unsafe {
        device
            .formats()
            .iter()
            .filter(|f| {
                let (_, h) = dimensions(f);
                h <= max_height
                    && f.videoSupportedFrameRateRanges()
                        .iter()
                        .any(|r| r.maxFrameRate() >= 29.9 && r.minFrameRate() <= 30.0)
            })
            .max_by_key(|f| {
                let (w, h) = dimensions(f);
                let wide = (f64::from(w) / f64::from(h.max(1)) - 16.0 / 9.0).abs() < 0.05;
                (w >= h, wide, h)
            })
    }
}

impl CameraStream {
    /// Starts camera `id` (an AVCaptureDevice unique ID) at up to `max_height`, calling
    /// `on_frame` with each frame and its host time.
    pub fn start(
        id: &str,
        max_height: u32,
        on_frame: impl Fn(&CMSampleBuffer, f64) + Send + Sync + 'static,
    ) -> Result<Self, CaptureError> {
        Self::start_as(id, max_height, Some((YUV_420V, Box::new(on_frame))))
    }

    /// Starts camera `id` for a preview: `on_frame` gets each frame as BGRA, with its host time.
    pub fn preview(
        id: &str,
        max_height: u32,
        on_frame: impl Fn(f64, Image) + Send + Sync + 'static,
    ) -> Result<Self, CaptureError> {
        let on_frame: OnFrame = Box::new(move |sample, host| {
            if let Some(image) = bgra(sample) {
                on_frame(host, image);
            }
        });
        Self::start_as(id, max_height, Some((BGRA, on_frame)))
    }

    /// Starts camera `id` only to be shown ([`CameraSession::show`]): its frames aren't read.
    pub fn open(id: &str, max_height: u32) -> Result<Self, CaptureError> {
        Self::start_as(id, max_height, None)
    }

    /// The running session, to show its picture.
    pub fn session(&self) -> CameraSession {
        CameraSession(self.session.clone())
    }

    fn start_as(
        id: &str,
        max_height: u32,
        output: Option<(u32, OnFrame)>,
    ) -> Result<Self, CaptureError> {
        let fail = |what: &str| CaptureError::Stream(format!("camera: {what}"));
        // SAFETY: AVFoundation's documented setup sequence on live objects; the delegate and
        // its queue are kept for as long as the session runs.
        unsafe {
            let device = AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id))
                .ok_or_else(|| fail("that camera isn't connected"))?;
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|e| fail(&e.localizedDescription().to_string()))?;
            let session = AVCaptureSession::new();
            session.beginConfiguration();
            if !session.canAddInput(&input) {
                return Err(fail("can't use that camera"));
            }
            session.addInput(&input);
            // Setting the device's format after adding it overrides the session preset.
            if let Some(best) = best_format(&device, max_height)
                && device.lockForConfiguration().is_ok()
            {
                device.setActiveFormat(&best);
                device.setActiveVideoMinFrameDuration(CMTime::new(1, CAMERA_FPS as i32));
                device.unlockForConfiguration();
            }
            let Some((format, on_frame)) = output else {
                session.commitConfiguration();
                session.startRunning();
                return Ok(Self {
                    size: dimensions(&device.activeFormat()),
                    session,
                    _frames: None,
                });
            };
            let output = AVCaptureVideoDataOutput::new();
            let settings = NSDictionary::<NSString, AnyObject>::from_retained_objects(
                &[
                    &*(kCVPixelBufferPixelFormatTypeKey as *const objc2_core_foundation::CFString)
                        .cast::<NSString>(),
                ],
                &[NSNumber::numberWithUnsignedInt(format).into()],
            );
            output.setVideoSettings(Some(&settings));
            output.setAlwaysDiscardsLateVideoFrames(true);
            if !session.canAddOutput(&output) {
                return Err(fail("can't read that camera"));
            }
            session.addOutput(&output);
            session.commitConfiguration();
            let size = dimensions(&device.activeFormat());

            let frames = Frames::alloc().set_ivars(Ivars {
                session: session.clone(),
                on_frame,
            });
            let frames: Retained<Frames> = msg_send![super(frames), init];
            let queue = DispatchQueue::new("screenshark.camera", None);
            output.setSampleBufferDelegate_queue(
                Some(ProtocolObject::from_ref(&*frames)),
                Some(&queue),
            );
            session.startRunning();
            Ok(Self {
                session,
                _frames: Some((frames, queue)),
                size,
            })
        }
    }

    pub fn stop(self) {
        // SAFETY: a plain call on the live session.
        unsafe { self.session.stopRunning() };
    }
}

/// A running camera's session, to show its picture.
#[derive(Clone)]
pub struct CameraSession(Retained<AVCaptureSession>);

// SAFETY: the session is only passed along; it's shown on the main thread.
unsafe impl Send for CameraSession {}
unsafe impl Sync for CameraSession {}

/// A camera's picture shown in a view; it goes when dropped (on the main thread).
pub struct CameraView(Retained<AVCaptureVideoPreviewLayer>);

impl CameraSession {
    /// Shows the camera's picture in `view` over its content, filling `rect` (in the view's
    /// layer, points), mirrored, with corners of `radius` and a faint light edge. macOS draws
    /// it, frame by frame, without the app. Main thread only.
    pub fn show(&self, view: &NSView, rect: CGRect, radius: f64) -> Option<CameraView> {
        // SAFETY: plain calls on live objects, on the main thread (as the caller promises).
        unsafe {
            view.setWantsLayer(true);
            let host = view.layer()?;
            let layer = AVCaptureVideoPreviewLayer::layerWithSession(&self.0);
            if let Some(fill) = AVLayerVideoGravityResizeAspectFill {
                layer.setVideoGravity(fill);
            }
            if let Some(c) = layer.connection()
                && c.isVideoMirroringSupported()
            {
                c.setAutomaticallyAdjustsVideoMirroring(false);
                c.setVideoMirrored(true);
            }
            layer.setFrame(rect);
            layer.setCornerRadius(radius);
            layer.setMasksToBounds(true);
            layer.setBorderWidth(1.5);
            layer.setBorderColor(Some(&CGColor::new_generic_gray(1.0, 0.25)));
            host.addSublayer(&layer);
            Some(CameraView(layer))
        }
    }
}

impl Drop for CameraView {
    fn drop(&mut self) {
        self.0.removeFromSuperlayer();
    }
}

/// A BGRA frame's pixels, tightly packed.
fn bgra(sample: &CMSampleBuffer) -> Option<Image> {
    // SAFETY: the buffer is locked while it's read, within its rows.
    unsafe {
        let buffer = sample.image_buffer()?;
        if CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return None;
        }
        let (w, h) = (
            CVPixelBufferGetWidth(&buffer),
            CVPixelBufferGetHeight(&buffer),
        );
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let image = (!base.is_null()).then(|| {
            let mut bytes = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                bytes.extend_from_slice(std::slice::from_raw_parts(base.add(row * stride), w * 4));
            }
            Image {
                width: w as u32,
                height: h as u32,
                bytes,
            }
        });
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
        image
    }
}

/// A camera recorded to a video track, once it has sent its first frame (cameras take a
/// moment to wake up, up to a few seconds the first time; the recording should start with a
/// picture, as the screen's does).
pub(crate) fn record(
    id: &str,
    max_height: u32,
    track: impl FnOnce((u32, u32)) -> Result<Arc<VideoTrack>, CaptureError>,
) -> Result<(CameraStream, Arc<VideoTrack>), CaptureError> {
    // The track's size comes from the format the camera settles on, so frames wait until it's
    // made.
    let slot: Arc<std::sync::OnceLock<Arc<VideoTrack>>> = Arc::new(std::sync::OnceLock::new());
    let target = slot.clone();
    let stream = CameraStream::start(id, max_height, move |sample, host| {
        if let Some(t) = target.get() {
            t.sample_at(sample, host);
        }
    })?;
    let t = match track(stream.size) {
        Ok(t) => t,
        Err(e) => {
            stream.stop();
            return Err(e);
        }
    };
    let _ = slot.set(t.clone());
    // The track takes frames from here on; wait (only as long as the camera takes to wake)
    // for one to start the video with.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !t.has_frame() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok((stream, t))
}
