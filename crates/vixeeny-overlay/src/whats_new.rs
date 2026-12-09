// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Direct2D + DirectComposition "What's New" window shown after an update.

use std::cell::RefCell;
use std::rc::Rc;

use vixeeny_platform::PhysicalRect;
use windows::Win32::Foundation::{LRESULT, RECT};
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, MINMAXINFO, PostQuitMessage, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_ACTIVATE,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_SETCURSOR, WM_SIZE,
};
use windows::core::Result;

use crate::controls::{
    Box2, ButtonProps, ButtonStyle, ControlState, NoteLine, ScrollMetrics, measure_button, measure_notes, paint_button,
    paint_card, paint_notes, paint_scrollbar, paint_toggle, scrollbar_thumb,
};
use crate::gfx::{Gfx, rect};
use crate::popup::{self, Mailbox, Popup, Sender, WM_MOUSELEAVE};
use crate::theme::{Look, Theme};
use crate::window::{Capture, Pointer};

#[derive(Debug, Clone)]
pub struct WhatsNewTexts {
    pub title: String,
    pub heading: String,
    pub show_label: String,
    pub ok_label: String,
    pub message: String,
    pub notes: Vec<NoteLine>,
    pub show_again: bool,
}

enum Mail {
    Loaded { notes: Vec<NoteLine>, message: String },
}

#[derive(Clone)]
pub struct WhatsNewHandle {
    tx: Sender<Mail>,
}

impl WhatsNewHandle {
    pub fn set_notes(&self, notes: Vec<NoteLine>, message: String) {
        self.tx.send(Mail::Loaded { notes, message });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Toggle,
    Ok,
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
    texts: WhatsNewTexts,
    scroll_y: f32,
    max_scroll: f32,
    sb_track: Box2,
    sb_view_h: f32,
    sb_content_h: f32,
    sb_hover: bool,
    dragging_sb: Option<f32>,
    card_box: Box2,
    toggle_box: Box2,
    toggle_row: Box2,
    ok_box: Box2,
    hover: Option<Target>,
    pressed: Option<Target>,
    on_toggle: Option<Rc<dyn Fn(bool)>>,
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
        let pad = (24.0 * u).round();
        let gap = (16.0 * u).round();
        let content_w = (w as f32 - 2.0 * pad).max(100.0);

        let head_p = self.gfx.paragraph(&self.texts.heading, 18.0 * u, true, content_w)?;
        let head_h = head_p.height.max(28.0 * u);

        let (ok_w, ok_h) = measure_button(&self.gfx, u, &self.texts.ok_label, false)?;
        let footer_y = (h as f32 - pad - ok_h).max(pad + head_h + gap);
        let ok_box = Box2::new(w as f32 - pad - ok_w, footer_y, ok_w, ok_h);
        let tog_w = (40.0 * u).round();
        let tog_h = (20.0 * u).round();
        let toggle_box = Box2::new(pad, footer_y + (ok_h - tog_h) * 0.5, tog_w, tog_h);
        let toggle_row = Box2::new(pad, footer_y, (ok_box.x - pad - 12.0 * u).max(tog_w), ok_h);
        self.ok_box = ok_box;
        self.toggle_box = toggle_box;
        self.toggle_row = toggle_row;

        let card_y = pad + head_h + gap;
        let card_h = (footer_y - gap - card_y).max(60.0);
        let card_box = Box2::new(pad, card_y, content_w, card_h);
        self.card_box = card_box;

        let inner_pad = (20.0 * u).round();
        let text_w = (card_box.w - 2.0 * inner_pad - 8.0 * u).max(60.0);
        let msg_h = if self.texts.message.is_empty() {
            0.0
        } else {
            self.gfx.paragraph(&self.texts.message, 13.0 * u, false, text_w)?.height + 8.0 * u
        };
        let notes_h = measure_notes(&self.gfx, u, &self.texts.notes, text_w)?;
        let total_h = inner_pad * 2.0 + msg_h + notes_h;
        self.max_scroll = (total_h - card_box.h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);
        let sb_track = Box2::new(
            card_box.x + card_box.w - 12.0 * u,
            card_box.y + 6.0 * u,
            10.0 * u,
            (card_box.h - 12.0 * u).max(10.0),
        );
        self.sb_track = sb_track;
        self.sb_view_h = card_box.h;
        self.sb_content_h = total_h;

        let show_p = self.gfx.paragraph(
            &self.texts.show_label,
            13.0 * u,
            false,
            (ok_box.x - (toggle_box.x + toggle_box.w + 12.0 * u) - 12.0 * u).max(40.0),
        )?;
        let msg_p = if self.texts.message.is_empty() {
            None
        } else {
            Some(self.gfx.paragraph(&self.texts.message, 13.0 * u, false, text_w)?)
        };

        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let ok_state = self.state_of(Target::Ok);
        let tog_state = self.state_of(Target::Toggle);
        let scroll_y = self.scroll_y;
        let sb_hover = self.sb_hover || self.dragging_sb.is_some();
        let show_again = self.texts.show_again;
        let ok_label = &self.texts.ok_label;
        let notes = &self.texts.notes;

        self.gfx.draw(surface, w, h, |c| {
            c.fill_rect(rect(0.0, 0.0, w as f32, h as f32), t.bg)?;
            c.text_layout(&head_p.layout, pad, pad + (head_h - head_p.height) * 0.5, t.text)?;

            paint_card(c, &t, u, card_box)?;
            c.push_round_clip(card_box.inset(1.0, 1.0).d2d(), (7.0 * u).round())?;
            let mut y = card_box.y + inner_pad - scroll_y;
            let x = card_box.x + inner_pad;
            if let Some(mp) = &msg_p {
                c.text_layout(&mp.layout, x, y, t.text_2)?;
                y += mp.height + 8.0 * u;
            }
            paint_notes(c, &t, u, notes, x, y, text_w)?;
            c.pop_layer();
            paint_scrollbar(
                c,
                &t,
                u,
                sb_track,
                ScrollMetrics { scroll_y, view_h: card_box.h, content_h: total_h, hover: sb_hover },
            )?;

            paint_toggle(c, &t, u, toggle_box, show_again, tog_state)?;
            c.text_layout(
                &show_p.layout,
                toggle_box.x + toggle_box.w + 12.0 * u,
                footer_y + (ok_h - show_p.height) * 0.5,
                t.text,
            )?;
            paint_button(
                c,
                &t,
                u,
                ok_box,
                ButtonProps { label: ok_label, icon: None, style: ButtonStyle::Accent, state: ok_state },
            )?;
            Ok(())
        })?;
        // SAFETY: live DirectComposition device.
        unsafe { self.gfx.dcomp.Commit() }
    }

    fn state_of(&self, target: Target) -> ControlState {
        if self.pressed == Some(target) {
            ControlState::Pressed
        } else if self.hover == Some(target) {
            ControlState::Hover
        } else {
            ControlState::Idle
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        if self.ok_box.contains(x, y) {
            Some(Target::Ok)
        } else if self.toggle_row.contains(x, y) {
            Some(Target::Toggle)
        } else {
            None
        }
    }
}

pub struct WhatsNewPanel {
    state: Rc<RefCell<State>>,
    _mailbox: Mailbox,
    handle: WhatsNewHandle,
}

impl WhatsNewPanel {
    pub fn new(texts: WhatsNewTexts, geometry: PhysicalRect, scale: f32, look: Look) -> Result<Self> {
        let gfx = Gfx::shared()?;
        let (popup, mica_avail) = Popup::new_titled(&gfx, geometry, &texts.title, true, Capture::Shown, look)?;
        let state = Rc::new(RefCell::new(State {
            gfx,
            popup,
            surface: None,
            surface_size: (0, 0),
            look,
            mica_avail,
            active: true,
            scale: scale.max(1.0),
            texts,
            scroll_y: 0.0,
            max_scroll: 0.0,
            sb_track: Box2::default(),
            sb_view_h: 0.0,
            sb_content_h: 0.0,
            sb_hover: false,
            dragging_sb: None,
            card_box: Box2::default(),
            toggle_box: Box2::default(),
            toggle_row: Box2::default(),
            ok_box: Box2::default(),
            hover: None,
            pressed: None,
            on_toggle: None,
        }));
        let st = Rc::clone(&state);
        let (mailbox, tx) = popup::mailbox::<Mail>(move |mail| {
            let mut s = st.borrow_mut();
            match mail {
                Mail::Loaded { notes, message } => {
                    s.texts.notes = notes;
                    s.texts.message = message;
                    let _ = s.paint();
                }
            }
        })?;
        Ok(Self { state, _mailbox: mailbox, handle: WhatsNewHandle { tx } })
    }

    pub fn handle(&self) -> WhatsNewHandle {
        self.handle.clone()
    }

    pub fn run(self, on_toggle: impl Fn(bool) + 'static) -> Result<()> {
        {
            let mut s = self.state.borrow_mut();
            s.on_toggle = Some(Rc::new(on_toggle));
            let st = Rc::clone(&self.state);
            s.popup.on_message(move |msg, wparam, lparam| {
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
                                (*mmi).ptMinTrackSize.x = (440.0 * u).round() as i32;
                                (*mmi).ptMinTrackSize.y = (360.0 * u).round() as i32;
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
                    WM_MOUSEWHEEL => {
                        let delta = (wparam.0 >> 16) as u16 as i16 as f32;
                        let step = -delta / 120.0 * 48.0 * s.scale;
                        let next = (s.scroll_y + step).clamp(0.0, s.max_scroll);
                        if (next - s.scroll_y).abs() > 0.5 {
                            s.scroll_y = next;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_MOUSEMOVE => {
                        s.popup.track_leave();
                        let (x, y) = popup::point(lparam);
                        if let Some(grab) = s.dragging_sb {
                            if let Some((_, thumb_h)) =
                                scrollbar_thumb(s.scale, s.sb_track, s.sb_view_h, s.sb_content_h, s.scroll_y)
                            {
                                let usable = (s.sb_track.h - thumb_h).max(1.0);
                                let ratio = ((y - grab - s.sb_track.y) / usable).clamp(0.0, 1.0);
                                s.scroll_y = ratio * s.max_scroll;
                                let _ = s.paint();
                            }
                            return Some(LRESULT(0));
                        }
                        let hit = s.hit(x, y);
                        let sb_hov = s.max_scroll > 0.0 && s.sb_track.contains(x, y);
                        if s.hover != hit || s.sb_hover != sb_hov {
                            s.hover = hit;
                            s.sb_hover = sb_hov;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_MOUSELEAVE => {
                        if s.dragging_sb.is_none() && (s.hover.is_some() || s.pressed.is_some() || s.sb_hover) {
                            s.hover = None;
                            s.pressed = None;
                            s.sb_hover = false;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_CAPTURECHANGED => {
                        if s.dragging_sb.take().is_some() || s.pressed.take().is_some() {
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
                        if s.max_scroll > 0.0
                            && s.sb_track.contains(x, y)
                            && let Some((ty, thumb_h)) =
                                scrollbar_thumb(s.scale, s.sb_track, s.sb_view_h, s.sb_content_h, s.scroll_y)
                        {
                            if y >= ty && y <= ty + thumb_h {
                                s.dragging_sb = Some(y - ty);
                            } else {
                                let grab = thumb_h * 0.5;
                                s.dragging_sb = Some(grab);
                                let usable = (s.sb_track.h - thumb_h).max(1.0);
                                let ratio = ((y - grab - s.sb_track.y) / usable).clamp(0.0, 1.0);
                                s.scroll_y = ratio * s.max_scroll;
                            }
                            // SAFETY: live window of this thread; released on button up or capture change.
                            unsafe { SetCapture(s.popup.hwnd) };
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        s.pressed = s.hit(x, y);
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_LBUTTONUP => {
                        if s.dragging_sb.take().is_some() {
                            // SAFETY: balances `SetCapture` from `WM_LBUTTONDOWN`.
                            let _ = unsafe { ReleaseCapture() };
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        let (x, y) = popup::point(lparam);
                        let hit = s.hit(x, y);
                        let was = s.pressed.take();
                        if was.is_some() && was == hit {
                            match hit {
                                Some(Target::Toggle) => {
                                    s.texts.show_again = !s.texts.show_again;
                                    let on = s.texts.show_again;
                                    let _ = s.paint();
                                    if let Some(f) = s.on_toggle.clone() {
                                        f(on);
                                    }
                                }
                                Some(Target::Ok) => {
                                    // SAFETY: terminates this thread's message loop.
                                    unsafe { PostQuitMessage(0) };
                                }
                                None => {}
                            }
                        } else {
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_KEYDOWN => {
                        let vk = wparam.0 as u16;
                        if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 {
                            // SAFETY: closes the window.
                            unsafe { PostQuitMessage(0) };
                            return Some(LRESULT(0));
                        }
                        let page = (s.sb_view_h - 32.0 * s.scale).max(48.0 * s.scale);
                        let line = 48.0 * s.scale;
                        let next = match vk {
                            x if x == VK_UP.0 => Some((s.scroll_y - line).clamp(0.0, s.max_scroll)),
                            x if x == VK_DOWN.0 => Some((s.scroll_y + line).clamp(0.0, s.max_scroll)),
                            x if x == VK_PRIOR.0 => Some((s.scroll_y - page).clamp(0.0, s.max_scroll)),
                            x if x == VK_NEXT.0 => Some((s.scroll_y + page).clamp(0.0, s.max_scroll)),
                            x if x == VK_HOME.0 => Some(0.0),
                            x if x == VK_END.0 => Some(s.max_scroll),
                            _ => None,
                        };
                        if let Some(next) = next {
                            if (next - s.scroll_y).abs() > 0.5 {
                                s.scroll_y = next;
                                let _ = s.paint();
                            }
                            return Some(LRESULT(0));
                        }
                        None
                    }
                    WM_CLOSE => {
                        // SAFETY: closes the window.
                        unsafe { PostQuitMessage(0) };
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
        Ok(())
    }
}
