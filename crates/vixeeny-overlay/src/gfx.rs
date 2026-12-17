// SPDX-License-Identifier: GPL-3.0-or-later
//! The devices (Direct3D 11 → Direct2D → DirectComposition, DirectWrite for text) and a small drawing API over a
//! Direct2D context: rounded boxes, text, icons, shadows, bitmaps. The editor and the popups (side strip, notification,
//! recording widget) draw with it.

use std::cell::RefCell;
use std::collections::HashMap;

use vixeeny_editor::RgbaImage;
use vixeeny_platform::Kept;
use windows::Win32::Foundation::{E_INVALIDARG, POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_FILL_MODE_WINDING, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_PROPERTY_TYPE_VECTOR4, D2D1_ROUNDED_RECT, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION,
    D2D1_SHADOW_PROP_COLOR, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Brush,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1Geometry, ID2D1Image, ID2D1Layer, ID2D1PathGeometry,
    ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteFactory5, IDWriteFontCollection, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
use windows::core::{HSTRING, Interface, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::svg::{self, Segment};
use crate::theme::Rgba;

/// The font of the interface: Segoe UI Variable (Windows 11), which falls back to Segoe UI.
const UI_FONT: &str = "Segoe UI Variable Text";
/// The font the editor draws text annotations with, embedded once by `vixeeny-editor`.
static INTER: &[u8] = vixeeny_editor::text::FONT_BYTES;
const INTER_FAMILY: &str = "Inter";

pub fn color(c: Rgba) -> D2D1_COLOR_F {
    let [r, g, b, a] = c.0;
    D2D1_COLOR_F { r, g, b, a }
}

/// `(x, y, w, h)` → a Direct2D rectangle.
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Font {
    Ui,
    /// The annotations' font (Inter), so typed text looks as it will be drawn.
    Inter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Leading,
    Centre,
    Trailing,
}

type FormatKey = (u8, u32, u32, u8, bool, bool);

pub struct Gfx {
    pub d3d: ID3D11Device,
    pub factory: ID2D1Factory1,
    pub d2d: ID2D1Device,
    /// For resources that outlive one drawing (bitmaps) and for drawing off screen.
    pub dc: ID2D1DeviceContext,
    pub dcomp: IDCompositionDesktopDevice,
    dwrite: IDWriteFactory,
    /// Lazily loaded only when `Font::Inter` is first drawn (the annotation editor); skipped by settings/toasts/widget.
    inter: RefCell<
        Option<Option<(IDWriteFontCollection, windows::Win32::Graphics::DirectWrite::IDWriteInMemoryFontFileLoader)>>,
    >,
    icons: RefCell<HashMap<usize, Option<ID2D1PathGeometry>>>,
    formats: RefCell<HashMap<FormatKey, windows::Win32::Graphics::DirectWrite::IDWriteTextFormat>>,
    tabular: RefCell<Option<windows::Win32::Graphics::DirectWrite::IDWriteTypography>>,
}

pub(crate) fn d3d_device(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    Ok(vixeeny_platform::d3d::device(None, driver, D3D11_CREATE_DEVICE_BGRA_SUPPORT)?.0)
}

/// The Inter font as a DirectWrite collection (from the bytes in the binary), with its registered loader.
fn inter_collection(
    dwrite: &IDWriteFactory,
) -> Result<(IDWriteFontCollection, windows::Win32::Graphics::DirectWrite::IDWriteInMemoryFontFileLoader)> {
    let factory: IDWriteFactory5 = dwrite.cast()?;
    // SAFETY: `INTER` is a static, so the memory the font file refers to lives as long as the process; the loader is
    // registered before it is used and unregistered on `Drop for Gfx`.
    unsafe {
        let loader = factory.CreateInMemoryFontFileLoader()?;
        factory.RegisterFontFileLoader(&loader)?;
        let res = (|| -> Result<IDWriteFontCollection> {
            let file = loader.CreateInMemoryFontFileReference(
                &factory,
                INTER.as_ptr().cast(),
                u32::try_from(INTER.len()).unwrap_or(u32::MAX),
                None,
            )?;
            let builder = factory.CreateFontSetBuilder()?;
            builder.AddFontFile(&file)?;
            let set = builder.CreateFontSet()?;
            let collection = factory.CreateFontCollectionFromFontSet(&set)?;
            collection.cast()
        })();
        match res {
            Ok(collection) => Ok((collection, loader)),
            Err(e) => {
                let _ = factory.UnregisterFontFileLoader(&loader);
                Err(e)
            }
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        if let Some(Some((_, loader))) = self.inter.get_mut().take() {
            // SAFETY: registered on this factory in `inter_collection`.
            let _ = unsafe { self.dwrite.UnregisterFontFileLoader(&loader) };
        }
    }
}

/// A Direct3D device made ahead, for the next [`Gfx::shared`] of a thread.
struct Offered(ID3D11Device);

// SAFETY: a Direct3D 11 device is free-threaded; it is handed over, not shared.
unsafe impl Send for Offered {}

static OFFERED: std::sync::Mutex<Option<Offered>> = std::sync::Mutex::new(None);
static WARMING: std::sync::Mutex<Option<std::thread::JoinHandle<Option<Offered>>>> = std::sync::Mutex::new(None);

thread_local! {
    /// The devices of this thread's windows, kept from one window to the next.
    static SHARED: RefCell<Kept<Option<std::rc::Rc<Gfx>>>> = const { RefCell::new(Kept::new(None)) };
}

/// Starts making the Direct3D device on a thread of its own (a tenth of a second), while the program starts: the first
/// window does not wait for it.
pub fn warm() {
    let made = std::thread::Builder::new().name("gfx-warm".into()).spawn(|| hardware_device().ok().map(Offered));
    if let (Ok(handle), Ok(mut warming)) = (made, WARMING.lock()) {
        *warming = Some(handle);
    }
}

/// [`Gfx::release`] for the devices of this thread, if it made them: once its windows are gone.
pub fn release_shared() {
    SHARED.with(|s| {
        if let Some(gfx) = s.borrow().as_ref() {
            gfx.release();
        }
    });
}

/// A device already made (the one that read the frozen screens): the windows of this thread use it rather than making
/// their own, unless they have one.
pub fn offer_device(device: ID3D11Device) {
    if SHARED.with(|s| s.borrow().as_ref().is_some_and(|g| g.alive())) {
        return;
    }
    if let Ok(mut offered) = OFFERED.lock() {
        *offered = Some(Offered(device));
    }
}

fn hardware_device() -> Result<ID3D11Device> {
    d3d_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|e| {
        tracing::warn!("no hardware Direct3D device ({e}), using WARP");
        d3d_device(D3D_DRIVER_TYPE_WARP)
    })
}

impl Gfx {
    pub fn new() -> Result<Self> {
        Self::with_device(hardware_device()?)
    }

    /// This thread's devices: made once (from the device offered or warmed, if any) and kept for the next windows; made
    /// again if the graphics card was reset.
    pub fn shared() -> Result<std::rc::Rc<Self>> {
        if let Some(gfx) = SHARED.with(|s| s.borrow().clone())
            && gfx.alive()
        {
            return Ok(gfx);
        }
        let offered = OFFERED.lock().ok().and_then(|mut o| o.take()).or_else(|| {
            let warming = WARMING.lock().ok().and_then(|mut w| w.take())?;
            warming.join().ok().flatten()
        });
        let gfx = std::rc::Rc::new(match offered {
            Some(Offered(device)) => Self::with_device(device)?,
            None => Self::new()?,
        });
        SHARED.with(|s| **s.borrow_mut() = Some(gfx.clone()));
        Ok(gfx)
    }

    /// Gives back what Direct2D and the graphics card keep of the drawings (the effects' intermediate surfaces, the
    /// glyphs) while nothing is on screen; the next drawing takes again what it needs.
    pub fn release(&self) {
        self.formats.borrow_mut().clear();
        // SAFETY: plain calls; nothing is being drawn (the caller shows nothing).
        unsafe {
            self.d2d.ClearResources(0);
            if let Ok(context) = self.d3d.GetImmediateContext() {
                context.ClearState();
                context.Flush();
            }
            if let Ok(dxgi) = self.d3d.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    fn alive(&self) -> bool {
        // SAFETY: plain call.
        unsafe { self.d3d.GetDeviceRemovedReason() }.is_ok()
    }

    fn with_device(d3d: ID3D11Device) -> Result<Self> {
        let dxgi: IDXGIDevice = d3d.cast()?;
        // SAFETY: plain factory and device creation on live objects.
        let (factory, d2d, dc, dcomp, dwrite) = unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d: ID2D1Device = factory.CreateDevice(&dxgi)?;
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            (factory, d2d, dc, dcomp, dwrite)
        };
        Ok(Self {
            d3d,
            factory,
            d2d,
            dc,
            dcomp,
            dwrite,
            inter: RefCell::new(None),
            icons: RefCell::default(),
            formats: RefCell::default(),
            tabular: RefCell::new(None),
        })
    }

    /// A transparent surface of `w`×`h` pixels for drawn content.
    pub fn surface(&self, w: u32, h: u32) -> Result<IDCompositionSurface> {
        // SAFETY: plain creation call.
        unsafe {
            self.dcomp.CreateSurface(w.max(1), h.max(1), DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)
        }
    }

    /// An opaque surface (pictures).
    pub fn opaque_surface(&self, w: u32, h: u32) -> Result<IDCompositionSurface> {
        // SAFETY: plain creation call.
        unsafe { self.dcomp.CreateSurface(w.max(1), h.max(1), DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_IGNORE) }
    }

    /// Draws the whole of `surface` (`w`×`h`), cleared first.
    pub fn draw(
        &self,
        surface: &IDCompositionSurface,
        w: u32,
        h: u32,
        f: impl FnOnce(&Canvas<'_>) -> Result<()>,
    ) -> Result<()> {
        let update = RECT { left: 0, top: 0, right: w.max(1) as i32, bottom: h.max(1) as i32 };
        let mut offset = POINT::default();
        // SAFETY: `update` lies inside the surface; the context returned is only used until `EndDraw`, which is always
        // called.
        let dc: ID2D1DeviceContext = unsafe { surface.BeginDraw(Some(&update), &mut offset)? };
        let result = (|| {
            // SAFETY: plain state calls on the context DirectComposition gave.
            let solid = unsafe {
                dc.SetDpi(96.0, 96.0);
                dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                dc.Clear(Some(&D2D1_COLOR_F::default()));
                dc.CreateSolidColorBrush(&color(Rgba([0.0, 0.0, 0.0, 1.0])), None)?
            };
            f(&Canvas { dc: &dc, gfx: self, solid: &solid })
        })();
        // SAFETY: matches the successful `BeginDraw` above.
        let ended = unsafe { surface.EndDraw() };
        result.and(ended)
    }

    /// A picture: `img`'s `(x, y, w, h)` part, 1:1.
    pub fn picture(&self, img: &RgbaImage, part: (u32, u32, u32, u32)) -> Result<IDCompositionSurface> {
        let (_, _, w, h) = part;
        let surface = self.opaque_surface(w, h)?;
        let bitmap = self.bitmap(img, part)?;
        self.draw_picture(&surface, &bitmap, (w, h))?;
        Ok(surface)
    }

    /// Updates an existing picture surface; refreezing must not rebuild its DirectComposition resources.
    pub fn draw_picture(
        &self,
        surface: &IDCompositionSurface,
        bitmap: &ID2D1Bitmap1,
        (w, h): (u32, u32),
    ) -> Result<()> {
        self.draw(surface, w, h, |c| {
            // SAFETY: plain drawing call with a live bitmap.
            unsafe {
                c.dc.DrawBitmap(
                    bitmap,
                    Some(&rect(0.0, 0.0, w as f32, h as f32)),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                    None,
                );
            }
            Ok(())
        })
    }

    /// Updates a retained upload bitmap from the new desktop's pixels.
    pub fn update_bitmap(&self, bitmap: &ID2D1Bitmap1, img: &RgbaImage, part: (u32, u32, u32, u32)) -> Result<()> {
        let (x, y, w, h) = part;
        if w == 0 || h == 0 || x.saturating_add(w) > img.width || y.saturating_add(h) > img.height {
            return Err(E_INVALIDARG.into());
        }
        let stride = img.width * 4;
        let start = y as usize * stride as usize + x as usize * 4;
        let pixels = img.data.get(start..).filter(|p| p.len() >= (h as usize - 1) * stride as usize + w as usize * 4);
        let Some(pixels) = pixels else { return Err(E_INVALIDARG.into()) };
        // SAFETY: plain queries on a live bitmap.
        let (size, fmt) = unsafe { (bitmap.GetPixelSize(), bitmap.GetPixelFormat().format) };
        let expected = if img.bgra { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_R8G8B8A8_UNORM };
        if (size.width, size.height) != (w, h) || fmt != expected {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: the validated rectangle supplies h rows of w pixels in the image; the cached bitmap has this size.
        unsafe { bitmap.CopyFromMemory(None, pixels.as_ptr().cast(), stride) }
    }

    /// `h` rows of `w` pixels, `stride` bytes apart, as a Direct2D bitmap.
    fn new_bitmap(
        &self,
        (w, h): (u32, u32),
        stride: u32,
        pixels: &[u8],
        format: DXGI_FORMAT,
        alpha: D2D1_ALPHA_MODE,
    ) -> Result<ID2D1Bitmap1> {
        if w == 0 || h == 0 || pixels.len() < (h as usize - 1) * stride as usize + w as usize * 4 {
            return Err(E_INVALIDARG.into());
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: alpha },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let size = D2D_SIZE_U { width: w, height: h };
        // SAFETY: `pixels` holds `h` rows `stride` bytes apart, each with `w` pixels (checked).
        unsafe { self.dc.CreateBitmap(size, Some(pixels.as_ptr().cast()), stride, &props) }
    }

    /// `img`'s `(x, y, w, h)` part as a Direct2D bitmap (opaque).
    pub fn bitmap(&self, img: &RgbaImage, part: (u32, u32, u32, u32)) -> Result<ID2D1Bitmap1> {
        let (x, y, w, h) = (part.0, part.1, part.2.max(1), part.3.max(1));
        let stride = img.width * 4;
        let start = y as usize * stride as usize + x as usize * 4;
        let pixels = img.data.get(start..).unwrap_or_default();
        let format = if img.bgra { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_R8G8B8A8_UNORM };
        self.new_bitmap((w, h), stride, pixels, format, D2D1_ALPHA_MODE_IGNORE)
    }

    /// Returns an immutable, cached `IDWriteTextFormat` configured with exact wrapping and alignment.
    fn format_with(
        &self,
        size: f32,
        font: Font,
        weight: DWRITE_FONT_WEIGHT,
        align: Align,
        center_y: bool,
        wrap: bool,
    ) -> Result<windows::Win32::Graphics::DirectWrite::IDWriteTextFormat> {
        let clamped = size.max(1.0);
        let key = (font as u8, weight.0 as u32, clamped.to_bits(), align as u8, center_y, wrap);
        if let Some(cached) = self.formats.borrow().get(&key) {
            return Ok(cached.clone());
        }
        let inter_col = if font == Font::Inter {
            let mut slot = self.inter.borrow_mut();
            let loaded = slot.get_or_insert_with(|| match inter_collection(&self.dwrite) {
                Ok(pair) => Some(pair),
                Err(e) => {
                    tracing::warn!("the Inter font is not available: {e}");
                    None
                }
            });
            loaded.as_ref().map(|(c, _)| c.clone())
        } else {
            None
        };
        let (family, collection) = match inter_col.as_ref() {
            Some(c) => (INTER_FAMILY, Some(c)),
            None => (UI_FONT, None),
        };
        // SAFETY: plain creation and configuration calls; the strings outlive the call.
        let fmt = unsafe {
            let fmt = self.dwrite.CreateTextFormat(
                &HSTRING::from(family),
                collection,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                clamped,
                w!("en-us"),
            )?;
            // A word wider than its line (a file name, a link) is cut rather than run out of its box.
            let wrapped = DWRITE_WORD_WRAPPING_EMERGENCY_BREAK;
            fmt.SetWordWrapping(if wrap { wrapped } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            if center_y {
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            fmt.SetTextAlignment(match align {
                Align::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Centre => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if font == Font::Inter {
                let ascent =
                    vixeeny_editor::text::font().horizontal_line_metrics(clamped).map_or(clamped * 0.95, |m| m.ascent);
                fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, clamped * 1.25, ascent)?;
            }
            fmt
        };
        let mut formats = self.formats.borrow_mut();
        if formats.len() >= 256 {
            formats.clear();
        }
        formats.insert(key, fmt.clone());
        Ok(fmt)
    }

    /// `text` laid out on one line at `size` pixels.
    pub fn layout(&self, text: &str, size: f32, font: Font) -> Result<IDWriteTextLayout> {
        let format = self.format_with(size, font, DWRITE_FONT_WEIGHT_NORMAL, Align::Leading, false, false)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: plain calls on live objects.
        unsafe { self.dwrite.CreateTextLayout(&wide, &format, 100_000.0, 100_000.0) }
    }

    /// Width and height of `text` on one line.
    pub fn measure(&self, text: &str, size: f32, font: Font) -> Result<(f32, f32)> {
        let layout = self.layout(text, size, font)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: the out-pointer is valid.
        unsafe { layout.GetMetrics(&mut m)? };
        Ok((m.widthIncludingTrailingWhitespace, m.height))
    }

    /// `text` in the interface font at `size` pixels, wrapped at `width` (one line when it fits), semi-bold or regular,
    /// with its size.
    pub fn paragraph(&self, text: &str, size: f32, bold: bool, width: f32) -> Result<Paragraph> {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        self.paragraph_weight(text, size, weight, width)
    }

    /// `text` in the interface font at `size` pixels, wrapped at `width`, bold (weight 700).
    pub fn paragraph_bold(&self, text: &str, size: f32, width: f32) -> Result<Paragraph> {
        self.paragraph_weight(text, size, DWRITE_FONT_WEIGHT_BOLD, width)
    }

    fn paragraph_weight(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, width: f32) -> Result<Paragraph> {
        let format = self.format_with(size, Font::Ui, weight, Align::Leading, false, true)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: plain calls on live objects; the out-pointer is valid.
        let layout = unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, &format, width.max(1.0), 100_000.0)?;
            layout.GetMetrics(&mut m)?;
            layout
        };
        Ok(Paragraph { layout, width: m.widthIncludingTrailingWhitespace, height: m.height, lines: m.lineCount })
    }

    /// [`Gfx::paragraph`] with digits all as wide (a counting number keeps its width).
    pub fn paragraph_tabular(&self, text: &str, size: f32, bold: bool, width: f32) -> Result<Paragraph> {
        let mut p = self.paragraph(text, size, bold, width)?;
        let typography = {
            let mut slot = self.tabular.borrow_mut();
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                // SAFETY: plain COM creation on a live DirectWrite factory.
                let created = unsafe {
                    let t = self.dwrite.CreateTypography()?;
                    t.AddFontFeature(DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    })?;
                    t
                };
                *slot = Some(created.clone());
                created
            }
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: plain calls on live objects; the out-pointer is valid.
        unsafe {
            p.layout.SetTypography(&typography, DWRITE_TEXT_RANGE { startPosition: 0, length: u32::MAX })?;
            p.layout.GetMetrics(&mut m)?;
        }
        p.width = m.widthIncludingTrailingWhitespace;
        p.height = m.height;
        Ok(p)
    }

    /// [`Gfx::paragraph`] on `max_lines` lines at most: a longer text is cut, ending with "…".
    pub fn paragraph_lines(&self, text: &str, size: f32, bold: bool, width: f32, max_lines: u32) -> Result<Paragraph> {
        let whole = self.paragraph(text, size, bold, width)?;
        if whole.lines <= max_lines {
            return Ok(whole);
        }
        let cut = |chars: usize| {
            let end = text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i);
            format!("{}…", text[..end].trim_end())
        };
        // The most characters that still fit.
        let (mut fits, mut over) = (0, text.chars().count());
        while over - fits > 1 {
            let mid = usize::midpoint(fits, over);
            if self.paragraph(&cut(mid), size, bold, width)?.lines <= max_lines {
                fits = mid;
            } else {
                over = mid;
            }
        }
        self.paragraph(&cut(fits), size, bold, width)
    }

    /// An RGBA picture (straight alpha, `w`×`h`) as a Direct2D bitmap.
    pub fn rgba_bitmap(&self, w: u32, h: u32, rgba: &[u8]) -> Result<ID2D1Bitmap1> {
        let mut premultiplied = rgba.to_vec();
        for px in premultiplied.as_chunks_mut::<4>().0 {
            let a = u16::from(px[3]);
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
        let alpha = D2D1_ALPHA_MODE_PREMULTIPLIED;
        self.new_bitmap((w, h), w * 4, &premultiplied, DXGI_FORMAT_R8G8B8A8_UNORM, alpha)
    }

    /// An opaque RGBA picture (`w`×`h`, rows packed) as a Direct2D bitmap with zero CPU premultiplication.
    pub fn opaque_rgba_bitmap(&self, w: u32, h: u32, rgba: &[u8]) -> Result<ID2D1Bitmap1> {
        self.new_bitmap((w, h), w * 4, rgba, DXGI_FORMAT_R8G8B8A8_UNORM, D2D1_ALPHA_MODE_IGNORE)
    }

    /// Replaces the pixels of a bitmap made by [`Gfx::opaque_rgba_bitmap`] (same size).
    pub fn update_rgba(bitmap: &ID2D1Bitmap1, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
        if rgba.len() != w as usize * h as usize * 4 {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `rgba` holds the whole bitmap, `w * 4` bytes per row.
        unsafe { bitmap.CopyFromMemory(None, rgba.as_ptr().cast(), w * 4) }
    }

    /// Returns `(width, height)` of an already-created [`IDWriteTextLayout`].
    pub fn layout_metrics(layout: &IDWriteTextLayout) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: valid out-pointer on a live layout.
        if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
            (m.widthIncludingTrailingWhitespace, m.height)
        } else {
            (0.0, 0.0)
        }
    }

    /// A BGRA picture (opaque, `w`×`h`, rows packed) as a Direct2D bitmap.
    pub fn bgra_bitmap(&self, w: u32, h: u32, bgra: &[u8]) -> Result<ID2D1Bitmap1> {
        self.new_bitmap((w, h), w * 4, bgra, DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_IGNORE)
    }

    /// Replaces the pixels of a bitmap made by [`Gfx::bgra_bitmap`] (same size).
    pub fn update_bgra(bitmap: &ID2D1Bitmap1, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
        if bgra.len() != w as usize * h as usize * 4 {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `bgra` holds the whole bitmap, `w * 4` bytes per row.
        unsafe { bitmap.CopyFromMemory(None, bgra.as_ptr().cast(), w * 4) }
    }

    /// The x of the caret after `position` UTF-16 units of `layout`.
    pub fn caret_x(layout: &IDWriteTextLayout, position: u32) -> f32 {
        Self::caret_at(layout, position).0
    }

    /// The x, top and height of the caret after `position` UTF-16 units of `layout`.
    pub fn caret_at(layout: &IDWriteTextLayout, position: u32) -> (f32, f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        // SAFETY: the out-pointers are valid.
        let ok = unsafe { layout.HitTestTextPosition(position, false, &mut x, &mut y, &mut metrics) };
        if ok.is_ok() { (x, y, metrics.height) } else { (0.0, 0.0, 0.0) }
    }

    /// The position (UTF-16 units) of the caret nearest to a point of `layout`.
    pub fn position_at(layout: &IDWriteTextLayout, x: f32, y: f32) -> u32 {
        let (mut trailing, mut inside) = (Default::default(), Default::default());
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        // SAFETY: the out-pointers are valid.
        let ok = unsafe { layout.HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics) };
        if ok.is_err() {
            return 0;
        }
        metrics.textPosition + if trailing.as_bool() { metrics.length } else { 0 }
    }

    /// The boxes, one a line, of `length` UTF-16 units of `layout` from `start`.
    pub fn range_boxes(layout: &IDWriteTextLayout, start: u32, length: u32) -> Vec<D2D_RECT_F> {
        let mut count = 0;
        // SAFETY: asks only for the number of boxes: the call fails for want of a buffer and gives it.
        let _ = unsafe { layout.HitTestTextRange(start, length, 0.0, 0.0, None, &mut count) };
        let mut boxes = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
        // SAFETY: the buffer holds as many boxes as the call above asked for.
        let ok = unsafe { layout.HitTestTextRange(start, length, 0.0, 0.0, Some(&mut boxes), &mut count) };
        if ok.is_err() {
            return Vec::new();
        }
        boxes.iter().map(|b| rect(b.left, b.top, b.width, b.height)).collect()
    }

    fn icon(&self, data: &'static str) -> Option<ID2D1PathGeometry> {
        let key = data.as_ptr() as usize;
        if let Some(g) = self.icons.borrow().get(&key) {
            return g.clone();
        }
        let geometry = svg::parse(data).and_then(|figures| self.geometry(&figures).ok());
        self.icons.borrow_mut().insert(key, geometry.clone());
        geometry
    }

    fn geometry(&self, figures: &[svg::Figure]) -> Result<ID2D1PathGeometry> {
        // SAFETY: plain calls on a new geometry and its sink, closed before use.
        unsafe {
            let geometry: ID2D1PathGeometry = self.factory.CreatePathGeometry()?.cast()?;
            let sink = geometry.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            for f in figures {
                sink.BeginFigure(v2(f.start.0, f.start.1), D2D1_FIGURE_BEGIN_FILLED);
                for s in &f.segments {
                    match *s {
                        Segment::Line(x, y) => sink.AddLine(v2(x, y)),
                        Segment::Cubic(c) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: v2(c[0], c[1]),
                            point2: v2(c[2], c[3]),
                            point3: v2(c[4], c[5]),
                        }),
                    }
                }
                sink.EndFigure(if f.closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            }
            sink.Close()?;
            Ok(geometry)
        }
    }

    /// Draws off screen into a `w`×`h` bitmap and returns its premultiplied BGRA pixels (tests).
    pub fn render(&self, w: u32, h: u32, f: impl FnOnce(&Canvas<'_>) -> Result<()>) -> Result<Vec<u8>> {
        let props = |options| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: options,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let size = D2D_SIZE_U { width: w, height: h };
        let dc = &self.dc;
        // SAFETY: the bitmaps are created, drawn and read on this thread; the mapped memory is read within
        // `Map`/`Unmap`, row by row within `pitch × h`.
        unsafe {
            let target = dc.CreateBitmap(size, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET))?;
            dc.SetTarget(&target);
            dc.SetDpi(96.0, 96.0);
            dc.BeginDraw();
            let drawn = (|| {
                dc.SetTransform(&Matrix3x2::identity());
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                dc.Clear(Some(&D2D1_COLOR_F::default()));
                let solid = dc.CreateSolidColorBrush(&color(Rgba([0.0, 0.0, 0.0, 1.0])), None)?;
                f(&Canvas { dc, gfx: self, solid: &solid })
            })();
            let ended = dc.EndDraw(None, None);
            dc.SetTarget(None::<&ID2D1Image>);
            drawn.and(ended)?;
            read_back(&target, (w, h), 4)
        }
    }
}

/// The pixels of `bitmap` (`bytes` per pixel), rows packed. Read through Direct3D, whose `Map` waits for the copy:
/// Direct2D's could hand over rows the copy had not written yet (seen on the software renderer under load).
pub(crate) fn read_back(bitmap: &ID2D1Bitmap1, (w, h): (u32, u32), bytes: usize) -> Result<Vec<u8>> {
    // SAFETY: plain calls on the bitmap's own texture and a staging copy of it, on its device.
    let (_texture, context, staging) = unsafe {
        let texture: ID3D11Texture2D = bitmap.GetSurface()?.cast()?;
        let device = texture.GetDevice()?;
        let context = device.GetImmediateContext()?;
        let staging = vixeeny_platform::d3d::staging_for(&device, &texture, None)?;
        context.CopyResource(&staging, &texture);
        (texture, context, staging)
    };
    let row = w as usize * bytes;
    let packed = |rows: &[u8], stride: usize| {
        let mut out = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            out.extend_from_slice(&rows[y * stride..][..row]);
        }
        out
    };
    Ok(vixeeny_platform::d3d::read_staging(&context, &staging, h, packed)?)
}

/// Laid out text and its size, in pixels.
pub struct Paragraph {
    pub layout: IDWriteTextLayout,
    pub width: f32,
    pub height: f32,
    pub lines: u32,
}

/// Drawing on a Direct2D context, in pixels.
pub struct Canvas<'a> {
    pub dc: &'a ID2D1DeviceContext,
    pub gfx: &'a Gfx,
    solid: &'a ID2D1SolidColorBrush,
}

impl Canvas<'_> {
    fn set_brush(&self, c: Rgba) -> &ID2D1SolidColorBrush {
        // SAFETY: mutating color on a live solid-color brush belonging to `self.dc`.
        unsafe { self.solid.SetColor(&color(c)) };
        self.solid
    }

    pub fn brush(&self, c: Rgba) -> Result<ID2D1SolidColorBrush> {
        // SAFETY: plain creation call.
        unsafe { self.dc.CreateSolidColorBrush(&color(c), None) }
    }

    pub fn fill_rect(&self, r: D2D_RECT_F, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        // SAFETY: plain drawing call.
        unsafe { self.dc.FillRectangle(&r, brush) };
        Ok(())
    }

    pub fn fill_round(&self, r: D2D_RECT_F, radius: f32, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        let rounded = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
        // SAFETY: plain drawing call.
        unsafe { self.dc.FillRoundedRectangle(&rounded, brush) };
        Ok(())
    }

    /// A border of `width` inside `r`.
    pub fn stroke_round(&self, r: D2D_RECT_F, radius: f32, width: f32, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        let half = width / 2.0;
        let rounded = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: r.left + half, top: r.top + half, right: r.right - half, bottom: r.bottom - half },
            radiusX: (radius - half).max(0.0),
            radiusY: (radius - half).max(0.0),
        };
        // SAFETY: plain drawing call.
        unsafe { self.dc.DrawRoundedRectangle(&rounded, brush, width, None) };
        Ok(())
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        let e = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: radius, radiusY: radius };
        // SAFETY: plain drawing call.
        unsafe { self.dc.FillEllipse(&e, brush) };
        Ok(())
    }

    /// A ring of `width` inside the circle of `radius`.
    pub fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        let r = radius - width / 2.0;
        let e = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: r, radiusY: r };
        // SAFETY: plain drawing call.
        unsafe { self.dc.DrawEllipse(&e, brush, width, None) };
        Ok(())
    }

    /// `text` in the box `r`, vertically centred, leading, centred or trailing.
    pub fn text(&self, text: &str, r: D2D_RECT_F, size: f32, c: Rgba, align: Align) -> Result<()> {
        self.text_weighted(text, r, size, c, align, DWRITE_FONT_WEIGHT_NORMAL)
    }

    /// Semi-bold (`600`) `text` in the box `r`, vertically centred.
    pub fn text_semi(&self, text: &str, r: D2D_RECT_F, size: f32, c: Rgba, align: Align) -> Result<()> {
        self.text_weighted(text, r, size, c, align, DWRITE_FONT_WEIGHT_SEMI_BOLD)
    }

    fn text_weighted(
        &self,
        text: &str,
        r: D2D_RECT_F,
        size: f32,
        c: Rgba,
        align: Align,
        weight: DWRITE_FONT_WEIGHT,
    ) -> Result<()> {
        let format = self.gfx.format_with(size, Font::Ui, weight, align, true, false)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let brush = self.set_brush(c);
        // SAFETY: plain calls on live objects.
        unsafe {
            let layout = self.gfx.dwrite.CreateTextLayout(
                &wide,
                &format,
                (r.right - r.left).max(0.0),
                (r.bottom - r.top).max(0.0),
            )?;
            self.dc.DrawTextLayout(v2(r.left, r.top), &layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    /// A laid out text with its top-left corner at `(x, y)`.
    pub fn text_layout(&self, layout: &IDWriteTextLayout, x: f32, y: f32, c: Rgba) -> Result<()> {
        let brush = self.set_brush(c);
        // SAFETY: plain drawing call.
        unsafe {
            self.dc.DrawTextLayout(v2(x, y), layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    /// An icon (20×20 outline) drawn `size` pixels wide at `(x, y)`.
    pub fn icon(&self, data: &'static str, x: f32, y: f32, size: f32, c: Rgba) -> Result<()> {
        let Some(geometry) = self.gfx.icon(data) else {
            return Ok(());
        };
        let brush = self.set_brush(c);
        let mut old = Matrix3x2::identity();
        // SAFETY: plain state and drawing calls; the transform is restored.
        unsafe {
            self.dc.GetTransform(&mut old);
            let m = Matrix3x2::scale(size / 20.0, size / 20.0) * Matrix3x2::translation(x, y) * old;
            self.dc.SetTransform(&m);
            self.dc.FillGeometry(&geometry, brush, None::<&ID2D1Brush>);
            self.dc.SetTransform(&old);
        }
        Ok(())
    }

    /// The soft shadow of a rounded box (`blur` as in CSS, `dy` down).
    pub fn shadow(&self, r: D2D_RECT_F, radius: f32, blur: f32, dy: f32, c: Rgba) -> Result<()> {
        // SAFETY: the context's target is switched to a command list and back; the effect reads the closed list.
        unsafe {
            let list = self.dc.CreateCommandList()?;
            let target = self.dc.GetTarget()?;
            let mut old = Matrix3x2::identity();
            self.dc.GetTransform(&mut old);
            self.dc.SetTarget(&list);
            self.dc.SetTransform(&Matrix3x2::identity());
            let brush = self.set_brush(Rgba([0.0, 0.0, 0.0, 1.0]));
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush);
            self.dc.SetTarget(&target);
            self.dc.SetTransform(&old);
            list.Close()?;
            let effect = self.dc.CreateEffect(&CLSID_D2D1Shadow)?;
            effect.SetInput(0, &list, true);
            let deviation = blur / 2.0;
            effect.SetValue(
                D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &deviation.to_le_bytes(),
            )?;
            let mut rgba = [0u8; 16];
            for (i, v) in c.0.iter().enumerate() {
                rgba[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            effect.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &rgba)?;
            let output = effect.GetOutput()?;
            self.dc.DrawImage(
                &output,
                Some(&v2(0.0, dy)),
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
        }
        Ok(())
    }

    /// `bitmap` stretched over `r` without smoothing.
    pub fn pixels(&self, bitmap: &ID2D1Bitmap1, r: D2D_RECT_F) -> Result<()> {
        // SAFETY: plain drawing call.
        unsafe {
            self.dc.DrawBitmap(bitmap, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
        }
        Ok(())
    }

    /// `bitmap` scaled smoothly over `r`.
    pub fn picture(&self, bitmap: &ID2D1Bitmap1, r: D2D_RECT_F) -> Result<()> {
        // SAFETY: plain drawing call.
        unsafe {
            self.dc.DrawBitmap(bitmap, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
        Ok(())
    }

    /// Clips what follows to the axis-aligned rectangle `r` using the hardware scissor rect (zero offscreen layer)
    /// until [`Canvas::pop_clip`].
    pub fn push_clip(&self, r: D2D_RECT_F) {
        // SAFETY: paired with `pop_clip`.
        unsafe { self.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED) };
    }

    pub fn pop_clip(&self) {
        // SAFETY: pairs a `push_clip`.
        unsafe { self.dc.PopAxisAlignedClip() };
    }

    /// Clips what follows to the rounded box `r` until [`Canvas::pop_layer`].
    pub fn push_round_clip(&self, r: D2D_RECT_F, radius: f32) -> Result<()> {
        // SAFETY: the geometry is created on the context's factory and kept by the layer until `pop_layer`.
        unsafe {
            let mask = self.gfx.factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            })?;
            let mask: ID2D1Geometry = mask.cast()?;
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1e6, -1e6, 2e6, 2e6),
                geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None::<&ID2D1Layer>);
            // The layer holds its own reference.
            drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
        }
        Ok(())
    }

    pub fn pop_layer(&self) {
        // SAFETY: pairs a `push_round_clip`.
        unsafe { self.dc.PopLayer() };
    }

    /// Draws `f` moved by `(dx, dy)` and kept inside `clip` (pixels before the move): a part of a bigger drawing.
    pub fn part(&self, clip: D2D_RECT_F, (dx, dy): (f32, f32), f: impl FnOnce(&Self) -> Result<()>) -> Result<()> {
        let mut before = Matrix3x2::identity();
        // SAFETY: plain state calls, the clip and the transform put back as they were.
        unsafe {
            self.dc.GetTransform(&mut before);
            self.dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            self.dc.SetTransform(&(Matrix3x2::translation(dx, dy) * before));
        }
        let result = f(self);
        // SAFETY: as above.
        unsafe {
            self.dc.SetTransform(&before);
            self.dc.PopAxisAlignedClip();
        }
        result
    }

    /// Makes the rounded box `r` transparent, its edge smoothed: what is under the surface shows there.
    pub fn punch_round(&self, r: D2D_RECT_F, radius: f32) -> Result<()> {
        // SAFETY: plain state calls; the blend is put back.
        unsafe { self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY) };
        let result = self.fill_round(r, radius, Rgba([0.0, 0.0, 0.0, 0.0]));
        // SAFETY: as above.
        unsafe { self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER) };
        result
    }

    /// A linear gradient over `r` from `(x0, y0)` to `(x1, y1)` through `stops`.
    pub fn gradient(
        &self,
        r: D2D_RECT_F,
        radius: f32,
        from: (f32, f32),
        to: (f32, f32),
        stops: &[(f32, Rgba)],
    ) -> Result<()> {
        let stops: Vec<D2D1_GRADIENT_STOP> =
            stops.iter().map(|(position, c)| D2D1_GRADIENT_STOP { position: *position, color: color(*c) }).collect();
        // SAFETY: plain creation and drawing calls.
        unsafe {
            let target: &ID2D1RenderTarget = self.dc;
            let collection = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let brush = self.dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(from.0, from.1), endPoint: v2(to.0, to.1) },
                None,
                &collection,
            )?;
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
        }
        Ok(())
    }
}

/// An opaque 1×1 surface of colour `c`, to be scaled into rectangles by its visual.
pub fn solid(gfx: &Gfx, c: Rgba) -> Result<IDCompositionSurface> {
    let surface = gfx.surface(1, 1)?;
    gfx.draw(&surface, 1, 1, |canvas| canvas.fill_rect(rect(0.0, 0.0, 1.0, 1.0), c))?;
    Ok(surface)
}
