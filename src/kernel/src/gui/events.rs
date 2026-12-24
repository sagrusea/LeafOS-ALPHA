use super::renderer::{WINDOW_TITLE_BAR_HEIGHT, queue_pending_gui_frame};
use super::window_manager::{GuiState, SwitcherItem, WindowSwitcher};
use super::{
    EVENT_CAPACITY, LAUNCHER_MENU_ROW_HEIGHT, LAUNCHER_TRIGGER_WIDTH, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH, RESIZE_GRIP_SIZE, STATUS_BAR_HEIGHT, TERMINAL_LINE_STRIDE, TERMINAL_ROWS,
    bottom_dock_bounds, dock_button_bounds, framebuffer, launcher_menu_bounds, state,
    top_bar_switcher_trigger_bounds,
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
    Click {
        x: i32,
        y: i32,
        button: u8,
    },
    Resized { width: usize, height: usize },
    Closed,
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
        // Coalesce consecutive mouse motion events for the same owner into the latest position.
        // This prevents fast cursor movement from flooding the queue with redundant frames.
        if let GuiEvent::Mouse {
            buttons,
            wheel_delta: 0,
            ..
        } = event
        {
            for offset in (0..self.length).rev() {
                let index = (self.head + offset) % EVENT_CAPACITY;
                let Some((event_owner, previous)) = self.entries[index] else {
                    continue;
                };
                if event_owner != owner {
                    continue;
                }
                if matches!(
                    previous,
                    GuiEvent::Mouse {
                        buttons: previous_buttons,
                        wheel_delta: 0,
                        ..
                    } if previous_buttons == buttons
                ) {
                    // Replace the previous mouse motion with the latest one
                    self.entries[index] = Some((owner, event));
                    return;
                }
                break;
            }
        }
        if self.length == EVENT_CAPACITY {
            return;
        }
        let index = (self.head + self.length) % EVENT_CAPACITY;
        self.entries[index] = Some((owner, event));
        self.length += 1;
    }

    pub(super) fn push_click(&mut self, owner: u64, event: GuiEvent) {
        if self.length == EVENT_CAPACITY {
            let offset = (0..self.length)
                .find(|&offset| {
                    let index = (self.head + offset) % EVENT_CAPACITY;
                    self.entries[index].is_some_and(|(event_owner, event)| {
                        event_owner == owner && matches!(event, GuiEvent::Mouse { .. })
                    })
                })
                .or_else(|| {
                    (0..self.length).find(|&offset| {
                        let index = (self.head + offset) % EVENT_CAPACITY;
                        self.entries[index]
                            .is_some_and(|(_, event)| matches!(event, GuiEvent::Mouse { .. }))
                    })
                });
            if let Some(offset) = offset {
                self.remove_at(offset);
            }
        }
        self.push(owner, event);
    }

    fn remove_at(&mut self, offset: usize) -> Option<(u64, GuiEvent)> {
        let index = (self.head + offset) % EVENT_CAPACITY;
        let removed = self.entries[index].take();
        for current_offset in offset..self.length.saturating_sub(1) {
            let current = (self.head + current_offset) % EVENT_CAPACITY;
            let next = (self.head + current_offset + 1) % EVENT_CAPACITY;
            self.entries[current] = self.entries[next].take();
        }
        let tail = (self.head + self.length - 1) % EVENT_CAPACITY;
        self.entries[tail] = None;
        self.length -= 1;
        removed
    }

    pub(super) fn pop(&mut self, owner: u64) -> Option<GuiEvent> {
        if self.length == 0 {
            return None;
        }
        for offset in 0..self.length {
            let index = (self.head + offset) % EVENT_CAPACITY;
            if self.entries[index].is_some_and(|(event_owner, _)| event_owner == owner) {
                return self.remove_at(offset).map(|(_, event)| event);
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
    Calculator,
    Files,
}

fn point_in_rect(x: i32, y: i32, rect: (usize, usize, usize, usize)) -> bool {
    x >= 0
        && y >= 0
        && (x as usize) >= rect.0
        && (y as usize) >= rect.1
        && (x as usize) < rect.0.saturating_add(rect.2)
        && (y as usize) < rect.1.saturating_add(rect.3)
}

fn point_in_window_control(window: &super::Window, x: i32, y: i32, index: usize) -> bool {
    super::window_control_bounds(window.width, index).is_some_and(|control| {
        point_in_rect(
            x,
            y,
            (
                window.x.saturating_add(control.0),
                window.y.saturating_add(control.1),
                control.2,
                control.3,
            ),
        )
    })
}

fn dock_action_for_index(index: usize) -> Option<DockAction> {
    match index {
        0 => Some(DockAction::Terminal),
        1 => Some(DockAction::Edit),
        2 => Some(DockAction::Info),
        3 => Some(DockAction::Calculator),
        4 => Some(DockAction::Files),
        _ => None,
    }
}

pub(super) fn dock_index_for_action(action: DockAction) -> usize {
    match action {
        DockAction::Terminal => 0,
        DockAction::Edit => 1,
        DockAction::Info => 2,
        DockAction::Calculator => 3,
        DockAction::Files => 4,
    }
}

pub(super) fn dock_action_at(
    x: i32,
    y: i32,
    screen_width: usize,
    screen_height: usize,
) -> Option<DockAction> {
    let dock = bottom_dock_bounds(screen_width, screen_height);
    [
        DockAction::Terminal,
        DockAction::Edit,
        DockAction::Info,
        DockAction::Calculator,
        DockAction::Files,
    ]
    .into_iter()
    .enumerate()
    .find_map(|(index, action)| {
        point_in_rect(x, y, dock_button_bounds(index, dock)).then_some(action)
    })
}

fn local_mouse_coordinates(gui: &GuiState, owner: u64, x: i32, y: i32) -> (i32, i32) {
    let window_at_pointer = gui
        .z_order
        .iter()
        .rev()
        .map(|&slot| &gui.windows[slot])
        .find(|window| {
            window.visible
                && window.owner == owner
                && point_in_rect(x, y, (window.x, window.y, window.width, window.height))
        });
    let Some(window) = window_at_pointer.or_else(|| {
        gui.focused
            .and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| window.visible && window.id == id)
            })
            .filter(|window| window.owner == owner)
    }) else {
        return (x, y);
    };
    (
        x.saturating_sub(window.x.min(i32::MAX as usize) as i32),
        y.saturating_sub(window.y.min(i32::MAX as usize) as i32),
    )
}

fn pointer_event_owner(gui: &GuiState, hit_slot: Option<usize>, wheel_delta: i32) -> u64 {
    if wheel_delta != 0
        && let Some(slot) = hit_slot
    {
        return gui.windows[slot].owner;
    }
    gui.focused
        .and_then(|id| gui.windows.iter().find(|window| window.id == id))
        .map(|window| window.owner)
        .unwrap_or(0)
}

pub(super) fn push_key(byte: u8) -> bool {
    if super::lockscreen::handle_key(byte) {
        return true;
    }
    state().lock().push_focused_key(byte)
}

fn enqueue_pointer_events(
    gui: &mut GuiState,
    owner: u64,
    x: i32,
    y: i32,
    buttons: u8,
    previous_buttons: u8,
    wheel_delta: i32,
) {
    let (event_x, event_y) = local_mouse_coordinates(gui, owner, x, y);
    gui.push_event(
        owner,
        GuiEvent::Mouse {
            x: event_x,
            y: event_y,
            buttons,
            wheel_delta,
        },
    );
    for button in [1, 2, 4] {
        if buttons & !previous_buttons & button != 0 {
            gui.push_click(
                owner,
                GuiEvent::Click {
                    x: event_x,
                    y: event_y,
                    button,
                },
            );
        }
    }
}

pub(super) fn push_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) {
    if super::lockscreen::handle_mouse(x, y, buttons) {
        return;
    }
    let (old_cursor, focus_changed, geometry_damage, effective_wheel_delta);
    let mut drag_ended = false;
    let mut scroll_owner = None;
    let mut close_terminal_owner = None;
    let mut launch_action = None;
    let mut wallpaper_changed = false;
    let mut lock_screen = false;
    let mut set_password = false;
    let mut launcher_changed = false;
    let mut ui_changed = false;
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
        let launcher_rect = launcher_menu_bounds();
        let switcher_trigger = top_bar_switcher_trigger_bounds(screen.0, gui.show_cpu_usage);
        let pointer_in_top_bar = (0..STATUS_BAR_HEIGHT as i32).contains(&y);
        let pointer_in_launcher_trigger =
            pointer_in_top_bar && (0..LAUNCHER_TRIGGER_WIDTH as i32).contains(&x);
        let pointer_in_switcher_trigger = point_in_rect(x, y, switcher_trigger);
        let pointer_in_dock = point_in_rect(x, y, dock);
        let pointer_in_switcher =
            super::window_manager::window_switcher_bounds(&gui, screen.0, screen.1)
                .is_some_and(|bounds| point_in_rect(x, y, bounds));
        let pointer_in_launcher_menu = gui.launcher_open && point_in_rect(x, y, launcher_rect);
        let system_layer_pointer = pointer_in_top_bar
            || pointer_in_dock
            || pointer_in_switcher
            || pointer_in_launcher_menu;
        let click_started = buttons & 1 != 0 && old_buttons & 1 == 0;
        if click_started
            && !pointer_in_launcher_menu
            && gui.launcher_open
            && !pointer_in_launcher_trigger
        {
            gui.launcher_open = false;
            launcher_changed = true;
        }
        if click_started
            && !pointer_in_switcher
            && !pointer_in_switcher_trigger
            && !pointer_in_dock
            && gui.switcher.is_some()
        {
            gui.switcher = None;
            ui_changed = true;
        }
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
                let row = (y as usize).saturating_sub(launcher_rect.1) / LAUNCHER_MENU_ROW_HEIGHT;
                match row {
                    0 => launch_action = Some(DockAction::Calculator),
                    1 => launch_action = Some(DockAction::Terminal),
                    2 => {
                        gui.toggle_mouse_inverse();
                    }
                    3 => {
                        gui.toggle_cpu_usage();
                    }
                    4 => {
                        gui.cycle_wallpaper_preset();
                        wallpaper_changed = true;
                    }
                    5 => lock_screen = true,
                    6 => set_password = true,
                    _ => {}
                }
                gui.launcher_open = false;
                launcher_changed = true;
            } else if pointer_in_switcher {
                if let Some(item) =
                    super::window_manager::switcher_item_at(&gui, x, y, screen.0, screen.1)
                {
                    match item {
                        SwitcherItem::Window(id) => {
                            if let Some(window) =
                                gui.windows.iter_mut().find(|window| window.id == id)
                            {
                                window.visible = true;
                                window.minimized = false;
                                gui.focused = Some(id);
                            }
                            if let Some(slot) =
                                gui.windows.iter().position(|window| window.id == id)
                            {
                                gui.raise_window(slot);
                            }
                        }
                        SwitcherItem::Launch(dock_index) => {
                            launch_action = dock_action_for_index(dock_index);
                        }
                    }
                }
                gui.switcher = None;
                ui_changed = true;
            } else if pointer_in_launcher_trigger {
                gui.launcher_open = !gui.launcher_open;
                if gui.launcher_open && gui.switcher.take().is_some() {
                    ui_changed = true;
                }
                launcher_changed = true;
            } else if pointer_in_switcher_trigger {
                if gui.switcher == Some(WindowSwitcher::TopBar) {
                    gui.switcher = None;
                } else if super::window_manager::open_window_count(&gui) > 0 {
                    gui.switcher = Some(WindowSwitcher::TopBar);
                } else {
                    gui.switcher = None;
                }
                ui_changed = true;
            } else if let Some(action) = dock_action {
                let dock_index = dock_index_for_action(action);
                let summary = super::window_manager::dock_app_summary(&gui, dock_index);
                if summary.open_count > 1 {
                    let target = WindowSwitcher::DockApp(dock_index);
                    gui.switcher = if gui.switcher == Some(target) {
                        None
                    } else {
                        Some(target)
                    };
                    ui_changed = true;
                } else if let Some(id) = summary.single_window_id {
                    if gui.switcher.take().is_some() {
                        ui_changed = true;
                    }
                    let already_active = summary.has_visible && gui.focused == Some(id);
                    if already_active {
                        launch_action = Some(action);
                    } else {
                        if let Some(window) = gui.windows.iter_mut().find(|window| window.id == id)
                        {
                            window.visible = true;
                            window.minimized = false;
                            gui.focused = Some(id);
                        }
                        if let Some(slot) = gui.windows.iter().position(|window| window.id == id) {
                            gui.raise_window(slot);
                        }
                        ui_changed = true;
                    }
                } else {
                    if gui.switcher.take().is_some() {
                        ui_changed = true;
                    }
                    launch_action = Some(action);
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
                    window.notify_resize();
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
                    .find(|window| window.id == id && point_in_window_control(window, x, y, 2))
                    .map(|window| window.id)
            });
            let minimize_id = hit.and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| window.id == id && point_in_window_control(window, x, y, 0))
                    .map(|window| window.id)
            });
            let maximize_id = hit.and_then(|id| {
                gui.windows
                    .iter()
                    .find(|window| window.id == id && point_in_window_control(window, x, y, 1))
                    .map(|window| window.id)
            });
            if let Some(id) = close_id {
                ui_changed = true;
                let (owner, terminal) = gui
                    .windows
                    .iter()
                    .find(|window| window.id == id)
                    .map(|window| (window.owner, window.terminal))
                    .unwrap_or((0, false));
                close_terminal_owner = terminal.then_some(owner);
                if let Some(window) = gui.windows.iter_mut().find(|window| window.id == id) {
                    // A non-focused window can close without changing focus. Still
                    // invalidate its old bounds so the compositor removes it.
                    let bounds = (window.x, window.y, window.width, window.height);
                    damage = Some((bounds, bounds));
                    window.release_surfaces();
                    window.visible = false;
                    window.minimized = false;
                }
                if gui.focused == Some(id) {
                    gui.focus_top_window();
                }
                gui.remove_owner_events(owner);
                if owner != 0 && !terminal {
                    gui.push_event(owner, GuiEvent::Closed);
                }
                gui.dragging = None;
                gui.resizing = None;
            } else if let Some(id) = minimize_id {
                ui_changed = true;
                if let Some(window) = gui.windows.iter().find(|window| window.id == id) {
                    let bounds = (window.x, window.y, window.width, window.height);
                    damage = Some((bounds, bounds));
                }
                gui.minimize_window(id);
                gui.dragging = None;
                gui.resizing = None;
            } else if let Some(id) = maximize_id {
                if let Some((old_bounds, new_bounds)) = gui.toggle_maximized(id, screen.0, dock.1) {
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
                    if x >= wx.saturating_add(ww).saturating_sub(RESIZE_GRIP_SIZE) as i32
                        && y >= wy.saturating_add(wh).saturating_sub(RESIZE_GRIP_SIZE) as i32
                    {
                        gui.resizing = Some((window_id, x, y, ww, wh));
                        gui.dragging = None;
                    } else if y >= wy as i32
                        && y < wy.saturating_add(WINDOW_TITLE_BAR_HEIGHT) as i32
                    {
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
        let owner = pointer_event_owner(&gui, hit_slot, effective_wheel_delta);
        if !system_layer_pointer && gui.resizing.is_none() {
            enqueue_pointer_events(
                &mut gui,
                owner,
                x,
                y,
                buttons,
                old_buttons,
                effective_wheel_delta,
            );
        }
        let needs_render = gui.cursor != old_cursor
            || focus_changed
            || geometry_damage.is_some()
            || drag_ended
            || scroll_owner.is_some()
            || launcher_changed
            || ui_changed
            || launch_action.is_some();
        if needs_render {
            queue_pending_gui_frame(
                &mut gui,
                focus_changed || launcher_changed || ui_changed,
            );
        }
    }
    if wallpaper_changed {
        super::wallpaper_manager::save();
    }
    if let Some(owner) = close_terminal_owner
        && let Err(error) =
            crate::scheduler::request_terminate_task(crate::scheduler::TaskId::from_raw(owner), 0)
    {
        crate::serial_println!(
            "[WARN] Could not stop closed terminal task {}: {:?}",
            owner,
            error
        );
    }
    if lock_screen {
        super::lockscreen::lock_screen();
    } else if set_password {
        super::lockscreen::begin_password_setup();
    }
    if let Some(action) = launch_action {
        let path = match action {
            DockAction::Terminal => "/apps/shell.app",
            DockAction::Edit => "/apps/textedit.app",
            DockAction::Info => "/apps/info.app",
            DockAction::Calculator => "/apps/calculator.app",
            DockAction::Files => "/apps/file-explorer.app",
        };
        match crate::user_program::launch_detached_from_ext2(path) {
            Ok(task) => {
                crate::serial_println!(
                    "[INFO] Launched {} (task {}) from the desktop",
                    path,
                    task.get()
                );
            }
            Err(error) => {
                crate::serial_println!(
                    "[WARN] Could not launch {} from the desktop: {:?}",
                    path,
                    error
                );
                if matches!(action, DockAction::Terminal) {
                    match crate::scheduler::spawn_detached("shell-launcher", crate::shell::run_primary_shell_task) {
                        Ok(task) => {
                            crate::serial_println!(
                                "[INFO] Started terminal shell task {} from the desktop",
                                task.get()
                            );
                        }
                        Err(fallback_error) => {
                            crate::serial_println!(
                                "[WARN] Could not start a terminal shell from the desktop: {:?}",
                                fallback_error
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn toggle_mouse_inverse() -> bool {
    state().lock().toggle_mouse_inverse()
}

pub(super) fn toggle_cpu_usage() -> bool {
    state().lock().toggle_cpu_usage()
}

pub(super) fn poll_event(owner: u64) -> Option<GuiEvent> {
    state().lock().pop_event(owner)
}

#[cfg(test)]
mod tests {
    use super::super::window_manager::{Window, state};
    use super::*;

    #[test_case]
    fn app_mouse_coordinates_follow_the_window_when_it_moves() {
        let mut gui = GuiState::new();
        let mut window = Window::empty();
        window.id = 7;
        window.owner = 3;
        window.visible = true;
        window.x = 100;
        window.y = 50;
        gui.focused = Some(window.id);
        gui.windows[0] = window;

        assert_eq!(local_mouse_coordinates(&gui, 3, 110, 65), (10, 15));
        gui.windows[0].x = 160;
        gui.windows[0].y = 90;
        assert_eq!(local_mouse_coordinates(&gui, 3, 170, 105), (10, 15));
        assert_eq!(local_mouse_coordinates(&gui, 4, 170, 105), (170, 105));
    }

    #[test_case]
    fn mouse_press_generates_local_click_event_and_release_does_not_repeat_it() {
        let mut gui = GuiState::new();
        let mut window = Window::empty();
        window.id = 7;
        window.owner = 3;
        window.visible = true;
        window.x = 100;
        window.y = 50;
        gui.focused = Some(window.id);
        gui.windows[0] = window;

        enqueue_pointer_events(&mut gui, 3, 123, 166, 1, 0, 0);
        assert_eq!(
            gui.pop_event(3),
            Some(GuiEvent::Mouse {
                x: 23,
                y: 116,
                buttons: 1,
                wheel_delta: 0,
            })
        );
        assert_eq!(
            gui.pop_event(3),
            Some(GuiEvent::Click {
                x: 23,
                y: 116,
                button: 1,
            })
        );

        enqueue_pointer_events(&mut gui, 3, 123, 166, 0, 1, 0);
        assert!(matches!(
            gui.pop_event(3),
            Some(GuiEvent::Mouse { buttons: 0, .. })
        ));
        assert_eq!(gui.pop_event(3), None);
    }

    #[test_case]
    fn wheel_events_are_delivered_to_the_window_under_the_pointer() {
        let mut gui = GuiState::new();
        let mut focused = Window::empty();
        focused.id = 7;
        focused.owner = 3;
        focused.visible = true;
        gui.windows[0] = focused.clone();
        let mut hovered = Window::empty();
        hovered.id = 8;
        hovered.owner = 4;
        hovered.visible = true;
        gui.windows[1] = hovered.clone();
        gui.focused = Some(focused.id);

        assert_eq!(pointer_event_owner(&gui, Some(1), 1), hovered.owner);
        assert_eq!(pointer_event_owner(&gui, Some(1), 0), focused.owner);
    }

    #[test_case]
    fn push_mouse_coalesces_motion_until_the_frame_tick() {
        let saved = {
            let mut gui = state().lock();
            let saved = (
                gui.active,
                gui.cursor,
                gui.mouse_buttons,
                gui.dragging,
                gui.resizing,
                gui.displayed_cursor,
                gui.pending_full_redraw,
                gui.event_queue,
                gui.needs_frame
                    .swap(false, core::sync::atomic::Ordering::AcqRel),
            );
            gui.active = true;
            gui.cursor = (10, 20);
            gui.mouse_buttons = 0;
            gui.dragging = None;
            gui.resizing = None;
            gui.displayed_cursor = (10, 20);
            gui.pending_full_redraw = false;
            saved
        };

        push_mouse(-50, -60, 0, 0);
        push_mouse(-40, -30, 0, 0);

        {
            let mut gui = state().lock();
            assert_eq!(gui.cursor, (-40, -30));
            assert_eq!(gui.displayed_cursor, (10, 20));
            assert!(
                gui.needs_frame
                    .swap(false, core::sync::atomic::Ordering::AcqRel)
            );

            gui.active = saved.0;
            gui.cursor = saved.1;
            gui.mouse_buttons = saved.2;
            gui.dragging = saved.3;
            gui.resizing = saved.4;
            gui.displayed_cursor = saved.5;
            gui.pending_full_redraw = saved.6;
            gui.event_queue = saved.7;
            gui.needs_frame
                .store(saved.8, core::sync::atomic::Ordering::Release);
        }
    }

    #[test_case]
    fn clicking_a_window_closes_launcher_and_dragging_grip_resizes_it() {
        let saved = {
            let mut gui = state().lock();
            let saved = (
                gui.active,
                gui.windows.clone(),
                gui.z_order,
                gui.focused,
                gui.cursor,
                gui.mouse_buttons,
                gui.launcher_open,
                gui.dragging,
                gui.resizing,
                gui.displayed_cursor,
                gui.pending_full_redraw,
                gui.event_queue,
                gui.needs_frame
                    .swap(false, core::sync::atomic::Ordering::AcqRel),
            );
            gui.active = true;
            gui.windows = [const { Window::empty() }; super::super::MAX_WINDOWS];
            let mut window = Window::empty();
            window.id = 42;
            window.owner = 7;
            window.x = 100;
            window.y = 100;
            window.width = 240;
            window.height = 180;
            window.visible = true;
            gui.windows[0] = window;
            gui.z_order = [1, 2, 3, 4, 5, 6, 7, 0];
            gui.focused = Some(gui.windows[0].id);
            gui.cursor = (90, 90);
            gui.mouse_buttons = 0;
            gui.launcher_open = true;
            gui.dragging = None;
            gui.resizing = None;
            gui.displayed_cursor = gui.cursor;
            gui.pending_full_redraw = false;
            gui.event_queue = EventQueue::new();
            saved
        };

        push_mouse(120, 130, 1, 0);

        {
            let gui = state().lock();
            assert!(!gui.launcher_open);
            assert!(gui.pending_full_redraw);
            assert!(gui.needs_frame.load(core::sync::atomic::Ordering::Acquire));
        }
        push_mouse(120, 130, 0, 0);
        push_mouse(338, 278, 1, 0);
        push_mouse(358, 288, 1, 0);
        push_mouse(368, 298, 1, 0);
        {
            let mut gui = state().lock();
            assert_eq!(gui.pop_event(7), Some(GuiEvent::Resized {
                width: 270,
                height: 200,
            }));

            gui.active = saved.0;
            gui.windows = saved.1;
            gui.z_order = saved.2;
            gui.focused = saved.3;
            gui.cursor = saved.4;
            gui.mouse_buttons = saved.5;
            gui.launcher_open = saved.6;
            gui.dragging = saved.7;
            gui.resizing = saved.8;
            gui.displayed_cursor = saved.9;
            gui.pending_full_redraw = saved.10;
            gui.event_queue = saved.11;
            gui.needs_frame
                .store(saved.12, core::sync::atomic::Ordering::Release);
        }
    }

    #[test_case]
    fn click_events_displace_queued_mouse_motion_when_the_queue_is_full() {
        let mut events = EventQueue::new();
        for key in 0..30 {
            events.push(3, GuiEvent::Key(key));
        }
        events.push(
            3,
            GuiEvent::Mouse {
                x: 10,
                y: 20,
                buttons: 0,
                wheel_delta: 0,
            },
        );
        for key in 30..EVENT_CAPACITY as u8 - 1 {
            events.push(3, GuiEvent::Key(key));
        }
        events.push_click(
            3,
            GuiEvent::Click {
                x: 15,
                y: 25,
                button: 1,
            },
        );

        for key in 0..EVENT_CAPACITY as u8 - 1 {
            assert_eq!(events.pop(3), Some(GuiEvent::Key(key)));
        }
        assert_eq!(
            events.pop(3),
            Some(GuiEvent::Click {
                x: 15,
                y: 25,
                button: 1,
            })
        );
        assert_eq!(events.pop(3), None);
    }

    #[test_case]
    fn mouse_coalescing_preserves_button_release_transitions() {
        let mut events = EventQueue::new();
        events.push(
            3,
            GuiEvent::Mouse {
                x: 10,
                y: 20,
                buttons: 1,
                wheel_delta: 0,
            },
        );
        events.push(
            3,
            GuiEvent::Mouse {
                x: 11,
                y: 21,
                buttons: 1,
                wheel_delta: 0,
            },
        );
        events.push(
            3,
            GuiEvent::Mouse {
                x: 12,
                y: 22,
                buttons: 0,
                wheel_delta: 0,
            },
        );

        assert_eq!(
            events.pop(3),
            Some(GuiEvent::Mouse {
                x: 11,
                y: 21,
                buttons: 1,
                wheel_delta: 0,
            })
        );
        assert_eq!(
            events.pop(3),
            Some(GuiEvent::Mouse {
                x: 12,
                y: 22,
                buttons: 0,
                wheel_delta: 0,
            })
        );
        assert_eq!(events.pop(3), None);

        events.push(
            3,
            GuiEvent::Mouse {
                x: 13,
                y: 23,
                buttons: 0,
                wheel_delta: 0,
            },
        );
        events.push(
            3,
            GuiEvent::Mouse {
                x: 14,
                y: 24,
                buttons: 0,
                wheel_delta: 0,
            },
        );
        assert_eq!(
            events.pop(3),
            Some(GuiEvent::Mouse {
                x: 14,
                y: 24,
                buttons: 0,
                wheel_delta: 0,
            })
        );
        assert_eq!(events.pop(3), None);
    }
}
