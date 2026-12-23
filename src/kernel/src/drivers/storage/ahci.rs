use alloc::alloc::{alloc_zeroed, Layout};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use x86_64::instructions::interrupts;
use x86_64::VirtAddr;

use crate::devices::block::{BlockDevice, BlockError};
use crate::drivers::bus::pci::{self, PciAddress};
use crate::mm;
use crate::sync::{Mutex, Once};

const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
const PCI_SUBCLASS_SATA: u8 = 0x06;
const PCI_PROGIF_AHCI: u8 = 0x01;

// HBA Generic Host Control offsets
const HBA_GHC: usize = 0x04;
const HBA_IS: usize = 0x08;
const HBA_PI: usize = 0x0c;
const HBA_CAP2: usize = 0x24;
const HBA_BOHC: usize = 0x28;

const GHC_AE: u32 = 1 << 31;
const CAP2_BOH: u32 = 1 << 0;
const BOHC_BOS: u32 = 1 << 0;
const BOHC_OOS: u32 = 1 << 1;

// Port register base and offsets
const PORT_BASE: usize = 0x100;
const PORT_STRIDE: usize = 0x80;
const PORT_CLB: usize = 0x00;
const PORT_CLBU: usize = 0x04;
const PORT_FB: usize = 0x08;
const PORT_FBU: usize = 0x0c;
const PORT_IS: usize = 0x10;
const PORT_CMD: usize = 0x18;
const PORT_TFD: usize = 0x20;
const PORT_SIG: usize = 0x24;
const PORT_SSTS: usize = 0x28;
const PORT_SERR: usize = 0x30;
const PORT_CI: usize = 0x38;

const PORT_CMD_ST: u32 = 1 << 0;
const PORT_CMD_FRE: u32 = 1 << 4;
const PORT_CMD_FR: u32 = 1 << 14;
const PORT_CMD_CR: u32 = 1 << 15;

const PORT_IS_TFES: u32 = 1 << 30;
const PORT_TFD_ERR: u32 = 1 << 0;
const PORT_TFD_DRQ: u32 = 1 << 3;
const PORT_TFD_BSY: u32 = 1 << 7;

const SSTS_DET_PRESENT: u32 = 0x03;
const SSTS_IPM_ACTIVE: u32 = 0x01;
const SATA_SIG_ATA: u32 = 0x0000_0101;

// ATA commands
const CMD_READ_DMA_EXT: u8 = 0x25;
const CMD_WRITE_DMA_EXT: u8 = 0x35;
const CMD_FLUSH_CACHE_EXT: u8 = 0xEA;

const FIS_TYPE_REG_H2D: u8 = 0x27;
const WAIT_LIMIT: usize = 1_000_000;
const SECTOR_SIZE: usize = 512;
const DMA_BUF_BYTES: usize = 4096;
const DMA_BUF_SECTORS: usize = DMA_BUF_BYTES / SECTOR_SIZE;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HbaCmdHeader {
    /// Bits 0..=4: CFL (in DWORDs), bit 6: W (write), bit 7: P (prefetchable)
    flags: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u32,
    ctbau: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HbaPrdtEntry {
    dba: u32,
    dbau: u32,
    reserved: u32,
    /// Bits 0..=21: byte count - 1
    dbc: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HbaCmdTable {
    cfis: [u8; 64],
    acmd: [u8; 16],
    reserved: [u8; 48],
    prdt: [HbaPrdtEntry; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FisRegH2D {
    fis_type: u8,
    pmport_c: u8,
    command: u8,
    featurel: u8,
    lba0: u8,
    lba1: u8,
    lba2: u8,
    device: u8,
    lba3: u8,
    lba4: u8,
    lba5: u8,
    featureh: u8,
    countl: u8,
    counth: u8,
    icc: u8,
    control: u8,
    reserved: [u8; 4],
}

struct AhciController {
    abar: usize,
    port: usize,
    cmd_list_virt: *mut HbaCmdHeader,
    cmd_table_virt: *mut HbaCmdTable,
    cmd_table_phys: u64,
    dma_buf_virt: *mut u8,
    dma_buf_phys: u64,
}

unsafe impl Send for AhciController {}

static CONTROLLER: Once<Mutex<AhciController>> = Once::new();
static AHCI_DEVICE: AhciDevice = AhciDevice;

pub struct AhciDevice;

impl AhciController {
    fn port_base(&self) -> usize {
        self.abar + PORT_BASE + self.port * PORT_STRIDE
    }

    unsafe fn read_port(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.port_base() + offset) as *const u32) }
    }

    unsafe fn write_port(&self, offset: usize, value: u32) {
        unsafe { write_volatile((self.port_base() + offset) as *mut u32, value) }
    }

    fn wait_ready(&self) -> Result<(), BlockError> {
        for _ in 0..WAIT_LIMIT {
            let tfd = unsafe { self.read_port(PORT_TFD) };
            if tfd & (PORT_TFD_BSY | PORT_TFD_DRQ) == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(BlockError::Timeout)
    }

    fn issue_command(
        &mut self,
        command: u8,
        lba: u64,
        count: u16,
        write: bool,
    ) -> Result<(), BlockError> {
        self.wait_ready()?;

        // Clear pending port interrupt status
        unsafe { self.write_port(PORT_IS, u32::MAX) };

        let byte_count = usize::from(count) * SECTOR_SIZE;
        let has_data = byte_count > 0;

        let hdr = unsafe { &mut *self.cmd_list_virt };
        let cfl_dwords = (core::mem::size_of::<FisRegH2D>() / 4) as u16;
        hdr.flags = cfl_dwords | if write { 1 << 6 } else { 0 };
        hdr.prdtl = if has_data { 1 } else { 0 };
        hdr.prdbc = 0;
        hdr.ctba = self.cmd_table_phys as u32;
        hdr.ctbau = (self.cmd_table_phys >> 32) as u32;

        let table = unsafe { &mut *self.cmd_table_virt };
        table.cfis.fill(0);
        let fis = FisRegH2D {
            fis_type: FIS_TYPE_REG_H2D,
            pmport_c: 1 << 7, // Command bit
            command,
            lba0: lba as u8,
            lba1: (lba >> 8) as u8,
            lba2: (lba >> 16) as u8,
            device: 1 << 6, // LBA mode
            lba3: (lba >> 24) as u8,
            lba4: (lba >> 32) as u8,
            lba5: (lba >> 40) as u8,
            countl: count as u8,
            counth: (count >> 8) as u8,
            ..Default::default()
        };
        unsafe {
            core::ptr::copy_nonoverlapping(
                (&fis as *const FisRegH2D).cast::<u8>(),
                table.cfis.as_mut_ptr(),
                core::mem::size_of::<FisRegH2D>(),
            );
        }

        if has_data {
            table.prdt[0] = HbaPrdtEntry {
                dba: self.dma_buf_phys as u32,
                dbau: (self.dma_buf_phys >> 32) as u32,
                reserved: 0,
                dbc: (byte_count as u32) - 1,
            };
        }

        fence(Ordering::SeqCst);

        // Issue slot 0
        unsafe { self.write_port(PORT_CI, 1) };

        for _ in 0..WAIT_LIMIT {
            let ci = unsafe { self.read_port(PORT_CI) };
            let is = unsafe { self.read_port(PORT_IS) };
            if is & PORT_IS_TFES != 0 {
                unsafe { self.write_port(PORT_IS, is) };
                return Err(BlockError::Device);
            }
            if ci & 1 == 0 {
                fence(Ordering::SeqCst);
                let tfd = unsafe { self.read_port(PORT_TFD) };
                if tfd & PORT_TFD_ERR != 0 {
                    return Err(BlockError::Device);
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(BlockError::Timeout)
    }
}

impl BlockDevice for AhciDevice {
    fn read_sectors(&self, lba: u32, count: u8, output: &mut [u8]) -> Result<(), BlockError> {
        let expected_len = usize::from(count)
            .checked_mul(SECTOR_SIZE)
            .ok_or(BlockError::InvalidRequest)?;
        if count == 0 || output.len() != expected_len {
            return Err(BlockError::InvalidRequest);
        }

        interrupts::without_interrupts(|| {
            let mut ctrl = CONTROLLER.get().ok_or(BlockError::NoDevice)?.lock();
            let mut remaining = usize::from(count);
            let mut cur_lba = u64::from(lba);
            let mut offset = 0usize;

            while remaining > 0 {
                let chunk = remaining.min(DMA_BUF_SECTORS);
                let bytes = chunk * SECTOR_SIZE;
                ctrl.issue_command(CMD_READ_DMA_EXT, cur_lba, chunk as u16, false)?;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        ctrl.dma_buf_virt,
                        output.as_mut_ptr().add(offset),
                        bytes,
                    );
                }
                remaining -= chunk;
                cur_lba += chunk as u64;
                offset += bytes;
            }
            Ok(())
        })
    }

    fn write_sectors(&self, lba: u32, count: u8, input: &[u8]) -> Result<(), BlockError> {
        let expected_len = usize::from(count)
            .checked_mul(SECTOR_SIZE)
            .ok_or(BlockError::InvalidRequest)?;
        if count == 0 || input.len() != expected_len {
            return Err(BlockError::InvalidRequest);
        }

        interrupts::without_interrupts(|| {
            let mut ctrl = CONTROLLER.get().ok_or(BlockError::NoDevice)?.lock();
            let mut remaining = usize::from(count);
            let mut cur_lba = u64::from(lba);
            let mut offset = 0usize;

            while remaining > 0 {
                let chunk = remaining.min(DMA_BUF_SECTORS);
                let bytes = chunk * SECTOR_SIZE;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        input.as_ptr().add(offset),
                        ctrl.dma_buf_virt,
                        bytes,
                    );
                }
                ctrl.issue_command(CMD_WRITE_DMA_EXT, cur_lba, chunk as u16, true)?;
                remaining -= chunk;
                cur_lba += chunk as u64;
                offset += bytes;
            }
            ctrl.issue_command(CMD_FLUSH_CACHE_EXT, 0, 0, false)
        })
    }

    fn flush(&self) -> Result<(), BlockError> {
        interrupts::without_interrupts(|| {
            let mut ctrl = CONTROLLER.get().ok_or(BlockError::NoDevice)?.lock();
            ctrl.issue_command(CMD_FLUSH_CACHE_EXT, 0, 0, false)
        })
    }
}

fn translate_virt(ptr: *const u8) -> Option<u64> {
    mm::with_manager(|m| m.translate_addr(VirtAddr::new(ptr as u64)))
        .ok()
        .flatten()
        .map(|p| p.as_u64())
}

fn translate_contiguous(ptr: *const u8, len: usize) -> Option<u64> {
    let base_va = ptr as usize;
    let base_phys = translate_virt(ptr)?;
    if len == 0 {
        return Some(base_phys);
    }

    let end_va = base_va.checked_add(len)?;
    let first_next_page = (base_va & !0xfff).checked_add(0x1000)?;
    let mut page_va = first_next_page;
    while page_va < end_va {
        let page_phys = translate_virt(page_va as *const u8)?;
        let expected_phys = base_phys.checked_add((page_va - base_va) as u64)?;
        if page_phys != expected_phys {
            return None;
        }
        page_va = page_va.checked_add(0x1000)?;
    }

    Some(base_phys)
}

fn bios_os_handoff(abar: usize) {
    unsafe {
        let cap2 = read_volatile((abar + HBA_CAP2) as *const u32);
        if cap2 & CAP2_BOH == 0 {
            return;
        }
        let bohc = read_volatile((abar + HBA_BOHC) as *const u32);
        write_volatile((abar + HBA_BOHC) as *mut u32, bohc | BOHC_OOS);
        for _ in 0..WAIT_LIMIT {
            if read_volatile((abar + HBA_BOHC) as *const u32) & BOHC_BOS == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

fn find_ahci_pci() -> Option<PciAddress> {
    pci::find_device(|addr| {
        let class = pci::read_config_byte(addr, 0x0b);
        let subclass = pci::read_config_byte(addr, 0x0a);
        let prog_if = pci::read_config_byte(addr, 0x09);
        if class == PCI_CLASS_MASS_STORAGE
            && subclass == PCI_SUBCLASS_SATA
            && prog_if == PCI_PROGIF_AHCI
        {
            Some(addr)
        } else {
            None
        }
    })
}

fn stop_port(port_addr: usize) {
    unsafe {
        let mut cmd = read_volatile((port_addr + PORT_CMD) as *const u32);
        cmd &= !(PORT_CMD_ST | PORT_CMD_FRE);
        write_volatile((port_addr + PORT_CMD) as *mut u32, cmd);
        for _ in 0..WAIT_LIMIT {
            let cur = read_volatile((port_addr + PORT_CMD) as *const u32);
            if cur & (PORT_CMD_FR | PORT_CMD_CR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

fn start_port(port_addr: usize) {
    unsafe {
        for _ in 0..WAIT_LIMIT {
            let cur = read_volatile((port_addr + PORT_CMD) as *const u32);
            if cur & PORT_CMD_CR == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        let mut cmd = read_volatile((port_addr + PORT_CMD) as *const u32);
        cmd |= PORT_CMD_FRE;
        write_volatile((port_addr + PORT_CMD) as *mut u32, cmd);
        cmd |= PORT_CMD_ST;
        write_volatile((port_addr + PORT_CMD) as *mut u32, cmd);
    }
}

/// Probe PCI for an AHCI 1.0 controller and initialize the first active SATA port.
/// Returns `true` if a usable AHCI SATA device was initialized.
pub fn probe() -> bool {
    if CONTROLLER.get().is_some() {
        return true;
    }

    let Some(addr) = find_ahci_pci() else {
        return false;
    };

    if !pci::enable_memory_and_bus_master(addr) {
        return false;
    }

    let Some(bar5) = pci::bar_base(addr, 5) else {
        return false;
    };

    let Ok(abar_virt) = mm::map_mmio_page(bar5) else {
        return false;
    };
    if mm::map_mmio_page(bar5 + 0x1000).is_err() {
        return false;
    }
    let abar = abar_virt.as_u64() as usize;

    // Perform BIOS/OS handoff if supported, then ensure AHCI mode is enabled
    bios_os_handoff(abar);
    unsafe {
        let ghc = read_volatile((abar + HBA_GHC) as *const u32);
        write_volatile((abar + HBA_GHC) as *mut u32, ghc | GHC_AE);
        write_volatile((abar + HBA_IS) as *mut u32, u32::MAX);
    }

    let ports_implemented = unsafe { read_volatile((abar + HBA_PI) as *const u32) };
    let mut selected_port = None;

    for port in 0..32 {
        if ports_implemented & (1 << port) == 0 {
            continue;
        }
        let paddr = abar + PORT_BASE + port * PORT_STRIDE;
        let ssts = unsafe { read_volatile((paddr + PORT_SSTS) as *const u32) };
        let det = ssts & 0x0f;
        let ipm = (ssts >> 8) & 0x0f;
        if det != SSTS_DET_PRESENT || ipm != SSTS_IPM_ACTIVE {
            continue;
        }
        let sig = unsafe { read_volatile((paddr + PORT_SIG) as *const u32) };
        if sig == SATA_SIG_ATA {
            selected_port = Some(port);
            break;
        }
    }

    let Some(port) = selected_port else {
        return false;
    };

    let paddr = abar + PORT_BASE + port * PORT_STRIDE;
    stop_port(paddr);

    // Allocate DMA structures:
    // - Command List: 1 KiB aligned (1024 bytes)
    // - Received FIS: 256-byte aligned (256 bytes)
    // - Command Table: 128-byte aligned
    // - DMA Bounce Buffer: 4 KiB aligned (4096 bytes)
    let cl_layout = Layout::from_size_align(1024, 1024).unwrap();
    let fis_layout = Layout::from_size_align(256, 256).unwrap();
    let ct_layout = Layout::from_size_align(core::mem::size_of::<HbaCmdTable>(), 128).unwrap();
    let dma_layout = Layout::from_size_align(DMA_BUF_BYTES, 4096).unwrap();

    let cl_virt = unsafe { alloc_zeroed(cl_layout) };
    let fis_virt = unsafe { alloc_zeroed(fis_layout) };
    let ct_virt = unsafe { alloc_zeroed(ct_layout) };
    let dma_virt = unsafe { alloc_zeroed(dma_layout) };

    if cl_virt.is_null() || fis_virt.is_null() || ct_virt.is_null() || dma_virt.is_null() {
        return false;
    }

    let (Some(cl_phys), Some(fis_phys), Some(ct_phys), Some(dma_phys)) = (
        translate_contiguous(cl_virt, cl_layout.size()),
        translate_contiguous(fis_virt, fis_layout.size()),
        translate_contiguous(ct_virt, ct_layout.size()),
        translate_contiguous(dma_virt, dma_layout.size()),
    ) else {
        return false;
    };

    unsafe {
        write_volatile((paddr + PORT_CLB) as *mut u32, cl_phys as u32);
        write_volatile((paddr + PORT_CLBU) as *mut u32, (cl_phys >> 32) as u32);
        write_volatile((paddr + PORT_FB) as *mut u32, fis_phys as u32);
        write_volatile((paddr + PORT_FBU) as *mut u32, (fis_phys >> 32) as u32);
        write_volatile((paddr + PORT_IS) as *mut u32, u32::MAX);
        write_volatile((paddr + PORT_SERR) as *mut u32, u32::MAX);
    }

    start_port(paddr);

    CONTROLLER.call_once(|| {
        Mutex::new(AhciController {
            abar,
            port,
            cmd_list_virt: cl_virt.cast::<HbaCmdHeader>(),
            cmd_table_virt: ct_virt.cast::<HbaCmdTable>(),
            cmd_table_phys: ct_phys,
            dma_buf_virt: dma_virt,
            dma_buf_phys: dma_phys,
        })
    });

    true
}

pub fn register() {
    crate::devices::partition::register_with_gpt_fallback(&AHCI_DEVICE, "LEAFOS-EXT2");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn ahci_struct_sizes_match_spec() {
        assert_eq!(core::mem::size_of::<HbaCmdHeader>(), 32);
        assert_eq!(core::mem::size_of::<HbaPrdtEntry>(), 16);
        assert_eq!(core::mem::size_of::<FisRegH2D>(), 20);
        assert_eq!(core::mem::size_of::<HbaCmdTable>(), 128 + 16);
    }

    #[test_case]
    fn rejects_invalid_read_requests() {
        assert_eq!(
            AHCI_DEVICE.read_sectors(0, 0, &mut []),
            Err(BlockError::InvalidRequest)
        );
        assert_eq!(
            AHCI_DEVICE.read_sectors(0, 1, &mut [0; 511]),
            Err(BlockError::InvalidRequest)
        );
        assert_eq!(
            AHCI_DEVICE.read_sectors(0, 2, &mut [0; 512]),
            Err(BlockError::InvalidRequest)
        );
    }

    #[test_case]
    fn rejects_invalid_write_requests() {
        assert_eq!(
            AHCI_DEVICE.write_sectors(0, 0, &[]),
            Err(BlockError::InvalidRequest)
        );
        assert_eq!(
            AHCI_DEVICE.write_sectors(0, 1, &[0; 511]),
            Err(BlockError::InvalidRequest)
        );
    }

    #[test_case]
    fn returns_no_device_when_uninitialized() {
        if CONTROLLER.get().is_none() {
            assert_eq!(
                AHCI_DEVICE.read_sectors(0, 1, &mut [0; 512]),
                Err(BlockError::NoDevice)
            );
            assert_eq!(
                AHCI_DEVICE.write_sectors(0, 1, &[0; 512]),
                Err(BlockError::NoDevice)
            );
            assert_eq!(AHCI_DEVICE.flush(), Err(BlockError::NoDevice));
        }
    }
}
