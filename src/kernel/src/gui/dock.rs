//! Retained dock and hover label, composited above application windows.
use super::{
    fonts::{FontId, draw_text_ttf, measure_text_ttf},
    window_manager::{DockAppSummary, GuiState},
    *,
};

const NAMES: [&str; DOCK_APPS] = ["Terminal", "Text Editor", "Info", "Calculator", "Files", "Settings"];
const TIP: usize = 36;

pub(super) struct DockLayer {
    pub(super) bounds: Rect,
    pub(super) surface: Surface,
    apps: [DockAppSummary; DOCK_APPS],
    hover: Option<usize>,
}

pub(super) fn update(compositor: &mut Compositor, gui: &GuiState) {
    let (w, h) = (compositor.output().width(), compositor.output().height());
    let (x, y, width, height) = bottom_dock_bounds(w, h);
    let bounds = Rect::new(x, y.saturating_sub(TIP), width, height + y.min(TIP));
    let hover = if gui.switcher.is_none() && !gui.launcher_open {
        events::dock_action_at(gui.cursor.0, gui.cursor.1, w, h).map(events::dock_index_for_action)
    } else {
        None
    };
    let apps = core::array::from_fn(|i| window_manager::dock_app_summary(gui, i));
    if let Some(old) = &compositor.dock {
        if old.bounds == bounds && old.apps == apps && old.hover == hover {
            return;
        }
        compositor.mark_damage(old.bounds);
    }
    let surface = match compositor.dock.take() {
        Some(old) if old.bounds == bounds => old.surface,
        _ => {
            let Some(s) = Surface::new(width, bounds.height) else {
                return;
            };
            s
        }
    };
    let mut dock = DockLayer {
        bounds,
        surface,
        apps,
        hover,
    };
    dock.draw(y - bounds.y);
    compositor.dock = Some(dock);
    compositor.mark_damage(bounds);
}

fn centered(s: &mut Surface, rect: Rect, size: u16, text: &str, color: (u8, u8, u8)) {
    let (w, h) = measure_text_ttf(FontId::SemiBold, size, text);
    draw_text_ttf(
        s,
        rect.x + rect.width.saturating_sub(w) / 2,
        rect.y + rect.height.saturating_sub(h) / 2,
        FontId::SemiBold,
        size,
        color,
        text,
    );
}

impl DockLayer {
    fn draw(&mut self, top: usize) {
        let s = &mut self.surface;
        s.clear_transparent();
        let (w, h) = (s.width(), s.height() - top);
        s.rounded(Rect::new(0, top, w, h), h / 2, CONTROL_EDGE);
        s.rounded(
            Rect::new(1, top + 1, w.saturating_sub(2), h.saturating_sub(2)),
            h.saturating_sub(2) / 2,
            DOCK,
        );
        for (i, app) in self.apps.iter().enumerate() {
            let (left, _, width, _) = dock_button_bounds(i, (0, top, w, h));
            let cx = left + width / 2;
            let cy = top + h / 2;
            let hovered = self.hover == Some(i);
            let digit = [b'0' + app.open_count.min(9) as u8];
            let count = core::str::from_utf8(&digit).unwrap_or("");
            if hovered && top >= TIP {
                let tw = (measure_text_ttf(FontId::SemiBold, 13, NAMES[i]).0 + 48).min(w);
                let tx = cx.saturating_sub(tw / 2).min(w - tw);
                s.rounded(Rect::new(tx, 0, tw, 28), 14, DOCK);
                centered(
                    s,
                    Rect::new(tx + 6, 0, tw.saturating_sub(32), 28),
                    13,
                    NAMES[i],
                    TEXT,
                );
                centered(
                    s,
                    Rect::new(tx + tw.saturating_sub(27), 0, 20, 28),
                    13,
                    count,
                    ACCENT,
                );
            }
            if hovered || app.has_focused {
                s.rounded(
                    Rect::new(cx.saturating_sub(24), cy.saturating_sub(23), 48, 46),
                    15,
                    if hovered {
                        CONTROL_EDGE
                    } else {
                        WINDOW_HEADER_FOCUSED
                    },
                );
            }
            icon(s, i, cx.saturating_sub(18), cy.saturating_sub(19));
            if app.open_count > 0 {
                let badge = Rect::new(cx + 7, cy.saturating_sub(23), 17, 17);
                s.rounded(badge, 8, if app.has_visible { ACCENT } else { MUTED });
                centered(s, badge, 12, count, BADGE_TEXT);
            }
            if app.has_focused {
                s.rounded(Rect::new(cx.saturating_sub(7), cy + 19, 14, 3), 2, ACCENT);
            }
        }
    }
}

#[cfg(test)]
#[test_case]
fn hover_repaints_and_clears_the_label() {
    let mut compositor = Compositor::new(360, 120).unwrap();
    let mut gui = GuiState::new();
    gui.cursor = (0, 0);
    update(&mut compositor, &gui);
    let _ = compositor.take_damage();
    update(&mut compositor, &gui);
    assert!(compositor.take_damage().is_empty());

    let button = dock_button_bounds(2, bottom_dock_bounds(360, 120));
    gui.cursor = ((button.0 + 10) as i32, (button.1 + 10) as i32);
    update(&mut compositor, &gui);
    assert!(!compositor.take_damage().is_empty());
    let dock = compositor.dock.as_ref().unwrap();
    assert_eq!(dock.hover, Some(2));
    let label_pixel = (14 * dock.bounds.width + dock.bounds.width / 2) * 4 + 3;
    assert_eq!(dock.surface.pixels()[label_pixel], 255);

    gui.cursor = (0, 0);
    update(&mut compositor, &gui);
    assert_eq!(
        compositor.dock.as_ref().unwrap().surface.pixels()[label_pixel],
        0
    );
}

const CONTROL_EDGE: (u8, u8, u8) = (52, 75, 95);

// Icons use a shared 36 px artboard.
fn icon(s: &mut Surface, i: usize, x: usize, y: usize) {
    let shape = |a, b, w, h| Rect::new(x + a, y + b, w, h);
    let p = |a, b| (x + a, y + b);
    let ink = (21, 39, 58);
    match i {
        0 => {
            s.rounded(shape(0, 4, 36, 28), 7, (101, 219, 192));
            s.rounded(shape(2, 6, 32, 24), 5, ink);
            s.stroke(p(8, 13), p(14, 18), 10, TEXT);
            s.stroke(p(14, 18), p(8, 23), 10, TEXT);
            s.stroke(p(18, 23), p(26, 23), 10, ACCENT);
        }
        1 => {
            s.rounded(shape(5, 1, 26, 34), 5, (226, 239, 255));
            for row in [9, 15, 21] {
                s.stroke(p(11, row), p(24, row), 8, (83, 121, 176));
            }
            s.stroke(p(17, 30), p(31, 16), 21, ink);
            s.stroke(p(19, 28), p(31, 16), 20, (255, 183, 85));
        }
        2 => {
            s.rounded(shape(1, 1, 34, 34), 17, (91, 154, 252));
            s.rounded(shape(16, 8, 4, 4), 2, TEXT);
            s.stroke(p(18, 17), p(18, 26), 14, TEXT);
            s.stroke(p(15, 17), p(18, 17), 10, TEXT);
            s.stroke(p(15, 26), p(21, 26), 10, TEXT);
        }
        3 => {
            s.rounded(shape(4, 1, 28, 34), 7, (179, 161, 248));
            s.rounded(shape(8, 5, 20, 8), 3, ink);
            for a in [8, 16, 24] {
                for b in [17, 24] {
                    s.rounded(
                        shape(a, b, 5, 5),
                        2,
                        if a == 24 { (255, 214, 129) } else { ink },
                    );
                }
            }
        }
        5 => {
            s.rounded(shape(1, 1, 34, 34), 10, (107, 218, 198));
            for (row, knob) in [(10, 14), (18, 23), (26, 13)] {
                s.rounded(shape(7, row - 1, 22, 2), 1, ink);
                s.rounded(shape(knob - 4, row - 4, 8, 8), 4, ink);
                s.rounded(shape(knob - 2, row - 2, 4, 4), 2, TEXT);
            }
        }
        _ => {
            s.rounded(shape(1, 5, 16, 12), 4, (222, 144, 63));
            s.rounded(shape(1, 9, 34, 22), 5, (222, 144, 63));
            s.rounded(shape(4, 12, 28, 12), 3, TEXT);
            s.rounded(shape(0, 15, 36, 17), 5, (255, 203, 104));
        }
    }
}
