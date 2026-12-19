//! The Windows folder picker (for choosing the game folder by hand), opening a folder in Explorer or
//! a page of Steam's, and the clipboard.

use std::path::{Path, PathBuf};

use crate::test_mode;

/// Asks for a folder.
#[cfg(windows)]
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
        SIGDN_FILESYSPATH,
    };
    if let Some(test) = test_mode::folder() {
        let picked = std::fs::read_to_string(test.join("pick.txt")).ok()?;
        return Some(PathBuf::from(picked.trim()));
    }
    // SAFETY: COM on this thread (initialized here or already by the window); the returned
    // path is freed with CoTaskMemFree.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        let _ = dialog.SetTitle(&HSTRING::from(title));
        dialog.Show(None).ok()?;
        let path = dialog
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const std::ffi::c_void));
        text.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
pub fn pick_folder(_title: &str) -> Option<PathBuf> {
    None
}

/// Opens a folder in Explorer.
pub fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
}

/// Opens a `steam://` address in Steam.
pub fn open_steam(address: &str) {
    // (The tests don't touch the real Steam.)
    if test_mode::folder().is_none() {
        let _ = std::process::Command::new("explorer.exe").arg(address).spawn();
    }
}

/// Puts a text in the clipboard. Returns whether it got there. (egui's own `copy_text` doesn't
/// tell, and without eframe's `clipboard` feature the text never leaves this program.)
pub fn copy(text: &str) -> bool {
    // (In test mode the user's clipboard stays as it is. The tests inside this program have another.)
    if let (Some(test), false) = (test_mode::folder(), cfg!(test)) {
        return std::fs::write(test.join("copied.txt"), text).is_ok();
    }
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text))
        .is_ok()
}
