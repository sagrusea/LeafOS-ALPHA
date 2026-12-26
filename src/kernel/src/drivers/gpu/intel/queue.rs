//! The RAM image is authoritative. While a flip is pending both surfaces
//! belong to the display. Coalesce new changes without waiting for either.
pub(super) type Rect = (usize, usize, usize, usize);

#[derive(Clone, Copy, Default)]
pub(super) struct Damage {
    rects: [Rect; 32],
    len: usize,
}

impl Damage {
    pub fn rects(&self) -> &[Rect] {
        &self.rects[..self.len]
    }
    pub fn empty(&self) -> bool {
        self.len == 0
    }
    pub fn copy_pixels(&self) -> usize {
        self.rects().iter().map(|r| r.2 * r.3).sum()
    }
    pub fn push(&mut self, (x, y, w, h): Rect, full: Rect) {
        let right = x.saturating_add(w).min(full.2);
        let bottom = y.saturating_add(h).min(full.3);
        if right <= x || bottom <= y {
            return;
        }
        let mut r = (x, y, right - x, bottom - y);
        for old in self.rects() {
            if old.0 <= x && old.1 <= y && right <= old.0 + old.2 && bottom <= old.1 + old.3 {
                return;
            }
        }
        // Merge overlapping rectangles only when the bounding box doesn't
        // cost more than the two original copies.
        let mut i = 0;
        while i < self.len {
            let b = self.rects[i];
            let l = b.0.min(r.0);
            let t = b.1.min(r.1);
            let width = (b.0 + b.2).max(r.0 + r.2) - l;
            let height = (b.1 + b.3).max(r.1 + r.3) - t;
            if width * height <= r.2 * r.3 + b.2 * b.3 {
                r = (l, t, width, height);
                self.len -= 1;
                self.rects[i] = self.rects[self.len];
            } else {
                i += 1;
            }
        }
        if self.len == self.rects.len() || r == full {
            self.len = 0;
            r = full;
        }
        self.rects[self.len] = r;
        self.len += 1;
    }
}

pub(super) struct Pending {
    pub slot: usize,
    pub tick: u64,
    pub tsc: u64,
    pub vblank: u32,
}

pub(super) struct Queue {
    pub full: Rect,
    pub live: usize,
    pub pending: Option<Pending>,
    // The inactive surface is exactly one submitted update behind.
    pub repair: Damage,
    pub changes: Damage,
    pub scroll: Option<usize>,
}

impl Queue {
    pub fn new(width: usize, height: usize) -> Self {
        let full = (0, 0, width, height);
        let mut repair = Damage::default();
        repair.push(full, full);
        Self {
            full,
            live: 0,
            pending: None,
            repair,
            changes: Damage::default(),
            scroll: None,
        }
    }

    pub fn record(&mut self, rects: &[Rect]) {
        for &r in rects {
            self.changes.push(r, self.full);
        }
    }

    pub fn copy_damage(&self) -> Damage {
        let mut union = self.changes;
        for &r in self.repair.rects() {
            union.push(r, self.full);
        }
        union
    }

    pub fn arm(&mut self, tick: u64, tsc: u64, vblank: u32) {
        debug_assert!(self.pending.is_none());
        self.pending = Some(Pending {
            slot: 1 - self.live,
            tick,
            tsc,
            vblank,
        });
        self.repair = core::mem::take(&mut self.changes);
        self.scroll = None;
    }
}

#[cfg(test)]
#[test_case]
fn bounded_damage_clips_and_merges_without_copying_the_whole_screen() {
    let mut q = Queue::new(1920, 1080);
    q.record(&[
        (5, 5, 10, 10),
        (10, 5, 10, 10),
        (1900, 1079, usize::MAX, usize::MAX),
        (2000, 0, 1, 1),
    ]);
    assert_eq!(q.changes.rects(), &[(5, 5, 15, 10), (1900, 1079, 20, 1)]);
    assert_eq!(q.copy_damage().rects(), &[q.full]);
}

#[cfg(test)]
#[test_case]
fn drag_repair_counts_only_extra_pixels_in_the_merged_copy() {
    let mut q = Queue::new(1920, 1080);
    q.record(&[(100, 100, 1000, 700)]);
    q.arm(1, 0, 0);
    q.record(&[(112, 100, 1000, 700)]);
    let merged = q.copy_damage();
    assert_eq!(merged.rects(), &[(100, 100, 1012, 700)]);
    assert_eq!(merged.copy_pixels() - q.changes.copy_pixels(), 12 * 700);
}
