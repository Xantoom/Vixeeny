// SPDX-License-Identifier: GPL-3.0-or-later
//! OS directories. `VIXEENY_CONFIG_DIR` / `VIXEENY_LOG_DIR` override them (tests, benchmarks, portable installs).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use directories::{ProjectDirs, UserDirs};

fn dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("", "", "Vixeeny")
}

/// `<folder of the executable>/data` when a `portable.flag` file sits next to the executable (the portable zip):
/// settings and logs then travel with the folder.
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    portable_dir_of(exe.parent()?)
}

fn portable_dir_of(exe_dir: &std::path::Path) -> Option<PathBuf> {
    exe_dir.join("portable.flag").exists().then(|| exe_dir.join("data"))
}

/// Directory holding `config.toml`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VIXEENY_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = portable_dir() {
        return Some(dir);
    }
    dirs().map(|d| d.config_dir().to_path_buf())
}

/// `config.toml` path.
pub fn config_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.toml"))
}

/// Cached result of the hardware encoder probe.
pub fn hw_cache_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("hw_cache.toml"))
}

/// The shortcuts the daemon could not register (taken by another program or by Windows), one per line in their
/// canonical spelling: the settings window marks them.
pub fn hotkeys_taken_file() -> Option<PathBuf> {
    cache_dir().map(|d| d.join("hotkeys-taken.txt"))
}

/// The zone of the last zone capture (physical pixels of the desktop), for the shortcut that takes it again.
pub fn last_zone_file() -> Option<PathBuf> {
    cache_dir().map(|d| d.join("last-zone.txt"))
}

/// The text of [`last_zone_file`]: `x,y,width,height`.
pub fn zone_text((x, y, width, height): (i32, i32, u32, u32)) -> String {
    format!("{x},{y},{width},{height}\n")
}

/// Reads [`zone_text`] back; `None` for anything else or an empty zone.
pub fn parse_zone(text: &str) -> Option<(i32, i32, u32, u32)> {
    let mut parts = text.trim().split(',');
    let zone = (
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
    );
    (parts.next().is_none() && zone.2 > 0 && zone.3 > 0).then_some(zone)
}

/// Directory for data that can be rebuilt (the clipboard's file, the shortcuts taken).
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = portable_dir() {
        return Some(dir.join("cache"));
    }
    // %LOCALAPPDATA%\Vixeeny\cache
    dirs().map(|d| d.cache_dir().to_path_buf())
}

/// Directory for rotating log files.
pub fn log_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VIXEENY_LOG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = portable_dir() {
        return Some(dir.join("logs"));
    }
    // %LOCALAPPDATA%\Vixeeny\data\logs
    dirs().map(|d| d.state_dir().unwrap_or_else(|| d.data_local_dir()).join("logs"))
}

/// Directory for what crashes leave (notes and minidumps), beside the logs.
pub fn crash_dir() -> Option<PathBuf> {
    log_dir().and_then(|d| d.parent().map(|p| p.join("crashes")))
}

/// Parent data folder holding both `logs/` and `crashes/`.
pub fn data_dir() -> Option<PathBuf> {
    log_dir().and_then(|d| d.parent().map(Path::to_path_buf))
}

/// Expands the `{pictures}` and `{videos}` placeholders of the `[paths]` settings. Unknown placeholders are left alone;
/// a leading `~` is not special. On Windows every `/` becomes `\\`: its Explorer and folder dialogs refuse the others.
pub fn expand_user_dir(template: &str) -> Option<PathBuf> {
    static USER_DIRS: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let (pictures, videos) = USER_DIRS
        .get_or_init(|| {
            let user = UserDirs::new()?;
            let pictures = user.picture_dir().map_or_else(|| user.home_dir().join("Pictures"), PathBuf::from);
            let videos = user.video_dir().map_or_else(|| user.home_dir().join("Videos"), PathBuf::from);
            Some((pictures.to_string_lossy().into_owned(), videos.to_string_lossy().into_owned()))
        })
        .as_ref()?;
    let expanded = template.replace("{pictures}", pictures).replace("{videos}", videos);
    Some(PathBuf::from(if cfg!(windows) { expanded.replace('/', "\\") } else { expanded }))
}

/// The folders files go to when nothing else is set: dedicated subfolders of Windows' Pictures and Videos.
pub const DEFAULT_IMAGES: &str = "{pictures}/Screens";
pub const DEFAULT_VIDEOS: &str = "{videos}/Records";
pub const DEFAULT_REPLAYS: &str = "{videos}/Replays";

/// Whether `path` is a Windows known root folder (drive root, user home, Pictures, Videos, Desktop, Documents,
/// Downloads) that must never be deleted or emptied automatically when changing a save folder.
pub fn is_protected_user_root(path: &Path) -> bool {
    if std::path::absolute(path).is_ok_and(|p| p.parent().is_none()) {
        return true;
    }
    let target = comparable(path);
    let Some(user) = UserDirs::new() else {
        return false;
    };
    let roots = [
        Some(user.home_dir()),
        user.picture_dir(),
        user.video_dir(),
        user.desktop_dir(),
        user.document_dir(),
        user.download_dir(),
    ];
    // Nor a folder that holds one.
    let holds = format!("{target}\\");
    roots.into_iter().flatten().map(comparable).any(|root| root == target || root.starts_with(&holds))
}

/// `path` as Windows reads it (`..`, `/`, spaces and dots at the end), in lower case, to compare two.
fn comparable(path: &Path) -> String {
    let whole = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    whole.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

/// Whether `dir` is an existing directory containing at least one file or subdirectory.
pub fn folder_has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().and_then(|mut it| it.next()).is_some()
}

/// Removes `dir` if it is an empty directory and not a protected Windows user root. Returns `true` when deleted.
pub fn remove_if_empty(dir: &Path) -> bool {
    if !dir.is_dir() || is_protected_user_root(dir) || folder_has_entries(dir) {
        return false;
    }
    std::fs::remove_dir(dir).is_ok()
}

/// Moves every file and subdirectory from `from` into `to` (renaming when on the same volume, copying then removing
/// across volumes; existing targets in `to` are left untouched). Removes `from` afterward if it is empty and not a
/// protected root.
pub fn move_folder_contents(from: &Path, to: &Path) -> std::io::Result<usize> {
    if comparable(from) == comparable(to) || !from.is_dir() {
        return Ok(0);
    }
    std::fs::create_dir_all(to)?;
    let to_norm = comparable(to);
    let mut moved = 0usize;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let src_norm = comparable(&src);
        // Never move the destination folder into itself when `to` lives inside `from`.
        if to_norm == src_norm || to_norm.starts_with(&format!("{src_norm}\\")) {
            continue;
        }
        let dst = to.join(entry.file_name());
        if dst.exists() {
            continue;
        }
        if std::fs::rename(&src, &dst).is_err() {
            copy_recursive(&src, &dst)?;
            if src.is_dir() {
                std::fs::remove_dir_all(&src)?;
            } else {
                std::fs::remove_file(&src)?;
            }
        }
        moved += 1;
    }
    let _ = remove_if_empty(from);
    Ok(moved)
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let ft = std::fs::symlink_metadata(src)?.file_type();
    if ft.is_symlink() {
        return Ok(());
    }
    if ft.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if ft.is_file() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// Whether a `[paths]` setting can hold files: it is a folder, or it can be made one (the nearest part of it that
/// exists is a folder: a drive that is not plugged in has none). Nothing is created.
pub fn reachable_dir(template: &str) -> bool {
    expand_user_dir(template).is_some_and(|dir| {
        dir.is_absolute() && dir.ancestors().find(|a| a.exists()).is_some_and(std::path::Path::is_dir)
    })
}

/// The folder a file is written to, made ready when it is needed (never before): `setting`'s, created when missing.
/// When it cannot be (a drive unplugged, a name Windows refuses, a file in its place), `fallback`'s, the default one of
/// that kind: a capture is not lost to a folder gone. `None`: neither can be made.
pub fn ready_dir(setting: &str, fallback: &str) -> Option<PathBuf> {
    let make = |dir: &PathBuf| std::fs::create_dir_all(dir).is_ok() && dir.is_dir();
    let wanted = expand_user_dir(setting)?;
    if make(&wanted) {
        return Some(wanted);
    }
    let other = expand_user_dir(fallback)?;
    tracing::warn!("{} cannot be used, the files go to {}", wanted.display(), other.display());
    make(&other).then_some(other)
}

/// A `[paths]` setting as people read it: placeholders expanded, Windows separators.
pub fn display_dir(template: &str) -> String {
    expand_user_dir(template)
        .map_or_else(|| template.to_owned(), |p| p.to_string_lossy().into_owned())
        .replace('/', "\\")
}

/// Writes `bytes` to `path` whole or not at all: a temporary file of this process beside it, flushed to the disk, then
/// renamed over it. A power cut leaves the old file or the new one, never an empty one; two processes writing at once
/// do not mix their files.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // The process and a counter: two threads may write the same file at once.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}-{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(name);
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    written.and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A video or animation written beside its destination. Only the writer owning the temporary file removes it.
pub struct PendingExport<'a> {
    dest: &'a Path,
    temp: PathBuf,
    replace: bool,
}

impl<'a> PendingExport<'a> {
    pub fn new(dest: &'a Path) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let replace = dest.try_exists()?;
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let temp = dest.with_file_name(format!(".vixeeny-{}-{n}.part.tmp", std::process::id()));
            if temp == dest {
                continue;
            }
            match std::fs::File::create_new(&temp) {
                Ok(_) => return Ok(Self { dest, temp, replace }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.temp
    }

    /// Check cancellation after codecs have flushed. A concurrent export may have taken a previously free name.
    pub fn publish(mut self, cancel: &std::sync::atomic::AtomicBool) -> std::io::Result<bool> {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        if !self.replace {
            std::fs::File::create_new(self.dest)?;
        }
        std::fs::rename(&self.temp, self.dest).inspect_err(|_| {
            if !self.replace {
                let _ = std::fs::remove_file(self.dest);
            }
        })?;
        self.temp.clear();
        Ok(true)
    }
}

impl Drop for PendingExport<'_> {
    fn drop(&mut self) {
        if !self.temp.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_exports_and_late_cancellation_leave_the_winning_file_intact() {
        use std::sync::atomic::AtomicBool;
        let dir = std::env::temp_dir().join(format!("vix-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("clip.gif");
        let first = PendingExport::new(&dest).unwrap();
        let second = PendingExport::new(&dest).unwrap();
        let other = second.path().to_owned();
        assert_ne!(first.path(), other);
        std::fs::write(first.path(), b"first").unwrap();
        assert!(first.publish(&AtomicBool::new(false)).unwrap());
        assert!(second.publish(&AtomicBool::new(false)).is_err());
        assert!(!other.exists());
        let cancelled = PendingExport::new(&dest).unwrap();
        std::fs::write(cancelled.path(), b"second").unwrap();
        assert!(!cancelled.publish(&AtomicBool::new(true)).unwrap());
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_last_zone_reads_back_and_nothing_else_does() {
        let zone = (-1920, 40, 800, 600);
        assert_eq!(parse_zone(&zone_text(zone)), Some(zone));
        for bad in ["", "1,2,3", "1,2,3,4,5", "a,2,3,4", "1,2,0,4", "1,2,-3,4"] {
            assert_eq!(parse_zone(bad), None, "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_folders_of_windows_are_protected_however_they_are_written() {
        let user = UserDirs::new().expect("user folders");
        let pictures = user.picture_dir().expect("Pictures").display().to_string();
        for name in ["", "/", " ", "/.", "/Screens/..", "/..", "/../.."] {
            assert!(is_protected_user_root(Path::new(&format!("{pictures}{name}"))), "{name:?}");
        }
        assert!(is_protected_user_root(Path::new("C:/Users/..")));
        assert!(!is_protected_user_root(Path::new(&format!("{pictures}/Screens"))));
    }

    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_no_temporary_one() {
        let dir = std::env::temp_dir().join(format!("vixeeny-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        write_atomic(&path, b"old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folders_are_shown_without_placeholders_or_forward_slashes() {
        let shown = display_dir("{videos}/Vixeeny/Replays");
        assert!(!shown.contains('{') && !shown.contains('/'), "{shown}");
        assert!(shown.ends_with("Vixeeny\\Replays"), "{shown}");
        assert_eq!(display_dir(r"D:\Captures"), r"D:\Captures");
    }

    #[test]
    fn empty_folder_is_removed_and_non_empty_folder_moves_contents() {
        let root = std::env::temp_dir().join(format!("vx-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let empty = root.join("Records");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!folder_has_entries(&empty));
        assert!(remove_if_empty(&empty));
        assert!(!empty.exists());

        let old = root.join("Old");
        let new = root.join("New");
        std::fs::create_dir_all(old.join("sub")).unwrap();
        std::fs::write(old.join("a.mp4"), b"1").unwrap();
        std::fs::write(old.join("sub").join("b.mp4"), b"2").unwrap();
        assert!(folder_has_entries(&old));
        assert!(!remove_if_empty(&old));
        assert_eq!(move_folder_contents(&old, &new).unwrap(), 2);
        assert!(new.join("a.mp4").exists());
        assert!(new.join("sub").join("b.mp4").exists());
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_that_cannot_be_made_gives_way_to_the_default() {
        let base = std::env::temp_dir().join(format!("vx-ready-{}", std::process::id()));
        let fallback = base.join("fallback");
        let wanted = base.join("a/b");
        let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
        assert!(reachable_dir(&text(&wanted)));
        assert_eq!(ready_dir(&text(&wanted), &text(&fallback)), Some(wanted));
        // A file where the folder should be.
        let file = base.join("file");
        std::fs::write(&file, "").unwrap();
        assert!(!reachable_dir(&text(&file.join("sub"))));
        assert_eq!(ready_dir(&text(&file.join("sub")), &text(&fallback)), Some(fallback.clone()));
        assert!(fallback.is_dir());
        assert!(!reachable_dir("relative/folder"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn placeholders_are_expanded() {
        if let Some(dir) = expand_user_dir("{pictures}/Vixeeny") {
            assert!(dir.ends_with("Vixeeny"));
            assert!(!dir.to_string_lossy().contains('{'));
        }
        assert_eq!(expand_user_dir("/abs/{other}").unwrap_or_default(), PathBuf::from("/abs/{other}"));
        #[cfg(windows)]
        for template in [DEFAULT_IMAGES, DEFAULT_VIDEOS, DEFAULT_REPLAYS, "D:/Clips"] {
            let dir = expand_user_dir(template).unwrap().into_os_string().into_string().unwrap();
            assert!(!dir.contains('/'), "{dir}");
        }
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn the_flag_next_to_the_executable_makes_the_install_portable() {
        let dir = std::env::temp_dir().join(format!("vixeeny-portable-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(portable_dir_of(&dir), None);
        let _ = std::fs::write(dir.join("portable.flag"), "");
        assert_eq!(portable_dir_of(&dir), Some(dir.join("data")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
