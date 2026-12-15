// SPDX-License-Identifier: GPL-3.0-or-later
//! The colours of the native windows: the design tokens for light, dark and high-contrast themes. (light or dark, the
//! system accent).

pub use vixeeny_common::look::{Look, dark_theme};

/// Straight-alpha RGBA, 0.0–1.0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba(pub [f32; 4]);

impl Rgba {
    pub const fn hex(rgb: u32, alpha: u8) -> Self {
        Self([
            ((rgb >> 16) & 0xff) as f32 / 255.0,
            ((rgb >> 8) & 0xff) as f32 / 255.0,
            (rgb & 0xff) as f32 / 255.0,
            alpha as f32 / 255.0,
        ])
    }

    pub fn rgb8(c: [u8; 3]) -> Self {
        Self([f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0, 1.0])
    }

    pub fn with_alpha(self, a: f32) -> Self {
        let [r, g, b, _] = self.0;
        Self([r, g, b, a])
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self([
            self.0[0] + (other.0[0] - self.0[0]) * t,
            self.0[1] + (other.0[1] - self.0[1]) * t,
            self.0[2] + (other.0[2] - self.0[2]) * t,
            self.0[3] + (other.0[3] - self.0[3]) * t,
        ])
    }

    /// Adjusts lightness in HSL (matches Windows 11 `AccentLight2` / `AccentDark1` pastel accent shading).
    fn with_lightness(self, l: f32) -> Self {
        let [r, g, b, a] = self.0;
        let (h, s, _) = rgb_to_hsl(r, g, b);
        let (r, g, b) = hsl_to_rgb(h, s, l.clamp(0.0, 1.0));
        Self([r, g, b, a])
    }

    pub fn brighter(self, f: f32) -> Self {
        let [r, g, b, _] = self.0;
        let (_, _, l) = rgb_to_hsl(r, g, b);
        self.with_lightness(l + (1.0 - l) * f.clamp(0.0, 1.0))
    }

    pub fn darker(self, f: f32) -> Self {
        let [r, g, b, _] = self.0;
        let (_, _, l) = rgb_to_hsl(r, g, b);
        self.with_lightness(l * (1.0 - f.clamp(0.0, 1.0)))
    }
}

/// `h` in degrees (0–360), `s` and `v` 0–1 (used by the editor colour picker).
pub fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= f32::EPSILON {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if max <= f32::EPSILON { 0.0 } else { d / max };
    (h, s, max)
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    (r + m, g + m, b + m)
}

/// `h` in degrees (0–360), `s` and `l` 0–1.
pub fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(f32::EPSILON);
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s.clamp(0.0, 1.0), l)
}

pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    (r + m, g + m, b + m)
}

/// The colours the native windows draw with (exact tokens of the Vixeeny design system).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub mica: bool,
    pub bg: Rgba,
    pub card: Rgba,
    pub card_hover: Rgba,
    pub card_pressed: Rgba,
    pub flyout: Rgba,
    pub stroke: Rgba,
    pub stroke_strong: Rgba,
    pub divider: Rgba,
    pub text: Rgba,
    pub text_off: Rgba,
    pub subtle_hover: Rgba,
    pub subtle_pressed: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_pressed: Rgba,
    pub on_accent: Rgba,
    pub accent_soft: Rgba,
    pub text_2: Rgba,
    pub text_3: Rgba,
    pub selected: Rgba,
    pub control: Rgba,
    pub control_hover: Rgba,
    pub control_pressed: Rgba,
    pub control_stroke: Rgba,
    pub bg_deep: Rgba,
    pub danger: Rgba,
    pub danger_fill: Rgba,
    pub warning: Rgba,
    pub warning_fill: Rgba,
    pub success: Rgba,
    pub record: Rgba,
    pub animations: bool,
}

impl Theme {
    pub fn new(look: Look) -> Self {
        Self::with_mica(look, false)
    }

    pub fn with_mica(look: Look, mica: bool) -> Self {
        let dark = look.dark;
        let base = Rgba::rgb8(look.accent);
        // Match Windows 11 WinUI 3 `SystemAccentColorLight2` in dark mode and `Dark1` in light mode.
        let (_, _, l) = rgb_to_hsl(base.0[0], base.0[1], base.0[2]);
        let accent = if dark { base.with_lightness(l.max(0.65)) } else { base.with_lightness(l.min(0.42)) };
        let accent_hover = if dark { base.with_lightness((l.max(0.65) - 0.05).max(0.0)) } else { accent.darker(0.10) };
        let accent_pressed =
            if dark { base.with_lightness((l.max(0.65) - 0.10).max(0.0)) } else { accent.darker(0.18) };
        let pick = |d: Rgba, l: Rgba| if dark { d } else { l };
        let bg = pick(Rgba::hex(0x141416, 255), Rgba::hex(0xf6f6f7, 255)).with_alpha(if mica { 0.8 } else { 1.0 });
        let card = if mica {
            pick(Rgba::hex(0xffffff, 0x0d), Rgba::hex(0xffffff, 0xb3))
        } else {
            pick(Rgba::hex(0x1c1c1f, 255), Rgba::hex(0xffffff, 255))
        };
        let card_hover = if mica {
            pick(Rgba::hex(0xffffff, 0x14), Rgba::hex(0xf9f9f9, 0x80))
        } else {
            pick(Rgba::hex(0x222226, 255), Rgba::hex(0xfafafb, 255))
        };
        let card_pressed = if mica {
            pick(Rgba::hex(0xffffff, 0x08), Rgba::hex(0xf9f9f9, 0x4d))
        } else {
            pick(Rgba::hex(0x19191c, 255), Rgba::hex(0xf3f3f4, 255))
        };
        Self {
            dark,
            mica,
            bg,
            card,
            card_hover,
            card_pressed,
            flyout: pick(Rgba::hex(0x232327, 255), Rgba::hex(0xffffff, 255)),
            stroke: pick(Rgba::hex(0xffffff, 0x0f), Rgba::hex(0x000000, 0x0f)),
            stroke_strong: pick(Rgba::hex(0xffffff, 0x24), Rgba::hex(0x000000, 0x24)),
            divider: pick(Rgba::hex(0xffffff, 0x0b), Rgba::hex(0x000000, 0x0b)),
            text: pick(Rgba::hex(0xededef, 255), Rgba::hex(0x18181b, 255)),
            text_off: pick(Rgba::hex(0xffffff, 0x4d), Rgba::hex(0x000000, 0x40)),
            subtle_hover: pick(Rgba::hex(0xffffff, 0x0d), Rgba::hex(0x000000, 0x0a)),
            subtle_pressed: pick(Rgba::hex(0xffffff, 0x08), Rgba::hex(0x000000, 0x10)),
            accent,
            accent_hover,
            accent_pressed,
            on_accent: pick(Rgba::hex(0x000000, 255), Rgba::hex(0xffffff, 255)),
            accent_soft: accent.with_alpha(0.16),
            text_2: pick(Rgba::hex(0xa1a1aa, 255), Rgba::hex(0x5b5b63, 255)),
            text_3: pick(Rgba::hex(0x71717a, 255), Rgba::hex(0x8e8e96, 255)),
            selected: pick(Rgba::hex(0xffffff, 0x12), Rgba::hex(0x000000, 0x0d)),
            control: pick(Rgba::hex(0xffffff, 0x0d), Rgba::hex(0x000000, 0x08)),
            control_hover: pick(Rgba::hex(0xffffff, 0x14), Rgba::hex(0x000000, 0x0d)),
            control_pressed: pick(Rgba::hex(0xffffff, 0x0a), Rgba::hex(0x000000, 0x12)),
            control_stroke: pick(Rgba::hex(0xffffff, 0x12), Rgba::hex(0x000000, 0x14)),
            bg_deep: pick(Rgba::hex(0x0f0f11, 255), Rgba::hex(0xededef, 255)),
            danger: pick(Rgba::hex(0xff8a8a, 255), Rgba::hex(0xc42b1c, 255)),
            danger_fill: pick(Rgba::hex(0x3a1f21, 255), Rgba::hex(0xfdecec, 255)),
            warning: pick(Rgba::hex(0xf5c451, 255), Rgba::hex(0x9d5d00, 255)),
            warning_fill: pick(Rgba::hex(0x352c17, 255), Rgba::hex(0xfff6dc, 255)),
            success: pick(Rgba::hex(0x6ccb5f, 255), Rgba::hex(0x0f7b0f, 255)),
            record: Rgba::hex(0xe5322d, 255),
            animations: look.animations,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_round_trips() {
        for (r, g, b) in [(1.0, 0.0, 0.0), (0.2, 0.4, 0.6), (0.9, 0.9, 0.1), (0.0, 0.0, 0.0)] {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            let (r2, g2, b2) = hsl_to_rgb(h, s, l);
            assert!((r - r2).abs() < 1e-5 && (g - g2).abs() < 1e-5 && (b - b2).abs() < 1e-5);
        }
    }
}
