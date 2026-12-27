// SPDX-License-Identifier: GPL-3.0-or-later
#![windows_subsystem = "windows"]
//! The on-demand side of Vixeeny: the daemon starts it to capture, record or show a window, and it exits after
//! `general.app_idle_exit_seconds` without activity. The same program also runs the settings, the notifications, the
//! recording widget and the updates, each as a process of its own (see the `--` modes of `run`).

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

mod admin;
mod audio_rig;
mod capture_backend;
mod clipboard;
mod cut;
mod probe;
mod record;
mod region;
mod report;
mod screen;
mod scroll;
mod settings;
mod side;
mod still;
mod sysinfo;
mod thumbnail;
mod toast;
mod update;
mod whats_new;
mod widget;
mod widget_math;

use anyhow::Context;
use vixeeny_common::config::{Config, Image};
use vixeeny_common::ipc::{self, ActionId, AppToDaemon, DaemonToApp, Endpoint, Hello};

fn main() {
    vixeeny_platform::harden_dll_search();
    // The helper processes share the file: `settings`, `probe`, `toast`… say which one runs.
    let program = std::env::args()
        .nth(1)
        .and_then(|a| a.strip_prefix("--").map(str::to_owned))
        .filter(|a| a != "action" && a != "frozen")
        .unwrap_or_else(|| "app".into());
    vixeeny_common::logging::init(
        "vixeeny-app",
        &program,
        vixeeny_platform::local_time,
        &vixeeny_platform::os_version(),
        vixeeny_platform::crash::stack,
    );
    if let Some(dir) = vixeeny_common::paths::crash_dir() {
        vixeeny_platform::crash::catch(&dir, vixeeny_common::paths::log_dir().as_deref(), "vixeeny-app", &program);
    }
    let ran = run();
    // The cards of the last moments (a failure, an update found) are shown though the process ends.
    toast::flush(Duration::from_secs(2));
    if let Err(e) = ran {
        tracing::error!("fatal: {e:#}");
        eprintln!("vixeeny-app: {e:#}");
        std::process::exit(1);
    }
}

/// Watches a spawned helper process on a tiny detached thread and logs if it crashes or exits with an error code.
/// Catches fast-fail (`0xc0000409`) and DLL-load faults that never reach the child's own exception filter.
pub(crate) fn watch_child(mut child: std::process::Child, name: &'static str) {
    let _ = std::thread::Builder::new().name(format!("{name}-wait")).stack_size(64 * 1024).spawn(move || {
        let Ok(status) = child.wait() else {
            return;
        };
        if let Some(code) = status.code().filter(|c| *c != 0).map(|c| c as u32) {
            match vixeeny_platform::crash::describe_exit(code) {
                Some(what) => tracing::error!("{name} crashed: exception 0x{code:08x} ({what})"),
                None => tracing::warn!("{name} exited with code {code}"),
            }
        }
    });
}

/// Watches a spawned UI helper process (`settings`, `cut`, `edit`) and automatically restarts it up to 3 times if it
/// crashes shortly after startup. The first crash offers to send a report.
pub(crate) fn watch_child_with_retry(
    mut child: std::process::Child,
    name: &'static str,
    lang: vixeeny_common::i18n::Lang,
    respawn: impl Fn() -> std::io::Result<std::process::Child> + Send + 'static,
) {
    const MAX_RETRIES: u8 = 3;
    const HEALTHY_AFTER: Duration = Duration::from_secs(30);
    let _ = std::thread::Builder::new().name(format!("{name}-retry")).stack_size(64 * 1024).spawn(move || {
        let mut retries = 0u8;
        let mut started = std::time::Instant::now();
        loop {
            let Ok(status) = child.wait() else {
                return;
            };
            let Some(code) = status.code().filter(|c| *c != 0).map(|c| c as u32) else {
                return;
            };
            let crashed = match vixeeny_platform::crash::describe_exit(code) {
                Some(what) => {
                    tracing::error!("{name} crashed: exception 0x{code:08x} ({what})");
                    true
                }
                None => {
                    tracing::warn!("{name} exited with code {code}");
                    false
                }
            };
            if !crashed {
                return;
            }
            if started.elapsed() >= HEALTHY_AFTER {
                retries = 0;
            }
            let first = retries == 0;
            if retries < MAX_RETRIES {
                retries += 1;
                tracing::info!("{name}: automatic restart attempt {retries}/{MAX_RETRIES}");
                let next = respawn();
                // Once for crashes in a row, and over the window started again.
                if first {
                    report::offer_after_crash(lang);
                }
                match next {
                    Ok(next) => {
                        child = next;
                        started = std::time::Instant::now();
                        continue;
                    }
                    Err(e) => tracing::error!("{name}: restart attempt {retries} failed: {e}"),
                }
            }
            tracing::error!("{name}: not restarted any more");
            return;
        }
    });
}

/// Where a window of `size` logical pixels goes, in the middle of the main screen, and the scale of that screen.
fn centered(size: (f32, f32)) -> (vixeeny_platform::PhysicalRect, f32) {
    let monitors = vixeeny_platform::monitors().unwrap_or_default();
    let primary = monitors.iter().find(|m| m.primary).or_else(|| monitors.first());
    let scale = primary.map_or(1.0, |m| m.scale_factor() as f32);
    let (w, h) = ((size.0 * scale).round() as u32, (size.1 * scale).round() as u32);
    let (x, y) = primary.map_or((120, 120), |m| {
        (m.rect.x + (m.rect.width as i32 - w as i32) / 2, m.rect.y + (m.rect.height as i32 - h as i32) / 2)
    });
    (vixeeny_platform::PhysicalRect::new(x, y, w, h), scale)
}

/// Whether the windows are dark: the setting, or the OS's own for `system`.
fn dark(config: &Config) -> bool {
    vixeeny_overlay::dark_theme(&config.general.theme, vixeeny_platform::system_prefers_dark())
}

/// The display language: the setting, or the OS's own for `auto`.
fn lang(setting: &str) -> vixeeny_common::i18n::Lang {
    vixeeny_common::i18n::Lang::resolve(setting, vixeeny_platform::user_locale().as_deref())
}

/// Runs one action. Failures are logged, not fatal: the app stays available for the next one.
fn perform(action: ActionId, config: &Config, frozen: Option<ipc::Frozen>) {
    use ActionId::{CaptureAllMonitors, CaptureFullscreen, CaptureLastRegion, CaptureWindow};
    match action {
        // Nothing to take again yet: said rather than a capture of nothing.
        CaptureLastRegion if region::last_zone().is_none() => {
            if let Some(held) = &frozen {
                vixeeny_capture::freeze::release(held);
            }
            let text =
                vixeeny_common::i18n::tr(vixeeny_common::i18n::Key::ToastNoLastRegion, lang(&config.general.language));
            toast::notify(config, &toast::Toast::Failed(toast::Failed::Capture, text.to_owned()));
        }
        ActionId::CaptureRegion => {
            if let Err(e) = region::run(config, region::Mode::Editor, frozen) {
                tracing::error!("editor failed: {e:#}");
                let text = toast::failure_text(&e, lang(&config.general.language));
                toast::notify(config, &toast::Toast::Failed(toast::Failed::Capture, text));
            }
        }
        ActionId::CaptureText | ActionId::CapturePin => {
            let mode = if action == ActionId::CaptureText { region::Mode::Text } else { region::Mode::Pin };
            if let Err(e) = region::run(config, mode, frozen) {
                tracing::error!("zone capture failed: {e:#}");
                let text = toast::failure_text(&e, lang(&config.general.language));
                toast::notify(config, &toast::Toast::Failed(toast::Failed::Capture, text));
            }
        }
        ActionId::CaptureScrolling => {
            if let Err(e) = region::run(config, region::Mode::Scroll, frozen) {
                tracing::error!("scrolling capture failed: {e:#}");
                let text = toast::failure_text(&e, lang(&config.general.language));
                toast::notify(config, &toast::Toast::Failed(toast::Failed::Capture, text));
            }
        }
        CaptureFullscreen | CaptureWindow | CaptureAllMonitors | CaptureLastRegion => {
            match direct_capture(action, config, frozen) {
                Ok(None) => tracing::debug!("no window chosen"),
                Ok(Some((path, thumb))) => {
                    tracing::debug!("saved {}", path.display());
                    if config.image.for_action(action).keep_copy {
                        let saved = toast::Toast::Saved(toast::Saved::Image, path);
                        toast::notify_with(config, &saved, thumb);
                    }
                }
                Err(e) => {
                    tracing::error!("capture failed: {e:#}");
                    let lang = lang(&config.general.language);
                    let text = toast::failure_text(&e, lang);
                    toast::notify(config, &toast::Toast::Failed(toast::Failed::Capture, text));
                }
            }
        }
        other => tracing::debug!("action {other:?} is not implemented yet"),
    }
}

/// The window the user clicks among those on screen, and an optional sub-rectangle (client area or browser web-page
/// viewport) when `Tab` was pressed; `None` when they give up.
fn pick_window(
    monitors: &[vixeeny_platform::MonitorInfo],
    cursor: (i32, i32),
) -> anyhow::Result<Option<(vixeeny_platform::WindowInfo, Option<vixeeny_platform::PhysicalRect>)>> {
    let bounds = vixeeny_platform::virtual_bounds(monitors.iter().map(|m| &m.rect)).context("no screen")?;
    // Those on a screen (a minimized window is far outside). Vixeeny's settings can be taken too; its popups are not
    // listed (tool windows).
    let windows: Vec<vixeeny_platform::WindowInfo> = vixeeny_platform::top_level_windows()?
        .into_iter()
        .filter(|w| w.pid != std::process::id() && w.rect.intersection(&bounds).is_some())
        .collect();
    let rects = windows.iter().map(|w| w.rect).collect();
    let ids: Vec<vixeeny_platform::WindowId> = windows.iter().map(|w| w.id).collect();
    let scale = vixeeny_platform::monitor_at(monitors, cursor.0, cursor.1).map_or(1.0, |m| m.scale_factor() as f32);
    let accent = vixeeny_platform::system_accent().unwrap_or([0, 120, 212]);
    let chosen = vixeeny_overlay::picker::pick(rects, bounds, cursor, accent, scale, move |i| {
        let id = ids[i];
        let mut out = Vec::new();
        if let Some(client) = vixeeny_platform::window_client_rect(id) {
            out.push(client);
        }
        if let Some(doc) = vixeeny_platform::window_document_rect(id) {
            out.push(doc);
        }
        out
    })?;
    Ok(chosen.and_then(|(i, sub)| windows.into_iter().nth(i).map(|w| (w, sub))))
}

/// Takes and saves the capture (from the screens the daemon `held` at the press, when it did); returns where, with the
/// notification's thumbnail when it is shown. `None`: the user gave up choosing the window.
fn direct_capture(
    action: ActionId,
    config: &Config,
    held: Option<ipc::Frozen>,
) -> anyhow::Result<Option<(std::path::PathBuf, Option<toast::Thumb>)>> {
    use vixeeny_capture::{CaptureOptions, Capturer};

    /// Releases the daemon's held screens on every exit path, including early errors.
    struct ReleaseHeld(Option<ipc::Frozen>);
    impl Drop for ReleaseHeld {
        fn drop(&mut self) {
            if let Some(frozen) = self.0.take() {
                vixeeny_capture::freeze::release(&frozen);
            }
        }
    }
    let mut held = ReleaseHeld(held);

    vixeeny_platform::ensure_dpi_aware();
    let monitors = vixeeny_platform::monitors()?;
    let cursor = vixeeny_platform::cursor_position()?;
    let (foreground, window_sub) = if action == ActionId::CaptureWindow {
        // The user points at the window (or its content area via Tab) to capture.
        match pick_window(&monitors, cursor)? {
            Some((window, sub)) => (Some(window), sub),
            None => return Ok(None),
        }
    } else {
        (vixeeny_platform::foreground_window()?, None)
    };
    let started = std::time::Instant::now();
    let zone = if action == ActionId::CaptureLastRegion { region::last_zone() } else { window_sub };
    let snapshot = still::Snapshot { monitors, cursor, foreground, zone };
    let image_settings = &config.image.for_action(action);
    let dir = if image_settings.keep_copy {
        vixeeny_common::paths::ready_dir(&config.paths.images, vixeeny_common::paths::DEFAULT_IMAGES)
            .context("cannot make the images folder")?
    } else {
        std::path::PathBuf::new()
    };
    let now = vixeeny_platform::local_time();
    let destination = still::Destination {
        dir: &dir,
        keep_copy: image_settings.keep_copy,
        template: config.image_template(action),
        per_app_subfolder: config.paths.per_app_subfolder.images,
        use_foreground_app: true,
        app_names: &config.paths.app_names,
        now: &now,
        after_save: None,
    };
    let options = CaptureOptions { show_cursor: image_settings.show_cursor, tonemap: Some(tonemap_hdr) };
    let (format, settings) = image_output(image_settings);
    // The notification's thumbnail is made from the picture saved, not from the file.
    let thumb = std::sync::Mutex::new(None);
    let card = image_settings.keep_copy && config.notifications.enabled && config.notifications.image_saved;
    // The clipboard does not wait for the thumbnail: both are made side by side.
    let after = |image: &vixeeny_image::Bgra<'_>, encoded: Option<still::Encoded<'_>>, name: &str| {
        std::thread::scope(|scope| {
            if card {
                scope.spawn(|| {
                    let scaled = thumbnail::scaled(image, 640);
                    if let Ok(mut slot) = thumb.lock() {
                        *slot = Some(scaled);
                    }
                });
            }
            clipboard::after_save(image_settings, image, encoded, name)
        })
    };
    let destination =
        still::Destination { after_save: (image_settings.copy_to_clipboard || card).then_some(&after), ..destination };
    // Asked once the window is captured.
    let backdrop = window_backdrop_kind(image_settings)
        .then_some(|| window_backdrop(image_settings).unwrap_or(vixeeny_image::backdrop::Backdrop::Blur));
    let run = |backend: &mut dyn vixeeny_capture::StillBackend| {
        let mut capturer = Capturer::new(backend, snapshot.monitors.clone());
        still::run(
            action,
            &snapshot,
            &mut capturer,
            &destination,
            options,
            still::Output {
                format,
                settings: &settings,
                keep_hdr: keep_hdr(image_settings),
                backdrop: backdrop.as_ref().map(|b| b as &dyn Fn() -> vixeeny_image::backdrop::Backdrop),
                scale: image_settings.scale,
            },
            &vixeeny_platform::exe_metadata,
        )
    };
    // The screens the daemon held at the press; captured now if they cannot be read (the monitors changed, the device
    // was lost).
    let mut result = held.0.take().map(|frozen| {
        let result = run(&mut vixeeny_capture::freeze::Held::new(&frozen));
        vixeeny_capture::freeze::release(&frozen);
        result
    });
    if let Some(Err(still::StillError::Capture(e))) = &result {
        tracing::debug!("the held screens cannot be read ({e}), captured now");
        result = None;
    }
    let path = match result {
        Some(result) => result?,
        // Vixeeny's own windows in the picture as the settings say (as in the held screens).
        None => vixeeny_platform::own_windows::while_captured(image_settings.show_own_windows, || {
            let mut backend = capture_backend::Lent::take()?;
            let mut result = run(&mut *backend);
            if backend.kept
                && let Err(still::StillError::Capture(e)) = &result
            {
                // The kept device may be gone (a driver update, the computer asleep): once more with a new one.
                tracing::debug!("capture with the kept device failed ({e}), with a new one");
                backend.renew()?;
                result = run(&mut *backend);
            }
            if matches!(result, Err(still::StillError::Capture(_))) {
                backend.discard();
            }
            anyhow::Ok(result?)
        })?,
    };
    tracing::info!("screenshot taken in {:?}", started.elapsed());
    let thumb = thumb.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(Some((path, thumb)))
}

/// Whether window captures are set on a background.
fn window_backdrop_kind(image: &Image) -> bool {
    matches!(image.window_backdrop.as_str(), "wallpaper" | "blur" | "colour" | "gradient")
}

/// What a window capture is set on, by the setting: the wallpaper blurred (`blur`, from before, too), a plain colour or
/// a gradient; nothing by default.
fn window_backdrop(image: &Image) -> Option<vixeeny_image::backdrop::Backdrop> {
    use vixeeny_image::backdrop::Backdrop;
    match image.window_backdrop.as_str() {
        "wallpaper" | "blur" => Some(wallpaper()),
        "colour" => Some(Backdrop::Colour(
            image.backdrop_colour().or_else(vixeeny_platform::system_accent).unwrap_or([0, 120, 212]),
        )),
        "gradient" => {
            let (from, to) = image.backdrop_gradient();
            Some(Backdrop::Gradient(from, to))
        }
        _ => None,
    }
}

/// The desktop's wallpaper as a background; the window itself, blurred, when its picture cannot be read (a format not
/// read here, a file gone).
fn wallpaper() -> vixeeny_image::backdrop::Backdrop {
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;
    use vixeeny_image::backdrop::{Backdrop, Picture};
    type Cached = (std::path::PathBuf, Option<(SystemTime, u64)>, Arc<Picture>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    match vixeeny_platform::wallpaper() {
        vixeeny_platform::Wallpaper::Picture(path) => {
            let stamp = std::fs::metadata(&path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
            if let Ok(guard) = CACHE.lock()
                && let Some((cached_path, cached_stamp, pic)) = guard.as_ref()
                && *cached_path == path
                && *cached_stamp == stamp
            {
                return Backdrop::Picture(Arc::clone(pic));
            }
            let Some(pic) = std::fs::read(&path).ok().and_then(|bytes| Picture::read(&bytes)).map(Arc::new) else {
                return Backdrop::Blur;
            };
            if let Ok(mut guard) = CACHE.lock() {
                *guard = Some((path, stamp, Arc::clone(&pic)));
            }
            Backdrop::Picture(pic)
        }
        vixeeny_platform::Wallpaper::Colour(c) => Backdrop::Colour(c),
    }
}

/// On an HDR screen, the user's choice: keep HDR (`keep_hdr`), or convert to SDR. Formats that cannot hold HDR (WebP)
/// are always converted.
fn keep_hdr(image: &Image) -> bool {
    matches!(image.hdr.as_str(), "keep_hdr" | "hdr")
}

/// HDR monitors become SDR through the documented tone mapper (`vixeeny_image::tonemap`).
fn tonemap_hdr(rgba: &[f32], info: &vixeeny_platform::HdrInfo) -> Vec<u8> {
    vixeeny_image::tonemap::tonemap_frame(
        rgba,
        &vixeeny_image::tonemap::ToneMapParams { sdr_white_nits: info.sdr_white_nits, peak_nits: info.peak_nits },
    )
}

/// Output format and settings from `[image]`. An unknown value falls back to the default (PNG, 4:4:4), never to a
/// failed capture.
fn image_output(image: &Image) -> (vixeeny_image::ImageFormat, vixeeny_image::Settings) {
    use vixeeny_image::{ImageFormat, PngCompression, Settings};
    let mut settings = Settings::default();
    settings.png.compression = match image.png.compression.as_str() {
        "default" => PngCompression::Default,
        "high" => PngCompression::High,
        _ => PngCompression::Fast,
    };
    settings.png.oxipng_level = (image.png.optimize > 0).then(|| image.png.optimize.min(6));
    settings.jpeg.quality = image.jpeg.quality.clamp(1, 100);
    settings.webp.lossless = image.webp.lossless;
    settings.webp.quality = f32::from(image.webp.quality.min(100));
    settings.webp.effort = image.webp.effort.min(6);
    settings.avif.quality = image.avif.quality.min(100);
    settings.avif.depth = if image.avif.depth >= 10 { 10 } else { 8 };
    settings.avif.speed = image.avif.speed.min(vixeeny_common::config::AVIF_MAX_SPEED);
    settings.jxl.lossless = image.jxl.lossless;
    settings.jxl.distance = jxl_distance(image.jxl.quality);
    settings.jxl.effort = image.jxl.effort.clamp(1, 9);
    let format = ImageFormat::from_name(&image.format).filter(|f| f.available()).unwrap_or_else(|| {
        tracing::warn!("image format `{}` is not available, using PNG", image.format);
        ImageFormat::Png
    });
    (format, settings)
}

/// The JPEG XL distance of a 1-100 quality, as `cjxl -q` maps it (90 → 1.0, visually lossless).
fn jxl_distance(quality: u8) -> f32 {
    let q = f32::from(quality.clamp(1, 100));
    if q >= 30.0 { 0.1 + (100.0 - q) * 0.09 } else { 6.4 + (30.0 - q) * 0.2 }
}

/// `--action <name>` (default: open the settings), and the screens the daemon froze for it (`--frozen`).
fn parse_action() -> anyhow::Result<(ActionId, Option<ipc::Frozen>)> {
    let mut args = std::env::args().skip(1);
    let mut action = ActionId::OpenSettings;
    let mut frozen = None;
    while let Some(arg) = args.next() {
        if arg == "--action" {
            let name = args.next().context("--action needs a value")?;
            action = ActionId::from_cli_name(&name).with_context(|| format!("unknown action `{name}`"))?;
        } else if arg == "--frozen" {
            let value = args.next().context("--frozen needs a value")?;
            frozen = ipc::Frozen::from_arg(&value);
        }
    }
    Ok((action, frozen))
}

/// The settings as they are now, when the file was written since `read_at` (then updated); `None` when it was not. A
/// file whose time cannot be read is read every time.
fn fresh_config(read_at: &mut Option<std::time::SystemTime>) -> Option<Config> {
    let stamp = vixeeny_common::paths::config_file()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok());
    if stamp.is_some() && stamp == *read_at {
        return None;
    }
    let fresh = Config::read_current()?;
    *read_at = stamp;
    Some(fresh)
}

/// How long an app that said it is idle still listens for an action the daemon sent before it knew.
const IDLE_GRACE: Duration = Duration::from_millis(500);

/// An action is running (the next ones wait for it).
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs one action. Returns a follow-up action when the action was the overlay and the user picked something in it.
fn run_action(
    action: ActionId,
    frozen: Option<ipc::Frozen>,
    config: &mut Config,
    recording: &mut Recording,
) -> Option<ActionId> {
    match action {
        ActionId::RecordToggle
        | ActionId::RecordRegion
        | ActionId::RecordWindow
        | ActionId::RecordPause
        | ActionId::RecordDiscard
        | ActionId::ReplayToggle
        | ActionId::ReplaySave
        | ActionId::ReplayEdit => recording.handle(action, config),
        ActionId::ReplayWatch => recording.watch(config),
        ActionId::OverlayToggle => return overlay(config, recording),
        ActionId::OpenSettings => open_settings(),
        _ => perform(action, config, frozen),
    }
    REOPEN_STRIP.take().then_some(ActionId::OverlayToggle)
}

struct Actions<'a, W: std::io::Write> {
    config: &'a mut Config,
    recording: &'a mut Recording,
    send: &'a mut W,
}

impl<W: std::io::Write> Actions<'_, W> {
    /// Runs `action`, then the one the user picked in the overlay, if any.
    fn run(&mut self, action: ActionId, frozen: Option<ipc::Frozen>) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering;
        BUSY.store(true, Ordering::Release);
        let mut next = run_action(action, frozen, self.config, self.recording);
        while let Some(action) = next {
            next = run_action(action, None, self.config, self.recording);
        }
        if std::mem::take(&mut self.recording.missed) {
            ipc::write_msg(self.send, &AppToDaemon::GameMissed)?;
        }
        // The windows of the actions are gone: what their drawing kept goes too (the replay can keep this process for
        // hours).
        vixeeny_overlay::gfx::release_shared();
        vixeeny_capture::freeze::trim_reader();
        BUSY.store(false, Ordering::Release);
        self.recording.report(self.send, self.config)
    }
}

thread_local! {
    /// The side strip was pinned the last time it closed: it opens pinned.
    static STRIP_PINNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The strip was pinned when the user picked the action that runs now: show it again after.
    static REOPEN_STRIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The settings window is a process of its own: the hotkeys keep working while it is open.
fn open_settings() {
    if let Err(e) = settings::spawn(false) {
        tracing::error!("{e:#}");
    }
}

fn overlay(config: &Config, recording: &Recording) -> Option<ActionId> {
    let (recording, replay) = recording.flags();
    let outcome = match side::run(config, recording, replay, STRIP_PINNED.get()) {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::error!("overlay failed: {e:#}");
            return None;
        }
    };
    STRIP_PINNED.set(outcome.pinned);
    // The strip is gone once the loop ends, but the screen must show it gone before a capture freezes it: two
    // compositions (the one under way may still have it).
    if outcome.action.is_some() {
        vixeeny_platform::wait_for_composition();
        vixeeny_platform::wait_for_composition();
    }
    // Pinned: it comes back once the action is done (see `run_action`).
    REOPEN_STRIP.set(outcome.pinned && outcome.action.is_some());
    outcome.action
}

/// A replay that ends by itself this soon after it started failed at once: started again, it would fail again.
const REPLAY_FAILS_AT_ONCE: Duration = Duration::from_secs(30);

/// Whether a replay that started at `since` and ended by itself at `now` is given up for its game.
fn gave_up(since: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    since.is_some_and(|since| now.saturating_duration_since(since) < REPLAY_FAILS_AT_ONCE)
}

/// How long a closed or crashed game's replay buffer is kept on disk (zero RAM), for the replay save shortcut.
const PARK_DURATION: Duration = Duration::from_secs(5 * 60);

/// A replay buffer spilled to disk when its game closed or crashed: the replay save shortcut saves it for up to
/// [`PARK_DURATION`] (deleted at once when another game starts, or when the time is over).
struct ParkedReplay {
    exe: String,
    file: std::sync::Arc<record::Parked>,
    expires_at: std::time::Instant,
}

/// The recording started by `RecordToggle`, if any.
#[derive(Default)]
struct Recording {
    handle: Option<record::Handle>,
    /// The replay buffer (`ReplayToggle`), which runs alongside a recording.
    replay: Option<record::Handle>,
    /// The game (its process, executable and window) the replay was started for: the replay stops when it closes.
    replay_game: Option<(u32, String, vixeeny_platform::WindowId)>,
    /// When the replay started: one that ends by itself soon after is not started again for its game.
    replay_since: Option<std::time::Instant>,
    /// Replay buffer spilled to disk when the last game closed/crashed, kept up to 5 min for the same game.
    parked: Option<ParkedReplay>,
    /// Watches the replay's game for its own windows over it (an in-game web page), and whether the replay films the
    /// screen for one now.
    pages: Option<(vixeeny_platform::GameWindows, bool)>,
    /// Coalesces bursts of game-window events into a single pending `Wake::Pages` check.
    pages_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A game whose replay the user stopped by hand: it is not started again for it.
    declined: Option<u32>,
    /// The last look at the games found none to start the replay for (the daemon tells of it again, see
    /// [`AppToDaemon::GameMissed`]).
    missed: bool,
    /// The games announced while they run, the replay on or off: each is told once per run of the game, and again only
    /// when the replay changed.
    announced: Vec<(u32, bool)>,
    /// Tells games from other full-screen programs.
    games: vixeeny_platform::games::Detector,
    /// Asks the main loop to look at the foreground again (the game closed).
    look: Option<Sender<Wake>>,
}

/// Hands what the daemon sends to the main loop, until the connection ends: then says the daemon is gone, so that the
/// app ends too (a recording or a replay is finished first) rather than going on, out of reach, beside the app the
/// daemon starts next.
fn relay(mut recv: impl std::io::Read, tx: &Sender<Wake>) {
    while let Ok(Some(mut msg)) = ipc::read_msg::<_, DaemonToApp>(&mut recv) {
        // The overlay's shortcut again while the strip is open: it closes, nothing waits to open it once more.
        if let DaemonToApp::RunAction { action: ActionId::OverlayToggle, frozen } = &mut msg
            && side::dismiss_open()
        {
            if let Some(frozen) = frozen.take() {
                vixeeny_capture::freeze::release(&frozen);
            }
            continue;
        }
        // A zone capture's shortcut again while its editor is open: it closes.
        if let DaemonToApp::RunAction { action, frozen } = &mut msg
            && action.freezes_screen()
            && region::dismiss_open()
        {
            if let Some(frozen) = frozen.take() {
                vixeeny_capture::freeze::release(&frozen);
            }
            continue;
        }
        // Frozen while another action runs: they would hide it, and the action that waits for its turn captures the
        // screen itself (Vixeeny's own windows go on meanwhile).
        if let DaemonToApp::RunAction { action, frozen } = &mut msg
            && BUSY.load(std::sync::atomic::Ordering::Acquire)
            && let Some(frozen) = frozen.take()
        {
            vixeeny_capture::freeze::release(&frozen);
            if action.freezes_screen() {
                vixeeny_platform::own_windows::hold(false);
            }
        }
        if tx.send(Wake::Daemon(msg)).is_err() {
            // The main loop ended.
            return;
        }
    }
    tracing::info!("the daemon went away");
    let _ = tx.send(Wake::DaemonGone);
}

/// What wakes the main loop.
enum Wake {
    Daemon(DaemonToApp),
    /// The connection to the daemon ended.
    DaemonGone,
    /// The game of the replay closed.
    Look,
    /// A window came in front, or one of the game's showed or went (see `Recording::follow_pages`).
    Pages,
    /// A recording paused, resumed or ended.
    Recording,
}

impl Recording {
    /// `(recording, replay buffer)` is running.
    fn flags(&self) -> (bool, bool) {
        (self.handle.is_some(), self.replay.is_some())
    }

    /// Deletes an expired parked replay file if its 5-minute window has elapsed.
    fn expire_parked(&mut self) {
        if self.parked.as_ref().is_some_and(|p| std::time::Instant::now() >= p.expires_at) {
            tracing::info!("parked replay expired after 5 minutes: deleting temporary file");
            self.parked = None;
        }
    }

    /// Remaining wait before a parked replay expires, if any.
    fn parked_timeout(&self) -> Option<Duration> {
        self.parked.as_ref().map(|p| p.expires_at.saturating_duration_since(std::time::Instant::now()))
    }

    /// Called when the daemon saw a game come to the foreground, when the replay settings changed, and when the
    /// replay's game closed. With the replay on: starts it for the game open (the one in front first), stops it when
    /// that game closes (or the replay was turned off). Tells about each game in a notification, the replay on or off.
    fn watch(&mut self, config: &Config) {
        self.expire_parked();
        self.missed = false;
        // The capture ended by itself (it failed): the replay starts again with the game in front, unless it failed as
        // soon as it started (it would fail again, each time with a notification).
        if self.replay.as_ref().is_some_and(record::Handle::finished) {
            tracing::info!("the replay's capture ended");
            self.replay = None;
            let game = self.replay_game.take();
            if gave_up(self.replay_since.take(), std::time::Instant::now()) {
                tracing::warn!("the replay failed right after it started: not started again for this game");
                self.declined = game.map(|(pid, ..)| pid);
            }
            self.pages = None;
        }
        // A recording runs: the replay waits for its end (see `handle`).
        if self.handle.is_some() {
            self.missed = self.replay.is_none() && self.declined.is_none();
            return;
        }
        if let Some((pid, exe, window)) = &self.replay_game {
            let never = config.replay.never.iter().any(|e| e.eq_ignore_ascii_case(exe));
            let (pid, exe, window) = (*pid, exe.clone(), *window);
            let closed = !vixeeny_platform::process_alive(pid);
            if !config.replay.enabled || never || closed {
                // When the game closed or crashed with replay still enabled, spill the buffer to disk for up to 5 min
                // (zero RAM held) so reopening the same game preserves pre-crash footage.
                if closed
                    && config.replay.enabled
                    && !never
                    && let Some(replay) = &self.replay
                    && let Some(cache) = vixeeny_common::paths::cache_dir()
                {
                    let ext = match config.replay_video().container.as_str() {
                        "mkv" => "mkv",
                        "webm" => "webm",
                        _ => "mp4",
                    };
                    let stamp = vixeeny_platform::monotonic_ns();
                    let file =
                        record::Parked::new(cache.join("parked-replay").join(format!("parked-{pid}-{stamp}.{ext}")));
                    replay.park_to(std::sync::Arc::clone(&file));
                    self.parked =
                        Some(ParkedReplay { exe, file, expires_at: std::time::Instant::now() + PARK_DURATION });
                    tracing::info!("game closed: replay buffer parked on disk for up to 5 minutes");
                } else {
                    tracing::info!("the game closed (or the replay was turned off): replay stopped");
                    self.parked = None;
                }
                if never {
                    self.declined = Some(pid);
                }
                self.replay_game = None;
                self.stop_replay();
                // Closed with the replay on: another game may already be in front (it came there while this one still
                // showed), and nothing else will say so.
                if !closed || never || !config.replay.enabled {
                    return;
                }
            } else {
                let follow_focus = config.replay.multi_game == "follow_focus";
                if !follow_focus && vixeeny_platform::window_shown(window) {
                    return;
                }
                match self.games.game_in_front(game_lists(config)) {
                    None => return,
                    // The same game (or its companion window) is in front.
                    Some(game) if game.pid == pid => {
                        if !vixeeny_platform::window_shown(window) {
                            self.film_window(&game);
                        }
                        return;
                    }
                    // Another game is in front: switch when `follow_focus` is enabled or the old window vanished.
                    Some(_) => {}
                }
                tracing::info!("another game is in front: moving replay to it");
                self.parked = None;
                self.replay_game = None;
                self.stop_replay();
            }
        }
        // Turned off in the settings: the buffer goes, its memory or files with it.
        if !config.replay.enabled {
            self.parked = None;
            self.stop_replay();
        }
        // The parked replay of a game that closed goes when another game starts, not for one that was open behind.
        let game = if self.parked.is_some() {
            self.games.game_in_front(game_lists(config))
        } else {
            self.games.open_game(game_lists(config))
        };
        let Some(game) = game else {
            self.missed = true;
            return;
        };
        if !config.replay.enabled {
            if config.notifications.game_start(false) && self.first_time(&game, false) {
                announce(config, false, &game);
            }
            return;
        }
        // Discard any parked replay from a different game as soon as another game launches.
        if let Some(parked) = &self.parked
            && let Some(new_exe) = game.exe_path.as_deref().and_then(vixeeny_platform::games::exe_name)
            && !new_exe.eq_ignore_ascii_case(&parked.exe)
        {
            tracing::info!("switched to a different game ({new_exe}): discarding parked replay of {}", parked.exe);
            self.parked = None;
        }
        let declined = self.declined.is_some_and(|pid| vixeeny_platform::games::part_of_game(game.pid, pid));
        if self.replay.is_some() || declined {
            return;
        }
        if self.start_replay(config, &game) && config.notifications.game_start(true) && self.first_time(&game, true) {
            announce(config, true, &game);
        }
    }

    /// Whether `game` (or the game it is part of) is not yet announced in this run of it with the replay `on` (or off).
    fn first_time(&mut self, game: &vixeeny_platform::WindowInfo, on: bool) -> bool {
        self.announced.retain(|(pid, _)| vixeeny_platform::process_alive(*pid));
        let known = self.announced.iter_mut().find(|(pid, _)| vixeeny_platform::games::part_of_game(game.pid, *pid));
        match known {
            Some((_, told)) if *told == on => false,
            Some((_, told)) => {
                *told = on;
                true
            }
            None => {
                self.announced.push((game.pid, on));
                true
            }
        }
    }

    /// Starts the replay for `game`; `false` (logged) when it cannot.
    fn start_replay(&mut self, config: &Config, game: &vixeeny_platform::WindowInfo) -> bool {
        let exe = game.exe_path.as_deref().and_then(vixeeny_platform::games::exe_name).unwrap_or_default();
        let prefix = self
            .parked
            .as_ref()
            .filter(|p| p.exe.eq_ignore_ascii_case(&exe))
            .map(|p| std::sync::Arc::downgrade(&p.file));
        match record::start_replay(config, game, prefix) {
            Ok(handle) => {
                // The program, not the window title (which may be personal).
                tracing::info!("full-screen game ({exe}): replay started");
                self.replay = Some(handle);
                self.replay_since = Some(std::time::Instant::now());
                self.replay_game = Some((game.pid, exe, game.id));
                self.declined = None;
                // The game's web pages are windows of their own: the replay films the screen while one shows.
                self.pages_pending.store(false, std::sync::atomic::Ordering::Release);
                self.pages = self.look.clone().and_then(|look| {
                    let pending = std::sync::Arc::clone(&self.pages_pending);
                    vixeeny_platform::on_game_windows(game.pid, move || {
                        if !pending.swap(true, std::sync::atomic::Ordering::AcqRel) {
                            let _ = look.send(Wake::Pages);
                        }
                    })
                    .map(|watch| (watch, false))
                });
                self.follow_pages(config);
                if let Some(look) = self.look.clone() {
                    vixeeny_platform::on_process_exit(game.pid, move || {
                        let _ = look.send(Wake::Look);
                    });
                }
                true
            }
            Err(e) => {
                tracing::error!("cannot start the replay buffer: {e:#}");
                let text = toast::failure_text(&e, lang(&config.general.language));
                toast::notify(config, &toast::Toast::Failed(toast::Failed::ReplayStart, text));
                // Not again for this game.
                self.declined = Some(game.pid);
                false
            }
        }
    }

    /// Has the replay film the game's screen while one of the game's own windows shows over it (an in-game web page,
    /// its shop), and the game's window alone otherwise: another program over the game stays out of the replay.
    fn follow_pages(&mut self, config: &Config) {
        // The game's window went and a new one of the game is in front: the replay films it from now on.
        if let Some((pid, _, window)) = &self.replay_game
            && !vixeeny_platform::window_shown(*window)
        {
            let pid = *pid;
            if let Some(game) = self.games.game_in_front(game_lists(config)).filter(|game| game.pid == pid) {
                self.film_window(&game);
            }
        }
        let (Some(replay), Some((pid, _, window)), Some((_, screen))) =
            (&self.replay, &self.replay_game, &mut self.pages)
        else {
            return;
        };
        let page = vixeeny_platform::game_page_in_front(*window, *pid);
        if page != *screen {
            *screen = page;
            replay.film_screen(page);
        }
    }

    /// Has the replay film `game`, the game's window in place of the one it closed or hid.
    fn film_window(&mut self, game: &vixeeny_platform::WindowInfo) {
        if let (Some(replay), Some((_, _, window))) = (&self.replay, &mut self.replay_game)
            && *window != game.id
        {
            tracing::info!("the game made a new window: the replay films it");
            *window = game.id;
            replay.film_window(game.id);
        }
    }

    /// Stops the buffer: its memory is freed, its files on disk removed. Ends aside: a recording asked meanwhile starts
    /// at once.
    fn stop_replay(&mut self) {
        self.pages = None;
        if let Some(replay) = self.replay.take() {
            replay.end_aside();
            tracing::info!("replay stopped, its buffer released once it ends");
        }
    }

    fn handle(&mut self, action: ActionId, config: &Config) {
        match action {
            // During a game only: stops the replay (it stays off for that game), or starts it again.
            ActionId::ReplayToggle => {
                // A recording runs: the replay waits for its end (one capture and one encoder at a time).
                if self.handle.is_some() {
                    tracing::debug!("replay toggle ignored: a recording runs");
                    return;
                }
                if self.replay.is_some() {
                    let game = self.replay_game.take();
                    self.declined = game.as_ref().map(|(pid, ..)| *pid);
                    self.stop_replay();
                    if config.notifications.game_start(false)
                        && let Some(window) = vixeeny_platform::foreground_window().ok().flatten()
                        && game.is_some_and(|(pid, ..)| pid == window.pid)
                    {
                        announce(config, false, &window);
                    }
                } else if let Some(game) = self.games.open_game(game_lists(config)) {
                    if self.start_replay(config, &game) && config.notifications.game_start(true) {
                        announce(config, true, &game);
                    }
                } else {
                    tracing::debug!("replay toggle ignored: no game");
                }
                return;
            }
            ActionId::ReplaySave | ActionId::ReplayEdit => {
                let edit = action == ActionId::ReplayEdit;
                // The buffer of a game that closed: saved as well, once (edited when no buffer runs).
                if let Some(parked) = &self.parked {
                    record::save_parked(parked.file.clone(), config, edit && self.replay.is_none());
                }
                match &self.replay {
                    Some(replay) if edit => replay.save_and_edit(),
                    Some(replay) => replay.save(),
                    None => tracing::debug!("replay save: no buffer runs"),
                }
                return;
            }
            _ => {}
        }
        match (action, &self.handle) {
            (ActionId::RecordDiscard, Some(handle)) => handle.discard(),
            (ActionId::RecordDiscard, None) => tracing::debug!("discard ignored: nothing is recording"),
            (_, Some(handle)) if action.toggles_recording() => handle.stop(),
            (_, None) if action.toggles_recording() => {
                // What to film: the screen, or the window or the zone the user points at (giving up records nothing).
                let film = match action {
                    ActionId::RecordRegion => match region::pick_zone(config) {
                        Ok(Some(zone)) => record::Film::Zone(zone),
                        Ok(None) => return,
                        Err(e) => {
                            tracing::error!("cannot pick the zone to record: {e:#}");
                            return;
                        }
                    },
                    ActionId::RecordWindow => {
                        let picked = (|| {
                            vixeeny_platform::ensure_dpi_aware();
                            pick_window(&vixeeny_platform::monitors()?, vixeeny_platform::cursor_position()?)
                        })();
                        match picked {
                            Ok(Some((_, Some(sub)))) => record::Film::Zone(sub),
                            Ok(Some((window, None))) => record::Film::Window(window),
                            Ok(None) => return,
                            Err(e) => {
                                tracing::error!("cannot pick the window to record: {e:#}");
                                return;
                            }
                        }
                    }
                    _ => record::Film::Screen,
                };
                // The replay stops while a recording runs (one capture and one encoder at a time): its buffer goes with
                // it, and it starts again once the recording ends.
                if self.replay.is_some() {
                    tracing::info!("a recording starts: replay stopped until it ends");
                    self.replay_game = None;
                    self.stop_replay();
                }
                match record::start(config, &film) {
                    Ok(handle) => self.handle = Some(handle),
                    Err(e) => {
                        tracing::error!("cannot start the recording: {e:#}");
                        let text = toast::failure_text(&e, lang(&config.general.language));
                        toast::notify(config, &toast::Toast::Failed(toast::Failed::Recording, text));
                        self.watch(config);
                    }
                }
            }
            (_, Some(handle)) => handle.pause_toggle(),
            (_, None) => {}
        }
    }

    /// Tells the daemon (tray icon) when the state changed, and forgets a finished recording: the replay starts again
    /// then, with the game in front.
    fn report(&mut self, send: &mut impl std::io::Write, config: &Config) -> anyhow::Result<()> {
        let Some(handle) = self.handle.as_mut() else {
            return Ok(());
        };
        let finished = handle.finished();
        let state = if finished { Some(ipc::RecState::Idle) } else { handle.changed() };
        if let Some(state) = state {
            ipc::write_msg(send, &AppToDaemon::RecordingStateChanged(state))?;
        }
        if finished {
            self.handle = None;
            self.watch(config);
        }
        Ok(())
    }
}

/// The notification that a game started, the replay running with it or not.
fn announce(config: &Config, on: bool, game: &vixeeny_platform::WindowInfo) {
    if let Some(exe) = &game.exe_path {
        let meta = vixeeny_platform::exe_metadata(exe);
        let info = vixeeny_common::naming::AppInfo {
            exe_path: Some(exe),
            product_name: meta.product_name.as_deref(),
            file_description: meta.file_description.as_deref(),
            window_title: Some(&game.title),
        };
        let name = vixeeny_common::naming::resolve_app_name(&info, &config.paths.app_names)
            .unwrap_or_else(|| vixeeny_platform::games::display_name(exe, &game.title));
        toast::notify(config, &toast::Toast::Replay(on, exe.into(), name));
    }
}

/// The user's word on which programs are games.
fn game_lists(config: &Config) -> vixeeny_platform::games::Lists<'_> {
    vixeeny_platform::games::Lists { always: &config.replay.always, never: &config.replay.never }
}

fn run() -> anyhow::Result<()> {
    if let Err(e) = vixeeny_platform::set_app_id() {
        tracing::warn!("{e}");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Helper modes that never read `config.toml` skip disk I/O and TOML parsing completely.
    match args.first().map(String::as_str) {
        // The probe child: prints TOML on stdout (see `vixeeny_encode::probe::run_isolated`).
        Some("--probe") => return probe::child(&args[1..]),
        // Ahead of time, nobody waiting: it gives way to everything else.
        Some("--warm-probe") => {
            vixeeny_platform::run_in_background();
            return probe::warm();
        }
        // A notification card (see `toast`).
        Some("--toast") => return toast::run_child(&args[1..]),
        Some("--toast-host") => return toast::run_host(),
        // The daily update check, and the installation (see `update`).
        Some("--update") => return update::run_child(&args[1..]),
        // The administrator's rights (see `admin`).
        Some("--admin") => return admin::run_child(&args[1..]),
        // The choices of the installer's page, on a first install.
        Some("--first-install") => return update::first_install(&args[1..]),
        Some("--autostart-refresh") => return update::refresh_autostart(),
        // The installer's choice: the Print Screen key for Vixeeny rather than Windows' Snipping Tool; the uninstaller
        // gives it back.
        Some("--print-screen") if args.get(1).is_some_and(|a| a == "take") => {
            return whats_new::take_print_screen_now();
        }
        Some("--print-screen") if args.get(1).is_some_and(|a| a == "give") => return whats_new::give_print_screen(),
        Some("--probe-report") => return probe::report(args.iter().any(|a| a == "--force")),
        _ => {}
    }
    let mut config = Config::current();
    match args.first().map(String::as_str) {
        // The recording widget, a process of its own (see `widget`).
        Some("--widget") => return widget::run_child(&config, &args[1..]),
        // The settings window, a process of its own (see `settings`).
        Some("--settings") => return settings::run_child(config, &args[1..]),
        // The video editor of the replays (see `cut`).
        Some("--cut") => return cut::run_child(config, &args[1..]),
        // A saved picture in the zone editor (see `region`).
        Some("--edit") => return region::run_edit(config, &args[1..]),
        // A picture pinned over the windows (see `region`).
        Some("--pin") => return region::run_pin(&config, &args[1..]),
        // What changed, at the first start after an update (see `whats_new`).
        Some("--whats-new") => return whats_new::run_child(&config),
        // A problem report, asked for or offered after a crash (see `report`).
        Some("--report") => return report::run_child(config, &args[1..]),
        Some("--system-info") => {
            vixeeny_platform::attach_console();
            // The displays in physical pixels, as the settings window reports them.
            vixeeny_platform::ensure_dpi_aware();
            let probe = probe::current(false).ok();
            print!("{}", sysinfo::format(&sysinfo::collect(&config, probe.as_ref())));
            return Ok(());
        }
        _ => {}
    }
    let mut config_read_at =
        vixeeny_common::paths::config_file().and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
    let (first_action, first_frozen) = parse_action()?;
    // What the first action needs from the graphics card is made while the app starts: the device reading the frozen
    // screens, the capture device. The editor draws with the device reading the frozen screens; without them it makes
    // its own, ahead too.
    if let Some(frozen) = &first_frozen {
        vixeeny_capture::freeze::warm(frozen);
    } else if first_action.freezes_screen() || first_action == ActionId::OverlayToggle {
        vixeeny_overlay::gfx::warm();
    }
    // Not for screens the daemon held: the capture device is made only if they fail.
    if matches!(
        first_action,
        ActionId::CaptureFullscreen
            | ActionId::CaptureWindow
            | ActionId::CaptureAllMonitors
            | ActionId::CaptureScrolling
    ) && (first_frozen.is_none() || !first_action.holds_screen())
    {
        capture_backend::warm();
    }
    let idle = config.general.app_idle_exit_seconds;
    let idle = Duration::from_secs(u64::from(idle));

    let stream = Endpoint::current_user().connect().context("the Vixeeny daemon is not running")?;
    // One connection, read by its own thread and written here (`&Stream` reads and writes).
    let stream = std::sync::Arc::new(stream);
    let mut send = &*stream;
    ipc::write_msg(&mut send, &Hello::App { pid: std::process::id() })?;
    ipc::write_msg(&mut send, &AppToDaemon::Ready)?;
    let reading = std::sync::Arc::clone(&stream);

    let (tx, rx) = channel();
    let look = tx.clone();
    std::thread::Builder::new().name("ipc-read".into()).spawn(move || relay(&*reading, &tx))?;

    eprintln!("vixeeny-app {} started for {first_action:?}", env!("CARGO_PKG_VERSION"));
    {
        let wake = look.clone();
        record::on_change(move || {
            let _ = wake.send(Wake::Recording);
        });
    }
    // Dropped last, whatever ends the app: the replay files being written are completed first.
    let _saves = record::SavesDone;
    let mut recording = Recording { look: Some(look), ..Recording::default() };
    // The daemon started this process for an action: it comes on the command line, not over the connection (it is not
    // queued on the daemon's side).
    let mut actions = Actions { config: &mut config, recording: &mut recording, send: &mut send };
    actions.run(first_action, first_frozen)?;
    // What an app that was killed left of the games it had closed: cleaned off the shortcut hot path.
    if let Some(parked) = vixeeny_common::paths::cache_dir().map(|d| d.join("parked-replay")) {
        let _ = std::thread::Builder::new().name("clean-parked".into()).spawn(move || {
            let _ = std::fs::remove_dir_all(parked);
        });
    }
    let mut idle_from = std::time::Instant::now();
    loop {
        // While recording, or while the replay runs with a game, the app stays: it sleeps until it is told something
        // (the daemon, the recording, Windows). While a closed game's replay is parked on disk (up to 5 min), wait for
        // its expiry so the temporary file is cleaned up without polling.
        recording.expire_parked();
        let busy = recording.handle.is_some() || recording.replay.is_some() || record::saving();
        let woken = if busy {
            idle_from = std::time::Instant::now();
            match recording.parked_timeout() {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            }
        } else if let Some(wait) = recording.parked_timeout() {
            idle_from = std::time::Instant::now();
            rx.recv_timeout(wait)
        } else {
            rx.recv_timeout(idle.saturating_sub(idle_from.elapsed()))
        };
        match woken {
            Ok(Wake::Daemon(DaemonToApp::RunAction { action, frozen })) => {
                idle_from = std::time::Instant::now();
                // The app may run for long (the replay): each action has the settings as they are now, read again once
                // the file changed.
                if let Some(fresh) = fresh_config(&mut config_read_at) {
                    config = fresh;
                }
                Actions { config: &mut config, recording: &mut recording, send: &mut send }.run(action, frozen)?;
                recording.report(&mut send, &config)?;
            }
            Ok(Wake::Look) => recording.watch(&config),
            Ok(Wake::Pages) => {
                recording.pages_pending.store(false, std::sync::atomic::Ordering::Release);
                recording.follow_pages(&config);
            }
            Ok(Wake::Recording) => {
                recording.report(&mut send, &config)?;
                if recording.replay.as_ref().is_some_and(record::Handle::finished) {
                    recording.watch(&config);
                }
            }
            // The daemon asked us to stop, or went away.
            Ok(Wake::Daemon(DaemonToApp::Shutdown) | Wake::DaemonGone) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(());
            }
            // Idle for long enough (or a parked replay expired): clean up parked file first; stay if still busy.
            Err(RecvTimeoutError::Timeout) => {
                if recording.parked.is_some() {
                    recording.expire_parked();
                    idle_from = std::time::Instant::now();
                    continue;
                }
                ipc::write_msg(&mut send, &AppToDaemon::Idle)?;
                // An action the daemon sent before it read `Idle` (a shortcut pressed then, the screens frozen for it)
                // is still this process's to run. It says first that it stays: the shortcuts pressed while the action
                // runs come here again, instead of starting a second app next to this one.
                let deadline = std::time::Instant::now() + IDLE_GRACE;
                let stays = loop {
                    match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
                        Ok(Wake::Daemon(DaemonToApp::RunAction { action, frozen })) => {
                            ipc::write_msg(&mut send, &AppToDaemon::Ready)?;
                            if let Some(fresh) = fresh_config(&mut config_read_at) {
                                config = fresh;
                            }
                            Actions { config: &mut config, recording: &mut recording, send: &mut send }
                                .run(action, frozen)?;
                            recording.report(&mut send, &config)?;
                            break true;
                        }
                        Ok(Wake::Daemon(DaemonToApp::Shutdown) | Wake::DaemonGone)
                        | Err(RecvTimeoutError::Disconnected) => {
                            return Ok(());
                        }
                        // Nothing an idle app acts on: the grace goes on.
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => break false,
                    }
                };
                if !stays {
                    return Ok(());
                }
                idle_from = std::time::Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon gone (crashed, killed), the app hears it: it would go on recording, out of reach.
    #[test]
    fn the_end_of_the_daemon_connection_wakes_the_app() {
        let (tx, rx) = channel();
        relay(std::io::Cursor::new(Vec::new()), &tx);
        assert!(matches!(rx.try_recv(), Ok(Wake::DaemonGone)));
    }

    /// A replay that fails as soon as it starts is not started again and again, a notification each time.
    #[test]
    fn a_replay_that_fails_at_once_is_given_up() {
        let start = std::time::Instant::now();
        assert!(gave_up(Some(start), start + Duration::from_secs(2)));
        assert!(!gave_up(Some(start), start + Duration::from_secs(600)), "after a while: a passing failure");
        assert!(!gave_up(None, start));
    }
    use vixeeny_image::{Chroma, ImageFormat};

    #[test]
    fn config_maps_to_encoder_settings() {
        let native = cfg!(feature = "native-codecs");
        // JPEG, by default and when asked; PNG in a build without it.
        let jpeg = if native { ImageFormat::Jpeg } else { ImageFormat::Png };
        let mut config = Config::default();
        assert_eq!(image_output(&config.image.region).0, jpeg);
        config.image.region.format = "jpeg".into();
        config.image.region.jpeg.quality = 70;
        let (format, settings) = image_output(&config.image.region);
        assert_eq!(format, jpeg);
        assert_eq!((settings.jpeg.quality, settings.jpeg.chroma), (70, Chroma::Yuv444));
        config.image.region.format = "bmp".into(); // unknown
        assert_eq!(image_output(&config.image.region).0, ImageFormat::Png);
        config.image.region.format = "avif".into();
        assert_eq!(image_output(&config.image.region).0, ImageFormat::Avif);
        // Every format's own options reach its encoder.
        config.image.region.png.compression = "high".into();
        config.image.region.png.optimize = 9;
        config.image.region.webp.lossless = false;
        config.image.region.avif.speed = 2;
        config.image.region.jxl.quality = 90;
        let settings = image_output(&config.image.region).1;
        assert_eq!(settings.png.compression, vixeeny_image::PngCompression::High);
        assert_eq!(settings.png.oxipng_level, Some(6));
        assert!(!settings.webp.lossless);
        assert_eq!(settings.avif.speed, 2);
        assert!((settings.jxl.distance - 1.0).abs() < 1e-4);
        config.image.region.png.optimize = 0;
        assert_eq!(image_output(&config.image.region).1.png.oxipng_level, None);
    }
}
