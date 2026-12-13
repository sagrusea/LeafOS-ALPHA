use alloc::vec::Vec;
use x86_64::VirtAddr;
use x86_64::instructions::port::Port;

const PCI_ADDRESS_PORT: u16 = 0x0cf8;
const PCI_DATA_PORT: u16 = 0x0cfc;
const PCI_STATUS_CAPABILITIES: u16 = 1 << 4;
const PCI_CAPABILITY_LIST: u8 = 0x34;
const PCI_CAPABILITY_MIN: u8 = 0x40;
const PCI_CAPABILITY_MAX: u8 = 0xfc;
const PCI_CAPABILITY_VENDOR_SPECIFIC: u8 = 0x09;
const VIRTIO_VENDOR_ID: u16 = 0x1af4;
const VIRTIO_GPU_DEVICE_ID: u16 = 0x1050;
const VIRTIO_GPU_LEGACY_DEVICE_ID: u16 = 0x1010;
const MAX_CAPABILITIES: usize = 48;
const QUEUE_SIZE: usize = 64;
const VIRTIO_FEATURE_VERSION_1: u32 = 1;
const DEVICE_STATUS_ACKNOWLEDGE: u8 = 1;
const DEVICE_STATUS_DRIVER: u8 = 2;
const DEVICE_STATUS_DRIVER_OK: u8 = 4;
const DEVICE_STATUS_FEATURES_OK: u8 = 8;
const GPU_CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const GPU_CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const GPU_CMD_SET_SCANOUT: u32 = 0x0103;
const GPU_CMD_RESOURCE_FLUSH: u32 = 0x0104;
const GPU_CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const GPU_CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const GPU_RESP_OK_NODATA: u32 = 0x1100;
const GPU_RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const GPU_COMMAND_HEADER_SIZE: usize = 24;
const GPU_DISPLAY_INFO_RESPONSE_SIZE: usize = 24 + 16 * 24;
const GPU_RESOURCE_ID: u32 = 1;
const GPU_MAX_WIDTH: usize = 2560;
const GPU_MAX_HEIGHT: usize = 1440;
const GPU_COMMAND_BUFFER_SIZE: usize = 64 * 1024;
const GPU_COMMAND_SLOT_SIZE: usize = 64;
const QUEUE_DESCRIPTOR_NEXT: u16 = 1;
const QUEUE_DESCRIPTOR_WRITE: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciAddress {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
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
pub struct VirtioGpuPci {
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

#[derive(Clone, Copy)]
#[repr(C)]
struct QueueDescriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[derive(Clone, Copy)]
struct GpuCommand {
    bytes: [u8; 56],
    length: usize,
    expected_response: u32,
}

impl GpuCommand {
    const fn empty() -> Self {
        Self {
            bytes: [0; 56],
            length: 0,
            expected_response: GPU_RESP_OK_NODATA,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct UsedElement {
    id: u32,
    length: u32,
}

#[repr(C, align(4096))]
struct QueueDescriptors([QueueDescriptor; QUEUE_SIZE]);

#[repr(C, align(4096))]
struct AvailableRing {
    flags: u16,
    index: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

#[repr(C, align(4096))]
struct UsedRing {
    flags: u16,
    index: u16,
    ring: [UsedElement; QUEUE_SIZE],
    available_event: u16,
}

#[repr(C, align(4096))]
struct DmaPage([u8; 4096]);

#[repr(C, align(4096))]
struct DmaCommand([u8; GPU_COMMAND_BUFFER_SIZE]);

static mut QUEUE_DESCRIPTORS: QueueDescriptors = QueueDescriptors(
    [QueueDescriptor {
        address: 0,
        length: 0,
        flags: 0,
        next: 0,
    }; QUEUE_SIZE],
);
static mut QUEUE_AVAILABLE: AvailableRing = AvailableRing {
    flags: 0,
    index: 0,
    ring: [0; QUEUE_SIZE],
    used_event: 0,
};
static mut QUEUE_USED: UsedRing = UsedRing {
    flags: 0,
    index: 0,
    ring: [UsedElement { id: 0, length: 0 }; QUEUE_SIZE],
    available_event: 0,
};
static mut COMMAND_PAGE: DmaCommand = DmaCommand([0; GPU_COMMAND_BUFFER_SIZE]);
static mut RESPONSE_PAGE: DmaPage = DmaPage([0; 4096]);
static mut ATTACH_COMMAND: DmaCommand = DmaCommand([0; GPU_COMMAND_BUFFER_SIZE]);
static GPU_QUEUE_LOCK: crate::sync::Mutex<()> = crate::sync::Mutex::new(());
static GPU_PRESENT_LOCK: crate::sync::Mutex<()> = crate::sync::Mutex::new(());
static GPU_DISPLAY: crate::sync::Mutex<Option<GpuDisplay>> = crate::sync::Mutex::new(None);
static GPU_FRAMEBUFFER: crate::sync::Mutex<Option<Vec<u8>>> = crate::sync::Mutex::new(None);
static GPU_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static GPU_SCANOUT_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy)]
struct GpuDisplay {
    notify: *mut u8,
    notify_offset: usize,
    width: usize,
    height: usize,
}

unsafe impl Sync for GpuDisplay {}
unsafe impl Send for GpuDisplay {}

fn config_address(address: PciAddress, offset: u8) -> u32 {
    0x8000_0000
        | (u32::from(address.bus) << 16)
        | (u32::from(address.device) << 11)
        | (u32::from(address.function) << 8)
        | u32::from(offset & 0xfc)
}

fn read_config(address: PciAddress, offset: u8) -> u32 {
    let mut address_port = Port::<u32>::new(PCI_ADDRESS_PORT);
    let mut data_port = Port::<u32>::new(PCI_DATA_PORT);
    unsafe {
        address_port.write(config_address(address, offset));
        data_port.read()
    }
}

fn write_config_word(address: PciAddress, offset: u8, value: u16) {
    let mut address_port = Port::<u32>::new(PCI_ADDRESS_PORT);
    let mut data_port = Port::<u16>::new(PCI_DATA_PORT);
    unsafe {
        address_port.write(config_address(address, offset));
        data_port.write(value);
    }
}

fn read_config_byte(address: PciAddress, offset: u8) -> u8 {
    let value = read_config(address, offset);
    (value >> ((offset & 3) * 8)) as u8
}

fn read_config_word(address: PciAddress, offset: u8) -> u16 {
    let value = read_config(address, offset);
    (value >> ((offset & 2) * 8)) as u16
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

fn is_gpu(address: PciAddress) -> bool {
    let identity = read_config(address, 0);
    let vendor = identity as u16;
    let device = (identity >> 16) as u16;
    vendor == VIRTIO_VENDOR_ID
        && matches!(device, VIRTIO_GPU_DEVICE_ID | VIRTIO_GPU_LEGACY_DEVICE_ID)
}

fn enable_memory_and_bus_master(address: PciAddress) -> bool {
    let command = read_config_word(address, 0x04) | 0x0006;
    write_config_word(address, 0x04, command);
    read_config_word(address, 0x04) & 0x0006 == 0x0006
}

fn bar_base(address: PciAddress, bar: u8) -> Result<u64, ProbeError> {
    let offset = 0x10u8 + bar * 4;
    let low = read_config(address, offset);
    if low & 1 != 0 {
        return Err(ProbeError::InvalidBar);
    }
    let kind = (low >> 1) & 3;
    let base = u64::from(low & !0x0f);
    if kind == 2 {
        if bar >= 5 {
            return Err(ProbeError::InvalidBar);
        }
        Ok(base | (u64::from(read_config(address, offset + 4)) << 32))
    } else {
        Ok(base)
    }
}

fn map_capability(device: VirtioGpuPci, region: CapabilityRegion) -> Result<*mut u8, ProbeError> {
    let physical = bar_base(device.address, region.bar)?
        .checked_add(u64::from(region.offset))
        .ok_or(ProbeError::InvalidBar)?;
    crate::mm::map_mmio_page(physical)
        .map(|address| address.as_mut_ptr::<u8>())
        .map_err(|_| ProbeError::MmioMappingFailed)
}

fn physical_address(pointer: *const u8) -> Result<u64, ProbeError> {
    crate::mm::with_manager(|manager| manager.translate_addr(VirtAddr::new(pointer as u64)))
        .map_err(|_| ProbeError::MemoryUnavailable)?
        .map(|address| address.as_u64())
        .ok_or(ProbeError::MemoryUnavailable)
}

unsafe fn read_u16(pointer: *const u8, offset: usize) -> u16 {
    unsafe { core::ptr::read_volatile(pointer.add(offset).cast::<u16>()) }
}

unsafe fn read_u32(pointer: *const u8, offset: usize) -> u32 {
    unsafe { core::ptr::read_volatile(pointer.add(offset).cast::<u32>()) }
}

unsafe fn write_u16(pointer: *mut u8, offset: usize, value: u16) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u16>(), value) };
}

unsafe fn write_u32(pointer: *mut u8, offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u32>(), value) };
}

unsafe fn write_u64(pointer: *mut u8, offset: usize, value: u64) {
    unsafe { core::ptr::write_volatile(pointer.add(offset).cast::<u64>(), value) };
}

fn submit_command(
    display: GpuDisplay,
    command_bytes: &[u8],
    response_bytes: usize,
    expected_response: u32,
) -> Result<(), ProbeError> {
    let _queue_guard = GPU_QUEUE_LOCK.lock();
    let command = unsafe { core::ptr::addr_of_mut!(COMMAND_PAGE.0).cast::<u8>() };
    let response = unsafe { core::ptr::addr_of_mut!(RESPONSE_PAGE.0).cast::<u8>() };
    let descriptors =
        unsafe { core::ptr::addr_of_mut!(QUEUE_DESCRIPTORS.0).cast::<QueueDescriptor>() };
    let available = core::ptr::addr_of_mut!(QUEUE_AVAILABLE);
    let used = core::ptr::addr_of_mut!(QUEUE_USED);

    if command_bytes.len() > GPU_COMMAND_BUFFER_SIZE || response_bytes > 4096 {
        return Err(ProbeError::InvalidResponse);
    }

    unsafe {
        core::ptr::write_bytes(command, 0, GPU_COMMAND_BUFFER_SIZE);
        core::ptr::write_bytes(response, 0, 4096);
        core::ptr::copy_nonoverlapping(command_bytes.as_ptr(), command, command_bytes.len());

        let command_descriptor = descriptors;
        let response_descriptor = descriptors.add(1);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*command_descriptor).address),
            physical_address(command)?,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*command_descriptor).length),
            command_bytes.len() as u32,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*command_descriptor).flags),
            QUEUE_DESCRIPTOR_NEXT,
        );
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*command_descriptor).next), 1);

        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*response_descriptor).address),
            physical_address(response)?,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*response_descriptor).length),
            response_bytes as u32,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*response_descriptor).flags),
            QUEUE_DESCRIPTOR_WRITE,
        );
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*response_descriptor).next), 0);

        let previous_used = read_u16(used.cast::<u8>(), 2);
        let available_index = read_u16(available.cast::<u8>(), 2);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*available).ring)
                .cast::<u16>()
                .add(usize::from(available_index % QUEUE_SIZE as u16)),
            0,
        );
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_u16(available.cast::<u8>(), 2, available_index.wrapping_add(1));
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        core::ptr::write_volatile(display.notify.add(display.notify_offset).cast::<u16>(), 0);

        let mut completed = false;
        for _ in 0..10_000_000 {
            if read_u16(used.cast::<u8>(), 2) != previous_used {
                completed = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !completed {
            return Err(ProbeError::RequestTimeout);
        }
        if read_u32(response, 0) != expected_response {
            return Err(ProbeError::InvalidResponse);
        }
    }
    Ok(())
}

fn submit_command_batch(display: GpuDisplay, commands: &[GpuCommand]) -> Result<(), ProbeError> {
    if commands.is_empty()
        || commands.len() > QUEUE_SIZE / 2
        || commands.iter().any(|command| {
            command.length == 0
                || command.length > GPU_COMMAND_SLOT_SIZE
                || command.length > command.bytes.len()
        })
    {
        return Err(ProbeError::InvalidResponse);
    }

    let _queue_guard = GPU_QUEUE_LOCK.lock();
    let command = unsafe { core::ptr::addr_of_mut!(COMMAND_PAGE.0).cast::<u8>() };
    let response = unsafe { core::ptr::addr_of_mut!(RESPONSE_PAGE.0).cast::<u8>() };
    let descriptors =
        unsafe { core::ptr::addr_of_mut!(QUEUE_DESCRIPTORS.0).cast::<QueueDescriptor>() };
    let available = core::ptr::addr_of_mut!(QUEUE_AVAILABLE);
    let used = core::ptr::addr_of_mut!(QUEUE_USED);
    let previous_used = unsafe { read_u16(used.cast::<u8>(), 2) };
    let available_index = unsafe { read_u16(available.cast::<u8>(), 2) };

    unsafe {
        core::ptr::write_bytes(command, 0, commands.len() * GPU_COMMAND_SLOT_SIZE);
        core::ptr::write_bytes(response, 0, commands.len() * GPU_COMMAND_HEADER_SIZE);

        for (index, request) in commands.iter().enumerate() {
            let command_offset = index * GPU_COMMAND_SLOT_SIZE;
            let response_offset = index * GPU_COMMAND_HEADER_SIZE;
            core::ptr::copy_nonoverlapping(
                request.bytes.as_ptr(),
                command.add(command_offset),
                request.length,
            );

            let command_descriptor = descriptors.add(index * 2);
            let response_descriptor = descriptors.add(index * 2 + 1);
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*command_descriptor).address),
                physical_address(command.add(command_offset))?,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*command_descriptor).length),
                request.length as u32,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*command_descriptor).flags),
                QUEUE_DESCRIPTOR_NEXT,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*command_descriptor).next),
                (index * 2 + 1) as u16,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*response_descriptor).address),
                physical_address(response.add(response_offset))?,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*response_descriptor).length),
                GPU_COMMAND_HEADER_SIZE as u32,
            );
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*response_descriptor).flags),
                QUEUE_DESCRIPTOR_WRITE,
            );
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*response_descriptor).next), 0);

            let ring_slot =
                usize::from(available_index.wrapping_add(index as u16) % QUEUE_SIZE as u16);
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*available).ring)
                    .cast::<u16>()
                    .add(ring_slot),
                (index * 2) as u16,
            );
        }

        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_u16(
            available.cast::<u8>(),
            2,
            available_index.wrapping_add(commands.len() as u16),
        );
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        core::ptr::write_volatile(display.notify.add(display.notify_offset).cast::<u16>(), 0);

        let expected = commands.len() as u16;
        let mut completed = false;
        for _ in 0..10_000_000 {
            if read_u16(used.cast::<u8>(), 2).wrapping_sub(previous_used) >= expected {
                completed = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !completed {
            return Err(ProbeError::RequestTimeout);
        }
        for (index, request) in commands.iter().enumerate() {
            if read_u32(response, index * GPU_COMMAND_HEADER_SIZE) != request.expected_response {
                return Err(ProbeError::InvalidResponse);
            }
        }
    }
    Ok(())
}

fn send_display_info_request(display: GpuDisplay) -> Result<(usize, usize), ProbeError> {
    let mut command = [0; GPU_COMMAND_HEADER_SIZE];
    command[..4].copy_from_slice(&GPU_CMD_GET_DISPLAY_INFO.to_le_bytes());
    submit_command(
        display,
        &command,
        GPU_DISPLAY_INFO_RESPONSE_SIZE,
        GPU_RESP_OK_DISPLAY_INFO,
    )?;
    let response = unsafe { core::ptr::addr_of!(RESPONSE_PAGE.0).cast::<u8>() };
    unsafe {
        if read_u32(response, 24 + 16) == 0 {
            return Err(ProbeError::InvalidResponse);
        }
        let width = read_u32(response, 24 + 8) as usize;
        let height = read_u32(response, 24 + 12) as usize;
        if width == 0 || height == 0 || width > GPU_MAX_WIDTH || height > GPU_MAX_HEIGHT {
            return Err(ProbeError::InvalidResponse);
        }
        Ok((width, height))
    }
}

fn write_command_u32(command: &mut [u8], offset: usize, value: u32) {
    command[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_command_u64(command: &mut [u8], offset: usize, value: u64) {
    command[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn create_gpu_resource(display: GpuDisplay) -> Result<(), ProbeError> {
    let backing_size = display
        .width
        .checked_mul(display.height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(ProbeError::MemoryUnavailable)?;
    let mut framebuffer = Vec::new();
    framebuffer
        .try_reserve_exact(backing_size)
        .map_err(|_| ProbeError::MemoryUnavailable)?;
    framebuffer.resize(backing_size, 0);
    *GPU_FRAMEBUFFER.lock() = Some(framebuffer);

    let framebuffer = GPU_FRAMEBUFFER.lock();
    let framebuffer = framebuffer.as_ref().ok_or(ProbeError::MemoryUnavailable)?;
    let attach = unsafe { core::ptr::addr_of_mut!(ATTACH_COMMAND.0).cast::<u8>() };
    unsafe {
        core::ptr::write_bytes(attach, 0, GPU_COMMAND_BUFFER_SIZE);
        write_u32(attach, 0, GPU_CMD_RESOURCE_ATTACH_BACKING);
        write_u32(attach, 24, GPU_RESOURCE_ID);
    }
    let mut entries = 0usize;
    let mut previous_address = 0u64;
    let mut previous_length = 0usize;
    let mut offset = 0usize;
    while offset < backing_size {
        let address = physical_address(unsafe { framebuffer.as_ptr().add(offset) })?;
        let length = (backing_size - offset).min(4096 - (address as usize & 4095));
        if entries != 0 && address == previous_address + previous_length as u64 {
            previous_length += length;
            unsafe {
                write_u32(attach, 32 + (entries - 1) * 16 + 8, previous_length as u32);
            }
        } else {
            let entry = 32 + entries * 16;
            if entry + 16 > GPU_COMMAND_BUFFER_SIZE {
                return Err(ProbeError::MemoryUnavailable);
            }
            unsafe {
                write_u64(attach, entry, address);
                write_u32(attach, entry + 8, length as u32);
            }
            previous_address = address;
            previous_length = length;
            entries += 1;
        }
        offset += length;
    }
    let command_length = 32 + entries * 16;
    unsafe {
        write_u32(attach, 28, entries as u32);
    }

    let mut command = [0; 40];
    write_command_u32(&mut command, 0, GPU_CMD_RESOURCE_CREATE_2D);
    write_command_u32(&mut command, 24, GPU_RESOURCE_ID);
    write_command_u32(&mut command, 28, 1);
    write_command_u32(&mut command, 32, display.width as u32);
    write_command_u32(&mut command, 36, display.height as u32);
    submit_command(
        display,
        &command,
        GPU_COMMAND_HEADER_SIZE,
        GPU_RESP_OK_NODATA,
    )?;

    let attach_bytes = unsafe { core::slice::from_raw_parts(attach, command_length) };
    submit_command(
        display,
        attach_bytes,
        GPU_COMMAND_HEADER_SIZE,
        GPU_RESP_OK_NODATA,
    )?;

    Ok(())
}

#[cfg(test)]
fn transfer_and_flush(
    display: GpuDisplay,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> Result<(), ProbeError> {
    let command = transfer_command(display, x, y, width, height)?;
    submit_command(
        display,
        &command,
        GPU_COMMAND_HEADER_SIZE,
        GPU_RESP_OK_NODATA,
    )?;

    let mut command = [0; 48];
    write_command_u32(&mut command, 0, GPU_CMD_RESOURCE_FLUSH);
    write_command_u32(&mut command, 24, x as u32);
    write_command_u32(&mut command, 28, y as u32);
    write_command_u32(&mut command, 32, width as u32);
    write_command_u32(&mut command, 36, height as u32);
    write_command_u32(&mut command, 40, GPU_RESOURCE_ID);
    submit_command(
        display,
        &command,
        GPU_COMMAND_HEADER_SIZE,
        GPU_RESP_OK_NODATA,
    )?;

    if !GPU_SCANOUT_ACTIVE.load(core::sync::atomic::Ordering::Acquire) {
        let mut command = [0; 48];
        write_command_u32(&mut command, 0, GPU_CMD_SET_SCANOUT);
        write_command_u32(&mut command, 32, display.width as u32);
        write_command_u32(&mut command, 36, display.height as u32);
        write_command_u32(&mut command, 40, 0);
        write_command_u32(&mut command, 44, GPU_RESOURCE_ID);
        submit_command(
            display,
            &command,
            GPU_COMMAND_HEADER_SIZE,
            GPU_RESP_OK_NODATA,
        )?;
        GPU_SCANOUT_ACTIVE.store(true, core::sync::atomic::Ordering::Release);
    }
    Ok(())
}

fn transfer_command(
    display: GpuDisplay,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> Result<[u8; 56], ProbeError> {
    let offset = y
        .checked_mul(display.width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
        .and_then(|offset| u64::try_from(offset).ok())
        .ok_or(ProbeError::MemoryUnavailable)?;

    let mut command = [0; 56];
    write_command_u32(&mut command, 0, GPU_CMD_TRANSFER_TO_HOST_2D);
    write_command_u32(&mut command, 24, x as u32);
    write_command_u32(&mut command, 28, y as u32);
    write_command_u32(&mut command, 32, width as u32);
    write_command_u32(&mut command, 36, height as u32);
    write_command_u64(&mut command, 40, offset);
    write_command_u32(&mut command, 48, GPU_RESOURCE_ID);
    Ok(command)
}

fn union_rect(
    left: (usize, usize, usize, usize),
    right: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    let x = left.0.min(right.0);
    let y = left.1.min(right.1);
    let right_edge = left
        .0
        .saturating_add(left.2)
        .max(right.0.saturating_add(right.2));
    let bottom_edge = left
        .1
        .saturating_add(left.3)
        .max(right.1.saturating_add(right.3));
    (x, y, right_edge - x, bottom_edge - y)
}

fn coalesce_damage_rects(
    damage: &[(usize, usize, usize, usize)],
    width: usize,
    height: usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut bounds = None;
    for &(x, y, rect_width, rect_height) in damage {
        let x = x.min(width);
        let y = y.min(height);
        let right = x.saturating_add(rect_width).min(width);
        let bottom = y.saturating_add(rect_height).min(height);
        if x >= right || y >= bottom {
            continue;
        }
        let rect = (x, y, right - x, bottom - y);
        bounds = Some(bounds.map_or(rect, |existing| union_rect(existing, rect)));
    }
    bounds
}

fn build_present_commands(
    display: GpuDisplay,
    rect: (usize, usize, usize, usize),
    scanout_active: bool,
) -> Result<([GpuCommand; 3], usize), ProbeError> {
    let mut commands = [GpuCommand::empty(); 3];
    let transfer = transfer_command(display, rect.0, rect.1, rect.2, rect.3)?;
    commands[0].bytes.copy_from_slice(&transfer);
    commands[0].length = transfer.len();

    let mut flush = [0; 48];
    write_command_u32(&mut flush, 0, GPU_CMD_RESOURCE_FLUSH);
    write_command_u32(&mut flush, 24, rect.0 as u32);
    write_command_u32(&mut flush, 28, rect.1 as u32);
    write_command_u32(&mut flush, 32, rect.2 as u32);
    write_command_u32(&mut flush, 36, rect.3 as u32);
    write_command_u32(&mut flush, 40, GPU_RESOURCE_ID);
    commands[1].bytes[..flush.len()].copy_from_slice(&flush);
    commands[1].length = flush.len();

    let mut count = 2;
    if !scanout_active {
        let mut set_scanout = [0; 48];
        write_command_u32(&mut set_scanout, 0, GPU_CMD_SET_SCANOUT);
        write_command_u32(&mut set_scanout, 32, display.width as u32);
        write_command_u32(&mut set_scanout, 36, display.height as u32);
        write_command_u32(&mut set_scanout, 40, 0);
        write_command_u32(&mut set_scanout, 44, GPU_RESOURCE_ID);
        commands[2].bytes[..set_scanout.len()].copy_from_slice(&set_scanout);
        commands[2].length = set_scanout.len();
        count += 1;
    }
    Ok((commands, count))
}

pub fn present_frame(damage: Option<&[(usize, usize, usize, usize)]>) -> Result<(), ProbeError> {
    let Some(display) = *GPU_DISPLAY.lock() else {
        return Ok(());
    };
    let _present_guard = GPU_PRESENT_LOCK.lock();
    let full_damage = [(0, 0, display.width, display.height)];
    let incoming = damage.unwrap_or(&full_damage);
    let Some(bounds) = coalesce_damage_rects(incoming, display.width, display.height) else {
        return Ok(());
    };

    let mut framebuffer = GPU_FRAMEBUFFER.lock();
    let Some(destination) = framebuffer.as_mut() else {
        return Err(ProbeError::MemoryUnavailable);
    };
    if !crate::framebuffer::copy_bgra_rect_to(
        bounds.0,
        bounds.1,
        bounds.2,
        bounds.3,
        destination,
        display.width,
    ) {
        return Err(ProbeError::MemoryUnavailable);
    }

    let scanout_active = GPU_SCANOUT_ACTIVE.load(core::sync::atomic::Ordering::Acquire);
    let (commands, count) = build_present_commands(display, bounds, scanout_active)?;
    submit_command_batch(display, &commands[..count])?;
    if !scanout_active {
        GPU_SCANOUT_ACTIVE.store(true, core::sync::atomic::Ordering::Release);
    }
    Ok(())
}

pub fn disable_presentation() {
    GPU_READY.store(false, core::sync::atomic::Ordering::Release);
    *GPU_DISPLAY.lock() = None;
}

pub fn is_initialized() -> bool {
    GPU_READY.load(core::sync::atomic::Ordering::Acquire)
}

fn initialize_transport(device: VirtioGpuPci) -> Result<GpuDisplay, ProbeError> {
    let common = map_capability(
        device,
        device
            .capabilities
            .common
            .ok_or(ProbeError::MissingRequiredCapability)?,
    )?;
    let notify = map_capability(
        device,
        device
            .capabilities
            .notify
            .ok_or(ProbeError::MissingRequiredCapability)?,
    )?;
    let common_length = device.capabilities.common.unwrap().length as usize;
    let notify_length = device.capabilities.notify.unwrap().length as usize;
    if common_length < 0x38 || notify_length < 2 {
        return Err(ProbeError::MissingRequiredCapability);
    }

    unsafe {
        write_u8(common, 0x14, 0);
        write_u8(common, 0x14, DEVICE_STATUS_ACKNOWLEDGE);
        write_u8(
            common,
            0x14,
            DEVICE_STATUS_ACKNOWLEDGE | DEVICE_STATUS_DRIVER,
        );

        write_u16(common, 0x16, 0);
        let queue_capacity = read_u16(common, 0x18);
        if queue_capacity == 0 {
            return Err(ProbeError::QueueUnavailable);
        }
        let queue_size = usize::from(queue_capacity).min(QUEUE_SIZE);
        if !queue_size.is_power_of_two() {
            return Err(ProbeError::QueueUnavailable);
        }

        write_u32(common, 0x00, 1);
        let device_features = read_u32(common, 0x04);
        if device_features & VIRTIO_FEATURE_VERSION_1 == 0 {
            return Err(ProbeError::VersionOneUnsupported);
        }

        write_u32(common, 0x08, 1);
        write_u32(common, 0x0c, VIRTIO_FEATURE_VERSION_1);
        write_u8(
            common,
            0x14,
            DEVICE_STATUS_ACKNOWLEDGE | DEVICE_STATUS_DRIVER | DEVICE_STATUS_FEATURES_OK,
        );
        if read_u8(common, 0x14) & DEVICE_STATUS_FEATURES_OK == 0 {
            write_u8(common, 0x14, 0x80);
            return Err(ProbeError::FeatureNegotiationFailed);
        }

        let descriptors = core::ptr::addr_of_mut!(QUEUE_DESCRIPTORS).cast::<u8>();
        let available = core::ptr::addr_of_mut!(QUEUE_AVAILABLE).cast::<u8>();
        let used = core::ptr::addr_of_mut!(QUEUE_USED).cast::<u8>();
        core::ptr::write_bytes(descriptors, 0, core::mem::size_of::<QueueDescriptors>());
        core::ptr::write_bytes(available, 0, core::mem::size_of::<AvailableRing>());
        core::ptr::write_bytes(used, 0, core::mem::size_of::<UsedRing>());
        write_u16(common, 0x18, queue_size as u16);
        write_u64(common, 0x20, physical_address(descriptors)?);
        write_u64(common, 0x28, physical_address(available)?);
        write_u64(common, 0x30, physical_address(used)?);
        write_u16(common, 0x1c, 1);

        let notify_offset = read_u16(common, 0x1e);
        let notify_byte_offset = usize::from(notify_offset)
            .checked_mul(device.capabilities.notify_multiplier as usize)
            .ok_or(ProbeError::InvalidNotifyOffset)?;
        if notify_byte_offset
            .checked_add(2)
            .is_none_or(|end| end > notify_length)
        {
            write_u8(common, 0x14, 0x80);
            return Err(ProbeError::InvalidNotifyOffset);
        }
        write_u8(
            common,
            0x14,
            DEVICE_STATUS_ACKNOWLEDGE
                | DEVICE_STATUS_DRIVER
                | DEVICE_STATUS_FEATURES_OK
                | DEVICE_STATUS_DRIVER_OK,
        );
        let mut display = GpuDisplay {
            notify,
            notify_offset: notify_byte_offset,
            width: 0,
            height: 0,
        };
        (display.width, display.height) = send_display_info_request(display)?;
        Ok(display)
    }
}

pub fn probe() -> Result<Option<VirtioGpuPci>, ProbeError> {
    for bus in 0..=u8::MAX {
        for device in 0..32 {
            let address = PciAddress {
                bus,
                device,
                function: 0,
            };
            if read_config(address, 0) as u16 == 0xffff {
                continue;
            }

            let header_type = read_config_byte(address, 0x0e);
            let function_count = if header_type & 0x80 == 0 { 1 } else { 8 };
            for function in 0..function_count {
                let address = PciAddress {
                    function,
                    ..address
                };
                if !is_gpu(address) {
                    continue;
                }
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
                return Ok(Some(VirtioGpuPci {
                    address,
                    capabilities,
                }));
            }
        }
    }
    Ok(None)
}

pub fn initialize() -> Result<bool, ProbeError> {
    GPU_READY.store(false, core::sync::atomic::Ordering::Release);
    let Some(device) = probe()? else {
        return Ok(false);
    };
    GPU_SCANOUT_ACTIVE.store(false, core::sync::atomic::Ordering::Release);
    let mut display = initialize_transport(device)?;
    if let Some((width, height)) = crate::framebuffer::dimensions()
        && width > 0
        && height > 0
        && width <= GPU_MAX_WIDTH
        && height <= GPU_MAX_HEIGHT
    {
        display.width = width;
        display.height = height;
    }
    create_gpu_resource(display)?;
    *GPU_DISPLAY.lock() = Some(display);
    GPU_READY.store(true, core::sync::atomic::Ordering::Release);
    crate::serial_println!(
        "[INFO] VirtIO GPU scanout {}x{} at {:02x}:{:02x}.{} initialized",
        display.width,
        display.height,
        device.address.bus,
        device.address.device,
        device.address.function
    );
    Ok(true)
}

unsafe fn read_u8(pointer: *const u8, offset: usize) -> u8 {
    unsafe { core::ptr::read_volatile(pointer.add(offset)) }
}

unsafe fn write_u8(pointer: *mut u8, offset: usize, value: u8) {
    unsafe { core::ptr::write_volatile(pointer.add(offset), value) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn config_address_encodes_bdf_and_aligned_register_offset() {
        let address = PciAddress {
            bus: 2,
            device: 3,
            function: 1,
        };
        assert_eq!(config_address(address, 0x13), 0x8002_1910);
    }

    #[test_case]
    fn pci_location_and_capability_structs_are_copyable() {
        let device = VirtioGpuPci {
            address: PciAddress {
                bus: 0,
                device: 2,
                function: 0,
            },
            capabilities: VirtioCapabilities {
                common: Some(CapabilityRegion {
                    bar: 0,
                    offset: 0x1000,
                    length: 0x100,
                }),
                ..VirtioCapabilities::default()
            },
        };
        assert_eq!(device.address.device, 2);
        assert_eq!(device.capabilities.common.unwrap().offset, 0x1000);
    }

    #[test_case]
    fn qemu_virtio_gpu_exposes_required_modern_pci_capabilities() {
        let device = probe()
            .expect("VirtIO GPU PCI probing")
            .expect("QEMU test configuration provides virtio-gpu-pci");
        assert!(device.capabilities.common.is_some());
        assert!(device.capabilities.notify.is_some());
        assert!(device.capabilities.isr.is_some());
        assert!(device.capabilities.device.is_some());
    }

    #[test_case]
    fn transfer_command_offsets_backing_store_to_the_damaged_rectangle() {
        let display = GpuDisplay {
            notify: core::ptr::null_mut(),
            notify_offset: 0,
            width: 640,
            height: 480,
        };
        let command = transfer_command(display, 3, 5, 7, 9).expect("valid damage rectangle");

        assert_eq!(
            u64::from_le_bytes(command[40..48].try_into().unwrap()),
            ((5 * display.width + 3) * 4) as u64
        );
        assert_eq!(u32::from_le_bytes(command[24..28].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(command[28..32].try_into().unwrap()), 5);
        assert_eq!(u32::from_le_bytes(command[32..36].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(command[36..40].try_into().unwrap()), 9);
    }

    #[test_case]
    fn present_damage_batches_one_transfer_and_flush_for_coalesced_rectangles() {
        let display = GpuDisplay {
            notify: core::ptr::null_mut(),
            notify_offset: 0,
            width: 640,
            height: 480,
        };
        let damage = [(3, 5, 7, 9), (40, 30, 2, 4), (700, 0, 5, 5)];
        let bounds = coalesce_damage_rects(&damage, display.width, display.height)
            .expect("visible damage should produce a bounding rectangle");
        assert_eq!(bounds, (3, 5, 39, 29));

        let (commands, count) =
            build_present_commands(display, bounds, true).expect("present command batch");
        assert_eq!(count, 2);
        assert_eq!(
            u32::from_le_bytes(commands[0].bytes[..4].try_into().unwrap()),
            GPU_CMD_TRANSFER_TO_HOST_2D
        );
        assert_eq!(
            u32::from_le_bytes(commands[1].bytes[..4].try_into().unwrap()),
            GPU_CMD_RESOURCE_FLUSH
        );
        assert_eq!(
            u32::from_le_bytes(commands[0].bytes[32..36].try_into().unwrap()),
            bounds.2 as u32
        );
        assert_eq!(
            u32::from_le_bytes(commands[1].bytes[36..40].try_into().unwrap()),
            bounds.3 as u32
        );

        let (initial_commands, initial_count) =
            build_present_commands(display, bounds, false).expect("first present command batch");
        assert_eq!(initial_count, 3);
        assert_eq!(
            u32::from_le_bytes(initial_commands[2].bytes[..4].try_into().unwrap()),
            GPU_CMD_SET_SCANOUT
        );
    }

    #[test_case]
    fn qemu_virtio_gpu_creates_resource_and_presents_scanout() {
        assert!(initialize().expect("VirtIO GPU initialization"));
        let display = GPU_DISPLAY.lock().expect("VirtIO GPU display is ready");
        if crate::framebuffer::is_initialized() {
            crate::framebuffer::draw_rect(0, 0, 8, 8, (0xe0, 0x80, 0x30));
            present_frame(Some(&[(0, 0, 8, 8)])).expect("VirtIO GPU damage presentation");
        } else {
            let _present_guard = GPU_PRESENT_LOCK.lock();
            let mut framebuffer = GPU_FRAMEBUFFER.lock();
            let framebuffer = framebuffer
                .as_mut()
                .expect("VirtIO GPU backing memory is allocated");
            for pixel in framebuffer.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[0x30, 0x80, 0xe0, 0xff]);
            }
            transfer_and_flush(display, 0, 0, display.width, display.height)
                .expect("VirtIO GPU transfer and scanout");
        }
        assert!(GPU_SCANOUT_ACTIVE.load(core::sync::atomic::Ordering::Acquire));
    }
}
