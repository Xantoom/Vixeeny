// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn slider_mark_is_gently_sticky_without_hiding_neighbours() {
    assert_eq!(snap_slider(0.896, 0, 100, 1, Some(90)), 90);
    assert_eq!(snap_slider(0.908, 0, 100, 1, Some(90)), 90);
    assert_eq!(snap_slider(0.890, 0, 100, 1, Some(90)), 89);
    assert_eq!(snap_slider(0.910, 0, 100, 1, Some(90)), 91);
}

#[test]
fn shortcut_key_names_cover_extended_keys() {
    assert_eq!(vk_to_key_name(0x7C), Some("F13"));
    assert_eq!(vk_to_key_name(0x87), Some("F24"));
    assert_eq!(vk_to_key_name(VK_SNAPSHOT.0), Some("PrintScreen"));
    assert_eq!(vk_to_key_name(VK_PAUSE.0), Some("Pause"));
    assert_eq!(vk_to_key_name(VK_SCROLL.0), Some("ScrollLock"));
    assert_eq!(vk_to_key_name(VK_INSERT.0), Some("Insert"));
    assert_eq!(vk_to_key_name(VK_DELETE.0), Some("Delete"));
    assert_eq!(vk_to_key_name(VK_PRIOR.0), Some("PageUp"));
    assert_eq!(vk_to_key_name(VK_NEXT.0), Some("PageDown"));
    assert_eq!(vk_to_key_name(VK_UP.0), Some("ArrowUp"));
    assert_eq!(shortcut_label("Ctrl+Shift+PageUp", Lang::Fr), "CTRL + SHIFT + PAGE UP");
    assert_eq!(shortcut_label("Alt+ArrowUp", Lang::En), "ALT + UP");
    assert_eq!(shortcut_label("ScrollLock", Lang::En), "SCROLL LOCK");
}

#[test]
fn flyout_initial_scroll_keeps_selection_visible() {
    let opts: Vec<vixeeny_settings::Opt> = (0..15)
        .map(|i| vixeeny_settings::Opt {
            value: format!("v{i}"),
            label: format!("Item {i}"),
            heading: false,
            caution: false,
            recommended: false,
        })
        .collect();
    assert_eq!(flyout_initial_scroll(&opts, "v0"), 0);
    assert_eq!(flyout_initial_scroll(&opts, "v14"), 15 - FLYOUT_MAX_VIS);
    let mid = flyout_initial_scroll(&opts, "v8");
    assert!(mid <= 8 && 8 < mid + FLYOUT_MAX_VIS);
}

#[test]
fn format_refusal_produces_translated_messages() {
    let msg = format_refusal(&Refusal::Duplicate, Lang::En);
    assert!(!msg.is_empty());
    let conflict = format_refusal(&Refusal::Conflict(ActionId::ReplaySave), Lang::Fr);
    assert!(!conflict.contains("{action}"));
    let needs = format_refusal(&Refusal::Invalid(HotkeyError::NeedsModifier("KeyA".into())), Lang::En);
    assert!(needs.contains('A') && !needs.contains("{key}"));
}

fn save_bgra_png(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer.write_image_data(&rgba).expect("png data");
}

#[test]
fn renders_settings_pages_headless() {
    let Ok(gfx) = Gfx::new() else {
        return;
    };
    let logo = decode_logo(&gfx);
    let dir = std::env::var_os("VIXEENY_SCREENSHOTS").map(std::path::PathBuf::from);
    if let Some(d) = &dir {
        let _ = std::fs::create_dir_all(d);
    }
    let config = Config::default();
    let look = Look::new(true, Some([0, 120, 212]), false);
    let cases = [
        ("general-100.png", Section::General, Lang::En, 1.0_f32),
        ("image-fr-100.png", Section::Image, Lang::Fr, 1.0_f32),
        ("shortcuts-100.png", Section::Shortcuts, Lang::En, 1.0_f32),
        ("about-100.png", Section::About, Lang::En, 1.0_f32),
        ("overlay-fr-150.png", Section::Overlay, Lang::Fr, 1.5_f32),
    ];
    for (name, section, lang, u) in cases {
        let w = (1040.0 * u).round() as u32;
        let h = (700.0 * u).round() as u32;
        let env = Env::new(lang, "1.2.3");
        let rows_cache = if section.is_rows() { rows(section, &env, &config) } else { Vec::new() };
        let about_lines =
            vec![Line { text: "Licence GPL-3.0-or-later".into(), detail: "https://github.com/Xantoom/Vixeeny".into() }];
        let overview = Overview::default();
        let update = UpdateView::default();
        let taken = HashSet::new();
        let row_icons = HashMap::new();
        let mut anim = Animator::new(false);
        let inp = PaintInput {
            w,
            h,
            u,
            t: Theme::new(look),
            lang,
            version: "1.2.3",
            zoomed: false,
            logo: logo.as_ref(),
            section,
            config: &config,
            rows: &rows_cache,
            row_icons: &row_icons,
            highlight_id: None,
            overview: &overview,
            notice: "",
            page_changed: false,
            confirming: 0,
            search_query: "",
            search_focused: false,
            search_caret: 0,
            search_hits: &[],
            scroll_y: 0.0,
            sb_dragging: false,
            hover: &None,
            pressed: &None,
            pointer: (-1.0, -1.0),
            focused_text: &None,
            flyout: &None,
            recording_shortcut: None,
            held_chord: "",
            taken_shortcuts: &taken,
            print_screen_kept: false,
            shortcut_error: None,
            mic_level: 0.0,
            update: &update,
            indeterminate_phase: 0.5,
            notes_open: true,
            about_lines: &about_lines,
            extra: "",
            now: Instant::now(),
        };
        let bgra = gfx.render(w, h, |c| paint::paint(c, &inp, &mut anim).map(|_| ())).expect("render page");
        assert_eq!(bgra.len(), (w * h * 4) as usize);
        if let Some(d) = &dir {
            save_bgra_png(&d.join(name), w, h, &bgra);
        }
    }
}

#[test]
fn changelog_notes_snap_to_integer_pixels_and_match_measured_height() {
    use crate::controls::{NoteKind, NoteLine, measure_notes, paint_notes};

    let gfx = Gfx::shared().expect("gfx");
    let t = Theme::new(Look::new(true, Some([0, 120, 212]), false));
    let notes = vec![
        NoteLine { kind: NoteKind::Heading, text: "Fixes".into() },
        NoteLine {
            kind: NoteKind::Item { level: 0 },
            text: "A long changelog entry that wraps across multiple lines to test DirectWrite layout height.".into(),
        },
        NoteLine { kind: NoteKind::Item { level: 1 }, text: "Nested item".into() },
        NoteLine { kind: NoteKind::Text, text: "Plain paragraph line.".into() },
    ];
    for u in [1.0_f32, 1.25, 1.5] {
        let measured = measure_notes(&gfx, u, &notes, 320.0 * u).expect("measure");
        assert_eq!(measured, measured.round(), "measured height must be an integer pixel at scale {u}");
        let mut painted_h = 0.0;
        let start_y = 12.4;
        gfx.render(500, 400, |c| {
            let end_y = paint_notes(c, &t, u, &notes, 20.0, start_y, 320.0 * u)?;
            painted_h = end_y - start_y.round();
            Ok(())
        })
        .expect("paint notes");
        assert_eq!(painted_h, measured, "painted height must match measured height at scale {u}");
    }
}
