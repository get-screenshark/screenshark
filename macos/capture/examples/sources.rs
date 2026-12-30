//! Lists what can be recorded: `cargo run -p screenshark-capture-macos --example sources`.

fn main() {
    println!(
        "{:?}",
        screenshark_capture_macos::permissions::check()
    );
    match screenshark_capture_macos::sources::displays() {
        Ok(displays) => {
            for d in displays {
                println!("display {} “{}” {:?} @{}x", d.id, d.name, d.frame, d.scale);
            }
        }
        Err(e) => eprintln!("displays: {e}"),
    }
    for m in screenshark_capture_macos::microphones() {
        println!("microphone {} “{}”", m.id, m.name);
    }
    println!(
        "default microphone {:?}",
        screenshark_capture_macos::default_microphone()
    );
    for c in screenshark_capture_macos::cameras() {
        println!("camera {} “{}”", c.id, c.name);
    }
    match screenshark_capture_macos::sources::windows() {
        Ok(windows) => {
            for w in windows.iter().take(8) {
                println!("window {} {} {:?}", w.id, w.label(), w.frame);
            }
        }
        Err(e) => eprintln!("windows: {e}"),
    }
    match screenshark_capture_macos::sources::audio_apps() {
        Ok(apps) => {
            for (id, name) in apps {
                println!("app {id} “{name}”");
            }
        }
        Err(e) => eprintln!("apps: {e}"),
    }
}
