// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware probing. The driver of every GPU is asked what its video encoder can do (codecs, 10-bit, 4:2:2 / 4:4:4,
//! largest picture). Nothing is ever encoded: no heavy work happens outside a recording. A GPU whose driver cannot
//! answer offers no hardware encoder; software encoders built into FFmpeg offer what the registry declares. The work is
//! done by a [`Prober`], so it can be tested with fake adapters; the real one is `ffmpeg_probe`.
//!
//! The probe runs in a child process (`vixeeny-app --probe`, see [`run_child`]) so that a driver crash cannot take the
//! app down; its result is cached in `hw_cache.toml`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::registry::{Chroma, Encoder, Family, PixelFormatSpec, Registry, Vendor};

pub const UHD: (u32, u32) = (3840, 2160);

/// A GPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    /// Position among the adapters of the same vendor (what `gpu=` style options expect).
    pub index: u32,
    pub name: String,
    pub vendor: Vendor,
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: String,
    /// A software renderer (WARP): never used for encoding.
    pub software: bool,
    #[serde(default)]
    pub integrated: bool,
}

/// PCI vendor ids.
pub fn vendor_from_pci(id: u32) -> Vendor {
    match id {
        0x10de => Vendor::Nvidia,
        0x1002 | 0x1022 => Vendor::Amd,
        0x8086 => Vendor::Intel,
        _ => Vendor::None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatProbe {
    pub depth: u8,
    pub chroma: Chroma,
    /// Opens at 3840×2160 too.
    pub uhd: bool,
    /// Opens with HDR10 signalling (BT.2020 PQ).
    pub hdr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderProbe {
    pub id: String,
    /// The GPU it runs on (`None` for software encoders).
    pub adapter: Option<u32>,
    pub formats: Vec<FormatProbe>,
    /// The tools of the GPU's encoder for this codec, when its driver describes them.
    #[serde(default)]
    pub tools: Option<Tools>,
    /// The largest picture (width, height) the GPU's encoder takes, when its driver says (H.264 stops at 4096 on NVIDIA
    /// and AMD, HEVC too on AMD's oldest engines).
    #[serde(default)]
    pub max: Option<(u32, u32)>,
}

impl EncoderProbe {
    /// Whether it takes pictures of this size (always when its driver does not say how large).
    fn takes(&self, (width, height): (u32, u32)) -> bool {
        self.max.is_none_or(|(w, h)| width <= w && height <= h)
    }
}

/// The coding tools a GPU's encoder has for one codec, as its driver describes them (NVENC's and AMF's capability
/// queries; oneVPL describes none of them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    /// The most B-frames between two reference frames (0: none, as HEVC on Pascal;
    /// [`NOT_DESCRIBED`]: the driver does not say, it lowers what it cannot do).
    pub max_bframes: u32,
    /// The middle B-frame of a group can serve as a reference.
    pub bframe_ref_middle: bool,
    /// The look-ahead (NVENC, where it also picks how many B-frames each group takes) or the pre-analysis (AMF).
    pub lookahead: bool,
    /// The temporal adaptive quantization.
    pub temporal_aq: bool,
    /// AMD and Intel: frames of 1080p a second the media engine keeps up with at its default speed, as measured on the
    /// slowest chip of its generation. 0: not known (NVENC's speeds are per codec, in the registry).
    #[serde(default)]
    pub engine_fps: u32,
    /// AMF: the macroblocks (16 × 16) a second its driver says the engine keeps up with at the speed, balanced and
    /// quality presets, then the quality one with 2 B-frames (0: not said). More precise than [`Tools::engine_fps`],
    /// which stands in for it.
    #[serde(default)]
    pub amf_throughput: [u64; 4],
    /// NVENC: the encoders of the GPU (2 or more split a large frame between them).
    #[serde(default)]
    pub engines: u32,
    /// NVENC: the deepest look-ahead analysis (0: none, 3: the most).
    #[serde(default)]
    pub lookahead_level: u32,
    /// NVENC: the generation of the encoder, for its speed.
    #[serde(default)]
    pub generation: NvencGeneration,
}

/// The NVENC generations whose speeds differ (NVENC Application Note): Turing and Ampere encode at about the same pace,
/// Ada (the first with AV1) and Blackwell (the first with 4:2:2) faster.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NvencGeneration {
    #[default]
    Turing,
    Ada,
    Blackwell,
}

/// [`Tools::max_bframes`] when the driver does not describe it.
pub const NOT_DESCRIBED: u32 = u32::MAX;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeResult {
    /// What the result is valid for: see [`cache_key`].
    pub key: String,
    /// A GPU did not answer in time: its encoders may be missing, though it has some. Looked at again at the next start
    /// of the daemon ([`cached_or_probe`]).
    #[serde(default)]
    pub partial: bool,
    pub adapters: Vec<Adapter>,
    pub encoders: Vec<EncoderProbe>,
}

impl ProbeResult {
    /// Whether `encoder` opened with this format on some GPU.
    pub fn supports(&self, encoder: &str, depth: u8, chroma: Chroma, hdr: bool) -> bool {
        self.encoders
            .iter()
            .filter(|e| e.id == encoder)
            .any(|e| e.formats.iter().any(|f| f.depth == depth && f.chroma == chroma && (!hdr || f.hdr)))
    }

    pub fn adapter_for(&self, vendor: Vendor, entry: &EncoderProbe) -> Option<&Adapter> {
        let index = entry.adapter?;
        self.adapters.iter().find(|a| a.vendor == vendor && a.index == index && !a.software)
    }

    /// Prefer a dedicated GPU among those that can handle both the format and the size.
    pub fn best(
        &self,
        encoder: &Encoder,
        (depth, chroma, hdr): (u8, Chroma, bool),
        size: (u32, u32),
    ) -> Option<&EncoderProbe> {
        self.encoders
            .iter()
            .filter(|e| {
                e.id == encoder.id
                    && e.takes(size)
                    && e.formats.iter().any(|f| f.depth == depth && f.chroma == chroma && (!hdr || f.hdr))
            })
            .min_by_key(|e| self.adapter_for(encoder.vendor, e).is_some_and(|a| a.integrated))
    }

    /// Whether `encoder` takes pictures of `size` on a GPU that has it (always when its driver does not say how large).
    pub fn fits(&self, encoder: &str, size: (u32, u32)) -> bool {
        self.encoders.iter().filter(|e| e.id == encoder && !e.formats.is_empty()).any(|e| e.takes(size))
    }

    /// The tools of `encoder` on the first GPU that has it, when its driver describes them.
    pub fn tools(&self, encoder: &str) -> Option<Tools> {
        self.encoders.iter().find(|e| e.id == encoder && !e.formats.is_empty()).and_then(|e| e.tools)
    }

    pub fn is_available(&self, encoder: &str) -> bool {
        self.encoders.iter().any(|e| e.id == encoder && !e.formats.is_empty())
    }
}

/// What a GPU's encoder can do for one codec, as its driver describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverCaps {
    pub family: Family,
    pub ten_bit: bool,
    /// The chroma subsamplings it accepts (4:2:0 always).
    pub chroma: Vec<Chroma>,
    /// The largest picture (width, height).
    pub max: (u32, u32),
    /// `None`: the driver does not describe them.
    pub tools: Option<Tools>,
}

impl DriverCaps {
    fn accepts(&self, format: &PixelFormatSpec) -> bool {
        (format.depth <= 8 || self.ten_bit) && self.chroma.contains(&format.chroma)
    }
}

/// What the probe needs from the OS and FFmpeg.
pub trait Prober {
    fn adapters(&self) -> Vec<Adapter>;
    /// Whether FFmpeg has `encoder` built in.
    fn built_in(&self, encoder: &Encoder) -> bool;
    /// The encoders of `adapter`'s GPU as its driver describes them, one entry per codec. `Err` when the driver cannot
    /// be asked.
    fn driver_caps(&self, adapter: &Adapter) -> Result<Vec<DriverCaps>, crate::driver_caps::CapsError>;
}

/// The GPUs an encoder can run on.
fn candidate_adapters<'a>(encoder: &Encoder, adapters: &'a [Adapter]) -> Vec<Option<&'a Adapter>> {
    match encoder.vendor {
        Vendor::None => vec![None],
        Vendor::Nvidia | Vendor::Amd | Vendor::Intel => {
            adapters.iter().filter(|a| !a.software && a.vendor == encoder.vendor).map(Some).collect()
        }
    }
}

/// The formats `caps` accepts, among those the registry declares.
fn described_formats(encoder: &Encoder, caps: &[DriverCaps]) -> Vec<FormatProbe> {
    let Some(caps) = caps.iter().find(|c| c.family == encoder.family) else {
        return Vec::new();
    };
    let uhd = caps.max.0 >= UHD.0 && caps.max.1 >= UHD.1;
    encoder
        .pixel_formats
        .iter()
        .filter(|f| caps.accepts(f))
        .map(|f| FormatProbe {
            depth: f.depth,
            chroma: f.chroma,
            uhd,
            // HDR10 is signalling on a 10-bit stream.
            hdr: encoder.hdr && f.depth >= 10,
        })
        .collect()
}

/// A software encoder: what the registry declares (`cargo xtask verify-registry` checks it against FFmpeg), at any
/// size.
fn declared_formats(encoder: &Encoder) -> Vec<FormatProbe> {
    encoder
        .pixel_formats
        .iter()
        .map(|f| FormatProbe { depth: f.depth, chroma: f.chroma, uhd: true, hdr: encoder.hdr && f.depth >= 10 })
        .collect()
}

/// What the answer of the probe depends on besides the machine: the way it probes (bump [`PROBE_REVISION`] when that
/// changes), the encoders it knows (the registry) and the FFmpeg they are built into. A new version of Vixeeny that
/// changes none of them keeps the cache.
pub fn identity() -> String {
    // FNV-1a: stable from one build to the next, unlike the standard hasher.
    let registry = crate::registry::REGISTRY
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    // SAFETY: a plain query of the linked library.
    let avcodec = unsafe { ffmpeg_next::ffi::avcodec_version() };
    format!("probe {PROBE_REVISION}, registry {registry:016x}, avcodec {avcodec}")
}

/// The way the probe works: bumped when a change of it must run it again everywhere.
pub const PROBE_REVISION: u32 = 6;

/// Which subset of encoders [`probe_scope`] inspects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeScope {
    /// Every hardware GPU and every built-in software encoder (the fast single-process path).
    All,
    /// Only the single hardware adapter at this index in `Prober::adapters()`, never touching any other GPU driver.
    Adapter(usize),
    /// Only software encoders, never loading any GPU driver.
    SoftwareOnly,
}

/// Probes every encoder. `version` is what the answer depends on besides the machine (see [`identity`]), part of the
/// cache key.
pub fn probe(registry: &Registry, prober: &dyn Prober, version: &str) -> ProbeResult {
    probe_scope(registry, prober, version, ProbeScope::All)
}

/// Probes the encoders selected by `scope`. Used by `--probe` both for the single-process fast path (`All`) and for
/// crash-isolated per-GPU fallback (`Adapter(i)` + `SoftwareOnly`).
pub fn probe_scope(registry: &Registry, prober: &dyn Prober, version: &str, scope: ProbeScope) -> ProbeResult {
    let adapters = prober.adapters();
    // One question per GPU, whatever the number of its encoders.
    let described: Vec<Result<Vec<DriverCaps>, crate::driver_caps::CapsError>> = adapters
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let ask = match scope {
                ProbeScope::All => true,
                ProbeScope::Adapter(target) => i == target,
                ProbeScope::SoftwareOnly => false,
            };
            if !ask || a.software || a.vendor == Vendor::None {
                Ok(Vec::new())
            } else {
                prober.driver_caps(a).inspect_err(|e| {
                    tracing::warn!("{}: the driver cannot describe its encoders ({e})", a.name);
                })
            }
        })
        .collect();
    let mut encoders = Vec::new();
    for encoder in registry.encoders() {
        if !prober.built_in(encoder) {
            continue;
        }
        let candidates: Vec<Option<&Adapter>> = match scope {
            ProbeScope::All => candidate_adapters(encoder, &adapters),
            ProbeScope::SoftwareOnly => {
                if encoder.vendor == Vendor::None {
                    vec![None]
                } else {
                    Vec::new()
                }
            }
            ProbeScope::Adapter(target) => {
                if encoder.vendor == Vendor::None {
                    Vec::new()
                } else {
                    adapters
                        .get(target)
                        .filter(|a| !a.software && a.vendor == encoder.vendor)
                        .map(|a| vec![Some(a)])
                        .unwrap_or_default()
                }
            }
        };
        for adapter in candidates {
            let formats = match adapter {
                None => declared_formats(encoder),
                Some(a) => match adapters.iter().position(|b| b == a).map(|i| &described[i]) {
                    Some(Ok(caps)) => described_formats(encoder, caps),
                    _ => Vec::new(),
                },
            };
            if !formats.is_empty() {
                let caps = adapter
                    .and_then(|a| adapters.iter().position(|b| b == a))
                    .and_then(|i| described[i].as_ref().ok())
                    .and_then(|caps| caps.iter().find(|c| c.family == encoder.family));
                encoders.push(EncoderProbe {
                    id: encoder.id.clone(),
                    adapter: adapter.map(|a| a.index),
                    formats,
                    tools: caps.and_then(|c| c.tools),
                    max: caps.map(|c| c.max).filter(|&(w, h)| w > 0 && h > 0),
                });
            }
        }
    }
    ProbeResult { key: cache_key(&adapters, version), adapters, encoders, partial: false }
}

/// Combines per-adapter and software-only [`ProbeResult`] parts into one complete result for `adapters`.
pub fn merge_results(adapters: Vec<Adapter>, version: &str, parts: Vec<ProbeResult>) -> ProbeResult {
    let mut encoders = Vec::new();
    let mut partial = false;
    for part in parts {
        encoders.extend(part.encoders);
        partial |= part.partial;
    }
    ProbeResult { key: cache_key(&adapters, version), adapters, encoders, partial }
}

/// The set {GPU, driver version, [`identity`]}: a new key means a new probe.
pub fn cache_key(adapters: &[Adapter], version: &str) -> String {
    let mut parts: Vec<String> = adapters
        .iter()
        .map(|a| {
            format!(
                "{:04x}:{:04x}:{}:{}:{}:{}",
                a.vendor_id, a.device_id, a.index, a.integrated, a.name, a.driver_version
            )
        })
        .collect();
    parts.sort();
    format!("vixeeny {version}; {}", parts.join("; "))
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("cannot start the probe: {0}")]
    Spawn(std::io::Error),
    #[error("the probe did not finish in time")]
    Timeout,
    #[error("the probe process failed ({0})")]
    Failed(String),
    #[error("unreadable probe output: {0}")]
    Output(String),
    #[error("cache: {0}")]
    Cache(String),
}

/// What the probe process prints.
pub fn to_toml(result: &ProbeResult) -> Result<String, ProbeError> {
    toml::to_string(result).map_err(|e| ProbeError::Output(e.to_string()))
}

pub fn from_toml(text: &str) -> Result<ProbeResult, ProbeError> {
    toml::from_str(text).map_err(|e| ProbeError::Output(e.to_string()))
}

/// Runs `<exe> --probe` and reads its output; the child is killed after `timeout`.
pub fn run_child(exe: &Path, timeout: Duration) -> Result<ProbeResult, ProbeError> {
    run_child_args(exe, &["--probe"], timeout)
}

/// Runs `<exe>` with `args` and reads a TOML [`ProbeResult`] from stdout; the child is killed after `timeout`.
fn run_child_args(exe: &Path, args: &[&str], timeout: Duration) -> Result<ProbeResult, ProbeError> {
    let mut child =
        Command::new(exe).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(ProbeError::Spawn)?;
    let mut stdout = child.stdout.take().ok_or_else(|| ProbeError::Failed("no stdout".into()))?;
    // The output ends when the child does: its reader wakes this thread then.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = tx.send(stdout.read_to_string(&mut text).map(|_| text));
    });
    let Ok(read) = rx.recv_timeout(timeout) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProbeError::Timeout);
    };
    let status = child.wait().map_err(ProbeError::Spawn)?;
    let text = read.map_err(|e| ProbeError::Output(e.to_string()))?;
    if !status.success() {
        return Err(ProbeError::Failed(status.to_string()));
    }
    from_toml(&text)
}

/// Runs the fast single-process probe first; if a broken GPU driver crashes or hangs it, falls back to probing each
/// hardware GPU in its own isolated child process (plus a driver-free software-only probe) so one faulty GPU/iGPU never
/// hides the healthy GPUs or software encoders.
pub fn run_isolated(
    exe: &Path,
    adapters: &[Adapter],
    version: &str,
    timeout: Duration,
) -> Result<ProbeResult, ProbeError> {
    match run_child(exe, timeout) {
        Ok(result) => Ok(result),
        Err(ProbeError::Spawn(e)) => Err(ProbeError::Spawn(e)),
        Err(first_err) => {
            tracing::warn!("hardware probe failed ({first_err}); isolating each GPU in its own process");
            // A GPU too slow to answer (Windows starting, a busy machine) may answer later; a driver that crashes the
            // probe crashes it every time.
            let late = std::sync::atomic::AtomicBool::new(false);
            let parts: Vec<ProbeResult> = std::thread::scope(|scope| {
                let hw_handles: Vec<_> = adapters
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| !a.software && a.vendor != Vendor::None)
                    .map(|(i, a)| {
                        let late = &late;
                        scope.spawn(move || {
                            let idx = i.to_string();
                            match run_child_args(exe, &["--probe", "--adapter", &idx], timeout) {
                                Ok(part) => Some(part),
                                Err(e) => {
                                    if matches!(e, ProbeError::Timeout) {
                                        late.store(true, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    tracing::warn!(
                                        "{}: hardware encoder probe failed ({e}); skipping this GPU",
                                        a.name
                                    );
                                    None
                                }
                            }
                        })
                    })
                    .collect();
                let sw_handle = scope.spawn(|| run_child_args(exe, &["--probe", "--software-only"], timeout));
                let mut out = Vec::new();
                for h in hw_handles {
                    if let Ok(Some(part)) = h.join() {
                        out.push(part);
                    }
                }
                if let Ok(Ok(sw)) = sw_handle.join() {
                    out.push(sw);
                }
                out
            });
            if parts.is_empty() {
                return Err(first_err);
            }
            let mut result = merge_results(adapters.to_vec(), version, parts);
            result.partial |= late.into_inner();
            Ok(result)
        }
    }
}

/// The cached result, when it was made for exactly `key`.
pub fn load_cache(path: &Path, key: &str) -> Option<ProbeResult> {
    let text = std::fs::read_to_string(path).ok()?;
    from_toml(&text).ok().filter(|r| r.key == key)
}

pub fn save_cache(path: &Path, result: &ProbeResult) -> Result<(), ProbeError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| ProbeError::Cache(e.to_string()))?;
    }
    vixeeny_common::paths::write_atomic(path, to_toml(result)?.as_bytes()).map_err(|e| ProbeError::Cache(e.to_string()))
}

/// What a probe in the cache that a GPU did not answer is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partial {
    /// It serves: somebody is waiting to record.
    Use,
    /// The GPUs are asked again: nobody is waiting.
    Retry,
}

/// The cache when it is current, else a fresh probe (`run`) which is then cached. `adapters` are the GPUs present now.
pub fn cached_or_probe(
    path: &Path,
    adapters: &[Adapter],
    version: &str,
    partial: Partial,
    run: impl FnOnce() -> Result<ProbeResult, ProbeError>,
) -> Result<ProbeResult, ProbeError> {
    let key = cache_key(adapters, version);
    if let Some(hit) = load_cache(path, &key)
        && (partial == Partial::Use || !hit.partial)
    {
        return Ok(hit);
    }
    let fresh = run()?;
    // A failed write must not lose the result.
    let _ = save_cache(path, &fresh);
    Ok(fresh)
}
