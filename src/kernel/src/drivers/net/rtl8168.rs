//! Realtek RTL8168/8111 PCIe Ethernet (10ec:8168), polled, one normal TX
//! queue and one RX queue. The stack computes all checksums in software.
use crate::devices::net::{MAX_FRAME_SIZE, NetDevice, TransmitError};
use crate::drivers::bus::pci::{self, PciAddress};
use crate::{mm, serial_println, sync::Mutex, timer};
use alloc::{alloc::alloc, boxed::Box};
use core::alloc::Layout;
use core::mem::MaybeUninit;
use core::ptr::{addr_of_mut, copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};
use x86_64::VirtAddr;

const PCI_ID: u32 = 0x8168_10ec;
const SLOTS: usize = 32;
const BUFFER: usize = 2048;
const OWN: u32 = 1 << 31;
const END: u32 = 1 << 30;
const SINGLE: u32 = (1 << 29) | (1 << 28);
const RX_ERRORS: u32 = (1 << 22) | (1 << 21) | (1 << 20) | (1 << 19);
const FCS: usize = 4;
const RX_FAILURE_LIMIT: u8 = 4;
const MAX_RX_RECOVERIES: u8 = 2;

const TX_BASE: usize = 0x20;
const COMMAND: usize = 0x37;
const TX_POLL: usize = 0x38;
const IRQ_MASK: usize = 0x3c;
const IRQ_STATUS: usize = 0x3e;
const RX_OK: u16 = 0x0001;
const RX_ERROR: u16 = 0x0002;
const TX_OK: u16 = 0x0004;
const TX_ERROR: u16 = 0x0008;
const RX_OVERFLOW: u16 = 0x0050;
const TX_CONFIG: usize = 0x40;
const RX_CONFIG: usize = 0x44;
const CFG_LOCK: usize = 0x50;
const CONFIG2: usize = 0x53;
const CONFIG5: usize = 0x56;
const PHY_ACCESS: usize = 0x60;
const PHY_STATUS: usize = 0x6c;
const POWER: usize = 0x6f;
const ERI_DATA: usize = 0x70;
const ERI_ACCESS: usize = 0x74;
const MAC_OCP: usize = 0xb0;
const PHY_OCP: usize = 0xb8;
const DLL_POWER: usize = 0xd0;
const MCU: usize = 0xd3;
const RX_MAX: usize = 0xda;
const CPLUS: usize = 0xe0;
const MITIGATION: usize = 0xe2;
const RX_BASE: usize = 0xe4;
const TX_MAX: usize = 0xec;
const MISC: usize = 0xf0;
const RX_GATE: u32 = 1 << 19;
const RESET: u8 = 0x10;
const TX_RX_ENABLE: u8 = 0x0c;
const LINK: u8 = 0x02;

#[derive(Debug, Copy, Clone)]
pub enum Error {
    AlreadyClaimed,
    PciPower,
    PciCommand,
    MissingBar,
    Mapping,
    NoDevice,
    InvalidMac,
    ResetTimeout,
    PhyTimeout,
    PhyResetTimeout,
    PhyNotReady,
    EriTimeout,
    DmaMemory,
    DmaAddress,
    EnableFailed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Chip {
    B,
    C,
    D,
    E,
    EvlOrF,
    GOrLater,
    H,
}

impl Chip {
    // The PCI device ID is shared across MAC generations. Use the silicon ID
    // in TxConfig, ignoring the inter-frame gap and stepping bits.
    fn identify(xid: u16) -> Self {
        // RTL8168H/8111H (typically PCI rev 15) and RTL8168M share the
        // same PHY. Ignore the TxConfig version bit outside the XID mask.
        if matches!(xid & 0x7cf, 0x541 | 0x6c0) {
            return Self::H;
        }
        match xid & 0x7c8 {
            0x300 | 0x380 => Self::B,
            0x3c0 | 0x3c8 => Self::C,
            0x280 | 0x288 => Self::D,
            0x2c8 | 0x480 | 0x488 => Self::EvlOrF,
            0x4c0 | 0x4c8 | 0x500 | 0x508 | 0x540 | 0x548 | 0x5c8 | 0x6c0 => Self::GOrLater,
            _ => Self::E,
        }
    }

    fn has_ocp(self) -> bool {
        matches!(self, Self::GOrLater | Self::H)
    }

    fn auto_fifo(self) -> bool {
        self == Self::EvlOrF || self.has_ocp()
    }

    fn rx_config(self) -> u32 {
        let fifo = match self {
            Self::B => 7 << 13,
            Self::C | Self::EvlOrF => (1 << 15) | (1 << 14),
            Self::D | Self::E => 1 << 15,
            Self::GOrLater | Self::H => (1 << 15) | (1 << 14) | (1 << 11),
        };
        // Unlimited DMA burst, physical address match and broadcasts only.
        fifo | (7 << 8) | 0x0a
    }
}

// Only constructed for the first 256 bytes of a mapped memory BAR.
struct Registers(*mut u8);

impl Registers {
    fn read8(&self, reg: usize) -> u8 {
        unsafe { read_volatile(self.0.add(reg)) }
    }
    fn read16(&self, reg: usize) -> u16 {
        unsafe { read_volatile(self.0.add(reg).cast()) }
    }
    fn read32(&self, reg: usize) -> u32 {
        unsafe { read_volatile(self.0.add(reg).cast()) }
    }
    fn write8(&self, reg: usize, value: u8) {
        unsafe { write_volatile(self.0.add(reg), value) }
    }
    fn write16(&self, reg: usize, value: u16) {
        unsafe { write_volatile(self.0.add(reg).cast(), value) }
    }
    fn write32(&self, reg: usize, value: u32) {
        unsafe { write_volatile(self.0.add(reg).cast(), value) }
    }

    fn mask_interrupts(&self) {
        self.write16(IRQ_MASK, 0);
        self.write16(IRQ_STATUS, u16::MAX);
    }

    fn read_eri(&self, offset: u32) -> Option<u32> {
        // EXGMAC, all four byte lanes. Bit 31 is set when the read completes.
        self.write32(ERI_ACCESS, 0xf000 | offset);
        wait_until(2, || self.read32(ERI_ACCESS) & (1 << 31) != 0).then(|| self.read32(ERI_DATA))
    }

    fn write_eri(&self, offset: u32, lanes: u32, data: u32) -> Result<(), Error> {
        self.write32(ERI_DATA, data);
        self.write32(ERI_ACCESS, (1 << 31) | (lanes << 12) | offset);
        if !wait_until(2, || self.read32(ERI_ACCESS) & (1 << 31) == 0) {
            return Err(Error::EriTimeout);
        }
        Ok(())
    }

    // RTL8168H power and EXGMAC register definitions follow the r8169
    // RTL_GIGA_MAC_VER_46 hardware setup. Keep these writes off other parts.
    fn wake_h(&self) {
        self.write8(CFG_LOCK, 0xc0);
        self.write8(CONFIG2, self.read8(CONFIG2) & !0x80); // CLKREQ
        self.write8(CONFIG5, self.read8(CONFIG5) & !1); // MAC ASPM
        self.write8(POWER, self.read8(POWER) | 0xc0);
        self.write8(DLL_POWER, self.read8(DLL_POWER) & !0xc0);
        self.write8(MISC + 2, self.read8(MISC + 2) & !0x40);
        self.write8(CFG_LOCK, 0);
        self.read8(COMMAND);
    }

    fn prepare_h_mac(&self) -> Result<(), Error> {
        // Initialize both FIFO partitions before turning on automatic sizing.
        self.write_eri(0xc8, 15, (8 << 16) | 2)?;
        self.write_eri(0xe8, 15, (16 << 16) | 6)?;
        self.write_eri(0xcc, 1, 0x38)?;
        self.write_eri(0xd0, 1, 0x48)?;
        // Pulse the receive filter reset and enable the H filter paths.
        let filter = self.read_eri(0xdc).ok_or(Error::EriTimeout)?;
        self.write_eri(0xdc, 1, filter & !1)?;
        self.write_eri(0xdc, 1, filter | 0x1d)?;
        self.write_eri(0x5f0, 3, 0x4f87)?;
        self.write_eri(0xc0, 3, 0)?;
        self.write_eri(0xb8, 3, 0)?;
        // This driver doesn't negotiate energy-efficient Ethernet.
        let eee = self.read_eri(0x1b0).ok_or(Error::EriTimeout)?;
        self.write_eri(0x1b0, 3, eee & !0x1003)?;

        // RTL8168H MAC timing and FIFO startup (r8169 MAC version 46).
        // Derive the 1 ms clock count from this PHY's oscillator calibration.
        // An unavailable calibration must not replace the power-on default.
        if let Ok(sample) = self.read_ocp(0xc426)
            && let Some(count) = Self::h_timer_count(sample)
        {
            self.modify_mac(0xd412, 0x0fff, count);
        }
        self.modify_mac(0xe056, 0x00f0, 0);
        self.modify_mac(0xe052, 0x6000, 0x8008);
        self.modify_mac(0xe0d6, 0x01ff, 0x017f);
        self.modify_mac(0xd420, 0x0fff, 0x047f);
        self.write_mac(0xe63e, 1);
        self.write_mac(0xe63e, 0);
        self.write_mac(0xc094, 0);
        self.write_mac(0xc09e, 0);
        Ok(())
    }

    fn h_timer_count(sample: u16) -> Option<u16> {
        let cycles = u32::from(sample & 0x3fff);
        if sample == u16::MAX || cycles == 0 {
            return None;
        }
        Some(((16_000_000 / cycles) & 0xfff) as u16)
    }

    fn station_address(&self, chip: Chip) -> Result<[u8; 6], Error> {
        let valid = |mac: &[u8; 6]| *mac != [0; 6] && mac[0] & 1 == 0;
        let active = core::array::from_fn(|i| self.read8(i));
        if chip != Chip::H && valid(&active) {
            return Ok(active);
        }
        // On H prefer the permanent address in EXGMAC. Always re-latch
        // the unicast address after a packet filter reset.
        let mut mac = active;
        if chip.auto_fifo()
            && let Some(low) = self.read_eri(0xe0)
            && let Some(high) = self.read_eri(0xe4)
            && high != u32::MAX
        {
            let mut factory = [0; 6];
            factory[..4].copy_from_slice(&low.to_le_bytes());
            factory[4..].copy_from_slice(&(high as u16).to_le_bytes());
            if valid(&factory) {
                mac = factory;
            }
        }
        if !valid(&mac) {
            return Err(Error::InvalidMac);
        }
        let low = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
        let high = u16::from_le_bytes([mac[4], mac[5]]);
        self.write8(CFG_LOCK, 0xc0);
        self.write32(4, u32::from(high));
        self.read8(COMMAND);
        self.write32(0, low);
        self.write8(CFG_LOCK, 0);
        if self.read32(0) != low || self.read16(4) != high {
            return Err(Error::InvalidMac);
        }
        Ok(mac)
    }

    fn write_mac(&self, reg: u16, value: u16) {
        self.write32(
            MAC_OCP,
            (1 << 31) | (u32::from(reg) << 15) | u32::from(value),
        );
    }

    fn modify_mac(&self, reg: u16, clear: u16, set: u16) {
        self.write32(MAC_OCP, u32::from(reg) << 15);
        let old = self.read32(MAC_OCP) as u16;
        self.write_mac(reg, (old & !clear) | set);
    }

    fn update_fifo(&self, clear: u16, set: u16) {
        // The shared FIFO belongs to the management engine in OOB mode.
        self.modify_mac(0xe8de, clear, set);
        // Not all revisions report link-list ready. Allow it time to settle.
        wait_until(2, || self.read8(MCU) & 2 != 0);
    }

    fn reset(&self, chip: Chip) -> Result<(), Error> {
        self.mask_interrupts();
        if chip.has_ocp() {
            self.write32(MISC, self.read32(MISC) | RX_GATE);
            self.write8(COMMAND, 0);
            timer::sleep_ticks(2);
            self.write8(MCU, self.read8(MCU) & !0x80);
            self.update_fifo(1 << 14, 0);
            self.update_fifo(0, 1 << 15);
        }
        self.write8(COMMAND, RESET);
        if !wait_until(10, || self.read8(COMMAND) & RESET == 0) {
            return Err(Error::ResetTimeout);
        }
        self.mask_interrupts();
        if chip == Chip::E || chip.auto_fifo() {
            // A warm reboot can leave the PHY's receive path gated.
            self.write32(MISC, self.read32(MISC) & !RX_GATE);
        }
        Ok(())
    }

    fn write_phy(&self, chip: Chip, register: u32, value: u16) -> Result<(), Error> {
        if chip.has_ocp() {
            return self.write_ocp(0xa400 + 2 * register, value);
        }
        self.write32(PHY_ACCESS, (1 << 31) | (register << 16) | u32::from(value));
        if !wait_until(2, || self.read32(PHY_ACCESS) & (1 << 31) == 0) {
            return Err(Error::PhyTimeout);
        }
        Ok(())
    }

    fn write_ocp(&self, address: u32, value: u16) -> Result<(), Error> {
        self.write32(PHY_OCP, (1 << 31) | (address << 15) | u32::from(value));
        if !wait_until(2, || self.read32(PHY_OCP) & (1 << 31) == 0) {
            return Err(Error::PhyTimeout);
        }
        Ok(())
    }

    fn read_ocp(&self, address: u32) -> Result<u16, Error> {
        self.write32(PHY_OCP, address << 15);
        if !wait_until(2, || self.read32(PHY_OCP) & (1 << 31) != 0) {
            return Err(Error::PhyTimeout);
        }
        Ok(self.read32(PHY_OCP) as u16)
    }

    fn reset_h_phy(&self) -> Result<(), Error> {
        // Standard MII register zero is at OCP 0xa400. Reset even on a
        // warm boot, then allow up to half a second for BMCR_RESET to clear.
        self.write_phy(Chip::H, 0, 0x9000)?;
        for _ in 0..50 {
            timer::sleep_ticks(1);
            if self.read_ocp(0xa400)? & 0x8000 == 0 {
                // Vendor page 0xa44 reg 0x11 and page 0xa43 reg 0x10.
                // Keep 10BASE-T enabled and disable pulse frequency mode,
                // PLL shutdown and automatic link-down power saving.
                // Clear EEE advertisement for 100/1000BASE-T on page
                // 0xa5d reg 0x10 before restarting autonegotiation.
                for (address, clear, set) in [(0xa442, 0x80, 0x800), (0xa430, 5, 0), (0xa5d0, 6, 0)]
                {
                    let value = self.read_ocp(address)?;
                    if value == u16::MAX {
                        return Err(Error::PhyNotReady);
                    }
                    self.write_ocp(address, (value & !clear) | set)?;
                }
                return Ok(());
            }
        }
        Err(Error::PhyResetTimeout)
    }

    fn start_phy(&self, chip: Chip) -> Result<(), Error> {
        if chip == Chip::H {
            self.wake_h();
            timer::sleep_ticks(2);
            self.reset_h_phy()?;
        } else if !matches!(chip, Chip::B | Chip::C) {
            self.write8(POWER, self.read8(POWER) | 0xc0);
        }
        if chip != Chip::H && self.read8(PHY_STATUS) & LINK != 0 {
            return Ok(());
        }
        if !chip.has_ocp() {
            self.write_phy(chip, 0x1f, 0)?; // standard MII register page
        }
        // Advertise 10/100 half and full duplex and 1000BASE-T full duplex.
        self.write_phy(chip, 4, 0x01e1)?;
        self.write_phy(chip, 9, 0x0200)?;
        // Clear isolation/power-down and restart autonegotiation asynchronously.
        self.write_phy(chip, 0, 0x1200)?;
        if chip == Chip::H {
            let control = self.read_ocp(0xa400)?;
            serial_println!("[NET] RTL8168H PHY control={:04x}", control);
            if control & 0x9c00 != 0x1000 {
                return Err(Error::PhyNotReady);
            }
        }
        Ok(())
    }

    fn configure(&self, chip: Chip, rx: u64, tx: u64) {
        let auto_fifo = chip.auto_fifo();
        self.write8(CFG_LOCK, 0xc0);
        // Keep normal mode and interrupt timing only. Discard inherited
        // offloads, debug and forced flow-control settings.
        self.write16(CPLUS, self.read16(CPLUS) & 0x2003);
        self.write16(MITIGATION, 0);
        self.write16(RX_MAX, (MAX_FRAME_SIZE + FCS + 1) as u16);
        self.write8(TX_MAX, if auto_fifo { 0x27 } else { 0x3f });
        for (reg, address) in [(TX_BASE, tx), (RX_BASE, rx)] {
            // The low write latches the high half.
            self.write32(reg + 4, (address >> 32) as u32);
            self.write32(reg, address as u32);
        }
        self.write8(CFG_LOCK, 0);
        self.read8(COMMAND); // flush posted PCI writes
    }

    fn enable(&self, chip: Chip) -> Result<(), Error> {
        self.write8(COMMAND, TX_RX_ENABLE);
        self.write32(RX_CONFIG, chip.rx_config());
        let auto_fifo = chip.auto_fifo();
        self.write32(
            TX_CONFIG,
            (3 << 24) | (7 << 8) | (u32::from(auto_fifo) << 7),
        );
        if self.read8(COMMAND) & (RESET | TX_RX_ENABLE) != TX_RX_ENABLE {
            return Err(Error::EnableFailed);
        }
        Ok(())
    }
}

// Both a PIT deadline and a finite iteration budget protect the boot path.
fn wait_until(ticks: u64, ready: impl Fn() -> bool) -> bool {
    let start = timer::ticks();
    for _ in 0..1_000_000 {
        if ready() {
            return true;
        }
        if timer::ticks().wrapping_sub(start) >= ticks {
            break;
        }
        core::hint::spin_loop();
    }
    false
}

#[repr(C)]
struct Descriptor {
    status: u32,
    options: u32,
    address: u64,
}

// The descriptor array occupies one page. Give each packet its own page,
// independently translated, even though we only advertise BUFFER bytes.
#[repr(C, align(4096))]
struct Descriptors([Descriptor; SLOTS]);

#[repr(C)]
struct Ring {
    descriptors: Descriptors,
    buffers: [[u8; 4096]; SLOTS],
}

const _: () = assert!(
    size_of::<Descriptor>() == 16
        && size_of::<Descriptors>() == 4096
        && BUFFER <= 4096
        && BUFFER >= MAX_FRAME_SIZE + FCS
);

static CLAIMED: AtomicBool = AtomicBool::new(false);

impl Ring {
    // Use allocator-backed RAM instead of the firmware-loaded kernel image.
    // Never construct a ring by value on the boot stack.
    fn allocate() -> Result<Box<MaybeUninit<Self>>, Error> {
        let ptr = unsafe { alloc(Layout::new::<Self>()) }.cast::<MaybeUninit<Self>>();
        if ptr.is_null() {
            return Err(Error::DmaMemory);
        }
        // Queue::prepare initializes all bytes while bus mastering is off.
        Ok(unsafe { Box::from_raw(ptr) })
    }
}

fn physical(ptr: *const u8) -> Result<u64, Error> {
    mm::with_manager(|manager| manager.translate_addr(VirtAddr::new(ptr as u64)))
        .ok()
        .flatten()
        .map(|addr| addr.as_u64())
        .ok_or(Error::DmaAddress)
}

struct Queue {
    ring: *mut Ring,
    index: usize,
    retry_header: bool,
    // Keep a CPU-only copy. The device owns the entire live descriptor
    // between submission and completion, including the address field.
    addresses: [u64; SLOTS],
    cache_line: usize,
}

impl Queue {
    // Caller owns the page-aligned ring and DMA is stopped.
    unsafe fn prepare(ring: *mut Ring, receive: bool) -> Result<(Self, u64), Error> {
        let base = physical(ring.cast())?;
        let cpu = core::arch::x86_64::__cpuid(1);
        let line = ((cpu.ebx >> 8) & 0xff) as usize * 8;
        let cache_line = if cpu.edx & (1 << 19) != 0 && line.is_power_of_two() && line <= BUFFER {
            line
        } else {
            0
        };
        let mut queue = Self {
            ring,
            index: 0,
            retry_header: false,
            addresses: [0; SLOTS],
            cache_line,
        };
        unsafe {
            write_bytes(ring, 0, 1);
            for index in 0..SLOTS {
                let buffer = addr_of_mut!((*ring).buffers[index]);
                queue.addresses[index] = physical(buffer.cast())?;
                queue.index = index;
                if receive {
                    // Retire cached zeroes before the NIC can fill the buffer.
                    queue.sync_buffer(BUFFER);
                    queue.post_rx();
                }
            }
        }
        queue.index = 0;
        fence(Ordering::SeqCst);
        Ok((queue, base))
    }

    // Packet buffers have private, aligned cache lines. Never flush a
    // descriptor line here: adjacent descriptors can still belong to DMA.
    // Only call while the CPU owns this packet buffer.
    fn sync_buffer(&self, len: usize) {
        debug_assert!(len <= BUFFER);
        if self.cache_line != 0 {
            let ptr = self.buffer();
            for offset in (0..len).step_by(self.cache_line) {
                unsafe { core::arch::x86_64::_mm_clflush(ptr.add(offset)) };
            }
            fence(Ordering::SeqCst);
        }
    }

    fn end_flag(index: usize) -> u32 {
        if index == SLOTS - 1 { END } else { 0 }
    }

    fn descriptor(&self) -> *mut Descriptor {
        unsafe { addr_of_mut!((*self.ring).descriptors.0[self.index]) }
    }

    fn buffer(&self) -> *mut u8 {
        unsafe { addr_of_mut!((*self.ring).buffers[self.index]).cast() }
    }

    // A multicast source cannot occur in a valid Ethernet frame. Replace
    // the previous header before every handoff so an untouched buffer can
    // never deliver an old packet again after the ring wraps.
    const MARKER: [u8; 14] = *b"LeafOS\xffRX-DMA!";

    fn post_rx(&mut self) {
        unsafe { copy_nonoverlapping(Self::MARKER.as_ptr(), self.buffer(), Self::MARKER.len()) };
        self.sync_buffer(Self::MARKER.len());
        self.submit(BUFFER as u32);
    }

    fn ready(&mut self, scan: bool) -> Option<u32> {
        // A latched RX event with the head still device-owned can otherwise
        // leave later completions stranded indefinitely. Inspect only OWN
        // until we find a returned slot. Never rearm a skipped descriptor.
        let count = if scan { SLOTS } else { 1 };
        for offset in 0..count {
            let slot = (self.index + offset) % SLOTS;
            let status =
                unsafe { read_volatile(addr_of_mut!((*self.ring).descriptors.0[slot].status)) };
            if status & OWN == 0 {
                fence(Ordering::Acquire);
                self.index = slot;
                return Some(status);
            }
        }
        None
    }

    fn submit(&mut self, flags: u32) {
        let descriptor = self.descriptor();
        let status = OWN | Self::end_flag(self.index) | flags;
        unsafe {
            write_volatile(
                addr_of_mut!((*descriptor).address),
                self.addresses[self.index],
            );
            write_volatile(addr_of_mut!((*descriptor).options), 0);
            // Publish all fields before ownership, including on ring wrap.
            fence(Ordering::SeqCst);
            write_volatile(addr_of_mut!((*descriptor).status), status);
        }
        self.index = (self.index + 1) % SLOTS;
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Diagnostics {
    pub revision: u8,
    pub xid: u16,
    pub phy: u8,
    pub sent: u32,
    pub completed: u32,
    pub received: u32,
    pub dropped: u32,
    pub tx_ok: u32,
    pub tx_error: u32,
    pub overflow: u32,
    pub rx_ok: u32,
    pub rx_error: u32,
    pub wraps: u32,
    pub bad_addr: u32,
    pub empty: u32,
    pub untouched: u32,
    pub late: u32,
    pub gaps: u32,
    pub ipv6: u32,
    pub other_type: Option<u16>,
    pub loopback: Option<Loopback>,
    pub recoveries: u8,
    pub recovery_error: Option<Error>,
    activation_tick: Option<u64>,
    pub first_link_ms: Option<u64>,
    pub recovery_ms: u64,
    lost_carrier_tick: Option<u64>,
    pub last_outage_ms: Option<u64>,
}

impl Diagnostics {
    // On this stepping the first activation can return ownership without
    // writing the packet. Even a failed loopback followed by a full second
    // activation has produced a working receive path on physical hardware.
    fn needs_rx_restart(&self) -> bool {
        self.revision == 0x15 && self.xid == 0x541
    }

    fn after_reset(&self, now: u64) -> Self {
        // Ring cursors and TX completion counters must start together.
        Self {
            revision: self.revision,
            xid: self.xid,
            loopback: self.loopback,
            recoveries: self.recoveries,
            // The initial loopback reset belongs to startup. Later resets
            // are timed separately through the return of carrier.
            activation_tick: Some(self.activation_tick.unwrap_or(now)),
            first_link_ms: self.first_link_ms,
            recovery_ms: self.recovery_ms,
            last_outage_ms: self.last_outage_ms,
            ..Self::default()
        }
    }

    fn record_link(&mut self, now: u64) {
        // A down-to-up interval includes the time spent unplugged. Keep
        // this separate from boot and driver-initiated resets.
        if let Some(start) = self.lost_carrier_tick.take() {
            self.last_outage_ms =
                Some(now.saturating_sub(start).saturating_mul(1000) / timer::TICKS_PER_SECOND);
        }
        let Some(start) = self.activation_tick.take() else {
            return;
        };
        let ms = now.saturating_sub(start).saturating_mul(1000) / timer::TICKS_PER_SECOND;
        if self.first_link_ms.is_none() {
            self.first_link_ms = Some(ms);
        } else {
            self.recovery_ms = self.recovery_ms.saturating_add(ms);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Loopback {
    pub matched: usize,
    pub result: &'static str,
}

pub(super) const TEST_FRAMES: usize = SLOTS * 2 + 1;

static DIAGNOSTICS: Mutex<Option<Diagnostics>> = Mutex::new(None);

pub(super) fn diagnostics() -> Diagnostics {
    DIAGNOSTICS.lock().unwrap_or_default()
}

pub struct Rtl8168 {
    address: PciAddress,
    regs: Registers,
    mac: [u8; 6],
    rx: Queue,
    tx: Queue,
    carrier: Option<bool>,
    scan_rx: bool,
    missing_payloads: u8,
    stats: Diagnostics,
}

// The service has exclusive ownership. Kernel MMIO and pinned DMA mappings
// remain valid when the scheduler migrates the task to another CPU.
unsafe impl Send for Rtl8168 {}

impl Rtl8168 {
    fn restart(&mut self) -> Result<(), Error> {
        // Stop both engines and confirm bus mastering is off. start_adapter
        // waits for reset completion before touching either pinned ring.
        self.regs.write8(COMMAND, 0);
        self.regs.read8(COMMAND);
        let command = pci::read_config_word(self.address, 4) & !4;
        pci::write_config_word(self.address, 4, command);
        if pci::read_config_word(self.address, 4) & 6 != 2 {
            return Err(Error::PciCommand);
        }
        let stats = self.stats.after_reset(timer::ticks());
        *DIAGNOSTICS.lock() = Some(stats);
        *self = start_adapter(
            self.address,
            command,
            Registers(self.regs.0),
            Chip::identify(stats.xid),
            stats,
            Some(self),
        )?;
        Ok(())
    }

    /// Exercise both DMA directions without a DHCP server. The caller resets
    /// the NIC before normal use.
    fn loopback(&mut self, emulate: impl FnMut(&mut Self)) -> Loopback {
        const MODE: u32 = 3 << 17;
        const LOCAL: u32 = 1 << 17;
        let original = self.regs.read32(TX_CONFIG) & !MODE;
        self.regs.write32(TX_CONFIG, original | LOCAL);
        let mut outcome = Loopback {
            matched: 0,
            result: "unsupported",
        };
        if self.regs.read32(TX_CONFIG) & MODE == LOCAL {
            outcome = self.check_frames(emulate);
        }
        self.regs.write32(TX_CONFIG, original);
        self.regs.read32(TX_CONFIG);
        outcome
    }

    fn check_frames(&mut self, mut emulate: impl FnMut(&mut Self)) -> Loopback {
        // Same size as the DHCP Discover. Private experimental EtherType,
        // source and destination both local. Verify every byte and sequence.
        let mut sent = [0u8; 342];
        sent[..6].copy_from_slice(&self.mac);
        sent[6..12].copy_from_slice(&self.mac);
        sent[12..14].copy_from_slice(&[0x88, 0xb5]);
        let mut received = [0u8; MAX_FRAME_SIZE];
        let start = timer::ticks();
        for matched in 0..TEST_FRAMES {
            sent[14..].fill(matched as u8 + 1);
            if self.transmit(&sent).is_err() {
                return Loopback {
                    matched,
                    result: "tx busy",
                };
            }
            emulate(self);
            let mut reason = "no rx";
            let mut success = false;
            let deadline = timer::ticks();
            for _ in 0..500_000 {
                if let Some(len) = self.receive(&mut received) {
                    if received[..len] == sent {
                        success = true;
                        break;
                    }
                    reason = "mismatch";
                }
                if self.stats.bad_addr != 0 || self.stats.empty != 0 || self.stats.untouched != 0 {
                    reason = "bad DMA";
                    break;
                }
                if timer::ticks().wrapping_sub(deadline) >= 5
                    || timer::ticks().wrapping_sub(start) >= timer::TICKS_PER_SECOND
                {
                    break;
                }
                core::hint::spin_loop();
            }
            if !success {
                self.reclaim_tx();
                if self.stats.sent != self.stats.completed {
                    reason = "tx timeout";
                }
                return Loopback {
                    matched,
                    result: reason,
                };
            }
        }
        Loopback {
            matched: TEST_FRAMES,
            result: "ok",
        }
    }

    fn reclaim_tx(&mut self) {
        // Only count descriptors actually returned by the NIC. The counters
        // wrap at a multiple of the ring size, so the slot stays aligned.
        while self.stats.completed != self.stats.sent {
            let slot = self.stats.completed as usize % SLOTS;
            let flags =
                unsafe { read_volatile(addr_of_mut!((*self.tx.ring).descriptors.0[slot].status)) };
            if flags & OWN != 0 {
                break;
            }
            fence(Ordering::Acquire);
            self.stats.completed = self.stats.completed.wrapping_add(1);
        }
    }
}

impl NetDevice for Rtl8168 {
    fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    fn rx_recovery_pending(&self) -> bool {
        self.stats.needs_rx_restart()
            && self.stats.recovery_error.is_none()
            && self.stats.sent == self.stats.completed
            && self.stats.recoveries < MAX_RX_RECOVERIES
            && self.missing_payloads >= RX_FAILURE_LIMIT
    }

    fn recover_rx(&mut self) {
        if !self.rx_recovery_pending() {
            return;
        }
        self.stats.recoveries += 1;
        serial_println!(
            "[NET] RTL8168H {} missing RX payloads, restarting ({}/{})",
            self.missing_payloads,
            self.stats.recoveries,
            MAX_RX_RECOVERIES
        );
        if let Err(error) = self.restart() {
            // A failed reset leaves ownership uncertain. Keep the rings
            // pinned and stop polling the device.
            self.stats.recovery_error = Some(error);
            *DIAGNOSTICS.lock() = Some(self.stats);
            serial_println!("[WARN] RTL8168H RX restart failed: {:?}", error);
        }
    }

    fn link_up(&mut self) -> bool {
        if self.stats.recovery_error.is_some() {
            return false;
        }
        let status = self.regs.read8(PHY_STATUS);
        self.reclaim_tx();
        self.stats.phy = status;
        let up = status != 0xff && status & LINK != 0;
        if self.carrier != Some(up) {
            if self.carrier == Some(true) && !up {
                self.stats.lost_carrier_tick = Some(timer::ticks());
            }
            self.carrier = Some(up);
            if up {
                self.stats.record_link(timer::ticks());
                let speed = if status & 0x10 != 0 {
                    1000
                } else if status & 8 != 0 {
                    100
                } else {
                    10
                };
                let duplex = if status & 1 != 0 { "full" } else { "half" };
                serial_println!("[NET] RTL8168 link up, {} Mbps {} duplex", speed, duplex);
            } else {
                serial_println!("[NET] RTL8168 link down, waiting for carrier");
            }
        }
        let pending = self.regs.read16(IRQ_STATUS);
        if pending != 0 && pending != u16::MAX {
            self.scan_rx |= pending & (RX_OK | RX_ERROR | RX_OVERFLOW) != 0;
            // These are latched events. Multiple completions can coalesce
            // into one TX_OK between polls. Count events, not packets.
            self.stats.tx_ok = self
                .stats
                .tx_ok
                .saturating_add(u32::from(pending & TX_OK != 0));
            self.stats.tx_error = self
                .stats
                .tx_error
                .saturating_add(u32::from(pending & TX_ERROR != 0));
            self.stats.overflow = self
                .stats
                .overflow
                .saturating_add(u32::from(pending & RX_OVERFLOW != 0));
            self.stats.rx_ok = self
                .stats
                .rx_ok
                .saturating_add(u32::from(pending & RX_OK != 0));
            self.stats.rx_error = self
                .stats
                .rx_error
                .saturating_add(u32::from(pending & RX_ERROR != 0));
            self.regs.write16(IRQ_STATUS, pending);
        }
        *DIAGNOSTICS.lock() = Some(self.stats);
        up
    }

    fn receive(&mut self, out: &mut [u8; MAX_FRAME_SIZE]) -> Option<usize> {
        // Discard malformed and split packets, always returning their buffers.
        // Bound the loop even if the device keeps producing bad frames.
        for _ in 0..SLOTS {
            let head = self.rx.index;
            let Some(status) = self.rx.ready(self.scan_rx) else {
                self.scan_rx = false;
                return None;
            };
            if self.rx.index != head {
                self.stats.gaps = self.stats.gaps.saturating_add(1);
            }
            let address = unsafe { read_volatile(addr_of_mut!((*self.rx.descriptor()).address)) };
            let address_ok = address == self.rx.addresses[self.rx.index];
            if !address_ok {
                self.stats.bad_addr = self.stats.bad_addr.saturating_add(1);
            }
            let wire_len = (status & 0x3fff) as usize;
            let mut valid = address_ok
                && status & (SINGLE | RX_ERRORS) == SINGLE
                && (14 + FCS..=MAX_FRAME_SIZE + FCS).contains(&wire_len);
            if valid {
                self.rx.sync_buffer(wire_len);
                unsafe { copy_nonoverlapping(self.rx.buffer(), out.as_mut_ptr(), wire_len - FCS) };
                if (out[..14] == Queue::MARKER || out[..14] == [0; 14]) && !self.rx.retry_header {
                    // Hold a suspect completion for one more service poll.
                    // This allows a late payload to arrive without spinning
                    // with interrupts masked or exposing the previous frame.
                    self.rx.retry_header = true;
                    return None;
                }
                if out[..14] == Queue::MARKER {
                    self.stats.untouched = self.stats.untouched.saturating_add(1);
                    self.missing_payloads = self.missing_payloads.saturating_add(1);
                    valid = false;
                } else if out[..14] == [0; 14] {
                    self.stats.empty = self.stats.empty.saturating_add(1);
                    self.missing_payloads = self.missing_payloads.saturating_add(1);
                    valid = false;
                } else {
                    self.missing_payloads = 0;
                    if self.rx.retry_header {
                        self.stats.late = self.stats.late.saturating_add(1);
                    }
                    match u16::from_be_bytes([out[12], out[13]]) {
                        0x86dd => self.stats.ipv6 = self.stats.ipv6.saturating_add(1),
                        0x0800 | 0x0806 | 0x8100 | 0x88a8 => {}
                        other => self.stats.other_type = Some(other),
                    }
                }
            }
            self.rx.retry_header = false;
            self.rx.post_rx();
            if self.rx.index <= head {
                self.stats.wraps = self.stats.wraps.saturating_add(1);
            }
            if valid {
                self.stats.received = self.stats.received.wrapping_add(1);
                return Some(wire_len - FCS);
            }
            self.stats.dropped = self.stats.dropped.wrapping_add(1);
        }
        None
    }

    fn can_transmit(&mut self) -> bool {
        self.reclaim_tx();
        self.stats.sent.wrapping_sub(self.stats.completed) < SLOTS as u32
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), TransmitError> {
        if !(14..=MAX_FRAME_SIZE).contains(&frame.len()) {
            return Err(TransmitError::InvalidLength);
        }
        if !self.can_transmit() {
            return Err(TransmitError::QueueFull);
        }
        // Minimum Ethernet frame minus the four-byte FCS added by the MAC.
        let length = frame.len().max(60);
        unsafe {
            let dst = self.tx.buffer();
            copy_nonoverlapping(frame.as_ptr(), dst, frame.len());
            write_bytes(dst.add(frame.len()), 0, length - frame.len());
        }
        self.tx.sync_buffer(length);
        self.tx.submit(SINGLE | length as u32);
        self.stats.sent = self.stats.sent.wrapping_add(1);
        fence(Ordering::SeqCst);
        self.regs.write8(TX_POLL, 0x40); // normal priority
        Ok(())
    }
}

fn capability(address: PciAddress, id: u8) -> Result<Option<u8>, Error> {
    if pci::read_config_word(address, 6) & (1 << 4) == 0 {
        return Ok(None);
    }
    let mut cap = pci::read_config_byte(address, 0x34) & !3;
    for _ in 0..48 {
        if cap == 0 {
            return Ok(None);
        }
        if cap < 0x40 {
            return Err(Error::PciPower);
        }
        if pci::read_config_byte(address, cap) == id {
            return Ok(Some(cap));
        }
        cap = pci::read_config_byte(address, cap + 1) & !3;
    }
    Err(Error::PciPower)
}

fn wake(address: PciAddress) -> Result<(), Error> {
    let Some(cap) = capability(address, 1)? else {
        return Ok(());
    };
    let pmcsr = cap.checked_add(4).ok_or(Error::PciPower)?;
    let state = pci::read_config_word(address, pmcsr);
    if state & 3 != 0 {
        // Request D0 without acknowledging the write-one-to-clear PME bit.
        pci::write_config_word(address, pmcsr, state & !0x8003);
        timer::sleep_ticks(2);
        if pci::read_config_word(address, pmcsr) & 3 != 0 {
            return Err(Error::PciPower);
        }
    }
    Ok(())
}

fn configure_dma(address: PciAddress) -> Result<(), Error> {
    // PCI Express Device Control, separate from the adjacent W1C status.
    // Require snooped, ordered DMA: data must be visible before OWN clears.
    const RELAXED_ORDERING: u16 = 1 << 4;
    const NO_SNOOP: u16 = 1 << 11;
    let Some(cap) = capability(address, 0x10)? else {
        return Ok(());
    };
    let offset = cap.checked_add(8).ok_or(Error::PciCommand)?;
    let old = pci::read_config_word(address, offset);
    let new = old & !(RELAXED_ORDERING | NO_SNOOP);
    if new != old {
        pci::write_config_word(address, offset, new);
        if pci::read_config_word(address, offset) & (RELAXED_ORDERING | NO_SNOOP) != 0 {
            return Err(Error::PciCommand);
        }
    }
    serial_println!(
        "[NET] RTL8168 PCIe device control {:04x} -> {:04x}",
        old,
        new
    );
    Ok(())
}

fn map_registers(address: PciAddress) -> Result<Registers, Error> {
    // Older parts use BAR1, later ones normally use BAR2. Walk complete
    // memory BARs, skipping the upper half of a 64-bit BAR and all I/O BARs.
    let mut bar = 0;
    while bar < 6 {
        let low = pci::read_config(address, 0x10 + bar * 4);
        if low & 1 == 0 && matches!(low & 6, 0 | 4) {
            if let Some(base) = pci::bar_base(address, bar)
                && base != 0
                && base & 0xff == 0
            {
                let page = mm::map_mmio_page(base & !4095).map_err(|_| Error::Mapping)?;
                return Ok(Registers((page + (base & 4095)).as_mut_ptr()));
            }
            if low & 4 != 0 {
                bar += 1;
            }
        }
        bar += 1;
    }
    Err(Error::MissingBar)
}

pub fn initialize() -> Result<Option<Rtl8168>, Error> {
    let Some(address) =
        pci::find_device(|addr| (pci::read_config(addr, 0) == PCI_ID).then_some(addr))
    else {
        return Ok(None);
    };
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(Error::AlreadyClaimed);
    }
    let mut stats = Diagnostics {
        revision: pci::read_config_byte(address, 8),
        activation_tick: Some(timer::ticks()),
        ..Diagnostics::default()
    };
    *DIAGNOSTICS.lock() = Some(stats);
    wake(address)?;
    let regs = map_registers(address)?;
    // Enable MMIO, mask legacy INTx and keep DMA off until both rings are valid.
    let command = (pci::read_config_word(address, 4) | 0x402) & !4;
    pci::write_config_word(address, 4, command);
    if pci::read_config_word(address, 4) & 6 != 2 {
        return Err(Error::PciCommand);
    }
    let config = regs.read32(TX_CONFIG);
    if config == u32::MAX {
        return Err(Error::NoDevice);
    }
    let xid = ((config >> 20) & 0xfcf) as u16;
    stats.xid = xid;
    *DIAGNOSTICS.lock() = Some(stats);
    let chip = Chip::identify(xid);
    serial_println!(
        "[NET] RTL8168 at {:02x}:{:02x}.{} rev={:02x} XID={:03x}",
        address.bus,
        address.device,
        address.function,
        stats.revision,
        xid
    );
    let mut device = start_adapter(address, command, regs, chip, stats, None)?;
    if chip == Chip::H && (stats.needs_rx_restart() || cfg!(feature = "rtl8168-loopback")) {
        let check = device.loopback(|_| {});
        serial_println!(
            "[NET] RTL8168H MAC loopback {}/{} {}",
            check.matched,
            TEST_FRAMES,
            check.result
        );
        device.stats.loopback = Some(check);
        device.restart()?;
    }
    Ok(Some(device))
}

fn start_adapter(
    address: PciAddress,
    command: u16,
    regs: Registers,
    chip: Chip,
    stats: Diagnostics,
    previous: Option<&Rtl8168>,
) -> Result<Rtl8168, Error> {
    regs.reset(chip)?;
    regs.start_phy(chip)?;
    if chip == Chip::H {
        regs.prepare_h_mac()?;
    }
    let mac = regs.station_address(chip)?;
    configure_dma(address)?;
    // Allocate only after hardware setup succeeds. There is no detach path,
    // so pin one pair for the controller lifetime, including across resets.
    let rings = if let Some(device) = previous {
        (device.rx.ring, device.tx.ring)
    } else {
        let rx = Ring::allocate()?;
        let tx = Ring::allocate()?;
        (Box::into_raw(rx).cast(), Box::into_raw(tx).cast())
    };
    // CLAIMED ensures exclusive access to both DMA regions for kernel lifetime.
    let (rx, rx_addr) = unsafe { Queue::prepare(rings.0, true)? };
    let (tx, tx_addr) = unsafe { Queue::prepare(rings.1, false)? };
    serial_println!(
        "[NET] RTL8168 DMA RX={:#x} TX={:#x} first RX buffer={:#x}",
        rx_addr,
        tx_addr,
        rx.addresses[0]
    );
    fence(Ordering::Release);
    regs.configure(chip, rx_addr, tx_addr);
    if !pci::enable_memory_and_bus_master(address) {
        return Err(Error::PciCommand);
    }
    if let Err(error) = regs.enable(chip) {
        regs.write8(COMMAND, 0);
        pci::write_config_word(address, 4, command);
        return Err(error);
    }
    Ok(Rtl8168 {
        address,
        regs,
        mac,
        rx,
        tx,
        carrier: None,
        scan_rx: false,
        missing_payloads: 0,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const TEST_ADDRESS: PciAddress = PciAddress {
        bus: 0,
        device: 0,
        function: 0,
    };

    #[test_case]
    fn rtl8168h_restart_rebuilds_counters_after_bad_loopback() {
        let mut stats = Diagnostics {
            revision: 0x15,
            xid: 0x541,
            loopback: Some(Loopback {
                matched: 1,
                result: "bad DMA",
            }),
            sent: 7,
            completed: 7,
            received: 2,
            dropped: 30,
            untouched: 30,
            wraps: 1,
            recoveries: 1,
            ..Diagnostics::default()
        };
        assert!(stats.needs_rx_restart());
        let reset = stats.after_reset(0);
        assert!(reset.needs_rx_restart());
        assert_eq!(reset.loopback.unwrap().matched, 1);
        assert_eq!(reset.recoveries, 1);
        assert_eq!((reset.sent, reset.completed, reset.received), (0, 0, 0));
        assert_eq!((reset.dropped, reset.untouched, reset.wraps), (0, 0, 0));
        stats.revision = 0x14;
        assert!(!stats.needs_rx_restart());
    }

    #[test_case]
    fn rtl8168_link_time_includes_startup_reset_and_separates_recovery() {
        let second = timer::TICKS_PER_SECOND;
        let initial = Diagnostics {
            activation_tick: Some(second),
            ..Diagnostics::default()
        };
        let mut active = initial.after_reset(2 * second);
        active.record_link(4 * second);
        assert_eq!(active.first_link_ms, Some(3000));
        let mut restarted = active.after_reset(10 * second);
        restarted.record_link(12 * second);
        assert_eq!(restarted.last_outage_ms, None);
        restarted.lost_carrier_tick = Some(22 * second);
        restarted.record_link(30 * second); // ordinary unplug and reconnect
        assert_eq!(restarted.last_outage_ms, Some(8000));
        assert_eq!(restarted.first_link_ms, Some(3000));
        assert_eq!(restarted.recovery_ms, 2000);
    }

    #[test_case]
    fn rtl8168h_wakes_and_checks_phy_even_with_stale_carrier() {
        assert_eq!(Registers::h_timer_count(0), None);
        assert_eq!(Registers::h_timer_count(0xffff), None);
        assert_eq!(Registers::h_timer_count(8000), Some(2000));
        let mut memory = [0u32; 64];
        let regs = Registers(memory.as_mut_ptr().cast());
        regs.write8(CONFIG2, 0x85);
        regs.write8(CONFIG5, 0x23);
        regs.write8(DLL_POWER, 0xc3);
        regs.write8(MISC + 2, 0x42);
        regs.write8(PHY_STATUS, 0x13);
        // Plain RAM never acknowledges the OCP write. A stale carrier must
        // neither bypass the reset nor cause the driver to wait forever.
        assert!(matches!(regs.start_phy(Chip::H), Err(Error::PhyTimeout)));
        assert_eq!(regs.read32(PHY_OCP), 0xd200_9000);
        assert_eq!(regs.read8(CFG_LOCK), 0);
        assert_eq!(regs.read8(CONFIG2), 5);
        assert_eq!(regs.read8(CONFIG5), 0x22);
        assert_eq!(regs.read8(POWER), 0xc0);
        assert_eq!(regs.read8(DLL_POWER), 3);
        assert_eq!(regs.read8(MISC + 2), 2);
        assert!(matches!(regs.prepare_h_mac(), Err(Error::EriTimeout)));
        assert_eq!(regs.read32(ERI_ACCESS), 0x8000_f0c8);
        assert_eq!(regs.read32(ERI_DATA), 0x0008_0002);
    }

    #[test_case]
    fn rtl8168_programs_64_bit_bases_and_polled_mode() {
        assert_eq!(Chip::identify(0x380), Chip::B);
        assert_eq!(Chip::identify(0x3c9), Chip::C);
        assert_eq!(Chip::identify(0x281), Chip::D);
        assert_eq!(Chip::identify(0x2c1), Chip::E);
        assert_eq!(Chip::identify(0x2c8), Chip::EvlOrF);
        assert_eq!(Chip::identify(0x4c0), Chip::GOrLater);
        assert_eq!(Chip::identify(0x541), Chip::H);
        assert_eq!(Chip::identify(0x6c0), Chip::H);
        assert_eq!(Chip::identify(0x540), Chip::GOrLater);
        let mut memory = [0u32; 64];
        let regs = Registers(memory.as_mut_ptr().cast());
        assert!(matches!(
            regs.station_address(Chip::B),
            Err(Error::InvalidMac)
        ));
        regs.write32(0, 0x0302_0102);
        regs.write16(4, 0x0504);
        assert_eq!(
            regs.station_address(Chip::GOrLater).unwrap(),
            [2, 1, 2, 3, 4, 5]
        );
        regs.write16(IRQ_MASK, 0xffff);
        regs.write16(CPLUS, 0x60);
        regs.mask_interrupts();
        regs.configure(Chip::GOrLater, 0x1_1234_5000, 0x2_0123_4000);
        regs.enable(Chip::GOrLater).unwrap();
        assert_eq!(regs.read16(IRQ_MASK), 0);
        assert_eq!(regs.read16(CPLUS) & 0x60, 0);
        assert_eq!(regs.read32(RX_BASE), 0x1234_5000);
        assert_eq!(regs.read32(RX_BASE + 4), 1);
        assert_eq!(regs.read32(TX_BASE), 0x0123_4000);
        assert_eq!(regs.read32(TX_BASE + 4), 2);
        assert_eq!(regs.read8(CFG_LOCK), 0);
        assert_eq!(regs.read8(COMMAND), TX_RX_ENABLE);
        assert_eq!(regs.read32(RX_CONFIG), 0xcf0a);
        assert_eq!(regs.read32(TX_CONFIG), 0x0300_0780);
    }

    #[test_case]
    fn rtl8168_loopback_checks_payload_across_wraps_and_restores_tx_config() {
        let mut rx_memory = Ring::allocate().unwrap();
        let mut tx_memory = Ring::allocate().unwrap();
        let mut memory = [0u32; 64];
        let (rx, rx_addr) = unsafe { Queue::prepare(rx_memory.as_mut_ptr(), true) }.unwrap();
        let (tx, tx_addr) = unsafe { Queue::prepare(tx_memory.as_mut_ptr(), false) }.unwrap();
        let mut device = Rtl8168 {
            address: TEST_ADDRESS,
            regs: Registers(memory.as_mut_ptr().cast()),
            mac: [2, 1, 2, 3, 4, 5],
            rx,
            tx,
            carrier: None,
            scan_rx: false,
            missing_payloads: 0,
            stats: Diagnostics::default(),
        };
        let original = 0x0300_0780;
        device.regs.write32(TX_CONFIG, original);
        let offset = mm::with_manager(|m| m.physical_memory_offset().as_u64()).unwrap();
        let tx_base = (offset + tx_addr) as *mut Descriptor;
        let rx_base = (offset + rx_addr) as *mut Descriptor;
        let (mut t, mut r) = (tx_base, rx_base);
        let result = device.loopback(|nic| unsafe {
            assert_ne!(nic.regs.read32(TX_CONFIG) & (1 << 17), 0);
            assert_eq!((*t).status & (OWN | SINGLE), OWN | SINGLE);
            assert_eq!((*r).status & OWN, OWN);
            let len = (*t).status & 0x3fff;
            assert_eq!(len, 342);
            let src = (offset + (*t).address) as *const u8;
            let dst = (offset + (*r).address) as *mut u8;
            copy_nonoverlapping(src, dst, len as usize);
            (*t).status &= !OWN;
            (*r).status = ((*r).status & END) | SINGLE | (len + FCS as u32);
            t = if (*t).status & END != 0 {
                tx_base
            } else {
                t.add(1)
            };
            r = if (*r).status & END != 0 {
                rx_base
            } else {
                r.add(1)
            };
        });
        assert_eq!(result.matched, 65);
        assert_eq!(result.result, "ok");
        assert_eq!(device.stats.wraps, 2);
        assert_eq!(device.regs.read32(TX_CONFIG), original);
        let timeout = device.loopback(|_| {});
        assert_eq!(timeout.matched, 0);
        assert_eq!(timeout.result, "tx timeout");
        assert_eq!(device.regs.read32(TX_CONFIG), original);
    }

    #[test_case]
    fn rtl8168_recycles_rx_and_tx_descriptors() {
        // Model the NIC's ownership transitions in private DMA buffers. No
        // access to PCI hardware or to the live driver's pinned rings.
        let mut rx_memory = Ring::allocate().unwrap();
        let mut tx_memory = Ring::allocate().unwrap();
        let mut memory = [0u32; 64];
        let (rx, rx_addr) = unsafe { Queue::prepare(rx_memory.as_mut_ptr(), true) }.unwrap();
        let (tx, tx_addr) = unsafe { Queue::prepare(tx_memory.as_mut_ptr(), false) }.unwrap();
        assert_eq!((rx_addr | tx_addr) & 4095, 0);
        let mut pages = alloc::vec![rx_addr, tx_addr];
        for &addr in rx.addresses.iter().chain(&tx.addresses) {
            assert_eq!(addr & 4095, 0);
            assert!(!pages.contains(&addr));
            pages.push(addr);
        }
        let mut device = Rtl8168 {
            address: TEST_ADDRESS,
            regs: Registers(memory.as_mut_ptr().cast()),
            mac: [2, 1, 2, 3, 4, 5],
            rx,
            tx,
            carrier: None,
            scan_rx: false,
            missing_payloads: 0,
            stats: Diagnostics::default(),
        };
        assert!(!device.link_up());
        device.regs.write8(PHY_STATUS, 0x13);
        device
            .regs
            .write16(IRQ_STATUS, TX_OK | TX_ERROR | RX_OVERFLOW);
        assert!(device.link_up());
        assert_eq!(device.stats.tx_ok, 1);
        assert_eq!(device.stats.tx_error, 1);
        assert_eq!(device.stats.overflow, 1);
        device.regs.write16(IRQ_STATUS, 0);
        device.regs.write8(PHY_STATUS, 0xff);
        assert!(!device.link_up());
        assert!(device.stats.lost_carrier_tick.is_some());
        device.regs.write8(PHY_STATUS, 0x13);
        assert!(device.link_up());
        assert!(device.stats.last_outage_ms.is_some());
        let mut buffer = [0; MAX_FRAME_SIZE];
        assert_eq!(device.receive(&mut buffer), None);
        assert_eq!(device.transmit(&[1; 13]), Err(TransmitError::InvalidLength));
        assert_eq!(
            device.transmit(&[1; MAX_FRAME_SIZE + 1]),
            Err(TransmitError::InvalidLength)
        );
        for i in 0..SLOTS {
            let desc = device.tx.descriptor();
            device.transmit(&[0x55; MAX_FRAME_SIZE]).unwrap();
            let flags = unsafe { (*desc).status };
            assert_eq!(
                flags,
                OWN | SINGLE | Queue::end_flag(i) | MAX_FRAME_SIZE as u32
            );
        }
        assert_eq!(device.regs.read8(TX_POLL), 0x40);
        assert_eq!(device.transmit(&[0; 60]), Err(TransmitError::QueueFull));
        let first = device.tx.descriptor();
        unsafe { (*first).status &= !OWN };
        device.transmit(&[0xab; 42]).unwrap();
        assert_eq!(device.stats.sent, SLOTS as u32 + 1);
        assert_eq!(device.stats.completed, 1);
        assert_eq!(unsafe { (*first).status }, OWN | SINGLE | 60);
        let sent = unsafe { &(*device.tx.ring).buffers[0] };
        assert_eq!(&sent[..42], &[0xab; 42]);
        assert_eq!(&sent[42..60], &[0; 18]);

        // Model the NIC independently: follow the hardware base, DMA
        // addresses and EOR bit, never the driver's software consumer index.
        let offset = mm::with_manager(|m| m.physical_memory_offset().as_u64()).unwrap();
        let first = (offset + rx_addr) as *mut Descriptor;
        let mut next = first;
        for batch in 0..3 {
            for slot in 0..SLOTS {
                let tag = (batch * SLOTS + slot + 1) as u8;
                let status = unsafe { (*next).status };
                assert_eq!(status & OWN, OWN);
                assert_eq!(status & 0x3fff, BUFFER as u32);
                assert_eq!(status & END != 0, slot == SLOTS - 1);
                let address = unsafe { (*next).address };
                let expected = unsafe { addr_of_mut!((*rx_memory.as_mut_ptr()).buffers[slot]) };
                assert_eq!(address, physical(expected.cast()).unwrap());
                unsafe {
                    let dst = (offset + address) as *mut u8;
                    write_bytes(dst, tag, 346);
                    (*dst.add(12), *dst.add(13)) = (8, 0);
                    (*next).options = 0x1234;
                    (*next).status = (status & END) | SINGLE | 346;
                    next = if status & END != 0 {
                        first
                    } else {
                        next.add(1)
                    };
                }
            }
            assert_eq!(next, first);
            for slot in 0..SLOTS {
                buffer.fill(0);
                let tag = (batch * SLOTS + slot + 1) as u8;
                assert_eq!(device.receive(&mut buffer), Some(342));
                assert_eq!(&buffer[12..14], &[8, 0]);
                assert_eq!(&buffer[14..342], &[tag; 328]);
                assert_eq!(buffer[342], 0);
                assert_eq!(unsafe { (*first.add(slot)).options }, 0);
            }
            assert_eq!(device.receive(&mut buffer), None);
            assert_eq!(device.stats.wraps, batch as u32 + 1);
        }
        for invalid in [SINGLE | 2, SINGLE | 2048, 64, SINGLE | RX_ERRORS | 64] {
            let desc = device.rx.descriptor();
            unsafe { (*desc).status = invalid };
            assert_eq!(device.receive(&mut buffer), None);
            assert_ne!(unsafe { (*desc).status } & OWN, 0);
        }
        let desc = device.rx.descriptor();
        let address = unsafe { (*desc).address };
        unsafe {
            (*desc).address = 0;
            (*desc).status = SINGLE | 64;
        }
        assert_eq!(device.receive(&mut buffer), None);
        assert_eq!(unsafe { (*desc).address }, address);
        assert_eq!(device.stats.bad_addr, 1);
        assert_eq!(device.stats.received, 3 * SLOTS as u32);
        assert_eq!(device.stats.dropped, 5);

        // Device returned a valid status but did not replace the previous
        // frame. A stale packet must never be delivered on the next pass.
        device.stats.revision = 0x15;
        device.stats.xid = 0x541;
        device.stats.completed = device.stats.sent;
        for i in 0..SLOTS {
            unsafe { (*device.rx.descriptor()).status = SINGLE | 64 };
            assert_eq!(device.receive(&mut buffer), None);
            assert_eq!(
                device.rx_recovery_pending(),
                i >= usize::from(RX_FAILURE_LIMIT)
            );
            assert_eq!(device.receive(&mut buffer), None);
        }
        assert_eq!(device.stats.untouched, SLOTS as u32);
        assert!(device.rx_recovery_pending());
        device.stats.recoveries = MAX_RX_RECOVERIES;
        assert!(!device.rx_recovery_pending());
        device.stats.recoveries = 0;
        device.stats.xid = 0x540;
        assert!(!device.rx_recovery_pending());
        device.stats.xid = 0x541;
        assert_eq!(device.stats.empty, 0);
        unsafe {
            write_bytes(device.rx.buffer(), 0, 64);
            (*device.rx.descriptor()).status = SINGLE | 64;
        }
        assert_eq!(device.receive(&mut buffer), None);
        assert_eq!(device.receive(&mut buffer), None);
        assert_eq!(device.stats.empty, 1);
        unsafe { (*device.rx.descriptor()).status = SINGLE | 64 };
        assert_eq!(device.receive(&mut buffer), None);
        unsafe {
            write_bytes(device.rx.buffer(), 0x66, 64);
        }
        assert_eq!(device.receive(&mut buffer), Some(60));
        assert_eq!(buffer[..60], [0x66; 60]);
        assert_eq!(device.stats.late, 1);
        assert!(!device.rx_recovery_pending());

        // An event beyond a gap must not require overwriting a live slot.
        let head = device.rx.descriptor();
        let next = unsafe { first.add((device.rx.index + 1) % SLOTS) };
        unsafe {
            write_bytes((offset + (*next).address) as *mut u8, 0x77, 64);
            (*next).status = SINGLE | 64;
        }
        device.regs.write16(IRQ_STATUS, RX_OK);
        assert!(device.link_up());
        assert_eq!(device.receive(&mut buffer), Some(60));
        assert_eq!(buffer[..60], [0x77; 60]);
        assert_ne!(unsafe { (*head).status } & OWN, 0);
        assert_eq!(device.stats.gaps, 1);
    }
}
