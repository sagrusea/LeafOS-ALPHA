use super::{
    bottom_dock_bounds, dock_button_bounds, framebuffer, state, EVENT_CAPACITY,
    MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, RESIZE_GRIP_SIZE,
    STATUS_BAR_HEIGHT, TERMINAL_LINE_STRIDE, TERMINAL_ROWS,
};
use super::renderer::{
    CANVAS_LOCK, render_desktop_locked, render_mouse_update_locked, render_terminal_rows_locked,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiEvent {
    Key(u8),
    Mouse {
        x: i32,
        y: i32,
        buttons: u8,
        wheel_delta: i32,
    },
}

#[derive(Clone, Copy)]
pub(super) struct EventQueue {
    entries: [Option<(u64, GuiEvent)>; EVENT_CAPACITY],
    head: usize,
    length: usize,
}

impl EventQueue {
    pub(super) const fn new() -> Self {
        Self {
            entries: [None; EVENT_CAPACITY],
            head: 0,
            length: 0,
        }
    }

    pub(super) fn push(&mut self, owner: u64, event: GuiEvent) {
        if self.length == EVENT_CAPACITY {
            return;
        }
        let index = (self.head + self.length) % EVENT_CAPACITY;
        self.entries[index] = Some((owner, event));
        self.length += 1;
    }

    pub(super) fn pop(&mut self, owner: u64) -> Option<GuiEvent> {
        if self.length == 0 {
            return None;
        }
        for offset in 0..self.length {
            let index = (self.head + offset) % EVENT_CAPACITY;
            if self.entries[index].is_some_and(|(event_owner, _)| event_owner == owner) {
                let event = self.entries[index].take().map(|(_, event)| event);
                if offset == 0 {
                    self.head = (self.head + 1) % EVENT_CAPACITY;
                } else {
                    let mut current = index;
                    while current != self.head {
                        let previous = (current + EVENT_CAPACITY - 1) % EVENT_CAPACITY;
                        self.entries[current] = self.entries[previous].take();
                        current = previous;
                    }
                    self.head = (self.head + 1) % EVENT_CAPACITY;
                }
                self.length -= 1;
                return event;
            }
        }
        None
    }

    pub(super) fn clear(&mut self) {
        self.entries = [None; EVENT_CAPACITY];
        self.head = 0;
        self.length = 0;
    }

    pub(super) fn remove_owner(&mut self, owner: u64) {
        let mut retained = [None; EVENT_CAPACITY];
        let mut retained_length = 0;
        for offset in 0..self.length {
            let index = (self.head + offset) % EVENT_CAPACITY;
            if let Some(event) = self.entries[index]
                && event.0 != owner
            {
                retained[retained_length] = Some(event);
                retained_length += 1;
            }
        }
        self.entries = retained;
        self.head = 0;
        self.length = retained_length;
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DockAction {
    Terminal,
    Edit,
    Info,
}

fn point_in_rect(x: i32, y: i32, rect: (usize, usize, usize, usize)) -> bool {
    x >= 0
        && y >= 0
        && (x as usize) >= rect.0
        && (y as usize) >= rect.1
        && (x as usize) < rect.0.saturating_add(rect.2)
        && (y as usize) < rect.1.saturating_add(rect.3)
}

pub(super) fn dock_action_at(x: i32, y: i32, screen_width: usize, screen_height: usize) -> Option<DockAction> {
    let dock = bottom_dock_bounds(screen_width, screen_height);
    [DockAction::Terminal, DockAction::Edit, DockAction::Info]
        .into_iter()
        .enumerate()
        .find_map(|(index, action)| {
            point_in_rect(x, y, dock_button_bounds(index, dock)).then_some(action)
        })
}


pub(super) fn push_key(byte: u8) -> bool {
    state().lock().push_focused_key(byte)
}

pub(super) fn push_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) {
    let (old_cursor, focus_changed, geometry_damage, effective_wheel_delta);
    let mut drag_ended = false;
    let mut scroll_owner = None;
    let mut close_terminal_owner = None;
    let mut launch_terminal = false;
    let mut dock_command_result = None;
    let mut dock_command_missing_terminal = false;
    let mut launcher_changed = false;
    {
        let mut gui = state().lock();
        if !gui.active {
            return;
        }
        old_cursor = gui.cursor;
        let old_focus = gui.focused;
        let old_buttons = gui.mouse_buttons;
        let screen = framebuffer::dimensions().unwrap_or((1280, 800));
        let dock = bottom_dock_bounds(screen.0, screen.1);
        let pointer_in_top_bar = (0..STATUS_BAR_HEIGHT as i32).contains(&y);
        let pointer_in_dock = point_in_rect(x, y, dock);
        let pointer_in_launcher_menu = gui.launcher_open
            && point_in_rect(x, y, (8, STATUS_BAR_HEIGHT, 176, 56));
        let system_layer_pointer =
            pointer_in_top_bar || pointer_in_dock || pointer_in_launcher_menu;
        let click_started = buttons & 1 != 0 && old_buttons & 1 == 0;
        let dock_action = if click_started && pointer_in_dock {
            dock_action_at(x, y, screen.0, screen.1)
        } else {
            None
        };
        gui.cursor = (x, y);
        gui.mouse_buttons = buttons;
        effective_wheel_delta = gui.scroll_delta(wheel_delta);
        let mut damage = None;
        if click_started && system_layer_pointer {
            gui.dragging = None;
            gui.resizing = None;
            if pointer_in_launcher_menu {
                if y < (STATUS_BAR_HEIGHT + 28) as i32 {
                    launch_terminal = true;
                } else {
                    gui.toggle_mouse_inverse();
                }
                gui.launcher_open = false;
                launcher_changed = true;
            } else if pointer_in_top_bar && (0..72).contains(&x) {
                gui.launcher_open = !gui.launcher_open;
                launcher_changed = true;
            } else {
                if gui.launcher_open {
                    gui.launcher_open = false;
                    launcher_changed = true;
                }
                match dock_action {
                Some(DockAction::Terminal) => launch_terminal = true,
                Some(action @ (DockAction::Edit | DockAction::Info)) => {
                    let terminal_slot = gui
                        .focused_window_slot()
                        .filter(|&slot| gui.windows[slot].terminal)
                        .or_else(|| {
                            gui.z_order.iter().rev().copied().find(|&slot| {
                                let window = &gui.windows[slot];
                                window.visible && window.terminal
                            })
                        });
                    if let Some(slot) = terminal_slot {
                        let command: &[u8] = match action {
                            DockAction::Edit => b"edit ",
                            DockAction::Info => b"info\n",
                            DockAction::Terminal => unreachable!(),
                        };
                        let id = gui.windows[slot].id;
                        let owner = gui.windows[slot].owner;
                        gui.focused = Some(id);
                        gui.raise_window(slot);
                        let queued = gui.windows[slot].key_buffer.push_bytes(command);
                        dock_command_result = Some((owner, queued));
                    } else {
                        dock_command_missing_terminal = true;
                    }
                }
                None => {
                    if let Some(id) =
                        super::window_manager::taskbar_window_at(&gui, x, y, screen.0)
                    {
                        if let Some(window) =
                            gui.windows.iter_mut().find(|window| window.id == id)
                        {
                            window.visible = true;
                            window.minimized = false;
                            gui.focused = Some(id);
                        }
                        if let Some(slot) = gui.windows.iter().position(|window| window.id == id) {
                            gui.raise_window(slot);
                        }
                    }
                    }
                }
            }
        } else if buttons & 1 == 0 {
            drag_ended = old_buttons & 1 != 0 && gui.dragging.is_some();
            gui.dragging = None;
            gui.resizing = None;
        } else if let Some((id, start_x, start_y, start_width, start_height)) = gui.resizing {
            if let Some(window) = gui
                .windows
                .iter_mut()
                .find(|window| window.visible && window.id == id)
            {
                let max_width = screen.0.saturating_sub(window.x).max(1);
                let dock_top = bottom_dock_bounds(screen.0, screen.1).1;
                let max_height = dock_top.saturating_sub(window.y).max(1);
                let min_width = MIN_WINDOW_WIDTH.min(max_width);
                let min_height = MIN_WINDOW_HEIGHT.min(max_height);
                let width = (start_width as i64 + i64::from(x - start_x))
                    .clamp(min_width as i64, max_width as i64) as usize;
                let height = (start_height as i64 + i64::from(y - start_y))
                    .clamp(min_height as i64, max_height as i64)
                    as usize;
                if window.width != width || window.height != height {
                    let old_geometry = (window.x, window.y, window.width, window.height);
                    window.width = width;
                    window.height = height;
                    window.mark_dirty();
                    damage = Some((old_geometry, (window.x, window.y, width, height)));
                }
            } else {
                gui.resizing = None;
            }
        } else if let Some((id, offset_x, offset_y)) = gui.dragging {
            if let Some(window) = gui
                .windows
                .iter_mut()
                .find(|window| window.visible && window.id == id)
            {
                let max_x = screen.0.saturating_sub(window.width);
                let dock_top = bottom_dock_bounds(screen.0, screen.1).1;
                let max_y = dock_top
                    .saturating_sub(window.height)
                    .max(STATUS_BAR_HEIGHT);
                let new_x =
                    x.saturating_sub(offset_x)
                        .clamp(0, max_x.min(i32::MAX as usize) as i32) as usize;
                let new_y = y.saturating_sub(offset_y).clamp(
                    STATUS_BAR_HEIGHT as i32,
                    max_y.min(i32::MAX as usize) as i32,
                ) as usize;
                if window.x != new_x || window.y != new_y {
                    let old_geometry = (window.x, window.y, window.width, window.height);
                    window.x = new_x;
                    window.y = new_y;
                    damage = Some((old_geometry, (new_x, new_y, window.width, window.height)));
                }
            } else {
                gui.dragging = None;
            }
        }

        let hit_slot = (!system_layer_pointer)
            .then(|| {
                gui.z_order.iter().rev().copied().find(|&slot| {
                    let window = &gui.windows[slot];
                    window.visible
                        && x >= window.x as i32
                        && y >= window.y as i32
                        && x < window.x.saturating_add(window.width) as i32
                        && y < window.y.saturating_add(window.height) as i32
                })
            })
            .flatten();
        if effective_wheel_delta != 0 {
            if let Some(slot) = hit_slot {
                let window = &mut gui.windows[slot];
                if window.terminal {
                    let rows = window
                        .height
                        .saturating_sub(54)
                        .checked_div(TERMINAL_LINE_STRIDE)
                        .unwrap_or(0);
                    let visible_rows = rows.min(TERMINAL_ROWS);
                    if window
                        .terminal_buffer
                        .scroll(effective_wheel_delta, visible_rows)
                    {
                        window.mark_dirty();
                        scroll_owner = Some(window.owner);
                    }
                }
            }
        }

        if click_started && !system_layer_pointer {
            let hit = hit_slot.map(|slot| gui.windows[slot].id);
            let close_id = hit.and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| {
                        window.id == id
                            && window.width >= 24
                            && x >= (window.x + window.width - 22) as i32
                            && x < (window.x + window.width - 6) as i32
                            && y >= (window.y + 8) as i32
                            && y < (window.y + 24) as i32
                    })
                    .map(|window| window.id)
            });
            let minimize_id = hit.and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| {
                        window.id == id
                            && window.width >= 60
                            && x >= (window.x + window.width - 58) as i32
                            && x < (window.x + window.width - 42) as i32
                            && y >= (window.y + 8) as i32
                            && y < (window.y + 24) as i32
                    })
                    .map(|window| window.id)
            });
            let maximize_id = hit.and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| {
                        window.id == id
                            && window.width >= 60
                            && x >= (window.x + window.width - 40) as i32
                            && x < (window.x + window.width - 24) as i32
                            && y >= (window.y + 8) as i32
                            && y < (window.y + 24) as i32
                    })
                    .map(|window| window.id)
            });
            if let Some(id) = close_id {
                let owner = gui
                    .windows
                    .iter()
                    .find(|window| window.id == id)
                    .map(|window| window.owner)
                    .unwrap_or(0);
                close_terminal_owner = gui
                    .windows
                    .iter()
                    .find(|window| window.id == id && window.terminal)
                    .map(|window| window.owner);
                if let Some(window) = gui.windows.iter_mut().find(|window| window.id == id) {
                    // A non-focused window can close without changing focus. Still
                    // invalidate its old bounds so the compositor removes it.
                    let bounds = (window.x, window.y, window.width, window.height);
                    damage = Some((bounds, bounds));
                    window.visible = false;
                    window.minimized = false;
                }
                if gui.focused == Some(id) {
                    gui.focus_top_window();
                }
                gui.remove_owner_events(owner);
                gui.dragging = None;
                gui.resizing = None;
            } else if let Some(id) = minimize_id {
                if let Some(window) = gui.windows.iter().find(|window| window.id == id) {
                    let bounds = (window.x, window.y, window.width, window.height);
                    damage = Some((bounds, bounds));
                }
                gui.minimize_window(id);
                gui.dragging = None;
                gui.resizing = None;
            } else if let Some(id) = maximize_id {
                if let Some((old_bounds, new_bounds)) =
                    gui.toggle_maximized(id, screen.0, dock.1)
                {
                    damage = Some((old_bounds, new_bounds));
                    gui.focused = Some(id);
                    if let Some(slot) = gui.windows.iter().position(|window| window.id == id) {
                        gui.raise_window(slot);
                    }
                }
                gui.dragging = None;
                gui.resizing = None;
            } else {
                gui.focused = hit;
                if let Some(slot) = hit_slot {
                    gui.raise_window(slot);
                    // Avoid copying the complete Window (including terminal scrollback)
                    // onto this interrupt-driven input path's stack.
                    let (window_id, wx, wy, ww, wh) = {
                        let window = &gui.windows[slot];
                        (window.id, window.x, window.y, window.width, window.height)
                    };
                    if x >= wx
                        .saturating_add(ww)
                        .saturating_sub(RESIZE_GRIP_SIZE) as i32
                        && y >= wy
                            .saturating_add(wh)
                            .saturating_sub(RESIZE_GRIP_SIZE) as i32
                    {
                        gui.resizing = Some((window_id, x, y, ww, wh));
                        gui.dragging = None;
                    } else if y >= wy as i32 && y < wy.saturating_add(36) as i32 {
                        gui.dragging = Some((window_id, x - wx as i32, y - wy as i32));
                        gui.resizing = None;
                    } else {
                        gui.dragging = None;
                        gui.resizing = None;
                    }
                } else {
                    gui.dragging = None;
                    gui.resizing = None;
                }
            }
        }
        focus_changed = gui.focused != old_focus;
        geometry_damage = damage;
        let owner = gui
            .focused
            .and_then(|id| gui.windows.iter().find(|window| window.id == id))
            .map(|window| window.owner)
            .unwrap_or(0);
        if !system_layer_pointer {
            gui.push_event(
                owner,
                GuiEvent::Mouse {
                    x,
                    y,
                    buttons,
                    wheel_delta: effective_wheel_delta,
                },
            );
        }
    }
    if launcher_changed {
        let _canvas = CANVAS_LOCK.lock();
        render_desktop_locked();
    } else if focus_changed {
        let _canvas = CANVAS_LOCK.lock();
        render_desktop_locked();
    } else if geometry_damage.is_some() {
        let _canvas = CANVAS_LOCK.lock();
        render_mouse_update_locked(old_cursor, (x, y));
    } else if drag_ended {
        let _canvas = CANVAS_LOCK.lock();
        render_mouse_update_locked(old_cursor, (x, y));
    } else if let Some(owner) = scroll_owner {
        let _canvas = CANVAS_LOCK.lock();
        render_terminal_rows_locked(owner, None);
        render_mouse_update_locked(old_cursor, (x, y));
    } else {
        let _canvas = CANVAS_LOCK.lock();
        render_mouse_update_locked(old_cursor, (x, y));
    }
    if dock_command_missing_terminal {
        crate::serial_println!("[WARN] Dock shortcut requires an open terminal");
    }
    if let Some((owner, queued)) = dock_command_result
        && !queued
    {
        crate::serial_println!(
            "[WARN] Could not queue dock shortcut in terminal task {}: input buffer is full",
            owner
        );
    }
    if let Some(owner) = close_terminal_owner
        && let Err(error) = crate::scheduler::request_terminate_task(
            crate::scheduler::TaskId::from_raw(owner),
            0,
        )
    {
        crate::serial_println!(
            "[WARN] Could not stop closed terminal task {}: {:?}",
            owner,
            error
        );
    }
    if launch_terminal {
        match crate::scheduler::spawn_detached(crate::shell::run_service_task) {
            Ok(task) => {
                crate::serial_println!(
                    "[INFO] Started terminal shell task {} from the dock",
                    task.get()
                );
            }
            Err(error) => {
                crate::serial_println!(
                    "[WARN] Could not start a terminal shell from the dock: {:?}",
                    error
                );
            }
        }
        super::render_desktop();
    }
}


pub(super) fn toggle_mouse_inverse() -> bool {
    state().lock().toggle_mouse_inverse()
}

pub(super) fn poll_event(owner: u64) -> Option<GuiEvent> {
    state().lock().pop_event(owner)
}
