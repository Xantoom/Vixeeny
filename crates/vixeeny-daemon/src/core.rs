// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure daemon logic: which effects follow from which events. No I/O, no threads.

use vixeeny_common::i18n::Key;
use vixeeny_common::ipc::{ActionId, AppToDaemon, ControlRequest, DaemonToApp, RecState};

/// Identifies one launch of `vixeeny-app`, so the exit of an old process cannot be mistaken for the exit of the one
/// that replaced it.
pub type SpawnId = u64;

/// Something that happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A second launch of Vixeeny (or a CLI) asked for something.
    Control(ControlRequest),
    /// A user-triggered action (tray menu or global hotkey).
    Action(ActionId),
    /// The app connected over IPC.
    AppConnected,
    /// A message from the connected app.
    App(AppToDaemon),
    /// The IPC connection to the app closed.
    AppDisconnected,
    /// An app process exited.
    AppExited {
        id: SpawnId,
        /// By an exception (or it could not start): not ended by its own error, by the Task Manager or `taskkill`, nor
        /// as Windows logs off.
        crashed: bool,
    },
    TrayQuit,
    /// The process that released the shortcuts ended (the settings window, closed without giving them back: a crash).
    PauserExited,
    /// A window (its handle) came to the foreground, or the one there went full screen or left it (the runtime looks
    /// for a game).
    Foreground(u64),
    /// The countdown of a delayed capture ended (see [`crate::delay`]).
    DelayEnded(u64),
}

/// Something to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Start `vixeeny-app`, passing the action to run once it is up.
    SpawnApp {
        id: SpawnId,
        action: ActionId,
    },
    SendToApp(DaemonToApp),
    SetRecording(RecState),
    Notify(Key),
    /// Offer to send a report of the app's crash.
    OfferReport,
    /// Re-read `config.toml` and apply it (language, autostart…).
    ReloadConfig,
    /// Release (`true`) or register again (`false`) the global shortcuts.
    PauseHotkeys(bool),
    /// Leave the message loop.
    Quit,
}

#[derive(Debug, Default)]
pub struct Core {
    connected: bool,
    ready: bool,
    /// Launch currently expected to become (or be) the app.
    current: Option<SpawnId>,
    last_id: SpawnId,
    /// The app announced `Idle` or was told to shut down: its exit is not a crash.
    exit_expected: bool,
    recording: Option<RecState>,
    /// Actions waiting for the app to become ready.
    queued: Vec<ActionId>,
    /// An update asked to quit during a recording: quit when it ends.
    update_waiting: bool,
    /// The shortcuts are released (a shortcut is being recorded in the settings).
    hotkeys_paused: bool,
    /// Most recent action dispatched to `vixeeny-app`, replayed on automatic crash recovery.
    last_action: Option<ActionId>,
    /// Consecutive unexpected crashes of `vixeeny-app` without a clean exit in between.
    consecutive_crashes: u8,
}

/// Actions that should be automatically restarted on crash (background/session actions and settings), without popping
/// modal capture overlays over the user's screen in a loop.
fn auto_restartable(action: ActionId) -> bool {
    matches!(action, ActionId::ReplayWatch | ActionId::ReplayToggle | ActionId::RecordToggle | ActionId::OpenSettings)
}

/// How many times the daemon automatically restarts a crashing `vixeeny-app` before showing the crash dialog.
pub const MAX_CRASH_RESTARTS: u8 = 3;

impl Core {
    pub fn new() -> Self {
        Self::default()
    }

    /// An app process runs (or is starting).
    pub fn app_running(&self) -> bool {
        self.current.is_some()
    }

    /// `id` is the app process the daemon is waiting for (or talking to).
    pub fn is_current(&self, id: SpawnId) -> bool {
        self.current == Some(id)
    }

    pub fn recording_state(&self) -> RecState {
        self.recording.unwrap_or(RecState::Idle)
    }

    pub fn hotkeys_paused(&self) -> bool {
        self.hotkeys_paused
    }

    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        let mut fx = Vec::new();
        match event {
            Event::Control(ControlRequest::OpenSettings) => {
                self.run(ActionId::OpenSettings, &mut fx);
            }
            Event::TrayQuit => self.quit(&mut fx),
            Event::Control(ControlRequest::ReloadConfig) => fx.push(Effect::ReloadConfig),
            Event::Control(ControlRequest::QuitForUpdate) => {
                self.update_waiting = true;
                // Paused, it can last: the user is told what the update waits for.
                if self.recording_state() != RecState::Idle {
                    fx.push(Effect::Notify(Key::UpdateWaitsRecording));
                }
            }
            Event::Control(ControlRequest::PauseHotkeys(paused)) => {
                self.hotkeys_paused = paused;
                fx.push(Effect::PauseHotkeys(paused));
            }
            Event::PauserExited if self.hotkeys_paused => {
                self.hotkeys_paused = false;
                fx.push(Effect::PauseHotkeys(false));
            }
            Event::PauserExited => {}
            Event::Action(action) => self.run(action, &mut fx),
            Event::AppConnected => self.connected = true,
            Event::App(msg) => self.on_app_message(msg, &mut fx),
            Event::AppDisconnected => {
                self.connected = false;
                self.ready = false;
                self.reset_recording(&mut fx);
            }
            Event::AppExited { id, crashed } => self.on_exit(id, crashed, &mut fx),
            Event::Foreground(_) | Event::DelayEnded(_) => {}
        }
        if self.update_waiting && self.recording_state() == RecState::Idle && !fx.contains(&Effect::Quit) {
            self.update_waiting = false;
            self.quit(&mut fx);
        }
        fx
    }

    /// The pipe closed before the action was sent. Keep it until the process exits or reconnects.
    pub fn undelivered(&mut self, action: ActionId) {
        self.ready = false;
        self.queued.push(action);
    }

    fn run(&mut self, action: ActionId, fx: &mut Vec<Effect>) {
        // A second toggle can already mean stop before the app reports its first frame.
        let retry = (!(action.toggles_recording()
            && (self.recording_state() != RecState::Idle
                || self.last_action.is_some_and(ActionId::toggles_recording)
                    && self.current.is_some()
                    && !self.exit_expected)))
            .then_some(action);
        if self.connected && self.ready && !self.exit_expected {
            self.last_action = retry;
            fx.push(Effect::SendToApp(DaemonToApp::RunAction { action, frozen: None }));
        } else if self.current.is_some() && !self.exit_expected {
            self.last_action = retry;
            // Starting up: deliver once `Ready` arrives.
            self.queued.push(action);
        } else if matches!(
            action,
            ActionId::ReplaySave | ActionId::ReplayEdit | ActionId::RecordPause | ActionId::RecordDiscard
        ) {
            // Nothing is recording or buffering when `vixeeny-app` is not running: avoid spawning a process (and
            // showing Windows' spinning app-start cursor) just to ignore the shortcut.
        } else {
            self.last_action = retry;
            self.last_id += 1;
            self.current = Some(self.last_id);
            self.exit_expected = false;
            self.ready = false;
            // The spawned app receives its first action on its command line.
            fx.push(Effect::SpawnApp { id: self.last_id, action });
        }
    }

    fn on_app_message(&mut self, msg: AppToDaemon, fx: &mut Vec<Effect>) {
        match msg {
            AppToDaemon::Ready => {
                self.ready = true;
                // Also an app that said it was idle, then ran an action sent before that reached it, and stays.
                self.exit_expected = false;
                for action in self.queued.drain(..) {
                    fx.push(Effect::SendToApp(DaemonToApp::RunAction { action, frozen: None }));
                }
            }
            AppToDaemon::RecordingStateChanged(state) => {
                // Once started, the widget can stop the recording without another daemon action.
                if self.last_action.is_some_and(ActionId::toggles_recording) {
                    self.last_action = None;
                }
                self.recording = Some(state);
                fx.push(Effect::SetRecording(state));
            }
            AppToDaemon::Idle => {
                self.exit_expected = true;
                self.ready = false;
            }
            // For the watch of the games (see `Runtime::dispatch`).
            AppToDaemon::GameMissed => {}
        }
    }

    fn on_exit(&mut self, id: SpawnId, crashed: bool, fx: &mut Vec<Effect>) {
        if self.current != Some(id) {
            // An earlier app that was already replaced.
            return;
        }
        self.current = None;
        self.connected = false;
        self.ready = false;
        let pending = std::mem::take(&mut self.queued);
        self.reset_recording(fx);
        // Only a crash starts the last action again: one ended on purpose (a recording stopped by killing the app) must
        // not start once more.
        if crashed && !self.exit_expected {
            self.consecutive_crashes = self.consecutive_crashes.saturating_add(1);
            // Once for crashes in a row: the same window would come back at each restart.
            if self.consecutive_crashes == 1 {
                fx.push(Effect::OfferReport);
            }
            if self.consecutive_crashes <= MAX_CRASH_RESTARTS
                && let Some(action) = self.last_action
                && auto_restartable(action)
            {
                // Automatically retry background/session actions up to 3 times before bothering the user.
                self.last_id += 1;
                self.current = Some(self.last_id);
                self.exit_expected = false;
                fx.push(Effect::SpawnApp { id: self.last_id, action });
                return;
            }
            self.consecutive_crashes = 0;
            fx.push(Effect::Notify(Key::CrashDialogTitle));
        } else {
            self.consecutive_crashes = 0;
        }
        self.exit_expected = false;
        if !crashed {
            for action in pending {
                self.run(action, fx);
            }
        }
    }

    /// A vanished app cannot still be recording: clear the tray dot.
    fn reset_recording(&mut self, fx: &mut Vec<Effect>) {
        if self.recording_state() != RecState::Idle {
            self.recording = Some(RecState::Idle);
            fx.push(Effect::SetRecording(RecState::Idle));
        }
    }

    fn quit(&mut self, fx: &mut Vec<Effect>) {
        if self.connected {
            self.exit_expected = true;
            fx.push(Effect::SendToApp(DaemonToApp::Shutdown));
        }
        fx.push(Effect::Quit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(id: SpawnId, action: ActionId) -> Effect {
        Effect::SpawnApp { id, action }
    }

    fn run(action: ActionId) -> Effect {
        Effect::SendToApp(DaemonToApp::RunAction { action, frozen: None })
    }

    /// Spawns launch 1 and brings it to the ready state.
    fn ready_app() -> Core {
        let mut core = Core::new();
        assert_eq!(core.handle(Event::Action(ActionId::OpenSettings)), vec![spawn(1, ActionId::OpenSettings)]);
        core.handle(Event::AppConnected);
        assert!(core.handle(Event::App(AppToDaemon::Ready)).is_empty());
        core
    }

    #[test]
    fn actions_while_starting_are_queued_then_delivered() {
        let mut core = Core::new();
        core.handle(Event::Action(ActionId::OpenSettings));
        assert!(core.handle(Event::Action(ActionId::CaptureRegion)).is_empty());
        core.handle(Event::AppConnected);
        assert_eq!(core.handle(Event::App(AppToDaemon::Ready)), vec![run(ActionId::CaptureRegion)]);
    }

    #[test]
    fn shortcuts_during_disconnect_survive_a_clean_exit_in_order() {
        let mut core = ready_app();
        core.undelivered(ActionId::CaptureWindow);
        core.handle(Event::AppDisconnected);
        assert!(core.handle(Event::Action(ActionId::CaptureRegion)).is_empty());
        assert_eq!(core.handle(Event::AppExited { id: 1, crashed: false }), vec![spawn(2, ActionId::CaptureWindow)]);
        core.handle(Event::AppConnected);
        assert_eq!(core.handle(Event::App(AppToDaemon::Ready)), vec![run(ActionId::CaptureRegion)]);
    }

    #[test]
    fn running_app_gets_actions_directly() {
        let mut core = ready_app();
        assert_eq!(core.handle(Event::Action(ActionId::CaptureWindow)), vec![run(ActionId::CaptureWindow)]);
    }

    #[test]
    fn second_launch_opens_settings() {
        let mut core = Core::new();
        assert_eq!(core.handle(Event::Control(ControlRequest::OpenSettings)), vec![spawn(1, ActionId::OpenSettings)]);
    }

    #[test]
    fn idle_app_is_replaced_on_next_action_and_its_exit_is_ignored() {
        let mut core = ready_app();
        core.handle(Event::App(AppToDaemon::Idle));
        assert_eq!(core.handle(Event::Action(ActionId::CaptureRegion)), vec![spawn(2, ActionId::CaptureRegion)]);
        // The old process quits after the new one started: nothing happens, in particular no crash notification and the
        // new launch stays tracked.
        assert!(core.handle(Event::AppExited { id: 1, crashed: true }).is_empty());
        assert!(core.handle(Event::Action(ActionId::CaptureWindow)).is_empty());
    }

    #[test]
    fn an_idle_app_that_stays_is_the_app_again() {
        let mut core = ready_app();
        core.handle(Event::App(AppToDaemon::Idle));
        // An action sent before `Idle` arrived started a recording there: the app says it stays.
        core.handle(Event::App(AppToDaemon::Ready));
        assert_eq!(core.handle(Event::Action(ActionId::RecordToggle)), vec![run(ActionId::RecordToggle)]);
        // Its exit later is a crash again if it says nothing first: automatically restarted.
        core.handle(Event::AppDisconnected);
        assert_eq!(
            core.handle(Event::AppExited { id: 1, crashed: true }),
            vec![Effect::OfferReport, spawn(2, ActionId::RecordToggle)]
        );
    }

    #[test]
    fn a_crash_during_stop_never_starts_another_recording() {
        for state in [RecState::Recording, RecState::Paused] {
            for shortcut in [true, false] {
                let mut core = ready_app();
                core.handle(Event::Action(ActionId::RecordToggle));
                core.handle(Event::App(AppToDaemon::RecordingStateChanged(state)));
                if shortcut {
                    core.handle(Event::Action(ActionId::RecordToggle));
                }
                core.handle(Event::AppDisconnected);
                assert_eq!(
                    core.handle(Event::AppExited { id: 1, crashed: true }),
                    vec![Effect::OfferReport, Effect::Notify(Key::CrashDialogTitle)]
                );
            }
        }
    }

    #[test]
    fn clean_exit_after_idle_is_silent_and_allows_a_new_launch() {
        let mut core = ready_app();
        core.handle(Event::App(AppToDaemon::Idle));
        assert!(core.handle(Event::AppDisconnected).is_empty());
        assert!(core.handle(Event::AppExited { id: 1, crashed: false }).is_empty());
        assert_eq!(core.handle(Event::Action(ActionId::OpenSettings)), vec![spawn(2, ActionId::OpenSettings)]);
    }

    #[test]
    fn an_app_ended_on_purpose_is_not_started_again() {
        let mut core = ready_app();
        assert_eq!(core.handle(Event::Action(ActionId::RecordToggle)), vec![run(ActionId::RecordToggle)]);
        core.handle(Event::AppDisconnected);
        // `taskkill`, the Task Manager: exit code 1, no exception.
        assert!(core.handle(Event::AppExited { id: 1, crashed: false }).is_empty());
        assert_eq!(core.handle(Event::Action(ActionId::OpenSettings)), vec![spawn(2, ActionId::OpenSettings)]);
    }

    #[test]
    fn a_crash_offers_one_report_and_restarts_three_times() {
        let mut core = Core::new();
        assert_eq!(core.handle(Event::Action(ActionId::OpenSettings)), vec![spawn(1, ActionId::OpenSettings)]);
        // 3 automatic restart attempts.
        assert_eq!(
            core.handle(Event::AppExited { id: 1, crashed: true }),
            vec![Effect::OfferReport, spawn(2, ActionId::OpenSettings)]
        );
        assert_eq!(core.handle(Event::AppExited { id: 2, crashed: true }), vec![spawn(3, ActionId::OpenSettings)]);
        assert_eq!(core.handle(Event::AppExited { id: 3, crashed: true }), vec![spawn(4, ActionId::OpenSettings)]);
        // After 3 failed restarts, stop retrying and say so.
        assert_eq!(core.handle(Event::AppExited { id: 4, crashed: true }), vec![Effect::Notify(Key::CrashDialogTitle)]);
        // A later user action starts fresh.
        assert_eq!(core.handle(Event::Action(ActionId::OpenSettings)), vec![spawn(5, ActionId::OpenSettings)]);
    }

    #[test]
    fn an_update_waits_for_the_end_of_a_recording() {
        let mut core = Core::default();
        core.handle(Event::App(AppToDaemon::RecordingStateChanged(RecState::Recording)));
        let told = vec![Effect::Notify(Key::UpdateWaitsRecording)];
        assert_eq!(core.handle(Event::Control(ControlRequest::QuitForUpdate)), told);
        assert_eq!(
            core.handle(Event::App(AppToDaemon::RecordingStateChanged(RecState::Idle,))),
            vec![Effect::SetRecording(RecState::Idle), Effect::Quit,]
        );
    }

    #[test]
    fn recording_state_drives_the_tray_and_resets_when_the_app_vanishes() {
        let mut core = ready_app();
        assert_eq!(
            core.handle(Event::App(AppToDaemon::RecordingStateChanged(RecState::Recording))),
            vec![Effect::SetRecording(RecState::Recording)]
        );
        assert_eq!(core.handle(Event::AppDisconnected), vec![Effect::SetRecording(RecState::Idle)]);
        assert_eq!(core.recording_state(), RecState::Idle);
        assert_eq!(
            core.handle(Event::AppExited { id: 1, crashed: true }),
            vec![Effect::OfferReport, spawn(2, ActionId::OpenSettings)]
        );
    }

    #[test]
    fn the_settings_window_has_the_config_reloaded() {
        let mut core = Core::new();
        assert_eq!(core.handle(Event::Control(ControlRequest::ReloadConfig)), vec![Effect::ReloadConfig]);
    }

    #[test]
    fn modal_capture_crash_does_not_auto_reopen_overlay() {
        let mut core = Core::new();
        assert_eq!(core.handle(Event::Action(ActionId::CaptureRegion)), vec![spawn(1, ActionId::CaptureRegion)]);
        // A crashing region capture offers the report instead of reopening the capture overlay over the screen.
        assert_eq!(
            core.handle(Event::AppExited { id: 1, crashed: true }),
            vec![Effect::OfferReport, Effect::Notify(Key::CrashDialogTitle)]
        );
    }

    #[test]
    fn session_only_shortcuts_do_not_spawn_the_app_when_idle() {
        let mut core = Core::new();
        for action in [ActionId::ReplaySave, ActionId::ReplayEdit, ActionId::RecordPause, ActionId::RecordDiscard] {
            assert!(core.handle(Event::Action(action)).is_empty(), "{action:?} must not spawn app");
        }
    }

    #[test]
    fn quit_tells_a_connected_app_to_shut_down() {
        assert_eq!(Core::new().handle(Event::TrayQuit), vec![Effect::Quit]);
        let mut core = ready_app();
        assert_eq!(core.handle(Event::TrayQuit), vec![Effect::SendToApp(DaemonToApp::Shutdown), Effect::Quit]);
    }

    #[test]
    fn the_shortcuts_come_back_when_the_window_that_released_them_ends() {
        let mut core = Core::new();
        assert!(core.handle(Event::PauserExited).is_empty());
        assert_eq!(core.handle(Event::Control(ControlRequest::PauseHotkeys(true))), vec![Effect::PauseHotkeys(true)]);
        assert_eq!(core.handle(Event::PauserExited), vec![Effect::PauseHotkeys(false)]);
        assert!(core.handle(Event::PauserExited).is_empty());
        // Given back by the window itself: its end changes nothing.
        core.handle(Event::Control(ControlRequest::PauseHotkeys(true)));
        assert_eq!(core.handle(Event::Control(ControlRequest::PauseHotkeys(false))), vec![Effect::PauseHotkeys(false)]);
        assert!(core.handle(Event::PauserExited).is_empty());
    }
}
