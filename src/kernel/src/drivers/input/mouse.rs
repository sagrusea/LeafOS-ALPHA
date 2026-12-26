use crate::{framebuffer, gui};
use x86_64::instructions::port::Port;

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const COMMAND: u16 = 0x64;
const EVENT_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MouseEvent {
    x: i32,
    y: i32,
    buttons: u8,
    button_changed: bool,
    wheel_delta: i32,
}

struct MouseEventQueue {
    entries: [Option<MouseEvent>; EVENT_CAPACITY],
    head: usize,
    length: usize,
}

impl MouseEventQueue {
    const fn new() -> Self {
        Self {
            entries: [None; EVENT_CAPACITY],
            head: 0,
            length: 0,
        }
    }

    fn push(&mut self, event: MouseEvent) {
        if self.length > 0 {
            let last = (self.head + self.length - 1) % EVENT_CAPACITY;
            if let Some(previous) = self.entries[last]
                && previous.buttons == event.buttons
                && !previous.button_changed
                && !event.button_changed
                && previous.wheel_delta == 0
                && event.wheel_delta == 0
            {
                self.entries[last] = Some(event);
                return;
            }
        }
        if self.length == EVENT_CAPACITY {
            if !event.button_changed {
                return;
            }
            // An interrupt can arrive while a long frame is being painted.
            // Reclaim a motion/wheel sample before losing a button edge.
            // If all slots are edges, retain the newest hardware state.
            let victim = (0..self.length).find(|&offset| {
                self.entries[(self.head + offset) % EVENT_CAPACITY]
                    .is_some_and(|e| !e.button_changed)
            }).unwrap_or(0);
            for offset in victim..self.length - 1 {
                let i = (self.head + offset) % EVENT_CAPACITY;
                self.entries[i] = self.entries[(i + 1) % EVENT_CAPACITY];
            }
            self.length -= 1;
        }
        let tail = (self.head + self.length) % EVENT_CAPACITY;
        self.entries[tail] = Some(event);
        self.length += 1;
    }

    fn pop(&mut self) -> Option<MouseEvent> {
        if self.length == 0 {
            return None;
        }
        let event = self.entries[self.head].take();
        self.head = (self.head + 1) % EVENT_CAPACITY;
        self.length -= 1;
        event
    }
}

struct Mouse {
    packet: [u8; 4],
    index: usize,
    packet_length: usize,
    x: i32,
    y: i32,
    buttons: u8,
}

impl Mouse {
    const fn new() -> Self {
        Self {
            packet: [0; 4],
            index: 0,
            packet_length: 3,
            x: 640,
            y: 400,
            buttons: 0,
        }
    }

    fn byte(&mut self, value: u8) -> Option<MouseEvent> {
        if self.index == 0 && value & 0x08 == 0 {
            return None;
        }
        self.packet[self.index] = value;
        self.index += 1;
        if self.index != self.packet_length {
            return None;
        }
        self.index = 0;
        let flags = self.packet[0];
        let dx = i32::from(self.packet[1] as i8);
        let dy = i32::from(self.packet[2] as i8);
        let buttons = flags & 0x07;
        let button_changed = buttons != self.buttons;
        self.buttons = buttons;
        let (width, height) = gui::screen_dimensions();
        self.x = (self.x + dx).clamp(0, width.saturating_sub(1) as i32);
        self.y = (self.y - dy).clamp(0, height.saturating_sub(1) as i32);
        let wheel_delta = if self.packet_length == 4 {
            decode_wheel(self.packet[3])
        } else {
            0
        };
        Some(MouseEvent {
            x: self.x,
            y: self.y,
            buttons,
            button_changed,
            wheel_delta,
        })
    }
}

fn decode_wheel(byte: u8) -> i32 {
    i32::from((byte as i8) << 4 >> 4)
}

static MOUSE: crate::sync::Mutex<Mouse> = crate::sync::Mutex::new(Mouse::new());
static EVENTS: crate::sync::Mutex<MouseEventQueue> =
    crate::sync::Mutex::new(MouseEventQueue::new());

fn send_mouse_byte(command: &mut Port<u8>, data: &mut Port<u8>, value: u8) -> bool {
    unsafe {
        let mut status = Port::<u8>::new(STATUS);
        for _ in 0..100_000 {
            if status.read() & 0x02 == 0 {
                break;
            }
        }
        if status.read() & 0x02 != 0 {
            return false;
        }
        command.write(0xD4);
        for _ in 0..100_000 {
            if status.read() & 0x02 == 0 {
                break;
            }
        }
        if status.read() & 0x02 != 0 {
            return false;
        }
        data.write(value);
        for _ in 0..100_000 {
            if status.read() & 0x01 != 0 {
                return data.read() == 0xFA;
            }
        }
        false
    }
}

pub fn initialize() {
    if let Some((width, height)) = framebuffer::dimensions() {
        let mut mouse = MOUSE.lock();
        mouse.x = (width / 2) as i32;
        mouse.y = (height / 2) as i32;
    }
    unsafe {
        let mut status = Port::<u8>::new(STATUS);
        let mut command = Port::<u8>::new(COMMAND);
        let mut data = Port::<u8>::new(DATA);
        for _ in 0..100_000 {
            if status.read() & 1 == 0 {
                break;
            }
            let _ = data.read();
        }
        command.write(0xA8);
        command.write(0x20);
        for _ in 0..100_000 {
            if status.read() & 1 != 0 {
                break;
            }
        }
        let config = data.read() | 0x02;
        command.write(0x60);
        data.write(config);
        let wheel_mouse = {
            [200u8, 100, 80].into_iter().all(|rate| {
                send_mouse_byte(&mut command, &mut data, 0xF3)
                    && send_mouse_byte(&mut command, &mut data, rate)
            }) && send_mouse_byte(&mut command, &mut data, 0xF2)
                && status.read() & 0x01 != 0
                && matches!(data.read(), 0x03 | 0x04)
        };
        if wheel_mouse {
            MOUSE.lock().packet_length = 4;
        }
        let _ = send_mouse_byte(&mut command, &mut data, 0xF4);
    }
}

pub fn interrupt_byte() -> bool {
    let value = unsafe { Port::<u8>::new(DATA).read() };
    if let Some(event) = MOUSE.lock().byte(value) {
        if crate::drivers::usb::hid::mouse_active() {
            return false;
        }
        EVENTS.lock().push(event);
        true
    } else {
        false
    }
}

pub(crate) fn resume_at(x: i32, y: i32) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut mouse = MOUSE.lock();
        mouse.x = x;
        mouse.y = y;
        *EVENTS.lock() = MouseEventQueue::new();
    });
}

pub fn process_pending() {
    if crate::drivers::usb::hid::mouse_active() {
        return;
    }
    let mut pending: Option<MouseEvent> = None;
    for _ in 0..EVENT_CAPACITY {
        let event = EVENTS.lock().pop();
        let Some(event) = event else {
            break;
        };
        if let Some(previous) = pending
            && previous.buttons == event.buttons
            && !previous.button_changed
            && !event.button_changed
            && previous.wheel_delta == 0
            && event.wheel_delta == 0
        {
            pending = Some(event);
            continue;
        }
        if let Some(previous) = pending.replace(event) {
            gui::push_mouse(
                previous.x,
                previous.y,
                previous.buttons,
                previous.wheel_delta,
            );
        }
    }
    if let Some(event) = pending {
        gui::push_mouse(event.x, event.y, event.buttons, event.wheel_delta);
    }
}

pub fn run_service_task() {
    let mut trace = crate::drivers::input::elan_i2c::TraceWriter::new();
    loop {
        process_pending();
        crate::gui::flush_pending_gui_frame();
        crate::gui::lockscreen::process_pending();
        trace.flush();
        crate::time::timer::sleep_ticks(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn full_wrapped_queue_keeps_press_and_final_release_coordinates() {
        let mut events = MouseEventQueue::new();
        let press = MouseEvent {
            x: 10, y: 20, buttons: 1, button_changed: true, wheel_delta: 0,
        };
        events.push(press);
        events.pop();
        events.push(press);
        for _ in 1..EVENT_CAPACITY {
            events.push(MouseEvent { button_changed: false, wheel_delta: 1, ..press });
        }
        let release = MouseEvent { x: 250, y: 300, buttons: 0, ..press };
        events.push(release);
        assert_eq!(events.pop(), Some(press));
        for _ in 2..EVENT_CAPACITY {
            assert_eq!(events.pop().unwrap().buttons, 1);
        }
        assert_eq!(events.pop(), Some(release));
        assert_eq!(events.pop(), None);
    }

    #[test_case]
    fn queued_motion_coalesces_without_losing_button_transitions() {
        let mut events = MouseEventQueue::new();
        events.push(MouseEvent {
            x: 10,
            y: 20,
            buttons: 0,
            button_changed: false,
            wheel_delta: 0,
        });
        events.push(MouseEvent {
            x: 12,
            y: 22,
            buttons: 0,
            button_changed: false,
            wheel_delta: 0,
        });
        events.push(MouseEvent {
            x: 12,
            y: 22,
            buttons: 1,
            button_changed: true,
            wheel_delta: 0,
        });

        assert_eq!(
            events.pop(),
            Some(MouseEvent {
                x: 12,
                y: 22,
                buttons: 0,
                button_changed: false,
                wheel_delta: 0,
            })
        );
        assert_eq!(
            events.pop(),
            Some(MouseEvent {
                x: 12,
                y: 22,
                buttons: 1,
                button_changed: true,
                wheel_delta: 0,
            })
        );
        assert_eq!(events.pop(), None);
    }

    #[test_case]
    fn wheel_data_is_sign_extended_and_up_is_positive() {
        assert_eq!(decode_wheel(0x01), 1);
        assert_eq!(decode_wheel(0x0f), -1);
        assert_eq!(decode_wheel(0x00), 0);
    }
}
