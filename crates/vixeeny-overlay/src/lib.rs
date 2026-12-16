// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Direct2D and DirectComposition windows: zone editor, side strip, notifications, recording widget, screen and
//! window picker, pinned screenshots, video trimmer, settings, What's New and problem reports.

pub mod backdrop;
pub mod brands;
pub mod controls;
pub mod cutter;
mod drawing;
mod frame_clock;
pub mod gfx;
pub mod icons;
pub mod layout;
mod overlay;
mod pace;
pub mod paint;
pub mod picker;
pub mod pin;
pub mod popup;
pub mod report;
mod scene;
pub mod scroll;
pub mod settings;
pub mod side;
pub mod svg;
mod text_edit;
mod text_field;
pub mod theme;
pub mod toast;
pub mod whats_new;
pub mod widget;
mod window;

/// Settings previews stay under the pointer past this deadline.
pub const PREVIEW_MS: u32 = 3000;

pub use drawing::ScreenPart;
pub use overlay::{Overlay, OverlayError, Screen, Screens, Wake, close, post, step_aside};
pub use theme::{Look, dark_theme};
pub use window::{Capture, Focus};
/// The graphics card's types of [`Screens`] and [`ScreenPart`].
pub use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

#[cfg(test)]
mod tests;
