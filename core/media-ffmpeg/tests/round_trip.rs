//! Encoding frames and decoding them again.

use screenshark_media::audio::SAMPLE_RATE;
use screenshark_media::{AudioDecoder, Codec, EncoderSettings, Image, VideoDecoder, VideoEncoder};
use screenshark_media_ffmpeg::{FfmpegAudioDecoder, FfmpegDecoder, FfmpegEncoder};

const COLOURS: [[u8; 3]; 4] = [[220, 40, 40], [40, 200, 60], [50, 60, 210], [240, 240, 240]];

fn image(rgb: [u8; 3], w: u32, h: u32) -> Image {
    let px = [rgb[2], rgb[1], rgb[0], 255];
    Image {
        width: w,
        height: h,
        bytes: px.repeat((w * h) as usize),
    }
}

/// The colour at the image's centre, as RGB.
fn centre(image: &Image) -> [u8; 3] {
    let o = ((image.height / 2 * image.width + image.width / 2) * 4) as usize;
    [image.bytes[o + 2], image.bytes[o + 1], image.bytes[o]]
}

fn close(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6)
}

/// Frames `0..12` at 10 fps; frame `k` shows colour `k / 3`.
fn write(path: &std::path::Path, codec: Codec) {
    let (w, h) = (128, 96);
    let mut enc = FfmpegEncoder::create(
        path,
        &EncoderSettings {
            width: w,
            height: h,
            frame_rate: 10,
            codec,
            bitrate: 2_000_000,
            quality: None,
            audio: false,
            realtime: false,
            fragmented: false,
        },
    )
    .unwrap();
    for k in 0..12u64 {
        enc.push(&image(COLOURS[k as usize / 3], w, h), k).unwrap();
    }
    enc.finish().unwrap();
}

fn check(codec: Codec, name: &str) {
    let path =
        std::env::temp_dir().join(format!("osc-round-trip-{name}-{}.mp4", std::process::id()));
    write(&path, codec);
    let mut dec = FfmpegDecoder::open(&path).unwrap();
    assert_eq!(dec.size(), (128, 96));

    let mut at = |t: f64| {
        let f = dec.frame_at(t).unwrap().unwrap();
        (centre(f.image), f.time, f.serial)
    };
    // The frame presented at or before each time, colours within YUV rounding.
    let (c, time, s0) = at(0.0);
    assert!(close(c, COLOURS[0]) && time == 0.0, "{c:?} at {time}");
    let (c, time, s1) = at(0.05);
    assert_eq!((s1, time), (s0, 0.0), "same frame until the next one");
    assert!(close(c, COLOURS[0]));
    let (c, time, _) = at(0.35);
    assert!(
        close(c, COLOURS[1]) && (time - 0.3).abs() < 1e-6,
        "{c:?} at {time}"
    );
    let (c, _, _) = at(1.15);
    assert!(close(c, COLOURS[3]), "{c:?}");
    // Past the end: the last frame.
    let (c, time, _) = at(5.0);
    assert!(
        close(c, COLOURS[3]) && (time - 1.1).abs() < 1e-6,
        "{c:?} at {time}"
    );
    // Backwards: seeks.
    let (c, time, serial) = at(0.65);
    assert!(
        close(c, COLOURS[2]) && (time - 0.6).abs() < 1e-6,
        "{c:?} at {time}"
    );
    // The same frame as its decoded planes, for the GPU to convert.
    let f = dec
        .yuv_frame_at(0.65)
        .unwrap()
        .expect("4:2:0 video comes as planes");
    let p = f.planes;
    assert_eq!(
        (p.width, p.height, f.time, f.serial),
        (128, 96, time, serial)
    );
    assert_eq!(p.matrix, screenshark_media::YuvMatrix::Bt709);
    assert!(p.y.len() >= (p.y_stride * 95 + 128) as usize);
    assert!(p.cb.len() >= (p.chroma_stride * 47 + 64) as usize && p.cr.len() == p.cb.len());
    // Windows won't delete a file that's open.
    drop(dec);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn h264_round_trip() {
    check(Codec::H264, "h264");
}

#[test]
fn hevc_round_trip() {
    check(Codec::Hevc, "hevc");
}

#[test]
fn wrong_frame_size_is_an_error() {
    let path = std::env::temp_dir().join(format!("osc-wrong-size-{}.mp4", std::process::id()));
    let mut enc = FfmpegEncoder::create(
        &path,
        &EncoderSettings {
            width: 64,
            height: 64,
            frame_rate: 30,
            codec: Codec::H264,
            bitrate: 500_000,
            quality: None,
            audio: false,
            realtime: false,
            fragmented: false,
        },
    )
    .unwrap();
    assert!(enc.push(&image(COLOURS[0], 32, 32), 0).is_err());
    let _ = std::fs::remove_file(&path);
}

/// A 440 Hz tone in the left channel and silence in the right, written with one second of
/// video and read back.
#[test]
fn audio_round_trip() {
    let path = std::env::temp_dir().join(format!("osc-audio-{}.mp4", std::process::id()));
    let mut enc = FfmpegEncoder::create(
        &path,
        &EncoderSettings {
            width: 64,
            height: 64,
            frame_rate: 10,
            codec: Codec::H264,
            bitrate: 500_000,
            quality: None,
            audio: true,
            realtime: false,
            fragmented: false,
        },
    )
    .unwrap();
    let rate = SAMPLE_RATE as usize;
    for k in 0..10u64 {
        enc.push(&image(COLOURS[0], 64, 64), k).unwrap();
        // Uneven chunks, as the export pushes them.
        let (a, b) = (k as usize * rate / 10, (k as usize + 1) * rate / 10);
        let chunk: Vec<f32> = (a..b)
            .flat_map(|i| {
                let t = i as f64 / f64::from(SAMPLE_RATE);
                [0.5 * (std::f64::consts::TAU * 440.0 * t).sin() as f32, 0.0]
            })
            .collect();
        enc.push_audio(&chunk).unwrap();
    }
    enc.finish().unwrap();
    // The file stays open until the encoder goes (Windows won't delete it before).
    drop(enc);

    let mut dec = FfmpegAudioDecoder::open(&path).unwrap();
    assert!(
        (dec.duration() - 1.0).abs() < 0.03,
        "duration {}",
        dec.duration()
    );
    let mut buf = vec![0.0f32; rate / 2 * 2];
    dec.read(0.25, &mut buf).unwrap();
    let left: Vec<f32> = buf.iter().step_by(2).copied().collect();
    let right_peak = buf
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0f32, |m, v| m.max(v.abs()));
    let rms = (left.iter().map(|v| v * v).sum::<f32>() / left.len() as f32).sqrt();
    assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {rms}");
    assert!(right_peak < 0.02, "right channel {right_peak}");
    let crossings = left
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    assert!((218..=222).contains(&crossings), "{crossings} crossings");
    // In sync: the first audible sample is at time 0 (encoder priming skipped), so the tone's
    // phase at 0.25 s matches the source (a 440 Hz sine starts its cycle on whole quarter
    // seconds: 110 cycles).
    let mut start = vec![0.0f32; 96];
    dec.read(0.25, &mut start).unwrap();
    let expected: Vec<f32> = (0..48)
        .map(|i| 0.5 * (std::f64::consts::TAU * 440.0 * (0.25 + i as f64 / 48_000.0)).sin() as f32)
        .collect();
    let error = start
        .iter()
        .step_by(2)
        .zip(&expected)
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    assert!(error < 0.05, "out of sync by up to {error}");
    // Reading backwards seeks.
    let mut again = vec![0.0f32; 96];
    dec.read(0.25, &mut again).unwrap();
    let diff = again
        .iter()
        .zip(&start)
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    assert!(diff < 1e-3, "re-read differs by {diff}");
    drop(dec);
    std::fs::remove_file(&path).unwrap();
}

/// Recording mode: frames at irregular capture times (a screen only sends frames when it
/// changes) come back at those times, from a fragmented `.mov`.
#[test]
fn variable_frame_rate_recording() {
    let path = std::env::temp_dir().join(format!("osc-vfr-{}.mov", std::process::id()));
    let mut enc = FfmpegEncoder::create(
        &path,
        &EncoderSettings {
            width: 128,
            height: 96,
            frame_rate: 60,
            codec: Codec::H264,
            bitrate: 2_000_000,
            quality: None,
            audio: false,
            realtime: true,
            fragmented: false,
        },
    )
    .unwrap();
    let times = [0.0, 0.016, 0.5, 0.517, 2.0, 2.25];
    for (i, &t) in times.iter().enumerate() {
        enc.push_at(&image(COLOURS[i % 4], 128, 96), t).unwrap();
    }
    assert!(
        enc.push(&image(COLOURS[0], 128, 96), 0).is_err(),
        "frame numbers are for exports"
    );
    enc.finish().unwrap();
    drop(enc);

    let mut dec = FfmpegDecoder::open(&path).unwrap();
    for (i, &t) in times.iter().enumerate() {
        // Just after each capture time: that frame. Just before the next: still that frame.
        let f = dec.frame_at(t + 0.001).unwrap().unwrap();
        assert!(
            (f.time - t).abs() < 1e-3 && close(centre(f.image), COLOURS[i % 4]),
            "{t}: {}",
            f.time
        );
        if let Some(&next) = times.get(i + 1) {
            let f = dec.frame_at(next - 0.002).unwrap().unwrap();
            assert!((f.time - t).abs() < 1e-3, "before {next}: {}", f.time);
        }
    }
    drop(dec);
    std::fs::remove_file(&path).unwrap();
}

/// A keyframe is one decode: the frame at or before the time where decoding can start (here
/// the first, as the 1.2 s clip is one group of pictures); exact frames still follow after.
#[test]
fn keyframe_at_takes_the_keyframe_before() {
    let path = std::env::temp_dir().join(format!("osc-keyframe-{}.mp4", std::process::id()));
    write(&path, Codec::H264);
    let mut dec = FfmpegDecoder::open(&path).unwrap();
    let f = dec.keyframe_at(1.0).unwrap().unwrap();
    assert_eq!(f.time, 0.0);
    assert!(close(centre(f.image), COLOURS[0]));
    let f = dec.frame_at(1.0).unwrap().unwrap();
    assert!((f.time - 1.0).abs() < 1e-6, "{}", f.time);
    assert!(close(centre(f.image), COLOURS[3]));
    drop(dec);
    std::fs::remove_file(&path).unwrap();
}

/// Decoded on the GPU (VideoToolbox on the Mac; software elsewhere), frames come back as
/// decoded on the CPU: as BGRA, and as 8-bit planes the preview hands to the GPU.
#[test]
fn decodes_on_the_gpu() {
    let path = std::env::temp_dir().join(format!("osc-gpu-decode-{}.mp4", std::process::id()));
    write(&path, Codec::H264);
    let mut dec = FfmpegDecoder::open_on_gpu(&path).unwrap();
    for (t, colour) in [(0.0, 0), (0.35, 1), (0.75, 2), (1.15, 3)] {
        let f = dec.frame_at(t).unwrap().unwrap();
        assert!(close(centre(f.image), COLOURS[colour]), "at {t}");
    }
    let f = dec.yuv_frame_at(0.35).unwrap().expect("planes");
    let p = f.planes;
    assert_eq!((p.width, p.height), (128, 96));
    assert!(p.y.len() >= 128 * 96 && p.cb.len() >= 64 * 48 && p.cr.len() >= 64 * 48);
    // Green's chroma: Cb and Cr both below the middle, so they weren't swapped or mixed.
    let (cb, cr) = (
        p.cb[24 * p.chroma_stride as usize + 32],
        p.cr[24 * p.chroma_stride as usize + 32],
    );
    assert!(cb < 110 && cr < 110, "cb {cb} cr {cr}");
    drop(dec);
    std::fs::remove_file(&path).unwrap();
}

/// Encodes 10 s of changing 640×360 frames, with `fragmented`; the file as it was every
/// second while encoding, and as finished.
fn snapshots(fragmented: bool, name: &str) -> (Vec<Vec<u8>>, Vec<u8>, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("osc-append-{name}-{}.mp4", std::process::id()));
    let (w, h, fps) = (640, 360, 30u64);
    let mut enc = FfmpegEncoder::create(
        &path,
        &EncoderSettings {
            width: w,
            height: h,
            frame_rate: fps as u32,
            codec: Codec::H264,
            bitrate: 2_000_000,
            quality: None,
            audio: false,
            realtime: false,
            fragmented,
        },
    )
    .unwrap();
    let mut seen = Vec::new();
    for k in 0..10 * fps {
        // Noise, so every frame costs bytes (a flat colour compresses to almost nothing).
        let mut seed = k.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let bytes = (0..w * h)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let v = seed.to_le_bytes();
                [v[0], v[1], v[2], 255]
            })
            .collect();
        enc.push(
            &Image {
                width: w,
                height: h,
                bytes,
            },
            k,
        )
        .unwrap();
        if k % fps == fps - 1 {
            seen.push(std::fs::read(&path).unwrap());
        }
    }
    enc.finish().unwrap();
    (seen, std::fs::read(&path).unwrap(), path)
}

/// Shared links upload the export while it's encoded: what's written must never change after.
#[test]
fn fragmented_exports_are_only_appended_to() {
    let (seen, last, path) = snapshots(true, "fragmented");
    assert!(
        seen.iter().any(|s| s.len() > 1000),
        "the file grows while encoding"
    );
    for (i, s) in seen.iter().enumerate() {
        assert!(
            last.starts_with(s),
            "bytes written by second {} changed later",
            i + 1
        );
    }
    // And it plays: a frame from the end.
    let mut dec = FfmpegDecoder::open(&path).unwrap();
    assert!(dec.frame_at(9.5).unwrap().is_some());
    let _ = std::fs::remove_file(path);
}

/// The usual export (faststart) moves its index to the front when it finishes, rewriting
/// the file: why shared links don't use it.
#[test]
fn faststart_exports_are_rewritten() {
    let (seen, last, path) = snapshots(false, "faststart");
    let grown = seen
        .iter()
        .filter(|s| s.len() > 1000)
        .last()
        .expect("grows while encoding");
    assert!(!last.starts_with(grown));
    let _ = std::fs::remove_file(path);
}
