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
const TAP_RELEASE_DELAY_TICKS: u8 = 2; // 20 ms synthetic button hold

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
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
}

impl Contact {
    fn track(&mut self, previous: &[Contact]) {
        if let Some(old) = previous.iter().find(|c| c.id == self.id) {
            // Keep the anchor within a small band of the sample. Jitter stays
            // inside it, but a sequence of one-unit moves still makes progress.
            self.x = old.x.clamp(self.x - TOUCHPAD_DEADZONE, self.x + TOUCHPAD_DEADZONE);
            self.y = old.y.clamp(self.y - TOUCHPAD_DEADZONE, self.y + TOUCHPAD_DEADZONE);
            self.dx = self.x - old.x;
            self.dy = self.y - old.y;
        }
    }

    fn distance(&self) -> i32 {
        self.dx.abs() + self.dy.abs()
    }
}

// Only motion may be replaced by a later sample. In particular, hit testing
// must see the original press position even if a drag starts in the same poll.
fn queue_update(
    pending: &mut Option<PointerUpdate>,
    old_buttons: u8,
    event: PointerUpdate,
    mut emit: impl FnMut(PointerUpdate),
) {
    if event.buttons != old_buttons || event.wheel != 0 {
        if let Some(motion) = pending.take() {
            emit(motion);
        }
        emit(event);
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

struct ElanState {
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
    prev_scroll_y: i32,
    rem_scroll: i32,
    // Tap-to-click gesture tracking
    tap_active: bool,
    tap_start_tick: u64,
    tap_moved: i32,
    tap_release_ticks: u8,
    buttons: u8,
    last_pkt: [u8; MAX_INPUT_BYTES],
    last_pkt_len: usize,
}

impl ElanState {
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
                buttons: u8::from(tp.button.present && tp.button.read_unsigned(data) != 0),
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
                let mut contact = Contact { id, x: cx, y: cy, dx: 0, dy: 0 };
                contact.track(&self.contacts[..self.contact_len]);
                frame.fingers[frame.active] = contact;
                frame.active += 1;
            }
        }
        // Lift records consume slots too. Only complete frames drive gestures.
        frame.received += slots;
        if frame.received < frame.total {
            return None;
        }
        let PendingFrame { fingers: active_fingers, active: active_count, buttons, .. } =
            core::mem::take(frame);
        let was_empty = self.contact_len == 0;
        self.contacts = active_fingers;
        self.contact_len = active_count;

        let button_changed = buttons != self.buttons;
        self.buttons = buttons;

        let max_x = tp.logical_max_x.max(1000);
        let max_y = tp.logical_max_y.max(600);
        let mut wheel = 0i32;

        if active_count == 0 {
            let trigger_tap = self.tap_active
                && buttons == 0
                && self.tap_moved <= (max_x / 40).max(20)
                && crate::time::timer::ticks().wrapping_sub(self.tap_start_tick) <= TAP_MAX_TICKS;
            self.tap_active = false;
            self.tap_moved = 0;
            self.reset_touch_tracking();
            if trigger_tap {
                self.tap_release_ticks = TAP_RELEASE_DELAY_TICKS;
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
            let avg_y = (active_fingers[0].y + active_fingers[1].y) / 2;
            self.tracking = false;
            if self.scroll_active {
                let raw_dy = self.prev_scroll_y - avg_y; // drag down -> scroll down
                // Contact hysteresis already filters jitter. Keep fractional scroll travel.
                let clamped_dy = raw_dy.clamp(-(max_y / 3), max_y / 3);
                let accum = self.rem_scroll + clamped_dy * 12;
                wheel = accum / max_y;
                self.rem_scroll = accum % max_y;
            } else {
                self.scroll_active = true;
                self.rem_scroll = 0;
            }
            self.prev_scroll_y = avg_y;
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
        // During a click-drag the thumb can occupy either slot. Prefer the
        // tracked ID on ties and switch only when another finger is moving.
        let fingers = &active_fingers[..active_count];
        let mut pointer = fingers.iter().find(|c| c.id == self.tracked_id).unwrap_or(&fingers[0]);
        for finger in fingers {
            if finger.distance() > pointer.distance() + TOUCHPAD_DEADZONE
                || (pointer.distance() == 0 && finger.distance() > 0)
            {
                pointer = finger;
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
            self.tap_active = was_empty && buttons == 0;
            self.tap_start_tick = crate::time::timer::ticks();
            self.tap_moved = 0;
        }
        if self.tracking {
            let raw_dx = pointer.dx;
            let raw_dy = pointer.dy;

            // Reject sudden coordinate teleport spikes by re-anchoring cleanly.
            if raw_dx.abs() > max_x / 3 || raw_dy.abs() > max_y / 3 {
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
                let dx = apply_motion_curve(base_dx, 0, TOUCHPAD_SPIKE_MAX_PX, TOUCHPAD_FAST_PX);
                let dy = apply_motion_curve(base_dy, 0, TOUCHPAD_SPIKE_MAX_PX, TOUCHPAD_FAST_PX);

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
        let wheel = if mouse.wheel.present {
            mouse.wheel.read_signed(data)
        } else {
            0
        };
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

pub(crate) fn resume_at(x: i32, y: i32) {
    if let Some(tp) = TOUCHPAD.get() {
        let mut state = tp.lock();
        state.x = x;
        state.y = y;
        state.tap_release_ticks = 0;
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

            let (w, h) = crate::framebuffer::dimensions().unwrap_or((1280, 800));
            TOUCHPAD.call_once(|| {
                Mutex::new(ElanState {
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
                    prev_scroll_y: 0,
                    rem_scroll: 0,
                    tap_active: false,
                    tap_start_tick: 0,
                    tap_moved: 0,
                    tap_release_ticks: 0,
                    buttons: 0,
                    last_pkt: [0; MAX_INPUT_BYTES],
                    last_pkt_len: 0,
                })
            });

            crate::serial_println!(
                "[OK] ELAN0618 I2C touchpad ready (touchpad={}, mouse={}, max_input={})",
                reports.touchpad.is_some(),
                reports.mouse.is_some(),
                desc.max_input_length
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

const MAX_REPORTS_PER_TICK: usize = 4;

pub fn poll() {
    let Some(tp_mutex) = TOUCHPAD.get() else {
        return;
    };
    let (bus, addr, read_len, auto_release) = {
        let mut state = tp_mutex.lock();
        let len = usize::from(state.desc.max_input_length).clamp(3, MAX_INPUT_BYTES);
        let release = if state.tap_release_ticks > 0 {
            state.tap_release_ticks -= 1;
            if state.tap_release_ticks == 0 {
                Some(PointerUpdate {
                    x: state.x,
                    y: state.y,
                    buttons: state.buttons,
                    wheel: 0,
                })
            } else {
                None
            }
        } else {
            None
        };
        (state.bus, state.addr, len, release)
    };

    if let Some(rel) = auto_release {
        crate::gui::push_mouse(rel.x, rel.y, rel.buttons, rel.wheel);
        crate::tasking::scheduler::wake_all_blocked_tasks();
    }

    let (screen_w, screen_h) = crate::gui::screen_dimensions();
    let mut report = [0u8; MAX_INPUT_BYTES];
    let mut pending = None;
    let mut delivered = false;
    let mut emit = |ev: PointerUpdate| {
        crate::gui::push_mouse(ev.x, ev.y, ev.buttons, ev.wheel);
        delivered = true;
    };

    // Drain queued reports without hammering the I2C bus or reprocessing stale packets
    // left in the input register across ticks (which causes frictionless gliding on lift).
    for _ in 0..MAX_REPORTS_PER_TICK {
        if i2c_dw::read(bus, addr, &mut report[..read_len]).is_err() {
            break;
        }

        let pkt = &report[..read_len];
        let report_len = usize::from(u16::from_le_bytes([pkt[0], pkt[1]]));
        if report_len < 3 || report_len > read_len {
            // Clear dedup cache on idle so a future legitimate matching packet is accepted.
            tp_mutex.lock().last_pkt_len = 0;
            break;
        }

        let (old_buttons, update) = {
            let mut state = tp_mutex.lock();
            // Deduplicate stale packets across ticks as well as within the same tick.
            if state.last_pkt_len == report_len && state.last_pkt[..report_len] == pkt[..report_len]
            {
                break;
            }
            state.last_pkt[..report_len].copy_from_slice(&pkt[..report_len]);
            state.last_pkt_len = report_len;

            (state.buttons, state.process_report(pkt, screen_w, screen_h))
        };

        if let Some(ev) = update {
            queue_update(&mut pending, old_buttons, ev, &mut emit);
        }
    }

    if let Some(ev) = pending {
        emit(ev);
    }
    if delivered {
        crate::tasking::scheduler::wake_all_blocked_tasks();
    }
}

/// Detached kernel service task that polls the ELAN0618 I2C-HID touchpad.
pub fn run_service_task() {
    loop {
        poll();
        crate::time::timer::sleep_ticks(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            prev_scroll_y: 0,
            rem_scroll: 0,
            tap_active: false,
            tap_start_tick: 0,
            tap_moved: 0,
            tap_release_ticks: 0,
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
        let release = state.process_report(&packet, 1000, 600).unwrap();
        assert_eq!(release.buttons, 0);

        let mut pending = None;
        let mut events = [press; 3];
        let mut count = 0;
        for (old, event) in [(0, press), (1, drag), (1, next), (1, release)] {
            queue_update(&mut pending, old, event, |ev| {
                events[count] = ev;
                count += 1;
            });
        }
        assert_eq!(events, [press, next, release]);
        assert!(pending.is_none());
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
        assert!(state.tap_release_ticks > 0);

        // Large drag cancels tap-to-click
        state.tap_release_ticks = 0;
        assert_eq!(state.process_report(&make_pkt(true, 100, 100, 1), 1000, 600), None);
        let _ = state.process_report(&make_pkt(true, 220, 100, 1), 1000, 600);
        assert_eq!(state.process_report(&make_pkt(false, 220, 100, 0), 1000, 600), None);
    }
}
