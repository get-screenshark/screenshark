//! What recording needs from macOS's privacy settings, checked and asked for as the Swift app
//! did: Screen Recording (required), Input Monitoring (clicks and keys, for automatic zooms),
//! Accessibility (the text caret), and the microphone and camera.

use block2::RcBlock;
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureDevice, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
use objc2_core_graphics::{
    CGPreflightListenEventAccess, CGPreflightScreenCaptureAccess, CGRequestListenEventAccess,
    CGRequestScreenCaptureAccess,
};

use crate::{cameras, microphones};

/// Whether something recording uses is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// Not asked yet: asking shows macOS's prompt.
    NotAsked,
    /// Turned off in System Settings.
    Denied,
    /// There's nothing of the kind (no camera connected, say).
    NoDevice,
}

/// A privacy setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privacy {
    ScreenRecording,
    InputMonitoring,
    Accessibility,
    Microphone,
    Camera,
}

impl Privacy {
    /// Its pane in System Settings.
    pub fn settings_url(self) -> &'static str {
        match self {
            Privacy::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            Privacy::InputMonitoring => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
            Privacy::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Privacy::Microphone => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            Privacy::Camera => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera"
            }
        }
    }
}

/// Everything recording needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub screen: Access,
    /// Clicks and keys (Input Monitoring).
    pub input: Access,
    /// The text caret (Accessibility).
    pub accessibility: Access,
    pub microphone: Access,
    pub camera: Access,
}

impl Status {
    /// Clicks and keys may be listened to.
    pub fn input_allowed(&self) -> bool {
        self.input == Access::Allowed
    }

    /// What a recording needs to work well, as the Swift app judged it: the screen and the
    /// input.
    pub fn has_essentials(&self) -> bool {
        self.screen == Access::Allowed && self.input == Access::Allowed
    }
}

fn allowed(yes: bool) -> Access {
    if yes { Access::Allowed } else { Access::Denied }
}

/// Screen Recording. The quick check can stay false until the app restarts after it's
/// allowed, so ScreenCaptureKit is asked too: it only lists displays when this build may
/// record them.
pub fn screen_recording() -> bool {
    CGPreflightScreenCaptureAccess() || crate::sources::displays().is_ok_and(|d| !d.is_empty())
}

fn device_access(media: Option<&'static AVMediaType>, connected: bool) -> Access {
    let Some(media) = media else {
        return Access::NoDevice;
    };
    // SAFETY: AVFoundation's documented query with its own constant.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
        AVAuthorizationStatus::Authorized if connected => Access::Allowed,
        _ if !connected => Access::NoDevice,
        AVAuthorizationStatus::NotDetermined => Access::NotAsked,
        _ => Access::Denied,
    }
}

/// Checks everything (lists devices and asks ScreenCaptureKit, so off the UI thread).
pub fn check() -> Status {
    Status {
        screen: allowed(screen_recording()),
        input: allowed(CGPreflightListenEventAccess()),
        accessibility: allowed(crate::focus::is_available()),
        // SAFETY: AVFoundation's constants.
        microphone: device_access(unsafe { AVMediaTypeAudio }, !microphones().is_empty()),
        camera: device_access(unsafe { AVMediaTypeVideo }, !cameras().is_empty()),
    }
}

/// Whether the microphone (or the camera) may be used, whatever is connected, as the Swift
/// app's permissions window judged it.
fn authorized(media: Option<&'static AVMediaType>) -> Access {
    let Some(media) = media else {
        return Access::NoDevice;
    };
    // SAFETY: AVFoundation's documented query with its own constant.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
        AVAuthorizationStatus::Authorized => Access::Allowed,
        AVAuthorizationStatus::NotDetermined => Access::NotAsked,
        _ => Access::Denied,
    }
}

/// A quick check (every second while the permissions window is open): no ScreenCaptureKit
/// query (the screen counts as allowed once `screen_known`) and no device lists; devices are
/// judged by their permission alone.
pub fn check_quick(screen_known: bool) -> Status {
    Status {
        screen: allowed(screen_known || CGPreflightScreenCaptureAccess()),
        input: allowed(CGPreflightListenEventAccess()),
        accessibility: allowed(crate::focus::is_available()),
        // SAFETY: AVFoundation's constants.
        microphone: authorized(unsafe { AVMediaTypeAudio }),
        camera: authorized(unsafe { AVMediaTypeVideo }),
    }
}

/// [`check`], with devices judged by their permission alone (as [`check_quick`]).
pub fn check_permissions_only() -> Status {
    Status {
        screen: allowed(screen_recording()),
        ..check_quick(false)
    }
}

/// Asks macOS for a permission (its own prompt, or System Settings for the ones it doesn't
/// prompt for again). Calls `done` with whether it's allowed, possibly on another thread; the
/// screen and input settings only take effect after the app restarts.
pub fn request(what: Privacy, done: impl Fn(bool) + Send + Sync + 'static) {
    match what {
        Privacy::ScreenRecording => done(CGRequestScreenCaptureAccess()),
        Privacy::InputMonitoring => done(CGRequestListenEventAccess()),
        Privacy::Accessibility => {
            let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
            let options = CFDictionary::from_slices(&[&*key], &[CFBoolean::new(true)]);
            // SAFETY: the documented option dictionary.
            done(unsafe {
                objc2_application_services::AXIsProcessTrustedWithOptions(Some(options.as_opaque()))
            })
        }
        Privacy::Microphone | Privacy::Camera => {
            // SAFETY: AVFoundation's constants.
            let media = unsafe {
                if what == Privacy::Microphone {
                    AVMediaTypeAudio
                } else {
                    AVMediaTypeVideo
                }
            };
            let Some(media) = media else {
                return done(false);
            };
            let handler =
                RcBlock::new(move |granted: objc2::runtime::Bool| done(granted.as_bool()));
            // SAFETY: AVFoundation keeps the block until it answers.
            unsafe {
                AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &handler)
            };
        }
    }
}

/// Opens a privacy setting's pane in System Settings.
pub fn open_settings(what: Privacy) {
    let _ = std::process::Command::new("open")
        .arg(what.settings_url())
        .status();
}
