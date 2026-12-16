// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn old_image_settings_are_preserved_for_every_capture_kind() {
    let config = Config::from_toml("schema_version = 10\n[image]\nformat = 'png'\nshow_cursor = true\ncopy_to_clipboard = false\n[image.jpeg]\nquality = 42\n").unwrap();
    for kind in ImageKind::ALL {
        let image = config.image.get(kind);
        assert_eq!(image.format, "png");
        assert!(image.show_cursor && image.keep_copy);
        assert!(!image.copy_to_clipboard);
        assert_eq!(image.jpeg.quality, 42);
    }
    let encoded = toml::to_string(&config).unwrap();
    let decoded = Config::from_toml(&encoded).unwrap();
    assert_eq!(config, decoded);
}

#[test]
fn backdrop_colours_read_as_codes_or_names() {
    assert_eq!(parse_hex("#0063B1"), Some([0x00, 0x63, 0xb1]));
    assert_eq!(parse_hex("f80"), Some([0xff, 0x88, 0x00]));
    assert_eq!(parse_hex("#12345"), None);
    assert_eq!(parse_hex("#gg0000"), None);
    assert_eq!(hex([0, 99, 177]), "#0063b1");
    let mut image = Image::default();
    assert_eq!(image.backdrop_colour(), None);
    image.backdrop_colour = "blue".into();
    assert_eq!(image.backdrop_colour(), Some([0x00, 0x63, 0xb1]));
    image.backdrop_colour = "#102030".into();
    assert_eq!(image.backdrop_colour(), Some([0x10, 0x20, 0x30]));
    assert_eq!(image.backdrop_gradient().0, [0x65, 0x4e, 0xa3]);
    image.backdrop_gradient = "#000000,#ffffff".into();
    assert_eq!(image.backdrop_gradient(), ([0; 3], [255; 3]));
}

#[test]
fn a_merge_keeps_both_sides_changes() {
    let base = Config::default();
    // The settings window changed the theme; the widget, moved, changed its place.
    let mut ours = base.clone();
    ours.general.theme = "dark".into();
    let mut theirs = base.clone();
    theirs.recording_widget.corner = "custom".into();
    theirs.recording_widget.custom = (0.3, 0.7);
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(merged.general.theme, "dark");
    assert_eq!(merged.recording_widget.corner, "custom");
    assert_eq!(merged.recording_widget.custom, (0.3, 0.7));
    // Both changed the same setting: ours wins.
    ours.recording_widget.corner = "bottom_right".into();
    assert_eq!(merge(&base, &ours, &theirs).recording_widget.corner, "bottom_right");
    // Nothing changed on our side: theirs as it is.
    assert_eq!(merge(&base, &base, &theirs), theirs);
}

#[test]
fn a_merge_keeps_what_ours_removed() {
    let mut base = Config::default();
    base.video.audio.volumes.insert("mic".into(), 0.5);
    base.video.params.insert("cq".into(), "20".into());
    // The microphone back to 100 % (no entry) and the encoder option reset; elsewhere, the theme changed.
    let mut ours = base.clone();
    ours.video.audio.volumes.clear();
    ours.video.params.clear();
    let mut theirs = base.clone();
    theirs.general.theme = "dark".into();
    let merged = merge(&base, &ours, &theirs);
    assert!(merged.video.audio.volumes.is_empty());
    assert!(merged.video.params.is_empty());
    assert_eq!(merged.general.theme, "dark");
}

#[test]
fn a_merge_keeps_what_theirs_removed() {
    let mut base = Config::default();
    base.video.params.insert("cq".into(), "20".into());
    base.video.params.insert("preset".into(), "p5".into());
    let mut theirs = base.clone();
    theirs.video.params.clear();
    // Of the two they removed, ours changed one: it stays.
    let mut ours = base.clone();
    ours.video.params.insert("preset".into(), "p7".into());
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(merged.video.params, [("preset".to_owned(), "p7".to_owned())].into());
}

#[test]
fn a_missing_empty_or_partial_file_gives_the_defaults() {
    let path = std::env::temp_dir().join("vx-definitely-missing/config.toml");
    assert_eq!(Config::load(&path).unwrap(), Config::default());
    assert_eq!(Config::from_toml("").unwrap(), Config::default());
    let cfg = Config::from_toml("[general]\nautostart = false\n").unwrap();
    // A setting of older versions, gone since: left aside.
    assert_eq!(Config::from_toml("[general]\nsounds = true\n").unwrap(), Config::default());
    assert!(!cfg.general.autostart);
    assert_eq!(cfg.general.app_idle_exit_seconds, 30);
    assert_eq!(cfg.hotkeys, Hotkeys::default());
}

#[test]
fn a_value_that_cannot_be_read_takes_its_default_alone() {
    let text = "schema_version = 6\n\
        [general]\nautostart = \"yes\"\nnotifications = false\n\
        [hotkeys]\ncapture_region = [\"F8\"]\nrecord_toggle = \"F9\"\n\
        [image]\nformat = \"png\"\n[image.jpeg]\nquality = \"high\"\n\
        [replay]\nduration_seconds = -5\n";
    let cfg = Config::from_toml(text).unwrap();
    let defaults = Config::default();
    assert_eq!(cfg.general.autostart, defaults.general.autostart);
    // The general switch of then: every card but the games'.
    assert!(!cfg.notifications.image_saved && !cfg.notifications.failures);
    assert!(cfg.notifications.enabled && cfg.notifications.game_start(true));
    assert_eq!(cfg.hotkeys.capture_region, ["F8"]);
    assert_eq!(cfg.hotkeys.record_toggle, defaults.hotkeys.record_toggle);
    assert_eq!(cfg.image.region.format, "png");
    assert_eq!(cfg.image.region.jpeg, defaults.image.region.jpeg);
    assert_eq!(cfg.replay.duration_seconds, defaults.replay.duration_seconds);
}

#[test]
fn a_file_read_in_part_is_kept_aside_first() {
    let dir = std::env::temp_dir().join(format!("vx-config-bak-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    let backup = dir.join("config.toml.bak");
    std::fs::write(&path, "[hotkeys]\ncapture_region = [\"F8\"]\n").unwrap();
    Config::load(&path).unwrap();
    assert!(!backup.exists());
    for text in ["[general]\nautostart = 3\n", "not toml ["] {
        std::fs::write(&path, text).unwrap();
        let _ = Config::load(&path);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_from_a_newer_version_is_not_written_over() {
    let dir = std::env::temp_dir().join(format!("vx-config-newer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    let newer = format!("schema_version = {}\n[general]\nsomething_new = true\n", SCHEMA_VERSION + 1);
    std::fs::write(&path, &newer).unwrap();
    assert!(matches!(Config::default().save(&path), Err(ConfigError::TooNew { .. })));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    // A damaged file is written over (`load` kept it aside).
    std::fs::write(&path, "not toml [").unwrap();
    Config::default().save(&path).unwrap();
    assert!(Config::load(&path).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_from_a_newer_version_or_damaged_is_refused() {
    let err = Config::from_toml("schema_version = 99\n").unwrap_err();
    assert!(matches!(err, ConfigError::TooNew { found: 99, .. }));
    for text in ["schema_version = 0\n", "schema_version = \"x\"\n"] {
        assert!(matches!(Config::from_toml(text), Err(ConfigError::BadVersion)));
    }
}

#[test]
fn older_files_record_fragmented_mp4_without_the_cursor() {
    let text = "schema_version = 1\n[profiles.default]\ncontainer = \"mp4_hybrid\"\n\
                show_cursor = true\n[profiles.mkv]\ncontainer = \"mkv\"\n";
    let cfg = Config::from_toml(text).unwrap();
    assert_eq!(cfg.schema_version, SCHEMA_VERSION);
    // Then hybrid (1.0).
    assert_eq!(cfg.video.container, "mp4_hybrid");
    assert!(!cfg.video.show_cursor);
}

#[test]
fn the_profile_in_use_becomes_the_video_settings() {
    let text = "schema_version = 2\n[video]\nprofile = \"Game\"\n\
                [profiles.default]\nfps = 30\n[profiles.Game]\nfps = 120\n\
                [replay]\nprofile = \"default\"\nduration_seconds = 60\n";
    let cfg = Config::from_toml(text).unwrap();
    assert_eq!(cfg.video.fps, 120);
    assert_eq!(cfg.replay.duration_seconds, 60);
    // A missing profile falls back to `default`, then to the defaults.
    let text = "schema_version = 2\n[video]\nprofile = \"Gone\"\n[profiles.default]\nfps = 30\n";
    assert_eq!(Config::from_toml(text).unwrap().video.fps, 30);
    let text = "schema_version = 2\n[video]\nprofile = \"Gone\"\n";
    assert_eq!(Config::from_toml(text).unwrap().video, Video::default());
}

#[test]
fn the_widget_that_hid_when_idle_now_fades() {
    let text = "schema_version = 4\n[recording_widget]\nauto_hide = true\n";
    assert_eq!(Config::from_toml(text).unwrap().recording_widget.display, "fade");
    let text = "schema_version = 4\n[recording_widget]\nauto_hide = false\n";
    assert_eq!(Config::from_toml(text).unwrap().recording_widget.display, "always");
}

#[test]
fn one_naming_becomes_that_of_each_kind() {
    let text = "schema_version = 3\n[paths]\nfilename_template = \"{app}-{date}\"\n\
                use_foreground_app = false\n";
    let cfg = Config::from_toml(text).unwrap();
    for naming in [&cfg.paths.naming.images, &cfg.paths.naming.videos, &cfg.paths.naming.replays] {
        assert_eq!(naming.template, "{app}-{date}");
    }
    // Without them, the defaults.
    let cfg = Config::from_toml("schema_version = 3\n[paths]\nimages = \"x\"\n").unwrap();
    assert_eq!(cfg.paths.naming, PerKindNaming::default());
}

#[test]
fn a_third_shortcut_is_dropped() {
    let cfg = Config::from_toml("schema_version = 5\n[hotkeys]\nreplay_save = [\"Ctrl+1\", \"Ctrl+2\", \"Ctrl+3\"]\n")
        .unwrap();
    assert_eq!(cfg.hotkeys.replay_save, ["Ctrl+1", "Ctrl+2"]);
}

#[test]
fn the_scrolling_capture_gets_its_shortcut_when_free() {
    let read = |hotkeys: &str| Config::from_toml(&format!("schema_version = 6\n[hotkeys]\n{hotkeys}")).unwrap().hotkeys;
    // Given its shortcut, then moved to the one of 1.0.
    let h = read("capture_scrolling = []\n");
    assert_eq!(h.capture_scrolling, ["Shift+PrintScreen"]);
    let h = read("capture_scrolling = [\"F7\"]\n");
    assert_eq!(h.capture_scrolling, ["F7"]);
    let h = read("capture_scrolling = []\nopen_settings = [\"ctrl+printscreen\"]\n");
    assert!(h.capture_scrolling.is_empty());
}

#[test]
fn the_actions_without_a_shortcut_get_theirs_when_free() {
    let read =
        |hotkeys: &str| Config::from_toml(&format!("schema_version = 12\n[hotkeys]\n{hotkeys}")).unwrap().hotkeys;
    let h = read("capture_last_region = []\nrecord_region = []\nrecord_window = [\"F6\"]\n");
    assert_eq!(h.capture_last_region, ["Ctrl+Shift+PrintScreen"]);
    assert_eq!(h.record_region, ["Ctrl+Shift+F9"]);
    assert_eq!(h.record_window, ["F6"]);
    assert_eq!(h.capture_text, ["Ctrl+Alt+PrintScreen"]);
    // Taken by another action: it stays there.
    let h = read("record_region = []\nreplay_save = [\"shift+ctrl+f9\"]\n");
    assert!(h.record_region.is_empty());
    assert_eq!(h.replay_save, ["shift+ctrl+f9"]);
}

#[test]
fn the_former_default_shortcuts_move_off_ctrl_shift_letters() {
    let read = |hotkeys: &str| Config::from_toml(&format!("schema_version = 7\n[hotkeys]\n{hotkeys}")).unwrap().hotkeys;
    let h = read(
        "record_toggle = [\"Ctrl+Shift+R\", \"F9\"]\nrecord_pause = [\"Shift+Ctrl+P\"]\n\
         replay_save = [\"Alt+S\"]\n",
    );
    // Moved, then without Shift (1.0).
    assert_eq!(h.record_toggle, ["Ctrl+F9", "F9"]);
    assert_eq!(h.record_pause, ["Ctrl+F10"]);
    // Changed by the user: kept.
    assert_eq!(h.replay_save, ["Alt+S"]);
    // The new one already given to another action: the old one stays.
    let h = read("replay_edit = [\"Ctrl+Shift+E\"]\nopen_settings = [\"Ctrl+Shift+F12\"]\n");
    assert_eq!(h.replay_edit, ["Ctrl+Shift+E"]);
}

#[test]
fn the_former_defaults_move_to_the_new_ones() {
    let read = |text: &str| Config::from_toml(&format!("schema_version = 8\n{text}")).unwrap();
    let cfg = read(
        "[hotkeys]\ncapture_fullscreen = [\"Shift+PrintScreen\"]\n\
         capture_scrolling = [\"Ctrl+PrintScreen\"]\nrecord_toggle = [\"Ctrl+Shift+F9\", \"F9\"]\n\
         replay_save = [\"Alt+S\"]\n\
         [paths]\nimages = \"{pictures}/Vixeeny\"\nvideos = \"D:\\\\Clips\"\n\
         replays = \"{videos}/Vixeeny/Replays\"\n\
         [video]\ncontainer = \"mp4_fragmented\"\n",
    );
    // The screen and the scrolling capture swap theirs.
    assert_eq!(cfg.hotkeys.capture_fullscreen, ["Ctrl+PrintScreen"]);
    assert_eq!(cfg.hotkeys.capture_scrolling, ["Shift+PrintScreen"]);
    assert_eq!(cfg.hotkeys.record_toggle, ["Ctrl+F9", "F9"]);
    assert_eq!(cfg.hotkeys.replay_save, ["Alt+S"]);
    assert_eq!(cfg.paths.images, crate::paths::DEFAULT_IMAGES);
    assert_eq!(cfg.paths.videos, "D:\\Clips");
    assert_eq!(cfg.paths.replays, crate::paths::DEFAULT_REPLAYS);
    assert_eq!(cfg.video.container, "mp4_hybrid");
    // A new one held by an action that keeps it: that move does not happen, nor the one that would land on the
    // shortcut left in place.
    let cfg = read(
        "[hotkeys]\ncapture_fullscreen = [\"Shift+PrintScreen\"]\n\
         capture_scrolling = [\"Ctrl+PrintScreen\"]\nopen_settings = [\"Ctrl+PrintScreen\", \"Ctrl+F9\"]\n\
         record_toggle = [\"Ctrl+Shift+F9\"]\n",
    );
    assert_eq!(cfg.hotkeys.capture_fullscreen, ["Shift+PrintScreen"]);
    assert_eq!(cfg.hotkeys.capture_scrolling, ["Ctrl+PrintScreen"]);
    assert_eq!(cfg.hotkeys.record_toggle, ["Ctrl+Shift+F9"]);
}

#[test]
fn the_replay_starts_light_on_a_hardware_encoder() {
    let cfg = Config::default();
    let replay = cfg.replay_video();
    assert_eq!((replay.encoder.as_str(), replay.auto_codec.as_str()), ("auto", ""));
    assert_eq!((replay.resolution.as_str(), replay.fps, replay.preset.as_str()), ("1080p", 60, "performance"));
    assert_eq!((cfg.replay.duration_seconds, cfg.replay.duration_unit.as_str()), (180, "minutes"));
    assert_eq!(cfg.video.preset, "balanced");
    assert_eq!((replay.audio.codec.as_str(), replay.audio.bitrate_kbps), ("auto", 192));
    assert_eq!((replay.audio.capture.as_str(), replay.audio.routing.as_str()), ("target", "mix_all"));
    // The videos keep theirs, and the replay takes them all, sound included, when it follows them.
    assert_eq!(cfg.video.auto_codec, "");
    let mut cfg = cfg;
    cfg.video.audio.bitrate_kbps = 320;
    cfg.replay.same_as_video = true;
    assert_eq!(cfg.replay_video().audio.bitrate_kbps, 320);
    assert_eq!(cfg.replay_video().resolution, "source");
    // Never the processor: the hardware encoder the settings had, else the best one.
    cfg.video.encoder_kind = "software".into();
    cfg.video.encoder = "libx265".into();
    assert_eq!(cfg.replay_video().encoder, "auto");
    cfg.video.encoder_by_kind.insert("hardware".into(), "nvenc_hevc".into());
    assert_eq!(
        (cfg.replay_video().encoder_kind.as_str(), cfg.replay_video().encoder.as_str()),
        ("hardware", "nvenc_hevc")
    );
    // A file without them gets them too.
    let read = Config::from_toml(&format!("schema_version = {SCHEMA_VERSION}\n[replay]\nenabled = true\n")).unwrap();
    assert_eq!(read.replay.video, Video::replay());
}

#[test]
fn the_settings_of_before_1_0_find_their_new_places() {
    let read = |text: &str| Config::from_toml(&format!("schema_version = 9\n{text}")).unwrap();
    let cfg = read(
        "[general]\nnotifications = false\n\
         [video]\nfps = 120\npreset = \"small\"\n[video.audio]\nbitrate_kbps = 320\n\
         [replay]\nnotify = \"on\"\nduration_seconds = 300\nafter_seconds = 10\n\
         [recording_widget]\ndisk_alert_percent = 0\n\
         [paths.naming.images]\ntemplate = \"{app}_{date}_{time}\"\n\
         [paths.naming.videos]\ntemplate = \"{app}-{date}\"\n\
         [hotkeys]\nopen_settings = [\"Ctrl+F7\"]\ncapture_all_monitors = []\nreplay_toggle = []\n",
    );
    let n = &cfg.notifications;
    assert!(n.enabled && !n.image_saved && !n.updates);
    assert!(n.game_start(true) && !n.game_start(false));
    // Five minutes, and ten seconds after the shortcut.
    assert_eq!((cfg.replay.duration_seconds, cfg.replay.duration_unit.as_str()), (300, "minutes"));
    assert_eq!(cfg.replay.after(), 10);
    // The replay keeps recording as it did: with the video settings, as its own.
    assert!(!cfg.replay.same_as_video);
    assert_eq!(cfg.replay.video.fps, 120);
    assert_eq!((cfg.video.preset.as_str(), cfg.replay.video.preset.as_str()), ("balanced", "balanced"));
    assert_eq!(cfg.replay_video().audio.bitrate_kbps, 320);
    assert_eq!(cfg.replay.video.auto_codec, "");
    // The alert was off: off, its share ready for when it is on again.
    assert_eq!(cfg.disk_alert.recordings, DiskAlert { enabled: false, percent: 5 });
    assert_eq!(cfg.disk_alert.replays.threshold(), 0);
    assert_eq!(cfg.paths.naming.images.template, "{app} {date} {time}");
    assert_eq!(cfg.paths.naming.videos.template, "{app}-{date}");
    // The shortcuts given when free.
    assert!(cfg.hotkeys.capture_all_monitors.is_empty());
    assert_eq!(cfg.hotkeys.replay_toggle, ["Ctrl+Shift+F11"]);
    // Every card off then, the games' too.
    let cfg = read("[general]\nnotifications = false\n[replay]\nnotify = \"none\"\nafter_seconds = 0\n");
    assert!(!cfg.notifications.enabled && cfg.notifications.image_saved);
    assert!(!cfg.replay.after_enabled && cfg.replay.after_seconds == 5);
    assert_eq!(read("").notifications, Notifications::default());
}

#[test]
fn tuned_defaults_replace_only_former_defaults() {
    // Former defaults migrate to the new ones.
    let old_defaults = "schema_version = 13\n\
        [image.defaults.jpeg]\nquality = 90\n\
        [image.defaults.avif]\nquality = 80\n\
        [image.defaults.jxl]\neffort = 7\n\
        [image.region.jpeg]\nquality = 90\n\
        [video.audio]\nbitrate_kbps = 160\n\
        [replay.video.audio]\nbitrate_kbps = 160\n";
    let cfg = Config::from_toml(old_defaults).unwrap();
    assert_eq!(cfg.image.defaults.jpeg.quality, 85);
    assert_eq!(cfg.image.defaults.avif.quality, 75);
    assert_eq!(cfg.image.defaults.jxl.effort, 5);
    assert_eq!(cfg.image.region.jpeg.quality, 85);
    assert_eq!(cfg.video.audio.bitrate_kbps, 192);
    assert_eq!(cfg.replay.video.audio.bitrate_kbps, 192);

    // User-chosen values stay untouched.
    let custom = "schema_version = 13\n\
        [image.defaults.jpeg]\nquality = 95\n\
        [image.defaults.avif]\nquality = 65\n\
        [image.defaults.jxl]\neffort = 9\n\
        [image.region.jpeg]\nquality = 80\n\
        [video.audio]\nbitrate_kbps = 256\n\
        [replay.video.audio]\nbitrate_kbps = 128\n";
    let cfg = Config::from_toml(custom).unwrap();
    assert_eq!(cfg.image.defaults.jpeg.quality, 95);
    assert_eq!(cfg.image.defaults.avif.quality, 65);
    assert_eq!(cfg.image.defaults.jxl.effort, 9);
    assert_eq!(cfg.image.region.jpeg.quality, 80);
    assert_eq!(cfg.video.audio.bitrate_kbps, 256);
    assert_eq!(cfg.replay.video.audio.bitrate_kbps, 128);
}

#[test]
fn save_then_load() {
    let dir = std::env::temp_dir().join(format!("vx-cfg-{}", std::process::id()));
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    cfg.general.language = "fr".into();
    cfg.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), cfg);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn imported_profiles_always_have_a_destination() {
    for keep in [false, true] {
        for copy in [false, true] {
            let mut cfg = Config::default();
            cfg.image.fullscreen.keep_copy = keep;
            cfg.image.fullscreen.copy_to_clipboard = copy;
            let image = Config::from_toml(&cfg.to_toml().unwrap()).unwrap().image.fullscreen;
            assert_eq!((image.keep_copy, image.copy_to_clipboard), (keep, copy || !keep));
        }
    }
}
