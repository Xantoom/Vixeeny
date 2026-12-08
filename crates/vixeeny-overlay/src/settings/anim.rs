// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-idle-CPU animation engine for Direct2D windows: tracks smooth cubic-bezier transitions for floats and colours,
//! advancing only while at least one transition is in flight.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::theme::Rgba;

/// Easing curves matching the Vixeeny design system (`theme.slint` / `controls.slint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ease {
    /// `cubic-bezier(0.2, 0, 0, 1)` — fast deceleration for toggles, flyouts, folds, sliders.
    Standard,
    /// `cubic-bezier(0.1, 0.9, 0.2, 1)` — crisp settle for page rise transitions.
    Page,
    /// Smooth ease-out for progress bars and hover fades.
    Out,
}

impl Ease {
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Standard => cubic_bezier_y(0.2, 0.0, 0.0, 1.0, t),
            Self::Page => cubic_bezier_y(0.1, 0.9, 0.2, 1.0, t),
            Self::Out => 1.0 - (1.0 - t).powi(3),
        }
    }
}

/// Evaluates a 1D cubic Bézier easing curve `y(x)` for `x = t` using 4 Newton-Raphson iterations.
fn cubic_bezier_y(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let mut u = x;
    for _ in 0..5 {
        let inv = 1.0 - u;
        let bx = 3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u;
        let dbx = 3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2);
        if dbx.abs() < 1e-5 {
            break;
        }
        u = (u - (bx - x) / dbx).clamp(0.0, 1.0);
    }
    let inv = 1.0 - u;
    3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
}

/// Linearly interpolates two colours.
pub fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba([
        a.0[0] + (b.0[0] - a.0[0]) * t,
        a.0[1] + (b.0[1] - a.0[1]) * t,
        a.0[2] + (b.0[2] - a.0[2]) * t,
        a.0[3] + (b.0[3] - a.0[3]) * t,
    ])
}

struct Track {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    ease: Ease,
}

impl Track {
    fn value(&self, now: Instant) -> (f32, bool) {
        if self.duration.is_zero() {
            return (self.to, false);
        }
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed >= self.duration {
            (self.to, false)
        } else {
            let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
            let e = self.ease.sample(t);
            (self.from + (self.to - self.from) * e, true)
        }
    }
}

/// Manages keyed `f32` animations for one window.
#[derive(Default)]
pub struct Animator {
    tracks: HashMap<String, Track>,
    pub enabled: bool,
}

impl Animator {
    pub fn new(enabled: bool) -> Self {
        Self { tracks: HashMap::new(), enabled }
    }

    /// Sets the target for `key`, starting a smooth transition from its current value if `target` changed. Returns the
    /// current interpolated value at `now`.
    pub fn target(&mut self, key: &str, target: f32, duration_ms: u64, ease: Ease, now: Instant) -> f32 {
        if !self.enabled || duration_ms == 0 {
            self.tracks
                .insert(key.to_owned(), Track { from: target, to: target, start: now, duration: Duration::ZERO, ease });
            return target;
        }
        if let Some(tr) = self.tracks.get_mut(key) {
            if (tr.to - target).abs() > 1e-4 {
                let (cur, _) = tr.value(now);
                tr.from = cur;
                tr.to = target;
                tr.start = now;
                tr.duration = Duration::from_millis(duration_ms);
                tr.ease = ease;
            }
            tr.value(now).0
        } else {
            // First appearance: snap to initial value without animating from 0.
            self.tracks
                .insert(key.to_owned(), Track { from: target, to: target, start: now, duration: Duration::ZERO, ease });
            target
        }
    }

    /// Explicitly starts a transition from `from` to `to` (e.g. page rise `8.0 → 0.0`, flyout open `0.0 → 1.0`).
    pub fn kick(&mut self, key: &str, from: f32, to: f32, duration_ms: u64, ease: Ease, now: Instant) {
        let dur = if self.enabled { Duration::from_millis(duration_ms) } else { Duration::ZERO };
        self.tracks.insert(key.to_owned(), Track { from, to, start: now, duration: dur, ease });
    }

    /// Reads the current value of `key` (or `default` if absent).
    pub fn get(&self, key: &str, default: f32, now: Instant) -> f32 {
        self.tracks.get(key).map_or(default, |tr| tr.value(now).0)
    }

    /// Returns `true` if any transition is still running at `now`.
    pub fn is_active(&self, now: Instant) -> bool {
        self.tracks.values().any(|tr| tr.value(now).1)
    }
}
