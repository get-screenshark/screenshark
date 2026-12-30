//! System-wide keyboard shortcuts through the desktop's GlobalShortcuts portal (Wayland lets
//! apps see keys only in their own windows). The desktop asks once to allow them and lets
//! people change the keys in its own settings.

use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use futures_util::StreamExt;

use crate::CaptureError;

/// A shortcut to register.
#[derive(Debug, Clone)]
pub struct ShortcutSpec {
    pub id: &'static str,
    pub description: &'static str,
    /// Suggested keys, in the portal's notation (e.g. `CTRL+LOGO+Return`).
    pub trigger: &'static str,
}

/// Registers `shortcuts` and calls `on_activated` with a shortcut's id each time it's
/// pressed, on a thread of its own, for as long as the app runs. Returns once they're bound
/// (the desktop may ask first) or binding failed.
pub fn listen(
    shortcuts: Vec<ShortcutSpec>,
    mut on_activated: impl FnMut(&str) -> bool + Send + 'static,
) -> Result<(), CaptureError> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("global-shortcuts".into())
        .spawn(move || {
            pollster::block_on(async move {
                let run = async {
                    let portal = GlobalShortcuts::new().await?;
                    let session = portal.create_session(Default::default()).await?;
                    let specs: Vec<NewShortcut> = shortcuts
                        .iter()
                        .map(|s| NewShortcut::new(s.id, s.description).preferred_trigger(s.trigger))
                        .collect();
                    portal
                        .bind_shortcuts(&session, &specs, None, Default::default())
                        .await?
                        .response()?;
                    let activated = portal.receive_activated().await?;
                    Ok::<_, ashpd::Error>((portal, session, activated))
                };
                match run.await {
                    Ok((_portal, _session, mut activated)) => {
                        let _ = ready_tx.send(Ok(()));
                        while let Some(a) = activated.next().await {
                            if !on_activated(a.shortcut_id()) {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                    }
                }
            });
        })
        .map_err(|e| CaptureError::Portal(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(CaptureError::Portal(e)),
        Err(_) => Err(CaptureError::Portal("the shortcuts thread ended".into())),
    }
}
