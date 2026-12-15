// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// The PQ code (16 bits) of `nits`.
fn pq(nits: f64) -> u16 {
    let (m1, m2) = (0.159_301_757_812_5, 78.843_75);
    let (c1, c2, c3) = (0.835_937_5, 18.851_562_5, 18.687_5);
    let y = (nits / 10_000.0).powf(m1);
    let e = ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2);
    (e * 65_535.0).round() as u16
}

#[test]
fn hdr_is_tone_mapped_white_to_white_and_highlights_rolled_off() {
    // A clip made on a monitor whose SDR white is 240 nits, 1000 at its peak.
    let tone = ToneMap::new(240.0, 1000.0, 60.0);
    let h = 1000.0 / 240.0;
    let grey = |nits: f64| tone.pixel([pq(nits); 3], h)[0];
    assert_eq!(tone.pixel([0; 3], h), [0, 0, 0, 255]);
    // Dim light keeps its level.
    let expected = colour::srgb_encode(0.1) * 255.0;
    assert!((f32::from(grey(24.0)) - expected).abs() <= 2.0);
    // Brighter keeps getting brighter up to the peak, never clipped before it.
    let levels: Vec<u8> = [240.0, 400.0, 600.0, 900.0].iter().map(|&n| grey(n)).collect();
    assert!(levels.windows(2).all(|w| w[0] < w[1]), "{levels:?}");
    assert_eq!(grey(1000.0), 255);
    assert_eq!(grey(10_000.0), 255);
    // Hue kept: a bright red stays red, not white.
    let red = tone.pixel([pq(2000.0), pq(5.0), pq(5.0)], h);
    assert!(red[2] == 255 && red[1] < 120 && red[0] < 120, "{red:?}");
}

#[test]
fn a_frame_without_highlights_keeps_the_clip_s_sdr_white() {
    let tone = ToneMap::new(240.0, 1000.0, 60.0);
    // Two pixels of 16-bit PQ: SDR white and 80 % of it.
    let frame =
        |nits: [f64; 2]| -> Vec<u8> { nits.iter().flat_map(|&n| [pq(n); 3]).flat_map(u16::to_le_bytes).collect() };
    let mut out = vec![0; 8];
    tone.run(&frame([240.0, 192.0]), 12, 2, 1, &mut out);
    assert_eq!(&out[..3], &[255; 3]);
    let light_grey = (colour::srgb_encode(0.8) * 255.0).round();
    assert!((f32::from(out[4]) - light_grey).abs() <= 1.0, "{}", out[4]);
    // A highlight comes: followed quickly, white is rolled off; after a seek, at once.
    tone.reset();
    tone.run(&frame([240.0, 1000.0]), 12, 2, 1, &mut out);
    assert!(out[0] < 250, "{}", out[0]);
    assert_eq!(&out[4..7], &[255; 3]);
}

fn clip(frames: &[(i64, bool, usize)]) -> Clip {
    Clip {
        path: PathBuf::new(),
        width: 1920,
        height: 1080,
        rate: Rational(60, 1),
        time_base: Rational(1, 60),
        frames: frames.iter().map(|&(pts, key, decode)| Frame { pts, key, decode }).collect(),
        audio_tracks: 0,
        codec: "h264".into(),
        hdr: false,
        deep: false,
        hdr10: None,
        sdr_white_nits: REFERENCE_WHITE,
        video: 0,
    }
}

#[test]
fn cloned_clips_share_the_immutable_frame_index() {
    let original = clip(&[(0, true, 0), (1, false, 1), (2, false, 2)]);
    let worker = original.clone();
    assert!(Arc::ptr_eq(&original.frames, &worker.frames));
    assert_eq!(original.time(2), worker.time(2));
    drop(original);
    assert_eq!(worker.frames[2].pts, 2);
}

#[test]
fn reused_preview_pixels_match_fresh_buffers_across_size_changes() {
    ffmpeg_next::init().unwrap();
    let mut src = frame::Video::new(Pixel::BGRA, 64, 48);
    for px in src.data_mut(0).as_chunks_mut::<4>().0 {
        *px = [17, 89, 133, 255];
    }
    let mut scaler = Scaler::new(None).unwrap();
    let mut buffer = vec![0x79; 64 * 48 * 4];
    for size in [(64, 48), (32, 24), (64, 48)] {
        let reused = scaler.run(&src, size, buffer).unwrap();
        let fresh = Scaler::new(None).unwrap().run(&src, size, Vec::new()).unwrap();
        assert_eq!(reused.bgra, fresh.bgra);
        buffer = reused.bgra;
        buffer.fill(0x79);
    }
}

#[test]
fn hdr_preview_is_identical_with_one_or_multiple_pool_workers() {
    let (w, h) = (257, 259);
    let stride = w * 6 + 14;
    let mut data = vec![0xff; stride * h];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let value = (10_000 + (x * 71 + y * 37 + c * 7919) % 50_000) as u16;
                let at = y * stride + x * 6 + c * 2;
                data[at..at + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    let render = |threads| {
        let tone = ToneMap::new(240.0, 1000.0, 60.0);
        let mut output = vec![0; w * h * 4];
        rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
            tone.run(&data, stride, w, h, &mut output);
        });
        output
    };
    assert_eq!(render(1), render(4));
}

#[test]
fn a_part_from_a_key_frame_is_copied_as_it_is() {
    // Two GOPs of three frames, no reordering.
    let c = clip(&[(0, true, 0), (1, false, 1), (2, false, 2), (3, true, 3), (4, false, 4), (5, false, 5)]);
    assert!(c.lossless(0, 5));
    assert!(c.lossless(3, 4));
    assert!(!c.lossless(1, 4), "starts between two key frames");
    assert_eq!(c.key_before(5), 3);
    assert_eq!(c.key_before(2), 0);
}

#[test]
fn a_part_that_ends_before_a_reordered_frame_is_encoded_again() {
    // I P B B: the P frame (shown 3rd) is stored before the two B frames.
    let c = clip(&[(0, true, 0), (1, false, 2), (2, false, 3), (3, false, 1)]);
    assert!(c.lossless(0, 3));
    // Frames 0..=1 need packet 2, which comes after packet 1 (shown last).
    assert!(!c.lossless(0, 1));
}
