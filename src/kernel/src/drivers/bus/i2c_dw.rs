//! Synopsys DesignWare APB I2C (`DW_APB_I2C`) / Intel LPSS I2C host controller driver.
//!
//! Scans PCI for Intel LPSS I2C controllers (Vendor `0x8086`, Class `0x0C`, Subclass `0x80`),
//! releases LPSS resets if needed, verifies the DesignWare `IC_COMP_TYPE` signature
//! (`0x4457_0140`), and exposes polled master-mode `write`, `read`, and `write_read`
//! transactions for I2C client drivers such as `elan_i2c`.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};
use x86_64::VirtAddr;

use crate::drivers::bus::pci::{self, PciAddress};
use crate::mm;
use crate::sync::Mutex;

const PCI_VENDOR_INTEL: u16 = 0x8086;
const PCI_VENDOR_AMD: u16 = 0x1022;
const PCI_CLASS_SERIAL_BUS: u8 = 0x0C;
const PCI_CLASS_SIGNAL_PROC: u8 = 0x11;
const PCI_SUBCLASS_OTHER: u8 = 0x80;

const MAX_CONTROLLERS: usize = 8;

// DesignWare APB I2C standard register offsets
const IC_CON: usize = 0x00;
const IC_TAR: usize = 0x04;
const IC_DATA_CMD: usize = 0x10;
const IC_SS_SCL_HCNT: usize = 0x14;
const IC_SS_SCL_LCNT: usize = 0x18;
const IC_FS_SCL_HCNT: usize = 0x1C;
const IC_FS_SCL_LCNT: usize = 0x20;
const IC_INTR_MASK: usize = 0x30;
const IC_RAW_INTR_STAT: usize = 0x34;
const IC_CLR_INTR: usize = 0x40;
const IC_CLR_TX_ABRT: usize = 0x54;
const IC_ENABLE: usize = 0x6C;
const IC_STATUS: usize = 0x70;
const IC_SDA_HOLD: usize = 0x7C;
const IC_TX_ABRT_SOURCE: usize = 0x80;
const IC_ENABLE_STATUS: usize = 0x9C;
const IC_COMP_TYPE: usize = 0xFC;

// Intel LPSS private register offsets (Skylake+)
const LPSS_PRV_CLOCK_PARAMS: usize = 0x200;
const LPSS_PRV_RESETS: usize = 0x204;

// LPSS reset & clock bits
const LPSS_CLOCK_GATE_EN: u32 = 1 << 0;
const LPSS_RESET_FUNC: u32 = 1 << 0;
const LPSS_RESET_HOST: u32 = 1 << 1;
const LPSS_RESET_IDMA: u32 = 1 << 2;
const LPSS_RESETS_RELEASE: u32 = LPSS_RESET_FUNC | LPSS_RESET_HOST | LPSS_RESET_IDMA;

// Expected DesignWare I2C component type signature ("DW\x01\x40")
const DW_IC_COMP_TYPE_VALUE: u32 = 0x4457_0140;

// IC_CON bits
const IC_CON_MASTER_MODE: u32 = 1 << 0;
const IC_CON_SPEED_STD: u32 = 1 << 1;
const IC_CON_SPEED_FAST: u32 = 2 << 1;
const IC_CON_RESTART_EN: u32 = 1 << 5;
const IC_CON_SLAVE_DISABLE: u32 = 1 << 6;

// IC_DATA_CMD bits
const IC_DATA_CMD_READ: u32 = 1 << 8;
const IC_DATA_CMD_STOP: u32 = 1 << 9;
const IC_DATA_CMD_RESTART: u32 = 1 << 10;

// IC_RAW_INTR_STAT bits
const IC_INTR_TX_ABRT: u32 = 1 << 6;

// IC_STATUS bits
const IC_STATUS_TFNF: u32 = 1 << 1; // TX FIFO not full
const IC_STATUS_TFE: u32 = 1 << 2; // TX FIFO empty
const IC_STATUS_RFNE: u32 = 1 << 3; // RX FIFO not empty
const IC_STATUS_MST_ACTIVITY: u32 = 1 << 5;

// IC_ENABLE / IC_ENABLE_STATUS bits
const IC_ENABLE_BIT: u32 = 1 << 0;

// IC_TX_ABRT_SOURCE bits indicating NACK
const TX_ABRT_7B_ADDR_NOACK: u32 = 1 << 0;
const TX_ABRT_10ADDR1_NOACK: u32 = 1 << 1;
const TX_ABRT_10ADDR2_NOACK: u32 = 1 << 2;
const TX_ABRT_TXDATA_NOACK: u32 = 1 << 3;
const TX_ABRT_NOACK_MASK: u32 =
    TX_ABRT_7B_ADDR_NOACK | TX_ABRT_10ADDR1_NOACK | TX_ABRT_10ADDR2_NOACK | TX_ABRT_TXDATA_NOACK;

// Safe fallback SCL counts for ~120 MHz LPSS clock when BIOS leaves them zero.
const DEFAULT_SS_HCNT: u32 = 0x024C;
const DEFAULT_SS_LCNT: u32 = 0x029C;
const DEFAULT_FS_HCNT: u32 = 0x0080;
const DEFAULT_FS_LCNT: u32 = 0x00C8;
const DEFAULT_SDA_HOLD: u32 = 0x0000_0028;

// Keep bounded number of in-flight reads to avoid overflowing small RX FIFOs.
const MAX_RX_IN_FLIGHT: usize = 16;
const WAIT_LIMIT: usize = 250_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I2cError {
    NotInitialized,
    InvalidController,
    InvalidArgument,
    Timeout,
    Nack,
    BusError(u32),
}

struct DwI2cController {
    pci_addr: PciAddress,
    mmio_base: VirtAddr,
    fast_addr: Option<u8>,
}

fn master_config(fast: bool) -> u32 {
    let speed = if fast { IC_CON_SPEED_FAST } else { IC_CON_SPEED_STD };
    IC_CON_MASTER_MODE | speed | IC_CON_RESTART_EN | IC_CON_SLAVE_DISABLE
}

impl DwI2cController {
    #[inline]
    fn read_reg(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.mmio_base.as_u64() as usize + offset) as *const u32) }
    }

    #[inline]
    fn write_reg(&self, offset: usize, value: u32) {
        unsafe { write_volatile((self.mmio_base.as_u64() as usize + offset) as *mut u32, value) }
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), I2cError> {
        let target = if enabled { IC_ENABLE_BIT } else { 0 };
        self.write_reg(IC_ENABLE, target);
        for _ in 0..WAIT_LIMIT {
            if (self.read_reg(IC_ENABLE_STATUS) & IC_ENABLE_BIT) == target {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(I2cError::Timeout)
    }

    fn configure_master(&self) -> Result<(), I2cError> {
        self.set_enabled(false)?;

        // Mask and clear all interrupts (we operate in polled mode).
        self.write_reg(IC_INTR_MASK, 0);
        let _ = self.read_reg(IC_CLR_INTR);
        let _ = self.read_reg(IC_CLR_TX_ABRT);

        // Preserve BIOS-calibrated SCL timing registers if already populated.
        if self.read_reg(IC_SS_SCL_HCNT) == 0 || self.read_reg(IC_SS_SCL_LCNT) == 0 {
            self.write_reg(IC_SS_SCL_HCNT, DEFAULT_SS_HCNT);
            self.write_reg(IC_SS_SCL_LCNT, DEFAULT_SS_LCNT);
        }
        if self.read_reg(IC_FS_SCL_HCNT) == 0 || self.read_reg(IC_FS_SCL_LCNT) == 0 {
            self.write_reg(IC_FS_SCL_HCNT, DEFAULT_FS_HCNT);
            self.write_reg(IC_FS_SCL_LCNT, DEFAULT_FS_LCNT);
        }
        if self.read_reg(IC_SDA_HOLD) == 0 {
            self.write_reg(IC_SDA_HOLD, DEFAULT_SDA_HOLD);
        }

        // Discovery and devices without a verified Fast-mode transfer use
        // Standard-mode. Keep both sets of firmware SCL timings intact.
        self.write_reg(IC_CON, master_config(false));

        Ok(())
    }

    fn check_and_clear_abort(&self) -> Result<(), I2cError> {
        if (self.read_reg(IC_RAW_INTR_STAT) & IC_INTR_TX_ABRT) != 0 {
            let source = self.read_reg(IC_TX_ABRT_SOURCE);
            let _ = self.read_reg(IC_CLR_TX_ABRT);
            if (source & TX_ABRT_NOACK_MASK) != 0 {
                return Err(I2cError::Nack);
            }
            return Err(I2cError::BusError(source));
        }
        Ok(())
    }

    fn wait_tx_not_full(&self) -> Result<(), I2cError> {
        for _ in 0..WAIT_LIMIT {
            self.check_and_clear_abort()?;
            if (self.read_reg(IC_STATUS) & IC_STATUS_TFNF) != 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(I2cError::Timeout)
    }

    fn wait_idle(&self) -> Result<(), I2cError> {
        for _ in 0..WAIT_LIMIT {
            self.check_and_clear_abort()?;
            let status = self.read_reg(IC_STATUS);
            if (status & IC_STATUS_TFE) != 0 && (status & IC_STATUS_MST_ACTIVITY) == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(I2cError::Timeout)
    }

    fn drain_rx_fifo(&self) {
        for _ in 0..256 {
            if (self.read_reg(IC_STATUS) & IC_STATUS_RFNE) == 0 {
                break;
            }
            let _ = self.read_reg(IC_DATA_CMD);
        }
    }

    fn begin_transfer(&self, addr: u8) -> Result<(), I2cError> {
        if addr > 0x7F {
            return Err(I2cError::InvalidArgument);
        }
        self.set_enabled(false)?;
        // IC_CON may only be changed with the controller disabled. Select
        // the speed per target so other devices stay at Standard-mode.
        self.write_reg(IC_CON, master_config(self.fast_addr == Some(addr)));
        self.write_reg(IC_TAR, u32::from(addr));
        let _ = self.read_reg(IC_CLR_INTR);
        let _ = self.read_reg(IC_CLR_TX_ABRT);
        self.set_enabled(true)?;
        self.drain_rx_fifo();
        Ok(())
    }

    fn write(&self, addr: u8, data: &[u8]) -> Result<(), I2cError> {
        if data.is_empty() {
            return Err(I2cError::InvalidArgument);
        }
        self.begin_transfer(addr)?;
        let last = data.len() - 1;
        for (idx, &byte) in data.iter().enumerate() {
            if let Err(err) = self.wait_tx_not_full() {
                let _ = self.set_enabled(false);
                return Err(err);
            }
            let mut cmd = u32::from(byte);
            if idx == last {
                cmd |= IC_DATA_CMD_STOP;
            }
            self.write_reg(IC_DATA_CMD, cmd);
        }
        let result = self.wait_idle();
        let _ = self.set_enabled(false);
        result
    }

    fn read(&self, addr: u8, buf: &mut [u8]) -> Result<(), I2cError> {
        if buf.is_empty() {
            return Err(I2cError::InvalidArgument);
        }
        self.begin_transfer(addr)?;
        let result = self.read_phase(buf, false);
        let _ = self.set_enabled(false);
        result
    }

    fn write_read(&self, addr: u8, write_data: &[u8], read_buf: &mut [u8]) -> Result<(), I2cError> {
        if write_data.is_empty() || read_buf.is_empty() {
            return Err(I2cError::InvalidArgument);
        }
        self.begin_transfer(addr)?;

        for &byte in write_data {
            if let Err(err) = self.wait_tx_not_full() {
                let _ = self.set_enabled(false);
                return Err(err);
            }
            self.write_reg(IC_DATA_CMD, u32::from(byte));
        }

        let result = self.read_phase(read_buf, true);
        let _ = self.set_enabled(false);
        result
    }

    fn read_phase(&self, buf: &mut [u8], restart_first: bool) -> Result<(), I2cError> {
        let total = buf.len();
        let mut issued = 0usize;
        let mut received = 0usize;
        let mut spins = 0usize;

        while received < total {
            self.check_and_clear_abort()?;

            while issued < total
                && (issued - received) < MAX_RX_IN_FLIGHT
                && (self.read_reg(IC_STATUS) & IC_STATUS_TFNF) != 0
            {
                let mut cmd = IC_DATA_CMD_READ;
                if restart_first && issued == 0 {
                    cmd |= IC_DATA_CMD_RESTART;
                }
                if issued + 1 == total {
                    cmd |= IC_DATA_CMD_STOP;
                }
                self.write_reg(IC_DATA_CMD, cmd);
                issued += 1;
                spins = 0;
            }

            while received < total && (self.read_reg(IC_STATUS) & IC_STATUS_RFNE) != 0 {
                buf[received] = (self.read_reg(IC_DATA_CMD) & 0xFF) as u8;
                received += 1;
                spins = 0;
            }

            if received < total {
                spins += 1;
                if spins > WAIT_LIMIT {
                    return Err(I2cError::Timeout);
                }
                core::hint::spin_loop();
            }
        }

        self.wait_idle()
    }
}

static CONTROLLERS: [Mutex<Option<DwI2cController>>; MAX_CONTROLLERS] = [
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
    Mutex::new(None),
];
static CONTROLLER_COUNT: AtomicUsize = AtomicUsize::new(0);

fn is_candidate_pci_device(addr: PciAddress) -> bool {
    let vendor = pci::read_config_word(addr, 0x00);
    if vendor != PCI_VENDOR_INTEL && vendor != PCI_VENDOR_AMD {
        return false;
    }
    let class = pci::read_config_byte(addr, 0x0B);
    let subclass = pci::read_config_byte(addr, 0x0A);
    // Skylake/Kaby Lake/Coffee Lake LPSS I2C use class 0x11 (Signal Processing),
    // while newer Intel/AMD platforms use class 0x0C (Serial Bus).
    subclass == PCI_SUBCLASS_OTHER
        && (class == PCI_CLASS_SERIAL_BUS || class == PCI_CLASS_SIGNAL_PROC)
}

fn force_pci_d0(addr: PciAddress) -> Option<u8> {
    let status = pci::read_config_word(addr, 0x06);
    if (status & (1 << 4)) == 0 {
        return None;
    }
    let mut cap = pci::read_config_byte(addr, 0x34) & 0xFC;
    for _ in 0..48 {
        if cap == 0 || cap == 0xFC {
            break;
        }
        let id = pci::read_config_byte(addr, cap);
        if id == 0x01 {
            let pmcsr_offset = cap.wrapping_add(4);
            let pmcsr = pci::read_config_word(addr, pmcsr_offset);
            let prev_state = (pmcsr & 0x03) as u8;
            if prev_state != 0 {
                pci::write_config_word(addr, pmcsr_offset, pmcsr & !0x03);
                for _ in 0..2_000_000 {
                    core::hint::spin_loop();
                }
            }
            return Some(prev_state);
        }
        cap = pci::read_config_byte(addr, cap.wrapping_add(1)) & 0xFC;
    }
    None
}

fn release_lpss_reset(mmio_base: VirtAddr) {
    unsafe {
        let resets_ptr = (mmio_base.as_u64() as usize + LPSS_PRV_RESETS) as *mut u32;
        let resets = read_volatile(resets_ptr);
        if (resets & LPSS_RESETS_RELEASE) != LPSS_RESETS_RELEASE {
            write_volatile(resets_ptr, resets | LPSS_RESETS_RELEASE);
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
        }

        let clk_ptr = (mmio_base.as_u64() as usize + LPSS_PRV_CLOCK_PARAMS) as *mut u32;
        let clk = read_volatile(clk_ptr);
        if clk == 0 {
            // 1:1 M/N divider with clock gate enable (bit 0) and update bit (bit 31).
            write_volatile(clk_ptr, 0x8001_0003);
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
        } else if (clk & LPSS_CLOCK_GATE_EN) == 0 {
            write_volatile(clk_ptr, clk | LPSS_CLOCK_GATE_EN | (1 << 31));
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
        }
    }
}

fn try_init_controller(addr: PciAddress) -> Option<DwI2cController> {
    let vendor = pci::read_config_word(addr, 0x00);
    let device = pci::read_config_word(addr, 0x02);
    let prev_dstate = force_pci_d0(addr);
    let bar0 = pci::bar_base(addr, 0)?;
    if bar0 == 0 {
        crate::serial_println!(
            "[WARN] I2C {:02x}:{:02x}.{} ({:04x}:{:04x}) has BAR0=0",
            addr.bus,
            addr.device,
            addr.function,
            vendor,
            device
        );
        return None;
    }
    if !pci::enable_memory_and_bus_master(addr) {
        return None;
    }

    let mmio_base = mm::map_mmio_page(bar0).ok()?;
    if vendor == PCI_VENDOR_INTEL {
        release_lpss_reset(mmio_base);
    }

    let comp_type =
        unsafe { read_volatile((mmio_base.as_u64() as usize + IC_COMP_TYPE) as *const u32) };
    if comp_type != DW_IC_COMP_TYPE_VALUE {
        crate::serial_println!(
            "[WARN] I2C {:02x}:{:02x}.{} ({:04x}:{:04x}) D{:?} BAR0={:#x} bad COMP_TYPE={:#010x}",
            addr.bus,
            addr.device,
            addr.function,
            vendor,
            device,
            prev_dstate,
            bar0,
            comp_type
        );
        return None;
    }

    let ctrl = DwI2cController {
        pci_addr: addr,
        mmio_base,
        fast_addr: None,
    };
    if let Err(err) = ctrl.configure_master() {
        crate::serial_println!(
            "[WARN] DW I2C {:02x}:{:02x}.{} init failed: {:?}",
            addr.bus,
            addr.device,
            addr.function,
            err
        );
        return None;
    }
    Some(ctrl)
}

/// Discover and initialize all DesignWare APB I2C controllers on PCI.
/// Returns the number of initialized controllers.
pub fn initialize() -> usize {
    let mut found = 0usize;

    for bus in 0..=u8::MAX {
        for device in 0..32u8 {
            let base = PciAddress {
                bus,
                device,
                function: 0,
            };
            if pci::read_config(base, 0) as u16 == 0xFFFF {
                continue;
            }
            let header_type = pci::read_config_byte(base, 0x0E);
            let function_count = if header_type & 0x80 == 0 { 1 } else { 8 };
            for function in 0..function_count {
                if found >= MAX_CONTROLLERS {
                    CONTROLLER_COUNT.store(found, Ordering::Release);
                    return found;
                }
                let addr = PciAddress { function, ..base };
                if !is_candidate_pci_device(addr) {
                    continue;
                }
                if let Some(ctrl) = try_init_controller(addr) {
                    crate::serial_println!(
                        "[OK] DW I2C controller #{} at PCI {:02x}:{:02x}.{} (MMIO={:#x})",
                        found,
                        ctrl.pci_addr.bus,
                        ctrl.pci_addr.device,
                        ctrl.pci_addr.function,
                        ctrl.mmio_base.as_u64()
                    );
                    *CONTROLLERS[found].lock() = Some(ctrl);
                    found += 1;
                }
            }
        }
    }

    CONTROLLER_COUNT.store(found, Ordering::Release);
    found
}

pub fn controller_count() -> usize {
    CONTROLLER_COUNT.load(Ordering::Acquire)
}

/// Select Fast-mode for one target. The caller must validate the device
/// before polling it and revert to Standard-mode on transfer errors.
pub(crate) fn set_fast_mode(bus: usize, addr: u8, enabled: bool) -> Result<(), I2cError> {
    let slot = CONTROLLERS.get(bus).ok_or(I2cError::InvalidController)?;
    let mut guard = slot.lock();
    let ctrl = guard.as_mut().ok_or(I2cError::NotInitialized)?;
    if addr > 0x7f || ctrl.fast_addr.is_some_and(|other| other != addr) {
        return Err(I2cError::InvalidArgument);
    }
    ctrl.fast_addr = enabled.then_some(addr);
    Ok(())
}

pub fn write(bus: usize, addr: u8, data: &[u8]) -> Result<(), I2cError> {
    let slot = CONTROLLERS.get(bus).ok_or(I2cError::InvalidController)?;
    let guard = slot.lock();
    let ctrl = guard.as_ref().ok_or(I2cError::NotInitialized)?;
    ctrl.write(addr, data)
}

pub fn read(bus: usize, addr: u8, buf: &mut [u8]) -> Result<(), I2cError> {
    let slot = CONTROLLERS.get(bus).ok_or(I2cError::InvalidController)?;
    let guard = slot.lock();
    let ctrl = guard.as_ref().ok_or(I2cError::NotInitialized)?;
    ctrl.read(addr, buf)
}

pub fn write_read(
    bus: usize,
    addr: u8,
    write_data: &[u8],
    read_buf: &mut [u8],
) -> Result<(), I2cError> {
    let slot = CONTROLLERS.get(bus).ok_or(I2cError::InvalidController)?;
    let guard = slot.lock();
    let ctrl = guard.as_ref().ok_or(I2cError::NotInitialized)?;
    ctrl.write_read(addr, write_data, read_buf)
}

/// Probe whether a 7-bit I2C target acknowledges a 1-byte read.
pub fn probe_device(bus: usize, addr: u8) -> bool {
    let mut byte = [0u8; 1];
    read(bus, addr, &mut byte).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn fast_mode_changes_only_the_speed_bits() {
        let mask = 3 << 1;
        assert_eq!(master_config(false) & mask, IC_CON_SPEED_STD);
        assert_eq!(master_config(true) & mask, IC_CON_SPEED_FAST);
        assert_eq!(master_config(true) & !mask, master_config(false) & !mask);
    }

    #[test_case]
    fn uninitialized_controller_returns_error() {
        let mut buf = [0u8; 1];
        assert_eq!(
            write(0, 0x15, &[0x01]),
            if controller_count() == 0 {
                Err(I2cError::NotInitialized)
            } else {
                Err(I2cError::Nack)
            }
        );
        assert!(read(MAX_CONTROLLERS, 0x15, &mut buf) == Err(I2cError::InvalidController));
    }

    #[test_case]
    fn rejects_empty_or_invalid_addresses() {
        let mut buf = [0u8; 0];
        if controller_count() == 0 {
            assert_eq!(read(0, 0x15, &mut buf), Err(I2cError::NotInitialized));
        } else {
            assert_eq!(read(0, 0x15, &mut buf), Err(I2cError::InvalidArgument));
            assert_eq!(write(0, 0x80, &[0x00]), Err(I2cError::InvalidArgument));
        }
    }
}
