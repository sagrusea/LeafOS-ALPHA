use crate::sync::{Mutex, Once};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    InvalidRequest,
    NoDevice,
    Timeout,
    Device,
}

pub trait BlockDevice: Send + Sync {
    fn read_sectors(&self, lba: u32, count: u8, output: &mut [u8]) -> Result<(), BlockError>;
    fn write_sectors(&self, lba: u32, count: u8, input: &[u8]) -> Result<(), BlockError>;
    fn flush(&self) -> Result<(), BlockError>;
}

static ROOT_BLOCK_DEVICE: Once<Mutex<&'static dyn BlockDevice>> = Once::new();

pub fn register(device: &'static dyn BlockDevice) {
    ROOT_BLOCK_DEVICE.call_once(|| Mutex::new(device));
}

pub fn is_registered() -> bool {
    ROOT_BLOCK_DEVICE.get().is_some()
}

pub fn read_sectors(lba: u32, count: u8, output: &mut [u8]) -> Result<(), BlockError> {
    let device = ROOT_BLOCK_DEVICE.get().ok_or(BlockError::NoDevice)?.lock();
    device.read_sectors(lba, count, output)
}

pub fn write_sectors(lba: u32, count: u8, input: &[u8]) -> Result<(), BlockError> {
    let device = ROOT_BLOCK_DEVICE.get().ok_or(BlockError::NoDevice)?.lock();
    device.write_sectors(lba, count, input)
}

pub fn flush() -> Result<(), BlockError> {
    let device = ROOT_BLOCK_DEVICE.get().ok_or(BlockError::NoDevice)?.lock();
    device.flush()
}
