// SPDX-License-Identifier: GPL-3.0-or-later
//! The replay buffer: a ring of encoded packets, in RAM or in temporary files on disk, cut on key frames. Nothing is
//! re-encoded: a save remuxes the last seconds of packets into a file.
//!
//! Times are media time in audio samples (48 kHz), the same unit for video and audio.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ffmpeg_next::packet::{Mut, Ref};
use ffmpeg_next::{Packet, ffi};

use crate::audio::SAMPLE_RATE;
use crate::registry::Family;

/// A packet shared between the ring and a save in progress, without copying its data.
pub fn share(packet: &Packet) -> Packet {
    let mut copy = Packet::empty();
    // SAFETY: both are valid `AVPacket`s; the reference counts the data buffer, so the copy owns its own fields
    // (timestamps) over the same bytes.
    unsafe { ffi::av_packet_ref(copy.as_mut_ptr(), packet.as_ptr()) };
    copy
}

/// What the ring holds for `seconds` of replay at the given bitrates (video + all audio tracks, in kbit/s). One more
/// key frame interval is kept beyond the duration, so a save always starts on a key frame at least `seconds` back.
pub fn estimate_ram_bytes(total_kbps: u32, seconds: u32, keyframe_seconds: f64) -> u64 {
    let span = f64::from(seconds) + keyframe_seconds;
    (f64::from(total_kbps) * 1000.0 / 8.0 * span) as u64
}

/// The bitrate (video and sound) a recording is expected to reach, in kbit/s: a generous guess for a busy game, as the
/// constant-quality modes follow the picture. `bitrate` is the video target of a custom variable-bitrate profile, when
/// it has one; `share` is what the preset spends next to the quality one (1).
pub fn expected_kbps(family: Family, (width, height): (u32, u32), fps: u32, share: f64, bitrate: Option<u32>) -> u32 {
    let video = bitrate.map_or_else(
        || {
            // The best-quality presets at 1080p and 60 fps.
            let base = match family {
                Family::H264 => 30_000.0,
                Family::Hevc | Family::Vp9 => 22_000.0,
                Family::Av1 => 18_000.0,
            };
            let pixels = f64::from(width) * f64::from(height) / (1920.0 * 1080.0);
            let scale = pixels.powf(0.8) * f64::from(fps.max(1)) / 60.0;
            base * scale * share
        },
        f64::from,
    );
    // The sound, a few tracks at most.
    (video as u32).saturating_add(512)
}

/// The bitrate `profile` is expected to reach with `encoder` at `size` (see [`expected_kbps`]).
pub fn profile_kbps(
    profile: &vixeeny_common::config::Video,
    encoder: &crate::registry::Encoder,
    size: (u32, u32),
) -> u32 {
    use crate::registry::{BITRATE_RANGE, rate_keys};
    let custom = profile.preset == "custom";
    let rated = custom && encoder.rate_mode(&profile.params).has_bitrate();
    let bitrate = rated
        .then(|| profile.params.get(rate_keys::BITRATE)?.parse::<u32>().ok())
        .flatten()
        .map(|rate| rate.clamp(BITRATE_RANGE.0 as u32, BITRATE_RANGE.1 as u32));
    expected_kbps(
        encoder.family,
        size,
        profile.fps,
        match profile.preset.as_str() {
            // Without B-frames, a little more for the same level.
            "performance" => 0.6,
            "balanced" | "small" => 0.5,
            _ => 1.0,
        },
        bitrate,
    )
}

/// The size of a replay of `seconds` at `kbps`, as the settings and the recorder estimate it.
pub fn expected_bytes(kbps: u32, seconds: u32) -> u64 {
    estimate_ram_bytes(kbps, clamp_seconds(seconds), 2.0)
}

/// Where `storage = "auto"` keeps a replay of `bytes`: in RAM up to [`ram_budget`] of the installed memory, on the disk
/// beyond.
pub fn fits_in_ram(bytes: u64, ram_bytes: u64) -> bool {
    bytes <= ram_budget(ram_bytes)
}

/// What a replay may take in RAM on a machine with `ram_bytes` installed: a quarter of what Windows and a game leave (8
/// GB for them), at most 4 GB. Nothing on 8 GB (the disk then), 2 GB on 16 GB, 4 GB from 24 GB.
pub fn ram_budget(ram_bytes: u64) -> u64 {
    const KEPT: u64 = 8 << 30;
    const MAX: u64 = 4 << 30;
    (ram_bytes.saturating_sub(KEPT) / 4).min(MAX)
}

/// Whether the RAM free right now holds a replay of `bytes` and still leaves 4 GB to the rest (a game already loaded, a
/// browser...).
pub fn fits_in_free_ram(bytes: u64, free_bytes: u64) -> bool {
    bytes.saturating_add(4 << 30) <= free_bytes
}

/// The allowed durations: 5 s to 30 min, in steps of 5 s.
pub fn clamp_seconds(seconds: u32) -> u32 {
    (seconds.clamp(5, 1800) + 2) / 5 * 5
}

/// The RAM a ring meant for the disk takes at most once the disk failed: it was on the disk because the replay did not
/// fit well in RAM, so the oldest seconds go first beyond this.
const FALLBACK_RAM_BYTES: usize = 1 << 30;

/// Where the packets of a ring are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    Ram,
    /// Temporary files in this folder (a sub-folder per ring, removed with it).
    Disk(PathBuf),
}

/// A segment file holds this much before the next key frame starts a new one.
const SEGMENT_BYTES: u64 = 32 << 20;
/// Written to the file in blocks of about this size.
const WRITE_BLOCK: usize = 1 << 20;

struct SegInner {
    file: Option<File>,
    pending: Vec<u8>,
    flushed: u64,
}

impl SegInner {
    fn flush(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let file = self.file.as_ref().ok_or_else(|| io::Error::other("replay segment closed"))?;
        write_all_at(file, self.flushed, &self.pending)?;
        self.flushed += self.pending.len() as u64;
        self.pending.clear();
        Ok(())
    }
}

/// One file of packet data; deleted asynchronously when the last packet that lives in it is forgotten (a save in
/// progress keeps it alive).
struct Segment {
    path: PathBuf,
    /// Separate read handle (its own kernel file object) for lock-free positional reads of already-flushed bytes during
    /// replay saves.
    reader: Option<File>,
    flushed: std::sync::atomic::AtomicU64,
    inner: Mutex<SegInner>,
}

impl Segment {
    fn create(path: PathBuf) -> io::Result<Arc<Self>> {
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path)?;
        // Open a distinct kernel file object rather than `try_clone()` (`DuplicateHandle`): on Windows, duplicated
        // synchronous handles share one file pointer, so concurrent `seek_read` and `seek`+`write` would race.
        let reader = File::open(&path)?;
        Ok(Arc::new(Self {
            path,
            reader: Some(reader),
            flushed: std::sync::atomic::AtomicU64::new(0),
            inner: Mutex::new(SegInner { file: Some(file), pending: Vec::new(), flushed: 0 }),
        }))
    }

    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, SegInner>> {
        self.inner.lock().map_err(|_| io::Error::other("replay segment lock poisoned"))
    }

    /// Appends `data`; gives its offset.
    fn append(&self, data: &[u8]) -> io::Result<u64> {
        let mut inner = self.lock()?;
        let offset = inner.flushed + inner.pending.len() as u64;
        inner.pending.extend_from_slice(data);
        if inner.pending.len() >= WRITE_BLOCK {
            inner.flush()?;
            self.flushed.store(inner.flushed, std::sync::atomic::Ordering::Release);
        }
        Ok(offset)
    }

    fn len(&self) -> u64 {
        self.lock().map_or(0, |i| i.flushed + i.pending.len() as u64)
    }

    fn read_into(&self, offset: u64, data: &mut [u8]) -> io::Result<()> {
        let end = offset.checked_add(data.len() as u64).ok_or_else(|| io::Error::other("packet offset overflow"))?;
        // Fast path: packet lies completely within already-flushed bytes — read lock-free without stalling the live
        // encoder thread on `self.inner`.
        if end <= self.flushed.load(std::sync::atomic::Ordering::Acquire)
            && let Some(reader) = &self.reader
        {
            return read_exact_at(reader, offset, data);
        }
        let inner = self.lock()?;
        if end > inner.flushed + inner.pending.len() as u64 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "packet exceeds replay segment"));
        }
        let disk = inner.flushed.saturating_sub(offset).min(data.len() as u64) as usize;
        if disk > 0 {
            let file = inner.file.as_ref().ok_or_else(|| io::Error::other("replay segment closed"))?;
            read_exact_at(file, offset, &mut data[..disk])?;
        }
        let pending = (offset + disk as u64).saturating_sub(inner.flushed) as usize;
        let rest = data.len() - disk;
        data[disk..].copy_from_slice(&inner.pending[pending..pending + rest]);
        Ok(())
    }
}

fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt as _;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt as _;
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_read(buf, offset)?;
        #[cfg(unix)]
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF in replay segment"));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

fn write_all_at(file: &File, mut offset: u64, mut buf: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt as _;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt as _;
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_write(buf, offset)?;
        #[cfg(unix)]
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write replay segment"));
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

enum DeleteJob {
    Remove(PathBuf, Option<File>, Option<File>),
    RemoveDir(PathBuf),
    #[cfg(test)]
    Drain(std::sync::mpsc::Sender<()>),
}

fn delete_channel() -> &'static std::sync::mpsc::Sender<DeleteJob> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<DeleteJob>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<DeleteJob>();
        let _ = std::thread::Builder::new().name("replay-rm".into()).stack_size(64 * 1024).spawn(move || {
            while let Ok(job) = rx.recv() {
                match job {
                    DeleteJob::Remove(p, reader, writer) => {
                        // Close both handles before unlinking so Windows removes the directory entry immediately.
                        drop(reader);
                        drop(writer);
                        let _ = std::fs::remove_file(&p);
                        // The last file of a ring that is gone (a save held it) takes the folder along; while others
                        // are left, the folder stays.
                        if let Some(dir) = p.parent()
                            && dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ring-"))
                            && !live_rings().contains(dir)
                        {
                            let _ = std::fs::remove_dir(dir);
                        }
                    }
                    DeleteJob::RemoveDir(dir) => {
                        let _ = std::fs::remove_dir(dir);
                    }
                    #[cfg(test)]
                    DeleteJob::Drain(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        tx
    })
}

fn delete_async(path: PathBuf, reader: Option<File>, writer: Option<File>) {
    if let Err(std::sync::mpsc::SendError(DeleteJob::Remove(path, reader, writer))) =
        delete_channel().send(DeleteJob::Remove(path, reader, writer))
    {
        drop(reader);
        drop(writer);
        let _ = std::fs::remove_file(path);
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        let reader = self.reader.take();
        let writer = self.inner.get_mut().ok().and_then(|inner| inner.file.take());
        delete_async(std::mem::take(&mut self.path), reader, writer);
    }
}

/// A packet kept in a segment file: its data is on disk, its timestamps here.
pub struct DiskPacket {
    segment: Arc<Segment>,
    offset: u64,
    len: usize,
    pts: Option<i64>,
    dts: Option<i64>,
    duration: i64,
    flags: ffmpeg_next::codec::packet::Flags,
}

/// A packet of the ring, in RAM or on disk.
#[derive(Clone)]
pub enum Held {
    Ram(Arc<Packet>),
    Disk(Arc<DiskPacket>),
}

impl Held {
    pub fn size(&self) -> usize {
        match self {
            Self::Ram(p) => p.size(),
            Self::Disk(d) => d.len,
        }
    }

    pub fn pts(&self) -> Option<i64> {
        match self {
            Self::Ram(p) => p.pts(),
            Self::Disk(d) => d.pts,
        }
    }

    pub fn duration(&self) -> i64 {
        match self {
            Self::Ram(p) => p.duration(),
            Self::Disk(d) => d.duration,
        }
    }

    pub fn is_key(&self) -> bool {
        match self {
            Self::Ram(p) => p.is_key(),
            Self::Disk(d) => d.flags.contains(ffmpeg_next::codec::packet::Flags::KEY),
        }
    }

    /// A packet to write: shares the data in RAM, reads it back from the file on disk.
    pub fn load(&self) -> io::Result<Packet> {
        match self {
            Self::Ram(p) => Ok(share(p)),
            Self::Disk(d) => {
                let mut packet = Packet::new(d.len);
                if d.len > 0 {
                    let data = packet
                        .data_mut()
                        .filter(|data| data.len() == d.len)
                        .ok_or_else(|| io::Error::other("cannot allocate replay packet"))?;
                    d.segment.read_into(d.offset, data)?;
                }
                packet.set_pts(d.pts);
                packet.set_dts(d.dts);
                packet.set_duration(d.duration);
                packet.set_flags(d.flags);
                Ok(packet)
            }
        }
    }
}

/// The folders of this program's rings: an empty one is still to be filled.
fn live_rings() -> std::sync::MutexGuard<'static, std::collections::HashSet<PathBuf>> {
    static LIVE: std::sync::LazyLock<Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::LazyLock::new(Mutex::default);
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The folder and the current segment of a ring that keeps its packets on disk.
struct DiskStore {
    dir: PathBuf,
    current: Option<Arc<Segment>>,
    next_id: u32,
}

impl DiskStore {
    fn new(base: &Path) -> io::Result<Self> {
        // Folders left by a crash are removed once they are a day old.
        if let Ok(entries) = std::fs::read_dir(base) {
            for entry in entries.flatten() {
                // Only the rings' own folders (never a link): the base may be shared.
                let ours = entry.file_name().to_string_lossy().starts_with("ring-")
                    && entry.file_type().is_ok_and(|t| t.is_dir());
                if !ours {
                    continue;
                }
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() > 24 * 3600);
                // (A replay that has run for days is still writing to its own.)
                if old && !live_rings().contains(&entry.path()) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        static RINGS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = RINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = base.join(format!("ring-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        live_rings().insert(dir.clone());
        Ok(Self { dir, current: None, next_id: 0 })
    }

    /// Writes `packet`; a key frame may start a new segment.
    fn store(&mut self, packet: &Packet, may_roll: bool) -> io::Result<Held> {
        let roll = self.current.as_ref().is_none_or(|s| may_roll && s.len() >= SEGMENT_BYTES);
        if roll {
            let path = self.dir.join(format!("seg-{}.bin", self.next_id));
            self.next_id += 1;
            self.current = Some(Segment::create(path)?);
        }
        let segment = self.current.as_ref().ok_or_else(|| io::Error::other("no segment"))?;
        let data = packet.data().unwrap_or_default();
        let offset = segment.append(data)?;
        Ok(Held::Disk(Arc::new(DiskPacket {
            segment: Arc::clone(segment),
            offset,
            len: data.len(),
            pts: packet.pts(),
            dts: packet.dts(),
            duration: packet.duration(),
            flags: packet.flags(),
        })))
    }
}

impl Drop for DiskStore {
    fn drop(&mut self) {
        self.current = None;
        // Enqueued after segment drops so `replay-rm` removes the directory right after unlinking its files.
        let dir = std::mem::take(&mut self.dir);
        live_rings().remove(&dir);
        if !dir.as_os_str().is_empty() && delete_channel().send(DeleteJob::RemoveDir(dir.clone())).is_err() {
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

struct Entry {
    /// Media time of the packet, in samples.
    t: i64,
    packet: Held,
}

/// A key frame and the packets up to the next one.
struct Gop {
    start: i64,
    packets: Vec<Entry>,
    bytes: usize,
}

/// What a save writes: everything from one key frame on.
pub struct Snapshot {
    /// Media time of the first (key) video packet.
    pub start: i64,
    /// `(time in samples, packet)` in order.
    pub video: Vec<(i64, Held)>,
    /// One list per audio track, packets from `start` on.
    pub audio: Vec<Vec<(i64, Held)>>,
}

pub struct Ring {
    /// How much to keep, in samples.
    keep: i64,
    gops: VecDeque<Gop>,
    audio: Vec<VecDeque<Entry>>,
    bytes: usize,
    newest: i64,
    store: Option<DiskStore>,
    /// The disk failed: the packets go to RAM, up to [`FALLBACK_RAM_BYTES`].
    fallback: bool,
}

impl Ring {
    pub fn new(seconds: u32, tracks: usize) -> Self {
        Self::with_storage(seconds, tracks, &Storage::Ram)
    }

    /// A ring on disk falls back to RAM when the folder cannot be used.
    pub fn with_storage(seconds: u32, tracks: usize, storage: &Storage) -> Self {
        let store = match storage {
            Storage::Ram => None,
            Storage::Disk(base) => {
                DiskStore::new(base).inspect_err(|e| tracing::warn!("replay on disk unavailable, using RAM: {e}")).ok()
            }
        };
        Self {
            keep: i64::from(seconds) * i64::from(SAMPLE_RATE),
            gops: VecDeque::new(),
            audio: (0..tracks).map(|_| VecDeque::new()).collect(),
            bytes: 0,
            newest: i64::MIN,
            // A disk that could not be used from the start is one that failed: RAM has the same bound.
            fallback: store.is_none() && matches!(storage, Storage::Disk(_)),
            store,
        }
    }

    /// Where a packet goes: the disk when there is one, else (or when writing fails) RAM.
    fn keep(&mut self, packet: &Packet, may_roll: bool) -> Held {
        if let Some(store) = &mut self.store {
            match store.store(packet, may_roll) {
                Ok(held) => return held,
                Err(e) => {
                    tracing::warn!(
                        "replay on disk failed, using RAM from now on (at most {FALLBACK_RAM_BYTES} bytes): {e}"
                    );
                    self.store = None;
                    self.fallback = true;
                }
            }
        }
        Held::Ram(Arc::new(share(packet)))
    }

    /// Compressed bytes held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn push_video(&mut self, t: i64, packet: &Packet) {
        let size = packet.size();
        if packet.is_key() || self.gops.is_empty() {
            // Packets before the first key frame cannot be decoded on their own: not kept.
            if !packet.is_key() {
                return;
            }
        }
        let entry = Entry { t, packet: self.keep(packet, packet.is_key()) };
        if packet.is_key() || self.gops.is_empty() {
            self.gops.push_back(Gop { start: t, packets: Vec::new(), bytes: 0 });
        }
        if let Some(gop) = self.gops.back_mut() {
            gop.packets.push(entry);
            gop.bytes += size;
        }
        self.bytes += size;
        self.newest = self.newest.max(t);
        self.trim();
    }

    pub fn push_audio(&mut self, track: usize, t: i64, packet: &Packet) {
        if track >= self.audio.len() {
            return;
        }
        let held = self.keep(packet, false);
        self.bytes += held.size();
        self.audio[track].push_back(Entry { t, packet: held });
        self.newest = self.newest.max(t);
        self.trim();
    }

    /// Drops the oldest key frame interval while the next one is still old enough to start from, or while a ring that
    /// fell back to RAM holds too much.
    fn trim(&mut self) {
        while self.gops.len() >= 2
            && (self.newest - self.gops[1].start >= self.keep || (self.fallback && self.bytes > FALLBACK_RAM_BYTES))
        {
            if let Some(old) = self.gops.pop_front() {
                self.bytes -= old.bytes;
            }
        }
        let Some(start) = self.gops.front().map(|g| g.start) else {
            return;
        };
        for queue in &mut self.audio {
            // One packet of margin: the first one may straddle the cut.
            while queue.get(1).is_some_and(|p| p.t <= start) {
                if let Some(old) = queue.pop_front() {
                    self.bytes -= old.packet.size();
                }
            }
        }
    }

    /// The last `seconds` (at most what the ring holds), from a key frame. `None` while empty.
    pub fn snapshot(&self, seconds: u32) -> Option<Snapshot> {
        let want = i64::from(seconds) * i64::from(SAMPLE_RATE);
        // The oldest key frame that is no more than `want` back; else the newest one.
        let first =
            self.gops.iter().position(|g| self.newest - g.start <= want).unwrap_or(self.gops.len().checked_sub(1)?);
        let start = self.gops.get(first)?.start;
        let video =
            self.gops.iter().skip(first).flat_map(|g| g.packets.iter().map(|e| (e.t, e.packet.clone()))).collect();
        let audio = self
            .audio
            .iter()
            .map(|q| {
                q.iter()
                    .filter(|e| e.t + e.packet.duration().max(0) >= start)
                    .map(|e| (e.t, e.packet.clone()))
                    .collect()
            })
            .collect();
        Some(Snapshot { start, video, audio })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_pending_and_split_packets_does_not_flush_the_live_segment() {
        let base = scratch("read-without-flush");
        std::fs::create_dir_all(&base).unwrap();
        let segment = Segment::create(base.join("segment.bin")).unwrap();
        segment.append(&[1, 2, 3, 4]).unwrap();
        let mut data = [0; 3];
        segment.read_into(1, &mut data).unwrap();
        assert_eq!(data, [2, 3, 4]);
        assert_eq!(segment.lock().unwrap().flushed, 0);
        segment.lock().unwrap().flush().unwrap();
        segment.append(&[5, 6, 7, 8]).unwrap();
        segment.read_into(3, &mut data).unwrap();
        assert_eq!(data, [4, 5, 6]);
        segment.read_into(0, &mut data).unwrap();
        assert_eq!(data, [1, 2, 3]);
        assert_eq!(segment.lock().unwrap().flushed, 4);
        assert_eq!(segment.lock().unwrap().pending, [5, 6, 7, 8]);
        assert!(segment.read_into(7, &mut data).is_err());
        assert!(segment.read_into(u64::MAX, &mut data).is_err());
        drop(segment);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn an_empty_disk_packet_preserves_its_metadata() {
        let base = scratch("empty-packet");
        let mut ring = Ring::with_storage(10, 0, &Storage::Disk(base.clone()));
        let mut original = Packet::empty();
        original.set_flags(ffmpeg_next::codec::packet::Flags::KEY);
        original.set_pts(Some(42));
        original.set_dts(Some(40));
        original.set_duration(2);
        ring.push_video(0, &original);
        let snapshot = ring.snapshot(10).unwrap();
        let loaded = snapshot.video[0].1.load().unwrap();
        assert_eq!(loaded.size(), 0);
        assert_eq!((loaded.pts(), loaded.dts(), loaded.duration()), (Some(42), Some(40), 2));
        assert!(loaded.is_key());
        drop(snapshot);
        drop(ring);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_size_of_a_replay_decides_where_it_is_kept() {
        // 4K60 AV1 for five minutes: a few gigabytes, in RAM on 64 GB but not on 12 GB.
        let kbps = expected_kbps(Family::Av1, (3840, 2160), 60, 1.0, None);
        assert!((40_000..80_000).contains(&kbps), "{kbps}");
        let bytes = expected_bytes(kbps, 300);
        assert!((1_500_000_000..3_000_000_000).contains(&bytes), "{bytes}");
        assert!(fits_in_ram(bytes, 64 << 30));
        assert!(!fits_in_ram(bytes, 12 << 30));
        // Thirty minutes of it: on the disk, whatever the RAM.
        assert!(!fits_in_ram(expected_bytes(kbps, 1800), 128 << 30));
        // 30 s of 1080p60: in RAM from 16 GB; 8 GB is left to Windows and the game.
        let small = expected_bytes(expected_kbps(Family::H264, (1920, 1080), 60, 1.0, None), 30);
        assert!(fits_in_ram(small, 16 << 30));
        assert!(!fits_in_ram(small, 8 << 30));
        assert_eq!(ram_budget(16 << 30), 2 << 30);
        assert_eq!(ram_budget(64 << 30), 4 << 30);
        // What is free right now counts too.
        assert!(fits_in_free_ram(small, 6 << 30));
        assert!(!fits_in_free_ram(small, 4 << 30));
        // A custom bitrate is taken as it is.
        assert_eq!(expected_kbps(Family::Av1, (3840, 2160), 60, 1.0, Some(8_000)), 8_512);
    }
    use std::path::PathBuf;

    fn packet(size: usize, key: bool) -> Packet {
        let mut p = Packet::copy(&vec![0; size]);
        if key {
            p.set_flags(ffmpeg_next::codec::packet::Flags::KEY);
        }
        p
    }

    const S: i64 = SAMPLE_RATE as i64;

    /// 30 fps video with a key frame every second, `kbps` in total.
    fn fill(ring: &mut Ring, seconds: i64, kbps: usize) {
        let frame = kbps * 1000 / 8 / 30;
        for i in 0..seconds * 30 {
            ring.push_video(i * S / 30, &packet(frame, i % 30 == 0));
        }
    }

    #[test]
    fn the_ring_keeps_the_duration_from_a_key_frame_and_forgets_the_rest() {
        let mut ring = Ring::new(10, 0);
        fill(&mut ring, 60, 800);
        let snap = ring.snapshot(10).unwrap();
        // Key frames every second: the save starts on one, 10 s before the newest packet (±1 s).
        assert_eq!(snap.start % S, 0);
        let span = (60 * S - S / 30 - snap.start) / S;
        assert!((9..=10).contains(&span), "{span}");
        assert!(snap.video.first().unwrap().1.is_key());
        // Asking for less gives less; asking for more than there is gives all there is.
        assert!(ring.snapshot(3).unwrap().start > snap.start);
        assert!(ring.snapshot(1200).unwrap().start <= snap.start);
    }

    #[test]
    fn ram_stays_within_ten_percent_of_the_estimate() {
        for seconds in [10, 30, 120] {
            let mut ring = Ring::new(seconds, 0);
            fill(&mut ring, i64::from(seconds) * 4, 20_000);
            let estimate = estimate_ram_bytes(20_000, seconds, 1.0) as f64;
            let used = ring.bytes() as f64;
            assert!(used <= estimate * 1.1, "{seconds}: {used} > {estimate}");
            assert!(used >= estimate * 0.9, "{seconds}: {used} too far under {estimate}");
        }
    }

    #[test]
    fn audio_follows_the_video_cut() {
        let mut ring = Ring::new(5, 2);
        for i in 0..40 * 30 {
            let t = i * S / 30;
            ring.push_video(t, &packet(1000, i % 30 == 0));
            if i % 3 == 0 {
                for track in 0..2 {
                    ring.push_audio(track, t, &packet(100, true));
                }
            }
        }
        let snap = ring.snapshot(5).unwrap();
        assert_eq!(snap.audio.len(), 2);
        for track in &snap.audio {
            assert!(track.first().unwrap().0 >= snap.start);
            assert!(!track.is_empty());
        }
        // The bytes count includes the audio and shrinks with the trimming.
        assert!(ring.bytes() < 8 * 30 * 1000 + 8 * 10 * 100 * 2 + 5000);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vixeeny-ring-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn packets_kept_on_disk_come_back_identical() {
        let base = scratch("identical");
        let mut ring = Ring::with_storage(10, 1, &Storage::Disk(base.clone()));
        for i in 0..90_i64 {
            let mut p = packet(500 + i as usize, i % 30 == 0);
            p.set_pts(Some(i * 3));
            p.set_dts(Some(i * 3 - 1));
            p.set_duration(3);
            ring.push_video(i * S / 30, &p);
            ring.push_audio(0, i * S / 30, &packet(40, true));
        }
        let snap = ring.snapshot(10).unwrap();
        let (_, first) = &snap.video[0];
        assert!(first.is_key());
        assert_eq!(first.pts(), Some(0));
        let loaded = first.load().unwrap();
        assert_eq!(loaded.size(), 500);
        assert_eq!(loaded.dts(), Some(-1));
        assert_eq!(loaded.duration(), 3);
        assert!(loaded.is_key());
        let (_, last) = snap.video.last().unwrap();
        assert_eq!(last.load().unwrap().size(), 500 + 89);
        assert_eq!(snap.audio[0].len(), 90);
        assert!(snap.audio[0].iter().all(|(_, p)| p.load().unwrap().size() == 40));
        drop(snap);
        drop(ring);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn old_segments_are_deleted_and_the_disk_use_stays_bounded() {
        let base = scratch("bounded");
        let mut ring = Ring::with_storage(5, 0, &Storage::Disk(base.clone()));
        // 20 MB per second for a minute: well past one segment, far more than the 5 s kept.
        fill(&mut ring, 60, 160_000);
        let files = |base: &Path| -> usize {
            std::fs::read_dir(base)
                .unwrap()
                .flatten()
                .flat_map(|ring| std::fs::read_dir(ring.path()).unwrap().flatten())
                .count()
        };
        let used = files(&base);
        assert!((1..=5).contains(&used), "{used} segment files");
        drop(ring);
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = delete_channel().send(DeleteJob::Drain(tx));
        let _ = rx.recv();
        assert_eq!(files(&base), 0);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_save_in_progress_keeps_its_segments_alive() {
        let base = scratch("alive");
        let mut ring = Ring::with_storage(5, 0, &Storage::Disk(base.clone()));
        fill(&mut ring, 20, 8_000);
        let snap = ring.snapshot(5).unwrap();
        drop(ring);
        assert!(snap.video.iter().all(|(_, p)| p.load().is_ok()));
        // Once it is done, the folder of the ring goes with its last file.
        drop(snap);
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = delete_channel().send(DeleteJob::Drain(tx));
        let _ = rx.recv();
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn an_unusable_folder_falls_back_to_ram() {
        let base = scratch("unusable");
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        std::fs::write(&base, "a file where the folder should be").unwrap();
        let mut ring = Ring::with_storage(5, 0, &Storage::Disk(base.clone()));
        fill(&mut ring, 10, 800);
        assert!(ring.snapshot(5).unwrap().video[0].1.load().is_ok());
        let _ = std::fs::remove_file(base);
    }

    #[test]
    fn nothing_to_save_before_the_first_key_frame() {
        let mut ring = Ring::new(10, 0);
        assert!(ring.snapshot(5).is_none());
        ring.push_video(0, &packet(10, false));
        assert!(ring.snapshot(5).is_none());
        ring.push_video(S / 30, &packet(10, true));
        assert_eq!(ring.snapshot(5).unwrap().video.len(), 1);
    }

    #[test]
    fn durations_are_whole_steps_of_five_seconds_between_5_s_and_20_min() {
        assert_eq!(clamp_seconds(0), 5);
        assert_eq!(clamp_seconds(30), 30);
        assert_eq!(clamp_seconds(32), 30);
        assert_eq!(clamp_seconds(33), 35);
        assert_eq!(clamp_seconds(99_999), 1800);
    }
}
