//! Editing a project: undo and redo, the timeline selection, adding, moving, resizing and
//! splitting items, the clipboard, clip operations, typing speed-ups and transcript edits.
//!
//! This is the editor of the Mac app (`EditorModel`) without its UI, so every platform edits
//! a project the same way. Times are source seconds unless a name says otherwise; the UI turns
//! the playhead's output time into source time with [`Editor::timeline`].

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::auto_edits::{
    AutoZoomOptions, auto_zooms, detect_typing,
};
use crate::captions::{
    self, CUT_PADDING, PAUSE_KEEP, PAUSE_THRESHOLD, cut_ranges, is_filler, pause_cuts,
    remove_ranges, restore_range, RecognizedWord,
};
use crate::geometry::{Point, Rect, Size};
use crate::model::{CameraLayout, MaskKind, Presentation, ZoomMode};
use crate::package::InputEvents;
use crate::package::project::{
    CameraLayoutRange, CaptionSegment, Clip, MaskRange, Project, TextOverlay, TranscriptWord,
    ZoomRange,
};
use crate::timeline::{self, TimeRange, Timeline};

/// Frames per second edits snap to.
pub const EDIT_FPS: f64 = 60.0;
/// Most undo steps kept.
const UNDO_LIMIT: usize = 200;
/// Edits with the same label this close together (a slider drag) are one undo step.
const COALESCE: Duration = Duration::from_secs(1);
/// Shortest part a clip can be split into (s).
const MIN_CLIP_PART: f64 = 0.1;
/// A trim leaves a clip at least this long (recording seconds).
pub const MIN_TRIMMED_CLIP: f64 = 0.3;
/// What a cut too near an edge says (Screen Studio's words).
const TOO_SHORT: &str = "The part you want to cut is too short";

/// The kinds of range tracks on the timeline (the clips track is separate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrackKind {
    Zoom,
    Layout,
    Mask,
    Text,
    Caption,
    Voiceover,
}

impl TrackKind {
    pub fn title(self) -> &'static str {
        match self {
            TrackKind::Zoom => "Zoom",
            TrackKind::Layout => "Layout",
            TrackKind::Mask => "Mask",
            TrackKind::Text => "Text",
            TrackKind::Caption => "Caption",
            TrackKind::Voiceover => "Voiceover",
        }
    }

    /// Shortest length an item of this kind can have (s).
    pub fn min_duration(self) -> f64 {
        match self {
            TrackKind::Zoom | TrackKind::Voiceover => 0.1,
            TrackKind::Layout | TrackKind::Mask => 0.5,
            TrackKind::Text | TrackKind::Caption => 0.3,
        }
    }

    /// Length of a new item (s).
    pub fn default_duration(self) -> f64 {
        3.0
    }
}

/// Something selectable on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Item {
    Clip(Uuid),
    Zoom(Uuid),
    Layout(Uuid),
    Mask(Uuid),
    Text(Uuid),
    Caption(Uuid),
    Voiceover(Uuid),
}

impl Item {
    pub fn id(self) -> Uuid {
        match self {
            Item::Clip(id)
            | Item::Zoom(id)
            | Item::Layout(id)
            | Item::Mask(id)
            | Item::Text(id)
            | Item::Caption(id)
            | Item::Voiceover(id) => id,
        }
    }

    /// The track the item is on; `None` for clips.
    pub fn kind(self) -> Option<TrackKind> {
        Some(match self {
            Item::Zoom(_) => TrackKind::Zoom,
            Item::Layout(_) => TrackKind::Layout,
            Item::Mask(_) => TrackKind::Mask,
            Item::Text(_) => TrackKind::Text,
            Item::Caption(_) => TrackKind::Caption,
            Item::Voiceover(_) => TrackKind::Voiceover,
            Item::Clip(_) => return None,
        })
    }

    pub fn of(kind: TrackKind, id: Uuid) -> Item {
        match kind {
            TrackKind::Zoom => Item::Zoom(id),
            TrackKind::Layout => Item::Layout(id),
            TrackKind::Mask => Item::Mask(id),
            TrackKind::Text => Item::Text(id),
            TrackKind::Caption => Item::Caption(id),
            TrackKind::Voiceover => Item::Voiceover(id),
        }
    }
}

/// A copied item.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardItem {
    Zoom(ZoomRange),
    Layout(CameraLayoutRange),
    Mask(MaskRange),
    Text(TextOverlay),
}

impl ClipboardItem {
    fn range(&self) -> (f64, f64) {
        match self {
            ClipboardItem::Zoom(z) => (z.start, z.end),
            ClipboardItem::Layout(l) => (l.start, l.end),
            ClipboardItem::Mask(m) => (m.start, m.end),
            ClipboardItem::Text(t) => (t.start, t.end),
        }
    }
}

/// An item's range on its track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
}

struct UndoStep {
    label: String,
    project: Project,
    at: Instant,
}

/// An open project being edited.
pub struct Editor {
    project: Project,
    /// Length of the recording (s): items can't extend past it.
    recording_duration: f64,
    /// Whether the recording has pointer samples (zooms can follow the cursor).
    has_pointer: bool,
    undo: Vec<UndoStep>,
    redo: Vec<Project>,
    /// The focused item, shown in the inspector.
    pub selection: Option<Item>,
    /// Further items selected with ⌘/Ctrl-click.
    pub multi_selection: BTreeSet<Item>,
    clipboard: Vec<ClipboardItem>,
    /// Seconds of output visible across the timeline.
    pub timeline_window: f64,
    /// A short message for the user (e.g. "Not enough room here"), cleared by the UI.
    pub status: Option<String>,
    /// The zoom level for new zooms (the last one chosen).
    pub last_zoom_level: f64,
    /// How new zooms are presented (the last one chosen).
    pub last_zoom_presentation: Presentation,
    /// The loupe size for new zooms (the last one chosen).
    pub last_zoom_loupe_radius: f64,
    /// Whether new zooms snap (the last one chosen).
    pub last_zoom_instant: bool,
    /// The recording's size in pixels (new masks are 350 × 80 of them).
    pub recording_size: Size,
    /// Edits not yet saved.
    pub has_unsaved_changes: bool,
    /// Increases with every change of the project, for UIs to notice.
    revision: u64,
}

fn snap(t: f64) -> f64 {
    (t * EDIT_FPS).round() / EDIT_FPS
}

/// Where a new item goes for a press at `t` in free `gap` (Screen Studio's
/// `getNewInsertableRange`): `init` long from `t`, moved back to end at the next item if it
/// would run into it; the whole gap if that's shorter than `init`; nothing under `min`.
pub fn insertable(gap: TimeRange, t: f64, min: f64, init: f64) -> Option<TimeRange> {
    let room = gap.hi - gap.lo;
    if room < min - 1e-9 {
        return None;
    }
    if room < init {
        return Some(gap);
    }
    let a = t.clamp(gap.lo, gap.hi);
    Some(if a + init > gap.hi {
        TimeRange::new(gap.hi - init, gap.hi)
    } else {
        TimeRange::new(a, a + init)
    })
}

/// Where a new item goes when dragged out by `d` from a press that would place `ghost`
/// (Screen Studio's create drag): rightwards from its start, at least `min`; leftwards, its
/// start follows the pointer; kept in `gap`.
pub fn insertable_drag(gap: TimeRange, ghost: TimeRange, d: f64, min: f64) -> Option<TimeRange> {
    let (a, b) = if d >= 0.0 {
        (ghost.lo, (ghost.lo + d.max(min)).min(gap.hi))
    } else {
        ((ghost.lo + d).max(gap.lo), ghost.hi)
    };
    (b - a >= min - 1e-9).then(|| TimeRange::new(a, b))
}

/// [`insertable`] measured as Screen Studio measures it: lengths in playback seconds (a 3 s
/// zoom over a 2× clip spans 6 s of the recording). `gap` and `t` are source times.
pub fn insertable_on(tl: &Timeline, gap: TimeRange, t: f64, min: f64, init: f64) -> Option<TimeRange> {
    let out = |s: f64| tl.nearest_output_time(s);
    let r = insertable(TimeRange::new(out(gap.lo), out(gap.hi)), out(t), min, init)?;
    Some(to_source(tl, r, gap))
}

/// [`insertable_drag`] in playback seconds: `ghost` and `gap` in source time, `d` the drag on
/// the timeline.
pub fn insertable_drag_on(
    tl: &Timeline,
    gap: TimeRange,
    ghost: TimeRange,
    d: f64,
    min: f64,
) -> Option<TimeRange> {
    let out = |s: f64| tl.nearest_output_time(s);
    let r = insertable_drag(
        TimeRange::new(out(gap.lo), out(gap.hi)),
        TimeRange::new(out(ghost.lo), out(ghost.hi)),
        d,
        min,
    )?;
    Some(to_source(tl, r, gap))
}

/// Playback range `r` back in source time, kept in `gap`.
fn to_source(tl: &Timeline, r: TimeRange, gap: TimeRange) -> TimeRange {
    TimeRange::new(
        tl.source_time(r.lo).clamp(gap.lo, gap.hi),
        tl.source_time(r.hi).clamp(gap.lo, gap.hi),
    )
}

/// Marks words deleted where their time is no longer in the video and back where it is, as
/// Screen Studio works it out from the clips: trimming on the timeline deletes words too.
fn sync_deleted_words(p: &mut Project) {
    let clips = &p.clips;
    for w in &mut p.transcript {
        let mid = (w.start + w.end) / 2.0;
        w.is_deleted = !clips.iter().any(|c| c.start <= mid && mid < c.end);
    }
}

/// Removes zooms, layouts and masks left with neither end in a clip (after clips are removed).
fn drop_orphans(p: &mut Project) {
    let present = |t: f64| p.clips.iter().any(|c| t >= c.start - 1e-6 && t <= c.end + 1e-6);
    let keep: Vec<bool> = p.zooms.iter().map(|z| present(z.start) || present(z.end)).collect();
    let mut k = keep.into_iter();
    p.zooms.retain(|_| k.next().unwrap_or(true));
    let keep: Vec<bool> = p.camera_layouts.iter().map(|z| present(z.start) || present(z.end)).collect();
    let mut k = keep.into_iter();
    p.camera_layouts.retain(|_| k.next().unwrap_or(true));
    let keep: Vec<bool> = p.masks.iter().map(|z| present(z.start) || present(z.end)).collect();
    let mut k = keep.into_iter();
    p.masks.retain(|_| k.next().unwrap_or(true));
}

/// A typing suggestion's key: its start in source milliseconds.
/// How a run of typing is remembered as resolved: its start in milliseconds.
pub fn typing_key(lo: f64) -> i64 {
    (lo * 1000.0).round() as i64
}

/// Whether the clips can be split at both ends of `range` (each part at least the minimum).
fn can_speed_up(p: &Project, range: TimeRange) -> bool {
    let splittable = |s: f64| {
        p.clips
            .iter()
            .any(|c| s - c.start >= MIN_CLIP_PART && c.end - s >= MIN_CLIP_PART)
    };
    splittable(range.lo) && splittable(range.hi)
}

/// Splits the clips at both ends of `range`, plays the part between at `speed` and resolves
/// the suggestion.
fn speed_up(p: &mut Project, range: TimeRange, speed: f64) {
    let mut clips = to_model(&p.clips);
    timeline::split(&mut clips, range.lo);
    timeline::split(&mut clips, range.hi);
    p.clips = from_model(&clips);
    let mid = (range.lo + range.hi) / 2.0;
    if let Some(c) = p.clips.iter_mut().find(|c| c.start <= mid && mid < c.end) {
        c.speed = speed;
    }
    p.resolved_typing.insert(typing_key(range.lo));
}

fn to_model(clips: &[Clip]) -> Vec<timeline::Clip> {
    clips.iter().map(Clip::to_model).collect()
}

fn from_model(clips: &[timeline::Clip]) -> Vec<Clip> {
    clips.iter().map(Clip::from_model).collect()
}

fn core_words(p: &Project) -> Vec<captions::TranscriptWord> {
    p.transcript.iter().map(|w| w.to_core()).collect()
}

impl Editor {
    /// Starts editing `project` of a recording `recording_duration` seconds long.
    pub fn new(mut project: Project, recording_duration: f64, has_pointer: bool) -> Self {
        if project.clips.is_empty() {
            project.clips = vec![Clip::new(0.0, recording_duration)];
        }
        sync_deleted_words(&mut project);
        let output = Timeline::new(&to_model(&project.clips)).duration;
        Self {
            project,
            recording_duration,
            has_pointer,
            undo: Vec::new(),
            redo: Vec::new(),
            selection: None,
            multi_selection: BTreeSet::new(),
            clipboard: Vec::new(),
            timeline_window: output.clamp(2.0, 30.0),
            status: None,
            last_zoom_level: 2.0,
            last_zoom_presentation: Presentation::Classic,
            last_zoom_loupe_radius: 0.35,
            last_zoom_instant: false,
            recording_size: Size::new(1920.0, 1080.0),
            has_unsaved_changes: false,
            revision: 0,
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn recording_duration(&self) -> f64 {
        self.recording_duration
    }

    /// The output timeline of the current clips.
    pub fn timeline(&self) -> Timeline {
        Timeline::new(&to_model(&self.project.clips))
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The project was saved.
    pub fn mark_saved(&mut self) {
        self.has_unsaved_changes = false;
    }

    // -----------------------------------------------------------------------------------------
    // Undo

    /// Applies an edit with undo; `false` if it changed nothing. Edits with the same label
    /// within a second of each other (`coalesce`, e.g. a slider drag) are one undo step.
    pub fn edit(&mut self, label: &str, coalesce: bool, change: impl FnOnce(&mut Project)) -> bool {
        let mut next = self.project.clone();
        change(&mut next);
        sync_deleted_words(&mut next);
        if next == self.project {
            return false;
        }
        let now = Instant::now();
        match self.undo.last_mut() {
            Some(last) if coalesce && last.label == label && now.duration_since(last.at) < COALESCE => {
                last.at = now;
            }
            _ => {
                self.undo.push(UndoStep {
                    label: label.to_string(),
                    project: self.project.clone(),
                    at: now,
                });
                if self.undo.len() > UNDO_LIMIT {
                    self.undo.remove(0);
                }
            }
        }
        self.redo.clear();
        self.remember_zoom_style(&next);
        self.apply(next);
        true
    }

    /// New zooms look like the last zoom whose level or style was edited.
    fn remember_zoom_style(&mut self, next: &Project) {
        let look = |z: &ZoomRange| (z.scale, z.presentation, z.loupe_radius, z.is_instant);
        let edited = next.zooms.iter().find(|z| {
            self.project
                .zooms
                .iter()
                .any(|o| o.id == z.id && look(o) != look(z))
        });
        if let Some(z) = edited {
            self.last_zoom_level = z.scale;
            self.last_zoom_presentation = z.presentation;
            self.last_zoom_loupe_radius = z.loupe_radius;
            self.last_zoom_instant = z.is_instant;
        }
    }

    /// A zoom over `[a, b]` styled like the last edited one.
    fn new_zoom(&self, a: f64, b: f64) -> ZoomRange {
        let mut z = ZoomRange::from_model(&crate::model::ZoomRange::new(a, b));
        z.scale = self.last_zoom_level;
        z.mode = self.new_zoom_mode();
        z.presentation = self.last_zoom_presentation;
        z.loupe_radius = self.last_zoom_loupe_radius;
        z.is_instant = self.last_zoom_instant;
        z
    }

    fn apply(&mut self, next: Project) {
        self.project = next;
        self.revision += 1;
        self.has_unsaved_changes = true;
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.project.clone());
        self.apply(step.project);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(UndoStep {
            label: "redo".into(),
            project: self.project.clone(),
            // Never coalesces with what follows.
            at: Instant::now() - COALESCE * 2,
        });
        self.apply(next);
        true
    }

    // -----------------------------------------------------------------------------------------
    // Selection

    /// The focused item and everything else selected.
    pub fn all_selected(&self) -> BTreeSet<Item> {
        let mut all = self.multi_selection.clone();
        all.extend(self.selection);
        all
    }

    pub fn select_only(&mut self, item: Option<Item>) {
        self.multi_selection.clear();
        self.selection = item;
    }

    /// ⌘/Ctrl-click: adds or removes an item.
    pub fn toggle_in_selection(&mut self, item: Item) {
        let mut all = self.all_selected();
        if !all.remove(&item) {
            all.insert(item);
        }
        self.selection = if all.contains(&item) {
            Some(item)
        } else {
            all.iter().next().copied()
        };
        self.multi_selection = all;
    }

    // -----------------------------------------------------------------------------------------
    // Tracks

    /// The items on a track, by start.
    pub fn spans(&self, kind: TrackKind) -> Vec<Span> {
        let p = &self.project;
        let span = |id, start, end| Span { id, start, end };
        let mut raw: Vec<Span> = match kind {
            TrackKind::Zoom => p.zooms.iter().map(|z| span(z.id, z.start, z.end)).collect(),
            TrackKind::Layout => p.camera_layouts.iter().map(|z| span(z.id, z.start, z.end)).collect(),
            TrackKind::Mask => p.masks.iter().map(|z| span(z.id, z.start, z.end)).collect(),
            TrackKind::Text => p.texts.iter().map(|z| span(z.id, z.start, z.end)).collect(),
            TrackKind::Caption => p.captions.iter().map(|z| span(z.id, z.start, z.end)).collect(),
            TrackKind::Voiceover => p.voiceovers.iter().map(|z| span(z.id, z.start, z.end)).collect(),
        };
        raw.sort_by(|a, b| a.start.total_cmp(&b.start));
        raw
    }

    /// The free gap around source time `t` on a track, ignoring item `ignoring`; `None` if `t`
    /// is inside an item.
    pub fn free_gap(&self, kind: TrackKind, t: f64, ignoring: Option<Uuid>) -> Option<TimeRange> {
        let others: Vec<Span> = self
            .spans(kind)
            .into_iter()
            .filter(|s| Some(s.id) != ignoring)
            .collect();
        if others.iter().any(|s| t >= s.start && t < s.end) {
            return None;
        }
        let lo = others
            .iter()
            .filter(|s| s.end <= t)
            .map(|s| s.end)
            .fold(0.0, f64::max);
        let hi = others
            .iter()
            .filter(|s| s.start > t)
            .map(|s| s.start)
            .fold(self.recording_duration, f64::min);
        Some(TimeRange::new(lo, hi))
    }

    /// Moves or resizes an item, kept between its neighbours and at least the track's minimum
    /// length, snapped to frames. With `keep_length` (moving) the length stays.
    pub fn set_range(
        &mut self,
        kind: TrackKind,
        id: Uuid,
        start: f64,
        end: f64,
        keep_length: bool,
        label: &str,
    ) {
        let spans = self.spans(kind);
        let Some(current) = spans.iter().find(|s| s.id == id).copied() else {
            return;
        };
        let others = spans.iter().filter(|s| s.id != id);
        let lo = others
            .clone()
            .filter(|s| s.end <= current.start + 1e-6)
            .map(|s| s.end)
            .fold(0.0, f64::max);
        let hi = others
            .filter(|s| s.start >= current.end - 1e-6)
            .map(|s| s.start)
            .fold(self.recording_duration, f64::min);
        // The minimum length is in playback seconds.
        let min = kind.min_duration();
        let tl = self.timeline();
        let out = |s: f64| tl.nearest_output_time(s);
        let (mut a, mut b) = (start, end);
        if keep_length {
            let len = current.end - current.start;
            a = a.max(lo).min(hi - len);
            b = a + len;
        } else {
            a = a.max(lo).min(tl.source_time(out(b) - min));
            b = b.min(hi).max(tl.source_time(out(a) + min));
        }
        self.write_range(kind, id, snap(a), snap(b), label);
    }

    /// Sets an item's range as given (edits within a second coalesce into one undo step).
    pub fn write_range(&mut self, kind: TrackKind, id: Uuid, a: f64, b: f64, label: &str) {
        self.edit(label, true, |p| match kind {
            TrackKind::Zoom => {
                if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                    (z.start, z.end, z.is_auto) = (a, b, false);
                }
            }
            TrackKind::Layout => {
                if let Some(z) = p.camera_layouts.iter_mut().find(|z| z.id == id) {
                    (z.start, z.end) = (a, b);
                }
            }
            TrackKind::Mask => {
                if let Some(z) = p.masks.iter_mut().find(|z| z.id == id) {
                    (z.start, z.end) = (a, b);
                }
            }
            TrackKind::Text => {
                if let Some(z) = p.texts.iter_mut().find(|z| z.id == id) {
                    (z.start, z.end) = (a, b);
                }
            }
            TrackKind::Caption => {
                if let Some(z) = p.captions.iter_mut().find(|z| z.id == id) {
                    (z.start, z.end) = (a, b);
                }
            }
            TrackKind::Voiceover => {
                // Voiceovers keep their length; moving one moves its fixed output time too.
                if let Some(v) = p.voiceovers.iter_mut().find(|v| v.id == id) {
                    let shift = a - v.start;
                    v.start = a;
                    v.end = a + v.duration;
                    v.output_start += shift;
                }
            }
        });
    }

    /// A new mask's area: 350 × 80 recording pixels in the middle.
    /// A new mask's area: the last mask's, else 350 × 80 pixels in the middle of the crop.
    fn new_mask_rect(&self) -> Rect {
        if let Some(m) = self.project.masks.last() {
            return m.rect;
        }
        let crop = self.project.style.crop;
        let size = self.recording_size;
        let w = (350.0 / size.w.max(1.0)).min(crop.w);
        let h = (80.0 / size.h.max(1.0)).min(crop.h);
        Rect::new(crop.x + (crop.w - w) / 2.0, crop.y + (crop.h - h) / 2.0, w, h)
    }

    /// Adds a mask over `rect` (normalized to the recording) at source time `s`, as drawn on
    /// the preview, and selects it; a mask already there is selected instead.
    pub fn add_mask_at(&mut self, s: f64, rect: Rect) {
        if let Some(m) = self.project.masks.iter().find(|m| m.start <= s && s < m.end) {
            self.select_only(Some(Item::Mask(m.id)));
            return;
        }
        let Some(Item::Mask(id)) = self.insert(
            TrackKind::Mask,
            s,
            None,
            CameraLayout::Fullscreen,
            MaskKind::Blur,
        ) else {
            self.status = Some("Not enough space here to add a new mask".into());
            return;
        };
        self.edit("Mask Area", true, |p| {
            if let Some(m) = p.masks.iter_mut().find(|m| m.id == id) {
                m.rect = rect;
            }
        });
    }

    fn new_zoom_mode(&self) -> ZoomMode {
        // Without pointer data there is nothing to follow, so new zooms are manual.
        if self.has_pointer {
            ZoomMode::FollowCursor
        } else {
            ZoomMode::Manual(Point::new(0.5, 0.5))
        }
    }

    /// Inserts a new item in the free gap at `start` (default length if `length` is `None`) and
    /// selects it; `None` (with a status) when there is no room.
    pub fn insert(
        &mut self,
        kind: TrackKind,
        start: f64,
        length: Option<f64>,
        layout: CameraLayout,
        mask: MaskKind,
    ) -> Option<Item> {
        let Some(gap) = self.free_gap(kind, start, None) else {
            // Adding a zoom inside one splits it there, choosing the second part.
            if kind == TrackKind::Zoom
                && length.is_none()
                && let Some(z) = self.project.zooms.iter().find(|z| z.start < start && start < z.end)
            {
                let id = z.id;
                self.split_item_at(Item::Zoom(id), start);
                let second = self
                    .project
                    .zooms
                    .iter()
                    .find(|z| z.id != id && (z.start - snap(start)).abs() < 1e-6)
                    .map(|z| Item::Zoom(z.id));
                if second.is_some() {
                    self.select_only(second);
                }
                return second;
            }
            return None;
        };
        let tl = self.timeline();
        let range = match length {
            Some(len) => Some(TimeRange::new(start, (start + len).min(gap.hi))),
            None => insertable_on(&tl, gap, start, kind.min_duration(), kind.default_duration()),
        };
        let played = |r: &TimeRange| tl.nearest_output_time(r.hi) - tl.nearest_output_time(r.lo);
        let Some(range) = range.filter(|r| played(r) >= kind.min_duration() - 1e-6) else {
            self.status = Some("Not enough space in selected timeline position".into());
            return None;
        };
        let (a, b) = (range.lo, range.hi);
        let start = a;
        let len = b - a;
        let id = Uuid::new_v4();
        let mut zoom = self.new_zoom(start, start + len);
        // Drawn on the timeline (a length given), a zoom takes only the last level, as Screen
        // Studio's; added at the playhead, the whole last style.
        if length.is_some() {
            let plain = ZoomRange::from_model(&crate::model::ZoomRange::new(start, start + len));
            zoom.presentation = plain.presentation;
            zoom.loupe_radius = plain.loupe_radius;
            zoom.is_instant = plain.is_instant;
        }
        let mask_rect = self.new_mask_rect();
        let label = format!("Add {}", kind.title());
        self.edit(&label, false, |p| match kind {
            TrackKind::Zoom => p.zooms.push(ZoomRange { id, ..zoom }),
            TrackKind::Layout => p.camera_layouts.push(CameraLayoutRange {
                id,
                start: a,
                end: b,
                layout,
                is_enabled: true,
                position: None,
                cutout_x: None,
            }),
            TrackKind::Mask => {
                let opacity = p.masks.last().map_or(0.5, |m| m.opacity);
                p.masks.push(MaskRange {
                    id,
                    start: a,
                    end: b,
                    kind: mask,
                    rect: mask_rect,
                    is_enabled: true,
                    opacity,
                });
            }
            TrackKind::Text => p.texts.push(new_text(id, a, b)),
            TrackKind::Caption => p.captions.push(CaptionSegment {
                id,
                start: a,
                end: b,
                text: "Caption".into(),
            }),
            TrackKind::Voiceover => {}
        });
        let item = Item::of(kind, id);
        self.select_only(Some(item));
        Some(item)
    }

    /// Adds a zoom at source time `s` (3 s or to the end) and selects it.
    pub fn add_zoom(&mut self, s: f64) {
        let z = self.new_zoom(s, (s + 3.0).min(self.recording_duration));
        let id = z.id;
        self.edit("Add Zoom", false, |p| p.zooms.push(z));
        self.selection = Some(Item::Zoom(id));
    }

    /// Adds a camera layout at `s` (3 s or to the end) and selects it.
    pub fn add_layout(&mut self, s: f64, layout: CameraLayout) {
        let id = Uuid::new_v4();
        let end = (s + TrackKind::Layout.default_duration()).min(self.recording_duration);
        self.edit("Add Layout", false, |p| {
            p.camera_layouts.push(CameraLayoutRange {
                id,
                start: s,
                end,
                layout,
                is_enabled: true,
                position: None,
                cutout_x: None,
            })
        });
        self.selection = Some(Item::Layout(id));
    }

    /// Adds a mask at `s` (3 s or to the end) and selects it.
    pub fn add_mask(&mut self, s: f64, kind: MaskKind) {
        let id = Uuid::new_v4();
        let end = (s + TrackKind::Mask.default_duration()).min(self.recording_duration);
        let rect = self.new_mask_rect();
        self.edit("Add Mask", false, |p| {
            let opacity = p.masks.last().map_or(0.5, |m| m.opacity);
            p.masks.push(MaskRange {
                id,
                start: s,
                end,
                kind,
                rect,
                is_enabled: true,
                opacity,
            })
        });
        self.selection = Some(Item::Mask(id));
    }

    /// Adds "Your title" at `s` (3 s or to the end) and selects it.
    pub fn add_text(&mut self, s: f64) {
        let id = Uuid::new_v4();
        let end = (s + 3.0).min(self.recording_duration);
        self.edit("Add Text", false, |p| p.texts.push(new_text(id, s, end)));
        self.selection = Some(Item::Text(id));
    }

    fn default_zooms(&self, events: &InputEvents) -> Vec<ZoomRange> {
        let options = AutoZoomOptions::default();
        auto_zooms(&events.scene_clicks(), self.recording_duration, &options)
            .iter()
            .map(ZoomRange::from_model)
            .collect()
    }

    /// Replaces the automatic zooms with new ones from the recording's clicks.
    pub fn regenerate_auto_zooms(&mut self, events: &InputEvents) {
        let zooms = self.default_zooms(events);
        self.edit("Auto Zoom", false, |p| {
            p.zooms.retain(|z| !z.is_auto);
            p.zooms.extend(zooms);
        });
    }

    /// Replaces every zoom with the automatic ones from the recording's clicks.
    pub fn restore_default_zooms(&mut self, events: &InputEvents) {
        let zooms = self.default_zooms(events);
        self.edit("Restore Default Zooms", false, |p| p.zooms = zooms);
    }

    /// Deletes everything selected (the last clip stays).
    pub fn delete_selection(&mut self) {
        let items = self.all_selected();
        if items.is_empty() {
            return;
        }
        self.edit("Delete", false, |p| {
            for item in &items {
                let id = item.id();
                match item {
                    Item::Clip(_) => {
                        if p.clips.len() > 1 {
                            p.clips.retain(|c| c.id != id);
                            drop_orphans(p);
                        }
                    }
                    Item::Zoom(_) => p.zooms.retain(|z| z.id != id),
                    // A piece of the camera goes: the camera is off there (a piece already
                    // off comes back, to the default).
                    Item::Layout(_) => {
                        if let Some(l) = p.camera_layouts.iter_mut().find(|z| z.id == id)
                            && l.layout != CameraLayout::Hidden
                        {
                            l.layout = CameraLayout::Hidden;
                        } else {
                            p.camera_layouts.retain(|z| z.id != id);
                        }
                    }
                    Item::Mask(_) => p.masks.retain(|z| z.id != id),
                    Item::Text(_) => p.texts.retain(|z| z.id != id),
                    Item::Caption(_) => p.captions.retain(|z| z.id != id),
                    Item::Voiceover(_) => p.voiceovers.retain(|z| z.id != id),
                }
            }
        });
        self.select_only(None);
    }

    /// Cuts the camera at source time `s`: a layout there is split; where the camera shows in
    /// its default layout, that stretch becomes two pieces (layouts in the default layout), so
    /// either can be changed or removed.
    pub fn split_camera(&mut self, s: f64) {
        if let Some(id) = self.project.camera_layouts.iter().find(|l| l.start < s && s < l.end).map(|l| l.id) {
            self.split_item_at(Item::Layout(id), s);
            return;
        }
        let p = &self.project;
        let first = p.clips.iter().map(|c| c.start).fold(f64::MAX, f64::min).min(s);
        let last = p.clips.iter().map(|c| c.end).fold(0.0, f64::max).max(s);
        let lo = p.camera_layouts.iter().filter(|l| l.end <= s).map(|l| l.end).fold(first.max(0.0), f64::max);
        let hi = p
            .camera_layouts
            .iter()
            .filter(|l| l.start >= s)
            .map(|l| l.start)
            .fold(last.min(self.recording_duration), f64::min);
        let min = TrackKind::Layout.min_duration();
        if s - lo < min || hi - s < min {
            self.status = Some(format!("Can't cut item shorter than {min:.1}s"));
            return;
        }
        let layout = p.style.camera.default_layout;
        self.edit("Split", false, |p| {
            for (start, end) in [(lo, s), (s, hi)] {
                p.camera_layouts.push(CameraLayoutRange {
                    id: Uuid::new_v4(),
                    start,
                    end,
                    layout,
                    is_enabled: true,
                    position: None,
                    cutout_x: None,
                });
            }
        });
    }

    // -----------------------------------------------------------------------------------------
    // Split

    /// Splits the clip under source time `s`.
    pub fn split_at(&mut self, s: f64) {
        self.edit("Split", false, |p| {
            let mut clips = to_model(&p.clips);
            if timeline::split(&mut clips, s) {
                p.clips = from_model(&clips);
            }
        });
    }

    /// Splits `item` at source time `s` (the cut tool on a layout or mask), if both parts are
    /// at least the track's minimum.
    pub fn split_item_at(&mut self, item: Item, s: f64) {
        let Some(kind) = item.kind() else {
            return;
        };
        let min = kind.min_duration();
        let tl = self.timeline();
        let out = |t: f64| tl.nearest_output_time(t);
        let fits = self
            .spans(kind)
            .iter()
            .any(|x| x.id == item.id() && out(s) - out(x.start) >= min - 1e-6 && out(x.end) - out(s) >= min - 1e-6);
        if !fits {
            self.status = Some(format!("Can't cut item shorter than {min:.1}s"));
            return;
        }
        self.select_only(Some(item));
        self.split_focused(s);
    }

    /// Splits the selected zoom, layout, mask or text at `s` if it spans it, otherwise the clip
    /// under `s`.
    pub fn split_focused(&mut self, s: f64) {
        if let Some(sel) = self.selection
            && let Some(kind) = sel.kind()
            && kind != TrackKind::Caption
            && kind != TrackKind::Voiceover
        {
            let id = sel.id();
            let Some(span) = self
                .spans(kind)
                .into_iter()
                .find(|x| x.id == id && s > x.start && s < x.end)
            else {
                self.status = Some(TOO_SHORT.into());
                return;
            };
            let min = kind.min_duration();
            if s - span.start < min || span.end - s < min {
                self.status = Some(TOO_SHORT.into());
                return;
            }
            let new_id = Uuid::new_v4();
            self.edit("Split", false, |p| {
                fn split<T: Clone>(
                    items: &mut Vec<T>,
                    id: Uuid,
                    s: f64,
                    get: impl Fn(&mut T) -> (&mut Uuid, &mut f64, &mut f64),
                    new_id: Uuid,
                ) {
                    let Some(i) = items.iter_mut().position(|x| *get(x).0 == id) else {
                        return;
                    };
                    let mut right = items[i].clone();
                    {
                        let (rid, rs, _) = get(&mut right);
                        (*rid, *rs) = (new_id, s);
                    }
                    *get(&mut items[i]).2 = s;
                    items.push(right);
                }
                match kind {
                    TrackKind::Zoom => {
                        split(&mut p.zooms, id, s, |z| (&mut z.id, &mut z.start, &mut z.end), new_id);
                        if let Some(z) = p.zooms.iter_mut().find(|z| z.id == new_id) {
                            z.is_auto = false;
                        }
                    }
                    TrackKind::Layout => split(
                        &mut p.camera_layouts,
                        id,
                        s,
                        |z| (&mut z.id, &mut z.start, &mut z.end),
                        new_id,
                    ),
                    TrackKind::Mask => {
                        split(&mut p.masks, id, s, |z| (&mut z.id, &mut z.start, &mut z.end), new_id)
                    }
                    TrackKind::Text => {
                        split(&mut p.texts, id, s, |z| (&mut z.id, &mut z.start, &mut z.end), new_id)
                    }
                    TrackKind::Caption | TrackKind::Voiceover => {}
                }
            });
            return;
        }
        let fits = self
            .project
            .clips
            .iter()
            .any(|c| s > c.start && s < c.end && s - c.start >= MIN_CLIP_PART && c.end - s >= MIN_CLIP_PART);
        if !fits {
            self.status = Some(TOO_SHORT.into());
            return;
        }
        self.split_at(s);
    }

    /// Splits clip `id` at source time `s`.
    pub fn split_clip(&mut self, id: Uuid, s: f64) {
        let fits = self
            .project
            .clips
            .iter()
            .any(|c| c.id == id && s - c.start >= MIN_CLIP_PART && c.end - s >= MIN_CLIP_PART);
        if !fits {
            self.status = Some(TOO_SHORT.into());
            return;
        }
        self.split_at(s);
    }

    // -----------------------------------------------------------------------------------------
    // Clipboard

    pub fn copy_selection(&mut self) {
        let p = &self.project;
        let mut items = Vec::new();
        for sel in self.all_selected() {
            let id = sel.id();
            match sel {
                Item::Zoom(_) => items.extend(p.zooms.iter().find(|x| x.id == id).cloned().map(ClipboardItem::Zoom)),
                Item::Layout(_) => items.extend(
                    p.camera_layouts
                        .iter()
                        .find(|x| x.id == id)
                        .cloned()
                        .map(ClipboardItem::Layout),
                ),
                Item::Mask(_) => items.extend(p.masks.iter().find(|x| x.id == id).cloned().map(ClipboardItem::Mask)),
                Item::Text(_) => items.extend(p.texts.iter().find(|x| x.id == id).cloned().map(ClipboardItem::Text)),
                _ => {}
            }
        }
        if !items.is_empty() {
            self.clipboard = items;
        }
    }

    pub fn cut_selection(&mut self) {
        self.copy_selection();
        self.delete_selection();
    }

    /// Pastes copied items at source time `s`, keeping their relative timing; skips any that
    /// would overlap.
    pub fn paste(&mut self, s: f64) {
        if self.clipboard.is_empty() {
            return;
        }
        let origin = self.clipboard.iter().map(|c| c.range().0).fold(f64::INFINITY, f64::min);
        let items = self.clipboard.clone();
        self.paste_items(&items, s - origin, "Paste");
    }

    /// Duplicates the selected items right after themselves.
    /// Duplicates the selected zoom (Screen Studio's ⌘D) into the gap after it: as long as it,
    /// or the whole gap if that's shorter (but not under the minimum).
    pub fn duplicate_selection(&mut self) {
        let Some(Item::Zoom(id)) = self.selection else {
            return;
        };
        let Some(z) = self.project.zooms.iter().find(|z| z.id == id).cloned() else {
            return;
        };
        let len = z.end - z.start;
        let Some(gap) = self.free_gap(TrackKind::Zoom, z.end, None) else {
            self.status = Some("Not enough space after this zoom".into());
            return;
        };
        if gap.hi - gap.lo < TrackKind::Zoom.min_duration() {
            self.status = Some("Not enough space after this zoom".into());
            return;
        }
        let (a, b) = (gap.lo, gap.lo + len.min(gap.hi - gap.lo));
        let new_id = Uuid::new_v4();
        self.edit("Duplicate Zoom", false, |p| {
            p.zooms.push(ZoomRange {
                id: new_id,
                start: a,
                end: b,
                is_auto: false,
                ..z.clone()
            });
        });
        self.select_only(Some(Item::Zoom(new_id)));
    }

    fn paste_items(&mut self, items: &[ClipboardItem], offset: f64, label: &str) {
        let duration = self.recording_duration;
        let fits = |mut existing: &mut dyn Iterator<Item = (f64, f64)>, a: f64, b: f64| {
            a >= 0.0 && b <= duration + 0.001 && !Iterator::any(&mut existing, |(s, e)| s < b - 1e-6 && e > a + 1e-6)
        };
        let mut pasted = Vec::new();
        self.edit(label, false, |p| {
            for c in items {
                match c.clone() {
                    ClipboardItem::Zoom(mut z) => {
                        (z.id, z.start, z.end, z.is_auto) = (Uuid::new_v4(), z.start + offset, z.end + offset, false);
                        if fits(&mut p.zooms.iter().map(|x| (x.start, x.end)), z.start, z.end) {
                            pasted.push(Item::Zoom(z.id));
                            p.zooms.push(z);
                        }
                    }
                    ClipboardItem::Layout(mut l) => {
                        (l.id, l.start, l.end) = (Uuid::new_v4(), l.start + offset, l.end + offset);
                        if fits(&mut p.camera_layouts.iter().map(|x| (x.start, x.end)), l.start, l.end) {
                            pasted.push(Item::Layout(l.id));
                            p.camera_layouts.push(l);
                        }
                    }
                    ClipboardItem::Mask(mut m) => {
                        (m.id, m.start, m.end) = (Uuid::new_v4(), m.start + offset, m.end + offset);
                        if fits(&mut p.masks.iter().map(|x| (x.start, x.end)), m.start, m.end) {
                            pasted.push(Item::Mask(m.id));
                            p.masks.push(m);
                        }
                    }
                    ClipboardItem::Text(mut t) => {
                        (t.id, t.start, t.end) = (Uuid::new_v4(), t.start + offset, t.end + offset);
                        if fits(&mut p.texts.iter().map(|x| (x.start, x.end)), t.start, t.end) {
                            pasted.push(Item::Text(t.id));
                            p.texts.push(t);
                        }
                    }
                }
            }
        });
        if pasted.is_empty() {
            self.status = Some(format!("No room to {} here", label.to_lowercase()));
        } else {
            self.selection = pasted.first().copied();
            self.multi_selection = pasted.into_iter().collect();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Zooms

    pub fn set_all_zooms_enabled(&mut self, enabled: bool) {
        let label = if enabled { "Enable All Zooms" } else { "Disable All Zooms" };
        self.edit(label, false, |p| p.zooms.iter_mut().for_each(|z| z.is_enabled = enabled));
    }

    pub fn remove_all(&mut self, kind: TrackKind) {
        self.edit("Remove All", false, |p| match kind {
            TrackKind::Zoom => p.zooms.clear(),
            TrackKind::Layout => p.camera_layouts.clear(),
            TrackKind::Mask => p.masks.clear(),
            TrackKind::Text => p.texts.clear(),
            TrackKind::Caption => p.captions.clear(),
            TrackKind::Voiceover => p.voiceovers.clear(),
        });
        self.select_only(None);
    }

    pub fn apply_zoom_level_to_all(&mut self, level: f64) {
        self.edit("Apply Zoom Level", false, |p| p.zooms.iter_mut().for_each(|z| z.scale = level));
    }

    /// Changes every selected zoom.
    pub fn update_selected_zooms(&mut self, label: &str, change: impl Fn(&mut ZoomRange)) {
        let ids: BTreeSet<Uuid> = self
            .all_selected()
            .into_iter()
            .filter_map(|i| matches!(i, Item::Zoom(_)).then_some(i.id()))
            .collect();
        if ids.is_empty() {
            return;
        }
        self.edit(label, false, |p| {
            p.zooms
                .iter_mut()
                .filter(|z| ids.contains(&z.id))
                .for_each(&change)
        });
    }

    /// Sets the selected zooms' level (1…4, in tenths); it becomes the level for new zooms.
    pub fn set_selected_zoom_level(&mut self, level: f64) {
        let l = ((level * 10.0).round() / 10.0).clamp(1.0, 4.0);
        self.last_zoom_level = l;
        self.update_selected_zooms("Zoom Level", |z| z.scale = l);
    }

    /// Nudges the focused zoom's level.
    pub fn nudge_zoom_level(&mut self, delta: f64) {
        if let Some(Item::Zoom(id)) = self.selection
            && let Some(z) = self.project.zooms.iter().find(|z| z.id == id)
        {
            // Up snaps to the 0.2 grid; down doesn't round (as Screen Studio's does).
            let level = if delta > 0.0 {
                ((z.scale + delta + 1e-9) / 0.2).floor() * 0.2
            } else {
                z.scale + delta
            }
            .clamp(1.0, 4.0);
            self.last_zoom_level = level;
            self.update_selected_zooms("Zoom Level", |z| z.scale = level);
        }
    }

    /// Sets zoom `id`'s level (in tenths) while dragging a slider; it becomes the level for new
    /// zooms.
    pub fn set_zoom_level(&mut self, id: Uuid, level: f64) {
        let l = (level * 10.0).round() / 10.0;
        self.last_zoom_level = l;
        self.edit("Zoom Level", true, |p| {
            if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                z.scale = l;
            }
        });
    }

    // -----------------------------------------------------------------------------------------
    // Clips

    /// Sets clip `id`'s speed, or every clip's.
    pub fn set_speed(&mut self, speed: f64, id: Uuid, apply_to_all: bool) {
        self.edit("Speed", false, |p| {
            p.clips
                .iter_mut()
                .filter(|c| apply_to_all || c.id == id)
                .for_each(|c| c.speed = speed)
        });
    }

    /// Sets clip `id`'s microphone or system-audio volume.
    pub fn set_clip_volume(&mut self, id: Uuid, level: f64, system: bool) {
        let label = if system { "System Audio Volume" } else { "Clip Volume" };
        self.edit(label, false, |p| {
            if let Some(c) = p.clips.iter_mut().find(|c| c.id == id) {
                if system {
                    c.system_volume = level;
                } else {
                    c.volume = level;
                }
            }
        });
    }

    /// Joins a clip with its neighbour, restoring anything cut between them.
    pub fn merge_clip(&mut self, id: Uuid, with_next: bool) {
        let Some(i) = self.project.clips.iter().position(|c| c.id == id) else {
            return;
        };
        let Some(j) = (if with_next { i.checked_add(1) } else { i.checked_sub(1) })
            .filter(|&j| j < self.project.clips.len())
        else {
            return;
        };
        // The clip it's done on grows over its neighbour, keeping its own speed and volumes.
        self.edit("Join Clips", false, |p| {
            if with_next {
                p.clips[i].end = p.clips[j].end;
                p.clips[i].trimmed_end = p.clips[j].trimmed_end;
            } else {
                p.clips[i].start = p.clips[j].start;
                p.clips[i].trimmed_start = p.clips[j].trimmed_start;
            }
            p.clips.remove(j);
        });
    }

    /// Extends a clip back over trimmed parts next to it.
    pub fn reset_trim(&mut self, id: Uuid) {
        let clips = &self.project.clips;
        let Some(i) = clips.iter().position(|c| c.id == id) else {
            return;
        };
        let lo = if i > 0 { clips[i - 1].end } else { 0.0 };
        let hi = clips.get(i + 1).map_or(self.recording_duration, |c| c.start);
        self.edit("Reset Trim", false, |p| {
            p.clips[i].start = p.clips[i].start.min(lo);
            p.clips[i].end = p.clips[i].end.max(hi);
            p.clips[i].trimmed_start = 0.0;
            p.clips[i].trimmed_end = 0.0;
        });
    }

    /// How far (recording seconds) clip `id` can be trimmed from an edge, leaving it
    /// [`MIN_TRIMMED_CLIP`] long.
    pub fn trimmable(&self, id: Uuid) -> f64 {
        self.project
            .clips
            .iter()
            .find(|c| c.id == id)
            .map_or(0.0, |c| (c.end - c.start - MIN_TRIMMED_CLIP).max(0.0))
    }

    /// Trims `cut` recording seconds off clip `id`'s start (`leading`) or end. The clips after
    /// it move up to close the gap, and the edge remembers the amount so it can be restored.
    /// Returns the seconds of video removed (at the clip's speed).
    pub fn trim_clip(&mut self, id: Uuid, leading: bool, cut: f64) -> f64 {
        let cut = cut.clamp(0.0, self.trimmable(id));
        let Some(speed) = self.project.clips.iter().find(|c| c.id == id).map(|c| c.speed) else {
            return 0.0;
        };
        if cut <= 0.0 {
            return 0.0;
        }
        self.edit("Trim", false, |p| {
            if let Some(c) = p.clips.iter_mut().find(|c| c.id == id) {
                if leading {
                    c.start += cut;
                    c.trimmed_start += cut;
                } else {
                    c.end -= cut;
                    c.trimmed_end += cut;
                }
            }
        });
        cut / speed
    }

    /// Brings back what was trimmed off clip `id`'s start (`leading`) or end, as far as the
    /// recording and the parts other clips show allow; the clips after it move along.
    /// Returns the seconds of video added (at the clip's speed).
    pub fn restore_trim(&mut self, id: Uuid, leading: bool) -> f64 {
        let clips = &self.project.clips;
        let Some(c) = clips.iter().find(|c| c.id == id) else {
            return 0.0;
        };
        // Not over a part another clip shows.
        let others = clips.iter().filter(|o| o.id != id);
        let (wanted, room) = if leading {
            let lo = others
                .filter(|o| o.end <= c.start + 1e-9)
                .map(|o| o.end)
                .fold(0.0, f64::max);
            (c.trimmed_start, c.start - lo)
        } else {
            let hi = others
                .filter(|o| o.start >= c.end - 1e-9)
                .map(|o| o.start)
                .fold(self.recording_duration, f64::min);
            (c.trimmed_end, hi - c.end)
        };
        let amount = wanted.min(room).max(0.0);
        let speed = c.speed;
        if amount <= 0.0 {
            return 0.0;
        }
        self.edit("Restore Trim", false, |p| {
            if let Some(c) = p.clips.iter_mut().find(|c| c.id == id) {
                if leading {
                    c.start -= amount;
                    c.trimmed_start = 0.0;
                } else {
                    c.end += amount;
                    c.trimmed_end = 0.0;
                }
            }
        });
        amount / speed
    }

    pub fn reset_all_clips(&mut self) {
        let d = self.recording_duration;
        self.edit("Reset Clips", false, |p| p.clips = vec![Clip::new(0.0, d)]);
    }

    /// Removes the slice before the one at source time `s` (Screen Studio's "Remove slice till
    /// previous cut", X): with cuts at A and B and the playhead after B, A–B goes. Nothing on
    /// the first slice.
    pub fn remove_to_previous_cut(&mut self, s: f64) {
        let clips = &self.project.clips;
        let Some(i) = clips
            .iter()
            .position(|c| s >= c.start && s < c.end)
            .or_else(|| clips.iter().rposition(|c| s >= c.end))
        else {
            return;
        };
        if i == 0 {
            return;
        }
        self.edit("Remove to Previous Cut", false, |p| {
            p.clips.remove(i - 1);
            drop_orphans(p);
        });
    }

    // -----------------------------------------------------------------------------------------
    // Typing speed-ups

    /// Runs of typing that could be sped up.
    /// The typing a speed-up is suggested for: runs of typing in the video not yet sped up or
    /// dismissed (Screen Studio's unresolved suggestions).
    pub fn typing_suggestions(&self, events: &InputEvents) -> Vec<TimeRange> {
        self.typing_runs(events)
            .into_iter()
            .filter(|(_, sped)| sped.is_none())
            .map(|(r, _)| r)
            .collect()
    }

    /// Runs of typing shown on the timeline: those suggested (`None`), and those sped up, with
    /// the clip playing them and its speed. Dismissed ones are left out.
    pub fn typing_runs(&self, events: &InputEvents) -> Vec<(TimeRange, Option<(Uuid, f64)>)> {
        let keys: Vec<f64> = events.keys.iter().filter(|k| !k.repeat).map(|k| k.t).collect();
        let p = &self.project;
        detect_typing(&keys)
            .into_iter()
            .filter(|r| p.clips.iter().any(|c| c.start < r.hi && c.end > r.lo))
            .filter_map(|r| {
                if !p.resolved_typing.contains(&typing_key(r.lo)) {
                    return Some((r, None));
                }
                // Sped up: the clip split out at its ends, still faster than normal.
                p.clips
                    .iter()
                    .find(|c| (c.start - r.lo).abs() < 0.01 && (c.end - r.hi).abs() < 0.01 && c.speed != 1.0)
                    .map(|c| (r, Some((c.id, c.speed))))
            })
            .collect()
    }

    /// Plays the typing in `range` at `speed`: the clip is split at both its ends and the part
    /// between sped up, and the suggestion is resolved. Nothing if either end can't be split.
    pub fn apply_typing_speed_up(&mut self, range: TimeRange, speed: f64) {
        if !can_speed_up(&self.project, range) {
            self.status = Some("The part you want to speed up is too short".into());
            return;
        }
        self.edit("Speed Up Typing", false, |p| speed_up(p, range, speed));
    }

    /// Speeds up every suggested run of typing by `speed`.
    pub fn apply_all_typing_speed_ups(&mut self, events: &InputEvents, speed: f64) {
        let ranges = self.typing_suggestions(events);
        if ranges.is_empty() {
            return;
        }
        self.edit("Speed Up All Typing", false, |p| {
            for r in &ranges {
                if can_speed_up(p, *r) {
                    speed_up(p, *r, speed);
                }
            }
        });
    }

    /// Shows (or hides) the shortcuts `keys` in the keystroke overlay.
    pub fn set_shortcuts_shown(&mut self, keys: &[i64], shown: bool) {
        self.edit(if shown { "Show Shortcuts" } else { "Hide Shortcuts" }, false, |p| {
            for k in keys {
                if shown {
                    p.hidden_shortcuts.remove(k);
                } else {
                    p.hidden_shortcuts.insert(*k);
                }
            }
        });
    }

    /// A shortcut on the Shortcuts track pressed: shown or hidden; with the overlay off, it's
    /// turned on showing only this one (`all`: every shortcut), as Screen Studio does.
    pub fn toggle_shortcut(&mut self, key: i64, all: &[i64]) {
        let on = self.project.style.keystrokes.is_visible;
        self.edit("Show Shortcut", false, |p| {
            if !on {
                p.style.keystrokes.is_visible = true;
                if p.hidden_shortcuts.is_empty() {
                    p.hidden_shortcuts.extend(all.iter().copied());
                }
                p.hidden_shortcuts.remove(&key);
            } else if !p.hidden_shortcuts.remove(&key) {
                p.hidden_shortcuts.insert(key);
            }
        });
    }

    /// Dismisses the suggestion for `range` ("Remove suggestion").
    pub fn dismiss_typing(&mut self, range: TimeRange) {
        self.edit("Remove Suggestion", false, |p| {
            p.resolved_typing.insert(typing_key(range.lo));
        });
    }

    // -----------------------------------------------------------------------------------------
    // Timeline zoom

    /// Zooms the timeline by `factor` (> 1 shows less time).
    pub fn zoom_timeline(&mut self, factor: f64) {
        let max = self.timeline().duration.clamp(2.0, 600.0);
        self.timeline_window = (self.timeline_window / factor).clamp(2.0, max);
    }

    // -----------------------------------------------------------------------------------------
    // Transcript

    /// Removes words from the video (and the transcript view); returns the output seconds
    /// removed. Refuses (with a status) to cut the whole video.
    pub fn delete_words(&mut self, ids: &BTreeSet<Uuid>) -> f64 {
        if ids.is_empty() {
            return 0.0;
        }
        let mut words = core_words(&self.project);
        for (w, t) in words.iter_mut().zip(&self.project.transcript) {
            w.is_deleted |= ids.contains(&t.id);
        }
        let cuts = cut_ranges(&words, &self.project.style.captions.locale);
        let clips = remove_ranges(&cuts, &to_model(&self.project.clips));
        if clips.is_empty() {
            self.status = Some("Can't delete the entire video".into());
            return 0.0;
        }
        let before = self.timeline().duration;
        self.edit("Delete Words", false, |p| {
            for w in p.transcript.iter_mut().filter(|w| ids.contains(&w.id)) {
                w.is_deleted = true;
            }
            p.clips = from_model(&clips);
        });
        (before - self.timeline().duration).max(0.0)
    }

    /// Keeps words in the video but leaves them out of captions (or shows them again).
    pub fn hide_words(&mut self, ids: &BTreeSet<Uuid>) {
        if ids.is_empty() {
            return;
        }
        let hide = !self
            .project
            .transcript
            .iter()
            .filter(|w| ids.contains(&w.id))
            .all(|w| w.is_hidden);
        let label = if hide { "Hide Words" } else { "Show Words" };
        self.edit(label, false, |p| {
            for w in p.transcript.iter_mut().filter(|w| ids.contains(&w.id)) {
                w.is_hidden = hide;
            }
        });
    }

    /// Brings deleted words back, restoring their part of the video.
    pub fn restore_words(&mut self, ids: &BTreeSet<Uuid>) {
        // One span, from the first chosen word to the last (the gaps between them too).
        self.edit("Restore Words", false, |p| {
            let mut span: Option<TimeRange> = None;
            for w in p.transcript.iter_mut().filter(|w| ids.contains(&w.id)) {
                w.is_deleted = false;
                span = Some(match span {
                    Some(r) => TimeRange::new(r.lo.min(w.start), r.hi.max(w.end)),
                    None => TimeRange::new(w.start, w.end),
                });
            }
            if let Some(r) = span {
                let clips = restore_range(
                    TimeRange::new(r.lo - CUT_PADDING, r.hi + CUT_PADDING),
                    &to_model(&p.clips),
                );
                p.clips = from_model(&clips);
            }
        });
    }

    /// Words that are fillers ("um", "uh", …) and still in the video.
    pub fn filler_word_ids(&self) -> BTreeSet<Uuid> {
        self.project
            .transcript
            .iter()
            .filter(|w| !w.is_deleted && is_filler(&w.text, &self.project.style.captions.locale))
            .map(|w| w.id)
            .collect()
    }

    /// Deletes the filler words; returns the output seconds removed.
    pub fn remove_filler_words(&mut self) -> f64 {
        let ids = self.filler_word_ids();
        self.delete_words(&ids)
    }

    /// Shortens pauses of a second or more to 100 ms on each side; returns the output seconds
    /// removed.
    pub fn tighten_pauses(&mut self) -> f64 {
        let cuts = pause_cuts(&core_words(&self.project), PAUSE_THRESHOLD, PAUSE_KEEP);
        let clips = remove_ranges(&cuts, &to_model(&self.project.clips));
        if cuts.is_empty() || clips.is_empty() {
            self.status = Some("No long pauses to tighten".into());
            return 0.0;
        }
        let before = self.timeline().duration;
        self.edit("Tighten Pauses", false, |p| {
            p.clips = from_model(&clips);
        });
        (before - self.timeline().duration).max(0.0)
    }

    pub fn rename_word(&mut self, id: Uuid, text: &str) {
        self.edit("Edit Word", false, |p| {
            if let Some(w) = p.transcript.iter_mut().find(|w| w.id == id) {
                w.text = text.to_string();
            }
        });
    }

    /// Replaces the transcript with freshly recognized words (file times). A new word in the
    /// middle of one deleted or hidden before stays so: its part of the video is still cut.
    pub fn set_transcript(&mut self, recognized: &[RecognizedWord]) {
        let label = if self.project.transcript.is_empty() {
            "Generate Captions"
        } else {
            "Regenerate Captions"
        };
        self.edit(label, false, |p| {
            let flags_at = |t: f64| {
                p.transcript
                    .iter()
                    .filter(|w| w.start <= t && t < w.end)
                    .fold((false, false), |(d, h), w| (d || w.is_deleted, h || w.is_hidden))
            };
            let words = captions::transcript_words(recognized)
                .into_iter()
                .map(|w| {
                    let (is_deleted, is_hidden) = flags_at((w.start + w.end) / 2.0);
                    TranscriptWord {
                        id: Uuid::new_v4(),
                        start: w.start,
                        end: w.end,
                        text: w.text,
                        is_deleted,
                        is_hidden,
                    }
                })
                .collect();
            p.transcript = words;
        });
    }
}

fn new_text(id: Uuid, start: f64, end: f64) -> TextOverlay {
    TextOverlay {
        id,
        start,
        end,
        text: "Your title".into(),
        position: Point::new(0.5, 0.12),
        size: 0.06,
        color: crate::model::Color::WHITE,
        shows_background: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::StyleConfig;

    fn editor() -> Editor {
        Editor::new(Project::new("Test", StyleConfig::default(), 20.0), 20.0, true)
    }

    #[test]
    fn typing_speed_ups_split_and_resolve() {
        let key = |t: f64| crate::package::recording::KeyEvent {
            t,
            key_code: 0,
            label: "a".into(),
            modifiers: 0,
            repeat: false,
        };
        let events = InputEvents {
            keys: (0..20).map(|i| key(5.0 + 0.2 * f64::from(i))).collect(),
            ..InputEvents::default()
        };
        let mut e = editor();
        let found = e.typing_suggestions(&events);
        assert_eq!(found.len(), 1);
        let range = found[0];
        e.apply_typing_speed_up(range, 3.0);
        let clips = &e.project().clips;
        assert_eq!(clips.len(), 3);
        assert_eq!((clips[1].start, clips[1].end, clips[1].speed), (range.lo, range.hi, 3.0));
        // Applied: no longer suggested, but still a run of typing, with its clip and speed.
        assert!(e.typing_suggestions(&events).is_empty());
        assert_eq!(e.typing_runs(&events), vec![(range, Some((clips[1].id, 3.0)))]);
        // Back to normal speed, it's gone from the timeline; undoing brings it back.
        let id = clips[1].id;
        e.set_speed(1.0, id, false);
        assert!(e.typing_runs(&events).is_empty());
        assert!(e.undo());
        assert!(e.undo());
        assert_eq!(e.typing_suggestions(&events).len(), 1);
        // Dismissed: not suggested, the clips as they were.
        e.dismiss_typing(range);
        assert!(e.typing_suggestions(&events).is_empty());
        assert_eq!(e.project().clips.len(), 1);
    }

    #[test]
    fn camera_is_cut_into_pieces_that_can_be_removed() {
        let mut e = editor();
        let default = e.project().style.camera.default_layout;
        // Cutting where the camera shows in its default layout: two pieces of it.
        e.split_camera(3.0);
        let mut pieces: Vec<_> = e.project().camera_layouts.iter().map(|l| (l.start, l.end, l.layout)).collect();
        pieces.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(pieces.len(), 2);
        assert_eq!((pieces[0].1, pieces[1].0), (3.0, 3.0));
        assert!(pieces.iter().all(|p| p.2 == default));
        // Cutting a piece splits it.
        e.split_camera(5.0);
        assert_eq!(e.project().camera_layouts.len(), 3);
        // Deleting a piece turns the camera off there; deleting it again brings it back.
        let id = e.project().camera_layouts.iter().find(|l| l.start == 3.0).unwrap().id;
        e.select_only(Some(Item::Layout(id)));
        e.delete_selection();
        let off = e.project().camera_layouts.iter().find(|l| l.id == id).unwrap();
        assert_eq!(off.layout, CameraLayout::Hidden);
        e.select_only(Some(Item::Layout(id)));
        e.delete_selection();
        assert!(!e.project().camera_layouts.iter().any(|l| l.id == id));
    }

    #[test]
    fn new_zooms_look_like_the_last_edited_one() {
        let mut e = editor();
        e.add_zoom(2.0);
        e.update_selected_zooms("Zoom Style", |z| {
            z.presentation = Presentation::Loupe;
            z.loupe_radius = 0.5;
        });
        e.add_zoom(10.0);
        let z = e.project().zooms.iter().find(|z| z.start == 10.0).unwrap();
        assert_eq!((z.presentation, z.loupe_radius, z.scale), (Presentation::Loupe, 0.5, 2.0));
    }

    #[test]
    fn switching_zoom_position_keeps_the_manual_point() {
        let mut z = ZoomRange::from_model(&crate::model::ZoomRange::new(0.0, 1.0));
        z.mode = ZoomMode::Manual(Point::new(0.2, 0.7));
        z.set_manual(false);
        assert_eq!(z.mode, ZoomMode::FollowCursor);
        z.set_manual(true);
        assert_eq!(z.mode, ZoomMode::Manual(Point::new(0.2, 0.7)));
    }

    #[test]
    fn undo_redo_and_coalescing() {
        let mut e = editor();
        e.add_zoom(2.0);
        let Some(Item::Zoom(id)) = e.selection else { panic!() };
        // A slider drag: one undo step.
        for l in [2.1, 2.2, 2.3] {
            e.set_zoom_level(id, l);
        }
        assert_eq!(e.project().zooms[0].scale, 2.3);
        assert!(e.undo());
        assert_eq!(e.project().zooms[0].scale, 2.0);
        assert!(e.undo());
        assert!(e.project().zooms.is_empty());
        assert!(!e.undo());
        assert!(e.redo() && e.redo());
        assert_eq!(e.project().zooms[0].scale, 2.3);
        assert!(e.has_unsaved_changes);
        assert_eq!(e.last_zoom_level, 2.3);
    }

    #[test]
    fn items_stay_in_their_gaps() {
        let mut e = editor();
        let add = |e: &mut Editor, t| e.insert(TrackKind::Zoom, t, None, CameraLayout::Fullscreen, MaskKind::Blur);
        let range = |e: &Editor, id: Uuid| {
            let s = e.spans(TrackKind::Zoom).into_iter().find(|s| s.id == id).unwrap();
            (s.start, s.end)
        };
        let a = add(&mut e, 2.0).unwrap();
        let b = add(&mut e, 8.0).unwrap();
        // Moving keeps the length and stops at the neighbour; resizing keeps the minimum.
        e.set_range(TrackKind::Zoom, a.id(), 10.0, 13.0, true, "Move");
        assert_eq!(range(&e, a.id()), (5.0, 8.0));
        e.set_range(TrackKind::Zoom, b.id(), 10.95, 9.0, false, "Resize");
        let (s0, s1) = range(&e, b.id());
        assert!((s1 - s0 - 0.1).abs() < 1e-9);
        // Too near the next item: moved back to end at it; a short gap is filled.
        let c = add(&mut e, 4.0).unwrap();
        assert_eq!(range(&e, c.id()), (2.0, 5.0));
        let d = add(&mut e, 1.0).unwrap();
        assert_eq!(range(&e, d.id()), (0.0, 2.0));
        // Inside a zoom: it splits there, choosing the second part.
        let second = add(&mut e, 3.0).unwrap();
        assert_eq!(range(&e, second.id()), (3.0, 5.0));
        assert_eq!(range(&e, c.id()), (2.0, 3.0));
        assert_eq!(e.selection, Some(second));
    }

    #[test]
    fn lengths_are_playback_seconds() {
        let mut e = editor();
        let id = e.project().clips[0].id;
        e.set_speed(2.0, id, false);
        // 3 s of playback over a 2× clip is 6 s of the recording.
        let z = e.insert(TrackKind::Zoom, 2.0, None, CameraLayout::Fullscreen, MaskKind::Blur).unwrap();
        let span = e.spans(TrackKind::Zoom).into_iter().find(|s| s.id == z.id()).unwrap();
        assert!((span.end - span.start - 6.0).abs() < 1e-6, "{span:?}");
    }

    #[test]
    fn splitting_items_and_clips() {
        let mut e = editor();
        e.add_text(2.0);
        e.split_focused(3.0);
        let texts = e.spans(TrackKind::Text);
        assert_eq!(texts.len(), 2);
        assert_eq!((texts[0].end, texts[1].start), (3.0, 3.0));
        // Too close to an edge.
        e.split_focused(2.1);
        assert_eq!(e.status.as_deref(), Some(TOO_SHORT));
        // Nothing selected: the clip splits.
        e.select_only(None);
        e.split_focused(10.0);
        assert_eq!(e.project().clips.len(), 2);
        e.merge_clip(e.project().clips[0].id, true);
        assert_eq!(e.project().clips.len(), 1);
        assert_eq!(e.project().clips[0].end, 20.0);
    }

    #[test]
    fn copy_paste_duplicate_and_delete() {
        let mut e = editor();
        e.insert(TrackKind::Zoom, 1.0, None, CameraLayout::Fullscreen, MaskKind::Blur);
        // ⌘D: a zoom into the gap after it.
        e.duplicate_selection();
        let zooms = e.spans(TrackKind::Zoom);
        assert_eq!(zooms.len(), 2);
        assert_eq!((zooms[1].start, zooms[1].end), (4.0, 7.0));
        // Pasting over an existing zoom is refused.
        e.copy_selection();
        e.paste(2.0);
        assert_eq!(e.spans(TrackKind::Zoom).len(), 2);
        assert!(e.status.as_deref().unwrap().starts_with("No room"));
        e.paste(12.0);
        assert_eq!(e.spans(TrackKind::Zoom).len(), 3);
        // Masks aren't duplicated (Screen Studio's ⌘D is for zooms).
        e.add_mask(15.0, MaskKind::Blur);
        e.duplicate_selection();
        assert_eq!(e.spans(TrackKind::Mask).len(), 1);
        // Multi-selection and delete.
        let all: Vec<Item> = e.spans(TrackKind::Zoom).iter().map(|s| Item::Zoom(s.id)).collect();
        e.select_only(Some(all[0]));
        e.toggle_in_selection(all[1]);
        assert_eq!(e.all_selected().len(), 2);
        e.delete_selection();
        assert_eq!(e.spans(TrackKind::Zoom).len(), 1);
        // The last clip can't be deleted.
        e.select_only(Some(Item::Clip(e.project().clips[0].id)));
        e.delete_selection();
        assert_eq!(e.project().clips.len(), 1);
    }

    #[test]
    fn clips_and_speed() {
        let mut e = editor();
        e.split_at(5.0);
        e.split_at(10.0);
        let ids: Vec<Uuid> = e.project().clips.iter().map(|c| c.id).collect();
        e.set_speed(2.0, ids[1], false);
        assert_eq!(e.timeline().duration, 17.5);
        e.set_speed(1.5, ids[0], true);
        assert!(e.project().clips.iter().all(|c| c.speed == 1.5));
        // X in the second slice removes the first; in the first, nothing.
        e.remove_to_previous_cut(7.0);
        assert_eq!(e.project().clips.len(), 2);
        assert_eq!(e.project().clips[0].start, 5.0);
        e.remove_to_previous_cut(6.0);
        assert_eq!(e.project().clips.len(), 2);
        e.reset_trim(ids[1]);
        assert_eq!(e.project().clips[0].start, 0.0);
        e.reset_all_clips();
        assert_eq!(e.project().clips.len(), 1);
        e.zoom_timeline(4.0);
        assert_eq!(e.timeline_window, 5.0);
    }

    #[test]
    fn trims_are_remembered_per_edge_and_restored() {
        let mut e = editor();
        let id = e.project().clips[0].id;
        // 2 s off the start, 3 s off the end: the video is 15 s, the edges remember it.
        assert_eq!(e.trim_clip(id, true, 2.0), 2.0);
        assert_eq!(e.trim_clip(id, false, 3.0), 3.0);
        assert_eq!(e.timeline().duration, 15.0);
        let c = &e.project().clips[0];
        assert_eq!((c.start, c.end, c.trimmed_start, c.trimmed_end), (2.0, 17.0, 2.0, 3.0));
        // Split: each part keeps only its own outer edge's trim.
        e.split_at(10.0);
        let clips = e.project().clips.clone();
        assert_eq!((clips[0].trimmed_start, clips[0].trimmed_end), (2.0, 0.0));
        assert_eq!((clips[1].trimmed_start, clips[1].trimmed_end), (0.0, 3.0));
        // Restoring brings each edge back.
        assert_eq!(e.restore_trim(clips[0].id, true), 2.0);
        assert_eq!(e.restore_trim(clips[1].id, false), 3.0);
        assert_eq!(e.timeline().duration, 20.0);
        // Never trimmed shorter than the minimum.
        let first = e.project().clips[0].id;
        let removed = e.trim_clip(first, false, 100.0);
        assert!((e.project().clips[0].end - e.project().clips[0].start - MIN_TRIMMED_CLIP).abs() < 1e-9);
        assert!(removed > 9.0);
        // Restoring stops at the next clip's part of the recording.
        let second = e.project().clips[1].id;
        e.edit("Grow", false, |p| p.clips[1].start = 5.0);
        e.restore_trim(first, false);
        assert_eq!(e.project().clips[0].end, 5.0);
        let _ = second;
    }

    #[test]
    fn trimming_deletes_the_words_it_cuts() {
        let word = |start, end, text: &str| RecognizedWord { start, end, text: text.into() };
        let mut e = editor();
        e.set_transcript(&[word(1.0, 1.4, "Hello"), word(5.0, 5.4, "there")]);
        // Trimming the start past "Hello" deletes it; resetting brings it back.
        let id = e.project().clips[0].id;
        e.edit("Trim", false, |p| p.clips[0].start = 3.0);
        let deleted: Vec<bool> = e.project().transcript.iter().map(|w| w.is_deleted).collect();
        assert_eq!(deleted, [true, false]);
        e.reset_trim(id);
        assert!(e.project().transcript.iter().all(|w| !w.is_deleted));
    }

    #[test]
    fn regenerating_keeps_deleted_words_deleted() {
        let word = |start, end, text: &str| RecognizedWord { start, end, text: text.into() };
        let mut e = editor();
        e.set_transcript(&[word(1.0, 1.4, "Hello"), word(1.5, 1.9, "um"), word(2.0, 2.5, "there")]);
        let um = e.project().transcript[1].id;
        e.delete_words(&BTreeSet::from([um]));
        let clips = e.project().clips.clone();

        e.set_transcript(&[word(1.0, 1.4, "Hello"), word(1.55, 1.85, "uh"), word(2.0, 2.5, "there")]);
        let t = &e.project().transcript;
        assert_eq!(t.iter().map(|w| w.is_deleted).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!(e.project().clips, clips);
        assert!(e.undo());
        assert_eq!(e.project().transcript[1].text, "um");
    }
}
