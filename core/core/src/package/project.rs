//! `project.json`: the editable state of a project.
//!
//! All time ranges are in source time (seconds of the raw recording), so cutting or changing
//! speed never shifts zooms, captions or overlays.

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;

use super::json::{self, Timestamp, uuid_upper};
use super::style::StyleConfig;
use crate::captions;
use crate::geometry::{Point, Rect};
use crate::model::{self, CameraLayout, Color, MaskKind, Presentation, ZoomMode};
use crate::timeline;

/// A project as stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StoredProject")]
pub struct Project {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub style: StyleConfig,
    pub clips: Vec<Clip>,
    pub zooms: Vec<ZoomRange>,
    pub camera_layouts: Vec<CameraLayoutRange>,
    pub masks: Vec<MaskRange>,
    pub texts: Vec<TextOverlay>,
    pub captions: Vec<CaptionSegment>,
    /// Spoken words with timings; when present, captions are built from it.
    pub transcript: Vec<TranscriptWord>,
    pub voiceovers: Vec<Voiceover>,
    /// Typing speed-up suggestions applied or dismissed, by their start (source ms), so
    /// they're not suggested again.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub resolved_typing: BTreeSet<i64>,
    /// Shortcuts hidden from the keystroke overlay, by their first press (source ms).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub hidden_shortcuts: BTreeSet<i64>,
}

/// `project.json` as read: only the identity is required, so older files open.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredProject {
    #[serde(with = "uuid_upper")]
    id: Uuid,
    name: String,
    created_at: Timestamp,
    updated_at: Option<Timestamp>,
    #[serde(default)]
    style: StyleConfig,
    #[serde(default)]
    clips: Vec<Clip>,
    #[serde(default)]
    zooms: Vec<ZoomRange>,
    #[serde(default)]
    camera_layouts: Vec<CameraLayoutRange>,
    #[serde(default)]
    masks: Vec<MaskRange>,
    #[serde(default)]
    texts: Vec<TextOverlay>,
    #[serde(default)]
    captions: Vec<CaptionSegment>,
    #[serde(default)]
    transcript: Vec<TranscriptWord>,
    #[serde(default)]
    voiceovers: Vec<Voiceover>,
    #[serde(default)]
    resolved_typing: BTreeSet<i64>,
    #[serde(default)]
    hidden_shortcuts: BTreeSet<i64>,
}

impl From<StoredProject> for Project {
    fn from(p: StoredProject) -> Self {
        Project {
            id: p.id,
            name: p.name,
            created_at: p.created_at,
            updated_at: p.updated_at.unwrap_or(p.created_at),
            style: p.style,
            clips: p.clips,
            zooms: p.zooms,
            camera_layouts: p.camera_layouts,
            masks: p.masks,
            texts: p.texts,
            captions: p.captions,
            transcript: p.transcript,
            voiceovers: p.voiceovers,
            resolved_typing: p.resolved_typing,
            hidden_shortcuts: p.hidden_shortcuts,
        }
    }
}

impl Project {
    /// A new project showing the whole recording once.
    pub fn new(name: impl Into<String>, style: StyleConfig, duration: f64) -> Self {
        let now = Timestamp::now();
        Project {
            id: Uuid::new_v4(),
            name: name.into(),
            created_at: now,
            updated_at: now,
            style,
            clips: vec![Clip::new(0.0, duration)],
            zooms: Vec::new(),
            camera_layouts: Vec::new(),
            masks: Vec::new(),
            texts: Vec::new(),
            captions: Vec::new(),
            transcript: Vec::new(),
            voiceovers: Vec::new(),
            resolved_typing: BTreeSet::new(),
            hidden_shortcuts: BTreeSet::new(),
        }
    }

    /// The parts of the project the motion simulation and scene read.
    pub fn to_model(&self) -> model::Project {
        model::Project {
            style: self.style.to_model(),
            clips: self.clips.iter().map(Clip::to_model).collect(),
            zooms: self.zooms.iter().map(ZoomRange::to_model).collect(),
            camera_layouts: self
                .camera_layouts
                .iter()
                .map(|l| model::CameraLayoutRange {
                    start: l.start,
                    end: l.end,
                    layout: l.layout,
                    is_enabled: l.is_enabled,
                    position: l.position,
                    cutout_x: l.cutout_x,
                })
                .collect(),
            masks: self
                .masks
                .iter()
                .map(|m| model::Mask {
                    start: m.start,
                    end: m.end,
                    kind: m.kind,
                    rect: m.rect,
                    is_enabled: m.is_enabled,
                    opacity: m.opacity,
                })
                .collect(),
            text_overlays: self
                .texts
                .iter()
                .map(|t| model::TextOverlay {
                    start: t.start,
                    end: t.end,
                    text: t.text.clone(),
                    position: t.position,
                    size: t.size,
                    color: t.color,
                    shows_background: t.shows_background,
                })
                .collect(),
            hidden_shortcuts: self.hidden_shortcuts.clone(),
        }
    }
}

fn yes() -> bool {
    true
}

fn one() -> f64 {
    1.0
}

fn half() -> f64 {
    0.5
}

/// A flag the Mac app reads with `try?`: anything but a boolean counts as `true`.
fn lenient_true<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(bool::deserialize(Value::deserialize(d)?).unwrap_or(true))
}

/// A kept piece of the recording, played at `speed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    #[serde(default = "one")]
    pub speed: f64,
    /// Microphone volume.
    #[serde(default = "one")]
    pub volume: f64,
    #[serde(default = "one")]
    pub system_volume: f64,
    #[serde(default)]
    pub hide_cursor: bool,
    /// Show the raw pointer movement, without smoothing.
    #[serde(default)]
    pub disable_smoothing: bool,
    /// Recording seconds trimmed off its start and end, restorable.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub trimmed_start: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub trimmed_end: f64,
}

fn is_zero(x: &f64) -> bool {
    *x == 0.0
}

impl Clip {
    /// A clip at normal speed and volume, with a fresh id.
    pub fn new(start: f64, end: f64) -> Self {
        Self::from_model(&timeline::Clip::new(start, end))
    }

    /// The timeline clip.
    pub fn to_model(&self) -> timeline::Clip {
        timeline::Clip {
            id: self.id,
            start: self.start,
            end: self.end,
            speed: self.speed,
            volume: self.volume,
            system_volume: self.system_volume,
            hide_cursor: self.hide_cursor,
            disable_smoothing: self.disable_smoothing,
            trimmed_start: self.trimmed_start,
            trimmed_end: self.trimmed_end,
        }
    }

    /// The stored form of a timeline clip.
    pub fn from_model(c: &timeline::Clip) -> Self {
        Clip {
            id: c.id,
            start: c.start,
            end: c.end,
            speed: c.speed,
            volume: c.volume,
            system_volume: c.system_volume,
            hide_cursor: c.hide_cursor,
            disable_smoothing: c.disable_smoothing,
            trimmed_start: c.trimmed_start,
            trimmed_end: c.trimmed_end,
        }
    }
}

/// `{"followCursor": {}}` or `{"manual": {"_0": [x, y]}}`.
impl Serialize for ZoomMode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            ZoomMode::FollowCursor => json::write_case(s, "followCursor", serde_json::json!({})),
            ZoomMode::Manual(p) => json::write_case(s, "manual", json::unlabelled(p)?),
        }
    }
}

impl<'de> Deserialize<'de> for ZoomMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let (name, p) = json::enum_case(d)?;
        match name.as_str() {
            "followCursor" => Ok(ZoomMode::FollowCursor),
            "manual" => Ok(ZoomMode::Manual(json::payload::<Point, _>(&p, "_0")?)),
            other => Err(D::Error::custom(format!("unknown zoom mode {other:?}"))),
        }
    }
}

fn two() -> f64 {
    2.0
}

fn loupe_radius() -> f64 {
    0.35
}

/// A zoom over a range of source time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomRange {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    #[serde(default = "two")]
    pub scale: f64,
    #[serde(default)]
    pub mode: ZoomMode,
    /// Created by auto-zoom rather than the user.
    #[serde(default)]
    pub is_auto: bool,
    #[serde(default = "yes")]
    pub is_enabled: bool,
    #[serde(default)]
    pub presentation: Presentation,
    /// Loupe size, 0.25…0.75.
    #[serde(default = "loupe_radius")]
    pub loupe_radius: f64,
    /// Snap instead of animating (classic zooms only).
    #[serde(default)]
    pub is_instant: bool,
    /// The manual point kept while the zoom follows the cursor, for switching back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_point: Option<Point>,
}

impl ZoomRange {
    /// The model zoom.
    pub fn to_model(&self) -> model::ZoomRange {
        model::ZoomRange {
            id: self.id,
            start: self.start,
            end: self.end,
            scale: self.scale,
            mode: self.mode,
            is_enabled: self.is_enabled,
            presentation: self.presentation,
            loupe_radius: self.loupe_radius,
            is_instant: self.is_instant,
            is_automatic: self.is_auto,
        }
    }

    /// The stored form of a model zoom.
    pub fn from_model(z: &model::ZoomRange) -> Self {
        ZoomRange {
            id: z.id,
            start: z.start,
            end: z.end,
            scale: z.scale,
            mode: z.mode,
            is_auto: z.is_automatic,
            is_enabled: z.is_enabled,
            presentation: z.presentation,
            loupe_radius: z.loupe_radius,
            is_instant: z.is_instant,
            manual_point: None,
        }
    }

    /// The manual point: the current one, else the one kept from before, else the centre.
    pub fn manual_target(&self) -> Point {
        match self.mode {
            ZoomMode::Manual(p) => p,
            ZoomMode::FollowCursor => self.manual_point.unwrap_or(Point::new(0.5, 0.5)),
        }
    }

    /// Switches between following the cursor and the manual point, keeping that point.
    pub fn set_manual(&mut self, manual: bool) {
        let point = self.manual_target();
        self.manual_point = Some(point);
        self.mode = if manual {
            ZoomMode::Manual(point)
        } else {
            ZoomMode::FollowCursor
        };
    }
}

/// A camera layout over a range of source time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraLayoutRange {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub layout: CameraLayout,
    /// Disabled ranges stay on the timeline but have no effect.
    #[serde(default = "yes", deserialize_with = "lenient_true")]
    pub is_enabled: bool,
    /// Overlay position for this item; `None` = the camera style's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Point>,
    /// Cut-out horizontal anchor for this item; `None` = the camera style's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutout_x: Option<f64>,
}

/// A blur or highlight region over a range of source time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskRange {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub kind: MaskKind,
    /// Normalized to the screen, top-left origin.
    pub rect: Rect,
    #[serde(default = "yes", deserialize_with = "lenient_true")]
    pub is_enabled: bool,
    /// How dark a highlight dims everything around it, 0.1…0.9.
    #[serde(default = "half")]
    pub opacity: f64,
}

/// Free text over a range of source time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextOverlay {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Centre, normalized to the output frame.
    pub position: Point,
    /// Font size as a fraction of the output height.
    pub size: f64,
    pub color: Color,
    pub shows_background: bool,
}

/// A caption shown over a range of source time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionSegment {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub text: String,
}

impl CaptionSegment {
    /// The caption as the caption functions take it.
    pub fn to_core(&self) -> captions::CaptionSegment {
        captions::CaptionSegment {
            start: self.start,
            end: self.end,
            text: self.text.clone(),
        }
    }
}

/// One spoken word of the transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptWord {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Removed from the video (the time it spans is cut).
    pub is_deleted: bool,
    /// Kept in the video but left out of captions.
    pub is_hidden: bool,
}

impl TranscriptWord {
    /// The word as the caption functions take it.
    pub fn to_core(&self) -> captions::TranscriptWord {
        captions::TranscriptWord {
            start: self.start,
            end: self.end,
            text: self.text.clone(),
            is_deleted: self.is_deleted,
            is_hidden: self.is_hidden,
        }
    }
}

/// How a voiceover stays in place when the timeline is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VoiceoverAttachment {
    /// Stays with the moment of the recording it was recorded over.
    #[default]
    Synchronized,
    /// Stays at the same place in the output.
    Independent,
}

/// Narration recorded over the timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Voiceover {
    #[serde(with = "uuid_upper")]
    pub id: Uuid,
    /// Source time it was recorded at (synchronized placement).
    pub start: f64,
    pub end: f64,
    /// Output time it was recorded at (independent placement).
    pub output_start: f64,
    pub duration: f64,
    /// Audio file, relative to the package.
    pub file: String,
    pub volume: f64,
    pub attachment: VoiceoverAttachment,
    /// Silence the original microphone while it plays.
    pub mute_original: bool,
}
