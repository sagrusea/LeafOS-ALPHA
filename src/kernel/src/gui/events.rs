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

// Reserve room for down, click, latest held motion and up even if the
// normal queue is saturated with keys. No allocations on the input path.
const QUEUE_SLOTS: usize = EVENT_CAPACITY + 4 * super::MAX_WINDOWS;

#[derive(Clone, Copy)]
struct QueuedEvent {
    owner: u64,
    event: GuiEvent,
    transition: bool,
}

impl QueuedEvent {
    fn motion(self) -> bool {
        !self.transition && matches!(self.event, GuiEvent::Mouse { wheel_delta: 0, .. })
    }
}

#[derive(Clone, Copy)]
pub(super) struct EventQueue {
    entries: [Option<QueuedEvent>; QUEUE_SLOTS],
    length: usize,
}

impl EventQueue {
    pub(super) const fn new() -> Self {
        Self { entries: [None; QUEUE_SLOTS], length: 0 }
    }

    pub(super) fn push(&mut self, owner: u64, event: GuiEvent) {
        self.insert(owner, event, false);
    }

    pub(super) fn push_click(&mut self, owner: u64, event: GuiEvent) {
        self.insert(owner, event, true);
    }

    fn insert(&mut self, owner: u64, event: GuiEvent, transition: bool) {
        let next = QueuedEvent { owner, event, transition };
        if !transition && let GuiEvent::Mouse { buttons, wheel_delta: 0, .. } = event
            && let Some(last) = self.entries[..self.length].iter_mut().rev().flatten()
                .find(|e| e.owner == owner)
            && last.motion()
            && matches!(last.event, GuiEvent::Mouse { buttons: b, .. } if b == buttons)
        {
            *last = next;
            return;
        }

        if self.length >= EVENT_CAPACITY {
            let held = matches!(event, GuiEvent::Mouse { buttons, wheel_delta: 0, .. } if buttons != 0);
            if !transition && !held {
                return;
            }
            // Displace hover before using the reserve. Never turn a release
            // into a later hover or discard an unrelated owner's last up.
            let queued = &self.entries[..self.length];
            let hover = queued.iter().position(|e| e.is_some_and(|e|
                e.motion() && matches!(e.event, GuiEvent::Mouse { buttons: 0, .. })));
            if let Some(i) = hover {
                self.remove_at(i);
            } else if self.length == QUEUE_SLOTS {
                let victim = queued.iter().position(|e| e.is_some_and(QueuedEvent::motion))
                    .or_else(|| queued.iter().position(|e| e.is_some_and(|e|
                        e.owner == owner && e.transition)))
                    .or_else(|| queued.iter().position(|e| e.is_some_and(|e|
                        matches!(e.event, GuiEvent::Click { .. }))));
                if let Some(i) = victim {
                    self.remove_at(i);
                } else if transition {
                    self.remove_at(0);
                } else {
                    return;
                }
            }
        }
        self.entries[self.length] = Some(next);
        self.length += 1;
    }

    fn remove_at(&mut self, index: usize) -> Option<QueuedEvent> {
        let removed = self.entries[index];
        self.entries.copy_within(index + 1..self.length, index);
        self.length -= 1;
        self.entries[self.length] = None;
        removed
    }

    pub(super) fn pop(&mut self, owner: u64) -> Option<GuiEvent> {
        let index = self.entries[..self.length].iter()
            .position(|e| e.is_some_and(|e| e.owner == owner))?;
        self.remove_at(index).map(|e| e.event)
    }

    pub(super) fn clear(&mut self) {
        self.length = 0;
    }

    pub(super) fn remove_owner(&mut self, owner: u64) {
        let mut kept = 0;
        for i in 0..self.length {
            if self.entries[i].is_some_and(|e| e.owner != owner) {
                self.entries[kept] = self.entries[i];
                kept += 1;
            }
        }
        self.length = kept;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DockAction {
    Terminal,
    Edit,
    Info,
    Calculator,
    Files,
    Settings,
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
        5 => Some(DockAction::Settings),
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
        DockAction::Settings => 5,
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
        DockAction::Settings,
    ]
    .into_iter()
    .enumerate()
    .find_map(|(index, action)| {
        point_in_rect(x, y, dock_button_bounds(index, dock)).then_some(action)
    })
}

fn local_mouse_coordinates(gui: &GuiState, owner: u64, x: i32, y: i32) -> (i32, i32) {
    if let Some(window) = gui.windows.iter().find(|w|
        Some(w.id) == gui.pointer_capture && w.owner == owner)
    {
        return (x.saturating_sub(window.x as i32), y.saturating_sub(window.y as i32));
    }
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
    if let Some(window) = gui.windows.iter().find(|w| Some(w.id) == gui.pointer_capture) {
        return window.owner;
    }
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
    gui.event_queue.insert(
        owner,
        GuiEvent::Mouse {
            x: event_x,
            y: event_y,
            buttons,
            wheel_delta,
        },
        buttons != previous_buttons,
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

// The app ABI represents cancellation as a final button-up at the last
// captured coordinates. Do not send a click or retarget the remainder.
pub(super) fn cancel_capture(gui: &mut GuiState) {
    if let Some(id) = gui.pointer_capture {
        if let Some(owner) = gui.windows.iter().find(|w| w.id == id).map(|w| w.owner) {
            let (x, y) = gui.cursor;
            enqueue_pointer_events(gui, owner, x, y, 0, gui.mouse_buttons, 0);
        }
        gui.pointer_capture = None;
    }
}

// Return whether a task waiting for input may need waking. Captured title-bar
// motion only queues a desktop frame, which the GUI service already polls.
pub(super) fn push_mouse(x: i32, y: i32, buttons: u8, wheel_delta: i32) -> bool {
    if super::lockscreen::handle_mouse(x, y, buttons) {
        return true;
    }
    let captured_motion;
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
            return false;
        }
        old_cursor = gui.cursor;
        let old_focus = gui.focused;
        let old_buttons = gui.mouse_buttons;
        captured_motion = gui.dragging.is_some() && buttons == 1 && old_buttons == 1
            && wheel_delta == 0;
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
        let captured = gui.pointer_capture;
        let click_started = captured.is_none() && buttons & 1 != 0 && old_buttons & 1 == 0;
        let cpu = gui.show_cpu_usage;
        let volume_pointer = captured.is_none()
            && gui.volume.pointer(screen.0, false, cpu, (x, y), click_started, buttons & 1 != 0);
        let system_layer_pointer = volume_pointer || pointer_in_top_bar
            || pointer_in_dock
            || pointer_in_switcher
            || pointer_in_launcher_menu;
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
            if volume_pointer {
                launcher_changed |= core::mem::take(&mut gui.launcher_open);
                ui_changed |= gui.switcher.take().is_some();
            } else if pointer_in_launcher_menu {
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
                    7 => launch_action = Some(DockAction::Settings),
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

        // Apply the release sample's coordinates before ending a move or resize.
        if buttons & 1 == 0 {
            drag_ended = gui.dragging.take().is_some() || gui.resizing.is_some();
            gui.resizing = None;
        }
        let hit_slot = if let Some(id) = captured {
            gui.windows.iter().position(|w| w.visible && w.id == id)
        } else if system_layer_pointer {
            None
        } else {
            gui.z_order.iter().rev().copied().find(|&slot| {
                let window = &gui.windows[slot];
                window.visible
                    && point_in_rect(x, y, (window.x, window.y, window.width, window.height))
            })
        };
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

        // Test the old bounds. After maximize, the same screen position
        // can lie inside the client, but this press belongs to the title bar.
        let title_press = click_started && hit_slot.is_some_and(|slot| {
            y < gui.windows[slot].y.saturating_add(WINDOW_TITLE_BAR_HEIGHT) as i32
        });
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
        if old_buttons == 0 && buttons != 0 && !title_press
            && gui.dragging.is_none() && gui.resizing.is_none()
        {
            gui.pointer_capture = hit_slot.map(|slot| gui.windows[slot].id);
        }
        // The window manager captured the title press. Sending the held
        // motion to the app can trigger a second redraw on every drag sample.
        if gui.pointer_capture.is_some()
            || (!system_layer_pointer && old_buttons == 0 && buttons == 0 && !drag_ended)
        {
            let owner = pointer_event_owner(&gui, hit_slot, effective_wheel_delta);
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
        if buttons == 0 {
            gui.pointer_capture = None;
        }
        let needs_render = gui.cursor != old_cursor
            || gui.volume.dirty()
            || focus_changed
            || geometry_damage.is_some()
            || drag_ended
            || scroll_owner.is_some()
            || launcher_changed
            || ui_changed
            || launch_action.is_some();
        if needs_render {
            // Move a hardware cursor at input cadence. Never wait for the
            // canvas while holding GUI state (the renderer locks in reverse).
            // Serializing with partial paints keeps their cursor snapshots
            // from restoring an older position after this update.
            if gui.cursor != old_cursor && x >= 0 && y >= 0
                && let Some(_canvas) = super::renderer::CANVAS_LOCK.try_lock()
                && framebuffer::try_move_pointer(gui.cursor)
            {
                gui.displayed_cursor = gui.cursor;
            }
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
            DockAction::Settings => "/apps/settings.app",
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
    !captured_motion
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
                gui.pointer_capture.take(),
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

        // A busy renderer must leave the latest movement queued and return
        // without blocking the input task or moving the displayed cursor.
        let canvas = super::super::renderer::CANVAS_LOCK.lock();
        push_mouse(50, 60, 0, 0);
        assert_eq!(state().lock().displayed_cursor, (10, 20));
        drop(canvas);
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
            gui.pointer_capture = saved.8;
            gui.needs_frame
                .store(saved.9, core::sync::atomic::Ordering::Release);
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
                gui.pointer_capture.take(),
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

        // The launcher covers the left part of the window's title bar.
        push_mouse(230, 130, 1, 0);

        {
            let gui = state().lock();
            assert!(!gui.launcher_open);
            assert!(gui.pending_full_redraw);
            assert!(gui.needs_frame.load(core::sync::atomic::Ordering::Acquire));
        }
        assert!(!push_mouse(240, 135, 1, 0));
        {
            let gui = state().lock();
            assert_eq!((gui.windows[0].x, gui.windows[0].y), (110, 105));
        }
        push_mouse(230, 130, 1, 0);
        assert!(push_mouse(230, 130, 0, 0));
        assert_eq!(state().lock().pop_event(7), None);
        push_mouse(338, 278, 1, 0);
        push_mouse(358, 288, 1, 0);
        push_mouse(368, 298, 1, 0);
        push_mouse(370, 300, 0, 0);
        {
            let mut gui = state().lock();
            assert_eq!(gui.pop_event(7), Some(GuiEvent::Resized {
                width: 272,
                height: 202,
            }));
            assert_eq!(gui.pop_event(7), None);
        }

        // Client capture must survive leaving the window, crossing another
        // window of the same app, a focus change and release on a system bar.
        push_mouse(140, 180, 1, 0);
        {
            let mut gui = state().lock();
            assert_eq!(gui.pointer_capture, Some(42));
            assert!(matches!(gui.pop_event(7), Some(GuiEvent::Mouse { buttons: 1, .. })));
            assert!(matches!(gui.pop_event(7), Some(GuiEvent::Click { .. })));
            let other = &mut gui.windows[1];
            other.id = 43;
            other.owner = 7;
            other.x = 400;
            other.y = 100;
            other.width = 200;
            other.height = 200;
            other.visible = true;
            gui.focused = Some(43);
        }
        push_mouse(440, 190, 1, 0);
        {
            let mut gui = state().lock();
            assert_eq!(gui.pop_event(7), Some(GuiEvent::Mouse {
                x: 340, y: 90, buttons: 1, wheel_delta: 0,
            }));
            gui.windows[1].owner = 8;
        }
        push_mouse(55, 10, 1, 0);
        push_mouse(60, 12, 0, 0);
        {
            let mut gui = state().lock();
            assert_eq!(gui.pop_event(7), Some(GuiEvent::Mouse {
                x: -45, y: -90, buttons: 1, wheel_delta: 0,
            }));
            assert_eq!(gui.pop_event(7), Some(GuiEvent::Mouse {
                x: -40, y: -88, buttons: 0, wheel_delta: 0,
            }));
            assert_eq!(gui.pop_event(8), None);
            assert_eq!(gui.pointer_capture, None);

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
            gui.pointer_capture = saved.12;
            gui.needs_frame
                .store(saved.13, core::sync::atomic::Ordering::Release);
        }
    }

    #[test_case]
    fn full_queue_and_continuous_resize_preserve_down_last_move_and_up() {
        let mut gui = GuiState::new();
        gui.windows[0].visible = true;
        gui.windows[0].owner = 7;
        for i in 0..EVENT_CAPACITY {
            gui.push_event(9, GuiEvent::Key(i as u8));
        }
        enqueue_pointer_events(&mut gui, 7, 10, 0, 1, 0, 0);
        for x in 11..=500 {
            enqueue_pointer_events(&mut gui, 7, x, 0, 1, 1, 0);
        }
        enqueue_pointer_events(&mut gui, 7, 501, 0, 0, 1, 0);
        for expected in [
            GuiEvent::Mouse { x: 10, y: 0, buttons: 1, wheel_delta: 0 },
            GuiEvent::Click { x: 10, y: 0, button: 1 },
            GuiEvent::Mouse { x: 500, y: 0, buttons: 1, wheel_delta: 0 },
            GuiEvent::Mouse { x: 501, y: 0, buttons: 0, wheel_delta: 0 },
        ] {
            gui.windows[0].notify_resize();
            assert!(matches!(gui.pop_event(7), Some(GuiEvent::Resized { .. })));
            gui.windows[0].notify_resize();
            assert_eq!(gui.pop_event(7), Some(expected));
        }
        for i in 0..EVENT_CAPACITY {
            assert_eq!(gui.pop_event(9), Some(GuiEvent::Key(i as u8)));
        }
    }

    #[test_case]
    fn cancel_capture_sends_one_release_that_hover_cannot_replace() {
        let mut gui = GuiState::new();
        gui.windows[0].id = 12;
        gui.windows[0].owner = 3;
        gui.windows[0].visible = true;
        gui.windows[0].x = 100;
        gui.pointer_capture = Some(12);
        gui.cursor = (95, 10);
        gui.mouse_buttons = 1;
        cancel_capture(&mut gui);
        cancel_capture(&mut gui);
        enqueue_pointer_events(&mut gui, 3, 300, 90, 0, 0, 0);
        assert_eq!(gui.pop_event(3), Some(GuiEvent::Mouse {
            x: -5, y: 10, buttons: 0, wheel_delta: 0,
        }));
        assert!(matches!(gui.pop_event(3), Some(GuiEvent::Mouse { y: 90, .. })));
        assert_eq!(gui.pop_event(3), None);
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
