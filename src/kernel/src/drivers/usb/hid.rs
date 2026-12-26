//! USB HID keyboard and mouse driver.
//!
//! Selects the HID protocol and sends SET_IDLE (0, 0), then polls the
//! Interrupt IN endpoints from a detached kernel service task (`spawn_detached`).
//! - 8-byte boot keyboard reports -> ASCII / navigation bytes -> `drivers::input::enqueue` + `gui::push_key`.
//! - Relative mouse reports use the device layout or the fixed boot format.

use crate::drivers::input::elan_i2c::MouseLayout;
use crate::sync::Mutex;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::core::setup_packet;
use super::xhci;

const HID_REQ_SET_IDLE: u8 = 0x0A;
const HID_REQ_SET_PROTOCOL: u8 = 0x0B;
const HID_PROTOCOL_BOOT: u16 = 0;
const HID_PROTOCOL_REPORT: u16 = 1;
const MAX_MOUSE_PACKET: usize = 64;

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
    motion: MouseMotion,
    layout: MouseFormat,
    device: (u16, u16),
    stats: MotionStats,
}

#[derive(Debug, Clone, Copy)]
enum MouseFormat {
    Boot,
    Report(MouseLayout),
    Gaming16,
}

impl MouseFormat {
    fn select(device: (u16, u16), iface: u8, packet: u16, layout: Option<MouseLayout>) -> Self {
        // YMS 3030BK interface 0 uses six bytes with no report ID. Keep
        // report protocol even if the generic descriptor parser falls back.
        if device == (0x1bcf, 0x08b8) && iface == 0 && packet >= 6
            && layout.is_none_or(|l| l.axis_widths() == (16, 16))
        {
            Self::Gaming16
        } else {
            layout.map_or(Self::Boot, Self::Report)
        }
    }
}

#[derive(Default)]
struct MotionStats {
    // Left, right, up, down. Keep only the largest sample for each
    // direction since the last hardware report, never a history of input.
    peaks: [(u32, u32); 4],
}

impl MotionStats {
    fn record(&mut self, counts: [i32; 2], pixels: [i32; 2]) {
        for axis in 0..2 {
            let index = 2 * axis + usize::from(counts[axis] > 0);
            let sample = (counts[axis].unsigned_abs(), pixels[axis].unsigned_abs());
            self.peaks[index] = self.peaks[index].max(sample);
        }
    }
}

pub(crate) fn append_mouse_info(report: &mut alloc::string::String) {
    use core::fmt::Write;
    let mut mice = MICE.lock();
    let Some(mouse) = mice.last_mut() else {
        report.push_str("USB mouse: inactive\n");
        return;
    };
    let (vid, pid) = mouse.device;
    let layout = mouse.layout;
    let stats = core::mem::take(&mut mouse.stats);
    drop(mice);
    let _ = write!(report, "USB mouse: {vid:04x}:{pid:04x} ");
    match layout {
        MouseFormat::Report(layout) => {
            let (x, y) = layout.axis_widths();
            let _ = writeln!(report, "HID {x}/{y} bit");
        }
        MouseFormat::Gaming16 => report.push_str("16-bit LE\n"),
        MouseFormat::Boot => report.push_str("boot 8/8 bit\n"),
    }
    report.push_str("Peak counts/pixels:");
    for (name, (count, pixels)) in ["L", "R", "U", "D"].into_iter().zip(stats.peaks) {
        let _ = write!(report, " {name} {count}/{pixels}");
    }
    report.push('\n');
}

impl HidMouse {
    fn decode(&self, packet: &[u8]) -> Option<(u8, [i32; 2], i32)> {
        match self.layout {
            MouseFormat::Report(layout) => return layout.decode(packet),
            MouseFormat::Gaming16 => {
                let &[buttons, xl, xh, yl, yh, wheel] = packet else { return None };
                return Some((
                    buttons & 7,
                    [
                        i32::from(i16::from_le_bytes([xl, xh])),
                        i32::from(i16::from_le_bytes([yl, yh])),
                    ],
                    i32::from(wheel as i8),
                ));
            }
            MouseFormat::Boot => {}
        }
        let [buttons, x, y, extra @ ..] = packet else { return None };
        Some((
            buttons & 7,
            [i32::from(*x as i8), i32::from(*y as i8)],
            i32::from(extra.first().copied().unwrap_or(0) as i8),
        ))
    }
}

#[derive(Default)]
struct MouseMotion {
    remainder: [i32; 2],
    previous: [i32; 2],
    last_tick: u64,
}

impl MouseMotion {
    fn scale(&mut self, counts: [i32; 2], now: u64) -> [i32; 2] {
        let recent = now.wrapping_sub(self.last_tick) <= crate::time::timer::TICKS_PER_SECOND / 20;
        self.last_tick = now;
        let mut pixels = [0; 2];
        for axis in 0..2 {
            let raw = counts[axis];
            let prev = self.previous[axis];
            self.previous[axis] = raw;
            // Near-limit reports can be spurious. Accept sustained fast swipes
            // in the same direction, without discarding motion on the other axis.
            if raw.abs() >= 96 && !(recent && prev.abs() >= 24 && prev.signum() == raw.signum()) {
                continue;
            }
            // Keep fractional pixels so slow one-count movements still add up.
            let quarters = 3 * raw.clamp(-48, 48) + self.remainder[axis];
            pixels[axis] = quarters / 4;
            self.remainder[axis] = quarters % 4;
        }
        pixels
    }
}

static KEYBOARD: Mutex<Option<HidKeyboard>> = Mutex::new(None);
static MICE: Mutex<Vec<HidMouse>> = Mutex::new(Vec::new());
static MOUSE_ACTIVE: AtomicBool = AtomicBool::new(false);

fn configure_protocol(slot_id: u8, iface_num: u8, protocol: u16) -> Result<(), xhci::UsbError> {
    let proto_setup = setup_packet(0x21, HID_REQ_SET_PROTOCOL, protocol, u16::from(iface_num), 0);
    xhci::with_controller(|ctrl| ctrl.control_transfer(slot_id, proto_setup, false, None))?;

    // SET_IDLE(duration = 0, report_id = 0)
    let idle_setup = setup_packet(0x21, HID_REQ_SET_IDLE, 0, u16::from(iface_num), 0);
    let _ = xhci::with_controller(|ctrl| ctrl.control_transfer(slot_id, idle_setup, false, None));
    Ok(())
}

pub fn attach_keyboard(slot_id: u8, iface_num: u8, dci: u8, max_packet: u16) {
    if KEYBOARD.lock().is_some() {
        return;
    }
    let _ = configure_protocol(slot_id, iface_num, HID_PROTOCOL_BOOT);
    *KEYBOARD.lock() = Some(HidKeyboard {
        slot_id,
        dci,
        max_packet: max_packet.max(8),
        prev_report: [0; 8],
    });
}

fn mouse_layout(slot_id: u8, iface_num: u8, len: u16, max_packet: usize) -> Option<MouseLayout> {
    if !(1..=1024).contains(&len) {
        return None;
    }
    let mut desc = alloc::vec![0; usize::from(len)];
    // GET_DESCRIPTOR(Report) targets the interface, not the device.
    let setup = setup_packet(0x81, 6, 0x2200, u16::from(iface_num), len);
    let n = xhci::with_controller(|ctrl| {
        ctrl.control_transfer(slot_id, setup, true, Some(&mut desc))
    }).ok()?;
    if n != desc.len() {
        return None;
    }
    MouseLayout::relative(&desc, max_packet)
}

pub fn attach_mouse(
    slot_id: u8,
    iface_num: u8,
    dci: u8,
    max_packet: u16,
    descriptor_len: u16,
    device: (u16, u16),
) -> Result<(), xhci::UsbError> {
    if max_packet < 3 {
        return Err(xhci::UsbError::DescriptorError);
    }
    let max_packet = max_packet.min(MAX_MOUSE_PACKET as u16);
    let parsed = mouse_layout(slot_id, iface_num, descriptor_len, usize::from(max_packet));
    let mut layout = MouseFormat::select(device, iface_num, max_packet, parsed);
    if matches!(layout, MouseFormat::Boot)
        || configure_protocol(slot_id, iface_num, HID_PROTOCOL_REPORT).is_err()
    {
        configure_protocol(slot_id, iface_num, HID_PROTOCOL_BOOT)?;
        layout = MouseFormat::Boot;
    }
    crate::serial_println!("[USB] mouse slot {} report layout: {:?}", slot_id, layout);
    MICE.lock().push(HidMouse {
        slot_id,
        dci,
        max_packet,
        layout,
        device,
        stats: MotionStats::default(),
        motion: MouseMotion::default(),
    });
    MOUSE_ACTIVE.store(true, Ordering::Release);
    if crate::gui::is_active() {
        let (x, y) = crate::gui::cursor_position();
        crate::gui::push_usb_mouse(x, y, 0, 0);
    }
    Ok(())
}

pub fn mouse_active() -> bool {
    MOUSE_ACTIVE.load(Ordering::Acquire)
}

pub(super) fn detach(slot_id: u8) {
    let mut keyboard = KEYBOARD.lock();
    if keyboard.as_ref().is_some_and(|k| k.slot_id == slot_id) {
        *keyboard = None;
    }
    drop(keyboard);

    detach_mouse(slot_id);
}

fn detach_mouse(slot_id: u8) {
    let mut mice = MICE.lock();
    let selected = mice.last().is_some_and(|m| m.slot_id == slot_id);
    mice.retain(|m| m.slot_id != slot_id);
    let fallback = mice.is_empty();
    drop(mice);
    if selected {
        // Release held buttons even when unplugged in the middle of a drag.
        let (x, y) = crate::gui::cursor_position();
        crate::gui::push_usb_mouse(x, y, 0, 0);
        if fallback {
            crate::drivers::mouse::resume_at(x, y);
            crate::drivers::input::elan_i2c::resume_at(x, y);
            MOUSE_ACTIVE.store(false, Ordering::Release);
        }
    }
}

pub fn has_devices() -> bool {
    KEYBOARD.lock().is_some() || mouse_active()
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
    let mut keyboard = KEYBOARD.lock();
    let Some(kbd) = keyboard.as_mut() else {
        return;
    };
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
    drop(keyboard);

    for &usage in &report[2..n.min(8)] {
        if usage == 0 || prev[2..].contains(&usage) {
            continue;
        }
        // Either GUI modifier plus the physical L key.
        if modifiers & 0x88 != 0 && usage == 0x0F {
            crate::gui::lockscreen::lock_screen();
            continue;
        }
        if crate::gui::lockscreen::is_visible() {
            if let Some(byte) = translate_hid_usage(usage, modifiers) {
                crate::gui::lockscreen::handle_key(byte);
            }
            continue;
        }
        if alt && usage == 0x2B {
            crate::gui::cycle_focus(shift);
            continue;
        }
        if let Some(byte) = translate_hid_usage(usage, modifiers) {
            let shortcut = crate::drivers::input::clipboard_key(byte, shift);
            let handled = crate::gui::push_key(shortcut.unwrap_or(byte));
            if !handled || shortcut.is_none() {
                crate::drivers::input::enqueue(byte);
            }
            crate::tasking::scheduler::wake_all_blocked_tasks();
        }
    }
}

fn poll_mouse() {
    let mice = MICE.lock();
    let Some(mouse) = mice.last() else {
        return;
    };
    let mut report = [0u8; MAX_MOUSE_PACKET];
    let len = usize::from(mouse.max_packet).min(report.len());

    let slot_id = mouse.slot_id;
    let dci = mouse.dci;
    drop(mice);
    let n = match xhci::with_controller(|ctrl| {
        ctrl.poll_interrupt_in(slot_id, dci, &mut report[..len])
    }) {
        Ok(Some(n)) => n,
        Ok(_) => return,
        Err(err) => {
            crate::serial_println!("[USB] mouse slot {} failed: {:?}", slot_id, err);
            detach_mouse(slot_id);
            return;
        }
    };

    let (buttons, [dx, dy], wheel) = {
        let mut mice = MICE.lock();
        let Some(mouse) = mice.last_mut() else { return };
        let Some((buttons, counts, wheel)) = mouse.decode(&report[..n]) else { return };
        let delta = mouse.motion.scale(counts, crate::time::timer::ticks());
        mouse.stats.record(counts, delta);
        (buttons, delta, wheel)
    };

    let (width, height) = crate::gui::screen_dimensions();
    let (x, y) = crate::gui::cursor_position();
    let x = (x + dx).clamp(0, width.saturating_sub(1) as i32);
    let y = (y + dy).clamp(0, height.saturating_sub(1) as i32);

    crate::gui::push_usb_mouse(x, y, buttons, wheel);
    crate::tasking::scheduler::wake_all_blocked_tasks();
}

/// Detached kernel service task that polls USB HID keyboard and mouse endpoints.
pub fn run_service_task() {
    let mut ports = xhci::PortMonitor::new();
    loop {
        ports.poll();
        poll_keyboard();
        poll_mouse();
        crate::time::timer::sleep_ticks(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mouse(layout: Option<MouseLayout>) -> HidMouse {
        HidMouse {
            slot_id: 1,
            dci: 3,
            max_packet: 8,
            motion: MouseMotion::default(),
            layout: layout.map_or(MouseFormat::Boot, MouseFormat::Report),
            device: (0, 0),
            stats: MotionStats::default(),
        }
    }

    #[test_case]
    fn gaming_mouse_sign_extends_both_axes_before_scaling() {
        let mut mouse = test_mouse(None);
        mouse.layout = MouseFormat::select((0x1bcf, 0x08b8), 0, 8, None);
        assert_eq!(mouse.decode(&[0, 0xff, 0xff, 0xfe, 0xff, 1]), Some((0, [-1, -2], 1)));
        assert_eq!(mouse.decode(&[0, 0xff, 0xff]), None);
        for value in 1..=48i16 {
            let mut distance = [0; 2];
            for v in [value, -value] {
                let [lo, hi] = v.to_le_bytes();
                let (_, counts, _) = mouse.decode(&[0, lo, hi, lo, hi, 0]).unwrap();
                let delta = mouse.motion.scale(counts, 1);
                distance[0] += delta[0];
                distance[1] += delta[1];
            }
            assert_eq!(distance, [0, 0]);
        }
    }

    #[test_case]
    fn mouse_stats_keep_opposite_directions_separate() {
        let mut stats = MotionStats::default();
        stats.record([-16, 8], [-12, 6]);
        stats.record([4, -127], [3, 0]);
        stats.record([-1, 0], [0, 0]);
        assert_eq!(stats.peaks, [(16, 12), (4, 3), (127, 0), (8, 6)]);
    }

    #[test_case]
    fn boot_mouse_opposite_movements_cancel() {
        let mut mouse = test_mouse(None);
        for count in 1..=48u8 {
            let neg = count.wrapping_neg();
            let (_, a, _) = mouse.decode(&[0, count, count]).unwrap();
            let (_, b, _) = mouse.decode(&[0, neg, neg]).unwrap();
            let forward = mouse.motion.scale(a, 1);
            let back = mouse.motion.scale(b, 2);
            assert_eq!(back, [-forward[0], -forward[1]]);
        }
    }

    #[test_case]
    fn signed_mouse_fields_follow_width_offset_and_report_id() {
        for (bits, positive, negative) in [
            (8, &[4, 8][..], &[0xfc, 0xf8][..]),
            (12, &[4, 0x80, 0][..], &[0xfc, 0x8f, 0xff][..]),
            (16, &[4, 0, 8, 0][..], &[0xfc, 0xff, 0xf8, 0xff][..]),
        ] {
            let desc = [
                0x05, 1, 0x09, 2, 0xa1, 1, 0x85, 7, // Mouse, report ID 7
                0x05, 9, 0x75, 1, 0x95, 8, 0x81, 2, // eight buttons
                0x05, 1, 0x09, 0x30, 0x09, 0x31, 0x75, bits, 0x95, 2, 0x81, 6,
                0x09, 0x38, 0x75, 8, 0x95, 1, 0x81, 6, 0xc0, // wheel
            ];
            let layout = MouseLayout::relative(&desc, 8).unwrap();
            let mouse = test_mouse(Some(layout));
            for (bytes, expected) in [(positive, [4, 8]), (negative, [-4, -8])] {
                let mut packet = alloc::vec![7, 1];
                packet.extend_from_slice(bytes);
                assert_eq!(mouse.decode(&packet), None);
                packet.push(0xff);
                assert_eq!(mouse.decode(&packet), Some((1, expected, -1)));
                packet[0] = 8;
                assert_eq!(mouse.decode(&packet), None);
            }
        }
    }

    #[test_case]
    fn mouse_keeps_fractional_motion_in_both_directions() {
        let mut motion = MouseMotion::default();
        assert_eq!(motion.scale([1, -1], 1), [0, 0]);
        for tick in 2..=4 {
            assert_eq!(motion.scale([1, -1], tick), [1, -1]);
        }
        assert_eq!(motion.scale([-4, 4], 5), [-3, 3]);
    }

    #[test_case]
    fn mouse_rejects_isolated_spikes_and_bounds_fast_swipes() {
        let mut motion = MouseMotion::default();
        assert_eq!(motion.scale([8, -128], 1), [6, 0]);
        assert_eq!(motion.scale([0, 4], 2), [0, 3]);
        assert_eq!(motion.scale([0, -127], 3), [0, 0]);
        assert_eq!(motion.scale([0, -127], 4), [0, -36]);
        assert_eq!(motion.scale([0, 127], 5), [0, 0]);
        assert_eq!(motion.scale([0, 127], 100), [0, 0]);
    }

    #[test_case]
    fn translates_letters_digits_ctrl_and_arrows() {
        assert_eq!(translate_hid_usage(0x04, 0), Some(b'a'));
        assert_eq!(translate_hid_usage(0x04, 0x02), Some(b'A'));
        assert_eq!(translate_hid_usage(0x06, 0x01), Some(0x03)); // Ctrl+C
        assert_eq!(translate_hid_usage(0x1B, 0x01), Some(0x18)); // Ctrl+X
        assert_eq!(translate_hid_usage(0x19, 0x01), Some(0x16)); // Ctrl+V
        assert_eq!(translate_hid_usage(0x04, 0x01), Some(0x01)); // Ctrl+A
        assert_eq!(translate_hid_usage(0x1E, 0x02), Some(b'!'));
        assert_eq!(translate_hid_usage(0x50, 0), Some(0x80)); // Left
        assert_eq!(translate_hid_usage(0x4F, 0), Some(0x81)); // Right
        assert_eq!(translate_hid_usage(0x52, 0), Some(0x82)); // Up
        assert_eq!(translate_hid_usage(0x51, 0), Some(0x83)); // Down
    }
}
