// SPDX-License-Identifier: GPL-3.0-or-later
//! Images onto the system clipboard, in the format chosen for images.

use std::path::PathBuf;

use vixeeny_common::config::Image;
use vixeeny_image::{Bgra, ImageFormat};
use vixeeny_platform::PlatformError;
use vixeeny_platform::clipboard::ImageClip;

use crate::still::Encoded;

/// A file also saved remains usable if another application holds the clipboard.
pub fn after_save(
    settings: &Image,
    image: &Bgra<'_>,
    encoded: Option<Encoded<'_>>,
    name: &str,
) -> Result<(), crate::still::StillError> {
    if settings.copy_to_clipboard {
        copy_result(settings.keep_copy, copy_bgra(settings, image, encoded, name))?;
    }
    Ok(())
}

fn copy_result(saved: bool, result: anyhow::Result<()>) -> Result<(), crate::still::StillError> {
    if let Err(e) = result {
        if !saved {
            return Err(crate::still::StillError::Clipboard(e));
        }
        tracing::warn!("clipboard: {e:#}");
    }
    Ok(())
}

#[test]
fn clipboard_failure_is_fatal_only_without_a_saved_file() {
    assert!(copy_result(false, Err(anyhow::anyhow!("busy"))).is_err());
    assert!(copy_result(true, Err(anyhow::anyhow!("busy"))).is_ok());
    assert!(copy_result(false, Ok(())).is_ok());
}

/// Copies `image`: as PNG (lossless) or, in another chosen format, as a file of that format (see
/// `vixeeny_platform::clipboard`). A bitmap goes along in every case. `encoded`: the image already encoded with the
/// image settings (the file just saved), not encoded again then, and the clipboard's file is that one when it was
/// written. `name`: the file's name where it is pasted, without the extension (that of the saved file).
pub fn copy_bgra(settings: &Image, image: &Bgra<'_>, encoded: Option<Encoded<'_>>, name: &str) -> anyhow::Result<()> {
    let (format, settings) = crate::image_output(settings);
    let made;
    let Encoded { bytes, file } = match encoded {
        Some(encoded) => encoded,
        None => {
            made = vixeeny_image::encode(format, image, &settings)?;
            Encoded { bytes: &made, file: None }
        }
    };
    let file = match file {
        _ if format == ImageFormat::Png => None,
        Some(saved) => Some(saved.to_path_buf()),
        None => Some(clip_file(format, bytes, name)?),
    };
    let clip = ImageClip {
        png: (format == ImageFormat::Png).then_some(bytes),
        jpeg: (format == ImageFormat::Jpeg).then_some(bytes),
        file: file.as_deref(),
    };
    vixeeny_platform::clipboard::copy_image(image.width, image.height, image.stride, image.data, clip)
        .map_err(|e: PlatformError| anyhow::anyhow!("{e}"))
}

/// Writes the copied image where the clipboard can point to it. Only the latest copy is kept: the clipboard holds a
/// single image.
fn clip_file(format: ImageFormat, bytes: &[u8], name: &str) -> anyhow::Result<PathBuf> {
    let dir = vixeeny_common::paths::cache_dir().ok_or_else(|| anyhow::anyhow!("no cache folder"))?.join("clipboard");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.{}", vixeeny_common::naming::sanitize(name), format.extension()));
    std::fs::write(&path, bytes)?;
    Ok(path)
}
