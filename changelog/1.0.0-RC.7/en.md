Seventh release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Capture & Encoding

- Window capture (image and video): press `Tab` while hovering a window to switch between the full window, its client area (without title bar) and the web page content in browsers.
- Lighter hardware presets for Replay and Balanced AV1 on NVIDIA, AMD and Intel, reducing GPU encoder load while gaming without affecting lossless replay cuts.
- Faster default lossless WebP encoding, and automatic PNG fallback when a tall scrolling capture exceeds the selected format's dimension limit.
- Fixed `Ctrl+A` in zone capture when Windows did not give keyboard focus to the overlay right away or while dragging.

## Settings & Notifications

- Save folders now display their full resolved path, default to `Screens`, `Records` and `Replays`, offer to move existing files when changed, and automatically delete the old folder if it is empty.
- Added a notification display duration slider (1 to 10 seconds), and turned off "Replay off" notifications by default.
- Fixed truncated labels in dropdown menus (such as encoder and preset lists).
- Improved the About tab hardware icons (RAM, drive and GPU) and moved the "Open logs folder" button directly into the logs card.
- Settings now open inside the monitor work area on smaller screens and high DPI scales.

## Updates & Fixes

- Much faster update downloads using parallel streams, automatic cleanup of leftover files from older versions, and the changelog stays visible while checking or downloading.
- Updates now re-check and disable Windows' Snipping Tool Print Screen shortcut when Vixeeny uses Print Screen.
- Hardened IPC, updater HTTPS-only downloads, icon loading and file reveal, and fixed GPU/HDR/D2D edge cases and memory leaks.
