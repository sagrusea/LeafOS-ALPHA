//! Embedded TrueType font loader, glyph cache, and RAM-surface text renderer.
//!
//! Fonts are parsed lazily once into `fontdue::Font` instances and rasterized
//! glyphs are cached in RAM keyed by `(FontId, char, u16)` so each glyph at a
//! given pixel size is rasterized only once.

use super::compositor::Surface;
use crate::sync::{Mutex, Once};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use fontdue::{Font, FontSettings, Metrics};

const REGULAR_BYTES: &[u8] = include_bytes!("../../../../../rootfs/usr/share/fonts/DMSans-Regular.ttf");
const SEMIBOLD_BYTES: &[u8] = include_bytes!("../../../../../rootfs/usr/share/fonts/DMSans-SemiBold.ttf");
const BOLD_BYTES: &[u8] = include_bytes!("../../../../../rootfs/usr/share/fonts/DMSans-Bold.ttf");
const MONO_BYTES: &[u8] = include_bytes!("../../../../../rootfs/usr/share/fonts/IBMPlexMono-Regular.ttf");

const PIXEL_BYTES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontId {
    Regular,
    SemiBold,
    Bold,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphMetrics {
    pub width: usize,
    pub height: usize,
    pub xmin: i32,
    pub ymin: i32,
    pub advance_width: f32,
}

impl From<Metrics> for GlyphMetrics {
    fn from(metrics: Metrics) -> Self {
        Self {
            width: metrics.width,
            height: metrics.height,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance_width: metrics.advance_width,
        }
    }
}

struct CachedGlyph {
    metrics: GlyphMetrics,
    coverage: Vec<u8>,
}

struct FontBank {
    regular: Option<Font>,
    semibold: Option<Font>,
    bold: Option<Font>,
    mono: Option<Font>,
    cache: BTreeMap<(FontId, char, u16), CachedGlyph>,
}

impl FontBank {
    fn load() -> Self {
        let settings = FontSettings::default();
        Self {
            regular: Font::from_bytes(REGULAR_BYTES, settings).ok(),
            semibold: Font::from_bytes(SEMIBOLD_BYTES, settings).ok(),
            bold: Font::from_bytes(BOLD_BYTES, settings).ok(),
            mono: Font::from_bytes(MONO_BYTES, settings).ok(),
            cache: BTreeMap::new(),
        }
    }

    fn font(&self, font_id: FontId) -> Option<&Font> {
        match font_id {
            FontId::Regular => self.regular.as_ref(),
            FontId::SemiBold => self.semibold.as_ref(),
            FontId::Bold => self.bold.as_ref(),
            FontId::Mono => self.mono.as_ref(),
        }
    }

    fn line_ascent_and_height(&self, font_id: FontId, px_size: u16) -> (f32, f32) {
        let size = f32::from(px_size);
        if let Some(font) = self.font(font_id)
            && let Some(line_metrics) = font.horizontal_line_metrics(size)
        {
            let height = (line_metrics.ascent - line_metrics.descent).max(size);
            return (line_metrics.ascent, height);
        }
        (size * 0.8, size)
    }

    fn ensure_glyph(&mut self, font_id: FontId, ch: char, px_size: u16) -> Option<&CachedGlyph> {
        let key = (font_id, ch, px_size);
        if !self.cache.contains_key(&key) {
            let font = self.font(font_id)?;
            let (metrics, coverage) = font.rasterize(ch, f32::from(px_size));
            self.cache.insert(
                key,
                CachedGlyph {
                    metrics: GlyphMetrics::from(metrics),
                    coverage,
                },
            );
        }
        self.cache.get(&key)
    }

    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.cache.len()
    }
}

static FONT_BANK: Once<Mutex<FontBank>> = Once::new();

fn font_bank() -> &'static Mutex<FontBank> {
    FONT_BANK.call_once(|| Mutex::new(FontBank::load()))
}

fn round_ceil_nonneg(value: f32) -> usize {
    if value <= 0.0 {
        return 0;
    }
    let truncated = value as usize;
    if (truncated as f32) < value {
        truncated + 1
    } else {
        truncated
    }
}

fn round_to_i32(value: f32) -> i32 {
    if value >= 0.0 {
        (value + 0.5) as i32
    } else {
        (value - 0.5) as i32
    }
}

/// Measures the bounding `(width, height)` in pixels of `text` rendered with
/// `font_id` at `px_size`.
pub fn measure_text_ttf(font_id: FontId, px_size: u16, text: &str) -> (usize, usize) {
    if px_size == 0 || text.is_empty() {
        return (0, 0);
    }
    let mut bank = font_bank().lock();
    let (_, line_height) = bank.line_ascent_and_height(font_id, px_size);
    let mut width = 0.0_f32;
    for ch in text.chars() {
        if let Some(glyph) = bank.ensure_glyph(font_id, ch, px_size) {
            width += glyph.metrics.advance_width;
        }
    }
    (round_ceil_nonneg(width), round_ceil_nonneg(line_height))
}

/// Alpha-blends cached TTF glyph coverage bytes directly into the RAM
/// `Surface` starting at top-left `(x, y)` (no MMIO writes).
pub(super) fn draw_text_ttf(
    surface: &mut Surface,
    x: usize,
    y: usize,
    font_id: FontId,
    px_size: u16,
    color: (u8, u8, u8),
    text: &str,
) {
    if px_size == 0 || text.is_empty() {
        return;
    }
    let surface_width = surface.width();
    let surface_height = surface.height();
    if surface_width == 0 || surface_height == 0 {
        return;
    }

    let mut bank = font_bank().lock();
    let (ascent, _) = bank.line_ascent_and_height(font_id, px_size);
    let baseline_y = y as f32 + ascent;
    let mut pen_x = x as f32;
    let pixels = surface.pixels_mut();

    for ch in text.chars() {
        let Some(glyph) = bank.ensure_glyph(font_id, ch, px_size) else {
            continue;
        };
        let metrics = glyph.metrics;
        let glyph_x = round_to_i32(pen_x) + metrics.xmin;
        let glyph_y = round_to_i32(baseline_y) - metrics.height as i32 - metrics.ymin;

        for row in 0..metrics.height {
            let py = glyph_y + row as i32;
            if py < 0 || py >= surface_height as i32 {
                continue;
            }
            let row_offset = row * metrics.width;
            let py_offset = py as usize * surface_width;

            for col in 0..metrics.width {
                let coverage = glyph.coverage[row_offset + col];
                if coverage == 0 {
                    continue;
                }
                let px = glyph_x + col as i32;
                if px < 0 || px >= surface_width as i32 {
                    continue;
                }
                let offset = (py_offset + px as usize) * PIXEL_BYTES;
                if coverage == u8::MAX {
                    pixels[offset] = color.0;
                    pixels[offset + 1] = color.1;
                    pixels[offset + 2] = color.2;
                    pixels[offset + 3] = 0xff;
                } else {
                    let cov = u16::from(coverage);
                    let inv = u16::from(u8::MAX - coverage);
                    pixels[offset] = ((u16::from(color.0) * cov
                        + u16::from(pixels[offset]) * inv
                        + 127)
                        / 255) as u8;
                    pixels[offset + 1] = ((u16::from(color.1) * cov
                        + u16::from(pixels[offset + 1]) * inv
                        + 127)
                        / 255) as u8;
                    pixels[offset + 2] = ((u16::from(color.2) * cov
                        + u16::from(pixels[offset + 2]) * inv
                        + 127)
                        / 255) as u8;
                    pixels[offset + 3] = 0xff;
                }
            }
        }

        pen_x += metrics.advance_width;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn ttf_fonts_measure_and_cache_glyphs() {
        let (width, height) = measure_text_ttf(FontId::Bold, 52, "12:34");
        assert!(width > 0);
        assert!(height >= 52);

        let before = font_bank().lock().cache_len();
        let (width2, height2) = measure_text_ttf(FontId::Bold, 52, "12:34");
        let after = font_bank().lock().cache_len();
        assert_eq!((width, height), (width2, height2));
        assert_eq!(before, after);

        let (mono_w, mono_h) = measure_text_ttf(FontId::Mono, 16, "****");
        assert!(mono_w > 0);
        assert!(mono_h >= 16);
    }

    #[test_case]
    fn draw_text_ttf_blends_into_ram_surface() {
        let mut surface = Surface::new(128, 48).expect("surface allocation");
        draw_text_ttf(
            &mut surface,
            4,
            4,
            FontId::Regular,
            18,
            (234, 243, 252),
            "Hello",
        );
        assert!(surface.pixels().chunks_exact(4).any(|p| p[3] == 0xff));
    }
}
