//! Microphones and cameras (AVFoundation's, as the Swift app listed them).

use objc2::rc::Retained;
use objc2_av_foundation::{
    AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDevicePosition, AVCaptureDeviceType,
    AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera,
    AVCaptureDeviceTypeDeskViewCamera, AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeMicrophone,
    AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_foundation::NSArray;

/// A microphone or camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// AVFoundation's unique ID.
    pub id: String,
    pub name: String,
}

fn discover(
    types: &[&'static AVCaptureDeviceType],
    media: Option<&'static AVMediaType>,
) -> Vec<Device> {
    let Some(media) = media else {
        return Vec::new();
    };
    // SAFETY: AVFoundation's documented discovery call with its own constants.
    unsafe {
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &NSArray::from_slice(types),
            Some(media),
            AVCaptureDevicePosition::Unspecified,
        )
        .devices()
        .iter()
        .map(|d| device(&d))
        .collect()
    }
}

fn device(d: &AVCaptureDevice) -> Device {
    // SAFETY: plain property reads.
    unsafe {
        Device {
            id: d.uniqueID().to_string(),
            name: d.localizedName().to_string(),
        }
    }
}

/// The connected microphones.
pub fn microphones() -> Vec<Device> {
    // SAFETY: AVFoundation's constants.
    let types = unsafe { [AVCaptureDeviceTypeMicrophone, AVCaptureDeviceTypeExternal] };
    discover(&types, unsafe { AVMediaTypeAudio })
}

/// The microphone macOS uses by default.
pub fn default_microphone() -> Option<Device> {
    // SAFETY: AVFoundation's documented call with its own constant.
    unsafe {
        let media = AVMediaTypeAudio?;
        let d: Retained<AVCaptureDevice> = AVCaptureDevice::defaultDeviceWithMediaType(media)?;
        Some(device(&d))
    }
}

/// The connected cameras, including Continuity and Desk View cameras.
pub fn cameras() -> Vec<Device> {
    // SAFETY: AVFoundation's constants.
    let types = unsafe {
        [
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            AVCaptureDeviceTypeExternal,
            AVCaptureDeviceTypeContinuityCamera,
            AVCaptureDeviceTypeDeskViewCamera,
        ]
    };
    discover(&types, unsafe { AVMediaTypeVideo })
}
