//! Every distinct cursor image seen while recording, saved as `cursors/cursor-N.png`, so the
//! editor can redraw a crisp cursor at any size instead of the one baked into the video.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use screenshark_core::package::recording::CursorImageInfo;
use screenshark_core::{Point, Size};
use screenshark_raster::Image;
use screenshark_raster::cursor::visible_height_fraction;

/// The cursor images of a recording.
#[derive(Debug)]
pub struct CursorLibrary {
    folder: PathBuf,
    library: Vec<CursorImageInfo>,
    by_fingerprint: HashMap<u64, i32>,
}

impl CursorLibrary {
    /// A library saving its images in `folder` (created when the first image arrives).
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            library: Vec::new(),
            by_fingerprint: HashMap::new(),
        }
    }

    /// The id of `image` (straight-alpha BGRA) with its hotspot at `hotspot` pixels, saving it
    /// if new. `scale` is pixels per point: sizes and hotspots are stored in points.
    pub fn add(&mut self, image: &Image, hotspot: Point, scale: f64) -> std::io::Result<i32> {
        let mut h = DefaultHasher::new();
        (
            image.width,
            image.height,
            hotspot.x.to_bits(),
            hotspot.y.to_bits(),
        )
            .hash(&mut h);
        image.bytes.hash(&mut h);
        let fingerprint = h.finish();
        if let Some(&id) = self.by_fingerprint.get(&fingerprint) {
            return Ok(id);
        }
        let id = self.library.len() as i32;
        let file = format!("cursor-{id}.png");
        std::fs::create_dir_all(&self.folder)?;
        let mut rgba = image.bytes.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        image::save_buffer(
            self.folder.join(&file),
            &rgba,
            image.width,
            image.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(std::io::Error::other)?;
        let k = 1.0 / scale.max(1e-6);
        self.library.push(CursorImageInfo {
            id,
            file,
            hotspot: Point::new(hotspot.x * k, hotspot.y * k),
            size: Size::new(f64::from(image.width) * k, f64::from(image.height) * k),
            visible_height: Some(visible_height_fraction(image)),
        });
        self.by_fingerprint.insert(fingerprint, id);
        Ok(id)
    }

    /// The images so far, for `cursors.json`.
    pub fn snapshot(&self) -> Vec<CursorImageInfo> {
        self.library.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_and_saves() {
        let dir = std::env::temp_dir().join(format!("osc-cursors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut lib = CursorLibrary::new(dir.join("cursors"));
        let a = Image {
            width: 2,
            height: 4,
            bytes: [0, 0, 0, 255].repeat(8),
        };
        let mut b = a.clone();
        b.bytes[3] = 0;
        assert_eq!(lib.add(&a, Point::new(1.0, 1.0), 2.0).unwrap(), 0);
        assert_eq!(lib.add(&b, Point::new(1.0, 1.0), 2.0).unwrap(), 1);
        assert_eq!(lib.add(&a, Point::new(1.0, 1.0), 2.0).unwrap(), 0);
        let infos = lib.snapshot();
        assert_eq!(infos.len(), 2);
        assert_eq!(
            (infos[0].size, infos[0].hotspot),
            (Size::new(1.0, 2.0), Point::new(0.5, 0.5))
        );
        assert!(dir.join("cursors/cursor-1.png").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
