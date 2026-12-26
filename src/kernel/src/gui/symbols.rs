//! Stock GUI symbols. Both sizes use the same 20-unit artboard.
use super::{Rect, Surface};

pub(super) fn supports(code: u8) -> bool {
    b"FAVMITBCZHUR".contains(&code)
}

pub(super) fn draw(
    s: &mut Surface,
    x: usize,
    y: usize,
    code: u8,
    large: bool,
    color: (u8, u8, u8),
) {
    let k: usize = if large { 3 } else { 1 };
    let shape =
        |a: usize, b: usize, w: usize, h: usize| Rect::new(x + a * k, y + b * k, w * k, h * k);
    let p = |a: usize, b: usize| (x + a * k, y + b * k);
    let ink = (19, 36, 53);
    let line = 7 * k as i32;
    match code {
        b'F' => {
            s.rounded(shape(1, 3, 9, 8), 2 * k, (226, 146, 59));
            s.rounded(shape(1, 5, 18, 12), 2 * k, (226, 146, 59));
            s.rounded(shape(3, 6, 14, 5), k, (255, 239, 200));
            s.rounded(shape(1, 8, 18, 10), 2 * k, color);
        }
        b'V' => {
            s.rounded(shape(1, 3, 18, 14), 3 * k, color);
            for i in 0..7 * k {
                let half = (7 * k - i) * 4 / 7;
                s.fill_rect(
                    Rect::new(x + 7 * k + i, y + 10 * k - half, 1, half * 2),
                    ink,
                );
            }
        }
        b'M' => {
            s.rounded(shape(1, 1, 18, 18), 6 * k, color);
            s.stroke(p(8, 13), p(8, 7), line, ink);
            s.stroke(p(8, 7), p(14, 5), line, ink);
            s.stroke(p(14, 5), p(14, 11), line, ink);
            s.rounded(shape(4, 11, 5, 4), 2 * k, ink);
            s.rounded(shape(10, 9, 5, 4), 2 * k, ink);
        }
        b'I' => {
            s.rounded(shape(1, 2, 18, 16), 3 * k, color);
            s.rounded(shape(4, 5, 4, 4), 2 * k, ink);
            for (a, b) in [
                ((4, 14), (7, 11)),
                ((7, 11), (9, 13)),
                ((9, 13), (13, 8)),
                ((13, 8), (16, 13)),
            ] {
                s.stroke(p(a.0, a.1), p(b.0, b.1), line, ink);
            }
        }
        b'A' => {
            s.rounded(shape(1, 1, 18, 18), 5 * k, color);
            for a in [5, 11] {
                for b in [5, 11] {
                    s.rounded(shape(a, b, 4, 4), k, ink);
                }
            }
        }
        b'T' | b'B' | b'C' | b'Z' => {
            s.rounded(shape(3, 1, 14, 18), 2 * k, color);
            match code {
                b'C' => {
                    for (left, tip) in [(8, 5), (12, 15)] {
                        s.stroke(p(left, 7), p(tip, 10), line, ink);
                        s.stroke(p(left, 13), p(tip, 10), line, ink);
                    }
                }
                b'Z' => {
                    for i in 0..5 {
                        s.fill_rect(shape(8 + 2 * (i % 2), 1 + i * 2, 2, 2), ink);
                    }
                    s.rounded(shape(8, 12, 4, 4), k, ink);
                }
                b'B' => {
                    for a in [6, 10] {
                        s.rounded(shape(a, 8, 3, 4), k, ink);
                    }
                }
                _ => {
                    for b in [6, 10, 14] {
                        s.rounded(shape(6, b, if b == 14 { 5 } else { 8 }, 1), 0, ink);
                    }
                }
            }
        }
        b'H' => {
            s.stroke(p(2, 10), p(10, 3), line, color);
            s.stroke(p(10, 3), p(18, 10), line, color);
            s.rounded(shape(4, 9, 12, 9), 2 * k, color);
        }
        b'U' => {
            s.stroke(p(10, 3), p(10, 17), line, color);
            for a in [4, 16] {
                s.stroke(p(a, 9), p(10, 3), line, color);
            }
        }
        b'R' => {
            let points = [
                (16, 8),
                (14, 5),
                (10, 3),
                (6, 4),
                (3, 8),
                (3, 12),
                (6, 16),
                (10, 17),
                (14, 15),
                (16, 12),
            ];
            for &[(a, b), (c, d)] in points.array_windows() {
                s.stroke(p(a, b), p(c, d), line, color);
            }
            s.stroke(p(16, 8), p(16, 3), line, color);
            s.stroke(p(16, 8), p(11, 8), line, color);
        }
        _ => {}
    }
}
