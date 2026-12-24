//! Kaby Lake-U HD 620 primary plane driver. Keep firmware timings and links.
//! Register reference: Linux i915/display/skl_universal_plane_regs.h.
mod blit;
mod cursor;
mod ggtt;
mod queue;
pub(crate) mod stats;

use super::framebuffer::{FramebufferBuffer, FramebufferInfo};
use crate::boot_info::BootInfo;
use crate::drivers::bus::pci::{self, PciAddress};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use queue::{Damage, Queue, Rect};

const PLANE_CTL: usize = 0x180;
const PLANE_STRIDE: usize = 0x188;
const PLANE_SURF: usize = 0x19c;
const PLANE_SURFLIVE: usize = 0x1ac;
static PANIC_PIPE: AtomicUsize = AtomicUsize::new(0);
static BOOT_SURFACE: AtomicU32 = AtomicU32::new(0);
static BOOT_CONTROL: AtomicU32 = AtomicU32::new(0);
static BOOT_STRIDE: AtomicU32 = AtomicU32::new(0);
static NEEDS_SERVICE: AtomicBool = AtomicBool::new(false);
static OWNS_CURSOR: AtomicBool = AtomicBool::new(false);
static DIRECT_PIPE: AtomicUsize = AtomicUsize::new(0);
const IGD: PciAddress = PciAddress {
    bus: 0,
    device: 2,
    function: 0,
};
const HD620: u32 = 0x5916_8086;
const PIPE_A: u64 = 0x70000;
const PIPE_STEP: u64 = 0x1000;
const ENABLE: u32 = 1 << 31;
const XRGB8888: u32 = 4 << 24;

const RGB_ORDER: u32 = 1 << 20;
const FORMAT: u32 = 15 << 24;
const TILING: u32 = 7 << 10;
const ROTATION: u32 = 3;
// Color key, decompression, async flip, horizontal flip and per-pixel alpha
// need more than the linear, opaque RGBX handoff below.
const UNSUPPORTED: u32 = (3 << 21) | (1 << 15) | (1 << 9) | (1 << 8) | (3 << 4);

struct Plane {
    control: u32,
    stride: u32,
    size: u32,
    surface: u32,
    offset: u32,
}

impl Plane {
    fn layout(&self, aperture: u64) -> Option<(u64, usize, usize, usize, bool)> {
        if self.control & (ENABLE | FORMAT | TILING | ROTATION | UNSUPPORTED) != ENABLE | XRGB8888
            || self.offset != 0
        {
            return None;
        }
        let base = aperture.checked_add(u64::from(self.surface & 0xffff_f000))?;
        let width = (self.size & 0x1fff) as usize + 1;
        let height = ((self.size >> 16) & 0x1fff) as usize + 1;
        // Gen9 linear plane pitch is in 64-byte units.
        let stride = (self.stride & 0xfff) as usize * 64;
        if stride < width * 4 || self.stride & !0xfff != 0 || stride > 32768 {
            return None;
        }
        Some((base, width, height, stride, self.control & RGB_ORDER == 0))
    }
}

#[derive(Clone, Copy)]
struct Pipe(usize);

impl Pipe {
    fn read(self, offset: usize) -> u32 {
        // Aligned dwords within a permanently mapped display MMIO page.
        unsafe { ((self.0 + offset) as *const u32).read_volatile() }
    }

    fn write(self, offset: usize, value: u32) {
        unsafe { ((self.0 + offset) as *mut u32).write_volatile(value) }
    }

    fn flip(self, surface: u32) {
        // ASYNC_UPDATE stays clear. The plane latches the new GGTT base at
        // vblank. Flush WC stores first, then drain the posted MMIO write.
        unsafe { core::arch::x86_64::_mm_sfence() }
        self.write(PLANE_SURF, surface);
        self.read(PLANE_SURF);
    }

    fn set_mode(self, control: u32, stride: u32) {
        // PLANE_SURF arms the stride and pixel format together at vblank.
        self.write(PLANE_STRIDE, stride);
        self.write(PLANE_CTL, control);
    }
}

pub(super) struct Scanout {
    pipe: Pipe,
    control: u32,
    boot: u32,
    boot_stride: u32,
    stride: usize,
    frames: [ggtt::Surface; 2],
    arena: ggtt::Arena,
    queue: Queue,
    confirmed: u32,
    power: Pipe,
    wells: u32,
    blitter: blit::Blitter,
    pub(super) cursor: Option<Pointer>,
}

pub(super) struct Pointer {
    pipe: Pipe,
    image: cursor::Cursor,
}

impl Pointer {
    fn probe(
        pipe: Pipe,
        primary: u32,
        allocate: impl FnOnce() -> Option<ggtt::Surface>,
    ) -> Option<Self> {
        Some(Self {
            pipe,
            image: cursor::Cursor::probe(pipe, primary, allocate)?,
        })
    }

    pub(super) fn configure(&mut self, width: usize, rows: &[u16], color: (u8, u8, u8)) {
        if self.image.upload(width, rows, color) {
            crate::serial_println!("[OK] Intel HD 620 ARGB hardware cursor ready");
        }
    }

    pub(super) fn move_to(&mut self, x: i32, y: i32) -> bool {
        self.image.update(self.pipe, x, y, crate::timer::ticks())
    }
}

pub fn is_initialized() -> bool {
    PANIC_PIPE.load(Ordering::Acquire) != 0
}

static SINGLE: AtomicBool = AtomicBool::new(false);

pub fn single_buffer() -> bool {
    SINGLE.load(Ordering::Acquire)
}

pub(super) fn needs_service() -> bool {
    NEEDS_SERVICE.load(Ordering::Acquire)
}

pub(super) enum Output {
    Flipping(Scanout),
    Existing(&'static str, Option<Direct>),
}

pub(super) struct Direct {
    arena: ggtt::Arena,
    pub(super) cursor: Option<Pointer>,
}

impl Direct {
    pub(super) fn capacity(&self, bytes: usize) -> (usize, usize) {
        self.arena.capacity(bytes)
    }

    pub(super) fn dump(&self) {
        self.arena.dump();
    }
}

#[derive(Debug)]
pub(super) enum ProbeError {
    PciId(u32),
    Disabled,
    Bar(u64),
    Mmio(u64),
    NoActivePlane,
    MultiplePlanes,
    Layout {
        ctl: u32,
        stride: u32,
        offset: u32,
    },
    Geometry {
        width: usize,
        height: usize,
        pitch: usize,
    },
    Address {
        plane: u64,
        gop: u64,
    },
    Surface {
        requested: u32,
        live: u32,
    },
    Feature(&'static str),
    PlaneDidNotLatch(&'static str),
}

impl core::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::PciId(id) if *id == u32::MAX => write!(f, "no GPU at PCI 00:02.0"),
            Self::PciId(id) => write!(f, "unsupported PCI ID {:04x}:{:04x}", id & 0xffff, id >> 16),
            Self::Disabled => write!(f, "PCI memory disabled or unsupported GOP format"),
            Self::Bar(base) => write!(f, "invalid GPU BAR {:#x}", base),
            Self::Mmio(offset) => write!(f, "unreadable GPU register {:#x}", offset),
            Self::NoActivePlane => write!(f, "no readable active primary plane"),
            Self::MultiplePlanes => write!(f, "multiple active primary planes"),
            Self::Layout {
                ctl,
                stride,
                offset,
            } => write!(
                f,
                "unsupported plane ctl={:#x} stride={:#x} offset={:#x}",
                ctl, stride, offset
            ),
            Self::Geometry {
                width,
                height,
                pitch,
            } => write!(
                f,
                "GOP mismatch, plane {}x{} pitch {}",
                width, height, pitch
            ),
            Self::Address { plane, gop } => {
                write!(f, "different bases, plane={:#x} GOP={:#x}", plane, gop)
            }
            Self::Surface { requested, live } => {
                write!(f, "surface={:#x} live={:#x}", requested, live)
            }
            Self::Feature(feature) => write!(f, "firmware {} active", feature),
            Self::PlaneDidNotLatch(reason) => write!(f, "plane did not latch ({})", reason),
        }
    }
}

fn register(regs: u64, offset: u64) -> Result<u32, ProbeError> {
    let page =
        crate::mm::map_mmio_page(regs + (offset & !4095)).map_err(|_| ProbeError::Mmio(offset))?;
    Ok(Pipe(page.as_u64() as usize).read((offset & 4095) as usize))
}

fn active_plane(regs: u64) -> Result<(Pipe, Plane), ProbeError> {
    let mut active = None;
    for index in 0..3 {
        let offset = PIPE_A + index * PIPE_STEP;
        let mapped =
            crate::mm::map_mmio_page(regs + offset).map_err(|_| ProbeError::Mmio(offset))?;
        let pipe = Pipe(mapped.as_u64() as usize);
        let control = pipe.read(PLANE_CTL);
        crate::serial_println!("[GPU] Pipe {} PLANE_CTL={:#x}", index, control);
        // Power-gated pipes can return all ones. Only consider enabled,
        // readable planes, and still reject two genuinely active outputs.
        if control & ENABLE == 0 || control == u32::MAX {
            continue;
        }
        if active.is_some() {
            return Err(ProbeError::MultiplePlanes);
        }
        active = Some((
            pipe,
            Plane {
                control,
                stride: pipe.read(PLANE_STRIDE),
                size: pipe.read(0x190),
                surface: pipe.read(PLANE_SURF),
                offset: pipe.read(0x1a4),
            },
        ));
    }
    active.ok_or(ProbeError::NoActivePlane)
}

impl Plane {
    fn validate(
        &self,
        aperture: u64,
        fb: &FramebufferInfo,
        bytes: u64,
        live: u32,
    ) -> Result<bool, ProbeError> {
        let (base, width, height, pitch, bgr) =
            self.layout(aperture).ok_or(ProbeError::Layout {
                ctl: self.control,
                stride: self.stride,
                offset: self.offset,
            })?;
        let gop = fb.buffer.addr() as u64;
        if base != gop {
            return Err(ProbeError::Address { plane: base, gop });
        }
        if (width, height, pitch) != (fb.width, fb.height, fb.stride)
            || (height * pitch) as u64 > bytes
        {
            return Err(ProbeError::Geometry {
                width,
                height,
                pitch,
            });
        }
        if self.surface & 4095 != 0 || live & !4095 != self.surface {
            return Err(ProbeError::Surface {
                requested: self.surface,
                live,
            });
        }
        Ok(bgr)
    }
}

// Check the latched address after a scanline wrap. Early boot cannot rely
// on timer interrupts, so bound the wait by both cycles and read count.
fn wait_for_plane(pipe: Pipe, control: u32, stride: u32, surface: u32) -> bool {
    wait_for_wrap(pipe, control, stride, surface, || pipe.read(0) & 0xfffff)
}

fn wait_for_wrap(
    pipe: Pipe,
    control: u32,
    stride: u32,
    surface: u32,
    mut scanline: impl FnMut() -> u32,
) -> bool {
    let mut line = scanline();
    let start = unsafe { core::arch::x86_64::_rdtsc() };
    for _ in 0..250_000 {
        let next = scanline();
        if next < line
            && pipe.read(PLANE_CTL) == control
            && pipe.read(PLANE_STRIDE) == stride
            && pipe.read(PLANE_SURFLIVE) & !4095 == surface
        {
            return true;
        }
        if unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(start) > 120_000_000 {
            break;
        }
        line = next;
        core::hint::spin_loop();
    }
    false
}

fn arm_existing(
    pipe: Pipe,
    control: u32,
    stride: u32,
    surface: u32,
    reason: &'static str,
) -> Result<Output, ProbeError> {
    pipe.set_mode(control | RGB_ORDER, stride);
    pipe.flip(surface);
    if !wait_for_plane(pipe, control | RGB_ORDER, stride, surface) {
        pipe.set_mode(control, stride);
        pipe.flip(surface);
        PANIC_PIPE.store(0, Ordering::Release);
        return Err(ProbeError::PlaneDidNotLatch(reason));
    }
    SINGLE.store(true, Ordering::Release);
    PANIC_PIPE.store(pipe.0, Ordering::Release);
    Ok(Output::Existing(reason, None))
}

pub(super) fn initialize(fb: &mut FramebufferInfo, boot: &BootInfo) -> Result<Output, ProbeError> {
    let id = pci::read_config(IGD, 0);
    if id != HD620 {
        return Err(ProbeError::PciId(id));
    }
    if pci::read_config_word(IGD, 4) & 2 == 0 || fb.bytes_per_pixel != 4 {
        return Err(ProbeError::Disabled);
    }
    let regs = pci::bar_base(IGD, 0).ok_or(ProbeError::Bar(0))?;
    let aperture = pci::bar_base(IGD, 2).ok_or(ProbeError::Bar(2))?;
    if regs == 0 || regs & 0xff_ffff != 0 || aperture == 0 {
        return Err(ProbeError::Bar(regs));
    }
    let (pipe, plane) = active_plane(regs)?;
    let live = pipe.read(PLANE_SURFLIVE);
    crate::serial_println!(
        "[GPU] Intel 8086:5916 BAR0={:#x} BAR2={:#x} surface={:#x} live={:#x} stride={:#x}",
        regs,
        aperture,
        plane.surface,
        live,
        plane.stride
    );
    fb.bgr = plane.validate(aperture, fb, boot.framebuffer_size, live)?;
    DIRECT_PIPE.store(pipe.0, Ordering::Release);
    for (offset, feature) in [(0x43208, "FBC"), (0x64800, "PSR"), (0x6f900, "PSR2")] {
        let value = register(regs, offset)?;
        if value == u32::MAX {
            return Err(ProbeError::Mmio(offset));
        }
        if value & ENABLE != 0 {
            return Err(ProbeError::Feature(feature));
        }
    }
    BOOT_SURFACE.store(plane.surface, Ordering::Relaxed);
    BOOT_CONTROL.store(plane.control, Ordering::Relaxed);
    BOOT_STRIDE.store(plane.stride, Ordering::Relaxed);
    let bytes = fb.height * fb.stride;
    let result = (|| -> Result<_, &'static str> {
        crate::drivers::acpi::check_root_dma(boot, IGD.device, IGD.function)?;
        // Preserve the firmware power requests and CDCLK. Keep display
        // domains independent of short-lived GT register forcewake.
        let power = Pipe(
            crate::mm::map_mmio_page(regs + 0x45000)
                .map_err(|_| "display power MMIO")?
                .as_u64() as usize,
        );
        let wells = power.read(0x404);
        let dbuf = power.read(8);
        let clock = register(regs, 0x46000).map_err(|_| "CDCLK unavailable")?;
        crate::serial_println!(
            "[GPU] Intel PW_CTL2={:#x} DBUF={:#x} CDCLK={:#x}",
            wells,
            dbuf,
            clock
        );
        if wells == u32::MAX
            || clock == u32::MAX
            || dbuf == u32::MAX
            || dbuf & (1 << 30) == 0
            || wells & (1 << 28) == 0
        {
            return Err("display power well or DBUF inactive");
        }
        let buffers = ggtt::bind(regs, plane.surface, bytes)?;
        Ok((power, wells & ((1 << 28) | (1 << 30)), buffers))
    })();
    let (power, wells, buffers) = match result {
        Ok(v) => v,
        Err(reason) => {
            return arm_existing(pipe, plane.control, plane.stride, plane.surface, reason);
        }
    };
    let cursor = Pointer::probe(pipe, plane.control, || buffers.pointer);
    OWNS_CURSOR.store(cursor.is_some(), Ordering::Relaxed);
    let Some(frames) = buffers.frames else {
        let mut output = arm_existing(
            pipe,
            plane.control,
            plane.stride,
            plane.surface,
            "GGTT: two independent RGBX ranges unavailable",
        )?;
        if let Output::Existing(_, direct) = &mut output {
            *direct = Some(Direct {
                arena: buffers.arena,
                cursor,
            });
        }
        return Ok(output);
    };
    PANIC_PIPE.store(pipe.0, Ordering::Release);
    Ok(Output::Flipping(Scanout {
        pipe,
        control: plane.control,
        boot: plane.surface,
        boot_stride: plane.stride,
        stride: fb.stride,
        frames,
        arena: buffers.arena,
        queue: Queue::new(fb.width, fb.height),
        confirmed: 0,
        power,
        wells,
        blitter: blit::Blitter::new(regs, buffers.engine),
        cursor,
    }))
}
pub(super) fn finish_direct() {
    if DIRECT_PIPE.load(Ordering::Acquire) != 0 {
        unsafe { core::arch::x86_64::_mm_sfence() }
    }
}

impl Scanout {
    pub(super) fn dump(&self) {
        self.arena.dump();
        crate::serial_println!(
            "[GPU] RGBX live={:#x} pending={:?} power_wells={:#x} dbuf={:#x} BLT={}",
            self.frames[self.queue.live].0,
            self.queue.pending.as_ref().map(|p| p.slot),
            self.power.read(0x404),
            self.power.read(8),
            self.blitter.status()
        );
    }

    pub(super) fn start(self, pixels: &[u8]) -> Result<Output, ProbeError> {
        // The only synchronous latch check is during boot, before PIT.
        let control = self.control | RGB_ORDER;
        if self.pipe.read(PLANE_SURFLIVE) & !4095 != self.boot
            || self.pipe.read(PLANE_CTL) != self.control
            || self.pipe.read(PLANE_STRIDE) != self.boot_stride
        {
            PANIC_PIPE.store(0, Ordering::Release);
            OWNS_CURSOR.store(false, Ordering::Release);
            return Err(ProbeError::PlaneDidNotLatch(
                "plane changed during takeover",
            ));
        }
        let mut full = Damage::default();
        full.push(self.queue.full, self.queue.full);
        copy_rows(
            self.frames[0].1,
            pixels,
            self.stride,
            self.queue.full.2,
            &full,
        );
        self.pipe.set_mode(control, self.boot_stride);
        self.pipe.flip(self.frames[0].0);
        if wait_for_plane(self.pipe, control, self.boot_stride, self.frames[0].0) {
            crate::serial_println!(
                "[GPU] Intel confirmed first RGBX flip {:#x}",
                self.frames[0].0
            );
            return Ok(Output::Flipping(self));
        }
        let mut output = arm_existing(
            self.pipe,
            self.control,
            self.boot_stride,
            self.boot,
            "first flip timed out",
        )?;
        if let Output::Existing(_, direct) = &mut output {
            *direct = Some(Direct {
                arena: self.arena,
                cursor: self.cursor,
            });
        }
        Ok(output)
    }

    pub(super) fn into_direct(self) -> Direct {
        Direct {
            arena: self.arena,
            cursor: None,
        }
    }

    pub(super) fn scroll(&mut self, rows: usize) -> bool {
        if !self.blitter.ready() || !self.queue.changes.empty() || self.queue.scroll.is_some() {
            return false;
        }
        self.queue.scroll = Some(rows);
        true
    }

    pub(super) fn present(&mut self, pixels: &[u8], rects: &[Rect]) -> bool {
        if !rects.is_empty() {
            self.queue.record(rects);
            if self.queue.pending.is_some() || self.blitter.pending() {
                stats::update(|c| c.coalesced += 1);
            }
        }
        let ok = self.service(pixels, crate::timer::ticks());
        self.finish_service(ok)
    }

    fn busy(&self) -> bool {
        self.queue.pending.is_some() || self.blitter.pending() || !self.queue.changes.empty()
    }

    // Shutdown cannot rely on another GUI service pass or on PIT interrupts.
    // Allow time for an earlier flip, a buffer repair and the final flip.
    pub(super) fn drain_for_shutdown(&mut self, pixels: &[u8]) -> bool {
        let start = stats::tsc();
        self.drain_until(pixels, || stats::tsc().wrapping_sub(start) >= 300_000_000)
    }

    fn drain_until(&mut self, pixels: &[u8], mut expired: impl FnMut() -> bool) -> bool {
        for _ in 0..250_000 {
            if !self.busy() {
                return self.finish_service(true);
            }
            if expired() {
                break;
            }
            if !self.service(pixels, crate::timer::ticks()) {
                return self.finish_service(false);
            }
            core::hint::spin_loop();
        }
        crate::serial_println!("[WARN] Intel shutdown frame timed out");
        self.finish_service(false)
    }

    fn finish_service(&mut self, ok: bool) -> bool {
        if !ok {
            // Only re-arm our plane on a timeout. Never program a powered
            // down pipe or replace a surface installed by another owner.
            if self.owns_plane() {
                if self.cursor.is_some() {
                    cursor::disable(self.pipe);
                }
                self.pipe.flip(self.boot);
                crate::serial_println!("[GPU] Intel restoring single-buffer RGBX");
            } else {
                PANIC_PIPE.store(0, Ordering::Release);
                crate::serial_println!(
                    "[GPU] Intel power or plane changed, relinquishing display MMIO"
                );
            }
            OWNS_CURSOR.store(false, Ordering::Release);
            SINGLE.store(true, Ordering::Release);
            stats::update(|c| c.pending = false);
        }
        NEEDS_SERVICE.store(ok && self.busy(), Ordering::Release);
        ok
    }

    fn owns_plane(&self) -> bool {
        if !self.powered()
            || self.pipe.read(PLANE_CTL) != (self.control | RGB_ORDER)
            || self.pipe.read(PLANE_STRIDE) != self.boot_stride
        {
            return false;
        }
        let expected = self
            .queue
            .pending
            .as_ref()
            .map_or(self.queue.live, |p| p.slot);
        let live = self.pipe.read(PLANE_SURFLIVE) & !4095;
        self.pipe.read(PLANE_SURF) == self.frames[expected].0
            && (live == self.frames[expected].0 || live == self.frames[self.queue.live].0)
    }

    fn service(&mut self, pixels: &[u8], now: u64) -> bool {
        if !self.owns_plane() {
            return false;
        }
        let vblank = self.pipe.read(0x40);
        let live = self.pipe.read(PLANE_SURFLIVE) & !4095;
        if let Some(pending) = &mut self.queue.pending {
            if live != self.frames[pending.slot].0 {
                // Only count vblanks observed with the old surface still
                // live. A late service poll after a latch is not a miss.
                let frames = vblank.wrapping_sub(pending.vblank);
                if (1..=120).contains(&frames) {
                    stats::update(|c| c.missed += u64::from(frames));
                    pending.vblank = vblank;
                }
                if live != self.frames[self.queue.live].0
                    || now.wrapping_sub(pending.tick) >= crate::timer::TICKS_PER_SECOND / 10
                {
                    stats::update(|c| {
                        c.timeouts += 1;
                    });
                    return false;
                }
                // Do not wait, replace the pending flip or touch either surface.
                return true;
            }
            let elapsed = stats::tsc().wrapping_sub(pending.tsc);
            stats::update(|c| {
                c.completed += 1;
                c.pending = false;
                c.flip = elapsed;
            });
            self.queue.live = pending.slot;
            self.queue.pending = None;
            self.confirmed = self.confirmed.saturating_add(1);
        }
        if live != self.frames[self.queue.live].0 {
            return false;
        }
        let target = 1 - self.queue.live;
        let mut gpu_damage = None;
        let mut finished = false;
        match self.blitter.poll(now) {
            blit::Poll::Busy => return true,
            blit::Poll::Failed => return false,
            blit::Poll::Tested => self.arena.retire_scratch(),
            blit::Poll::Done(changed) => {
                finished = true;
                gpu_damage = changed;
                self.queue.repair = Damage::default();
            }
            blit::Poll::Idle => {}
        }
        if self.queue.changes.empty() && !finished {
            return true;
        }
        let full = self.queue.full;
        let scroll = self.queue.scroll.take();
        if self.confirmed >= 2 && !finished {
            let from = self.frames[self.queue.live].0;
            let to = self.frames[target].0;
            if self.blitter.begin(
                now,
                from,
                to,
                self.stride,
                full,
                pixels,
                &mut self.queue,
                scroll,
            ) {
                return true;
            }
        }
        if scroll.is_some() {
            self.queue.changes.push(full, full);
        }
        let damage = self.queue.copy_damage();
        let start = stats::tsc();
        let bytes = copy_rows(self.frames[target].1, pixels, self.stride, full.2, &damage);
        let copied = stats::tsc();
        if let Some(changed) = gpu_damage {
            self.queue.changes.push(changed, full);
        }
        self.pipe.flip(self.frames[target].0);
        let seq = self.pipe.read(0x40);
        let post = stats::tsc();
        self.queue.arm(now, post, seq);
        stats::update(|c| {
            c.frames += 1;
            c.pending = true;
            c.bytes = bytes;
            c.copy = copied.wrapping_sub(start);
            c.submit = post.wrapping_sub(copied);
        });
        true
    }

    fn powered(&self) -> bool {
        let dbuf = self.power.read(8);
        let wells = self.power.read(0x404);
        dbuf != u32::MAX
            && wells != u32::MAX
            && dbuf & (1 << 30) != 0
            && wells & self.wells == self.wells
    }
}

// Streaming stores bypass read-for-ownership for complete cache lines.
// The compositor and all snapshot operations use only cached RAM.
fn copy_rows(
    dest: FramebufferBuffer,
    source: &[u8],
    stride: usize,
    width: usize,
    damage: &Damage,
) -> u64 {
    let mut bytes = 0;
    for &rect in damage.rects() {
        for row in rows(width, stride, source.len().min(dest.size()), rect) {
            let mut to = (dest.addr() + row.start) as *mut u32;
            let mut from = source[row.clone()].as_ptr();
            let mut left = row.len();
            unsafe {
                if left != 0 && to.addr() & 7 != 0 {
                    core::arch::asm!("movnti dword ptr [{dst}], {v:e}",dst=in(reg) to,
                        v=in(reg) from.cast::<u32>().read_unaligned(),options(nostack,preserves_flags));
                    from = from.add(4);
                    to = to.add(1);
                    left -= 4;
                }
                while left >= 8 {
                    core::arch::asm!("movnti qword ptr [{dst}], {v}",dst=in(reg) to,
                        v=in(reg) from.cast::<u64>().read_unaligned(),options(nostack,preserves_flags));
                    from = from.add(8);
                    to = to.add(2);
                    left -= 8;
                }
                while left != 0 {
                    core::arch::asm!("movnti dword ptr [{dst}], {v:e}",dst=in(reg) to,
                        v=in(reg) from.cast::<u32>().read_unaligned(),options(nostack,preserves_flags));
                    from = from.add(4);
                    to = to.add(1);
                    left -= 4;
                }
            }
            bytes += row.len() as u64;
        }
    }
    unsafe {
        core::arch::x86_64::_mm_sfence();
    }
    bytes
}
fn rows(
    width: usize,
    stride: usize,
    size: usize,
    (x, y, w, h): Rect,
) -> impl Iterator<Item = core::ops::Range<usize>> {
    let left = x.min(width) * 4;
    let right = x.saturating_add(w).min(width) * 4;
    let bottom = if right > left {
        y.saturating_add(h).min(size / stride)
    } else {
        0
    };
    (y..bottom).map(move |row| row * stride + left..row * stride + right)
}
/// Panic output bypasses locks and writes directly into the firmware buffer.
pub fn restore_for_panic() {
    let pipe = PANIC_PIPE.swap(0, Ordering::AcqRel);
    if pipe != 0 {
        let pipe = Pipe(pipe);
        if OWNS_CURSOR.load(Ordering::Relaxed) {
            cursor::disable(pipe);
        }
        pipe.set_mode(
            BOOT_CONTROL.load(Ordering::Relaxed),
            BOOT_STRIDE.load(Ordering::Relaxed),
        );
        pipe.flip(BOOT_SURFACE.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulation(
        regs: &mut [u32; 128],
        power: &mut [u32; 260],
        buffers: &mut [[u32; 32]; 2],
    ) -> Scanout {
        let pipe = Pipe(regs.as_mut_ptr() as usize);
        pipe.set_mode(ENABLE | XRGB8888 | RGB_ORDER, 1);
        pipe.write(PLANE_SURF, 0x80000000);
        pipe.write(PLANE_SURFLIVE, 0x80000000);
        let power = Pipe(power.as_mut_ptr() as usize);
        power.write(8, 1 << 30);
        power.write(0x404, 1 << 28);
        Scanout {
            pipe,
            power,
            wells: 1 << 28,
            control: ENABLE | XRGB8888,
            boot: 0,
            boot_stride: 1,
            stride: 64,
            frames: core::array::from_fn(|i| {
                (0x80000000 + (i as u32) * 0x800000, unsafe {
                    FramebufferBuffer::new(buffers[i].as_mut_ptr().cast(), 128).unwrap()
                })
            }),
            arena: ggtt::Arena::simulated(),
            queue: Queue::new(4, 2),
            confirmed: 0,
            blitter: blit::Blitter::new(0, None),
            cursor: None,
        }
    }

    #[test_case]
    fn pending_flip_never_blocks_or_modifies_live_or_pending_surfaces() {
        let mut regs = [0; 128];
        let mut power = [0; 260];
        let mut buffers = [[0u32; 32]; 2];
        let mut d = simulation(&mut regs, &mut power, &mut buffers);
        let mut pixels = [0; 128];
        pixels[0] = 1;
        d.queue.record(&[(0, 0, 1, 1)]);
        assert!(d.service(&pixels, 1));
        assert_eq!(d.pipe.read(PLANE_SURF), d.frames[1].0);
        assert_eq!(buffers[1][0], 1);
        let before = buffers;
        for i in 1..4 {
            pixels[i * 4] = i as u8 + 1;
            d.queue.record(&[(i, 0, 1, 1)]);
            assert!(d.service(&pixels, 2));
            assert_eq!(buffers, before);
        }
        // No more drawing. One live-address observation drains all queued
        // damage to the retired page, including its previous stale pixel.
        d.pipe.write(PLANE_SURFLIVE, d.frames[1].0);
        d.pipe.write(0x40, 1);
        assert!(d.service(&pixels, 3));
        assert_eq!(&buffers[0][..4], &[1, 2, 3, 4]);
        assert_eq!(buffers[1], before[1]);
        assert_eq!(d.queue.pending.as_ref().unwrap().slot, 0);
        d.pipe.write(PLANE_SURFLIVE, d.frames[0].0);
        assert!(d.service(&pixels, 4));
        assert!(d.queue.pending.is_none());
        assert!(d.queue.changes.empty());
    }

    #[test_case]
    fn shutdown_drains_queued_card_and_its_flip_without_timer_interrupts() {
        let mut regs = [0; 128];
        let mut power = [0; 260];
        let mut buffers = [[0u32; 32]; 2];
        let mut d = simulation(&mut regs, &mut power, &mut buffers);
        let mut pixels = [0; 128];
        let pipe = d.pipe;
        x86_64::instructions::interrupts::without_interrupts(|| {
            pixels[0] = 1;
            assert!(d.present(&pixels, &[(0, 0, 4, 2)]));
            // The disk flush finished before the first card reached the screen.
            pixels[0] = 2;
            assert!(d.present(&pixels, &[(0, 0, 1, 1)]));
            assert_eq!(buffers[1][0], 1);
            let mut polls = 0;
            assert!(d.drain_until(&pixels, || {
                polls += 1;
                if polls == 2 || polls == 4 {
                    pipe.write(PLANE_SURFLIVE, pipe.read(PLANE_SURF));
                }
                polls > 4
            }));
            assert_eq!(polls, 4);
            assert_eq!(buffers[d.queue.live][0], 2);
            assert!(!d.busy());
            assert!(!needs_service());
        });
    }

    #[test_case]
    fn shutdown_falls_back_when_the_plane_stalls_and_ticks_stop() {
        let mut regs = [0; 128];
        let mut power = [0; 260];
        let mut buffers = [[0u32; 32]; 2];
        let mut d = simulation(&mut regs, &mut power, &mut buffers);
        let pixels = [1; 128];
        let single = single_buffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            assert!(d.present(&pixels, &[(0, 0, 4, 2)]));
            let before = buffers;
            let mut polls = 0;
            assert!(!d.drain_until(&pixels, || {
                polls += 1;
                polls >= 3
            }));
            assert_eq!(polls, 3);
            assert_eq!(buffers, before);
            assert_eq!(d.pipe.read(PLANE_SURF), d.boot);
            assert!(!needs_service());
            SINGLE.store(single, Ordering::Release);
        });
    }

    #[test_case]
    fn stalled_flip_has_a_deadline_even_with_no_new_damage() {
        let mut regs = [0; 128];
        let mut power = [0; 260];
        let mut buffers = [[0u32; 32]; 2];
        let mut d = simulation(&mut regs, &mut power, &mut buffers);
        d.queue.record(&[(0, 0, 4, 2)]);
        assert!(d.service(&[0x87; 128], u64::MAX - 3));
        let before = buffers;
        assert!(d.service(&[1; 128], 5));
        assert!(!d.service(&[2; 128], 6));
        assert_eq!(buffers, before);
    }

    #[test_case]
    fn disabled_display_power_or_external_plane_change_stops_copying() {
        let mut regs = [0; 128];
        let mut power = [0; 260];
        let mut buffers = [[0u32; 32]; 2];
        let mut d = simulation(&mut regs, &mut power, &mut buffers);
        d.queue.record(&[(0, 0, 4, 2)]);
        d.power.write(8, 0);
        assert!(!d.service(&[1; 128], 0));
        d.power.write(8, 1 << 30);
        d.pipe.write(PLANE_STRIDE, 2);
        assert!(!d.service(&[2; 128], 1));
        d.pipe.write(PLANE_STRIDE, 1);
        d.pipe.write(PLANE_SURF, 0x40000000);
        assert!(!d.service(&[3; 128], 2));
        assert_eq!(d.pipe.read(PLANE_SURF), 0x40000000);
        assert_eq!(buffers, [[0; 32]; 2]);
    }

    #[test_case]
    fn linear_rgbx_pitch_must_cover_the_visible_row_and_reject_tiling() {
        let mut p = Plane {
            control: ENABLE | XRGB8888,
            stride: 120,
            size: (1079 << 16) | 1919,
            surface: 0,
            offset: 0,
        };
        assert_eq!(p.layout(0).unwrap().3, 7680);
        for stride in [119, 0x1078, 513] {
            p.stride = stride;
            assert!(p.layout(0).is_none());
        }
        p.stride = 120;
        p.control |= 1 << 10;
        assert!(p.layout(0).is_none());
    }

    #[test_case]
    fn scanout_confirmation_requires_wrap_and_matching_live_surface() {
        let mut registers = [0u32; 128];
        let pipe = Pipe(registers.as_mut_ptr() as usize);
        let control = ENABLE | XRGB8888 | RGB_ORDER;
        pipe.write(PLANE_CTL, control);
        pipe.write(PLANE_SURF, 0x200000);
        let mut lines = [1000, 0, 200, 1079, 0].into_iter();
        let confirmed = wait_for_wrap(pipe, control, 0, 0x200000, || {
            let line = lines.next().unwrap();
            if line == 200 {
                pipe.write(PLANE_SURFLIVE, 0x200000);
            }
            line
        });
        assert!(confirmed);
        assert_eq!(lines.len(), 0);
    }

    #[test_case]
    fn laptop_1080p_plane_requires_matching_gop_and_live_address() {
        let bytes = 1920 * 1080 * 4;
        let fb = FramebufferInfo {
            buffer: unsafe {
                crate::framebuffer::FramebufferBuffer::new(0xc0000000usize as *mut u8, bytes)
                    .unwrap()
            },
            width: 1920,
            height: 1080,
            stride: 7680,
            bytes_per_pixel: 4,
            bgr: true,
        };
        let plane = Plane {
            control: ENABLE | XRGB8888,
            stride: 120,
            size: (1079 << 16) | 1919,
            offset: 0,
            surface: 0,
        };
        assert!(plane.validate(0xc0000000, &fb, bytes as u64, 0).unwrap());
        assert!(matches!(
            plane.validate(0xd0000000, &fb, bytes as u64, 0),
            Err(ProbeError::Address { .. })
        ));
        assert!(matches!(
            plane.validate(0xc0000000, &fb, bytes as u64, 4096),
            Err(ProbeError::Surface { .. })
        ));
    }

    #[test_case]
    fn dirty_streaming_copy_preserves_padding_and_unrelated_pixels() {
        let src = [0x88u8; 128];
        let mut dest = [0x55u32; 32];
        let buffer = unsafe { FramebufferBuffer::new(dest.as_mut_ptr().cast(), 128).unwrap() };
        let mut damage = Damage::default();
        damage.push((1, 1, 3, 1), (0, 0, 4, 2));
        assert_eq!(copy_rows(buffer, &src, 64, 4, &damage), 12);
        assert!(dest[..17].iter().all(|v| *v == 0x55));
        assert_eq!(&dest[17..20], &[0x88888888; 3]);
        assert!(dest[20..].iter().all(|v| *v == 0x55));
    }
}
