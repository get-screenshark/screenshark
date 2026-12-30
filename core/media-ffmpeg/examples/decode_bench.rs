//! Decoding cost for playback: `cargo run --release -p screenshark-media-ffmpeg
//! --example decode_bench -- <video> [frames]`. Times decoding alone, then decoding with the
//! conversion to BGRA that previews and exports use, frame after frame.

use std::time::Instant;

use ffmpeg_next as ff;
use screenshark_media::VideoDecoder;
use screenshark_media_ffmpeg::FfmpegDecoder;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = std::path::PathBuf::from(args.first().expect("a video file"));
    let frames: usize = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(240);

    // Decoding only, with the decoder's frame threads.
    ff::init().unwrap();
    let mut input = ff::format::input(&path).unwrap();
    let st = input.streams().best(ff::media::Type::Video).unwrap();
    let (index, rate) = (st.index(), f64::from(st.avg_frame_rate()));
    let mut ctx = ff::codec::context::Context::from_parameters(st.parameters()).unwrap();
    ctx.set_threading(ff::codec::threading::Config::kind(
        ff::codec::threading::Type::Frame,
    ));
    let mut decoder = ctx.decoder().video().unwrap();
    println!(
        "{}×{} {:?} {:.0} fps, {}",
        decoder.width(),
        decoder.height(),
        decoder.format(),
        rate,
        decoder
            .codec()
            .map(|c| c.name().to_string())
            .unwrap_or_default()
    );
    let start = Instant::now();
    let mut n = 0;
    let mut f = ff::frame::Video::empty();
    for (s, packet) in input.packets() {
        if s.index() != index {
            continue;
        }
        decoder.send_packet(&packet).unwrap();
        while decoder.receive_frame(&mut f).is_ok() {
            n += 1;
        }
        if n >= frames {
            break;
        }
    }
    let decode = start.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("decode only:        {decode:6.2} ms/frame ({n} frames)");

    // As the preview asks: each frame in turn, converted to BGRA.
    let mut d = FfmpegDecoder::open(&path).unwrap();
    let start = Instant::now();
    for i in 0..frames {
        d.frame_at(i as f64 / rate).unwrap();
    }
    let both = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    println!("decode + to BGRA:   {both:6.2} ms/frame");
    println!("conversion share:   {:6.2} ms/frame", both - decode);

    // Playback: each frame in turn, as the decoded planes the preview uploads.
    let mut d = FfmpegDecoder::open(&path).unwrap();
    let start = Instant::now();
    for i in 0..frames {
        d.yuv_frame_at(i as f64 / rate).unwrap();
    }
    let planes = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    println!("decode as planes:   {planes:6.2} ms/frame");

    // Scrubbing forward: jumps of 3 s, as the decoded planes (what the preview takes).
    let mut d = FfmpegDecoder::open(&path).unwrap();
    let length = screenshark_media_ffmpeg::readable_duration(&path).unwrap_or(30.0);
    let (mut t, mut jumps) = (0.0, 0);
    let start = Instant::now();
    while t < length - 3.0 && jumps < 20 {
        t += 3.0;
        d.yuv_frame_at(t).unwrap();
        jumps += 1;
    }
    if jumps > 0 {
        let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(jumps);
        println!("jump 3 s ahead:     {ms:6.1} ms ({jumps} jumps)");
    }
}
