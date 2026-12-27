// SPDX-License-Identifier: GPL-3.0-or-later
//! What tells a game from another program that fills the screen: where the launchers install their games, the programs
//! Windows knows as games (Game Bar), and exclusive full screen. Nothing decides alone: [`is_game`] weighs these
//! signals with the user's own lists.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
};
use windows::core::{HSTRING, PWSTR};

use crate::{MonitorInfo, WindowId, WindowInfo};

/// The launchers: they live where the games are, but are not games.
const LAUNCHERS: &[&str] = &[
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "galaxyclient.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "eadesktop.exe",
    "ealauncher.exe",
    "battle.net.exe",
    "riot client.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "riotclientuxrender.exe",
    "leagueclient.exe",
    "leagueclientux.exe",
    "leagueclientuxrender.exe",
    "playnite.desktopapp.exe",
    "playnite.fullscreenapp.exe",
    "rockstarlauncher.exe",
    "socialclubhelper.exe",
    "xboxpcapp.exe",
    "hyp.exe",
    "amazon games ui.exe",
    "itch.exe",
    "heroic.exe",
];

/// Programs that fill the screen, or that a launcher installs or Windows takes for games, and are none: chats,
/// browsers, players, recorders, tools shown over games. Games only when the user lists them.
const OTHER_PROGRAMS: &[&str] = &[
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "discorddevelopment.exe",
    "vesktop.exe",
    "ts3client_win64.exe",
    "teamspeak.exe",
    "ms-teams.exe",
    "slack.exe",
    "zoom.exe",
    "telegram.exe",
    "whatsapp.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "spotify.exe",
    "vlc.exe",
    "mpv.exe",
    "mpc-hc64.exe",
    "obs64.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "losslessscaling.exe",
];

/// The signs are read again, when next needed, after this long (a game installed meanwhile).
const READ_AGAIN: Duration = Duration::from_secs(5 * 60);

/// What is known about the program in the foreground.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts {
    /// Its window covers a whole monitor.
    pub full_screen: bool,
    /// It has the screen to itself (exclusive full screen).
    pub exclusive: bool,
    /// A launcher installed it, or Windows knows it as a game.
    pub installed_game: bool,
    /// Windows will not say where its executable is: an anti-cheat protects it.
    pub protected: bool,
}

impl Facts {
    /// What still tells a game when its window is not in front: where it is installed. Exclusive full screen is not its
    /// own then, and other programs than games hide their path.
    fn behind(self) -> Self {
        Self { exclusive: false, protected: false, ..self }
    }
}

/// The user's word: programs that are games even without a sign of it, and programs that never are (executable names,
/// lower case).
#[derive(Debug, Clone, Copy)]
pub struct Lists<'a> {
    pub always: &'a [String],
    pub never: &'a [String],
}

/// Whether `exe` (the executable's file name, lower case) is a game, from the `facts` and the user's lists. Full-screen
/// games match exclusive D3D, installed games, or anti-cheat protected processes; windowed games match explicit
/// `always` entries or known installed games (never arbitrary protected/elevated apps).
pub fn is_game(exe: &str, facts: Facts, lists: Lists<'_>) -> bool {
    let listed = |list: &[String]| list.iter().any(|e| e.eq_ignore_ascii_case(exe));
    if listed(lists.never) {
        return false;
    }
    if listed(lists.always) {
        return true;
    }
    if LAUNCHERS.contains(&exe) || OTHER_PROGRAMS.contains(&exe) {
        return false;
    }
    if facts.full_screen { facts.exclusive || facts.installed_game || facts.protected } else { facts.installed_game }
}

/// Whether a protected process (its path hidden) is worth the walk of every process for its name: a window that is not
/// full screen is a game only when the user listed it, so not when the list is empty.
fn named_by_process(full_screen: bool, lists: Lists<'_>) -> bool {
    full_screen || !lists.always.is_empty()
}

/// Whether `exe` (the executable's file name, lower case) is a launcher, not a game.
pub fn is_launcher(exe: &str) -> bool {
    LAUNCHERS.contains(&exe)
}

/// The executable's file name, lower case, as the lists hold it.
pub fn exe_name(path: &str) -> Option<String> {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_lowercase())
}

/// Whether process `pid` is part of the game running as process `game`: the game itself, a process it started, or a
/// program installed with it. A game's in-game web pages (shop, news, events) may come in front in a full-screen window
/// of another process: it is still the game.
pub fn part_of_game(pid: u32, game: u32) -> bool {
    if pid == game {
        return true;
    }
    // Its number may since have gone to another program.
    if !crate::process_alive(game) {
        return false;
    }
    if crate::process_ancestors(pid).contains(&game) {
        return true;
    }
    match (crate::process_path(pid), crate::process_path(game)) {
        (Some(exe), Some(game_exe)) => installed_with(&exe, &game_exe),
        _ => false,
    }
}

/// Whether `exe` lies in the folder of `game_exe` or below it. Not when that folder is too near the root of the disk to
/// be the game's own (`C:\Program Files`).
pub fn installed_with(exe: &str, game_exe: &str) -> bool {
    let (Some(dir), Some(game_dir)) = (Path::new(exe).parent(), Path::new(game_exe).parent()) else {
        return false;
    };
    let words = |p: &Path| {
        p.components()
            .filter_map(|c| match c {
                std::path::Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (dir, game_dir) = (words(dir), words(game_dir));
    let root = |p: &str| Path::new(p).components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    game_dir.len() >= 2 && root(exe) == root(game_exe) && dir.starts_with(&game_dir)
}

/// Whether `window` belongs to Vixeeny: this process, or an executable next to it.
pub fn is_ours(window: &WindowInfo) -> bool {
    if window.pid == std::process::id() {
        return true;
    }
    let dir = |p: &Path| p.parent().map(|d| d.to_string_lossy().to_lowercase());
    match (window.exe_path.as_deref(), std::env::current_exe()) {
        (Some(exe), Ok(me)) => dir(Path::new(exe)).is_some() && dir(Path::new(exe)) == dir(&me),
        _ => false,
    }
}

/// A window covering a whole monitor: a game or a video, not a window among others.
pub fn is_full_screen(window: &WindowInfo, monitors: &[MonitorInfo]) -> bool {
    let w = &window.rect;
    monitors.iter().any(|m| {
        let m = &m.rect;
        w.x <= m.x
            && w.y <= m.y
            && w.x + w.width as i32 >= m.x + m.width as i32
            && w.y + w.height as i32 >= m.y + m.height as i32
    })
}

/// Finds the games running; keeps the signs between calls.
#[derive(Default)]
pub struct Detector {
    signals: GameSignals,
    read_at: Option<Instant>,
    refreshing: Option<std::sync::mpsc::Receiver<GameSignals>>,
}

impl Detector {
    /// Starts reading launcher/registry game signals in the background so the first fullscreen event does not stall.
    pub fn warm(&mut self) {
        self.start_refresh();
    }

    fn start_refresh(&mut self) {
        if self.refreshing.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("game-signals".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _ = tx.send(GameSignals::read());
            })
            .is_ok()
        {
            self.refreshing = Some(rx);
        }
    }

    fn poll_refresh(&mut self) {
        if let Some(rx) = &self.refreshing {
            match rx.try_recv() {
                Ok(fresh) => {
                    self.signals = fresh;
                    self.read_at = Some(Instant::now());
                    self.refreshing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.refreshing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// The full-screen game in the foreground, if there is one.
    pub fn game_in_front(&mut self, lists: Lists<'_>) -> Option<WindowInfo> {
        let window = crate::foreground_window().ok()??;
        self.game(window, true, lists)
    }

    /// The game in the foreground, else the first one, front to back, whose window shows behind the others or on
    /// another screen. Not a minimized one: nothing of it can be filmed.
    pub fn open_game(&mut self, lists: Lists<'_>) -> Option<WindowInfo> {
        if let Some(game) = self.game_in_front(lists) {
            return Some(game);
        }
        let windows = crate::top_level_windows().ok()?;
        windows.into_iter().filter(|w| crate::window_shown(w.id)).find_map(|w| self.game(w, false, lists))
    }

    /// `window` if it is a full-screen game (the window Windows reported in the foreground).
    pub fn game_at(&mut self, window: WindowId, lists: Lists<'_>) -> Option<WindowInfo> {
        let window = crate::window_info(window).ok()??;
        self.game(window, true, lists)
    }

    /// `window` if it is a game, `front` or behind other windows. A game protected by an anti-cheat hides its
    /// executable's path: it is then known by its file name alone (in `exe_path` too).
    fn game(&mut self, mut window: WindowInfo, front: bool, lists: Lists<'_>) -> Option<WindowInfo> {
        if is_ours(&window) {
            return None;
        }
        // Ignore tiny popups/splash windows in windowed mode; full-screen always qualifies.
        let monitors = crate::monitor_layout().ok()?;
        let full_screen = is_full_screen(&window, &monitors);
        if !full_screen && (window.rect.width < 320 || window.rect.height < 240) {
            return None;
        }
        let protected = window.exe_path.is_none();
        if protected {
            if !named_by_process(front && full_screen, lists) {
                return None;
            }
            window.exe_path = Some(crate::process_name(window.pid)?);
        }
        let path = window.exe_path.clone()?;
        let exe = exe_name(&path)?;
        self.poll_refresh();
        if self.read_at.is_none() {
            if let Some(rx) = self.refreshing.take()
                && let Ok(fresh) = rx.recv()
            {
                self.signals = fresh;
                self.read_at = Some(Instant::now());
            } else {
                self.signals = GameSignals::read();
                self.read_at = Some(Instant::now());
            }
        } else if self.read_at.is_some_and(|t| t.elapsed() >= READ_AGAIN) {
            // Refresh launcher/registry signals off the daemon's main hotkey thread.
            self.start_refresh();
        }
        let facts = Facts {
            full_screen,
            exclusive: exclusive_full_screen() && !only_maximized(window.id),
            installed_game: !protected && self.signals.installed_game(&path),
            protected,
        };
        let facts = if front { facts } else { facts.behind() };
        is_game(&exe, facts, lists).then_some(window)
    }
}

/// The name a game is shown by: as its executable describes itself, else the title of its window, else its file name.
/// An engine's own name, left in the description by the game, says nothing of it.
pub fn display_name(path: &str, title: &str) -> String {
    const ENGINES: &[&str] = &[
        "ue4",
        "ue5",
        "ue4game",
        "ue5game",
        "unrealgame",
        "unreal engine",
        "unrealengine",
        "bootstrappackagedgame",
        "unity",
        "godot",
        "godot engine",
    ];
    let meta = crate::exe_metadata(path);
    [meta.product_name, meta.file_description, Some(title.to_owned())]
        .into_iter()
        .flatten()
        .map(|n| n.trim().to_owned())
        .find(|n| !n.is_empty() && !ENGINES.contains(&n.to_lowercase().as_str()))
        .unwrap_or_else(|| Path::new(path).file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
}

/// Where games are installed on this computer, read from the launchers and from Windows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameSignals {
    /// The launchers' game folders (Steam, Epic, GOG, EA, Ubisoft, Battle.net, Riot, Xbox), normalised by
    /// [`normalise`].
    pub folders: Vec<String>,
    /// The executables Windows recognised as games (Game Bar), normalised.
    pub known: Vec<String>,
}

impl GameSignals {
    /// Reads the launchers' settings and the registry (a few milliseconds).
    pub fn read() -> Self {
        let mut folders = Vec::new();
        folders.extend(steam_folders());
        folders.extend(epic_folders());
        folders.extend(xbox_folders());
        for (root, key, value) in [
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\GOG.com\Games", "path"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\GOG.com\Games", "path"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs", "InstallDir"),
        ] {
            folders.extend(subkey_strings(root, key, value));
        }
        folders.extend(publisher_folders());
        let mut folders: Vec<String> = folders.iter().filter(|f| specific_enough(f)).map(|f| normalise(f)).collect();
        folders.sort();
        folders.dedup();
        let mut known: Vec<String> =
            subkey_strings(HKEY_CURRENT_USER, r"System\GameConfigStore\Children", "MatchedExeFullPath")
                .iter()
                .map(|p| normalise_file(p))
                .collect();
        known.sort();
        known.dedup();
        Self { folders, known }
    }

    /// Whether `exe` (a full path) is installed by a launcher, known to Windows as a game, or made with a game engine.
    pub fn installed_game(&self, exe: &str) -> bool {
        let file = normalise_file(exe);
        self.known.binary_search(&file).is_ok()
            || self.folders.iter().any(|f| file.starts_with(f))
            || made_with_an_engine(exe)
    }
}

/// A full-screen Direct3D program has the screen to itself (exclusive mode). Borderless full screen, the most common
/// today, does not show here.
pub fn exclusive_full_screen() -> bool {
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    // SAFETY: no arguments.
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// Whether `window` is an ordinary maximized window. [`exclusive_full_screen`] tells of the whole session, not of a
/// window: with a game on one monitor, a chat maximized on another one without a taskbar covers it all, and must not
/// pass for the game.
fn only_maximized(window: WindowId) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW, IsZoomed};
    let hwnd = HWND(window.0 as usize as *mut _);
    // SAFETY: plain queries; a stale handle answers 0.
    let (zoomed, ex) = unsafe { (IsZoomed(hwnd).as_bool(), GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) };
    maximized_below_others(zoomed, ex)
}

/// Direct3D puts a window that takes the screen above all others: one that is maximized and not topmost did not.
fn maximized_below_others(zoomed: bool, ex_style: u32) -> bool {
    zoomed && ex_style & windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST.0 == 0
}

/// A folder as compared: lower case, backslashes, one trailing backslash.
pub fn normalise(folder: &str) -> String {
    let mut f = normalise_file(folder);
    while f.ends_with('\\') {
        f.pop();
    }
    f.push('\\');
    f
}

fn normalise_file(path: &str) -> String {
    path.trim().replace('/', "\\").to_lowercase()
}

/// A folder deep enough to hold games only: not a drive, not `Program Files` itself.
fn specific_enough(folder: &str) -> bool {
    let parts: Vec<String> = normalise(folder).split('\\').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    match parts.as_slice() {
        [] | [_] => false,
        [_, second] => {
            !matches!(second.as_str(), "program files" | "program files (x86)" | "programdata" | "users" | "windows")
        }
        _ => true,
    }
}

/// `steamapps\common` of every Steam library.
fn steam_folders() -> Vec<String> {
    let Some(steam) = crate::registry::string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath") else {
        return Vec::new();
    };
    let steam = PathBuf::from(steam);
    let mut libraries = vec![steam.display().to_string()];
    if let Ok(vdf) = std::fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf")) {
        libraries.extend(steam_libraries(&vdf));
    }
    libraries.into_iter().map(|l| Path::new(&l).join(r"steamapps\common").display().to_string()).collect()
}

/// The `"path"` entries of `libraryfolders.vdf`.
fn steam_libraries(vdf: &str) -> Vec<String> {
    vdf.lines()
        .filter_map(|line| {
            let mut quoted = line.split('"').skip(1).step_by(2);
            (quoted.next()? == "path").then(|| quoted.next().map(|p| p.replace(r"\\", r"\")))?
        })
        .collect()
}

/// The install folders in the Epic launcher's manifests.
fn epic_folders() -> Vec<String> {
    let data = std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    let Ok(entries) = std::fs::read_dir(data.join(r"Epic\EpicGamesLauncher\Data\Manifests")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "item"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|json| json_string(&json, "InstallLocation"))
        .collect()
}

/// The value of `"field": "..."` in a JSON text (its escapes undone).
fn json_string(json: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    let rest = &json[json.find(&key)? + key.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// `X:\XboxGames` on every drive (where the Xbox app installs PC Game Pass games).
fn xbox_folders() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    // DRIVE_FIXED: the Xbox app installs on local disks only. A network drive is never asked: one that is gone would
    // keep this thread waiting for its time-out.
    const FIXED: u32 = 3;
    // SAFETY: plain call.
    let drives = unsafe { GetLogicalDrives() };
    ('C'..='Z')
        .filter(|d| drives & (1 << (*d as u32 - 'A' as u32)) != 0)
        .filter(|d| {
            let root = windows::core::HSTRING::from(format!(r"{d}:\"));
            // SAFETY: a NUL-terminated root path.
            let kind = unsafe { GetDriveTypeW(&root) };
            kind == FIXED
        })
        .map(|d| format!(r"{d}:\XboxGames"))
        .filter(|f| Path::new(f).is_dir())
        .collect()
}

/// The publishers whose installed programs are games (their launchers are told apart by name).
const GAME_PUBLISHERS: &[&str] = &[
    "electronic arts",
    "blizzard entertainment",
    "riot games",
    "rockstar games",
    "ubisoft",
    "kuro technology",
    "kuro games",
    "cognosphere",
    "mihoyo",
    "hoyoverse",
];

/// Whether `exe` (a full path) was made with a game engine: an Unreal Engine game's executable is
/// `<name>-Win64-Shipping.exe`, a Unity game has the engine's library beside it. Games that come with their own
/// launcher are found this way.
fn made_with_an_engine(exe: &str) -> bool {
    let path = Path::new(exe);
    let unreal = path.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase().ends_with("-shipping"));
    unreal
        || path
            .parent()
            .is_some_and(|dir| ["UnityPlayer.dll", "GameAssembly.dll"].iter().any(|lib| dir.join(lib).is_file()))
}

/// The install folders of the programs published by [`GAME_PUBLISHERS`], from the list of installed programs.
fn publisher_folders() -> Vec<String> {
    let mut folders = Vec::new();
    for (root, key) in [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
    ] {
        for sub in subkeys(root, key) {
            let path = format!(r"{key}\{sub}");
            let publisher = crate::registry::string(root, &path, "Publisher").unwrap_or_default();
            let publisher = publisher.to_lowercase();
            if !GAME_PUBLISHERS.iter().any(|p| publisher.contains(p)) {
                continue;
            }
            // Some installers leave the location out: the folder of their icon then.
            let folder = crate::registry::string(root, &path, "InstallLocation")
                .map(|f| f.trim_matches('"').to_owned())
                .filter(|f| !f.is_empty())
                .or_else(|| {
                    let icon = crate::registry::string(root, &path, "DisplayIcon")?;
                    let icon = icon.trim_matches('"');
                    let file = icon.split(',').next().unwrap_or(icon);
                    Some(Path::new(file).parent()?.to_string_lossy().into_owned())
                });
            folders.extend(folder);
        }
    }
    folders
}

/// The names of the subkeys of a registry key.
fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let mut opened = HKEY::default();
    // SAFETY: `opened` receives the key, closed below.
    let status = unsafe { RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_READ, &raw mut opened) };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut buffer = [0u16; 256];
    for index in 0.. {
        let mut len = buffer.len() as u32;
        // SAFETY: `buffer` holds `len` characters; the optional out-pointers are not asked for.
        let status = unsafe {
            RegEnumKeyExW(opened, index, Some(PWSTR(buffer.as_mut_ptr())), &raw mut len, None, None, None, None)
        };
        if status != ERROR_SUCCESS {
            break;
        }
        names.push(String::from_utf16_lossy(&buffer[..len as usize]));
    }
    // SAFETY: opened above.
    let _ = unsafe { RegCloseKey(opened) };
    names
}

/// `value` of every subkey of `key`.
fn subkey_strings(root: HKEY, key: &str, value: &str) -> Vec<String> {
    subkeys(root, key).iter().filter_map(|sub| crate::registry::string(root, &format!(r"{key}\{sub}"), value)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game behind an anti-cheat in a window is found when the user listed it.
    #[test]
    fn a_protected_window_is_named_when_it_may_be_a_listed_game() {
        let listed = ["game.exe".to_owned()];
        let lists = |always: &'static [String]| Lists { always, never: &[] };
        assert!(named_by_process(true, lists(&[])));
        assert!(!named_by_process(false, lists(&[])), "no list: the walk of every process is spared");
        let always = Lists { always: &listed, never: &[] };
        assert!(named_by_process(false, always));
        let facts = Facts { full_screen: false, exclusive: false, installed_game: false, protected: true };
        assert!(is_game("game.exe", facts, always));
    }

    #[test]
    fn a_program_installed_with_the_game_is_part_of_it() {
        let game = r"D:\Games\Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe";
        // Its in-game web pages.
        let web = r"d:\games\wuthering waves game\Client\Binaries\Win64\ThirdParty\KrPcSdk_Global\KRSDKExternal.exe";
        assert!(installed_with(web, game));
        assert!(installed_with(game, game));
        assert!(!installed_with(r"C:\Program Files\Browser\browser.exe", game));
        assert!(!installed_with(r"E:\Games\Wuthering Waves Game\Client\Binaries\Win64\x.exe", game));
        // A folder near the root of the disk holds many programs.
        assert!(!installed_with(r"C:\Program Files\Other\other.exe", r"C:\Program Files\game.exe"));
        assert!(!installed_with(r"C:\Games\Other\other.exe", r"C:\Games\Mine\game.exe"));
    }

    #[test]
    fn the_steam_libraries_are_read_from_their_file() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}\n";
        assert_eq!(steam_libraries(vdf), [r"C:\Program Files (x86)\Steam", r"D:\SteamLibrary"]);
    }

    #[test]
    fn the_epic_install_folder_is_read_from_its_manifest() {
        let json =
            "{\n\t\"FormatVersion\": 0,\n\t\"InstallLocation\": \"C:\\\\Program Files\\\\Epic Games\\\\Fortnite\",\n}";
        assert_eq!(json_string(json, "InstallLocation").as_deref(), Some(r"C:\Program Files\Epic Games\Fortnite"));
        assert_eq!(json_string(json, "Missing"), None);
    }

    #[test]
    fn a_game_is_found_by_its_folder_or_as_windows_knows_it() {
        let signals = GameSignals {
            folders: vec![normalise(r"D:\SteamLibrary\steamapps\common")],
            known: vec![normalise_file(r"C:\Games\Indie\indie.exe")],
        };
        assert!(signals.installed_game(r"D:\SteamLibrary\steamapps\common\Hades\Hades.exe"));
        assert!(signals.installed_game("d:/steamlibrary/steamapps/common/x/x.exe"));
        assert!(signals.installed_game(r"C:\GAMES\Indie\Indie.exe"));
        assert!(!signals.installed_game(r"D:\SteamLibrary\steamapps\commonX\a.exe"));
        assert!(!signals.installed_game(r"C:\Program Files\VideoLAN\VLC\vlc.exe"));
        // The lists hold file names in lower case.
        assert_eq!(exe_name(r"C:\Games\Hades\Hades.EXE").as_deref(), Some("hades.exe"));
    }

    #[test]
    fn a_game_engine_is_a_sign_of_a_game() {
        assert!(made_with_an_engine(
            r"C:\Program Files\Wuthering Waves\Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe"
        ));
        assert!(!made_with_an_engine(r"C:\Windows\System32\notepad.exe"));
        let dir = std::env::temp_dir().join("vixeeny-unity-test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("UnityPlayer.dll"), b"").unwrap();
        assert!(made_with_an_engine(&dir.join("Game.exe").to_string_lossy()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_drive_or_program_files_is_not_a_game_folder() {
        assert!(!specific_enough(r"C:\"));
        assert!(!specific_enough(r"C:\Program Files"));
        assert!(!specific_enough(""));
        assert!(specific_enough(r"C:\Riot Games"));
        assert!(specific_enough(r"C:\Program Files\EA Games\Battlefield 6"));
    }

    fn facts(full_screen: bool, exclusive: bool, installed_game: bool) -> Facts {
        Facts { full_screen, exclusive, installed_game, protected: false }
    }

    const NONE: Lists<'static> = Lists { always: &[], never: &[] };

    #[test]
    fn a_full_screen_program_needs_a_sign_of_a_game() {
        // A film, a slideshow, the desktop: full screen, no sign.
        assert!(!is_game("vlc.exe", facts(true, false, false), NONE));
        assert!(!is_game("powerpnt.exe", facts(true, false, false), NONE));
        // Installed by a launcher, known to Windows, or exclusive full screen.
        assert!(is_game("hades.exe", facts(true, false, true), NONE));
        assert!(is_game("old.exe", facts(true, true, false), NONE));
        // A known installed game in a window is also detected; a random windowed app is not.
        assert!(is_game("hades.exe", facts(false, false, true), NONE));
        assert!(!is_game("vlc.exe", facts(false, false, false), NONE));
        // An anti-cheat hides where it is installed: that is a sign in full screen, not for elevated windowed apps.
        let protected = Facts { protected: true, ..facts(true, false, false) };
        assert!(is_game("client-win64-shipping.exe", protected, NONE));
        let protected_windowed = Facts { protected: true, ..facts(false, false, false) };
        assert!(!is_game("taskmgr.exe", protected_windowed, NONE));
    }

    /// A chat maximized on the second monitor while a game has the first one to itself.
    #[test]
    fn a_maximized_window_does_not_have_the_screen_to_itself() {
        let topmost = windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST.0;
        assert!(maximized_below_others(true, 0));
        assert!(!maximized_below_others(true, topmost));
        assert!(!maximized_below_others(false, 0));
    }

    /// Discord got the replay in place of the game: neither full screen nor what Windows knows makes it a game.
    #[test]
    fn a_chat_is_never_a_game_unless_listed() {
        let all = Facts { protected: true, ..facts(true, true, true) };
        for exe in ["discord.exe", "discordptb.exe", "chrome.exe"] {
            assert!(!is_game(exe, all, NONE), "{exe}");
            assert!(!is_game(exe, facts(false, false, true), NONE), "{exe}");
        }
        let always = ["discord.exe".to_owned()];
        assert!(is_game("discord.exe", all, Lists { always: &always, never: &[] }));
    }

    /// Behind other windows, a game is known by where it is installed or by the user's list.
    #[test]
    fn a_game_behind_other_windows_needs_a_sign_of_its_own() {
        let protected = Facts { protected: true, ..facts(true, true, false) };
        assert!(!is_game("tool.exe", protected.behind(), NONE));
        assert!(is_game("hades.exe", facts(true, false, true).behind(), NONE));
        assert!(is_game("hades.exe", facts(false, false, true).behind(), NONE));
        let always = ["tool.exe".to_owned()];
        assert!(is_game("tool.exe", protected.behind(), Lists { always: &always, never: &[] }));
    }

    #[test]
    fn the_launchers_are_not_games() {
        assert!(!is_game("steam.exe", facts(true, false, true), NONE));
        assert!(!is_game("leagueclientux.exe", facts(true, false, true), NONE));
    }

    #[test]
    fn the_user_has_the_last_word() {
        let (always, never) = (["indie.exe".to_owned()], ["hades.exe".to_owned(), "steam.exe".to_owned()]);
        let lists = Lists { always: &always, never: &never };
        assert!(is_game("indie.exe", facts(true, false, false), lists));
        assert!(!is_game("hades.exe", facts(true, true, true), lists));
        // Always works in windowed mode too.
        assert!(is_game("indie.exe", facts(false, false, false), lists));
        // A list written by hand, in any case.
        let (always, never) = (["Indie.EXE".to_owned()], ["HADES.exe".to_owned()]);
        let lists = Lists { always: &always, never: &never };
        assert!(is_game("indie.exe", facts(true, false, false), lists));
        assert!(!is_game("hades.exe", facts(true, true, true), lists));
    }
}
