use super::{
    Rect, STATUS_BAR_HEIGHT, TOP_BAR_CLOCK_WIDTH, battery, indicator_width, top_bar_clock_rect,
};
use crate::devices::audio;

pub(super) const BUTTON_WIDTH: usize = 32;
pub(super) const TRACK_LEFT: usize = 44;
pub(super) const TRACK_WIDTH: usize = 150;

pub(super) fn lock_pill(width: usize, status: u64) -> Rect {
    let w = indicator_width(true, status);
    Rect::new(width.saturating_sub(w + 16), 16, w, STATUS_BAR_HEIGHT)
}

fn button(width: usize, locked: bool, cpu: bool) -> Rect {
    let (x, y) = if locked {
        let pill = lock_pill(width, battery::status());
        (pill.x + 6, pill.y)
    } else {
        (top_bar_clock_rect(width, cpu).0 + TOP_BAR_CLOCK_WIDTH, 0)
    };
    Rect::new(x, y, BUTTON_WIDTH, STATUS_BAR_HEIGHT)
}

fn panel(width: usize, button: Rect) -> Rect {
    let w = 252;
    let right = (button.right() + 24).min(width.saturating_sub(8));
    Rect::new(right.saturating_sub(w), button.bottom() + 6, w, 48)
}

fn percent(rect: Rect, x: i32) -> u8 {
    let offset = (x.max(0) as usize)
        .saturating_sub(rect.x + TRACK_LEFT)
        .min(TRACK_WIDTH);
    ((offset * 100 + TRACK_WIDTH / 2) / TRACK_WIDTH) as u8
}

pub(super) struct Menu {
    open: bool,
    dragging: bool,
    dirty: bool,
}

impl Menu {
    pub(super) const CLOSED: Self = Self {
        open: false,
        dragging: false,
        dirty: false,
    };

    pub(super) fn dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn bounds(&self, width: usize, locked: bool, cpu: bool) -> Option<Rect> {
        self.open.then(|| panel(width, button(width, locked, cpu)))
    }

    pub(super) fn mark_damage(
        &mut self,
        compositor: &mut super::Compositor,
        width: usize,
        locked: bool,
        cpu: bool,
    ) {
        if core::mem::take(&mut self.dirty) {
            let icon = button(width, locked, cpu);
            compositor.mark_damage(icon);
            compositor.mark_damage(panel(width, icon));
        }
    }

    // Keep ownership through release even when the pointer leaves the track.
    pub(super) fn pointer(
        &mut self,
        width: usize,
        locked: bool,
        cpu: bool,
        (x, y): (i32, i32),
        pressed: bool,
        down: bool,
    ) -> bool {
        if !self.open && !pressed {
            return false;
        }
        let hit = |r: Rect| {
            (r.x as i32..r.right() as i32).contains(&x)
                && (r.y as i32..r.bottom() as i32).contains(&y)
        };
        let icon = button(width, locked, cpu);
        let menu = panel(width, icon);
        if pressed && hit(icon) {
            self.open = !self.open;
            self.dirty = true;
            return true;
        }
        if !self.open {
            return false;
        }
        if pressed && !hit(menu) {
            self.open = false;
            self.dirty = true;
            return false;
        }
        if pressed {
            self.dragging = hit(Rect::new(
                menu.x + TRACK_LEFT - 10,
                menu.y + 6,
                TRACK_WIDTH + 20,
                36,
            ));
        }
        if self.dragging {
            audio::set_volume(percent(menu, x));
            self.dragging = down;
            self.dirty = true;
            return true;
        }
        hit(menu)
    }
}

#[cfg(test)]
#[test_case]
fn slider_round_trips_and_clamps() {
    let menu = panel(800, button(800, true, false));
    for level in 0..=100 {
        let x = menu.x + TRACK_LEFT + (level * TRACK_WIDTH + 50) / 100;
        assert_eq!(percent(menu, x as i32), level as u8);
    }
    assert_eq!(percent(menu, -1), 0);
    assert_eq!(percent(menu, 900), 100);
}

#[cfg(test)]
#[test_case]
fn drag_is_captured_until_release_on_both_panels() {
    let saved = audio::volume();
    for locked in [false, true] {
        let mut menu = Menu::CLOSED;
        let icon = button(800, locked, false);
        let click = (icon.x as i32 + 16, icon.y as i32 + 16);
        assert!(menu.pointer(800, locked, false, click, true, true));
        menu.pointer(800, locked, false, click, false, false);
        let rect = menu.bounds(800, locked, false).unwrap();
        let mid = (
            (rect.x + TRACK_LEFT + TRACK_WIDTH / 2) as i32,
            rect.y as i32 + 24,
        );
        assert!(menu.pointer(800, locked, false, mid, true, true));
        assert_eq!(audio::volume(), 50);
        assert!(menu.pointer(800, locked, false, (0, 300), false, true));
        assert_eq!(audio::volume(), 0);
        assert!(menu.pointer(800, locked, false, (799, 300), false, false));
        assert_eq!(audio::volume(), 100);
        assert!(!menu.pointer(800, locked, false, (0, 300), true, true));
        assert!(menu.bounds(800, locked, false).is_none());
    }
    audio::set_volume(saved);
}
