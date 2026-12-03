//! Public GUI facade. Existing callers continue to use `crate::gui::*` while
//! window management, events, widgets, and compositing live in their own modules.

use backend as framebuffer;

mod compositor;
mod backend;
mod events;
mod renderer;
mod widgets;
mod window_manager;

pub use events::GuiEvent;
pub use renderer::refresh_top_bar_if_due;
pub use window_manager::Window;

use compositor::{Compositor, DamageBatch, Rect, Surface, MAX_DAMAGE_RECTS};
use renderer::{remove_cursor, render_desktop, render_terminal_rows, render_window_area};
use widgets::{TerminalBuffer, TerminalKeyBuffer};
use window_manager::state;

const MAX_WINDOWS: usize = 8;
const EVENT_CAPACITY: usize = 64;
const MAX_WINDOW_RECTS: usize = 32;
const MAX_WINDOW_TEXT: usize = 16;
const MAX_TEXT_BYTES: usize = 64;
const TERMINAL_ROWS: usize = 256;
const TERMINAL_COLUMNS: usize = 80;
const TERMINAL_CELL_WIDTH: usize = 9;
const KEY_BUFFER_CAPACITY: usize = 256;
const DEFAULT_TERMINAL_TEXT: (u8, u8, u8) = (220, 235, 245);
const MIN_WINDOW_WIDTH: usize = 200;
const MIN_WINDOW_HEIGHT: usize = 150;
const RESIZE_GRIP_SIZE: usize = 12;
const TERMINAL_LINE_STRIDE: usize = 20;
const DOCK_WIDTH: usize = 400;
const DOCK_HEIGHT: usize = 48;
const DOCK_BOTTOM_OFFSET: usize = 64;
const DOCK_BUTTON_MARGIN: usize = 16;
const DOCK_BUTTON_GAP: usize = 8;

const DESKTOP: (u8, u8, u8) = (18, 30, 48);
const PANEL: (u8, u8, u8) = (28, 44, 68);
const CARD: (u8, u8, u8) = (38, 58, 86);
const DOCK: (u8, u8, u8) = (64, 72, 82);
const DOCK_BUTTON: (u8, u8, u8) = (82, 92, 104);
const ACCENT: (u8, u8, u8) = (80, 190, 160);
const TEXT: (u8, u8, u8) = (235, 245, 255);
const MUTED: (u8, u8, u8) = (160, 180, 200);
const STATUS_BAR_HEIGHT: usize = 32;

pub fn initialize() {
    let _ = state();
    renderer::initialize();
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

pub fn leave() {
    let cursor = {
        let mut gui = state().lock();
        if !gui.active {
            return;
        }
        gui.active = false;
        gui.clear_events();
        gui.mouse_buttons = 0;
        gui.dragging = None;
        gui.resizing = None;
        gui.cursor
    };
    remove_cursor(cursor);
}

fn bottom_dock_bounds(screen_width: usize, screen_height: usize) -> (usize, usize, usize, usize) {
    let width = DOCK_WIDTH.min(screen_width);
    let height = DOCK_HEIGHT.min(screen_height);
    let x = screen_width.saturating_sub(width) / 2;
    let y = screen_height.saturating_sub(DOCK_BOTTOM_OFFSET);
    (x, y, width, height)
}

fn dock_button_bounds(
    index: usize,
    dock: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    let button_width = dock
        .2
        .saturating_sub(DOCK_BUTTON_MARGIN * 2 + DOCK_BUTTON_GAP * 2)
        / 3;
    let button_height = 32.min(dock.3);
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

pub fn push_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) {
    events::push_mouse(x, y, buttons, wheel_delta);
}

pub fn toggle_mouse_inverse() -> bool {
    events::toggle_mouse_inverse()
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
    let mut window = Window::empty();
    window.id = gui.next_window_id;
    window.owner = owner;
    gui.next_window_id = gui.next_window_id.wrapping_add(1).max(1);
    window.x = x;
    window.y = y;
    window.width = width;
    window.height = height;
    window.title_length = title.len().min(window.title.len());
    window.title[..window.title_length].copy_from_slice(&title[..window.title_length]);
    window.visible = true;
    window.minimized = false;
    window.mark_dirty();
    gui.windows[slot] = window;
    gui.raise_window(slot);
    Some(window.id)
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
    render_desktop();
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
            let mut window = Window::empty();
            window.id = gui.next_window_id;
            window.owner = owner;
            gui.next_window_id = gui.next_window_id.wrapping_add(1).max(1);
            window.x = x;
            window.y = y;
            window.width = width;
            window.height = height;
            window.title[..8].copy_from_slice(b"Terminal");
            window.title_length = 8;
            window.visible = true;
            window.minimized = false;
            window.terminal = true;
            window.mark_dirty();
            gui.windows[slot] = window;
            gui.raise_window(slot);
            window.id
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
    if gui.terminal_batch_owner.is_some_and(|batch_owner| batch_owner != owner) {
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
        window.terminal_buffer = TerminalBuffer::new();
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
        window.terminal_buffer.redraw_input(bytes, cursor.min(bytes.len()));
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
        *buffer = TerminalBuffer::new();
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

pub fn draw_window_rect(
    owner: u64,
    id: u32,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    color: (u8, u8, u8),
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
        if !window.add_rect(x, y, width, height, color) {
            return false;
        }
        active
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
        if !window.add_text(x, y, text, color) {
            return false;
        }
        active
    };
    if redraw {
        render_window_area(
            owner,
            id,
            Rect::new(x, y, text.len().saturating_mul(TERMINAL_CELL_WIDTH), 8),
        );
    }
    true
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
    use super::*;
    use super::window_manager::GuiState;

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
            window.terminal = true;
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
        use super::events::{dock_action_at, DockAction};
        let dock = bottom_dock_bounds(1920, 1080);
        assert_eq!(dock, (760, 1016, 400, 48));
        let actions = [DockAction::Terminal, DockAction::Edit, DockAction::Info];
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
        renderer::format_clock(&mut clock, 12_345);
        assert_eq!(&clock, b"00:02:03");
        renderer::format_clock(&mut clock, 24 * 60 * 60 * crate::timer::TICKS_PER_SECOND);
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
        assert_eq!(
            state.toggle_maximized(10, 1280, 736),
            Some(((8, 40, 1264, 688), (40, 50, 300, 200)))
        );
        assert!(!state.windows[0].maximized);
    }

    #[test_case]
    fn taskbar_hitboxes_follow_visible_and_minimized_windows() {
        let mut state = GuiState::new();
        for (slot, id, minimized) in [(0, 10, false), (1, 11, true)] {
            let mut window = Window::empty();
            window.id = id;
            window.visible = !minimized;
            window.minimized = minimized;
            state.windows[slot] = window;
        }

        assert_eq!(
            window_manager::taskbar_window_at(&state, 190, 12, 1280),
            Some(10)
        );
        assert_eq!(
            window_manager::taskbar_window_at(&state, 290, 12, 1280),
            Some(11)
        );
        assert_eq!(
            window_manager::taskbar_window_at(&state, 278, 12, 1280),
            None
        );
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
        for _ in 1..MAX_WINDOW_RECTS {
            assert!(window.add_rect(0, 0, 1, 1, (1, 2, 3)));
        }
        assert!(!window.add_rect(0, 0, 1, 1, (1, 2, 3)));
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
        for _ in 1..MAX_WINDOW_TEXT {
            assert!(window.add_text(0, 0, b"x", (1, 2, 3)));
        }
        assert!(!window.add_text(0, 0, b"x", (1, 2, 3)));
    }

    #[test_case]
    fn terminal_buffer_wraps_at_eighty_columns() {
        let mut buffer = TerminalBuffer::new();
        let full_line = [b'x'; TERMINAL_COLUMNS];
        buffer.append(&full_line);
        buffer.append(b"y");
        assert_eq!(buffer.line_count, 2);
        assert_eq!(buffer.line(0), &full_line);
        assert_eq!(buffer.line(1), b"y");
    }

    #[test_case]
    fn terminal_buffer_preserves_foreground_color_per_line() {
        let mut buffer = TerminalBuffer::new();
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
        let mut buffer = TerminalBuffer::new();
        for line in 0..=TERMINAL_ROWS {
            buffer.append(&[b'0' + (line % 10) as u8]);
            buffer.append(b"\n");
        }
        assert_eq!(buffer.line_count, TERMINAL_ROWS);
        assert_eq!(buffer.line(0), b"2");
    }

    #[test_case]
    fn terminal_scrollback_is_bounded_by_visible_history() {
        let mut buffer = TerminalBuffer::new();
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
        let mut buffer = TerminalBuffer::new();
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
        let mut buffer = TerminalBuffer::new();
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
}
