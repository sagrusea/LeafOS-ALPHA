//! Cleanly designed full-screen shutdown view shown before ACPI S5 power-off.
//!
//! Renders a LeafOS-themed dark slate backdrop with a centered status card,
//! vector power emblem, live progress bar, and footer wordmark using the
//! embedded TrueType fonts. Uses integer-only math so it works cleanly in
//! `#![no_std]` without any extra dependencies.

use super::backend as framebuffer;
use super::compositor::{Rect, Surface};
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::renderer::CANVAS_LOCK;
use super::state;

const PIXEL_BYTES: usize = 4;

const BACKDROP_TOP: (u8, u8, u8) = (10, 17, 29);
const BACKDROP_BOTTOM: (u8, u8, u8) = (16, 26, 40);
const GRADIENT_BANDS: usize = 32;

const CARD_WIDTH: usize = 420;
const CARD_HEIGHT: usize = 256;
const CARD_RADIUS: usize = 16;
const CARD_BG: (u8, u8, u8) = (19, 30, 44);
const CARD_BORDER: (u8, u8, u8) = (46, 66, 86);

const BADGE_SIZE: usize = 64;
const BADGE_RADIUS: usize = BADGE_SIZE / 2;
const BADGE_TOP: usize = 36;
const BADGE_RING: (u8, u8, u8) = (44, 106, 98);
const BADGE_FILL: (u8, u8, u8) = (22, 46, 52);

const ACCENT: (u8, u8, u8) = (80, 198, 166);
const ACCENT_SOFT: (u8, u8, u8) = (43, 125, 112);
const TEXT: (u8, u8, u8) = (234, 243, 252);
const MUTED: (u8, u8, u8) = (148, 168, 188);
const FOOTER_MUTED: (u8, u8, u8) = (96, 118, 140);

const TITLE_TOP: usize = 118;
const TITLE_FONT_SIZE: u16 = 24;
const STATUS_TOP: usize = 154;
const STATUS_FONT_SIZE: u16 = 14;

const PROGRESS_WIDTH: usize = 240;
const PROGRESS_HEIGHT: usize = 5;
const PROGRESS_TOP: usize = 198;
const PROGRESS_TRACK: (u8, u8, u8) = (32, 47, 65);

const FOOTER_HEIGHT: usize = 40;
const FOOTER_BOTTOM_MARGIN: usize = 24;
const FOOTER_FONT_SIZE: u16 = 13;

/// Visual phase of the shutdown sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownPhase {
    /// Flushing dirty ext2 metadata/data and ATA write caches.
    SyncingDisks,
    /// Disks are synced; requesting ACPI S5 power-off.
    PoweringOff,
    /// Fallback shown if ACPI S5 did not immediately power off the machine.
    Halted,
}

impl ShutdownPhase {
    fn title(self) -> &'static str {
        match self {
            Self::SyncingDisks => "Shutting down",
            Self::PoweringOff => "Powering off",
            Self::Halted => "System halted",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::SyncingDisks => "Flushing ext2 & ATA disk buffers...",
            Self::PoweringOff => "All disk buffers synced. Turning off power...",
            Self::Halted => "It is now safe to turn off your computer.",
        }
    }

    fn progress_percent(self) -> usize {
        match self {
            Self::SyncingDisks => 52,
            Self::PoweringOff => 100,
            Self::Halted => 100,
        }
    }
}

fn lerp_u8(a: u8, b: u8, num: usize, den: usize) -> u8 {
    if den == 0 {
        return a;
    }
    let a = a as i32;
    let b = b as i32;
    (a + (b - a) * (num as i32) / (den as i32)).clamp(0, 255) as u8
}

fn lerp_color(a: (u8, u8, u8), b: (u8, u8, u8), num: usize, den: usize) -> (u8, u8, u8) {
    (
        lerp_u8(a.0, b.0, num, den),
        lerp_u8(a.1, b.1, num, den),
        lerp_u8(a.2, b.2, num, den),
    )
}

fn backdrop_color_at(y: usize, screen_height: usize) -> (u8, u8, u8) {
    lerp_color(BACKDROP_TOP, BACKDROP_BOTTOM, y, screen_height.max(1))
}

fn put_pixel(surface: &mut Surface, x: usize, y: usize, color: (u8, u8, u8)) {
    let width = surface.width();
    let height = surface.height();
    if x >= width || y >= height {
        return;
    }
    let offset = (y * width + x) * PIXEL_BYTES;
    let pixels = surface.pixels_mut();
    pixels[offset] = color.0;
    pixels[offset + 1] = color.1;
    pixels[offset + 2] = color.2;
    pixels[offset + 3] = 255;
}

fn blend_pixel(surface: &mut Surface, x: usize, y: usize, color: (u8, u8, u8), alpha_16: usize) {
    if alpha_16 == 0 {
        return;
    }
    if alpha_16 >= 16 {
        put_pixel(surface, x, y, color);
        return;
    }
    let width = surface.width();
    let height = surface.height();
    if x >= width || y >= height {
        return;
    }
    let offset = (y * width + x) * PIXEL_BYTES;
    let pixels = surface.pixels_mut();
    let inv = 16 - alpha_16;
    pixels[offset] = ((pixels[offset] as usize * inv + color.0 as usize * alpha_16) / 16) as u8;
    pixels[offset + 1] =
        ((pixels[offset + 1] as usize * inv + color.1 as usize * alpha_16) / 16) as u8;
    pixels[offset + 2] =
        ((pixels[offset + 2] as usize * inv + color.2 as usize * alpha_16) / 16) as u8;
    pixels[offset + 3] = 255;
}

/// Returns a 0..=16 coverage value for a point inside a rounded rectangle using
/// 4x4 subpixel supersampling with integer-only arithmetic.
fn rounded_rect_coverage(
    px: usize,
    py: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
) -> usize {
    if px < x || py < y || px >= x + w || py >= y + h {
        return 0;
    }
    let r = radius.min(w / 2).min(h / 2);
    if r == 0 {
        return 16;
    }
    let lx = px - x;
    let ly = py - y;
    let corner_x = if lx < r {
        Some(r as i64)
    } else if lx >= w - r {
        Some((w - r) as i64)
    } else {
        None
    };
    let corner_y = if ly < r {
        Some(r as i64)
    } else if ly >= h - r {
        Some((h - r) as i64)
    } else {
        None
    };
    let (Some(cx), Some(cy)) = (corner_x, corner_y) else {
        return 16;
    };

    // Scale coordinates by 8 so 4x4 subpixel offsets land on odd integers: 1, 3, 5, 7.
    let r_scaled = (r as i64) * 8;
    let r_sq = r_scaled * r_scaled;
    let cx_s = cx * 8;
    let cy_s = cy * 8;
    let base_x = (lx as i64) * 8;
    let base_y = (ly as i64) * 8;

    let mut inside = 0usize;
    for sy in 0..4i64 {
        let dy = base_y + sy * 2 + 1 - cy_s;
        let dy_sq = dy * dy;
        for sx in 0..4i64 {
            let dx = base_x + sx * 2 + 1 - cx_s;
            if dx * dx + dy_sq <= r_sq {
                inside += 1;
            }
        }
    }
    inside
}

fn fill_rounded_rect(
    surface: &mut Surface,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    color: (u8, u8, u8),
) {
    if w == 0 || h == 0 {
        return;
    }
    for py in y..y.saturating_add(h).min(surface.height()) {
        for px in x..x.saturating_add(w).min(surface.width()) {
            let cov = rounded_rect_coverage(px, py, x, y, w, h, radius);
            blend_pixel(surface, px, py, color, cov);
        }
    }
}

/// Draws a circular badge with a subtle outer ring and crisp anti-aliased power
/// glyph centered at `(cx, cy)`.
fn draw_power_badge(surface: &mut Surface, cx: usize, cy: usize) {
    let outer_r = BADGE_RADIUS;
    let inner_r = outer_r.saturating_sub(2);
    let box_x = cx.saturating_sub(outer_r);
    let box_y = cy.saturating_sub(outer_r);
    let box_w = outer_r * 2;

    fill_rounded_rect(surface, box_x, box_y, box_w, box_w, outer_r, BADGE_RING);
    fill_rounded_rect(
        surface,
        cx.saturating_sub(inner_r),
        cy.saturating_sub(inner_r),
        inner_r * 2,
        inner_r * 2,
        inner_r,
        BADGE_FILL,
    );

    // Power icon geometry (in pixels scaled by 8 for 4x4 supersampling).
    let ring_outer_s = 13i64 * 8;
    let ring_inner_s = 10i64 * 8;
    let ring_outer_sq = ring_outer_s * ring_outer_s;
    let ring_inner_sq = ring_inner_s * ring_inner_s;
    let stem_half_w_s = 12i64; // ~1.5px half-width -> 3px stem
    let stem_top_s = -15i64 * 8;
    let stem_bottom_s = -2i64 * 8;
    let icon_extent = 18usize;

    let min_x = cx.saturating_sub(icon_extent);
    let max_x = (cx + icon_extent).min(surface.width());
    let min_y = cy.saturating_sub(icon_extent);
    let max_y = (cy + icon_extent).min(surface.height());

    for py in min_y..max_y {
        for px in min_x..max_x {
            let base_x = (px as i64 - cx as i64) * 8;
            let base_y = (py as i64 - cy as i64) * 8;
            let mut inside = 0usize;
            for sy in 0..4i64 {
                let dy = base_y + sy * 2 + 1;
                let dy_sq = dy * dy;
                for sx in 0..4i64 {
                    let dx = base_x + sx * 2 + 1;
                    let dist_sq = dx * dx + dy_sq;

                    // Open arc at the top (~70 deg total gap centered on -90 deg).
                    let in_top_gap = dy < 0 && dx.abs() * 100 < (-dy) * 72;
                    let in_arc = !in_top_gap && dist_sq >= ring_inner_sq && dist_sq <= ring_outer_sq;

                    // Vertical stem with slightly rounded ends.
                    let in_stem_rect =
                        dx.abs() <= stem_half_w_s && dy >= stem_top_s && dy <= stem_bottom_s;
                    let in_stem_top_cap = dx * dx + (dy - stem_top_s) * (dy - stem_top_s)
                        <= stem_half_w_s * stem_half_w_s;
                    let in_stem_bot_cap = dx * dx + (dy - stem_bottom_s) * (dy - stem_bottom_s)
                        <= stem_half_w_s * stem_half_w_s;

                    if in_arc || in_stem_rect || in_stem_top_cap || in_stem_bot_cap {
                        inside += 1;
                    }
                }
            }
            blend_pixel(surface, px, py, ACCENT, inside);
        }
    }
}

fn draw_backdrop(screen_width: usize, screen_height: usize) {
    let bands = GRADIENT_BANDS.min(screen_height.max(1));
    let mut y = 0usize;
    for band in 0..bands {
        let next_y = if band + 1 == bands {
            screen_height
        } else {
            screen_height * (band + 1) / bands
        };
        let band_h = next_y.saturating_sub(y);
        if band_h > 0 {
            let color = lerp_color(BACKDROP_TOP, BACKDROP_BOTTOM, band, bands.saturating_sub(1).max(1));
            framebuffer::draw_rect(0, y, screen_width, band_h, color);
        }
        y = next_y;
    }
}

fn draw_card(screen_width: usize, screen_height: usize, phase: ShutdownPhase) -> Option<(usize, usize, usize, usize)> {
    let card_w = CARD_WIDTH.min(screen_width.saturating_sub(32));
    let card_h = CARD_HEIGHT.min(screen_height.saturating_sub(32));
    if card_w < 80 || card_h < 80 {
        return None;
    }
    let card_x = screen_width.saturating_sub(card_w) / 2;
    let card_y = screen_height.saturating_sub(card_h) / 2;

    let mut surface = Surface::new(card_w, card_h)?;

    // Seed card background with the matching vertical gradient so rounded
    // corners blend seamlessly with the screen backdrop.
    for row in 0..card_h {
        let bg = backdrop_color_at(card_y + row, screen_height);
        surface.fill_rect(Rect::new(0, row, card_w, 1), bg);
    }

    // Outer 1px border and inner card body.
    fill_rounded_rect(&mut surface, 0, 0, card_w, card_h, CARD_RADIUS, CARD_BORDER);
    fill_rounded_rect(
        &mut surface,
        1,
        1,
        card_w.saturating_sub(2),
        card_h.saturating_sub(2),
        CARD_RADIUS.saturating_sub(1),
        CARD_BG,
    );

    // Subtle top accent hairline centered inside the card.
    let accent_w = 56usize.min(card_w.saturating_sub(40));
    let accent_x = card_w.saturating_sub(accent_w) / 2;
    fill_rounded_rect(&mut surface, accent_x, 1, accent_w, 2, 1, ACCENT_SOFT);

    // Centered circular emblem with vector power icon.
    let badge_cx = card_w / 2;
    let badge_cy = BADGE_TOP + BADGE_RADIUS;
    draw_power_badge(&mut surface, badge_cx, badge_cy);

    // Title text.
    let title = phase.title();
    let (title_w, _) = measure_text_ttf(FontId::SemiBold, TITLE_FONT_SIZE, title);
    draw_text_ttf(
        &mut surface,
        card_w.saturating_sub(title_w) / 2,
        TITLE_TOP,
        FontId::SemiBold,
        TITLE_FONT_SIZE,
        TEXT,
        title,
    );

    // Status subtitle.
    let subtitle = phase.subtitle();
    let (sub_w, _) = measure_text_ttf(FontId::Regular, STATUS_FONT_SIZE, subtitle);
    draw_text_ttf(
        &mut surface,
        card_w.saturating_sub(sub_w) / 2,
        STATUS_TOP,
        FontId::Regular,
        STATUS_FONT_SIZE,
        MUTED,
        subtitle,
    );

    // Progress bar track and active fill.
    let bar_w = PROGRESS_WIDTH.min(card_w.saturating_sub(64));
    let bar_x = card_w.saturating_sub(bar_w) / 2;
    let bar_y = PROGRESS_TOP.min(card_h.saturating_sub(PROGRESS_HEIGHT + 12));
    fill_rounded_rect(
        &mut surface,
        bar_x,
        bar_y,
        bar_w,
        PROGRESS_HEIGHT,
        PROGRESS_HEIGHT / 2,
        PROGRESS_TRACK,
    );
    let fill_w = (bar_w * phase.progress_percent() / 100).min(bar_w);
    if fill_w > 0 {
        fill_rounded_rect(
            &mut surface,
            bar_x,
            bar_y,
            fill_w,
            PROGRESS_HEIGHT,
            PROGRESS_HEIGHT / 2,
            ACCENT,
        );
    }

    let _ = framebuffer::flush_opaque_rect(
        card_x,
        card_y,
        0,
        0,
        card_w,
        card_h,
        card_w,
        card_h,
        surface.pixels(),
    );
    Some((card_x, card_y, card_w, card_h))
}

fn draw_footer(screen_width: usize, screen_height: usize) {
    let label = "LeafOS";
    let (label_w, label_h) = measure_text_ttf(FontId::SemiBold, FOOTER_FONT_SIZE, label);
    let foot_w = (label_w + 32).min(screen_width);
    let foot_h = FOOTER_HEIGHT.min(screen_height);
    if foot_w == 0 || foot_h == 0 || screen_height < FOOTER_BOTTOM_MARGIN + foot_h {
        return;
    }
    let foot_x = screen_width.saturating_sub(foot_w) / 2;
    let foot_y = screen_height - FOOTER_BOTTOM_MARGIN - foot_h;
    let Some(mut surface) = Surface::new(foot_w, foot_h) else {
        return;
    };
    for row in 0..foot_h {
        let bg = backdrop_color_at(foot_y + row, screen_height);
        surface.fill_rect(Rect::new(0, row, foot_w, 1), bg);
    }
    draw_text_ttf(
        &mut surface,
        foot_w.saturating_sub(label_w) / 2,
        foot_h.saturating_sub(label_h) / 2,
        FontId::SemiBold,
        FOOTER_FONT_SIZE,
        FOOTER_MUTED,
        label,
    );
    let _ = framebuffer::flush_opaque_rect(
        foot_x,
        foot_y,
        0,
        0,
        foot_w,
        foot_h,
        foot_w,
        foot_h,
        surface.pixels(),
    );
}

/// Renders the shutdown screen for `phase`.
///
/// When `full_redraw` is `true`, repaints the gradient backdrop, centered card,
/// and footer wordmark. Otherwise updates only the centered status card.
pub fn render(phase: ShutdownPhase, full_redraw: bool) {
    if !framebuffer::is_initialized() {
        return;
    }
    let Some((screen_width, screen_height)) = framebuffer::dimensions() else {
        return;
    };

    {
        let mut gui = state().lock();
        gui.active = false;
    }

    let _canvas_guard = CANVAS_LOCK.lock();
    framebuffer::move_pointer((-1, -1));
    framebuffer::begin_frame();
    if full_redraw {
        draw_backdrop(screen_width, screen_height);
        let _ = draw_card(screen_width, screen_height, phase);
        draw_footer(screen_width, screen_height);
        framebuffer::end_frame();
    } else if let Some(rect) = draw_card(screen_width, screen_height, phase) {
        framebuffer::end_frame_with_rects(&[rect]);
    } else {
        framebuffer::end_frame();
    }
}
