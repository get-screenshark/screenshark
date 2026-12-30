//! Putting a file on the clipboard (as a file, for pasting into chats and documents): the
//! Finder's way on macOS, `wl-copy` or `xclip` on Linux, the shell's on Windows.

use std::path::Path;

#[cfg(windows)]
pub fn copy_file(path: &Path) -> Result<(), String> {
    screenshark_capture_windows::clipboard::copy_file(path)
}

#[cfg(target_os = "linux")]
pub fn copy_file(path: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let uri = format!("file://{}\n", path.display());
    let tools: [(&str, &[&str]); 2] = [
        ("wl-copy", &["--type", "text/uri-list"]),
        ("xclip", &["-selection", "clipboard", "-t", "text/uri-list"]),
    ];
    for (tool, args) in tools {
        if let Ok(mut child) = Command::new(tool).args(args).stdin(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(uri.as_bytes());
            }
            let _ = child.wait();
            return Ok(());
        }
    }
    Err("Copying files needs wl-copy (wl-clipboard) or xclip".into())
}

#[cfg(target_os = "macos")]
pub fn copy_file(path: &Path) -> Result<(), String> {
    let path = path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let ok = std::process::Command::new("osascript")
        .args([
            "-e",
            &format!("set the clipboard to (POSIX file \"{path}\")"),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err("Couldn't copy the file to the clipboard".into())
    }
}
