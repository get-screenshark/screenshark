//! CPU drawing of the images the GPU compositor combines with the recorded video: the
//! background, cursors, text overlays, device art and camera looks — matching the Mac app.

#![forbid(unsafe_code)]

pub mod background;
pub mod canvas;
pub mod cursor;
pub mod device;
pub mod looks;
pub mod text;

use std::path::Path;

/// A tightly packed 8-bit BGRA image (`width × height × 4` bytes, rows top to bottom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// A PNG, JPEG or WebP file as straight-alpha BGRA.
pub fn load_image(path: &Path) -> Option<Image> {
    let rgba = image::open(path).ok()?.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bytes = rgba.into_raw();
    for px in bytes.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Image {
        width,
        height,
        bytes,
    })
}
