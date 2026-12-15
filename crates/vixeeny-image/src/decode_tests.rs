// SPDX-License-Identifier: GPL-3.0-or-later
//! The readers: orientation, colour profiles, transparency, every format.

use crate::{Bgra, ImageFormat, Settings, SourceFormat, decode, encode};

/// 4×2 image whose pixels are all different (BGRA).
fn tagged() -> Vec<u8> {
    (0..8u8).flat_map(|i| [i * 30, 255 - i * 20, i * 7 + 3, 255]).collect()
}

fn png_bytes(rgb_like: &[u8], w: u32, h: u32) -> Vec<u8> {
    encode(ImageFormat::Png, &Bgra::new(w, h, w as usize * 4, rgb_like), &Settings::default()).unwrap()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Inserts a chunk right after IHDR.
fn with_chunk(png: &[u8], kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let at = 8 + 12 + 13; // signature + IHDR chunk
    let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(body);
    let mut crc_input = kind.to_vec();
    crc_input.extend_from_slice(body);
    chunk.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    [&png[..at], &chunk, &png[at..]].concat()
}

fn exif(orientation: u16) -> Vec<u8> {
    let mut v = b"MM\0*\0\0\0\x08".to_vec();
    v.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
    v.extend_from_slice(&orientation.to_be_bytes());
    v.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    v
}

fn px(d: &crate::Decoded, x: u32, y: u32) -> [u8; 4] {
    let i = (y * d.width + x) as usize * 4;
    d.bgra[i..i + 4].try_into().unwrap()
}

#[test]
fn exif_orientation_is_applied() {
    let src = tagged();
    let base = png_bytes(&src, 4, 2);
    // 1 = as is, 3 = rotated 180°, 6 = needs 90° clockwise (dimensions swap).
    let d1 = decode(&with_chunk(&base, b"eXIf", &exif(1))).unwrap();
    assert_eq!(d1.bgra, src);
    let d3 = decode(&with_chunk(&base, b"eXIf", &exif(3))).unwrap();
    assert_eq!(px(&d3, 0, 0), px(&d1, 3, 1));
    assert_eq!(px(&d3, 3, 1), px(&d1, 0, 0));
    let d6 = decode(&with_chunk(&base, b"eXIf", &exif(6))).unwrap();
    assert_eq!((d6.width, d6.height), (2, 4));
    // Clockwise: the old bottom-left pixel becomes the top-left one.
    assert_eq!(px(&d6, 0, 0), px(&d1, 0, 1));
    assert_eq!(px(&d6, 1, 0), px(&d1, 0, 0));
}

#[test]
fn icc_profile_is_converted_to_srgb() {
    use moxcms::ColorProfile;
    let src = [50u8, 100, 200, 255]; // BGRA: R=200 G=100 B=50
    let png = png_bytes(&src, 1, 1);
    // Same pixel tagged with the sRGB profile: untouched.
    let srgb = ColorProfile::new_srgb().encode().unwrap();
    let plain = decode(&with_chunk(&png, b"iCCP", &iccp(&srgb))).unwrap();
    assert_eq!(plain.bgra, src);
    // Tagged Display P3: the same numbers mean a different colour in sRGB.
    let p3 = ColorProfile::new_display_p3().encode().unwrap();
    let wide = decode(&with_chunk(&png, b"iCCP", &iccp(&p3))).unwrap();
    assert_ne!(wide.bgra, src);
    assert!(wide.bgra[2] >= 200, "red gets more saturated: {:?}", wide.bgra);
}

/// iCCP body: name, NUL, method 0, zlib stream.
fn iccp(profile: &[u8]) -> Vec<u8> {
    let mut v = b"icc\0\0".to_vec();
    v.extend_from_slice(&miniz_store(profile));
    v
}

/// A zlib stream made of stored blocks.
fn miniz_store(data: &[u8]) -> Vec<u8> {
    let mut v = vec![0x78, 0x01];
    let mut chunks = data.chunks(65_535).peekable();
    while let Some(c) = chunks.next() {
        v.push(u8::from(chunks.peek().is_none()));
        v.extend_from_slice(&(c.len() as u16).to_le_bytes());
        v.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        v.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    v.extend_from_slice(&((b << 16) | a).to_be_bytes());
    v
}

#[test]
fn transparency_is_flattened_on_white() {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[255, 0, 0, 0, 0, 0, 255, 255]).unwrap();
    w.finish().unwrap();
    let d = decode(&out).unwrap();
    assert_eq!(px(&d, 0, 0), [255, 255, 255, 255]); // fully transparent → white
    assert_eq!(px(&d, 1, 0), [255, 0, 0, 255]); // opaque blue stays (BGRA)
}

/// Smooth BGRA, the kind of picture a lossy codec keeps close.
fn gradient(w: u32, h: u32) -> Vec<u8> {
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8, 255])
        .collect()
}

#[test]
fn an_avif_capture_reads_back_for_its_thumbnail() {
    // SVT-AV1 misbehaves on tiny frames: use a size the encoder tests also use.
    let (w, h) = (96u32, 64u32);
    let src = gradient(w, h);
    let img = Bgra::new(w, h, w as usize * 4, &src);
    let avif = encode(ImageFormat::Avif, &img, &Settings::default()).unwrap();
    assert_eq!(SourceFormat::sniff(&avif), Some(SourceFormat::Avif));
    let d = decode(&avif).unwrap();
    assert_eq!((d.width, d.height), (w, h));
    let err: u64 = d.bgra.iter().zip(&src).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    let mean = err as f64 / src.len() as f64;
    assert!(mean < 6.0, "mean error {mean}");
}

#[cfg(feature = "native-codecs")]
#[test]
fn native_formats_read() {
    let (w, h) = (96u32, 64u32);
    let src: Vec<u8> =
        (0..w * h).flat_map(|i| [(i % 251) as u8, ((i / w) * 3) as u8, (i % 97) as u8 * 2, 255]).collect();
    let img = Bgra::new(w, h, w as usize * 4, &src);
    let jxl = encode(ImageFormat::Jxl, &img, &Settings::default()).unwrap();
    let d = decode(&jxl).unwrap();
    for (a, b) in d.bgra.iter().zip(&src) {
        assert!(a.abs_diff(*b) <= 1, "jxl {a} vs {b}");
    }
    let jpeg = encode(ImageFormat::Jpeg, &img, &Settings::default()).unwrap();
    assert_eq!(decode(&jpeg).unwrap().width, w);
}

#[test]
fn an_avif_is_turned_and_coloured_as_it_says() {
    let (w, h) = (96u32, 64u32);
    let src = gradient(w, h);
    let avif = encode(ImageFormat::Avif, &Bgra::new(w, h, w as usize * 4, &src), &Settings::default()).unwrap();
    let plain = decode(&avif).unwrap();
    // Quarter turns counter-clockwise: the top right corner comes to the top left.
    let turned = decode(&crate::avif::with_property(&avif, b"irot", &[1])).unwrap();
    assert_eq!((turned.width, turned.height), (h, w));
    assert_eq!(px(&turned, 0, 0), px(&plain, w - 1, 0));
    assert_eq!(px(&turned, 5, 7), px(&plain, w - 8, 5));
    let mirrored = decode(&crate::avif::with_property(&avif, b"imir", &[1])).unwrap();
    assert_eq!(px(&mirrored, 0, 3), px(&plain, w - 1, 3));
    // The same numbers, said to be Display P3.
    let p3 = [b"prof".as_slice(), &moxcms::ColorProfile::new_display_p3().encode().unwrap()].concat();
    let wide = decode(&crate::avif::with_property(&avif, b"colr", &p3)).unwrap();
    assert_ne!(wide.bgra, plain.bgra);
}

#[test]
fn avif_is_known_by_any_of_its_brands() {
    let ftyp = |brands: &[u8]| [&(brands.len() as u32 + 8).to_be_bytes(), b"ftyp".as_slice(), brands].concat();
    assert_eq!(SourceFormat::sniff(&ftyp(b"mif1\0\0\0\0mif1avif")), Some(SourceFormat::Avif));
    assert_eq!(SourceFormat::sniff(&ftyp(b"heic\0\0\0\0mif1heic")), None);
    assert_eq!(SourceFormat::sniff(b"\0\0\0\x04ftyp"), None);
}

#[test]
fn a_gif_shows_its_first_picture() {
    let mut gif = Vec::new();
    let mut encoder = gif::Encoder::new(&mut gif, 2, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
    for indices in [&[0u8, 1], &[1, 1]] {
        encoder.write_frame(&gif::Frame::from_indexed_pixels(2, 1, indices.to_vec(), None)).unwrap();
    }
    drop(encoder);
    let d = decode(&gif).unwrap();
    assert_eq!(d.bgra, [0, 0, 255, 255, 255, 0, 0, 255]);
}

/// An HDR PNG with alpha is tone-mapped as one without, then laid on white, and turned as its EXIF says.
#[test]
fn an_hdr_png_with_alpha_is_tone_mapped() {
    let png = |color, data: &[u8]| {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 2, 1);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(data).unwrap();
        w.finish().unwrap();
        with_chunk(&out, b"cICP", &[9, 16, 0, 1])
    };
    let opaque = decode(&png(png::ColorType::Rgb, &[120, 90, 60, 100, 100, 100])).unwrap();
    let alpha = png(png::ColorType::Rgba, &[120, 90, 60, 255, 100, 100, 100, 0]);
    let d = decode(&alpha).unwrap();
    assert_eq!((px(&d, 0, 0), px(&d, 1, 0)), (px(&opaque, 0, 0), [255; 4]));
    let turned = decode(&with_chunk(&alpha, b"eXIf", &exif(3))).unwrap();
    assert_eq!(px(&turned, 1, 0), px(&opaque, 0, 0));
}
