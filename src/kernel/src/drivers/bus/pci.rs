use x86_64::instructions::port::Port;

const PCI_ADDRESS_PORT: u16 = 0x0cf8;
const PCI_DATA_PORT: u16 = 0x0cfc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciAddress {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

pub fn config_address(address: PciAddress, offset: u8) -> u32 {
    0x8000_0000
        | (u32::from(address.bus) << 16)
        | (u32::from(address.device) << 11)
        | (u32::from(address.function) << 8)
        | u32::from(offset & 0xfc)
}

pub fn read_config(address: PciAddress, offset: u8) -> u32 {
    let mut address_port = Port::<u32>::new(PCI_ADDRESS_PORT);
    let mut data_port = Port::<u32>::new(PCI_DATA_PORT);
    unsafe {
        address_port.write(config_address(address, offset));
        data_port.read()
    }
}

pub fn write_config_word(address: PciAddress, offset: u8, value: u16) {
    let mut address_port = Port::<u32>::new(PCI_ADDRESS_PORT);
    let mut data_port = Port::<u16>::new(PCI_DATA_PORT);
    unsafe {
        address_port.write(config_address(address, offset));
        data_port.write(value);
    }
}

pub fn read_config_byte(address: PciAddress, offset: u8) -> u8 {
    let value = read_config(address, offset);
    (value >> ((offset & 3) * 8)) as u8
}

pub fn read_config_word(address: PciAddress, offset: u8) -> u16 {
    let value = read_config(address, offset);
    (value >> ((offset & 2) * 8)) as u16
}

pub fn enable_memory_and_bus_master(address: PciAddress) -> bool {
    let command = read_config_word(address, 0x04) | 0x0006;
    write_config_word(address, 0x04, command);
    read_config_word(address, 0x04) & 0x0006 == 0x0006
}

pub fn bar_base(address: PciAddress, bar: u8) -> Option<u64> {
    let offset = 0x10u8 + bar * 4;
    let low = read_config(address, offset);
    if low & 1 != 0 {
        return None;
    }
    let kind = (low >> 1) & 3;
    let base = u64::from(low & !0x0f);
    if kind == 2 {
        if bar >= 5 {
            return None;
        }
        Some(base | (u64::from(read_config(address, offset + 4)) << 32))
    } else {
        Some(base)
    }
}

pub fn find_device<F, T>(mut predicate: F) -> Option<T>
where
    F: FnMut(PciAddress) -> Option<T>,
{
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
                if let Some(found) = predicate(address) {
                    return Some(found);
                }
            }
        }
    }
    None
}
