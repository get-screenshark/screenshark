//! What recording needs from the system, checked the way the Mac app checks its privacy
//! permissions. On Windows, screen capture and input need nothing; the microphone and the
//! camera can be turned off for desktop apps in Settings › Privacy & security, which is
//! where [`open_settings`] goes.

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_core::PCWSTR;

use crate::wide;

/// Whether something recording uses is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    Denied,
    /// There's nothing of the kind (no camera plugged in, say).
    NoDevice,
}

/// Everything recording needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// Windows.Graphics.Capture (Windows 10 1803 and later).
    pub screen: Access,
    /// Clicks and keys, for automatic zooms and keystrokes (always available).
    pub input: Access,
    pub microphone: Access,
    pub camera: Access,
}

impl Status {
    /// What a recording needs to work well, as on the Mac: the screen and the input.
    pub fn has_essentials(&self) -> bool {
        self.screen == Access::Allowed && self.input == Access::Allowed
    }
}

/// A privacy setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privacy {
    Microphone,
    Camera,
}

impl Privacy {
    /// The capability's name in the consent store.
    fn store(self) -> &'static str {
        match self {
            Privacy::Microphone => "microphone",
            Privacy::Camera => "webcam",
        }
    }

    fn settings_uri(self) -> &'static str {
        match self {
            Privacy::Microphone => "ms-settings:privacy-microphone",
            Privacy::Camera => "ms-settings:privacy-webcam",
        }
    }
}

/// A consent store value ("Allow" or "Deny").
fn consent(root: HKEY, key: &str) -> Option<String> {
    let key = wide(key);
    let value = wide("Value");
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its size in bytes.
    let ok = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    ok.is_ok().then(|| crate::from_wide(&buf))
}

/// Whether desktop apps may use `privacy`: denied if it's off for the device, for the user,
/// or for desktop apps. Quick (it reads the registry), unlike [`check`].
pub fn allowed(privacy: Privacy) -> bool {
    let base = format!(
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{}",
        privacy.store()
    );
    let denied = |v: Option<String>| v.is_some_and(|v| v.eq_ignore_ascii_case("Deny"));
    !(denied(consent(HKEY_LOCAL_MACHINE, &base))
        || denied(consent(HKEY_CURRENT_USER, &base))
        || denied(consent(HKEY_CURRENT_USER, &format!(r"{base}\NonPackaged"))))
}

/// Checks everything (a moment: it lists the devices).
pub fn check() -> Status {
    let device = |present: bool, privacy: Privacy| {
        if !present {
            Access::NoDevice
        } else if allowed(privacy) {
            Access::Allowed
        } else {
            Access::Denied
        }
    };
    Status {
        screen: if crate::screen::supported() {
            Access::Allowed
        } else {
            Access::Denied
        },
        input: Access::Allowed,
        microphone: device(!crate::microphones().is_empty(), Privacy::Microphone),
        camera: device(!crate::cameras().is_empty(), Privacy::Camera),
    }
}

/// Opens the privacy page where `privacy` is turned on.
pub fn open_settings(privacy: Privacy) {
    let _ = std::process::Command::new("explorer.exe")
        .arg(privacy.settings_uri())
        .spawn();
}
