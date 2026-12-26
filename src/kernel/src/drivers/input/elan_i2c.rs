//! ELAN0618 I2C-HID Touchpad Driver (HID-over-I2C v1.0 / Precision Touchpad).
//!
//! Probes DesignWare I2C buses discovered by `drivers::bus::i2c_dw` for an I2C-HID
//! device (default address `0x15`, fallback `0x2C`), fetches the 30-byte HID
//! descriptor from register `0x0001`, powers on and resets the device, parses the
//! HID Report Descriptor to discover Touchpad (Precision Touchpad) and/or Mouse
//! input report layouts, enables Touchpad Input Mode when supported, and polls
//! input reports from a detached kernel service task.

use crate::drivers::bus::i2c_dw;
use crate::sync::{Mutex, Once};

const ELAN_VENDOR_ID: u16 = 0x04F3;
const HID_DESCRIPTOR_SIZE: usize = 30;
const HID_BCD_VERSION_1_0: u16 = 0x0100;

const CANDIDATE_ADDRS: [u8; 2] = [0x15, 0x2C];
const CANDIDATE_DESC_REGS: [u16; 2] = [0x0001, 0x0020];
const POWER_SETTLE_SPINS: usize = 5_000_000;

// HID-over-I2C command opcodes
const OPCODE_RESET: u8 = 0x01;
const OPCODE_SET_REPORT: u8 = 0x03;
const OPCODE_SET_POWER: u8 = 0x08;
const REPORT_TYPE_FEATURE: u8 = 0x03;
const POWER_ON: u8 = 0x00;

// Precision Touchpad input mode value (0x00 = mouse, 0x03 = touchpad)
const PTP_INPUT_MODE_TOUCHPAD: u8 = 0x03;

const MAX_INPUT_BYTES: usize = 64;
const MAX_REPORT_DESC_BYTES: usize = 1024;
const MAX_CONTACTS: usize = 5;
const MAX_USAGES: usize = 16;
const MAX_GLOBAL_STACK: usize = 4;

// Motion shaping & gesture tuning (integer arithmetic, no_std safe)
const TOUCHPAD_DEADZONE: i32 = 2; // raw touchpad units
const TOUCHPAD_SPIKE_MAX_PX: i32 = 64; // max pixels per report after scaling
const TOUCHPAD_FAST_PX: i32 = 10; // boost threshold in pixels per report
const MOUSE_SPIKE_MAX: i32 = 48; // max relative counts per mouse report
const MOUSE_FAST_COUNTS: i32 = 8; // boost threshold in mouse counts
const TAP_MAX_TICKS: u64 = 20; // 200 ms @ 100 Hz PIT
const TAP_DRAG_TICKS: u64 = 18; // Keep capture for 180 ms after a tap.
const DRAG_LIFT_TICKS: u64 = 30; // Timed drag lock for repositioning.
const BUTTON_BOUNCE_TICKS: u64 = 6; // Allow a few missed switch samples during a drag.
const DRAG_SETTLE_TICKS: u64 = 8; // Ignore lift chatter, never physical presses.

/// Apply deadzone suppression, spike clamping, and a smooth 3-tier acceleration
/// curve using pure integer math:
/// - `|raw| <= deadzone`: suppressed (`0`)
/// - small deltas (`<= fast_threshold / 2`): fine precision (`0.75x`, min `1`)
/// - medium deltas (`<= fast_threshold`): linear (`1.0x`)
/// - fast swipes (`> fast_threshold`): boosted excess (`1.75x` slope)
fn apply_motion_curve(raw: i32, deadzone: i32, max_spike: i32, fast_threshold: i32) -> i32 {
    let abs = raw.abs();
    if abs <= deadzone {
        return 0;
    }
    let mag = abs.min(max_spike.max(1));
    let half_fast = (fast_threshold / 2).max(1);
    let curved = if mag <= half_fast {
        ((mag * 3) / 4).max(1)
    } else if mag <= fast_threshold {
        mag
    } else {
        fast_threshold + ((mag - fast_threshold) * 7) / 4
    };
    if raw < 0 { -curved } else { curved }
}

// HID Usage Pages
const PAGE_GENERIC_DESKTOP: u16 = 0x01;
const PAGE_BUTTON: u16 = 0x09;
const PAGE_DIGITIZER: u16 = 0x0D;

// Generic Desktop Usages
const USAGE_MOUSE: u16 = 0x02;
const USAGE_X: u16 = 0x30;
const USAGE_Y: u16 = 0x31;
const USAGE_WHEEL: u16 = 0x38;

// Digitizer Usages
const USAGE_TOUCH_PAD: u16 = 0x05;
const USAGE_DEVICE_CONFIGURATION: u16 = 0x0E;
const USAGE_FINGER: u16 = 0x22;
const USAGE_TIP_SWITCH: u16 = 0x42;
const USAGE_CONFIDENCE: u16 = 0x47;
const USAGE_CONTACT_ID: u16 = 0x51;
const USAGE_INPUT_MODE: u16 = 0x52;
const USAGE_CONTACT_COUNT: u16 = 0x54;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidDescriptor {
    pub desc_length: u16,
    pub bcd_version: u16,
    pub report_desc_length: u16,
    pub report_desc_register: u16,
    pub input_register: u16,
    pub max_input_length: u16,
    pub output_register: u16,
    pub max_output_length: u16,
    pub command_register: u16,
    pub data_register: u16,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_id: u16,
}

impl HidDescriptor {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HID_DESCRIPTOR_SIZE {
            return None;
        }
        let le16 = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        let desc = Self {
            desc_length: le16(0),
            bcd_version: le16(2),
            report_desc_length: le16(4),
            report_desc_register: le16(6),
            input_register: le16(8),
            max_input_length: le16(10),
            output_register: le16(12),
            max_output_length: le16(14),
            command_register: le16(16),
            data_register: le16(18),
            vendor_id: le16(20),
            product_id: le16(22),
            version_id: le16(24),
        };
        if desc.desc_length != HID_DESCRIPTOR_SIZE as u16
            || desc.bcd_version != HID_BCD_VERSION_1_0
            || desc.input_register == 0
            || desc.command_register == 0
            || desc.max_input_length < 4
        {
            return None;
        }
        Some(desc)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BitField {
    bit_offset: usize,
    bit_size: usize,
    present: bool,
}

impl BitField {
    const fn empty() -> Self {
        Self {
            bit_offset: 0,
            bit_size: 0,
            present: false,
        }
    }

    fn read_unsigned(self, data: &[u8]) -> u32 {
        if !self.present || self.bit_size == 0 || self.bit_size > 32 {
            return 0;
        }
        let mut value = 0u32;
        for i in 0..self.bit_size {
            let bit_index = self.bit_offset + i;
            let byte_index = bit_index / 8;
            if byte_index >= data.len() {
                break;
            }
            let bit = (data[byte_index] >> (bit_index % 8)) & 1;
            value |= u32::from(bit) << i;
        }
        value
    }

    fn read_signed(self, data: &[u8]) -> i32 {
        if !self.present || self.bit_size == 0 || self.bit_size > 32 {
            return 0;
        }
        let raw = self.read_unsigned(data);
        if self.bit_size == 32 {
            raw as i32
        } else {
            let shift = 32 - self.bit_size;
            ((raw << shift) as i32) >> shift
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ContactLayout {
    tip: BitField,
    confidence: BitField,
    contact_id: BitField,
    x: BitField,
    y: BitField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TouchpadLayout {
    input_bytes: usize,
    report_id: u8,
    contacts: [ContactLayout; MAX_CONTACTS],
    contact_slots: usize,
    contact_count: BitField,
    button: BitField,
    external_left: BitField,
    logical_max_x: i32,
    logical_max_y: i32,
}

impl Default for TouchpadLayout {
    fn default() -> Self {
        Self {
            input_bytes: 0,
            report_id: 0,
            contacts: [ContactLayout::default(); MAX_CONTACTS],
            contact_slots: 0,
            contact_count: BitField::empty(),
            button: BitField::empty(),
            external_left: BitField::empty(),
            logical_max_x: 0,
            logical_max_y: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MouseLayout {
    input_bytes: usize,
    report_id: u8,
    buttons: BitField,
    x: BitField,
    y: BitField,
    wheel: BitField,
    valid: bool,
    relative_x: bool,
    relative_y: bool,
    mixed_ids: bool,
}

impl MouseLayout {
    pub(crate) fn axis_widths(&self) -> (usize, usize) {
        (self.x.bit_size, self.y.bit_size)
    }

    /// USB and I2C HID share the same report descriptor and bit ordering.
    pub(crate) fn relative(desc: &[u8], max_packet: usize) -> Option<Self> {
        let layout = parse_report_descriptor(desc).mouse?;
        let bytes = layout.input_bytes + usize::from(layout.report_id != 0);
        if layout.mixed_ids || bytes > max_packet || !layout.buttons.present
            || !layout.relative_x || !layout.relative_y
            || !(1..=16).contains(&layout.x.bit_size)
            || !(1..=16).contains(&layout.y.bit_size)
            || layout.wheel.bit_size > 16
        {
            return None;
        }
        Some(layout)
    }

    pub(crate) fn decode(self, packet: &[u8]) -> Option<(u8, [i32; 2], i32)> {
        let data = if self.report_id == 0 {
            packet
        } else {
            packet.strip_prefix(&[self.report_id])?
        };
        if data.len() < self.input_bytes {
            return None;
        }
        Some((
            (self.buttons.read_unsigned(data) & 7) as u8,
            [self.x.read_signed(data), self.y.read_signed(data)],
            self.wheel.read_signed(data),
        ))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ParsedReportMap {
    touchpad: Option<TouchpadLayout>,
    mouse: Option<MouseLayout>,
    input_mode_feature_report_id: Option<u8>,
}

#[derive(Clone, Copy, Default)]
struct GlobalState {
    usage_page: u16,
    logical_min: i32,
    logical_max: i32,
    report_size: usize,
    report_count: usize,
    report_id: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CollectionKind {
    Other,
    Mouse,
    TouchPad,
    Configuration,
    Finger,
}

fn read_item_unsigned(data: &[u8]) -> u32 {
    let mut val = 0u32;
    for (i, &b) in data.iter().take(4).enumerate() {
        val |= u32::from(b) << (i * 8);
    }
    val
}

fn read_item_signed(data: &[u8]) -> i32 {
    match data.len() {
        0 => 0,
        1 => i32::from(data[0] as i8),
        2 => i32::from(i16::from_le_bytes([data[0], data[1]])),
        _ => i32::from_le_bytes([
            data[0],
            data[1],
            *data.get(2).unwrap_or(&0),
            *data.get(3).unwrap_or(&0),
        ]),
    }
}

fn parse_report_descriptor(desc: &[u8]) -> ParsedReportMap {
    let mut map = ParsedReportMap::default();
    let mut tp = TouchpadLayout::default();
    let mut tp_found = false;
    let mut mouse = MouseLayout::default();
    let mut mouse_found = false;

    let mut global = GlobalState::default();
    let mut global_stack = [GlobalState::default(); MAX_GLOBAL_STACK];
    let mut global_sp = 0usize;

    let mut local_usages = [0u16; MAX_USAGES];
    let mut local_usage_len = 0usize;
    let mut local_usage_min = 0u16;
    let mut local_usage_max = 0u16;
    let mut local_has_range = false;

    // Collection stack
    let mut col_stack = [CollectionKind::Other; 8];
    let mut col_sp = 0usize;
    let mut active_finger_index: Option<usize> = None;

    // Keep distinct offsets for all input IDs, including vendor reports.
    let mut input_bits = [0u16; 256];

    let mut idx = 0usize;
    while idx < desc.len() {
        let prefix = desc[idx];
        idx += 1;

        // Long item
        if prefix == 0xFE {
            if idx + 1 >= desc.len() {
                break;
            }
            let data_len = usize::from(desc[idx]);
            idx = idx.saturating_add(2 + data_len);
            continue;
        }

        let size_code = prefix & 0x03;
        let data_len = match size_code {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if idx + data_len > desc.len() {
            break;
        }
        let item_data = &desc[idx..idx + data_len];
        idx += data_len;

        let item_type = (prefix >> 2) & 0x03;
        let item_tag = (prefix >> 4) & 0x0F;

        match item_type {
            // Global items
            1 => match item_tag {
                0x0 => global.usage_page = read_item_unsigned(item_data) as u16,
                0x1 => global.logical_min = read_item_signed(item_data),
                0x2 => global.logical_max = read_item_signed(item_data),
                0x7 => global.report_size = read_item_unsigned(item_data) as usize,
                0x8 => global.report_id = read_item_unsigned(item_data) as u8,
                0x9 => global.report_count = read_item_unsigned(item_data) as usize,
                0xA => {
                    if global_sp < MAX_GLOBAL_STACK {
                        global_stack[global_sp] = global;
                        global_sp += 1;
                    }
                }
                0xB => {
                    if global_sp > 0 {
                        global_sp -= 1;
                        global = global_stack[global_sp];
                    }
                }
                _ => {}
            },
            // Local items
            2 => match item_tag {
                0x0 => {
                    if local_usage_len < MAX_USAGES {
                        local_usages[local_usage_len] = read_item_unsigned(item_data) as u16;
                        local_usage_len += 1;
                    }
                }
                0x1 => {
                    local_usage_min = read_item_unsigned(item_data) as u16;
                    local_has_range = true;
                }
                0x2 => {
                    local_usage_max = read_item_unsigned(item_data) as u16;
                    local_has_range = true;
                }
                _ => {}
            },
            // Main items
            0 => {
                let first_usage = if local_usage_len > 0 {
                    local_usages[0]
                } else if local_has_range {
                    local_usage_min
                } else {
                    0
                };

                let in_touchpad = col_stack[..col_sp].contains(&CollectionKind::TouchPad);
                let in_mouse = col_stack[..col_sp].contains(&CollectionKind::Mouse);

                match item_tag {
                    // Collection
                    0xA => {
                        let kind = if global.usage_page == PAGE_DIGITIZER
                            && first_usage == USAGE_TOUCH_PAD
                        {
                            tp_found = true;
                            CollectionKind::TouchPad
                        } else if global.usage_page == PAGE_DIGITIZER
                            && first_usage == USAGE_DEVICE_CONFIGURATION
                        {
                            CollectionKind::Configuration
                        } else if global.usage_page == PAGE_DIGITIZER
                            && first_usage == USAGE_FINGER
                            && in_touchpad
                        {
                            if tp.contact_slots < MAX_CONTACTS {
                                active_finger_index = Some(tp.contact_slots);
                                tp.contact_slots += 1;
                            } else {
                                active_finger_index = None;
                            }
                            CollectionKind::Finger
                        } else if global.usage_page == PAGE_GENERIC_DESKTOP
                            && first_usage == USAGE_MOUSE
                        {
                            mouse_found = true;
                            CollectionKind::Mouse
                        } else {
                            CollectionKind::Other
                        };
                        if col_sp < col_stack.len() {
                            col_stack[col_sp] = kind;
                            col_sp += 1;
                        }
                    }
                    // End Collection
                    0xC => {
                        if col_sp > 0 {
                            col_sp -= 1;
                            if col_stack[col_sp] == CollectionKind::Finger {
                                active_finger_index = None;
                            }
                        }
                    }
                    // Input (0x8) or Feature (0xB)
                    0x8 | 0xB => {
                        let is_input = item_tag == 0x8;
                        let is_const = (read_item_unsigned(item_data) & 1) != 0;
                        let rid = usize::from(global.report_id);
                        let base_offset = usize::from(input_bits[rid]);
                        let field_bits = global.report_size;
                        let count = global.report_count;
                        if count > 4096 || field_bits > 65535 {
                            return ParsedReportMap::default();
                        }

                        if !is_const && is_input && in_touchpad {
                            tp.report_id = global.report_id;
                            for i in 0..count {
                                let usage = if i < local_usage_len {
                                    local_usages[i]
                                } else if local_has_range {
                                    local_usage_min
                                        .saturating_add(i as u16)
                                        .min(local_usage_max)
                                } else if local_usage_len > 0 {
                                    local_usages[local_usage_len - 1]
                                } else {
                                    0
                                };
                                let bf = BitField {
                                    bit_offset: base_offset + i * field_bits,
                                    bit_size: field_bits,
                                    present: true,
                                };
                                if let Some(slot) = active_finger_index {
                                    let contact = &mut tp.contacts[slot];
                                    match (global.usage_page, usage) {
                                        (PAGE_DIGITIZER, USAGE_TIP_SWITCH) => contact.tip = bf,
                                        (PAGE_DIGITIZER, USAGE_CONFIDENCE) => contact.confidence = bf,
                                        (PAGE_DIGITIZER, USAGE_CONTACT_ID) => {
                                            contact.contact_id = bf
                                        }
                                        (PAGE_GENERIC_DESKTOP, USAGE_X) => {
                                            contact.x = bf;
                                            if global.logical_max > tp.logical_max_x {
                                                tp.logical_max_x = global.logical_max;
                                            }
                                        }
                                        (PAGE_GENERIC_DESKTOP, USAGE_Y) => {
                                            contact.y = bf;
                                            if global.logical_max > tp.logical_max_y {
                                                tp.logical_max_y = global.logical_max;
                                            }
                                        }
                                        _ => {}
                                    }
                                } else {
                                    match (global.usage_page, usage) {
                                        (PAGE_DIGITIZER, USAGE_CONTACT_COUNT) => {
                                            tp.contact_count = bf
                                        }
                                        (PAGE_BUTTON, 1) => tp.button = bf,
                                        (PAGE_BUTTON, 2) => tp.external_left = bf,
                                        _ => {}
                                    }
                                }
                            }
                        } else if !is_const && !is_input
                            && (in_touchpad || col_stack[..col_sp].contains(&CollectionKind::Configuration))
                        {
                            for i in 0..count {
                                let usage = if i < local_usage_len {
                                    local_usages[i]
                                } else {
                                    first_usage
                                };
                                if global.usage_page == PAGE_DIGITIZER && usage == USAGE_INPUT_MODE
                                {
                                    map.input_mode_feature_report_id = Some(global.report_id);
                                }
                            }
                        } else if !is_const && is_input && in_mouse && !in_touchpad {
                            if mouse.buttons.present || mouse.x.present || mouse.y.present || mouse.wheel.present {
                                mouse.mixed_ids |= mouse.report_id != global.report_id;
                            } else {
                                mouse.report_id = global.report_id;
                            }
                            if global.usage_page == PAGE_BUTTON && !mouse.buttons.present {
                                mouse.buttons = BitField {
                                    bit_offset: base_offset,
                                    bit_size: (field_bits * count).min(8),
                                    present: true,
                                };
                                mouse.valid = true;
                            } else if global.usage_page == PAGE_GENERIC_DESKTOP {
                                let relative = read_item_unsigned(item_data) & 4 != 0;
                                for i in 0..count {
                                    let usage = if i < local_usage_len {
                                        local_usages[i]
                                    } else {
                                        0
                                    };
                                    let bf = BitField {
                                        bit_offset: base_offset + i * field_bits,
                                        bit_size: field_bits,
                                        present: true,
                                    };
                                    match usage {
                                        USAGE_X => {
                                            mouse.x = bf;
                                            mouse.relative_x = relative;
                                        }
                                        USAGE_Y => {
                                            mouse.y = bf;
                                            mouse.relative_y = relative;
                                        }
                                        USAGE_WHEEL => mouse.wheel = bf,
                                        _ => {}
                                    }
                                }
                                if mouse.x.present && mouse.y.present {
                                    mouse.valid = true;
                                }
                            }
                        }

                        if is_input {
                            let end = base_offset.saturating_add(field_bits.saturating_mul(count));
                            input_bits[rid] = end.min(u16::MAX as usize) as u16;
                        }
                    }
                    _ => {}
                }

                // Clear local state after every Main item.
                local_usage_len = 0;
                local_has_range = false;
                local_usage_min = 0;
                local_usage_max = 0;
            }
            _ => {}
        }
    }

    if tp_found && tp.contact_slots > 0 && tp.contacts[0].x.present && tp.contacts[0].y.present {
        tp.input_bytes = usize::from(input_bits[usize::from(tp.report_id)]).div_ceil(8);
        map.touchpad = Some(tp);
    }
    if mouse_found && mouse.valid {
        mouse.input_bytes = usize::from(input_bits[usize::from(mouse.report_id)]).div_ceil(8);
        map.mouse = Some(mouse);
    }
    map
}

fn build_command_packet(cmd_reg: u16, opcode: u8, report_type: u8, report_id: u8) -> [u8; 4] {
    let reg = cmd_reg.to_le_bytes();
    let low = (report_id & 0x0F) | ((report_type & 0x03) << 4);
    let high = opcode & 0x0F;
    [reg[0], reg[1], low, high]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PointerUpdate {
    x: i32,
    y: i32,
    buttons: u8,
    wheel: i32,
}

#[derive(Clone, Copy, Default)]
struct Contact {
    id: u32,
    palm: bool,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    previous_dx: i32,
    previous_dy: i32,
}

impl Contact {
    fn track(&mut self, previous: &[Contact], band: i32) {
        if let Some(old) = previous.iter().find(|c| c.id == self.id) {
            // Keep the anchor within a small band of the sample. Jitter stays
            // inside it, but a sequence of one-unit moves still makes progress.
            self.x = old.x.clamp(self.x - band, self.x + band);
            self.y = old.y.clamp(self.y - band, self.y + band);
            self.dx = self.x - old.x;
            self.dy = self.y - old.y;
            self.previous_dx = old.dx;
            self.previous_dy = old.dy;
        }
    }

    fn distance(&self) -> i32 {
        self.dx.abs() + self.dy.abs()
    }

    fn continuing_motion(&self) -> bool {
        // Two successive deltas in the same direction distinguish travel
        // from a single pressure shift or a back-and-forth wobble.
        i64::from(self.dx) * i64::from(self.previous_dx)
            + i64::from(self.dy) * i64::from(self.previous_dy) > 0
    }

    fn travel(&self) -> i32 {
        (self.dx + self.previous_dx).abs() + (self.dy + self.previous_dy).abs()
    }

    fn taking_over(&self, current: &Contact) -> bool {
        self.continuing_motion() && self.travel() > current.travel().saturating_mul(2)
    }
}

// Coalesce hovering only. Deliver each drag sample before the next blocking
// bus read. The GUI independently coalesces window repaints.
fn queue_update(
    pending: &mut Option<PointerUpdate>,
    old_buttons: u8,
    event: PointerUpdate,
    held_buttons: u8,
    mut emit: impl FnMut(PointerUpdate),
) {
    if event.buttons != 0 || old_buttons != 0 || event.wheel != 0 {
        if let Some(motion) = pending.take() {
            emit(motion);
        }
        emit(event);
        // A confirmed double-tap releases the first press and starts the next.
        if event.buttons != held_buttons {
            emit(PointerUpdate { buttons: held_buttons, ..event });
        }
    } else {
        *pending = Some(event);
    }
}

#[derive(Default)]
struct PendingFrame {
    fingers: [Contact; MAX_CONTACTS],
    active: usize,
    received: usize,
    total: usize,
    buttons: u8,
}

#[derive(Clone, Copy, Default)]
struct RawPoint {
    id: u32,
    x: i32,
    y: i32,
}

#[derive(Clone, Copy, Default)]
struct HoldSample {
    tick: u64,
    raw: u8,
    held: u8,
    count: usize,
    delta: [RawPoint; MAX_CONTACTS],
    pixels: (i32, i32),
    kind: u8,
}

#[derive(Default)]
struct HoldTrace {
    previous: [RawPoint; MAX_CONTACTS],
    count: usize,
    following: bool,
    sample: Option<HoldSample>,
}

impl HoldTrace {
    fn timed_release(&mut self, now: u64) -> HoldSample {
        self.following = self.count != 0;
        // A lowercase u is a timer expiry, not a new hardware packet.
        let mut sample = HoldSample { tick: now, kind: b'u', count: self.count, ..HoldSample::default() };
        for i in 0..self.count {
            sample.delta[i].id = self.previous[i].id;
        }
        sample
    }

    fn contacts(&mut self, raw: u8, fingers: &[Contact]) {
        let mut sample = HoldSample { raw, count: fingers.len(), ..HoldSample::default() };
        let old = self.previous;
        for (i, c) in fingers.iter().enumerate() {
            let point = RawPoint { id: c.id, x: c.x, y: c.y };
            let prev = old[..self.count].iter().find(|p| p.id == c.id).unwrap_or(&point);
            sample.delta[i] = RawPoint { id: c.id, x: c.x - prev.x, y: c.y - prev.y };
            self.previous[i] = point;
        }
        self.count = fingers.len();
        self.sample = Some(sample);
    }

    fn finish(&mut self, before: u8, held: u8, pixels: (i32, i32), tap: bool) -> Option<HoldSample> {
        let mut sample = self.sample.take()?;
        let down = held & 1 != 0;
        let was_down = before & 1 != 0;
        if !self.following && !was_down && !down && !tap && sample.raw & 1 == 0 {
            return None;
        }
        self.following = down || sample.count > 0;
        sample.tick = crate::time::timer::ticks();
        sample.held = held;
        sample.pixels = pixels;
        sample.kind = match (was_down, down) {
            _ if tap => b'T',
            (false, true) => b'D',
            (true, false) => b'U',
            (true, true) => b'M',
            _ => b'.',
        };
        Some(sample)
    }
}

#[derive(Default, Clone, Copy)]
struct PollStats {
    last_tick: Option<u64>,
    polls: u64,
    max_gap: u64,
    late: u64,
    read_errors: u64,
    reads: u64,
    max_read_tsc: u64,
    reports: u64,
    motion: u64,
    handoffs: u64,
}

impl PollStats {
    fn start(&mut self, now: u64) {
        self.polls += 1;
        if let Some(last) = self.last_tick.replace(now) {
            let gap = now.wrapping_sub(last);
            self.max_gap = self.max_gap.max(gap);
            self.late += u64::from(gap > 1);
        }
    }
}

// A tap owns a single continuous press. A second touch can extend it
// without releasing and hit-testing the title bar a second time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TapHold {
    Idle,
    AwaitTouch(u64),
    Dragging,
}

struct ElanState {
    trace: HoldTrace,
    stats: PollStats,
    fast_mode: bool,
    consecutive_errors: u8,
    bus: usize,
    addr: u8,
    desc: HidDescriptor,
    reports: ParsedReportMap,
    x: i32,
    y: i32,
    // Single-finger tracking
    tracking: bool,
    tracked_id: u32,
    contacts: [Contact; MAX_CONTACTS],
    contact_len: usize,
    pending_frame: PendingFrame,
    rem_x: i32,
    rem_y: i32,
    // Two-finger vertical scroll tracking
    scroll_active: bool,
    scroll_ids: [u32; 2],
    rem_scroll: i32,
    // Tap-to-click gesture tracking
    tap_active: bool,
    tap_start_tick: u64,
    tap_moved: i32,
    tap_hold: TapHold,
    click_thumb: Option<Contact>,
    drag_moved: bool,
    release_since: Option<u64>,
    release_probe: Option<Contact>,
    last_drag_end: Option<u64>,
    buttons: u8,
    last_pkt: [u8; MAX_INPUT_BYTES],
    last_pkt_len: usize,
}

impl ElanState {
    fn record_read(&mut self, elapsed: u64, ok: bool, restore_speed: impl FnOnce() -> bool) {
        self.stats.reads += 1;
        self.stats.max_read_tsc = self.stats.max_read_tsc.max(elapsed);
        if ok {
            self.consecutive_errors = 0;
            return;
        }
        self.stats.read_errors += 1;
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        if self.fast_mode && self.consecutive_errors >= 3 && restore_speed() {
            // Discard incomplete packets, not the held button or pointer anchor.
            self.fast_mode = false;
            self.last_pkt_len = 0;
            self.pending_frame = PendingFrame::default();
        }
    }

    // Keep the pressing finger's role across slot swaps and lifts of the
    // pointing finger. Prefer motion history over the bottom-edge heuristic.
    fn filter_click_thumb(&mut self, fingers: &mut [Contact], height: i32) -> usize {
        // Keep tracking the suppressed contact too. The lower finger can
        // actually be the pointer, especially when dragging down the pad.
        let previous = self.click_thumb.take();
        let pressing = fingers.iter().position(|c| Some(c.id) == previous.map(|p| p.id))
            .or_else(|| {
                if self.contact_len != 1 || fingers.len() != 2 {
                    return None;
                }
                let old = self.contacts[0];
                let i = fingers.iter().position(|c| c.id == old.id)?;
                if old.travel() > TOUCHPAD_DEADZONE || self.drag_moved {
                    // Dropping a thumb while pointing must not steal motion.
                    Some(1 - i)
                } else if self.buttons & 1 != 0 && self.tap_hold == TapHold::Idle {
                    // The switch was already held before the second contact.
                    Some(i)
                } else {
                    None
                }
            })
            .or_else(|| {
                // Height is only a hint when the pair first appears. Once
                // both IDs are known, crossing the lower quarter of the pad
                // must not turn a pointing finger into a pressing thumb.
                if self.contact_len >= 2 && fingers.iter().all(|finger|
                    self.contacts[..self.contact_len].iter().any(|old| old.id == finger.id))
                {
                    return None;
                }
                let (i, bottom) = fingers.iter().enumerate().max_by_key(|(_, c)| c.y)?;
                (bottom.y >= height - height / 4
                    && fingers.iter().any(|c| bottom.y - c.y >= height / 6))
                    .then_some(i)
            });
        if let Some(mut i) = pressing {
            if let Some(old) = previous && old.id == fingers[i].id {
                fingers[i].track(&[old], 0);
            }
            if fingers.len() == 2 && fingers[i].travel() > TOUCHPAD_DEADZONE * 2
                && fingers[i].taking_over(&fingers[1 - i])
            {
                i = 1 - i;
                self.stats.handoffs += 1;
            }
            self.click_thumb = Some(fingers[i]);
            let last = fingers.len() - 1;
            fingers.swap(i, last);
            last
        } else {
            fingers.len()
        }
    }

    fn finish_drag(&mut self, now: u64) -> Option<PointerUpdate> {
        let (since, delay) = match self.tap_hold {
            TapHold::AwaitTouch(tick) => (tick, TAP_DRAG_TICKS),
            TapHold::Dragging => (self.release_since?, DRAG_LIFT_TICKS),
            TapHold::Idle => (self.release_since?, BUTTON_BOUNCE_TICKS),
        };
        if now.wrapping_sub(since) < delay {
            return None;
        }
        self.release_since = None;
        self.release_probe = None;
        if self.drag_moved {
            self.last_drag_end = Some(now);
        }
        self.drag_moved = false;
        self.tap_hold = TapHold::Idle;
        self.click_thumb = None;
        self.buttons = 0;
        // A finger still resting after a physical release isn't a new tap.
        self.tracking = false;
        Some(PointerUpdate { x: self.x, y: self.y, buttons: 0, wheel: 0 })
    }

    fn reset_touch_tracking(&mut self) {
        self.tracking = false;
        self.contact_len = 0;
        self.pending_frame = PendingFrame::default();
        self.rem_x = 0;
        self.rem_y = 0;
        self.scroll_active = false;
        self.rem_scroll = 0;
    }

    fn process_report(&mut self, report: &[u8], screen_w: usize, screen_h: usize) -> Option<PointerUpdate> {
        if report.len() < 3 {
            return None;
        }
        let report_len = usize::from(u16::from_le_bytes([report[0], report[1]]));
        if report_len < 3 || report_len > report.len() {
            return None;
        }
        let payload = &report[2..report_len];
        let report_id = payload[0];

        if let Some(tp) = self.reports.touchpad
            && (tp.report_id == 0 || tp.report_id == report_id)
        {
            let data = if tp.report_id != 0 {
                &payload[1..]
            } else {
                payload
            };
            // A short read must never turn missing button bits into a release.
            if data.len() < tp.input_bytes {
                return None;
            }
            return self.process_touchpad_report(tp, data, screen_w, screen_h);
        }

        if let Some(mouse) = self.reports.mouse
            && (mouse.report_id == 0 || mouse.report_id == report_id)
        {
            // A compatibility mouse packet from the same HID device cannot
            // release an active precision-touchpad gesture.
            if self.reports.touchpad.is_some() && (self.contact_len != 0
                || self.pending_frame.total != 0 || self.tap_hold != TapHold::Idle
                || self.drag_moved || self.release_since.is_some())
            {
                return None;
            }
            let data = if mouse.report_id != 0 {
                &payload[1..]
            } else {
                payload
            };
            if data.len() < mouse.input_bytes {
                return None;
            }
            return self.process_mouse_report(mouse, data, screen_w, screen_h);
        }

        None
    }

    fn process_touchpad_report(
        &mut self,
        tp: TouchpadLayout,
        data: &[u8],
        screen_w: usize,
        screen_h: usize,
    ) -> Option<PointerUpdate> {
        // Hybrid reports give the total on the first packet and zero on
        // continuations. A new total supersedes any incomplete frame.
        let count = if tp.contact_count.present {
            tp.contact_count.read_unsigned(data) as usize
        } else {
            tp.contact_slots
        };
        let frame = &mut self.pending_frame;
        if count > MAX_CONTACTS {
            *frame = PendingFrame::default();
            return None;
        }
        if count != 0 || frame.total == 0 {
            *frame = PendingFrame {
                total: count,
                // Precision Touchpad button 1 is the integrated switch,
                // button 2 is a discrete left button. Only packet one owns them.
                buttons: u8::from(tp.button.read_unsigned(data) != 0
                    || tp.external_left.read_unsigned(data) != 0),
                ..PendingFrame::default()
            };
        }
        let slots = (frame.total - frame.received).min(tp.contact_slots);
        for i in 0..slots {
            let c = tp.contacts[i];
            let tip = if c.tip.present {
                c.tip.read_unsigned(data) != 0
            } else {
                false
            };
            if tip {
                let id = if c.contact_id.present {
                    c.contact_id.read_unsigned(data)
                } else {
                    (frame.received + i) as u32
                };
                let cx = c.x.read_unsigned(data) as i32;
                let cy = c.y.read_unsigned(data) as i32;
                frame.fingers[frame.active] = Contact {
                    id, x: cx, y: cy,
                    palm: c.confidence.present && c.confidence.read_unsigned(data) == 0,
                    ..Contact::default()
                };
                frame.active += 1;
            }
        }
        // Lift records consume slots too. Only complete frames drive gestures.
        frame.received += slots;
        if frame.received < frame.total {
            return None;
        }
        let PendingFrame { fingers: mut active_fingers, active: mut active_count, buttons, .. } =
            core::mem::take(frame);
        let was_empty = self.contact_len == 0 && self.buttons == 0;
        let now = crate::time::timer::ticks();
        let had_contacts = self.trace.count != 0;
        self.trace.contacts(buttons, &active_fingers[..active_count]);
        // Keep the raw contacts in the trace, but a palm must not steal
        // motion from a finger or convert its movement into scrolling.
        let mut valid = 0;
        for i in 0..active_count {
            if !active_fingers[i].palm {
                active_fingers[valid] = active_fingers[i];
                valid += 1;
            }
        }
        if valid != active_count {
            self.tap_active = false;
        }
        active_count = valid;
        // Slop belongs to hover/tap recognition only. Start from the raw
        // press position and accumulate even one-unit deltas while held.
        let band = if buttons != 0 || self.buttons != 0 { 0 } else { TOUCHPAD_DEADZONE };
        for finger in &mut active_fingers[..active_count] {
            finger.track(&self.contacts[..self.contact_len], band);
        }
        // A clickpad switch can open while the finger keeps moving. Compare
        // successive raw positions against the last committed pointer without
        // moving the cursor for a single pressure shift on release.
        let mut continuing = false;
        if buttons == 0 && self.tap_hold == TapHold::Idle && self.drag_moved && self.tracking {
            let previous = self.release_probe.take();
            if let Some(finger) = active_fingers[..active_count].iter()
                .find(|f| f.id == self.tracked_id)
            {
                let mut probe = *finger;
                if let Some(old) = previous {
                    probe.track(&[old], 0);
                    continuing = probe.continuing_motion()
                        && probe.travel() > TOUCHPAD_DEADZONE
                        && finger.dx.abs() <= tp.logical_max_x.max(1000) / 3
                        && finger.dy.abs() <= tp.logical_max_y.max(600) / 3;
                }
                self.release_probe = Some(probe);
            }
        } else {
            self.release_probe = None;
        }
        let buttons = buttons | u8::from(continuing);
        if buttons != 0 || self.tap_hold == TapHold::Dragging {
            active_count = self.filter_click_thumb(
                &mut active_fingers[..active_count], tp.logical_max_y.max(600),
            );
        }
        // A switch can bounce before the first motion too. Keep a stationary
        // finger pressed through that gap without delaying a clean tap lift.
        let switch_gap = self.tap_hold == TapHold::Idle && self.buttons == 1
            && (self.drag_moved || active_count != 0 && self.contact_len != 0);
        let drag_lift = self.tap_hold == TapHold::Dragging && self.drag_moved && active_count == 0;
        if buttons == 0 && (switch_gap || drag_lift) {
            self.release_since.get_or_insert(now);
            if active_count == 0 {
                // A returning finger may land elsewhere. Anchor it afresh.
                self.reset_touch_tracking();
            } else if self.contact_len == 0 {
                // Remember a resting thumb so releasing the switch cannot
                // turn its eventual lift into a second click.
                self.contacts = active_fingers;
                self.contact_len = active_count;
            }
            return self.finish_drag(now);
        }
        // A sustained stroke renews capture, but an idle device must still
        // release even when its final packet was a moving sample.
        self.release_since = continuing.then_some(now);
        if buttons == 0 && self.tap_hold != TapHold::Dragging {
            self.click_thumb = None;
        }
        // Some pads renumber a continuous contact. Preserve its small delta
        // only for an unambiguous single finger, never across an actual gap.
        if self.drag_moved && self.contact_len == 1 && active_count == 1 {
            let mut old = self.contacts[0];
            let finger = &mut active_fingers[0];
            if old.id != finger.id
                && (old.x - finger.x).abs() <= tp.logical_max_x / 20
                && (old.y - finger.y).abs() <= tp.logical_max_y / 20
            {
                old.id = finger.id;
                finger.track(&[old], 0);
            }
        }
        self.contacts = active_fingers;
        self.contact_len = active_count;

        if buttons != 0 {
            self.tap_hold = TapHold::Idle;
        } else if let TapHold::AwaitTouch(_) = self.tap_hold {
            if active_count == 0 {
                // Empty frames do not restart the retouch deadline.
                return self.finish_drag(now);
            }
            self.tap_hold = if active_count == 1 { TapHold::Dragging } else { TapHold::Idle };
        } else if self.tap_hold == TapHold::Dragging && active_count == 0 {
            // A second short, stationary touch is a double-click. Motion
            // has already taken the timed drag-lock path above.
            if now.wrapping_sub(self.tap_start_tick) <= TAP_MAX_TICKS {
                self.tap_hold = TapHold::AwaitTouch(now);
                self.reset_touch_tracking();
                return Some(PointerUpdate { x: self.x, y: self.y, buttons: 0, wheel: 0 });
            }
            self.tap_hold = TapHold::Idle;
        }
        let buttons = buttons | u8::from(self.tap_hold == TapHold::Dragging);
        let button_changed = buttons != self.buttons;
        self.buttons = buttons;

        let max_x = tp.logical_max_x.max(1000);
        let max_y = tp.logical_max_y.max(600);
        let mut wheel = 0i32;

        if active_count == 0 {
            let trigger_tap = self.tap_active
                && buttons == 0
                && self.tap_moved <= (max_x / 40).max(20)
                && now.wrapping_sub(self.tap_start_tick) <= TAP_MAX_TICKS;
            self.tap_active = false;
            self.tap_moved = 0;
            self.reset_touch_tracking();
            if trigger_tap {
                self.tap_hold = TapHold::AwaitTouch(now);
                self.buttons = 1;
                return Some(PointerUpdate {
                    x: self.x,
                    y: self.y,
                    buttons: buttons | 0x01,
                    wheel: 0,
                });
            }
            if button_changed {
                return Some(PointerUpdate {
                    x: self.x,
                    y: self.y,
                    buttons,
                    wheel: 0,
                });
            }
            return None;
        }

        // Two-finger vertical scroll (cancels any pending single-finger tap)
        if active_count >= 2 && buttons == 0 {
            self.tap_active = false;
            let [a, b, ..] = active_fingers;
            let ids = [a.id.min(b.id), a.id.max(b.id)];
            self.tracking = false;
            if self.scroll_active && self.scroll_ids == ids
                && a.dy.abs() <= max_y / 3 && b.dy.abs() <= max_y / 3
            {
                // Twelve steps per pad height, averaged across the same two fingers.
                let accum = self.rem_scroll - (a.dy + b.dy) * 6;
                wheel = accum / max_y;
                self.rem_scroll = accum % max_y;
            } else {
                self.scroll_active = true;
                self.rem_scroll = 0;
            }
            self.scroll_ids = ids;
            if wheel != 0 || button_changed {
                return Some(PointerUpdate {
                    x: self.x,
                    y: self.y,
                    buttons,
                    wheel,
                });
            }
            return None;
        }

        // Single-finger relative cursor movement
        self.scroll_active = false;
        self.rem_scroll = 0;
        // Prefer the tracked finger, but don't get stuck on a resting contact
        // when a different finger takes over a drag.
        let fingers = &active_fingers[..active_count];
        let mut pointer = fingers.iter().find(|c| c.id == self.tracked_id).unwrap_or(&fingers[0]);
        if (self.tap_hold == TapHold::Dragging || self.drag_moved) && self.tracking && pointer.id == self.tracked_id {
            if let Some(moving) = fingers.iter()
                .filter(|f| f.taking_over(pointer))
                .max_by_key(|f| f.travel())
            {
                pointer = moving;
                self.stats.handoffs += 1;
            }
        } else {
            for finger in fingers {
                if finger.distance() > pointer.distance() + TOUCHPAD_DEADZONE
                    || (pointer.distance() == 0 && finger.distance() > 0)
                {
                    pointer = finger;
                }
            }
        }
        let id = pointer.id;
        let mut moved = false;

        if buttons != 0 {
            self.tap_active = false;
        }

        if !self.tracking || self.tracked_id != id {
            self.rem_x = 0;
            self.rem_y = 0;
            let settling = self.last_drag_end.is_some_and(|end| now.wrapping_sub(end) < DRAG_SETTLE_TICKS);
            self.tap_active = was_empty && !had_contacts && buttons == 0 && !settling;
            self.tap_start_tick = now;
            self.tap_moved = 0;
        }
        // Pressure changes can shift a contact by several pixels. Anchor the
        // press at the cursor the user aimed at and ignore release wobble.
        if button_changed {
            self.rem_x = 0;
            self.rem_y = 0;
        } else if self.tracking {
            let raw_dx = pointer.dx;
            let raw_dy = pointer.dy;

            // A delayed sample can span a third of the shorter axis. Allow
            // bounded continuation of an established vertical stroke only.
            // The pixel curve below still limits the distance of one update.
            let vertical_stroke = buttons & 1 != 0 && self.drag_moved
                && id == self.tracked_id
                && pointer.previous_dy.abs() > TOUCHPAD_DEADZONE
                && pointer.previous_dy.signum() == raw_dy.signum()
                && raw_dy.abs() <= max_y / 2;
            if raw_dx.abs() > max_x / 3 || (raw_dy.abs() > max_y / 3 && !vertical_stroke) {
                self.rem_x = 0;
                self.rem_y = 0;
                self.tap_active = false;
            } else {
                if self.tap_active {
                    self.tap_moved = self.tap_moved.saturating_add(raw_dx.abs() + raw_dy.abs());
                    if self.tap_moved > (max_x / 40).max(20) {
                        self.tap_active = false;
                    }
                }

                // Scale touchpad travel to ~1.25x screen width/height for comfortable ergonomics.
                let num_x = self.rem_x + raw_dx * (screen_w as i32 * 5 / 4);
                let num_y = self.rem_y + raw_dy * (screen_h as i32 * 5 / 4);
                let base_dx = num_x / max_x;
                let base_dy = num_y / max_y;
                self.rem_x = num_x % max_x;
                self.rem_y = num_y % max_y;

                // Apply spike clamping and smooth acceleration curve.
                let scale = |d: i32| {
                    if buttons != 0 && d.abs() <= TOUCHPAD_FAST_PX {
                        d
                    } else {
                        apply_motion_curve(d, 0, TOUCHPAD_SPIKE_MAX_PX, TOUCHPAD_FAST_PX)
                    }
                };
                let dx = scale(base_dx);
                let dy = scale(base_dy);

                if dx != 0 || dy != 0 {
                    let new_x = (self.x + dx).clamp(0, screen_w.saturating_sub(1) as i32);
                    let new_y = (self.y + dy).clamp(0, screen_h.saturating_sub(1) as i32);
                    moved = new_x != self.x || new_y != self.y;
                    self.x = new_x;
                    self.y = new_y;
                }
            }
        }
        self.tracking = true;
        self.tracked_id = id;
        self.drag_moved = buttons != 0 && (self.drag_moved || moved);

        if moved || button_changed {
            Some(PointerUpdate {
                x: self.x,
                y: self.y,
                buttons,
                wheel,
            })
        } else {
            None
        }
    }

    fn process_mouse_report(
        &mut self,
        mouse: MouseLayout,
        data: &[u8],
        screen_w: usize,
        screen_h: usize,
    ) -> Option<PointerUpdate> {
        let buttons = if mouse.buttons.present {
            (mouse.buttons.read_unsigned(data) & 0x07) as u8
        } else {
            0
        };
        let raw_dx = if mouse.x.present {
            mouse.x.read_signed(data)
        } else {
            0
        };
        let raw_dy = if mouse.y.present {
            mouse.y.read_signed(data)
        } else {
            0
        };
        let dx = apply_motion_curve(raw_dx, 0, MOUSE_SPIKE_MAX, MOUSE_FAST_COUNTS);
        let dy = apply_motion_curve(raw_dy, 0, MOUSE_SPIKE_MAX, MOUSE_FAST_COUNTS);
        self.trace.count = 0;
        let mut sample = HoldSample { raw: buttons, ..HoldSample::default() };
        sample.delta[0] = RawPoint { id: 0, x: raw_dx, y: raw_dy };
        self.trace.sample = Some(sample);
        let wheel = if mouse.wheel.present {
            mouse.wheel.read_signed(data)
        } else {
            0
        };
        self.tap_hold = TapHold::Idle;
        self.click_thumb = None;
        self.drag_moved = false;
        self.release_since = None;
        self.tap_active = false;
        self.buttons = buttons;
        self.x = (self.x + dx).clamp(0, screen_w.saturating_sub(1) as i32);
        self.y = (self.y + dy).clamp(0, screen_h.saturating_sub(1) as i32);
        Some(PointerUpdate {
            x: self.x,
            y: self.y,
            buttons,
            wheel,
        })
    }
}

static TOUCHPAD: Once<Mutex<ElanState>> = Once::new();

// The serial console can block on UART capacity. Queue bounded records here
// and print on the mouse service task, outside the ELAN and queue locks.
const TRACE_CAPACITY: usize = 512;
struct TraceQueue {
    records: [Option<HoldSample>; TRACE_CAPACITY],
    head: usize,
    len: usize,
    lost: usize,
}

static TRACE: Mutex<TraceQueue> = Mutex::new(TraceQueue {
    records: [None; TRACE_CAPACITY],
    head: 0,
    len: 0,
    lost: 0,
});

fn queue_trace(sample: HoldSample) {
    let mut q = TRACE.lock();
    if q.len == TRACE_CAPACITY {
        q.head = (q.head + 1) % TRACE_CAPACITY;
        q.len -= 1;
        q.lost += 1;
    }
    let tail = (q.head + q.len) % TRACE_CAPACITY;
    q.records[tail] = Some(sample);
    q.len += 1;
}

impl core::fmt::Display for HoldSample {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "TP {}{} {}>{} {}", self.tick, self.kind as char, self.raw, self.held, self.count)?;
        for d in &self.delta[..self.count] {
            write!(f, " {}:{},{}", d.id, d.x, d.y)?;
        }
        if self.count == 0 && (self.delta[0].x != 0 || self.delta[0].y != 0) {
            write!(f, " m:{},{}", self.delta[0].x, self.delta[0].y)?;
        }
        write!(f, " p{},{}", self.pixels.0, self.pixels.1)
    }
}

// The default console can be as slow as 9600 baud. Resume partial lines
// on later service passes instead of busy-waiting with interrupts disabled.
pub(crate) struct TraceWriter {
    bytes: [u8; 256],
    start: usize,
    end: usize,
}

impl core::fmt::Write for TraceWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let next = self.end + s.len();
        self.bytes.get_mut(self.end..next).ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.end = next;
        Ok(())
    }
}

impl TraceWriter {
    pub(crate) fn new() -> Self {
        Self { bytes: [0; 256], start: 0, end: 0 }
    }

    pub(crate) fn flush(&mut self) {
        use core::fmt::Write;
        for _ in 0..8 {
            if self.start == self.end {
                let (sample, lost) = {
                    let mut q = TRACE.lock();
                    if q.len == 0 { return; }
                    let head = q.head;
                    q.head = (head + 1) % TRACE_CAPACITY;
                    q.len -= 1;
                    (q.records[head].take(), core::mem::take(&mut q.lost))
                };
                self.start = 0;
                self.end = 0;
                if lost != 0 {
                    let _ = writeln!(self, "TP lost={}\r", lost);
                }
                if let Some(sample) = sample {
                    let _ = writeln!(self, "{}\r", sample);
                }
            }
            let Some(mut port) = crate::serial::SERIAL1.try_lock() else { return };
            let Some(serial) = port.as_mut() else { return };
            let sent = serial.inner_mut().send_bytes(&self.bytes[self.start..self.end]);
            if sent == 0 { return; }
            self.start += sent;
        }
    }
}

pub(crate) fn resume_at(x: i32, y: i32) {
    if let Some(tp) = TOUCHPAD.get() {
        let mut state = tp.lock();
        state.x = x;
        state.y = y;
        state.reset_touch_tracking();
        state.trace = HoldTrace::default();
        state.tap_active = false;
        state.tap_hold = TapHold::Idle;
        state.click_thumb = None;
        state.drag_moved = false;
        state.release_since = None;
        state.release_probe = None;
        state.last_drag_end = None;
        state.buttons = 0;
        state.last_pkt_len = 0;
    }
}

fn spin_delay_20_50ms() {
    for _ in 0..POWER_SETTLE_SPINS {
        core::hint::spin_loop();
    }
}

fn send_set_power_on(bus: usize, addr: u8, cmd_reg: u16) -> Result<(), i2c_dw::I2cError> {
    let pkt = build_command_packet(cmd_reg, OPCODE_SET_POWER, POWER_ON, 0);
    i2c_dw::write(bus, addr, &pkt)?;
    spin_delay_20_50ms();
    Ok(())
}

fn send_reset(bus: usize, addr: u8, cmd_reg: u16) -> Result<(), i2c_dw::I2cError> {
    let pkt = build_command_packet(cmd_reg, OPCODE_RESET, 0, 0);
    i2c_dw::write(bus, addr, &pkt)?;
    spin_delay_20_50ms();
    let mut sentinel = [0u8; 2];
    let _ = i2c_dw::read(bus, addr, &mut sentinel);
    Ok(())
}

fn send_set_input_mode_touchpad(
    bus: usize,
    addr: u8,
    desc: &HidDescriptor,
    report_id: u8,
) -> Result<(), i2c_dw::I2cError> {
    let cmd = desc.command_register.to_le_bytes();
    let data_reg = desc.data_register.to_le_bytes();
    let payload_len = 4u16.to_le_bytes(); // len(2) + report_id(1) + mode(1)
    let low = (report_id.min(0x0F)) | ((REPORT_TYPE_FEATURE & 0x03) << 4);
    let mut packet = [
        cmd[0],
        cmd[1],
        low,
        OPCODE_SET_REPORT,
        data_reg[0],
        data_reg[1],
        payload_len[0],
        payload_len[1],
        report_id,
        PTP_INPUT_MODE_TOUCHPAD,
        0,
    ];
    // The command nibble 0xF signals a full report ID before the data register.
    if report_id >= 0x0F {
        packet.copy_within(4..10, 5);
        packet[4] = report_id;
        i2c_dw::write(bus, addr, &packet)
    } else {
        i2c_dw::write(bus, addr, &packet[..10])
    }
}

fn fetch_hid_descriptor(bus: usize, addr: u8) -> Option<(u16, HidDescriptor)> {
    let mut buf = [0u8; HID_DESCRIPTOR_SIZE];
    for &reg_val in &CANDIDATE_DESC_REGS {
        let reg = reg_val.to_le_bytes();
        if i2c_dw::write_read(bus, addr, &reg, &mut buf).is_err() {
            continue;
        }
        if let Some(desc) = HidDescriptor::parse(&buf) {
            return Some((reg_val, desc));
        }
    }
    None
}

// Do not change discovery speed or assume all devices on the controller
// accept Fast-mode. Check repeated reads against the known ELAN descriptor.
fn verify_fast_mode(bus: usize, addr: u8, reg: u16, desc: HidDescriptor) -> bool {
    probe_speed(
        desc,
        |enabled| i2c_dw::set_fast_mode(bus, addr, enabled).is_ok(),
        || {
            let mut bytes = [0; HID_DESCRIPTOR_SIZE];
            i2c_dw::write_read(bus, addr, &reg.to_le_bytes(), &mut bytes).ok()?;
            HidDescriptor::parse(&bytes)
        },
    )
}

fn probe_speed(
    desc: HidDescriptor,
    mut set_fast: impl FnMut(bool) -> bool,
    mut read_desc: impl FnMut() -> Option<HidDescriptor>,
) -> bool {
    if desc.vendor_id != ELAN_VENDOR_ID || !set_fast(true) {
        return false;
    }
    for _ in 0..3 {
        if read_desc() != Some(desc) {
            set_fast(false);
            return false;
        }
    }
    true
}

fn fetch_report_descriptor(bus: usize, addr: u8, desc: &HidDescriptor) -> ParsedReportMap {
    let length = usize::from(desc.report_desc_length);
    if length == 0 || length > MAX_REPORT_DESC_BYTES || desc.report_desc_register == 0 {
        return ParsedReportMap::default();
    }
    let mut buf = [0u8; MAX_REPORT_DESC_BYTES];
    let reg = desc.report_desc_register.to_le_bytes();
    if i2c_dw::write_read(bus, addr, &reg, &mut buf[..length]).is_err() {
        return ParsedReportMap::default();
    }
    parse_report_descriptor(&buf[..length])
}

/// Probe all initialized DesignWare I2C buses for an ELAN0618 / I2C-HID touchpad.
/// Returns `true` if a touchpad was found and initialized.
pub fn initialize() -> bool {
    if TOUCHPAD.get().is_some() {
        return true;
    }

    let bus_count = i2c_dw::controller_count();
    if bus_count == 0 {
        crate::serial_println!("[INFO] ELAN I2C: no DW I2C controllers available");
        return false;
    }

    for bus in 0..bus_count {
        for &addr in &CANDIDATE_ADDRS {
            let Some((desc_reg, desc)) = fetch_hid_descriptor(bus, addr) else {
                continue;
            };
            if desc.vendor_id != ELAN_VENDOR_ID {
                crate::serial_println!(
                    "[INFO] I2C-HID device on bus {} addr {:#x} reg {:#06x} (VID={:#06x} PID={:#06x})",
                    bus,
                    addr,
                    desc_reg,
                    desc.vendor_id,
                    desc.product_id
                );
            } else {
                crate::serial_println!(
                    "[OK] ELAN I2C-HID touchpad detected on bus {} addr {:#x} reg {:#06x} (VID={:#06x} PID={:#06x} ver={:#06x})",
                    bus,
                    addr,
                    desc_reg,
                    desc.vendor_id,
                    desc.product_id,
                    desc.version_id
                );
            }

            if let Err(err) = send_set_power_on(bus, addr, desc.command_register) {
                crate::serial_println!("[WARN] I2C-HID SET_POWER(ON) failed: {:?}", err);
                continue;
            }
            if let Err(err) = send_reset(bus, addr, desc.command_register) {
                crate::serial_println!("[WARN] I2C-HID RESET failed: {:?}", err);
                continue;
            }

            let reports = fetch_report_descriptor(bus, addr, &desc);
            if let Some(mode_id) = reports.input_mode_feature_report_id {
                if let Err(err) = send_set_input_mode_touchpad(bus, addr, &desc, mode_id) {
                    crate::serial_println!("[WARN] ELAN touchpad mode failed: {:?}", err);
                }
                spin_delay_20_50ms();
            }

            if reports.touchpad.is_none() && reports.mouse.is_none() {
                crate::serial_println!(
                    "[WARN] I2C-HID device on bus {} addr {:#x} has no usable touchpad/mouse report",
                    bus,
                    addr
                );
                continue;
            }

            let fast_mode = verify_fast_mode(bus, addr, desc_reg, desc);
            let (w, h) = crate::framebuffer::dimensions().unwrap_or((1280, 800));
            TOUCHPAD.call_once(|| {
                Mutex::new(ElanState {
                    trace: HoldTrace::default(),
                    stats: PollStats::default(),
                    fast_mode,
                    consecutive_errors: 0,
                    bus,
                    addr,
                    desc,
                    reports,
                    x: (w / 2) as i32,
                    y: (h / 2) as i32,
                    tracking: false,
                    tracked_id: 0,
                    contacts: [Contact::default(); MAX_CONTACTS],
                    contact_len: 0,
                    pending_frame: PendingFrame::default(),
                    rem_x: 0,
                    rem_y: 0,
                    scroll_active: false,
                    scroll_ids: [0; 2],
                    rem_scroll: 0,
                    tap_active: false,
                    tap_start_tick: 0,
                    tap_moved: 0,
                    tap_hold: TapHold::Idle,
                    click_thumb: None,
                    drag_moved: false,
                    release_since: None,
                    release_probe: None,
                    last_drag_end: None,
                    buttons: 0,
                    last_pkt: [0; MAX_INPUT_BYTES],
                    last_pkt_len: 0,
                })
            });

            crate::serial_println!(
                "[OK] ELAN0618 I2C touchpad ready (touchpad={}, mouse={}, max_input={}, fast_mode={})",
                reports.touchpad.is_some(),
                reports.mouse.is_some(),
                desc.max_input_length,
                fast_mode
            );
            return true;
        }
    }

    crate::serial_println!(
        "[WARN] ELAN I2C: probed {} bus(es), no HID descriptor responded on 0x15/0x2C (reg 0x0001/0x0020)",
        bus_count
    );
    false
}

pub fn is_available() -> bool {
    TOUCHPAD.get().is_some()
}

pub(crate) fn dump_stats() {
    let Some(tp) = TOUCHPAD.get() else { return };
    let (stats, fast) = {
        let mut state = tp.lock();
        (core::mem::take(&mut state.stats), state.fast_mode)
    };
    crate::serial_println!(
        "[ELAN] polls={} late={} max_gap_ticks={} read_errors={} reports={} motion={} handoffs={}",
        stats.polls, stats.late, stats.max_gap, stats.read_errors,
        stats.reports, stats.motion, stats.handoffs
    );
    crate::serial_println!(
        "[ELAN] fast_mode={} reads={} max_read_tsc={}", fast, stats.reads, stats.max_read_tsc
    );
}

const MAX_REPORTS_PER_POLL: usize = 4;

// Allow roughly 7 ms of nominal bus time per pass, including the slave
// address and ACK bits. Incomplete hybrid frames survive to the next pass.
fn read_budget(len: usize, fast: bool) -> usize {
    let clocks = if fast { 2800 } else { 700 };
    (clocks / ((len + 1) * 9)).clamp(1, MAX_REPORTS_PER_POLL)
}

fn poll(catch_up: bool) -> bool {
    let Some(tp_mutex) = TOUCHPAD.get() else {
        return false;
    };
    let (bus, addr, read_len, budget, release, release_trace) = {
        let mut state = tp_mutex.lock();
        let len = usize::from(state.desc.max_input_length).clamp(3, MAX_INPUT_BYTES);
        let now = crate::time::timer::ticks();
        state.stats.start(now);
        // Check the bus before expiring a physical drag. A delayed poll can
        // already have the next held sample queued. Tap deadlines still
        // precede the next touch so two separate taps stay independent.
        let release = if state.tap_hold == TapHold::Idle { None } else { state.finish_drag(now) };
        let release_trace = release.map(|_| state.trace.timed_release(now));
        let budget = if catch_up { 1 } else { read_budget(len, state.fast_mode) };
        (state.bus, state.addr, len, budget, release, release_trace)
    };

    let (screen_w, screen_h) = crate::gui::screen_dimensions();
    let mut report = [0u8; MAX_INPUT_BYTES];
    let mut pending = None;
    let mut wake_waiters = false;
    let mut emit = |ev: PointerUpdate| {
        wake_waiters |= crate::gui::push_mouse(ev.x, ev.y, ev.buttons, ev.wheel);
    };

    // A real lift can be the last packet before the device goes idle.
    if let Some(ev) = release {
        emit(ev);
    }
    if let Some(sample) = release_trace {
        queue_trace(sample);
    }

    // Drain queued reports without hammering the I2C bus or reprocessing stale packets
    // left in the input register across ticks (which causes frictionless gliding on lift).
    let mut backlog = false;
    for index in 0..budget {
        let start = unsafe { core::arch::x86_64::_rdtsc() };
        let result = i2c_dw::read(bus, addr, &mut report[..read_len]);
        let elapsed = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(start);
        tp_mutex.lock().record_read(elapsed, result.is_ok(), || {
            i2c_dw::set_fast_mode(bus, addr, false).is_ok()
        });
        if result.is_err() {
            break;
        }

        let pkt = &report[..read_len];
        let report_len = usize::from(u16::from_le_bytes([pkt[0], pkt[1]]));
        if report_len < 3 || report_len > read_len {
            // Clear dedup cache on idle so a future legitimate matching packet is accepted.
            tp_mutex.lock().last_pkt_len = 0;
            break;
        }

        let (old_buttons, update, held_buttons, trace) = {
            let mut state = tp_mutex.lock();
            // Deduplicate stale packets across ticks as well as within the same tick.
            if state.last_pkt_len == report_len && state.last_pkt[..report_len] == pkt[..report_len]
            {
                // A stationary sample can precede queued motion. Look past
                // one duplicate while touching, within the same read budget.
                if index == 0 && (state.contact_len != 0 || state.buttons & 1 != 0) {
                    continue;
                }
                break;
            }
            state.last_pkt[..report_len].copy_from_slice(&pkt[..report_len]);
            state.last_pkt_len = report_len;

            let old = state.buttons;
            let position = (state.x, state.y);
            let update = state.process_report(pkt, screen_w, screen_h);
            state.stats.reports += 1;
            if position != (state.x, state.y) {
                state.stats.motion += 1;
            }
            let held = state.buttons;
            let pixels = (state.x - position.0, state.y - position.1);
            let tap = update.is_some_and(|ev| ev.buttons != held);
            let trace = state.trace.finish(old, held, pixels, tap);
            (old, update, held, trace)
        };
        backlog = index + 1 == budget;

        if let Some(ev) = update {
            queue_update(&mut pending, old_buttons, ev, held_buttons, &mut emit);
        }
        if let Some(sample) = trace {
            queue_trace(sample);
        }
    }

    if let Some(ev) = pending {
        emit(ev);
    }
    let physical_release = {
        let mut state = tp_mutex.lock();
        if state.tap_hold == TapHold::Idle && state.release_since.is_some() {
            let now = crate::time::timer::ticks();
            state.finish_drag(now).map(|ev| (ev, state.trace.timed_release(now)))
        } else {
            None
        }
    };
    if let Some((ev, sample)) = physical_release {
        emit(ev);
        queue_trace(sample);
    }
    if wake_waiters {
        crate::tasking::scheduler::wake_all_blocked_tasks();
    }
    backlog
}

/// Detached kernel service task that polls the ELAN0618 I2C-HID touchpad.
pub fn run_service_task() {
    loop {
        let started = crate::time::timer::ticks();
        // Only a saturated pass can have queued input to catch up on.
        // Never repeat an entire batch after a slow or idle read.
        if poll(false) && crate::time::timer::ticks() != started {
            poll(true);
        }
        crate::time::timer::sleep_ticks(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn fast_probe_reverts_on_failure_or_inconsistent_descriptor() {
        let desc = HidDescriptor::parse(&sample_elan_descriptor()).unwrap();
        let mut changed = desc;
        changed.max_input_length += 1;
        for last in [None, Some(changed), Some(desc)] {
            let mut fast = false;
            let mut reads = [Some(desc), Some(desc), last].into_iter();
            let accepted = probe_speed(desc, |mode| { fast = mode; true }, || reads.next().unwrap());
            assert_eq!(fast, last == Some(desc));
            assert_eq!(accepted, fast);
            assert_eq!(reads.len(), 0);
        }
        let other = HidDescriptor { vendor_id: 0, ..desc };
        assert!(!probe_speed(other, |_| panic!("unexpected speed change"), || None));
    }

    #[test_case]
    fn fallback_after_consecutive_errors_preserves_a_held_drag() {
        let mut state = sample_state();
        state.fast_mode = true;
        let mut packet = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 1];
        let down = state.process_report(&packet, 800, 480).unwrap();
        state.pending_frame.total = 2;
        state.last_pkt_len = packet.len();
        for success in [false, false, true, false, false] {
            state.record_read(10, success, || panic!("early fallback"));
        }
        assert!(state.fast_mode);
        state.record_read(20, false, || true);
        assert!(!state.fast_mode);
        assert_eq!((state.last_pkt_len, state.pending_frame.total), (0, 0));
        assert_eq!((state.stats.reads, state.stats.read_errors, state.stats.max_read_tsc), (6, 5, 20));
        packet[4] += 3;
        let drag = state.process_report(&packet, 800, 480).unwrap();
        assert_eq!((drag.x, drag.buttons), (down.x + 3, 1));
    }

    #[test_case]
    fn polling_budget_limits_long_transfers_at_both_speeds() {
        assert_eq!(read_budget(64, false), 1);
        assert_eq!(read_budget(32, false), 2);
        assert_eq!(read_budget(64, true), 4);
        for len in 3..=MAX_INPUT_BYTES {
            for (fast, clocks) in [(false, 700), (true, 2800)] {
                let reads = read_budget(len, fast);
                assert!((1..=4).contains(&reads));
                assert!(reads * (len + 1) * 9 <= clocks);
            }
        }
    }

    fn sample_elan_descriptor() -> [u8; HID_DESCRIPTOR_SIZE] {
        let mut buf = [0u8; HID_DESCRIPTOR_SIZE];
        buf[0..2].copy_from_slice(&30u16.to_le_bytes()); // wHIDDescLength
        buf[2..4].copy_from_slice(&0x0100u16.to_le_bytes()); // bcdVersion
        buf[4..6].copy_from_slice(&128u16.to_le_bytes()); // wReportDescLength
        buf[6..8].copy_from_slice(&0x0002u16.to_le_bytes()); // wReportDescRegister
        buf[8..10].copy_from_slice(&0x0003u16.to_le_bytes()); // wInputRegister
        buf[10..12].copy_from_slice(&32u16.to_le_bytes()); // wMaxInputLength
        buf[12..14].copy_from_slice(&0x0004u16.to_le_bytes()); // wOutputRegister
        buf[14..16].copy_from_slice(&0u16.to_le_bytes()); // wMaxOutputLength
        buf[16..18].copy_from_slice(&0x0005u16.to_le_bytes()); // wCommandRegister
        buf[18..20].copy_from_slice(&0x0006u16.to_le_bytes()); // wDataRegister
        buf[20..22].copy_from_slice(&ELAN_VENDOR_ID.to_le_bytes()); // wVendorID
        buf[22..24].copy_from_slice(&0x30A1u16.to_le_bytes()); // wProductID
        buf[24..26].copy_from_slice(&0x0001u16.to_le_bytes()); // wVersionID
        buf
    }

    fn sample_ptp_report_descriptor() -> &'static [u8] {
        &[
            0x05, 0x0D, // Usage Page (Digitizer)
            0x09, 0x05, // Usage (Touch Pad)
            0xA1, 0x01, // Collection (Application)
            0x85, 0x04, //   Report ID (4)
            // Finger 1
            0x09, 0x22, //   Usage (Finger)
            0xA1, 0x02, //   Collection (Logical)
            0x09, 0x42, //     Usage (Tip Switch)
            0x15, 0x00, //     Logical Minimum (0)
            0x25, 0x01, //     Logical Maximum (1)
            0x75, 0x01, //     Report Size (1)
            0x95, 0x01, //     Report Count (1)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x75, 0x03, //     Report Size (3)
            0x81, 0x03, //     Input (Const)
            0x09, 0x51, //     Usage (Contact Identifier)
            0x25, 0x0F, //     Logical Maximum (15)
            0x75, 0x04, //     Report Size (4)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x05, 0x01, //     Usage Page (Generic Desktop)
            0x09, 0x30, //     Usage (X)
            0x26, 0xE8, 0x03, // Logical Maximum (1000)
            0x75, 0x10, //     Report Size (16)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x09, 0x31, //     Usage (Y)
            0x26, 0x58, 0x02, // Logical Maximum (600)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0xC0, //         End Collection
            // Finger 2
            0x05, 0x0D, //   Usage Page (Digitizer)
            0x09, 0x22, //   Usage (Finger)
            0xA1, 0x02, //   Collection (Logical)
            0x09, 0x42, //     Usage (Tip Switch)
            0x25, 0x01, //     Logical Maximum (1)
            0x75, 0x01, //     Report Size (1)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x75, 0x03, //     Report Size (3)
            0x81, 0x03, //     Input (Const)
            0x09, 0x51, //     Usage (Contact Identifier)
            0x25, 0x0F, //     Logical Maximum (15)
            0x75, 0x04, //     Report Size (4)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x05, 0x01, //     Usage Page (Generic Desktop)
            0x09, 0x30, //     Usage (X)
            0x26, 0xE8, 0x03, // Logical Maximum (1000)
            0x75, 0x10, //     Report Size (16)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0x09, 0x31, //     Usage (Y)
            0x26, 0x58, 0x02, // Logical Maximum (600)
            0x81, 0x02, //     Input (Data,Var,Abs)
            0xC0, //         End Collection
            // Contact Count + Button
            0x05, 0x0D, //   Usage Page (Digitizer)
            0x09, 0x54, //   Usage (Contact Count)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x01, //   Report Count (1)
            0x81, 0x02, //   Input (Data,Var,Abs)
            0x05, 0x09, //   Usage Page (Button)
            0x09, 0x01, //   Usage (Button 1)
            0x75, 0x01, //   Report Size (1)
            0x81, 0x02, //   Input (Data,Var,Abs)
            0x75, 0x07, //   Report Size (7)
            0x81, 0x03, //   Input (Const)
            0xC0, // End Touch Pad
            0x05, 0x0D, // Usage Page (Digitizer)
            0x09, 0x0E, // Usage (Device Configuration)
            0xA1, 0x01, // Collection (Application)
            // Input Mode Feature
            0x85, 0x05, //   Report ID (5)
            0x05, 0x0D, //   Usage Page (Digitizer)
            0x09, 0x52, //   Usage (Input Mode)
            0x75, 0x08, //   Report Size (8)
            0xB1, 0x02, //   Feature (Data,Var,Abs)
            0xC0, //       End Collection
        ]
    }

    #[test_case]
    fn parses_valid_hid_descriptor_and_rejects_bad_versions() {
        let valid = sample_elan_descriptor();
        let desc = HidDescriptor::parse(&valid).expect("valid descriptor");
        assert_eq!(desc.vendor_id, ELAN_VENDOR_ID);
        assert_eq!(desc.command_register, 0x0005);
        assert_eq!(desc.max_input_length, 32);

        let mut bad = valid;
        bad[2..4].copy_from_slice(&0x0200u16.to_le_bytes());
        assert_eq!(HidDescriptor::parse(&bad), None);
    }

    #[test_case]
    fn builds_i2c_hid_command_packets() {
        assert_eq!(
            build_command_packet(0x0005, OPCODE_SET_POWER, POWER_ON, 0),
            [0x05, 0x00, 0x00, 0x08]
        );
        assert_eq!(
            build_command_packet(0x0005, OPCODE_RESET, 0, 0),
            [0x05, 0x00, 0x00, 0x01]
        );
    }

    fn sample_state() -> ElanState {
        let desc = HidDescriptor::parse(&sample_elan_descriptor()).unwrap();
        let reports = parse_report_descriptor(sample_ptp_report_descriptor());
        assert!(reports.touchpad.is_some());
        assert_eq!(reports.input_mode_feature_report_id, Some(5));

        ElanState {
            trace: HoldTrace::default(),
            stats: PollStats::default(),
            fast_mode: false,
            consecutive_errors: 0,
            bus: 0,
            addr: 0x15,
            desc,
            reports,
            x: 640,
            y: 400,
            tracking: false,
            tracked_id: 0,
            contacts: [Contact::default(); MAX_CONTACTS],
            contact_len: 0,
            pending_frame: PendingFrame::default(),
            rem_x: 0,
            rem_y: 0,
            scroll_active: false,
            scroll_ids: [0; 2],
            rem_scroll: 0,
            tap_active: false,
            tap_start_tick: 0,
            tap_moved: 0,
            tap_hold: TapHold::Idle,
            click_thumb: None,
            drag_moved: false,
            release_since: None,
            release_probe: None,
            last_drag_end: None,
            buttons: 0,
            last_pkt: [0; MAX_INPUT_BYTES],
            last_pkt_len: 0,
        }
    }

    #[test_case]
    fn hybrid_scroll_waits_for_both_contacts_and_recovers_from_a_missing_packet() {
        let mut state = sample_state();
        let tp = state.reports.touchpad.as_mut().unwrap();
        tp.contact_slots = 1;
        tp.contact_count.bit_offset = 40;
        tp.button.bit_offset = 48;
        tp.input_bytes = 7;
        let packet = |id: u8, y: u8, count: u8| {
            [10, 0, 4, id << 4 | 1, 80, 0, y, 0, count, 0]
        };
        for (y, direction) in [(200, 0), (100, 1), (240, -1)] {
            assert_eq!(state.process_report(&packet(1, y, 2), 1000, 600), None);
            let event = state.process_report(&packet(2, y, 0), 1000, 600);
            assert_eq!(event.map_or(0, |e| e.wheel.signum()), direction);
            assert_eq!((state.x, state.y), (640, 400));
            assert!(!state.tap_active);
        }
        assert_eq!(state.process_report(&packet(1, 50, 2), 1000, 600), None);
        state.process_report(&packet(2, 200, 1), 1000, 600);
        assert_eq!(state.contact_len, 1);
        assert_eq!(state.contacts[0].id, 2);
        assert!(!state.scroll_active);
    }

    #[test_case]
    fn drag_follows_motion_across_slot_changes_and_ignores_short_reports() {
        let mut state = sample_state();
        // Stationary thumb first, moving finger second.
        let mut packet = [15, 0, 4, 0x11, 80, 0, 90, 0, 0x21, 100, 0, 60, 0, 2, 1];
        let press = state.process_report(&packet, 1000, 600).unwrap();
        assert_eq!(press.buttons, 1);
        packet[9] += 12;
        let drag = state.process_report(&packet, 1000, 600).unwrap();
        assert!(drag.x > press.x);
        assert_eq!(drag.buttons, 1);

        for i in 3..8 {
            packet.swap(i, i + 5);
        }
        packet[4] += 8;
        let next = state.process_report(&packet, 1000, 600).unwrap();
        assert!(next.x > drag.x);
        assert_eq!(next.y, press.y);
        packet[0] = 14;
        assert_eq!(state.process_report(&packet, 1000, 600), None);
        assert_eq!(state.buttons, 1);
        packet[0] = 15;
        packet[14] = 0;
        assert_eq!(state.process_report(&packet, 1000, 600), None);
        let since = state.release_since.unwrap();
        let release = state.finish_drag(since.wrapping_add(BUTTON_BOUNCE_TICKS)).unwrap();
        assert_eq!(release.buttons, 0);

        let mut pending = None;
        let mut events = [press; 4];
        let mut count = 0;
        for (old, event) in [(0, press), (1, drag), (1, next), (1, release)] {
            queue_update(&mut pending, old, event, event.buttons, |ev| {
                events[count] = ev;
                count += 1;
            });
        }
        assert_eq!(events, [press, drag, next, release]);
        assert!(pending.is_none());
    }

    #[test_case]
    fn tap_then_drag_preserves_batched_motion_and_releases_on_idle() {
        let mut state = sample_state();
        let mut pending = None;
        let mut events = [(0, 0); 4];
        let mut n = 0;
        for (count, x) in [(1, 100), (0, 100), (1, 180), (1, 200), (1, 220), (0, 220)] {
            let packet = [15, 0, 4, 0x11, x, 0, 60, 0, 0, 0, 0, 0, 0, count, 0];
            let old = state.buttons;
            if let Some(ev) = state.process_report(&packet, 1000, 600) {
                queue_update(&mut pending, old, ev, state.buttons, |e| {
                    events[n] = (e.buttons, e.x);
                    n += 1;
                });
            }
        }
        let since = state.release_since.unwrap();
        assert_eq!(state.finish_drag(since.wrapping_add(DRAG_LIFT_TICKS - 1)), None);
        let release = state.finish_drag(since.wrapping_add(DRAG_LIFT_TICKS)).unwrap();
        queue_update(&mut pending, 1, release, state.buttons, |e| {
            events[n] = (e.buttons, e.x);
            n += 1;
        });
        assert!(pending.is_none());
        assert_eq!(n, 4);
        assert_eq!(events[0], (1, 640));
        assert_eq!(events[1].0, 1);
        assert!(640 < events[1].1 && events[1].1 < state.x);
        assert_eq!(&events[2..], &[(1, state.x), (0, state.x)]);
        assert_eq!(state.buttons, 0);
    }

    #[test_case]
    fn double_tap_produces_two_distinct_clicks_but_no_extra_press_on_retouch() {
        let mut state = sample_state();
        let mut pending = None;
        let mut buttons = alloc::vec::Vec::new();
        for count in [1, 0, 0, 1, 0] {
            let p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, count, 0];
            let old = state.buttons;
            if let Some(ev) = state.process_report(&p, 1000, 600) {
                queue_update(&mut pending, old, ev, state.buttons, |ev| buttons.push(ev.buttons));
            } else if count == 1 && old == 1 {
                assert_eq!(buttons, [1]);
            }
        }
        let TapHold::AwaitTouch(start) = state.tap_hold else { panic!("no second press") };
        buttons.push(state.finish_drag(start.wrapping_add(TAP_DRAG_TICKS)).unwrap().buttons);
        assert_eq!(buttons, [1, 0, 1, 0]);
        assert!(pending.is_none());
    }

    #[test_case]
    fn finger_holding_middle_of_pad_does_not_steer_or_drop_the_drag() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 200, 0, 0x21, 100, 0, 150, 0, 1, 1];
        let down = state.process_report(&p, 800, 480).unwrap();
        p[13] = 2;
        assert_eq!(state.process_report(&p, 800, 480), None);
        p[4] += 18;
        p[9] += 2;
        let moved = state.process_report(&p, 800, 480).unwrap();
        assert_eq!((moved.x - down.x, moved.buttons), (2, 1));
        p[13] = 1;
        p[4] -= 16;
        assert_eq!(state.process_report(&p, 800, 480), None);
        assert_eq!(state.buttons, 1);
        p[13] = 2;
        p[9] = 30;
        assert_eq!(state.process_report(&p, 800, 480), None);
        p[9] += 3;
        assert_eq!(state.process_report(&p, 800, 480).unwrap().x, moved.x + 3);
    }

    #[test_case]
    fn precision_pad_maps_both_left_buttons_and_ignores_low_confidence_motion() {
        let mut state = sample_state();
        let mut desc = sample_ptp_report_descriptor().to_vec();
        // Use the first padding bit of each contact for confidence.
        for _ in 0..2 {
            let i = desc.windows(4).position(|w| w == [0x75, 3, 0x81, 3]).unwrap();
            desc.splice(i..i + 4, [0x09, 0x47, 0x81, 2, 0x75, 2, 0x81, 3]);
        }
        let i = desc.windows(4).position(|w| w == [0x75, 7, 0x81, 3]).unwrap();
        desc.splice(i..i + 4, [0x09, 2, 0x81, 2, 0x75, 6, 0x81, 3]);
        state.reports = parse_report_descriptor(&desc);
        let mut p = [15, 0, 4, 0x11, 100, 0, 200, 0, 0x23, 100, 0, 150, 0, 2, 2];
        let down = state.process_report(&p, 800, 480).unwrap();
        assert_eq!((down.buttons, state.contact_len, state.tracked_id), (1, 1, 2));
        for button in [3, 1, 2] {
            p[14] = button;
            p[4] += 27;
            p[9] += 3;
            let before = state.x;
            let ev = state.process_report(&p, 800, 480).unwrap();
            assert_eq!((ev.buttons, ev.x - before, ev.wheel), (1, 3, 0));
        }
        p[8] = 0x21;
        assert_eq!(state.process_report(&p, 800, 480), None);
        assert_eq!(state.buttons, 1);
    }

    #[test_case]
    fn expired_tap_does_not_drag_and_pressure_shifts_do_not_move_clicks() {
        let mut state = sample_state();
        state.tap_hold = TapHold::AwaitTouch(100);
        state.buttons = 1;
        assert_eq!(state.finish_drag(100 + TAP_DRAG_TICKS - 1), None);
        assert_eq!(state.finish_drag(100 + TAP_DRAG_TICKS).unwrap().buttons, 0);
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 0];
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[4] = 125;
        p[14] = 1;
        let down = state.process_report(&p, 1000, 600).unwrap();
        assert_eq!((down.buttons, down.x), (1, 640));
        p[4] = 150;
        let moved = state.process_report(&p, 1000, 600).unwrap();
        assert!(moved.x > down.x);
        p[4] = 120;
        p[14] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        let since = state.release_since.unwrap();
        let up = state.finish_drag(since.wrapping_add(BUTTON_BOUNCE_TICKS)).unwrap();
        assert_eq!((up.buttons, up.x), (0, moved.x));
        p[4] += 1;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert!(!state.tap_active);
    }

    #[test_case]
    fn tap_drag_survives_renumbering_thumb_and_brief_lift() {
        let mut state = sample_state();
        state.tap_hold = TapHold::AwaitTouch(crate::time::timer::ticks());
        state.buttons = 1;
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0x21, 80, 0, 40, 0, 1, 0];
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[4] += 12;
        let first = state.process_report(&p, 1000, 600).unwrap();
        p[3] = 0x31;
        p[4] += 12;
        let next = state.process_report(&p, 1000, 600).unwrap();
        assert!(next.x > first.x && next.buttons == 1);
        p[13] = 2;
        p[4] += 12;
        let held = state.process_report(&p, 1000, 600).unwrap();
        assert!(held.x > next.x && held.buttons == 1 && held.wheel == 0);
        p[13] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert!(state.release_since.is_some());
        p[13] = 1;
        p[4] = 20;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert_eq!(state.x, held.x);
        assert!(state.release_since.is_none());
        p[4] += 12;
        let resumed = state.process_report(&p, 1000, 600).unwrap();
        assert!(resumed.x > held.x && resumed.buttons == 1);
    }

    #[test_case]
    fn trace_skips_hover_and_distinguishes_hardware_and_delayed_release() {
        let mut trace = HoldTrace::default();
        let mut finger = Contact { id: 2, x: 300, y: 200, ..Contact::default() };
        trace.contacts(0, &[finger]);
        assert!(trace.finish(0, 0, (0, 0), false).is_none());
        trace.contacts(1, &[finger]);
        assert_eq!(trace.finish(0, 1, (0, 0), false).unwrap().kind, b'D');
        finger.x -= 3;
        finger.y += 4;
        trace.contacts(1, &[finger]);
        let mut line = trace.finish(1, 1, (-6, 8), false).unwrap();
        line.tick = 123;
        assert_eq!(alloc::format!("{}", line), "TP 123M 1>1 1 2:-3,4 p-6,8");
        trace.contacts(0, &[finger]);
        assert_eq!(trace.finish(1, 1, (0, 0), false).unwrap().kind, b'M');
        assert_eq!(alloc::format!("{}", trace.timed_release(126)), "TP 126u 0>0 1 2:0,0 p0,0");
        trace.contacts(0, &[]);
        assert_eq!(trace.finish(0, 0, (0, 0), false).unwrap().kind, b'.');
        trace.contacts(0, &[finger]);
        assert!(trace.finish(0, 0, (0, 0), false).is_none());
    }

    #[test_case]
    fn held_motion_has_no_hover_slop_and_trace_preserves_both_raw_contacts() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 120, 0, 28, 2, 0x21, 100, 0, 100, 0, 2, 1];
        let down = state.process_report(&p, 800, 480).unwrap();
        let trace = state.trace.finish(0, down.buttons, (0, 0), false).unwrap();
        assert_eq!((trace.kind, trace.raw, trace.count), (b'D', 1, 2));
        let mut last = down;
        for dx in [2, 3, 1, 60, 2] {
            p[9] += dx;
            let ev = state.process_report(&p, 800, 480).unwrap();
            let pixels = (ev.x - last.x, ev.y - last.y);
            let sample = state.trace.finish(last.buttons, ev.buttons, pixels, false).unwrap();
            assert_eq!((sample.kind, sample.raw, sample.held), (b'M', 1, 1));
            assert_eq!((sample.delta[0].x, sample.delta[1].x), (0, i32::from(dx)));
            assert!(pixels.0 > 0);
            if dx <= 3 {
                assert_eq!(pixels, (i32::from(dx), 0));
            }
            last = ev;
        }
        p[14] = 0;
        assert_eq!(state.process_report(&p, 800, 480), None);
        let trace = state.trace.finish(1, state.buttons, (0, 0), false).unwrap();
        assert_eq!((trace.kind, trace.raw, trace.held), (b'M', 0, 1));
        let since = state.release_since.unwrap();
        let up = state.finish_drag(since.wrapping_add(BUTTON_BOUNCE_TICKS)).unwrap();
        assert_eq!((up.x, up.y, up.buttons), (last.x, last.y, 0));
        assert_eq!(state.finish_drag(since.wrapping_add(100)), None);
    }

    #[test_case]
    fn tap_drag_moves_two_pixels_and_survives_a_short_lift() {
        let mut state = sample_state();
        state.tap_hold = TapHold::AwaitTouch(crate::time::timer::ticks());
        state.buttons = 1;
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 0];
        let start = state.x;
        assert_eq!(state.process_report(&p, 800, 480), None);
        p[4] += 2;
        let ev = state.process_report(&p, 800, 480).unwrap();
        assert_eq!((ev.x - start, ev.buttons), (2, 1));
        p[13] = 0;
        assert_eq!(state.process_report(&p, 800, 480), None);
        let since = state.release_since.unwrap();
        assert_eq!(state.finish_drag(since.wrapping_add(24)), None);
        p[13] = 1;
        p[4] = 50;
        assert_eq!(state.process_report(&p, 800, 480), None);
        p[4] += 3;
        let resumed = state.process_report(&p, 800, 480).unwrap();
        assert_eq!((resumed.x - ev.x, resumed.buttons), (3, 1));
    }

    #[test_case]
    fn tap_drag_keeps_press_when_second_finger_arrives_before_motion() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0x21, 80, 0, 40, 0, 1, 0];
        state.process_report(&p, 1000, 600);
        p[13] = 0;
        assert_eq!(state.process_report(&p, 1000, 600).unwrap().buttons, 1);
        p[13] = 1;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert_eq!(state.buttons, 1);
        p[13] = 2;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        for x in [110, 125, 140] {
            p[4] = x;
            let before = state.x;
            let ev = state.process_report(&p, 1000, 600).unwrap();
            assert!(ev.x > before && ev.buttons == 1 && ev.wheel == 0);
        }
    }

    #[test_case]
    fn vertical_drag_keeps_pointer_across_thumb_zone_and_direction_changes() {
        let mut state = sample_state();
        state.y = 240;
        // Both contacts start above the thumb zone. Only finger 2 moves.
        let mut p = [15, 0, 4, 0x11, 80, 0, 180, 0, 0x21, 100, 0, 0, 0, 2, 1];
        p[11..13].copy_from_slice(&446u16.to_le_bytes());
        state.process_report(&p, 800, 480).unwrap();
        for y in [448u16, 450, 452, 454, 452, 450, 448, 446] {
            p[11..13].copy_from_slice(&y.to_le_bytes());
            let ev = state.process_report(&p, 800, 480).expect("lost vertical movement");
            assert_eq!(state.tracked_id, 2);
            assert_eq!((ev.x, ev.y, ev.buttons, ev.wheel), (640, 240 + i32::from(y) - 446, 1, 0));
        }
    }

    #[test_case]
    fn fast_vertical_drag_keeps_direction_but_rejects_an_isolated_jump() {
        let strokes = [(50u16, 68u16, 285u16, 1), (550, 532, 315, -1)];
        for (button, (start, small, fast, sign)) in [0, 1].into_iter()
            .flat_map(|button| strokes.map(|stroke| (button, stroke)))
        {
            let mut state = sample_state();
            state.y = 240;
            if button == 0 {
                state.tap_hold = TapHold::AwaitTouch(crate::time::timer::ticks());
                state.buttons = 1;
            }
            let mut p = [15, 0, 4, 0x11, 100, 0, 0, 0, 0, 0, 0, 0, 0, 1, button];
            p[6..8].copy_from_slice(&start.to_le_bytes());
            let _ = state.process_report(&p, 800, 480);
            assert_eq!(state.buttons, 1);
            p[6..8].copy_from_slice(&small.to_le_bytes());
            let first = state.process_report(&p, 800, 480).unwrap();
            p[6..8].copy_from_slice(&fast.to_le_bytes());
            let ev = state.process_report(&p, 800, 480).expect("dropped fast drag");
            assert_eq!((ev.y - first.y).signum(), sign);
            assert_eq!((ev.x, ev.buttons, ev.wheel), (640, 1, 0));
            p[6..8].copy_from_slice(&start.to_le_bytes());
            assert_eq!(state.process_report(&p, 800, 480), None);
        }
    }

    #[test_case]
    fn lower_finger_can_steer_while_upper_finger_holds_switch() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 120, 0, 28, 2, 0x21, 100, 0, 100, 0, 2, 1];
        assert_eq!(state.process_report(&p, 1000, 600).unwrap().buttons, 1);
        p[4] += 12;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        for x in [144, 156, 168, 180] {
            p[4] = x;
            let before = state.x;
            let ev = state.process_report(&p, 1000, 600).unwrap();
            assert!(ev.x > before && ev.buttons == 1 && ev.wheel == 0);
        }
        assert_eq!(state.tracked_id, 1);
        assert_eq!(state.stats.handoffs, 1);
    }

    #[test_case]
    fn resting_contact_yields_to_continuous_motion_but_not_wobble() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 120, 0, 200, 0, 0x21, 100, 0, 100, 0, 2, 1];
        state.process_report(&p, 1000, 600);
        p[4] += 12;
        let first = state.process_report(&p, 1000, 600).unwrap();
        assert_eq!(state.tracked_id, 1);
        for x in [110, 100, 100, 112] {
            p[9] = x;
            assert_eq!(state.process_report(&p, 1000, 600), None);
            assert_eq!(state.tracked_id, 1);
        }
        p[9] = 125;
        let resumed = state.process_report(&p, 1000, 600).unwrap();
        assert!(resumed.x > first.x);
        assert_eq!((resumed.buttons, resumed.wheel), (1, 0));
        assert_eq!((state.tracked_id, state.stats.handoffs), (2, 1));
    }

    #[test_case]
    fn poll_stats_count_missed_intervals_and_allow_catch_up() {
        let mut stats = PollStats::default();
        for tick in [u64::MAX, 0, 1, 4, 4, 5] {
            stats.start(tick);
        }
        assert_eq!((stats.polls, stats.late, stats.max_gap), (6, 1, 3));
    }

    #[test_case]
    fn clickpad_thumb_holds_switch_while_pointer_lifts_and_repositions() {
        let mut state = sample_state();
        // Thumb at y=540, pointing finger at y=100.
        let mut p = [15, 0, 4, 0x11, 120, 0, 28, 2, 0x21, 100, 0, 100, 0, 2, 1];
        let down = state.process_report(&p, 1000, 600).unwrap();
        assert_eq!(down.buttons, 1);
        p[4] += 30;
        p[9] += 10;
        let moved = state.process_report(&p, 1000, 600).unwrap();
        assert_eq!(state.tracked_id, 2);
        assert!(moved.x > down.x);
        p[4] -= 40;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[13] = 1;
        p[4] += 15;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert_eq!(state.buttons, 1);
        p[13] = 2;
        p[9] = 25;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[9] += 12;
        let resumed = state.process_report(&p, 1000, 600).unwrap();
        assert!(resumed.x > moved.x && resumed.buttons == 1 && resumed.wheel == 0);
        p[13] = 1;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[14] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        let since = state.release_since.unwrap();
        assert_eq!(state.finish_drag(since.wrapping_add(BUTTON_BOUNCE_TICKS)).unwrap().buttons, 0);
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[13] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
    }

    #[test_case]
    fn physical_click_can_drag_with_one_finger_at_bottom_edge() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 120, 0, 28, 2, 0, 0, 0, 0, 0, 1, 1];
        let down = state.process_report(&p, 1000, 600).unwrap();
        p[4] += 10;
        let moved = state.process_report(&p, 1000, 600).unwrap();
        assert!(moved.x > down.x && moved.buttons == 1);
        // Lifting the finger while the switch stays pressed keeps the drag.
        p[13] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[13] = 1;
        p[4] = 30;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[4] += 10;
        assert!(state.process_report(&p, 1000, 600).unwrap().x > moved.x);
    }

    #[test_case]
    fn selection_survives_switch_dropout_and_compatibility_mouse_packets() {
        let mut state = sample_state();
        state.reports.mouse = Some(MouseLayout { report_id: 7, input_bytes: 1, ..MouseLayout::default() });
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 1];
        assert_eq!(state.process_report(&p, 1000, 600).unwrap().buttons, 1);
        p[14] = 0;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert_eq!(state.process_report(&[4, 0, 7, 0], 1000, 600), None);
        let since = state.release_since.unwrap();
        assert_eq!(state.finish_drag(since.wrapping_add(4)), None);
        p[14] = 1;
        p[4] += 15;
        let moved = state.process_report(&p, 1000, 600).unwrap();
        assert!(moved.x > 640 && moved.buttons == 1);
        assert_eq!(state.process_report(&[4, 0, 7, 0], 1000, 600), None);
        assert_eq!(state.buttons, 1);
        assert!(state.drag_moved);
    }

    #[test_case]
    fn contact_chatter_after_drag_cannot_generate_another_click() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 1];
        state.process_report(&p, 1000, 600);
        p[4] += 15;
        state.process_report(&p, 1000, 600);
        p[13] = 0;
        p[14] = 0;
        state.process_report(&p, 1000, 600);
        let now = crate::time::timer::ticks();
        state.release_since = Some(now.wrapping_sub(BUTTON_BOUNCE_TICKS));
        assert_eq!(state.finish_drag(now).unwrap().buttons, 0);
        for count in [1, 0] {
            p[13] = count;
            assert_eq!(state.process_report(&p, 1000, 600), None);
        }
        state.last_drag_end = Some(now.wrapping_sub(DRAG_SETTLE_TICKS));
        p[13] = 1;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[13] = 0;
        assert_eq!(state.process_report(&p, 1000, 600).unwrap().buttons, 1);
    }

    #[test_case]
    fn moving_contact_keeps_one_selection_through_a_long_switch_gap() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 1];
        assert_eq!(state.process_report(&p, 1000, 600).unwrap().buttons, 1);
        p[4] += 10;
        let mut x = state.process_report(&p, 1000, 600).unwrap().x;
        p[14] = 0;
        p[4] += 4;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        for _ in 0..12 {
            // Simulate a delayed poll with more motion waiting on the bus.
            state.release_since = Some(crate::time::timer::ticks().wrapping_sub(BUTTON_BOUNCE_TICKS));
            p[4] += 4;
            let motion = state.process_report(&p, 1000, 600).unwrap();
            assert_eq!(motion.buttons, 1);
            assert!(motion.x > x);
            x = motion.x;
        }
        let last = state.release_since.unwrap();
        assert_eq!(state.finish_drag(last.wrapping_add(BUTTON_BOUNCE_TICKS)).unwrap().buttons, 0);
        assert_eq!(state.finish_drag(last.wrapping_add(100)), None);
    }

    #[test_case]
    fn physical_drag_recovers_motion_after_button_bounce() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0, 0, 0, 0, 0, 1, 1];
        state.process_report(&p, 1000, 600);
        p[4] += 12;
        let first = state.process_report(&p, 1000, 600).unwrap();
        p[14] = 0;
        p[4] += 12;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[14] = 1;
        let resumed = state.process_report(&p, 1000, 600).unwrap();
        assert!(resumed.x > first.x && resumed.buttons == 1);
        assert!(state.release_since.is_none());
    }

    #[test_case]
    fn replacing_a_scroll_contact_does_not_jump() {
        let mut state = sample_state();
        let mut p = [15, 0, 4, 0x11, 100, 0, 60, 0, 0x21, 80, 0, 40, 0, 2, 0];
        assert_eq!(state.process_report(&p, 1000, 600), None);
        p[8] = 0x31;
        p[11] = 240;
        assert_eq!(state.process_report(&p, 1000, 600), None);
        assert_eq!(state.rem_scroll, 0);
    }

    #[test_case]
    fn slow_motion_accumulates_but_jitter_and_unused_slots_are_ignored() {
        let mut state = sample_state();
        let mut packet = [15, 0, 4, 0x11, 100, 0, 60, 0, 0x21, 80, 0, 90, 0, 1, 0];
        for x in [100, 101, 99, 102, 100] {
            packet[4] = x;
            assert_eq!(state.process_report(&packet, 1000, 600), None);
        }
        for x in 101..=120 {
            packet[4] = x;
            state.process_report(&packet, 1000, 600);
        }
        assert!(state.x > 640);
        assert_eq!(state.y, 400);
    }

    #[test_case]
    fn parses_ptp_descriptor_and_tracks_relative_motion() {
        let mut state = sample_state();
        // Helper to build a 15-byte I2C-HID touchpad packet:
        // [len_lo, len_hi, rid=4, f1(5 bytes), f2(5 bytes), count, btn]
        let make_pkt = |f1_tip: bool, f1_x: u16, f1_y: u16, f2_tip: bool, f2_y: u16, cnt: u8, btn: u8| {
            let mut p = [0u8; 15];
            p[0..2].copy_from_slice(&15u16.to_le_bytes());
            p[2] = 4;
            p[3] = if f1_tip { 0x11 } else { 0x10 }; // id=1, tip=bit0
            p[4..6].copy_from_slice(&f1_x.to_le_bytes());
            p[6..8].copy_from_slice(&f1_y.to_le_bytes());
            p[8] = if f2_tip { 0x21 } else { 0x20 }; // id=2, tip=bit0
            p[11..13].copy_from_slice(&f2_y.to_le_bytes());
            p[13] = cnt;
            p[14] = btn;
            p
        };

        // Touch down anchors without moving
        assert_eq!(state.process_report(&make_pkt(true, 100, 100, false, 0, 1, 0), 1000, 600), None);
        // Move right & down
        let moved = state
            .process_report(&make_pkt(true, 200, 160, false, 0, 1, 0), 1000, 600)
            .expect("expected motion update");
        assert!(moved.x > 640);
        assert!(moved.y > 400);
        assert_eq!(moved.buttons, 0);

        // Two-finger vertical scroll
        assert_eq!(
            state.process_report(&make_pkt(true, 200, 300, true, 300, 2, 0), 1000, 600),
            None
        );
        let scrolled = state
            .process_report(&make_pkt(true, 200, 150, true, 150, 2, 0), 1000, 600)
            .expect("expected scroll update");
        assert!(scrolled.wheel > 0);
        let mut steps = 0;
        for y in (90..150).rev() {
            if let Some(ev) = state.process_report(
                &make_pkt(true, 200, y, true, y, 2, 0), 1000, 600,
            ) {
                steps += ev.wheel;
            }
        }
        assert!(steps > 0);
    }

    #[test_case]
    fn motion_curve_applies_deadzone_acceleration_and_spike_clamp() {
        // Deadzone
        assert_eq!(apply_motion_curve(0, 2, 48, 10), 0);
        assert_eq!(apply_motion_curve(2, 2, 48, 10), 0);
        assert_eq!(apply_motion_curve(-2, 2, 48, 10), 0);
        // Fine precision (0.75x, min 1)
        assert_eq!(apply_motion_curve(3, 0, 48, 10), 2);
        assert_eq!(apply_motion_curve(-1, 0, 48, 10), -1);
        // Linear mid-range
        assert_eq!(apply_motion_curve(8, 0, 48, 10), 8);
        // Fast swipe boost (> fast_threshold)
        assert!(apply_motion_curve(20, 0, 48, 10) > 20);
        assert_eq!(apply_motion_curve(20, 0, 48, 10), 27);
        // Spike clamping
        assert_eq!(
            apply_motion_curve(200, 0, 48, 10),
            apply_motion_curve(48, 0, 48, 10)
        );
        assert_eq!(
            apply_motion_curve(-200, 0, 48, 10),
            -apply_motion_curve(48, 0, 48, 10)
        );
    }

    #[test_case]
    fn single_finger_quick_tap_clicks_and_drag_cancels_tap() {
        let mut state = sample_state();

        let make_pkt = |tip: bool, x: u16, y: u16, cnt: u8| {
            let mut p = [0u8; 15];
            p[0..2].copy_from_slice(&15u16.to_le_bytes());
            p[2] = 4;
            p[3] = if tip { 0x11 } else { 0x10 };
            p[4..6].copy_from_slice(&x.to_le_bytes());
            p[6..8].copy_from_slice(&y.to_le_bytes());
            p[13] = cnt;
            p
        };

        // Quick tap down + up triggers synthetic left-click
        assert_eq!(state.process_report(&make_pkt(true, 100, 100, 1), 1000, 600), None);
        let click = state
            .process_report(&make_pkt(false, 100, 100, 0), 1000, 600)
            .expect("expected tap-to-click");
        assert_eq!(click.buttons, 0x01);
        let TapHold::AwaitTouch(tick) = state.tap_hold else { panic!("missing tap hold") };

        // Large drag cancels tap-to-click
        assert_eq!(state.finish_drag(tick.wrapping_add(TAP_DRAG_TICKS)).unwrap().buttons, 0);
        assert_eq!(state.process_report(&make_pkt(true, 100, 100, 1), 1000, 600), None);
        let _ = state.process_report(&make_pkt(true, 220, 100, 1), 1000, 600);
        assert_eq!(state.process_report(&make_pkt(false, 220, 100, 0), 1000, 600), None);
    }
}
