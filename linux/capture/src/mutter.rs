//! Recording part of the screen on GNOME, the way its own screen recorder does: Mutter's
//! screen-cast service records a rectangle of the desktop (`RecordArea`) and hands back a
//! PipeWire stream of just that area. The portal can't do this (it offers whole displays and
//! windows), and other apps can't see the desktop's pixels themselves.

use std::collections::HashMap;

use ashpd::zbus::zvariant::{OwnedObjectPath, Value};
use ashpd::zbus::{self, Connection, Proxy};
use futures_util::StreamExt;

use screenshark_raster::Image;

use crate::CaptureError;
use crate::portal::Closed;
use crate::screen::{ScreenSink, ScreenStream};

const SERVICE: &str = "org.gnome.Mutter.ScreenCast";
const PATH: &str = "/org/gnome/Mutter/ScreenCast";
const SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";

/// Mutter's cursor modes: the cursor sent as metadata, not drawn into the video.
const CURSOR_METADATA: u32 = 2;

/// A rectangle of the desktop being cast. Mutter ends the cast when this is dropped (it ties
/// a session to the connection that made it).
pub struct AreaCast {
    pub node: u32,
    /// The session's `Closed` signal (the top bar's "stop sharing"), for the cast to keep.
    pub(crate) closed: Option<Closed>,
    connection: Connection,
    session: OwnedObjectPath,
}

/// Whether this desktop can record an area (GNOME's Mutter is running).
pub fn area_supported() -> bool {
    pollster::block_on(async {
        let Ok(connection) = Connection::session().await else {
            return false;
        };
        let Ok(dbus) = zbus::fdo::DBusProxy::new(&connection).await else {
            return false;
        };
        let Ok(name) = SERVICE.try_into() else {
            return false;
        };
        dbus.name_has_owner(name).await.unwrap_or(false)
    })
}

impl AreaCast {
    /// Starts casting `x, y, width, height` in the desktop's logical pixels (the layout the
    /// displays are arranged in).
    pub fn start(x: i32, y: i32, width: i32, height: i32) -> Result<Self, CaptureError> {
        pollster::block_on(Self::start_async(x, y, width, height))
            .map_err(|e| CaptureError::Portal(format!("recording an area: {e}")))
    }

    async fn start_async(x: i32, y: i32, width: i32, height: i32) -> zbus::Result<Self> {
        let connection = Connection::session().await?;
        let cast = Proxy::new(&connection, SERVICE, PATH, SERVICE).await?;
        let no_options: HashMap<&str, Value<'_>> = HashMap::new();
        let session: OwnedObjectPath = cast.call("CreateSession", &(no_options,)).await?;
        let session_proxy = Proxy::new(&connection, SERVICE, session.clone(), SESSION).await?;
        let mut closed_signal = session_proxy.receive_signal("Closed").await?;
        let closed = Closed::new(async move {
            closed_signal.next().await;
        });
        // Not marked as recording: GNOME then shows its "stop sharing" button in the top bar
        // (as for a portal cast), which ends the session. A recording gets only a red dot,
        // whose stop button belongs to GNOME's own recorder.
        let options = HashMap::from([
            ("cursor-mode", Value::from(CURSOR_METADATA)),
            ("is-recording", Value::from(false)),
        ]);
        let stream: OwnedObjectPath = session_proxy
            .call("RecordArea", &(x, y, width, height, options))
            .await?;
        let stream_proxy = Proxy::new(&connection, SERVICE, stream, STREAM).await?;
        // Listen before starting, or the node's announcement could be missed.
        let mut added = stream_proxy.receive_signal("PipeWireStreamAdded").await?;
        session_proxy.call::<_, _, ()>("Start", &()).await?;
        let message = added
            .next()
            .await
            .ok_or_else(|| zbus::Error::Failure("the cast ended before it began".into()))?;
        let (node,): (u32,) = message.body().deserialize()?;
        Ok(Self {
            node,
            closed: Some(closed),
            connection,
            session,
        })
    }
}

impl Drop for AreaCast {
    fn drop(&mut self) {
        let connection = self.connection.clone();
        let session = self.session.clone();
        let _ = pollster::block_on(async move {
            let proxy = Proxy::new(&connection, SERVICE, session, SESSION).await?;
            proxy.call::<_, _, ()>("Stop", &()).await
        });
    }
}

/// One picture of `x, y, width, height` (desktop logical pixels), without the pointer: what
/// the area picker shows under its selection, as GNOME's screenshot UI shows a still of the
/// screen rather than drawing over the live desktop.
pub fn snapshot(x: i32, y: i32, width: i32, height: i32) -> Result<Image, CaptureError> {
    struct First(Option<std::sync::mpsc::Sender<Image>>);
    impl ScreenSink for First {
        fn frame(&mut self, _host: f64, image: Image) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(image);
            }
        }
        fn cursor(&mut self, _: f64, _: (i32, i32), _: Option<(Image, (i32, i32))>) {}
    }
    let cast = AreaCast::start(x, y, width, height)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let stream = ScreenStream::start(None, cast.node, First(Some(tx)))?;
    let image = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .map_err(|_| CaptureError::Stream("no picture of the screen".into()));
    stream.stop();
    drop(cast);
    image
}
