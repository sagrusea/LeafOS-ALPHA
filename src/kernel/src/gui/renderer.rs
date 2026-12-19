//! GUI rendering and framebuffer presentation.
//!
//! Widgets are rasterized into window-local surfaces. The compositor then
//! rebuilds only damaged screen regions in z order and submits those regions
//! to the framebuffer driver.

use super::backend as framebuffer;
use super::window_manager::{GuiState, focused_title};
use super::*;
use crate::sync::{Mutex, Once};
use core::sync::atomic::{AtomicU64, Ordering};

static LAST_TOP_BAR_SECOND: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_GUI_FRAME_SLOT: AtomicU64 = AtomicU64::new(u64::MAX);
pub(super) static CANVAS_LOCK: Mutex<()> = Mutex::new(());
static COMPOSITOR: Once<Option<Mutex<Compositor>>> = Once::new();

const POINTER_WIDTH: usize = 12;
const POINTER_ROWS: [u16; 16] = [
    0b100000000000,
    0b110000000000,
    0b101000000000,
    0b100100000000,
    0b100010000000,
    0b100001000000,
    0b100000100000,
    0b100000010000,
    0b100000001000,
    0b100000000100,
    0b100000000010,
    0b100000000001,
    0b111111111000,
    0b111111101110,
    0b111110000111,
    0b111000000011,
];

const fn scale_icon_mask(rows: [u8; 8]) -> [u16; 16] {
    let mut scaled = [0u16; 16];
    let mut y = 0;
    while y < 8 {
        let mut row = 0u16;
        let mut x = 0;
        while x < 8 {
            if rows[y] & (1 << (7 - x)) != 0 {
                row |= 3 << (14 - x * 2);
            }
            x += 1;
        }
        scaled[y * 2] = row;
        scaled[y * 2 + 1] = row;
        y += 1;
    }
    scaled
}

#[derive(Clone, Copy)]
struct AppIcon {
    base: [u16; 16],
    detail: [u16; 16],
    base_argb: u32,
    detail_argb: u32,
}

const APP_ICONS: [AppIcon; 4] = [
    AppIcon {
        base: scale_icon_mask([0x7e, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7e]),
        detail: scale_icon_mask([0x00, 0x00, 0x30, 0x18, 0x0c, 0x18, 0x18, 0x00]),
        base_argb: 0xff263b54,
        detail_argb: 0xff60d8b0,
    },
    AppIcon {
        base: scale_icon_mask([0x3c, 0x24, 0x24, 0x24, 0x24, 0x24, 0x3c, 0x00]),
        detail: scale_icon_mask([0x00, 0x00, 0x18, 0x18, 0x18, 0x18, 0x00, 0x00]),
        base_argb: 0xff345274,
        detail_argb: 0xffb7d8f6,
    },
    AppIcon {
        base: scale_icon_mask([0x3c, 0x42, 0x81, 0x81, 0x81, 0x81, 0x42, 0x3c]),
        detail: scale_icon_mask([0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x18, 0x00]),
        base_argb: 0xff34516b,
        detail_argb: 0xffffd27a,
    },
    AppIcon {
        base: scale_icon_mask([0x7e, 0x42, 0x5a, 0x5a, 0x42, 0x42, 0x42, 0x7e]),
        detail: scale_icon_mask([0x00, 0x00, 0x24, 0x24, 0x00, 0x24, 0x24, 0x00]),
        base_argb: 0xff264f4a,
        detail_argb: 0xff67dfb2,
    },
];

const MINIMIZE_GLYPH: [u8; 8] = [0, 0, 0, 0, 0x3c, 0, 0, 0];
const MAXIMIZE_GLYPH: [u8; 8] = [0x7e, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7e, 0];
const RESTORE_GLYPH: [u8; 8] = [0x1e, 0x12, 0x12, 0x7e, 0x60, 0x60, 0x7e, 0];
const CLOSE_GLYPH: [u8; 8] = [0x42, 0x24, 0x18, 0x18, 0x18, 0x24, 0x42, 0];

fn argb_rgb(color: u32) -> (u8, u8, u8) {
    (
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
    )
}

fn icon_for_title(title: &[u8]) -> usize {
    if title.eq_ignore_ascii_case(b"Terminal") || title.eq_ignore_ascii_case(b"Shell") {
        0
    } else if title.eq_ignore_ascii_case(b"Edit")
        || title.eq_ignore_ascii_case(b"Editor")
        || title.eq_ignore_ascii_case(b"Text editor")
    {
        1
    } else if title.eq_ignore_ascii_case(b"Calculator") {
        3
    } else {
        2
    }
}

fn draw_app_icon(x: usize, y: usize, icon: &AppIcon) {
    framebuffer::draw_bitmap(x, y, 16, &icon.base, argb_rgb(icon.base_argb));
    framebuffer::draw_bitmap(x, y, 16, &icon.detail, argb_rgb(icon.detail_argb));
}

fn draw_surface_bitmap(
    surface: &mut Surface,
    x: usize,
    y: usize,
    rows: &[u8; 8],
    color: (u8, u8, u8),
) {
    for (row_index, row) in rows.iter().copied().enumerate() {
        for column in 0..8 {
            if row & (1 << (7 - column)) != 0 {
                surface.fill_rect(Rect::new(x + column, y + row_index, 1, 1), color);
            }
        }
    }
}

fn compositor() -> Option<&'static Mutex<Compositor>> {
    if !framebuffer::is_initialized() {
        return None;
    }
    let (width, height) = framebuffer::dimensions()?;
    COMPOSITOR
        .call_once(|| Compositor::new(width, height).map(Mutex::new))
        .as_ref()
}

pub(super) fn initialize() {
    let _ = compositor();
}

pub(super) fn render_desktop() {
    if !framebuffer::is_initialized() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    render_desktop_locked();
}

pub(super) fn render_desktop_locked() {
    render_desktop_contents(true);
}

pub(super) fn queue_pending_gui_frame(
    gui: &mut GuiState,
    old_cursor: (i32, i32),
    full_redraw: bool,
) {
    gui.pending_cursor_old.get_or_insert(old_cursor);
    gui.pending_full_redraw |= full_redraw;
    gui.needs_frame.store(true, Ordering::Release);
}

/// Presents one coalesced GUI update from the scheduler's non-interrupt path.
pub fn flush_pending_gui_frame() {
    let tick = crate::time::timer::ticks();
    let frame_slot = tick.saturating_mul(60) / crate::time::timer::TICKS_PER_SECOND;
    let gui = state();
    if !gui.lock().needs_frame.load(Ordering::Acquire) {
        return;
    }

    let previous_slot = LAST_GUI_FRAME_SLOT.load(Ordering::Acquire);
    if previous_slot == frame_slot
        || LAST_GUI_FRAME_SLOT
            .compare_exchange(
                previous_slot,
                frame_slot,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
    {
        return;
    }

    if !gui.lock().needs_frame.swap(false, Ordering::AcqRel) {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    let (active, old_cursor, full_redraw, cursor) = {
        let mut gui = gui.lock();
        let old_cursor = gui.pending_cursor_old.take().unwrap_or(gui.cursor);
        let full_redraw = core::mem::replace(&mut gui.pending_full_redraw, false);
        (gui.active, old_cursor, full_redraw, gui.cursor)
    };
    if !active {
        return;
    }
    if full_redraw {
        render_desktop_locked();
    } else {
        render_mouse_update_locked(old_cursor, cursor);
    }
}

fn refresh_compositor_layers(compositor: &mut Compositor, gui: &GuiState) {
    refresh_compositor_layers_with_damage(compositor, gui, None);
}

fn refresh_compositor_layers_with_damage(
    compositor: &mut Compositor,
    gui: &GuiState,
    partial_damage: Option<(u32, Rect)>,
) {
    compositor.begin_scene_update();
    for (z_rank, slot) in gui.z_order.iter().copied().enumerate() {
        let window = &gui.windows[slot];
        if !window.visible {
            continue;
        }
        let bounds = Rect::new(window.x, window.y, window.width, window.height);
        let is_focused = gui.focused == Some(window.id);
        let can_redraw_partially = partial_damage.is_some_and(|(damage_id, damage)| {
            damage_id == window.id
                && !window.terminal
                && damage.y >= 40
                && damage.bottom() <= window.height
                && compositor.can_partial_update(window.id, bounds, is_focused)
        });
        let Some((surface, needs_redraw)) =
            compositor.upsert_window(window.id, bounds, window.revision, is_focused, z_rank)
        else {
            continue;
        };
        if needs_redraw {
            if can_redraw_partially {
                let (_, damage) = partial_damage.expect("partial damage was checked");
                render_window_surface_region(window, surface, damage);
            } else {
                render_window_surface(window, surface, is_focused);
            }
        }
    }
    compositor.finish_scene_update();
}

fn present_damage(compositor: &Compositor, batch: DamageBatch) {
    let output = compositor.output();
    let output_pixels = output.pixels();
    let output_width = output.width();
    let output_height = output.height();

    for rect in batch.iter() {
        // Clip to output bounds
        let x = rect.x.min(output_width);
        let y = rect.y.min(output_height);
        let end_x = rect.x.saturating_add(rect.width).min(output_width);
        let end_y = rect.y.saturating_add(rect.height).min(output_height);
        if x >= end_x || y >= end_y {
            continue;
        }
        let width = end_x - x;
        let height = end_y - y;

        // Fast path: compositor output is fully opaque (alpha=0xff), so the
        // whole damaged rectangle can be copied without alpha blending.
        let _ = framebuffer::flush_opaque_rect(
            x,
            y,
            x,
            y,
            width,
            height,
            output_width,
            output_height,
            output_pixels,
        );
    }
}

fn restore_system_overlays(compositor_damage: DamageBatch) {
    let (screen_width, screen_height) = framebuffer::dimensions().unwrap_or((1280, 800));
    let top_bar = Rect::new(0, 0, screen_width, STATUS_BAR_HEIGHT);
    let dock_bounds = bottom_dock_bounds(screen_width, screen_height);
    let dock = Rect::new(dock_bounds.0, dock_bounds.1, dock_bounds.2, dock_bounds.3);
    let (taskbar_bounds, launcher_open) = {
        let gui = state().lock();
        (
            running_taskbar_bounds(&gui, screen_width, screen_height)
                .map(|(x, y, width, height)| Rect::new(x, y, width, height)),
            gui.launcher_open,
        )
    };
    let launcher_menu = Rect::new(8, STATUS_BAR_HEIGHT, 192, 88);
    let mut redraw_top_bar = false;
    let mut redraw_dock = false;
    let mut redraw_taskbar = false;
    let mut redraw_launcher = false;
    for rect in compositor_damage.iter() {
        redraw_top_bar |= rect.intersection(top_bar).is_some();
        redraw_dock |= rect.intersection(dock).is_some();
        redraw_taskbar |= taskbar_bounds.is_some_and(|bounds| rect.intersection(bounds).is_some());
        redraw_launcher |= launcher_open && rect.intersection(launcher_menu).is_some();
    }
    if !redraw_top_bar && !redraw_dock && !redraw_taskbar && !redraw_launcher {
        return;
    }
    let title = {
        let gui = state().lock();
        focused_title(&gui)
    };
    if redraw_top_bar {
        draw_top_bar(screen_width, &title.0[..title.1]);
    }
    if redraw_dock {
        draw_bottom_dock(screen_width, screen_height);
    }
    if redraw_taskbar {
        draw_running_taskbar(screen_width, screen_height);
    }
    if redraw_launcher {
        draw_launcher_menu();
    }
}

fn render_desktop_contents(draw_cursor: bool) {
    if !framebuffer::is_initialized() {
        return;
    }

    let (screen_width, screen_height) = framebuffer::dimensions().unwrap_or((1280, 800));
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let gui = state().lock();
    let (title, title_length) = focused_title(&gui);
    let cursor = gui.cursor;
    refresh_compositor_layers(&mut compositor, &gui);
    drop(gui);

    compositor.mark_full_damage();
    let batch = compositor.compose(DESKTOP);

    framebuffer::begin_frame();
    present_damage(&compositor, batch);
    draw_top_bar(screen_width, &title[..title_length]);
    draw_running_taskbar(screen_width, screen_height);
    draw_bottom_dock(screen_width, screen_height);
    draw_launcher_menu();
    if draw_cursor {
        draw_cursor_locked(cursor);
    }
    framebuffer::end_frame();
}

fn draw_launcher_menu() {
    let mouse_inverse = {
        let gui = state().lock();
        if !gui.launcher_open {
            return;
        }
        gui.mouse_inverse
    };
    framebuffer::draw_rect(8, STATUS_BAR_HEIGHT, 192, 88, PANEL);
    framebuffer::draw_rect(8, STATUS_BAR_HEIGHT, 192, 2, ACCENT);
    for row in 1..3 {
        framebuffer::draw_rect(16, STATUS_BAR_HEIGHT + row * 28, 176, 1, WINDOW_BORDER);
    }
    for (row, label, icon, color) in [
        (0, b"Calculator".as_slice(), 3, ACCENT),
        (1, b"Open terminal".as_slice(), 0, TEXT),
        (
            2,
            if mouse_inverse {
                b"Wheel: inverted".as_slice()
            } else {
                b"Wheel: normal".as_slice()
            },
            2,
            MUTED,
        ),
    ] {
        let y = STATUS_BAR_HEIGHT + row * 28 + 6;
        draw_app_icon(18, y, &APP_ICONS[icon]);
        framebuffer::draw_text(42, y + 4, label, color);
    }
}

fn render_window_surface(window: &Window, surface: &mut Surface, focused: bool) {
    surface.clear_transparent();
    surface.fill_rect(Rect::new(0, 0, window.width, window.height), WINDOW_BODY);
    surface.fill_rect(
        Rect::new(0, 0, window.width, 40.min(window.height)),
        if focused {
            WINDOW_HEADER_FOCUSED
        } else {
            WINDOW_HEADER
        },
    );
    surface.fill_rect(
        Rect::new(0, 0, window.width, 3.min(window.height)),
        if focused { ACCENT } else { WINDOW_BORDER },
    );
    surface.fill_rect(Rect::new(0, 39, window.width, 1), WINDOW_BORDER);
    surface.fill_rect(Rect::new(0, 0, 1, window.height), WINDOW_BORDER);
    if window.width > 1 {
        surface.fill_rect(
            Rect::new(window.width - 1, 0, 1, window.height),
            WINDOW_BORDER,
        );
    }
    if window.height > 1 {
        surface.fill_rect(
            Rect::new(0, window.height - 1, window.width, 1),
            WINDOW_BORDER,
        );
    }
    surface.draw_text(24, 28, &window.title[..window.title_length], TEXT);

    for index in 0..3 {
        let Some((x, y, width, height)) = window_control_bounds(window.width, index) else {
            continue;
        };
        let is_close = index == 2;
        let background = if is_close {
            (112, 52, 65)
        } else {
            (43, 58, 75)
        };
        surface.fill_rect(Rect::new(x, y, width, height), WINDOW_BORDER);
        surface.fill_rect(Rect::new(x + 1, y + 1, width - 2, height - 2), background);
        surface.fill_rect(Rect::new(x + 1, y + 1, width - 2, 1), CONTROL);
        let glyph = match index {
            0 => &MINIMIZE_GLYPH,
            1 if window.maximized => &RESTORE_GLYPH,
            1 => &MAXIMIZE_GLYPH,
            _ => &CLOSE_GLYPH,
        };
        draw_surface_bitmap(surface, x + 5, y + 5, glyph, TEXT);
    }
    if window.width >= RESIZE_GRIP_SIZE && window.height >= RESIZE_GRIP_SIZE {
        let grip_x = window.width - RESIZE_GRIP_SIZE;
        let grip_y = window.height - RESIZE_GRIP_SIZE;
        surface.fill_rect(Rect::new(grip_x + 4, grip_y + 8, 4, 1), MUTED);
        surface.fill_rect(Rect::new(grip_x + 7, grip_y + 5, 1, 4), MUTED);
        surface.fill_rect(Rect::new(grip_x + 10, grip_y + 2, 1, 7), MUTED);
    }

    if window.terminal {
        draw_terminal_surface(window, surface, None);
    } else {
        surface.draw_text(24, 58, b"Window surface ready", MUTED);
        for rect in window.rects[..window.rect_count].iter() {
            surface.fill_rect(
                Rect::new(rect.x, rect.y, rect.width, rect.height),
                rect.color,
            );
        }
        for text in window.texts[..window.text_count].iter() {
            surface.draw_text(text.x, text.y, &text.bytes[..text.length], text.color);
        }
    }
}

fn render_window_surface_region(window: &Window, surface: &mut Surface, damage: Rect) {
    let Some(region) = damage.intersection(Rect::new(0, 40, window.width, window.height - 40))
    else {
        return;
    };
    surface.fill_rect(region, WINDOW_BODY);

    for border in [
        Rect::new(0, 40, 1, window.height - 40),
        Rect::new(window.width.saturating_sub(1), 40, 1, window.height - 40),
        Rect::new(0, window.height.saturating_sub(1), window.width, 1),
    ] {
        if let Some(border) = border.intersection(region) {
            surface.fill_rect(border, WINDOW_BORDER);
        }
    }

    let label_damage = Rect::new(
        24,
        58,
        b"Window surface ready".len() * TERMINAL_CELL_WIDTH,
        8,
    );
    if label_damage.intersection(region).is_some() && !window.terminal {
        surface.draw_text(24, 58, b"Window surface ready", MUTED);
    }

    if window.width >= RESIZE_GRIP_SIZE && window.height >= RESIZE_GRIP_SIZE {
        let grip_x = window.width - RESIZE_GRIP_SIZE;
        let grip_y = window.height - RESIZE_GRIP_SIZE;
        for mark in [
            Rect::new(grip_x + 4, grip_y + 8, 4, 1),
            Rect::new(grip_x + 7, grip_y + 5, 1, 4),
            Rect::new(grip_x + 10, grip_y + 2, 1, 7),
        ] {
            if let Some(mark) = mark.intersection(region) {
                surface.fill_rect(mark, MUTED);
            }
        }
    }

    for rect in window.rects[..window.rect_count].iter() {
        let rect_bounds = Rect::new(rect.x, rect.y, rect.width, rect.height);
        if let Some(clipped) = rect_bounds.intersection(region) {
            surface.fill_rect(clipped, rect.color);
        }
    }
    for text in window.texts[..window.text_count].iter() {
        let text_bounds = Rect::new(
            text.x,
            text.y,
            text.length.saturating_mul(TERMINAL_CELL_WIDTH),
            8,
        );
        if text_bounds.intersection(region).is_some() {
            surface.draw_text(text.x, text.y, &text.bytes[..text.length], text.color);
        }
    }
}

fn draw_terminal_surface(
    window: &Window,
    surface: &mut Surface,
    dirty_rows: Option<(usize, usize)>,
) {
    const TERMINAL_BACKGROUND: (u8, u8, u8) = (8, 14, 22);
    let body_x = 8;
    let body_y = 46;
    let body_width = window.width.saturating_sub(16);
    let body_height = window.height.saturating_sub(54);
    let rows = (body_height / TERMINAL_LINE_STRIDE).min(TERMINAL_ROWS);
    let columns = (body_width / TERMINAL_CELL_WIDTH).min(TERMINAL_COLUMNS);
    let first_visible = window
        .terminal_buffer
        .line_count
        .saturating_sub(rows.saturating_add(window.terminal_buffer.scrollback_offset));

    if dirty_rows.is_none() {
        surface.fill_rect(
            Rect::new(body_x, body_y, body_width, body_height),
            TERMINAL_BACKGROUND,
        );
    }

    if rows == 0 {
        return;
    }

    for visible_row in 0..rows {
        let buffer_row = first_visible + visible_row;
        if dirty_rows.is_some_and(|(start, end)| buffer_row < start || buffer_row > end) {
            continue;
        }
        let line_index = (window.terminal_buffer.first_line + buffer_row) % TERMINAL_ROWS;
        let line = &window.terminal_buffer.lines[line_index];
        let length = line.length.min(columns);
        let y = body_y + visible_row * TERMINAL_LINE_STRIDE;
        surface.fill_rect(
            Rect::new(body_x, y, body_width, TERMINAL_LINE_STRIDE),
            TERMINAL_BACKGROUND,
        );
        if length != 0 {
            let color = (
                ((line.color >> 16) & 0xff) as u8,
                ((line.color >> 8) & 0xff) as u8,
                (line.color & 0xff) as u8,
            );
            surface.draw_text(body_x, y, &line.bytes[..length], color);
        }
    }

    if let Some((cursor_line, cursor_column)) = window.terminal_buffer.input_cursor {
        let cursor_buffer_row =
            (cursor_line + TERMINAL_ROWS - window.terminal_buffer.first_line) % TERMINAL_ROWS;
        if cursor_buffer_row >= first_visible
            && cursor_buffer_row < first_visible + rows
            && cursor_column < columns
            && dirty_rows.is_none_or(|(start, end)| (start..=end).contains(&cursor_buffer_row))
        {
            surface.fill_rect(
                Rect::new(
                    body_x + cursor_column * TERMINAL_CELL_WIDTH,
                    body_y + (cursor_buffer_row - first_visible) * TERMINAL_LINE_STRIDE + 6,
                    6,
                    2,
                ),
                window.terminal_buffer.foreground,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct TerminalDamageInfo {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    line_count: usize,
    scrollback_offset: usize,
}

fn terminal_damage(window: TerminalDamageInfo, rows: Option<(usize, usize)>) -> Option<Rect> {
    let body_x = window.x.saturating_add(8);
    let body_y = window.y.saturating_add(46);
    let body_width = window.width.saturating_sub(16);
    let body_height = window.height.saturating_sub(54);
    let visible_rows = (body_height / TERMINAL_LINE_STRIDE).min(TERMINAL_ROWS);
    if visible_rows == 0 || body_width == 0 || body_height == 0 {
        return None;
    }
    let first_visible = window
        .line_count
        .saturating_sub(visible_rows.saturating_add(window.scrollback_offset));
    let (start, end) = match rows {
        None => return Some(Rect::new(body_x, body_y, body_width, body_height)),
        Some((start, end)) => (
            start.max(first_visible),
            end.min(first_visible + visible_rows - 1),
        ),
    };
    if start > end {
        return None;
    }
    let first_pixel_row = start - first_visible;
    let row_count = end - start + 1;
    Some(Rect::new(
        body_x,
        body_y + first_pixel_row * TERMINAL_LINE_STRIDE,
        body_width,
        row_count * TERMINAL_LINE_STRIDE,
    ))
}

pub(super) fn render_terminal_rows(owner: u64, rows: Option<(usize, usize)>) {
    if !framebuffer::is_initialized() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    let (active, cursor) = {
        let gui = state().lock();
        (gui.active, gui.cursor)
    };
    render_terminal_rows_locked(owner, rows);
    if active {
        framebuffer::begin_frame();
        draw_cursor_locked(cursor);
        let mut rects = [(0usize, 0usize, 0usize, 0usize); 2];
        let mut count = 0;
        append_cursor_damage(&mut rects, &mut count, cursor);
        framebuffer::end_frame_with_rects(&rects[..count]);
    }
}

pub(super) fn render_terminal_rows_locked(owner: u64, rows: Option<(usize, usize)>) {
    if !framebuffer::is_initialized() {
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let gui = state().lock();
    let target = gui
        .windows
        .iter()
        .find(|window| window.visible && window.terminal && window.owner == owner)
        .map(|window| TerminalDamageInfo {
            x: window.x,
            y: window.y,
            width: window.width,
            height: window.height,
            line_count: window.terminal_buffer.line_count,
            scrollback_offset: window.terminal_buffer.scrollback_offset,
        });
    let Some(window) = target else {
        return;
    };
    let Some(damage) = terminal_damage(window, rows) else {
        return;
    };
    refresh_compositor_layers(&mut compositor, &gui);
    compositor.mark_damage(damage);
    drop(gui);
    let batch = compositor.compose(DESKTOP);
    framebuffer::begin_frame();
    present_damage(&compositor, batch);
    restore_system_overlays(batch);
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS];
    let count = batch.copy_rects(&mut rects);
    framebuffer::end_frame_with_rects(&rects[..count]);
}

/// Redraw one window-local region through the same surface/composition path.
/// This is used for widget drawing so an unrelated part of the desktop is not
/// recomposed or copied to the physical framebuffer.
pub(super) fn render_window_area(owner: u64, id: u32, local_damage: Rect) {
    if !framebuffer::is_initialized() || local_damage.is_empty() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let gui = state().lock();
    let Some(window) = gui
        .windows
        .iter()
        .find(|window| window.visible && window.id == id && window.owner == owner)
    else {
        return;
    };
    let damage = Rect::new(
        window.x.saturating_add(local_damage.x),
        window.y.saturating_add(local_damage.y),
        local_damage.width,
        local_damage.height,
    );
    let (active, cursor) = (gui.active, gui.cursor);
    refresh_compositor_layers_with_damage(&mut compositor, &gui, Some((id, local_damage)));
    compositor.mark_damage(damage);
    drop(gui);
    let batch = compositor.compose(DESKTOP);
    framebuffer::begin_frame();
    present_damage(&compositor, batch);
    restore_system_overlays(batch);
    if active {
        draw_cursor_locked(cursor);
    }
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS + 2];
    let count = batch.copy_rects(&mut rects);
    let mut count = count;
    if active {
        append_cursor_damage(&mut rects, &mut count, cursor);
    }
    framebuffer::end_frame_with_rects(&rects[..count]);
}

pub(super) fn render_mouse_update_locked(old: (i32, i32), new: (i32, i32)) {
    if !framebuffer::is_initialized() {
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let gui = state().lock();
    refresh_compositor_layers(&mut compositor, &gui);
    mark_cursor_damage(&mut compositor, old);
    mark_cursor_damage(&mut compositor, new);
    drop(gui);

    let batch = compositor.compose(DESKTOP);
    framebuffer::begin_frame();
    present_damage(&compositor, batch);
    restore_system_overlays(batch);
    draw_cursor_locked(new);
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS];
    let count = batch.copy_rects(&mut rects);
    framebuffer::end_frame_with_rects(&rects[..count]);
}

fn mark_cursor_damage(compositor: &mut Compositor, (x, y): (i32, i32)) {
    if x >= 0 && y >= 0 {
        compositor.mark_damage(Rect::new(
            x as usize,
            y as usize,
            POINTER_WIDTH,
            POINTER_ROWS.len(),
        ));
    }
}

fn draw_top_bar(screen_width: usize, active_title: &[u8]) {
    framebuffer::draw_rect(0, 0, screen_width, STATUS_BAR_HEIGHT, PANEL);
    framebuffer::draw_rect(0, 0, screen_width, 2, ACCENT);
    framebuffer::draw_rect(12, 8, 18, 18, ACCENT);
    framebuffer::draw_rect(16, 12, 10, 3, TEXT);
    framebuffer::draw_rect(16, 18, 7, 3, TEXT);
    framebuffer::draw_text(38, 12, b"LeafOS", TEXT);
    framebuffer::draw_rect(92, 8, 1, 16, WINDOW_BORDER);
    framebuffer::draw_text(104, 12, &active_title[..active_title.len().min(8)], MUTED);

    let mut clock = [0; 8];
    format_clock(&mut clock, crate::timer::ticks());
    framebuffer::draw_text(screen_width.saturating_sub(136), 12, &clock, TEXT);

    for core in 0..3 {
        let x = screen_width.saturating_sub(44) + core * 12;
        framebuffer::draw_rect(x, 6, 8, 14, CARD);
        let idle = crate::scheduler::cpu_is_idle(core).unwrap_or(true);
        let load_height = if idle { 4 } else { 12 };
        framebuffer::draw_rect(
            x + 1,
            19 - load_height,
            6,
            load_height,
            if idle { MUTED } else { ACCENT },
        );
        framebuffer::draw_text(x, 22, &[b'0' + core as u8], MUTED);
    }
}

fn draw_running_taskbar(screen_width: usize, screen_height: usize) {
    let gui = state().lock();
    let Some((start_x, start_y, first_item, item_count)) =
        window_manager::taskbar_layout(&gui, screen_width, screen_height)
    else {
        return;
    };
    let stride = TASKBAR_ITEM_WIDTH + TASKBAR_ITEM_GAP;
    for (item_index, window) in gui
        .z_order
        .iter()
        .map(|&slot| &gui.windows[slot])
        .filter(|window| window.visible || window.minimized)
        .skip(first_item)
        .take(item_count)
        .enumerate()
    {
        let x = start_x + item_index * stride;
        framebuffer::draw_rect(
            x,
            start_y,
            TASKBAR_ITEM_WIDTH,
            TASKBAR_ITEM_HEIGHT,
            WINDOW_BORDER,
        );
        framebuffer::draw_rect(
            x + 1,
            start_y + 1,
            TASKBAR_ITEM_WIDTH - 2,
            TASKBAR_ITEM_HEIGHT - 2,
            if window.minimized {
                DOCK_BUTTON
            } else if gui.focused == Some(window.id) {
                WINDOW_HEADER_FOCUSED
            } else {
                CARD
            },
        );
        draw_app_icon(
            x + 6,
            start_y + (TASKBAR_ITEM_HEIGHT - 16) / 2,
            &APP_ICONS[icon_for_title(&window.title[..window.title_length])],
        );
        framebuffer::draw_text(
            x + 28,
            start_y + 10,
            &window.title[..window.title_length.min(8)],
            TEXT,
        );
        if gui.focused == Some(window.id) {
            framebuffer::draw_rect(
                x + 1,
                start_y + TASKBAR_ITEM_HEIGHT - 3,
                TASKBAR_ITEM_WIDTH - 2,
                2,
                ACCENT,
            );
        }
    }
}

pub(super) fn format_clock(output: &mut [u8; 8], ticks: u64) {
    let total_seconds = ticks / crate::timer::TICKS_PER_SECOND;
    let hours = (total_seconds / 3_600) % 24;
    let minutes = (total_seconds / 60) % 60;
    let seconds = total_seconds % 60;
    output[0] = b'0' + (hours / 10) as u8;
    output[1] = b'0' + (hours % 10) as u8;
    output[2] = b':';
    output[3] = b'0' + (minutes / 10) as u8;
    output[4] = b'0' + (minutes % 10) as u8;
    output[5] = b':';
    output[6] = b'0' + (seconds / 10) as u8;
    output[7] = b'0' + (seconds % 10) as u8;
}

fn draw_bottom_dock(screen_width: usize, screen_height: usize) {
    let dock = bottom_dock_bounds(screen_width, screen_height);
    framebuffer::draw_rect(dock.0, dock.1, dock.2, dock.3, DOCK);
    framebuffer::draw_rect(dock.0, dock.1, dock.2, 1, WINDOW_BORDER);
    for (index, label) in [
        b"Terminal".as_slice(),
        b"Edit".as_slice(),
        b"Info".as_slice(),
        b"Calc".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let button = dock_button_bounds(index, dock);
        framebuffer::draw_rect(button.0, button.1, button.2, button.3, DOCK_BUTTON);
        framebuffer::draw_rect(
            button.0,
            button.1 + button.3.saturating_sub(2),
            button.2,
            2,
            ACCENT,
        );
        let icon_y = button.1 + button.3.saturating_sub(16) / 2;
        draw_app_icon(button.0 + 10, icon_y, &APP_ICONS[index]);
        let text_x = button.0 + 34;
        let text_y = button.1 + button.3.saturating_sub(8) / 2;
        framebuffer::draw_text(text_x, text_y, label, TEXT);
    }
}

pub fn refresh_top_bar_if_due() {
    if !framebuffer::is_initialized() {
        return;
    }
    let second = crate::timer::uptime_seconds();
    let mut previous = LAST_TOP_BAR_SECOND.load(Ordering::Acquire);
    loop {
        if previous == second {
            return;
        }
        match LAST_TOP_BAR_SECOND.compare_exchange_weak(
            previous,
            second,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(actual) => previous = actual,
        }
    }

    if !is_active() {
        return;
    }

    let _canvas = CANVAS_LOCK.lock();
    let (active, cursor, title) = {
        let gui = state().lock();
        (gui.active, gui.cursor, focused_title(&gui))
    };
    if !active {
        return;
    }
    let (screen_width, _) = framebuffer::dimensions().unwrap_or((1280, 800));
    framebuffer::begin_frame();
    draw_top_bar(screen_width, &title.0[..title.1]);
    draw_cursor_locked(cursor);
    let mut rects = [(0usize, 0usize, 0usize, 0usize); 3];
    rects[0] = (0, 0, screen_width, STATUS_BAR_HEIGHT);
    let mut count = 1;
    append_cursor_damage(&mut rects, &mut count, cursor);
    framebuffer::end_frame_with_rects(&rects[..count]);
}

pub(super) fn remove_cursor((x, y): (i32, i32)) {
    let _canvas = CANVAS_LOCK.lock();
    render_mouse_update_locked((x, y), (-1, -1));
}

pub(super) fn draw_cursor_locked((x, y): (i32, i32)) {
    if x < 0 || y < 0 {
        return;
    }
    framebuffer::draw_bitmap(x as usize, y as usize, POINTER_WIDTH, &POINTER_ROWS, TEXT);
}

pub(super) fn append_cursor_damage(
    rects: &mut [(usize, usize, usize, usize)],
    count: &mut usize,
    (x, y): (i32, i32),
) {
    if x < 0 || y < 0 || *count >= rects.len() {
        return;
    }
    rects[*count] = (x as usize, y as usize, POINTER_WIDTH, POINTER_ROWS.len());
    *count += 1;
}

pub(super) const WINDOW_TITLE_BAR_HEIGHT: usize = 40;

pub(super) fn window_content_rect(window: &Window) -> Rect {
    Rect::new(
        window.x.saturating_add(1),
        window.y.saturating_add(WINDOW_TITLE_BAR_HEIGHT),
        window.width.saturating_sub(2),
        window.height.saturating_sub(WINDOW_TITLE_BAR_HEIGHT + 1),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentSurfaceError {
    InvalidWindow,
    CopyFailed,
}

/// Blit a clipped dirty rectangle from a user-supplied pixel surface directly
/// into the compositor's RAM output surface and record the clipped screen rect
/// in its `DamageTracker`.
pub(super) fn present_user_surface(
    owner: u64,
    window_id: u32,
    surface_width: usize,
    surface_height: usize,
    dirty: Rect,
    copy_scanline: impl FnMut(usize, usize, usize, &mut [u8]) -> Result<(), ()>,
) -> Result<Option<(usize, usize, usize, usize)>, PresentSurfaceError> {
    if !framebuffer::is_initialized() {
        let gui = state().lock();
        let exists = gui
            .windows
            .iter()
            .any(|window| window.visible && window.id == window_id && window.owner == owner);
        return if exists {
            Ok(None)
        } else {
            Err(PresentSurfaceError::InvalidWindow)
        };
    }

    let _canvas = CANVAS_LOCK.lock();
    let Some(compositor) = compositor() else {
        let gui = state().lock();
        let exists = gui
            .windows
            .iter()
            .any(|window| window.visible && window.id == window_id && window.owner == owner);
        return if exists {
            Ok(None)
        } else {
            Err(PresentSurfaceError::InvalidWindow)
        };
    };
    let mut compositor = compositor.lock();
    let window_content = {
        let gui = state().lock();
        let Some(window) = gui
            .windows
            .iter()
            .find(|window| window.visible && window.id == window_id && window.owner == owner)
        else {
            return Err(PresentSurfaceError::InvalidWindow);
        };
        window_content_rect(window)
    };
    compositor
        .blit_to_output(
            window_content,
            surface_width,
            surface_height,
            dirty,
            copy_scanline,
        )
        .map(|clipped| clipped.map(|rect| (rect.x, rect.y, rect.width, rect.height)))
        .map_err(|()| PresentSurfaceError::CopyFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn shell_window_uses_the_terminal_icon() {
        assert_eq!(icon_for_title(b"Shell"), 0);
    }
}
