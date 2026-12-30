//! Where the app keeps things: the XDG folders on Linux; on macOS, the Mac app's own
//! (`~/Movies/Studio Recorder`, `~/Library/Application Support/Studio Recorder`), so both
//! editors see the same projects, presets and music; on Windows, the Videos folder and
//! `%APPDATA%\ScreenShark`.

use std::path::PathBuf;

#[cfg(not(windows))]
fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

#[cfg(windows)]
fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// The app's folder in `parent`: "Screen Shark", as it was first named, where there is one.
#[cfg(any(windows, target_os = "linux", test))]
fn named(parent: PathBuf) -> PathBuf {
    let (now, before) = (parent.join("ScreenShark"), parent.join("Screen Shark"));
    if !now.exists() && before.is_dir() {
        before
    } else {
        now
    }
}

/// `%APPDATA%\ScreenShark` (roaming, as settings are).
#[cfg(windows)]
fn app_data() -> PathBuf {
    named(
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home().join("AppData").join("Roaming")),
    )
}

#[cfg(target_os = "linux")]
fn xdg(var: &str, fallback: &[&str]) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fallback.iter().fold(home(), |p, s| p.join(s)))
        .join("screenshark")
}

/// The projects folder: `$OSC_PROJECTS`, else the one chosen in Settings, else
/// `~/Videos/ScreenShark` (`~/Movies/Studio Recorder` on macOS).
pub fn projects() -> PathBuf {
    if let Some(dir) = std::env::var_os("OSC_PROJECTS") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = crate::prefs::get().projects_folder {
        return dir;
    }
    default_projects()
}

#[cfg(target_os = "linux")]
pub fn default_projects() -> PathBuf {
    named(home().join("Videos"))
}

#[cfg(target_os = "macos")]
pub fn default_projects() -> PathBuf {
    home().join("Movies").join("Studio Recorder")
}

#[cfg(windows)]
pub fn default_projects() -> PathBuf {
    named(home().join("Videos"))
}

#[cfg(target_os = "macos")]
fn app_support() -> PathBuf {
    home()
        .join("Library")
        .join("Application Support")
        .join("Studio Recorder")
}

/// Where the running app listens for agents (`screenshark-cli`'s recording tools): a socket
/// in the config folder, a named pipe on Windows. One JSON request per connection, one JSON
/// line back.
#[cfg(unix)]
pub fn agent_address() -> String {
    config_dir()
        .join("agent.sock")
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
pub fn agent_address() -> String {
    format!(
        r"\\.\pipe\ScreenShark-agent-{}",
        std::env::var("USERNAME").unwrap_or_default()
    )
}

/// Where the command line's own recorder (`screenshark-cli recorder`, for recording without
/// the app) listens: the same requests as [`agent_address`], beside it.
#[cfg(unix)]
pub fn recorder_address() -> String {
    config_dir()
        .join("recorder.sock")
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
pub fn recorder_address() -> String {
    format!(
        r"\\.\pipe\ScreenShark-recorder-{}",
        std::env::var("USERNAME").unwrap_or_default()
    )
}

/// Where exported videos go.
pub fn exports() -> PathBuf {
    projects().join("Exports")
}

#[cfg(target_os = "linux")]
pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", &[".config"])
}

#[cfg(target_os = "macos")]
pub fn config_dir() -> PathBuf {
    app_support()
}

#[cfg(windows)]
pub fn config_dir() -> PathBuf {
    app_data()
}

#[cfg(target_os = "linux")]
fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", &[".local", "share"])
}

#[cfg(target_os = "macos")]
fn data_dir() -> PathBuf {
    app_support()
}

#[cfg(windows)]
fn data_dir() -> PathBuf {
    app_data()
}

/// Where the apps write their logs (`crash.log`): `~/Library/Logs/ScreenShark` on
/// macOS, as Console shows it; the state folder on Linux; `Logs` beside the settings on Windows.
#[cfg(target_os = "macos")]
pub fn logs() -> PathBuf {
    home().join("Library").join("Logs").join("ScreenShark")
}

#[cfg(target_os = "linux")]
pub fn logs() -> PathBuf {
    xdg("XDG_STATE_HOME", &[".local", "state"])
}

#[cfg(windows)]
pub fn logs() -> PathBuf {
    app_data().join("Logs")
}

/// The Projects window's Trash: projects deleted there wait in it until deleted for good.
pub fn trash() -> PathBuf {
    data_dir().join("Trash")
}

/// Speech recognition models, downloaded when captions are first generated.
pub fn models() -> PathBuf {
    data_dir().join("Models")
}

pub fn presets() -> PathBuf {
    data_dir().join("Presets")
}

/// The user's music: each subfolder is a category.
pub fn music() -> PathBuf {
    data_dir().join("Music")
}

/// The screen-cast restore token for a kind of source, so the desktop's picker isn't shown
/// every time.
#[cfg(target_os = "linux")]
pub fn restore_token(window: bool) -> PathBuf {
    xdg("XDG_STATE_HOME", &[".local", "state"]).join(if window {
        "screencast-token-window"
    } else {
        "screencast-token"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_folder_of_the_first_name() {
        let parent = std::env::temp_dir().join(format!("osc-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&parent);
        assert_eq!(named(parent.clone()), parent.join("ScreenShark"));
        std::fs::create_dir_all(parent.join("Screen Shark")).unwrap();
        assert_eq!(named(parent.clone()), parent.join("Screen Shark"));
        std::fs::create_dir_all(parent.join("ScreenShark")).unwrap();
        assert_eq!(named(parent.clone()), parent.join("ScreenShark"));
        std::fs::remove_dir_all(&parent).unwrap();
    }
}
