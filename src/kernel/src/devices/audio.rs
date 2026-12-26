//! Intel HD Audio playback. Immediate commands for codec setup, one cyclic
//! DMA stream serviced by the PIT. No codec interrupts or capture streams.
use crate::{drivers::bus::pci, mm, serial_println, sync::Mutex};
use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU8, Ordering};
use x86_64::VirtAddr;

const FORMAT: u16 = 0x11; // 48 kHz, 16 bits, two channels
const PAGE: usize = 4096;
const PAGES: usize = 16;
const SIZE: usize = PAGE * PAGES;
const TAG: u32 = 1 << 20;
static OUTPUT: Mutex<Option<Output>> = Mutex::new(None);
static VOLUME: AtomicU8 = AtomicU8::new(100);

pub(crate) fn volume() -> u8 {
    VOLUME.load(Ordering::Relaxed)
}

pub(crate) fn set_volume(percent: u8) {
    VOLUME.store(percent.min(100), Ordering::Relaxed);
}

// Canonical PCM WAV, mono 48 kHz, signed 16-bit. Leave time for host audio to drain.
const CONNECT: &[u8] = include_bytes!("usb-connect.wav");
const CUE_END: usize = CONNECT.len() + 9600 * 2;

#[derive(Clone, Copy)]
struct Registers(usize);

impl Registers {
    // All callers use naturally aligned offsets inside the mapped HDA BAR.
    fn read<T: Copy>(self, offset: usize) -> T {
        unsafe { read_volatile((self.0 + offset) as *const T) }
    }
    fn put<T>(self, offset: usize, value: T) {
        unsafe { write_volatile((self.0 + offset) as *mut T, value) }
    }
    fn wait(self, offset: usize, mask: u16, value: u16) -> Option<()> {
        for _ in 0..100_000 {
            if self.read::<u16>(offset) & mask == value {
                return Some(());
            }
            core::hint::spin_loop();
        }
        None
    }
    fn delay(self, micros: u32) -> Option<()> {
        let start = self.read::<u32>(0x30);
        for _ in 0..500_000 {
            if self.read::<u32>(0x30).wrapping_sub(start) >= micros * 24 {
                return Some(());
            }
            core::hint::spin_loop();
        }
        None
    }
}

struct Codec {
    regs: Registers,
    address: u32,
    group: u32,
}

impl Codec {
    fn verb(&self, node: u32, payload: u32) -> Option<u32> {
        let r = self.regs;
        r.wait(0x68, 1, 0)?;
        r.put(0x68, 2u16); // clear response valid
        r.put(0x60, self.address << 28 | node << 20 | payload);
        r.put(0x68, 1u16);
        r.wait(0x68, 3, 2)?;
        Some(r.read(0x64))
    }
    fn param(&self, node: u32, id: u32) -> Option<u32> {
        self.verb(node, 0xf0000 | id)
    }
    fn nodes(&self, parent: u32) -> Option<core::ops::Range<u32>> {
        let v = self.param(parent, 4)?;
        let first = (v >> 16) & 255;
        Some(first..(first + (v & 255)).min(128))
    }
    fn power(&self, node: u32) -> Option<()> {
        self.verb(node, 0x70500)?;
        for _ in 0..50 {
            if self.verb(node, 0xf0500)? & 0xf0 == 0 {
                return Some(());
            }
            self.regs.delay(100)?;
        }
        None
    }
    fn unmute(&self, node: u32, caps: u32, input: Option<u32>) -> Option<()> {
        let source = if caps & 8 != 0 { node } else { self.group };
        let (param, direction) = match input {
            Some(index) => (13, 0x4000 | ((index & 15) << 8)),
            None => (18, 0x8000),
        };
        let gain = self.param(source, param)? & 127; // 0 dB offset
        self.verb(node, 0x73000 | direction | gain)?;
        Some(())
    }
    // Walk upstream from an analog pin through selectors and mixers to a DAC.
    fn route(&self, node: u32, visited: u128, depth: usize) -> Option<u32> {
        if node == 0 || node >= 128 || depth > 8 || visited & (1 << node) != 0 {
            return None;
        }
        let caps = self.param(node, 9)?;
        let kind = (caps >> 20) & 15;
        if caps & 0x200 != 0 || !matches!(kind, 0 | 2 | 3 | 4) {
            return None;
        }
        if caps & 0x400 != 0 {
            self.power(node)?;
        }
        let dac = if kind == 0 {
            if caps & 1 == 0 {
                return None;
            }
            self.verb(node, 0x20000 | FORMAT as u32)?;
            self.verb(node, 0x70610)?;
            node
        } else {
            let list = self.param(node, 14)?;
            let bits = if list & 128 != 0 { 16 } else { 8 };
            let mut selected = None;
            let mut previous = 0;
            let mut index = 0;
            'links: for i in 0..list & 127 {
                let entry = self.verb(node, 0xf0200 | i)? & ((1 << bits) - 1);
                let end = entry & ((1 << (bits - 1)) - 1);
                if end >= 128 {
                    return None;
                }
                let start = if entry != end { previous + 1 } else { end };
                for child in start..=end {
                    if index >= 32 {
                        return None;
                    }
                    if let Some(dac) = self.route(child, visited | (1 << node), depth + 1) {
                        if kind != 2 && list & 127 > 1 {
                            self.verb(node, 0x70100 | index)?;
                        }
                        if caps & 2 != 0 {
                            self.unmute(node, caps, Some(index))?;
                        }
                        selected = Some(dac);
                        break 'links;
                    }
                    index += 1;
                }
                previous = end;
            }
            selected?
        };
        if caps & 4 != 0 {
            self.unmute(node, caps, None)?;
        }
        Some(dac)
    }
    fn configure(&mut self) -> Option<()> {
        let id = self.param(0, 0)?;
        for group in self.nodes(0)? {
            if self.param(group, 5)? & 255 != 1 {
                continue;
            }
            self.group = group;
            let subsystem = self.verb(group, 0xf2000)?;
            serial_println!("[HDA] codec={:08x} subsystem={:08x}", id, subsystem);
            let lenovo = id == 0x14f1510f && subsystem == 0x17aa3878;
            if lenovo {
                serial_println!("[HDA] Lenovo CX20751/2");
            }
            self.power(group)?;
            let nodes = self.nodes(group)?;
            // Conexant boards can gate the speaker amplifier through a
            // different pin from the one carrying the analog signal.
            if lenovo {
                for pin in nodes.clone() {
                    if self.param(pin, 9)? >> 20 & 15 == 4 && self.param(pin, 12)? & 0x10000 != 0 {
                        self.verb(pin, 0x70c02)?;
                    }
                }
            }
            // Prefer internal speakers, then line out and headphones.
            for device in [1, 0, 2] {
                for pin in nodes.clone() {
                    if self.param(pin, 9)? >> 20 & 15 != 4 {
                        continue;
                    }
                    let cfg = self.verb(pin, 0xf1c00)?;
                    let caps = self.param(pin, 12)?;
                    if cfg >> 30 == 1 || cfg >> 20 & 15 != device || caps & 16 == 0 {
                        continue;
                    }
                    let Some(dac) = self.route(pin, 0, 0) else {
                        continue;
                    };
                    self.verb(
                        pin,
                        if device == 2 && caps & 8 != 0 {
                            0x707c0
                        } else {
                            0x70740
                        },
                    )?;
                    if caps & 0x10000 != 0 {
                        self.verb(pin, 0x70c02)?;
                    } // external amplifier
                    serial_println!("[HDA] pin={:#x} DAC={:#x}", pin, dac);
                    return Some(());
                }
            }
        }
        None
    }
}

struct DmaPage(usize, u64);
impl DmaPage {
    fn new(wide: bool) -> Option<Self> {
        let ptr = unsafe { alloc_zeroed(page_layout()) };
        if ptr.is_null() {
            return None;
        }
        let mut page = Self(ptr as usize, 0);
        page.1 = mm::with_manager(|m| m.translate_addr(VirtAddr::new(ptr as u64)))
            .ok()??
            .as_u64();
        if !wide && page.1 > u32::MAX as u64 {
            return None;
        }
        Some(page)
    }
}
fn page_layout() -> Layout {
    Layout::from_size_align(PAGE, PAGE).unwrap()
}
impl Drop for DmaPage {
    fn drop(&mut self) {
        unsafe { dealloc(self.0 as *mut u8, page_layout()) }
    }
}

struct Output {
    controller: Registers,
    stream: Registers,
    bdl: DmaPage,
    pages: alloc::vec::Vec<DmaPage>,
    owner: u64,
    pending: alloc::collections::VecDeque<i16>,
    cue: usize,
    position: usize,
    queued: usize,
    running: bool,
    stalled: usize,
}

impl Output {
    fn probe(addr: pci::PciAddress) -> Option<Self> {
        if pci::read_config_word(addr, 0x0a) != 0x0403 {
            return None;
        }
        let bar = pci::bar_base(addr, 0)?;
        if bar == 0 || !pci::enable_memory_and_bus_master(addr) {
            return None;
        }
        let r = Registers(mm::map_mmio_page(bar).ok()?.as_u64() as usize);
        let caps = r.read::<u16>(0);
        if caps & 0xf000 == 0 || caps == 0xffff {
            return None;
        }
        r.put(0x20, 0u32);
        r.put(0x4c, 0u8);
        r.put(0x5c, 0u8);
        r.put(8, 0u32);
        r.wait(8, 1, 0)?;
        for _ in 0..20000 {
            core::hint::spin_loop();
        }
        r.put(8, 1u32);
        r.wait(8, 1, 1)?;
        r.delay(1000)?;
        let present = r.read::<u16>(0xe);
        serial_println!("[HDA] controller {:?} codecs={:#x}", addr, present);
        (0..15)
            .filter(|n| present & (1 << n) != 0)
            .find_map(|address| {
                Codec {
                    regs: r,
                    address,
                    group: 0,
                }
                .configure()
            })?;
        let stream = Registers(r.0 + 0x80 + ((caps as usize >> 8) & 15) * 32);
        let wide = caps & 1 != 0;
        let bdl = DmaPage::new(wide)?;
        let mut pages = alloc::vec::Vec::with_capacity(PAGES);
        for i in 0..PAGES {
            let page = DmaPage::new(wide)?;
            let entry = Registers(bdl.0 + i * 16);
            entry.put(0, page.1);
            entry.put(8, PAGE as u32);
            pages.push(page);
        }
        Some(Self {
            controller: r,
            stream,
            bdl,
            pages,
            owner: 0,
            pending: alloc::collections::VecDeque::with_capacity(SIZE / 2),
            cue: CUE_END,
            position: 0,
            queued: 0,
            running: false,
            stalled: 0,
        })
    }
    fn start(&mut self) -> Option<()> {
        let s = self.stream;
        s.put(0, 1u32);
        s.wait(0, 1, 1)?;
        s.put(0, TAG);
        s.wait(0, 1, 0)?;
        s.put(3, 0x1cu8);
        s.put(8, SIZE as u32);
        s.put(12, (PAGES - 1) as u16);
        s.put(18, FORMAT);
        s.put(24, self.bdl.1 as u32);
        s.put(28, (self.bdl.1 >> 32) as u32);
        core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
        s.put(0, TAG | 2);
        self.running = true;
        Some(())
    }
    fn stop(&mut self) {
        self.stream.put(0, TAG);
        self.running = false;
        self.owner = 0;
        self.queued = 0;
        self.position = 0;
        self.stalled = 0;
        self.pending.clear();
        self.cue = CUE_END;
    }
    // Keep only a few pages mixed ahead so a notification can join a
    // buffered song promptly. Both sources advance independently.
    fn fill(&mut self) {
        while self.queued < 3 * PAGE && (!self.pending.is_empty() || self.cue < CUE_END) {
            let idx = (self.position + self.queued) % SIZE;
            let dst = self.pages[idx / PAGE].0 as *mut i16;
            let frames = (PAGE - idx % PAGE) / 4;
            let gain = i32::from(volume());
            for frame in 0..frames {
                let mut sound = 0;
                if self.cue < CONNECT.len() {
                    sound = i16::from_le_bytes([CONNECT[self.cue], CONNECT[self.cue + 1]]);
                }
                if self.cue < CUE_END {
                    self.cue += 2;
                }
                for channel in 0..2 {
                    let music = self.pending.pop_front().unwrap_or(0);
                    unsafe {
                        dst.add(idx % PAGE / 2 + frame * 2 + channel)
                            .write((i32::from(music.saturating_add(sound)) * gain / 100) as i16);
                    }
                }
            }
            self.queued += frames * 4;
            // Silence beyond the tail in case the next tick arrives late.
            unsafe {
                core::ptr::write_bytes(self.pages[(idx / PAGE + 1) % PAGES].0 as *mut u8, 0, PAGE);
            }
        }
    }
    fn poll(&mut self) {
        if !self.running {
            self.fill();
            if self.queued > 0 && self.start().is_none() {
                self.stop();
            }
            return;
        }
        let pos = self.stream.read::<u32>(4) as usize % SIZE & !3;
        let played = (SIZE + pos - self.position) % SIZE;
        self.stalled = if played == 0 { self.stalled + 1 } else { 0 };
        if self.stalled >= 50 || self.stream.read::<u8>(3) & 0x18 != 0 {
            self.stop();
        } else {
            self.position = pos;
            self.queued = self.queued.saturating_sub(played);
            self.fill();
            if self.queued == 0 {
                self.stop();
            }
        }
    }
}

pub fn initialize() {
    let output = pci::find_device(Output::probe);
    serial_println!("[HDA] playback ready={}", output.is_some());
    *OUTPUT.lock() = output;
}

/// HDA WALLCLK runs at 24 MHz even when the playback stream is idle.
pub(crate) fn wall_clock() -> Option<u32> {
    OUTPUT.lock().as_ref().map(|out| out.controller.read(0x30))
}

pub(crate) fn tick() {
    if let Some(out) = OUTPUT.lock().as_mut() {
        out.poll();
    }
}

pub(crate) fn usb_connected() {
    if let Some(out) = OUTPUT.lock().as_mut() {
        out.cue = 44;
    }
}

pub(crate) fn write(owner: u64, data: &[u8]) -> Option<u64> {
    let mut guard = OUTPUT.lock();
    let out = guard.as_mut()?;
    if out.owner != 0 && out.owner != owner && (!out.pending.is_empty() || out.queued != 0) {
        return None;
    }
    if data.is_empty() {
        out.pending.clear();
        out.owner = 0;
        if out.cue == CUE_END {
            out.stop();
        }
        return Some(0);
    }
    if out.pending.len() * 2 + data.len() > SIZE - 5 * PAGE {
        return Some(0);
    }
    out.owner = owner;
    out.pending.extend(
        data.chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]])),
    );
    Some(data.len() as u64)
}
