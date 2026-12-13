// SPDX-License-Identifier: GPL-3.0-or-later
//! The update check. The network client lives in the app: the daemon only starts `vixeeny-app --update background` (a
//! windowed program, so nothing shows, at the lowest priority) when something may have changed, as Windows reports it:
//! the daemon's own start, each wake from sleep, and each new network address (a connection that comes back, after a
//! start or a wake without one). No timer: the app asks GitHub only when its last answer is 12 hours old. At its start
//! the daemon has the app install a version downloaded before (`--update pending`).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use vixeeny_common::config::Config;

/// Tells the checking thread that a check may be due (a wake from sleep, a new network address).
static NUDGE: OnceLock<Sender<()>> = OnceLock::new();

fn app_next_to_daemon() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.with_file_name("vixeeny-app.exe");
    path.exists().then_some(path)
}

/// Starts the checking thread (nothing happens when the setting is off).
pub fn spawn(config_path: Option<PathBuf>) {
    let Some(app) = app_next_to_daemon() else {
        return;
    };
    let (nudge, nudges) = channel();
    let _ = NUDGE.set(nudge);
    let result = std::thread::Builder::new()
        .name("update-check".into())
        .stack_size(128 * 1024)
        .spawn(move || checks(&app, config_path.as_deref(), &nudges));
    match result {
        Ok(_) => {
            on_wake();
            on_network();
        }
        Err(e) => tracing::warn!("cannot start the update check: {e}"),
    }
}

fn checks(app: &std::path::Path, config_path: Option<&std::path::Path>, nudges: &Receiver<()>) {
    // A version downloaded before goes in now (this daemon stops, the new one starts). Skip spawning `vixeeny-app` when
    // no staged/backup files exist and `update.json` already records the current version with no ready update.
    if needs_pending(app) {
        match std::process::Command::new(app).args(["--update", "pending"]).spawn() {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(e) => tracing::warn!("cannot start the pending update: {e}"),
        }
    }
    loop {
        if update_due() {
            let enabled = config_path.and_then(|p| Config::load(p).ok()).is_none_or(|c| c.general.check_updates);
            if enabled {
                match std::process::Command::new(app).args(["--update", "background"]).spawn() {
                    Ok(mut child) => {
                        let _ = child.wait();
                    }
                    Err(e) => tracing::warn!("cannot start the update check: {e}"),
                }
            }
        }
        // Blocked until Windows reports something; what came during the check counts as done.
        while nudges.try_recv().is_ok() {}
        if nudges.recv().is_err() {
            return;
        }
    }
}

const CHECK_INTERVAL_SECS: u64 = 12 * 3600;

fn update_state_text() -> Option<String> {
    let path = vixeeny_common::paths::config_dir()?.join("update.json");
    std::fs::read_to_string(path).ok()
}

fn needs_pending(app: &std::path::Path) -> bool {
    if let Some(dir) = app.parent()
        && (dir.join(".update-staged").exists() || dir.join(".update-backup").exists())
    {
        return true;
    }
    let Some(text) = update_state_text() else {
        return true;
    };
    !state_is_clean_for(&text, env!("CARGO_PKG_VERSION"))
}

fn update_due() -> bool {
    let Some(text) = update_state_text() else {
        return true;
    };
    let Some(checked_at) = json_u64(&text, "checked_at") else {
        return true;
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    now.saturating_sub(checked_at) >= CHECK_INTERVAL_SECS
}

/// Returns the slice right after `:` for a top-level JSON object key, skipping nested objects/arrays and string values.
fn top_level_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' if depth == 1 => {
                let start = i + 1;
                i = start;
                while i < bytes.len() {
                    if esc {
                        esc = false;
                    } else if bytes[i] == b'\\' {
                        esc = true;
                    } else if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                let found = &json[start..i.min(bytes.len())];
                let after = json.get(i + 1..)?.trim_start();
                if let Some(rest) = after.strip_prefix(':')
                    && found == key
                {
                    return Some(rest.trim_start());
                }
            }
            b'"' => in_str = true,
            _ => {}
        }
        i += 1;
    }
    None
}

fn state_is_clean_for(json: &str, version: &str) -> bool {
    let has_ready = top_level_value(json, "ready").is_none_or(|rest| !rest.starts_with("null"));
    if has_ready {
        return false;
    }
    let expected = format!("\"{version}\"");
    top_level_value(json, "last_run").is_some_and(|rest| rest.starts_with(&expected))
}

fn json_u64(json: &str, key: &str) -> Option<u64> {
    let rest = top_level_value(json, key)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn nudge() {
    if let Some(nudge) = NUDGE.get() {
        let _ = nudge.send(());
    }
}

/// Has Windows report each wake from sleep to the checking thread.
fn on_wake() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification};
    use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC};
    unsafe extern "system" fn woke(_: *const std::ffi::c_void, kind: u32, _: *const std::ffi::c_void) -> u32 {
        if kind == PBT_APMRESUMEAUTOMATIC {
            nudge();
        }
        0
    }
    // Kept for the life of the daemon, as the registration.
    let params: &'static mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS =
        Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(woke), Context: std::ptr::null_mut() }));
    let mut registration = std::ptr::null_mut();
    // SAFETY: `params` lives as long as the process; the registration is never undone.
    let status = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            HANDLE((&raw mut *params).cast()),
            &raw mut registration,
        )
    };
    if status.is_err() {
        tracing::warn!("no wake-from-sleep notifications: the update check runs at start only");
    }
}

/// Has Windows report each new network address to the checking thread: a connection that comes back.
fn on_network() {
    use windows::Win32::Foundation::{HANDLE, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, MibAddInstance, NotifyUnicastIpAddressChange,
    };
    use windows::Win32::Networking::WinSock::AF_UNSPEC;
    unsafe extern "system" fn changed(
        _: *const std::ffi::c_void,
        _: *const MIB_UNICASTIPADDRESS_ROW,
        kind: MIB_NOTIFICATION_TYPE,
    ) {
        if kind == MibAddInstance {
            nudge();
        }
    }
    let mut handle = HANDLE::default();
    // SAFETY: a callback that lives as long as the process; the registration is never undone.
    let status = unsafe { NotifyUnicastIpAddressChange(AF_UNSPEC, Some(changed), None, false, &raw mut handle) };
    if status != NO_ERROR {
        tracing::warn!("no network notifications: the update check runs at start and wake only");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_checked_at_and_clean_state() {
        let clean = r#"{"checked_at": 1700000000, "ready": null, "last_run": "1.0.0-RC.4"}"#;
        assert_eq!(json_u64(clean, "checked_at"), Some(1_700_000_000));
        assert!(state_is_clean_for(clean, "1.0.0-RC.4"));
        assert!(!state_is_clean_for(clean, "1.0.0"));

        let pending = r#"{"checked_at": 1700000000, "ready": {"version": "1.0.1"}, "last_run": "1.0.0-RC.4"}"#;
        assert!(!state_is_clean_for(pending, "1.0.0-RC.4"));
    }
}
