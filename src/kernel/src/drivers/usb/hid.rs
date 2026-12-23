//! USB HID Boot Protocol Keyboard & Mouse Driver.
//!
//! Sends SET_PROTOCOL (Boot Protocol = 0) and SET_IDLE (0, 0), then polls the
//! Interrupt IN endpoints from a detached kernel service task (`spawn_detached`).
//! - 8-byte boot keyboard reports -> ASCII / navigation bytes -> `drivers::input::enqueue` + `gui::push_key`.
//! - 3/4-byte boot mouse reports -> cursor coordinates -> `gui::push_mouse`.

use crate::sync::{Mutex, Once};

use super::core::setup_packet;
use super::xhci;

const HID_REQ_SET_IDLE: u8 = 0x0A;
const HID_REQ_SET_PROTOCOL: u8 = 0x0B;
const HID_PROTOCOL_BOOT: u16 = 0;

struct HidKeyboard {
    slot_id: u8,
    dci: u8,
    max_packet: u16,
    prev_report: [u8; 8],
}

struct HidMouse {
    slot_id: u8,
    dci: u8,
    max_packet: u16,
    x: i32,
    y: i32,
}

static KEYBOARD: Once<Mutex<HidKeyboard>> = Once::new();
static MOUSE: Once<Mutex<HidMouse>> = Once::new();

fn configure_boot_protocol(slot_id: u8, iface_num: u8) {
    // SET_PROTOCOL(Boot = 0)
    let proto_setup = setup_packet(0x21, HID_REQ_SET_PROTOCOL, HID_PROTOCOL_BOOT, u16::from(iface_num), 0);
    let _ = xhci::with_controller(|ctrl| ctrl.control_transfer(slot_id, proto_setup, false, None));

    // SET_IDLE(duration = 0, report_id = 0)
    let idle_setup = setup_packet(0x21, HID_REQ_SET_IDLE, 0, u16::from(iface_num), 0);
    let _ = xhci::with_controller(|ctrl| ctrl.control_transfer(slot_id, idle_setup, false, None));
}

pub fn attach_keyboard(slot_id: u8, iface_num: u8, dci: u8, max_packet: u16) {
    if KEYBOARD.get().is_some() {
        return;
    }
    configure_boot_protocol(slot_id, iface_num);
    KEYBOARD.call_once(|| {
        Mutex::new(HidKeyboard {
            slot_id,
            dci,
            max_packet: max_packet.max(8),
            prev_report: [0; 8],
        })
    });
}

pub fn attach_mouse(slot_id: u8, iface_num: u8, dci: u8, max_packet: u16) {
    if MOUSE.get().is_some() {
        return;
    }
    configure_boot_protocol(slot_id, iface_num);
    let (w, h) = crate::framebuffer::dimensions().unwrap_or((1280, 800));
    MOUSE.call_once(|| {
        Mutex::new(HidMouse {
            slot_id,
            dci,
            max_packet: max_packet.clamp(3, 8),
            x: (w / 2) as i32,
            y: (h / 2) as i32,
        })
    });
}

pub fn has_devices() -> bool {
    KEYBOARD.get().is_some() || MOUSE.get().is_some()
}

/// Translate a single USB HID keyboard usage code (with modifier byte) into an
/// ASCII or LeafOS navigation byte (`0x80..=0x88`).
pub fn translate_hid_usage(usage: u8, modifiers: u8) -> Option<u8> {
    let shift = (modifiers & 0x22) != 0; // Left Shift (0x02) | Right Shift (0x20)
    let ctrl = (modifiers & 0x11) != 0;  // Left Ctrl (0x01) | Right Ctrl (0x10)

    match usage {
        0x04..=0x1D => {
            let base = b'a' + (usage - 0x04);
            if ctrl {
                Some((base - b'a') + 1)
            } else if shift {
                Some(base.to_ascii_uppercase())
            } else {
                Some(base)
            }
        }
        0x1E..=0x27 => {
            const UNSHIFTED: [u8; 10] = [b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'0'];
            const SHIFTED: [u8; 10] = [b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'(', b')'];
            let i = usize::from(usage - 0x1E);
            Some(if shift { SHIFTED[i] } else { UNSHIFTED[i] })
        }
        0x28 => Some(b'\n'),
        0x29 => Some(0x1B), // Escape
        0x2A => Some(0x08), // Backspace
        0x2B => Some(b'\t'),
        0x2C => Some(b' '),
        0x2D => Some(if shift { b'_' } else { b'-' }),
        0x2E => Some(if shift { b'+' } else { b'=' }),
        0x2F => Some(if shift { b'{' } else { b'[' }),
        0x30 => Some(if shift { b'}' } else { b']' }),
        0x31 => Some(if shift { b'|' } else { b'\\' }),
        0x33 => Some(if shift { b':' } else { b';' }),
        0x34 => Some(if shift { b'"' } else { b'\'' }),
        0x35 => Some(if shift { b'~' } else { b'`' }),
        0x36 => Some(if shift { b'<' } else { b',' }),
        0x37 => Some(if shift { b'>' } else { b'.' }),
        0x38 => Some(if shift { b'?' } else { b'/' }),
        // Navigation keys matching LeafOS arch/interrupts.rs encoding
        0x4A => Some(0x84), // Home
        0x4B => Some(0x87), // PageUp
        0x4C => Some(0x86), // Delete
        0x4D => Some(0x85), // End
        0x4E => Some(0x88), // PageDown
        0x4F => Some(0x81), // Right Arrow
        0x50 => Some(0x80), // Left Arrow
        0x51 => Some(0x83), // Down Arrow
        0x52 => Some(0x82), // Up Arrow
        _ => None,
    }
}

fn poll_keyboard() {
    let Some(kbd_mutex) = KEYBOARD.get() else {
        return;
    };
    let mut kbd = kbd_mutex.lock();
    let mut report = [0u8; 8];
    let len = usize::from(kbd.max_packet).min(report.len());

    let got = xhci::with_controller(|ctrl| {
        ctrl.poll_interrupt_in(kbd.slot_id, kbd.dci, &mut report[..len])
    });

    let Ok(Some(n)) = got else {
        return;
    };
    if n < 3 {
        return;
    }

    let modifiers = report[0];
    let alt = (modifiers & 0x44) != 0; // Left Alt (0x04) | Right Alt (0x40)
    let shift = (modifiers & 0x22) != 0;
    let prev = kbd.prev_report;
    kbd.prev_report = report;
    drop(kbd);

    for &usage in &report[2..n.min(8)] {
        if usage == 0 || prev[2..].contains(&usage) {
            continue;
        }
        if alt && usage == 0x2B {
            crate::gui::cycle_focus(shift);
            continue;
        }
        if let Some(byte) = translate_hid_usage(usage, modifiers) {
            crate::drivers::input::enqueue(byte);
            let _ = crate::gui::push_key(byte);
            crate::tasking::scheduler::wake_all_blocked_tasks();
        }
    }
}

fn poll_mouse() {
    let Some(mouse_mutex) = MOUSE.get() else {
        return;
    };
    let mut mouse = mouse_mutex.lock();
    let mut report = [0u8; 8];
    let len = usize::from(mouse.max_packet).min(report.len());

    let got = xhci::with_controller(|ctrl| {
        ctrl.poll_interrupt_in(mouse.slot_id, mouse.dci, &mut report[..len])
    });

    let Ok(Some(n)) = got else {
        return;
    };
    if n < 3 {
        return;
    }

    let buttons = report[0] & 0x07;
    let dx = i32::from(report[1] as i8);
    let dy = i32::from(report[2] as i8);
    let wheel = if n >= 4 { i32::from(report[3] as i8) } else { 0 };

    let (width, height) = crate::gui::screen_dimensions();
    mouse.x = (mouse.x + dx).clamp(0, width.saturating_sub(1) as i32);
    mouse.y = (mouse.y + dy).clamp(0, height.saturating_sub(1) as i32);
    let x = mouse.x;
    let y = mouse.y;
    drop(mouse);

    crate::gui::push_mouse(x, y, buttons, wheel);
    crate::tasking::scheduler::wake_all_blocked_tasks();
}

/// Detached kernel service task that polls USB HID keyboard and mouse endpoints.
pub fn run_service_task() {
    loop {
        poll_keyboard();
        poll_mouse();
        crate::time::timer::sleep_ticks(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn translates_letters_digits_ctrl_and_arrows() {
        assert_eq!(translate_hid_usage(0x04, 0), Some(b'a'));
        assert_eq!(translate_hid_usage(0x04, 0x02), Some(b'A'));
        assert_eq!(translate_hid_usage(0x06, 0x01), Some(0x03)); // Ctrl+C
        assert_eq!(translate_hid_usage(0x1E, 0x02), Some(b'!'));
        assert_eq!(translate_hid_usage(0x50, 0), Some(0x80)); // Left
        assert_eq!(translate_hid_usage(0x4F, 0), Some(0x81)); // Right
        assert_eq!(translate_hid_usage(0x52, 0), Some(0x82)); // Up
        assert_eq!(translate_hid_usage(0x51, 0), Some(0x83)); // Down
    }
}
