use alloc::boxed::Box;

use crate::devices::block::{self, BlockDevice, BlockError};

const SECTOR_SIZE: usize = 512;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

/// A bounded view over a contiguous partition on an underlying block device.
pub struct PartitionDevice {
    inner: &'static dyn BlockDevice,
    start_lba: u32,
    sector_count: u32,
}

impl PartitionDevice {
    pub const fn new(inner: &'static dyn BlockDevice, start_lba: u32, sector_count: u32) -> Self {
        Self {
            inner,
            start_lba,
            sector_count,
        }
    }

    pub fn probe(raw_device: &'static dyn BlockDevice, label: &str) -> Option<Self> {
        let (start_lba, sector_count) = find_gpt_partition(raw_device, label)?;
        Some(Self::new(raw_device, start_lba, sector_count))
    }

    fn translate_lba(&self, lba: u32, count: u8) -> Result<u32, BlockError> {
        let end = lba
            .checked_add(u32::from(count))
            .ok_or(BlockError::InvalidRequest)?;
        if end > self.sector_count {
            return Err(BlockError::InvalidRequest);
        }
        self.start_lba
            .checked_add(lba)
            .ok_or(BlockError::InvalidRequest)
    }
}

impl BlockDevice for PartitionDevice {
    fn read_sectors(&self, lba: u32, count: u8, output: &mut [u8]) -> Result<(), BlockError> {
        let phys_lba = self.translate_lba(lba, count)?;
        self.inner.read_sectors(phys_lba, count, output)
    }

    fn write_sectors(&self, lba: u32, count: u8, input: &[u8]) -> Result<(), BlockError> {
        let phys_lba = self.translate_lba(lba, count)?;
        self.inner.write_sectors(phys_lba, count, input)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.inner.flush()
    }
}

fn entry_name_matches(name_bytes: &[u8], expected: &str) -> bool {
    let mut expected_iter = expected.encode_utf16();
    for pair in name_bytes.chunks_exact(2) {
        let code_unit = u16::from_le_bytes([pair[0], pair[1]]);
        if code_unit == 0 {
            return expected_iter.next().is_none();
        }
        if expected_iter.next() != Some(code_unit) {
            return false;
        }
    }
    expected_iter.next().is_none()
}

/// Scan the GPT partition table on `device` for a non-empty entry whose UTF-16LE
/// name matches `label`. Returns `(start_lba, sector_count)` if found and within
/// 32-bit LBA bounds.
pub fn find_gpt_partition(device: &dyn BlockDevice, label: &str) -> Option<(u32, u32)> {
    let mut header = [0u8; SECTOR_SIZE];
    device.read_sectors(1, 1, &mut header).ok()?;

    if &header[0..8] != GPT_SIGNATURE {
        return None;
    }

    let partition_entry_lba = u64::from_le_bytes(header[72..80].try_into().ok()?);
    let num_partition_entries = u32::from_le_bytes(header[80..84].try_into().ok()?);
    let size_of_partition_entry = u32::from_le_bytes(header[84..88].try_into().ok()?) as usize;

    if size_of_partition_entry < 128
        || num_partition_entries == 0
        || SECTOR_SIZE % size_of_partition_entry != 0
    {
        return None;
    }

    let entry_lba_base = u32::try_from(partition_entry_lba).ok()?;
    let entries_per_sector = SECTOR_SIZE / size_of_partition_entry;
    let total_sectors = num_partition_entries.div_ceil(entries_per_sector as u32);

    let mut sector_buf = [0u8; SECTOR_SIZE];
    let mut seen = 0u32;

    for sector_offset in 0..total_sectors {
        let lba = entry_lba_base.checked_add(sector_offset)?;
        device.read_sectors(lba, 1, &mut sector_buf).ok()?;

        for entry_idx in 0..entries_per_sector {
            if seen >= num_partition_entries {
                return None;
            }
            seen += 1;

            let start = entry_idx * size_of_partition_entry;
            let entry = &sector_buf[start..start + size_of_partition_entry];

            // Skip unused entries (all-zero Type GUID).
            if entry[0..16].iter().all(|&b| b == 0) {
                continue;
            }

            if !entry_name_matches(&entry[56..128], label) {
                continue;
            }

            let first_lba = u64::from_le_bytes(entry[32..40].try_into().ok()?);
            let last_lba = u64::from_le_bytes(entry[40..48].try_into().ok()?);
            if last_lba < first_lba {
                return None;
            }

            let start_lba = u32::try_from(first_lba).ok()?;
            let sector_count = u32::try_from(last_lba.checked_sub(first_lba)?.checked_add(1)?).ok()?;
            return Some((start_lba, sector_count));
        }
    }

    None
}

/// Register the GPT partition matching `label` if present, otherwise fall back
/// to registering `raw_device` directly at LBA 0.
pub fn register_with_gpt_fallback(raw_device: &'static dyn BlockDevice, label: &str) {
    if let Some(partition) = PartitionDevice::probe(raw_device, label) {
        crate::gop_println!("[GPT] {} LBA={} sectors={}", label, partition.start_lba, partition.sector_count);
        let leaked: &'static PartitionDevice = Box::leak(Box::new(partition));
        block::register(leaked);
    } else {
        crate::gop_println!("[GPT] {} probe failed, trying raw disk", label);
        block::register(raw_device);
    }
}
