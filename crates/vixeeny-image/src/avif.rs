// SPDX-License-Identifier: GPL-3.0-or-later
//! AVIF through the FFmpeg Vixeeny ships: libaom encodes (all-intra, tuned for still pictures, as libavif sets it;
//! SVT-AV1 when this FFmpeg has no libaom), the `avif` muxer writes the file, dav1d decodes. The colours are described
//! by the file's `nclx` box: sRGB, BT.601 matrix, full range.

use std::io::{Cursor, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use ffmpeg_next::format::Pixel;
use ffmpeg_next::util::color::{Primaries, Range, Space, TransferCharacteristic};
use ffmpeg_next::{Packet, Rational, codec, decoder, encoder, ffi, format, frame, media};
use image::metadata::Orientation;
use vixeeny_common::config::AVIF_MAX_SPEED;

use crate::decode::upright;
use crate::hdr::Light;
use crate::{AvifSettings, Bgra, Chroma, Hdr, ImageError};

fn err(what: &str) -> impl FnOnce(ffmpeg_next::Error) -> ImageError + '_ {
    move |e| ImageError::Avif(format!("{what}: {e}"))
}

/// A frame with its pixels: FFmpeg-next makes one without them when there is no memory left.
pub(crate) fn allocated(pixel: Pixel, width: u32, height: u32) -> Result<frame::Video, ImageError> {
    let frame = frame::Video::new(pixel, width, height);
    // SAFETY: a live frame; only its pointer is read.
    if unsafe { (*frame.as_ptr()).data[0] }.is_null() {
        return Err(ImageError::Avif(format!("no memory for {width}×{height}")));
    }
    Ok(frame)
}

/// Whether `receive_packet` gave a packet: `false` once the encoder wants more input or is drained, an error when it
/// failed (a picture cut short is not written as if whole).
pub(crate) fn received(result: Result<(), ffmpeg_next::Error>) -> Result<bool, ffmpeg_next::Error> {
    match result {
        Ok(()) => Ok(true),
        Err(ffmpeg_next::Error::Eof) => Ok(false),
        Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::util::error::EAGAIN => Ok(false),
        Err(e) => Err(e),
    }
}

/// What the muxer writes, kept in memory: the `avif` muxer seeks back to fill in sizes, so it needs a seekable stream.
/// Shared, as FFmpeg owns the writer until the output is closed.
#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Memory {
    fn cursor(&self) -> std::sync::MutexGuard<'_, Cursor<Vec<u8>>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(self.cursor().get_mut())
    }
}

impl Write for Memory {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.cursor().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for Memory {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.cursor().seek(pos)
    }
}

/// The AV1 encoder: libaom, else SVT-AV1 (which only encodes 4:2:0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Av1 {
    Aom,
    Svt,
}

impl Av1 {
    fn find() -> Result<(Self, ffmpeg_next::Codec), ImageError> {
        encoder::find_by_name("libaom-av1")
            .map(|c| (Self::Aom, c))
            .or_else(|| encoder::find_by_name("libsvtav1").map(|c| (Self::Svt, c)))
            .ok_or_else(|| ImageError::Avif("no AV1 encoder in this FFmpeg".into()))
    }
}

pub(crate) fn encode(image: &Bgra<'_>, settings: &AvifSettings) -> Result<Vec<u8>, ImageError> {
    ffmpeg_next::init().map_err(err("init"))?;
    let full = settings.chroma == Chroma::Yuv444 && Av1::find()?.0 == Av1::Aom;
    let pixel = match (settings.depth, full) {
        (8, false) => Pixel::YUV420P,
        (10, false) => Pixel::YUV420P10LE,
        (8, true) => Pixel::YUV444P,
        (10, true) => Pixel::YUV444P10LE,
        (other, _) => return Err(ImageError::Avif(format!("unsupported depth {other}"))),
    };
    let mut source = allocated(Pixel::BGRA, image.width, image.height)?;
    let stride = source.stride(0);
    let row = image.width as usize * 4;
    let rows = source.data_mut(0).chunks_mut(stride).take(image.height as usize).enumerate();
    for (y, out) in rows {
        out[..row].copy_from_slice(&image.data[y * image.stride..y * image.stride + row]);
    }
    source.set_color_space(Space::RGB);
    source.set_color_range(Range::JPEG);
    let mut yuv = allocated(pixel, image.width, image.height)?;
    yuv.set_color_space(Space::BT470BG);
    yuv.set_color_range(Range::JPEG);
    scale(&source, &mut yuv)?;
    let colours = (Space::BT470BG, Primaries::BT709, TransferCharacteristic::IEC61966_2_1);
    write(yuv, colours, settings)
}

/// 10-bit 4:2:0, BT.2020 / PQ, full range. The conversion to YCbCr is done here rather than by swscale, whose matrix
/// choice follows the frame tags: BT.2020 non-constant luminance.
pub(crate) fn encode_hdr(image: &Hdr<'_>, settings: &AvifSettings) -> Result<Vec<u8>, ImageError> {
    use rayon::prelude::*;

    ffmpeg_next::init().map_err(err("init"))?;
    let (w, h) = (image.width as usize, image.height as usize);
    let mut yuv = allocated(Pixel::YUV420P10LE, image.width, image.height)?;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y_stride = yuv.stride(0);
    let u_stride = yuv.stride(1);
    let v_stride = yuv.stride(2);
    // Process pairs of rows in parallel directly from linear scRGB into the three disjoint AVFrame planes.
    let src_row = w * 4;
    // SAFETY: `yuv` is an owned, newly allocated YUV420P10LE AVFrame with three disjoint plane buffers of sizes
    // `y_stride * h`, `u_stride * ch`, and `v_stride * ch`; the slices do not outlive this block.
    unsafe {
        let raw = yuv.as_mut_ptr();
        let y_rows = std::slice::from_raw_parts_mut((*raw).data[0], y_stride * h);
        let u_rows = std::slice::from_raw_parts_mut((*raw).data[1], u_stride * ch);
        let v_rows = std::slice::from_raw_parts_mut((*raw).data[2], v_stride * ch);
        y_rows
            .par_chunks_mut(y_stride * 2)
            .zip(u_rows.par_chunks_mut(u_stride))
            .zip(v_rows.par_chunks_mut(v_stride))
            .enumerate()
            .for_each(|(cy, ((y_pair, u_row), v_row))| {
                let y0 = cy * 2;
                let rows = (h - y0).min(2);
                for cx in 0..cw {
                    let x0 = cx * 2;
                    let cols = (w - x0).min(2);
                    let mut cb_sum = 0.0_f32;
                    let mut cr_sum = 0.0_f32;
                    for dy in 0..rows {
                        let srow = &image.rgba[(y0 + dy) * src_row..][..src_row];
                        let ydst = &mut y_pair[dy * y_stride..dy * y_stride + w * 2];
                        for dx in 0..cols {
                            let x = x0 + dx;
                            let px = &srow[x * 4..x * 4 + 3];
                            let [r, g, b] = vixeeny_common::colour::scrgb_to_pq([px[0], px[1], px[2]])
                                .map(|c| f32::from(c) / 65535.0);
                            let l = 0.2627 * r + 0.6780 * g + 0.0593 * b;
                            ydst[x * 2..x * 2 + 2].copy_from_slice(&code(l).to_le_bytes());
                            cb_sum += (b - l) / 1.8814;
                            cr_sum += (r - l) / 1.4746;
                        }
                    }
                    let n = (rows * cols) as f32;
                    u_row[cx * 2..cx * 2 + 2].copy_from_slice(&code(cb_sum / n + 0.5).to_le_bytes());
                    v_row[cx * 2..cx * 2 + 2].copy_from_slice(&code(cr_sum / n + 0.5).to_le_bytes());
                }
            });
    }
    yuv.set_color_space(Space::BT2020NCL);
    yuv.set_color_range(Range::JPEG);
    let colours = (Space::BT2020NCL, Primaries::BT2020, TransferCharacteristic::SMPTE2084);
    let settings = AvifSettings { depth: 10, ..*settings };
    let avif = write(yuv, colours, &settings)?;
    // Without them the file is still a correct HDR picture, tone mapped from 10 000 nits.
    Ok(with_light(&avif, &image.light()).unwrap_or(avif))
}

/// 0…1 → a full-range 10-bit code.
fn code(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 1023.0).round() as u16
}

/// Encodes one picture and wraps it in an AVIF file.
fn write(
    mut yuv: frame::Video,
    (space, primaries, transfer): (Space, Primaries, TransferCharacteristic),
    settings: &AvifSettings,
) -> Result<Vec<u8>, ImageError> {
    let (av1, codec) = Av1::find()?;
    yuv.set_pts(Some(0));
    let memory = Memory::default();
    let io = format::context::StreamIo::from_write_seek(memory.clone()).map_err(err("muxer"))?;
    let mut octx = format::output_to_stream(io, None, Some("avif")).map_err(err("muxer"))?;
    let mut ctx = codec::Context::new_with_codec(codec).encoder().video().map_err(err("encoder"))?;
    ctx.set_width(yuv.width());
    ctx.set_height(yuv.height());
    ctx.set_format(yuv.format());
    ctx.set_time_base(Rational(1, 1));
    ctx.set_color_range(Range::JPEG);
    ctx.set_colorspace(space);
    ctx.set_color_primaries(primaries);
    ctx.set_color_transfer_characteristic(transfer);
    if octx.format().flags().contains(format::Flags::GLOBAL_HEADER) {
        ctx.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    // libavif's mapping: quality 0..=100 to a quantizer 63..=0 (0 would be lossless).
    let quality = i32::from(settings.quality.min(100));
    let quantizer = (((100 - quality) * 63 + 50) / 100).max(1);
    let mut options = ffmpeg_next::Dictionary::new();
    options.set("crf", &quantizer.to_string());
    // Every core: FFmpeg's encoders take one unless told (libaom three times faster at 4K, the same file).
    options.set("threads", "0");
    match av1 {
        // All-intra, the tune for still pictures (libaom 3.12 and later). Its speeds are slower than SVT-AV1's: two
        // steps up (2 to 8, FFmpeg's last) keep a 4K capture near a third of a second at the fastest.
        Av1::Aom => {
            options.set("usage", "allintra");
            options.set("still-picture", "1");
            options.set("cpu-used", &(settings.speed.min(AVIF_MAX_SPEED) + 2).to_string());
            options.set("aom-params", "tune=iq");
        }
        // Still-picture mode and the tune for still pictures (IQ).
        Av1::Svt => {
            options.set("preset", &(settings.speed.min(AVIF_MAX_SPEED) + 4).to_string());
            options.set("svtav1-params", "avif=1:tune=3");
        }
    }
    let mut encoder = ctx.open_with(options).map_err(err("encoder"))?;
    let mut stream = octx.add_stream(codec).map_err(err("stream"))?;
    stream.set_parameters(&encoder);
    octx.write_header().map_err(err("header"))?;
    let time_base = octx.stream(0).map_or(Rational(1, 1), |s| s.time_base());
    encoder.send_frame(&yuv).map_err(err("encode"))?;
    encoder.send_eof().map_err(err("encode"))?;
    let mut packet = Packet::empty();
    while received(encoder.receive_packet(&mut packet)).map_err(err("encode"))? {
        packet.set_stream(0);
        packet.rescale_ts(Rational(1, 1), time_base);
        packet.write_interleaved(&mut octx).map_err(err("write"))?;
    }
    octx.write_trailer().map_err(err("trailer"))?;
    drop(octx);
    Ok(memory.take())
}

/// A box of an ISO BMFF file: its type and where it starts, its contents start and it ends.
struct Bmff {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

/// The boxes laid one after another in `data[range]`; `None` if they do not fill it exactly (or use the 64-bit and
/// to-the-end sizes, which FFmpeg's AVIF never does).
fn boxes(data: &[u8], range: std::ops::Range<usize>) -> Option<Vec<Bmff>> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let size = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
        let kind = data.get(at + 4..at + 8)?.try_into().ok()?;
        if size < 8 || at + size > range.end {
            return None;
        }
        out.push(Bmff { kind, start: at, body: at + 8, end: at + size });
        at += size;
    }
    Some(out)
}

fn find<'a>(boxes: &'a [Bmff], kind: &[u8; 4]) -> Option<&'a Bmff> {
    boxes.iter().find(|b| &b.kind == kind)
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// The AVIF FFmpeg wrote with `clli` and `mdcv` properties on its picture (its muxer writes them for MP4 tracks only),
/// so viewers tone map from the picture's light and screen rather than 10 000 nits; `None` when the file is not laid
/// out as that muxer lays it.
fn with_light(avif: &[u8], light: &Light) -> Option<Vec<u8>> {
    let mut properties = Vec::with_capacity(44);
    properties.extend_from_slice(&12u32.to_be_bytes());
    properties.extend_from_slice(b"clli");
    for nits in [light.max_cll.ceil(), light.max_fall.round()] {
        properties.extend_from_slice(&(nits.min(65_535.0) as u16).to_be_bytes());
    }
    properties.extend_from_slice(&32u32.to_be_bytes());
    properties.extend_from_slice(b"mdcv");
    // Green, blue, red, as HEVC's SEI orders them, then the white; x, y in 0.00002.
    let [red, green, blue] = Light::PRIMARIES;
    for v in [green, blue, red, Light::WHITE].iter().flatten() {
        properties.extend_from_slice(&((v * 50_000.0).round() as u16).to_be_bytes());
    }
    // The brightest and the darkest light, in 0.0001 nits.
    for nits in [f64::from(light.peak), Light::BLACK_NITS] {
        properties.extend_from_slice(&((nits * 10_000.0).round() as u32).to_be_bytes());
    }
    with_properties(avif, &properties, 2)
}

/// The AVIF FFmpeg wrote with `count` more `properties` (whole boxes) on its picture.
fn with_properties(avif: &[u8], properties: &[u8], count: u8) -> Option<Vec<u8>> {
    let top = boxes(avif, 0..avif.len())?;
    let meta = find(&top, b"meta")?;
    // A full box: version and flags first.
    let in_meta = boxes(avif, meta.body + 4..meta.end)?;
    let iloc = find(&in_meta, b"iloc")?;
    let iprp = find(&in_meta, b"iprp")?;
    let primary = match find(&in_meta, b"pitm") {
        Some(pitm) => u16_at(avif, pitm.body + 4)?,
        None => 1,
    };
    let in_iprp = boxes(avif, iprp.body..iprp.end)?;
    let ipco = find(&in_iprp, b"ipco")?;
    let ipma = find(&in_iprp, b"ipma")?;
    let first = boxes(avif, ipco.body..ipco.end)?.len() + 1;

    // Associations as single bytes: version 0, flags without bit 0.
    if avif.get(ipma.body..ipma.body + 4)? != [0, 0, 0, 0] || first + usize::from(count) > 0x80 {
        return None;
    }
    let entries = u32::from_be_bytes(avif.get(ipma.body + 4..ipma.body + 8)?.try_into().ok()?);
    let mut at = ipma.body + 8;
    let mut count_at = None;
    for _ in 0..entries {
        let (item, count) = (u16_at(avif, at)?, *avif.get(at + 2)?);
        if item == primary {
            count_at = Some(at + 2);
        }
        at += 3 + usize::from(count);
    }
    let count_at = count_at?;
    let associated = count_at + 1 + usize::from(avif[count_at]);
    if avif[count_at] > 0xff - count || at != ipma.end {
        return None;
    }

    let associations: Vec<u8> = (first as u8..).take(usize::from(count)).collect();

    // Where the bytes go, in the order of the file; a byte of the original moves by all that is put at or before it.
    let mut inserts = [(ipco.end, properties), (associated, associations.as_slice())];
    inserts.sort_by_key(|i| i.0);
    let moved = |p: usize| p + inserts.iter().filter(|i| i.0 <= p).map(|i| i.1.len()).sum::<usize>();
    let mut out = Vec::with_capacity(avif.len() + properties.len() + associations.len());
    let mut from = 0;
    for (at, bytes) in inserts {
        out.extend_from_slice(&avif[from..at]);
        out.extend_from_slice(bytes);
        from = at;
    }
    out.extend_from_slice(&avif[from..]);

    let grow = |out: &mut [u8], at: usize, by: usize| -> Option<()> {
        let field = out.get_mut(at..at + 4)?;
        let size = u32::from_be_bytes((&*field).try_into().ok()?) as usize + by;
        field.copy_from_slice(&u32::try_from(size).ok()?.to_be_bytes());
        Some(())
    };
    let added = properties.len() + associations.len();
    grow(&mut out, moved(meta.start), added)?;
    grow(&mut out, moved(iprp.start), added)?;
    grow(&mut out, moved(ipco.start), properties.len())?;
    grow(&mut out, moved(ipma.start), associations.len())?;
    out[moved(count_at)] += count;

    // The pictures' places in the file: version 0, 32-bit offsets and lengths, no base offset.
    if avif.get(iloc.body..iloc.body + 6)? != [0, 0, 0, 0, 0x44, 0] {
        return None;
    }
    let items = u16_at(avif, iloc.body + 6)?;
    let mut at = iloc.body + 8;
    for _ in 0..items {
        let extents = u16_at(avif, at + 4)?;
        at += 6;
        for _ in 0..extents {
            let offset = u32::from_be_bytes(avif.get(at..at + 4)?.try_into().ok()?) as usize;
            let field = moved(at);
            out[field..field + 4].copy_from_slice(&u32::try_from(moved(offset)).ok()?.to_be_bytes());
            at += 8;
        }
    }
    (at == iloc.end).then_some(out)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::Decoded, ImageError> {
    ffmpeg_next::init().map_err(err("init"))?;
    let io = format::context::StreamIo::from_read_seek(Cursor::new(bytes.to_vec())).map_err(err("open"))?;
    let mut input = format::input_from_stream(io, None, None).map_err(err("open"))?;
    let stream = input.streams().best(media::Type::Video).ok_or_else(|| ImageError::Avif("no picture".into()))?;
    let index = stream.index();
    // SAFETY: the parameters of a live stream.
    let (w, h) = unsafe {
        let p = stream.parameters().as_ptr();
        ((*p).width, (*p).height)
    };
    crate::decode::check_size(u64::try_from(w).unwrap_or(0), u64::try_from(h).unwrap_or(0))?;
    let icc = side_data(&stream, ffi::AVPacketSideDataType::AV_PKT_DATA_ICC_PROFILE);
    let orientation = side_data(&stream, ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX)
        .map_or(Orientation::NoTransforms, |matrix| orientation(&matrix));
    let ctx = codec::Context::from_parameters(stream.parameters()).map_err(err("decoder"))?;
    // dav1d, never the AV1 decoder of FFmpeg itself, which needs the graphics card.
    let dav1d = decoder::find_by_name("libdav1d").ok_or_else(|| ImageError::Avif("no dav1d in this FFmpeg".into()))?;
    let mut decoder = ctx.decoder().open_as(dav1d).and_then(|o| o.video()).map_err(err("decoder"))?;
    let mut picture = frame::Video::empty();
    let mut got = false;
    for (s, packet) in input.packets() {
        if s.index() == index && decoder.send_packet(&packet).is_ok() {
            got = decoder.receive_frame(&mut picture).is_ok();
            if got {
                break;
            }
        }
    }
    if !got {
        decoder.send_eof().map_err(err("decode"))?;
        decoder.receive_frame(&mut picture).map_err(err("decode"))?;
    }
    let (width, height) = (picture.width(), picture.height());
    if width == 0 || height == 0 {
        return Err(ImageError::Avif("empty picture".into()));
    }
    crate::decode::check_size(u64::from(width), u64::from(height))?;
    if picture.color_transfer_characteristic() == TransferCharacteristic::SMPTE2084 {
        return Ok(upright(decode_hdr(&picture)?, orientation));
    }
    let mut rgba = allocated(Pixel::RGBA, width, height)?;
    rgba.set_color_space(Space::RGB);
    rgba.set_color_range(Range::JPEG);
    scale(&picture, &mut rgba)?;
    let stride = rgba.stride(0);
    let row = width as usize * 4;
    let mut out = Vec::with_capacity(row * height as usize);
    for line in rgba.data(0).chunks(stride).take(height as usize) {
        out.extend_from_slice(&line[..row]);
    }
    // Phones name Display P3 by its number, without a profile.
    let icc = icc.or_else(|| {
        (picture.color_primaries() == Primaries::SMPTE432)
            .then(|| moxcms::ColorProfile::new_display_p3().encode().ok())
            .flatten()
    });
    Ok(upright(crate::decode::finish(width, height, out, icc.as_deref()), orientation))
}

/// What the file says of the picture of `stream` beside its pixels.
fn side_data(stream: &format::stream::Stream<'_>, kind: ffi::AVPacketSideDataType) -> Option<Vec<u8>> {
    // SAFETY: the parameters of a live stream; FFmpeg gives the size of the data it points to, copied here.
    unsafe {
        let p = stream.parameters().as_ptr();
        let data = ffi::av_packet_side_data_get((*p).coded_side_data, (*p).nb_coded_side_data, kind);
        if data.is_null() || (*data).data.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts((*data).data, (*data).size).to_vec())
    }
}

/// How FFmpeg's display matrix (3 × 3 native 32-bit numbers, a pixel as a row before it) turns the picture: AVIF only
/// has quarter turns and mirrors.
fn orientation(matrix: &[u8]) -> Orientation {
    let sign = |i: usize| matrix.as_chunks::<4>().0.get(i).map_or(0, |v| i32::from_ne_bytes(*v).signum());
    match (sign(0), sign(1), sign(3), sign(4)) {
        (-1, 0, 0, 1) => Orientation::FlipHorizontal,
        (1, 0, 0, -1) => Orientation::FlipVertical,
        (-1, 0, 0, -1) => Orientation::Rotate180,
        (0, 1, -1, 0) => Orientation::Rotate90,
        (0, -1, 1, 0) => Orientation::Rotate270,
        (0, 1, 1, 0) => Orientation::Rotate90FlipH,
        (0, -1, -1, 0) => Orientation::Rotate270FlipH,
        _ => Orientation::NoTransforms,
    }
}

/// An HDR (PQ) picture, tone-mapped directly to SDR BGRA.
fn decode_hdr(picture: &frame::Video) -> Result<crate::Decoded, ImageError> {
    let (width, height) = (picture.width(), picture.height());
    let mut rgb = allocated(Pixel::RGB48LE, width, height)?;
    rgb.set_color_space(Space::RGB);
    rgb.set_color_range(Range::JPEG);
    scale(picture, &mut rgb)?;
    let stride = rgb.stride(0);
    let (data, columns) = (rgb.data(0), width as usize);
    let bgra = crate::hdr::pq_to_sdr(columns * height as usize, |i| {
        let at = i / columns * stride + i % columns * 6;
        let c = |i: usize| f32::from(u16::from_le_bytes([data[at + i], data[at + i + 1]])) / 65535.0;
        [c(0), c(2), c(4)]
    });
    Ok(crate::Decoded { width, height, bgra })
}

/// `src` into `dst` (allocated), with the matrix and range each frame declares. Only those change: `dst` takes the
/// primaries and transfer of `src`, or swscale would convert them too.
pub(crate) fn scale(src: &frame::Video, dst: &mut frame::Video) -> Result<(), ImageError> {
    Scaler::new()?.run(src, dst)
}

/// A colour converter, kept for many frames of the same size (an animation): made once, with its threads.
pub(crate) struct Scaler(*mut ffi::SwsContext);

impl Scaler {
    pub(crate) fn new() -> Result<Self, ImageError> {
        // SAFETY: a fresh context, freed by `Drop`.
        unsafe {
            let ctx = ffi::sws_alloc_context();
            if ctx.is_null() {
                return Err(ImageError::Avif("cannot allocate a scaler".into()));
            }
            let flags = ffi::SwsFlags::SWS_BICUBIC as u32
                | ffi::SwsFlags::SWS_ACCURATE_RND as u32
                | ffi::SwsFlags::SWS_FULL_CHR_H_INT as u32;
            ffi::av_opt_set_int(ctx.cast(), c"sws_flags".as_ptr(), i64::from(flags), 0);
            ffi::av_opt_set_int(ctx.cast(), c"threads".as_ptr(), 0, 0);
            Ok(Self(ctx))
        }
    }

    /// Converts `src` into `dst` (allocated, its format and size set). The context sets itself up again if the frames
    /// change.
    pub(crate) fn run(&mut self, src: &frame::Video, dst: &mut frame::Video) -> Result<(), ImageError> {
        // SAFETY: both frames are live and allocated, and swscale only reads `src`; the context is ours.
        let code = unsafe {
            let (from, to) = (src.as_ptr(), dst.as_mut_ptr());
            (*to).color_primaries = (*from).color_primaries;
            (*to).color_trc = (*from).color_trc;
            ffi::sws_scale_frame(self.0, to, from)
        };
        if code < 0 {
            return Err(err("convert")(ffmpeg_next::Error::from(code)));
        }
        Ok(())
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: allocated by `sws_alloc_context`, freed once.
        unsafe { ffi::sws_free_context(&raw mut self.0) };
    }
}

// SAFETY: the context is used by one thread at a time (through `&mut`).
unsafe impl Send for Scaler {}

/// Test helper: tightly packed RGB8.
#[cfg(test)]
pub(crate) fn decode_rgb(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let d = decode(bytes)?;
    let rgb = d.bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    Ok((d.width, d.height, rgb))
}

/// Test helper: `avif` with the property `kind` holding `body`.
#[cfg(test)]
pub(crate) fn with_property(avif: &[u8], kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = (body.len() as u32 + 8).to_be_bytes();
    with_properties(avif, &[&size, kind.as_slice(), body].concat(), 1).expect("laid out as FFmpeg does")
}
