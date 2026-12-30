//! Records without the app: `cargo run -p screenshark-capture-windows --example record
//! -- [seconds] [display|window|area] [--mic] [--system] [--camera] [out-folder]`. Records the
//! primary display (or the frontmost window, or the middle of the primary display) and turns
//! it into a project in the out folder (default: the temp folder).

#[cfg(windows)]
fn main() {
    use screenshark_capture::create_project;
    use screenshark_capture_windows::sources::PixelRect;
    use screenshark_capture_windows::{
        AudioSource, Recording, RecordingOptions, Target, cameras, displays, ensure_dpi_awareness,
        windows,
    };
    use screenshark_core::package::StyleConfig;

    ensure_dpi_awareness();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: f64 = args.iter().find_map(|a| a.parse().ok()).unwrap_or(3.0);
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let out = args
        .iter()
        .filter(|a| !a.starts_with("--") && a.parse::<f64>().is_err())
        .find(|a| !matches!(a.as_str(), "display" | "window" | "area"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("osc-record"));

    let primary = displays().into_iter().next().expect("a display");
    let target = if has("window") {
        let w = windows().into_iter().next().expect("a window on screen");
        println!("window: {} — {} {:?}", w.app, w.title, w.frame);
        Target::Window(w.id)
    } else if has("area") {
        let b = primary.bounds;
        Target::Area {
            display: primary.id,
            rect: PixelRect {
                x: b.x + b.width / 4,
                y: b.y + b.height / 4,
                width: b.width / 2,
                height: b.height / 2,
            },
        }
    } else {
        println!(
            "display: {} {:?} @{}x {} Hz",
            primary.name, primary.bounds, primary.scale, primary.refresh_rate
        );
        Target::Display(primary.id)
    };
    let mut options = RecordingOptions::new(target);
    if has("--mic") {
        options.microphone = Some(AudioSource::Microphone(None));
    }
    if has("--system") {
        options.system_audio = Some(AudioSource::System);
    }
    if has("--camera") {
        options.camera = cameras().into_iter().next().map(|c| c.id);
    }
    let folder = out.join(format!(".recording-{}", std::process::id()));
    let mut recording = Recording::prepare(&folder, &options).expect("prepare");
    println!(
        "recording {seconds} s (input: {})…",
        recording.records_input()
    );
    recording.start();
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    let meta = recording.stop().expect("stop");
    println!(
        "{} × {} px, {:.2} s, scale {}",
        meta.screen_size.w, meta.screen_size.h, meta.duration, meta.point_scale
    );
    let package =
        create_project(&folder, &meta, &out, StyleConfig::default(), None).expect("project");
    println!("{}", package.path.display());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This example records on Windows.");
}
