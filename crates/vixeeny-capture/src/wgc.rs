// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows Graphics Capture, single-frame mode: create a capture session on a monitor or a window, wait for the first
//! frame, copy it to CPU memory and tear the session down.
//!
//! Own windows are kept out of monitor captures by `WDA_EXCLUDEFROMCAPTURE`, set by the windows' owner (see
//! `vixeeny_overlay::popup`), not here.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use vixeeny_platform::{HdrInfo, MonitorId, MonitorInfo, PhysicalRect, WindowId};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION, D3D11_TEXTURE2D_DESC,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromWindow};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, factory};

use crate::{CaptureError, CpuFrame, HdrFrame, Shown, StillBackend, ToneMapFn, card_tonemap, tonemapped};

pub(crate) const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn os<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> CaptureError + '_ {
    move |e| CaptureError::Os(format!("{what}: {e}"))
}

pub struct WgcBackend {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
}

// SAFETY: a Direct3D 11 device is free-threaded and its WinRT wrapper is agile; the immediate context is not
// thread-safe, but a moved backend is used by one thread at a time (it is not `Sync`). It is made on one thread and
// used on another (the app makes it while starting).
unsafe impl Send for WgcBackend {}

impl Drop for WgcBackend {
    fn drop(&mut self) {
        card_tonemap::clear();
    }
}

impl WgcBackend {
    pub fn new() -> Result<Self, CaptureError> {
        if !GraphicsCaptureSession::IsSupported().map_err(os("IsSupported"))? {
            return Err(CaptureError::Os("Windows Graphics Capture is not available".into()));
        }
        let (device, context) = d3d_device(None)?;
        let winrt_device = winrt_device(&device)?;
        Ok(Self { device, context, winrt_device })
    }

    /// Every monitor (none of them HDR), assembled on the graphics card into one picture of the virtual desktop and
    /// read back once: `read` gets its size and its BGRA rows, `stride` bytes apart, while they are mapped. No pointer.
    /// [`CaptureError::Unsupported`] with an HDR monitor or a desktop too large for one texture.
    pub fn grab_desktop<T>(
        &mut self,
        monitors: &[MonitorInfo],
        read: impl FnOnce(u32, u32, &[u8], usize) -> T,
    ) -> Result<T, CaptureError> {
        let bounds =
            vixeeny_platform::virtual_bounds(monitors.iter().map(|m| &m.rect)).ok_or(CaptureError::NoMonitor)?;
        if monitors.iter().any(|m| m.hdr.is_some())
            || bounds.width.max(bounds.height) > D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION
        {
            return Err(CaptureError::Unsupported);
        }
        let started = self.start_monitors(monitors, false, |_| false)?;
        // What no monitor covers is opaque black, as on an assembled frame.
        let covered: u64 = monitors.iter().map(|m| m.rect.area()).sum();
        let black = (covered < bounds.area()).then(|| {
            let mut buf = vec![0u8; bounds.width as usize * bounds.height as usize * 4];
            for px in buf.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            buf
        });
        let staging = vixeeny_platform::d3d::texture(
            &self.device,
            (bounds.width, bounds.height),
            DXGI_FORMAT_B8G8R8A8_UNORM,
            0,
            0,
            black.as_deref().map(|b| (b, bounds.width * 4)),
        )?;
        for (m, started) in monitors.iter().zip(started) {
            let at = m.rect.relative_to(&bounds);
            started.finish(|texture| {
                // SAFETY: both textures belong to this device, in the same format; the monitor's picture lies inside
                // the desktop's.
                unsafe {
                    self.context.CopySubresourceRegion(&staging, 0, at.x as u32, at.y as u32, 0, texture, 0, None);
                }
                Ok(())
            })?;
        }
        let rows = |rows: &[u8], stride| read(bounds.width, bounds.height, rows, stride);
        Ok(vixeeny_platform::d3d::read_staging(&self.context, &staging, bounds.height, rows)?)
    }

    /// Whether the device is gone (a driver update or reset): a new backend is needed.
    pub fn is_lost(&self) -> bool {
        // SAFETY: a plain query of a live device.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// The item as plain 8-bit BGRA.
    fn grab_sdr_item(&self, item: &GraphicsCaptureItem, cursor: bool) -> Result<CpuFrame, CaptureError> {
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        self.grab_item(item, cursor, format, |texture| self.read_sdr(texture))
    }

    /// A frame of 8-bit BGRA.
    fn read_sdr(&self, texture: &ID3D11Texture2D) -> Result<CpuFrame, CaptureError> {
        let raw = read_back(&self.device, &self.context, texture)?;
        CpuFrame::from_raw(raw.width, raw.height, raw.stride, raw.data)
    }

    /// The first frame of `item`, handed to `read` while it is held.
    fn grab_item<T>(
        &self,
        item: &GraphicsCaptureItem,
        cursor: bool,
        pixel_format: DirectXPixelFormat,
        read: impl FnOnce(&ID3D11Texture2D) -> Result<T, CaptureError>,
    ) -> Result<T, CaptureError> {
        self.start(item, cursor, pixel_format)?.finish(read)
    }

    /// `monitor`'s picture, as scRGB half floats when `hdr`.
    fn start_monitor(&self, monitor: &MonitorInfo, cursor: bool, hdr: bool) -> Result<Started, CaptureError> {
        let format =
            if hdr { DirectXPixelFormat::R16G16B16A16Float } else { DirectXPixelFormat::B8G8R8A8UIntNormalized };
        self.start(&monitor_item(monitor)?, cursor, format)
    }

    /// Every monitor's picture, as [`start_monitor`](Self::start_monitor) with `hdr` for each: every capture starts
    /// before any is waited for, so they run side by side.
    fn start_monitors(
        &self,
        monitors: &[MonitorInfo],
        cursor: bool,
        hdr: impl Fn(&MonitorInfo) -> bool,
    ) -> Result<Vec<Started>, CaptureError> {
        monitors.iter().map(|m| self.start_monitor(m, cursor, hdr(m))).collect()
    }

    /// A capture of `item` under way: its first frame is waited for by [`Started::finish`].
    fn start(
        &self,
        item: &GraphicsCaptureItem,
        cursor: bool,
        pixel_format: DirectXPixelFormat,
    ) -> Result<Started, CaptureError> {
        let size = item.Size().map_err(os("item size"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&self.winrt_device, pixel_format, 1, size)
            .map_err(os("CreateFreeThreaded"))?;
        let (tx, rx) = channel::<()>();
        let handler = frame_handler(tx);
        let token = match pool.FrameArrived(&handler) {
            Ok(token) => token,
            Err(e) => {
                let _ = pool.Close();
                return Err(os("FrameArrived")(e));
            }
        };
        let session = match pool.CreateCaptureSession(item) {
            Ok(session) => session,
            Err(e) => {
                let _ = pool.RemoveFrameArrived(token);
                let _ = pool.Close();
                return Err(os("CreateCaptureSession")(e));
            }
        };
        let started =
            Started { pool, session, token, arrived: rx, device: self.device.clone(), context: self.context.clone() };
        // The cursor and border switches need recent Windows builds; ignore their absence.
        let _ = started.session.SetIsCursorCaptureEnabled(cursor);
        let _ = started.session.SetIsBorderRequired(false);
        // A window's menus, tooltips and dialogs with it (Windows 11 24H2 and later; a monitor has them anyway).
        let _ = started.session.SetIncludeSecondaryWindows(true);
        started.session.StartCapture().map_err(os("StartCapture"))?;
        Ok(started)
    }

    /// The item (or `area` of it) in scRGB: the half floats Windows composes HDR screens in.
    fn grab_hdr(
        &self,
        item: &GraphicsCaptureItem,
        area: Option<&PhysicalRect>,
        cursor: bool,
    ) -> Result<HdrFrame, CaptureError> {
        self.grab_item(item, cursor, DirectXPixelFormat::R16G16B16A16Float, |texture| {
            read_back_hdr_area(&self.device, &self.context, texture, area)
        })
    }

    /// The item (or `area` of it) tone-mapped to SDR on the graphics card, or with `tonemap` when the card cannot.
    fn grab_sdr(
        &self,
        item: &GraphicsCaptureItem,
        area: Option<&PhysicalRect>,
        cursor: bool,
        info: &HdrInfo,
        tonemap: ToneMapFn,
    ) -> Result<CpuFrame, CaptureError> {
        self.grab_item(item, cursor, DirectXPixelFormat::R16G16B16A16Float, |texture| {
            self.read_tonemapped(texture, area, info, tonemap)
        })
    }

    /// `area` of a frame of half floats, tone-mapped (see [`grab_sdr`](Self::grab_sdr)).
    fn read_tonemapped(
        &self,
        texture: &ID3D11Texture2D,
        area: Option<&PhysicalRect>,
        info: &HdrInfo,
        tonemap: ToneMapFn,
    ) -> Result<CpuFrame, CaptureError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let whole = PhysicalRect::new(0, 0, desc.Width, desc.Height);
        let part = inside(area, whole)?;
        let card = card_tonemap::stage(&self.device, &self.context, texture, &part, info)
            .and_then(|staging| map(&self.context, &staging, part.width, part.height));
        match card {
            Ok(raw) => CpuFrame::from_raw(raw.width, raw.height, raw.stride, raw.data),
            Err(_) => {
                let hdr = read_back_hdr_area(&self.device, &self.context, texture, area)?;
                tonemapped(&hdr, info, tonemap)
            }
        }
    }
    fn read_tonemapped_and_hdr(
        &self,
        texture: &ID3D11Texture2D,
        info: &HdrInfo,
        tonemap: ToneMapFn,
    ) -> Result<(CpuFrame, HdrFrame), CaptureError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let whole = PhysicalRect::new(0, 0, desc.Width, desc.Height);
        if let Ok(toned_staging) = card_tonemap::stage(&self.device, &self.context, texture, &whole, info) {
            let hdr_staging = vixeeny_platform::d3d::staging_for(&self.device, texture, None)?;
            // SAFETY: both textures belong to this device with matching dimensions and format.
            unsafe { self.context.CopyResource(&hdr_staging, texture) };
            let toned_raw = map(&self.context, &toned_staging, whole.width, whole.height)?;
            let toned = CpuFrame::from_raw(toned_raw.width, toned_raw.height, toned_raw.stride, toned_raw.data)?;
            let hdr = map_hdr(&self.context, &hdr_staging, whole.width, whole.height)?;
            Ok((toned, hdr))
        } else {
            let hdr = read_back_hdr_area(&self.device, &self.context, texture, None)?;
            let toned = tonemapped(&hdr, info, tonemap)?;
            Ok((toned, hdr))
        }
    }
}
struct Started {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    arrived: Receiver<()>,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl Started {
    /// The first frame, handed to `read` while it is held.
    fn finish<T>(self, read: impl FnOnce(&ID3D11Texture2D) -> Result<T, CaptureError>) -> Result<T, CaptureError> {
        self.arrived.recv_timeout(FRAME_TIMEOUT).map_err(|_| CaptureError::Timeout)?;
        let frame = self.pool.TryGetNextFrame().map_err(os("TryGetNextFrame"))?;
        let surface = frame.Surface().map_err(os("Surface"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(os("surface access"))?;
        // SAFETY: the surface is backed by a D3D11 texture on our device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(os("GetInterface"))?;
        let content = frame.ContentSize().map_err(os("ContentSize"))?;
        read(&self.content_of(texture, content)?)
    }

    /// The `content` of a frame: the frame keeps the size of the pool, made a moment before, and a window that shrank
    /// since leaves the rest of it undefined (garbage or black at the right and bottom).
    fn content_of(&self, texture: ID3D11Texture2D, content: SizeInt32) -> Result<ID3D11Texture2D, CaptureError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let (width, height) = (content.Width.max(1) as u32, content.Height.max(1) as u32);
        if width >= desc.Width && height >= desc.Height {
            return Ok(texture);
        }
        let (width, height) = (width.min(desc.Width), height.min(desc.Height));
        let part = vixeeny_platform::d3d::texture(&self.device, (width, height), desc.Format, desc.BindFlags, 0, None)?;
        let source = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
        // SAFETY: both textures are on our device, in the same format; the box lies in the source.
        unsafe { self.context.CopySubresourceRegion(&part, 0, 0, 0, 0, &texture, 0, Some(&source)) };
        Ok(part)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// `area` of a frame of `whole`, which it must lie in; all of it when `None`.
fn inside(area: Option<&PhysicalRect>, whole: PhysicalRect) -> Result<PhysicalRect, CaptureError> {
    let area = area.copied().unwrap_or(whole);
    if area.is_empty() || whole.intersection(&area) != Some(area) {
        return Err(CaptureError::InvalidRegion);
    }
    Ok(area)
}

/// GPU → CPU through a staging texture.
pub(crate) fn read_back(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<RawFrame, CaptureError> {
    read_back_area(device, context, texture, None)
}

/// Copy `area` of `texture` into a CPU-visible staging texture.
fn stage_area(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    area: Option<&PhysicalRect>,
) -> Result<(ID3D11Texture2D, PhysicalRect), CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out-pointer.
    unsafe { texture.GetDesc(&mut desc) };
    let rect = inside(area, PhysicalRect::new(0, 0, desc.Width, desc.Height))?;
    let staging = vixeeny_platform::d3d::staging_for(device, texture, Some((rect.width, rect.height)))?;
    // SAFETY: the source rectangle was validated against the texture; the staging texture has exactly its size and
    // format, on the same device. Full-frame calls retain their original copy path.
    unsafe {
        if area.is_none() {
            context.CopyResource(&staging, texture);
        } else {
            let source = D3D11_BOX {
                left: rect.x as u32,
                top: rect.y as u32,
                front: 0,
                right: rect.x as u32 + rect.width,
                bottom: rect.y as u32 + rect.height,
                back: 1,
            };
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, texture, 0, Some(&source));
        }
    }
    Ok((staging, rect))
}

/// Copy the requested pixels on the GPU before allocating or mapping CPU-visible storage.
fn read_back_area(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    area: Option<&PhysicalRect>,
) -> Result<RawFrame, CaptureError> {
    let (staging, rect) = stage_area(device, context, texture, area)?;
    map(context, &staging, rect.width, rect.height)
}

/// Copy the requested HDR half-float pixels and convert directly to f32 without an intermediate byte copy.
fn read_back_hdr_area(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    area: Option<&PhysicalRect>,
) -> Result<HdrFrame, CaptureError> {
    let (staging, rect) = stage_area(device, context, texture, area)?;
    map_hdr(context, &staging, rect.width, rect.height)
}

/// The half-float rows of a staging texture converted directly to f32 without an intermediate copy.
fn map_hdr(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<HdrFrame, CaptureError> {
    let rgba = vixeeny_platform::d3d::read_staging(context, staging, height, |rows, stride| {
        halves_to_f32(rows, stride, width as usize, height as usize)
    })?;
    Ok(HdrFrame { width, height, rgba })
}

/// The bytes of a staging texture of `width` × `height`, once the GPU has written them.
pub(crate) fn map(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<RawFrame, CaptureError> {
    let (data, stride) =
        vixeeny_platform::d3d::read_staging(context, staging, height, |rows, stride| (rows.to_vec(), stride))?;
    Ok(RawFrame { width, height, stride, data })
}

/// Bytes of a mapped texture, rows `stride` apart.
pub(crate) struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

/// Rows of RGBA half floats (`stride` bytes apart) → tightly packed RGBA floats, over every core.
pub(crate) fn halves_to_f32(data: &[u8], stride: usize, width: usize, height: usize) -> Vec<f32> {
    use rayon::prelude::*;

    let half = vixeeny_common::half::to_f32_lut();
    let mut out = vec![0.0; width * height * 4];
    out.par_chunks_mut(width * 4).zip(data.par_chunks(stride)).for_each(|(out, row)| {
        for (o, h) in out.iter_mut().zip(row[..width * 8].as_chunks::<2>().0) {
            *o = half[usize::from(u16::from_le_bytes(*h))];
        }
    });
    out
}

type FrameHandler = TypedEventHandler<Direct3D11CaptureFramePool, windows::core::IInspectable>;

pub(crate) fn frame_handler(tx: Sender<()>) -> FrameHandler {
    TypedEventHandler::new(move |_, _| {
        let _ = tx.send(());
        Ok(())
    })
}

/// A hardware Direct3D 11 device, on `adapter` or the default one.
pub(crate) fn d3d_device(adapter: Option<&IDXGIAdapter>) -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
    Ok(vixeeny_platform::d3d::device(adapter, D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT)?)
}

/// The WinRT wrapper Windows Graphics Capture wants. Enables Direct3D multithread protection because
/// `Direct3D11CaptureFramePool::CreateFreeThreaded` delivers frames from a WinRT worker thread on this device.
pub(crate) fn winrt_device(device: &ID3D11Device) -> Result<IDirect3DDevice, CaptureError> {
    if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
        // SAFETY: plain call on a live Direct3D 11 device before WGC uses it from its worker thread.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
    }
    let dxgi: IDXGIDevice = device.cast().map_err(os("IDXGIDevice"))?;
    // SAFETY: `dxgi` is a live DXGI device.
    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|inspectable| inspectable.cast())
        .map_err(os("CreateDirect3D11DeviceFromDXGIDevice"))
}

/// The capture item of a monitor.
pub(crate) fn monitor_item(monitor: &MonitorInfo) -> Result<GraphicsCaptureItem, CaptureError> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(os("interop"))?;
    let hmonitor = HMONITOR(monitor.id.0 as usize as *mut _);
    // SAFETY: `hmonitor` came from `EnumDisplayMonitors`; a stale one makes the call fail.
    unsafe { interop.CreateForMonitor(hmonitor) }.map_err(os("CreateForMonitor"))
}

impl StillBackend for WgcBackend {
    fn grab_monitor_region(
        &mut self,
        monitor: &MonitorInfo,
        rect: &PhysicalRect,
        cursor: bool,
    ) -> Result<CpuFrame, CaptureError> {
        self.start_monitor(monitor, cursor, false)?.finish(|t| {
            let raw = read_back_area(&self.device, &self.context, t, Some(rect))?;
            CpuFrame::from_raw(raw.width, raw.height, raw.stride, raw.data)
        })
    }
    fn grab_monitor(&mut self, monitor: &MonitorInfo, cursor: bool) -> Result<CpuFrame, CaptureError> {
        self.start_monitor(monitor, cursor, false)?.finish(|t| self.read_sdr(t))
    }

    fn grab_monitor_hdr(
        &mut self,
        monitor: &MonitorInfo,
        area: Option<&PhysicalRect>,
        cursor: bool,
    ) -> Result<HdrFrame, CaptureError> {
        self.start_monitor(monitor, cursor, true)?.finish(|t| read_back_hdr_area(&self.device, &self.context, t, area))
    }

    fn grab_monitor_sdr(
        &mut self,
        monitor: &MonitorInfo,
        area: Option<&PhysicalRect>,
        cursor: bool,
        info: &HdrInfo,
        tonemap: ToneMapFn,
    ) -> Result<CpuFrame, CaptureError> {
        self.start_monitor(monitor, cursor, true)?.finish(|t| self.read_tonemapped(t, area, info, tonemap))
    }

    fn grab_window(&mut self, window: WindowId, cursor: bool) -> Result<CpuFrame, CaptureError> {
        self.grab_sdr_item(&window_item(window)?, cursor)
    }

    fn grab_window_hdr(&mut self, window: WindowId, cursor: bool) -> Result<HdrFrame, CaptureError> {
        self.grab_hdr(&window_item(window)?, None, cursor)
    }

    fn grab_window_sdr(
        &mut self,
        window: WindowId,
        cursor: bool,
        info: &HdrInfo,
        tonemap: ToneMapFn,
    ) -> Result<CpuFrame, CaptureError> {
        self.grab_sdr(&window_item(window)?, None, cursor, info, tonemap)
    }

    fn grab_monitors(
        &mut self,
        monitors: &[MonitorInfo],
        cursor: bool,
        tonemap: Option<ToneMapFn>,
    ) -> Result<Vec<CpuFrame>, CaptureError> {
        let started = self.start_monitors(monitors, cursor, |m| m.hdr.is_some() && tonemap.is_some())?;
        monitors
            .iter()
            .zip(started)
            .map(|(m, started)| match (m.hdr, tonemap) {
                (Some(info), Some(tonemap)) => started.finish(|t| self.read_tonemapped(t, None, &info, tonemap)),
                _ => started.finish(|t| self.read_sdr(t)),
            })
            .collect()
    }

    fn grab_monitors_shown(&mut self, monitors: &[MonitorInfo], cursor: bool) -> Result<Vec<Shown>, CaptureError> {
        let started = self.start_monitors(monitors, cursor, |m| m.hdr.is_some())?;
        monitors
            .iter()
            .zip(started)
            .map(|(m, started)| match m.hdr {
                Some(_) => started.finish(|t| read_back_hdr_area(&self.device, &self.context, t, None).map(Shown::Hdr)),
                None => started.finish(|t| self.read_sdr(t).map(Shown::Sdr)),
            })
            .collect()
    }

    fn grab_monitors_both(
        &mut self,
        monitors: &[MonitorInfo],
        cursor: bool,
        tonemap: ToneMapFn,
    ) -> Result<Vec<(CpuFrame, Option<HdrFrame>)>, CaptureError> {
        let started = self.start_monitors(monitors, cursor, |m| m.hdr.is_some())?;
        monitors
            .iter()
            .zip(started)
            .map(|(m, started)| match m.hdr {
                Some(info) => started.finish(|t| {
                    let (toned, hdr) = self.read_tonemapped_and_hdr(t, &info, tonemap)?;
                    Ok((toned, Some(hdr)))
                }),
                None => started.finish(|t| Ok((self.read_sdr(t)?, None))),
            })
            .collect()
    }

    fn d3d_device(&self) -> Option<ID3D11Device> {
        Some(self.device.clone())
    }

    fn window_monitor(&self, window: WindowId) -> Option<MonitorId> {
        // SAFETY: a stale window handle gives a null monitor.
        let monitor = unsafe { MonitorFromWindow(hwnd(window), MONITOR_DEFAULTTONULL) };
        (!monitor.is_invalid()).then_some(MonitorId(monitor.0 as usize as u64))
    }
}

fn hwnd(window: WindowId) -> HWND {
    HWND(window.0 as usize as *mut _)
}

/// The capture item of a window.
pub(crate) fn window_item(window: WindowId) -> Result<GraphicsCaptureItem, CaptureError> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(os("interop"))?;
    // SAFETY: a stale or invalid window handle makes the call fail.
    unsafe { interop.CreateForWindow(hwnd(window)) }.map_err(os("CreateForWindow"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn gpu_region_readback_matches_full_readback_for_bytes_and_halves() {
        use super::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        let Ok((device, context)) = d3d_device(None) else {
            vixeeny_common::skip_test("no graphics device");
            return;
        };
        for (format, bpp) in [(DXGI_FORMAT_B8G8R8A8_UNORM, 4), (DXGI_FORMAT_R16G16B16A16_FLOAT, 8)] {
            let data: Vec<u8> = (0..73 * 59 * bpp).map(|i| (i * 71 % 251) as u8).collect();
            let texture =
                vixeeny_platform::d3d::texture(&device, (73, 59), format, 8, 0, Some((&data, (73 * bpp) as u32)))
                    .unwrap();
            let full = read_back(&device, &context, &texture).unwrap();
            for area in
                [PhysicalRect::new(11, 7, 19, 23), PhysicalRect::new(72, 58, 1, 1), PhysicalRect::new(0, 0, 73, 59)]
            {
                let part = read_back_area(&device, &context, &texture, Some(&area)).unwrap();
                assert_eq!((part.width, part.height), (area.width, area.height));
                for y in 0..area.height as usize {
                    let src = (area.y as usize + y) * full.stride + area.x as usize * bpp;
                    assert_eq!(
                        &part.data[y * part.stride..y * part.stride + area.width as usize * bpp],
                        &full.data[src..src + area.width as usize * bpp]
                    );
                }
            }
            for area in [PhysicalRect::new(-1, 0, 2, 2), PhysicalRect::new(72, 58, 2, 2), PhysicalRect::new(0, 0, 0, 1)]
            {
                assert!(matches!(
                    read_back_area(&device, &context, &texture, Some(&area)),
                    Err(CaptureError::InvalidRegion)
                ));
            }
        }
    }

    #[test]
    fn padded_rows_of_halves() {
        // Two pixels per row, a 4-byte row padding.
        let one = 0x3c00u16.to_le_bytes();
        let two = 0x4000u16.to_le_bytes();
        let row = |h: [u8; 2]| [[h; 8].concat(), vec![0xff; 4]].concat();
        let data = [row(one), row(two)].concat();
        let out = super::halves_to_f32(&data, 20, 2, 2);
        assert_eq!(out, [[1.0; 8], [2.0; 8]].concat());
    }

    /// The desktop assembled on the graphics card is the one assembled from each monitor.
    #[test]
    fn the_desktop_is_assembled_as_its_monitors() {
        use crate::{CaptureOptions, CaptureTarget, Capturer};
        vixeeny_platform::ensure_dpi_aware();
        let (Ok(mut backend), Ok(monitors)) = (super::WgcBackend::new(), vixeeny_platform::monitors()) else {
            vixeeny_common::skip_test("no Direct3D device");
            return;
        };
        let started = std::time::Instant::now();
        let desktop = match backend.grab_desktop(&monitors, |w, h, rows, stride| (w, h, stride, rows.to_vec())) {
            Ok(desktop) => desktop,
            Err(crate::CaptureError::Unsupported) => {
                vixeeny_common::skip_test("an HDR monitor");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        eprintln!("desktop in {:?}", started.elapsed());
        let (w, h, stride, rows) = desktop;
        let assembled = Capturer::new(&mut backend, monitors.clone())
            .grab(&CaptureTarget::AllMonitors, CaptureOptions::default())
            .unwrap();
        assert_eq!((w, h), (assembled.width, assembled.height));
        // Colours only, most of them: anything animated moves between the two.
        let (mut same, mut n) = (0u64, 0u64);
        for y in (0..h as usize).step_by(7) {
            for x in (0..w as usize * 4).step_by(13).filter(|x| x % 4 != 3) {
                let (a, b) = (rows[y * stride + x], assembled.data[y * assembled.stride + x]);
                same += u64::from(a.abs_diff(b) <= 2);
                n += 1;
            }
        }
        assert!(same * 2 > n, "{same} of {n} samples the same");
    }
}
