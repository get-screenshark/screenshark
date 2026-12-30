//! Recording without the ScreenShark app. `screenshark-cli recorder` runs [`serve`]: a small
//! process of its own that answers the same requests the app does on its agent socket
//! (`status`, `list_sources`, `start_recording`, `stop_recording`, `pause_recording`,
//! `resume_recording`, `cancel_recording`; one JSON line in, one out), at
//! [`paths::recorder_address`] (a socket for this user only; a named pipe on Windows). A
//! recording outlives the command that started it, so it lives here, not in the command
//! line's process; the recorder quits once it has been idle for a minute.
//!
//! Settings (frame rate, camera, microphone, the computer's sound, automatic zooms) are the
//! app's, from the shared prefs; recordings become projects in the projects folder, as the
//! app's do.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// Whether this system can record without the app.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux", windows));

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod server {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use screenshark_project::paths;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

    use super::platform;

    /// How long the recorder waits, with nothing recording, before it quits.
    const IDLE: Duration = Duration::from_secs(60);

    /// An answer saying what went wrong.
    fn error(message: impl Into<String>) -> Value {
        json!({ "error": message.into() })
    }

    /// The recording, from `start_recording` to `stop_recording` or `cancel_recording`.
    struct Active {
        recording: platform::Recording,
        folder: PathBuf,
        /// When it starts (after the countdown); `None` once it has.
        starts_at: Option<Instant>,
        paused: bool,
    }

    #[derive(Default)]
    struct State {
        active: Option<Active>,
        /// What `stop_recording` answers after the recording ended on its own (what it recorded
        /// went away), until a new one starts.
        ended: Option<Value>,
    }

    pub fn serve() -> Result<(), String> {
        platform::init();
        // One thread: recordings stay where they were made, and requests are answered in turn.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(run())
    }

    async fn run() -> Result<(), String> {
        let mut listener = Listener::bind()?;
        let mut state = State::default();
        let mut idle_since = Instant::now();
        loop {
            tokio::select! {
                conn = listener.accept() => match conn {
                    Ok(conn) => {
                        answer(conn, &mut state).await;
                        idle_since = Instant::now();
                    }
                    Err(e) => {
                        eprintln!("recorder: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                },
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
            if let Some(active) = &mut state.active {
                if platform::source_ended(&active.recording) {
                    // As the apps do: saved if it had begun, else nothing to keep.
                    if let Some(active) = state.active.take() {
                        state.ended = Some(stopped(active, true));
                    }
                } else if active.starts_at.is_some_and(|at| Instant::now() >= at) {
                    active.starts_at = None;
                    active.recording.start();
                }
                idle_since = Instant::now();
            } else if idle_since.elapsed() > IDLE {
                break;
            }
        }
        listener.close();
        Ok(())
    }

    /// The socket at [`paths::recorder_address`], for this user only.
    #[cfg(unix)]
    struct Listener {
        inner: tokio::net::UnixListener,
        path: PathBuf,
    }

    #[cfg(unix)]
    impl Listener {
        fn bind() -> Result<Self, String> {
            use std::os::unix::fs::PermissionsExt;
            let path = PathBuf::from(paths::recorder_address());
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            // One recorder at a time; a socket left by one that quit is replaced.
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return Err("A recorder is already running".into());
            }
            let _ = std::fs::remove_file(&path);
            let inner = tokio::net::UnixListener::bind(&path).map_err(|e| e.to_string())?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
            Ok(Self { inner, path })
        }

        async fn accept(&mut self) -> std::io::Result<tokio::net::UnixStream> {
            self.inner.accept().await.map(|(conn, _)| conn)
        }

        fn close(self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// The named pipe at [`paths::recorder_address`] (this computer's clients only).
    #[cfg(windows)]
    struct Listener {
        server: tokio::net::windows::named_pipe::NamedPipeServer,
        name: String,
    }

    #[cfg(windows)]
    impl Listener {
        fn bind() -> Result<Self, String> {
            use tokio::net::windows::named_pipe::ServerOptions;
            let name = paths::recorder_address();
            // The first instance claims the name: one recorder at a time.
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)
                .map_err(|_| "A recorder is already running".to_string())?;
            Ok(Self { server, name })
        }

        async fn accept(
            &mut self,
        ) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
            use tokio::net::windows::named_pipe::ServerOptions;
            self.server.connect().await?;
            // The next instance before this one is answered, so a client meanwhile finds
            // the pipe busy (and waits), not gone (and starts another recorder).
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            Ok(std::mem::replace(&mut self.server, next))
        }

        fn close(self) {}
    }

    async fn answer<S: AsyncRead + AsyncWrite + Unpin>(conn: S, state: &mut State) {
        let (read, mut write) = tokio::io::split(conn);
        let mut line = String::new();
        let mut read = BufReader::new(read);
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), read.read_line(&mut line)).await,
            Ok(Ok(_))
        ) {
            return;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) => handle(
                request["method"].as_str().unwrap_or(""),
                request.get("params").unwrap_or(&json!({})),
                state,
            ),
            Err(e) => error(format!("Not JSON: {e}")),
        };
        let _ = write.write_all(format!("{reply}\n").as_bytes()).await;
        let _ = write.flush().await;
    }

    fn status(state: &State) -> Value {
        let active = state.active.as_ref();
        let mut status = json!({
            "ok": true,
            "active": active.is_some(),
            "recording": active.is_some_and(|a| a.starts_at.is_none()),
            "paused": active.is_some_and(|a| a.paused),
        });
        if state.ended.is_some() {
            status["ended"] = json!(
                "What was recorded went away (its window closed), so the recording stopped: \
                 stop_recording gives its project"
            );
        }
        status
    }

    fn handle(method: &str, params: &Value, state: &mut State) -> Value {
        match method {
            "status" => status(state),
            "list_sources" => platform::sources().unwrap_or_else(error),
            "start_recording" => {
                if state.active.is_some() {
                    return error("Already recording: stop_recording first");
                }
                state.ended = None;
                let folder =
                    recordings_folder().join(uuid::Uuid::new_v4().to_string().to_uppercase());
                match platform::prepare(params, &folder) {
                    Ok((recording, what)) => {
                        let countdown =
                            params["countdown"].as_f64().unwrap_or(0.0).clamp(0.0, 10.0);
                        state.active = Some(Active {
                            recording,
                            folder,
                            starts_at: Some(Instant::now() + Duration::from_secs_f64(countdown)),
                            paused: false,
                        });
                        json!({ "ok": true, "recording": what })
                    }
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&folder);
                        error(e)
                    }
                }
            }
            "pause_recording" | "resume_recording" => {
                let pause = method == "pause_recording";
                match &mut state.active {
                    Some(a) if a.starts_at.is_none() => {
                        if a.paused != pause {
                            if pause {
                                a.recording.pause();
                            } else {
                                a.recording.resume();
                            }
                            a.paused = pause;
                        }
                        status(state)
                    }
                    _ => error("Not recording"),
                }
            }
            "cancel_recording" => match state.active.take() {
                Some(a) => {
                    a.recording.cancel();
                    let _ = std::fs::remove_dir_all(&a.folder);
                    json!({ "ok": true, "cancelled": true })
                }
                None => error("Not recording"),
            },
            "stop_recording" => match state.active.take() {
                Some(a) => stopped(a, false),
                None => state.ended.take().unwrap_or_else(|| error("Not recording")),
            },
            other => error(format!("Unknown request {other}")),
        }
    }

    /// `stop_recording`'s answer: the recording stopped and made a project (`source_gone`:
    /// because what it recorded went away).
    fn stopped(active: Active, source_gone: bool) -> Value {
        match finish(active) {
            Ok(project) if source_gone => json!({
                "ok": true,
                "project": project,
                "note": "The recording stopped by itself when what it recorded went away",
            }),
            Ok(project) => json!({ "ok": true, "project": project }),
            Err(e) if source_gone => error(format!(
                "What was recorded went away, so the recording stopped: {e}"
            )),
            Err(e) => error(e),
        }
    }

    /// Stops the recording and makes it a project, styled as the app styles a new one.
    fn finish(active: Active) -> Result<PathBuf, String> {
        if active.starts_at.is_some() {
            // Stopped during the countdown: nothing recorded yet.
            active.recording.cancel();
            let _ = std::fs::remove_dir_all(&active.folder);
            return Err("Stopped before the recording started".into());
        }
        let style = platform::style(&active.recording);
        let meta = active.recording.stop().map_err(|e| e.to_string())?;
        screenshark_capture::create_project(&active.folder, &meta, &paths::projects(), style, None)
            .map(|p| p.path)
            .map_err(|e| e.to_string())
    }

    /// Recordings in progress, until each becomes a project.
    fn recordings_folder() -> PathBuf {
        paths::config_dir().join("Recordings")
    }
}

/// Answers recording requests at [`screenshark_project::paths::recorder_address`] until idle
/// for a minute. Blocks.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub fn serve() -> Result<(), String> {
    server::serve()
}

/// Answers recording requests at [`screenshark_project::paths::recorder_address`] until idle
/// for a minute. Blocks.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn serve() -> Result<(), String> {
    Err("Recording without the ScreenShark app isn't available on this system".into())
}
