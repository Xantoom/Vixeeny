// SPDX-License-Identifier: GPL-3.0-or-later
//! The Win32 calls behind the monitors, windows, processes and shell functions of the crate.

use std::ffi::c_void;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIDevice, IDXGIFactory1, IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, HHOOK, IsWindowVisible, SetWindowsHookExW, UnhookWindowsHookEx,
    WS_EX_TOOLWINDOW,
};
use windows::core::{Interface, PWSTR};

use crate::{HdrInfo, MonitorId, MonitorInfo, PhysicalRect, PlatformError, Result, WindowId, WindowInfo};

const MONITORINFOF_PRIMARY: u32 = 1;

/// Takes the current folder out of the places Windows looks for a DLL loaded by name: a program started from a
/// downloads folder must not pick up a DLL lying there.
pub fn harden_dll_search() {
    use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
    // SAFETY: an empty constant string.
    let _ = unsafe { SetDllDirectoryW(windows::core::w!("")) };
}

/// Opts the process into per-monitor DPI awareness (v2) so every API reports physical pixels. Failure means it was
/// already set (manifest or earlier call), which is fine.
pub fn ensure_dpi_aware() {
    // SAFETY: plain call with a constant context handle.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn rect_of(r: RECT) -> PhysicalRect {
    PhysicalRect::new(
        r.left,
        r.top,
        u32::try_from(r.right - r.left).unwrap_or(0),
        u32::try_from(r.bottom - r.top).unwrap_or(0),
    )
}

fn os_err(what: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Os(format!("{what}: {e}"))
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed by `listed()` below, alive for the whole (synchronous)
    // enumeration.
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(monitor);
    TRUE
}

/// Every monitor, with its HDR state.
pub fn monitors() -> Result<Vec<MonitorInfo>> {
    listed(true)
}

/// Every monitor without its HDR state (`hdr` is `None`): enough to place a window or tell one full screen, without
/// asking the graphics cards.
pub fn monitor_layout() -> Result<Vec<MonitorInfo>> {
    listed(false)
}

fn listed(with_hdr: bool) -> Result<Vec<MonitorInfo>> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only dereferences the pointer to `handles`, which outlives the call.
    let ok = unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&raw mut handles as isize)) };
    if !ok.as_bool() {
        return Err(PlatformError::Os("EnumDisplayMonitors failed".into()));
    }
    let outputs = if with_hdr { dxgi_outputs() } else { Vec::new() };
    let paths = if outputs.iter().any(|(_, hdr, ..)| *hdr) { query_display_paths() } else { None };
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a valid MONITORINFOEXW whose size field is set; MONITORINFOEXW starts with a MONITORINFO,
        // so the pointer cast is the documented usage.
        let ok = unsafe { GetMonitorInfoW(handle, (&raw mut info).cast::<MONITORINFO>()) };
        if !ok.as_bool() {
            continue; // unplugged between the two calls
        }
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        // SAFETY: both out-pointers are valid for the call. On failure keep 96 (100 %).
        let _ = unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let name_len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
        out.push(MonitorInfo {
            id: MonitorId(handle.0 as usize as u64),
            name: String::from_utf16_lossy(&info.szDevice[..name_len]),
            rect: rect_of(info.monitorInfo.rcMonitor),
            work: rect_of(info.monitorInfo.rcWork),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi: dpi_x,
            hdr: hdr_of(&outputs, paths.as_deref(), MonitorId(handle.0 as usize as u64)),
        });
    }
    Ok(out)
}

/// The highest refresh rate among the monitors, in Hz (60 when it cannot be read).
pub fn max_refresh_hz() -> u32 {
    let Ok(list) = monitor_layout() else { return 60 };
    list.iter()
        .filter_map(|m| {
            let name = utf16z(&m.name);
            let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            // SAFETY: `name` is NUL-terminated and `mode` a DEVMODEW whose size field is set.
            let ok = unsafe {
                EnumDisplaySettingsW(windows::core::PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &raw mut mode)
            };
            // 0 and 1 mean "the hardware default".
            (ok.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
        })
        .max()
        .unwrap_or(60)
}

/// Whether Windows shows HDR ("Use HDR" on) on at least one monitor.
pub fn hdr_active() -> bool {
    monitors().is_ok_and(|list| list.iter().any(|m| m.hdr.is_some()))
}

pub fn cursor_position() -> Result<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: `p` is a valid out-pointer.
    unsafe { GetCursorPos(&mut p) }.map_err(|e| os_err("GetCursorPos", e))?;
    Ok((p.x, p.y))
}

fn hwnd_of(id: WindowId) -> HWND {
    HWND(id.0 as usize as *mut c_void)
}

/// The handle of the window in front (0 when there is none).
pub fn foreground_handle() -> u64 {
    // SAFETY: no arguments; returns NULL when there is no foreground window.
    unsafe { GetForegroundWindow() }.0 as usize as u64
}

pub fn foreground_window() -> Result<Option<WindowInfo>> {
    // SAFETY: no arguments; returns NULL when there is no foreground window.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return Ok(None);
    }
    window_info(WindowId(hwnd.0 as usize as u64))
}

/// Visible frame of the window. DWM excludes the invisible resize border that `GetWindowRect` includes on Windows
/// 10/11.
fn frame_rect(hwnd: HWND) -> Option<PhysicalRect> {
    frame(hwnd).map(rect_of)
}

/// The visible frame of `hwnd` (without the invisible borders of a normal window), as Windows gives it.
fn frame(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: `r` is a RECT and the size passed matches it.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        // SAFETY: `r` is a valid out-pointer.
        unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    }
    Some(r)
}

/// The full path of the executable of process `pid`, when it can be read.
pub fn process_path(pid: u32) -> Option<String> {
    exe_path(pid)
}

/// Whether the process `pid` is still running.
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::Win32::System::Threading::GetExitCodeProcess;
    /// What `GetExitCodeProcess` reports while the process runs.
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: the handle is closed on every path; `code` is a valid out-pointer.
    unsafe {
        let process = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(process) => process,
            // An anti-cheat can deny `OpenProcess` on a live game process: confirm via the process list.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return process_name(pid).is_some(),
            Err(_) => return false,
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(process, &raw mut code).is_ok();
        let _ = CloseHandle(process);
        ok && code == STILL_ACTIVE
    }
}

fn exe_path(pid: u32) -> Option<String> {
    // SAFETY: standard query of a process image name into a buffer whose capacity is passed and updated by the call;
    // the handle is closed on every path.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        result.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// The executable's file name of process `pid`, from the list of processes: it is there even when the process hides its
/// path (anti-cheat protection).
pub fn process_name(pid: u32) -> Option<String> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    // SAFETY: a snapshot walked with an entry whose size is set, then closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            if entry.th32ProcessID == pid {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                found = Some(String::from_utf16_lossy(&entry.szExeFile[..len]));
                break;
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        found.filter(|n| !n.is_empty())
    }
}

/// The processes that started `pid`: its parent first, then the parent's, and so on (as far as they still run).
pub fn process_ancestors(pid: u32) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut parents = std::collections::HashMap::new();
    // SAFETY: a snapshot walked with an entry whose size is set, then closed.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    let mut chain = Vec::new();
    let mut at = pid;
    // A parent's number may since have gone to a newer process: the chain can loop.
    while let Some(&parent) = parents.get(&at) {
        if parent == 0 || parent == pid || chain.contains(&parent) || chain.len() >= 32 {
            break;
        }
        chain.push(parent);
        at = parent;
    }
    chain
}

/// Leaves a window of this process out of every screen capture (Windows 10 2004 or later).
pub fn exclude_from_capture(id: WindowId) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
    // SAFETY: plain call on a window of this process.
    unsafe { SetWindowDisplayAffinity(hwnd_of(id), WDA_EXCLUDEFROMCAPTURE) }
        .map_err(|e| os_err("SetWindowDisplayAffinity", e))
}

pub fn window_info(id: WindowId) -> Result<Option<WindowInfo>> {
    let hwnd = hwnd_of(id);
    let Some(rect) = frame_rect(hwnd) else {
        return Ok(None); // the window is gone
    };
    let mut title = [0u16; 512];
    // SAFETY: the buffer is valid for writes and its length is passed.
    let len = unsafe { GetWindowTextW(hwnd, &mut title) };
    let mut pid = window_pid(hwnd);
    let mut exe = exe_path(pid);
    // A Store app's window belongs to ApplicationFrameHost, which only frames it (for every Store app): the app is the
    // process of its content, a window of its own inside the frame.
    if exe.as_deref().is_some_and(|p| p.to_ascii_lowercase().ends_with("\\applicationframehost.exe"))
        && let Some(app) = framed_app(hwnd, pid)
    {
        (pid, exe) = (app, exe_path(app));
    }
    Ok(Some(WindowInfo {
        id,
        title: String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)]),
        rect,
        pid,
        exe_path: exe,
    }))
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out-pointer; a stale handle leaves 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    pid
}

/// The process of the content of a frame window `hwnd` of process `frame`: its first child window of another process.
fn framed_app(hwnd: HWND, frame: u32) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::EnumChildWindows;
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only dereferences the pointer to `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(hwnd), Some(collect_window), LPARAM(&raw mut children as isize)) };
    children.into_iter().map(window_pid).find(|pid| *pid != 0 && *pid != frame)
}

unsafe extern "system" fn collect_window(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    // SAFETY: `data` is the `&mut Vec<HWND>` passed by the `EnumWindows` callers of this module.
    let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    list.push(hwnd);
    TRUE
}

/// Whether window `id` still shows: there, visible, not minimised.
pub fn window_shown(id: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    let hwnd = hwnd_of(id);
    // SAFETY: a plain query; a stale handle answers false.
    is_capturable(hwnd) && !unsafe { IsIconic(hwnd) }.as_bool()
}

pub(crate) fn is_capturable(hwnd: HWND) -> bool {
    // SAFETY: a simple query on a window handle; a stale handle just returns 0.
    let tool = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 != 0;
    !tool && is_shown(hwnd)
}

/// Whether `hwnd` shows: visible, and not cloaked (on another virtual desktop, a suspended UWP app, or one of Vixeeny's
/// windows kept out of sight). Tool windows too, which [`is_capturable`] leaves out.
pub(crate) fn is_shown(hwnd: HWND) -> bool {
    // SAFETY: simple queries on a window handle; stale handles just return false/errors.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut cloaked = 0u32;
        let _ =
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast::<c_void>(), size_of::<u32>() as u32);
        cloaked == 0
    }
}

/// Visible, titled top-level windows, front to back (the order of `EnumWindows`).
pub fn top_level_windows() -> Result<Vec<WindowInfo>> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only dereferences the pointer to `handles`, which outlives the call.
    unsafe { EnumWindows(Some(collect_window), LPARAM(&raw mut handles as isize)) }
        .map_err(|e| os_err("EnumWindows", e))?;
    let mut out = Vec::new();
    for hwnd in handles.into_iter().filter(|h| is_capturable(*h)) {
        if let Some(info) = window_info(WindowId(hwnd.0 as usize as u64))?
            && !info.title.is_empty()
            && !info.rect.is_empty()
        {
            out.push(info);
        }
    }
    Ok(out)
}

/// `true` when the user chose the dark theme for apps (`AppsUseLightTheme` = 0).
pub fn system_prefers_dark() -> bool {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let key = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    crate::registry::dword(HKEY_CURRENT_USER, key, "AppsUseLightTheme") == Some(0)
}

/// What [`on_colour_change`] calls, by window (of the thread that runs it).
type ColourChange = Box<dyn Fn()>;

thread_local! {
    static COLOUR_CHANGES: std::cell::RefCell<std::collections::HashMap<isize, std::rc::Rc<ColourChange>>> =
        std::cell::RefCell::default();
}

/// Calls `f` on the window's thread each time Windows' colours change (light or dark, the accent, the transparency
/// effects), as Windows tells the window itself (`WM_SETTINGCHANGE` "ImmersiveColorSet", the accent's colour). Called
/// again for the same window, the new `f` replaces the old one. `f` runs inside the window's message handling: it
/// should only schedule its work. The window must belong to the calling thread.
pub fn on_colour_change(id: WindowId, f: ColourChange) -> bool {
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    // Only the subclass functions every comctl32 has: the programs' manifest asks for version 6, but a test program,
    // without it, gets 5.8, where `GetWindowSubclass` is missing (a program that imports it does not start).
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{WM_DWMCOLORIZATIONCOLORCHANGED, WM_NCDESTROY, WM_SETTINGCHANGE};
    const ID: usize = 0x5649_5843; // "VIXC"
    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        let colours = match msg {
            WM_DWMCOLORIZATIONCOLORCHANGED => true,
            // SAFETY: for this message, a non-null `lparam` is a NUL-terminated wide string of the system.
            WM_SETTINGCHANGE if lparam.0 != 0 => unsafe {
                windows::core::PCWSTR(lparam.0 as *const u16).to_string().is_ok_and(|area| area == "ImmersiveColorSet")
            },
            _ => false,
        };
        let key = hwnd.0 as isize;
        if colours {
            // Taken out of the map before the call: the call may register again.
            let f = COLOUR_CHANGES.with(|map| map.borrow().get(&key).cloned());
            if let Some(f) = f {
                f();
            }
        }
        if msg == WM_NCDESTROY {
            COLOUR_CHANGES.with(|map| map.borrow_mut().remove(&key));
            // SAFETY: the window goes: its subclass goes with it.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(proc), id) };
        }
        // SAFETY: the window's own handling goes on.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }
    let hwnd = hwnd_of(id);
    let key = hwnd.0 as isize;
    let had = COLOUR_CHANGES.with(|map| map.borrow_mut().insert(key, std::rc::Rc::new(f)).is_some());
    if had {
        return true;
    }
    // SAFETY: a live window of this thread; the subclass holds no data of its own.
    let done = unsafe { SetWindowSubclass(hwnd, Some(proc), ID, 0) }.as_bool();
    if !done {
        COLOUR_CHANGES.with(|map| map.borrow_mut().remove(&key));
    }
    done
}

/// Whether Windows' transparency effects are on (Settings → Personalization → Colors), as they are unless turned off.
pub fn transparency_effects() -> bool {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let key = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    crate::registry::dword(HKEY_CURRENT_USER, key, "EnableTransparency") != Some(0)
}

/// Where Windows keeps whether the Print Screen key opens its Snipping Tool.
const SNIPPING_KEY: &str = r"Control Panel\Keyboard";
const SNIPPING_VALUE: &str = "PrintScreenKeyForSnippingEnabled";

/// Whether Windows 11 opens its Snipping Tool with the Print Screen key (Settings → Accessibility → Keyboard): a
/// program's shortcut of the key alone still fires, and the tool opens with it. Windows 11 does it by default since
/// 22H2 (build 22621): a value never written means on there, off before.
pub fn print_screen_opens_snipping_tool() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    match crate::registry::dword(HKEY_CURRENT_USER, SNIPPING_KEY, SNIPPING_VALUE) {
        Some(on) => on != 0,
        None => crate::registry::string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )
        .and_then(|build| build.parse::<u32>().ok())
        .is_some_and(|build| build >= 22_621),
    }
}

/// Stops Windows opening its Snipping Tool with the Print Screen key, as turning off the switch in Windows' settings
/// does: the key then only does what its shortcut does. Windows reads the value at each press: the next one already
/// leaves the tool closed, without signing out.
pub fn take_print_screen() -> Result<()> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    crate::registry::set_dword(HKEY_CURRENT_USER, SNIPPING_KEY, SNIPPING_VALUE, 0).map_err(PlatformError::Os)
}

/// Gives the Print Screen key back to Windows' Snipping Tool (Vixeeny is uninstalled).
pub fn give_print_screen() -> Result<()> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    crate::registry::set_dword(HKEY_CURRENT_USER, SNIPPING_KEY, SNIPPING_VALUE, 1).map_err(PlatformError::Os)
}

/// `false` when the user turned off animations in Windows ("Show animations in Windows").
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = TRUE;
    // SAFETY: `on` is a valid BOOL for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

/// Waits until the compositor has drawn the next frame of the screen.
pub fn wait_for_composition() {
    // SAFETY: plain call.
    let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
}

/// The window and the callback of [`on_click_outside`].
type Outside = Option<(HWND, std::rc::Rc<dyn Fn()>)>;

thread_local! {
    static OUTSIDE: std::cell::RefCell<Outside> = const { std::cell::RefCell::new(None) };
}

/// Removes the hook of [`on_click_outside`] when dropped.
pub struct OutsideClicks(HHOOK);

impl Drop for OutsideClicks {
    fn drop(&mut self) {
        // SAFETY: the hook was installed by `on_click_outside` and is removed once.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
        OUTSIDE.with(|o| o.borrow_mut().take());
    }
}

/// Calls `clicked` whenever a mouse button goes down outside window `id`, wherever the focus is. Losing the focus is
/// not enough to notice a click elsewhere: a window Windows did not let come to the front never had it. The calling
/// thread must pump messages (any UI event loop does); `clicked` runs on it.
pub fn on_click_outside(id: WindowId, clicked: Box<dyn Fn()>) -> Option<OutsideClicks> {
    use windows::Win32::UI::WindowsAndMessaging::{
        MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_XBUTTONDOWN,
    };
    unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let down = matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN);
        if code >= 0 && down {
            // SAFETY: for `WH_MOUSE_LL`, `lparam` points at the event.
            let point = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) }.pt;
            let callback = OUTSIDE.with(|o| {
                let (hwnd, clicked) = o.borrow().as_ref().map(|(h, c)| (*h, std::rc::Rc::clone(c)))?;
                let mut r = RECT::default();
                // SAFETY: `r` is a valid out-pointer; a window gone reads as "outside".
                let known = unsafe { GetWindowRect(hwnd, &mut r) }.is_ok();
                let inside = known && point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom;
                (!inside).then_some(clicked)
            });
            if let Some(clicked) = callback {
                clicked();
            }
        }
        // SAFETY: passes the event on, as every hook must.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
    OUTSIDE.with(|o| *o.borrow_mut() = Some((hwnd_of(id), std::rc::Rc::from(clicked))));
    // SAFETY: a low-level hook runs on this thread's message loop; its procedure lives as long as the program.
    match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook), None, 0) } {
        Ok(h) => Some(OutsideClicks(h)),
        Err(_) => {
            OUTSIDE.with(|o| o.borrow_mut().take());
            None
        }
    }
}

/// Whether a window over `window` covers the whole of `monitor` (both screen rectangles).
pub fn covers(window: &RECT, monitor: &RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// Whether `hwnd` covers its whole monitor, measured as the game detection measures it (the visible frame, not the
/// invisible borders that make a maximised window overflow its screen).
fn fills_its_monitor(hwnd: HWND) -> bool {
    monitor_of(hwnd).is_some_and(|monitor| frame(hwnd).is_some_and(|window| covers(&window, &monitor)))
}

/// The screen rectangle of `hwnd`'s monitor.
fn monitor_of(hwnd: HWND) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow};
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: a valid out-pointer; a window that is gone makes the calls fail.
    let known = unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool()
    };
    known.then_some(info.rcMonitor)
}

/// Whether a capture of `window` shows what its screen does. A window filling its screen whose drawing area does not (a
/// game left with a frame of the wrong size by its changes of resolution) is shown whole on the screen, but composed by
/// Windows, as a window capture takes it, shifted and cut. `true` for a window among others, or one gone.
pub fn captured_as_seen(window: WindowId) -> bool {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let hwnd = hwnd_of(window);
    let Some(monitor) = monitor_of(hwnd).filter(|_| fills_its_monitor(hwnd)) else {
        return true;
    };
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: valid out-pointers; a window that is gone makes the calls fail.
    let known = unsafe { GetClientRect(hwnd, &mut client).is_ok() && ClientToScreen(hwnd, &mut origin).as_bool() };
    if !known {
        return true;
    }
    let drawn = RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + client.right - client.left,
        bottom: origin.y + client.bottom - client.top,
    };
    covers(&drawn, &monitor)
}

/// The client area of `window` (excluding title bar and window borders) in physical screen pixels, or `None` when
/// unavailable or empty.
pub fn window_client_rect(window: WindowId) -> Option<PhysicalRect> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let hwnd = hwnd_of(window);
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: valid out-pointers; fails cleanly if the window is gone.
    let ok = unsafe { GetClientRect(hwnd, &mut client).is_ok() && ClientToScreen(hwnd, &mut origin).as_bool() };
    if !ok {
        return None;
    }
    let width = u32::try_from(client.right - client.left).ok().filter(|&w| w > 0)?;
    let height = u32::try_from(client.bottom - client.top).ok().filter(|&h| h > 0)?;
    Some(PhysicalRect::new(origin.x, origin.y, width, height))
}

/// The main document / web-page viewport inside `window` (e.g. a browser tab without the tab bar, address bar or
/// bookmarks bar), queried via Windows UI Automation (`UIA_DocumentControlTypeId`) and clipped to the window's client
/// area. Returns `None` when no distinct document viewport is exposed.
pub fn window_document_rect(window: WindowId) -> Option<PhysicalRect> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    };
    let hwnd = hwnd_of(window);
    let clip = window_client_rect(window)?;
    // SAFETY: COM and UI Automation calls on this thread; COM is uninitialized only if we initialized it.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let uninit = init.is_ok();
        let found = (|| -> Option<PhysicalRect> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let root = uia.ElementFromHandle(hwnd).ok()?;
            let cond = uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_DocumentControlTypeId.0))
                .ok()?;
            let doc = root.FindFirst(TreeScope_Descendants, &cond).ok()?;
            let r = doc.CurrentBoundingRectangle().ok()?;
            let w = u32::try_from(r.right - r.left).ok().filter(|&w| w >= 64)?;
            let h = u32::try_from(r.bottom - r.top).ok().filter(|&h| h >= 64)?;
            let rect = PhysicalRect::new(r.left, r.top, w, h).intersection(&clip)?;
            (rect.width >= 64 && rect.height >= 64 && rect != clip).then_some(rect)
        })();
        if uninit {
            CoUninitialize();
        }
        found
    }
}

/// Calls `changed` with the window concerned, on a thread of its own, each time a window comes to the foreground and
/// each time the window in the foreground goes full screen (a game that takes the screen after its splash window; not
/// when it leaves it), for as long as the program runs. Nothing is polled: Windows tells. The window comes from
/// Windows' own report: asking for the foreground later may find another (the taskbar, a moment). `false` when Windows
/// refused the hook.
pub fn on_foreground_change(changed: impl Fn(WindowId) + Send + 'static) -> bool {
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow,
        GetMessageW, GetWindowThreadProcessId, MSG, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };
    /// What the hook thread keeps.
    struct Watch {
        changed: Box<dyn Fn(WindowId)>,
        /// The hook on the moves of the foreground program's windows.
        moves: Option<HWINEVENTHOOK>,
        /// The foreground window, and whether it filled its monitor when last seen.
        front: (HWND, bool),
    }
    thread_local! {
        static WATCH: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) };
    }
    /// Follows the moves of `hwnd`'s program only (not every window of the session).
    fn follow(watch: &mut Watch, hwnd: HWND) {
        if let Some(old) = watch.moves.take() {
            // SAFETY: a hook this thread set.
            let _ = unsafe { UnhookWinEvent(old) };
        }
        watch.front = (hwnd, fills_its_monitor(hwnd));
        let mut pid = 0;
        // SAFETY: a valid out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid == 0 {
            return;
        }
        // SAFETY: as the foreground hook, called from this thread's message loop.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(moved),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        watch.moves = (!hook.is_invalid()).then_some(hook);
    }
    unsafe extern "system" fn foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
        WATCH.with(|w| {
            if let Some(watch) = &mut *w.borrow_mut() {
                follow(watch, hwnd);
                (watch.changed)(WindowId(hwnd.0 as usize as u64));
            }
        });
    }
    unsafe extern "system" fn moved(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
        // The window itself (not its caret or a part of it).
        if object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 {
            return;
        }
        WATCH.with(|w| {
            let Some(watch) = &mut *w.borrow_mut() else {
                return;
            };
            if hwnd != watch.front.0 {
                return;
            }
            // Told only when it enters full screen, not at every move or non-fullscreen transition.
            let full = fills_its_monitor(hwnd);
            if full != watch.front.1 {
                watch.front.1 = full;
                if full {
                    (watch.changed)(WindowId(hwnd.0 as usize as u64));
                }
            }
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("foreground".into())
        .spawn(move || {
            // SAFETY: an out-of-context hook calls `foreground` from this thread's message loop below, which runs until
            // the program ends.
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(foreground),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            let _ = tx.send(!hook.is_invalid());
            if hook.is_invalid() {
                return;
            }
            let mut watch = Watch { changed: Box::new(changed), moves: None, front: (HWND::default(), false) };
            // SAFETY: plain call.
            follow(&mut watch, unsafe { GetForegroundWindow() });
            WATCH.with(|w| *w.borrow_mut() = Some(watch));
            let mut msg = MSG::default();
            // SAFETY: a plain message loop on this thread.
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                // SAFETY: `msg` was filled by `GetMessageW`.
                unsafe { DispatchMessageW(&msg) };
            }
            WATCH.with(|w| {
                if let Some(watch) = w.borrow_mut().take()
                    && let Some(moves) = watch.moves
                {
                    // SAFETY: hook installed on this thread.
                    let _ = unsafe { UnhookWinEvent(moves) };
                }
            });
            // SAFETY: hook installed on this thread.
            let _ = unsafe { UnhookWinEvent(hook) };
        })
        .is_ok();
    spawned && rx.recv().unwrap_or(false)
}

/// The smallest window of a game counted as a page over it, in pixels each way: the game's buttons and handles are
/// smaller.
const PAGE_MIN: u32 = 64;

/// Whether one of the game's own windows shows over its window `game` (process `pid`): an in-game web page, its shop or
/// its account window, of the game's process or of another process of the game (see [`crate::games::part_of_game`]).
/// Only while the game is in front: another program in front is not the game's. Never for a game in a window: its
/// screen shows other programs too.
pub fn game_page_in_front(game: WindowId, pid: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetLayeredWindowAttributes, IsIconic, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, WS_EX_LAYERED,
    };
    let game_hwnd = hwnd_of(game);
    let pid_of = |hwnd: HWND| {
        let mut pid = 0u32;
        // SAFETY: a valid out-pointer; a stale handle leaves 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        pid
    };
    // SAFETY: plain call.
    let front = unsafe { GetForegroundWindow() };
    let front_pid = pid_of(front);
    if front.0.is_null() || front_pid == 0 || !crate::games::part_of_game(front_pid, pid) {
        return false;
    }
    if !fills_its_monitor(game_hwnd) {
        return false;
    }
    let Some(game_rect) = frame_rect(game_hwnd) else {
        return false;
    };
    // Shows, at a size of a page, over the game. Invisible layered helper windows (alpha 0) do not count.
    let a_page = |hwnd: HWND| {
        let mut cloaked = 0u32;
        // SAFETY: plain queries on a window handle; a stale one answers false or fails.
        let shown = unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let invisible_layer = if ex & WS_EX_LAYERED.0 != 0 {
                let (mut alpha, mut flags) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
                GetLayeredWindowAttributes(hwnd, None, Some(&raw mut alpha), Some(&raw mut flags)).is_ok()
                    && (flags.0 & LWA_ALPHA.0 != 0)
                    && alpha == 0
            } else {
                false
            };
            !invisible_layer
                && IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&raw mut cloaked).cast::<c_void>(),
                    size_of::<u32>() as u32,
                )
                .map_or(true, |()| cloaked == 0)
        };
        shown
            && frame_rect(hwnd)
                .and_then(|r| r.intersection(&game_rect))
                .is_some_and(|r| r.width >= PAGE_MIN && r.height >= PAGE_MIN)
    };
    if front != game_hwnd {
        return a_page(front);
    }
    // The game in front, a window of the game above it (shown without taking the keyboard).
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only dereferences the pointer to `handles`, which outlives the call.
    if unsafe { EnumWindows(Some(collect_window), LPARAM(&raw mut handles as isize)) }.is_err() {
        return false;
    }
    let own_pid = std::process::id();
    let mut non_game_pids = Vec::new();
    if !process_alive(pid) {
        return false;
    }
    let game_exe = process_path(pid);
    for h in handles.into_iter().take_while(|h| *h != game_hwnd) {
        if !a_page(h) {
            continue;
        }
        let h_pid = pid_of(h);
        if h_pid == 0 || h_pid == own_pid || non_game_pids.contains(&h_pid) {
            continue;
        }
        let same_folder =
            game_exe.as_deref().zip(process_path(h_pid)).is_some_and(|(g, exe)| crate::games::installed_with(&exe, g));
        if h_pid == pid || same_folder || process_ancestors(h_pid).contains(&pid) {
            return true;
        }
        non_game_pids.push(h_pid);
    }
    false
}

/// Stops the watch of [`on_game_windows`] when dropped.
pub struct GameWindows {
    thread: u32,
}

impl Drop for GameWindows {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        // SAFETY: plain call; the thread ends its loop on `WM_QUIT` and removes its hooks.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Calls `changed`, on a thread of its own, each time a window comes to the foreground and each time a window of
/// process `pid` shows, hides or goes: when [`game_page_in_front`] may have changed. Windows tells; nothing is polled.
/// `None` when Windows refused the hooks.
pub fn on_game_windows(pid: u32, changed: impl Fn() + Send + 'static) -> Option<GameWindows> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_SYSTEM_FOREGROUND, GetMessageW,
        MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };
    thread_local! {
        static CHANGED: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    }
    unsafe extern "system" fn told(_: HWINEVENTHOOK, _: u32, _: HWND, object: i32, child: i32, _: u32, _: u32) {
        // A window itself, not a part of it.
        if object == OBJID_WINDOW.0 && child == CHILDID_SELF as i32 {
            CHANGED.with(|c| {
                if let Some(changed) = &*c.borrow() {
                    changed();
                }
            });
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("game-windows".into())
        .spawn(move || {
            let hook = |first, last, process| {
                // SAFETY: out-of-context hooks call `told` from this thread's message loop below.
                let hook = unsafe {
                    SetWinEventHook(
                        first,
                        last,
                        None,
                        Some(told),
                        process,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                (!hook.is_invalid()).then_some(hook)
            };
            // The foreground, of any program; the windows of the game's process going, showing and hiding.
            let hooks = [
                hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0),
                hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, pid),
            ];
            let Some(hooks) = hooks.iter().copied().collect::<Option<Vec<_>>>() else {
                for installed in hooks.into_iter().flatten() {
                    // SAFETY: installed above on this thread.
                    let _ = unsafe { UnhookWinEvent(installed) };
                }
                let _ = tx.send(None);
                return;
            };
            CHANGED.with(|c| *c.borrow_mut() = Some(Box::new(changed)));
            let mut msg = MSG::default();
            // Force Windows to create this thread's message queue before publishing its thread ID so an immediate
            // `Drop` -> `PostThreadMessageW(WM_QUIT)` cannot fail with `ERROR_INVALID_THREAD_ID`.
            // SAFETY: plain call on this thread before entering `GetMessageW`.
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
            // SAFETY: plain call.
            let _ = tx.send(Some(unsafe { GetCurrentThreadId() }));
            // SAFETY: a plain message loop on this thread, until `WM_QUIT`.
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                // SAFETY: `msg` was filled by `GetMessageW`.
                unsafe { DispatchMessageW(&msg) };
            }
            for hook in hooks {
                // SAFETY: hooks this thread set.
                let _ = unsafe { UnhookWinEvent(hook) };
            }
        })
        .ok()?;
    rx.recv().ok().flatten().map(|thread| GameWindows { thread })
}

/// Calls `ended` on a thread of its own when process `pid` ends (at once if it already has). `false` when it cannot be
/// watched: no thread, or a process that runs but may not be opened (a protected one) — `ended` is then never called.
/// Blocks the calling thread until process `pid` exits or `timeout` elapses. Returns `Some(true)` if the process ended
/// (or was already gone), `Some(false)` on timeout, and `None` if the process could not be opened.
pub fn wait_process_exit(pid: u32, timeout: Option<std::time::Duration>) -> Option<bool> {
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: `OpenProcess` returns an owned handle closed below.
    let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Some(true),
        Err(_) => return None,
    };
    let ms = timeout.map_or(INFINITE, |d| u32::try_from(d.as_millis()).unwrap_or(INFINITE - 1));
    // SAFETY: `handle` is a live process handle owned by this function.
    let waited = unsafe { WaitForSingleObject(handle, ms) };
    // SAFETY: closes the handle opened above.
    let _ = unsafe { CloseHandle(handle) };
    Some(waited == WAIT_OBJECT_0)
}

/// Calls `ended` on a background thread once process `pid` exits. Returns `false` if the process cannot be opened.
pub fn on_process_exit(pid: u32, ended: impl FnOnce() + Send + 'static) -> bool {
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows::Win32::System::Threading::{INFINITE, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    struct ProcessGuard(usize);
    impl Drop for ProcessGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a live process handle owned by this guard.
            let _ = unsafe { CloseHandle(HANDLE(self.0 as *mut c_void)) };
        }
    }
    // SAFETY: the handle is owned by `ProcessGuard` and closed even if thread spawn fails.
    let process = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(handle) => Some(ProcessGuard(handle.0 as usize)),
        // No such process: it has already ended.
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => None,
        Err(_) => return false,
    };
    std::thread::Builder::new()
        .name("process-exit".into())
        .spawn(move || {
            if let Some(guard) = process {
                let h = HANDLE(guard.0 as *mut c_void);
                // SAFETY: `h` is a live process handle owned by `guard`.
                unsafe { WaitForSingleObject(h, INFINITE) };
                drop(guard);
            }
            ended();
        })
        .is_ok()
}

/// Calls `changed(i)` on a thread of its own each time a file is written, created, renamed or deleted in `dirs[i]` (not
/// its subfolders), for as long as the program runs. Windows wakes the thread; nothing is polled. `false` when a folder
/// cannot be watched.
pub fn on_dir_change(dirs: &[std::path::PathBuf], changed: impl Fn(usize) + Send + 'static) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
        FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};
    struct ChangeGuard(Vec<usize>);
    impl Drop for ChangeGuard {
        fn drop(&mut self) {
            for h in &self.0 {
                // SAFETY: change notification handles owned by this guard.
                let _ = unsafe { FindCloseChangeNotification(HANDLE(*h as *mut c_void)) };
            }
        }
    }
    let mut guard = ChangeGuard(Vec::with_capacity(dirs.len()));
    for dir in dirs {
        let _ = std::fs::create_dir_all(dir);
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path; the handle is owned by `guard` and closed on drop.
        let watch = unsafe {
            FindFirstChangeNotificationW(
                windows::core::PCWSTR(wide.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
        match watch {
            Ok(h) => guard.0.push(h.0 as usize),
            Err(_) => break,
        }
    }
    if guard.0.len() != dirs.len() {
        return false;
    }
    std::thread::Builder::new()
        .name("dir-change".into())
        .spawn(move || {
            let live: Vec<HANDLE> = guard.0.iter().map(|h| HANDLE(*h as *mut c_void)).collect();
            loop {
                // SAFETY: live handles owned by `guard` for the duration of this loop.
                let waited = unsafe { WaitForMultipleObjects(&live, false, INFINITE) };
                let i = waited.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
                // SAFETY: as above; the notification is armed again for the next change.
                if i >= live.len() || unsafe { FindNextChangeNotification(live[i]) }.is_err() {
                    break;
                }
                changed(i);
            }
            drop(guard);
        })
        .is_ok()
}

/// The desktop's wallpaper: the file of its picture, or its plain colour (`[r, g, b]`) when it has none.
pub fn wallpaper() -> crate::Wallpaper {
    use windows::Win32::Graphics::Gdi::{COLOR_DESKTOP, GetSysColor};
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut path = [0_u16; 1024];
    // SAFETY: `path` holds `path.len()` UTF-16 units for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            path.len() as u32,
            Some(path.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let end = path.iter().position(|u| *u == 0).unwrap_or(path.len());
    let file = String::from_utf16_lossy(&path[..end]);
    if ok.is_ok() && !file.trim().is_empty() {
        return crate::Wallpaper::Picture(file.into());
    }
    // SAFETY: plain call; 0x00BBGGRR.
    let c = unsafe { GetSysColor(COLOR_DESKTOP) };
    crate::Wallpaper::Colour([c as u8, (c >> 8) as u8, (c >> 16) as u8])
}

/// The accent colour the user chose in Windows (`[r, g, b]`).
pub fn system_accent() -> Option<[u8; 3]> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    // 0xAABBGGRR
    let data = crate::registry::dword(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\DWM", "AccentColor")?;
    (data != 0).then_some([data as u8, (data >> 8) as u8, (data >> 16) as u8])
}

/// Dresses a normal window the Windows 11 way: the title bar follows the theme and takes the colour of the window, so
/// the two look like one. Older Windows ignore the parts they lack.
pub fn style_window(id: WindowId, dark: bool, caption: [u8; 3]) -> Result<()> {
    // DWMWA_USE_IMMERSIVE_DARK_MODE = 20, DWMWA_BORDER_COLOR = 34, DWMWA_CAPTION_COLOR = 35, DWMWA_TEXT_COLOR = 36 (the
    // colours are COLORREFs: 0x00BBGGRR).
    let hwnd = hwnd_of(id);
    let set = |attribute: i32, value: u32| {
        // SAFETY: `value` is a live u32 of the size the attribute wants.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(attribute),
                (&raw const value).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
    };
    let colorref = |[r, g, b]: [u8; 3]| u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16;
    let text = if dark { [255, 255, 255] } else { [26, 26, 26] };
    let result = set(20, u32::from(dark));
    let _ = set(35, colorref(caption));
    let _ = set(34, colorref(caption));
    let _ = set(36, colorref(text));
    result.map_err(|e| PlatformError::Os(e.to_string()))
}

/// Puts Mica, the backdrop of Windows 11 (22H2 and later), behind the whole window: what the window leaves transparent
/// shows it. False where Windows has none (the window stays as it is).
pub fn mica(id: WindowId) -> bool {
    use windows::Win32::Graphics::Dwm::{DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DwmEnableBlurBehindWindow};
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
    // DWMWA_SYSTEMBACKDROP_TYPE = 38, DWMSBT_MAINWINDOW = 2.
    let hwnd = hwnd_of(id);
    let kind = 2u32;
    // SAFETY: `kind` is a live u32 of the size the attribute wants.
    let backdrop = unsafe {
        DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(38), (&raw const kind).cast(), std::mem::size_of::<u32>() as u32)
    };
    if backdrop.is_err() {
        return false;
    }
    // DWM then follows the alpha of the window's pixels. (Not by extending the frame over the window: Windows would
    // draw its title band and buttons over the window's own.) The empty region blurs nothing.
    // SAFETY: plain GDI and DWM calls on a live window; the region is deleted after use.
    unsafe {
        let none = CreateRectRgn(0, 0, -1, -1);
        let behind = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: TRUE,
            hRgnBlur: none,
            fTransitionOnMaximized: false.into(),
        };
        let done = DwmEnableBlurBehindWindow(hwnd, &raw const behind);
        let _ = DeleteObject(none.into());
        done.is_ok()
    }
}

/// The user's locale tag (`fr-FR`), for the `auto` language.
pub fn user_locale() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is valid for writes and its length is passed to the call.
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    let len = usize::try_from(len).ok()?.checked_sub(1)?; // drop the NUL
    String::from_utf16(buf.get(..len)?).ok()
}

/// Holds the name for as long as it lives; a second holder of the same name gets `None`.
pub struct InstanceGuard(HANDLE);

// SAFETY: a mutex handle can be closed from any thread.
unsafe impl Send for InstanceGuard {}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: the handle was created by `single_instance` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Takes the per-session instance lock called `name`: `Some` for the first caller.
pub fn single_instance(name: &str) -> Option<InstanceGuard> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    let wide: Vec<u16> = format!("Local\\{name}\0").encode_utf16().collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let handle = unsafe { CreateMutexW(None, false, windows::core::PCWSTR(wide.as_ptr())) }.ok()?;
    // SAFETY: reads the thread's last error, set by the call above.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: closing the handle we just got.
        let _ = unsafe { CloseHandle(handle) };
        return None;
    }
    Some(InstanceGuard(handle))
}

/// Holds a per-session named mutex until dropped, releasing it for the next waiter.
pub struct LockGuard(HANDLE);

impl Drop for LockGuard {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::ReleaseMutex;
        // SAFETY: the mutex was acquired by `acquire_lock` on this thread and is released and closed once.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits up to `timeout` for the per-session named mutex `name`. Returns `None` if waiting timed out or the mutex could
/// not be opened.
pub fn acquire_lock(name: &str, timeout: std::time::Duration) -> Option<LockGuard> {
    use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    let wide: Vec<u16> = format!("Local\\{name}\0").encode_utf16().collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let handle = unsafe { CreateMutexW(None, false, windows::core::PCWSTR(wide.as_ptr())) }.ok()?;
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: `handle` is a live mutex handle; WAIT_ABANDONED still grants ownership when a prior holder crashed.
    let waited = unsafe { WaitForSingleObject(handle, ms) };
    if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
        Some(LockGuard(handle))
    } else {
        // SAFETY: closing the handle we opened without acquiring ownership.
        let _ = unsafe { CloseHandle(handle) };
        None
    }
}

/// The application identity of every Vixeeny process: their windows group under one taskbar button, with the name and
/// icon of the Start menu shortcut (which carries the same id).
pub const APP_ID: &str = "Xantoom.Vixeeny";

pub fn set_app_id() -> Result<()> {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let wide = utf16z(APP_ID);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    unsafe { SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR(wide.as_ptr())) }
        .map_err(|e| os_err("SetCurrentProcessExplicitAppUserModelID", e))
}

/// Gives `id` the icon of this program's executable (its resource 1), large and small: the taskbar and Alt+Tab show it.
/// Each size is drawn from the icon file's own images.
pub fn set_exe_icon(id: WindowId) {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SendMessageW, WM_SETICON,
    };
    // SAFETY: the resource is read from this executable; a missing one makes the call fail. Shared icons are loaded
    // once per size and stay for the life of the process: every window uses the same ones.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            let icon = LoadImageW(
                Some(module.into()),
                // MAKEINTRESOURCE(1).
                windows::core::PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR | LR_SHARED,
            );
            if let Ok(icon) = icon {
                SendMessageW(hwnd_of(id), WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

/// Marks a window of this process with `tag`, so that another process can find it again with [`focus_tagged_window`]
/// (every window of Vixeeny has the same title).
pub fn tag_window(id: WindowId, tag: &str) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::SetPropW;
    let wide = utf16z(tag);
    // SAFETY: `wide` is NUL-terminated and outlives the call; the property holds no pointer (a non-null marker value),
    // so nothing must be freed when the window goes away.
    unsafe {
        SetPropW(hwnd_of(id), windows::core::PCWSTR(wide.as_ptr()), Some(HANDLE(std::ptr::dangling_mut::<c_void>())))
    }
    .map_err(|e| os_err("SetPropW", e))
}

/// Lets another process (the app) take the foreground. Called by the daemon when a shortcut hands an action over: the
/// shortcut gave the daemon the right to, and the editor needs the keyboard as soon as it appears.
pub fn allow_foreground_handoff() {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: plain call; fails harmlessly when this process may not give the foreground away.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// Brings the top-level window marked with `tag` (see [`tag_window`]) to the front. `true` when there was one.
pub fn focus_tagged_window(tag: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetPropW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
    let wide = utf16z(tag);
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the enumeration.
    if unsafe { EnumWindows(Some(collect_window), LPARAM(&raw mut handles as isize)) }.is_err() {
        return false;
    }
    for handle in handles {
        // SAFETY: `wide` is NUL-terminated; the window may belong to another process, which these calls are allowed to
        // address.
        unsafe {
            if GetPropW(handle, windows::core::PCWSTR(wide.as_ptr())).is_invalid() {
                continue;
            }
            if IsIconic(handle).as_bool() {
                let _ = ShowWindow(handle, SW_RESTORE);
            }
            return SetForegroundWindow(handle).as_bool();
        }
    }
    false
}

/// Opens a file, folder or address with the program Windows associates with it.
fn windows_dir() -> std::path::PathBuf {
    use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
    let mut buf = [0u16; 260];
    // SAFETY: `buf` is a writable UTF-16 buffer of length 260.
    let len = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    if len > 0 && len <= buf.len() {
        std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]))
    } else {
        std::path::PathBuf::from(r"C:\Windows")
    }
}

pub fn open_path(path: &str) -> Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    if crate::elevation::rights() == crate::elevation::Rights::Elevated {
        // What it opens (a browser, a picture viewer) must not get the administrator's rights: the Explorer already
        // running, which does not have them, opens it.
        return std::process::Command::new(windows_dir().join("explorer.exe"))
            .arg(path)
            .spawn()
            .map(drop)
            .map_err(|e| PlatformError::Os(format!("cannot open {path}: {e}")));
    }
    let wide = utf16z(path);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL) };
    // Values above 32 mean success.
    if result.0 as usize > 32 { Ok(()) } else { Err(PlatformError::Os(format!("cannot open {path}"))) }
}

/// Opens the folder of `path` in the Explorer with the file selected, using the Shell item-ID API (no command-line
/// parsing or quoting).
pub fn reveal(path: &str) -> Result<()> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows::core::PCWSTR;
    let wide = utf16z(path);
    // SAFETY: `wide` is NUL-terminated; the PIDL returned by `ILCreateFromPathW` is freed via `ILFree` and COM is
    // uninitialized only when this call initialized it.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
        let res = if pidl.is_null() {
            Err(PlatformError::Os(format!("cannot show {path}")))
        } else {
            let r = SHOpenFolderAndSelectItems(pidl, None, 0)
                .map_err(|e| PlatformError::Os(format!("cannot show {path}: {e}")));
            ILFree(Some(pidl));
            r
        };
        if init.is_ok() {
            CoUninitialize();
        }
        res
    }
}

/// Returns `true` when `pid` is the sibling `vixeeny-app.exe` from this executable's install folder.
pub fn peer_is_our_app(pid: u32) -> bool {
    let Some(peer_path) = process_path(pid) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(expected) = exe.parent().map(|d| d.join("vixeeny-app.exe")) else {
        return false;
    };
    peer_path.eq_ignore_ascii_case(&expected.to_string_lossy())
}

/// The DXGI outputs of every graphics card: `(monitor, is HDR, peak nits, GDI device name)`. Reuses a thread-local
/// factory while `IsCurrent()` stays true (creating a fresh factory takes milliseconds on the capture hot path).
fn dxgi_outputs() -> Vec<(u64, bool, f32, [u16; 32])> {
    thread_local! {
        static FACTORY: std::cell::RefCell<Option<IDXGIFactory1>> = const { std::cell::RefCell::new(None) };
    }
    let mut found = Vec::new();
    // SAFETY: plain DXGI enumeration; every interface is reference counted by the bindings.
    unsafe {
        let factory = FACTORY.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some(existing) = slot.as_ref()
                && existing.IsCurrent().as_bool()
            {
                return Some(existing.clone());
            }
            let fresh = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
            *slot = Some(fresh.clone());
            Some(fresh)
        });
        let Some(factory) = factory else {
            return found;
        };
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                if let Ok(desc) = output.cast::<IDXGIOutput6>().and_then(|o| o.GetDesc1()) {
                    let hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    found.push((desc.Monitor.0 as usize as u64, hdr, desc.MaxLuminance, desc.DeviceName));
                }
            }
        }
    }
    found
}

/// Active display configuration paths, queried once per monitor enumeration instead of once per HDR monitor.
fn query_display_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    // SAFETY: buffers are sized by `GetDisplayConfigBufferSizes`.
    unsafe {
        let (mut paths_len, mut modes_len) = (0u32, 0u32);
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len).ok().ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_len,
            paths.as_mut_ptr(),
            &mut modes_len,
            modes.as_mut_ptr(),
            None,
        )
        .ok()
        .ok()?;
        paths.truncate(paths_len as usize);
        Some(paths)
    }
}

/// The HDR parameters of `monitor` among `outputs`, `None` when it shows SDR.
fn hdr_of(
    outputs: &[(u64, bool, f32, [u16; 32])],
    paths: Option<&[DISPLAYCONFIG_PATH_INFO]>,
    monitor: MonitorId,
) -> Option<HdrInfo> {
    let (_, hdr, peak, name) = outputs.iter().find(|(m, ..)| *m == monitor.0)?;
    hdr.then(|| HdrInfo {
        sdr_white_nits: paths.and_then(|p| sdr_white_nits(p, name)).unwrap_or(80.0),
        peak_nits: if *peak > 0.0 { *peak } else { 1000.0 },
    })
}

/// SDR white level of the display whose GDI name is `gdi_name`, in nits.
fn sdr_white_nits(paths: &[DISPLAYCONFIG_PATH_INFO], gdi_name: &[u16; 32]) -> Option<f32> {
    // SAFETY: the request structs have their header size and type set before each call.
    unsafe {
        for path in paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&raw mut source.header) != 0 || source.viewGdiDeviceName != *gdi_name {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&raw mut white.header) == 0 && white.SDRWhiteLevel != 0 {
                // 1000 means 80 nits.
                return Some(white.SDRWhiteLevel as f32 / 1000.0 * 80.0);
            }
        }
        None
    }
}

/// HDR parameters of `monitor`, or `None` when it shows SDR (or they cannot be read, in which case capturing as SDR is
/// the safe choice).
pub fn hdr_info(monitor: MonitorId) -> Option<HdrInfo> {
    let outputs = dxgi_outputs();
    let paths = outputs.iter().any(|(_, hdr, ..)| *hdr).then(query_display_paths).flatten();
    hdr_of(&outputs, paths.as_deref(), monitor)
}

/// `ProductName` and `FileDescription` from the executable's version resource. Missing or unreadable resources give
/// empty fields, never an error.
pub fn exe_metadata(path: &str) -> crate::ExeMetadata {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows::core::PCWSTR;

    let wide = utf16z(path);
    let mut handle = 0u32;
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), Some(&raw mut handle)) };
    if size == 0 {
        return crate::ExeMetadata::default();
    }
    // Allocate as `u16` so the buffer is 2-byte aligned for the UTF-16 slices returned by `VerQueryValueW`.
    let mut block = vec![0u16; (size as usize).div_ceil(2)];
    // SAFETY: `block` is at least `size` bytes long, as `GetFileVersionInfoW` requires.
    if unsafe { GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, block.as_mut_ptr().cast()) }.is_err() {
        return crate::ExeMetadata::default();
    }

    let query = |sub: &str| -> Option<(*const c_void, u32)> {
        let sub = utf16z(sub);
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `block` holds a valid version resource; the out-pointers are valid and the returned pointer points
        // into `block`, which outlives every use below.
        let ok = unsafe { VerQueryValueW(block.as_ptr().cast(), PCWSTR(sub.as_ptr()), &raw mut ptr, &raw mut len) };
        (ok.as_bool() && !ptr.is_null() && len > 0).then_some((ptr.cast_const(), len))
    };
    // Language/code page pairs; English (US) Unicode as a last resort.
    let mut langs: Vec<String> = Vec::new();
    if let Some((ptr, len)) = query("\\VarFileInfo\\Translation") {
        // SAFETY: the translation table is `len` bytes of (u16 language, u16 code page) pairs.
        let words = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize / 2) };
        langs.extend(words.as_chunks::<2>().0.iter().map(|w| format!("{:04x}{:04x}", w[0], w[1])));
    }
    langs.push("040904b0".to_owned());

    let string = |name: &str| -> Option<String> {
        langs.iter().find_map(|lang| {
            let (ptr, len) = query(&format!("\\StringFileInfo\\{lang}\\{name}"))?;
            // SAFETY: a string value is `len` UTF-16 units including the terminating NUL.
            let units = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize) };
            // Some files give a length that runs past the NUL, into the next entry: the text ends at the first NUL.
            let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..end]);
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        })
    };
    crate::ExeMetadata { product_name: string("ProductName"), file_description: string("FileDescription") }
}

/// The graphics adapters, in DXGI order, each card once.
pub fn gpu_adapters() -> Result<Vec<crate::GpuInfo>> {
    use windows::core::Interface;
    // SAFETY: plain DXGI enumeration; every interface is released when dropped.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| PlatformError::Os(format!("DXGI factory: {e}")))?;
        let mut out = Vec::new();
        let mut seen = Vec::new();
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if !crate::machine::first_sight(&mut seen, &desc) {
                continue;
            }
            let len = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let driver =
                adapter.CheckInterfaceSupport(&IDXGIDevice::IID).map(crate::format_driver_version).unwrap_or_default();
            out.push(crate::GpuInfo {
                name: String::from_utf16_lossy(&desc.Description[..len]),
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                driver_version: driver,
                software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            });
        }
        Ok(out)
    }
}

/// Lets a GUI-subsystem process print to the terminal that started it (command-line modes such as `--probe-report`). A
/// no-op when it was not started from a console.
pub fn attach_console() {
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    use windows::core::w;
    // SAFETY: console attachment and handle replacement have no memory-safety preconditions; the handle opened here is
    // intentionally kept for the life of the process.
    unsafe {
        // Output redirected to a file or a pipe (`> report.txt`) stays there.
        let missing = |which: STD_HANDLE| !GetStdHandle(which).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        let (out_missing, err_missing) = (missing(STD_OUTPUT_HANDLE), missing(STD_ERROR_HANDLE));
        if !out_missing && !err_missing {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        if let Ok(out) = CreateFileW(
            w!("CONOUT$"),
            GENERIC_WRITE.0,
            FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            if out_missing {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, out);
            }
            if err_missing {
                let _ = SetStdHandle(STD_ERROR_HANDLE, out);
            }
        }
    }
}

/// Has this process give way to everything else: efficient cores and lower clocks (EcoQoS), and the lowest processor,
/// disk and memory priorities. For work nobody waits for (the update check), so a game never feels it.
pub fn run_in_background() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
        SetPriorityClass, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: the pseudo handle of this process; `state` outlives the call and has the size given.
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
    }
}

/// Nanoseconds on the performance counter: the clock of WGC's `SystemRelativeTime`.
pub fn monotonic_ns() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut counter, mut frequency) = (0i64, 0i64);
    // SAFETY: both out-pointers are valid; these calls cannot fail on Windows XP and later.
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    let frequency = i128::from(frequency.max(1));
    (i128::from(counter) * 1_000_000_000 / frequency) as i64
}

/// The icon of an executable, `size` pixels square, as RGBA rows (straight alpha). `None` when the file has no icon or
/// cannot be read.
pub fn exe_icon(path: &str, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
        ReleaseDC,
    };
    use windows::Win32::UI::Shell::SHDefExtractIconW;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    let wide = utf16z(path);
    let mut icon = HICON::default();
    // SAFETY: `wide` is a NUL-terminated path; the icon handle is destroyed below.
    unsafe { SHDefExtractIconW(windows::core::PCWSTR(wide.as_ptr()), 0, 0, Some(&raw mut icon), None, size) }
        .ok()
        .ok()?;
    if icon.is_invalid() {
        return None;
    }
    let mut info = ICONINFO::default();
    // SAFETY: a live icon; its bitmaps are deleted below.
    let got = unsafe { GetIconInfo(icon, &raw mut info) };
    // SAFETY: the icon is ours and no longer used after this.
    let _ = unsafe { DestroyIcon(icon) };
    got.ok()?;
    let color = info.hbmColor;
    let pixels = (|| {
        if color.is_invalid() {
            return None; // a monochrome icon: not worth showing
        }
        let mut bitmap = BITMAP::default();
        // SAFETY: reads the size of a live bitmap into a buffer of the right size.
        let n = unsafe { GetObjectW(color.into(), size_of::<BITMAP>() as i32, Some((&raw mut bitmap).cast())) };
        if n == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            return None;
        }
        let (w, h) = (bitmap.bmWidth as u32, bitmap.bmHeight as u32);
        if w > 1024 || h > 1024 {
            return None;
        }
        let byte_len = usize::try_from(w).ok()?.checked_mul(usize::try_from(h).ok()?)?.checked_mul(4)?;
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; byte_len];
        // SAFETY: the screen DC is released; the buffer holds `h` rows of `w` 32-bit pixels.
        let rows = unsafe {
            let dc = GetDC(None);
            let rows = GetDIBits(dc, color, 0, h, Some(bgra.as_mut_ptr().cast()), &raw mut header, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            rows
        };
        if rows != h as i32 {
            return None;
        }
        // Old icons have no alpha: their mask says what is transparent; shown opaque instead.
        let opaque = bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        for p in bgra.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            if opaque {
                p[3] = 255;
            }
        }
        Some((w, h, bgra))
    })();
    // SAFETY: the bitmaps GetIconInfo created are ours to delete.
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
    }
    pixels
}

/// `text` as a NUL-terminated UTF-16 string, for the `W` functions.
fn utf16z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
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

    /// A window that is gone does not show; the one in front does.
    #[test]
    fn a_window_shows_while_it_is_there() {
        assert!(!super::window_shown(crate::WindowId(0x7fff_fff0)));
        if let Ok(Some(front)) = super::foreground_window() {
            assert!(super::window_shown(front.id), "{}", front.title);
        }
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
        let blocked = std::thread::spawn(move || super::acquire_lock(&name2, Duration::from_millis(50)).is_some())
            .join()
            .unwrap();
        assert!(!blocked, "second thread must time out while held");
        drop(guard);
        let acquired =
            std::thread::spawn(move || super::acquire_lock(&name, Duration::from_secs(1)).is_some()).join().unwrap();
        assert!(acquired, "lock is available once dropped");
    }
}
