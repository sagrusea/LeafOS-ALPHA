//! Small antialiased primitives for the desktop chrome.
use super::{Rect, Surface};
type Color = (u8, u8, u8);

// Four samples along each axis, in eighths of a pixel.
fn coverage(inside: impl Fn(i32, i32) -> bool) -> u8 {
    let mut hits = 0;
    for y in [1, 3, 5, 7] {
        for x in [1, 3, 5, 7] {
            hits += inside(x, y) as u16;
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

fn corner(x: usize, y: usize, r: usize) -> u8 {
    let dx = ((r - x) * 8) as i32;
    let dy = ((r - y) * 8) as i32;
    coverage(|a, b| (dx - a).pow(2) + (dy - b).pow(2) <= (r as i32 * 8).pow(2))
}

impl Surface {
    pub(super) fn rounded(&mut self, rect: Rect, radius: usize, color: Color) {
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = rect;
        let r = radius.min(w / 2).min(h / 2);
        self.fill_rect(Rect::new(x, y + r, w, h - 2 * r), color);
        for j in 0..r {
            for row in [y + j, y + h - 1 - j] {
                self.fill_rect(Rect::new(x + r, row, w - 2 * r, 1), color);
                for i in 0..r {
                    let alpha = corner(i, j, r);
                    if alpha > 0 {
                        for col in [x + i, x + w - 1 - i] {
                            self.blend_pixel(col, row, color, alpha);
                        }
                    }
                }
            }
        }
    }

    // Replacing coverage keeps repeated partial window repaints idempotent.
    pub(super) fn round_frame(&mut self, radius: usize, border: Color) {
        let (w, h) = (self.width(), self.height());
        let r = radius.min(w / 2).min(h / 2);
        for j in 0..r {
            for i in 0..r {
                let alpha = corner(i, j, r);
                let inner = if i == 0 || j == 0 {
                    0
                } else {
                    corner(i - 1, j - 1, r - 1)
                };
                for y in [j, h - 1 - j] {
                    for x in [i, w - 1 - i] {
                        let p = (y * w + x) * 4;
                        if inner < 255 {
                            self.pixels_mut()[p..p + 3]
                                .copy_from_slice(&[border.0, border.1, border.2]);
                        }
                        self.pixels_mut()[p + 3] = alpha;
                    }
                }
            }
        }
    }

    /// Round-capped segment. Thickness is specified in quarter pixels.
    pub(super) fn stroke(
        &mut self,
        (x, y): (usize, usize),
        (u, v): (usize, usize),
        thickness: i32,
        color: Color,
    ) {
        let dx = (u as i32 - x as i32) * 8;
        let dy = (v as i32 - y as i32) * 8;
        let len2 = dx * dx + dy * dy;
        let radius = thickness;
        let pad = (radius as usize).div_ceil(8);
        for j in y.min(v).saturating_sub(pad)..y.max(v) + pad {
            for i in x.min(u).saturating_sub(pad)..x.max(u) + pad {
                let alpha = coverage(|a, b| {
                    let px = (i as i32 - x as i32) * 8 + a;
                    let py = (j as i32 - y as i32) * 8 + b;
                    let dot = px * dx + py * dy;
                    if dot <= 0 {
                        px * px + py * py <= radius * radius
                    } else if dot >= len2 {
                        (px - dx).pow(2) + (py - dy).pow(2) <= radius * radius
                    } else {
                        i64::from(px * dy - py * dx).pow(2) <= i64::from(radius * radius * len2)
                    }
                });
                if alpha != 0 {
                    self.blend_pixel(i, j, color, alpha);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test_case]
    fn frame_has_transparent_and_partial_edges() {
        let mut s = Surface::new(24, 16).unwrap();
        s.fill_rect(Rect::new(0, 0, 24, 16), (50, 60, 70));
        s.round_frame(7, (20, 30, 40));
        assert_eq!(s.pixels()[3], 0);
        assert!(s.pixels().chunks_exact(4).any(|p| (1..255).contains(&p[3])));
        assert_eq!(s.pixels()[12 * 4 + 3], 255);
    }
}
