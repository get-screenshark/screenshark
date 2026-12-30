//! Records the main display for a few seconds and makes a project of it:
//! `cargo run -p screenshark-capture-macos --example record -- <projects folder> [seconds] [--mic <device id>] [--system] [--apps <bundle id>,…] [--camera <device id>] [--window <id>] [--area x,y,w,h]`.

use std::path::PathBuf;
use std::time::Duration;

use screenshark_capture_macos::{Recording, RecordingOptions, Target, displays};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let projects = PathBuf::from(
        args.next()
            .ok_or("usage: record <projects folder> [seconds]")?,
    );
    let mut seconds = 3.0;
    let mut microphone = None;
    let mut system_audio = false;
    let mut apps = None;
    let mut camera = None;
    let mut window = None;
    let mut area = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mic" => microphone = args.next(),
            "--system" => system_audio = true,
            "--apps" => {
                system_audio = true;
                apps = args
                    .next()
                    .map(|a| a.split(',').map(String::from).collect::<Vec<_>>());
            }
            "--camera" => camera = args.next(),
            "--window" => window = args.next().map(|w| w.parse::<u32>()).transpose()?,
            "--area" => {
                let v: Vec<f64> = args
                    .next()
                    .ok_or("--area x,y,w,h")?
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                area = Some(screenshark_core::Rect::new(v[0], v[1], v[2], v[3]));
            }
            s => seconds = s.parse()?,
        }
    }
    let display = displays()?.into_iter().next().ok_or("no display")?;
    let target = match (window, area) {
        (Some(id), _) => Target::Window(id),
        (_, Some(rect)) => Target::Area {
            display: display.id,
            rect,
        },
        _ => Target::Display(display.id),
    };
    let mut options = RecordingOptions::new(target);
    options.microphone = microphone;
    options.system_audio = system_audio;
    options.system_audio_apps = apps;
    options.camera = camera;
    let folder = projects.join(format!(".recording-{}", std::process::id()));
    let t = std::time::Instant::now();
    let mut recording = Recording::prepare(&folder, &options)?;
    eprintln!("prepared in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    recording.start();
    std::thread::sleep(Duration::from_secs_f64(seconds / 2.0));
    recording.pause();
    std::thread::sleep(Duration::from_secs(1));
    recording.resume();
    std::thread::sleep(Duration::from_secs_f64(seconds / 2.0));
    let level = recording.microphone_level();
    eprintln!("records input: {}", recording.records_input());
    let meta = recording.stop()?;
    eprintln!(
        "recorded {:.2}s at {:?}, mic level {level:?}",
        meta.duration, meta.screen_size
    );
    let package = screenshark_capture::create_project(
        &folder,
        &meta,
        &projects,
        Default::default(),
        None,
    )?;
    println!("{}", package.path.display());
    Ok(())
}
