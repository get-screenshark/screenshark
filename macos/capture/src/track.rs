//! A video track written with AVFoundation (as the Swift app wrote them): the capture's frames
//! go to the hardware encoder without a copy, retimed onto the recording clock. It behaves as
//! the `capture` crate's `VideoWriter` does on the other platforms: frames outside recording
//! time are dropped, the last frame starts the video and shows again after a resume, and it's
//! held until the end.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterStatus, AVFileTypeQuickTimeMovie,
    AVMediaTypeVideo, AVVideoAllowFrameReorderingKey, AVVideoAverageBitRateKey, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoCodecTypeHEVC, AVVideoCompressionPropertiesKey,
    AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalKey,
    AVVideoProfileLevelKey, AVVideoWidthKey,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMSampleBuffer, CMSampleTimingInfo, CMTime, kCMTimeInvalid};
use objc2_foundation::{NSCopying, NSDictionary, NSNumber, NSString, NSURL};
use screenshark_capture::RecordingClock;

use crate::CaptureError;
use crate::clock::host_from_media;

/// The video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    /// The profile, at whatever level the size and rate need (`kVTProfileLevel_*`'s values).
    fn profile(self) -> &'static str {
        match self {
            Codec::H264 => "H264_High_AutoLevel",
            Codec::Hevc => "HEVC_Main_AutoLevel",
        }
    }

    /// Bits per pixel per frame (the Swift app's rates: HEVC needs less for the same look).
    fn bits_per_pixel(self) -> f64 {
        match self {
            Codec::H264 => 0.1,
            Codec::Hevc => 0.06,
        }
    }
}

/// What a finished track holds.
#[derive(Debug, Clone, Copy)]
pub struct Written {
    pub size: (u32, u32),
    pub frames: u64,
}

struct Inner {
    writer: Retained<AVAssetWriter>,
    input: Retained<AVAssetWriterInput>,
    size: (u32, u32),
    started: bool,
    finished: bool,
    last: Option<CFRetained<CMSampleBuffer>>,
    last_time: f64,
    frames: u64,
}

// SAFETY: AVAssetWriter and its input may be used from any thread one call at a time; the
// mutex around `Inner` makes it so.
unsafe impl Send for Inner {}

/// One video file being recorded.
pub struct VideoTrack {
    inner: Mutex<Inner>,
    clock: Arc<RecordingClock>,
}

fn number(v: i64) -> Retained<NSNumber> {
    NSNumber::numberWithLongLong(v)
}

fn key(k: Option<&'static NSString>) -> Result<&'static NSString, CaptureError> {
    k.ok_or_else(|| CaptureError::Io("AVFoundation is missing a video setting".into()))
}

impl VideoTrack {
    /// A `width` × `height` track at up to `frame_rate` fps, written to `path` (a .mov in 2 s
    /// fragments, so a crash leaves a playable file).
    pub fn new(
        path: &Path,
        width: u32,
        height: u32,
        frame_rate: u32,
        codec: Codec,
        clock: Arc<RecordingClock>,
    ) -> Result<Self, CaptureError> {
        let _ = std::fs::remove_file(path);
        let io = |e: Retained<objc2_foundation::NSError>| {
            CaptureError::Io(format!(
                "couldn't set up {}: {}",
                path.display(),
                e.localizedDescription()
            ))
        };
        let url = NSURL::from_file_path(path)
            .ok_or_else(|| CaptureError::Io(format!("bad path {}", path.display())))?;
        let bitrate =
            (f64::from(width) * f64::from(height) * f64::from(frame_rate) * codec.bits_per_pixel())
                as i64;
        let fps = i64::from(frame_rate);
        // SAFETY: AVFoundation calls with valid objects; the settings are the documented keys.
        unsafe {
            let file_type = AVFileTypeQuickTimeMovie
                .ok_or_else(|| CaptureError::Io("no QuickTime file type".into()))?;
            let writer =
                AVAssetWriter::initWithURL_fileType_error(AVAssetWriter::alloc(), &url, file_type)
                    .map_err(io)?;
            writer.setMovieFragmentInterval(CMTime::new(2, 1));
            let compression = NSDictionary::<NSString, AnyObject>::from_retained_objects(
                &[
                    key(AVVideoAverageBitRateKey)?,
                    key(AVVideoExpectedSourceFrameRateKey)?,
                    key(AVVideoMaxKeyFrameIntervalKey)?,
                    key(AVVideoAllowFrameReorderingKey)?,
                    key(AVVideoProfileLevelKey)?,
                ],
                &[
                    number(bitrate).into(),
                    number(fps).into(),
                    number(fps * 2).into(),
                    NSNumber::numberWithBool(false).into(),
                    // 8-bit, as the screen is: left to itself the HEVC encoder makes Main 10,
                    // which the editor can't hand to the GPU as it decodes it (each frame is
                    // converted on the CPU instead).
                    NSString::from_str(codec.profile()).into(),
                ],
            );
            let codec_type = match codec {
                Codec::H264 => AVVideoCodecTypeH264,
                Codec::Hevc => AVVideoCodecTypeHEVC,
            }
            .ok_or_else(|| CaptureError::Io("no video codec".into()))?;
            let settings = NSDictionary::<NSString, AnyObject>::from_retained_objects(
                &[
                    key(AVVideoCodecKey)?,
                    key(AVVideoWidthKey)?,
                    key(AVVideoHeightKey)?,
                    key(AVVideoCompressionPropertiesKey)?,
                ],
                &[
                    Retained::into_super(Retained::into_super(codec_type.copy())),
                    number(i64::from(width)).into(),
                    number(i64::from(height)).into(),
                    compression.into(),
                ],
            );
            let media = AVMediaTypeVideo.ok_or_else(|| CaptureError::Io("no video type".into()))?;
            let input = AVAssetWriterInput::initWithMediaType_outputSettings(
                AVAssetWriterInput::alloc(),
                media,
                Some(&settings),
            );
            input.setExpectsMediaDataInRealTime(true);
            if !writer.canAddInput(&input) {
                return Err(CaptureError::Io(format!(
                    "couldn't set up the writer for {}",
                    path.display()
                )));
            }
            writer.addInput(&input);
            Ok(Self {
                inner: Mutex::new(Inner {
                    writer,
                    input,
                    size: (width, height),
                    started: false,
                    finished: false,
                    last: None,
                    last_time: 0.0,
                    frames: 0,
                }),
                clock,
            })
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A captured frame (stamped on the host clock). Kept as the latest either way; written
    /// if it falls in recording time.
    pub fn sample(&self, sample: &CMSampleBuffer) {
        // SAFETY: reading a valid sample's timestamp.
        let host = host_from_media(unsafe { sample.presentation_time_stamp() });
        self.sample_at(sample, host);
    }

    /// A frame stamped by the caller (for clocks other than the host's).
    pub fn sample_at(&self, sample: &CMSampleBuffer, host: f64) {
        let mut inner = self.lock();
        if inner.finished {
            return;
        }
        // SAFETY: `sample` is a live CoreMedia object.
        inner.last = Some(unsafe { CFRetained::retain(std::ptr::NonNull::from(sample)) });
        if let Some(t) = self.clock.recording_time(host) {
            write(&mut inner, sample, t);
        }
    }

    /// Whether a frame has arrived (written or not).
    pub fn has_frame(&self) -> bool {
        self.lock().last.is_some()
    }

    /// Writes the latest frame at the start: screen streams only send frames when something
    /// changes, so the video would otherwise begin with a gap.
    pub fn prime(&self) {
        let mut inner = self.lock();
        if let (false, 0, Some(last)) = (inner.finished, inner.frames, inner.last.clone()) {
            write(&mut inner, &last, 0.0);
        }
    }

    /// Shows the latest frame again at recording time `t` (after a resume).
    pub fn repeat(&self, t: f64) {
        let mut inner = self.lock();
        if let (false, Some(last)) = (inner.finished, inner.last.clone()) {
            write(&mut inner, &last, t);
        }
    }

    /// Holds the last frame until `end` and closes the file; `None` if nothing was written.
    pub fn finish(&self, end: f64) -> Result<Option<Written>, CaptureError> {
        let mut inner = self.lock();
        if inner.finished {
            return Ok(None);
        }
        if let (true, Some(last)) = (
            inner.started && end > inner.last_time + 0.01,
            inner.last.clone(),
        ) {
            write(&mut inner, &last, end);
        }
        inner.finished = true;
        // A full-size frame; nothing writes it after this.
        inner.last = None;
        if !inner.started {
            // SAFETY: plain call on a live writer.
            unsafe { inner.writer.cancelWriting() };
            return Ok(None);
        }
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move || {
            let _ = tx.send(());
        });
        // SAFETY: valid objects; the block is kept alive by AVFoundation until it runs.
        unsafe {
            inner.input.markAsFinished();
            inner
                .writer
                .endSessionAtSourceTime(CMTime::with_seconds(end, 600));
            inner.writer.finishWritingWithCompletionHandler(&done);
        }
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| CaptureError::Io("the video didn't finish writing".into()))?;
        // SAFETY: plain reads.
        unsafe {
            if inner.writer.status() != AVAssetWriterStatus::Completed {
                let why = inner.writer.error().map_or_else(
                    || "unknown error".into(),
                    |e| e.localizedDescription().to_string(),
                );
                return Err(CaptureError::Io(format!(
                    "couldn't finish the video: {why}"
                )));
            }
        }
        Ok(Some(Written {
            size: inner.size,
            frames: inner.frames,
        }))
    }
}

/// Appends `sample` at recording time `t`, keeping timestamps strictly increasing.
fn write(inner: &mut Inner, sample: &CMSampleBuffer, t: f64) {
    // SAFETY: plain AVFoundation calls on live objects, serialized by the caller's lock.
    unsafe {
        if !inner.started {
            if !inner.writer.startWriting() {
                return;
            }
            inner.writer.startSessionAtSourceTime(CMTime::new(0, 1));
            inner.started = true;
        }
        if inner.frames > 0 && t <= inner.last_time {
            return;
        }
        if !inner.input.isReadyForMoreMediaData() {
            return;
        }
        let Some(retimed) = retimed(sample, t) else {
            return;
        };
        if inner.input.appendSampleBuffer(&retimed) {
            inner.last_time = t;
            inner.frames += 1;
        }
    }
}

/// A copy of `sample` presented at `seconds`.
pub(crate) fn retimed(sample: &CMSampleBuffer, seconds: f64) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: CoreMedia calls with buffers sized from its own answer.
    unsafe {
        let mut count = 0;
        sample.sample_timing_info_array(0, std::ptr::null_mut(), &mut count);
        let mut timing = vec![
            CMSampleTimingInfo {
                duration: kCMTimeInvalid,
                presentationTimeStamp: kCMTimeInvalid,
                decodeTimeStamp: kCMTimeInvalid,
            };
            count.max(1) as usize
        ];
        sample.sample_timing_info_array(count, timing.as_mut_ptr(), &mut count);
        let base = sample.presentation_time_stamp();
        let target = CMTime::with_seconds(seconds, 1_000_000);
        for entry in &mut timing {
            let offset = entry.presentationTimeStamp.subtract(base);
            entry.presentationTimeStamp = target.add(offset);
            entry.decodeTimeStamp = kCMTimeInvalid;
        }
        let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
        let status = CMSampleBuffer::create_copy_with_new_timing(
            None,
            sample,
            timing.len() as _,
            timing.as_ptr(),
            std::ptr::NonNull::from(&mut out),
        );
        if status != 0 {
            return None;
        }
        std::ptr::NonNull::new(out).map(|p| CFRetained::from_raw(p))
    }
}
