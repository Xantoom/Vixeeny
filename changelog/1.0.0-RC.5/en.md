Fifth release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Settings

- Tuned default encoding settings across image (JPEG 85, AVIF 75, JPEG XL effort 5), video (sharper balanced/performance quality presets) and audio (192 kbit/s, AAC in MP4 for Windows Media Player and editor compatibility, Opus in MKV/WebM). Existing configs only migrate values still on their former defaults.
- Fixed the live microphone level meter in Settings (Recording and Replay) and made Reset page reset hidden/collapsed settings too.

## Interface

- Pinned screenshots now keep their exact colours and show a close button placed around the pin on hover.
- Fixed dark-mode contrast, narrow-window overlaps, text clipping, tooltips and scroll behavior across the video editor, Settings, side strip, notifications and zone editor.
- Stopped unnecessary redraws and background timers when the recording widget is hidden or the mouse moves without changing hover state.

## Performance

- Parallelised image, HDR, backdrop blur and scrolling-capture pipelines and eliminated redundant full-frame copies (up to 66–100 MB per 4K HDR frame).
- Decoupled audio capture and disk I/O from the live encoding path and offloaded notification/pin pipe writes to background threads.

## Fixes

- Fixed concurrent disk replay segment corruption under Windows, scrolling capture recovery after a jump, early pause handling, WASAPI undated-packet silence and game-window hook cleanup.
- Fixed multiple resource leaks (WinRT capture pools, `uxtheme.dll`, DirectWrite font loader, overlay windows) and update-state race conditions.
