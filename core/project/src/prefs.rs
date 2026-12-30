//! The app's settings and recent projects (`~/.config/screenshark/settings.json`) and
//! style presets (`~/.local/share/screenshark/Presets`, one JSON file each, as on the
//! Mac).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use screenshark_core::ProjectPackage;
use screenshark_core::package::StyleConfig;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{paths, toolbar_defaults};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Sort {
    #[default]
    LastOpened,
    Created,
    Name,
}

impl Sort {
    pub const ALL: [Sort; 3] = [Sort::LastOpened, Sort::Created, Sort::Name];

    pub fn title(self) -> &'static str {
        match self {
            Sort::LastOpened => "Last Opened",
            Sort::Created => "Date Created",
            Sort::Name => "Name",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Format {
    #[default]
    Mp4,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Quality {
    Studio,
    #[default]
    Social,
    Web,
    WebLow,
}

impl Quality {
    pub fn title(self) -> &'static str {
        match self {
            Quality::Studio => "Studio",
            Quality::Social => "Social media",
            Quality::Web => "Web",
            Quality::WebLow => "Web (low)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Both,
}

/// The export sheet's choices, remembered between exports.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportPrefs {
    pub format: Format,
    pub resolution: u32,
    pub frame_rate: u32,
    pub quality: Quality,
    pub codec: Codec,
    pub captions: bool,
    pub gif_loops: bool,
    /// Copy the exported file to the clipboard instead of keeping it in the exports folder.
    pub clipboard: bool,
}

impl Default for ExportPrefs {
    fn default() -> Self {
        Self {
            format: Format::Mp4,
            resolution: 720,
            frame_rate: 60,
            quality: Quality::Social,
            codec: Codec::H264,
            captions: false,
            gif_loops: true,
            clipboard: false,
        }
    }
}

impl ExportPrefs {
    pub const GIF_DEFAULTS: ExportPrefs = ExportPrefs {
        format: Format::Gif,
        resolution: 480,
        frame_rate: 15,
        // Screen Studio's GIF default: "High quality" off.
        quality: Quality::Social,
        codec: Codec::H264,
        captions: false,
        gif_loops: true,
        clipboard: false,
    };

    pub fn resolutions(&self) -> Vec<u32> {
        match self.format {
            Format::Mp4 => {
                let max = if matches!(self.quality, Quality::Web | Quality::WebLow) {
                    1080
                } else {
                    2160
                };
                [720, 1080, 2160]
                    .into_iter()
                    .filter(|r| *r <= max)
                    .collect()
            }
            Format::Gif => vec![480, 720, 1080],
        }
    }

    pub fn frame_rates(&self) -> Vec<u32> {
        match self.format {
            Format::Mp4 => vec![60, 50, 30, 25, 24, 20, 10],
            Format::Gif => vec![50, 30, 25, 20, 15, 10],
        }
    }

    /// Snaps resolution and frame rate to what the format and quality allow.
    pub fn normalize(&mut self) {
        let resolutions = self.resolutions();
        if !resolutions.contains(&self.resolution) {
            self.resolution = resolutions
                .iter()
                .copied()
                .filter(|r| *r <= self.resolution)
                .max()
                .unwrap_or(resolutions[resolutions.len() - 1]);
        }
        if !self.frame_rates().contains(&self.frame_rate) {
            self.frame_rate = *self
                .frame_rates()
                .iter()
                .min_by_key(|r| r.abs_diff(self.frame_rate))
                .unwrap_or(&30);
        }
        if (self.format == Format::Gif || self.clipboard) && self.codec == Codec::Both {
            self.codec = Codec::H264;
        }
        if self.format == Format::Gif && !matches!(self.quality, Quality::Studio | Quality::Social)
        {
            self.quality = Quality::Studio;
        }
    }

    pub fn bits_per_pixel(&self) -> f64 {
        match self.quality {
            Quality::Studio => 0.3,
            Quality::Social => 0.05,
            Quality::Web => 0.0175,
            Quality::WebLow => 0.0075,
        }
    }

    /// Estimated file size in bytes for an output of `w`×`h` pixels lasting `duration` s.
    pub fn estimated_size(&self, w: f64, h: f64, duration: f64) -> f64 {
        let fps = f64::from(self.frame_rate);
        if self.format == Format::Gif {
            return w * h * fps * 0.53 / 8.0 * duration;
        }
        let efficiency = match self.quality {
            Quality::Studio => 0.55,
            Quality::Social => 0.8,
            Quality::Web => 0.9,
            Quality::WebLow => 0.95,
        };
        let video = (w * h * fps * self.bits_per_pixel()).floor() * efficiency;
        let size = (video + 192_000.0) / 8.0 * duration;
        if self.codec == Codec::Both {
            size * 1.65
        } else {
            size
        }
    }

    /// Rough export time in seconds.
    pub fn estimated_time(&self, w: f64, h: f64, duration: f64) -> f64 {
        let four_k = 8_294_400.0;
        let px = w * h;
        let effective =
            four_k / 3.0 + (px - 921_600.0) * (four_k - four_k / 3.0) / (four_k - 921_600.0);
        let ms_per = 1_200_000.0 / 113_400.0 / four_k;
        let ms = effective * duration * f64::from(self.frame_rate) * ms_per * 2.0;
        (if self.format == Format::Gif {
            ms * 2.5
        } else {
            ms
        }) / 1000.0
    }
}

/// "12.3MB", "45MB", "1.2GB", as the export dialog shows sizes.
pub fn format_size(bytes: f64) -> String {
    let mut mb = bytes / 1_000_000.0;
    if mb < 25.0 {
        return format!("{mb:.1}MB");
    }
    mb = mb.round();
    if mb < 100.0 {
        return format!("{}MB", ((mb / 5.0).round() * 5.0) as i64);
    }
    mb = (mb / 10.0).round() * 10.0;
    if mb < 1000.0 {
        format!("{}MB", mb as i64)
    } else {
        format!("{:.1}GB", mb / 1000.0)
    }
}

pub fn format_duration(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as i64;
    if s < 60 {
        return format!("{} second{}", s.max(1), if s == 1 { "" } else { "s" });
    }
    let m = (s as f64 / 60.0).round() as i64;
    if m < 60 {
        return format!("{m} minute{}", if m == 1 { "" } else { "s" });
    }
    let (h, m) = (m / 60, m % 60);
    format!(
        "{h} hour{} {m} minute{}",
        if h == 1 { "" } else { "s" },
        if m == 1 { "" } else { "s" }
    )
}

/// The microphone choice that follows the desktop's default input.
pub const DEFAULT_MICROPHONE: &str = "@default";

/// What happens when a recording stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AfterRecording {
    /// A small window with a looping preview: Save, Copy, Edit.
    #[default]
    QuickExport,
    OpenEditor,
    CopyToClipboard,
    SaveToFile,
}

/// Which of the computer's sound to record (the Mac's three modes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(from = "SavedSystemAudio")]
pub enum SystemAudio {
    #[default]
    None,
    /// Everything apps play (but this app's own sounds).
    All,
    /// Only these apps.
    Apps(Vec<AudioAppChoice>),
}

/// An app whose sound is recorded, kept by its program so the choice survives restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioAppChoice {
    /// The program (an `AudioApp` id), or the app's name when that wasn't known.
    pub binary: String,
    pub name: String,
}

/// [`SystemAudio`] as saved, older versions' choice of one app too.
#[derive(Deserialize)]
enum SavedSystemAudio {
    None,
    All,
    Apps(Vec<AudioAppChoice>),
    /// A playback stream's node name (which changes from run to run) and its app's name.
    App(serde::de::IgnoredAny, String),
}

impl From<SavedSystemAudio> for SystemAudio {
    fn from(saved: SavedSystemAudio) -> Self {
        match saved {
            SavedSystemAudio::None => SystemAudio::None,
            SavedSystemAudio::All => SystemAudio::All,
            SavedSystemAudio::Apps(apps) => SystemAudio::Apps(apps),
            // Apps are matched by name too, until chosen again.
            SavedSystemAudio::App(_, name) => SystemAudio::Apps(vec![AudioAppChoice {
                binary: name.clone(),
                name,
            }]),
        }
    }
}

/// What to record from, chosen on the recording toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Source {
    #[default]
    Display,
    Window,
    /// Part of a display, chosen on the area picker.
    Area,
}

/// The last area recorded, chosen again next time while its display is still there.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LastArea {
    /// x, y, width, height in the desktop's logical pixels.
    pub rect: [i32; 4],
    /// The display it was on, the same way.
    pub display: [i32; 4],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub projects_folder: Option<PathBuf>,
    pub sort: Sort,
    /// When each project was last opened (Unix seconds), by path.
    pub last_opened: BTreeMap<String, u64>,
    /// Projects removed from the list.
    pub removed: BTreeSet<String>,
    pub favourite_backgrounds: Vec<String>,
    pub export: ExportPrefs,
    /// Each format's last choices (Screen Studio remembers them per format).
    pub export_mp4: Option<ExportPrefs>,
    pub export_gif: Option<ExportPrefs>,
    pub autosave: bool,
    /// Download and install the app's updates by themselves (within the license's support).
    pub auto_update: bool,
    pub use_last_style: bool,
    pub default_preset: Option<Uuid>,
    pub source: Source,
    pub last_area: Option<LastArea>,
    /// The camera to record (a device id), if any.
    pub camera: Option<String>,
    /// Highest camera resolution to record.
    pub max_camera_height: u32,
    /// Show the camera bubble while setting up.
    pub camera_preview: bool,
    /// The microphone to record: a device id, [`DEFAULT_MICROPHONE`], or none.
    pub microphone: Option<String>,
    /// What the computer plays, to record.
    pub system_audio: SystemAudio,
    /// Seconds of "get ready" before recording starts (0 for none).
    pub countdown: u32,
    pub frame_rate: u32,
    pub after_recording: AfterRecording,
    /// Sounds when recording starts and stops.
    pub play_sounds: bool,
    /// System-wide shortcuts are set up (through the desktop's portal).
    pub global_shortcuts: bool,
    /// The Mac's system-wide shortcuts were turned off (they're on unless asked).
    pub shortcuts_off: bool,
    /// "Don't ask again" on the warning about an enlarged pointer.
    pub ignore_pointer_size: bool,
    pub create_zooms: bool,
    /// Last zoom level chosen in the editor.
    pub last_zoom_level: f64,
    /// The rest of the last zoom style edited (Screen Studio remembers it across projects):
    /// presentation, loupe size, instant.
    pub last_zoom_style: Option<(screenshark_core::model::Presentation, f64, bool)>,
    /// Style of the last project edited (for "use last project settings").
    pub last_style: Option<serde_json::Value>,
    pub dark: Option<bool>,
    /// The Whisper model captions are generated with.
    pub speech_model: SpeechModel,
    /// While recording: dim everything outside what's recorded (the Mac's default).
    pub highlight_recorded_area: bool,
    /// While recording: hide the desktop's icons.
    pub hide_desktop_icons: bool,
    /// While recording: hide the app's taskbar button or Dock icon.
    pub hide_app_icon: bool,
    /// While recording: show the speaker notes.
    pub speaker_notes: bool,
    pub notes: String,
    /// 0–25; points per second = speed × font size ÷ 14, as on the Mac.
    pub notes_speed: f64,
    pub notes_font_size: f64,
    pub notes_opacity: f64,
    /// The Mac app's last recorded area, in global points.
    pub recorded_area: Option<[f64; 4]>,
    /// The Projects window's library: favourite projects, folders and which project is in
    /// which, projects exported, projects in the app's Trash, and grid or list.
    pub favourites: BTreeSet<String>,
    pub folders: Vec<Folder>,
    pub in_folder: BTreeMap<String, String>,
    pub exported: BTreeSet<String>,
    pub trashed: BTreeMap<String, Trashed>,
    pub library_view: LibraryView,
    /// The editor's preview loops (Screen Studio's "Enable loop playback").
    pub playback_loop: bool,
    /// The speed typing suggestions are applied at, 1.5–8.
    pub typing_speed: f64,
    /// The cursor loop's length last used (s), to bring back when looping's turned on.
    pub loop_before_end: f64,
    /// The inset last turned off, to bring back when it's turned on (as Screen Studio does).
    pub preferred_inset: Option<serde_json::Value>,
}

/// A folder in the Projects window's sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    /// Its colour, `#RRGGBB`.
    pub color: String,
}

/// A project in the app's Trash: where it was, and when it was moved there (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trashed {
    pub from: String,
    pub at: u64,
}

/// How the Projects window lays out its projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LibraryView {
    #[default]
    Grid,
    List,
}

/// [`Model`](screenshark_transcribe::Model), as settings store it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeechModel {
    #[default]
    Base,
    Small,
}

impl SpeechModel {
    pub const ALL: [SpeechModel; 2] = [SpeechModel::Base, SpeechModel::Small];

    pub fn model(self) -> screenshark_transcribe::Model {
        use screenshark_transcribe::Model;
        match self {
            SpeechModel::Base => Model::Base,
            SpeechModel::Small => Model::Small,
        }
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            projects_folder: None,
            sort: Sort::LastOpened,
            last_opened: BTreeMap::new(),
            removed: BTreeSet::new(),
            favourite_backgrounds: Vec::new(),
            export: ExportPrefs::default(),
            export_mp4: None,
            export_gif: None,
            autosave: true,
            auto_update: true,
            use_last_style: false,
            default_preset: None,
            source: toolbar_defaults::SOURCE,
            last_area: None,
            camera: None,
            max_camera_height: toolbar_defaults::MAX_CAMERA_HEIGHT,
            camera_preview: toolbar_defaults::CAMERA_PREVIEW,
            microphone: None,
            system_audio: toolbar_defaults::SYSTEM_AUDIO,
            countdown: toolbar_defaults::COUNTDOWN,
            frame_rate: toolbar_defaults::FRAME_RATE,
            after_recording: toolbar_defaults::AFTER_RECORDING,
            play_sounds: toolbar_defaults::PLAY_SOUNDS,
            playback_loop: false,
            typing_speed: 3.0,
            preferred_inset: None,
            loop_before_end: 1.0,
            global_shortcuts: false,
            shortcuts_off: false,
            ignore_pointer_size: false,
            create_zooms: toolbar_defaults::CREATE_ZOOMS,
            last_zoom_level: 2.0,
            last_zoom_style: None,
            last_style: None,
            dark: None,
            speech_model: SpeechModel::Base,
            highlight_recorded_area: toolbar_defaults::HIGHLIGHT_RECORDED_AREA,
            hide_desktop_icons: toolbar_defaults::HIDE_DESKTOP_ICONS,
            hide_app_icon: toolbar_defaults::HIDE_APP_ICON,
            speaker_notes: toolbar_defaults::SPEAKER_NOTES,
            notes: String::new(),
            notes_speed: 5.0,
            notes_font_size: 14.0,
            notes_opacity: 1.0,
            recorded_area: None,
            favourites: BTreeSet::new(),
            folders: Vec::new(),
            in_folder: BTreeMap::new(),
            exported: BTreeSet::new(),
            trashed: BTreeMap::new(),
            library_view: LibraryView::Grid,
        }
    }
}

fn config_file() -> PathBuf {
    paths::config_dir().join("settings.json")
}

fn store() -> &'static Mutex<Prefs> {
    static PREFS: OnceLock<Mutex<Prefs>> = OnceLock::new();
    PREFS.get_or_init(|| {
        let prefs = std::fs::read(config_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Mutex::new(prefs)
    })
}

/// Whether nothing has been saved yet: the app's first launch.
pub fn first_launch() -> bool {
    !config_file().exists()
}

/// The current settings.
pub fn get() -> Prefs {
    store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Changes the settings and saves them.
pub fn update(change: impl FnOnce(&mut Prefs)) {
    let mut prefs = store().lock().unwrap_or_else(PoisonError::into_inner);
    change(&mut prefs);
    let file = config_file();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&*prefs) {
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, file);
        }
    }
}

/// How the settings know a project: its canonical path.
pub fn key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn note_opened(path: &Path) {
    let k = key(path);
    update(|p| {
        p.last_opened.insert(k.clone(), now());
        p.removed.remove(&k);
    });
}

pub fn remove_from_recents(path: &Path) {
    let k = key(path);
    update(|p| {
        p.last_opened.remove(&k);
        p.removed.insert(k);
    });
}

/// Moves a project's history to its new location.
pub fn moved(from: &Path, to: &Path) {
    let (a, b) = (key(from), key(to));
    update(|p| {
        let t = p.last_opened.remove(&a).unwrap_or_else(now);
        p.last_opened.insert(b.clone(), t);
        // Its place in the library goes with it.
        if p.favourites.remove(&a) {
            p.favourites.insert(b.clone());
        }
        if p.exported.remove(&a) {
            p.exported.insert(b.clone());
        }
        if let Some(f) = p.in_folder.remove(&a) {
            p.in_folder.insert(b, f);
        }
    });
}

fn created(p: &ProjectPackage) -> u64 {
    std::fs::metadata(&p.path)
        .and_then(|m| m.created().or_else(|_| m.modified()))
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The projects folder's packages plus recently opened ones elsewhere, minus removed ones,
/// sorted.
pub fn projects(sort: Sort) -> Vec<ProjectPackage> {
    let prefs = get();
    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    for package in ProjectPackage::list(&paths::projects()) {
        let k = key(&package.path);
        if !prefs.removed.contains(&k) && seen.insert(k) {
            list.push(package);
        }
    }
    for path in prefs.last_opened.keys() {
        let p = PathBuf::from(path);
        if p.exists() && !prefs.removed.contains(path) && seen.insert(path.clone()) {
            list.push(ProjectPackage::new(p));
        }
    }
    let opened = |p: &ProjectPackage| prefs.last_opened.get(&key(&p.path)).copied();
    match sort {
        Sort::Name => list.sort_by_key(|p| p.name().to_lowercase()),
        Sort::Created => list.sort_by_key(|p| std::cmp::Reverse(created(p))),
        Sort::LastOpened => {
            list.sort_by_key(|p| std::cmp::Reverse(opened(p).unwrap_or_else(|| created(p))))
        }
    }
    list
}

// ---------------------------------------------------------------------------------------------
// Presets

#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub id: Uuid,
    pub name: String,
    pub style: StyleConfig,
}

pub const PRESET_EXTENSION: &str = "studiopreset";

fn preset_json(p: &Preset) -> Option<Vec<u8>> {
    let value = serde_json::json!({
        "id": p.id.to_string().to_uppercase(),
        "name": p.name,
        "style": serde_json::to_value(&p.style).ok()?,
    });
    serde_json::to_vec_pretty(&value).ok()
}

fn parse_preset(bytes: &[u8]) -> Option<Preset> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    Some(Preset {
        id: Uuid::parse_str(v.get("id")?.as_str()?).ok()?,
        name: v.get("name")?.as_str()?.to_string(),
        style: serde_json::from_value(v.get("style")?.clone()).ok()?,
    })
}

pub fn load_presets() -> Vec<Preset> {
    let Ok(entries) = std::fs::read_dir(paths::presets()) else {
        return Vec::new();
    };
    let mut list: Vec<Preset> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| parse_preset(&std::fs::read(e.path()).ok()?))
        .collect();
    list.sort_by_key(|p| p.name.to_lowercase());
    list
}

/// Where preset `id` is saved.
pub fn preset_path(id: Uuid) -> PathBuf {
    paths::presets().join(format!("{}.json", id.to_string().to_uppercase()))
}

pub fn save_preset(p: &Preset) -> Result<(), String> {
    let dir = paths::presets();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let json = preset_json(p).ok_or("couldn't encode the preset")?;
    std::fs::write(preset_path(p.id), json).map_err(|e| e.to_string())
}

pub fn delete_preset(p: &Preset) {
    let _ = std::fs::remove_file(
        paths::presets().join(format!("{}.json", p.id.to_string().to_uppercase())),
    );
    if get().default_preset == Some(p.id) {
        update(|s| s.default_preset = None);
    }
}

pub fn export_preset(p: &Preset, to: &Path) -> Result<(), String> {
    std::fs::write(to, preset_json(p).ok_or("couldn't encode the preset")?)
        .map_err(|e| e.to_string())
}

/// Adds a preset from a file, under a new id so it never replaces an existing one.
pub fn import_preset(from: &Path) -> Result<Preset, String> {
    let bytes = std::fs::read(from).map_err(|e| e.to_string())?;
    let mut p = parse_preset(&bytes).ok_or("not a preset file")?;
    p.id = Uuid::new_v4();
    save_preset(&p)?;
    Ok(p)
}

/// The style for a new recording: the last project's (if chosen), else the default preset,
/// else the built-in default.
/// The style new projects start from, as the Mac app's `PresetStore.defaultStyle`: the last
/// project's (if asked), else the default preset's, else the built-in one.
pub fn default_style() -> StyleConfig {
    let prefs = get();
    if prefs.use_last_style
        && let Some(style) = prefs
            .last_style
            .and_then(|v| serde_json::from_value(v).ok())
    {
        return style;
    }
    prefs
        .default_preset
        .and_then(|id| load_presets().into_iter().find(|p| p.id == id))
        .map(|p| p.style)
        .unwrap_or_default()
}

pub fn style_for_new_recording() -> StyleConfig {
    let prefs = get();
    if prefs.use_last_style
        && let Some(style) = prefs
            .last_style
            .and_then(|v| serde_json::from_value(v).ok())
    {
        return style;
    }
    let mut style = prefs
        .default_preset
        .and_then(|id| load_presets().into_iter().find(|p| p.id == id))
        .map(|p| p.style)
        .unwrap_or_default();
    style.zoom.auto_zoom = prefs.create_zooms;
    style
}
