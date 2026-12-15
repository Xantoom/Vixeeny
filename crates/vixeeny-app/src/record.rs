// SPDX-License-Identifier: GPL-3.0-or-later
//! Screen recording: the capture stream feeds the recorder, on a thread of its own so the action loop keeps answering
//! the daemon. Frames are converted on the GPU when possible (see `try_gpu`), on the CPU otherwise; a recording films
//! the monitor under the cursor, a window or a zone of it, the replay the game's window alone.

use crate::toast::{Failed, Saved, Toast, failure_text};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::audio_rig::Rig;
use crate::widget_math::{Alert, FromWidget, Health};
use anyhow::Context;
use vixeeny_common::config::{self, Config};
use vixeeny_common::ipc::RecState;
use vixeeny_encode::audio::{AudioCodec, AudioTrackConfig};
use vixeeny_encode::clock::{Fps, Pacer};
use vixeeny_encode::cut::Reencode;
use vixeeny_encode::d3d_convert as d3d;
use vixeeny_encode::gpu::{Feed, GpuPipeline, HwFrame, Source as GpuSource};
use vixeeny_encode::probe::ProbeResult;
use vixeeny_encode::recorder::{FrameFormat, OutputContainer, RecordConfig, Recorder, Split, VideoFrame};
use vixeeny_encode::registry::Vendor;
use vixeeny_encode::registry::{Chroma, Container, Encoder, Family, Kind, PresetName, Registry};
use vixeeny_encode::replay;
use vixeeny_encode::validate::{self, Context as ValidateContext, Severity};

/// The capture stream, and what it hands over.
use vixeeny_capture::{CaptureError, VideoStream as Video};

/// How often a still screen gets its frame repeated (in batches: the encoder writes every slot since the last).
const TICK: Duration = Duration::from_millis(100);
/// Longer than this in a wait of the recording loop (which waits a [`TICK`] at most): the machine slept.
const SLEPT_NS: i64 = 5_000_000_000;

/// The time to leave out of a recording, `(from, to)`, when its loop's wait from `began` to `ended` lasted through a
/// sleep. Asked as soon as the wait ends, before what woke the loop goes to the recording: a frame or a tick told first
/// would fill the time away with repeated frames, then the pause would count it a second time and drop as long of what
/// follows.
fn slept(began: i64, ended: i64, paused: bool) -> Option<(i64, i64)> {
    (!paused && ended - began > SLEPT_NS).then_some((began, ended))
}

/// Leaves `(from, to)` out of the recording, as a pause would: pictures, sound and the frame pacing.
fn leave_out((from, to): (i64, i64), pacer: Option<&Pacer>, recorder: &Recorder, rig: &mut Option<Rig>) {
    tracing::info!("back after {} s away: left out of the recording", (to - from) / 1_000_000_000);
    if let Some(pacer) = pacer {
        pacer.pause(from);
        pacer.resume(to);
    }
    recorder.pause(from);
    if let Some(rig) = rig {
        rig.pause(from);
    }
    recorder.resume(to);
    if let Some(rig) = rig {
        rig.resume(to, recorder);
    }
}

enum Ctl {
    /// Writes the replay; `true`: then opens it in the video editor.
    Save(bool),
    TogglePause,
    Stop,
    /// Replay only: films the game's screen (`true`: a window of the game shows over it), or its window again.
    Screen(bool),
    /// Replay only: films the game's new window (its last one closed, or another shows in its place).
    Window(vixeeny_platform::WindowId),
    /// Replay only: writes the ring buffer to a temporary file and names the replay it would be saved as (zero RAM held
    /// while it waits for its save, up to 5 minutes).
    Park(Arc<Parked>),
}

/// A replay buffer written aside when its game closed: saved as a replay when asked for, deleted else.
#[derive(Debug)]
pub struct Parked {
    /// The temporary file.
    path: PathBuf,
    phase: Mutex<ParkPhase>,
    written: std::sync::Condvar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParkPhase {
    Writing,
    /// Written: the replay's name, chosen when its game closed.
    Written(PathBuf),
    Failed,
    /// Nobody wants it any more: deleted, or once written.
    Gone,
}

impl PartialEq for Parked {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Eq for Parked {}

impl Parked {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self { path, phase: Mutex::new(ParkPhase::Writing), written: std::sync::Condvar::new() })
    }

    fn phase(&self) -> std::sync::MutexGuard<'_, ParkPhase> {
        self.phase.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The writing ended: as `name` (the replay it would be saved as), or failed. A file nobody wants any more goes.
    fn finish(&self, name: Option<PathBuf>) {
        let mut phase = self.phase();
        if *phase == ParkPhase::Gone || name.is_none() {
            let _ = std::fs::remove_file(&self.path);
        }
        if *phase == ParkPhase::Writing {
            *phase = name.map_or(ParkPhase::Failed, ParkPhase::Written);
        }
        self.written.notify_all();
    }

    /// Nobody wants it: deleted now, or as soon as it is written.
    pub fn discard(&self) {
        let mut phase = self.phase();
        if *phase != ParkPhase::Writing {
            let _ = std::fs::remove_file(&self.path);
        }
        *phase = ParkPhase::Gone;
    }

    /// Waits if the temporary file is still being written, then returns its path without consuming it (so a reopened
    /// session of the same game can prepend it on save until it expires or is discarded).
    pub fn ready_path(&self) -> Option<PathBuf> {
        let mut phase = self.phase();
        while *phase == ParkPhase::Writing {
            phase = self.written.wait(phase).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        matches!(*phase, ParkPhase::Written(_)).then(|| self.path.clone())
    }

    /// Saves it as the replay it was named for, once written (the wait blocks): the path saved to.
    fn deliver(&self) -> anyhow::Result<PathBuf> {
        let mut phase = self.phase();
        while *phase == ParkPhase::Writing {
            phase = self.written.wait(phase).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let ParkPhase::Written(name) = std::mem::replace(&mut *phase, ParkPhase::Gone) else {
            anyhow::bail!("the replay of the closed game could not be kept");
        };
        if let Some(parent) = name.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(&self.path, &name).is_err() {
            // Another volume: copied, then the temporary file goes.
            let copied = std::fs::copy(&self.path, &name);
            let _ = std::fs::remove_file(&self.path);
            copied.with_context(|| format!("writing {}", name.display()))?;
        }
        Ok(name)
    }
}

/// Saves `parked` as a replay on a thread of its own, once written, then tells it or opens it in the video editor
/// (`edit`). The app does not end before.
pub fn save_parked(parked: Arc<Parked>, notice: &Config, edit: bool) {
    let saving = Saving::start();
    let told = notice.clone();
    let spawned = std::thread::Builder::new().name("replay-parked-save".into()).spawn(move || {
        let saved = parked.deliver();
        drop(saving);
        changed();
        match saved {
            Ok(path) if edit => crate::cut::open(&path),
            Ok(path) => crate::toast::notify(&told, &Toast::saved(Saved::Replay, path, 0)),
            Err(e) => replay_failed(&told, &e),
        }
    });
    if let Err(e) = spawned {
        replay_failed(notice, &anyhow::anyhow!("{e}"));
    }
}

/// Told each time a recording changes state (paused, resumed, ended): the app reports it then, instead of looking.
static ON_CHANGE: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// Sets what is told when a recording changes state (once per process).
pub fn on_change(f: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CHANGE.set(Box::new(f));
}

fn changed() {
    if let Some(f) = ON_CHANGE.get() {
        f();
    }
}

/// Replay files being written, each on a thread of its own: the app does not end before they are complete (a file cut
/// short does not play).
static SAVING: (std::sync::Mutex<usize>, std::sync::Condvar) = (std::sync::Mutex::new(0), std::sync::Condvar::new());

fn saves() -> std::sync::MutexGuard<'static, usize> {
    SAVING.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A replay file is being written.
pub fn saving() -> bool {
    *saves() > 0
}

/// One replay file being written, counted from its making to its drop.
struct Saving;

impl Saving {
    fn start() -> Self {
        *saves() += 1;
        Self
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        let done = {
            let mut count = saves();
            *count = count.saturating_sub(1);
            *count == 0
        };
        SAVING.1.notify_all();
        if done {
            changed();
        }
    }
}

/// Waits, when dropped, until the replay files being written are complete: the last thing the app does before it ends.
pub struct SavesDone;

impl Drop for SavesDone {
    fn drop(&mut self) {
        let mut count = saves();
        while *count > 0 {
            count = SAVING.1.wait(count).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

const IDLE: u8 = 0;
const RECORDING: u8 = 1;
const PAUSED: u8 = 2;

/// Sends to the recording's thread and wakes it: a still screen brings no frame to end its wait.
#[derive(Clone)]
struct Control {
    ctl: Sender<Ctl>,
    wake: Wake,
}

/// One item on the GPU frame channel: `None` only wakes the recording thread.
type GpuQueueItem = Option<(i64, HwFrame, QueuedSlot)>;

#[derive(Clone)]
enum Wake {
    Cpu(vixeeny_capture::StreamWaker),
    Gpu(std::sync::mpsc::SyncSender<GpuQueueItem>),
}

/// Reserves one slot in the GPU frame backlog so the capture sink skips GPU conversion when the encoder is behind.
struct QueuedSlot(Arc<AtomicUsize>);

impl QueuedSlot {
    fn try_acquire(queued: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        queued.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < limit).then_some(n + 1)).ok()?;
        Some(Self(Arc::clone(queued)))
    }
}

impl Drop for QueuedSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Pending control commands drained in one turn of `record_loop`, coalescing repeated target changes.
#[derive(Debug, Default, PartialEq, Eq)]
struct DrainedCtl {
    stop: bool,
    save: Option<bool>,
    toggle_pause: bool,
    screen: Option<bool>,
    window: Option<vixeeny_platform::WindowId>,
    park: Option<Arc<Parked>>,
}

fn drain_controls(ctl: &Receiver<Ctl>) -> DrainedCtl {
    let mut out = DrainedCtl::default();
    loop {
        match ctl.try_recv() {
            Ok(Ctl::Save(edit)) => out.save = Some(out.save.unwrap_or(false) | edit),
            Ok(Ctl::Screen(screen)) => out.screen = Some(screen),
            Ok(Ctl::Window(window)) => out.window = Some(window),
            Ok(Ctl::Park(parked)) => out.park = Some(parked),
            Ok(Ctl::TogglePause) => out.toggle_pause = !out.toggle_pause,
            Ok(Ctl::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                out.stop = true;
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
        }
    }
    out
}

impl Control {
    fn send(&self, ctl: Ctl) {
        let _ = self.ctl.send(ctl);
        match &self.wake {
            Wake::Cpu(waker) => waker.wake(),
            // A full queue wakes the thread anyway.
            Wake::Gpu(frames) => drop(frames.try_send(None)),
        }
    }
}

/// A running recording.
pub struct Handle {
    ctl: Control,
    /// The recording's files go once it ends (see [`Handle::discard`]).
    discard: Arc<std::sync::atomic::AtomicBool>,
    state: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
    reported: RecState,
}

impl Handle {
    pub fn pause_toggle(&self) {
        self.ctl.send(Ctl::TogglePause);
    }

    pub fn stop(&self) {
        self.ctl.send(Ctl::Stop);
    }

    /// Stops the recording and deletes its files, without a notification.
    pub fn discard(&self) {
        self.discard.store(true, Ordering::Release);
        self.ctl.send(Ctl::Stop);
    }

    /// Replay only: writes the buffer's last seconds to a new file.
    pub fn save(&self) {
        self.ctl.send(Ctl::Save(false));
    }

    /// Replay only: writes the buffer's last seconds to a new file, then opens it in the video editor.
    pub fn save_and_edit(&self) {
        self.ctl.send(Ctl::Save(true));
    }

    /// Replay only: films the game's screen (`true`, one of the game's windows shows over it) or its window alone.
    pub fn film_screen(&self, screen: bool) {
        self.ctl.send(Ctl::Screen(screen));
    }

    /// Replay only: films the game's new window, in place of the one it closed or hid.
    pub fn film_window(&self, window: vixeeny_platform::WindowId) {
        self.ctl.send(Ctl::Window(window));
    }

    /// Replay only: writes the ring buffer to `parked`'s temporary file before stopping (so RAM is freed while the
    /// footage from before the game closed can still be saved, for up to 5 minutes).
    pub fn park_to(&self, parked: Arc<Parked>) {
        self.ctl.send(Ctl::Park(parked));
    }

    /// Ends the session on a thread of its own, so the caller goes on at once: the encoder's last frames, a save asked
    /// before, are written meanwhile. The app ends only after (see [`SavesDone`]).
    pub fn end_aside(self) {
        let saving = Saving::start();
        // Not started: the closure is dropped here, and the session with it.
        let _ = std::thread::Builder::new().name("recording-end".into()).spawn(move || {
            drop(self);
            drop(saving);
        });
    }

    /// The session is over: its thread ended, or is ending (it tells the change just before).
    pub fn finished(&self) -> bool {
        self.state.load(Ordering::Acquire) == IDLE || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The state if it changed since the last call.
    pub fn changed(&mut self) -> Option<RecState> {
        let now = match self.state.load(Ordering::Acquire) {
            RECORDING => RecState::Recording,
            PAUSED => RecState::Paused,
            _ => RecState::Idle,
        };
        (now != self.reported).then(|| {
            self.reported = now;
            now
        })
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.ctl.send(Ctl::Stop);
            let _ = thread.join();
        }
    }
}

/// The audio settings with the recorded program in place of [`config::TARGET_SOURCE`]: the program in the foreground
/// now (the full-screen game). Without one (the desktop, Vixeeny itself), all the PC sound.
fn with_target(audio: &config::Audio) -> config::Audio {
    let mut audio = audio.clone();
    let wanted = |list: &[String]| list.iter().any(|s| s == config::TARGET_SOURCE);
    if !wanted(&audio.sources) && !audio.tracks.iter().any(|t| wanted(&t.sources)) {
        return audio;
    }
    let exe = vixeeny_platform::foreground_window()
        .ok()
        .flatten()
        .and_then(|w| w.exe_path)
        .and_then(|p| std::path::Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|exe| {
            let lower = exe.to_ascii_lowercase();
            !lower.starts_with("vixeeny") && lower != "explorer.exe"
        });
    let source = exe.map_or_else(|| "system".to_owned(), |exe| format!("app:{exe}"));
    tracing::debug!("the recorded program's sound: {source}");
    let swap = |list: &mut Vec<String>| {
        for s in list.iter_mut().filter(|s| *s == config::TARGET_SOURCE) {
            s.clone_from(&source);
        }
    };
    swap(&mut audio.sources);
    for track in &mut audio.tracks {
        swap(&mut track.sources);
    }
    audio
}

/// The encoder a profile asks for: its own, or the best detected one for `auto` that takes pictures of `size` and does
/// what `needs` says.
fn choose_encoder<'a>(
    registry: &'a Registry,
    profile: &config::Video,
    probe: Option<&ProbeResult>,
    size: (u32, u32),
    needs: validate::Needs,
) -> anyhow::Result<&'a Encoder> {
    // One this computer does not have (settings from another one, a graphics card changed): the best of its kind, as
    // the settings show.
    let missing = |probe: &ProbeResult| {
        registry.get(&profile.encoder).is_some_and(|e| e.kind != Kind::Software)
            && !probe.is_available(&profile.encoder)
    };
    if profile.encoder == "auto" || probe.is_some_and(missing) {
        let family = Family::from_name(&profile.auto_codec);
        // The kind the user chose: software never picks a GPU encoder.
        if profile.encoder_kind == "software" {
            return validate::pick_auto_for(registry, None, Some(size), family, needs).context("no encoder available");
        }
        return validate::pick_auto_for(registry, probe, Some(size), family, needs).context("no encoder available");
    }
    registry.get(&profile.encoder).with_context(|| format!("unknown encoder `{}`", profile.encoder))
}

/// The encoders that can write a cut part of `clip` again, best first: one of the clip's codec that its container takes
/// (the one the video settings record with when it is), then the software one of its family (a GPU encoder may be
/// busy).
pub fn reencoders(config: &Config, clip: &vixeeny_encode::cut::Clip) -> Vec<Reencode> {
    let Ok(registry) = Registry::builtin() else {
        return Vec::new();
    };
    let profile = &config.video;
    let probe = crate::probe::current(false).ok();
    let size = (clip.width & !1, clip.height & !1);
    let family = Family::from_name(&clip.codec);
    let needs = validate::Needs {
        container: clip.path.extension().and_then(|e| Container::from_setting(&e.to_string_lossy().to_lowercase())),
        chroma: Chroma::C420,
        hdr: clip.hdr,
    };
    let same_codec = |e: &&Encoder| family.is_none_or(|f| e.family == f);
    let chosen = choose_encoder(&registry, profile, probe.as_ref(), size, needs)
        .ok()
        .filter(|e| same_codec(e) && needs.met_by(e))
        .or_else(|| validate::pick_auto_for(&registry, probe.as_ref(), Some(size), family, needs).filter(same_codec))
        .or_else(|| validate::pick_auto_for(&registry, probe.as_ref(), Some(size), family, needs));
    let software =
        chosen.and_then(|chosen| registry.encoders().find(|e| e.family == chosen.family && e.kind == Kind::Software));
    let fps = clip.fps();
    let preset = PresetName::from_setting(&profile.preset).unwrap_or(PresetName::Balanced);
    let mut out: Vec<Reencode> = Vec::new();
    for encoder in chosen.into_iter().chain(software) {
        if out.iter().any(|r| r.encoder.id == encoder.id) {
            continue;
        }
        let custom = profile.preset == "custom" && encoder.id == profile.encoder;
        let tools = probe.as_ref().and_then(|p| p.tools(&encoder.id));
        let mut options = if custom {
            encoder.custom_options(&profile.params)
        } else {
            encoder.preset_options(preset, size, fps.max(1), tools)
        };
        encoder.fit_tools(
            &mut options,
            tools,
            custom || preset != PresetName::Performance,
            u64::from(size.0) * u64::from(size.1) * u64::from(fps.max(1)),
        );
        let depth = if clip.deep && encoder.supports_format(10, Chroma::C420) { 10 } else { 8 };
        encoder.fit_depth(&mut options, depth);
        out.push(Reencode::new(encoder.clone(), options.into_iter().collect(), depth));
    }
    out
}

/// What a copy of a part is written as, when it is not the clip as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reshape {
    pub family: Family,
    /// The picture's size, even (the clip's when it is not made smaller).
    pub size: (u32, u32),
    pub fps: u32,
    /// The video's ceiling, kbit/s, for a file that must stay under a size.
    pub cap_kbps: Option<u32>,
    /// Every track mixed into one AAC track at this bitrate.
    pub sound_kbps: Option<u32>,
}

/// The encoders that can write a copy of `clip` as `reshape` says, best first: the graphics card's of that codec, then
/// the processor's. The balanced profile: a copy is made once and kept.
pub fn share_reencoders(clip: &vixeeny_encode::cut::Clip, reshape: &Reshape) -> Vec<Reencode> {
    let Ok(registry) = Registry::builtin() else {
        return Vec::new();
    };
    let probe = crate::probe::current(false).ok();
    let size = reshape.size;
    let hardware = probe.as_ref().and_then(|p| {
        registry
            .encoders()
            .filter(|e| e.kind == Kind::Hardware && e.family == reshape.family)
            .filter(|e| p.supports(&e.id, 8, Chroma::C420, false) && p.fits(&e.id, size))
            .min_by_key(|e| e.vendor.preference())
    });
    let software = registry.encoders().find(|e| e.family == reshape.family && e.kind == Kind::Software);
    let mut out = Vec::new();
    for encoder in hardware.into_iter().chain(software) {
        let tools = probe.as_ref().and_then(|p| p.tools(&encoder.id));
        let mut options = encoder.preset_options(PresetName::Balanced, size, reshape.fps.max(1), tools);
        let pixel_rate = u64::from(size.0) * u64::from(size.1) * u64::from(reshape.fps.max(1));
        encoder.fit_tools(&mut options, tools, true, pixel_rate);
        // H.264 is shared in 8 bits: what every player reads.
        let depth = if reshape.family != Family::H264 && clip.deep && encoder.supports_format(10, Chroma::C420) {
            10
        } else {
            8
        };
        encoder.fit_depth(&mut options, depth);
        if let Some(kbps) = reshape.cap_kbps {
            encoder.cap_rate(&mut options, kbps);
        }
        out.push(Reencode::new(encoder.clone(), options.into_iter().collect(), depth).reshaped(
            clip,
            size,
            reshape.fps,
            reshape.sound_kbps,
        ));
    }
    out
}

fn parse_split(mode: &str) -> Split {
    // `off`, `size:<MB>` or `duration:<minutes>`.
    match mode.split_once(':') {
        // 0 would start a new file at every key frame.
        Some(("size", mb)) => mb
            .parse::<u64>()
            .ok()
            .filter(|mb| *mb > 0)
            .map_or(Split::Off, |mb| Split::Bytes(mb.saturating_mul(1 << 20))),
        Some(("duration", min)) => min
            .parse::<u64>()
            .ok()
            .filter(|m| *m > 0)
            .map_or(Split::Off, |m| Split::Duration(Duration::from_secs(m.saturating_mul(60)))),
        _ => Split::Off,
    }
}

type Namer = Box<dyn FnMut(u32) -> PathBuf + Send>;
type SaveNamer = Box<dyn FnMut() -> anyhow::Result<PathBuf> + Send>;

/// Everything decided before the capture starts.
struct Plan {
    config: RecordConfig,
    monitor: vixeeny_platform::MonitorInfo,
    /// Replay only: the game's window, filmed alone (not what covers it, nor the desktop when the user switches away).
    /// `None`: the whole monitor.
    window: Option<vixeeny_platform::WindowId>,
    cursor: bool,
    /// Vixeeny's own windows in the pictures (the recording's or the replay's setting).
    own_windows: bool,
    /// Frames are captured as scRGB half floats: the monitor shows HDR, and the profile keeps it or the GPU path tone
    /// maps it.
    hdr: bool,
    namer: Namer,
    /// Replay only: the path of the next save.
    save_as: Option<SaveNamer>,
    /// Frames are converted on the GPU on this device (see `try_gpu`).
    gpu: Option<GpuParts>,
    audio: Vec<vixeeny_audio::TrackPlan>,
    /// Filter the microphone sources (`[audio] mic_noise_reduction`).
    mic_denoise: bool,
    /// The widget to show.
    widget: Option<vixeeny_common::config::RecordingWidget>,
    /// The folder the files go to (the disk the widget watches).
    folder: Option<PathBuf>,
    /// The settings, for the notifications that end a session.
    notice: Config,
}

struct GpuParts {
    pipeline: Arc<GpuPipeline>,
    device: d3d::Device,
    context: d3d::DeviceContext,
}

/// Keeps the D3D11 device alive for the length of the recording.
struct KeepAlive {
    _parts: Option<GpuParts>,
}

// SAFETY: the device is free-threaded and multithread protected; the value is only held, never used, by the recording
// thread.
unsafe impl Send for KeepAlive {}

/// The D3D11 device of the encoder's GPU, made on a thread of its own while the rest of the recording is planned: it
/// takes longer than all the rest (110 to 160 ms).
struct MadeDevice(Result<(d3d::Device, d3d::DeviceContext), vixeeny_platform::d3d::D3dError>);

// SAFETY: a D3D11 device is free-threaded (and multithread protected): made on one thread, it is used on another.
unsafe impl Send for MadeDevice {}

/// The encoder's GPU; a software encoder takes the default one.
fn vendor_of(encoder: &Encoder) -> Option<u32> {
    match encoder.vendor {
        Vendor::Nvidia => Some(0x10de),
        Vendor::Amd => Some(0x1002),
        Vendor::Intel => Some(0x8086),
        Vendor::None => None,
    }
}

/// The GPU path: the video processor converts the captured textures; NVENC / AMF read them as they are, QSV through a
/// QSV view, software encoders get them downloaded (4:2:0 only). `None` (with the reason logged) when the encoder or
/// the machine cannot do it: the CPU path then records.
fn try_gpu(
    encoder: &Encoder,
    config: &RecordConfig,
    source: GpuSource,
    made: Option<JoinHandle<MadeDevice>>,
    gpu_at: Option<(u32, usize)>,
) -> Option<GpuParts> {
    let feed = vixeeny_encode::gpu::feed(encoder)?;
    // 4:2:2 and 4:4:4 come back packed from the GPU, for a software encoder to unpack.
    if std::env::var_os("VIXEENY_NO_GPU").is_some()
        || (config.chroma != Chroma::C420 && feed != Feed::Download)
        || !matches!(config.depth, 8 | 10)
    {
        return None;
    }
    let made = std::cell::Cell::new(made.and_then(|thread| thread.join().ok()).map(|m| m.0));
    let build = |feed: Feed| {
        let device = made.take().unwrap_or_else(|| d3d::create_device_at(gpu_at));
        let device = device.map_err(|source| vixeeny_encode::recorder::RecordError::Gpu { what: "device", source });
        device.and_then(|(device, context)| {
            GpuPipeline::new(
                &device,
                &context,
                source,
                config.output_size,
                config.fps,
                config.hdr,
                config.depth == 10 || config.hdr,
                config.chroma,
                feed,
            )
            .map(|pipeline| GpuParts { pipeline: Arc::new(pipeline), device, context })
        })
    };
    // QSV surfaces need a texture array the driver may refuse: the frames are then downloaded (QSV takes NV12 / P010
    // from memory), still converted on the GPU.
    let built = build(feed).or_else(|e| {
        if feed == Feed::Qsv {
            tracing::warn!("QSV surfaces unavailable ({e}); downloading the frames");
            build(Feed::Download)
        } else {
            Err(e)
        }
    });
    match built {
        Ok(parts) => Some(parts),
        Err(e) => {
            tracing::warn!("GPU recording path unavailable, using the CPU path: {e}");
            None
        }
    }
}

/// What a recording films.
#[derive(Debug, Clone)]
pub enum Film {
    /// The screen under the pointer.
    Screen,
    /// One window alone, not what covers it.
    Window(vixeeny_platform::WindowInfo),
    /// A part of the desktop (physical pixels), on the screen that holds its middle.
    Zone(vixeeny_platform::PhysicalRect),
}

/// The middle of `rect`.
fn middle(rect: &vixeeny_platform::PhysicalRect) -> (i32, i32) {
    (rect.x + (rect.width / 2) as i32, rect.y + (rect.height / 2) as i32)
}

/// The plan of the replay of `game`, or of a recording of `film`.
fn plan(
    config: &Config,
    allow_gpu: bool,
    game: Option<&vixeeny_platform::WindowInfo>,
    film: &Film,
) -> anyhow::Result<Plan> {
    vixeeny_platform::ensure_dpi_aware();
    let replay = game.is_some();
    let monitors = vixeeny_platform::monitors()?;
    let window = game.or(match film {
        Film::Window(window) => Some(window),
        _ => None,
    });
    // The window's monitor, the zone's, or the one under the cursor.
    let (x, y) = match (window, film) {
        (Some(w), _) => middle(&w.rect),
        (None, Film::Zone(zone)) => middle(zone),
        _ => vixeeny_platform::cursor_position()?,
    };
    let monitor =
        vixeeny_platform::monitor_at(&monitors, x, y).or_else(|| monitors.first()).context("no monitor")?.clone();
    // The zone in the monitor's picture; what is past its edges is not filmed.
    let zone = match film {
        Film::Zone(zone) if window.is_none() => {
            let part = zone.intersection(&monitor.rect).context("the zone is on no screen")?;
            anyhow::ensure!(part.width >= 2 && part.height >= 2, "the zone is too small");
            Some(((part.x - monitor.rect.x) as u32, (part.y - monitor.rect.y) as u32, part.width, part.height))
        }
        _ => None,
    };
    let source = match (window, zone) {
        (Some(w), _) if w.rect.width >= 2 && w.rect.height >= 2 => (w.rect.width, w.rect.height),
        (_, Some((_, _, w, h))) => (w & !1, h & !1),
        _ => (monitor.rect.width, monitor.rect.height),
    };

    // The replay records with its own video settings, or the videos' (see `Config::replay_video`).
    let replay_video = replay.then(|| config.replay_video());
    let profile = replay_video.as_ref().unwrap_or(&config.video);
    let registry = Registry::builtin().context("codec registry")?;
    let probe = crate::probe::current(false).ok();
    let ctx = ValidateContext { registry: &registry, source, probe: probe.as_ref() };
    let issues = validate::validate(profile, &ctx);
    if let Some(issue) = issues.iter().find(|i| i.severity == Severity::Error) {
        anyhow::bail!("the video profile is not valid: {issue:?}");
    }
    let crop = validate::aspect(&profile.aspect);
    let (_, _, cw, ch) = validate::center_crop(source, crop);
    let (w, h) = validate::output_size(&profile.resolution, (cw, ch)).context("bad resolution")?;
    let output_size = (w.max(2) & !1, h.max(2) & !1);
    let keeps_hdr = monitor.hdr.is_some() && matches!(profile.hdr.as_str(), "keep_hdr" | "hdr");
    let needs = validate::Needs::of(profile, keeps_hdr);
    let encoder = choose_encoder(&registry, profile, probe.as_ref(), output_size, needs)?.clone();
    // The GPU the probe found able to do it: with two of one vendor, not always the first.
    let on_gpu = probe
        .as_ref()
        .and_then(|p| p.best(&encoder.id, (if keeps_hdr { 10 } else { 8 }, needs.chroma, keeps_hdr), output_size));
    let index = on_gpu.and_then(|e| e.adapter).unwrap_or(0);
    let gpu_at = vendor_of(&encoder).map(|vendor| (vendor, index as usize));
    // The replay runs beside a game: without a hardware encoder, none.
    if replay && encoder.kind == Kind::Software {
        anyhow::bail!("the replay needs a hardware encoder");
    }
    let made = (allow_gpu && vixeeny_encode::gpu::feed(&encoder).is_some())
        .then(|| {
            std::thread::Builder::new()
                .name("encoder-device".into())
                .spawn(move || MadeDevice(d3d::create_device_at(gpu_at)))
                .ok()
        })
        .flatten();

    let container = OutputContainer::from_setting(&profile.container)
        .with_context(|| format!("unknown container `{}`", profile.container))?;
    let chroma = match profile.chroma.as_str() {
        "444" => Chroma::C444,
        "422" => Chroma::C422,
        _ => Chroma::C420,
    };
    let preset = PresetName::from_setting(&profile.preset).unwrap_or(PresetName::Balanced);
    // As the settings show it: a rate from another machine or an older list is the offered one nearest to it.
    let fps = validate::recording_fps(profile.fps, vixeeny_platform::max_refresh_hz());
    // What that GPU's encoder has: B-frames, look-ahead, temporal AQ, its speed.
    let tools = on_gpu.and_then(|e| e.tools);
    let mut options = if profile.preset == "custom" {
        encoder.custom_options(&profile.params)
    } else {
        encoder.preset_options(preset, output_size, fps, tools)
    };
    encoder.fit_tools(
        &mut options,
        tools,
        profile.preset == "custom" || preset != PresetName::Performance,
        u64::from(output_size.0) * u64::from(output_size.1) * u64::from(fps),
    );
    // An SDR monitor has nothing to preserve: such a recording stays SDR.
    let hdr = keeps_hdr;
    let depth = validate::depth(&encoder, chroma, hdr, probe.as_ref());
    encoder.fit_depth(&mut options, depth);
    let options: Vec<(String, String)> = options.into_iter().collect();
    let (mut audio, unknown) = vixeeny_audio::plan_tracks(&with_target(&profile.audio));
    for name in unknown {
        tracing::warn!("unknown audio source `{name}` ignored");
    }
    let audio_codec = AudioCodec::from_setting(&profile.audio.codec, container, encoder.family)
        .with_context(|| format!("unknown audio codec `{}`", profile.audio.codec))?;
    match profile.audio.channels.as_str() {
        "mono" => {
            for track in &mut audio {
                track.channels = 1;
            }
        }
        // Surround keeps what the sources have: 5.1 as 5.1, 7.1 as 7.1.
        "surround" | "5.1" | "7.1" if audio_codec.surround_in(container) => {
            vixeeny_audio::assign_channels(&mut audio, 8, vixeeny_audio::source_channels);
        }
        _ => {}
    }
    let audio_configs = audio
        .iter()
        .map(|t| AudioTrackConfig {
            title: t.title.clone(),
            codec: audio_codec,
            bitrate_kbps: profile.audio.bitrate_kbps,
            vbr: profile.audio.vbr,
            channels: t.channels,
        })
        .collect();
    // A recording keeps no replay ring.
    let storage = if replay { replay_storage(config, &encoder, output_size) } else { replay::Storage::Ram };
    let mut record = RecordConfig {
        options,
        container,
        output_size,
        crop,
        zone,
        fps: Fps::whole(fps),
        depth,
        chroma,
        hdr,
        peak_nits: monitor.hdr.map_or(1000.0, |h| h.peak_nits),
        sdr_white_nits: monitor.hdr.map_or(203.0, |h| h.sdr_white_nits),
        split: if replay { Split::Off } else { parse_split(&profile.split.mode) },
        // Constant frame rate: what every editor and player expects (the variable rate of older settings is no longer
        // offered).
        vfr: false,
        // A replay starts on a key frame: one every second keeps the cut within a second.
        keyframe_seconds: if replay { 1.0 } else { 2.0 },
        queue: 8,
        audio: audio_configs,
        gpu: None,
        encoder,
        // The moments after the shortcut are kept as well.
        replay_seconds: replay.then(|| replay::clamp_seconds(config.replay.duration_seconds) + config.replay.after()),
        replay_storage: storage,
        files: !replay,
        buffers: Default::default(),
    };
    let extension = container.extension();
    // Compute the output file while `encoder-device` initializes in parallel on its background thread.
    let first_file = if replay {
        None
    } else {
        Some(output_file(config, None, window, &monitor, Some(&monitors), output_size, extension)?)
    };
    // An HDR monitor is captured as it is on the GPU path, which keeps it or tone maps it as the screenshots are;
    // without it, a recording to SDR leaves the conversion to Windows.
    let levels = monitor
        .hdr
        .map(|h| vixeeny_encode::card_hdr::Levels { sdr_white_nits: h.sdr_white_nits, peak_nits: h.peak_nits });
    // The captured textures: the whole monitor for a zone, cut from it.
    let texture = if zone.is_some() { (monitor.rect.width, monitor.rect.height) } else { source };
    let gpu = if allow_gpu {
        try_gpu(&record.encoder, &record, GpuSource { size: source, texture, hdr: levels }, made, gpu_at)
    } else {
        None
    };
    let capture_hdr = if gpu.is_some() { levels.is_some() } else { hdr };
    {
        record.gpu = gpu.as_ref().map(|g| Arc::clone(&g.pipeline));
    }

    // The replay's folder is made when the replay starts (not before it is ever used).
    let mut folder = replay
        .then(|| vixeeny_common::paths::ready_dir(&config.paths.replays, vixeeny_common::paths::DEFAULT_REPLAYS))
        .flatten();
    let (namer, save_as): (Namer, Option<SaveNamer>) = if replay {
        let config = config.clone();
        let monitor = monitor.clone();
        // Named after its game, as it was at the start: at the save, another window may be in front, or the game gone.
        let game = game.cloned();
        let save: SaveNamer =
            Box::new(move || output_file(&config, game.as_ref(), None, &monitor, None, output_size, extension));
        (Box::new(|_| PathBuf::new()), Some(save))
    } else {
        let first = first_file.unwrap_or_default();
        folder = first.parent().map(PathBuf::from);
        let namer = Box::new(move |part: u32| {
            if part == 0 {
                return first.clone();
            }
            let raw_stem = first.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
            let suffix_part = format!("_part{}", part + 1);
            let max_base = vixeeny_common::naming::MAX_NAME_CHARS.saturating_sub(suffix_part.len() + 6);
            let stem: String = raw_stem.chars().take(max_base).collect();
            // A file of that name already there is not written over.
            (1u32..)
                .map(|n| {
                    let dup = if n == 1 { String::new() } else { format!(" ({n})") };
                    first.with_file_name(format!("{stem}{suffix_part}{dup}.{extension}"))
                })
                .find(|path| !path.exists())
                .unwrap_or_default()
        });
        (namer, None)
    };
    Ok(Plan {
        config: record,
        monitor,
        window: window.map(|w| w.id),
        cursor: profile.show_cursor,
        own_windows: profile.show_own_windows,
        hdr: capture_hdr,
        namer,
        save_as,
        gpu,
        audio,
        mic_denoise: profile.audio.mic_noise_reduction,
        widget: (config.recording_widget.enabled && !replay).then(|| config.recording_widget.clone()),
        folder,
        notice: config.clone(),
    })
}

/// A new file in the videos folder, or the replays folder for a replay of `game`, named by the user's template; a
/// recording of a `filmed` window is named after its application.
fn output_file(
    config: &Config,
    game: Option<&vixeeny_platform::WindowInfo>,
    filmed: Option<&vixeeny_platform::WindowInfo>,
    monitor: &vixeeny_platform::MonitorInfo,
    monitors: Option<&[vixeeny_platform::MonitorInfo]>,
    size: (u32, u32),
    extension: &str,
) -> anyhow::Result<PathBuf> {
    let (folder, fallback, per_app, naming, action) = if game.is_some() {
        (
            &config.paths.replays,
            vixeeny_common::paths::DEFAULT_REPLAYS,
            config.paths.per_app_subfolder.replays,
            &config.paths.naming.replays,
            // The game is named as a window is: it is the replay's, wherever it is now.
            vixeeny_common::ipc::ActionId::CaptureWindow,
        )
    } else {
        (
            &config.paths.videos,
            vixeeny_common::paths::DEFAULT_VIDEOS,
            config.paths.per_app_subfolder.videos,
            &config.paths.naming.videos,
            if filmed.is_some() {
                vixeeny_common::ipc::ActionId::CaptureWindow
            } else {
                vixeeny_common::ipc::ActionId::RecordToggle
            },
        )
    };
    let dir = vixeeny_common::paths::ready_dir(folder, fallback).context("cannot make the videos folder")?;
    let monitors = match monitors {
        Some(list) => list.to_vec(),
        None => vixeeny_platform::monitor_layout()?,
    };
    let now = vixeeny_platform::local_time();
    let snapshot = crate::still::Snapshot {
        monitors: monitors.clone(),
        cursor: vixeeny_platform::cursor_position()?,
        foreground: match game.or(filmed) {
            Some(window) => Some(window.clone()),
            None => vixeeny_platform::foreground_window()?,
        },
        zone: None,
    };
    let destination = crate::still::Destination {
        keep_copy: true,
        dir: &dir,
        template: &naming.template,
        per_app_subfolder: per_app,
        use_foreground_app: true,
        app_names: &config.paths.app_names,
        now: &now,
        after_save: None,
    };
    let vars = vixeeny_common::naming::Vars {
        app: crate::still::app_name(action, &snapshot, &destination, &vixeeny_platform::exe_metadata),
        title: game
            .or(filmed)
            .map(|w| vixeeny_common::naming::sanitize(&w.title))
            .filter(|t| t != "Vixeeny")
            .unwrap_or_default(),
        date: now.date(),
        time: now.time(),
        millis: now.millisecond,
        width: size.0,
        height: size.1,
        monitor: monitors.iter().position(|m| m.id == monitor.id).map_or_else(String::new, |i| (i + 1).to_string()),
    };
    Ok(vixeeny_common::naming::output_path(
        destination.dir,
        destination.per_app_subfolder,
        destination.template,
        &vars,
        extension,
        std::path::Path::exists,
    ))
}

/// Starts a recording on its own thread; fails early (bad profile, no encoder, no capture) so the caller can tell the
/// user. The GPU path is tried first; if it cannot start, the same recording starts on the CPU path.
pub fn start(config: &Config, film: &Film) -> anyhow::Result<Handle> {
    start_session(config, None, film, None)
}

/// Starts the replay buffer for `game`'s window: the same encoder, nothing written until a save. When `prefix` is
/// provided (from the same game having closed/crashed within the last 5 minutes), saves prepend the tail of that parked
/// clip until the new buffer covers the full replay duration.
pub fn start_replay(
    config: &Config,
    game: &vixeeny_platform::WindowInfo,
    prefix: Option<Arc<Parked>>,
) -> anyhow::Result<Handle> {
    start_session(config, Some(game), &Film::Screen, prefix)
}

fn start_session(
    config: &Config,
    game: Option<&vixeeny_platform::WindowInfo>,
    film: &Film,
    prefix: Option<Arc<Parked>>,
) -> anyhow::Result<Handle> {
    let started = std::time::Instant::now();
    let first = plan(config, true, game, film)?;
    let planned = started.elapsed();
    let handle = if first.gpu.is_none() {
        launch(first, prefix)?
    } else {
        match launch(first, prefix.clone()) {
            Ok(handle) => handle,
            Err(e) => {
                tracing::warn!("GPU recording failed to start ({e:#}); using the CPU path");
                launch(plan(config, false, game, film)?, prefix)?
            }
        }
    };
    tracing::info!("capturing {:?} after the shortcut reached the app (planned in {planned:?})", started.elapsed());
    Ok(handle)
}

/// What the widget's warning sign watches during a recording.
struct Watch {
    folder: Option<PathBuf>,
    disk_percent: u8,
    lang: vixeeny_common::i18n::Lang,
    gpu_lost: Arc<AtomicU64>,
}

/// The free space is read again each time this much more has been written (64 MB: about 10 s of a high-quality 1440p
/// recording), not on a clock.
const DISK_EVERY_BYTES: u64 = 64 << 20;

/// Tells the widget when the [`Health`] of the recording changes.
struct Watcher {
    watch: Watch,
    health: Health,
    shown: (Alert, String),
    /// The frames lost when last counted.
    lost: Option<u64>,
    /// The bytes written when the free space was last read.
    measured: Option<u64>,
    /// When the frames lost changed, and their count since: what a replay's saved seconds lost.
    losses: std::collections::VecDeque<(i64, u64)>,
    /// The count before the first change kept: at the start, then that of the last change forgotten.
    floor: u64,
}

/// The changes of the frames lost a replay remembers (older ones are forgotten first).
const LOSSES_KEPT: usize = 64;

impl Watcher {
    fn new(watch: Watch) -> Self {
        Self {
            watch,
            health: Health::default(),
            shown: (Alert::None, String::new()),
            lost: None,
            measured: None,
            losses: std::collections::VecDeque::new(),
            floor: 0,
        }
    }

    /// The alert, when it changed since the last call. Only what changed is looked at again: the frames lost (three
    /// counters, `dropped` the capture's), the free space once enough more is written.
    fn check(&mut self, recorder: &Recorder, dropped: u64, now_ns: i64) -> Option<(Alert, String)> {
        let stats = recorder.stats();
        let lost = stats.queue_dropped.load(Ordering::Relaxed) + self.watch.gpu_lost.load(Ordering::Relaxed) + dropped;
        let written = stats.written.load(Ordering::Relaxed);
        let disk_due = self.watch.disk_percent > 0
            && self.measured.is_none_or(|at| written.saturating_sub(at) >= DISK_EVERY_BYTES);
        if self.lost == Some(lost) && !disk_due {
            return None;
        }
        self.count(lost, now_ns);
        self.health.lost_frames = lost;
        if disk_due {
            self.measured = Some(written);
            self.health.disk = self.watch.folder.as_deref().and_then(vixeeny_platform::machine::disk_space);
        }
        let alert = self.health.alert(self.watch.disk_percent, self.watch.lang);
        if alert == self.shown {
            return None;
        }
        if alert.0 > self.shown.0 {
            tracing::info!("recording alert: {:?}", alert.0);
        }
        self.shown = alert.clone();
        Some(alert)
    }

    /// Notes the frames lost so far, `lost`, at `now_ns`.
    fn count(&mut self, lost: u64, now_ns: i64) {
        match self.lost {
            None => self.floor = lost,
            Some(before) if before != lost => {
                if self.losses.len() == LOSSES_KEPT
                    && let Some((_, forgotten)) = self.losses.pop_front()
                {
                    self.floor = forgotten;
                }
                self.losses.push_back((now_ns, lost));
            }
            Some(_) => {}
        }
        self.lost = Some(lost);
    }

    /// The frames lost since `since_ns` (at most: from the oldest change kept, when `since_ns` is before it).
    fn lost_since(&self, since_ns: i64) -> u64 {
        let before = self.losses.iter().rev().find(|(t, _)| *t <= since_ns).map_or(self.floor, |(_, n)| *n);
        self.lost.unwrap_or(0).saturating_sub(before)
    }

    /// The disk is under the alert's share of free space.
    fn disk_low(&self) -> bool {
        self.health.disk_low(self.watch.disk_percent)
    }
}

/// Frames the GPU sink may queue for the recording thread.
const GPU_BACKLOG: usize = 4;

/// The recording's clock where frames arrive (capture times are on the OS clock, the recording's from its `origin`).
/// Rejects frames until `reading` is set so nothing is read back or converted while the encoder is still opening.
struct ClockGate {
    pacer: Pacer,
    origin: i64,
    reading: Arc<AtomicBool>,
}

impl vixeeny_capture::Gate for ClockGate {
    fn wanted(&self, time_ns: i64) -> bool {
        self.reading.load(Ordering::Acquire) && self.pacer.wanted((time_ns - self.origin).max(0))
    }

    fn taken(&self, time_ns: i64) {
        self.pacer.taken((time_ns - self.origin).max(0));
    }
}

fn launch(plan: Plan, prefix: Option<Arc<Parked>>) -> anyhow::Result<Handle> {
    // What anyone looking into a recording needs first (no file name: it is the user's).
    let c = &plan.config;
    let options: Vec<String> = c.options.iter().map(|(k, v)| format!("{k}={v}")).collect();
    tracing::info!(
        "{} {}x{} at {}/{} fps with {} ({}-bit {:?}{}, {:?}, {}{}): {}",
        if c.replay_seconds.is_some() { "replay" } else { "recording" },
        c.output_size.0,
        c.output_size.1,
        c.fps.num,
        c.fps.den,
        c.encoder.id,
        c.depth,
        c.chroma,
        if c.hdr { ", HDR" } else { "" },
        c.container,
        if plan.gpu.is_some() { "GPU frames" } else { "CPU frames" },
        if plan.window.is_some() { ", one window" } else { "" },
        options.join(" ")
    );
    // Vixeeny's own windows in the pictures while it runs, when the settings want them.
    let own_windows = plan.own_windows.then(vixeeny_platform::own_windows::InCaptures::new);
    // The recording's time zero: video and audio timestamps are relative to it.
    let origin = vixeeny_platform::monotonic_ns();
    // Frames the GPU path could not hand over: lost, like those the encoder refuses.
    let gpu_lost = Arc::new(AtomicU64::new(0));
    // Set once the recording thread reads the frames: the capture starts before the encoder is open, and what comes in
    // the meantime is not lost from the recording.
    let reading = Arc::new(AtomicBool::new(false));
    // The frames the recording's clock would drop are neither read nor converted.
    let pacer = (!plan.config.vfr).then(|| Pacer::new(plan.config.fps));
    let pacing = || {
        pacer.as_ref().map(|pacer| vixeeny_capture::Pacing {
            fps: (plan.config.fps.num, plan.config.fps.den),
            gate: Arc::new(ClockGate { pacer: pacer.clone(), origin, reading: Arc::clone(&reading) }),
        })
    };
    // Full-screen games spawn transient popups at launch and follow in-game pages explicitly: keep secondary windows
    // off for replays, on for manual desktop window recordings.
    let secondary_windows = plan.save_as.is_none();
    let (stream, gpu_frames) = {
        let screen = vixeeny_capture::StreamTarget::Monitor(plan.monitor.clone());
        let target = match plan.window {
            Some(window) => window_or_its_screen(window, &screen),
            None => screen,
        };
        let (stream, gpu_frames) = match &plan.gpu {
            None => (
                vixeeny_capture::VideoStream::start_capture(
                    &target,
                    plan.cursor,
                    plan.hdr,
                    secondary_windows,
                    None,
                    pacing(),
                )?,
                None,
            ),
            Some(gpu) => {
                // One extra slot so a wake (`None`) never competes with `GPU_BACKLOG` frames.
                let (tx, rx) = std::sync::mpsc::sync_channel::<GpuQueueItem>(GPU_BACKLOG + 1);
                let wake = tx.clone();
                let pipeline = Arc::clone(&gpu.pipeline);
                let lost = Arc::clone(&gpu_lost);
                let reading = Arc::clone(&reading);
                let gpu_queued = Arc::new(AtomicUsize::new(0));
                let (crop, zone) = (plan.config.crop, plan.config.zone);
                let sink: vixeeny_capture::TextureSink = Box::new(move |texture, content, time_ns| {
                    if !reading.load(Ordering::Acquire) {
                        return false;
                    }
                    // Skip GPU conversion when the encoder queue is already full: avoids piling extra GPU work onto a
                    // busy card (for example during game launch shader compilation).
                    let Some(slot) = QueuedSlot::try_acquire(&gpu_queued, GPU_BACKLOG) else {
                        lost.fetch_add(1, Ordering::Relaxed);
                        return false;
                    };
                    let (left, top, width, height) = validate::crop_rect(content, zone, crop);
                    let rect = d3d::Rect {
                        left: left as i32,
                        top: top as i32,
                        right: (left + width) as i32,
                        bottom: (top + height) as i32,
                    };
                    // A refused conversion (pool exhausted, GPU busy) is a dropped frame.
                    let sent = pipeline
                        .convert(texture, rect)
                        .is_ok_and(|frame| tx.try_send(Some((time_ns, frame, slot))).is_ok());
                    if !sent {
                        lost.fetch_add(1, Ordering::Relaxed);
                    }
                    sent
                });
                let capture =
                    vixeeny_capture::GpuCapture { device: gpu.device.clone(), context: gpu.context.clone(), sink };
                (
                    vixeeny_capture::VideoStream::start_capture(
                        &target,
                        plan.cursor,
                        plan.hdr,
                        secondary_windows,
                        Some(capture),
                        pacing(),
                    )?,
                    Some((rx, wake)),
                )
            }
        };
        (stream, gpu_frames)
    };
    let mut config = plan.config;
    // The CPU frames come back to the capture once converted.
    config.buffers = stream.buffers();
    let recorder = Recorder::start(config, plan.namer)?;
    let (ctl, rx) = channel();
    let (gpu_frames, wake) = match gpu_frames {
        Some((frames, wake)) => (Some(frames), Wake::Gpu(wake)),
        None => (None, Wake::Cpu(stream.waker())),
    };
    let ctl = Control { ctl, wake };
    // The widget is a nicety: without it the recording goes on (hotkeys still work).
    let widget = plan.widget.as_ref().and_then(|settings| {
        let presses = ctl.clone();
        crate::widget::Widget::spawn(settings, &plan.monitor, move |press| {
            presses.send(match press {
                FromWidget::TogglePause => Ctl::TogglePause,
                FromWidget::Stop => Ctl::Stop,
            });
        })
        .inspect_err(|e| tracing::warn!("recording widget: {e:#}"))
        .ok()
    });
    let rig = (!plan.audio.is_empty()).then(|| Rig::start(&plan.audio, origin, plan.notice.clone(), plan.mic_denoise));
    let state = Arc::new(AtomicU8::new(RECORDING));
    let thread_state = Arc::clone(&state);
    // The GPU parts must outlive the recording (the device the textures live on).
    let save_as = plan.save_as;
    let failed_as = if save_as.is_some() { Failed::Replay } else { Failed::Recording };
    let lost_on_gpu = Arc::clone(&gpu_lost);
    // The widget's warning sign, or a notification for a replay (it has no widget).
    let watch = (plan.widget.is_some() || save_as.is_some()).then(|| Watch {
        folder: plan.folder.clone(),
        disk_percent: if save_as.is_some() {
            plan.notice.disk_alert.replays.threshold()
        } else {
            plan.notice.disk_alert.recordings.threshold()
        },
        lang: crate::lang(&plan.notice.general.language),
        gpu_lost,
    });
    let notice = plan.notice;
    // A replay's window, and the screen it is on: what it films (see `Ctl::Screen`).
    let sources = plan.window.filter(|_| save_as.is_some()).map(|window| Sources {
        window: vixeeny_capture::StreamTarget::Window(window),
        screen: vixeeny_capture::StreamTarget::Monitor(plan.monitor.clone()),
    });
    let keep_alive = KeepAlive { _parts: plan.gpu };
    let discard = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let discarded = Arc::clone(&discard);
    let thread = std::thread::Builder::new().name("recording".into()).spawn(move || {
        reading.store(true, Ordering::Release);
        let result = record_loop(
            &stream,
            gpu_frames.as_ref(),
            pacer.as_ref(),
            recorder,
            rig,
            widget,
            watch,
            save_as,
            prefix,
            origin,
            &rx,
            &thread_state,
            &notice,
            sources,
        );
        drop(stream);
        drop(own_windows);
        drop(keep_alive);
        thread_state.store(IDLE, Ordering::Release);
        changed();
        match result {
            Ok(summary) if discarded.load(Ordering::Acquire) => {
                let failed = discard_files(&summary.files);
                tracing::info!("recording discarded: {} file(s), {failed} not deleted", summary.files.len());
            }
            Ok(summary) => {
                // The file names stay out of the log at this level: they are the user's.
                tracing::info!(
                    "recording finished: {} frame(s) in {} file(s), {} repeated, {} dropped \
                         (clock), {} dropped (encoder behind), {} lost (GPU path)",
                    summary.frames,
                    summary.files.len(),
                    summary.repeated,
                    summary.dropped_by_clock,
                    summary.dropped_by_queue,
                    lost_on_gpu.load(Ordering::Relaxed)
                );
                let lost = summary.dropped_by_queue + lost_on_gpu.load(Ordering::Relaxed);
                if lost > 0 {
                    tracing::warn!("{lost} frame(s) lost during the recording");
                }
                if let Some(file) = summary.files.first() {
                    let saved = Toast::saved(Saved::Recording, file.clone(), lost);
                    crate::toast::notify(&notice, &saved);
                }
            }
            Err(e) => {
                tracing::error!("recording failed: {e:#}");
                let text = failure_text(&e, crate::lang(&notice.general.language));
                crate::toast::notify(&notice, &Toast::Failed(failed_as, text));
            }
        }
    })?;
    Ok(Handle { ctl, discard, state, thread: Some(thread), reported: RecState::Recording })
}

/// Deletes the files of a recording thrown away; returns how many are still there.
fn discard_files(files: &[PathBuf]) -> usize {
    files
        .iter()
        .filter(|file| match std::fs::remove_file(file) {
            Ok(()) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                tracing::warn!("a discarded recording's file stays: {e}");
                true
            }
        })
        .count()
}

/// What a replay films: the game's window, or the screen it is on while a window of the game shows over it (an in-game
/// web page).
struct Sources {
    window: vixeeny_capture::StreamTarget,
    screen: vixeeny_capture::StreamTarget,
}

/// Takes the replay's seconds now, in turn with the frames; the file is named, written and reported by a thread of its
/// own, so the capture goes on meanwhile. `lost`: the frames lost in the seconds saved.
fn save_replay(
    recorder: &Recorder,
    namer: &Arc<Mutex<SaveNamer>>,
    prefix: Option<&Arc<Parked>>,
    notice: &Config,
    edit: bool,
    lost: u64,
) {
    let started = std::time::Instant::now();
    let take = match recorder.take_replay() {
        Ok(take) => take,
        Err(e) => {
            replay_failed(notice, &anyhow::anyhow!("{e}"));
            return;
        }
    };
    let namer = Arc::clone(namer);
    let prefix = prefix.cloned();
    let max_seconds = f64::from(replay::clamp_seconds(notice.replay.duration_seconds) + notice.replay.after());
    let told = notice.clone();
    // The app does not end before the file is complete.
    let saving = Saving::start();
    let spawned = std::thread::Builder::new().name("replay-save".into()).spawn(move || {
        let written = (|| -> anyhow::Result<(PathBuf, f64)> {
            let take = take.recv().map_err(|_| anyhow::anyhow!("the recording stopped"))??;
            // Reserve the destination path under the lock, then release it before the slow remux so concurrent saves
            // never collide and never wait on each other's disk I/O.
            let (path, reserved) = {
                let mut namer = namer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let path = namer()?;
                let reserved = reserve(&path);
                (path, reserved)
            };
            let prefix_path = prefix.as_deref().and_then(Parked::ready_path);
            let mut total_secs = take.seconds();
            written_or_removed(&path, reserved, || {
                total_secs =
                    take.write_with_prefix(&path, prefix_path.as_deref(), max_seconds).map_err(anyhow::Error::from)?;
                Ok(())
            })?;
            Ok((path, total_secs))
        })();
        // The file is complete: the app may end from now on (it is told to look again).
        drop(saving);
        changed();
        match written {
            Ok((path, seconds)) => {
                tracing::info!(
                    "replay saved ({seconds:.1} s, {:.2} s to write, {lost} frame(s) lost)",
                    started.elapsed().as_secs_f64()
                );
                if edit {
                    crate::cut::open(&path);
                } else {
                    crate::toast::notify(&told, &Toast::saved(Saved::Replay, path, lost));
                }
            }
            Err(e) => replay_failed(&told, &e),
        }
    });
    if let Err(e) = spawned {
        replay_failed(notice, &anyhow::anyhow!("{e}"));
    }
}

/// Takes `path` for a file about to be written (an empty one, so that no other save picks the name meanwhile): whether
/// it was free.
fn reserve(path: &std::path::Path) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::OpenOptions::new().create_new(true).write(true).open(path).is_ok()
}

/// Runs `write`, which writes `path`; a failure leaves no file there, empty or cut short, when `reserved` made it.
fn written_or_removed(
    path: &std::path::Path,
    reserved: bool,
    write: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    write().inspect_err(|_| {
        if reserved {
            let _ = std::fs::remove_file(path);
        }
    })
}

fn replay_failed(notice: &Config, e: &anyhow::Error) {
    tracing::error!("cannot save the replay: {e:#}");
    let text = failure_text(e, crate::lang(&notice.general.language));
    crate::toast::notify(notice, &Toast::Failed(Failed::Replay, text));
}

#[expect(clippy::too_many_arguments, reason = "the parts of one recording, made by its caller")]
fn record_loop(
    stream: &Video,
    gpu_frames: Option<&std::sync::mpsc::Receiver<GpuQueueItem>>,
    pacer: Option<&Pacer>,
    recorder: Recorder,
    mut rig: Option<Rig>,
    mut widget: Option<crate::widget::Widget>,
    watch: Option<Watch>,
    save_as: Option<SaveNamer>,
    prefix: Option<Arc<Parked>>,
    origin: i64,
    ctl: &Receiver<Ctl>,
    state: &AtomicU8,
    notice: &Config,
    mut sources: Option<Sources>,
) -> anyhow::Result<vixeeny_encode::recorder::Summary> {
    let now = || vixeeny_platform::monotonic_ns() - origin;
    let save_as = save_as.map(|namer| Arc::new(Mutex::new(namer)));
    let mut watch = watch.map(Watcher::new);
    // What a replay save keeps: its seconds, and those after the shortcut.
    let kept_ns =
        i64::from(replay::clamp_seconds(notice.replay.duration_seconds) + notice.replay.after()) * 1_000_000_000;
    let lost_in_save = |watch: &Option<Watcher>, now: i64| watch.as_ref().map_or(0, |w| w.lost_since(now - kept_ns));
    // A replay tells about a filling disk once.
    let mut disk_told = false;
    let mut paused = false;
    let mut failure = None;
    // The widget shows the recorded time: pauses do not count.
    let mut paused_ns = 0_i64;
    let mut paused_since = 0_i64;
    let elapsed = |paused: bool, at: i64, paused_ns: i64, paused_since: i64| {
        Duration::from_nanos((at - paused_ns - if paused { at - paused_since } else { 0 }).max(0) as u64)
    };
    if let Some(w) = &mut widget {
        w.state(false, Duration::ZERO);
    }
    // A replay can go on for a few seconds after its shortcut: the save waits until then.
    let after = Duration::from_secs(u64::from(notice.replay.after()));
    // When the waiting save is written, and whether it is then edited.
    let mut save_at: Option<(std::time::Instant, bool)> = None;
    // A pause or a resume to make: asked by the user, or, for a replay, by its game's window going and coming back.
    let mut pause_to: Option<bool> = None;
    // A replay films its game's screen, not its window (see `Ctl::Screen`).
    let mut on_screen = false;
    let buffers = stream.buffers();
    loop {
        if let Some((at, edit)) = save_at
            && std::time::Instant::now() >= at
        {
            save_at = None;
            if let Some(namer) = &save_as {
                save_replay(&recorder, namer, prefix.as_ref(), notice, edit, lost_in_save(&watch, now()));
            }
        }
        let drained = drain_controls(ctl);
        if let Some(edit) = drained.save
            && let Some(namer) = &save_as
        {
            if after.is_zero() {
                save_replay(&recorder, namer, prefix.as_ref(), notice, edit, lost_in_save(&watch, now()));
            } else if let Some((_, editing)) = &mut save_at {
                // A second press while it waits only asks for the editor.
                *editing |= edit;
            } else {
                save_at = Some((std::time::Instant::now() + after, edit));
            }
        }
        if let Some(parked) = drained.park {
            // Named now, after its game and the time it closed, as a save at that moment would be.
            let name = save_as.as_ref().and_then(|namer| {
                let mut namer = namer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                namer().ok()
            });
            match (recorder.take_replay(), name) {
                (Ok(take), Some(name)) => {
                    let saving = Saving::start();
                    let spawned = std::thread::Builder::new().name("replay-park".into()).spawn(move || {
                        let written = take.recv().ok().and_then(Result::ok).is_some_and(|take| {
                            if let Some(parent) = parked.path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            take.write(&parked.path)
                                .inspect_err(|e| tracing::warn!("cannot park the replay on the disk: {e:#}"))
                                .is_ok()
                        });
                        parked.finish(written.then_some(name));
                        drop(saving);
                    });
                    if spawned.is_err() {
                        tracing::warn!("cannot park the replay on the disk");
                    }
                }
                _ => parked.finish(None),
            }
        }
        if drained.stop {
            // The game closed while a save waited: what there is is saved now.
            if let Some((_, edit)) = save_at.take()
                && let Some(namer) = &save_as
            {
                save_replay(&recorder, namer, prefix.as_ref(), notice, edit, lost_in_save(&watch, now()));
            }
            break;
        }
        if let Some(window) = drained.window
            && let Some(sources) = &mut sources
        {
            let target = window_or_its_screen(window, &sources.screen);
            // If `Screen` also arrived in the same batch, let it perform the single retarget below.
            match if on_screen || drained.screen.is_some() { Ok(()) } else { stream.retarget(&target) } {
                Ok(()) => {
                    tracing::info!("the replay follows the game's new window");
                    sources.window = vixeeny_capture::StreamTarget::Window(window);
                    pause_to = Some(false);
                }
                Err(e) => tracing::warn!("the replay cannot film the game's new window: {e}"),
            }
        }
        if let Some(screen) = drained.screen
            && let Some(sources) = &mut sources
            && (screen != on_screen || drained.window.is_some())
        {
            // The screen the game is on now: it may have moved since the replay started.
            if screen
                && let vixeeny_capture::StreamTarget::Window(window) = &sources.window
                && let Some(now_on) = screen_of(*window)
            {
                sources.screen = now_on;
            }
            let target = match (screen, &sources.window) {
                (true, _) => sources.screen.clone(),
                (false, vixeeny_capture::StreamTarget::Window(window)) => {
                    window_or_its_screen(*window, &sources.screen)
                }
                (false, other) => other.clone(),
            };
            match stream.retarget(&target) {
                Ok(()) => {
                    on_screen = screen;
                    tracing::info!("the replay films the game's {}", if screen { "screen" } else { "window" });
                }
                Err(e) => tracing::warn!("the replay cannot change what it films: {e}"),
            }
        }
        // A replay has no pause: it always keeps the last seconds.
        if drained.toggle_pause && save_as.is_none() {
            pause_to = Some(!paused);
        }
        if let Some(to) = pause_to.take().filter(|to| *to != paused) {
            paused = to;
            stream.set_paused(paused);
            if paused {
                paused_since = now();
            } else {
                paused_ns += now() - paused_since;
            }
            if let Some(w) = &mut widget {
                w.state(paused, elapsed(paused, now(), paused_ns, paused_since));
            }
            if let Some(pacer) = pacer {
                if paused {
                    pacer.pause(now());
                } else {
                    pacer.resume(now());
                }
            }
            if paused {
                recorder.pause(now());
                if let Some(rig) = &mut rig {
                    rig.pause(now());
                }
                state.store(PAUSED, Ordering::Release);
            } else {
                recorder.resume(now());
                if let Some(rig) = &mut rig {
                    rig.resume(now(), &recorder);
                }
                state.store(RECORDING, Ordering::Release);
            }
            changed();
        }
        if let Some(rig) = &mut rig {
            rig.pump(now(), &recorder);
        }
        if let Some(watcher) = &mut watch
            && let Some((level, text)) = watcher.check(&recorder, stream.dropped(), now())
        {
            if let Some(w) = &mut widget {
                w.alert(level, &text);
            } else if save_as.is_some() && watcher.disk_low() && !disk_told {
                disk_told = true;
                let free = watcher.health.disk.map_or(0, |(free, _)| free);
                let lang = watcher.watch.lang;
                let text = vixeeny_common::i18n::tr(vixeeny_common::i18n::Key::ToastReplayDiskLow, lang)
                    .replace("{size}", &vixeeny_common::i18n::size_label(free, lang));
                crate::toast::notify(notice, &Toast::Failed(Failed::DiskLow, text));
            }
        }
        // At most a `TICK`, and no later than a replay save that waits.
        let wait = save_at.map_or(TICK, |(at, _)| TICK.min(at.saturating_duration_since(std::time::Instant::now())));
        if let Some(frames) = gpu_frames {
            // The stream only reports its end; the frames arrive through the sink's channel.
            match stream.recv(Duration::ZERO) {
                Err(CaptureError::Closed) if sources.is_some() => pause_to = Some(window_closed()),
                // The window recorded closed: the recording ends there, its file complete.
                Err(CaptureError::Closed) => break,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
                Ok(_) => {}
            }
            let began = now();
            let woke = frames.recv_timeout(wait);
            // Back from sleep: the time away is left out, as a pause would leave it, rather than written as hours of
            // repeated frames and silence.
            if let Some(away) = slept(began, now(), paused) {
                leave_out(away, pacer, &recorder, &mut rig);
                paused_ns += away.1 - away.0;
                if let Some(w) = &mut widget {
                    w.state(false, elapsed(false, now(), paused_ns, paused_since));
                }
            }
            match woke {
                Ok(Some((time_ns, frame, _slot))) => {
                    if !paused && !recorder.push_hw((time_ns - origin).max(0), frame) && recorder.ended() {
                        break;
                    }
                }
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !paused {
                        recorder.tick(now());
                    }
                    if recorder.ended() {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }
        let began = now();
        let woke = stream.recv(wait);
        if let Some(away) = slept(began, now(), paused) {
            leave_out(away, pacer, &recorder, &mut rig);
            paused_ns += away.1 - away.0;
            if let Some(w) = &mut widget {
                w.state(false, elapsed(false, now(), paused_ns, paused_since));
            }
        }
        match woke {
            Ok(Some(captured)) => {
                if !paused {
                    let f = captured.frame;
                    let t = (captured.time_ns - origin).max(0);
                    let pushed = recorder.push_frame(
                        t,
                        VideoFrame {
                            width: f.width,
                            height: f.height,
                            stride: f.stride,
                            format: if captured.hdr { FrameFormat::ScRgbHalf } else { FrameFormat::Bgra8 },
                            data: f.data,
                        },
                    );
                    if !pushed && recorder.ended() {
                        break;
                    }
                } else {
                    buffers.give(captured.frame.data);
                }
            }
            Ok(None) => {
                if !paused {
                    recorder.tick(now());
                }
                if recorder.ended() {
                    break;
                }
            }
            Err(CaptureError::Closed) if sources.is_some() => pause_to = Some(window_closed()),
            // The window recorded closed: the recording ends there, its file complete.
            Err(CaptureError::Closed) => break,
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    if let Some(rig) = &mut rig {
        rig.finish(now(), &recorder);
    }
    let mut summary = recorder.stop(now())?;
    // Frames the capture left out while this thread was behind: the encoder's queue was full.
    summary.dropped_by_queue += stream.dropped();
    match failure {
        Some(e) => {
            tracing::info!("{summary:?}");
            Err(anyhow::anyhow!("capture stopped: {e}"))
        }
        None => Ok(summary),
    }
}

/// `window`, or the screen it fills when a capture of the window would not show what that screen does (see
/// [`vixeeny_platform::captured_as_seen`]); `screen` when its screen is not found.
fn window_or_its_screen(
    window: vixeeny_platform::WindowId,
    screen: &vixeeny_capture::StreamTarget,
) -> vixeeny_capture::StreamTarget {
    if vixeeny_platform::captured_as_seen(window) {
        return vixeeny_capture::StreamTarget::Window(window);
    }
    tracing::info!("the game's window is composed off its screen: its screen is filmed");
    screen_of(window).unwrap_or_else(|| screen.clone())
}

/// The screen most of `window` is on.
fn screen_of(window: vixeeny_platform::WindowId) -> Option<vixeeny_capture::StreamTarget> {
    let rect = vixeeny_platform::window_info(window).ok()??.rect;
    let monitors = vixeeny_platform::monitors().ok()?;
    let (x, y) = (rect.x + (rect.width / 2) as i32, rect.y + (rect.height / 2) as i32);
    vixeeny_platform::monitor_at(&monitors, x, y).cloned().map(vixeeny_capture::StreamTarget::Monitor)
}

/// A replay's game window went: it closes, or makes another in its place (a new display mode, the end of its loading).
/// The replay keeps its seconds, paused, until the game's next window (see `Ctl::Window`) or its end. Gives the pause.
fn window_closed() -> bool {
    tracing::info!("the game's window closed: the replay waits for the next one");
    true
}

/// Where the replay keeps its packets: in RAM, or in temporary files (`[replay] storage`). `auto` keeps it in RAM when
/// it is small next to the installed memory (see [`replay::fits_in_ram`]), on the disk otherwise.
fn replay_storage(config: &Config, encoder: &Encoder, size: (u32, u32)) -> replay::Storage {
    let disk = || replay::Storage::Disk(std::env::temp_dir().join("Vixeeny-replay"));
    match config.replay.storage.as_str() {
        "ram" => replay::Storage::Ram,
        "disk" => disk(),
        _ => {
            let bytes = replay::expected_bytes(
                replay::profile_kbps(&config.replay_video(), encoder, size),
                config.replay.duration_seconds.saturating_add(config.replay.after()),
            );
            let ram = vixeeny_platform::machine::ram_bytes();
            let free = vixeeny_platform::machine::free_ram_bytes();
            let fits = replay::fits_in_ram(bytes, ram) && free.is_none_or(|free| replay::fits_in_free_ram(bytes, free));
            tracing::info!("replay of about {} MB: kept {}", bytes >> 20, if fits { "in RAM" } else { "on the disk" });
            if fits { replay::Storage::Ram } else { disk() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A replay save that fails leaves no empty or half-written file under the replay's name.
    #[test]
    fn a_failed_replay_save_leaves_no_file() {
        let dir = scratch("failed-save");
        let path = dir.join("Replays").join("Game.mp4");
        assert!(reserve(&path));
        assert!(!reserve(&path), "taken");
        let failed = written_or_removed(&path, true, || {
            std::fs::write(&path, b"half")?;
            anyhow::bail!("disk full")
        });
        assert!(failed.is_err());
        assert!(!path.exists());
        // A file it did not make stays.
        std::fs::write(&path, b"someone's").unwrap();
        assert!(written_or_removed(&path, false, || anyhow::bail!("disk full")).is_err());
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty folder of its own for test `name`.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vixeeny-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The buffer of a closed game, asked for while it is still written: saved under the name it was given, once
    /// written.
    #[test]
    fn an_encoder_this_computer_lacks_gives_way_to_one_it_has() {
        use vixeeny_encode::probe::{EncoderProbe, FormatProbe};
        let registry = Registry::builtin().unwrap();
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
        let needs = validate::Needs { container: None, chroma: Chroma::C420, hdr: false };
        let chosen = |encoder: &str| {
            let profile = config::Video { encoder: encoder.into(), ..config::Video::default() };
            choose_encoder(&registry, &profile, Some(&probe), (1920, 1080), needs).map(|e| e.id.clone()).ok()
        };
        assert_eq!(chosen("nvenc_av1").as_deref(), Some("nvenc_h264"));
        assert_eq!(chosen("libx265").as_deref(), Some("libx265"));
        assert_eq!(chosen("no-such-encoder"), None);
    }

    #[test]
    fn a_parked_replay_is_saved_once_written() {
        let dir = scratch("parked-saved");
        let parked = Parked::new(dir.join("parked-1.mp4"));
        let name = dir.join("Replays").join("Game 2026-12-15.mp4");
        let writer = {
            let (parked, name) = (Arc::clone(&parked), name.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::write(&parked.path, b"footage").unwrap();
                parked.finish(Some(name));
            })
        };
        assert_eq!(parked.deliver().unwrap(), name);
        writer.join().unwrap();
        assert_eq!(std::fs::read(&name).unwrap(), b"footage");
        assert!(!parked.path.exists());
        // Once.
        assert!(parked.deliver().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Not wanted any more (another game, the time is over) while it is written: the file goes once it is.
    #[test]
    fn a_parked_replay_nobody_wants_leaves_no_file() {
        let dir = scratch("parked-unwanted");
        let parked = Parked::new(dir.join("parked-2.mp4"));
        parked.discard();
        std::fs::write(&parked.path, b"footage").unwrap();
        parked.finish(Some(dir.join("never.mp4")));
        assert!(!parked.path.exists());
        assert!(parked.deliver().is_err());
        // Written, then not wanted.
        let parked = Parked::new(dir.join("parked-3.mp4"));
        std::fs::write(&parked.path, b"footage").unwrap();
        parked.finish(Some(dir.join("never.mp4")));
        parked.discard();
        assert!(!parked.path.exists());
        // A writing that failed leaves nothing either.
        let parked = Parked::new(dir.join("parked-4.mp4"));
        std::fs::write(&parked.path, b"half").unwrap();
        parked.finish(None);
        assert!(!parked.path.exists());
        assert!(parked.deliver().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wait of the loop that lasted through a sleep, the first frame after it, then a second of 60 fps: left out at
    /// once, the sleep costs neither repeated frames nor the frames that follow it.
    #[test]
    fn a_sleep_is_left_out_before_what_woke_the_loop() {
        use vixeeny_encode::clock::{Cfr, Emit, Fps};
        const S: i64 = 1_000_000_000;
        let frame = 1_000_000_000 / 60;
        let mut clock = Cfr::new(Fps::whole(60));
        for i in 0..60 {
            clock.on_frame(i * frame);
        }
        let (began, ended) = (S, 101 * S);
        assert_eq!(slept(began, began + S / 10, false), None);
        assert_eq!(slept(began, ended, true), None, "a paused recording has nothing to leave out");
        let away = slept(began, ended, false).expect("asleep");
        // What `leave_out` tells the recording, before the frame that woke the loop.
        clock.pause(away.0);
        clock.resume(away.1);
        let emitted: Vec<Emit> = (0..60).flat_map(|i| clock.on_frame(ended + i * frame)).collect();
        let new = emitted.iter().filter(|e| matches!(e, Emit::New(_))).count();
        assert_eq!(new, 60, "the frames after the sleep are kept");
        assert!(clock.repeated < 5, "{} repeats", clock.repeated);
    }

    #[test]
    fn a_split_of_nothing_or_of_too_much_is_read_safely() {
        assert_eq!(parse_split("size:2048"), Split::Bytes(2048 << 20));
        assert_eq!(parse_split("duration:30"), Split::Duration(Duration::from_secs(1800)));
        assert_eq!(parse_split("size:0"), Split::Off);
        assert_eq!(parse_split("duration:0"), Split::Off);
        assert_eq!(parse_split(&format!("size:{}", u64::MAX)), Split::Bytes(u64::MAX));
        assert_eq!(parse_split("off"), Split::Off);
    }

    #[test]
    fn a_replay_save_counts_the_frames_lost_in_its_seconds() {
        let mut watcher = Watcher::new(Watch {
            folder: None,
            disk_percent: 0,
            lang: vixeeny_common::i18n::Lang::En,
            gpu_lost: Arc::new(AtomicU64::new(0)),
        });
        watcher.count(0, 0);
        assert_eq!(watcher.lost_since(0), 0);
        // 3 frames lost at 10 s, 2 more at 50 s.
        watcher.count(3, 10);
        watcher.count(5, 50);
        assert_eq!(watcher.lost_since(0), 5);
        assert_eq!(watcher.lost_since(20), 2);
        assert_eq!(watcher.lost_since(60), 0);
    }

    #[test]
    fn a_replay_save_does_not_count_the_frames_lost_before_the_changes_it_forgot() {
        let mut watcher = Watcher::new(Watch {
            folder: None,
            disk_percent: 0,
            lang: vixeeny_common::i18n::Lang::En,
            gpu_lost: Arc::new(AtomicU64::new(0)),
        });
        // 2 frames lost before the replay was watched, then 1 each second, more often than it remembers.
        watcher.count(2, 0);
        for n in 1..=(LOSSES_KEPT as u64 + 10) {
            watcher.count(2 + n, n as i64);
        }
        // The seconds saved start before the oldest change kept: from it, not from the start.
        assert_eq!(watcher.lost_since(5), LOSSES_KEPT as u64);
        assert_eq!(watcher.lost_since(LOSSES_KEPT as i64), 10);
    }

    #[test]
    fn the_app_ends_only_once_the_replay_files_are_written() {
        let started = std::time::Instant::now();
        let saving = super::Saving::start();
        assert!(super::saving());
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(saving);
        });
        drop(super::SavesDone);
        assert!(started.elapsed() >= std::time::Duration::from_millis(200));
        assert!(!super::saving());
        let _ = writer.join();
    }

    #[test]
    fn a_discarded_recording_leaves_no_file() {
        let dir = std::env::temp_dir().join(format!("vixeeny-discard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let parts = [dir.join("a.mp4"), dir.join("a (2).mp4")];
        for part in &parts {
            std::fs::write(part, b"x").unwrap();
        }
        // A part that is already gone counts as deleted.
        let files = [parts[0].clone(), parts[1].clone(), dir.join("missing.mp4")];
        assert_eq!(discard_files(&files), 0);
        assert!(parts.iter().all(|p| !p.exists()));
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn queued_slot_caps_backlog_and_releases_on_drop() {
        let queued = Arc::new(AtomicUsize::new(0));
        let first = QueuedSlot::try_acquire(&queued, 2).expect("slot 1");
        let second = QueuedSlot::try_acquire(&queued, 2).expect("slot 2");
        assert!(QueuedSlot::try_acquire(&queued, 2).is_none(), "full at limit");
        drop(first);
        let third = QueuedSlot::try_acquire(&queued, 2).expect("slot freed");
        drop((second, third));
        assert_eq!(queued.load(Ordering::Acquire), 0);
    }

    #[test]
    fn drain_controls_coalesces_target_churn_and_preserves_save_before_stop() {
        let (tx, rx) = channel();
        tx.send(Ctl::Screen(true)).unwrap();
        tx.send(Ctl::Screen(false)).unwrap();
        tx.send(Ctl::Window(vixeeny_platform::WindowId(1))).unwrap();
        tx.send(Ctl::Window(vixeeny_platform::WindowId(2))).unwrap();
        tx.send(Ctl::Save(false)).unwrap();
        tx.send(Ctl::Save(true)).unwrap();
        tx.send(Ctl::Stop).unwrap();
        assert_eq!(
            drain_controls(&rx),
            DrainedCtl {
                stop: true,
                save: Some(true),
                toggle_pause: false,
                screen: Some(false),
                window: Some(vixeeny_platform::WindowId(2)),
                park: None,
            }
        );
    }
}
