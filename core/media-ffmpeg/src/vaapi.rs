//! VA-API surfaces for hardware encoding on Linux (Intel and AMD GPUs). Frames are converted to
//! NV12 on the CPU, as the software path converts them to YUV 4:2:0, then uploaded to GPU
//! surfaces for the encoder.

use std::ffi::{CString, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use ff::{encoder, ffi, frame};
use ffmpeg_next as ff;

/// Surfaces in the pool, as FFmpeg's VA-API encoding example: the encoder holds only a few at
/// once (reordering and its async depth), and a fixed pool is allocated up front.
const POOL: c_int = 20;

/// The render devices to try, in order: `OSC_VAAPI_DEVICE` alone when set, else every render
/// node (`/dev/dri/renderD128`, `renderD129`, …).
pub fn devices() -> Vec<PathBuf> {
    match std::env::var_os("OSC_VAAPI_DEVICE") {
        Some(device) if !device.is_empty() => vec![PathBuf::from(device)],
        _ => render_nodes(Path::new("/dev/dri")),
    }
}

/// The `renderD*` nodes in `dir`, by number.
fn render_nodes(dir: &Path) -> Vec<PathBuf> {
    let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let n = entry
                .file_name()
                .to_str()?
                .strip_prefix("renderD")?
                .parse()
                .ok()?;
            Some((n, entry.path()))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, path)| path).collect()
}

/// An owned reference to an FFmpeg buffer (a hardware device or frame pool), released on drop.
struct BufferRef(*mut ffi::AVBufferRef);

impl Drop for BufferRef {
    fn drop(&mut self) {
        // SAFETY: we own this reference (null is allowed); the buffer is freed with its last one.
        unsafe { ffi::av_buffer_unref(&mut self.0) }
    }
}

// SAFETY: FFmpeg counts buffer references atomically, and a VA-API device or frame pool belongs
// to no thread; owning the reference exclusively (it isn't `Sync`) keeps it from being used from
// two at once. Exports move their encoder to a thread of its own.
unsafe impl Send for BufferRef {}

/// A pool of NV12 VA-API surfaces the size of the video, on one render device, and the surface
/// the next frame goes to.
pub struct Surfaces {
    frames: BufferRef,
    surface: frame::Video,
}

impl Surfaces {
    /// Opens `device` and allocates the pool for `width`×`height` frames.
    pub fn new(device: &Path, width: u32, height: u32) -> Result<Self, ff::Error> {
        let path =
            CString::new(device.as_os_str().as_bytes()).map_err(|_| ff::Error::InvalidData)?;
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` receives a new reference, owned below; `path` outlives the call.
        let ret = unsafe {
            ffi::av_hwdevice_ctx_create(
                &mut raw,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                path.as_ptr(),
                ptr::null_mut(),
                0,
            )
        };
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        let device_ref = BufferRef(raw);
        // SAFETY: `device_ref` is a live device; the pool takes its own reference to it.
        let frames = BufferRef(unsafe { ffi::av_hwframe_ctx_alloc(device_ref.0) });
        if frames.0.is_null() {
            return Err(ff::Error::Other {
                errno: ff::util::error::ENOMEM,
            });
        }
        // SAFETY: a new, uninitialized frames context: its fields are ours to set before init.
        let ret = unsafe {
            let ctx = (*frames.0).data.cast::<ffi::AVHWFramesContext>();
            (*ctx).format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
            (*ctx).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
            (*ctx).width = width as c_int;
            (*ctx).height = height as c_int;
            (*ctx).initial_pool_size = POOL;
            ffi::av_hwframe_ctx_init(frames.0)
        };
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        Ok(Self {
            frames,
            surface: frame::Video::empty(),
        })
    }

    /// Makes `encoder` (not yet opened) take its frames from this pool.
    pub fn attach(&self, encoder: &mut encoder::video::Video) {
        // SAFETY: field writes on an unopened codec context we own; it takes a new reference to
        // the pool and releases it when freed. A null reference (no memory) fails the open.
        unsafe {
            let ctx = encoder.as_mut_ptr();
            (*ctx).pix_fmt = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
            ffi::av_buffer_unref(&mut (*ctx).hw_frames_ctx);
            (*ctx).hw_frames_ctx = ffi::av_buffer_ref(self.frames.0);
        }
    }

    /// Uploads `nv12` (the pool's size) to a free surface with its timestamp and colour tags:
    /// the frame to send to the encoder.
    pub fn upload(&mut self, nv12: &frame::Video) -> Result<&frame::Video, ff::Error> {
        // SAFETY: `surface` is our frame; unreffing returns its previous surface to the pool
        // (the encoder keeps its own reference while it needs it). `nv12` is a live NV12
        // frame of the pool's size.
        let ret = unsafe {
            let surface = self.surface.as_mut_ptr();
            ffi::av_frame_unref(surface);
            let mut ret = ffi::av_hwframe_get_buffer(self.frames.0, surface, 0);
            if ret >= 0 {
                ret = ffi::av_hwframe_transfer_data(surface, nv12.as_ptr(), 0);
            }
            if ret >= 0 {
                ret = ffi::av_frame_copy_props(surface, nv12.as_ptr());
            }
            ret
        };
        if ret < 0 {
            return Err(ff::Error::from(ret));
        }
        Ok(&self.surface)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ff::util::format::Pixel;

    #[test]
    fn render_nodes_in_numeric_order() {
        let dir = std::env::temp_dir().join(format!("osc-dri-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "renderD129",
            "card0",
            "renderD128",
            "renderD1000",
            "renderDx",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<_> = render_nodes(&dir)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["renderD128", "renderD129", "renderD1000"]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(render_nodes(&dir).is_empty());
    }

    #[test]
    fn missing_device_is_an_error() {
        crate::init().unwrap();
        assert!(Surfaces::new(Path::new("/dev/dri/renderD999"), 64, 64).is_err());
    }

    /// Where a VA-API device exists (even one that can't encode), frames go up to it intact.
    #[test]
    fn upload_round_trip() {
        crate::init().unwrap();
        let Some(mut surfaces) = devices().iter().find_map(|d| Surfaces::new(d, 64, 48).ok())
        else {
            eprintln!("no VA-API device: skipped");
            return;
        };
        let mut nv12 = frame::Video::new(Pixel::NV12, 64, 48);
        for plane in 0..2 {
            let stride = nv12.stride(plane);
            for (i, v) in nv12.data_mut(plane).iter_mut().enumerate() {
                *v = (i % stride) as u8 ^ (i / stride * 7) as u8;
            }
        }
        nv12.set_pts(Some(1234));
        for _ in 0..(POOL + 5) {
            // More uploads than surfaces: each returns the last one to the pool.
            let surface = surfaces.upload(&nv12).unwrap();
            assert_eq!(surface.pts(), Some(1234));
        }
        let mut back = frame::Video::empty();
        // SAFETY: both frames are live; `back` is empty and gets a new NV12 buffer.
        let ret = unsafe {
            ffi::av_hwframe_transfer_data(back.as_mut_ptr(), surfaces.surface.as_ptr(), 0)
        };
        assert!(ret >= 0, "download: {}", ff::Error::from(ret));
        assert_eq!(back.format(), Pixel::NV12);
        for plane in 0..2 {
            let rows = if plane == 0 { 48 } else { 24 };
            for y in 0..rows {
                let a = &nv12.data(plane)[y * nv12.stride(plane)..][..64];
                let b = &back.data(plane)[y * back.stride(plane)..][..64];
                assert_eq!(a, b, "plane {plane} row {y}");
            }
        }
    }

    /// The encoder and the surfaces each give back their references to the pool.
    #[test]
    fn references_released() {
        crate::init().unwrap();
        let Some(mut surfaces) = devices().iter().find_map(|d| Surfaces::new(d, 64, 48).ok())
        else {
            eprintln!("no VA-API device: skipped");
            return;
        };
        // SAFETY: a new reference to the live pool, released at the end.
        let mut pool = unsafe { ffi::av_buffer_ref(surfaces.frames.0) };
        // SAFETY: `pool` is a live reference.
        let count = || unsafe { ffi::av_buffer_get_ref_count(pool) };
        assert_eq!(count(), 2);
        let codec = encoder::find(ff::codec::Id::H264).unwrap();
        let mut enc = ff::codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .unwrap();
        surfaces.attach(&mut enc);
        surfaces.attach(&mut enc);
        assert_eq!(count(), 3, "attached once");
        let nv12 = frame::Video::new(Pixel::NV12, 64, 48);
        surfaces.upload(&nv12).unwrap();
        surfaces.upload(&nv12).unwrap();
        assert_eq!(count(), 4, "one surface held");
        drop(enc);
        drop(surfaces);
        assert_eq!(count(), 1);
        // SAFETY: our reference, released once.
        unsafe { ffi::av_buffer_unref(&mut pool) };
    }
}
