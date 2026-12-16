// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use vixeeny_common::config::TARGET_SOURCE;

fn env() -> Env {
    Env::new(Lang::En, "1.2.3").with_open(
        vixeeny_common::config::ImageKind::ALL
            .into_iter()
            .map(|kind| format!("image:{}:encoding", kind.name()))
            .collect(),
    )
}

fn row<'a>(rows: &'a [Row], id: &str) -> &'a Row {
    rows.iter().find(|r| r.id == id).unwrap()
}

#[test]
fn the_rights_are_offered_by_a_button_until_given() {
    let config = Config::default();
    let general = |admin| rows(Section::General, &env().with_admin(admin), &config);
    assert!(general(Admin::Hidden).iter().all(|r| r.id != "admin"));
    for moves in [false, true] {
        let page = general(Admin::Missing { moves });
        let admin = row(&page, "admin");
        assert!(matches!(admin.kind, Kind::Button));
        assert_eq!(admin.value(&config), Value::Text("Grant".into()));
        assert!(admin.info.contains("all applications"));
    }
    let page = general(Admin::Granted);
    assert!(matches!(row(&page, "admin").kind, Kind::Button));
    assert!(!row(&page, "admin").enabled());
    assert_eq!(row(&page, "admin").value(&config), Value::Text("Granted".into()));
}

#[test]
fn every_section_with_rows_has_rows_and_the_others_have_none() {
    let config = Config::default();
    for section in Section::ALL {
        let n = rows(section, &env(), &config).len();
        assert_eq!(n > 0, section.is_rows(), "{section:?}");
    }
}

#[test]
fn row_ids_are_unique_in_a_section_and_every_row_reads_back_what_it_writes() {
    let config = Config::default();
    for section in Section::ALL {
        let rows = rows(section, &env(), &config);
        let mut ids: Vec<_> = rows.iter().map(|r| r.id.clone()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), rows.len(), "{section:?}");
        // A greyed row takes nothing (it may show what applies instead of the setting).
        for row in rows
            .iter()
            .filter(|r| !r.greyed && !matches!(r.kind, Kind::Info | Kind::Header | Kind::Expander | Kind::Button))
        {
            let mut copy = config.clone();
            let value = row.value(&config);
            row.apply(&mut copy, value.clone())
                .unwrap_or_else(|_| panic!("{} refuses its own value {value:?}", row.id));
            assert_eq!(copy, config, "{} changed the settings by itself", row.id);
        }
    }
}

#[test]
fn values_are_checked_against_the_kind_of_the_row() {
    let mut c = Config::default();
    let rows_ = rows(Section::General, &env(), &c);
    let theme = row(&rows_, "theme");
    assert_eq!(theme.apply(&mut c, Value::Text("dark".into())), Ok(()));
    assert_eq!(c.general.theme, "dark");
    assert_eq!(theme.apply(&mut c, Value::Text("purple".into())), Err(Invalid));
    assert_eq!(theme.apply(&mut c, Value::Bool(true)), Err(Invalid));
    assert_eq!(c.general.theme, "dark");
    // Numbers are clamped and put on the step.
    c.video.split.mode = "size:2048".into();
    let video = rows(Section::Recording, &env(), &c);
    let amount = row(&video, "split_amount");
    amount.apply(&mut c, Value::Int(5_000_000)).unwrap();
    assert_eq!(c.video.split.mode, "size:1000000");
    amount.apply(&mut c, Value::Int(-5)).unwrap();
    assert_eq!(c.video.split.mode, "size:1");
}

fn has_in(rows: &[Row], id: &str) -> bool {
    rows.iter().any(|r| r.id == id)
}

fn has(section: Section, c: &Config, id: &str) -> bool {
    rows(section, &env(), c).iter().any(|r| r.id == id)
}

#[test]
fn the_widget_goes_to_a_preset_or_a_place_of_the_user_s() {
    let mut c = Config::default();
    let place = rows(Section::Overlay, &env(), &c).into_iter().find(|r| r.id == "widget_corner").unwrap();
    place.apply(&mut c, Value::Text("bottom_center".into())).unwrap();
    assert_eq!(c.recording_widget.corner, "bottom_center");
    // A click in the picker: a place, read back as it was given.
    place.apply(&mut c, Value::Text("custom:250:1000".into())).unwrap();
    assert_eq!(c.recording_widget.corner, "custom");
    assert_eq!(c.recording_widget.custom, (0.25, 1.0));
    assert_eq!(place.value(&c), Value::Text("custom:250:1000".into()));
    // Back to a preset, then to the place kept.
    place.apply(&mut c, Value::Text("top_left".into())).unwrap();
    place.apply(&mut c, Value::Text("custom".into())).unwrap();
    assert_eq!(c.recording_widget.custom, (0.25, 1.0));
    assert!(place.apply(&mut c, Value::Text("middle:1:2".into())).is_err());
}

#[test]
fn rows_that_do_not_apply_are_left_out() {
    let mut c = Config::default();
    assert!(has(Section::Image, &c, "image:defaults:jpeg_quality"));
    c.image.defaults.format = "png".into();
    assert!(!has(Section::Image, &c, "image:defaults:jpeg_quality"));
    assert!(!has(Section::Image, &c, "image:defaults:avif_depth"));
    assert!(has(Section::Overlay, &c, "widget_corner"));
    c.recording_widget.enabled = false;
    assert!(!has(Section::Overlay, &c, "widget_corner"));
}

#[test]
fn one_switch_checks_and_installs_updates() {
    let mut c = Config::default();
    let updates = rows(Section::Updates, &env(), &c);
    assert_eq!(updates.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["auto_update", "whats_new"]);
    assert!(matches!(row(&updates, "auto_update").value(&c), Value::Bool(true)));
    row(&updates, "auto_update").apply(&mut c, Value::Bool(false)).unwrap();
    assert!(!c.general.check_updates && !c.general.auto_update);
    assert_eq!(row(&updates, "whats_new").value(&c), Value::Bool(true));
}

#[test]
fn the_notifications_have_one_switch_that_keeps_the_others() {
    let mut c = Config::default();
    let page = rows(Section::Notifications, &env(), &c);
    row(&page, "notify_image").apply(&mut c, Value::Bool(false)).unwrap();
    row(&page, "notify_game").apply(&mut c, Value::Text("on".into())).unwrap();
    // Off: only the switch, and what was set stays for when it is on again.
    row(&page, "notifications").apply(&mut c, Value::Bool(false)).unwrap();
    let off = rows(Section::Notifications, &env(), &c);
    assert_eq!(off.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["notifications"]);
    assert!(!c.notifications.image_saved && c.notifications.game_start == "on");
    assert!(!c.notifications.game_start(true));
    row(&off, "notifications").apply(&mut c, Value::Bool(true)).unwrap();
    assert!(!c.notifications.image_saved && c.notifications.game_start(true));
    assert!(differs(Section::Notifications, &c) && !differs(Section::General, &c));
}

#[test]
fn the_video_page_offers_what_the_monitors_can_show() {
    let rates = |e: &Env, c: &Config| match &row(&rows(Section::Recording, e, c), "fps").kind {
        Kind::Choice(o) => o.iter().map(|o| o.value.clone()).collect::<Vec<_>>(),
        _ => panic!("fps is a list"),
    };
    let mut c = Config::default();
    let slow = env();
    assert_eq!(rates(&slow, &c), ["30", "60"]);
    let fast = env().with_display(Display { hdr: true, max_refresh: 144 });
    assert_eq!(rates(&fast, &c), ["30", "60", "120"]);
    let fps = |e: &Env, c: &Config| row(&rows(Section::Recording, e, c), "fps").value(c);
    assert_eq!(fps(&slow, &c), Value::Text("60".into()));
    // A rate this machine does not offer shows as the closest one offered.
    c.video.fps = 144;
    assert_eq!(fps(&fast, &c), Value::Text("120".into()));
    assert_eq!(fps(&slow, &c), Value::Text("60".into()));
    // HDR: offered only while Windows shows it.
    c.video.hdr = "keep_hdr".into();
    assert!(!has(Section::Recording, &c, "hdr"));
    assert!(!has(Section::Image, &c, "image:defaults:image_hdr"));
    let on = rows(Section::Recording, &fast, &c);
    assert!(row(&on, "hdr").enabled());
    assert_eq!(row(&on, "hdr").value(&c), Value::Bool(true));
    // Only hybrid MP4, which older settings read as.
    c.video.container = "mp4_fragmented".into();
    let container = row(&on, "container");
    assert_eq!(container.value(&c), Value::Text("mp4_hybrid".into()));
    assert!(matches!(&container.kind, Kind::Choice(o) if o.len() == 3));
}

#[test]
fn the_split_is_a_kind_and_an_amount() {
    let mut c = Config::default();
    assert!(!has(Section::Recording, &c, "split_amount"));
    let video = rows(Section::Recording, &env(), &c);
    let kind = row(&video, "split");
    kind.apply(&mut c, Value::Text("size".into())).unwrap();
    assert_eq!(c.video.split.mode, "size:2048");
    let video = rows(Section::Recording, &env(), &c);
    let (kind, amount) = (row(&video, "split"), row(&video, "split_amount"));
    amount.apply(&mut c, Value::Int(4096)).unwrap();
    assert_eq!(c.video.split.mode, "size:4096");
    kind.apply(&mut c, Value::Text("duration".into())).unwrap();
    assert_eq!(c.video.split.mode, "duration:10");
    assert_eq!(kind.value(&c), Value::Text("duration".into()));
    kind.apply(&mut c, Value::Text("off".into())).unwrap();
    assert_eq!(c.video.split.mode, "off");
    // Each kind finds its amount again.
    kind.apply(&mut c, Value::Text("size".into())).unwrap();
    assert_eq!(c.video.split.mode, "size:4096");
}

#[test]
fn every_folder_sits_on_its_own_page() {
    let mut c = Config::default();
    // The replay's settings show while it runs.
    c.replay.enabled = true;
    for (section, id) in
        [(Section::Image, "dir_images"), (Section::Recording, "dir_videos"), (Section::Replay, "dir_replays")]
    {
        let page = rows(section, &env(), &c);
        assert!(matches!(row(&page, id).kind, Kind::Folder), "{id}");
    }
    let video = rows(Section::Recording, &env(), &c);
    row(&video, "dir_videos").apply(&mut c, Value::Text(" D:\\Clips ".into())).unwrap();
    assert_eq!(c.paths.videos, "D:\\Clips");
    // Each kind names its files its own way; a template cannot be emptied.
    let image = rows(Section::Image, &env(), &c);
    row(&image, "template:images").apply(&mut c, Value::Text("{app}-{time}".into())).unwrap();
    row(&video, "template:videos").apply(&mut c, Value::Text(" ".into())).unwrap();
    assert_eq!(c.paths.naming.images.template, "{app}-{time}");
    assert_eq!(c.paths.naming.videos.template, "{app} {date} {time}");
    let replay = rows(Section::Replay, &env(), &c);
    assert!(replay.iter().any(|r| r.id == "template:replays"));
    let general = rows(Section::General, &env(), &c);
    assert!(!general.iter().any(|r| r.id.starts_with("template")));
}

#[test]
fn image_overrides_start_off_and_follow_the_effective_format() {
    use vixeeny_common::{config::ImageKind, ipc::ActionId};
    let mut c = Config::default();
    c.image.defaults.format = "png".into();
    for kind in ImageKind::ALL {
        assert!(!c.image.get(kind).custom_encoding && !c.image.get(kind).custom_name);
        assert_eq!(c.image.effective(kind).format, "png");
    }
    let page = rows(Section::Image, &env(), &c);
    assert!(!page.iter().any(|r| r.id == "image:window:image_format"));
    row(&page, "image:window:custom_name").apply(&mut c, Value::Bool(true)).unwrap();
    let page = rows(Section::Image, &env(), &c);
    assert_eq!(row(&page, "image:window:template").suffix, ".png");
    row(&page, "image:window:template").apply(&mut c, Value::Text("Window {date}".into())).unwrap();
    assert_eq!(c.image_template(ActionId::CaptureWindow), "Window {date}");
    row(&page, "image:window:custom_encoding").apply(&mut c, Value::Bool(true)).unwrap();
    let page = rows(Section::Image, &env(), &c);
    assert_eq!(row(&page, "image:window:template").suffix, ".jpg");
    assert_eq!(c.image.for_action(ActionId::CaptureWindow).format, "jpeg");
    assert_eq!(c.image.for_action(ActionId::CaptureFullscreen).format, "png");
}

#[test]
fn capture_settings_are_independent_and_reset_together() {
    use vixeeny_common::config::ImageKind;
    let mut config = Config::default();
    for (index, kind) in ImageKind::ALL.into_iter().enumerate() {
        config.image.get_mut(kind).custom_encoding = true;
        let page = rows(Section::Image, &env(), &config);
        for (id, value) in [("clipboard", false), ("keep_copy", false), ("image_cursor", true)] {
            row(&page, &format!("image:{}:{id}", kind.name())).apply(&mut config, Value::Bool(value)).unwrap();
        }
        row(&page, &format!("image:{}:jpeg_quality", kind.name()))
            .apply(&mut config, Value::Int(50 + index as i64))
            .unwrap();
        let profile = config.image.get(kind);
        assert!(profile.copy_to_clipboard && !profile.keep_copy && profile.show_cursor);
        assert_eq!(profile.jpeg.quality, 50 + index as u8);
        row(&page, &format!("image:{}:clipboard", kind.name())).apply(&mut config, Value::Bool(false)).unwrap();
        assert!(config.image.get(kind).keep_copy);
        for other in ImageKind::ALL.into_iter().skip(index + 1) {
            assert_eq!(config.image.get(other), &vixeeny_common::config::Image::default());
        }
    }
    assert!(differs(Section::Image, &config));
    reset(Section::Image, &mut config);
    assert_eq!(config.image, Config::default().image);
}

#[test]
fn overlays_have_previews_and_visibility_precedes_position() {
    let page = rows(Section::Overlay, &env(), &Config::default());
    let index = |id| page.iter().position(|r| r.id == id).unwrap();
    assert_eq!(index("widget_display"), index("widget") + 1);
    assert!(index("widget_display") < index("widget_corner"));
    assert!(row(&page, "widget_corner").info.is_empty());
    // The switches show their previews.
    assert_eq!(row(&page, "overlay_enabled").preview, "preview_side");
    assert_eq!(row(&page, "widget").preview, "preview_widget");
}

#[test]
fn file_extensions_follow_the_formats_without_changing_templates() {
    let mut config = Config::default();
    config.image.window.format = "png".into();
    let page = rows(Section::Image, &env(), &config);
    assert_eq!(row(&page, "template:images").suffix, ".jpg");
    let before = config.paths.naming.images.template.clone();
    assert_eq!(row(&page, "template:images").value(&config), Value::Text(before));
    config.video.container = "mkv".into();
    assert_eq!(row(&rows(Section::Recording, &env(), &config), "template:videos").suffix, ".mkv");
}

#[test]
fn the_saved_size_is_part_of_the_encoding() {
    let mut c = Config::default();
    let page = rows(Section::Image, &env(), &c);
    assert_eq!(row(&page, "image:defaults:image_scale").value(&c), Value::Text("100".into()));
    row(&page, "image:defaults:image_scale").apply(&mut c, Value::Text("50".into())).unwrap();
    assert_eq!(c.image.defaults.scale, 50);
    // Every capture without encoding of its own follows it.
    assert_eq!(c.image.for_action(vixeeny_common::ipc::ActionId::CaptureWindow).scale, 50);
    c.image.window.custom_encoding = true;
    assert_eq!(c.image.for_action(vixeeny_common::ipc::ActionId::CaptureWindow).scale, 100);
    // A size written by hand shows as the nearest one offered.
    c.image.defaults.scale = 60;
    assert_eq!(row(&page, "image:defaults:image_scale").value(&c), Value::Text("50".into()));
}

#[test]
fn each_image_format_offers_its_encoder_options() {
    let mut c = Config::default();
    let ids = |c: &Config| -> Vec<String> { rows(Section::Image, &env(), c).into_iter().map(|r| r.id).collect() };
    for (format, own) in [
        ("png", &["image:defaults:png_compression", "image:defaults:png_optimize"][..]),
        ("jpeg", &["image:defaults:jpeg_quality"]),
        ("webp", &["image:defaults:webp_lossless", "image:defaults:webp_effort"]),
        ("avif", &["image:defaults:avif_quality", "image:defaults:avif_depth", "image:defaults:avif_speed"]),
        ("jxl", &["image:defaults:jxl_lossless", "image:defaults:jxl_effort"]),
    ] {
        c.image.defaults.format = format.into();
        let ids = ids(&c);
        for id in own {
            assert!(ids.iter().any(|i| i == id), "{format}: {id}");
        }
        // Only its own.
        let others = ids
            .iter()
            .filter(|i| {
                i.starts_with("image:defaults:") && !i.trim_start_matches("image:defaults:").starts_with(format)
            })
            .filter(|i| {
                ["png", "jpeg", "webp", "avif", "jxl"]
                    .iter()
                    .any(|f| i.trim_start_matches("image:defaults:").starts_with(f))
            })
            .count();
        assert_eq!(others, 0, "{format}");
    }
    // A lossy quality only when it is not lossless.
    c.image.defaults.format = "webp".into();
    assert!(!ids(&c).iter().any(|i| i == "image:defaults:webp_quality"));
    c.image.defaults.webp.lossless = false;
    assert!(ids(&c).iter().any(|i| i == "image:defaults:webp_quality"));
}

#[test]
fn the_replay_keeps_its_duration_and_storage() {
    let mut c = Config::default();
    // Only the switch while the replay is off.
    let off = rows(Section::Replay, &env(), &c);
    assert_eq!(off.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["replay_enabled"]);
    c.replay.enabled = true;
    let replay = rows(Section::Replay, &env(), &c);
    // Where its files go comes right under its switch, as on the video page.
    assert_eq!(replay[1].id, "h_folder");
    // Three minutes until changed, the unit chosen beside the number.
    let duration = row(&replay, "replay_duration");
    let unit = duration.unit_choice.as_deref().unwrap();
    assert_eq!((duration.value(&c), unit.value(&c)), (Value::Int(3), Value::Text("minutes".into())));
    // What the recorder keeps, no more: 30 minutes, or 5 to 60 seconds in steps of 5.
    duration.apply(&mut c, Value::Int(45)).unwrap();
    assert_eq!(c.replay.duration_seconds, 1800);
    assert_eq!(duration.value(&c), Value::Int(30));
    // The amount stays in the new unit, as far as it may.
    unit.apply(&mut c, Value::Text("seconds".into())).unwrap();
    assert_eq!(c.replay.duration_seconds, 30);
    let replay = rows(Section::Replay, &env(), &c);
    let duration = row(&replay, "replay_duration");
    for (asked, kept) in [(6, 5), (8, 10), (33, 35), (1, 5), (60, 60)] {
        duration.apply(&mut c, Value::Int(asked)).unwrap();
        assert_eq!(c.replay.duration_seconds, kept, "{asked} s");
        assert_eq!(duration.value(&c), Value::Int(i64::from(kept)), "{asked} s");
    }
    // A duration the settings file holds that the recorder does not keep is shown as it records.
    c.replay.duration_seconds = 7;
    assert_eq!(duration.value(&c), Value::Int(5));
    c.replay.duration_seconds = 5;
    row(&replay, "replay_storage").apply(&mut c, Value::Text("disk".into())).unwrap();
    assert_eq!(c.replay.storage, "disk");
    // No game open: said in the list.
    let open = env().with_open(["games".to_owned()].into());
    assert!(rows(Section::Replay, &open, &c).iter().any(|r| r.id == "no_games"));
}

#[test]
fn the_disk_alerts_are_a_switch_and_a_share_each() {
    let mut c = Config::default();
    c.replay.enabled = true;
    let video = rows(Section::Recording, &env(), &c);
    row(&video, "disk_alert_percent:videos").apply(&mut c, Value::Int(150)).unwrap();
    assert_eq!(c.disk_alert.recordings.threshold(), 99);
    row(&video, "disk_alert:videos").apply(&mut c, Value::Bool(false)).unwrap();
    assert!(!has(Section::Recording, &c, "disk_alert_percent:videos"));
    assert_eq!(c.disk_alert.recordings.threshold(), 0);
    // Kept for when it is on again; the replay's is its own.
    assert_eq!(c.disk_alert.recordings.percent, 99);
    assert_eq!(c.disk_alert.replays.threshold(), 5);
    assert!(has(Section::Replay, &c, "disk_alert_percent:replays"));
    assert!(!has(Section::General, &c, "disk_alert:videos"));
}

#[test]
fn the_replay_has_video_settings_of_its_own() {
    let mut c = Config::default();
    c.replay.enabled = true;
    c.video.fps = 30;
    let replay = rows(Section::Replay, &with_nvenc(), &c);
    // Its own: read and written apart from the videos'.
    let fps = row(&replay, "replay:fps");
    assert_eq!(fps.value(&c), Value::Text("60".into()));
    fps.apply(&mut c, Value::Text("30".into())).unwrap();
    assert_eq!(c.replay.video.fps, 30);
    // A replay is not cut into parts; its sound is its own too, one track whatever it records.
    assert!(!replay.iter().any(|r| r.id == "replay:split"));
    c.video.audio.bitrate_kbps = 320;
    row(&replay, "replay:audio_bitrate").apply(&mut c, Value::Text("128".into())).unwrap();
    assert_eq!((c.replay_video().audio.bitrate_kbps, c.video.audio.bitrate_kbps), (128, 320));
    row(&replay, "replay:mic_on").apply(&mut c, Value::Bool(true)).unwrap();
    assert!(
        c.replay.video.audio.sources.iter().any(|s| s == "mic") && !c.video.audio.sources.iter().any(|s| s == "mic")
    );
    let replay = rows(Section::Replay, &with_nvenc(), &c);
    assert_eq!(row(&replay, "replay:audio_routing").value(&c), Value::Text("mix_all".into()));
    // The same as the videos: none of them, and what was set stays.
    row(&replay, "replay_same_video").apply(&mut c, Value::Bool(true)).unwrap();
    assert!(!has(Section::Replay, &c, "replay:fps"));
    assert_eq!(c.replay_video().fps, 30);
    // Still on the graphics card when the videos are not.
    c.video.encoder_kind = "software".into();
    assert_eq!(c.replay_video().encoder_kind, "hardware");
    // Its expanders are its own.
    c.replay.same_as_video = false;
    c.replay.video.preset = "custom".into();
    let opened = env().with_open(["replay:expert_video".to_owned()].into());
    let replay = rows(Section::Replay, &opened, &c);
    assert!(replay.iter().any(|r| r.id == "replay:chroma"));
    assert!(!rows(Section::Recording, &opened, &c).iter().any(|r| r.id == "chroma"));
    assert!(row(&replay, "replay:encoder").info.starts_with("AV1"));
}

fn with_nvenc() -> Env {
    use vixeeny_encode::probe::{EncoderProbe, FormatProbe, ProbeResult};
    use vixeeny_encode::registry::Chroma;
    let probe = ProbeResult {
        encoders: vec![EncoderProbe {
            id: "nvenc_h264".into(),
            adapter: Some(0),
            formats: vec![FormatProbe { depth: 8, chroma: Chroma::C420, uhd: true, hdr: false }],
            tools: None,
            max: None,
        }],
        ..ProbeResult::default()
    };
    env().with_probe(Some(probe), false)
}

fn encoder_options(rows_: &[Row]) -> Vec<String> {
    match &row(rows_, "encoder").kind {
        Kind::Choice(options) => options.iter().map(|o| o.value.clone()).collect(),
        // Nothing to choose: the row says why.
        _ => Vec::new(),
    }
}

#[test]
fn the_encoders_listed_are_the_ones_of_the_chosen_kind_that_exist_here() {
    let mut c = Config::default();
    // Hardware by default; nothing listed while the probe runs.
    let detecting = env().with_probe(None, true);
    assert!(encoder_options(&rows(Section::Recording, &detecting, &c)).is_empty());
    // No hardware encoder here: the software ones, and the kind says so.
    let none = rows(Section::Recording, &env(), &c);
    assert!(encoder_options(&none).contains(&"libx264".to_owned()));
    let kind = row(&none, "encoder_kind");
    assert!(kind.greyed && !kind.warning.is_empty());
    assert_eq!(kind.value(&c), Value::Text("software".into()));
    let e = with_nvenc();
    let video = rows(Section::Recording, &e, &c);
    assert_eq!(encoder_options(&video), ["nvenc_h264"]);
    // `auto` shows the encoder it resolves to.
    assert_eq!(row(&video, "encoder").value(&c), Value::Text("nvenc_h264".into()));
    // Software lists the software encoders only, and resets the choice.
    row(&video, "encoder_kind").apply(&mut c, Value::Text("software".into())).unwrap();
    let video = rows(Section::Recording, &e, &c);
    let software = encoder_options(&video);
    assert!(software.contains(&"libx264".to_owned()));
    assert!(!software.contains(&"nvenc_h264".to_owned()));
    assert_eq!(c.video.encoder, "auto");
}

#[test]
fn the_video_page_speaks_in_pixels_and_offers_16_9_on_a_wide_screen() {
    use crate::machine::{Machine, Screen};
    let screen = |width, height| Machine {
        screens: vec![Screen { number: 1, primary: true, name: "Screen".into(), width, height, hz: 144 }],
        ..Machine::default()
    };
    let options = |rows_: &[Row], id: &str| match &row(rows_, id).kind {
        Kind::Choice(o) => o.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let mut c = Config::default();
    let uhd = env().with_machine(screen(3840, 2160));
    let video = rows(Section::Recording, &uhd, &c);
    assert_eq!(
        options(&video, "resolution"),
        ["3840 × 2160 (4K UHD)", "2560 × 1440 (QHD)", "1920 × 1080 (Full HD)", "1280 × 720 (HD)", "854 × 480 (SD)"]
    );
    // The screen's own height, set by name (or a larger screen's): the screen's size, once.
    c.video.resolution = "2160p".into();
    let video = rows(Section::Recording, &uhd, &c);
    assert_eq!(options(&video, "resolution").len(), 5);
    let qhd = env().with_machine(screen(2560, 1440));
    let video = rows(Section::Recording, &qhd, &c);
    assert_eq!(options(&video, "resolution")[0], "2560 × 1440 (QHD)");
    assert_eq!(options(&video, "resolution").len(), 4);
    assert!(matches!(row(&video, "resolution").value(&c), Value::Text(v) if v == "source"));
    c.video.resolution = "source".into();
    // 16:9: nothing to choose.
    assert!(!video.iter().any(|r| r.id == "aspect"));
    assert!(!video.iter().any(|r| r.id == "ten_bit"));
    // An ultrawide screen can be recorded as 16:9, and the sizes follow.
    let wide = env().with_machine(screen(3440, 1440));
    let video = rows(Section::Recording, &wide, &c);
    assert_eq!(options(&video, "aspect"), ["The screen's (21:9)", "16:9, cropped in the middle"]);
    assert_eq!(options(&video, "resolution")[1], "2580 × 1080");
    row(&video, "aspect").apply(&mut c, Value::Text("16:9".into())).unwrap();
    let video = rows(Section::Recording, &wide, &c);
    assert_eq!(options(&video, "resolution")[..2], ["2560 × 1440 (QHD)", "1920 × 1080 (Full HD)"]);
}

#[test]
fn the_custom_preset_starts_from_the_one_left_then_keeps_its_settings() {
    let mut c = Config::default();
    c.video.preset = "quality".into();
    let env = with_nvenc();
    let video = rows(Section::Recording, &env, &c);
    row(&video, "preset").apply(&mut c, Value::Text("custom".into())).unwrap();
    assert_eq!(c.video.preset, "custom");
    // NVENC's best quality: CQ 19, not the scale's 23.
    assert_eq!(c.video.params["rc.quality"], "19");
    assert_eq!(c.video.params["multipass"], "qres");
    // Set by hand, then another preset and back: what was set by hand is kept.
    c.video.params.insert("rc.quality".into(), "21".into());
    let video = rows(Section::Recording, &env, &c);
    row(&video, "preset").apply(&mut c, Value::Text("balanced".into())).unwrap();
    row(&video, "preset").apply(&mut c, Value::Text("custom".into())).unwrap();
    assert_eq!(c.video.params["rc.quality"], "21");
}

#[test]
fn each_kind_of_encoder_keeps_the_one_chosen() {
    let mut c = Config::default();
    let env = with_nvenc();
    let kind = |c: &mut Config, v: &str| {
        row(&rows(Section::Recording, &env, c), "encoder_kind").apply(c, Value::Text(v.into())).unwrap();
    };
    c.video.encoder = "nvenc_h264".into();
    kind(&mut c, "software");
    assert_eq!(c.video.encoder, "auto");
    row(&rows(Section::Recording, &env, &c), "encoder").apply(&mut c, Value::Text("libx265".into())).unwrap();
    kind(&mut c, "hardware");
    assert_eq!(c.video.encoder, "nvenc_h264");
    kind(&mut c, "software");
    assert_eq!(c.video.encoder, "libx265");
}

#[test]
fn each_encoder_keeps_its_own_custom_settings() {
    let mut c = Config::default();
    let env = with_nvenc();
    let set = |c: &mut Config, id: &str, v: Value| {
        row(&rows(Section::Recording, &env, c), id).apply(c, v).unwrap();
    };
    set(&mut c, "preset", Value::Text("custom".into()));
    set(&mut c, "p:rc.quality", Value::Int(30));
    assert_eq!(c.video.params["rc.quality"], "30");
    // Another kind, another encoder: its own options, from the profile advised.
    set(&mut c, "encoder_kind", Value::Text("software".into()));
    let x264 = c.video.params.clone();
    assert_ne!(x264.get("rc.quality").map(String::as_str), Some("30"));
    set(&mut c, "p:rc.quality", Value::Int(18));
    set(&mut c, "encoder", Value::Text("libx265".into()));
    assert_ne!(c.video.params.get("rc.quality").map(String::as_str), Some("18"));
    // Back to each: what was set for it.
    set(&mut c, "encoder", Value::Text("libx264".into()));
    assert_eq!(c.video.params["rc.quality"], "18");
    set(&mut c, "encoder_kind", Value::Text("hardware".into()));
    assert_eq!(c.video.params["rc.quality"], "30");
}

#[test]
fn expert_settings_stay_folded_until_opened() {
    let mut c = Config::default();
    c.video.preset = "custom".into();
    let closed = rows(Section::Recording, &with_nvenc(), &c);
    assert!(matches!(row(&closed, "expert_video").kind, Kind::Expander));
    assert!(closed.iter().any(|r| r.id == "p:preset"));
    assert!(!closed.iter().any(|r| r.id == "p:multipass" || r.id == "chroma"));
    let open = with_nvenc().with_open(["expert_video".to_owned()].into());
    let opened = rows(Section::Recording, &open, &c);
    assert!(opened.iter().any(|r| r.id == "p:multipass"));
    assert!(opened.iter().any(|r| r.id == "chroma"));
}

#[test]
fn hdr_is_one_switch() {
    let mut c = Config::default();
    let env = env().with_display(Display { hdr: true, max_refresh: 60 });
    let images = rows(Section::Image, &env, &c);
    let hdr = row(&images, "image:defaults:image_hdr");
    assert_eq!(hdr.value(&c), Value::Bool(false));
    assert_eq!(c.image.defaults.hdr, "tonemap_sdr");
    hdr.apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.image.defaults.hdr, "keep_hdr");
    assert!(hdr.enabled());
    // WebP cannot keep it: the switch is greyed out, its "i" says why.
    c.image.defaults.format = "webp".into();
    let images = rows(Section::Image, &env, &c);
    let greyed = row(&images, "image:defaults:image_hdr");
    assert!(!greyed.enabled());
    assert!(greyed.info.contains("WebP"), "{}", greyed.info);
    assert!(greyed.apply(&mut c, Value::Bool(false)).is_err());
    let video = rows(Section::Recording, &env, &c);
    row(&video, "hdr").apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.video.hdr, "keep_hdr");
    row(&video, "hdr").apply(&mut c, Value::Bool(false)).unwrap();
    assert_eq!(c.video.hdr, "tonemap_sdr");
}

#[test]
fn presets_are_quality_balanced_performance_or_custom_and_custom_shows_the_encoder_options() {
    let mut c = Config::default();
    c.video.encoder_kind = "software".into();
    let ids = |c: &Config| -> Vec<String> { rows(Section::Recording, &env(), c).into_iter().map(|r| r.id).collect() };
    assert!(!ids(&c).iter().any(|i| i.starts_with("p:")));
    let preset = |c: &Config| row(&rows(Section::Recording, &env(), c), "preset").value(c);
    assert_eq!(preset(&c), Value::Text("balanced".into()));
    c.video.preset = "performance".into();
    assert_eq!(preset(&c), Value::Text("performance".into()));
    // The compact profile of before 1.0 is the balanced one; older presets are shown as custom.
    c.video.preset = "small".into();
    assert_eq!(preset(&c), Value::Text("balanced".into()));
    c.video.preset = "fast".into();
    let video = rows(Section::Recording, &env(), &c);
    assert_eq!(row(&video, "preset").value(&c), Value::Text("custom".into()));
    c.video.preset = "custom".into();
    let video = rows(Section::Recording, &env(), &c);
    assert!(ids(&c).iter().any(|i| i == "p:rc.quality"));
    // A custom option is stored by its key and read back (the default until set).
    let crf = row(&video, "p:rc.quality");
    assert_eq!(crf.value(&c), Value::Int(23));
    crf.apply(&mut c, Value::Int(18)).unwrap();
    assert_eq!(c.video.params["rc.quality"], "18");
    assert_eq!(crf.value(&c), Value::Int(18));
    // Values are shown by name.
    let Kind::Choice(presets) = &row(&video, "p:preset").kind else { panic!("the preset is a list") };
    assert_eq!(presets[0].label, "Ultra fast");
    // The fields follow the rate mode: a bitrate replaces the quality.
    row(&video, "p:rc.mode").apply(&mut c, Value::Text("vbr".into())).unwrap();
    let after = ids(&c);
    assert!(!after.iter().any(|i| i == "p:rc.quality"));
    assert!(after.iter().any(|i| i == "p:rc.bitrate"));
    assert!(after.iter().any(|i| i == "p:rc.maxrate"));
    // The ceiling shown is the one encoded: never under the bitrate.
    c.video.params.insert("rc.bitrate".into(), "30000".into());
    assert_eq!(row(&rows(Section::Recording, &env(), &c), "p:rc.maxrate").value(&c), Value::Int(30_000));
}

#[test]
fn an_encoder_this_computer_lacks_shows_as_the_one_that_records() {
    let mut c = Config::default();
    c.video.encoder = "nvenc_av1".into();
    let video = rows(Section::Recording, &with_nvenc(), &c);
    assert_eq!(row(&video, "encoder").value(&c), Value::Text("nvenc_h264".into()));
    // Without any hardware encoder, the kind follows the software one chosen; the hardware one waits aside.
    let none = env().with_probe(Some(vixeeny_encode::probe::ProbeResult::default()), false);
    row(&rows(Section::Recording, &none, &c), "encoder").apply(&mut c, Value::Text("libx265".into())).unwrap();
    assert_eq!((c.video.encoder_kind.as_str(), c.video.encoder.as_str()), ("software", "libx265"));
    assert_eq!(c.video.encoder_by_kind["hardware"], "nvenc_av1");
}

#[test]
fn the_kind_of_encoder_waits_for_the_search_to_end() {
    let c = Config::default();
    let looking = env().with_probe(None, true);
    assert!(row(&rows(Section::Recording, &looking, &c), "encoder_kind").greyed);
    assert!(!row(&rows(Section::Recording, &with_nvenc(), &c), "encoder_kind").greyed);
}

#[test]
fn a_replay_whose_encoders_could_not_be_looked_for_can_still_be_turned_off() {
    let mut c = Config::default();
    c.replay.enabled = true;
    let replay = rows(Section::Replay, &env(), &c);
    let switch = row(&replay, "replay_enabled");
    assert!(!switch.warning.is_empty() && !switch.greyed);
    switch.apply(&mut c, Value::Bool(false)).unwrap();
    assert!(!c.replay.enabled);
}

#[test]
fn a_picture_ratio_of_the_settings_file_is_shown_and_kept() {
    let mut c = Config::default();
    c.video.aspect = "4:3".into();
    let video = rows(Section::Recording, &env(), &c);
    let aspect = row(&video, "aspect");
    assert_eq!(aspect.value(&c), Value::Text("4:3".into()));
    aspect.apply(&mut c, Value::Text("4:3".into())).unwrap();
    assert_eq!(c.video.aspect, "4:3");
}

#[test]
fn programs_are_the_same_however_their_case_is_written() {
    let mut c = Config::default();
    c.replay.enabled = true;
    c.replay.always = vec!["Game.exe".into()];
    let program = AudioEntry { id: "game.exe".into(), name: "Game".into(), icon: None };
    let e = env().with_open(["games".to_owned()].into()).with_audio(AudioDevices {
        programs: vec![program],
        games: vec!["game.exe".into()],
        ..AudioDevices::default()
    });
    let replay = rows(Section::Replay, &e, &c);
    assert_eq!(replay.iter().filter(|r| r.id.starts_with("game:")).count(), 1);
    let game = row(&replay, "game:game.exe");
    assert_eq!(game.value(&c), Value::Text("always".into()));
    game.apply(&mut c, Value::Text("auto".into())).unwrap();
    assert!(c.replay.always.is_empty());
}

#[test]
fn the_disk_alert_of_the_videos_goes_with_the_recording_widget() {
    let mut c = Config::default();
    assert!(has(Section::Recording, &c, "disk_alert:videos"));
    c.recording_widget.enabled = false;
    assert!(!has(Section::Recording, &c, "disk_alert:videos"));
}

#[test]
fn the_sound_to_record_is_one_choice_and_the_microphone_another() {
    let mut c = Config::default();
    // By default, the recorded program only; the test starts from all the PC sound.
    assert_eq!(c.video.audio.sources, [TARGET_SOURCE]);
    c.video.audio.capture = "system".into();
    c.video.audio.sources = vec!["system".into()];
    let e = env().with_audio(AudioDevices {
        outputs: vec![AudioEntry { id: "{out-1}".into(), name: "Headset".into(), icon: None }],
        inputs: vec![AudioEntry { id: "{in-1}".into(), name: "Blue Yeti".into(), icon: None }],
        programs: vec![AudioEntry { id: "spotify.exe".into(), name: "Spotify".into(), icon: None }],
        games: Vec::new(),
    });
    let audio = rows(Section::Recording, &e, &c);
    // All the PC sound; the microphone is off, its choice left out.
    let capture = |c: &Config| row(&rows(Section::Recording, &e, c), "audio_capture").value(c);
    assert_eq!(capture(&c), Value::Text("system".into()));
    assert_eq!(row(&audio, "mic_on").value(&c), Value::Bool(false));
    assert!(!has_in(&audio, "mic_device"));
    assert!(!has_in(&audio, "mic_volume"));
    // One track: nothing to route.
    assert!(!has_in(&audio, "audio_routing"));
    // On: the Windows default, then the one picked.
    row(&audio, "mic_on").apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.video.audio.sources, ["system", "mic"]);
    let audio = rows(Section::Recording, &e, &c);
    assert!(row(&audio, "mic_volume").meter);
    assert_eq!(row(&audio, "mic_volume").number_text(100, Lang::Fr), "100\u{a0}%");
    match &row(&audio, "audio_routing").kind {
        Kind::Choice(o) => assert_eq!(o.len(), 2),
        _ => panic!("audio_routing is a choice"),
    }
    match &row(&audio, "mic_device").kind {
        Kind::Choice(o) => {
            assert_eq!(o.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Windows default", "Blue Yeti"])
        }
        _ => panic!("mic_device is a choice"),
    }
    row(&audio, "mic_device").apply(&mut c, Value::Text("mic:{in-1}".into())).unwrap();
    // The recorded program: the microphone stays.
    let set = |c: &mut Config, mode: &str| {
        row(&rows(Section::Recording, &e, c), "audio_capture").apply(c, Value::Text(mode.into())).unwrap();
    };
    set(&mut c, "target");
    assert_eq!(c.video.audio.sources, ["mic:{in-1}", TARGET_SOURCE]);
    // One output: the first device, then the one picked.
    set(&mut c, "output");
    assert_eq!(c.video.audio.sources, ["mic:{in-1}", "out:{out-1}"]);
    let audio = rows(Section::Recording, &e, &c);
    assert_eq!(row(&audio, "audio_output").value(&c), Value::Text("out:{out-1}".into()));
    // Chosen programs: ticked one by one; none ticked is still that choice.
    set(&mut c, "programs");
    assert_eq!(c.video.audio.sources, ["mic:{in-1}"]);
    assert_eq!(capture(&c), Value::Text("programs".into()));
    let audio = rows(Section::Recording, &e, &c);
    assert_eq!(row(&audio, "src:app:spotify.exe").label, "Spotify");
    row(&audio, "src:app:spotify.exe").apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.video.audio.sources, ["mic:{in-1}", "app:spotify.exe"]);
    // Another mode, then back: the device and the programs chosen come back.
    c.video.audio.set_aside = vec!["out:{out-2}".into()];
    set(&mut c, "system");
    set(&mut c, "output");
    assert_eq!(c.video.audio.sources, ["mic:{in-1}", "out:{out-2}"]);
    set(&mut c, "programs");
    assert_eq!(c.video.audio.sources, ["mic:{in-1}", "app:spotify.exe"]);
    assert_eq!(c.video.audio.set_aside, ["out:{out-2}"]);
    // A ticked program that is closed now stays listed.
    c.video.audio.sources.push("app:game.exe".into());
    let audio = rows(Section::Recording, &e, &c);
    assert_eq!(row(&audio, "src:app:game.exe").label, "game.exe (closed)");
    // Off removes the microphone, whichever it was; on again, it is back.
    row(&audio, "mic_on").apply(&mut c, Value::Bool(false)).unwrap();
    assert_eq!(c.video.audio.sources, ["app:spotify.exe", "app:game.exe"]);
    row(&audio, "mic_on").apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.video.audio.sources, ["app:spotify.exe", "app:game.exe", "mic:{in-1}"]);
    // Older settings without the field: read from their sources.
    let mut old = Config::default();
    old.video.audio.sources = vec!["mic".into()];
    old.video.audio.capture = "system".into();
    assert_eq!(capture(&old), Value::Text("none".into()));
}

#[test]
fn a_page_goes_back_to_how_it_comes_alone() {
    let mut c = Config::default();
    assert!(Section::ALL.iter().all(|s| !differs(*s, &c)));
    c.general.theme = "dark".into();
    c.video.fps = 30;
    c.video.audio.bitrate_kbps = 320;
    c.video.audio.set_aside = vec!["out:{x}".into()];
    assert!(differs(Section::General, &c) && differs(Section::Recording, &c));
    assert!(!differs(Section::Image, &c));
    reset(Section::Recording, &mut c);
    assert_eq!(c.video.fps, Config::default().video.fps);
    // The sound is on the same page.
    assert_eq!(c.video.audio.bitrate_kbps, Config::default().video.audio.bitrate_kbps);
    assert!(!differs(Section::Recording, &c));
    assert_eq!(c.video.audio.set_aside, ["out:{x}"]);
    assert_eq!(c.general.theme, "dark");
    reset_all(&mut c);
    assert_eq!(c.general.theme, Config::default().general.theme);
}

#[test]
fn the_volumes_are_percentages_of_each_side() {
    let mut c = Config::default();
    let audio = rows(Section::Recording, &env(), &c);
    let capture = row(&audio, "capture_volume");
    assert_eq!(capture.value(&c), Value::Int(100));
    capture.apply(&mut c, Value::Int(152)).unwrap();
    assert_eq!(c.video.audio.volumes["capture"], 1.5);
    // As it is: nothing written.
    capture.apply(&mut c, Value::Int(100)).unwrap();
    assert!(c.video.audio.volumes.is_empty());
    c.video.audio.sources.push("mic".into());
    let audio = rows(Section::Recording, &env(), &c);
    row(&audio, "mic_volume").apply(&mut c, Value::Int(60)).unwrap();
    assert_eq!(c.video.audio.volumes["mic"], 0.6);
    // Nothing recorded besides the microphone: no volume for it.
    c.video.audio.capture = "none".into();
    c.video.audio.sources = vec!["mic".into()];
    assert!(!has(Section::Recording, &c, "capture_volume"));
}

#[test]
fn the_replay_can_go_on_after_its_shortcut() {
    let mut c = Config::default();
    c.replay.enabled = true;
    let replay = rows(Section::Replay, &env(), &c);
    let after = row(&replay, "replay_after");
    assert_eq!(after.value(&c), Value::Bool(false));
    assert!(!has_in(&replay, "replay_after_seconds"));
    after.apply(&mut c, Value::Bool(true)).unwrap();
    let replay = rows(Section::Replay, &env(), &c);
    row(&replay, "replay_after_seconds").apply(&mut c, Value::Int(12)).unwrap();
    assert_eq!(c.replay.after(), 12);
    // Off, then on again: the seconds are kept.
    row(&replay, "replay_after").apply(&mut c, Value::Bool(false)).unwrap();
    assert_eq!(c.replay.after(), 0);
    row(&replay, "replay_after").apply(&mut c, Value::Bool(true)).unwrap();
    assert_eq!(c.replay.after(), 12);
    assert_eq!(row(&rows(Section::Overlay, &env(), &c), "overlay_edge").picker, Picker::Edge);
}

#[test]
fn a_search_finds_settings_by_the_start_of_their_words_without_accents() {
    let fr = Env::new(Lang::Fr, "1");
    let mut c = Config::default();
    c.video.preset = "custom".into();
    c.replay.enabled = true;
    assert!(matches("debit", "Débit audio (kbit/s)"));
    assert!(matches("AUDIO deb", "Débit audio (kbit/s)"));
    assert!(!matches("bit", "Débit audio"));
    assert!(!matches("  ", "Débit audio"));
    let found = search("dossier", &fr, &c);
    let pages: Vec<Section> = found.iter().map(|f| f.section).collect();
    assert!(pages.contains(&Section::Image) && pages.contains(&Section::Replay));
    // The folded expert settings are found too.
    let found = search("chroma", &fr, &c);
    assert_eq!(found[0].section, Section::Recording);
    assert!(search("zzz", &fr, &c).is_empty());
}

#[test]
fn bad_video_settings_are_reported() {
    let mut c = Config::default();
    assert!(video_problems(&c, (1920, 1080), &env()).is_empty());
    c.video.container = "avi".into();
    let problems = video_problems(&c, (1920, 1080), &Env::new(Lang::Fr, "1"));
    assert!(problems.iter().any(|p| p.contains("conteneur")), "{problems:?}");
}

/// What depends on this computer's encoders is told too: the recording would refuse to start.
#[test]
fn an_encoder_too_small_for_the_screen_is_reported() {
    use vixeeny_encode::probe::{EncoderProbe, FormatProbe, ProbeResult};
    use vixeeny_encode::registry::Chroma;
    let probe = ProbeResult {
        encoders: vec![EncoderProbe {
            id: "qsv_h264".into(),
            adapter: Some(0),
            formats: vec![FormatProbe { depth: 8, chroma: Chroma::C420, uhd: true, hdr: false }],
            tools: None,
            max: Some((4096, 4096)),
        }],
        ..ProbeResult::default()
    };
    let probed = env().with_probe(Some(probe), false);
    let mut c = Config::default();
    c.video.encoder_kind = "hardware".into();
    c.video.encoder = "qsv_h264".into();
    c.video.resolution = "source".into();
    assert!(video_problems(&c, (3840, 2160), &probed).is_empty());
    let problems = video_problems(&c, (5120, 1440), &probed);
    assert!(problems.iter().any(|p| p.contains("4096")), "{problems:?}");
}

#[test]
fn the_replay_says_how_big_it_will_be_and_where_auto_keeps_it() {
    use crate::machine::{Machine, Screen};
    let with_ram = |gb: u64| {
        with_nvenc().with_machine(Machine {
            ram_bytes: gb << 30,
            screens: vec![Screen { number: 1, primary: true, name: "4K".into(), width: 3840, height: 2160, hz: 144 }],
            ..Machine::default()
        })
    };
    let mut c = Config::default();
    c.replay.enabled = true;
    c.replay.duration_seconds = 1200;
    // Under the storage's name.
    let hint = |env: &Env, c: &Config| row(&rows(Section::Replay, env, c), "replay_storage").detail.clone();
    assert!(hint(&with_ram(64), &c).ends_with("in RAM"), "{}", hint(&with_ram(64), &c));
    assert!(hint(&with_ram(8), &c).contains("on the disk"), "{}", hint(&with_ram(8), &c));
    c.replay.storage = "disk".into();
    assert!(!hint(&with_ram(64), &c).contains(" in RAM"));
    assert!(hint(&with_ram(64), &c).contains("GB"));
}

#[test]
fn the_replay_starts_on_the_performance_profile_and_the_videos_encoder() {
    let mut c = Config::default();
    c.replay.enabled = true;
    let marked = |rows: &[Row], id: &str| -> Vec<String> {
        let Kind::Choice(presets) = &row(rows, id).kind else {
            panic!("the profile is a choice");
        };
        presets.iter().filter(|o| o.recommended).map(|o| o.value.clone()).collect()
    };
    let replay = rows(Section::Replay, &with_nvenc(), &c);
    assert_eq!(row(&replay, "replay:preset").value(&c), Value::Text("performance".into()));
    assert_eq!(marked(&replay, "replay:preset"), ["performance"]);
    // Not a custom one: no options by hand. The videos advise the balanced one.
    assert!(!replay.iter().any(|r| r.id.starts_with("replay:p:")));
    let video = rows(Section::Recording, &with_nvenc(), &c);
    assert_eq!(marked(&video, "preset"), ["balanced"]);
    // Always on the graphics card: no choice of the kind.
    assert!(!has_in(&replay, "replay:encoder_kind") && has_in(&video, "encoder_kind"));
    // The encoder `auto` stands for is the videos' one.
    let both = with_nvenc_av1();
    let replay = rows(Section::Replay, &both, &c);
    assert_eq!(row(&replay, "replay:encoder").value(&c), Value::Text("nvenc_av1".into()));
    // No hardware encoder: no replay, said beside its switch.
    let none = env().with_probe(Some(vixeeny_encode::probe::ProbeResult::default()), false);
    let replay = rows(Section::Replay, &none, &c);
    assert_eq!(replay.len(), 1);
    assert!(replay[0].greyed && !replay[0].warning.is_empty());
    assert_eq!(replay[0].value(&c), Value::Bool(false));
}

fn with_nvenc_av1() -> Env {
    use vixeeny_encode::probe::{EncoderProbe, FormatProbe, ProbeResult};
    use vixeeny_encode::registry::Chroma;
    let probe = |id: &str| EncoderProbe {
        id: id.into(),
        adapter: Some(0),
        formats: vec![FormatProbe { depth: 8, chroma: Chroma::C420, uhd: true, hdr: false }],
        tools: None,
        max: None,
    };
    let probe = ProbeResult { encoders: vec![probe("nvenc_h264"), probe("nvenc_av1")], ..ProbeResult::default() };
    env().with_probe(Some(probe), false)
}

#[test]
fn settings_explain_themselves_and_recommend_only_numbers() {
    let mut c = Config::default();
    c.video.preset = "custom".into();
    let video = rows(Section::Recording, &with_nvenc(), &c);
    assert!(row(&video, "encoder_kind").info.starts_with("Hardware:"));
    assert!(!row(&video, "encoder_kind").info.contains("Recommended"));
    assert!(row(&video, "p:preset").info.contains("Recommended here: P4"));
    assert!(row(&video, "p:preset").info.contains("P6 and P7"));
    assert!(row(&video, "p:rc.quality").info.contains("Recommended: 24"));
    // The speed that keeps up is marked in the list too, and only it.
    let Kind::Choice(presets) = &row(&video, "p:preset").kind else {
        panic!("the preset is a choice");
    };
    let marked: Vec<_> = presets.iter().filter(|o| o.recommended).map(|o| o.label.as_str()).collect();
    assert_eq!(marked, ["P4"]);
    // A setting with nothing to add has no "i".
    assert!(row(&video, "video_cursor").info.is_empty());
    assert!(row(&video, "preset").info.contains("Performance"));
    c.image.defaults.format = "jpeg".into();
    let image = rows(Section::Image, &env(), &c);
    assert!(row(&image, "image:defaults:image_format").info.is_empty());
    assert!(row(&image, "image:defaults:jpeg_quality").info.is_empty());
}
