//! Native folder picker dialog (Windows Shell `SHBrowseForFolderW`).

use std::path::PathBuf;

/// Opens a native folder selection dialog and returns the selected directory, if any.
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    imp::pick_folder(title)
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
    use windows_sys::Win32::UI::Shell::{
        BIF_NEWDIALOGSTYLE, BIF_NONEWFOLDERBUTTON, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
        SHBrowseForFolderW, SHGetPathFromIDListW,
    };

    pub fn pick_folder(title: &str) -> Option<PathBuf> {
        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let mut display_name = [0u16; 260];
        let mut path_buf = [0u16; 32_768];
        unsafe {
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            let mut bi: BROWSEINFOW = std::mem::zeroed();
            bi.pszDisplayName = display_name.as_mut_ptr();
            bi.lpszTitle = title_w.as_ptr();
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON;
            let pidl = SHBrowseForFolderW(&mut bi);
            if pidl.is_null() {
                return None;
            }
            let ok = SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr());
            CoTaskMemFree(pidl.cast());
            if ok == 0 {
                return None;
            }
            let len = path_buf.iter().position(|c| *c == 0).unwrap_or(path_buf.len());
            Some(PathBuf::from(String::from_utf16_lossy(&path_buf[..len])))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;
    pub fn pick_folder(_title: &str) -> Option<PathBuf> {
        None
    }
}
