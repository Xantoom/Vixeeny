// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings window, a process of its own (`vixeeny-app --settings`) so the recording hotkeys keep working while it
//! is open. Changes are saved as soon as they stop for a moment, and the daemon is asked to reload.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use anyhow::Context;
use vixeeny_common::config::Config;
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_common::ipc::{self, ControlRequest, Endpoint, Hello};
use vixeeny_overlay::settings::{Bell, Line, PanelHandle, SettingsPanel, UpdateStage, UpdateView};
use vixeeny_settings::Section;
use vixeeny_updater::client;
use vixeeny_updater::state::State as UpdateState;

const REPO: &str = "https://github.com/Xantoom/Vixeeny";
/// Marks the settings window so that a second launch can bring it forward.
const SETTINGS_TAG: &str = "Vixeeny.Settings";
/// Quiet time after the last change before it is saved.
const SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// Starts the settings window in its own process (on the updates page with `updates`).
pub fn spawn(updates: bool) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let launch = move || {
        let mut command = std::process::Command::new(&exe);
        command.arg("--settings");
        if updates {
            command.arg("--updates");
        }
        command.spawn()
    };
    let child = launch().context("cannot start the settings window")?;
    let lang = crate::lang(&Config::current().general.language);
    crate::watch_child_with_retry(child, "settings", lang, launch);
    Ok(())
}

/// The settings file as this window last read or wrote it.
struct OnDisk {
    /// The settings the window's own were last made from (read, or saved by it): what its changes are made against.
    shown: Config,
    config: Config,
    /// Its time and size then, to notice another program writing it.
    stamp: Option<(std::time::SystemTime, u64)>,
}

impl OnDisk {
    fn stamp() -> Option<(std::time::SystemTime, u64)> {
        let meta = std::fs::metadata(vixeeny_common::paths::config_file()?).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    fn from_config(config: Config) -> Self {
        Self { stamp: Self::stamp(), shown: config.clone(), config }
    }

    /// Reads the file again if another program wrote it (one that cannot be read is ignored).
    fn refresh(&mut self) {
        let stamp = Self::stamp();
        if stamp == self.stamp {
            return;
        }
        self.stamp = stamp;
        if let Some(config) = Config::read_current() {
            self.config = config;
        }
    }

    /// Saves `ours` over what the file holds now: the changes made elsewhere since the window last took the settings
    /// stay, unless `ours` changed the same settings.
    fn write(&mut self, ours: &Config) {
        self.refresh();
        let merged = vixeeny_common::config::merge(&self.shown, ours, &self.config);
        if save(&merged) {
            self.config = merged;
            self.shown = ours.clone();
            self.stamp = Self::stamp();
        }
    }
}

/// Writes the settings, then tells the daemon to reload them (off the UI thread). `false`: not written (a failure card
/// says so).
pub fn save(config: &Config) -> bool {
    let Some(path) = vixeeny_common::paths::config_file() else {
        tracing::error!("no settings folder: the change is not saved");
        return false;
    };
    if let Err(e) = config.save(&path) {
        tracing::error!("cannot save the settings: {e}");
        let text = crate::toast::failure_text(&e.into(), crate::lang(&config.general.language));
        crate::toast::notify(config, &crate::toast::Toast::Failed(crate::toast::Failed::Settings, text));
        return false;
    }
    // The replay's folder exists from the moment the replay is on, not before.
    if config.replay.enabled {
        vixeeny_common::paths::ready_dir(&config.paths.replays, vixeeny_common::paths::DEFAULT_REPLAYS);
    }
    notify_daemon_reload();
    true
}

/// Single worker telling the daemon to reload settings: avoids spawning an OS thread per save.
static RELOAD_WORKER: std::sync::OnceLock<std::sync::mpsc::Sender<Option<std::sync::mpsc::Sender<()>>>> =
    std::sync::OnceLock::new();

fn reload_worker() -> &'static std::sync::mpsc::Sender<Option<std::sync::mpsc::Sender<()>>> {
    RELOAD_WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Option<std::sync::mpsc::Sender<()>>>();
        let _ = std::thread::Builder::new().name("settings-reload".into()).spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut flush = first;
                let mut need_reload = flush.is_none();
                while let Ok(next) = rx.try_recv() {
                    match next {
                        None => need_reload = true,
                        Some(done) => {
                            if let Some(prev) = flush.replace(done) {
                                let _ = prev.send(());
                            }
                        }
                    }
                }
                if need_reload {
                    let result = Endpoint::current_user().connect().and_then(|mut stream| {
                        ipc::write_msg(&mut stream, &Hello::Control(ControlRequest::ReloadConfig))
                            .map_err(std::io::Error::other)?;
                        ipc::read_msg::<_, ipc::ControlReply>(&mut stream).map(|_| ()).map_err(std::io::Error::other)
                    });
                    if let Err(e) = result {
                        tracing::debug!("the daemon was not told about the new settings: {e}");
                    }
                }
                if let Some(done) = flush {
                    let _ = done.send(());
                }
            }
        });
        tx
    })
}

fn notify_daemon_reload() {
    let _ = reload_worker().send(None);
}

/// Waits until the daemon has been told about the last save (before the process ends).
pub fn finish_saving() {
    let Some(tx) = RELOAD_WORKER.get() else {
        return;
    };
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    if tx.send(Some(done_tx)).is_ok() {
        let _ = done_rx.recv();
    }
}

fn update_state() -> UpdateState {
    vixeeny_updater::state::file().map(|p| UpdateState::load(&p)).unwrap_or_default()
}

/// Release notes for the update tab: what changes in the version offered when it has notes, else what changed in the
/// running version (so the tab never goes blank while checking, downloading or restarting).
fn update_notes(state: &UpdateState, current: &str, lang: Lang) -> (String, Vec<vixeeny_overlay::controls::NoteLine>) {
    let offered = state.newer_than(current).filter(|r| !r.notes.is_empty());
    match offered {
        Some(release) => (
            tr(Key::UpdateNotesOf, lang).replace("{version}", &release.version),
            crate::whats_new::overlay_notes(release.notes_in(lang)),
        ),
        None => vixeeny_updater::changelog::running(lang)
            .or_else(|| state.notes_of(current, lang))
            .map_or_else(Default::default, |notes| {
                (tr(Key::UpdateNotes, lang).to_owned(), crate::whats_new::overlay_notes(notes))
            }),
    }
}

/// What the update card says, from what the last check and download left.
fn update_view(lang: Lang) -> UpdateView {
    let state = update_state();
    let current = env!("CARGO_PKG_VERSION");
    let (notes_title, notes) = update_notes(&state, current, lang);
    let view = update_card(&state, current, lang);
    UpdateView { notes_title, notes, ..view }
}

/// The card of [`update_view`], without the list of changes.
fn update_card(state: &UpdateState, current: &str, lang: Lang) -> UpdateView {
    if let Some(version) = client::ready() {
        return UpdateView {
            stage: UpdateStage::Ready,
            title: tr(Key::UpdateReady, lang).replace("{version}", &version),
            detail: tr(Key::UpdateReadyHint, lang).into(),
            progress: 1.0,
            action: tr(Key::UpdateRestart, lang).into(),
            ..UpdateView::default()
        };
    }
    // An error only matters while its version is still the one offered (a newer release, or a newer Vixeeny installed
    // since, by hand for instance, forgets it).
    if let Some(error) = state.error_for(current) {
        return UpdateView {
            stage: UpdateStage::Failed,
            title: tr(Key::UpdateFailedShort, lang).into(),
            detail: error.to_owned(),
            progress: 0.0,
            action: tr(Key::UiRetry, lang).into(),
            ..UpdateView::default()
        };
    }
    match state.newer_than(current) {
        Some(release) => UpdateView {
            stage: UpdateStage::Available,
            title: tr(Key::UpdateFound, lang).replace("{version}", &release.version),
            detail: tr(Key::UpdateInstalled, lang).replace("{version}", current),
            progress: 0.0,
            action: tr(Key::UpdateNow, lang).into(),
            ..UpdateView::default()
        },
        None => UpdateView {
            stage: UpdateStage::Idle,
            title: tr(Key::UpdateUpToDate, lang).replace("{version}", current),
            detail: if state.checked_at == 0 {
                tr(Key::UpdateNever, lang).into()
            } else {
                tr(Key::UpdateChecked, lang).replace("{when}", &moment(state.checked_at, lang))
            },
            progress: 0.0,
            action: tr(Key::SetCheckNow, lang).into(),
            ..UpdateView::default()
        },
    }
}

/// A moment as the user reads it, in local time: `11/10/2026 à 14:32`, `2026-10-11, 14:32`.
fn moment(unix: u64, lang: Lang) -> String {
    let offset = i64::from(vixeeny_platform::utc_offset_minutes()) * 60;
    let t = vixeeny_common::time::LocalTime::from_unix_utc(unix.saturating_add_signed(offset), 0);
    match lang {
        Lang::Fr => format!("{:02}/{:02}/{} à {:02}:{:02}", t.day, t.month, t.year, t.hour, t.minute),
        _ => format!("{}, {:02}:{:02}", t.date(), t.hour, t.minute),
    }
}

fn check_for_update(handle: PanelHandle, lang: Lang) {
    use std::sync::atomic::{AtomicBool, Ordering};
    // One check at a time: a second click while one runs waits for its answer.
    static CHECKING: AtomicBool = AtomicBool::new(false);
    if CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let (notes_title, notes) = update_notes(&update_state(), env!("CARGO_PKG_VERSION"), lang);
    handle.set_update(UpdateView {
        stage: UpdateStage::Checking,
        title: tr(Key::UpdateChecking, lang).into(),
        detail: tr(Key::UpdateInstalled, lang).replace("{version}", env!("CARGO_PKG_VERSION")),
        notes_title: notes_title.clone(),
        notes: notes.clone(),
        ..UpdateView::default()
    });
    std::thread::spawn(move || {
        let checked = client::check();
        CHECKING.store(false, Ordering::Release);
        match checked {
            Ok(_) => handle.set_update(update_view(lang)),
            Err(e) => {
                tracing::warn!("update check: {e:#}");
                handle.set_update(UpdateView {
                    stage: UpdateStage::Failed,
                    title: tr(Key::UpdateCheckFailedShort, lang).into(),
                    detail: tr(Key::UpdateCheckFailed, lang).into(),
                    progress: 0.0,
                    action: tr(Key::UiRetry, lang).into(),
                    notes_title,
                    notes,
                });
            }
        }
    });
}

/// Where this Vixeeny is with the administrator's rights.
fn admin_state() -> vixeeny_settings::Admin {
    use vixeeny_platform::elevation::{self, Rights};
    use vixeeny_settings::Admin;
    let Ok(exe) = std::env::current_exe() else {
        return Admin::Hidden;
    };
    if vixeeny_common::paths::portable_dir().is_some() {
        return Admin::Hidden;
    }
    let protected = exe.parent().is_some_and(elevation::protected_install);
    match elevation::rights() {
        Rights::Standard => Admin::Hidden,
        Rights::Elevated if protected && elevation::task_starts(&exe.with_file_name("Vixeeny.exe")) => Admin::Granted,
        Rights::Elevated | Rights::Limited => Admin::Missing { moves: !protected },
    }
}

/// The button of the administrator's rights. In Program Files, a Vixeeny program with them (Windows asks) gives them
/// and starts Vixeeny again; in the user's folders, the installer, downloaded, puts Vixeeny in Program Files and gives
/// them. This window closes once either runs.
fn grant_admin(handle: &PanelHandle, lang: Lang) {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let handle = handle.clone();
    std::thread::spawn(move || {
        let result = start_granting(&handle, lang);
        BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
        match result {
            Ok(true) => handle.close(),
            // The user said no to Windows.
            Ok(false) => handle.set_extra(Section::General, String::new()),
            Err(e) => {
                tracing::error!("administrator's rights: {e:#}");
                handle.set_extra(Section::General, format!("{e:#}"));
            }
        }
    });
}

/// `Ok(false)`: the user said no to Windows' question.
fn start_granting(handle: &PanelHandle, lang: Lang) -> anyhow::Result<bool> {
    use vixeeny_platform::elevation::{self, ElevateError};
    let exe = std::env::current_exe()?;
    let started = if exe.parent().is_some_and(elevation::protected_install) {
        elevation::run_as_admin(&exe, &format!("--admin grant {}", std::process::id()))
    } else {
        let mut shown = u64::MAX;
        let setup = client::download_setup(&mut |done, total| {
            let percent = (done * 100).checked_div(total).unwrap_or(0);
            if percent != shown {
                shown = percent;
                handle.set_extra(
                    Section::General,
                    tr(Key::SetAdminDownloading, lang).replace("{percent}", &percent.to_string()),
                );
            }
        })?;
        handle.set_extra(Section::General, String::new());
        // For all users, without its pages: it moves Vixeeny and starts it again.
        elevation::run_as_admin(&setup.path, "/ALLUSERS /SILENT /SUPPRESSMSGBOXES /NORESTART /NOCANCEL")
    };
    match started {
        Ok(()) => Ok(true),
        Err(ElevateError::Cancelled) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// Downloads with the progress on the card; the card then offers to restart.
fn download_update(handle: PanelHandle, lang: Lang) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DOWNLOADING: AtomicBool = AtomicBool::new(false);
    if DOWNLOADING.swap(true, Ordering::AcqRel) {
        return;
    }
    let state = update_state();
    let current = env!("CARGO_PKG_VERSION");
    let release = state.newer_than(current);
    let version = release.map(|r| r.version.clone()).unwrap_or_default();
    let initial_detail = release
        .and_then(|r| r.files("windows-x64"))
        .filter(|f| f.archive.size > 0)
        .map(|f| format!("{} / {}", megabytes(0), megabytes(f.archive.size)))
        .unwrap_or_default();
    let (notes_title, notes) = update_notes(&state, current, lang);
    let title = tr(Key::UpdateDownloading, lang).replace("{version}", &version);
    handle.set_update(UpdateView {
        stage: UpdateStage::Downloading,
        title: title.clone(),
        detail: initial_detail,
        notes_title: notes_title.clone(),
        notes: notes.clone(),
        ..UpdateView::default()
    });
    std::thread::spawn(move || {
        let mut shown = u64::MAX;
        let result = client::download(&mut |done, total| {
            let percent = done * 100 / total.max(1);
            if percent != shown {
                shown = percent;
                handle.set_update(UpdateView {
                    stage: UpdateStage::Downloading,
                    title: title.clone(),
                    detail: format!("{} / {}", megabytes(done), megabytes(total)),
                    progress: done as f32 / total.max(1) as f32,
                    action: String::new(),
                    notes_title: notes_title.clone(),
                    notes: notes.clone(),
                });
            }
        });
        DOWNLOADING.store(false, Ordering::Release);
        if let Err(e) = &result {
            tracing::error!("update download: {e:#}");
            if let Some(path) = vixeeny_updater::state::file() {
                let _ = UpdateState::update(&path, |state| state.fail(format!("{e:#}")));
            }
        }
        handle.set_update(update_view(lang));
    });
}

/// Installs in a process of its own and closes this window: the new version opens it again.
fn restart_for_update(handle: &PanelHandle, lang: Lang) {
    let (notes_title, notes) = update_notes(&update_state(), env!("CARGO_PKG_VERSION"), lang);
    handle.set_update(UpdateView {
        stage: UpdateStage::Restarting,
        title: tr(Key::UpdateInstalling, lang).into(),
        progress: 1.0,
        notes_title,
        notes,
        ..UpdateView::default()
    });
    match crate::update::spawn_install() {
        Ok(()) => handle.close(),
        Err(e) => {
            tracing::error!("cannot start the installation: {e:#}");
            handle.set_update(update_view(lang));
        }
    }
}

/// Renders the real overlays with sample state, without starting a capture or a recording.
fn preview_overlay(config: Config, widget: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SIDE: AtomicBool = AtomicBool::new(false);
    static WIDGET: AtomicBool = AtomicBool::new(false);
    let showing = if widget { &WIDGET } else { &SIDE };
    if showing.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let result =
            if widget { preview_widget(&config) } else { crate::side::run(&config, false, false, false).map(|_| ()) };
        if let Err(e) = result {
            tracing::warn!("overlay preview: {e:#}");
        }
        showing.store(false, Ordering::SeqCst);
    });
}

fn preview_widget(config: &Config) -> anyhow::Result<()> {
    use crate::widget_math::FromWidget;
    use std::time::{Duration, Instant};
    let monitors = vixeeny_platform::monitor_layout()?;
    let (x, y) = vixeeny_platform::cursor_position()?;
    let monitor = vixeeny_platform::monitor_at(&monitors, x, y).or_else(|| monitors.first()).context("no monitor")?;
    let mut settings = config.recording_widget.clone();
    // Show the sample even in the visibility mode that only shows alerts.
    settings.display = "always".into();
    let (send, receive) = std::sync::mpsc::channel();
    let mut sample = crate::widget::Widget::spawn(&settings, monitor, move |press| {
        let _ = send.send(press);
    })?;
    let start = Instant::now();
    let mut paused = false;
    let mut elapsed = Duration::from_secs(12);
    let mut last = start;
    while start.elapsed() < Duration::from_secs(8) {
        if !paused {
            elapsed += last.elapsed();
        }
        last = Instant::now();
        sample.state(paused, elapsed);
        match receive.recv_timeout(Duration::from_millis(100)) {
            Ok(FromWidget::Stop) => break,
            Ok(FromWidget::TogglePause) => paused = !paused,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    Ok(())
}

fn about_lines(lang: Lang) -> Vec<Line> {
    vec![Line { text: tr(Key::AboutLicense, lang).into(), detail: REPO.into() }]
}

/// `--settings [--updates]`: the window, until it is closed.
pub fn run_child(config: Config, args: &[String]) -> anyhow::Result<()> {
    // `--about` came from versions before 0.9.11.
    let open_updates = args.iter().any(|a| a == "--updates" || a == "--about");
    vixeeny_platform::ensure_dpi_aware();
    let lang = crate::lang(&config.general.language);
    // One window per session: a second launch brings the first one forward.
    let Some(_guard) = vixeeny_platform::single_instance("Vixeeny.Settings") else {
        vixeeny_platform::focus_tagged_window(SETTINGS_TAG);
        return Ok(());
    };
    let look = look_of(&config);
    let panel = Rc::new(
        SettingsPanel::new(config.clone(), vixeeny_platform::user_locale(), env!("CARGO_PKG_VERSION"), look)
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    );
    panel.set_audio_source(audio_devices);
    panel.set_machine_source(vixeeny_platform::machine::machine);
    panel.set_display(vixeeny_settings::Display {
        hdr: vixeeny_platform::hdr_active(),
        max_refresh: vixeeny_platform::max_refresh_hz(),
    });
    panel.set_print_screen_kept(vixeeny_platform::print_screen_opens_snipping_tool());
    panel.on_recording(pause_hotkeys);
    start_probe_watch(&panel);
    let handle = panel.handle();
    // Query Task Scheduler COM off the UI thread so the settings window opens immediately.
    {
        let admin_handle = handle.clone();
        std::thread::spawn(move || {
            admin_handle.set_admin(admin_state());
        });
    }
    panel.on_meter(meter(handle.clone()));
    // The shortcuts the daemon could not register (it registers them again after each change). Windows tells when the
    // settings file or the taken shortcuts change.
    let (config_changed, taken_changed, update_changed) = (Bell::new(), Bell::new(), Bell::new());
    // Closed with the window: what listens to them holds the window's state, which goes then.
    let bells = vec![config_changed.clone(), taken_changed.clone(), update_changed.clone()];
    let update_file = vixeeny_updater::state::file();
    let mut update_watched = false;
    if let (Some(config_dir), Some(taken)) =
        (vixeeny_common::paths::config_dir(), vixeeny_common::paths::hotkeys_taken_file())
        && let Some(taken_dir) = taken.parent()
    {
        let same_update_dir = update_file.as_ref().and_then(|p| p.parent()) == Some(config_dir.as_path());
        update_watched = same_update_dir;
        let config_bell = config_changed.clone();
        let taken_bell = taken_changed.clone();
        let update_bell = update_changed.clone();
        let watched = vixeeny_platform::on_dir_change(&[config_dir, taken_dir.to_path_buf()], move |i| {
            if i == 0 {
                config_bell.ring();
                if same_update_dir {
                    update_bell.ring();
                }
            } else {
                taken_bell.ring();
            }
        });
        if !watched {
            tracing::warn!("settings: cannot watch the settings folders");
        }
    }
    panel.watch_taken_shortcuts(
        || {
            vixeeny_common::paths::hotkeys_taken_file()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        },
        &taken_changed,
    );

    // Saved once the changes stop for a moment: a slider sends one per step, and each save makes the daemon reload.
    // Closing the window saves what is left.
    let unsaved = Rc::new(RefCell::new(None::<Config>));
    let pending = Rc::clone(&unsaved);
    // Others may write the file too: the window shows what they wrote and keeps it when it saves.
    let file = Rc::new(RefCell::new(OnDisk::from_config(config)));
    panel.watch_config(
        {
            let (file, pending) = (Rc::clone(&file), Rc::clone(&unsaved));
            move |shown| {
                if pending.borrow().is_some() {
                    return None; // the save to come merges them
                }
                let mut file = file.borrow_mut();
                file.refresh();
                if file.config == *shown {
                    return None;
                }
                file.shown = file.config.clone();
                Some(file.config.clone())
            }
        },
        &config_changed,
    );
    let writer = Rc::clone(&file);
    let shown_theme = RefCell::new(panel.config().general.theme);
    let panel_ref = Rc::clone(&panel);
    panel.on_change(move |config| {
        *pending.borrow_mut() = Some(config.clone());
        let (pending, writer) = (Rc::clone(&pending), Rc::clone(&writer));
        panel_ref.schedule_save(SAVE_DELAY.as_millis() as u32, move || {
            if let Some(config) = pending.borrow_mut().take() {
                writer.borrow_mut().write(&config);
            }
        });
        if *shown_theme.borrow() != config.general.theme {
            *shown_theme.borrow_mut() = config.general.theme.clone();
            panel_ref.apply_look(look_of(config));
        }
    });
    let browse_lang = Rc::clone(&file);
    panel.on_browse(move |current| {
        let old_dir = vixeeny_common::paths::expand_user_dir(current);
        let initial = old_dir.as_deref().and_then(|dir| dir.ancestors().find(|a| a.is_dir()));
        let picked = vixeeny_platform::dialog::pick_folder(initial)?;
        if let Some(old) = old_dir
            && old.is_dir()
            && !vixeeny_common::paths::is_protected_user_root(&old)
            && old.to_string_lossy().to_ascii_lowercase() != picked.to_string_lossy().to_ascii_lowercase()
        {
            if vixeeny_common::paths::folder_has_entries(&old) {
                let lang = crate::lang(&browse_lang.borrow().config.general.language);
                let title = tr(Key::FolderMoveTitle, lang);
                let body = tr(Key::FolderMoveBody, lang)
                    .replace("{from}", &old.display().to_string())
                    .replace("{to}", &picked.display().to_string());
                if vixeeny_platform::dialog::confirm(title, &body)
                    && let Err(e) = vixeeny_common::paths::move_folder_contents(&old, &picked)
                {
                    tracing::warn!("moving folder contents {} -> {}: {e}", old.display(), picked.display());
                    let msg = tr(Key::FolderMoveFailed, lang)
                        .replace("{from}", &old.display().to_string())
                        .replace("{error}", &e.to_string());
                    vixeeny_platform::dialog::warn(title, &msg);
                }
            } else {
                vixeeny_common::paths::remove_if_empty(&old);
            }
        }
        Some(picked.display().to_string())
    });

    {
        let handle = handle.clone();
        let panel_ref = Rc::clone(&panel);
        panel.on_section(move |section| {
            let lang = crate::lang(&panel_ref.config().general.language);
            match section {
                Section::About => {
                    handle.set_lines(about_lines(lang));
                }
                Section::Updates => {
                    let checked = update_state().checked_at;
                    let due = UpdateState { checked_at: checked, ..UpdateState::default() }.due(now());
                    if due && client::ready().is_none() {
                        check_for_update(handle.clone(), lang);
                    } else {
                        handle.set_update(update_view(lang));
                    }
                }
                _ => {}
            }
        });
    }
    {
        let handle = handle;
        let pending = Rc::clone(&unsaved);
        let panel_ref = Rc::clone(&panel);
        panel.on_page_action(move |section, action, value| {
            let live = panel_ref.config();
            let lang = crate::lang(&live.general.language);
            match (section, action) {
                // The card's button: after a failed update, it tries that update again; otherwise it checks.
                (Section::Updates, "update-check") if update_state().error_for(env!("CARGO_PKG_VERSION")).is_none() => {
                    check_for_update(handle.clone(), lang);
                }
                (Section::Updates, "update-check" | "update-download") => {
                    // A failed attempt is forgotten when the user tries again.
                    if let Some(path) = vixeeny_updater::state::file() {
                        let _ = UpdateState::update(&path, UpdateState::clear_error);
                    }
                    download_update(handle.clone(), lang);
                }
                (Section::Updates, "update-restart") => restart_for_update(&handle, lang),
                (Section::General, "admin") => grant_admin(&handle, lang),
                (Section::Overlay, "preview_side" | "preview_widget") => {
                    let config = pending.borrow().clone().unwrap_or_else(Config::current);
                    preview_overlay(config, action == "preview_widget");
                }
                (Section::Notifications, id)
                    if let Some(kind) =
                        id.strip_prefix("preview_notify_").and_then(crate::toast::Sample::from_name) =>
                {
                    crate::toast::notify_sample(kind);
                }
                (Section::About, "github") => {
                    let _ = vixeeny_platform::open_path(REPO);
                }
                (Section::About, "report") => {
                    let handle = handle.clone();
                    // The hardware probe may need a few seconds the first time.
                    std::thread::spawn(move || {
                        let message = match crate::report::create(&live) {
                            Ok(_) => tr(Key::AboutReportReady, lang).to_owned(),
                            Err(e) => format!("{e:#}"),
                        };
                        handle.set_extra(Section::About, message);
                    });
                }
                // Shipped beside the programs.
                (Section::About, "licenses") => {
                    let file = std::env::current_exe()
                        .ok()
                        .and_then(|exe| Some(exe.parent()?.join("THIRD-PARTY-LICENSES.txt")));
                    if let Some(file) = file.filter(|f| f.exists())
                        && let Err(e) = vixeeny_platform::open_path(&file.display().to_string())
                    {
                        tracing::error!("{e}");
                    }
                }
                (Section::About, "logs") => {
                    if let Some(dir) = vixeeny_common::paths::log_dir() {
                        let _ = vixeeny_platform::open_path(&dir.display().to_string());
                    }
                }
                (_, "open-folder") => {
                    if let Some(dir) = vixeeny_common::paths::expand_user_dir(value) {
                        let _ = std::fs::create_dir_all(&dir);
                        if let Err(e) = vixeeny_platform::open_path(&dir.display().to_string()) {
                            tracing::error!("{e}");
                        }
                    }
                }
                _ => {}
            }
        });
    }

    // Keep the navigation badge current when the background updater writes its state.
    panel.set_update(&update_view(lang));
    let mut _update_mailbox = None;
    if let Some(path) = update_file {
        if !update_watched && let Some(dir) = path.parent() {
            let bell = update_changed.clone();
            if !vixeeny_platform::on_dir_change(&[dir.to_path_buf()], move |_| bell.ring()) {
                tracing::warn!("settings: cannot watch the update state");
            }
        }
        let stamp = move || std::fs::metadata(&path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        let mut last = stamp();
        let update_handle = panel.handle();
        let panel_ref = Rc::clone(&panel);
        _update_mailbox = update_changed.on_ring(move || {
            let now = stamp();
            if now == last {
                return;
            }
            last = now;
            if update_handle.is_update_busy() {
                return;
            }
            let lang = crate::lang(&panel_ref.config().general.language);
            update_handle.set_update(update_view(lang));
        });
    }
    panel.select_section(if open_updates { Section::Updates } else { Section::General });
    // Live Windows theme and accent colour changes update the window immediately.
    {
        let colour_handle = panel.handle();
        let panel_ref = Rc::clone(&panel);
        vixeeny_platform::on_colour_change(
            panel.window_id(),
            Box::new(move || {
                colour_handle.set_look(look_of(&panel_ref.config()));
            }),
        );
    }
    // A second launch finds the window by this mark and brings it forward.
    if let Err(e) = vixeeny_platform::tag_window(panel.window_id(), SETTINGS_TAG) {
        tracing::warn!("{e}");
    }
    let result = panel.run().map_err(|e| anyhow::anyhow!("{e}"));
    for bell in &bells {
        bell.close();
    }
    resume_hotkeys();
    panel.flush();
    if let Some(config) = unsaved.borrow_mut().take() {
        file.borrow_mut().write(&config);
    }
    // Also after a save of the timer: the daemon must have been told before the process ends.
    finish_saving();
    result
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Light or dark by the setting (or the system), with the accent colour of the system.
pub fn look_of(config: &Config) -> vixeeny_overlay::Look {
    let animate = vixeeny_platform::animations_enabled();
    vixeeny_overlay::Look::new(crate::dark(config), vixeeny_platform::system_accent(), animate)
}

/// The programs, microphones and outputs the audio page offers.
fn audio_devices() -> vixeeny_settings::AudioDevices {
    use vixeeny_settings::{AudioDevices, AudioEntry};
    let devices = |list: Vec<vixeeny_audio::DeviceInfo>| {
        list.into_iter().map(|d| AudioEntry { id: d.id, name: d.name, icon: None }).collect()
    };
    let (programs, games) = programs(vixeeny_audio::list_applications());
    AudioDevices {
        outputs: devices(vixeeny_audio::list_outputs()),
        inputs: devices(vixeeny_audio::list_microphones()),
        programs,
        games,
    }
}

/// Windows' own programs that have windows but nothing to record.
const SHELL_PROGRAMS: &[&str] = &[
    "applicationframehost.exe",
    "explorer.exe",
    "lockapp.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "systemsettings.exe",
    "textinputhost.exe",
];

/// The programs that can be recorded, once each (a browser has many processes): those with an audio session, and those
/// with a window (a browser closes its audio process while silent). Named as their executable describes itself
/// ("Spotify" rather than "Spotify.exe"), with their icon; those playing first, then by name. With them, those that
/// look like games (executable names, lower case).
fn programs(apps: Vec<vixeeny_audio::AppInfo>) -> (Vec<vixeeny_settings::AudioEntry>, Vec<String>) {
    use vixeeny_platform::games;
    let signals = games::GameSignals::read();
    let mut found = Vec::new();
    let windowed = vixeeny_platform::top_level_windows().unwrap_or_default().into_iter().filter_map(|w| {
        let path = w.exe_path?;
        let exe = path.rsplit(['\\', '/']).next()?.to_owned();
        Some(vixeeny_audio::AppInfo { pid: w.pid, exe, active: false })
    });
    let mut seen = std::collections::HashSet::new();
    let mut entries: Vec<(bool, vixeeny_settings::AudioEntry)> = apps
        .into_iter()
        .chain(windowed)
        .filter(|a| {
            let exe = a.exe.to_ascii_lowercase();
            !exe.is_empty() && !exe.starts_with("vixeeny") && !SHELL_PROGRAMS.contains(&exe.as_str())
        })
        .filter(|a| seen.insert(a.exe.to_ascii_lowercase()))
        .map(|a| {
            let path = vixeeny_platform::process_path(a.pid);
            let exe = a.exe.to_ascii_lowercase();
            if !games::is_launcher(&exe) && path.as_deref().is_some_and(|p| signals.installed_game(p)) {
                found.push(exe);
            }
            let meta = path.as_deref().map(vixeeny_platform::exe_metadata).unwrap_or_default();
            let name = meta
                .file_description
                .or(meta.product_name)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| a.exe.trim_end_matches(".exe").to_owned());
            // Drawn at 22 px: 48 stays sharp up to 200 %.
            let icon = path
                .as_deref()
                .and_then(|p| vixeeny_platform::exe_icon(p, 48))
                .map(|(width, height, rgba)| vixeeny_settings::Icon { width, height, rgba: rgba.into() });
            let entry = vixeeny_settings::AudioEntry { id: a.exe, name: name.trim().to_owned(), icon };
            (a.active, entry)
        })
        .collect();
    entries
        .sort_by(|(a_on, a), (b_on, b)| b_on.cmp(a_on).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    (entries.into_iter().map(|(_, e)| e).collect(), found)
}

/// Measures the microphone the audio page shows the level of: a capture of it while the page is on screen, its loudest
/// sample every 50 ms sent to the window when the bar would move (the window is drawn again for each level it is
/// given).
fn meter(handle: PanelHandle) -> impl Fn(Option<String>) {
    use vixeeny_audio::{AudioChunk, AudioSink, AudioSource, SourceEvent, SourceSpec, WasapiSource};
    /// Steps of the bar, one per decibel: a level that stays on the same step is not sent.
    const STEPS: f32 = 60.0;
    struct Level {
        handle: PanelHandle,
        peak: f32,
        sent: std::time::Instant,
        shown: f32,
    }
    impl AudioSink for Level {
        fn on_audio(&mut self, chunk: AudioChunk) {
            let peak = chunk.samples.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            self.peak = self.peak.max(peak);
            if self.sent.elapsed() >= std::time::Duration::from_millis(50) {
                // -60 dB to 0 dB across the bar: what the ear hears as even steps.
                let db = 20.0 * self.peak.max(1e-6).log10();
                let level = (((db + 60.0) / 60.0).clamp(0.0, 1.0) * STEPS).round() / STEPS;
                if level != self.shown {
                    self.shown = level;
                    self.handle.set_mic_level(level);
                }
                self.peak = 0.0;
                self.sent = std::time::Instant::now();
            }
        }
        fn on_event(&mut self, _: SourceEvent) {
            self.shown = 0.0;
            self.handle.set_mic_level(0.0);
        }
    }
    let running: std::cell::RefCell<Option<WasapiSource>> = std::cell::RefCell::default();
    move |spec| {
        if let Some(mut old) = running.borrow_mut().take() {
            let _ = old.stop();
        }
        let Some(spec) = spec.as_deref().and_then(SourceSpec::parse) else {
            return;
        };
        let mut source = WasapiSource::new(spec.kind);
        let sink = Level { handle: handle.clone(), peak: 0.0, sent: std::time::Instant::now(), shown: 0.0 };
        match source.start(Box::new(sink)) {
            Ok(()) => *running.borrow_mut() = Some(source),
            Err(e) => tracing::warn!("cannot measure the microphone: {e}"),
        }
    }
}

/// The thread telling the daemon to release or give back its shortcuts, one request after the other: they arrive in the
/// order they were made.
static PAUSES: Mutex<Option<(std::sync::mpsc::Sender<bool>, std::thread::JoinHandle<()>)>> = Mutex::new(None);
/// The daemon's shortcuts were last asked to be released.
static PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Releases (or gives back) the global shortcuts of the daemon while a shortcut is recorded.
fn pause_hotkeys(paused: bool) {
    PAUSED.store(paused, std::sync::atomic::Ordering::Relaxed);
    let mut pauses = PAUSES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (tx, _) = pauses.get_or_insert_with(|| {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let thread = std::thread::spawn(move || {
            for paused in rx {
                let told = Endpoint::current_user().connect().and_then(|mut stream| {
                    ipc::write_msg(&mut stream, &Hello::Control(ControlRequest::PauseHotkeys(paused)))
                        .map_err(std::io::Error::other)?;
                    ipc::read_msg::<_, ipc::ControlReply>(&mut stream).map(|_| ()).map_err(std::io::Error::other)
                });
                if let Err(e) = told {
                    tracing::debug!("the daemon was not told about the shortcuts: {e}");
                }
            }
        });
        (tx, thread)
    });
    let _ = tx.send(paused);
}

/// Gives the daemon its shortcuts back if the window closes while one is recorded, and waits until it is told (before
/// the process ends).
fn resume_hotkeys() {
    if PAUSED.load(std::sync::atomic::Ordering::Relaxed) {
        pause_hotkeys(false);
    }
    let pauses = PAUSES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some((tx, thread)) = pauses {
        drop(tx);
        let _ = thread.join();
    }
}

/// The hardware probe for the video page: the cache if it exists, else a background run whose answer the page picks up
/// when it is there.
fn start_probe_watch(panel: &SettingsPanel) {
    match crate::probe::cached() {
        Some(cached) => panel.set_probe(Some(cached), false),
        None => panel.watch_probe(|| crate::probe::current(false).ok()),
    }
}
