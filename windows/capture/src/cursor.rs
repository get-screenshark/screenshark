//! The pointer while recording, as the Mac app's cursor recorder does: its position (polled,
//! so it's seen over every window, elevated ones too) and each distinct cursor image with its
//! hotspot, saved to the cursor library so the editor redraws a crisp cursor. A window
//! recording also follows the window as it moves.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use screenshark_capture::{CursorLibrary, EventLog, now};
use screenshark_core::Point;
use screenshark_raster::Image;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HCURSOR, HICON, ICONINFO,
};

use crate::sources::window_frame;

/// How often the pointer is looked at (about 120 Hz; the editor thins moves to 60 Hz).
const POLL: Duration = Duration::from_millis(8);
/// How often a recorded window's position is checked.
const FOLLOW: Duration = Duration::from_millis(100);

/// Records the pointer until stopped.
pub struct CursorTracker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CursorTracker {
    /// Feeds `events` (in points: physical pixels / `scale`) and `cursors`; with `follow`, a
    /// window whose movement shifts the recorded region.
    pub fn start(
        events: Arc<EventLog>,
        cursors: Arc<Mutex<CursorLibrary>>,
        scale: f64,
        follow: Option<isize>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("cursor".into())
            .spawn(move || run(&events, &cursors, scale, follow, &flag))
            .ok();
        Self { stop, thread }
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

impl Drop for CursorTracker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    events: &EventLog,
    cursors: &Mutex<CursorLibrary>,
    scale: f64,
    follow: Option<isize>,
    stop: &AtomicBool,
) {
    let mut last_cursor: Option<isize> = None;
    let mut last_position: Option<(i32, i32)> = None;
    let mut followed = Instant::now() - FOLLOW;
    while !stop.load(Ordering::Relaxed) {
        let host = now();
        if let Some(w) = follow
            && followed.elapsed() >= FOLLOW
        {
            followed = Instant::now();
            if let Some(f) = window_frame(w) {
                events.set_origin(Point::new(f64::from(f.x) / scale, f64::from(f.y) / scale));
            }
        }
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` has its size set.
        if unsafe { GetCursorInfo(&mut info) }.is_ok() {
            let showing = info.flags.0 & CURSOR_SHOWING.0 != 0;
            let handle = info.hCursor.0 as isize;
            if showing && last_cursor != Some(handle) && !info.hCursor.is_invalid() {
                last_cursor = Some(handle);
                if let Some((image, hotspot)) = cursor_image(info.hCursor) {
                    let id = cursors
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .add(&image, hotspot, scale);
                    // A new cursor shape gets a sample of its own, as on the Mac.
                    if let Ok(id) = id
                        && events.set_cursor(id)
                    {
                        events.synthetic_move(host);
                    }
                }
            }
            let p = (info.ptScreenPos.x, info.ptScreenPos.y);
            if last_position != Some(p) {
                last_position = Some(p);
                events.move_to(
                    host,
                    Point::new(f64::from(p.0) / scale, f64::from(p.1) / scale),
                );
            }
        }
        std::thread::sleep(POLL);
    }
}

/// A bitmap's pixels as top-down 32-bit BGRA, and its size.
fn bitmap_pixels(bitmap: HBITMAP) -> Option<(Vec<u8>, u32, u32)> {
    let mut bm = BITMAP::default();
    // SAFETY: writes one BITMAP of the size given.
    let n = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut c_void),
        )
    };
    if n == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Negative: top-down rows.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; w as usize * h as usize * 4];
    // SAFETY: the buffer holds `h` rows of `w` 32-bit pixels, as `info` describes; the DC is
    // released below.
    let rows = unsafe {
        let dc = GetDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            h,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        rows
    };
    (rows == h as i32).then_some((pixels, w, h))
}

/// The cursor's image (straight-alpha BGRA) and hotspot in pixels.
pub fn cursor_image(cursor: HCURSOR) -> Option<(Image, Point)> {
    let mut icon = ICONINFO::default();
    // SAFETY: writes one ICONINFO; its bitmaps are deleted below.
    unsafe { GetIconInfo(HICON(cursor.0), &mut icon) }.ok()?;
    let hotspot = Point::new(f64::from(icon.xHotspot), f64::from(icon.yHotspot));
    let color = (!icon.hbmColor.is_invalid())
        .then(|| bitmap_pixels(icon.hbmColor))
        .flatten();
    let mask = (!icon.hbmMask.is_invalid())
        .then(|| bitmap_pixels(icon.hbmMask))
        .flatten();
    // SAFETY: GetIconInfo made these copies for the caller to delete.
    unsafe {
        if !icon.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(icon.hbmColor.0));
        }
        if !icon.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(icon.hbmMask.0));
        }
    }
    let image = match (color, mask) {
        (Some((pixels, w, h)), mask) => color_cursor(pixels, w, h, mask.map(|m| m.0)),
        (None, Some((pixels, w, h))) => monochrome_cursor(&pixels, w, h)?,
        (None, None) => return None,
    };
    Some((image, hotspot))
}

/// How a cursor pixel combines with the screen under it.
#[derive(Clone, Copy, PartialEq)]
enum Pixel {
    Transparent,
    Opaque([u8; 3]),
    /// Inverts the screen (XOR); a recorded cursor can't, so it's drawn black with a white
    /// edge, as the Mac draws its I-beam.
    Invert,
}

fn render(kinds: &[Pixel], w: usize, h: usize) -> Image {
    let mut bytes = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let px = match kinds[y * w + x] {
                Pixel::Opaque([b, g, r]) => [b, g, r, 255],
                Pixel::Invert => [0, 0, 0, 255],
                Pixel::Transparent => {
                    let near_invert = (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|ny| {
                        (x.saturating_sub(1)..=(x + 1).min(w - 1))
                            .any(|nx| kinds[ny * w + nx] == Pixel::Invert)
                    });
                    if near_invert {
                        [255, 255, 255, 255]
                    } else {
                        [0, 0, 0, 0]
                    }
                }
            };
            bytes[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&px);
        }
    }
    Image {
        width: w as u32,
        height: h as u32,
        bytes,
    }
}

/// A colour cursor: its own alpha; or (cursors without alpha, like the I-beam) the AND mask
/// over the colour image, which then works as an XOR mask.
fn color_cursor(pixels: Vec<u8>, w: u32, h: u32, mask: Option<Vec<u8>>) -> Image {
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    if has_alpha {
        return Image {
            width: w,
            height: h,
            bytes: pixels,
        };
    }
    let kinds: Vec<Pixel> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .map(|(i, p)| {
            // A set AND bit (white) keeps the screen; the colour is then XORed onto it.
            let keep = mask
                .as_ref()
                .and_then(|m| m.get(i * 4))
                .is_some_and(|&v| v > 127);
            match (keep, p[0] | p[1] | p[2] != 0) {
                (false, _) => Pixel::Opaque([p[0], p[1], p[2]]),
                (true, false) => Pixel::Transparent,
                (true, true) => Pixel::Invert,
            }
        })
        .collect();
    render(&kinds, w as usize, h as usize)
}

/// A black-and-white cursor: its mask is twice as tall, the AND mask over the XOR mask.
fn monochrome_cursor(pixels: &[u8], w: u32, h2: u32) -> Option<Image> {
    let h = h2 / 2;
    if h == 0 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let at = |half: usize, x: usize, y: usize| pixels[((half * h + y) * w + x) * 4] > 127;
    let mut kinds = vec![Pixel::Transparent; w * h];
    for y in 0..h {
        for x in 0..w {
            kinds[y * w + x] = match (at(0, x, y), at(1, x, y)) {
                (false, false) => Pixel::Opaque([0, 0, 0]),
                (false, true) => Pixel::Opaque([255, 255, 255]),
                (true, false) => Pixel::Transparent,
                (true, true) => Pixel::Invert,
            };
        }
    }
    Some(render(&kinds, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, IDC_IBEAM, LoadCursorW};

    #[test]
    fn reads_system_cursors() {
        for id in [IDC_ARROW, IDC_IBEAM] {
            // SAFETY: a system cursor; no module needed.
            let cursor = unsafe { LoadCursorW(None, id) }.unwrap();
            let (image, hot) = cursor_image(cursor).expect("cursor image");
            assert!(image.width >= 16 && image.height >= 16);
            assert!(hot.x < f64::from(image.width) && hot.y < f64::from(image.height));
            let opaque = image
                .bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 0)
                .count();
            assert!(opaque > 10, "the cursor has visible pixels");
        }
    }

    #[test]
    fn inverting_pixels_get_an_outline() {
        // 3 × 1: AND row then XOR row; the middle pixel inverts.
        let px = |v: u8| [v, v, v, 255];
        let mut mask = Vec::new();
        for v in [255, 255, 255, 0, 255, 0] {
            mask.extend_from_slice(&px(v));
        }
        let image = monochrome_cursor(&mask, 3, 2).unwrap();
        let p: Vec<_> = image.bytes.as_chunks::<4>().0.to_vec();
        assert_eq!(p[1], [0, 0, 0, 255]);
        assert_eq!(p[0], [255, 255, 255, 255]);
        assert_eq!(p[2], [255, 255, 255, 255]);
    }
}
