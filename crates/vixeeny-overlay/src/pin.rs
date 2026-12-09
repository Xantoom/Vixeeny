// SPDX-License-Identifier: GPL-3.0-or-later
//! A capture pinned over the other windows: a borderless window that shows the picture until it is closed. Dragged
//! anywhere to move it; the wheel zooms it about the pointer; hovering reveals a close button placed around the pin
//! (right, above, left, below, or inside as a fallback); a double click or Escape closes it; a right click offers to
//! copy it or close it.

use std::cell::Cell;
use std::rc::Rc;

use vixeeny_editor::RgbaImage;
use vixeeny_platform::PhysicalRect;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, HTCAPTION, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    WM_ACTIVATE, WM_CLOSE, WM_CONTEXTMENU, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SETCURSOR, WM_SYSKEYDOWN,
    WM_WINDOWPOSCHANGED,
};
use windows::core::Result;

use crate::gfx::{Gfx, rect};
use crate::popup::{self, Popup, WM_MOUSELEAVE};
use crate::theme::{Look, Rgba, Theme};
use crate::window::{Capture, Focus, Pointer};

/// The zooms the wheel steps through, in percent.
const ZOOMS: [u32; 12] = [10, 25, 33, 50, 67, 75, 100, 125, 150, 200, 300, 400];

/// The zoom one wheel notch from `zoom`, up or down; it stays at the ends.
pub fn next_zoom(zoom: u32, up: bool) -> u32 {
    if up {
        ZOOMS.into_iter().find(|z| *z > zoom).unwrap_or(zoom)
    } else {
        ZOOMS.into_iter().rev().find(|z| *z < zoom).unwrap_or(zoom)
    }
}

/// Where a `size` picture shown at `zoom` % goes, its point under `pointer` staying there, from `from` (the window at
/// `old` %). Never smaller than one pixel.
pub fn zoomed(from: PhysicalRect, old: u32, zoom: u32, size: (u32, u32), pointer: (i32, i32)) -> PhysicalRect {
    let side = |n: u32| ((u64::from(n) * u64::from(zoom) + 50) / 100).max(1) as u32;
    let (w, h) = (side(size.0), side(size.1));
    let ratio = f64::from(zoom) / f64::from(old.max(1));
    let keep = |p: i32, start: i32| p - (f64::from(p - start) * ratio).round() as i32;
    PhysicalRect::new(keep(pointer.0, from.x), keep(pointer.1, from.y), w, h)
}

/// Chooses where the `outer`×`outer` close-button popup goes around `pin` so it stays fully inside the monitor holding
/// `pin` without covering the picture: right of top-right → above top-right → left of top-left → below bottom-right →
/// inside top-right as a fallback. The popup sits flush against `pin` (transparent padding inside gives the visual gap
/// with zero dead zone when moving the pointer from the pin to the button).
pub fn place_close_button(pin: PhysicalRect, monitors: &[PhysicalRect], outer: u32) -> PhysicalRect {
    let s = outer as i32;
    let pr = pin.x + pin.width as i32;
    let pb = pin.y + pin.height as i32;
    let cx = pin.x + pin.width as i32 / 2;
    let cy = pin.y + pin.height as i32 / 2;
    let screen = monitors
        .iter()
        .copied()
        .find(|m| cx >= m.x && cx < m.x + m.width as i32 && cy >= m.y && cy < m.y + m.height as i32)
        .or_else(|| monitors.first().copied());
    let fits = |x: i32, y: i32| match screen {
        Some(m) => x >= m.x && y >= m.y && x + s <= m.x + m.width as i32 && y + s <= m.y + m.height as i32,
        None => true,
    };
    let candidates = [
        (pr, pin.y),         // right of top-right corner
        (pr - s, pin.y - s), // above top-right corner
        (pin.x - s, pin.y),  // left of top-left corner
        (pr - s, pb),        // below bottom-right corner
    ];
    for (x, y) in candidates {
        if fits(x, y) {
            return PhysicalRect::new(x, y, outer, outer);
        }
    }
    // Fallback when the pin fills the monitor: inside the top-right corner.
    PhysicalRect::new((pr - s).max(pin.x), pin.y, outer, outer)
}

/// The hairline around the picture, so it is not taken for the screen under it.
const BORDER: Rgba = Rgba::hex(0x80_80_80, 0xC0);

/// What the right click offers, in the user's language.
pub struct Menu {
    pub copy: String,
    pub close: String,
}

fn current_rect(hwnd: windows::Win32::Foundation::HWND) -> Option<PhysicalRect> {
    let mut r = RECT::default();
    // SAFETY: valid out-pointer on a live window.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(PhysicalRect::new(r.left, r.top, (r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32))
}

fn cursor_in(hwnd: windows::Win32::Foundation::HWND) -> bool {
    let mut pt = POINT::default();
    let mut r = RECT::default();
    // SAFETY: plain queries on a live window.
    unsafe {
        GetCursorPos(&mut pt).is_ok()
            && GetWindowRect(hwnd, &mut r).is_ok()
            && pt.x >= r.left
            && pt.x < r.right
            && pt.y >= r.top
            && pt.y < r.bottom
    }
}

fn track_nc_leave(hwnd: windows::Win32::Foundation::HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_NONCLIENT | TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: valid struct pointing at our live window.
    let _ = unsafe { TrackMouseEvent(&mut tme) };
}

/// Draws the floating close button into its reusable transparent surface (`outer`×`outer`).
fn draw_close_button(
    gfx: &Gfx,
    surface: &windows::Win32::Graphics::DirectComposition::IDCompositionSurface,
    outer: u32,
    u: f32,
    dark: bool,
    hover: bool,
    pressed: bool,
) -> Result<()> {
    let t = Theme::new(Look::new(dark, None, false));
    let pad = (6.0 * u).round();
    let btn = (outer as f32 - 2.0 * pad).max(12.0);
    let r = rect(pad, pad, btn, btn);
    let radius = (btn * 0.5).min(8.0 * u);
    let bg = if pressed {
        Rgba::hex(0xa8_24_18, 255)
    } else if hover {
        Rgba::hex(0xc4_2b_1c, 255)
    } else {
        t.flyout.with_alpha(0.92)
    };
    let fg = if hover || pressed { Rgba::hex(0xff_ff_ff, 255) } else { t.text };
    gfx.draw(surface, outer, outer, |c| {
        c.fill_round(r, radius, bg)?;
        if !hover && !pressed {
            c.stroke_round(r, radius, 1.0, t.stroke_strong)?;
        }
        let isz = (12.0 * u).round();
        c.icon(crate::icons::DISMISS, pad + (btn - isz) * 0.5, pad + (btn - isz) * 0.5, isz, fg)
    })?;
    // SAFETY: live DirectComposition device.
    unsafe { gfx.dcomp.Commit() }
}

/// Shows `img` pinned with its top left corner at `at` (physical pixels) and runs until it is closed. `copy` puts the
/// picture on the clipboard. `dark`: the menu's and close button's theme.
pub fn run(img: &RgbaImage, at: (i32, i32), menu: &Menu, dark: bool, copy: impl Fn() + 'static) -> Result<()> {
    let gfx = Gfx::shared()?;
    let size = (img.width.max(1), img.height.max(1));
    let geometry = PhysicalRect::new(at.0, at.1, size.0, size.1);
    let popup = Rc::new(Popup::new(&gfx, geometry, Focus::Take, Capture::Own)?);
    let bitmap = gfx.bitmap(img, (0, 0, size.0, size.1))?;
    let draw = {
        let (gfx, root) = (gfx.clone(), popup.root.clone());
        move |w: u32, h: u32| -> Result<()> {
            let surface = gfx.opaque_surface(w, h)?;
            gfx.draw(&surface, w, h, |c| {
                let r = rect(0.0, 0.0, w as f32, h as f32);
                c.picture(&bitmap, r)?;
                c.stroke_round(r, 0.0, 1.0, BORDER)
            })?;
            // SAFETY: plain calls on the popup's own visual and device.
            unsafe {
                root.SetContent(&surface)?;
                gfx.dcomp.Commit()
            }
        }
    };
    draw(size.0, size.1)?;

    // Floating close button placed around the pin on hover (zero polling, zero dead zone across the gap).
    // SAFETY: plain DPI query on our live window.
    let dpi = unsafe { GetDpiForWindow(popup.hwnd) }.max(96);
    let u = dpi as f32 / 96.0;
    let outer = (40.0 * u).round() as u32;
    let monitors: Vec<PhysicalRect> =
        vixeeny_platform::monitors().unwrap_or_default().into_iter().map(|m| m.rect).collect();
    let initial_btn = place_close_button(geometry, &monitors, outer);
    let close_btn = Rc::new(Popup::new(&gfx, initial_btn, Focus::Never, Capture::Own)?);
    let close_surface = gfx.surface(outer, outer)?;
    // SAFETY: live visual and surface of this device.
    unsafe { close_btn.root.SetContent(&close_surface)? };
    let _ = draw_close_button(&gfx, &close_surface, outer, u, dark, false, false);

    let open = Rc::new(Cell::new(true));
    let btn_shown = Rc::new(Cell::new(false));
    let btn_hover = Rc::new(Cell::new(false));
    let btn_pressed = Rc::new(Cell::new(false));
    let place = Rc::new(Cell::new((geometry, 100u32)));
    let items = [menu.copy.clone(), menu.close.clone()];

    // Close button message handler.
    {
        let (pin_ref, btn_ref, gfx_ref) = (Rc::downgrade(&popup), Rc::downgrade(&close_btn), gfx.clone());
        let (open, btn_shown, btn_hover, btn_pressed) =
            (open.clone(), btn_shown.clone(), btn_hover.clone(), btn_pressed.clone());
        close_btn.on_message(move |msg, _, _| {
            let btn = btn_ref.upgrade()?;
            match msg {
                WM_SETCURSOR => {
                    popup::set_pointer(Pointer::Hand);
                    Some(LRESULT(1))
                }
                WM_MOUSEMOVE => {
                    btn.track_leave();
                    if !btn_hover.replace(true) {
                        let _ = draw_close_button(&gfx_ref, &close_surface, outer, u, dark, true, btn_pressed.get());
                    }
                    Some(LRESULT(0))
                }
                WM_MOUSELEAVE => {
                    btn_hover.set(false);
                    btn_pressed.set(false);
                    let _ = draw_close_button(&gfx_ref, &close_surface, outer, u, dark, false, false);
                    let on_pin = pin_ref.upgrade().is_some_and(|p| cursor_in(p.hwnd));
                    if !on_pin && btn_shown.replace(false) {
                        btn.withdraw();
                    }
                    Some(LRESULT(0))
                }
                WM_LBUTTONDOWN => {
                    btn_pressed.set(true);
                    let _ = draw_close_button(&gfx_ref, &close_surface, outer, u, dark, true, true);
                    Some(LRESULT(0))
                }
                WM_LBUTTONUP => {
                    let was = btn_pressed.replace(false);
                    if was {
                        open.set(false);
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            }
        });
    }

    // Main pin window message handler.
    {
        let (popup_ref, btn_ref, gfx_ref) = (Rc::downgrade(&popup), Rc::downgrade(&close_btn), gfx.clone());
        let (open, place, btn_shown) = (open.clone(), place.clone(), btn_shown.clone());
        popup.on_message(move |msg, wparam: WPARAM, lparam: LPARAM| {
            let close = || {
                open.set(false);
                Some(LRESULT(0))
            };
            let sync_btn = |pin_rect: PhysicalRect| {
                if let Some(btn) = btn_ref.upgrade() {
                    let target = place_close_button(pin_rect, &monitors, outer);
                    btn.place(target);
                    // Keep the close button above the pin in topmost Z-order (matters for the inside-corner fallback).
                    // SAFETY: plain Z-order raise on our live topmost popup without stealing focus.
                    unsafe {
                        let _ = SetWindowPos(
                            btn.hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
            };
            match msg {
                // Dragged anywhere: Windows moves it as by a title bar.
                WM_NCHITTEST => Some(LRESULT(HTCAPTION as isize)),
                WM_SETCURSOR => {
                    popup::set_pointer(Pointer::Arrow);
                    Some(LRESULT(1))
                }
                WM_NCMOUSEMOVE => {
                    let popup = popup_ref.upgrade()?;
                    track_nc_leave(popup.hwnd);
                    let was_shown = btn_shown.replace(true);
                    if let Some(r) = current_rect(popup.hwnd) {
                        let (prev_r, z) = place.get();
                        if r != prev_r || !was_shown {
                            place.set((r, z));
                            sync_btn(r);
                        }
                    }
                    if !was_shown && let Some(btn) = btn_ref.upgrade() {
                        let _ = btn.show(&gfx_ref);
                    }
                    Some(LRESULT(0))
                }
                WM_NCMOUSELEAVE => {
                    let on_btn = btn_ref.upgrade().is_some_and(|b| cursor_in(b.hwnd));
                    if !on_btn
                        && btn_shown.replace(false)
                        && let Some(btn) = btn_ref.upgrade()
                    {
                        btn.withdraw();
                    }
                    Some(LRESULT(0))
                }
                WM_ACTIVATE => {
                    if (wparam.0 & 0xffff) != 0
                        && btn_shown.get()
                        && let Some(btn) = btn_ref.upgrade()
                    {
                        // SAFETY: keep the close button above the focused pin in topmost Z-order.
                        unsafe {
                            let _ = SetWindowPos(
                                btn.hwnd,
                                Some(HWND_TOPMOST),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                    None
                }
                WM_WINDOWPOSCHANGED => {
                    if let Some(popup) = popup_ref.upgrade()
                        && let Some(r) = current_rect(popup.hwnd)
                    {
                        let (_, z) = place.get();
                        place.set((r, z));
                        if btn_shown.get() {
                            sync_btn(r);
                        }
                    }
                    None
                }
                WM_NCLBUTTONDBLCLK | WM_CLOSE => close(),
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    // SAFETY: plain call.
                    let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                    match wparam.0 as u16 {
                        k if k == VK_ESCAPE.0 => close(),
                        k if ctrl && k == u16::from(b'C') => {
                            copy();
                            Some(LRESULT(0))
                        }
                        _ => None,
                    }
                }
                WM_CONTEXTMENU => {
                    let popup = popup_ref.upgrade()?;
                    match popup::context_menu(popup.hwnd, &items, dark) {
                        Some(0) => copy(),
                        Some(1) => {
                            open.set(false);
                        }
                        _ => {}
                    }
                    Some(LRESULT(0))
                }
                WM_MOUSEWHEEL => {
                    let popup = popup_ref.upgrade()?;
                    let up = (wparam.0 >> 16) as u16 as i16 > 0;
                    let (from, old) = place.get();
                    // The wheel's point is in screen coordinates.
                    let pointer = (i32::from(lparam.0 as u16 as i16), i32::from((lparam.0 >> 16) as u16 as i16));
                    let zoom = next_zoom(old, up);
                    if zoom != old {
                        let to = zoomed(from, old, zoom, size, pointer);
                        if draw(to.width, to.height).is_ok() {
                            popup.place(to);
                            place.set((to, zoom));
                            if btn_shown.get() {
                                sync_btn(to);
                            }
                        }
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            }
        });
    }
    popup.show(&gfx)?;
    popup::pump_while(|| open.get());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_steps_through_the_zooms_and_stops_at_the_ends() {
        assert_eq!(next_zoom(100, true), 125);
        assert_eq!(next_zoom(100, false), 75);
        assert_eq!(next_zoom(400, true), 400);
        assert_eq!(next_zoom(10, false), 10);
        // A zoom between two steps goes to the next one.
        assert_eq!(next_zoom(110, true), 125);
        assert_eq!(next_zoom(110, false), 100);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        let at = PhysicalRect::new(100, 100, 400, 200);
        // From 100 % to 200 % about (300, 200): the picture's point (200, 100) stays there.
        let to = zoomed(at, 100, 200, (400, 200), (300, 200));
        assert_eq!(to, PhysicalRect::new(-100, 0, 800, 400));
        // Back to 100 %: where it was.
        assert_eq!(zoomed(to, 200, 100, (400, 200), (300, 200)), at);
        // Never empty.
        assert_eq!(zoomed(at, 100, 10, (4, 4), (100, 100)).width, 1);
    }

    #[test]
    fn close_button_places_around_pin_and_stays_inside_monitor() {
        let mon = [PhysicalRect::new(0, 0, 1920, 1080)];
        // Room on the right -> right of top-right corner.
        let p1 = place_close_button(PhysicalRect::new(100, 100, 300, 200), &mon, 40);
        assert_eq!(p1, PhysicalRect::new(400, 100, 40, 40));
        // Flush with right edge -> above top-right corner.
        let p2 = place_close_button(PhysicalRect::new(1620, 100, 300, 200), &mon, 40);
        assert_eq!(p2, PhysicalRect::new(1880, 60, 40, 40));
        // Flush with right and top edges -> left of top-left corner.
        let p3 = place_close_button(PhysicalRect::new(1620, 0, 300, 200), &mon, 40);
        assert_eq!(p3, PhysicalRect::new(1580, 0, 40, 40));
        // Full width at top -> below bottom-right corner.
        let p4 = place_close_button(PhysicalRect::new(0, 0, 1920, 200), &mon, 40);
        assert_eq!(p4, PhysicalRect::new(1880, 200, 40, 40));
        // Full screen -> fallback inside top-right corner.
        let p5 = place_close_button(PhysicalRect::new(0, 0, 1920, 1080), &mon, 40);
        assert_eq!(p5, PhysicalRect::new(1880, 0, 40, 40));
    }
}
