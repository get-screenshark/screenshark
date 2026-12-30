//! System-wide keyboard shortcuts with `RegisterHotKey`, as the Mac app's hot keys: no
//! permission needed. A key another app already took can't be registered; the others still
//! work.

use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
};

use crate::CaptureError;

/// A shortcut to register.
#[derive(Debug, Clone)]
pub struct ShortcutSpec {
    pub id: &'static str,
    pub description: &'static str,
    /// The keys, e.g. `CTRL+ALT+3` or `CTRL+ALT+Return`.
    pub trigger: &'static str,
}

/// A trigger's modifiers and virtual key; `None` if it isn't understood.
pub fn parse(trigger: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut key = None;
    for part in trigger.split('+') {
        match part.to_ascii_uppercase().as_str() {
            "CTRL" => mods |= MOD_CONTROL,
            "ALT" => mods |= MOD_ALT,
            "SHIFT" => mods |= MOD_SHIFT,
            "WIN" | "LOGO" => mods |= MOD_WIN,
            "RETURN" | "ENTER" => key = Some(0x0D),
            "BACKSPACE" => key = Some(0x08),
            "SPACE" => key = Some(0x20),
            "PERIOD" | "." => key = Some(0xBE),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                key = Some(u32::from(k.as_bytes()[0]));
            }
            k if k.starts_with('F')
                && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) =>
            {
                key = Some(0x70 + k[1..].parse::<u32>().ok()? - 1);
            }
            _ => return None,
        }
    }
    Some((mods, key?))
}

/// Registered shortcuts; unregistered when dropped.
pub struct Shortcuts {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            // SAFETY: posts to our own thread.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = t.join();
        }
    }
}

/// Registers `shortcuts` and calls `on_activated` with a shortcut's id each time it's
/// pressed, on a thread of its own, until the returned value is dropped. Fails only if none
/// could be registered; the error names the keys taken by other apps.
pub fn listen(
    shortcuts: Vec<ShortcutSpec>,
    mut on_activated: impl FnMut(&str) + Send + 'static,
) -> Result<Shortcuts, CaptureError> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u32, String>>();
    let thread = std::thread::Builder::new()
        .name("global-shortcuts".into())
        .spawn(move || {
            let mut registered = Vec::new();
            let mut taken = Vec::new();
            for (i, s) in shortcuts.iter().enumerate() {
                let Some((mods, vk)) = parse(s.trigger) else {
                    taken.push(s.trigger);
                    continue;
                };
                // SAFETY: thread-wide hot keys (no window); unregistered below.
                if unsafe { RegisterHotKey(None, i as i32 + 1, mods, vk) }.is_ok() {
                    registered.push(i as i32 + 1);
                } else {
                    taken.push(s.trigger);
                }
            }
            if registered.is_empty() {
                let _ = ready_tx.send(Err(format!(
                    "these keys are used by another app: {}",
                    taken.join(", ")
                )));
                return;
            }
            // SAFETY: a plain query.
            let _ = ready_tx.send(Ok(unsafe { GetCurrentThreadId() }));
            let mut msg = MSG::default();
            // SAFETY: this thread's own message queue.
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                if msg.message == WM_HOTKEY
                    && let Some(s) = shortcuts.get((msg.wParam.0 as usize).wrapping_sub(1))
                {
                    on_activated(s.id);
                }
            }
            for id in registered {
                // SAFETY: ours, registered above on this thread.
                let _ = unsafe { UnregisterHotKey(None, id) };
            }
        })
        .map_err(|e| CaptureError::Io(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(thread_id)) => Ok(Shortcuts {
            thread_id,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(CaptureError::Io(e))
        }
        Err(_) => Err(CaptureError::Io("the shortcuts thread ended".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_triggers() {
        assert_eq!(
            parse("CTRL+ALT+3"),
            Some((MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, u32::from(b'3')))
        );
        assert_eq!(parse("CTRL+ALT+Return").map(|p| p.1), Some(0x0D));
        assert_eq!(
            parse("CTRL+ALT+SHIFT+F").map(|p| p.1),
            Some(u32::from(b'F'))
        );
        assert_eq!(parse("CTRL+F12").map(|p| p.1), Some(0x7B));
        assert_eq!(parse("CTRL+Nope"), None);
    }
}
