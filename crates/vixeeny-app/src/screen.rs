// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether a program has the screen, and the wait until it gives it back. A window that comes by itself (not one the
//! user just asked for) over a game in exclusive full screen sends the game back to the desktop; one that takes the
//! keyboard does the same to most full-screen games.

use std::sync::mpsc::Receiver;

use vixeeny_platform::games::{exclusive_full_screen, is_full_screen};

/// The program in front has the whole screen: a window would come over a game or a film.
pub fn is_taken() -> bool {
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

/// Blocks while `taken`, asked again each time the window in front changes. `false` when Windows refuses to tell.
pub fn wait_while(taken: impl Fn() -> bool) -> bool {
    if !taken() {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    vixeeny_platform::on_foreground_change(move |_| {
        let _ = tx.send(());
    }) && free_after(taken, &rx)
}

/// Whether the screen is free (not `taken`), now or after one of the changes `rx` tells of.
fn free_after(taken: impl Fn() -> bool, rx: &Receiver<()>) -> bool {
    while taken() {
        if rx.recv().is_err() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_waits_until_the_screen_is_given_back() {
        let (tx, rx) = std::sync::mpsc::channel();
        let left = std::cell::Cell::new(2);
        for _ in 0..2 {
            tx.send(()).unwrap();
        }
        let taken = || left.replace(left.get().max(1) - 1) > 0;
        assert!(free_after(taken, &rx));
        drop(tx);
        assert!(!free_after(|| true, &rx), "nobody tells any more");
    }
}
