// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading the images Vixeeny writes (for the notification thumbnails): PNG, JPEG, WebP, AVIF, JPEG XL and GIF (the
//! first picture of an animation). The result is opaque sRGB BGRA, upright: the embedded colour profile and the
//! orientation (EXIF, or `irot`/`imir` for AVIF) are applied, transparency is flattened on white (the encoders ignore
//! alpha).

use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader};
use moxcms::{ColorProfile, Layout, TransformOptions};

use crate::{ImageError, icc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Png,
    Jpeg,
    WebP,
    Avif,
    Jxl,
    Gif,
}

impl SourceFormat {
    /// The format of `bytes`, from the magic numbers.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        let starts = |p: &[u8]| bytes.starts_with(p);
        if starts(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if starts(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some(Self::WebP)
        } else if is_avif(bytes) {
            Some(Self::Avif)
        } else if starts(&[0xff, 0x0a]) || starts(b"\0\0\0\x0cJXL \r\n\x87\n") {
            Some(Self::Jxl)
        } else if starts(b"GIF87a") || starts(b"GIF89a") {
            Some(Self::Gif)
        } else {
            None
        }
    }
}

/// Whether the `ftyp` box names an AVIF brand: the main one, or among those it is compatible with (a file can call
/// itself `mif1` first).
fn is_avif(bytes: &[u8]) -> bool {
    let Some((head, _)) = bytes.split_first_chunk::<8>() else { return false };
    let [a, b, c, d, kind @ ..] = *head;
    let end = (u32::from_be_bytes([a, b, c, d]) as usize).min(bytes.len());
    // The second word is a version.
    let mut brands = bytes.get(8..end).unwrap_or_default().as_chunks::<4>().0.iter().enumerate();
    &kind == b"ftyp" && brands.any(|(i, brand)| i != 1 && matches!(brand, b"avif" | b"avis"))
}

/// An upright, opaque sRGB picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA, alpha 255.
    pub bgra: Vec<u8>,
}

fn bad(e: impl std::fmt::Display) -> ImageError {
    ImageError::Decode(e.to_string())
}

/// The largest picture read, in pixels: what `image` allows by default (512 MiB of RGBA), for every format; an HDR one
/// takes up to four times as much while it is converted. A file announcing more is refused before anything is allocated
/// for it.
const MAX_PIXELS: u64 = (512 << 20) / 4;

/// Refuses a picture of `width` × `height` larger than [`MAX_PIXELS`].
pub(crate) fn check_size(width: u64, height: u64) -> Result<(), ImageError> {
    if width.saturating_mul(height) > MAX_PIXELS {
        return Err(bad(format!("{width}×{height} is too large")));
    }
    Ok(())
}

pub fn decode(bytes: &[u8]) -> Result<Decoded, ImageError> {
    match SourceFormat::sniff(bytes).ok_or_else(|| bad("unrecognised image format"))? {
        SourceFormat::Jxl => decode_jxl(bytes),
        SourceFormat::Avif => decode_avif(bytes),
        SourceFormat::Png => match decode_png_pq(bytes)? {
            Some(decoded) => Ok(decoded),
            None => decode_with_image(bytes),
        },
        _ => decode_with_image(bytes),
    }
}

fn decode_with_image(bytes: &[u8]) -> Result<Decoded, ImageError> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(bad)?;
    let mut decoder = reader.into_decoder().map_err(bad)?;
    let profile = decoder.icc_profile().map_err(bad)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(bad)?;
    picture.apply_orientation(orientation);
    let rgba = picture.into_rgba8();
    Ok(finish(rgba.width(), rgba.height(), rgba.into_raw(), profile.as_deref()))
}

/// A PNG whose `cICP` chunk says BT.2020 / PQ (what Vixeeny writes for HDR), tone-mapped to SDR; `None` for every other
/// PNG.
fn decode_png_pq(bytes: &[u8]) -> Result<Option<Decoded>, ImageError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(bad)?;
    let pq = reader
        .info()
        .coding_independent_code_points
        .is_some_and(|c| c.color_primaries == 9 && c.transfer_function == 16);
    if !pq {
        return Ok(None);
    }
    let orientation = reader
        .info()
        .exif_metadata
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    check_size(u64::from(reader.info().width), u64::from(reader.info().height))?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| bad("image too large"))?];
    let info = reader.next_frame(&mut buf).map_err(bad)?;
    let (width, height) = (info.width, info.height);
    let samples = &buf[..info.buffer_size()];
    let channels = info.color_type.samples();
    let sixteen = info.bit_depth == png::BitDepth::Sixteen;
    let sample = |i: usize, channel: usize| {
        let at = i * channels + channel;
        if sixteen {
            f32::from(u16::from_be_bytes([samples[at * 2], samples[at * 2 + 1]])) / 65535.0
        } else {
            f32::from(samples[at]) / 255.0
        }
    };
    let count = width as usize * height as usize;
    let mut bgra = crate::hdr::pq_to_sdr(count, |i| {
        if channels < 3 { [sample(i, 0); 3] } else { [sample(i, 0), sample(i, 1), sample(i, 2)] }
    });
    // Grey or RGB, with alpha.
    if channels.is_multiple_of(2) {
        for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let alpha = sample(i, channels - 1);
            for c in &mut px[..3] {
                *c = (f32::from(*c) * alpha + 255.0 * (1.0 - alpha) + 0.5) as u8;
            }
        }
    }
    Ok(Some(upright(Decoded { width, height, bgra }, orientation)))
}

/// `picture` turned as its file says.
pub(crate) fn upright(picture: Decoded, orientation: Orientation) -> Decoded {
    if orientation == Orientation::NoTransforms {
        return picture;
    }
    let Decoded { width, height, bgra } = picture;
    // The order of the channels does not matter to a rotation.
    let Some(pixels) = image::RgbaImage::from_raw(width, height, bgra) else {
        return Decoded { width: 0, height: 0, bgra: Vec::new() };
    };
    let mut turned = DynamicImage::ImageRgba8(pixels);
    turned.apply_orientation(orientation);
    let turned = turned.into_rgba8();
    Decoded { width: turned.width(), height: turned.height(), bgra: turned.into_raw() }
}

fn decode_jxl(bytes: &[u8]) -> Result<Decoded, ImageError> {
    #[cfg(feature = "native-codecs")]
    {
        crate::jxl::decode(bytes)
    }
    #[cfg(not(feature = "native-codecs"))]
    {
        let _ = bytes;
        Err(bad("JPEG XL decoding needs native-codecs"))
    }
}

fn decode_avif(bytes: &[u8]) -> Result<Decoded, ImageError> {
    crate::avif::decode(bytes)
}

/// Profile → sRGB, then alpha flattened on white, then BGRA.
pub(crate) fn finish(width: u32, height: u32, mut rgba: Vec<u8>, profile: Option<&[u8]>) -> Decoded {
    if let Some(profile) = profile {
        rgba = convert_to_srgb(rgba, profile);
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 255 * (255 - a) + 127) / 255) as u8;
            }
        }
        px.swap(0, 2);
        px[3] = 255;
    }
    Decoded { width, height, bgra: rgba }
}

/// Leaves the pixels alone when the profile is unusable (a wrong profile must not lose the file).
fn convert_to_srgb(rgba: Vec<u8>, profile: &[u8]) -> Vec<u8> {
    if icc::srgb().is_ok_and(|s| s == profile) {
        return rgba;
    }
    let Ok(source) = ColorProfile::new_from_slice(profile) else {
        return rgba;
    };
    let Ok(transform) = source.create_transform_8bit(
        Layout::Rgba,
        &ColorProfile::new_srgb(),
        Layout::Rgba,
        TransformOptions::default(),
    ) else {
        return rgba;
    };
    let mut out = vec![0u8; rgba.len()];
    if transform.transform(&rgba, &mut out).is_ok() {
        // The transform does not carry alpha reliably across versions: keep the source's.
        let pixels = out.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0);
        for (dst, src) in pixels {
            dst[3] = src[3];
        }
        return out;
    }
    rgba
}
