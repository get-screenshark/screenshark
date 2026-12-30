//! Writes a contact sheet of the drawn cursor set (dark, then light):
//! `cursors <out.png> [project]`, classifying a project's recorded cursors if given.

use screenshark_core::scene::{CursorKind, set_cursor_id};
use screenshark_raster::cursor::{built_in, classify};
use screenshark_raster::load_image;

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("usage: cursors <out.png> [project]");
    let cell = 220u32;
    let mut sheet = image::RgbaImage::from_pixel(
        cell * CursorKind::ALL.len() as u32,
        cell * 2,
        image::Rgba([150, 150, 160, 255]),
    );
    for (row, light) in [false, true].into_iter().enumerate() {
        for (col, kind) in CursorKind::ALL.into_iter().enumerate() {
            let img = built_in(set_cursor_id(light, kind)).expect("drawn");
            let (ox, oy) = (col as u32 * cell + 10, row as u32 * cell + 10);
            for (j, px) in img.bytes.chunks(4).enumerate() {
                let (x, y) = (j as u32 % img.width, j as u32 / img.width);
                if ox + x >= sheet.width() || oy + y >= sheet.height() || px[3] == 0 {
                    continue;
                }
                let a = f32::from(px[3]) / 255.0;
                let under = sheet.get_pixel(ox + x, oy + y).0;
                let mix = |s: u8, d: u8| (f32::from(s) * a + f32::from(d) * (1.0 - a)) as u8;
                sheet.put_pixel(
                    ox + x,
                    oy + y,
                    image::Rgba([mix(px[2], under[0]), mix(px[1], under[1]), mix(px[0], under[2]), 255]),
                );
            }
        }
    }
    sheet.save(&out).expect("write sheet");
    if let Some(project) = args.next() {
        let package = screenshark_core::ProjectPackage::new(&project);
        let meta = package.load_metadata().expect("metadata");
        let folder = package.cursors_folder(&meta);
        for c in package.load_cursors(&meta).expect("cursors") {
            let img = load_image(&folder.join(&c.file)).expect("png");
            let k = f64::from(img.width) / c.size.w;
            let hot = (c.hotspot.x * k, c.hotspot.y * k);
            println!("{} → {:?}", c.file, classify(&img, hot));
        }
    }
}
