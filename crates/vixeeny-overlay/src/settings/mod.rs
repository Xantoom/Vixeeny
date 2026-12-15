// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Direct2D + DirectComposition settings window (frameless Mica, custom caption buttons, smooth animations).

mod anim;
mod paint;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use vixeeny_common::config::Config;
use vixeeny_common::hotkey::HotkeyError;
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_common::ipc::ActionId;
use vixeeny_encode::probe::ProbeResult;
use vixeeny_platform::PhysicalRect;
use vixeeny_settings::machine::Overview;
use vixeeny_settings::shortcuts::Refusal;
use vixeeny_settings::{
    Admin, AudioDevices, Display, Env, Found, Kind, Machine, Row, Section, Value, replay_problems, rows, search,
    video_problems,
};
use windows::Win32::Foundation::{LRESULT, POINT, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SCROLL,
    VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    IsZoomed, KillTimer, MINMAXINFO, NCCALCSIZE_PARAMS, PostQuitMessage, SIZE_MINIMIZED, SM_CXPADDEDBORDER,
    SM_CXSIZEFRAME, SM_CYSIZEFRAME, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer,
    SetWindowPos, ShowWindow, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE,
    WM_NCCALCSIZE, WM_NCHITTEST, WM_NCPAINT, WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};
use windows::core::Result;

use crate::controls::{Box2, NoteLine, scrollbar_thumb};
use crate::frame_clock::FrameClock;
use crate::gfx::Gfx;
use crate::popup::{self, Mailbox, Popup, Sender, WM_FRAME, WM_MOUSELEAVE};
use crate::theme::{Look, Theme};
use crate::window::Pointer;

use self::anim::{Animator, Ease};
use self::paint::{FLYOUT_MAX_VIS, Flyout, Hit, PaintInput, Target, row_scroll_offset};

const SAVE_TIMER_ID: usize = 1;
/// How close to its target a scroll is over, in pixels.
const SCROLL_REST: f32 = 0.15;
const LOGO_PNG: &[u8] = include_bytes!("../../../../packaging/icons/vixeeny-128.png");

/// One line of the about page.
#[derive(Debug, Clone, Default)]
pub struct Line {
    pub text: String,
    pub detail: String,
}

/// Where the update stands, for the card of the updates page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateStage {
    #[default]
    Idle,
    Checking,
    Available,
    Downloading,
    Ready,
    Failed,
    Restarting,
}

/// What the update card shows.
#[derive(Debug, Clone, Default)]
pub struct UpdateView {
    pub stage: UpdateStage,
    pub title: String,
    pub detail: String,
    pub progress: f32,
    pub action: String,
    pub notes_title: String,
    pub notes: Vec<NoteLine>,
}

/// The label of an action in the shortcuts table.
pub fn action_label(action: ActionId, lang: Lang) -> &'static str {
    tr(action.label(), lang)
}

/// Formats a stored hotkey string (`Ctrl+Shift+KeyR`) for display (`CTRL + SHIFT + R`).
pub fn shortcut_label(raw: &str, _lang: Lang) -> String {
    raw.split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|part| match part {
            "Ctrl" | "Control" => "CTRL".to_owned(),
            "Shift" => "SHIFT".to_owned(),
            "Alt" => "ALT".to_owned(),
            "Super" | "Meta" | "Win" => "WIN".to_owned(),
            "PrintScreen" => "PRINT SCREEN".to_owned(),
            "ScrollLock" => "SCROLL LOCK".to_owned(),
            "PageUp" => "PAGE UP".to_owned(),
            "PageDown" => "PAGE DOWN".to_owned(),
            "ArrowUp" => "UP".to_owned(),
            "ArrowDown" => "DOWN".to_owned(),
            "ArrowLeft" => "LEFT".to_owned(),
            "ArrowRight" => "RIGHT".to_owned(),
            "Space" => "SPACE".to_owned(),
            s if s.starts_with("Key") && s.len() == 4 => s[3..].to_ascii_uppercase(),
            s if s.starts_with("Digit") && s.len() == 6 => s[5..].to_owned(),
            s => s.to_ascii_uppercase(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Cross-thread event bell routed onto the settings window's message loop with zero polling.
#[derive(Clone, Default)]
pub struct Bell {
    tx: Arc<Mutex<Option<Sender<()>>>>,
}

impl Bell {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ring(&self) {
        if let Ok(guard) = self.tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            tx.send(());
        }
    }

    pub fn on_ring(&self, f: impl FnMut() + 'static) -> Option<Mailbox> {
        let cb = RefCell::new(f);
        let (mb, sender) = popup::mailbox::<()>(move |()| {
            (cb.borrow_mut())();
        })
        .ok()?;
        if let Ok(mut guard) = self.tx.lock() {
            *guard = Some(sender);
        }
        Some(mb)
    }

    pub fn close(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            *guard = None;
        }
    }
}

enum Mail {
    Lines(Vec<Line>),
    Extra(Section, String),
    Update(UpdateView),
    MicLevel(f32),
    Probe(Option<ProbeResult>),
    Audio(AudioDevices),
    Machine(Machine),
    Admin(Admin),
    Look(Look),
    Changed(Box<Config>),
    SectionSelected(Section),
    Close,
}

/// Thread-safe handle to update the settings window from background workers.
#[derive(Clone)]
pub struct PanelHandle {
    tx: Sender<Mail>,
    busy: Arc<std::sync::atomic::AtomicBool>,
}

impl PanelHandle {
    pub fn set_lines(&self, lines: Vec<Line>) {
        self.tx.send(Mail::Lines(lines));
    }

    /// A line under the rows of `section`, until another page is opened from it.
    pub fn set_extra(&self, section: Section, text: String) {
        self.tx.send(Mail::Extra(section, text));
    }

    pub fn set_update(&self, view: UpdateView) {
        let is_busy = matches!(view.stage, UpdateStage::Checking | UpdateStage::Downloading | UpdateStage::Restarting);
        self.busy.store(is_busy, std::sync::atomic::Ordering::Relaxed);
        self.tx.send(Mail::Update(view));
    }

    pub fn is_update_busy(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_mic_level(&self, level: f32) {
        self.tx.send(Mail::MicLevel(level));
    }

    pub fn set_look(&self, look: Look) {
        self.tx.send(Mail::Look(look));
    }

    pub fn set_admin(&self, admin: Admin) {
        self.tx.send(Mail::Admin(admin));
    }

    pub fn close(&self) {
        self.tx.send(Mail::Close);
    }
}

type ChangeCb = Rc<dyn Fn(&Config)>;
type BrowseCb = Rc<dyn Fn(&str) -> Option<String>>;
type ActionCb = Rc<dyn Fn(Section, &str, &str)>;
type SectionCb = Rc<dyn Fn(Section)>;
type MeterCb = Rc<dyn Fn(Option<String>)>;
type RecordingCb = Rc<dyn Fn(bool)>;
type SaveTimerCb = Rc<dyn Fn()>;

fn decode_logo(gfx: &Gfx) -> Option<ID2D1Bitmap1> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(LOGO_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        _ => return None,
    };
    gfx.rgba_bitmap(info.width, info.height, &rgba).ok()
}

/// Callback action deferred until after `RefCell<Inner>` is released so modal dialogs or nested window messages can
/// re-enter safely without panicking.
enum Deferred {
    Browse(String, String),
    PageAction(Section, String, String),
}

struct Inner {
    gfx: Rc<Gfx>,
    popup: Popup,
    surface: Option<IDCompositionSurface>,
    surface_size: (u32, u32),
    logo: Option<ID2D1Bitmap1>,
    look: Look,
    mica_avail: bool,
    active: bool,
    scale: f32,
    version: String,
    locale: Option<String>,
    config: Config,
    env: Env,
    section: Section,
    rows_cache: Vec<Row>,
    row_icons: HashMap<String, ID2D1Bitmap1>,
    seen_row_ids: HashSet<String>,
    highlight_id: Option<String>,
    overview: Overview,
    notice: String,
    page_changed: bool,
    confirming: u8,
    anim: Animator,
    clock: FrameClock,
    search_query: String,
    search_focused: bool,
    search_caret: usize,
    search_hits: Vec<Found>,
    scroll_y: f32,
    scroll_target: f32,
    scroll_pending: Option<f32>,
    last_frame: Instant,
    max_scroll: f32,
    hits: Vec<Hit>,
    flyout_hits: Vec<Hit>,
    tip_zones: Vec<(Box2, String)>,
    active_tip: Option<String>,
    sb_track: Box2,
    sb_view_h: f32,
    sb_content_h: f32,
    sb_hover: bool,
    dragging_sb: Option<f32>,
    hover: Option<Target>,
    pressed: Option<Target>,
    pointer: (f32, f32),
    dragging_slider: Option<(String, Box2, i64, i64, i64, Option<i64>)>,
    focused_text: Option<(String, String, usize)>,
    flyout: Option<Flyout>,
    recording_shortcut: Option<(ActionId, usize)>,
    held_chord: String,
    taken_shortcuts: HashSet<String>,
    print_screen_kept: bool,
    shortcut_error: Option<(ActionId, usize, String)>,
    mic_level: f32,
    last_meter_spec: Option<Option<String>>,
    update: UpdateView,
    notes_open: bool,
    about_lines: Vec<Line>,
    extra: (Section, String),
    on_change: Option<ChangeCb>,
    on_browse: Option<BrowseCb>,
    on_page_action: Option<ActionCb>,
    on_section: Option<SectionCb>,
    on_meter: Option<MeterCb>,
    on_recording: Option<RecordingCb>,
    on_save_timer: Option<SaveTimerCb>,
    audio_source: Option<Arc<dyn Fn() -> AudioDevices + Send + Sync>>,
    audio_loaded: bool,
    mail_tx: Option<Sender<Mail>>,
    mailboxes: Vec<Mailbox>,
}

impl Inner {
    fn lang(&self) -> Lang {
        Lang::resolve(&self.config.general.language, self.locale.as_deref())
    }

    fn theme(&self) -> Theme {
        Theme::with_mica(self.look, self.mica_avail && self.active)
    }

    fn scrolling(&self) -> bool {
        (self.scroll_target - self.scroll_y).abs() > SCROLL_REST
    }

    /// Glides to `target`. From rest, the motion starts now: the time since the last frame is not part of it.
    fn scroll_to(&mut self, target: f32) {
        if !self.scrolling() {
            self.last_frame = Instant::now();
        }
        self.scroll_target = target;
    }

    /// Asks for the next frame while something moves.
    fn request_frame(&self, now: Instant) {
        if self.anim.is_active(now) || self.scrolling() {
            self.clock.request();
        }
    }

    fn rebuild_rows(&mut self, animate_new: bool) {
        self.env.lang = self.lang();
        self.env.auto_lang = Lang::resolve("auto", self.locale.as_deref());
        if self.section.is_rows() {
            self.rows_cache = rows(self.section, &self.env, &self.config);
        } else {
            self.rows_cache.clear();
        }
        let now = Instant::now();
        let mut current_ids = HashSet::with_capacity(self.rows_cache.len());
        for r in &self.rows_cache {
            if r.kind != Kind::Header {
                current_ids.insert(r.id.clone());
                if animate_new && !self.seen_row_ids.contains(&r.id) {
                    self.anim.kick(&format!("row:{}", r.id), 0.0, 1.0, 180, Ease::Standard, now);
                }
            }
            if let Some(icon) = &r.icon
                && !self.row_icons.contains_key(&r.id)
                && let Ok(bmp) = self.gfx.rgba_bitmap(icon.width, icon.height, &icon.rgba)
            {
                self.row_icons.insert(r.id.clone(), bmp);
            }
        }
        self.seen_row_ids = current_ids;
        if self.section == Section::About {
            self.overview = vixeeny_settings::machine::overview(&self.env);
        }
        let source = self
            .env
            .machine
            .screens
            .iter()
            .find(|s| s.primary)
            .or_else(|| self.env.machine.screens.first())
            .map_or((1920, 1080), |s| (s.width.max(1), s.height.max(1)));
        self.notice = match self.section {
            Section::Recording => video_problems(&self.config, source, &self.env).join(" · "),
            Section::Replay => replay_problems(&self.config, source, &self.env).join(" · "),
            _ => String::new(),
        };
        self.page_changed = vixeeny_settings::differs(self.section, &self.config);
        if !self.search_query.trim().is_empty() {
            self.search_hits = search(&self.search_query, &self.env, &self.config);
        } else {
            self.search_hits.clear();
        }
    }

    fn apply_look(&mut self, look: Look) {
        if self.look == look {
            return;
        }
        let accent_changed = self.env.accent != look.accent;
        self.look = look;
        self.env.accent = look.accent;
        self.anim.enabled = look.animations;
        self.mica_avail = crate::window::apply_frameless_theme(self.popup.hwnd, look.dark);
        if accent_changed {
            self.rebuild_rows(false);
        }
    }

    fn notify_change(&mut self) {
        self.rebuild_rows(true);
        if let Some(tx) = &self.mail_tx {
            tx.send(Mail::Changed(Box::new(self.config.clone())));
        }
        self.update_meter();
    }

    fn update_meter(&mut self) {
        let Some(cb) = self.on_meter.clone() else {
            return;
        };
        let find_mic = |audio: &vixeeny_common::config::Audio| {
            let is_mic = |s: &&String| s.as_str() == "mic" || s.starts_with("mic:");
            audio
                .sources
                .iter()
                .find(is_mic)
                .or_else(|| audio.tracks.iter().flat_map(|tr| tr.sources.iter()).find(is_mic))
                .cloned()
        };
        let spec = match self.section {
            Section::Recording => find_mic(&self.config.video.audio),
            Section::Replay if self.config.replay.enabled && !self.config.replay.same_as_video => {
                find_mic(&self.config.replay.video.audio)
            }
            _ => None,
        };
        if self.last_meter_spec.as_ref() != Some(&spec) {
            self.last_meter_spec = Some(spec.clone());
            cb(spec);
        }
    }

    fn set_recording(&mut self, slot: Option<(ActionId, usize)>) {
        if self.recording_shortcut == slot {
            return;
        }
        let was = self.recording_shortcut.is_some();
        self.recording_shortcut = slot;
        self.held_chord.clear();
        let now = slot.is_some();
        if was != now
            && let Some(cb) = self.on_recording.clone()
        {
            cb(now);
        }
    }

    fn commit_text_edit(&mut self) -> bool {
        let Some((id, text, _)) = self.focused_text.take() else {
            return false;
        };
        let Some(row) = find_row(&self.rows_cache, &id) else {
            return false;
        };
        match row.kind {
            Kind::Number { min, max, .. } => {
                let cleaned: String = text.chars().filter(|c| c.is_ascii_digit() || *c == '-').collect();
                if let Ok(parsed) = cleaned.parse::<i64>() {
                    let clamped = parsed.clamp(min, max);
                    if row.value(&self.config) != Value::Int(clamped)
                        && row.apply(&mut self.config, Value::Int(clamped)).is_ok()
                    {
                        self.notify_change();
                        return true;
                    }
                }
            }
            _ => {
                if row.value(&self.config) != Value::Text(text.clone())
                    && row.apply(&mut self.config, Value::Text(text)).is_ok()
                {
                    self.notify_change();
                    return true;
                }
            }
        }
        false
    }

    fn reset_current_page(&mut self) {
        if vixeeny_settings::differs(self.section, &self.config) {
            vixeeny_settings::reset(self.section, &mut self.config);
            self.notify_change();
        }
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
        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        // SAFETY: plain query on a live window.
        let zoomed = unsafe { IsZoomed(self.popup.hwnd).as_bool() };
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_frame).as_secs_f32().clamp(0.001, 0.05);
        self.last_frame = now;
        if self.anim.enabled {
            let diff = self.scroll_target - self.scroll_y;
            if diff.abs() <= SCROLL_REST {
                self.scroll_y = self.scroll_target;
            } else {
                self.scroll_y += diff * (1.0 - (-dt * 12.0).exp());
            }
        } else {
            self.scroll_y = self.scroll_target;
        }
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll.max(0.0));
        let inp = PaintInput {
            w,
            h,
            u: self.scale,
            t: self.theme(),
            lang: self.lang(),
            version: &self.version,
            zoomed,
            logo: self.logo.as_ref(),
            section: self.section,
            config: &self.config,
            rows: &self.rows_cache,
            row_icons: &self.row_icons,
            highlight_id: self.highlight_id.as_deref(),
            overview: &self.overview,
            notice: &self.notice,
            page_changed: self.page_changed,
            confirming: self.confirming,
            search_query: &self.search_query,
            search_focused: self.search_focused,
            search_caret: self.search_caret,
            search_hits: &self.search_hits,
            scroll_y: self.scroll_y,
            sb_dragging: self.dragging_sb.is_some(),
            hover: &self.hover,
            pressed: &self.pressed,
            pointer: self.pointer,
            focused_text: &self.focused_text,
            flyout: &self.flyout,
            recording_shortcut: self.recording_shortcut,
            held_chord: &self.held_chord,
            taken_shortcuts: &self.taken_shortcuts,
            print_screen_kept: self.print_screen_kept,
            shortcut_error: self.shortcut_error.as_ref().map(|(a, s, m)| (*a, *s, m.as_str())),
            mic_level: self.mic_level,
            update: &self.update,
            notes_open: self.notes_open,
            about_lines: &self.about_lines,
            extra: if self.extra.0 == self.section { &self.extra.1 } else { "" },
            now,
        };
        let mut out = None;
        let anim = &mut self.anim;
        self.gfx.draw(surface, w, h, |c| {
            out = Some(paint::paint(c, &inp, anim)?);
            Ok(())
        })?;
        if let Some(out) = out {
            self.hits = out.hits;
            self.flyout_hits = out.flyout_hits;
            self.tip_zones = out.tip_zones;
            self.sb_track = out.sb_track;
            self.sb_view_h = out.view_h;
            self.sb_content_h = out.content_h;
            self.max_scroll = (out.content_h - out.view_h).max(0.0);
            if let Some(off) = self.scroll_pending.take() {
                let clamped = (off + out.rows_top).clamp(0.0, self.max_scroll);
                self.scroll_y = clamped;
                self.scroll_target = clamped;
                // Repaint immediately at the target scroll offset so frame 1 lands on the highlighted row.
                return self.paint();
            }
            self.scroll_target = self.scroll_target.clamp(0.0, self.max_scroll);
            self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);
        }
        self.request_frame(now);
        // SAFETY: live DirectComposition device.
        unsafe { self.gfx.dcomp.Commit() }
    }

    fn tip_at(&self, x: f32, y: f32) -> Option<String> {
        if self.confirming != 0 || self.flyout.is_some() {
            return None;
        }
        self.tip_zones.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, t)| t.clone())
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Target> {
        if self.confirming != 0 || self.flyout.is_some() {
            for h in self.flyout_hits.iter().rev() {
                if h.rect.contains(x, y) {
                    return Some(h.target.clone());
                }
            }
            return None;
        }
        for h in self.hits.iter().rev() {
            if h.rect.contains(x, y) {
                return Some(h.target.clone());
            }
        }
        None
    }

    fn select_section(&mut self, section: Section) {
        self.commit_text_edit();
        self.set_recording(None);
        self.flyout = None;
        if self.section != section {
            self.anim.kick("page:rise", 8.0, 0.0, 260, Ease::Page, Instant::now());
        }
        if self.extra.0 == self.section {
            self.extra.1.clear();
        }
        self.section = section;
        self.scroll_y = 0.0;
        self.scroll_target = 0.0;
        self.highlight_id = None;
        self.shortcut_error = None;
        self.rebuild_rows(false);
        if matches!(section, Section::Recording | Section::Replay) && !self.audio_loaded {
            self.audio_loaded = true;
            if let (Some(src), Some(tx)) = (self.audio_source.clone(), self.mail_tx.clone()) {
                std::thread::spawn(move || {
                    tx.send(Mail::Audio(src()));
                });
            }
        }
        if let Some(tx) = &self.mail_tx {
            tx.send(Mail::SectionSelected(section));
        }
        self.update_meter();
    }

    fn update_slider_at(&mut self, x: f32) {
        let Some((id, box2, min, max, step, mark)) = self.dragging_slider.clone() else {
            return;
        };
        let thumb_pad = 8.5 * self.scale;
        let track_x = box2.x + thumb_pad;
        let track_w = (box2.w - 2.0 * thumb_pad).max(1.0);
        let frac = ((x - track_x) / track_w).clamp(0.0, 1.0);
        let snapped = snap_slider(frac, min, max, step, mark);
        if let Some(row) = find_row(&self.rows_cache, &id)
            && row.value(&self.config) != Value::Int(snapped)
            && row.apply(&mut self.config, Value::Int(snapped)).is_ok()
        {
            self.notify_change();
        }
    }

    fn activate(&mut self, target: Target, rect: Box2, pt: (f32, f32)) -> Option<Deferred> {
        if !matches!(target, Target::RowText(_) | Target::RowNumEdit(_)) {
            self.commit_text_edit();
        }
        if !matches!(target, Target::SearchBox) {
            self.search_focused = false;
        }
        if !matches!(target, Target::ShortcutRecord(_, _) | Target::ShortcutAdd(_)) {
            self.set_recording(None);
        }
        match target {
            Target::CapMin => {
                // SAFETY: live window of this thread.
                let _ = unsafe { ShowWindow(self.popup.hwnd, SW_MINIMIZE) };
            }
            Target::CapMax => {
                // SAFETY: live window of this thread.
                unsafe {
                    let cmd = if IsZoomed(self.popup.hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE };
                    let _ = ShowWindow(self.popup.hwnd, cmd);
                }
            }
            Target::CapClose => {
                self.commit_text_edit();
                self.set_recording(None);
                // SAFETY: terminates this thread's message loop.
                unsafe { PostQuitMessage(0) };
            }
            Target::ResetPage => {
                self.confirming = 1;
                self.anim.kick("modal:open", 0.0, 1.0, 180, Ease::Standard, Instant::now());
            }
            Target::ResetAll => {
                self.confirming = 2;
                self.anim.kick("modal:open", 0.0, 1.0, 180, Ease::Standard, Instant::now());
            }
            Target::ModalCancel | Target::ModalBackdrop => {
                self.confirming = 0;
            }
            Target::ModalConfirm => {
                let kind = self.confirming;
                self.confirming = 0;
                if kind == 1 {
                    self.reset_current_page();
                } else if kind == 2 {
                    self.config = Config::default();
                    self.notify_change();
                }
            }
            Target::Nav(sec) => {
                self.search_query.clear();
                self.search_hits.clear();
                self.select_section(sec);
            }
            Target::SearchBox => {
                self.search_focused = true;
                self.search_caret = self.search_query.len();
            }
            Target::SearchClear => {
                self.search_query.clear();
                self.search_caret = 0;
                self.search_hits.clear();
                self.scroll_y = 0.0;
                self.scroll_target = 0.0;
            }
            Target::SearchHit(sec, id) => {
                self.search_query.clear();
                self.search_caret = 0;
                self.search_hits.clear();
                self.select_section(sec);
                // Reveal hidden rows inside collapsed expanders before measuring the target row's offset.
                for _ in 0..3 {
                    if find_row(&self.rows_cache, &id).is_some() {
                        break;
                    }
                    let mut opened = false;
                    for r in &self.rows_cache {
                        if r.kind == Kind::Expander && self.env.open.insert(r.id.clone()) {
                            opened = true;
                        }
                    }
                    if !opened {
                        break;
                    }
                    self.rebuild_rows(false);
                }
                if let Some(off) = row_scroll_offset(&self.rows_cache, &id, self.scale) {
                    self.scroll_pending = Some(off);
                }
                self.highlight_id = Some(id);
                self.anim.kick("row:flash", 1.0, 0.0, 600, Ease::Out, Instant::now());
            }
            Target::RowToggle(id) => {
                if let Some(row) = find_row(&self.rows_cache, &id) {
                    let cur = matches!(row.value(&self.config), Value::Bool(true));
                    if row.apply(&mut self.config, Value::Bool(!cur)).is_ok() {
                        self.notify_change();
                    }
                }
            }
            Target::RowCombo(id) => {
                if self.flyout.as_ref().is_some_and(|f| f.row_id == id && !f.is_unit) {
                    self.flyout = None;
                } else if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Kind::Choice(opts) = &row.kind
                {
                    let cur = match row.value(&self.config) {
                        Value::Text(s) => s,
                        _ => String::new(),
                    };
                    let scroll = flyout_initial_scroll(opts, &cur);
                    self.flyout = Some(Flyout {
                        row_id: id,
                        is_unit: false,
                        anchor: rect,
                        options: opts.clone(),
                        selected: cur,
                        scroll,
                    });
                    self.anim.kick("flyout:open", 0.0, 1.0, 180, Ease::Standard, Instant::now());
                }
            }
            Target::RowUnitCombo(id) => {
                if self.flyout.as_ref().is_some_and(|f| f.row_id == id && f.is_unit) {
                    self.flyout = None;
                } else if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Kind::Choice(opts) = &row.kind
                {
                    let cur = match row.value(&self.config) {
                        Value::Text(s) => s,
                        _ => String::new(),
                    };
                    let scroll = flyout_initial_scroll(opts, &cur);
                    self.flyout = Some(Flyout {
                        row_id: id,
                        is_unit: true,
                        anchor: rect,
                        options: opts.clone(),
                        selected: cur,
                        scroll,
                    });
                    self.anim.kick("flyout:open", 0.0, 1.0, 180, Ease::Standard, Instant::now());
                }
            }
            Target::FlyoutItem(idx) => {
                if let Some(fly) = self.flyout.take()
                    && let Some(opt) = fly.options.get(idx)
                    && !opt.heading
                    && let Some(row) = find_row(&self.rows_cache, &fly.row_id)
                    && row.apply(&mut self.config, Value::Text(opt.value.clone())).is_ok()
                {
                    self.notify_change();
                }
            }
            Target::RowNumDec(id) | Target::RowNumInc(id) => {
                let inc = matches!(self.pressed, Some(Target::RowNumInc(_)));
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Kind::Number { min, max, step } = row.kind
                    && let Value::Int(cur) = row.value(&self.config)
                {
                    let step = step.max(1);
                    let next = if inc { cur.saturating_add(step).min(max) } else { cur.saturating_sub(step).max(min) };
                    if next != cur && row.apply(&mut self.config, Value::Int(next)).is_ok() {
                        self.notify_change();
                    }
                }
            }
            Target::RowNumEdit(id) => {
                if self.focused_text.as_ref().is_some_and(|(cur_id, _, _)| cur_id == &id) {
                    return None;
                }
                self.commit_text_edit();
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Value::Int(n) = row.value(&self.config)
                {
                    let cur = n.to_string();
                    let len = cur.len();
                    self.focused_text = Some((id, cur, len));
                }
            }
            Target::RowText(id) => {
                if self.focused_text.as_ref().is_some_and(|(cur_id, _, _)| cur_id == &id) {
                    return None;
                }
                self.commit_text_edit();
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Value::Text(cur) = row.value(&self.config)
                {
                    let len = cur.len();
                    self.focused_text = Some((id, cur, len));
                }
            }
            Target::RowBrowse(id) => {
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Value::Text(cur) = row.value(&self.config)
                {
                    return Some(Deferred::Browse(id, cur));
                }
            }
            Target::RowOpenFolder(id) => {
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && let Value::Text(cur) = row.value(&self.config)
                {
                    return Some(Deferred::PageAction(self.section, "open-folder".to_owned(), cur));
                }
            }
            Target::RowExpander(id) => {
                if !self.env.open.remove(&id) {
                    self.env.open.insert(id);
                }
                self.rebuild_rows(true);
            }
            Target::RowButton(id) | Target::RowPreview(id) => {
                return Some(Deferred::PageAction(self.section, id, String::new()));
            }
            Target::RowEdge(id, val) | Target::RowCorner(id, val) | Target::RowSwatch(id, val) => {
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && row.apply(&mut self.config, Value::Text(val)).is_ok()
                {
                    self.notify_change();
                }
            }
            Target::RowCornerCustom(id, top, height) => {
                let u = self.scale;
                let margin = (10.0 * u).round();
                let pw = (34.0 * u).round();
                let ph = (20.0 * u).round();
                let usable_w = (rect.w - pw - 2.0 * margin).max(1.0);
                let usable_h = (height as f32 - ph - 2.0 * margin).max(1.0);
                let fx = ((pt.0 - rect.x - margin - pw * 0.5) / usable_w).clamp(0.0, 1.0);
                let fy = ((pt.1 - top as f32 - margin - ph * 0.5) / usable_h).clamp(0.0, 1.0);
                let val = format!("custom:{}:{}", (fx * 1000.0).round() as u32, (fy * 1000.0).round() as u32);
                if let Some(row) = find_row(&self.rows_cache, &id)
                    && row.apply(&mut self.config, Value::Text(val)).is_ok()
                {
                    self.notify_change();
                }
            }
            Target::ShortcutRecord(action, slot) => {
                self.shortcut_error = None;
                self.set_recording(Some((action, slot)));
            }
            Target::ShortcutAdd(action) => {
                self.shortcut_error = None;
                self.set_recording(Some((action, 1)));
            }
            Target::ShortcutClear(action, slot) => {
                self.shortcut_error = None;
                if vixeeny_settings::shortcuts::set(&mut self.config, action, slot, "").is_ok() {
                    self.notify_change();
                }
            }
            Target::UpdateAction => {
                let act = match self.update.stage {
                    UpdateStage::Available => "update-download",
                    UpdateStage::Ready => "update-restart",
                    _ => "update-check",
                };
                return Some(Deferred::PageAction(Section::Updates, act.to_owned(), String::new()));
            }
            Target::UpdateNotesToggle => {
                self.notes_open = !self.notes_open;
            }
            Target::AboutAction(act) => {
                return Some(Deferred::PageAction(Section::About, act.to_owned(), String::new()));
            }
            Target::RowSlider(_) | Target::ModalCard | Target::FlyoutBg => {}
        }
        None
    }

    fn handle_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        if self.search_focused {
            let pos = self.search_caret.min(self.search_query.len());
            self.search_query.insert(pos, ch);
            self.search_caret = pos + ch.len_utf8();
            self.search_hits = search(&self.search_query, &self.env, &self.config);
            self.scroll_y = 0.0;
            self.scroll_target = 0.0;
            return;
        }
        if let Some((ref id, _, _)) = self.focused_text {
            let is_num = find_row(&self.rows_cache, id).is_some_and(|r| matches!(r.kind, Kind::Number { .. }));
            if is_num && !ch.is_ascii_digit() && ch != '-' {
                return;
            }
        }
        if let Some((_, ref mut buf, ref mut pos)) = self.focused_text {
            let p = (*pos).min(buf.len());
            buf.insert(p, ch);
            *pos = p + ch.len_utf8();
        }
    }

    fn record_shortcut_key(&mut self, action: ActionId, slot: usize, key_name: &str) {
        let mut parts = current_modifier_parts();
        parts.push(key_name);
        let combo = parts.join("+");
        self.set_recording(None);
        match vixeeny_settings::shortcuts::set(&mut self.config, action, slot, &combo) {
            Ok(()) => {
                self.shortcut_error = None;
                self.notify_change();
            }
            Err(refusal) => {
                self.shortcut_error = Some((action, slot, format_refusal(&refusal, self.lang())));
            }
        }
    }

    fn handle_keyup(&mut self, vk: u16) -> bool {
        let Some((action, slot)) = self.recording_shortcut else {
            return false;
        };
        if vk == VK_SNAPSHOT.0 {
            self.record_shortcut_key(action, slot, "PrintScreen");
            return true;
        }
        let next = current_modifier_parts().join("+");
        if self.held_chord != next {
            self.held_chord = next;
            return true;
        }
        false
    }

    fn handle_keydown(&mut self, vk: u16) -> bool {
        if self.confirming != 0 {
            if vk == VK_ESCAPE.0 {
                self.confirming = 0;
                return true;
            }
            if vk == VK_RETURN.0 {
                let kind = self.confirming;
                self.confirming = 0;
                if kind == 1 {
                    self.reset_current_page();
                } else if kind == 2 {
                    self.config = Config::default();
                    self.notify_change();
                }
                return true;
            }
            return false;
        }
        if let Some((action, slot)) = self.recording_shortcut {
            if vk == VK_ESCAPE.0 {
                self.set_recording(None);
                return true;
            }
            let any_mod = !current_modifier_parts().is_empty();
            if !any_mod && (vk == VK_BACK.0 || vk == VK_DELETE.0) {
                self.set_recording(None);
                self.shortcut_error = None;
                if vixeeny_settings::shortcuts::set(&mut self.config, action, slot, "").is_ok() {
                    self.notify_change();
                }
                return true;
            }
            if let Some(key_name) = vk_to_key_name(vk) {
                self.record_shortcut_key(action, slot, key_name);
            } else {
                self.held_chord = current_modifier_parts().join("+");
            }
            return true;
        }

        if let Some(fly) = self.flyout.as_mut() {
            if vk == VK_ESCAPE.0 {
                self.flyout = None;
                return true;
            }
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                let cur = fly.options.iter().position(|o| !o.heading && o.value == fly.selected);
                let next_idx = if vk == VK_DOWN.0 {
                    let start = cur.map_or(0, |i| i + 1);
                    (start..fly.options.len()).find(|&i| !fly.options[i].heading)
                } else {
                    let end = cur.unwrap_or(fly.options.len());
                    (0..end).rev().find(|&i| !fly.options[i].heading)
                };
                if let Some(idx) = next_idx {
                    fly.selected = fly.options[idx].value.clone();
                    if idx < fly.scroll {
                        fly.scroll = idx;
                    } else if idx >= fly.scroll + FLYOUT_MAX_VIS {
                        fly.scroll = (idx + 1).saturating_sub(FLYOUT_MAX_VIS);
                    }
                    return true;
                }
                return false;
            }
            if vk == VK_RETURN.0 {
                if let Some(fly) = self.flyout.take()
                    && let Some(row) = find_row(&self.rows_cache, &fly.row_id)
                    && row.apply(&mut self.config, Value::Text(fly.selected)).is_ok()
                {
                    self.notify_change();
                }
                return true;
            }
            return false;
        }

        let ctrl = key_down(VK_CONTROL.0) && !key_down(VK_MENU.0);
        if ctrl && vk == 0x46 {
            // Ctrl+F focuses the search box.
            self.commit_text_edit();
            self.search_focused = true;
            self.search_caret = self.search_query.len();
            return true;
        }

        if self.search_focused {
            if ctrl && edit_clipboard(&mut self.search_query, &mut self.search_caret, vk, false) {
                self.search_hits = if self.search_query.trim().is_empty() {
                    Vec::new()
                } else {
                    search(&self.search_query, &self.env, &self.config)
                };
                self.scroll_y = 0.0;
                self.scroll_target = 0.0;
                return true;
            }
            if edit_key(&mut self.search_query, &mut self.search_caret, vk) {
                self.search_hits = if self.search_query.trim().is_empty() {
                    Vec::new()
                } else {
                    search(&self.search_query, &self.env, &self.config)
                };
                self.scroll_y = 0.0;
                self.scroll_target = 0.0;
                return true;
            }
            if vk == VK_ESCAPE.0 {
                self.search_focused = false;
                self.search_query.clear();
                self.search_caret = 0;
                self.search_hits.clear();
                self.scroll_y = 0.0;
                self.scroll_target = 0.0;
                return true;
            }
            return false;
        }

        if self.focused_text.is_some() {
            if vk == VK_RETURN.0 {
                self.commit_text_edit();
                return true;
            }
            if vk == VK_ESCAPE.0 {
                self.focused_text = None;
                return true;
            }
            let is_num = self
                .focused_text
                .as_ref()
                .and_then(|(id, _, _)| find_row(&self.rows_cache, id))
                .is_some_and(|r| matches!(r.kind, Kind::Number { .. }));
            if let Some((_, ref mut buf, ref mut pos)) = self.focused_text {
                if ctrl && edit_clipboard(buf, pos, vk, is_num) {
                    return true;
                }
                return edit_key(buf, pos, vk);
            }
        }

        // Keyboard scrolling when no text field or modal holds focus.
        let page = (self.sb_view_h - 48.0 * self.scale).max(96.0 * self.scale);
        let line = 64.0 * self.scale;
        let next = match vk {
            x if x == VK_UP.0 => Some((self.scroll_target - line).clamp(0.0, self.max_scroll)),
            x if x == VK_DOWN.0 => Some((self.scroll_target + line).clamp(0.0, self.max_scroll)),
            x if x == VK_PRIOR.0 => Some((self.scroll_target - page).clamp(0.0, self.max_scroll)),
            x if x == VK_NEXT.0 => Some((self.scroll_target + page).clamp(0.0, self.max_scroll)),
            x if x == VK_HOME.0 => Some(0.0),
            x if x == VK_END.0 => Some(self.max_scroll),
            _ => None,
        };
        if let Some(next) = next
            && ((next - self.scroll_target).abs() > 0.2 || (next - self.scroll_y).abs() > 0.2)
        {
            self.scroll_to(next);
            return true;
        }
        false
    }
}

fn edit_clipboard(buf: &mut String, pos: &mut usize, vk: u16, digits_only: bool) -> bool {
    match vk {
        // Ctrl+A moves the caret to the end so Ctrl+C/X/V or Backspace act predictably on the whole field.
        0x41 => {
            *pos = buf.len();
            true
        }
        // Ctrl+C copies the field text.
        0x43 => {
            let _ = vixeeny_platform::clipboard::copy_text(buf);
            true
        }
        // Ctrl+X cuts the field text.
        0x58 => {
            let _ = vixeeny_platform::clipboard::copy_text(buf);
            buf.clear();
            *pos = 0;
            true
        }
        // Ctrl+V pastes plain single-line text at the caret.
        0x56 => {
            if let Some(clip) = vixeeny_platform::clipboard::read_text() {
                let pasted: String = clip
                    .chars()
                    .filter(|c| !c.is_control() && (!digits_only || c.is_ascii_digit() || *c == '-'))
                    .collect();
                if !pasted.is_empty() {
                    let p = (*pos).min(buf.len());
                    buf.insert_str(p, &pasted);
                    *pos = p + pasted.len();
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn current_modifier_parts() -> Vec<&'static str> {
    let mut parts = Vec::with_capacity(4);
    if key_down(VK_CONTROL.0) {
        parts.push("Ctrl");
    }
    if key_down(VK_SHIFT.0) {
        parts.push("Shift");
    }
    if key_down(VK_MENU.0) {
        parts.push("Alt");
    }
    if key_down(VK_LWIN.0) || key_down(VK_RWIN.0) {
        parts.push("Win");
    }
    parts
}

fn format_refusal(refusal: &Refusal, lang: Lang) -> String {
    match refusal {
        Refusal::Duplicate => tr(Key::ShortcutDuplicate, lang).to_owned(),
        Refusal::Conflict(other) => tr(Key::ShortcutConflict, lang).replace("{action}", action_label(*other, lang)),
        Refusal::Invalid(HotkeyError::NeedsModifier(key)) => {
            tr(Key::ShortcutNeedsModifier, lang).replace("{key}", &shortcut_label(key, lang))
        }
        Refusal::Invalid(HotkeyError::UnknownKey(key)) => tr(Key::ShortcutUnknownKey, lang).replace("{key}", key),
        Refusal::Invalid(HotkeyError::ModifierOnly | HotkeyError::Empty) => {
            tr(Key::ShortcutModifierOnly, lang).to_owned()
        }
    }
}

fn flyout_initial_scroll(opts: &[vixeeny_settings::Opt], selected: &str) -> usize {
    let sel_idx = opts.iter().position(|o| !o.heading && o.value == selected).unwrap_or(0);
    let max_scroll = opts.len().saturating_sub(FLYOUT_MAX_VIS);
    sel_idx.saturating_sub(FLYOUT_MAX_VIS / 2).min(max_scroll)
}

fn edit_key(buf: &mut String, pos: &mut usize, vk: u16) -> bool {
    let p = (*pos).min(buf.len());
    match vk {
        x if x == VK_BACK.0 => {
            if p > 0
                && let Some((prev, _)) = buf[..p].char_indices().next_back()
            {
                buf.drain(prev..p);
                *pos = prev;
                return true;
            }
        }
        x if x == VK_DELETE.0 => {
            if p < buf.len()
                && let Some(ch) = buf[p..].chars().next()
            {
                buf.drain(p..p + ch.len_utf8());
                return true;
            }
        }
        x if x == VK_LEFT.0 => {
            if p > 0
                && let Some((prev, _)) = buf[..p].char_indices().next_back()
            {
                *pos = prev;
                return true;
            }
        }
        x if x == VK_RIGHT.0 => {
            if p < buf.len()
                && let Some(ch) = buf[p..].chars().next()
            {
                *pos = p + ch.len_utf8();
                return true;
            }
        }
        x if x == VK_HOME.0 => {
            *pos = 0;
            return true;
        }
        x if x == VK_END.0 => {
            *pos = buf.len();
            return true;
        }
        _ => {}
    }
    false
}

fn key_down(vk: u16) -> bool {
    // SAFETY: plain query of current keyboard state.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

fn vk_to_key_name(vk: u16) -> Option<&'static str> {
    Some(match vk {
        0x41 => "KeyA",
        0x42 => "KeyB",
        0x43 => "KeyC",
        0x44 => "KeyD",
        0x45 => "KeyE",
        0x46 => "KeyF",
        0x47 => "KeyG",
        0x48 => "KeyH",
        0x49 => "KeyI",
        0x4A => "KeyJ",
        0x4B => "KeyK",
        0x4C => "KeyL",
        0x4D => "KeyM",
        0x4E => "KeyN",
        0x4F => "KeyO",
        0x50 => "KeyP",
        0x51 => "KeyQ",
        0x52 => "KeyR",
        0x53 => "KeyS",
        0x54 => "KeyT",
        0x55 => "KeyU",
        0x56 => "KeyV",
        0x57 => "KeyW",
        0x58 => "KeyX",
        0x59 => "KeyY",
        0x5A => "KeyZ",
        0x30 => "Digit0",
        0x31 => "Digit1",
        0x32 => "Digit2",
        0x33 => "Digit3",
        0x34 => "Digit4",
        0x35 => "Digit5",
        0x36 => "Digit6",
        0x37 => "Digit7",
        0x38 => "Digit8",
        0x39 => "Digit9",
        0x70 => "F1",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x78 => "F9",
        0x79 => "F10",
        0x7A => "F11",
        0x7B => "F12",
        0x7C => "F13",
        0x7D => "F14",
        0x7E => "F15",
        0x7F => "F16",
        0x80 => "F17",
        0x81 => "F18",
        0x82 => "F19",
        0x83 => "F20",
        0x84 => "F21",
        0x85 => "F22",
        0x86 => "F23",
        0x87 => "F24",
        x if x == VK_SNAPSHOT.0 => "PrintScreen",
        x if x == VK_PAUSE.0 => "Pause",
        x if x == VK_SCROLL.0 => "ScrollLock",
        x if x == VK_SPACE.0 => "Space",
        x if x == VK_RETURN.0 => "Enter",
        x if x == VK_TAB.0 => "Tab",
        x if x == VK_INSERT.0 => "Insert",
        x if x == VK_DELETE.0 => "Delete",
        x if x == VK_HOME.0 => "Home",
        x if x == VK_END.0 => "End",
        x if x == VK_PRIOR.0 => "PageUp",
        x if x == VK_NEXT.0 => "PageDown",
        x if x == VK_UP.0 => "ArrowUp",
        x if x == VK_DOWN.0 => "ArrowDown",
        x if x == VK_LEFT.0 => "ArrowLeft",
        x if x == VK_RIGHT.0 => "ArrowRight",
        _ => return None,
    })
}

fn snap_slider(frac: f32, min: i64, max: i64, step: i64, mark: Option<i64>) -> i64 {
    let step = step.max(1);
    let raw = min as f64 + f64::from(frac.clamp(0.0, 1.0)) * (max - min) as f64;
    // Gentle detent around the recommended value: 1.7× a normal step so neighbours (`mark ± step`) stay easy to pick.
    if let Some(m) = mark
        && (raw - m as f64).abs() <= 0.85 * step as f64
    {
        return m.clamp(min, max);
    }
    (((raw - min as f64) / step as f64).round() as i64 * step + min).clamp(min, max)
}

fn find_row<'a>(rows: &'a [Row], id: &str) -> Option<&'a Row> {
    rows.iter().find_map(|r| if r.id == id { Some(r) } else { r.unit_choice.as_deref().filter(|u| u.id == id) })
}

/// Native Direct2D + DirectComposition settings window.
pub struct SettingsPanel {
    inner: Rc<RefCell<Inner>>,
    _mailbox: Mailbox,
    handle: PanelHandle,
}

impl SettingsPanel {
    pub fn new(config: Config, locale: Option<String>, version: &str, look: Look) -> Result<Self> {
        let gfx = Gfx::shared()?;
        let logo = decode_logo(&gfx);
        let monitors = vixeeny_platform::monitors().unwrap_or_default();
        let primary = monitors.iter().find(|m| m.primary).or_else(|| monitors.first());
        let scale = primary.map_or(1.0, |m| m.scale_factor() as f32).max(1.0);
        let (mut w, mut h) = ((1040.0 * scale).round() as u32, (760.0 * scale).round() as u32);
        let (x, y) = primary.map_or((100, 80), |m| {
            let work = m.work;
            let margin = (24.0 * scale).round() as u32;
            w = w.min(work.width.saturating_sub(margin).max(640));
            h = h.min(work.height.saturating_sub(margin).max(480));
            let cx = work.x + (work.width as i32 - w as i32) / 2;
            let cy = work.y + (work.height as i32 - h as i32) / 2;
            (cx.max(work.x), cy.max(work.y))
        });
        let (popup, mica_avail) = Popup::new_frameless(&gfx, PhysicalRect::new(x, y, w, h), "Vixeeny", look)?;
        // Query the actual monitor DPI for this HWND (handles multi-monitor setups with different scaling).
        // SAFETY: plain query on the live window just created.
        let win_dpi = unsafe { GetDpiForWindow(popup.hwnd) };
        let scale = if win_dpi >= 96 { win_dpi as f32 / 96.0 } else { scale };
        let lang = Lang::resolve(&config.general.language, locale.as_deref());
        let auto_lang = Lang::resolve("auto", locale.as_deref());
        let mut env = Env::new(lang, version);
        env.auto_lang = auto_lang;
        env.accent = look.accent;
        let clock = popup.frame_clock()?;
        let inner = Rc::new(RefCell::new(Inner {
            gfx,
            popup,
            surface: None,
            surface_size: (0, 0),
            logo,
            look,
            mica_avail,
            active: true,
            scale,
            version: version.to_owned(),
            locale,
            config,
            env,
            section: Section::General,
            rows_cache: Vec::new(),
            row_icons: HashMap::new(),
            seen_row_ids: HashSet::new(),
            highlight_id: None,
            overview: Overview::default(),
            notice: String::new(),
            page_changed: false,
            confirming: 0,
            anim: Animator::new(look.animations),
            clock,
            search_query: String::new(),
            search_focused: false,
            search_caret: 0,
            search_hits: Vec::new(),
            scroll_y: 0.0,
            scroll_target: 0.0,
            scroll_pending: None,
            last_frame: Instant::now(),
            max_scroll: 0.0,
            hits: Vec::new(),
            flyout_hits: Vec::new(),
            tip_zones: Vec::new(),
            active_tip: None,
            sb_track: Box2::default(),
            sb_view_h: 0.0,
            sb_content_h: 0.0,
            sb_hover: false,
            dragging_sb: None,
            hover: None,
            pressed: None,
            pointer: (-1.0, -1.0),
            dragging_slider: None,
            focused_text: None,
            flyout: None,
            recording_shortcut: None,
            held_chord: String::new(),
            taken_shortcuts: HashSet::new(),
            print_screen_kept: false,
            shortcut_error: None,
            mic_level: 0.0,
            last_meter_spec: None,
            update: UpdateView::default(),
            notes_open: true,
            about_lines: Vec::new(),
            extra: (Section::General, String::new()),
            on_change: None,
            on_browse: None,
            on_page_action: None,
            on_section: None,
            on_meter: None,
            on_recording: None,
            on_save_timer: None,
            audio_source: None,
            audio_loaded: false,
            mail_tx: None,
            mailboxes: Vec::new(),
        }));
        let st = Rc::clone(&inner);
        let (mailbox, tx) = popup::mailbox::<Mail>(move |mail| {
            let mut s = st.borrow_mut();
            match mail {
                Mail::Lines(lines) => s.about_lines = lines,
                Mail::Extra(section, text) => s.extra = (section, text),
                Mail::Update(view) => s.update = view,
                Mail::MicLevel(level) => {
                    if (s.mic_level - level).abs() < 1e-3 {
                        return;
                    }
                    s.mic_level = level;
                }
                Mail::Probe(probe) => {
                    s.env.probe = probe;
                    s.env.detecting = false;
                    s.rebuild_rows(false);
                }
                Mail::Audio(audio) => {
                    s.env.audio = audio;
                    s.row_icons.clear();
                    s.rebuild_rows(false);
                }
                Mail::Machine(machine) => {
                    s.env.machine = machine;
                    s.rebuild_rows(false);
                }
                Mail::Admin(admin) => {
                    s.env.admin = admin;
                    s.rebuild_rows(false);
                }
                Mail::Look(look) => {
                    s.apply_look(look);
                }
                Mail::Changed(config) => {
                    let cb = s.on_change.clone();
                    drop(s);
                    if let Some(cb) = cb {
                        cb(&config);
                    }
                    return;
                }
                Mail::SectionSelected(section) => {
                    let cb = s.on_section.clone();
                    drop(s);
                    if let Some(cb) = cb {
                        cb(section);
                    }
                    return;
                }
                Mail::Close => {
                    s.commit_text_edit();
                    s.set_recording(None);
                    // SAFETY: closes the message loop.
                    unsafe { PostQuitMessage(0) };
                    return;
                }
            }
            let _ = s.paint();
        })?;
        inner.borrow_mut().mail_tx = Some(tx.clone());
        inner.borrow_mut().rebuild_rows(false);
        let handle = PanelHandle { tx, busy: Arc::new(std::sync::atomic::AtomicBool::new(false)) };
        Ok(Self { inner, _mailbox: mailbox, handle })
    }

    pub fn window_id(&self) -> vixeeny_platform::WindowId {
        vixeeny_platform::WindowId(self.inner.borrow().popup.hwnd.0 as usize as u64)
    }

    pub fn handle(&self) -> PanelHandle {
        self.handle.clone()
    }

    pub fn config(&self) -> Config {
        self.inner.borrow().config.clone()
    }

    pub fn apply_look(&self, look: Look) {
        let mut s = self.inner.borrow_mut();
        s.apply_look(look);
        let _ = s.paint();
    }

    pub fn schedule_save(&self, delay_ms: u32, cb: impl Fn() + 'static) {
        let mut s = self.inner.borrow_mut();
        s.on_save_timer = Some(Rc::new(cb));
        // SAFETY: live window of this thread.
        unsafe { SetTimer(Some(s.popup.hwnd), SAVE_TIMER_ID, delay_ms, None) };
    }

    pub fn on_change(&self, f: impl Fn(&Config) + 'static) {
        self.inner.borrow_mut().on_change = Some(Rc::new(f));
    }

    pub fn flush(&self) {
        let changed = {
            let mut s = self.inner.borrow_mut();
            if s.commit_text_edit() { Some((s.on_change.clone(), s.config.clone())) } else { None }
        };
        if let Some((Some(cb), cfg)) = changed {
            cb(&cfg);
        }
    }

    pub fn on_browse(&self, f: impl Fn(&str) -> Option<String> + 'static) {
        self.inner.borrow_mut().on_browse = Some(Rc::new(f));
    }

    pub fn on_page_action(&self, f: impl Fn(Section, &str, &str) + 'static) {
        self.inner.borrow_mut().on_page_action = Some(Rc::new(f));
    }

    pub fn on_section(&self, f: impl Fn(Section) + 'static) {
        self.inner.borrow_mut().on_section = Some(Rc::new(f));
    }

    pub fn on_meter(&self, f: impl Fn(Option<String>) + 'static) {
        self.inner.borrow_mut().on_meter = Some(Rc::new(f));
    }

    pub fn on_recording(&self, f: impl Fn(bool) + 'static) {
        self.inner.borrow_mut().on_recording = Some(Rc::new(f));
    }

    pub fn set_display(&self, display: Display) {
        let mut s = self.inner.borrow_mut();
        s.env.display = display;
        s.rebuild_rows(false);
    }

    pub fn set_print_screen_kept(&self, kept: bool) {
        let mut s = self.inner.borrow_mut();
        s.print_screen_kept = kept;
        let _ = s.paint();
    }

    pub fn set_admin(&self, admin: Admin) {
        let mut s = self.inner.borrow_mut();
        s.env.admin = admin;
        s.rebuild_rows(false);
    }

    pub fn set_audio_source(&self, source: impl Fn() -> AudioDevices + Send + Sync + 'static) {
        self.inner.borrow_mut().audio_source = Some(Arc::new(source));
    }

    pub fn set_machine_source(&self, source: impl FnOnce() -> Machine + Send + 'static) {
        let tx = self.handle.tx.clone();
        std::thread::spawn(move || {
            tx.send(Mail::Machine(source()));
        });
    }

    pub fn set_probe(&self, probe: Option<ProbeResult>, detecting: bool) {
        let mut s = self.inner.borrow_mut();
        s.env.probe = probe;
        s.env.detecting = detecting;
        s.rebuild_rows(false);
    }

    pub fn watch_probe(&self, run: impl FnOnce() -> Option<ProbeResult> + Send + 'static) {
        self.inner.borrow_mut().env.detecting = true;
        let tx = self.handle.tx.clone();
        std::thread::spawn(move || {
            tx.send(Mail::Probe(run()));
        });
    }

    pub fn watch_taken_shortcuts(&self, read: impl Fn() -> Vec<String> + 'static, changed: &Bell) {
        let initial = read();
        self.inner.borrow_mut().taken_shortcuts = initial.into_iter().collect();
        let st = Rc::clone(&self.inner);
        if let Some(mb) = changed.on_ring(move || {
            let mut s = st.borrow_mut();
            s.taken_shortcuts = read().into_iter().collect();
            let _ = s.paint();
        }) {
            self.inner.borrow_mut().mailboxes.push(mb);
        }
    }

    pub fn watch_config(&self, read: impl Fn(&Config) -> Option<Config> + 'static, changed: &Bell) {
        let st = Rc::clone(&self.inner);
        if let Some(mb) = changed.on_ring(move || {
            let mut s = st.borrow_mut();
            if let Some(fresh) = read(&s.config) {
                s.config = fresh;
                s.rebuild_rows(true);
                let _ = s.paint();
            }
        }) {
            self.inner.borrow_mut().mailboxes.push(mb);
        }
    }

    pub fn set_update(&self, view: &UpdateView) {
        self.handle.set_update(view.clone());
    }

    pub fn select_section(&self, section: Section) {
        self.inner.borrow_mut().select_section(section);
    }

    pub fn run(&self) -> Result<()> {
        {
            let mut s = self.inner.borrow_mut();
            let st = Rc::downgrade(&self.inner);
            let hwnd = s.popup.hwnd;
            s.popup.on_message(move |msg, wparam, lparam| {
                if msg == WM_NCACTIVATE {
                    // Accept the activation change without letting `DefWindowProcW` paint native DWM caption buttons
                    // (`—`, `□`, `×`) behind our custom title bar.
                    return Some(LRESULT(1));
                }
                if msg == WM_NCPAINT {
                    // Suppress default non-client painting (ghost caption buttons on Windows 11 / non-Mica).
                    return Some(LRESULT(0));
                }
                if msg == WM_NCCALCSIZE && wparam.0 != 0 {
                    // Remove the default non-client title bar while keeping Windows 11 rounded corners and Snap Assist.
                    // When maximized, inset by the invisible frame thickness so caption buttons stay fully on screen.
                    // Without the window's state: its own button maximizes it while the state is in use.
                    // SAFETY: `lparam` points to `NCCALCSIZE_PARAMS` when `wparam != 0`.
                    unsafe {
                        if IsZoomed(hwnd).as_bool() {
                            let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                            if !params.is_null() {
                                let dpi = GetDpiForWindow(hwnd).max(96);
                                let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                                let fx = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
                                let fy = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
                                (*params).rgrc[0].left += fx;
                                (*params).rgrc[0].top += fy;
                                (*params).rgrc[0].right -= fx;
                                (*params).rgrc[0].bottom -= fy;
                            }
                        }
                    }
                    return Some(LRESULT(0));
                }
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
                                (*mmi).ptMinTrackSize.x = (960.0 * u).round() as i32;
                                (*mmi).ptMinTrackSize.y = (640.0 * u).round() as i32;
                            }
                        }
                        Some(LRESULT(0))
                    }
                    WM_NCHITTEST => {
                        let (w, h) = s.popup.client_size();
                        let u = s.scale;
                        let mut pt = POINT {
                            x: (lparam.0 & 0xffff) as u16 as i16 as i32,
                            y: ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32,
                        };
                        // SAFETY: converts screen coordinates to client coordinates for our live HWND.
                        let _ = unsafe { ScreenToClient(s.popup.hwnd, &mut pt) };
                        let (x, y) = (pt.x as f32, pt.y as f32);
                        let (wf, hf) = (w as f32, h as f32);
                        let cap_w = (3.0 * 46.0 * u).round();
                        let cap_h = (36.0 * u).round();
                        // Keep the 3 caption buttons fully clickable all the way to the top/right window edge.
                        if y >= 0.0 && y < cap_h && x >= wf - cap_w && x <= wf {
                            return Some(LRESULT(HTCLIENT as isize));
                        }
                        // SAFETY: plain query.
                        let zoomed = unsafe { IsZoomed(s.popup.hwnd).as_bool() };
                        if !zoomed {
                            let edge = (6.0 * u).round();
                            let left = x < edge;
                            let right = x >= wf - edge;
                            let top = y < edge;
                            let bottom = y >= hf - edge;
                            let hit = match (left, right, top, bottom) {
                                (true, _, true, _) => Some(HTTOPLEFT),
                                (_, true, true, _) => Some(HTTOPRIGHT),
                                (true, _, _, true) => Some(HTBOTTOMLEFT),
                                (_, true, _, true) => Some(HTBOTTOMRIGHT),
                                (true, _, _, _) => Some(HTLEFT),
                                (_, true, _, _) => Some(HTRIGHT),
                                (_, _, true, _) => Some(HTTOP),
                                (_, _, _, true) => Some(HTBOTTOM),
                                _ => None,
                            };
                            if let Some(code) = hit {
                                return Some(LRESULT(code as isize));
                            }
                        }
                        // Top 44px drag strip (excluding the 3×46px caption buttons on the right).
                        if y < (44.0 * u).round() && x < wf - cap_w && s.confirming == 0 && s.flyout.is_none() {
                            return Some(LRESULT(HTCAPTION as isize));
                        }
                        Some(LRESULT(HTCLIENT as isize))
                    }
                    WM_DPICHANGED => {
                        s.flyout = None;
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
                        s.flyout = None;
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_ACTIVATE => {
                        let active = (wparam.0 & 0xffff) != 0;
                        if s.active != active {
                            s.active = active;
                            // The shortcuts of Vixeeny wait while one is typed: not while another window is used.
                            if !active {
                                s.set_recording(None);
                            }
                            let _ = s.paint();
                        }
                        None
                    }
                    WM_TIMER if wparam.0 == SAVE_TIMER_ID => {
                        // SAFETY: live window of this thread.
                        let _ = unsafe { KillTimer(Some(s.popup.hwnd), SAVE_TIMER_ID) };
                        if let Some(cb) = s.on_save_timer.clone() {
                            drop(s);
                            cb();
                        }
                        Some(LRESULT(0))
                    }
                    WM_FRAME => {
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_MOUSEWHEEL => {
                        if s.confirming != 0 {
                            return Some(LRESULT(0));
                        }
                        let delta = (wparam.0 >> 16) as u16 as i16 as f32;
                        if let Some(fly) = s.flyout.as_mut() {
                            let max_sc = fly.options.len().saturating_sub(FLYOUT_MAX_VIS);
                            if delta < 0.0 {
                                fly.scroll = (fly.scroll + 2).min(max_sc);
                            } else {
                                fly.scroll = fly.scroll.saturating_sub(2);
                            }
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        let step = -delta / 120.0 * 96.0 * s.scale;
                        let next = (s.scroll_target + step).clamp(0.0, s.max_scroll);
                        if (next - s.scroll_target).abs() > 0.2 || (next - s.scroll_y).abs() > 0.2 {
                            s.scroll_to(next);
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_MOUSEMOVE => {
                        s.popup.track_leave();
                        let (x, y) = popup::point(lparam);
                        s.pointer = (x, y);
                        if let Some(grab) = s.dragging_sb {
                            if let Some((_, thumb_h)) =
                                scrollbar_thumb(s.scale, s.sb_track, s.sb_view_h, s.sb_content_h, s.scroll_y)
                            {
                                let usable = (s.sb_track.h - thumb_h).max(1.0);
                                let ratio = ((y - grab - s.sb_track.y) / usable).clamp(0.0, 1.0);
                                let next = ratio * s.max_scroll;
                                s.scroll_y = next;
                                s.scroll_target = next;
                                let _ = s.paint();
                            }
                            return Some(LRESULT(0));
                        }
                        if s.dragging_slider.is_some() {
                            s.update_slider_at(x);
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        let hit = s.hit_at(x, y);
                        let tip = s.tip_at(x, y);
                        let sb_hov = s.max_scroll > 0.0 && s.sb_track.contains(x, y);
                        if s.hover != hit || s.active_tip != tip || s.sb_hover != sb_hov {
                            s.hover = hit;
                            s.active_tip = tip;
                            s.sb_hover = sb_hov;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_MOUSELEAVE => {
                        s.pointer = (-1.0, -1.0);
                        let changed = s.hover.is_some() || s.active_tip.is_some() || s.sb_hover || s.pressed.is_some();
                        if changed && s.dragging_slider.is_none() && s.dragging_sb.is_none() {
                            s.hover = None;
                            s.active_tip = None;
                            s.sb_hover = false;
                            s.pressed = None;
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_CAPTURECHANGED => {
                        if s.dragging_slider.take().is_some()
                            || s.dragging_sb.take().is_some()
                            || s.pressed.take().is_some()
                        {
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_SETCURSOR => {
                        // Let Windows draw resize arrows on the non-client edges (`HTLEFT`, `HTBOTTOMRIGHT`, etc.).
                        let hit_code = (lparam.0 & 0xffff) as u32;
                        if hit_code != HTCLIENT {
                            return None;
                        }
                        let p = match s.hover {
                            Some(
                                Target::CapMin
                                | Target::CapMax
                                | Target::CapClose
                                | Target::ModalBackdrop
                                | Target::ModalCard
                                | Target::FlyoutBg,
                            )
                            | None => Pointer::Arrow,
                            Some(_) => Pointer::Hand,
                        };
                        popup::set_pointer(p);
                        Some(LRESULT(1))
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                        let (x, y) = popup::point(lparam);
                        if s.confirming != 0 || s.flyout.is_some() {
                            if let Some(h) = s.flyout_hits.iter().rev().find(|h| h.rect.contains(x, y)).cloned() {
                                s.pressed = Some(h.target);
                            } else {
                                s.flyout = None;
                            }
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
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
                                let next = ratio * s.max_scroll;
                                s.scroll_y = next;
                                s.scroll_target = next;
                            }
                            // SAFETY: live window of this thread; released on button up or capture change.
                            unsafe { SetCapture(s.popup.hwnd) };
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        if let Some(h) = s.hits.iter().rev().find(|h| h.rect.contains(x, y)).cloned() {
                            if let (Target::RowSlider(id), Some((min, max, step, mark))) = (&h.target, h.slider_range) {
                                s.dragging_slider = Some((id.clone(), h.rect, min, max, step, mark));
                                s.pressed = Some(h.target);
                                // SAFETY: live window of this thread; released on button up or capture change.
                                unsafe { SetCapture(s.popup.hwnd) };
                                s.update_slider_at(x);
                            } else {
                                s.pressed = Some(h.target);
                            }
                        } else {
                            s.commit_text_edit();
                            s.search_focused = false;
                            s.set_recording(None);
                        }
                        let _ = s.paint();
                        Some(LRESULT(0))
                    }
                    WM_LBUTTONUP => {
                        let (x, y) = popup::point(lparam);
                        if s.dragging_sb.take().is_some() {
                            // SAFETY: balances `SetCapture` from `WM_LBUTTONDOWN`.
                            let _ = unsafe { ReleaseCapture() };
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        if s.dragging_slider.take().is_some() {
                            // SAFETY: balances `SetCapture` from `WM_LBUTTONDOWN`.
                            let _ = unsafe { ReleaseCapture() };
                            s.pressed = None;
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        let was = s.pressed.clone();
                        let found = if s.confirming != 0 || s.flyout.is_some() {
                            s.flyout_hits.iter().rev().find(|h| h.rect.contains(x, y)).cloned()
                        } else {
                            s.hits.iter().rev().find(|h| h.rect.contains(x, y)).cloned()
                        };
                        let deferred = if let (Some(was_t), Some(h)) = (was, found)
                            && was_t == h.target
                        {
                            s.activate(h.target, h.rect, (x, y))
                        } else {
                            None
                        };
                        s.pressed = None;
                        let _ = s.paint();
                        if let Some(deferred) = deferred {
                            match deferred {
                                Deferred::Browse(id, cur) => {
                                    let cb = s.on_browse.clone();
                                    drop(s);
                                    if let Some(cb) = cb
                                        && let Some(chosen) = cb(&cur)
                                        && let Ok(mut guard) = st.try_borrow_mut()
                                    {
                                        let s = &mut *guard;
                                        if let Some(row) = find_row(&s.rows_cache, &id)
                                            && row.apply(&mut s.config, Value::Text(chosen)).is_ok()
                                        {
                                            s.notify_change();
                                            let _ = s.paint();
                                        }
                                    }
                                }
                                Deferred::PageAction(section, action, value) => {
                                    let cb = s.on_page_action.clone();
                                    drop(s);
                                    if let Some(cb) = cb {
                                        cb(section, &action, &value);
                                    }
                                }
                            }
                        }
                        Some(LRESULT(0))
                    }
                    WM_CHAR => {
                        if let Some(ch) = char::from_u32(wparam.0 as u32) {
                            s.handle_char(ch);
                            let _ = s.paint();
                        }
                        Some(LRESULT(0))
                    }
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        if s.handle_keydown(wparam.0 as u16) {
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        None
                    }
                    WM_KEYUP | WM_SYSKEYUP => {
                        if s.handle_keyup(wparam.0 as u16) {
                            let _ = s.paint();
                            return Some(LRESULT(0));
                        }
                        None
                    }
                    WM_CLOSE => {
                        s.commit_text_edit();
                        s.set_recording(None);
                        // SAFETY: closes the message loop.
                        unsafe { PostQuitMessage(0) };
                        Some(LRESULT(0))
                    }
                    _ => None,
                }
            });
            s.paint()?;
        }
        let gfx = Rc::clone(&self.inner.borrow().gfx);
        // Trigger `WM_NCCALCSIZE` once before showing so the client area fills the entire frameless window.
        let hwnd = self.inner.borrow().popup.hwnd;
        // SAFETY: plain frame-change notification on our live window.
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
            };
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.inner.borrow_mut().paint()?;
        self.inner.borrow().popup.show(&gfx)?;
        popup::pump_while(|| true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_mark_is_gently_sticky_without_hiding_neighbours() {
        assert_eq!(snap_slider(0.896, 0, 100, 1, Some(90)), 90);
        assert_eq!(snap_slider(0.908, 0, 100, 1, Some(90)), 90);
        assert_eq!(snap_slider(0.890, 0, 100, 1, Some(90)), 89);
        assert_eq!(snap_slider(0.910, 0, 100, 1, Some(90)), 91);
    }

    #[test]
    fn shortcut_key_names_cover_extended_keys() {
        assert_eq!(vk_to_key_name(0x7C), Some("F13"));
        assert_eq!(vk_to_key_name(0x87), Some("F24"));
        assert_eq!(vk_to_key_name(VK_SNAPSHOT.0), Some("PrintScreen"));
        assert_eq!(vk_to_key_name(VK_PAUSE.0), Some("Pause"));
        assert_eq!(vk_to_key_name(VK_SCROLL.0), Some("ScrollLock"));
        assert_eq!(vk_to_key_name(VK_INSERT.0), Some("Insert"));
        assert_eq!(vk_to_key_name(VK_DELETE.0), Some("Delete"));
        assert_eq!(vk_to_key_name(VK_PRIOR.0), Some("PageUp"));
        assert_eq!(vk_to_key_name(VK_NEXT.0), Some("PageDown"));
        assert_eq!(vk_to_key_name(VK_UP.0), Some("ArrowUp"));
        assert_eq!(shortcut_label("Ctrl+Shift+PageUp", Lang::Fr), "CTRL + SHIFT + PAGE UP");
        assert_eq!(shortcut_label("Alt+ArrowUp", Lang::En), "ALT + UP");
        assert_eq!(shortcut_label("ScrollLock", Lang::En), "SCROLL LOCK");
    }

    #[test]
    fn flyout_initial_scroll_keeps_selection_visible() {
        let opts: Vec<vixeeny_settings::Opt> = (0..15)
            .map(|i| vixeeny_settings::Opt {
                value: format!("v{i}"),
                label: format!("Item {i}"),
                heading: false,
                caution: false,
                recommended: false,
            })
            .collect();
        assert_eq!(flyout_initial_scroll(&opts, "v0"), 0);
        assert_eq!(flyout_initial_scroll(&opts, "v14"), 15 - FLYOUT_MAX_VIS);
        let mid = flyout_initial_scroll(&opts, "v8");
        assert!(mid <= 8 && 8 < mid + FLYOUT_MAX_VIS);
    }

    #[test]
    fn format_refusal_produces_translated_messages() {
        let msg = format_refusal(&Refusal::Duplicate, Lang::En);
        assert!(!msg.is_empty());
        let conflict = format_refusal(&Refusal::Conflict(ActionId::ReplaySave), Lang::Fr);
        assert!(!conflict.contains("{action}"));
        let needs = format_refusal(&Refusal::Invalid(HotkeyError::NeedsModifier("KeyA".into())), Lang::En);
        assert!(needs.contains('A') && !needs.contains("{key}"));
    }

    fn save_bgra_png(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
        let mut rgba = Vec::with_capacity(bgra.len());
        for px in bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        let file = std::fs::File::create(path).expect("create png");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&rgba).expect("png data");
    }

    #[test]
    fn renders_settings_pages_headless() {
        let Ok(gfx) = Gfx::new() else {
            return;
        };
        let logo = decode_logo(&gfx);
        let dir = std::env::var_os("VIXEENY_SCREENSHOTS").map(std::path::PathBuf::from);
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
        }
        let config = Config::default();
        let look = Look::new(true, Some([0, 120, 212]), false);
        let cases = [
            ("general-100.png", Section::General, Lang::En, 1.0_f32),
            ("image-fr-100.png", Section::Image, Lang::Fr, 1.0_f32),
            ("shortcuts-100.png", Section::Shortcuts, Lang::En, 1.0_f32),
            ("about-100.png", Section::About, Lang::En, 1.0_f32),
            ("overlay-fr-150.png", Section::Overlay, Lang::Fr, 1.5_f32),
        ];
        for (name, section, lang, u) in cases {
            let w = (1040.0 * u).round() as u32;
            let h = (700.0 * u).round() as u32;
            let env = Env::new(lang, "1.2.3");
            let rows_cache = if section.is_rows() { rows(section, &env, &config) } else { Vec::new() };
            let about_lines = vec![Line {
                text: "Licence GPL-3.0-or-later".into(),
                detail: "https://github.com/Xantoom/Vixeeny".into(),
            }];
            let overview = Overview::default();
            let update = UpdateView::default();
            let taken = HashSet::new();
            let row_icons = HashMap::new();
            let mut anim = Animator::new(false);
            let inp = PaintInput {
                w,
                h,
                u,
                t: Theme::new(look),
                lang,
                version: "1.2.3",
                zoomed: false,
                logo: logo.as_ref(),
                section,
                config: &config,
                rows: &rows_cache,
                row_icons: &row_icons,
                highlight_id: None,
                overview: &overview,
                notice: "",
                page_changed: false,
                confirming: 0,
                search_query: "",
                search_focused: false,
                search_caret: 0,
                search_hits: &[],
                scroll_y: 0.0,
                sb_dragging: false,
                hover: &None,
                pressed: &None,
                pointer: (-1.0, -1.0),
                focused_text: &None,
                flyout: &None,
                recording_shortcut: None,
                held_chord: "",
                taken_shortcuts: &taken,
                print_screen_kept: false,
                shortcut_error: None,
                mic_level: 0.0,
                update: &update,
                notes_open: true,
                about_lines: &about_lines,
                extra: "",
                now: Instant::now(),
            };
            let bgra = gfx.render(w, h, |c| paint::paint(c, &inp, &mut anim).map(|_| ())).expect("render page");
            assert_eq!(bgra.len(), (w * h * 4) as usize);
            if let Some(d) = &dir {
                save_bgra_png(&d.join(name), w, h, &bgra);
            }
        }
    }
}
