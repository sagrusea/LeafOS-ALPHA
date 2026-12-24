//! Modern VirtIO PCI discovery, register access and split ring layouts.
use crate::drivers::bus::pci::{
    self, PciAddress, bar_base as pci_bar_base, enable_memory_and_bus_master, read_config,
    read_config_byte, read_config_word,
};
use x86_64::VirtAddr;

const PCI_STATUS_CAPABILITIES: u16 = 1 << 4;
const PCI_CAPABILITY_LIST: u8 = 0x34;
const PCI_CAPABILITY_MIN: u8 = 0x40;
const PCI_CAPABILITY_MAX: u8 = 0xfc;
const PCI_CAPABILITY_VENDOR_SPECIFIC: u8 = 0x09;
const VIRTIO_VENDOR_ID: u16 = 0x1af4;
const MAX_CAPABILITIES: usize = 48;
pub const VIRTIO_FEATURE_VERSION_1: u32 = 1;
pub const DEVICE_STATUS_ACKNOWLEDGE: u8 = 1;
pub const DEVICE_STATUS_DRIVER: u8 = 2;
pub const DEVICE_STATUS_DRIVER_OK: u8 = 4;
pub const DEVICE_STATUS_FEATURES_OK: u8 = 8;
pub const QUEUE_DESCRIPTOR_WRITE: u16 = 2;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct QueueDescriptor {
    pub address: u64,
    pub length: u32,
    pub flags: u16,
    pub next: u16,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct UsedElement {
    pub id: u32,
    pub length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityRegion {
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VirtioCapabilities {
    pub common: Option<CapabilityRegion>,
    pub notify: Option<CapabilityRegion>,
    pub isr: Option<CapabilityRegion>,
    pub device: Option<CapabilityRegion>,
    pub notify_multiplier: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioPci {
    pub address: PciAddress,
    pub capabilities: VirtioCapabilities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    MalformedCapabilityList,
    MissingRequiredCapability,
    CouldNotEnableDevice,
    InvalidBar,
    MmioMappingFailed,
    MemoryUnavailable,
    VersionOneUnsupported,
    FeatureNegotiationFailed,
    QueueUnavailable,
    InvalidNotifyOffset,
    RequestTimeout,
    InvalidResponse,
}

fn region_for_capability(
    address: PciAddress,
    pointer: u8,
    minimum_length: u8,
) -> Result<(u8, CapabilityRegion), ProbeError> {
    let cap_length = read_config_byte(address, pointer + 2);
    if cap_length < minimum_length || u16::from(pointer) + u16::from(cap_length) > 0x100 {
        return Err(ProbeError::MalformedCapabilityList);
    }
    let region = CapabilityRegion {
        bar: read_config_byte(address, pointer + 4),
        offset: read_config(address, pointer + 8),
        length: read_config(address, pointer + 12),
    };
    if region.bar >= 6 || region.length == 0 {
        return Err(ProbeError::MalformedCapabilityList);
    }
    Ok((read_config_byte(address, pointer + 3), region))
}

fn parse_capabilities(address: PciAddress) -> Result<VirtioCapabilities, ProbeError> {
    let status = read_config_word(address, 0x06);
    if status & PCI_STATUS_CAPABILITIES == 0 {
        return Err(ProbeError::MissingRequiredCapability);
    }

    let mut capabilities = VirtioCapabilities::default();
    let mut visited = [false; 256];
    let mut pointer = read_config_byte(address, PCI_CAPABILITY_LIST) & !0x03;
    for _ in 0..MAX_CAPABILITIES {
        if pointer == 0 {
            break;
        }
        if !(PCI_CAPABILITY_MIN..=PCI_CAPABILITY_MAX).contains(&pointer)
            || visited[usize::from(pointer)]
        {
            return Err(ProbeError::MalformedCapabilityList);
        }
        visited[usize::from(pointer)] = true;

        if read_config_byte(address, pointer) == PCI_CAPABILITY_VENDOR_SPECIFIC {
            let cap_type = read_config_byte(address, pointer + 3);
            if (1..=4).contains(&cap_type) {
                let minimum_length = if cap_type == 2 { 20 } else { 16 };
                let (_, region) = region_for_capability(address, pointer, minimum_length)?;
                let target = match cap_type {
                    1 => &mut capabilities.common,
                    2 => &mut capabilities.notify,
                    3 => &mut capabilities.isr,
                    4 => &mut capabilities.device,
                    _ => unreachable!(),
                };
                if target.replace(region).is_some() {
                    return Err(ProbeError::MalformedCapabilityList);
                }
                if cap_type == 2 {
                    capabilities.notify_multiplier = read_config(address, pointer + 16);
                }
            }
        }
        pointer = read_config_byte(address, pointer + 1) & !0x03;
    }

    if pointer != 0 {
        return Err(ProbeError::MalformedCapabilityList);
    }
    Ok(capabilities)
}

fn bar_base(address: PciAddress, bar: u8) -> Result<u64, ProbeError> {
    pci_bar_base(address, bar)
        .filter(|base| *base != 0)
        .ok_or(ProbeError::InvalidBar)
}

pub fn map_capability(device: VirtioPci, region: CapabilityRegion) -> Result<*mut u8, ProbeError> {
    let physical = bar_base(device.address, region.bar)?
        .checked_add(u64::from(region.offset))
        .ok_or(ProbeError::InvalidBar)?;
    // The QEMU transport exposes each region on a separate page.
    if physical & 4095 != 0 {
        return Err(ProbeError::InvalidBar);
    }
    crate::mm::map_mmio_page(physical)
        .map(|address| address.as_mut_ptr::<u8>())
        .map_err(|_| ProbeError::MmioMappingFailed)
}

pub fn physical_address(pointer: *const u8) -> Result<u64, ProbeError> {
    crate::mm::with_manager(|manager| manager.translate_addr(VirtAddr::new(pointer as u64)))
        .map_err(|_| ProbeError::MemoryUnavailable)?
        .map(|address| address.as_u64())
        .ok_or(ProbeError::MemoryUnavailable)
}

pub unsafe fn read_u16(pointer: *const u8, offset: usize) -> u16 {
    unsafe { core::ptr::read_volatile(pointer.add(offset).cast::<u16>()) }
}

pub unsafe fn read_u32(pointer: *const u8, offset: usize) -> u32 {
    unsafe { core::ptr::read_volatile(pointer.add(offset).cast::<u32>()) }
}

pub unsafe fn write_u16(pointer: *mut u8, offset: usize, value: u16) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u16>(), value) };
}

pub unsafe fn write_u32(pointer: *mut u8, offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u32>(), value) };
}

pub unsafe fn write_u64(pointer: *mut u8, offset: usize, value: u64) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u64>(), value) };
}

pub unsafe fn read_u8(pointer: *const u8, offset: usize) -> u8 {
    unsafe { core::ptr::read_volatile(pointer.add(offset)) }
}

pub unsafe fn write_u8(pointer: *mut u8, offset: usize, value: u8) {
    unsafe { core::ptr::write_volatile(pointer.add(offset), value) };
}

pub fn probe(device_ids: &[u16]) -> Result<Option<VirtioPci>, ProbeError> {
    let address = pci::find_device(|addr| {
        let identity = read_config(addr, 0);
        (identity as u16 == VIRTIO_VENDOR_ID && device_ids.contains(&((identity >> 16) as u16)))
            .then_some(addr)
    });
    let Some(address) = address else {
        return Ok(None);
    };
    let capabilities = parse_capabilities(address)?;
    if capabilities.common.is_none()
        || capabilities.notify.is_none()
        || capabilities.isr.is_none()
        || capabilities.device.is_none()
    {
        return Err(ProbeError::MissingRequiredCapability);
    }
    if !enable_memory_and_bus_master(address) {
        return Err(ProbeError::CouldNotEnableDevice);
    }
    Ok(Some(VirtioPci {
        address,
        capabilities,
    }))
}
