// SPDX-License-Identifier: GPL-3.0-or-later
//! The visual tree of one window and the arithmetic of what goes where.
//!
//! ```text
//! root (window pixels)
//! ├─ content (image pixels: offset by the window's area and the scroll)
//! │  ├─ frozen tiles · the annotations
//! │  ├─ veil (4 rectangles around the zone, one opacity) · border (4) · handles (8)
//! │  ├─ outline of the selected annotation (4)
//! │  └─ size label · text field · size ring
//! ├─ scroll bar
//! └─ toolbar · style panel (each with the light of the button under the pointer) · tip
//! ```
//! Rectangles are 1×1 solid surfaces scaled by their visual: moving the zone moves visuals, it draws nothing.

use std::cell::{Cell, RefCell};

use vixeeny_editor::{Rect, RgbaImage};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD, IDCompositionAnimation,
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual, IDCompositionVisual2,
};
use windows::core::Result;
use windows_numerics::Matrix3x2;

use crate::gfx::Gfx;

/// Largest side of one picture surface (textures are limited to 16384; smaller tiles also keep each upload short).
pub const TILE: u32 = 4096;
/// Where a hidden visual goes.
const PARKED: f32 = -1.0e6;

/// The parts of `area` (x, y, w, h in whole pixels) cut in tiles of at most `TILE` per side.
pub fn tiles(area: (u32, u32, u32, u32)) -> Vec<(u32, u32, u32, u32)> {
    let (x, y, w, h) = area;
    let mut out = Vec::new();
    let mut ty = 0;
    while ty < h {
        let th = TILE.min(h - ty);
        let mut tx = 0;
        while tx < w {
            let tw = TILE.min(w - tx);
            out.push((x + tx, y + ty, tw, th));
            tx += tw;
        }
        ty += th;
    }
    out
}

/// A rectangle in whole pixels: `(x, y, w, h)`, empty when `w` or `h` is 0.
pub type Px = (f32, f32, f32, f32);

/// `r` snapped to whole pixels (its edges rounded).
pub fn snap(r: &Rect) -> Px {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = ((r.x + r.w).round(), (r.y + r.h).round());
    (x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// The veil over `area` around `hole` (both in image pixels): top, bottom, left, right. Without a hole the top one
/// covers everything.
pub fn veil_rects(area: Px, hole: Option<Px>) -> [Px; 4] {
    let (ax, ay, aw, ah) = area;
    let (ar, ab) = (ax + aw, ay + ah);
    let Some((hx, hy, hw, hh)) = hole else {
        return [area, (0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0)];
    };
    let top_end = hy.clamp(ay, ab);
    let bottom_start = (hy + hh).clamp(ay, ab);
    let left_end = hx.clamp(ax, ar);
    let right_start = (hx + hw).clamp(ax, ar);
    let middle = bottom_start - top_end;
    [
        (ax, ay, aw, top_end - ay),
        (ax, bottom_start, aw, ab - bottom_start),
        (ax, top_end, left_end - ax, middle),
        (right_start, top_end, ar - right_start, middle),
    ]
}

/// The zone's border, `width` pixels inside it: top, bottom, left, right.
pub fn border_rects(zone: Px, width: f32) -> [Px; 4] {
    let (x, y, w, h) = zone;
    let t = width.min(w / 2.0).min(h / 2.0).max(0.0);
    [(x, y, w, t), (x, y + h - t, w, t), (x, y + t, t, h - 2.0 * t), (x + w - t, y + t, t, h - 2.0 * t)]
}

/// The centres of the eight handles, clockwise from the top-left corner.
pub fn handle_centres(zone: Px) -> [(f32, f32); 8] {
    let (x, y, w, h) = zone;
    let fx = [0.0, 0.5, 1.0, 1.0, 1.0, 0.5, 0.0, 0.0];
    let fy = [0.0, 0.0, 0.0, 0.5, 1.0, 1.0, 1.0, 0.5];
    std::array::from_fn(|i| (x + w * fx[i], y + h * fy[i]))
}

/// The rising of a value from `from` to `to` over `seconds`, decelerating (1 − (1 − t)³), as an animation the
/// compositor runs on its own.
pub fn ease_out(gfx: &Gfx, from: f32, to: f32, seconds: f64) -> Result<IDCompositionAnimation> {
    let (d, delta) = (seconds as f32, to - from);
    cubic(gfx, from, to, seconds, [3.0 * delta / d, -3.0 * delta / (d * d), delta / (d * d * d)])
}

/// The same, accelerating (t³): for what leaves.
pub fn ease_in(gfx: &Gfx, from: f32, to: f32, seconds: f64) -> Result<IDCompositionAnimation> {
    cubic(gfx, from, to, seconds, [0.0, 0.0, (to - from) / (seconds as f32).powi(3)])
}

/// The same at an even pace: for what follows a value that keeps moving.
pub fn linear(gfx: &Gfx, from: f32, to: f32, seconds: f64) -> Result<IDCompositionAnimation> {
    cubic(gfx, from, to, seconds, [(to - from) / seconds as f32, 0.0, 0.0])
}

/// `from` + b·t + c·t² + d·t³ until `seconds`, then `to`.
fn cubic(gfx: &Gfx, from: f32, to: f32, seconds: f64, [b, c, d]: [f32; 3]) -> Result<IDCompositionAnimation> {
    // SAFETY: plain calls on a new animation object.
    unsafe {
        let a = gfx.dcomp.CreateAnimation()?;
        a.AddCubic(0.0, from, b, c, d)?;
        a.End(seconds, to)?;
        Ok(a)
    }
}

pub fn visual(gfx: &Gfx) -> Result<IDCompositionVisual2> {
    // SAFETY: plain creation call.
    unsafe { gfx.dcomp.CreateVisual() }
}

/// Adds `child` on top of `parent`'s children. (Without a reference visual, `insertAbove` false is what puts it above
/// its siblings.)
pub fn add(parent: &IDCompositionVisual2, child: &IDCompositionVisual2) -> Result<()> {
    // SAFETY: both visuals belong to the same device.
    unsafe { parent.AddVisual(child, false, None::<&IDCompositionVisual>) }
}

pub fn set_offset(v: &IDCompositionVisual2, x: f32, y: f32) -> Result<()> {
    // SAFETY: plain property calls.
    unsafe {
        v.SetOffsetX2(x)?;
        v.SetOffsetY2(y)
    }
}

/// A visual that shows `surface` scaled into rectangles (see [`place`]).
pub fn solid_visual(gfx: &Gfx, surface: &IDCompositionSurface) -> Result<IDCompositionVisual2> {
    let v = visual(gfx)?;
    // SAFETY: plain property calls on a new visual.
    unsafe {
        v.SetContent(surface)?;
        v.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
        v.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
        v.SetTransform2(&Matrix3x2::scale(0.0, 0.0))?;
    }
    Ok(v)
}

/// Stretches a solid visual over `r` (nothing when it is empty).
pub fn place(v: &IDCompositionVisual2, r: Px) -> Result<()> {
    let (x, y, w, h) = r;
    let m = if w > 0.0 && h > 0.0 {
        Matrix3x2::scale(w, h) * Matrix3x2::translation(x, y)
    } else {
        Matrix3x2::scale(0.0, 0.0)
    };
    // SAFETY: plain property call.
    unsafe { v.SetTransform2(&m) }
}

/// A drawn piece: a visual and its surface, drawn again only when what it shows changes.
pub struct Piece<L> {
    pub visual: IDCompositionVisual2,
    /// Opacity, for the pieces that fade in.
    pub effect: Option<IDCompositionEffectGroup>,
    surface: RefCell<Option<(IDCompositionSurface, (u32, u32))>>,
    pub look: RefCell<Option<L>>,
    /// Where it is (window or image pixels), `None` while hidden.
    pub at: Cell<Option<(f32, f32)>>,
    /// The opacity it goes to (pieces that fade).
    opacity: Cell<f32>,
}

impl<L: PartialEq + Clone> Piece<L> {
    pub fn new(gfx: &Gfx, fades: bool) -> Result<Self> {
        let visual = visual(gfx)?;
        let effect = if fades {
            // SAFETY: plain creation and property calls.
            unsafe {
                let e = gfx.dcomp.CreateEffectGroup()?;
                visual.SetEffect(&e)?;
                Some(e)
            }
        } else {
            None
        };
        set_offset(&visual, PARKED, PARKED)?;
        Ok(Self {
            visual,
            effect,
            surface: RefCell::new(None),
            look: RefCell::new(None),
            at: Cell::new(None),
            opacity: Cell::new(1.0),
        })
    }

    /// Draws `look` if it is not what the piece shows already. `size` gives the surface size.
    pub fn show(
        &self,
        gfx: &Gfx,
        look: &L,
        size: impl FnOnce() -> Result<(u32, u32)>,
        draw: impl FnOnce(&crate::gfx::Canvas<'_>) -> Result<()>,
    ) -> Result<()> {
        if self.look.borrow().as_ref() == Some(look) {
            return Ok(());
        }
        let (w, h) = size()?;
        let mut slot = self.surface.borrow_mut();
        let reuse = slot.as_ref().is_some_and(|(_, s)| *s == (w, h));
        if !reuse {
            let surface = gfx.surface(w, h)?;
            // SAFETY: plain property call.
            unsafe { self.visual.SetContent(&surface)? };
            *slot = Some((surface, (w, h)));
        }
        if let Some((surface, _)) = slot.as_ref() {
            gfx.draw(surface, w, h, draw)?;
        }
        *self.look.borrow_mut() = Some(look.clone());
        Ok(())
    }

    /// Puts the piece at `(x, y)`; returns whether it was hidden until now.
    pub fn move_to(&self, x: f32, y: f32) -> Result<bool> {
        let was = self.at.replace(Some((x, y)));
        if was != Some((x, y)) {
            set_offset(&self.visual, x, y)?;
        }
        Ok(was.is_none())
    }

    /// Takes the piece to `(x, y)` over `seconds`, from where it was (at once when it was hidden, or without motion);
    /// returns whether it was hidden until now.
    pub fn glide_to(&self, gfx: &Gfx, x: f32, y: f32, seconds: f64, motion: bool) -> Result<bool> {
        match self.at.get() {
            Some((x0, y0)) if motion && (x0, y0) != (x, y) => {
                self.at.set(Some((x, y)));
                // SAFETY: plain property calls with animations of the same device.
                unsafe {
                    self.visual.SetOffsetX(&ease_out(gfx, x0, x, seconds)?)?;
                    self.visual.SetOffsetY(&ease_out(gfx, y0, y, seconds)?)?;
                }
                Ok(false)
            }
            _ => self.move_to(x, y),
        }
    }

    pub fn hide(&self) -> Result<()> {
        if self.at.replace(None).is_some() {
            set_offset(&self.visual, PARKED, PARKED)?;
        }
        Ok(())
    }

    /// Fades the piece in from `rise` pixels lower, over `seconds` (instantly without motion).
    pub fn appear(&self, gfx: &Gfx, rise: f32, seconds: f64, motion: bool) -> Result<()> {
        let (Some(effect), Some((x, y))) = (&self.effect, self.at.get()) else {
            return Ok(());
        };
        let _ = x;
        self.opacity.set(1.0);
        // SAFETY: plain property calls with animations of the same device.
        unsafe {
            if motion {
                effect.SetOpacity(&ease_out(gfx, 0.0, 1.0, seconds)?)?;
                if rise != 0.0 {
                    self.visual.SetOffsetY(&ease_out(gfx, y + rise, y, seconds)?)?;
                }
            } else {
                effect.SetOpacity2(1.0)?;
            }
        }
        Ok(())
    }
}

impl<L> Piece<L> {
    /// Takes the piece to `to` opacity (a quick fade, or at once without motion).
    pub fn fade(&self, gfx: &Gfx, to: f32, motion: bool) -> Result<()> {
        let Some(effect) = &self.effect else {
            return Ok(());
        };
        let from = self.opacity.replace(to);
        if from == to {
            return Ok(());
        }
        // SAFETY: plain property calls with an animation of the same device.
        unsafe { if motion { effect.SetOpacity(&ease_out(gfx, from, to, 0.15)?) } else { effect.SetOpacity2(to) } }
    }
}

/// How long a highlight takes to come; it leaves as a piece fades ([`Piece::fade`]).
const GLOW_IN: f64 = 0.08;

/// The highlight of what is under the pointer, over what it lights: it fades in where it comes and out where it leaves.
/// Two pieces, so that one can leave while the other comes.
pub struct Glow<K, L> {
    pieces: [Piece<L>; 2],
    live: Cell<usize>,
    key: Cell<Option<K>>,
}

impl<K: Copy + PartialEq, L: PartialEq + Clone> Glow<K, L> {
    /// Its pieces on top of `parent`'s children.
    pub fn new(gfx: &Gfx, parent: &IDCompositionVisual2) -> Result<Self> {
        let pieces = [Piece::new(gfx, true)?, Piece::new(gfx, true)?];
        for p in &pieces {
            add(parent, &p.visual)?;
        }
        Ok(Self { pieces, live: Cell::new(0), key: Cell::new(None) })
    }

    /// Lights `key` with `look` at `(x, y)` (its parent's pixels), drawn by `draw` on a surface of `size`; `None`:
    /// nothing is lit.
    pub fn set(
        &self,
        gfx: &Gfx,
        lit: Option<(K, &L, (f32, f32))>,
        size: impl FnOnce() -> Result<(u32, u32)>,
        draw: impl FnOnce(&crate::gfx::Canvas<'_>) -> Result<()>,
        motion: bool,
    ) -> Result<()> {
        let was = self.key.replace(lit.as_ref().map(|l| l.0));
        let moved = was != lit.as_ref().map(|l| l.0);
        if moved && was.is_some() {
            self.pieces[self.live.get()].fade(gfx, 0.0, motion)?;
        }
        let Some((_, look, (x, y))) = lit else {
            return Ok(());
        };
        if moved {
            self.live.set(1 - self.live.get());
        }
        let piece = &self.pieces[self.live.get()];
        piece.show(gfx, look, size, draw)?;
        piece.move_to(x, y)?;
        if moved {
            piece.appear(gfx, 0.0, GLOW_IN, motion)?;
        }
        Ok(())
    }
}

/// The pictures of an image part: one visual of tiles.
pub struct Picture {
    pub visual: IDCompositionVisual2,
    tiles: RefCell<Vec<PictureTile>>,
}

struct PictureTile {
    part: (u32, u32, u32, u32),
    bgra: bool,
    surface: IDCompositionSurface,
    bitmap: ID2D1Bitmap1,
    visual: IDCompositionVisual2,
}

impl Picture {
    pub fn new(gfx: &Gfx) -> Result<Self> {
        Ok(Self { visual: visual(gfx)?, tiles: RefCell::default() })
    }

    /// Shows `img`'s `part` with its top-left corner at `(x, y)`.
    pub fn set(&self, gfx: &Gfx, img: &RgbaImage, part: (u32, u32, u32, u32), x: f32, y: f32) -> Result<()> {
        let parts = tiles(part);
        let mut kept = self.tiles.borrow_mut();
        if kept.len() == parts.len()
            && kept.iter().zip(&parts).all(|(tile, part)| tile.part == *part && tile.bgra == img.bgra)
        {
            for tile in kept.iter() {
                gfx.update_bitmap(&tile.bitmap, img, tile.part)?;
                gfx.draw_picture(&tile.surface, &tile.bitmap, (tile.part.2, tile.part.3))?;
                set_offset(&tile.visual, x + (tile.part.0 - part.0) as f32, y + (tile.part.1 - part.1) as f32)?;
            }
            return Ok(());
        }
        // Build replacement tiles before removing the current image. A failed allocation leaves it in place.
        let mut made = Vec::with_capacity(parts.len());
        for tile in parts {
            let surface = gfx.opaque_surface(tile.2, tile.3)?;
            let bitmap = gfx.bitmap(img, tile)?;
            gfx.draw_picture(&surface, &bitmap, (tile.2, tile.3))?;
            let v = visual(gfx)?;
            // SAFETY: plain property calls on a new visual.
            unsafe {
                v.SetContent(&surface)?;
                v.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
                v.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            }
            set_offset(&v, x + (tile.0 - part.0) as f32, y + (tile.1 - part.1) as f32)?;
            made.push(PictureTile { part: tile, bgra: img.bgra, surface, bitmap, visual: v });
        }
        // SAFETY: plain tree calls on visuals of this device.
        unsafe { self.visual.RemoveAllVisuals()? };
        for tile in &made {
            add(&self.visual, &tile.visual)?;
        }
        *kept = made;
        Ok(())
    }
}

/// Solid colours shared by every window.
pub struct Solids {
    pub black: IDCompositionSurface,
    pub accent: IDCompositionSurface,
    pub scrollbar: IDCompositionSurface,
    pub handle: IDCompositionSurface,
    pub handle_side: u32,
}

use crate::layout::PanelHit;
/// What a piece of the toolbar family shows.
pub use crate::paint::{BarLook, FieldLook, PanelLook};

#[derive(Debug, Clone, PartialEq)]
pub struct TipLook {
    pub button: usize,
    pub text: String,
}

/// What the annotations piece shows: the drawing's version, live or not.
pub type DrawnLook = (u64, bool);

/// One window: a monitor and the part of the image it shows.
pub struct Pane {
    pub hwnd: HWND,
    /// Physical position and size of the window.
    pub position: (i32, i32),
    pub size: (u32, u32),
    /// The part of the image it shows (image pixels).
    pub area: Rect,
    pub _target: IDCompositionTarget,
    pub _root: IDCompositionVisual2,
    pub content: IDCompositionVisual2,
    pub frozen: Picture,
    /// The annotations, drawn by the graphics card (see `crate::drawing`).
    pub drawing: Piece<DrawnLook>,
    pub _veil_group: IDCompositionVisual2,
    pub veil_effect: IDCompositionEffectGroup,
    pub veil: [IDCompositionVisual2; 4],
    pub border: [IDCompositionVisual2; 4],
    pub handles: [IDCompositionVisual2; 8],
    pub handles_at: Cell<Option<Px>>,
    pub outline: [IDCompositionVisual2; 4],
    pub label: Piece<String>,
    pub field: Piece<FieldLook>,
    /// The size of what the tool draws, shown while the wheel changes it (its diameter).
    pub brush: Piece<u32>,
    pub scrollbar: IDCompositionVisual2,
    pub toolbar: Piece<BarLook>,
    /// The lights of the buttons under the pointer, over the toolbar and the panel.
    pub bar_glow: Glow<usize, ()>,
    pub panel: Piece<PanelLook>,
    pub panel_glow: Glow<PanelHit, ()>,
    pub tip: Piece<TipLook>,
    /// The content's offset (scroll), to set it only when it changes.
    pub content_at: Cell<Option<(f32, f32)>>,
    /// The frozen picture is moved out of sight (the screens are shown live).
    pub frozen_away: Cell<bool>,
}

impl Pane {
    pub fn new(
        gfx: &Gfx,
        solids: &Solids,
        hwnd: HWND,
        position: (i32, i32),
        size: (u32, u32),
        area: Rect,
    ) -> Result<Self> {
        // SAFETY: plain creation call for a window of this thread.
        let target = unsafe { gfx.dcomp.CreateTargetForHwnd(hwnd, true)? };
        let root = visual(gfx)?;
        let content = visual(gfx)?;
        add(&root, &content)?;
        let frozen = Picture::new(gfx)?;
        add(&content, &frozen.visual)?;
        let drawing = Piece::new(gfx, false)?;
        add(&content, &drawing.visual)?;
        let veil_group = visual(gfx)?;
        // SAFETY: plain creation and property calls.
        let veil_effect = unsafe {
            let e = gfx.dcomp.CreateEffectGroup()?;
            e.SetOpacity2(0.0)?;
            veil_group.SetEffect(&e)?;
            e
        };
        add(&content, &veil_group)?;
        let veil = [0; 4].map(|_| solid_visual(gfx, &solids.black));
        let veil = veil.map(std::result::Result::ok);
        let veil: [IDCompositionVisual2; 4] = match veil {
            [Some(a), Some(b), Some(c), Some(d)] => [a, b, c, d],
            _ => {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
        };
        for v in &veil {
            add(&veil_group, v)?;
        }
        let mut border = Vec::with_capacity(4);
        for _ in 0..4 {
            let v = solid_visual(gfx, &solids.accent)?;
            add(&content, &v)?;
            border.push(v);
        }
        let mut handles = Vec::with_capacity(8);
        for _ in 0..8 {
            let v = visual(gfx)?;
            // SAFETY: plain property call.
            unsafe { v.SetContent(&solids.handle)? };
            set_offset(&v, PARKED, PARKED)?;
            add(&content, &v)?;
            handles.push(v);
        }
        let mut outline = Vec::with_capacity(4);
        for _ in 0..4 {
            let v = solid_visual(gfx, &solids.accent)?;
            add(&content, &v)?;
            outline.push(v);
        }
        let label = Piece::new(gfx, false)?;
        add(&content, &label.visual)?;
        let field = Piece::new(gfx, false)?;
        add(&content, &field.visual)?;
        let brush = Piece::new(gfx, false)?;
        add(&content, &brush.visual)?;
        let scrollbar = solid_visual(gfx, &solids.scrollbar)?;
        add(&root, &scrollbar)?;
        let toolbar = Piece::new(gfx, true)?;
        add(&root, &toolbar.visual)?;
        let bar_glow = Glow::new(gfx, &toolbar.visual)?;
        let panel = Piece::new(gfx, true)?;
        add(&root, &panel.visual)?;
        let panel_glow = Glow::new(gfx, &panel.visual)?;
        let tip = Piece::new(gfx, true)?;
        add(&root, &tip.visual)?;
        // SAFETY: plain property call.
        unsafe { target.SetRoot(&root)? };
        let (Ok(border), Ok(handles), Ok(outline)) = (
            <[IDCompositionVisual2; 4]>::try_from(border),
            <[IDCompositionVisual2; 8]>::try_from(handles),
            <[IDCompositionVisual2; 4]>::try_from(outline),
        ) else {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        };
        Ok(Self {
            hwnd,
            position,
            size,
            area,
            _target: target,
            _root: root,
            content,
            frozen,
            drawing,
            _veil_group: veil_group,
            veil_effect,
            veil,
            border,
            handles,
            handles_at: Cell::new(None),
            outline,
            label,
            field,
            brush,
            scrollbar,
            toolbar,
            bar_glow,
            panel,
            panel_glow,
            tip,
            content_at: Cell::new(None),
            frozen_away: Cell::new(false),
        })
    }

    /// The window's area in whole image pixels.
    pub fn area_px(&self) -> Px {
        snap(&self.area)
    }

    /// Image pixels → window pixels.
    pub fn to_window(&self, x: f32, y: f32, scroll: f32) -> (f32, f32) {
        (x - self.area.x, y - self.area.y - scroll)
    }

    /// Window pixels → image pixels.
    pub fn to_image(&self, x: f32, y: f32, scroll: f32) -> (f32, f32) {
        (x + self.area.x, y + self.area.y + scroll)
    }

    /// Whether `r` (image pixels), grown by `margin`, touches this window's area.
    pub fn sees(&self, r: Px, margin: f32) -> bool {
        let (x, y, w, h) = self.area_px();
        r.0 - margin < x + w && r.0 + r.2 + margin > x && r.1 - margin < y + h && r.1 + r.3 + margin > y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreezing_updates_cached_tiles_with_the_new_pixels() {
        let gfx = Gfx::new().expect("graphics devices");
        let picture = Picture::new(&gfx).expect("picture");
        let mut image = RgbaImage::new(73, 59, [10, 20, 30, 255].repeat(73 * 59)).expect("image");
        let part = (11, 7, 19, 23);
        picture.set(&gfx, &image, part, 0.0, 0.0).expect("first freeze");
        let (surface, bitmap, visual) = {
            let tiles = picture.tiles.borrow();
            let tile = &tiles[0];
            (tile.surface.clone(), tile.bitmap.clone(), tile.visual.clone())
        };
        for (i, p) in image.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [(i % 73) as u8, (i / 73) as u8, 99, 255];
        }
        picture.set(&gfx, &image, part, 5.0, 6.0).expect("next freeze");
        let tiles = picture.tiles.borrow();
        assert_eq!(tiles[0].surface, surface, "a new freeze must reuse its surface");
        assert_eq!(tiles[0].bitmap, bitmap, "reuse the upload bitmap too");
        assert_eq!(tiles[0].visual, visual);
        let pixels = crate::gfx::read_back(&bitmap, (19, 23), 4).expect("new pixels");
        for (y, row) in pixels.as_chunks::<{ 19 * 4 }>().0.iter().enumerate() {
            let start = ((7 + y) * 73 + 11) * 4;
            assert_eq!(row, &image.data[start..start + 19 * 4]);
        }
        drop(tiles);
        picture.set(&gfx, &image, (0, 0, 12, 8), 0.0, 0.0).expect("changed geometry");
        assert_ne!(picture.tiles.borrow()[0].surface, surface);
    }

    #[test]
    fn tiles_cover_the_area_once() {
        let t = tiles((10, 20, 9000, 5000));
        assert_eq!(t.len(), 6);
        let covered: u64 = t.iter().map(|t| u64::from(t.2) * u64::from(t.3)).sum();
        assert_eq!(covered, 9000 * 5000);
        assert!(t.iter().all(|t| t.2 <= TILE && t.3 <= TILE));
        assert_eq!(t[0], (10, 20, 4096, 4096));
        assert_eq!(t[5], (10 + 8192, 20 + 4096, 808, 904));
    }

    #[test]
    fn the_veil_surrounds_the_hole() {
        let area = (0.0, 0.0, 100.0, 80.0);
        let [top, bottom, left, right] = veil_rects(area, Some((10.0, 20.0, 30.0, 40.0)));
        assert_eq!(top, (0.0, 0.0, 100.0, 20.0));
        assert_eq!(bottom, (0.0, 60.0, 100.0, 20.0));
        assert_eq!(left, (0.0, 20.0, 10.0, 40.0));
        assert_eq!(right, (40.0, 20.0, 60.0, 40.0));
        let total: f32 = [top, bottom, left, right].iter().map(|r| r.2 * r.3).sum();
        assert_eq!(total, 100.0 * 80.0 - 30.0 * 40.0);
    }

    #[test]
    fn a_hole_on_another_window_leaves_this_one_veiled() {
        // The window shows x 100–200; the zone is at x 0–50.
        let area = (100.0, 0.0, 100.0, 80.0);
        let rects = veil_rects(area, Some((0.0, 10.0, 50.0, 20.0)));
        let total: f32 = rects.iter().map(|r| r.2.max(0.0) * r.3.max(0.0)).sum();
        assert_eq!(total, 100.0 * 80.0);
        assert!(rects.iter().all(|r| r.2 >= 0.0 && r.3 >= 0.0));
    }
}
