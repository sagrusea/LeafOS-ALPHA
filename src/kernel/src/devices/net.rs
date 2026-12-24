//! Nonblocking Ethernet devices. A single service task owns each device.

/// Ethernet header and payload, excluding the frame check sequence.
pub const MAX_FRAME_SIZE: usize = 14 + 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Ethernet,
    Wifi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransmitError {
    QueueFull,
    InvalidLength,
}

pub trait NetDevice {
    fn mac_address(&self) -> [u8; 6];

    fn link_kind(&self) -> LinkKind {
        LinkKind::Ethernet
    }

    /// Ask the service for a restart window during address acquisition.
    fn rx_recovery_pending(&self) -> bool {
        false
    }

    /// Called only after taking the link offline, outside the stack lock.
    /// Unlike data-plane operations, recovery can sleep.
    fn recover_rx(&mut self) {}

    /// Devices without carrier detection can let the stack try immediately.
    fn link_up(&mut self) -> bool {
        true
    }

    /// Copy one complete frame into `buffer`, or return None if none is ready.
    fn receive(&mut self, buffer: &mut [u8; MAX_FRAME_SIZE]) -> Option<usize>;

    /// Reclaim completed transmissions and check for space for one frame.
    fn can_transmit(&mut self) -> bool;

    /// Queue a frame. The caller can reuse its storage immediately on return.
    fn transmit(&mut self, frame: &[u8]) -> Result<(), TransmitError>;
}
