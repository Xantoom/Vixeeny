// SPDX-License-Identifier: GPL-3.0-or-later
//! Pictures shown at their own time (a clip that plays, the screens live) rather than at each refresh: a timer exact to
//! a fraction of a millisecond beside the messages of a window's loop, where `WM_TIMER` and the timeouts of Windows'
//! waits round up to the 15.6 ms tick.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT};
use windows::core::{Error, Owned, Result};

/// What ended a [`DueTimer::wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woken {
    /// The time asked for has come.
    Due,
    /// Messages wait for this thread.
    Messages,
}

/// A one-shot timer that a message loop waits on along with its messages.
pub struct DueTimer(Owned<HANDLE>);

impl DueTimer {
    pub fn new() -> Result<Self> {
        // SAFETY: plain creation call; the handle is ours alone, closed by its owner.
        unsafe {
            CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                .map(|handle| Self(Owned::new(handle)))
        }
    }

    /// Due in `wait`, or never; replaces what was asked before.
    pub fn set(&self, wait: Option<Duration>) -> Result<()> {
        // SAFETY: a live timer; the due time is read during the call.
        unsafe {
            match wait {
                // Negative: from now, in units of 100 ns.
                Some(wait) => {
                    let due = -i64::try_from(wait.as_nanos() / 100).unwrap_or(i64::MAX);
                    SetWaitableTimer(*self.0, &due, 0, None, None, false)
                }
                None => CancelWaitableTimer(*self.0),
            }
        }
    }

    /// Sleeps until the time asked for, or until messages wait. The time is told first, and once.
    pub fn wait(&self) -> Result<Woken> {
        // SAFETY: a live handle.
        let woken =
            unsafe { MsgWaitForMultipleObjectsEx(Some(&[*self.0]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        match woken {
            WAIT_OBJECT_0 => Ok(Woken::Due),
            WAIT_FAILED => Err(Error::from_thread()),
            _ => Ok(Woken::Messages),
        }
    }
}

/// Keeps pictures to one per `period` on average: each has its slot, and what one lost by coming late is not lost again
/// by the next.
pub struct Pace {
    period: Duration,
    next: Cell<Option<Instant>>,
}

impl Pace {
    pub const fn new(period: Duration) -> Self {
        Self { period, next: Cell::new(None) }
    }

    /// How long a picture that is ready at `now` waits for its slot; `None`: shown at once.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.next.get()?.checked_duration_since(now).filter(|wait| !wait.is_zero())
    }

    /// A picture was shown at `now`.
    pub fn shown(&self, now: Instant) {
        let slot = self.next.get().filter(|slot| now.saturating_duration_since(*slot) < self.period).unwrap_or(now);
        self.next.set(Some(slot + self.period));
    }

    /// Forgets the pictures shown: the next one is shown at once.
    pub fn reset(&self) {
        self.next.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_micros(16_667);

    #[test]
    fn a_timer_is_due_on_time_and_once() {
        let timer = DueTimer::new().expect("a timer");
        let mut late: Vec<Duration> = (0..40)
            .map(|_| {
                let wait = Duration::from_millis(7);
                let start = Instant::now();
                timer.set(Some(wait)).expect("the timer is set");
                while timer.wait().expect("the wait") != Woken::Due {}
                start.elapsed().saturating_sub(wait)
            })
            .collect();
        late.sort_unstable();
        assert!(late[20] < Duration::from_millis(3), "{:?} late (median)", late[20]);

        timer.set(Some(Duration::from_millis(1))).expect("the timer is set");
        timer.set(None).expect("the timer is cancelled");
        // SAFETY: plain call; a message to this thread ends the wait.
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::System::Threading::GetCurrentThreadId;
            use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
            std::thread::sleep(Duration::from_millis(20));
            PostThreadMessageW(GetCurrentThreadId(), WM_APP, WPARAM(0), LPARAM(0)).expect("the message is posted");
        }
        assert_eq!(timer.wait().expect("the wait"), Woken::Messages);
    }

    /// The pictures shown in a second of a screen that gives one per `refresh`, each shown `late` after its slot.
    fn shown_in_a_second(refresh: Duration, late: Duration) -> usize {
        let pace = Pace::new(PERIOD);
        let start = Instant::now();
        let (mut at, mut shown) = (start, 0);
        while at < start + Duration::from_secs(1) {
            if let Some(wait) = pace.wait(at) {
                at += wait + late;
            }
            pace.shown(at);
            shown += 1;
            // The next picture of the screen.
            let n = (at - start).as_nanos() / refresh.as_nanos() + 1;
            at = start + refresh * u32::try_from(n).expect("a second of pictures");
        }
        shown
    }

    #[test]
    fn a_late_picture_does_not_slow_the_next_ones() {
        let late = Duration::from_micros(600);
        for hz in [120, 144, 240] {
            let shown = shown_in_a_second(Duration::from_secs(1) / hz, late);
            assert!((58..=61).contains(&shown), "{shown} pictures a second from a {hz} Hz screen");
        }
        // A screen at the same rate loses none of its pictures.
        assert!(shown_in_a_second(PERIOD, late) >= 59);
    }

    #[test]
    fn a_picture_after_a_pause_is_shown_at_once() {
        let pace = Pace::new(PERIOD);
        let start = Instant::now();
        assert_eq!(pace.wait(start), None);
        pace.shown(start);
        assert_eq!(pace.wait(start), Some(PERIOD));
        assert_eq!(pace.wait(start + PERIOD * 10), None);
        pace.shown(start + PERIOD * 10);
        assert_eq!(pace.wait(start + PERIOD * 10), Some(PERIOD), "a pause earns no burst");
        pace.reset();
        assert_eq!(pace.wait(start), None);
    }
}
