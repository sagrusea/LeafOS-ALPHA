//! Lenovo V130-15IKB ECMB layout. GBST and GBIF construct temporary
//! SystemMemory regions over the same counters already named by the EC.
//! Read only those counters, without running the vendor's SMI helpers.
use super::aml::{Namespace, Path};

pub(super) const BASE: usize = 0xfe80_2000;

pub(super) fn matches(ns: &Namespace, device: &Path) -> bool {
    let Some((name, ec)) = device.split_last() else {
        return false;
    };
    if name != b"BAT0" || ec.last() != Some(b"EC0_") {
        return false;
    }
    for (field, offset, width) in [(*b"NB0S", 8, 8), (*b"B0RC", 128, 16), (*b"B0FC", 130, 16)] {
        if ns.memory_field(ec, field) != Some((BASE, 512, offset * 8, width)) {
            return false;
        }
    }
    // Both helper calls must point at the same memory window. Never map
    // an arbitrary address obtained from a firmware method.
    [(*b"_BST", b"GBST"), (*b"_BIF", b"GBIF")]
        .into_iter()
        .all(|(method, helper)| {
            ns.method(device, method).is_some_and(|body| {
                body.windows(9).any(|w| {
                    &w[..4] == helper && w[4] == 0x0c && w[5..] == (BASE as u32 + 128).to_le_bytes()
                })
            })
        })
}

#[derive(Debug, PartialEq)]
pub(super) struct Reading {
    pub flags: u64,
    pub capacity: Option<(u64, u64, u64)>,
}

pub(super) fn sample(read: impl Fn(usize) -> u8) -> Option<Reading> {
    let word = |offset| u16::from_le_bytes([read(offset), read(offset + 1)]);
    for _ in 0..3 {
        let state = read(8);
        if state == 0xff || state & 1 == 0 {
            return None;
        }
        let remaining = word(128);
        let full = word(130);
        if remaining != word(128) || full != word(130) || state != read(8) {
            continue;
        }
        // Mirror GBST's charging, discharging and critical bits. Both
        // counters use the same scale, so no energy conversion is needed.
        let mut flags = match state & 6 {
            2 | 6 if state & 0x20 == 0 => 2,
            4 => 1,
            _ => 0,
        };
        if state & 0x10 != 0 {
            flags |= 4
        }
        let capacity = if full == 0 || full == u16::MAX || remaining == u16::MAX {
            None
        } else {
            Some((
                u64::from(read(139) & 0x80 == 0),
                u64::from(remaining),
                u64::from(full),
            ))
        };
        return Some(Reading { flags, capacity });
    }
    None
}
