//! FFmpeg decoding and encoding for the export pipeline (the Linux and Windows backend, and the
//! editor's exports on the Mac).
//!
//! Frames go through system memory for now: decoded to BGRA, composited, read back and
//! converted to YUV for the encoder, which is the GPU's where there is one (VideoToolbox, NVENC,
//! AMF, Quick Sync, Media Foundation, or VA-API on Linux with the YUV uploaded) and software
//! otherwise. Hardware decode, and encode without CPU copies, come later.

mod audio;
mod audio_writer;
mod colorspace;
mod decoder;
mod encoder;
#[cfg(target_os = "linux")]
mod vaapi;

pub use audio::FfmpegAudioDecoder;
pub use audio_writer::FfmpegAudioWriter;
pub use decoder::{FfmpegDecoder, Probe, probe};
pub use encoder::FfmpegEncoder;

use ffmpeg_next as ff;

/// Initializes FFmpeg once, logging only errors (encoders otherwise print statistics).
fn init() -> Result<(), ff::Error> {
    ff::init()?;
    ff::util::log::set_level(ff::util::log::Level::Error);
    Ok(())
}

/// How much of a media file can be played (seconds): the end of its last whole packet. Works
/// on files cut short by a crash (fragmented recordings), where the header's length is missing.
pub fn readable_duration(path: &std::path::Path) -> Option<f64> {
    init().ok()?;
    let mut input = ffmpeg_next::format::input(path).ok()?;
    let mut end = 0.0f64;
    let streams: Vec<(usize, f64)> = input
        .streams()
        .map(|s| (s.index(), f64::from(s.time_base())))
        .collect();
    for (stream, packet) in input.packets() {
        let Some(&(_, tb)) = streams.iter().find(|(i, _)| *i == stream.index()) else {
            continue;
        };
        if let Some(pts) = packet.pts().or(packet.dts()) {
            end = end.max((pts + packet.duration().max(0)) as f64 * tb);
        }
    }
    (end > 0.0).then_some(end)
}

/// Peak levels of an audio file in `buckets` equal slices of its length, scaled so the loudest
/// is 1 (the timeline's waveform, as the Mac app draws it).
pub fn waveform(path: &std::path::Path, buckets: usize) -> Option<Vec<f32>> {
    use screenshark_media::audio::{AudioDecoder, SAMPLE_RATE};
    if buckets == 0 {
        return None;
    }
    let mut decoder = FfmpegAudioDecoder::open(path).ok()?;
    let total = (decoder.duration() * f64::from(SAMPLE_RATE)).round() as usize;
    if total == 0 {
        return None;
    }
    let mut out = vec![0.0f32; buckets];
    let chunk = SAMPLE_RATE as usize;
    let mut buf = vec![0.0f32; chunk * 2];
    let mut position = 0usize;
    while position < total {
        let n = chunk.min(total - position);
        decoder
            .read(position as f64 / f64::from(SAMPLE_RATE), &mut buf[..n * 2])
            .ok()?;
        for (i, frame) in buf[..n * 2].as_chunks::<2>().0.iter().enumerate() {
            let bucket = ((position + i) * buckets / total).min(buckets - 1);
            out[bucket] = out[bucket].max(frame[0].abs()).max(frame[1].abs());
        }
        position += n;
    }
    let top = out.iter().copied().fold(0.0f32, f32::max);
    if top > 0.0 {
        out.iter_mut().for_each(|v| *v = (*v / top).min(1.0));
    }
    Some(out)
}
