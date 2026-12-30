//! Cameras through Media Foundation: listing them and streaming frames as BGRA, at the
//! largest size at or under a height limit that runs at 30 fps (as the Mac app picks its
//! format). Media Foundation decodes MJPEG and converts YUV to RGB itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use screenshark_capture::now;
use screenshark_raster::Image;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video, MFSTARTUP_FULL,
    MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows_core::{GUID, Interface, PWSTR};

use crate::CaptureError;

/// The frame rate cameras are recorded at.
pub const CAMERA_FPS: u32 = 30;

/// A camera that can be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    /// The device's symbolic link, which survives replugging.
    pub id: String,
    pub name: String,
}

fn startup() {
    crate::com_init();
    // SAFETY: no pointers; every call is matched by the process exiting (Media Foundation is
    // reference-counted and cheap to keep started).
    let _ = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) };
}

fn string(activate: &IMFActivate, key: &GUID) -> Option<String> {
    let mut value = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: the string is freed after copying.
    unsafe {
        activate
            .GetAllocatedString(key, &mut value, &mut len)
            .ok()?;
        let s = value.to_string().ok();
        CoTaskMemFree(Some(value.0 as *const _));
        s
    }
}

/// Every video capture device's activation object.
fn devices() -> Vec<IMFActivate> {
    startup();
    let mut list = Vec::new();
    // SAFETY: the array Media Foundation allocates is read, its items moved out, and freed.
    unsafe {
        let mut attributes: Option<IMFAttributes> = None;
        if MFCreateAttributes(&mut attributes, 1).is_err() {
            return list;
        }
        let Some(attributes) = attributes else {
            return list;
        };
        if attributes
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .is_err()
        {
            return list;
        }
        let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFEnumDeviceSources(&attributes, &mut array, &mut count).is_err() || array.is_null() {
            return list;
        }
        for i in 0..count as usize {
            if let Some(a) = std::ptr::read(array.add(i)) {
                list.push(a);
            }
        }
        CoTaskMemFree(Some(array as *const _));
    }
    list
}

/// The cameras connected now.
pub fn cameras() -> Vec<Camera> {
    crate::on_mta(|| {
        devices()
            .iter()
            .filter_map(|a| {
                Some(Camera {
                    id: string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?,
                    name: string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                        .unwrap_or_else(|| "Camera".into()),
                })
            })
            .collect()
    })
}

/// Two 32-bit values packed in a 64-bit attribute (sizes, frame rates).
fn pair(t: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    // SAFETY: a plain attribute read.
    let v = unsafe { t.GetUINT64(key) }.ok()?;
    Some(((v >> 32) as u32, v as u32))
}

/// The largest native mode at or under `max_height` that runs at 30 fps (or, failing that,
/// the smallest one).
fn pick_mode(reader: &IMFSourceReader, max_height: u32) -> Option<IMFMediaType> {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let mut best: Option<(u64, IMFMediaType)> = None;
    let mut smallest: Option<(u64, IMFMediaType)> = None;
    for i in 0.. {
        // SAFETY: indexes until the reader says there are no more.
        let Ok(t) = (unsafe { reader.GetNativeMediaType(stream, i) }) else {
            break;
        };
        let Some((w, h)) = pair(&t, &MF_MT_FRAME_SIZE) else {
            continue;
        };
        let fps =
            pair(&t, &MF_MT_FRAME_RATE).map_or(0.0, |(n, d)| f64::from(n) / f64::from(d.max(1)));
        let area = u64::from(w) * u64::from(h);
        if smallest.as_ref().is_none_or(|(a, _)| area < *a) {
            smallest = Some((area, t.clone()));
        }
        if h <= max_height && fps >= 29.0 && best.as_ref().is_none_or(|(a, _)| area > *a) {
            best = Some((area, t));
        }
    }
    best.or(smallest).map(|(_, t)| t)
}

/// A running camera; stops when dropped.
pub struct CameraStream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The frame size.
    pub size: (u32, u32),
}

impl CameraStream {
    /// Opens camera `id` at the largest 30 fps mode at or under `max_height` and calls
    /// `on_frame` with each frame (opaque BGRA) and its host time.
    pub fn start(
        id: &str,
        max_height: u32,
        mut on_frame: impl FnMut(f64, Image) + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let id = id.to_string();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(u32, u32), String>>();
        let thread = std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                let reader = match open(&id, max_height) {
                    Ok((reader, size, stride)) => {
                        let _ = ready_tx.send(Ok(size));
                        (reader, size, stride)
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.message()));
                        return;
                    }
                };
                read(reader, &flag, &mut on_frame);
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(size)) => Ok(Self {
                stop,
                thread: Some(thread),
                size,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(CaptureError::Stream(format!("camera: {e}")))
            }
            Err(_) => Err(CaptureError::Stream("the camera thread ended".into())),
        }
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CameraStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A reader delivering RGB32 frames, their size and row stride.
fn open(id: &str, max_height: u32) -> windows_core::Result<(IMFSourceReader, (u32, u32), i32)> {
    let activate = devices()
        .into_iter()
        .find(|a| {
            string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK).as_deref()
                == Some(id)
        })
        .ok_or_else(|| {
            windows_core::Error::new(
                windows_core::HRESULT(0x8007_0490u32 as i32),
                "the camera isn't connected",
            )
        })?;
    // SAFETY: COM calls on live objects.
    unsafe {
        let source: IMFMediaSource = activate.ActivateObject()?;
        let mut attributes: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or_else(windows_core::Error::empty)?;
        // Lets the reader convert (and decode MJPEG) to RGB32.
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        if let Some(mode) = pick_mode(&reader, max_height) {
            let _ = reader.SetCurrentMediaType(stream, None, &mode);
        }
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(stream, None, &output)?;
        let current = reader.GetCurrentMediaType(stream)?;
        let (w, h) = pair(&current, &MF_MT_FRAME_SIZE).unwrap_or((640, 480));
        let stride = current
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| s as i32)
            .unwrap_or((w * 4) as i32);
        Ok((reader, (w, h), stride))
    }
}

fn read(
    (reader, (w, h), default_stride): (IMFSourceReader, (u32, u32), i32),
    stop: &AtomicBool,
    on_frame: &mut impl FnMut(f64, Image),
) {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let row = w as usize * 4;
    while !stop.load(Ordering::Relaxed) {
        let mut flags = 0u32;
        let mut sample = None;
        // SAFETY: out-pointers to locals; blocks until a frame (cameras run at 30 fps).
        if unsafe { reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)) }
            .is_err()
        {
            return;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return;
        }
        let Some(sample) = sample else { continue };
        let host = now();
        // SAFETY: the buffer is locked while its rows are copied.
        let image = unsafe {
            let Ok(buffer) = sample.ConvertToContiguousBuffer() else {
                continue;
            };
            let mut bytes = Vec::with_capacity(row * h as usize);
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b2.Lock2D(&mut scan0, &mut pitch).is_err() {
                    continue;
                }
                for y in 0..h as isize {
                    let p = scan0.offset(y * pitch as isize);
                    bytes.extend_from_slice(std::slice::from_raw_parts(p, row));
                }
                let _ = b2.Unlock2D();
            } else {
                let mut data = std::ptr::null_mut();
                let mut len = 0u32;
                if buffer.Lock(&mut data, None, Some(&mut len)).is_err() {
                    continue;
                }
                let stride = default_stride.unsigned_abs() as usize;
                if len as usize >= stride * h as usize {
                    for y in 0..h as usize {
                        // A negative stride means bottom-up rows.
                        let src = if default_stride < 0 {
                            h as usize - 1 - y
                        } else {
                            y
                        };
                        bytes.extend_from_slice(std::slice::from_raw_parts(
                            data.add(src * stride),
                            row,
                        ));
                    }
                }
                let _ = buffer.Unlock();
            }
            if bytes.len() != row * h as usize {
                continue;
            }
            for px in bytes.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            Image {
                width: w,
                height: h,
                bytes,
            }
        };
        on_frame(host, image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_without_failing() {
        let _ = cameras();
    }
}
