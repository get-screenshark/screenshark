//! Connecting AI agents: `screenshark setup` puts the command on the PATH as `screenshark` and
//! adds the MCP server to every agent found on this computer; `screenshark agents` says which
//! are installed and connected (the app's AI Agents settings show it); `setup --agent <id>`
//! connects one. The app runs `setup` at its first launch and again after each update. It also installs
//! the agent skill in every agent's skills folder (see `skill.rs`).
//!
//! The command:
//! - macOS: a link in /usr/local/bin (else ~/.local/bin) to the CLI inside the app.
//! - Linux: a link in ~/.local/bin to the AppImage (whose launcher runs the CLI when it's
//!   started as `screenshark`, or with `cli` first), else to the CLI beside the app.
//! - Windows: `screenshark.cmd` in the user's WindowsApps folder (on the PATH by default).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// An agent this can connect.
struct Agent {
    id: &'static str,
    name: &'static str,
    kind: Kind,
}

enum Kind {
    /// Claude Code: its `claude mcp` commands.
    ClaudeCode,
    /// A JSON settings file (`mcpServers`, or VS Code's `servers`), and the folder whose
    /// presence says the agent is installed.
    Json {
        file: fn() -> Option<PathBuf>,
        installed: fn() -> Option<PathBuf>,
        key: &'static str,
        vscode: bool,
    },
    /// Codex: `~/.codex/config.toml`.
    Codex,
}

const AGENTS: &[Agent] = &[
    Agent {
        id: "claude-code",
        name: "Claude Code",
        kind: Kind::ClaudeCode,
    },
    Agent {
        id: "claude-desktop",
        name: "Claude Desktop",
        kind: Kind::Json {
            file: || app_config("Claude").map(|d| d.join("claude_desktop_config.json")),
            installed: || app_config("Claude"),
            key: "mcpServers",
            vscode: false,
        },
    },
    Agent {
        id: "cursor",
        name: "Cursor",
        kind: Kind::Json {
            file: || home().map(|h| h.join(".cursor").join("mcp.json")),
            installed: || home().map(|h| h.join(".cursor")),
            key: "mcpServers",
            vscode: false,
        },
    },
    Agent {
        id: "vscode",
        name: "VS Code (Copilot)",
        kind: Kind::Json {
            file: || app_config("Code").map(|d| d.join("User").join("mcp.json")),
            installed: || app_config("Code").map(|d| d.join("User")),
            key: "servers",
            vscode: true,
        },
    },
    Agent {
        id: "windsurf",
        name: "Windsurf",
        kind: Kind::Json {
            file: || home().map(|h| h.join(".codeium").join("windsurf").join("mcp_config.json")),
            installed: || home().map(|h| h.join(".codeium").join("windsurf")),
            key: "mcpServers",
            vscode: false,
        },
    },
    Agent {
        id: "codex",
        name: "Codex",
        kind: Kind::Codex,
    },
    Agent {
        id: "gemini",
        name: "Gemini CLI",
        kind: Kind::Json {
            file: || home().map(|h| h.join(".gemini").join("settings.json")),
            installed: || home().map(|h| h.join(".gemini")),
            key: "mcpServers",
            vscode: false,
        },
    },
];

/// How agents start the server.
struct Server {
    program: PathBuf,
    args: Vec<&'static str>,
}

impl Server {
    fn json(&self) -> Value {
        json!({ "command": self.program, "args": self.args })
    }
}

/// `setup`: the command, then every installed agent (or only `only`).
pub fn run(quiet: bool, only: Option<&str>) -> Result<Value, String> {
    let (command, server) = command_and_server()?;
    let mut done = serde_json::Map::new();
    match &command {
        Ok(at) => done.insert("command".into(), json!(at)),
        Err(e) => done.insert("commandError".into(), json!(e)),
    };
    let mut connected = Vec::new();
    let mut failed = serde_json::Map::new();
    for agent in AGENTS {
        if only.is_some_and(|id| id != agent.id) || (only.is_none() && !installed(agent)) {
            continue;
        }
        match connect(agent, &server) {
            Ok(()) => connected.push(agent.name),
            Err(e) => {
                failed.insert(agent.name.into(), json!(e));
            }
        }
    }
    if let Some(id) = only
        && !AGENTS.iter().any(|a| a.id == id)
    {
        return Err(format!("No agent {id}: `screenshark agents` lists them"));
    }
    done.insert("agents".into(), json!(connected));
    // The skill: into the shared folders, which serve every agent.
    let (skill, skill_failed) = crate::skill::install();
    done.insert("skill".into(), json!(skill));
    if !skill_failed.is_empty() {
        done.insert("skillError".into(), json!(skill_failed.join("\n")));
    }
    if !failed.is_empty() {
        done.insert("failed".into(), Value::Object(failed));
    }
    done.insert(
        "mcpConfig".into(),
        json!({ "mcpServers": { "screenshark": server.json() } }),
    );
    if !quiet {
        done.insert(
            "next".into(),
            json!(
                "Other agents: add mcpConfig to their MCP settings. Scripts: `screenshark help`."
            ),
        );
    }
    Ok(Value::Object(done))
}

/// `agents`: what's installed and connected, and the config for others.
pub fn list() -> Result<Value, String> {
    let (command, server) = command_and_server_unchanged()?;
    let agents: Vec<Value> = AGENTS
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "name": a.name,
                "installed": installed(a),
                "connected": connected(a),
                "where": location(a),
            })
        })
        .collect();
    Ok(json!({
        "agents": agents,
        "command": command,
        "server": server.json(),
        "mcpConfig": { "mcpServers": { "screenshark": server.json() } },
        "skill": crate::skill::status(),
        "claudeCode": format!(
            "claude mcp add --scope user screenshark -- {} {}",
            quote(&server.program.to_string_lossy()),
            server.args.join(" ")
        ),
    }))
}

fn quote(s: &str) -> String {
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

/// The CLI's own path, and the AppImage it's in (whose insides are on a temporary mount).
fn exe_and_appimage() -> Result<(PathBuf, Option<PathBuf>), String> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())?;
    Ok((plain(exe), std::env::var_os("APPIMAGE").map(PathBuf::from)))
}

/// Installs the command; how agents start the server.
fn command_and_server() -> Result<(Result<PathBuf, String>, Server), String> {
    let (exe, appimage) = exe_and_appimage()?;
    let target = appimage.clone().unwrap_or_else(|| exe.clone());
    let command = install(&target);
    Ok((command.clone(), server(&exe, appimage, command.ok())))
}

/// As [`command_and_server`], without installing (the command if it's there).
fn command_and_server_unchanged() -> Result<(Option<PathBuf>, Server), String> {
    let (exe, appimage) = exe_and_appimage()?;
    let command = installed_command();
    Ok((command.clone(), server(&exe, appimage, command)))
}

fn server(exe: &Path, appimage: Option<PathBuf>, command: Option<PathBuf>) -> Server {
    match (appimage, command) {
        (Some(_), Some(link)) => Server {
            program: link,
            args: vec!["mcp"],
        },
        (Some(image), None) => Server {
            program: image,
            args: vec!["cli", "mcp"],
        },
        (None, _) => Server {
            program: exe.to_path_buf(),
            args: vec!["mcp"],
        },
    }
}

/// Windows' canonical paths start `\\?\`, which some programs can't run.
fn plain(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path,
    }
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// An app's settings folder: Application Support (macOS), %APPDATA% (Windows), ~/.config.
fn app_config(name: &str) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library").join("Application Support").join(name))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join(name))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".config")))
            .map(|d| d.join(name))
    }
}

fn installed(agent: &Agent) -> bool {
    match &agent.kind {
        Kind::ClaudeCode => find_program("claude").is_some(),
        Kind::Json { installed, .. } => installed().is_some_and(|d| d.is_dir()),
        Kind::Codex => {
            find_program("codex").is_some() || home().is_some_and(|h| h.join(".codex").is_dir())
        }
    }
}

fn location(agent: &Agent) -> Option<PathBuf> {
    match &agent.kind {
        Kind::ClaudeCode => find_program("claude"),
        Kind::Json { file, .. } => file(),
        Kind::Codex => home().map(|h| h.join(".codex").join("config.toml")),
    }
}

fn connected(agent: &Agent) -> bool {
    match &agent.kind {
        Kind::ClaudeCode => find_program("claude").is_some_and(|claude| {
            quiet(Command::new(claude).args(["mcp", "get", "screenshark"]))
                .output()
                .is_ok_and(|o| o.status.success())
        }),
        Kind::Json { file, key, .. } => file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|c| c[*key]["screenshark"].is_object()),
        Kind::Codex => home()
            .and_then(|h| std::fs::read_to_string(h.join(".codex").join("config.toml")).ok())
            .is_some_and(|s| s.contains("[mcp_servers.screenshark]")),
    }
}

fn connect(agent: &Agent, server: &Server) -> Result<(), String> {
    match &agent.kind {
        Kind::ClaudeCode => {
            let claude = find_program("claude").ok_or("Claude Code isn't installed")?;
            let _ = quiet(Command::new(&claude).args([
                "mcp",
                "remove",
                "--scope",
                "user",
                "screenshark",
            ]))
            .output();
            let out = quiet(
                Command::new(&claude)
                    .args(["mcp", "add", "--scope", "user", "screenshark", "--"])
                    .arg(&server.program)
                    .args(&server.args),
            )
            .output()
            .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        }
        Kind::Json {
            file, key, vscode, ..
        } => {
            let file = file().ok_or("No settings folder")?;
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let mut config: Value = if text.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&text).map_err(|_| {
                    format!(
                        "{} isn't plain JSON: add the server by hand",
                        file.display()
                    )
                })?
            };
            if !config.is_object() {
                return Err(format!("{} isn't a JSON object", file.display()));
            }
            if !config[*key].is_object() {
                config[*key] = json!({});
            }
            let mut entry = server.json();
            if *vscode {
                entry["type"] = json!("stdio");
            }
            config[*key]["screenshark"] = entry;
            let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
            std::fs::write(&file, text).map_err(|e| e.to_string())
        }
        Kind::Codex => {
            let file = home()
                .ok_or("No home folder")?
                .join(".codex")
                .join("config.toml");
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            // Its section, replaced (it runs to the next section or the end).
            let header = "[mcp_servers.screenshark]";
            let mut kept = String::new();
            let mut skipping = false;
            for line in text.lines() {
                let t = line.trim();
                if t == header {
                    skipping = true;
                    continue;
                }
                if skipping && t.starts_with('[') {
                    skipping = false;
                }
                if !skipping {
                    kept.push_str(line);
                    kept.push('\n');
                }
            }
            let args: Vec<String> = server.args.iter().map(|a| json!(a).to_string()).collect();
            let section = format!(
                "{header}\ncommand = {}\nargs = [{}]\n",
                json!(server.program.to_string_lossy()),
                args.join(", ")
            );
            let kept = kept.trim_end();
            let text = if kept.is_empty() {
                section
            } else {
                format!("{kept}\n\n{section}")
            };
            std::fs::write(&file, text).map_err(|e| e.to_string())
        }
    }
}

/// No console window flashing up on Windows.
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

#[cfg(windows)]
fn command_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| {
        PathBuf::from(d)
            .join("Microsoft")
            .join("WindowsApps")
            .join("screenshark.cmd")
    })
}

#[cfg(windows)]
fn installed_command() -> Option<PathBuf> {
    command_path().filter(|p| p.is_file())
}

#[cfg(windows)]
fn install(target: &Path) -> Result<PathBuf, String> {
    let at = command_path().ok_or("No LOCALAPPDATA")?;
    if let Some(dir) = at.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&at, format!("@\"{}\" %*\r\n", target.display())).map_err(|e| e.to_string())?;
    Ok(at)
}

/// Where the `screenshark` link goes: /usr/local/bin (macOS) and ~/.local/bin.
#[cfg(unix)]
fn link_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs.extend(home().map(|h| h.join(".local").join("bin")));
    dirs
}

#[cfg(unix)]
fn installed_command() -> Option<PathBuf> {
    link_dirs()
        .into_iter()
        .map(|d| d.join("screenshark"))
        .find(|p| {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) && p.exists()
        })
}

/// A `screenshark` link to `target` in the first of [`link_dirs`] it can write.
#[cfg(unix)]
fn install(target: &Path) -> Result<PathBuf, String> {
    let mut last = String::from("no folder to put it in");
    for dir in link_dirs() {
        if dir.starts_with("/usr") && !dir.is_dir() {
            continue;
        }
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let at = dir.join("screenshark");
        match std::fs::symlink_metadata(&at) {
            // Already ours.
            Ok(m)
                if m.file_type().is_symlink()
                    && std::fs::canonicalize(&at).ok().as_deref() == Some(target) =>
            {
                return Ok(at);
            }
            // Another link (an older copy of the app): replaced.
            Ok(m) if m.file_type().is_symlink() => {
                let _ = std::fs::remove_file(&at);
            }
            // Something else by that name: left alone.
            Ok(_) => {
                last = format!("{} exists", at.display());
                continue;
            }
            Err(_) => {}
        }
        match std::os::unix::fs::symlink(target, &at) {
            Ok(()) => return Ok(at),
            Err(e) => last = format!("{}: {e}", at.display()),
        }
    }
    Err(last)
}

/// A program on the PATH, or where installers usually put it (an app started from the Dock
/// or the Start menu may have a short PATH).
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let home = home().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend([
        home.join(".local").join("bin"),
        home.join(".claude").join("local"),
        home.join(".npm-global").join("bin"),
        home.join(".bun").join("bin"),
    ]);
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
    } else {
        dirs.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
    }
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    dirs.iter()
        .flat_map(|d| names.iter().map(move |ext| d.join(format!("{name}{ext}"))))
        .find(|p| p.is_file())
}
