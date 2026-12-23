//! USB subsystem (xHCI host controller, enumeration, Mass Storage, HID).

pub mod core;
pub mod hid;
pub mod msc;
pub mod xhci;

/// Probe for an xHCI controller, reset/address connected devices, and enumerate
/// supported classes (Mass Storage BOT and HID Boot Keyboard/Mouse).
pub fn initialize() -> bool {
    if !xhci::probe() {
        return false;
    }
    core::enumerate_all();
    true
}
