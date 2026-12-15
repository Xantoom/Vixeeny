// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Adapter, CapsError, DriverCaps, HMODULE, c_void, caps, load, s, symbol, wide};
use crate::probe::{NOT_DESCRIBED, NvencGeneration, Tools};
use crate::registry::{Chroma, Family};

const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}
const CODECS: [(Family, u32); 4] = [
    (Family::H264, fourcc(b"AVC ")),
    (Family::Hevc, fourcc(b"HEVC")),
    (Family::Av1, fourcc(b"AV1 ")),
    (Family::Vp9, fourcc(b"VP9 ")),
];
const P010: u32 = fourcc(b"P010");
const Y210: u32 = fourcc(b"Y210");
const YUY2: u32 = fourcc(b"YUY2");
const AYUV: u32 = fourcc(b"AYUV");
const Y410: u32 = fourcc(b"Y410");
const MFX_IMPLCAPS_IMPLDESCSTRUCTURE: i32 = 1;
const MFX_IMPL_TYPE_HARDWARE: u32 = 2;

// mfxImplDescription (mfxcommon.h, 64-bit): `Impl` at 4, `Dev.DeviceID` at 312 + 16, `Enc` at 504.
const IMPL: usize = 4;
const DEVICE_ID: usize = 328;
const ENC: usize = 504;

/// mfxEncoderDescription, from `NumCodecs`.
#[repr(C)]
struct Encoders {
    version: u16,
    reserved: [u16; 7],
    num_codecs: u16,
    codecs: *const Codec,
}
#[repr(C)]
struct Codec {
    codec_id: u32,
    max_level: u16,
    bidirectional: u16,
    reserved: [u16; 7],
    num_profiles: u16,
    profiles: *const Profile,
}
#[repr(C)]
struct Profile {
    profile: u32,
    reserved: [u16; 7],
    num_mem_types: u16,
    mem_desc: *const MemDesc,
}
#[repr(C)]
struct Range {
    min: u32,
    max: u32,
    step: u32,
}
#[repr(C)]
struct MemDesc {
    handle_type: i32,
    width: Range,
    height: Range,
    reserved: [u16; 7],
    num_color_formats: u16,
    color_formats: *const u32,
}

type Query = unsafe extern "C" fn(i32, *mut u32) -> *mut *const u8;
type Release = unsafe extern "C" fn(*mut c_void) -> i32;

/// The oneVPL runtime of the Intel driver: in its DriverStore folder (what the oneVPL dispatcher looks up), else on
/// the search path.
fn runtime(adapter: &Adapter) -> Result<HMODULE, CapsError> {
    driver_store(adapter.device_id)
        .and_then(|dir| load(&format!("{dir}\\libmfx64-gen.dll")).ok())
        .map_or_else(|| load("libmfx64-gen.dll"), Ok)
}

/// `DriverStorePathForVPL` of the Intel display device `device_id`.
fn driver_store(device_id: u32) -> Option<String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DICS_FLAG_GLOBAL, DIGCF_PRESENT, DIREG_DRV, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiOpenDevRegKey,
    };
    use windows::Win32::System::Registry::{KEY_READ, RegCloseKey, RegQueryValueExW};
    use windows::core::GUID;
    const DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
    let wanted = format!("VEN_8086&DEV_{device_id:04X}");
    // SAFETY: SetupAPI enumeration of the present display devices; every handle is closed.
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&DISPLAY), PCWSTR::null(), None, DIGCF_PRESENT).ok()?;
        let mut found = None;
        for i in 0.. {
            let mut info =
                SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &raw mut info).is_err() {
                break;
            }
            let mut id = [0u16; 512];
            if SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut id), None).is_err() {
                continue;
            }
            let id = String::from_utf16_lossy(&id[..id.iter().position(|c| *c == 0).unwrap_or(0)]);
            if !id.to_uppercase().contains(&wanted) {
                continue;
            }
            let Ok(key) = SetupDiOpenDevRegKey(set, &info, DICS_FLAG_GLOBAL.0, 0, DIREG_DRV, KEY_READ.0) else {
                continue;
            };
            let name = wide("DriverStorePathForVPL");
            let mut path = [0u16; 1024];
            let mut size = std::mem::size_of_val(&path) as u32;
            let read = RegQueryValueExW(
                key,
                PCWSTR(name.as_ptr()),
                None,
                None,
                Some(path.as_mut_ptr().cast()),
                Some(&raw mut size),
            );
            let _ = RegCloseKey(key);
            if read.is_ok() {
                let len = path.iter().position(|c| *c == 0).unwrap_or(0);
                found = Some(String::from_utf16_lossy(&path[..len]).trim_end_matches('\\').to_owned());
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found
    }
}
use windows::core::PCWSTR;

pub fn query(adapter: &Adapter) -> Result<Vec<DriverCaps>, CapsError> {
    let module = runtime(adapter)?;
    // SAFETY: the exports of the oneVPL runtime, with their documented signatures. A Media SDK runtime (before
    // oneVPL) has neither: the caller falls back.
    let (query, release): (Query, Release) =
        unsafe { (symbol(module, s!("MFXQueryImplsDescription"))?, symbol(module, s!("MFXReleaseImplDescription"))?) };
    let mut n = 0;
    // SAFETY: a valid out-pointer; the array is released below.
    let list = unsafe { query(MFX_IMPLCAPS_IMPLDESCSTRUCTURE, &raw mut n) };
    if list.is_null() {
        return Err(CapsError::Runtime("MFXQueryImplsDescription failed".into()));
    }
    // SAFETY: `list` holds `n` descriptions, alive until released.
    let descriptions: Vec<*const u8> = unsafe { std::slice::from_raw_parts(list, n as usize) }.to_vec();
    // SAFETY: each description is an mfxImplDescription (offsets above).
    let ours = unsafe {
        let hardware: Vec<*const u8> = descriptions
            .into_iter()
            .filter(|d| (*d).add(IMPL).cast::<u32>().read_unaligned() == MFX_IMPL_TYPE_HARDWARE)
            .collect();
        hardware.iter().copied().find(|d| device_matches(*d, adapter.device_id)).or_else(|| hardware.first().copied())
    };
    let out = ours.map_or_else(Vec::new, |d| {
        // SAFETY: `d` is a live mfxImplDescription; `Enc` is at `ENC`.
        unsafe { encoders(&*d.add(ENC).cast::<Encoders>()) }
    });
    // SAFETY: the array returned by the query, released once.
    unsafe { release(list.cast()) };
    Ok(out)
}

/// `Dev.DeviceID` reads "<hex device id>/<n>".
///
/// # Safety
/// `description` is a live mfxImplDescription.
unsafe fn device_matches(description: *const u8, device_id: u32) -> bool {
    // SAFETY: a NUL-terminated field of 128 bytes.
    let field = unsafe { std::slice::from_raw_parts(description.add(DEVICE_ID), 128) };
    let text = String::from_utf8_lossy(&field[..field.iter().position(|c| *c == 0).unwrap_or(0)]);
    let hex = text.split('/').next().unwrap_or_default();
    u32::from_str_radix(hex.trim_start_matches("0x"), 16).is_ok_and(|id| id == device_id)
}

/// # Safety
/// `enc` is the live encoder description of a runtime.
unsafe fn encoders(enc: &Encoders) -> Vec<DriverCaps> {
    // SAFETY: arrays of the given lengths, per the oneVPL documentation.
    let slice = |p: *const Codec, n: u16| unsafe {
        if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p, usize::from(n)) }
    };
    let mut out = Vec::new();
    for codec in slice(enc.codecs, enc.num_codecs) {
        let Some(&(family, _)) = CODECS.iter().find(|(_, id)| *id == codec.codec_id) else {
            continue;
        };
        let mut formats = Vec::new();
        let mut max = (0, 0);
        // SAFETY: as above.
        unsafe {
            let profiles = if codec.profiles.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(codec.profiles, usize::from(codec.num_profiles))
            };
            for p in profiles {
                let mems = if p.mem_desc.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(p.mem_desc, usize::from(p.num_mem_types))
                };
                for m in mems {
                    max = (max.0.max(m.width.max), max.1.max(m.height.max));
                    if !m.color_formats.is_null() {
                        formats.extend_from_slice(std::slice::from_raw_parts(
                            m.color_formats,
                            usize::from(m.num_color_formats),
                        ));
                    }
                }
            }
        }
        let mut chroma = vec![Chroma::C420];
        if formats.iter().any(|f| [YUY2, Y210].contains(f)) {
            chroma.push(Chroma::C422);
        }
        if formats.iter().any(|f| [AYUV, Y410].contains(f)) {
            chroma.push(Chroma::C444);
        }
        out.push(caps(family, formats.contains(&P010), chroma, max));
    }
    // oneVPL describes no coding tool: only the speed of the media engine, known from its generation.
    let av1 = out.iter().any(|c| c.family == Family::Av1);
    for found in &mut out {
        found.tools = Some(Tools {
            max_bframes: NOT_DESCRIBED,
            bframe_ref_middle: false,
            lookahead: false,
            temporal_aq: false,
            engine_fps: engine_fps(av1, found.family),
            amf_throughput: [0; 4],
            engines: 0,
            lookahead_level: 0,
            generation: NvencGeneration::Turing,
        });
    }
    out
}

/// Frames of 1080p a second at the medium preset, the slowest chip of each generation in rigaya's measurements
/// (Dec. 2025, driver 32.0.101.8250): Core Ultra 7 258V for the engines with AV1 (Arc, Meteor Lake and later), else
/// Core i5-2410M for H.264 and Core i5-7500 for HEVC (its weakest codec there, VP9 taken as slow).
fn engine_fps(av1: bool, family: Family) -> u32 {
    match (av1, family) {
        (true, _) => 277,
        (false, Family::H264) => 141,
        (false, _) => 80,
    }
}

#[cfg(test)]
#[test]
fn layouts_match_the_header() {
    // Sizes and offsets of mfxcommon.h on 64-bit (computed from the header).
    assert_eq!(std::mem::offset_of!(Encoders, num_codecs), 16, "mfxcommon.h: Encoders.num_codecs at byte 16");
    assert_eq!(std::mem::offset_of!(Encoders, codecs), 24, "mfxcommon.h: Encoders.codecs at byte 24");
    assert_eq!(std::mem::size_of::<Codec>(), 32, "mfxcommon.h: Codec is 32 bytes");
    assert_eq!(std::mem::offset_of!(Codec, num_profiles), 22, "mfxcommon.h: Codec.num_profiles at byte 22");
    assert_eq!(std::mem::offset_of!(Codec, profiles), 24, "mfxcommon.h: Codec.profiles at byte 24");
    assert_eq!(std::mem::size_of::<Profile>(), 32, "mfxcommon.h: Profile is 32 bytes");
    assert_eq!(std::mem::offset_of!(Profile, num_mem_types), 18, "mfxcommon.h: Profile.num_mem_types at byte 18");
    assert_eq!(std::mem::offset_of!(Profile, mem_desc), 24, "mfxcommon.h: Profile.mem_desc at byte 24");
    assert_eq!(std::mem::size_of::<MemDesc>(), 56, "mfxcommon.h: MemDesc is 56 bytes");
    assert_eq!(std::mem::offset_of!(MemDesc, height), 16, "mfxcommon.h: MemDesc.height at byte 16");
    assert_eq!(
        std::mem::offset_of!(MemDesc, num_color_formats),
        42,
        "mfxcommon.h: MemDesc.num_color_formats at byte 42"
    );
    assert_eq!(std::mem::offset_of!(MemDesc, color_formats), 48, "mfxcommon.h: MemDesc.color_formats at byte 48");
}
