//! GUI rendering and framebuffer presentation.
//!
//! Widgets are rasterized into window-local surfaces. The compositor then
//! rebuilds only damaged screen regions in z order and submits those regions
//! to the framebuffer driver.

use super::backend as framebuffer;
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::window_manager::{GuiState, SwitcherItem, focused_title};
use super::*;
use crate::sync::{Mutex, Once};
use core::sync::atomic::{AtomicU64, Ordering};

static LAST_TOP_BAR_SECOND: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_GUI_FRAME_SLOT: AtomicU64 = AtomicU64::new(u64::MAX);
static CPU_USAGE: Mutex<CpuUsageTracker> = Mutex::new(CpuUsageTracker::new());
pub(super) static CANVAS_LOCK: Mutex<()> = Mutex::new(());
static COMPOSITOR: Once<Option<Mutex<Compositor>>> = Once::new();

const TOP_BAR_BRAND_FONT_SIZE: u16 = 14;
const TOP_BAR_TITLE_FONT_SIZE: u16 = 13;
const TOP_BAR_CLOCK_FONT_SIZE: u16 = 13;
const TOP_BAR_CPU_FONT_SIZE: u16 = 13;
const MENU_ITEM_FONT_SIZE: u16 = 13;
const WINDOW_TITLE_FONT_SIZE: u16 = 14;
const DOCK_LABEL_FONT_SIZE: u16 = 13;
const DOCK_BADGE_FONT_SIZE: u16 = 12;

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

#[derive(Clone, Copy)]
struct CpuUsageSnapshot {
    usage_pct: [u8; TOP_BAR_CPU_CORES],
    online_mask: u8,
}

impl CpuUsageSnapshot {
    const fn empty() -> Self {
        Self {
            usage_pct: [0; TOP_BAR_CPU_CORES],
            online_mask: 0,
        }
    }
}

struct CpuUsageTracker {
    initialized: bool,
    last_total_ticks: u64,
    last_idle_ticks: [u64; TOP_BAR_CPU_CORES],
    snapshot: CpuUsageSnapshot,
}

impl CpuUsageTracker {
    const fn new() -> Self {
        Self {
            initialized: false,
            last_total_ticks: 0,
            last_idle_ticks: [0; TOP_BAR_CPU_CORES],
            snapshot: CpuUsageSnapshot::empty(),
        }
    }

    fn sample(
        &mut self,
        total_ticks: u64,
        stats: &crate::scheduler::SchedulerStats,
    ) -> (CpuUsageSnapshot, bool) {
        // Full redraws can happen several times per tick. Reuse the reading
        // until the next clock update so redraws cannot reset the idle baseline.
        let hz = crate::timer::TICKS_PER_SECOND;
        if self.initialized && total_ticks / hz == self.last_total_ticks / hz {
            return (self.snapshot, false);
        }
        let prev_snapshot = self.snapshot;
        let delta_total = total_ticks.saturating_sub(self.last_total_ticks);
        let mut online_mask = 0u8;
        let mut usage_pct = [0u8; TOP_BAR_CPU_CORES];
        let mut bar_changed = false;

        for core in 0..TOP_BAR_CPU_CORES {
            if let Some(Some(cpu_stats)) = stats.cpus.get(core) {
                online_mask |= 1 << core;
                let pct = if self.initialized && delta_total > 0 {
                    let delta_idle = cpu_stats
                        .idle_ticks
                        .saturating_sub(self.last_idle_ticks[core]);
                    compute_core_usage_pct(delta_total, delta_idle)
                } else if crate::scheduler::cpu_is_idle(core).unwrap_or(true) {
                    0
                } else {
                    100
                };
                usage_pct[core] = pct;
                self.last_idle_ticks[core] = cpu_stats.idle_ticks;
            } else {
                usage_pct[core] = 0;
            }
            let prev_online = (prev_snapshot.online_mask & (1 << core)) != 0;
            let now_online = (online_mask & (1 << core)) != 0;
            if prev_online != now_online
                || cpu_bar_height(prev_snapshot.usage_pct[core]) != cpu_bar_height(usage_pct[core])
            {
                bar_changed = true;
            }
        }

        self.initialized = true;
        self.last_total_ticks = total_ticks;
        self.snapshot = CpuUsageSnapshot {
            usage_pct,
            online_mask,
        };
        (self.snapshot, bar_changed)
    }

    fn snapshot(&self) -> CpuUsageSnapshot {
        self.snapshot
    }
}

pub(super) fn compute_core_usage_pct(delta_total: u64, delta_idle: u64) -> u8 {
    if delta_total == 0 {
        return 0;
    }
    let busy = delta_total.saturating_sub(delta_idle);
    ((busy.saturating_mul(100)) / delta_total).min(100) as u8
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

const APP_ICONS: [AppIcon; 5] = [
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
];

const CHEVRON_DOWN_GLYPH: [u8; 8] = [0x00, 0x00, 0x42, 0x24, 0x18, 0x00, 0x00, 0x00];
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
    crate::framebuffer::service_intel();
    refresh_top_bar_if_due();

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
                render_window_surface_region(window, surface, damage, is_focused);
            } else {
                render_window_surface(window, surface, is_focused);
            }
        }
    }
    compositor.finish_scene_update();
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
    let dock_bounds = bottom_dock_bounds(screen_width, screen_height);
    let dock = Rect::new(dock_bounds.0, dock_bounds.1, dock_bounds.2, dock_bounds.3);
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
    let mut redraw_dock = false;
    let mut redraw_launcher = false;
    let mut redraw_switcher = false;
    for rect in compositor_damage.iter() {
        redraw_top_bar |= rect.intersection(top_bar).is_some();
        redraw_dock |= rect.intersection(dock).is_some();
        redraw_launcher |= launcher_open && rect.intersection(launcher_menu).is_some();
        redraw_switcher |= switcher_menu.is_some_and(|bounds| rect.intersection(bounds).is_some());
    }
    if !redraw_top_bar && !redraw_dock && !redraw_launcher && !redraw_switcher {
        return;
    }
    if redraw_top_bar {
        draw_top_bar(
            screen_width,
            &title.0[..title.1],
            show_cpu_usage,
            open_count,
        );
    }
    if redraw_dock {
        draw_bottom_dock(screen_width, screen_height);
    }
    if redraw_launcher {
        draw_launcher_menu();
    }
    if redraw_switcher {
        draw_window_switcher_menu(screen_width, screen_height);
    }
}

fn render_desktop_contents(draw_cursor: bool) {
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

    let tick = crate::timer::ticks();
    LAST_TOP_BAR_SECOND.store(tick / crate::timer::TICKS_PER_SECOND, Ordering::Release);
    if show_cpu_usage {
        let stats = crate::scheduler::scheduler_stats();
        let _ = CPU_USAGE.lock().sample(tick, &stats);
    }

    framebuffer::begin_frame();
    present_damage(&mut compositor, batch);
    draw_top_bar(
        screen_width,
        &title[..title_length],
        show_cpu_usage,
        open_count,
    );
    draw_bottom_dock(screen_width, screen_height);
    draw_launcher_menu();
    draw_window_switcher_menu(screen_width, screen_height);
    if draw_cursor && !framebuffer::move_pointer(cursor) {
        draw_cursor_locked(cursor);
    }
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
        (5, b"Lock Screen".as_slice(), 1, TEXT),
        (6, b"Set Password".as_slice(), 3, TEXT),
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
    surface.clear_transparent();
    surface.fill_rect(Rect::new(0, 0, window.width, window.height), WINDOW_BODY);
    surface.fill_rect(
        Rect::new(
            0,
            0,
            window.width,
            WINDOW_TITLE_BAR_HEIGHT.min(window.height),
        ),
        header_color,
    );
    if focused {
        surface.fill_rect(Rect::new(0, 0, window.width, 2.min(window.height)), ACCENT);
        if window.height > 2 {
            surface.fill_rect(
                Rect::new(1, 2, window.width.saturating_sub(2), 1),
                WINDOW_HEADER_HIGHLIGHT,
            );
        }
    } else {
        surface.fill_rect(
            Rect::new(0, 0, window.width, 1.min(window.height)),
            WINDOW_BORDER,
        );
    }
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
        let is_close = index == 2;
        let (background, highlight, glyph_color) = if is_close {
            if focused {
                (CLOSE_BG_FOCUSED, (166, 78, 92), TEXT)
            } else {
                (CLOSE_BG_UNFOCUSED, (92, 62, 74), MUTED)
            }
        } else if focused {
            (CONTROL_BG_FOCUSED, CONTROL, TEXT)
        } else {
            (CONTROL_BG_UNFOCUSED, WINDOW_BORDER, MUTED)
        };
        surface.fill_rect(Rect::new(x, y, width, height), border_color);
        surface.fill_rect(Rect::new(x + 1, y + 1, width - 2, height - 2), background);
        surface.fill_rect(Rect::new(x + 1, y + 1, width - 2, 1), highlight);
        let glyph = match index {
            0 => &MINIMIZE_GLYPH,
            1 if window.maximized => &RESTORE_GLYPH,
            1 => &MAXIMIZE_GLYPH,
            _ => &CLOSE_GLYPH,
        };
        draw_surface_bitmap(surface, x + 5, y + 5, glyph, glyph_color);
    }
    if window.width >= RESIZE_GRIP_SIZE && window.height >= RESIZE_GRIP_SIZE {
        let grip_color = if focused { ACCENT_DIM } else { MUTED };
        let grip_x = window.width - RESIZE_GRIP_SIZE;
        let grip_y = window.height - RESIZE_GRIP_SIZE;
        surface.fill_rect(Rect::new(grip_x + 4, grip_y + 8, 4, 1), grip_color);
        surface.fill_rect(Rect::new(grip_x + 7, grip_y + 5, 1, 4), grip_color);
        surface.fill_rect(Rect::new(grip_x + 10, grip_y + 2, 1, 7), grip_color);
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
    surface.fill_rect(region, WINDOW_BODY);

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
        let grip_color = if focused { ACCENT_DIM } else { MUTED };
        let grip_x = window.width - RESIZE_GRIP_SIZE;
        let grip_y = window.height - RESIZE_GRIP_SIZE;
        for mark in [
            Rect::new(grip_x + 4, grip_y + 8, 4, 1),
            Rect::new(grip_x + 7, grip_y + 5, 1, 4),
            Rect::new(grip_x + 10, grip_y + 2, 1, 7),
        ] {
            if let Some(mark) = mark.intersection(region) {
                surface.fill_rect(mark, grip_color);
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
    if !framebuffer::is_initialized() || super::lockscreen::is_visible() {
        return;
    }
    let _canvas = CANVAS_LOCK.lock();
    let (active, cursor) = {
        let gui = state().lock();
        (gui.active, gui.cursor)
    };
    render_terminal_rows_locked(owner, rows);
    if active && !framebuffer::move_pointer(cursor) {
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
    let batch = compositor.take_damage();
    framebuffer::begin_frame();
    present_damage(&mut compositor, batch);
    restore_system_overlays(batch);
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS];
    let count = batch.copy_rects(&mut rects);
    framebuffer::end_frame_with_rects(&rects[..count]);
}

/// Redraw one window-local region through the same surface/composition path.
/// This is used for widget drawing so an unrelated part of the desktop is not
/// recomposed or copied to the physical framebuffer.
pub(super) fn render_window_area(owner: u64, id: u32, local_damage: Rect) {
    if !framebuffer::is_initialized()
        || local_damage.is_empty()
        || super::lockscreen::is_visible()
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
    let (active, cursor) = (gui.active, gui.cursor);
    refresh_compositor_layers_with_damage(&mut compositor, &gui, Some((id, local_damage)));
    compositor.mark_damage(damage);
    drop(gui);
    let batch = compositor.take_damage();
    framebuffer::begin_frame();
    present_damage(&mut compositor, batch);
    restore_system_overlays(batch);
    let software_cursor = active && !framebuffer::move_pointer(cursor);
    if software_cursor {
        draw_cursor_locked(cursor);
    }
    let mut rects = [(0usize, 0usize, 0usize, 0usize); MAX_DAMAGE_RECTS + 2];
    let count = batch.copy_rects(&mut rects);
    let mut count = count;
    if software_cursor {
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
    let gui = state().lock();
    refresh_compositor_layers(&mut compositor, &gui);
    drop(gui);
    // Dragging a window can also queue a mouse update. Keep its scene
    // damage, but let cursor-only motion skip all desktop pixel copies.
    let software_cursor = !framebuffer::move_pointer(new);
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

fn draw_top_bar_chrome_slice(x: usize, width: usize) {
    if width == 0 {
        return;
    }
    framebuffer::draw_rect(x, 0, width, STATUS_BAR_HEIGHT, PANEL);
    framebuffer::draw_rect(x, 0, width, 2, ACCENT);
    framebuffer::draw_rect(x, STATUS_BAR_HEIGHT - 1, width, 1, WINDOW_BORDER);
}

fn draw_top_bar_clock_section(
    screen_width: usize,
    show_cpu_usage: bool,
    ticks: u64,
) -> (usize, usize, usize, usize) {
    let rect = top_bar_clock_rect(screen_width, show_cpu_usage);
    draw_top_bar_chrome_slice(rect.0, rect.2);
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
    for core in 0..TOP_BAR_CPU_CORES {
        // The label blits an opaque background, so keep it beside the meter.
        let x = rect.0 + 4 + core * TOP_BAR_CPU_SLOT_WIDTH;
        let bar_x = x + 12;
        let bar_y = (STATUS_BAR_HEIGHT - 14) / 2;
        framebuffer::draw_rect(bar_x, bar_y, 8, 14, CARD);
        let online = (snapshot.online_mask & (1 << core)) != 0;
        let pct = if online { snapshot.usage_pct[core] } else { 0 };
        let load_height = cpu_bar_height(pct);
        let bar_color = if !online || pct <= 5 {
            MUTED
        } else if pct >= 50 {
            ACCENT
        } else {
            ACCENT_DIM
        };
        framebuffer::draw_rect(bar_x + 1, bar_y + 13 - load_height, 6, load_height, bar_color);
        let digit = [b'0' + core as u8];
        let digit_text = bytes_to_str(&digit);
        let (_, digit_height) = measure_text_ttf(FontId::Mono, TOP_BAR_CPU_FONT_SIZE, digit_text);
        let digit_y = STATUS_BAR_HEIGHT.saturating_sub(digit_height) / 2;
        draw_framebuffer_text(
            x,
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
    framebuffer::draw_rect(12, 7, 18, 18, ACCENT);
    framebuffer::draw_rect(16, 11, 10, 3, BADGE_TEXT);
    framebuffer::draw_rect(16, 17, 7, 3, BADGE_TEXT);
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
        let snapshot = CPU_USAGE.lock().snapshot();
        draw_top_bar_cpu_section(screen_width, snapshot);
    }
}

fn draw_top_bar_chevron(x: usize, y: usize, color: (u8, u8, u8)) {
    let mut rows = [0u16; 8];
    for (index, byte) in CHEVRON_DOWN_GLYPH.iter().copied().enumerate() {
        rows[index] = u16::from(byte);
    }
    framebuffer::draw_bitmap(x, y, 8, &rows, color);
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

fn draw_bottom_dock(screen_width: usize, screen_height: usize) {
    let dock = bottom_dock_bounds(screen_width, screen_height);
    let summaries: [window_manager::DockAppSummary; 5] = {
        let gui = state().lock();
        core::array::from_fn(|index| window_manager::dock_app_summary(&gui, index))
    };

    framebuffer::draw_rect(dock.0, dock.1, dock.2, dock.3, WINDOW_BORDER);
    framebuffer::draw_rect(
        dock.0 + 1,
        dock.1 + 1,
        dock.2.saturating_sub(2),
        dock.3.saturating_sub(2),
        DOCK,
    );
    framebuffer::draw_rect(
        dock.0 + 1,
        dock.1 + 1,
        dock.2.saturating_sub(2),
        1,
        WINDOW_HEADER_HIGHLIGHT,
    );

    for (index, label) in [
        b"Terminal".as_slice(),
        b"Edit".as_slice(),
        b"Info".as_slice(),
        b"Calc".as_slice(),
        b"Files".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let summary = summaries[index];
        let button = dock_button_bounds(index, dock);
        let (border_color, bg_color, label_color) = if summary.has_focused {
            (ACCENT, WINDOW_HEADER_FOCUSED, TEXT)
        } else if summary.open_count > 0 {
            (CONTROL, DOCK_BUTTON_OPEN, TEXT)
        } else {
            (WINDOW_BORDER, DOCK_BUTTON, MUTED)
        };
        framebuffer::draw_rect(button.0, button.1, button.2, button.3, border_color);
        framebuffer::draw_rect(
            button.0 + 1,
            button.1 + 1,
            button.2.saturating_sub(2),
            button.3.saturating_sub(2),
            bg_color,
        );

        let icon_y = button.1 + button.3.saturating_sub(16) / 2;
        draw_app_icon(button.0 + 10, icon_y, &APP_ICONS[index]);
        let text_x = button.0 + 34;
        let label_text = bytes_to_str(label);
        let (_, label_height) = measure_text_ttf(FontId::SemiBold, DOCK_LABEL_FONT_SIZE, label_text);
        let text_y = button.1 + button.3.saturating_sub(label_height) / 2;
        draw_framebuffer_text(
            text_x,
            text_y,
            FontId::SemiBold,
            DOCK_LABEL_FONT_SIZE,
            label_text,
            label_color,
            bg_color,
        );

        if summary.has_focused {
            let bar_width = button.2.saturating_sub(24);
            let bar_x = button.0 + (button.2.saturating_sub(bar_width)) / 2;
            let bar_y = button.1 + button.3.saturating_sub(3);
            framebuffer::draw_rect(
                bar_x.saturating_sub(2),
                bar_y.saturating_sub(1),
                bar_width + 4,
                1,
                ACCENT_GLOW,
            );
            framebuffer::draw_rect(bar_x, bar_y, bar_width, 2, ACCENT);
        } else if summary.has_visible {
            let bar_width = 20.min(button.2.saturating_sub(20));
            let bar_x = button.0 + (button.2.saturating_sub(bar_width)) / 2;
            let bar_y = button.1 + button.3.saturating_sub(3);
            framebuffer::draw_rect(bar_x, bar_y, bar_width, 2, ACCENT_DIM);
        } else if summary.open_count > 0 {
            let dot_width = 8.min(button.2.saturating_sub(20));
            let dot_x = button.0 + (button.2.saturating_sub(dot_width)) / 2;
            let dot_y = button.1 + button.3.saturating_sub(3);
            framebuffer::draw_rect(dot_x, dot_y, dot_width, 2, MUTED);
        }

        if summary.open_count > 1 {
            let badge_w = 14;
            let badge_h = 13;
            let badge_x = button.0 + button.2.saturating_sub(badge_w + 3);
            let badge_y = button.1 + 3;
            framebuffer::draw_rect(badge_x, badge_y, badge_w, badge_h, ACCENT);
            let digit = [b'0' + summary.open_count.min(9) as u8];
            let digit_text = bytes_to_str(&digit);
            let (digit_width, digit_height) =
                measure_text_ttf(FontId::Mono, DOCK_BADGE_FONT_SIZE, digit_text);
            draw_framebuffer_text(
                badge_x + badge_w.saturating_sub(digit_width) / 2,
                badge_y + badge_h.saturating_sub(digit_height) / 2,
                FontId::Mono,
                DOCK_BADGE_FONT_SIZE,
                digit_text,
                BADGE_TEXT,
                ACCENT,
            );
        }
    }
}

pub fn refresh_top_bar_if_due() {
    if !framebuffer::is_initialized() {
        return;
    }
    let ticks = crate::timer::ticks();
    let second = ticks / crate::timer::TICKS_PER_SECOND;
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
    let (active, cursor, show_cpu_usage, pending_old) = {
        let gui = state().lock();
        (
            gui.active,
            gui.cursor,
            gui.show_cpu_usage,
            gui.pending_cursor_old,
        )
    };
    if !active {
        return;
    }
    if super::lockscreen::is_visible() {
        // Restore from the position the cursor was last drawn at, not from the
        // coalesced motion target, so no trail is left behind.
        render_lock_screen_update(pending_old.unwrap_or(cursor), cursor);
        return;
    }
    let (screen_width, _) = framebuffer::dimensions().unwrap_or((1280, 800));
    let cpu_update = if show_cpu_usage {
        let stats = crate::scheduler::scheduler_stats();
        let (snapshot, changed) = CPU_USAGE.lock().sample(ticks, &stats);
        changed.then_some(snapshot)
    } else {
        None
    };

    framebuffer::begin_frame();
    let mut rects = [(0usize, 0usize, 0usize, 0usize); 3];
    let mut count = 0;

    let clock_rect = draw_top_bar_clock_section(screen_width, show_cpu_usage, ticks);
    rects[count] = clock_rect;
    count += 1;
    let mut cursor_dirty = cursor_intersects_rect(cursor, clock_rect);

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
    if !framebuffer::move_pointer(cursor) {
        draw_cursor_locked(cursor);
    }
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
    for (x, y) in [old, new] {
        if software_cursor
            && x >= 0
            && y >= 0
            && let Some(rect) = Rect::new(
                x as usize,
                y as usize,
                POINTER_WIDTH,
                POINTER_ROWS.len(),
            )
            .intersection(screen)
        {
            compositor.mark_damage(rect);
        }
    }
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
        super::lockscreen::draw_card(width, height);
    }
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
        assert_eq!(icon_for_title(b"Calculator"), 3);
        assert_eq!(icon_for_title(b"File Explorer"), 4);
        assert_eq!(icon_for_title(b"Calc"), 3);
    }

    #[test_case]
    fn cpu_core_usage_pct_clamps_and_handles_zero_delta() {
        assert_eq!(compute_core_usage_pct(0, 0), 0);
        assert_eq!(compute_core_usage_pct(100, 100), 0);
        assert_eq!(compute_core_usage_pct(100, 25), 75);
        assert_eq!(compute_core_usage_pct(100, 150), 0);
        assert_eq!(compute_core_usage_pct(100, 0), 100);
    }
}
