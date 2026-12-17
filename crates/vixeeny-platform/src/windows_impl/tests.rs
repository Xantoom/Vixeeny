// SPDX-License-Identifier: GPL-3.0-or-later

/// Vixeeny's own windows are tool windows: they show, though a capture of a window leaves them out.
#[test]
fn a_tool_window_shows_though_it_is_not_capturable() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    // SAFETY: a window of a system class, off the screens, destroyed below.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            windows::core::w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE,
            -32000,
            -32000,
            10,
            10,
            None,
            None,
            None,
            None,
        )
    }
    .expect("a window");
    let (shown, capturable) = (super::is_shown(hwnd), super::is_capturable(hwnd));
    // SAFETY: the window made above, on this thread.
    let _ = unsafe { DestroyWindow(hwnd) };
    assert!(shown);
    assert!(!capturable);
    assert!(!super::is_shown(hwnd), "gone");
}

/// A window that is gone is left as it is asked; a window among others, the desktop's, shows as it is.
#[test]
fn a_window_gone_or_among_others_is_captured_as_seen() {
    assert!(super::captured_as_seen(crate::WindowId(0x7fff_fff0)));
    // SAFETY: no arguments.
    let shell = unsafe { windows::Win32::UI::WindowsAndMessaging::GetShellWindow() };
    assert!(super::captured_as_seen(crate::WindowId(shell.0 as usize as u64)));
}

/// A window shows until it is minimised or gone.
#[test]
fn a_window_shows_while_it_is_there() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SW_SHOWMINNOACTIVE, ShowWindow, WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
    };
    assert!(!super::window_shown(crate::WindowId(0x7fff_fff0)));
    // A window of the test's own: the one in front can be anything, a hidden or a tool window too.
    // SAFETY: a window of a system class, off the screens and never activated, destroyed below.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            windows::core::w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE,
            -32000,
            -32000,
            10,
            10,
            None,
            None,
            None,
            None,
        )
    }
    .expect("a window");
    let id = crate::WindowId(hwnd.0 as usize as u64);
    let shown = super::window_shown(id);
    // SAFETY: the window made above, on this thread.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
    let minimised = super::window_shown(id);
    // SAFETY: the window made above, on this thread.
    let _ = unsafe { DestroyWindow(hwnd) };
    assert!(shown);
    assert!(!minimised, "minimised");
    assert!(!super::window_shown(id), "gone");
}

#[test]
fn a_window_is_full_screen_when_it_covers_its_whole_monitor() {
    let r = |left, top, right, bottom| super::RECT { left, top, right, bottom };
    let monitor = r(1920, 0, 4480, 1440);
    assert!(super::covers(&r(1920, 0, 4480, 1440), &monitor));
    // Borderless windows often overhang by a few pixels.
    assert!(super::covers(&r(1912, -8, 4488, 1448), &monitor));
    // Maximised, the taskbar still shows: not full screen.
    assert!(!super::covers(&r(1920, 0, 4480, 1392), &monitor));
    assert!(!super::covers(&r(0, 0, 1920, 1080), &monitor));
}

#[test]
fn the_end_of_a_process_is_reported() {
    use std::time::Duration;
    let mut child = std::process::Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul"]).spawn().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    assert!(super::on_process_exit(child.id(), move || tx.send(()).unwrap()));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "still running");
    child.wait().unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // A process already gone: at once.
    let (tx, rx) = std::sync::mpsc::channel();
    assert!(super::on_process_exit(child.id(), move || tx.send(()).unwrap()));
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn a_program_icon_is_read_with_its_transparency() {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let (w, h, rgba) = super::exe_icon(&format!(r"{windir}\explorer.exe"), 48).expect("explorer.exe has an icon");
    assert_eq!((w, h), (48, 48));
    assert_eq!(rgba.len(), 48 * 48 * 4);
    // Drawn on a transparent ground: some pixels clear, some solid.
    assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 0));
    assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
    assert!(super::exe_icon(r"C:\nowhere\nothing.exe", 48).is_none());
}

#[test]
fn acquire_lock_serializes_access_and_times_out_when_held() {
    use std::time::Duration;
    let name = format!("Vixeeny.TestLock.{}", std::process::id());
    let guard = super::acquire_lock(&name, Duration::from_secs(1)).expect("initial lock");
    let name2 = name.clone();
    let blocked =
        std::thread::spawn(move || super::acquire_lock(&name2, Duration::from_millis(50)).is_some()).join().unwrap();
    assert!(!blocked, "second thread must time out while held");
    drop(guard);
    let acquired =
        std::thread::spawn(move || super::acquire_lock(&name, Duration::from_secs(1)).is_some()).join().unwrap();
    assert!(acquired, "lock is available once dropped");
}

#[test]
fn a_path_written_with_slashes_names_the_right_file_for_the_explorer() {
    use std::path::{Path, PathBuf};

    use windows::Win32::UI::Shell::{ILCreateFromPathW, SHGetPathFromIDListW};
    use windows::core::PCWSTR;

    let dir = std::env::temp_dir().join(format!("vixeeny shell, {}", std::process::id()));
    std::fs::create_dir_all(dir.join("Screens")).unwrap();
    std::fs::write(dir.join("Screens").join("a.png"), b"x").unwrap();
    let mixed = PathBuf::from(format!("{}/Screens/a.png", dir.display()));

    // What the Shell makes of the same path left as it is.
    let wide = super::utf16z(&mixed.display().to_string());
    // SAFETY: a NUL-terminated string living for the call.
    assert!(unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) }.is_null(), "the Shell reads `/` now");

    let item = super::ShellItem::of(&mixed).unwrap();
    let mut named = [0u16; 260];
    // SAFETY: a valid item and a buffer of MAX_PATH.
    assert!(unsafe { SHGetPathFromIDListW(item.0, &mut named) }.as_bool());
    let named = String::from_utf16_lossy(&named);
    assert!(named.trim_end_matches('\0').ends_with("Screens\\a.png"), "{named}");
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(super::explorer_argument(&super::shell_path(Path::new("C:/My, clips"))), "\"C:\\My, clips\"");
    assert_eq!(super::explorer_argument("D:\\"), "D:\\");
}
