// SPDX-License-Identifier: GPL-3.0-or-later
//! The side overlay, `overlay_toggle`: opens the strip on the edge of the monitor under the mouse, waits for a pick,
//! and gives it back as an action to run.

use std::sync::Mutex;

use anyhow::Context;
use vixeeny_common::config::Config;
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_common::ipc::ActionId;
use vixeeny_overlay::side::{Choice, Edge, SidePanel, SideState, SideTexts, entries, panel_geometry};

/// What the user did in the overlay.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The action to run now.
    pub action: Option<ActionId>,
    /// The strip was pinned: it comes back once the action is done.
    pub pinned: bool,
}

/// The action behind a pick.
pub const fn action_of(choice: Choice) -> ActionId {
    match choice {
        Choice::Region => ActionId::CaptureRegion,
        Choice::Window => ActionId::CaptureWindow,
        Choice::Screen => ActionId::CaptureFullscreen,
        Choice::AllMonitors => ActionId::CaptureAllMonitors,
        Choice::Scrolling => ActionId::CaptureScrolling,
        Choice::RecordToggle => ActionId::RecordToggle,
        Choice::ReplayToggle => ActionId::ReplayToggle,
        Choice::ReplaySave => ActionId::ReplaySave,
        Choice::Settings => ActionId::OpenSettings,
    }
}

fn texts(config: &Config, lang: Lang) -> SideTexts {
    // The first shortcut of each action, as the settings write it.
    let shortcuts = Choice::ALL
        .into_iter()
        .filter_map(|choice| {
            let (_, keys) = config.hotkeys.bindings().into_iter().find(|(action, _)| *action == action_of(choice))?;
            let first = keys.first().filter(|k| !k.is_empty())?;
            Some((choice, vixeeny_overlay::settings::shortcut_label(first, lang)))
        })
        .collect();
    SideTexts {
        region: tr(Key::OvlRegion, lang).into(),
        window: tr(Key::OvlWindow, lang).into(),
        screen: tr(Key::OvlScreen, lang).into(),
        all_monitors: tr(Key::OvlAllMonitors, lang).into(),
        scrolling: tr(Key::OvlScrolling, lang).into(),
        record: tr(Key::OvlRecord, lang).into(),
        stop_recording: tr(Key::OvlStopRecording, lang).into(),
        replay_start: tr(Key::OvlReplayStart, lang).into(),
        replay_stop: tr(Key::OvlReplayStop, lang).into(),
        replay_save: tr(Key::OvlReplaySave, lang).into(),
        settings: tr(Key::OvlSettings, lang).into(),
        shortcuts,
    }
}

/// Closes the strip on screen, if any, as a click elsewhere would.
type Dismiss = Box<dyn Fn() + Send>;

/// Set while the strip is on screen.
static OPEN: Mutex<Option<Dismiss>> = Mutex::new(None);

/// The overlay's shortcut pressed again while the strip is on screen: it goes away as a click elsewhere would, rather
/// than waiting to open once more. False when no strip is open.
pub fn dismiss_open() -> bool {
    let open = OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    open.as_ref().map(|dismiss| dismiss()).is_some()
}

/// Shows the overlay until the user picks, dismisses it, or clicks elsewhere.
pub fn run(config: &Config, recording: bool, replay: bool, pinned: bool) -> anyhow::Result<Outcome> {
    show(config, recording, replay, pinned, false)
}

pub fn preview(config: &Config) -> anyhow::Result<()> {
    show(config, false, false, false, true).map(|_| ())
}

fn show(config: &Config, recording: bool, replay: bool, pinned: bool, preview: bool) -> anyhow::Result<Outcome> {
    vixeeny_platform::ensure_dpi_aware();
    let monitors = vixeeny_platform::monitor_layout()?;
    let (x, y) = vixeeny_platform::cursor_position()?;
    let monitor =
        vixeeny_platform::monitor_at(&monitors, x, y).or_else(|| monitors.first()).context("no monitor")?.clone();

    let lang = crate::lang(&config.general.language);
    let state = SideState {
        recording,
        replay,
        dark: crate::dark(config),
        edge: Edge::from_setting(&config.overlay.edge),
        animate: vixeeny_platform::animations_enabled(),
        pinned,
    };
    let texts = texts(config, lang);
    let geometry = panel_geometry(state.edge, monitor.rect, monitor.dpi, &entries(&texts, &state));
    let panel = SidePanel::new(&texts, &state, geometry, monitor.dpi)?;

    if preview {
        panel.preview()?;
        return Ok(Outcome::default());
    }

    // A click elsewhere closes it. Losing the focus says so only when Windows let the strip take it, which it does not
    // always do for a window opened by a shortcut: the clicks are watched directly. The strip closes on the next turn
    // of its loop, not inside the hook.
    let dismiss = panel.dismisser();
    *OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(panel.dismisser()));
    let mut outside = None;
    let choice = panel.run_with(|handle| {
        outside = vixeeny_platform::on_click_outside(vixeeny_platform::WindowId(handle), Box::new(dismiss));
    });
    *OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    drop(outside);
    let choice = choice?;
    Ok(Outcome { action: choice.map(action_of), pinned: panel.pinned() })
}
