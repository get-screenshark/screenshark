//! Finding and opening a project for a tool, saving its edits (with a history for `undo`),
//! and the two clocks: output time (the edited video, what frames and exports show) and
//! source time (the recording, what `project.json` stores).

use std::path::{Path, PathBuf};

use screenshark_core::ProjectPackage;
use screenshark_core::editor::Editor;
use screenshark_core::package::{InputEvents, RecordingMetadata};
use screenshark_core::timeline::Timeline;
use screenshark_project::paths;
use serde_json::Value;

/// Most edits kept for `undo`.
const HISTORY: usize = 100;

/// A project open for a tool.
pub struct Opened {
    pub package: ProjectPackage,
    pub meta: RecordingMetadata,
    pub events: InputEvents,
    pub engine: Editor,
}

/// The projects, newest first.
pub fn all() -> Vec<ProjectPackage> {
    let mut list = ProjectPackage::list(&paths::projects());
    list.sort_by_key(|p| std::cmp::Reverse(modified(&p.project_path())));
    list
}

fn modified(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
}

/// The project `reference` names: a path to a `.studiorec` package, else a project's name
/// (exactly, else the newest whose name contains it); none (or "latest"): the newest.
pub fn find(reference: Option<&str>) -> Result<PathBuf, String> {
    let reference = reference
        .map(str::trim)
        .filter(|r| !r.is_empty() && *r != "latest");
    let Some(reference) = reference else {
        return all()
            .into_iter()
            .next()
            .map(|p| p.path)
            .ok_or_else(|| format!("No projects in {}", paths::projects().display()));
    };
    let path = PathBuf::from(reference);
    if path.join("project.json").is_file() {
        return Ok(path);
    }
    let wanted = reference.to_lowercase();
    let list = all();
    list.iter()
        .find(|p| p.name().to_lowercase() == wanted)
        .or_else(|| {
            list.iter()
                .find(|p| p.name().to_lowercase().contains(&wanted))
        })
        .map(|p| p.path.clone())
        .ok_or_else(|| format!("No project matches \"{reference}\" (list_projects shows them)"))
}

/// Opens the project in `args.project`.
pub fn open(args: &Value) -> Result<Opened, String> {
    open_path(&find(args.get("project").and_then(Value::as_str))?)
}

pub fn open_path(path: &Path) -> Result<Opened, String> {
    let package = ProjectPackage::new(path);
    let project = package.load_project().map_err(|e| e.to_string())?;
    let meta = package.load_metadata().map_err(|e| e.to_string())?;
    let events = package.load_events(&meta).unwrap_or_default();
    let mut engine = Editor::new(project, meta.duration, !events.mouse.is_empty());
    engine.recording_size = screenshark_core::Size::new(
        meta.capture_rect.w * meta.point_scale,
        meta.capture_rect.h * meta.point_scale,
    );
    Ok(Opened {
        package,
        meta,
        events,
        engine,
    })
}

impl Opened {
    pub fn timeline(&self) -> Timeline {
        self.engine.timeline()
    }

    /// The edited video's length (s).
    pub fn duration(&self) -> f64 {
        self.timeline().duration
    }

    /// Output time → source time.
    pub fn source(&self, t: f64) -> f64 {
        self.timeline().source_time(t.clamp(0.0, self.duration()))
    }

    /// Source time → output time; `None` when that moment was cut.
    pub fn output(&self, s: f64) -> Option<f64> {
        self.timeline().output_time(s).map(round)
    }

    /// Source time → the nearest output time (for an item's ends).
    pub fn nearest_output(&self, s: f64) -> f64 {
        round(self.timeline().nearest_output_time(s))
    }

    /// Saves the edits, keeping the project as it was for `undo`. The editor, if it has the
    /// project open, picks the change up when it next opens it.
    pub fn save(&mut self) -> Result<(), String> {
        if !self.engine.has_unsaved_changes {
            return Ok(());
        }
        let history = history_folder(&self.package);
        std::fs::create_dir_all(&history).map_err(|e| e.to_string())?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        std::fs::copy(
            self.package.project_path(),
            history.join(format!("{stamp}.json")),
        )
        .map_err(|e| e.to_string())?;
        prune(&history);
        self.package
            .save_project(self.engine.project())
            .map_err(|e| e.to_string())?;
        self.engine.mark_saved();
        Ok(())
    }
}

/// Where a package's earlier versions are kept for `undo`.
pub fn history_folder(package: &ProjectPackage) -> PathBuf {
    package.cache_folder().join("agent-history")
}

/// The saved versions, oldest first.
pub fn history(package: &ProjectPackage) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(history_folder(package))
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "json"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn prune(folder: &Path) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    let extra = files.len().saturating_sub(HISTORY);
    for f in &files[..extra] {
        let _ = std::fs::remove_file(f);
    }
}

/// Seconds to the millisecond, for readable output.
pub fn round(t: f64) -> f64 {
    (t * 1000.0).round() / 1000.0
}
