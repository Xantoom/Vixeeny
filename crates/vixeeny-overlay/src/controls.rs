// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared Direct2D / DirectWrite UI controls for Vixeeny's native windows (scroll panel, what's new, settings, and
//! overlays), using the exact design tokens of [`crate::theme::Theme`].

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::core::Result;

use crate::gfx::{Align, Canvas, Font, Gfx, rect};
use crate::theme::{Rgba, Theme};

/// Rectangle hit-testing helper in physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Box2 {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Box2 {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn d2d(self) -> D2D_RECT_F {
        rect(self.x, self.y, self.w, self.h)
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        (x1 > x0 && y1 > y0).then(|| Self::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// Interactive state of a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlState {
    #[default]
    Idle,
    Hover,
    Pressed,
    Disabled,
}

/// Visual kind of a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonStyle {
    #[default]
    Normal,
    Accent,
    Subtle,
}

/// One line of parsed Markdown release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteKind {
    Text,
    Heading,
    Item { level: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteLine {
    pub kind: NoteKind,
    pub text: String,
}

/// Paints a card container.
pub fn paint_card(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2) -> Result<()> {
    let r = (8.0 * u).round();
    c.fill_round(b.d2d(), r, t.card)?;
    c.stroke_round(b.inset(0.5, 0.5).d2d(), r, 1.0, t.stroke)
}

/// Measures a standard button (padding 14×8 logical px, optional 16px icon, min height 32px).
pub fn measure_button(gfx: &Gfx, u: f32, label: &str, has_icon: bool) -> Result<(f32, f32)> {
    let (tw, _) = gfx.measure(label, 14.0 * u, Font::Ui)?;
    let icon = if has_icon { (16.0 + 8.0) * u } else { 0.0 };
    let w = (tw + icon + 28.0 * u).ceil().max((32.0 * u).ceil());
    let h = (32.0 * u).round();
    Ok((w, h))
}

/// Parameters for [`paint_button`].
pub struct ButtonProps<'a> {
    pub label: &'a str,
    pub icon: Option<&'static str>,
    pub style: ButtonStyle,
    pub state: ControlState,
}

/// Paints a push button, with optional danger styling.
pub fn paint_button_danger(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, p: ButtonProps<'_>, danger: bool) -> Result<()> {
    let ButtonProps { label, icon, style, state } = p;
    let radius = (6.0 * u).round();
    let (fill, stroke, fg) = if danger && style == ButtonStyle::Accent {
        let base = Rgba::hex(0xc42b1c, 255);
        let fill = match state {
            ControlState::Disabled => t.control,
            ControlState::Pressed => base.darker(0.25),
            ControlState::Hover => base.darker(0.1),
            ControlState::Idle => base,
        };
        (fill, None, if state == ControlState::Disabled { t.text_off } else { Rgba::hex(0xffffff, 255) })
    } else if danger {
        let (fill, stroke) = match state {
            ControlState::Disabled => (t.control, Some(t.control_stroke)),
            ControlState::Pressed => (t.control_pressed, Some(t.control_stroke)),
            ControlState::Hover => (t.control_hover, Some(t.control_stroke)),
            ControlState::Idle => (t.control, Some(t.control_stroke)),
        };
        (fill, stroke, if state == ControlState::Disabled { t.text_off } else { t.danger })
    } else {
        match style {
            ButtonStyle::Accent => match state {
                ControlState::Disabled => (t.control, None, t.text_off),
                ControlState::Pressed => (t.accent_pressed, None, t.on_accent),
                ControlState::Hover => (t.accent_hover, None, t.on_accent),
                ControlState::Idle => (t.accent, None, t.on_accent),
            },
            ButtonStyle::Normal => match state {
                ControlState::Disabled => (t.control, Some(t.control_stroke), t.text_off),
                ControlState::Pressed => (t.control_pressed, Some(t.control_stroke), t.text),
                ControlState::Hover => (t.control_hover, Some(t.control_stroke), t.text),
                ControlState::Idle => (t.control, Some(t.control_stroke), t.text),
            },
            ButtonStyle::Subtle => match state {
                ControlState::Disabled => (Rgba([0.0; 4]), None, t.text_off),
                ControlState::Pressed => (t.subtle_pressed, None, t.text),
                ControlState::Hover => (t.subtle_hover, None, t.text),
                ControlState::Idle => (Rgba([0.0; 4]), None, t.text_2),
            },
        }
    };
    if fill.0[3] > 0.0 {
        c.fill_round(b.d2d(), radius, fill)?;
    }
    if let Some(stroke) = stroke {
        c.stroke_round(b.inset(0.5, 0.5).d2d(), radius, 1.0, stroke)?;
    }
    let font_size = 14.0 * u;
    if let Some(svg) = icon {
        let icon_sz = (16.0 * u).round();
        if label.is_empty() {
            c.icon(svg, b.x + (b.w - icon_sz) * 0.5, b.y + (b.h - icon_sz) * 0.5, icon_sz, fg)?;
        } else {
            let gap = 8.0 * u;
            let (tw, _) = c.gfx.measure(label, font_size, Font::Ui)?;
            let total = icon_sz + gap + tw;
            let x0 = b.x + (b.w - total) * 0.5;
            let iy = b.y + (b.h - icon_sz) * 0.5;
            c.icon(svg, x0, iy, icon_sz, fg)?;
            c.text(label, rect(x0 + icon_sz + gap, b.y, tw + 4.0 * u, b.h), font_size, fg, Align::Leading)?;
        }
    } else {
        c.text(label, b.d2d(), font_size, fg, Align::Centre)?;
    }
    Ok(())
}

/// Paints a push button.
pub fn paint_button(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, p: ButtonProps<'_>) -> Result<()> {
    paint_button_danger(c, t, u, b, p, false)
}

/// Paints an animated Windows 11-style pill toggle (`progress` in `0.0..=1.0`, `0` = off, `1` = on).
pub fn paint_toggle_anim(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, progress: f32, state: ControlState) -> Result<()> {
    let p = progress.clamp(0.0, 1.0);
    let radius = b.h * 0.5;
    let (track, border, knob) = if state == ControlState::Disabled {
        (t.control, Some(t.control_stroke), t.text_off)
    } else {
        let off_fill = match state {
            ControlState::Pressed => t.control_pressed,
            ControlState::Hover => t.control_hover,
            _ => t.control,
        };
        let on_fill = match state {
            ControlState::Pressed => t.accent_pressed,
            ControlState::Hover => t.accent_hover,
            _ => t.accent,
        };
        let track = off_fill.lerp(on_fill, p);
        let border = (p < 0.99).then_some(t.stroke_strong.with_alpha(t.stroke_strong.0[3] * (1.0 - p)));
        let knob = t.text_2.lerp(t.on_accent, p);
        (track, border, knob)
    };
    c.fill_round(b.d2d(), radius, track)?;
    if let Some(border) = border {
        c.stroke_round(b.inset(0.5, 0.5).d2d(), radius, 1.0, border)?;
    }
    let knob_h = match state {
        ControlState::Hover => 13.0 * u,
        ControlState::Pressed => 12.0 * u,
        _ => 12.0 * u,
    };
    let knob_w = if state == ControlState::Pressed { 16.0 * u } else { knob_h };
    let pad = 4.0 * u;
    let x_off = b.x + pad;
    let x_on = b.x + b.w - pad - knob_w;
    let kx = x_off + (x_on - x_off) * p;
    let ky = b.y + (b.h - knob_h) * 0.5;
    c.fill_round(rect(kx, ky, knob_w, knob_h), knob_h * 0.5, knob)
}

/// Paints a Windows 11-style pill toggle (40×20 logical px).
pub fn paint_toggle(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, on: bool, state: ControlState) -> Result<()> {
    paint_toggle_anim(c, t, u, b, if on { 1.0 } else { 0.0 }, state)
}

/// Paints a horizontal progress bar (4 logical px high).
pub fn paint_progress_bar(c: &Canvas<'_>, t: &Theme, b: Box2, fraction: f32) -> Result<()> {
    let r = b.h * 0.5;
    c.fill_round(b.d2d(), r, t.control)?;
    let w = (b.w * fraction.clamp(0.0, 1.0)).max(if fraction > 0.0 { b.h } else { 0.0 });
    if w > 0.0 {
        c.fill_round(rect(b.x, b.y, w, b.h), r, t.accent)?;
    }
    Ok(())
}

/// Paints an indeterminate horizontal progress bar with a sliding highlight (`phase` in `0.0..1.0`).
pub fn paint_progress_indeterminate(c: &Canvas<'_>, t: &Theme, b: Box2, phase: f32) -> Result<()> {
    let r = b.h * 0.5;
    c.fill_round(b.d2d(), r, t.control)?;
    let seg_w = (b.w * 0.35).max(b.h);
    let p = phase.rem_euclid(1.0);
    // Smooth cubic ease-in-out so the bar glides gently across the track.
    let eased = if p < 0.5 { 4.0 * p * p * p } else { 1.0 - (-2.0 * p + 2.0).powi(3) * 0.5 };
    let sx = b.x - seg_w + (b.w + seg_w) * eased;
    c.push_clip(b.d2d());
    c.fill_round(rect(sx, b.y, seg_w, b.h), r, t.accent)?;
    c.pop_clip();
    Ok(())
}

/// Parameters for [`paint_slider_anim`].
pub struct SliderProps {
    pub fraction: f32,
    pub mark: Option<f32>,
    pub thumb_k: f32,
    pub state: ControlState,
}

/// Paints a horizontal slider with track, filled portion, optional default mark, and smoothly animated thumb.
pub fn paint_slider_anim(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, p: SliderProps) -> Result<()> {
    let SliderProps { fraction, mark, thumb_k, state } = p;
    let frac = fraction.clamp(0.0, 1.0);
    let thumb_r = (7.5 + 0.8 * thumb_k) * u;
    let track_h = (4.0 * u).round().max(2.0);
    let track_x = b.x + 8.5 * u;
    let track_w = (b.w - 17.0 * u).max(1.0);
    let cy = b.y + b.h * 0.5;
    let ty = cy - track_h * 0.5;
    c.fill_round(rect(track_x, ty, track_w, track_h), track_h * 0.5, t.control_stroke)?;
    let accent = if state == ControlState::Disabled { t.text_off } else { t.accent };
    if frac > 0.0 {
        c.fill_round(rect(track_x, ty, track_w * frac, track_h), track_h * 0.5, accent)?;
    }
    if let Some(mf) = mark {
        let mx = track_x + track_w * mf.clamp(0.0, 1.0);
        c.fill_rect(rect(mx - 1.0, cy - 5.0 * u, 2.0, 10.0 * u), t.text_3)?;
    }
    let cx = track_x + track_w * frac;
    c.fill_circle(cx, cy, thumb_r, t.flyout)?;
    c.stroke_circle(cx, cy, thumb_r, 1.0, t.stroke_strong)?;
    let inner = (4.5 - 1.0 * if state == ControlState::Pressed { 1.0 } else { 0.0 } + 0.6 * thumb_k) * u;
    c.fill_circle(cx, cy, inner, accent)
}

/// Paints a horizontal slider with track, filled portion, optional default mark, and thumb.
pub fn paint_slider(
    c: &Canvas<'_>,
    t: &Theme,
    u: f32,
    b: Box2,
    fraction: f32,
    mark: Option<f32>,
    state: ControlState,
) -> Result<()> {
    let thumb_k = match state {
        ControlState::Hover => 1.0,
        ControlState::Pressed => -0.5,
        _ => 0.0,
    };
    paint_slider_anim(c, t, u, b, SliderProps { fraction, mark, thumb_k, state })
}

/// Scroll state for [`paint_scrollbar`].
pub struct ScrollMetrics {
    pub scroll_y: f32,
    pub view_h: f32,
    pub content_h: f32,
    pub hover: bool,
}

/// Computes the scrollbar thumb `(y, h)` inside `track`, or `None` if no scrollbar is needed.
pub fn scrollbar_thumb(u: f32, track: Box2, view_h: f32, content_h: f32, scroll_y: f32) -> Option<(f32, f32)> {
    if content_h <= view_h + 1.0 || track.h <= 4.0 {
        return None;
    }
    let thumb_h = ((view_h / content_h) * track.h).max(28.0 * u).min(track.h);
    let max_scroll = (content_h - view_h).max(1.0);
    let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let ty = track.y + ratio * (track.h - thumb_h);
    Some((ty, thumb_h))
}

/// Paints a slim vertical scrollbar thumb inside `track` when `content_h > view_h`.
pub fn paint_scrollbar(c: &Canvas<'_>, t: &Theme, u: f32, track: Box2, m: ScrollMetrics) -> Result<()> {
    let ScrollMetrics { scroll_y, view_h, content_h, hover } = m;
    let Some((ty, thumb_h)) = scrollbar_thumb(u, track, view_h, content_h, scroll_y) else {
        return Ok(());
    };
    let bar_w = if hover { 6.0 * u } else { 4.0 * u };
    let tx = track.x + track.w - bar_w - 2.0 * u;
    let color = if hover { t.text_2 } else { t.stroke_strong };
    c.fill_round(rect(tx, ty, bar_w, thumb_h), bar_w * 0.5, color)
}

/// Measures the total height of `lines` laid out in `width` physical pixels.
///
/// Every vertical step is snapped to integer pixels so `paint_notes` places every paragraph at an integer `y` offset
/// relative to the start of the notes, preventing Direct2D baseline snapping from wobbling lines during smooth scroll.
pub fn measure_notes(gfx: &Gfx, u: f32, lines: &[NoteLine], width: f32) -> Result<f32> {
    let mut y = 0.0_f32;
    let heading_before = (12.0 * u).round();
    let para_gap = (6.0 * u).round();
    let item_gap = (4.0 * u).round();
    for (i, line) in lines.iter().enumerate() {
        match line.kind {
            NoteKind::Heading => {
                if i > 0 {
                    y += heading_before;
                }
                let p = gfx.paragraph(&line.text, 14.0 * u, true, width.max(20.0))?;
                y += p.height.ceil() + para_gap;
            }
            NoteKind::Text => {
                let p = gfx.paragraph(&line.text, 13.0 * u, false, width.max(20.0))?;
                y += p.height.ceil() + para_gap;
            }
            NoteKind::Item { level } => {
                let indent = (14.0 + f32::from(level) * 14.0) * u;
                let p = gfx.paragraph(&line.text, 13.0 * u, false, (width - indent).max(20.0))?;
                y += p.height.ceil() + item_gap;
            }
        }
    }
    Ok(y)
}

/// Paints release notes starting at `(x, y)` in `width` physical pixels; returns final `y`.
pub fn paint_notes(c: &Canvas<'_>, t: &Theme, u: f32, lines: &[NoteLine], x: f32, y: f32, width: f32) -> Result<f32> {
    let mut y = y.round();
    let heading_before = (12.0 * u).round();
    let para_gap = (6.0 * u).round();
    let item_gap = (4.0 * u).round();
    let bullet_dy = (8.5 * u).round();
    for (i, line) in lines.iter().enumerate() {
        match line.kind {
            NoteKind::Heading => {
                if i > 0 {
                    y += heading_before;
                }
                let p = c.gfx.paragraph(&line.text, 14.0 * u, true, width.max(20.0))?;
                c.text_layout(&p.layout, x, y, t.text)?;
                y += p.height.ceil() + para_gap;
            }
            NoteKind::Text => {
                let p = c.gfx.paragraph(&line.text, 13.0 * u, false, width.max(20.0))?;
                c.text_layout(&p.layout, x, y, t.text_2)?;
                y += p.height.ceil() + para_gap;
            }
            NoteKind::Item { level } => {
                let indent = (14.0 + f32::from(level) * 14.0) * u;
                let bullet_x = x + (4.0 + f32::from(level) * 14.0) * u;
                let p = c.gfx.paragraph(&line.text, 13.0 * u, false, (width - indent).max(20.0))?;
                c.fill_circle(bullet_x, y + bullet_dy, 2.0 * u, t.text_3)?;
                c.text_layout(&p.layout, x + indent, y, t.text)?;
                y += p.height.ceil() + item_gap;
            }
        }
    }
    Ok(y)
}

/// Parameters for [`paint_text_box`].
pub struct TextBoxProps<'a> {
    pub text: &'a str,
    pub placeholder: &'a str,
    pub focused: bool,
    pub caret: Option<usize>,
    pub state: ControlState,
}

/// Paints the frame of a text input: its box, and the accent line under it as far as it has the focus (`focus_k`).
pub fn paint_field_frame(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, state: ControlState, focus_k: f32) -> Result<()> {
    let radius = (6.0 * u).round();
    let hovered = state == ControlState::Hover && focus_k <= 0.01;
    c.fill_round(b.d2d(), radius, if hovered { t.control_hover } else { t.control })?;
    c.stroke_round(b.inset(0.5, 0.5).d2d(), radius, 1.0, t.control_stroke)?;
    if focus_k > 0.01 {
        let uw = (b.w - 4.0 * u) * focus_k.clamp(0.0, 1.0);
        let ux = b.x + (b.w - uw) * 0.5;
        let uh = (2.0 * u).round().max(2.0);
        c.fill_round(rect(ux, b.y + b.h - uh, uw, uh), uh * 0.5, t.accent)?;
    }
    Ok(())
}

/// Paints a single-line text input box with optional caret and animated focus accent underline.
pub fn paint_text_box_anim(
    c: &Canvas<'_>,
    t: &Theme,
    u: f32,
    b: Box2,
    p: TextBoxProps<'_>,
    focus_k: f32,
) -> Result<()> {
    let TextBoxProps { text, placeholder, focused, caret, state } = p;
    paint_field_frame(c, t, u, b, state, focus_k)?;
    let pad = 10.0 * u;
    let font_size = 14.0 * u;
    let (shown, color) = if text.is_empty() && !focused {
        (placeholder, t.text_3)
    } else if state == ControlState::Disabled {
        (text, t.text_off)
    } else {
        (text, t.text)
    };
    let inner_w = (b.w - 2.0 * pad).max(4.0);
    let inner = rect(b.x + pad, b.y, inner_w, b.h);
    let layout = c.gfx.layout(shown, font_size, Font::Ui)?;
    let (_, th) = Gfx::layout_metrics(&layout);
    let ty = b.y + (b.h - th.max(font_size)) * 0.5;
    let caret_rel = if focused && let Some(byte_pos) = caret {
        let utf16_pos = text[..byte_pos.min(text.len())].encode_utf16().count() as u32;
        Some(Gfx::caret_x(&layout, utf16_pos))
    } else {
        None
    };
    let scroll_x = caret_rel.map_or(0.0, |cx| (cx - (inner_w - 4.0 * u)).max(0.0));
    c.push_clip(inner);
    c.text_layout(&layout, inner.left - scroll_x, ty, color)?;
    if let Some(cx) = caret_rel {
        c.fill_rect(rect(inner.left + cx - scroll_x, b.y + 6.0 * u, 1.5, b.h - 12.0 * u), t.accent)?;
    }
    c.pop_clip();
    Ok(())
}

/// Paints a single-line text input box with optional caret when focused.
pub fn paint_text_box(c: &Canvas<'_>, t: &Theme, u: f32, b: Box2, p: TextBoxProps<'_>) -> Result<()> {
    let k = if p.focused { 1.0 } else { 0.0 };
    paint_text_box_anim(c, t, u, b, p, k)
}

/// Paints a dropdown combo box button (closed state) with right chevron.
pub fn paint_combo_box(
    c: &Canvas<'_>,
    t: &Theme,
    u: f32,
    b: Box2,
    selected_label: &str,
    open: bool,
    state: ControlState,
) -> Result<()> {
    let radius = (6.0 * u).round();
    let (fill, fg) = match state {
        ControlState::Disabled => (t.control, t.text_off),
        ControlState::Pressed => (t.control_pressed, t.text),
        ControlState::Hover => (t.control_hover, t.text),
        ControlState::Idle => (t.control, t.text),
    };
    let border = if open { t.accent } else { t.control_stroke };
    c.fill_round(b.d2d(), radius, fill)?;
    c.stroke_round(b.inset(0.5, 0.5).d2d(), radius, if open { 1.5 } else { 1.0 }, border)?;
    let pad = 12.0 * u;
    let chevron = 12.0 * u;
    let text_w = (b.w - pad * 2.0 - chevron - 8.0 * u).max(4.0);
    c.push_clip(rect(b.x + pad, b.y, text_w, b.h));
    c.text(selected_label, rect(b.x + pad, b.y, text_w, b.h), 14.0 * u, fg, Align::Leading)?;
    c.pop_clip();
    c.icon(
        crate::icons::CHEVRON_DOWN,
        b.x + b.w - pad - chevron,
        b.y + (b.h - chevron) * 0.5,
        chevron,
        if state == ControlState::Disabled { t.text_off } else { t.text_2 },
    )
}
