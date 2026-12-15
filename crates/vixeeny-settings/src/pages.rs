// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of each page of the settings window.

use vixeeny_common::config::{Config, DiskAlert, ImageKind, Naming, TARGET_SOURCE};
use vixeeny_common::i18n::Key;
use vixeeny_encode::registry::{
    BITRATE_RANGE, DEFAULT_BITRATE, DEFAULT_MAXRATE, ParamType, PresetName, RateMode, rate_keys,
};
use vixeeny_encode::{replay, validate};

use crate::encoders::{self, param_label, param_range};
use crate::{
    Admin, Env, Invalid, Kind, Opt, Row, Value, advised, button, choice, counted, discouraged, folder, header, hinted,
    info, nested, number, opt, row, slider, toggle,
};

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
                |c, v| c.image.region.copy_to_clipboard = v,
            ),
            toggle("keep_copy", t(Key::SetKeepCopy), |c| c.image.region.keep_copy, |c, v| c.image.region.keep_copy = v),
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

/// The registry parameters of the encoder in use, as editable rows (the `custom` preset). A custom option, stored as
/// text under `key` in the profile's `params`.
fn param_row(id: String, label: String, kind: Kind, key: String, default: String) -> Row {
    let read = key.clone();
    let numeric = matches!(kind, Kind::Number { .. } | Kind::Slider { .. });
    let toggle = matches!(kind, Kind::Toggle);
    row(
        id,
        label,
        kind,
        Box::new(move |c| {
            let v = c.video.params.get(&read).unwrap_or(&default);
            if numeric {
                Value::Int(v.parse::<f64>().map_or(0, |n| n as i64))
            } else if toggle {
                Value::Bool(matches!(v.as_str(), "1" | "true"))
            } else {
                Value::Text(v.clone())
            }
        }),
        Box::new(move |c, v| {
            let v = match v {
                Value::Int(n) => n.to_string(),
                Value::Bool(b) => u8::from(b).to_string(),
                Value::Text(t) => t,
            };
            c.video.params.insert(key.clone(), v);
            Ok(())
        }),
    )
}

fn number_of(row: &Row, config: &Config) -> i64 {
    if let Value::Int(n) = row.value(config) { n } else { 0 }
}

/// The options of the encoder set by hand: the rate control (only the fields of the chosen mode) and the speed /
/// quality preset, then the encoder's other parameters (the expert ones).
fn custom_rows(env: &Env, config: &Config, encoder: &str) -> (Vec<Row>, Vec<Row>) {
    let Some(spec) = encoders::spec(encoder) else {
        return (Vec::new(), Vec::new());
    };
    let lang = env.lang;
    let rc = &spec.rate_control;
    let mode = spec.rate_mode(&config.video.params);
    let mut rows = Vec::new();
    // The speed that keeps up with these settings (resolution × frame rate). What the GPU's encoder has, when its
    // driver says: only that is offered.
    let tools = env.probe.as_ref().and_then(|p| p.tools(&spec.id));
    let speed = spec.speed_for(pixel_rate(env, config), tools);
    let modes: Vec<Opt> = spec.rate_modes().map(|m| opt(m.name(), encoders::rate_mode_label(m, spec))).collect();
    if modes.len() > 1 {
        rows.push(param_row(
            format!("p:{}", rate_keys::MODE),
            param_label(rate_keys::MODE, lang),
            Kind::Choice(modes),
            rate_keys::MODE.into(),
            RateMode::Quality.name().into(),
        ));
    }
    let scale = match mode {
        RateMode::Quality => Some((rate_keys::QUALITY, &rc.quality)),
        RateMode::Vbr | RateMode::Cbr => None,
    };
    if let Some((key, q)) = scale {
        let label = if lang == vixeeny_common::i18n::Lang::Fr { "Qualité" } else { "Quality" };
        let mut quality = param_row(
            format!("p:{key}"),
            label.into(),
            Kind::Slider { min: q.min, max: q.max, step: 1 },
            key.into(),
            q.default.to_string(),
        );
        quality.mark = Some(q.default);
        rows.push(quality);
    } else {
        let (min, max) = BITRATE_RANGE;
        let mut rate = |key: &str, default: i64| {
            rows.push(counted(
                param_row(
                    format!("p:{key}"),
                    param_label(key, lang),
                    Kind::Number { min, max, step: 500 },
                    key.into(),
                    default.to_string(),
                ),
                "kbit/s",
            ));
        };
        rate(rate_keys::BITRATE, DEFAULT_BITRATE);
        if rc.uses(mode, "{maxrate}") {
            rate(rate_keys::MAXRATE, DEFAULT_MAXRATE);
            // Never under the bitrate, as it is encoded.
            if let [.., bitrate, maxrate] = rows.as_mut_slice() {
                let own = std::mem::replace(&mut maxrate.get, Box::new(|_| Value::Int(0)));
                let floor = number_of(bitrate, config);
                maxrate.get = Box::new(move |c| match own(c) {
                    Value::Int(n) => Value::Int(n.max(floor)),
                    other => other,
                });
            }
        }
    }
    let mut expert = Vec::new();
    for param in &spec.params {
        let lacks = tools.is_some_and(|t| match param.key.as_str() {
            "lookahead" | "preanalysis" => !t.lookahead,
            "temporal-aq" => !t.temporal_aq,
            "bframes" => t.max_bframes == 0,
            _ => false,
        });
        if lacks {
            continue;
        }
        let (min, max, step) = param_range(param.min, param.max);
        let (label, kind) = match param.kind {
            ParamType::Enum => (
                param_label(&param.key, lang),
                Kind::Choice(
                    param
                        .values
                        .iter()
                        // No more B-frames than the encoder takes.
                        .filter(|v| {
                            param.key != "bframes"
                                || v.parse::<u32>().ok().zip(tools).is_none_or(|(n, t)| n <= t.max_bframes)
                        })
                        .map(|v| {
                            let label = encoders::value_label(&param.key, v, lang);
                            if speed.as_ref().is_some_and(|(k, r)| *k == param.key && r == v) {
                                advised(v, label)
                            } else if param.key == "tune" && matches!(v.as_str(), "psnr" | "ssim") {
                                // Tunes for measurements: they turn the psychovisual tools off.
                                discouraged(v, label)
                            } else {
                                opt(v, label)
                            }
                        })
                        .collect(),
                ),
            ),
            ParamType::Bool => (param_label(&param.key, lang), Kind::Toggle),
            // A numbered preset reads better on a slider (its "i" says what its ends mean).
            ParamType::Int if param.key == "preset" => (param_label(&param.key, lang), Kind::Slider { min, max, step }),
            ParamType::Int => (param_label(&param.key, lang), Kind::Number { min, max, step }),
            ParamType::Float => (param_label(&param.key, lang), Kind::Slider { min, max, step }),
            ParamType::String => (param_label(&param.key, lang), Kind::Text),
        };
        let slides = matches!(kind, Kind::Slider { .. });
        let mut row = param_row(format!("p:{}", param.key), label, kind, param.key.clone(), param.default.to_ffmpeg());
        if slides {
            // The speed that keeps up, else the encoder's own default.
            let advised = speed
                .as_ref()
                .filter(|(k, _)| *k == param.key)
                .map_or_else(|| param.default.to_ffmpeg(), |(_, v)| v.clone());
            row.mark = advised.parse::<f64>().ok().map(|n| n.round() as i64);
        }
        match (param.key.as_str(), param.kind) {
            ("preset", ParamType::Int) => {
                row = hinted(row, encoders::numbered_preset_ends(min, max, lang));
            }
            ("keyint", _) => {
                row = counted(row, env.t(Key::UnitFrames));
                row.zero = "Auto".into();
            }
            ("lookahead", ParamType::Int) => row = counted(row, env.t(Key::UnitFrames)),
            _ => {}
        }
        // The speed / quality trade-off is the one everybody may want to change.
        if matches!(param.key.as_str(), "preset" | "quality" | "deadline") {
            rows.push(row);
        } else {
            expert.push(row);
        }
    }
    (rows, expert)
}

/// The recording, in the order of OBS: the folder, the picture, the encoder, the file, then the encoder's own options
/// when they are set by hand. The recordings' page: the video settings, then the sound ones.
pub fn recording(env: &Env, config: &Config) -> Vec<Row> {
    let mut rows = video(env, config);
    rows.extend(audio(env, config));
    rows
}

fn video(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let mut rows = vec![
        header("h_location", t(Key::GrpLocation)),
        folder_row(
            env,
            folder("dir_videos", t(Key::SetFolder), |c| c.paths.videos.clone(), |c, v| c.paths.videos = v),
            &config.paths.videos,
        ),
        toggle(
            "sub_videos",
            t(Key::SetSubfolder),
            |c| c.paths.per_app_subfolder.videos,
            |c, v| c.paths.per_app_subfolder.videos = v,
        ),
    ];
    rows.extend(naming_rows(
        env,
        "videos",
        |c| &c.paths.naming.videos,
        |c| &mut c.paths.naming.videos,
        video_extension(&config.video.container),
    ));
    rows.extend(video_settings(env, config, false));
    // The widget's warning sign. Shown by the recording widget: nothing to set without it.
    if config.recording_widget.enabled {
        rows.extend(disk_alert_rows(
            env,
            "videos",
            |c| &c.disk_alert.recordings,
            |c| &mut c.disk_alert.recordings,
            config.disk_alert.recordings.enabled,
        ));
    }
    rows
}

/// The picture, the encoder and the file of the videos (`config.video`). The replay's are these rows over its own
/// settings (see [`replay_video_rows`]), without the cut into parts: a replay is short.
fn video_settings(env: &Env, config: &Config, replay: bool) -> Vec<Row> {
    let t = |k| env.t(k);
    let profile = &config.video;
    // The profile advised, and those the list names (any other is the custom one).
    let advised_preset = if replay { "performance" } else { DEFAULT_PRESET };
    let named = |preset: &str| matches!(preset, "quality" | "balanced" | "performance" | "small");
    // No hardware encoder on this computer: the software ones are used whatever the setting.
    let no_hardware = !encoders::hardware_possible(env);
    let hardware = encoders::uses_hardware(env, profile);
    let list = encoders::choices(env, hardware);
    let current = encoders::resolved(env, profile).map(|e| e.id.clone());
    let mut rows = Vec::new();

    // ---- the picture
    rows.push(header("h_video", t(Key::GrpPicture)));
    let screen = main_screen(env);
    let ratio = ratio_name(screen);
    // A screen that is not 16:9 (ultrawide, 16:10...) can be recorded as 16:9.
    if ratio != "16:9" || profile.aspect != "source" {
        let aspect = choice(
            "aspect",
            t(Key::SetAspect),
            vec![
                opt("source", t(Key::OptAspectScreen).replace("{ratio}", &ratio)),
                opt("16:9", t(Key::OptAspectCrop).replace("{ratio}", "16:9")),
            ]
            .into_iter()
            // Another ratio, written in the settings file.
            .chain(
                (profile.aspect != "16:9" && validate::aspect(&profile.aspect).is_some())
                    .then(|| opt(&profile.aspect, t(Key::OptAspectCrop).replace("{ratio}", &profile.aspect))),
            )
            .collect(),
            |c| {
                let own = &c.video.aspect;
                if validate::aspect(own).is_some() { own.clone() } else { "source".to_owned() }
            },
            |c, v| c.video.aspect = v,
        );
        rows.push(aspect);
    }
    let (_, _, cw, ch) = validate::center_crop(screen, validate::aspect(&profile.aspect));
    // The screen's size first, then only smaller ones: a height the screen does not reach (a setting from a larger
    // screen) records at the screen's size, and shows as it.
    let mut sizes = vec![opt("source", size_name((cw, ch)))];
    for height in [2160u32, 1440, 1080, 720, 480] {
        if height < ch {
            let value = format!("{height}p");
            let size = validate::output_size(&value, (cw, ch)).unwrap_or((cw, ch));
            sizes.push(opt(&value, size_name(size)));
        }
    }
    rows.push(choice(
        "resolution",
        t(Key::SetResolution),
        sizes,
        move |c| {
            let value = c.video.resolution.clone();
            match value.strip_suffix('p').and_then(|h| h.parse::<u32>().ok()) {
                Some(h) if h >= ch => "source".to_owned(),
                _ => value,
            }
        },
        |c, v| c.video.resolution = v,
    ));
    // Above 60 fps only what a monitor shows; the recording uses the one shown (`validate::recording_fps`).
    let max_refresh = env.display.max_refresh;
    rows.push(choice(
        "fps",
        t(Key::SetFps),
        validate::offered_fps(max_refresh).iter().map(|f| opt(&f.to_string(), format!("{f} fps"))).collect(),
        move |c| validate::recording_fps(c.video.fps, max_refresh).to_string(),
        |c, v| c.video.fps = v.parse().unwrap_or(60),
    ));
    rows.push(toggle("video_cursor", t(Key::SetShowCursor), |c| c.video.show_cursor, |c, v| c.video.show_cursor = v));
    rows.push(toggle(
        "video_own_windows",
        t(Key::SetShowOwnWindows),
        |c| c.video.show_own_windows,
        |c, v| c.video.show_own_windows = v,
    ));

    // ---- the encoder
    rows.push(header("h_encoder", t(Key::GrpEncoding)));
    let mut kinds = vec![opt("software", t(Key::SetKindSoftware))];
    if !no_hardware {
        kinds.insert(0, opt("hardware", t(Key::SetKindHardware)));
    }
    // What the encoder changes from, and what `auto` stands for in each kind: each encoder has its own options.
    let before = current.clone();
    let best_hardware = encoders::best(env, true, &profile.auto_codec).map(|e| e.id.clone());
    let best_software = encoders::best(env, false, &profile.auto_codec).map(|e| e.id.clone());
    let kind = choice(
        "encoder_kind",
        t(Key::SetEncoderKind),
        kinds,
        move |c| {
            if no_hardware { "software".to_owned() } else { c.video.encoder_kind.clone() }
        },
        move |c, v| {
            let profile = &mut c.video;
            if profile.encoder_kind == v {
                return;
            }
            // The encoder of the kind left waits for it; the new kind finds its own again, else its best one (`auto`,
            // resolved when it is read).
            let left = std::mem::replace(&mut profile.encoder_kind, v);
            let mine = profile.encoder_by_kind.remove(&profile.encoder_kind).unwrap_or_else(|| "auto".into());
            let theirs = std::mem::replace(&mut profile.encoder, mine);
            profile.encoder_by_kind.insert(left, theirs);
            let best = if profile.encoder_kind == "software" { &best_software } else { &best_hardware };
            let now = if profile.encoder == "auto" { best.clone() } else { Some(profile.encoder.clone()) };
            switch_params(c, before.as_deref(), now.as_deref(), advised_preset);
        },
    );
    // The replay always records on the graphics card (see `Config::replay_video`).
    if !replay {
        // While the hardware encoders are looked for, the options set by hand would change without the encoder they go
        // with.
        let looking = env.detecting && env.probe.is_none();
        rows.push(if no_hardware {
            crate::greyed(crate::warned(kind, t(Key::SetNoHardware)))
        } else if looking {
            crate::greyed(kind)
        } else {
            kind
        });
    }
    let recommended = encoders::best(env, hardware, &profile.auto_codec).map(|e| e.id.clone());
    // One section per maker when there are several chips (a graphics card and the processor's).
    let makers = list.iter().map(|e| e.vendor).collect::<std::collections::BTreeSet<_>>();
    let mut options: Vec<Opt> = Vec::new();
    for e in &list {
        if makers.len() > 1 && !options.iter().any(|o| o.heading && o.label == e.vendor) {
            options.push(crate::heading(e.vendor));
        }
        options.push(if recommended.as_deref() == Some(e.id.as_str()) {
            advised(&e.id, e.name.as_str())
        } else {
            opt(&e.id, e.name.as_str())
        });
    }
    let shown = current.clone();
    let resolved = current.clone();
    let listed: Vec<String> = list.iter().map(|e| e.id.clone()).collect();
    if list.is_empty() {
        // Nothing to choose from yet: the hardware encoders are being looked for.
        rows.push(info("encoder", t(Key::SetEncoder), t(Key::SetDetecting)));
    } else {
        rows.push(row(
            "encoder",
            t(Key::SetEncoder),
            Kind::Choice(options),
            Box::new(move |c| {
                // `auto` (older files), or one this computer does not have: the encoder that records.
                let own = &c.video.encoder;
                Value::Text(if listed.contains(own) { own.clone() } else { shown.clone().unwrap_or_default() })
            }),
            Box::new(move |c, v| match v {
                Value::Text(id) => {
                    // The one `auto` already stands for: still `auto`.
                    if !(c.video.encoder == "auto" && resolved.as_deref() == Some(id.as_str())) {
                        switch_params(c, resolved.as_deref(), Some(&id), advised_preset);
                        let left = std::mem::replace(&mut c.video.encoder, id);
                        // A computer without a hardware encoder: the kind follows the software one chosen.
                        let kind = if hardware { "hardware" } else { "software" };
                        if c.video.encoder_kind != kind {
                            let was = std::mem::replace(&mut c.video.encoder_kind, kind.into());
                            c.video.encoder_by_kind.insert(was, left);
                        }
                    }
                    Ok(())
                }
                _ => Err(Invalid),
            }),
        ));
    }
    let encoder = current.clone();
    let mut presets = vec![
        opt("quality", t(Key::SetPresetBest)),
        opt("balanced", t(Key::SetPresetBalanced)),
        opt("performance", t(Key::SetPresetPerformance)),
    ];
    if let Some(advised) = presets.iter_mut().find(|o| o.value == advised_preset) {
        advised.recommended = true;
    }
    presets.extend([crate::separator(), opt("custom", t(Key::SetPresetCustom))]);
    rows.push(row(
        "preset",
        t(Key::SetPreset),
        Kind::Choice(presets),
        Box::new(move |c| {
            Value::Text(if c.video.preset == "small" {
                // Before 1.0: what balanced is now.
                "balanced".to_owned()
            } else if named(&c.video.preset) {
                c.video.preset.clone()
            } else {
                // The older presets were tuned by hand: they are the custom one now.
                "custom".to_owned()
            })
        }),
        Box::new(move |c, v| {
            let Value::Text(v) = v else {
                return Err(Invalid);
            };
            // The first time set by hand: from where the preset left, the same picture to start from. After that, the
            // settings made by hand are kept.
            if v == "custom"
                && c.video.params.is_empty()
                && let Some(left) = PresetName::from_setting(&c.video.preset)
                && named(&c.video.preset)
                && let Some(spec) = encoder.as_deref().and_then(encoders::spec)
            {
                c.video.params = spec.preset_params(left);
            }
            c.video.preset = v;
            Ok(())
        }),
    ));
    // Only when Windows shows HDR: there is nothing to keep otherwise.
    if env.display.hdr {
        rows.push(toggle(
            "hdr",
            t(Key::SetHdrEnable),
            |c| hdr_on(&c.video.hdr),
            |c, v| c.video.hdr = if v { "keep_hdr" } else { "tonemap_sdr" }.into(),
        ));
    }

    // ---- the encoder's options, set by hand: right under the profile that shows them
    let custom = !named(&profile.preset);
    if custom {
        let (basic, expert) = current.as_deref().map(|id| custom_rows(env, config, id)).unwrap_or_default();
        rows.extend(basic);
        let (row, open) = crate::expander(env, "expert_video", t(Key::SetExpert));
        rows.push(row);
        if open {
            rows.extend(expert);
            rows.push(choice(
                "chroma",
                t(Key::SetChroma),
                vec![opt("420", "4:2:0"), opt("422", "4:2:2"), opt("444", "4:4:4")],
                |c| c.video.chroma.clone(),
                |c, v| c.video.chroma = v,
            ));
        }
    }

    // ---- the file
    rows.push(header("h_file", t(Key::GrpFile)));
    rows.push(choice(
        "container",
        t(Key::SetContainer),
        // Hybrid MP4 only: fragmented while it is written (a recording cut short by a crash or a full disk still
        // plays), a classic MP4 once done (what every editor reads).
        vec![opt("mp4_hybrid", "MP4"), opt("mkv", "MKV"), opt("webm", "WebM")],
        |c| match c.video.container.as_str() {
            "mp4" | "mp4_fragmented" | "fmp4" => "mp4_hybrid".to_owned(),
            other => other.to_owned(),
        },
        |c, v| c.video.container = v,
    ));
    if replay {
        return rows;
    }
    rows.push(choice(
        "split",
        t(Key::SetSplit),
        vec![
            opt("off", t(Key::SetSplitOff)),
            opt("size", t(Key::SetSplitSize)),
            opt("duration", t(Key::SetSplitDuration)),
        ],
        |c| split_parts(&c.video.split.mode).0.to_owned(),
        |c, v| {
            let split = &mut c.video.split;
            // The amount of the kind left is kept for when it is chosen again.
            remember_split(split);
            let amount = if v == "size" { split.size_mb } else { split.minutes };
            split.mode = split_join(&v, i64::from(amount));
        },
    ));
    let mode = &config.video.split.mode;
    let split = split_parts(mode).0;
    if split != "off" {
        let (label, unit) = if split == "duration" {
            (Key::SetSplitMinutes, Key::UnitMinutes)
        } else {
            (Key::SetSplitSizeMb, Key::UnitMb)
        };
        rows.push(counted(
            number(
                "split_amount",
                t(label),
                (1, 1_000_000, 1),
                |c| split_parts(&c.video.split.mode).1,
                |c, v| {
                    let split = &mut c.video.split;
                    let kind = split_parts(&split.mode).0.to_owned();
                    split.mode = split_join(&kind, v);
                    remember_split(split);
                },
            ),
            t(unit),
        ));
    }
    rows
}

/// The profile advised for the videos.
const DEFAULT_PRESET: &str = "balanced";

/// The encoder goes from `from` to `to`: each keeps its own custom options. One that has none yet, chosen while the
/// options are set by hand, starts from the profile `advised` (the same picture to start from).
fn switch_params(c: &mut Config, from: Option<&str>, to: Option<&str>, advised: &str) {
    let (Some(from), Some(to)) = (from, to) else {
        return;
    };
    c.video.swap_params(from, to);
    if c.video.preset == "custom"
        && c.video.params.is_empty()
        && let Some(spec) = encoders::spec(to)
        && let Some(advised) = PresetName::from_setting(advised)
    {
        c.video.params = spec.preset_params(advised);
    }
}

/// The screen recordings are measured on: the main one (1920 × 1080 until it is known). The pixels a second a recording
/// encodes, with these settings on the main screen.
pub(crate) fn pixel_rate(env: &Env, config: &Config) -> u64 {
    let (_, _, cw, ch) = validate::center_crop(main_screen(env), validate::aspect(&config.video.aspect));
    let (w, h) = validate::output_size(&config.video.resolution, (cw, ch)).unwrap_or((cw, ch));
    u64::from(w) * u64::from(h) * u64::from(config.video.fps.max(1))
}

/// The size of the main screen, the one recordings are checked against.
pub fn main_screen(env: &Env) -> (u32, u32) {
    let screens = &env.machine.screens;
    screens.iter().find(|s| s.primary).or_else(|| screens.first()).map_or((1920, 1080), |s| (s.width, s.height))
}

/// The usual name of a picture ratio (`21:9` for 3440 × 1440), else the reduced fraction.
fn ratio_name((w, h): (u32, u32)) -> String {
    let r = f64::from(w) / f64::from(h.max(1));
    let named = [(16, 9), (16, 10), (21, 9), (32, 9), (4, 3), (5, 4), (3, 2)];
    // Ultrawide screens are 43:18 or 64:27, both sold as 21:9.
    if let Some((a, b)) = named.into_iter().find(|(a, b)| {
        let n = f64::from(*a) / f64::from(*b);
        let tolerance = if *a == 21 { 0.05 } else { 0.01 };
        (r - n).abs() / n < tolerance
    }) {
        return format!("{a}:{b}");
    }
    let gcd = |mut a: u32, mut b: u32| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a.max(1)
    };
    let g = gcd(w, h);
    format!("{}:{}", w / g, h / g)
}

/// `3840 × 2160`, with its usual name for the 16:9 sizes.
fn size_name((w, h): (u32, u32)) -> String {
    let name = match (w, h) {
        (3840, 2160) => "4K UHD",
        (2560, 1440) => "QHD",
        (1920, 1080) => "Full HD",
        (1280, 720) => "HD",
        (_, 480) => "SD",
        _ => "",
    };
    if !name.is_empty() { format!("{w} × {h} ({name})") } else { format!("{w} × {h}") }
}

/// The audio bitrates offered, in kbit/s (192 is recommended).
const AUDIO_BITRATES: [u32; 6] = [96, 128, 160, 192, 256, 320];

/// The offered audio bitrate closest to `kbps` (a setting from an older version).
fn audio_bitrate_option(kbps: u32) -> u32 {
    AUDIO_BITRATES.iter().copied().min_by_key(|k| k.abs_diff(kbps)).unwrap_or(192)
}

/// The audio codec `auto` stands for: Opus in MKV and WebM, else AAC.
fn auto_audio_codec(config: &Config) -> &'static str {
    if matches!(config.video.container.as_str(), "mkv" | "webm") { "opus" } else { "aac" }
}

/// One audio device recorded on its own: an output (`out:<id>`) or an input (`in:<id>`).
fn is_device(spec: &str) -> bool {
    spec.starts_with("out:") || spec.starts_with("in:")
}

/// A microphone source: `mic` (the Windows default) or `mic:<device id>`.
fn is_mic(spec: &str) -> bool {
    spec == "mic" || spec.starts_with("mic:")
}

/// The label of a source the machine does not offer right now.
fn absent_label(spec: &str) -> String {
    spec.split_once(':').map_or(spec, |(_, name)| name).to_owned()
}

/// What the profile records besides the microphone: `system` (all the PC sound), `target` (the recorded program),
/// `output` (one output device), `programs` (the ones ticked) or `none`. Settings from before 0.9.15 have no such
/// field: it is read from their sources.
fn capture_mode(config: &Config) -> &str {
    let audio = &config.video.audio;
    if matches!(audio.capture.as_str(), "programs" | "none") {
        return &audio.capture;
    }
    let sources = &audio.sources;
    if sources.iter().any(|s| s == TARGET_SOURCE) {
        "target"
    } else if sources.iter().any(|s| is_device(s)) {
        "output"
    } else if sources.iter().any(|s| s.starts_with("app:")) {
        "programs"
    } else if sources.iter().any(|s| s == "system") {
        "system"
    } else {
        "none"
    }
}

/// Switches what is recorded besides the microphone (the microphone is kept as it is). The device or the programs left
/// are set aside, and come back with their mode.
fn set_capture(config: &mut Config, mode: &str, first_output: Option<&str>) {
    let audio = &mut config.video.audio;
    let program = |s: &String| s.starts_with("app:") && s != TARGET_SOURCE;
    // What the mode left had chosen replaces what was set aside of the same kind.
    let leaving: Vec<String> = audio.sources.iter().filter(|s| is_device(s) || program(s)).cloned().collect();
    if leaving.iter().any(|s| is_device(s)) {
        audio.set_aside.retain(|s| !is_device(s));
    }
    if leaving.iter().any(program) {
        audio.set_aside.retain(|s| !program(s));
    }
    audio.set_aside.extend(leaving);
    audio.sources.retain(|s| is_mic(s));
    match mode {
        "system" => audio.sources.push("system".into()),
        "target" => audio.sources.push(TARGET_SOURCE.into()),
        "output" => {
            let kept = audio.set_aside.iter().find(|s| is_device(s)).cloned();
            if let Some(out) = kept.or_else(|| first_output.map(str::to_owned)) {
                audio.sources.push(out);
            }
        }
        "programs" => {
            let kept: Vec<String> = audio.set_aside.iter().filter(|s| program(s)).cloned().collect();
            audio.sources.extend(kept);
        }
        _ => {}
    }
    audio.set_aside.retain(|s| !audio.sources.contains(s));
    audio.capture = mode.to_owned();
}

/// A program of the list, ticked when the profile records it.
fn program_row(spec: String, label: String, icon: Option<crate::Icon>) -> Row {
    let read = spec.clone();
    let mut r = row(
        format!("src:{spec}"),
        label,
        Kind::Toggle,
        Box::new(move |c| Value::Bool(c.video.audio.sources.iter().any(|s| s.eq_ignore_ascii_case(&read)))),
        Box::new(move |c, v| match v {
            Value::Bool(on) => {
                let sources = &mut c.video.audio.sources;
                sources.retain(|s| !s.eq_ignore_ascii_case(&spec));
                if on {
                    sources.push(spec.clone());
                }
                Ok(())
            }
            _ => Err(Invalid),
        }),
    );
    r.icon = icon;
    r
}

/// The volume keys of the microphone and of what is recorded besides it (a source of its own in the settings file is
/// more precise and wins).
const MIC_VOLUME: &str = "mic";
const CAPTURE_VOLUME: &str = "capture";

/// A volume, in percent of the sound as it is (up to twice as loud).
fn volume_row(id: &str, label: String, key: &'static str) -> Row {
    let mut volume = row(
        id,
        label,
        Kind::Slider { min: 0, max: 200, step: 5 },
        Box::new(move |c| {
            let v = c.video.audio.volumes.get(key).copied().unwrap_or(1.0);
            Value::Int((f64::from(v) * 100.0).round() as i64)
        }),
        Box::new(move |c, v| match v {
            Value::Int(n) => {
                let volumes = &mut c.video.audio.volumes;
                if n == 100 {
                    volumes.remove(key);
                } else {
                    volumes.insert(key.to_owned(), n as f32 / 100.0);
                }
                Ok(())
            }
            _ => Err(Invalid),
        }),
    );
    // The volume as it is.
    volume.mark = Some(100);
    volume
}

fn audio(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let chosen = &config.video.audio.sources;
    let mode = capture_mode(config);
    let first_output = env.audio.outputs.first().map(|d| format!("out:{}", d.id));
    let capture = row(
        "audio_capture",
        t(Key::SetCapture),
        Kind::Choice(vec![
            opt("system", t(Key::CapSystem)),
            opt("target", t(Key::CapTarget)),
            opt("output", t(Key::CapOutput)),
            opt("programs", t(Key::CapPrograms)),
            opt("none", t(Key::CapNone)),
        ]),
        Box::new(|c| Value::Text(capture_mode(c).to_owned())),
        Box::new(move |c, v| match v {
            Value::Text(mode) => {
                set_capture(c, &mode, first_output.as_deref());
                Ok(())
            }
            _ => Err(Invalid),
        }),
    );
    let mut rows = vec![header("h_pc_sound", t(Key::GrpPcSound)), capture];
    match mode {
        // Which device: the outputs, then the inputs, each in alphabetical order.
        "output" => {
            let mut devices = Vec::new();
            for (prefix, list, title) in
                [("out", &env.audio.outputs, Key::SrcOutputs), ("in", &env.audio.inputs, Key::SrcInputs)]
            {
                let mut group: Vec<Opt> =
                    list.iter().map(|d| opt(&format!("{prefix}:{}", d.id), d.name.as_str())).collect();
                // An unplugged device that the profile records.
                let recorded = chosen.iter().filter(|s| s.starts_with(&format!("{prefix}:")));
                for spec in recorded {
                    if !group.iter().any(|o| o.value == *spec) {
                        group.push(opt(spec, format!("{} ({})", absent_label(spec), t(Key::SrcAbsent))));
                    }
                }
                group.sort_by_key(|o| o.label.to_lowercase());
                if !group.is_empty() {
                    devices.push(crate::heading(t(title)));
                    devices.extend(group);
                }
            }
            rows.push(choice(
                "audio_output",
                t(Key::SetAudioOutput),
                devices,
                |c| c.video.audio.sources.iter().find(|s| is_device(s)).cloned().unwrap_or_default(),
                |c, v| {
                    let sources = &mut c.video.audio.sources;
                    sources.retain(|s| !is_device(s));
                    sources.push(v);
                },
            ));
        }
        // The programs that play sound now, and those ticked before that are closed.
        "programs" => {
            for p in &env.audio.programs {
                rows.push(nested(program_row(format!("app:{}", p.id), p.name.clone(), p.icon.clone())));
            }
            for spec in chosen.iter().filter(|s| s.starts_with("app:")) {
                if !env.audio.programs.iter().any(|p| format!("app:{}", p.id).eq_ignore_ascii_case(spec)) {
                    let label = format!("{} ({})", absent_label(spec), t(Key::SrcClosed));
                    rows.push(nested(program_row(spec.clone(), label, None)));
                }
            }
            if !rows.iter().any(|r| r.id.starts_with("src:app:")) {
                rows.push(nested(info("no_programs", t(Key::SrcNoPrograms), String::new())));
            }
        }
        _ => {}
    }

    if mode != "none" {
        rows.push(counted(volume_row("capture_volume", t(Key::SetCaptureVolume), CAPTURE_VOLUME), "%"));
    }

    // ---- the microphone: a switch, then which one
    rows.push(header("h_mic", t(Key::GrpMic)));
    rows.push(row(
        "mic_on",
        t(Key::SetMicOn),
        Kind::Toggle,
        Box::new(|c| Value::Bool(c.video.audio.sources.iter().any(|s| is_mic(s)))),
        Box::new(|c, v| match v {
            Value::Bool(on) => {
                let audio = &mut c.video.audio;
                if !on {
                    // The microphone chosen waits aside for when it is on again.
                    if let Some(mic) = audio.sources.iter().find(|s| is_mic(s)).cloned() {
                        audio.set_aside.retain(|s| !is_mic(s));
                        audio.set_aside.push(mic);
                    }
                    audio.sources.retain(|s| !is_mic(s));
                } else if !audio.sources.iter().any(|s| is_mic(s)) {
                    let mic = audio.set_aside.iter().position(|s| is_mic(s)).map(|i| audio.set_aside.remove(i));
                    audio.sources.push(mic.unwrap_or_else(|| "mic".into()));
                }
                Ok(())
            }
            _ => Err(Invalid),
        }),
    ));
    if chosen.iter().any(|s| is_mic(s)) {
        let mut mics = vec![opt("mic", t(Key::SrcMic))];
        mics.extend(env.audio.inputs.iter().map(|d| opt(&format!("mic:{}", d.id), d.name.as_str())));
        // An unplugged microphone that the profile records.
        for spec in chosen.iter().filter(|s| s.starts_with("mic:")) {
            if !mics.iter().any(|o| o.value == *spec) {
                mics.push(opt(spec, format!("{} ({})", absent_label(spec), t(Key::SrcAbsent))));
            }
        }
        rows.push(choice(
            "mic_device",
            t(Key::SetMicDevice),
            mics,
            |c| c.video.audio.sources.iter().find(|s| is_mic(s)).cloned().unwrap_or_else(|| "mic".into()),
            |c, v| {
                let sources = &mut c.video.audio.sources;
                sources.retain(|s| !is_mic(s));
                sources.push(v);
            },
        ));
        // Its level, live under the volume.
        let mut volume = counted(volume_row("mic_volume", t(Key::SetMicVolume), MIC_VOLUME), "%");
        volume.meter = true;
        rows.push(volume);
        rows.push(toggle(
            "audio_denoise",
            t(Key::SetAudioDenoise),
            |c| c.video.audio.mic_noise_reduction,
            |c, v| c.video.audio.mic_noise_reduction = v,
        ));
    }

    // ---- the tracks and their codec
    rows.push(header("h_tracks", t(Key::GrpTracks)));
    // Only with more than one source: one source makes one track either way.
    if config.video.audio.sources.len() > 1 {
        let mut routes = vec![opt("one_track_per_source", t(Key::SetRouteEach)), opt("mix_all", t(Key::SetRouteMix))];
        // Written by hand in the settings file: listed only while it is the setting.
        if config.video.audio.routing == "advanced" {
            routes.push(opt("advanced", t(Key::SetRouteAdvanced)));
        }
        rows.push(choice(
            "audio_routing",
            t(Key::SetAudioRouting),
            routes,
            |c| c.video.audio.routing.clone(),
            |c, v| c.video.audio.routing = v,
        ));
    }
    let auto = auto_audio_codec(config);
    rows.push(choice(
        "audio_codec",
        t(Key::SetAudioCodec),
        vec![
            // Opus in MKV and WebM, AAC in MP4.
            opt("auto", format!("{} ({})", t(Key::OptAuto), if auto == "opus" { "Opus" } else { "AAC" })),
            crate::heading(t(Key::OptGroupCompressed)),
            advised("aac", "AAC"),
            opt("opus", "Opus"),
            crate::heading(t(Key::OptGroupLossless)),
            opt("flac", t(Key::OptFlac)),
            opt("pcm16", t(Key::OptPcm16)),
            opt("pcm24", t(Key::OptPcm24)),
        ],
        |c| c.video.audio.codec.clone(),
        |c, v| c.video.audio.codec = v,
    ));
    let codec = match config.video.audio.codec.as_str() {
        "auto" => auto,
        other => other,
    };
    // A bitrate only means something for the compressed codecs (not FLAC or PCM).
    if matches!(codec, "aac" | "opus") {
        rows.push(choice(
            "audio_bitrate",
            t(Key::SetAudioBitrate),
            AUDIO_BITRATES
                .iter()
                .map(|k| {
                    let label = format!("{k} kbit/s");
                    if *k == 192 { advised(&k.to_string(), label) } else { opt(&k.to_string(), label) }
                })
                .collect(),
            |c| audio_bitrate_option(c.video.audio.bitrate_kbps).to_string(),
            |c, v| c.video.audio.bitrate_kbps = v.parse().unwrap_or(192),
        ));
    }
    // Only Opus varies its bitrate (AAC stays constant).
    if codec == "opus" {
        rows.push(choice(
            "audio_vbr",
            t(Key::SetAudioVbr),
            vec![advised("vbr", t(Key::OptVbr)), opt("cbr", t(Key::OptCbr))],
            |c| if c.video.audio.vbr { "vbr" } else { "cbr" }.to_owned(),
            |c, v| c.video.audio.vbr = v == "vbr",
        ));
    }
    let channels = choice(
        "audio_channels",
        t(Key::SetAudioChannels),
        vec![opt("mono", "Mono"), advised("stereo", t(Key::OptStereo)), opt("surround", "5.1 / 7.1")],
        |c| match c.video.audio.channels.as_str() {
            "5.1" | "7.1" => "surround".to_owned(),
            other => other.to_owned(),
        },
        |c, v| c.video.audio.channels = v,
    );
    // Surround needs Matroska and a codec that carries it: say so when it falls back to stereo.
    let surround = matches!(config.video.audio.channels.as_str(), "surround" | "5.1" | "7.1");
    let carried = config.video.container == "mkv" && codec != "aac";
    rows.push(if surround && !carried { crate::warned(channels, t(Key::SetSurroundHint)) } else { channels });

    rows
}

/// The replay buffer: the last moments, kept to be saved on demand. Its switch, where its files go (as on the video
/// page), how much it keeps, then what it records with and for which games.
pub fn replay(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let enabled = toggle("replay_enabled", t(Key::SetReplayStart), |c| c.replay.enabled, |c, v| c.replay.enabled = v);
    // The replay runs beside a game: without a hardware encoder (once the computer has said so), none.
    if env.probe.is_some() && !encoders::hardware_possible(env) {
        let mut off = crate::greyed(crate::warned(enabled, t(Key::SetReplayNoHardware)));
        off.get = Box::new(|_| Value::Bool(false));
        return vec![off];
    }
    // The search for them failed: one chosen by hand may still work.
    let enabled = if env.probe.is_none() && !encoders::hardware_possible(env) {
        crate::warned(enabled, t(Key::SetReplayNoHardware))
    } else {
        enabled
    };
    // The rest only matters while the replay runs.
    if !config.replay.enabled {
        return vec![enabled];
    }
    let mut rows = vec![
        enabled,
        header("h_folder", t(Key::GrpLocation)),
        folder_row(
            env,
            folder("dir_replays", t(Key::SetFolder), |c| c.paths.replays.clone(), |c, v| c.paths.replays = v),
            &config.paths.replays,
        ),
        toggle(
            "sub_replays",
            t(Key::SetSubfolder),
            |c| c.paths.per_app_subfolder.replays,
            |c, v| c.paths.per_app_subfolder.replays = v,
        ),
    ];
    rows.extend(naming_rows(
        env,
        "replays",
        |c| &c.paths.naming.replays,
        |c| &mut c.paths.naming.replays,
        video_extension(&config.replay_video().container),
    ));

    // ---- what it keeps
    rows.push(header("h_replay", t(Key::GrpReplay)));
    // The duration, in the unit chosen beside it.
    let unit = choice(
        "replay_unit",
        t(Key::SetReplayUnit),
        vec![opt("seconds", t(Key::OptSeconds)), opt("minutes", t(Key::OptMinutes))],
        |c| if in_minutes(c) { "minutes" } else { "seconds" }.to_owned(),
        |c, v| {
            // The amount stays, in the new unit.
            let amount = replay_amount(c);
            c.replay.duration_unit = v;
            set_replay_amount(c, amount);
        },
    );
    rows.push(Row {
        unit_choice: Some(Box::new(unit)),
        ..number(
            "replay_duration",
            t(Key::SetReplayDuration),
            replay_bounds(config),
            |c| i64::from(replay_amount(c)),
            |c, v| set_replay_amount(c, u32::try_from(v).unwrap_or(0)),
        )
    });
    rows.push(toggle(
        "replay_after",
        t(Key::SetReplayAfter),
        |c| c.replay.after_enabled,
        |c, v| c.replay.after_enabled = v,
    ));
    if config.replay.after_enabled {
        rows.push(nested(counted(
            number(
                "replay_after_seconds",
                t(Key::SetReplayAfterSeconds),
                (1, 60, 1),
                |c| i64::from(c.replay.after_seconds.clamp(1, 60)),
                |c, v| c.replay.after_seconds = v as u32,
            ),
            t(Key::UnitSeconds),
        )));
    }
    let mut storage = choice(
        "replay_storage",
        t(Key::SetReplayStorage),
        vec![advised("auto", t(Key::OptAuto)), opt("ram", t(Key::SetStorageRam)), opt("disk", t(Key::SetStorageDisk))],
        |c| c.replay.storage.clone(),
        |c, v| c.replay.storage = v,
    );
    storage.detail = replay_estimate(env, config).unwrap_or_default();
    rows.push(storage);
    rows.push(choice(
        "replay_multi_game",
        t(Key::SetReplayMultiGame),
        vec![opt("keep_first", t(Key::OptMultiGameKeepFirst)), opt("follow_focus", t(Key::OptMultiGameFollowFocus))],
        |c| c.replay.multi_game.clone(),
        |c, v| c.replay.multi_game = v,
    ));
    // A notification while it runs.
    rows.extend(disk_alert_rows(
        env,
        "replays",
        |c| &c.disk_alert.replays,
        |c| &mut c.disk_alert.replays,
        config.disk_alert.replays.enabled,
    ));

    // ---- what it records with
    rows.push(header("h_replay_video", String::new()));
    rows.push(toggle(
        "replay_same_video",
        t(Key::SetSameAsVideo),
        |c| c.replay.same_as_video,
        |c, v| c.replay.same_as_video = v,
    ));
    if !config.replay.same_as_video {
        rows.extend(replay_rows(env, config, |env, config| video_settings(env, config, true)));
        rows.extend(replay_rows(env, config, audio));
    }
    rows.extend(game_rows(env, config));
    rows
}

/// The replay's duration is set in minutes.
fn in_minutes(c: &Config) -> bool {
    c.replay.duration_unit == "minutes"
}

/// The durations the replay keeps, in its unit: 5 to 60 seconds in steps of 5, or 1 to 30 minutes (what
/// [`replay::clamp_seconds`] allows).
fn replay_bounds(c: &Config) -> (i64, i64, i64) {
    if in_minutes(c) { (1, 30, 1) } else { (5, 60, 5) }
}

/// The replay's duration in its unit, as the recorder keeps it.
fn replay_amount(c: &Config) -> u32 {
    let seconds = replay::clamp_seconds(c.replay.duration_seconds);
    let (min, max, _) = replay_bounds(c);
    let amount = if in_minutes(c) { (seconds + 30) / 60 } else { seconds };
    amount.clamp(min as u32, max as u32)
}

/// Sets the replay's duration to `amount` in its unit, brought to one the recorder keeps.
fn set_replay_amount(c: &mut Config, amount: u32) {
    let (min, max, _) = replay_bounds(c);
    let amount = amount.clamp(min as u32, max as u32);
    c.replay.duration_seconds = replay::clamp_seconds(if in_minutes(c) { amount * 60 } else { amount });
}

/// What the replay's rows are prefixed with, beside those of the videos they repeat.
pub const REPLAY_PREFIX: &str = "replay:";

/// The settings as the replay's rows see them: its own video and sound settings in the place of the videos'.
pub(crate) fn replay_view(config: &Config) -> Config {
    let mut view = config.clone();
    view.video = config.replay_video();
    view
}

/// The rows of a `page` of the video settings (the picture, encoder and file ones, the sound ones), over the replay's
/// own settings: each reads and writes [`replay_view`], its id prefixed with [`REPLAY_PREFIX`] (its expanders too).
fn replay_rows(env: &Env, config: &Config, page: fn(&Env, &Config) -> Vec<Row>) -> Vec<Row> {
    let mut inner = env.clone();
    inner.open = env.open.iter().filter_map(|id| id.strip_prefix(REPLAY_PREFIX)).map(str::to_owned).collect();
    page(&inner, &replay_view(config))
        .into_iter()
        .map(|mut row| {
            row.id = format!("{REPLAY_PREFIX}{}", row.id);
            let (get, set) = (row.get, row.set);
            row.get = Box::new(move |c| get(&replay_view(c)));
            row.set = Box::new(move |c, v| {
                let mut view = replay_view(c);
                set(&mut view, v)?;
                // The cut into parts stays the videos'.
                let split = std::mem::take(&mut c.replay.video.split);
                c.replay.video = view.video;
                c.replay.video.split = split;
                Ok(())
            });
            row
        })
        .collect()
}

/// What a window capture is set on, and its colour or gradient.
fn backdrop_rows(env: &Env, config: &Config) -> Vec<Row> {
    use vixeeny_common::config::{BACKDROP_COLOURS, BACKDROP_GRADIENTS, hex};
    let t = |k| env.t(k);
    let mut rows = vec![
        header("h_window_capture", t(Key::GrpWindowCapture)),
        choice(
            "window_backdrop",
            t(Key::SetWindowBackdrop),
            vec![
                opt("none", t(Key::OptBackdropNone)),
                opt("wallpaper", t(Key::OptBackdropBlur)),
                opt("colour", t(Key::OptBackdropColour)),
                opt("gradient", t(Key::OptBackdropGradient)),
            ],
            |c| backdrop_kind(&c.image.region.window_backdrop).to_owned(),
            |c, v| c.image.region.window_backdrop = v,
        ),
    ];
    let swatches: Vec<[u8; 3]> = std::iter::once(env.accent).chain(BACKDROP_COLOURS.iter().map(|(_, c)| *c)).collect();
    match backdrop_kind(&config.image.region.window_backdrop) {
        "colour" => {
            let accent = env.accent;
            rows.push(row(
                "backdrop_colour",
                t(Key::SetBackdropColour),
                Kind::Colour { swatches, pairs: Vec::new() },
                Box::new(move |c| Value::Text(hex(c.image.region.backdrop_colour().unwrap_or(accent)))),
                Box::new(|c, v| match v {
                    Value::Text(t) => {
                        c.image.region.backdrop_colour = t;
                        Ok(())
                    }
                    _ => Err(Invalid),
                }),
            ));
        }
        "gradient" => {
            rows.push(row(
                "backdrop_gradient",
                t(Key::SetBackdropGradient),
                Kind::Colour { swatches, pairs: BACKDROP_GRADIENTS.iter().map(|(_, from, to)| (*from, *to)).collect() },
                Box::new(|c| {
                    let (from, to) = c.image.region.backdrop_gradient();
                    Value::Text(format!("{},{}", hex(from), hex(to)))
                }),
                Box::new(|c, v| match v {
                    Value::Text(t) => {
                        c.image.region.backdrop_gradient = t;
                        Ok(())
                    }
                    _ => Err(Invalid),
                }),
            ));
        }
        _ => {}
    }
    rows
}

/// The kind of background of a window capture; `blur`, from before, is now the wallpaper.
fn backdrop_kind(setting: &str) -> &str {
    match setting {
        "blur" => "wallpaper",
        "wallpaper" | "colour" | "gradient" => setting,
        _ => "none",
    }
}

/// The games open now, and the programs of the user's lists: each one automatic (the replay looks for signs of a game),
/// always recorded, or never.
fn game_rows(env: &Env, config: &Config) -> Vec<Row> {
    let t = |k| env.t(k);
    let (games, open) = crate::expander(env, "games", t(Key::HdrGames));
    let mut rows = vec![header("h_games", String::new()), games];
    if !open {
        return rows;
    }
    let mut programs: Vec<(String, String, Option<crate::Icon>)> = env
        .audio
        .programs
        .iter()
        .map(|p| (p.id.to_lowercase(), p.name.clone(), p.icon.clone()))
        .filter(|(id, ..)| env.audio.games.contains(id))
        .collect();
    // Nothing open now: said, rather than an empty list.
    if programs.is_empty() {
        rows.push(nested(info("no_games", t(Key::GameNoneOpen), String::new())));
    }
    for exe in config.replay.always.iter().chain(&config.replay.never) {
        if !programs.iter().any(|(id, ..)| id.eq_ignore_ascii_case(exe)) {
            programs.push((exe.clone(), exe.trim_end_matches(".exe").to_owned(), None));
        }
    }
    for (exe, name, icon) in programs {
        let read = exe.clone();
        let mut r = row(
            format!("game:{exe}"),
            name,
            Kind::Choice(vec![
                opt("auto", t(Key::OptGameAuto)),
                opt("always", t(Key::OptGameAlways)),
                opt("never", t(Key::OptGameNever)),
            ]),
            Box::new(move |c| {
                Value::Text(
                    if listed(&c.replay.always, &read) {
                        "always"
                    } else if listed(&c.replay.never, &read) {
                        "never"
                    } else {
                        "auto"
                    }
                    .into(),
                )
            }),
            Box::new(move |c, v| {
                let Value::Text(v) = v else {
                    return Err(Invalid);
                };
                c.replay.always.retain(|e| !e.eq_ignore_ascii_case(&exe));
                c.replay.never.retain(|e| !e.eq_ignore_ascii_case(&exe));
                match v.as_str() {
                    "always" => c.replay.always.push(exe.clone()),
                    "never" => c.replay.never.push(exe.clone()),
                    "auto" => {}
                    _ => return Err(Invalid),
                }
                Ok(())
            }),
        );
        r.icon = icon;
        rows.push(nested(r));
    }
    rows
}

/// Whether `programs` names `exe` (Windows does not tell the case of a file's name).
fn listed(programs: &[String], exe: &str) -> bool {
    programs.iter().any(|p| p.eq_ignore_ascii_case(exe))
}

/// How big the replay will be with the video settings, and where `auto` keeps it. `None` while the encoder is not
/// known.
fn replay_estimate(env: &Env, config: &Config) -> Option<String> {
    let video = config.replay_video();
    let encoder = encoders::resolved(env, &video).and_then(|e| encoders::spec(&e.id))?;
    // The largest screen (a recording is of one screen).
    let screen = env
        .machine
        .screens
        .iter()
        .map(|s| (s.width, s.height))
        .max_by_key(|(w, h)| u64::from(*w) * u64::from(*h))
        .unwrap_or((1920, 1080));
    let (_, _, cw, ch) = validate::center_crop(screen, validate::aspect(&video.aspect));
    let size = validate::output_size(&video.resolution, (cw, ch)).unwrap_or((cw, ch));
    let bytes = replay::expected_bytes(
        replay::profile_kbps(&video, encoder, size),
        config.replay.duration_seconds.saturating_add(config.replay.after()),
    );
    let key = match config.replay.storage.as_str() {
        "ram" | "disk" => Key::ReplayEstimate,
        // Not read yet.
        _ if env.machine.ram_bytes == 0 => Key::ReplayEstimate,
        _ if replay::fits_in_ram(bytes, env.machine.ram_bytes) => Key::ReplayEstimateRam,
        _ => Key::ReplayEstimateDisk,
    };
    Some(env.t(key).replace("{size}", &vixeeny_common::i18n::size_label(bytes, env.lang)))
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
