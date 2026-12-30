//! Receiving a display or window from Windows.Graphics.Capture: frames as BGRA without the
//! cursor (it's recorded separately and redrawn by the editor, as on the Mac), copied out of
//! the GPU on a thread of its own, optionally cropped to an area.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use screenshark_capture::now;
use screenshark_raster::Image;
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows_core::Interface;

use crate::CaptureError;
use crate::sources::PixelRect;

/// What the stream delivers, on its own thread.
pub trait ScreenSink: Send + 'static {
    /// A new video frame (tightly packed BGRA, opaque) captured at host time `host`.
    fn frame(&mut self, host: f64, image: Image);
}

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A monitor handle.
    Monitor(isize),
    /// A window handle.
    Window(isize),
}

/// Whether this system can capture at all (Windows 10 1803 and later).
pub fn supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

/// A running capture; stops when dropped.
pub struct ScreenStream {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ScreenStream {
    /// Captures `source` at up to `frame_rate` fps, cropped to `crop` (in the source's own
    /// pixels) if given, and delivers to `sink`. Returns once capture has started.
    pub fn start(
        source: Source,
        crop: Option<PixelRect>,
        frame_rate: u32,
        sink: impl ScreenSink,
    ) -> Result<Self, CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (s, e) = (stop.clone(), ended.clone());
        let thread = std::thread::Builder::new()
            .name("screen-capture".into())
            .spawn(move || {
                crate::com_init();
                match Capture::open(source) {
                    Ok(capture) => {
                        let _ = ready_tx.send(Ok(()));
                        capture.run(source, crop, frame_rate, sink, &s, &e);
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.message()));
                    }
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                ended,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(CaptureError::Capture(e))
            }
            Err(_) => Err(CaptureError::Stream("the capture thread ended".into())),
        }
    }

    /// Whether the source went away (the window closed) or capture failed.
    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    /// Stops capturing and waits for the thread.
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

impl Drop for ScreenStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A D3D11 device for capture: the GPU's, or WARP (software) where there's none (some
/// virtual machines).
fn device() -> windows_core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let create =
        |kind: D3D_DRIVER_TYPE| -> windows_core::Result<(ID3D11Device, ID3D11DeviceContext)> {
            let mut device = None;
            let mut context = None;
            // SAFETY: out-pointers to locals.
            unsafe {
                D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }
            match (device, context) {
                (Some(d), Some(c)) => Ok((d, c)),
                _ => Err(windows_core::Error::from_hresult(windows_core::HRESULT(
                    0x8000_4005u32 as i32,
                ))),
            }
        };
    create(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create(D3D_DRIVER_TYPE_WARP))
}

/// The WinRT objects of a capture.
struct Capture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
}

impl Capture {
    fn open(source: Source) -> windows_core::Result<Self> {
        let (device, context) = device()?;
        let dxgi: IDXGIDevice = device.cast()?;
        // SAFETY: a valid DXGI device.
        let winrt_device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let interop = windows_core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: handles from the system's own lists; invalid ones just fail.
        let item: GraphicsCaptureItem = unsafe {
            match source {
                Source::Monitor(m) => interop.CreateForMonitor(HMONITOR(m as *mut c_void))?,
                Source::Window(w) => interop.CreateForWindow(HWND(w as *mut c_void))?,
            }
        };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // The cursor is recorded on its own, as on the Mac.
        let _ = session.SetIsCursorCaptureEnabled(false);
        // No yellow frame around what's recorded (Windows 11).
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        Ok(Self {
            device,
            context,
            winrt_device,
            pool,
            session,
            size,
        })
    }

    fn run(
        mut self,
        source: Source,
        crop: Option<PixelRect>,
        frame_rate: u32,
        mut sink: impl ScreenSink,
        stop: &AtomicBool,
        ended: &AtomicBool,
    ) {
        // Frames come at the display's refresh rate when the screen changes; keep up to the
        // recording's rate (with a little slack, so a 60 Hz screen gives 60 fps).
        let min_gap = 1.0 / f64::from(frame_rate.max(1)) - 0.004;
        let mut last_host = f64::NEG_INFINITY;
        let mut staging: Option<(ID3D11Texture2D, u32, u32)> = None;
        let mut checked = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            if let Source::Window(w) = source
                && checked.elapsed() > Duration::from_millis(250)
            {
                checked = Instant::now();
                // SAFETY: no pointers.
                if !unsafe { IsWindow(Some(HWND(w as *mut c_void))) }.as_bool() {
                    ended.store(true, Ordering::Relaxed);
                    break;
                }
            }
            let frame = match self.pool.TryGetNextFrame() {
                Ok(f) => f,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
            };
            let host = frame
                .SystemRelativeTime()
                .ok()
                .and_then(|t: TimeSpan| crate::qpc::host_from_100ns(t.Duration))
                .unwrap_or_else(now);
            let content = frame.ContentSize().unwrap_or(self.size);
            if content.Width != self.size.Width || content.Height != self.size.Height {
                // The window changed size: frames from now on come at the new size.
                if content.Width > 0 && content.Height > 0 {
                    self.size = content;
                    let _ = self.pool.Recreate(
                        &self.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        content,
                    );
                }
            }
            if host - last_host < min_gap {
                continue;
            }
            match self.read(&frame, content, crop, &mut staging) {
                Ok(Some(image)) => {
                    last_host = host;
                    sink.frame(host, image);
                }
                Ok(None) => {}
                Err(_) => {
                    // A lost device (driver update, display change) ends the capture.
                    ended.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }

    /// Copies the frame's picture (its `content` part, cropped to `crop`) out of the GPU.
    fn read(
        &self,
        frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
        content: SizeInt32,
        crop: Option<PixelRect>,
        staging: &mut Option<(ID3D11Texture2D, u32, u32)>,
    ) -> windows_core::Result<Option<Image>> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface is a D3D11 texture on our device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes one descriptor.
        unsafe { texture.GetDesc(&mut desc) };
        if staging
            .as_ref()
            .is_none_or(|(_, w, h)| (*w, *h) != (desc.Width, desc.Height))
        {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                MipLevels: 1,
                ArraySize: 1,
                ..desc
            };
            let mut t = None;
            // SAFETY: a valid descriptor; out-pointer to a local.
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut t))?
            };
            *staging = t.map(|t| (t, desc.Width, desc.Height));
        }
        let Some((staging_texture, _, _)) = staging.as_ref() else {
            return Ok(None);
        };
        // What's valid: the content, inside the texture, inside the crop.
        let full = PixelRect {
            x: 0,
            y: 0,
            width: content.Width.min(desc.Width as i32),
            height: content.Height.min(desc.Height as i32),
        };
        let Some(region) = crop.map_or(Some(full), |c| c.intersection(&full)) else {
            return Ok(None);
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: same-sized textures on one device; the mapping is released below.
        unsafe {
            self.context.CopyResource(staging_texture, &texture);
            self.context
                .Map(staging_texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let (w, h) = (region.width as usize, region.height as usize);
        let pitch = mapped.RowPitch as usize;
        let mut bytes = Vec::with_capacity(w * h * 4);
        // SAFETY: the mapping covers `desc.Height` rows of `RowPitch` bytes, and `region` lies
        // inside the texture.
        unsafe {
            let base = mapped.pData as *const u8;
            for y in 0..h {
                let row = base.add((region.y as usize + y) * pitch + region.x as usize * 4);
                bytes.extend_from_slice(std::slice::from_raw_parts(row, w * 4));
            }
            self.context.Unmap(staging_texture, 0);
        }
        // Windows' rounded corners leave transparent pixels; the video is opaque.
        for px in bytes.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(Some(Image {
            width: w as u32,
            height: h as u32,
            bytes,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Collect(Arc<Mutex<Vec<(f64, u32, u32)>>>);

    impl ScreenSink for Collect {
        fn frame(&mut self, host: f64, image: Image) {
            self.0
                .lock()
                .unwrap()
                .push((host, image.width, image.height));
        }
    }

    /// The primary display delivers frames at its size, timed close to now.
    #[test]
    fn captures_the_primary_display() {
        crate::ensure_dpi_awareness();
        if !supported() {
            return;
        }
        let display = crate::displays().into_iter().next().unwrap();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let crop = PixelRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let stream = ScreenStream::start(
            Source::Monitor(display.id),
            Some(crop),
            60,
            Collect(frames.clone()),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(800));
        stream.stop();
        let frames = frames.lock().unwrap();
        assert!(!frames.is_empty(), "no frames");
        let (host, w, h) = frames[0];
        assert_eq!((w, h), (300, 200));
        assert!((now() - host).abs() < 2.0);
    }
}
