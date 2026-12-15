Ninth release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Replay and recording

- Replay now detects windowed games (including listed games behind an anti-cheat), parks a closed game's buffer on disk for up to 5 minutes so it can still be saved or seamlessly prepended if the game reopens, and adds a multi-game option.
- Recording now matches the exact frame rate shown in Settings, ends cleanly when a recorded window closes, and keeps audio in sync after an early pause.

## Performance and memory

- Lowered peak RAM and GPU copies across scrolling capture (contiguous row storage), HDR recording (zero-copy GPU input when shader-readable), HDR PNG/image encoding, and downscaling.
- Faster startup and update checks: lazy Inter font loading, cached wallpaper and DirectWrite typography, fast-path `config.toml` parsing, HTTP/TLS pool reuse with ETag checks, and native Windows file dialogs.
- Fixed window and VRAM leaks when closing the Settings and What's New windows.

## Fixes

- Scrolling capture: fixed high-refresh monitors starving capture, improved wide stitch matching, coalesced live previews, and ensured the capture panel is destroyed when done.
- Editor and overlay: suppressed native DWM ghost caption buttons, kept typed text on right-click and hover states after dialogs, improved ellipse hit-testing, fixed video trimmer handles and immediate closing, and recovered notifications after a GPU reset.
- Stability and updates: auto-restart up to 3 times on crash before offering to open the data folder, never overwrite settings saved by a newer version, never mark a partially unpacked update as ready, and prevent rollback from restoring an older update over the running version.
