//! USB Mass Storage Driver (Bulk-Only Transport + SCSI SBC).
//!
//! Wraps SCSI commands inside 31-byte Command Block Wrappers (CBW) and validates
//! 13-byte Command Status Wrappers (CSW):
//! - TEST UNIT READY (0x00)
//! - READ CAPACITY(10) (0x25)
//! - READ(10) (0x28)
//! - WRITE(10) (0x2A)
//! - SYNCHRONIZE CACHE(10) (0x35)
//!
//! Implements `crate::devices::block::BlockDevice` so ext2 and GPT partitioning
//! work transparently over USB flash drives.

use core::sync::atomic::{AtomicBool, Ordering};
use x86_64::instructions::interrupts;

static MSC_DETECTED: AtomicBool = AtomicBool::new(false);

use crate::devices::block::{BlockDevice, BlockError};
use crate::sync::{Mutex, Once};

use super::xhci::{self, UsbError};

const CBW_SIGNATURE: u32 = 0x4342_5355; // "USBC"
const CSW_SIGNATURE: u32 = 0x5342_5355; // "USBS"

const CBW_FLAG_IN: u8 = 0x80;
const CBW_FLAG_OUT: u8 = 0x00;

const SCSI_TEST_UNIT_READY: u8 = 0x00;
const SCSI_READ_CAPACITY_10: u8 = 0x25;
const SCSI_READ_10: u8 = 0x28;
const SCSI_WRITE_10: u8 = 0x2A;
const SCSI_SYNC_CACHE_10: u8 = 0x35;

const SECTOR_SIZE: usize = 512;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Cbw {
    signature: u32,
    tag: u32,
    data_transfer_length: u32,
    flags: u8,
    lun: u8,
    cb_length: u8,
    cb: [u8; 16],
}

#[cfg_attr(not(test), allow(dead_code))]
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
struct Csw {
    signature: u32,
    tag: u32,
    data_residue: u32,
    status: u8,
}

struct MscState {
    slot_id: u8,
    iface_num: u8,
    dci_in: u8,
    dci_out: u8,
    ep_in_addr: u8,
    ep_out_addr: u8,
    transport_failed: bool,
    next_tag: u32,
    block_count: u32,
    block_size: u32,
}

impl MscState {
    fn alloc_tag(&mut self) -> u32 {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        tag
    }

    fn phase(&mut self, op: u8, phase: &str, buf: &mut [u8], input: bool) -> Result<usize, BlockError> {
        let dci = if input { self.dci_in } else { self.dci_out };
        xhci::with_controller(|ctrl| ctrl.bulk_transfer(self.slot_id, dci, buf, input))
            .map_err(|err| {
                self.transport_failed = true;
                crate::gop_println!("[MSC] slot {} op={:#04x} {} failed: {:?}", self.slot_id, op, phase, err);
                map_usb_err(err)
            })
    }

    fn recover_transport(&mut self) -> Result<(), UsbError> {
        let slot = self.slot_id;
        let endpoints = [self.dci_in, self.dci_out];
        xhci::with_controller(|ctrl| ctrl.stop_bulk(slot, endpoints))?;
        // USB Bulk-Only Transport 5.3.4, reset followed by Clear Halt IN then OUT.
        let reset = super::core::setup_packet(0x21, 0xff, 0, u16::from(self.iface_num), 0);
        xhci::with_controller(|ctrl| ctrl.control_transfer(slot, reset, false, None))?;
        super::core::clear_endpoint_halt(slot, self.ep_in_addr)?;
        super::core::clear_endpoint_halt(slot, self.ep_out_addr)?;
        xhci::with_controller(|ctrl| ctrl.restart_bulk(slot, endpoints))?;
        self.transport_failed = false;
        Ok(())
    }

    fn bot_command(
        &mut self,
        cdb: &[u8],
        mut data: Option<&mut [u8]>,
        dir_in: bool,
    ) -> Result<(), BlockError> {
        if self.transport_failed {
            return Err(BlockError::Device);
        }
        let result = self.bot_once(cdb, data.as_deref_mut(), dir_in);
        if !self.transport_failed {
            return result;
        }
        if !self.reset_after_failure() {
            return result;
        }
        // A missing status cannot establish whether a write reached the media.
        if dir_in || cdb[0] == SCSI_TEST_UNIT_READY {
            let retry = self.bot_once(cdb, data, dir_in);
            crate::serial_println!("[MSC] recovered op={:#04x} retry={:?}", cdb[0], retry);
            // Return the failure to this caller, but leave the next request
            // a clean transport if possible. Never replay a second time.
            if self.transport_failed {
                self.reset_after_failure();
            }
            retry
        } else {
            result
        }
    }

    fn reset_after_failure(&mut self) -> bool {
        if let Err(err) = self.recover_transport() {
            crate::gop_println!("[MSC] slot {} reset failed: {:?}", self.slot_id, err);
            return false;
        }
        crate::gop_println!("[MSC] slot {} transport reset OK", self.slot_id);
        true
    }

    fn bot_once(
        &mut self,
        cdb: &[u8],
        data: Option<&mut [u8]>,
        dir_in: bool,
    ) -> Result<(), BlockError> {
        if cdb.is_empty() || cdb.len() > 16 {
            return Err(BlockError::InvalidRequest);
        }
        if self.transport_failed {
            return Err(BlockError::Device);
        }
        let tag = self.alloc_tag();
        let data_len = data.as_ref().map_or(0, |b| b.len());

        let mut cb = [0u8; 16];
        cb[..cdb.len()].copy_from_slice(cdb);

        let cbw = Cbw {
            signature: CBW_SIGNATURE.to_le(),
            tag: tag.to_le(),
            data_transfer_length: (data_len as u32).to_le(),
            flags: if dir_in && data_len > 0 {
                CBW_FLAG_IN
            } else {
                CBW_FLAG_OUT
            },
            lun: 0,
            cb_length: cdb.len() as u8,
            cb,
        };

        let mut cbw_bytes = [0u8; 31];
        unsafe {
            core::ptr::copy_nonoverlapping(
                (&cbw as *const Cbw).cast::<u8>(),
                cbw_bytes.as_mut_ptr(),
                31,
            );
        }

        if self.phase(cdb[0], "command", &mut cbw_bytes, false)? != 31 {
            self.transport_failed = true;
            return Err(BlockError::Device);
        }
        let transferred = match data {
            Some(buf) if !buf.is_empty() => self.phase(cdb[0], "data", buf, dir_in)?,
            _ => 0,
        };
        let mut csw_bytes = [0u8; 13];
        if self.phase(cdb[0], "status", &mut csw_bytes, true)? != 13 {
            self.transport_failed = true;
            return Err(BlockError::Device);
        }

        let sig = u32::from_le_bytes([csw_bytes[0], csw_bytes[1], csw_bytes[2], csw_bytes[3]]);
        let csw_tag = u32::from_le_bytes([csw_bytes[4], csw_bytes[5], csw_bytes[6], csw_bytes[7]]);
        let status = csw_bytes[12];
        let residue = u32::from_le_bytes([csw_bytes[8], csw_bytes[9], csw_bytes[10], csw_bytes[11]]);
        self.transport_failed = sig != CSW_SIGNATURE || csw_tag != tag || status > 1;
        // All supported commands have fixed-length responses. Consume the CSW
        // before reporting a short data phase to keep the next command aligned.
        if self.transport_failed || status != 0
            || residue != 0 || transferred != data_len
        {
            crate::serial_println!("[MSC] op={:#x} status={} bytes={}/{} residue={}",
                cdb[0], status, transferred, data_len, residue);
            return Err(BlockError::Device);
        }

        Ok(())
    }

    fn test_unit_ready(&mut self) -> Result<(), BlockError> {
        let cdb = [SCSI_TEST_UNIT_READY, 0, 0, 0, 0, 0];
        self.bot_command(&cdb, None, false)
    }

    fn read_capacity_10(&mut self) -> Result<(u32, u32), BlockError> {
        let cdb = [SCSI_READ_CAPACITY_10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut resp = [0u8; 8];
        self.bot_command(&cdb, Some(&mut resp), true)?;
        let last_lba = u32::from_be_bytes([resp[0], resp[1], resp[2], resp[3]]);
        let block_size = u32::from_be_bytes([resp[4], resp[5], resp[6], resp[7]]);
        Ok((last_lba.saturating_add(1), block_size))
    }

    fn read_10(&mut self, lba: u32, count: u16, out: &mut [u8]) -> Result<(), BlockError> {
        let lba_b = lba.to_be_bytes();
        let cnt_b = count.to_be_bytes();
        let cdb = [
            SCSI_READ_10,
            0,
            lba_b[0],
            lba_b[1],
            lba_b[2],
            lba_b[3],
            0,
            cnt_b[0],
            cnt_b[1],
            0,
        ];
        self.bot_command(&cdb, Some(out), true)
    }

    fn write_10(&mut self, lba: u32, count: u16, input: &[u8]) -> Result<(), BlockError> {
        let lba_b = lba.to_be_bytes();
        let cnt_b = count.to_be_bytes();
        let cdb = [
            SCSI_WRITE_10,
            0,
            lba_b[0],
            lba_b[1],
            lba_b[2],
            lba_b[3],
            0,
            cnt_b[0],
            cnt_b[1],
            0,
        ];
        let mut buf = alloc::vec::Vec::from(input);
        self.bot_command(&cdb, Some(&mut buf), false)
    }

    fn sync_cache_10(&mut self) -> Result<(), BlockError> {
        let cdb = [SCSI_SYNC_CACHE_10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        self.bot_command(&cdb, None, false)
    }
}

fn map_usb_err(err: UsbError) -> BlockError {
    match err {
        UsbError::NoController => BlockError::NoDevice,
        UsbError::Timeout => BlockError::Timeout,
        _ => BlockError::Device,
    }
}

static MSC_STATE: Once<Mutex<MscState>> = Once::new();
pub static USB_MSC_DEVICE: UsbMscDevice = UsbMscDevice;

pub struct UsbMscDevice;

fn check_range(lba: u32, count: u8, blocks: u32) -> Result<(), BlockError> {
    if count == 0 || lba.checked_add(u32::from(count)).is_none_or(|end| end > blocks) {
        return Err(BlockError::InvalidRequest);
    }
    Ok(())
}

impl BlockDevice for UsbMscDevice {
    fn read_sectors(&self, lba: u32, count: u8, output: &mut [u8]) -> Result<(), BlockError> {
        let expected_len = usize::from(count)
            .checked_mul(SECTOR_SIZE)
            .ok_or(BlockError::InvalidRequest)?;
        if count == 0 || output.len() != expected_len {
            return Err(BlockError::InvalidRequest);
        }

        interrupts::without_interrupts(|| {
            let mut msc = MSC_STATE.get().ok_or(BlockError::NoDevice)?.lock();
            if msc.block_size != SECTOR_SIZE as u32 {
                return Err(BlockError::Device);
            }
            check_range(lba, count, msc.block_count)?;
            msc.read_10(lba, u16::from(count), output)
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
            let mut msc = MSC_STATE.get().ok_or(BlockError::NoDevice)?.lock();
            if msc.block_size != SECTOR_SIZE as u32 {
                return Err(BlockError::Device);
            }
            check_range(lba, count, msc.block_count)?;
            msc.write_10(lba, u16::from(count), input)?;
            msc.sync_cache_10()
        })
    }

    fn flush(&self) -> Result<(), BlockError> {
        interrupts::without_interrupts(|| {
            let mut msc = MSC_STATE.get().ok_or(BlockError::NoDevice)?.lock();
            msc.sync_cache_10()
        })
    }
}

/// Called by `usb::core` when a USB Mass Storage (BOT) interface is enumerated.
pub fn attach(
    slot_id: u8,
    iface_num: u8,
    dci_in: u8,
    dci_out: u8,
    ep_in_addr: u8,
    ep_out_addr: u8,
) {
    MSC_DETECTED.store(true, Ordering::Release);
    if MSC_STATE.get().is_some() {
        return;
    }

    let mut state = MscState {
        slot_id,
        iface_num,
        dci_in,
        dci_out,
        ep_in_addr,
        ep_out_addr,
        transport_failed: false,
        next_tag: 1,
        block_count: 0,
        block_size: 512,
    };

    // Allow the device to settle after SET_CONFIGURATION. Only retry
    // completed commands. A transport failure requires endpoint recovery.
    xhci::delay_ms(100);
    let mut ready = false;
    for attempt in 0..20 {
        if state.test_unit_ready().is_ok() {
            ready = true;
            break;
        }
        if state.transport_failed {
            return;
        }
        let mut sense = [0u8; 18];
        if state.bot_command(&[0x03, 0, 0, 0, 18, 0], Some(&mut sense), true).is_ok() {
            let key = sense[2] & 0xf;
            if attempt == 0 || attempt == 19 {
                crate::gop_println!("[MSC] sense key={:#x} ASC={:#x} ASCQ={:#x}", key, sense[12], sense[13]);
            }
            if key != 2 && key != 6 {
                break;
            }
        } else if state.transport_failed {
            return;
        }
        xhci::delay_ms(100);
    }

    let capacity = state.read_capacity_10();
    if let Ok((blocks, block_size)) = capacity {
        crate::gop_println!("[MSC] slot {}: {} blocks x {} bytes", slot_id, blocks, block_size);
        if block_size != SECTOR_SIZE as u32 || blocks == 0 {
            crate::gop_println!("[MSC] unsupported disk geometry");
            return;
        }
        state.block_count = blocks;
        state.block_size = block_size;
        crate::serial_println!(
            "[OK] USB MSC ready={}: {} blocks x {} bytes",
            ready,
            blocks,
            block_size
        );
    } else {
        crate::gop_println!("[MSC] slot {} READ CAPACITY failed: {:?}", slot_id, capacity);
        crate::serial_println!("[WARN] USB MSC READ CAPACITY(10) failed: {:?}", capacity);
        return;
    }

    MSC_STATE.call_once(|| Mutex::new(state));
}

pub fn was_detected() -> bool {
    MSC_DETECTED.load(Ordering::Acquire)
}

pub(super) fn attached_slot() -> Option<u8> {
    MSC_STATE.get().map(|state| state.lock().slot_id)
}

pub fn is_available() -> bool {
    MSC_STATE.get().is_some()
}

pub fn register() {
    crate::devices::partition::register_with_gpt_fallback(&USB_MSC_DEVICE, "LEAFOS-EXT2");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn bot_wrapper_sizes_match_spec() {
        assert_eq!(core::mem::size_of::<Cbw>(), 31);
        assert_eq!(core::mem::size_of::<Csw>(), 13);
    }

    #[test_case]
    fn rejects_invalid_usb_msc_requests() {
        assert_eq!(check_range(7, 1, 8), Ok(()));
        assert_eq!(check_range(7, 2, 8), Err(BlockError::InvalidRequest));
        assert_eq!(check_range(8, 1, 8), Err(BlockError::InvalidRequest));
        assert_eq!(check_range(u32::MAX, 1, u32::MAX), Err(BlockError::InvalidRequest));
        assert_eq!(
            USB_MSC_DEVICE.read_sectors(0, 0, &mut []),
            Err(BlockError::InvalidRequest)
        );
        assert_eq!(
            USB_MSC_DEVICE.write_sectors(0, 1, &[0; 511]),
            Err(BlockError::InvalidRequest)
        );
    }
}
