// SPDX-License-Identifier: GPL-3.0-or-later
//! `cargo xtask icons`: draws the application icon (a graphite rounded tile, lighter at the top, with a white V framed
//! by the corners of a capture zone: the Xantoom family's V) at every size and writes `packaging/icons/`: `vixeeny.ico`
//! (the programs and the installer), `vixeeny-recording.ico` (the tray while recording), and PNGs for the settings
//! (128), the repository page (256) and the installer (48 to 256). The files are committed; run this again only when
//! the drawing changes.
//!
//! The shapes are designed on a 32-unit grid, and their straight edges are moved to whole pixels at each size: an edge
//! between two pixels would show grey and blurred in the small icons.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect,
    SpreadMode, Stroke, Transform,
};

/// The tile's graphite, from its top edge to its bottom edge.
const TILE_TOP: (u8, u8, u8) = (0x43, 0x46, 0x4f);
const TILE_BOTTOM: (u8, u8, u8) = (0x1c, 0x1d, 0x23);
/// The sizes Windows asks for at display scales from 100 to 400 %: 16 in the notification area, 24 in the taskbar and
/// 32 in the Start menu, times the scale (20, 30 and 40 at 125 %). It would stretch another image for a missing one.
const SIZES: [u32; 15] = [16, 20, 24, 28, 30, 32, 36, 40, 48, 60, 64, 80, 96, 128, 256];
/// The sizes of the tray icon while recording: the notification area only.
const RECORDING_SIZES: [u32; 8] = [16, 20, 24, 28, 32, 40, 48, 64];
/// The sizes also written as PNG files.
const PNGS: [u32; 4] = [48, 64, 128, 256];

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/icons")
}

fn paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, a));
    paint.anti_alias = true;
    paint
}

/// `units` of the 32-unit grid in pixels at `size`.
fn px(units: f32, size: u32) -> f32 {
    units * size as f32 / 32.0
}

/// Same as [`px`], at the nearest whole pixel.
fn snap(units: f32, size: u32) -> f32 {
    px(units, size).round()
}

/// The rounded tile.
fn tile(size: u32) -> Option<tiny_skia::Path> {
    // Halves go down: at 16 px the tile fills the icon.
    let min = (px(1.0, size) - 0.5).ceil();
    let (max, r) = (size as f32 - min, px(7.5, size));
    let k = 0.552_284_8 * r;
    let mut p = PathBuilder::new();
    p.move_to(min + r, min);
    p.line_to(max - r, min);
    p.cubic_to(max - r + k, min, max, min + r - k, max, min + r);
    p.line_to(max, max - r);
    p.cubic_to(max, max - r + k, max - r + k, max, max - r, max);
    p.line_to(min + r, max);
    p.cubic_to(min + r - k, max, min, max - r + k, min, max - r);
    p.line_to(min, min + r);
    p.cubic_to(min, min + r - k, min + r - k, min, min + r, min);
    p.close();
    p.finish()
}

/// The V, a heavy geometric letter with flat terminals, in the middle of the icon.
fn letter(size: u32) -> Option<tiny_skia::Path> {
    // Distances from the centre: the outer and inner ends of the arms, the foot, and half the height. Narrower than
    // four pixels, the V would fill up.
    let outer = snap(6.5, size).max(4.0);
    let (inner, foot) = (outer - snap(3.7, size), snap(1.8, size));
    let (half, notch) = (snap(6.05, size), px(1.18, size));
    let c = size as f32 / 2.0;
    let mut p = PathBuilder::new();
    p.move_to(c - outer, c - half);
    for (x, y) in [(-inner, -half), (0.0, notch), (inner, -half), (outer, -half), (foot, half), (-foot, half)] {
        p.line_to(c + x, c + y);
    }
    p.close();
    p.finish()
}

/// The first pixel of the capture frame, from each side of the icon.
fn frame_start(size: u32) -> f32 {
    snap(4.9, size)
}

/// Draws the four corners of a capture zone around the letter.
fn frame(pixmap: &mut Pixmap, size: u32, white: &Paint) -> Result<()> {
    let (start, width, arm) = (frame_start(size), snap(1.7, size).max(1.0), snap(5.7, size));
    let still = Transform::identity();
    let mut p = PathBuilder::new();
    if size < 48 {
        // Too few pixels to show rounded ends: plain bars, which cover whole pixels.
        let far = |length: f32| size as f32 - start - length;
        for (x, y) in [(start, start), (far(arm), start), (start, far(width)), (far(arm), far(width))] {
            p.push_rect(Rect::from_xywh(x, y, arm, width).context("bar")?);
        }
        for (x, y) in [(start, start), (far(width), start), (start, far(arm)), (far(width), far(arm))] {
            p.push_rect(Rect::from_xywh(x, y, width, arm).context("bar")?);
        }
        pixmap.fill_path(&p.finish().context("frame")?, white, FillRule::Winding, still, None);
        return Ok(());
    }
    // The middle of the line, and its length without the rounded ends.
    let (lo, arm) = (start + width / 2.0, arm - width);
    let hi = size as f32 - lo;
    for (x, y, dx, dy) in [(lo, lo, 1.0, 1.0), (hi, lo, -1.0, 1.0), (lo, hi, 1.0, -1.0), (hi, hi, -1.0, -1.0)] {
        p.move_to(x, y + dy * arm);
        p.line_to(x, y);
        p.line_to(x + dx * arm, y);
    }
    let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    pixmap.stroke_path(&p.finish().context("frame")?, white, &stroke, still, None);
    Ok(())
}

/// The tile's vertical graphite gradient.
fn tile_paint(size: u32) -> Result<Paint<'static>> {
    let stop = |at: f32, (r, g, b): (u8, u8, u8)| GradientStop::new(at, Color::from_rgba8(r, g, b, 255));
    let shader = LinearGradient::new(
        Point::from_xy(0.0, px(1.0, size)),
        Point::from_xy(0.0, px(31.0, size)),
        vec![stop(0.0, TILE_TOP), stop(1.0, TILE_BOTTOM)],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .context("gradient")?;
    Ok(Paint { shader, anti_alias: true, ..Paint::default() })
}

/// The red dot of the "recording" tray icon, ringed with the tile's graphite so it stays round on the letter.
fn recording_dot(pixmap: &mut Pixmap, size: u32) -> Result<()> {
    let circle = |r: f32| PathBuilder::from_circle(px(24.5, size), px(7.5, size), px(r, size)).context("dot");
    let still = Transform::identity();
    pixmap.fill_path(&circle(7.5)?, &tile_paint(size)?, FillRule::Winding, still, None);
    pixmap.fill_path(&circle(5.5)?, &paint(0xe5, 0x32, 0x2d, 255), FillRule::Winding, still, None);
    Ok(())
}

/// The icon at `size` pixels, as RGBA.
pub fn pixmap(size: u32) -> Result<Pixmap> {
    let mut pixmap = Pixmap::new(size, size).context("pixmap")?;
    let still = Transform::identity();
    pixmap.fill_path(&tile(size).context("tile")?, &tile_paint(size)?, FillRule::Winding, still, None);
    let white = paint(255, 255, 255, 255);
    frame(&mut pixmap, size, &white)?;
    pixmap.fill_path(&letter(size).context("letter")?, &white, FillRule::Winding, still, None);
    Ok(pixmap)
}

fn draw(size: u32) -> Result<Vec<u8>> {
    pixmap(size)?.encode_png().context("png")
}

/// A Windows icon holding PNG images (supported since Vista); 256 is written as 0.
fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        let dim = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

pub fn run() -> Result<()> {
    let dir = out_dir();
    std::fs::create_dir_all(&dir)?;
    let images: Vec<(u32, Vec<u8>)> =
        SIZES.iter().map(|&size| draw(size).map(|png| (size, png))).collect::<Result<_>>()?;
    for (size, png) in images.iter().filter(|(s, _)| PNGS.contains(s)) {
        std::fs::write(dir.join(format!("vixeeny-{size}.png")), png)?;
    }
    std::fs::write(dir.join("vixeeny.ico"), ico(&images))?;
    let recording: Vec<(u32, Vec<u8>)> = RECORDING_SIZES
        .iter()
        .map(|&size| {
            let mut p = pixmap(size)?;
            recording_dot(&mut p, size)?;
            Ok((size, p.encode_png().context("png")?))
        })
        .collect::<Result<_>>()?;
    std::fs::write(dir.join("vixeeny-recording.ico"), ico(&recording))?;
    println!("wrote {}", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The corners of the capture frame and the top of the V are plain white, with no half-covered pixel.
    #[test]
    fn small_icons_are_sharp() {
        for size in SIZES.into_iter().filter(|&size| size < 48) {
            let icon = pixmap(size).unwrap();
            let red = |x: u32, y: u32| icon.pixel(x, y).unwrap().red();
            let lo = frame_start(size) as u32;
            let hi = size - 1 - lo;
            for (x, y) in [(lo, lo), (hi, lo), (lo, hi), (hi, hi)] {
                assert_eq!(red(x, y), 255, "{size}px corner at ({x}, {y})");
            }
            assert!(red(lo - 1, lo) < 100 && red(lo, lo - 1) < 100, "{size}px: the frame spills over");
            let top = size / 2 - snap(6.05, size) as u32;
            let arm = size / 2 - snap(6.5, size).max(4.0) as u32 + 1;
            assert!(red(arm, top) > 200 && red(arm, top - 1) < 100, "{size}px: the top of the V is blurred");
        }
    }

    /// Notification area, taskbar and Start menu at the display scales Windows offers up to 200 %.
    #[test]
    fn every_common_display_scale_has_its_sizes() {
        for percent in [100, 125, 150, 200] {
            for base in [16, 24, 32] {
                let size = base * percent / 100;
                assert!(SIZES.contains(&size), "{size}px ({base} at {percent} %)");
            }
            assert!(RECORDING_SIZES.contains(&(16 * percent / 100)), "recording at {percent} %");
        }
    }

    #[test]
    fn the_containers_have_valid_headers() {
        let images = vec![(16, vec![1, 2, 3]), (256, vec![4, 5])];
        let ico = ico(&images);
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 2, 0]);
        // The second entry is 256 px (written as 0) and starts after the first image.
        assert_eq!(ico[6 + 16], 0);
        assert_eq!(u32::from_le_bytes(ico[6 + 16 + 12..6 + 16 + 16].try_into().unwrap_or([0; 4])), 6 + 32 + 3);
    }
}
