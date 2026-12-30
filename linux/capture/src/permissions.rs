//! What recording needs from the system, checked the way the Mac app checks its privacy
//! permissions. On Linux most of it is open to the user's apps; what isn't is reading the
//! keyboard and mouse (the `input` group) and, on some systems, cameras (the `video` group).
//! Those are granted by an administrator, through the desktop's password prompt (polkit).

use std::process::Command;

use crate::CaptureError;

/// Whether something recording uses is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// The devices can be read now, but the user isn't in the group: what's allowed lasts
    /// until the computer restarts or the device is plugged in again.
    UntilRestart,
    /// The user was added to the group, but it applies from the next login (and access to
    /// the devices wasn't granted for this session).
    AfterLogin,
    Denied,
    /// There's nothing of the kind (no camera plugged in, say).
    NoDevice,
}

/// Everything recording needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// The desktop's screen-cast portal (it asks what to share when recording starts).
    pub screen: Access,
    /// Clicks and keys, for automatic zooms and keystrokes.
    pub input: Access,
    pub microphone: Access,
    pub camera: Access,
}

impl Status {
    /// What a recording needs to work well, as on the Mac: the screen and the input devices.
    pub fn has_essentials(&self) -> bool {
        self.screen == Access::Allowed && self.input == Access::Allowed
    }
}

/// Devices granted through a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceGroup {
    Input,
    Video,
}

impl DeviceGroup {
    fn name(self) -> &'static str {
        match self {
            DeviceGroup::Input => "input",
            DeviceGroup::Video => "video",
        }
    }

    fn devices(self) -> &'static str {
        match self {
            DeviceGroup::Input => "/dev/input/event*",
            DeviceGroup::Video => "/dev/video*",
        }
    }
}

/// Checks everything (a moment: it asks the portal and PipeWire).
pub fn check() -> Status {
    Status {
        screen: screen(),
        input: input(),
        microphone: if crate::microphones().is_empty() {
            Access::NoDevice
        } else {
            Access::Allowed
        },
        camera: camera(),
    }
}

fn screen() -> Access {
    // ashpd shares one D-Bus connection across the process, and zbus ties it to tokio if a tokio
    // runtime is current when it's made (as in the app's `spawn_blocking`). The recording thread
    // has none and would panic on it, so ask from a thread of our own.
    let available = std::thread::spawn(|| {
        pollster::block_on(async {
            let proxy = ashpd::desktop::screencast::Screencast::new().await?;
            proxy.available_source_types().await
        })
        .is_ok_and(|types| !types.is_empty())
    })
    .join()
    .unwrap_or(false);
    if available {
        Access::Allowed
    } else {
        Access::Denied
    }
}

fn input() -> Access {
    // Only devices the user may open are listed.
    let readable = evdev::enumerate().any(|(_, d)| {
        d.supported_keys().is_some_and(|k| {
            k.contains(evdev::KeyCode::KEY_A) || k.contains(evdev::KeyCode::BTN_LEFT)
        })
    });
    // Keyboards and mice are given to no one but the group: access without it was granted
    // for this session only (by Allow, while the group applies from the next login).
    match (readable, listed_in_group(DeviceGroup::Input)) {
        (true, true) => Access::Allowed,
        (true, false) => Access::UntilRestart,
        (false, true) => Access::AfterLogin,
        (false, false) => Access::Denied,
    }
}

fn camera() -> Access {
    let devices: Vec<_> = std::fs::read_dir("/dev")
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("video"))
                })
                .collect()
        })
        .unwrap_or_default();
    if devices.is_empty() {
        return Access::NoDevice;
    }
    let openable = devices
        .iter()
        .any(|p| std::fs::OpenOptions::new().read(true).write(true).open(p).is_ok());
    if openable {
        Access::Allowed
    } else if listed_in_group(DeviceGroup::Video) {
        Access::AfterLogin
    } else {
        Access::Denied
    }
}

fn user() -> Option<String> {
    let out = Command::new("id").arg("-un").output().ok()?;
    let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Whether the system lists the user in `group` (it may not apply to this login yet): as
/// the user database has it now (`id -nG <user>`, network accounts included), else as
/// `/etc/group` does.
fn listed_in_group(group: DeviceGroup) -> bool {
    let Some(user) = user() else {
        return false;
    };
    if let Some(names) = Command::new("id")
        .args(["-nG", &user])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
    {
        return names.split_whitespace().any(|n| n == group.name());
    }
    let Ok(groups) = std::fs::read_to_string("/etc/group") else {
        return false;
    };
    groups.lines().any(|line| {
        let mut fields = line.split(':');
        fields.next() == Some(group.name())
            && fields
                .nth(2)
                .is_some_and(|members| members.split(',').any(|m| m == user))
    })
}

/// Adds the user to `group` for good and gives them the group's devices right away (a group
/// only applies from the next login), after the desktop asks for an administrator's
/// password. [`CaptureError::Cancelled`] if that was dismissed.
pub fn grant(group: DeviceGroup) -> Result<(), CaptureError> {
    let user = user().ok_or_else(|| CaptureError::Io("couldn't tell who's logged in".into()))?;
    // The user name is passed as an argument, never spliced into the script.
    let script = format!(
        // Where the group is only in /usr/lib/group (Fedora's image-based editions), it's
        // copied to /etc/group first, which is what usermod edits. Failing to join the group
        // fails the grant: the devices alone would only last until a restart.
        r#"grep -q "^{group}:" /etc/group || grep "^{group}:" /usr/lib/group >> /etc/group; usermod -aG {group} "$1" || exit 1; for d in {devices}; do [ -e "$d" ] && setfacl -m "u:$1:rw" "$d"; done; exit 0"#,
        group = group.name(),
        devices = group.devices(),
    );
    let status = Command::new("pkexec")
        .args(["/bin/sh", "-c", &script, "sh", &user])
        .status()
        .map_err(|e| CaptureError::Io(format!("couldn't ask for the password: {e}")))?;
    match status.code() {
        Some(0) => Ok(()),
        // pkexec: the prompt was dismissed (126) or not allowed (127).
        Some(126 | 127) => Err(CaptureError::Cancelled),
        _ => Err(CaptureError::Io(format!(
            "adding you to the {} group failed",
            group.name()
        ))),
    }
}
