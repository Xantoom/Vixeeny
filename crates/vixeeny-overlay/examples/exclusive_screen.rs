// SPDX-License-Identifier: GPL-3.0-or-later
//! What a notification does to a program in exclusive full screen, for real: a black window takes the main screen, a
//! card shows, and the window says whether it kept the screen. Takes the screen for some 15 seconds:
//! `cargo run -p vixeeny-overlay --example exclusive_screen`. With `-- kinds`: which kinds of windows show over such a
//! game (seen in a capture of the screen) and which make it lose the screen.
#![allow(clippy::expect_used, clippy::unwrap_used, reason = "a developer tool: any failure ends it")]

use std::time::{Duration, Instant};

use vixeeny_overlay::toast::{ToastContent, Toasts};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDeviceAndSwapChain,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISwapChain,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, IsIconic, MSG, PM_REMOVE, PeekMessageW, SetForegroundWindow,
    WINDOW_EX_STYLE, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

/// How long a card may take to show and go (it stays two seconds).
const WATCHED: Duration = Duration::from_secs(3);

/// The screen is the game's once kept this long: the terminal that started this may take the front back at first.
const SETTLED: Duration = Duration::from_millis(700);

/// A window that takes the screen as a game does.
struct Game {
    hwnd: HWND,
    chain: IDXGISwapChain,
}

impl Game {
    /// `flip`: presents as recent games do; else as older ones.
    fn new(flip: bool) -> Self {
        let main = vixeeny_platform::monitors().unwrap().into_iter().find(|m| m.primary).expect("a main screen").rect;
        // SAFETY: plain creation calls; the descriptor and the out-pointers live for them.
        unsafe {
            let (w, h) = (main.width as i32, main.height as i32);
            let style = WS_POPUP | WS_VISIBLE;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Static"),
                w!("Game"),
                style,
                main.x,
                main.y,
                w,
                h,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            to_the_front(hwnd);
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: main.width,
                    Height: main.height,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: if flip { 2 } else { 1 },
                OutputWindow: hwnd,
                Windowed: true.into(),
                SwapEffect: if flip { DXGI_SWAP_EFFECT_FLIP_DISCARD } else { DXGI_SWAP_EFFECT_DISCARD },
                Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as u32,
            };
            let (mut chain, mut device) = (None, None);
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&raw const desc),
                Some(&raw mut chain),
                Some(&raw mut device),
                None,
                None,
            )
            .unwrap();
            Self { hwnd, chain: chain.unwrap() }
        }
    }

    /// Windows gives the screen only to the window in front, which a program started from a terminal may not be at
    /// once.
    fn take_the_screen(&self) -> bool {
        let since = Instant::now();
        loop {
            // SAFETY: plain call on a live swap chain.
            let refused = match unsafe { self.chain.SetFullscreenState(true, None) } {
                Ok(()) if self.resized() && self.play(SETTLED).is_none() => return true,
                Ok(()) => "not kept".to_owned(),
                Err(e) => e.to_string(),
            };
            if since.elapsed() > Duration::from_secs(6) {
                println!("no trial: Windows does not give the screen ({refused})");
                return false;
            }
            to_the_front(self.hwnd);
            self.play(Duration::from_millis(100));
        }
    }

    /// The pictures at the size of the new mode, as a game must after a change.
    fn resized(&self) -> bool {
        // SAFETY: nothing holds the buffers: this game draws nothing in them.
        unsafe { self.chain.ResizeBuffers(0, 0, 0, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH) }
            .is_ok()
    }

    fn has_the_screen(&self) -> bool {
        let mut full = false.into();
        // SAFETY: a valid out-pointer, a live window.
        unsafe {
            self.chain.GetFullscreenState(Some(&raw mut full), None).is_ok()
                && full.as_bool()
                && !IsIconic(self.hwnd).as_bool()
        }
    }

    /// Draws for `time`, as a game's loop; when it lost the screen, if it did.
    fn play(&self, time: Duration) -> Option<Duration> {
        let since = Instant::now();
        let mut lost = None;
        while since.elapsed() < time {
            let mut msg = MSG::default();
            // SAFETY: the message loop of this thread, then a plain call on a live swap chain.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                let _ = self.chain.Present(1, DXGI_PRESENT(0));
            }
            if lost.is_none() && !self.has_the_screen() {
                lost = Some(since.elapsed());
            }
        }
        lost
    }
}

/// Brings `hwnd` in front, through the thread of the window in front when Windows refuses it directly.
fn to_the_front(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain calls; the threads are detached again before returning.
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return;
        }
        let (me, front) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
        let attached = AttachThreadInput(me, front, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, front, false);
        }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        // SAFETY: a swap chain must leave full screen before it goes; the window is this thread's.
        unsafe {
            let _ = self.chain.SetFullscreenState(false, None);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// `card <main|other|long|none>`: one card, in a process of its own as Vixeeny's are; `long`: on the main screen until
/// killed; `none`: the process alone.
fn card(main: bool, lifetime_ms: u32, over_game: bool) {
    let monitors = vixeeny_platform::monitors().unwrap();
    let Some(monitor) = monitors.iter().find(|m| m.primary == main) else {
        return;
    };
    let toasts = Toasts::new().unwrap();
    let content =
        ToastContent { heading: "Vixeeny".into(), body: "Test".into(), lifetime_ms, over_game, ..Default::default() };
    toasts.show(&content, monitor.work, monitor.dpi, true, |_| {}).unwrap();
    vixeeny_overlay::popup::pump_while(|| !toasts.is_empty());
}

/// `window <kind>`: a magenta window at the place of a card. It shows once a line comes on the standard input; the
/// `early` kinds are there before, invisible, and only become opaque then.
fn window(kind: &str) {
    use windows::Win32::Foundation::{COLORREF, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, HWND_TOPMOST, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: the arguments as received.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    let spot = card_spot();
    let early = kind.starts_with("early");
    let create = || {
        let layered = kind == "layered" || early;
        let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if !matches!(kind, "solid" | "excluded") {
            ex |= WS_EX_TRANSPARENT;
        }
        if layered {
            ex |= WS_EX_LAYERED;
        }
        // SAFETY: plain creation calls on this thread.
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hbrBackground: CreateSolidBrush(COLORREF(0x00ff_00ff)),
                lpszClassName: w!("Card"),
                ..Default::default()
            };
            RegisterClassW(&raw const class);
            let (x, y, w, h) = (spot.x, spot.y, spot.width as i32, spot.height as i32);
            let hwnd = CreateWindowExW(ex, w!("Card"), w!(""), WS_POPUP, x, y, w, h, None, None, None, None).unwrap();
            if kind == "excluded" {
                use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).unwrap();
            }
            if layered {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), if early { 0 } else { 255 }, LWA_ALPHA).unwrap();
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        }
    };
    let hwnd = early.then(create);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = tx.send(());
    });
    let mut shown = None;
    loop {
        let mut msg = MSG::default();
        // SAFETY: the message loop of this thread; calls on its own window.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            if shown.is_none() && rx.try_recv().is_ok() {
                let hwnd = hwnd.unwrap_or_else(create);
                if early {
                    SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).unwrap();
                }
                if kind == "early-raised" {
                    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                    SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags).unwrap();
                }
                shown = Some(Instant::now());
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Where the cards of `window` go: the bottom right of the main screen.
fn card_spot() -> vixeeny_platform::PhysicalRect {
    let main = vixeeny_platform::monitors().unwrap().into_iter().find(|m| m.primary).unwrap().rect;
    let (right, bottom) = (main.x + main.width as i32, main.y + main.height as i32);
    vixeeny_platform::PhysicalRect::new(right - 420, bottom - 200, 380, 140)
}

/// Whether the main screen shows the magenta window.
fn seen() -> String {
    use vixeeny_capture::{CaptureOptions, CaptureTarget, Capturer, WgcBackend};
    let monitors = vixeeny_platform::monitors().unwrap();
    let main = monitors.iter().find(|m| m.primary).unwrap().clone();
    let spot = card_spot();
    let mut capturer = Capturer::new(Box::new(WgcBackend::new().unwrap()), monitors);
    match capturer.grab(&CaptureTarget::Monitor(main.id), CaptureOptions { show_cursor: false, tonemap: None }) {
        Ok(frame) => {
            let (x, y) = ((spot.x - main.rect.x + 190) as usize, (spot.y - main.rect.y + 70) as usize);
            let at = y * frame.stride + x * 4;
            let px = &frame.data[at..at + 3];
            if px[0] > 200 && px[1] < 60 && px[2] > 200 { "SEEN".into() } else { format!("not seen {px:?}") }
        }
        Err(e) => format!("no picture: {e}"),
    }
}

/// `kinds`: which windows show over a game without taking its screen.
fn kinds() {
    use std::io::Write;
    let all = [
        (false, false, &["plain", "solid"][..]),
        (false, true, &["plain", "solid", "card", "card-through"]),
        (true, true, &["plain", "solid", "card", "card-through"]),
    ];
    for (flip, exclusive, kinds) in all {
        println!("== {} game, exclusive {exclusive}", if flip { "recent (flip)" } else { "older (blt)" });
        let game = Game::new(flip);
        for &kind in kinds {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(if kind == "card" {
                    ["card", "wait"]
                } else if kind == "card-through" {
                    ["card", "through"]
                } else {
                    ["window", kind]
                })
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let _ = game.play(Duration::from_millis(400));
            if !exclusive || game.take_the_screen() {
                let told = vixeeny_platform::games::exclusive_full_screen();
                child.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
                let lost = game.play(Duration::from_millis(1000));
                let look = std::thread::spawn(seen);
                let later = game.play(Duration::from_millis(1200));
                // SAFETY: plain calls.
                let (front, small) = unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
                    (GetForegroundWindow() == game.hwnd, IsIconic(game.hwnd).as_bool())
                };
                println!(
                    "{kind:13} {}; {}; told {told}, in front {front}, minimized {small}",
                    verdict(lost.or(later)),
                    look.join().unwrap()
                );
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn verdict(lost: Option<Duration>) -> String {
    lost.map_or_else(|| "kept the screen".into(), |after| format!("LOST the screen after {} ms", after.as_millis()))
}

fn main() {
    vixeeny_platform::ensure_dpi_aware();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "card") {
        return match args.get(1).map(String::as_str) {
            Some("main") => card(true, 0, false),
            Some("wait" | "through") => {
                let _ = std::io::stdin().read_line(&mut String::new());
                card(true, 0, args.get(1).is_some_and(|a| a == "through"));
            }
            Some("long") => card(true, 20_000, false),
            Some("other") => card(false, 0, false),
            _ => {}
        };
    }
    match args.first().map(String::as_str) {
        Some("window") => return window(&args[1]),
        Some("kinds") => return kinds(),
        _ => {}
    }
    let spawn = |place: &str| {
        std::process::Command::new(std::env::current_exe().unwrap()).args(["card", place]).spawn().unwrap()
    };
    let exclusive = vixeeny_platform::games::exclusive_full_screen;

    let game = Game::new(false);
    let two_screens = vixeeny_platform::monitors().unwrap().len() > 1;
    let trials =
        [("none", "a process without a card"), ("other", "card on another screen"), ("main", "card over the game")];
    for (place, what) in trials.into_iter().filter(|(place, _)| *place != "other" || two_screens) {
        // Each trial starts with the screen.
        if !game.take_the_screen() {
            return;
        }
        let told = exclusive();
        let mut child = spawn(place);
        println!("{what}: {} (Windows told of the full screen: {told})", verdict(game.play(WATCHED)));
        let _ = child.wait();
    }
    drop(game);

    // The card first, then the game takes the screen while the card is there; without a card, for comparison.
    for place in ["none", "long"].repeat(2) {
        let game = Game::new(false);
        let mut child = spawn(place);
        let _ = game.play(Duration::from_millis(1000));
        if game.take_the_screen() {
            println!("game starting, card {place}: {}", verdict(game.play(Duration::from_millis(1500))));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
