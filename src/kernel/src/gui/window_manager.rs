use super::{
    GuiEvent,
    MAX_WINDOWS,
    MAX_WINDOW_RECTS,
    MAX_WINDOW_TEXT,
    MAX_TEXT_BYTES,
    TERMINAL_CELL_WIDTH,
};
use super::events::EventQueue;
use super::widgets::{TerminalBuffer, TerminalKeyBuffer, WindowRect, WindowText};
use crate::sync::Mutex;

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

    pub(super) fn add_rect(&mut self, x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8)) -> bool {
        if width == 0
            || height == 0
            || x.saturating_add(width) > self.width
            || y.saturating_add(height) > self.height
            || self.rect_count == MAX_WINDOW_RECTS
        {
            return false;
        }
        self.rects[self.rect_count] = WindowRect {
            x,
            y,
            width,
            height,
            color,
        };
        self.rect_count += 1;
        self.mark_dirty();
        true
    }

    pub(super) fn add_text(&mut self, x: usize, y: usize, text: &[u8], color: (u8, u8, u8)) -> bool {
        let pixel_width = text.len().saturating_mul(TERMINAL_CELL_WIDTH);
        if text.is_empty()
            || text.len() > MAX_TEXT_BYTES
            || x.saturating_add(pixel_width) > self.width
            || y.saturating_add(8) > self.height
            || self.text_count == MAX_WINDOW_TEXT
        {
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
pub(super) struct GuiState {
    pub(super) active: bool,
    pub(super) next_window_id: u32,
    pub(super) windows: [Window; MAX_WINDOWS],
    pub(super) z_order: [usize; MAX_WINDOWS],
    pub(super) focused: Option<u32>,
    pub(super) cursor: (i32, i32),
    pub(super) mouse_buttons: u8,
    pub(super) mouse_inverse: bool,
    pub(super) launcher_open: bool,
    pub(super) dragging: Option<(u32, i32, i32)>,
    pub(super) resizing: Option<(u32, i32, i32, usize, usize)>,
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
            launcher_open: false,
            dragging: None,
            resizing: None,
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
        Some((old_bounds, (window.x, window.y, window.width, window.height)))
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

pub(super) fn taskbar_window_at(
    gui: &GuiState,
    x: i32,
    y: i32,
    screen_width: usize,
) -> Option<u32> {
    const START_X: usize = 180;
    const ITEM_WIDTH: usize = 96;
    const ITEM_GAP: usize = 4;
    if y < 4 || y >= 28 || x < START_X as i32 {
        return None;
    }
    let relative_x = x as usize - START_X;
    let item_index = relative_x / (ITEM_WIDTH + ITEM_GAP);
    if relative_x % (ITEM_WIDTH + ITEM_GAP) >= ITEM_WIDTH
        || START_X
            .saturating_add(item_index.saturating_mul(ITEM_WIDTH + ITEM_GAP))
            .saturating_add(ITEM_WIDTH)
            > screen_width.saturating_sub(160)
    {
        return None;
    }
    gui.z_order
        .iter()
        .map(|&slot| &gui.windows[slot])
        .filter(|window| window.visible || window.minimized)
        .nth(item_index)
        .map(|window| window.id)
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
