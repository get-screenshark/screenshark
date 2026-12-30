//! Snapshots, recovery of unfinished recordings, and new projects.

use std::path::{Path, PathBuf};

use screenshark_capture::{
    PARTIAL_FILE, RecordingFolder, RecoveryError, create_project, package_base_name, recover,
    unfinished,
};
use screenshark_core::package::{InputEvents, RecordingMetadata, StyleConfig, read_json};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/modern.studiorec/recording")
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("osc-capture-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An unfinished recording: a snapshot, its events, and stand-in media files.
fn unfinished_recording(parent: &Path, name: &str) -> (PathBuf, RecordingMetadata) {
    let folder = parent.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let meta: RecordingMetadata = read_json(&fixture().join("recording.json")).unwrap();
    let events: InputEvents = read_json(&fixture().join("events.json")).unwrap();
    RecordingFolder::new(&folder)
        .snapshot(&meta, &events, &[])
        .unwrap();
    for file in ["screen.mov", "camera.mov", "microphone.m4a"] {
        std::fs::write(folder.join(file), b"media").unwrap();
    }
    (folder, meta)
}

#[test]
fn recovers_from_the_last_snapshot() {
    let parent = temp("recover");
    let (folder, meta) = unfinished_recording(&parent, "A");
    assert_eq!(unfinished(&parent, None), std::slice::from_ref(&folder));
    assert!(unfinished(&parent, Some(&folder)).is_empty());

    // The screen file was cut short; the camera file is unreadable.
    let recovered = recover(&folder, |p| match p.file_name()?.to_str()? {
        "screen.mov" => Some(9.5),
        "microphone.m4a" => Some(11.0),
        _ => None,
    })
    .unwrap();
    assert_eq!(recovered.duration, 9.5f64.min(meta.duration));
    assert_eq!(recovered.camera_file, None);
    assert_eq!(recovered.microphone_file.as_deref(), Some("microphone.m4a"));
    assert!(folder.join("recording.json").exists() && !folder.join(PARTIAL_FILE).exists());
    assert!(unfinished(&parent, None).is_empty());

    // Too little video: nothing to recover.
    let (empty, _) = unfinished_recording(&parent, "B");
    assert!(matches!(
        recover(&empty, |_| Some(0.1)),
        Err(RecoveryError::NothingRecorded)
    ));
    std::fs::remove_dir_all(&parent).unwrap();
}

#[test]
fn creates_projects_like_the_mac_app() {
    let parent = temp("create");
    let projects = parent.join("Projects");
    let (folder, mut meta) = unfinished_recording(&parent, "A");
    meta.duration = 11.6;
    RecordingFolder::new(&folder)
        .finish(
            &meta,
            &read_json(&fixture().join("events.json")).unwrap(),
            &[],
        )
        .unwrap();

    let package = create_project(
        &folder,
        &meta,
        &projects,
        StyleConfig::default(),
        Some(0.001),
    )
    .unwrap();
    assert!(!folder.exists(), "the recording moved into the package");
    assert_eq!(package.name(), package_base_name(&meta));
    assert!(package.name().starts_with("Firefox 2026-10-15 at "));
    let project = package.load_project().unwrap();
    assert_eq!(project.clips.len(), 1);
    assert_eq!(project.clips[0].end, 11.6);
    // Automatic zooms from the fixture's clicks.
    assert!(!project.zooms.is_empty() && project.zooms.iter().all(|z| z.is_auto));
    // A near-silent microphone starts muted.
    assert!(project.style.audio.mute_microphone);

    // A second recording with the same name gets " 2".
    let (again, _) = unfinished_recording(&parent, "B");
    let second = create_project(&again, &meta, &projects, StyleConfig::default(), None).unwrap();
    assert_eq!(second.name(), format!("{} 2", package_base_name(&meta)));
    assert!(!second.load_project().unwrap().style.audio.mute_microphone);
    std::fs::remove_dir_all(&parent).unwrap();
}
