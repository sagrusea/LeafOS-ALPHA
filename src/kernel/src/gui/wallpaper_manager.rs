//! Desktop wallpaper presets and procedural surface generators.

use super::compositor::Surface;

const PIXEL_BYTES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WallpaperPreset {
    AuroraSlate,
    HorizonDusk,
    MinimalGrid,
}

impl WallpaperPreset {
    pub(super) const ALL: [Self; 3] = [Self::AuroraSlate, Self::HorizonDusk, Self::MinimalGrid];

    pub(super) const fn label(self) -> &'static [u8] {
        match self {
            Self::AuroraSlate => b"Aurora Slate",
            Self::HorizonDusk => b"Horizon Dusk",
            Self::MinimalGrid => b"Minimal Grid",
        }
    }

    pub(super) const fn swatch(self) -> (u8, u8, u8) {
        match self {
            Self::AuroraSlate => (28, 74, 86),
            Self::HorizonDusk => (64, 38, 50),
            Self::MinimalGrid => (28, 32, 38),
        }
    }
}

const BAYER_4X4: [i32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

fn lerp_u8(a: u8, b: u8, t: u32) -> u8 {
    let t = t.min(256);
    ((u32::from(a) * (256 - t) + u32::from(b) * t + 128) >> 8) as u8
}

fn clamp_u8(value: i32) -> u8 {
    if value < 0 {
        0
    } else if value > 255 {
        255
    } else {
        value as u8
    }
}

fn add_scaled(base: u8, add: u8, scale: u32) -> u8 {
    clamp_u8(i32::from(base) + ((i32::from(add) * scale as i32) >> 8))
}

fn blend_channel(base: u8, overlay: u8, alpha: u32) -> u8 {
    let alpha = alpha.min(256);
    ((u32::from(base) * (256 - alpha) + u32::from(overlay) * alpha + 128) >> 8) as u8
}

fn dither_offset(x: usize, y: usize) -> i32 {
    (BAYER_4X4[(y & 3) * 4 + (x & 3)] - 8) / 4
}

pub(super) fn generate_wallpaper(surface: &mut Surface, preset: WallpaperPreset) {
    let width = surface.width();
    let height = surface.height();
    if width == 0 || height == 0 {
        return;
    }
    let pixels = surface.pixels_mut();
    match preset {
        WallpaperPreset::AuroraSlate => generate_aurora_slate(pixels, width, height),
        WallpaperPreset::HorizonDusk => generate_horizon_dusk(pixels, width, height),
        WallpaperPreset::MinimalGrid => generate_minimal_grid(pixels, width, height),
    }
}

fn generate_aurora_slate(pixels: &mut [u8], width: usize, height: usize) {
    let w = width.max(1) as i64;
    let h = height.max(1) as i64;
    let cx1 = (w * 28) / 100;
    let cy1 = (h * 30) / 100;
    let r1 = ((w.max(h) * 55) / 100).max(1);
    let r1_sq = r1 * r1;
    let cx2 = (w * 78) / 100;
    let cy2 = (h * 72) / 100;
    let r2 = ((w.max(h) * 60) / 100).max(1);
    let r2_sq = r2 * r2;

    for y in 0..height {
        let v = ((y as i64) * 256 / h) as i32;
        for x in 0..width {
            let u = ((x as i64) * 256 / w) as i32;
            let t = ((u + v) >> 1).clamp(0, 256) as u32;
            let mut r = lerp_u8(10, 28, t);
            let mut g = lerp_u8(18, 74, t);
            let mut b = lerp_u8(38, 86, t);

            let dx1 = x as i64 - cx1;
            let dy1 = y as i64 - cy1;
            let d1 = dx1 * dx1 + dy1 * dy1;
            if d1 < r1_sq {
                let inv = 256 - ((d1 * 256) / r1_sq) as i32;
                let intensity = ((inv * inv) >> 8) as u32;
                let scale = (intensity * 70) >> 8;
                r = add_scaled(r, 40, scale);
                g = add_scaled(g, 190, scale);
                b = add_scaled(b, 170, scale);
            }

            let dx2 = x as i64 - cx2;
            let dy2 = y as i64 - cy2;
            let d2 = dx2 * dx2 + dy2 * dy2;
            if d2 < r2_sq {
                let inv = 256 - ((d2 * 256) / r2_sq) as i32;
                let intensity = ((inv * inv) >> 8) as u32;
                let scale = (intensity * 65) >> 8;
                r = add_scaled(r, 80, scale);
                g = add_scaled(g, 70, scale);
                b = add_scaled(b, 190, scale);
            }

            let dither = dither_offset(x, y);
            let offset = (y * width + x) * PIXEL_BYTES;
            pixels[offset] = clamp_u8(i32::from(r) + dither);
            pixels[offset + 1] = clamp_u8(i32::from(g) + dither);
            pixels[offset + 2] = clamp_u8(i32::from(b) + dither);
            pixels[offset + 3] = 0xff;
        }
    }
}

fn generate_horizon_dusk(pixels: &mut [u8], width: usize, height: usize) {
    let w = width.max(1) as i64;
    let h = height.max(1) as i64;
    let horizon_y = (h * 68) / 100;
    let cx = w / 2;
    let cx_sq = (cx * cx).max(1);
    let curve_depth = (h * 12) / 100;
    let glow_radius = ((h * 14) / 100).max(1);
    let blend_band = ((h * 4) / 100).max(1);

    for y in 0..height {
        let yi = y as i64;
        for x in 0..width {
            let dx = x as i64 - cx;
            let curve_offset = (dx * dx * curve_depth) / cx_sq;
            let curve_y = (horizon_y - curve_depth + curve_offset).max(1);

            let sky_t = ((yi * 256) / curve_y).clamp(0, 256) as u32;
            let sky_r = lerp_u8(10, 56, sky_t);
            let sky_g = lerp_u8(14, 35, sky_t);
            let sky_b = lerp_u8(38, 62, sky_t);

            let below_span = (h - curve_y).max(1);
            let ground_t = (((yi - curve_y) * 256) / below_span).clamp(0, 256) as u32;
            let gnd_r = lerp_u8(56, 22, ground_t);
            let gnd_g = lerp_u8(35, 18, ground_t);
            let gnd_b = lerp_u8(54, 26, ground_t);

            let mix =
                (((yi - (curve_y - blend_band)) * 256) / (blend_band * 2)).clamp(0, 256) as u32;
            let mut r = lerp_u8(sky_r, gnd_r, mix);
            let mut g = lerp_u8(sky_g, gnd_g, mix);
            let mut b = lerp_u8(sky_b, gnd_b, mix);

            let dist = (yi - curve_y).abs();
            if dist < glow_radius {
                let inv = 256 - ((dist * 256) / glow_radius) as i32;
                let intensity = ((inv * inv) >> 8) as u32;
                let scale = (intensity * 96) >> 8;
                r = add_scaled(r, 195, scale);
                g = add_scaled(g, 125, scale);
                b = add_scaled(b, 102, scale);
            }

            let dither = dither_offset(x, y);
            let offset = (y * width + x) * PIXEL_BYTES;
            pixels[offset] = clamp_u8(i32::from(r) + dither);
            pixels[offset + 1] = clamp_u8(i32::from(g) + dither);
            pixels[offset + 2] = clamp_u8(i32::from(b) + dither);
            pixels[offset + 3] = 0xff;
        }
    }
}

fn generate_minimal_grid(pixels: &mut [u8], width: usize, height: usize) {
    let w = width.max(1) as i64;
    let h = height.max(1) as i64;
    let cx = w / 2;
    let cy = h / 2;
    let max_d2 = (cx * cx + cy * cy).max(1);

    for y in 0..height {
        let v = ((y as i64) * 256 / h) as i32;
        for x in 0..width {
            let u = ((x as i64) * 256 / w) as i32;
            let t = ((u + v) >> 1).clamp(0, 256) as u32;
            let mut r = lerp_u8(28, 14, t);
            let mut g = lerp_u8(32, 17, t);
            let mut b = lerp_u8(38, 22, t);

            let major = x % 128 == 0 || y % 128 == 0;
            let minor = x % 32 == 0 || y % 32 == 0;
            if major {
                r = blend_channel(r, 78, 90);
                g = blend_channel(g, 92, 90);
                b = blend_channel(b, 108, 90);
            } else if minor {
                r = blend_channel(r, 58, 48);
                g = blend_channel(g, 68, 48);
                b = blend_channel(b, 80, 48);
            }

            let dx = x as i64 - cx;
            let dy = y as i64 - cy;
            let d2 = dx * dx + dy * dy;
            let vignette = (256 - ((d2 * 110) / max_d2)).clamp(0, 256) as u32;
            r = ((u32::from(r) * vignette + 128) >> 8) as u8;
            g = ((u32::from(g) * vignette + 128) >> 8) as u8;
            b = ((u32::from(b) * vignette + 128) >> 8) as u8;

            let offset = (y * width + x) * PIXEL_BYTES;
            pixels[offset] = r;
            pixels[offset + 1] = g;
            pixels[offset + 2] = b;
            pixels[offset + 3] = 0xff;
        }
    }
}
