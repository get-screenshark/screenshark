//! Writes a contact sheet of the built-in wallpapers: `wallpapers <out.png> [blur]`.

use screenshark_core::package::style::Background;
use screenshark_raster::background::{Sources, WALLPAPERS, render};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("usage: wallpapers <out.png> [blur]");
    let blur: f64 = args.next().map_or(0.0, |b| b.parse().expect("blur 0…1"));
    let (w, h, cols) = (320u32, 180u32, 4u32);
    let rows = (WALLPAPERS.len() as u32).div_ceil(cols);
    let mut sheet = image::RgbaImage::new(w * cols, h * rows);
    for (i, spec) in WALLPAPERS.iter().enumerate() {
        let img = render(
            &Background::Wallpaper(spec.name.into()),
            w,
            h,
            blur,
            &Sources::default(),
        );
        let (ox, oy) = (i as u32 % cols * w, i as u32 / cols * h);
        for (j, px) in img.bytes.chunks(4).enumerate() {
            let (x, y) = (j as u32 % w, j as u32 / w);
            sheet.put_pixel(ox + x, oy + y, image::Rgba([px[2], px[1], px[0], px[3]]));
        }
    }
    sheet.save(&out).expect("write sheet");
}
