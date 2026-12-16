// SPDX-License-Identifier: GPL-3.0-or-later
//! Print Screen flow: freeze every screen, let the user pick a zone and annotate it, then copy, save or close. The
//! capture happens before the first window exists, so the frozen image never contains the editor.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;
use vixeeny_capture::freeze::Rows;
use vixeeny_capture::{CaptureOptions, CaptureTarget, Capturer, HdrCapture, HdrFrame};
use vixeeny_common::config::Config;
use vixeeny_common::ipc::{ActionId, Frozen};
use vixeeny_editor::{Command, Rect, RgbaImage, Session};
use vixeeny_image::{Bgra, ImageFormat};
use vixeeny_platform::{HdrInfo, MonitorInfo};

use crate::still::{self, Destination, Snapshot};

/// Returns tightly packed BGRA (zero-copy when already native BGRA; in-place swap otherwise).
fn to_bgra(img: RgbaImage) -> Vec<u8> {
    img.into_bgra()
}

fn clipboard_pixels(img: RgbaImage, scale: u8) -> (u32, u32, Vec<u8>) {
    let (w, h) = (img.width, img.height);
    let bytes = to_bgra(img);
    vixeeny_image::scale::downscale_bgra(&Bgra::new(w, h, w as usize * 4, &bytes), scale).unwrap_or((w, h, bytes))
}

/// Copies the editor's picture under the name it would be saved under.
fn copy_to_clipboard(config: &Config, snap: &Snapshot, action: ActionId, img: RgbaImage) -> anyhow::Result<()> {
    let now = vixeeny_platform::local_time();
    let dest = Destination {
        dir: std::path::Path::new(""),
        keep_copy: false,
        template: config.image_template(action),
        per_app_subfolder: false,
        use_foreground_app: true,
        app_names: &config.paths.app_names,
        now: &now,
        after_save: None,
    };
    let settings = config.image.for_action(action);
    let (width, height, bgra) = clipboard_pixels(img, settings.scale);
    let name = still::file_stem(action, snap, &dest, &vixeeny_platform::exe_metadata, (width, height));
    copy_bgra(&settings, &Bgra::new(width, height, width as usize * 4, &bgra), None, &name)
}

pub use crate::clipboard::copy_bgra;

fn save(
    config: &Config,
    snap: &Snapshot,
    action: ActionId,
    img: RgbaImage,
    hdr: Option<&HdrCapture>,
    chosen: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    let (width, height) = (img.width, img.height);
    let bgra = to_bgra(img);
    let bitmap = Bgra::new(width, height, width as usize * 4, &bgra);
    save_bgra(config, snap, action, &bitmap, hdr, chosen)
}

/// The exported zone as HDR: the screens' light where the annotations left the picture untouched, the rest
/// (annotations, and what they blur or cover) at SDR white.
fn annotated_hdr(session: &Session, exported: &RgbaImage, desktop: &HdrCapture) -> Option<HdrCapture> {
    use vixeeny_common::colour::srgb_decode;

    let base = session.base();
    let (bw, bh) = (base.width as usize, base.height as usize);
    let r = vixeeny_editor::effects::Region::clamp(&session.zone()?, bw, bh)?;
    let same_size = (desktop.frame.width, desktop.frame.height) == (base.width, base.height)
        && (r.w, r.h) == (exported.width as usize, exported.height as usize);
    if !same_size {
        return None;
    }
    let untouched = session.untouched()?;
    let gain = desktop.info.sdr_white_nits / 80.0;
    // Annotation channels are bytes: decode each possible value once, rather than evaluating the transfer function
    // three times for every changed pixel of a large selection.
    let linear: [f32; 256] = std::array::from_fn(|v| srgb_decode(v as f32 / 255.0) * gain);
    let mut rgba = Vec::with_capacity(r.w * r.h * 4);
    for y in 0..r.h {
        for x in 0..r.w {
            let b = ((r.y + y) * bw + r.x + x) * 4;
            let eo = (y * r.w + x) * 4;
            let shown = exported.rgb_at(eo);
            if untouched[y * r.w + x] && shown == base.rgb_at(b) {
                rgba.extend_from_slice(&desktop.frame.rgba[b..b + 4]);
            } else {
                let c = |v: u8| linear[usize::from(v)];
                rgba.extend_from_slice(&[c(shown[0]), c(shown[1]), c(shown[2]), 1.0]);
            }
        }
    }
    Some(HdrCapture { frame: HdrFrame { width: r.w as u32, height: r.h as u32, rgba }, info: desktop.info })
}

/// Close, copy, save and save-as, shared by every editor. `Some(close)` when `command` is one of them (`close`: the
/// overlay should go away), `None` otherwise. `hdr`: the editor's picture as HDR, when HDR is kept.
pub fn output_command(
    config: &Config,
    snapshot: &Snapshot,
    action: ActionId,
    command: Command,
    session: &Session,
    hdr: Option<&HdrCapture>,
    origin: Option<(i32, i32)>,
) -> Option<bool> {
    match command {
        Command::Close => Some(true),
        Command::Copy => {
            let img = session.export()?;
            // The picture is in hand: the editor goes while it is encoded.
            vixeeny_overlay::step_aside();
            let result = if config.image.for_action(action).keep_copy {
                let mut saving = config.clone();
                saving.image.get_mut(vixeeny_common::config::ImageKind::for_action(action)).copy_to_clipboard = true;
                let hdr = hdr.and_then(|desktop| annotated_hdr(session, &img, desktop));
                save(&saving, snapshot, action, img, hdr.as_ref(), None).map(|_| ())
            } else {
                copy_to_clipboard(config, snapshot, action, img)
            };
            Some(match result {
                Ok(()) => true,
                Err(e) => {
                    tracing::error!("clipboard: {e:#}");
                    tell_failure(config, &e);
                    false
                }
            })
        }
        Command::CopyText => {
            let img = session.export()?;
            vixeeny_overlay::step_aside();
            Some(copy_text(config, img))
        }
        Command::Save | Command::SaveAs => {
            let img = session.export()?;
            let chosen = if command == Command::SaveAs {
                match save_as_dialog(config, action) {
                    Some(path) => Some(path),
                    None => return Some(false), // cancelled: stay in the editor
                }
            } else {
                None
            };
            vixeeny_overlay::step_aside();
            let hdr = hdr.and_then(|desktop| annotated_hdr(session, &img, desktop));
            let mut saving = config.clone();
            saving.image.get_mut(vixeeny_common::config::ImageKind::for_action(action)).keep_copy = true;
            Some(match save(&saving, snapshot, action, img, hdr.as_ref(), chosen) {
                Ok(path) => {
                    tracing::debug!("saved {}", path.display());
                    true
                }
                Err(e) => {
                    tracing::error!("save failed: {e:#}");
                    tell_failure(config, &e);
                    false
                }
            })
        }
        Command::Pin => {
            let img = session.export()?;
            let zone = session.zone()?;
            let (ox, oy) = match origin {
                Some(origin) => origin,
                None => {
                    let desktop = vixeeny_platform::virtual_bounds(snapshot.monitors.iter().map(|m| &m.rect))?;
                    (desktop.x, desktop.y)
                }
            };
            let at = (ox + zone.x.round() as i32, oy + zone.y.round() as i32);
            vixeeny_overlay::step_aside();
            Some(match pin(img, at) {
                Ok(()) => true,
                Err(e) => {
                    tracing::error!("pin failed: {e:#}");
                    tell_failure(config, &e);
                    false
                }
            })
        }
        Command::Scroll => None,
    }
}

/// Shows `img` pinned at `at` in a process of its own (`--pin`), which outlives the editor. The pixels go through its
/// standard input on a background thread so the caller never blocks on the pipe buffer.
fn pin(img: RgbaImage, at: (i32, i32)) -> anyhow::Result<()> {
    use std::io::Write as _;
    vixeeny_platform::allow_foreground_handoff();
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .arg("--pin")
        .args([at.0.to_string(), at.1.to_string(), img.width.to_string(), img.height.to_string()])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .context("cannot start the pinned picture")?;
    let mut input = child.stdin.take().context("no pipe to the pinned picture")?;
    let bgra = to_bgra(img);
    std::thread::Builder::new()
        .name("pin-writer".into())
        .spawn(move || {
            if let Err(e) = input.write_all(&bgra) {
                tracing::warn!("pin writer: {e}");
            }
        })
        .context("cannot spawn pin writer")?;
    Ok(())
}

/// `--pin <x> <y> <width> <height>`, the BGRA pixels on the standard input: the picture pinned over the windows until
/// it is closed.
pub fn run_pin(config: &Config, args: &[String]) -> anyhow::Result<()> {
    use std::io::Read as _;
    let number = |i: usize| -> anyhow::Result<i64> {
        Ok(args.get(i).context("usage: --pin <x> <y> <width> <height>")?.parse()?)
    };
    let (x, y) = (i32::try_from(number(0)?)?, i32::try_from(number(1)?)?);
    let (width, height) = (u32::try_from(number(2)?)?, u32::try_from(number(3)?)?);
    let mut data = vec![0; width as usize * height as usize * 4];
    std::io::stdin().lock().read_exact(&mut data).context("reading the pixels")?;
    let img = RgbaImage::new_bgra(width, height, data).context("unexpected image size")?;
    vixeeny_platform::ensure_dpi_aware();
    let lang = crate::lang(&config.general.language);
    let menu = vixeeny_overlay::pin::Menu {
        copy: vixeeny_common::i18n::tr(vixeeny_common::i18n::Key::PinCopy, lang).to_owned(),
        close: vixeeny_common::i18n::tr(vixeeny_common::i18n::Key::PinClose, lang).to_owned(),
    };
    // Copied as a zone capture is.
    let settings = config.image.for_action(ActionId::CaptureRegion);
    let bgra = img.data.clone();
    let (w, h) = (img.width, img.height);
    let copy = move || {
        let image = Bgra::new(w, h, w as usize * 4, &bgra);
        if let Err(e) = copy_bgra(&settings, &image, None, "Vixeeny") {
            tracing::warn!("clipboard: {e:#}");
        }
    };
    vixeeny_overlay::pin::run(&img, (x, y), &menu, crate::dark(config), copy)
        .map_err(|e| anyhow::anyhow!("pinned picture: {e}"))
}

/// A card saying why the picture was not kept: the editor comes back without it.
fn tell_failure(config: &Config, e: &anyhow::Error) {
    use crate::toast::{Failed, Toast, notify};
    notify(config, &Toast::Failed(Failed::Capture, format!("{e:#}")));
}

/// Reads the text of `img` and puts it on the clipboard; a card says what was copied, or why nothing was.
fn copy_text(config: &Config, img: RgbaImage) -> bool {
    use crate::toast::{Failed, Toast, notify};
    use vixeeny_common::i18n::{Key, tr};
    use vixeeny_platform::ocr::{OcrError, recognize};

    let lang = crate::lang(&config.general.language);
    let (width, height) = (img.width, img.height);
    let toast = match recognize(width, height, &to_bgra(img)) {
        Ok(text) if text.trim().is_empty() => Toast::Failed(Failed::NoText, String::new()),
        Ok(text) => match vixeeny_platform::clipboard::copy_text(&text) {
            Ok(()) => Toast::TextCopied(text),
            Err(e) => Toast::Failed(Failed::Ocr, e.to_string()),
        },
        Err(OcrError::NoLanguage) => Toast::Failed(Failed::Ocr, tr(Key::ToastOcrNoLanguage, lang).to_owned()),
        Err(e) => {
            tracing::error!("{e}");
            Toast::Failed(Failed::Ocr, e.to_string())
        }
    };
    notify(config, &toast);
    matches!(toast, Toast::TextCopied(_))
}

/// Writes `bitmap` to the images folder (or to `chosen`, whose extension picks the format); `hdr`, the same picture as
/// HDR, is written instead when HDR is kept and the format can. It is then copied to the clipboard when the settings
/// say so.
pub fn save_bgra(
    config: &Config,
    snap: &Snapshot,
    action: ActionId,
    bitmap: &Bgra<'_>,
    hdr: Option<&HdrCapture>,
    chosen: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    let image_settings = &config.image.for_action(action);
    let (default_format, settings) = crate::image_output(image_settings);
    // Once saved, the image goes to the clipboard as well when the settings say so.
    let copy = |image: &Bgra<'_>, encoded: Option<still::Encoded<'_>>, name: &str| {
        crate::clipboard::after_save(image_settings, image, encoded, name)
    };
    let output = |format| still::Output {
        format,
        settings: &settings,
        keep_hdr: crate::keep_hdr(image_settings),
        backdrop: None,
        scale: image_settings.scale,
    };
    if let Some(path) = chosen {
        // "Save as": the extension picks the format.
        let format = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(ImageFormat::from_name)
            .filter(|f| f.available())
            .unwrap_or(default_format);
        let hdr = hdr.filter(|_| output(format).hdr());
        // The file is the clipboard's image when it is in the format of the settings; else the clipboard's is encoded
        // side by side with it.
        let same = hdr.is_none() && format == default_format;
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        // At the size of the settings, as a save in the images folder.
        let small = vixeeny_image::scale::downscale_bgra(bitmap, image_settings.scale);
        let bitmap = &small.as_ref().map_or(*bitmap, |(w, h, px)| Bgra::new(*w, *h, *w as usize * 4, px));
        let small_hdr = hdr.and_then(|h| still::scaled_hdr(h, image_settings.scale));
        let hdr = small_hdr.as_ref().or(hdr);
        return std::thread::scope(|scope| {
            if !same {
                scope.spawn(|| copy(bitmap, None, &name));
            }
            let bytes = match hdr {
                Some(hdr) => vixeeny_image::encode_hdr(format, &still::hdr_image(hdr), &settings)?,
                None => vixeeny_image::encode(format, bitmap, &settings)?,
            };
            still::write_atomic(&path, &bytes)?;
            if same {
                copy(bitmap, Some(still::Encoded { bytes: &bytes, file: Some(&path) }), &name)?;
            }
            Ok(path)
        });
    }
    let dir = if image_settings.keep_copy {
        vixeeny_common::paths::ready_dir(&config.paths.images, vixeeny_common::paths::DEFAULT_IMAGES)
            .context("cannot make the images folder")?
    } else {
        PathBuf::new()
    };
    let now = vixeeny_platform::local_time();
    let dest = Destination {
        dir: &dir,
        keep_copy: image_settings.keep_copy,
        template: config.image_template(action),
        per_app_subfolder: config.paths.per_app_subfolder.images,
        use_foreground_app: true,
        app_names: &config.paths.app_names,
        now: &now,
        after_save: Some(&copy),
    };
    let output = output(default_format);
    let metadata = &vixeeny_platform::exe_metadata;
    Ok(match hdr.filter(|_| output.hdr()) {
        Some(hdr) => still::save_hdr(action, snap, &dest, output, metadata, hdr)?,
        None => still::save_image(action, snap, &dest, output, metadata, bitmap)?,
    })
}

fn save_as_dialog(config: &Config, action: ActionId) -> Option<PathBuf> {
    let dir = vixeeny_common::paths::ready_dir(&config.paths.images, vixeeny_common::paths::DEFAULT_IMAGES);
    let mut owned: Vec<(String, &'static str)> =
        [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Avif, ImageFormat::Jxl]
            .into_iter()
            .filter(|f| f.available())
            .map(|f| (f.extension().to_uppercase(), f.extension()))
            .collect();
    let default = crate::image_output(&config.image.for_action(action)).0.extension();
    owned.sort_by_key(|(_, ext)| *ext != default);
    let filters: Vec<(&str, &str)> = owned.iter().map(|(l, e)| (l.as_str(), *e)).collect();
    // The overlay lowers its windows for the time of the dialog.
    vixeeny_platform::dialog::save_file("Vixeeny", dir.as_deref(), None, &filters)
}

/// What the zone is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Annotate, then copy or save (Print Screen).
    Editor,
    /// Pick the zone of a scrolling capture.
    Scroll,
    /// Pick the zone of a recording.
    Record,
    /// Copy the text of the zone drawn.
    Text,
    /// Pin the zone drawn over the windows.
    Pin,
}

/// The screens the daemon froze for this capture. They go once the editor covers them, or when this is dropped
/// (whatever happened).
struct Thaw(std::cell::RefCell<Option<Frozen>>);

impl Thaw {
    /// Removes the frozen screens once the compositor has shown what now covers them.
    fn release(&self) {
        if let Some(frozen) = self.0.borrow_mut().take() {
            std::thread::spawn(move || {
                vixeeny_platform::wait_for_composition();
                vixeeny_capture::freeze::release(&frozen);
            });
        }
    }
}

impl Drop for Thaw {
    fn drop(&mut self) {
        if let Some(frozen) = self.0.get_mut().take() {
            vixeeny_capture::freeze::release(&frozen);
        }
    }
}

/// The desktop from the frozen screens, laid out like the monitors, converted straight from the GPU's memory into the
/// editor's image (HDR screens tone-mapped). With `keep_hdr`, also the desktop as HDR when a screen shows HDR.
fn frozen_desktop(
    frozen: &Frozen,
    monitors: &[vixeeny_platform::MonitorInfo],
    bounds: vixeeny_platform::PhysicalRect,
    keep_hdr: bool,
) -> anyhow::Result<(RgbaImage, Option<HdrCapture>)> {
    let monitor_of = |s: &vixeeny_common::ipc::FrozenScreen| {
        monitors.iter().find(|m| (m.rect.x, m.rect.y, m.rect.width, m.rect.height) == (s.x, s.y, s.width, s.height))
    };
    anyhow::ensure!(
        frozen.screens.iter().all(|s| monitor_of(s).is_some()),
        "the monitors changed since the screens were frozen"
    );
    let row = bounds.width as usize * 4;
    let covered: u64 = monitors.iter().map(|m| u64::from(m.rect.width) * u64::from(m.rect.height)).sum();
    let mut data = if covered == u64::from(bounds.width) * u64::from(bounds.height) {
        vec![0; row * bounds.height as usize]
    } else {
        // Between monitors of different sizes: opaque black, as a capture shows it.
        [0, 0, 0, 255].repeat(bounds.width as usize * bounds.height as usize)
    };
    let reference = vixeeny_capture::reference(monitors).filter(|_| keep_hdr);
    let mut canvas = reference.map(|_| HdrFrame::new(bounds.width, bounds.height));
    let levels = |s: &vixeeny_common::ipc::FrozenScreen| {
        monitor_of(s).and_then(|m| m.hdr).unwrap_or(HdrInfo { sdr_white_nits: 80.0, peak_nits: 1000.0 })
    };
    // The HDR screens tone-mapped on the graphics card (the others are done here).
    let mut toned = Vec::new();
    let halves = canvas.is_some();
    vixeeny_capture::freeze::read_with(
        frozen,
        |s| Some(levels(s)),
        halves,
        |s, kind, rows, stride| {
            let at = (s.y - bounds.y) as usize * row + (s.x - bounds.x) as usize * 4;
            let size = (s.width as usize, s.height as usize);
            let (x, y) = ((s.x - bounds.x) as u32, (s.y - bounds.y) as u32);
            match kind {
                Rows::Bgra => {
                    vixeeny_editor::copy_bgra_rows(rows, stride, &mut data[at..], row, size);
                    if s.hdr {
                        toned.push(s.texture);
                    } else if let (Some(canvas), Some(reference)) = (&mut canvas, reference) {
                        let white = reference.sdr_white_nits;
                        canvas.put_bgra(x, y, (s.width, s.height), stride, rows, white);
                    }
                }
                Rows::Halves => {
                    let info = levels(s);
                    if let (Some(canvas), Some(reference)) = (&mut canvas, reference) {
                        let gain = reference.sdr_white_nits / info.sdr_white_nits.max(1.0);
                        canvas.put_halves(x, y, (s.width, s.height), stride, rows, gain);
                    }
                    if !toned.contains(&s.texture) {
                        let scrgb = vixeeny_capture::freeze::scrgb(s, rows, stride);
                        let bgra = crate::tonemap_hdr(&scrgb.rgba, &info);
                        vixeeny_editor::copy_bgra_rows(&bgra, size.0 * 4, &mut data[at..], row, size);
                    }
                }
            }
        },
    )?;
    // The editor draws with this device rather than making one more.
    if let Some(device) = vixeeny_capture::freeze::device(frozen.adapter) {
        vixeeny_overlay::gfx::offer_device(device);
    }
    let image = RgbaImage::new_bgra(bounds.width, bounds.height, data).context("unexpected image size")?;
    let hdr = canvas.zip(reference).map(|(frame, info)| HdrCapture { frame, info });
    Ok((image, hdr))
}

/// The screens followed live are pictured at most this often (60 times a second).
const LIVE_INTERVAL: std::time::Duration = std::time::Duration::from_micros(16_667);

/// A part of a monitor followed live (physical pixels).
struct LivePart {
    /// Where it is in the editor's image.
    at: (u32, u32),
    /// Where it is in the monitor's picture.
    from: (u32, u32),
    size: (u32, u32),
}

struct LiveStream {
    monitor: vixeeny_platform::MonitorId,
    part: LivePart,
    /// A static desktop may never send another frame when only the crop changes. Keep its latest full monitor. Dropped
    /// before the stream, so a retained pool frame does not delay pool shutdown.
    latest: Option<std::sync::Arc<std::sync::Mutex<vixeeny_capture::HeldFrame>>>,
    stream: vixeeny_capture::VideoStream,
    changed: bool,
}

/// WGC session shutdown may wait for an in-flight frame. Let the UI commit its transition without that wait.
fn retire_streams(streams: Vec<LiveStream>) {
    if !streams.is_empty()
        && let Err(e) = std::thread::Builder::new().name("live-stop".into()).spawn(move || drop(streams))
    {
        tracing::warn!("cannot retire live capture sessions in the background: {e}");
    }
}

/// The screens as they are now, for the editor shown live.
struct LiveScreens {
    monitors: Vec<MonitorInfo>,
    /// The top-left corner of the desktop: the editor's image starts there.
    origin: (i32, i32),
    keep_hdr: bool,
    show_cursor: bool,
    own_windows: bool,
    /// The HDR picture exported along (see [`output_command`]).
    hdr: std::rc::Rc<std::cell::RefCell<Option<HdrCapture>>>,
    /// Each monitor followed: where the part followed is in the editor's image, where it is in the monitor's picture,
    /// and its size.
    streams: std::cell::RefCell<Vec<LiveStream>>,
}

impl vixeeny_overlay::Screens for LiveScreens {
    fn grab(&self) -> Option<RgbaImage> {
        match grab_screens(&self.monitors, self.keep_hdr, self.show_cursor, self.own_windows) {
            Ok((picture, hdr)) => {
                *self.hdr.borrow_mut() = hdr;
                Some(picture)
            }
            Err(e) => {
                tracing::warn!("live screens not read: {e:#}");
                None
            }
        }
    }

    fn watch(
        &self,
        area: Option<(u32, u32, u32, u32)>,
        wake: vixeeny_overlay::Wake,
        device: &vixeeny_overlay::ID3D11Device,
    ) {
        let mut streams = self.streams.borrow_mut();
        let mut previous = std::mem::take(&mut *streams);
        let Some((x, y, w, h)) = area else {
            retire_streams(previous);
            return;
        };
        let (ox, oy) = self.origin;
        let area = vixeeny_platform::PhysicalRect { x: ox + x as i32, y: oy + y as i32, width: w, height: h };
        for monitor in &self.monitors {
            let Some(part) = monitor.rect.intersection(&area) else {
                continue;
            };
            let part = LivePart {
                at: ((part.x - ox) as u32, (part.y - oy) as u32),
                from: ((part.x - monitor.rect.x) as u32, (part.y - monitor.rect.y) as u32),
                size: (part.width, part.height),
            };
            // The stream captures the whole monitor. Moving/resizing the area on it only changes the crop.
            if let Some(i) = previous.iter().position(|s| s.monitor == monitor.id) {
                let mut stream = previous.swap_remove(i);
                stream.part = part;
                stream.changed = true;
                streams.push(stream);
                wake.wake();
                continue;
            }
            // The whole monitor is captured; only the part followed is copied, on the graphics card, by the editor.
            let target = vixeeny_capture::StreamTarget::Monitor(monitor.clone());
            let wake = wake.clone();
            match vixeeny_capture::VideoStream::start_held(
                &target,
                device.clone(),
                self.show_cursor,
                Some(LIVE_INTERVAL),
                Box::new(move || wake.wake()),
            ) {
                Ok(stream) => {
                    streams.push(LiveStream { monitor: monitor.id, part, stream, latest: None, changed: true })
                }
                Err(e) => tracing::warn!("live screens not followed: {e}"),
            }
        }
        retire_streams(previous);
    }

    fn take(&self) -> Vec<vixeeny_overlay::ScreenPart> {
        let mut parts = Vec::new();
        for stream in self.streams.borrow_mut().iter_mut() {
            // Only the newest picture waits.
            if let Some(frame) = stream.stream.take_held() {
                stream.latest = Some(std::sync::Arc::new(std::sync::Mutex::new(frame)));
                stream.changed = true;
            }
            if stream.changed
                && let Some(latest) = &stream.latest
            {
                let frame = latest.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let part = &stream.part;
                let (width, height) = (
                    part.size.0.min(frame.content.0.saturating_sub(part.from.0)),
                    part.size.1.min(frame.content.1.saturating_sub(part.from.1)),
                );
                if width == 0 || height == 0 {
                    continue;
                }
                parts.push(vixeeny_overlay::ScreenPart {
                    x: part.at.0,
                    y: part.at.1,
                    width,
                    height,
                    texture: frame.texture.clone(),
                    from: part.from,
                    keep: Box::new(latest.clone()),
                });
                stream.changed = false;
            }
        }
        parts
    }
}

/// A picture of every screen (HDR screens tone-mapped), and with `keep_hdr` the same as HDR; Vixeeny's own windows in
/// it as `own_windows` says.
fn grab_screens(
    monitors: &[MonitorInfo],
    keep_hdr: bool,
    show_cursor: bool,
    own_windows: bool,
) -> anyhow::Result<(RgbaImage, Option<HdrCapture>)> {
    vixeeny_platform::own_windows::while_captured(own_windows, || grab_all(monitors, keep_hdr, show_cursor))
}

fn grab_all(
    monitors: &[MonitorInfo],
    keep_hdr: bool,
    show_cursor: bool,
) -> anyhow::Result<(RgbaImage, Option<HdrCapture>)> {
    let mut backend = crate::capture_backend::Lent::take()?;
    // Assembled on the graphics card and read once, when no screen is HDR (nothing HDR to keep then).
    match if show_cursor {
        Err(vixeeny_capture::CaptureError::Unsupported)
    } else {
        backend.grab_desktop(monitors, |w, h, rows, stride| RgbaImage::from_bgra_native(w, h, stride, rows))
    } {
        Ok(base) => return Ok((base.context("unexpected capture buffer")?, None)),
        Err(vixeeny_capture::CaptureError::Unsupported) => {}
        Err(e) => return Err(e.into()),
    }
    let mut capturer = Capturer::new(&mut *backend, monitors.to_vec());
    let (frame, hdr) = if keep_hdr {
        capturer.grab_all_both(show_cursor, crate::tonemap_hdr)?
    } else {
        let options = CaptureOptions { show_cursor, tonemap: Some(crate::tonemap_hdr) };
        (capturer.grab(&CaptureTarget::AllMonitors, options)?, None)
    };
    let base = RgbaImage::from_bgra_native(frame.width, frame.height, frame.stride, &frame.data)
        .context("unexpected capture buffer")?;
    Ok((base, hdr))
}

/// A window of the zone editor while it is open.
static OPEN: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);

/// A zone capture's shortcut pressed again while the editor is open: it closes as Escape closes it, rather than opening
/// once more after it. False when no editor is open.
pub fn dismiss_open() -> bool {
    let open = *OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    open.map(vixeeny_overlay::close).is_some()
}

pub fn run(config: &Config, mode: Mode, frozen: Option<Frozen>) -> anyhow::Result<()> {
    match (mode, pick(config, mode, frozen)?) {
        (Mode::Scroll, Some((zone, snapshot))) => crate::scroll::run(config, snapshot, zone),
        _ => Ok(()),
    }
}

/// The zone of a recording, picked on the screens; `None` when the user gives up.
pub fn pick_zone(config: &Config) -> anyhow::Result<Option<vixeeny_platform::PhysicalRect>> {
    Ok(pick(config, Mode::Record, None)?.map(|(zone, _)| zone))
}

fn remembers_zone(command: Command, completed: bool) -> bool {
    completed && matches!(command, Command::Copy | Command::CopyText | Command::Save | Command::SaveAs)
}

#[test]
fn cancelled_and_failed_commands_leave_the_previous_zone_alone() {
    for command in [Command::Copy, Command::CopyText, Command::Save, Command::SaveAs] {
        assert!(!remembers_zone(command, false));
        assert!(remembers_zone(command, true));
    }
    assert!(!remembers_zone(Command::Close, true));
}

/// Remembers the zone of a capture, for the shortcut that takes it again. A failure only costs that shortcut.
fn remember_zone(zone: vixeeny_platform::PhysicalRect) {
    let Some(path) = vixeeny_common::paths::last_zone_file() else {
        return;
    };
    let text = vixeeny_common::paths::zone_text((zone.x, zone.y, zone.width, zone.height));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| vixeeny_common::paths::write_atomic(&path, text.as_bytes()));
    if let Err(e) = written {
        tracing::warn!("the zone is not remembered: {e}");
    }
}

/// The zone of the last zone capture, if one was remembered.
pub fn last_zone() -> Option<vixeeny_platform::PhysicalRect> {
    let text = std::fs::read_to_string(vixeeny_common::paths::last_zone_file()?).ok()?;
    let (x, y, w, h) = vixeeny_common::paths::parse_zone(&text)?;
    Some(vixeeny_platform::PhysicalRect::new(x, y, w, h))
}

/// Opens the zone editor; in the modes that only pick a zone, returns the zone picked (physical pixels of the desktop)
/// with what the OS said at the press.
fn pick(
    config: &Config,
    mode: Mode,
    frozen: Option<Frozen>,
) -> anyhow::Result<Option<(vixeeny_platform::PhysicalRect, Snapshot)>> {
    let started = Instant::now();
    tracing::debug!("zone capture ({mode:?}) starting{}", if frozen.is_some() { " on the frozen screens" } else { "" });
    let thaw = std::rc::Rc::new(Thaw(std::cell::RefCell::new(frozen)));
    // Vixeeny's notifications and bars stand still with the frozen screens.
    let held = vixeeny_platform::own_windows::Held::new();
    vixeeny_platform::ensure_dpi_aware();
    let monitors = vixeeny_platform::monitors()?;
    let cursor = vixeeny_platform::cursor_position()?;
    let foreground = vixeeny_platform::foreground_window()?;
    tracing::debug!("{} monitor(s) after {:?}", monitors.len(), started.elapsed());
    let bounds = vixeeny_platform::virtual_bounds(monitors.iter().map(|m| &m.rect)).context("no monitor found")?;

    let image_settings = &config.image.for_action(match mode {
        Mode::Editor => ActionId::CaptureRegion,
        Mode::Scroll => ActionId::CaptureScrolling,
        Mode::Record => ActionId::RecordRegion,
        Mode::Text => ActionId::CaptureText,
        Mode::Pin => ActionId::CapturePin,
    });
    let keep_hdr = mode == Mode::Editor && crate::keep_hdr(image_settings);
    let show_cursor = image_settings.show_cursor;
    let own_windows = image_settings.show_own_windows;
    let from_daemon = thaw.0.borrow().as_ref().and_then(|frozen| {
        frozen_desktop(frozen, &monitors, bounds, keep_hdr)
            .map_err(|e| tracing::warn!("frozen screens not used: {e:#}"))
            .ok()
    });
    let (base, hdr) = match from_daemon {
        Some(desktop) => desktop,
        None => grab_screens(&monitors, keep_hdr, show_cursor, own_windows)?,
    };
    tracing::debug!("screen read ({}x{}) after {:?}", base.width, base.height, started.elapsed());

    let scale = vixeeny_platform::monitor_at(&monitors, cursor.0, cursor.1).map_or(1.0, |m| m.scale_factor() as f32);
    // One overlay window per monitor, exactly over it, each showing its part of the frozen desktop (`area`, in image
    // pixels: the toolbar stays on one of them). Its content is a DirectComposition tree (no swap chain), so Windows
    // never takes it for a full-screen game.
    let screens: Vec<vixeeny_overlay::Screen> = monitors
        .iter()
        .map(|m| vixeeny_overlay::Screen {
            position: (m.rect.x, m.rect.y),
            size: (m.rect.width, m.rect.height),
            area: Rect::new(
                (m.rect.x - bounds.x) as f32,
                (m.rect.y - bounds.y) as f32,
                m.rect.width as f32,
                m.rect.height as f32,
            ),
        })
        .collect();
    let monitor_areas = screens.iter().map(|s| s.area).collect();
    let picked = Snapshot { monitors: monitors.clone(), cursor, foreground: foreground.clone(), zone: None };
    let live_monitors = monitors.clone();
    let snapshot = Snapshot { monitors, cursor, foreground, zone: None };
    // Live, the export takes a fresh picture of the screens: its HDR twin replaces this one.
    let hdr = std::rc::Rc::new(std::cell::RefCell::new(hdr));
    let live_hdr = hdr.clone();
    let config = config.clone();
    let tips = toolbar_tips(crate::lang(&config.general.language));

    let scroll_zone: std::rc::Rc<std::cell::Cell<Option<Rect>>> = std::rc::Rc::default();
    let scroll_slot = scroll_zone.clone();

    // No window detection: the zone is always drawn freely.
    let mut session = Session::new(base, Vec::new()).with_screens(monitor_areas);
    session.dim = vixeeny_common::look::CAPTURE_DIM;
    match mode {
        Mode::Editor => {}
        // Only a zone is wanted: it is taken once drawn.
        Mode::Scroll | Mode::Record => session = session.with_auto_command(Command::Scroll),
        Mode::Text => session = session.with_auto_command(Command::CopyText),
        Mode::Pin => session = session.with_auto_command(Command::Pin),
    }
    let origin = (bounds.x, bounds.y);
    let mut overlay = vixeeny_overlay::Overlay::on_screens(
        session,
        scale,
        &screens,
        crate::settings::look_of(&config),
        move |command, session| {
            if let Some(close) = output_command(
                &config,
                &snapshot,
                ActionId::CaptureRegion,
                command,
                session,
                hdr.borrow().as_ref(),
                None,
            ) {
                if remembers_zone(command, close)
                    && let Some(zone) = session.zone()
                {
                    remember_zone(desktop_zone(origin, zone));
                }
                return close;
            }
            match command {
                Command::Close | Command::Copy | Command::CopyText | Command::Pin | Command::Save | Command::SaveAs => {
                    false
                }
                Command::Scroll => match session.zone() {
                    Some(zone) => {
                        scroll_slot.set(Some(zone));
                        true
                    }
                    None => false,
                },
            }
        },
    )
    .map_err(|e| anyhow::anyhow!("cannot create the editor window: {e}"))?;
    overlay.set_tips(&tips);
    if mode == Mode::Editor {
        overlay.set_screens(LiveScreens {
            monitors: live_monitors,
            origin: (bounds.x, bounds.y),
            keep_hdr,
            show_cursor,
            own_windows,
            hdr: live_hdr,
            streams: std::cell::RefCell::default(),
        });
    }
    tracing::debug!("editor ready after {:?}", started.elapsed());
    // The windows appear with their content, over the frozen screens, which then go.
    let shown = thaw.clone();
    overlay.on_first_frame(move |_| {
        tracing::debug!("editor on screen after {:?}", started.elapsed());
        shown.release();
        // Unfrozen, the editor takes a fresh picture of the screens: its capture device is made now that the editor
        // shows (not to slow it down).
        if matches!(mode, Mode::Editor) {
            crate::capture_backend::warm();
        }
    });
    *OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = overlay.handles().first().copied();
    let result = overlay.run(cursor);
    *OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    drop(thaw);
    drop(held);
    result.map_err(|e| anyhow::anyhow!("editor window: {e}"))?;
    Ok(scroll_zone.take().map(|zone| (desktop_zone(origin, zone), picked)))
}

/// A zone of the editor's image on the desktop whose top left corner is `origin` (physical pixels).
fn desktop_zone(origin: (i32, i32), zone: Rect) -> vixeeny_platform::PhysicalRect {
    vixeeny_platform::PhysicalRect::new(
        origin.0 + zone.x.round() as i32,
        origin.1 + zone.y.round() as i32,
        zone.w.round() as u32,
        zone.h.round() as u32,
    )
}

/// Opens the editor on a picture already saved (`--edit <file>`), in a process of its own.
pub fn open_editor(path: &std::path::Path) {
    vixeeny_platform::allow_foreground_handoff();
    let path = path.to_owned();
    let launch = move || std::process::Command::new(std::env::current_exe()?).arg("--edit").arg(&path).spawn();
    match launch() {
        Ok(child) => {
            let lang = crate::lang(&Config::current().general.language);
            crate::watch_child_with_retry(child, "edit", lang, launch);
        }
        Err(e) => tracing::error!("cannot start the editor: {e}"),
    }
}

/// Where a `picture` (width, height) goes on the desktop `bounds`, relative to it: centred on the monitor under the
/// cursor when it fits there, else on the whole desktop; `None` when it is larger than the desktop.
fn place_picture(picture: (u32, u32), bounds: &Rect, monitor: &Rect) -> Option<(u32, u32)> {
    let (w, h) = (picture.0 as f32, picture.1 as f32);
    let on = |r: &Rect| {
        (w <= r.w && h <= r.h)
            .then(|| ((r.x + ((r.w - w) / 2.0).floor()) as u32, (r.y + ((r.h - h) / 2.0).floor()) as u32))
    };
    on(monitor).or_else(|| on(&Rect::new(0.0, 0.0, bounds.w, bounds.h)))
}

/// `--edit <file>`: the picture in the editor, over a dark backdrop, the zone around it: crop it, annotate it, then
/// copy it or save it as a new capture (the file itself is kept).
pub fn run_edit(config: Config, args: &[String]) -> anyhow::Result<()> {
    // Started from a card, it has no window to tell a failure in but a card of its own.
    let telling = config.clone();
    edit_picture(config, args).inspect_err(|e| tell_failure(&telling, e))
}

fn edit_picture(config: Config, args: &[String]) -> anyhow::Result<()> {
    let path = PathBuf::from(args.first().context("usage: --edit <file>")?);
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let picture = vixeeny_image::decode(&bytes)?;
    vixeeny_platform::ensure_dpi_aware();
    let monitors = vixeeny_platform::monitors()?;
    let cursor = vixeeny_platform::cursor_position()?;
    let desktop = vixeeny_platform::virtual_bounds(monitors.iter().map(|m| &m.rect)).context("no monitor found")?;
    let monitor = vixeeny_platform::monitor_at(&monitors, cursor.0, cursor.1).context("no monitor found")?;
    let scale = monitor.scale_factor() as f32;
    let area = |r: &vixeeny_platform::PhysicalRect| {
        Rect::new((r.x - desktop.x) as f32, (r.y - desktop.y) as f32, r.width as f32, r.height as f32)
    };
    let bounds = Rect::new(0.0, 0.0, desktop.width as f32, desktop.height as f32);
    let at = place_picture((picture.width, picture.height), &bounds, &area(&monitor.rect))
        .context("the picture is larger than the screens")?;
    // The backdrop, the picture pasted on it (kept in native BGRA).
    let mut base = RgbaImage::new_bgra(
        desktop.width,
        desktop.height,
        [32, 32, 32, 255].repeat(desktop.width as usize * desktop.height as usize),
    )
    .context("unexpected desktop size")?;
    let row = desktop.width as usize * 4;
    vixeeny_editor::copy_bgra_rows(
        &picture.bgra,
        picture.width as usize * 4,
        &mut base.data[at.1 as usize * row + at.0 as usize * 4..],
        row,
        (picture.width as usize, picture.height as usize),
    );
    let monitor_areas: Vec<Rect> = monitors.iter().map(|m| area(&m.rect)).collect();
    let screens: Vec<vixeeny_overlay::Screen> = monitors
        .iter()
        .map(|m| vixeeny_overlay::Screen {
            position: (m.rect.x, m.rect.y),
            size: (m.rect.width, m.rect.height),
            area: area(&m.rect),
        })
        .collect();
    let session = Session::new(base, Vec::new()).with_screens(monitor_areas).within(Rect::new(
        at.0 as f32,
        at.1 as f32,
        picture.width as f32,
        picture.height as f32,
    ));
    let snapshot = Snapshot { monitors, cursor, foreground: None, zone: None };
    let tips = toolbar_tips(crate::lang(&config.general.language));
    let overlay = vixeeny_overlay::Overlay::on_screens(
        session,
        scale,
        &screens,
        crate::settings::look_of(&config),
        move |command, session| {
            output_command(&config, &snapshot, ActionId::CaptureRegion, command, session, None, None).unwrap_or(false)
        },
    )
    .map_err(|e| anyhow::anyhow!("cannot create the editor window: {e}"))?;
    overlay.set_tips(&tips);
    overlay.run(cursor).map_err(|e| anyhow::anyhow!("editor window: {e}"))
}

/// What the toolbar's buttons do, in the order of `vixeeny_overlay::layout::Tip`.
pub(crate) fn toolbar_tips(lang: vixeeny_common::i18n::Lang) -> Vec<String> {
    use vixeeny_common::i18n::{Key, tr};
    [
        Key::TipMove,
        Key::TipLive,
        Key::TipFreeze,
        Key::TipPen,
        Key::TipHighlight,
        Key::TipArrow,
        Key::TipLine,
        Key::TipRectangle,
        Key::TipEllipse,
        Key::TipText,
        Key::TipCounter,
        Key::TipBlur,
        Key::TipPixelate,
        Key::TipStyle,
        Key::TipUndo,
        Key::TipRedo,
        Key::TipClear,
        Key::TipCopy,
        Key::TipCopyText,
        Key::TipPin,
        Key::TipSave,
        Key::TipClose,
        Key::TipRightClick,
    ]
    .into_iter()
    .map(|k| tr(k, lang).to_owned())
    .collect()
}

#[cfg(test)]
mod tests {
    use vixeeny_editor::{Modifiers, Point, Tool};

    use super::*;

    #[test]
    fn editor_copy_scales_the_pixels_before_encoding() {
        let img = RgbaImage::filled(160, 100, vixeeny_editor::Color::rgb(10, 20, 30));
        let (w, h, data) = clipboard_pixels(img, 50);
        assert_eq!((w, h), (80, 50));
        assert_eq!(data, [30, 20, 10, 255].repeat(80 * 50));
    }

    #[test]
    fn hdr_annotation_channels_match_the_transfer_function_for_every_byte() {
        let mut session = Session::new(RgbaImage::filled(256, 1, vixeeny_editor::Color::rgb(0, 0, 0)), Vec::new());
        session.select_all();
        let desktop = HdrCapture {
            frame: HdrFrame { width: 256, height: 1, rgba: [2.0, 3.0, 4.0, 1.0].repeat(256) },
            info: HdrInfo { sdr_white_nits: 240.0, peak_nits: 1000.0 },
        };
        let exported = RgbaImage::new(256, 1, (0..=255u8).flat_map(|v| [v, v, v, 255]).collect()).unwrap();
        let hdr = annotated_hdr(&session, &exported, &desktop).unwrap();
        assert_eq!(&hdr.frame.rgba[..4], &desktop.frame.rgba[..4]);
        for v in 1..=255usize {
            let expected = vixeeny_common::colour::srgb_decode(v as f32 / 255.0) * 3.0;
            assert_eq!(&hdr.frame.rgba[v * 4..v * 4 + 4], &[expected, expected, expected, 1.0]);
        }
    }

    #[test]
    fn every_tip_of_the_toolbar_has_its_text() {
        use vixeeny_overlay::layout::{TIP_COUNT, Tip};
        for lang in [vixeeny_common::i18n::Lang::En, vixeeny_common::i18n::Lang::Fr] {
            let tips = toolbar_tips(lang);
            assert_eq!(tips.len(), TIP_COUNT);
            assert_eq!(Tip::RightClick as usize, TIP_COUNT - 1);
            assert!(tips.iter().all(|t| !t.is_empty()));
        }
    }

    #[test]
    fn a_saved_picture_is_shown_centred_where_it_fits() {
        // Two 1920×1080 monitors side by side, the cursor on the right one.
        let bounds = Rect::new(0.0, 0.0, 3840.0, 1080.0);
        let right = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(place_picture((800, 600), &bounds, &right), Some((2480, 240)));
        assert_eq!(place_picture((1920, 1080), &bounds, &right), Some((1920, 0)));
        // Both screens at once: across the desktop.
        assert_eq!(place_picture((3840, 1080), &bounds, &right), Some((0, 0)));
        assert_eq!(place_picture((2000, 500), &bounds, &right), Some((920, 290)));
        assert_eq!(place_picture((4000, 500), &bounds, &right), None);
    }

    #[test]
    fn the_zone_of_a_saved_picture_stays_on_it() {
        let base = RgbaImage::new(300, 200, [32; 4].repeat(300 * 200)).unwrap();
        let picture = Rect::new(50.0, 40.0, 100.0, 80.0);
        let mut session = Session::new(base, Vec::new()).within(picture);
        assert_eq!(session.zone(), Some(picture));
        let none = Modifiers::default();
        // A new zone drawn past the picture is cut to it.
        session.pointer_down(Point::new(10.0, 10.0), none);
        session.pointer_move(Point::new(290.0, 190.0), none);
        session.pointer_up(Point::new(290.0, 190.0), none);
        assert_eq!(session.zone(), Some(picture));
        assert_eq!(session.export().unwrap().width, 100);
    }

    /// Text drawn by the editor is read back by the OCR engine of Windows (where a recognition language is installed).
    #[test]
    fn the_text_of_a_zone_is_read() {
        let (w, h) = (420, 80);
        let base = RgbaImage::new(w, h, [255; 4].repeat((w * h) as usize)).unwrap();
        let mut session = Session::new(base, Vec::new());
        session.select_all();
        session.choose_tool(Some(Tool::Text));
        session.set_color(vixeeny_editor::Color::rgb(0, 0, 0));
        let none = Modifiers::default();
        session.pointer_down(Point::new(20.0, 20.0), none);
        session.pointer_up(Point::new(20.0, 20.0), none);
        session.commit_text("Vixeeny reads 2026");
        let img = session.export().unwrap();
        let bgra: Vec<u8> = img.data.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]).collect();
        match vixeeny_platform::ocr::recognize(w, h, &bgra) {
            Ok(text) => assert!(text.contains("Vixeeny") && text.contains("2026"), "{text:?}"),
            Err(e) => vixeeny_common::skip_test(format!("no OCR: {e}")),
        }
    }

    #[test]
    fn annotations_keep_hdr_around_them_and_sit_at_sdr_white() {
        // A grey desktop shown tone-mapped, whose HDR is a 1000-nit highlight everywhere.
        let (w, h) = (200, 100);
        let base = RgbaImage::new(w, h, [128, 128, 128, 255].repeat((w * h) as usize)).unwrap();
        let desktop = HdrCapture {
            frame: HdrFrame { width: w, height: h, rgba: [12.5, 12.5, 12.5, 1.0].repeat((w * h) as usize) },
            info: HdrInfo { sdr_white_nits: 240.0, peak_nits: 1000.0 },
        };
        let mut session = Session::new(base, Vec::new());
        session.select_all();
        session.choose_tool(Some(Tool::Rect));
        session.set_filled(true);
        let none = Modifiers::default();
        session.pointer_down(Point::new(80.0, 40.0), none);
        session.pointer_move(Point::new(120.0, 60.0), none);
        session.pointer_up(Point::new(120.0, 60.0), none);
        let exported = session.export().unwrap();
        let hdr = annotated_hdr(&session, &exported, &desktop).unwrap();
        assert_eq!((hdr.frame.width, hdr.frame.height), (w, h));
        let px = |x: u32, y: u32| &hdr.frame.rgba[((y * w + x) * 4) as usize..][..4];
        // Untouched: the screen's light.
        assert_eq!(px(20, 10), &[12.5, 12.5, 12.5, 1.0]);
        // Under the rectangle: its colour, no brighter than SDR white (3.0 = 240 nits).
        let inside = px(100, 50);
        assert!(inside[..3].iter().all(|&c| c <= 3.0 + 1e-4), "{inside:?}");
        assert_ne!(inside, px(20, 10));
    }
}
