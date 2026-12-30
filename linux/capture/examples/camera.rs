//! Lists cameras and streams the first (or `--id ID`) for a few seconds, printing frame stats.
//! `--save FILE.ppm` keeps the last frame.
//!
//! ```sh
//! cargo run --release -p screenshark-capture-linux --example camera -- [--id ID] [--max-height 1080] [--save frame.ppm]
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use screenshark_capture::now;
use screenshark_capture_linux::{CameraStream, cameras};
use screenshark_raster::Image;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    if args.iter().any(|a| a == "--formats") {
        use v4l::video::Capture;
        for i in 0..8 {
            let Ok(d) = v4l::Device::new(i) else { continue };
            let fmts = d.enum_formats().unwrap_or_default();
            for f in fmts {
                let sizes: Vec<String> = d
                    .enum_framesizes(f.fourcc)
                    .unwrap_or_default()
                    .into_iter()
                    .flat_map(|s| s.size.to_discrete())
                    .map(|s| format!("{}x{}", s.width, s.height))
                    .collect();
                println!("video{i}: {} {}", f.fourcc, sizes.join(" "));
            }
        }
        return Ok(());
    }
    let started = Instant::now();
    let list = cameras();
    println!(
        "Listed in {:.0} ms:",
        started.elapsed().as_secs_f64() * 1000.0
    );
    for c in &list {
        println!("{} — {}", c.name, c.id);
    }
    let Some(id) = arg("--id").or_else(|| list.first().map(|c| c.id.clone())) else {
        println!("No cameras.");
        return Ok(());
    };
    let max: u32 = arg("--max-height")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1080);
    let stats = Arc::new(Mutex::new((0u32, 0.0f64, 0.0f64)));
    // The frame's age when it arrives (capture time to callback), summed, for the average.
    let age = Arc::new(Mutex::new(0.0f64));
    let last: Arc<Mutex<Option<Image>>> = Arc::default();
    let (s, a, l) = (stats.clone(), age.clone(), last.clone());
    let opened = Instant::now();
    let stream = CameraStream::start(&id, max, move |t, image| {
        *a.lock().unwrap() += now() - t;
        let mut st = s.lock().unwrap();
        if st.0 == 0 {
            st.1 = t;
            println!("First frame {}×{}", image.width, image.height);
        }
        st.0 += 1;
        if t - st.2 > 0.2 && st.0 > 1 {
            println!("gap of {:.2} s after frame {}", t - st.2, st.0);
        }
        st.2 = t;
        *l.lock().unwrap() = Some(image);
    })?;
    println!(
        "Streaming {}×{} (opened in {:.0} ms)…",
        stream.size.0,
        stream.size.1,
        opened.elapsed().as_secs_f64() * 1000.0
    );
    let secs: u64 = arg("--seconds").and_then(|v| v.parse().ok()).unwrap_or(3);
    std::thread::sleep(Duration::from_secs(secs));
    let stopping = Instant::now();
    stream.stop();
    println!(
        "Stopped in {:.0} ms",
        stopping.elapsed().as_secs_f64() * 1000.0
    );
    let (n, a, b) = *stats.lock().unwrap();
    println!(
        "{n} frames over {:.2} s ({:.1} fps), {:.1} ms old on arrival",
        b - a,
        f64::from(n.saturating_sub(1)) / (b - a).max(1e-6),
        *age.lock().unwrap() / f64::from(n.max(1)) * 1000.0
    );
    if let (Some(path), Some(image)) = (arg("--save"), last.lock().unwrap().take()) {
        // Binary PPM: RGB from our BGRA.
        let mut ppm = format!("P6\n{} {}\n255\n", image.width, image.height).into_bytes();
        for px in image.bytes.as_chunks::<4>().0 {
            ppm.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        std::fs::write(&path, ppm)?;
        println!("Saved {path}");
    }
    Ok(())
}
