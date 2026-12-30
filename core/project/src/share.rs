//! Sharing a project with a link: exported as a fragmented MP4 (the share preset: H.264,
//! 1080p, 60 fps) and uploaded to the API's storage *while it's encoded*.
//!
//! 1. The API starts the share (`POST /recordings`): the link exists at once (it shows the
//!    video is on its way), and an upload in parts of `part_size` starts in R2.
//! 2. The export runs on one thread; this one follows the file as it grows and uploads each
//!    full part as soon as it's written, straight to R2 with a link the API gives per part.
//!    A fragmented MP4 is written front to back and never rewritten, so a part sent is final.
//!    The API refuses a part that wouldn't fit the account's sharing space.
//! 3. When encoding ends: the last parts, a JPEG thumbnail, and `complete`.
//!
//! On failure or cancelling, the share is deleted (its link stops working); the exported
//! file stays in the exports folder either way.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use screenshark_core::ProjectPackage;
use screenshark_media::{Codec, ExportSettings, Quality, VideoDecoder, scene_from_package};
use screenshark_media_ffmpeg::FfmpegDecoder;
use screenshark_raster::text::TextRenderer;
use sipper::{Straw, sipper};
use tokio::sync::mpsc;

use crate::api::recordings::{self, Complete, CompletedPart, Started};
use crate::api::{self, Client};
use crate::export;

/// Shared links are always this (as Screen Studio's are): small enough for the sharing space,
/// and plays everywhere.
pub fn settings() -> ExportSettings {
    ExportSettings {
        resolution: 1080,
        frame_rate: 60,
        quality: Quality::Social,
        codec: Codec::H264,
        fragmented: true,
    }
}

/// Who's sharing: the API, and the app's sign-in token.
#[derive(Debug, Clone)]
pub struct Account {
    pub api: String,
    pub token: String,
}

/// What the app passes an editor it opens as its own process (macOS, Windows): the editor
/// has no sign-in of its own.
pub const API_ENV: &str = "SCREENSHARK_API_BASE_URL";
pub const TOKEN_ENV: &str = "SCREENSHARK_SHARE_TOKEN";

/// Where an app running the editor in its own process (Linux) gets the sign-in from.
static LOOKUP: std::sync::OnceLock<fn() -> Option<Account>> = std::sync::OnceLock::new();

/// For an app running the editor in-process: how to get the current sign-in (asked each time
/// something is shared, so signing in or out counts at once).
pub fn set_lookup(lookup: fn() -> Option<Account>) {
    let _ = LOOKUP.set(lookup);
}

impl Account {
    /// The API, signed in as this account; calls may take two minutes (a part's link comes
    /// back while the connection is busy uploading).
    fn client(&self) -> Client {
        Client::new(&self.api)
            .token(&self.token)
            .timeout(Duration::from_secs(120))
    }

    /// The sign-in to share with: the app's (in-process), else what it passed this editor.
    pub fn current() -> Option<Self> {
        if let Some(lookup) = LOOKUP.get() {
            return lookup();
        }
        let api = std::env::var(API_ENV).ok().filter(|v| !v.is_empty())?;
        let token = std::env::var(TOKEN_ENV).ok().filter(|v| !v.is_empty())?;
        Some(Self { api, token })
    }
}

pub use crate::account::open_in_browser;

/// What sharing reports.
#[derive(Debug, Clone)]
pub enum Update {
    /// The link, as soon as it exists (it works before the upload is done).
    Link(String),
    /// Exporting and uploading, 0…1.
    Progress(f32),
}

/// A shared recording.
#[derive(Debug, Clone)]
pub struct Shared {
    pub url: String,
    /// The exported video, in the exports folder.
    pub file: PathBuf,
}

/// Shares the package at `package` as `title`. Reports the link first, then progress.
pub fn share(
    package: PathBuf,
    title: String,
    account: Account,
    cancel: Arc<AtomicBool>,
) -> impl Straw<Shared, Update, String> {
    sipper(async move |mut sender| {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let job =
            tokio::task::spawn_blocking(move || run(&package, &title, &account, &cancel, &tx));
        while let Some(update) = rx.recv().await {
            sender.send(update).await;
        }
        job.await.map_err(|e| e.to_string())?
    })
}

fn run(
    package: &Path,
    title: &str,
    account: &Account,
    cancel: &Arc<AtomicBool>,
    updates: &mpsc::UnboundedSender<Update>,
) -> Result<Shared, String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let settings = settings();
    let pkg = ProjectPackage::new(package);
    let project = pkg.load_project().map_err(|e| s(&e))?;
    let (scene, _) =
        scene_from_package(&pkg, &project, &mut TextRenderer::new()).map_err(|e| s(&e))?;
    let duration = scene.duration();
    let (width, height) = settings.output_size(&scene);
    // At most its bitrate (quality-based encoding usually takes less): refused at once if it
    // clearly won't fit.
    let estimated = (duration * settings.bitrate(width, height) as f64 / 8.0) as u64;

    let api = account.client();
    let started = recordings::start(&api, title, estimated).map_err(failed)?;
    let _ = updates.send(Update::Link(started.url.clone()));

    let result = upload(
        &api,
        &started,
        &pkg,
        &project,
        settings,
        cancel,
        updates,
        (duration, width, height),
    );
    match result {
        Ok(file) => Ok(Shared {
            url: started.url,
            file,
        }),
        Err(e) => {
            // The link stops working, and its space is free again.
            let _ = recordings::delete(&api, started.id);
            Err(if cancel.load(Ordering::Relaxed) {
                "Cancelled".into()
            } else {
                e
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn upload(
    api: &Client,
    started: &Started,
    pkg: &ProjectPackage,
    project: &screenshark_core::package::project::Project,
    settings: ExportSettings,
    cancel: &Arc<AtomicBool>,
    updates: &mpsc::UnboundedSender<Update>,
    (duration, width, height): (f64, u32, u32),
) -> Result<PathBuf, String> {
    let out = export::new_output(&pkg.name(), "mp4");
    // The export, on its own thread; this one uploads what it writes.
    let encoded = Arc::new(std::sync::Mutex::new(0f32));
    let encoder = {
        let (pkg, project, out, cancel, encoded) = (
            ProjectPackage::new(pkg.path.clone()),
            project.clone(),
            out.clone(),
            cancel.clone(),
            encoded.clone(),
        );
        std::thread::spawn(move || {
            export::mp4_file(&pkg, &project, &settings, &out, &cancel, &mut |f| {
                if let Ok(mut e) = encoded.lock() {
                    *e = f;
                }
            })
        })
    };

    let part_size = started.part_size;
    let mut parts: Vec<CompletedPart> = Vec::new();
    let mut last_report = -1.0f32;
    // Whichever is behind, encoding or uploading (on a slow connection, uploading): the
    // upload's share of the final size, which is estimated from how far encoding has got.
    let mut report = |uploaded: u64, written: u64, encoded: f32| {
        let expected = if encoded > 0.02 {
            (written as f64 / f64::from(encoded)).max(1.0)
        } else {
            f64::MAX
        };
        let sent = (uploaded as f64 / expected) as f32;
        let f = (sent.min(encoded) * 0.98).clamp(0.0, 0.98);
        if f - last_report >= 0.005 {
            last_report = f;
            let _ = updates.send(Update::Progress(f));
        }
    };
    let send_part = |n: u32, bytes: Vec<u8>| -> Result<CompletedPart, String> {
        let link = recordings::part(api, started.id, n).map_err(failed)?;
        let etag = put(&link.url, &bytes, None)?;
        Ok(CompletedPart {
            part_number: n,
            etag,
        })
    };

    // Full parts while encoding.
    loop {
        let finished = encoder.is_finished();
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let written = std::fs::metadata(&out).map_or(0, |m| m.len());
        let next = parts.len() as u64;
        report(
            next * part_size,
            written,
            encoded.lock().map_or(0.0, |e| *e),
        );
        if written >= (next + 1) * part_size {
            let bytes = read_at(&out, next * part_size, part_size)?;
            parts.push(send_part(next as u32 + 1, bytes)?);
            continue;
        }
        if finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let exported = encoder
        .join()
        .map_err(|_| "The export stopped unexpectedly".to_string())?;
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&out);
        return Err("Cancelled".into());
    }
    exported?;

    // The rest: any full parts left, and the last (shorter) one.
    let total = std::fs::metadata(&out).map_err(|e| e.to_string())?.len();
    let mut offset = parts.len() as u64 * part_size;
    while offset < total {
        let len = (total - offset).min(part_size);
        let bytes = read_at(&out, offset, len)?;
        parts.push(send_part(parts.len() as u32 + 1, bytes)?);
        offset += len;
        report(offset, total, 1.0);
    }

    // The thumbnail (link previews and the share page's poster); sharing goes on without it.
    if let Some(jpeg) = thumbnail(&out, duration) {
        let _ = put(&started.thumbnail_upload_url, &jpeg, Some("image/jpeg"));
    }

    recordings::complete(
        api,
        started.id,
        &Complete {
            parts,
            duration_ms: (duration * 1000.0).round() as u64,
            width,
            height,
        },
    )
    .map_err(failed)?;
    let _ = updates.send(Update::Progress(1.0));
    Ok(out)
}

/// What a failed call says to someone sharing (the API's own message, which says why a
/// license or space is missing).
fn failed(e: api::Error) -> String {
    if e.status == Some(401) {
        "Sign in to ScreenShark to share.".into()
    } else {
        e.message
    }
}

/// `len` bytes of `path` from `offset`.
fn read_at(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// PUTs `bytes` to a presigned R2 link, trying five times (waiting 2, 4, 8, then 16 s, as a
/// flaky connection drops a request now and then); the ETag R2 gives back.
fn put(url: &str, bytes: &[u8], content_type: Option<&str>) -> Result<String, String> {
    // One agent for every part: its connection to R2 is kept, not opened for each.
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        crate::net::agent(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(300)))
                .http_status_as_error(false),
        )
    });
    let mut last = String::new();
    for attempt in 0..5u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
        }
        let mut request = agent.put(url);
        if let Some(t) = content_type {
            request = request.header("Content-Type", t);
        }
        match request.send(bytes) {
            Ok(r) if r.status().is_success() => {
                return Ok(r
                    .headers()
                    .get("ETag")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string());
            }
            Ok(r) => last = format!("Upload refused ({})", r.status()),
            Err(e) => last = format!("Upload failed: {e}"),
        }
    }
    Err(last)
}

/// A JPEG of the video a second in (or halfway, if shorter), at most 1280 wide.
fn thumbnail(video: &Path, duration: f64) -> Option<Vec<u8>> {
    let mut decoder = FfmpegDecoder::open(video).ok()?;
    let frame = decoder.frame_at(duration.min(2.0) / 2.0).ok()??;
    let (w, h, rgba) = crate::thumbs::rgba(frame.image, 1280);
    let rgb: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(jpeg)
}

/// [`share`] without an async runtime: blocks, calling `update` with the link (first) and
/// progress (for the command line and agents).
pub fn share_blocking(
    package: &Path,
    title: &str,
    account: &Account,
    mut update: impl FnMut(Update),
) -> Result<Shared, String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let job = scope.spawn(|| run(package, title, account, &cancel, &tx));
        loop {
            match rx.try_recv() {
                Ok(u) => update(u),
                Err(mpsc::error::TryRecvError::Empty) if !job.is_finished() => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
        while let Ok(u) = rx.try_recv() {
            update(u);
        }
        job.join().map_err(|_| "sharing crashed".to_string())?
    })
}
