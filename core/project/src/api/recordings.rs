//! Shared recordings (`/recordings`): sharing a video with a link, uploaded in parts straight
//! to storage, and the account's shared recordings.

use serde::{Deserialize, Serialize};

use super::{Client, Result};

/// A share just started: its link works at once.
#[derive(Debug, Clone, Deserialize)]
pub struct Started {
    pub id: i64,
    pub url: String,
    /// Every part but the last is this size.
    pub part_size: u64,
    pub thumbnail_upload_url: String,
}

/// Where to upload one part.
#[derive(Debug, Clone, Deserialize)]
pub struct PartLink {
    pub url: String,
}

/// An uploaded part, as storage acknowledged it.
#[derive(Debug, Clone, Serialize)]
pub struct CompletedPart {
    pub part_number: u32,
    pub etag: String,
}

/// What finishing a share says about the video.
#[derive(Debug, Clone, Serialize)]
pub struct Complete {
    pub parts: Vec<CompletedPart>,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
}

/// One of the account's shared recordings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Link {
    pub id: i64,
    /// The page anyone with it can watch on.
    pub url: String,
    pub title: String,
    /// `uploading` (the link works, and says it's on its way) or `ready`.
    pub status: String,
    pub size_bytes: Option<u64>,
    pub duration_ms: Option<u64>,
    pub views: u64,
    /// When it was shared (ISO 8601, UTC).
    pub created_at: String,
}

impl Link {
    pub fn is_ready(&self) -> bool {
        self.status == "ready"
    }
}

/// The account's shared recordings (newest first), and its sharing space.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Links {
    pub recordings: Vec<Link>,
    pub used_bytes: u64,
    pub quota_bytes: u64,
}

/// Starts sharing `title`; `estimated_bytes` lets the API refuse at once what won't fit.
pub fn start(client: &Client, title: &str, estimated_bytes: u64) -> Result<Started> {
    #[derive(Serialize)]
    struct Request<'a> {
        title: &'a str,
        estimated_bytes: u64,
    }
    client.post(
        "/recordings",
        &Request {
            title,
            estimated_bytes,
        },
    )
}

/// A link to upload part `part_number` (from 1) of recording `id`; refused if it wouldn't fit
/// the account's sharing space.
pub fn part(client: &Client, id: i64, part_number: u32) -> Result<PartLink> {
    #[derive(Serialize)]
    struct Request {
        part_number: u32,
    }
    client.post(&format!("/recordings/{id}/parts"), &Request { part_number })
}

/// Finishes recording `id`'s upload: the video is watchable.
pub fn complete(client: &Client, id: i64, complete: &Complete) -> Result<()> {
    client
        .post::<serde_json::Value>(&format!("/recordings/{id}/complete"), complete)
        .map(drop)
}

/// The account's shared recordings.
pub fn list(client: &Client) -> Result<Links> {
    client.get("/recordings")
}

/// Stops sharing recording `id` (or its upload): its link stops working and its video is
/// deleted.
pub fn delete(client: &Client, id: i64) -> Result<()> {
    client.delete(&format!("/recordings/{id}"))
}
