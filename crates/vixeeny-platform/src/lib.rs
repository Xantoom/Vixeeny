// SPDX-License-Identifier: GPL-3.0-or-later
//! What Vixeeny asks of Windows: monitors, DPI, windows, processes, the clipboard, the machine.
//!
//! All coordinates are **physical pixels** in the virtual desktop. Callers must have called [`ensure_dpi_aware`] first,
//! otherwise Windows hands out scaled (virtualised) values.

pub mod autostart;
pub mod clipboard;
pub mod crash;
pub mod d3d;
pub mod dialog;
pub mod elevation;
pub mod games;
mod geometry;
mod kept;
pub mod registry;
mod time;
pub use geometry::{PhysicalRect, virtual_bounds};
pub use kept::Kept;
pub use time::{local_time, os_version, utc_offset_minutes};

pub mod machine;
pub mod ocr;
pub mod own_windows;
mod windows_impl;
pub use windows_impl::{
    APP_ID, GameWindows, InstanceGuard, LockGuard, OutsideClicks, acquire_lock, allow_foreground_handoff,
    animations_enabled, attach_console, captured_as_seen, cursor_position, ensure_dpi_aware, exclude_from_capture,
    exe_icon, exe_metadata, focus_tagged_window, foreground_handle, foreground_window, game_page_in_front,
    give_print_screen, gpu_adapters, harden_dll_search, hdr_active, hdr_info, max_refresh_hz, mica, monitor_layout,
    monitors, monotonic_ns, on_click_outside, on_colour_change, on_dir_change, on_foreground_change, on_game_windows,
    on_process_exit, open_address, open_path, peer_is_our_app, print_screen_opens_snipping_tool, process_alive,
    process_ancestors, process_name, process_path, refresh_shell_icons, reveal, run_in_background, set_app_id,
    set_exe_icon, single_instance, style_window, system_accent, system_prefers_dark, tag_window, take_print_screen,
    top_level_windows, transparency_effects, user_locale, wait_for_composition, wait_process_exit, wallpaper,
    window_client_rect, window_document_rect, window_info, window_shown,
};

/// A graphics adapter as the OS reports it (the encoder probe derives its own view from it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub integrated: bool,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// `a.b.c.d`, as shown in the driver properties.
    pub driver_version: String,
    /// A software renderer (Microsoft Basic Render Driver / WARP).
    pub software: bool,
}

/// Decodes the 64-bit user-mode driver version DXGI reports (`a.b.c.d`, 16 bits each).
pub fn format_driver_version(raw: i64) -> String {
    let v = raw as u64;
    format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
}

/// What the desktop shows behind the windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wallpaper {
    /// The file of its picture.
    Picture(std::path::PathBuf),
    /// No picture: a plain colour, `[r, g, b]`.
    Colour([u8; 3]),
}

/// Version-resource strings of an executable, used to name captures after the application.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExeMetadata {
    pub product_name: Option<String>,
    pub file_description: Option<String>,
}

/// A monitor (its `HMONITOR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MonitorId(pub u64);

/// A window (its `HWND`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub id: MonitorId,
    /// Device name, e.g. `\\.\DISPLAY1`.
    pub name: String,
    /// Position and size in the virtual desktop, physical pixels.
    pub rect: PhysicalRect,
    /// The part of `rect` the taskbar and the docked bars leave free.
    pub work: PhysicalRect,
    pub primary: bool,
    /// Effective DPI (96 = 100 %).
    pub dpi: u32,
    /// `Some` while the monitor shows HDR content.
    pub hdr: Option<HdrInfo>,
}

impl MonitorInfo {
    pub fn scale_factor(&self) -> f64 {
        f64::from(self.dpi) / 96.0
    }
}

/// A monitor currently showing HDR content (Windows "Use HDR" on).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrInfo {
    /// Brightness of SDR white in nits (the "SDR content brightness" slider; 80 at its minimum).
    pub sdr_white_nits: f32,
    /// Peak brightness reported by the display, in nits.
    pub peak_nits: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: WindowId,
    pub title: String,
    /// Visible frame (without the invisible resize border on Windows 10/11).
    pub rect: PhysicalRect,
    pub pid: u32,
    /// Full path of the executable, when readable.
    pub exe_path: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("{0}")]
    Os(String),
}

pub type Result<T> = std::result::Result<T, PlatformError>;

/// The monitor containing `point`, or the closest one (like `MONITOR_DEFAULTTONEAREST`).
pub fn monitor_at(monitors: &[MonitorInfo], x: i32, y: i32) -> Option<&MonitorInfo> {
    monitors.iter().find(|m| m.rect.contains(x, y)).or_else(|| monitors.iter().min_by_key(|m| m.rect.distance2(x, y)))
}

/// The monitor holding most of `rect` (ties: first).
pub fn monitor_for_rect<'a>(monitors: &'a [MonitorInfo], rect: &PhysicalRect) -> Option<&'a MonitorInfo> {
    monitors
        .iter()
        // Of equals, `max_by_key` gives the last.
        .rev()
        .max_by_key(|m| m.rect.intersection(rect).map_or(0, |r| r.area()))
        .filter(|m| m.rect.intersection(rect).is_some())
        .or_else(|| monitors.first())
}

#[cfg(test)]
mod tests {
    #[test]
    fn driver_versions() {
        assert_eq!(super::format_driver_version((32i64 << 48) | (15 << 16) | 7283), "32.0.15.7283");
    }

    use super::*;

    fn mon(id: u64, x: i32, y: i32, w: u32, h: u32, dpi: u32) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: format!("DISPLAY{id}"),
            rect: PhysicalRect::new(x, y, w, h),
            work: PhysicalRect::new(x, y, w, h),
            primary: id == 1,
            dpi,
            hdr: None,
        }
    }

    /// 4K at 150 % left of a 1080p at 100 %.
    fn layout() -> Vec<MonitorInfo> {
        vec![mon(1, 0, 0, 3840, 2160, 144), mon(2, 3840, 0, 1920, 1080, 96)]
    }

    #[test]
    fn point_lookup() {
        let m = layout();
        assert_eq!(monitor_at(&m, 10, 10).unwrap().id, MonitorId(1));
        assert_eq!(monitor_at(&m, 4000, 500).unwrap().id, MonitorId(2));
        // Below the 1080p monitor but only 160 px right of the 4K one's edge: the 4K is nearer.
        assert_eq!(monitor_at(&m, 4000, 1500).unwrap().id, MonitorId(1));
        assert_eq!(monitor_at(&m, 5000, 1100).unwrap().id, MonitorId(2));
        assert!(monitor_at(&[], 0, 0).is_none());
    }

    #[test]
    fn rect_lookup_picks_largest_overlap() {
        let m = layout();
        let straddling = PhysicalRect::new(3600, 100, 600, 300); // 240 px left, 360 px right
        assert_eq!(monitor_for_rect(&m, &straddling).unwrap().id, MonitorId(2));
        let halves = PhysicalRect::new(3540, 100, 600, 300);
        assert_eq!(monitor_for_rect(&m, &halves).unwrap().id, MonitorId(1));
    }
}
