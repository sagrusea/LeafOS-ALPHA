//! Shared no_std decoder for wallpaper loading and user-space applications.
use alloc::vec::Vec;

mod jpeg;
pub use jpeg::decode_frame;

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_file: usize,
    max_width: usize,
    max_height: usize,
    pixels: usize,
    coefficients: usize,
}

pub const WALLPAPER: Limits = Limits {
    max_file: 16 << 20,
    max_width: 8192,
    max_height: 8192,
    pixels: 4096 * 2160,
    coefficients: 32 << 20,
};

pub const PHOTO: Limits = Limits {
    max_file: 64 << 20,
    max_width: 16384,
    max_height: 16384,
    pixels: 25_165_824,
    coefficients: 96 << 20,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unsupported,
    TooLarge,
    NoMemory,
}

use Error::*;
type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    width: usize,
    height: usize,
    source: (usize, usize),
    scale: usize,
    pixels: Vec<u8>,
}

impl Limits {
    fn check(self, width: usize, height: usize) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Invalid);
        }
        if width > self.max_width || height > self.max_height || width > self.pixels / height {
            return Err(TooLarge);
        }
        Ok(())
    }

    pub fn decode(self, bytes: &[u8]) -> Result<Image> {
        self.decode_for(bytes, usize::MAX, usize::MAX)
    }

    /// Decode at the smallest JPEG scale that still covers the fitted viewport.
    /// The original dimensions and progressive storage limits always apply.
    pub fn decode_for(self, bytes: &[u8], w: usize, h: usize) -> Result<Image> {
        if w == 0 || h == 0 {
            return Err(Invalid);
        }
        if bytes.len() > self.max_file {
            return Err(TooLarge);
        }
        match bytes {
            [b'B', b'M', ..] => bmp(bytes, self),
            [0xff, 0xd8, rest @ ..] => jpeg::decode(rest, self, w, h),
            _ => Err(Unsupported),
        }
    }
}

impl Image {
    // Both formats validate dimensions before computing strides or allocating.
    fn new(width: usize, height: usize) -> Result<Self> {
        Self::scaled(width, height, 1)
    }

    fn scaled(sw: usize, sh: usize, scale: usize) -> Result<Self> {
        let (width, height) = (sw.div_ceil(scale), sh.div_ceil(scale));
        let size = width * height * 4;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(size).map_err(|_| NoMemory)?;
        pixels.resize(size, 0);
        Ok(Self {
            width,
            height,
            source: (sw, sh),
            scale,
            pixels,
        })
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn needs_detail(&self, w: usize, h: usize) -> bool {
        self.scale > 1 && self.source.0 / self.scale < w && self.source.1 / self.scale < h
    }

    pub fn source_dimensions(&self) -> (usize, usize) {
        self.source
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Center the image in a strided RGBX rectangle, keeping the surrounding background.
    /// Validate the complete destination before the first write.
    pub fn fit(&self, dst: &mut [u8], stride: usize, w: usize, h: usize) -> Result<()> {
        if w == 0
            || h == 0
            || w > stride
            || stride > dst.len() / 4
            || (h - 1) > (dst.len() / 4 - w) / stride
        {
            return Err(Invalid);
        }
        let (sw, sh) = self.source;
        if (w, h) == (sw, sh) && stride == w && self.scale == 1 {
            dst[..self.pixels.len()].copy_from_slice(self.pixels());
            return Ok(());
        }
        if w > usize::MAX / (2 * sh.max(sw)) || h > usize::MAX / (2 * sh.max(sw)) {
            return Err(Invalid);
        }
        let (dw, dh) = if w * sh <= h * sw {
            (w, (w * sh / sw).max(1))
        } else {
            ((h * sw / sh).max(1), h)
        };
        let start = ((h - dh) / 2 * stride + (w - dw) / 2) * 4;
        let denom = 2 * dw * self.scale;
        let step = (2 * sw) / denom;
        let rem = (2 * sw) % denom;
        let first = (sw / denom, sw % denom);
        for y in 0..dh {
            let sy = (2 * y + 1) * sh / (2 * dh) / self.scale;
            let src = &self.pixels[sy * self.width * 4..(sy + 1) * self.width * 4];
            let offset = start + y * stride * 4;
            let row = &mut dst[offset..offset + dw * 4];
            if dw == self.width && sw % self.scale == 0 {
                row.copy_from_slice(src);
            } else {
                // Advance the pixel-center numerator by 2*sw without a divide per pixel.
                let (mut sx, mut phase) = first;
                for pixel in row.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&src[sx * 4..sx * 4 + 4]);
                    sx += step;
                    if phase >= denom - rem {
                        phase -= denom - rem;
                        sx += 1;
                    } else {
                        phase += rem;
                    }
                }
            }
        }
        Ok(())
    }
}

fn bmp(data: &[u8], limits: Limits) -> Result<Image> {
    let header = data.get(..54).ok_or(Invalid)?;
    let word = |i| u16::from_le_bytes([header[i], header[i + 1]]);
    let dword = |i| u32::from(word(i)) | (u32::from(word(i + 2)) << 16);
    let size = dword(2) as usize;
    let offset = dword(10) as usize;
    let dib = dword(14) as usize;
    if !matches!(dib, 40 | 52 | 56 | 108 | 124) || dword(30) != 0 || !matches!(word(28), 24 | 32) {
        return Err(Unsupported);
    }
    let width = dword(18) as i32;
    let height = dword(22) as i32;
    if width <= 0 || height == 0 || word(26) != 1 || offset < 14 + dib || size > data.len() {
        return Err(Invalid);
    }
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    limits.check(w, h)?;
    let bpp = usize::from(word(28) / 8);
    let stride = (w * bpp + 3) & !3;
    let len = stride.checked_mul(h).ok_or(TooLarge)?;
    if len > size.saturating_sub(offset) || (dword(34) != 0 && dword(34) as usize != len) {
        return Err(Invalid);
    }
    let mut image = Image::new(w, h)?;
    for (y, row) in image.pixels.chunks_exact_mut(w * 4).enumerate() {
        let start = offset + if height < 0 { y } else { h - 1 - y } * stride;
        for (src, dst) in data[start..start + w * bpp]
            .chunks_exact(bpp)
            .zip(row.chunks_exact_mut(4))
        {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
    }
    Ok(image)
}
