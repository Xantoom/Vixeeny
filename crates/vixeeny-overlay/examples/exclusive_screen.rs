// SPDX-License-Identifier: GPL-3.0-or-later
//! What a notification does to a program in exclusive full screen, for real: a black window takes the main screen, a
//! card shows, and the window says whether it kept the screen. Takes the screen for some 15 seconds:
//! `cargo run -p vixeeny-overlay --example exclusive_screen`.
#![allow(clippy::expect_used, clippy::unwrap_used, reason = "a developer tool: any failure ends it")]

use std::time::{Duration, Instant};

use vixeeny_overlay::toast::{ToastContent, Toasts};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDeviceAndSwapChain,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISwapChain,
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
    fn new() -> Self {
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
                BufferCount: 1,
                OutputWindow: hwnd,
                Windowed: true.into(),
                SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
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
                Ok(()) if self.play(SETTLED).is_none() => return true,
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
fn card(main: bool, lifetime_ms: u32) {
    let monitors = vixeeny_platform::monitors().unwrap();
    let Some(monitor) = monitors.iter().find(|m| m.primary == main) else {
        return;
    };
    let toasts = Toasts::new().unwrap();
    let content = ToastContent { heading: "Vixeeny".into(), body: "Test".into(), lifetime_ms, ..Default::default() };
    toasts.show(&content, monitor.work, monitor.dpi, true, |_| {}).unwrap();
    vixeeny_overlay::popup::pump_while(|| !toasts.is_empty());
}

fn verdict(lost: Option<Duration>) -> String {
    lost.map_or_else(|| "kept the screen".into(), |after| format!("LOST the screen after {} ms", after.as_millis()))
}

fn main() {
    vixeeny_platform::ensure_dpi_aware();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "card") {
        return match args.get(1).map(String::as_str) {
            Some("main") => card(true, 0),
            Some("long") => card(true, 20_000),
            Some("other") => card(false, 0),
            _ => {}
        };
    }
    let spawn = |place: &str| {
        std::process::Command::new(std::env::current_exe().unwrap()).args(["card", place]).spawn().unwrap()
    };
    let exclusive = vixeeny_platform::games::exclusive_full_screen;

    let game = Game::new();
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
        let game = Game::new();
        let mut child = spawn(place);
        let _ = game.play(Duration::from_millis(1000));
        if game.take_the_screen() {
            println!("game starting, card {place}: {}", verdict(game.play(Duration::from_millis(1500))));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
