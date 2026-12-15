// SPDX-License-Identifier: GPL-3.0-or-later
//! The update itself, run by the app (a windowed program: no console ever shows): ask GitHub for the latest release,
//! download it with its progress, verify it, then swap the files and restart Vixeeny. Windows lets a running program be
//! renamed, so the files are replaced while everything runs; only the daemon is restarted.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use vixeeny_common::ipc::{ControlRequest, Endpoint};

use crate::release::{Manifest, manifest_url};
use crate::state::{self, State, log};
use crate::{Release, check_url, is_newer, swap, verify};

const REPOSITORY: &str = "https://github.com/Xantoom/Vixeeny";
const PLATFORM: &str = "windows-x64";
/// The program that runs in the background (the tray, the shortcuts).
pub const DAEMON: &str = "Vixeeny.exe";
/// Where the next version waits, and where the replaced files go, inside the install folder (the same volume: moving a
/// file is a rename, which works on a running program).
const STAGED: &str = ".update-staged";
const BACKUP: &str = ".update-backup";
/// Where the archive arrives: a download cut short (sleep, no network) goes on from there.
const DOWNLOAD: &str = ".update-download";
/// Held while the files are swapped (see [`lock`]).
const LOCK: &str = ".update-lock";
/// Held while the archive downloads (see [`Turn`]).
const DOWNLOAD_TURN: &str = ".update-download-turn";
/// The new daemon must answer within this long, else the old version comes back. A daemon that fails ends at once (its
/// output closes): this only bounds one that hangs. Generous: on a hard disk, the antivirus reads every new file first.
const START_TIMEOUT: Duration = Duration::from_secs(180);
const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn agent() -> ureq::Agent {
    static SHARED: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    SHARED.get_or_init(build_agent).clone()
}

fn build_agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .timeout_connect(Some(Duration::from_secs(15)))
        // A server that takes the request and never answers must not hold the check or the download forever.
        .timeout_send_request(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .https_only(true)
        .user_agent(concat!("Vixeeny/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Where a download goes: memory, or a file a later attempt goes on with.
trait Sink {
    fn len(&self) -> u64;
    /// The server sends the whole file again.
    fn restart(&mut self) -> std::io::Result<()>;
    fn add(&mut self, bytes: &[u8]) -> std::io::Result<()>;
}

impl Sink for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }

    fn restart(&mut self) -> std::io::Result<()> {
        self.clear();
        Ok(())
    }

    fn add(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.extend_from_slice(bytes);
        Ok(())
    }
}

/// A file being downloaded, kept from one attempt to the next.
struct Part {
    file: std::io::BufWriter<std::fs::File>,
    len: u64,
}

impl Part {
    fn open(path: &Path) -> std::io::Result<Self> {
        // Written, not appended: Windows opens a file for appending without the right to truncate it, which `restart`
        // needs.
        let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
        let len = std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0))?;
        Ok(Self { file: std::io::BufWriter::with_capacity(256 * 1024, file), len })
    }
}

impl Sink for Part {
    fn len(&self) -> u64 {
        self.len
    }

    fn restart(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.file)?;
        self.file.get_mut().set_len(0)?;
        std::io::Seek::seek(self.file.get_mut(), std::io::SeekFrom::Start(0))?;
        self.len = 0;
        Ok(())
    }

    fn add(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(&mut self.file, bytes)?;
        self.len += bytes.len() as u64;
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::io::Write::flush(&mut self.file);
    }
}

/// Downloads `url` (at most `limit` bytes, `expected` when known) into `sink`, going on from what it already holds;
/// `progress(done, total)` follows it. Each request has [`agent`]'s minute: a slow connection that runs out of it goes
/// on where it stopped (an HTTP range), and only a request that got nothing at all fails.
fn fetch(
    agent: &ureq::Agent,
    url: &str,
    sink: &mut dyn Sink,
    limit: u64,
    expected: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> anyhow::Result<()> {
    if expected > 0 && sink.len() > expected {
        sink.restart()?;
    }
    if expected > 0 && sink.len() == expected {
        return Ok(()); // all there already
    }
    let mut total = expected;
    let mut chunk = vec![0; 256 * 1024];
    loop {
        let mut request = agent.get(url);
        if sink.len() > 0 {
            request = request.header("Range", format!("bytes={}-", sink.len()));
        }
        let response = request.call().with_context(|| format!("GET {url}"))?;
        if sink.len() > 0 && response.status().as_u16() != 206 {
            sink.restart()?;
        }
        let length: Option<u64> =
            response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        if let Some(length) = length {
            total = sink.len() + length;
        }
        anyhow::ensure!(total <= limit, "{url} is larger than expected");
        let mut reader = response.into_body().into_reader();
        let before = sink.len();
        let ended = loop {
            match reader.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    sink.add(&chunk[..n])?;
                    anyhow::ensure!(sink.len() <= limit, "{url} is larger than expected");
                    progress(sink.len(), total.max(sink.len()));
                }
                Err(e) => break Err(e),
            }
        };
        match ended {
            Ok(()) => return Ok(()),
            // Cut off after some progress: the rest in a new request.
            Err(_) if sink.len() > before && sink.len() < total => {}
            Err(e) => return Err(e).with_context(|| format!("GET {url}")),
        }
    }
}

/// Downloads a large file to `path`: uses parallel HTTP range streams when starting fresh on a server that supports
/// ranges (saturates fast links against CDNs that throttle single streams), falling back to resumable sequential
/// [`fetch`] otherwise.
fn fetch_file(
    agent: &ureq::Agent,
    url: &str,
    path: &Path,
    limit: u64,
    expected: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> anyhow::Result<()> {
    const PARALLEL_MIN: u64 = 4 << 20;
    let existing = std::fs::metadata(path).map_or(0, |m| m.len());
    if expected > 0 && existing == expected {
        return Ok(());
    }
    if existing == 0
        && (expected == 0 || expected >= PARALLEL_MIN)
        && let Ok(true) = fetch_parallel(url, path, limit, progress)
    {
        return Ok(());
    }
    fetch(agent, url, &mut Part::open(path)?, limit, expected, progress)
}

/// Parses the total length from a `Content-Range: bytes 0-0/12345` header.
fn parse_content_range_total(header: &str) -> Option<u64> {
    let total = header.rsplit('/').next()?.trim();
    total.parse().ok()
}

/// Downloads `url` into `path` with concurrent HTTP `Range` workers. Streams chunk 0 directly from the first request
/// (avoiding a wasted `bytes=0-0` probe round-trip) while spawning workers `1..N` against the resolved CDN URL on the
/// shared HTTP/TLS pool. Returns `Ok(false)` when the server does not advertise range support or the file is small, so
/// the caller can fall back to [`fetch`].
fn fetch_parallel(url: &str, path: &Path, limit: u64, progress: &mut dyn FnMut(u64, u64)) -> anyhow::Result<bool> {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use ureq::ResponseExt;

    const PARALLEL_MIN: u64 = 4 << 20;
    const CHUNK_SIZE: u64 = 4 << 20;
    const WORKERS: usize = 6;

    let pool = agent();
    let first_range = format!("bytes=0-{}", CHUNK_SIZE - 1);
    let first_resp = pool.get(url).header("Range", &first_range).call()?;
    if first_resp.status().as_u16() != 206 {
        return Ok(false);
    }
    let Some(total) =
        first_resp.headers().get("content-range").and_then(|v| v.to_str().ok()).and_then(parse_content_range_total)
    else {
        return Ok(false);
    };
    anyhow::ensure!(total <= limit, "{url} is larger than expected");
    if total < PARALLEL_MIN {
        return Ok(false);
    }
    let direct_url = first_resp.get_uri().to_string();

    let tmp = path.with_extension("parallel");
    let pre = std::fs::OpenOptions::new().create(true).truncate(true).write(true).open(&tmp)?;
    pre.set_len(total)?;
    drop(pre);

    let mut chunks = Vec::new();
    let mut off = 0u64;
    while off < total {
        let end = (off + CHUNK_SIZE - 1).min(total - 1);
        chunks.push((off, end));
        off = end + 1;
    }

    // Chunk 0 is already open in `first_resp`: workers start at chunk 1.
    let next_chunk = AtomicUsize::new(1);
    let failed = AtomicBool::new(false);
    let extra_workers = WORKERS.saturating_sub(1).min(chunks.len().saturating_sub(1));
    let (tx, rx) = std::sync::mpsc::channel::<u64>();

    let result: anyhow::Result<()> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(extra_workers + 1);
        // Worker 0 streams the already-open `first_resp` immediately, then joins the remaining chunk queue.
        {
            let tx = tx.clone();
            let direct_url = &direct_url;
            let tmp = &tmp;
            let chunks = &chunks;
            let next_chunk = &next_chunk;
            let failed = &failed;
            let pool = pool.clone();
            handles.push(s.spawn(move || -> anyhow::Result<()> {
                let mut buf = vec![0u8; 256 * 1024];
                let file = std::fs::OpenOptions::new().write(true).open(tmp)?;
                let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
                // Stream chunk 0 from `first_resp`.
                let expected_len = chunks[0].1 - chunks[0].0 + 1;
                let mut reader = first_resp.into_body().into_reader();
                let mut got = 0u64;
                loop {
                    if failed.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    let next_got = got + n as u64;
                    anyhow::ensure!(next_got <= expected_len, "oversized range chunk ({next_got}/{expected_len})");
                    writer.write_all(&buf[..n])?;
                    got = next_got;
                    let _ = tx.send(n as u64);
                }
                anyhow::ensure!(got == expected_len, "short range read ({got}/{expected_len})");
                // Continue helping with any remaining chunks.
                download_chunks(&pool, direct_url, &mut writer, &mut buf, chunks, next_chunk, failed, &tx)?;
                writer.flush()?;
                Ok(())
            }));
        }
        for _ in 0..extra_workers {
            let tx = tx.clone();
            let direct_url = &direct_url;
            let tmp = &tmp;
            let chunks = &chunks;
            let next_chunk = &next_chunk;
            let failed = &failed;
            let pool = pool.clone();
            handles.push(s.spawn(move || -> anyhow::Result<()> {
                let mut buf = vec![0u8; 256 * 1024];
                let file = std::fs::OpenOptions::new().write(true).open(tmp)?;
                let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
                download_chunks(&pool, direct_url, &mut writer, &mut buf, chunks, next_chunk, failed, &tx)?;
                writer.flush()?;
                Ok(())
            }));
        }
        drop(tx);
        let mut done = 0u64;
        for n in rx {
            done = (done + n).min(total);
            progress(done, total);
        }
        for h in handles {
            h.join().map_err(|_| anyhow::anyhow!("download worker panicked"))??;
        }
        Ok(())
    });

    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = std::fs::remove_file(path);
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

#[allow(clippy::too_many_arguments, reason = "internal worker helper sharing scoped references")]
fn download_chunks(
    agent: &ureq::Agent,
    direct_url: &str,
    writer: &mut std::io::BufWriter<std::fs::File>,
    buf: &mut [u8],
    chunks: &[(u64, u64)],
    next_chunk: &std::sync::atomic::AtomicUsize,
    failed: &std::sync::atomic::AtomicBool,
    tx: &std::sync::mpsc::Sender<u64>,
) -> anyhow::Result<()> {
    use std::io::Write;
    use std::sync::atomic::Ordering;
    while !failed.load(Ordering::Acquire) {
        let idx = next_chunk.fetch_add(1, Ordering::Relaxed);
        let Some(&(start, end)) = chunks.get(idx) else {
            break;
        };
        let mut attempts = 0u8;
        loop {
            attempts += 1;
            let range = format!("bytes={start}-{end}");
            let resp = agent.get(direct_url).header("Range", &range).call();
            let res = resp.map_err(anyhow::Error::from).and_then(|r| {
                anyhow::ensure!(r.status().as_u16() == 206, "unexpected status {}", r.status());
                writer.flush()?;
                writer.get_mut().seek(SeekFrom::Start(start))?;
                let mut reader = r.into_body().into_reader();
                let expected_len = end - start + 1;
                let mut got = 0u64;
                loop {
                    if failed.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let n = reader.read(buf)?;
                    if n == 0 {
                        break;
                    }
                    let next_got = got + n as u64;
                    anyhow::ensure!(next_got <= expected_len, "oversized range chunk ({next_got}/{expected_len})");
                    writer.write_all(&buf[..n])?;
                    got = next_got;
                    let _ = tx.send(n as u64);
                }
                anyhow::ensure!(got == expected_len, "short range read ({got}/{expected_len})");
                Ok(())
            });
            match res {
                Ok(()) => break,
                Err(e) if attempts < 2 && !failed.load(Ordering::Acquire) => {
                    log(&format!("retrying chunk {idx}: {e}"));
                }
                Err(e) => {
                    failed.store(true, Ordering::Release);
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// Downloads a small file (at most `limit` bytes) into memory.
fn get(agent: &ureq::Agent, url: &str, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fetch(agent, url, &mut bytes, limit, 0, &mut |_, _| {})?;
    Ok(bytes)
}

fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|e| matches!(e.downcast_ref::<ureq::Error>(), Some(ureq::Error::StatusCode(404))))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn state_path() -> anyhow::Result<PathBuf> {
    state::file().context("no settings folder")
}

fn install_dir() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.parent().context("no install folder")?.to_owned())
}

/// Whether the last check is old enough for another (see [`State::due`]); `true` when that cannot be read.
pub fn due() -> bool {
    let Ok(path) = state_path() else {
        return true;
    };
    State::load(&path).due(now())
}

/// Result of checking GitHub's latest-release API with `If-None-Match`.
enum ApiCheck {
    /// `304 Not Modified`: nothing changed since `etag` (zero rate-limit cost).
    Unchanged,
    /// A published release (or `None` on 404) with its new `ETag`.
    Fresh { release: Option<Release>, etag: Option<String> },
}

/// Queries GitHub's REST API directly (0 redirects, 1 host) using `If-None-Match` when an `etag` is cached.
fn check_api(agent: &ureq::Agent, etag: Option<&str>) -> anyhow::Result<ApiCheck> {
    let mut req = agent.get(&check_url(REPOSITORY)).header("Accept", "application/vnd.github+json");
    if let Some(tag) = etag {
        req = req.header("If-None-Match", tag);
    }
    match req.call() {
        Ok(resp) if resp.status().as_u16() == 304 => Ok(ApiCheck::Unchanged),
        Ok(resp) => {
            let new_etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
            let mut body = Vec::new();
            let mut reader = resp.into_body().into_reader().take((4 << 20) + 1);
            reader.read_to_end(&mut body)?;
            anyhow::ensure!(body.len() <= (4 << 20), "API response too large");
            let release = Release::parse(std::str::from_utf8(&body)?)?;
            Ok(ApiCheck::Fresh { release, etag: new_etag })
        }
        Err(ureq::Error::StatusCode(404)) => Ok(ApiCheck::Fresh { release: None, etag: None }),
        Err(e) => Err(e.into()),
    }
}

/// Fetches the localized manifest (`latest.json`) for a specific `version` (1 redirect instead of 2) or `latest`.
fn fetch_manifest(agent: &ureq::Agent, version: Option<&str>) -> anyhow::Result<Release> {
    let url = match version {
        Some(v) => format!("{REPOSITORY}/releases/download/v{v}/{}", crate::release::MANIFEST_NAME),
        None => manifest_url(REPOSITORY),
    };
    let json = get(agent, &url, 1 << 20)?;
    let manifest: Manifest = serde_json::from_slice(&json)?;
    Ok(manifest.release(REPOSITORY))
}

/// The latest release: from its manifest (GitHub's download servers), else from GitHub's API (a release without a
/// manifest, or the servers out of reach). `None` when nothing is published yet.
fn latest(agent: &ureq::Agent) -> anyhow::Result<Option<Release>> {
    match fetch_manifest(agent, None) {
        Ok(release) => return Ok(Some(release)),
        Err(e) => log(&format!("no manifest ({e:#}): asking the API")),
    }
    // 404: nothing is published yet (drafts are invisible to the API).
    match get(agent, &check_url(REPOSITORY), 4 << 20) {
        Ok(json) => Ok(Release::parse(std::str::from_utf8(&json)?)?),
        Err(e) if is_not_found(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether `api_rel` from GitHub's REST API is missing the archive signature or French release notes and therefore
/// still needs `latest.json` (which costs an extra `github.com` → CDN redirect round-trip).
fn needs_manifest(release: &Release) -> bool {
    release.files(PLATFORM).is_none() || release.notes_fr.is_empty()
}

/// Asks GitHub for the latest release and records the answer. `Some` when it is newer than this version.
pub fn check() -> anyhow::Result<Option<Release>> {
    let path = state_path()?;
    let known = State::load(&path);
    let pool = agent();
    let mut new_etag = None;
    // Fast path: 0-redirect GitHub API with ETag (`304 Not Modified` costs no rate limit and avoids 2 redirects).
    let release = match check_api(&pool, known.etag.as_deref()) {
        Ok(ApiCheck::Unchanged) => {
            return Ok(State::update(&path, |state| {
                state.checked_at = now();
                // Keep previously cached `available` if still newer than CURRENT.
                state.available = state.available.take().filter(|r| is_newer(CURRENT, &r.version));
                state.available.clone()
            })?);
        }
        Ok(ApiCheck::Fresh { release: Some(api_rel), etag }) => {
            new_etag = Some(etag);
            // Fetch `latest.json` only when the API body does not already carry the signature and localized notes.
            let already_have = known.available.as_ref().is_some_and(|r| r.version == api_rel.version)
                || known.installed.as_ref().is_some_and(|r| r.version == api_rel.version);
            if !already_have && is_newer(CURRENT, &api_rel.version) && needs_manifest(&api_rel) {
                Some(fetch_manifest(&pool, Some(&api_rel.version)).unwrap_or(api_rel))
            } else {
                Some(api_rel)
            }
        }
        Ok(ApiCheck::Fresh { release: None, etag }) => {
            new_etag = Some(etag);
            None
        }
        Err(e) => {
            log(&format!("API check failed ({e:#}): falling back to manifest"));
            latest(&pool)?
        }
    };
    Ok(State::update(&path, |state| {
        state.checked_at = now();
        if let Some(etag) = new_etag {
            state.etag = etag;
        }
        // The release of the version running: kept for what changed in it.
        if let Some(release) = release.iter().chain(&state.available).find(|r| r.version == CURRENT) {
            state.installed = Some(release.clone());
        }
        state.available = release.filter(|r| is_newer(CURRENT, &r.version));
        state.available.clone()
    })?)
}

/// What changed in `version`, as written in its release (Markdown), in `lang` when the release has it.
pub fn notes(version: &str, lang: vixeeny_common::i18n::Lang) -> anyhow::Result<String> {
    let json = get(&agent(), &crate::release::tag_url(REPOSITORY, version), 4 << 20)?;
    let release = Release::parse(std::str::from_utf8(&json)?)?.context("no such release")?;
    // Kept for the next time.
    if release.version == CURRENT
        && let Ok(path) = state_path()
    {
        let _ = State::update(&path, |state| state.installed = Some(release.clone()));
    }
    Ok(release.notes_in(lang).to_owned())
}

/// The version that is downloaded, verified and ready to be installed, if any.
pub fn ready() -> Option<String> {
    let state = State::load(&state::file()?);
    let version = state.ready?;
    let staged = install_dir().ok()?.join(STAGED);
    (is_newer(CURRENT, &version) && complete(&staged)).then_some(version)
}

/// Whether `staged` holds every file of its version: the daemon, and each one its list names (an unpacking cut short
/// leaves some out).
fn complete(staged: &Path) -> bool {
    staged.join(DAEMON).is_file() && swap::listed(staged).iter().all(|file| staged.join(file).is_file())
}

/// Unpacks `archive`, of `version`, into `staged`, and marks it ready in `state_file` once it is whole. The version
/// ready before is forgotten first: from then on `staged` holds a mix of both, and an unpacking that fails would leave
/// it ready to install.
fn stage(archive: impl Read + Seek, staged: &Path, state_file: &Path, version: &str) -> anyhow::Result<()> {
    State::update(state_file, |state| state.ready = None)?;
    let _ = std::fs::remove_dir_all(staged);
    swap::extract(archive, staged)?;
    anyhow::ensure!(complete(staged), "the archive does not have the expected layout");
    State::update(state_file, |state| {
        state.ready = Some(version.to_owned());
        state.clear_error();
    })?;
    Ok(())
}

/// Downloads the available version, checks its signature and unpacks it next to the programs. `progress(done, total)`
/// is called as the bytes arrive. Returns the version.
pub fn download(progress: &mut dyn FnMut(u64, u64)) -> anyhow::Result<String> {
    let path = state_path()?;
    let _turn = wait_turn(&install_dir()?.join(DOWNLOAD_TURN))?;
    // Read after the turn: a download that just ended (another window, the background update) made it ready.
    let state = State::load(&path);
    let release = state.newer_than(CURRENT).cloned().context("no update is available")?;
    if ready().as_deref() == Some(release.version.as_str()) {
        return Ok(release.version);
    }
    anyhow::ensure!(verify::has_key(), "this build cannot verify updates");
    let files = release.files(PLATFORM).context("the release has no file for this system")?;
    let agent = agent();
    log(&format!("downloading {}", release.version));
    let folder = install_dir()?.join(DOWNLOAD);
    std::fs::create_dir_all(&folder)?;
    let part = folder.join(&files.archive.name);
    // What another version left.
    for entry in std::fs::read_dir(&folder)?.flatten() {
        if entry.path() != part {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    fetch_file(&agent, &files.archive.url, &part, 600 << 20, files.archive.size, progress)?;
    // Nothing is unpacked before the checks pass; a file that fails them is downloaded anew. The file is held read only
    // from the check to the unpacking, so what is unpacked is what was checked.
    let mut held = read_only(&part)?;
    let checked = verify::check(
        std::io::BufReader::with_capacity(256 * 1024, &held),
        &files.archive.name,
        files.signature,
        verify::PUBLIC_KEY,
    );
    if let Err(e) = checked {
        drop(held);
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    // The files ready to install are replaced only while no install reads them.
    let _installing = lock(&install_dir()?).context("an update is being installed")?;
    held.seek(SeekFrom::Start(0))?;
    stage(std::io::BufReader::with_capacity(256 * 1024, &held), &install_dir()?.join(STAGED), &path, &release.version)?;
    drop(held);
    let _ = std::fs::remove_dir_all(&folder);
    log(&format!("{} is ready", release.version));
    Ok(release.version)
}

fn control(request: ControlRequest) -> std::io::Result<()> {
    Endpoint::current_user().send_control(request).map(|_| ())
}

/// Asks the daemon to quit, then waits until its process is gone: at once, or at the end of a recording (the update
/// waits for it), at most `limit`. Windows tells when; nothing is asked again.
pub fn stop_daemon(limit: Option<Duration>) -> anyhow::Result<()> {
    // The daemon of a version before 0.20 answers under another name (an update from it may have left it running).
    for endpoint in [Some(Endpoint::current_user()), Endpoint::older_user()].into_iter().flatten() {
        if let Some(pid) = endpoint.ask_to_quit()? {
            wait_for_exit(pid, limit)?;
        }
    }
    Ok(())
}

fn wait_for_exit(pid: u32, limit: Option<Duration>) -> anyhow::Result<()> {
    match vixeeny_platform::wait_process_exit(pid, limit) {
        Some(true) => Ok(()),
        Some(false) => anyhow::bail!("Vixeeny is still running"),
        None => anyhow::bail!("cannot wait for Vixeeny to stop"),
    }
}

/// Starts the daemon in `dir` and waits until it says it runs (`Ok(true)`), it ends, or it stays silent for
/// [`START_TIMEOUT`] (`Ok(false)`). A new version that stays silent is stopped (`stop_silent`); the previous one, put
/// back, is left to run whatever happens.
fn start_daemon(dir: &Path, stop_silent: bool) -> std::io::Result<bool> {
    let mut child = std::process::Command::new(dir.join(DAEMON)).stdout(std::process::Stdio::piped()).spawn()?;
    let Some(out) = child.stdout.take() else {
        if stop_silent {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Ok(false);
    };
    // Its first line, or the end of its output if it stops first (a daemon that fails to start ends: its output
    // closes).
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line);
        let _ = said.send(line);
    });
    let ready = match heard.recv_timeout(START_TIMEOUT) {
        // It left without a word: one the user started meanwhile runs already, and is not to be taken back.
        Ok(line) if line.is_empty() => {
            child.wait().is_ok_and(|status| status.success()) && Endpoint::current_user().connect().is_ok()
        }
        Ok(line) => line.trim() == "ready",
        Err(_) => false,
    };
    if !ready && stop_silent {
        // It must not go on running beside the version put back.
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(ready)
}

/// Starts the version on disk again after an update that did not happen, and sends it `reopen` (the settings come back,
/// with the error).
fn restart(dir: &Path, reopen: Option<ControlRequest>) {
    if start_daemon(dir, false).unwrap_or(false)
        && let Some(request) = reopen
    {
        let _ = control(request);
    }
}

/// Where [`download_setup`] puts the installer; removed at the next start ([`clean_up`]). Kept in the user's cache
/// directory rather than shared `%TEMP%` to avoid predictable-path junction attacks before elevation.
fn setup_dir() -> PathBuf {
    vixeeny_common::paths::cache_dir().unwrap_or_else(std::env::temp_dir).join("Vixeeny-setup")
}

/// The installer, downloaded and checked. Its file cannot be changed while this lives: what is started is what was
/// checked.
pub struct Setup {
    pub path: PathBuf,
    _held: std::fs::File,
}

/// `path` opened for reading, which no one may write or delete while it is held.
fn read_only(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1); // FILE_SHARE_READ
    options.open(path)
}

/// Downloads the installer of the latest version and checks its signature (to install Vixeeny in Program Files).
/// `progress(done, total)` is called as the bytes arrive.
pub fn download_setup(progress: &mut dyn FnMut(u64, u64)) -> anyhow::Result<Setup> {
    anyhow::ensure!(verify::has_key(), "this build cannot verify the installer");
    let agent = agent();
    let release = latest(&agent)?.context("no version is published")?;
    // This version or a newer one: an older installer, signed all the same, would take Vixeeny back.
    anyhow::ensure!(
        release.version == CURRENT || is_newer(CURRENT, &release.version),
        "the latest version ({}) is older than this one",
        release.version
    );
    let (setup, signature) = release.setup().context("the latest version has no signed installer")?;
    let folder = setup_dir();
    let _turn = wait_turn(&folder.with_extension("turn"))?;
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(&setup.name);
    fetch_file(&agent, &setup.url, &path, 300 << 20, setup.size, progress)?;
    // Read only from now on, by everyone (Windows starts it all the same).
    let held = read_only(&path)?;
    let checked =
        verify::check(std::io::BufReader::with_capacity(256 * 1024, &held), &setup.name, signature, verify::PUBLIC_KEY);
    if let Err(e) = checked {
        drop(held);
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e.into());
    }
    Ok(Setup { path, _held: held })
}

/// Stops Vixeeny (at the end of a recording, at most `limit` later) and starts it again from its folder, from this
/// process: with this process's rights. `reopen` is sent to it once it runs.
pub fn restart_daemon(limit: Duration, reopen: Option<ControlRequest>) -> anyhow::Result<()> {
    let dir = install_dir()?;
    stop_daemon(Some(limit))?;
    restart(&dir, reopen);
    Ok(())
}

/// Sends `request` to the running daemon.
pub fn tell_daemon(request: ControlRequest) -> std::io::Result<()> {
    control(request)
}

/// One download at a time of a file: two at once (a second click, another window, the background update) would write
/// into each other's file. Waits for the one before to end; Windows lets it go when its process ends, however it ends.
/// The file stays, like [`LOCK`]: removed, a third download would make a new one and not wait for the second.
fn wait_turn(path: &Path) -> anyhow::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.lock().with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(file)
}

/// Held while the files are swapped, so that nothing else takes the backup for one to clean or to undo. Windows lets it
/// go when the process ends, however it ends. `None`: another process holds it.
fn lock(dir: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    options.open(dir.join(LOCK)).ok()
}

/// Installs the downloaded version and restarts Vixeeny with it; the previous version comes back if the new one does
/// not start. `reopen` is sent to the daemon once it runs (to show the settings again, for instance).
pub fn install(reopen: Option<ControlRequest>) -> anyhow::Result<()> {
    let path = state_path()?;
    log(&format!("-- install (from {CURRENT})"));
    let result = install_inner(reopen, &path);
    if let Err(e) = &result {
        log(&format!("update failed: {e:#}"));
        let _ = State::update(&path, |state| {
            state.fail(format!("{e:#}"));
            // Not installed again by itself: only by hand.
            if let Some(version) = state.ready.take() {
                state.failed = Some(version);
            }
        });
    } else {
        log("update done");
    }
    result
}

/// The downloaded version is this one: an older Vixeeny window, still open after an update, downloaded it again and
/// started the installation with the program now on disk.
fn already_installed(state: &State) -> bool {
    state.ready.as_deref().is_some_and(|v| !is_newer(CURRENT, v))
}

fn install_inner(reopen: Option<ControlRequest>, state_file: &Path) -> anyhow::Result<()> {
    let dir = install_dir()?;
    let Some(version) = ready() else {
        if already_installed(&State::load(state_file)) {
            log(&format!("{CURRENT} is already installed"));
            let _ = std::fs::remove_dir_all(dir.join(STAGED));
            let _ = State::update(state_file, State::settle);
            if let Some(request) = reopen {
                let _ = control(request);
            }
            return Ok(());
        }
        bail!("no update is ready");
    };
    let _lock = lock(&dir).context("another update is running")?;
    let (staged, backup) = (dir.join(STAGED), dir.join(BACKUP));
    stop_daemon(None)?;
    // From here Vixeeny is stopped: every way out starts a version again. A backup left by an earlier update cut short
    // and never undone: undone first. The files it holds are the only copy of that version: kept when they cannot be
    // put back.
    if swap::unconfirmed(&backup)
        && let Err(e) = swap::rollback(&dir, &backup)
    {
        restart(&dir, reopen);
        return Err(e).context("an earlier update could not be undone");
    }
    // What is left is a confirmed backup (files that were still in use then).
    let _ = std::fs::remove_dir_all(&backup);
    if let Err(e) = swap::install(&staged, &dir, &backup) {
        // The files are as they were.
        restart(&dir, reopen);
        return Err(e).context("cannot replace the files");
    }
    let _ = std::fs::remove_dir_all(&staged);
    // Clear `ready` before starting the new daemon so it does not see a stale pending update and race on `update.json`.
    let _ = State::update(state_file, State::settle);
    log(&format!("starting {version}"));
    if start_daemon(&dir, true).unwrap_or(false) {
        // The old programs that still run (this one included) keep the backup busy: what cannot go now goes at the next
        // start (`clean_up`).
        let _ = swap::commit(&backup);
        if let Some(request) = reopen {
            let _ = control(request);
        }
        return Ok(());
    }
    // Restore `ready` so `install` records `version` as `failed` on rollback.
    let _ = State::update(state_file, |state| state.ready = Some(version));
    let back = swap::rollback(&dir, &backup);
    restart(&dir, reopen);
    back.context("the new version did not start, and the previous one could not be restored")?;
    bail!("the new version did not start; the previous one was restored")
}

/// Undoes an install cut short (power cut, process killed): the files of the previous version come back and it starts
/// again. Run by the daemon as it starts (`--update pending`). `true` when there was one: that version is not installed
/// again by itself.
pub fn recover() -> anyhow::Result<bool> {
    let dir = install_dir()?;
    let backup = dir.join(BACKUP);
    if !swap::unconfirmed(&backup) {
        return Ok(false);
    }
    // Held: an install runs now (the daemon it started runs this).
    let Some(_lock) = lock(&dir) else {
        return Ok(false);
    };
    // Written by the updater of a version before 0.20, which takes no lock: it may still be at work (waiting for the
    // new version, which runs this, to start), and finishes on its own.
    if swap::older_and_recent(&backup, Duration::from_secs(600)) {
        return Ok(false);
    }
    let path = state_path()?;
    let _ = State::update(&path, |state| {
        state.fail("the install was cut short".into());
        if let Some(version) = state.ready.take() {
            state.failed = Some(version);
        }
    });
    log("-- undoing an install cut short");
    stop_daemon(None)?;
    let back = swap::rollback(&dir, &backup);
    if back.is_err() {
        // Not tried again at each start.
        let _ = swap::commit(&backup);
    }
    restart(&dir, None);
    back.context("cannot restore the previous version")?;
    log("previous version restored");
    Ok(true)
}

/// Removes what an update left behind (the old files, still in use while it ran, stale FFmpeg libraries from pre-0.15
/// versions, empty folders and oversized update logs).
pub fn clean_up() {
    if let Ok(dir) = install_dir() {
        let backup = dir.join(BACKUP);
        // Not while an update runs, and not an install to undo (`recover` does).
        if backup.exists()
            && !swap::unconfirmed(&backup)
            && let Some(_lock) = lock(&dir)
        {
            let _ = swap::commit(&backup);
        }
        // Unpacked in part, or forgotten: it would have the daemon run this at every start.
        let staged = dir.join(STAGED);
        let ready = || state::file().and_then(|path| State::load(&path).ready);
        if staged.exists()
            && let Some(_lock) = lock(&dir)
            && ready().is_none()
        {
            let _ = std::fs::remove_dir_all(&staged);
        }
        // Files of older versions: the console updater (before 0.9.2), the daemon under its old name and FFmpeg's
        // device library (before 0.9.4).
        for old in ["vixeeny-updater.exe", "vixeeny-daemon.exe", "avdevice-63.dll"] {
            let _ = std::fs::remove_file(dir.join(old));
        }
        remove_stale_ffmpeg_dlls(&dir);
        remove_empty_subdirs(&dir);
    }
    // The installer that moved Vixeeny to Program Files, unless it downloads now.
    let setup = setup_dir();
    if setup.exists()
        && let Ok(turn) = std::fs::OpenOptions::new().write(true).open(setup.with_extension("turn"))
        && turn.try_lock().is_ok()
    {
        let _ = std::fs::remove_dir_all(&setup);
    }
    state::trim_log();
}

/// Deletes leftover FFmpeg DLLs from older major SONAMEs (e.g. upgrades from 0.10–0.14 before `files.txt` existed) that
/// are not listed in the current `files.txt` manifest.
fn remove_stale_ffmpeg_dlls(dir: &Path) {
    let manifest = swap::listed(dir);
    if manifest.is_empty() {
        return;
    }
    let kept: std::collections::HashSet<String> =
        manifest.iter().map(|p| p.to_string_lossy().to_ascii_lowercase()).collect();
    const PREFIXES: &[&str] =
        &["avcodec-", "avdevice-", "avfilter-", "avformat-", "avutil-", "postproc-", "swresample-", "swscale-"];
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".dll") && PREFIXES.iter().any(|p| name.starts_with(p)) && !kept.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Removes empty subdirectories left in `dir` after old files were deleted (ignoring `.update-*` folders).
fn remove_empty_subdirs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".update-") {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let path = entry.path();
            remove_empty_subdirs(&path);
            let _ = std::fs::remove_dir(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_download_waits_for_the_first_to_end() {
        let path = std::env::temp_dir().join(format!("vixeeny-turn-{}", std::process::id()));
        let first = wait_turn(&path).unwrap();
        let (done, waited) = std::sync::mpsc::channel();
        let second = {
            let path = path.clone();
            std::thread::spawn(move || {
                let turn = wait_turn(&path).unwrap();
                done.send(()).unwrap();
                drop(turn);
            })
        };
        assert!(waited.recv_timeout(Duration::from_millis(300)).is_err(), "the second ran during the first");
        drop(first);
        waited.recv_timeout(Duration::from_secs(5)).expect("the second never ran");
        second.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_download_of_this_version_is_already_installed() {
        let with = |ready: &str| State { ready: Some(ready.into()), ..State::default() };
        assert!(already_installed(&with(CURRENT)));
        assert!(already_installed(&with("0.0.1")));
        assert!(!already_installed(&with("999.0.0")));
        assert!(!already_installed(&State::default()));
    }

    /// An archive of `files` (name, content).
    fn archive(files: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut out = Vec::new();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
        for (name, content) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        out
    }

    #[test]
    fn a_version_unpacked_in_part_is_never_ready() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, file) = (dir.path().join(STAGED), dir.path().join("update.json"));
        let whole =
            archive(&[("files.txt", "Vixeeny.exe\nvixeeny-app.exe\n"), (DAEMON, "1"), ("vixeeny-app.exe", "1")]);
        stage(std::io::Cursor::new(whole), &staged, &file, "9.0.0").unwrap();
        assert_eq!(State::load(&file).ready.as_deref(), Some("9.0.0"));
        // The next version fails halfway: its daemon is there, not the rest.
        let mut cut = archive(&[("files.txt", "Vixeeny.exe\nvixeeny-app.exe\n"), (DAEMON, "2")]);
        cut.truncate(cut.len() / 2);
        assert!(stage(std::io::Cursor::new(cut), &staged, &file, "9.1.0").is_err());
        assert_eq!(State::load(&file).ready, None, "a mix of two versions would be installed");
        // Whole but for a file its list names.
        let short = archive(&[("files.txt", "Vixeeny.exe\nvixeeny-app.exe\n"), (DAEMON, "2")]);
        assert!(stage(std::io::Cursor::new(short), &staged, &file, "9.1.0").is_err());
        assert!(!complete(&staged));
        assert_eq!(State::load(&file).ready, None);
    }

    #[test]
    fn complete_api_release_skips_redundant_manifest_fetch() {
        let name = crate::release::portable_name("9.0.0", PLATFORM);
        let mut complete = Release {
            version: "9.0.0".into(),
            assets: vec![crate::release::Asset { name: name.clone(), url: "https://x/a.zip".into(), size: 10 }],
            signatures: [(name, "SIG".into())].into(),
            notes: "- Fix".into(),
            notes_fr: "- Correction".into(),
        };
        assert!(!needs_manifest(&complete));
        complete.notes_fr.clear();
        assert!(needs_manifest(&complete));
        complete.notes_fr = "- Correction".into();
        complete.signatures.clear();
        assert!(needs_manifest(&complete));
    }

    #[test]
    fn parses_content_range_total() {
        assert_eq!(parse_content_range_total("bytes 0-0/52428800"), Some(52_428_800));
        assert_eq!(parse_content_range_total("bytes 0-1023/2048"), Some(2048));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
    }

    #[test]
    fn removes_only_unlisted_ffmpeg_dlls() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(swap::MANIFEST), "Vixeeny.exe\navcodec-62.dll\n").unwrap();
        std::fs::write(dir.path().join("avcodec-62.dll"), b"new").unwrap();
        std::fs::write(dir.path().join("avcodec-61.dll"), b"old").unwrap();
        std::fs::write(dir.path().join("swscale-8.dll"), b"old").unwrap();
        std::fs::write(dir.path().join("portable.flag"), b"").unwrap();
        remove_stale_ffmpeg_dlls(dir.path());
        assert!(dir.path().join("avcodec-62.dll").exists());
        assert!(dir.path().join("portable.flag").exists());
        assert!(!dir.path().join("avcodec-61.dll").exists());
        assert!(!dir.path().join("swscale-8.dll").exists());
    }
}
