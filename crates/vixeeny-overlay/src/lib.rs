// SPDX-License-Identifier: GPL-3.0-or-later
//! What Vixeeny draws natively (its README says why): the zone editor of Print Screen, the side strip, the
//! notifications and the recording widget.

pub mod backdrop;
pub mod brands;
pub mod controls;
pub mod cutter;
mod drawing;
mod frame_clock;
pub mod gfx;
pub mod icons {
    //! The icons of `vixeeny-ui/ui/icons.slint`, as SVG path data (20×20).
    include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}
pub mod layout;
mod overlay;
mod pace;
pub mod paint;
pub mod picker;
pub mod pin;
pub mod popup;
mod scene;
pub mod scroll;
pub mod settings;
pub mod side;
pub mod svg;
pub mod theme;
pub mod toast;
pub mod whats_new;
pub mod widget;
mod window;

pub use drawing::ScreenPart;
pub use overlay::{Overlay, OverlayError, Screen, Screens, Wake, close, post, step_aside};
pub use theme::{Look, dark_theme};
pub use window::{Capture, Focus};
/// The graphics card's types of [`Screens`] and [`ScreenPart`].
pub use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

#[cfg(test)]
mod tests;
