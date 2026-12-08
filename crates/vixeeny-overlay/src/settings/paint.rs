// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct2D + DirectWrite layout and painting for the native Settings window.

use std::collections::HashSet;

use vixeeny_common::config::Config;
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_common::ipc::ActionId;
use vixeeny_settings::machine::{Overview, Tile, TileKind};
use vixeeny_settings::{Found, Kind, Opt, Picker, Row, Section, Value};
use windows::core::Result;

use crate::controls::{
    Box2, ButtonProps, ButtonStyle, ControlState, ScrollMetrics, TextBoxProps, measure_button, measure_notes,
    paint_button, paint_card, paint_combo_box, paint_notes, paint_progress_bar, paint_scrollbar, paint_slider,
    paint_text_box, paint_toggle,
};
use crate::gfx::{Align, Canvas, rect};
use crate::theme::{Rgba, Theme};

use super::{Line, UpdateStage, UpdateView, action_label, shortcut_label};

/// Interactive target produced during layout for hit-testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    Nav(Section),
    SearchBox,
    SearchClear,
    SearchHit(Section),
    RowToggle(String),
    RowCombo(String),
    RowUnitCombo(String),
    RowSlider(String),
    RowNumDec(String),
    RowNumInc(String),
    RowText(String),
    RowBrowse(String),
    RowOpenFolder(String),
    RowExpander(String),
    RowButton(String),
    RowPreview(String),
    RowEdge(String, String),
    RowCorner(String, String),
    RowSwatch(String, String),
    FlyoutItem(usize),
    ShortcutRecord(ActionId),
    ShortcutReset(ActionId),
    UpdateAction,
    UpdateNotesToggle,
    AboutAction(&'static str),
}

/// One hit-testable rectangle recorded during painting.
#[derive(Debug, Clone)]
pub(super) struct Hit {
    pub rect: Box2,
    pub target: Target,
    pub slider_range: Option<(i64, i64, i64)>,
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
    pub section: Section,
    pub config: &'a Config,
    pub rows: &'a [Row],
    pub overview: &'a Overview,
    pub search_query: &'a str,
    pub search_focused: bool,
    pub search_caret: usize,
    pub search_hits: &'a [Found],
    pub scroll_y: f32,
    pub hover: &'a Option<Target>,
    pub pressed: &'a Option<Target>,
    pub focused_text: &'a Option<(String, String, usize)>,
    pub flyout: &'a Option<Flyout>,
    pub recording_shortcut: Option<ActionId>,
    pub held_chord: &'a str,
    pub taken_shortcuts: &'a HashSet<String>,
    pub mic_level: f32,
    pub update: &'a UpdateView,
    pub notes_open: bool,
    pub about_lines: &'a [Line],
    pub extra: &'a str,
}

/// Output of a frame paint: hit targets and content height for scrolling.
pub(super) struct PaintOutput {
    pub hits: Vec<Hit>,
    pub flyout_hits: Vec<Hit>,
    pub content_h: f32,
    pub view_h: f32,
}

fn section_icon(s: Section) -> &'static str {
    match s {
        Section::General => crate::icons::SETTINGS,
        Section::Image => crate::icons::IMAGE,
        Section::Recording => crate::icons::VIDEO,
        Section::Replay => crate::icons::HISTORY,
        Section::Shortcuts => crate::icons::KEYBOARD,
        Section::Overlay => crate::icons::LAYER,
        Section::Notifications => crate::icons::SPARKLE,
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

pub(super) fn paint(c: &Canvas<'_>, inp: &PaintInput<'_>) -> Result<PaintOutput> {
    let u = inp.u;
    let t = &inp.t;
    let wf = inp.w as f32;
    let hf = inp.h as f32;
    let mut hits = Vec::with_capacity(64);
    let mut flyout_hits = Vec::new();

    // Window background (Mica veil or opaque).
    c.fill_rect(rect(0.0, 0.0, wf, hf), t.bg)?;

    // Left sidebar.
    let sidebar_w = (224.0 * u).round().min(wf * 0.35);
    c.fill_rect(rect(sidebar_w, 0.0, 1.0, hf), t.divider)?;
    paint_sidebar(c, inp, sidebar_w, &mut hits)?;

    // Right content viewport.
    let content_x = sidebar_w + 1.0;
    let content_w = (wf - content_x).max(200.0);
    let view_box = Box2::new(content_x, 0.0, content_w, hf);
    let pad = (24.0 * u).round();
    let col_w = (content_w - 2.0 * pad - 12.0 * u).min(700.0 * u).max(260.0 * u);
    let col_x = content_x + pad;

    c.push_round_clip(view_box.d2d(), 0.0)?;
    let mut y = pad - inp.scroll_y;

    if !inp.search_query.trim().is_empty() {
        y = paint_search_results(c, inp, col_x, y, col_w, &mut hits)?;
    } else {
        // Section title.
        let title = tr(inp.section.title(), inp.lang);
        let tp = c.gfx.paragraph(title, 22.0 * u, true, col_w)?;
        c.text_layout(&tp.layout, col_x, y, t.text)?;
        y += tp.height + 20.0 * u;

        match inp.section {
            Section::Shortcuts => {
                y = paint_shortcuts(c, inp, col_x, y, col_w, &mut hits)?;
            }
            Section::About => {
                y = paint_about(c, inp, col_x, y, col_w, &mut hits)?;
            }
            Section::Updates => {
                y = paint_update_card(c, inp, col_x, y, col_w, &mut hits)?;
                y += 16.0 * u;
                y = paint_rows(c, inp, col_x, y, col_w, &mut hits)?;
            }
            Section::General => {
                if !inp.overview.system.is_empty()
                    || !inp.overview.gpus.is_empty()
                    || !inp.overview.screens.is_empty()
                    || !inp.overview.disks.is_empty()
                {
                    y = paint_overview(c, inp, col_x, y, col_w)?;
                    y += 16.0 * u;
                }
                y = paint_rows(c, inp, col_x, y, col_w, &mut hits)?;
            }
            _ => {
                y = paint_rows(c, inp, col_x, y, col_w, &mut hits)?;
            }
        }
    }

    let content_h = (y + inp.scroll_y + 32.0 * u).max(hf);
    c.pop_layer();

    paint_scrollbar(
        c,
        t,
        u,
        Box2::new(wf - 10.0 * u, 6.0 * u, 8.0 * u, (hf - 12.0 * u).max(10.0)),
        ScrollMetrics { scroll_y: inp.scroll_y, view_h: hf, content_h, hover: false },
    )?;

    // Floating dropdown flyout menu on top of everything.
    if let Some(fly) = inp.flyout {
        paint_flyout(c, inp, fly, &mut flyout_hits)?;
    }

    Ok(PaintOutput { hits, flyout_hits, content_h, view_h: hf })
}

fn paint_sidebar(c: &Canvas<'_>, inp: &PaintInput<'_>, sidebar_w: f32, hits: &mut Vec<Hit>) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (14.0 * u).round();
    let mut y = (20.0 * u).round();

    // Product title + version.
    let name_p = c.gfx.paragraph("Vixeeny", 16.0 * u, true, sidebar_w - 2.0 * pad)?;
    c.text_layout(&name_p.layout, pad + 4.0 * u, y, t.text)?;
    let ver = format!("v{}", inp.version);
    c.text(
        &ver,
        rect(pad + 80.0 * u, y + 2.0 * u, sidebar_w - pad - 84.0 * u, name_p.height),
        11.0 * u,
        t.text_3,
        Align::Leading,
    )?;
    y += name_p.height + 14.0 * u;

    // Search box.
    let search_h = (32.0 * u).round();
    let search_box = Box2::new(pad, y, sidebar_w - 2.0 * pad, search_h);
    let search_target = Target::SearchBox;
    let s_state = ctrl_state(&search_target, inp.hover, inp.pressed, true);
    paint_text_box(
        c,
        t,
        u,
        search_box,
        TextBoxProps {
            text: inp.search_query,
            placeholder: tr(Key::UiSearch, inp.lang),
            focused: inp.search_focused,
            caret: inp.search_focused.then_some(inp.search_caret),
            state: s_state,
        },
    )?;
    hits.push(Hit { rect: search_box, target: search_target, slider_range: None });
    if !inp.search_query.is_empty() {
        let cb =
            Box2::new(search_box.x + search_box.w - 24.0 * u, search_box.y + 4.0 * u, 20.0 * u, search_box.h - 8.0 * u);
        c.icon(crate::icons::DISMISS, cb.x + 4.0 * u, cb.y + (cb.h - 12.0 * u) * 0.5, 12.0 * u, t.text_2)?;
        hits.push(Hit { rect: cb, target: Target::SearchClear, slider_range: None });
    }
    y += search_h + 14.0 * u;

    // Navigation items.
    let item_h = (36.0 * u).round();
    let item_gap = (2.0 * u).round();
    let has_update_badge = matches!(inp.update.stage, UpdateStage::Available | UpdateStage::Ready);
    for section in Section::ALL {
        let b = Box2::new(pad, y, sidebar_w - 2.0 * pad, item_h);
        let target = Target::Nav(section);
        let active = inp.section == section && inp.search_query.trim().is_empty();
        let state = ctrl_state(&target, inp.hover, inp.pressed, true);
        let bg = if active {
            t.selected
        } else if state == ControlState::Pressed {
            t.subtle_pressed
        } else if state == ControlState::Hover {
            t.subtle_hover
        } else {
            Rgba([0.0; 4])
        };
        if bg.0[3] > 0.0 {
            c.fill_round(b.d2d(), (6.0 * u).round(), bg)?;
        }
        if active {
            c.fill_round(rect(b.x + 2.0 * u, b.y + 8.0 * u, 3.0 * u, b.h - 16.0 * u), 1.5 * u, t.accent)?;
        }
        let icon_sz = (16.0 * u).round();
        let fg = if active { t.text } else { t.text_2 };
        c.icon(section_icon(section), b.x + 12.0 * u, b.y + (b.h - icon_sz) * 0.5, icon_sz, fg)?;
        c.text(
            tr(section.title(), inp.lang),
            rect(b.x + 36.0 * u, b.y, b.w - 48.0 * u, b.h),
            13.0 * u,
            if active { t.text } else { t.text_2 },
            Align::Leading,
        )?;
        if section == Section::Updates && has_update_badge {
            c.fill_circle(b.x + b.w - 12.0 * u, b.y + b.h * 0.5, 4.0 * u, t.accent)?;
        }
        hits.push(Hit { rect: b, target, slider_range: None });
        y += item_h + item_gap;
    }
    Ok(())
}

fn paint_search_results(
    c: &Canvas<'_>,
    inp: &PaintInput<'_>,
    x: f32,
    mut y: f32,
    w: f32,
    hits: &mut Vec<Hit>,
) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let head = c.gfx.paragraph(tr(Key::UiSearchTitle, inp.lang), 20.0 * u, true, w)?;
    c.text_layout(&head.layout, x, y, t.text)?;
    y += head.height + 16.0 * u;

    if inp.search_hits.is_empty() {
        let msg = tr(Key::UiSearchNone, inp.lang).replace("{query}", inp.search_query.trim());
        let empty = c.gfx.paragraph(&msg, 13.0 * u, false, w)?;
        c.text_layout(&empty.layout, x, y, t.text_2)?;
        return Ok(y + empty.height);
    }

    let row_h = (48.0 * u).round();
    let card_h = row_h * inp.search_hits.len() as f32;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
    for (i, hit) in inp.search_hits.iter().enumerate() {
        let rb = Box2::new(x, y + i as f32 * row_h, w, row_h);
        if i > 0 {
            c.fill_rect(rect(x + 14.0 * u, rb.y, w - 28.0 * u, 1.0), t.divider)?;
        }
        let target = Target::SearchHit(hit.section);
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if st == ControlState::Hover {
            c.fill_round(rb.inset(2.0, 2.0).d2d(), (6.0 * u).round(), t.subtle_hover)?;
        }
        c.text(
            &hit.label,
            rect(rb.x + 16.0 * u, rb.y + 6.0 * u, rb.w - 48.0 * u, 20.0 * u),
            13.0 * u,
            t.text,
            Align::Leading,
        )?;
        c.text(
            tr(hit.section.title(), inp.lang),
            rect(rb.x + 16.0 * u, rb.y + 26.0 * u, rb.w - 48.0 * u, 16.0 * u),
            11.5 * u,
            t.text_3,
            Align::Leading,
        )?;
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
    let pad = (12.0 * u).round();
    let icon_area = (34.0 * u).round();
    let ix = b.x + pad;
    let iy = b.y + (b.h - icon_area) * 0.5;
    if tile.kind == TileKind::Screen {
        let aspect = tile.aspect.clamp(0.5, 3.0);
        let (sw, sh) = if aspect >= 1.0 {
            (icon_area, (icon_area / aspect).max(12.0 * u))
        } else {
            ((icon_area * aspect).max(12.0 * u), icon_area)
        };
        let sr = Box2::new(ix + (icon_area - sw) * 0.5, iy + (icon_area - sh) * 0.5, sw, sh);
        c.fill_round(sr.d2d(), 3.0 * u, if tile.primary { t.accent_soft } else { t.control })?;
        c.stroke_round(sr.d2d(), 3.0 * u, 1.5, if tile.primary { t.accent } else { t.stroke_strong })?;
        c.text(&tile.badge, sr.d2d(), 11.0 * u, if tile.primary { t.accent } else { t.text_2 }, Align::Centre)?;
    } else {
        let svg = match tile.kind {
            TileKind::Cpu => crate::icons::CPU,
            TileKind::Gpu => crate::icons::GPU,
            TileKind::Ram => crate::icons::LAYER,
            TileKind::Disk => crate::icons::SAVE,
            TileKind::Screen => crate::icons::DESKTOP,
        };
        let sz = (20.0 * u).round();
        c.icon(svg, ix + (icon_area - sz) * 0.5, iy + (icon_area - sz) * 0.5, sz, t.text_2)?;
    }
    let tx = ix + icon_area + 10.0 * u;
    let tw = (b.x + b.w - pad - tx).max(30.0);
    c.push_round_clip(rect(tx, b.y + 4.0 * u, tw, b.h - 8.0 * u), 2.0)?;
    c.text(&tile.title, rect(tx, b.y + 10.0 * u, tw, 18.0 * u), 13.0 * u, t.text, Align::Leading)?;
    c.text(&tile.detail, rect(tx, b.y + 30.0 * u, tw, 16.0 * u), 11.5 * u, t.text_2, Align::Leading)?;
    if let Some(used) = tile.used {
        paint_progress_bar(c, t, u, Box2::new(tx, b.y + b.h - 12.0 * u, tw, 4.0 * u), used)?;
    }
    c.pop_layer();
    Ok(())
}

fn paint_rows(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, mut y: f32, w: f32, hits: &mut Vec<Hit>) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    // Split rows into groups at each `Kind::Header`.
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
            y += 16.0 * u;
        }
        if let Some(heading) = title {
            let hp = c.gfx.paragraph(heading, 13.0 * u, true, w)?;
            c.text_layout(&hp.layout, x + 4.0 * u, y, t.text_2)?;
            y += hp.height + 8.0 * u;
        }
        let heights: Vec<f32> = items.iter().map(|r| row_height(r, u)).collect();
        let card_h: f32 = heights.iter().sum();
        paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
        let mut ry = y;
        for (ri, (row, rh)) in items.iter().zip(&heights).enumerate() {
            if ri > 0 {
                c.fill_rect(rect(x + 16.0 * u, ry, w - 32.0 * u, 1.0), t.divider)?;
            }
            paint_row(c, inp, row, Box2::new(x, ry, w, *rh), hits)?;
            ry += *rh;
        }
        y += card_h;
    }
    Ok(y)
}

fn row_height(row: &Row, u: f32) -> f32 {
    let base = match (&row.kind, row.picker) {
        (Kind::Choice(_), Picker::Edge | Picker::Corner) => 84.0,
        (Kind::Slider { .. }, _) if row.meter => 68.0,
        (Kind::Colour { .. }, _) => 56.0,
        _ if !row.detail.is_empty() || !row.warning.is_empty() => 60.0,
        _ => 48.0,
    };
    (base * u).round()
}

fn paint_row(c: &Canvas<'_>, inp: &PaintInput<'_>, row: &Row, b: Box2, hits: &mut Vec<Hit>) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let indent = if row.nested { 18.0 * u } else { 0.0 };
    let val_w = (260.0 * u).round().min(b.w * 0.48);
    let enabled = row.enabled();
    let fg = if enabled || row.kind == Kind::Info { t.text } else { t.text_off };

    // Left label (+ optional detail or warning).
    let label_x = b.x + pad + indent;
    let preview_w = if row.preview.is_empty() { 0.0 } else { 32.0 * u };
    let label_w = (b.w - 2.0 * pad - indent - val_w - preview_w - 12.0 * u).max(80.0);
    let has_sub = !row.detail.is_empty() || !row.warning.is_empty();
    let label_y = if has_sub { b.y + 10.0 * u } else { b.y + (b.h - 18.0 * u) * 0.5 };
    c.push_round_clip(rect(label_x, b.y + 2.0 * u, label_w, b.h - 4.0 * u), 2.0)?;
    c.text(&row.label, rect(label_x, label_y, label_w, 18.0 * u), 13.0 * u, fg, Align::Leading)?;
    if !row.warning.is_empty() {
        c.text(
            &row.warning,
            rect(label_x, label_y + 20.0 * u, label_w, 16.0 * u),
            11.5 * u,
            t.warning,
            Align::Leading,
        )?;
    } else if !row.detail.is_empty() {
        c.text(&row.detail, rect(label_x, label_y + 20.0 * u, label_w, 16.0 * u), 11.5 * u, t.text_3, Align::Leading)?;
    }
    c.pop_layer();

    // Optional preview eye button.
    let val_x = b.x + b.w - pad - val_w;
    if !row.preview.is_empty() {
        let pb = Box2::new(val_x - 32.0 * u, b.y + (b.h - 26.0 * u) * 0.5, 26.0 * u, 26.0 * u);
        let target = Target::RowPreview(row.preview.clone());
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if st != ControlState::Idle {
            c.fill_round(
                pb.d2d(),
                6.0 * u,
                if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover },
            )?;
        }
        c.icon(crate::icons::EYE, pb.x + 5.0 * u, pb.y + 5.0 * u, 16.0 * u, t.text_2)?;
        hits.push(Hit { rect: pb, target, slider_range: None });
    }

    let val = row.value(inp.config);
    let ch = (30.0 * u).round();
    let cy = b.y + (b.h - ch) * 0.5;

    match &row.kind {
        Kind::Toggle => {
            let on = matches!(val, Value::Bool(true));
            let tw = (40.0 * u).round();
            let th = (20.0 * u).round();
            let tb = Box2::new(b.x + b.w - pad - tw, b.y + (b.h - th) * 0.5, tw, th);
            let target = Target::RowToggle(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            paint_toggle(c, t, u, tb, on, st)?;
            if enabled {
                hits.push(Hit { rect: tb.inset(-4.0 * u, -6.0 * u), target, slider_range: None });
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
                    let cb = Box2::new(val_x, cy, val_w, ch);
                    let target = Target::RowCombo(row.id.clone());
                    let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
                    let is_open = inp.flyout.as_ref().is_some_and(|f| f.row_id == row.id && !f.is_unit);
                    paint_combo_box(c, t, u, cb, selected_label, is_open, st)?;
                    if enabled {
                        hits.push(Hit { rect: cb, target, slider_range: None });
                    }
                }
                Picker::Edge => {
                    let sw = (112.0 * u).round();
                    let sh = (64.0 * u).round();
                    let sb = Box2::new(b.x + b.w - pad - sw, b.y + (b.h - sh) * 0.5, sw, sh);
                    c.fill_round(sb.d2d(), 6.0 * u, t.bg_deep)?;
                    c.stroke_round(sb.d2d(), 6.0 * u, 1.0, t.stroke_strong)?;
                    let bar = (10.0 * u).round();
                    let edges = [
                        ("left", Box2::new(sb.x + 4.0 * u, sb.y + 10.0 * u, bar, sb.h - 20.0 * u)),
                        ("right", Box2::new(sb.x + sb.w - 4.0 * u - bar, sb.y + 10.0 * u, bar, sb.h - 20.0 * u)),
                        ("top", Box2::new(sb.x + 16.0 * u, sb.y + 4.0 * u, sb.w - 32.0 * u, bar)),
                        ("bottom", Box2::new(sb.x + 16.0 * u, sb.y + sb.h - 4.0 * u - bar, sb.w - 32.0 * u, bar)),
                    ];
                    for (name, eb) in edges {
                        let chosen = cur == name;
                        let target = Target::RowEdge(row.id.clone(), name.into());
                        let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
                        let col = if chosen {
                            t.accent
                        } else if st == ControlState::Hover {
                            t.control_hover
                        } else {
                            t.control_stroke
                        };
                        c.fill_round(eb.d2d(), 3.0 * u, col)?;
                        if enabled {
                            hits.push(Hit { rect: eb, target, slider_range: None });
                        }
                    }
                }
                Picker::Corner => {
                    let sw = (112.0 * u).round();
                    let sh = (64.0 * u).round();
                    let sb = Box2::new(b.x + b.w - pad - sw, b.y + (b.h - sh) * 0.5, sw, sh);
                    c.fill_round(sb.d2d(), 6.0 * u, t.bg_deep)?;
                    c.stroke_round(sb.d2d(), 6.0 * u, 1.0, t.stroke_strong)?;
                    let pw = (24.0 * u).round();
                    let ph = (14.0 * u).round();
                    let places = [
                        ("top_left", sb.x + 6.0 * u, sb.y + 6.0 * u),
                        ("top_center", sb.x + (sb.w - pw) * 0.5, sb.y + 6.0 * u),
                        ("top_right", sb.x + sb.w - pw - 6.0 * u, sb.y + 6.0 * u),
                        ("bottom_left", sb.x + 6.0 * u, sb.y + sb.h - ph - 6.0 * u),
                        ("bottom_center", sb.x + (sb.w - pw) * 0.5, sb.y + sb.h - ph - 6.0 * u),
                        ("bottom_right", sb.x + sb.w - pw - 6.0 * u, sb.y + sb.h - ph - 6.0 * u),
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
                        } else if st == ControlState::Hover {
                            t.control_hover
                        } else {
                            t.control_stroke
                        };
                        c.fill_round(pb.d2d(), 3.0 * u, col)?;
                        if enabled {
                            hits.push(Hit { rect: pb, target, slider_range: None });
                        }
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
            let frac = (n - *min) as f32 / span;
            let mark = row.mark.map(|m| (m - *min) as f32 / span);
            let shown = format_num(n, row);
            let val_txt_w = (72.0 * u).round();
            let slider_w = (val_w - val_txt_w - 8.0 * u).max(60.0 * u);
            let sy = if row.meter { b.y + 10.0 * u } else { cy };
            let sb = Box2::new(val_x, sy, slider_w, ch);
            let target = Target::RowSlider(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            paint_slider(c, t, u, sb, frac, mark, st)?;
            c.text(&shown, rect(val_x + slider_w + 8.0 * u, sy, val_txt_w, ch), 12.5 * u, fg, Align::Trailing)?;
            if row.meter {
                let mb = Box2::new(val_x, sy + ch + 6.0 * u, val_w, 6.0 * u);
                paint_progress_bar(c, t, u, mb, inp.mic_level)?;
            }
            if enabled {
                hits.push(Hit { rect: sb, target, slider_range: Some((*min, *max, *step)) });
            }
        }
        Kind::Number { .. } => {
            let n = match val {
                Value::Int(v) => v,
                _ => 0,
            };
            let shown = format_num(n, row);
            let unit_w = if row.unit_choice.is_some() { (92.0 * u).round() } else { 0.0 };
            let gap_u = if row.unit_choice.is_some() { 6.0 * u } else { 0.0 };
            let box_w = (val_w - unit_w - gap_u).max(90.0 * u);
            let step_w = (28.0 * u).round();
            let nb = Box2::new(val_x, cy, box_w, ch);
            c.fill_round(nb.d2d(), 6.0 * u, t.control)?;
            c.stroke_round(nb.inset(0.5, 0.5).d2d(), 6.0 * u, 1.0, t.control_stroke)?;
            let dec = Box2::new(nb.x, nb.y, step_w, nb.h);
            let inc = Box2::new(nb.x + nb.w - step_w, nb.y, step_w, nb.h);
            let dec_t = Target::RowNumDec(row.id.clone());
            let inc_t = Target::RowNumInc(row.id.clone());
            if ctrl_state(&dec_t, inp.hover, inp.pressed, enabled) == ControlState::Hover {
                c.fill_round(dec.inset(2.0, 2.0).d2d(), 4.0 * u, t.subtle_hover)?;
            }
            if ctrl_state(&inc_t, inp.hover, inp.pressed, enabled) == ControlState::Hover {
                c.fill_round(inc.inset(2.0, 2.0).d2d(), 4.0 * u, t.subtle_hover)?;
            }
            c.text("−", dec.d2d(), 14.0 * u, fg, Align::Centre)?;
            c.text("+", inc.d2d(), 14.0 * u, fg, Align::Centre)?;
            c.text(&shown, rect(nb.x + step_w, nb.y, nb.w - 2.0 * step_w, nb.h), 12.5 * u, fg, Align::Centre)?;
            if enabled {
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
            let tb = Box2::new(val_x, cy, val_w, ch);
            let target = Target::RowText(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, enabled);
            paint_text_box(c, t, u, tb, TextBoxProps { text: shown, placeholder: "", focused, caret, state: st })?;
            if enabled {
                hits.push(Hit { rect: tb, target, slider_range: None });
            }
        }
        Kind::Folder => {
            let cur = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            let open_w = ch;
            let browse_w = (32.0 * u).round();
            let text_w = (val_w - open_w - browse_w - 8.0 * u).max(80.0 * u);
            let tb = Box2::new(val_x, cy, text_w, ch);
            paint_text_box(
                c,
                t,
                u,
                tb,
                TextBoxProps { text: cur, placeholder: "", focused: false, caret: None, state: ControlState::Idle },
            )?;
            let bb = Box2::new(val_x + text_w + 4.0 * u, cy, browse_w, ch);
            let ob = Box2::new(bb.x + browse_w + 4.0 * u, cy, open_w, ch);
            let bt = Target::RowBrowse(row.id.clone());
            let ot = Target::RowOpenFolder(row.id.clone());
            let bst = ctrl_state(&bt, inp.hover, inp.pressed, enabled);
            let ost = ctrl_state(&ot, inp.hover, inp.pressed, true);
            paint_button(c, t, u, bb, ButtonProps { label: "…", icon: None, style: ButtonStyle::Normal, state: bst })?;
            paint_button(
                c,
                t,
                u,
                ob,
                ButtonProps {
                    label: "",
                    icon: Some(crate::icons::FOLDER_OPEN),
                    style: ButtonStyle::Normal,
                    state: ost,
                },
            )?;
            if enabled {
                hits.push(Hit { rect: bb, target: bt, slider_range: None });
            }
            hits.push(Hit { rect: ob, target: ot, slider_range: None });
        }
        Kind::Info => {
            let text = match &val {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            c.text(text, rect(val_x, b.y, val_w, b.h), 12.5 * u, t.text_2, Align::Trailing)?;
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
            paint_button(c, t, u, bb, ButtonProps { label, icon: None, style: ButtonStyle::Normal, state: st })?;
            if enabled {
                hits.push(Hit { rect: bb, target, slider_range: None });
            }
        }
        Kind::Expander => {
            let open = matches!(val, Value::Bool(true));
            let target = Target::RowExpander(row.id.clone());
            let st = ctrl_state(&target, inp.hover, inp.pressed, true);
            if st == ControlState::Hover {
                c.fill_round(b.inset(2.0, 2.0).d2d(), 6.0 * u, t.subtle_hover)?;
            }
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
            for &(a, b_col) in pairs.iter().rev().take(5) {
                sx -= dot;
                let code =
                    format!("#{:02x}{:02x}{:02x},#{:02x}{:02x}{:02x}", a[0], a[1], a[2], b_col[0], b_col[1], b_col[2]);
                let sb = Box2::new(sx, b.y + (b.h - dot) * 0.5, dot, dot);
                let chosen = cur.eq_ignore_ascii_case(&code);
                c.fill_circle(sb.x + dot * 0.5, sb.y + dot * 0.5, dot * 0.5, Rgba::rgb8(a))?;
                c.fill_circle(sb.x + dot * 0.62, sb.y + dot * 0.62, dot * 0.3, Rgba::rgb8(b_col))?;
                c.stroke_circle(
                    sb.x + dot * 0.5,
                    sb.y + dot * 0.5,
                    dot * 0.5,
                    if chosen { 2.0 } else { 1.0 },
                    if chosen { t.accent } else { t.stroke_strong },
                )?;
                if enabled {
                    hits.push(Hit { rect: sb, target: Target::RowSwatch(row.id.clone(), code), slider_range: None });
                }
                sx -= gap;
            }
            for &rgb in swatches.iter().rev().take(6) {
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
                    hits.push(Hit { rect: sb, target: Target::RowSwatch(row.id.clone(), code), slider_range: None });
                }
                sx -= gap;
            }
        }
        Kind::Header => {}
    }
    Ok(())
}

fn format_num(n: i64, row: &Row) -> String {
    if n == 0 && !row.zero.is_empty() {
        return row.zero.clone();
    }
    if row.unit.is_empty() { n.to_string() } else { format!("{n} {}", row.unit) }
}

fn paint_shortcuts(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, y: f32, w: f32, hits: &mut Vec<Hit>) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let row_h = (48.0 * u).round();
    let card_h = row_h * ActionId::ALL.len() as f32;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;

    for (i, action) in ActionId::ALL.iter().copied().enumerate() {
        let rb = Box2::new(x, y + i as f32 * row_h, w, row_h);
        if i > 0 {
            c.fill_rect(rect(x + pad, rb.y, w - 2.0 * pad, 1.0), t.divider)?;
        }
        let label = action_label(action, inp.lang);
        let raw_owned = inp
            .config
            .hotkeys
            .bindings()
            .into_iter()
            .find(|(a, _)| *a == action)
            .and_then(|(_, keys)| keys.first().cloned())
            .unwrap_or_default();
        let raw = raw_owned.as_str();
        let is_rec = inp.recording_shortcut == Some(action);
        let taken = !raw.is_empty() && inp.taken_shortcuts.contains(raw);

        c.text(label, rect(rb.x + pad, rb.y, rb.w - 280.0 * u, rb.h), 13.0 * u, t.text, Align::Leading)?;

        let reset_sz = (28.0 * u).round();
        let reset_box = Box2::new(rb.x + rb.w - pad - reset_sz, rb.y + (rb.h - reset_sz) * 0.5, reset_sz, reset_sz);
        let reset_t = Target::ShortcutReset(action);
        let rst = ctrl_state(&reset_t, inp.hover, inp.pressed, true);
        if rst != ControlState::Idle {
            c.fill_round(
                reset_box.d2d(),
                6.0 * u,
                if rst == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover },
            )?;
        }
        c.icon(crate::icons::ARROW_RESET, reset_box.x + 6.0 * u, reset_box.y + 6.0 * u, 16.0 * u, t.text_2)?;
        hits.push(Hit { rect: reset_box, target: reset_t, slider_range: None });

        let key_w = (196.0 * u).round();
        let key_h = (30.0 * u).round();
        let key_box = Box2::new(reset_box.x - 8.0 * u - key_w, rb.y + (rb.h - key_h) * 0.5, key_w, key_h);
        let rec_t = Target::ShortcutRecord(action);
        let kst = ctrl_state(&rec_t, inp.hover, inp.pressed, true);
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
        let fill = if is_rec {
            t.accent_soft
        } else if kst == ControlState::Hover {
            t.control_hover
        } else {
            t.control
        };
        let border = if is_rec {
            t.accent
        } else if taken {
            t.warning
        } else {
            t.control_stroke
        };
        c.fill_round(key_box.d2d(), 6.0 * u, fill)?;
        c.stroke_round(key_box.inset(0.5, 0.5).d2d(), 6.0 * u, if is_rec { 1.5 } else { 1.0 }, border)?;
        let text_col = if is_rec {
            t.accent
        } else if taken {
            t.warning
        } else if raw.is_empty() {
            t.text_3
        } else {
            t.text
        };
        c.text(&shown, key_box.d2d(), 12.0 * u, text_col, Align::Centre)?;
        hits.push(Hit { rect: key_box, target: rec_t, slider_range: None });
    }
    Ok(y + card_h)
}

fn paint_update_card(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, y: f32, w: f32, hits: &mut Vec<Hit>) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();
    let v = inp.update;

    let has_progress = matches!(v.stage, UpdateStage::Downloading | UpdateStage::Restarting);
    let has_notes = !v.notes.is_empty();
    let top_h = if has_progress { 92.0 * u } else { 74.0 * u };
    let notes_hdr_h = if has_notes { 44.0 * u } else { 0.0 };
    let notes_body_h = if has_notes && inp.notes_open {
        measure_notes(c.gfx, u, &v.notes, (w - 2.0 * pad).max(60.0))? + 16.0 * u
    } else {
        0.0
    };
    let card_h = top_h + notes_hdr_h + notes_body_h;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;

    let icon = match v.stage {
        UpdateStage::Idle => crate::icons::CHECKMARK_CIRCLE,
        UpdateStage::Failed => crate::icons::ERROR,
        _ => crate::icons::DOWNLOAD,
    };
    let icon_col = match v.stage {
        UpdateStage::Idle => t.success,
        UpdateStage::Failed => t.danger,
        _ => t.accent,
    };
    c.icon(icon, x + pad, y + 20.0 * u, 22.0 * u, icon_col)?;

    let btn_w = if v.action.is_empty() { 0.0 } else { measure_button(c.gfx, u, &v.action, false)?.0 };
    let text_x = x + pad + 34.0 * u;
    let text_w = (w - 2.0 * pad - 34.0 * u - btn_w - 12.0 * u).max(80.0);
    c.text(&v.title, rect(text_x, y + 14.0 * u, text_w, 20.0 * u), 14.0 * u, t.text, Align::Leading)?;
    c.text(&v.detail, rect(text_x, y + 36.0 * u, text_w, 18.0 * u), 12.0 * u, t.text_2, Align::Leading)?;

    if !v.action.is_empty() {
        let (_, bh) = measure_button(c.gfx, u, &v.action, false)?;
        let bb = Box2::new(x + w - pad - btn_w, y + (top_h - bh) * 0.5, btn_w, bh);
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

    if has_progress {
        paint_progress_bar(c, t, u, Box2::new(x + pad, y + top_h - 14.0 * u, w - 2.0 * pad, 4.0 * u), v.progress)?;
    }

    if has_notes {
        let ny = y + top_h;
        c.fill_rect(rect(x + pad, ny, w - 2.0 * pad, 1.0), t.divider)?;
        let nb = Box2::new(x, ny, w, notes_hdr_h);
        let nt = Target::UpdateNotesToggle;
        if ctrl_state(&nt, inp.hover, inp.pressed, true) == ControlState::Hover {
            c.fill_round(nb.inset(2.0, 2.0).d2d(), 6.0 * u, t.subtle_hover)?;
        }
        c.icon(crate::icons::SPARKLE, x + pad, ny + (notes_hdr_h - 16.0 * u) * 0.5, 16.0 * u, t.text_2)?;
        c.text(
            &v.notes_title,
            rect(x + pad + 26.0 * u, ny, w - 2.0 * pad - 48.0 * u, notes_hdr_h),
            13.0 * u,
            t.text,
            Align::Leading,
        )?;
        c.icon(
            if inp.notes_open { crate::icons::CHEVRON_DOWN } else { crate::icons::ADD },
            x + w - pad - 14.0 * u,
            ny + (notes_hdr_h - 14.0 * u) * 0.5,
            14.0 * u,
            t.text_2,
        )?;
        hits.push(Hit { rect: nb, target: nt, slider_range: None });
        if inp.notes_open {
            paint_notes(c, t, u, &v.notes, x + pad, ny + notes_hdr_h + 4.0 * u, (w - 2.0 * pad).max(60.0))?;
        }
    }
    Ok(y + card_h)
}

fn paint_about(c: &Canvas<'_>, inp: &PaintInput<'_>, x: f32, mut y: f32, w: f32, hits: &mut Vec<Hit>) -> Result<f32> {
    let u = inp.u;
    let t = &inp.t;
    let pad = (16.0 * u).round();

    // Version card.
    let top_h = (64.0 * u).round();
    paint_card(c, t, u, Box2::new(x, y, w, top_h))?;
    c.text("Vixeeny", rect(x + pad, y + 12.0 * u, w - 2.0 * pad, 20.0 * u), 15.0 * u, t.text, Align::Leading)?;
    c.text(
        &format!("v{}", inp.version),
        rect(x + pad, y + 34.0 * u, w - 2.0 * pad, 18.0 * u),
        12.5 * u,
        t.text_2,
        Align::Leading,
    )?;
    y += top_h + 16.0 * u;

    // Action links card.
    let actions = [
        ("github", crate::icons::GITHUB, tr(Key::UiGithub, inp.lang)),
        ("report", crate::icons::BUG, tr(Key::UiReport, inp.lang)),
        ("licenses", crate::icons::DOCUMENT, tr(Key::UiLicenses, inp.lang)),
        ("logs", crate::icons::FOLDER_OPEN, tr(Key::UiLogs, inp.lang)),
    ];
    let row_h = (46.0 * u).round();
    let card_h = row_h * actions.len() as f32;
    paint_card(c, t, u, Box2::new(x, y, w, card_h))?;
    for (i, (id, icon, label)) in actions.iter().enumerate() {
        let rb = Box2::new(x, y + i as f32 * row_h, w, row_h);
        if i > 0 {
            c.fill_rect(rect(x + pad, rb.y, w - 2.0 * pad, 1.0), t.divider)?;
        }
        let target = Target::AboutAction(id);
        let st = ctrl_state(&target, inp.hover, inp.pressed, true);
        if st != ControlState::Idle {
            c.fill_round(
                rb.inset(2.0, 2.0).d2d(),
                6.0 * u,
                if st == ControlState::Pressed { t.subtle_pressed } else { t.subtle_hover },
            )?;
        }
        c.icon(icon, x + pad, rb.y + (row_h - 16.0 * u) * 0.5, 16.0 * u, t.text_2)?;
        c.text(
            label,
            rect(x + pad + 28.0 * u, rb.y, w - 2.0 * pad - 56.0 * u, row_h),
            13.0 * u,
            t.text,
            Align::Leading,
        )?;
        c.icon(crate::icons::OPEN, x + w - pad - 14.0 * u, rb.y + (row_h - 14.0 * u) * 0.5, 14.0 * u, t.text_3)?;
        hits.push(Hit { rect: rb, target, slider_range: None });
    }
    y += card_h + 12.0 * u;

    if !inp.extra.is_empty() {
        let ep = c.gfx.paragraph(inp.extra, 12.5 * u, false, w)?;
        c.text_layout(&ep.layout, x + 4.0 * u, y, t.text_2)?;
        y += ep.height + 12.0 * u;
    }

    if !inp.about_lines.is_empty() {
        let lh = (48.0 * u).round();
        let ch = lh * inp.about_lines.len() as f32;
        paint_card(c, t, u, Box2::new(x, y, w, ch))?;
        for (i, line) in inp.about_lines.iter().enumerate() {
            let ry = y + i as f32 * lh;
            if i > 0 {
                c.fill_rect(rect(x + pad, ry, w - 2.0 * pad, 1.0), t.divider)?;
            }
            c.text(&line.text, rect(x + pad, ry + 6.0 * u, w - 2.0 * pad, 18.0 * u), 13.0 * u, t.text, Align::Leading)?;
            c.text(
                &line.detail,
                rect(x + pad, ry + 26.0 * u, w - 2.0 * pad, 16.0 * u),
                11.5 * u,
                t.text_3,
                Align::Leading,
            )?;
        }
        y += ch;
    }
    Ok(y)
}

fn paint_flyout(c: &Canvas<'_>, inp: &PaintInput<'_>, fly: &Flyout, hits: &mut Vec<Hit>) -> Result<()> {
    let u = inp.u;
    let t = &inp.t;
    let item_h = (32.0 * u).round();
    let max_vis = 9usize;
    let vis = fly.options.len().min(max_vis);
    let pad = (6.0 * u).round();
    let menu_h = vis as f32 * item_h + 2.0 * pad;
    let menu_w = fly.anchor.w.max(180.0 * u);
    let below_y = fly.anchor.y + fly.anchor.h + 4.0 * u;
    let my = if below_y + menu_h <= inp.h as f32 - 8.0 * u {
        below_y
    } else {
        (fly.anchor.y - menu_h - 4.0 * u).max(8.0 * u)
    };
    let mx = fly.anchor.x.min((inp.w as f32 - menu_w - 8.0 * u).max(8.0 * u));
    let mb = Box2::new(mx, my, menu_w, menu_h);

    c.shadow(mb.d2d(), 10.0 * u, 16.0 * u, 4.0 * u, Rgba([0.0, 0.0, 0.0, 0.35]))?;
    c.fill_round(mb.d2d(), 10.0 * u, t.flyout)?;
    c.stroke_round(mb.inset(0.5, 0.5).d2d(), 10.0 * u, 1.0, t.stroke_strong)?;

    let start = fly.scroll.min(fly.options.len().saturating_sub(vis));
    for (slot, opt) in fly.options.iter().enumerate().skip(start).take(vis) {
        let ib = Box2::new(mb.x + pad, mb.y + pad + (slot - start) as f32 * item_h, mb.w - 2.0 * pad, item_h);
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
        } else if st == ControlState::Hover {
            c.fill_round(ib.d2d(), 6.0 * u, t.subtle_hover)?;
        }
        let fg = if opt.caution { t.warning } else { t.text };
        c.text(&opt.label, rect(ib.x + 10.0 * u, ib.y, ib.w - 28.0 * u, ib.h), 13.0 * u, fg, Align::Leading)?;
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
    Ok(())
}
