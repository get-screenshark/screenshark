//! What can be recorded: the displays and the app windows on screen, in physical pixels on
//! the virtual desktop (the process is per-monitor DPI aware), front to back, as the Mac
//! app's picker lists them. Also keeps the app's own windows out of captures.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows_core::{BOOL, PCWSTR, PWSTR};

use crate::from_wide;

/// A rectangle in physical pixels on the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    fn from_rect(r: RECT) -> Self {
        Self {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn intersects(&self, o: &PixelRect) -> bool {
        self.x < o.x + o.width
            && o.x < self.x + self.width
            && self.y < o.y + o.height
            && o.y < self.y + self.height
    }

    /// The part inside `o`.
    pub fn intersection(&self, o: &PixelRect) -> Option<PixelRect> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = (self.x + self.width).min(o.x + o.width);
        let b = (self.y + self.height).min(o.y + o.height);
        (r > x && b > y).then_some(PixelRect {
            x,
            y,
            width: r - x,
            height: b - y,
        })
    }
}

/// A display.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    /// The monitor handle (valid while the display configuration stays the same).
    pub id: isize,
    /// The monitor's own name ("DELL U2720Q"), or "Display N".
    pub name: String,
    pub bounds: PixelRect,
    /// The part not covered by the taskbar.
    pub work_area: PixelRect,
    /// Pixels per point (the display's scale setting: 1.5 at 150 %).
    pub scale: f64,
    pub refresh_rate: f64,
    pub primary: bool,
}

/// An app window on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub id: isize,
    /// Its visible frame (without the invisible resize borders).
    pub frame: PixelRect,
    /// The app's name (from its program file).
    pub app: String,
    pub title: String,
    pub pid: u32,
}

/// Pixels per point of a monitor.
pub fn monitor_scale(monitor: isize) -> f64 {
    let (mut x, mut y) = (96u32, 96u32);
    // SAFETY: writes two u32s; an invalid handle just fails.
    let ok = unsafe {
        GetDpiForMonitor(
            HMONITOR(monitor as *mut c_void),
            MDT_EFFECTIVE_DPI,
            &mut x,
            &mut y,
        )
    };
    if ok.is_ok() { f64::from(x) / 96.0 } else { 1.0 }
}

/// GDI device name ("\\.\DISPLAY1") → the monitor's friendly name.
fn friendly_names() -> HashMap<String, String> {
    let mut names = HashMap::new();
    let (mut n_paths, mut n_modes) = (0u32, 0u32);
    // SAFETY: the buffers are sized as the system asks; the structs are plain data.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes).is_err() {
            return names;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n_paths,
            paths.as_mut_ptr(),
            &mut n_modes,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return names;
        }
        for path in &paths[..n_paths as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0
                || DisplayConfigGetDeviceInfo(&mut target.header) != 0
            {
                continue;
            }
            let friendly = from_wide(&target.monitorFriendlyDeviceName);
            if !friendly.is_empty() {
                names.insert(from_wide(&source.viewGdiDeviceName), friendly);
            }
        }
    }
    names
}

/// The displays, the primary one first.
pub fn displays() -> Vec<Display> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(m);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `monitors`, which outlives the call.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(&mut monitors as *mut _ as isize),
        )
    };
    let names = friendly_names();
    let mut list: Vec<Display> = monitors
        .into_iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let mut info = MONITORINFOEXW {
                monitorInfo: MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: `info` is a MONITORINFOEXW with its size set, as the call expects.
            if !unsafe { GetMonitorInfoW(m, &mut info as *mut _ as *mut MONITORINFO) }.as_bool() {
                return None;
            }
            let device = from_wide(&info.szDevice);
            let mut mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            // SAFETY: `szDevice` is NUL-terminated; `mode` has its size set.
            let refresh = if unsafe {
                EnumDisplaySettingsW(
                    windows_core::PCWSTR(info.szDevice.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut mode,
                )
            }
            .as_bool()
            {
                f64::from(mode.dmDisplayFrequency.max(1))
            } else {
                60.0
            };
            Some(Display {
                id: m.0 as isize,
                name: names
                    .get(&device)
                    .cloned()
                    .unwrap_or_else(|| format!("Display {}", i + 1)),
                bounds: PixelRect::from_rect(info.monitorInfo.rcMonitor),
                work_area: PixelRect::from_rect(info.monitorInfo.rcWork),
                scale: monitor_scale(m.0 as isize),
                refresh_rate: refresh,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            })
        })
        .collect();
    list.sort_by_key(|d| !d.primary);
    list
}

/// The display a window is mostly on.
pub fn display_of_window(window: isize) -> isize {
    // SAFETY: an invalid handle gives the nearest (primary) monitor.
    unsafe { MonitorFromWindow(HWND(window as *mut c_void), MONITOR_DEFAULTTONEAREST) }.0 as isize
}

/// A window's visible frame, or `None` once it's gone.
pub fn window_frame(window: isize) -> Option<PixelRect> {
    let hwnd = HWND(window as *mut c_void);
    // SAFETY: no pointers.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut r = RECT::default();
    // SAFETY: writes one RECT of the size given.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(PixelRect::from_rect(r))
}

/// A program's description from its version resource ("Windows Terminal" for
/// WindowsTerminal.exe), as Task Manager and the taskbar name apps.
fn file_description(path: &str) -> Option<String> {
    let wpath = crate::wide(path);
    // SAFETY: the buffer is sized as the system asks; the strings it returns point into it.
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wpath.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(
            PCWSTR(wpath.as_ptr()),
            Some(0),
            size,
            data.as_mut_ptr() as *mut c_void,
        )
        .ok()?;
        let query = |sub: &str| -> Option<(*const c_void, u32)> {
            let sub = crate::wide(sub);
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            VerQueryValueW(
                data.as_ptr() as *const c_void,
                PCWSTR(sub.as_ptr()),
                &mut p,
                &mut len,
            )
            .as_bool()
            .then_some((p as *const c_void, len))
            .filter(|(p, len)| !p.is_null() && *len > 0)
        };
        // The first language the file lists, then US English as most programs have.
        let mut langs = Vec::new();
        if let Some((p, len)) = query(r"\VarFileInfo\Translation")
            && len >= 4
        {
            let pair = std::slice::from_raw_parts(p as *const u16, 2);
            langs.push(format!("{:04x}{:04x}", pair[0], pair[1]));
        }
        langs.extend(["040904b0".to_string(), "040904e4".to_string()]);
        langs.iter().find_map(|l| {
            let (p, len) = query(&format!(r"\StringFileInfo\{l}\FileDescription"))?;
            let text = std::slice::from_raw_parts(p as *const u16, len as usize);
            let s = crate::from_wide(text).trim().to_string();
            (!s.is_empty()).then_some(s)
        })
    }
}

/// A process's program file.
pub fn process_path(pid: u32) -> Option<std::path::PathBuf> {
    // SAFETY: the handle is closed below; the buffer is sized by `len`.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]).into())
    }
}

/// The app name of a process: its description ("Windows Terminal"), else its program
/// file's name ("Code" for Code.exe).
pub fn process_name(pid: u32) -> Option<String> {
    let path = process_path(pid)?.to_string_lossy().into_owned();
    if let Some(d) = file_description(&path) {
        return Some(d);
    }
    let stem = std::path::Path::new(&path)
        .file_stem()?
        .to_string_lossy()
        .into_owned();
    let mut chars = stem.chars();
    Some(match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => stem,
    })
}

fn is_pickable(hwnd: HWND, own: u32) -> Option<Window> {
    // SAFETY: plain queries on a window handle from EnumWindows; buffers are sized.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return None;
        }
        // Owned windows (dialogs, palettes) belong to their app's main window.
        if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return None;
        }
        // Windows on other virtual desktops, and suspended store apps, are cloaked.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class);
        let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own {
            return None;
        }
        let frame = window_frame(hwnd.0 as isize)?;
        // As on the Mac: nothing smaller than 150 × 150 points.
        if frame.width < 150 || frame.height < 150 {
            return None;
        }
        let mut title = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut title);
        let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        if title.is_empty() {
            return None;
        }
        let app = process_name(pid).unwrap_or_else(|| title.clone());
        Some(Window {
            id: hwnd.0 as isize,
            frame,
            app,
            title,
            pid,
        })
    }
}

/// App windows on screen, front to back, excluding this app's own.
pub fn windows() -> Vec<Window> {
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(hwnd);
        BOOL(1)
    }
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut handles as *mut _ as isize)) };
    // SAFETY: no arguments.
    let own = unsafe { GetCurrentProcessId() };
    handles
        .into_iter()
        .filter_map(|h| is_pickable(h, own))
        .collect()
}

/// Keeps one of the app's windows out of every screen capture (the recording controls, the
/// picker, the countdown), as macOS does for windows with `sharingType = .none`. `false` if
/// the system can't (before Windows 10 2004).
pub fn exclude_from_capture(window: isize, exclude: bool) -> bool {
    // SAFETY: no pointers; only works on this process's own windows.
    unsafe {
        SetWindowDisplayAffinity(
            HWND(window as *mut c_void),
            if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            },
        )
    }
    .is_ok()
}

/// `width` × `height`, shrunk with its aspect kept to fit `max_width` × `max_height`.
fn fit(width: i32, height: i32, max_width: i32, max_height: i32) -> (i32, i32) {
    let scale = 1f64
        .min(f64::from(max_width) / f64::from(width))
        .min(f64::from(max_height) / f64::from(height));
    (
        (f64::from(width) * scale).round() as i32,
        (f64::from(height) * scale).round() as i32,
    )
}

/// Resizes a window's visible frame to `width` × `height` pixels (the picker's "Resize
/// window"), as the Mac app does: shrunk to fit its display's work area with the aspect kept,
/// and centred there. A maximized window is restored first. `false` if the app refused.
pub fn resize_window(window: isize, width: i32, height: i32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, SW_RESTORE, ShowWindow};
    let hwnd = HWND(window as *mut c_void);
    // SAFETY: no pointers.
    if unsafe { IsZoomed(hwnd) }.as_bool() {
        // SAFETY: no pointers.
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    let Some(frame) = window_frame(window) else {
        return false;
    };
    let mut outer = RECT::default();
    // SAFETY: writes one RECT.
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut outer) }.is_err()
    {
        return false;
    }
    // The invisible borders around the visible frame stay as they are.
    let extra_w = (outer.right - outer.left) - frame.width;
    let extra_h = (outer.bottom - outer.top) - frame.height;
    let monitor = display_of_window(window);
    let work = displays()
        .into_iter()
        .find(|d| d.id == monitor)
        .map(|d| d.work_area)
        .unwrap_or(frame);
    let (w, h) = fit(width, height, work.width, work.height);
    let x = work.x + (work.width - w) / 2;
    let y = work.y + (work.height - h) / 2;
    let left_border = frame.x - outer.left;
    let top_border = frame.y - outer.top;
    // SAFETY: no pointers.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x - left_border,
            y - top_border,
            w + extra_w,
            h + extra_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_maths() {
        let a = PixelRect {
            x: 0,
            y: 0,
            width: 100,
            height: 50,
        };
        let b = PixelRect {
            x: 80,
            y: 40,
            width: 100,
            height: 100,
        };
        assert!(a.intersects(&b));
        assert_eq!(
            a.intersection(&b),
            Some(PixelRect {
                x: 80,
                y: 40,
                width: 20,
                height: 10
            })
        );
        assert!(a.contains(99, 49) && !a.contains(100, 0));
    }

    #[test]
    fn presets_fit_with_their_aspect() {
        assert_eq!(fit(1280, 720, 2880, 1488), (1280, 720));
        assert_eq!(fit(2560, 1440, 1920, 1040), (1849, 1040));
        assert_eq!(fit(1080, 1920, 2880, 1488), (837, 1488));
    }

    #[test]
    fn lists_displays() {
        crate::ensure_dpi_awareness();
        let d = displays();
        assert!(!d.is_empty(), "a session always has a display");
        assert!(d[0].primary && d[0].bounds.width > 0 && d[0].scale >= 1.0);
    }
}

/// The desktop's icon list view and the shell view that owns it (under Progman, or a WorkerW
/// once a wallpaper slideshow has run).
fn desktop_views() -> Option<(HWND, HWND)> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW};
    let w = |s: &str| crate::wide(s);
    let (progman, workerw, defview, list) = (
        w("Progman"),
        w("WorkerW"),
        w("SHELLDLL_DefView"),
        w("SysListView32"),
    );
    // SAFETY: plain window lookups.
    unsafe {
        let find_view = |parent: HWND| {
            FindWindowExW(Some(parent), None, PCWSTR(defview.as_ptr()), PCWSTR::null()).ok()
        };
        let mut view = FindWindowW(PCWSTR(progman.as_ptr()), PCWSTR::null())
            .ok()
            .and_then(find_view);
        let mut after: Option<HWND> = None;
        while view.is_none() {
            let next = FindWindowExW(None, after, PCWSTR(workerw.as_ptr()), PCWSTR::null()).ok()?;
            view = find_view(next);
            after = Some(next);
        }
        let view = view?;
        let list = FindWindowExW(Some(view), None, PCWSTR(list.as_ptr()), PCWSTR::null()).ok()?;
        Some((view, list))
    }
}

/// Whether the desktop shows its icons (View › Show desktop icons).
pub fn desktop_icons_shown() -> bool {
    // SAFETY: a plain query.
    desktop_views().is_some_and(|(_, list)| unsafe { IsWindowVisible(list) }.as_bool())
}

/// Shows or hides the desktop's icons, as its View › Show desktop icons does (the Mac app
/// hides them while recording, if asked).
pub fn set_desktop_icons(shown: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND};
    if desktop_icons_shown() == shown {
        return;
    }
    if let Some((view, _)) = desktop_views() {
        // SAFETY: the shell view's own "toggle desktop icons" command.
        unsafe { SendMessageW(view, WM_COMMAND, Some(windows::Win32::Foundation::WPARAM(0x7402)), Some(LPARAM(0))) };
    }
}
