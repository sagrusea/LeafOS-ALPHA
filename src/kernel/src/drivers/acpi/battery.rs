use super::aml::{Namespace, Path, Value};
use super::lenovo;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
mod hardware;
use hardware::Controller;
static READER: spin::Mutex<Option<Reader>> = spin::Mutex::new(None);
static NEXT_POLL: AtomicU64 = AtomicU64::new(u64::MAX);
static SNAPSHOT: AtomicU64 = AtomicU64::new(0);

pub const PRESENT: u64 = 1;
pub const DISCHARGING: u64 = 2;
pub const CHARGING: u64 = 4;
pub const CRITICAL: u64 = 8;
const STATUS_UNAVAILABLE: u64 = 16;
pub const UNKNOWN: u8 = 255;

pub fn status() -> u64 {
    SNAPSHOT.load(Ordering::Acquire)
}

struct Reader {
    aml: Namespace<'static>,
    devices: Vec<Path>,
    controller: Option<Controller>,
    mapped_ec: Option<usize>,
    first_sample: bool,
}

pub fn initialize(rsdp: u64, offset: u64) {
    let Some(streams) = (unsafe { super::aml_tables(rsdp, offset) }) else {
        return;
    };
    if !streams.iter().any(|s| {
        s.windows(7).any(|w| w == b"PNP0C0A") || s.windows(4).any(|w| w == [0x41, 0xd0, 0x0c, 0x0a])
    }) {
        return;
    }
    let mut aml = Namespace::default();
    for (index, stream) in streams.into_iter().enumerate() {
        if aml.load_table(stream).is_none() {
            crate::serial_println!("[battery] incomplete AML table {}", index);
        }
    }
    if let Some(reader) = Reader::from_namespace(aml) {
        *READER.lock() = Some(reader);
        NEXT_POLL.store(0, Ordering::Release);
        poll();
        crate::serial_println!("[battery] first status {:#x}", status());
    } else {
        crate::serial_println!("[battery] PNP0C0A in firmware but device discovery failed");
    }
}

impl Reader {
    fn from_namespace(mut aml: Namespace<'static>) -> Option<Self> {
        let devices = aml.devices(0x0a0cd041, b"PNP0C0A");
        if devices.is_empty() {
            return None;
        }
        let controllers = aml.devices(0x090cd041, b"PNP0C09");
        let mapped_ec = devices
            .iter()
            .any(|d| lenovo::matches(&aml, d))
            .then(|| {
                let result = crate::mm::map_mmio_page(lenovo::BASE as u64);
                crate::serial_println!("[battery] Lenovo ECMB mapped={}", result.is_ok());
                result.ok().map(|addr| addr.as_u64() as usize)
            })
            .flatten();
        let mut usable = controllers.iter().filter_map(|ec| {
            let controller = match aml.get(ec, *b"_CRS", &|_| None) {
                Some(Value::Bytes(bytes)) => Controller::parse(bytes),
                _ => None,
            }?;
            Some((ec, controller))
        });
        let first = usable.next();
        let controller = if usable.next().is_none()
            && let Some((ec, controller)) = first
        {
            if aml
                .connect_ec(ec, &|address| controller.read(address))
                .is_none()
            {
                crate::serial_println!("[battery] EC _REG evaluation failed");
            }
            Some(controller)
        } else {
            None
        };
        crate::serial_println!(
            "[battery] devices={} ECs={} usable EC={}",
            devices.len(),
            controllers.len(),
            controller.is_some()
        );
        Some(Self {
            aml,
            devices,
            controller,
            mapped_ec,
            first_sample: true,
        })
    }

    fn sample(&self, device: &Path) -> Option<Sample> {
        if let Some(base) = self.mapped_ec
            && lenovo::matches(&self.aml, device)
        {
            // The matched ECMB fields are all within the mapped 4 KiB page.
            let value = lenovo::sample(|offset| unsafe {
                core::ptr::read_volatile((base + offset) as *const u8)
            })?;
            return Some(Sample {
                flags: value.flags,
                capacity: value.capacity,
            });
        }
        let read = |address| self.controller.as_ref()?.read(address);
        let get = |name| self.aml.get(device, name, &read);
        let sta = get(*b"_STA").and_then(|v| v.number());
        if self.first_sample {
            crate::serial_println!("[battery] _STA={:?}", sta);
        }
        if sta.is_some_and(|s| s & 0x11 != 0x11) {
            return None;
        }
        let bst = get(*b"_BST");
        let Some((bst, flags)) = bst.as_ref().and_then(|b| Some((b, b.field(0)?))) else {
            if self.first_sample {
                crate::serial_println!("[battery] _BST unavailable");
            }
            return sta.is_some().then_some(Sample {
                flags: STATUS_UNAVAILABLE,
                capacity: None,
            });
        };
        let remaining = bst.field(2);
        // A failed _STA is not an explicit empty bay. Require a live
        // capacity reading before accepting _BST on its own.
        if sta.is_none() && self.aml.has(device, *b"_STA") && remaining.is_none() {
            return None;
        }
        let capacity = [(*b"_BIX", 3), (*b"_BIF", 2)]
            .into_iter()
            .find_map(|(name, index)| {
                let info = get(name)?;
                let full = info.field(index).filter(|n| *n > 0)?;
                Some((info.field(index - 2)?, remaining?, full))
            });
        Some(Sample { flags, capacity })
    }
}
struct Sample {
    flags: u64,
    // power unit, remaining capacity, last full charge
    capacity: Option<(u64, u64, u64)>,
}

fn combine(samples: impl Iterator<Item = Sample>) -> u64 {
    let (mut flags, mut total, mut full, mut percentages, mut count) = (0, 0, 0, 0, 0);
    let mut unit = None;
    let mut mixed = false;
    for sample in samples {
        flags |= PRESENT | ((sample.flags & 7) << 1);
        if sample.flags == STATUS_UNAVAILABLE {
            flags |= STATUS_UNAVAILABLE;
        }
        if let Some((u, n, max)) = sample.capacity {
            mixed |= unit.replace(u).is_some_and(|old| old != u);
            total += n.min(max);
            full += max;
            percentages += 100 * n.min(max) / max;
            count += 1;
        }
    }
    if flags == 0 {
        return 0;
    }
    let percent = if count == 0 {
        UNKNOWN as u64
    } else if mixed {
        percentages / count
    } else {
        100 * total / full
    };
    flags | percent << 8
}

/// Return changed status bits. Only PRESENT changes the top bar layout.
pub fn poll() -> u64 {
    let now = crate::timer::ticks();
    if now < NEXT_POLL.load(Ordering::Acquire) {
        return 0;
    }
    let Some(mut lock) = READER.try_lock() else {
        return 0;
    };
    let Some(reader) = lock.as_mut() else {
        return 0;
    };
    // Another CPU may have sampled between the fast path and try_lock.
    if now < NEXT_POLL.load(Ordering::Relaxed) {
        return 0;
    }
    let value = combine(reader.devices.iter().filter_map(|d| reader.sample(d)));
    // Memory-mapped reads are cheap. Limit firmware method calls to once a second.
    let hz = crate::timer::TICKS_PER_SECOND;
    reader.first_sample = false;
    let interval = if reader.mapped_ec.is_some() { hz / 4 } else { hz };
    NEXT_POLL.store(now + interval, Ordering::Release);
    SNAPSHOT.swap(value, Ordering::AcqRel) ^ value
}

#[cfg(test)]
mod tests;
