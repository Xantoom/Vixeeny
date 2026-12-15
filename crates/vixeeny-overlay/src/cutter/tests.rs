// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn frames(n: usize, rate: f64, key_every: usize) -> Frames {
    Frames {
        times: (0..n).map(|i| i as f64 / rate).collect(),
        keys: (0..n).step_by(key_every).collect(),
        rate,
        aspect: 16.0 / 9.0,
    }
}

fn state(n: usize) -> CutState {
    CutState {
        position: 0,
        from: 0,
        to: n - 1,
        playing: false,
        volume: 1.0,
        muted: false,
        progress: None,
        lossless: true,
    }
}

fn preset(id: &str, name: &str, brand: &str, keywords: &str, detail: &str, height: u32, fps: u32) -> Preset {
    Preset {
        id: id.into(),
        name: name.into(),
        brand: brand.into(),
        keywords: keywords.into(),
        detail: detail.into(),
        codec: "h264".into(),
        height,
        fps,
    }
}

fn options() -> ExportOptions {
    ExportOptions {
        presets: vec![
            preset(ORIGINAL, "Original", "", "", "1440p60", 1440, 60),
            preset("discord", "Discord", "discord", "", "20 Mo · 720p30", 720, 30),
            preset("discord_nitro_basic", "Discord Nitro Basic", "discord", "", "50 Mo · 720p60", 720, 60),
            preset("discord_nitro", "Discord Nitro", "discord", "", "1 Go · 1080p60", 1080, 60),
            preset("x", "X", "x", "twitter", "2 min 20 s · 720p60", 720, 60),
            preset("x_premium", "X Premium", "x", "twitter", "1080p60", 1080, 60),
            preset("youtube", "YouTube", "youtube", "", "1080p60", 1080, 60),
            preset("tiktok", "TikTok", "tiktok", "", "10 min · 1080p60", 1080, 60),
            preset("bluesky", "Bluesky", "bluesky", "", "10 min · 300 Mo · 720p60", 720, 60),
            preset("reddit", "Reddit", "reddit", "", "15 min · 1 Go · 1080p60", 1080, 60),
            preset("instagram", "Instagram", "instagram", "", "3 min · 1080p30", 1080, 30),
            preset("threads", "Threads", "threads", "", "5 min · 1 Go · 1080p30", 1080, 30),
            preset("telegram", "Telegram", "telegram", "", "2 Go · 1080p60", 1080, 60),
        ],
        codecs: vec![
            Choice { id: "h264".into(), label: "H.264".into() },
            Choice { id: "hevc".into(), label: "HEVC".into() },
            Choice { id: "av1".into(), label: "AV1".into() },
        ],
        heights: vec![1440, 1080, 720, 480],
        fps: vec![60, 30],
    }
}

fn keys(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.key.as_str()).collect()
}

#[test]
fn times_read_as_minutes_seconds_and_milliseconds() {
    assert_eq!(format_time(0.0), "0:00.000");
    assert_eq!(format_time(12.3456), "0:12.346");
    assert_eq!(format_time(75.5), "1:15.500");
    assert_eq!(format_time(3725.0), "1:02:05.000");
    assert_eq!(format_seconds(46.9), "0:46");
    assert_eq!(format_seconds(7_200.0), "2:00:00");
}

#[test]
fn frames_are_found_by_time_and_key_frames_before_them() {
    let f = frames(90, 30.0, 30);
    assert_eq!(f.at(0.0), 0);
    assert_eq!(f.at(1.0), 30);
    assert_eq!(f.at(1.0 - 1e-6), 29);
    assert_eq!(f.at(99.0), 89);
    assert_eq!(f.first_at(1.0), 30);
    assert_eq!(f.first_at(1.0 - 1e-3), 30);
    assert_eq!(f.key_before(29), 0);
    assert_eq!(f.key_before(30), 30);
    assert_eq!(f.key_before(89), 60);
    assert!((f.duration() - 3.0).abs() < 1e-9);
}

#[test]
fn the_picture_keeps_its_proportions_in_its_card() {
    let l = Layout::new(1000.0, 800.0, 16.0 / 9.0);
    let (x, y, w, h) = l.video;
    assert!((w / h - 16.0 / 9.0).abs() < 1e-3);
    assert!(y >= TITLE_H && y + h <= l.bottom + 1e-3);
    assert!(x >= PAD && x + w <= 1000.0 - PAD + 1e-3);
    assert!((l.bottom - (800.0 - BOTTOM_H)).abs() < 1e-3);
}

#[test]
fn the_window_leaves_a_margin_above_and_below_and_is_centred() {
    let work = PhysicalRect::new(0, 0, 2560, 1400);
    let PhysicalRect { x, y, width: w, height: h } = placement(work, 1.0, 16.0 / 9.0);
    assert!(y > 0 && y + h as i32 <= 1400);
    assert!((y - (1400 - (y + h as i32))).abs() <= 1, "the same margin above and below");
    assert!((x - (2560 - (x + w as i32))).abs() <= 1, "centred");
    // As wide as the picture needs at that height, with the margins of its card.
    let video_h = h as f32 - TITLE_H - BOTTOM_H;
    assert!((w as f32 - video_h * 16.0 / 9.0 - 2.0 * PAD).abs() <= 1.0);
    // A narrow screen: never wider than it.
    let narrow = placement(PhysicalRect::new(0, 0, 1000, 1400), 1.0, 16.0 / 9.0);
    assert!(narrow.width <= 1000);
}

#[test]
fn the_handles_and_buttons_are_where_they_are_drawn() {
    let l = Layout::new(1200.0, 800.0, 16.0 / 9.0);
    let f = frames(300, 60.0, 60);
    let mut s = state(300);
    s.from = 60;
    s.to = 179;
    let centre = |(x, y, w, h): Box2| (x + w / 2.0, y + h / 2.0);
    let (x, y) = centre(l.handle(&f, &s, Target::From));
    assert_eq!(l.target_at(&f, &s, x, y), Target::From);
    let (x, y) = centre(l.handle(&f, &s, Target::To));
    assert_eq!(l.target_at(&f, &s, x, y), Target::To);
    for target in [
        Target::Minimise,
        Target::Close,
        Target::Play,
        Target::Previous,
        Target::Next,
        Target::Mute,
        Target::Volume,
        Target::Preset,
        Target::Codec,
        Target::Height,
        Target::Fps,
        Target::Save,
        Target::SaveAs,
    ] {
        let (x, y) = centre(l.part(target));
        assert_eq!(l.target_at(&f, &s, x, y), target);
    }
    // The middle of the strip moves the playhead; the title drags the window.
    let (sx, sy, sw, sh) = l.part(Target::Strip);
    assert_eq!(l.target_at(&f, &s, sx + sw / 2.0, sy + sh / 2.0), Target::Strip);
    assert_eq!(l.target_at(&f, &s, 300.0, 20.0), Target::Title);
    // The export row fits the narrowest window: nothing over the buttons.
    let l = Layout::new(MIN_W, 800.0, 16.0 / 9.0);
    let (fx, _, fw, _) = l.part(Target::Fps);
    assert!(fx + fw + 8.0 <= l.part(Target::SaveAs).0);
    let (cx, _, cw, _) = l.part(Target::Strip);
    assert!(cx > PAD && cx + cw < MIN_W - PAD);
    assert!(clock_at(&l).0 + 300.0 <= l.part(Target::Sign).0 + 1.0);
}

#[test]
fn a_handle_taken_anywhere_stays_where_it_is() {
    let l = Layout::new(940.0, 800.0, 16.0 / 9.0);
    let f = frames(3600, 60.0, 60);
    let mut s = state(3600);
    (s.from, s.to) = (630, 1800);
    // Pressed on any of its pixels, then moved by none.
    for grip in [0.0, HANDLE_W / 2.0, HANDLE_W] {
        let x = l.handle(&f, &s, Target::From).0 + grip;
        let edge = x + (l.edge(&f, &s, Target::From) - x);
        assert_eq!(l.start_at(&f, edge, s.to, false), s.from);
        let x = l.handle(&f, &s, Target::To).0 + grip;
        let edge = x + (l.edge(&f, &s, Target::To) - x);
        assert_eq!(l.end_at(&f, edge, s.from), s.to);
    }
}

#[test]
fn the_start_never_snaps_to_a_key_frame_after_the_end() {
    let l = Layout::new(940.0, 800.0, 16.0 / 9.0);
    let f = frames(3600, 60.0, 60);
    // Frame 1860 is a key frame, just after the end of the part.
    let to = 1856;
    let x = l.x_of(&f, f.time(1850));
    assert_eq!(l.start_at(&f, x, to, true), 1850);
    assert_eq!(l.start_at(&f, l.x_of(&f, f.time(1803)), to, true), 1800);
}

#[test]
fn the_export_row_fits_a_small_screen_at_a_high_scale() {
    let l = Layout::new(464.0, 360.0, 16.0 / 9.0);
    let (x, _, w, _) = l.part(Target::Fps);
    assert!(x + w <= l.part(Target::SaveAs).0);
}

#[test]
fn a_list_opens_over_its_button_and_its_rows_are_found() {
    let l = Layout::new(1200.0, 800.0, 16.0 / 9.0);
    let m = l.menu(MenuKind::Preset, 13);
    let (ax, ay, _, _) = l.part(Target::Preset);
    let (mx, my, mw, mh) = m.r;
    assert!((my + mh + MENU_GAP - ay).abs() < 1e-3, "just above its button");
    assert!(mx >= PAD && mx + mw <= 1200.0 - PAD && (mx - ax).abs() < 1e-3);
    assert!(my >= TITLE_H);
    assert_eq!(m.rows, 13);
    assert_eq!(menu_target(&m, 13, 0, mx + 20.0, my + 10.0), Some(Target::Search));
    let row = |k: f32| my + MENU_PAD + SEARCH_H + ITEM_H * k + ITEM_H / 2.0;
    assert_eq!(menu_target(&m, 13, 0, mx + 20.0, row(0.0)), Some(Target::Item(0)));
    assert_eq!(menu_target(&m, 13, 2, mx + 20.0, row(3.0)), Some(Target::Item(5)));
    assert_eq!(menu_target(&m, 13, 0, mx - 1.0, row(0.0)), None);
    // A short window: fewer rows, scrolled.
    let short = Layout::new(1200.0, 520.0, 16.0 / 9.0).menu(MenuKind::Preset, 13);
    assert!(short.rows < 13 && short.r.1 >= TITLE_H);
    // A list without search: as wide as its button at least.
    let codec = l.menu(MenuKind::Codec, 3);
    assert_eq!((codec.rows, codec.search), (3, 0.0));
    assert!(codec.r.2 >= CODEC_W);
}

#[test]
fn the_networks_are_listed_in_order_and_found_by_name() {
    let o = options();
    let choice = ExportChoice { preset: "discord".into(), codec: "h264".into(), height: 720, fps: 30 };
    let all = preset_items(&o, &choice, "Custom", "");
    assert_eq!(all.len(), 13);
    assert_eq!(all[0].key, ORIGINAL);
    assert_eq!(all[1].key, "discord");
    assert_eq!(all[0].mark, Mark::Glyph(icons::VIDEO));
    assert_eq!(all[4].mark, Mark::Brand("x".into()));
    // Values set by hand: listed after the clip as it is.
    let custom = ExportChoice { preset: CUSTOM.into(), ..choice.clone() };
    let with = preset_items(&o, &custom, "Custom", "");
    assert_eq!(with[1].key, CUSTOM);
    assert_eq!(with[1].detail, "720p30 · H.264");
    // Searching: the start of the name first, then of a word or another name, case and accents aside.
    assert_eq!(keys(&preset_items(&o, &choice, "Custom", "nitro")), ["discord_nitro_basic", "discord_nitro"]);
    assert_eq!(keys(&preset_items(&o, &choice, "Custom", "TWIT")), ["x", "x_premium"]);
    assert_eq!(keys(&preset_items(&o, &choice, "Custom", "t"))[..3], ["tiktok", "threads", "telegram"]);
    assert_eq!(keys(&preset_items(&o, &choice, "Custom", "orîg")), [ORIGINAL]);
    assert!(preset_items(&o, &choice, "Custom", "myspace").is_empty());
    assert_eq!(vixeeny_settings::folded("Équilibré"), "equilibre");
}

#[test]
fn a_limit_holds_the_end_that_moved_or_brings_the_start_nearer() {
    let f = frames(600, 60.0, 60);
    let mut before = state(600);
    before.from = 100;
    before.to = 200;
    // The end dragged too far: it stops at the limit (two seconds: 120 frames).
    let mut s = before;
    s.to = 500;
    hold(&f, &mut s, &before, Some(2.0));
    assert_eq!((s.from, s.to), (100, 219));
    assert!(f.length(s.from, s.to) <= 2.0 + 1e-9);
    // The start dragged too far: it stops at the limit.
    let mut s = before;
    s.from = 0;
    hold(&f, &mut s, &before, Some(2.0));
    assert_eq!((s.from, s.to), (81, 200));
    // A limit set on the whole clip: the end stays, the start comes nearer.
    let whole = state(600);
    let mut s = whole;
    hold(&f, &mut s, &whole, Some(2.0));
    assert_eq!((s.from, s.to), (480, 599));
    // No limit, or within it: nothing moves.
    let mut s = whole;
    hold(&f, &mut s, &whole, None);
    assert_eq!((s.from, s.to), (0, 599));
    hold(&f, &mut s, &whole, Some(60.0));
    assert_eq!((s.from, s.to), (0, 599));
}

#[test]
fn the_editor_draws_in_both_themes() {
    let frames = frames(1800, 60.0, 60);
    let texts = CutterTexts {
        title: "Replay 2026-10-15 21-04-11.mp4".into(),
        save: "Enregistrer".into(),
        save_as: "Enregistrer sous…".into(),
        cancel: "Annuler".into(),
        custom: "Personnalisé".into(),
        search: "Rechercher".into(),
        no_match: "Aucun résultat".into(),
        max: "max".into(),
        ..CutterTexts::default()
    };
    let gfx = Gfx::new().expect("gfx");
    let u = 1.25;
    let l = Layout::new(1100.0, 860.0, frames.aspect);
    let (w, h) = ((l.w * u).round() as u32, (l.h * u).round() as u32);
    // A picture: a gradient, as a game would show.
    let (pw, ph) = (320_u32, 180_u32);
    let picture: Vec<u8> = (0..ph)
        .flat_map(|y| (0..pw).flat_map(move |x| [(x * 255 / pw) as u8, (y * 255 / ph) as u8, 120, 255]))
        .collect();
    let o = options();
    for (name, dark, progress, lossless) in [("dark", true, None, true), ("light", false, Some(0.4), false)] {
        let t = Theme::new(Look { dark, ..Look::default() });
        let bitmap = gfx.bgra_bitmap(pw, ph, &picture).expect("bitmap");
        let mut state = state(frames.len());
        state.from = 240;
        state.to = 1380;
        state.position = 700;
        state.progress = progress;
        state.lossless = lossless;
        let export = ExportLook {
            mark: Mark::Brand("discord".into()),
            preset: "Discord".into(),
            codec: "H.264".into(),
            height: 720,
            fps: 30,
        };
        let menu = dark.then_some(MenuKind::Preset);
        let look = BottomLook { state, hover: Target::Save, held: None, export: Some(export), menu, limit: Some(46.1) };
        let title = TitleLook { hover: Target::None, held: None };
        let th = (TITLE_H * u).ceil() as u32;
        let bh = (BOTTOM_H * u).ceil() as u32;
        let vh = h - th - bh;
        let top = gfx.render(w, th, |c| paint_title(c, &t, u, &l, &texts.title, &title)).expect("title");
        let video =
            gfx.render(w, vh, |c| paint_video(c, &t, u, &l, Some(&bitmap), (w as f32, vh as f32))).expect("video");
        // The thumbnails under the bands, seen through the strip.
        let (sx, sy, sw, sh) = l.part(Target::Strip);
        let under = gfx
            .render(w, bh, |c| {
                let strip = rect(sx * u, (sy - l.bottom) * u, sw * u, sh * u);
                c.fill_rect(strip, t.bg_deep)?;
                let slot = sw * u / 12.0;
                for i in 0..12 {
                    c.picture(&bitmap, rect(strip.left + slot * i as f32, strip.top, slot.ceil(), sh * u))?;
                }
                Ok(())
            })
            .expect("under");
        let bottom = gfx
            .render(w, bh, |c| {
                paint_bottom(c, &t, u, &l, &frames, &texts, &look)?;
                let (cx, cy) = clock_at(&l);
                paint_clock(c, &t, u, &frames, state.position, (cx * u, (cy - l.bottom) * u))?;
                let ((ix, iy), (dx, dy), _) = play_icon_at(&l, u);
                c.icon(icons::PLAY_FILLED, ix + dx, iy - l.bottom * u + dy, 18.0 * u, t.text)?;
                let (px, py) = playhead_at(&l, &frames, state.position);
                paint_playhead(c, &t, u, (px * u, (py - l.bottom) * u))
            })
            .expect("bottom");
        let bottom: Vec<u8> = bottom
            .as_chunks::<4>()
            .0
            .iter()
            .zip(under.as_chunks::<4>().0)
            .flat_map(|(b, d)| {
                let a = f32::from(b[3]) / 255.0;
                [0, 1, 2, 3].map(|k| (f32::from(b[k]) + f32::from(d[k]) * (1.0 - a)).round().min(255.0) as u8)
            })
            .collect();
        let mut whole: Vec<u8> = [top, video, bottom].concat();
        assert_eq!(whole.len(), (w * h * 4) as usize);
        // The list of networks open over the video.
        if let Some(kind) = menu {
            let choice = ExportChoice { preset: "discord".into(), codec: "h264".into(), height: 720, fps: 30 };
            let items = preset_items(&o, &choice, &texts.custom, "");
            let m = l.menu(kind, items.len());
            let look = MenuLook {
                w: m.r.2,
                h: m.r.3,
                search_h: m.search,
                search: String::new(),
                placeholder: texts.search.clone(),
                no_match: texts.no_match.clone(),
                selected: Some(1),
                first: 0,
                total: items.len(),
                items: items.into_iter().take(m.rows).collect(),
            };
            let (sw, sh) = (((m.r.2 + 2.0 * SHADOW) * u).ceil() as u32, ((m.r.3 + 2.0 * SHADOW) * u).ceil() as u32);
            let list = gfx.render(sw, sh, |c| paint_menu(c, &t, u, &look)).expect("list");
            let (ox, oy) = (((m.r.0 - SHADOW) * u).round() as i64, ((m.r.1 - SHADOW) * u).round() as i64);
            for y in 0..i64::from(sh) {
                for x in 0..i64::from(sw) {
                    let (dx, dy) = (ox + x, oy + y);
                    if dx < 0 || dy < 0 || dx >= i64::from(w) || dy >= i64::from(h) {
                        continue;
                    }
                    let s = ((y * i64::from(sw) + x) * 4) as usize;
                    let d = ((dy * i64::from(w) + dx) * 4) as usize;
                    let a = f32::from(list[s + 3]) / 255.0;
                    for k in 0..4 {
                        let v = f32::from(list[s + k]) + f32::from(whole[d + k]) * (1.0 - a);
                        whole[d + k] = v.round().min(255.0) as u8;
                    }
                }
            }
        }
        crate::tests::save(&format!("cutter-{name}"), w, h, &whole);
    }
}

#[test]
fn the_strip_maps_time_to_x_and_back() {
    let l = Layout::new(1200.0, 800.0, 16.0 / 9.0);
    let f = frames(600, 60.0, 60);
    for frame in [0, 1, 299, 599] {
        let x = l.x_of(&f, f.time(frame) + 0.5 / 60.0);
        assert_eq!(f.at(l.t_of(&f, x)), frame);
    }
}
