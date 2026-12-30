//! Lists microphones and apps playing audio, then captures the default microphone and the
//! system output for a few seconds and prints their levels.
//!
//! ```sh
//! cargo run --release -p screenshark-capture-linux --example audio -- [--seconds 3]
//! ```

use std::sync::{Arc, Mutex};
use std::time::Duration;

use screenshark_capture_linux::{AudioSource, AudioStream, audio_apps, microphones};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let secs: u64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    for m in microphones() {
        println!("microphone: {} — {}", m.name, m.id);
    }
    for a in audio_apps() {
        println!("app: {} — {}", a.name, a.id);
    }
    for (label, source, channels) in [
        ("microphone", AudioSource::Microphone(None), 1),
        ("system", AudioSource::System, 2),
    ] {
        let stats = Arc::new(Mutex::new((0usize, 0.0f32)));
        let s = stats.clone();
        let stream = AudioStream::start(source, channels, move |_, samples| {
            let mut st = s.lock().unwrap();
            st.0 += samples.len() / channels as usize;
            st.1 = samples.iter().fold(st.1, |m, x| m.max(x.abs()));
        })?;
        std::thread::sleep(Duration::from_secs(secs));
        stream.stop();
        let (frames, peak) = *stats.lock().unwrap();
        println!(
            "{label}: {frames} frames in {secs} s ({:.0} Hz), peak {peak:.3}",
            frames as f64 / secs as f64
        );
    }
    Ok(())
}
