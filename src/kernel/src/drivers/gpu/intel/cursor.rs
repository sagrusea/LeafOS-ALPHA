//! Gen9 fixed-size ARGB cursor plane. See Linux i915/display/intel_cursor.c
//! and intel_cursor_regs.h. The primary plane and cursor have separate bases.
use super::{ENABLE, Pipe, ggtt::Surface};

const CONTROL: usize = 0x80;
const BASE: usize = 0x84;
const POS: usize = 0x88;
const LIVE: usize = 0xac;
const WM0: usize = 0x140;
const CUR_BUF_CFG: usize = 0x17c;
const PRIMARY_WM0: usize = 0x240;
const PRIMARY_BUF_CFG: usize = 0x27c;
const ARGB64: u32 = 0x27;
const SIDE: usize = 64;
pub(super) const BYTES: usize = SIDE * SIDE * 4;

pub(super) struct Cursor {
    image: Surface,
    control: u32,
    ready: bool,
    position: Option<u32>,
    armed: Option<u64>,
}

fn buffer_range(reg: u32) -> Option<(u32, u32)> {
    let start = reg & 0xfff;
    let end = (reg >> 16) & 0xfff;
    // End is inclusive. Kaby Lake reserves four blocks for the bypass path.
    (start < end && end < 896 - 4).then_some((start, end))
}

impl Cursor {
    pub(super) fn probe(
        pipe: Pipe,
        primary: u32,
        allocate: impl FnOnce() -> Option<Surface>,
    ) -> Option<Self> {
        if pipe.read(CONTROL) != 0 {
            return None;
        }
        // Never shrink or move firmware display data buffer allocations.
        let (start, end) = buffer_range(pipe.read(CUR_BUF_CFG))?;
        let (p0, p1) = buffer_range(pipe.read(PRIMARY_BUF_CFG))?;
        if end - start + 1 < 32 || (start <= p1 && p0 <= end) {
            return None;
        }
        // A disabled cursor may have no programmed watermarks. Reuse the
        // linear 32-bpp primary's WM0 block budget at the same pixel rate.
        // Leave deeper power states disabled in this case.
        let wm = pipe.read(WM0);
        let blocks = if wm == 0 {
            if (1..8).any(|level| pipe.read(WM0 + 4 * level) != 0) {
                return None;
            }
            pipe.read(PRIMARY_WM0)
        } else {
            wm
        };
        if blocks & ENABLE == 0 || !(1..=end - start).contains(&(blocks & 0xfff)) {
            return None;
        }
        // A standalone cursor must not pin pages or modify the GGTT on a
        // pipe without enough reserved display buffer space.
        let image = allocate()?;
        if image.0 & 4095 != 0 || image.1.size() < BYTES || image.1.addr() & 3 != 0 {
            return None;
        }
        if wm == 0 {
            pipe.write(WM0, ENABLE | (blocks & 0xfff));
        }

        // Match the primary pipe's gamma and color-space conversion settings.
        let mut control = ARGB64;
        if primary & (1 << 30) != 0 {
            control |= 1 << 26;
        }
        if primary & (1 << 23) != 0 {
            control |= 1 << 24;
        }
        Some(Self {
            image,
            control,
            ready: false,
            position: None,
            armed: None,
        })
    }

    pub(super) fn upload(&mut self, width: usize, rows: &[u16], (r, g, b): (u8, u8, u8)) -> bool {
        if self.ready || !(1..=16).contains(&width) || rows.is_empty() || rows.len() > SIDE {
            return false;
        }
        // This dedicated, pinned GGTT allocation is initialized once before
        // enabling the plane. Zero alpha leaves desktop pixels untouched.
        let base = self.image.1.addr() as *mut u32;
        let color = u32::from_le_bytes([b, g, r, 255]);
        unsafe {
            base.write_bytes(0, SIDE * SIDE);
            for (y, mask) in rows.iter().enumerate() {
                for x in 0..width {
                    if mask & (1 << (width - 1 - x)) != 0 {
                        base.add(y * SIDE + x).write(color);
                    }
                }
            }
            for line in (0..BYTES).step_by(64) {
                core::arch::x86_64::_mm_clflush(base.cast::<u8>().add(line));
            }
            core::arch::x86_64::_mm_sfence();
        }
        self.ready = true;
        true
    }

    pub(super) fn update(&mut self, pipe: Pipe, x: i32, y: i32, now: u64) -> bool {
        if !self.ready {
            return false;
        }
        if !(0..=0x7fff).contains(&x) || !(0..=0x7fff).contains(&y) {
            if self.position.take().is_some() {
                disable(pipe);
            }
            self.armed = None;
            return true;
        }
        if let Some(start) = self.armed {
            if pipe.read(LIVE) & !4095 == self.image.0 {
                self.armed = None;
            } else if now.wrapping_sub(start) >= crate::timer::TICKS_PER_SECOND / 10 {
                disable(pipe);
                self.ready = false;
                crate::serial_println!("[WARN] Intel cursor did not latch, using software pointer");
                return false;
            }
        }
        let pos = (y as u32) << 16 | x as u32;
        if self.position == Some(pos) {
            return true;
        }
        if self.position.is_none() {
            pipe.write(CONTROL, self.control);
            self.armed = Some(now);
        }
        pipe.write(POS, pos);
        // CURBASE arms the new position even when the image is unchanged.
        pipe.write(BASE, self.image.0);
        pipe.read(BASE);
        self.position = Some(pos);
        true
    }
}

pub(super) fn disable(pipe: Pipe) {
    pipe.write(CONTROL, 0);
    pipe.write(POS, 0);
    pipe.write(BASE, 0);
    pipe.read(BASE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framebuffer::FramebufferBuffer;
    use alloc::vec;

    fn image(pixels: &mut [u32]) -> Surface {
        let ptr = pixels.as_mut_ptr().cast();
        (
            0x2200_0000,
            unsafe { FramebufferBuffer::new(ptr, core::mem::size_of_val(pixels)) }.unwrap(),
        )
    }

    fn setup(pipe: Pipe) {
        pipe.write(CUR_BUF_CFG, (891 << 16) | 860);
        pipe.write(PRIMARY_BUF_CFG, 859 << 16);
        pipe.write(PRIMARY_WM0, ENABLE | 8);
    }

    #[test_case]
    fn cursor_moves_without_touching_primary_or_rewriting_image() {
        let mut regs = [0u32; 256];
        let pipe = Pipe(regs.as_mut_ptr() as usize);
        setup(pipe);
        pipe.write(super::super::PLANE_SURF, 0x200000);
        let mut pixels = vec![u32::MAX; BYTES / 4];
        let mut cursor = Cursor::probe(pipe, 1 << 30, || Some(image(&mut pixels))).unwrap();
        assert_eq!(pipe.read(WM0), ENABLE | 8);
        assert!(!cursor.upload(17, &[1], (1, 2, 3)));
        assert!(cursor.upload(3, &[0b101, 0b010], (1, 2, 3)));
        assert_eq!(&pixels[..4], &[0xff010203, 0, 0xff010203, 0]);
        assert_eq!(pixels[SIDE + 1], 0xff010203);
        assert_eq!(pixels[SIDE * SIDE - 1], 0);
        assert!(cursor.update(pipe, 200, 80, 1));
        assert_eq!(pipe.read(CONTROL), ARGB64 | (1 << 26));
        assert_eq!(pipe.read(BASE), 0x2200_0000);
        pipe.write(LIVE, pipe.read(BASE));
        assert!(cursor.update(pipe, 300, 90, 15));
        assert_eq!(pipe.read(POS), (90 << 16) | 300);
        assert_eq!(pipe.read(super::super::PLANE_SURF), 0x200000);
        assert!(!cursor.upload(3, &[0b111], (0, 0, 0)));
        assert!(cursor.update(pipe, -1, -1, 16));
        assert_eq!(pipe.read(CONTROL), 0);
        assert_eq!(pipe.read(BASE), 0);
    }

    #[test_case]
    fn cursor_rejects_busy_plane_or_invalid_firmware_buffers() {
        let mut regs = [0u32; 256];
        let pipe = Pipe(regs.as_mut_ptr() as usize);
        setup(pipe);
        pipe.write(CONTROL, ARGB64);
        assert!(Cursor::probe(pipe, 0, || panic!("cursor storage requested while busy")).is_none());
        pipe.write(CONTROL, 0);
        for range in [0, (891 << 16) | 861, (891 << 16) | 858, (895 << 16) | 860] {
            pipe.write(CUR_BUF_CFG, range);
            assert!(
                Cursor::probe(pipe, 0, || panic!("cursor storage requested without DDB")).is_none()
            );
        }
        assert_eq!(pipe.read(WM0), 0);
    }

    #[test_case]
    fn cursor_timeout_disables_hardware_and_requests_software() {
        let mut regs = [0u32; 256];
        let pipe = Pipe(regs.as_mut_ptr() as usize);
        setup(pipe);
        let mut pixels = vec![0; BYTES / 4];
        let mut cursor = Cursor::probe(pipe, 0, || Some(image(&mut pixels))).unwrap();
        assert!(cursor.upload(1, &[1], (1, 2, 3)));
        assert!(cursor.update(pipe, 10, 10, 0));
        assert!(!cursor.update(pipe, 20, 20, crate::timer::TICKS_PER_SECOND));
        assert_eq!(pipe.read(CONTROL), 0);
        assert!(!cursor.update(pipe, 30, 30, crate::timer::TICKS_PER_SECOND + 1));
    }
}
