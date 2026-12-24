//! xHCI (USB 3.x) Host Controller Driver.
//!
//! Discovers an xHCI PCI controller (Class 0x0C, Subclass 0x03, Prog IF 0x30),
//! performs BIOS/OS handoff, initializes DCBAA, scratchpad buffers, Command Ring,
//! Event Ring, and ERST, resets connected root hub ports, enables slots, and
//! executes Address Device, Configure Endpoint, Control, Bulk, and Interrupt
//! transfers via polling.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};
use x86_64::VirtAddr;

use crate::drivers::bus::pci::{self, PciAddress};
use crate::mm;
use crate::sync::{Mutex, Once};

const PCI_CLASS_SERIAL_BUS: u8 = 0x0C;
const PCI_SUBCLASS_USB: u8 = 0x03;
const PCI_PROGIF_XHCI: u8 = 0x30;

// Capability register offsets (relative to BAR0)
const CAP_CAPLENGTH: usize = 0x00;
const CAP_HCSPARAMS1: usize = 0x04;
const CAP_HCSPARAMS2: usize = 0x08;
const CAP_HCCPARAMS1: usize = 0x10;
const CAP_DBOFF: usize = 0x14;
const CAP_RTSOFF: usize = 0x18;

// Operational register offsets (relative to op_base)
const OP_USBCMD: usize = 0x00;
const OP_USBSTS: usize = 0x04;
const OP_CRCR: usize = 0x18;
const OP_DCBAAP: usize = 0x30;
const OP_CONFIG: usize = 0x38;
const OP_PORTSC_BASE: usize = 0x400;
const OP_PORT_STRIDE: usize = 0x10;

// USBCMD bits
const USBCMD_RS: u32 = 1 << 0;
const USBCMD_HCRST: u32 = 1 << 1;
const USBCMD_INTE: u32 = 1 << 2;

// USBSTS bits
const USBSTS_HCH: u32 = 1 << 0;
const USBSTS_CNR: u32 = 1 << 11;

// PORTSC bits
const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
const PORTSC_SPEED_SHIFT: u32 = 10;
const PORTSC_SPEED_MASK: u32 = 0xF << PORTSC_SPEED_SHIFT;
const PORTSC_CSC: u32 = 1 << 17;
const PORTSC_PEC: u32 = 1 << 18;
const PORTSC_WRC: u32 = 1 << 19;
const PORTSC_OCC: u32 = 1 << 20;
const PORTSC_PRC: u32 = 1 << 21;
const PORTSC_PLC: u32 = 1 << 22;
const PORTSC_WPR: u32 = 1 << 31;
const PORTSC_CEC: u32 = 1 << 23;
const PORTSC_RW1C_MASK: u32 =
    PORTSC_CSC | PORTSC_PEC | PORTSC_WRC | PORTSC_OCC | PORTSC_PRC | PORTSC_PLC | PORTSC_CEC;

// Runtime interrupter 0 register offsets (relative to rt_base + 0x20)
const IR_IMAN: usize = 0x00;
const IR_ERSTSZ: usize = 0x08;
const IR_ERSTBA: usize = 0x10;
const IR_ERDP: usize = 0x18;

// Extended capability IDs
const XECP_ID_LEGACY_SUPPORT: u8 = 1;
const LEGACY_BIOS_OWNED: u32 = 1 << 16;
const LEGACY_OS_OWNED: u32 = 1 << 24;

// TRB types
const TRB_TYPE_NORMAL: u32 = 1;
const TRB_TYPE_SETUP_STAGE: u32 = 2;
const TRB_TYPE_DATA_STAGE: u32 = 3;
const TRB_TYPE_STATUS_STAGE: u32 = 4;
const TRB_TYPE_LINK: u32 = 6;
const TRB_TYPE_ENABLE_SLOT: u32 = 9;
const TRB_TYPE_DISABLE_SLOT: u32 = 10;
const TRB_TYPE_ADDRESS_DEVICE: u32 = 11;
const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_TYPE_EVALUATE_CONTEXT: u32 = 13;
const TRB_TYPE_STOP_ENDPOINT: u32 = 15;
const TRB_TYPE_TRANSFER_EVENT: u32 = 32;
const TRB_TYPE_CMD_COMPLETION: u32 = 33;

// TRB control bits
const TRB_CYCLE: u32 = 1 << 0;
const TRB_TC: u32 = 1 << 1;
const TRB_ISP: u32 = 1 << 2;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const TRB_DIR_IN: u32 = 1 << 16;

// TRB completion codes
pub const CC_SUCCESS: u8 = 1;
pub const CC_SHORT_PACKET: u8 = 13;

// Endpoint types (for Endpoint Context)
pub const EP_TYPE_ISOCH_OUT: u8 = 1;
pub const EP_TYPE_BULK_OUT: u8 = 2;
pub const EP_TYPE_INTERRUPT_OUT: u8 = 3;
pub const EP_TYPE_CONTROL: u8 = 4;
pub const EP_TYPE_ISOCH_IN: u8 = 5;
pub const EP_TYPE_BULK_IN: u8 = 6;
pub const EP_TYPE_INTERRUPT_IN: u8 = 7;

// Ring dimensions (each fits cleanly in a single 4 KiB page)
const RING_TRB_COUNT: usize = 64;
const MAX_TRACKED_SLOTS: usize = 32;
const MAX_ENDPOINTS_PER_SLOT: usize = 32; // DCI 0..31

const WAIT_LIMIT: usize = 2_000_000;
// Hardware can take substantially longer than QEMU to halt/reset. Keep these
// bounded, but do not continue initialization when the condition was not met.
const CONTROLLER_WAIT_LIMIT: usize = WAIT_LIMIT * 10;
const SHORT_POLL_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbError {
    NoController,
    NoMemory,
    MmioError,
    Timeout,
    Stall,
    TransferError(u8),
    CommandError(u8),
    InvalidSlot,
    InvalidEndpoint,
    DescriptorError,
    ProtocolError,
    NotSupported,
}

#[derive(Debug, Clone, Copy)]
pub struct ConnectedSlot {
    pub slot_id: u8,
    pub port: u8,
    pub speed: u8,
    pub ep0_max_packet_size: u16,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct Trb {
    pub param_lo: u32,
    pub param_hi: u32,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    pub const fn zero() -> Self {
        Self {
            param_lo: 0,
            param_hi: 0,
            status: 0,
            control: 0,
        }
    }

    pub fn set_param(&mut self, value: u64) {
        self.param_lo = value as u32;
        self.param_hi = (value >> 32) as u32;
    }

    pub fn param(&self) -> u64 {
        u64::from(self.param_lo) | (u64::from(self.param_hi) << 32)
    }

    pub fn trb_type(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }

    pub fn completion_code(&self) -> u8 {
        ((self.status >> 24) & 0xFF) as u8
    }

    pub fn transfer_residual(&self) -> usize {
        (self.status & 0x00FF_FFFF) as usize
    }

    pub fn slot_id(&self) -> u8 {
        ((self.control >> 24) & 0xFF) as u8
    }

    pub fn endpoint_id(&self) -> u8 {
        ((self.control >> 16) & 0x1F) as u8
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ErstEntry {
    base_lo: u32,
    base_hi: u32,
    size: u32,
    reserved: u32,
}

struct TransferRing {
    virt: *mut Trb,
    phys: u64,
    enqueue: usize,
    cycle: bool,
}

unsafe impl Send for TransferRing {}

impl TransferRing {
    fn new() -> Option<Self> {
        let (virt, phys) = alloc_dma_page()?;
        Some(Self {
            virt: virt.cast::<Trb>(),
            phys,
            enqueue: 0,
            cycle: true,
        })
    }

    // The controller can still be fetching entries from a previous doorbell.
    // Publish the cycle bit only after all three payload words are visible.
    fn publish(&self, trb: Trb) {
        unsafe {
            let dst = self.virt.add(self.enqueue).cast::<u32>();
            write_volatile(dst, trb.param_lo);
            write_volatile(dst.add(1), trb.param_hi);
            write_volatile(dst.add(2), trb.status);
            fence(Ordering::Release);
            write_volatile(dst.add(3), trb.control);
        }
    }

    /// Push a TRB and return its DMA address (useful for matching Transfer Events).
    fn push(&mut self, trb: Trb) -> u64 {
        self.push_with_cycle(trb, false)
    }

    fn push_with_cycle(&mut self, mut trb: Trb, defer: bool) -> u64 {
        if self.enqueue == RING_TRB_COUNT - 1 {
            // Write link TRB wrapping back to the beginning of the ring.
            let mut link = Trb::zero();
            link.set_param(self.phys);
            link.control = (TRB_TYPE_LINK << 10) | TRB_TC | u32::from(self.cycle);
            self.publish(link);
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        let trb_phys = self.phys + (self.enqueue * core::mem::size_of::<Trb>()) as u64;
        trb.control = (trb.control & !TRB_CYCLE) | u32::from(self.cycle ^ defer);
        self.publish(trb);
        self.enqueue += 1;
        trb_phys
    }

    fn dequeue_ptr_with_cycle(&self) -> u64 {
        self.phys | u64::from(self.cycle)
    }
}

struct SlotState {
    active: bool,
    port: u8,
    speed: u8,
    context_entries: u8,
    ep0_max_packet: u16,
    _dev_ctx_virt: *mut u8,
    _dev_ctx_phys: u64,
    bulk_dma: Option<(*mut u8, u64)>,
    ep_rings: [Option<TransferRing>; MAX_ENDPOINTS_PER_SLOT],
}

unsafe impl Send for SlotState {}

impl SlotState {
    const fn empty() -> Self {
        Self {
            active: false,
            port: 0,
            speed: 0,
            context_entries: 1,
            ep0_max_packet: 8,
            _dev_ctx_virt: core::ptr::null_mut(),
            _dev_ctx_phys: 0,
            bulk_dma: None,
            ep_rings: [const { None }; MAX_ENDPOINTS_PER_SLOT],
        }
    }
}

/// Pending asynchronous transfer event queued when polling for a different
/// slot/endpoint.
#[derive(Clone, Copy)]
struct PendingTransferEvent {
    slot_id: u8,
    dci: u8,
    completion_code: u8,
    residual: usize,
    trb_ptr: u64,
}

#[derive(Clone, Copy)]
struct TransferEventInfo {
    completion_code: u8,
    residual: usize,
    trb_ptr: u64,
}

pub struct XhciController {
    _cap_base: usize,
    op_base: usize,
    rt_base: usize,
    db_base: usize,
    max_slots: u8,
    max_ports: u8,
    ctx_size: usize, // 32 or 64 bytes per context struct
    dcbaa_virt: *mut u64,
    _dcbaa_phys: u64,
    cmd_ring: TransferRing,
    evt_ring_virt: *mut Trb,
    evt_ring_phys: u64,
    evt_dequeue: usize,
    evt_cycle: bool,
    _erst_virt: *mut ErstEntry,
    _erst_phys: u64,
    dma_buf_virt: *mut u8,
    dma_buf_phys: u64,
    input_ctx_virt: *mut u8,
    input_ctx_phys: u64,
    slots: Vec<SlotState>,
    pending_events: Vec<PendingTransferEvent>,
    // Track in-flight interrupt IN transfer per (slot, dci) so polling doesn't
    // re-submit duplicate TRBs while waiting for a report.
    int_in_pending: [[bool; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
    int_in_bufs: Vec<[Option<(*mut u8, u64, usize)>; MAX_ENDPOINTS_PER_SLOT]>,
}

unsafe impl Send for XhciController {}

// Set from HCCPARAMS1.AC64 before allocating any controller DMA structures.
// A 32-bit-only controller must never be given a DMA address above 4 GiB.
static DMA_64BIT: AtomicBool = AtomicBool::new(true);

static CONTROLLER: Once<Mutex<XhciController>> = Once::new();
static CONNECTED_SLOTS: Once<Mutex<Vec<ConnectedSlot>>> = Once::new();

fn translate_virt(ptr: *const u8) -> Option<u64> {
    mm::with_manager(|m| m.translate_addr(VirtAddr::new(ptr as u64)))
        .ok()
        .flatten()
        .map(|p| p.as_u64())
}

/// Allocate a zeroed 4 KiB-aligned single page for DMA and return `(virt, phys)`.
pub fn alloc_dma_page() -> Option<(*mut u8, u64)> {
    let layout = Layout::from_size_align(4096, 4096).ok()?;
    let virt = unsafe { alloc_zeroed(layout) };
    if virt.is_null() {
        return None;
    }
    let Some(phys) = translate_virt(virt) else {
        unsafe { dealloc(virt, layout) };
        return None;
    };
    if !DMA_64BIT.load(Ordering::Acquire)
        && phys.checked_add(4095).is_none_or(|last| last > u32::MAX as u64)
    {
        unsafe { dealloc(virt, layout) };
        return None;
    }
    Some((virt, phys))
}

/// Compute default EP0 max packet size for a given xHCI port speed code.
fn default_ep0_mps(speed: u8) -> u16 {
    match speed {
        1 => 8,   // Full-Speed (12 Mbps) - initial value before GET_DESCRIPTOR(8)
        2 => 8,   // Low-Speed (1.5 Mbps)
        3 => 64,  // High-Speed (480 Mbps)
        4..=6 => 512, // SuperSpeed / SuperSpeed+
        _ => 8,
    }
}

fn find_xhci_pci() -> Option<PciAddress> {
    pci::find_device(|addr| {
        let class = pci::read_config_byte(addr, 0x0b);
        let subclass = pci::read_config_byte(addr, 0x0a);
        let prog_if = pci::read_config_byte(addr, 0x09);
        if class == PCI_CLASS_SERIAL_BUS
            && subclass == PCI_SUBCLASS_USB
            && prog_if == PCI_PROGIF_XHCI
        {
            Some(addr)
        } else {
            None
        }
    })
}

fn map_mmio_range(phys_base: u64, size: usize) -> Result<usize, UsbError> {
    let page_base = phys_base & !0xFFF;
    let offset = (phys_base - page_base) as usize;
    let total = offset.checked_add(size).ok_or(UsbError::MmioError)?;
    let pages = total.div_ceil(4096);
    let first_virt = mm::map_mmio_page(page_base).map_err(|_| UsbError::MmioError)?;
    for i in 1..pages {
        let mapped = mm::map_mmio_page(page_base + (i as u64) * 4096)
            .map_err(|_| UsbError::MmioError)?;
        let expected = first_virt.as_u64() + (i as u64) * 4096;
        if mapped.as_u64() != expected {
            crate::gop_println!(
                "[xHCI] non-contiguous MMIO mapping: page {} mapped at {:#x}, expected {:#x}",
                i,
                mapped.as_u64(),
                expected
            );
            return Err(UsbError::MmioError);
        }
    }
    Ok(first_virt.as_u64() as usize + offset)
}

/// Walk HCCPARAMS1.xECP extended capabilities to perform BIOS/OS handoff.
fn bios_os_handoff(
    cap_base: usize,
    phys_base: u64,
    hccparams1: u32,
) -> Result<(), UsbError> {
    let mut xecp_dwords = (hccparams1 >> 16) as usize;
    if xecp_dwords == 0 {
        return Ok(());
    }
    let mut offset = xecp_dwords * 4;
    for _ in 0..64 {
        // Ensure the page containing this extended capability is mapped at
        // the virtual address implied by the BAR's linear mapping.
        let phys_page = (phys_base + offset as u64) & !0xFFF;
        let mapped_page = mm::map_mmio_page(phys_page).map_err(|_| UsbError::MmioError)?;
        let expected_page = cap_base as u64 + (phys_page - (phys_base & !0xFFF));
        if mapped_page.as_u64() != expected_page {
            crate::gop_println!(
                "[xHCI] extended-cap MMIO page not contiguous: {:#x} != {:#x}",
                mapped_page.as_u64(),
                expected_page
            );
            return Err(UsbError::MmioError);
        }
        let cap_addr = cap_base + offset;
        let header = unsafe { read_volatile(cap_addr as *const u32) };
        let cap_id = (header & 0xFF) as u8;
        if cap_id == XECP_ID_LEGACY_SUPPORT {
            let mut leg = header;
            if leg & LEGACY_BIOS_OWNED != 0 {
                leg |= LEGACY_OS_OWNED;
                unsafe { write_volatile(cap_addr as *mut u32, leg) };
                let mut ownership_released = false;
                for _ in 0..CONTROLLER_WAIT_LIMIT {
                    let cur = unsafe { read_volatile(cap_addr as *const u32) };
                    if cur & LEGACY_BIOS_OWNED == 0 {
                        ownership_released = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                if !ownership_released {
                    crate::gop_println!("[xHCI] BIOS ownership handoff timed out");
                    return Err(UsbError::Timeout);
                }
            } else {
                unsafe { write_volatile(cap_addr as *mut u32, leg | LEGACY_OS_OWNED) };
            }
            // USBLEGCTLSTS: clear all SMI enable bits (15:0) and acknowledge
            // all defined SMI status bits (23:16, write-one-to-clear).
            // The old 0xE0000000 value only touched reserved upper bits.
            unsafe {
                let ctl_addr = (cap_addr + 4) as *mut u32;
                write_volatile(ctl_addr, 0x00FF_0000);
            }
            return Ok(());
        }
        xecp_dwords = ((header >> 8) & 0xFF) as usize;
        if xecp_dwords == 0 {
            break;
        }
        offset += xecp_dwords * 4;
    }
    Ok(())
}

/// Hardware-accurate millisecond delay using PIT Channel 2 (works with interrupts disabled).
pub(super) fn delay_ms(ms: u32) {
    use x86_64::instructions::port::Port;
    // PIT oscillator runs at 1,193,182 Hz (~1193 ticks per ms)
    for _ in 0..ms {
        unsafe {
            let mut port61 = Port::<u8>::new(0x61);
            let mut cmd = Port::<u8>::new(0x43);
            let mut ch2 = Port::<u8>::new(0x42);

            let val = port61.read();
            // Enable PIT channel 2 gate (bit 0 = 1), disable speaker (bit 1 = 0)
            port61.write((val & !0x02) | 0x01);
            // Channel 2, lobyte/hibyte, mode 0 (interrupt on terminal count)
            cmd.write(0xB0);
            let count: u16 = 1193;
            ch2.write((count & 0xFF) as u8);
            ch2.write((count >> 8) as u8);

            // Bit 5 of port 0x61 goes high when PIT channel 2 reaches 0
            while (port61.read() & 0x20) == 0 {
                core::hint::spin_loop();
            }
        }
    }
}


impl XhciController {
    unsafe fn read_op(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.op_base + offset) as *const u32) }
    }

    unsafe fn write_op(&self, offset: usize, value: u32) {
        unsafe { write_volatile((self.op_base + offset) as *mut u32, value) }
    }

    unsafe fn write_ir64(&self, offset: usize, value: u64) {
        unsafe {
            write_volatile((self.rt_base + 0x20 + offset) as *mut u32, value as u32);
            write_volatile(
                (self.rt_base + 0x20 + offset + 4) as *mut u32,
                (value >> 32) as u32,
            );
        }
    }

    unsafe fn ring_doorbell(&self, slot_id: u8, target: u32) {
        fence(Ordering::SeqCst);
        unsafe {
            let db = (self.db_base + usize::from(slot_id) * 4) as *mut u32;
            write_volatile(db, target);
            // Flush the posted PCI write before polling for its completion.
            let _ = read_volatile(db);
        }
    }

    // PORTSC1 is already at the base. Only the slot context needs port + 1.
    fn read_portsc(&self, port: u8) -> u32 {
        unsafe { self.read_op(OP_PORTSC_BASE + usize::from(port) * OP_PORT_STRIDE) }
    }

    fn write_portsc(&self, port: u8, value: u32) {
        // PED is write-one-to-disable. Never echo it when powering or resetting a port.
        unsafe {
            self.write_op(
                OP_PORTSC_BASE + usize::from(port) * OP_PORT_STRIDE,
                value & !PORTSC_PED,
            )
        }
    }

    fn clear_input_ctx(&mut self) {
        unsafe {
            core::ptr::write_bytes(self.input_ctx_virt, 0, 4096);
        }
    }

    /// Pointer to a 32-bit dword inside the Input Context.
    /// index 0 = Input Control Context, index 1 = Slot Context, index 2 = EP0, index 1+dci = EP dci.
    fn input_ctx_mut(&mut self, ctx_index: usize) -> *mut u32 {
        unsafe { self.input_ctx_virt.add(ctx_index * self.ctx_size).cast::<u32>() }
    }

    /// Poll Event Ring for the next event TRB if available.
    fn poll_event_ring(&mut self) -> Option<Trb> {
        let trb_ptr = unsafe { self.evt_ring_virt.add(self.evt_dequeue) };
        // Only the cycle bit is valid until the xHC hands this entry to us.
        let control = unsafe { read_volatile(core::ptr::addr_of!((*trb_ptr).control)) };
        let cycle = (control & TRB_CYCLE) != 0;
        if cycle != self.evt_cycle {
            return None;
        }
        fence(Ordering::Acquire);
        let trb = unsafe { read_volatile(trb_ptr) };

        self.evt_dequeue += 1;
        if self.evt_dequeue == RING_TRB_COUNT {
            self.evt_dequeue = 0;
            self.evt_cycle = !self.evt_cycle;
        }

        let erdp = self.evt_ring_phys + (self.evt_dequeue * core::mem::size_of::<Trb>()) as u64;
        unsafe {
            self.write_ir64(IR_ERDP, erdp | (1 << 3)); // EHB (bit 3) clears busy
        }
        Some(trb)
    }

    /// Send a command TRB on the Command Ring and wait for its Command Completion Event.
    fn send_command(&mut self, trb: Trb) -> Result<Trb, UsbError> {
        let expected = self.cmd_ring.push(trb);
        unsafe { self.ring_doorbell(0, 0) };

        for _ in 0..WAIT_LIMIT {
            if let Some(evt) = self.poll_event_ring() {
                match evt.trb_type() {
                    TRB_TYPE_CMD_COMPLETION => {
                        // A command that timed out can complete during recovery.
                        if evt.param() != expected {
                            continue;
                        }
                        let cc = evt.completion_code();
                        if cc != CC_SUCCESS {
                            crate::serial_println!(
                                "[xHCI] CMD FAIL type={} slot={} cc={} status={:#010x} control={:#010x} param={:#018x}",
                                trb.trb_type(),
                                evt.slot_id(),
                                cc,
                                evt.status,
                                evt.control,
                                (u64::from(evt.param_hi) << 32) | u64::from(evt.param_lo)
                            );
                            return Err(UsbError::CommandError(cc));
                        }
                        crate::serial_println!(
                            "[xHCI] CMD OK type={} slot={}",
                            trb.trb_type(),
                            evt.slot_id()
                        );
                        return Ok(evt);
                    }
                    TRB_TYPE_TRANSFER_EVENT => {
                        self.pending_events.push(PendingTransferEvent {
                            slot_id: evt.slot_id(),
                            dci: evt.endpoint_id(),
                            completion_code: evt.completion_code(),
                            residual: evt.transfer_residual(),
                            trb_ptr: evt.param(),
                        });
                    }
                    _ => {}
                }
            }
            core::hint::spin_loop();
        }
        crate::serial_println!(
            "[xHCI] CMD TIMEOUT type={} slot={} control={:#010x} param={:#018x}",
            trb.trb_type(),
            ((trb.control >> 24) & 0xFF),
            trb.control,
            (u64::from(trb.param_hi) << 32) | u64::from(trb.param_lo)
        );
        Err(UsbError::Timeout)
    }

    fn take_pending_event(&mut self, slot_id: u8, dci: u8) -> Option<TransferEventInfo> {
        let idx = self
            .pending_events
            .iter()
            .position(|e| e.slot_id == slot_id && e.dci == dci)?;
        let evt = self.pending_events.swap_remove(idx);
        Some(TransferEventInfo {
            completion_code: evt.completion_code,
            residual: evt.residual,
            trb_ptr: evt.trb_ptr,
        })
    }

    /// Wait for a Transfer Event matching `(slot_id, dci)`, preserving its TRB pointer.
    fn wait_transfer_event(
        &mut self,
        slot_id: u8,
        dci: u8,
        iters: usize,
    ) -> Result<Option<TransferEventInfo>, UsbError> {
        if let Some(evt) = self.take_pending_event(slot_id, dci) {
            return Ok(Some(evt));
        }
        for _ in 0..iters {
            if let Some(evt) = self.poll_event_ring() {
                if evt.trb_type() == TRB_TYPE_TRANSFER_EVENT {
                    let ev_slot = evt.slot_id();
                    let ev_dci = evt.endpoint_id();
                    let info = TransferEventInfo {
                        completion_code: evt.completion_code(),
                        residual: evt.transfer_residual(),
                        trb_ptr: evt.param(),
                    };
                    if ev_slot == slot_id && ev_dci == dci {
                        return Ok(Some(info));
                    }
                    self.pending_events.push(PendingTransferEvent {
                        slot_id: ev_slot,
                        dci: ev_dci,
                        completion_code: info.completion_code,
                        residual: info.residual,
                        trb_ptr: info.trb_ptr,
                    });
                }
            }
            core::hint::spin_loop();
        }
        Ok(None)
    }

    fn reset_port(&mut self, port: u8) -> Option<u8> {
        let sc = self.read_portsc(port);
        if sc & PORTSC_CCS == 0 {
            return None;
        }

        // USB 3.0 SuperSpeed ports train automatically and are already enabled
        // (PED == 1, PR == 0). Do not force a port reset on an enabled port.
        if (sc & PORTSC_PED) != 0 && (sc & PORTSC_PR) == 0 {
            if (sc & PORTSC_RW1C_MASK) != 0 {
                self.write_portsc(port, sc | PORTSC_PP);
            }
            let speed = ((sc & PORTSC_SPEED_MASK) >> PORTSC_SPEED_SHIFT) as u8;
            return Some(speed);
        }

        // USB 2.0 ports start disabled (PED == 0): assert Port Reset (PR) and
        // wait specifically for Port Reset Change (PRC) with PR cleared.
        let write_val = (sc & !(PORTSC_RW1C_MASK | PORTSC_PED)) | PORTSC_PP | PORTSC_PR;
        self.write_portsc(port, write_val);

        for _ in 0..(WAIT_LIMIT * 4) {
            let cur = self.read_portsc(port);
            if (cur & PORTSC_PRC) != 0 && (cur & PORTSC_PR) == 0 {
                // Acknowledge PRC (and any CSC/WRC)
                self.write_portsc(port, (cur & !PORTSC_RW1C_MASK) | PORTSC_PP | PORTSC_PRC | PORTSC_CSC);
                if (cur & PORTSC_CCS) == 0 || (cur & PORTSC_PED) == 0 {
                    return None;
                }
                delay_ms(10); // USB reset recovery before SET_ADDRESS
                let speed = ((cur & PORTSC_SPEED_MASK) >> PORTSC_SPEED_SHIFT) as u8;
                return Some(speed);
            }
            core::hint::spin_loop();
        }
        None
    }

    /// Force a real port reset before retrying Address Device on a fresh slot.
    /// USB 2 ports use PR/PRC; SuperSpeed ports use WPR/WRC.
    fn reset_port_for_recovery(&mut self, port: u8, speed: u8) -> Option<u8> {
        let sc = self.read_portsc(port);
        if sc & PORTSC_CCS == 0 {
            return None;
        }

        if speed >= 4 {
            let value = (sc & !(PORTSC_RW1C_MASK | PORTSC_PED | PORTSC_PR | PORTSC_WPR))
                | PORTSC_PP
                | PORTSC_WPR;
            self.write_portsc(port, value);
            for _ in 0..(WAIT_LIMIT * 4) {
                let cur = self.read_portsc(port);
                if (cur & PORTSC_WRC) != 0 && (cur & PORTSC_WPR) == 0 {
                    self.write_portsc(
                        port,
                        (cur & !PORTSC_RW1C_MASK) | PORTSC_PP | PORTSC_WRC,
                    );
                    delay_ms(10);
                    let after = self.read_portsc(port);
                    if (after & PORTSC_CCS) != 0 && (after & PORTSC_PED) != 0 {
                        return Some(((after & PORTSC_SPEED_MASK) >> PORTSC_SPEED_SHIFT) as u8);
                    }
                    return None;
                }
                core::hint::spin_loop();
            }
        } else {
            let value = (sc & !(PORTSC_RW1C_MASK | PORTSC_PED | PORTSC_PR | PORTSC_WPR))
                | PORTSC_PP
                | PORTSC_PR;
            self.write_portsc(port, value);
            for _ in 0..(WAIT_LIMIT * 4) {
                let cur = self.read_portsc(port);
                if (cur & PORTSC_PRC) != 0 && (cur & PORTSC_PR) == 0 {
                    self.write_portsc(
                        port,
                        (cur & !PORTSC_RW1C_MASK) | PORTSC_PP | PORTSC_PRC,
                    );
                    delay_ms(10);
                    let after = self.read_portsc(port);
                    if (after & PORTSC_CCS) != 0 && (after & PORTSC_PED) != 0 {
                        return Some(((after & PORTSC_SPEED_MASK) >> PORTSC_SPEED_SHIFT) as u8);
                    }
                    return None;
                }
                core::hint::spin_loop();
            }
        }

        crate::serial_println!("[xHCI] port {}: recovery reset timed out (PORTSC={:#010x})", port, self.read_portsc(port));
        None
    }

    fn enable_slot(&mut self) -> Result<u8, UsbError> {
        crate::serial_println!("[xHCI] Enable Slot: submitting command");
        let mut trb = Trb::zero();
        trb.control = TRB_TYPE_ENABLE_SLOT << 10;
        let evt = self.send_command(trb).map_err(|e| {
            crate::serial_println!("[xHCI] Enable Slot failed: {:?}", e);
            e
        })?;
        let slot_id = evt.slot_id();
        crate::serial_println!("[xHCI] Enable Slot returned slot={}", slot_id);
        if slot_id == 0 || usize::from(slot_id) >= MAX_TRACKED_SLOTS {
            return Err(UsbError::InvalidSlot);
        }
        Ok(slot_id)
    }

    /// Release a slot after a failed Address Device or other unrecoverable setup error.
    fn disable_slot(&mut self, slot_id: u8) -> Result<(), UsbError> {
        let idx = usize::from(slot_id);
        if slot_id == 0 || idx >= MAX_TRACKED_SLOTS {
            return Err(UsbError::InvalidSlot);
        }

        crate::serial_println!("[xHCI] Disable Slot: slot={} submitting", slot_id);
        let mut cmd = Trb::zero();
        cmd.control = (TRB_TYPE_DISABLE_SLOT << 10) | (u32::from(slot_id) << 24);
        self.send_command(cmd)?;

        // The controller has released the slot; now discard its software state.
        unsafe { write_volatile(self.dcbaa_virt.add(idx), 0) };
        // Only a successful Disable Slot guarantees that DMA has stopped.
        let slot = &self.slots[idx];
        let layout = Layout::from_size_align(4096, 4096).unwrap();
        unsafe {
            if !slot._dev_ctx_virt.is_null() {
                dealloc(slot._dev_ctx_virt, layout);
            }
            for ring in slot.ep_rings.iter().flatten() {
                dealloc(ring.virt.cast(), layout);
            }
            for &(ptr, _, _) in self.int_in_bufs[idx].iter().flatten() {
                dealloc(ptr, layout);
            }
            if let Some((ptr, _)) = slot.bulk_dma {
                dealloc(ptr, layout);
            }
        }
        self.slots[idx] = SlotState::empty();
        self.int_in_pending[idx] = [false; MAX_ENDPOINTS_PER_SLOT];
        self.int_in_bufs[idx] = [None; MAX_ENDPOINTS_PER_SLOT];
        self.pending_events.retain(|event| event.slot_id != slot_id);
        crate::serial_println!("[xHCI] Disable Slot: slot={} released", slot_id);
        Ok(())
    }

    fn address_device(&mut self, slot_id: u8, port: u8, speed: u8) -> Result<(), UsbError> {
        let idx = usize::from(slot_id);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS {
            return Err(UsbError::InvalidSlot);
        }

        let (dev_ctx_virt, dev_ctx_phys) = alloc_dma_page().ok_or(UsbError::NoMemory)?;
        let ep0_ring = TransferRing::new().ok_or(UsbError::NoMemory)?;
        let mps = default_ep0_mps(speed);

        self.clear_input_ctx();
        let icc = self.input_ctx_mut(0);
        let sc = self.input_ctx_mut(1);
        let ep0 = self.input_ctx_mut(2);
        unsafe {
            // Add Slot Context and EP0 Context.
            write_volatile(icc.add(1), (1 << 0) | (1 << 1));
            write_volatile(sc.add(0), (1u32 << 27) | (u32::from(speed) << 20));
            write_volatile(sc.add(1), u32::from(port + 1) << 16);
            write_volatile(
                ep0.add(1),
                (u32::from(mps) << 16) | (u32::from(EP_TYPE_CONTROL) << 3) | (3 << 1),
            );
            let dq = ep0_ring.dequeue_ptr_with_cycle();
            write_volatile(ep0.add(2), dq as u32);
            write_volatile(ep0.add(3), (dq >> 32) as u32);
            write_volatile(ep0.add(4), 8);
            write_volatile(self.dcbaa_virt.add(idx), dev_ctx_phys);
        }

        self.slots[idx] = SlotState {
            active: true,
            port,
            speed,
            context_entries: 1,
            ep0_max_packet: mps,
            _dev_ctx_virt: dev_ctx_virt,
            _dev_ctx_phys: dev_ctx_phys,
            bulk_dma: None,
            ep_rings: [const { None }; MAX_ENDPOINTS_PER_SLOT],
        };
        self.slots[idx].ep_rings[1] = Some(ep0_ring);

        let mut cmd = Trb::zero();
        cmd.set_param(self.input_ctx_phys);
        cmd.control = (TRB_TYPE_ADDRESS_DEVICE << 10) | (u32::from(slot_id) << 24);
        crate::serial_println!(
            "[xHCI] port {} slot {}: Address Device (BSR=0) submitting",
            port, slot_id
        );
        self.send_command(cmd).map_err(|e| {
            crate::serial_println!(
                "[xHCI] port {} slot {}: Address Device failed: {:?}",
                port, slot_id, e
            );
            e
        })?;

        crate::serial_println!("[xHCI] port {} slot {}: Address Device OK", port, slot_id);
        delay_ms(10);
        Ok(())
    }

    pub fn update_ep0_max_packet(&mut self, slot_id: u8, mps: u16) -> Result<(), UsbError> {
        let idx = usize::from(slot_id);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS || !self.slots[idx].active {
            return Err(UsbError::InvalidSlot);
        }
        if self.slots[idx].ep0_max_packet == mps || mps == 0 {
            return Ok(());
        }
        self.clear_input_ctx();
        let icc = self.input_ctx_mut(0);
        unsafe { write_volatile(icc.add(1), 1 << 1) }; // EP0 only
        let ep0 = self.input_ctx_mut(2);
        unsafe {
            write_volatile(
                ep0.add(1),
                (u32::from(mps) << 16) | (u32::from(EP_TYPE_CONTROL) << 3) | (3 << 1),
            );
        }
        let mut cmd = Trb::zero();
        cmd.set_param(self.input_ctx_phys);
        cmd.control = (TRB_TYPE_EVALUATE_CONTEXT << 10) | (u32::from(slot_id) << 24);
        self.send_command(cmd)?;
        self.slots[idx].ep0_max_packet = mps;
        Ok(())
    }

    pub fn control_transfer(
        &mut self,
        slot_id: u8,
        setup: [u8; 8],
        data_in: bool,
        mut data_buf: Option<&mut [u8]>,
    ) -> Result<usize, UsbError> {
        let idx = usize::from(slot_id);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS || !self.slots[idx].active {
            return Err(UsbError::InvalidSlot);
        }

        let data_len = data_buf.as_ref().map_or(0, |b| b.len());
        if data_len > 4096 {
            return Err(UsbError::NotSupported);
        }

        if !data_in && data_len > 0 {
            if let Some(ref buf) = data_buf {
                unsafe {
                    core::ptr::copy_nonoverlapping(buf.as_ptr(), self.dma_buf_virt, data_len);
                }
            }
        }

        let trt: u32 = if data_len == 0 {
            0 // No Data Stage
        } else if data_in {
            3 // IN Data Stage
        } else {
            2 // OUT Data Stage
        };

        let setup_lo = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
        let setup_hi = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);

        let ep0 = self.slots[idx].ep_rings[1]
            .as_mut()
            .ok_or(UsbError::InvalidEndpoint)?;

        // Setup Stage TRB
        let mut setup_trb = Trb::zero();
        setup_trb.param_lo = setup_lo;
        setup_trb.param_hi = setup_hi;
        setup_trb.status = 8; // TRB transfer length = 8
        setup_trb.control =
            (TRB_TYPE_SETUP_STAGE << 10) |  TRB_IDT | (trt << 16);
        // Keep Setup software-owned until the entire control transfer is visible.
        let setup_trb_ptr = ep0.push_with_cycle(setup_trb, true);
        let setup_index = ep0.enqueue - 1;
        let setup_control = setup_trb.control | u32::from(ep0.cycle);

        // The single Data TRB ends its own stage. Setup and Status are separate TDs.
        let data_trb_ptr = if data_len > 0 {
            let mut data_trb = Trb::zero();
            data_trb.set_param(self.dma_buf_phys);
            data_trb.status = data_len as u32;
            data_trb.control =
                (TRB_TYPE_DATA_STAGE << 10) |  if data_in { TRB_DIR_IN } else { 0 };
            Some(ep0.push(data_trb))
        } else {
            None
        };

        // Status Stage TRB (direction is IN if no data stage or OUT data stage)
        let status_dir_in = data_len == 0 || !data_in;
        let mut status_trb = Trb::zero();
        status_trb.control =
            (TRB_TYPE_STATUS_STAGE << 10) | TRB_IOC | if status_dir_in { TRB_DIR_IN } else { 0 };
        let status_trb_ptr = ep0.push(status_trb);

        fence(Ordering::Release);
        unsafe {
            let first = ep0.virt.add(setup_index);
            write_volatile(core::ptr::addr_of_mut!((*first).control), setup_control);
            self.ring_doorbell(slot_id, 1);
        }

        let request = setup[1];
        let desc_type = if request == 6 { setup[3] } else { 0 };
        crate::serial_println!(
            "[xHCI] slot {}: control transfer req={} desc_type={} len={} dir={} setup={:#x} status={:#x} buf={:#x}",
            slot_id, request, desc_type, data_len, if data_in { "IN" } else { "OUT" },
            setup_trb_ptr, status_trb_ptr, self.dma_buf_phys
        );
        let event = self
            .wait_transfer_event(slot_id, 1, WAIT_LIMIT)
            .map_err(|e| {
                crate::serial_println!("[xHCI] slot {}: control transfer req={} event wait failed: {:?}", slot_id, request, e);
                e
            })?
            .ok_or_else(|| {
                crate::serial_println!("[xHCI] slot {}: control transfer req={} timed out", slot_id, request);
                UsbError::Timeout
            })?;
        let cc = event.completion_code;
        let residual = event.residual;
        let stage = if event.trb_ptr == setup_trb_ptr {
            "Setup"
        } else if Some(event.trb_ptr) == data_trb_ptr {
            "Data"
        } else if event.trb_ptr == status_trb_ptr {
            "Status"
        } else {
            "unknown"
        };
        crate::serial_println!(
            "[xHCI] slot {}: control event req={} cc={} residual={} trb_ptr={:#018x} stage={}",
            slot_id, request, cc, residual, event.trb_ptr, stage
        );
        if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
            crate::serial_println!("[xHCI] slot {}: control transfer req={} failed at {} stage cc={} residual={} trb_ptr={:#018x}", slot_id, request, stage, cc, residual, event.trb_ptr);
            if cc == 6 {
                return Err(UsbError::Stall);
            }
            return Err(UsbError::TransferError(cc));
        }
        crate::serial_println!("[xHCI] slot {}: control transfer req={} OK transferred={}", slot_id, request, data_len.saturating_sub(residual));

        let transferred = data_len.saturating_sub(residual);
        if data_in && transferred > 0 {
            if let Some(ref mut buf) = data_buf {
                unsafe {
                    core::ptr::copy_nonoverlapping(self.dma_buf_virt, buf.as_mut_ptr(), transferred);
                }
            }
        }
        Ok(transferred)
    }

    /// Configure a Bulk or Interrupt endpoint and return its DCI (Device Context Index).
    pub fn configure_endpoint(
        &mut self,
        slot_id: u8,
        ep_addr: u8,
        ep_type: u8,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<u8, UsbError> {
        let idx = usize::from(slot_id);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS || !self.slots[idx].active {
            return Err(UsbError::InvalidSlot);
        }
        let ep_num = ep_addr & 0x0F;
        let is_in = (ep_addr & 0x80) != 0;
        let dci = ep_num * 2 + u8::from(is_in);
        if dci < 2 || usize::from(dci) >= MAX_ENDPOINTS_PER_SLOT {
            return Err(UsbError::InvalidEndpoint);
        }

        if self.slots[idx].ep_rings[usize::from(dci)].is_some() {
            return Err(UsbError::InvalidEndpoint);
        }
        let ring = TransferRing::new().ok_or(UsbError::NoMemory)?;
        let dq = ring.dequeue_ptr_with_cycle();

        let new_entries = self.slots[idx].context_entries.max(dci);
        let speed = self.slots[idx].speed;
        let port = self.slots[idx].port;

        self.clear_input_ctx();

        // Add Slot Context (bit 0) and new Endpoint Context (bit dci)
        let icc = self.input_ctx_mut(0);
        unsafe {
            write_volatile(icc.add(1), (1 << 0) | (1 << dci));
        }

        // Copy existing Output Slot Context into Input Slot Context (index 1)
        // so Intel xHCI controllers preserve all slot routing fields.
        let sc = self.input_ctx_mut(1);
        unsafe {
            let out_sc = self.slots[idx]._dev_ctx_virt.cast::<u32>();
            for dw in 0..8 {
                write_volatile(sc.add(dw), read_volatile(out_sc.add(dw)));
            }
            let dw0 = read_volatile(sc.add(0)) & !(0x1F << 27);
            write_volatile(sc.add(0), dw0 | (u32::from(new_entries) << 27));
        }

        // Endpoint Context (index 1 + dci)
        let xhci_interval = if matches!(ep_type, EP_TYPE_INTERRUPT_IN | EP_TYPE_INTERRUPT_OUT) {
            if speed >= 3 {
                interval.clamp(1, 16) - 1
            } else {
                // Convert FS/LS bInterval (ms) to xHCI 125us microframe exponent
                let mut exp = 3u8;
                let mut ms = interval.max(1);
                while ms > 1 && exp < 10 {
                    ms >>= 1;
                    exp += 1;
                }
                exp
            }
        } else {
            0
        };

        let ep = self.input_ctx_mut(1 + usize::from(dci));
        unsafe {
            // DW0: Interval (bits 23:16)
            write_volatile(ep.add(0), u32::from(xhci_interval) << 16);
            // DW1: MaxPacketSize (bits 31:16), EP Type (bits 5:3), CErr = 3 (bits 2:1)
            write_volatile(
                ep.add(1),
                (u32::from(max_packet_size) << 16) | (u32::from(ep_type) << 3) | (3 << 1),
            );
            // DW2/DW3: TR Dequeue Pointer | DCS
            write_volatile(ep.add(2), dq as u32);
            write_volatile(ep.add(3), (dq >> 32) as u32);
            // Interrupt endpoints also need Max ESIT Payload in DW4[31:16].
            let mut dw4 = u32::from(max_packet_size);
            if matches!(ep_type, EP_TYPE_INTERRUPT_IN | EP_TYPE_INTERRUPT_OUT) {
                dw4 |= dw4 << 16;
            }
            write_volatile(ep.add(4), dw4);
        }

        let mut cmd = Trb::zero();
        cmd.set_param(self.input_ctx_phys);
        cmd.control = (TRB_TYPE_CONFIGURE_ENDPOINT << 10) | (u32::from(slot_id) << 24);
        // Keep ownership even on timeout until Disable Slot stops all DMA.
        self.slots[idx].ep_rings[usize::from(dci)] = Some(ring);
        crate::serial_println!(
            "[xHCI] slot {} port {}: Configure Endpoint addr={:#04x} dci={} type={} mps={} interval={}",
            slot_id, port, ep_addr, dci, ep_type, max_packet_size, interval
        );
        self.send_command(cmd).map_err(|e| {
            crate::serial_println!("[xHCI] slot {} port {}: Configure Endpoint dci={} failed: {:?}", slot_id, port, dci, e);
            e
        })?;
        crate::serial_println!("[xHCI] slot {} port {}: Configure Endpoint dci={} OK", slot_id, port, dci);

        self.slots[idx].context_entries = new_entries;
        Ok(dci)
    }

    /// Quiesce both BOT rings before resetting the device. Stop completions
    /// can enqueue a final transfer event for the cancelled request.
    pub(super) fn stop_bulk(&mut self, slot: u8, endpoints: [u8; 2]) -> Result<(), UsbError> {
        for dci in endpoints {
            let ctx = self.slots[slot as usize]._dev_ctx_virt;
            let state = unsafe {
                read_volatile(ctx.add(self.ctx_size * dci as usize).cast::<u32>()) & 7
            };
            match state {
                1 => {
                    let mut cmd = Trb::zero();
                    cmd.control = (TRB_TYPE_STOP_ENDPOINT << 10)
                        | (u32::from(dci) << 16) | (u32::from(slot) << 24);
                    self.send_command(cmd)?;
                }
                2 | 3 => {} // Halted or stopped
                _ => return Err(UsbError::InvalidEndpoint),
            }
        }
        self.pending_events.retain(|e| e.slot_id != slot || !endpoints.contains(&e.dci));
        Ok(())
    }

    /// Drop and re-add the stopped endpoints to restart at DATA0 with empty rings.
    pub(super) fn restart_bulk(&mut self, slot: u8, endpoints: [u8; 2]) -> Result<(), UsbError> {
        self.clear_input_ctx();
        let out = self.slots[slot as usize]._dev_ctx_virt;
        let mask = (1u32 << endpoints[0]) | (1u32 << endpoints[1]);
        let icc = self.input_ctx_mut(0);
        let sc = self.input_ctx_mut(1);
        unsafe {
            write_volatile(icc, mask);
            write_volatile(icc.add(1), mask | 1);
            for i in 0..3 {
                write_volatile(sc.add(i), read_volatile(out.cast::<u32>().add(i)));
            }
        }
        for dci in endpoints {
            let ep = self.input_ctx_mut(1 + dci as usize);
            let ring = self.slots[slot as usize].ep_rings[dci as usize]
                .as_mut().ok_or(UsbError::InvalidEndpoint)?;
            ring.enqueue = 0;
            ring.cycle = true;
            let dq = ring.dequeue_ptr_with_cycle();
            unsafe {
                core::ptr::write_bytes(ring.virt, 0, RING_TRB_COUNT);
                let old = out.add(self.ctx_size * dci as usize).cast::<u32>();
                write_volatile(ep.add(1), read_volatile(old.add(1)));
                write_volatile(ep.add(2), dq as u32);
                write_volatile(ep.add(3), (dq >> 32) as u32);
                write_volatile(ep.add(4), read_volatile(old.add(4)));
            }
        }
        let mut cmd = Trb::zero();
        cmd.control = (TRB_TYPE_CONFIGURE_ENDPOINT << 10) | (u32::from(slot) << 24);
        cmd.set_param(self.input_ctx_phys);
        self.send_command(cmd)?;
        Ok(())
    }

    /// Perform a synchronous Bulk transfer (IN or OUT) using the controller's DMA buffer.
    pub fn bulk_transfer(
        &mut self,
        slot_id: u8,
        dci: u8,
        data: &mut [u8],
        is_in: bool,
    ) -> Result<usize, UsbError> {
        let idx = usize::from(slot_id);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS || !self.slots[idx].active {
            return Err(UsbError::InvalidSlot);
        }
        let dci_idx = usize::from(dci);
        if dci_idx < 2 || dci_idx >= MAX_ENDPOINTS_PER_SLOT {
            return Err(UsbError::InvalidEndpoint);
        }

        // A timed-out transfer can still DMA. Keep its page separate from EP0.
        let (bulk_virt, bulk_phys) = match self.slots[idx].bulk_dma {
            Some(page) => page,
            None => {
                let page = alloc_dma_page().ok_or(UsbError::NoMemory)?;
                self.slots[idx].bulk_dma = Some(page);
                page
            }
        };
        let mut total_transferred = 0usize;
        let total_len = data.len();

        while total_transferred < total_len {
            let chunk = (total_len - total_transferred).min(4096);
            if !is_in {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr().add(total_transferred),
                        bulk_virt,
                        chunk,
                    );
                }
            }

            let ring = self.slots[idx].ep_rings[dci_idx]
                .as_mut()
                .ok_or(UsbError::InvalidEndpoint)?;
            let mut trb = Trb::zero();
            trb.set_param(bulk_phys);
            trb.status = chunk as u32;
            trb.control = (TRB_TYPE_NORMAL << 10) | TRB_IOC | if is_in { TRB_ISP } else { 0 };
            let expected = ring.push(trb);
            unsafe { self.ring_doorbell(slot_id, u32::from(dci)) };

            // Poll quickly for normal transfers. MFINDEX advances every 125 us
            // and wraps at 14 bits. Bound polling even if the controller stops.
            let mut last = unsafe { read_volatile(self.rt_base as *const u32) };
            let mut ticks = 0u32;
            let mut completed = None;
            let mut stalled = 0;
            let mut notified_again = false;
            let mut unexpected = None;
            loop {
                if let Some(event) = self.wait_transfer_event(slot_id, dci, 1024)? {
                    if event.trb_ptr == expected {
                        completed = Some(event);
                        break;
                    }
                    unexpected = Some((event.trb_ptr, event.completion_code));
                }
                let now = unsafe { read_volatile(self.rt_base as *const u32) };
                let delta = now.wrapping_sub(last) & 0x3fff;
                stalled = if delta == 0 { stalled + 1 } else { 0 };
                ticks += delta;
                last = now;
                if !notified_again && ticks >= 50 * 8 {
                    // Re-notify the endpoint once without queuing a duplicate
                    // command or changing ownership of any TRB.
                    unsafe { self.ring_doorbell(slot_id, u32::from(dci)) };
                    notified_again = true;
                }
                if ticks >= 5_000 * 8 || stalled >= 10_000 {
                    break;
                }
            }
            let Some(event) = completed else {
                // This slot retains its page until both endpoints are quiescent.
                crate::serial_println!("[xHCI] bulk timeout slot={} dci={} bytes={} ms={} trb={:#x}",
                    slot_id, dci, chunk, ticks / 8, expected);
                let ep = unsafe {
                    self.slots[idx]._dev_ctx_virt.add(self.ctx_size * dci_idx).cast::<u32>()
                };
                let state = unsafe { read_volatile(ep) & 7 };
                let dq = unsafe {
                    u64::from(read_volatile(ep.add(2))) | (u64::from(read_volatile(ep.add(3))) << 32)
                };
                crate::serial_println!("[xHCI] ep_state={} dequeue={:#x} unexpected={:x?} USBSTS={:#x}",
                    state, dq, unexpected, unsafe { self.read_op(OP_USBSTS) });
                return Err(UsbError::Timeout);
            };
            let cc = event.completion_code;
            let residual = event.residual;
            if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
                crate::serial_println!(
                    "[xHCI] bulk transfer failed slot={} dci={} cc={} residual={} trb_ptr={:#018x}",
                    slot_id, dci, cc, residual, event.trb_ptr
                );
                if cc == 6 {
                    return Err(UsbError::Stall);
                }
                return Err(UsbError::TransferError(cc));
            }
            let xfer = chunk.saturating_sub(residual);
            if is_in && xfer > 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bulk_virt,
                        data.as_mut_ptr().add(total_transferred),
                        xfer,
                    );
                }
            }
            total_transferred += xfer;
            if cc == CC_SHORT_PACKET || xfer < chunk {
                break;
            }
        }

        Ok(total_transferred)
    }

    /// Non-blocking poll of an Interrupt IN endpoint (used by the HID service task).
    /// Submits a Normal TRB if none is in flight, checks the Event Ring for completion,
    /// and returns `Ok(Some(len))` when a new report has been copied into `out`.
    pub fn poll_interrupt_in(
        &mut self,
        slot_id: u8,
        dci: u8,
        out: &mut [u8],
    ) -> Result<Option<usize>, UsbError> {
        let idx = usize::from(slot_id);
        let dci_idx = usize::from(dci);
        if idx == 0 || idx >= MAX_TRACKED_SLOTS || !self.slots[idx].active {
            return Err(UsbError::InvalidSlot);
        }
        if dci_idx < 2 || dci_idx >= MAX_ENDPOINTS_PER_SLOT {
            return Err(UsbError::InvalidEndpoint);
        }

        let (buf_virt, buf_phys, buf_cap) = match self.int_in_bufs[idx][dci_idx] {
            Some(entry) => entry,
            None => {
                let (v, p) = alloc_dma_page().ok_or(UsbError::NoMemory)?;
                let cap = out.len().min(64).max(8);
                let entry = (v, p, cap);
                self.int_in_bufs[idx][dci_idx] = Some(entry);
                entry
            }
        };
        let req_len = out.len().min(buf_cap);

        let queue_read = |ctrl: &mut Self| -> Result<(), UsbError> {
            let ring = ctrl.slots[idx].ep_rings[dci_idx]
                .as_mut()
                .ok_or(UsbError::InvalidEndpoint)?;
            let mut trb = Trb::zero();
            trb.set_param(buf_phys);
            trb.status = req_len as u32;
            trb.control = (TRB_TYPE_NORMAL << 10) | TRB_IOC | TRB_ISP;
            ring.push(trb);
            ctrl.int_in_pending[idx][dci_idx] = true;
            unsafe { ctrl.ring_doorbell(slot_id, u32::from(dci)) };
            Ok(())
        };
        if !self.int_in_pending[idx][dci_idx] {
            queue_read(self)?;
        }

        if let Some(event) = self.wait_transfer_event(slot_id, dci, SHORT_POLL_LIMIT)? {
            self.int_in_pending[idx][dci_idx] = false;
            let cc = event.completion_code;
            let residual = event.residual;
            if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
                crate::serial_println!(
                    "[xHCI] interrupt transfer failed slot={} dci={} cc={} residual={} trb_ptr={:#018x}",
                    slot_id, dci, cc, residual, event.trb_ptr
                );
                return Err(UsbError::TransferError(cc));
            }
            let xfer = req_len.saturating_sub(residual);
            if xfer > 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(buf_virt, out.as_mut_ptr(), xfer);
                }
                // Arm the next read before the service task sleeps. Otherwise
                // the device accumulates movement for an extra scheduler tick.
                queue_read(self)?;
                return Ok(Some(xfer));
            }
        }
        Ok(None)
    }
}

/// Probe PCI for an xHCI controller, initialize it, and reset/address all connected ports.
/// Returns `true` if an xHCI controller was initialized.
pub fn probe() -> bool {
    if CONTROLLER.get().is_some() {
        return true;
    }

    let Some(addr) = find_xhci_pci() else {
        return false;
    };

    if !pci::enable_memory_and_bus_master(addr) {
        return false;
    }

    let Some(bar0) = pci::bar_base(addr, 0) else {
        return false;
    };

    // Map initial page to read capability registers
    let Ok(cap_base) = map_mmio_range(bar0, 4096) else {
        return false;
    };

    let caplength = unsafe { read_volatile((cap_base + CAP_CAPLENGTH) as *const u8) } as usize;
    let hcsparams1 = unsafe { read_volatile((cap_base + CAP_HCSPARAMS1) as *const u32) };
    let hcsparams2 = unsafe { read_volatile((cap_base + CAP_HCSPARAMS2) as *const u32) };
    let hccparams1 = unsafe { read_volatile((cap_base + CAP_HCCPARAMS1) as *const u32) };
    let dma_64bit = hccparams1 & 1 != 0; // HCCPARAMS1.AC64
    DMA_64BIT.store(dma_64bit, Ordering::Release);
    crate::gop_println!("[xHCI] HCCPARAMS1={:#010x}, 64-bit DMA={}", hccparams1, dma_64bit);
    let dboff = unsafe { read_volatile((cap_base + CAP_DBOFF) as *const u32) } as usize;
    let rtsoff = unsafe { read_volatile((cap_base + CAP_RTSOFF) as *const u32) } as usize;

    let max_slots = (hcsparams1 & 0xFF) as u8;
    let max_intrs = ((hcsparams1 >> 8) & 0x7FF) as usize;
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as u8;
    let ctx_size = if hccparams1 & (1 << 2) != 0 { 64 } else { 32 };

    // Calculate total BAR0 span covering Operational + Runtime + Doorbell offsets
    let op_end = caplength + OP_PORTSC_BASE + usize::from(max_ports) * OP_PORT_STRIDE;
    let rt_end = rtsoff + 0x20 + max_intrs.max(1) * 0x20;
    let db_end = dboff + (usize::from(max_slots) + 1) * 4;
    let total_span = op_end.max(rt_end).max(db_end).max(4 * 4096);
    if map_mmio_range(bar0, total_span).is_err() {
        return false;
    }

    // BIOS/OS handoff (essential on real UEFI PCs). Do not touch the
    // controller if firmware has not released ownership.
    if let Err(e) = bios_os_handoff(cap_base, bar0, hccparams1) {
        crate::gop_println!("[xHCI] BIOS/OS handoff failed: {:?}", e);
        return false;
    }

    let op_base = cap_base + caplength;
    let rt_base = cap_base + rtsoff;
    let db_base = cap_base + dboff;

    // Halt controller
    unsafe {
        let cmd = read_volatile((op_base + OP_USBCMD) as *const u32);
        write_volatile((op_base + OP_USBCMD) as *mut u32, cmd & !USBCMD_RS);
        let mut halted = false;
        for _ in 0..CONTROLLER_WAIT_LIMIT {
            if read_volatile((op_base + OP_USBSTS) as *const u32) & USBSTS_HCH != 0 {
                halted = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !halted {
            crate::gop_println!("[xHCI] controller did not halt (USBSTS={:#010x})",
                read_volatile((op_base + OP_USBSTS) as *const u32));
            return false;
        }

        // Reset controller. HCRST self-clears; CNR must also clear before
        // operational registers and DMA structures are used.
        write_volatile((op_base + OP_USBCMD) as *mut u32, USBCMD_HCRST);
        let mut reset_complete = false;
        for _ in 0..CONTROLLER_WAIT_LIMIT {
            let cmd = read_volatile((op_base + OP_USBCMD) as *const u32);
            let sts = read_volatile((op_base + OP_USBSTS) as *const u32);
            if cmd & USBCMD_HCRST == 0 && sts & USBSTS_CNR == 0 {
                reset_complete = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !reset_complete {
            crate::gop_println!("[xHCI] controller reset timed out (USBCMD={:#010x}, USBSTS={:#010x})",
                read_volatile((op_base + OP_USBCMD) as *const u32),
                read_volatile((op_base + OP_USBSTS) as *const u32));
            return false;
        }
    }

    // Allocate DMA rings & buffers (all single 4 KiB pages)
    let Some((dcbaa_raw, dcbaa_phys)) = alloc_dma_page() else {
        return false;
    };
    let dcbaa_virt = dcbaa_raw.cast::<u64>();

    // Allocate Scratchpad Buffers if advertised in HCSPARAMS2
    let scratch_hi = (hcsparams2 >> 21) & 0x1F;
    let scratch_lo = (hcsparams2 >> 27) & 0x1F;
    let max_scratchpad_bufs = ((scratch_hi << 5) | scratch_lo) as usize;
    if max_scratchpad_bufs > 0 {
        let Some((sp_array_raw, sp_array_phys)) = alloc_dma_page() else {
            return false;
        };
        let sp_array = sp_array_raw.cast::<u64>();
        for i in 0..max_scratchpad_bufs.min(512) {
            let Some((_, sp_phys)) = alloc_dma_page() else {
                return false;
            };
            unsafe { write_volatile(sp_array.add(i), sp_phys) };
        }
        unsafe { write_volatile(dcbaa_virt.add(0), sp_array_phys) };
    }

    let Some(cmd_ring) = TransferRing::new() else {
        return false;
    };
    let Some((evt_raw, evt_phys)) = alloc_dma_page() else {
        return false;
    };
    let Some((erst_raw, erst_phys)) = alloc_dma_page() else {
        return false;
    };
    let Some((dma_buf_virt, dma_buf_phys)) = alloc_dma_page() else {
        return false;
    };
    let Some((input_ctx_virt, input_ctx_phys)) = alloc_dma_page() else {
        return false;
    };

    let erst_virt = erst_raw.cast::<ErstEntry>();
    unsafe {
        write_volatile(
            erst_virt,
            ErstEntry {
                base_lo: evt_phys as u32,
                base_hi: (evt_phys >> 32) as u32,
                size: RING_TRB_COUNT as u32,
                reserved: 0,
            },
        );
    }

    let slots_en = max_slots.min((MAX_TRACKED_SLOTS - 1) as u8);
    unsafe {
        // Configure MaxSlotsEn
        write_volatile((op_base + OP_CONFIG) as *mut u32, u32::from(slots_en));

        // Program DCBAAP
        write_volatile((op_base + OP_DCBAAP) as *mut u32, dcbaa_phys as u32);
        write_volatile(
            (op_base + OP_DCBAAP + 4) as *mut u32,
            (dcbaa_phys >> 32) as u32,
        );

        // Program CRCR (Command Ring Control Register) with RCS = 1
        let crcr = cmd_ring.phys | 1;
        write_volatile((op_base + OP_CRCR) as *mut u32, crcr as u32);
        write_volatile((op_base + OP_CRCR + 4) as *mut u32, (crcr >> 32) as u32);

        // Program Event Ring on Interrupter 0
        let ir0 = rt_base + 0x20;
        write_volatile((ir0 + IR_ERSTSZ) as *mut u32, 1);
        write_volatile((ir0 + IR_ERDP) as *mut u32, evt_phys as u32);
        write_volatile((ir0 + IR_ERDP + 4) as *mut u32, (evt_phys >> 32) as u32);
        write_volatile((ir0 + IR_ERSTBA) as *mut u32, erst_phys as u32);
        write_volatile((ir0 + IR_ERSTBA + 4) as *mut u32, (erst_phys >> 32) as u32);
        write_volatile((ir0 + IR_IMAN) as *mut u32, 0);

        // Start controller (we poll Event Ring, no interrupt needed)
        write_volatile((op_base + OP_USBCMD) as *mut u32, USBCMD_RS | USBCMD_INTE);
        for _ in 0..WAIT_LIMIT {
            if read_volatile((op_base + OP_USBSTS) as *const u32) & USBSTS_HCH == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    let mut ctrl = XhciController {
        _cap_base: cap_base,
        op_base,
        rt_base,
        db_base,
        max_slots: slots_en,
        max_ports,
        ctx_size,
        dcbaa_virt,
        _dcbaa_phys: dcbaa_phys,
        cmd_ring,
        evt_ring_virt: evt_raw.cast::<Trb>(),
        evt_ring_phys: evt_phys,
        evt_dequeue: 0,
        evt_cycle: true,
        _erst_virt: erst_virt,
        _erst_phys: erst_phys,
        dma_buf_virt,
        dma_buf_phys,
        input_ctx_virt,
        input_ctx_phys,
        slots: (0..MAX_TRACKED_SLOTS).map(|_| SlotState::empty()).collect(),
        pending_events: Vec::new(),
        int_in_pending: [[false; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
        int_in_bufs: alloc::vec![[None; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
    };

    // Ensure all ports are powered on (PORTSC.PP = 1) after controller reset
    for port in 0..ctrl.max_ports {
        let sc = ctrl.read_portsc(port);
        if sc & PORTSC_PP == 0 {
            ctrl.write_portsc(port, (sc & !PORTSC_RW1C_MASK) | PORTSC_PP);
        }
    }
    // Wait ~50 ms (each port 0x80 write is ~1 us on x86) for port power & USB debounce
    unsafe {
        let mut delay_port = x86_64::instructions::port::Port::<u8>::new(0x80);
        for _ in 0..50_000 {
            delay_port.write(0);
        }
    }

    // Scan PORTSC registers for connected devices, reset, Enable Slot, Address Device
    let mut connected = Vec::new();
    for port in 0..ctrl.max_ports {
        let sc = ctrl.read_portsc(port);
        if sc & PORTSC_CCS == 0 {
            continue;
        }
        let Some(speed) = ctrl.reset_port(port) else {
            crate::gop_println!("[xHCI] port {} reset failed (sc={:#x})", port, sc);
            continue;
        };
        let Ok(slot_id) = ctrl.enable_slot() else {
            crate::gop_println!("[xHCI] port {} enable_slot failed", port);
            continue;
        };
        match ctrl.address_device(slot_id, port, speed) {
            Ok(()) => {
                connected.push(ConnectedSlot {
                    slot_id,
                    port,
                    speed,
                    ep0_max_packet_size: default_ep0_mps(speed),
                });
            }
            Err(first_err) => {
                crate::gop_println!(
                    "[xHCI] port {} slot {} Address Device failed: {:?}; disabling slot before one fresh-slot retry",
                    port, slot_id, first_err
                );
                match ctrl.disable_slot(slot_id) {
                    Err(disable_err) => {
                        crate::gop_println!(
                            "[xHCI] port {} slot {}: Disable Slot recovery failed: {:?}; not retrying",
                            port, slot_id, disable_err
                        );
                    }
                    Ok(()) => match ctrl.reset_port_for_recovery(port, speed) {
                        None => crate::gop_println!(
                            "[xHCI] port {}: physical port reset for recovery failed; not retrying",
                            port
                        ),
                        Some(recovered_speed) => match ctrl.enable_slot() {
                            Err(enable_err) => crate::gop_println!(
                                "[xHCI] port {}: fresh Enable Slot recovery failed: {:?}",
                                port, enable_err
                            ),
                            Ok(retry_slot) => {
                                crate::gop_println!(
                                    "[xHCI] port {}: retrying Address Device once with fresh slot {} after port reset (BSR=0 only)",
                                    port, retry_slot
                                );
                                match ctrl.address_device(retry_slot, port, recovered_speed) {
                                    Ok(()) => {
                                        crate::gop_println!(
                                            "[xHCI] port {}: fresh slot {} addressed successfully",
                                            port, retry_slot
                                        );
                                        connected.push(ConnectedSlot {
                                            slot_id: retry_slot,
                                            port,
                                            speed: recovered_speed,
                                            ep0_max_packet_size: default_ep0_mps(recovered_speed),
                                        });
                                    }
                                    Err(retry_err) => {
                                        crate::gop_println!(
                                            "[xHCI] port {} fresh slot {} Address Device retry failed: {:?}; disabling slot",
                                            port, retry_slot, retry_err
                                        );
                                        if let Err(disable_err) = ctrl.disable_slot(retry_slot) {
                                            crate::gop_println!(
                                                "[xHCI] port {} fresh slot {}: Disable Slot failed: {:?}",
                                                port, retry_slot, disable_err
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
    crate::gop_println!("[xHCI] ports={} connected={}", ctrl.max_ports, connected.len());

    crate::serial_println!(
        "[OK] xHCI initialized: max_slots={}, max_ports={}, ctx_size={}, {} device(s) addressed",
        ctrl.max_slots,
        ctrl.max_ports,
        ctrl.ctx_size,
        connected.len()
    );

    CONTROLLER.call_once(|| Mutex::new(ctrl));
    CONNECTED_SLOTS.call_once(|| Mutex::new(connected));
    true
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PortState {
    Empty,
    Settling(u64),
    Attached(u8),
    Failed,
    Reserved,
}

impl PortState {
    fn observe(self, sc: u32, now: u64) -> Self {
        if self == Self::Reserved {
            return self;
        }
        if sc & PORTSC_CCS == 0 {
            return Self::Empty;
        }
        // CSC also catches a quick replacement between two samples.
        if self == Self::Empty || sc & PORTSC_CSC != 0 {
            return Self::Settling(now);
        }
        self
    }
}

pub(super) struct PortMonitor {
    ports: Vec<PortState>,
    last_scan: u64,
}

impl PortMonitor {
    pub(super) fn new() -> Self {
        let count = with_controller(|ctrl| Ok(ctrl.max_ports)).unwrap_or(0);
        let mut ports = alloc::vec![PortState::Empty; usize::from(count)];
        let storage = super::msc::attached_slot();
        for slot in connected_slots() {
            ports[usize::from(slot.port)] = if Some(slot.slot_id) == storage {
                PortState::Reserved
            } else {
                PortState::Attached(slot.slot_id)
            };
        }
        Self { ports, last_scan: 0 }
    }

    pub(super) fn poll(&mut self) {
        use crate::time::timer::{ticks, TICKS_PER_SECOND};
        let now = ticks();
        if now.wrapping_sub(self.last_scan) < TICKS_PER_SECOND / 20 {
            return;
        }
        self.last_scan = now;
        for (index, state) in self.ports.iter_mut().enumerate() {
            if *state == PortState::Reserved {
                continue;
            }
            let port = index as u8;
            let Ok(sc) = with_controller(|ctrl| {
                let sc = ctrl.read_portsc(port);
                if sc & PORTSC_CSC != 0 {
                    ctrl.write_portsc(port, (sc & !PORTSC_RW1C_MASK) | PORTSC_CSC);
                }
                Ok(sc)
            }) else { return };
            let next = state.observe(sc, now);
            if let PortState::Attached(id) = *state && next != *state {
                super::hid::detach(id);
                CONNECTED_SLOTS.get().unwrap().lock().retain(|s| s.slot_id != id);
                if let Err(err) = with_controller(|ctrl| ctrl.disable_slot(id)) {
                    crate::serial_println!("[USB] disable slot {} failed: {:?}", id, err);
                    *state = PortState::Reserved;
                    continue;
                }
                crate::serial_println!("[USB] disconnected slot {}", id);
            }
            *state = next;
            let PortState::Settling(start) = next else { continue };
            if now.wrapping_sub(start) < TICKS_PER_SECOND / 10 {
                continue;
            }
            let result = with_controller(|ctrl| {
                let speed = ctrl.reset_port(port).ok_or(UsbError::Timeout)?;
                let slot_id = ctrl.enable_slot()?;
                if let Err(err) = ctrl.address_device(slot_id, port, speed) {
                    ctrl.disable_slot(slot_id)?;
                    return Err(err);
                }
                Ok(ConnectedSlot {
                    port, speed, slot_id,
                    ep0_max_packet_size: default_ep0_mps(speed),
                })
            });
            match result {
                Ok(slot) => {
                    *state = PortState::Attached(slot.slot_id);
                    CONNECTED_SLOTS.get().unwrap().lock().push(slot);
                    crate::devices::audio::usb_connected();
                    // Enumeration takes the controller lock for individual requests.
                    if let Err(err) = super::core::enumerate_slot(slot.slot_id, slot.speed, true) {
                        crate::serial_println!("[USB] port {} enumeration failed: {:?}", port, err);
                    }
                }
                Err(err) => {
                    *state = PortState::Failed;
                    crate::serial_println!("[USB] port {} hotplug failed: {:?}", port, err);
                }
            }
        }
    }
}

pub fn is_initialized() -> bool {
    CONTROLLER.get().is_some()
}

pub fn connected_slots() -> Vec<ConnectedSlot> {
    CONNECTED_SLOTS
        .get()
        .map(|s| s.lock().clone())
        .unwrap_or_default()
}

pub fn with_controller<F, R>(f: F) -> Result<R, UsbError>
where
    F: FnOnce(&mut XhciController) -> Result<R, UsbError>,
{
    let mut ctrl = CONTROLLER.get().ok_or(UsbError::NoController)?.lock();
    f(&mut ctrl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn hotplug_tracks_bounce_replacement_and_disconnect() {
        use PortState::*;
        let change = PORTSC_CCS | PORTSC_CSC;
        assert_eq!(Empty.observe(change, 1), Settling(1));
        assert_eq!(Settling(1).observe(PORTSC_CCS, 2), Settling(1));
        assert_eq!(Settling(1).observe(change, 3), Settling(3));
        assert_eq!(Attached(2).observe(PORTSC_CCS, 4), Attached(2));
        assert_eq!(Attached(2).observe(change, 5), Settling(5));
        assert_eq!(Attached(2).observe(PORTSC_CSC, 6), Empty);
        assert_eq!(Failed.observe(PORTSC_CCS, 7), Failed);
        assert_eq!(Failed.observe(change, 8), Settling(8));
        assert_eq!(Reserved.observe(0, 9), Reserved);
    }

    #[test_case]
    fn trb_and_erst_sizes_match_xhci_spec() {
        assert_eq!(core::mem::size_of::<Trb>(), 16);
        assert_eq!(core::mem::size_of::<ErstEntry>(), 16);
    }

    #[test_case]
    fn default_mps_matches_usb_speeds() {
        assert_eq!(default_ep0_mps(1), 8); // FS
        assert_eq!(default_ep0_mps(2), 8); // LS
        assert_eq!(default_ep0_mps(3), 64); // HS
        assert_eq!(default_ep0_mps(4), 512); // SS
    }
}
