//! Window-local pixel surfaces and damage-driven composition.
//!
//! Surfaces use a stable RGBA byte layout. The framebuffer driver is the only
//! layer that converts this layout into the GOP's native pixel byte order.

use crate::framebuffer::font::get_glyph_coverage;
use alloc::vec::Vec;

pub(super) const MAX_DAMAGE_RECTS: usize = 32;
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

fn generate_wallpaper(surface: &mut Surface, preset: WallpaperPreset) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Rect {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) width: usize,
    pub(super) height: usize,
}

impl Rect {
    pub(super) const fn new(x: usize, y: usize, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub(super) fn right(self) -> usize {
        self.x.saturating_add(self.width)
    }

    pub(super) fn bottom(self) -> usize {
        self.y.saturating_add(self.height)
    }

    pub(super) fn intersection(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if x < right && y < bottom {
            Some(Self::new(x, y, right - x, bottom - y))
        } else {
            None
        }
    }

    pub(super) fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
    }

    fn touches(self, other: Self) -> bool {
        self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }
}

#[derive(Clone, Copy)]
pub(super) struct DamageBatch {
    rects: [Option<Rect>; MAX_DAMAGE_RECTS],
    length: usize,
}

impl DamageBatch {
    pub(super) fn iter(&self) -> impl Iterator<Item = Rect> + '_ {
        self.rects[..self.length].iter().flatten().copied()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub(super) fn copy_rects(&self, output: &mut [(usize, usize, usize, usize)]) -> usize {
        let mut copied = 0;
        for rect in self.iter().take(output.len()) {
            output[copied] = (rect.x, rect.y, rect.width, rect.height);
            copied += 1;
        }
        copied
    }
}

#[derive(Clone, Copy)]
struct DamageTracker {
    rects: [Option<Rect>; MAX_DAMAGE_RECTS],
    length: usize,
}

impl DamageTracker {
    const fn new() -> Self {
        Self {
            rects: [None; MAX_DAMAGE_RECTS],
            length: 0,
        }
    }

    fn add(&mut self, rect: Rect, screen: Rect) {
        let Some(mut merged) = rect.intersection(screen) else {
            return;
        };

        // Coalesce overlapping or adjacent rectangles. Re-check from the start
        // after each merge because the enlarged rectangle may touch an earlier
        // entry that it did not touch before.
        let mut index = 0;
        while index < self.length {
            let existing = self.rects[index].expect("occupied damage slot");
            if merged.touches(existing) {
                merged = merged.union(existing);
                self.remove(index);
                index = 0;
            } else {
                index += 1;
            }
        }

        if self.length < MAX_DAMAGE_RECTS {
            self.rects[self.length] = Some(merged);
            self.length += 1;
            return;
        }

        // Bounded fallback: collapse the full set to one safe bounding region.
        let mut all = merged;
        for rect in self.rects.iter().take(self.length).flatten().copied() {
            all = all.union(rect);
        }
        self.rects = [None; MAX_DAMAGE_RECTS];
        self.rects[0] = Some(all);
        self.length = 1;
    }

    fn remove(&mut self, index: usize) {
        if index >= self.length {
            return;
        }
        for cursor in index..self.length - 1 {
            self.rects[cursor] = self.rects[cursor + 1];
        }
        self.length -= 1;
        self.rects[self.length] = None;
    }

    fn take(&mut self) -> DamageBatch {
        let batch = DamageBatch {
            rects: self.rects,
            length: self.length,
        };
        self.rects = [None; MAX_DAMAGE_RECTS];
        self.length = 0;
        batch
    }
}

/// An independent, transparent RGBA backing surface for one window.
pub(super) struct Surface {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Surface {
    pub(super) fn new(width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let byte_len = width.checked_mul(height)?.checked_mul(PIXEL_BYTES)?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(byte_len).ok()?;
        pixels.resize(byte_len, 0);
        Some(Self {
            width,
            height,
            pixels,
        })
    }

    fn resize(&mut self, width: usize, height: usize) -> bool {
        if width == self.width && height == self.height {
            return true;
        }
        let Some(byte_len) = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(PIXEL_BYTES))
        else {
            return false;
        };
        if width == 0 || height == 0 {
            return false;
        }
        let mut pixels = Vec::new();
        if pixels.try_reserve_exact(byte_len).is_err() {
            return false;
        }
        pixels.resize(byte_len, 0);
        self.width = width;
        self.height = height;
        self.pixels = pixels;
        true
    }

    pub(super) fn width(&self) -> usize {
        self.width
    }

    pub(super) fn height(&self) -> usize {
        self.height
    }

    pub(super) fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub(super) fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    pub(super) fn clear_transparent(&mut self) {
        self.pixels.fill(0);
    }

    pub(super) fn fill_rect(&mut self, rect: Rect, color: (u8, u8, u8)) {
        let bounds = Rect::new(0, 0, self.width, self.height);
        let Some(rect) = rect.intersection(bounds) else {
            return;
        };
        for y in rect.y..rect.bottom() {
            let start = (y * self.width + rect.x) * PIXEL_BYTES;
            let end = (y * self.width + rect.right()) * PIXEL_BYTES;
            for pixel in self.pixels[start..end].chunks_exact_mut(PIXEL_BYTES) {
                pixel[0] = color.0;
                pixel[1] = color.1;
                pixel[2] = color.2;
                pixel[3] = 0xff;
            }
        }
    }

    pub(super) fn draw_text(&mut self, x: usize, y: usize, text: &[u8], color: (u8, u8, u8)) {
        for (index, byte) in text.iter().copied().enumerate() {
            let Some(origin_x) = index
                .checked_mul(9)
                .and_then(|offset| x.checked_add(offset))
            else {
                break;
            };
            let glyph = get_glyph_coverage(byte);
            for row in 0..8 {
                for column in 0..8 {
                    let coverage = glyph[row * 8 + column];
                    if coverage != 0 {
                        self.blend_pixel(
                            origin_x.saturating_add(column),
                            y.saturating_add(row),
                            color,
                            coverage,
                        );
                    }
                }
            }
        }
    }

    fn blend_pixel(&mut self, x: usize, y: usize, color: (u8, u8, u8), coverage: u8) {
        if coverage == u8::MAX {
            self.set_pixel(x, y, color);
            return;
        }
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = (y * self.width + x) * PIXEL_BYTES;
        let inverse = u16::from(u8::MAX - coverage);
        let coverage = u16::from(coverage);
        let pixels = &mut self.pixels[offset..offset + PIXEL_BYTES];
        for (destination, source) in pixels[..3].iter_mut().zip([color.0, color.1, color.2]) {
            *destination =
                ((u16::from(source) * coverage + u16::from(*destination) * inverse + 127) / 255)
                    as u8;
        }
        pixels[3] = 0xff;
    }

    fn set_pixel(&mut self, x: usize, y: usize, color: (u8, u8, u8)) {
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = (y * self.width + x) * PIXEL_BYTES;
        self.pixels[offset] = color.0;
        self.pixels[offset + 1] = color.1;
        self.pixels[offset + 2] = color.2;
        self.pixels[offset + 3] = 0xff;
    }

    /// Composite this surface at `(origin_x, origin_y)` into `destination`,
    /// touching only pixels inside the supplied destination-space clip.
    fn composite_into(
        &self,
        destination: &mut Surface,
        origin_x: usize,
        origin_y: usize,
        clip: Rect,
    ) {
        let Some(target) = Rect::new(origin_x, origin_y, self.width, self.height)
            .intersection(clip)
            .and_then(|rect| {
                rect.intersection(Rect::new(0, 0, destination.width, destination.height))
            })
        else {
            return;
        };

        let source_x = target.x - origin_x;
        let source_y = target.y - origin_y;
        for row in 0..target.height {
            let source_row_start = ((source_y + row) * self.width + source_x) * PIXEL_BYTES;
            let destination_row_start =
                ((target.y + row) * destination.width + target.x) * PIXEL_BYTES;
            let row_bytes = target.width * PIXEL_BYTES;
            let source_row = &self.pixels[source_row_start..source_row_start + row_bytes];
            let destination_row =
                &mut destination.pixels[destination_row_start..destination_row_start + row_bytes];
            let mut column = 0;
            while column < target.width {
                let offset = column * PIXEL_BYTES;
                let alpha = self.pixels[source_row_start + offset + 3];
                if alpha == 0 {
                    column += 1;
                    continue;
                }
                if alpha == 0xff {
                    let run_start = column;
                    column += 1;
                    while column < target.width && source_row[column * PIXEL_BYTES + 3] == 0xff {
                        column += 1;
                    }
                    let start = run_start * PIXEL_BYTES;
                    let end = column * PIXEL_BYTES;
                    destination_row[start..end].copy_from_slice(&source_row[start..end]);
                    continue;
                }
                let inverse = 0xff - u16::from(alpha);
                let alpha = u16::from(alpha);
                for channel in 0..3 {
                    let source = u16::from(source_row[offset + channel]);
                    let dest = u16::from(destination_row[offset + channel]);
                    destination_row[offset + channel] =
                        ((source * alpha + dest * inverse) / 0xff) as u8;
                }
                destination_row[offset + 3] = 0xff;
                column += 1;
            }
        }
    }
}

struct WindowLayer {
    id: u32,
    bounds: Rect,
    surface: Surface,
    seen: bool,
    revision: u64,
    focused: bool,
    z_rank: usize,
}

/// Damage-tracking compositor. Layers are kept in bottom-to-top z order.
pub(super) struct Compositor {
    screen: Rect,
    output: Surface,
    wallpaper: Surface,
    wallpaper_preset: WallpaperPreset,
    layers: Vec<WindowLayer>,
    damage: DamageTracker,
}

impl Compositor {
    pub(super) fn new(width: usize, height: usize) -> Option<Self> {
        let output = Surface::new(width, height)?;
        let mut wallpaper = Surface::new(width, height)?;
        let wallpaper_preset = WallpaperPreset::AuroraSlate;
        generate_wallpaper(&mut wallpaper, wallpaper_preset);
        let mut layers = Vec::new();
        layers.try_reserve_exact(super::MAX_WINDOWS).ok()?;
        Some(Self {
            screen: Rect::new(0, 0, width, height),
            output,
            wallpaper,
            wallpaper_preset,
            layers,
            damage: DamageTracker::new(),
        })
    }

    pub(super) fn wallpaper_preset(&self) -> WallpaperPreset {
        self.wallpaper_preset
    }

    pub(super) fn set_wallpaper_preset(&mut self, preset: WallpaperPreset) {
        if self.wallpaper_preset == preset {
            return;
        }
        self.wallpaper_preset = preset;
        generate_wallpaper(&mut self.wallpaper, preset);
        self.mark_full_damage();
    }

    pub(super) fn cycle_wallpaper_preset(&mut self) -> WallpaperPreset {
        let index = WallpaperPreset::ALL
            .iter()
            .position(|&preset| preset == self.wallpaper_preset)
            .unwrap_or(0);
        let next = WallpaperPreset::ALL[(index + 1) % WallpaperPreset::ALL.len()];
        self.set_wallpaper_preset(next);
        next
    }

    pub(super) fn ensure_dimensions(&mut self, width: usize, height: usize) -> bool {
        if self.output.width() == width
            && self.output.height() == height
            && self.wallpaper.width() == width
            && self.wallpaper.height() == height
        {
            return true;
        }
        if !self.output.resize(width, height) {
            return false;
        }
        if !self.wallpaper.resize(width, height) {
            return false;
        }
        self.screen = Rect::new(0, 0, width, height);
        generate_wallpaper(&mut self.wallpaper, self.wallpaper_preset);
        self.mark_full_damage();
        true
    }

    pub(super) fn begin_scene_update(&mut self) {
        for layer in &mut self.layers {
            layer.seen = false;
        }
    }

    /// Find or create a window surface and update its cached state. `z_rank`
    /// assigns its bottom-to-top composition order during `finish_scene_update`.
    pub(super) fn upsert_window(
        &mut self,
        id: u32,
        bounds: Rect,
        revision: u64,
        focused: bool,
        z_rank: usize,
    ) -> Option<(&mut Surface, bool)> {
        if bounds.is_empty() || bounds.intersection(self.screen).is_none() {
            return None;
        }

        let (index, needs_redraw) =
            if let Some(index) = self.layers.iter().position(|layer| layer.id == id) {
                let old_bounds = self.layers[index].bounds;
                let dimensions_changed =
                    old_bounds.width != bounds.width || old_bounds.height != bounds.height;
                let state_changed = self.layers[index].revision != revision
                    || self.layers[index].focused != focused;

                if old_bounds != bounds {
                    self.damage.add(old_bounds, self.screen);
                    self.damage.add(bounds, self.screen);
                }
                if dimensions_changed
                    && !self.layers[index]
                        .surface
                        .resize(bounds.width, bounds.height)
                {
                    return None;
                }
                self.layers[index].bounds = bounds;
                self.layers[index].seen = true;
                self.layers[index].revision = revision;
                self.layers[index].focused = focused;
                self.layers[index].z_rank = z_rank;
                (index, dimensions_changed || state_changed)
            } else {
                if self.layers.len() >= super::MAX_WINDOWS {
                    return None;
                }
                let surface = Surface::new(bounds.width, bounds.height)?;
                self.layers.push(WindowLayer {
                    id,
                    bounds,
                    surface,
                    seen: true,
                    revision,
                    focused,
                    z_rank,
                });
                self.damage.add(bounds, self.screen);
                (self.layers.len() - 1, true)
            };
        let layer = &mut self.layers[index];
        Some((&mut layer.surface, needs_redraw))
    }

    pub(super) fn can_partial_update(&self, id: u32, bounds: Rect, focused: bool) -> bool {
        self.layers.iter().any(|layer| {
            layer.id == id
                && layer.bounds.width == bounds.width
                && layer.bounds.height == bounds.height
                && layer.focused == focused
        })
    }

    pub(super) fn finish_scene_update(&mut self) {
        let mut index = 0;
        while index < self.layers.len() {
            if self.layers[index].seen {
                index += 1;
            } else {
                let removed = self.layers.remove(index);
                self.damage.add(removed.bounds, self.screen);
            }
        }

        let before: [Option<u32>; super::MAX_WINDOWS] =
            core::array::from_fn(|slot| self.layers.get(slot).map(|layer| layer.id));
        self.layers.sort_unstable_by_key(|layer| layer.z_rank);
        let after: [Option<u32>; super::MAX_WINDOWS] =
            core::array::from_fn(|slot| self.layers.get(slot).map(|layer| layer.id));
        if before != after {
            // A z-order change can expose or cover any part of each affected
            // window. Mark all layers; the damage tracker merges overlaps.
            for layer in &self.layers {
                self.damage.add(layer.bounds, self.screen);
            }
        }
    }

    pub(super) fn mark_damage(&mut self, rect: Rect) {
        self.damage.add(rect, self.screen);
    }

    pub(super) fn mark_full_damage(&mut self) {
        self.damage.add(self.screen, self.screen);
    }

    /// Takes the pending damage without recomposing window layers. The lock
    /// screen restores these regions from the cached wallpaper instead.
    pub(super) fn take_damage(&mut self) -> DamageBatch {
        self.damage.take()
    }

    /// Rebuild only damaged output regions by copying cached wallpaper scanlines
    /// and then compositing intersecting window surfaces in z order.
    pub(super) fn compose(&mut self, _background: (u8, u8, u8)) -> DamageBatch {
        let batch = self.damage.take();
        let output_width = self.output.width();
        let output_height = self.output.height();
        let wallpaper_width = self.wallpaper.width();
        let wallpaper_height = self.wallpaper.height();
        let output_stride = output_width * PIXEL_BYTES;
        let wallpaper_stride = wallpaper_width * PIXEL_BYTES;
        {
            let output_pixels = self.output.pixels_mut();
            let wallpaper_pixels = self.wallpaper.pixels();
            for damage in batch.iter() {
                let x = damage.x.min(output_width);
                let y = damage.y.min(output_height);
                let right = damage.right().min(output_width);
                let bottom = damage.bottom().min(output_height);
                if x >= right || y >= bottom {
                    continue;
                }
                let row_bytes = (right - x) * PIXEL_BYTES;
                for row in y..bottom {
                    let destination_start = row * output_stride + x * PIXEL_BYTES;
                    let destination_row =
                        &mut output_pixels[destination_start..destination_start + row_bytes];
                    if row < wallpaper_height && right <= wallpaper_width {
                        let source_start = row * wallpaper_stride + x * PIXEL_BYTES;
                        destination_row.copy_from_slice(
                            &wallpaper_pixels[source_start..source_start + row_bytes],
                        );
                    } else {
                        destination_row.fill(0xff);
                    }
                }
            }
        }
        for damage in batch.iter() {
            for layer in &self.layers {
                layer.surface.composite_into(
                    &mut self.output,
                    layer.bounds.x,
                    layer.bounds.y,
                    damage,
                );
            }
        }
        batch
    }

    pub(super) fn output(&self) -> &Surface {
        &self.output
    }

    pub(super) fn wallpaper(&self) -> &Surface {
        &self.wallpaper
    }

    /// Clip `dirty` once against the source surface, `window_content`, and
    /// screen/output bounds, copy scanlines directly into the compositor's RAM
    /// `output` surface, and mark the clipped screen rect dirty.
    pub(super) fn blit_to_output(
        &mut self,
        window_content: Rect,
        surface_width: usize,
        surface_height: usize,
        dirty: Rect,
        copy_scanline: impl FnMut(usize, usize, usize, &mut [u8]) -> Result<(), ()>,
    ) -> Result<Option<Rect>, ()> {
        blit_clipped_surface_region(
            &mut self.output,
            &mut self.damage,
            self.screen,
            window_content,
            surface_width,
            surface_height,
            dirty,
            copy_scanline,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_clipped_surface_region(
    output: &mut Surface,
    damage: &mut DamageTracker,
    screen: Rect,
    window_content: Rect,
    surface_width: usize,
    surface_height: usize,
    dirty: Rect,
    mut copy_scanline: impl FnMut(usize, usize, usize, &mut [u8]) -> Result<(), ()>,
) -> Result<Option<Rect>, ()> {
    if surface_width == 0 || surface_height == 0 || dirty.is_empty() || window_content.is_empty() {
        return Ok(None);
    }
    let surface_bounds = Rect::new(0, 0, surface_width, surface_height);
    let Some(local) = dirty.intersection(surface_bounds) else {
        return Ok(None);
    };
    let (Some(screen_x), Some(screen_y)) = (
        window_content.x.checked_add(local.x),
        window_content.y.checked_add(local.y),
    ) else {
        return Ok(None);
    };
    let candidate = Rect::new(screen_x, screen_y, local.width, local.height);
    let output_bounds = Rect::new(0, 0, output.width(), output.height());
    let Some(clipped) = candidate
        .intersection(window_content)
        .and_then(|rect| rect.intersection(screen))
        .and_then(|rect| rect.intersection(output_bounds))
    else {
        return Ok(None);
    };

    let source_x = clipped.x - window_content.x;
    let source_y = clipped.y - window_content.y;
    let destination_stride = output.width() * PIXEL_BYTES;
    let row_bytes = clipped.width * PIXEL_BYTES;
    let destination_pixels = output.pixels_mut();
    for row in 0..clipped.height {
        let destination_start = (clipped.y + row) * destination_stride + clipped.x * PIXEL_BYTES;
        let destination_row =
            &mut destination_pixels[destination_start..destination_start + row_bytes];
        copy_scanline(source_x, source_y + row, clipped.width, destination_row)?;
    }

    damage.add(clipped, screen);
    Ok(Some(clipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn surface_clips_fills_to_its_own_bounds() {
        let mut surface = Surface::new(4, 3).expect("surface allocation");
        surface.fill_rect(Rect::new(2, 1, 8, 8), (10, 20, 30));
        assert_eq!(&surface.pixels()[0..4], &[0, 0, 0, 0]);
        let offset = (1 * 4 + 2) * 4;
        assert_eq!(&surface.pixels()[offset..offset + 4], &[10, 20, 30, 255]);
        assert_eq!(surface.pixels().len(), 4 * 3 * 4);
    }

    #[test_case]
    fn damage_regions_merge_and_clip_to_screen() {
        let screen = Rect::new(0, 0, 100, 80);
        let mut damage = DamageTracker::new();
        damage.add(Rect::new(2, 3, 10, 10), screen);
        damage.add(Rect::new(11, 4, 5, 5), screen);
        damage.add(Rect::new(200, 200, 10, 10), screen);
        let batch = damage.take();
        let rects: Vec<_> = batch.iter().collect();
        assert_eq!(rects, [Rect::new(2, 3, 14, 10)]);
    }

    #[test_case]
    fn compositor_repaints_uncovered_pixels_and_respects_z_order() {
        let mut compositor = Compositor::new(8, 8).expect("compositor allocation");
        compositor.begin_scene_update();
        let lower = compositor
            .upsert_window(1, Rect::new(1, 1, 5, 5), 1, false, 0)
            .expect("lower surface")
            .0;
        lower.fill_rect(Rect::new(0, 0, 5, 5), (255, 0, 0));
        let upper = compositor
            .upsert_window(2, Rect::new(3, 3, 4, 4), 1, false, 1)
            .expect("upper surface")
            .0;
        upper.fill_rect(Rect::new(0, 0, 4, 4), (0, 0, 255));
        upper.pixels[..4].copy_from_slice(&[0, 255, 0, 128]);
        compositor.finish_scene_update();
        compositor.mark_full_damage();
        let batch = compositor.compose((0, 0, 0));
        assert_eq!(batch.iter().collect::<Vec<_>>(), [Rect::new(0, 0, 8, 8)]);
        let pixel_at = |pixels: &[u8], x: usize, y: usize| {
            let offset = (y * 8 + x) * 4;
            [
                pixels[offset],
                pixels[offset + 1],
                pixels[offset + 2],
                pixels[offset + 3],
            ]
        };
        let pixels = compositor.output().pixels();
        assert_eq!(pixel_at(pixels, 2, 2), [255, 0, 0, 255]);
        assert_eq!(pixel_at(pixels, 3, 3), [127, 128, 0, 255]);
        assert_eq!(pixel_at(pixels, 4, 4), [0, 0, 255, 255]);
        let wallpaper_pixel = {
            let wallpaper = compositor.wallpaper.pixels();
            [wallpaper[0], wallpaper[1], wallpaper[2], wallpaper[3]]
        };
        assert_eq!(pixel_at(pixels, 0, 0), wallpaper_pixel);

        compositor.begin_scene_update();
        assert!(
            !compositor
                .upsert_window(1, Rect::new(1, 1, 5, 5), 1, false, 0)
                .unwrap()
                .1
        );
        let upper = compositor
            .upsert_window(2, Rect::new(3, 3, 4, 4), 2, false, 1)
            .unwrap()
            .0;
        upper.clear_transparent();
        compositor.finish_scene_update();
        compositor.mark_damage(Rect::new(3, 3, 4, 4));
        compositor.compose((0, 0, 0));
        assert_eq!(
            pixel_at(compositor.output().pixels(), 4, 4),
            [255, 0, 0, 255]
        );
    }
    #[test_case]
    fn moving_a_window_reuses_its_surface_and_damages_old_and_new_bounds() {
        let mut compositor = Compositor::new(40, 20).expect("compositor allocation");
        compositor.begin_scene_update();
        let (surface, needs_redraw) = compositor
            .upsert_window(7, Rect::new(1, 2, 4, 4), 3, false, 0)
            .expect("window surface");
        assert!(needs_redraw);
        surface.fill_rect(Rect::new(0, 0, 4, 4), (10, 20, 30));
        compositor.finish_scene_update();
        compositor.mark_full_damage();
        compositor.compose((0, 0, 0));

        compositor.begin_scene_update();
        let (surface, needs_redraw) = compositor
            .upsert_window(7, Rect::new(20, 2, 4, 4), 3, false, 0)
            .expect("cached window surface");
        assert!(!needs_redraw);
        assert_eq!(surface.pixels()[..4], [10, 20, 30, 255]);
        compositor.finish_scene_update();
        let batch = compositor.compose((0, 0, 0));
        let rects: Vec<_> = batch.iter().collect();
        assert_eq!(rects, [Rect::new(1, 2, 4, 4), Rect::new(20, 2, 4, 4)]);

        let pixels = compositor.output().pixels();
        let pixel_at = |x: usize| {
            let offset = (2 * 40 + x) * 4;
            [
                pixels[offset],
                pixels[offset + 1],
                pixels[offset + 2],
                pixels[offset + 3],
            ]
        };
        let wallpaper_pixel = {
            let wallpaper = compositor.wallpaper.pixels();
            let offset = (2 * 40 + 2) * 4;
            [
                wallpaper[offset],
                wallpaper[offset + 1],
                wallpaper[offset + 2],
                wallpaper[offset + 3],
            ]
        };
        assert_eq!(pixel_at(2), wallpaper_pixel);
        assert_eq!(pixel_at(21), [10, 20, 30, 255]);
    }

    #[test_case]
    fn switching_wallpaper_presets_regenerates_cached_buffer_and_marks_damage() {
        let mut compositor = Compositor::new(32, 24).expect("compositor allocation");
        assert_eq!(compositor.wallpaper_preset(), WallpaperPreset::AuroraSlate);
        let initial: Vec<u8> = compositor.wallpaper.pixels().to_vec();
        let _ = compositor.compose((0, 0, 0));

        compositor.set_wallpaper_preset(WallpaperPreset::HorizonDusk);
        assert_eq!(compositor.wallpaper_preset(), WallpaperPreset::HorizonDusk);
        assert_ne!(compositor.wallpaper.pixels(), initial.as_slice());
        let batch = compositor.compose((0, 0, 0));
        assert_eq!(batch.iter().collect::<Vec<_>>(), [Rect::new(0, 0, 32, 24)]);

        let dusk: Vec<u8> = compositor.wallpaper.pixels().to_vec();
        assert_eq!(
            compositor.cycle_wallpaper_preset(),
            WallpaperPreset::MinimalGrid
        );
        assert_ne!(compositor.wallpaper.pixels(), dusk.as_slice());
        let batch = compositor.compose((0, 0, 0));
        assert_eq!(batch.iter().collect::<Vec<_>>(), [Rect::new(0, 0, 32, 24)]);
    }

    #[test_case]
    fn partial_window_redraw_requires_stable_bounds_and_focus() {
        let mut compositor = Compositor::new(40, 30).expect("compositor allocation");
        let bounds = Rect::new(2, 3, 10, 12);
        compositor.begin_scene_update();
        compositor
            .upsert_window(9, bounds, 1, true, 0)
            .expect("window surface");
        compositor.finish_scene_update();

        assert!(compositor.can_partial_update(9, bounds, true));
        assert!(!compositor.can_partial_update(9, Rect::new(2, 3, 11, 12), true));
        assert!(!compositor.can_partial_update(9, bounds, false));
        assert!(!compositor.can_partial_update(10, bounds, true));
    }

    #[test_case]
    fn excessive_damage_collapses_to_a_bounded_full_region() {
        let screen = Rect::new(0, 0, 100, 4);
        let mut damage = DamageTracker::new();
        for index in 0..MAX_DAMAGE_RECTS + 1 {
            damage.add(Rect::new(index * 2, 0, 1, 1), screen);
        }
        let batch = damage.take();
        let rects: Vec<_> = batch.iter().collect();
        assert_eq!(rects, [Rect::new(0, 0, 65, 1)]);
    }

    #[test_case]
    fn blit_to_output_clips_once_and_marks_damage() {
        let mut compositor = Compositor::new(10, 8).expect("compositor allocation");
        let source_width = 6;
        let source_height = 5;
        let mut source = [0u8; 6 * 5 * PIXEL_BYTES];
        for y in 0..source_height {
            for x in 0..source_width {
                let offset = (y * source_width + x) * PIXEL_BYTES;
                source[offset] = x as u8;
                source[offset + 1] = y as u8;
                source[offset + 2] = 0x77;
                source[offset + 3] = 0xff;
            }
        }

        // Window content starts at (7, 5) with size (5, 4); screen is (10, 8).
        // Dirty rect (1, 1, 10, 10) clips to surface (1..6, 1..5), window content
        // (7..12, 5..9), and screen (0..10, 0..8) => screen rect (8, 6, 2, 2).
        let window_content = Rect::new(7, 5, 5, 4);
        let clipped = compositor
            .blit_to_output(
                window_content,
                source_width,
                source_height,
                Rect::new(1, 1, 10, 10),
                |sx, sy, width, dst| {
                    let start = (sy * source_width + sx) * PIXEL_BYTES;
                    dst.copy_from_slice(&source[start..start + width * PIXEL_BYTES]);
                    Ok(())
                },
            )
            .expect("blit succeeds");
        assert_eq!(clipped, Some(Rect::new(8, 6, 2, 2)));

        let pixels = compositor.output().pixels();
        let pixel_at = |x: usize, y: usize| {
            let offset = (y * 10 + x) * PIXEL_BYTES;
            [
                pixels[offset],
                pixels[offset + 1],
                pixels[offset + 2],
                pixels[offset + 3],
            ]
        };
        assert_eq!(pixel_at(8, 6), [1, 1, 0x77, 0xff]);
        assert_eq!(pixel_at(9, 7), [2, 2, 0x77, 0xff]);
        assert_eq!(pixel_at(7, 5), [0, 0, 0, 0]);

        let batch = compositor.damage.take();
        assert_eq!(batch.iter().collect::<Vec<_>>(), [Rect::new(8, 6, 2, 2)]);
    }
}
