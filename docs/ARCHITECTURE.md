# Architecture

This page is the map of the code. Vixeeny is a Windows program (10 and 11, x64).

## Two programs

```
Vixeeny.exe (always on)                         vixeeny-app.exe (on demand)
  tray icon, global shortcuts, IPC server  ←──→  captures, editor, recording, settings…
  no FFmpeg; freezes the screens                  started by Vixeeny.exe for an action,
  idles at 0 % CPU and about 55 MB                exits after `app_idle_exit_seconds`
```

`Vixeeny.exe` is small so that being resident costs little; everything heavy lives in the app,
which it starts when a shortcut fires and which exits when idle. Nearly all of its memory is the
Direct3D device it keeps to freeze the screens the moment a zone capture is pressed, and to take
them for a full-screen one (making one takes over 100 ms); the driver's memory for the frozen
screens is given back once they go. They talk over a named pipe
with length-prefixed `postcard` messages (`vixeeny-common::ipc`). The pipe is named after the
user's SID and only that user and the system may open it; a client checks that the process
behind it runs as the same user before it writes anything. Binding the pipe is also the
single-instance lock. Some work runs in processes of their own, all `vixeeny-app.exe` with a
flag: the settings window (`--settings`), the recording pill (`--widget`), toasts (`--toast`),
the hardware probe (`--probe`) and updates (`--update`). Both programs use the Windows
subsystem: no console window ever shows. Every window carries the same AppUserModelID
(`Xantoom.Vixeeny`), so the taskbar and Task Manager show them as "Vixeeny".

The daemon's logic is a pure state machine (`core.rs`: `Event` → `Effect`) driven by a small
runtime (`runtime.rs`); the platform layer (`platform/`) is a message-only window, the tray
(`tray-icon`) and `RegisterHotKey` (`global-hotkey`).

## Crates

| Crate | Role | OS code |
|---|---|---|
| `vixeeny-common` | config (`config.toml`), IPC, hotkey parsing, i18n table, paths, naming | no |
| `vixeeny-platform` | monitors/DPI, windows, clipboard, notifications | yes |
| `vixeeny-capture` | still and video capture through Windows.Graphics.Capture | yes |
| `vixeeny-audio` | WASAPI sources (loopback, microphones, per process), the time-driven `Mixer` | yes |
| `vixeeny-encode` | codec registry (`codecs/registry.toml`), validation, hardware probe, recorder, replay ring, denoiser | FFmpeg |
| `vixeeny-image` | PNG/JPEG (jpegli)/WebP/AVIF/JPEG XL encode and decode, HDR → SDR tone mapping | no |
| `vixeeny-editor` | the annotation model (tools, undo/redo, rendering) | no |
| `vixeeny-stitch` | scrolling-capture assembly | no |
| `vixeeny-settings` | the settings model: pages, rows, validation, reset | no |
| `vixeeny-overlay` | every native window (Direct2D and DirectComposition): zone editor, side strip, notifications, recording widget, settings, What's New | yes |
| `vixeeny-updater` | release check, download with progress, minisign verification, file swap with rollback | no |
| `vixeeny-app`, `vixeeny-daemon` | the two programs | yes |
| `xtask` | `build-native`, `dist`, `icons`, `verify-registry`, `bench-idle`, `symbolize` | no |

Rule of thumb: logic that can be pure is pure and tested without a display, a GPU or an OS (the
editor, the stitcher, the settings, the mixer, the replay ring, the codec rules); the OS crates
are thin and have fakes (`FakeBackend`, `FakeAudioSource`, fake adapters for the probe). The
windows are drawn off-screen in the `vixeeny-overlay` tests.

## Capture and recording

- **Images**: a `StillBackend` grabs a monitor, a window or a region into a `CpuFrame` (BGRA).
  The `Capturer` stitches monitors and applies the HDR tone mapper. The capture shortcut freezes
  every screen at once: one overlay window per monitor shows the screen as it was and dims it,
  then the editor works on that image. A full-screen capture uses the screens the daemon took
  at the press, shown nowhere, so it holds that moment however long the app takes to start.
- **Video**: Windows.Graphics.Capture delivers frames with master-clock timestamps; the
  `Recorder` (`vixeeny-encode`) converts, encodes and muxes on its own threads, with constant or
  variable frame rate, pause, splitting on key frames and a crash-safe MP4. Frames can stay on
  the GPU (D3D11 → NVENC/AMF). From an HDR screen they stay scRGB half floats there, and shaders
  write either BT.2020 / PQ for HDR10 or the SDR picture through the same tone curve as the
  screenshots (`vixeeny-common::colour`), as the video editor's preview does.
- **Audio**: every source delivers 48 kHz float chunks; one `Mixer` per track puts them on the
  master clock (gaps become silence, drift is corrected), then the recorder encodes the track.
- **Replay buffer**: the same pipeline writes encoded packets into a ring cut by key frames;
  saving takes the ring's last seconds on the recording thread and remuxes them on a thread of
  its own. When the game's window closes, the replay pauses and keeps its seconds until the
  game shows its next window or ends.

## Updates

`Vixeeny.exe` starts `vixeeny-app --update background` when it starts, after each wake from sleep and
when the computer gets a new network address (events Windows reports; no timer). That process asks
GitHub for the latest release, at most every 12 hours: first `latest.json` from the release's files
(GitHub's download servers, without the API's limit of 60 requests an hour), else the API. When
automatic updates are on, it downloads the portable archive into `.update-download` (a download cut
short goes on from there), checks it against its minisign signature, which must name the archive of
that version, unpacks it into `.update-staged`, and installs it at the next start; otherwise it
shows a toast once. Settings → About shows the same steps with a progress bar and a restart button,
and the notes of the version offered.

What changed in a version (`changelog/<version>/en.md` and `fr.md`) is built into its programs
(`vixeeny-updater::changelog`): the window after an update and Settings → About show it at once, in
the user's language, without the network.

Installing writes a journal of every move into `.update-backup`, renames the running files there
(Windows allows renaming a running program), moves the new ones in, restarts `Vixeeny.exe` only,
and puts the old files back if the new version ends without answering, or stays silent for 3 minutes; every failure
starts the previous version again. An install cut short (power cut) is undone from the journal
at the next start. A version that failed is not installed again by itself. A recording in
progress delays the restart until it ends. The installer stops Vixeeny the same way
(`vixeeny-app --update quit`) before it replaces or removes files. The new version writes its
number into Windows' installed apps as it starts (the entry the installer made).

## Files and data

Settings: `config.toml` (versioned; keys Vixeeny does not know are dropped when it writes the file). Logs, the hardware-probe cache and the
update state sit next to it (`vixeeny-common::paths`); a `portable.flag` next to the executables
keeps everything in a `data` folder. Nothing is sent anywhere except the GitHub release check.

## Packaging

`cargo xtask dist` gathers the programs, the FFmpeg DLLs and the licences into `dist/stage` and
writes the update archive and the portable archive; Inno Setup (`packaging/windows/vixeeny.iss`)
builds the installer. Releases are built by `.github/workflows/release.yml`; the
portable archive is signed with minisign and the public key is embedded in `vixeeny-updater`.

The programs ship without debug information. A release build writes the linker's map of each
program (the function at each address); `dist` puts them in `Vixeeny-<version>-symbols.zip`, kept
with the release, and `cargo xtask symbolize` names the addresses of a crash note with it.
