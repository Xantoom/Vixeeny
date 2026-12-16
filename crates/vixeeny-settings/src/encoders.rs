// SPDX-License-Identifier: GPL-3.0-or-later
//! Which encoders the video page offers: the ones of the codec registry that exist on this platform and, for the
//! hardware ones, that the GPU driver reports.

use std::sync::LazyLock;

use vixeeny_common::config::Video;
use vixeeny_common::i18n::Lang;
use vixeeny_encode::registry::{Encoder, Family, Kind, RateMode, Registry, Vendor};

use crate::Env;

static REGISTRY: LazyLock<Option<Registry>> = LazyLock::new(|| Registry::builtin().ok());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderInfo {
    pub id: String,
    pub name: String,
    pub hardware: bool,
    /// The maker of a hardware encoder's chip (`NVIDIA`, `AMD`, `Intel`; empty for software).
    pub vendor: &'static str,
    pub family: Family,
    /// Lower is better: for the hardware ones the codec (AV1, HEVC, H.264), then the vendor (the order `pick_auto`
    /// uses); for the software ones the registry's order (x264 first: an AV1 encoder on the processor cannot keep up
    /// with a game in real time).
    rank: (u8, u8),
}

pub fn registry() -> Option<&'static Registry> {
    REGISTRY.as_ref()
}

/// The encoders, hardware before software, each kind in the order of the codecs (H.264, HEVC, VP9, AV1), then of the
/// vendors.
pub fn all() -> Vec<EncoderInfo> {
    let Some(registry) = registry() else {
        return Vec::new();
    };
    let shown = |f: Family| match f {
        Family::H264 => 0,
        Family::Hevc => 1,
        Family::Vp9 => 2,
        Family::Av1 => 3,
    };
    let mut list: Vec<(EncoderInfo, (u8, u8))> = registry
        .encoders()
        .enumerate()
        .map(|(i, e)| {
            let hardware = e.kind == Kind::Hardware;
            let rank = if hardware { (e.family.preference(), e.vendor.preference()) } else { (0, i as u8) };
            let info = EncoderInfo {
                id: e.id.clone(),
                name: e.display_name.clone(),
                hardware,
                family: e.family,
                vendor: match e.vendor {
                    Vendor::Nvidia => "NVIDIA",
                    Vendor::Amd => "AMD",
                    Vendor::Intel => "Intel",
                    Vendor::None => "",
                },
                rank,
            };
            (info, (shown(e.family), e.vendor.preference()))
        })
        .collect();
    // By maker, then codec: the encoders of one chip together.
    list.sort_by_key(|(e, (codec, vendor))| (!e.hardware, *vendor, *codec));
    list.into_iter().map(|(e, _)| e).collect()
}

/// Whether `id` can be used now: software always, hardware once the probe opened it.
fn usable(env: &Env, info: &EncoderInfo) -> bool {
    !info.hardware || env.probe.as_ref().is_some_and(|p| p.is_available(&info.id))
}

/// The encoders of one kind that are usable on this computer, best first.
pub fn choices(env: &Env, hardware: bool) -> Vec<&EncoderInfo> {
    env.encoders.iter().filter(|e| e.hardware == hardware && usable(env, e)).collect()
}

/// The best usable encoder of one kind (the one recommended), among those that take the main screen's pictures when one
/// does (H.264 stops at 4096 wide on NVIDIA and AMD): of the codec `auto_codec` names first, when there is one (see
/// [`Video::auto_codec`]).
pub fn best<'a>(env: &'a Env, hardware: bool, auto_codec: &str) -> Option<&'a EncoderInfo> {
    let screen = crate::pages::main_screen(env);
    let fits = |e: &EncoderInfo| env.probe.as_ref().is_none_or(|p| !e.hardware || p.fits(&e.id, screen));
    let family = Family::from_name(auto_codec);
    let integrated = |e: &EncoderInfo| {
        let Some(probe) = env.probe.as_ref() else { return false };
        let Some(encoder) = registry().and_then(|r| r.get(&e.id)) else { return false };
        probe
            .best(encoder, (8, vixeeny_encode::registry::Chroma::C420, false), screen)
            .and_then(|entry| probe.adapter_for(encoder.vendor, entry))
            .is_some_and(|a| a.integrated)
    };
    choices(env, hardware).into_iter().min_by_key(|e| (!fits(e), Some(e.family) != family, integrated(e), e.rank))
}

/// Whether this computer may have a hardware encoder: one was found, or they are still being looked for.
pub fn hardware_possible(env: &Env) -> bool {
    (env.detecting && env.probe.is_none()) || !choices(env, true).is_empty()
}

/// Whether a profile records with a hardware encoder: the software ones are used when this computer has none.
pub fn uses_hardware(env: &Env, profile: &Video) -> bool {
    profile.encoder_kind != "software" && hardware_possible(env)
}

/// The encoder a profile uses: its own when it is listed for its kind, else the best one.
pub fn resolved<'a>(env: &'a Env, profile: &Video) -> Option<&'a EncoderInfo> {
    let hardware = uses_hardware(env, profile);
    choices(env, hardware)
        .into_iter()
        .find(|e| e.id == profile.encoder)
        .or_else(|| best(env, hardware, &profile.auto_codec))
}

pub fn spec(id: &str) -> Option<&'static Encoder> {
    registry().and_then(|r| r.get(id))
}

/// The label of an encoder option, by its registry key.
pub fn param_label(key: &str, lang: Lang) -> String {
    let (en, fr) = match key {
        "rc.mode" => ("Rate control", "Contrôle du débit"),
        "rc.bitrate" => ("Bitrate", "Débit"),
        "rc.maxrate" => ("Maximum bitrate", "Débit maximal"),
        "preset" => ("Encoder preset", "Preset de l'encodeur"),
        "tune" => ("Tune", "Tune"),
        "quality" => ("Quality preset", "Préréglage de qualité"),
        "multipass" => ("Multipass", "Multipasse"),
        "keyint" => ("Key-frame interval", "Intervalle d'images clés"),
        "bframes" => ("B-frames", "Images B"),
        "lookahead" => ("Look-ahead", "Anticipation"),
        "spatial-aq" => ("Spatial adaptive quantization", "Quantification adaptative spatiale"),
        "temporal-aq" => ("Temporal adaptive quantization", "Quantification adaptative temporelle"),
        "vbaq" => ("Variance-based adaptive quantization", "Quantification adaptative (VBAQ)"),
        "preanalysis" => ("Pre-analysis", "Pré-analyse"),
        "preencode" => ("Pre-encoding", "Pré-encodage"),
        "motion-boost" => ("High-motion boost", "Renfort des mouvements rapides"),
        "row-mt" => ("Row multithreading", "Multithread par lignes"),
        "deadline" => ("Deadline", "Deadline"),
        "cpu-used" => ("cpu-used (-8 to 8)", "cpu-used (-8 à 8)"),
        other => return other.to_owned(),
    };
    if lang == Lang::Fr { fr } else { en }.to_owned()
}

/// What the ends of a numbered preset (SVT-AV1) mean.
pub fn numbered_preset_ends(min: i64, max: i64, lang: Lang) -> String {
    if lang == Lang::Fr {
        format!("{min} : le plus lent.\n{max} : le plus rapide.")
    } else {
        format!("{min}: slowest.\n{max}: fastest.")
    }
}

/// The label of one value of an encoder option.
pub fn value_label(key: &str, value: &str, lang: Lang) -> String {
    let pair = match (key, value) {
        (_, "auto") => ("Auto", "Auto"),
        // NVENC: P1 to P7.
        ("preset", p) if p.len() == 2 && p.starts_with('p') => return p.to_uppercase(),
        // x264, x265, Quick Sync.
        ("preset", "ultrafast") => ("Ultra fast", "Ultra rapide"),
        ("preset", "superfast") => ("Super fast", "Super rapide"),
        ("preset", "veryfast") => ("Very fast", "Très rapide"),
        ("preset", "faster") => ("Faster", "Plus rapide"),
        ("preset", "fast") => ("Fast", "Rapide"),
        ("preset", "medium") => ("Medium", "Moyen"),
        ("preset", "slow") => ("Slow", "Lent"),
        ("preset", "slower") => ("Slower", "Plus lent"),
        ("preset", "veryslow") => ("Very slow", "Très lent"),
        ("preset", "placebo") => ("Placebo", "Placebo"),
        ("tune", "film") => ("Film", "Film"),
        ("tune", "animation") => ("Animation", "Animation"),
        ("tune", "grain") => ("Grain", "Grain"),
        ("tune", "stillimage") => ("Still image", "Image fixe"),
        ("tune", "fastdecode") => ("Fast decoding", "Décodage rapide"),
        ("tune", "psnr") => ("PSNR", "PSNR"),
        ("tune", "ssim") => ("SSIM", "SSIM"),
        ("multipass", "disabled") => ("Off", "Désactivé"),
        ("multipass", "qres") => ("Quarter resolution (faster)", "Quart de résolution (plus rapide)"),
        ("multipass", "fullres") => ("Full resolution (more precise)", "Pleine résolution (plus précis)"),
        ("quality", "speed") => ("Speed", "Vitesse"),
        ("quality", "balanced") => ("Balanced", "Équilibré"),
        ("quality", "quality") => ("Quality", "Qualité"),
        ("deadline", "best") => ("Best (very slow)", "Meilleure (très lent)"),
        ("deadline", "good") => ("Good", "Bonne"),
        ("deadline", "realtime") => ("Real time", "Temps réel"),
        _ => return value.to_owned(),
    };
    if lang == Lang::Fr { pair.1 } else { pair.0 }.to_owned()
}

/// The label of a rate mode: what the encoder calls it (CRF, CQ, ICQ, CQP; VBR, CBR).
pub fn rate_mode_label(mode: RateMode, encoder: &Encoder) -> String {
    match mode {
        RateMode::Quality => encoder.rate_control.quality.name.clone(),
        RateMode::Vbr => "VBR".to_owned(),
        RateMode::Cbr => "CBR".to_owned(),
    }
}

/// `(min, max, step)` of a numeric registry parameter.
pub fn param_range(min: Option<f64>, max: Option<f64>) -> (i64, i64, i64) {
    let lo = min.unwrap_or(0.0) as i64;
    let hi = max.unwrap_or(100.0) as i64;
    let step = if hi - lo > 1000 { 10 } else { 1 };
    (lo, hi, step)
}
