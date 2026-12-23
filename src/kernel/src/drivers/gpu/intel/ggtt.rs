//! Kaby Lake global graphics page table. The namespace is GPU virtual pages.
//! Physical pages are translated one at a time and may be discontiguous.
pub(super) mod engines;
mod handoff;
mod space;

use super::{IGD, cursor, pci};
use crate::{framebuffer::FramebufferBuffer, mm};
use alloc::vec::Vec;
use space::{Owner, Range, Space};
use x86_64::VirtAddr;

const PAGE: usize = 4096;
const GTT_OFFSET: u64 = 8 << 20;
const GFX_FLSH_CNTL: u64 = 0x101008;
const PRESENT: u64 = 1;
const ENTRIES: usize = PAGE / 8;
// Gen9 linear primary planes use 256 KiB base alignment (i915
// skl_plane_min_alignment). The table itself is mapped in 4 KiB pages.
const ALIGN: usize = (256 << 10) / PAGE;

#[repr(C, align(4096))]
struct Page([u8; PAGE]);

fn pte(physical: u64) -> Option<u64> {
    (physical != 0 && physical < 1 << 39 && physical & 4095 == 0).then_some(physical | PRESENT)
}

fn invalidate(flush: *mut u32) {
    // All GGTT stores must reach the device before invalidating translations.
    unsafe {
        core::arch::x86_64::_mm_sfence();
        flush.write_volatile(1);
        flush.read_volatile();
    }
}

pub(super) type Surface = (u32, FramebufferBuffer);

pub(super) struct Buffers {
    pub frames: Option<[Surface; 2]>,
    pub pointer: Option<Surface>,
    pub engine: Option<[Surface; 3]>,
    pub arena: Arena,
}

pub(super) struct Arena {
    space: Space,
    bindings: Vec<Binding>,
    flush: usize,
    committed: bool,
}

// A pending flip or engine command can outlive a timeout. Never give a
// device-reachable page back to the heap without verified unbinding.
impl Drop for Arena {
    fn drop(&mut self) {
        if self.committed {
            for b in &mut self.bindings {
                core::mem::take(&mut b.pages).leak();
            }
        }
    }
}

struct Binding {
    range: Range,
    entries: Vec<Entry>,
    pages: Vec<Page>,
}

struct Entry {
    slot: usize,
    previous: u64,
    value: u64,
}
impl Entry {
    fn read(&self) -> u64 {
        unsafe { (self.slot as *const u64).read_volatile() }
    }
    fn write(&self, v: u64) {
        unsafe { (self.slot as *mut u64).write_volatile(v) }
    }
}

fn table_page(regs: u64, block: usize) -> Option<*mut u64> {
    let physical = regs.checked_add(GTT_OFFSET + (block * PAGE) as u64)?;
    Some(mm::map_mmio_page(physical).ok()?.as_mut_ptr::<u64>())
}

fn flush_register(regs: u64) -> Result<*mut u32, &'static str> {
    let flush_page = mm::map_mmio_page(
        regs.checked_add(GFX_FLSH_CNTL & !4095)
            .ok_or("invalid GGTT BAR")?,
    )
    .map_err(|_| "GGTT flush register unmapped")?;
    Ok((flush_page.as_u64() + (GFX_FLSH_CNTL & 4095)) as *mut u32)
}

fn publish(bindings: &[Binding], flush: usize, restore: bool) -> Result<(), &'static str> {
    let entries = || bindings.iter().flat_map(|b| b.entries.iter());
    let old = |e: &Entry| if restore { e.value } else { e.previous };
    let new = |e: &Entry| if restore { e.previous } else { e.value };
    if entries().any(|e| e.read() != old(e)) {
        return Err("GGTT changed during probe");
    }
    for e in entries() {
        e.write(new(e));
    }
    invalidate(flush as *mut u32);
    if entries().any(|e| e.read() != new(e)) {
        for e in entries() {
            e.write(old(e));
        }
        invalidate(flush as *mut u32);
        return Err("GGTT write verification failed");
    }
    Ok(())
}

impl Arena {
    #[cfg(test)]
    pub(super) fn simulated() -> Self {
        Self {
            space: Space::default(),
            bindings: Vec::new(),
            flush: 0,
            committed: false,
        }
    }

    fn reserve_frame(&mut self, id: u8, pages: usize) -> Result<Range, &'static str> {
        let bindings = &mut self.bindings;
        let flush = self.flush;
        let committed = self.committed;
        self.space.scanout(id, pages, |r| {
            let i = bindings
                .iter()
                .position(|b| {
                    b.range.owner_id == r.owner_id
                        && b.range.start_page == r.start_page
                        && b.range.page_count == r.page_count
                })
                .ok_or("GGTT: missing secondary binding")?;
            if committed {
                publish(&bindings[i..=i], flush, true)?;
            }
            bindings.remove(i);
            Ok(())
        })
    }

    pub(super) fn retire_scratch(&mut self) {
        self.space.retire(0);
    }

    pub(super) fn capacity(&self, bytes: usize) -> (usize, usize) {
        (self.space.largest(ALIGN), bytes.div_ceil(PAGE))
    }

    pub(super) fn dump(&self) {
        for range in &self.space.ranges {
            if matches!(
                range.owner_id,
                Owner::Free | Owner::Firmware | Owner::Stolen
            ) {
                continue;
            }
            crate::serial_println!(
                "[GPU] GGTT {:?} start_page={} page_count={} pinned={}",
                range.owner_id,
                range.start_page,
                range.page_count,
                range.pinned
            );
        }
        let count = |owner| {
            self.space
                .ranges
                .iter()
                .filter(|r| r.owner_id == owner)
                .map(|r| r.page_count)
                .sum::<usize>()
        };
        crate::serial_println!(
            "[GPU] GGTT firmware={} stolen={} free={} largest_aligned={}",
            count(Owner::Firmware),
            count(Owner::Stolen),
            count(Owner::Free),
            self.space.largest(ALIGN)
        );
    }

    fn bind_range(
        &mut self,
        regs: u64,
        r: Range,
        start: usize,
        snapshot: &[u64],
    ) -> Result<Surface, &'static str> {
        let mut pages = Vec::new();
        let mut entries = Vec::new();
        pages
            .try_reserve_exact(r.page_count)
            .map_err(|_| "GGTT backing RAM")?;
        entries
            .try_reserve_exact(r.page_count)
            .map_err(|_| "GGTT entry metadata")?;
        pages.resize_with(r.page_count, || Page([0; PAGE]));
        let mut block = usize::MAX;
        let mut table = core::ptr::null_mut::<u64>();
        for i in r.start_page..r.end() {
            if i / ENTRIES != block {
                block = i / ENTRIES;
                table = table_page(regs, block).ok_or("GGTT table mapping failed")?;
            }
            entries.push(Entry {
                slot: unsafe { table.add(i % ENTRIES) } as usize,
                previous: snapshot[i - start],
                value: 0,
            });
        }
        mm::with_manager(|m| {
            for (page, e) in pages.iter().zip(&mut entries) {
                let addr = VirtAddr::from_ptr(page.0.as_ptr());
                e.value = pte(m.translate_addr(addr)?.as_u64())?;
            }
            Some(())
        })
        .map_err(|_| "memory manager unavailable")?
        .ok_or("unreachable scanout RAM")?;
        let buffer =
            unsafe { FramebufferBuffer::new(pages.as_mut_ptr().cast(), pages.len() * PAGE) }
                .ok_or("null GGTT backing")?;
        // Retire cached zero-initialization before device/streaming writes.
        for offset in (0..buffer.size()).step_by(64) {
            unsafe {
                core::arch::x86_64::_mm_clflush((buffer.addr() + offset) as *const u8);
            }
        }
        unsafe {
            core::arch::x86_64::_mm_mfence();
        }
        self.bindings.push(Binding {
            range: r,
            entries,
            pages,
        });
        Ok(((r.start_page * PAGE) as u32, buffer))
    }
}

pub(super) fn bind(regs: u64, boot: u32, bytes: usize) -> Result<Buffers, &'static str> {
    let ggc = pci::read_config_word(IGD, 0x50);
    let ggms = (ggc >> 6) & 3;
    if ggms == 0 || ggc == u16::MAX {
        return Err("GGTT disabled or inaccessible");
    }
    if bytes == 0 || bytes > 32 << 20 {
        return Err("frame size outside supported range");
    }
    let total = ((1usize << ggms) << 20) / 8;
    let pages = bytes.div_ceil(PAGE);
    let first = boot as usize / PAGE;
    if first + pages > total {
        return Err("boot plane outside GGTT");
    }
    let mut cached = (usize::MAX, None);
    let mut read = |index: usize| {
        let block = index / ENTRIES;
        if block != cached.0 {
            cached = (block, table_page(regs, block));
        }
        Some(unsafe { cached.1?.add(index % ENTRIES).read_volatile() })
    };
    for index in [first, first + pages - 1] {
        if !matches!(read(index),Some(v) if v!=u64::MAX && v&PRESENT!=0) {
            return Err("GGTT boot translation missing");
        }
    }
    let handoff::Import {
        space,
        reservations,
        start,
        snapshot,
    } = handoff::import(regs, total, boot, pages, &mut read)?;
    let mut arena = Arena {
        space,
        bindings: Vec::new(),
        flush: flush_register(regs)? as usize,
        committed: false,
    };
    arena
        .bindings
        .try_reserve_exact(6)
        .map_err(|_| "GGTT binding metadata")?;
    // Reserve the pair transactionally. A single spare interval alone is
    // insufficient: the firmware surface remains dedicated to recovery.
    let frames = if arena.space.can_fit_pair(pages, ALIGN) {
        let a = arena.reserve_frame(0, pages)?;
        let b = arena.reserve_frame(1, pages)?;
        Some([
            arena.bind_range(regs, a, start, &snapshot)?,
            arena.bind_range(regs, b, start, &snapshot)?,
        ])
    } else {
        None
    };
    let mut extra = |owner, count, align| {
        let r = arena.space.allocate(owner, count, align)?;
        match arena.bind_range(regs, r, start, &snapshot) {
            Ok(surface) => Some(surface),
            Err(_) => {
                arena.space.cancel_unpublished(r);
                None
            }
        }
    };
    let pointer = extra(Owner::Cursor, cursor::BYTES / PAGE, 4);
    // BCS uses its own pinned ring, status page and a secondary object
    // for the isolated startup test. No display surface doubles as scratch.
    let engine = (|| {
        frames.as_ref()?;
        Some([
            extra(Owner::Ring, 1, 1)?,
            extra(Owner::Context, 1, 1)?,
            extra(Owner::Secondary(0), 1, 1)?,
        ])
    })();
    if engine.is_none() {
        while arena.bindings.last().is_some_and(|b| {
            matches!(
                b.range.owner_id,
                Owner::Ring | Owner::Context | Owner::Secondary(_)
            )
        }) {
            let b = arena.bindings.pop().unwrap();
            arena.space.cancel_unpublished(b.range);
        }
    }
    engines::with_idle_gt(regs, |current| {
        if current != reservations {
            return Err("GGTT: ring or status page changed");
        }
        handoff::check_display(regs, boot)?;
        // On a device/readback failure keep the pages quarantined even
        // if the subsequent rollback itself cannot be verified.
        arena.committed = true;
        publish(&arena.bindings, arena.flush, false)
    })?;
    arena.dump();
    Ok(Buffers {
        frames,
        pointer,
        engine,
        arena,
    })
}

#[cfg(test)]
#[test_case]
fn scatter_pages_preflight_and_restore() {
    let mut slots = [0x9001u64, 0x4000];
    let mut flush = 0u32;
    let entries = (0..2)
        .map(|i| Entry {
            slot: core::ptr::addr_of_mut!(slots[i]) as usize,
            previous: slots[i],
            value: [0x5001, 0x11001][i],
        })
        .collect();
    let mut arena = Arena {
        space: Space::default(),
        bindings: Vec::new(),
        flush: core::ptr::addr_of_mut!(flush) as usize,
        committed: false,
    };
    arena.space.append(2, Owner::Free).unwrap();
    let range = arena.space.allocate(Owner::Secondary(0), 2, 1).unwrap();
    arena.bindings.push(Binding {
        range,
        entries,
        pages: Vec::new(),
    });
    slots[1] = 0x9000;
    assert!(publish(&arena.bindings, arena.flush, false).is_err());
    assert_eq!(slots, [0x9001, 0x9000]);
    assert_eq!(flush, 0);
    slots[1] = 0x4000;
    publish(&arena.bindings, arena.flush, false).unwrap();
    assert_eq!(slots, [0x5001, 0x11001]);
    assert_eq!(flush, 1);
    arena.committed = true;
    arena.retire_scratch();
    assert!(arena.reserve_frame(0, 2).is_ok());
    assert_eq!(slots, [0x9001, 0x4000]);
}

#[cfg(test)]
#[test_case]
fn ggtt_entries_require_aligned_reachable_pages() {
    assert_eq!(pte(0x1_0000_1000), Some(0x1_0000_1001));
    for v in [0, 0x1234, 1 << 39] {
        assert_eq!(pte(v), None);
    }
}
