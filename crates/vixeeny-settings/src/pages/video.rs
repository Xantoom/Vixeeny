// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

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

pub(super) fn video(env: &Env, config: &Config) -> Vec<Row> {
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
pub(super) fn video_settings(env: &Env, config: &Config, replay: bool) -> Vec<Row> {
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
