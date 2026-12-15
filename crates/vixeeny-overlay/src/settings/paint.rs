// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct2D + DirectWrite layout and painting for the native Settings window, matching the Vixeeny design system 1:1
//! (frameless Mica title bar, sidebar, grouped cards, multi-slot shortcuts, about page, reset modal, tooltips, and
//! smooth cubic-bezier animations).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use vixeeny_common::config::Config;
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_common::ipc::ActionId;
use vixeeny_settings::machine::{Overview, Tile, TileKind};
use vixeeny_settings::{Found, Kind, Opt, Picker, Row, Section, Value, shortcuts};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::core::Result;

use crate::controls::{
    Box2, ButtonProps, ButtonStyle, ControlState, ScrollMetrics, SliderProps, TextBoxProps, measure_button,
    measure_notes, paint_button, paint_button_danger, paint_card, paint_combo_box, paint_notes, paint_progress_bar,
    paint_progress_indeterminate, paint_scrollbar, paint_slider_anim, paint_text_box_anim, paint_toggle_anim,
};
use crate::gfx::{Align, Canvas, Font, Gfx, rect};
use crate::theme::{Rgba, Theme};

use super::anim::{Animator, Ease, lerp_rgba};
use super::{Line, UpdateStage, UpdateView, action_label, shortcut_label};

pub(super) const FLYOUT_MAX_VIS: usize = 9;

/// Interactive target produced during layout for hit-testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    CapMin,
    CapMax,
    CapClose,
    Nav(Section),
    SearchBox,
    SearchClear,
    SearchHit(Section, String),
    ResetPage,
    ResetAll,
    ModalCancel,
    ModalConfirm,
    ModalBackdrop,
    ModalCard,
    FlyoutBg,
    RowToggle(String),
    RowCombo(String),
    RowUnitCombo(String),
    RowSlider(String),
    RowNumDec(String),
    RowNumInc(String),
    RowNumEdit(String),
    RowText(String),
    RowBrowse(String),
    RowOpenFolder(String),
    RowExpander(String),
    RowButton(String),
    RowPreview(String),
    RowEdge(String, String),
    RowCorner(String, String),
    /// The row, then the top and the height of its whole picture: the part in view may be shorter.
    RowCornerCustom(String, i32, i32),
    RowSwatch(String, String),
    FlyoutItem(usize),
    ShortcutRecord(ActionId, usize),
    ShortcutClear(ActionId, usize),
    ShortcutAdd(ActionId),
    UpdateAction,
    UpdateNotesToggle,
    AboutAction(&'static str),
}

/// One hit-testable rectangle recorded during painting.
#[derive(Debug, Clone)]
pub(super) struct Hit {
    pub rect: Box2,
    pub target: Target,
    pub slider_range: Option<(i64, i64, i64, Option<i64>)>,
}

/// Active dropdown flyout menu state.
#[derive(Debug, Clone)]
pub(super) struct Flyout {
    pub row_id: String,
    pub is_unit: bool,
    pub anchor: Box2,
    pub options: Vec<Opt>,
    pub selected: String,
    pub scroll: usize,
}

/// All dynamic state needed to lay out and paint one frame of the settings window.
pub(super) struct PaintInput<'a> {
    pub w: u32,
    pub h: u32,
    pub u: f32,
    pub t: Theme,
    pub lang: Lang,
    pub version: &'a str,
    pub zoomed: bool,
    pub logo: Option<&'a ID2D1Bitmap1>,
    pub section: Section,
    pub config: &'a Config,
    pub rows: &'a [Row],
    pub row_icons: &'a HashMap<String, ID2D1Bitmap1>,
    pub highlight_id: Option<&'a str>,
    pub overview: &'a Overview,
    pub notice: &'a str,
    pub page_changed: bool,
    pub confirming: u8,
    pub search_query: &'a str,
    pub search_focused: bool,
    pub search_caret: usize,
    pub search_hits: &'a [Found],
    pub scroll_y: f32,
    pub sb_dragging: bool,
    pub hover: &'a Option<Target>,
    pub pressed: &'a Option<Target>,
    pub pointer: (f32, f32),
    pub focused_text: &'a Option<(String, String, usize)>,
    pub flyout: &'a Option<Flyout>,
    pub recording_shortcut: Option<(ActionId, usize)>,
    pub held_chord: &'a str,
    pub taken_shortcuts: &'a HashSet<String>,
    pub print_screen_kept: bool,
    pub shortcut_error: Option<(ActionId, usize, &'a str)>,
    pub mic_level: f32,
    pub update: &'a UpdateView,
    pub indeterminate_phase: f32,
    pub notes_open: bool,
    pub about_lines: &'a [Line],
    pub extra: &'a str,
    pub now: Instant,
}

/// Output of a frame paint: hit targets, tooltip zones, scrollbar rect and content height for scrolling.
pub(super) struct PaintOutput {
    pub hits: Vec<Hit>,
    pub flyout_hits: Vec<Hit>,
    pub tip_zones: Vec<(Box2, String)>,
    pub sb_track: Box2,
    pub content_h: f32,
    pub view_h: f32,
    /// Where the rows start under the top of the page (a notice, the state of the update are above them).
    pub rows_top: f32,
}

fn section_icon(s: Section) -> &'static str {
    match s {
        Section::General => crate::icons::SETTINGS,
        Section::Image => crate::icons::IMAGE,
        Section::Recording => crate::icons::VIDEO,
        Section::Replay => crate::icons::HISTORY,
        Section::Shortcuts => crate::icons::KEYBOARD,
        Section::Overlay => crate::icons::LAYER,
        Section::Notifications => crate::icons::ALERT,
        Section::Updates => crate::icons::DOWNLOAD,
        Section::About => crate::icons::INFO,
    }
}

fn ctrl_state(target: &Target, hover: &Option<Target>, pressed: &Option<Target>, enabled: bool) -> ControlState {
    if !enabled {
        ControlState::Disabled
    } else if pressed.as_ref() == Some(target) {
        ControlState::Pressed
    } else if hover.as_ref() == Some(target) {
        ControlState::Hover
    } else {
        ControlState::Idle
    }
}

pub(super) fn paint(c: &Canvas<'_>, inp: &PaintInput<'_>, anim: &mut Animator) -> Result<PaintOutput> {
    let u = inp.u;
    let t = &inp.t;
    let wf = inp.w as f32;
    let hf = inp.h as f32;
    let mut hits = Vec::with_capacity(80);
    let mut flyout_hits = Vec::new();
    let mut tip_zones: Vec<(Box2, String)> = Vec::new();
    let mut tooltip: Option<(Box2, String)> = None;

    // Window background (Mica veil or opaque).
    c.fill_rect(rect(0.0, 0.0, wf, hf), t.bg)?;

    // Left sidebar (220 logical px, no vertical divider line — matches reference screenshot).
    let sidebar_w = (220.0 * u).round().min(wf * 0.35);
    paint_sidebar(c, inp, anim, sidebar_w, &mut hits)?;

    // Custom frameless caption buttons at top-right (3 × 46×36 logical px).
    paint_caption_buttons(c, inp, anim, wf, &mut hits)?;

    // Right page area.
    let page_x = sidebar_w;
    let page_w = (wf - page_x).max(200.0);
    let col_w = (page_w - 56.0 * u).min(1000.0 * u).max(280.0 * u);
    let col_x = page_x + (24.0 * u).round();
    let top = (52.0 * u).round();
    let tab_h = (38.0 * u).round();
    let page_y_off = anim.get("page:rise", 0.0, inp.now) * u;

    // Page title aligned with search box baseline + Reset page button.
    let title_str = if !inp.search_query.trim().is_empty() {
        tr(Key::UiSearchTitle, inp.lang)
    } else {
        tr(inp.section.title(), inp.lang)
    };
    let title_y = top - (24.0 - 14.0) * 0.41 * u + page_y_off;
    let tp = c.gfx.paragraph_bold(title_str, 24.0 * u, (col_w - 44.0 * u).max(80.0))?;
    c.text_layout(&tp.layout, col_x, title_y + ((tab_h - 2.0 * u) - tp.height) * 0.5, t.text)?;

    // Reset page icon button (right end of title line, hidden on About and Search).
    if inp.section != Section::About && inp.search_query.trim().is_empty() {
        let rsz = (32.0 * u).round();
        let rb = Box2::new(col_x + col_w - rsz, title_y + ((tab_h - 2.0 * u) - rsz) * 0.5, rsz, rsz);
        let rt = Target::ResetPage;
        let st = ctrl_state(&rt, inp.hover, inp.pressed, inp.page_changed);
        let rk = anim.target(
            "reset:page",
            if matches!(st, ControlState::Hover | ControlState::Pressed) { 1.0 } else { 0.0 },
            100,
            Ease::Out,
            inp.now,
        );
        if rk > 0.01 {
            let base = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
            c.fill_round(rb.d2d(), 6.0 * u, base.with_alpha(base.0[3] * rk))?;
        }
        let fg = if inp.page_changed { t.text_2 } else { t.text_off };
        c.icon(crate::icons::ARROW_RESET, rb.x + 8.0 * u, rb.y + 8.0 * u, 16.0 * u, fg)?;
        if inp.page_changed {
            hits.push(Hit { rect: rb, target: rt, slider_range: None });
            let tip = tr(Key::UiReset, inp.lang).to_owned();
            tip_zones.push((rb, tip.clone()));
            if rb.contains(inp.pointer.0, inp.pointer.1) {
                tooltip = Some((rb, tip));
            }
        }
    }

    // Scrollable body below title.
    let body_top = top + tab_h + (20.0 * u).round();
    let view_h = (hf - body_top).max(60.0);
    let view_box = Box2::new(page_x, body_top, page_w, view_h);

    c.push_clip(view_box.d2d());
    let body_hits_start = hits.len();
    let body_tips_start = tip_zones.len();
    let view_y = (body_top, hf);
    let page_y = (body_top + page_y_off - inp.scroll_y).round();
    let mut y = page_y;
    let mut rows_top = 0.0;

    if !inp.search_query.trim().is_empty() {
        y = paint_search_results(c, inp, col_x, y, col_w, &mut hits)?;
    } else {
        if !inp.notice.is_empty() {
            y = paint_info_bar(c, t, u, col_x, y, col_w, inp.notice)?;
            y += 16.0 * u;
        }
        rows_top = y - page_y;
        match inp.section {
            Section::Shortcuts => {
                y = paint_shortcuts(c, inp, (col_x, y, col_w), view_y, &mut hits, &mut tip_zones)?;
            }
            Section::About => {
                y = paint_about(c, inp, col_x, y, col_w, &mut hits)?;
            }
            Section::Updates => {
                y = paint_update_card(c, inp, anim, col_x, y, col_w, &mut hits)?;
                y += 20.0 * u;
                rows_top = y - page_y;
                y = paint_rows(c, inp, anim, (col_x, y, col_w), view_y, &mut hits, &mut tip_zones)?;
                if !inp.update.notes.is_empty() {
                    y += 20.0 * u;
                    y = paint_notes_fold(c, inp, anim, col_x, y, col_w, &mut hits)?;
                }
            }
            Section::General => {
                y = paint_rows(c, inp, anim, (col_x, y, col_w), view_y, &mut hits, &mut tip_zones)?;
                if !inp.extra.is_empty() {
                    y += 12.0 * u;
                    let ep = c.gfx.paragraph(inp.extra, 12.0 * u, false, col_w)?;
                    c.text_layout(&ep.layout, col_x, y, t.text_2)?;
                    y += ep.height;
                }
                y += 28.0 * u;
                y = paint_reset_all_card(c, inp, col_x, y, col_w, &mut hits)?;
            }
            _ => {
                y = paint_rows(c, inp, anim, (col_x, y, col_w), view_y, &mut hits, &mut tip_zones)?;
            }
        }
    }

    let content_h = (y - page_y + (32.0 * u).round()).max(view_h);
    c.pop_clip();

    // Clip body hit targets and tooltip zones to the visible scroll viewport so scrolled-out rows cannot steal clicks
    // or tooltips from the caption bar or reset button.
    let mut write = body_hits_start;
    for read in body_hits_start..hits.len() {
        if let Some(clipped) = hits[read].rect.intersect(view_box) {
            hits[read].rect = clipped;
            if write != read {
                hits.swap(write, read);
            }
            write += 1;
        }
    }
    hits.truncate(write);
    let mut twrite = body_tips_start;
    for read in body_tips_start..tip_zones.len() {
        if let Some(clipped) = tip_zones[read].0.intersect(view_box) {
            tip_zones[read].0 = clipped;
            if twrite != read {
                tip_zones.swap(twrite, read);
            }
            twrite += 1;
        }
    }
    tip_zones.truncate(twrite);

    let sb_track = Box2::new(wf - 12.0 * u, body_top + 4.0 * u, 10.0 * u, (view_h - 8.0 * u).max(10.0));
    let sb_hover = inp.sb_dragging || sb_track.contains(inp.pointer.0, inp.pointer.1);
    paint_scrollbar(c, t, u, sb_track, ScrollMetrics { scroll_y: inp.scroll_y, view_h, content_h, hover: sb_hover })?;

    // Floating dropdown flyout menu with smooth open animation.
    if let Some(fly) = inp.flyout {
        paint_flyout(c, inp, anim, fly, &mut flyout_hits)?;
    }

    // Confirmation modal overlay (reset page / reset all).
    if inp.confirming != 0 {
        paint_confirm_modal(c, inp, anim, wf, hf, &mut flyout_hits)?;
    }

    // Pick hovered tooltip from recorded zones (`TipLayer`) above everything.
    if tooltip.is_none() {
        for (zone, text) in tip_zones.iter().rev() {
            if zone.contains(inp.pointer.0, inp.pointer.1) {
                tooltip = Some((*zone, text.clone()));
                break;
            }
        }
    }
    if inp.flyout.is_none()
        && inp.confirming == 0
        && let Some((anchor, text)) = tooltip
    {
        paint_tooltip(c, t, u, anchor, &text, wf, hf)?;
    }

    Ok(PaintOutput { hits, flyout_hits, tip_zones, sb_track, content_h, view_h, rows_top })
}

fn paint_caption_buttons(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    wf: f32,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let bw = (46.0 * u).round();
    let bh = (36.0 * u).round();
    let btns = [
        (Target::CapMin, crate::icons::MINIMIZE, false),
        (Target::CapMax, if inp.zoomed { crate::icons::RESTORE } else { crate::icons::MAXIMIZE }, false),
        (Target::CapClose, crate::icons::DISMISS, true),
    ];
    for (i, (target, icon, danger)) in btns.into_iter().enumerate() {
        let bx = wf - (3 - i) as f32 * bw;
        let b = Box2::new(bx, 0.0, bw, bh);
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        let h_val = anim.target(
            &format!("cap:{i}"),
            if matches!(st, ControlState::Hover | ControlState::Pressed) { 1.0 } else { 0.0 },
            100,
            Ease::Out,
            inp.now,
        );
        if h_val > 0.01 {
            let bg = if danger {
                let base =
                    if st == ControlState::Pressed { Rgba::hex(0xc42b1c, 0xcc) } else { Rgba::hex(0xc42b1c, 255) };
                base.with_alpha(base.0[3] * h_val)
            } else {
                let base = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
                base.with_alpha(base.0[3] * h_val)
            };
            c.fill_rect(b.d2d(), bg)?;
        }
        let fg = if danger { lerp_rgba(t.text, Rgba::hex(0xffffff, 255), h_val) } else { t.text };
        let isz = (14.0 * u).round();
        c.icon(icon, b.x + (b.w - isz) * 0.5, b.y + (b.h - isz) * 0.5, isz, fg)?;
        hits.push(Hit { rect: b, target, slider_range: None });
    }
    Ok(())
}

fn paint_sidebar(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    sidebar_w: f32,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let hf = inp.h as f32;
    let top = (52.0 * u).round();
    let tab_h = (38.0 * u).round();

    // Title bar: 20×20 app logo + "Vixeeny" (14px SemiBold).
    let logo_sz = (20.0 * u).round();
    let logo_x = (22.0 * u).round();
    let logo_y = ((44.0 * u - logo_sz) * 0.5).round();
    if let Some(bmp) = inp.logo {
        c.picture(bmp, rect(logo_x, logo_y, logo_sz, logo_sz))?;
    }
    c.text_semi(
        "Vixeeny",
        rect(logo_x + logo_sz + 10.0 * u, 0.0, sidebar_w - logo_x - logo_sz - 14.0 * u, 44.0 * u),
        14.0 * u,
        t.text,
        Align::Leading,
    )?;

    // SearchBox with leading magnifying glass icon and animated bottom-accent focus bar.
    let search_h = (36.0 * u).round();
    let search_box =
        Box2::new((12.0 * u).round(), top + ((tab_h - 2.0 * u) - search_h) * 0.5, sidebar_w - 24.0 * u, search_h);
    let search_target = Target::SearchBox;
    let s_state = ctrl_state(&search_target, inp.hover, inp.pressed, true);
    let radius = (6.0 * u).round();
    let s_hov = anim.target(
        "search:hov",
        if s_state == ControlState::Hover && !inp.search_focused { 1.0 } else { 0.0 },
        100,
        Ease::Out,
        inp.now,
    );
    let s_foc = anim.target("search:foc", if inp.search_focused { 1.0 } else { 0.0 }, 180, Ease::Standard, inp.now);
    let s_fill = lerp_rgba(t.control, t.control_hover, s_hov);
    c.fill_round(search_box.d2d(), radius, s_fill)?;
    c.stroke_round(search_box.inset(0.5, 0.5).d2d(), radius, 1.0, t.control_stroke)?;
    if s_foc > 0.01 {
        let uw = (search_box.w - 4.0 * u) * s_foc;
        let ux = search_box.x + (search_box.w - uw) * 0.5;
        let uh = (2.0 * u).round().max(2.0);
        c.fill_round(rect(ux, search_box.y + search_box.h - uh, uw, uh), uh * 0.5, t.accent)?;
    }
    let icon_sz = (14.0 * u).round();
    c.icon(
        crate::icons::SEARCH,
        search_box.x + 12.0 * u,
        search_box.y + (search_box.h - icon_sz) * 0.5,
        icon_sz,
        t.text_3,
    )?;
    let text_x = search_box.x + 34.0 * u;
    let text_w = (search_box.w - 34.0 * u - if inp.search_query.is_empty() { 10.0 * u } else { 26.0 * u }).max(20.0);
    let (shown, col) = if inp.search_query.is_empty() && !inp.search_focused {
        (tr(Key::UiSearch, inp.lang), t.text_3)
    } else {
        (inp.search_query, t.text)
    };
    let layout = c.gfx.layout(shown, 14.0 * u, Font::Ui)?;
    let (_, th) = Gfx::layout_metrics(&layout);
    let caret_rel = if inp.search_focused {
        let utf16 = inp.search_query[..inp.search_caret.min(inp.search_query.len())].encode_utf16().count() as u32;
        Some(Gfx::caret_x(&layout, utf16))
    } else {
        None
    };
    let scroll_x = caret_rel.map_or(0.0, |cx| (cx - (text_w - 4.0 * u)).max(0.0));
    c.push_clip(rect(text_x, search_box.y, text_w, search_box.h));
    c.text_layout(&layout, text_x - scroll_x, search_box.y + (search_box.h - th.max(14.0 * u)) * 0.5, col)?;
    if let Some(cx) = caret_rel {
        c.fill_rect(rect(text_x + cx - scroll_x, search_box.y + 7.0 * u, 1.5, search_box.h - 14.0 * u), t.accent)?;
    }
    c.pop_clip();
    hits.push(Hit { rect: search_box, target: search_target, slider_range: None });
    if !inp.search_query.is_empty() {
        let cb =
            Box2::new(search_box.x + search_box.w - 24.0 * u, search_box.y + 4.0 * u, 20.0 * u, search_box.h - 8.0 * u);
        c.icon(crate::icons::DISMISS, cb.x + 4.0 * u, cb.y + (cb.h - 12.0 * u) * 0.5, 12.0 * u, t.text_2)?;
        hits.push(Hit { rect: cb, target: Target::SearchClear, slider_range: None });
    }

    // Navigation items: first 7 at top, last 2 (Updates, About) pinned to bottom.
    let total = Section::ALL.len();
    let bottom_tabs = 2usize;
    let has_update_badge = matches!(inp.update.stage, UpdateStage::Available | UpdateStage::Ready);
    for (i, section) in Section::ALL.iter().copied().enumerate() {
        let from_end = total - i;
        let top_y = top + tab_h + 20.0 * u + i as f32 * tab_h;
        let y = if from_end <= bottom_tabs { (hf - 12.0 * u - from_end as f32 * tab_h).max(top_y) } else { top_y };
        let b = Box2::new((12.0 * u).round(), y, sidebar_w - 24.0 * u, tab_h - 2.0 * u);
        let target = Target::Nav(section);
        let active = inp.section == section && inp.search_query.trim().is_empty();
        let state = ctrl_state(&target, inp.hover, inp.pressed, true);

        let act_k = anim.target(&format!("nav:act:{i}"), if active { 1.0 } else { 0.0 }, 180, Ease::Standard, inp.now);
        let hov_k = anim.target(
            &format!("nav:hov:{i}"),
            if state == ControlState::Hover { 1.0 } else { 0.0 },
            100,
            Ease::Out,
            inp.now,
        );
        let bg = if state == ControlState::Pressed {
            t.subtle_pressed
        } else {
            let idle_or_hov = lerp_rgba(Rgba([0.0; 4]), t.subtle_hover, hov_k);
            lerp_rgba(idle_or_hov, t.selected, act_k)
        };
        if bg.0[3] > 0.004 {
            c.fill_round(b.d2d(), (6.0 * u).round(), bg)?;
        }
        let icon_sz = (16.0 * u).round();
        let icon_col = lerp_rgba(t.text_2, t.accent, act_k);
        let text_col = lerp_rgba(t.text_2, t.text, act_k.max(hov_k * 0.5));
        c.icon(section_icon(section), b.x + 12.0 * u, b.y + (b.h - icon_sz) * 0.5, icon_sz, icon_col)?;
        if active {
            c.text_semi(
                tr(section.title(), inp.lang),
                rect(b.x + 38.0 * u, b.y, b.w - 50.0 * u, b.h),
                14.0 * u,
                text_col,
                Align::Leading,
            )?;
        } else {
            c.text(
                tr(section.title(), inp.lang),
                rect(b.x + 38.0 * u, b.y, b.w - 50.0 * u, b.h),
                14.0 * u,
                text_col,
                Align::Leading,
            )?;
        }
        if section == Section::Updates && has_update_badge {
            c.fill_circle(b.x + b.w - 12.0 * u, b.y + b.h * 0.5, 4.0 * u, t.accent)?;
        }
        hits.push(Hit { rect: b, target, slider_range: None });
    }
    Ok(())
}

fn paint_info_bar(c: &Canvas<'_>, t: &Theme, u: f32, x: f32, y: f32, w: f32, text: &str) -> Result<f32> {
    let pad = (14.0 * u).round();
    let p = c.gfx.paragraph(text, 13.0 * u, false, (w - 2.0 * pad - 28.0 * u).max(60.0))?;
    let h = (p.height + 2.0 * pad).max(44.0 * u);
    let b = Box2::new(x, y, w, h);
    c.fill_round(b.d2d(), (8.0 * u).round(), t.warning_fill)?;
    c.stroke_round(b.inset(0.5, 0.5).d2d(), (8.0 * u).round(), 1.0, t.warning.with_alpha(0.35))?;
    c.icon(crate::icons::WARNING, x + pad, y + (h - 16.0 * u) * 0.5, 16.0 * u, t.warning)?;
    c.text_layout(&p.layout, x + pad + 26.0 * u, y + (h - p.height) * 0.5, t.text)?;
    Ok(y + h)
}

fn paint_reset_all_card(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    x: f32,
    y: f32,
    w: f32,
    hits: &mut Vec<Hit>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let h = (64.0 * u).round();
    let b = Box2::new(x, y, w, h);
    paint_card(c, t, u, b)?;
    let label = tr(Key::UiResetAll, inp.lang);
    let btn_label = tr(Key::UiReset, inp.lang);
    let (bw, bh) = measure_button(c.gfx, u, btn_label, false)?;
    c.text(label, rect(x + pad, y, (w - 2.0 * pad - bw - 12.0 * u).max(60.0), h), 14.0 * u, t.text, Align::Leading)?;
    let bb = Box2::new(x + w - pad - bw, y + (h - bh) * 0.5, bw, bh);
    let target = Target::ResetAll;
    let st = ctrl_state(&target, inp.hover, inp.pressed, true);
    paint_button_danger(
        c,
        t,
        u,
        bb,
        ButtonProps { label: btn_label, icon: None, style: ButtonStyle::Normal, state: st },
        true,
    )?;
    hits.push(Hit { rect: bb, target, slider_range: None });
    Ok(y + h)
}

fn paint_search_results(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    x: f32,
    y: f32,
    w: f32,
    hits: &mut Vec<Hit>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    if inp.search_hits.is_empty() {
        let msg = tr(Key::UiSearchNone, inp.lang).replace("{query}", inp.search_query.trim());
        let empty = c.gfx.paragraph(&msg, 13.5 * u, false, w)?;
        c.text_layout(&empty.layout, x, y, t.text_2)?;
        return Ok(y + empty.height);
    }

    let row_h = (56.0 * u).round();
    let card_h = row_h * inp.search_hits.len() as f32;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
    for (i, hit) in inp.search_hits.iter().enumerate() {
        let rb = Box2::new(x, y + i as f32 * row_h, w, row_h);
        if i > 0 {
            c.fill_rect(rect(x + 20.0 * u, rb.y, w - 40.0 * u, 1.0), t.divider)?;
        }
        let target = Target::SearchHit(hit.section, hit.id.clone());
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if matches!(st, ControlState::Hover | ControlState::Pressed) {
            let bg = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
            c.fill_round(rb.inset(2.0, 2.0).d2d(), (6.0 * u).round(), bg)?;
        }
        let text_r = rect(rb.x + 20.0 * u, rb.y + 8.0 * u, (rb.w - 40.0 * u).max(20.0), rb.h - 16.0 * u);
        c.push_clip(text_r);
        c.text(
            &hit.label,
            rect(rb.x + 20.0 * u, rb.y + 10.0 * u, (rb.w - 40.0 * u).max(20.0), 20.0 * u),
            13.5 * u,
            t.text,
            Align::Leading,
        )?;
        c.text(
            tr(hit.section.title(), inp.lang),
            rect(rb.x + 20.0 * u, rb.y + 30.0 * u, (rb.w - 40.0 * u).max(20.0), 16.0 * u),
            12.0 * u,
            t.text_3,
            Align::Leading,
        )?;
        c.pop_clip();
        hits.push(Hit { rect: rb, target, slider_range: None });
    }
    Ok(y + card_h)
}

fn paint_overview(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, mut y: f32, w: f32) -> Result<f32> {
    let u = inp.u;
    let gap = (10.0 * u).round();
    for group in [&inp.overview.system, &inp.overview.gpus, &inp.overview.screens, &inp.overview.disks] {
        if group.is_empty() {
            continue;
        }
        let cols = group.len().min(3);
        let tile_w = ((w - gap * (cols.saturating_sub(1)) as f32) / cols as f32).floor();
        let tile_h = (68.0 * u).round();
        for (i, tile) in group.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let tx = x + col as f32 * (tile_w + gap);
            let ty = y + row as f32 * (tile_h + gap);
            paint_pc_tile(c, &inp.t, u, Box2::new(tx, ty, tile_w, tile_h), tile)?;
        }
        let rows = group.len().div_ceil(cols);
        y += rows as f32 * (tile_h + gap);
    }
    Ok(y)
}

fn paint_pc_tile(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, tile: &Tile) -> Result<()> {
    paint_card(c, t, u, b)?;
    let pad = (16.0 * u).round();
    let icon_area = (44.0 * u).round();
    let ix = b.x + pad;
    let iy = b.y + (b.h - icon_area) * 0.5;
    if tile.kind == TileKind::Screen {
        let aspect = tile.aspect.clamp(0.5, 3.0);
        let (sw, sh) = if aspect >= 1.0 {
            (icon_area, (icon_area / aspect).max(16.0 * u))
        } else {
            ((icon_area * aspect).max(16.0 * u), icon_area)
        };
        let sr = Box2::new(ix + (icon_area - sw) * 0.5, iy + (icon_area - sh) * 0.5, sw, sh);
        c.fill_round(sr.d2d(), 3.0 * u, if tile.primary { t.accent_soft } else { t.control })?;
        c.stroke_round(sr.d2d(), 3.0 * u, 1.5, if tile.primary { t.accent } else { t.stroke_strong })?;
        c.text(&tile.badge, sr.d2d(), 11.5 * u, if tile.primary { t.accent } else { t.text_2 }, Align::Centre)?;
    } else {
        let svg = match tile.kind {
            TileKind::Cpu => crate::icons::CPU,
            TileKind::Gpu => crate::icons::GPU,
            TileKind::Ram => crate::icons::RAM,
            TileKind::Disk => crate::icons::DRIVE,
            TileKind::Screen => crate::icons::DESKTOP,
        };
        let sz = (28.0 * u).round();
        c.icon(svg, ix + (icon_area - sz) * 0.5, iy + (icon_area - sz) * 0.5, sz, t.text_2)?;
    }
    let tx = ix + icon_area + 14.0 * u;
    let tw = (b.x + b.w - pad - tx).max(30.0);
    c.push_clip(rect(tx, b.y + 4.0 * u, tw, b.h - 8.0 * u));
    c.text(&tile.title, rect(tx, b.y + 10.0 * u, tw, 18.0 * u), 13.5 * u, t.text, Align::Leading)?;
    c.text(&tile.detail, rect(tx, b.y + 30.0 * u, tw, 16.0 * u), 12.0 * u, t.text_2, Align::Leading)?;
    if let Some(used) = tile.used {
        paint_progress_bar(c, t, Box2::new(tx, b.y + b.h - 12.0 * u, tw, 4.0 * u), used)?;
    }
    c.pop_clip();
    Ok(())
}

fn paint_rows(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    (x, mut y, w): (f32, f32, f32),
    (view_top, view_bot): (f32, f32),
    hits: &mut Vec<Hit>,
    tip_zones: &mut Vec<(Box2, String)>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let mut groups: Vec<(Option<&str>, Vec<&Row>)> = Vec::new();
    for row in inp.rows {
        if row.kind == Kind::Header {
            let label = (!row.label.is_empty()).then_some(row.label.as_str());
            groups.push((label, Vec::new()));
        } else {
            if groups.is_empty() {
                groups.push((None, Vec::new()));
            }
            if let Some(last) = groups.last_mut() {
                last.1.push(row);
            }
        }
    }

    for (gi, (title, items)) in groups.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        if gi > 0 {
            y += 24.0 * u;
        }
        if let Some(heading) = title {
            let hp = c.gfx.paragraph(heading, 14.0 * u, true, w)?;
            c.text_layout(&hp.layout, x, y, t.text)?;
            y += hp.height + 8.0 * u;
        }
        let heights: Vec<f32> = items
            .iter()
            .map(|r| {
                let k = anim.get(&format!("row:{}", r.id), 1.0, inp.now).clamp(0.0, 1.0);
                (row_height(r, u) * k).round()
            })
            .collect();
        let card_h: f32 = heights.iter().sum();
        if card_h < 1.0 {
            continue;
        }
        if y + card_h >= view_top && y <= view_bot {
            paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
        }
        let mut ry = y;
        for (ri, (row, rh)) in items.iter().zip(&heights).enumerate() {
            if *rh < 1.0 {
                continue;
            }
            if ry + *rh < view_top || ry > view_bot {
                ry += *rh;
                continue;
            }
            if ri > 0 && !row.nested {
                c.fill_rect(rect(x, ry, w, 1.0), t.stroke)?;
            }
            let nested_next = items.get(ri + 1).is_some_and(|next| next.nested);
            let natural = row_height(row, u);
            let clipping = *rh < natural - 0.5;
            if clipping {
                c.push_clip(rect(x, ry, w, *rh));
            }
            paint_row(c, inp, anim, row, (Box2::new(x, ry, w, natural), nested_next), hits, tip_zones)?;
            if clipping {
                c.pop_clip();
            }
            ry += *rh;
        }
        y += card_h;
    }
    Ok(y)
}

/// Approximate vertical scroll offset of `id` within `rows` (in physical pixels) so search jumps bring it into view.
pub(super) fn row_scroll_offset(rows: &[Row], id: &str, u: f32) -> Option<f32> {
    let mut y = 0.0_f32;
    let mut groups: Vec<(bool, Vec<&Row>)> = Vec::new();
    for row in rows {
        if row.kind == Kind::Header {
            groups.push((!row.label.is_empty(), Vec::new()));
        } else {
            if groups.is_empty() {
                groups.push((false, Vec::new()));
            }
            if let Some(last) = groups.last_mut() {
                last.1.push(row);
            }
        }
    }
    for (gi, (has_heading, items)) in groups.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        if gi > 0 {
            y += 24.0 * u;
        }
        if has_heading {
            y += 26.0 * u;
        }
        for row in items {
            if row.id == id || row.unit_choice.as_deref().is_some_and(|unit| unit.id == id) {
                return Some((y - 24.0 * u).max(0.0));
            }
            y += row_height(row, u);
        }
    }
    None
}

fn row_height(row: &Row, u: f32) -> f32 {
    let base = match (&row.kind, row.picker) {
        (Kind::Choice(_), Picker::Edge | Picker::Corner) => 138.0,
        (Kind::Slider { .. }, _) if row.meter => 74.0,
        (Kind::Folder, _) => 64.0,
        (Kind::Colour { .. }, _) => 60.0,
        _ if !row.detail.is_empty() => 64.0,
        _ => 56.0,
    };
    (base * u).round()
}

fn paint_row(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    row: &Row,
    (b, nested_next): (Box2, bool),
    hits: &mut Vec<Hit>,
    tip_zones: &mut Vec<(Box2, String)>,
) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let indent = if row.nested { (28.0 * u).round() } else { 0.0 };
    let val_w = (280.0 * u).round().min(b.w * 0.48);
    let enabled = row.enabled();
    let fg = if enabled || row.kind == Kind::Info { t.text } else { t.text_off };

    // Draw toggle / expander row background before text so it never tints labels or pokes past rounded card corners.
    if matches!(row.kind, Kind::Toggle) {
        let target = Target::RowToggle(row.id.clone());
        let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
        if matches!(st, ControlState::Hover | ControlState::Pressed) {
            let bg = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
            c.fill_round(b.inset(2.0, 2.0).d2d(), (6.0 * u).round(), bg)?;
        }
    } else if matches!(row.kind, Kind::Expander) {
        let target = Target::RowExpander(row.id.clone());
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if matches!(st, ControlState::Hover | ControlState::Pressed) {
            let bg = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
            c.fill_round(b.inset(2.0, 2.0).d2d(), (6.0 * u).round(), bg)?;
        }
    }

    // Nested right-angle tree connector.
    if row.nested {
        let vx = b.x + pad + (6.0 * u).round();
        let mid_y = b.y + b.h * 0.5;
        let vh = if nested_next { b.h } else { mid_y - b.y };
        c.fill_rect(rect(vx, b.y, 1.0, vh), t.stroke_strong)?;
        c.fill_rect(rect(vx, mid_y, (indent - 12.0 * u).max(4.0), 1.0), t.stroke_strong)?;
    }

    // Search highlight flash outline.
    if inp.highlight_id == Some(row.id.as_str()) {
        let fk = anim.get("row:flash", 0.0, inp.now);
        if fk > 0.01 {
            c.stroke_round(b.inset(1.0, 1.0).d2d(), (8.0 * u).round(), 2.0, t.accent.with_alpha(fk))?;
        }
    }

    let val = row.value(inp.config);
    let is_folder = matches!(row.kind, Kind::Folder);
    let row_icon = (!is_folder).then(|| inp.row_icons.get(&row.id)).flatten();
    let lead = if is_folder {
        (36.0 * u).round()
    } else if row_icon.is_some() {
        (32.0 * u).round()
    } else {
        0.0
    };
    if is_folder {
        let isz = (20.0 * u).round();
        c.icon(crate::icons::FOLDER, b.x + pad + indent + 1.0 * u, b.y + (b.h - isz) * 0.5, isz, fg)?;
    } else if let Some(bmp) = row_icon {
        let isz = (22.0 * u).round();
        c.picture(bmp, rect(b.x + pad + indent, b.y + (b.h - isz) * 0.5, isz, isz))?;
    }

    let sub_text: std::borrow::Cow<'_, str> = if is_folder {
        match &val {
            Value::Text(s) => std::borrow::Cow::Owned(vixeeny_common::paths::display_dir(s)),
            _ => std::borrow::Cow::Borrowed(""),
        }
    } else {
        std::borrow::Cow::Borrowed(row.detail.as_str())
    };

    let label_x = b.x + pad + indent + lead;
    let preview_w = if row.preview.is_empty() { 0.0 } else { 44.0 * u };
    let badges_w =
        (if row.info.is_empty() { 0.0 } else { 22.0 * u }) + (if row.warning.is_empty() { 0.0 } else { 22.0 * u });
    let ctl_reserve = if matches!(row.kind, Kind::Toggle) { (56.0 * u).round() } else { val_w };
    let label_w = (b.w - 2.0 * pad - indent - lead - ctl_reserve - preview_w - 16.0 * u).max(80.0);
    let title_w = (label_w - badges_w).max(40.0);
    let has_sub = !sub_text.is_empty();
    let label_y = if has_sub { b.y + (b.h - 38.0 * u) * 0.5 } else { b.y };
    let label_h = if has_sub { 20.0 * u } else { b.h };
    c.push_clip(rect(label_x, label_y, title_w, label_h));
    c.text(&row.label, rect(label_x, label_y, title_w, label_h), 14.0 * u, fg, Align::Leading)?;
    c.pop_clip();
    if has_sub {
        let sub_r = rect(label_x, label_y + 22.0 * u, label_w, 16.0 * u);
        c.push_clip(sub_r);
        c.text(&sub_text, sub_r, 12.0 * u, t.text_3, Align::Leading)?;
        c.pop_clip();
    }

    // `InfoTip` badges right beside the title: circled "i" for `row.info`, warning sign for `row.warning`.
    if !row.info.is_empty() || !row.warning.is_empty() {
        let (tw, _) = c.gfx.measure(&row.label, 14.0 * u, Font::Ui)?;
        let mut bx = label_x + tw.min((label_w - badges_w).max(40.0)) + 6.0 * u;
        let sz = (16.0 * u).round();
        let by = label_y + (label_h - sz) * 0.5;
        if !row.info.is_empty() {
            let ib = Box2::new(bx, by, sz, sz);
            let hover_zone = ib.inset(-4.0 * u, -4.0 * u);
            let hovered = hover_zone.contains(inp.pointer.0, inp.pointer.1);
            let ik = anim.target(&format!("info:{}", row.id), if hovered { 1.0 } else { 0.0 }, 100, Ease::Out, inp.now);
            let col = lerp_rgba(t.text_3, t.accent, ik);
            c.stroke_circle(ib.x + sz * 0.5, ib.y + sz * 0.5, sz * 0.5 - 0.5, 1.0, col)?;
            c.text_semi("i", ib.d2d(), 10.5 * u, col, Align::Centre)?;
            tip_zones.push((hover_zone, row.info.clone()));
            bx += sz + 6.0 * u;
        }
        if !row.warning.is_empty() {
            let wb = Box2::new(bx, by, sz, sz);
            c.icon(crate::icons::WARNING, wb.x, wb.y, sz, t.warning)?;
            tip_zones.push((wb.inset(-4.0 * u, -4.0 * u), row.warning.clone()));
        }
    }

    let val_x = b.x + b.w - pad - val_w;
    let ch = (32.0 * u).round();
    let cy = b.y + (b.h - ch) * 0.5;
    let mut ctl_left = val_x;

    match &row.kind {
        Kind::Toggle => {
            let on = matches!(val, Value::Bool(true));
            let progress =
                anim.target(&format!("tog:{}", row.id), if on { 1.0 } else { 0.0 }, 180, Ease::Standard, inp.now);
            let tw = (40.0 * u).round();
            let th = (20.0 * u).round();
            let tb = Box2::new(b.x + b.w - pad - tw, b.y + (b.h - th) * 0.5, tw, th);
            ctl_left = tb.x;
            let target = Target::RowToggle(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            paint_toggle_anim(c, t, u, tb, progress, st)?;
            if enabled {
                hits.push(Hit { rect: b, target, slider_range: None });
            }
        }
        Kind::Choice(options) => {
            let cur = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            match row.picker {
                Picker::List => {
                    let selected_label =
                        options.iter().find(|o| !o.heading && o.value == cur).map_or(cur, |o| o.label.as_str());
                    let (tw, _) = c.gfx.measure(selected_label, 14.0 * u, Font::Ui)?;
                    let fit_w = (tw + 52.0 * u).ceil().max((72.0 * u).ceil()).min(val_w);
                    let cb = Box2::new(b.x + b.w - pad - fit_w, cy, fit_w, ch);
                    ctl_left = cb.x;
                    let target = Target::RowCombo(row.id.clone());
                    let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
                    let is_open = inp.flyout.as_ref().is_some_and(|f| f.row_id == row.id && !f.is_unit);
                    paint_combo_box(c, t, u, cb, selected_label, is_open, st)?;
                    if enabled {
                        hits.push(Hit { rect: cb, target, slider_range: None });
                    }
                }
                Picker::Edge => {
                    // Monitor bezel + stand.
                    let sw = (180.0 * u).round();
                    let sh = (104.0 * u).round();
                    let total_h = sh + (14.0 * u).round();
                    let sb = Box2::new(b.x + b.w - pad - sw, b.y + (b.h - total_h) * 0.5, sw, sh);
                    ctl_left = sb.x;
                    c.fill_round(sb.d2d(), 8.0 * u, t.control)?;
                    c.stroke_round(sb.inset(0.75, 0.75).d2d(), 8.0 * u, 1.5, t.stroke_strong)?;
                    // Neck & foot.
                    let neck_w = (16.0 * u).round();
                    let neck_h = (10.0 * u).round();
                    c.fill_rect(rect(sb.x + (sb.w - neck_w) * 0.5, sb.y + sb.h, neck_w, neck_h), t.stroke_strong)?;
                    let foot_w = (56.0 * u).round();
                    let foot_h = (4.0 * u).round();
                    c.fill_round(
                        rect(sb.x + (sb.w - foot_w) * 0.5, sb.y + sb.h + neck_h, foot_w, foot_h),
                        foot_h * 0.5,
                        t.stroke_strong,
                    )?;
                    let bar = (6.0 * u).round();
                    let edges = [
                        ("left", Box2::new(sb.x + 8.0 * u, sb.y + 26.0 * u, bar, sb.h - 52.0 * u)),
                        ("right", Box2::new(sb.x + sb.w - 8.0 * u - bar, sb.y + 26.0 * u, bar, sb.h - 52.0 * u)),
                        ("top", Box2::new(sb.x + 48.0 * u, sb.y + 8.0 * u, sb.w - 96.0 * u, bar)),
                        ("bottom", Box2::new(sb.x + 48.0 * u, sb.y + sb.h - 8.0 * u - bar, sb.w - 96.0 * u, bar)),
                    ];
                    for (name, eb) in edges {
                        let chosen = cur == name;
                        let target = Target::RowEdge(row.id.clone(), name.into());
                        let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
                        let col = if chosen {
                            t.accent
                        } else if st == ControlState::Pressed {
                            t.text
                        } else if st == ControlState::Hover {
                            t.text_2
                        } else {
                            t.stroke_strong
                        };
                        c.fill_round(eb.d2d(), 3.0 * u, col)?;
                        if enabled {
                            hits.push(Hit { rect: eb.inset(-6.0 * u, -6.0 * u), target, slider_range: None });
                        }
                    }
                }
                Picker::Corner => {
                    let sw = (180.0 * u).round();
                    let sh = (104.0 * u).round();
                    let total_h = sh + (14.0 * u).round();
                    let sb = Box2::new(b.x + b.w - pad - sw, b.y + (b.h - total_h) * 0.5, sw, sh);
                    ctl_left = sb.x;
                    c.fill_round(sb.d2d(), 8.0 * u, t.control)?;
                    c.stroke_round(sb.inset(0.75, 0.75).d2d(), 8.0 * u, 1.5, t.stroke_strong)?;
                    let neck_w = (16.0 * u).round();
                    let neck_h = (10.0 * u).round();
                    c.fill_rect(rect(sb.x + (sb.w - neck_w) * 0.5, sb.y + sb.h, neck_w, neck_h), t.stroke_strong)?;
                    let foot_w = (56.0 * u).round();
                    let foot_h = (4.0 * u).round();
                    c.fill_round(
                        rect(sb.x + (sb.w - foot_w) * 0.5, sb.y + sb.h + neck_h, foot_w, foot_h),
                        foot_h * 0.5,
                        t.stroke_strong,
                    )?;
                    let pw = (34.0 * u).round();
                    let ph = (20.0 * u).round();
                    let margin = (10.0 * u).round();
                    let allow_custom = options.iter().any(|o| !o.heading && o.value == "custom");
                    if enabled && allow_custom {
                        hits.push(Hit {
                            rect: sb,
                            target: Target::RowCornerCustom(row.id.clone(), sb.y.round() as i32, sb.h.round() as i32),
                            slider_range: None,
                        });
                    }
                    let places = [
                        ("top_left", sb.x + margin, sb.y + margin),
                        ("top_center", sb.x + (sb.w - pw) * 0.5, sb.y + margin),
                        ("top_right", sb.x + sb.w - pw - margin, sb.y + margin),
                        ("bottom_left", sb.x + margin, sb.y + sb.h - ph - margin),
                        ("bottom_center", sb.x + (sb.w - pw) * 0.5, sb.y + sb.h - ph - margin),
                        ("bottom_right", sb.x + sb.w - pw - margin, sb.y + sb.h - ph - margin),
                    ];
                    let base_cur = cur.split(':').next().unwrap_or(cur);
                    for (name, px, py) in places {
                        if !options.iter().any(|o| !o.heading && o.value == name) {
                            continue;
                        }
                        let pb = Box2::new(px, py, pw, ph);
                        let chosen = base_cur == name;
                        let target = Target::RowCorner(row.id.clone(), name.into());
                        let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
                        let col = if chosen {
                            t.accent
                        } else if st == ControlState::Pressed {
                            t.text
                        } else if st == ControlState::Hover {
                            t.text_2
                        } else {
                            t.stroke_strong
                        };
                        c.fill_round(pb.d2d(), 4.0 * u, col)?;
                        if enabled {
                            hits.push(Hit { rect: pb, target, slider_range: None });
                        }
                    }
                    if base_cur == "custom" {
                        let mut parts = cur.split(':').skip(1);
                        let fx = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(500.0).clamp(0.0, 1000.0)
                            / 1000.0;
                        let fy =
                            parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0).clamp(0.0, 1000.0) / 1000.0;
                        let px = sb.x + margin + fx * (sb.w - pw - 2.0 * margin).max(0.0);
                        let py = sb.y + margin + fy * (sb.h - ph - 2.0 * margin).max(0.0);
                        let pb = Box2::new(px, py, pw, ph);
                        c.fill_round(pb.d2d(), 4.0 * u, t.accent)?;
                    }
                }
            }
        }
        Kind::Slider { min, max, step } => {
            let n = match val {
                Value::Int(v) => v,
                _ => *min,
            };
            let span = (*max - *min).max(1) as f32;
            let raw_frac = n.clamp(*min, (*max).max(*min)).saturating_sub(*min) as f32 / span;
            let target = Target::RowSlider(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            let frac = anim.target(
                &format!("sld:{}", row.id),
                raw_frac,
                if st == ControlState::Pressed { 0 } else { 180 },
                Ease::Standard,
                inp.now,
            );
            let thumb_k = anim.target(
                &format!("sldt:{}", row.id),
                match st {
                    ControlState::Hover => 1.0,
                    ControlState::Pressed => -0.5,
                    _ => 0.0,
                },
                100,
                Ease::Out,
                inp.now,
            );
            let mark = row.mark.map(|m| (m - *min) as f32 / span);
            let shown = row.number_text(n, inp.lang);
            let max_sample = row.number_text(*max, inp.lang);
            let (mw, _) = c.gfx.measure(&max_sample, 13.0 * u, Font::Ui)?;
            let (sw, _) = c.gfx.measure(&shown, 13.0 * u, Font::Ui)?;
            let val_txt_w = mw.max(sw).ceil().clamp((24.0 * u).ceil(), (72.0 * u).ceil());
            let gap = (10.0 * u).round();
            let slider_w = (val_w - val_txt_w - gap).max(60.0 * u);
            let sy = if row.meter { b.y + 12.0 * u } else { cy };
            let sb = Box2::new(val_x, sy, slider_w, ch);
            paint_slider_anim(c, t, u, sb, SliderProps { fraction: frac, mark, thumb_k, state: st })?;
            c.text(&shown, rect(val_x + slider_w + gap, sy, val_txt_w, ch), 13.0 * u, t.text_2, Align::Trailing)?;
            if row.meter {
                let lv = anim.target("mic:level", inp.mic_level, 80, Ease::Out, inp.now);
                let mb = Box2::new(val_x, sy + ch + 6.0 * u, val_w, 6.0 * u);
                paint_progress_bar(c, t, mb, lv)?;
            }
            if enabled {
                hits.push(Hit { rect: sb, target, slider_range: Some((*min, *max, *step, row.mark)) });
            }
        }
        Kind::Number { .. } => {
            let n = match val {
                Value::Int(v) => v,
                _ => 0,
            };
            let shown = row.number_text(n, inp.lang);
            let focused = inp.focused_text.as_ref().is_some_and(|(id, _, _)| id == &row.id);
            let unit_w = if row.unit_choice.is_some() { (116.0 * u).round() } else { 0.0 };
            let gap_u = if row.unit_choice.is_some() { 6.0 * u } else { 0.0 };
            let box_w = (val_w - unit_w - gap_u).max(90.0 * u);
            let step_w = (28.0 * u).round();
            let nb = Box2::new(val_x, cy, box_w, ch);
            c.fill_round(nb.d2d(), 6.0 * u, t.control)?;
            c.stroke_round(nb.inset(0.5, 0.5).d2d(), 6.0 * u, 1.0, t.control_stroke)?;
            if focused {
                let uh = (2.0 * u).round().max(2.0);
                c.fill_round(rect(nb.x + 2.0 * u, nb.y + nb.h - uh, nb.w - 4.0 * u, uh), uh * 0.5, t.accent)?;
            }
            let dec = Box2::new(nb.x, nb.y, step_w, nb.h);
            let inc = Box2::new(nb.x + nb.w - step_w, nb.y, step_w, nb.h);
            let mid = Box2::new(nb.x + step_w, nb.y, (nb.w - 2.0 * step_w).max(20.0), nb.h);
            let dec_t = Target::RowNumDec(row.id.clone());
            let inc_t = Target::RowNumInc(row.id.clone());
            let edit_t = Target::RowNumEdit(row.id.clone());
            let dec_st = ctrl_state(&dec_t, inp.hover, inp.pressed, enabled);
            if matches!(dec_st, ControlState::Hover | ControlState::Pressed) {
                let bg = if dec_st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
                c.fill_round(dec.inset(2.0, 2.0).d2d(), 4.0 * u, bg)?;
            }
            let inc_st = ctrl_state(&inc_t, inp.hover, inp.pressed, enabled);
            if matches!(inc_st, ControlState::Hover | ControlState::Pressed) {
                let bg = if inc_st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
                c.fill_round(inc.inset(2.0, 2.0).d2d(), 4.0 * u, bg)?;
            }
            c.text("−", dec.d2d(), 14.0 * u, fg, Align::Centre)?;
            c.text("+", inc.d2d(), 14.0 * u, fg, Align::Centre)?;
            if focused && let Some((_, buf, pos)) = inp.focused_text.as_ref() {
                let font_size = 13.0 * u;
                let layout = c.gfx.layout(buf, font_size, Font::Ui)?;
                let (tw, th) = Gfx::layout_metrics(&layout);
                let inner = rect(mid.x + 4.0 * u, mid.y, (mid.w - 8.0 * u).max(4.0), mid.h);
                let tx = inner.left + ((inner.right - inner.left - tw) * 0.5).max(0.0);
                let ty = mid.y + (mid.h - th.max(font_size)) * 0.5;
                let utf16_pos = buf[..(*pos).min(buf.len())].encode_utf16().count() as u32;
                let cx = tx + Gfx::caret_x(&layout, utf16_pos);
                c.push_clip(inner);
                c.text_layout(&layout, tx, ty, fg)?;
                c.fill_rect(rect(cx, mid.y + 6.0 * u, 1.5, mid.h - 12.0 * u), t.accent)?;
                c.pop_clip();
            } else {
                c.text(&shown, mid.d2d(), 12.5 * u, fg, Align::Centre)?;
            }
            if enabled {
                hits.push(Hit { rect: mid, target: edit_t, slider_range: None });
                hits.push(Hit { rect: dec, target: dec_t, slider_range: None });
                hits.push(Hit { rect: inc, target: inc_t, slider_range: None });
            }
            if let Some(unit_row) = &row.unit_choice
                && let Kind::Choice(opts) = &unit_row.kind
            {
                let uval = match unit_row.value(inp.config) {
                    Value::Text(s) => s,
                    _ => String::new(),
                };
                let ulabel =
                    opts.iter().find(|o| !o.heading && o.value == uval).map_or(uval.as_str(), |o| o.label.as_str());
                let ub = Box2::new(val_x + box_w + gap_u, cy, unit_w, ch);
                let ut = Target::RowUnitCombo(unit_row.id.clone());
                let ust = ctrl_state(&ut, inp.hover, inp.pressed, enabled);
                let uopen = inp.flyout.as_ref().is_some_and(|f| f.row_id == unit_row.id && f.is_unit);
                paint_combo_box(c, t, u, ub, ulabel, uopen, ust)?;
                if enabled {
                    hits.push(Hit { rect: ub, target: ut, slider_range: None });
                }
            }
        }
        Kind::Text => {
            let cur = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            let focused = inp.focused_text.as_ref().is_some_and(|(id, _, _)| id == &row.id);
            let (shown, caret) = if focused {
                let (_, buf, pos) =
                    inp.focused_text.as_ref().map_or(("", cur, 0), |(i, b, p)| (i.as_str(), b.as_str(), *p));
                (buf, Some(pos))
            } else {
                (cur, None)
            };
            let suf_w = if row.suffix.is_empty() {
                0.0
            } else {
                let (sw, _) = c.gfx.measure(&row.suffix, 13.0 * u, Font::Ui)?;
                sw.ceil() + 8.0 * u
            };
            let tb = Box2::new(val_x, cy, (val_w - suf_w).max(80.0 * u), ch);
            let target = Target::RowText(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            let fk =
                anim.target(&format!("txt:{}", row.id), if focused { 1.0 } else { 0.0 }, 180, Ease::Standard, inp.now);
            paint_text_box_anim(
                c,
                t,
                u,
                tb,
                TextBoxProps { text: shown, placeholder: "", focused, caret, state: st },
                fk,
            )?;
            if !row.suffix.is_empty() {
                c.text(
                    &row.suffix,
                    rect(tb.x + tb.w + 6.0 * u, cy, (suf_w - 6.0 * u).max(4.0), ch),
                    13.0 * u,
                    t.text_3,
                    Align::Leading,
                )?;
            }
            if enabled {
                hits.push(Hit { rect: tb, target, slider_range: None });
            }
        }
        Kind::Folder => {
            let show_lbl = tr(Key::UiShow, inp.lang);
            let change_lbl = tr(Key::UiChange, inp.lang);
            let (sw, bh) = measure_button(c.gfx, u, show_lbl, false)?;
            let (cw, _) = measure_button(c.gfx, u, change_lbl, false)?;
            let gap = (8.0 * u).round();
            let bb = Box2::new(b.x + b.w - pad - cw, cy, cw, bh);
            let ob = Box2::new(bb.x - gap - sw, cy, sw, bh);
            ctl_left = ob.x;
            let bt = Target::RowBrowse(row.id.clone());
            let ot = Target::RowOpenFolder(row.id.clone());
            let bst = ctrl_state(&bt, inp.hover, inp.pressed, enabled);
            let ost = ctrl_state(&ot, inp.hover, inp.pressed, true);
            paint_button(
                c,
                t,
                u,
                ob,
                ButtonProps { label: show_lbl, icon: None, style: ButtonStyle::Normal, state: ost },
            )?;
            paint_button(
                c,
                t,
                u,
                bb,
                ButtonProps { label: change_lbl, icon: None, style: ButtonStyle::Normal, state: bst },
            )?;
            hits.push(Hit { rect: ob, target: ot, slider_range: None });
            if enabled {
                hits.push(Hit { rect: bb, target: bt, slider_range: None });
            }
        }
        Kind::Info => {
            let text = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            let info_r = rect(val_x, b.y, val_w, b.h);
            c.push_clip(info_r);
            c.text(text, info_r, 13.0 * u, t.text_2, Align::Trailing)?;
            c.pop_clip();
        }
        Kind::Button => {
            let label = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            let (bw, bh) = measure_button(c.gfx, u, label, false)?;
            let bw = bw.min(val_w);
            let bb = Box2::new(b.x + b.w - pad - bw, b.y + (b.h - bh) * 0.5, bw, bh);
            let target = Target::RowButton(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            c.push_clip(bb.d2d());
            paint_button(c, t, u, bb, ButtonProps { label, icon: None, style: ButtonStyle::Normal, state: st })?;
            c.pop_clip();
            if enabled {
                hits.push(Hit { rect: bb, target, slider_range: None });
            }
        }
        Kind::Expander => {
            let open = matches!(val, Value::Bool(true));
            let target = Target::RowExpander(row.id.clone());
            let sz = (14.0 * u).round();
            let icon = if open { crate::icons::CHEVRON_DOWN } else { crate::icons::ADD };
            c.icon(icon, b.x + b.w - pad - sz, b.y + (b.h - sz) * 0.5, sz, t.text_2)?;
            hits.push(Hit { rect: b, target, slider_range: None });
        }
        Kind::Colour { swatches, pairs } => {
            let cur = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            let dot = (20.0 * u).round();
            let gap = (6.0 * u).round();
            let mut sx = b.x + b.w - pad;
            if !pairs.is_empty() {
                for &(a, b_col) in pairs.iter().rev() {
                    sx -= dot;
                    let code = format!(
                        "#{:02x}{:02x}{:02x},#{:02x}{:02x}{:02x}",
                        a[0], a[1], a[2], b_col[0], b_col[1], b_col[2]
                    );
                    let sb = Box2::new(sx, b.y + (b.h - dot) * 0.5, dot, dot);
                    let chosen = cur.eq_ignore_ascii_case(&code);
                    c.gradient(
                        sb.d2d(),
                        dot * 0.5,
                        (sb.x, sb.y),
                        (sb.x + dot, sb.y + dot),
                        &[(0.0, Rgba::rgb8(a)), (1.0, Rgba::rgb8(b_col))],
                    )?;
                    c.stroke_circle(
                        sb.x + dot * 0.5,
                        sb.y + dot * 0.5,
                        dot * 0.5,
                        if chosen { 2.0 } else { 1.0 },
                        if chosen { t.accent } else { t.stroke_strong },
                    )?;
                    if enabled {
                        hits.push(Hit {
                            rect: sb,
                            target: Target::RowSwatch(row.id.clone(), code),
                            slider_range: None,
                        });
                    }
                    sx -= gap;
                }
            } else {
                for &rgb in swatches.iter().rev() {
                    sx -= dot;
                    let code = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                    let sb = Box2::new(sx, b.y + (b.h - dot) * 0.5, dot, dot);
                    let chosen = cur.eq_ignore_ascii_case(&code);
                    c.fill_circle(sb.x + dot * 0.5, sb.y + dot * 0.5, dot * 0.5, Rgba::rgb8(rgb))?;
                    c.stroke_circle(
                        sb.x + dot * 0.5,
                        sb.y + dot * 0.5,
                        dot * 0.5,
                        if chosen { 2.0 } else { 1.0 },
                        if chosen { t.accent } else { t.stroke_strong },
                    )?;
                    if enabled {
                        hits.push(Hit {
                            rect: sb,
                            target: Target::RowSwatch(row.id.clone(), code),
                            slider_range: None,
                        });
                    }
                    sx -= gap;
                }
            }
            ctl_left = sx + gap;
        }
        Kind::Header => {}
    }

    // Preview eye button sits 12 logical px directly left of the actual control.
    if !row.preview.is_empty() {
        let psz = (32.0 * u).round();
        let pb = Box2::new(ctl_left - 12.0 * u - psz, b.y + (b.h - psz) * 0.5, psz, psz);
        let target = Target::RowPreview(row.preview.clone());
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        let pk = anim.target(
            &format!("prev:{}", row.preview),
            if matches!(st, ControlState::Hover | ControlState::Pressed) { 1.0 } else { 0.0 },
            100,
            Ease::Out,
            inp.now,
        );
        if pk > 0.01 {
            let base = if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
            c.fill_round(pb.d2d(), 6.0 * u, base.with_alpha(base.0[3] * pk))?;
        }
        c.icon(crate::icons::EYE, pb.x + 8.0 * u, pb.y + 8.0 * u, 16.0 * u, t.text_2)?;
        hits.push(Hit { rect: pb, target, slider_range: None });
        tip_zones.push((pb, tr(Key::SetPreview, inp.lang).to_owned()));
    }
    Ok(())
}

fn shortcut_group_title(action: ActionId) -> Key {
    match action {
        ActionId::CaptureRegion
        | ActionId::CaptureWindow
        | ActionId::CaptureFullscreen
        | ActionId::CaptureAllMonitors
        | ActionId::CaptureScrolling
        | ActionId::CaptureLastRegion
        | ActionId::CaptureText
        | ActionId::CapturePin => Key::GrpShortcutImages,
        ActionId::RecordToggle
        | ActionId::RecordPause
        | ActionId::RecordRegion
        | ActionId::RecordWindow
        | ActionId::RecordDiscard => Key::GrpShortcutRecording,
        ActionId::ReplayToggle | ActionId::ReplaySave | ActionId::ReplayEdit | ActionId::ReplayWatch => {
            Key::GrpShortcutReplay
        }
        ActionId::OverlayToggle | ActionId::OpenSettings => Key::GrpShortcutOverlay,
    }
}

fn paint_shortcuts(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    (x, mut y, w): (f32, f32, f32),
    (view_top, view_bot): (f32, f32),
    hits: &mut Vec<Hit>,
    tip_zones: &mut Vec<(Box2, String)>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let row_h = (56.0 * u).round();
    if let Some((_, _, msg)) = inp.shortcut_error {
        y = paint_info_bar(c, t, u, x, y, w, msg)?;
        y += 16.0 * u;
    }
    let table = shortcuts::table(inp.config);

    type ShortcutGroup = (Key, Vec<(ActionId, [String; 2])>);
    // Group actions by category (Image captures, Recording, Replay, Overlay).
    let mut groups: Vec<ShortcutGroup> = Vec::new();
    for (action, slots) in table {
        let gkey = shortcut_group_title(action);
        if groups.last().is_none_or(|(k, _)| *k != gkey) {
            groups.push((gkey, Vec::new()));
        }
        if let Some((_, list)) = groups.last_mut() {
            list.push((action, slots));
        }
    }

    for (gi, (gkey, items)) in groups.into_iter().enumerate() {
        if gi > 0 {
            y += 24.0 * u;
        }
        let hp = c.gfx.paragraph(tr(gkey, inp.lang), 13.0 * u, false, w)?;
        c.text_layout(&hp.layout, x, y, t.text_2)?;
        y += hp.height + 8.0 * u;

        let card_h = row_h * items.len() as f32;
        if y + card_h < view_top || y > view_bot {
            y += card_h;
            continue;
        }
        paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
        for (i, (action, slots)) in items.into_iter().enumerate() {
            let rb = Box2::new(x, y + i as f32 * row_h, w, row_h);
            if rb.y + rb.h < view_top || rb.y > view_bot {
                continue;
            }
            if i > 0 {
                c.fill_rect(rect(x, rb.y, w, 1.0), t.stroke)?;
            }
            let label = action_label(action, inp.lang);
            let has_second = !slots[1].is_empty() || inp.recording_shortcut == Some((action, 1));
            let field_w = if has_second { (180.0 * u).round() } else { (220.0 * u).round() };
            let field_h = (32.0 * u).round();
            let add_sz = (32.0 * u).round();
            let right_w = if has_second { field_w * 2.0 + 8.0 * u } else { field_w + 8.0 * u + add_sz };

            let lbl_r = rect(rb.x + pad, rb.y, (rb.w - 2.0 * pad - right_w - 12.0 * u).max(80.0), rb.h);
            c.push_clip(lbl_r);
            c.text(label, lbl_r, 14.0 * u, t.text, Align::Leading)?;
            c.pop_clip();

            let mut fx = rb.x + rb.w - pad;
            if !has_second {
                fx -= add_sz;
                let ab = Box2::new(fx, rb.y + (rb.h - add_sz) * 0.5, add_sz, add_sz);
                let at = Target::ShortcutAdd(action);
                let ast = ctrl_state(&at, inp.hover, inp.pressed, true);
                if ast != ControlState::Idle {
                    c.fill_round(
                        ab.d2d(),
                        6.0 * u,
                        if ast == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover },
                    )?;
                }
                c.icon(crate::icons::ADD, ab.x + 8.0 * u, ab.y + 8.0 * u, 16.0 * u, t.text_2)?;
                hits.push(Hit { rect: ab, target: at, slider_range: None });
                tip_zones.push((ab, tr(Key::UiAddShortcut, inp.lang).to_owned()));
                fx -= 8.0 * u;
            }

            let slot_indices: &[usize] = if has_second { &[1, 0] } else { &[0] };
            for &slot in slot_indices {
                fx -= field_w;
                let fb = Box2::new(fx, rb.y + (rb.h - field_h) * 0.5, field_w, field_h);
                let raw = slots[slot].as_str();
                let is_rec = inp.recording_shortcut == Some((action, slot));
                let slot_err = inp.shortcut_error.filter(|(a, s, _)| *a == action && *s == slot).map(|(_, _, m)| m);
                let warn_tip: Option<&str> = if let Some(msg) = slot_err {
                    Some(msg)
                } else if !raw.is_empty() && inp.taken_shortcuts.iter().any(|tk| shortcuts::same(tk, raw)) {
                    Some(tr(Key::ShortcutTaken, inp.lang))
                } else if !raw.is_empty() && shortcuts::kept_by_windows(raw) {
                    Some(tr(Key::ShortcutWindows, inp.lang))
                } else if inp.print_screen_kept && !raw.is_empty() && shortcuts::same(raw, "PrintScreen") {
                    Some(tr(Key::ShortcutSnipping, inp.lang))
                } else {
                    None
                };
                let is_err = slot_err.is_some();
                let has_warn = warn_tip.is_some();
                let rec_t = Target::ShortcutRecord(action, slot);
                let kst = ctrl_state(&rec_t, inp.hover, inp.pressed, true);

                let fill = if is_rec {
                    t.accent_soft
                } else if kst == ControlState::Pressed {
                    t.control_pressed
                } else if kst == ControlState::Hover {
                    t.control_hover
                } else {
                    t.control
                };
                let border = if is_rec {
                    t.accent
                } else if is_err {
                    t.danger
                } else if has_warn {
                    t.warning
                } else {
                    t.control_stroke
                };
                c.fill_round(fb.d2d(), 6.0 * u, fill)?;
                c.stroke_round(fb.inset(0.5, 0.5).d2d(), 6.0 * u, if is_rec { 1.5 } else { 1.0 }, border)?;

                let shown = if is_rec {
                    if inp.held_chord.is_empty() {
                        tr(Key::UiPressKeys, inp.lang).to_owned()
                    } else {
                        shortcut_label(inp.held_chord, inp.lang)
                    }
                } else if raw.is_empty() {
                    tr(Key::UiNoShortcut, inp.lang).to_owned()
                } else {
                    shortcut_label(raw, inp.lang)
                };
                let text_col = if is_rec {
                    t.accent
                } else if is_err {
                    t.danger
                } else if has_warn {
                    t.warning
                } else if raw.is_empty() {
                    t.text_3
                } else {
                    t.text
                };
                let clear_space = if !raw.is_empty() && !is_rec { 28.0 * u } else { 10.0 * u };
                let chord_r = rect(fb.x + 12.0 * u, fb.y, (fb.w - 12.0 * u - clear_space).max(20.0), fb.h);
                c.push_clip(chord_r);
                c.text(&shown, chord_r, 12.5 * u, text_col, Align::Leading)?;
                c.pop_clip();
                hits.push(Hit { rect: fb, target: rec_t, slider_range: None });
                if let Some(tip) = warn_tip {
                    tip_zones.push((fb, tip.to_owned()));
                }

                if !raw.is_empty() && !is_rec {
                    let cb = Box2::new(fb.x + fb.w - 26.0 * u, fb.y + 4.0 * u, 22.0 * u, fb.h - 8.0 * u);
                    let ct = Target::ShortcutClear(action, slot);
                    let cst = ctrl_state(&ct, inp.hover, inp.pressed, true);
                    let ccol =
                        if matches!(cst, ControlState::Hover | ControlState::Pressed) { t.text } else { t.text_3 };
                    c.icon(crate::icons::DISMISS, cb.x + 5.0 * u, cb.y + (cb.h - 11.0 * u) * 0.5, 11.0 * u, ccol)?;
                    hits.push(Hit { rect: cb, target: ct, slider_range: None });
                }
                fx -= 8.0 * u;
            }
        }
        y += card_h;
    }
    Ok(y)
}

fn paint_update_card(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    x: f32,
    y: f32,
    w: f32,
    hits: &mut Vec<Hit>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (20.0 * u).round();
    let v = inp.update;
    let card_h = (72.0 * u).round();
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;

    let icon = match v.stage {
        UpdateStage::Idle => crate::icons::CHECKMARK_CIRCLE,
        UpdateStage::Failed => crate::icons::ERROR,
        _ => crate::icons::DOWNLOAD,
    };
    let icon_col = match v.stage {
        UpdateStage::Idle => t.success,
        UpdateStage::Failed => t.danger,
        _ => t.text,
    };
    c.icon(icon, x + pad, y + (card_h - 20.0 * u) * 0.5, 20.0 * u, icon_col)?;

    let indeterminate = v.stage == UpdateStage::Checking || (v.stage == UpdateStage::Downloading && v.progress <= 0.0);
    let has_progress = indeterminate || matches!(v.stage, UpdateStage::Downloading | UpdateStage::Restarting);
    let show_btn = !v.action.is_empty()
        && !matches!(v.stage, UpdateStage::Checking | UpdateStage::Downloading | UpdateStage::Restarting);
    let btn_size = if show_btn { Some(measure_button(c.gfx, u, &v.action, false)?) } else { None };
    let right_w = if has_progress {
        160.0 * u
    } else if let Some((bw, _)) = btn_size {
        bw
    } else {
        0.0
    };
    let text_x = x + pad + 32.0 * u;
    let text_w = (w - 2.0 * pad - 32.0 * u - right_w - 14.0 * u).max(80.0);
    c.push_clip(rect(text_x, y + 8.0 * u, text_w, card_h - 16.0 * u));
    c.text(&v.title, rect(text_x, y + 14.0 * u, text_w, 20.0 * u), 14.0 * u, t.text, Align::Leading)?;
    c.text(&v.detail, rect(text_x, y + 36.0 * u, text_w, 18.0 * u), 12.5 * u, t.text_2, Align::Leading)?;
    c.pop_clip();

    if has_progress {
        let bar = Box2::new(x + w - pad - right_w, y + (card_h - 4.0 * u) * 0.5, right_w, 4.0 * u);
        if indeterminate {
            paint_progress_indeterminate(c, t, bar, inp.indeterminate_phase)?;
        } else {
            let target_p = if v.stage == UpdateStage::Restarting { 1.0 } else { v.progress };
            let p = anim.target("upd:prog", target_p, 260, Ease::Out, inp.now);
            paint_progress_bar(c, t, bar, p)?;
        }
    } else if let Some((_, bh)) = btn_size {
        let bb = Box2::new(x + w - pad - right_w, y + (card_h - bh) * 0.5, right_w, bh);
        let style = if matches!(v.stage, UpdateStage::Available | UpdateStage::Ready) {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Normal
        };
        let target = Target::UpdateAction;
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        paint_button(c, t, u, bb, ButtonProps { label: &v.action, icon: None, style, state: st })?;
        hits.push(Hit { rect: bb, target, slider_range: None });
    }
    Ok(y + card_h)
}

fn paint_notes_fold(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    x: f32,
    y: f32,
    w: f32,
    hits: &mut Vec<Hit>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (20.0 * u).round();
    let hdr_h = (52.0 * u).round();
    let k = anim.target("upd:notes", if inp.notes_open { 1.0 } else { 0.0 }, 180, Ease::Standard, inp.now);
    let body_h = if k > 0.01 {
        let full_body_h = measure_notes(c.gfx, u, &inp.update.notes, (w - 52.0 * u - pad).max(60.0))? + 20.0 * u;
        (full_body_h * k).round()
    } else {
        0.0
    };
    let card_h = hdr_h + body_h;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;

    let nb = Box2::new(x, y, w, hdr_h);
    let nt = Target::UpdateNotesToggle;
    let nst = ctrl_state(&nt, inp.hover, inp.pressed, true);
    if matches!(nst, ControlState::Hover | ControlState::Pressed) {
        let bg = if nst == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover };
        c.fill_round(nb.inset(2.0, 2.0).d2d(), 6.0 * u, bg)?;
    }
    c.icon(crate::icons::SPARKLE, x + pad, y + (hdr_h - 16.0 * u) * 0.5, 16.0 * u, t.text_2)?;
    c.text(
        &inp.update.notes_title,
        rect(x + 52.0 * u, y, w - 52.0 * u - 44.0 * u, hdr_h),
        13.5 * u,
        t.text,
        Align::Leading,
    )?;
    c.icon(
        if inp.notes_open { crate::icons::CHEVRON_DOWN } else { crate::icons::ADD },
        x + w - pad - 14.0 * u,
        y + (hdr_h - 14.0 * u) * 0.5,
        14.0 * u,
        t.text_2,
    )?;
    hits.push(Hit { rect: nb, target: nt, slider_range: None });

    if body_h > 2.0 {
        c.push_clip(rect(x, y + hdr_h, w, body_h));
        paint_notes(
            c,
            t,
            u,
            &inp.update.notes,
            x + 52.0 * u,
            y + hdr_h + (2.0 * u).round(),
            (w - 52.0 * u - pad).max(60.0),
        )?;
        c.pop_clip();
    }
    Ok(y + card_h)
}

fn paint_about(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, mut y: f32, w: f32, hits: &mut Vec<Hit>) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();

    // Top identity card: 48×48 Vixeeny logo + "Vixeeny" (18px Bold) + "Version X.Y.Z".
    let top_h = (88.0 * u).round();
    paint_card(c, t, u, Box2::new(x, y, w, top_h))?;
    let logo_sz = (48.0 * u).round();
    if let Some(bmp) = inp.logo {
        c.picture(bmp, rect(x + 20.0 * u, y + (top_h - logo_sz) * 0.5, logo_sz, logo_sz))?;
    }
    let tx = x + 20.0 * u + logo_sz + 16.0 * u;
    let np = c.gfx.paragraph_bold("Vixeeny", 18.0 * u, (w - tx + x - pad).max(80.0))?;
    c.text_layout(&np.layout, tx, y + 20.0 * u, t.text)?;
    let ver = format!("Version {}", inp.version);
    c.text(&ver, rect(tx, y + 46.0 * u, (w - tx + x - pad).max(80.0), 18.0 * u), 13.0 * u, t.text_2, Align::Leading)?;
    y += top_h + 24.0 * u;

    // License / info lines framed cards (`Group` with 8px spacing).
    for line in inp.about_lines {
        let ch = (64.0 * u).round();
        paint_card(c, t, u, Box2::new(x, y, w, ch))?;
        let cw = (w - 2.0 * pad).max(40.0);
        c.push_clip(rect(x + pad, y + 8.0 * u, cw, ch - 16.0 * u));
        c.text(&line.text, rect(x + pad, y + 12.0 * u, cw, 20.0 * u), 14.0 * u, t.text, Align::Leading)?;
        c.text(&line.detail, rect(x + pad, y + 34.0 * u, cw, 16.0 * u), 12.0 * u, t.text_3, Align::Leading)?;
        c.pop_clip();
        y += ch + 8.0 * u;
    }

    // Logs folder framed card with inline "Show" button.
    if let Some(log_dir) = vixeeny_common::paths::log_dir() {
        let ch = (64.0 * u).round();
        paint_card(c, t, u, Box2::new(x, y, w, ch))?;
        let show_lbl = tr(Key::UiShow, inp.lang);
        let (bw, bh) = measure_button(c.gfx, u, show_lbl, true)?;
        let bb = Box2::new(x + w - pad - bw, y + (ch - bh) * 0.5, bw, bh);
        let target = Target::AboutAction("logs");
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        paint_button(
            c,
            t,
            u,
            bb,
            ButtonProps {
                label: show_lbl,
                icon: Some(crate::icons::FOLDER_OPEN),
                style: ButtonStyle::Normal,
                state: st,
            },
        )?;
        hits.push(Hit { rect: bb, target, slider_range: None });
        let cw = (bb.x - (x + pad) - 12.0 * u).max(40.0);
        c.push_clip(rect(x + pad, y + 8.0 * u, cw, ch - 16.0 * u));
        c.text(tr(Key::UiLogs, inp.lang), rect(x + pad, y + 12.0 * u, cw, 20.0 * u), 14.0 * u, t.text, Align::Leading)?;
        c.text(
            &log_dir.display().to_string(),
            rect(x + pad, y + 34.0 * u, cw, 16.0 * u),
            12.0 * u,
            t.text_3,
            Align::Leading,
        )?;
        c.pop_clip();
        y += ch + 24.0 * u;
    }

    // Horizontal row of 3 buttons with icons (`height: 32px`, `14px` font, `16px` icons).
    let actions = [
        ("github", crate::icons::GITHUB, tr(Key::UiGithub, inp.lang)),
        ("licenses", crate::icons::DOCUMENT, tr(Key::UiLicenses, inp.lang)),
        ("report", crate::icons::BUG, tr(Key::UiReport, inp.lang)),
    ];
    let mut bx = x;
    let gap = (8.0 * u).round();
    let bh = (32.0 * u).round();
    for (id, icon, label) in actions {
        let (bw, _) = measure_button(c.gfx, u, label, true)?;
        if bx + bw > x + w && bx > x {
            bx = x;
            y += bh + gap;
        }
        let bb = Box2::new(bx, y, bw, bh);
        let target = Target::AboutAction(id);
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        paint_button(c, t, u, bb, ButtonProps { label, icon: Some(icon), style: ButtonStyle::Normal, state: st })?;
        hits.push(Hit { rect: bb, target, slider_range: None });
        bx += bw + gap;
    }
    y += bh + 12.0 * u;

    if !inp.extra.is_empty() {
        let ep = c.gfx.paragraph(inp.extra, 12.0 * u, false, w)?;
        c.text_layout(&ep.layout, x, y, t.text_2)?;
        y += ep.height + 12.0 * u;
    }

    // This computer (`PcSheet`).
    if !inp.overview.system.is_empty()
        || !inp.overview.gpus.is_empty()
        || !inp.overview.screens.is_empty()
        || !inp.overview.disks.is_empty()
    {
        y += 16.0 * u;
        let hp = c.gfx.paragraph(tr(Key::GrpThisPc, inp.lang), 14.0 * u, true, w)?;
        c.text_layout(&hp.layout, x, y, t.text)?;
        y += hp.height + 8.0 * u;
        y = paint_overview(c, inp, x, y, w)?;
    }
    Ok(y)
}

fn paint_flyout(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    fly: &Flyout,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let k = anim.get("flyout:open", 1.0, inp.now).clamp(0.05, 1.0);
    let item_h = (34.0 * u).round();
    let vis = fly.options.len().min(FLYOUT_MAX_VIS);
    let pad = (6.0 * u).round();
    let full_h = vis as f32 * item_h + 2.0 * pad;
    let menu_h = (full_h * k).max(16.0 * u);
    let rec_label = tr(Key::OptRecommended, inp.lang);
    let (rec_tw, _) = c.gfx.measure(rec_label, 11.0 * u, Font::Ui)?;
    let rec_badge_w = rec_tw.ceil() + 14.0 * u;
    let has_sb = fly.options.len() > vis;
    let sb_pad = if has_sb { 10.0 * u } else { 0.0 };
    let mut max_opt_w = fly.anchor.w.max(160.0 * u);
    for opt in &fly.options {
        if let Ok((tw, _)) = c.gfx.measure(&opt.label, 13.0 * u, Font::Ui) {
            let extra = if opt.recommended { rec_badge_w + 8.0 * u } else { 0.0 };
            // 2*pad (12) + left inset (10) + right reserve (28) = 50, plus 6px slack for DirectWrite overhang.
            max_opt_w = max_opt_w.max((tw + 56.0 * u + extra + sb_pad).ceil());
        }
    }
    let menu_w = max_opt_w.min(inp.w as f32 - 24.0 * u);
    let below_y = fly.anchor.y + fly.anchor.h + 4.0 * u;
    let opens_below = below_y + full_h <= inp.h as f32 - 8.0 * u;
    let my = if opens_below { below_y } else { (fly.anchor.y - 4.0 * u - menu_h).max(8.0 * u) };
    let mx = fly.anchor.x.min((inp.w as f32 - menu_w - 8.0 * u).max(8.0 * u));
    let mb = Box2::new(mx, my, menu_w, menu_h);

    // Absorb clicks on headings, padding, and the scrollbar area so they do not dismiss the flyout.
    hits.push(Hit { rect: mb, target: Target::FlyoutBg, slider_range: None });

    c.shadow(mb.d2d(), 10.0 * u, 20.0 * u, 6.0 * u, Rgba([0.0, 0.0, 0.0, 0.35 * k]))?;
    c.fill_round(mb.d2d(), 10.0 * u, t.flyout)?;
    c.stroke_round(mb.inset(0.5, 0.5).d2d(), 10.0 * u, 1.0, t.stroke_strong)?;

    c.push_round_clip(mb.inset(1.0, 1.0).d2d(), 9.0 * u)?;
    let start = fly.scroll.min(fly.options.len().saturating_sub(vis));
    let item_w = mb.w - 2.0 * pad - sb_pad;
    for (slot, opt) in fly.options.iter().enumerate().skip(start).take(vis) {
        let ib = Box2::new(mb.x + pad, mb.y + pad + (slot - start) as f32 * item_h, item_w, item_h);
        if opt.heading {
            if opt.label.is_empty() {
                c.fill_rect(rect(ib.x + 6.0 * u, ib.y + ib.h * 0.5, ib.w - 12.0 * u, 1.0), t.divider)?;
            } else {
                c.text(
                    &opt.label,
                    rect(ib.x + 10.0 * u, ib.y, ib.w - 20.0 * u, ib.h),
                    11.5 * u,
                    t.text_3,
                    Align::Leading,
                )?;
            }
            continue;
        }
        let target = Target::FlyoutItem(slot);
        let chosen = opt.value == fly.selected;
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if chosen {
            c.fill_round(ib.d2d(), 6.0 * u, t.selected)?;
        } else if st == ControlState::Pressed {
            c.fill_round(ib.d2d(), 6.0 * u, t.subtle_pressed)?;
        } else if st == ControlState::Hover {
            c.fill_round(ib.d2d(), 6.0 * u, t.subtle_hover)?;
        }
        let fg = if opt.caution { t.warning } else { t.text };
        let right_reserve = 28.0 * u + if opt.recommended { rec_badge_w + 8.0 * u } else { 0.0 };
        let opt_r = rect(ib.x + 10.0 * u, ib.y, (ib.w - 10.0 * u - right_reserve).max(20.0), ib.h);
        c.push_clip(opt_r);
        c.text(&opt.label, opt_r, 13.0 * u, fg, Align::Leading)?;
        c.pop_clip();
        if opt.recommended {
            let bh = (18.0 * u).round();
            let bx = ib.x + ib.w - 26.0 * u - rec_badge_w;
            let bb = Box2::new(bx, ib.y + (ib.h - bh) * 0.5, rec_badge_w, bh);
            c.fill_round(bb.d2d(), bh * 0.5, t.accent_soft)?;
            c.text(rec_label, bb.d2d(), 11.0 * u, t.accent, Align::Centre)?;
        }
        if chosen {
            c.icon(
                crate::icons::CHECKMARK,
                ib.x + ib.w - 22.0 * u,
                ib.y + (ib.h - 14.0 * u) * 0.5,
                14.0 * u,
                t.accent,
            )?;
        }
        hits.push(Hit { rect: ib, target, slider_range: None });
    }
    if has_sb {
        let track = Box2::new(mb.x + mb.w - 10.0 * u, mb.y + pad, 8.0 * u, (mb.h - 2.0 * pad).max(10.0));
        paint_scrollbar(
            c,
            t,
            u,
            track,
            ScrollMetrics {
                scroll_y: start as f32 * item_h,
                view_h: vis as f32 * item_h,
                content_h: fly.options.len() as f32 * item_h,
                hover: false,
            },
        )?;
    }
    c.pop_layer();
    Ok(())
}

fn paint_confirm_modal(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    anim: &mut Animator,
    wf: f32,
    hf: f32,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let k = anim.get("modal:open", 1.0, inp.now).clamp(0.0, 1.0);
    c.fill_rect(rect(0.0, 0.0, wf, hf), Rgba([0.0, 0.0, 0.0, 0.4 * k]))?;
    hits.push(Hit { rect: Box2::new(0.0, 0.0, wf, hf), target: Target::ModalBackdrop, slider_range: None });

    let mw = (440.0 * u).min(wf - 48.0 * u);
    let pad = (24.0 * u).round();
    let title = if inp.confirming == 1 {
        tr(Key::UiResetPageTitle, inp.lang).replace("{page}", tr(inp.section.title(), inp.lang))
    } else {
        tr(Key::UiResetAllTitle, inp.lang).to_owned()
    };
    let body = if inp.confirming == 1 { tr(Key::UiResetPageBody, inp.lang) } else { tr(Key::UiResetAllBody, inp.lang) };
    let tp = c.gfx.paragraph(&title, 18.0 * u, true, mw - 2.0 * pad)?;
    let bp = c.gfx.paragraph(body, 14.0 * u, false, mw - 2.0 * pad)?;
    let bh = (34.0 * u).round();
    let mh = pad + tp.height + 12.0 * u + bp.height + 24.0 * u + bh + pad;
    let mx = ((wf - mw) * 0.5).round();
    let my = ((hf - mh) * 0.5 + (1.0 - k) * 10.0 * u).round();
    let mb = Box2::new(mx, my, mw, mh);
    hits.push(Hit { rect: mb, target: Target::ModalCard, slider_range: None });

    c.shadow(mb.d2d(), 10.0 * u, 24.0 * u, 8.0 * u, Rgba([0.0, 0.0, 0.0, 0.35 * k]))?;
    c.fill_round(mb.d2d(), 10.0 * u, t.flyout)?;
    c.stroke_round(mb.inset(0.5, 0.5).d2d(), 10.0 * u, 1.0, t.stroke)?;
    c.text_layout(&tp.layout, mx + pad, my + pad, t.text)?;
    c.text_layout(&bp.layout, mx + pad, my + pad + tp.height + 12.0 * u, t.text_2)?;

    let reset_lbl = tr(Key::UiReset, inp.lang);
    let cancel_lbl = tr(Key::UiCancel, inp.lang);
    let (rw, _) = measure_button(c.gfx, u, reset_lbl, false)?;
    let (cw, _) = measure_button(c.gfx, u, cancel_lbl, false)?;
    let by = my + mh - pad - bh;
    let rb = Box2::new(mx + mw - pad - rw, by, rw, bh);
    let cb = Box2::new(rb.x - 8.0 * u - cw, by, cw, bh);
    let cst = ctrl_state(&Target::ModalCancel, inp.hover, inp.pressed, true);
    let rst = ctrl_state(&Target::ModalConfirm, inp.hover, inp.pressed, true);
    paint_button(c, t, u, cb, ButtonProps { label: cancel_lbl, icon: None, style: ButtonStyle::Normal, state: cst })?;
    paint_button_danger(
        c,
        t,
        u,
        rb,
        ButtonProps { label: reset_lbl, icon: None, style: ButtonStyle::Accent, state: rst },
        true,
    )?;
    hits.push(Hit { rect: cb, target: Target::ModalCancel, slider_range: None });
    hits.push(Hit { rect: rb, target: Target::ModalConfirm, slider_range: None });
    Ok(())
}

fn paint_tooltip(c: &Canvas<'_>, t: &Theme, u: f32, anchor: Box2, text: &str, wf: f32, hf: f32) -> Result<()> {
    let pad_x = (10.0 * u).round();
    let pad_y = (6.0 * u).round();
    let max_w = (320.0 * u).min(wf - 24.0 * u);
    let p = c.gfx.paragraph(text, 12.0 * u, false, max_w - 2.0 * pad_x)?;
    let tw = (p.width + 2.0 * pad_x).ceil();
    let th = (p.height + 2.0 * pad_y).ceil();
    let tx = anchor.x.clamp(8.0 * u, (wf - tw - 8.0 * u).max(8.0 * u));
    let ty = if anchor.y + anchor.h + 6.0 * u + th <= hf - 8.0 * u {
        anchor.y + anchor.h + 6.0 * u
    } else {
        (anchor.y - th - 6.0 * u).max(8.0 * u)
    };
    let tb = Box2::new(tx, ty, tw, th);
    c.shadow(tb.d2d(), 6.0 * u, 12.0 * u, 4.0 * u, Rgba([0.0, 0.0, 0.0, 0.3]))?;
    c.fill_round(tb.d2d(), 6.0 * u, t.flyout)?;
    c.stroke_round(tb.inset(0.5, 0.5).d2d(), 6.0 * u, 1.0, t.stroke_strong)?;
    c.text_layout(&p.layout, tx + pad_x, ty + pad_y, t.text)
}
