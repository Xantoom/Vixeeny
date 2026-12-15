// SPDX-License-Identifier: GPL-3.0-or-later
//! What a GPU's video encoder can do, as its driver describes it: NVENC (NVIDIA), AMF (AMD) and oneVPL (Intel) each
//! answer a capability query. Nothing is encoded and no encoder is set up, so the probe does not disturb the GPU (a few
//! seconds of trial sessions made the screen flicker on a VRR monitor).
//!
//! The structures below mirror the vendors' C headers (`nvEncodeAPI.h` 13.0, AMF 1.5 `public/include`, oneVPL 2.x
//! `mfxcommon.h`); only the parts that are read are spelled out.

use std::ffi::c_void;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_VIDEO_SUPPORT, ID3D11Device};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{GUID, Interface, PCSTR, PCWSTR, s};

use crate::probe::{Adapter, DriverCaps, Tools};
use crate::registry::{Chroma, Family, Vendor};

/// Why a driver cannot be asked what it encodes.
#[derive(Debug, thiserror::Error)]
pub enum CapsError {
    /// A system call failed (`what`: the call, or the library loaded).
    #[error("{what}: {source}")]
    Os {
        what: String,
        #[source]
        source: windows::core::Error,
    },
    /// The runtime is there but refuses, or lacks a function.
    #[error("{0}")]
    Runtime(String),
}

fn os(what: impl Into<String>) -> impl FnOnce(windows::core::Error) -> CapsError {
    let what = what.into();
    move |source| CapsError::Os { what, source }
}

/// The encoders of `adapter`'s GPU, one entry per codec it can encode. `Err` when the driver cannot be asked (no
/// runtime, or one too old to describe itself).
pub fn query(adapter: &Adapter) -> Result<Vec<DriverCaps>, CapsError> {
    match adapter.vendor {
        Vendor::Nvidia => nvenc::query(adapter),
        Vendor::Amd => amf::query(adapter),
        Vendor::Intel => vpl::query(adapter),
        Vendor::None => Ok(Vec::new()),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Loads a driver library: a bare name from the system folder only (where the drivers put them), never from the current
/// folder or the `PATH`; a full path from there, with what it needs from its own folder.
fn load(name: &str) -> Result<HMODULE, CapsError> {
    let name16 = wide(name);
    let flags = if name.contains('\\') {
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32
    } else {
        LOAD_LIBRARY_SEARCH_SYSTEM32
    };
    // SAFETY: a NUL-terminated name; the module stays loaded for the life of the process (the probe is a short-lived
    // child).
    unsafe { LoadLibraryExW(PCWSTR(name16.as_ptr()), None, flags) }.map_err(os(name))
}

/// The address of `name` in `module`, as the function type `F`.
///
/// # Safety
/// `F` must be the function pointer type of that export.
unsafe fn symbol<F>(module: HMODULE, name: PCSTR) -> Result<F, CapsError> {
    // SAFETY: the module is loaded and `name` is NUL terminated.
    let found = unsafe { GetProcAddress(module, name) }
        // SAFETY: `name` is a NUL-terminated literal.
        .ok_or_else(|| CapsError::Runtime(format!("no {}", unsafe { name.display() })))?;
    // SAFETY: the caller names the right type; both are plain function pointers.
    Ok(unsafe { std::mem::transmute_copy(&found) })
}

/// A D3D11 device on the `index`-th GPU of `vendor_id` (the order of DXGI, like [`Adapter::index`]).
fn device(adapter: &Adapter) -> Result<ID3D11Device, CapsError> {
    let gpu = vixeeny_platform::d3d::adapter(adapter.vendor_id, adapter.index as usize)
        .ok_or_else(|| CapsError::Runtime(format!("{} is gone", adapter.name)))?;
    vixeeny_platform::d3d::device(Some(&gpu), D3D_DRIVER_TYPE_UNKNOWN, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
        .map(|(device, _)| device)
        .map_err(|e| CapsError::Runtime(format!("D3D11 device: {e}")))
}

fn caps(family: Family, ten_bit: bool, chroma: Vec<Chroma>, max: (u32, u32)) -> DriverCaps {
    DriverCaps { family, ten_bit, chroma, max, tools: None }
}

mod amf;
mod nvenc;
mod vpl;

#[cfg(test)]
mod tests {
    #[test]
    fn driver_libraries_load_from_the_system_folder() {
        assert!(super::load("kernel32.dll").is_ok());
        // A library of the system folder by its full path, with what it needs beside it.
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert!(super::load(&format!(r"{system}\System32\kernel32.dll")).is_ok());
        // An NVIDIA driver is found where it installs its library.
        if std::path::Path::new(&format!(r"{system}\System32\nvEncodeAPI64.dll")).exists() {
            assert!(super::load("nvEncodeAPI64.dll").is_ok());
        }
        assert!(super::load("not-a-driver-vixeeny.dll").is_err());
    }
}
