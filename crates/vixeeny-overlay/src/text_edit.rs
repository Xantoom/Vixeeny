// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed text: what keys and characters do to it. [`TextEdit`] holds a text with a selection, for the fields where one
//! writes sentences; [`edit_key`] moves a lone caret, for the short ones.

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DELETE, VK_END, VK_HOME, VK_LEFT, VK_RIGHT};

/// Moves the caret `pos` of `buf`, or erases beside it, as the key `vk` does; whether anything changed.
pub(crate) fn edit_key(buf: &mut String, pos: &mut usize, vk: u16) -> bool {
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

/// Whether a field takes line breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    One,
    Many,
}

/// A text being typed, with its selection (from `anchor` to `caret`, byte offsets on character boundaries).
#[derive(Debug, Clone)]
pub struct TextEdit {
    text: String,
    caret: usize,
    anchor: usize,
    lines: Lines,
    /// The most UTF-16 units the text holds: what is typed past it is refused.
    max: usize,
    /// A high surrogate waiting for its pair (`WM_CHAR` gives UTF-16 units).
    high: Option<u16>,
}

impl TextEdit {
    pub fn new(lines: Lines, max: usize) -> Self {
        Self { text: String::new(), caret: 0, anchor: 0, lines, max, high: None }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn lines(&self) -> Lines {
        self.lines
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn selection(&self) -> std::ops::Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Moves the caret to the byte `at` (brought back to a character), the selection following it when `extend`.
    pub fn move_to(&mut self, at: usize, extend: bool) {
        self.caret = self.text.floor_char_boundary(at);
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.caret) = (0, self.text.len());
    }

    /// Puts `text` in place of the selection, as much of it as fits.
    pub fn insert(&mut self, text: &str) {
        let selection = self.selection();
        let held = self.text.encode_utf16().count() - self.selected().encode_utf16().count();
        let mut room = self.max.saturating_sub(held);
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let fits: String = text
            .chars()
            .filter(|c| !c.is_control() || (*c == '\n' && self.lines == Lines::Many))
            .take_while(|c| {
                let fits = c.len_utf16() <= room;
                room = room.saturating_sub(c.len_utf16());
                fits
            })
            .collect();
        self.text.replace_range(selection.clone(), &fits);
        self.move_to(selection.start + fits.len(), false);
    }

    /// Removes the selection and returns it.
    pub fn cut(&mut self) -> String {
        let cut = self.selected().to_owned();
        self.insert("");
        cut
    }

    /// One UTF-16 unit typed (`WM_CHAR`).
    pub fn typed(&mut self, unit: u16) {
        let units = match self.high.take() {
            Some(high) => vec![high, unit],
            None if (0xd800..0xdc00).contains(&unit) => {
                self.high = Some(unit);
                return;
            }
            None => vec![unit],
        };
        if let Ok(text) = String::from_utf16(&units)
            // A key such as Escape or Backspace is a character too: it types nothing.
            && (text == "\r" || !text.contains(char::is_control))
        {
            self.insert(&text);
        }
    }

    /// The key `vk`; whether it is one that edits or moves along the text. Up and down depend on how the text is laid
    /// out: the field finds the place and calls [`TextEdit::move_to`].
    pub fn key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        let selection = self.selection();
        let erases = vk == VK_BACK.0 || vk == VK_DELETE.0;
        if erases && !selection.is_empty() {
            self.insert("");
        } else if erases {
            if ctrl {
                self.anchor = if vk == VK_BACK.0 { self.word_before() } else { self.word_after() };
                self.insert("");
            } else {
                edit_key(&mut self.text, &mut self.caret, vk);
                self.anchor = self.caret;
            }
        } else if vk == VK_LEFT.0 && !shift && !ctrl && !selection.is_empty() {
            self.move_to(selection.start, false);
        } else if vk == VK_RIGHT.0 && !shift && !ctrl && !selection.is_empty() {
            self.move_to(selection.end, false);
        } else if [VK_LEFT.0, VK_RIGHT.0, VK_HOME.0, VK_END.0].contains(&vk) {
            let to = match vk {
                x if x == VK_LEFT.0 && ctrl => self.word_before(),
                x if x == VK_RIGHT.0 && ctrl => self.word_after(),
                x if x == VK_HOME.0 && !ctrl => self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1),
                x if x == VK_END.0 && !ctrl => {
                    self.text[self.caret..].find('\n').map_or(self.text.len(), |i| self.caret + i)
                }
                _ => {
                    let mut to = self.caret;
                    edit_key(&mut self.text, &mut to, vk);
                    to
                }
            };
            self.move_to(to, shift);
        } else {
            return false;
        }
        true
    }

    fn word_before(&self) -> usize {
        let before = self.text[..self.caret].trim_end();
        before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_after(&self) -> usize {
        let after = &self.text[self.caret..];
        let word = after.find(char::is_whitespace).unwrap_or(after.len());
        let space = after[word..].find(|c: char| !c.is_whitespace()).unwrap_or(after.len() - word);
        self.caret + word + space
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(lines: Lines, max: usize, text: &str) -> TextEdit {
        let mut edit = TextEdit::new(lines, max);
        text.encode_utf16().for_each(|unit| edit.typed(unit));
        edit
    }

    #[test]
    fn characters_outside_the_first_plane_are_typed_whole() {
        let mut edit = typed(Lines::One, 10, "a😀é");
        assert_eq!(edit.text(), "a😀é");
        edit.key(VK_BACK.0, false, false);
        edit.key(VK_BACK.0, false, false);
        assert_eq!(edit.text(), "a");
    }

    #[test]
    fn only_a_field_of_many_lines_takes_line_breaks() {
        assert_eq!(typed(Lines::Many, 10, "a\rb").text(), "a\nb");
        assert_eq!(typed(Lines::One, 10, "a\rb").text(), "ab");
        let mut edit = TextEdit::new(Lines::Many, 10);
        edit.insert("a\r\nb\t");
        assert_eq!(edit.text(), "a\nb");
    }

    #[test]
    fn keys_that_are_also_characters_type_nothing() {
        assert_eq!(typed(Lines::Many, 10, "a\u{8}\u{1b}\u{1}").text(), "a");
    }

    #[test]
    fn the_limit_counts_utf16_units_and_never_cuts_a_character() {
        assert_eq!(typed(Lines::One, 4, "abc😀d").text(), "abcd");
        let mut edit = typed(Lines::One, 4, "abcd");
        edit.insert("x");
        assert_eq!(edit.text(), "abcd");
        edit.select_all();
        edit.insert("wxyz!");
        assert_eq!(edit.text(), "wxyz", "what is replaced makes room");
    }

    #[test]
    fn typing_and_erasing_replace_the_selection() {
        let mut edit = typed(Lines::Many, 50, "one two three");
        edit.key(VK_LEFT.0, true, true);
        assert_eq!(edit.selected(), "three");
        edit.typed(u16::from(b'3'));
        assert_eq!(edit.text(), "one two 3");
        edit.select_all();
        assert_eq!(edit.cut(), "one two 3");
        assert_eq!(edit.text(), "");
    }

    #[test]
    fn keys_move_by_character_word_and_line() {
        let mut edit = typed(Lines::Many, 50, "un deux\rtrois");
        edit.key(VK_HOME.0, false, false);
        assert_eq!(edit.caret(), 8);
        edit.key(VK_HOME.0, true, false);
        edit.key(VK_RIGHT.0, true, false);
        assert_eq!(edit.caret(), 3);
        edit.key(VK_END.0, false, true);
        assert_eq!(edit.selected(), "deux");
        edit.key(VK_LEFT.0, false, false);
        assert_eq!((edit.caret(), edit.selected()), (3, ""), "an arrow leaves the selection by its side");
        edit.key(VK_BACK.0, true, false);
        assert_eq!(edit.text(), "deux\ntrois");
    }
}
