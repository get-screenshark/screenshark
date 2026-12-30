//! Records the screen into a new project.
//!
//! ```sh
//! cargo run --release -p screenshark-capture-linux --example record -- \
//!     <projects folder> [--seconds 8] [--token-file token.txt] [--camera ID] [--mic] [--system]
//!     [--area X,Y,W,H]
//! ```
//!
//! The desktop asks what to record (once, if a token file is given).

use std::path::PathBuf;
use std::time::Duration;

use screenshark_capture::create_project;
use screenshark_capture_linux::{Recording, RecordingOptions};
use screenshark_core::package::StyleConfig;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(projects) = args.next().map(PathBuf::from) else {
        eprintln!("usage: record <projects folder> [--seconds N] [--token-file PATH]");
        std::process::exit(2);
    };
    let mut seconds = 8.0;
    let mut token_file: Option<PathBuf> = None;
    let mut camera: Option<String> = None;
    let (mut mic, mut system) = (false, false);
    let mut area = None;
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--seconds" => seconds = value()?.parse()?,
            "--token-file" => token_file = Some(PathBuf::from(value()?)),
            "--camera" => camera = Some(value()?),
            "--mic" => mic = true,
            "--system" => system = true,
            "--area" => {
                let v: Vec<i32> = value()?
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                let [x, y, w, h] = v[..] else {
                    return Err("--area needs X,Y,W,H".into());
                };
                area = Some((x, y, w, h));
            }
            f => return Err(format!("unknown option {f}").into()),
        }
    }

    let options = RecordingOptions {
        restore_token: token_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
        camera,
        microphone: mic.then_some(screenshark_capture_linux::AudioSource::Microphone(
            None,
        )),
        system_audio: system.then_some(screenshark_capture_linux::AudioSource::System),
        area,
        ..RecordingOptions::default()
    };
    let folder = projects.join(format!(".recording-{}", std::process::id()));
    println!("Choose what to record in the desktop's dialog…");
    let mut recording = Recording::prepare(&folder, &options)?;
    if let (Some(path), Some(token)) = (&token_file, recording.restore_token()) {
        std::fs::write(path, token)?;
    }
    let meta = recording.current_metadata();
    println!(
        "Recording {} ({}×{} px, {:.2} px/pt) for {seconds} s, {}…",
        meta.source_name,
        meta.screen_size.w,
        meta.screen_size.h,
        meta.point_scale,
        if recording.records_input() {
            "with clicks and keys"
        } else {
            "without clicks and keys (no access to /dev/input)"
        }
    );
    recording.start();
    std::thread::sleep(Duration::from_secs_f64(seconds));
    let meta = recording.stop()?;
    println!("Recorded {:.2} s.", meta.duration);

    let package = create_project(&folder, &meta, &projects, StyleConfig::default(), None)?;
    println!("Project: {}", package.path.display());
    Ok(())
}
