// SPDX-License-Identifier: GPL-3.0-or-later
//! The last crash, from what it left: the note and minidump of a fault in native code, or the line a panic logs.

use vixeeny_common::logging::STAMP_LEN;

/// What names a crash whose place is not known.
const UNKNOWN: &str = "unknown";
/// The longest signature the reports take, in characters.
const MAX_SIGNATURE: usize = 200;
const PANIC: &str = "crash in thread `";

/// Where the last crash happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    /// Equal for equal crashes of one version: `0xc0000005 nvwgf2umx.dll+0x1a2b`, `panic crates/…/main.rs:12:5`.
    pub signature: String,
    /// The note's name without its extension, which the minidump shares; `None` for a panic.
    pub stem: Option<String>,
}

impl Crash {
    /// The latest crash among the `notes` (`(stem, text)`) and the panics of the `logs`.
    pub fn last<'a>(notes: &[(String, String)], logs: impl Iterator<Item = &'a str>) -> Self {
        let note = notes.iter().max_by(|a, b| a.0.cmp(&b.0));
        let panic = logs.flat_map(str::lines).filter_map(panic_place).max_by_key(|(when, _)| *when);
        match (note, panic) {
            (Some((stem, _)), Some((when, place))) if when > moment(stem) => Self::panicked(place),
            (None, Some((_, place))) => Self::panicked(place),
            (Some((stem, text)), _) => {
                Self { signature: fault(text).unwrap_or_else(|| UNKNOWN.to_owned()), stem: Some(stem.clone()) }
            }
            (None, None) => Self { signature: UNKNOWN.to_owned(), stem: None },
        }
    }

    fn panicked(place: &str) -> Self {
        Self { signature: shortened(format!("panic {place}")), stem: None }
    }
}

/// The date and time `text` starts with, as one number (`20261010163205`), whatever separates its parts.
fn moment(text: &str) -> u64 {
    text.bytes().filter(u8::is_ascii_digit).take(14).fold(0, |n, b| n * 10 + u64::from(b - b'0'))
}

/// The time and place (`file:line:column`) of a panic, when `line` is the one it logs.
fn panic_place(line: &str) -> Option<(u64, &str)> {
    let (stamp, rest) = line.split_at_checked(STAMP_LEN)?;
    let (_, panic) = rest.split_once(PANIC)?;
    let (_, place) = panic.split_once("panicked at ")?;
    Some((moment(stamp), place.trim_end().trim_end_matches(':')))
}

/// Windows' own modules an exception goes through: raised by `KERNELBASE.dll` or found by `ntdll.dll` whatever the
/// cause, which is who called them.
const PLUMBING: [&str; 6] =
    ["kernelbase.dll", "ntdll.dll", "kernel32.dll", "ucrtbase.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

fn is_plumbing(place: &str) -> bool {
    place.split_once('+').is_some_and(|(module, _)| PLUMBING.iter().any(|p| module.eq_ignore_ascii_case(p)))
}

/// `0xc0000005 module+0x1a2b`, from a note (`vixeeny_platform::crash`): where it crashed, or the first caller that is
/// not [`PLUMBING`].
fn fault(note: &str) -> Option<String> {
    let (_, what) = note.lines().next()?.split_once("exception ")?;
    let (code, _) = what.split_once(' ')?;
    let (_, place) = what.rsplit_once(" at ")?;
    // The calls from the crash on: those before it are of the filter that wrote them, which is Vixeeny's own.
    let calls = || note.lines().filter_map(|line| line.strip_prefix("  "));
    let from = calls().position(|call| call == place).unwrap_or(0) + 1;
    let cause = if is_plumbing(place) { calls().skip(from).find(|call| !is_plumbing(call)) } else { None };
    Some(shortened(format!("{code} {}", cause.unwrap_or(place))))
}

fn shortened(text: String) -> String {
    match text.char_indices().nth(MAX_SIGNATURE) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "Vixeeny 1.0.1 (vixeeny-app) crashed: exception 0xc0000005 (access violation) at \
                        nvwgf2umx.dll+0x1a2b\nwhile reading 0x0\nthread 12\n  vixeeny-app.exe+0x10\n";
    const LOG: &str = "2026-10-10 16:32:05.123 +02:00 ERROR crash in thread `main`: panicked at \
                       crates/vixeeny-app/src/main.rs:12:5:\nindex out of bounds\n";

    fn note(stem: &str) -> Vec<(String, String)> {
        vec![("2026-01-01_00-00-00_vixeeny-app".into(), "older".into()), (stem.into(), NOTE.into())]
    }

    #[test]
    fn the_latest_of_a_fault_and_a_panic_is_the_crash() {
        let earlier = Crash::last(&note("2026-10-10_16-32-04_vixeeny-app"), std::iter::once(LOG));
        assert_eq!(earlier.signature, "panic crates/vixeeny-app/src/main.rs:12:5");
        assert_eq!(earlier.stem, None, "the minidump of another crash is not sent");
        let later = Crash::last(&note("2026-10-10_16-32-06_vixeeny-app"), std::iter::once(LOG));
        assert_eq!(later.signature, "0xc0000005 nvwgf2umx.dll+0x1a2b");
        assert_eq!(later.stem.as_deref(), Some("2026-10-10_16-32-06_vixeeny-app"));
    }

    /// The note of a factory released as the process ended.
    const RAISED: &str = "Vixeeny 1.0.1 (vixeeny-daemon) crashed: exception 0x0000087a (exception) at \
                          KERNELBASE.dll+0xc56ca\nthread 14768\n  Vixeeny.exe+0x1a2506\n  KERNELBASE.dll+0x10fac3\n  \
                          ntdll.dll+0x19f3d\n  KERNELBASE.dll+0xc56ca\n  dxgi.dll+0x128ee\n  Vixeeny.exe+0x53821\n";

    #[test]
    fn an_exception_is_named_by_who_raised_it() {
        assert_eq!(fault(RAISED).as_deref(), Some("0x0000087a dxgi.dll+0x128ee"));
        // The place is in no call: only the filter's own, the first, is left out.
        let lost = RAISED.replace("  KERNELBASE.dll+0xc56ca\n", "");
        assert_eq!(fault(&lost).as_deref(), Some("0x0000087a dxgi.dll+0x128ee"));
        let alone = RAISED.lines().next().unwrap();
        assert_eq!(fault(alone).as_deref(), Some("0x0000087a KERNELBASE.dll+0xc56ca"));
        assert_eq!(fault(NOTE).as_deref(), Some("0xc0000005 nvwgf2umx.dll+0x1a2b"));
    }

    #[test]
    fn a_crash_that_left_nothing_readable_still_has_a_signature() {
        assert_eq!(Crash::last(&[], std::iter::empty()).signature, UNKNOWN);
        assert_eq!(Crash::last(&[("2026".into(), String::new())], std::iter::empty()).signature, UNKNOWN);
    }

    #[test]
    fn a_signature_is_never_longer_than_accepted() {
        let log = format!("2026-10-10 16:32:05.123 +02:00 ERROR {PANIC}a`: panicked at {}:1:1:", "é".repeat(400));
        let crash = Crash::last(&[], std::iter::once(log.as_str()));
        assert_eq!(crash.signature.chars().count(), MAX_SIGNATURE);
    }
}
