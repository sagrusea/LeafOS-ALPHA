use crate::sync::Mutex;
use core::sync::atomic::{AtomicBool, Ordering};

static REQUEST: AtomicBool = AtomicBool::new(false);
static COUNTERS: Mutex<Counters> = Mutex::new(Counters::new());

#[derive(Clone, Copy, Default)]
pub(super) struct Counters {
    pub frames: u64,
    pub completed: u64,
    pub pending: bool,
    pub coalesced: u64,
    pub missed: u64,
    pub timeouts: u64,
    pub bytes: u64,
    pub draw: u64,
    pub copy: u64,
    pub flip: u64,
    pub submit: u64,
    pub fills: u64,
    pub copies: u64,
    pub blt_timeouts: u64,
    pub blt_time: u64,
}
impl Counters {
    const fn new() -> Self {
        Self {
            frames: 0,
            completed: 0,
            pending: false,
            coalesced: 0,
            missed: 0,
            timeouts: 0,
            bytes: 0,
            draw: 0,
            copy: 0,
            flip: 0,
            submit: 0,
            fills: 0,
            copies: 0,
            blt_timeouts: 0,
            blt_time: 0,
        }
    }
}
pub(crate) fn request_dump() {
    REQUEST.store(true, Ordering::Release);
}
pub(crate) fn take_request() -> bool {
    REQUEST.swap(false, Ordering::AcqRel)
}
pub(crate) fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}
pub(crate) fn draw(start: u64) {
    COUNTERS.lock().draw = tsc().wrapping_sub(start);
}
pub(crate) fn single(start: u64, bytes: u64) {
    let elapsed = tsc().wrapping_sub(start);
    let mut c = COUNTERS.lock();
    c.frames += 1;
    c.copy = elapsed;
    c.bytes = bytes;
}

pub(super) fn update(f: impl FnOnce(&mut Counters)) {
    f(&mut COUNTERS.lock())
}

pub(crate) fn dump() {
    let c = *COUNTERS.lock();
    crate::serial_println!(
        "[GPU] frames={} flip_pending={} completed={} coalesced={} vblank_misses={} flip_timeouts={}",
        c.frames,
        c.pending as u8,
        c.completed,
        c.coalesced,
        c.missed,
        c.timeouts
    );
    // Display observed latch latency, including the service polling interval.
    // Keep raw timestamps when CPUID cannot supply a TSC frequency.
    let max = core::arch::x86_64::__cpuid(0).eax;
    let mhz = if max >= 0x15 {
        let c = core::arch::x86_64::__cpuid(0x15);
        let crystal = if c.ecx == 0 { 24_000_000 } else { c.ecx }; // KBL-U
        (crystal as u64 * c.ebx as u64)
            .checked_div(c.eax as u64)
            .unwrap_or(0)
            / 1_000_000
    } else {
        0
    };
    let unit = if mhz != 0 { "us" } else { "TSC" };
    let time = |v: u64| v / mhz.max(1);
    crate::serial_println!(
        "[GPU] latest Intel timings ({}) draw={} copy={} post={} flip_observed={} CPU bytes={} BLT fills={} copies={} timeouts={} blt_observed={}",
        unit,
        time(c.draw),
        time(c.copy),
        time(c.submit),
        time(c.flip),
        c.bytes,
        c.fills,
        c.copies,
        c.blt_timeouts,
        time(c.blt_time)
    );
}
