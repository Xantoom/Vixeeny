// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Adapter, CapsError, DriverCaps, GUID, Interface, Tools, c_void, caps, device, load, s, symbol};
use crate::probe::NvencGeneration;
use crate::registry::{Chroma, Family};

/// The API version FFmpeg's NVENC is built with (`nv-codec-headers` of the pinned build). A driver that cannot open
/// a session at this version is one FFmpeg refuses too.
const MAJOR: u32 = 13;
const MINOR: u32 = 0;
const VERSION: u32 = MAJOR | (MINOR << 24);
const fn struct_version(v: u32) -> u32 {
    VERSION | (v << 16) | (0x7 << 28)
}

// NV_ENC_CAPS
const NUM_MAX_BFRAMES: u32 = 0;
const WIDTH_MAX: u32 = 16;
const HEIGHT_MAX: u32 = 17;
const SUPPORT_YUV444_ENCODE: u32 = 33;
const SUPPORT_LOOKAHEAD: u32 = 37;
const SUPPORT_TEMPORAL_AQ: u32 = 38;
const SUPPORT_10BIT_ENCODE: u32 = 39;
const SUPPORT_BFRAME_REF_MODE: u32 = 43;
/// `SUPPORT_BFRAME_REF_MODE` bit: the middle B-frame as a reference.
const BFRAME_REF_MIDDLE: i32 = 2;
const NUM_ENCODER_ENGINES: u32 = 49;
const SUPPORT_LOOKAHEAD_LEVEL: u32 = 56;
const SUPPORT_YUV422_ENCODE: u32 = 59;

const CODECS: [(Family, GUID); 3] = [
    (Family::H264, GUID::from_u128(0x6bc82762_4e63_4ca4_aa85_1e50f321f6bf)),
    (Family::Hevc, GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603)),
    (Family::Av1, GUID::from_u128(0x0a352289_0aa7_4759_862d_5d15cd16d254)),
];

/// NV_ENCODE_API_FUNCTION_LIST: the entries, after `version` and `reserved`.
#[repr(C)]
struct FunctionList {
    version: u32,
    reserved: u32,
    entries: [*const c_void; 320],
}
// Positions in `entries`.
const GET_ENCODE_GUID_COUNT: usize = 1;
const GET_ENCODE_GUIDS: usize = 4;
const GET_ENCODE_CAPS: usize = 7;
const DESTROY_ENCODER: usize = 27;
const OPEN_ENCODE_SESSION_EX: usize = 29;

/// NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS
#[repr(C)]
struct OpenParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

/// NV_ENC_CAPS_PARAM
#[repr(C)]
struct CapsParam {
    version: u32,
    caps_to_query: u32,
    reserved: [u32; 62],
}

type CreateInstance = unsafe extern "system" fn(*mut FunctionList) -> i32;
type MaxVersion = unsafe extern "system" fn(*mut u32) -> i32;
type OpenSession = unsafe extern "system" fn(*mut OpenParams, *mut *mut c_void) -> i32;
type GuidCount = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
type Guids = unsafe extern "system" fn(*mut c_void, *mut GUID, u32, *mut u32) -> i32;
type Caps = unsafe extern "system" fn(*mut c_void, GUID, *mut CapsParam, *mut i32) -> i32;
type Destroy = unsafe extern "system" fn(*mut c_void) -> i32;

pub fn query(adapter: &Adapter) -> Result<Vec<DriverCaps>, CapsError> {
    let module = load("nvEncodeAPI64.dll")?;
    // SAFETY: the exports of nvEncodeAPI64.dll, with their documented signatures.
    let (max_version, create): (MaxVersion, CreateInstance) = unsafe {
        (symbol(module, s!("NvEncodeAPIGetMaxSupportedVersion"))?, symbol(module, s!("NvEncodeAPICreateInstance"))?)
    };
    let mut max = 0;
    // SAFETY: a valid out-pointer.
    if unsafe { max_version(&raw mut max) } != 0 || max < (MAJOR << 4 | MINOR) {
        // FFmpeg would refuse this driver: no NVENC.
        return Ok(Vec::new());
    }
    let mut list = FunctionList { version: struct_version(2), reserved: 0, entries: [std::ptr::null(); 320] };
    // SAFETY: `list` is a zeroed function list with its version set.
    if unsafe { create(&raw mut list) } != 0 {
        return Err(CapsError::Runtime("NvEncodeAPICreateInstance failed".into()));
    }
    let entry = |i: usize| -> Result<*const c_void, CapsError> {
        let f = list.entries[i];
        if f.is_null() { Err(CapsError::Runtime(format!("NVENC entry {i} missing"))) } else { Ok(f) }
    };
    // SAFETY: the entries hold the documented function types at these positions.
    let (open, count, guids, get_caps, destroy): (OpenSession, GuidCount, Guids, Caps, Destroy) = unsafe {
        (
            std::mem::transmute::<*const c_void, OpenSession>(entry(OPEN_ENCODE_SESSION_EX)?),
            std::mem::transmute::<*const c_void, GuidCount>(entry(GET_ENCODE_GUID_COUNT)?),
            std::mem::transmute::<*const c_void, Guids>(entry(GET_ENCODE_GUIDS)?),
            std::mem::transmute::<*const c_void, Caps>(entry(GET_ENCODE_CAPS)?),
            std::mem::transmute::<*const c_void, Destroy>(entry(DESTROY_ENCODER)?),
        )
    };
    let device = device(adapter)?;
    let mut params = OpenParams {
        version: struct_version(1),
        device_type: 0, // NV_ENC_DEVICE_TYPE_DIRECTX
        device: device.as_raw(),
        reserved: std::ptr::null_mut(),
        api_version: VERSION,
        reserved1: [0; 253],
        reserved2: [std::ptr::null_mut(); 64],
    };
    let mut encoder = std::ptr::null_mut();
    // SAFETY: valid parameters; the device outlives the session (destroyed below).
    if unsafe { open(&raw mut params, &raw mut encoder) } != 0 || encoder.is_null() {
        // No NVENC on this GPU (or every session is taken).
        return Ok(Vec::new());
    }
    let mut n = 0;
    // SAFETY: a live session and a valid out-pointer.
    unsafe { count(encoder, &raw mut n) };
    let mut found = vec![GUID::zeroed(); n as usize];
    let mut got = 0;
    // SAFETY: `found` holds `n` GUIDs.
    unsafe { guids(encoder, found.as_mut_ptr(), n, &raw mut got) };
    found.truncate(got as usize);
    let cap = |codec: GUID, which: u32| -> i32 {
        let mut param = CapsParam { version: struct_version(1), caps_to_query: which, reserved: [0; 62] };
        let mut value = 0;
        // SAFETY: a live session, a valid parameter block and out-pointer.
        let status = unsafe { get_caps(encoder, codec, &raw mut param, &raw mut value) };
        if status == 0 { value } else { 0 }
    };
    // AV1 came with Ada, 4:2:2 with Blackwell.
    let generation = if CODECS.iter().any(|&(_, guid)| found.contains(&guid) && cap(guid, SUPPORT_YUV422_ENCODE) != 0) {
        NvencGeneration::Blackwell
    } else if CODECS.iter().any(|&(family, guid)| family == Family::Av1 && found.contains(&guid)) {
        NvencGeneration::Ada
    } else {
        NvencGeneration::Turing
    };
    let out = CODECS
        .iter()
        .filter(|(_, guid)| found.contains(guid))
        .map(|&(family, guid)| {
            let mut chroma = vec![Chroma::C420];
            if cap(guid, SUPPORT_YUV422_ENCODE) != 0 {
                chroma.push(Chroma::C422);
            }
            if cap(guid, SUPPORT_YUV444_ENCODE) != 0 {
                chroma.push(Chroma::C444);
            }
            let max =
                (u32::try_from(cap(guid, WIDTH_MAX)).unwrap_or(0), u32::try_from(cap(guid, HEIGHT_MAX)).unwrap_or(0));
            let mut found = caps(family, cap(guid, SUPPORT_10BIT_ENCODE) != 0, chroma, max);
            found.tools = Some(Tools {
                max_bframes: u32::try_from(cap(guid, NUM_MAX_BFRAMES)).unwrap_or(0),
                bframe_ref_middle: cap(guid, SUPPORT_BFRAME_REF_MODE) & BFRAME_REF_MIDDLE != 0,
                lookahead: cap(guid, SUPPORT_LOOKAHEAD) != 0,
                temporal_aq: cap(guid, SUPPORT_TEMPORAL_AQ) != 0,
                engine_fps: 0,
                amf_throughput: [0; 4],
                engines: u32::try_from(cap(guid, NUM_ENCODER_ENGINES)).unwrap_or(0),
                lookahead_level: u32::try_from(cap(guid, SUPPORT_LOOKAHEAD_LEVEL)).unwrap_or(0),
                generation,
            });
            found
        })
        .collect();
    // SAFETY: the session opened above, destroyed once.
    unsafe { destroy(encoder) };
    drop(device);
    Ok(out)
}

#[cfg(test)]
#[test]
fn layouts_match_the_header() {
    // Offsets of nvEncodeAPI.h on 64-bit Windows.
    assert_eq!(std::mem::offset_of!(OpenParams, api_version), 24, "nvEncodeAPI.h: OpenParams.api_version at byte 24");
    assert_eq!(std::mem::size_of::<OpenParams>(), 1552, "nvEncodeAPI.h: OpenParams is 1552 bytes");
    assert_eq!(std::mem::size_of::<CapsParam>(), 256, "nvEncodeAPI.h: CapsParam is 256 bytes");
    assert_eq!(std::mem::offset_of!(FunctionList, entries), 8, "nvEncodeAPI.h: FunctionList.entries at byte 8");
}
