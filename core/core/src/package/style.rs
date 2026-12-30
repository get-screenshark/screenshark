//! The project style as stored in `project.json` (`style`).
//!
//! Objects are read exactly as the Mac app reads them, so a project looks the same on every
//! platform. The style, cursor, camera, audio and caption objects are lenient: a missing or
//! mistyped field keeps its default. The small objects (border, device, zoom, split, cut-out,
//! keystrokes, springs, colours) are strict: if any field is missing or wrong, the enclosing
//! lenient object falls back to that whole object's default.

use serde::{Deserialize, Serialize, Serializer};

use super::json::{self, lenient};
use crate::geometry::{Point, Rect};
use crate::model::{
    self, AspectChoice, CameraAspect, CameraLayout, CaptionEntrance, CaptionGrowth, CaptionReveal,
    CaptionTheme, ClickEffect, Color, CursorTheme, OverlayPosition, RotationMode, ShadowMode,
    SplitDirection,
};
use crate::spring::SpringParams;

/// What fills the frame behind the screen.
#[derive(Debug, Clone, PartialEq)]
pub enum Background {
    Color(Color),
    Gradient {
        colors: Vec<Color>,
        /// Kept for older projects; gradients always run top-left → bottom-right.
        angle: f64,
    },
    /// One of the built-in wallpapers, by name.
    Wallpaper(String),
    /// The desktop picture of the machine rendering.
    SystemWallpaper,
    /// An image file, absolute or relative to the package.
    Image {
        path: String,
    },
}

impl Default for Background {
    fn default() -> Self {
        Background::Wallpaper("Aurora".into())
    }
}

impl Serialize for Background {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        let (name, payload) = match self {
            Background::Color(c) => ("color", json::unlabelled(c)?),
            Background::Gradient { colors, angle } => (
                "gradient",
                serde_json::json!({ "_0": serde_json::to_value(colors).map_err(S::Error::custom)?, "angle": angle }),
            ),
            Background::Wallpaper(name) => ("wallpaper", json::unlabelled(name)?),
            Background::SystemWallpaper => ("systemWallpaper", serde_json::json!({})),
            Background::Image { path } => ("image", serde_json::json!({ "path": path })),
        };
        json::write_case(s, name, payload)
    }
}

impl<'de> Deserialize<'de> for Background {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let (name, p) = json::enum_case(d)?;
        Ok(match name.as_str() {
            "color" => Background::Color(json::payload(&p, "_0")?),
            "gradient" => Background::Gradient {
                colors: json::payload(&p, "_0")?,
                angle: json::payload::<f64, D::Error>(&p, "angle").unwrap_or(45.0),
            },
            "wallpaper" => Background::Wallpaper(json::payload(&p, "_0")?),
            "systemWallpaper" => Background::SystemWallpaper,
            "image" => Background::Image {
                path: json::payload(&p, "path")?,
            },
            other => return Err(D::Error::custom(format!("unknown background {other:?}"))),
        })
    }
}

/// The last colour, gradient, wallpaper and image chosen, so switching the background type
/// brings each one back.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundChoices {
    pub color: Color,
    pub gradient: Vec<Color>,
    pub wallpaper: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

impl Default for BackgroundChoices {
    fn default() -> Self {
        Self {
            color: Color::new(0x47 as f64 / 255.0, 0x76 as f64 / 255.0, 0xE6 as f64 / 255.0, 1.0),
            gradient: crate::color_science::default_gradient(),
            wallpaper: "Aurora".into(),
            image: None,
        }
    }
}

lenient!(BackgroundChoices {
    color: "color",
    gradient: "gradient",
    wallpaper: "wallpaper",
    image: "image",
});

impl BackgroundChoices {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Remembers `background` as the choice for its type.
    pub fn remember(&mut self, background: &Background) {
        match background {
            Background::Color(c) => self.color = *c,
            Background::Gradient { colors, .. } if !colors.is_empty() => {
                self.gradient = colors.clone()
            }
            Background::Wallpaper(name) => self.wallpaper = name.clone(),
            Background::Image { path } if !path.is_empty() => self.image = Some(path.clone()),
            _ => {}
        }
    }

    pub fn color(&self) -> Background {
        Background::Color(self.color)
    }

    pub fn gradient(&self) -> Background {
        Background::Gradient {
            colors: self.gradient.clone(),
            angle: 45.0,
        }
    }

    pub fn wallpaper(&self) -> Background {
        Background::Wallpaper(self.wallpaper.clone())
    }

    /// The last image; an empty path when none was chosen yet.
    pub fn image(&self) -> Background {
        Background::Image {
            path: self.image.clone().unwrap_or_default(),
        }
    }
}

fn centre() -> Point {
    Point::new(0.5, 0.5)
}

/// The inset: a coloured plate just behind the screen, showing around its edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Border {
    pub is_visible: bool,
    /// Thickness in recording points.
    pub size: f64,
    pub color: Color,
    pub opacity: f64,
    /// Where the screen sits on the plate (0.5, 0.5 = centred).
    #[serde(default = "centre")]
    pub origin: Point,
}

impl Default for Border {
    fn default() -> Self {
        let d = model::BorderStyle::default();
        Self {
            is_visible: d.is_visible,
            size: d.size,
            color: d.color,
            opacity: d.opacity,
            origin: d.origin,
        }
    }
}

/// A device mockup around the screen.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFrameStyle {
    pub is_enabled: bool,
    /// `"Name Finish"`; `None` picks the closest device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Sound played at clicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClickSound {
    #[default]
    None,
    /// A plain mouse. Older projects' synthesized sounds (classic, MX Master, clicky mouse)
    /// come back as it.
    #[serde(alias = "classic", alias = "mxMaster", alias = "clickyMouse")]
    Mouse,
    /// A clicky mouse.
    Clicky,
    /// An Apple Magic Mouse; older projects' soft sounds come back as it.
    #[serde(alias = "soft", alias = "softMouse")]
    MagicMouse,
}

impl ClickSound {
    /// The recordings it plays, if any.
    pub fn set(self) -> Option<crate::click_sounds::SoundSet> {
        use crate::click_sounds::SoundSet;
        match self {
            ClickSound::None => None,
            ClickSound::Mouse => Some(SoundSet::Mouse),
            ClickSound::Clicky => Some(SoundSet::Clicky),
            ClickSound::MagicMouse => Some(SoundSet::MagicMouse),
        }
    }
}

/// How the cursor looks and moves.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorStyle {
    pub is_visible: bool,
    /// Cursor height in recording pixels.
    pub size: f64,
    pub theme: CursorTheme,
    pub always_pointer: bool,
    pub smoothing: bool,
    pub spring: SpringParams,
    pub hide_when_idle: bool,
    pub idle_delay: f64,
    pub loop_before_end: f64,
    pub stop_movement_at_end: f64,
    pub shake_threshold: f64,
    pub click_effect: ClickEffect,
    pub click_sound: ClickSound,
    pub click_volume: f64,
    pub optimize_cursor_changes: bool,
    pub rotation_mode: RotationMode,
    pub tilt_amount: f64,
    /// Degrees.
    pub base_rotation: f64,
    /// Keep the cursor in sync with hovers (on unless turned off).
    #[serde(skip_serializing_if = "is_true")]
    pub sync_hovers: bool,
}

impl Default for CursorStyle {
    fn default() -> Self {
        let d = model::CursorStyle::default();
        Self {
            is_visible: d.is_visible,
            size: d.size,
            theme: d.theme,
            always_pointer: d.always_pointer,
            smoothing: d.smoothing,
            spring: d.spring,
            hide_when_idle: d.hide_when_idle,
            idle_delay: d.idle_delay,
            loop_before_end: d.loop_before_end,
            stop_movement_at_end: d.stop_movement_at_end,
            shake_threshold: d.shake_threshold,
            click_effect: d.click_effect,
            click_sound: ClickSound::None,
            click_volume: 0.25,
            optimize_cursor_changes: d.optimize_cursor_changes,
            sync_hovers: d.sync_hovers,
            rotation_mode: d.rotation_mode,
            tilt_amount: d.tilt_amount,
            base_rotation: d.base_rotation,
        }
    }
}

lenient!(
    CursorStyle {
        is_visible: "isVisible",
        size: "size",
        theme: "theme",
        always_pointer: "alwaysPointer",
        smoothing: "smoothing",
        spring: "spring",
        hide_when_idle: "hideWhenIdle",
        idle_delay: "idleDelay",
        loop_before_end: "loopBeforeEnd",
        stop_movement_at_end: "stopMovementAtEnd",
        shake_threshold: "shakeThreshold",
        click_effect: "clickEffect",
        click_sound: "clickSound",
        click_volume: "clickVolume",
        optimize_cursor_changes: "optimizeCursorChanges",
        sync_hovers: "syncHovers",
        rotation_mode: "rotationMode",
        tilt_amount: "tiltAmount",
        base_rotation: "baseRotation",
    },
    |v, f| {
        // Older projects stored a multiplier around 1.5.
        if v.size < 10.0 {
            v.size *= 32.0;
        }
        // Rotation is always on now; a zero tilt stands for the old switch turned off.
        if f.get::<bool>("rotateWithMotion") == Some(false)
            && v.rotation_mode == RotationMode::Tilt
        {
            v.tilt_amount = 0.0;
        }
    }
);

/// How zooms behave.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomStyle {
    pub auto_zoom: bool,
    pub spring: SpringParams,
    pub motion_blur: f64,
    pub start_early: bool,
    pub avoid_empty_area: bool,
}

impl Default for ZoomStyle {
    fn default() -> Self {
        let d = model::ZoomStyle::default();
        Self {
            auto_zoom: d.auto_zoom,
            spring: d.spring,
            motion_blur: d.motion_blur,
            start_early: d.start_early,
            avoid_empty_area: d.avoid_empty_area,
        }
    }
}

/// Side-by-side camera layout settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitOptions {
    pub direction: SplitDirection,
    /// The screen's share of the frame; `None` = automatic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_share: Option<f64>,
    pub flip: bool,
    pub padded: bool,
}

impl Default for SplitOptions {
    fn default() -> Self {
        let d = model::SplitStyle::default();
        Self {
            direction: d.direction,
            screen_share: d.screen_share,
            flip: d.flip,
            padded: d.padded,
        }
    }
}

/// Cut-out camera layout settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CutoutOptions {
    /// Horizontal anchor, 0 left … 1 right.
    pub x: f64,
    /// Size as a fraction of the frame's shorter side.
    pub size: f64,
    /// Matte edge softness.
    pub softness: f64,
    /// Scale while the screen is zoomed (1 = unchanged).
    pub zoomed_scale: f64,
    /// How far the matte edge is pulled in, in 1080p pixels.
    pub edge_inset: f64,
}

impl Default for CutoutOptions {
    fn default() -> Self {
        let d = model::CutoutStyle::default();
        Self {
            x: d.x,
            size: d.size,
            softness: 0.2,
            zoomed_scale: d.zoomed_scale,
            edge_inset: d.edge_inset,
        }
    }
}

/// Built-in camera colour looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CameraLook {
    #[default]
    None,
    Studio,
    Cinema,
    Film,
    Golden,
    Cream,
    Terra,
    Moody,
    Arctic,
    Neon,
    Punch,
    Fade,
    Mono,
}

/// How the camera is shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraStyle {
    pub is_visible: bool,
    pub default_layout: CameraLayout,
    pub position: Point,
    pub aspect: CameraAspect,
    pub size: f64,
    pub zoomed_scale: f64,
    pub roundness: f64,
    pub mirror: bool,
    pub split: SplitOptions,
    pub cutout: CutoutOptions,
    pub face_tracking: bool,
    pub hide_during_silence: f64,
    pub look: CameraLook,
    /// A `.cube` file used instead of `look`.
    #[serde(rename = "customLUT", skip_serializing_if = "Option::is_none")]
    pub custom_lut: Option<String>,
    pub lut_intensity: f64,
    pub sharpen: f64,
    /// The part of the webcam's picture shown, normalized to it.
    #[serde(skip_serializing_if = "is_full")]
    pub crop: Rect,
    /// Camera delay (ms), −200…200.
    #[serde(skip_serializing_if = "is_zero")]
    pub delay_ms: f64,
}

impl Default for CameraStyle {
    fn default() -> Self {
        let d = model::CameraStyle::default();
        Self {
            is_visible: d.is_visible,
            default_layout: d.default_layout,
            position: d.position,
            aspect: d.aspect,
            size: d.size,
            zoomed_scale: d.zoomed_scale,
            roundness: d.roundness,
            mirror: d.mirror,
            split: SplitOptions::default(),
            cutout: CutoutOptions::default(),
            face_tracking: d.face_tracking,
            hide_during_silence: d.hide_during_silence,
            look: CameraLook::None,
            custom_lut: None,
            lut_intensity: d.lut_intensity,
            sharpen: d.sharpen,
            crop: d.crop,
            delay_ms: d.delay * 1000.0,
        }
    }
}

lenient!(
    CameraStyle {
        is_visible: "isVisible",
        default_layout: "defaultLayout",
        position: "position",
        aspect: "aspect",
        size: "size",
        zoomed_scale: "zoomedScale",
        roundness: "roundness",
        mirror: "mirror",
        split: "split",
        cutout: "cutout",
        face_tracking: "faceTracking",
        hide_during_silence: "hideDuringSilence",
        look: "look",
        custom_lut: "customLUT",
        lut_intensity: "lutIntensity",
        sharpen: "sharpen",
        crop: "crop",
        delay_ms: "delayMs",
    },
    |v, f| {
        // Older projects: a corner instead of a position, and roundness where 1 meant a circle.
        if f.get::<Point>("position").is_none()
            && let Some(corner) = f.get::<String>("corner")
        {
            v.position = Point::new(
                if corner.ends_with("Left") { 0.0 } else { 1.0 },
                if corner.starts_with("top") { 0.0 } else { 1.0 },
            );
            if let Some(r) = f.get::<f64>("roundness") {
                v.roundness = r * 0.5;
            }
        }
        // Older projects: one zoomed size for the overlay and the cut-out.
        if f
            .get::<serde_json::Map<String, serde_json::Value>>("cutout")
            .is_some_and(|c| !c.contains_key("zoomedScale"))
        {
            v.cutout.zoomed_scale = v.zoomed_scale;
        }
        // Older projects could hide the camera with the default layout; that is the visibility
        // switch now.
        if v.default_layout == CameraLayout::Hidden {
            v.default_layout = CameraLayout::Bubble;
            v.is_visible = false;
        }
    }
);

/// How the microphone is processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MicPreset {
    /// The microphone as recorded.
    Off,
    /// Resampled to 48 kHz and peak-normalized to −6 dB.
    #[default]
    Standard,
    /// Standard, levelled to a consistent loud volume with peaks under −1 dB.
    Loud,
    /// Standard plus noise removal.
    NoiseReduction,
    /// Noise removal, rumble filter, de-essing, leveling and a limiter.
    Podcast,
}

/// Volumes and audio processing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStyle {
    pub mute_microphone: bool,
    pub mute_system: bool,
    pub mic_preset: MicPreset,
    /// A file in the music folder, or an absolute path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music: Option<String>,
    /// Background audio volume, 0…1.
    pub music_volume: f64,
    pub mute_music: bool,
    /// The microphone (key sounds) silent while sped-up typing plays.
    #[serde(rename = "muteTypingSpeedUps", skip_serializing_if = "std::ops::Not::not")]
    pub mute_typing: bool,
}

impl Default for AudioStyle {
    fn default() -> Self {
        Self {
            mute_microphone: false,
            mute_system: false,
            mic_preset: MicPreset::Standard,
            music: None,
            music_volume: 0.05,
            mute_music: false,
            mute_typing: false,
        }
    }
}

lenient!(
    AudioStyle {
        mute_microphone: "muteMicrophone",
        mute_system: "muteSystem",
        mic_preset: "micPreset",
        music: "music",
        music_volume: "musicVolume",
        mute_music: "muteMusic",
        mute_typing: "muteTypingSpeedUps",
    },
    |v, f| {
        // Older projects had separate noise and normalize switches.
        if f.get::<MicPreset>("micPreset").is_none() && f.get::<bool>("reduceNoise") == Some(true) {
            v.mic_preset = MicPreset::NoiseReduction;
        }
    }
);

/// How keyboard shortcuts are shown.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeystrokeStyle {
    pub is_visible: bool,
    /// Also show single keys pressed without modifiers.
    pub show_single_keys: bool,
    /// Key height as a fraction of the output height, 0.075…0.25.
    pub size: f64,
}

impl Default for KeystrokeStyle {
    fn default() -> Self {
        let d = model::KeystrokeStyle::default();
        Self {
            is_visible: d.is_visible,
            show_single_keys: d.show_single_keys,
            size: d.size,
        }
    }
}

lenient!(
    KeystrokeStyle {
        is_visible: "isVisible",
        show_single_keys: "showSingleKeys",
        size: "size",
    },
    |v, f| {
        // Older projects sized a text badge by the shorter side and could show typed text.
        if f.get::<OverlayPosition>("position").is_some() {
            v.size = model::KeystrokeStyle::default().size;
            if f.get::<bool>("showSingleKeys").is_none() {
                v.show_single_keys = f.get::<bool>("onlyShortcuts") == Some(false);
            }
        }
        v.size = v.size.clamp(0.075, 0.25);
    }
);

/// Caption typefaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionFont {
    #[default]
    Sans,
    Serif,
    Mono,
}

/// How captions are shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionStyle {
    pub is_visible: bool,
    /// Where the box sits in the inset stage, 0…1 per axis; `(0.5, 1)` is the bottom.
    pub position: Point,
    /// Font size as a fraction of the frame's shorter side, 0.05…0.125.
    pub size: f64,
    /// Speech recognition locale, e.g. `"en-US"`.
    pub locale: String,
    pub font: CaptionFont,
    pub theme: CaptionTheme,
    pub reveal: CaptionReveal,
    pub growth: CaptionGrowth,
    pub entrance: CaptionEntrance,
    /// Show `[music]`-style sound labels.
    pub show_sound_labels: bool,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        let d = model::CaptionStyle::default();
        Self {
            is_visible: d.is_visible,
            position: d.position,
            size: d.size,
            locale: "en-US".into(),
            font: CaptionFont::Sans,
            theme: d.theme,
            reveal: d.reveal,
            growth: d.growth,
            entrance: d.entrance,
            show_sound_labels: false,
        }
    }
}

lenient!(
    CaptionStyle {
        is_visible: "isVisible",
        position: "position",
        size: "size",
        locale: "locale",
        font: "font",
        theme: "theme",
        reveal: "reveal",
        growth: "growth",
        entrance: "entrance",
        show_sound_labels: "showSoundLabels",
    },
    |v, f| {
        // Older projects stored "bottom", "center" or "top".
        if let Some(old) = f.get::<OverlayPosition>("position") {
            v.position = match old {
                OverlayPosition::Top => Point::new(0.5, 0.0),
                OverlayPosition::Center => Point::new(0.5, 0.5),
                OverlayPosition::Bottom => Point::new(0.5, 1.0),
            };
        }
        v.position = Point::new(v.position.x.clamp(0.0, 1.0), v.position.y.clamp(0.0, 1.0));
        v.size = v.size.clamp(0.05, 0.125);
    }
);

/// The visual treatment of the whole composition.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleConfig {
    pub background: Background,
    /// The other background types' last choices.
    #[serde(skip_serializing_if = "BackgroundChoices::is_default")]
    pub background_choices: BackgroundChoices,
    pub background_blur: f64,
    /// The screen area's short side is the frame's divided by `1 + 2 × padding`.
    pub padding: f64,
    /// Corner radius in recording points.
    pub corner_radius: f64,
    pub shadow: f64,
    pub shadow_mode: ShadowMode,
    pub shadow_blur: f64,
    pub shadow_distance: f64,
    /// Degrees; 90 = straight down.
    pub shadow_angle: f64,
    pub border: Border,
    /// Pixels trimmed from each edge of the screen video.
    pub inset: f64,
    /// The part of the screen video shown, normalized to it.
    #[serde(skip_serializing_if = "is_full")]
    pub crop: Rect,
    pub aspect: AspectChoice,
    pub device: DeviceFrameStyle,
    pub cursor: CursorStyle,
    pub zoom: ZoomStyle,
    pub camera: CameraStyle,
    pub audio: AudioStyle,
    pub keystrokes: KeystrokeStyle,
    pub captions: CaptionStyle,
}

impl Default for StyleConfig {
    fn default() -> Self {
        let f = model::FrameStyle::default();
        Self {
            background: Background::default(),
            background_choices: BackgroundChoices::default(),
            background_blur: 0.0,
            padding: f.padding,
            corner_radius: f.corner_radius,
            shadow: f.shadow,
            shadow_mode: f.shadow_mode,
            shadow_blur: f.shadow_blur,
            shadow_distance: f.shadow_distance,
            shadow_angle: f.shadow_angle,
            border: Border::default(),
            inset: f.inset,
            crop: f.crop,
            aspect: f.aspect,
            device: DeviceFrameStyle::default(),
            cursor: CursorStyle::default(),
            zoom: ZoomStyle::default(),
            camera: CameraStyle::default(),
            audio: AudioStyle::default(),
            keystrokes: KeystrokeStyle::default(),
            captions: CaptionStyle::default(),
        }
    }
}

lenient!(
    StyleConfig {
        background: "background",
        background_choices: "backgroundChoices",
        background_blur: "backgroundBlur",
        padding: "padding",
        corner_radius: "cornerRadius",
        shadow: "shadow",
        shadow_mode: "shadowMode",
        shadow_blur: "shadowBlur",
        shadow_distance: "shadowDistance",
        shadow_angle: "shadowAngle",
        border: "border",
        inset: "inset",
        crop: "crop",
        aspect: "aspect",
        device: "device",
        cursor: "cursor",
        zoom: "zoom",
        camera: "camera",
        audio: "audio",
        keystrokes: "keystrokes",
        captions: "captions",
    },
    |v, _f| {
        // Older projects stored the radius as a fraction of the screen size.
        if v.corner_radius < 1.0 {
            v.corner_radius = model::FrameStyle::default().corner_radius;
        }
    }
);

fn is_true(v: &bool) -> bool {
    *v
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// Whether a crop shows the whole recording.
fn is_full(r: &Rect) -> bool {
    *r == Rect::new(0.0, 0.0, 1.0, 1.0)
}

/// `r` kept inside the recording and at least 1 % of it each way.
pub fn sane_crop(r: Rect) -> Rect {
    let w = r.w.clamp(0.01, 1.0);
    let h = r.h.clamp(0.01, 1.0);
    Rect::new(r.x.clamp(0.0, 1.0 - w), r.y.clamp(0.0, 1.0 - h), w, h)
}

impl StyleConfig {
    /// The style as the motion simulation and scene read it.
    pub fn to_model(&self) -> model::Style {
        let c = &self.cursor;
        let cam = &self.camera;
        model::Style {
            zoom: model::ZoomStyle {
                spring: self.zoom.spring,
                start_early: self.zoom.start_early,
                avoid_empty_area: self.zoom.avoid_empty_area,
                auto_zoom: self.zoom.auto_zoom,
                motion_blur: self.zoom.motion_blur,
            },
            cursor: model::CursorStyle {
                is_visible: c.is_visible,
                smoothing: c.smoothing,
                spring: c.spring,
                hide_when_idle: c.hide_when_idle,
                idle_delay: c.idle_delay,
                loop_before_end: c.loop_before_end,
                stop_movement_at_end: c.stop_movement_at_end,
                shake_threshold: c.shake_threshold,
                optimize_cursor_changes: c.optimize_cursor_changes,
                sync_hovers: c.sync_hovers,
                rotation_mode: c.rotation_mode,
                tilt_amount: c.tilt_amount,
                base_rotation: c.base_rotation,
                theme: c.theme,
                always_pointer: c.always_pointer,
                size: c.size,
                click_effect: c.click_effect,
            },
            camera: model::CameraStyle {
                is_visible: cam.is_visible,
                default_layout: cam.default_layout,
                position: cam.position,
                aspect: cam.aspect,
                size: cam.size,
                zoomed_scale: cam.zoomed_scale,
                roundness: cam.roundness,
                split: model::SplitStyle {
                    direction: cam.split.direction,
                    screen_share: cam.split.screen_share,
                    flip: cam.split.flip,
                    padded: cam.split.padded,
                },
                cutout: model::CutoutStyle {
                    x: cam.cutout.x,
                    size: cam.cutout.size,
                    zoomed_scale: cam.cutout.zoomed_scale,
                    edge_inset: cam.cutout.edge_inset,
                },
                hide_during_silence: cam.hide_during_silence,
                mirror: cam.mirror,
                face_tracking: cam.face_tracking,
                cutout_softness: cam.cutout.softness,
                has_look: cam.look != CameraLook::None || cam.custom_lut.is_some(),
                lut_intensity: cam.lut_intensity,
                sharpen: cam.sharpen,
                crop: sane_crop(cam.crop),
                delay: cam.delay_ms.clamp(-200.0, 200.0) / 1000.0,
            },
            frame: model::FrameStyle {
                padding: self.padding,
                corner_radius: self.corner_radius,
                shadow: self.shadow,
                shadow_blur: self.shadow_blur,
                shadow_distance: self.shadow_distance,
                shadow_angle: self.shadow_angle,
                shadow_mode: self.shadow_mode,
                border: model::BorderStyle {
                    is_visible: self.border.is_visible,
                    size: self.border.size,
                    color: self.border.color,
                    opacity: self.border.opacity,
                    origin: self.border.origin,
                },
                inset: self.inset,
                crop: sane_crop(self.crop),
                aspect: self.aspect,
            },
            captions: model::CaptionStyle {
                is_visible: self.captions.is_visible,
                position: self.captions.position,
                size: self.captions.size,
                reveal: self.captions.reveal,
                growth: self.captions.growth,
                entrance: self.captions.entrance,
                theme: self.captions.theme,
            },
            keystrokes: model::KeystrokeStyle {
                is_visible: self.keystrokes.is_visible,
                show_single_keys: self.keystrokes.show_single_keys,
                size: self.keystrokes.size,
            },
        }
    }
}
