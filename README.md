<div align="center">

<img src="packaging/icons/vixeeny-256.png" width="96" alt="">

# Vixeeny

**Screenshots, screen recording and instant replay for Windows.**<br>
One small native app, free and open source.

[![Latest release](https://img.shields.io/github/v/release/Xantoom/Vixeeny?style=flat&label=release&labelColor=18181b&color=0a84ff&logo=github&logoColor=white)](https://github.com/Xantoom/Vixeeny/releases/latest)
[![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%C2%B7%2011-0a84ff?style=flat&labelColor=18181b)](#install)
[![License](https://img.shields.io/github/license/Xantoom/Vixeeny?style=flat&label=license&labelColor=18181b&color=0a84ff)](LICENSE)

[**Download**](https://github.com/Xantoom/Vixeeny/releases/latest) · [Features](#features) · [Shortcuts](#shortcuts) · [Limitations](docs/LIMITATIONS.md) · [Contribute](CONTRIBUTING.md)

<br>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/settings-light.png">
  <img src="docs/images/settings-dark.png" width="760" alt="The Shortcuts page of the Vixeeny settings: one shortcut for each kind of capture">
</picture>

</div>

<br>

Vixeeny waits in the system tray until you press a shortcut. Press `PRINT SCREEN`, drag over a part of the
screen, annotate it if you want to, then copy or save it. Another shortcut records the screen, and another
saves the last minutes of your game.

## Features

### Take a screenshot

- Capture a region, a window, a screen, all screens, or **a whole page while it scrolls**.
- Draw on it right away: arrows, shapes, text, highlighter, numbered steps, blur and pixelation.
- **Copy the text** of any region, or **pin** a region above your other windows.
- Save as PNG, JPEG, WebP, AVIF or JPEG XL, with HDR kept or converted to SDR.

### Record the screen

- Record a screen, a window or a region, encoded by your graphics card (NVIDIA, AMD or Intel) or by the processor.
- Choose H.264, HEVC, VP9 or AV1, depending on what your hardware supports.
- Keep the game, the microphone and other programs on **separate audio tracks**.

### Save what just happened

- Turn the replay on, and Vixeeny keeps the last moments of your games, from 5 seconds to 30 minutes.
  One shortcut saves them. The replay needs a hardware encoder.
- Trim the clip in the built-in editor, then export it for Discord, YouTube, TikTok and others, or as a GIF.
- Files are sorted into one folder per game.

## Install

Download one of these from the [latest release](https://github.com/Xantoom/Vixeeny/releases/latest):

| File | For |
| --- | --- |
| `Vixeeny-<version>-setup.exe` | Most people: the installer |
| `Vixeeny-<version>-windows-x64-portable.zip` | Running it from a folder, without installing |

The installer offers two choices:

- **All accounts on this PC** (the default) asks for administrator rights once. Shortcuts and captures then also
  work in programs started as administrator, such as some games.
- **My account only** needs no administrator rights. You can switch later in Settings → General.

> [!NOTE]
> Vixeeny has no paid signing certificate, so SmartScreen may warn you the first time: choose
> **More info → Run anyway**. If Smart App Control is on, Windows blocks Vixeeny without that choice:
> see [Limitations](docs/LIMITATIONS.md#not-signed-with-a-certificate).

Vixeeny updates itself. Each update is checked against a [signature](packaging/minisign.pub) before it is installed,
and the previous version comes back if the new one fails to start.

## Shortcuts

These are the defaults for the main actions. You can change them all in Settings → Shortcuts.

| Action | Shortcut |
| --- | --- |
| Capture a region | `PRINT SCREEN` |
| Capture a window | `ALT + PRINT SCREEN` |
| Capture the screen | `CTRL + PRINT SCREEN` |
| Scrolling capture | `SHIFT + PRINT SCREEN` |
| Copy the text of a region | `CTRL + ALT + PRINT SCREEN` |
| Pin a region | `CTRL + SHIFT + F8` |
| Start or stop recording | `CTRL + F9` |
| Turn the replay on or off | `CTRL + SHIFT + F11` |
| Save the replay | `CTRL + F11` |
| Open the side bar | `CTRL + F8` |

## Help and contributing

Something wrong? **Settings → About → Report a problem** prepares a report with your system information and the logs.
Nothing is sent until you press **Send**: see [Privacy](https://xantoom.dev/en/privacy/#vixeeny).
You can also [open an issue](https://github.com/Xantoom/Vixeeny/issues) to suggest an idea.

Vixeeny is written in Rust, with a native Direct2D interface and FFmpeg for video. To build it or send a change,
start with [CONTRIBUTING.md](CONTRIBUTING.md). To add a language, see [TRANSLATING.md](docs/TRANSLATING.md).

## License

[GPL-3.0-or-later](LICENSE). The licences of the bundled libraries are in `THIRD-PARTY-LICENSES.txt`, inside every
package.
