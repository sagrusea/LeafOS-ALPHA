use super::wallpaper_manager::WallpaperPreset;
use super::events::EventQueue;
use super::widgets::{TerminalBuffer, TerminalKeyBuffer, WindowRect, WindowText};
use super::{
    GuiEvent, LAUNCHER_TRIGGER_WIDTH, MAX_TEXT_BYTES, MAX_WINDOW_RECTS, MAX_WINDOW_TEXT,
    MAX_WINDOWS, STATUS_BAR_HEIGHT, SWITCHER_DOCK_GAP, SWITCHER_PADDING_BOTTOM,
    SWITCHER_PADDING_TOP, SWITCHER_ROW_HEIGHT, SWITCHER_WIDTH, TERMINAL_CELL_WIDTH,
    bottom_dock_bounds, dock_button_bounds,
};
use crate::sync::Mutex;
use core::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub id: u32,
    pub owner: u64,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub title: [u8; 32],
    pub title_length: usize,
    pub visible: bool,
    pub(super) minimized: bool,
    pub(super) maximized: bool,
    restore_bounds: Option<(usize, usize, usize, usize)>,
    pub(super) rects: [WindowRect; MAX_WINDOW_RECTS],
    pub(super) rect_count: usize,
    pub(super) texts: [WindowText; MAX_WINDOW_TEXT],
    pub(super) text_count: usize,
    pub(super) terminal: bool,
    pub(super) terminal_buffer: TerminalBuffer,
    pub(super) key_buffer: TerminalKeyBuffer,
    pub(super) revision: u64,
}

impl Window {
    pub(super) fn mark_dirty(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn reset(&mut self) {
        self.id = 0;
        self.owner = 0;
        self.x = 0;
        self.y = 0;
        self.width = 0;
        self.height = 0;
        self.title.fill(0);
        self.title_length = 0;
        self.visible = false;
        self.minimized = false;
        self.maximized = false;
        self.restore_bounds = None;
        self.rects.fill(WindowRect::EMPTY);
        self.rect_count = 0;
        self.texts.fill(WindowText::EMPTY);
        self.text_count = 0;
        self.terminal = false;
        self.terminal_buffer.reset();
        self.key_buffer.bytes.fill(0);
        self.key_buffer.head = 0;
        self.key_buffer.length = 0;
        self.revision = 1;
    }

    pub(super) const fn empty() -> Self {
        Self {
            id: 0,
            owner: 0,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            title: [0; 32],
            title_length: 0,
            visible: false,
            minimized: false,
            maximized: false,
            restore_bounds: None,
            rects: [WindowRect::EMPTY; MAX_WINDOW_RECTS],
            rect_count: 0,
            texts: [WindowText::EMPTY; MAX_WINDOW_TEXT],
            text_count: 0,
            terminal: false,
            terminal_buffer: TerminalBuffer::new(),
            key_buffer: TerminalKeyBuffer::new(),
            revision: 1,
        }
    }

    pub(super) fn add_rect(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        color: (u8, u8, u8),
    ) -> bool {
        if width == 0
            || height == 0
            || x.saturating_add(width) > self.width
            || y.saturating_add(height) > self.height
        {
            return false;
        }
        let rect = WindowRect {
            x,
            y,
            width,
            height,
            color,
        };
        if let Some(index) = self.rects[..self.rect_count].iter().position(|existing| {
            existing.x == x
                && existing.y == y
                && existing.width == width
                && existing.height == height
        }) {
            for next in index + 1..self.rect_count {
                self.rects[next - 1] = self.rects[next];
            }
            self.rects[self.rect_count - 1] = rect;
            self.mark_dirty();
            return true;
        }
        if self.rect_count == MAX_WINDOW_RECTS {
            return false;
        }
        self.rects[self.rect_count] = rect;
        self.rect_count += 1;
        self.mark_dirty();
        true
    }

    pub(super) fn add_text(
        &mut self,
        x: usize,
        y: usize,
        text: &[u8],
        color: (u8, u8, u8),
    ) -> bool {
        let pixel_width = text.len().saturating_mul(TERMINAL_CELL_WIDTH);
        if text.is_empty()
            || text.len() > MAX_TEXT_BYTES
            || x.saturating_add(pixel_width) > self.width
            || y.saturating_add(8) > self.height
        {
            return false;
        }
        if let Some(command) = self.texts[..self.text_count]
            .iter_mut()
            .find(|command| command.x == x && command.y == y)
        {
            command.bytes[..text.len()].copy_from_slice(text);
            command.length = text.len();
            command.color = color;
            self.mark_dirty();
            return true;
        }
        if self.text_count == MAX_WINDOW_TEXT {
            return false;
        }
        let command = &mut self.texts[self.text_count];
        command.x = x;
        command.y = y;
        command.bytes[..text.len()].copy_from_slice(text);
        command.length = text.len();
        command.color = color;
        self.text_count += 1;
        self.mark_dirty();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn redrawing_a_rectangle_reuses_its_slot_and_preserves_draw_order() {
        let mut window = Window::empty();
        window.width = 100;
        window.height = 100;

        assert!(window.add_rect(10, 10, 20, 20, (1, 2, 3)));
        assert!(window.add_rect(15, 15, 10, 10, (4, 5, 6)));
        assert!(window.add_rect(10, 10, 20, 20, (7, 8, 9)));

        assert_eq!(window.rect_count, 2);
        assert_eq!(window.rects[0].color, (4, 5, 6));
        assert_eq!(window.rects[1].color, (7, 8, 9));
    }

    #[test_case]
    fn resetting_a_reused_window_clears_all_retained_state() {
        let mut window = Window::empty();
        window.id = 7;
        window.owner = 3;
        window.width = 100;
        window.height = 100;
        window.visible = true;
        assert!(window.add_rect(10, 10, 20, 20, (1, 2, 3)));
        assert!(window.add_text(4, 4, b"stale", (4, 5, 6)));
        window.terminal_buffer.append(b"old terminal output");
        window.key_buffer.push(b'x');

        window.reset();

        assert_eq!(window, Window::empty());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowSwitcher {
    TopBar,
    DockApp(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwitcherItem {
    Window(u32),
    Launch(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DockAppSummary {
    pub(super) open_count: usize,
    pub(super) has_visible: bool,
    pub(super) has_focused: bool,
    pub(super) single_window_id: Option<u32>,
}

pub(super) fn dock_index_for_title(title: &[u8]) -> usize {
    if title.eq_ignore_ascii_case(b"Terminal") || title.eq_ignore_ascii_case(b"Shell") {
        0
    } else if title.eq_ignore_ascii_case(b"Edit")
        || title.eq_ignore_ascii_case(b"Editor")
        || title.eq_ignore_ascii_case(b"Text editor")
    {
        1
    } else if title.eq_ignore_ascii_case(b"File Explorer") {
        4
    } else if title.eq_ignore_ascii_case(b"Calculator") || title.eq_ignore_ascii_case(b"Calc") {
        3
    } else {
        2
    }
}

pub(super) fn dock_app_summary(gui: &GuiState, dock_index: usize) -> DockAppSummary {
    let mut open_count = 0;
    let mut has_visible = false;
    let mut has_focused = false;
    let mut single_window_id = None;
    for &slot in &gui.z_order {
        let window = &gui.windows[slot];
        if !(window.visible || window.minimized) {
            continue;
        }
        if dock_index_for_title(&window.title[..window.title_length]) != dock_index {
            continue;
        }
        open_count += 1;
        has_visible |= window.visible;
        has_focused |= gui.focused == Some(window.id);
        single_window_id = Some(window.id);
    }
    DockAppSummary {
        open_count,
        has_visible,
        has_focused,
        single_window_id: (open_count == 1).then_some(single_window_id).flatten(),
    }
}

pub(super) fn open_window_count(gui: &GuiState) -> usize {
    gui.z_order
        .iter()
        .filter(|&&slot| {
            let window = &gui.windows[slot];
            window.visible || window.minimized
        })
        .count()
}

pub(super) struct GuiState {
    pub(super) active: bool,
    pub(super) next_window_id: u32,
    pub(super) windows: [Window; MAX_WINDOWS],
    pub(super) z_order: [usize; MAX_WINDOWS],
    pub(super) focused: Option<u32>,
    pub(super) cursor: (i32, i32),
    pub(super) mouse_buttons: u8,
    pub(super) mouse_inverse: bool,
    pub(super) show_cpu_usage: bool,
    pub(super) wallpaper_preset: WallpaperPreset,
    pub(super) launcher_open: bool,
    pub(super) switcher: Option<WindowSwitcher>,
    pub(super) dragging: Option<(u32, i32, i32)>,
    pub(super) resizing: Option<(u32, i32, i32, usize, usize)>,
    pub(super) pending_cursor_old: Option<(i32, i32)>,
    pub(super) pending_full_redraw: bool,
    pub(super) needs_frame: AtomicBool,
    pub(super) terminal_batch_owner: Option<u64>,
    pub(super) terminal_batch_depth: usize,
    pub(super) event_queue: EventQueue,
}

impl GuiState {
    pub(super) const fn new() -> Self {
        Self {
            active: false,
            next_window_id: 1,
            windows: [Window::empty(); MAX_WINDOWS],
            z_order: [0, 1, 2, 3, 4, 5, 6, 7],
            focused: None,
            cursor: (640, 400),
            mouse_buttons: 0,
            mouse_inverse: false,
            show_cpu_usage: true,
            wallpaper_preset: WallpaperPreset::AuroraSlate,
            launcher_open: false,
            switcher: None,
            dragging: None,
            resizing: None,
            pending_cursor_old: None,
            pending_full_redraw: false,
            needs_frame: AtomicBool::new(false),
            terminal_batch_owner: None,
            terminal_batch_depth: 0,
            event_queue: EventQueue::new(),
        }
    }

    pub(super) fn raise_window(&mut self, slot: usize) {
        let Some(position) = self.z_order.iter().position(|&entry| entry == slot) else {
            return;
        };
        for index in position..MAX_WINDOWS - 1 {
            self.z_order[index] = self.z_order[index + 1];
        }
        self.z_order[MAX_WINDOWS - 1] = slot;
    }

    pub(super) fn focus_top_window(&mut self) {
        self.focused = self
            .z_order
            .iter()
            .rev()
            .map(|&slot| &self.windows[slot])
            .find(|window| window.visible)
            .map(|window| window.id);
    }

    pub(super) fn minimize_window(&mut self, id: u32) -> bool {
        let Some(window) = self
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id)
        else {
            return false;
        };
        window.visible = false;
        window.minimized = true;
        if self.focused == Some(id) {
            self.focus_top_window();
        }
        true
    }

    pub(super) fn toggle_maximized(
        &mut self,
        id: u32,
        screen_width: usize,
        dock_top: usize,
    ) -> Option<((usize, usize, usize, usize), (usize, usize, usize, usize))> {
        let window = self
            .windows
            .iter_mut()
            .find(|window| window.visible && window.id == id)?;
        let old_bounds = (window.x, window.y, window.width, window.height);
        if window.maximized {
            let bounds = window.restore_bounds.take()?;
            (window.x, window.y, window.width, window.height) = bounds;
            window.maximized = false;
        } else {
            window.restore_bounds = Some(old_bounds);
            window.x = 8;
            window.y = super::STATUS_BAR_HEIGHT.saturating_add(8);
            window.width = screen_width.saturating_sub(16).max(1);
            window.height = dock_top.saturating_sub(window.y).saturating_sub(8).max(1);
            window.maximized = true;
        }
        window.mark_dirty();
        Some((
            old_bounds,
            (window.x, window.y, window.width, window.height),
        ))
    }

    pub(super) fn cycle_focus(&mut self, reverse: bool) -> bool {
        let current = self.focused.and_then(|id| {
            self.z_order
                .iter()
                .position(|&slot| self.windows[slot].id == id)
        });
        for offset in 1..=MAX_WINDOWS {
            let position = match current {
                Some(position) if reverse => (position + MAX_WINDOWS - offset) % MAX_WINDOWS,
                Some(position) => (position + offset) % MAX_WINDOWS,
                None if reverse => MAX_WINDOWS - offset,
                None => offset - 1,
            };
            let slot = self.z_order[position];
            let window = &self.windows[slot];
            if window.visible && Some(window.id) != self.focused {
                self.focused = Some(window.id);
                self.raise_window(slot);
                return true;
            }
        }
        false
    }

    pub(super) fn toggle_mouse_inverse(&mut self) -> bool {
        self.mouse_inverse = !self.mouse_inverse;
        self.mouse_inverse
    }

    pub(super) fn toggle_cpu_usage(&mut self) -> bool {
        self.show_cpu_usage = !self.show_cpu_usage;
        self.show_cpu_usage
    }

    pub(super) fn cycle_wallpaper_preset(&mut self) -> WallpaperPreset {
        let index = WallpaperPreset::ALL
            .iter()
            .position(|&preset| preset == self.wallpaper_preset)
            .unwrap_or(0);
        let next = WallpaperPreset::ALL[(index + 1) % WallpaperPreset::ALL.len()];
        self.wallpaper_preset = next;
        next
    }

    pub(super) fn scroll_delta(&self, delta: i32) -> i32 {
        if self.mouse_inverse {
            delta.saturating_neg()
        } else {
            delta
        }
    }

    pub(super) fn push_event(&mut self, owner: u64, event: GuiEvent) {
        self.event_queue.push(owner, event);
    }

    pub(super) fn push_click(&mut self, owner: u64, event: GuiEvent) {
        self.event_queue.push_click(owner, event);
    }

    pub(super) fn focused_window_slot(&self) -> Option<usize> {
        let id = self.focused?;
        self.windows
            .iter()
            .position(|window| window.visible && window.id == id)
    }

    pub(super) fn push_focused_key(&mut self, byte: u8) -> bool {
        if !self.active {
            return false;
        }
        let Some(slot) = self.focused_window_slot() else {
            return true;
        };
        let owner = self.windows[slot].owner;
        if self.windows[slot].terminal {
            self.windows[slot].key_buffer.push(byte);
        }
        self.push_event(owner, GuiEvent::Key(byte));
        true
    }

    pub(super) fn pop_focused_terminal_key(&mut self, owner: u64) -> Option<u8> {
        if !self.active
            || !self.focused_window_slot().is_some_and(|slot| {
                let window = &self.windows[slot];
                window.terminal && window.owner == owner
            })
        {
            return None;
        }
        self.windows
            .iter_mut()
            .find(|window| window.terminal && window.visible && window.owner == owner)?
            .key_buffer
            .pop()
    }

    pub(super) fn pop_event(&mut self, owner: u64) -> Option<GuiEvent> {
        self.event_queue.pop(owner)
    }

    pub(super) fn remove_owner_events(&mut self, owner: u64) {
        self.event_queue.remove_owner(owner);
    }

    pub(super) fn clear_events(&mut self) {
        self.event_queue.clear();
    }
}

pub(super) fn collect_switcher_items(
    gui: &GuiState,
    switcher: WindowSwitcher,
) -> ([Option<SwitcherItem>; MAX_WINDOWS + 1], usize) {
    let mut items = [None; MAX_WINDOWS + 1];
    let mut count = 0;
    for &slot in &gui.z_order {
        let window = &gui.windows[slot];
        if !(window.visible || window.minimized) {
            continue;
        }
        let matches = match switcher {
            WindowSwitcher::TopBar => true,
            WindowSwitcher::DockApp(dock_index) => {
                dock_index_for_title(&window.title[..window.title_length]) == dock_index
            }
        };
        if matches && count < MAX_WINDOWS {
            items[count] = Some(SwitcherItem::Window(window.id));
            count += 1;
        }
    }
    if let WindowSwitcher::DockApp(dock_index) = switcher {
        items[count] = Some(SwitcherItem::Launch(dock_index));
        count += 1;
    }
    (items, count)
}

pub(super) fn window_switcher_bounds(
    gui: &GuiState,
    screen_width: usize,
    screen_height: usize,
) -> Option<(usize, usize, usize, usize)> {
    let switcher = gui.switcher?;
    let (_, row_count) = collect_switcher_items(gui, switcher);
    if row_count == 0 {
        return None;
    }
    let width = SWITCHER_WIDTH.min(screen_width.saturating_sub(16).max(1));
    let height = SWITCHER_PADDING_TOP + row_count * SWITCHER_ROW_HEIGHT + SWITCHER_PADDING_BOTTOM;
    match switcher {
        WindowSwitcher::TopBar => {
            let x = (LAUNCHER_TRIGGER_WIDTH + 1)
                .min(screen_width.saturating_sub(width).saturating_sub(8));
            let y = STATUS_BAR_HEIGHT;
            Some((x, y, width, height))
        }
        WindowSwitcher::DockApp(dock_index) => {
            let dock = bottom_dock_bounds(screen_width, screen_height);
            let button = dock_button_bounds(dock_index.min(4), dock);
            let center_x = button.0 + button.2 / 2;
            let ideal_x = center_x.saturating_sub(width / 2);
            let max_x = screen_width.saturating_sub(width).saturating_sub(8);
            let x = ideal_x.clamp(8.min(max_x), max_x);
            let y = dock.1.saturating_sub(height + SWITCHER_DOCK_GAP);
            Some((x, y, width, height))
        }
    }
}

pub(super) fn switcher_item_at(
    gui: &GuiState,
    x: i32,
    y: i32,
    screen_width: usize,
    screen_height: usize,
) -> Option<SwitcherItem> {
    let switcher = gui.switcher?;
    let bounds = window_switcher_bounds(gui, screen_width, screen_height)?;
    if x < bounds.0 as i32
        || y < bounds.1 as i32
        || x >= bounds.0.saturating_add(bounds.2) as i32
        || y >= bounds.1.saturating_add(bounds.3) as i32
    {
        return None;
    }
    let relative_y = (y as usize).checked_sub(bounds.1 + SWITCHER_PADDING_TOP)?;
    let row_index = relative_y / SWITCHER_ROW_HEIGHT;
    let (items, count) = collect_switcher_items(gui, switcher);
    if row_index >= count {
        return None;
    }
    items[row_index]
}

static GUI: Mutex<GuiState> = Mutex::new(GuiState::new());

pub(super) fn state() -> &'static Mutex<GuiState> {
    &GUI
}

pub(super) fn focused_title(gui: &GuiState) -> ([u8; 32], usize) {
    let mut title = [0; 32];
    let title_length = gui
        .focused_window_slot()
        .map(|slot| {
            let window = &gui.windows[slot];
            title[..window.title_length].copy_from_slice(&window.title[..window.title_length]);
            window.title_length
        })
        .unwrap_or_else(|| {
            title[..7].copy_from_slice(b"Desktop");
            7
        });
    (title, title_length)
}
