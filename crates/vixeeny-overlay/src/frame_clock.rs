// SPDX-License-Identifier: GPL-3.0-or-later
//! The pace of the motion a window draws itself: one frame per refresh of the screen, whatever its rate. A `WM_TIMER`
//! cannot give it: Windows rounds its period up to the 15.6 ms tick and only delivers it once the queue is empty.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{Result, s, w};

/// The longest wait for a refresh: past it (a screen going to sleep) the motion goes on without one.
const LONGEST_WAIT_MS: u32 = 100;

/// Calls back at the next refresh of the screen, once per [`request`](Self::request). Its thread sleeps in between.
pub struct FrameClock {
    requests: mpsc::Sender<()>,
    pending: Arc<AtomicBool>,
}

impl FrameClock {
    /// `on_frame` runs on the clock's thread, which ends once the clock is dropped.
    pub fn new(on_frame: impl Fn() + Send + 'static) -> Result<Self> {
        let (requests, waiting) = mpsc::channel::<()>();
        let pending = Arc::new(AtomicBool::new(false));
        let asked = Arc::clone(&pending);
        std::thread::Builder::new().name("frame-clock".into()).spawn(move || {
            let compositor = compositor_clock();
            while waiting.recv().is_ok() {
                wait_for_refresh(compositor);
                // Before the call: a frame that gets lost does not hold back the next request.
                asked.store(false, Ordering::Release);
                on_frame();
            }
        })?;
        Ok(Self { requests, pending })
    }

    /// Asks for one frame; nothing more while one is already on its way.
    pub fn request(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            // The thread only ends with the clock.
            let _ = self.requests.send(());
        }
    }
}

/// `DCompositionWaitForCompositorClock`.
type CompositorClock = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;

/// The compositor's clock, which follows the screen the windows are on. Windows 11 only, hence looked up once and
/// cached (avoiding repeated `LoadLibraryW` refcount leaks).
fn compositor_clock() -> Option<CompositorClock> {
    static CACHED: std::sync::OnceLock<Option<CompositorClock>> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        type FarProc = unsafe extern "system" fn() -> isize;
        // SAFETY: dcomp stays loaded for the process; the function has had this signature since it exists.
        unsafe {
            let lib = LoadLibraryW(w!("dcomp.dll")).ok()?;
            let wait = GetProcAddress(lib, s!("DCompositionWaitForCompositorClock"))?;
            Some(std::mem::transmute::<FarProc, CompositorClock>(wait))
        }
    })
}

/// Blocks until the next refresh. Returns at once when the screens are off: nobody sees the motion, and it ends by
/// itself.
fn wait_for_refresh(compositor: Option<CompositorClock>) {
    // SAFETY: no handles are passed; plain blocking calls.
    unsafe {
        match compositor {
            Some(wait) => {
                wait(0, std::ptr::null(), LONGEST_WAIT_MS);
            }
            None => {
                let _ = DwmFlush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};

    use super::*;

    /// The time between `n` frames, each asked for once the one before came.
    fn intervals(clock: &FrameClock, frames: &mpsc::Receiver<Instant>, n: usize) -> Vec<Duration> {
        let next = || {
            clock.request();
            frames.recv_timeout(Duration::from_secs(2)).expect("a frame follows its request")
        };
        let mut last = next();
        (0..n)
            .map(|_| {
                let at = next();
                let interval = at - last;
                last = at;
                interval
            })
            .collect()
    }

    fn clock() -> (FrameClock, mpsc::Receiver<Instant>) {
        let (tx, rx) = mpsc::channel();
        let clock = FrameClock::new(move || {
            let _ = tx.send(Instant::now());
        });
        (clock.expect("the clock's thread starts"), rx)
    }

    #[test]
    fn frames_come_only_when_asked_for() {
        let (clock, frames) = clock();
        assert!(frames.recv_timeout(Duration::from_millis(60)).is_err(), "a frame nobody asked for");
        intervals(&clock, &frames, 3);
        assert!(frames.recv_timeout(Duration::from_millis(60)).is_err(), "a frame nobody asked for");
    }

    /// A 16 ms `WM_TIMER` gives up to 31 ms here.
    #[test]
    fn frames_follow_the_refresh_of_the_screen() {
        let mut screen = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: valid, sized out-pointer.
        let found = unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut screen) }.as_bool();
        if !found || screen.dmDisplayFrequency < 60 {
            vixeeny_common::skip_test("no screen of 60 Hz or more");
            return;
        }
        let (clock, frames) = clock();
        let mut all = intervals(&clock, &frames, 60);
        all.sort_unstable();
        assert!(all[30] < Duration::from_millis(20), "{:?} between two frames (median)", all[30]);
    }
}
