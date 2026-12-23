//! Kaby Lake GT2 firmware handoff. Only wake the register domains long
//! enough to verify command submission is inactive and publish the PTEs.
//! Register definitions: i915 intel_gt_regs.h and intel_engine_regs.h.
use crate::mm;

const DOMAINS: [(usize, usize); 3] = [
    (0xa188, 0x130044), // GT
    (0xa278, 0x0d84),   // render
    (0xa270, 0x0d88),   // media
];
const KERNEL: u32 = 1;
const MASK: u32 = KERNEL << 16;
const ENGINES: [(usize, &str); 4] = [
    (0x02000, "GGTT: render engine busy"),
    (0x22000, "GGTT: blitter busy"),
    (0x12000, "GGTT: video decoder busy"),
    (0x1a000, "GGTT: video enhancement busy"),
];

#[derive(Clone, Copy)]
struct Reg(*mut u32);

impl Reg {
    fn map(base: u64, offset: usize) -> Result<Self, &'static str> {
        let page = mm::map_mmio_page(base + (offset & !4095) as u64)
            .map_err(|_| "GGTT: cannot map GT registers")?;
        Ok(Self((page.as_u64() as usize + (offset & 4095)) as *mut u32))
    }

    fn read(self) -> u32 {
        unsafe { self.0.read_volatile() }
    }
}

pub(in crate::drivers::gpu::intel) struct Wake {
    request: Reg,
    ack: Reg,
}

// Permanently mapped device registers, accessed only under the display
// writer lock. The completion poll may run on a different processor.
unsafe impl Send for Wake {}

pub(in crate::drivers::gpu::intel) fn wake_blitter(regs: u64) -> Option<Wake> {
    let (request, ack) = DOMAINS[0];
    Wake::acquire(Reg::map(regs, request).ok()?, Reg::map(regs, ack).ok()?).ok()
}

impl Wake {
    #[cfg(test)]
    pub(in crate::drivers::gpu::intel) fn simulated(request: &mut u32, ack: &mut u32) -> Self {
        Self {
            request: Reg(request),
            ack: Reg(ack),
        }
    }

    fn acquire(request: Reg, ack: Reg) -> Result<Self, &'static str> {
        // Never clear a request we did not make. The upper half is a
        // write mask, so other hardware clients keep their requests.
        if (request.read() | ack.read()) & KERNEL != 0 {
            return Err("GGTT: GT wake request already owned");
        }
        let wake = Self { request, ack };
        unsafe { request.0.write_volatile(MASK | KERNEL) };
        if !wake.wait(true) {
            return Err("GGTT: GT wake timeout");
        }
        Ok(wake)
    }

    fn wait(&self, active: bool) -> bool {
        for _ in 0..20_000 {
            let value = self.ack.read();
            if value == u32::MAX {
                return false;
            }
            if (value & KERNEL != 0) == active {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        unsafe { self.request.0.write_volatile(MASK) };
        if !self.wait(false) {
            crate::serial_println!("[GPU] Intel GT wake release timeout");
        }
    }
}

fn publish_if_idle(
    mut read: impl FnMut(usize) -> Result<u32, &'static str>,
    publish: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let guc = read(0xc000)?;
    // GUC_STATUS: refuse a running microkernel or inaccessible register.
    if guc == u32::MAX || (guc & 1 == 0 && guc & 0xff00 != 0) {
        return Err("GGTT: GuC active");
    }
    for (base, reason) in ENGINES {
        // No driver software queue exists yet. Do not disturb inherited
        // execlists or an enabled legacy ring, even if momentarily idle.
        if read(base + 0x29c)? & (1 << 15) != 0 || read(base + 0x3c)? & 1 != 0 {
            return Err(reason);
        }
    }
    publish()
}

// Keep even disabled firmware ring storage and hardware status pages
// reserved. Execlists are rejected above, so no inherited logical context
// can be submitted or resumed while LeafOS owns the display.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Reservations {
    rings: [(usize, usize); 4],
    status: [usize; 4],
}

impl Reservations {
    fn read(
        mut read: impl FnMut(usize) -> Result<u32, &'static str>,
    ) -> Result<Self, &'static str> {
        let mut r = Self::default();
        for (i, (base, _)) in ENGINES.iter().enumerate() {
            let start = read(base + 0x38)?;
            let ctl = read(base + 0x3c)?;
            let hws = read(base + 0x80)?;
            if [start, ctl, hws].contains(&u32::MAX) || ctl & 1 != 0 {
                return Err("GGTT: engine state changed");
            }
            r.rings[i] = (
                (start >> 12) as usize,
                ((ctl & 0x1ff000) >> 12) as usize + 1,
            );
            r.status[i] = (hws >> 12) as usize;
        }
        Ok(r)
    }

    pub fn owner(&self, page: usize) -> Option<super::Owner> {
        for (i, &(base, len)) in self.rings.iter().enumerate() {
            if (base..base + len).contains(&page) {
                return Some(super::Owner::FirmwareRing(i as u8));
            }
            if self.status[i] == page {
                return Some(super::Owner::FirmwareStatus(i as u8));
            }
        }
        None
    }
}

pub(super) fn with_idle_gt(
    regs: u64,
    publish: impl FnOnce(Reservations) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let acquire = |(request, ack)| Wake::acquire(Reg::map(regs, request)?, Reg::map(regs, ack)?);
    let _gt = acquire(DOMAINS[0])?;
    let _render = acquire(DOMAINS[1])?;
    let _media = acquire(DOMAINS[2])?;
    let read = |offset| Ok(Reg::map(regs, offset)?.read());
    publish_if_idle(read, || publish(Reservations::read(read)?))
}

#[cfg(test)]
#[test_case]
fn disabled_firmware_rings_and_status_pages_stay_reserved() {
    let r = Reservations::read(|reg| {
        Ok(match reg {
            0x22038 => 0x80000000,
            0x2203c => 0x3000,
            0x22080 => 0x80008000,
            _ => 0,
        })
    })
    .unwrap();
    assert_eq!(r.owner(0x80000), Some(super::Owner::FirmwareRing(1)));
    assert_eq!(r.owner(0x80003), Some(super::Owner::FirmwareRing(1)));
    assert_eq!(r.owner(0x80004), None);
    assert_eq!(r.owner(0x80008), Some(super::Owner::FirmwareStatus(1)));
}

#[cfg(test)]
#[test_case]
fn handoff_requires_inactive_gt_submission() {
    let blocked = || panic!("published mappings on a busy GPU");
    let mut published = false;
    publish_if_idle(
        |_| Ok(0),
        || {
            published = true;
            Ok(())
        },
    )
    .unwrap();
    assert!(published);
    for (base, _) in ENGINES {
        for (reg, bits) in [(base + 0x29c, 1 << 15), (base + 0x3c, 1)] {
            assert!(publish_if_idle(|r| Ok(if r == reg { bits } else { 0 }), blocked).is_err());
        }
    }
    assert!(publish_if_idle(|r| Ok(if r == 0xc000 { 0x100 } else { 0 }), blocked).is_err());
    assert!(publish_if_idle(|_| Ok(u32::MAX), blocked).is_err());
    assert!(publish_if_idle(|_| Err("missing MMIO"), blocked).is_err());
}

#[cfg(test)]
#[test_case]
fn wake_timeout_releases_only_our_request() {
    let mut request = 0;
    let mut ack = 0;
    assert!(Wake::acquire(Reg(&mut request), Reg(&mut ack)).is_err());
    assert_eq!(request, MASK);
    request = KERNEL;
    assert!(Wake::acquire(Reg(&mut request), Reg(&mut ack)).is_err());
    assert_eq!(request, KERNEL);
}
