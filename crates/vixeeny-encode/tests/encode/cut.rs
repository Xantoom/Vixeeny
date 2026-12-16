// SPDX-License-Identifier: GPL-3.0-or-later
//! Cutting a recording to the frame: the list of frames, the preview's pictures and sound, and the two ways of writing
//! a part (packets copied from a key frame, or the video encoded again). Needs the native build:
//! `cargo xtask build-native ffmpeg`.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use ffmpeg_next::ffi;

use vixeeny_encode::audio::{AudioCodec, AudioTrackConfig};
use vixeeny_encode::clock::Fps;
use vixeeny_encode::cut::{Clip, Next, Pictures, Reencode, Sound, export};
use vixeeny_encode::recorder::{FrameFormat, OutputContainer, RecordConfig, Recorder, VideoFrame};
use vixeeny_encode::registry::{PresetName, Registry};

use crate::common::scratch;

const MS: i64 = 1_000_000;
const FPS: usize = 30;

/// Frame `i`: its number drawn as the brightness of the whole picture, so that a decoded frame tells which one it is.
fn frame(i: usize) -> VideoFrame {
    let v = (i * 2 % 256) as u8;
    VideoFrame {
        width: 320,
        height: 180,
        stride: 320 * 4,
        format: FrameFormat::Bgra8,
        data: [v, v, v, 255].repeat(320 * 180),
    }
}

/// Records `seconds` at 30 fps, a key frame every second, with two audio tracks.
fn recording(dir: &Path, seconds: usize) -> PathBuf {
    recording_with(dir, seconds, false)
}

/// The same, in HDR (x265, 10 bits, BT.2020 PQ) when `hdr`: every frame the reference white.
fn recording_with(dir: &Path, seconds: usize, hdr: bool) -> PathBuf {
    recording_of(dir, seconds, hdr, &[])
}

/// The same with these encoder options too.
fn recording_of(dir: &Path, seconds: usize, hdr: bool, extra: &[(&str, &str)]) -> PathBuf {
    let registry = Registry::builtin().unwrap();
    let id = if hdr { "libx265" } else { "libx264" };
    let mut cfg = crate::common::config(&registry, id, PresetName::Performance);
    cfg.options.extend(extra.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())));
    let track = |title: &str| AudioTrackConfig {
        title: title.into(),
        codec: AudioCodec::Aac,
        bitrate_kbps: 128,
        vbr: true,
        channels: 2,
    };
    let cfg = RecordConfig {
        container: OutputContainer::Mp4Hybrid,
        fps: Fps::whole(FPS as u32),
        depth: if hdr { 10 } else { 8 },
        hdr,
        peak_nits: 603.0,
        sdr_white_nits: if hdr { 240.0 } else { 203.0 },
        audio: vec![track("Game"), track("Mic")],
        ..cfg
    };
    let out = dir.join("rec.mp4");
    let path = out.clone();
    let rec = Recorder::start(cfg, Box::new(move |_| path.clone())).unwrap();
    // 20 ms blocks of a tone; a video frame every 33 ms.
    let mut next_frame = 0;
    for k in 0..seconds * 50 {
        let t = k as i64 * 20 * MS;
        let block: Vec<f32> = (0..960)
            .flat_map(|i| {
                let v = ((k * 960 + i) as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin();
                [v * 0.5, v * 0.5]
            })
            .collect();
        rec.push_audio(0, block.clone());
        rec.push_audio(1, block);
        while (next_frame as i64) * 1_000 * MS / FPS as i64 <= t {
            let picture = if hdr { white_hdr() } else { frame(next_frame) };
            rec.push_frame(next_frame as i64 * 1_000 * MS / FPS as i64, picture);
            next_frame += 1;
        }
    }
    rec.stop(seconds as i64 * 1_000 * MS).unwrap();
    out
}

/// An scRGB frame at 2.5 (200 nits, about the reference white of HDR).
fn white_hdr() -> VideoFrame {
    let px: Vec<u8> = [0x4100_u16, 0x4100, 0x4100, 0x3c00].iter().flat_map(|v| v.to_le_bytes()).collect();
    VideoFrame { width: 320, height: 180, stride: 320 * 8, format: FrameFormat::ScRgbHalf, data: px.repeat(320 * 180) }
}

/// The frame number a picture shows (its brightness).
fn number(bgra: &[u8]) -> usize {
    let sum: u64 = bgra.iter().step_by(4).map(|&b| u64::from(b)).sum();
    let mean = sum as f64 / (bgra.len() / 4) as f64;
    // Limited-range YUV and back: about 16..235 squeezed back to 0..255.
    (mean / 2.0).round() as usize
}

fn reencode() -> Reencode {
    let registry = Registry::builtin().unwrap();
    let RecordConfig { encoder, options, .. } = crate::common::config(&registry, "libx264", PresetName::Performance);
    Reencode::new(encoder, options, 8)
}

#[test]
fn the_clip_lists_its_frames_and_key_frames() {
    let dir = scratch("list");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    assert_eq!(clip.frames.len(), 3 * FPS);
    assert_eq!((clip.width, clip.height), (320, 180));
    assert_eq!(clip.audio_tracks, 2);
    let keys: Vec<usize> = (0..clip.frames.len()).filter(|&i| clip.frames[i].key).collect();
    assert_eq!(keys, [0, 30, 60]);
    assert!((clip.duration() - 3.0).abs() < 0.05, "{}", clip.duration());
    // x264 reorders its frames (B-frames): they are listed from the packets.
    assert!(!Clip::listed_by_index(&clip.path).unwrap());
}

#[test]
fn frames_shown_as_decoded_are_listed_from_the_index() {
    let dir = scratch("index");
    // Without B-frames, as the hardware encoders record.
    let path = recording_of(&dir, 3, false, &[("bf", "0")]);
    assert!(Clip::listed_by_index(&path).unwrap());
    let clip = Clip::open(&path).unwrap();
    assert_eq!(clip.frames.len(), 3 * FPS);
    let keys: Vec<usize> = (0..clip.frames.len()).filter(|&i| clip.frames[i].key).collect();
    assert_eq!(keys, [0, 30, 60]);
    assert!(clip.frames.iter().enumerate().all(|(i, f)| f.decode == i));
    // The preview finds the frames by these times.
    let mut pictures = Pictures::open_with(&clip, false).unwrap();
    pictures.seek(45).unwrap();
    let (i, picture) = pictures.read((320, 180)).unwrap().unwrap();
    assert_eq!((i, number(&picture.bgra)), (45, 45));
}

#[test]
fn a_seek_goes_on_from_the_decoder_and_a_read_can_be_given_up() {
    let dir = scratch("seek-on");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let mut pictures = Pictures::open_with(&clip, false).unwrap();
    let shown = |pictures: &mut Pictures, frame: usize| {
        pictures.seek(frame).unwrap();
        let (i, picture) = pictures.read((320, 180)).unwrap().unwrap();
        assert_eq!((i, number(&picture.bgra)), (frame, frame));
    };
    shown(&mut pictures, 35);
    // Further on, before the next key frame (60): decoded on from 36.
    shown(&mut pictures, 50);
    // A newer request comes while the frames before 70 are decoded: given up...
    pictures.seek(70).unwrap();
    assert!(matches!(pictures.read_unless((320, 180), &|| true).unwrap(), Next::Stopped));
    // ... and the next seek goes on from there, or back.
    shown(&mut pictures, 80);
    shown(&mut pictures, 10);
}

#[test]
fn frames_shown_out_of_decoding_order_are_listed_from_the_packets() {
    let dir = scratch("reordered");
    // x265 reorders its frames too.
    let path = recording_with(&dir, 2, true);
    assert!(!Clip::listed_by_index(&path).unwrap());
    let clip = Clip::open(&path).unwrap();
    assert_eq!(clip.frames.len(), 2 * FPS);
    assert!(clip.frames.windows(2).all(|w| w[0].pts < w[1].pts));
    let keys: Vec<usize> = (0..clip.frames.len()).filter(|&i| clip.frames[i].key).collect();
    assert_eq!(keys, [0, 30]);
}

#[test]
fn the_preview_decodes_the_frame_asked_for_and_the_ones_after() {
    let dir = scratch("preview");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let mut pictures = Pictures::open(&clip).unwrap();
    for target in [45, 10, 89, 0, 31] {
        pictures.seek(target).unwrap();
        let (i, picture) = pictures.read((160, 90)).unwrap().unwrap();
        assert_eq!(i, target);
        assert_eq!((picture.width, picture.height), (160, 90));
        assert_eq!(picture.bgra.len(), 160 * 90 * 4);
        let shown = number(&picture.bgra);
        assert!(shown.abs_diff(target) <= 1, "frame {target} shows {shown}");
        if target < 89 {
            assert_eq!(pictures.read((160, 90)).unwrap().unwrap().0, target + 1);
        }
    }
}

#[test]
fn the_graphics_card_and_the_processor_show_the_same_frames() {
    let dir = scratch("hardware");
    let clip = Clip::open(&recording(&dir, 2)).unwrap();
    let mut card = Pictures::open(&clip).unwrap();
    let mut cpu = Pictures::open_with(&clip, false).unwrap();
    assert!(!cpu.hardware());
    if !card.hardware() {
        vixeeny_common::skip_test("no hardware video decoder");
        return;
    }
    for target in [0, 37, 12, 59] {
        card.seek(target).unwrap();
        cpu.seek(target).unwrap();
        let (a, pa) = card.read((160, 90)).unwrap().unwrap();
        let (b, pb) = cpu.read((160, 90)).unwrap().unwrap();
        assert_eq!((a, b), (target, target));
        assert!(number(&pa.bgra).abs_diff(number(&pb.bgra)) <= 1);
        // The same picture, but for the filters of the two scalers.
        let diff: u64 = pa.bgra.iter().zip(&pb.bgra).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
        assert!(diff / pa.bgra.len() as u64 <= 8, "mean difference {}", diff / pa.bgra.len() as u64);
    }
    assert!(card.scaled_on_card(), "the card scales what it decodes");
}

#[test]
fn an_hdr_clip_is_previewed_in_sdr() {
    let dir = scratch("hdr");
    let clip = Clip::open(&recording_with(&dir, 1, true)).unwrap();
    assert!(clip.hdr && clip.deep);
    // The monitor's SDR white the recording noted: 200 nits under it shows as a light grey.
    assert_eq!(clip.sdr_white_nits, 240.0);
    for hardware in [true, false] {
        let mut pictures = Pictures::open_with(&clip, hardware).unwrap();
        pictures.seek(10).unwrap();
        let (_, picture) = pictures.read((160, 90)).unwrap().unwrap();
        if hardware && pictures.hardware() {
            assert!(pictures.scaled_on_card(), "the card scales the HDR frames too");
        }
        let centre = &picture.bgra[(45 * 160 + 80) * 4..][..4];
        // Shown as PQ codes it would be a mid grey (≈ 150); tone mapped under a 240-nit white, 200 nits is about 235
        // (and 254 under the default 203).
        assert!(centre[..3].iter().all(|&c| (225..=245).contains(&c)), "{centre:?} (card: {})", pictures.hardware());
    }
}

#[test]
fn the_preview_sound_mixes_the_tracks_from_where_it_is_asked() {
    let dir = scratch("sound");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let mut sound = Sound::open(&clip).unwrap().unwrap();
    sound.seek(1.0).unwrap();
    let mut total = 0;
    let mut peak = 0.0_f32;
    while let Some(block) = sound.read().unwrap() {
        assert_eq!(block.len() % 2, 0);
        total += block.len() / 2;
        peak = block.iter().fold(peak, |p, v| p.max(v.abs()));
    }
    // About two seconds left, the two tracks added (each at half volume).
    let seconds = total as f64 / 48_000.0;
    assert!((seconds - 2.0).abs() < 0.1, "{seconds} s");
    assert!(peak > 0.7, "peak {peak}");
}

/// The peak brightness the HDR10 metadata of `path` names: the mastering display's and the brightest pixel's.
fn hdr10_peaks(path: &Path) -> Option<(i32, u32)> {
    let input = ffmpeg_next::format::input(path).unwrap();
    let stream = input.streams().best(ffmpeg_next::media::Type::Video).unwrap();
    // SAFETY: the parameters of a live stream; the side data is read at FFmpeg's layouts (AVMasteringDisplayMetadata: 8
    // rationals, then the maximum; AVContentLightMetadata).
    unsafe {
        let par = stream.parameters().as_ptr();
        let find = |kind| {
            let sd = ffi::av_packet_side_data_get((*par).coded_side_data, (*par).nb_coded_side_data, kind);
            (!sd.is_null()).then(|| (*sd).data)
        };
        let mastering = find(ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA)?;
        let light = find(ffi::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL)?;
        let max = mastering.cast::<ffi::AVRational>().add(9).read_unaligned();
        Some((max.num / max.den.max(1), light.cast::<u32>().read_unaligned()))
    }
}

#[test]
fn an_hdr_part_keeps_the_hdr10_metadata_of_the_recording() {
    let dir = scratch("hdr-export");
    let clip = Clip::open(&recording_with(&dir, 2, true)).unwrap();
    assert_eq!(hdr10_peaks(&clip.path), Some((603, 603)));
    let registry = Registry::builtin().unwrap();
    let encoder = registry.get("libx265").unwrap().clone();
    let options =
        encoder.presets.get(PresetName::Performance).iter().map(|(k, v)| (k.clone(), v.to_ffmpeg())).collect();
    let reencode = Reencode::new(encoder, options, 10);
    let never = AtomicBool::new(false);
    let encoded = dir.join("encoded.mp4");
    export(&clip, (10, 40), &encoded, Some(&reencode), &|_| {}, &never).unwrap();
    assert!(Clip::open(&encoded).unwrap().hdr);
    assert_eq!(hdr10_peaks(&encoded), Some((603, 603)));
}

#[test]
fn a_part_from_a_key_frame_is_copied_and_another_one_encoded_again() {
    let dir = scratch("export");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let never = AtomicBool::new(false);

    // From a key frame: the packets as they are, no encoder needed.
    assert!(clip.lossless(30, 59));
    let copied = dir.join("copied.mp4");
    export(&clip, (30, 59), &copied, None, &|_| {}, &never).unwrap();
    let part = Clip::open(&copied).unwrap();
    assert_eq!(part.frames.len(), 30);
    assert_eq!(part.audio_tracks, 2);
    let mut pictures = Pictures::open(&part).unwrap();
    pictures.seek(0).unwrap();
    let (_, first) = pictures.read((32, 18)).unwrap().unwrap();
    assert!(number(&first.bgra).abs_diff(30) <= 1);

    // Between two key frames: refused without an encoder, then encoded again.
    assert!(!clip.lossless(10, 40));
    let encoded = dir.join("encoded.mp4");
    assert!(export(&clip, (10, 40), &encoded, None, &|_| {}, &never).is_err());
    let last = std::cell::Cell::new(0.0);
    export(&clip, (10, 40), &encoded, Some(&reencode()), &|p| last.set(p), &never).unwrap();
    assert!((last.get() - 1.0).abs() < f32::EPSILON);
    let part = Clip::open(&encoded).unwrap();
    assert_eq!(part.frames.len(), 31);
    assert!(part.frames[0].key);
    assert!((part.time(0)).abs() < 1e-9);
    let mut pictures = Pictures::open(&part).unwrap();
    pictures.seek(0).unwrap();
    let (_, first) = pictures.read((32, 18)).unwrap().unwrap();
    assert!(number(&first.bgra).abs_diff(10) <= 1, "first frame shows {}", number(&first.bgra));
    pictures.seek(30).unwrap();
    let (_, end) = pictures.read((32, 18)).unwrap().unwrap();
    assert!(number(&end.bgra).abs_diff(40) <= 1);
    // The sound follows: about a second, from the cut on.
    let mut sound = Sound::open(&part).unwrap().unwrap();
    let mut total = 0;
    while let Some(block) = sound.read().unwrap() {
        total += block.len() / 2;
    }
    let seconds = total as f64 / 48_000.0;
    assert!((seconds - 31.0 / 30.0).abs() < 0.1, "{seconds} s");

    // A cancelled export leaves nothing behind.
    let cancelled = dir.join("cancelled.mp4");
    let stop = AtomicBool::new(true);
    let late = AtomicBool::new(false);
    let cancel_at_end = |p| {
        if p >= 1.0 {
            late.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let original = std::fs::read(&copied).unwrap();
    assert!(export(&clip, (30, 59), &copied, None, &cancel_at_end, &late).is_err());
    assert_eq!(std::fs::read(&copied).unwrap(), original);
    assert!(export(&clip, (10, 40), &cancelled, Some(&reencode()), &|_| {}, &stop).is_err());
    assert!(!cancelled.exists());
    let left: Vec<_> = std::fs::read_dir(&*dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part.tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The packet of sound that reaches the cut is copied too: without it, the part began with up to one packet of silence.
#[test]
fn a_copied_part_has_its_sound_from_its_first_frame() {
    use vixeeny_encode::ffmpeg::{format, media};
    let dir = scratch("copied-sound");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let copied = dir.join("copied.mkv");
    export(&clip, (30, 59), &copied, None, &|_| {}, &AtomicBool::new(false)).unwrap();
    let mut input = format::input(&copied).unwrap();
    let mut first = std::collections::HashMap::new();
    for (s, packet) in input.packets() {
        let tb = s.time_base();
        let ms = packet.pts().unwrap() as f64 * 1000.0 * f64::from(tb.0) / f64::from(tb.1);
        let picture = s.parameters().medium() == media::Type::Video;
        let t = first.entry(picture).or_insert(ms);
        *t = t.min(ms);
    }
    assert!(first[&false] <= first[&true] + 1.0, "sound from {} ms, picture from {} ms", first[&false], first[&true]);
}

#[test]
fn a_copy_for_a_network_is_smaller_with_fewer_frames_and_one_sound() {
    let dir = scratch("share");
    let clip = Clip::open(&recording(&dir, 3)).unwrap();
    let never = AtomicBool::new(false);
    let mut reencode = reencode();
    reencode.size = Some((160, 90));
    reencode.fps = Some(15);
    reencode.sound_kbps = Some(160);
    // From a key frame, yet encoded again: the copy differs from the clip.
    let shared = dir.join("shared.mp4");
    export(&clip, (30, 89), &shared, Some(&reencode), &|_| {}, &never).unwrap();
    let part = Clip::open(&shared).unwrap();
    assert_eq!((part.width, part.height), (160, 90));
    assert_eq!(part.frames.len(), 30);
    assert_eq!(part.audio_tracks, 1);
    assert_eq!(part.codec, "h264");
    assert!((part.duration() - 2.0).abs() < 0.1, "{}", part.duration());
    let mut pictures = Pictures::open(&part).unwrap();
    pictures.seek(0).unwrap();
    let (_, first) = pictures.read((32, 18)).unwrap().unwrap();
    assert!(number(&first.bgra).abs_diff(30) <= 1, "first frame shows {}", number(&first.bgra));
    pictures.seek(1).unwrap();
    let (_, second) = pictures.read((32, 18)).unwrap().unwrap();
    assert!(number(&second.bgra).abs_diff(32) <= 1, "second frame shows {}", number(&second.bgra));
    let mut sound = Sound::open(&part).unwrap().unwrap();
    let mut total = 0;
    while let Some(block) = sound.read().unwrap() {
        total += block.len() / 2;
    }
    let seconds = total as f64 / 48_000.0;
    assert!((seconds - 2.0).abs() < 0.1, "{seconds} s");
}
