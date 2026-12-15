// SPDX-License-Identifier: GPL-3.0-or-later

use vixeeny_encode::replay;

use super::*;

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
pub(super) fn backdrop_rows(env: &Env, config: &Config) -> Vec<Row> {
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
