//! Window-local pixel surfaces and damage-driven composition.
//!
//! Surfaces use a stable RGBA byte layout. The framebuffer driver is the only
//! layer that converts this layout into the GOP's native pixel byte order.

use super::wallpaper_manager::{WallpaperPreset, generate_wallpaper};
use crate::framebuffer::font::get_glyph_coverage;
use alloc::vec::Vec;

pub(super) const MAX_DAMAGE_RECTS: usize = 32;
const PIXEL_BYTES: usize = 4;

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

    // Disjoint strips around the part of this rectangle hidden by a window.
    fn uncovered(self, opaque: Option<Self>) -> [Self; 4] {
        let Some(c) = opaque.and_then(|r| self.intersection(r)) else {
            return [self, Self::default(), Self::default(), Self::default()];
        };
        [
            Self::new(self.x, self.y, self.width, c.y - self.y),
            Self::new(self.x, c.bottom(), self.width, self.bottom() - c.bottom()),
            Self::new(self.x, c.y, c.x - self.x, c.height),
            Self::new(c.right(), c.y, self.right() - c.right(), c.height),
        ]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Surface {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    opaque_inset: Option<usize>,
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
            opaque_inset: None,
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
        // Keep the allocation across drag samples. Resize callers repaint the surface.
        if byte_len > self.pixels.capacity() {
            let extra = byte_len - self.pixels.len();
            let slack = byte_len / 8;
            if self.pixels.try_reserve_exact(extra + slack).is_err()
                && self.pixels.try_reserve_exact(extra).is_err()
            {
                return false;
            }
        }
        self.opaque_inset = None;
        self.pixels.resize(byte_len, 0);
        self.width = width;
        self.height = height;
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
        self.opaque_inset = None;
        &mut self.pixels
    }

    pub(super) fn mark_opaque_interior(&mut self, inset: usize) {
        self.opaque_inset = Some(inset);
    }

    pub(super) fn clear_transparent(&mut self) {
        self.opaque_inset = None;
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
            if byte == b' ' {
                continue;
            }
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

    pub(super) fn blend_pixel(&mut self, x: usize, y: usize, color: (u8, u8, u8), coverage: u8) {
        if coverage == u8::MAX {
            self.set_pixel(x, y, color);
            return;
        }
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = (y * self.width + x) * PIXEL_BYTES;
        if self.pixels[offset + 3] == 0 {
            self.pixels[offset..offset + 4].copy_from_slice(&[color.0, color.1, color.2, coverage]);
            return;
        }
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

    /// Replace pixels, including transparent ones, without blending.
    pub(super) fn copy_patch(&mut self, x: usize, y: usize, patch: &Surface) {
        let w = self.width.saturating_sub(x).min(patch.width);
        let h = self.height.saturating_sub(y).min(patch.height);
        if w == 0 || h == 0 {
            return;
        }
        self.opaque_inset = None;
        for row in 0..h {
            let dst = ((y + row) * self.width + x) * PIXEL_BYTES;
            let src = row * patch.width * PIXEL_BYTES;
            self.pixels[dst..dst + w * PIXEL_BYTES]
                .copy_from_slice(&patch.pixels[src..src + w * PIXEL_BYTES]);
        }
    }

    /// Composite this surface at `(origin_x, origin_y)` into `destination`,
    /// touching only pixels inside the supplied destination-space clip.
    pub(super) fn composite_into(
        &self,
        destination: &mut [u8],
        stride: usize,
        origin_x: usize,
        origin_y: usize,
        clip: Rect,
    ) {
        let Some(target) = Rect::new(origin_x, origin_y, self.width, self.height)
            .intersection(clip)
        else {
            return;
        };

        let source_x = target.x - origin_x;
        let source_y = target.y - origin_y;
        for row in 0..target.height {
            let source_row_start = ((source_y + row) * self.width + source_x) * PIXEL_BYTES;
            let destination_row_start =
                (target.y + row) * stride + target.x * PIXEL_BYTES;
            let row_bytes = target.width * PIXEL_BYTES;
            let source_row = &self.pixels[source_row_start..source_row_start + row_bytes];
            let destination_row =
                &mut destination[destination_row_start..destination_row_start + row_bytes];
            // Rounded frames only need alpha blending along the top and bottom.
            let y = source_y + row;
            if self.opaque_inset.is_some_and(|inset| y >= inset && self.height - y > inset) {
                destination_row.copy_from_slice(source_row);
                continue;
            }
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
    wallpaper_image: Option<crate::image::Image>,
    wallpaper_preset: WallpaperPreset,
    layers: Vec<WindowLayer>,
    pub(super) dock: Option<super::dock::DockLayer>,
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
            wallpaper_image: None,
            wallpaper_preset,
            layers,
            dock: None,
            damage: DamageTracker::new(),
        })
    }

    pub(super) fn wallpaper_preset(&self) -> WallpaperPreset {
        self.wallpaper_preset
    }

    pub(super) fn set_wallpaper_image(&mut self, image: crate::image::Image) {
        self.wallpaper_image = Some(image);
        self.wallpaper_preset = WallpaperPreset::Image;
        self.repaint_wallpaper();
    }

    fn repaint_wallpaper(&mut self) {
        generate_wallpaper(&mut self.wallpaper, self.wallpaper_preset);
        if let Some(image) = &self.wallpaper_image {
            let (w, h) = (self.wallpaper.width(), self.wallpaper.height());
            let _ = image.fit(self.wallpaper.pixels_mut(), w, w, h);
        }
        self.mark_full_damage();
    }

    pub(super) fn set_wallpaper_preset(&mut self, preset: WallpaperPreset) {
        if self.wallpaper_preset == preset {
            return;
        }
        self.wallpaper_image = None;
        self.wallpaper_preset = preset;
        self.repaint_wallpaper();
    }

    pub(super) fn cycle_wallpaper_preset(&mut self) -> WallpaperPreset {
        let next = self.wallpaper_preset.next();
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
        self.repaint_wallpaper();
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

    pub(super) fn can_partial_update(&self, id: u32, bounds: Rect, focused: bool, frame_revision: u64) -> bool {
        self.layers.iter().any(|layer| {
            layer.id == id
                && layer.revision >= frame_revision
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

    #[cfg(test)]
    pub(super) fn compose(&mut self, _background: (u8, u8, u8)) -> DamageBatch {
        let batch = self.damage.take();
        self.paint(batch, None);
        batch
    }

    /// Paint the same scene into either a pitched RGBX scanout or the
    /// tightly packed compositor surface used by GOP and VirtIO.
    pub(super) fn paint(&mut self, batch: DamageBatch, direct: Option<(&mut [u8], usize)>) {
        let output_width = self.output.width();
        let output_height = self.output.height();
        let wallpaper_width = self.wallpaper.width();
        let wallpaper_height = self.wallpaper.height();
        let (output_pixels, output_stride) = direct
            .unwrap_or_else(|| (self.output.pixels_mut(), output_width * PIXEL_BYTES));
        assert!(output_stride >= output_width * PIXEL_BYTES);
        assert!(output_pixels.len() / output_stride >= output_height);
        let wallpaper_stride = wallpaper_width * PIXEL_BYTES;
        // A dragged window is topmost. Its cached opaque rows replace every
        // pixel beneath them, but the rounded ends still need their backdrop.
        let (top, lower) = match self.layers.split_last() {
            Some((layer, rest)) => (Some(layer), rest),
            None => (None, &[][..]),
        };
        let opaque = top.and_then(|layer| {
            let inset = layer.surface.opaque_inset?;
            let b = layer.bounds;
            let height = b.height.checked_sub(inset.checked_mul(2)?)?;
            Some(Rect::new(b.x, b.y + inset, b.width, height))
        });
        let wallpaper_pixels = self.wallpaper.pixels();
        for damage in batch.iter() {
            let Some(clip) = damage.intersection(self.screen) else { continue };
            for damage in clip.uncovered(opaque) {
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
                for layer in lower {
                    layer.surface.composite_into(
                        output_pixels, output_stride, layer.bounds.x, layer.bounds.y, damage,
                    );
                }
            }
            if let Some(layer) = top {
                layer.surface.composite_into(
                    output_pixels,
                    output_stride,
                    layer.bounds.x,
                    layer.bounds.y,
                    clip,
                );
            }
            if let Some(dock) = &self.dock {
                dock.surface.composite_into(output_pixels, output_stride, dock.bounds.x, dock.bounds.y, clip);
            }
        }
    }

    pub(super) fn output(&self) -> &Surface {
        &self.output
    }

    pub(super) fn wallpaper(&self) -> &Surface {
        &self.wallpaper
    }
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
    fn drag_samples_reuse_surface_capacity() {
        let mut surface = Surface::new(240, 180).unwrap();
        assert!(surface.resize(300, 240));
        let allocation = surface.pixels.as_ptr();
        for width in 280..320 {
            assert!(surface.resize(width, 240));
            assert_eq!(surface.pixels.as_ptr(), allocation);
            assert_eq!(surface.pixels.len(), width * 240 * PIXEL_BYTES);
        }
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
    fn opaque_drag_matches_full_composition_including_rounded_edges() {
        let mut scene = Compositor::new(32, 24).unwrap();
        let lower = scene.upsert_window(1, Rect::new(0, 0, 25, 20), 1, false, 0).unwrap().0;
        lower.fill_rect(Rect::new(0, 0, 25, 20), (32, 80, 120));
        let top = scene.upsert_window(2, Rect::new(5, 3, 18, 14), 1, true, 1).unwrap().0;
        top.fill_rect(Rect::new(0, 0, 18, 14), (200, 150, 100));
        top.pixels[3] = 128;
        top.pixels[18 * 13 * 4 + 3] = 0;
        scene.finish_scene_update();
        scene.take_damage();
        for bounds in [Rect::new(5, 3, 18, 14), Rect::new(17, 12, 18, 14)] {
            scene.upsert_window(2, bounds, 1, true, 1).unwrap();
            scene.take_damage();
            for clip in [scene.screen, Rect::new(7, 6, 8, 5), Rect::new(0, 5, 20, 12)] {
                scene.mark_damage(clip);
                let damage = scene.take_damage();
                let mut reference = [0x55; 136 * 24];
                let mut actual = reference;
                scene.layers[1].surface.opaque_inset = None;
                scene.paint(damage, Some((&mut reference, 136)));
                scene.layers[1].surface.mark_opaque_interior(2);
                scene.paint(damage, Some((&mut actual, 136)));
                assert!(actual == reference);
            }
        }
    }

    #[test_case]
    fn pitched_scanout_matches_layer_composition_and_preserves_undamaged_pixels() {
        let mut scene = Compositor::new(8, 8).unwrap();
        scene.begin_scene_update();
        let (window, _) = scene.upsert_window(1, Rect::new(3, 1, 7, 5), 1, true, 0).unwrap();
        window.fill_rect(Rect::new(0, 0, 7, 5), (11, 33, 99));
        window.pixels[3] = 128;
        scene.finish_scene_update();
        scene.mark_full_damage();
        scene.compose((0, 0, 0));
        scene.mark_damage(Rect::new(2, 1, 6, 4));
        let damage = scene.take_damage();
        let mut direct = [0x77; 8 * 64];
        scene.paint(damage, Some((&mut direct, 64)));
        for row in 0..8 {
            let mut expected = [0x77; 64];
            if (1..5).contains(&row) {
                expected[8..32].copy_from_slice(&scene.output().pixels()[row * 32 + 8..row * 32 + 32]);
            }
            assert_eq!(direct[row * 64..row * 64 + 64], expected);
        }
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
    fn image_wallpaper_survives_resize_and_can_return_to_presets() {
        let mut bmp = [0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2] = 58;
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[22] = 1;
        bmp[26] = 1;
        bmp[28] = 24;
        bmp[54..].copy_from_slice(&[42, 24, 10, 0]);
        let mut scene = Compositor::new(8, 8).unwrap();
        scene.set_wallpaper_image(crate::image::WALLPAPER.decode(&bmp).unwrap());
        assert_eq!(&scene.wallpaper.pixels()[..4], &[10, 24, 42, 255]);
        assert!(scene.ensure_dimensions(16, 8));
        assert_eq!(&scene.wallpaper.pixels()[16..20], &[10, 24, 42, 255]);
        assert_eq!(scene.cycle_wallpaper_preset(), WallpaperPreset::AuroraSlate);
        assert!(scene.wallpaper_image.is_none());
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
        assert_eq!(compositor.cycle_wallpaper_preset(), WallpaperPreset::BlueHour);
        assert!(compositor.wallpaper.pixels().chunks_exact(4).all(|p| p[3] == 255));
        assert_ne!(compositor.wallpaper.pixels(), initial.as_slice());
        assert_eq!(compositor.cycle_wallpaper_preset(), WallpaperPreset::AuroraSlate);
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

        assert!(compositor.can_partial_update(9, bounds, true, 0));
        assert!(!compositor.can_partial_update(9, bounds, true, 2));
        assert!(!compositor.can_partial_update(9, Rect::new(2, 3, 11, 12), true, 0));
        assert!(!compositor.can_partial_update(9, bounds, false, 0));
        assert!(!compositor.can_partial_update(10, bounds, true, 0));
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
    fn partial_surface_update_replaces_only_the_dirty_pixels() {
        let mut target = Surface::new(4, 3).unwrap();
        target.fill_rect(Rect::new(0, 0, 4, 3), (10, 20, 30));
        let mut patch = Surface::new(2, 2).unwrap();
        patch.fill_rect(Rect::new(0, 0, 2, 2), (60, 70, 80));
        target.copy_patch(1, 1, &patch);
        for (i, p) in target.pixels().chunks_exact(4).enumerate() {
            if matches!(i, 5 | 6 | 9 | 10) {
                assert_eq!(p, [60, 70, 80, 255]);
            } else {
                assert_eq!(p, [10, 20, 30, 255]);
            }
        }
    }
}
