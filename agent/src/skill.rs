//! The agent skill (`skill/SKILL.md`: recording rules and how-tos), in the open Agent Skills
//! format, installed where every agent looks for personal skills (same paths on macOS, Windows
//! and Linux, under the home folder):
//!
//! - `~/.agents/skills/`: the shared folder. Codex, Cursor, VS Code (Copilot), Gemini CLI,
//!   Windsurf and other Agent Skills agents read it.
//! - `~/.claude/skills/`: Claude Code, which doesn't read `~/.agents`.
//!
//! Claude Desktop and claude.ai have no skills folder: they take a ZIP upload (Settings →
//! Capabilities → Skills), which `skill zip` writes.
//!
//! ```text
//! screenshark skill                         where it's installed, and its text
//! screenshark skill install [--to <dir>]    into the agents' folders (or a skills folder)
//! screenshark skill zip <file.zip>          a ZIP to upload to Claude Desktop / claude.ai
//! ```

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::setup::{find_program, home};

pub const NAME: &str = "screenshark";
pub const SKILL: &str = include_str!("../skill/SKILL.md");

/// A skills folder: who reads it, and where.
pub struct Place {
    pub agents: &'static str,
    pub dir: PathBuf,
}

/// The personal skills folders to install into: the shared one always, Claude Code's when
/// it's on this computer.
pub fn places() -> Vec<Place> {
    let Some(home) = home() else {
        return Vec::new();
    };
    let mut places = vec![Place {
        agents: "Codex, Cursor, VS Code (Copilot), Gemini CLI, Windsurf and other Agent Skills agents",
        dir: home.join(".agents").join("skills"),
    }];
    if find_program("claude").is_some() || home.join(".claude").is_dir() {
        places.push(Place {
            agents: "Claude Code",
            dir: home.join(".claude").join("skills"),
        });
    }
    places
}

fn file_in(skills: &Path) -> PathBuf {
    skills.join(NAME).join("SKILL.md")
}

/// Writes the skill into a skills folder (as `<dir>/screenshark/SKILL.md`), replacing an
/// older copy so it matches this version of the app.
pub fn install_into(skills: &Path) -> Result<PathBuf, String> {
    let file = file_in(skills);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&file, SKILL).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// Into every place in [`places`]: the files written, and what failed.
pub fn install() -> (Vec<PathBuf>, Vec<String>) {
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for place in places() {
        match install_into(&place.dir) {
            Ok(file) => done.push(file),
            Err(e) => failed.push(e),
        }
    }
    (done, failed)
}

/// Where it's installed, and whether each copy is this version's.
pub fn status() -> Value {
    let places: Vec<Value> = places()
        .iter()
        .map(|p| {
            let file = file_in(&p.dir);
            let text = std::fs::read_to_string(&file).ok();
            json!({
                "agents": p.agents,
                "path": file,
                "installed": text.is_some(),
                "current": text.as_deref() == Some(SKILL),
            })
        })
        .collect();
    json!({ "name": NAME, "places": places })
}

/// `skill …` on the command line.
pub fn command(args: &[String]) -> Result<Value, String> {
    match args.first().map(String::as_str) {
        None => {
            let mut status = status();
            status["skill"] = json!(SKILL);
            Ok(status)
        }
        Some("install") => {
            let to = args
                .iter()
                .position(|a| a == "--to")
                .map(|i| args.get(i + 1).ok_or("--to needs a skills folder"))
                .transpose()?;
            if let Some(dir) = to {
                let file = install_into(Path::new(dir))?;
                return Ok(json!({ "installed": [file] }));
            }
            let (done, failed) = install();
            if done.is_empty() {
                return Err(if failed.is_empty() {
                    "No home folder".into()
                } else {
                    failed.join("\n")
                });
            }
            let mut out = json!({ "installed": done });
            if !failed.is_empty() {
                out["failed"] = json!(failed);
            }
            Ok(out)
        }
        Some("zip") => {
            let file = args.get(1).ok_or("skill zip <file.zip>")?;
            write_zip(Path::new(file))?;
            Ok(json!({
                "zip": file,
                "next": "Claude Desktop or claude.ai: Settings → Capabilities → Skills → Upload skill",
            }))
        }
        Some(other) => Err(format!(
            "No `skill {other}`: try `skill`, `skill install [--to <dir>]` or `skill zip <file.zip>`"
        )),
    }
}

/// A ZIP holding `screenshark/SKILL.md` (stored, not compressed: it's small), the layout
/// Claude's skill upload takes.
pub fn write_zip(path: &Path) -> Result<(), String> {
    let name = format!("{NAME}/SKILL.md");
    let data = SKILL.as_bytes();
    let crc = crc32(data);
    let size = u32::try_from(data.len()).map_err(|_| "The skill is too big")?;
    let name_len = name.len() as u16;
    // 2026-01-01 00:00, in DOS time.
    let (time, date) = (0u16, ((2026 - 1980) << 9 | 1 << 5 | 1) as u16);

    let mut zip = Vec::with_capacity(data.len() + 200);
    let local = |zip: &mut Vec<u8>| {
        zip.extend(0x0403_4b50u32.to_le_bytes());
        zip.extend(20u16.to_le_bytes()); // version needed
        zip.extend(0u16.to_le_bytes()); // flags
        zip.extend(0u16.to_le_bytes()); // stored
        zip.extend(time.to_le_bytes());
        zip.extend(date.to_le_bytes());
        zip.extend(crc.to_le_bytes());
        zip.extend(size.to_le_bytes());
        zip.extend(size.to_le_bytes());
        zip.extend(name_len.to_le_bytes());
        zip.extend(0u16.to_le_bytes()); // extra
    };
    local(&mut zip);
    zip.extend(name.as_bytes());
    zip.extend(data);

    let central = zip.len() as u32;
    zip.extend(0x0201_4b50u32.to_le_bytes());
    zip.extend(20u16.to_le_bytes()); // version made by
    zip.extend(20u16.to_le_bytes()); // version needed
    zip.extend(0u16.to_le_bytes());
    zip.extend(0u16.to_le_bytes());
    zip.extend(time.to_le_bytes());
    zip.extend(date.to_le_bytes());
    zip.extend(crc.to_le_bytes());
    zip.extend(size.to_le_bytes());
    zip.extend(size.to_le_bytes());
    zip.extend(name_len.to_le_bytes());
    zip.extend(0u16.to_le_bytes()); // extra
    zip.extend(0u16.to_le_bytes()); // comment
    zip.extend(0u16.to_le_bytes()); // disk
    zip.extend(0u16.to_le_bytes()); // internal attributes
    zip.extend(0u32.to_le_bytes()); // external attributes
    zip.extend(0u32.to_le_bytes()); // local header offset
    zip.extend(name.as_bytes());
    let central_size = zip.len() as u32 - central;

    zip.extend(0x0605_4b50u32.to_le_bytes());
    zip.extend(0u16.to_le_bytes());
    zip.extend(0u16.to_le_bytes());
    zip.extend(1u16.to_le_bytes());
    zip.extend(1u16.to_le_bytes());
    zip.extend(central_size.to_le_bytes());
    zip.extend(central.to_le_bytes());
    zip.extend(0u16.to_le_bytes());

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, zip).map_err(|e| format!("{}: {e}", path.display()))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn skill_has_frontmatter_named_like_its_folder() {
        assert!(SKILL.starts_with("---\nname: screenshark\n"));
    }
}
