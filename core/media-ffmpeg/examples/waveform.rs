//! Prints a summary of an audio file's waveform: `waveform <file>`.
fn main() {
    let path = std::env::args().nth(1).expect("usage: waveform <file>");
    match screenshark_media_ffmpeg::waveform(std::path::Path::new(&path), 2000) {
        Some(w) => {
            let lit = w.iter().filter(|v| **v > 0.05).count();
            println!(
                "{} buckets, {lit} above 5%, mean {:.3}",
                w.len(),
                w.iter().sum::<f32>() / w.len() as f32
            );
        }
        None => println!("no waveform"),
    }
}
