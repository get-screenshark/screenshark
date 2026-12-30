//! Device mockups the recording can be framed in: their geometry, finishes, and matching a
//! recording to a device.

use crate::geometry::Size;
use crate::model::Color;
use crate::package::style::DeviceFrameStyle;
use crate::scene::DeviceFrame;

/// What kind of device a mockup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Phone,
    Tablet,
    Laptop,
    Desktop,
}

/// A body colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Finish {
    pub name: &'static str,
    pub color: Color,
}

/// A device mockup, in the device's own units. The screen sits at `(screen_x, screen_y)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceModel {
    pub name: &'static str,
    pub kind: DeviceKind,
    pub finishes: &'static [Finish],
    pub width: f64,
    pub height: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub screen_radius: f64,
    /// Outer body radius; by default the screen radius plus the thinner bezel.
    pub frame_radius: Option<f64>,
    /// Draws a Dynamic Island pill at the top of the screen.
    pub island: bool,
}

impl DeviceModel {
    pub fn screen_aspect(&self) -> f64 {
        self.screen_width / self.screen_height.max(1.0)
    }

    pub fn body_radius(&self) -> f64 {
        self.frame_radius
            .unwrap_or(self.screen_radius + self.screen_x.min(self.screen_y))
    }

    /// `"Name Finish"`, as stored in the style.
    pub fn key(&self, finish: Option<&Finish>) -> String {
        match finish {
            Some(f) => format!("{} {}", self.name, f.name),
            None => self.name.to_string(),
        }
    }

    /// The geometry the scene needs.
    pub fn frame(&self) -> DeviceFrame {
        DeviceFrame {
            width: self.width,
            height: self.height,
            screen_x: self.screen_x,
            screen_y: self.screen_y,
            screen_width: self.screen_width,
            screen_height: self.screen_height,
            screen_radius: self.screen_radius,
            body_radius: self.body_radius(),
        }
    }
}

const fn finish(name: &'static str, r: f64, g: f64, b: f64) -> Finish {
    Finish {
        name,
        color: Color::new(r, g, b, 1.0),
    }
}

static TITANIUM: [Finish; 4] = [
    finish("Natural", 0.66, 0.64, 0.60),
    finish("Black", 0.22, 0.22, 0.23),
    finish("White", 0.90, 0.89, 0.87),
    finish("Blue", 0.25, 0.30, 0.40),
];
static ALUMINUM: [Finish; 4] = [
    finish("Silver", 0.84, 0.85, 0.86),
    finish("Space Gray", 0.38, 0.39, 0.41),
    finish("Midnight", 0.17, 0.19, 0.24),
    finish("Starlight", 0.89, 0.86, 0.80),
];
static COLORFUL: [Finish; 5] = [
    finish("Black", 0.20, 0.21, 0.22),
    finish("White", 0.94, 0.93, 0.92),
    finish("Blue", 0.55, 0.66, 0.80),
    finish("Pink", 0.93, 0.76, 0.78),
    finish("Green", 0.66, 0.76, 0.66),
];

/// Laptop proportions, as fractions of the screen width: bezel, how far the base overhangs the
/// lid on each side, and the base's height.
pub const LAPTOP_BEZEL: f64 = 0.035;
pub const LAPTOP_OVERHANG: f64 = 0.025;
pub const LAPTOP_BASE: f64 = 0.05;

#[allow(clippy::too_many_arguments)]
fn phone(
    name: &'static str,
    finishes: &'static [Finish],
    w: f64,
    h: f64,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    sr: f64,
    frame: Option<f64>,
    island: bool,
) -> DeviceModel {
    DeviceModel {
        name,
        kind: DeviceKind::Phone,
        finishes,
        width: w,
        height: h,
        screen_x: sx,
        screen_y: sy,
        screen_width: sw,
        screen_height: sh,
        screen_radius: sr,
        frame_radius: frame,
        island,
    }
}

fn laptop(name: &'static str, finishes: &'static [Finish], sw: f64, sh: f64) -> DeviceModel {
    let (bezel, overhang, base) = (sw * LAPTOP_BEZEL, sw * LAPTOP_OVERHANG, sw * LAPTOP_BASE);
    DeviceModel {
        name,
        kind: DeviceKind::Laptop,
        finishes,
        width: sw + 2.0 * (bezel + overhang),
        height: bezel + sh + bezel * 1.4 + base,
        screen_x: bezel + overhang,
        screen_y: bezel,
        screen_width: sw,
        screen_height: sh,
        screen_radius: 0.0,
        frame_radius: Some(sw * 0.02),
        island: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn other(
    name: &'static str,
    kind: DeviceKind,
    finishes: &'static [Finish],
    w: f64,
    h: f64,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    sr: f64,
    frame: Option<f64>,
) -> DeviceModel {
    DeviceModel {
        name,
        kind,
        finishes,
        width: w,
        height: h,
        screen_x: sx,
        screen_y: sy,
        screen_width: sw,
        screen_height: sh,
        screen_radius: sr,
        frame_radius: frame,
        island: false,
    }
}

/// Every device, in the order the Mac app lists them.
pub fn all() -> Vec<DeviceModel> {
    use DeviceKind::{Desktop, Tablet};
    let (t, a, c) = (&TITANIUM[..], &ALUMINUM[..], &COLORFUL[..]);
    vec![
        phone(
            "iPhone 17 Pro Max",
            t,
            462.0,
            978.0,
            14.5,
            13.0,
            434.0,
            951.0,
            66.0,
            Some(75.3),
            true,
        ),
        phone(
            "iPhone 17 Pro",
            t,
            424.0,
            896.0,
            17.0,
            16.0,
            390.0,
            863.0,
            63.1,
            Some(75.9),
            true,
        ),
        phone(
            "iPhone Air",
            t,
            455.0,
            945.0,
            17.0,
            16.0,
            420.0,
            912.0,
            63.1,
            None,
            true,
        ),
        phone(
            "iPhone 16 Pro Max",
            t,
            471.0,
            986.0,
            17.0,
            16.0,
            437.0,
            953.0,
            63.1,
            None,
            true,
        ),
        phone(
            "iPhone 16 Plus",
            c,
            461.0,
            962.0,
            17.0,
            16.0,
            427.0,
            929.0,
            63.1,
            None,
            true,
        ),
        phone(
            "iPhone 16 Pro",
            t,
            434.0,
            904.0,
            17.0,
            16.0,
            400.0,
            871.0,
            63.1,
            None,
            true,
        ),
        phone(
            "iPhone 16",
            c,
            433.0,
            875.0,
            20.0,
            19.0,
            393.0,
            836.0,
            60.1,
            None,
            true,
        ),
        phone(
            "iPhone 15 Pro Max",
            t,
            467.0,
            963.0,
            19.5,
            16.5,
            428.0,
            930.0,
            55.1,
            None,
            true,
        ),
        phone(
            "iPhone 15 Pro",
            t,
            430.0,
            883.0,
            19.0,
            16.0,
            392.0,
            851.0,
            55.7,
            None,
            true,
        ),
        phone(
            "iPhone 15",
            c,
            441.0,
            892.0,
            25.0,
            21.0,
            391.0,
            850.0,
            55.2,
            None,
            true,
        ),
        phone(
            "iPhone 14",
            c,
            438.0,
            886.0,
            24.0,
            21.0,
            390.0,
            844.0,
            47.1,
            None,
            false,
        ),
        phone(
            "iPhone 13 Mini",
            c,
            408.0,
            822.0,
            24.0,
            21.0,
            360.0,
            780.0,
            47.1,
            None,
            false,
        ),
        phone(
            "iPhone 12",
            c,
            423.0,
            858.0,
            22.0,
            19.0,
            379.0,
            820.0,
            47.1,
            None,
            false,
        ),
        phone(
            "iPhone 11 Pro",
            t,
            427.0,
            858.0,
            26.0,
            23.0,
            375.0,
            812.0,
            38.1,
            None,
            false,
        ),
        phone(
            "iPhone SE",
            c,
            427.0,
            858.0,
            26.0,
            95.0,
            375.0,
            667.0,
            0.0,
            Some(60.0),
            false,
        ),
        laptop("MacBook Air", a, 1559.0, 975.0),
        laptop("MacBook Pro 14-inch", a, 1512.0, 982.0),
        laptop("MacBook Pro 16-inch", a, 1728.0, 1117.0),
        laptop("MacBook Air M2", a, 1280.0, 832.0),
        other(
            "iPad",
            Tablet,
            a,
            625.0,
            900.0,
            25.0,
            66.0,
            575.0,
            767.0,
            0.0,
            Some(50.0),
        ),
        other(
            "iPad Mini",
            Tablet,
            c,
            700.0,
            1019.0,
            46.0,
            48.0,
            608.0,
            926.0,
            20.1,
            None,
        ),
        other(
            "iPad Pro 11",
            Tablet,
            a,
            651.0,
            902.0,
            34.0,
            36.0,
            581.0,
            832.0,
            18.0,
            None,
        ),
        other(
            "iPad Air", Tablet, c, 930.0, 1291.0, 54.0, 57.0, 820.0, 1180.0, 19.1, None,
        ),
        other(
            "iPad Pro 12.9",
            Tablet,
            a,
            690.0,
            902.0,
            36.0,
            36.0,
            616.0,
            832.0,
            8.0,
            None,
        ),
        other(
            "iMac 24-inch",
            Desktop,
            c,
            1180.0,
            995.0,
            30.0,
            30.0,
            1120.0,
            630.0,
            0.0,
            None,
        ),
    ]
}

/// How far a recording's aspect ratio is from a device screen's, rounded to 0.001.
pub fn aspect_distance(size: Size, device: &DeviceModel) -> f64 {
    let a = size.w / size.h.max(1.0);
    ((a - device.screen_aspect()).abs() * 1000.0).round() / 1000.0
}

/// The device and finish for a style: the chosen key, else the closest screen shape within
/// 0.1. `None` when frames are off or nothing fits.
pub fn resolve(style: &DeviceFrameStyle, recording: Size) -> Option<(DeviceModel, Option<Finish>)> {
    if !style.is_enabled {
        return None;
    }
    let devices = all();
    if let Some(key) = &style.key {
        for d in &devices {
            if d.key(None) == *key {
                return Some((d.clone(), d.finishes.first().copied()));
            }
            if let Some(f) = d.finishes.iter().find(|f| d.key(Some(f)) == *key) {
                return Some((d.clone(), Some(*f)));
            }
        }
    }
    // The first device of the smallest distance, as Swift's `min(by:)` picks.
    let mut best: Option<&DeviceModel> = None;
    for d in &devices {
        if best.is_none_or(|b| aspect_distance(recording, d) < aspect_distance(recording, b)) {
            best = Some(d);
        }
    }
    let best = best?;
    (aspect_distance(recording, best) <= 0.1)
        .then(|| (best.clone(), best.finishes.first().copied()))
}

/// The device's size in recording units, with its screen spanning the recording's width.
pub fn frame_size(device: &DeviceModel, recording: Size) -> Size {
    let k = recording.w / device.screen_width.max(1.0);
    Size::new(device.width * k, device.height * k)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(key: Option<&str>) -> DeviceFrameStyle {
        DeviceFrameStyle {
            is_enabled: true,
            key: key.map(String::from),
        }
    }

    #[test]
    fn resolves_keys_and_closest_screens() {
        let (d, f) = resolve(&style(Some("iPhone 15 Pro Blue")), Size::new(1.0, 1.0)).unwrap();
        assert_eq!((d.name, f.unwrap().name), ("iPhone 15 Pro", "Blue"));
        let (d, f) = resolve(&style(Some("MacBook Air")), Size::new(1.0, 1.0)).unwrap();
        assert_eq!((d.name, f.unwrap().name), ("MacBook Air", "Silver"));
        // A 16:10 recording matches a MacBook screen.
        let (d, _) = resolve(&style(None), Size::new(1470.0, 956.0)).unwrap();
        assert_eq!(d.kind, DeviceKind::Laptop);
        // Nothing near 3:1.
        assert!(resolve(&style(None), Size::new(3000.0, 1000.0)).is_none());
        assert!(resolve(&DeviceFrameStyle::default(), Size::new(1470.0, 956.0)).is_none());
    }

    #[test]
    fn geometry() {
        let air = all().into_iter().find(|d| d.name == "MacBook Air").unwrap();
        assert!((air.width - (1559.0 + 2.0 * 1559.0 * 0.06)).abs() < 1e-9);
        assert_eq!(air.body_radius(), 1559.0 * 0.02);
        let iphone14 = all().into_iter().find(|d| d.name == "iPhone 14").unwrap();
        assert_eq!(iphone14.body_radius(), 47.1 + 21.0);
        let s = frame_size(&iphone14, Size::new(780.0, 1688.0));
        assert!((s.w - 876.0).abs() < 1e-9);
    }
}
