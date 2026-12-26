//! GUI rendering and framebuffer presentation.
//!
//! Widgets are rasterized into window-local surfaces. The compositor then
//! rebuilds only damaged screen regions in z order and submits those regions
//! to the framebuffer driver.

use super::backend as framebuffer;
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::window_manager::{GuiState, SwitcherItem, focused_title};
use super::*;
use crate::devices::net::LinkKind;
use crate::sync::{Mutex, Once};
use core::sync::atomic::{AtomicU64, Ordering};

const CPU_REFRESH_HZ: u64 = 4;
static LAST_TOP_BAR_SLOT: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_GUI_FRAME_SLOT: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_CPU_USAGE: Mutex<Option<CpuUsageSnapshot>> = Mutex::new(None);
pub(super) static CANVAS_LOCK: Mutex<()> = Mutex::new(());
static COMPOSITOR: Once<Option<Mutex<Compositor>>> = Once::new();

const TOP_BAR_BRAND_FONT_SIZE: u16 = 14;
const TOP_BAR_TITLE_FONT_SIZE: u16 = 13;
const TOP_BAR_CLOCK_FONT_SIZE: u16 = 13;
const TOP_BAR_CPU_FONT_SIZE: u16 = 13;
const MENU_ITEM_FONT_SIZE: u16 = 13;
const WINDOW_TITLE_FONT_SIZE: u16 = 14;

fn bytes_to_str(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("")
}

fn fit_text<'a>(font: FontId, px: u16, text: &'a str, max_width: usize) -> &'a str {
    if max_width == 0 || text.is_empty() {
        return "";
    }
    if measure_text_ttf(font, px, text).0 <= max_width {
        return text;
    }
    let mut end = text.len();
    while end > 0 {
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        if measure_text_ttf(font, px, &text[..end]).0 <= max_width {
            return &text[..end];
        }
        if end == 0 {
            break;
        }
        end -= 1;
    }
    ""
}

fn draw_framebuffer_text(
    x: usize,
    y: usize,
    font: FontId,
    px: u16,
    text: &str,
    color: (u8, u8, u8),
    background: (u8, u8, u8),
) {
    if text.is_empty() {
        return;
    }
    let (width, height) = measure_text_ttf(font, px, text);
    if width == 0 || height == 0 {
        return;
    }
    let surface_width = width.saturating_add(2);
    let Some(mut surface) = Surface::new(surface_width, height) else {
        return;
    };
    surface.fill_rect(Rect::new(0, 0, surface_width, height), background);
    draw_text_ttf(&mut surface, 1, 0, font, px, color, text);
    let _ = framebuffer::flush_opaque_rect(
        x.saturating_sub(1),
        y,
        0,
        0,
        surface_width,
        height,
        surface_width,
        height,
        surface.pixels(),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CpuUsageSnapshot {
    usage_pct: [Option<u8>; TOP_BAR_CPU_CORES],
}

impl CpuUsageSnapshot {
    fn read() -> Self {
        Self {
            usage_pct: core::array::from_fn(crate::scheduler::cpu_usage_pct),
        }
    }
}

fn cpu_bar_height(usage_pct: u8) -> usize {
    1 + (usize::from(usage_pct.min(100)) * 9) / 100
}

fn rects_intersect(a: (usize, usize, usize, usize), b: (usize, usize, usize, usize)) -> bool {
    a.0 < b.0.saturating_add(b.2)
        && b.0 < a.0.saturating_add(a.2)
        && a.1 < b.1.saturating_add(b.3)
        && b.1 < a.1.saturating_add(a.3)
}

fn cursor_intersects_rect((x, y): (i32, i32), rect: (usize, usize, usize, usize)) -> bool {
    if x < 0 || y < 0 {
        return false;
    }
    let cursor_rect = (x as usize, y as usize, POINTER_WIDTH, POINTER_ROWS.len());
    rects_intersect(cursor_rect, rect)
}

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

const APP_ICONS: [AppIcon; DOCK_APPS] = [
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
    AppIcon {
        base: scale_icon_mask([0x00, 0x70, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x00]),
        detail: scale_icon_mask([0x00, 0x00, 0x00, 0x7e, 0x7e, 0x7e, 0x7e, 0x00]),
        base_argb: 0xffcf853a,
        detail_argb: 0xffffce72,
    },
    AppIcon {
        base: scale_icon_mask([0x7e, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7e]),
        detail: [0, 0, 0x0600, 0x1ff8, 0x0600, 0, 0x0060, 0x1ff8, 0x0060, 0, 0x0600, 0x1ff8, 0x0600, 0, 0, 0],
        base_argb: 0xff6bdac6,
        detail_argb: 0xff15273a,
    },
];

fn argb_rgb(color: u32) -> (u8, u8, u8) {
    (
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
    )
}

fn icon_for_title(title: &[u8]) -> usize {
    window_manager::dock_index_for_title(title)
}

fn draw_app_icon(x: usize, y: usize, icon: &AppIcon) {
    framebuffer::draw_bitmap(x, y, 16, &icon.base, argb_rgb(icon.base_argb));
    framebuffer::draw_bitmap(x, y, 16, &icon.detail, argb_rgb(icon.detail_argb));
}

fn draw_surface_bitmap_16(
    surface: &mut Surface,
    x: usize,
    y: usize,
    rows: &[u16; 16],
    color: (u8, u8, u8),
) {
    for (row_index, row) in rows.iter().copied().enumerate() {
        for column in 0..16 {
            if row & (1 << (15 - column)) != 0 {
                surface.fill_rect(Rect::new(x + column, y + row_index, 1, 1), color);
            }
        }
    }
}

fn draw_surface_app_icon(surface: &mut Surface, x: usize, y: usize, icon: &AppIcon) {
    draw_surface_bitmap_16(surface, x, y, &icon.base, argb_rgb(icon.base_argb));
    draw_surface_bitmap_16(surface, x, y, &icon.detail, argb_rgb(icon.detail_argb));
}

// Shutdown can run before the desktop starts. Avoid allocating a compositor then.
pub(super) fn existing_compositor() -> Option<&'static Mutex<Compositor>> {
    COMPOSITOR.get()?.as_ref()
}

pub(super) fn compositor() -> Option<&'static Mutex<Compositor>> {
    if !framebuffer::is_initialized() {
        return None;
    }
    let (width, height) = framebuffer::dimensions()?;
    let compositor = COMPOSITOR
        .call_once(|| Compositor::new(width, height).map(Mutex::new))
        .as_ref()?;
    compositor.lock().ensure_dimensions(width, height);
    Some(compositor)
}

pub(super) fn initialize() {
    let _ = compositor();
    framebuffer::configure_pointer(POINTER_WIDTH, &POINTER_ROWS, TEXT);
}

pub(super) fn render_desktop() {
    if !framebuffer::is_initialized() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    render_desktop_locked();
}

pub(super) fn queue_pending_gui_frame(gui: &mut GuiState, full_redraw: bool) {
    gui.pending_full_redraw |= full_redraw;
    gui.needs_frame.store(true, Ordering::Release);
}

/// Presents one coalesced GUI update from the scheduler's non-interrupt path.
pub fn flush_pending_gui_frame() {
    crate::framebuffer::service_intel();
    refresh_top_bar_if_due();

    let tick = crate::time::timer::ticks();
    let frame_slot = tick.saturating_mul(60) / crate::time::timer::TICKS_PER_SECOND;
    if LAST_GUI_FRAME_SLOT.load(Ordering::Acquire) == frame_slot
        || !state().try_lock().is_some_and(|gui| gui.needs_frame.load(Ordering::Acquire))
    {
        return;
    }

    // Every idle CPU can call this. Never spin with interrupts masked behind
    // a window copy, or consume a frame slot before we can actually draw it.
    let Some(_canvas) = CANVAS_LOCK.try_lock() else { return };
    let (old_cursor, full_redraw, cursor) = {
        let Some(mut gui) = state().try_lock() else { return };
        let slot = crate::timer::ticks().saturating_mul(60) / crate::timer::TICKS_PER_SECOND;
        if !gui.active || LAST_GUI_FRAME_SLOT.load(Ordering::Relaxed) == slot
            || !gui.needs_frame.swap(false, Ordering::AcqRel)
        {
            return;
        }
        LAST_GUI_FRAME_SLOT.store(slot, Ordering::Release);
        let full_redraw = core::mem::replace(&mut gui.pending_full_redraw, false);
        (gui.displayed_cursor, full_redraw, gui.cursor)
    };
    if full_redraw {
        render_desktop_locked();
    } else {
        render_mouse_update_locked(old_cursor, cursor);
    }
    // Input that arrived while this canvas was busy could not move the
    // hardware plane. Catch it up now, leaving window damage queued.
    if let Some(mut gui) = state().try_lock()
        && gui.active && gui.dragging.is_some() && gui.cursor != gui.displayed_cursor
        && framebuffer::try_move_pointer(gui.cursor)
    {
        gui.displayed_cursor = gui.cursor;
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
                && window.displayed().surface.is_none()
                && !window.displayed().texts.iter().any(|t| t.style != 0)
                && !window.displayed().rects[..window.displayed().rect_count].iter().any(|r| r.radius != 0)
                && damage.y >= 40
                && damage.bottom() <= window.height
                && compositor.can_partial_update(window.id, bounds, is_focused, window.frame_revision)
        });
        let Some((surface, needs_redraw)) =
            compositor.upsert_window(window.id, bounds, window.revision, is_focused, z_rank)
        else {
            continue;
        };
        if needs_redraw {
            if can_redraw_partially {
                let (_, damage) = partial_damage.expect("partial damage was checked");
                render_window_surface_region(window, surface, damage, is_focused);
            } else {
                render_window_surface(window, surface, is_focused);
            }
            draw_resize_grip(window, surface, is_focused);
            surface.round_frame(
                8,
                if is_focused {
                    WINDOW_BORDER_FOCUSED
                } else {
                    WINDOW_BORDER
                },
            );
            surface.mark_opaque_interior(8);
            if !can_redraw_partially && window.frame_revision != 0 {
                compositor.mark_damage(bounds);
            }
        }
    }
    compositor.finish_scene_update();
    dock::update(compositor, gui);
}

fn present_damage(compositor: &mut Compositor, batch: DamageBatch) {
    if batch.is_empty() {
        return;
    }
    let output_width = compositor.output().width();
    let output_height = compositor.output().height();
    let screen = Rect::new(0, 0, output_width, output_height);
    let full = batch.iter().any(|rect| rect == screen);
    if framebuffer::paint_scanout(output_width, output_height, full, |pixels, stride| {
        compositor.paint(batch, Some((pixels, stride)));
    }) {
        return;
    }
    compositor.paint(batch, None);
    let output_pixels = compositor.output().pixels();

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
    let launcher_bounds = launcher_menu_bounds();
    let launcher_menu = Rect::new(
        launcher_bounds.0,
        launcher_bounds.1,
        launcher_bounds.2,
        launcher_bounds.3,
    );
    let (switcher_menu, launcher_open, show_cpu_usage, open_count, title) = {
        let gui = state().lock();
        (
            window_manager::window_switcher_bounds(&gui, screen_width, screen_height)
                .map(|(x, y, width, height)| Rect::new(x, y, width, height)),
            gui.launcher_open,
            gui.show_cpu_usage,
            window_manager::open_window_count(&gui),
            focused_title(&gui),
        )
    };
    let mut redraw_top_bar = false;
    let mut redraw_launcher = false;
    let mut redraw_switcher = false;
    for rect in compositor_damage.iter() {
        redraw_top_bar |= rect.intersection(top_bar).is_some();
        redraw_launcher |= launcher_open && rect.intersection(launcher_menu).is_some();
        redraw_switcher |= switcher_menu.is_some_and(|bounds| rect.intersection(bounds).is_some());
    }
    if redraw_top_bar {
        draw_top_bar(
            screen_width,
            &title.0[..title.1],
            show_cpu_usage,
            open_count,
        );
    }
    if redraw_launcher {
        draw_launcher_menu();
    }
    if redraw_switcher {
        draw_window_switcher_menu(screen_width, screen_height);
    }
    draw_volume_menu(screen_width, false, Some(&compositor_damage));
}

fn render_desktop_locked() {
    if !framebuffer::is_initialized() {
        return;
    }

    let (screen_width, screen_height) = framebuffer::dimensions().unwrap_or((1280, 800));
    if super::lockscreen::is_visible() {
        let cursor = state().lock().cursor;
        render_lock_screen_full(cursor);
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let gui = state().lock();
    let (title, title_length) = focused_title(&gui);
    let cursor = gui.cursor;
    let show_cpu_usage = gui.show_cpu_usage;
    let open_count = window_manager::open_window_count(&gui);
    compositor.set_wallpaper_preset(gui.wallpaper_preset);
    refresh_compositor_layers(&mut compositor, &gui);
    drop(gui);

    compositor.mark_full_damage();
    let batch = compositor.take_damage();

    framebuffer::begin_frame();
    present_damage(&mut compositor, batch);
    draw_top_bar(
        screen_width,
        &title[..title_length],
        show_cpu_usage,
        open_count,
    );
    draw_launcher_menu();
    draw_window_switcher_menu(screen_width, screen_height);
    draw_volume_menu(screen_width, false, None);
    present_cursor(cursor);
    framebuffer::end_frame();
}

fn draw_launcher_menu() {
    let (mouse_inverse, show_cpu_usage, wallpaper_preset) = {
        let gui = state().lock();
        if !gui.launcher_open {
            return;
        }
        (gui.mouse_inverse, gui.show_cpu_usage, gui.wallpaper_preset)
    };
    let bounds = launcher_menu_bounds();
    framebuffer::draw_rect(bounds.0, bounds.1, bounds.2, bounds.3, WINDOW_BORDER);
    framebuffer::draw_rect(
        bounds.0 + 1,
        bounds.1 + 1,
        bounds.2.saturating_sub(2),
        bounds.3.saturating_sub(2),
        PANEL,
    );
    framebuffer::draw_rect(bounds.0, bounds.1, bounds.2, 2, ACCENT);
    for row in 1..7 {
        framebuffer::draw_rect(
            bounds.0 + 10,
            bounds.1 + row * LAUNCHER_MENU_ROW_HEIGHT,
            bounds.2.saturating_sub(20),
            1,
            WINDOW_BORDER,
        );
    }
    let mut wallpaper_label = [0u8; 32];
    let prefix = b"Wallpaper: ";
    wallpaper_label[..prefix.len()].copy_from_slice(prefix);
    let preset_label = wallpaper_preset.label();
    let label_len = prefix.len() + preset_label.len();
    wallpaper_label[prefix.len()..label_len].copy_from_slice(preset_label);
    let protected = super::lockscreen::has_password();
    let password_action: &[u8] = if protected { b"Remove Password" } else { b"Set Password" };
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
        (
            3,
            if show_cpu_usage {
                b"CPU cores: ON".as_slice()
            } else {
                b"CPU cores: OFF".as_slice()
            },
            2,
            if show_cpu_usage { ACCENT } else { MUTED },
        ),
        (4, &wallpaper_label[..label_len], 1, ACCENT),
        (5, b"Lock Screen".as_slice(), 1, if protected { TEXT } else { MUTED }),
        (6, password_action, 3, TEXT),
        (7, b"Settings".as_slice(), 5, TEXT),
    ] {
        let y = bounds.1 + row * LAUNCHER_MENU_ROW_HEIGHT + 6;
        draw_app_icon(bounds.0 + 10, y, &APP_ICONS[icon]);
        let label_text = fit_text(
            FontId::Regular,
            MENU_ITEM_FONT_SIZE,
            bytes_to_str(label),
            bounds.2.saturating_sub(60),
        );
        let (_, label_height) = measure_text_ttf(FontId::Regular, MENU_ITEM_FONT_SIZE, label_text);
        let text_y = bounds.1
            + row * LAUNCHER_MENU_ROW_HEIGHT
            + LAUNCHER_MENU_ROW_HEIGHT.saturating_sub(label_height) / 2;
        draw_framebuffer_text(
            bounds.0 + 34,
            text_y,
            FontId::Regular,
            MENU_ITEM_FONT_SIZE,
            label_text,
            color,
            PANEL,
        );
        if row == 3 {
            let pill_x = bounds.0 + bounds.2.saturating_sub(22);
            let pill_y = y + 5;
            framebuffer::draw_rect(
                pill_x,
                pill_y,
                10,
                6,
                if show_cpu_usage {
                    ACCENT
                } else {
                    WINDOW_BORDER
                },
            );
        } else if row == 4 {
            let swatch = wallpaper_preset.swatch();
            framebuffer::draw_rect(bounds.0 + bounds.2.saturating_sub(22), y + 5, 10, 6, swatch);
        }
    }
}

fn draw_window_switcher_menu(screen_width: usize, screen_height: usize) {
    let gui = state().lock();
    let Some(switcher) = gui.switcher else {
        return;
    };
    let Some(bounds) = window_manager::window_switcher_bounds(&gui, screen_width, screen_height)
    else {
        return;
    };
    let (items, count) = window_manager::collect_switcher_items(&gui, switcher);

    framebuffer::draw_rect(
        bounds.0,
        bounds.1,
        bounds.2,
        bounds.3,
        WINDOW_BORDER_FOCUSED,
    );
    framebuffer::draw_rect(
        bounds.0 + 1,
        bounds.1 + 1,
        bounds.2.saturating_sub(2),
        bounds.3.saturating_sub(2),
        PANEL,
    );
    framebuffer::draw_rect(bounds.0, bounds.1, bounds.2, 2, ACCENT);

    for row in 0..count {
        let Some(item) = items[row] else {
            continue;
        };
        let row_y = bounds.1 + SWITCHER_PADDING_TOP + row * SWITCHER_ROW_HEIGHT;
        if row > 0 {
            framebuffer::draw_rect(
                bounds.0 + 8,
                row_y,
                bounds.2.saturating_sub(16),
                1,
                WINDOW_BORDER,
            );
        }
        match item {
            SwitcherItem::Window(id) => {
                let Some(window) = gui.windows.iter().find(|window| window.id == id) else {
                    continue;
                };
                let is_focused = gui.focused == Some(id);
                if is_focused {
                    framebuffer::draw_rect(
                        bounds.0 + 1,
                        row_y + 1,
                        bounds.2.saturating_sub(2),
                        SWITCHER_ROW_HEIGHT.saturating_sub(2),
                        WINDOW_HEADER_FOCUSED,
                    );
                    framebuffer::draw_rect(
                        bounds.0 + 1,
                        row_y + 4,
                        2,
                        SWITCHER_ROW_HEIGHT.saturating_sub(8),
                        ACCENT,
                    );
                }
                let icon_idx = icon_for_title(&window.title[..window.title_length]);
                draw_app_icon(bounds.0 + 10, row_y + 6, &APP_ICONS[icon_idx]);

                // Count duplicates sharing the same title so users can tell two Shell windows apart.
                let mut dup_total = 0usize;
                let mut dup_rank = 0usize;
                for prev_row in 0..count {
                    if let Some(SwitcherItem::Window(other_id)) = items[prev_row]
                        && let Some(other) = gui.windows.iter().find(|w| w.id == other_id)
                        && other.title[..other.title_length] == window.title[..window.title_length]
                    {
                        dup_total += 1;
                        if prev_row <= row {
                            dup_rank += 1;
                        }
                    }
                }

                let mut label = [0u8; 36];
                let title_len = window.title_length.min(label.len().saturating_sub(3));
                label[..title_len].copy_from_slice(&window.title[..title_len]);
                let mut label_len = title_len;
                if dup_total > 1 && label_len + 3 <= label.len() && dup_rank <= 9 {
                    label[label_len] = b' ';
                    label[label_len + 1] = b'#';
                    label[label_len + 2] = b'0' + dup_rank as u8;
                    label_len += 3;
                }
                let text_color = if window.minimized { MUTED } else { TEXT };
                let label_text = fit_text(
                    FontId::Regular,
                    MENU_ITEM_FONT_SIZE,
                    bytes_to_str(&label[..label_len]),
                    bounds.2.saturating_sub(56),
                );
                let (_, label_height) =
                    measure_text_ttf(FontId::Regular, MENU_ITEM_FONT_SIZE, label_text);
                let text_y = row_y + SWITCHER_ROW_HEIGHT.saturating_sub(label_height) / 2;
                draw_framebuffer_text(
                    bounds.0 + 34,
                    text_y,
                    FontId::Regular,
                    MENU_ITEM_FONT_SIZE,
                    label_text,
                    text_color,
                    if is_focused {
                        WINDOW_HEADER_FOCUSED
                    } else {
                        PANEL
                    },
                );

                if window.minimized {
                    framebuffer::draw_rect(
                        bounds.0 + bounds.2.saturating_sub(18),
                        row_y + 14,
                        6,
                        2,
                        MUTED,
                    );
                } else if is_focused {
                    framebuffer::draw_rect(
                        bounds.0 + bounds.2.saturating_sub(16),
                        row_y + 11,
                        5,
                        5,
                        ACCENT,
                    );
                }
            }
            SwitcherItem::Launch(dock_index) => {
                let label: &[u8] = match dock_index {
                    0 => b"+ New Terminal",
                    1 => b"+ New Edit",
                    2 => b"+ New Info",
                    3 => b"+ New Calc",
                    _ => b"+ New Files",
                };
                let label_text = fit_text(
                    FontId::Regular,
                    MENU_ITEM_FONT_SIZE,
                    bytes_to_str(label),
                    bounds.2.saturating_sub(28),
                );
                let (_, label_height) =
                    measure_text_ttf(FontId::Regular, MENU_ITEM_FONT_SIZE, label_text);
                let text_y = row_y + SWITCHER_ROW_HEIGHT.saturating_sub(label_height) / 2;
                draw_framebuffer_text(
                    bounds.0 + 14,
                    text_y,
                    FontId::Regular,
                    MENU_ITEM_FONT_SIZE,
                    label_text,
                    ACCENT,
                    PANEL,
                );
            }
        }
    }
}

fn render_window_surface(window: &Window, surface: &mut Surface, focused: bool) {
    let border_color = if focused {
        WINDOW_BORDER_FOCUSED
    } else {
        WINDOW_BORDER
    };
    let header_color = if focused {
        WINDOW_HEADER_FOCUSED
    } else {
        WINDOW_HEADER
    };
    let title_color = if focused { TEXT } else { MUTED };
    // Stretch the last background while waiting for the app's next complete layout.
    let drawing = window.displayed();
    surface.fill_rect(Rect::new(0, 0, window.width, window.height),
                      drawing.background.unwrap_or(WINDOW_BODY));
    surface.fill_rect(
        Rect::new(
            0,
            0,
            window.width,
            WINDOW_TITLE_BAR_HEIGHT.min(window.height),
        ),
        header_color,
    );
    surface.fill_rect(Rect::new(0, 0, window.width, 1), border_color);
    if window.height >= WINDOW_TITLE_BAR_HEIGHT {
        surface.fill_rect(
            Rect::new(0, WINDOW_TITLE_BAR_HEIGHT - 1, window.width, 1),
            if focused {
                WINDOW_HEADER_HIGHLIGHT
            } else {
                WINDOW_BORDER
            },
        );
    }
    surface.fill_rect(Rect::new(0, 0, 1, window.height), border_color);
    if window.width > 1 {
        surface.fill_rect(
            Rect::new(window.width - 1, 0, 1, window.height),
            border_color,
        );
    }
    if window.height > 1 {
        surface.fill_rect(
            Rect::new(0, window.height - 1, window.width, 1),
            border_color,
        );
    }

    let icon_idx = icon_for_title(&window.title[..window.title_length]);
    draw_surface_app_icon(surface, 12, 12, &APP_ICONS[icon_idx]);
    let max_title_right = window_control_bounds(window.width, 0)
        .map_or(window.width.saturating_sub(12), |(x, _, _, _)| {
            x.saturating_sub(8)
        });
    let title_font = if focused {
        FontId::SemiBold
    } else {
        FontId::Regular
    };
    let title_text = bytes_to_str(&window.title[..window.title_length]);
    let title_text = fit_text(
        title_font,
        WINDOW_TITLE_FONT_SIZE,
        title_text,
        max_title_right.saturating_sub(34),
    );
    let (_, title_height) = measure_text_ttf(title_font, WINDOW_TITLE_FONT_SIZE, title_text);
    let title_y = WINDOW_TITLE_BAR_HEIGHT.saturating_sub(title_height) / 2;
    draw_text_ttf(
        surface,
        34,
        title_y,
        title_font,
        WINDOW_TITLE_FONT_SIZE,
        title_color,
        title_text,
    );

    for index in 0..3 {
        let Some((x, y, width, height)) = window_control_bounds(window.width, index) else {
            continue;
        };
        let bg = match (index, focused) {
            (2, true) => CLOSE_BG_FOCUSED,
            (2, false) => CLOSE_BG_UNFOCUSED,
            (_, true) => CONTROL_BG_FOCUSED,
            _ => CONTROL_BG_UNFOCUSED,
        };
        surface.rounded(Rect::new(x, y, width, height), 6, bg);
        let p = |a, b| (x + a, y + b);
        let outline = |s: &mut Surface, a, b, size| {
            s.rounded(Rect::new(x + a, y + b, size, size), 2, title_color);
            s.rounded(Rect::new(x + a + 1, y + b + 1, size - 2, size - 2), 1, bg);
        };
        match index {
            0 => surface.stroke(p(5, 10), p(13, 10), 6, title_color),
            1 if window.maximized => {
                outline(surface, 7, 4, 7);
                outline(surface, 4, 7, 7);
            }
            1 => outline(surface, 5, 5, 8),
            _ => {
                surface.stroke(p(5, 5), p(13, 13), 6, title_color);
                surface.stroke(p(5, 13), p(13, 5), 6, title_color);
            }
        }
    }
    if window.terminal {
        draw_terminal_surface(window, surface, None);
    } else {
        if let Some(pixels) = &drawing.surface {
            let client = window_content_rect(window);
            let clip = Rect::new(1, WINDOW_TITLE_BAR_HEIGHT, client.width, client.height);
            pixels.composite_into(surface.pixels_mut(), window.width * 4, clip.x, clip.y, clip);
        }
        for rect in drawing.rects[..drawing.rect_count].iter() {
            surface.rounded(
                Rect::new(rect.x, rect.y, rect.width, rect.height),
                rect.radius as usize,
                rect.color,
            );
        }
        for text in drawing.texts.iter() {
            let bytes = &text.bytes[..text.length];
            let (font, size) = match text.style {
                1 => (FontId::Regular, 13),
                2 => (FontId::SemiBold, 15),
                3 => (FontId::Bold, 26),
                4 => (FontId::Mono, 14),
                5 | 6 => {
                    super::symbols::draw(surface, text.x, text.y, bytes[0], text.style == 6, text.color);
                    continue;
                }
                _ => {
                    surface.draw_text(text.x, text.y, bytes, text.color);
                    continue;
                }
            };
            if let Ok(label) = core::str::from_utf8(bytes) {
                draw_text_ttf(surface, text.x, text.y, font, size, text.color, label);
            }
        }
    }
}

fn draw_resize_grip(window: &Window, surface: &mut Surface, focused: bool) {
    if window.width >= RESIZE_GRIP_SIZE && window.height >= RESIZE_GRIP_SIZE {
        let grip_color = if focused { ACCENT_DIM } else { MUTED };
        let grip_x = window.width - RESIZE_GRIP_SIZE;
        let grip_y = window.height - RESIZE_GRIP_SIZE;
        surface.fill_rect(Rect::new(grip_x + 4, grip_y + 8, 4, 1), grip_color);
        surface.fill_rect(Rect::new(grip_x + 7, grip_y + 5, 1, 4), grip_color);
        surface.fill_rect(Rect::new(grip_x + 10, grip_y + 2, 1, 7), grip_color);
    }
}

fn render_window_surface_region(
    window: &Window,
    surface: &mut Surface,
    damage: Rect,
    focused: bool,
) {
    let Some(region) = damage.intersection(Rect::new(
        0,
        WINDOW_TITLE_BAR_HEIGHT,
        window.width,
        window.height - WINDOW_TITLE_BAR_HEIGHT,
    )) else {
        return;
    };
    let border_color = if focused {
        WINDOW_BORDER_FOCUSED
    } else {
        WINDOW_BORDER
    };
    let drawing = window.displayed();
    surface.fill_rect(region, drawing.background.unwrap_or(WINDOW_BODY));

    for border in [
        Rect::new(
            0,
            WINDOW_TITLE_BAR_HEIGHT,
            1,
            window.height - WINDOW_TITLE_BAR_HEIGHT,
        ),
        Rect::new(
            window.width.saturating_sub(1),
            WINDOW_TITLE_BAR_HEIGHT,
            1,
            window.height - WINDOW_TITLE_BAR_HEIGHT,
        ),
        Rect::new(0, window.height.saturating_sub(1), window.width, 1),
    ] {
        if let Some(border) = border.intersection(region) {
            surface.fill_rect(border, border_color);
        }
    }

    for rect in drawing.rects[..drawing.rect_count].iter() {
        let rect_bounds = Rect::new(rect.x, rect.y, rect.width, rect.height);
        if let Some(clipped) = rect_bounds.intersection(region) {
            surface.fill_rect(clipped, rect.color);
        }
    }
    for text in drawing.texts.iter() {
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
    if !framebuffer::is_initialized() || super::lockscreen::is_visible() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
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
    let cursor = gui.active.then_some(gui.displayed_cursor);
    drop(gui);
    present_window_damage(&mut compositor, cursor);
}

/// Redraw one window-local region through the same surface/composition path.
/// This is used for widget drawing so an unrelated part of the desktop is not
/// recomposed or copied to the physical framebuffer.
pub(super) fn render_window_area(owner: u64, id: u32, local_damage: Rect) {
    if !framebuffer::is_initialized() || local_damage.is_empty() || super::lockscreen::is_visible()
    {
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
    let cursor = gui.active.then_some(gui.displayed_cursor);
    refresh_compositor_layers_with_damage(&mut compositor, &gui, Some((id, local_damage)));
    compositor.mark_damage(damage);
    drop(gui);
    present_window_damage(&mut compositor, cursor);
}

fn present_window_damage(compositor: &mut Compositor, cursor: Option<(i32, i32)>) {
    let batch = compositor.take_damage();
    framebuffer::begin_frame();
    present_damage(compositor, batch);
    restore_system_overlays(batch);
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS + 1];
    let mut count = batch.copy_rects(&mut rects);
    if let Some(cursor) = cursor && !framebuffer::move_pointer(cursor) {
        draw_cursor_locked(cursor);
        append_cursor_damage(&mut rects, &mut count, cursor);
    }
    framebuffer::end_frame_with_rects(&rects[..count]);
}

pub(super) fn render_mouse_update_locked(old: (i32, i32), new: (i32, i32)) {
    if !framebuffer::is_initialized() {
        return;
    }
    if super::lockscreen::is_visible() {
        render_lock_screen_update(old, new);
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let mut gui = state().lock();
    refresh_compositor_layers(&mut compositor, &gui);
    let width = compositor.wallpaper().width();
    let cpu = gui.show_cpu_usage;
    gui.volume.mark_damage(&mut compositor, width, false, cpu);
    drop(gui);
    // Dragging a window can also queue a mouse update. Keep its scene
    // damage, but let cursor-only motion skip all desktop pixel copies.
    let software_cursor = !framebuffer::move_pointer(new);
    state().lock().displayed_cursor = new;
    if software_cursor {
        mark_cursor_damage(&mut compositor, old);
        mark_cursor_damage(&mut compositor, new);
    }

    let batch = compositor.take_damage();
    if batch.is_empty() {
        return;
    }
    framebuffer::begin_frame();
    present_damage(&mut compositor, batch);
    restore_system_overlays(batch);
    if software_cursor {
        draw_cursor_locked(new);
    }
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

fn panel_icon(x: usize, y: usize, w: usize, h: usize, draw: impl FnOnce(&mut Surface)) {
    if let Some(mut s) = Surface::new(w, h) {
        s.fill_rect(Rect::new(0, 0, w, h), PANEL);
        draw(&mut s);
        framebuffer::flush_opaque_rect(x, y, 0, 0, w, h, w, h, s.pixels());
    }
}

fn draw_top_bar_chrome_slice(x: usize, width: usize) {
    if width == 0 {
        return;
    }
    framebuffer::draw_rect(x, 0, width, STATUS_BAR_HEIGHT, PANEL);
    framebuffer::draw_rect(x, STATUS_BAR_HEIGHT - 1, width, 1, WINDOW_BORDER);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Indicators {
    battery: u64,
    network: Option<LinkKind>,
}

static LAST_LOCK_INDICATORS: Mutex<Option<Indicators>> = Mutex::new(None);

impl Indicators {
    fn read() -> Self {
        Self { battery: battery::status(), network: crate::net::routed_link() }
    }

    fn lock_rect(self, width: usize) -> Rect {
        volume::lock_pill(width, self.battery)
    }
}

fn draw_speaker(s: &mut Surface, x: usize, y: usize, level: u8) {
    let color = if level == 0 { MUTED } else { TEXT };
    s.rounded(Rect::new(x, y + 6, 6, 8), 2, color);
    for i in 0..6 {
        s.fill_rect(Rect::new(x + 4 + i, y + 6 - i, 1, 8 + 2 * i), color);
    }
    if level == 0 {
        for (a, b) in [(7, 13), (13, 7)] {
            s.stroke((x + 13, y + a), (x + 19, y + b), 8, (255, 124, 122));
        }
        return;
    }
    for (threshold, left, height, bend) in [(1, 12, 2, 1), (34, 15, 5, 2), (67, 18, 8, 3)] {
        if level >= threshold {
            let top = (x + left + bend, y + 10 - height / 3);
            let bottom = (x + left + bend, y + 10 + height / 3);
            s.stroke((x + left, y + 10 - height), top, 7, ACCENT);
            s.stroke(top, bottom, 7, ACCENT);
            s.stroke(bottom, (x + left, y + 10 + height), 7, ACCENT);
        }
    }
}

fn draw_volume_menu(width: usize, locked: bool, damage: Option<&DamageBatch>) {
    let gui = state().lock();
    let Some(rect) = gui.volume.bounds(width, locked, gui.show_cpu_usage) else { return };
    drop(gui);
    if damage.is_some_and(|batch| !batch.iter().any(|r| r.intersection(rect).is_some())) {
        return;
    }
    let level = crate::devices::audio::volume();
    panel_icon(rect.x, rect.y, rect.width, rect.height, |s| {
        s.fill_rect(Rect::new(0, 0, rect.width, rect.height), ACCENT_DIM);
        s.fill_rect(Rect::new(1, 1, rect.width - 2, rect.height - 2), PANEL);
        draw_speaker(s, 12, 14, level);
        let left = volume::TRACK_LEFT;
        let fill = (usize::from(level) * volume::TRACK_WIDTH + 50) / 100;
        s.rounded(Rect::new(left, 21, volume::TRACK_WIDTH, 6), 3, MUTED);
        if fill > 0 {
            s.rounded(Rect::new(left, 21, fill, 6), 3, ACCENT);
        }
        s.rounded(Rect::new(left + fill - 7, 17, 14, 14), 7, TEXT);
        let label = alloc::format!("{level}%");
        let (w, h) = measure_text_ttf(FontId::Mono, MENU_ITEM_FONT_SIZE, &label);
        draw_text_ttf(s, rect.width - 12 - w, (rect.height - h) / 2,
            FontId::Mono, MENU_ITEM_FONT_SIZE, TEXT, &label);
    });
}

fn draw_network(s: &mut Surface, x: usize, network: Option<LinkKind>) {
    let y = (STATUS_BAR_HEIGHT - 20) / 2;
    match network {
        None => {
            // Slashed globe. Cut a gap around the slash so it also reads in grayscale.
            s.rounded(Rect::new(x + 1, y + 1, 18, 18), 9, MUTED);
            s.rounded(Rect::new(x + 3, y + 3, 14, 14), 7, PANEL);
            s.rounded(Rect::new(x + 6, y + 2, 8, 16), 4, MUTED);
            s.rounded(Rect::new(x + 7, y + 3, 6, 14), 3, PANEL);
            s.fill_rect(Rect::new(x + 2, y + 9, 16, 2), MUTED);
            for (weight, ink) in [(16, PANEL), (8, (255, 124, 122))] {
                s.stroke((x + 2, y + 2), (x + 18, y + 18), weight, ink);
            }
        }
        Some(LinkKind::Ethernet) => {
            // Display connected to a network bus.
            s.rounded(Rect::new(x + 1, y + 1, 18, 12), 3, TEXT);
            s.rounded(Rect::new(x + 3, y + 3, 14, 8), 1, PANEL);
            s.fill_rect(Rect::new(x + 9, y + 13, 2, 4), TEXT);
            s.rounded(Rect::new(x + 2, y + 16, 16, 2), 1, TEXT);
            s.rounded(Rect::new(x + 7, y + 14, 6, 6), 2, PANEL);
            s.rounded(Rect::new(x + 8, y + 15, 4, 4), 1, ACCENT);
        }
        Some(LinkKind::Wifi) => {
            for arc in [
                &[(1, 7), (4, 5), (7, 4), (13, 4), (16, 5), (19, 7)][..],
                &[(4, 10), (7, 8), (13, 8), (16, 10)],
                &[(7, 13), (9, 12), (11, 12), (13, 13)],
            ] {
                for pair in arc.windows(2) {
                    let [(a, b), (c, d)] = [pair[0], pair[1]];
                    s.stroke((x + a, y + b), (x + c, y + d), 8, TEXT);
                }
            }
            s.rounded(Rect::new(x + 8, y + 15, 4, 4), 2, ACCENT);
        }
    }
}

fn draw_indicators(x: usize, y: usize, status: Indicators, wallpaper: Option<&Surface>) {
    let area_width = indicator_width(wallpaper.is_some(), status.battery);
    let Some(mut s) = Surface::new(area_width, STATUS_BAR_HEIGHT) else {
        return;
    };
    let bounds = Rect::new(0, 0, area_width, STATUS_BAR_HEIGHT);
    if let Some(wallpaper) = wallpaper {
        super::lockscreen::copy_wallpaper_rect_into(wallpaper, x, y, &mut s);
        s.rounded(bounds, STATUS_BAR_HEIGHT / 2, PANEL);
    } else {
        s.fill_rect(bounds, PANEL);
    }
    draw_speaker(&mut s, if wallpaper.is_some() { 11 } else { 5 }, 6, crate::devices::audio::volume());
    let inset = volume::BUTTON_WIDTH + if wallpaper.is_some() { 12 } else { 2 };
    draw_network(&mut s, inset, status.network);
    if status.battery & battery::PRESENT != 0 {
        draw_battery(&mut s, inset + 28, status.battery);
    }
    // Leave the desktop panel's bottom border intact.
    let rows = s.height() - usize::from(wallpaper.is_none());
    framebuffer::flush_opaque_rect(x, y, 0, 0, s.width(), rows, s.width(), s.height(), s.pixels());
}

fn draw_battery(s: &mut Surface, left: usize, status: u64) {
    let percent = (status >> 8) as u8;
    let charging = status & battery::CHARGING != 0;
    let low = percent <= 15 || status & battery::CRITICAL != 0;
    let color = if charging { ACCENT } else if low { (255, 124, 122) } else { TEXT };
    let label = if percent == battery::UNKNOWN {
        alloc::string::String::from("?")
    } else {
        alloc::format!("{percent}%")
    };
    let (_, height) = measure_text_ttf(FontId::Mono, TOP_BAR_CLOCK_FONT_SIZE, &label);
    let top = (STATUS_BAR_HEIGHT - 12) / 2;
    s.rounded(Rect::new(left, top, 21, 12), 4, MUTED);
    s.rounded(Rect::new(left + 1, top + 1, 19, 10), 3, PANEL);
    s.rounded(Rect::new(left + 22, top + 4, 2, 4), 1, MUTED);
    if percent != battery::UNKNOWN {
        let fill = (usize::from(percent) * 17 + 50) / 100;
        s.rounded(Rect::new(left + 2, top + 2, fill, 8), 2, color);
    }
    if charging {
        let points = [(12, 1), (8, 6), (13, 6), (9, 11)].map(|(x, y)| (left + x, top + y));
        for (weight, ink) in [(3, PANEL), (1, TEXT)] {
            for pair in points.windows(2) {
                s.stroke(pair[0], pair[1], weight, ink);
            }
        }
    }
    draw_text_ttf(s, left + 30, STATUS_BAR_HEIGHT.saturating_sub(height) / 2,
        FontId::Mono, TOP_BAR_CLOCK_FONT_SIZE, color, &label);
}

fn draw_top_bar_clock_section(
    screen_width: usize,
    show_cpu_usage: bool,
    ticks: u64,
) -> (usize, usize, usize, usize) {
    let rect = top_bar_clock_rect(screen_width, show_cpu_usage);
    draw_top_bar_chrome_slice(rect.0, rect.2);
    draw_indicators(rect.0 + TOP_BAR_CLOCK_WIDTH, 0, Indicators::read(), None);
    let mut clock = [0; 8];
    format_clock(&mut clock, ticks);
    let clock_text = bytes_to_str(&clock);
    let (_, clock_height) = measure_text_ttf(FontId::Mono, TOP_BAR_CLOCK_FONT_SIZE, clock_text);
    let clock_y = STATUS_BAR_HEIGHT.saturating_sub(clock_height) / 2;
    draw_framebuffer_text(
        rect.0 + 4,
        clock_y,
        FontId::Mono,
        TOP_BAR_CLOCK_FONT_SIZE,
        clock_text,
        TEXT,
        PANEL,
    );
    rect
}

fn draw_top_bar_cpu_section(
    screen_width: usize,
    snapshot: CpuUsageSnapshot,
) -> (usize, usize, usize, usize) {
    let rect = top_bar_cpu_rect(screen_width);
    draw_top_bar_chrome_slice(rect.0, rect.2);
    *LAST_CPU_USAGE.lock() = Some(snapshot);
    let cores = snapshot.usage_pct.iter().flatten().count();
    let slot = cpu_slot_width(screen_width, cores);
    let labeled = slot == TOP_BAR_CPU_SLOT_WIDTH;
    let bar_width = (slot - 1).min(8);
    let mut x = rect.0 + 4;
    for (core, reading) in snapshot.usage_pct.into_iter().enumerate() {
        let Some(pct) = reading else { continue };
        let bar_x = x + if labeled { 12 } else { 0 };
        let bar_y = (STATUS_BAR_HEIGHT - 14) / 2;
        framebuffer::draw_rect(bar_x, bar_y, bar_width, 14, CARD);
        let load_height = cpu_bar_height(pct);
        let bar_color = if pct <= 5 {
            MUTED
        } else if pct >= 50 {
            ACCENT
        } else {
            ACCENT_DIM
        };
        let inset = usize::from(bar_width >= 4);
        framebuffer::draw_rect(
            bar_x + inset,
            bar_y + 13 - load_height,
            bar_width - 2 * inset,
            load_height,
            bar_color,
        );
        let label_x = x;
        x += slot;
        if !labeled || core >= 10 {
            continue;
        }
        let digit = [b'0' + core as u8];
        let digit_text = bytes_to_str(&digit);
        let (_, digit_height) = measure_text_ttf(FontId::Mono, TOP_BAR_CPU_FONT_SIZE, digit_text);
        let digit_y = STATUS_BAR_HEIGHT.saturating_sub(digit_height) / 2;
        draw_framebuffer_text(
            label_x,
            digit_y,
            FontId::Mono,
            TOP_BAR_CPU_FONT_SIZE,
            digit_text,
            MUTED,
            PANEL,
        );
    }
    rect
}

fn draw_top_bar(screen_width: usize, active_title: &[u8], show_cpu_usage: bool, open_count: usize) {
    draw_top_bar_chrome_slice(0, screen_width);
    panel_icon(11, 6, 20, 20, |s| {
        // Leaf silhouette and stem.
        s.rounded(Rect::new(3, 2, 15, 15), 7, ACCENT);
        s.rounded(Rect::new(11, 2, 7, 7), 1, ACCENT);
        s.stroke((2, 18), (12, 8), 7, PANEL);
        s.stroke((2, 18), (7, 13), 5, ACCENT);
    });
    let (_, brand_height) = measure_text_ttf(FontId::SemiBold, TOP_BAR_BRAND_FONT_SIZE, "LeafOS");
    let brand_y = STATUS_BAR_HEIGHT.saturating_sub(brand_height) / 2;
    draw_framebuffer_text(
        38,
        brand_y,
        FontId::SemiBold,
        TOP_BAR_BRAND_FONT_SIZE,
        "LeafOS",
        TEXT,
        PANEL,
    );
    framebuffer::draw_rect(LAUNCHER_TRIGGER_WIDTH, 7, 1, 18, WINDOW_BORDER);

    let trigger = top_bar_switcher_trigger_bounds(screen_width, show_cpu_usage);
    let title_x = trigger.0 + 11;
    let chevron_space = if open_count > 0 { 16 } else { 0 };
    let max_title_width = trigger
        .0
        .saturating_add(trigger.2)
        .saturating_sub(title_x + chevron_space);
    let title_text = fit_text(
        FontId::Regular,
        TOP_BAR_TITLE_FONT_SIZE,
        bytes_to_str(active_title),
        max_title_width,
    );
    let (title_width, title_height) =
        measure_text_ttf(FontId::Regular, TOP_BAR_TITLE_FONT_SIZE, title_text);
    let title_y = STATUS_BAR_HEIGHT.saturating_sub(title_height) / 2;
    draw_framebuffer_text(
        title_x,
        title_y,
        FontId::Regular,
        TOP_BAR_TITLE_FONT_SIZE,
        title_text,
        if open_count > 0 { TEXT } else { MUTED },
        PANEL,
    );
    if open_count > 0 {
        let chevron_x = title_x + title_width + 4;
        if chevron_x + 8 < trigger.0.saturating_add(trigger.2) {
            draw_top_bar_chevron(chevron_x, 12, MUTED);
        }
    }

    draw_top_bar_clock_section(screen_width, show_cpu_usage, crate::timer::ticks());
    if show_cpu_usage {
        draw_top_bar_cpu_section(screen_width, CpuUsageSnapshot::read());
    }
}

fn draw_top_bar_chevron(x: usize, y: usize, color: (u8, u8, u8)) {
    panel_icon(x, y, 9, 8, |s| {
        s.stroke((1, 2), (4, 5), 6, color);
        s.stroke((4, 5), (7, 2), 6, color);
    });
}

pub(super) fn format_clock_seconds(output: &mut [u8; 8], total_seconds: u64) {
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

pub(super) fn format_clock(output: &mut [u8; 8], _ticks: u64) {
    let (tv_sec, _) = crate::time::rtc::clock_realtime();
    let secs_today = tv_sec.rem_euclid(86_400) as u64;
    format_clock_seconds(output, secs_today);
}

pub fn refresh_top_bar_if_due() {
    if !framebuffer::is_initialized() {
        return;
    }
    let ticks = crate::timer::ticks();
    let slot = ticks * CPU_REFRESH_HZ / crate::timer::TICKS_PER_SECOND;
    let battery_changes = battery::poll();
    let previous = LAST_TOP_BAR_SLOT.swap(slot, Ordering::AcqRel);
    if previous == slot && battery_changes == 0 {
        return;
    }
    let clock_due = previous / CPU_REFRESH_HZ != slot / CPU_REFRESH_HZ || battery_changes != 0;

    if !is_active() {
        return;
    }

    if battery_changes & battery::PRESENT != 0 {
        render_desktop();
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    let (active, cursor, show_cpu_usage) = {
        let gui = state().lock();
        (gui.active, gui.displayed_cursor, gui.show_cpu_usage)
    };
    if !active {
        return;
    }
    if super::lockscreen::is_visible() {
        if clock_due {
            render_lock_screen_update(cursor, cursor);
        }
        return;
    }
    let (screen_width, _) = framebuffer::dimensions().unwrap_or((1280, 800));
    let cpu_update = show_cpu_usage
        .then(CpuUsageSnapshot::read)
        .filter(|snapshot| LAST_CPU_USAGE.lock().as_ref() != Some(snapshot));
    if !clock_due && cpu_update.is_none() {
        return;
    }

    framebuffer::begin_frame();
    let mut rects = [(0usize, 0usize, 0usize, 0usize); 3];
    let mut count = 0;

    let mut cursor_dirty = false;
    if clock_due {
        let clock_rect = draw_top_bar_clock_section(screen_width, show_cpu_usage, ticks);
        rects[count] = clock_rect;
        count += 1;
        cursor_dirty = cursor_intersects_rect(cursor, clock_rect);
    }

    if let Some(snapshot) = cpu_update {
        let cpu_rect = draw_top_bar_cpu_section(screen_width, snapshot);
        rects[count] = cpu_rect;
        count += 1;
        cursor_dirty |= cursor_intersects_rect(cursor, cpu_rect);
    }

    if cursor_dirty && !framebuffer::move_pointer(cursor) {
        draw_cursor_locked(cursor);
        append_cursor_damage(&mut rects, &mut count, cursor);
    }
    framebuffer::end_frame_with_rects(&rects[..count]);
}

pub(super) fn remove_cursor() {
    let _canvas = CANVAS_LOCK.lock();
    let old = state().lock().displayed_cursor;
    render_mouse_update_locked(old, (-1, -1));
}

// Only a full repaint or a frame restoring the previous cursor rectangle
// may move the pointer. Partial repaints reuse the displayed position.
fn present_cursor(cursor: (i32, i32)) {
    if !framebuffer::move_pointer(cursor) {
        draw_cursor_locked(cursor);
    }
    state().lock().displayed_cursor = cursor;
}

pub(super) fn draw_cursor_locked((x, y): (i32, i32)) {
    if x < 0 || y < 0 {
        return;
    }
    framebuffer::draw_bitmap(x as usize, y as usize, POINTER_WIDTH, &POINTER_ROWS, TEXT);
}

pub(super) fn render_lock_screen_full(cursor: (i32, i32)) {
    if !framebuffer::is_initialized() {
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    // The whole screen is repainted below, so pending compositor damage from
    // the unlocked desktop must not be replayed by later locked-frame updates.
    let _ = compositor.take_damage();
    let wallpaper = compositor.wallpaper();
    let width = wallpaper.width();
    let height = wallpaper.height();
    framebuffer::begin_frame();
    let _ = framebuffer::flush_opaque_rect(
        0,
        0,
        0,
        0,
        width,
        height,
        width,
        height,
        wallpaper.pixels(),
    );
    super::lockscreen::draw_overlay(wallpaper);
    let status = Indicators::read();
    let rect = status.lock_rect(width);
    draw_indicators(rect.x, rect.y, status, Some(wallpaper));
    *LAST_LOCK_INDICATORS.lock() = Some(status);
    draw_volume_menu(width, true, None);
    present_cursor(cursor);
    framebuffer::end_frame_with_rects(&[(0, 0, width, height)]);
}

/// Software cursor motion restores the wallpaper at the old and new positions.
/// A separate cursor plane leaves the wallpaper and lock overlay intact.
pub(super) fn render_lock_screen_update(old: (i32, i32), new: (i32, i32)) {
    if !framebuffer::is_initialized() {
        return;
    }
    let Some(compositor) = compositor() else {
        return;
    };
    let mut compositor = compositor.lock();
    let (width, height) = {
        let wallpaper = compositor.wallpaper();
        (wallpaper.width(), wallpaper.height())
    };
    let screen = Rect::new(0, 0, width, height);

    let software_cursor = !framebuffer::move_pointer(new);
    state().lock().displayed_cursor = new;
    for (x, y) in [old, new] {
        if software_cursor
            && x >= 0
            && y >= 0
            && let Some(rect) = Rect::new(x as usize, y as usize, POINTER_WIDTH, POINTER_ROWS.len())
                .intersection(screen)
        {
            compositor.mark_damage(rect);
        }
    }
    let status = Indicators::read();
    let indicator = status.lock_rect(width);
    let previous = LAST_LOCK_INDICATORS.lock().replace(status);
    if previous != Some(status) {
        let old = previous.map_or(indicator, |s| s.lock_rect(width));
        compositor.mark_damage(old.union(indicator));
    }
    state().lock().volume.mark_damage(&mut compositor, width, true, false);
    let batch = compositor.take_damage();

    let card = super::lockscreen::card_damage(width, height);
    let card_rect = Rect::new(card.0, card.1, card.2, card.3);
    let floating = super::lockscreen::floating_damage(width, height);
    let floating_rect = Rect::new(floating.0, floating.1, floating.2, floating.3);
    let mut redraw_card = super::lockscreen::card_is_stale();
    let mut redraw_floating = super::lockscreen::floating_is_stale();
    for rect in batch.iter() {
        redraw_card |= rect.intersection(card_rect).is_some();
        redraw_floating |= rect.intersection(floating_rect).is_some();
    }
    if batch.is_empty() && !redraw_card && !redraw_floating {
        return;
    }

    framebuffer::begin_frame();
    {
        let wallpaper = compositor.wallpaper();
        let wallpaper_pixels = wallpaper.pixels();
        for rect in batch.iter() {
            let _ = framebuffer::flush_opaque_rect(
                rect.x,
                rect.y,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                width,
                height,
                wallpaper_pixels,
            );
        }
        if redraw_floating {
            super::lockscreen::draw_floating(wallpaper);
        }
    }
    if redraw_card {
        super::lockscreen::draw_card(compositor.wallpaper());
    }
    if batch.iter().any(|rect| rect.intersection(indicator).is_some()) {
        draw_indicators(indicator.x, indicator.y, status, Some(compositor.wallpaper()));
    }
    draw_volume_menu(width, true, Some(&batch));
    if software_cursor {
        draw_cursor_locked(new);
    }

    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS + 2];
    let mut count = batch.copy_rects(&mut rects);
    if redraw_floating {
        rects[count] = floating;
        count += 1;
    }
    if redraw_card {
        rects[count] = card;
        count += 1;
    }
    framebuffer::end_frame_with_rects(&rects[..count]);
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
    NoMemory,
    CopyFailed,
}

/// Stage only the dirty pixels. A failed copy must leave the previous frame intact.
/// Keep a window-local snapshot so repainting the desktop respects z order and
/// never needs to access another process's address space.
pub(super) fn present_user_surface(
    owner: u64,
    window_id: u32,
    surface_width: usize,
    surface_height: usize,
    dirty: Rect,
    mut copy_rows: impl FnMut(usize, usize, usize, &mut [u8]) -> Result<(), ()>,
) -> Result<Option<(usize, usize, usize, usize)>, PresentSurfaceError> {
    use PresentSurfaceError::*;
    let owned = |w: &Window| w.visible && w.id == window_id && w.owner == owner;
    let client = {
        let gui = state().lock();
        window_content_rect(gui.windows.iter().find(|w| owned(w)).ok_or(InvalidWindow)?)
    };
    let (screen_w, screen_h) = screen_dimensions();
    let bounds = Rect::new(0, 0, client.width.min(screen_w), client.height.min(screen_h));
    let Some(local) = dirty.intersection(Rect::new(0, 0, surface_width, surface_height))
        .and_then(|rect| rect.intersection(bounds)) else {
        return Ok(None);
    };
    // The previous complete buffer can be reused once it is no longer
    // displayed. Take it out of the window before touching any user pages.
    let spare = if local == bounds {
        let mut gui = state().lock();
        let window = gui.windows.iter_mut().find(|w| owned(w)).ok_or(InvalidWindow)?;
        window.spare_surface.take().filter(|s|
            s.width() == local.width && s.height() == local.height)
    } else {
        None
    };
    let mut patch = spare.or_else(|| Surface::new(local.width, local.height)).ok_or(NoMemory)?;
    // Whole rows are contiguous in the user buffer. Bound each copy so the
    // scheduler lock is released between batches on large displays.
    let pitch = local.width * 4;
    let rows = if local.width == surface_width {
        (128 * 1024 / pitch).max(1)
    } else {
        1
    };
    for (batch, dst) in patch.pixels_mut().chunks_mut(rows * pitch).enumerate() {
        copy_rows(local.x, local.y + batch * rows, local.width, dst).map_err(|_| CopyFailed)?;
    }

    let mut gui = state().lock();
    let window = gui.windows.iter_mut().find(|w| owned(w)).ok_or(InvalidWindow)?;
    let retained = &mut window.drawing.surface;
    if local == bounds {
        let old = retained.replace(patch);
        if !window.building {
            window.spare_surface = old.filter(|s|
                s.width() == bounds.width && s.height() == bounds.height);
        }
    } else {
        if retained.as_ref().is_none_or(|s| s.width() != bounds.width || s.height() != bounds.height) {
            let mut next = Surface::new(bounds.width, bounds.height).ok_or(NoMemory)?;
            if let Some(old) = retained.as_ref() {
                next.copy_patch(0, 0, old);
            }
            *retained = Some(next);
        }
        if let Some(target) = retained {
            target.copy_patch(local.x, local.y, &patch);
        }
    }
    let current = window_content_rect(window);
    if !window.building {
        window.mark_dirty();
        window.frame_revision = window.revision;
        queue_pending_gui_frame(&mut gui, false);
    }
    let damage = Rect::new(current.x.saturating_add(local.x), current.y.saturating_add(local.y),
                           local.width, local.height);
    Ok(damage.intersection(current)
        .and_then(|r| r.intersection(Rect::new(0, 0, screen_w, screen_h)))
        .map(|r| (r.x, r.y, r.width, r.height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn busy_canvas_keeps_drag_frame_pending_without_claiming_a_slot() {
        let _canvas = CANVAS_LOCK.lock();
        let slot = LAST_GUI_FRAME_SLOT.swap(u64::MAX, Ordering::AcqRel);
        let pending = state().lock().needs_frame.swap(true, Ordering::AcqRel);
        flush_pending_gui_frame();
        assert_eq!(LAST_GUI_FRAME_SLOT.swap(slot, Ordering::AcqRel), u64::MAX);
        assert!(state().lock().needs_frame.swap(pending, Ordering::AcqRel));
    }

    #[test_case]
    fn surface_updates_are_clipped_atomic_and_retained_across_repaints() {
        let owner = u64::MAX - 19;
        let id = create_window(owner, 10, 20, 120, 100, b"Pixels").unwrap();
        let full = Rect::new(0, 0, 118, 59);
        let paint = |_: usize, _: usize, _: usize, dst: &mut [u8]| {
            dst.as_chunks_mut::<4>().0.fill([12, 34, 56, 255]);
            Ok(())
        };
        assert_eq!(present_user_surface(owner + 1, id, 118, 59, full, paint),
                   Err(PresentSurfaceError::InvalidWindow));
        assert_eq!(present_user_surface(owner, id, 118, 59, full, paint),
                   Ok(Some((11, 60, 118, 59))));
        let original = {
            let gui = state().lock();
            let window = gui.windows.iter().find(|w| w.id == id).unwrap();
            window.displayed().surface.as_ref().unwrap().pixels().as_ptr()
        };
        present_user_surface(owner, id, 118, 59, full, paint).unwrap();
        let result = present_user_surface(owner, id, 118, 59, full, |_, y, _, dst| {
            assert_eq!(dst.as_ptr(), original);
            assert_eq!((y, dst.len()), (0, 118 * 59 * 4));
            dst.fill(0);
            Err(())
        });
        assert_eq!(result, Err(PresentSurfaceError::CopyFailed));
        let result = present_user_surface(owner, id, 119, 59, full, |_, y, _, dst| {
            assert_eq!(dst.len(), 118 * 4);
            dst.fill(0);
            if y == 23 { Err(()) } else { Ok(()) }
        });
        assert_eq!(result, Err(PresentSurfaceError::CopyFailed));
        let dirty = Rect::new(40, 20, usize::MAX, usize::MAX);
        assert_eq!(present_user_surface(owner, id, 60, 80, dirty, |x, y, w, dst| {
            assert_eq!((x, w), (40, 20));
            assert!((20..59).contains(&y));
            dst.as_chunks_mut::<4>().0.fill([80, 90, 100, 255]);
            Ok(())
        }), Ok(Some((51, 80, 20, 39))));
        {
            let gui = state().lock();
            let window = gui.windows.iter().find(|w| w.id == id).unwrap();
            let mut layer = Surface::new(120, 100).unwrap();
            for focused in [true, false] {
                render_window_surface(window, &mut layer, focused);
                let at = |x, y| layer.pixels().as_chunks::<4>().0[y * 120usize + x];
                assert_eq!(at(41usize, 60usize), [80, 90, 100, 255]);
                assert_eq!(at(40usize, 60usize), [12, 34, 56, 255]);
                assert_eq!(at(61usize, 60usize), [12, 34, 56, 255]);
            }
        }
        close_windows_owned(owner);
    }

    #[test_case]
    fn network_indicators_share_the_battery_pill_and_fit_without_a_battery() {
        let empty = Indicators { battery: 0, network: None };
        let charged = Indicators { battery: battery::PRESENT | (100 << 8), ..empty };
        assert_eq!(charged.lock_rect(800).right(), 784);
        assert_eq!(empty.lock_rect(800).right(), 784);
        assert_eq!(charged.lock_rect(800).width - empty.lock_rect(800).width, TOP_BAR_BATTERY_WIDTH);
        assert_eq!(indicator_width(false, 0), TOP_BAR_NETWORK_WIDTH + volume::BUTTON_WIDTH);

        let wallpaper = Surface::new(240, 64).unwrap();
        let render = |network| {
            let status = Indicators { network, ..charged };
            let rect = status.lock_rect(wallpaper.width());
            draw_indicators(rect.x, rect.y, status, Some(&wallpaper));
            let capture = |x, w| crate::framebuffer::snapshot_rect(rect.x + x, rect.y, w, rect.height)
                .expect("test framebuffer").2;
            (capture(volume::BUTTON_WIDTH + 12, 20), capture(volume::BUTTON_WIDTH + 40, 62))
        };
        let offline = render(None);
        let wired = render(Some(LinkKind::Ethernet));
        let wireless = render(Some(LinkKind::Wifi));
        assert!(offline.0 != wired.0 && offline.0 != wireless.0 && wired.0 != wireless.0);
        assert!(offline.1 == wired.1 && wired.1 == wireless.1);
    }

    #[test_case]
    fn terminal_repaint_during_motion_leaves_no_intermediate_cursor() {
        let saved = {
            let mut gui = state().lock();
            let saved = (gui.active, gui.cursor, gui.displayed_cursor, gui.windows[0].clone());
            gui.active = true;
            gui.cursor = (40, 80);
            let mut window = Window::empty();
            window.visible = true;
            window.enable_terminal().unwrap();
            window.id = 42;
            window.owner = 43;
            window.x = 150;
            window.y = 140;
            window.width = 240;
            window.height = 180;
            gui.windows[0] = window;
            saved
        };
        render_desktop();
        let pixels = || crate::framebuffer::snapshot_rect(75, 80, POINTER_WIDTH, POINTER_ROWS.len())
            .expect("test framebuffer").2;
        let background = pixels();
        state().lock().cursor = (75, 80);
        render_terminal_rows(43, None);
        assert_eq!(pixels(), background);
        state().lock().cursor = (110, 80);
        {
            let _canvas = CANVAS_LOCK.lock();
            let old = state().lock().displayed_cursor;
            render_mouse_update_locked(old, (110, 80));
        }
        assert_eq!(pixels(), background);
        let mut gui = state().lock();
        assert_eq!(gui.displayed_cursor, (110, 80));
        (gui.active, gui.cursor, gui.displayed_cursor, gui.windows[0]) = saved;
    }

    #[test_case]
    fn shell_window_uses_the_terminal_icon() {
        assert_eq!(icon_for_title(b"Shell"), 0);
        assert_eq!(icon_for_title(b"Calculator"), 3);
        assert_eq!(icon_for_title(b"File Explorer"), 4);
        assert_eq!(icon_for_title(b"Calc"), 3);
        assert_eq!(icon_for_title(b"Settings"), 5);
    }

    #[test_case]
    fn cpu_meters_fit_small_and_large_cpu_counts() {
        assert_eq!(cpu_slot_width(1280, 3), TOP_BAR_CPU_SLOT_WIDTH);
        for cores in [1, 4, 8, 16, 32, 64] {
            let slot = cpu_slot_width(800, cores);
            assert!(slot >= 3);
            assert!(slot * cores + 6 <= 800 / 3);
        }
        assert_eq!(cpu_bar_height(0), 1);
        assert_eq!(cpu_bar_height(100), 10);
    }
}
