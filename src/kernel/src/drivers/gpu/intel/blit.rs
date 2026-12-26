//! Minimal KBL legacy BCS path. One bounded, kernel-built transaction
//! per wake. Never submit user command streams or use an inherited ring.
//! KBL PRM vols. 2 and 6; Linux i915 gt/intel_gpu_commands.h.
use super::{
    Pipe,
    ggtt::{Surface, engines},
    queue::{Queue, Rect},
    stats,
};

const TAIL: usize = 0x30;
const HEAD: usize = 0x34;
const START: usize = 0x38;
const CTL: usize = 0x3c;
const HWS: usize = 0x80;
const MI_MODE: usize = 0x9c;
const MODE: usize = 0x29c;
const COLOR: u32 = (2 << 29) | (0x50 << 22) | (3 << 20) | 5;
const COPY: u32 = (2 << 29) | (0x53 << 22) | (3 << 20) | 8;
const FLUSH: u32 = (0x26 << 23) | (1 << 14) | 2;
const TEST_COLOR: u32 = 0xff35a579;
const MIN_PIXELS: usize = 65536;

#[derive(Default)]
struct Packet {
    words: [u32; 32],
    len: usize,
}
impl Packet {
    fn append(&mut self, words: &[u32]) {
        self.words[self.len..self.len + words.len()].copy_from_slice(words);
        self.len += words.len();
    }
    fn fill(&mut self, dest: u32, stride: u32, (x, y, w, h): Rect, color: u32) {
        self.append(&[
            COLOR,
            0x03f00000 | stride,
            xy(x, y),
            xy(x + w, y + h),
            dest,
            0,
            color,
            0,
        ]);
    }
    fn copy(&mut self, src: u32, dest: u32, stride: u32, (x, y, w, h): Rect, src_y: usize) {
        self.append(&[
            COPY,
            0x03cc0000 | stride,
            xy(x, y),
            xy(x + w, y + h),
            dest,
            0,
            xy(x, src_y),
            stride,
            src,
            0,
        ]);
    }
    fn fence(&mut self, hws: u32, seq: u32) {
        // MI_FLUSH_DW posts a GGTT dword only after previous writes drain.
        self.append(&[FLUSH, (hws + 2048) | 4, 0, seq]);
    }
}
fn xy(x: usize, y: usize) -> u32 {
    ((y as u32) << 16) | x as u32
}

#[derive(Clone, Copy)]
enum Work {
    Probe,
    Repair,
    Scroll,
    Solid(Rect),
}
pub(super) enum Poll {
    Idle,
    Busy,
    Tested,
    Done(Option<Rect>),
    Failed,
}
struct Flight {
    _wake: engines::Wake,
    start: u64,
    posted: u64,
    work: Work,
    tail: u32,
    old: [u32; 5],
}
pub(super) struct Blitter {
    regs: u64,
    pipe: Pipe,
    memory: Option<[Surface; 3]>,
    verified: bool,
    sequence: u32,
    flight: Option<Flight>,
}

// Only the dedicated command/status/scratch pages use cache maintenance.
// The compositor never reads either scanout surface.
fn flush(surface: Surface, bytes: usize) {
    for offset in (0..bytes).step_by(64) {
        unsafe {
            core::arch::x86_64::_mm_clflush((surface.1.addr() + offset) as *const u8);
        }
    }
    unsafe {
        core::arch::x86_64::_mm_mfence();
    }
}
fn read_result(surface: Surface, offset: usize) -> u32 {
    let p = (surface.1.addr() + offset) as *const u32;
    unsafe {
        core::arch::x86_64::_mm_clflush(p.cast());
        core::arch::x86_64::_mm_mfence();
        p.read_volatile()
    }
}

impl Drop for Blitter {
    fn drop(&mut self) {
        // A display failure can interrupt the private probe. Stop our
        // ring while we still hold forcewake. Keep its pages pinned.
        if self.flight.is_some()
            && let Some([ring, _, _]) = self.memory
            && self.pipe.read(START) == ring.0
        {
            self.pipe.write(CTL, 0);
            self.pipe.read(CTL);
        }
    }
}

impl Blitter {
    pub fn new(regs: u64, memory: Option<[Surface; 3]>) -> Self {
        let page = memory.and_then(|_| crate::mm::map_mmio_page(regs + 0x22000).ok());
        Self {
            regs,
            pipe: Pipe(page.map_or(0, |p| p.as_u64() as usize)),
            memory: page.and(memory),
            verified: false,
            sequence: 0,
            flight: None,
        }
    }
    pub fn ready(&self) -> bool {
        self.verified && self.flight.is_none()
    }
    pub fn pending(&self) -> bool {
        self.flight.is_some()
    }
    pub fn status(&self) -> &'static str {
        if self.memory.is_none() {
            "CPU"
        } else if self.pending() {
            "pending"
        } else if self.verified {
            "ready"
        } else {
            "untested"
        }
    }

    fn submit(&mut self, now: u64, work: Work, mut packet: Packet) -> bool {
        let Some([ring, status, scratch]) = self.memory else {
            return false;
        };
        let Some(wake) = engines::wake_blitter(self.regs) else {
            return false;
        };
        let pipe = self.pipe;
        // Refuse execlists, PPGTT, a stopped parser or an inherited queue.
        if pipe.read(MODE) & ((1 << 15) | (1 << 9)) != 0
            || pipe.read(CTL) & 1 != 0
            || pipe.read(MI_MODE) & (1 << 8) != 0
        {
            return false;
        }
        let old = [TAIL, HEAD, START, CTL, HWS].map(|reg| pipe.read(reg));
        if old.contains(&u32::MAX) || old[0] != 0 || old[1] != 0 {
            return false;
        }
        self.sequence = self.sequence.wrapping_add(1).max(1);
        packet.fence(status.0, self.sequence);
        if matches!(work, Work::Probe) {
            for page in [ring, status, scratch] {
                flush(page, 4096);
            }
        }
        let tail = (packet.len * 4) as u32;
        unsafe {
            core::ptr::copy_nonoverlapping(
                packet.words.as_ptr(),
                ring.1.addr() as *mut u32,
                packet.len,
            );
        }
        flush(ring, tail as usize);
        pipe.write(HWS, status.0);
        pipe.write(START, ring.0);
        pipe.write(HEAD, 0);
        pipe.write(TAIL, 0);
        if pipe.read(START) != ring.0
            || pipe.read(HWS) != status.0
            || pipe.read(HEAD) != 0
            || pipe.read(TAIL) != 0
        {
            self.restore(old);
            return false;
        }
        // Ring length encoding is bytes minus 4096. Tail is qword aligned.
        pipe.write(CTL, 1);
        if pipe.read(CTL) & 1 == 0 {
            self.restore(old);
            return false;
        }
        pipe.write(TAIL, tail);
        pipe.read(TAIL);
        self.flight = Some(Flight {
            _wake: wake,
            start: now,
            posted: stats::tsc(),
            work,
            tail,
            old,
        });
        true
    }

    fn restore(&self, old: [u32; 5]) {
        self.pipe.write(CTL, 0);
        self.pipe.read(CTL);
        for (reg, value) in [TAIL, HEAD, START, HWS, CTL]
            .into_iter()
            .zip([old[0], old[1], old[2], old[4], old[3]])
        {
            self.pipe.write(reg, value);
        }
        self.pipe.read(CTL);
    }

    pub fn poll(&mut self, now: u64) -> Poll {
        let Some(flight) = &self.flight else {
            return Poll::Idle;
        };
        let [_, status, scratch] = self.memory.unwrap();
        if read_result(status, 2048) != self.sequence
            || self.pipe.read(HEAD) & 0x1ffffc != flight.tail
            || self.pipe.read(MI_MODE) & (1 << 9) == 0
        {
            if now.wrapping_sub(flight.start) < crate::timer::TICKS_PER_SECOND / 10 {
                return Poll::Busy;
            }
            stats::update(|c| c.blt_timeouts += 1);
            // Do not repurpose pages or reset a stalled engine. A probe
            // touches only private scratch, so CPU presentation can continue.
            let probe = matches!(flight.work, Work::Probe);
            self.pipe.write(CTL, 0);
            self.pipe.read(CTL);
            self.flight = None;
            self.disable();
            return if probe { Poll::Idle } else { Poll::Failed };
        }
        let flight = self.flight.take().unwrap();
        let elapsed = stats::tsc().wrapping_sub(flight.posted);
        stats::update(|c| c.blt_time = elapsed);
        self.restore(flight.old);
        match flight.work {
            Work::Probe => {
                if read_result(scratch, 0) != TEST_COLOR || read_result(scratch, 64) != TEST_COLOR {
                    self.disable();
                } else {
                    self.verified = true;
                    crate::serial_println!("[GPU] BCS scratch fill/copy and fence verified");
                }
                Poll::Tested
            }
            Work::Repair => {
                stats::update(|c| c.copies += 1);
                Poll::Done(None)
            }
            Work::Scroll => {
                stats::update(|c| c.copies += 1);
                Poll::Done(Some((0, 0, usize::MAX, usize::MAX)))
            }
            Work::Solid(rect) => {
                stats::update(|c| c.fills += 1);
                Poll::Done(Some(rect))
            }
        }
    }

    fn disable(&mut self) {
        self.memory = None;
        self.verified = false;
        crate::serial_println!("[GPU] BCS unavailable, using CPU copies");
    }

    pub fn begin(
        &mut self,
        now: u64,
        src: u32,
        dst: u32,
        stride: usize,
        full: Rect,
        pixels: &[u8],
        q: &mut Queue,
        scroll: Option<usize>,
    ) -> bool {
        let Some([_, _, scratch]) = self.memory else {
            return false;
        };
        if stride > 32767 || src == dst || self.pending() {
            return false;
        }
        let mut p = Packet::default();
        if !self.verified {
            p.fill(scratch.0, 64, (0, 0, 16, 1), TEST_COLOR);
            p.copy(scratch.0, scratch.0, 64, (0, 1, 16, 1), 0);
            if !self.submit(now, Work::Probe, p) {
                self.disable();
            }
            // This transaction doesn't touch the desktop, present via CPU.
            return false;
        }
        let combined = q.copy_damage();
        let work = if let Some(rows) = scroll {
            p.copy(src, dst, stride as u32, (0, 0, full.2, full.3 - rows), rows);
            Work::Scroll
        } else if let [r] = combined.rects()
            && r.2 * r.3 >= MIN_PIXELS
            && let Some(color) = solid_color(pixels, stride, *r)
        {
            p.fill(dst, stride as u32, *r, color);
            Work::Solid(*r)
        } else if let [r] = q.repair.rects()
            // During a drag most of the old window is about to be overwritten.
            // Wait for a repair fence only if it saves a substantial CPU copy.
            && combined.copy_pixels().saturating_sub(q.changes.copy_pixels()) >= MIN_PIXELS
        {
            p.copy(src, dst, stride as u32, *r, r.1);
            Work::Repair
        } else {
            return false;
        };
        if !self.submit(now, work, p) {
            self.disable();
            return false;
        }
        if matches!(work, Work::Solid(_)) {
            q.changes = Default::default();
        }
        true
    }
}

fn solid_color(pixels: &[u8], stride: usize, (x, y, w, h): Rect) -> Option<u32> {
    let offset = y * stride + x * 4;
    let color: [u8; 4] = pixels[offset..offset + 4].try_into().ok()?;
    for row in 0..h {
        let start = offset + row * stride;
        if pixels[start..start + 4 * w]
            .chunks_exact(4)
            .any(|p| p != color)
        {
            return None;
        }
    }
    Some(u32::from_le_bytes(color))
}

#[cfg(test)]
#[test_case]
fn blitter_waits_for_fence_head_and_idle_before_releasing_the_ring() {
    let mut regs = [0u32; 256];
    let mut data = [[0u32; 1024]; 3];
    let mut request = 0;
    let mut ack = 0;
    let mut b = Blitter::new(0, None);
    b.pipe = Pipe(regs.as_mut_ptr() as usize);
    b.memory = Some(core::array::from_fn(|i| {
        (0x81000000 + (i as u32) * 4096, unsafe {
            super::FramebufferBuffer::new(data[i].as_mut_ptr().cast(), 4096).unwrap()
        })
    }));
    b.sequence = 7;
    b.flight = Some(Flight {
        _wake: engines::Wake::simulated(&mut request, &mut ack),
        start: 0,
        posted: stats::tsc(),
        work: Work::Probe,
        tail: 88,
        old: [0, 0, 0, 0, 0],
    });
    b.pipe.write(CTL, 1);
    assert!(matches!(b.poll(1), Poll::Busy));
    data[1][512] = 7;
    assert!(matches!(b.poll(2), Poll::Busy));
    b.pipe.write(HEAD, 88);
    assert!(matches!(b.poll(3), Poll::Busy));
    data[2][0] = TEST_COLOR;
    unsafe {
        core::ptr::addr_of_mut!(data[2][16]).write_volatile(TEST_COLOR);
    }
    b.pipe.write(MI_MODE, 1 << 9);
    assert!(matches!(b.poll(4), Poll::Tested));
    assert!(b.ready());
    assert_eq!(b.pipe.read(CTL), 0);
    assert_eq!(request, 1 << 16);
    b.sequence = 8;
    b.flight = Some(Flight {
        _wake: engines::Wake::simulated(&mut request, &mut ack),
        start: 4,
        posted: stats::tsc(),
        work: Work::Repair,
        tail: 56,
        old: [0, 0, 0, 0, 0],
    });
    assert!(matches!(b.poll(13), Poll::Busy));
    assert!(matches!(b.poll(14), Poll::Failed));
    assert!(!b.ready() && !b.pending());
    assert_eq!(b.status(), "CPU");
}

#[cfg(test)]
#[test_case]
fn color_fill_only_accepts_uniform_cached_rectangles() {
    let mut pixels = [0xf1u8; 256];
    pixels[0] = 0;
    assert_eq!(solid_color(&pixels, 64, (1, 0, 3, 3)), Some(0xf1f1f1f1));
    pixels[2 * 64 + 3 * 4] = 0;
    assert_eq!(solid_color(&pixels, 64, (1, 0, 3, 3)), None);
}

#[cfg(test)]
#[test_case]
fn legacy_bcs_encodes_linear_rgbx_and_ggtt_fence() {
    let mut batch = Packet::default();
    batch.fill(0x80000000, 7680, (1, 2, 3, 4), 0xff776655);
    batch.copy(0x80000000, 0x81000000, 7680, (0, 0, 1920, 1064), 16);
    batch.fence(0x82000000, 7);
    assert_eq!(
        &batch.words[..8],
        &[
            0x54300005, 0x03f01e00, 0x20001, 0x60004, 0x80000000, 0, 0xff776655, 0
        ]
    );
    assert_eq!(
        &batch.words[8..18],
        &[
            0x54f00008,
            0x03cc1e00,
            0,
            1064 << 16 | 1920,
            0x81000000,
            0,
            16 << 16,
            7680,
            0x80000000,
            0
        ]
    );
    assert_eq!(&batch.words[18..22], &[0x13004002, 0x82000804, 0, 7]);
    assert_eq!(batch.len % 2, 0);
}
