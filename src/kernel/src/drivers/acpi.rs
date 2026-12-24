use crate::sync::Once;

mod aml;
pub mod battery;
mod lenovo;

// Only call after heap setup. Firmware tables are permanently direct-mapped.
unsafe fn aml_tables(rsdp: u64, offset: u64) -> Option<alloc::vec::Vec<&'static [u8]>> {
    let (root, count, stride) = unsafe { root_table(rsdp, offset) }?;
    let mut streams = alloc::vec::Vec::new();
    for i in 0..count {
        let entry = root as usize + 36 + i * stride;
        let addr = if stride == 8 {
            unsafe { read_u64(entry) }
        } else {
            u64::from(unsafe { read_u32(entry) })
        };
        if addr == 0 {
            continue;
        }
        let Some((ptr, len)) = (unsafe { table(addr as usize, offset) }) else {
            continue;
        };
        let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
        match &bytes[..4] {
            b"SSDT" => streams.push(&bytes[36..]),
            b"FACP" if len >= 44 => {
                let extended = bytes
                    .get(140..148)
                    .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
                    .unwrap_or(0);
                let legacy = u64::from(unsafe { read_u32(ptr as usize + 40) });
                for address in [extended, legacy] {
                    if address == 0 {
                        continue;
                    }
                    if let Some((p, n)) = unsafe { table(address as usize, offset) } {
                        let dsdt = unsafe { core::slice::from_raw_parts(p, n) };
                        if &dsdt[..4] == b"DSDT" {
                            streams.insert(0, &dsdt[36..]);
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(streams)
}

const MAX_PROCESSORS: usize = 64;

#[derive(Clone, Copy)]
pub struct ApicInfo {
    pub local_apic_address: u64,
    pub io_apic_address: u64,
    pub io_apic_gsi_base: u32,
    pub pit_gsi: u32,
    pub keyboard_gsi: u32,
    pub mouse_gsi: u32,
    pub processor_count: usize,
    pub processor_ids: [u32; MAX_PROCESSORS],
}

static APIC_INFO: Once<Option<ApicInfo>> = Once::new();

fn checksum(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

unsafe fn read_u32(address: usize) -> u32 {
    unsafe { core::ptr::read_unaligned(address as *const u32) }
}

unsafe fn read_u64(address: usize) -> u64 {
    unsafe { core::ptr::read_unaligned(address as *const u64) }
}

unsafe fn table(address: usize, physical_offset: u64) -> Option<(*const u8, usize)> {
    let virtual_address = address.checked_add(physical_offset as usize)?;
    let header = virtual_address as *const u8;
    let length = unsafe { read_u32(virtual_address + 4) } as usize;
    if !(36..=1024 * 1024).contains(&length) {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(header, length) };
    checksum(bytes).then_some((header, length))
}

pub fn initialize(rsdp: u64, physical_offset: u64) {
    APIC_INFO.call_once(|| unsafe { parse(rsdp, physical_offset) });
}

pub fn info() -> Option<ApicInfo> {
    APIC_INFO.get().copied().flatten()
}

pub fn processor_ids() -> Option<&'static [u32]> {
    let info = APIC_INFO.get()?.as_ref()?;
    Some(&info.processor_ids[..info.processor_count])
}

pub fn processor_index(apic_id: u32) -> Option<usize> {
    processor_ids()?.iter().position(|&id| id == apic_id)
}

unsafe fn root_table(rsdp: u64, physical_offset: u64) -> Option<(*const u8, usize, usize)> {
    if rsdp == 0 {
        return None;
    }
    let rsdp_address = (rsdp as usize).checked_add(physical_offset as usize)?;
    let signature = unsafe { core::slice::from_raw_parts(rsdp_address as *const u8, 8) };
    if signature != b"RSD PTR " {
        return None;
    }
    let revision = unsafe { (rsdp_address as *const u8).add(15).read() };
    if revision == 0 {
        let bytes = unsafe { core::slice::from_raw_parts(rsdp_address as *const u8, 20) };
        if !checksum(bytes) {
            return None;
        }
    } else {
        let length = unsafe { read_u32(rsdp_address + 20) } as usize;
        if !(36..=4096).contains(&length) {
            return None;
        }
        let bytes = unsafe { core::slice::from_raw_parts(rsdp_address as *const u8, length) };
        if !checksum(bytes) {
            return None;
        }
    }

    let xsdt = if revision >= 2 {
        unsafe { read_u64(rsdp_address + 24) }
    } else {
        0
    };
    let rsdt = unsafe { read_u32(rsdp_address + 16) } as u64;
    let (root_address, entry_size) = if xsdt != 0 { (xsdt, 8) } else { (rsdt, 4) };
    let (root, root_length) = unsafe { table(root_address as usize, physical_offset)? };
    let entries = (root_length - 36) / entry_size;
    Some((root, entries, entry_size))
}

unsafe fn find_table(
    rsdp: u64,
    physical_offset: u64,
    name: &[u8; 4],
) -> Option<Option<(*const u8, usize)>> {
    let (root, entries, entry_size) = unsafe { root_table(rsdp, physical_offset)? };
    for index in 0..entries {
        let entry_address = root as usize + 36 + index * entry_size;
        let table_address = if entry_size == 8 {
            unsafe { read_u64(entry_address) }
        } else {
            unsafe { read_u32(entry_address) as u64 }
        };
        let (header, length) = unsafe { table(table_address as usize, physical_offset)? };
        let signature = unsafe { core::slice::from_raw_parts(header, 4) };
        if signature == name {
            return Some(Some((header, length)));
        }
    }
    Some(None)
}

unsafe fn parse(rsdp: u64, physical_offset: u64) -> Option<ApicInfo> {
    let (header, length) = unsafe { find_table(rsdp, physical_offset, b"APIC")?? };
    unsafe { parse_madt(header, length) }
}

// Match a segment-zero root-bus endpoint. Explicit DRHD endpoint scopes
// take precedence over the segment's INCLUDE_PCI_ALL unit.
fn root_dma_unit(
    mut records: &[u8],
    device: u8,
    function: u8,
) -> Result<Option<u64>, &'static str> {
    let mut explicit = None;
    let mut default = None;
    while !records.is_empty() {
        if records.len() < 4 {
            return Err("short DMAR record");
        }
        let size = u16::from_le_bytes([records[2], records[3]]) as usize;
        if !(4..=records.len()).contains(&size) {
            return Err("invalid DMAR size");
        }
        let record = &records[..size];
        records = &records[size..];
        if record[..2] != [0, 0] {
            continue;
        }
        if size < 16 {
            return Err("short VT-d unit");
        }
        if record[6..8] != [0, 0] {
            continue;
        }
        let base = u64::from_le_bytes(record[8..16].try_into().unwrap());
        if base == 0 || base & 4095 != 0 {
            return Err("invalid VT-d address");
        }
        if record[4] & 1 != 0 && default.replace(base).is_some() {
            return Err("ambiguous default VT-d unit");
        }
        let mut scopes = &record[16..];
        while !scopes.is_empty() {
            if scopes.len() < 6 {
                return Err("short VT-d scope");
            }
            let len = scopes[1] as usize;
            if !(6..=scopes.len()).contains(&len) {
                return Err("invalid VT-d scope");
            }
            if scopes[0] == 1 && scopes[5] == 0 {
                if len < 8 || len % 2 != 0 {
                    return Err("invalid PCI path");
                }
                if len == 8
                    && scopes[6..8] == [device, function]
                    && explicit.replace(base).is_some()
                {
                    return Err("ambiguous GPU VT-d unit");
                }
            }
            scopes = &scopes[len..];
        }
    }
    Ok(explicit.or(default))
}

pub(crate) fn check_root_dma(
    boot: &crate::boot_info::BootInfo,
    device: u8,
    function: u8,
) -> Result<(), &'static str> {
    let table = unsafe { find_table(boot.acpi_rsdp, boot.physical_memory_offset, b"DMAR") }
        .ok_or("ACPI lookup failed")?;
    let Some((header, length)) = table else {
        return Ok(());
    };
    let bytes = unsafe { core::slice::from_raw_parts(header, length) };
    let records = bytes.get(48..).ok_or("short DMAR table")?;
    let Some(base) = root_dma_unit(records, device, function)? else {
        return Ok(());
    };
    let page = crate::mm::map_mmio_page(base).map_err(|_| "VT-d register mapping failed")?;
    // GSTS.TES, read only. Never change the system's DMA protection.
    let status = unsafe { page.as_ptr::<u32>().add(0x1c / 4).read_volatile() };
    if status & (1 << 31) != 0 {
        return Err("GPU VT-d translation active");
    }
    Ok(())
}

#[cfg(test)]
#[test_case]
fn intel_gpu_uses_its_own_dmar_scope_before_the_default_unit() {
    let mut records = [0u8; 40];
    records[2] = 16;
    records[4] = 1;
    records[9] = 0x10;
    records[18] = 24;
    records[25] = 0x20;
    records[32..].copy_from_slice(&[1, 8, 0, 0, 0, 0, 2, 0]);
    assert_eq!(root_dma_unit(&records, 2, 0), Ok(Some(0x2000)));
    assert_eq!(root_dma_unit(&records, 3, 0), Ok(Some(0x1000)));
    records[33] = 12;
    assert!(root_dma_unit(&records, 2, 0).is_err());
}
unsafe fn parse_madt(header: *const u8, length: usize) -> Option<ApicInfo> {
    let base = header as usize;
    let local_apic_address = unsafe { read_u32(base + 36) } as u64;
    let mut info = ApicInfo {
        local_apic_address,
        io_apic_address: 0,
        io_apic_gsi_base: 0,
        pit_gsi: 0,
        keyboard_gsi: 1,
        mouse_gsi: 12,
        processor_count: 0,
        processor_ids: [0; MAX_PROCESSORS],
    };
    let mut offset = 44;
    while offset + 2 <= length {
        let entry = unsafe { header.add(offset) };
        let kind = unsafe { entry.read() };
        let entry_length = unsafe { entry.add(1).read() } as usize;
        if entry_length < 2 || offset + entry_length > length {
            return None;
        }
        match kind {
            0 if entry_length >= 8 => {
                let flags = unsafe { read_u32(entry as usize + 4) };
                if flags & 1 != 0 && info.processor_count < MAX_PROCESSORS {
                    info.processor_ids[info.processor_count] =
                        unsafe { entry.add(3).read() } as u32;
                    info.processor_count += 1;
                }
            }
            1 if entry_length >= 12 => {
                info.io_apic_address = unsafe { read_u32(entry as usize + 4) } as u64;
                info.io_apic_gsi_base = unsafe { read_u32(entry as usize + 8) };
            }
            2 if entry_length >= 10 => {
                let source = unsafe { entry.add(3).read() };
                let gsi = unsafe { read_u32(entry as usize + 4) };
                if source == 0 {
                    info.pit_gsi = gsi;
                } else if source == 1 {
                    info.keyboard_gsi = gsi;
                } else if source == 12 {
                    info.mouse_gsi = gsi;
                }
            }
            5 if entry_length >= 12 => {
                info.local_apic_address = unsafe { read_u64(entry as usize + 4) };
            }
            _ => {}
        }
        offset += entry_length;
    }
    (info.io_apic_address != 0).then_some(info)
}
