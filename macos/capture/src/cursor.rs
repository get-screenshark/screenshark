//! The cursor, polled 30 times a second as the Swift app did: each new shape is saved to the
//! recording's cursor library and the pointer samples say which one shows. Window recordings
//! also follow the window as it moves, so events stay relative to it.

#![allow(deprecated)] // NSCursor.currentSystemCursor, still the only way to see other apps' cursors.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageRep, NSCursor};
use objc2_core_foundation::{CFArray, CFDictionary, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo,
    CGWindowListOption, kCGWindowBounds,
};
use screenshark_capture::{CursorLibrary, EventLog, now};
use screenshark_core::Point;
use screenshark_raster::Image;

/// Polls the cursor (and a recorded window's position) until stopped.
pub struct CursorTracker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CursorTracker {
    /// `follow`: the window being recorded, if any.
    pub fn start(
        events: Arc<EventLog>,
        cursors: Arc<Mutex<CursorLibrary>>,
        follow: Option<u32>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("cursor".into())
            .spawn(move || {
                let mut last = String::new();
                let mut tick = 0u32;
                while !flag.load(Ordering::Relaxed) {
                    // A pool per pass: AppKit hands back autoreleased objects (the cursor, its
                    // image and representations), and this thread has no pool of its own, so
                    // without one they'd stay for the whole recording.
                    autoreleasepool(|_| {
                        poll(&events, &cursors, &mut last);
                        if let Some(id) = follow
                            && tick.is_multiple_of(3)
                            && let Some(frame) = window_frame(id)
                        {
                            events.set_origin(Point::new(frame.origin.x, frame.origin.y));
                        }
                    });
                    tick = tick.wrapping_add(1);
                    std::thread::sleep(Duration::from_millis(33));
                }
            })
            .expect("spawn the cursor thread");
        Self {
            stop,
            thread: Some(thread),
        }
    }

    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CursorTracker {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Saves the cursor if it's a new shape, and marks it as the one showing.
fn poll(events: &EventLog, cursors: &Mutex<CursorLibrary>, last: &mut String) {
    let Some(cursor) = NSCursor::currentSystemCursor() else {
        return;
    };
    let image = cursor.image();
    let hotspot = cursor.hotSpot();
    let size = image.size();
    // Cheap check before reading pixels.
    let signature = format!(
        "{:?}|{:?}|{:p}",
        (hotspot.x, hotspot.y),
        (size.width, size.height),
        Retained::as_ptr(&image)
    );
    if signature == *last {
        return;
    }
    *last = signature;
    let Some((bitmap, scale)) = largest(&image.representations(), size.width) else {
        return;
    };
    let hotspot = Point::new(hotspot.x * scale, hotspot.y * scale);
    let id = cursors
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .add(&bitmap, hotspot, scale);
    if let Ok(id) = id
        && events.set_cursor(id)
    {
        // Pointer samples carry the shape; add one so the change shows where it happened.
        events.synthetic_move(now());
    }
}

/// The sharpest bitmap of a cursor image, as straight-alpha BGRA, with its pixels per point.
fn largest(
    reps: &objc2_foundation::NSArray<objc2_app_kit::NSImageRep>,
    points_wide: f64,
) -> Option<(Image, f64)> {
    let rep = reps
        .iter()
        .filter_map(|r| r.downcast::<NSBitmapImageRep>().ok())
        .max_by_key(|r| r.pixelsWide())?;
    let cg = rep.CGImage()?;
    let image = bgra(&cg)?;
    let scale = if points_wide > 0.0 {
        f64::from(image.width) / points_wide
    } else {
        1.0
    };
    Some((image, scale))
}

/// A CGImage drawn into straight-alpha BGRA.
fn bgra(image: &CGImage) -> Option<Image> {
    let (w, h) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    if w == 0 || h == 0 {
        return None;
    }
    let mut bytes = vec![0u8; w * h * 4];
    let space = CGColorSpace::new_device_rgb()?;
    // Premultiplied BGRA in memory (the only alpha layout CoreGraphics draws into).
    let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    // SAFETY: the context draws into `bytes`, which outlives it.
    let context = unsafe {
        CGBitmapContextCreate(
            bytes.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            info,
        )
    }?;
    CGContext::draw_image(
        Some(&context),
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)),
        Some(image),
    );
    drop(context);
    for px in bytes.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8;
            }
        }
    }
    Some(Image {
        width: w as u32,
        height: h as u32,
        bytes,
    })
}

/// A window's frame in global points, while it exists.
pub(crate) fn window_frame(id: u32) -> Option<CGRect> {
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, id)?;
    // SAFETY: the list holds CFDictionaries; kCGWindowBounds maps to a rect dictionary.
    unsafe {
        let list: &CFArray = &list;
        let array = &*(list as *const CFArray)
            .cast::<objc2_foundation::NSArray<objc2_foundation::NSDictionary>>();
        let info = array.firstObject()?;
        let key = &*(kCGWindowBounds as *const objc2_core_foundation::CFString)
            .cast::<objc2_foundation::NSString>();
        let bounds = info.objectForKey(key)?;
        let dict = &*(Retained::as_ptr(&bounds)).cast::<CFDictionary>();
        let mut rect = CGRect::default();
        CGRectMakeWithDictionaryRepresentation(Some(dict), &mut rect).then_some(rect)
    }
}
