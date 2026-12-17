// SPDX-License-Identifier: GPL-3.0-or-later
//! The window of a problem report: what happened in the user's words, what the report holds, and its code once sent.

use std::cell::RefCell;
use std::rc::Rc;

use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_platform::PhysicalRect;
use vixeeny_platform::clipboard::{copy_text, read_text};
use windows::Win32::Foundation::LRESULT;
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, PostQuitMessage, SIZE_MINIMIZED, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DPICHANGED,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR, WM_SIZE,
};
use windows::core::Result;

use crate::controls::{Box2, ButtonProps, ButtonStyle, ControlState, measure_button, paint_button};
use crate::gfx::{Canvas, Gfx, Paragraph, rect};
use crate::popup::{self, Mailbox, Popup, Sender, WM_MOUSELEAVE, key_down};
use crate::text_edit::{Lines, TextEdit};
use crate::text_field::TextField;
use crate::theme::{Look, Theme};
use crate::window::{Capture, Pointer};

/// The size the window opens at and its smallest, in logical pixels.
pub const SIZE: (f32, f32) = (520.0, 560.0);
const MIN_SIZE: (f32, f32) = (460.0, 520.0);
/// The longest texts the reports take, in UTF-16 units.
const MAX_MESSAGE: usize = 4000;
const MAX_CONTACT: usize = 200;

/// What the report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    Problem,
    /// Vixeeny just crashed.
    Crash,
}

/// What the user wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub message: String,
    pub contact: String,
}

/// What the window asks for; each returns at once.
pub struct ReportActions {
    /// Shows the report itself.
    pub view: Box<dyn Fn()>,
    /// Opens the page on who gets the report and the user's rights over it.
    pub privacy: Box<dyn Fn()>,
    /// Sends it: the answer comes by [`ReportHandle::answer`].
    pub send: Box<dyn Fn(Written)>,
}

/// Tells the window how the sending went, from any thread.
#[derive(Clone)]
pub struct ReportHandle(Sender<Option<String>>);

impl ReportHandle {
    /// The report's code, or `None` when it could not be sent.
    pub fn answer(&self, code: Option<String>) {
        self.0.send(code);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Writing,
    Sending,
    Failed,
    Sent(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Privacy,
    Message,
    Contact,
    View,
    Cancel,
    Send,
    Copy,
    Close,
}

impl Phase {
    /// The parts the keyboard goes through, in order.
    fn parts(&self) -> &'static [Part] {
        match self {
            Self::Writing | Self::Failed => {
                &[Part::Message, Part::Contact, Part::View, Part::Cancel, Part::Send, Part::Privacy]
            }
            Self::Sending => &[Part::View, Part::Cancel, Part::Privacy],
            Self::Sent(_) => &[Part::Copy, Part::Close],
        }
    }
}

/// What the window shows, apart from the window itself.
struct Form {
    about: About,
    lang: Lang,
    phase: Phase,
    message: TextField,
    contact: TextField,
    buttons: Vec<(Part, Box2)>,
    focus: Part,
    /// The focus came by the keyboard: the button that has it shows it.
    by_key: bool,
    hover: Option<Part>,
    pressed: Option<Part>,
}

impl Form {
    fn new(about: About, lang: Lang) -> Self {
        Self {
            about,
            lang,
            phase: Phase::Writing,
            message: TextField::new(Lines::Many, MAX_MESSAGE),
            contact: TextField::new(Lines::One, MAX_CONTACT),
            buttons: Vec::new(),
            focus: Part::Message,
            by_key: false,
            hover: None,
            pressed: None,
        }
    }

    fn enter(&mut self, phase: Phase) {
        self.focus = match phase {
            Phase::Writing => Part::Message,
            Phase::Sending => Part::Cancel,
            Phase::Failed => Part::Send,
            Phase::Sent(_) => Part::Close,
        };
        (self.phase, self.hover, self.pressed) = (phase, None, None);
    }

    fn field(&mut self, part: Part) -> Option<&mut TextField> {
        match part {
            Part::Message => Some(&mut self.message),
            Part::Contact => Some(&mut self.contact),
            _ => None,
        }
    }

    fn written(&self) -> Written {
        let of = |edit: &TextEdit| edit.text().trim().to_owned();
        Written { message: of(&self.message.edit), contact: of(&self.contact.edit) }
    }

    /// The part under a point, among those in use.
    fn part_at(&self, x: f32, y: f32) -> Option<Part> {
        let fields = [(Part::Message, self.message.area), (Part::Contact, self.contact.area)];
        fields
            .iter()
            .chain(&self.buttons)
            .find(|(part, area)| area.contains(x, y) && self.phase.parts().contains(part))
            .map(|(part, _)| *part)
    }

    /// The next part for the keyboard, or the one before.
    fn step(&mut self, back: bool) {
        let parts = self.phase.parts();
        let at = parts.iter().position(|p| *p == self.focus).unwrap_or(0);
        self.focus = parts[(at + if back { parts.len() - 1 } else { 1 }) % parts.len()];
        self.by_key = true;
        if let Some(field) = self.field(self.focus) {
            field.edit.select_all();
        }
    }

    fn state_of(&self, part: Part) -> ControlState {
        if !self.phase.parts().contains(&part) {
            ControlState::Disabled
        } else if self.pressed == Some(part) {
            ControlState::Pressed
        } else if self.hover == Some(part) {
            ControlState::Hover
        } else {
            ControlState::Idle
        }
    }

    fn button(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, part: Part, b: Box2, look: Button<'_>) -> Result<()> {
        let Button { label, icon, style } = look;
        paint_button(c, t, u, b, ButtonProps { label, icon, style, state: self.state_of(part) })?;
        if self.by_key && self.focus == part {
            let out = (3.0 * u).round();
            c.stroke_round(b.inset(-out, -out).d2d(), (8.0 * u).round(), (2.0 * u).round(), t.text)?;
        }
        self.buttons.push((part, b));
        Ok(())
    }

    /// Paints the link to the privacy page: brighter under the pointer, framed when the keyboard has it.
    fn link(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, text: &Paragraph) -> Result<()> {
        let under = matches!(self.state_of(Part::Privacy), ControlState::Hover | ControlState::Pressed);
        let color = if under { t.text } else { t.text_2 };
        c.text_layout(&text.layout, b.x, b.y, color)?;
        let line = u.round().max(1.0);
        c.fill_rect(rect(b.x, b.y + b.h - line, b.w, line), color)?;
        if self.by_key && self.focus == Part::Privacy {
            let out = (3.0 * u).round();
            c.stroke_round(b.inset(-out, -out).d2d(), (4.0 * u).round(), (2.0 * u).round(), t.text)?;
        }
        self.buttons.push((Part::Privacy, b));
        Ok(())
    }

    /// Paints buttons from the right edge, the last one first.
    fn footer(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, frame: Box2, parts: &[(Part, Button<'_>)]) -> Result<()> {
        let mut right = frame.x + frame.w;
        for (part, look) in parts.iter().rev() {
            let (w, h) = measure_button(c.gfx, u, look.label, look.icon.is_some())?;
            self.button(c, t, u, *part, Box2::new(right - w, frame.y + frame.h - h, w, h), *look)?;
            right -= w + (8.0 * u).round();
        }
        Ok(())
    }

    fn paint(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, w: u32, h: u32) -> Result<()> {
        let (w, h) = (w as f32, h as f32);
        c.fill_rect(rect(0.0, 0.0, w, h), t.bg)?;
        self.buttons.clear();
        let pad = (24.0 * u).round();
        let frame = Box2::new(0.0, 0.0, w, h).inset(pad, pad);
        match self.phase.clone() {
            Phase::Sent(code) => self.paint_sent(c, t, u, frame, &code),
            _ => self.paint_form(c, t, u, frame),
        }
    }

    fn paint_form(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, frame: Box2) -> Result<()> {
        let lang = self.lang;
        let tr = |key| tr(key, lang);
        let (heading, contents) = match self.about {
            About::Problem => (Key::UiReport, Key::ReportContents),
            About::Crash => (Key::CrashDialogTitle, Key::ReportContentsCrash),
        };
        let line = |text: &str, size: f32, bold: bool| c.gfx.paragraph(text, size * u, bold, frame.w);
        let put = |p: &Paragraph, y: f32, color| c.text_layout(&p.layout, frame.x, y.round(), color);
        let (close, apart) = ((6.0 * u).round(), (16.0 * u).round());

        let heading = line(tr(heading), 18.0, true)?;
        let contents = line(tr(contents), 13.0, false)?;
        let privacy = line(tr(Key::ReportPrivacy), 13.0, false)?;
        let message_label = line(tr(Key::ReportMessage), 13.0, false)?;
        let contact_label = line(tr(Key::ReportContact), 13.0, false)?;
        let failed = (self.phase == Phase::Failed).then(|| line(tr(Key::ReportFailed), 13.0, false)).transpose()?;
        let (_, button_h) = measure_button(c.gfx, u, tr(Key::ReportSend), false)?;

        let mut y = frame.y;
        put(&heading, y, t.text)?;
        y += heading.height + close;
        put(&contents, y, t.text_2)?;
        y += contents.height + close;
        let link = Box2::new(frame.x, y.round(), privacy.width.min(frame.w).ceil(), privacy.height.ceil());
        self.link(c, t, u, link, &privacy)?;
        y += privacy.height + apart;
        put(&message_label, y, t.text)?;
        y += message_label.height + close;
        let message_top = y.round();

        // From the bottom up: the message takes the room left.
        let mut bottom = frame.y + frame.h - button_h - apart;
        if let Some(failed) = &failed {
            bottom -= failed.height;
            put(failed, bottom, t.danger)?;
            bottom -= apart * 0.75;
        }
        let field_h = TextField::line_height(u);
        bottom -= field_h;
        self.contact.area = Box2::new(frame.x, bottom.round(), frame.w, field_h);
        bottom -= contact_label.height + close;
        put(&contact_label, bottom, t.text)?;
        bottom -= apart;
        self.message.area = Box2::new(frame.x, message_top, frame.w, (bottom - message_top).max(field_h).round());

        for part in [Part::Message, Part::Contact] {
            let (state, focused) = (self.state_of(part), self.focus == part);
            if let Some(field) = self.field(part) {
                field.paint(c, t, u, state, focused)?;
            }
        }

        let (view_w, _) = measure_button(c.gfx, u, tr(Key::ReportView), true)?;
        let view = Box2::new(frame.x, frame.y + frame.h - button_h, view_w, button_h);
        let look =
            Button { label: tr(Key::ReportView), icon: Some(crate::icons::DOCUMENT), style: ButtonStyle::Normal };
        self.button(c, t, u, Part::View, view, look)?;
        let send = match self.phase {
            Phase::Sending => tr(Key::ReportSending),
            Phase::Failed => tr(Key::ReportRetry),
            _ => tr(Key::ReportSend),
        };
        let parts = [(Part::Cancel, Button::plain(tr(Key::ReportCancel))), (Part::Send, Button::accent(send))];
        self.footer(c, t, u, frame, &parts)
    }

    fn paint_sent(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, frame: Box2, code: &str) -> Result<()> {
        let lang = self.lang;
        let tr = |key| tr(key, lang);
        let icon = (24.0 * u).round();
        let left = frame.x + icon + (10.0 * u).round();
        let width = frame.w - (left - frame.x);
        let heading = c.gfx.paragraph(tr(Key::ReportSent), 18.0 * u, true, width)?;
        let detail = c.gfx.paragraph(tr(Key::ReportSentDetail), 13.0 * u, false, width)?;
        let code = c.gfx.paragraph(code, 22.0 * u, true, width)?;
        c.icon(crate::icons::CHECKMARK_CIRCLE, frame.x, frame.y + (heading.height - icon) * 0.5, icon, t.success)?;
        let mut y = frame.y;
        c.text_layout(&heading.layout, left, y, t.text)?;
        y += heading.height + (6.0 * u).round();
        c.text_layout(&detail.layout, left, y, t.text_2)?;
        y += detail.height + (16.0 * u).round();
        c.text_layout(&code.layout, left, y, t.text)?;
        let copy =
            Button { label: tr(Key::ReportCopyCode), icon: Some(crate::icons::COPY), style: ButtonStyle::Normal };
        self.footer(c, t, u, frame, &[(Part::Copy, copy), (Part::Close, Button::accent(tr(Key::CrashDialogClose)))])
    }
}

#[derive(Clone, Copy)]
struct Button<'a> {
    label: &'a str,
    icon: Option<&'static str>,
    style: ButtonStyle,
}

impl<'a> Button<'a> {
    fn plain(label: &'a str) -> Self {
        Self { label, icon: None, style: ButtonStyle::Normal }
    }

    fn accent(label: &'a str) -> Self {
        Self { label, icon: None, style: ButtonStyle::Accent }
    }
}

struct State {
    gfx: Rc<Gfx>,
    popup: Popup,
    surface: Option<(IDCompositionSurface, (u32, u32))>,
    look: Look,
    mica: bool,
    active: bool,
    scale: f32,
    form: Form,
    actions: ReportActions,
}

impl State {
    fn paint(&mut self) -> Result<()> {
        let size = self.popup.client_size();
        let surface = match &self.surface {
            Some((surface, of)) if *of == size => surface.clone(),
            _ => {
                let surface = self.gfx.surface(size.0, size.1)?;
                // SAFETY: live visual and surface of this device.
                unsafe { self.popup.root.SetContent(&surface)? };
                self.surface = Some((surface.clone(), size));
                surface
            }
        };
        let theme = Theme::with_mica(self.look, self.mica && self.active);
        let (form, scale) = (&mut self.form, self.scale);
        self.gfx.draw(&surface, size.0, size.1, |c| form.paint(c, &theme, scale, size.0, size.1))?;
        // SAFETY: live DirectComposition device.
        unsafe { self.gfx.dcomp.Commit() }
    }

    fn act(&mut self, part: Part) {
        match part {
            Part::View => (self.actions.view)(),
            Part::Privacy => (self.actions.privacy)(),
            Part::Send => {
                let written = self.form.written();
                self.form.enter(Phase::Sending);
                (self.actions.send)(written);
            }
            Part::Copy => {
                if let Phase::Sent(code) = &self.form.phase {
                    let _ = copy_text(code);
                }
            }
            // SAFETY: ends this thread's message loop.
            Part::Cancel | Part::Close => unsafe { PostQuitMessage(0) },
            Part::Message | Part::Contact => {}
        }
    }

    /// `repeated`: the key is held, which presses no button again.
    fn key(&mut self, vk: u16, repeated: bool) -> bool {
        // AltGr, which types characters, is Ctrl with Alt.
        let ctrl = key_down(VK_CONTROL.0) && !key_down(VK_MENU.0);
        let shift = key_down(VK_SHIFT.0);
        let focus = self.form.focus;
        match vk {
            // SAFETY: ends this thread's message loop.
            x if x == VK_ESCAPE.0 => unsafe { PostQuitMessage(0) },
            x if x == VK_TAB.0 => self.form.step(shift),
            x if x == VK_RETURN.0 && ctrl && self.form.phase.parts().contains(&Part::Send) => self.act(Part::Send),
            _ => {
                let Some(field) = self.form.field(focus) else {
                    if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                        if !repeated {
                            self.act(focus);
                        }
                        return true;
                    }
                    return false;
                };
                return (ctrl && clipboard_key(&mut field.edit, vk)) || field.key(vk, ctrl, shift);
            }
        }
        true
    }

    /// Handles a message; `None` leaves it to Windows.
    fn message(&mut self, msg: u32, wparam: usize, lparam: windows::Win32::Foundation::LPARAM) -> Option<LRESULT> {
        let (x, y) = popup::point(lparam);
        match msg {
            WM_GETMINMAXINFO => return Some(popup::min_size(lparam, self.scale, MIN_SIZE)),
            WM_DPICHANGED => {
                self.scale = self.popup.rescale(windows::Win32::Foundation::WPARAM(wparam), lparam);
            }
            WM_SIZE if wparam == SIZE_MINIMIZED as usize => return Some(LRESULT(0)),
            WM_SIZE => {}
            WM_ACTIVATE => {
                self.active = (wparam & 0xffff) != 0;
                let _ = self.paint();
                return None;
            }
            WM_MOUSEMOVE => {
                self.popup.track_leave();
                let hover = self.form.part_at(x, y);
                if let Some(field) = self.form.pressed.and_then(|part| self.form.field(part)) {
                    field.point(x, y, true);
                } else if hover == self.form.hover {
                    return Some(LRESULT(0));
                }
                self.form.hover = hover;
            }
            WM_MOUSELEAVE => self.form.hover = None,
            WM_CAPTURECHANGED => self.form.pressed = None,
            WM_SETCURSOR => {
                if (lparam.0 & 0xffff) as u32 != HTCLIENT {
                    return None;
                }
                popup::set_pointer(match self.form.hover {
                    Some(Part::Message | Part::Contact) => Pointer::Text,
                    Some(_) => Pointer::Hand,
                    None => Pointer::Arrow,
                });
                return Some(LRESULT(1));
            }
            WM_LBUTTONDOWN => {
                self.form.pressed = self.form.part_at(x, y);
                self.form.by_key = false;
                if let Some(part) = self.form.pressed {
                    self.form.focus = part;
                    if let Some(field) = self.form.field(part) {
                        field.point(x, y, key_down(VK_SHIFT.0));
                    }
                    // SAFETY: live window of this thread; released on button up.
                    unsafe { SetCapture(self.popup.hwnd) };
                }
            }
            WM_LBUTTONDBLCLK => {
                if let Some(field) = self.form.part_at(x, y).and_then(|part| self.form.field(part)) {
                    field.edit.select_all();
                }
            }
            WM_LBUTTONUP => {
                let pressed = self.form.pressed.take();
                // SAFETY: plain call; gives back the capture taken on button down.
                let _ = unsafe { ReleaseCapture() };
                if pressed.is_some() && pressed == self.form.part_at(x, y) {
                    pressed.into_iter().for_each(|part| self.act(part));
                }
                let _ = self.paint();
                return Some(LRESULT(0));
            }
            WM_CHAR => {
                let focus = self.form.focus;
                if let Some(field) = self.form.field(focus) {
                    field.edit.typed(wparam as u16);
                }
            }
            WM_KEYDOWN => {
                if !self.key(wparam as u16, lparam.0 & (1 << 30) != 0) {
                    return None;
                }
            }
            // SAFETY: ends this thread's message loop.
            WM_CLOSE => unsafe { PostQuitMessage(0) },
            _ => return None,
        }
        let _ = self.paint();
        Some(LRESULT(0))
    }
}

/// Select all, copy, cut and paste; whether `vk` is one of them.
fn clipboard_key(edit: &mut TextEdit, vk: u16) -> bool {
    match vk {
        0x41 => edit.select_all(),
        0x43 | 0x58 if edit.selected().is_empty() => {}
        0x43 => {
            let _ = copy_text(edit.selected());
        }
        0x58 => {
            let _ = copy_text(&edit.cut());
        }
        0x56 => {
            if let Some(text) = read_text() {
                edit.insert(&text);
            }
        }
        _ => return false,
    }
    true
}

/// The window of a report, until it is closed.
pub struct ReportPanel {
    state: Rc<RefCell<State>>,
    _mailbox: Mailbox,
}

impl ReportPanel {
    /// The window, hidden. `actions` makes what it asks for, with the handle that answers it.
    pub fn new(
        about: About,
        lang: Lang,
        geometry: PhysicalRect,
        scale: f32,
        look: Look,
        actions: impl FnOnce(ReportHandle) -> ReportActions,
    ) -> Result<Self> {
        let gfx = Gfx::shared()?;
        let (popup, mica) = Popup::new_titled(&gfx, geometry, "Vixeeny", false, Capture::Shown, look)?;
        let slot = Rc::new(RefCell::new(std::rc::Weak::<RefCell<State>>::new()));
        let (mailbox, tx) = {
            let slot = Rc::clone(&slot);
            popup::mailbox::<Option<String>>(move |code| {
                if let Some(state) = slot.borrow().upgrade() {
                    let mut s = state.borrow_mut();
                    s.form.enter(code.map_or(Phase::Failed, Phase::Sent));
                    let _ = s.paint();
                }
            })?
        };
        let state = Rc::new(RefCell::new(State {
            gfx,
            popup,
            surface: None,
            look,
            mica,
            active: true,
            scale: scale.max(1.0),
            form: Form::new(about, lang),
            actions: actions(ReportHandle(tx)),
        }));
        *slot.borrow_mut() = Rc::downgrade(&state);
        Ok(Self { state, _mailbox: mailbox })
    }

    pub fn window_id(&self) -> vixeeny_platform::WindowId {
        vixeeny_platform::WindowId(self.state.borrow().popup.hwnd.0 as usize as u64)
    }

    /// Shows the window and waits for the user to close it.
    pub fn run(self) -> Result<()> {
        {
            let mut s = self.state.borrow_mut();
            let state = Rc::downgrade(&self.state);
            s.popup.on_message(move |msg, wparam, lparam| {
                state.upgrade()?.try_borrow_mut().ok()?.message(msg, wparam.0, lparam)
            });
            s.paint()?;
        }
        let gfx = Rc::clone(&self.state.borrow().gfx);
        // Shown outside `borrow_mut`: showing sends `WM_ACTIVATE` and `WM_SIZE` at once.
        self.state.borrow().popup.show(&gfx)?;
        popup::pump_while(|| true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyboard_goes_through_every_part_and_back() {
        let mut form = Form::new(About::Problem, Lang::En);
        let mut seen = Vec::new();
        for _ in 0..6 {
            form.step(false);
            seen.push(form.focus);
        }
        assert_eq!(seen, [Part::Contact, Part::View, Part::Cancel, Part::Send, Part::Privacy, Part::Message]);
        form.step(true);
        assert_eq!(form.focus, Part::Privacy);
    }

    #[test]
    fn a_report_being_sent_cannot_be_sent_twice_or_changed() {
        let mut form = Form::new(About::Problem, Lang::En);
        form.enter(Phase::Sending);
        for part in [Part::Send, Part::Message, Part::Contact] {
            assert_eq!(form.state_of(part), ControlState::Disabled);
        }
        form.enter(Phase::Failed);
        assert_eq!(form.state_of(Part::Send), ControlState::Idle);
    }

    #[test]
    fn every_phase_draws_with_its_parts_inside_and_apart() {
        let gfx = Gfx::new().expect("graphics devices");
        let phases = [Phase::Writing, Phase::Sending, Phase::Failed, Phase::Sent("VX-7K3F9Q".into())];
        for (name, dark, lang, u) in [("problem-en", true, Lang::En, 1.0_f32), ("crash-fr", false, Lang::Fr, 1.5)] {
            for (i, phase) in phases.iter().enumerate() {
                for (size_name, size) in [("open", SIZE), ("min", MIN_SIZE)] {
                    let mut form = Form::new(if dark { About::Problem } else { About::Crash }, lang);
                    form.message.edit.insert("Le son disparaît\nquand je lance un enregistrement.");
                    form.enter(phase.clone());
                    if size_name == "min" {
                        form.message.edit.select_all();
                        form.hover = Some(Part::Privacy);
                    }
                    form.by_key = size_name == "min";
                    // About what the title bar and borders leave.
                    let (w, h) = (((size.0 - 16.0) * u) as u32, ((size.1 - 39.0) * u) as u32);
                    let theme = Theme::new(Look { dark, ..Look::default() });
                    let pixels = gfx.render(w, h, |c| form.paint(c, &theme, u, w, h)).expect("drawn");
                    crate::tests::save(&format!("report-{name}-{i}-{size_name}"), w, h, &pixels);
                    let mut areas: Vec<Box2> = form.buttons.iter().map(|(_, b)| *b).collect();
                    if !matches!(phase, Phase::Sent(_)) {
                        areas.extend([form.message.area, form.contact.area]);
                    }
                    for (n, a) in areas.iter().enumerate() {
                        assert!(a.x >= 0.0 && a.x + a.w <= w as f32 && a.y + a.h <= h as f32, "{a:?} outside");
                        assert!(areas[..n].iter().all(|b| a.intersect(*b).is_none()), "{a:?} over another");
                    }
                }
            }
        }
    }
}
