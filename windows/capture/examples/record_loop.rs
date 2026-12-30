//! Records the primary display again and again in one process, for watching its memory and
//! handles from outside (a leak grows with every recording): `cargo run --release -p
//! screenshark-capture-windows --example record_loop -- [times] [seconds] [--mic]
//! [--system]`. Each recording is thrown away.

#[cfg(windows)]
fn main() {
    use screenshark_capture_windows::{
        AudioSource, Recording, RecordingOptions, Target, displays, ensure_dpi_awareness,
    };

    ensure_dpi_awareness();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut numbers = args.iter().filter_map(|a| a.parse::<f64>().ok());
    let times = numbers.next().unwrap_or(10.0) as usize;
    let seconds = numbers.next().unwrap_or(2.0);
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let primary = displays().into_iter().next().expect("a display");
    let mut options = RecordingOptions::new(Target::Display(primary.id));
    if has("--mic") {
        options.microphone = Some(AudioSource::Microphone(None));
    }
    if has("--system") {
        options.system_audio = Some(AudioSource::System);
    }
    let folder = std::env::temp_dir().join(format!("osc-record-loop-{}", std::process::id()));
    for i in 1..=times {
        let mut recording = Recording::prepare(&folder, &options).expect("prepare");
        recording.start();
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
        recording.stop().expect("stop");
        let _ = std::fs::remove_dir_all(&folder);
        println!("recording {i} done");
        // A pause, so a sample from outside falls between recordings.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This example records on Windows.");
}
