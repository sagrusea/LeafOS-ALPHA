//! Public GUI facade. Existing callers continue to use `crate::gui::*` while
//! window management, events, widgets, and compositing live in their own modules.

use backend as framebuffer;
use crate::drivers::battery;

mod backend;
pub(crate) use backend::output_totals;
mod compositor;
mod dock;
mod events;
pub mod fonts;
pub mod lockscreen;
mod renderer;
mod vector;
mod symbols;
mod volume;
pub mod shutdown;
mod wallpaper_manager;
mod widgets;
mod window_manager;

pub use events::GuiEvent;
pub use renderer::PresentSurfaceError;
pub use renderer::flush_pending_gui_frame;
pub use renderer::refresh_top_bar_if_due;
pub use window_manager::Window;

use compositor::{Compositor, DamageBatch, MAX_DAMAGE_RECTS, Rect, Surface};
use renderer::{remove_cursor, render_desktop, render_terminal_rows, render_window_area};
use widgets::{TerminalBuffer, TerminalKeyBuffer};
use window_manager::state;

const MAX_WINDOWS: usize = 8;
const EVENT_CAPACITY: usize = 64;
const MAX_WINDOW_RECTS: usize = 32;
pub(crate) const MAX_TEXT_BATCH: usize = 32;
const MAX_WINDOW_TEXT: usize = 1024;
const MAX_TEXT_BYTES: usize = 64;
const TEXT_BLOCK_LINE_HEIGHT: usize = 15;
const TERMINAL_ROWS: usize = 256;
const TERMINAL_COLUMNS: usize = 80;
const TERMINAL_CELL_WIDTH: usize = 9;
const KEY_BUFFER_CAPACITY: usize = 256;
const DEFAULT_TERMINAL_TEXT: (u8, u8, u8) = (220, 235, 245);
const MIN_WINDOW_WIDTH: usize = 200;
const MIN_WINDOW_HEIGHT: usize = 150;
const RESIZE_GRIP_SIZE: usize = 12;
const TERMINAL_LINE_STRIDE: usize = 20;
const DOCK_APPS: usize = 6;
const DOCK_WIDTH: usize = 404;
const DOCK_HEIGHT: usize = 56;
const DOCK_BOTTOM_OFFSET: usize = 72;
const DOCK_BUTTON_MARGIN: usize = 14;
const DOCK_BUTTON_GAP: usize = 8;
const LAUNCHER_TRIGGER_WIDTH: usize = 92;
const LAUNCHER_MENU_WIDTH: usize = 204;
const LAUNCHER_MENU_ROW_HEIGHT: usize = 28;
const LAUNCHER_MENU_HEIGHT: usize = 228;
const SWITCHER_WIDTH: usize = 264;
const SWITCHER_ROW_HEIGHT: usize = 28;
const SWITCHER_PADDING_TOP: usize = 4;
const SWITCHER_PADDING_BOTTOM: usize = 2;
const SWITCHER_DOCK_GAP: usize = 8;
const TOP_BAR_CPU_CORES: usize = crate::arch::syscall::MAX_CPUS;
const TOP_BAR_CPU_SLOT_WIDTH: usize = 24;
const TOP_BAR_CLOCK_WIDTH: usize = 80;
const TOP_BAR_NETWORK_WIDTH: usize = 30;
const TOP_BAR_BATTERY_WIDTH: usize = 68;
const LOCK_NETWORK_WIDTH: usize = 44;
const TOP_BAR_RIGHT_MARGIN: usize = 6;
const TOP_BAR_STATUS_GAP: usize = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GuiTextRow {
    pub x: u64,
    pub y: u64,
    pub color: u64,
    pub length: u64,
    pub text: [u8; MAX_TEXT_BYTES],
}

impl GuiTextRow {
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        color: 0,
        length: 0,
        text: [0; MAX_TEXT_BYTES],
    };
}
const WINDOW_CONTROL_SIZE: usize = 18;
const WINDOW_CONTROL_GAP: usize = 6;
const WINDOW_CONTROL_RIGHT_MARGIN: usize = 12;
const WINDOW_CONTROL_TOP: usize = 9;

const PANEL: (u8, u8, u8) = (20, 31, 46);
const CARD: (u8, u8, u8) = (28, 43, 61);
const DOCK: (u8, u8, u8) = (19, 30, 44);
const WINDOW_BODY: (u8, u8, u8) = (16, 25, 38);
const WINDOW_HEADER: (u8, u8, u8) = (25, 37, 53);
const WINDOW_HEADER_FOCUSED: (u8, u8, u8) = (30, 52, 63);
const WINDOW_BORDER: (u8, u8, u8) = (45, 63, 82);
const WINDOW_BORDER_FOCUSED: (u8, u8, u8) = (64, 124, 128);
const WINDOW_HEADER_HIGHLIGHT: (u8, u8, u8) = (44, 74, 86);
const CONTROL_BG_FOCUSED: (u8, u8, u8) = (41, 61, 76);
const CONTROL_BG_UNFOCUSED: (u8, u8, u8) = (34, 48, 65);
const CLOSE_BG_FOCUSED: (u8, u8, u8) = (128, 52, 64);
const CLOSE_BG_UNFOCUSED: (u8, u8, u8) = (70, 48, 58);
const ACCENT: (u8, u8, u8) = (80, 198, 166);
const ACCENT_DIM: (u8, u8, u8) = (62, 134, 126);
const BADGE_TEXT: (u8, u8, u8) = (12, 22, 32);
const TEXT: (u8, u8, u8) = (234, 243, 252);
const MUTED: (u8, u8, u8) = (148, 168, 188);
const STATUS_BAR_HEIGHT: usize = 32;

pub fn initialize() {
    let _ = state();
    renderer::initialize();
}

pub(crate) use wallpaper_manager::wallpaper;

pub fn restore_wallpaper() {
    let Some((fallback, image)) = wallpaper_manager::load() else { return };
    let Some(compositor) = renderer::compositor() else { return };
    let mut compositor = compositor.lock();
    if let Some(image) = image {
        compositor.set_wallpaper_image(image);
    } else {
        compositor.set_wallpaper_preset(fallback);
    }
    state().lock().wallpaper_preset = compositor.wallpaper_preset();
}

pub fn enable() {
    state().lock().active = true;
}

pub fn is_active() -> bool {
    state().lock().active
}

pub fn screen_dimensions() -> (usize, usize) {
    framebuffer::dimensions().unwrap_or((1280, 800))
}

pub fn centered_window_origin(width: usize, height: usize) -> (usize, usize) {
    let (screen_width, screen_height) = screen_dimensions();
    let dock_top = bottom_dock_bounds(screen_width, screen_height).1;
    let work_top = STATUS_BAR_HEIGHT.min(dock_top);
    let work_height = dock_top.saturating_sub(work_top);
    (
        screen_width.saturating_sub(width) / 2,
        work_top + work_height.saturating_sub(height) / 2,
    )
}

pub fn leave() {
    {
        let mut gui = state().lock();
        if !gui.active {
            return;
        }
        gui.active = false;
        gui.clear_events();
        gui.mouse_buttons = 0;
        gui.dragging = None;
        gui.resizing = None;
    }
    remove_cursor();
}

fn bottom_dock_bounds(screen_width: usize, screen_height: usize) -> (usize, usize, usize, usize) {
    let width = DOCK_WIDTH.min(screen_width);
    let height = DOCK_HEIGHT.min(screen_height);
    let x = screen_width.saturating_sub(width) / 2;
    let y = screen_height.saturating_sub(DOCK_BOTTOM_OFFSET);
    (x, y, width, height)
}

pub(super) fn window_control_bounds(
    width: usize,
    index: usize,
) -> Option<(usize, usize, usize, usize)> {
    if index >= 3 {
        return None;
    }
    let remaining_controls = 2 - index;
    let required_width = WINDOW_CONTROL_RIGHT_MARGIN
        + WINDOW_CONTROL_SIZE
        + remaining_controls * (WINDOW_CONTROL_SIZE + WINDOW_CONTROL_GAP);
    if width < required_width {
        return None;
    }
    let right = width - WINDOW_CONTROL_RIGHT_MARGIN;
    let offset = remaining_controls * (WINDOW_CONTROL_SIZE + WINDOW_CONTROL_GAP);
    Some((
        right - offset - WINDOW_CONTROL_SIZE,
        WINDOW_CONTROL_TOP,
        WINDOW_CONTROL_SIZE,
        WINDOW_CONTROL_SIZE,
    ))
}

fn cpu_slot_width(screen_width: usize, cores: usize) -> usize {
    let available = (screen_width / 3).saturating_sub(6) / cores.max(1);
    if cores <= 10 && available >= TOP_BAR_CPU_SLOT_WIDTH {
        TOP_BAR_CPU_SLOT_WIDTH
    } else {
        available.clamp(3, 10)
    }
}

pub(super) fn top_bar_cpu_rect(screen_width: usize) -> (usize, usize, usize, usize) {
    let cores = (0..TOP_BAR_CPU_CORES)
        .filter(|&cpu| crate::smp::cpu_is_online(cpu))
        .count();
    let width = (cpu_slot_width(screen_width, cores) * cores + 6).min(screen_width);
    let x = screen_width
        .saturating_sub(TOP_BAR_RIGHT_MARGIN)
        .saturating_sub(width);
    (x, 0, width, STATUS_BAR_HEIGHT)
}

fn indicator_width(locked: bool, status: u64) -> usize {
    let network = if locked { LOCK_NETWORK_WIDTH } else { TOP_BAR_NETWORK_WIDTH };
    volume::BUTTON_WIDTH + network + if status & battery::PRESENT != 0 { TOP_BAR_BATTERY_WIDTH } else { 0 }
}

pub(super) fn top_bar_clock_rect(
    screen_width: usize,
    show_cpu_usage: bool,
) -> (usize, usize, usize, usize) {
    let width = (TOP_BAR_CLOCK_WIDTH + indicator_width(false, battery::status())).min(screen_width);
    let right_anchor = if show_cpu_usage {
        top_bar_cpu_rect(screen_width)
            .0
            .saturating_sub(TOP_BAR_STATUS_GAP)
    } else {
        screen_width.saturating_sub(TOP_BAR_RIGHT_MARGIN)
    };
    let x = right_anchor.saturating_sub(width);
    (x, 0, width, STATUS_BAR_HEIGHT)
}

pub(super) fn top_bar_switcher_trigger_bounds(
    screen_width: usize,
    show_cpu_usage: bool,
) -> (usize, usize, usize, usize) {
    let start_x = LAUNCHER_TRIGGER_WIDTH + 1;
    let clock_x = top_bar_clock_rect(screen_width, show_cpu_usage).0;
    let end_x = clock_x.saturating_sub(8).max(start_x);
    (start_x, 0, end_x.saturating_sub(start_x), STATUS_BAR_HEIGHT)
}

pub(super) fn launcher_menu_bounds() -> (usize, usize, usize, usize) {
    (
        8,
        STATUS_BAR_HEIGHT,
        LAUNCHER_MENU_WIDTH,
        LAUNCHER_MENU_HEIGHT,
    )
}

fn dock_button_bounds(
    index: usize,
    dock: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    let button_width = dock
        .2
        .saturating_sub(DOCK_BUTTON_MARGIN * 2 + DOCK_BUTTON_GAP * (DOCK_APPS - 1))
        / DOCK_APPS;
    let button_height = 48.min(dock.3);
    let x = dock.0 + DOCK_BUTTON_MARGIN + index * (button_width + DOCK_BUTTON_GAP);
    let y = dock.1 + dock.3.saturating_sub(button_height) / 2;
    (x, y, button_width, button_height)
}

pub fn push_key(byte: u8) -> bool {
    events::push_key(byte)
}

pub fn cycle_focus(reverse: bool) {
    let changed = state().lock().cycle_focus(reverse);
    if changed {
        render_desktop();
    }
}

pub(crate) fn cursor_position() -> (i32, i32) {
    state().lock().cursor
}

pub fn push_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) -> bool {
    if !crate::drivers::usb::hid::mouse_active() {
        events::push_mouse(x, y, buttons, wheel_delta)
    } else if wheel_delta != 0 {
        // The USB mouse owns the pointer. Scroll at its position without
        // restoring the touchpad's stale coordinates or releasing a drag.
        let ((x, y), buttons) = {
            let gui = state().lock();
            (gui.cursor, gui.mouse_buttons)
        };
        events::push_mouse(x, y, buttons, wheel_delta)
    } else {
        false
    }
}

pub(crate) fn push_usb_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) {
    events::push_mouse(x, y, buttons, wheel_delta);
}

pub fn toggle_mouse_inverse() -> bool {
    events::toggle_mouse_inverse()
}

pub fn toggle_cpu_usage() -> bool {
    events::toggle_cpu_usage()
}

pub fn poll_event(owner: u64) -> Option<GuiEvent> {
    events::poll_event(owner)
}

pub fn create_window(
    owner: u64,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    title: &[u8],
) -> Option<u32> {
    let mut gui = state().lock();
    let slot = gui
        .windows
        .iter()
        .position(|window| !window.visible && !window.minimized)?;
    let id = gui.next_window_id;
    gui.next_window_id = gui.next_window_id.wrapping_add(1).max(1);
    gui.windows[slot].reset();
    let window = &mut gui.windows[slot];
    window.id = id;
    window.owner = owner;
    window.x = x;
    window.y = y;
    window.width = width;
    window.height = height;
    window.title_length = title.len().min(window.title.len());
    window.title[..window.title_length].copy_from_slice(&title[..window.title_length]);
    window.visible = true;
    window.minimized = false;
    window.mark_dirty();
    gui.raise_window(slot);
    Some(id)
}

pub fn open_window(
    owner: u64,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    title: &[u8],
) -> Option<u32> {
    enable();
    let id = create_window(owner, x, y, width, height, title)?;
    let mut gui = state().lock();
    gui.focused = Some(id);
    // Let the first surface update join this frame. A synchronous desktop
    // repaint here would display an empty client before the app can submit.
    renderer::queue_pending_gui_frame(&mut gui, true);
    Some(id)
}

pub fn open_terminal_window(owner: u64) -> Option<u32> {
    enable();
    let (screen_width, screen_height) = screen_dimensions();
    let width = 680.min(screen_width.saturating_sub(16)).max(1);
    let dock_top = bottom_dock_bounds(screen_width, screen_height).1;
    let y = 54.min(dock_top.saturating_sub(1));
    let height = 286.min(dock_top.saturating_sub(y)).max(1);
    let x = 32.min(screen_width.saturating_sub(width));
    let id = {
        let mut gui = state().lock();
        if let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        {
            window.visible = true;
            window.mark_dirty();
            window.key_buffer = TerminalKeyBuffer::new();
            window.id
        } else {
            let slot = gui
                .windows
                .iter()
                .position(|window| !window.visible && !window.minimized)?;
            let id = gui.next_window_id;
            gui.next_window_id = gui.next_window_id.wrapping_add(1).max(1);
            gui.windows[slot].reset();
            let window = &mut gui.windows[slot];
            window.id = id;
            window.owner = owner;
            window.x = x;
            window.y = y;
            window.width = width;
            window.height = height;
            window.enable_terminal()?;
            window.title[..8].copy_from_slice(b"Terminal");
            window.title_length = 8;
            window.visible = true;
            window.minimized = false;
            window.mark_dirty();
            gui.raise_window(slot);
            id
        }
    };
    {
        let mut gui = state().lock();
        gui.focused = Some(id);
        if let Some(slot) = gui.windows.iter().position(|window| window.id == id) {
            gui.raise_window(slot);
        }
    }
    render_desktop();
    Some(id)
}

pub fn has_terminal(owner: u64) -> bool {
    state()
        .lock()
        .windows
        .iter()
        .any(|window| window.terminal && window.owner == owner)
}

pub fn terminal_is_visible(owner: u64) -> bool {
    state()
        .lock()
        .windows
        .iter()
        .any(|window| window.terminal && window.owner == owner && window.visible)
}

pub fn poll_terminal_key(owner: u64) -> Option<u8> {
    state().lock().pop_focused_terminal_key(owner)
}

pub fn set_terminal_color(owner: u64, color: (u8, u8, u8)) -> bool {
    let mut gui = state().lock();
    let Some(window) = gui
        .windows
        .iter_mut()
        .find(|window| window.terminal && window.owner == owner)
    else {
        return false;
    };
    window.terminal_buffer.set_foreground(color);
    window.mark_dirty();
    true
}

pub fn write_terminal(owner: u64, bytes: &[u8]) -> bool {
    let damage = {
        let mut gui = state().lock();
        let active = gui.active;
        let batching = gui.terminal_batch_owner == Some(owner);
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return false;
        };
        let old_line_count = window.terminal_buffer.line_count;
        let (start_row, end_row, scrolled) = window.terminal_buffer.append(bytes);
        window.mark_dirty();
        let visible_rows =
            (window.height.saturating_sub(54) / TERMINAL_LINE_STRIDE).min(TERMINAL_ROWS);
        let full_redraw = scrolled || (old_line_count >= visible_rows && end_row != start_row);
        let buffer = &mut window.terminal_buffer;
        buffer.record_pending_damage((start_row, end_row), full_redraw);
        if active && window.visible && !batching {
            buffer.take_pending_damage().map(|rows| (owner, rows))
        } else {
            None
        }
    };
    if let Some((owner, rows)) = damage {
        render_terminal_rows(owner, rows);
    }
    true
}

pub fn begin_terminal_batch(owner: u64) -> bool {
    let mut gui = state().lock();
    if !gui
        .windows
        .iter()
        .any(|window| window.terminal && window.owner == owner)
    {
        return false;
    }
    if gui
        .terminal_batch_owner
        .is_some_and(|batch_owner| batch_owner != owner)
    {
        return false;
    }
    gui.terminal_batch_owner = Some(owner);
    gui.terminal_batch_depth = gui.terminal_batch_depth.saturating_add(1);
    true
}

pub fn end_terminal_batch(owner: u64) {
    let damage = {
        let mut gui = state().lock();
        let active = gui.active;
        if gui.terminal_batch_owner != Some(owner) || gui.terminal_batch_depth == 0 {
            return;
        }
        gui.terminal_batch_depth -= 1;
        if gui.terminal_batch_depth != 0 {
            return;
        }
        gui.terminal_batch_owner = None;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return;
        };
        window
            .terminal_buffer
            .take_pending_damage()
            .filter(|_| active && window.visible)
            .map(|rows| (owner, rows))
    };
    if let Some((owner, rows)) = damage {
        render_terminal_rows(owner, rows);
    }
}

pub fn clear_terminal(owner: u64) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return false;
        };
        let foreground = window.terminal_buffer.foreground;
        window.terminal_buffer.reset();
        window.terminal_buffer.set_foreground(foreground);
        window.mark_dirty();
        active && window.visible
    };
    if redraw {
        render_terminal_rows(owner, None);
    }
    true
}

pub fn begin_terminal_input(owner: u64) -> bool {
    let mut gui = state().lock();
    let Some(window) = gui
        .windows
        .iter_mut()
        .find(|window| window.terminal && window.owner == owner)
    else {
        return false;
    };
    window.terminal_buffer.begin_input();
    window.mark_dirty();
    true
}

pub fn redraw_terminal_input(owner: u64, bytes: &[u8], cursor: usize) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return false;
        };
        window
            .terminal_buffer
            .redraw_input(bytes, cursor.min(bytes.len()));
        window.mark_dirty();
        active && window.visible
    };
    if redraw {
        render_terminal_rows(owner, None);
    }
    true
}

pub fn finish_terminal_input(owner: u64) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return false;
        };
        window.terminal_buffer.input_anchor = None;
        window.terminal_buffer.input_cursor = None;
        window.mark_dirty();
        active && window.visible
    };
    if redraw {
        render_terminal_rows(owner, None);
    }
    true
}

pub fn render_terminal_editor(
    owner: u64,
    name: &[u8],
    text: &[u8],
    cursor: usize,
    dirty: bool,
) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.terminal && window.owner == owner)
        else {
            return false;
        };
        let buffer = &mut window.terminal_buffer;
        buffer.reset();
        buffer.append(name);
        if dirty {
            buffer.append(b" *");
        }
        buffer.append(b"\n");
        for (index, byte) in text.iter().copied().enumerate() {
            if index == cursor {
                buffer.mark_input_cursor();
            }
            buffer.append(&[byte]);
        }
        if cursor >= text.len() {
            buffer.mark_input_cursor();
        }
        buffer.append(b"\n^S save  Esc/Q quit");
        window.mark_dirty();
        active && window.visible
    };
    if redraw {
        render_terminal_rows(owner, None);
    }
    true
}

pub fn close_window(id: u32) -> bool {
    close_window_owned(id, 0)
}

pub fn restore_window(id: u32) -> bool {
    let restored = {
        let mut gui = state().lock();
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.id == id && window.minimized)
        else {
            return false;
        };
        window.minimized = false;
        window.visible = true;
        let Some(slot) = gui.windows.iter().position(|window| window.id == id) else {
            return false;
        };
        gui.focused = Some(id);
        gui.raise_window(slot);
        true
    };
    if restored {
        render_desktop();
    }
    restored
}

pub fn close_window_owned(id: u32, owner: u64) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id && window.owner == owner)
        else {
            return false;
        };
        window.release_surfaces();
        window.visible = false;
        window.minimized = false;
        let closed_id = window.id;
        if gui.focused == Some(closed_id) {
            gui.focused = None;
        }
        gui.remove_owner_events(owner);
        gui.active
    };
    if redraw {
        render_desktop();
    }
    true
}

pub fn close_windows_owned(owner: u64) {
    let redraw = {
        let mut gui = state().lock();
        let mut changed = false;
        let focused = gui.focused;
        for window in gui.windows.iter_mut() {
            if window.owner == owner {
                window.release_surfaces();
            }
            if window.visible && window.owner == owner {
                window.visible = false;
                changed = true;
            }
            if window.minimized && window.owner == owner {
                window.minimized = false;
                changed = true;
            }
        }
        if focused.is_some_and(|id| {
            gui.windows
                .iter()
                .all(|window| !window.visible || window.id != id)
        }) {
            gui.focus_top_window();
        }
        if changed {
            gui.remove_owner_events(owner);
        }
        changed && gui.active
    };
    if redraw {
        render_desktop();
    }
}

/// Build a replacement display list without exposing individual drawing calls.
pub fn window_frame(owner: u64, id: u32, begin: bool) -> bool {
    let mut gui = state().lock();
    let Some(window) = gui.windows.iter_mut().find(|w| {
        w.id == id && w.owner == owner && !w.terminal && w.visible
    }) else {
        return false;
    };
    if begin {
        window.begin_frame();
    } else if window.finish_frame() {
        renderer::queue_pending_gui_frame(&mut gui, false);
    } else {
        return false;
    }
    true
}

pub fn draw_window_rect(
    owner: u64,
    id: u32,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    color: (u8, u8, u8),
    radius: u8,
) -> bool {
    let redraw = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id && window.owner == owner)
        else {
            return false;
        };
        if !window.add_rounded_rect(x, y, width, height, color, radius) {
            return false;
        }
        active && !window.building
    };
    if redraw {
        render_window_area(owner, id, Rect::new(x, y, width, height));
    }
    true
}

pub fn draw_window_text(
    owner: u64,
    id: u32,
    x: usize,
    y: usize,
    text: &[u8],
    color: (u8, u8, u8),
    style: u8,
) -> bool {
    let (redraw, damage_width, damage_height) = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id && window.owner == owner)
        else {
            return false;
        };
        let previous = window.drawing.texts
            .iter()
            .find(|command| command.x == x && command.y == y);
        let previous_length = previous.map_or(0, |command| command.length);
        let symbol = style >= 5 || previous.is_some_and(|command| command.style >= 5);
        if !window.add_styled_text(x, y, text, color, style) {
            return false;
        }
        (
            active && !window.building,
            previous_length
                .max(text.len())
                .saturating_mul(TERMINAL_CELL_WIDTH)
                .max(if symbol { 60 } else { 0 }),
            if symbol { 60 } else { 8 },
        )
    };
    if redraw {
        render_window_area(owner, id, Rect::new(x, y, damage_width, damage_height));
    }
    true
}

pub fn draw_window_text_block(
    owner: u64,
    id: u32,
    x: usize,
    y: usize,
    text: &[u8],
    color: (u8, u8, u8),
) -> bool {
    let mut lines = [(0usize, 0usize); MAX_TEXT_BATCH];
    let mut line_count = 0;
    let mut line_start = 0;
    for (index, byte) in text.iter().enumerate() {
        if *byte == b'\n' {
            if line_count == MAX_TEXT_BATCH || index - line_start > MAX_TEXT_BYTES {
                return false;
            }
            lines[line_count] = (line_start, index);
            line_count += 1;
            line_start = index + 1;
        }
    }
    if line_start < text.len() {
        if line_count == MAX_TEXT_BATCH || text.len() - line_start > MAX_TEXT_BYTES {
            return false;
        }
        lines[line_count] = (line_start, text.len());
        line_count += 1;
    }
    if line_count == 0 {
        return false;
    }

    let (redraw, damage_width) = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id && window.owner == owner)
        else {
            return false;
        };

        let mut missing_lines = 0;
        let mut damage_width = 0;
        for (row, (start, end)) in lines[..line_count].iter().copied().enumerate() {
            let line_length = (end - start).max(1);
            let line_y = y.saturating_add(row.saturating_mul(TEXT_BLOCK_LINE_HEIGHT));
            if x.saturating_add(line_length.saturating_mul(TERMINAL_CELL_WIDTH)) > window.width
                || line_y.saturating_add(8) > window.height
            {
                return false;
            }
            let previous_length = window.drawing.texts
                .iter()
                .find(|command| command.x == x && command.y == line_y)
                .map_or_else(
                    || {
                        missing_lines += 1;
                        0
                    },
                    |command| command.length,
                );
            damage_width = damage_width.max(
                previous_length
                    .max(line_length)
                    .saturating_mul(TERMINAL_CELL_WIDTH),
            );
        }
        if window.drawing.texts.len() + missing_lines > MAX_WINDOW_TEXT {
            return false;
        }

        for (row, (start, end)) in lines[..line_count].iter().copied().enumerate() {
            let line_y = y.saturating_add(row.saturating_mul(TEXT_BLOCK_LINE_HEIGHT));
            let line = if start == end {
                &b" "[..]
            } else {
                &text[start..end]
            };
            if !window.add_text(x, line_y, line, color) {
                return false;
            }
        }
        (active && !window.building, damage_width)
    };
    if redraw {
        let damage_height = (line_count - 1)
            .saturating_mul(TEXT_BLOCK_LINE_HEIGHT)
            .saturating_add(8);
        render_window_area(owner, id, Rect::new(x, y, damage_width, damage_height));
    }
    true
}

pub fn draw_window_text_rows(owner: u64, id: u32, rows: &[GuiTextRow]) -> bool {
    if rows.is_empty() || rows.len() > MAX_TEXT_BATCH {
        return false;
    }

    let (redraw, damage) = {
        let mut gui = state().lock();
        let active = gui.active;
        let Some(window) = gui
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id && window.owner == owner)
        else {
            return false;
        };

        let mut missing_rows = 0;
        let mut damage_left = usize::MAX;
        let mut damage_top = usize::MAX;
        let mut damage_right = 0;
        let mut damage_bottom = 0;
        for (index, row) in rows.iter().enumerate() {
            let (Ok(x), Ok(y), Ok(length)) = (
                usize::try_from(row.x),
                usize::try_from(row.y),
                usize::try_from(row.length),
            ) else {
                return false;
            };
            if length == 0
                || length > MAX_TEXT_BYTES
                || row.color > 0x00ff_ffff
                || x.saturating_add(length.saturating_mul(TERMINAL_CELL_WIDTH)) > window.width
                || y.saturating_add(8) > window.height
            {
                return false;
            }

            let position_exists = window.drawing.texts
                .iter()
                .any(|text| text.x == x && text.y == y)
                || rows[..index]
                    .iter()
                    .any(|previous| previous.x == row.x && previous.y == row.y);
            if !position_exists {
                missing_rows += 1;
            }
            let previous_length = window.drawing.texts
                .iter()
                .find(|text| text.x == x && text.y == y)
                .map_or(0, |text| text.length);
            let width = previous_length
                .max(length)
                .saturating_mul(TERMINAL_CELL_WIDTH);
            damage_left = damage_left.min(x);
            damage_top = damage_top.min(y);
            damage_right = damage_right.max(x.saturating_add(width));
            damage_bottom = damage_bottom.max(y.saturating_add(8));
        }
        if window.drawing.texts.len() + missing_rows > MAX_WINDOW_TEXT {
            return false;
        }

        for row in rows {
            let x = row.x as usize;
            let y = row.y as usize;
            let length = row.length as usize;
            let color = (
                ((row.color >> 16) & 0xff) as u8,
                ((row.color >> 8) & 0xff) as u8,
                (row.color & 0xff) as u8,
            );
            if !window.add_text(x, y, &row.text[..length], color) {
                return false;
            }
        }
        (
            active && !window.building,
            Rect::new(
                damage_left,
                damage_top,
                damage_right.saturating_sub(damage_left),
                damage_bottom.saturating_sub(damage_top),
            ),
        )
    };
    if redraw {
        render_window_area(owner, id, damage);
    }
    true
}

pub fn window_is_owned_by(owner: u64, window_id: u32) -> bool {
    state()
        .lock()
        .windows
        .iter()
        .any(|window| window.visible && window.id == window_id && window.owner == owner)
}

/// Retain a clipped pixel update for the next compositor frame.
pub fn present_user_surface(
    owner: u64,
    window_id: u32,
    surface_width: usize,
    surface_height: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    copy_rows: impl FnMut(usize, usize, usize, &mut [u8]) -> Result<(), ()>,
) -> Result<Option<(usize, usize, usize, usize)>, PresentSurfaceError> {
    renderer::present_user_surface(
        owner,
        window_id,
        surface_width,
        surface_height,
        Rect::new(x, y, width, height),
        copy_rows,
    )
}

pub fn show_desktop() {
    enable();
    let gui = state().lock();
    if !gui.windows.iter().any(|window| window.visible) {
        drop(gui);
        let _ = create_window(0, 48, 96, 280, 180, b"Terminal");
        let _ = create_window(0, 360, 96, 280, 180, b"System");
    } else {
        drop(gui);
    }
    render_desktop();
}

#[cfg(test)]
mod tests {
    use super::window_manager::GuiState;
    use super::*;

    #[test_case]
    fn text_block_updates_rows_and_replaces_cleared_lines() {
        let owner = u64::MAX - 7;
        let id = u32::MAX - 7;
        let (slot, previous_window, previous_active) = {
            let mut gui = state().lock();
            let slot = 0;
            let previous_window = gui.windows[slot].clone();
            let previous_active = gui.active;
            let mut window = Window::empty();
            window.id = id;
            window.owner = owner;
            window.width = 900;
            window.height = 590;
            window.visible = true;
            gui.windows[slot] = window;
            gui.active = false;
            (slot, previous_window, previous_active)
        };

        assert!(draw_window_text_block(
            owner,
            id,
            16,
            74,
            b"previous row\nold line\nlast line\n",
            (1, 2, 3),
        ));
        assert!(draw_window_text_block(
            owner,
            id,
            16,
            74,
            b"new\n\nlast\n",
            (4, 5, 6),
        ));

        {
            let gui = state().lock();
            let window = &gui.windows[slot];
            assert_eq!(window.drawing.texts.len(), 3);
            assert_eq!(&window.drawing.texts[0].bytes[..window.drawing.texts[0].length], b"new");
            assert_eq!(&window.drawing.texts[1].bytes[..window.drawing.texts[1].length], b" ");
            assert_eq!(&window.drawing.texts[2].bytes[..window.drawing.texts[2].length], b"last");
        }

        let mut gui = state().lock();
        gui.windows[slot] = previous_window;
        gui.active = previous_active;
    }

    #[test_case]
    fn mouse_cursor_updates_when_no_window_is_visible() {
        let (
            previous_active,
            previous_cursor,
            previous_buttons,
            previous_focus,
            previous_launcher_open,
            previous_dragging,
            previous_resizing,
            previous_visibility,
            previous_minimized,
        ) = {
            let mut gui = state().lock();
            let previous_visibility: [bool; MAX_WINDOWS] =
                core::array::from_fn(|index| gui.windows[index].visible);
            let previous_minimized: [bool; MAX_WINDOWS] =
                core::array::from_fn(|index| gui.windows[index].minimized);
            let previous = (
                gui.active,
                gui.cursor,
                gui.mouse_buttons,
                gui.focused,
                gui.launcher_open,
                gui.dragging,
                gui.resizing,
                previous_visibility,
                previous_minimized,
            );
            gui.active = true;
            gui.mouse_buttons = 0;
            gui.focused = None;
            gui.launcher_open = false;
            gui.dragging = None;
            gui.resizing = None;
            for window in &mut gui.windows {
                window.visible = false;
                window.minimized = false;
            }
            previous
        };

        events::push_mouse(10, 10, 0, 0);
        assert_eq!(state().lock().cursor, (10, 10));
        events::push_mouse(previous_cursor.0, previous_cursor.1, 0, 0);

        {
            let mut gui = state().lock();
            gui.active = previous_active;
            gui.cursor = previous_cursor;
            gui.mouse_buttons = previous_buttons;
            gui.focused = previous_focus;
            gui.launcher_open = previous_launcher_open;
            gui.dragging = previous_dragging;
            gui.resizing = previous_resizing;
            for index in 0..MAX_WINDOWS {
                gui.windows[index].visible = previous_visibility[index];
                gui.windows[index].minimized = previous_minimized[index];
            }
        }
        if previous_active {
            render_desktop();
        }
    }

    #[test_case]
    fn event_queue_is_fifo_and_bounded() {
        let mut state = GuiState::new();
        state.active = true;
        for byte in 0..EVENT_CAPACITY as u8 {
            state.push_event(0, GuiEvent::Key(byte));
        }
        state.push_event(0, GuiEvent::Key(0xff));
        for byte in 0..EVENT_CAPACITY as u8 {
            assert_eq!(state.pop_event(0), Some(GuiEvent::Key(byte)));
        }
        assert_eq!(state.pop_event(0), None);
    }

    #[test_case]
    fn resize_keeps_latest_geometry_and_replaces_retained_layout() {
        let mut state = GuiState::new();
        state.windows[0].visible = true;
        state.windows[0].owner = 42;
        state.windows[0].id = 10;
        state.windows[0].height = 200;
        for width in 200..400 {
            state.windows[0].width = width;
            state.windows[0].notify_resize();
        }
        assert_eq!(state.pop_event(42), Some(GuiEvent::Resized {
            width: 399, height: 200,
        }));
        assert_eq!(state.pop_event(42), None);
        let window = &mut state.windows[0];
        assert!(window.add_text(10, 48, b"old", (1, 2, 3)));
        assert!(window.add_rect(4, 44, 8, 8, (1, 2, 3)));
        assert!(window.add_rect(0, 40, 399, 160, (0, 0, 0)));
        assert_eq!((window.drawing.texts.len(), window.drawing.rect_count), (0, 0));
        assert_eq!(window.displayed().background, Some((0, 0, 0)));
    }

    #[test_case]
    fn event_queue_does_not_cross_owner_boundaries() {
        let mut state = GuiState::new();
        state.push_event(7, GuiEvent::Key(b'a'));
        state.push_event(8, GuiEvent::Key(b'b'));
        assert_eq!(state.pop_event(8), Some(GuiEvent::Key(b'b')));
        assert_eq!(state.pop_event(7), Some(GuiEvent::Key(b'a')));
    }

    #[test_case]
    fn terminal_keys_are_isolated_and_only_read_while_focused() {
        let mut state = GuiState::new();
        state.active = true;
        for (slot, id, owner) in [(0, 10, 7), (1, 11, 8)] {
            let mut window = Window::empty();
            window.id = id;
            window.owner = owner;
            window.visible = true;
            window.enable_terminal().unwrap();
            state.windows[slot] = window;
        }

        state.focused = Some(10);
        assert!(state.push_focused_key(b'a'));
        state.focused = Some(11);
        assert!(state.push_focused_key(b'b'));
        assert_eq!(state.pop_focused_terminal_key(7), None);
        assert_eq!(state.pop_focused_terminal_key(8), Some(b'b'));
        state.focused = Some(10);
        assert_eq!(state.pop_focused_terminal_key(7), Some(b'a'));
        assert_eq!(state.pop_focused_terminal_key(7), None);
        state.focused = None;
        assert!(state.push_focused_key(b'c'));
        state.focused = Some(10);
        assert_eq!(state.pop_focused_terminal_key(7), None);
    }

    #[test_case]
    fn dock_shortcut_hitboxes_match_the_centered_dock() {
        use super::events::{DockAction, dock_action_at};
        let dock = bottom_dock_bounds(1920, 1080);
        assert_eq!(dock, ((1920 - DOCK_WIDTH) / 2, 1008, DOCK_WIDTH, 56));
        let actions = [
            DockAction::Terminal,
            DockAction::Edit,
            DockAction::Info,
            DockAction::Calculator,
            DockAction::Files,
            DockAction::Settings,
        ];
        for (index, action) in actions.into_iter().enumerate() {
            let button = dock_button_bounds(index, dock);
            assert_eq!(
                dock_action_at(
                    (button.0 + button.2 / 2) as i32,
                    (button.1 + button.3 / 2) as i32,
                    1920,
                    1080,
                ),
                Some(action)
            );
        }
        assert_eq!(dock_action_at(0, 0, 1920, 1080), None);
    }

    #[test_case]
    fn live_clock_formats_ticks_as_twenty_four_hour_time() {
        let mut clock = [0; 8];
        renderer::format_clock_seconds(&mut clock, 123);
        assert_eq!(&clock, b"00:02:03");
        renderer::format_clock_seconds(&mut clock, 24 * 60 * 60);
        assert_eq!(&clock, b"00:00:00");
    }


    #[test_case]
    fn terminal_key_buffer_queues_shortcuts_atomically() {
        let mut buffer = TerminalKeyBuffer::new();
        assert!(buffer.push_bytes(b"info\n"));
        assert_eq!(buffer.length, 5);
        assert!(buffer.push_bytes(&[b'x'; KEY_BUFFER_CAPACITY - 5]));
        assert!(!buffer.push_bytes(b"edit "));
        assert_eq!(buffer.length, KEY_BUFFER_CAPACITY);
    }

    #[test_case]
    fn z_order_raises_a_window_without_duplicates() {
        let mut state = GuiState::new();
        state.raise_window(2);
        assert_eq!(state.z_order, [0, 1, 3, 4, 5, 6, 7, 2]);
        state.raise_window(2);
        assert_eq!(state.z_order, [0, 1, 3, 4, 5, 6, 7, 2]);
        state.raise_window(0);
        assert_eq!(state.z_order, [1, 3, 4, 5, 6, 7, 2, 0]);
    }

    #[test_case]
    fn alt_tab_cycles_visible_windows_in_z_order() {
        let mut state = GuiState::new();
        for (slot, id) in [(0, 10), (1, 11), (2, 12)] {
            let mut window = Window::empty();
            window.id = id;
            window.visible = true;
            state.windows[slot] = window;
        }
        state.focused = Some(10);

        assert!(state.cycle_focus(false));
        assert_eq!(state.focused, Some(11));
        assert!(state.cycle_focus(true));
        assert_eq!(state.focused, Some(12));

        state.windows[1].visible = false;
        assert!(state.cycle_focus(false));
        assert_eq!(state.focused, Some(10));
    }

    #[test_case]
    fn window_minimize_and_maximize_preserve_restorable_state() {
        let mut state = GuiState::new();
        let mut window = Window::empty();
        window.id = 10;
        window.owner = 7;
        window.visible = true;
        window.x = 40;
        window.y = 50;
        window.width = 300;
        window.height = 200;
        state.windows[0] = window;
        state.focused = Some(10);

        assert!(state.minimize_window(10));
        assert!(!state.windows[0].visible);
        assert!(state.windows[0].minimized);
        assert_eq!(state.focused, None);

        state.windows[0].visible = true;
        state.windows[0].minimized = false;
        assert_eq!(
            state.toggle_maximized(10, 1280, 736),
            Some(((40, 50, 300, 200), (8, 40, 1264, 688)))
        );
        assert!(state.windows[0].maximized);
        assert_eq!(state.pop_event(8), None);
        assert_eq!(state.pop_event(7), Some(GuiEvent::Resized {
            width: 1264, height: 688,
        }));
        assert_eq!(
            state.toggle_maximized(10, 1280, 736),
            Some(((8, 40, 1264, 688), (40, 50, 300, 200)))
        );
        assert!(!state.windows[0].maximized);
        assert_eq!(state.pop_event(7), Some(GuiEvent::Resized {
            width: 300, height: 200,
        }));
    }

    #[test_case]
    fn bottom_taskbar_hitboxes_follow_visible_and_minimized_windows() {
        let mut state = GuiState::new();
        for (slot, id, title, minimized) in [
            (0, 10, b"Shell".as_slice(), false),
            (1, 11, b"Shell".as_slice(), true),
            (2, 12, b"Calculator".as_slice(), false),
        ] {
            let mut window = Window::empty();
            window.id = id;
            window.title_length = title.len();
            window.title[..title.len()].copy_from_slice(title);
            window.visible = !minimized;
            window.minimized = minimized;
            state.windows[slot] = window;
        }
        state.focused = Some(10);

        let shell_summary = window_manager::dock_app_summary(&state, 0);
        assert_eq!(shell_summary.open_count, 2);
        assert!(shell_summary.has_visible);
        assert!(shell_summary.has_focused);
        assert_eq!(window_manager::dock_app_summary(&state, 3).open_count, 1);

        state.switcher = Some(window_manager::WindowSwitcher::DockApp(0));
        let bounds = window_manager::window_switcher_bounds(&state, 1280, 800).unwrap();
        assert_eq!(
            window_manager::switcher_item_at(
                &state,
                bounds.0 as i32 + 12,
                bounds.1 as i32 + 10,
                1280,
                800
            ),
            Some(window_manager::SwitcherItem::Window(10))
        );
        assert_eq!(
            window_manager::switcher_item_at(
                &state,
                bounds.0 as i32 + 12,
                bounds.1 as i32 + 10 + SWITCHER_ROW_HEIGHT as i32,
                1280,
                800,
            ),
            Some(window_manager::SwitcherItem::Window(11))
        );
        assert_eq!(
            window_manager::switcher_item_at(
                &state,
                bounds.0 as i32 + 12,
                bounds.1 as i32 + 10 + (SWITCHER_ROW_HEIGHT * 2) as i32,
                1280,
                800,
            ),
            Some(window_manager::SwitcherItem::Launch(0))
        );
        assert_eq!(
            window_manager::switcher_item_at(&state, 0, 0, 1280, 800),
            None
        );
    }

    #[test_case]
    fn cpu_usage_toggle_and_top_bar_status_rects_work() {
        let mut state = GuiState::new();
        assert!(state.show_cpu_usage);
        assert!(!state.toggle_cpu_usage());
        assert!(state.toggle_cpu_usage());

        let cpu = top_bar_cpu_rect(1280);
        let clock_with_cpu = top_bar_clock_rect(1280, true);
        let clock_without_cpu = top_bar_clock_rect(1280, false);
        assert!(clock_with_cpu.0 + clock_with_cpu.2 <= cpu.0);
        assert!(clock_without_cpu.0 > clock_with_cpu.0);
    }

    #[test_case]
    fn window_control_bounds_are_spaced_and_inside_the_header() {
        let minimize = window_control_bounds(300, 0).unwrap();
        let maximize = window_control_bounds(300, 1).unwrap();
        let close = window_control_bounds(300, 2).unwrap();
        assert_eq!(minimize, (222, 9, 18, 18));
        assert_eq!(maximize, (246, 9, 18, 18));
        assert_eq!(close, (270, 9, 18, 18));
        assert!(window_control_bounds(60, 0).is_none());
    }

    #[test_case]
    fn inverse_mouse_setting_reverses_the_wheel_delta() {
        let mut state = GuiState::new();
        assert_eq!(state.scroll_delta(2), 2);
        assert!(state.toggle_mouse_inverse());
        assert_eq!(state.scroll_delta(2), -2);
        assert!(!state.toggle_mouse_inverse());
        assert_eq!(state.scroll_delta(i32::MIN), i32::MIN);
    }

    #[test_case]
    fn window_rects_are_bounded_and_limited() {
        let mut window = Window::empty();
        window.width = 20;
        window.height = 10;
        assert!(window.add_rect(2, 3, 5, 4, (1, 2, 3)));
        assert!(!window.add_rect(18, 3, 3, 2, (1, 2, 3)));
        assert!(!window.add_rect(2, 3, 0, 2, (1, 2, 3)));
        for index in 0..MAX_WINDOW_RECTS - 1 {
            assert!(window.add_rect(index % 20, index / 20, 1, 1, (1, 2, 3)));
        }
        assert_eq!(window.drawing.rect_count, MAX_WINDOW_RECTS);
        assert!(window.add_rect(2, 3, 5, 4, (4, 5, 6)));
        assert_eq!(window.drawing.rect_count, MAX_WINDOW_RECTS);
        assert!(!window.add_rect(19, 9, 1, 1, (1, 2, 3)));
    }

    #[test_case]
    fn window_text_is_bounded_and_limited() {
        let mut window = Window::empty();
        window.width = 64;
        window.height = 16;
        assert!(window.add_text(0, 0, b"hello", (1, 2, 3)));
        assert!(!window.add_text(25, 0, b"hello", (1, 2, 3)));
        assert!(!window.add_text(0, 9, b"hello", (1, 2, 3)));
        assert!(!window.add_text(0, 0, b"", (1, 2, 3)));
        window.width = MAX_WINDOW_TEXT + 16;
        for x in 1..MAX_WINDOW_TEXT {
            assert!(window.add_text(x, 0, b"x", (1, 2, 3)));
        }
        assert!(!window.add_text(MAX_WINDOW_TEXT, 0, b"x", (1, 2, 3)));
    }

    #[test_case]
    fn batched_window_text_updates_multiple_rows_together() {
        let saved = {
            let mut gui = state().lock();
            let saved = (gui.windows[0].clone(), gui.active);
            let mut window = Window::empty();
            window.id = 91;
            window.owner = 17;
            window.visible = true;
            window.width = 200;
            window.height = 120;
            gui.windows[0] = window;
            gui.active = false;
            saved
        };
        let mut first = GuiTextRow::EMPTY;
        first.x = 8;
        first.y = 48;
        first.color = 0x00ff_0000;
        first.length = 3;
        first.text[..3].copy_from_slice(b"one");
        let mut second = GuiTextRow::EMPTY;
        second.x = 8;
        second.y = 63;
        second.color = 0x0000_ff00;
        second.length = 3;
        second.text[..3].copy_from_slice(b"two");

        assert!(draw_window_text_rows(17, 91, &[first, second]));
        {
            let gui = state().lock();
            let window = &gui.windows[0];
            assert_eq!(window.drawing.texts.len(), 2);
            assert_eq!(&window.drawing.texts[0].bytes[..3], b"one");
            assert_eq!(&window.drawing.texts[1].bytes[..3], b"two");
        }

        let invalid = GuiTextRow {
            length: 65,
            ..first
        };
        assert!(!draw_window_text_rows(17, 91, &[invalid]));
        let mut gui = state().lock();
        gui.windows[0] = saved.0;
        gui.active = saved.1;
    }

    #[test_case]
    fn terminal_buffer_wraps_at_eighty_columns() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        let full_line = [b'x'; TERMINAL_COLUMNS];
        buffer.append(&full_line);
        buffer.append(b"y");
        assert_eq!(buffer.line_count, 2);
        assert_eq!(buffer.line(0), &full_line);
        assert_eq!(buffer.line(1), b"y");
    }

    #[test_case]
    fn terminal_buffer_preserves_foreground_color_per_line() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        buffer.append(b"old\n");
        buffer.set_foreground((255, 0, 0));
        buffer.append(b"new");

        let old_line = &buffer.lines[buffer.first_line];
        let new_line = &buffer.lines[(buffer.first_line + 1) % TERMINAL_ROWS];
        let default = (u32::from(DEFAULT_TERMINAL_TEXT.0) << 16)
            | (u32::from(DEFAULT_TERMINAL_TEXT.1) << 8)
            | u32::from(DEFAULT_TERMINAL_TEXT.2);
        assert_eq!(&old_line.bytes[..3], b"old");
        assert_eq!(old_line.color, default);
        assert_eq!(&new_line.bytes[..3], b"new");
        assert_eq!(new_line.color, 0x00ff_0000);
    }

    #[test_case]
    fn terminal_buffer_scrolls_off_the_oldest_line() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        for line in 0..=TERMINAL_ROWS {
            buffer.append(&[b'0' + (line % 10) as u8]);
            buffer.append(b"\n");
        }
        assert_eq!(buffer.line_count, TERMINAL_ROWS);
        assert_eq!(buffer.line(0), b"2");
    }

    #[test_case]
    fn terminal_scrollback_is_bounded_by_visible_history() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        for _ in 0..10 {
            buffer.append(b"line\n");
        }
        assert!(buffer.scroll(3, 4));
        assert_eq!(buffer.scrollback_offset, 3);
        assert!(buffer.scroll(i32::MAX, 4));
        assert_eq!(buffer.scrollback_offset, buffer.line_count - 4);
        assert!(buffer.scroll(i32::MIN, 4));
        assert_eq!(buffer.scrollback_offset, 0);
        assert!(!buffer.scroll(-1, 4));
    }

    #[test_case]
    fn terminal_input_redraw_preserves_its_prompt_and_cursor() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        buffer.append(b"leafos:/> ");
        buffer.begin_input();
        buffer.redraw_input(b"echo", 2);
        assert_eq!(buffer.line(0), b"leafos:/> echo");
        assert_eq!(buffer.input_cursor, Some((0, 12)));
        buffer.redraw_input(b"help", 4);
        assert_eq!(buffer.line(0), b"leafos:/> help");
    }

    #[test_case]
    fn terminal_batch_coalesces_dirty_rows_and_full_scroll_damage() {
        let mut buffer = TerminalBuffer::try_new().unwrap();
        buffer.record_pending_damage((2, 3), false);
        buffer.record_pending_damage((7, 9), false);
        assert_eq!(buffer.take_pending_damage(), Some(Some((2, 9))));

        buffer.record_pending_damage((1, 1), false);
        buffer.record_pending_damage((0, TERMINAL_ROWS - 1), true);
        assert_eq!(buffer.take_pending_damage(), Some(None));
        assert_eq!(buffer.take_pending_damage(), None);
    }

    #[test_case]
    fn removing_owner_events_preserves_other_clients() {
        let mut state = GuiState::new();
        state.push_event(7, GuiEvent::Key(b'a'));
        state.push_event(8, GuiEvent::Key(b'b'));
        state.push_event(7, GuiEvent::Key(b'c'));
        state.remove_owner_events(7);
        assert_eq!(state.pop_event(7), None);
        assert_eq!(state.pop_event(8), Some(GuiEvent::Key(b'b')));
    }

    #[test_case]
    fn drawing_text_again_at_the_same_position_replaces_it() {
        let mut window = Window::empty();
        window.width = 64;
        window.height = 16;

        assert!(window.add_text(4, 4, b"12345", (255, 255, 255)));
        assert!(window.add_text(4, 4, b"9", (80, 190, 160)));
        assert_eq!(window.drawing.texts.len(), 1);
        assert_eq!(window.drawing.texts[0].length, 1);
        assert_eq!(window.drawing.texts[0].bytes[0], b'9');
        assert_eq!(window.drawing.texts[0].color, (80, 190, 160));
    }
}
