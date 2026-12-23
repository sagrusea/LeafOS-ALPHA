//! Restricted GGTT takeover after ExitBootServices on a native Kaby Lake
//! client. A PTE present bit controls translation, not allocator ownership.
//! Keep the firmware aperture, display mappings and top of GGTT intact.
use super::super::{ENABLE, PIPE_A, PIPE_STEP, PLANE_CTL, PLANE_SURF, PLANE_SURFLIVE, register};
use super::{
    PAGE, PRESENT, pci,
    space::{Owner, Space},
};
use crate::mm;
use alloc::vec::Vec;

// Only on a 4 GiB GGTT. Stay away from both the mappable aperture and
// the firmware/GuC reservations at the top. Indices are in 4 KiB pages.
const START: usize = (2 << 30) / PAGE;
const END: usize = (3 << 30) / PAGE;
// KBL PRM vol. 5, Global GTT: client HAW = 39. Bits 63:39 and 11:1
// are ignored by hardware; never include them in a physical address.
const ADDRESS: u64 = ((1 << 39) - 1) & !4095;
const CURSOR_MODE: u32 = 0x27;

fn dram_limit() -> Result<u64, &'static str> {
    let host = pci::PciAddress {
        bus: 0,
        device: 0,
        function: 0,
    };
    if pci::read_config_word(host, 0) != 0x8086 {
        return Err("GGTT: unknown host bridge");
    }
    // Intel system agent TOUUD. Preserve even unlisted holes below 4 GiB
    // (including stolen memory and PCI MMIO).
    let raw =
        (u64::from(pci::read_config(host, 0xac)) << 32) | u64::from(pci::read_config(host, 0xa8));
    if raw < 1 << 20 || raw >= 1 << 39 {
        return Err("GGTT: invalid upper DRAM limit");
    }
    Ok((raw & !0xfffff).max(1 << 32))
}

fn check_planes(boot: u32, mut read: impl FnMut(u64) -> Option<u32>) -> Result<(), &'static str> {
    let mut matched = false;
    for i in 0..3 {
        let base = PIPE_A + i * PIPE_STEP;
        let reg = |off: usize| base + off as u64;
        let primary = read(reg(PLANE_CTL)).ok_or("GGTT: unreadable pipe")?;
        if primary == u32::MAX {
            // Power-gated pipes have no active planes.
            continue;
        }
        if primary & ENABLE != 0 {
            if matched
                || read(reg(PLANE_SURF)) != Some(boot)
                || read(reg(PLANE_SURFLIVE)).map(|v| v & !4095) != Some(boot)
            {
                return Err("GGTT: primary plane changed");
            }
            matched = true;
        }
        // KBL has two additional universal planes per pipe and a cursor.
        for offset in [0x280, 0x380] {
            if read(reg(offset)).is_none_or(|v| v & ENABLE != 0) {
                return Err("GGTT: secondary plane busy");
            }
        }
        if read(reg(0x80)).is_none_or(|v| v & CURSOR_MODE != 0) {
            return Err("GGTT: firmware cursor busy");
        }
    }
    matched.then_some(()).ok_or("GGTT: no live boot plane")
}

pub(super) fn check_display(regs: u64, boot: u32) -> Result<(), &'static str> {
    check_planes(boot, |offset| register(regs, offset).ok())
}

// Firmware reserves physical memory (including stolen DRAM) separately
// from the GPU virtual aperture. Never allocate a GGTT alias to either.
struct Host {
    dram_end: u64,
    stolen: core::ops::Range<u64>,
}

impl Host {
    fn read() -> Result<Self, &'static str> {
        let host = pci::PciAddress {
            bus: 0,
            device: 0,
            function: 0,
        };
        let bdsm = (pci::read_config(host, 0xb0) & 0xfff0_0000) as u64;
        let tolud = (pci::read_config(host, 0xbc) & 0xfff0_0000) as u64;
        if bdsm == 0 || bdsm >= tolud {
            return Err("GGTT: invalid stolen memory limits");
        }
        Ok(Self {
            dram_end: dram_limit()?,
            stolen: bdsm..tolud,
        })
    }

    fn owner(&self, value: u64, memory: impl FnOnce(u64) -> Option<bool>) -> Owner {
        if value == u64::MAX {
            return Owner::Firmware;
        }
        if value & PRESENT == 0 {
            return Owner::Free;
        }
        let address = value & ADDRESS;
        if self.stolen.contains(&address) {
            return Owner::Stolen;
        }
        // No firmware client may own conventional RAM after EBS. This
        // import is committed only after checking *all* submission engines,
        // GuC, native PCI ownership, DMA translation and the display again.
        // Old PTE targets are never accessed or allocated as backing.
        if address != 0 && memory(address).unwrap_or(address >= self.dram_end) {
            Owner::Free
        } else {
            Owner::Firmware
        }
    }
}

pub(super) struct Import {
    pub space: Space,
    pub reservations: super::engines::Reservations,
    pub start: usize,
    pub snapshot: Vec<u64>,
}

pub(super) fn import(
    regs: u64,
    total: usize,
    boot: u32,
    pages: usize,
    mut read: impl FnMut(usize) -> Option<u64>,
) -> Result<Import, &'static str> {
    if core::arch::x86_64::__cpuid(1).ecx & (1 << 31) != 0 {
        return Err("GGTT: virtualized graphics");
    }
    check_display(regs, boot)?;
    let mut reservations = super::engines::Reservations::default();
    super::engines::with_idle_gt(regs, |state| {
        reservations = state;
        Ok(())
    })?;
    let host = Host::read()?;
    // Import once, with no gaps at the former 128 MiB window boundaries.
    // On smaller GGTTs, only take empty PTEs above the firmware aperture.
    let large = total == (1usize << 32) / PAGE;
    let start = if large { START } else { (512 << 20) / PAGE };
    let end = if large {
        END
    } else {
        total - (16 << 20) / PAGE
    };
    let first = boot as usize / PAGE;
    if first + pages + super::ALIGN > start || end <= start {
        return Err("GGTT: boot plane overlaps managed space");
    }
    let mut space = Space::default();
    space.append(first, Owner::Firmware)?;
    space.append(pages, Owner::Boot)?;
    space.append(start - first - pages, Owner::Firmware)?;
    let mut snapshot = Vec::new();
    snapshot
        .try_reserve_exact(end - start)
        .map_err(|_| "GGTT: snapshot RAM")?;
    for page in start..end {
        snapshot.push(read(page).ok_or("GGTT: unreadable table")?);
    }
    // Never allocate while holding the memory manager: heap growth takes
    // that lock too. Classify in small batches, then append compact runs.
    let mut owners = [Owner::Firmware; 256];
    let mut index = start;
    for chunk in snapshot.chunks(owners.len()) {
        mm::with_manager(|m| {
            for (&pte, out) in chunk.iter().zip(&mut owners) {
                *out = if !large && pte & PRESENT != 0 {
                    Owner::Firmware
                } else {
                    host.owner(pte, |p| m.boot_memory_is_conventional(p))
                };
            }
        })
        .map_err(|_| "GGTT: memory map unavailable")?;
        for &owner in &owners[..chunk.len()] {
            space.append(1, reservations.owner(index).unwrap_or(owner))?;
            index += 1;
        }
    }
    space.append(total - end, Owner::Firmware)?;
    Ok(Import {
        space,
        reservations,
        start,
        snapshot,
    })
}

#[cfg(test)]
#[test_case]
fn ownership_uses_efi_and_stolen_ranges_instead_of_ignored_bits() {
    let host = Host {
        dram_end: 8 << 30,
        stolen: 0xc0000000..0xd0000000,
    };
    for high in [0, 1 << 60] {
        assert_eq!(host.owner(high | 0xc0000001, |_| Some(true)), Owner::Stolen);
        assert_eq!(
            host.owner(high | 0x80000001, |_| Some(false)),
            Owner::Firmware
        );
        assert_eq!(host.owner(high | 0x80000001, |_| None), Owner::Firmware);
        assert_eq!(host.owner(high | 0x80000001, |_| Some(true)), Owner::Free);
        assert_eq!(
            host.owner(high | (32 << 30) | 1, |_| Some(false)),
            Owner::Firmware
        );
    }
    assert_eq!(host.owner(u64::MAX, |_| None), Owner::Firmware);
}

#[cfg(test)]
#[test_case]
fn handoff_rejects_pending_flips_other_planes_and_cursors() {
    let probe = |offset, value| {
        check_planes(0, |reg| {
            Some(if reg == PIPE_A + offset {
                value
            } else if reg == PIPE_A + PLANE_CTL as u64 {
                ENABLE
            } else {
                0
            })
        })
    };
    assert!(probe(0x80, 0).is_ok());
    assert!(probe(PLANE_SURF as u64, 4096).is_err());
    assert!(probe(PLANE_SURFLIVE as u64, 4096).is_err());
    assert!(probe(0x280, ENABLE).is_err());
    assert!(probe(PIPE_STEP + 0x380, ENABLE).is_err());
    assert!(probe(2 * PIPE_STEP + 0x80, 0x27).is_err());
    assert!(probe(PIPE_STEP + PLANE_CTL as u64, ENABLE).is_err());
}
