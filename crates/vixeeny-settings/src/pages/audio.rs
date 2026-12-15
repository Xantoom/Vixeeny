// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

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

pub(super) fn audio(env: &Env, config: &Config) -> Vec<Row> {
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
