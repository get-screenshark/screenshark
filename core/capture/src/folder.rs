//! A recording's folder: periodic snapshots while recording (so a crash loses nothing), the
//! final description when it stops, and recovery of recordings that never finished.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use screenshark_core::package::recording::{CursorImageInfo, InputEvents};
use screenshark_core::package::{PackageError, RecordingMetadata, read_json, write_json};

/// Written every few seconds while recording; its presence without `recording.json` marks an
/// unfinished recording.
pub const PARTIAL_FILE: &str = "recording-partial.json";

/// The folder a recording is written into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingFolder {
    pub path: PathBuf,
}

impl RecordingFolder {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Saves what was captured so far.
    pub fn snapshot(
        &self,
        meta: &RecordingMetadata,
        events: &InputEvents,
        cursors: &[CursorImageInfo],
    ) -> Result<(), PackageError> {
        write_json(&self.path.join(&meta.events_file), events)?;
        write_json(&self.path.join(&meta.cursors_file), &cursors)?;
        write_json(&self.path.join(PARTIAL_FILE), meta)
    }

    /// Writes the final events, cursors and `recording.json`, and drops the snapshot.
    pub fn finish(
        &self,
        meta: &RecordingMetadata,
        events: &InputEvents,
        cursors: &[CursorImageInfo],
    ) -> Result<(), PackageError> {
        write_json(&self.path.join(&meta.events_file), events)?;
        write_json(&self.path.join(&meta.cursors_file), &cursors)?;
        write_json(&self.path.join("recording.json"), meta)?;
        let _ = std::fs::remove_file(self.path.join(PARTIAL_FILE));
        Ok(())
    }
}

/// Why a recording can't be recovered.
#[derive(Debug)]
pub enum RecoveryError {
    Package(PackageError),
    /// Too little video was written.
    NothingRecorded,
}

impl std::fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecoveryError::Package(e) => write!(f, "{e}"),
            RecoveryError::NothingRecorded => write!(f, "no video frames were captured"),
        }
    }
}

impl std::error::Error for RecoveryError {}

impl From<PackageError> for RecoveryError {
    fn from(e: PackageError) -> Self {
        RecoveryError::Package(e)
    }
}

/// Recordings in `parent` that never finished (the app quit or crashed), oldest first.
/// `excluding` is a recording in progress.
pub fn unfinished(parent: &Path, excluding: Option<&Path>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|dir| {
            Some(dir.as_path()) != excluding
                && dir.join(PARTIAL_FILE).exists()
                && !dir.join("recording.json").exists()
                && dir.join("screen.mov").exists()
        })
        .map(|dir| {
            let made = std::fs::metadata(&dir)
                .and_then(|m| m.created().or_else(|_| m.modified()))
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (made, dir)
        })
        .collect();
    found.sort_by_key(|(made, _)| *made);
    found.into_iter().map(|(_, dir)| dir).collect()
}

/// Finalizes an unfinished recording from its last snapshot and the media actually written:
/// `duration(file)` gives a media file's readable length in seconds. Media that can't be read
/// is left out.
pub fn recover(
    folder: &Path,
    duration: impl Fn(&Path) -> Option<f64>,
) -> Result<RecordingMetadata, RecoveryError> {
    let mut meta: RecordingMetadata = read_json(&folder.join(PARTIAL_FILE))?;
    let video = duration(&folder.join(&meta.screen_file)).unwrap_or(0.0);
    if !video.is_finite() || video <= 0.2 {
        return Err(RecoveryError::NothingRecorded);
    }
    meta.duration = if meta.duration > 0.0 {
        meta.duration.min(video)
    } else {
        video
    };
    for file in [
        &mut meta.camera_file,
        &mut meta.microphone_file,
        &mut meta.system_audio_file,
    ] {
        if file
            .as_ref()
            .is_some_and(|f| duration(&folder.join(f)).unwrap_or(0.0) <= 0.0)
        {
            *file = None;
        }
    }
    write_json(&folder.join("recording.json"), &meta)?;
    let _ = std::fs::remove_file(folder.join(PARTIAL_FILE));
    Ok(meta)
}
