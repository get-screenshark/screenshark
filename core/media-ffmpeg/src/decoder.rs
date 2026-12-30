//! Reading video frames with FFmpeg.

use std::path::Path;

use ff::codec::threading;
use ff::software::scaling;
use ff::util::color;
use ff::util::format::Pixel;
use ff::{codec, decoder, format, frame, media};
use ffmpeg_next as ff;
use screenshark_media::{Frame, Image, MediaError, VideoDecoder, YuvData, YuvFrame, YuvMatrix};

use crate::colorspace::set_yuv_to_rgb;

fn err(path: &Path, e: impl std::fmt::Display) -> MediaError {
    MediaError::Decode(format!("{}: {e}", path.display()))
}

/// The frame's colour space; untagged HD video (screen recordings) is BT.709, as AVFoundation
/// assumes.
fn color_space(f: &frame::Video) -> color::Space {
    match f.color_space() {
        color::Space::Unspecified if f.height() >= 720 => color::Space::BT709,
        color::Space::Unspecified => color::Space::BT470BG,
        s => s,
    }
}

/// What a video file holds, for importing it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    /// Pixel size of its video.
    pub size: (u32, u32),
    /// Seconds.
    pub duration: f64,
    /// Frames per second (rounded).
    pub frame_rate: u32,
    /// It has sound too.
    pub audio: bool,
}

/// Reads what `path` holds without decoding it.
pub fn probe(path: &Path) -> Result<Probe, MediaError> {
    crate::init().map_err(|e| err(path, e))?;
    let input = format::input(path).map_err(|e| err(path, e))?;
    let st = input
        .streams()
        .best(media::Type::Video)
        .ok_or_else(|| err(path, "no video stream"))?;
    let ctx =
        codec::context::Context::from_parameters(st.parameters()).map_err(|e| err(path, e))?;
    let video = ctx.decoder().video().map_err(|e| err(path, e))?;
    // The stream's length, else the file's.
    let stream = st.duration() as f64 * f64::from(st.time_base());
    let file = input.duration() as f64 / f64::from(ff::ffi::AV_TIME_BASE);
    let duration = if stream > 0.0 { stream } else { file.max(0.0) };
    let rate = f64::from(st.avg_frame_rate());
    Ok(Probe {
        size: (video.width(), video.height()),
        duration,
        frame_rate: if rate.is_finite() && rate > 0.0 {
            rate.round() as u32
        } else {
            30
        },
        audio: input.streams().best(media::Type::Audio).is_some(),
    })
}

/// Seek instead of decoding forward when the requested time is this far past the last frame.
const SEEK_AHEAD: f64 = 5.0;
/// Closer than this, decoding forward is cheap: don't look for a keyframe in between.
const NEAR: f64 = 0.25;

/// A video file's first video stream, decoded on demand to BGRA.
pub struct FfmpegDecoder {
    path: std::path::PathBuf,
    input: format::context::Input,
    stream: usize,
    decoder: decoder::Video,
    time_base: f64,
    start: i64,
    size: (u32, u32),
    /// Last frame presented at or before the requested time.
    current: Option<(f64, frame::Video)>,
    /// Next decoded frame, presented after the requested time.
    pending: Option<(f64, frame::Video)>,
    /// `current` is the first frame, shown early for a time before it.
    early: bool,
    /// All packets have been sent to the decoder.
    input_done: bool,
    /// The decoder has returned its last frame.
    eof: bool,
    serial: u64,
    scaler: Option<(Pixel, u32, u32, scaling::Context)>,
    image: Option<(u64, Image)>,
    /// A 10-bit frame's planes narrowed to 8 bits (by serial), so it goes to the GPU as an
    /// 8-bit one does.
    narrowed: Option<(u64, Narrowed)>,
}

/// Decodes on the GPU where it can: VideoToolbox on macOS, for the formats it decodes (FFmpeg
/// falls back to software for the rest, and if the GPU turns a stream down). Playing a 5K HEVC
/// screen recording decoded in software keeps several cores busy. `OSC_SOFTWARE_DECODE=1`
/// keeps it on the CPU.
fn hardware(ctx: &mut codec::context::Context) {
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os("OSC_SOFTWARE_DECODE").is_some() {
            return;
        }
        // SAFETY: a new device reference, handed to the unopened codec context, which owns it
        // from then on (and releases it when freed).
        unsafe {
            let mut device = std::ptr::null_mut();
            if ff::ffi::av_hwdevice_ctx_create(
                &mut device,
                ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            ) >= 0
            {
                (*ctx.as_mut_ptr()).hw_device_ctx = device;
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = ctx;
}

/// A frame decoded on the GPU, copied to memory (NV12, or P010 for 10-bit); others as they are.
fn from_gpu(f: frame::Video) -> Result<frame::Video, ff::Error> {
    if f.format() != Pixel::VIDEOTOOLBOX {
        return Ok(f);
    }
    let mut out = frame::Video::empty();
    // SAFETY: both frames are live; `out` is empty and gets its own buffers.
    let r = unsafe {
        let r = ff::ffi::av_hwframe_transfer_data(out.as_mut_ptr(), f.as_ptr(), 0);
        if r < 0 {
            r
        } else {
            ff::ffi::av_frame_copy_props(out.as_mut_ptr(), f.as_ptr())
        }
    };
    if r < 0 {
        return Err(ff::Error::from(r));
    }
    Ok(out)
}

/// 8-bit 4:2:0 planes, tightly packed.
#[derive(Default)]
struct Narrowed {
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
}

/// How a decoded 4:2:0 frame's samples are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Three 8-bit planes (software decoding): handed over as they are.
    Planar8,
    /// Three planes of 10-bit samples in the low bits of 16 (software, 10-bit).
    Planar10,
    /// A luma plane and one of Cb, Cr pairs (NV12, from the GPU).
    Interleaved8,
    /// The same with 16-bit samples, 10 bits in the high ones (P010, from the GPU).
    Interleaved16,
}

/// `plane`'s `w × h` 16-bit samples (little-endian, in rows of `stride` bytes) as 8-bit ones,
/// shifted down by `shift` and rounded: 10-bit video range (64–940) lands on 8-bit video
/// range (16–235).
fn narrow(plane: &[u8], stride: usize, w: usize, h: usize, shift: u32, out: &mut Vec<u8>) {
    let half = 1u32 << (shift - 1);
    out.clear();
    out.reserve(w * h);
    for row in plane.chunks(stride).take(h) {
        out.extend(
            row[..w * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| ((u32::from(u16::from_le_bytes(*s)) + half) >> shift).min(255) as u8),
        );
    }
}

/// `plane`'s `w × h` bytes, without the rows' padding.
fn copy_rows(plane: &[u8], stride: usize, w: usize, h: usize, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(w * h);
    for row in plane.chunks(stride).take(h) {
        out.extend_from_slice(&row[..w]);
    }
}

/// Interleaved chroma (`w × h` Cb, Cr pairs of `bytes`-byte samples; 16-bit ones keep their
/// high byte) as two 8-bit planes.
fn split(
    plane: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    bytes: usize,
    cb: &mut Vec<u8>,
    cr: &mut Vec<u8>,
) {
    cb.clear();
    cr.clear();
    cb.reserve(w * h);
    cr.reserve(w * h);
    for row in plane.chunks(stride).take(h) {
        for pair in row[..w * 2 * bytes].chunks_exact(2 * bytes) {
            if bytes == 1 {
                cb.push(pair[0]);
                cr.push(pair[1]);
            } else {
                // Rounded from the top 10 bits.
                let at = |i: usize| {
                    ((u32::from(u16::from_le_bytes([pair[i], pair[i + 1]])) + 128) >> 8).min(255)
                        as u8
                };
                cb.push(at(0));
                cr.push(at(2));
            }
        }
    }
}

impl FfmpegDecoder {
    /// Opens `path`, decoding on the CPU: its frame threads keep several frames going at once,
    /// which exports and thumbnails, asking for frames as fast as they come, need.
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, false)
    }

    /// Opens `path` decoding on the GPU where it can (see [`hardware`]): a frame takes a little
    /// longer to come, but costs about a third of the CPU, as playback wants.
    pub fn open_on_gpu(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, true)
    }

    fn open_with(path: &Path, gpu: bool) -> Result<Self, MediaError> {
        crate::init().map_err(|e| err(path, e))?;
        let input = format::input(path).map_err(|e| err(path, e))?;
        let st = input
            .streams()
            .best(media::Type::Video)
            .ok_or_else(|| err(path, "no video stream"))?;
        let stream = st.index();
        let time_base = f64::from(st.time_base());
        let start = Some(st.start_time())
            .filter(|&s| s != ff::ffi::AV_NOPTS_VALUE)
            .unwrap_or(0);
        let mut ctx =
            codec::context::Context::from_parameters(st.parameters()).map_err(|e| err(path, e))?;
        ctx.set_threading(threading::Config::kind(threading::Type::Frame));
        if gpu {
            hardware(&mut ctx);
        }
        let decoder = ctx.decoder().video().map_err(|e| err(path, e))?;
        let size = (decoder.width(), decoder.height());
        Ok(Self {
            path: path.to_path_buf(),
            input,
            stream,
            decoder,
            time_base,
            start,
            size,
            current: None,
            pending: None,
            early: false,
            input_done: false,
            eof: false,
            serial: 0,
            scaler: None,
            image: None,
            narrowed: None,
        })
    }

    /// The next decoded frame and its time, or `None` at the end.
    fn decode_next(&mut self) -> Result<Option<(f64, frame::Video)>, MediaError> {
        loop {
            let mut f = frame::Video::empty();
            if self.decoder.receive_frame(&mut f).is_ok() {
                let f = from_gpu(f).map_err(|e| err(&self.path, e))?;
                let ts = f.timestamp().or(f.pts()).unwrap_or(self.start);
                return Ok(Some(((ts - self.start) as f64 * self.time_base, f)));
            }
            if self.input_done {
                return Ok(None);
            }
            let mut packet = ff::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() == self.stream => {
                    self.decoder
                        .send_packet(&packet)
                        .map_err(|e| err(&self.path, e))?;
                }
                Ok(()) => {}
                Err(ff::Error::Eof) => {
                    self.decoder.send_eof().map_err(|e| err(&self.path, e))?;
                    self.input_done = true;
                }
                Err(e) => return Err(err(&self.path, e)),
            }
        }
    }

    /// The time of the last keyframe at or before `t` that the file's index knows of
    /// (fragmented recordings may not list them all yet).
    fn keyframe_before(&self, t: f64) -> Option<f64> {
        let ts = (t / self.time_base).round() as i64 + self.start;
        // SAFETY: the stream belongs to the open input; the entry is read before anything
        // else touches the stream.
        unsafe {
            let stream = *(*self.input.as_ptr()).streams.add(self.stream);
            let entry = ff::ffi::avformat_index_get_entry_from_timestamp(
                stream,
                ts,
                ff::ffi::AVSEEK_FLAG_BACKWARD as std::ffi::c_int,
            );
            if entry.is_null() {
                return None;
            }
            Some(((*entry).timestamp - self.start) as f64 * self.time_base)
        }
    }

    /// Jumps to the last keyframe at or before `t`.
    fn seek(&mut self, t: f64) -> Result<(), MediaError> {
        let ts = (t.max(0.0) * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        // `..ts` is FFmpeg's inclusive upper bound: the last keyframe at or before `ts`.
        self.input.seek(ts, ..ts).map_err(|e| err(&self.path, e))?;
        self.decoder.flush();
        self.current = None;
        self.pending = None;
        self.early = false;
        self.input_done = false;
        self.eof = false;
        Ok(())
    }

    /// The current frame as BGRA, converting it once per frame.
    fn convert_current(&mut self) -> Result<(), MediaError> {
        if self.image.as_ref().is_some_and(|(s, _)| *s == self.serial) {
            return Ok(());
        }
        let Some((_, src)) = &self.current else {
            return Ok(());
        };
        let (fmt, w, h) = (src.format(), src.width(), src.height());
        if !self
            .scaler
            .as_ref()
            .is_some_and(|(f, sw, sh, _)| (*f, *sw, *sh) == (fmt, w, h))
        {
            let mut ctx =
                scaling::Context::get(fmt, w, h, Pixel::BGRA, w, h, scaling::Flags::BILINEAR)
                    .map_err(|e| err(&self.path, e))?;
            set_yuv_to_rgb(
                &mut ctx,
                color_space(src),
                src.color_range() == color::Range::JPEG,
            );
            self.scaler = Some((fmt, w, h, ctx));
        }
        let (.., scaler) = self.scaler.as_mut().expect("scaler set above");
        let mut out = frame::Video::empty();
        scaler.run(src, &mut out).map_err(|e| err(&self.path, e))?;
        let (stride, row) = (out.stride(0), w as usize * 4);
        let data = out.data(0);
        let mut bytes = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            bytes.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        self.image = Some((
            self.serial,
            Image {
                width: w,
                height: h,
                bytes,
            },
        ));
        Ok(())
    }
}

impl VideoDecoder for FfmpegDecoder {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn frame_at(&mut self, t: f64) -> Result<Option<Frame<'_>>, MediaError> {
        self.advance(t)?;
        self.convert_current()?;
        let time = match &self.current {
            Some((time, _)) => *time,
            None => return Ok(None),
        };
        Ok(self.image.as_ref().map(|(serial, image)| Frame {
            image,
            time,
            serial: *serial,
        }))
    }

    /// 4:2:0 video in the BT.709 or BT.601 matrix (screen recordings, and most video) goes to
    /// the GPU as decoded, 10-bit narrowed to 8; anything else is converted here.
    fn yuv_frame_at(&mut self, t: f64) -> Result<Option<YuvFrame<'_>>, MediaError> {
        self.advance(t)?;
        let Some((time, f)) = &self.current else {
            return Ok(None);
        };
        let video_range = f.color_range() == color::Range::JPEG;
        let (full_range, layout) = match f.format() {
            Pixel::YUV420P => (video_range, Layout::Planar8),
            Pixel::YUVJ420P => (true, Layout::Planar8),
            // What Apple's HEVC encoder makes unless asked for 8 bits.
            Pixel::YUV420P10LE => (video_range, Layout::Planar10),
            // Decoded on the GPU: chroma interleaved, 10-bit in the high bits of each sample.
            Pixel::NV12 => (video_range, Layout::Interleaved8),
            Pixel::P010LE => (video_range, Layout::Interleaved16),
            _ => return Ok(None),
        };
        let matrix = match color_space(f) {
            color::Space::BT709 => YuvMatrix::Bt709,
            color::Space::BT470BG | color::Space::SMPTE170M => YuvMatrix::Bt601,
            _ => return Ok(None),
        };
        if layout == Layout::Planar8 && f.stride(1) != f.stride(2) {
            return Ok(None);
        }
        if layout != Layout::Planar8 {
            let (time, serial, w, h) = (*time, self.serial, f.width(), f.height());
            let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
            if self.narrowed.as_ref().is_none_or(|(s, _)| *s != serial) {
                let mut n = self.narrowed.take().map(|(_, n)| n).unwrap_or_default();
                let (w, h) = (w as usize, h as usize);
                match layout {
                    Layout::Planar10 => {
                        narrow(f.data(0), f.stride(0), w, h, 2, &mut n.y);
                        narrow(f.data(1), f.stride(1), cw, ch, 2, &mut n.cb);
                        narrow(f.data(2), f.stride(2), cw, ch, 2, &mut n.cr);
                    }
                    Layout::Interleaved8 => {
                        copy_rows(f.data(0), f.stride(0), w, h, &mut n.y);
                        split(f.data(1), f.stride(1), cw, ch, 1, &mut n.cb, &mut n.cr);
                    }
                    Layout::Interleaved16 => {
                        narrow(f.data(0), f.stride(0), w, h, 8, &mut n.y);
                        split(f.data(1), f.stride(1), cw, ch, 2, &mut n.cb, &mut n.cr);
                    }
                    Layout::Planar8 => {}
                }
                self.narrowed = Some((serial, n));
            }
            let Some((_, n)) = &self.narrowed else {
                return Ok(None);
            };
            return Ok(Some(YuvFrame {
                planes: YuvData {
                    width: w,
                    height: h,
                    y: &n.y,
                    y_stride: w,
                    cb: &n.cb,
                    cr: &n.cr,
                    chroma_stride: cw as u32,
                    matrix,
                    full_range,
                },
                time,
                serial,
            }));
        }
        Ok(Some(YuvFrame {
            planes: YuvData {
                width: f.width(),
                height: f.height(),
                y: f.data(0),
                y_stride: f.stride(0) as u32,
                cb: f.data(1),
                cr: f.data(2),
                chroma_stride: f.stride(1) as u32,
                matrix,
                full_range,
            },
            time: *time,
            serial: self.serial,
        }))
    }
}

impl FfmpegDecoder {
    /// The keyframe at or before `t`, as BGRA: one frame decoded however deep `t` is into its
    /// group of pictures, for thumbnails, where a frame up to a keyframe interval early
    /// doesn't show. [`VideoDecoder::frame_at`] decodes every frame up to `t`.
    pub fn keyframe_at(&mut self, t: f64) -> Result<Option<Frame<'_>>, MediaError> {
        self.seek(t)?;
        self.pending = self.decode_next()?;
        self.eof = self.pending.is_none();
        let Some(first) = self.pending.take() else {
            return Ok(None);
        };
        self.current = Some(first);
        self.early = false;
        self.serial += 1;
        self.convert_current()?;
        let time = self.current.as_ref().map_or(t, |(time, _)| *time);
        Ok(self.image.as_ref().map(|(serial, image)| Frame {
            image,
            time,
            serial: *serial,
        }))
    }

    /// Makes `current` the frame showing at `t`, seeking or decoding forward as needed.
    fn advance(&mut self, t: f64) -> Result<(), MediaError> {
        // Frame times are rounded to the file's time base; allow for it.
        let t = t + 1e-6;
        let known = self
            .pending
            .as_ref()
            .or(self.current.as_ref())
            .map(|(time, _)| *time);
        let behind = !self.early && self.current.as_ref().is_some_and(|(time, _)| *time > t);
        // Ahead, past a keyframe: seeking to it skips decoding the frames before it, as
        // players seek (and editors when scrubbing).
        let past_keyframe =
            |k: f64| t > k + NEAR && self.keyframe_before(t).is_some_and(|key| key > k + 1e-3);
        if behind || known.is_some_and(|k| t > k + SEEK_AHEAD || past_keyframe(k)) {
            self.seek(t)?;
        }
        loop {
            if self.pending.is_none() && !self.eof {
                self.pending = self.decode_next()?;
                self.eof = self.pending.is_none();
            }
            match &self.pending {
                Some((time, _)) if *time <= t => {
                    self.current = self.pending.take();
                    self.early = false;
                    self.serial += 1;
                }
                _ => break,
            }
        }
        // Before the first frame: show it anyway.
        if self.current.is_none()
            && let Some(first) = self.pending.take()
        {
            self.current = Some(first);
            self.early = true;
            self.serial += 1;
        }
        Ok(())
    }
}
