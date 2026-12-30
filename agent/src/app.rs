//! Recording: the requests go to whichever records. A recording the command line's own
//! recorder is making answers first; then the ScreenShark app, if it's running (its socket,
//! a named pipe on Windows); else the command line starts its own recorder
//! (`screenshark-cli recorder`, see `screenshark_recorder`), where the system has one, or
//! opens the app.

use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use screenshark_project::paths;
use serde_json::{Value, json};

/// Sends `method` with `params` to whichever records; its answer (`{"ok": …}`), or what went
/// wrong.
pub fn request(method: &str, params: Value) -> Result<Value, String> {
    let recorder = paths::recorder_address();
    let app = paths::agent_address();
    let answer =
        match send_to(&recorder, method, &params).or_else(|_| send_to(&app, method, &params)) {
            Ok(answer) => answer,
            // Nothing listening: the command line's own recorder, else the app, until it answers.
            Err(_) if screenshark_recorder::SUPPORTED => {
                start_recorder()?;
                wait_for(&recorder, method, &params, Duration::from_secs(10))
                    .ok_or("The recorder didn't start (see recorder.log in the logs folder)")?
            }
            Err(_) => {
                let _ = launch();
                wait_for(&app, method, &params, Duration::from_secs(20))
                    .ok_or("ScreenShark didn't open (open it, and try again)")?
            }
        };
    match answer.get("error").and_then(Value::as_str) {
        Some(e) => Err(e.to_string()),
        None => Ok(answer),
    }
}

/// Asks `address` until it answers, for `time` at most.
fn wait_for(address: &str, method: &str, params: &Value, time: Duration) -> Option<Value> {
    let until = Instant::now() + time;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(150));
        if let Ok(answer) = send_to(address, method, params) {
            return Some(answer);
        }
    }
    None
}

/// Starts `screenshark-cli recorder` in the background, in a process group of its own so it
/// outlives this command (and a Ctrl-C to it); its messages go to the logs folder.
fn start_recorder() -> Result<(), String> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let logs = paths::logs();
    let _ = std::fs::create_dir_all(&logs);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("recorder.log"))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut command = Command::new(exe);
    command
        .arg("recorder")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Its own process group, no console.
        command.creation_flags(0x0000_0200 | 0x0800_0000);
    }
    command
        .spawn()
        .map(drop)
        .map_err(|e| format!("Couldn't start the recorder: {e}"))
}

/// Sends one request to the socket (named pipe on Windows) at `address`.
fn send_to(address: &str, method: &str, params: &Value) -> Result<Value, String> {
    let request = format!("{}\n", json!({ "method": method, "params": params }));
    let mut line = String::new();
    #[cfg(unix)]
    {
        let mut stream = std::os::unix::net::UnixStream::connect(address)
            .map_err(|_| "ScreenShark isn't running".to_string())?;
        stream
            .write_all(request.as_bytes())
            .map_err(|e| e.to_string())?;
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        // A pipe opens like a file; busy (another agent's request in flight) for a moment.
        let until = Instant::now() + Duration::from_secs(5);
        let mut pipe = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(address)
            {
                Ok(p) => break p,
                // ERROR_PIPE_BUSY
                Err(e) if e.raw_os_error() == Some(231) && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return Err("ScreenShark isn't running".into()),
            }
        };
        pipe.write_all(request.as_bytes())
            .map_err(|e| e.to_string())?;
        BufReader::new(pipe)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
    }
    serde_json::from_str(&line).map_err(|_| "ScreenShark didn't answer".to_string())
}

/// Opens the app in the background; whether that could be asked.
fn launch() -> bool {
    use std::process::Command;
    let exe = std::env::current_exe().ok();
    #[cfg(target_os = "macos")]
    {
        // The app this tool came with, else the installed one.
        let bundled = exe.as_ref().and_then(|exe| {
            exe.ancestors()
                .find(|p| p.extension().is_some_and(|e| e == "app"))
                .map(std::path::Path::to_path_buf)
        });
        let mut open = Command::new("open");
        open.arg("-g");
        match bundled {
            Some(app) => open.arg(app),
            None => open.args(["-b", "com.getscreenshark"]),
        };
        return open.status().is_ok_and(|s| s.success());
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::process::Stdio;
        // The app beside this tool (Windows' install folder, the AppImage's insides), or the
        // AppImage itself.
        let name = if cfg!(windows) {
            "screenshark.exe"
        } else {
            "screenshark"
        };
        let app = std::env::var_os("APPIMAGE")
            .map(std::path::PathBuf::from)
            .or_else(|| exe.and_then(|e| e.parent().map(|d| d.join(name))))
            .filter(|p| p.is_file());
        let Some(app) = app else {
            return false;
        };
        let mut command = Command::new(app);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Its own process group, no console: it outlives this tool.
            command.creation_flags(0x0000_0200 | 0x0800_0000);
        }
        command.spawn().is_ok()
    }
}
