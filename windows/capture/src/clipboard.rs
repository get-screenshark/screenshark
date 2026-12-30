//! Putting a file on the clipboard the way Explorer does (a file drop list), so an exported
//! video pastes into chats, mail and documents.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::DROPFILES;

/// Puts `path` on the clipboard as a file.
pub fn copy_file(path: &Path) -> Result<(), String> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // `canonicalize` gives `\\?\C:\…`; apps expect a plain path.
    let text = path.to_string_lossy();
    let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
    // The list: each path NUL-terminated, then one more NUL.
    let names: Vec<u16> = std::ffi::OsStr::new(plain)
        .encode_wide()
        .chain([0, 0])
        .collect();
    let header = std::mem::size_of::<DROPFILES>();
    let size = header + names.len() * 2;
    let fail = |what: &str, e: windows_core::Error| {
        format!("Couldn't copy to the clipboard ({what}): {}", e.message())
    };
    // SAFETY: the memory is sized for the header and the list; on success the clipboard owns
    // it, otherwise it's freed here.
    unsafe {
        let memory: HGLOBAL =
            GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size).map_err(|e| fail("memory", e))?;
        let p = GlobalLock(memory) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err("Couldn't copy to the clipboard".into());
        }
        std::ptr::write(
            p as *mut DROPFILES,
            DROPFILES {
                pFiles: header as u32,
                pt: POINT::default(),
                fNC: false.into(),
                fWide: true.into(),
            },
        );
        std::ptr::copy_nonoverlapping(names.as_ptr() as *const u8, p.add(header), names.len() * 2);
        let _ = GlobalUnlock(memory);
        if let Err(e) = OpenClipboard(None) {
            let _ = GlobalFree(Some(memory));
            return Err(fail("open", e));
        }
        let _ = EmptyClipboard();
        let set = SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(memory.0)));
        let _ = CloseClipboard();
        if let Err(e) = set {
            let _ = GlobalFree(Some(memory));
            return Err(fail("set", e));
        }
    }
    Ok(())
}
