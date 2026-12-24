//! Shutdown uses the current desktop wallpaper and the lock screen's card.
use super::compositor::{Rect, Surface};
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::renderer::{CANVAS_LOCK, existing_compositor};
use super::{ACCENT, MUTED, PANEL, TEXT, WINDOW_BORDER, backend as framebuffer, lockscreen, state};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownPhase {
    SyncingDisks,
    PoweringOff,
    Halted,
}

fn centered(s: &mut Surface, y: usize, font: FontId, size: u16, color: (u8, u8, u8), text: &str) {
    let (width, height) = measure_text_ttf(font, size, text);
    let x = s.width().saturating_sub(width) / 2;
    draw_text_ttf(s, x, y.saturating_sub(height / 2), font, size, color, text);
}

fn power_icon(s: &mut Surface, cx: usize) {
    let left = cx - 24;
    s.rounded(Rect::new(left, 22, 48, 48), 24, (43, 125, 112));
    // Open ring with a gap for the power switch.
    let arc = [
        (17, 15),
        (14, 18),
        (12, 22),
        (12, 27),
        (14, 31),
        (18, 35),
        (22, 36),
        (26, 36),
        (30, 35),
        (34, 31),
        (36, 27),
        (36, 22),
        (34, 18),
        (31, 15),
    ]
    .map(|(x, y)| (left + x, 22 + y));
    for pair in arc.windows(2) {
        s.stroke(pair[0], pair[1], 3, TEXT);
    }
    s.stroke((cx, 33), (cx, 46), 3, TEXT);
}

fn draw_card(s: &mut Surface, phase: ShutdownPhase) {
    let (title, detail) = match phase {
        ShutdownPhase::SyncingDisks => ("Shutting down", "Saving changes to disk…"),
        ShutdownPhase::PoweringOff => ("Powering off", "LeafOS is turning off your device."),
        ShutdownPhase::Halted => ("LeafOS has stopped", "You can now turn off your device."),
    };
    lockscreen::draw_card_background(s);
    let cx = s.width() / 2;
    if s.height() < 176 || s.width() < 260 {
        centered(s, s.height() / 2, FontId::SemiBold, 16, TEXT, title);
        return;
    }
    power_icon(s, cx);
    centered(s, 97, FontId::SemiBold, 22, TEXT, title);
    centered(s, 126, FontId::Regular, 14, MUTED, detail);
    // Two shutdown stages, with no estimated disk progress.
    for i in 0..2 {
        let active = i == 0 || phase != ShutdownPhase::SyncingDisks;
        s.rounded(
            Rect::new(cx - 63 + i * 66, 155, 60, 4),
            2,
            if active { ACCENT } else { WINDOW_BORDER },
        );
    }
}

pub fn render(phase: ShutdownPhase, full_redraw: bool) {
    let Some((width, height)) = framebuffer::dimensions() else {
        return;
    };
    state().lock().active = false;
    let _canvas = CANVAS_LOCK.lock();
    framebuffer::move_pointer((-1, -1));

    let compositor = existing_compositor().map(|c| c.lock());
    let wallpaper = compositor
        .as_ref()
        .map(|c| c.wallpaper())
        .filter(|s| (s.width(), s.height()) == (width, height));
    let w = width.min(368);
    let h = height.min(190);
    let (x, y) = ((width - w) / 2, (height - h) / 2);
    framebuffer::begin_frame();
    if full_redraw {
        if let Some(bg) = wallpaper {
            framebuffer::flush_opaque_rect(0, 0, 0, 0, width, height, width, height, bg.pixels());
        } else {
            framebuffer::draw_rect(0, 0, width, height, PANEL);
        }
    }
    if let Some(mut card) = Surface::new(w, h) {
        if let Some(bg) = wallpaper {
            lockscreen::copy_wallpaper_rect_into(bg, x, y, &mut card);
        } else {
            card.fill_rect(Rect::new(0, 0, w, h), PANEL);
        }
        draw_card(&mut card, phase);
        framebuffer::flush_opaque_rect(x, y, 0, 0, w, h, w, h, card.pixels());
    }
    if full_redraw {
        framebuffer::end_frame();
    } else {
        framebuffer::end_frame_with_rects(&[(x, y, w, h)]);
    }
    crate::framebuffer::finish_shutdown_frame();
}
