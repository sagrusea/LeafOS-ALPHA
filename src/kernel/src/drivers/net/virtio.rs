//! Modern VirtIO PCI Ethernet, one polled RX/TX queue pair, no offloads.
use crate::devices::net::{MAX_FRAME_SIZE, NetDevice, TransmitError};
use crate::drivers::bus::{pci, virtio::*};
use core::ptr::{addr_of_mut, copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};

const NET_F_MAC: u32 = 1 << 5;
const NET_F_STATUS: u32 = 1 << 16;
const NET_S_LINK_UP: u16 = 1;
const STATUS: usize = 0x14;
const DRIVER: u8 = DEVICE_STATUS_ACKNOWLEDGE | DEVICE_STATUS_DRIVER;
const FEATURES: u8 = DRIVER | DEVICE_STATUS_FEATURES_OK;
const RX: u16 = 0;
const TX: u16 = 1;
// One bit per descriptor in Queue::in_flight.
const SLOTS: usize = u32::BITS as usize;
// VERSION_1 includes num_buffers even without mergeable receive buffers.
const HEADER: usize = 12;
const BUFFER: usize = 2048;

// Keep the entire split ring in one page. Each buffer is contained in a
// single page too, so no assumptions about adjacent physical frames are needed.
#[repr(C, align(4096))]
struct Ring {
    descriptors: [QueueDescriptor; SLOTS],
    avail_flags: u16,
    avail_index: u16,
    avail: [u16; SLOTS],
    used_event: u16,
    padding: u16,
    used_flags: u16,
    used_index: u16,
    used: [UsedElement; SLOTS],
    available_event: u16,
}
const _: () =
    assert!(size_of::<Ring>() == 4096 && 4096 % BUFFER == 0 && HEADER + MAX_FRAME_SIZE <= BUFFER);

#[repr(C)]
struct Dma {
    ring: Ring,
    buffers: [[u8; BUFFER]; SLOTS],
}

// The device retains DMA addresses for its lifetime. Only the first successful
// probe can claim this storage, and the task never lends it to the stack.
static CLAIMED: AtomicBool = AtomicBool::new(false);
static mut RX_DMA: core::mem::MaybeUninit<Dma> = core::mem::MaybeUninit::uninit();
static mut TX_DMA: core::mem::MaybeUninit<Dma> = core::mem::MaybeUninit::uninit();

struct Queue {
    dma: *mut Dma,
    doorbell: *mut u16,
    number: u16,
    available: u16,
    consumed: u16,
    in_flight: u32,
}

// Exclusive driver ownership can move between CPUs. DMA and MMIO mappings
// are permanent kernel mappings, and accesses are synchronized by the rings.
unsafe impl Send for Queue {}

impl Queue {
    unsafe fn setup(
        common: *mut u8,
        notify: *mut u8,
        caps: VirtioCapabilities,
        number: u16,
        dma: *mut Dma,
    ) -> Result<Self, ProbeError> {
        unsafe {
            write_u16(common, 0x16, number);
            if read_u16(common, 0x18) < SLOTS as u16 || read_u16(common, 0x1c) != 0 {
                return Err(ProbeError::QueueUnavailable);
            }
            let offset = usize::from(read_u16(common, 0x1e)) * caps.notify_multiplier as usize;
            let length = caps
                .notify
                .ok_or(ProbeError::MissingRequiredCapability)?
                .length as usize;
            if offset % 2 != 0 || offset + 2 > length.min(4096) {
                return Err(ProbeError::InvalidNotifyOffset);
            }
            write_bytes(dma, 0, 1);
            let ring = addr_of_mut!((*dma).ring);
            // VIRTQ_AVAIL_F_NO_INTERRUPT. The service polls both queues.
            (*ring).avail_flags = 1;
            for id in 0..SLOTS {
                let buffer = addr_of_mut!((*dma).buffers[id]).cast();
                (*ring).descriptors[id] = QueueDescriptor {
                    address: physical_address(buffer)?,
                    length: BUFFER as u32,
                    flags: if number == RX {
                        QUEUE_DESCRIPTOR_WRITE
                    } else {
                        0
                    },
                    next: 0,
                };
            }
            write_u16(common, 0x18, SLOTS as u16);
            write_u64(common, 0x20, physical_address(ring.cast())?);
            write_u64(
                common,
                0x28,
                physical_address(addr_of_mut!((*ring).avail_flags).cast())?,
            );
            write_u64(
                common,
                0x30,
                physical_address(addr_of_mut!((*ring).used_flags).cast())?,
            );
            fence(Ordering::Release);
            write_u16(common, 0x1c, 1);
            Ok(Self {
                dma,
                doorbell: notify.add(offset).cast(),
                number,
                available: 0,
                consumed: 0,
                in_flight: 0,
            })
        }
    }

    fn publish(&mut self, id: usize) {
        self.in_flight |= 1 << id;
        let slot = self.available as usize % SLOTS;
        self.available = self.available.wrapping_add(1);
        unsafe {
            let ring = addr_of_mut!((*self.dma).ring);
            write_volatile(addr_of_mut!((*ring).avail[slot]), id as u16);
            fence(Ordering::Release);
            write_volatile(addr_of_mut!((*ring).avail_index), self.available);
        }
    }

    fn kick(&self) {
        fence(Ordering::SeqCst);
        unsafe { write_volatile(self.doorbell, self.number) };
    }

    fn completed(&mut self) -> Option<(usize, usize)> {
        unsafe {
            let ring = addr_of_mut!((*self.dma).ring);
            let end = read_volatile(addr_of_mut!((*ring).used_index));
            if end == self.consumed || end.wrapping_sub(self.consumed) as usize > SLOTS {
                return None;
            }
            fence(Ordering::Acquire);
            let slot = self.consumed as usize % SLOTS;
            let entry = read_volatile(addr_of_mut!((*ring).used[slot]));
            self.consumed = self.consumed.wrapping_add(1);
            let id = entry.id as usize;
            if id >= SLOTS || self.in_flight & (1 << id) == 0 {
                return None;
            }
            self.in_flight &= !(1 << id);
            Some((id, entry.length as usize))
        }
    }
}

pub struct VirtioNet {
    mac: [u8; 6],
    // Permanent device configuration mapping, when NET_F_STATUS is offered.
    link: Option<usize>,
    rx: Queue,
    tx: Queue,
}

pub fn initialize() -> Result<Option<VirtioNet>, ProbeError> {
    // A transitional ID is usable only if the modern PCI capabilities exist.
    let Some(device) = probe(&[0x1041, 0x1000])? else {
        return Ok(None);
    };
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(ProbeError::QueueUnavailable);
    }
    let caps = device.capabilities;
    let common = map_capability(
        device,
        caps.common
            .filter(|c| c.length >= 0x38)
            .ok_or(ProbeError::MissingRequiredCapability)?,
    )?;
    let config = map_capability(
        device,
        caps.device
            .filter(|c| c.length >= 6)
            .ok_or(ProbeError::MissingRequiredCapability)?,
    )?;
    let notify = map_capability(
        device,
        caps.notify.ok_or(ProbeError::MissingRequiredCapability)?,
    )?;
    // Disable PCI INTx as well as requesting queue interrupt suppression.
    let command = pci::read_config_word(device.address, 4);
    pci::write_config_word(device.address, 4, command | (1 << 10));
    unsafe {
        write_u8(common, STATUS, 0);
        for _ in 0..100_000 {
            if read_u8(common, STATUS) == 0 {
                let result = start(common, config, notify, caps);
                if result.is_err() {
                    write_u8(common, STATUS, read_u8(common, STATUS) | 0x80);
                }
                return result.map(Some);
            }
            core::hint::spin_loop();
        }
    }
    Err(ProbeError::RequestTimeout)
}

unsafe fn start(
    common: *mut u8,
    config: *mut u8,
    notify: *mut u8,
    caps: VirtioCapabilities,
) -> Result<VirtioNet, ProbeError> {
    unsafe {
        write_u8(common, STATUS, DEVICE_STATUS_ACKNOWLEDGE);
        write_u8(common, STATUS, DRIVER);
        let mut link = None;
        for (page, required) in [(0, NET_F_MAC), (1, VIRTIO_FEATURE_VERSION_1)] {
            write_u32(common, 0, page);
            let offered = read_u32(common, 4);
            if offered & required != required {
                return Err(ProbeError::FeatureNegotiationFailed);
            }
            let mut selected = required;
            if page == 0
                && offered & NET_F_STATUS != 0
                && caps.device.is_some_and(|c| c.length >= 8)
            {
                selected |= NET_F_STATUS;
                link = Some(config.add(6) as usize);
            }
            write_u32(common, 8, page);
            write_u32(common, 12, selected);
        }
        write_u8(common, STATUS, FEATURES);
        if read_u8(common, STATUS) & DEVICE_STATUS_FEATURES_OK == 0 {
            return Err(ProbeError::FeatureNegotiationFailed);
        }
        // A multi-byte device configuration read must see one generation.
        let mac = (0..8)
            .find_map(|_| {
                let generation = read_u8(common, 0x15);
                let mac = core::array::from_fn(|i| read_u8(config, i));
                (generation == read_u8(common, 0x15)).then_some(mac)
            })
            .filter(|mac| *mac != [0; 6] && mac[0] & 1 == 0)
            .ok_or(ProbeError::InvalidResponse)?;
        let mut rx = Queue::setup(common, notify, caps, RX, addr_of_mut!(RX_DMA).cast())?;
        let tx = Queue::setup(common, notify, caps, TX, addr_of_mut!(TX_DMA).cast())?;
        for id in 0..SLOTS {
            rx.publish(id);
        }
        fence(Ordering::Release);
        write_u8(common, STATUS, FEATURES | DEVICE_STATUS_DRIVER_OK);
        rx.kick();
        Ok(VirtioNet { mac, link, rx, tx })
    }
}

impl NetDevice for VirtioNet {
    fn link_up(&mut self) -> bool {
        self.link
            .is_none_or(|address| unsafe { read_u16(address as *const u8, 0) & NET_S_LINK_UP != 0 })
    }

    fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    fn receive(&mut self, buffer: &mut [u8; MAX_FRAME_SIZE]) -> Option<usize> {
        let (id, length) = self.rx.completed()?;
        let valid = (HEADER + 14..=HEADER + MAX_FRAME_SIZE).contains(&length);
        if valid {
            unsafe {
                let src = addr_of_mut!((*self.rx.dma).buffers[id]).cast::<u8>();
                copy_nonoverlapping(src.add(HEADER), buffer.as_mut_ptr(), length - HEADER);
            }
        }
        self.rx.publish(id);
        self.rx.kick();
        valid.then(|| length - HEADER)
    }

    fn can_transmit(&mut self) -> bool {
        while self.tx.completed().is_some() {}
        self.tx.in_flight != u32::MAX
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), TransmitError> {
        if !(14..=MAX_FRAME_SIZE).contains(&frame.len()) {
            return Err(TransmitError::InvalidLength);
        }
        if !self.can_transmit() {
            return Err(TransmitError::QueueFull);
        }
        let id = self.tx.in_flight.trailing_ones() as usize;
        unsafe {
            let dst = addr_of_mut!((*self.tx.dma).buffers[id]).cast::<u8>();
            write_bytes(dst, 0, HEADER);
            copy_nonoverlapping(frame.as_ptr(), dst.add(HEADER), frame.len());
            let length = addr_of_mut!((*self.tx.dma).ring.descriptors[id].length);
            write_volatile(length, (HEADER + frame.len()) as u32);
        }
        self.tx.publish(id);
        self.tx.kick();
        Ok(())
    }
}
