//! Cameras through Video4Linux: listing them and streaming frames as BGRA, at the largest
//! size at or under a height limit that runs at 30 fps (as the Mac app picks its format).
//! Cameras V4L2 can't stream (libcamera-only ones, or any in a sandbox) come through
//! PipeWire instead ([`crate::pw_camera`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use screenshark_capture::now;
use screenshark_raster::Image;
use v4l::buffer::Type;
use v4l::io::mmap::Stream;
use v4l::io::traits::CaptureStream;
use v4l::video::Capture;
use v4l::video::capture::Parameters;
use v4l::{Device, FourCC, Fraction};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::CaptureError;

/// `poll` event: data to read.
const POLLIN: i16 = 0x001;

/// The frame rate cameras are recorded at.
pub const CAMERA_FPS: u32 = 30;

const MJPG: FourCC = FourCC { repr: *b"MJPG" };
const YUYV: FourCC = FourCC { repr: *b"YUYV" };
const NV12: FourCC = FourCC { repr: *b"NV12" };

/// A camera that can be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    /// A stable path for the device (`/dev/v4l/by-id/…` when there is one), or `pipewire:`
    /// and a PipeWire node's name.
    pub id: String,
    pub name: String,
}

/// The cameras connected now: V4L2 devices, then the ones only PipeWire offers.
pub fn cameras() -> Vec<Camera> {
    let mut list = v4l2_cameras();
    list.extend(crate::pw_camera::cameras(&list));
    list
}

fn v4l2_cameras() -> Vec<Camera> {
    let mut list = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else {
        return list;
    };
    let mut nodes: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    nodes.sort();
    for node in nodes {
        // Each camera also has metadata nodes; the capture one is index 0.
        let index = std::fs::read_to_string(node.join("index")).unwrap_or_default();
        if index.trim() != "0" {
            continue;
        }
        let Some(file) = node.file_name() else {
            continue;
        };
        let dev = Path::new("/dev").join(file);
        let Ok(device) = Device::with_path(&dev) else {
            continue;
        };
        let capture = device.query_caps().is_ok_and(|c| {
            c.capabilities
                .contains(v4l::capability::Flags::VIDEO_CAPTURE)
        });
        if !capture || best_mode(&device, 720).is_none() {
            continue;
        }
        let name = std::fs::read_to_string(node.join("name"))
            .unwrap_or_default()
            .trim()
            // Some drivers append ": <card>" to the name.
            .split(": ")
            .next()
            .unwrap_or_default()
            .trim_end_matches(':')
            .trim()
            .to_string();
        list.push(Camera {
            id: stable_path(&dev).to_string_lossy().into_owned(),
            name: if name.is_empty() {
                "Camera".into()
            } else {
                name
            },
        });
    }
    list
}

/// The `/dev/v4l/by-id` link to a device, which survives renumbering.
fn stable_path(dev: &Path) -> PathBuf {
    let Ok(links) = std::fs::read_dir("/dev/v4l/by-id") else {
        return dev.to_path_buf();
    };
    for link in links.flatten() {
        let path = link.path();
        let is_capture = path.to_string_lossy().ends_with("-index0");
        if is_capture && std::fs::canonicalize(&path).ok().as_deref() == Some(dev) {
            return path;
        }
    }
    dev.to_path_buf()
}

/// Whether a mode can run at 30 fps.
fn runs_at_30(device: &Device, fourcc: FourCC, w: u32, h: u32) -> bool {
    let Ok(intervals) = device.enum_frameintervals(fourcc, w, h) else {
        return false;
    };
    intervals.iter().any(|i| match &i.interval {
        v4l::frameinterval::FrameIntervalEnum::Discrete(f) => {
            f64::from(f.numerator) / f64::from(f.denominator.max(1)) <= 1.0 / 29.9
        }
        v4l::frameinterval::FrameIntervalEnum::Stepwise(s) => {
            f64::from(s.min.numerator) / f64::from(s.min.denominator.max(1)) <= 1.0 / 29.9
        }
    })
}

/// The largest mode at or under `max_height` that runs at 30 fps; uncompressed wins ties.
fn best_mode(device: &Device, max_height: u32) -> Option<(FourCC, u32, u32)> {
    let formats = device.enum_formats().ok()?;
    let mut best: Option<(u64, bool, FourCC, u32, u32)> = None;
    for f in formats
        .iter()
        .filter(|f| [MJPG, YUYV, NV12].contains(&f.fourcc))
    {
        let Ok(sizes) = device.enum_framesizes(f.fourcc) else {
            continue;
        };
        for size in sizes.into_iter().flat_map(|s| s.size.to_discrete()) {
            let (w, h) = (size.width, size.height);
            if h > max_height || !runs_at_30(device, f.fourcc, w, h) {
                continue;
            }
            let key = (u64::from(w) * u64::from(h), f.fourcc != MJPG);
            if best.is_none_or(|b| key > (b.0, b.1)) {
                best = Some((key.0, key.1, f.fourcc, w, h));
            }
        }
    }
    best.map(|b| (b.2, b.3, b.4))
}

/// A running camera; stops when dropped.
pub struct CameraStream {
    stop: Arc<AtomicBool>,
    /// Quits the PipeWire loop of a PipeWire camera.
    quit: Option<pipewire::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// Frame size in pixels.
    pub size: (u32, u32),
}

impl CameraStream {
    /// Opens camera `id` at the best mode under `max_height` and calls `on_frame` with each
    /// frame and its capture time.
    pub fn start(
        id: &str,
        max_height: u32,
        mut on_frame: impl FnMut(f64, Image) + Send + 'static,
    ) -> Result<Self, CaptureError> {
        if let Some(node) = id.strip_prefix(crate::pw_camera::PREFIX) {
            let (quit, thread, size) = crate::pw_camera::start(node, max_height, on_frame)?;
            return Ok(Self {
                stop: Arc::default(),
                quit: Some(quit),
                thread: Some(thread),
                size,
            });
        }
        let err = |e: std::io::Error| CaptureError::Stream(format!("camera: {e}"));
        let device = Device::with_path(id).map_err(err)?;
        let (fourcc, w, h) = best_mode(&device, max_height)
            .ok_or_else(|| CaptureError::Stream("the camera has no mode at 30 fps".into()))?;
        let mut format = device.format().map_err(err)?;
        (format.width, format.height, format.fourcc) = (w, h, fourcc);
        let format = device.set_format(&format).map_err(err)?;
        let _ = device.set_params(&Parameters::new(Fraction::new(1, CAMERA_FPS)));
        let (w, h, fourcc, stride) = (format.width, format.height, format.fourcc, format.stride);

        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                let mut stream = match Stream::with_buffers(&device, Type::VideoCapture, 4) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                // Reads must never time out: a failed read leaves the stream's buffer
                // bookkeeping wrong. Wait for each frame with poll instead, which also lets
                // `stop` be noticed while the camera is slow (it stalls when the machine is busy).
                stream.clear_timeout();
                let handle = device.handle();
                let _ = ready_tx.send(Ok(()));
                let mut started = false;
                while !flag.load(Ordering::Relaxed) {
                    if started {
                        match handle.poll(POLLIN, 200) {
                            Ok(0) => continue,
                            Ok(_) => {}
                            Err(_) => return,
                        }
                    }
                    // The first read queues the buffers and starts streaming.
                    started = true;
                    let image = {
                        let (buf, meta) = match stream.next() {
                            Ok(x) => x,
                            Err(_) => return,
                        };
                        // The driver says the frame is damaged (a USB transfer went wrong).
                        if meta.flags.contains(v4l::buffer::Flags::ERROR) {
                            continue;
                        }
                        let used = (meta.bytesused as usize).min(buf.len());
                        if fourcc == MJPG {
                            decode_mjpeg(&buf[..used])
                        } else if fourcc == NV12 {
                            nv12_to_bgra(&buf[..used], w, h, stride)
                        } else {
                            Some(yuyv_to_bgra(&buf[..used], w, h, stride))
                        }
                    };
                    let host = now();
                    if let Some(image) = image.filter(|i| i.width == w && i.height == h) {
                        on_frame(host, image);
                    }
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                quit: None,
                thread: Some(thread),
                size: (w, h),
            }),
            Ok(Err(e)) => Err(CaptureError::Stream(format!("camera: {e}"))),
            Err(_) => Err(CaptureError::Stream("the camera thread ended".into())),
        }
    }

    /// Stops the camera and waits for its thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(quit) = &self.quit {
            let _ = quit.send(());
        }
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

pub(crate) fn decode_mjpeg(data: &[u8]) -> Option<Image> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(std::io::Cursor::new(data), options);
    let bytes = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    (bytes.len() == width as usize * height as usize * 4).then_some(Image {
        width,
        height,
        bytes,
    })
}

/// BT.601 limited-range YUV to B, G, R.
pub(crate) fn yuv(y: i32, u: i32, v: i32, o: &mut [u8]) {
    let c = (y - 16) * 298;
    let (d, e) = (u - 128, v - 128);
    o[0] = ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
    o[1] = ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
    o[2] = ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
}

/// Planar 4:2:0 NV12 (a Y plane, then interleaved U/V at half resolution) to opaque BGRA.
fn nv12_to_bgra(data: &[u8], w: u32, h: u32, stride: u32) -> Option<Image> {
    let (w, h) = (w as usize, h as usize);
    let stride = (stride as usize).max(w);
    let uv_start = stride * h;
    if data.len() < uv_start + stride * h.div_ceil(2) - (stride - w) {
        return None;
    }
    let mut out = vec![255u8; w * h * 4];
    for row in 0..h {
        let uv_row = uv_start + (row / 2) * stride;
        for col in 0..w {
            let y = i32::from(data[row * stride + col]);
            let k = uv_row + (col & !1);
            let (u, v) = (i32::from(data[k]), i32::from(data[k + 1]));
            let o = (row * w + col) * 4;
            yuv(y, u, v, &mut out[o..o + 4]);
        }
    }
    Some(Image {
        width: w as u32,
        height: h as u32,
        bytes: out,
    })
}

/// Packed 4:2:2 YUYV (BT.601, limited range) to opaque BGRA.
pub(crate) fn yuyv_to_bgra(data: &[u8], w: u32, h: u32, stride: u32) -> Image {
    let (w, h) = (w as usize, h as usize);
    let stride = (stride as usize).max(w * 2);
    let mut out = vec![255u8; w * h * 4];
    let px = yuv;
    for row in 0..h {
        let Some(line) = data.get(row * stride..row * stride + w * 2) else {
            break;
        };
        for (pair, quad) in line.as_chunks::<4>().0.iter().enumerate() {
            let (y0, u, y1, v) = (
                i32::from(quad[0]),
                i32::from(quad[1]),
                i32::from(quad[2]),
                i32::from(quad[3]),
            );
            let o = (row * w + pair * 2) * 4;
            px(y0, u, v, &mut out[o..o + 4]);
            px(y1, u, v, &mut out[o + 4..o + 8]);
        }
    }
    Image {
        width: w as u32,
        height: h as u32,
        bytes: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_yuyv() {
        // Mid grey, then white.
        let data = [128u8, 128, 128, 128, 235, 128, 235, 128];
        let img = yuyv_to_bgra(&data, 4, 1, 8);
        assert!((img.bytes[0] as i32 - 130).abs() < 3);
        assert!(img.bytes[8] >= 254 && img.bytes[9] >= 254 && img.bytes[10] >= 254);
        assert_eq!(img.bytes[3], 255);
    }

    #[test]
    fn converts_nv12() {
        // 2×2 white (Y 235), neutral chroma.
        let data = [235u8, 235, 235, 235, 128, 128];
        let img = nv12_to_bgra(&data, 2, 2, 2).unwrap();
        assert!(
            img.bytes
                .chunks(4)
                .all(|p| p[0] >= 254 && p[1] >= 254 && p[2] >= 254 && p[3] == 255)
        );
    }
}
