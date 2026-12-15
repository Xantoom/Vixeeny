// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows file, folder and message dialogs (`IFileOpenDialog`, `IFileSaveDialog`, `MessageBoxW`).

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileDialog, IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MessageBoxW,
};
use windows::core::{PCWSTR, PWSTR};

struct StaGuard(bool);

impl StaGuard {
    fn init() -> Self {
        // SAFETY: standard STA initialization for the current thread; `Drop` balances it when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self(hr.is_ok())
    }
}

impl Drop for StaGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` in `StaGuard::init`.
            unsafe { CoUninitialize() };
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_folder(dialog: &IFileDialog, dir: &Path) {
    let dir_w = wide(&dir.to_string_lossy());
    // SAFETY: `dir_w` is NUL-terminated UTF-16; `SHCreateItemFromParsingName` returns an owned `IShellItem`.
    if let Ok(item) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_w.as_ptr()), None) } {
        // SAFETY: `item` is a valid `IShellItem`.
        let _ = unsafe { dialog.SetFolder(&item) };
    }
}

fn result_path(dialog: &IFileDialog) -> Option<PathBuf> {
    // SAFETY: `GetResult` returns an owned `IShellItem`; `GetDisplayName` allocates a CoTaskMem string freed below.
    unsafe {
        let item = dialog.GetResult().ok()?;
        let ptr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = ptr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(ptr.0.cast()));
        path
    }
}

/// Opens the native folder picker starting in `initial_dir` when it exists.
pub fn pick_folder(initial_dir: Option<&Path>) -> Option<PathBuf> {
    let _sta = StaGuard::init();
    // SAFETY: standard `IFileOpenDialog` COM creation and modal show on an STA thread.
    let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let base: &IFileDialog = &dialog;
    // SAFETY: valid `IFileDialog` options and show call.
    unsafe {
        let opts = base.GetOptions().ok()?;
        base.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST).ok()?;
        if let Some(dir) = initial_dir {
            set_folder(base, dir);
        }
        base.Show(None).ok()?;
    }
    result_path(base)
}

/// Opens the native Save As dialog. Each filter is `(label, extension_without_dot)`.
pub fn save_file(
    title: &str,
    initial_dir: Option<&Path>,
    file_name: Option<&str>,
    filters: &[(&str, &str)],
) -> Option<PathBuf> {
    let _sta = StaGuard::init();
    // SAFETY: standard `IFileSaveDialog` COM creation on an STA thread.
    let dialog: IFileSaveDialog = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let base: &IFileDialog = &dialog;
    let title_w = wide(title);
    let name_w = file_name.map(wide);
    let filter_bufs: Vec<(Vec<u16>, Vec<u16>)> =
        filters.iter().map(|(label, ext)| (wide(label), wide(&format!("*.{ext}")))).collect();
    let specs: Vec<COMDLG_FILTERSPEC> = filter_bufs
        .iter()
        .map(|(l, s)| COMDLG_FILTERSPEC { pszName: PCWSTR(l.as_ptr()), pszSpec: PCWSTR(s.as_ptr()) })
        .collect();
    // SAFETY: all wide buffers (`title_w`, `name_w`, `filter_bufs`) stay alive across `Set*` and `Show`.
    unsafe {
        let opts = base.GetOptions().ok()?;
        base.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST).ok()?;
        base.SetTitle(PCWSTR(title_w.as_ptr())).ok()?;
        if let Some(dir) = initial_dir {
            set_folder(base, dir);
        }
        if let Some(name) = &name_w {
            base.SetFileName(PCWSTR(name.as_ptr())).ok()?;
        }
        if !specs.is_empty() {
            base.SetFileTypes(&specs).ok()?;
        }
        base.Show(None).ok()?;
    }
    result_path(base)
}

/// Shows an informational Yes/No dialog and returns `true` when the user clicks Yes.
pub fn confirm(title: &str, body: &str) -> bool {
    let title_w = wide(title);
    let body_w = wide(body);
    // SAFETY: both strings are NUL-terminated UTF-16.
    let answer =
        unsafe { MessageBoxW(None, PCWSTR(body_w.as_ptr()), PCWSTR(title_w.as_ptr()), MB_YESNO | MB_ICONINFORMATION) };
    answer == IDYES
}

/// Shows a warning dialog with an OK button.
pub fn warn(title: &str, body: &str) {
    let title_w = wide(title);
    let body_w = wide(body);
    // SAFETY: both strings are NUL-terminated UTF-16.
    unsafe { MessageBoxW(None, PCWSTR(body_w.as_ptr()), PCWSTR(title_w.as_ptr()), MB_OK | MB_ICONWARNING) };
}
