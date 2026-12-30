//! Turning a finished recording into a project package, as the Mac app does.

use std::path::{Path, PathBuf};

use screenshark_core::ProjectPackage;
use screenshark_core::auto_edits::{AutoZoomOptions, auto_zooms};
use screenshark_core::package::project::ZoomRange;
use screenshark_core::package::{
    InputEvents, PackageError, Project, RecordingMetadata, StyleConfig, Timestamp,
};

/// A microphone whose loudest 50 ms stays below this RMS picked up only room noise: the
/// project starts with it muted.
pub const QUIET_MICROPHONE: f64 = 0.003;

/// `"Source 2026-10-15 at 21.53.38"` in local time.
pub fn package_base_name(meta: &RecordingMetadata) -> String {
    let when = jiff::Timestamp::from_second(meta.created_at.0)
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d at %H.%M.%S")
                .to_string()
        })
        .unwrap_or_else(|_| meta.created_at.to_iso8601());
    format!("{} {when}", meta.source_name)
}

fn io(path: &Path, source: std::io::Error) -> PackageError {
    PackageError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Moves `from` to `to`, copying when they are on different file systems.
fn move_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_dir(from, to)?;
    std::fs::remove_dir_all(from)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Moves the finished recording in `folder` into a new package in `parent` and creates its
/// default project: the whole recording, automatic zooms from the clicks if the style asks for
/// them, and the microphone muted if `microphone_peak` (see [`QUIET_MICROPHONE`]) shows it
/// picked up nothing but room noise.
pub fn create_project(
    folder: &Path,
    meta: &RecordingMetadata,
    parent: &Path,
    style: StyleConfig,
    microphone_peak: Option<f64>,
) -> Result<ProjectPackage, PackageError> {
    std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    let base = package_base_name(meta);
    let name = |n: u32| {
        let stem = if n == 1 {
            base.clone()
        } else {
            format!("{base} {n}")
        };
        parent.join(format!("{stem}.{}", ProjectPackage::EXTENSION))
    };
    let mut n = 1;
    let mut path: PathBuf = name(n);
    while path.exists() {
        n += 1;
        path = name(n);
    }
    std::fs::create_dir_all(&path).map_err(|e| io(&path, e))?;
    let package = ProjectPackage::new(path);
    move_dir(folder, &package.recording_folder()).map_err(|e| io(folder, e))?;

    let events: InputEvents = package.load_events(meta).unwrap_or_default();
    let mut project = Project::new(base, style, meta.duration);
    if project.style.zoom.auto_zoom {
        let options = AutoZoomOptions::default();
        project.zooms = auto_zooms(&events.scene_clicks(), meta.duration, &options)
            .iter()
            .map(ZoomRange::from_model)
            .collect();
    }
    if microphone_peak.is_some_and(|p| p < QUIET_MICROPHONE) {
        project.style.audio.mute_microphone = true;
    }
    project.created_at = Timestamp::now();
    package.save_project(&project)?;
    Ok(package)
}
