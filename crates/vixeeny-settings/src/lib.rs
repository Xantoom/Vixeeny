// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings model: every setting is a [`Row`] with a way to read it from a [`Config`] and a validated way to write
//! it. The settings window only draws rows; a change is applied the moment it is made.
//!
//! No UI and no OS code here, so all of it is tested on any machine.

pub mod encoders;
mod info;
pub mod machine;
mod pages;
pub mod shortcuts;

use vixeeny_common::config::{Config, Video};
use vixeeny_common::i18n::{Key, Lang, tr};
use vixeeny_encode::probe::ProbeResult;

pub use encoders::{EncoderInfo, param_label};
pub use machine::Machine;
pub use pages::{REPLAY_PREFIX, main_screen};

/// The sections of the settings window, in the order of the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    General,
    /// Screenshots: folder, format, capture options.
    Image,
    /// Recordings: folder, picture, encoder, file, sound.
    Recording,
    /// The replay buffer.
    Replay,
    Shortcuts,
    /// The side strip and the recording widget.
    Overlay,
    /// Which notifications are shown.
    Notifications,
    Updates,
    /// Version, system, links.
    About,
}

impl Section {
    pub const ALL: [Self; 9] = [
        Self::General,
        Self::Image,
        Self::Recording,
        Self::Replay,
        Self::Shortcuts,
        Self::Overlay,
        Self::Notifications,
        Self::Updates,
        Self::About,
    ];

    pub const fn title(self) -> Key {
        match self {
            Self::General => Key::SecGeneral,
            Self::Overlay => Key::SecOverlay,
            Self::Image => Key::SecImage,
            Self::Recording => Key::SecRecording,
            Self::Replay => Key::SecReplay,
            Self::Shortcuts => Key::SecShortcuts,
            Self::Notifications => Key::SecNotifications,
            Self::Updates => Key::SecUpdates,
            Self::About => Key::SecAbout,
        }
    }

    /// Whether the section is made of [`Row`]s (the shortcuts and the about page have a page of their own).
    pub const fn is_rows(self) -> bool {
        !matches!(self, Self::Shortcuts | Self::About)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Text(String),
}

/// One choice of a [`Kind::Choice`] row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opt {
    /// What is stored in the settings file.
    pub value: String,
    /// What the user reads.
    pub label: String,
    /// The title of the options under it, not one to choose (without a label: a line between two groups).
    pub heading: bool,
    /// The one advised: marked so in the list.
    pub recommended: bool,
    /// One that usually does harm (a tune for measurements): shown in the warning colour.
    pub caution: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Toggle,
    /// A drop-down list.
    Choice(Vec<Opt>),
    Number {
        min: i64,
        max: i64,
        step: i64,
    },
    /// A number on a slider.
    Slider {
        min: i64,
        max: i64,
        step: i64,
    },
    Text,
    /// A folder: the path, a button to choose another one, a button to open it.
    Folder,
    /// Read-only.
    Info,
    /// A button (its value: its text) that the host answers; nothing to edit.
    Button,
    /// Starts a new group of rows (shown apart from the one above), titled by its label when it has one; nothing to
    /// edit.
    Header,
    /// Shows or hides the rows under it (its value: whether they are shown). Its state is the window's, not a setting:
    /// see [`Env::open`].
    Expander,
    /// A colour (`#rrggbb`), or the two ends of a gradient (`#rrggbb,#rrggbb`), with colours and gradients ready to
    /// take.
    Colour {
        swatches: Vec<[u8; 3]>,
        pairs: Vec<([u8; 3], [u8; 3])>,
    },
}

/// The value was refused (not one of the choices, not a number, empty where it must not be).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

type Get = Box<dyn Fn(&Config) -> Value>;
type Set = Box<dyn Fn(&mut Config, Value) -> Result<(), Invalid>>;

/// A choice drawn as a small screen to click on rather than a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Picker {
    #[default]
    List,
    /// Left, right, top, bottom: an edge of the screen.
    Edge,
    /// The top and bottom corners and middles of the screen, then a place of the user's (its value `custom:<x>:<y>`,
    /// thousandths of the room across and down).
    Corner,
}

pub struct Row {
    pub id: String,
    pub label: String,
    /// Something wrong with this setting as it is, behind a warning sign beside the label (empty = none).
    pub warning: String,
    /// What the setting does and what to choose, on hover over the label (empty = none).
    pub info: String,
    /// A picture before the label (a program's icon).
    pub icon: Option<Icon>,
    pub kind: Kind,
    /// How a choice is drawn.
    pub picker: Picker,
    /// Shown greyed out: it does not apply with the other settings as they are (the label's tooltip says why).
    pub greyed: bool,
    /// What a number counts (`kbit/s`), written after it.
    pub unit: String,
    /// Read-only text at the right of a text field (the file extension).
    pub suffix: String,
    /// How 0 reads (`Auto`), when it means something else than none.
    pub zero: String,
    /// A short line under the label (an estimate).
    pub detail: String,
    /// Belongs to the row above it (a program of its list): set in under it.
    pub nested: bool,
    /// The microphone's level, drawn live under the slider.
    pub meter: bool,
    /// A value marked on a slider's track, which it sticks to (100 % of a volume).
    pub mark: Option<i64>,
    /// What an eye beside the value shows, by the id the host is told when it is pressed (empty: no eye).
    pub preview: String,
    /// The unit of a number, chosen beside it: a choice row of its own, shown in this one.
    pub unit_choice: Option<Box<Row>>,
    get: Get,
    set: Set,
}

impl Row {
    pub fn value(&self, config: &Config) -> Value {
        (self.get)(config)
    }

    /// Whether it can be changed.
    pub fn enabled(&self) -> bool {
        !self.greyed && !matches!(self.kind, Kind::Info | Kind::Header)
    }

    /// Checks `value` against the kind of the row, then writes it. Numbers are brought into range and onto the step.
    pub fn apply(&self, config: &mut Config, value: Value) -> Result<(), Invalid> {
        if self.greyed {
            return Err(Invalid);
        }
        let value = match (&self.kind, value) {
            (Kind::Toggle, v @ Value::Bool(_)) => v,
            (Kind::Choice(options), Value::Text(t)) => {
                // A place of the corner picker carries where it is: `custom:<x>:<y>`.
                let chosen = match t.split_once(':') {
                    Some((value, _)) if self.picker == Picker::Corner => value,
                    _ => t.as_str(),
                };
                if !options.iter().any(|o| o.value == chosen && !o.heading) {
                    return Err(Invalid);
                }
                Value::Text(t)
            }
            (Kind::Number { min, max, step } | Kind::Slider { min, max, step }, Value::Int(n)) => {
                let step = (*step).max(1);
                let snapped = (n.clamp(*min, *max) - min + step / 2) / step * step + min;
                Value::Int(snapped.clamp(*min, *max))
            }
            (Kind::Text | Kind::Folder, Value::Text(t)) => Value::Text(t.trim().to_owned()),
            (Kind::Colour { .. }, Value::Text(t)) => {
                let colours = t
                    .split(',')
                    .map(|c| vixeeny_common::config::parse_hex(c).ok_or(Invalid))
                    .collect::<Result<Vec<_>, _>>()?;
                if !(1..=2).contains(&colours.len()) {
                    return Err(Invalid);
                }
                let codes: Vec<String> = colours.into_iter().map(vixeeny_common::config::hex).collect();
                Value::Text(codes.join(","))
            }
            _ => return Err(Invalid),
        };
        (self.set)(config, value)
    }

    /// A number as the user reads it: grouped by thousands, with its unit (`10 000 kbit/s`).
    pub fn number_text(&self, n: i64, lang: Lang) -> String {
        if n == 0 && !self.zero.is_empty() {
            return self.zero.clone();
        }
        let digits = n.unsigned_abs().to_string();
        let sep = if lang == Lang::Fr { '\u{a0}' } else { ',' };
        let mut grouped = String::new();
        for (i, c) in digits.chars().enumerate() {
            // Four digits stay together (2048), as both languages write them.
            if i > 0 && digits.len() > 4 && (digits.len() - i).is_multiple_of(3) {
                grouped.push(sep);
            }
            grouped.push(c);
        }
        if n < 0 {
            grouped.insert(0, '-');
        }
        match self.unit.as_str() {
            "" => grouped,
            "%" if lang == Lang::En => format!("{grouped}%"),
            unit => format!("{grouped}\u{a0}{unit}"),
        }
    }
}

/// A small picture, RGBA rows with straight alpha.
#[derive(Clone, PartialEq, Eq)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<[u8]>,
}

impl std::fmt::Debug for Icon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Icon({}x{})", self.width, self.height)
    }
}

/// An output device, microphone or program that can be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEntry {
    /// The device id, or the executable name of a program.
    pub id: String,
    pub name: String,
    /// A program's icon.
    pub icon: Option<Icon>,
}

/// What the audio page offers to record (filled by the host, which asks the OS).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioDevices {
    pub outputs: Vec<AudioEntry>,
    pub inputs: Vec<AudioEntry>,
    pub programs: Vec<AudioEntry>,
    /// The programs (executable names, lower case) that look like games: those the replay lists.
    pub games: Vec<String>,
}

/// What the rows need to know about this machine.
#[derive(Debug, Clone)]
pub struct Env {
    pub lang: Lang,
    /// The language `auto` stands for (the system's).
    pub auto_lang: Lang,
    /// The encoders of this platform, best first within each kind.
    pub encoders: Vec<EncoderInfo>,
    /// The hardware probe, once it has run.
    pub probe: Option<ProbeResult>,
    /// The probe is running (the hardware encoders are not known yet).
    pub detecting: bool,
    pub audio: AudioDevices,
    pub version: String,
    pub display: Display,
    /// What this computer is made of, once the host has read it.
    pub machine: Machine,
    /// The expanders that are open (by row id); all closed at first.
    pub open: std::collections::BTreeSet<String>,
    /// Windows' accent colour (what the `accent` colour stands for).
    pub accent: [u8; 3],
    pub admin: Admin,
}

/// Where Vixeeny is with the administrator's rights (to keep the input of the programs that have them, games often).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Admin {
    /// Nothing to offer: a portable Vixeeny, a standard account.
    #[default]
    Hidden,
    Granted,
    /// The rights can be given; `moves`: Vixeeny is installed in Program Files first (it is in the user's own folders).
    Missing {
        moves: bool,
    },
}

/// What the monitors can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// Windows shows HDR ("Use HDR") on at least one monitor.
    pub hdr: bool,
    /// The highest refresh rate among the monitors, in Hz.
    pub max_refresh: u32,
}

impl Default for Display {
    fn default() -> Self {
        Self { hdr: false, max_refresh: 60 }
    }
}

impl Env {
    pub fn new(lang: Lang, version: &str) -> Self {
        Self {
            lang,
            auto_lang: lang,
            encoders: encoders::all(),
            probe: None,
            detecting: false,
            audio: AudioDevices::default(),
            version: version.to_owned(),
            display: Display::default(),
            machine: Machine::default(),
            open: std::collections::BTreeSet::new(),
            accent: [0x00, 0x78, 0xd4],
            admin: Admin::Hidden,
        }
    }

    pub const fn with_admin(mut self, admin: Admin) -> Self {
        self.admin = admin;
        self
    }

    pub const fn with_accent(mut self, accent: [u8; 3]) -> Self {
        self.accent = accent;
        self
    }

    pub const fn with_auto_lang(mut self, lang: Lang) -> Self {
        self.auto_lang = lang;
        self
    }

    pub fn with_open(mut self, open: std::collections::BTreeSet<String>) -> Self {
        self.open = open;
        self
    }

    pub fn with_machine(mut self, machine: Machine) -> Self {
        self.machine = machine;
        self
    }

    pub const fn with_display(mut self, display: Display) -> Self {
        self.display = display;
        self
    }

    pub fn with_probe(mut self, probe: Option<ProbeResult>, detecting: bool) -> Self {
        self.probe = probe;
        self.detecting = detecting;
        self
    }

    pub fn with_audio(mut self, audio: AudioDevices) -> Self {
        self.audio = audio;
        self
    }

    fn t(&self, key: Key) -> String {
        tr(key, self.lang).to_owned()
    }
}

/// The title of the options that follow, in a list.
fn heading(label: impl Into<String>) -> Opt {
    Opt { value: String::new(), label: label.into(), heading: true, recommended: false, caution: false }
}

/// A line between two groups of options, in a list.
fn separator() -> Opt {
    heading(String::new())
}

fn opt(value: &str, label: impl Into<String>) -> Opt {
    Opt { heading: false, value: value.to_owned(), label: label.into(), recommended: false, caution: false }
}

/// An option that usually does harm, shown in the warning colour.
fn discouraged(value: &str, label: impl Into<String>) -> Opt {
    Opt { caution: true, ..opt(value, label) }
}

/// The option advised, marked so in the list.
fn advised(value: &str, label: impl Into<String>) -> Opt {
    Opt { recommended: true, ..opt(value, label) }
}

fn row(id: impl Into<String>, label: String, kind: Kind, get: Get, set: Set) -> Row {
    Row {
        id: id.into(),
        label,
        warning: String::new(),
        info: String::new(),
        icon: None,
        kind,
        picker: Picker::List,
        greyed: false,
        unit: String::new(),
        suffix: String::new(),
        zero: String::new(),
        detail: String::new(),
        nested: false,
        meter: false,
        mark: None,
        preview: String::new(),
        unit_choice: None,
        get,
        set,
    }
}

fn toggle(
    id: &str,
    label: String,
    get: impl Fn(&Config) -> bool + 'static,
    set: impl Fn(&mut Config, bool) + 'static,
) -> Row {
    row(
        id,
        label,
        Kind::Toggle,
        Box::new(move |c| Value::Bool(get(c))),
        Box::new(move |c, v| match v {
            Value::Bool(b) => {
                set(c, b);
                Ok(())
            }
            _ => Err(Invalid),
        }),
    )
}

fn number(
    id: &str,
    label: String,
    (min, max, step): (i64, i64, i64),
    get: impl Fn(&Config) -> i64 + 'static,
    set: impl Fn(&mut Config, i64) + 'static,
) -> Row {
    row(
        id,
        label,
        Kind::Number { min, max, step },
        Box::new(move |c| Value::Int(get(c))),
        Box::new(move |c, v| match v {
            Value::Int(n) => {
                set(c, n);
                Ok(())
            }
            _ => Err(Invalid),
        }),
    )
}

fn slider(
    id: &str,
    label: String,
    (min, max, step): (i64, i64, i64),
    get: impl Fn(&Config) -> i64 + 'static,
    set: impl Fn(&mut Config, i64) + 'static,
) -> Row {
    // The value it comes with is the one advised, marked on the track.
    static DEFAULT: std::sync::LazyLock<Config> = std::sync::LazyLock::new(Config::default);
    let advised = get(&DEFAULT);
    let mut r = number(id, label, (min, max, step), get, set);
    r.kind = Kind::Slider { min, max, step };
    r.mark = Some(advised);
    r
}

fn text_like(
    kind: Kind,
    id: &str,
    label: String,
    get: impl Fn(&Config) -> String + 'static,
    set: impl Fn(&mut Config, String) + 'static,
) -> Row {
    row(
        id,
        label,
        kind,
        Box::new(move |c| Value::Text(get(c))),
        Box::new(move |c, v| match v {
            Value::Text(t) => {
                set(c, t);
                Ok(())
            }
            _ => Err(Invalid),
        }),
    )
}

fn choice(
    id: &str,
    label: String,
    options: Vec<Opt>,
    get: impl Fn(&Config) -> String + 'static,
    set: impl Fn(&mut Config, String) + 'static,
) -> Row {
    text_like(Kind::Choice(options), id, label, get, set)
}

fn folder(id: &str, label: String, get: fn(&Config) -> String, set: fn(&mut Config, String)) -> Row {
    text_like(Kind::Folder, id, label, get, set)
}

/// A choice drawn as a small screen.
fn picked(picker: Picker, mut row: Row) -> Row {
    row.picker = picker;
    row
}

/// Writes `unit` after the row's number.
fn counted(mut row: Row, unit: impl Into<String>) -> Row {
    row.unit = unit.into();
    row
}

/// Sets the row in under the one above it.
fn nested(mut row: Row) -> Row {
    row.nested = true;
    row
}

/// Adds `more` to what the "i" of the row says (after the explanation of the setting).
fn hinted(mut row: Row, more: String) -> Row {
    row.info = more;
    row
}

/// Greys the row out: it does not apply as the other settings are.
fn greyed(mut row: Row) -> Row {
    row.greyed = true;
    row
}

/// Puts a warning sign beside the row, `text` on hover.
fn warned(mut row: Row, text: String) -> Row {
    row.warning = text;
    row
}

/// Starts a new group: the rows below it are shown apart, under `title` (empty: none).
fn header(id: &str, title: String) -> Row {
    row(id, title, Kind::Header, Box::new(|_| Value::Text(String::new())), Box::new(|_, _| Err(Invalid)))
}

/// A closed section of rows, open when `env` says so: the caller adds the rows under it only then.
fn expander(env: &Env, id: &str, label: String) -> (Row, bool) {
    let open = env.open.contains(id);
    let row = row(id, label, Kind::Expander, Box::new(move |_| Value::Bool(open)), Box::new(|_, _| Err(Invalid)));
    (row, open)
}

/// A button showing `text`: the host is told when it is pressed (by the row's id).
fn button(id: &str, label: String, text: String) -> Row {
    row(id, label, Kind::Button, Box::new(move |_| Value::Text(text.clone())), Box::new(|_, _| Err(Invalid)))
}

fn info(id: &str, label: String, value: String) -> Row {
    row(id, label, Kind::Info, Box::new(move |_| Value::Text(value.clone())), Box::new(|_, _| Err(Invalid)))
}

/// The rows of a section (empty for the sections that have a page of their own). Rows that do not apply with the
/// current settings are left out, so a page only shows what matters.
pub fn rows(section: Section, env: &Env, config: &Config) -> Vec<Row> {
    let mut rows = match section {
        Section::General => pages::general(env),
        Section::Overlay => pages::overlay(env, config),
        Section::Image => pages::image(env, config),
        Section::Recording => pages::recording(env, config),
        Section::Replay => pages::replay(env, config),
        Section::Notifications => pages::notifications(env, config),
        Section::Updates => pages::updates(env, config),
        Section::Shortcuts | Section::About => Vec::new(),
    };
    // What the setting does, then what the page added for it now (an estimate).
    for row in &mut rows {
        if let Some(text) = info::info(&row.id, env, config) {
            row.info = if row.info.is_empty() { text } else { format!("{text}\n\n{}", row.info) };
        }
    }
    rows
}

/// Puts the settings of a page back as they come (the about page has none).
pub fn reset(section: Section, config: &mut Config) {
    let new = Config::default();
    match section {
        Section::General => {
            let g = &mut config.general;
            g.language = new.general.language;
            g.theme = new.general.theme;
            g.autostart = new.general.autostart;
        }
        Section::Overlay => {
            config.overlay = new.overlay;
            config.recording_widget = new.recording_widget;
        }
        Section::Image => {
            config.image = new.image;
            config.paths.images = new.paths.images;
            config.paths.naming.images = new.paths.naming.images;
            config.paths.per_app_subfolder.images = new.paths.per_app_subfolder.images;
        }
        Section::Recording => {
            // What other sound modes had chosen stays at hand.
            let aside = std::mem::take(&mut config.video.audio.set_aside);
            config.video = new.video;
            config.video.audio.set_aside = aside;
            config.paths.videos = new.paths.videos;
            config.paths.naming.videos = new.paths.naming.videos;
            config.paths.per_app_subfolder.videos = new.paths.per_app_subfolder.videos;
            config.disk_alert.recordings = new.disk_alert.recordings;
        }
        Section::Replay => {
            config.replay = new.replay;
            config.paths.replays = new.paths.replays;
            config.paths.naming.replays = new.paths.naming.replays;
            config.paths.per_app_subfolder.replays = new.paths.per_app_subfolder.replays;
            config.disk_alert.replays = new.disk_alert.replays;
        }
        Section::Shortcuts => config.hotkeys = new.hotkeys,
        Section::Notifications => config.notifications = new.notifications,
        Section::Updates => {
            config.general.auto_update = new.general.auto_update;
            config.general.check_updates = new.general.check_updates;
            config.general.whats_new = new.general.whats_new;
        }
        Section::About => {}
    }
}

/// Whether a page holds a setting changed from how it comes.
pub fn differs(section: Section, config: &Config) -> bool {
    let mut fresh = config.clone();
    reset(section, &mut fresh);
    fresh != *config
}

/// All the settings as they come.
pub fn reset_all(config: &mut Config) {
    *config = Config::default();
}

/// A setting that answers a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub section: Section,
    /// The row to bring into view.
    pub id: String,
    pub label: String,
}

/// Lower case without accents, for comparing what is typed with what is written.
pub fn folded(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ÿ' => 'y',
            '’' => '\'',
            other => other,
        })
        .collect()
}

/// Whether every word of `query` begins a word of `text` (both folded), in any order.
pub fn matches(query: &str, text: &str) -> bool {
    let text = folded(text);
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let query = folded(query);
    let mut wanted = query.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).peekable();
    wanted.peek().is_some() && wanted.all(|q| words.iter().any(|w| w.starts_with(q)))
}

/// The settings whose name answers `query`, page by page, the folded ones included.
pub fn search(query: &str, env: &Env, config: &Config) -> Vec<Found> {
    let query = folded(query);
    let wanted: Vec<&str> = query.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut env = env.clone();
    env.open.insert("expert_video".into());
    env.open.insert(format!("{}expert_video", pages::REPLAY_PREFIX));
    Section::ALL
        .into_iter()
        .flat_map(|section| {
            rows(section, &env, config)
                .into_iter()
                .filter(|r| !matches!(r.kind, Kind::Header | Kind::Expander))
                .filter(|r| {
                    let text = folded(&r.label);
                    let words: Vec<&str> =
                        text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
                    wanted.iter().all(|q| words.iter().any(|w| w.starts_with(q)))
                })
                .map(move |r| Found { section, id: r.id, label: r.label })
        })
        .collect()
}

/// Things wrong with the replay's own video settings, for the user to read (empty when fine or when it records with the
/// videos').
pub fn replay_problems(config: &Config, source: (u32, u32), env: &Env) -> Vec<String> {
    if !config.replay.enabled || config.replay.same_as_video {
        return Vec::new();
    }
    video_problems(&pages::replay_view(config), source, env)
}

/// Things wrong with the current video settings, for the user to read (empty when fine): what the recorder refuses, on
/// this computer's encoders once the probe ran, and a frame rate past what the codec is made for at that size.
pub fn video_problems(config: &Config, source: (u32, u32), env: &Env) -> Vec<String> {
    use vixeeny_encode::validate::{Context, validate};
    let Some(registry) = encoders::registry() else {
        return Vec::new();
    };
    let ctx = Context { registry, source, probe: env.probe.as_ref() };
    // The variable frame rate of older settings is not used any more.
    let profile = Video { vfr: false, ..config.video.clone() };
    let mut texts: Vec<String> =
        validate(&profile, &ctx).into_iter().map(|i| problem_text(&i.kind, env.lang)).collect();
    // Two problems can read the same (an unknown encoder, and one not available).
    texts.dedup();
    texts
}

/// What a problem of the video settings means, for the user.
fn problem_text(kind: &vixeeny_encode::validate::IssueKind, lang: Lang) -> String {
    use vixeeny_encode::validate::IssueKind as I;
    let (en, fr): (String, String) = match kind {
        I::UnknownEncoder(_) | I::NotAvailable => (
            "The chosen encoder is not available on this computer.".into(),
            "L'encodeur choisi n'est pas disponible sur cet ordinateur.".into(),
        ),
        I::UnknownContainer(_) | I::ContainerNotSupported { .. } => (
            "This encoder cannot write to the chosen container: pick another one.".into(),
            "Cet encodeur ne peut pas écrire dans le conteneur choisi : choisissez-en un autre.".into(),
        ),
        I::UnknownChroma(_) | I::FormatNotSupported { .. } => (
            "This encoder does not support the chosen colour format.".into(),
            "Cet encodeur ne gère pas le format de couleur choisi.".into(),
        ),
        I::UnknownHdrSetting(_) | I::HdrNotSupported | I::HdrNeedsHevcOrAv1 => (
            "HDR needs an HEVC or AV1 encoder that supports it.".into(),
            "Le HDR demande un encodeur HEVC ou AV1 qui le gère.".into(),
        ),
        I::HdrContainer(_) => (
            "HDR cannot be stored in this container.".into(),
            "Le HDR ne peut pas être enregistré dans ce conteneur.".into(),
        ),
        I::VfrContainer(_) => {
            ("A variable frame rate needs MKV or WebM.".into(), "Une cadence variable demande MKV ou WebM.".into())
        }
        I::AudioCodec { .. } | I::UnknownAudioCodec(_) => (
            "The audio codec does not fit the container.".into(),
            "Le codec audio ne convient pas au conteneur.".into(),
        ),
        I::UnknownPreset(_) => {
            ("Unknown preset: choose one again.".into(), "Préréglage inconnu : choisissez-en un.".into())
        }
        I::ZeroFps | I::BadResolution(_) => (
            "The resolution or the frame rate is not valid.".into(),
            "La résolution ou la cadence n'est pas valide.".into(),
        ),
        I::TooLarge { max: (w, h) } => (
            format!("This encoder takes pictures of {w} × {h} at most: choose HEVC or AV1, or a lower resolution."),
            format!(
                "Cet encodeur accepte des images de {w} × {h} au plus : choisissez HEVC ou AV1, ou une définition plus basse."
            ),
        ),
        I::FramerateTooHigh { max_fps } => (
            format!("Too many frames per second for this codec at this size (at most {max_fps})."),
            format!("Trop d'images par seconde pour ce codec à cette taille ({max_fps} au plus)."),
        ),
    };
    if lang == Lang::Fr { fr } else { en }
}

#[cfg(test)]
mod tests;
