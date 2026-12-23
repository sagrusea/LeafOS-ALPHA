//! Ordered disjoint intervals in GPU virtual pages. The firmware import
//! and all later allocations use the same address space.
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Owner {
    Free,
    Firmware,
    FirmwareRing(u8),
    FirmwareStatus(u8),
    Stolen,
    Boot,
    Scanout(u8),
    Cursor,
    Ring,
    Context,
    Secondary(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    pub start_page: usize,
    pub page_count: usize,
    pub owner_id: Owner,
    pub pinned: bool,
}

impl Range {
    pub fn end(self) -> usize {
        self.start_page + self.page_count
    }
}

#[derive(Default)]
pub(super) struct Space {
    pub ranges: Vec<Range>,
}

impl Space {
    pub fn append(&mut self, count: usize, owner: Owner) -> Result<(), &'static str> {
        if count == 0 {
            return Ok(());
        }
        let start = self.ranges.last().map_or(0, |r| r.end());
        start.checked_add(count).ok_or("GGTT range overflow")?;
        if let Some(last) = self.ranges.last_mut()
            && last.owner_id == owner
        {
            last.page_count += count;
            return Ok(());
        }
        self.ranges
            .try_reserve(1)
            .map_err(|_| "GGTT interval metadata")?;
        self.ranges.push(Range {
            start_page: start,
            page_count: count,
            owner_id: owner,
            pinned: owner != Owner::Free,
        });
        Ok(())
    }

    pub fn largest(&self, align: usize) -> usize {
        self.ranges
            .iter()
            .filter(|r| r.owner_id == Owner::Free)
            .map(|r| r.end().saturating_sub(r.start_page.next_multiple_of(align)))
            .max()
            .unwrap_or(0)
    }

    pub fn can_fit_pair(&self, pages: usize, align: usize) -> bool {
        let mut one = false;
        for r in self.ranges.iter().filter(|r| r.owner_id == Owner::Free) {
            let start = r.start_page.next_multiple_of(align);
            if start + pages <= r.end() {
                if one || (start + pages).next_multiple_of(align) + pages <= r.end() {
                    return true;
                }
                one = true;
            }
        }
        false
    }

    pub fn allocate(&mut self, owner: Owner, pages: usize, align: usize) -> Option<Range> {
        if pages == 0
            || !align.is_power_of_two()
            || !matches!(
                owner,
                Owner::Scanout(_)
                    | Owner::Cursor
                    | Owner::Ring
                    | Owner::Context
                    | Owner::Secondary(_)
            )
            || self.ranges.iter().any(|r| r.owner_id == owner)
        {
            return None;
        }
        let (index, start) = self.ranges.iter().enumerate().find_map(|(i, r)| {
            if r.owner_id != Owner::Free {
                return None;
            }
            let start = r.start_page.checked_next_multiple_of(align)?;
            (start.checked_add(pages)? <= r.end()).then_some((i, start))
        })?;
        let original = self.ranges[index];
        self.ranges.try_reserve(2).ok()?;
        let range = Range {
            start_page: start,
            page_count: pages,
            owner_id: owner,
            pinned: true,
        };
        self.ranges[index] = range;
        if range.end() < original.end() {
            self.ranges.insert(
                index + 1,
                Range {
                    start_page: range.end(),
                    page_count: original.end() - range.end(),
                    ..original
                },
            );
        }
        if start > original.start_page {
            self.ranges.insert(
                index,
                Range {
                    page_count: start - original.start_page,
                    ..original
                },
            );
        }
        Some(range)
    }

    // Only the owner of a retired secondary object can drop its pin.
    pub fn retire(&mut self, id: u32) {
        if let Some(range) = self
            .ranges
            .iter_mut()
            .find(|r| r.owner_id == Owner::Secondary(id))
        {
            range.pinned = false;
        }
    }

    // Cancel metadata for a reservation that never reached the page table.
    // Live objects must go through scanout's unbind callback first.
    pub fn cancel_unpublished(&mut self, range: Range) {
        let i = self
            .ranges
            .iter()
            .position(|r| *r == range)
            .expect("reserved interval");
        self.free_index(i);
    }

    fn free_index(&mut self, i: usize) {
        self.ranges[i].owner_id = Owner::Free;
        self.ranges[i].pinned = false;
        if self
            .ranges
            .get(i + 1)
            .is_some_and(|r| r.owner_id == Owner::Free)
        {
            let next = self.ranges.remove(i + 1);
            self.ranges[i].page_count += next.page_count;
        }
        if i > 0 && self.ranges[i - 1].owner_id == Owner::Free {
            let free = self.ranges.remove(i);
            self.ranges[i - 1].page_count += free.page_count;
        }
    }

    pub fn scanout(
        &mut self,
        id: u8,
        pages: usize,
        mut unbind: impl FnMut(Range) -> Result<(), &'static str>,
    ) -> Result<Range, &'static str> {
        const MAX_EVICTIONS: usize = 2;
        if pages == 0 || self.ranges.iter().any(|r| r.owner_id == Owner::Scanout(id)) {
            return Err("GGTT: invalid or duplicate scanout");
        }
        for attempt in 0..=MAX_EVICTIONS {
            if let Some(range) = self.allocate(Owner::Scanout(id), pages, super::ALIGN) {
                return Ok(range);
            }
            if attempt == MAX_EVICTIONS {
                break;
            }
            let Some(i) = self
                .ranges
                .iter()
                .position(|r| !r.pinned && matches!(r.owner_id, Owner::Secondary(_)))
            else {
                break;
            };
            // Do not publish a hole until the old PTEs and TLB are retired.
            unbind(self.ranges[i])?;
            self.free_index(i);
        }
        Err("GGTT: no aligned RGBX interval")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test_case]
    fn disjoint_laptop_frames_do_not_need_a_triple_buffer_gap() {
        let mut s = Space::default();
        for owner in [Owner::Boot, Owner::Stolen] {
            s.append(64, owner).unwrap();
            s.append(2048, Owner::Free).unwrap();
        }
        let a = s.scanout(0, 2025, |_| unreachable!()).unwrap();
        let b = s.scanout(1, 2025, |_| unreachable!()).unwrap();
        assert_eq!((a.start_page, b.start_page), (64, 2176));
        assert!(a.pinned && b.pinned && a.end() < b.start_page);
        assert!(s.scanout(2, 2025, |_| unreachable!()).is_err());
    }
    #[test_case]
    fn eviction_is_bounded_and_only_coalesces_after_unbind() {
        let mut s = Space::default();
        s.append(512, Owner::Free).unwrap();
        s.allocate(Owner::Ring, 65, 1).unwrap();
        s.allocate(Owner::Secondary(9), 64, 128).unwrap();
        assert!(s.scanout(0, 384, |_| unreachable!()).is_err());
        s.retire(9);
        let before = s.ranges.clone();
        assert!(s.scanout(0, 384, |_| Err("busy")).is_err());
        assert_eq!(s.ranges, before);
        let r = s
            .scanout(0, 384, |r| {
                assert_eq!(r.owner_id, Owner::Secondary(9));
                Ok(())
            })
            .unwrap();
        assert_eq!(r.start_page, 128);
        assert_eq!(s.ranges[1].page_count, 63);
        let mut s = Space::default();
        s.append(192, Owner::Free).unwrap();
        for i in 0..3 {
            s.allocate(Owner::Secondary(i), 64, 1).unwrap();
            s.retire(i);
        }
        let mut calls = 0;
        assert!(
            s.scanout(1, 192, |_| {
                calls += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(calls, 2);
        assert_eq!(s.ranges[0].page_count, 128);
    }
}
