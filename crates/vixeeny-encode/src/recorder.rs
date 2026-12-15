// SPDX-License-Identifier: GPL-3.0-or-later
//! The recording pipeline: frames with a monotonic timestamp go through the constant-frame-rate clock
//! ([`crate::clock`]), colour conversion and scaling, an encoder opened from the registry, and a muxer (MKV, hybrid or
//! fragmented MP4, WebM) that can split the output on key frames. Everything runs on a dedicated worker thread behind a
//! bounded queue, so a slow encoder drops input frames (counted) instead of stalling the capture.
//!
//! Frames come either as BGRA in RAM (the CPU path: converted here) or already converted on the GPU ([`crate::gpu`]):
//! handed to NVENC / AMF / QSV as they are, downloaded for a software encoder.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling;
use ffmpeg_next::{Dictionary, Packet, Rational, codec, color, encoder, ffi, format, frame};

use crate::audio::{AudioEncoder, AudioTrackConfig, SAMPLE_RATE};
use crate::clock::{Cfr, Emit, Fps};
use crate::convert;
use crate::gpu::{GpuPipeline, HwFrame};
use crate::hdr::Hdr10;
use crate::registry::{Chroma, Encoder};
use crate::replay::{Ring, Snapshot, Storage};

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("{0}")]
    Config(String),
    #[error("ffmpeg: {0}")]
    Ffmpeg(String),
    #[error("file: {0}")]
    Io(String),
    #[error("the recording thread stopped unexpectedly")]
    Worker,
    /// A Direct3D step of the GPU path.
    #[error("GPU path: {what}: {source}")]
    Gpu {
        what: &'static str,
        #[source]
        source: vixeeny_platform::d3d::D3dError,
    },
}

/// Whether `receive_packet` gave a packet: `false` once the encoder wants more input or is drained. Any other answer is
/// the encoder failing (a lost device), not the end of its packets.
pub(crate) fn received(result: Result<(), ffmpeg_next::Error>) -> Result<bool, RecordError> {
    match result {
        Ok(()) => Ok(true),
        Err(ffmpeg_next::Error::Eof) => Ok(false),
        Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::util::error::EAGAIN => Ok(false),
        Err(e) => Err(e.into()),
    }
}

impl From<ffmpeg_next::Error> for RecordError {
    fn from(e: ffmpeg_next::Error) -> Self {
        Self::Ffmpeg(e.to_string())
    }
}

/// The file format of a recording (profile `container` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputContainer {
    Mkv,
    /// Fragmented while recording (readable after a crash), classic once done: the fragments become one `mdat` and a
    /// full `moov` follows, in place (FFmpeg's `hybrid_fragmented`).
    Mp4Hybrid,
    Mp4Fragmented,
    WebM,
}

impl OutputContainer {
    pub fn from_setting(name: &str) -> Option<Self> {
        match name {
            "mkv" => Some(Self::Mkv),
            "mp4" | "mp4_hybrid" => Some(Self::Mp4Hybrid),
            "fmp4" | "mp4_fragmented" => Some(Self::Mp4Fragmented),
            "webm" => Some(Self::WebM),
            _ => None,
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4Hybrid | Self::Mp4Fragmented => "mp4",
            Self::WebM => "webm",
        }
    }

    const fn muxer(self) -> &'static str {
        match self {
            Self::Mkv => "matroska",
            Self::Mp4Hybrid | Self::Mp4Fragmented => "mp4",
            Self::WebM => "webm",
        }
    }

    /// `live`: a file written as the recording goes, whose every packet reaches the disk at once (what a crash leaves
    /// behind is what was written). A replay's copy is written in one go: the system writes it as it sees fit.
    fn header_options(self, live: bool) -> Dictionary<'static> {
        let mut d = Dictionary::new();
        d.set("flush_packets", if live { "1" } else { "0" });
        match self {
            // Tags of its own (the SDR white of an HDR recording) are written too.
            Self::Mp4Fragmented => d.set("movflags", "frag_keyframe+empty_moov+default_base_moof+use_metadata_tags"),
            Self::Mp4Hybrid => {
                d.set("movflags", "frag_keyframe+empty_moov+default_base_moof+hybrid_fragmented+use_metadata_tags")
            }
            Self::Mkv | Self::WebM => {}
        }
        d
    }
}

/// When to start a new file (always on a key frame, without losing a frame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Split {
    Off,
    Bytes(u64),
    Duration(Duration),
}

#[derive(Debug, Clone)]
pub struct RecordConfig {
    pub encoder: Encoder,
    /// FFmpeg options of the encoder: the preset's, plus the user's.
    pub options: Vec<(String, String)>,
    pub container: OutputContainer,
    pub output_size: (u32, u32),
    /// Keep only the middle of the picture with this ratio (`None`: all of it). GPU frames come cropped already.
    pub crop: Option<(u32, u32)>,
    /// Keep only this part of the picture (`left, top, width, height`, before `crop`; `None`: all of it).
    pub zone: Option<(u32, u32, u32, u32)>,
    pub fps: Fps,
    pub depth: u8,
    pub chroma: Chroma,
    /// Tag the stream BT.2020 / PQ (HDR10). The pixels must already be PQ-encoded.
    pub hdr: bool,
    /// Peak brightness of the recorded monitor in nits, for the HDR10 metadata (unused in SDR).
    pub peak_nits: f32,
    /// SDR white on the recorded monitor in nits, tagged in an HDR file (unused in SDR; see
    /// [`crate::hdr::SDR_WHITE_TAG`]).
    pub sdr_white_nits: f32,
    pub split: Split,
    /// Key frame interval, seconds (also the granularity of crash recovery and of splitting).
    pub keyframe_seconds: f64,
    /// Frames the queue holds before input frames are dropped.
    pub queue: usize,
    /// Variable frame rate: every captured frame is kept at its own time, nothing is repeated or dropped (the file is
    /// smaller when the screen is mostly still). Matroska and WebM only.
    pub vfr: bool,
    /// Audio tracks, in file order; fed with `push_audio` (empty = no audio).
    pub audio: Vec<AudioTrackConfig>,
    /// Hardware encoders that read D3D11 frames: frames come from `push_hw`.
    pub gpu: Option<Arc<GpuPipeline>>,
    /// Keep the last seconds of encoded packets in RAM for [`Recorder::save_replay`].
    pub replay_seconds: Option<u32>,
    /// Where the replay keeps its packets.
    pub replay_storage: Storage,
    /// Write files. A replay-only session has none: the namer is never called.
    pub files: bool,
    /// Where the pixels of [`VideoFrame`]s go once converted (the capture reuses them).
    pub buffers: vixeeny_common::buffers::BufferPool,
}

/// How the pixels of a [`VideoFrame`] are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFormat {
    /// 8-bit BGRA, sRGB (an SDR monitor).
    Bgra8,
    /// RGBA half floats, scRGB (an HDR monitor): converted to BT.2020 / PQ by the recorder.
    ScRgbHalf,
}

/// A captured frame in RAM.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: FrameFormat,
    pub data: Vec<u8>,
}

/// Live counters, readable while recording (the "frames lost" figure).
#[derive(Debug, Default)]
pub struct Stats {
    pub pushed: AtomicU64,
    /// Input frames refused because the encoder could not keep up.
    pub queue_dropped: AtomicU64,
    pub encoded: AtomicU64,
    /// Bytes of video the encoder produced (to a file or the replay buffer).
    pub written: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    pub files: Vec<PathBuf>,
    /// Frames in the output.
    pub frames: u64,
    /// Output frames that repeat the previous one (the source was late).
    pub repeated: u64,
    /// Input frames the clock discarded (they arrived before their slot).
    pub dropped_by_clock: u64,
    pub dropped_by_queue: u64,
}

/// What a frame command carries.
enum Input {
    Cpu(VideoFrame),
    Hw(HwFrame),
}

impl Input {
    fn recycle(self, buffers: &vixeeny_common::buffers::BufferPool) {
        if let Self::Cpu(frame) = self {
            buffers.give(frame.data);
        }
    }
}

/// The last converted frame, repeated when the source is late.
enum Last {
    Sw(frame::Video),
    Hw(HwFrame),
}

enum Cmd {
    Frame(i64, Box<Input>),
    AudioWake,
    Tick(i64),
    Pause(i64),
    Resume(i64),
    Stop(i64),
    Save(SyncSender<Result<ReplayTake, RecordError>>),
}

/// How the streams of a file are made: the encoders' parameters, which a replay's copy takes to another thread.
#[derive(Clone)]
struct Layout {
    container: OutputContainer,
    video: codec::Parameters,
    /// Each audio track's parameters and title.
    audio: Vec<(codec::Parameters, String)>,
    /// The SDR white of an HDR recording, in nits, tagged in the file.
    sdr_white: Option<f32>,
    /// The video encoder's time base.
    enc_tb: Rational,
}

/// The replay's last seconds, taken from the ring, and what writing them into a file needs.
pub struct ReplayTake {
    snapshot: Snapshot,
    layout: Layout,
}

impl ReplayTake {
    /// Seconds of media in the copy.
    pub fn seconds(&self) -> f64 {
        let last = self.snapshot.video.last().map_or(self.snapshot.start, |(t, _)| *t);
        (last - self.snapshot.start) as f64 / f64::from(SAMPLE_RATE)
    }

    /// Writes the copy to `path` (its folder is made).
    pub fn write(&self, path: &std::path::Path) -> Result<(), RecordError> {
        self.write_with_prefix(path, None, f64::INFINITY).map(|_| ())
    }

    /// Writes the copy to `path`, prepending the tail of `prefix` (a replay parked on disk when the same game closed or
    /// crashed) when streams match and this snapshot is shorter than `max_seconds`. Returns total media seconds
    /// written.
    pub fn write_with_prefix(
        &self,
        path: &std::path::Path,
        prefix: Option<&std::path::Path>,
        max_seconds: f64,
    ) -> Result<f64, RecordError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| RecordError::Io(e.to_string()))?;
        }
        let octx = format::output_as(path, self.layout.container.muxer())?;
        let mut out = open_output(&self.layout, octx, false)?;
        let new_secs = self.seconds();
        let mut video_shift = 0i64;
        let mut audio_shifts = vec![0i64; self.layout.audio.len()];
        let mut prefix_secs = 0.0;
        if let Some(prefix_path) = prefix
            && prefix_path.exists()
            && new_secs < max_seconds
        {
            let keep = (max_seconds - new_secs).max(0.0);
            match write_prefix(&mut out, &self.layout, prefix_path, keep) {
                Ok(Some((v_end, a_ends, secs))) => {
                    video_shift = v_end;
                    audio_shifts = a_ends;
                    prefix_secs = secs;
                }
                Ok(None) => {}
                Err(e) => tracing::debug!("cannot prepend parked replay ({e}): saving current buffer only"),
            }
        }
        write_snapshot_at(&mut out, &self.snapshot, self.layout.enc_tb, video_shift, &audio_shifts)?;
        out.octx.write_trailer()?;
        Ok(prefix_secs + new_secs)
    }
}

/// A replay being written (on a thread of its own, so the recording is not held up).
pub struct ReplaySave {
    pub path: PathBuf,
    /// Seconds of media in the file.
    pub seconds: f64,
    join: JoinHandle<Result<(), RecordError>>,
}

impl ReplaySave {
    /// Waits for the file to be complete.
    pub fn wait(self) -> Result<PathBuf, RecordError> {
        self.join.join().map_err(|_| RecordError::Worker)??;
        Ok(self.path)
    }
}

pub struct Recorder {
    tx: SyncSender<Cmd>,
    /// Dedicated unbounded audio channel so audio bursts never block the capture thread or cause false video drops.
    audio_tx: std::sync::mpsc::Sender<(usize, Vec<f32>)>,
    join: JoinHandle<Result<Summary, RecordError>>,
    stats: Arc<Stats>,
    /// Where the pixels of a frame the queue had no room for go back.
    buffers: vixeeny_common::buffers::BufferPool,
}

type Namer = Box<dyn FnMut(u32) -> PathBuf + Send>;

impl Recorder {
    /// Opens the encoder and the first file, then records until [`Recorder::stop`]. `namer` gives the path of each part
    /// (0, 1, …).
    pub fn start(config: RecordConfig, namer: Namer) -> Result<Self, RecordError> {
        let stats = Arc::new(Stats::default());
        let (tx, rx) = sync_channel(config.queue.max(1));
        let (audio_tx, audio_rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = sync_channel(1);
        let worker_stats = stats.clone();
        let buffers = config.buffers.clone();
        let join = std::thread::Builder::new()
            .name("vixeeny-record".into())
            .spawn(move || {
                let _ = ffmpeg_next::init();
                crate::ffmpeg_log::install();
                let mut made = None;
                let worker = match Worker::open(config, namer, worker_stats, &mut made) {
                    Ok(w) => {
                        let _ = ready_tx.send(true);
                        w
                    }
                    Err(e) => {
                        // No empty file where the recording would have been.
                        if let Some(path) = made {
                            let _ = std::fs::remove_file(path);
                        }
                        let _ = ready_tx.send(false);
                        return Err(e);
                    }
                };
                worker.run(&rx, &audio_rx)
            })
            .map_err(|e| RecordError::Io(e.to_string()))?;
        match ready_rx.recv() {
            Ok(true) => Ok(Self { tx, audio_tx, join, stats, buffers }),
            Ok(false) | Err(_) => match join.join() {
                Ok(Err(e)) => Err(e),
                _ => Err(RecordError::Worker),
            },
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Queues a frame captured at `t` (nanoseconds, monotonic). `false` = dropped, the encoder is behind.
    pub fn push_frame(&self, t: i64, frame: VideoFrame) -> bool {
        self.stats.pushed.fetch_add(1, Ordering::Relaxed);
        self.queue(t, Input::Cpu(frame))
    }

    /// Queues a frame already converted on the GPU (see [`GpuPipeline::convert`]).
    pub fn push_hw(&self, t: i64, frame: HwFrame) -> bool {
        self.stats.pushed.fetch_add(1, Ordering::Relaxed);
        self.queue(t, Input::Hw(frame))
    }

    fn queue(&self, t: i64, input: Input) -> bool {
        match self.tx.try_send(Cmd::Frame(t, Box::new(input))) {
            Ok(()) => true,
            Err(TrySendError::Full(cmd) | TrySendError::Disconnected(cmd)) => {
                self.stats.queue_dropped.fetch_add(1, Ordering::Relaxed);
                // The pixels go back to the capture: the next frame does not allocate them again while the encoder is
                // already behind.
                if let Cmd::Frame(_, input) = cmd {
                    (*input).recycle(&self.buffers);
                }
                false
            }
        }
    }

    /// Appends samples (48 kHz, interleaved f32, in the track's channel count) to audio track `track`. The track is one
    /// gapless stream starting at the recording's time zero (the origin of the video timestamps):
    /// `vixeeny_audio::Mixer` produces exactly that. Never blocks and never drops a block (that would shift the track):
    /// the samples wait in memory while the encoder is behind. Once it stopped ([`ended`](Self::ended)), they go.
    pub fn push_audio(&self, track: usize, samples: Vec<f32>) {
        if self.audio_tx.send((track, samples)).is_ok() {
            let _ = self.tx.try_send(Cmd::AudioWake);
        }
    }

    /// Call regularly (a few times per second) so a static screen keeps its frame rate.
    pub fn tick(&self, t: i64) {
        let _ = self.tx.try_send(Cmd::Tick(t));
    }

    /// The encoder stopped by itself (it failed: a write error, a full disk…): nothing is recorded any more, and
    /// [`stop`](Self::stop) gives the reason.
    pub fn ended(&self) -> bool {
        self.join.is_finished()
    }

    pub fn pause(&self, t: i64) {
        let _ = self.tx.send(Cmd::Pause(t));
    }

    pub fn resume(&self, t: i64) {
        let _ = self.tx.send(Cmd::Resume(t));
    }

    /// Writes the replay buffer's last seconds to `path` without re-encoding. Returns once the packets are picked (the
    /// buffer keeps running); the file is complete after [`ReplaySave::wait`].
    pub fn save_replay(&self, path: PathBuf) -> Result<ReplaySave, RecordError> {
        let take = self.take_replay()?.recv().map_err(|_| RecordError::Worker)??;
        let seconds = take.seconds();
        let target = path.clone();
        let join = std::thread::Builder::new()
            .name("vixeeny-replay-save".into())
            .spawn(move || take.write(&target))
            .map_err(|e| RecordError::Io(e.to_string()))?;
        Ok(ReplaySave { path, seconds, join })
    }

    /// Asks for the replay buffer's last seconds without waiting: they are taken in turn with the other commands, so
    /// before a stop sent after. The answer comes on the receiver.
    pub fn take_replay(&self) -> Result<Receiver<Result<ReplayTake, RecordError>>, RecordError> {
        let (reply, answer) = sync_channel(1);
        self.tx.send(Cmd::Save(reply)).map_err(|_| RecordError::Worker)?;
        Ok(answer)
    }

    /// Finishes the files and returns what was written.
    pub fn stop(self, t: i64) -> Result<Summary, RecordError> {
        let _ = self.tx.send(Cmd::Stop(t));
        drop(self.tx);
        self.join.join().map_err(|_| RecordError::Worker)?
    }
}

/// How far behind the capture time the sound of a variable frame rate recording may be written while the screen is
/// still: the frames the encoder still holds (its look-ahead) are within it.
const VFR_AUDIO_LAG_NS: i64 = 1_000_000_000;

/// Time stamping of a variable-rate recording: microseconds from the first frame, pauses cut out, strictly increasing.
#[derive(Debug, Default)]
struct Vfr {
    origin: Option<i64>,
    paused_at: Option<i64>,
    paused_total: i64,
    last: Option<i64>,
}

impl Vfr {
    /// The stamp of a frame captured at `t` (ns); `None` while paused.
    fn stamp(&mut self, t: i64) -> Option<u64> {
        if self.paused_at.is_some() {
            return None;
        }
        let origin = *self.origin.get_or_insert(t);
        let mut pts = (t - origin - self.paused_total) / 1000;
        if let Some(last) = self.last {
            pts = pts.max(last + 1);
        }
        self.last = Some(pts);
        Some(pts.max(0) as u64)
    }

    fn pause(&mut self, t: i64) {
        self.paused_at.get_or_insert(t);
    }

    fn resume(&mut self, t: i64) {
        // A pause before the first frame is not media time: the first frame is zero whenever it comes (counted, it
        // would squeeze the next frames a microsecond apart until real time caught up).
        if let Some(at) = self.paused_at.take()
            && self.origin.is_some()
        {
            self.paused_total += (t - at).max(0);
        }
    }

    /// The media time (µs) of capture time `t`, while running.
    fn media_us(&self, t: i64) -> Option<i64> {
        let origin = self.origin?;
        self.paused_at.is_none().then_some((t - origin - self.paused_total) / 1000)
    }
}

/// The encoder's pixel format for a depth and a chroma, from the registry entry.
pub(crate) fn pixel_format(encoder: &Encoder, depth: u8, chroma: Chroma) -> Result<Pixel, RecordError> {
    let spec = encoder.pixel_formats.iter().find(|p| p.depth == depth && p.chroma == chroma).ok_or_else(|| {
        RecordError::Config(format!("{} does not take {depth}-bit {} video", encoder.display_name, chroma.name()))
    })?;
    <Pixel as std::str::FromStr>::from_str(&spec.ffmpeg)
        .map_err(|_| RecordError::Config(format!("unknown pixel format {}", spec.ffmpeg)))
}

fn dictionary(options: &[(String, String)]) -> Dictionary<'static> {
    let mut d = Dictionary::new();
    for (k, v) in options {
        d.set(k, v);
    }
    d
}

/// Options some GPUs or drivers refuse (NVENC's B-frames as references before Turing and its temporal AQ in AV1 where
/// the card lacks it, the newer controls of AMF and Quick Sync): an encoder that does not open with them opens without.
const OPTIONAL: [&str; 6] =
    ["b_ref_mode", "temporal-aq", "preencode", "high_motion_quality_boost_enable", "extbrc", "look_ahead_depth"];

/// Opens a video encoder with `options` through `open` (which sets the context up anew each time), and once more
/// without the [`OPTIONAL`] ones when it refuses.
pub(crate) fn open_video(
    options: &[(String, String)],
    mut open: impl FnMut(Dictionary<'static>) -> Result<encoder::Video, RecordError>,
) -> Result<encoder::Video, RecordError> {
    let with_threads = |options: &[(String, String)]| {
        let mut d = dictionary(options);
        // FFmpeg's default is one thread: libvpx then encodes on a single core and x265 one frame at a time. Zero lets
        // each encoder use the whole CPU (x264 does by itself).
        if d.get("threads").is_none() {
            d.set("threads", "0");
        }
        d
    };
    let optional = |(k, _): &&(String, String)| OPTIONAL.contains(&k.as_str());
    match open(with_threads(options)) {
        Err(e) if options.iter().any(|o| optional(&o)) => {
            tracing::warn!("the encoder refused its options ({e}): trying without the optional ones");
            let kept: Vec<_> = options.iter().filter(|o| !optional(o)).cloned().collect();
            open(with_threads(&kept))
        }
        result => result,
    }
}

struct Output {
    octx: format::context::Output,
    stream_tb: Rational,
    /// pts of the first (key) packet of the part, in encoder time base: subtracted so each file starts at zero (the dts
    /// stay negative by the encoder delay, as in the first file).
    offset: Option<i64>,
    first_pts: i64,
    packets: u64,
    /// Compressed bytes of the part, for the size limit.
    bytes: u64,
    /// Time bases of the audio streams (stream `1 + i`).
    audio_tb: Vec<Rational>,
    /// Samples subtracted from the audio pts so the part starts at zero, like the video.
    audio_cut: i64,
}

fn samples_of(tb: Rational, pts: i64) -> i64 {
    let num = i128::from(tb.0) * i128::from(SAMPLE_RATE);
    (i128::from(pts) * num / i128::from(tb.1.max(1))) as i64
}

/// An audio track on its way to the file.
struct AudioTrack {
    enc: AudioEncoder,
    title: String,
    /// Samples that arrived before the first video frame fixed the time zero.
    pending: Vec<f32>,
    /// Frames still to drop from the start (the video starts a little after the clock origin).
    to_skip: usize,
    /// Encoded packets waiting for the video to catch up (a split must cut both by time).
    held: std::collections::VecDeque<Packet>,
}

struct Worker {
    cfg: RecordConfig,
    namer: Namer,
    stats: Arc<Stats>,
    cfr: Cfr,
    vfr: Vfr,
    encoder: encoder::Video,
    pix: Pixel,
    enc_tb: Rational,
    /// HDR10 metadata, written on every frame (AMF and Quick Sync read it there).
    hdr10: Option<Hdr10>,
    converter: Option<convert::Converter>,
    /// HDR frames as 16-bit PQ RGB, kept from one frame to the next.
    hdr16: Vec<u8>,
    /// Downloaded GPU frames (NV12 / P010) to the encoder's planar format: a reshuffle, no colour conversion.
    unpack: Option<(scaling::Context, Pixel)>,
    /// Persistent system-memory buffer for `Feed::Download` GPU transfers.
    download_buf: frame::Video,
    /// Reusable software YUV frames so frame-threaded/lookahead encoders do not reallocate every frame.
    sw_pool: Vec<frame::Video>,
    last: Option<Last>,
    out: Option<Output>,
    /// Previous split parts finalizing their trailers off the encoder thread.
    closing: Vec<JoinHandle<Result<(), RecordError>>>,
    audio: Vec<AudioTrack>,
    /// Time zero of the media: the first video frame; `None` until it arrives.
    anchored: bool,
    lead: Lead,
    /// Latest video pts written, in audio samples.
    horizon: i64,
    part: u32,
    files: Vec<PathBuf>,
    ring: Option<Ring>,
}

/// The time paused before the first frame: the sound leaves it out (its track is gapless), the clocks of the video do
/// not see it.
#[derive(Debug, Default)]
struct Lead {
    paused_at: Option<i64>,
    paused: i64,
}

impl Lead {
    fn pause(&mut self, t: i64) {
        self.paused_at.get_or_insert(t);
    }

    fn resume(&mut self, t: i64) {
        if let Some(at) = self.paused_at.take() {
            self.paused += (t - at).max(0);
        }
    }

    /// Where capture time `t` is in the sound.
    fn in_sound(&self, t: i64) -> i64 {
        (t - self.paused).max(0)
    }
}

impl Worker {
    /// Opens the encoders and the first file, whose path goes into `made` once it exists.
    fn open(
        cfg: RecordConfig,
        mut namer: Namer,
        stats: Arc<Stats>,
        made: &mut Option<PathBuf>,
    ) -> Result<Self, RecordError> {
        let pix = pixel_format(&cfg.encoder, cfg.depth, cfg.chroma)?;
        let codec = encoder::find_by_name(&cfg.encoder.ffmpeg_encoder)
            .ok_or_else(|| RecordError::Config(format!("{} is not built in", cfg.encoder.ffmpeg_encoder)))?;
        let (w, h) = cfg.output_size;
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
            return Err(RecordError::Config(format!("bad output size {w}×{h} (must be even)")));
        }
        let first = if cfg.files {
            let path0 = namer(0);
            if let Some(dir) = path0.parent() {
                std::fs::create_dir_all(dir).map_err(|e| RecordError::Io(e.to_string()))?;
            }
            let octx = format::output_as(&path0, cfg.container.muxer())?;
            *made = Some(path0.clone());
            Some((octx, path0))
        } else {
            None
        };
        // Every container we write (Matroska, MP4, WebM) wants the codec headers out of band.
        let global =
            first.as_ref().is_none_or(|(octx, _)| octx.format().flags().contains(format::Flags::GLOBAL_HEADER));

        if cfg.vfr && !matches!(cfg.container, OutputContainer::Mkv | OutputContainer::WebM) {
            return Err(RecordError::Config("variable frame rate needs Matroska or WebM".into()));
        }
        // VFR stamps frames in microseconds; CFR counts frames.
        let enc_tb = if cfg.vfr { Rational(1, 1_000_000) } else { Rational(cfg.fps.den as i32, cfg.fps.num as i32) };
        let gop = (f64::from(cfg.fps.num) / f64::from(cfg.fps.den) * cfg.keyframe_seconds).round();
        let hdr10 = cfg.hdr.then(|| Hdr10::new(cfg.peak_nits));
        let encoder = open_video(&cfg.options, |options| {
            let mut ctx = codec::context::Context::new_with_codec(codec).encoder().video()?;
            ctx.set_width(w);
            ctx.set_height(h);
            ctx.set_format(pix);
            if let Some(gpu) = &cfg.gpu {
                crate::gpu::attach(&mut ctx, gpu)?;
            }
            ctx.set_time_base(enc_tb);
            ctx.set_frame_rate(Some(Rational(cfg.fps.num as i32, cfg.fps.den as i32)));
            ctx.set_gop(gop.max(1.0) as u32);
            // Closed GOPs: a key frame never has leading frames that need the previous part.
            let mut flags = codec::Flags::CLOSED_GOP;
            ctx.set_color_range(color::Range::MPEG);
            if cfg.hdr {
                ctx.set_colorspace(color::Space::BT2020NCL);
                ctx.set_color_primaries(color::Primaries::BT2020);
                ctx.set_color_transfer_characteristic(color::TransferCharacteristic::SMPTE2084);
            } else {
                ctx.set_colorspace(color::Space::BT709);
                ctx.set_color_primaries(color::Primaries::BT709);
                ctx.set_color_transfer_characteristic(color::TransferCharacteristic::BT709);
            }
            if let Some(meta) = hdr10 {
                // SAFETY: the context is live and not open yet.
                unsafe { meta.attach_to_context(ctx.as_mut_ptr()) };
            }
            if global {
                flags |= codec::Flags::GLOBAL_HEADER;
            }
            ctx.set_flags(flags);
            Ok(ctx.open_with(options)?)
        })?;

        let mut worker = Self {
            cfr: Cfr::new(cfg.fps),
            vfr: Vfr::default(),
            cfg,
            namer,
            stats,
            encoder,
            pix,
            enc_tb,
            hdr10,
            converter: None,
            hdr16: Vec::new(),
            unpack: None,
            download_buf: frame::Video::empty(),
            sw_pool: Vec::new(),
            last: None,
            out: None,
            closing: Vec::new(),
            audio: Vec::new(),
            anchored: false,
            lead: Lead::default(),
            horizon: i64::MIN,
            part: 0,
            files: Vec::new(),
            ring: None,
        };
        worker.ring = worker
            .cfg
            .replay_seconds
            .map(|seconds| Ring::with_storage(seconds, worker.cfg.audio.len(), &worker.cfg.replay_storage));
        for track in &worker.cfg.audio {
            let enc = AudioEncoder::open(track, global)?;
            worker.audio.push(AudioTrack {
                enc,
                title: track.title.clone(),
                pending: Vec::new(),
                to_skip: 0,
                held: std::collections::VecDeque::new(),
            });
        }
        if let Some((octx, path0)) = first {
            worker.begin_part(octx, path0)?;
        }
        Ok(worker)
    }

    /// The first video frame fixes the media's time zero. Audio starts at the clock origin, so the audio that came
    /// before the frame is cut: both streams then agree on what "0" is.
    fn anchor(&mut self, t: i64) -> Result<(), RecordError> {
        if self.anchored {
            return Ok(());
        }
        self.anchored = true;
        let skip = (i128::from(self.lead.in_sound(t)) * i128::from(SAMPLE_RATE) + 500_000_000) / 1_000_000_000;
        for i in 0..self.audio.len() {
            self.audio[i].to_skip = skip as usize;
            let pending = std::mem::take(&mut self.audio[i].pending);
            self.audio_in(i, pending)?;
        }
        Ok(())
    }

    fn audio_in(&mut self, track: usize, samples: Vec<f32>) -> Result<(), RecordError> {
        let Some(t) = self.audio.get_mut(track) else {
            return Ok(());
        };
        if !self.anchored {
            t.pending.extend_from_slice(&samples);
            return Ok(());
        }
        let channels = t.enc.channels();
        let skip = t.to_skip.min(samples.len() / channels);
        t.to_skip -= skip;
        let samples = &samples[skip * channels..];
        if samples.is_empty() {
            return Ok(());
        }
        let packets = t.enc.push(samples)?;
        t.held.extend(packets);
        self.write_ready_audio()
    }

    /// Video pts (encoder time base) as audio samples.
    fn pts_to_samples(&self, pts: i64) -> i64 {
        samples_of(self.enc_tb, pts)
    }

    /// Writes the held audio packets that the video has caught up with.
    fn write_ready_audio(&mut self) -> Result<(), RecordError> {
        self.write_audio_before(self.horizon)
    }

    /// Writes the held audio packets that start at or before `limit` samples (media time).
    fn write_audio_before(&mut self, limit: i64) -> Result<(), RecordError> {
        for i in 0..self.audio.len() {
            while self.audio[i].held.front().is_some_and(|p| p.pts().unwrap_or(0) <= limit) {
                if let Some(mut packet) = self.audio[i].held.pop_front() {
                    self.write_audio(i, &mut packet)?;
                }
            }
        }
        Ok(())
    }

    fn write_audio(&mut self, track: usize, packet: &mut Packet) -> Result<(), RecordError> {
        if let (Some(ring), Some(pts)) = (&mut self.ring, packet.pts()) {
            ring.push_audio(track, pts, packet);
        }
        let Some(out) = &mut self.out else {
            return Ok(());
        };
        let Some(pts) = packet.pts().map(|p| p - out.audio_cut) else {
            return Ok(());
        };
        // Packets wholly before the cut belong to the previous part. The one that reaches the cut is kept: it is the
        // encoder's priming at the start of a recording and the overlap the decoder needs at the start of a later part;
        // its time before zero is left out of playback by the container.
        if pts + packet.duration() < 0 {
            return Ok(());
        }
        packet.set_pts(Some(pts));
        packet.set_dts(packet.dts().map(|d| d - out.audio_cut));
        let tb = out.audio_tb.get(track).copied().unwrap_or(self.enc_tb);
        packet.rescale_ts(Rational(1, SAMPLE_RATE as i32), tb);
        packet.set_stream(1 + track);
        packet.write_interleaved(&mut out.octx)?;
        Ok(())
    }

    /// Encodes the tail of every track and writes everything still held.
    fn finish_audio(&mut self) -> Result<(), RecordError> {
        if !self.anchored {
            self.anchor(0)?;
        }
        for i in 0..self.audio.len() {
            let tail = self.audio[i].enc.finish()?;
            self.audio[i].held.extend(tail);
        }
        self.write_audio_before(i64::MAX)
    }

    fn begin_part(&mut self, octx: format::context::Output, path: PathBuf) -> Result<(), RecordError> {
        self.files.push(path);
        self.out = Some(self.new_output(octx)?);
        Ok(())
    }

    /// The streams of this recording's files.
    fn layout(&self) -> Layout {
        Layout {
            container: self.cfg.container,
            video: codec::Parameters::from(&self.encoder),
            audio: self.audio.iter().map(|t| (codec::Parameters::from(&t.enc.encoder), t.title.clone())).collect(),
            sdr_white: self.cfg.hdr.then_some(self.cfg.sdr_white_nits),
            enc_tb: self.enc_tb,
        }
    }

    /// A file of this recording, written as it goes.
    fn new_output(&self, octx: format::context::Output) -> Result<Output, RecordError> {
        open_output(&self.layout(), octx, true)
    }

    /// The packets of a save and what writing them needs: the file is written by whoever asked, not here.
    fn take_replay(&self) -> Result<ReplayTake, RecordError> {
        let seconds =
            self.cfg.replay_seconds.ok_or_else(|| RecordError::Config("this recording has no replay buffer".into()))?;
        let snapshot = self
            .ring
            .as_ref()
            .and_then(|r| r.snapshot(seconds))
            .ok_or_else(|| RecordError::Config("the replay buffer is still empty".into()))?;
        Ok(ReplayTake { snapshot, layout: self.layout() })
    }

    fn drain_audio(&mut self, audio_rx: &Receiver<(usize, Vec<f32>)>) -> Result<(), RecordError> {
        while let Ok((track, samples)) = audio_rx.try_recv() {
            self.audio_in(track, samples)?;
        }
        Ok(())
    }

    fn set_last(&mut self, next: Last) {
        if let Some(Last::Sw(prev)) = self.last.replace(next)
            && self.sw_pool.len() < 16
        {
            self.sw_pool.push(prev);
        }
    }

    fn take_sw_frame(&mut self, w: u32, h: u32) -> frame::Video {
        if let Some(i) =
            self.sw_pool.iter().position(|f| (f.format(), f.width(), f.height()) == (self.pix, w, h) && writable(f))
        {
            return self.sw_pool.swap_remove(i);
        }
        frame::Video::new(self.pix, w, h)
    }

    fn run(mut self, rx: &Receiver<Cmd>, audio_rx: &Receiver<(usize, Vec<f32>)>) -> Result<Summary, RecordError> {
        let mut stop_at = None;
        while let Ok(cmd) = rx.recv() {
            self.drain_audio(audio_rx)?;
            if !self.anchored {
                match &cmd {
                    Cmd::Pause(t) => self.lead.pause(*t),
                    Cmd::Resume(t) => self.lead.resume(*t),
                    _ => {}
                }
            }
            let emits = match cmd {
                Cmd::AudioWake => continue,
                // Paused before the first frame: this one is not recorded, so it is not time zero.
                Cmd::Frame(_, frame) if !self.anchored && self.lead.paused_at.is_some() => {
                    (*frame).recycle(&self.cfg.buffers);
                    continue;
                }
                Cmd::Frame(t, frame) if self.cfg.vfr => {
                    self.anchor(t)?;
                    if let Some(pts) = self.vfr.stamp(t) {
                        let next = self.prepare(*frame)?;
                        self.set_last(next);
                        self.send(pts)?;
                    } else {
                        (*frame).recycle(&self.cfg.buffers);
                    }
                    continue;
                }
                // A still screen sends no frame: the sound must not wait for the next one to be written (nor to reach
                // the replay). Frames come in time order, so none will start before `t` less the time the encoder may
                // still hold: the sound before that goes.
                Cmd::Tick(t) if self.cfg.vfr => {
                    if let Some(media) = self.vfr.media_us(t - VFR_AUDIO_LAG_NS) {
                        let reached = self.pts_to_samples(media);
                        if reached > self.horizon {
                            self.horizon = reached;
                            self.write_ready_audio()?;
                        }
                    }
                    continue;
                }
                Cmd::Pause(t) if self.cfg.vfr => {
                    self.vfr.pause(t);
                    continue;
                }
                Cmd::Resume(t) if self.cfg.vfr => {
                    self.vfr.resume(t);
                    continue;
                }
                Cmd::Frame(t, frame) => {
                    self.anchor(t)?;
                    let emits = self.cfr.on_frame(t);
                    self.emit(&emits, Some(*frame))?;
                    continue;
                }
                Cmd::Tick(t) => self.cfr.on_tick(t),
                Cmd::Pause(t) => self.cfr.pause(t),
                Cmd::Resume(t) => {
                    self.cfr.resume(t);
                    continue;
                }
                Cmd::Save(reply) => {
                    let _ = reply.send(self.take_replay());
                    continue;
                }
                Cmd::Stop(t) => {
                    stop_at = Some(t);
                    break;
                }
            };
            self.emit(&emits, None)?;
        }
        if let Some(t) = stop_at.filter(|_| !self.cfg.vfr) {
            let emits = self.cfr.finish(t);
            self.emit(&emits, None)?;
        }
        self.drain_audio(audio_rx)?;
        self.finish()
    }

    /// Sends the planned frames to the encoder. `new` is the frame for the `Emit::New` slot.
    fn emit(&mut self, emits: &[Emit], mut new: Option<Input>) -> Result<(), RecordError> {
        for e in emits {
            match *e {
                Emit::New(i) => {
                    if let Some(input) = new.take() {
                        let next = self.prepare(input)?;
                        self.set_last(next);
                        self.send(i)?;
                    }
                }
                Emit::Repeat(i) => self.send(i)?,
            }
        }
        if let Some(unused) = new {
            unused.recycle(&self.cfg.buffers);
        }
        Ok(())
    }

    /// Software frames are converted and scaled here; GPU frames already are.
    fn prepare(&mut self, input: Input) -> Result<Last, RecordError> {
        let feed = self.cfg.gpu.as_ref().map(|g| g.feed());
        Ok(match (input, feed) {
            (Input::Cpu(frame), _) => {
                let converted = self.convert(&frame)?;
                self.cfg.buffers.give(frame.data);
                Last::Sw(converted)
            }
            (Input::Hw(frame), Some(crate::gpu::Feed::Qsv)) => {
                let gpu = self.cfg.gpu.as_ref().ok_or(RecordError::Worker)?;
                Last::Hw(gpu.to_qsv(&frame)?)
            }
            (Input::Hw(frame), Some(crate::gpu::Feed::Download)) => Last::Sw(self.download(&frame)?),
            (Input::Hw(frame), _) => Last::Hw(frame),
        })
    }

    /// A GPU frame in system memory, in the encoder's pixel format.
    fn download(&mut self, frame: &HwFrame) -> Result<frame::Video, RecordError> {
        let gpu = self.cfg.gpu.as_ref().ok_or(RecordError::Worker)?.clone();
        gpu.download_into(frame, &mut self.download_buf)?;
        let (got_fmt, got_w, got_h) =
            (self.download_buf.format(), self.download_buf.width(), self.download_buf.height());
        if got_fmt == self.pix {
            let mut fresh = self.take_sw_frame(got_w, got_h);
            std::mem::swap(&mut fresh, &mut self.download_buf);
            return Ok(fresh);
        }
        if self.unpack.as_ref().is_none_or(|(_, from)| *from != got_fmt) {
            let ctx = scaling::Context::get(got_fmt, got_w, got_h, self.pix, got_w, got_h, scaling::Flags::POINT)?;
            self.unpack = Some((ctx, got_fmt));
        }
        let mut out = self.take_sw_frame(got_w, got_h);
        if let Some((ctx, _)) = &mut self.unpack {
            ctx.run(&self.download_buf, &mut out)?;
        }
        Ok(out)
    }

    fn convert(&mut self, src: &VideoFrame) -> Result<frame::Video, RecordError> {
        let (ow, oh) = self.cfg.output_size;
        let (left, top, width, height) =
            crate::validate::crop_rect((src.width, src.height), self.cfg.zone, self.cfg.crop);
        let mut output = self.take_sw_frame(ow, oh);
        if self.converter.is_none() {
            self.converter = Some(convert::Converter::new()?);
        }
        // Half-float HDR frames become 16-bit PQ RGB first (cropped before PQ conversion); swscale does the rest.
        let (format, bytes, stride, start) = match src.format {
            FrameFormat::Bgra8 => {
                (Pixel::BGRA, &src.data[..], src.stride, top as usize * src.stride + left as usize * 4)
            }
            FrameFormat::ScRgbHalf => {
                let src_start = top as usize * src.stride + left as usize * 8;
                let cropped =
                    src.data.get(src_start..).ok_or_else(|| RecordError::Config("frame buffer too small".into()))?;
                crate::hdr::scrgb_half_to_pq(cropped, width, height, src.stride, &mut self.hdr16)
                    .ok_or_else(|| RecordError::Config("frame buffer too small".into()))?;
                (Pixel::RGB48LE, &self.hdr16[..], width as usize * 6, 0)
            }
        };
        let rows = convert::Rows {
            bytes: bytes.get(start..).ok_or_else(|| RecordError::Config("frame buffer too small".into()))?,
            stride,
            width,
            height,
            format,
        };
        if let Some(converter) = &mut self.converter {
            converter.run(&rows, &mut output, self.cfg.hdr)?;
        }
        Ok(output)
    }

    fn send(&mut self, index: u64) -> Result<(), RecordError> {
        match &mut self.last {
            None => return Ok(()),
            Some(Last::Sw(frame)) => {
                if let Some(meta) = self.hdr10 {
                    // SAFETY: a live frame.
                    unsafe { meta.attach_to_frame(frame.as_mut_ptr()) };
                }
                frame.set_pts(Some(index as i64));
                self.encoder.send_frame(frame)?;
            }
            Some(Last::Hw(frame)) => {
                // SAFETY: the frame is a live D3D11 `AVFrame`; the encoder takes its own reference to the pixels, so
                // the same frame can be sent again for a repeat.
                let code = unsafe {
                    if let Some(meta) = self.hdr10 {
                        meta.attach_to_frame(frame.as_ptr());
                    }
                    (*frame.as_ptr()).pts = index as i64;
                    ffi::avcodec_send_frame(self.encoder.as_mut_ptr(), frame.as_ptr())
                };
                if code < 0 {
                    return Err(RecordError::Ffmpeg(format!("avcodec_send_frame: {code}")));
                }
            }
        }
        self.stats.encoded.fetch_add(1, Ordering::Relaxed);
        self.drain()
    }

    fn drain(&mut self) -> Result<(), RecordError> {
        let mut packet = Packet::empty();
        while received(self.encoder.receive_packet(&mut packet))? {
            self.write(&mut packet)?;
        }
        Ok(())
    }

    fn split_due(&self, out: &Output, packet: &Packet) -> bool {
        if !packet.is_key() || out.packets == 0 {
            return false;
        }
        match self.cfg.split {
            Split::Off => false,
            Split::Bytes(limit) => out.bytes >= limit,
            Split::Duration(limit) => {
                let elapsed = packet.pts().unwrap_or(0) - out.first_pts;
                let seconds = elapsed as f64 * f64::from(self.enc_tb.0) / f64::from(self.enc_tb.1);
                seconds >= limit.as_secs_f64()
            }
        }
    }

    fn write(&mut self, packet: &mut Packet) -> Result<(), RecordError> {
        self.stats.written.fetch_add(packet.size() as u64, Ordering::Relaxed);
        let video_pts = packet.pts().unwrap_or(0);
        let reached = self.pts_to_samples(video_pts);
        if let Some(ring) = &mut self.ring {
            ring.push_video(reached, packet);
        }
        let due = self.out.as_ref().is_some_and(|o| self.split_due(o, packet));
        if due {
            // The audio before the cut belongs to the part that ends.
            let cut = self.pts_to_samples(packet.pts().unwrap_or(0));
            self.write_audio_before(cut - 1)?;
            self.close_part(true)?;
            self.part += 1;
            let path = (self.namer)(self.part);
            let octx = format::output_as(&path, self.cfg.container.muxer())?;
            self.begin_part(octx, path)?;
        }
        let enc_tb = self.enc_tb;
        if let Some(out) = &mut self.out {
            let offset = *out.offset.get_or_insert_with(|| {
                out.first_pts = packet.pts().unwrap_or(0);
                out.first_pts
            });
            let first_pts = out.first_pts;
            let size = packet.size();
            packet.set_pts(packet.pts().map(|p| p - offset));
            packet.set_dts(packet.dts().map(|d| d - offset));
            packet.rescale_ts(self.enc_tb, out.stream_tb);
            packet.set_stream(0);
            packet.write_interleaved(&mut out.octx)?;
            out.packets += 1;
            out.bytes += size as u64;
            if out.packets == 1 {
                out.audio_cut = samples_of(enc_tb, first_pts);
            }
        }
        self.horizon = self.horizon.max(reached);
        self.write_ready_audio()
    }

    /// Writes the trailer (a hybrid MP4 then turns classic). During live splits, `background` finalizes the old file
    /// off the encoder thread so rewriting a large hybrid MP4 never drops frames.
    fn close_part(&mut self, background: bool) -> Result<(), RecordError> {
        let Some(mut out) = self.out.take() else {
            return Ok(());
        };
        if background {
            // Reap completed trailer writers so OS thread handles do not accumulate and disk-full errors surface early.
            let mut i = 0;
            while i < self.closing.len() {
                if self.closing[i].is_finished() {
                    self.closing.swap_remove(i).join().map_err(|_| RecordError::Worker)??;
                } else {
                    i += 1;
                }
            }
            let handle = std::thread::Builder::new()
                .name("vixeeny-trailer".into())
                .spawn(move || {
                    out.octx.write_trailer()?;
                    Ok(())
                })
                .map_err(|e| RecordError::Io(e.to_string()))?;
            self.closing.push(handle);
            return Ok(());
        }
        out.octx.write_trailer()?;
        Ok(())
    }

    fn finish(mut self) -> Result<Summary, RecordError> {
        self.encoder.send_eof()?;
        self.drain()?;
        self.finish_audio()?;
        self.close_part(false)?;
        for handle in self.closing {
            handle.join().map_err(|_| RecordError::Worker)??;
        }
        Ok(Summary {
            files: self.files,
            frames: if self.cfg.vfr { self.stats.encoded.load(Ordering::Relaxed) } else { self.cfr.emitted() },
            repeated: self.cfr.repeated,
            dropped_by_clock: self.cfr.dropped,
            dropped_by_queue: self.stats.queue_dropped.load(Ordering::Relaxed),
        })
    }
}

/// The streams of a file (video, then the audio tracks) and its header; `live` as in
/// [`OutputContainer::header_options`].
fn open_output(layout: &Layout, mut octx: format::context::Output, live: bool) -> Result<Output, RecordError> {
    let mut stream = octx.add_stream(None::<ffmpeg_next::Codec>)?;
    stream.set_parameters(layout.video.clone());
    // The encoder's time base: without one, MP4 takes 1/90000, where a frame of 59.94 or 165 fps is not a whole number
    // of ticks (the muxer may still pick a finer one).
    stream.set_time_base(layout.enc_tb);
    for (parameters, title) in &layout.audio {
        let mut stream = octx.add_stream(None::<ffmpeg_next::Codec>)?;
        stream.set_parameters(parameters.clone());
        stream.set_time_base(Rational(1, SAMPLE_RATE as i32));
        let mut meta = Dictionary::new();
        meta.set("title", title);
        // MP4 keeps a stream's name in the handler, not in a title tag.
        meta.set("handler_name", title);
        stream.set_metadata(meta);
    }
    if let Some(white) = layout.sdr_white {
        let mut tags = Dictionary::new();
        tags.set(crate::hdr::SDR_WHITE_TAG, &white.clamp(1.0, 10_000.0).round().to_string());
        octx.set_metadata(tags);
    }
    octx.write_header_with(layout.container.header_options(live))?;
    let stream_tb = octx.stream(0).map_or(layout.enc_tb, |s| s.time_base());
    let audio_tb = (0..layout.audio.len())
        .map(|i| octx.stream(1 + i).map_or(Rational(1, SAMPLE_RATE as i32), |s| s.time_base()))
        .collect();
    Ok(Output { octx, stream_tb, offset: None, first_pts: 0, packets: 0, bytes: 0, audio_tb, audio_cut: 0 })
}

/// Returns whether `a` and `b` share codec id and (for video) dimensions, or (for audio) sample rate.
fn params_compatible(a: &ffmpeg_next::codec::Parameters, b: &ffmpeg_next::codec::Parameters, is_video: bool) -> bool {
    if a.id() != b.id() {
        return false;
    }
    // SAFETY: `a` and `b` are live `AVCodecParameters` owned by FFmpeg.
    unsafe {
        let (pa, pb) = (&*a.as_ptr(), &*b.as_ptr());
        if is_video {
            pa.width == pb.width && pa.height == pb.height && pa.format == pb.format
        } else {
            pa.sample_rate == pb.sample_rate
        }
    }
}

/// Remuxes up to the last `keep_seconds` of `prefix_path` into `out` when its streams match `layout`. Returns
/// `Some((video_end_ts_in_out_tb, audio_end_ts_in_audio_tb, seconds_written))`, or `None` if incompatible or empty.
fn write_prefix(
    out: &mut Output,
    layout: &Layout,
    prefix_path: &std::path::Path,
    keep_seconds: f64,
) -> Result<Option<(i64, Vec<i64>, f64)>, RecordError> {
    if keep_seconds <= 0.1 {
        return Ok(None);
    }
    let mut ictx = format::input(prefix_path)?;
    let expected_streams = 1 + layout.audio.len();
    if ictx.nb_streams() as usize != expected_streams {
        return Ok(None);
    }
    let in_tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
    // Verify video stream 0 and every audio stream match our output layout.
    let Some(vstream) = ictx.stream(0) else {
        return Ok(None);
    };
    if !params_compatible(&vstream.parameters(), &layout.video, true) {
        return Ok(None);
    }
    for (i, (aparams, _)) in layout.audio.iter().enumerate() {
        let Some(astream) = ictx.stream(1 + i) else {
            return Ok(None);
        };
        if !params_compatible(&astream.parameters(), aparams, false) {
            return Ok(None);
        }
    }
    let total_secs = if ictx.duration() > 0 { ictx.duration() as f64 / f64::from(ffi::AV_TIME_BASE) } else { 0.0 };
    let cutoff_secs = (total_secs - keep_seconds).max(0.0);

    let mut started = false;
    let mut v_origin_out = 0i64;
    let mut v_last_end = 0i64;
    let mut a_origin = vec![None::<i64>; layout.audio.len()];
    let mut a_last_end = vec![0i64; layout.audio.len()];
    let out_v_tb = out.stream_tb;
    let out_a_tbs = out.audio_tb.clone();

    for (stream, mut packet) in ictx.packets() {
        let idx = stream.index();
        if idx >= expected_streams {
            continue;
        }
        let in_tb = in_tbs[idx];
        if idx == 0 {
            let Some(pts) = packet.pts() else {
                continue;
            };
            let t_sec = pts as f64 * f64::from(in_tb.numerator()) / f64::from(in_tb.denominator().max(1));
            if !started {
                if t_sec < cutoff_secs || !packet.is_key() {
                    continue;
                }
                started = true;
                packet.rescale_ts(in_tb, out_v_tb);
                v_origin_out = packet.pts().unwrap_or(0);
            } else {
                packet.rescale_ts(in_tb, out_v_tb);
            }
            let new_pts = packet.pts().map(|p| p - v_origin_out);
            let new_dts = packet.dts().map(|d| d - v_origin_out);
            let dur = packet.duration().max(1);
            if let Some(p) = new_pts {
                v_last_end = v_last_end.max(p + dur);
            }
            packet.set_pts(new_pts);
            packet.set_dts(new_dts);
            packet.set_stream(0);
            packet.write_interleaved(&mut out.octx)?;
        } else if started {
            let track = idx - 1;
            let out_tb = out_a_tbs[track];
            packet.rescale_ts(in_tb, out_tb);
            let Some(pts) = packet.pts() else {
                continue;
            };
            let orig = *a_origin[track].get_or_insert(pts);
            let new_pts = pts - orig;
            let new_dts = packet.dts().map(|d| d - orig);
            let dur = packet.duration().max(1);
            a_last_end[track] = a_last_end[track].max(new_pts + dur);
            packet.set_pts(Some(new_pts));
            packet.set_dts(new_dts);
            packet.set_stream(idx);
            packet.write_interleaved(&mut out.octx)?;
        }
    }
    if !started || v_last_end <= 0 {
        return Ok(None);
    }
    let written_secs = v_last_end as f64 * f64::from(out_v_tb.numerator()) / f64::from(out_v_tb.denominator().max(1));
    Ok(Some((v_last_end, a_last_end, written_secs)))
}

/// Writes a replay: the packets of `snapshot`, video and audio merged by time, shifted by `(video_shift, audio_shifts)`
/// in the output stream time bases (zero when writing standalone, or the end of a prepended parked clip).
fn write_snapshot_at(
    out: &mut Output,
    snapshot: &Snapshot,
    enc_tb: Rational,
    video_shift: i64,
    audio_shifts: &[i64],
) -> Result<(), RecordError> {
    // The first packet is a key frame; its dts may be before its pts (encoder delay), as in a normal recording.
    let offset = snapshot.video.first().and_then(|(_, p)| p.pts()).unwrap_or(0);
    let cut = samples_of(enc_tb, offset);
    let mut next = vec![0_usize; snapshot.audio.len()];
    let mut video = snapshot.video.iter().peekable();
    loop {
        // The earliest of the next video packet and the next packet of every audio track.
        let video_t = video.peek().map(|(t, _)| *t);
        let audio_pick =
            snapshot.audio.iter().enumerate().filter_map(|(i, q)| q.get(next[i]).map(|(t, _)| (*t, i))).min();
        match (video_t, audio_pick) {
            (None, None) => break,
            (Some(vt), audio) if audio.is_none_or(|(at, _)| vt <= at) => {
                let Some((_, original)) = video.next() else {
                    break;
                };
                let mut packet = original.load().map_err(|e| RecordError::Io(e.to_string()))?;
                packet.set_pts(packet.pts().map(|p| p - offset));
                packet.set_dts(packet.dts().map(|d| d - offset));
                packet.rescale_ts(enc_tb, out.stream_tb);
                if video_shift > 0 {
                    packet.set_pts(packet.pts().map(|p| p + video_shift));
                    packet.set_dts(packet.dts().map(|d| d + video_shift));
                }
                packet.set_stream(0);
                packet.write_interleaved(&mut out.octx)?;
            }
            (_, Some((_, track))) => {
                let (_, original) = &snapshot.audio[track][next[track]];
                next[track] += 1;
                let mut packet = original.load().map_err(|e| RecordError::Io(e.to_string()))?;
                let Some(pts) = packet.pts().map(|p| p - cut) else {
                    continue;
                };
                if pts + packet.duration().max(0) < 0 {
                    continue; // ends before the key frame
                }
                packet.set_pts(Some(pts));
                packet.set_dts(packet.dts().map(|d| d - cut));
                let tb = out.audio_tb.get(track).copied().unwrap_or(enc_tb);
                packet.rescale_ts(Rational(1, SAMPLE_RATE as i32), tb);
                let shift = audio_shifts.get(track).copied().unwrap_or(0);
                if shift > 0 {
                    packet.set_pts(packet.pts().map(|p| p + shift));
                    packet.set_dts(packet.dts().map(|d| d + shift));
                }
                packet.set_stream(1 + track);
                packet.write_interleaved(&mut out.octx)?;
            }
            (Some(_), None) => unreachable!("handled by the first arm"),
        }
    }
    Ok(())
}

/// Nobody else (the encoder) holds a reference to the pixels of `frame`.
fn writable(frame: &frame::Video) -> bool {
    // SAFETY: a live frame; the call only reads the reference counts of its buffers.
    unsafe { ffi::av_frame_is_writable(frame.as_ptr().cast_mut()) > 0 }
}
