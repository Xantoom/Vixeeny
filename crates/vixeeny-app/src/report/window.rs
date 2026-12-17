// SPDX-License-Identifier: GPL-3.0-or-later
//! `--report [crash]`: the window where the user describes the problem and sends the report.

use std::process::Command;
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use vixeeny_common::config::Config;
use vixeeny_common::i18n::{Key, Lang, tr};
pub use vixeeny_overlay::report::About;
use vixeeny_overlay::report::{ReportActions, ReportPanel, SIZE, Written};

use super::Report;
use super::send::{self, Details};
use crate::toast::{self, Failed, Toast};

/// Marks the window so that a second report brings it forward.
const TAG: &str = "Vixeeny.Report";
const REPORT: &str = vixeeny_platform::crash::REPORT_ARGS[0];
/// The argument after it when Vixeeny just crashed.
const CRASH: &str = vixeeny_platform::crash::REPORT_ARGS[1];
/// After [`CRASH`]: the user asked for the window, which opens whatever is in front.
const ASKED: &str = "asked";

/// Opens the window the user asked for, in a process of its own.
pub fn spawn(about: About) -> anyhow::Result<()> {
    let args: &[&str] = match about {
        About::Problem => &[REPORT],
        About::Crash => &[REPORT, CRASH, ASKED],
    };
    let child = Command::new(std::env::current_exe()?).args(args).spawn().context("cannot open the report")?;
    crate::watch_child(child, "report");
    Ok(())
}

/// Offers to send a report after a window of Vixeeny crashed.
pub fn offer_after_crash(lang: Lang) {
    match std::env::current_exe() {
        Ok(exe) => vixeeny_platform::crash::offer_report(exe, lang),
        Err(e) => tracing::error!("cannot offer the report: {e}"),
    }
}

/// The program in front has the whole screen: a window would come over a game or a film.
fn screen_is_taken() -> bool {
    use vixeeny_platform::games::{exclusive_full_screen, is_full_screen};
    exclusive_full_screen()
        || match (vixeeny_platform::foreground_window(), vixeeny_platform::monitors()) {
            (Ok(Some(front)), Ok(monitors)) => !is_desktop(&front) && is_full_screen(&front, &monitors),
            _ => false,
        }
}

/// The desktop covers the screen too.
fn is_desktop(window: &vixeeny_platform::WindowInfo) -> bool {
    let exe = window.exe_path.as_deref().and_then(|exe| exe.rsplit('\\').next());
    exe.is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
}

/// The report, gathered once in the background; whoever needs it first waits for it.
#[derive(Clone)]
struct Pending {
    config: Arc<Config>,
    report: Arc<OnceLock<Option<Report>>>,
}

impl Pending {
    fn start(config: Config) -> Self {
        let pending = Self { config: Arc::new(config), report: Arc::default() };
        let gathering = pending.clone();
        std::thread::spawn(move || {
            gathering.get();
        });
        pending
    }

    fn get(&self) -> Option<&Report> {
        let write = || Report::write(&self.config).inspect_err(|e| tracing::error!("no report: {e:#}")).ok();
        self.report.get_or_init(write).as_ref()
    }

    fn send(&self, about: About, written: Written) -> anyhow::Result<String> {
        let report = self.get().context("no report")?;
        let crashed = about == About::Crash;
        let details = Details {
            os: vixeeny_platform::os_version(),
            message: written.message,
            contact: written.contact,
            signature: crashed.then(|| report.crash.signature.clone()),
        };
        let dump = if crashed { report.dump() } else { None };
        send::send(&details, &report.text, dump.as_deref())
    }
}

pub fn run_child(config: Config, args: &[String]) -> anyhow::Result<()> {
    vixeeny_platform::ensure_dpi_aware();
    let about = if args.first().is_some_and(|a| a == CRASH) { About::Crash } else { About::Problem };
    let lang = crate::lang(&config.general.language);
    let Some(_guard) = vixeeny_platform::single_instance(TAG) else {
        vixeeny_platform::focus_tagged_window(TAG);
        return Ok(());
    };
    let asked = about == About::Problem || args.get(1).is_some_and(|a| a == ASKED);
    if !asked && screen_is_taken() {
        let text = tr(Key::ReportLater, lang).to_owned();
        toast::notify(&config, &Toast::Failed(Failed::Crash, text));
        return Ok(());
    }
    let look = crate::settings::look_of(&config);
    let (place, scale) = crate::centered(SIZE);
    let pending = Pending::start(config);
    let panel = ReportPanel::new(about, lang, place, scale, look, |handle| {
        let view = pending.clone();
        ReportActions {
            view: Box::new(move || {
                let view = view.clone();
                std::thread::spawn(move || {
                    if let Some(report) = view.get()
                        && let Err(e) = vixeeny_platform::open_path(&report.path)
                    {
                        tracing::warn!("{e}");
                    }
                });
            }),
            privacy: Box::new(move || {
                if let Err(e) = vixeeny_platform::open_address(tr(Key::ReportPrivacyPage, lang)) {
                    tracing::warn!("{e}");
                }
            }),
            send: Box::new(move |written| {
                let (pending, handle) = (pending.clone(), handle.clone());
                std::thread::spawn(move || {
                    let code = pending.send(about, written).inspect_err(|e| tracing::warn!("report: {e:#}")).ok();
                    handle.answer(code);
                });
            }),
        }
    })
    .map_err(|e| anyhow::anyhow!("window: {e}"))?;
    if let Err(e) = vixeeny_platform::tag_window(panel.window_id(), TAG) {
        tracing::warn!("report: {e}");
    }
    panel.run().map_err(|e| anyhow::anyhow!("window: {e}"))
}
