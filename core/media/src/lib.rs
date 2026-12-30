//! Export pipeline: decodes a project's recorded video, composites every output frame with the
//! GPU compositor, and hands the frames to an encoder.
//!
//! Decoding and encoding are platform services behind [`VideoDecoder`] and [`VideoEncoder`]
//! (FFmpeg on Linux, AVFoundation on the Mac). The images the compositor draws besides the
//! video — background, cursor, text, device art — come from an [`Assets`] implementation, and
//! the soundtrack is mixed by [`AudioMix`] from files read through [`AudioDecoder`].

#![forbid(unsafe_code)]

pub mod assets;
pub mod audio;
pub mod cleanup;
pub mod export;
pub mod hovers;

use std::fmt;

use screenshark_core::FrameDescription;
use screenshark_render::ImageData;
pub use screenshark_render::{YuvData, YuvMatrix, YuvReadback};

pub use assets::PackageAssets;
pub use audio::{AudioDecoder, AudioMix};
pub use export::{
    DecodedFrames, EncodedFrames, ExportSettings, FrameComposer, FrameSink, FrameSource,
    OwnedFrames, Quality, Slot, export_frames, export_video, scene_from_package,
};

pub use screenshark_raster::Image;

/// An [`Image`] as compositor input.
pub trait ImageExt {
    fn data(&self) -> ImageData<'_>;
}

impl ImageExt for Image {
    fn data(&self) -> ImageData<'_> {
        ImageData {
            width: self.width,
            height: self.height,
            bytes: &self.bytes,
        }
    }
}

/// A decoded video frame.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub image: &'a Image,
    /// Presentation time in seconds from the start of the file.
    pub time: f64,
    /// Changes whenever a different frame is returned, so callers can skip re-uploading.
    pub serial: u64,
}

/// Reads frames of a video file.
pub trait VideoDecoder {
    /// Pixel size of the frames.
    fn size(&self) -> (u32, u32);

    /// The frame showing at `t` seconds: the last one presented at or before `t`, or the first
    /// frame if `t` comes before it. `None` only for a file without frames.
    fn frame_at(&mut self, t: f64) -> Result<Option<Frame<'_>>, MediaError>;

    /// Like [`frame_at`](Self::frame_at), as the decoded YUV planes, for decoders that can skip
    /// converting to BGRA (the compositor converts on the GPU). `None` when they can't, for this
    /// frame or at all; callers then use `frame_at`.
    fn yuv_frame_at(&mut self, _t: f64) -> Result<Option<YuvFrame<'_>>, MediaError> {
        Ok(None)
    }
}

/// A decoded video frame as YUV planes.
#[derive(Debug, Clone, Copy)]
pub struct YuvFrame<'a> {
    pub planes: YuvData<'a>,
    /// Presentation time in seconds from the start of the file.
    pub time: f64,
    /// As [`Frame::serial`], shared with the decoder's BGRA frames.
    pub serial: u64,
}

/// Output video codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

/// What an encoder writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: u32,
    pub codec: Codec,
    /// Average video bitrate, bits per second: the rate, for encoders that can't keep
    /// [`quality`](Self::quality) or when it's `None`.
    pub bitrate: u64,
    /// Constant quality on x264's CRF scale (lower is better), for encoders that keep one:
    /// a file then takes only the bits its content needs (a still screen very few), as Screen
    /// Studio's exports do. `None` encodes at `bitrate`.
    pub quality: Option<u8>,
    /// Add an audio track (AAC, 48 kHz stereo, 192 kbit/s).
    pub audio: bool,
    /// Recording rather than export: frames arrive with [`VideoEncoder::push_at`] at their
    /// capture times (variable frame rate), the encoder favours speed, and the file is
    /// fragmented so it stays readable if the app stops mid-recording.
    pub realtime: bool,
    /// Write a fragmented MP4 (as a recording is) even for an export: front to back, never
    /// going back to rewrite anything, so it can be uploaded as it's written (shared links).
    /// Browsers play it like any MP4.
    pub fragmented: bool,
}

/// An output frame already in the encoder's format: YUV 4:2:0, BT.709 video range, chroma
/// left-sited (I420). The planes are tightly packed, Y then Cb then Cr; each chroma plane is
/// half the frame, rounded up.
#[derive(Debug, Clone, Default)]
pub struct YuvImage {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// Writes a video file.
pub trait VideoEncoder {
    /// Appends `image` (output size) as frame number `index`, shown at `index / frame_rate`.
    fn push(&mut self, image: &Image, index: u64) -> Result<(), MediaError>;

    /// Whether [`push_yuv`](Self::push_yuv) works: exports then convert frames on the GPU and
    /// encode on a thread of their own.
    fn takes_yuv(&self) -> bool {
        false
    }

    /// Like [`push`](Self::push), for a frame already converted to YUV.
    fn push_yuv(&mut self, _image: &YuvImage, _index: u64) -> Result<(), MediaError> {
        Err(MediaError::Encode("this encoder takes BGRA frames".into()))
    }

    /// Appends `image` shown from `seconds` (recording encoders: [`EncoderSettings::realtime`]);
    /// times must increase.
    fn push_at(&mut self, _image: &Image, _seconds: f64) -> Result<(), MediaError> {
        Err(MediaError::Encode(
            "this encoder takes frame numbers, not times".into(),
        ))
    }

    /// Appends 48 kHz stereo audio (`f32`, interleaved) after what was pushed before. Only for
    /// encoders created with [`EncoderSettings::audio`].
    fn push_audio(&mut self, _samples: &[f32]) -> Result<(), MediaError> {
        Err(MediaError::Encode("this encoder has no audio track".into()))
    }

    /// Flushes the encoder and completes the file.
    fn finish(&mut self) -> Result<(), MediaError>;
}

/// Everything the compositor draws besides the recorded video.
pub trait Assets {
    /// The background at output size, sharp and blurred (blended in while zoomed). `None`
    /// draws black.
    fn background(&mut self, width: u32, height: u32) -> (Option<Image>, Option<Image>);

    /// The cursor image with this id (straight alpha), or `None` for no cursor.
    fn cursor(&mut self, id: i32) -> Option<Image>;

    /// Called every frame: the text overlays for `frame` at output size (premultiplied) when
    /// they differ from the last image returned, or `None` to keep that image. Return a
    /// transparent image to clear it.
    fn overlay(&mut self, _frame: &FrameDescription, _width: u32, _height: u32) -> Option<Image> {
        None
    }

    /// The camera colour LUT: `size` and `size³` RGBA entries.
    fn lut(&mut self) -> Option<(u32, Vec<u8>)> {
        None
    }

    /// Device art and its shadow silhouette (premultiplied).
    fn device(&mut self) -> Option<(Image, Image)> {
        None
    }
}

/// Why an export failed.
#[derive(Debug)]
pub enum MediaError {
    /// A file could not be read or written.
    Io(String),
    /// The recording could not be decoded.
    Decode(String),
    /// The output could not be encoded.
    Encode(String),
    /// The GPU compositor failed.
    Render(String),
    /// The export was cancelled.
    Cancelled,
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaError::Io(m) => write!(f, "{m}"),
            MediaError::Decode(m) => write!(f, "couldn't read the recording: {m}"),
            MediaError::Encode(m) => write!(f, "couldn't write the video: {m}"),
            MediaError::Render(m) => write!(f, "couldn't render: {m}"),
            MediaError::Cancelled => write!(f, "export cancelled"),
        }
    }
}

impl std::error::Error for MediaError {}
