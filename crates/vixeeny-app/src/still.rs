// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct image captures: full screen under the cursor, active window, all monitors. Written in the configured format
//! in the images folder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use vixeeny_capture::{CaptureError, CaptureOptions, CaptureTarget, Capturer, HdrCapture, HdrFrame, StillBackend};
use vixeeny_common::ipc::ActionId;
use vixeeny_common::naming::{self, AppInfo, Vars};
use vixeeny_common::time::LocalTime;
use vixeeny_image::backdrop::{self, Backdrop, Linear};
use vixeeny_image::{Bgra, Hdr, ImageError, ImageFormat, Settings};
use vixeeny_overlay::backdrop as card;
use vixeeny_platform::{ExeMetadata, MonitorInfo, PhysicalRect, WindowInfo, monitor_at};

#[derive(Debug, thiserror::Error)]
pub enum StillError {
    #[error("`{0:?}` is not a direct capture")]
    NotADirectCapture(ActionId),
    #[error("clipboard: {0:#}")]
    Clipboard(anyhow::Error),
    #[error("no monitor found")]
    NoMonitor,
    #[error("no window has the focus")]
    NoWindow,
    #[error("the zone is on no screen")]
    NoZone,
    #[error(transparent)]
    Capture(#[from] CaptureError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error("cannot write {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

/// What the OS says at the moment of the shortcut.
#[derive(Clone)]
pub struct Snapshot {
    pub monitors: Vec<MonitorInfo>,
    pub cursor: (i32, i32),
    pub foreground: Option<WindowInfo>,
    /// The zone of the last zone capture (physical pixels of the desktop), for the capture that takes it again.
    pub zone: Option<PhysicalRect>,
}

pub fn target_for(action: ActionId, snap: &Snapshot) -> Result<CaptureTarget, StillError> {
    match action {
        ActionId::CaptureFullscreen => {
            let (x, y) = snap.cursor;
            let monitor = monitor_at(&snap.monitors, x, y).ok_or(StillError::NoMonitor)?;
            Ok(CaptureTarget::Monitor(monitor.id))
        }
        ActionId::CaptureWindow => {
            let window = snap.foreground.as_ref().ok_or(StillError::NoWindow)?;
            Ok(screen_filled_by(window, &snap.monitors)
                .map_or(CaptureTarget::Window(window.id), |m| CaptureTarget::Monitor(m.id)))
        }
        // Every screen, the zone cut from them (see `zone_part`).
        ActionId::CaptureAllMonitors | ActionId::CaptureLastRegion => Ok(CaptureTarget::AllMonitors),
        other => Err(StillError::NotADirectCapture(other)),
    }
}

/// The one screen `window` fills (a game in full screen), whose capture shows what is seen. A window's own capture
/// shows the window as Windows composes it: a game that changed the display's resolution can be drawn there shifted or
/// cut, though its screen is right. `None` for a window among others, or one spread over several screens.
fn screen_filled_by<'a>(window: &WindowInfo, monitors: &'a [MonitorInfo]) -> Option<&'a MonitorInfo> {
    let mut filled = monitors.iter().filter(|m| is_full_screen(window, std::slice::from_ref(*m)));
    let monitor = filled.next()?;
    filled.next().is_none().then_some(monitor)
}

/// The part of the captured picture to keep: `(left, top, width, height)` for `CaptureLastRegion` or a cropped
/// `CaptureWindow` (client area / web-page viewport). `None` for uncropped captures.
fn zone_part(action: ActionId, snap: &Snapshot, size: (u32, u32)) -> Result<Option<(u32, u32, u32, u32)>, StillError> {
    if action == ActionId::CaptureWindow {
        let Some(sub) = snap.zone else {
            return Ok(None);
        };
        let window = snap.foreground.as_ref().ok_or(StillError::NoWindow)?;
        let (origin_x, origin_y) = if let Some(monitor) = screen_filled_by(window, &snap.monitors) {
            (monitor.rect.x, monitor.rect.y)
        } else {
            // WGC window captures may include Windows' invisible DWM resize borders on left/right.
            let pad_x = size.0.saturating_sub(window.rect.width) / 2;
            (window.rect.x - pad_x as i32, window.rect.y)
        };
        let bounds = PhysicalRect::new(origin_x, origin_y, size.0, size.1);
        let part = sub.intersection(&bounds).ok_or(StillError::NoZone)?;
        return Ok(Some(((part.x - origin_x) as u32, (part.y - origin_y) as u32, part.width, part.height)));
    }
    if action != ActionId::CaptureLastRegion {
        return Ok(None);
    }
    let bounds =
        vixeeny_platform::virtual_bounds(snap.monitors.iter().map(|m| &m.rect)).ok_or(StillError::NoMonitor)?;
    let part = snap.zone.and_then(|zone| zone.intersection(&bounds)).ok_or(StillError::NoZone)?;
    let (x, y) = ((part.x - bounds.x) as u32, (part.y - bounds.y) as u32);
    let (w, h) = (part.width.min(size.0.saturating_sub(x)), part.height.min(size.1.saturating_sub(y)));
    if w == 0 || h == 0 {
        return Err(StillError::NoZone);
    }
    Ok(Some((x, y, w, h)))
}

/// Writes next to the destination then renames, so a crash never leaves a truncated file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StillError> {
    let io = |source| StillError::Io { path: path.to_path_buf(), source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    vixeeny_common::paths::write_atomic(path, bytes).map_err(io)
}

/// How captures are encoded.
#[derive(Clone, Copy)]
pub struct Output<'a> {
    pub format: ImageFormat,
    pub settings: &'a Settings,
    /// HDR screens are kept as HDR when the format can hold it, rather than tone-mapped.
    pub keep_hdr: bool,
    /// A window capture is set on the background this gives, asked once the window is captured (reading the wallpaper
    /// takes a moment).
    pub backdrop: Option<&'a dyn Fn() -> Backdrop>,
    /// The size saved, in percent of the capture (`100`: as captured).
    pub scale: u8,
}

impl Output<'_> {
    /// Whether an HDR capture is written as HDR.
    pub fn hdr(&self) -> bool {
        self.keep_hdr && self.format.holds_hdr()
    }
}

/// Where and under which name captures are written.
pub struct Destination<'a> {
    pub dir: &'a Path,
    /// Write a persistent file; otherwise only run the clipboard callback.
    pub keep_copy: bool,
    pub template: &'a str,
    pub per_app_subfolder: bool,
    /// `{app}` of a desktop capture is the full-screen application with the focus (a game), not `Desktop`.
    pub use_foreground_app: bool,
    pub app_names: &'a BTreeMap<String, String>,
    pub now: &'a LocalTime,
    /// Called with the image once it is saved (e.g. to copy it to the clipboard), and with the file's bytes when they
    /// hold the image itself, so that it is not encoded again. When they do not (an HDR file of an SDR copy), it is
    /// called while the file is written.
    pub after_save: Option<&'a AfterSave<'a>>,
}

/// What [`Destination::after_save`] calls: the image, the file's bytes when they are it, and the file's name (without
/// the folder or the extension). It may be called from another thread, while the file is written.
pub type AfterSave<'a> = dyn Fn(&Bgra<'_>, Option<Encoded<'_>>, &str) -> Result<(), StillError> + Sync + 'a;

/// The image as encoded for its file, and that file once written (a copy for the clipboard alone writes none).
#[derive(Clone, Copy)]
pub struct Encoded<'a> {
    pub bytes: &'a [u8],
    pub file: Option<&'a Path>,
}

/// Display name of the application a capture is attributed to.
pub(crate) fn app_name(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
) -> String {
    // A zone and every screen at once are Vixeeny's, whatever is on them.
    if matches!(action, ActionId::CaptureRegion | ActionId::CaptureAllMonitors | ActionId::CaptureLastRegion) {
        return naming::DEFAULT_APP_NAME.to_owned();
    }
    let window = match action {
        ActionId::CaptureWindow => snap.foreground.as_ref(),
        // Only a window over the screen being captured, and never one of Vixeeny's own (a menu, the settings, a
        // notification).
        _ => snap.foreground.as_ref().filter(|w| {
            let (x, y) = snap.cursor;
            let monitors: Vec<MonitorInfo> = monitor_at(&snap.monitors, x, y).into_iter().cloned().collect();
            dest.use_foreground_app && is_full_screen(w, &monitors) && !is_ours(w)
        }),
    };
    let resolved = window.and_then(|w| {
        let meta = w.exe_path.as_deref().map(metadata).unwrap_or_default();
        naming::resolve_app_name(
            &AppInfo {
                exe_path: w.exe_path.as_deref(),
                product_name: meta.product_name.as_deref(),
                file_description: meta.file_description.as_deref(),
                window_title: Some(&w.title),
            },
            dest.app_names,
        )
    });
    resolved.unwrap_or_else(|| {
        if action == ActionId::CaptureWindow {
            naming::DEFAULT_APP_NAME.to_owned()
        } else {
            naming::DESKTOP_APP_NAME.to_owned()
        }
    })
}

pub use vixeeny_platform::games::{is_full_screen, is_ours};

fn template_vars(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
    size: (u32, u32),
) -> Vars {
    let monitor = match target_for(action, snap) {
        Ok(CaptureTarget::Monitor(id)) => {
            snap.monitors.iter().position(|m| m.id == id).map_or_else(String::new, |i| (i + 1).to_string())
        }
        _ => String::new(),
    };
    Vars {
        app: app_name(action, snap, dest, metadata),
        title: snap
            .foreground
            .as_ref()
            .filter(|_| action == ActionId::CaptureWindow)
            .map(|w| naming::sanitize(&w.title))
            .unwrap_or_default(),
        date: dest.now.date(),
        time: dest.now.time(),
        millis: dest.now.millisecond,
        width: size.0,
        height: size.1,
        monitor,
    }
}

/// Grabs, encodes and saves. Returns the file written. `metadata` reads the version resource of an executable (a
/// parameter so tests need no real programs).
pub fn run<B: std::ops::DerefMut<Target: StillBackend>>(
    action: ActionId,
    snap: &Snapshot,
    capturer: &mut Capturer<B>,
    dest: &Destination<'_>,
    options: CaptureOptions,
    output: Output<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
) -> Result<PathBuf, StillError> {
    let target = target_for(action, snap)?;
    let started = std::time::Instant::now();
    let hdr = if output.hdr() { capturer.grab_hdr(&target, options.show_cursor)? } else { None };
    // A window set on its background: the interface scale of its screen sizes the margin. It is drawn on the capture's
    // own graphics device.
    let device = capturer.d3d_device();
    let backdrop = output.backdrop.filter(|_| action == ActionId::CaptureWindow).map(|b| {
        let scale = snap
            .foreground
            .as_ref()
            .and_then(|w| {
                monitor_at(&snap.monitors, w.rect.x + w.rect.width as i32 / 2, w.rect.y + w.rect.height as i32 / 2)
            })
            .map_or(1.0, |m| m.scale_factor() as f32);
        (b, scale)
    });
    let path = if let Some(mut capture) = hdr {
        let grabbed = started.elapsed();
        if let Some((x, y, w, h)) = zone_part(action, snap, (capture.frame.width, capture.frame.height))? {
            let row = capture.frame.width as usize * 4;
            let rgba = (y as usize..(y + h) as usize)
                .flat_map(|r| &capture.frame.rgba[r * row + x as usize * 4..r * row + (x + w) as usize * 4])
                .copied()
                .collect();
            capture.frame = HdrFrame { width: w, height: h, rgba };
        }
        if let Some((make, scale)) = backdrop {
            let b = make();
            let (w, h) = (capture.frame.width, capture.frame.height);
            let white = capture.info.sdr_white_nits / 80.0;
            let layout = backdrop::layout(w, h, scale);
            let window = card::Window::Hdr { width: w, height: h, rgba: &capture.frame.rgba };
            let on_card =
                card_setting(&layout, &b, white).map(|setting| card::set_on_card(device.as_ref(), &window, &setting));
            capture.frame = match on_card {
                Some(Ok(card::Set::Hdr(rgba))) => HdrFrame { width: layout.size.0, height: layout.size.1, rgba },
                card => {
                    if let Some(Err(e)) = card {
                        tracing::debug!("backdrop on the processor: {e}");
                    }
                    let window = Linear { width: w, height: h, rgba: std::mem::take(&mut capture.frame.rgba) };
                    let set = backdrop::set_on(&window, &b, scale, white);
                    HdrFrame { width: set.width, height: set.height, rgba: set.rgba }
                }
            };
        }
        let path = save_hdr(action, snap, dest, output, metadata, &capture)?;
        tracing::info!("grabbed (HDR) in {grabbed:?}, encoded and written in {:?}", started.elapsed() - grabbed);
        path
    } else {
        let frame = capturer.grab(&target, options)?;
        let grabbed = started.elapsed();
        let part = zone_part(action, snap, (frame.width, frame.height))?;
        let base = match part {
            Some((x, y, w, h)) => {
                Bgra::new(w, h, frame.stride, &frame.data[y as usize * frame.stride + x as usize * 4..])
            }
            None => Bgra::new(frame.width, frame.height, frame.stride, &frame.data),
        };
        let set = backdrop.map(|(make, scale)| {
            let b = make();
            let layout = backdrop::layout(base.width, base.height, scale);
            let window =
                card::Window::Sdr { width: base.width, height: base.height, stride: base.stride, bgra: base.data };
            let on_card =
                card_setting(&layout, &b, 1.0).map(|setting| card::set_on_card(device.as_ref(), &window, &setting));
            match on_card {
                Some(Ok(card::Set::Sdr(bgra))) => (layout.size.0, layout.size.1, bgra),
                card => {
                    if let Some(Err(e)) = card {
                        tracing::debug!("backdrop on the processor: {e}");
                    }
                    let window = backdrop::linear_from_bgra(base.width, base.height, base.stride, base.data);
                    let set = backdrop::set_on(&window, &b, scale, 1.0);
                    (set.width, set.height, backdrop::linear_to_bgra(&set))
                }
            }
        });
        let image = match &set {
            Some((w, h, bgra)) => Bgra::new(*w, *h, *w as usize * 4, bgra),
            None => base,
        };
        let path = save_image(action, snap, dest, output, metadata, &image)?;
        tracing::info!("grabbed in {grabbed:?}, encoded and written in {:?}", started.elapsed() - grabbed);
        path
    };
    Ok(path)
}

/// Encodes `image` and writes it under the configured name. Shared by the direct captures and the editor's "save".
pub fn save_image(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    output: Output<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
    image: &Bgra<'_>,
) -> Result<PathBuf, StillError> {
    let small = vixeeny_image::scale::downscale_bgra(image, output.scale);
    let image = &small.as_ref().map_or(*image, |(w, h, px)| Bgra::new(*w, *h, *w as usize * 4, px));
    let format = output.format.fit_size(image.width, image.height);
    if format != output.format {
        tracing::info!(
            "{}x{} exceeds {}'s dimension limit, saving as PNG",
            image.width,
            image.height,
            output.format.extension()
        );
    }
    let bytes = vixeeny_image::encode(format, image, output.settings)?;
    let path = write_named(action, snap, dest, format, metadata, (image.width, image.height), &bytes)?;
    if let Some(after) = dest.after_save {
        let file = dest.keep_copy.then_some(path.as_path());
        after(image, Some(Encoded { bytes: &bytes, file }), &stem_of(&path))?;
    }
    Ok(path)
}

/// [`save_image`] for an HDR capture, kept as HDR. What comes after the save (the clipboard) gets the SDR rendering.
pub fn save_hdr(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    output: Output<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
    capture: &HdrCapture,
) -> Result<PathBuf, StillError> {
    let small = scaled_hdr(capture, output.scale);
    let image = hdr_image(small.as_ref().unwrap_or(capture));
    let size = (image.width, image.height);
    let format = output.format.fit_size(size.0, size.1);
    // An Ultra HDR JPEG is a JPEG of the SDR rendering (with a gain map): the clipboard takes the file as it is. Other
    // HDR files are not the SDR rendering: it is encoded on its own, side by side with the file.
    let reuse = format == ImageFormat::Jpeg;
    let stem = file_stem(action, snap, dest, metadata, size);
    std::thread::scope(|scope| {
        let sdr = dest.after_save.map(|after| {
            let (image, stem) = (&image, &stem);
            scope.spawn(move || {
                let sdr = image.to_sdr();
                if !reuse {
                    after(&Bgra::new(size.0, size.1, size.0 as usize * 4, &sdr), None, stem)?;
                }
                Ok::<_, StillError>(sdr)
            })
        });
        let bytes = vixeeny_image::encode_hdr(format, &image, output.settings)?;
        let path = write_named(action, snap, dest, format, metadata, size, &bytes)?;
        let sdr = sdr.map(|done| done.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).transpose()?;
        if let (true, Some(after), Some(sdr)) = (reuse, dest.after_save, sdr) {
            let encoded = Encoded { bytes: &bytes, file: dest.keep_copy.then_some(path.as_path()) };
            after(&Bgra::new(size.0, size.1, size.0 as usize * 4, &sdr), Some(encoded), &stem_of(&path))?;
        }
        Ok(path)
    })
}

/// `capture` at `percent` %, averaged in linear light; `None` when that does not make it smaller.
pub fn scaled_hdr(capture: &HdrCapture, percent: u8) -> Option<HdrCapture> {
    let f = &capture.frame;
    let (width, height, rgba) = vixeeny_image::scale::downscale_rgba_f32(f.width, f.height, &f.rgba, percent)?;
    Some(HdrCapture { frame: HdrFrame { width, height, rgba }, info: capture.info })
}

pub fn hdr_image(capture: &HdrCapture) -> Hdr<'_> {
    Hdr {
        width: capture.frame.width,
        height: capture.frame.height,
        rgba: &capture.frame.rgba,
        sdr_white_nits: capture.info.sdr_white_nits,
        peak_nits: capture.info.peak_nits,
    }
}

/// The name a capture of `size` is saved under, without the folder or the extension (nor the ` (2)` of a name taken).
pub fn file_stem(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    metadata: &dyn Fn(&str) -> ExeMetadata,
    size: (u32, u32),
) -> String {
    naming::expand_template(dest.template, &template_vars(action, snap, dest, metadata, size), 1)
}

fn stem_of(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn write_named(
    action: ActionId,
    snap: &Snapshot,
    dest: &Destination<'_>,
    format: ImageFormat,
    metadata: &dyn Fn(&str) -> ExeMetadata,
    size: (u32, u32),
    bytes: &[u8],
) -> Result<PathBuf, StillError> {
    let vars = template_vars(action, snap, dest, metadata, size);
    let path = naming::output_path(
        dest.dir,
        dest.per_app_subfolder,
        dest.template,
        &vars,
        format.extension(),
        std::path::Path::exists,
    );
    if dest.keep_copy {
        write_atomic(&path, bytes)?;
    }
    Ok(path)
}

/// The graphics card's version of `b`, with the processor's sizes. A picture or a gradient behind is the processor's
/// work.
fn card_setting(layout: &backdrop::Layout, b: &Backdrop, white: f32) -> Option<card::Setting> {
    let behind = match b {
        Backdrop::Blur => card::Behind::Blur,
        Backdrop::Colour(c) => card::Behind::Colour(backdrop::linear_colour(*c, white)),
        Backdrop::Picture(_) | Backdrop::Gradient(..) => return None,
    };
    Some(card::Setting {
        margin: layout.margin,
        radius: layout.radius,
        offset: layout.offset,
        spread: layout.spread,
        softness: layout.softness,
        small: layout.small,
        small_radius: layout.small_radius,
        darken: backdrop::DARKEN,
        shadow: backdrop::SHADOW,
        behind,
    })
}

#[cfg(test)]
mod tests {
    use vixeeny_capture::FakeBackend;
    use vixeeny_platform::{MonitorId, PhysicalRect, WindowId};

    use super::*;

    fn mon(id: u64, x: i32, w: u32) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: format!("D{id}"),
            rect: PhysicalRect::new(x, 0, w, 100),
            work: PhysicalRect::new(x, 0, w, 100),
            primary: id == 1,
            dpi: 96,
            hdr: None,
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            monitors: vec![mon(1, 0, 200), mon(2, 200, 160)],
            cursor: (250, 10),
            foreground: Some(WindowInfo {
                id: WindowId(77),
                title: "Game".into(),
                rect: PhysicalRect::new(0, 0, 10, 10),
                pid: 1,
                exe_path: None,
            }),
            zone: None,
        }
    }

    fn now() -> LocalTime {
        LocalTime::from_unix_utc(1_790_874_720, 0)
    }

    #[test]
    fn window_crop_intersects_all_edges_and_never_falls_back_to_the_whole_window() {
        let mut snap = snapshot();
        for (x, y, expected) in [(-2, -3, (0, 0, 3, 2)), (8, 9, (8, 9, 2, 1))] {
            snap.zone = Some(PhysicalRect::new(x, y, 5, 5));
            assert_eq!(zone_part(ActionId::CaptureWindow, &snap, (10, 10)).unwrap(), Some(expected));
        }
        for (x, y) in [(-5, 0), (0, -5), (10, 0), (0, 10)] {
            snap.zone = Some(PhysicalRect::new(x, y, 5, 5));
            assert!(matches!(zone_part(ActionId::CaptureWindow, &snap, (10, 10)), Err(StillError::NoZone)));
        }
    }

    #[test]
    fn full_screen_follows_the_cursor() {
        assert_eq!(target_for(ActionId::CaptureFullscreen, &snapshot()).unwrap(), CaptureTarget::Monitor(MonitorId(2)));
    }

    #[test]
    fn window_needs_a_foreground_window() {
        let mut s = snapshot();
        assert_eq!(target_for(ActionId::CaptureWindow, &s).unwrap(), CaptureTarget::Window(WindowId(77)));
        s.foreground = None;
        assert!(matches!(target_for(ActionId::CaptureWindow, &s), Err(StillError::NoWindow)));
    }

    #[test]
    fn a_window_filling_one_screen_is_captured_as_that_screen() {
        let mut s = snapshot();
        let second = s.monitors[1].clone();
        let window = s.foreground.as_mut().unwrap();
        window.rect = second.rect;
        assert_eq!(target_for(ActionId::CaptureWindow, &s).unwrap(), CaptureTarget::Monitor(second.id));
        // Over every screen: the window itself.
        let left = s.monitors.iter().map(|m| m.rect.x).min().unwrap();
        let right = s.monitors.iter().map(|m| m.rect.x + m.rect.width as i32).max().unwrap();
        s.foreground.as_mut().unwrap().rect = PhysicalRect::new(left, 0, (right - left) as u32, 100);
        assert_eq!(target_for(ActionId::CaptureWindow, &s).unwrap(), CaptureTarget::Window(WindowId(77)));
    }

    fn no_metadata(_: &str) -> ExeMetadata {
        ExeMetadata::default()
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of one capture, made by its caller")]
    fn run_with(
        action: ActionId,
        snap: &Snapshot,
        dir: &Path,
        template: &str,
        per_app: bool,
        use_fg: bool,
        names: &BTreeMap<String, String>,
        metadata: &dyn Fn(&str) -> ExeMetadata,
    ) -> PathBuf {
        let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
        let now = now();
        let dest = Destination {
            keep_copy: true,
            dir,
            template,
            per_app_subfolder: per_app,
            use_foreground_app: use_fg,
            app_names: names,
            now: &now,
            after_save: None,
        };
        run(
            action,
            snap,
            &mut capturer,
            &dest,
            CaptureOptions::default(),
            Output {
                format: ImageFormat::Png,
                settings: &Settings::default(),
                keep_hdr: false,
                backdrop: None,
                scale: 100,
            },
            metadata,
        )
        .unwrap()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vixeeny-still-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_clipboard_only_capture_does_not_create_a_file_or_folder() {
        let dir = temp_dir("clipboard-only");
        let snap = snapshot();
        let names = BTreeMap::new();
        let now = now();
        let copied = std::sync::Mutex::new(None);
        let after = |image: &Bgra<'_>, encoded: Option<Encoded<'_>>, name: &str| {
            let encoded = encoded.unwrap();
            assert!(encoded.file.is_none());
            *copied.lock().unwrap() = Some((image.width, image.height, encoded.bytes.to_vec(), name.to_owned()));
            Ok(())
        };
        let dest = Destination {
            keep_copy: false,
            dir: &dir,
            template: "{app}",
            per_app_subfolder: true,
            use_foreground_app: false,
            app_names: &names,
            now: &now,
            after_save: Some(&after),
        };
        let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
        run(
            ActionId::CaptureFullscreen,
            &snap,
            &mut capturer,
            &dest,
            CaptureOptions::default(),
            Output {
                format: ImageFormat::Png,
                settings: &Settings::default(),
                keep_hdr: false,
                backdrop: None,
                scale: 100,
            },
            &no_metadata,
        )
        .unwrap();
        assert!(!dir.exists());
        let (width, height, bytes, name) = copied.into_inner().unwrap().unwrap();
        assert_eq!((width, height), (160, 100));
        assert!(!name.is_empty());
        assert!(vixeeny_image::decode(&bytes).is_ok());
    }

    /// A window capture on its background: larger by the margin, the background in the corner; other captures
    /// untouched.
    #[test]
    fn a_window_is_set_on_its_background() {
        let dir = temp_dir("backdrop");
        let snap = snapshot();
        let names = BTreeMap::new();
        let now = now();
        let dest = Destination {
            keep_copy: true,
            dir: &dir,
            template: "{app}_{time}",
            per_app_subfolder: false,
            use_foreground_app: false,
            app_names: &names,
            now: &now,
            after_save: None,
        };
        let shoot = |action| {
            let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
            let path = run(
                action,
                &snap,
                &mut capturer,
                &dest,
                CaptureOptions::default(),
                Output {
                    format: ImageFormat::Png,
                    settings: &Settings::default(),
                    keep_hdr: false,
                    backdrop: Some(&|| Backdrop::Colour([0, 120, 212])),
                    scale: 100,
                },
                &no_metadata,
            )
            .unwrap();
            vixeeny_image::decode(&std::fs::read(path).unwrap()).unwrap()
        };
        let window = shoot(ActionId::CaptureWindow);
        // 64×48 at 100 %: 56 pixels all around.
        assert_eq!((window.width, window.height), (64 + 112, 48 + 112));
        assert_eq!(&window.bgra[..4], &[212, 120, 0, 255]);
        let screen = shoot(ActionId::CaptureFullscreen);
        assert_eq!((screen.width, screen.height), (160, 100));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_scaled_capture_is_saved_and_copied_smaller() {
        let dir = temp_dir("scale");
        let snap = Snapshot { foreground: None, ..snapshot() };
        let names = BTreeMap::new();
        let now = now();
        let copied = std::sync::Mutex::new(None);
        let copy = |image: &Bgra<'_>, _: Option<Encoded<'_>>, _: &str| {
            *copied.lock().unwrap() = Some((image.width, image.height));
            Ok(())
        };
        let dest = Destination {
            keep_copy: true,
            dir: &dir,
            template: "{width}x{height}",
            per_app_subfolder: false,
            use_foreground_app: false,
            app_names: &names,
            now: &now,
            after_save: Some(&copy),
        };
        let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
        let settings = Settings::default();
        let output =
            Output { format: ImageFormat::Png, settings: &settings, keep_hdr: false, backdrop: None, scale: 50 };
        let path = run(
            ActionId::CaptureFullscreen,
            &snap,
            &mut capturer,
            &dest,
            CaptureOptions::default(),
            output,
            &no_metadata,
        )
        .unwrap();
        // 160 × 100 at 50 %, in the file, its name and the clipboard.
        assert_eq!(path.file_name().unwrap(), "80x50.png");
        let saved = vixeeny_image::decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((saved.width, saved.height), (80, 50));
        assert_eq!(copied.lock().unwrap().take(), Some((80, 50)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_last_zone_is_cut_from_every_screen() {
        let dir = temp_dir("last-zone");
        let names = BTreeMap::new();
        let now = now();
        let dest = Destination {
            keep_copy: true,
            dir: &dir,
            template: "{app}_{width}x{height}",
            per_app_subfolder: false,
            use_foreground_app: false,
            app_names: &names,
            now: &now,
            after_save: None,
        };
        let settings = Settings::default();
        let output =
            Output { format: ImageFormat::Png, settings: &settings, keep_hdr: false, backdrop: None, scale: 100 };
        let shoot = |zone| {
            let snap = Snapshot { zone, ..snapshot() };
            let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
            let options = CaptureOptions::default();
            run(ActionId::CaptureLastRegion, &snap, &mut capturer, &dest, options, output, &no_metadata)
        };
        // Across both screens.
        let path = shoot(Some(PhysicalRect::new(190, 10, 30, 20))).unwrap();
        assert_eq!(path.file_name().unwrap(), "Vixeeny_30x20.png");
        let saved = vixeeny_image::decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((saved.width, saved.height), (30, 20));
        // Partly off the screens: what is on them.
        let path = shoot(Some(PhysicalRect::new(-10, -10, 30, 20))).unwrap();
        assert_eq!(path.file_name().unwrap(), "Vixeeny_20x10.png");
        // Off them, or none.
        assert!(matches!(shoot(Some(PhysicalRect::new(-100, -100, 30, 20))), Err(StillError::NoZone)));
        assert!(matches!(shoot(None), Err(StillError::NoZone)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_hdr_capture_is_scaled_in_linear_light() {
        let info = vixeeny_platform::HdrInfo { sdr_white_nits: 200.0, peak_nits: 1000.0 };
        let capture = HdrCapture {
            frame: HdrFrame { width: 2, height: 2, rgba: [0.0, 0.0, 0.0, 1.0, 8.0, 8.0, 8.0, 1.0].repeat(2) },
            info,
        };
        let small = scaled_hdr(&capture, 50).unwrap();
        assert_eq!((small.frame.width, small.frame.height), (1, 1));
        assert_eq!(small.frame.rgba, [4.0, 4.0, 4.0, 1.0]);
        assert_eq!(small.info, info);
        assert!(scaled_hdr(&capture, 100).is_none());
    }

    #[test]
    fn writes_a_decodable_png_without_clobbering() {
        let dir = temp_dir("png");
        let snap = Snapshot { foreground: None, ..snapshot() };
        let names = BTreeMap::new();
        let tpl = "{app}_{date}_{time}";
        let first = run_with(ActionId::CaptureFullscreen, &snap, &dir, tpl, false, true, &names, &no_metadata);
        let second = run_with(ActionId::CaptureFullscreen, &snap, &dir, tpl, false, true, &names, &no_metadata);
        assert_eq!(first.file_name().unwrap(), "Desktop_2026-10-01_17-12-00.png");
        assert_eq!(second.file_name().unwrap(), "Desktop_2026-10-01_17-12-00 (2).png");
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&first).unwrap()));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (160, 100));
        assert!(!dir.join("Desktop_2026-10-01_17-12-00.png.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_app_folder_uses_the_resolved_name() {
        let dir = temp_dir("app");
        let mut snap = snapshot();
        snap.foreground.as_mut().unwrap().exe_path = Some(r"C:\G\Client-Win64-Shipping.exe".into());
        let names: BTreeMap<_, _> = [("client-win64-shipping.exe".to_owned(), "Wuthering Waves".to_owned())].into();
        let path =
            run_with(ActionId::CaptureWindow, &snap, &dir, "{app}_{date}_{time}", true, true, &names, &no_metadata);
        assert_eq!(path, dir.join("Wuthering Waves").join("Wuthering Waves_2026-10-01_17-12-00.png"));
        // Product name from the version resource wins when the table has no entry.
        let meta = |_: &str| ExeMetadata { product_name: Some("Wuthering: Waves?".into()), file_description: None };
        let path = run_with(
            ActionId::CaptureWindow,
            &snap,
            &dir,
            "{app}-{width}x{height}",
            true,
            true,
            &BTreeMap::new(),
            &meta,
        );
        assert_eq!(path, dir.join("Wuthering Waves").join("Wuthering Waves-64x48.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_captures_follow_the_foreground_app_setting() {
        let dir = temp_dir("fg");
        // A window among others: the capture is the desktop's.
        let names = BTreeMap::new();
        let windowed =
            run_with(ActionId::CaptureFullscreen, &snapshot(), &dir, "{app}", false, true, &names, &no_metadata);
        assert_eq!(windowed.file_name().unwrap(), "Desktop.png");
        let _ = std::fs::remove_file(&windowed);
        // A full-screen game (titled "Game", unknown exe) names it.
        let mut snap = snapshot();
        snap.foreground.as_mut().unwrap().rect = PhysicalRect::new(200, 0, 160, 100);
        let on = run_with(ActionId::CaptureFullscreen, &snap, &dir, "{app}", false, true, &names, &no_metadata);
        assert_eq!(on.file_name().unwrap(), "Game.png");
        let _ = std::fs::remove_file(&on);
        let off = run_with(ActionId::CaptureFullscreen, &snap, &dir, "{app}", false, false, &names, &no_metadata);
        assert_eq!(off.file_name().unwrap(), "Desktop.png");
        let _ = std::fs::remove_file(&off);
        // Vixeeny's own window over the screen (a menu, the settings) is not a game.
        let mut ours = snap.clone();
        ours.foreground.as_mut().unwrap().pid = std::process::id();
        let own = run_with(ActionId::CaptureFullscreen, &ours, &dir, "{app}", false, true, &names, &no_metadata);
        assert_eq!(own.file_name().unwrap(), "Desktop.png");
        let _ = std::fs::remove_file(&own);
        // A game on the other screen does not name this screen's capture, nor one of every screen.
        let mut other = snapshot();
        other.foreground.as_mut().unwrap().rect = PhysicalRect::new(0, 0, 200, 100);
        let here = run_with(ActionId::CaptureFullscreen, &other, &dir, "{app}", false, true, &names, &no_metadata);
        assert_eq!(here.file_name().unwrap(), "Desktop.png");
        let all = run_with(ActionId::CaptureAllMonitors, &other, &dir, "{app}", false, true, &names, &no_metadata);
        assert_eq!(all.file_name().unwrap(), "Vixeeny.png");
        // A zone is Vixeeny's, even over the full-screen game.
        let now = now();
        let dest = Destination {
            keep_copy: true,
            dir: &dir,
            template: "{app}",
            per_app_subfolder: false,
            use_foreground_app: true,
            app_names: &names,
            now: &now,
            after_save: None,
        };
        assert_eq!(app_name(ActionId::CaptureRegion, &snap, &dest, &no_metadata), "Vixeeny");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_hdr_screen_is_kept_as_hdr_when_asked_and_the_format_can() {
        let dir = temp_dir("hdr");
        let mut snap = snapshot();
        snap.foreground = None;
        snap.monitors[1].hdr = Some(vixeeny_platform::HdrInfo { sdr_white_nits: 200.0, peak_nits: 1000.0 });
        let now = now();
        let names = BTreeMap::new();
        let copied = std::sync::Mutex::new(None);
        // The file's bytes, when the clipboard can take them as they are.
        let encoded = std::sync::Mutex::new(None);
        let copy = |image: &Bgra<'_>, file: Option<Encoded<'_>>, _: &str| {
            *copied.lock().unwrap() = Some((image.width, image.data[0]));
            // The file written holds the bytes it comes with.
            *encoded.lock().unwrap() = file.map(|f| (f.bytes.to_vec(), std::fs::read(f.file.unwrap()).unwrap()));
            Ok(())
        };
        let copied = || copied.lock().unwrap().take();
        let encoded = || encoded.lock().unwrap().take();
        let dest = Destination {
            keep_copy: true,
            dir: &dir,
            template: "{app}",
            per_app_subfolder: false,
            use_foreground_app: true,
            app_names: &names,
            now: &now,
            after_save: Some(&copy),
        };
        let settings = Settings::default();
        let options = CaptureOptions { tonemap: Some(|rgba, _| vec![7; rgba.len()]), ..CaptureOptions::default() };
        let shoot = |format, keep_hdr| {
            let mut capturer = Capturer::new(Box::<FakeBackend>::default(), snap.monitors.clone());
            let output = Output { format, settings: &settings, keep_hdr, backdrop: None, scale: 100 };
            let path =
                run(ActionId::CaptureFullscreen, &snap, &mut capturer, &dest, options, output, &no_metadata).unwrap();
            std::fs::read(path).unwrap()
        };
        // Kept: a PQ PNG; the clipboard still gets the SDR rendering (the fake's 2.0 = 160 nits, under SDR white: mid
        // grey, not the fake tone mapper's 7).
        let png = shoot(ImageFormat::Png, true);
        assert!(png.windows(4).any(|c| c == b"cICP"));
        let (width, first) = copied().unwrap();
        assert_eq!(width, 160);
        assert!((150..250).contains(&first), "{first}");
        // An HDR file is not the clipboard's SDR image: that one is encoded on its own.
        assert!(encoded().is_none());
        // An Ultra HDR JPEG is: the clipboard takes the file as it is.
        if ImageFormat::Jpeg.available() {
            let jpeg = shoot(ImageFormat::Jpeg, true);
            let (_, first) = copied().unwrap();
            assert!((150..250).contains(&first), "{first}");
            assert_eq!(encoded(), Some((jpeg.clone(), jpeg)));
        }
        // Converted when asked, and always for WebP.
        let sdr = shoot(ImageFormat::Png, false);
        assert!(!sdr.windows(4).any(|c| c == b"cICP"));
        assert_eq!(copied().unwrap().1, 7);
        // The SDR file is the clipboard's image: not encoded a second time.
        assert_eq!(encoded(), Some((sdr.clone(), sdr)));
        let webp = shoot(ImageFormat::WebP, true);
        assert_eq!(&webp[8..12], b"WEBP");
        assert_eq!(copied().unwrap().1, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
