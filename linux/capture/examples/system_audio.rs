//! Lists apps playing sound, then records what apps play (all of them, or only those named
//! with `--app`) and prints the level every half second. `--tone` plays a tone from this
//! program throughout, which neither the list nor the recording should have.
//!
//! ```sh
//! cargo run --release -p screenshark-capture-linux --example system_audio -- \
//!     [--app pw-play]... [--seconds 5] [--tone]
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use screenshark_capture_linux::{AudioOutput, AudioSource, AudioStream, audio_apps};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let secs: f64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(5.0);
    let apps: Vec<String> = args
        .windows(2)
        .filter(|w| w[0] == "--app")
        .map(|w| w[1].clone())
        .collect();
    let _tone = args.iter().any(|a| a == "--tone").then(|| {
        AudioOutput::start(|| {
            let mut t = 0u64;
            move |out: &mut [f32]| {
                for frame in out.as_chunks_mut::<2>().0 {
                    let s = (t as f32 * 440.0 / 48_000.0 * std::f32::consts::TAU).sin() * 0.5;
                    *frame = [s, s];
                    t += 1;
                }
            }
        })
    });
    if _tone.is_some() {
        // Playing by the time the apps are listed.
        std::thread::sleep(Duration::from_millis(500));
    }
    for a in audio_apps() {
        println!("app: {} — {}", a.name, a.id);
    }
    let source = if apps.is_empty() {
        AudioSource::System
    } else {
        AudioSource::Apps(apps)
    };
    println!("recording {source:?} (pid {})", std::process::id());
    let peak = Arc::new(Mutex::new(0.0f32));
    let p = peak.clone();
    let stream = AudioStream::start(source, 2, move |_, samples| {
        let mut p = p.lock().unwrap();
        *p = samples.iter().fold(*p, |m, s| m.max(s.abs()));
    })?;
    let start = Instant::now();
    while start.elapsed().as_secs_f64() < secs {
        std::thread::sleep(Duration::from_millis(500));
        let level = std::mem::take(&mut *peak.lock().unwrap());
        println!("{:5.1} s  peak {level:.3}", start.elapsed().as_secs_f64());
    }
    stream.stop();
    Ok(())
}
