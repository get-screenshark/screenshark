//! Project packages on disk, in the format the Mac app writes:
//!
//! ```text
//! Name.studiorec/
//!   project.json        edits and style            (project::Project)
//!   recording/          raw capture
//!     recording.json    what was captured          (recording::RecordingMetadata)
//!     events.json       mouse, clicks, keys, focus (recording::InputEvents)
//!     cursors.json      cursor images              (recording::CursorImageInfo)
//!     cursors/          cursor PNGs
//!     screen.mov, camera.mov, microphone.m4a, …
//! ```

pub(crate) mod json;
pub mod project;
pub mod recording;
pub mod style;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use json::Timestamp;

use crate::geometry::{Point, Size};
use crate::layout::FaceSample;
use crate::timeline::TimeRange;
pub use project::Project;
pub use recording::{CursorImageInfo, InputEvents, RecordingMetadata};
pub use style::StyleConfig;

/// Why a package file could not be read or written.
#[derive(Debug)]
pub enum PackageError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PackageError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            PackageError::Json { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for PackageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PackageError::Io { source, .. } => Some(source),
            PackageError::Json { source, .. } => Some(source),
        }
    }
}

/// A `.studiorec` package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectPackage {
    pub path: PathBuf,
}

impl ProjectPackage {
    /// The package folder's extension.
    pub const EXTENSION: &'static str = "studiorec";

    /// The package at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The package's name: its folder name without the extension.
    pub fn name(&self) -> String {
        self.path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn project_path(&self) -> PathBuf {
        self.path.join("project.json")
    }

    pub fn recording_folder(&self) -> PathBuf {
        self.path.join("recording")
    }

    /// A file of the recording, by the name `recording.json` gives it.
    pub fn file(&self, name: Option<&str>) -> Option<PathBuf> {
        name.map(|n| self.recording_folder().join(n))
    }

    pub fn load_project(&self) -> Result<Project, PackageError> {
        read_json(&self.project_path())
    }

    /// Writes `project` with `updated_at` set to now, replacing the file atomically.
    pub fn save_project(&self, project: &Project) -> Result<(), PackageError> {
        let mut project = project.clone();
        project.updated_at = Timestamp::now();
        write_json(&self.project_path(), &project)
    }

    pub fn load_metadata(&self) -> Result<RecordingMetadata, PackageError> {
        read_json(&self.recording_folder().join("recording.json"))
    }

    pub fn load_events(&self, meta: &RecordingMetadata) -> Result<InputEvents, PackageError> {
        read_json(&self.recording_folder().join(&meta.events_file))
    }

    /// The recorded cursor images. Entries of older recordings lack `visible_height`; the host
    /// measures it from the PNGs.
    pub fn load_cursors(
        &self,
        meta: &RecordingMetadata,
    ) -> Result<Vec<CursorImageInfo>, PackageError> {
        read_json(&self.recording_folder().join(&meta.cursors_file))
    }

    /// The folder holding the cursor PNGs.
    pub fn cursors_folder(&self, meta: &RecordingMetadata) -> PathBuf {
        let list = self.recording_folder().join(&meta.cursors_file);
        list.parent()
            .map_or_else(|| self.recording_folder(), Path::to_path_buf)
            .join("cursors")
    }

    /// The folder of derived data (face track, silences, click sounds).
    pub fn cache_folder(&self) -> PathBuf {
        self.path.join("cache")
    }

    /// The hover highlights found in the screen video (`cache/hovers.json`): when, and where
    /// (capture points).
    pub fn cached_hovers(&self) -> Option<Vec<(f64, Point)>> {
        #[derive(Deserialize)]
        struct HoverFile {
            hovers: Vec<[f64; 3]>,
        }
        let file: HoverFile = read_json(&self.cache_folder().join("hovers.json")).ok()?;
        Some(file.hovers.iter().map(|&[t, x, y]| (t, Point::new(x, y))).collect())
    }

    /// Remembers the hover highlights (see [`cached_hovers`](Self::cached_hovers)).
    pub fn save_hovers(&self, hovers: &[(f64, Point)]) -> Result<(), PackageError> {
        let folder = self.cache_folder();
        fs::create_dir_all(&folder).map_err(|source| PackageError::Io { path: folder.clone(), source })?;
        let list: Vec<[f64; 3]> = hovers.iter().map(|(t, p)| [*t, p.x, p.y]).collect();
        write_json(&folder.join("hovers.json"), &serde_json::json!({ "hovers": list }))
    }

    /// The webcam video's pixel size (`cache/camera.json`), once the editor has measured it.
    pub fn cached_camera_size(&self) -> Option<Size> {
        #[derive(Deserialize)]
        struct CameraFile {
            width: f64,
            height: f64,
        }
        let file: CameraFile = read_json(&self.cache_folder().join("camera.json")).ok()?;
        Some(Size::new(file.width, file.height))
    }

    /// Remembers the webcam video's pixel size (see [`cached_camera_size`](Self::cached_camera_size)).
    pub fn save_camera_size(&self, width: u32, height: u32) -> Result<(), PackageError> {
        let folder = self.cache_folder();
        fs::create_dir_all(&folder).map_err(|source| PackageError::Io { path: folder.clone(), source })?;
        write_json(
            &self.cache_folder().join("camera.json"),
            &serde_json::json!({ "width": width, "height": height }),
        )
    }

    /// The cached face track (`cache/faces.json`), if the camera has been analysed.
    pub fn cached_faces(&self) -> Option<Vec<FaceSample>> {
        #[derive(Deserialize)]
        struct Sample {
            t: f64,
            x: f64,
            y: f64,
        }
        #[derive(Deserialize)]
        struct FaceFile {
            samples: Vec<Sample>,
        }
        let file: FaceFile = read_json(&self.cache_folder().join("faces.json")).ok()?;
        Some(
            file.samples
                .iter()
                .map(|s| FaceSample {
                    t: s.t,
                    position: Point::new(s.x, s.y),
                })
                .collect(),
        )
    }

    /// The cached silences of the microphone (`cache/silences.json`), if analysed.
    pub fn cached_silences(&self) -> Option<Vec<TimeRange>> {
        #[derive(Deserialize)]
        struct SilenceFile {
            ranges: Vec<Vec<f64>>,
        }
        let file: SilenceFile = read_json(&self.cache_folder().join("silences.json")).ok()?;
        Some(
            file.ranges
                .iter()
                .filter_map(|r| match r.as_slice() {
                    [lo, hi] => Some(TimeRange::new(*lo, *hi)),
                    _ => None,
                })
                .collect(),
        )
    }

    /// The packages in `folder`, most recently modified first.
    pub fn list(folder: &Path) -> Vec<ProjectPackage> {
        let Ok(entries) = fs::read_dir(folder) else {
            return Vec::new();
        };
        let mut found: Vec<(SystemTime, PathBuf)> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == Self::EXTENSION))
            .map(|p| {
                let modified = fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (modified, p)
            })
            .collect();
        found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        found
            .into_iter()
            .map(|(_, p)| ProjectPackage::new(p))
            .collect()
    }
}

/// Reads and decodes a JSON file.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, PackageError> {
    let bytes = fs::read(path).map_err(|source| PackageError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| PackageError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Encodes `value` as pretty JSON with sorted keys and replaces `path` atomically: the data
/// goes to a temporary file in the same folder, which is then renamed over `path`.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), PackageError> {
    let bytes = json::to_vec(value).map_err(|source| PackageError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    let io_err = |source| PackageError::Io {
        path: path.to_path_buf(),
        source,
    };
    let name = path
        .file_name()
        .ok_or_else(|| io_err(io::Error::from(io::ErrorKind::InvalidInput)))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(temp_name);
    fs::write(&temp, &bytes).map_err(io_err)?;
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io_err(e)
    })
}
