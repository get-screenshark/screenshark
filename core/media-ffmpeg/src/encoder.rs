//! Writing MP4 files with FFmpeg.

use std::path::{Path, PathBuf};

use ff::software::scaling;
use ff::util::color;
use ff::util::format::Pixel;
use ff::util::format::sample::{Sample, Type};
use ff::{ChannelLayout, Dictionary, Rational, codec, encoder, ffi, format, frame};
use ffmpeg_next as ff;
use screenshark_media::audio::SAMPLE_RATE;
use screenshark_media::{Codec, EncoderSettings, Image, MediaError, VideoEncoder, YuvImage};

use crate::colorspace::set_rgb_to_yuv;
#[cfg(target_os = "linux")]
use crate::vaapi::{self, Surfaces};

/// VA-API is Linux-only: elsewhere an encoder never has GPU surfaces.
#[cfg(not(target_os = "linux"))]
type Surfaces = std::convert::Infallible;

fn err(path: &Path, e: impl std::fmt::Display) -> MediaError {
    MediaError::Encode(format!("{}: {e}", path.display()))
}

/// An encoder's name and the options it is opened with.
type Candidate = (&'static str, Vec<(&'static str, &'static str)>);

/// Encoders to try, best first: the GPU's, then software, so every machine can encode.
///
/// - macOS: VideoToolbox, allowed to use Apple's software encoder where there's no hardware
///   one (as AVAssetWriter does); then software: x264/x265 in GPL builds, then VideoToolbox's
///   software encoder alone, for frames the hardware turns down (Intel's HEVC encoder fails
///   on frames under about 192 pixels wide).
/// - Windows: NVENC, AMF (AMD), Quick Sync (Intel), then Media Foundation on the GPU; then
///   software: x264/x265 where the build has them (GPL builds), Media Foundation's own
///   encoder, then OpenH264 or Kvazaar.
/// - Linux: NVENC, VA-API (Intel and AMD), then software as on Windows.
///
/// x264 and x265 stay in the list for GPL builds of FFmpeg; the LGPL builds the apps ship
/// don't have them, and skip to the next encoder.
fn candidates(codec: Codec, realtime: bool) -> Vec<Candidate> {
    let nvenc_preset = if realtime { "p2" } else { "p5" };
    // An average bitrate with headroom (peaks up to twice it), as libx264 (ABR) and NVENC
    // (VBR) are given. The profile is left to FFmpeg: the best the driver has, High first.
    let vaapi_options = vec![("rc_mode", "VBR")];
    // VideoToolbox on the GPU (or software where there's no hardware encoder), or software
    // alone.
    let videotoolbox = |profile, software| {
        let mut options = vec![
            if software {
                ("require_sw", "1")
            } else {
                ("allow_sw", "1")
            },
            ("profile", profile),
        ];
        if realtime {
            options.extend([("realtime", "1"), ("prio_speed", "1")]);
        }
        options
    };
    let amf = vec![
        ("usage", "transcoding"),
        ("quality", if realtime { "speed" } else { "quality" }),
        ("rc", "vbr_peak"),
    ];
    let qsv_preset = if realtime { "veryfast" } else { "medium" };
    // Media Foundation: recordings as screen sharing does (low latency), exports at an
    // average bitrate. Without `hw_encoding` it takes Windows' software encoder.
    let mf = if realtime {
        vec![("scenario", "display_remoting")]
    } else {
        vec![("rate_control", "u_vbr")]
    };
    let mf_hardware = [vec![("hw_encoding", "1")], mf.clone()].concat();
    let (gpu, software): (Vec<Candidate>, Vec<Candidate>) = match codec {
        Codec::H264 => {
            let high = ("profile", "high");
            let gpu = vec![
                ("h264_videotoolbox", videotoolbox("high", false)),
                ("h264_nvenc", vec![("preset", nvenc_preset), high]),
                ("h264_amf", [amf, vec![high]].concat()),
                ("h264_qsv", vec![("preset", qsv_preset), high]),
                ("h264_mf", mf_hardware),
                ("h264_vaapi", vaapi_options),
            ];
            let software = vec![
                (
                    "libx264",
                    vec![
                        ("preset", if realtime { "veryfast" } else { "medium" }),
                        high,
                    ],
                ),
                ("h264_videotoolbox", videotoolbox("high", true)),
                ("h264_mf", mf),
                ("libopenh264", if realtime { vec![] } else { vec![high] }),
            ];
            (gpu, software)
        }
        Codec::Hevc => {
            let gpu = vec![
                ("hevc_videotoolbox", videotoolbox("main", false)),
                ("hevc_nvenc", vec![("preset", nvenc_preset)]),
                ("hevc_amf", amf),
                ("hevc_qsv", vec![("preset", qsv_preset)]),
                ("hevc_mf", mf_hardware),
                ("hevc_vaapi", vaapi_options),
            ];
            let software = vec![
                (
                    "libx265",
                    vec![
                        ("preset", if realtime { "ultrafast" } else { "medium" }),
                        ("x265-params", "log-level=error"),
                    ],
                ),
                ("hevc_videotoolbox", videotoolbox("main", true)),
                ("hevc_mf", mf),
                ("libkvazaar", vec![]),
            ];
            (gpu, software)
        }
    };
    gpu.into_iter()
        .chain(software)
        .filter(|(name, _)| for_this_platform(name))
        .collect()
}

/// Whether encoder `name` can exist on this platform's FFmpeg.
fn for_this_platform(name: &str) -> bool {
    match name.rsplit_once('_').map(|(_, api)| api) {
        Some("videotoolbox") => cfg!(target_os = "macos"),
        Some("mf" | "amf" | "qsv") => cfg!(target_os = "windows"),
        Some("vaapi") => cfg!(target_os = "linux"),
        Some("nvenc") => cfg!(any(target_os = "windows", target_os = "linux")),
        _ => true,
    }
}

/// The encoders to try for `settings`, best first, with the codec each makes. HEVC falls
/// back to H.264: a machine with no HEVC encoder (Windows without a GPU, an FFmpeg without
/// one) still exports, in the codec every player has.
fn plan(settings: &EncoderSettings) -> Vec<(Codec, Candidate)> {
    let mut codecs = vec![settings.codec];
    if settings.codec == Codec::Hevc {
        codecs.push(Codec::H264);
    }
    codecs
        .into_iter()
        .flat_map(|codec| {
            candidates(codec, settings.realtime)
                .into_iter()
                .map(move |c| (codec, c))
        })
        .collect()
}

/// Whether candidate `name` (with `options`) encodes on the GPU: it may open and still fail
/// on the first frame (driver bugs, NVENC's session limit), so it's tested first.
fn on_gpu(name: &str, options: &[(&str, &str)]) -> bool {
    match name.rsplit_once('_').map(|(_, api)| api) {
        Some("nvenc" | "amf" | "qsv" | "vaapi") => true,
        Some("videotoolbox") => !options.contains(&("require_sw", "1")),
        Some("mf") => options.contains(&("hw_encoding", "1")),
        _ => false,
    }
}

/// The YUV 4:2:0 layout encoder `name` takes: NV12 (chroma interleaved) for Quick Sync, Media
/// Foundation (hardware encoders take nothing else) and VA-API's surfaces, else planar.
fn input_format(name: &str) -> Pixel {
    match name.rsplit_once('_').map(|(_, api)| api) {
        Some("qsv" | "mf" | "vaapi") => Pixel::NV12,
        _ => Pixel::YUV420P,
    }
}

/// What the log calls candidate `name`: the system encoders' GPU and software forms are told
/// apart.
fn describe(name: &str, options: &[(&str, &str)]) -> String {
    match name.rsplit_once('_') {
        Some((_, "mf" | "videotoolbox")) if on_gpu(name, options) => format!("{name} (GPU)"),
        Some((_, "mf" | "videotoolbox")) => format!("{name} (software)"),
        _ => name.to_string(),
    }
}

/// Whether there's an NVIDIA display controller: NVENC can't open without one, so it isn't
/// tried. When sysfs lists no PCI devices (a sandbox), it is.
#[cfg(target_os = "linux")]
fn nvidia_gpu() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return true;
    };
    let mut any = false;
    for entry in entries.flatten() {
        any = true;
        let read = |file| std::fs::read_to_string(entry.path().join(file)).unwrap_or_default();
        if read("vendor").trim() == "0x10de" && read("class").starts_with("0x03") {
            return true;
        }
    }
    !any
}

/// Frames per second, and the encoder's time base: microseconds for recordings (capture
/// times), frame numbers for exports.
fn timing(settings: &EncoderSettings) -> (i32, Rational) {
    let fps = i32::try_from(settings.frame_rate.max(1)).unwrap_or(60);
    let time_base = Rational::new(1, if settings.realtime { MICROSECONDS } else { fps });
    (fps, time_base)
}

/// An unopened encoder for `settings`, taking YUV 4:2:0 in `format` (YUV420P or NV12) and
/// tagging it BT.709 video range.
fn configure(
    codec: ff::Codec,
    settings: &EncoderSettings,
    format: Pixel,
    global_header: bool,
) -> Result<encoder::video::Video, ff::Error> {
    let (fps, time_base) = timing(settings);
    let mut enc = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()?;
    enc.set_width(settings.width);
    enc.set_height(settings.height);
    enc.set_format(format);
    enc.set_time_base(time_base);
    enc.set_frame_rate(Some(Rational::new(fps, 1)));
    enc.set_bit_rate(settings.bitrate as usize);
    enc.set_gop(settings.frame_rate * 2);
    if settings.realtime {
        enc.set_max_b_frames(0);
    }
    enc.set_colorspace(color::Space::BT709);
    enc.set_color_range(color::Range::MPEG);
    // SAFETY: plain field writes on an unopened codec context we own.
    unsafe {
        let ctx = enc.as_mut_ptr();
        (*ctx).color_primaries = ffi::AVColorPrimaries::AVCOL_PRI_BT709;
        (*ctx).color_trc = ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        // Chroma with the left luma sample of each pair, as converted (H.264's default; tagged
        // as HandBrake does, so players don't have to assume).
        (*ctx).chroma_sample_location = ffi::AVChromaLocation::AVCHROMA_LOC_LEFT;
    }
    if global_header {
        enc.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    Ok(enc)
}

fn dictionary(options: &[(&str, &str)]) -> Dictionary<'static> {
    let mut dict = Dictionary::new();
    for (k, v) in options {
        dict.set(k, v);
    }
    dict
}

/// BGRA to `format` (YUV420P, or NV12 for VA-API) with the BT.709 video-range matrix.
fn scaler(w: u32, h: u32, format: Pixel) -> Result<scaling::Context, ff::Error> {
    let mut scaler =
        scaling::Context::get(Pixel::BGRA, w, h, format, w, h, scaling::Flags::BILINEAR)?;
    set_rgb_to_yuv(&mut scaler, color::Space::BT709);
    Ok(scaler)
}

/// The encoder's scaler, which may move with it to another thread (exports encode on their
/// own thread).
struct Scaler(scaling::Context);

// SAFETY: an swscale context belongs to no thread; it must only not be used from two at once,
// which owning it exclusively (it isn't `Sync`) guarantees.
unsafe impl Send for Scaler {}

/// A black video-range frame in `format` (YUV420P or NV12).
fn black(format: Pixel, w: u32, h: u32) -> frame::Video {
    let mut frame = frame::Video::new(format, w, h);
    frame.data_mut(0).fill(16);
    for plane in 1..frame.planes() {
        frame.data_mut(plane).fill(128);
    }
    frame.set_pts(Some(0));
    frame
}

/// Encodes `frame` alone and flushes: whether `encoder` really makes packets. GPU encoders can
/// open and still fail on the first frame (driver bugs, NVENC session limits), which would
/// lose a recording or fail an export, so they're tried on a throwaway copy before the real
/// one opens.
fn test_frame(mut encoder: encoder::Video, frame: &frame::Video) -> Result<(), String> {
    let fail = |e: ff::Error| format!("test frame: {e}");
    encoder.send_frame(frame).map_err(fail)?;
    encoder.send_eof().map_err(fail)?;
    let mut packet = ff::Packet::empty();
    let mut bytes = 0;
    loop {
        match encoder.receive_packet(&mut packet) {
            Ok(()) => bytes += packet.size(),
            Err(ff::Error::Eof) => break,
            Err(e) => return Err(fail(e)),
        }
    }
    if bytes == 0 {
        return Err("test frame: no output".into());
    }
    Ok(())
}

/// An opened video encoder, what it is (for the log), the YUV layout it takes, and for VA-API
/// the surfaces it reads.
struct Opened {
    encoder: encoder::Video,
    label: String,
    format: Pixel,
    surfaces: Option<Surfaces>,
}

/// Opens encoder `name`, at the settings' constant quality where it keeps one. A GPU encoder
/// must first encode a test frame.
fn open_video(
    codec: ff::Codec,
    name: &str,
    options: &[(&str, &str)],
    settings: &EncoderSettings,
    global_header: bool,
) -> Result<Opened, String> {
    #[cfg(target_os = "linux")]
    if name.ends_with("_vaapi") {
        return open_vaapi(codec, name, options, settings, global_header);
    }
    let format = input_format(name);
    // At constant quality where the encoder keeps it, else (or if it turns the options down,
    // as Intel Macs' VideoToolbox does) at the bitrate.
    let quality = settings
        .quality
        .map(|q| (q, quality_options(name, q)))
        .filter(|(_, o)| !o.is_empty());
    let mut failures = Vec::new();
    for quality in [quality, None] {
        let mut all: Vec<(&str, &str)> = options.to_vec();
        if let Some((_, extra)) = &quality {
            all.extend(extra.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let open = || {
            configure(codec, settings, format, global_header)
                .and_then(|enc| enc.open_with(dictionary(&all)))
                .map_err(|e| e.to_string())
        };
        let opened = if on_gpu(name, options) {
            open().and_then(|probe| {
                test_frame(probe, &black(format, settings.width, settings.height))
            })
        } else {
            Ok(())
        }
        .and_then(|()| open());
        match opened {
            Ok(encoder) => {
                let label = describe(name, options);
                return Ok(Opened {
                    encoder,
                    label: match quality {
                        Some((q, _)) => format!("{label} at constant quality {q}"),
                        None => label,
                    },
                    format,
                    surfaces: None,
                });
            }
            Err(e) if quality.is_some() => failures.push(format!("constant quality: {e}")),
            Err(e) => failures.push(e),
        }
    }
    Err(failures.join(", then "))
}

/// The options that keep `quality` (x264's CRF scale) for encoder `name`; none for encoders
/// that only keep a bitrate (OpenH264) or whose quality scale isn't matched yet (AMF, Quick
/// Sync, Media Foundation, VA-API).
fn quality_options(name: &str, quality: u8) -> Vec<(&'static str, String)> {
    match name.rsplit_once('_').map_or(name, |(_, api)| api) {
        "libx264" | "libx265" => vec![("crf", quality.to_string())],
        // Variable rate at a constant quality on the same 0–51 scale, with no target rate.
        "nvenc" => vec![
            ("rc", "vbr".into()),
            ("cq", quality.to_string()),
            ("b", "0".into()),
        ],
        // A 0–1 quality, matched to CRF at the presets: 14 → 0.87, 24 → 0.68, 30 → 0.57,
        // 42 → 0.35. FFmpeg takes it in lambda units. Intel Macs' encoders have none.
        "videotoolbox" if cfg!(target_arch = "x86_64") => Vec::new(),
        "videotoolbox" => {
            let q = (1.13 - 0.0186 * f64::from(quality)).clamp(0.05, 1.0);
            vec![
                ("flags", "+qscale".into()),
                (
                    "global_quality",
                    ((q * 100.0 * 118.0).round() as i64).to_string(),
                ),
            ]
        }
        _ => Vec::new(),
    }
}

/// Opens VA-API encoder `name` on the first render device where it opens and encodes,
/// retrying each in low-power mode (some Intel GPUs only encode that way).
#[cfg(target_os = "linux")]
fn open_vaapi(
    codec: ff::Codec,
    name: &str,
    options: &[(&str, &str)],
    settings: &EncoderSettings,
    global_header: bool,
) -> Result<Opened, String> {
    let (w, h) = (settings.width, settings.height);
    let black = black(Pixel::NV12, w, h);
    let mut failures = Vec::new();
    for device in vaapi::devices() {
        let mut surfaces = match Surfaces::new(&device, w, h) {
            Ok(surfaces) => surfaces,
            Err(e) => {
                failures.push(format!("{}: {e}", device.display()));
                continue;
            }
        };
        for low_power in [false, true] {
            let mut options = options.to_vec();
            let mut label = device.display().to_string();
            if low_power {
                options.push(("low_power", "1"));
                label += " (low power)";
            }
            let open = |surfaces: &Surfaces| {
                let mut enc = configure(codec, settings, Pixel::NV12, global_header)?;
                surfaces.attach(&mut enc);
                enc.open_with(dictionary(&options))
            };
            let opened = open(&surfaces)
                .map_err(|e| e.to_string())
                .and_then(|probe| {
                    let frame = surfaces
                        .upload(&black)
                        .map_err(|e| format!("test frame upload: {e}"))?;
                    test_frame(probe, frame)
                })
                .and_then(|()| open(&surfaces).map_err(|e| e.to_string()));
            match opened {
                Ok(encoder) => {
                    return Ok(Opened {
                        encoder,
                        label: format!("{name} on {label}"),
                        format: Pixel::NV12,
                        surfaces: Some(surfaces),
                    });
                }
                Err(e) => failures.push(format!("{label}: {e}")),
            }
        }
    }
    if failures.is_empty() {
        failures.push("no render device".into());
    }
    Err(failures.join(", "))
}

/// The AAC track of an MP4 being written.
struct AudioOut {
    encoder: encoder::Audio,
    stream: usize,
    time_base: Rational,
    stream_time_base: Rational,
    frame_size: usize,
    /// Stereo interleaved samples not yet encoded.
    pending: Vec<f32>,
    /// Frames sent to the encoder so far.
    sent: i64,
}

impl AudioOut {
    /// Adds an AAC 48 kHz stereo 192 kbit/s stream to `output` (before its header is written).
    fn add(output: &mut format::context::Output, path: &Path) -> Result<Self, MediaError> {
        let global_header = output
            .format()
            .flags()
            .contains(format::Flags::GLOBAL_HEADER);
        let codec = encoder::find(codec::Id::AAC).ok_or_else(|| err(path, "no AAC encoder"))?;
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(|e| err(path, e))?;
        let time_base = Rational::new(1, SAMPLE_RATE as i32);
        enc.set_rate(SAMPLE_RATE as i32);
        enc.set_channel_layout(ChannelLayout::STEREO);
        enc.set_format(Sample::F32(Type::Planar));
        enc.set_bit_rate(192_000);
        enc.set_time_base(time_base);
        if global_header {
            enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let enc = enc.open().map_err(|e| err(path, e))?;
        let mut ost = output.add_stream(codec).map_err(|e| err(path, e))?;
        ost.set_parameters(&enc);
        ost.set_time_base(time_base);
        let frame_size = match enc.frame_size() {
            0 => 1024,
            n => n as usize,
        };
        Ok(Self {
            stream: ost.index(),
            encoder: enc,
            time_base,
            stream_time_base: time_base,
            frame_size,
            pending: Vec::new(),
            sent: 0,
        })
    }

    /// Sends the next whole frame from `pending` (or, when `all`, whatever is left) to the
    /// encoder; `false` if there was nothing to send.
    fn send_next(&mut self, all: bool) -> Result<bool, ff::Error> {
        let ready = self.pending.len() / 2;
        if ready == 0 || (ready < self.frame_size && !all) {
            return Ok(false);
        }
        let n = ready.min(self.frame_size);
        let mut f = frame::Audio::new(Sample::F32(Type::Planar), n, ChannelLayout::STEREO);
        f.set_rate(SAMPLE_RATE);
        for channel in 0..2 {
            let plane = f.plane_mut::<f32>(channel);
            for (i, s) in plane.iter_mut().take(n).enumerate() {
                *s = self.pending[i * 2 + channel];
            }
        }
        f.set_pts(Some(self.sent));
        self.sent += n as i64;
        self.pending.drain(..n * 2);
        self.encoder.send_frame(&f)?;
        Ok(true)
    }
}

/// An MP4 being written: BGRA frames in, BT.709 video-range YUV 4:2:0 out, plus optionally AAC
/// audio.
pub struct FfmpegEncoder {
    path: PathBuf,
    output: format::context::Output,
    encoder: encoder::Video,
    stream: usize,
    time_base: Rational,
    stream_time_base: Rational,
    scaler: Scaler,
    source: frame::Video,
    /// The converted frame: YUV420P, or NV12 for the encoders that take it (VA-API uploads it to
    /// `surfaces`).
    yuv: frame::Video,
    /// VA-API: the GPU surfaces frames are uploaded to for the encoder.
    surfaces: Option<Surfaces>,
    audio: Option<AudioOut>,
    finished: bool,
    realtime: bool,
    /// One frame in the time base.
    frame_duration: i64,
    /// When a recording was last flushed to disk.
    flushed: std::time::Instant,
}

/// Recording timestamps are in microseconds.
const MICROSECONDS: i32 = 1_000_000;

impl FfmpegEncoder {
    /// Creates (or replaces) `path`, using the first encoder for the codec that works.
    pub fn create(path: &Path, settings: &EncoderSettings) -> Result<Self, MediaError> {
        crate::init().map_err(|e| err(path, e))?;
        let (w, h) = (settings.width, settings.height);
        let (fps, time_base) = timing(settings);

        let mut failures = Vec::new();
        for (kind, (name, options)) in plan(settings) {
            let Some(codec) = encoder::find_by_name(name) else {
                continue;
            };
            #[cfg(target_os = "linux")]
            if name.ends_with("_nvenc") && !nvidia_gpu() {
                failures.push(format!("{name}: no NVIDIA GPU"));
                continue;
            }
            let mut output = format::output(path).map_err(|e| err(path, e))?;
            let global_header = output
                .format()
                .flags()
                .contains(format::Flags::GLOBAL_HEADER);
            let Opened {
                encoder: enc,
                label,
                format,
                surfaces,
            } = match open_video(codec, name, &options, settings, global_header) {
                Ok(opened) => opened,
                Err(e) => {
                    failures.push(format!("{}: {e}", describe(name, &options)));
                    continue;
                }
            };
            // Which encoder, and why the ones before it weren't used.
            let label = if kind == settings.codec {
                label
            } else {
                format!("{label}, as no HEVC encoder works")
            };
            if failures.is_empty() {
                eprintln!("video encoder: {label}");
            } else {
                eprintln!("video encoder: {label} ({})", failures.join("; "));
            }

            let mut ost = output.add_stream(codec).map_err(|e| err(path, e))?;
            ost.set_parameters(&enc);
            ost.set_time_base(time_base);
            if kind == Codec::Hevc {
                // `hvc1`, so QuickTime and Apple devices play the file.
                // SAFETY: the stream and its parameters are owned by `output` and live.
                unsafe {
                    (*(*ost.as_mut_ptr()).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
                }
            }
            let stream = ost.index();
            let mut audio = settings
                .audio
                .then(|| AudioOut::add(&mut output, path))
                .transpose()?;
            let mut header = Dictionary::new();
            if settings.realtime {
                // Fragments every 2 s keep the file readable after a crash.
                header.set("movflags", "+frag_keyframe+empty_moov+default_base_moof");
                header.set("frag_duration", "2000000");
            } else if settings.fragmented {
                // A fragment per keyframe, written once and never revisited: the file can be
                // uploaded while it's encoded (shared links).
                header.set("movflags", "+frag_keyframe+empty_moov+default_base_moof");
            } else {
                header.set("movflags", "+faststart");
            }
            output.write_header_with(header).map_err(|e| err(path, e))?;
            let stream_time_base = output.stream(stream).map_or(time_base, |s| s.time_base());
            if let Some(a) = audio.as_mut()
                && let Some(s) = output.stream(a.stream)
            {
                a.stream_time_base = s.time_base();
            }

            // NV12 (VA-API surfaces, Quick Sync, Media Foundation) holds the same samples as
            // YUV420P, chroma interleaved.
            let scaler = scaler(w, h, format).map_err(|e| err(path, e))?;
            let mut yuv = frame::Video::new(format, w, h);
            yuv.set_color_space(color::Space::BT709);
            yuv.set_color_range(color::Range::MPEG);
            return Ok(Self {
                path: path.to_path_buf(),
                output,
                encoder: enc,
                stream,
                time_base,
                stream_time_base,
                scaler: Scaler(scaler),
                source: frame::Video::new(Pixel::BGRA, w, h),
                yuv,
                surfaces,
                audio,
                finished: false,
                realtime: settings.realtime,
                frame_duration: if settings.realtime {
                    i64::from(MICROSECONDS / fps)
                } else {
                    1
                },
                flushed: std::time::Instant::now(),
            });
        }
        Err(err(
            path,
            if failures.is_empty() {
                "no encoder available for this codec".to_string()
            } else {
                failures.join("; ")
            },
        ))
    }

    /// Encodes the pending audio (all of it when `all`), writing packets as they come: the
    /// encoder takes another frame only once its output has been collected.
    fn encode_audio(&mut self, all: bool) -> Result<(), MediaError> {
        while let Some(a) = self.audio.as_mut()
            && a.send_next(all).map_err(|e| err(&self.path, e))?
        {
            self.drain_audio()?;
        }
        Ok(())
    }

    /// Writes every audio packet the audio encoder has ready.
    fn drain_audio(&mut self) -> Result<(), MediaError> {
        let Some(a) = self.audio.as_mut() else {
            return Ok(());
        };
        let mut packet = ff::Packet::empty();
        while a.encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream(a.stream);
            packet.rescale_ts(a.time_base, a.stream_time_base);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|e| err(&self.path, e))?;
        }
        Ok(())
    }

    /// Writes every video packet the encoder has ready.
    fn drain(&mut self) -> Result<(), MediaError> {
        let mut packet = ff::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream(self.stream);
            // One frame long; without a duration the MP4 edit list ends where the last frame
            // starts, and players drop that frame (and a fragmented recording can't be
            // finished). Recordings use the nominal frame time: the muxer takes the real
            // durations from the gaps between timestamps.
            packet.set_duration(self.frame_duration);
            packet.rescale_ts(self.time_base, self.stream_time_base);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|e| err(&self.path, e))?;
        }
        // Recordings push what's written to disk about once a second, so a crash keeps it.
        if self.realtime && self.flushed.elapsed().as_secs_f64() >= 1.0 {
            self.flushed = std::time::Instant::now();
            // SAFETY: the output context is open; `pb` is its I/O context.
            unsafe {
                let pb = (*self.output.as_mut_ptr()).pb;
                if !pb.is_null() {
                    ffi::avio_flush(pb);
                }
            }
        }
        Ok(())
    }
}

impl FfmpegEncoder {
    /// Encodes `image` with presentation time `pts` (in the encoder's time base).
    fn send(&mut self, image: &Image, pts: i64) -> Result<(), MediaError> {
        let (w, h) = (self.source.width(), self.source.height());
        if (image.width, image.height) != (w, h) || image.bytes.len() != w as usize * h as usize * 4
        {
            return Err(err(
                &self.path,
                format!("{}×{} frame for a {w}×{h} video", image.width, image.height),
            ));
        }
        let row = w as usize * 4;
        let stride = self.source.stride(0);
        let data = self.source.data_mut(0);
        for (y, src) in image.bytes.chunks_exact(row).enumerate() {
            data[y * stride..y * stride + row].copy_from_slice(src);
        }
        self.writable()?;
        self.scaler
            .0
            .run(&self.source, &mut self.yuv)
            .map_err(|e| err(&self.path, e))?;
        self.encode_yuv(pts)
    }

    /// Makes the frame being filled ours alone: an encoder may still hold the last one.
    fn writable(&mut self) -> Result<(), MediaError> {
        // SAFETY: a live frame we own; FFmpeg copies the data first if it's shared.
        let r = unsafe { ffi::av_frame_make_writable(self.yuv.as_mut_ptr()) };
        if r < 0 {
            return Err(err(&self.path, ff::Error::from(r)));
        }
        Ok(())
    }

    /// Fills the frame from an already converted one (the GPU's YUV 4:2:0) and encodes it.
    fn send_yuv(&mut self, image: &YuvImage, pts: i64) -> Result<(), MediaError> {
        let (w, h) = (self.yuv.width() as usize, self.yuv.height() as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if (image.width as usize, image.height as usize) != (w, h)
            || image.bytes.len() != w * h + 2 * cw * ch
        {
            return Err(err(
                &self.path,
                format!(
                    "{}×{} YUV frame for a {w}×{h} video",
                    image.width, image.height
                ),
            ));
        }
        self.writable()?;
        let (luma, chroma) = image.bytes.split_at(w * h);
        let (cb, cr) = chroma.split_at(cw * ch);
        let copy_plane = |frame: &mut frame::Video, plane: usize, src: &[u8], row: usize| {
            let stride = frame.stride(plane);
            let data = frame.data_mut(plane);
            for (y, line) in src.chunks_exact(row).enumerate() {
                data[y * stride..y * stride + row].copy_from_slice(line);
            }
        };
        copy_plane(&mut self.yuv, 0, luma, w);
        if self.yuv.format() == Pixel::NV12 {
            // NV12: Cb and Cr interleaved.
            let stride = self.yuv.stride(1);
            let data = self.yuv.data_mut(1);
            for y in 0..ch {
                let line = &mut data[y * stride..y * stride + cw * 2];
                for x in 0..cw {
                    line[x * 2] = cb[y * cw + x];
                    line[x * 2 + 1] = cr[y * cw + x];
                }
            }
        } else {
            copy_plane(&mut self.yuv, 1, cb, cw);
            copy_plane(&mut self.yuv, 2, cr, cw);
        }
        self.encode_yuv(pts)
    }

    /// Encodes the filled frame with presentation time `pts`.
    fn encode_yuv(&mut self, pts: i64) -> Result<(), MediaError> {
        self.yuv.set_pts(Some(pts));
        let frame = match self.surfaces.as_mut() {
            #[cfg(target_os = "linux")]
            Some(surfaces) => surfaces.upload(&self.yuv).map_err(|e| err(&self.path, e))?,
            #[cfg(not(target_os = "linux"))]
            Some(never) => match *never {},
            None => &self.yuv,
        };
        self.encoder
            .send_frame(frame)
            .map_err(|e| err(&self.path, e))?;
        self.drain()
    }
}

impl VideoEncoder for FfmpegEncoder {
    fn push(&mut self, image: &Image, index: u64) -> Result<(), MediaError> {
        if self.realtime {
            return Err(err(
                &self.path,
                "recording encoders take times: use push_at",
            ));
        }
        self.send(image, index as i64)
    }

    /// Exports take frames converted on the GPU; recordings convert what capture hands over.
    fn takes_yuv(&self) -> bool {
        !self.realtime
    }

    fn push_yuv(&mut self, image: &YuvImage, index: u64) -> Result<(), MediaError> {
        if self.realtime {
            return Err(err(
                &self.path,
                "recording encoders take times: use push_at",
            ));
        }
        self.send_yuv(image, index as i64)
    }

    fn push_at(&mut self, image: &Image, seconds: f64) -> Result<(), MediaError> {
        if !self.realtime {
            return Err(err(
                &self.path,
                "export encoders take frame numbers: use push",
            ));
        }
        self.send(image, (seconds * f64::from(MICROSECONDS)).round() as i64)
    }

    fn push_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        let Some(a) = self.audio.as_mut() else {
            return Err(err(&self.path, "created without an audio track"));
        };
        a.pending.extend_from_slice(samples);
        self.encode_audio(false)
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.encoder.send_eof().map_err(|e| err(&self.path, e))?;
        self.drain()?;
        self.encode_audio(true)?;
        if let Some(a) = self.audio.as_mut() {
            a.encoder.send_eof().map_err(|e| err(&self.path, e))?;
        }
        self.drain_audio()?;
        // `Output::write_trailer` treats any non-zero result as an error, but the fragmented
        // muxer returns a positive byte count on success: only negative results are errors.
        // SAFETY: the output context is open and its header was written.
        let result = unsafe { ffi::av_write_trailer(self.output.as_mut_ptr()) };
        if result < 0 {
            return Err(err(&self.path, ff::Error::from(result)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(codec: Codec, realtime: bool) -> Vec<&'static str> {
        candidates(codec, realtime).iter().map(|c| c.0).collect()
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_order() {
        for realtime in [true, false] {
            assert_eq!(
                names(Codec::H264, realtime),
                ["h264_nvenc", "h264_vaapi", "libx264", "libopenh264"]
            );
            assert_eq!(
                names(Codec::Hevc, realtime),
                ["hevc_nvenc", "hevc_vaapi", "libx265", "libkvazaar"]
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn macos_order() {
        for realtime in [true, false] {
            assert_eq!(
                names(Codec::H264, realtime),
                [
                    "h264_videotoolbox",
                    "libx264",
                    "h264_videotoolbox",
                    "libopenh264"
                ]
            );
            assert_eq!(
                names(Codec::Hevc, realtime),
                [
                    "hevc_videotoolbox",
                    "libx265",
                    "hevc_videotoolbox",
                    "libkvazaar"
                ]
            );
        }
    }

    /// GPUs first (Media Foundation's hardware encoder among them), then software, with
    /// Media Foundation's software encoder ahead of OpenH264 and Kvazaar.
    #[test]
    #[cfg(target_os = "windows")]
    fn windows_order() {
        for realtime in [true, false] {
            assert_eq!(
                names(Codec::H264, realtime),
                [
                    "h264_nvenc",
                    "h264_amf",
                    "h264_qsv",
                    "h264_mf",
                    "libx264",
                    "h264_mf",
                    "libopenh264"
                ]
            );
            assert_eq!(
                names(Codec::Hevc, realtime),
                [
                    "hevc_nvenc",
                    "hevc_amf",
                    "hevc_qsv",
                    "hevc_mf",
                    "libx265",
                    "hevc_mf",
                    "libkvazaar"
                ]
            );
        }
    }

    /// Every list ends in software encoders, so a machine without a GPU encoder still encodes.
    #[test]
    fn software_last() {
        for codec in [Codec::H264, Codec::Hevc] {
            for realtime in [true, false] {
                let list = candidates(codec, realtime);
                let first_software = list
                    .iter()
                    .position(|(name, options)| !on_gpu(name, options))
                    .unwrap();
                assert!(
                    list[first_software..]
                        .iter()
                        .all(|(name, options)| !on_gpu(name, options)),
                    "{codec:?}"
                );
            }
        }
    }

    /// HEVC is tried first, then H.264 with its own encoders; H.264 has no fallback.
    #[test]
    fn hevc_falls_back_to_h264() {
        let settings = |codec| EncoderSettings {
            width: 64,
            height: 48,
            frame_rate: 30,
            codec,
            bitrate: 500_000,
            quality: None,
            audio: false,
            realtime: false,
            fragmented: false,
        };
        let hevc = plan(&settings(Codec::Hevc));
        let split = candidates(Codec::Hevc, false).len();
        assert!(hevc[..split].iter().all(|(kind, _)| *kind == Codec::Hevc));
        assert_eq!(
            hevc[split..].iter().map(|(_, c)| c.0).collect::<Vec<_>>(),
            names(Codec::H264, false)
        );
        assert!(
            plan(&settings(Codec::H264))
                .iter()
                .all(|(kind, _)| *kind == Codec::H264)
        );
    }

    #[test]
    fn encoder_kinds() {
        assert!(on_gpu("h264_mf", &[("hw_encoding", "1")]));
        assert!(!on_gpu("h264_mf", &[("rate_control", "u_vbr")]));
        assert!(on_gpu("hevc_videotoolbox", &[("allow_sw", "1")]));
        assert!(!on_gpu("hevc_videotoolbox", &[("require_sw", "1")]));
        assert!(!on_gpu("libx264", &[]));
        assert!(!on_gpu("libopenh264", &[]));
        assert_eq!(input_format("h264_qsv"), Pixel::NV12);
        assert_eq!(input_format("hevc_mf"), Pixel::NV12);
        assert_eq!(input_format("h264_videotoolbox"), Pixel::YUV420P);
        assert_eq!(input_format("libopenh264"), Pixel::YUV420P);
        assert_eq!(
            describe("h264_mf", &[("hw_encoding", "1")]),
            "h264_mf (GPU)"
        );
        assert_eq!(describe("h264_mf", &[]), "h264_mf (software)");
        assert_eq!(
            describe("h264_videotoolbox", &[("require_sw", "1")]),
            "h264_videotoolbox (software)"
        );
    }

    #[test]
    fn quality_options_per_encoder() {
        assert_eq!(quality_options("libx264", 24), [("crf", "24".to_string())]);
        assert_eq!(quality_options("libx265", 14), [("crf", "14".to_string())]);
        assert_eq!(
            quality_options("hevc_nvenc", 30),
            [
                ("rc", "vbr".to_string()),
                ("cq", "30".to_string()),
                ("b", "0".to_string())
            ]
        );
        // 0.684 of VideoToolbox's 0–1, in lambda units (118 each); none on Intel.
        let vt = quality_options("h264_videotoolbox", 24);
        if cfg!(target_arch = "x86_64") {
            assert!(vt.is_empty());
        } else {
            assert_eq!(
                vt,
                [
                    ("flags", "+qscale".to_string()),
                    ("global_quality", "8066".to_string())
                ]
            );
        }
        for name in [
            "libopenh264",
            "h264_amf",
            "hevc_qsv",
            "h264_mf",
            "h264_vaapi",
        ] {
            assert!(quality_options(name, 24).is_empty(), "{name}");
        }
    }

    /// At constant quality a still picture takes a fraction of what the bitrate would give it
    /// (x264, where this FFmpeg has it).
    #[test]
    fn constant_quality_spends_little_on_a_still_picture() {
        crate::init().unwrap();
        let Some(codec) = encoder::find_by_name("libx264") else {
            eprintln!("no libx264: skipped");
            return;
        };
        let size = |quality| {
            let settings = EncoderSettings {
                width: 640,
                height: 360,
                frame_rate: 30,
                codec: Codec::H264,
                bitrate: 4_000_000,
                quality,
                audio: false,
                realtime: false,
                fragmented: false,
            };
            let mut enc = open_video(codec, "libx264", &[], &settings, true)
                .unwrap()
                .encoder;
            let still = {
                let src = gradient(640, 360);
                let mut out = frame::Video::new(Pixel::YUV420P, 640, 360);
                scaler(640, 360, Pixel::YUV420P)
                    .unwrap()
                    .run(&src, &mut out)
                    .unwrap();
                out
            };
            let mut bytes = 0;
            let mut packet = ff::Packet::empty();
            for i in 0..60 {
                let mut f = still.clone();
                f.set_pts(Some(i));
                enc.send_frame(&f).unwrap();
                while enc.receive_packet(&mut packet).is_ok() {
                    bytes += packet.size();
                }
            }
            enc.send_eof().unwrap();
            while enc.receive_packet(&mut packet).is_ok() {
                bytes += packet.size();
            }
            bytes
        };
        let (at_quality, at_bitrate) = (size(Some(24)), size(None));
        assert!(
            at_quality * 2 < at_bitrate,
            "{at_quality} bytes at quality, {at_bitrate} at the bitrate"
        );
    }

    /// Asked for a quality, VideoToolbox keeps it (Apple Silicon) or opens at the bitrate
    /// (Intel): either way it opens.
    #[test]
    #[cfg(target_os = "macos")]
    fn videotoolbox_opens_with_a_quality() {
        crate::init().unwrap();
        let Some(codec) = encoder::find_by_name("h264_videotoolbox") else {
            return;
        };
        let settings = EncoderSettings {
            width: 320,
            height: 240,
            frame_rate: 30,
            codec: Codec::H264,
            bitrate: 1_000_000,
            quality: Some(24),
            audio: false,
            realtime: false,
            fragmented: false,
        };
        let (_, options) = candidates(Codec::H264, false).remove(0);
        let opened = open_video(codec, "h264_videotoolbox", &options, &settings, true).unwrap();
        eprintln!("{}", opened.label);
        test_frame(opened.encoder, &black(opened.format, 320, 240)).unwrap();
    }

    /// VideoToolbox encodes on the GPU and, forced to, in software: what a Mac without a
    /// hardware encoder (or with its sessions all taken) falls back to.
    #[test]
    #[cfg(target_os = "macos")]
    fn videotoolbox_encodes_with_and_without_gpu() {
        crate::init().unwrap();
        for (kind, name) in [
            (Codec::H264, "h264_videotoolbox"),
            (Codec::Hevc, "hevc_videotoolbox"),
        ] {
            let Some(codec) = encoder::find_by_name(name) else {
                eprintln!("{name}: not in this FFmpeg, skipped");
                continue;
            };
            for realtime in [false, true] {
                let settings = EncoderSettings {
                    width: 320,
                    height: 240,
                    frame_rate: 30,
                    codec: kind,
                    bitrate: 1_000_000,
                    quality: None,
                    audio: false,
                    realtime,
                    fragmented: false,
                };
                // The GPU candidate, then the software one.
                for (_, options) in candidates(kind, realtime)
                    .into_iter()
                    .filter(|c| c.0 == name)
                {
                    let opened = open_video(codec, name, &options, &settings, true)
                        .unwrap_or_else(|e| panic!("{name} {options:?}: {e}"));
                    test_frame(
                        opened.encoder,
                        &black(opened.format, settings.width, settings.height),
                    )
                    .unwrap_or_else(|e| panic!("{name} {options:?}: {e}"));
                }
            }
        }
    }

    #[test]
    fn options_unchanged() {
        let options = |codec, realtime, name| {
            candidates(codec, realtime)
                .into_iter()
                .find(|c| c.0 == name)
                .unwrap()
                .1
        };
        assert_eq!(
            options(Codec::H264, true, "libx264"),
            [("preset", "veryfast"), ("profile", "high")]
        );
        assert_eq!(options(Codec::H264, true, "libopenh264"), []);
        assert_eq!(
            options(Codec::H264, false, "libopenh264"),
            [("profile", "high")]
        );
        assert_eq!(
            options(Codec::Hevc, true, "libx265"),
            [("preset", "ultrafast"), ("x265-params", "log-level=error")]
        );
        if cfg!(not(target_os = "macos")) {
            assert_eq!(
                options(Codec::H264, false, "h264_nvenc"),
                [("preset", "p5"), ("profile", "high")]
            );
            assert_eq!(options(Codec::Hevc, true, "hevc_nvenc"), [("preset", "p2")]);
        }
    }

    /// Media Foundation: the GPU's encoder is the software one's options plus `hw_encoding`.
    #[test]
    #[cfg(target_os = "windows")]
    fn media_foundation_options() {
        for realtime in [true, false] {
            let list = candidates(Codec::H264, realtime);
            let mf: Vec<_> = list.iter().filter(|c| c.0 == "h264_mf").collect();
            assert_eq!(mf.len(), 2);
            assert_eq!(mf[0].1[0], ("hw_encoding", "1"));
            assert_eq!(mf[0].1[1..], mf[1].1[..]);
        }
    }

    /// VideoToolbox may use Apple's software encoder, then is tried with it alone; the two
    /// differ only in that.
    #[test]
    #[cfg(target_os = "macos")]
    fn videotoolbox_allows_software() {
        for codec in [Codec::H264, Codec::Hevc] {
            for realtime in [true, false] {
                let list = candidates(codec, realtime);
                let vt: Vec<_> = list
                    .iter()
                    .filter(|c| c.0.ends_with("_videotoolbox"))
                    .collect();
                assert_eq!(vt.len(), 2);
                assert_eq!(vt[0].1[0], ("allow_sw", "1"));
                assert_eq!(vt[1].1[0], ("require_sw", "1"));
                assert_eq!(vt[0].1[1..], vt[1].1[1..]);
            }
        }
    }

    fn gradient(w: u32, h: u32) -> frame::Video {
        let mut f = frame::Video::new(Pixel::BGRA, w, h);
        let stride = f.stride(0);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = y * stride + x * 4;
                let px = [(x * 7) as u8, (y * 11) as u8, (x * y) as u8, 255];
                f.data_mut(0)[o..o + 4].copy_from_slice(&px);
            }
        }
        f
    }

    /// The NV12 sent to VA-API holds the samples the software path encodes: same matrix, range
    /// and chroma siting. Luma is identical; chroma differs only by swscale's ordered dither
    /// (its interleaved writer starts the pattern elsewhere): at most 1, under 0.1 on average.
    /// A matrix, range or siting difference would be several levels on this gradient.
    #[test]
    fn nv12_matches_yuv420p() {
        crate::init().unwrap();
        let (w, h) = (130u32, 66u32);
        let src = gradient(w, h);
        let convert = |format| {
            let mut out = frame::Video::new(format, w, h);
            scaler(w, h, format).unwrap().run(&src, &mut out).unwrap();
            out
        };
        let (yuv, nv12) = (convert(Pixel::YUV420P), convert(Pixel::NV12));
        assert_eq!(nv12.planes(), 2);
        for y in 0..h as usize {
            assert_eq!(
                yuv.data(0)[y * yuv.stride(0)..][..w as usize],
                nv12.data(0)[y * nv12.stride(0)..][..w as usize],
            );
        }
        let (cw, ch) = (w as usize / 2, h as usize / 2);
        assert_eq!(nv12.plane_height(1) as usize, ch);
        let mut bias = [0i64; 2];
        for y in 0..ch {
            let uv = &nv12.data(1)[y * nv12.stride(1)..][..cw * 2];
            for (c, plane) in [1, 2].into_iter().enumerate() {
                let planar = &yuv.data(plane)[y * yuv.stride(plane)..][..cw];
                for (x, &p) in planar.iter().enumerate() {
                    let d = i64::from(uv[x * 2 + c]) - i64::from(p);
                    assert!(d.abs() <= 1, "chroma {c} at ({x}, {y}): {d}");
                    bias[c] += d;
                }
            }
        }
        for b in bias {
            assert!((b as f64 / (cw * ch) as f64).abs() < 0.1, "bias {bias:?}");
        }
    }

    /// The test frame is what black BGRA converts to.
    #[test]
    fn black_is_converted_black() {
        crate::init().unwrap();
        for format in [Pixel::YUV420P, Pixel::NV12] {
            let mut src = frame::Video::new(Pixel::BGRA, 16, 8);
            for px in src.data_mut(0).as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }
            let mut out = frame::Video::new(format, 16, 8);
            scaler(16, 8, format).unwrap().run(&src, &mut out).unwrap();
            let expected = black(format, 16, 8);
            for plane in 0..out.planes() {
                // Bytes per row: chroma is half width, NV12 interleaves two samples.
                let width = if plane == 0 || format == Pixel::NV12 {
                    16
                } else {
                    8
                };
                for y in 0..out.plane_height(plane) as usize {
                    assert_eq!(
                        out.data(plane)[y * out.stride(plane)..][..width],
                        expected.data(plane)[y * expected.stride(plane)..][..width],
                        "{format:?} plane {plane}"
                    );
                }
            }
        }
    }

    /// The probe passes a working encoder: the first software one this FFmpeg has (the logic is
    /// the same for the GPU's).
    #[test]
    fn test_frame_encodes() {
        crate::init().unwrap();
        let settings = EncoderSettings {
            width: 64,
            height: 48,
            frame_rate: 30,
            codec: Codec::H264,
            bitrate: 500_000,
            quality: None,
            audio: false,
            realtime: true,
            fragmented: false,
        };
        let (codec, (name, options)) = candidates(Codec::H264, true)
            .into_iter()
            .filter(|(name, options)| !on_gpu(name, options))
            .find_map(|c| Some((encoder::find_by_name(c.0)?, c)))
            .expect("no software H.264 encoder");
        let format = input_format(name);
        let enc = configure(codec, &settings, format, true)
            .unwrap()
            .open_with(dictionary(&options))
            .unwrap();
        test_frame(enc, &black(format, 64, 48)).unwrap();
    }
}
