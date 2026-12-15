// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Direct2D + DirectComposition control window for scrolling capture (live preview + Finish / Cancel).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use vixeeny_platform::PhysicalRect;
use windows::Win32::Foundation::{LRESULT, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, MINMAXINFO, PostQuitMessage, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_ACTIVATE,
    WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR,
    WM_SIZE,
};
use windows::core::Result;

use crate::controls::{Box2, ButtonProps, ButtonStyle, ControlState, measure_button, paint_button, paint_card};
use crate::gfx::{Gfx, rect};
use crate::popup::{self, Mailbox, Popup, Sender, WM_MOUSELEAVE};
use crate::theme::{Look, Theme};
use crate::window::{Capture, Pointer};

/// Translated texts of the window.
#[derive(Debug, Clone, Default)]
pub struct ScrollTexts {
    pub title: String,
    pub intro: String,
    pub finish: String,
    pub cancel: String,
}

/// What the user decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollEvent {
    Finish,
    Cancel,
}

struct PreviewUpdate {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    status: String,
    caution: bool,
}

enum Mail {
    /// Latest preview waits in the shared slot (coalesced so stale frames never queue up on the UI thread).
    PreviewReady,
    Status {
        status: String,
        caution: bool,
    },
    Close,
}

/// Thread-safe handle for the capture worker thread.
#[derive(Clone)]
pub struct ScrollHandle {
    tx: Sender<Mail>,
    latest_preview: Arc<Mutex<Option<PreviewUpdate>>>,
}

impl ScrollHandle {
    pub fn show_preview(&self, width: u32, height: u32, rgba: Vec<u8>, status: String, caution: bool) {
        let should_notify = if let Ok(mut slot) = self.latest_preview.lock() {
            let was_empty = slot.is_none();
            *slot = Some(PreviewUpdate { width, height, rgba, status, caution });
            was_empty
        } else {
            false
        };
        if should_notify {
            self.tx.send(Mail::PreviewReady);
        }
    }

    pub fn show_status(&self, status: String, caution: bool) {
        self.tx.send(Mail::Status { status, caution });
    }

    pub fn close(&self) {
        self.tx.send(Mail::Close);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Cancel,
    Finish,
}

struct State {
    gfx: Rc<Gfx>,
    popup: Popup,
    surface: Option<IDCompositionSurface>,
    surface_size: (u32, u32),
    look: Look,
    mica_avail: bool,
    active: bool,
    scale: f32,
    texts: ScrollTexts,
    status: String,
    caution: bool,
    preview: Option<(ID2D1Bitmap1, u32, u32)>,
    hover: Option<Target>,
    pressed: Option<Target>,
    cancel_box: Box2,
    finish_box: Box2,
    done: bool,
    on_event: Option<Rc<dyn Fn(ScrollEvent)>>,
}

impl State {
    fn theme(&self) -> Theme {
        Theme::with_mica(self.look, self.mica_avail && self.active)
    }

    fn paint(&mut self) -> Result<()> {
        let (w, h) = self.popup.client_size();
        if w == 0 || h == 0 {
            return Ok(());
        }
        if self.surface_size != (w, h) || self.surface.is_none() {
            let s = self.gfx.surface(w, h)?;
            // SAFETY: live visual and surface of this device.
            unsafe { self.popup.root.SetContent(&s)? };
            self.surface = Some(s);
            self.surface_size = (w, h);
        }
        let u = self.scale;
        let t = self.theme();
        let pad = (16.0 * u).round();
        let gap = (12.0 * u).round();
        let (cw, bh) = measure_button(&self.gfx, u, &self.texts.cancel, false)?;
        let (fw, _) = measure_button(&self.gfx, u, &self.texts.finish, true)?;
        let btn_y = (h as f32 - pad - bh).max(pad);
        let cancel_box = Box2::new(pad, btn_y, cw, bh);
        let finish_box = Box2::new((w as f32 - pad - fw).max(cancel_box.x + cancel_box.w + 8.0 * u), btn_y, fw, bh);
        self.cancel_box = cancel_box;
        self.finish_box = finish_box;

        let status_w = (w as f32 - 2.0 * pad).max(40.0);
        let status_p = self.gfx.paragraph(&self.status, 12.0 * u, false, status_w)?;
        let status_y = (btn_y - gap - status_p.height).max(pad);
        let card_h = (status_y - gap - pad).max(40.0);
        let card_box = Box2::new(pad, pad, status_w, card_h);

        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let cancel_state = self.btn_state(Target::Cancel);
        let finish_state = self.btn_state(Target::Finish);
        let preview = self.preview.as_ref();
        let caution = self.caution;
        let cancel_label = &self.texts.cancel;
        let finish_label = &self.texts.finish;

        self.gfx.draw(surface, w, h, |c| {
            c.fill_rect(rect(0.0, 0.0, w as f32, h as f32), t.bg)?;
            paint_card(c, &t, u, card_box)?;
            if let Some((bmp, pw, ph)) = preview {
                let inner = card_box.inset(4.0 * u, 4.0 * u);
                if inner.w > 1.0 && inner.h > 1.0 && *pw > 0 && *ph > 0 {
                    let s = (inner.w / *pw as f32).min(inner.h / *ph as f32);
                    let dw = *pw as f32 * s;
                    let dh = *ph as f32 * s;
                    let dx = inner.x + (inner.w - dw) * 0.5;
                    let dy = inner.y + (inner.h - dh) * 0.5;
                    c.picture(bmp, rect(dx, dy, dw, dh))?;
                }
            }
            c.text_layout(&status_p.layout, pad, status_y, if caution { t.warning } else { t.text_2 })?;
            paint_button(
                c,
                &t,
                u,
                cancel_box,
                ButtonProps { label: cancel_label, icon: None, style: ButtonStyle::Normal, state: cancel_state },
            )?;
            paint_button(
                c,
                &t,
                u,
                finish_box,
                ButtonProps {
                    label: finish_label,
                    icon: Some(crate::icons::CHECKMARK),
                    style: ButtonStyle::Accent,
                    state: finish_state,
                },
            )?;
            Ok(())
        })?;
        // SAFETY: live DirectComposition device.
        unsafe { self.gfx.dcomp.Commit() }
    }

    fn btn_state(&self, target: Target) -> ControlState {
        if self.pressed == Some(target) {
            ControlState::Pressed
        } else if self.hover == Some(target) {
            ControlState::Hover
        } else {
            ControlState::Idle
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        if self.finish_box.contains(x, y) {
            Some(Target::Finish)
        } else if self.cancel_box.contains(x, y) {
            Some(Target::Cancel)
        } else {
            None
        }
    }

    fn emit(&mut self, ev: ScrollEvent) {
        if self.done {
            return;
        }
        self.done = true;
        if let Some(f) = self.on_event.clone() {
            f(ev);
        }
        // SAFETY: terminates this thread's modal message loop.
        unsafe { PostQuitMessage(0) };
    }
}

/// Native Direct2D / DirectComposition scrolling-capture control window.
pub struct ScrollPanel {
    state: Rc<RefCell<State>>,
    _mailbox: Mailbox,
    handle: ScrollHandle,
}

impl ScrollPanel {
    pub fn new(texts: &ScrollTexts, geometry: PhysicalRect, scale: f32, look: Look) -> Result<Self> {
        let gfx = Gfx::shared()?;
        let (popup, mica_avail) = Popup::new_titled(&gfx, geometry, &texts.title, true, Capture::Hidden, look)?;
        let state = Rc::new(RefCell::new(State {
            gfx,
            popup,
            surface: None,
            surface_size: (0, 0),
            look,
            mica_avail,
            active: true,
            scale: scale.max(1.0),
            texts: texts.clone(),
            status: texts.intro.clone(),
            caution: false,
            preview: None,
            hover: None,
            pressed: None,
            cancel_box: Box2::default(),
            finish_box: Box2::default(),
            done: false,
            on_event: None,
        }));
        let st = Rc::clone(&state);
        let latest_preview: Arc<Mutex<Option<PreviewUpdate>>> = Arc::new(Mutex::new(None));
        let preview_slot = Arc::clone(&latest_preview);
        let (mailbox, tx) = popup::mailbox::<Mail>(move |mail| {
            let mut s = st.borrow_mut();
            match mail {
                Mail::PreviewReady => {
                    let Some(PreviewUpdate { width, height, rgba, status, caution }) =
                        preview_slot.lock().ok().and_then(|mut g| g.take())
                    else {
                        return;
                    };
                    let reused = match &s.preview {
                        Some((bmp, pw, ph)) if *pw == width && *ph == height => {
                            Gfx::update_rgba(bmp, width, height, &rgba).is_ok()
                        }
                        _ => false,
                    };
                    if !reused && let Ok(bmp) = s.gfx.opaque_rgba_bitmap(width, height, &rgba) {
                        s.preview = Some((bmp, width, height));
                    }
                    s.status = status;
                    s.caution = caution;
                    let _ = s.paint();
                }
                Mail::Status { status, caution } => {
                    s.status = status;
                    s.caution = caution;
                    let _ = s.paint();
                }
                Mail::Close => {
                    s.done = true;
                    // SAFETY: closes the message loop.
                    unsafe { PostQuitMessage(0) };
                }
            }
        })?;
        Ok(Self { state, _mailbox: mailbox, handle: ScrollHandle { tx, latest_preview } })
    }

    pub fn handle(&self) -> ScrollHandle {
        self.handle.clone()
    }

    pub fn run(self, on_event: impl Fn(ScrollEvent) + 'static) -> Result<()> {
        {
            let mut s = self.state.borrow_mut();
            s.on_event = Some(Rc::new(on_event));
            // Weak: the window holds its handler, and the state the window; a strong one would keep both for ever.
            let st = Rc::downgrade(&self.state);
            s.popup.on_message(move |msg, wparam, lparam| {
                let st = st.upgrade()?;
                let Ok(mut s) = st.try_borrow_mut() else {
                    return None;
                };
                match msg {
                    WM_GETMINMAXINFO => {
                        let mmi = lparam.0 as *mut MINMAXINFO;
                        if !mmi.is_null() {
                            let u = s.scale;
                            // SAFETY: `lparam` is a valid `MINMAXINFO` pointer from Windows.
                            unsafe {
                                (*mmi).ptMinTrackSize.x = (360.0 * u).round() as i32;
                                (*mmi).ptMinTrackSize.y = (300.0 * u).round() as i32;
                            }
                        }
                        Some(LRESULT(0))
                    }
                    WM_DPICHANGED => {
                        let dpi = (wparam.0 & 0xffff) as f32;
                        if dpi >= 96.0 {
                            s.scale = dpi / 96.0;
                        }
                        let suggested = lparam.0 as *const RECT;
                        if !suggested.is_null() {
                            // SAFETY: `lparam` points to Windows' suggested DPI-scaled `RECT`.
                            unsafe {
                                let r = *suggested;
                                let _ = SetWindowPos(
                                    s.popup.hwnd,
                                    None,
                                    r.left,
                                    r.top,
                                    r.right - r.left,
                                    r.bottom - r.top,
                                    SWP_NOZORDER | SWP_NOACTIVATE,
                                );
                            }
                        }
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_SIZE => {
                        if wparam.0 == SIZE_MINIMIZED as usize {
                            return Some(LRESULT(0));
                        }
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_ACTIVATE => {
                        let active = (wparam.0 & 0xffff) != 0;
                        if s.active != active {
                            s.active = active;
                            let _ = s.paint();
                        }
                        None
                    }
                    WM_MOUSEMOVE => {
                        s.popup.track_leave();
                        let (x, y) = popup::point(lparam);
                        let hit = s.hit(x, y);
                        if s.hover != hit {
                            s.hover = hit;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_MOUSELEAVE => {
                        if s.hover.is_some() || s.pressed.is_some() {
                            s.hover = None;
                            s.pressed = None;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_SETCURSOR => {
                        if (lparam.0 & 0xffff) as u32 != HTCLIENT {
                            return None;
                        }
                        let p = if s.hover.is_some() { Pointer::Hand } else { Pointer::Arrow };
                        popup::set_pointer(p);
                        Some(LRESULT(1))
                    }
                    WM_LBUTTONDOWN => {
                        let (x, y) = popup::point(lparam);
                        s.pressed = s.hit(x, y);
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_LBUTTONUP => {
                        let (x, y) = popup::point(lparam);
                        let hit = s.hit(x, y);
                        let was = s.pressed.take();
                        let _ = s.paint();
                        if was.is_some() && was == hit {
                            match hit {
                                Some(Target::Finish) => s.emit(ScrollEvent::Finish),
                                Some(Target::Cancel) => s.emit(ScrollEvent::Cancel),
                                None => {}
                            }
                        }
                        Some(LRESULT(0))
                    }
                    WM_KEYDOWN => {
                        let vk = wparam.0 as u16;
                        if vk == VK_ESCAPE.0 {
                            s.emit(ScrollEvent::Cancel);
                            return Some(LRESULT(0));
                        }
                        if vk == VK_RETURN.0 {
                            s.emit(ScrollEvent::Finish);
                            return Some(LRESULT(0));
                        }
                        None
                    }
                    WM_CLOSE => {
                        s.emit(ScrollEvent::Cancel);
                        Some(LRESULT(0))
                    }
                    _ => None,
                }
            });
            s.paint()?;
        }
        let gfx = Rc::clone(&self.state.borrow().gfx);
        // Show outside `borrow_mut`: `ShowWindow` / `SetFocus` synchronously dispatch `WM_ACTIVATE` and `WM_SIZE`.
        self.state.borrow().popup.show(&gfx)?;
        popup::pump_while(|| true);
        // The window goes with the state, once the mailbox, the other holder, goes too (as `self` is dropped).
        Ok(())
    }

    #[cfg(test)]
    fn hwnd(&self) -> windows::Win32::Foundation::HWND {
        self.state.borrow().popup.hwnd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finished or cancelled, the panel is gone: it stayed on screen, topmost, until the app ended.
    #[test]
    fn the_panel_window_is_destroyed_once_it_ran() {
        let at = PhysicalRect { x: -32000, y: -32000, width: 400, height: 400 };
        let panel = ScrollPanel::new(&ScrollTexts::default(), at, 1.0, Look::default()).expect("the panel");
        let hwnd = panel.hwnd();
        panel.handle().close();
        panel.run(|_| {}).expect("the panel runs");
        // SAFETY: a plain query; a destroyed window answers false.
        assert!(!unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)) }.as_bool());
    }
}
