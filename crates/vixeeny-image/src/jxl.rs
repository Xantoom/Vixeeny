// SPDX-License-Identifier: GPL-3.0-or-later
//! JPEG XL through libjxl.

use std::ffi::c_void;
use std::ptr;

use crate::native as ffi;
use crate::{Bgra, Hdr, ImageError, JxlSettings};

struct Encoder(*mut ffi::JxlEncoder);
impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by `JxlEncoderCreate`, destroyed once.
        unsafe { ffi::JxlEncoderDestroy(self.0) };
    }
}

struct Runner(*mut c_void);
impl Drop for Runner {
    fn drop(&mut self) {
        // SAFETY: created by `JxlThreadParallelRunnerCreate`, destroyed once after the encoder.
        unsafe { ffi::JxlThreadParallelRunnerDestroy(self.0) };
    }
}

fn check(status: ffi::JxlEncoderStatus, what: &str) -> Result<(), ImageError> {
    if status == ffi::JxlEncoderStatus_JXL_ENC_SUCCESS {
        Ok(())
    } else {
        Err(ImageError::Jxl(format!("{what} (status {status})")))
    }
}

pub(crate) fn encode(image: &Bgra<'_>, settings: &JxlSettings) -> Result<Vec<u8>, ImageError> {
    let rgb = image.to_rgb();
    let mut srgb = ffi::JxlColorEncoding::default();
    // SAFETY: `srgb` is a valid out-pointer.
    unsafe { ffi::JxlColorEncodingSetToSRGB(&raw mut srgb, 0) };
    let samples = Samples {
        width: image.width,
        height: image.height,
        bits: 8,
        data_type: ffi::JxlDataType_JXL_TYPE_UINT8,
        bytes: &rgb,
        intensity_target: 0.0,
    };
    write(&samples, &srgb, settings)
}

/// 16 bits per sample, BT.2020 / PQ, with the brightest light it holds as its intensity target: the peak viewers tone
/// map from, rather than the 10 000 nits PQ can hold.
pub(crate) fn encode_hdr(image: &Hdr<'_>, settings: &JxlSettings) -> Result<Vec<u8>, ImageError> {
    // Native endianness, as the pixel format of `write` says.
    let bytes = image.to_pq_bytes(u16::to_ne_bytes);
    let colour = ffi::JxlColorEncoding {
        color_space: ffi::JxlColorSpace_JXL_COLOR_SPACE_RGB,
        white_point: ffi::JxlWhitePoint_JXL_WHITE_POINT_D65,
        primaries: ffi::JxlPrimaries_JXL_PRIMARIES_2100,
        transfer_function: ffi::JxlTransferFunction_JXL_TRANSFER_FUNCTION_PQ,
        rendering_intent: ffi::JxlRenderingIntent_JXL_RENDERING_INTENT_RELATIVE,
        ..ffi::JxlColorEncoding::default()
    };
    let samples = Samples {
        width: image.width,
        height: image.height,
        bits: 16,
        data_type: ffi::JxlDataType_JXL_TYPE_UINT16,
        bytes: &bytes,
        intensity_target: image.light().max_cll.max(image.sdr_white_nits),
    };
    write(&samples, &colour, settings)
}

/// Tightly packed RGB.
struct Samples<'a> {
    width: u32,
    height: u32,
    bits: u32,
    data_type: ffi::JxlDataType,
    bytes: &'a [u8],
    /// The brightest light, in nits; 0 lets libjxl choose from the colour encoding.
    intensity_target: f32,
}

fn write(samples: &Samples<'_>, colour: &ffi::JxlColorEncoding, settings: &JxlSettings) -> Result<Vec<u8>, ImageError> {
    // SAFETY: libjxl objects are created and destroyed through the RAII wrappers; the samples and the structs passed by
    // pointer outlive the calls that read them (libjxl copies the pixel data in `JxlEncoderAddImageFrame`).
    unsafe {
        // The runner must outlive the encoder: declared first, dropped last.
        let runner = Runner(ffi::JxlThreadParallelRunnerCreate(
            ptr::null(),
            ffi::JxlThreadParallelRunnerDefaultNumWorkerThreads(),
        ));
        let enc = Encoder(ffi::JxlEncoderCreate(ptr::null()));
        if enc.0.is_null() || runner.0.is_null() {
            return Err(ImageError::Jxl("out of memory".into()));
        }
        check(
            ffi::JxlEncoderSetParallelRunner(enc.0, Some(ffi::JxlThreadParallelRunner), runner.0),
            "parallel runner",
        )?;

        let mut info = ffi::JxlBasicInfo::default();
        ffi::JxlEncoderInitBasicInfo(&raw mut info);
        info.xsize = samples.width;
        info.ysize = samples.height;
        info.bits_per_sample = samples.bits;
        info.num_color_channels = 3;
        info.alpha_bits = 0;
        info.uses_original_profile = i32::from(settings.lossless);
        if samples.intensity_target > 0.0 {
            info.intensity_target = samples.intensity_target;
        }
        check(ffi::JxlEncoderSetBasicInfo(enc.0, &raw const info), "basic info")?;

        check(ffi::JxlEncoderSetColorEncoding(enc.0, colour), "colour encoding")?;

        let frame = ffi::JxlEncoderFrameSettingsCreate(enc.0, ptr::null());
        if frame.is_null() {
            return Err(ImageError::Jxl("frame settings".into()));
        }
        check(
            ffi::JxlEncoderFrameSettingsSetOption(
                frame,
                ffi::JxlEncoderFrameSettingId_JXL_ENC_FRAME_SETTING_EFFORT,
                i64::from(settings.effort.clamp(1, 9)),
            ),
            "effort",
        )?;
        if settings.lossless {
            check(ffi::JxlEncoderSetFrameLossless(frame, 1), "lossless")?;
        } else {
            check(ffi::JxlEncoderSetFrameDistance(frame, settings.distance.clamp(0.0, 25.0)), "distance")?;
        }
        let format = ffi::JxlPixelFormat {
            num_channels: 3,
            data_type: samples.data_type,
            endianness: ffi::JxlEndianness_JXL_NATIVE_ENDIAN,
            align: 0,
        };
        check(
            ffi::JxlEncoderAddImageFrame(
                frame,
                &raw const format,
                samples.bytes.as_ptr().cast::<c_void>(),
                samples.bytes.len(),
            ),
            "add frame",
        )?;
        ffi::JxlEncoderCloseInput(enc.0);

        let mut out = vec![0u8; 64 * 1024];
        let mut written = 0usize;
        loop {
            let mut next = out.as_mut_ptr().add(written);
            let mut avail = out.len() - written;
            let status = ffi::JxlEncoderProcessOutput(enc.0, &raw mut next, &raw mut avail);
            written = out.len() - avail;
            if status == ffi::JxlEncoderStatus_JXL_ENC_NEED_MORE_OUTPUT {
                out.resize(out.len() * 2, 0);
            } else {
                check(status, "process output")?;
                break;
            }
        }
        out.truncate(written);
        Ok(out)
    }
}

struct Decoder(*mut ffi::JxlDecoder);
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by `JxlDecoderCreate`, destroyed once.
        unsafe { ffi::JxlDecoderDestroy(self.0) };
    }
}

fn check_dec(status: ffi::JxlDecoderStatus, what: &str) -> Result<(), ImageError> {
    if status == ffi::JxlDecoderStatus_JXL_DEC_SUCCESS {
        Ok(())
    } else {
        Err(ImageError::Decode(format!("jxl {what} (status {status})")))
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::Decoded, ImageError> {
    // SAFETY: libjxl objects are created and destroyed through RAII wrappers; `bytes` outlives the decoder input, and
    // output buffers are sized from `JxlDecoderImageOutBufferSize` before being passed to libjxl.
    unsafe {
        let runner = Runner(ffi::JxlThreadParallelRunnerCreate(
            ptr::null(),
            ffi::JxlThreadParallelRunnerDefaultNumWorkerThreads(),
        ));
        let dec = Decoder(ffi::JxlDecoderCreate(ptr::null()));
        if dec.0.is_null() || runner.0.is_null() {
            return Err(ImageError::Decode("jxl: out of memory".into()));
        }
        check_dec(
            ffi::JxlDecoderSetParallelRunner(dec.0, Some(ffi::JxlThreadParallelRunner), runner.0),
            "parallel runner",
        )?;
        let events = ffi::JxlDecoderStatus_JXL_DEC_BASIC_INFO
            | ffi::JxlDecoderStatus_JXL_DEC_COLOR_ENCODING
            | ffi::JxlDecoderStatus_JXL_DEC_FULL_IMAGE;
        check_dec(ffi::JxlDecoderSubscribeEvents(dec.0, events), "subscribe")?;
        check_dec(ffi::JxlDecoderSetInput(dec.0, bytes.as_ptr(), bytes.len()), "set input")?;
        ffi::JxlDecoderCloseInput(dec.0);

        let mut info = ffi::JxlBasicInfo::default();
        let mut is_pq = false;
        let mut got_image = false;
        let mut icc: Option<Vec<u8>> = None;
        let mut rgba8: Vec<u8> = Vec::new();
        let mut rgb_f32: Vec<f32> = Vec::new();

        loop {
            let status = ffi::JxlDecoderProcessInput(dec.0);
            if status == ffi::JxlDecoderStatus_JXL_DEC_BASIC_INFO {
                check_dec(ffi::JxlDecoderGetBasicInfo(dec.0, &raw mut info), "basic info")?;
                crate::decode::check_size(u64::from(info.xsize), u64::from(info.ysize))?;
            } else if status == ffi::JxlDecoderStatus_JXL_DEC_COLOR_ENCODING {
                let mut enc = ffi::JxlColorEncoding::default();
                let got_enc = ffi::JxlDecoderGetColorAsEncodedProfile(
                    dec.0,
                    ffi::JxlColorProfileTarget_JXL_COLOR_PROFILE_TARGET_DATA,
                    &raw mut enc,
                );
                if got_enc == ffi::JxlDecoderStatus_JXL_DEC_SUCCESS
                    && enc.primaries == ffi::JxlPrimaries_JXL_PRIMARIES_2100
                    && enc.transfer_function == ffi::JxlTransferFunction_JXL_TRANSFER_FUNCTION_PQ
                {
                    is_pq = true;
                } else {
                    let mut size = 0usize;
                    let s = ffi::JxlDecoderGetICCProfileSize(
                        dec.0,
                        ffi::JxlColorProfileTarget_JXL_COLOR_PROFILE_TARGET_DATA,
                        &raw mut size,
                    );
                    if s == ffi::JxlDecoderStatus_JXL_DEC_SUCCESS && size > 0 {
                        let mut profile = vec![0u8; size];
                        if ffi::JxlDecoderGetColorAsICCProfile(
                            dec.0,
                            ffi::JxlColorProfileTarget_JXL_COLOR_PROFILE_TARGET_DATA,
                            profile.as_mut_ptr(),
                            size,
                        ) == ffi::JxlDecoderStatus_JXL_DEC_SUCCESS
                        {
                            icc = Some(profile);
                        }
                    }
                }
            } else if status == ffi::JxlDecoderStatus_JXL_DEC_NEED_IMAGE_OUT_BUFFER {
                if is_pq {
                    let format = ffi::JxlPixelFormat {
                        num_channels: 3,
                        data_type: ffi::JxlDataType_JXL_TYPE_FLOAT,
                        endianness: ffi::JxlEndianness_JXL_NATIVE_ENDIAN,
                        align: 0,
                    };
                    let mut size = 0usize;
                    check_dec(
                        ffi::JxlDecoderImageOutBufferSize(dec.0, &raw const format, &raw mut size),
                        "buffer size",
                    )?;
                    rgb_f32.resize(size / size_of::<f32>(), 0.0);
                    check_dec(
                        ffi::JxlDecoderSetImageOutBuffer(
                            dec.0,
                            &raw const format,
                            rgb_f32.as_mut_ptr().cast::<c_void>(),
                            rgb_f32.len() * size_of::<f32>(),
                        ),
                        "set out buffer",
                    )?;
                } else {
                    let format = ffi::JxlPixelFormat {
                        num_channels: 4,
                        data_type: ffi::JxlDataType_JXL_TYPE_UINT8,
                        endianness: ffi::JxlEndianness_JXL_NATIVE_ENDIAN,
                        align: 0,
                    };
                    let mut size = 0usize;
                    check_dec(
                        ffi::JxlDecoderImageOutBufferSize(dec.0, &raw const format, &raw mut size),
                        "buffer size",
                    )?;
                    rgba8.resize(size, 0);
                    check_dec(
                        ffi::JxlDecoderSetImageOutBuffer(
                            dec.0,
                            &raw const format,
                            rgba8.as_mut_ptr().cast::<c_void>(),
                            rgba8.len(),
                        ),
                        "set out buffer",
                    )?;
                }
            } else if status == ffi::JxlDecoderStatus_JXL_DEC_FULL_IMAGE {
                got_image = true;
                break;
            } else if status == ffi::JxlDecoderStatus_JXL_DEC_SUCCESS {
                break;
            } else {
                return Err(ImageError::Decode(format!("jxl decode failed (status {status})")));
            }
        }

        if !got_image || info.xsize == 0 || info.ysize == 0 {
            return Err(ImageError::Decode("jxl: no image frame".into()));
        }
        let pixels = info.xsize as usize * info.ysize as usize;
        if is_pq {
            if rgb_f32.len() != pixels * 3 {
                return Err(ImageError::Decode("jxl: truncated HDR frame".into()));
            }
            let signal: Vec<[f32; 3]> = rgb_f32.as_chunks::<3>().0.to_vec();
            Ok(crate::Decoded {
                width: info.xsize,
                height: info.ysize,
                bgra: crate::hdr::pq_to_sdr(info.xsize, info.ysize, &signal),
            })
        } else {
            if rgba8.len() != pixels * 4 {
                return Err(ImageError::Decode("jxl: truncated SDR frame".into()));
            }
            Ok(crate::decode::finish(info.xsize, info.ysize, rgba8, icc.as_deref()))
        }
    }
}
