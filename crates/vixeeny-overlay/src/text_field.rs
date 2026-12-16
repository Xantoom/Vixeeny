// SPDX-License-Identifier: GPL-3.0-or-later
//! A text field with a selection, on one line or many: where a [`TextEdit`] is drawn, clicked and scrolled.

use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
use windows::core::Result;

use crate::controls::{Box2, ControlState, paint_field_frame};
use crate::gfx::{Canvas, Font, Gfx, rect};
use crate::text_edit::{Lines, TextEdit};
use crate::theme::Theme;

const TEXT_SIZE: f32 = 14.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 8.0;

pub struct TextField {
    pub edit: TextEdit,
    pub area: Box2,
    /// How far the text is scrolled, kept so that the caret shows.
    scroll: (f32, f32),
    /// The text as last drawn, for the clicks and the up and down keys.
    layout: Option<IDWriteTextLayout>,
    scale: f32,
}

impl TextField {
    pub fn new(lines: Lines, max: usize) -> Self {
        Self { edit: TextEdit::new(lines, max), area: Box2::default(), scroll: (0.0, 0.0), layout: None, scale: 1.0 }
    }

    fn inner(&self) -> Box2 {
        self.area.inset(PAD_X * self.scale, PAD_Y * self.scale)
    }

    /// The height of a field of one line.
    pub fn line_height(u: f32) -> f32 {
        (36.0 * u).round()
    }

    pub fn paint(&mut self, c: &Canvas<'_>, t: &Theme, u: f32, state: ControlState, focused: bool) -> Result<()> {
        self.scale = u;
        let inner = self.inner();
        let size = TEXT_SIZE * u;
        let text = self.edit.text();
        let layout = match self.edit.lines() {
            Lines::One => c.gfx.layout(text, size, Font::Ui)?,
            Lines::Many => c.gfx.paragraph(text, size, false, inner.w)?.layout,
        };
        let (cx, cy, ch) = Gfx::caret_at(&layout, utf16(text, self.edit.caret()));
        let (_, height) = Gfx::layout_metrics(&layout);
        let caret_w = u.round().max(1.0);
        let follow = |scroll: f32, at: f32, size: f32, view: f32| scroll.min(at).max(at + size - view).max(0.0);
        self.scroll = (
            follow(self.scroll.0, cx, caret_w, inner.w),
            follow(self.scroll.1.min((height - inner.h).max(0.0)), cy, ch, inner.h),
        );
        let (x, y) = (inner.x - self.scroll.0, inner.y - self.scroll.1);

        paint_field_frame(c, t, u, self.area, state, if focused { 1.0 } else { 0.0 })?;
        c.push_clip(inner.d2d());
        let painted = (|| {
            let selection = self.edit.selection();
            if focused && !selection.is_empty() {
                let start = utf16(text, selection.start);
                for b in Gfx::range_boxes(&layout, start, utf16(text, selection.end) - start) {
                    // The break of an empty line selected still shows.
                    let w = (b.right - b.left).max(4.0 * u);
                    c.fill_rect(rect(x + b.left, y + b.top, w, b.bottom - b.top), t.accent.with_alpha(0.35))?;
                }
            }
            let color = if state == ControlState::Disabled { t.text_off } else { t.text };
            c.text_layout(&layout, x, y, color)?;
            if focused {
                c.fill_rect(rect(x + cx, y + cy, caret_w, ch), t.accent)?;
            }
            Ok(())
        })();
        c.pop_clip();
        self.layout = Some(layout);
        painted
    }

    /// Puts the caret where the pointer is (`extend`: the selection follows it).
    pub fn point(&mut self, px: f32, py: f32, extend: bool) {
        let inner = self.inner();
        self.move_near(px - inner.x + self.scroll.0, py - inner.y + self.scroll.1, extend);
    }

    /// [`TextEdit::key`], with the up and down keys.
    pub fn key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        if self.edit.lines() == Lines::Many && (vk == VK_UP.0 || vk == VK_DOWN.0) {
            if let Some(layout) = &self.layout {
                let (x, y, h) = Gfx::caret_at(layout, utf16(self.edit.text(), self.edit.caret()));
                self.move_near(x, if vk == VK_UP.0 { y - h * 0.5 } else { y + h * 1.5 }, shift);
            }
            return true;
        }
        self.edit.key(vk, ctrl, shift)
    }

    fn move_near(&mut self, x: f32, y: f32, extend: bool) {
        if let Some(layout) = &self.layout {
            let at = bytes(self.edit.text(), Gfx::position_at(layout, x, y));
            self.edit.move_to(at, extend);
        }
    }
}

/// The UTF-16 units before the byte `at` of `text`.
fn utf16(text: &str, at: usize) -> u32 {
    text[..at].encode_utf16().count() as u32
}

/// The bytes before the UTF-16 unit `at` of `text`.
fn bytes(text: &str, at: u32) -> usize {
    let mut units = 0;
    text.char_indices()
        .find(|(_, c)| {
            let here = units >= at;
            units += c.len_utf16() as u32;
            here
        })
        .map_or(text.len(), |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_convert_both_ways() {
        let text = "é😀a";
        for (byte, _) in text.char_indices().chain([(text.len(), ' ')]) {
            assert_eq!(bytes(text, utf16(text, byte)), byte);
        }
        assert_eq!(bytes(text, 99), text.len());
    }
}
