//! USB Core Enumeration & Standard Request Helpers.
//!
//! Issues GET_DESCRIPTOR (Device, Configuration, Interface, Endpoint) over EP0
//! Control Transfers, calls SET_CONFIGURATION, and matches USB interfaces:
//! - Class 0x08, Subclass 0x06, Protocol 0x50 -> USB Mass Storage (BOT)
//! - Class 0x03, Subclass 0x01, Protocol 0x01 -> USB HID Boot Keyboard
//! - Class 0x03, Subclass 0x01, Protocol 0x02 -> USB HID Boot Mouse

use alloc::vec;
use alloc::vec::Vec;

use super::hid;
use super::msc;
use super::xhci::{
    self, UsbError, EP_TYPE_BULK_IN, EP_TYPE_BULK_OUT, EP_TYPE_INTERRUPT_IN,
};

// Descriptor types
pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIGURATION: u8 = 2;
pub const DESC_INTERFACE: u8 = 4;
pub const DESC_ENDPOINT: u8 = 5;

// Standard USB requests
const REQ_CLEAR_FEATURE: u8 = 1;
const REQ_GET_DESCRIPTOR: u8 = 6;
const REQ_SET_CONFIGURATION: u8 = 9;

// USB Class codes
pub const CLASS_HID: u8 = 0x03;
pub const SUBCLASS_HID_BOOT: u8 = 0x01;
pub const PROTOCOL_HID_KEYBOARD: u8 = 0x01;
pub const PROTOCOL_HID_MOUSE: u8 = 0x02;

pub const CLASS_MASS_STORAGE: u8 = 0x08;
pub const SUBCLASS_MSC_SCSI: u8 = 0x06;
pub const PROTOCOL_MSC_BOT: u8 = 0x50;

// Endpoint transfer types (bmAttributes & 0x03)
const EP_ATTR_BULK: u8 = 2;
const EP_ATTR_INTERRUPT: u8 = 3;

#[derive(Debug, Clone, Copy)]
pub struct DeviceDescriptor {
    pub usb_version: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub max_packet_size0: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub num_configurations: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct EndpointDescriptor {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

impl EndpointDescriptor {
    pub fn is_in(&self) -> bool {
        (self.address & 0x80) != 0
    }

    pub fn transfer_type(&self) -> u8 {
        self.attributes & 0x03
    }
}

#[derive(Debug, Clone)]
pub struct InterfaceDescriptor {
    pub number: u8,
    pub alt_setting: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub report_descriptor_len: u16,
    pub endpoints: Vec<EndpointDescriptor>,
}

/// Build an 8-byte USB SETUP packet.
pub const fn setup_packet(
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
) -> [u8; 8] {
    let val = value.to_le_bytes();
    let idx = index.to_le_bytes();
    let len = length.to_le_bytes();
    [
        request_type,
        request,
        val[0],
        val[1],
        idx[0],
        idx[1],
        len[0],
        len[1],
    ]
}

pub fn get_descriptor(
    slot_id: u8,
    desc_type: u8,
    desc_index: u8,
    buf: &mut [u8],
) -> Result<usize, UsbError> {
    let value = (u16::from(desc_type) << 8) | u16::from(desc_index);
    let setup = setup_packet(0x80, REQ_GET_DESCRIPTOR, value, 0, buf.len() as u16);
    crate::serial_println!(
        "[USB] slot {}: GET_DESCRIPTOR type={} index={} len={}",
        slot_id, desc_type, desc_index, buf.len()
    );
    let result = xhci::with_controller(|ctrl| ctrl.control_transfer(slot_id, setup, true, Some(buf)));
    match &result {
        Err(e) => {
            crate::serial_println!(
                "[USB] slot {}: GET_DESCRIPTOR type={} index={} failed: {:?}",
                slot_id, desc_type, desc_index, e
            );
        }
        Ok(n) => {
            crate::serial_println!("[USB] slot {}: GET_DESCRIPTOR type={} OK bytes={}", slot_id, desc_type, n);
        }
    }
    result
}

pub fn set_configuration(slot_id: u8, config_value: u8) -> Result<(), UsbError> {
    let setup = setup_packet(0x00, REQ_SET_CONFIGURATION, u16::from(config_value), 0, 0);
    xhci::with_controller(|ctrl| {
        ctrl.control_transfer(slot_id, setup, false, None)?;
        Ok(())
    })
}

pub fn clear_endpoint_halt(slot_id: u8, ep_addr: u8) -> Result<(), UsbError> {
    let setup = setup_packet(0x02, REQ_CLEAR_FEATURE, 0, u16::from(ep_addr), 0);
    xhci::with_controller(|ctrl| {
        ctrl.control_transfer(slot_id, setup, false, None)?;
        Ok(())
    })
}

fn parse_device_descriptor(buf: &[u8]) -> Option<DeviceDescriptor> {
    if buf.len() < 18 || buf[0] < 18 || buf[1] != DESC_DEVICE {
        return None;
    }
    Some(DeviceDescriptor {
        usb_version: u16::from_le_bytes([buf[2], buf[3]]),
        device_class: buf[4],
        device_subclass: buf[5],
        device_protocol: buf[6],
        max_packet_size0: buf[7],
        vendor_id: u16::from_le_bytes([buf[8], buf[9]]),
        product_id: u16::from_le_bytes([buf[10], buf[11]]),
        num_configurations: buf[17],
    })
}

fn parse_configuration(buf: &[u8]) -> Option<(u8, Vec<InterfaceDescriptor>)> {
    if buf.len() < 9 || buf[1] != DESC_CONFIGURATION {
        return None;
    }
    let config_value = buf[5];
    let total_len = usize::from(u16::from_le_bytes([buf[2], buf[3]])).min(buf.len());
    let mut interfaces: Vec<InterfaceDescriptor> = Vec::new();
    let mut offset = 0usize;

    while offset + 2 <= total_len {
        let len = usize::from(buf[offset]);
        let dtype = buf[offset + 1];
        if len < 2 || offset + len > total_len {
            break;
        }
        let desc = &buf[offset..offset + len];
        match dtype {
            DESC_INTERFACE if len >= 9 => {
                interfaces.push(InterfaceDescriptor {
                    number: desc[2],
                    alt_setting: desc[3],
                    class: desc[5],
                    subclass: desc[6],
                    protocol: desc[7],
                    report_descriptor_len: 0,
                    endpoints: Vec::new(),
                });
            }
            // HID class descriptor lists subordinate descriptor types and lengths.
            0x21 if len >= 9 => {
                if let Some(iface) = interfaces.last_mut()
                    && iface.class == CLASS_HID
                {
                    for entry in desc[6..].chunks_exact(3).take(usize::from(desc[5])) {
                        if entry[0] == 0x22 {
                            iface.report_descriptor_len = u16::from_le_bytes([entry[1], entry[2]]);
                            break;
                        }
                    }
                }
            }
            DESC_ENDPOINT if len >= 7 => {
                if let Some(iface) = interfaces.last_mut() {
                    iface.endpoints.push(EndpointDescriptor {
                        address: desc[2],
                        attributes: desc[3],
                        max_packet_size: u16::from_le_bytes([desc[4], desc[5]]) & 0x07FF,
                        interval: desc[6],
                    });
                }
            }
            _ => {}
        }
        offset += len;
    }

    Some((config_value, interfaces))
}

/// Enumerate all connected slots reported by xHCI and attach matching MSC / HID drivers.
pub fn enumerate_all() {
    let slots = xhci::connected_slots();
    for slot in slots {
        if let Err(err) = enumerate_slot(slot.slot_id, slot.speed, false) {
            crate::serial_println!(
                "[USB] enumeration failed: port={} slot={} speed={} error={:?}",
                slot.port, slot.slot_id, slot.speed, err
            );
        }
    }
}

pub(super) fn enumerate_slot(slot_id: u8, speed: u8, hid_only: bool) -> Result<(), UsbError> {
    // 1. Read first 8 bytes of Device Descriptor to learn bMaxPacketSize0 (critical for Full-Speed)
    let mut dev_prefix = [0u8; 8];
    get_descriptor(slot_id, DESC_DEVICE, 0, &mut dev_prefix)?;
    if dev_prefix[1] != DESC_DEVICE {
        return Err(UsbError::DescriptorError);
    }
    let mps0 = u16::from(dev_prefix[7]);
    if speed == 1 && mps0 > 8 {
        let _ = xhci::with_controller(|ctrl| ctrl.update_ep0_max_packet(slot_id, mps0));
    }

    // 2. Read full 18-byte Device Descriptor
    let mut dev_buf = [0u8; 18];
    get_descriptor(slot_id, DESC_DEVICE, 0, &mut dev_buf)?;
    let dev = parse_device_descriptor(&dev_buf).ok_or(UsbError::DescriptorError)?;

    // 3. Read Configuration Descriptor header (9 bytes) to get wTotalLength
    let mut cfg_hdr = [0u8; 9];
    get_descriptor(slot_id, DESC_CONFIGURATION, 0, &mut cfg_hdr)?;
    if cfg_hdr[1] != DESC_CONFIGURATION {
        return Err(UsbError::DescriptorError);
    }
    let total_len = usize::from(u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]])).clamp(9, 1024);
    let mut cfg_buf = vec![0u8; total_len];
    get_descriptor(slot_id, DESC_CONFIGURATION, 0, &mut cfg_buf)?;

    let (config_value, interfaces) =
        parse_configuration(&cfg_buf).ok_or(UsbError::DescriptorError)?;

    crate::serial_println!(
        "[USB] slot {}: VID={:04x} PID={:04x} cfg={} ifaces={}",
        slot_id,
        dev.vendor_id,
        dev.product_id,
        config_value,
        interfaces.len()
    );

    let mut configured = false;
    let ensure_configured = |configured: &mut bool| -> Result<(), UsbError> {
        if !*configured {
            set_configuration(slot_id, config_value)?;
            *configured = true;
        }
        Ok(())
    };

    for iface in &interfaces {
        if !hid_only && iface.class == CLASS_MASS_STORAGE
            && iface.subclass == SUBCLASS_MSC_SCSI
            && iface.protocol == PROTOCOL_MSC_BOT
        {
            let ep_in = iface
                .endpoints
                .iter()
                .find(|ep| ep.transfer_type() == EP_ATTR_BULK && ep.is_in());
            let ep_out = iface
                .endpoints
                .iter()
                .find(|ep| ep.transfer_type() == EP_ATTR_BULK && !ep.is_in());
            if let (Some(ep_in), Some(ep_out)) = (ep_in, ep_out) {
                ensure_configured(&mut configured)?;
                let dci_in = xhci::with_controller(|ctrl| {
                    ctrl.configure_endpoint(
                        slot_id,
                        ep_in.address,
                        EP_TYPE_BULK_IN,
                        ep_in.max_packet_size,
                        0,
                    )
                })?;
                let dci_out = xhci::with_controller(|ctrl| {
                    ctrl.configure_endpoint(
                        slot_id,
                        ep_out.address,
                        EP_TYPE_BULK_OUT,
                        ep_out.max_packet_size,
                        0,
                    )
                })?;
                msc::attach(slot_id, iface.number, dci_in, dci_out, ep_in.address, ep_out.address);
                if !msc::is_available() {
                    continue;
                }
                crate::serial_println!(
                    "[OK] USB Mass Storage attached: slot={} iface={} in_dci={} out_dci={}",
                    slot_id,
                    iface.number,
                    dci_in,
                    dci_out
                );
            }
        } else if iface.alt_setting == 0
            && iface.class == CLASS_HID
            && iface.subclass == SUBCLASS_HID_BOOT
            && matches!(iface.protocol, PROTOCOL_HID_KEYBOARD | PROTOCOL_HID_MOUSE)
        {
            let ep_in = iface
                .endpoints
                .iter()
                .find(|ep| ep.transfer_type() == EP_ATTR_INTERRUPT && ep.is_in());
            if let Some(ep_in) = ep_in {
                ensure_configured(&mut configured)?;
                let dci_in = xhci::with_controller(|ctrl| {
                    ctrl.configure_endpoint(
                        slot_id,
                        ep_in.address,
                        EP_TYPE_INTERRUPT_IN,
                        ep_in.max_packet_size,
                        ep_in.interval,
                    )
                })?;
                match iface.protocol {
                    PROTOCOL_HID_KEYBOARD => {
                        hid::attach_keyboard(slot_id, iface.number, dci_in, ep_in.max_packet_size);
                        crate::serial_println!(
                            "[OK] USB HID Boot Keyboard attached: slot={} iface={} dci={}",
                            slot_id,
                            iface.number,
                            dci_in
                        );
                    }
                    PROTOCOL_HID_MOUSE => {
                        hid::attach_mouse(
                            slot_id, iface.number, dci_in, ep_in.max_packet_size,
                            iface.report_descriptor_len,
                            (dev.vendor_id, dev.product_id),
                        )?;
                        crate::serial_println!(
                            "[OK] USB HID Mouse attached: slot={} iface={} dci={}",
                            slot_id,
                            iface.number,
                            dci_in
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn parses_configuration_with_msc_and_hid_endpoints() {
        // Config, HID keyboard interface, HID descriptor and interrupt endpoint.
        let buf: [u8; 34] = [
            9, DESC_CONFIGURATION, 34, 0, 1, 1, 0, 0x80, 50,
            9, DESC_INTERFACE, 0, 0, 1, CLASS_HID, SUBCLASS_HID_BOOT, PROTOCOL_HID_KEYBOARD, 0,
            9, 0x21, 0x11, 1, 0, 1, 0x22, 0x23, 1,
            7, DESC_ENDPOINT, 0x81, EP_ATTR_INTERRUPT, 8, 0, 10,
        ];
        let (cfg, ifaces) = parse_configuration(&buf).unwrap();
        assert_eq!(cfg, 1);
        assert_eq!(ifaces.len(), 1);
        assert_eq!(ifaces[0].class, CLASS_HID);
        assert_eq!(ifaces[0].report_descriptor_len, 0x123);
        assert_eq!(ifaces[0].endpoints.len(), 1);
        assert!(ifaces[0].endpoints[0].is_in());
        assert_eq!(ifaces[0].endpoints[0].max_packet_size, 8);
    }
}
