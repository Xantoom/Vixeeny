// SPDX-License-Identifier: GPL-3.0-or-later
//! Problem reports: one text with the system info and the logs of the last days, without the user's name or folders,
//! which the user sees and sends from a window (`--report`, and `--report crash` after a crash).

use std::path::{Path, PathBuf};

use anyhow::Context;
use vixeeny_common::config::Config;

mod crash;
mod send;
mod window;

pub use window::{About, offer_after_crash, run_child, spawn};

/// Days of logs in a report.
const DAYS: usize = 3;
/// Reports kept in their folder (the oldest go).
const KEEP: usize = 5;

/// A report ready to be read and sent.
struct Report {
    text: String,
    /// Where the same text waits for the user to read it.
    path: PathBuf,
    crash: crash::Crash,
}

impl Report {
    /// Gathers the report and writes it in the reports folder.
    fn write(config: &Config) -> anyhow::Result<Self> {
        use std::fmt::Write as _;

        let logs = vixeeny_common::paths::log_dir().context("no logs folder")?;
        let probe = crate::probe::current(false).ok();
        let sysinfo = crate::sysinfo::format(&crate::sysinfo::collect(config, probe.as_ref()));
        let notes = crash_notes();

        let logs_read: Vec<(String, String)> = newest_logs(&logs)
            .into_iter()
            .map(|name| {
                let content = std::fs::read(logs.join(&name)).unwrap_or_default();
                (name, String::from_utf8_lossy(&content).into_owned())
            })
            .collect();
        let contents = || logs_read.iter().map(|(_, content)| content.as_str());

        let mut text = String::new();
        let _ = writeln!(text, "Vixeeny report, {}\n", vixeeny_platform::local_time());
        let _ = writeln!(text, "===== Problems of the last {DAYS} days =====");
        text.push_str(&problems(contents()));
        let _ = writeln!(text, "\n===== Crashes =====");
        text.push_str(if notes.is_empty() { "(none)\n" } else { "" });
        for (stem, note) in notes.iter().rev() {
            let _ = write!(text, "{stem}: {note}");
        }
        text.push('\n');
        text.push_str(&sysinfo);
        let _ = writeln!(text, "\n===== Settings =====");
        text.push_str(&config.to_toml().unwrap_or_default());
        let _ = writeln!(text, "\n===== Encoder detection =====");
        let detection = vixeeny_common::paths::hw_cache_file().and_then(|p| std::fs::read_to_string(p).ok());
        text.push_str(detection.as_deref().unwrap_or("(none)\n"));
        for (name, content) in &logs_read {
            let _ = write!(text, "\n===== {name} =====\n{content}");
        }
        let private = Private::of_this_user();
        let text = private.hide(&text);
        let mut crash = crash::Crash::last(&notes, contents());
        crash.signature = private.hide(&crash.signature);

        let dir = logs.parent().map_or_else(|| logs.clone(), |d| d.join("reports"));
        std::fs::create_dir_all(&dir).context("cannot create the reports folder")?;
        let t = vixeeny_platform::local_time();
        let path = dir.join(format!("Vixeeny-report-{}_{}.txt", t.date(), t.time()));
        std::fs::write(&path, &text).context("cannot write the report")?;
        prune(&dir);
        Ok(Self { text, path, crash })
    }

    /// The minidump of the crash the report is about, if it left one.
    fn dump(&self) -> Option<Vec<u8>> {
        let stem = self.crash.stem.as_ref()?;
        std::fs::read(vixeeny_common::paths::crash_dir()?.join(format!("{stem}.dmp"))).ok()
    }
}

/// Problems listed in the summary at most.
const MAX_PROBLEMS: usize = 40;

/// The warnings and errors of `logs` (crashes included), each once: how many times, when last, and its last wording;
/// the most recent first. Numbers do not make two problems different.
fn problems<'a>(logs: impl Iterator<Item = &'a str>) -> String {
    use std::collections::HashMap;
    use std::fmt::Write as _;

    // Key → (count, last stamp, last line).
    let mut seen: HashMap<String, (usize, &str, &str)> = HashMap::new();
    for line in logs.flat_map(str::lines) {
        let Some((stamp, rest)) = line.split_at_checked(vixeeny_common::logging::STAMP_LEN) else {
            continue;
        };
        let rest = rest.trim_start();
        if !(rest.starts_with("WARN") || rest.starts_with("ERROR")) {
            continue;
        }
        // A run of digits counts as one `#`.
        let mut key = String::with_capacity(rest.len());
        for c in rest.chars() {
            if !c.is_ascii_digit() {
                key.push(c);
            } else if !key.ends_with('#') {
                key.push('#');
            }
        }
        let entry = seen.entry(key).or_insert((0, stamp, rest));
        entry.0 += 1;
        if stamp >= entry.1 {
            (entry.1, entry.2) = (stamp, rest);
        }
    }
    if seen.is_empty() {
        return "(none)\n".to_owned();
    }
    let mut list: Vec<_> = seen.into_values().collect();
    // Most recent first; the wording settles a tie, so the order does not depend on the map.
    list.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.2.cmp(b.2)));
    let mut out = String::new();
    for (count, stamp, line) in list.iter().take(MAX_PROBLEMS) {
        let _ = writeln!(out, "{count:>4} x, last {stamp}: {line}");
    }
    if list.len() > MAX_PROBLEMS {
        let _ = writeln!(out, "… and {} more", list.len() - MAX_PROBLEMS);
    }
    out
}

/// The notes of the crashes kept, oldest first: `(name without extension, text)`.
fn crash_notes() -> Vec<(String, String)> {
    let Some(entries) = vixeeny_common::paths::crash_dir().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let mut notes: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let stem = e.file_name().to_string_lossy().strip_suffix(".txt")?.to_owned();
            Some((stem, std::fs::read_to_string(e.path()).unwrap_or_default()))
        })
        .collect();
    notes.sort();
    notes
}

/// The log files of the newest [`DAYS`] days, newest day first (the daemon's, then the app's).
fn newest_logs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("vixeeny-") && n.ends_with(".log"))
        .collect();
    pick(names)
}

/// `vixeeny-<program>.<date>.log` names → those of the newest days, newest first.
fn pick(mut names: Vec<String>) -> Vec<String> {
    let date = |n: &str| n.split('.').nth(1).unwrap_or_default().to_owned();
    let mut days: Vec<String> = names.iter().map(|n| date(n)).collect();
    days.sort();
    days.dedup();
    let newest: Vec<String> = days.into_iter().rev().take(DAYS).collect();
    names.retain(|n| newest.contains(&date(n)));
    names.sort_by(|a, b| date(b).cmp(&date(a)).then_with(|| b.cmp(a)));
    names
}

/// Removes the reports beyond the newest [`KEEP`].
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("Vixeeny-report-") && n.ends_with(".txt"))
        .collect();
    reports.sort();
    let excess = reports.len().saturating_sub(KEEP);
    for old in &reports[..excess] {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

/// What would tell who the user is: their folder, account and computer names.
struct Private {
    /// `(found, shown instead)`, longest first.
    words: Vec<(String, &'static str)>,
}

impl Private {
    fn of_this_user() -> Self {
        let var = |name| std::env::var(name).ok().filter(|v: &String| v.len() > 1);
        Self::new(var("USERPROFILE").as_deref(), var("USERNAME").as_deref(), var("COMPUTERNAME").as_deref())
    }

    fn new(profile: Option<&str>, user: Option<&str>, computer: Option<&str>) -> Self {
        let mut words = Vec::new();
        if let Some(p) = profile {
            words.push((p.to_owned(), "%USERPROFILE%"));
            words.push((p.replace('\\', "/"), "%USERPROFILE%"));
            // As the settings file writes it.
            words.push((p.replace('\\', "\\\\"), "%USERPROFILE%"));
        }
        if let Some(u) = user {
            words.push((u.to_owned(), "<user>"));
        }
        if let Some(c) = computer {
            words.push((c.to_owned(), "<computer>"));
        }
        words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        Self { words }
    }

    /// `text` with every [`Private`] word replaced, whatever its case.
    fn hide(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (word, shown) in &self.words {
            out = replace_ignoring_case(&out, word, shown);
        }
        without_accounts(&out)
    }
}

/// `text` with the folder after every `Users\` renamed: other accounts, and this one's under its short name
/// (`C:\Users\JEANDU~1`).
fn without_accounts(text: &str) -> String {
    const USERS: &str = "users";
    const SLASHES: [char; 2] = ['\\', '/'];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // ASCII only: the places are those of the text.
        let Some(at) = rest
            .char_indices()
            .find(|&(i, c)| {
                SLASHES.contains(&c)
                    && rest[i + 1..].get(..USERS.len()).is_some_and(|w| w.eq_ignore_ascii_case(USERS))
                    && rest[i + 1 + USERS.len()..].starts_with(SLASHES)
            })
            .map(|(i, _)| i + 1 + USERS.len())
        else {
            out.push_str(rest);
            return out;
        };
        let name = at + rest[at..].find(|c| !SLASHES.contains(&c)).unwrap_or(rest.len() - at);
        let ends = |c: char| SLASHES.contains(&c) || c.is_control() || "\"<>|:*?`".contains(c);
        let end = name + rest[name..].find(ends).unwrap_or(rest.len() - name);
        out.push_str(&rest[..name]);
        if end > name {
            out.push_str("<user>");
        }
        rest = &rest[end..];
    }
}

fn replace_ignoring_case(text: &str, word: &str, by: &str) -> String {
    // Letter by letter, on the text itself: lower-casing the whole text can change its length (`İ`, `ẞ`), and the
    // places found in a copy would not be the text's.
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let matches_at = |at: usize| -> Option<usize> {
        let mut chars = text[at..].char_indices();
        for w in word.chars() {
            let (_, c) = chars.next()?;
            if !same(c, w) {
                return None;
            }
        }
        Some(chars.next().map_or(text.len(), |(i, _)| at + i))
    };
    if word.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let (mut rest, mut at) = (0, 0);
    while at < text.len() {
        if let Some(end) = matches_at(at) {
            out.push_str(&text[rest..at]);
            out.push_str(by);
            (rest, at) = (end, end);
        } else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[rest..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_whose_lower_case_is_longer_or_shorter_move_nothing() {
        // `İ` lower-cases to three bytes, `ẞ` to two: the same total length, every place shifted between them.
        let text = "İ window ÉLODIE then ẞ, élodie";
        assert_eq!(replace_ignoring_case(text, "Élodie", "<user>"), "İ window <user> then ẞ, <user>");
    }

    #[test]
    fn the_user_cannot_be_recognised() {
        let private = Private::new(Some(r"C:\Users\Xavier"), Some("Xavier"), Some("DESKTOP-1234"));
        let text = "started C:\\Users\\Xavier\\AppData\\x.exe\n\
                    folder = \"C:\\\\Users\\\\Xavier\\\\Videos\"\n\
                    cannot write c:\\users\\xavier\\Pictures\\a.png on DESKTOP-1234\n\
                    C:/Users/Xavier/Videos and xavier";
        assert_eq!(
            private.hide(text),
            "started %USERPROFILE%\\AppData\\x.exe\n\
             folder = \"%USERPROFILE%\\\\Videos\"\n\
             cannot write %USERPROFILE%\\Pictures\\a.png on <computer>\n\
             %USERPROFILE%/Videos and <user>"
        );
    }

    #[test]
    fn no_account_can_be_recognised_by_its_folder() {
        let private = Private::new(Some(r"C:\Users\Jean Dupont"), Some("Jean Dupont"), None);
        let text = "C:\\Users\\JEANDU~1\\AppData\\Local\\Temp\\x.tmp\n\
                    folder = \"D:\\\\users\\\\Élodie\\\\Clips\"\n\
                    C:/Users/Marie Curie\n\
                    C:\\Users\\Jean Dupont\\a.png, 3 users/day, C:\\Users\\";
        assert_eq!(
            private.hide(text),
            "C:\\Users\\<user>\\AppData\\Local\\Temp\\x.tmp\n\
             folder = \"D:\\\\users\\\\<user>\\\\Clips\"\n\
             C:/Users/<user>\n\
             %USERPROFILE%\\a.png, 3 users/day, C:\\Users\\"
        );
    }

    #[test]
    fn each_problem_is_listed_once_newest_first() {
        let log = "2026-10-20 18:33:34.641 +02:00 ERROR vixeeny_app: fatal: process 18400 gone\n\
                   2026-10-20 18:33:35.000 +02:00  INFO vixeeny_app: fine\n\
                   2026-10-21 09:00:00.000 +02:00  WARN vixeeny_app::record: 3 frame(s) lost\n\
                   2026-10-22 10:00:00.000 +02:00 ERROR vixeeny_app: fatal: process 9156 gone\n\
                   short line";
        assert_eq!(
            problems([log].into_iter()),
            "   2 x, last 2026-10-22 10:00:00.000 +02:00: ERROR vixeeny_app: fatal: process 9156 \
             gone\n   1 x, last 2026-10-21 09:00:00.000 +02:00: WARN vixeeny_app::record: 3 \
             frame(s) lost\n"
        );
        assert_eq!(problems(["2026-10-22 10:00:00.000 +02:00  INFO ok"].into_iter()), "(none)\n");
    }

    #[test]
    fn the_newest_days_come_first() {
        let names = [
            "vixeeny-app.2026-10-07.log",
            "vixeeny-daemon.2026-10-07.log",
            "vixeeny-daemon.2026-10-09.log",
            "vixeeny-app.2026-10-10.log",
            "vixeeny-daemon.2026-10-10.log",
            "vixeeny-daemon.2026-10-08.log",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            pick(names),
            [
                "vixeeny-daemon.2026-10-10.log",
                "vixeeny-app.2026-10-10.log",
                "vixeeny-daemon.2026-10-09.log",
                "vixeeny-daemon.2026-10-08.log",
            ]
        );
    }
}
