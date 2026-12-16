// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of each page of the settings window.

use vixeeny_common::config::{Config, DiskAlert, ImageKind, Naming, TARGET_SOURCE};
use vixeeny_common::i18n::Key;
use vixeeny_encode::registry::{
    BITRATE_RANGE, DEFAULT_BITRATE, DEFAULT_MAXRATE, ParamType, PresetName, RateMode, rate_keys,
};
use vixeeny_encode::validate;

use crate::encoders::{self, param_label, param_range};
use crate::{
    Admin, Env, Invalid, Kind, Opt, Row, Value, advised, button, choice, counted, discouraged, folder, header, hinted,
    info, nested, number, opt, row, slider, toggle,
};

mod audio;
mod replay;
mod video;

use self::audio::audio;
use self::replay::backdrop_rows;
pub(crate) use self::replay::replay_view;
pub use self::replay::{REPLAY_PREFIX, replay};
pub(crate) use self::video::pixel_rate;
use self::video::video_settings;
pub use self::video::{main_screen, recording};

/// `off`, `size:<MB>` or `duration:<minutes>` → (kind, amount).
fn split_parts(mode: &str) -> (&str, i64) {
    match mode.split_once(':') {
        Some((kind @ ("size" | "duration"), n)) => (kind, n.parse().unwrap_or(0)),
        _ => ("off", 0),
    }
}

fn split_join(kind: &str, amount: i64) -> String {
    match kind {
        "size" | "duration" => format!("{kind}:{}", amount.max(1)),
        _ => "off".into(),
    }
}

/// Keeps the amount of the split's kind in its own field.
fn remember_split(split: &mut vixeeny_common::config::Split) {
    match split_parts(&split.mode) {
        ("size", n) if n > 0 => split.size_mb = u32::try_from(n).unwrap_or(u32::MAX),
        ("duration", n) if n > 0 => split.minutes = u32::try_from(n).unwrap_or(u32::MAX),
        _ => {}
    }
}

fn hdr_on(setting: &str) -> bool {
    matches!(setting, "keep_hdr" | "hdr")
}

pub fn general(env: &Env) -> Vec<Row> {
    let t = |k| env.t(k);
    // `auto` with the language it stands for.
    let system = match env.auto_lang {
        vixeeny_common::i18n::Lang::Fr => "Français",
        vixeeny_common::i18n::Lang::En => "English",
    };
    let mut rows = vec![
        choice(
            "language",
            t(Key::SetLanguage),
            vec![
                opt("auto", format!("{} ({system})", t(Key::SetLangAuto))),
                opt("fr", "Français"),
                opt("en", "English"),
            ],
            |c| c.general.language.clone(),
            |c, v| c.general.language = v,
        ),
        choice(
            "theme",
            t(Key::SetTheme),
            vec![
                opt("system", t(Key::SetThemeSystem)),
                opt("light", t(Key::SetThemeLight)),
                opt("dark", t(Key::SetThemeDark)),
            ],
            |c| c.general.theme.clone(),
            |c, v| c.general.theme = v,
        ),
        toggle("autostart", t(Key::SetAutostart), |c| c.general.autostart, |c, v| c.general.autostart = v),
    ];
    if let Some(admin) = admin(env) {
        rows.push(admin);
    }
    rows
}

/// The administrator's rights: the same button, disabled once granted.
fn admin(env: &Env) -> Option<Row> {
    let t = |k| env.t(k);
    let row = match env.admin {
        Admin::Hidden => return None,
        Admin::Granted => crate::greyed(button("admin", t(Key::SetAdmin), t(Key::SetAdminGranted))),
        Admin::Missing { .. } => button("admin", t(Key::SetAdmin), t(Key::SetAdminGrant)),
    };
    Some(hinted(row, t(Key::SetAdminHint)))
}

/// How the files of one kind are named. `get` and `naming` reach the settings of that kind.
fn naming_rows(
    env: &Env,
    kind: &str,
    get: fn(&Config) -> &Naming,
    naming: fn(&mut Config) -> &mut Naming,
    extension: String,
) -> [Row; 1] {
    let mut template = row(
        format!("template:{kind}"),
        env.t(Key::SetTemplate),
        Kind::Text,
        Box::new(move |c| Value::Text(get(c).template.clone())),
        Box::new(move |c, v| match v {
            Value::Text(v) => {
                // The template cannot be emptied.
                if !v.trim().is_empty() {
                    naming(c).template = v;
                }
                Ok(())
            }
            _ => Err(Invalid),
        }),
    );
    template.suffix = extension;
    [template]
}

/// The side strip and the recording widget.
pub fn overlay(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let mut rows = vec![
        header("h_side", String::new()),
        Row {
            preview: "preview_side".into(),
            ..toggle("overlay_enabled", t(Key::GrpSideBar), |c| c.overlay.enabled, |c, v| c.overlay.enabled = v)
        },
    ];
    if config.overlay.enabled {
        rows.push(crate::picked(
            crate::Picker::Edge,
            choice(
                "overlay_edge",
                t(Key::SetOverlayEdge),
                vec![
                    opt("left", t(Key::SetEdgeLeft)),
                    opt("right", t(Key::SetEdgeRight)),
                    opt("top", t(Key::SetEdgeTop)),
                    opt("bottom", t(Key::SetEdgeBottom)),
                ],
                |c| c.overlay.edge.clone(),
                |c, v| c.overlay.edge = v,
            ),
        ));
    }
    rows.push(header("h_widget", String::new()));
    rows.push(Row {
        preview: "preview_widget".into(),
        ..toggle("widget", t(Key::GrpWidget), |c| c.recording_widget.enabled, |c, v| c.recording_widget.enabled = v)
    });
    if config.recording_widget.enabled {
        rows.push(choice(
            "widget_display",
            t(Key::SetWidgetDisplay),
            vec![
                opt("always", t(Key::OptDisplayAlways)),
                opt("fade", t(Key::OptDisplayFade)),
                opt("alerts", t(Key::OptDisplayAlerts)),
            ],
            |c| c.recording_widget.display.clone(),
            |c, v| c.recording_widget.display = v,
        ));
        rows.push(crate::picked(
            crate::Picker::Corner,
            choice(
                "widget_corner",
                t(Key::SetWidgetCorner),
                vec![
                    opt("top_left", t(Key::SetCornerTl)),
                    opt("top_center", t(Key::SetCornerTc)),
                    opt("top_right", t(Key::SetCornerTr)),
                    opt("bottom_left", t(Key::SetCornerBl)),
                    opt("bottom_center", t(Key::SetCornerBc)),
                    opt("bottom_right", t(Key::SetCornerBr)),
                    opt("custom", t(Key::SetCornerCustom)),
                ],
                |c| widget_place(&c.recording_widget),
                set_widget_place,
            ),
        ));
    }
    rows
}

/// The widget's place as the picker reads it: a preset, or `custom:<x>:<y>` in thousandths of the room across and down.
fn widget_place(widget: &vixeeny_common::config::RecordingWidget) -> String {
    if widget.corner == "custom" {
        let thousandths = |f: f32| (f.clamp(0.0, 1.0) * 1000.0).round() as u32;
        format!("custom:{}:{}", thousandths(widget.custom.0), thousandths(widget.custom.1))
    } else {
        widget.corner.clone()
    }
}

/// A preset, `custom` (the place kept), or `custom:<x>:<y>` (a place clicked in the picker).
fn set_widget_place(c: &mut Config, value: String) {
    let widget = &mut c.recording_widget;
    let mut parts = value.split(':');
    let corner = parts.next().unwrap_or_default().to_owned();
    if corner == "custom" {
        let mut part = || parts.next().and_then(|p| p.parse::<u32>().ok()).map(|n| n.min(1000) as f32 / 1000.0);
        if let (Some(x), Some(y)) = (part(), part()) {
            widget.custom = (x, y);
        }
    }
    widget.corner = corner;
}

/// The alert when the free space of the disk the files go to runs low: a switch, then the share under which it warns.
/// `get` and `alert` reach the alert of the recordings or of the replay.
fn disk_alert_rows(
    env: &Env,
    kind: &str,
    get: fn(&Config) -> &DiskAlert,
    alert: fn(&mut Config) -> &mut DiskAlert,
    on: bool,
) -> Vec<Row> {
    let mut rows = vec![toggle(
        &format!("disk_alert:{kind}"),
        env.t(Key::SetDiskAlert),
        move |c| get(c).enabled,
        move |c, v| alert(c).enabled = v,
    )];
    if on {
        rows.push(nested(counted(
            number(
                &format!("disk_alert_percent:{kind}"),
                env.t(Key::SetDiskAlertPercent),
                (1, 99, 1),
                move |c| i64::from(get(c).percent.clamp(1, 99)),
                move |c, v| alert(c).percent = v as u8,
            ),
            "%",
        )));
    }
    rows
}

/// A folder row, with a warning sign when the folder cannot be reached (a drive unplugged, a file in its place): the
/// files then go to the default folder.
fn folder_row(env: &Env, row: Row, setting: &str) -> Row {
    if vixeeny_common::paths::reachable_dir(setting) {
        row
    } else {
        crate::warned(row, env.t(Key::SetFolderUnreachable))
    }
}

/// Screenshots: where they go, their format, what they show.
pub fn image(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let mut rows = vec![
        header("h_location", t(Key::GrpFile)),
        folder_row(
            env,
            folder("dir_images", t(Key::SetFolder), |c| c.paths.images.clone(), |c, v| c.paths.images = v),
            &config.paths.images,
        ),
        toggle(
            "sub_images",
            t(Key::SetSubfolder),
            |c| c.paths.per_app_subfolder.images,
            |c, v| c.paths.per_app_subfolder.images = v,
        ),
    ];
    rows.extend(naming_rows(
        env,
        "images",
        |c| &c.paths.naming.images,
        |c| &mut c.paths.naming.images,
        image_extension(&config.image.defaults.format).into(),
    ));
    let mut common = config.clone();
    common.image.region = config.image.defaults.clone();
    rows.extend(image_encoding(env, &common).into_iter().map(|mut row| {
        row.id = format!("image:defaults:{}", row.id);
        let (get, set) = (row.get, row.set);
        row.get = Box::new(move |c| {
            let mut view = c.clone();
            view.image.region = c.image.defaults.clone();
            get(&view)
        });
        row.set = Box::new(move |c, value| {
            let mut view = c.clone();
            view.image.region = c.image.defaults.clone();
            set(&mut view, value)?;
            c.image.defaults = view.image.region;
            Ok(())
        });
        row
    }));
    for kind in ImageKind::ALL {
        let title = match kind {
            ImageKind::Region => Key::GrpCaptureRegion,
            ImageKind::Window => Key::GrpWindowCapture,
            ImageKind::Fullscreen => Key::GrpCaptureFullscreen,
            ImageKind::AllMonitors => Key::GrpCaptureAllMonitors,
            ImageKind::Scrolling => Key::GrpCaptureScrolling,
        };
        rows.push(header(&format!("h_image:{}", kind.name()), t(title)));
        let view = image_view(config, kind);
        let mut profile = vec![
            toggle(
                "clipboard",
                t(Key::SetCopyClipboard),
                |c| c.image.region.copy_to_clipboard,
                |c, v| {
                    c.image.region.copy_to_clipboard = v;
                    c.image.region.keep_copy |= !v;
                },
            ),
            toggle(
                "keep_copy",
                t(Key::SetKeepCopy),
                |c| c.image.region.keep_copy,
                |c, v| {
                    c.image.region.keep_copy = v;
                    c.image.region.copy_to_clipboard |= !v;
                },
            ),
            toggle(
                "image_cursor",
                t(Key::SetShowCursor),
                |c| c.image.region.show_cursor,
                |c, v| c.image.region.show_cursor = v,
            ),
            choice(
                "delay",
                t(Key::SetCaptureDelay),
                ["0", "3", "5", "10"]
                    .into_iter()
                    .map(|n| match n {
                        "0" => opt(n, t(Key::OptNoDelay)),
                        _ => opt(n, t(Key::OptDelaySeconds).replace("{n}", n)),
                    })
                    .collect(),
                |c| c.image.region.delay_seconds.to_string(),
                |c, v| c.image.region.delay_seconds = v.parse().unwrap_or(0),
            ),
        ];
        // A window's picture or a scrolled page has none of them.
        if matches!(kind, ImageKind::Region | ImageKind::Fullscreen | ImageKind::AllMonitors) {
            profile.push(toggle(
                "image_own_windows",
                t(Key::SetShowOwnWindows),
                |c| c.image.region.show_own_windows,
                |c, v| c.image.region.show_own_windows = v,
            ));
        }
        if kind == ImageKind::Window {
            profile.extend(backdrop_rows(env, &view).into_iter().filter(|r| !matches!(r.kind, Kind::Header)));
        }
        profile.push(toggle(
            "custom_name",
            t(Key::SetCustomName),
            |c| c.image.region.custom_name,
            |c, v| c.image.region.custom_name = v,
        ));
        if config.image.get(kind).custom_name {
            let mut name = row(
                "template",
                t(Key::SetTemplate),
                Kind::Text,
                Box::new(|c| Value::Text(c.image.region.template.clone())),
                Box::new(|c, v| match v {
                    Value::Text(t) if !t.trim().is_empty() => {
                        c.image.region.template = t;
                        Ok(())
                    }
                    _ => Err(Invalid),
                }),
            );
            name.suffix = image_extension(&config.image.effective(kind).format).into();
            profile.push(nested(name));
        }
        profile.push(toggle(
            "custom_encoding",
            t(Key::SetCustomEncoding),
            |c| c.image.region.custom_encoding,
            |c, v| c.image.region.custom_encoding = v,
        ));
        if config.image.get(kind).custom_encoding {
            profile.extend(image_encoding(env, &view).into_iter().map(nested));
        }
        rows.extend(profile.into_iter().map(move |mut row| {
            if !matches!(row.kind, Kind::Expander) {
                row.id = format!("image:{}:{}", kind.name(), row.id);
            }
            let (get, set) = (row.get, row.set);
            row.get = Box::new(move |c| get(&image_view(c, kind)));
            row.set = Box::new(move |c, value| {
                let mut view = image_view(c, kind);
                set(&mut view, value)?;
                *c.image.get_mut(kind) = view.image.region;
                Ok(())
            });
            row
        }));
    }
    rows
}

pub(crate) fn image_view(config: &Config, kind: ImageKind) -> Config {
    let mut view = config.clone();
    view.image.region = config.image.get(kind).clone();
    view
}

pub(crate) fn image_extension(format: &str) -> &'static str {
    match format {
        "jpeg" | "jpg" => ".jpg",
        "webp" => ".webp",
        "avif" => ".avif",
        "jxl" => ".jxl",
        _ => ".png",
    }
}

fn video_extension(container: &str) -> String {
    match container {
        "mkv" => ".mkv",
        "webm" => ".webm",
        _ => ".mp4",
    }
    .into()
}

/// Encoding options for one capture kind, using its profile in the region slot.
fn image_encoding(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let mut rows = vec![choice(
        "image_format",
        t(Key::SetImageFormat),
        vec![
            opt("png", "PNG"),
            advised("jpeg", "JPEG"),
            crate::separator(),
            opt("webp", "WebP"),
            opt("avif", "AVIF"),
            opt("jxl", "JPEG XL"),
        ],
        |c| c.image.region.format.clone(),
        |c, v| c.image.region.format = v,
    )];
    // The options of the chosen format's encoder.
    match config.image.region.format.as_str() {
        "png" => {
            rows.push(choice(
                "png_compression",
                t(Key::SetPngCompression),
                vec![
                    opt("fast", t(Key::OptPngFast)),
                    opt("default", t(Key::OptPngDefault)),
                    opt("high", t(Key::OptPngHigh)),
                ],
                |c| c.image.region.png.compression.clone(),
                |c, v| c.image.region.png.compression = v,
            ));
            rows.push(choice(
                "png_optimize",
                t(Key::SetPngOptimize),
                vec![
                    opt("0", t(Key::OptOff)),
                    opt("2", t(Key::OptPngFast)),
                    opt("4", t(Key::OptPngDefault)),
                    opt("6", t(Key::OptPngHigh)),
                ],
                |c| {
                    match c.image.region.png.optimize {
                        0 => "0",
                        1..=2 => "2",
                        3..=4 => "4",
                        _ => "6",
                    }
                    .to_owned()
                },
                |c, v| c.image.region.png.optimize = v.parse().unwrap_or(0),
            ));
        }
        "jpeg" => {
            rows.push(slider(
                "jpeg_quality",
                t(Key::SetQuality),
                (1, 100, 1),
                |c| i64::from(c.image.region.jpeg.quality),
                |c, v| c.image.region.jpeg.quality = v as u8,
            ));
        }
        "webp" => {
            rows.push(toggle(
                "webp_lossless",
                t(Key::SetLossless),
                |c| c.image.region.webp.lossless,
                |c, v| c.image.region.webp.lossless = v,
            ));
            if !config.image.region.webp.lossless {
                rows.push(slider(
                    "webp_quality",
                    t(Key::SetQuality),
                    (0, 100, 1),
                    |c| i64::from(c.image.region.webp.quality),
                    |c, v| c.image.region.webp.quality = v as u8,
                ));
            }
            rows.push(slider(
                "webp_effort",
                t(Key::SetEffort),
                (0, 6, 1),
                |c| i64::from(c.image.region.webp.effort),
                |c, v| c.image.region.webp.effort = v as u8,
            ));
        }
        "avif" => {
            rows.push(slider(
                "avif_quality",
                t(Key::SetQuality),
                (0, 100, 1),
                |c| i64::from(c.image.region.avif.quality),
                |c, v| c.image.region.avif.quality = v as u8,
            ));
            rows.push(choice(
                "avif_depth",
                t(Key::SetAvifDepth),
                vec![opt("8", "8 bits"), opt("10", "10 bits")],
                |c| c.image.region.avif.depth.to_string(),
                |c, v| c.image.region.avif.depth = v.parse().unwrap_or(10),
            ));
            rows.push(slider(
                "avif_speed",
                t(Key::SetAvifSpeed),
                (0, i64::from(vixeeny_common::config::AVIF_MAX_SPEED), 1),
                |c| i64::from(c.image.region.avif.speed.min(vixeeny_common::config::AVIF_MAX_SPEED)),
                |c, v| c.image.region.avif.speed = v as u8,
            ));
        }
        "jxl" => {
            rows.push(toggle(
                "jxl_lossless",
                t(Key::SetLossless),
                |c| c.image.region.jxl.lossless,
                |c, v| c.image.region.jxl.lossless = v,
            ));
            if !config.image.region.jxl.lossless {
                rows.push(slider(
                    "jxl_quality",
                    t(Key::SetQuality),
                    (1, 100, 1),
                    |c| i64::from(c.image.region.jxl.quality),
                    |c, v| c.image.region.jxl.quality = v as u8,
                ));
            }
            rows.push(slider(
                "jxl_effort",
                t(Key::SetEffort),
                (1, 9, 1),
                |c| i64::from(c.image.region.jxl.effort),
                |c, v| c.image.region.jxl.effort = v as u8,
            ));
        }
        _ => {}
    }
    let percent = |n: &str| t(Key::OptScalePercent).replace("{percent}", n);
    rows.push(choice(
        "image_scale",
        t(Key::SetImageScale),
        vec![
            advised("100", t(Key::OptScaleFull)),
            opt("75", percent("75")),
            opt("50", percent("50")),
            opt("25", percent("25")),
        ],
        // A size written by hand in the file shows as the nearest one offered.
        |c| {
            match c.image.region.scale {
                88.. => "100",
                63..=87 => "75",
                38..=62 => "50",
                _ => "25",
            }
            .to_owned()
        },
        |c, v| c.image.region.scale = v.parse().unwrap_or(100),
    ));
    // Only when Windows shows HDR: there is nothing to keep otherwise.
    if env.display.hdr {
        let hdr = toggle(
            "image_hdr",
            t(Key::SetHdrEnable),
            |c| hdr_on(&c.image.region.hdr),
            |c, v| c.image.region.hdr = if v { "keep_hdr" } else { "tonemap_sdr" }.into(),
        );
        // WebP has no HDR: its pictures are always converted.
        rows.push(if config.image.region.format == "webp" { crate::greyed(hdr) } else { hdr });
    }
    rows
}

/// The settings of the updates page (the state of the update is drawn by the page). One switch: checking and installing
/// go together (a check every 12 hours, the download in the background, the installation at the next start).
pub fn updates(env: &Env, _config: &Config) -> Vec<Row> {
    vec![
        toggle(
            "auto_update",
            env.t(Key::SetAutoUpdate),
            |c| c.general.check_updates && c.general.auto_update,
            |c, v| {
                c.general.check_updates = v;
                c.general.auto_update = v;
            },
        ),
        toggle("whats_new", env.t(Key::SetWhatsNew), |c| c.general.whats_new, |c, v| c.general.whats_new = v),
    ]
}

/// Which notifications are shown: a switch for them all, then one per kind, by what they are about. Off, the kinds keep
/// their setting.
pub fn notifications(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let mut rows = vec![toggle(
        "notifications",
        t(Key::SetNotifications),
        |c| c.notifications.enabled,
        |c, v| c.notifications.enabled = v,
    )];
    if !config.notifications.enabled {
        return rows;
    }
    // Each kind of card shows a sample of itself (`preview_notify_<kind>`).
    let sampled = |row: Row| Row { preview: format!("preview_{}", row.id), ..row };
    rows.push(crate::picked(
        crate::Picker::Corner,
        choice(
            "notify_place",
            t(Key::SetWidgetCorner),
            vec![
                opt("top_left", t(Key::SetCornerTl)),
                opt("top_center", t(Key::SetCornerTc)),
                opt("top_right", t(Key::SetCornerTr)),
                opt("bottom_left", t(Key::SetCornerBl)),
                opt("bottom_center", t(Key::SetCornerBc)),
                opt("bottom_right", t(Key::SetCornerBr)),
            ],
            |c| c.notifications.place.clone(),
            |c, v| c.notifications.place = v,
        ),
    ));
    rows.push(Row {
        detail: t(Key::SetNotifyDurationDetail),
        unit: t(Key::UnitSeconds),
        ..slider(
            "notify_duration",
            t(Key::SetNotifyDuration),
            (1, 10, 1),
            |c| i64::from(c.notifications.duration_secs.clamp(1, 10)),
            |c, v| c.notifications.duration_secs = v.clamp(1, 10) as u8,
        )
    });
    rows.extend([
        header("h_notify_captures", t(Key::GrpNotifyCaptures)),
        sampled(toggle(
            "notify_image",
            t(Key::SetNotifyImage),
            |c| c.notifications.image_saved,
            |c, v| c.notifications.image_saved = v,
        )),
        sampled(toggle(
            "notify_text",
            t(Key::SetNotifyText),
            |c| c.notifications.text_copied,
            |c, v| c.notifications.text_copied = v,
        )),
        header("h_notify_videos", t(Key::GrpNotifyVideos)),
        sampled(toggle(
            "notify_recording",
            t(Key::SetNotifyRecording),
            |c| c.notifications.recording_saved,
            |c, v| c.notifications.recording_saved = v,
        )),
        sampled(toggle(
            "notify_replay",
            t(Key::SetNotifyReplay),
            |c| c.notifications.replay_saved,
            |c, v| c.notifications.replay_saved = v,
        )),
        sampled(choice(
            "notify_game",
            t(Key::SetReplayNotify),
            vec![
                opt("both", t(Key::OptNotifyBoth)),
                opt("on", t(Key::OptNotifyOn)),
                opt("none", t(Key::OptNotifyNone)),
            ],
            |c| c.notifications.game_start.clone(),
            |c, v| c.notifications.game_start = v,
        )),
        header("h_notify_vixeeny", "Vixeeny".to_owned()),
        sampled(toggle(
            "notify_failures",
            t(Key::SetNotifyFailures),
            |c| c.notifications.failures,
            |c, v| c.notifications.failures = v,
        )),
        sampled(toggle(
            "notify_updates",
            t(Key::SetNotifyUpdates),
            |c| c.notifications.updates,
            |c, v| c.notifications.updates = v,
        )),
    ]);
    rows
}
