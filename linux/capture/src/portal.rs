//! Choosing what to record through the desktop's screen-cast portal: the system shows its own
//! picker (Wayland doesn't let apps list screens or windows themselves).

use std::future::Future;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{FutureExt, StreamExt};

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};

use crate::CaptureError;

/// What the user picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Display,
    Window,
    /// Part of the desktop ([`ScreenCast::area`]).
    Area,
}

/// A screen-cast session: the chosen source and the PipeWire connection to receive it. The
/// cast stops when this is dropped.
pub struct ScreenCast {
    pub node: u32,
    pub kind: SourceKind,
    /// Position and size in the desktop's logical pixels, when the portal says.
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    /// Reuse to skip the picker next time (until the user revokes it).
    pub restore_token: Option<String>,
    /// The desktop draws the cursor into the video: it can't send it separately (some
    /// wlroots desktops, e.g. sway and Hyprland), so there's no cursor track to restyle.
    pub cursor_in_video: bool,
    fd: Option<OwnedFd>,
    closed: Closed,
    _session: Option<(Arc<Session<Screencast>>, Screencast)>,
    _area: Option<crate::mutter::AreaCast>,
}

impl ScreenCast {
    /// Asks the user for a display or window (only `only`'s kind if given), or reuses
    /// `restore_token`'s choice, with the cursor sent as metadata instead of drawn into the
    /// video where the desktop can (else drawn in, else left out).
    pub fn pick(
        restore_token: Option<&str>,
        only: Option<SourceKind>,
    ) -> Result<Self, CaptureError> {
        pollster::block_on(Self::pick_async(restore_token, only))
    }

    async fn pick_async(
        restore_token: Option<&str>,
        only: Option<SourceKind>,
    ) -> Result<Self, CaptureError> {
        let portal = |e: ashpd::Error| CaptureError::Portal(e.to_string());
        let proxy = Screencast::new().await.map_err(portal)?;
        let cursor_modes = proxy.available_cursor_modes().await.map_err(portal)?;
        let cursor_mode = [CursorMode::Metadata, CursorMode::Embedded, CursorMode::Hidden]
            .into_iter()
            .find(|m| cursor_modes.contains(*m))
            .ok_or_else(|| CaptureError::Portal("the desktop offers no cursor mode".into()))?;
        let session = proxy
            .create_session(Default::default())
            .await
            .map_err(portal)?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(cursor_mode)
                    .set_sources(match only {
                        Some(SourceKind::Display | SourceKind::Area) => SourceType::Monitor.into(),
                        Some(SourceKind::Window) => SourceType::Window.into(),
                        None => SourceType::Monitor | SourceType::Window,
                    })
                    .set_multiple(false)
                    .set_restore_token(restore_token)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked),
            )
            .await
            .map_err(portal)?;
        let response = proxy
            .start(&session, None, Default::default())
            .await
            .map_err(portal)?
            .response()
            .map_err(|_| CaptureError::Cancelled)?;
        let stream = response
            .streams()
            .first()
            .ok_or(CaptureError::Cancelled)?
            .clone();
        let fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .map_err(portal)?;
        let session = Arc::new(session);
        let closed = Closed::new({
            let session = session.clone();
            async move {
                if let Ok(mut signal) = session.receive_closed().await {
                    signal.next().await;
                }
            }
        });
        Ok(Self {
            node: stream.pipe_wire_node_id(),
            kind: match stream.source_type() {
                Some(SourceType::Window) => SourceKind::Window,
                _ => SourceKind::Display,
            },
            position: stream.position(),
            size: stream.size(),
            restore_token: response.restore_token().map(String::from),
            cursor_in_video: cursor_mode == CursorMode::Embedded,
            fd: Some(fd),
            closed,
            _session: Some((session, proxy)),
            _area: None,
        })
    }

    /// Casts a rectangle of the desktop (logical pixels), through GNOME's own recorder
    /// service rather than the portal; no picker is shown.
    pub fn area(x: i32, y: i32, width: i32, height: i32) -> Result<Self, CaptureError> {
        let mut cast = crate::mutter::AreaCast::start(x, y, width, height)?;
        Ok(Self {
            closed: cast.closed.take().unwrap_or_else(Closed::none),
            node: cast.node,
            kind: SourceKind::Area,
            position: Some((x, y)),
            size: Some((width, height)),
            restore_token: None,
            cursor_in_video: false,
            fd: None,
            _session: None,
            _area: Some(cast),
        })
    }

    /// Whether the desktop ended the cast: its "stop sharing" control closes the session.
    /// The stream alone doesn't say so on GNOME: it only pauses. Never blocks.
    pub fn closed_by_desktop(&self) -> bool {
        self.closed.has_come()
    }

    /// The PipeWire connection (once); none for an area, which is on the usual PipeWire.
    pub fn take_fd(&mut self) -> Option<OwnedFd> {
        self.fd.take()
    }
}

/// Waiting for a session's `Closed` signal, which the desktop sends when the user stops the
/// cast from outside the app; asked about now and then rather than awaited.
pub(crate) struct Closed {
    signal: Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>,
    seen: AtomicBool,
}

impl Closed {
    /// `signal` finishes when the session is closed (or its connection is gone, which ends
    /// the session too).
    pub(crate) fn new(signal: impl Future<Output = ()> + Send + 'static) -> Self {
        Self {
            signal: Mutex::new(Some(Box::pin(signal))),
            seen: AtomicBool::new(false),
        }
    }

    /// For a session that can't say.
    pub(crate) fn none() -> Self {
        Self {
            signal: Mutex::new(None),
            seen: AtomicBool::new(false),
        }
    }

    /// Whether the signal has come.
    fn has_come(&self) -> bool {
        if self.seen.load(Ordering::Relaxed) {
            return true;
        }
        let mut signal = self.signal.lock().unwrap_or_else(|e| e.into_inner());
        let Some(waiting) = signal.as_mut() else {
            return false;
        };
        if waiting.now_or_never().is_some() {
            *signal = None;
            self.seen.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }
}

impl Drop for ScreenCast {
    /// Ends the portal session: dropping it doesn't, and while it's open the desktop keeps
    /// casting and shows that the screen is being shared. Closed on a thread of its own so a
    /// slow portal never holds up the recording.
    fn drop(&mut self) {
        if let Some((session, _proxy)) = self._session.take() {
            std::thread::spawn(move || {
                let _ = pollster::block_on(session.close());
            });
        }
    }
}

/// Tells the desktop's portals which app this is: `app_id` names its launcher
/// (`<app_id>.desktop`). Portals keep permissions per app, and xdg-desktop-portal 1.20+
/// identifies an app that isn't sandboxed only this way (or from how the desktop launched
/// it): without it, an app started from a terminal or script gets no global shortcuts and
/// its screen choice isn't remembered. Must come before any other portal call, since it
/// registers ashpd's shared D-Bus connection, which this makes — on a thread of its own, so
/// it isn't tied to tokio (see `permissions::screen`). Fails harmlessly on older portals.
pub fn register_app(app_id: &str) -> Result<(), CaptureError> {
    let portal = |e: ashpd::Error| CaptureError::Portal(e.to_string());
    let app_id: ashpd::AppID = app_id.parse().map_err(portal)?;
    std::thread::spawn(move || pollster::block_on(ashpd::register_host_app(app_id)))
        .join()
        .map_err(|_| CaptureError::Portal("registering the app stopped".into()))?
        .map_err(portal)
}
