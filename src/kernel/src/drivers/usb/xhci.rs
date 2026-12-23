//! xHCI (USB 3.x) Host Controller Driver.
//!
//! Discovers an xHCI PCI controller (Class 0x0C, Subclass 0x03, Prog IF 0x30),
//! performs BIOS/OS handoff, initializes DCBAA, scratchpad buffers, Command Ring,
//! Event Ring, and ERST, resets connected root hub ports, enables slots, and
//! executes Address Device, Configure Endpoint, Control, Bulk, and Interrupt
//! transfers via polling.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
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
const TRB_TYPE_ADDRESS_DEVICE: u32 = 11;
const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_TYPE_EVALUATE_CONTEXT: u32 = 13;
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

    fn push(&mut self, mut trb: Trb) {
        if self.enqueue == RING_TRB_COUNT - 1 {
            // Write link TRB wrapping back to the beginning of the ring
            let mut link = Trb::zero();
            link.set_param(self.phys);
            link.control = (TRB_TYPE_LINK << 10) | TRB_TC | u32::from(self.cycle);
            unsafe { write_volatile(self.virt.add(self.enqueue), link) };
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        trb.control = (trb.control & !TRB_CYCLE) | u32::from(self.cycle);
        unsafe { write_volatile(self.virt.add(self.enqueue), trb) };
        self.enqueue += 1;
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
    slots: [SlotState; MAX_TRACKED_SLOTS],
    pending_events: Vec<PendingTransferEvent>,
    // Track in-flight interrupt IN transfer per (slot, dci) so polling doesn't
    // re-submit duplicate TRBs while waiting for a report.
    int_in_pending: [[bool; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
    int_in_bufs: [[Option<(*mut u8, u64, usize)>; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
}

unsafe impl Send for XhciController {}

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
    let phys = translate_virt(virt)?;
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
        mm::map_mmio_page(page_base + (i as u64) * 4096).map_err(|_| UsbError::MmioError)?;
    }
    Ok(first_virt.as_u64() as usize + offset)
}

/// Walk HCCPARAMS1.xECP extended capabilities to perform BIOS/OS handoff.
fn bios_os_handoff(cap_base: usize, phys_base: u64, hccparams1: u32) {
    let mut xecp_dwords = (hccparams1 >> 16) as usize;
    if xecp_dwords == 0 {
        return;
    }
    let mut offset = xecp_dwords * 4;
    for _ in 0..64 {
        // Ensure the page containing this extended capability is mapped
        let _ = mm::map_mmio_page((phys_base + offset as u64) & !0xFFF);
        let cap_addr = cap_base + offset;
        let header = unsafe { read_volatile(cap_addr as *const u32) };
        let cap_id = (header & 0xFF) as u8;
        if cap_id == XECP_ID_LEGACY_SUPPORT {
            let mut leg = header;
            if leg & LEGACY_BIOS_OWNED != 0 {
                leg |= LEGACY_OS_OWNED;
                unsafe { write_volatile(cap_addr as *mut u32, leg) };
                for _ in 0..WAIT_LIMIT {
                    let cur = unsafe { read_volatile(cap_addr as *const u32) };
                    if cur & LEGACY_BIOS_OWNED == 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
            } else {
                unsafe { write_volatile(cap_addr as *mut u32, leg | LEGACY_OS_OWNED) };
            }
            // Clear all SMIs in USBLEGCTLSTS (offset + 4) to prevent firmware interference
            unsafe {
                let ctl_addr = (cap_addr + 4) as *mut u32;
                let _ = read_volatile(ctl_addr);
                write_volatile(ctl_addr, 0xE000_0000);
            }
            return;
        }
        xecp_dwords = ((header >> 8) & 0xFF) as usize;
        if xecp_dwords == 0 {
            break;
        }
        offset += xecp_dwords * 4;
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
            write_volatile(
                (self.db_base + usize::from(slot_id) * 4) as *mut u32,
                target,
            );
        }
    }

    fn read_portsc(&self, port: u8) -> u32 {
        unsafe { self.read_op(OP_PORTSC_BASE + usize::from(port) * OP_PORT_STRIDE) }
    }

    fn write_portsc(&self, port: u8, value: u32) {
        unsafe { self.write_op(OP_PORTSC_BASE + usize::from(port) * OP_PORT_STRIDE, value) }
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
        let trb = unsafe { read_volatile(trb_ptr) };
        let cycle = (trb.control & TRB_CYCLE) != 0;
        if cycle != self.evt_cycle {
            return None;
        }
        fence(Ordering::Acquire);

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
        self.cmd_ring.push(trb);
        unsafe { self.ring_doorbell(0, 0) };

        for _ in 0..WAIT_LIMIT {
            if let Some(evt) = self.poll_event_ring() {
                match evt.trb_type() {
                    TRB_TYPE_CMD_COMPLETION => {
                        let cc = evt.completion_code();
                        if cc != CC_SUCCESS {
                            return Err(UsbError::CommandError(cc));
                        }
                        return Ok(evt);
                    }
                    TRB_TYPE_TRANSFER_EVENT => {
                        self.pending_events.push(PendingTransferEvent {
                            slot_id: evt.slot_id(),
                            dci: evt.endpoint_id(),
                            completion_code: evt.completion_code(),
                            residual: evt.transfer_residual(),
                        });
                    }
                    _ => {}
                }
            }
            core::hint::spin_loop();
        }
        Err(UsbError::Timeout)
    }

    fn take_pending_event(&mut self, slot_id: u8, dci: u8) -> Option<PendingTransferEvent> {
        if let Some(idx) = self
            .pending_events
            .iter()
            .position(|e| e.slot_id == slot_id && e.dci == dci)
        {
            Some(self.pending_events.swap_remove(idx))
        } else {
            None
        }
    }

    /// Wait for a Transfer Event matching `(slot_id, dci)`.
    fn wait_transfer_event(
        &mut self,
        slot_id: u8,
        dci: u8,
        iters: usize,
    ) -> Result<Option<(u8, usize)>, UsbError> {
        if let Some(evt) = self.take_pending_event(slot_id, dci) {
            return Ok(Some((evt.completion_code, evt.residual)));
        }
        for _ in 0..iters {
            if let Some(evt) = self.poll_event_ring() {
                if evt.trb_type() == TRB_TYPE_TRANSFER_EVENT {
                    let ev_slot = evt.slot_id();
                    let ev_dci = evt.endpoint_id();
                    let cc = evt.completion_code();
                    let residual = evt.transfer_residual();
                    if ev_slot == slot_id && ev_dci == dci {
                        return Ok(Some((cc, residual)));
                    }
                    self.pending_events.push(PendingTransferEvent {
                        slot_id: ev_slot,
                        dci: ev_dci,
                        completion_code: cc,
                        residual,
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
        // Preserve PP, clear any stale RW1C status bits, assert PR (bit 4).
        let write_val = (sc & !(PORTSC_RW1C_MASK | PORTSC_PED)) | PORTSC_PP | PORTSC_PR;
        self.write_portsc(port, write_val);

        for _ in 0..WAIT_LIMIT {
            let cur = self.read_portsc(port);
            if cur & (PORTSC_PRC | PORTSC_PED) != 0 {
                // Acknowledge PRC
                if cur & PORTSC_PRC != 0 {
                    self.write_portsc(port, (cur & !PORTSC_RW1C_MASK) | PORTSC_PRC);
                }
                if cur & PORTSC_CCS == 0 || cur & PORTSC_PED == 0 {
                    return None;
                }
                let speed = ((cur & PORTSC_SPEED_MASK) >> PORTSC_SPEED_SHIFT) as u8;
                return Some(speed);
            }
            core::hint::spin_loop();
        }
        None
    }

    fn enable_slot(&mut self) -> Result<u8, UsbError> {
        let mut trb = Trb::zero();
        trb.control = TRB_TYPE_ENABLE_SLOT << 10;
        let evt = self.send_command(trb)?;
        let slot_id = evt.slot_id();
        if slot_id == 0 || usize::from(slot_id) >= MAX_TRACKED_SLOTS {
            return Err(UsbError::InvalidSlot);
        }
        Ok(slot_id)
    }

    fn address_device(&mut self, slot_id: u8, port: u8, speed: u8) -> Result<(), UsbError> {
        let idx = usize::from(slot_id);
        let (dev_ctx_virt, dev_ctx_phys) = alloc_dma_page().ok_or(UsbError::NoMemory)?;
        let ep0_ring = TransferRing::new().ok_or(UsbError::NoMemory)?;
        let mps = default_ep0_mps(speed);

        self.clear_input_ctx();

        // Input Control Context: Add Slot Context (bit 0) and EP0 Context (bit 1)
        let icc = self.input_ctx_mut(0);
        unsafe {
            write_volatile(icc.add(1), (1 << 0) | (1 << 1));
        }

        // Slot Context (index 1)
        let sc = self.input_ctx_mut(1);
        unsafe {
            // DW0: Context Entries = 1 (bits 31:27), Speed (bits 23:20)
            write_volatile(sc.add(0), (1u32 << 27) | (u32::from(speed) << 20));
            // DW1: Root Hub Port Number (bits 23:16) (1-based)
            write_volatile(sc.add(1), u32::from(port + 1) << 16);
        }

        // EP0 Context (index 2, DCI = 1)
        let ep0 = self.input_ctx_mut(2);
        unsafe {
            // DW1: Max Packet Size (bits 31:16), EP Type = Control (4) (bits 5:3), CErr = 3 (bits 2:1)
            write_volatile(
                ep0.add(1),
                (u32::from(mps) << 16) | (u32::from(EP_TYPE_CONTROL) << 3) | (3 << 1),
            );
            // DW2/DW3: TR Dequeue Pointer | DCS
            let dq = ep0_ring.dequeue_ptr_with_cycle();
            write_volatile(ep0.add(2), dq as u32);
            write_volatile(ep0.add(3), (dq >> 32) as u32);
            // DW4: Average TRB Length = 8
            write_volatile(ep0.add(4), 8);
        }

        // Point DCBAA[slot_id] to the allocated Device Context
        unsafe {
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
            ep_rings: [const { None }; MAX_ENDPOINTS_PER_SLOT],
        };
        self.slots[idx].ep_rings[1] = Some(ep0_ring);

        let mut cmd = Trb::zero();
        cmd.set_param(self.input_ctx_phys);
        cmd.control = (TRB_TYPE_ADDRESS_DEVICE << 10) | (u32::from(slot_id) << 24);
        self.send_command(cmd)?;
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
        setup_trb.control = (TRB_TYPE_SETUP_STAGE << 10) | TRB_IDT | (trt << 16);
        ep0.push(setup_trb);

        // Optional Data Stage TRB
        if data_len > 0 {
            let mut data_trb = Trb::zero();
            data_trb.set_param(self.dma_buf_phys);
            data_trb.status = data_len as u32;
            data_trb.control = (TRB_TYPE_DATA_STAGE << 10) | if data_in { TRB_DIR_IN } else { 0 };
            ep0.push(data_trb);
        }

        // Status Stage TRB (direction is IN if no data stage or OUT data stage)
        let status_dir_in = data_len == 0 || !data_in;
        let mut status_trb = Trb::zero();
        status_trb.control =
            (TRB_TYPE_STATUS_STAGE << 10) | TRB_IOC | if status_dir_in { TRB_DIR_IN } else { 0 };
        ep0.push(status_trb);

        unsafe { self.ring_doorbell(slot_id, 1) };

        let (cc, residual) = self
            .wait_transfer_event(slot_id, 1, WAIT_LIMIT)?
            .ok_or(UsbError::Timeout)?;
        if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
            if cc == 6 {
                return Err(UsbError::Stall);
            }
            return Err(UsbError::TransferError(cc));
        }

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

        // Slot Context (index 1)
        let sc = self.input_ctx_mut(1);
        unsafe {
            write_volatile(
                sc.add(0),
                (u32::from(new_entries) << 27) | (u32::from(speed) << 20),
            );
            write_volatile(sc.add(1), u32::from(port + 1) << 16);
        }

        // Endpoint Context (index 1 + dci)
        let xhci_interval = if matches!(ep_type, EP_TYPE_INTERRUPT_IN | EP_TYPE_INTERRUPT_OUT) {
            if speed >= 3 {
                interval.clamp(1, 16)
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
            // DW4: Average TRB Length
            write_volatile(ep.add(4), u32::from(max_packet_size));
        }

        let mut cmd = Trb::zero();
        cmd.set_param(self.input_ctx_phys);
        cmd.control = (TRB_TYPE_CONFIGURE_ENDPOINT << 10) | (u32::from(slot_id) << 24);
        self.send_command(cmd)?;

        self.slots[idx].context_entries = new_entries;
        self.slots[idx].ep_rings[usize::from(dci)] = Some(ring);
        Ok(dci)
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

        let mut total_transferred = 0usize;
        let total_len = data.len();

        while total_transferred < total_len {
            let chunk = (total_len - total_transferred).min(4096);
            if !is_in {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr().add(total_transferred),
                        self.dma_buf_virt,
                        chunk,
                    );
                }
            }

            let ring = self.slots[idx].ep_rings[dci_idx]
                .as_mut()
                .ok_or(UsbError::InvalidEndpoint)?;
            let mut trb = Trb::zero();
            trb.set_param(self.dma_buf_phys);
            trb.status = chunk as u32;
            trb.control = (TRB_TYPE_NORMAL << 10) | TRB_IOC | if is_in { TRB_ISP } else { 0 };
            ring.push(trb);
            unsafe { self.ring_doorbell(slot_id, u32::from(dci)) };

            let (cc, residual) = self
                .wait_transfer_event(slot_id, dci, WAIT_LIMIT)?
                .ok_or(UsbError::Timeout)?;
            if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
                if cc == 6 {
                    return Err(UsbError::Stall);
                }
                return Err(UsbError::TransferError(cc));
            }
            let xfer = chunk.saturating_sub(residual);
            if is_in && xfer > 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        self.dma_buf_virt,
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

        if !self.int_in_pending[idx][dci_idx] {
            let ring = self.slots[idx].ep_rings[dci_idx]
                .as_mut()
                .ok_or(UsbError::InvalidEndpoint)?;
            let mut trb = Trb::zero();
            trb.set_param(buf_phys);
            trb.status = req_len as u32;
            trb.control = (TRB_TYPE_NORMAL << 10) | TRB_IOC | TRB_ISP;
            ring.push(trb);
            self.int_in_pending[idx][dci_idx] = true;
            unsafe { self.ring_doorbell(slot_id, u32::from(dci)) };
        }

        if let Some((cc, residual)) = self.wait_transfer_event(slot_id, dci, SHORT_POLL_LIMIT)? {
            self.int_in_pending[idx][dci_idx] = false;
            if cc != CC_SUCCESS && cc != CC_SHORT_PACKET {
                return Err(UsbError::TransferError(cc));
            }
            let xfer = req_len.saturating_sub(residual);
            if xfer > 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(buf_virt, out.as_mut_ptr(), xfer);
                }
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

    // BIOS/OS handoff (essential on real UEFI PCs)
    bios_os_handoff(cap_base, bar0, hccparams1);

    let op_base = cap_base + caplength;
    let rt_base = cap_base + rtsoff;
    let db_base = cap_base + dboff;

    // Halt controller
    unsafe {
        let cmd = read_volatile((op_base + OP_USBCMD) as *const u32);
        write_volatile((op_base + OP_USBCMD) as *mut u32, cmd & !USBCMD_RS);
        for _ in 0..WAIT_LIMIT {
            if read_volatile((op_base + OP_USBSTS) as *const u32) & USBSTS_HCH != 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Reset controller
        write_volatile((op_base + OP_USBCMD) as *mut u32, USBCMD_HCRST);
        for _ in 0..WAIT_LIMIT {
            let cmd = read_volatile((op_base + OP_USBCMD) as *const u32);
            let sts = read_volatile((op_base + OP_USBSTS) as *const u32);
            if cmd & USBCMD_HCRST == 0 && sts & USBSTS_CNR == 0 {
                break;
            }
            core::hint::spin_loop();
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
        slots: [const { SlotState::empty() }; MAX_TRACKED_SLOTS],
        pending_events: Vec::new(),
        int_in_pending: [[false; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
        int_in_bufs: [[None; MAX_ENDPOINTS_PER_SLOT]; MAX_TRACKED_SLOTS],
    };

    // Ensure all ports are powered on (PORTSC.PP = 1) after controller reset
    let mut powered_any = false;
    for port in 0..ctrl.max_ports {
        let sc = ctrl.read_portsc(port);
        if sc & PORTSC_PP == 0 {
            ctrl.write_portsc(port, (sc & !PORTSC_RW1C_MASK) | PORTSC_PP);
            powered_any = true;
        }
    }
    if powered_any {
        for _ in 0..2_000_000 {
            core::hint::spin_loop();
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
            continue;
        };
        let Ok(slot_id) = ctrl.enable_slot() else {
            continue;
        };
        if ctrl.address_device(slot_id, port, speed).is_ok() {
            connected.push(ConnectedSlot {
                slot_id,
                port,
                speed,
                ep0_max_packet_size: default_ep0_mps(speed),
            });
        }
    }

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
