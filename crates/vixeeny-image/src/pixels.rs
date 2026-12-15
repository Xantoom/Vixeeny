// SPDX-License-Identifier: GPL-3.0-or-later
use crate::ImageError;

/// Borrowed 8-bit BGRA pixels, rows `stride` bytes apart. Alpha is ignored.
#[derive(Debug, Clone, Copy)]
pub struct Bgra<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: &'a [u8],
}

impl<'a> Bgra<'a> {
    pub fn new(width: u32, height: u32, stride: usize, data: &'a [u8]) -> Self {
        Self { width, height, stride, data }
    }

    pub(crate) fn validate(&self) -> Result<(), ImageError> {
        if self.width == 0 || self.height == 0 {
            return Err(ImageError::BadBuffer("empty image"));
        }
        let Some(row) = (self.width as usize).checked_mul(4) else {
            return Err(ImageError::BadBuffer("image dimensions overflow"));
        };
        let Some(needed) = self.stride.checked_mul(self.height as usize - 1).and_then(|n| n.checked_add(row)) else {
            return Err(ImageError::BadBuffer("image dimensions overflow"));
        };
        if self.stride < row || self.data.len() < needed {
            return Err(ImageError::BadBuffer("buffer smaller than width × height"));
        }
        Ok(())
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let (stride, row, data) = (self.stride, self.width as usize * 4, self.data);
        (0..self.height as usize).map(move |y| &data[y * stride..y * stride + row])
    }

    /// Tightly packed RGB.
    #[cfg(any(feature = "native-codecs", test))]
    pub(crate) fn to_rgb(self) -> Vec<u8> {
        use rayon::prelude::*;
        let (w, h, stride, data) = (self.width as usize, self.height as usize, self.stride, self.data);
        let row_rgb = w * 3;
        let mut out = vec![0u8; row_rgb * h];
        let write_row = |(y, dst): (usize, &mut [u8])| {
            let src = &data[y * stride..y * stride + w * 4];
            for (o, px) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *o = [px[2], px[1], px[0]];
            }
        };
        if w * h >= (1 << 16) {
            out.par_chunks_mut(row_rgb).enumerate().for_each(write_row);
        } else {
            out.chunks_mut(row_rgb).enumerate().for_each(write_row);
        }
        out
    }
}
