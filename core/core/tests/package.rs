//! Reading and writing project packages in the Mac app's format.
//!
//! `fixtures/` holds two packages saved by the Mac app (key labels and codes scrubbed):
//! `legacy` from an early version with old field names, `modern` from the current one.
//! Set `OSC_SAMPLES_DIR` to a folder of `.studiorec` packages to also check those.

use std::path::{Path, PathBuf};

use screenshark_core::model::{
    CameraLayout, CursorTheme, MaskKind, Presentation, ShadowMode, ZoomMode,
};
use screenshark_core::package::style::{Background, ClickSound, MicPreset};
use screenshark_core::package::{
    Project, ProjectPackage, StyleConfig, Timestamp, read_json, write_json,
};
use screenshark_core::scene::{Scene, SceneInputs};
use screenshark_core::{Point, Size};
use serde_json::{Value, json};

fn fixture(name: &str) -> ProjectPackage {
    ProjectPackage::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("{name}.studiorec")),
    )
}

/// `value` with every number as an `f64`, so `1` and `1.0` compare equal.
fn normalize(value: Value) -> Value {
    match value {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, normalize(v))).collect())
        }
        other => other,
    }
}

/// Decodes `text` as `T`, encodes it again, and returns both sides normalized.
fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(text: &str) -> (Value, Value) {
    let decoded: T = serde_json::from_str(text).unwrap();
    let original = normalize(serde_json::from_str(text).unwrap());
    let encoded = normalize(serde_json::to_value(&decoded).unwrap());
    (original, encoded)
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("osc-package-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn modern_files_round_trip_exactly() {
    let p = fixture("modern");
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
    let rec = p.recording_folder();

    let (a, b) = round_trip::<Project>(&read(p.project_path()));
    assert_eq!(a, b, "project.json");
    let (a, b) = round_trip::<screenshark_core::package::RecordingMetadata>(&read(
        rec.join("recording.json"),
    ));
    assert_eq!(a, b, "recording.json");
    let (a, b) = round_trip::<screenshark_core::package::InputEvents>(&read(
        rec.join("events.json"),
    ));
    assert_eq!(a, b, "events.json");
    let (a, b) = round_trip::<Vec<screenshark_core::package::CursorImageInfo>>(&read(
        rec.join("cursors.json"),
    ));
    assert_eq!(a, b, "cursors.json");
}

#[test]
fn modern_project_reads() {
    let p = fixture("modern");
    let project = p.load_project().unwrap();
    assert_eq!(project.name, "Firefox 2026-10-15 at 21.53.38");
    assert_eq!(project.created_at.to_iso8601(), "2026-10-15T16:23:38Z");
    assert_eq!(project.clips.len(), 1);
    assert_eq!(project.zooms[0].mode, ZoomMode::FollowCursor);
    assert!(project.zooms[0].is_auto);
    assert_eq!(
        project.style.background,
        Background::Wallpaper("Aurora".into())
    );

    let meta = p.load_metadata().unwrap();
    assert_eq!(meta.camera_file.as_deref(), Some("camera.mov"));
    assert_eq!(meta.window_id, Some(961));
    assert_eq!(meta.display_id, None);
    assert_eq!(meta.screen_size, Size::new(2940.0, 1724.0));

    let events = p.load_events(&meta).unwrap();
    assert_eq!((events.clicks.len(), events.keys.len()), (4, 23));
    assert!(events.focus.iter().any(|f| f.caret.is_some()));
    assert!(!p.load_cursors(&meta).unwrap().is_empty());
}

/// An early project: old field names and nested objects missing newer fields, read the way the
/// Mac app reads them.
#[test]
fn legacy_project_migrates_like_the_mac_app() {
    let project = fixture("legacy").load_project().unwrap();
    let s = &project.style;

    // No `voiceovers` or `transcript` arrays.
    assert!(project.voiceovers.is_empty() && project.transcript.is_empty());
    assert_eq!(
        project.zooms[0].mode,
        ZoomMode::Manual(Point::new(0.5, 0.5))
    );
    // `corner: bottomRight` and a roundness where 1 meant a circle.
    assert_eq!(s.camera.position, Point::new(1.0, 1.0));
    assert_eq!(s.camera.roundness, 0.5);
    assert!(s.camera.mirror);
    assert_eq!(s.camera.size, 0.24);
    // `reduceNoise: true` before presets existed.
    assert_eq!(s.audio.mic_preset, MicPreset::NoiseReduction);
    assert_eq!(s.audio.music_volume, 0.15);
    // A cursor size multiplier, and a corner radius as a fraction of the screen.
    assert!((s.cursor.size - 1.6 * 32.0).abs() < 1e-9);
    assert_eq!(s.corner_radius, 16.0);
    // Captions no smaller than 0.05.
    assert_eq!(s.captions.size, 0.05);
    // `zoom` lacks newer fields, so the whole object falls back to its defaults (motion blur
    // 1, not the stored 0.6), as on the Mac.
    assert_eq!(s.zoom.motion_blur, 1.0);
    // Fields this file never had.
    assert_eq!(s.shadow_mode, ShadowMode::Directional);
    assert!(!s.device.is_enabled);
}

#[test]
fn reading_is_stable() {
    for name in ["legacy", "modern"] {
        let once = fixture(name).load_project().unwrap();
        let text = serde_json::to_string(&once).unwrap();
        let twice: Project = serde_json::from_str(&text).unwrap();
        assert_eq!(once, twice, "{name}");
    }
}

/// Every kind of timeline item and background, in the exact shapes Swift's `Codable` writes.
#[test]
fn every_item_kind_round_trips() {
    let text = r#"{
      "id": "8E663EB8-70DE-4B30-B757-16BA9E676253", "name": "All", "createdAt": "2026-10-15T16:23:38Z",
      "updatedAt": "2026-10-16T08:00:00Z",
      "style": {"background": {"gradient": {"_0": [{"r": 1, "g": 0, "b": 0, "a": 1}, {"r": 0, "g": 0, "b": 1, "a": 0.5}], "angle": 45}}},
      "clips": [
        {"id": "B301CA4C-AC3B-4BEA-98D0-5A27A831CD24", "start": 0, "end": 4, "speed": 2, "volume": 0.5,
         "systemVolume": 0, "hideCursor": true, "disableSmoothing": true}
      ],
      "zooms": [
        {"id": "64C9321E-E22C-4257-80E1-63AE286C3F90", "start": 1, "end": 2, "scale": 3, "mode": {"manual": {"_0": [0.25, 0.75]}},
         "isAuto": false, "isEnabled": false, "presentation": "loupe", "loupeRadius": 0.5, "isInstant": true}
      ],
      "cameraLayouts": [
        {"id": "11111111-2222-3333-4444-555555555555", "start": 0, "end": 1, "layout": "sideBySide", "isEnabled": true}
      ],
      "masks": [
        {"id": "21111111-2222-3333-4444-555555555555", "start": 0, "end": 1, "kind": "highlight",
         "rect": [[0.1, 0.2], [0.3, 0.4]], "isEnabled": false, "opacity": 0.5}
      ],
      "texts": [
        {"id": "31111111-2222-3333-4444-555555555555", "start": 0, "end": 1, "text": "Hello",
         "position": [0.5, 0.12], "size": 0.06, "color": {"r": 1, "g": 1, "b": 1, "a": 1}, "showsBackground": true}
      ],
      "captions": [
        {"id": "41111111-2222-3333-4444-555555555555", "start": 0, "end": 1, "text": "Hi there"}
      ],
      "transcript": [
        {"id": "51111111-2222-3333-4444-555555555555", "start": 0, "end": 0.4, "text": "Hi", "isDeleted": false, "isHidden": true}
      ],
      "voiceovers": [
        {"id": "61111111-2222-3333-4444-555555555555", "start": 1, "end": 3, "outputStart": 0.5, "duration": 2,
         "file": "voiceovers/a.m4a", "volume": 1, "attachment": "independent", "muteOriginal": true}
      ]
    }"#;
    let project: Project = serde_json::from_str(text).unwrap();
    assert_eq!(project.zooms[0].presentation, Presentation::Loupe);
    assert_eq!(project.camera_layouts[0].layout, CameraLayout::SideBySide);
    assert_eq!(project.masks[0].kind, MaskKind::Highlight);
    assert!(
        matches!(&project.style.background, Background::Gradient { colors, angle } if colors.len() == 2 && *angle == 45.0)
    );

    // Items written exactly as read (the style gains its defaults, so compare the rest).
    let mut original = normalize(serde_json::from_str(text).unwrap());
    let mut encoded = normalize(serde_json::to_value(&project).unwrap());
    let background = encoded["style"]["background"].clone();
    for v in [&mut original, &mut encoded] {
        v.as_object_mut().unwrap().remove("style");
    }
    assert_eq!(original, encoded);
    assert_eq!(
        normalize(background),
        normalize(
            json!({"gradient": {"_0": [{"r": 1, "g": 0, "b": 0, "a": 1}, {"r": 0, "g": 0, "b": 1, "a": 0.5}], "angle": 45}})
        )
    );

    for (background, expected) in [
        (
            Background::Color(screenshark_core::Color::WHITE),
            json!({"color": {"_0": {"r": 1, "g": 1, "b": 1, "a": 1}}}),
        ),
        (
            Background::Wallpaper("Aurora".into()),
            json!({"wallpaper": {"_0": "Aurora"}}),
        ),
        (Background::SystemWallpaper, json!({"systemWallpaper": {}})),
        (
            Background::Image {
                path: "bg.png".into(),
            },
            json!({"image": {"path": "bg.png"}}),
        ),
    ] {
        let written = serde_json::to_value(&background).unwrap();
        assert_eq!(normalize(written.clone()), normalize(expected));
        assert_eq!(
            serde_json::from_value::<Background>(written).unwrap(),
            background
        );
    }
}

#[test]
fn old_click_sounds_read_as_recordings() {
    // The synthesized sounds were replaced by recordings; projects that chose one keep a sound.
    for (old, now) in [
        ("classic", ClickSound::Mouse),
        ("mxMaster", ClickSound::Mouse),
        ("clickyMouse", ClickSound::Mouse),
        ("soft", ClickSound::MagicMouse),
        ("softMouse", ClickSound::MagicMouse),
        ("clicky", ClickSound::Clicky),
        ("none", ClickSound::None),
    ] {
        let style: StyleConfig = serde_json::from_value(json!({"cursor": {"clickSound": old}})).unwrap();
        assert_eq!(style.cursor.click_sound, now, "{old}");
    }
}

#[test]
fn style_reads_leniently() {
    // Wrong types and unknown values keep the defaults; strict nested objects fall back whole.
    let style: StyleConfig = serde_json::from_value(json!({
        "padding": "wide",
        "cursor": {"theme": "sparkly", "size": 64, "smoothing": false},
        "zoom": {"autoZoom": false},
        "camera": {"look": "film", "split": {"direction": "vertical", "flip": true, "padded": false}},
        "captions": {"size": 0.08, "reveal": "word"},
        "audio": {"micPreset": "podcast", "reduceNoise": true}
    }))
    .unwrap();
    let d = StyleConfig::default();
    assert_eq!(style.padding, d.padding);
    assert_eq!(style.cursor.theme, CursorTheme::Recorded);
    assert_eq!((style.cursor.size, style.cursor.smoothing), (64.0, false));
    assert_eq!(style.zoom, d.zoom);
    assert!(style.camera.split.flip && !style.camera.split.padded);
    assert_eq!(style.captions.size, 0.08);
    assert_eq!(style.audio.mic_preset, MicPreset::Podcast);
    assert!(style.to_model().camera.has_look);

    // A project needs only its identity; `updatedAt` defaults to `createdAt`.
    let p: Project = serde_json::from_value(json!({
        "id": "8E663EB8-70DE-4B30-B757-16BA9E676253", "name": "Old", "createdAt": "2026-01-02T03:04:05Z"
    }))
    .unwrap();
    assert_eq!(p.updated_at, p.created_at);
    assert!(serde_json::from_value::<Project>(json!({"name": "No id"})).is_err());
}

#[test]
fn model_conversion_matches_the_file() {
    let project = fixture("modern").load_project().unwrap();
    let m = project.to_model();
    let s = &project.style;
    assert_eq!(m.clips[0].end, project.clips[0].end);
    assert_eq!(m.zooms[0].id, project.zooms[0].id);
    assert!(m.zooms[0].is_automatic);
    assert_eq!(m.style.frame.padding, s.padding);
    assert_eq!(m.style.cursor.spring, s.cursor.spring);
    assert_eq!(m.style.camera.cutout_softness, s.camera.cutout.softness);
    assert_eq!(m.style.zoom.motion_blur, s.zoom.motion_blur);
}

/// A loaded package drives the scene end to end.
#[test]
fn package_builds_a_scene() {
    let p = fixture("modern");
    let project = p.load_project().unwrap();
    let meta = p.load_metadata().unwrap();
    let events = p.load_events(&meta).unwrap();
    let cursors = p.load_cursors(&meta).unwrap();
    let scene = Scene::new(SceneInputs {
        recording: meta.to_scene(),
        mouse: events.mouse_samples(),
        clicks: events.scene_clicks(),
        keys: events.key_presses(),
        cursor_images: cursors.iter().map(|c| c.to_scene()).collect(),
        built_in_visible_heights: Vec::new(),
        project: project.to_model(),
        caption_lines: Vec::new(),
        has_camera: meta.camera_file.is_some(),
        faces: Vec::new(),
        silences: Vec::new(),
        device: None,
        camera_aspect: None,
        hovers: Vec::new(),
    });
    let frame = scene.describe(5.0, Size::new(1920.0, 1080.0));
    assert!(frame.screen_rect.w > 0.0 && frame.screen_rect.h > 0.0);
    assert!(frame.camera.is_some());
}

/// A crop is the part of the recording the scene samples, and it's saved with the style.
#[test]
fn a_crop_is_sampled_and_saved() {
    let p = fixture("modern");
    let mut project = p.load_project().unwrap();
    let meta = p.load_metadata().unwrap();
    let crop = screenshark_core::geometry::Rect::new(0.25, 0.1, 0.5, 0.6);
    project.style.crop = crop;
    project.style.inset = 0.0;
    let scene = Scene::new(SceneInputs {
        recording: meta.to_scene(),
        mouse: Vec::new(),
        clicks: Vec::new(),
        keys: Vec::new(),
        cursor_images: Vec::new(),
        built_in_visible_heights: Vec::new(),
        project: project.to_model(),
        caption_lines: Vec::new(),
        has_camera: false,
        faces: Vec::new(),
        silences: Vec::new(),
        device: None,
        camera_aspect: None,
        hovers: Vec::new(),
    });
    let frame = scene.describe(0.5, Size::new(1920.0, 1080.0));
    let uv = frame.screen_uv;
    assert!((uv.x - 0.25).abs() < 1e-9 && (uv.y - 0.1).abs() < 1e-9);
    assert!((uv.w - 0.5).abs() < 1e-9 && (uv.h - 0.6).abs() < 1e-9);

    let value = serde_json::to_value(&project.style).unwrap();
    assert_eq!(value["crop"], json!([[0.25, 0.1], [0.5, 0.6]]));
    let back: StyleConfig = serde_json::from_value(value).unwrap();
    assert_eq!(back.crop, crop);
    // The whole recording isn't written.
    let full = serde_json::to_value(StyleConfig::default()).unwrap();
    assert!(full.get("crop").is_none());
}

/// A split screen fills its half: the recording is cropped to it, as Screen Studio does.
#[test]
fn a_split_screen_covers_its_half() {
    let p = fixture("modern");
    let mut project = p.load_project().unwrap();
    let meta = p.load_metadata().unwrap();
    project.camera_layouts.clear();
    project.zooms.clear();
    project.style.camera.default_layout = screenshark_core::model::CameraLayout::SideBySide;
    project.style.camera.split.screen_share = Some(0.5);
    project.style.camera.split.padded = false;
    let scene = Scene::new(SceneInputs {
        recording: meta.to_scene(),
        mouse: Vec::new(),
        clicks: Vec::new(),
        keys: Vec::new(),
        cursor_images: Vec::new(),
        built_in_visible_heights: Vec::new(),
        project: project.to_model(),
        caption_lines: Vec::new(),
        has_camera: true,
        faces: Vec::new(),
        silences: Vec::new(),
        device: None,
        camera_aspect: None,
        hovers: Vec::new(),
    });
    let out = Size::new(1920.0, 1080.0);
    let frame = scene.describe(scene.duration() / 2.0, out);
    let r = frame.screen_rect;
    // Its half, filled top to bottom, with part of the recording's width cut away.
    assert!(r.w <= out.w / 2.0 + 1.0, "{r:?}");
    assert!((r.h - out.h).abs() < 1.0, "{r:?}");
    assert!(frame.screen_uv.w < 0.99, "{:?}", frame.screen_uv);
}

/// ⌘C then ⌘V: the ⌘ keycap stays on screen into the next shortcut while C fades.
#[test]
fn a_shared_keycap_carries_over() {
    use screenshark_core::scene::{KeyPress, MOD_COMMAND, OverlayKind};
    let p = fixture("modern");
    let mut project = p.load_project().unwrap();
    let meta = p.load_metadata().unwrap();
    project.clips = vec![screenshark_core::package::project::Clip::new(0.0, meta.duration)];
    project.style.keystrokes.is_visible = true;
    project.style.captions.is_visible = false;
    let key = |t, label: &str| KeyPress { t, label: label.into(), modifiers: MOD_COMMAND, repeat: false };
    let scene = Scene::new(SceneInputs {
        recording: meta.to_scene(),
        mouse: Vec::new(),
        clicks: Vec::new(),
        keys: vec![key(1.0, "C"), key(1.5, "V")],
        cursor_images: Vec::new(),
        built_in_visible_heights: Vec::new(),
        project: project.to_model(),
        caption_lines: Vec::new(),
        has_camera: false,
        faces: Vec::new(),
        silences: Vec::new(),
        device: None,
        camera_aspect: None,
        hovers: Vec::new(),
    });
    // ⌘V comes in 0.8 s after ⌘C started (1.8 s); just after, both are drawn.
    let frame = scene.describe(1.85, Size::new(1920.0, 1080.0));
    let keys: Vec<_> = frame
        .overlays
        .iter()
        .filter(|o| o.kind == OverlayKind::Keystroke)
        .collect();
    assert_eq!(keys.len(), 2, "{:?}", keys.iter().map(|o| &o.text).collect::<Vec<_>>());
    let (old, new) = (keys[0], keys[1]);
    assert_eq!((old.text.as_str(), new.text.as_str()), ("C", "V"));
    // The shared ⌘: shown on the new one, not drawn again on the old one.
    assert_eq!(new.keys[0].opacity, 1.0);
    assert_eq!(old.keys[0].opacity, 0.0);
    // V is still coming in.
    assert!(new.keys[1].opacity < 1.0);
}

#[test]
fn save_and_list() {
    let dir = temp_dir("save");
    let mut older = None;
    for name in ["A", "B"] {
        let package =
            ProjectPackage::new(dir.join(format!("{name}.{}", ProjectPackage::EXTENSION)));
        std::fs::create_dir_all(&package.path).unwrap();
        let mut project = Project::new(name, StyleConfig::default(), 12.5);
        project.updated_at = Timestamp(0);
        package.save_project(&project).unwrap();
        let back = package.load_project().unwrap();
        assert_eq!(back.clips, project.clips);
        assert!(back.updated_at > Timestamp(0), "saving stamps updatedAt");
        // No temporary files left behind.
        let names: Vec<_> = std::fs::read_dir(&package.path)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["project.json"]);
        if older.is_none() {
            older = Some(package.path.clone());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    let listed: Vec<String> = ProjectPackage::list(&dir)
        .iter()
        .map(ProjectPackage::name)
        .collect();
    assert_eq!(listed, ["B", "A"]);

    // Written files use sorted keys like the Mac app.
    let text = std::fs::read_to_string(dir.join("A.studiorec/project.json")).unwrap();
    assert!(text.find("\"cameraLayouts\"").unwrap() < text.find("\"clips\"").unwrap());
    let value: Value = read_json(&dir.join("A.studiorec/project.json")).unwrap();
    write_json(&dir.join("copy.json"), &value).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every package in `OSC_SAMPLES_DIR`, if set: each file reads, and re-reading what was written
/// gives the same values.
#[test]
fn samples_from_env() {
    let Some(dir) = std::env::var_os("OSC_SAMPLES_DIR") else {
        return;
    };
    let packages = ProjectPackage::list(Path::new(&dir));
    assert!(!packages.is_empty(), "no packages in {dir:?}");
    for p in packages {
        let project = p.load_project().unwrap_or_else(|e| panic!("{e}"));
        let again: Project =
            serde_json::from_value(serde_json::to_value(&project).unwrap()).unwrap();
        assert_eq!(project, again, "{}", p.name());
        let meta = p.load_metadata().unwrap_or_else(|e| panic!("{e}"));
        p.load_events(&meta).unwrap_or_else(|e| panic!("{e}"));
        p.load_cursors(&meta).unwrap_or_else(|e| panic!("{e}"));
        let _ = project.to_model();
    }
}
