// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Adapter, CapsError, DriverCaps, Interface, c_void, caps, device, load, s, symbol, wide};
use crate::probe::{NvencGeneration, Tools};
use crate::registry::{Chroma, Family};

/// The names one codec's component goes by (VideoEncoderVCE.h, VideoEncoderHEVC.h, VideoEncoderAV1.h).
struct Codec {
    family: Family,
    component: &'static str,
    usage: &'static str,
    preset: &'static str,
    /// The speed, balanced and quality presets.
    presets: [i64; 3],
    /// The capability saying it has B-frames (none for HEVC in FFmpeg), then the B-frame pattern and the most
    /// consecutive ones.
    bframes: Option<(&'static str, &'static str, &'static str)>,
    preanalysis: &'static str,
    max_throughput: &'static str,
}

const COMPONENTS: [Codec; 3] = [
    Codec {
        family: Family::H264,
        component: "AMFVideoEncoderVCE_AVC",
        usage: "Usage",
        preset: "QualityPreset",
        presets: [1, 0, 2],
        bframes: Some(("BFrames", "BPicturesPattern", "MaxConsecutiveBPictures")),
        preanalysis: "PreAnalysis",
        max_throughput: "MaxThroughput",
    },
    Codec {
        family: Family::Hevc,
        component: "AMFVideoEncoderHW_HEVC",
        usage: "HevcUsage",
        preset: "HevcQualityPreset",
        presets: [10, 5, 0],
        bframes: None,
        preanalysis: "HevcPreAnalysis",
        max_throughput: "HevcMaxThroughput",
    },
    Codec {
        family: Family::Av1,
        component: "AMFVideoEncoderHW_AV1",
        usage: "Av1Usage",
        preset: "Av1QualityPreset",
        presets: [100, 70, 30],
        bframes: Some(("AV1BFrames", "Av1BPicturesPattern", "Av1MaxConsecutiveBPictures")),
        preanalysis: "Av1PreAnalysis",
        max_throughput: "Av1CapMaxThroughput",
    },
];
/// The transcoding usage, Vixeeny's, the same value for every codec.
const USAGE_TRANSCODING: i64 = 0;
/// The B-frames whose cost is asked (see [`crate::registry::Encoder::fit_tools`]).
const ASKED_BFRAMES: i64 = 2;
/// The most B-frames FFmpeg gives AMF.
const MAX_BFRAMES: u32 = 3;
/// Frames of 1080p a second at the balanced preset, the slowest chip of each generation in rigaya's measurements
/// (Dec. 2025, driver 25.11.1): Radeon 860M for the engines with AV1 (RDNA 3 and later, 194 for H.264), Ryzen 3
/// 3200G's Vega for the older ones (107).
const ENGINE_FPS_AV1: u32 = 194;
const ENGINE_FPS_OLDER: u32 = 107;
const AMF_DX11_0: i32 = 110;
const AMF_SURFACE_P010: i32 = 10;
const AMF_ACCEL_NOT_SUPPORTED: i32 = -1;

// Positions in the C vtables of the AMF headers.
const RELEASE: usize = 1;
const FACTORY_CREATE_CONTEXT: usize = 0;
const FACTORY_CREATE_COMPONENT: usize = 1;
const CONTEXT_TERMINATE: usize = 13;
const CONTEXT_INIT_DX11: usize = 18;
const COMPONENT_GET_CAPS: usize = 26;
const STORAGE_SET_PROPERTY: usize = 3;
const STORAGE_GET_PROPERTY: usize = 4;
const CAPS_ACCELERATION_TYPE: usize = 13;
const CAPS_INPUT: usize = 14;
const IO_WIDTH_RANGE: usize = 3;
const IO_HEIGHT_RANGE: usize = 4;
const IO_FORMAT_COUNT: usize = 6;
const IO_FORMAT_AT: usize = 7;

const AMF_VARIANT_BOOL: i32 = 1;
const AMF_VARIANT_INT64: i32 = 2;

/// `AMFVariantStruct`: its type, then a union of 16 bytes aligned on 8.
#[repr(C)]
struct Variant {
    kind: i32,
    value: [u64; 2],
}
const _: () = assert!(std::mem::size_of::<Variant>() == 24, "AMFVariantStruct is 24 bytes in the AMF headers");

/// An AMF interface: a pointer to its vtable.
#[repr(C)]
struct Object {
    vtable: *const *const c_void,
}

/// Entry `i` of `object`'s vtable as the function type `F`.
///
/// # Safety
/// `object` is a live AMF interface and `F` the type of that entry.
unsafe fn method<F>(object: *mut Object, i: usize) -> F {
    // SAFETY: per the caller; vtables are arrays of function pointers.
    unsafe { std::mem::transmute_copy(&*(*object).vtable.add(i)) }
}

/// Releases an AMF interface when dropped.
struct Owned(*mut Object);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a live interface; `Release` is entry 1 of every vtable.
            unsafe { method::<unsafe extern "system" fn(*mut Object) -> i32>(self.0, RELEASE)(self.0) };
        }
    }
}

type QueryVersion = unsafe extern "C" fn(*mut u64) -> i32;
type Init = unsafe extern "C" fn(u64, *mut *mut Object) -> i32;

pub fn query(adapter: &Adapter) -> Result<Vec<DriverCaps>, CapsError> {
    let module = load("amfrt64.dll")?;
    // SAFETY: the exports of amfrt64.dll, with their documented signatures.
    let (version, init): (QueryVersion, Init) =
        unsafe { (symbol(module, s!("AMFQueryVersion"))?, symbol(module, s!("AMFInit"))?) };
    let mut runtime = 0;
    let mut factory = std::ptr::null_mut();
    // SAFETY: valid out-pointers; the runtime's own version is always accepted.
    if unsafe { version(&raw mut runtime) } != 0
        // SAFETY: as above.
        || unsafe { init(runtime, &raw mut factory) } != 0
        || factory.is_null()
    {
        return Err(CapsError::Runtime("AMFInit failed".into()));
    }
    let device = device(adapter)?;
    let mut context = std::ptr::null_mut();
    // SAFETY: the factory's CreateContext; the factory is static (never released).
    unsafe {
        method::<unsafe extern "system" fn(*mut Object, *mut *mut Object) -> i32>(factory, FACTORY_CREATE_CONTEXT)(
            factory,
            &raw mut context,
        )
    };
    if context.is_null() {
        return Err(CapsError::Runtime("AMF context failed".into()));
    }
    let context = Owned(context);
    // SAFETY: InitDX11 on a live context with a live device.
    let status = unsafe {
        method::<unsafe extern "system" fn(*mut Object, *mut c_void, i32) -> i32>(context.0, CONTEXT_INIT_DX11)(
            context.0,
            device.as_raw(),
            AMF_DX11_0,
        )
    };
    if status != 0 {
        return Ok(Vec::new()); // not an AMD encoder this runtime can drive
    }
    let mut out = Vec::new();
    for codec in &COMPONENTS {
        // SAFETY: the calls below follow the AMF headers' vtables on live interfaces.
        let found = unsafe { component(factory, &context, codec) };
        out.extend(found);
    }
    let engine_fps = if out.iter().any(|c| c.family == Family::Av1) { ENGINE_FPS_AV1 } else { ENGINE_FPS_OLDER };
    for found in &mut out {
        if let Some(tools) = &mut found.tools {
            tools.engine_fps = engine_fps;
        }
    }
    // SAFETY: Terminate on the live context, before it is released.
    unsafe { method::<unsafe extern "system" fn(*mut Object) -> i32>(context.0, CONTEXT_TERMINATE)(context.0) };
    drop(context);
    drop(device);
    Ok(out)
}

/// The capabilities of one encoder component, without initialising it.
///
/// # Safety
/// `factory` and `context` are live AMF interfaces.
unsafe fn component(factory: *mut Object, context: &Owned, codec: &Codec) -> Option<DriverCaps> {
    let id = wide(codec.component);
    let mut component = std::ptr::null_mut();
    // SAFETY: per the caller.
    let status = unsafe {
        method::<unsafe extern "system" fn(*mut Object, *mut Object, *const u16, *mut *mut Object) -> i32>(
            factory,
            FACTORY_CREATE_COMPONENT,
        )(factory, context.0, id.as_ptr(), &raw mut component)
    };
    if status != 0 || component.is_null() {
        return None;
    }
    let component = Owned(component);
    // SAFETY: GetCaps on the live component.
    let all = unsafe { caps_of(&component) }?;
    // SAFETY: GetAccelerationType on the live caps.
    let accel =
        unsafe { method::<unsafe extern "system" fn(*mut Object) -> i32>(all.0, CAPS_ACCELERATION_TYPE)(all.0) };
    if accel == AMF_ACCEL_NOT_SUPPORTED {
        return None;
    }
    // SAFETY: GetProperty on the live caps.
    let flag = |name: &str| unsafe { flag(all.0, name) };
    let bframes = codec.bframes.filter(|(cap, _, _)| flag(cap));
    let tools = Tools {
        max_bframes: if bframes.is_some() { MAX_BFRAMES } else { 0 },
        bframe_ref_middle: false,
        lookahead: flag(codec.preanalysis),
        temporal_aq: false,
        engine_fps: 0,
        // SAFETY: the live component.
        amf_throughput: unsafe { throughput(&component, codec, bframes.is_some()) },
        engines: 0,
        lookahead_level: 0,
        generation: NvencGeneration::Turing,
    };
    let mut input = std::ptr::null_mut();
    // SAFETY: GetInputCaps on the live caps.
    unsafe {
        method::<unsafe extern "system" fn(*mut Object, *mut *mut Object) -> i32>(all.0, CAPS_INPUT)(
            all.0,
            &raw mut input,
        )
    };
    if input.is_null() {
        return None;
    }
    let input = Owned(input);
    type Range = unsafe extern "system" fn(*mut Object, *mut i32, *mut i32);
    let (mut w0, mut w1, mut h0, mut h1) = (0, 0, 0, 0);
    // SAFETY: GetWidthRange / GetHeightRange / GetNumOfFormats / GetFormatAt on the live input caps, with valid
    // out-pointers.
    let formats: Vec<i32> = unsafe {
        method::<Range>(input.0, IO_WIDTH_RANGE)(input.0, &raw mut w0, &raw mut w1);
        method::<Range>(input.0, IO_HEIGHT_RANGE)(input.0, &raw mut h0, &raw mut h1);
        let n = method::<unsafe extern "system" fn(*mut Object) -> i32>(input.0, IO_FORMAT_COUNT)(input.0);
        (0..n)
            .filter_map(|i| {
                let (mut format, mut native) = (0i32, 0u8);
                let status = method::<unsafe extern "system" fn(*mut Object, i32, *mut i32, *mut u8) -> i32>(
                    input.0,
                    IO_FORMAT_AT,
                )(input.0, i, &raw mut format, &raw mut native);
                (status == 0).then_some(format)
            })
            .collect()
    };
    let max = (u32::try_from(w1).unwrap_or(0), u32::try_from(h1).unwrap_or(0));
    let mut found = caps(codec.family, formats.contains(&AMF_SURFACE_P010), vec![Chroma::C420], max);
    found.tools = Some(tools);
    Some(found)
}

/// The capabilities of `component` as its properties stand.
///
/// # Safety
/// `component` is a live `AMFComponent`.
unsafe fn caps_of(component: &Owned) -> Option<Owned> {
    let mut caps = std::ptr::null_mut();
    // SAFETY: GetCaps on the live component, with a valid out-pointer.
    unsafe {
        method::<unsafe extern "system" fn(*mut Object, *mut *mut Object) -> i32>(component.0, COMPONENT_GET_CAPS)(
            component.0,
            &raw mut caps,
        )
    };
    (!caps.is_null()).then_some(Owned(caps))
}

/// The macroblocks a second the engine keeps up with at the speed, balanced and quality presets, then the quality
/// one with [`ASKED_BFRAMES`] (0: not said). The driver answers for the properties set (OBS lowers its preset on
/// the same answer), without the encoder being opened.
///
/// # Safety
/// `component` is a live `AMFComponent`, not initialised.
unsafe fn throughput(component: &Owned, codec: &Codec, bframes: bool) -> [u64; 4] {
    let set = |name: &str, value: i64| {
        let name = wide(name);
        let value = Variant { kind: AMF_VARIANT_INT64, value: [value as u64, 0] };
        // SAFETY: SetProperty of AMFPropertyStorage on the live component; the variant is passed by value, as the C
        // header declares it.
        unsafe {
            method::<unsafe extern "system" fn(*mut Object, *const u16, Variant) -> i32>(
                component.0,
                STORAGE_SET_PROPERTY,
            )(component.0, name.as_ptr(), value)
        }
    };
    let read = || {
        // SAFETY: per this function's caller.
        unsafe { caps_of(component) }
            // SAFETY: the live caps just taken.
            .and_then(|caps| unsafe { int(caps.0, codec.max_throughput) })
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(0)
    };
    let mut out = [0; 4];
    if set(codec.usage, USAGE_TRANSCODING) != 0 {
        return out;
    }
    for (slot, preset) in out.iter_mut().zip(codec.presets) {
        if set(codec.preset, preset) == 0 {
            *slot = read();
        }
    }
    if let Some((_, pattern, consecutive)) = codec.bframes.filter(|_| bframes)
        && set(codec.preset, codec.presets[2]) == 0
        && set(consecutive, ASKED_BFRAMES) == 0
        && set(pattern, ASKED_BFRAMES) == 0
    {
        out[3] = read();
    }
    out
}

/// The integer capability `name` of `caps`.
///
/// # Safety
/// `caps` is a live `AMFCaps`.
unsafe fn int(caps: *mut Object, name: &str) -> Option<i64> {
    let name = wide(name);
    let mut value = Variant { kind: 0, value: [0; 2] };
    // SAFETY: GetProperty of AMFPropertyStorage, with a valid out-pointer; an integer holds no reference to
    // release.
    let status = unsafe {
        method::<unsafe extern "system" fn(*mut Object, *const u16, *mut Variant) -> i32>(caps, STORAGE_GET_PROPERTY)(
            caps,
            name.as_ptr(),
            &raw mut value,
        )
    };
    (status == 0 && value.kind == AMF_VARIANT_INT64).then_some(value.value[0] as i64)
}

/// The boolean capability `name` of `caps` (false when it lacks it).
///
/// # Safety
/// `caps` is a live `AMFCaps`.
unsafe fn flag(caps: *mut Object, name: &str) -> bool {
    let name = wide(name);
    let mut value = Variant { kind: 0, value: [0; 2] };
    // SAFETY: GetProperty of AMFPropertyStorage, with a valid out-pointer; a boolean holds no reference to release.
    let status = unsafe {
        method::<unsafe extern "system" fn(*mut Object, *const u16, *mut Variant) -> i32>(caps, STORAGE_GET_PROPERTY)(
            caps,
            name.as_ptr(),
            &raw mut value,
        )
    };
    status == 0 && value.kind == AMF_VARIANT_BOOL && value.value[0] & 0xff != 0
}
