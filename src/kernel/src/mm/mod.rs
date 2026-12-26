use crate::sync::Mutex;
use crate::sync::Once;
use x86_64::{
    PhysAddr, VirtAddr,
    registers::control::Cr3,
    structures::paging::{
        FrameAllocator, FrameDeallocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags,
        PhysFrame, Size2MiB, Size4KiB, Translate,
        mapper::CleanUp,
        mapper::{MapToError, UnmapError},
        page::PageRangeInclusive,
        page_table::PageTableEntry,
    },
};

use crate::boot_info::BootInfo;
use alloc::vec::Vec;

pub mod heap;

const EFI_CONVENTIONAL_MEMORY: u32 = 7;
pub const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const IA32_PAT: u32 = 0x277;
const WC_PAT_INDEX: u32 = 7;
const WC_MEMORY_TYPE: u64 = 1;
static FRAMEBUFFER_WC_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
const EFI_DESCRIPTOR_MIN_SIZE: usize = 40;
// Track runs rather than individual frames. A large image buffer alone can
// return tens of thousands of adjacent pages when a viewer exits.
const RECLAIMED_RUN_CAPACITY: usize = 1024;
// One unmapped leaf frame plus up to three now-empty lower-level page tables.
const MAX_FRAMES_RECLAIMED_PER_UNMAP: usize = 4;
const EFI_MEMORY_MAP_VERSION: u32 = 2;
const EFI_MEMORY_DESCRIPTOR_VERSION: u32 = 1;
pub const KERNEL_STACK_PML4_INDEX: usize = 254;
pub const KERNEL_STACK_REGION_START: u64 = (KERNEL_STACK_PML4_INDEX as u64) << 39;
pub const USER_PML4_INDEX: usize = 255;
pub const USER_SPACE_START: u64 = (USER_PML4_INDEX as u64) << 39;
pub const USER_SPACE_END: u64 = USER_SPACE_START + (1 << 39);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryError {
    MissingMemoryMap,
    InvalidMemoryMap,
    InvalidPhysicalAddressWidth,
    InvalidBootInfo,
    InvalidPageTableRoot,
    InvalidPhysicalMemoryOffset,
    PhysicalAddressOutOfRange,
    FrameReclaimCapacityExceeded,
    NotInitialized,
    FrameAllocationFailed,
    NoUserAddressSpaceSlot,
    MmioMappingFailed,
}

#[derive(Debug)]
pub enum MappingError {
    PhysicalAddressOutOfRange,
    InvalidPageTableRoot,
    Mapper(MapToError<Size4KiB>),
    FlagUpdate(x86_64::structures::paging::mapper::FlagUpdateError),
}

#[derive(Debug)]
pub enum UnmappingError {
    PageNotMapped,
    FrameNotAllocatorOwned,
    ReclaimCapacityExceeded,
    Mapper(UnmapError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserPageAccess {
    ReadOnly,
    ReadWrite,
    ReadExecute,
}

#[derive(Debug)]
pub enum AddressSpaceError {
    Memory(MemoryError),
    Mapping(MappingError),
    Unmapping(UnmappingError),
    InvalidUserPage,
    DuplicateUserPage,
    UserPageNotMapped,
    AllocationFailed,
    Released,
    ActiveAddressSpace,
}

/// Failure while validating or copying a range supplied by user mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserMemoryError {
    InvalidAddress,
    Unmapped,
    NotWritable,
    InactiveAddressSpace,
}

pub struct AddressSpace {
    root: Option<PhysFrame<Size4KiB>>,
    // Keep mappings ordered so allocating a large contiguous buffer doesn't
    // scan every existing mapping once for each additional page.
    user_pages: Vec<(Page<Size4KiB>, UserPageAccess)>,
}

impl AddressSpace {
    fn page_index(&self, page: Page<Size4KiB>) -> Result<usize, usize> {
        self.user_pages
            .binary_search_by_key(&page.start_address(), |(p, _)| p.start_address())
    }

    pub fn root_physical_address(&self) -> Option<PhysAddr> {
        self.root.map(|root| root.start_address())
    }

    pub fn contains_user_address(address: VirtAddr) -> bool {
        (USER_SPACE_START..USER_SPACE_END).contains(&address.as_u64())
    }

    pub fn map_user_page(
        &mut self,
        page: Page<Size4KiB>,
        access: UserPageAccess,
    ) -> Result<PhysAddr, AddressSpaceError> {
        let root = self.root.ok_or(AddressSpaceError::Released)?;
        if usize::from(page.p4_index()) != USER_PML4_INDEX {
            return Err(AddressSpaceError::InvalidUserPage);
        }
        let index = match self.page_index(page) {
            Ok(_) => return Err(AddressSpaceError::DuplicateUserPage),
            Err(index) => index,
        };
        self.user_pages
            .try_reserve(1)
            .map_err(|_| AddressSpaceError::AllocationFailed)?;

        let frame = with_manager(|manager| manager.map_user_page(root, page, access))
            .map_err(AddressSpaceError::Memory)?
            .map_err(AddressSpaceError::Mapping)?;
        self.user_pages.insert(index, (page, access));
        Ok(frame.start_address())
    }

    pub fn unmap_user_page(&mut self, page: Page<Size4KiB>) -> Result<(), AddressSpaceError> {
        let root = self.root.ok_or(AddressSpaceError::Released)?;
        let index = self
            .page_index(page)
            .map_err(|_| AddressSpaceError::UserPageNotMapped)?;
        with_manager(|manager| manager.unmap_page(root, page))
            .map_err(AddressSpaceError::Memory)?
            .map_err(AddressSpaceError::Unmapping)?;
        self.user_pages.remove(index);
        Ok(())
    }

    pub fn user_page_access(&self, page: Page<Size4KiB>) -> Option<UserPageAccess> {
        self.page_index(page)
            .ok()
            .map(|index| self.user_pages[index].1)
    }

    pub fn set_user_page_access(
        &mut self,
        page: Page<Size4KiB>,
        access: UserPageAccess,
    ) -> Result<(), AddressSpaceError> {
        let root = self.root.ok_or(AddressSpaceError::Released)?;
        if usize::from(page.p4_index()) != USER_PML4_INDEX {
            return Err(AddressSpaceError::InvalidUserPage);
        }
        let index = self
            .page_index(page)
            .map_err(|_| AddressSpaceError::UserPageNotMapped)?;
        let entry = &mut self.user_pages[index];
        if entry.1 == access {
            return Ok(());
        }
        with_manager(|manager| manager.update_user_page_access(root, page, access))
            .map_err(AddressSpaceError::Memory)?
            .map_err(AddressSpaceError::Mapping)?;
        entry.1 = access;
        Ok(())
    }

    /// Check an entire user buffer before touching it. `length == 0` is
    /// intentionally accepted without inspecting `address`, as no memory is
    /// accessed for an empty operation.
    pub fn validate_user_range(
        &self,
        address: u64,
        length: usize,
        writable: bool,
    ) -> Result<(), UserMemoryError> {
        if length == 0 {
            return Ok(());
        }

        let start = VirtAddr::try_new(address)
            .map_err(|_| UserMemoryError::InvalidAddress)?
            .as_u64();
        let length = u64::try_from(length).map_err(|_| UserMemoryError::InvalidAddress)?;
        let end = start
            .checked_add(length)
            .ok_or(UserMemoryError::InvalidAddress)?;
        if start < USER_SPACE_START || end > USER_SPACE_END || end <= start {
            return Err(UserMemoryError::InvalidAddress);
        }

        // Do not accept a buffer merely because its first byte is mapped.
        // Syscall buffers can cross pages, each of which must have the needed
        // access permissions in this process's page map.
        let mut page_address = start & !PAGE_MASK;
        while page_address < end {
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(page_address));
            let access = self
                .user_page_access(page)
                .ok_or(UserMemoryError::Unmapped)?;
            if writable && access != UserPageAccess::ReadWrite {
                return Err(UserMemoryError::NotWritable);
            }
            page_address = page_address
                .checked_add(PAGE_SIZE)
                .ok_or(UserMemoryError::InvalidAddress)?;
        }

        // Copying via a user virtual address is only safe for the currently
        // active address space. This also prevents a caller from validating
        // one process's metadata and accidentally reading another process's
        // mappings at the same virtual address.
        if self.root != Some(Cr3::read().0) {
            return Err(UserMemoryError::InactiveAddressSpace);
        }

        Ok(())
    }

    /// Copy from a validated, readable buffer in this active process.
    pub fn copy_from_user(&self, address: u64, output: &mut [u8]) -> Result<(), UserMemoryError> {
        self.validate_user_range(address, output.len(), false)?;
        if output.is_empty() {
            return Ok(());
        }
        // SAFETY: the whole range was checked against this active address
        // space's mapped user pages above, and the kernel output slice is
        // valid and does not overlap user virtual memory.
        unsafe {
            core::ptr::copy_nonoverlapping(
                VirtAddr::new(address).as_ptr::<u8>(),
                output.as_mut_ptr(),
                output.len(),
            );
        }
        Ok(())
    }

    /// Copy into a validated, writable buffer in this active process.
    pub fn copy_to_user(&self, address: u64, input: &[u8]) -> Result<(), UserMemoryError> {
        self.validate_user_range(address, input.len(), true)?;
        if input.is_empty() {
            return Ok(());
        }
        // SAFETY: the whole destination range was checked against this active
        // address space and every covered page is marked read/write.
        unsafe {
            core::ptr::copy_nonoverlapping(
                input.as_ptr(),
                VirtAddr::new(address).as_mut_ptr::<u8>(),
                input.len(),
            );
        }
        Ok(())
    }

    /// # Safety
    ///
    /// The caller must ensure interrupts are disabled while switching address
    /// spaces and that all kernel mappings used by the caller are shared.
    pub unsafe fn activate(&self) -> Result<(), AddressSpaceError> {
        let root = self.root.ok_or(AddressSpaceError::Released)?;
        if Cr3::read().0 != root {
            unsafe { Cr3::write(root, x86_64::registers::control::Cr3Flags::empty()) };
        }
        Ok(())
    }

    pub fn destroy(&mut self) -> Result<(), AddressSpaceError> {
        let root = self.root.ok_or(AddressSpaceError::Released)?;
        if Cr3::read().0 == root {
            return Err(AddressSpaceError::ActiveAddressSpace);
        }
        while let Some((page, _)) = self.user_pages.last().copied() {
            with_manager(|manager| manager.unmap_page(root, page))
                .map_err(AddressSpaceError::Memory)?
                .map_err(AddressSpaceError::Unmapping)?;
            self.user_pages.pop();
        }

        with_manager(|manager| unsafe { manager.deallocate_frame(root) })
            .map_err(AddressSpaceError::Memory)?
            .map_err(AddressSpaceError::Memory)?;
        self.root = None;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct PhysicalRange {
    start: u64,
    end: u64,
}

impl PhysicalRange {
    const EMPTY: Self = Self { start: 0, end: 0 };

    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    fn contains(self, address: u64) -> bool {
        self.start <= address && address < self.end
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EfiMemoryDescriptor {
    memory_type: u32,
    _padding: u32,
    physical_start: u64,
    _virtual_start: u64,
    number_of_pages: u64,
    _attributes: u64,
}

fn physical_address_limit() -> Result<u64, MemoryError> {
    x86::cpuid::CpuId::new()
        .get_processor_capacity_feature_info()
        .map(|info| info.physical_address_bits())
        .filter(|bits| (32..=52).contains(bits))
        .and_then(|bits| 1u64.checked_shl(u32::from(bits)))
        .ok_or(MemoryError::InvalidPhysicalAddressWidth)
}

fn read_descriptor(
    memory_map: &[u8],
    descriptor_size: usize,
    index: usize,
) -> Option<EfiMemoryDescriptor> {
    let offset = index.checked_mul(descriptor_size)?;
    let end = offset.checked_add(size_of::<EfiMemoryDescriptor>())?;
    let descriptor_bytes = memory_map.get(offset..end)?;
    // SAFETY: the slice bounds-check above guarantees the complete descriptor
    // is readable; UEFI descriptor records need not be naturally aligned.
    Some(unsafe {
        descriptor_bytes
            .as_ptr()
            .cast::<EfiMemoryDescriptor>()
            .read_unaligned()
    })
}

fn validate_memory_map(
    memory_map: &[u8],
    descriptor_size: usize,
    physical_limit: u64,
) -> Result<usize, MemoryError> {
    if descriptor_size < EFI_DESCRIPTOR_MIN_SIZE
        || memory_map.is_empty()
        || memory_map.len() % descriptor_size != 0
        || physical_limit <= PAGE_SIZE
    {
        return Err(MemoryError::InvalidMemoryMap);
    }

    let descriptor_count = memory_map.len() / descriptor_size;
    for index in 0..descriptor_count {
        let descriptor = read_descriptor(memory_map, descriptor_size, index)
            .ok_or(MemoryError::InvalidMemoryMap)?;
        if descriptor.memory_type != EFI_CONVENTIONAL_MEMORY {
            continue;
        }
        let region_size = descriptor
            .number_of_pages
            .checked_mul(PAGE_SIZE)
            .ok_or(MemoryError::InvalidMemoryMap)?;
        let region_end = descriptor
            .physical_start
            .checked_add(region_size)
            .ok_or(MemoryError::InvalidMemoryMap)?;

        if descriptor.number_of_pages == 0
            || descriptor.physical_start & PAGE_MASK != 0
            || descriptor.physical_start >= physical_limit
            || region_end > physical_limit
        {
            return Err(MemoryError::InvalidMemoryMap);
        }

        let current = PhysicalRange {
            start: descriptor.physical_start,
            end: region_end,
        };
        // Firmware-owned ranges can precede or follow the usable range.
        for other_index in 0..descriptor_count {
            if other_index == index {
                continue;
            }
            let other = read_descriptor(memory_map, descriptor_size, other_index)
                .ok_or(MemoryError::InvalidMemoryMap)?;
            if other.number_of_pages == 0 || other.physical_start >= current.end {
                continue;
            }
            // Firmware ranges may extend beyond addressable RAM. Usable
            // ranges still undergo checked arithmetic in the outer loop.
            let other_end = other
                .physical_start
                .saturating_add(other.number_of_pages.saturating_mul(PAGE_SIZE));
            if current.overlaps(PhysicalRange {
                start: other.physical_start,
                end: other_end,
            }) {
                return Err(MemoryError::InvalidMemoryMap);
            }
        }
    }

    Ok(descriptor_count)
}

fn page_covering_range(
    address: u64,
    size: u64,
    physical_limit: u64,
) -> Result<PhysicalRange, MemoryError> {
    if size == 0 {
        return Ok(PhysicalRange::EMPTY);
    }
    let end = address
        .checked_add(size)
        .ok_or(MemoryError::InvalidBootInfo)?;
    let aligned_start = address & !PAGE_MASK;
    let aligned_end = end
        .checked_add(PAGE_MASK)
        .ok_or(MemoryError::InvalidBootInfo)?
        & !PAGE_MASK;
    if aligned_end > physical_limit || aligned_start >= aligned_end {
        return Err(MemoryError::InvalidBootInfo);
    }
    Ok(PhysicalRange {
        start: aligned_start,
        end: aligned_end,
    })
}

fn reserved_ranges(
    boot_info: &BootInfo,
    boot_info_address: u64,
    physical_limit: u64,
) -> Result<[PhysicalRange; 6], MemoryError> {
    let map_address = boot_info.memory_map as usize as u64;
    let system_table_address = boot_info.system_table as usize as u64;

    Ok([
        page_covering_range(
            boot_info.kernel_base,
            boot_info.kernel_reserved_size,
            physical_limit,
        )?,
        page_covering_range(
            boot_info_address,
            size_of::<BootInfo>() as u64,
            physical_limit,
        )?,
        page_covering_range(
            map_address,
            u64::try_from(boot_info.memory_map_size).map_err(|_| MemoryError::InvalidBootInfo)?,
            physical_limit,
        )?,
        page_covering_range(boot_info.page_table_root, PAGE_SIZE, physical_limit)?,
        page_covering_range(system_table_address, PAGE_SIZE, physical_limit)?,
        page_covering_range(
            boot_info.framebuffer_base,
            boot_info.framebuffer_size,
            physical_limit,
        )?,
    ])
}

// Preserve LIFO reuse in both directions, including reverse-order teardown
// of mappings. The physical allocator must work before the heap is available.
#[derive(Clone, Copy, Default)]
struct ReclaimedRun {
    top: u64,
    count: u32,
    descending: bool,
}

impl ReclaimedRun {
    fn extend(&mut self, address: u64) -> bool {
        let descending = address < self.top;
        if self.top.abs_diff(address) != PAGE_SIZE
            || self.count == u32::MAX
            || (self.count > 1 && descending != self.descending)
        {
            return false;
        }
        self.top = address;
        self.count += 1;
        self.descending = descending;
        true
    }

    fn pop(&mut self) -> u64 {
        let address = self.top;
        self.count -= 1;
        if self.count != 0 {
            if self.descending {
                self.top += PAGE_SIZE;
            } else {
                self.top -= PAGE_SIZE;
            }
        }
        address
    }
}

pub struct BootInfoFrameAllocator<'a> {
    memory_map: &'a [u8],
    descriptor_size: usize,
    descriptor_count: usize,
    descriptor_index: usize,
    page_index: u64,
    physical_limit: u64,
    reserved_ranges: [PhysicalRange; 6],
    runs: [ReclaimedRun; RECLAIMED_RUN_CAPACITY],
    run_count: usize,
    reclaimed_count: usize,
}

impl<'a> BootInfoFrameAllocator<'a> {
    unsafe fn new(
        boot_info: &'a BootInfo,
        boot_info_address: u64,
        physical_limit: u64,
    ) -> Result<Self, MemoryError> {
        let descriptor_size = boot_info.descriptor_size;
        let memory_map_size = boot_info.memory_map_size;

        if boot_info.memory_map.is_null() || memory_map_size == 0 {
            return Err(MemoryError::MissingMemoryMap);
        }
        if descriptor_size < EFI_DESCRIPTOR_MIN_SIZE
            || memory_map_size > isize::MAX as usize
            || memory_map_size % descriptor_size != 0
        {
            return Err(MemoryError::InvalidMemoryMap);
        }

        // UEFI keeps the loader-data memory map alive after ExitBootServices.
        // Its validity and mapping are part of this function's unsafe contract.
        let memory_map = unsafe {
            core::slice::from_raw_parts(boot_info.memory_map.cast::<u8>(), memory_map_size)
        };
        let descriptor_count = validate_memory_map(memory_map, descriptor_size, physical_limit)?;
        let reserved_ranges = reserved_ranges(boot_info, boot_info_address, physical_limit)?;

        for index in 0..descriptor_count {
            let descriptor = read_descriptor(memory_map, descriptor_size, index)
                .ok_or(MemoryError::InvalidMemoryMap)?;
            if descriptor.memory_type == EFI_CONVENTIONAL_MEMORY {
                let region_size = descriptor.number_of_pages * PAGE_SIZE;
                let range = PhysicalRange {
                    start: descriptor.physical_start,
                    end: descriptor.physical_start + region_size,
                };
                if reserved_ranges
                    .iter()
                    .any(|reserved| range.overlaps(*reserved))
                {
                    return Err(MemoryError::InvalidMemoryMap);
                }
            }
        }

        Ok(Self {
            memory_map,
            descriptor_size,
            descriptor_count,
            descriptor_index: 0,
            page_index: 0,
            physical_limit,
            reserved_ranges,
            runs: [ReclaimedRun::default(); RECLAIMED_RUN_CAPACITY],
            run_count: 0,
            reclaimed_count: 0,
        })
    }

    fn next_usable_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        if self.run_count != 0 {
            let run = &mut self.runs[self.run_count - 1];
            let addr = PhysAddr::new(run.pop());
            if run.count == 0 {
                self.run_count -= 1;
            }
            self.reclaimed_count -= 1;
            return Some(PhysFrame::containing_address(addr));
        }

        while self.descriptor_index < self.descriptor_count {
            let descriptor =
                read_descriptor(self.memory_map, self.descriptor_size, self.descriptor_index)
                    .expect("validated UEFI memory-map descriptor");

            if descriptor.memory_type != EFI_CONVENTIONAL_MEMORY
                || self.page_index >= descriptor.number_of_pages
            {
                self.descriptor_index += 1;
                self.page_index = 0;
                continue;
            }

            let address = descriptor.physical_start + self.page_index * PAGE_SIZE;
            self.page_index += 1;
            if address >= self.physical_limit
                || self
                    .reserved_ranges
                    .iter()
                    .any(|range| range.contains(address))
            {
                continue;
            }
            if let Ok(frame) = PhysFrame::from_start_address(PhysAddr::new(address)) {
                return Some(frame);
            }
        }

        None
    }

    fn reclaim_frame(&mut self, frame: PhysFrame<Size4KiB>) -> bool {
        let address = frame.start_address().as_u64();
        if self.run_count == 0 || !self.runs[self.run_count - 1].extend(address) {
            let Some(run) = self.runs.get_mut(self.run_count) else {
                return false;
            };
            *run = ReclaimedRun {
                top: address,
                count: 1,
                descending: false,
            };
            self.run_count += 1;
        }
        self.reclaimed_count += 1;
        true
    }

    /// Counts cached frames plus conventional frames not yet visited by the
    /// allocator cursor. Reserved ranges are subtracted for manually-built test
    /// allocators too, even though production construction rejects such overlap.
    fn available_frame_count(&self) -> usize {
        let mut total = self.reclaimed_count;
        let mut reserved_ranges = self.reserved_ranges;
        reserved_ranges.sort_unstable_by_key(|reserved| reserved.start);

        for index in self.descriptor_index..self.descriptor_count {
            let descriptor = read_descriptor(self.memory_map, self.descriptor_size, index)
                .expect("validated UEFI memory-map descriptor");
            if descriptor.memory_type != EFI_CONVENTIONAL_MEMORY {
                continue;
            }

            let first_page = if index == self.descriptor_index {
                self.page_index
            } else {
                0
            };
            if first_page >= descriptor.number_of_pages {
                continue;
            }

            let start = descriptor.physical_start + first_page * PAGE_SIZE;
            let end = descriptor.physical_start + descriptor.number_of_pages * PAGE_SIZE;
            let range = PhysicalRange { start, end };
            let mut pages = descriptor.number_of_pages - first_page;

            // Count the union of reserved overlap, not each range independently;
            // two reserved boot objects can occupy the same physical page.
            let mut reserved_cursor = range.start;
            for reserved in reserved_ranges {
                let overlap_start = range.start.max(reserved.start);
                let overlap_end = range.end.min(reserved.end);
                if overlap_start < overlap_end {
                    let unique_start = overlap_start.max(reserved_cursor);
                    if unique_start < overlap_end {
                        pages = pages.saturating_sub((overlap_end - unique_start) / PAGE_SIZE);
                    }
                    reserved_cursor = reserved_cursor.max(overlap_end);
                }
            }

            total = total.saturating_add(usize::try_from(pages).unwrap_or(usize::MAX));
        }

        total
    }

    fn is_allocatable_frame(&self, frame: PhysFrame<Size4KiB>) -> bool {
        let address = frame.start_address().as_u64();
        if address >= self.physical_limit
            || self
                .reserved_ranges
                .iter()
                .any(|range| range.contains(address))
        {
            return false;
        }

        (0..self.descriptor_count).any(|index| {
            let descriptor = read_descriptor(self.memory_map, self.descriptor_size, index)
                .expect("validated UEFI memory-map descriptor");
            descriptor.memory_type == EFI_CONVENTIONAL_MEMORY
                && descriptor.physical_start <= address
                && address < descriptor.physical_start + descriptor.number_of_pages * PAGE_SIZE
        })
    }
}

// SAFETY: construction validates all descriptors, excludes loader-owned
// ranges, and the cursor visits each conventional frame at most once.
unsafe impl FrameAllocator<Size4KiB> for BootInfoFrameAllocator<'_> {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.next_usable_frame()
    }
}

impl FrameDeallocator<Size4KiB> for BootInfoFrameAllocator<'_> {
    unsafe fn deallocate_frame(&mut self, frame: PhysFrame<Size4KiB>) {
        assert!(
            self.reclaim_frame(frame),
            "internal page-table frame reclaim capacity exceeded"
        );
    }
}

pub struct MemoryManager<'a> {
    mapper: OffsetPageTable<'static>,
    frame_allocator: BootInfoFrameAllocator<'a>,
    physical_limit: u64,
    kernel_root: PhysFrame<Size4KiB>,
}

static MEMORY_MANAGER: Once<Result<Mutex<MemoryManager<'static>>, MemoryError>> = Once::new();

impl MemoryManager<'_> {
    fn physical_to_virtual(&self, frame: PhysFrame<Size4KiB>) -> Option<VirtAddr> {
        self.mapper
            .phys_offset()
            .as_u64()
            .checked_add(frame.start_address().as_u64())
            .and_then(|address| VirtAddr::try_new(address).ok())
    }

    pub fn translate_addr(&self, address: VirtAddr) -> Option<PhysAddr> {
        self.mapper.translate_addr(address)
    }

    /// Ownership at ExitBootServices, independent of subsequent allocations.
    /// None means the physical address was absent from the UEFI map.
    pub(crate) fn boot_memory_is_conventional(&self, address: u64) -> Option<bool> {
        let map = &self.frame_allocator;
        (0..map.descriptor_count).find_map(|index| {
            let d = read_descriptor(map.memory_map, map.descriptor_size, index)?;
            let offset = address.checked_sub(d.physical_start)?;
            (offset / PAGE_SIZE < d.number_of_pages)
                .then_some(d.memory_type == EFI_CONVENTIONAL_MEMORY)
        })
    }

    pub fn physical_memory_offset(&self) -> VirtAddr {
        self.mapper.phys_offset()
    }

    fn framebuffer_page_entry(
        &mut self,
        virtual_address: u64,
        physical_address: u64,
    ) -> Option<*mut PageTableEntry> {
        let address = VirtAddr::try_new(virtual_address).ok()?;
        let page = Page::<Size4KiB>::containing_address(address);
        let physical_offset = self.mapper.phys_offset().as_u64();
        let level_4 = self.mapper.level_4_table_mut() as *mut PageTable;
        unsafe {
            let level_4 = &mut *level_4;
            let level_4_entry = &mut level_4[page.p4_index()];
            if !level_4_entry.flags().contains(PageTableFlags::PRESENT) {
                return None;
            }
            let level_3_address = physical_offset.checked_add(level_4_entry.addr().as_u64())?;
            let level_3 = VirtAddr::try_new(level_3_address)
                .ok()?
                .as_mut_ptr::<PageTable>();
            let level_3 = &mut *level_3;
            let level_3_entry = &mut level_3[page.p3_index()];
            if !level_3_entry.flags().contains(PageTableFlags::PRESENT)
                || level_3_entry.flags().contains(PageTableFlags::HUGE_PAGE)
            {
                return None;
            }
            let level_2_address = physical_offset.checked_add(level_3_entry.addr().as_u64())?;
            let level_2 = VirtAddr::try_new(level_2_address)
                .ok()?
                .as_mut_ptr::<PageTable>();
            let level_2 = &mut *level_2;
            let level_2_entry = &mut level_2[page.p2_index()];
            if !level_2_entry.flags().contains(PageTableFlags::PRESENT)
                || level_2_entry.flags().contains(PageTableFlags::HUGE_PAGE)
            {
                return None;
            }
            let level_1_address = physical_offset.checked_add(level_2_entry.addr().as_u64())?;
            let level_1 = VirtAddr::try_new(level_1_address)
                .ok()?
                .as_mut_ptr::<PageTable>();
            let level_1 = &mut *level_1;
            let page_entry = &mut level_1[page.p1_index()];
            (page_entry.flags().contains(PageTableFlags::PRESENT)
                && page_entry.addr().as_u64() == physical_address)
                .then_some(page_entry as *mut PageTableEntry)
        }
    }

    fn map_framebuffer_write_combining(
        &mut self,
        physical_address: u64,
        size: usize,
    ) -> Result<bool, MemoryError> {
        if size == 0 {
            return Ok(false);
        }
        let end = physical_address
            .checked_add(u64::try_from(size).map_err(|_| MemoryError::InvalidBootInfo)?)
            .ok_or(MemoryError::InvalidBootInfo)?;
        let start_page = physical_address & !PAGE_MASK;
        let end_page = end
            .checked_add(PAGE_MASK)
            .ok_or(MemoryError::InvalidBootInfo)?
            & !PAGE_MASK;
        if end_page > self.physical_limit {
            return Ok(false);
        }

        let mut page_address = start_page;
        while page_address < end_page {
            if self
                .framebuffer_page_entry(page_address, page_address)
                .is_none()
            {
                return Ok(false);
            }
            if let Some(alias) = self.framebuffer_alias(page_address)
                && self.framebuffer_page_entry(alias, page_address).is_none()
            {
                return Ok(false);
            }
            page_address += PAGE_SIZE;
        }

        // The BSP installs the slot before publishing WC_ACTIVE to APs.
        if !install_framebuffer_pat() {
            return Ok(false);
        }

        // Bit 7 is the PAT selector on a 4 KiB leaf (the crate names it HUGE_PAGE).
        let pat_mask = PageTableFlags::from_bits_retain(1 << 7);
        let wc_flags = PageTableFlags::WRITE_THROUGH | PageTableFlags::NO_CACHE | pat_mask;
        let cache_mask = wc_flags;
        unsafe { core::arch::asm!("wbinvd", options(nostack, preserves_flags)) };
        page_address = start_page;
        while page_address < end_page {
            let alias = self.framebuffer_alias(page_address);
            for va in [Some(page_address), alias].into_iter().flatten() {
                let entry = self
                    .framebuffer_page_entry(va, page_address)
                    .ok_or(MemoryError::MmioMappingFailed)?;
                unsafe {
                    let flags = (*entry).flags();
                    (*entry).set_flags((flags & !cache_mask) | wc_flags);
                    x86_64::instructions::tlb::flush(VirtAddr::new(va));
                }
            }
            page_address += PAGE_SIZE;
        }

        unsafe {
            core::arch::asm!("wbinvd", options(nostack, preserves_flags));
        }
        x86_64::instructions::tlb::flush_all();
        FRAMEBUFFER_WC_ACTIVE.store(true, core::sync::atomic::Ordering::Release);
        Ok(true)
    }

    fn framebuffer_alias(&self, physical: u64) -> Option<u64> {
        let alias = self.mapper.phys_offset().as_u64().checked_add(physical)?;
        let va = VirtAddr::try_new(alias).ok()?;
        (alias != physical && self.mapper.translate_addr(va)?.as_u64() == physical)
            .then_some(alias)
    }

    fn map_mmio_page(&mut self, physical: u64) -> Result<VirtAddr, MemoryError> {
        let physical =
            PhysAddr::try_new(physical).map_err(|_| MemoryError::PhysicalAddressOutOfRange)?;
        let virtual_address = self
            .mapper
            .phys_offset()
            .as_u64()
            .checked_add(physical.as_u64())
            .and_then(|address| VirtAddr::try_new(address).ok())
            .ok_or(MemoryError::InvalidPhysicalMemoryOffset)?;
        let page = Page::<Size4KiB>::containing_address(virtual_address);
        if self.mapper.translate_addr(page.start_address()) == Some(physical) {
            return Ok(virtual_address);
        }
        let frame = PhysFrame::containing_address(physical);
        unsafe {
            self.mapper
                .map_to(
                    page,
                    frame,
                    PageTableFlags::PRESENT
                        | PageTableFlags::WRITABLE
                        | PageTableFlags::NO_CACHE
                        | PageTableFlags::NO_EXECUTE,
                    &mut self.frame_allocator,
                )
                .map_err(|_| MemoryError::MmioMappingFailed)?
                .flush();
        }
        Ok(virtual_address)
    }

    fn map_physical_page_at(
        &mut self,
        virtual_address: VirtAddr,
        physical: u64,
    ) -> Result<(), MemoryError> {
        let physical =
            PhysAddr::try_new(physical).map_err(|_| MemoryError::PhysicalAddressOutOfRange)?;
        let page = Page::<Size4KiB>::containing_address(virtual_address);
        if self.mapper.translate_addr(page.start_address()) == Some(physical) {
            let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;
            if let Ok(flush) = unsafe { self.mapper.update_flags(page, flags) } {
                flush.flush();
            } else {
                let large_page = Page::<Size2MiB>::containing_address(virtual_address);
                unsafe {
                    self.mapper
                        .update_flags(large_page, flags)
                        .map_err(|_| MemoryError::MmioMappingFailed)?
                        .flush();
                }
            }
            return Ok(());
        }
        let frame = PhysFrame::containing_address(physical);
        unsafe {
            self.mapper
                .map_to(
                    page,
                    frame,
                    PageTableFlags::PRESENT | PageTableFlags::WRITABLE,
                    &mut self.frame_allocator,
                )
                .map_err(|_| MemoryError::MmioMappingFailed)?
                .flush();
        }
        Ok(())
    }

    pub fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.frame_allocator.allocate_frame()
    }

    /// Number of physical frames currently available from the reclaim cache and
    /// the unvisited portion of conventional memory. Call under the manager lock.
    pub fn available_frame_count(&self) -> usize {
        self.frame_allocator.available_frame_count()
    }

    pub(crate) fn ram_bytes(&self) -> (u64, u64) {
        let map = &self.frame_allocator;
        let pages: u64 = (0..map.descriptor_count)
            .filter_map(|i| read_descriptor(map.memory_map, map.descriptor_size, i))
            .filter(|d| d.memory_type == EFI_CONVENTIONAL_MEMORY)
            .map(|d| d.number_of_pages)
            .sum();
        (pages * PAGE_SIZE, self.available_frame_count() as u64 * PAGE_SIZE)
    }

    /// Returns a frame previously allocated by this manager to its allocator.
    ///
    /// # Safety
    ///
    /// The frame must be owned by the caller, no longer mapped or otherwise in
    /// use, and must not already have been returned. Violating this contract
    /// can cause the same physical frame to be handed out more than once.
    pub unsafe fn deallocate_frame(
        &mut self,
        frame: PhysFrame<Size4KiB>,
    ) -> Result<(), MemoryError> {
        if !self.frame_allocator.is_allocatable_frame(frame) {
            return Err(MemoryError::InvalidMemoryMap);
        }
        if !self.frame_allocator.reclaim_frame(frame) {
            return Err(MemoryError::FrameReclaimCapacityExceeded);
        }
        Ok(())
    }

    pub fn first_unused_low_half_page(&self) -> Option<Page<Size4KiB>> {
        self.mapper
            .level_4_table()
            .iter()
            .enumerate()
            // Only indices 1..256 are canonical lower-half PML4 slots. Index 0
            // is deliberately skipped to keep the null/low-address region out
            // of allocator-owned virtual memory.
            .take(256)
            .skip(1)
            .filter(|(index, _)| {
                *index != USER_PML4_INDEX && *index != KERNEL_STACK_PML4_INDEX
            })
            .find(|(_, entry)| entry.is_unused())
            .map(|(index, _)| Page::containing_address(VirtAddr::new((index as u64) << 39)))
    }

    fn ensure_kernel_stack_pml4_entry(&mut self) -> Result<(), MemoryError> {
        let kernel_table = self.mapper.level_4_table_mut();
        if !kernel_table[KERNEL_STACK_PML4_INDEX].is_unused() {
            return Ok(());
        }
        let pdpt_frame = self
            .frame_allocator
            .allocate_frame()
            .ok_or(MemoryError::FrameAllocationFailed)?;
        let Some(pdpt_virtual) = self.physical_to_virtual(pdpt_frame) else {
            assert!(self.frame_allocator.reclaim_frame(pdpt_frame));
            return Err(MemoryError::InvalidPhysicalMemoryOffset);
        };
        unsafe {
            pdpt_virtual.as_mut_ptr::<PageTable>().write(PageTable::new());
        }
        let kernel_table = self.mapper.level_4_table_mut();
        kernel_table[KERNEL_STACK_PML4_INDEX].set_addr(
            pdpt_frame.start_address(),
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE,
        );
        Ok(())
    }

    fn create_address_space(&mut self) -> Result<AddressSpace, MemoryError> {
        self.ensure_kernel_stack_pml4_entry()?;
        let kernel_table = self.mapper.level_4_table();
        if !kernel_table[USER_PML4_INDEX].is_unused() {
            return Err(MemoryError::NoUserAddressSpaceSlot);
        }
        let root = self
            .frame_allocator
            .allocate_frame()
            .ok_or(MemoryError::FrameAllocationFailed)?;
        let Some(root_virtual) = self.physical_to_virtual(root) else {
            assert!(self.frame_allocator.reclaim_frame(root));
            return Err(MemoryError::InvalidPhysicalMemoryOffset);
        };
        let root_table = root_virtual.as_mut_ptr::<PageTable>();
        unsafe { root_table.write(PageTable::new()) };
        for index in 0..512 {
            if index == USER_PML4_INDEX {
                continue;
            }
            let entry = &kernel_table[index];
            if !entry.is_unused() {
                unsafe {
                    (&mut *root_table)[index].set_addr(
                        entry.addr(),
                        entry.flags() & !PageTableFlags::USER_ACCESSIBLE,
                    );
                }
            }
        }
        Ok(AddressSpace {
            root: Some(root),
            user_pages: Vec::new(),
        })
    }

    fn root_mapper(
        &self,
        root: PhysFrame<Size4KiB>,
    ) -> Result<OffsetPageTable<'static>, MemoryError> {
        let root_virtual = self
            .physical_to_virtual(root)
            .ok_or(MemoryError::InvalidPhysicalMemoryOffset)?;
        let table = unsafe { &mut *root_virtual.as_mut_ptr::<PageTable>() };
        Ok(unsafe { OffsetPageTable::new(table, self.mapper.phys_offset()) })
    }

    fn user_page_flags(access: UserPageAccess) -> PageTableFlags {
        match access {
            UserPageAccess::ReadOnly => {
                PageTableFlags::PRESENT
                    | PageTableFlags::USER_ACCESSIBLE
                    | PageTableFlags::NO_EXECUTE
            }
            UserPageAccess::ReadWrite => {
                PageTableFlags::PRESENT
                    | PageTableFlags::WRITABLE
                    | PageTableFlags::USER_ACCESSIBLE
                    | PageTableFlags::NO_EXECUTE
            }
            UserPageAccess::ReadExecute => {
                PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE
            }
        }
    }

    fn update_user_page_access(
        &mut self,
        root: PhysFrame<Size4KiB>,
        page: Page<Size4KiB>,
        access: UserPageAccess,
    ) -> Result<(), MappingError> {
        let mut mapper = self
            .root_mapper(root)
            .map_err(|_| MappingError::InvalidPageTableRoot)?;
        let flags = Self::user_page_flags(access);
        let flush = unsafe { mapper.update_flags(page, flags) }.map_err(MappingError::FlagUpdate)?;
        flush.flush();
        Ok(())
    }

    fn map_user_page(
        &mut self,
        root: PhysFrame<Size4KiB>,
        page: Page<Size4KiB>,
        access: UserPageAccess,
    ) -> Result<PhysFrame<Size4KiB>, MappingError> {
        let frame = self
            .frame_allocator
            .allocate_frame()
            .ok_or(MappingError::Mapper(MapToError::FrameAllocationFailed))?;
        let Some(frame_virtual) = self.physical_to_virtual(frame) else {
            assert!(self.frame_allocator.reclaim_frame(frame));
            return Err(MappingError::PhysicalAddressOutOfRange);
        };
        unsafe {
            frame_virtual
                .as_mut_ptr::<u8>()
                .write_bytes(0, PAGE_SIZE as usize)
        };
        let flags = Self::user_page_flags(access);
        let mut mapper = match self.root_mapper(root) {
            Ok(mapper) => mapper,
            Err(_) => {
                assert!(self.frame_allocator.reclaim_frame(frame));
                return Err(MappingError::InvalidPageTableRoot);
            }
        };
        match unsafe { mapper.map_to(page, frame, flags, &mut self.frame_allocator) } {
            Ok(flush) => {
                flush.flush();
                Ok(frame)
            }
            Err(error) => {
                unsafe {
                    mapper.clean_up_addr_range(
                        PageRangeInclusive {
                            start: page,
                            end: page,
                        },
                        &mut self.frame_allocator,
                    );
                }
                assert!(self.frame_allocator.reclaim_frame(frame));
                Err(MappingError::Mapper(error))
            }
        }
    }

    fn unmap_page(
        &mut self,
        root: PhysFrame<Size4KiB>,
        page: Page<Size4KiB>,
    ) -> Result<(), UnmappingError> {
        if self.frame_allocator.run_count
            > RECLAIMED_RUN_CAPACITY - MAX_FRAMES_RECLAIMED_PER_UNMAP
        {
            return Err(UnmappingError::ReclaimCapacityExceeded);
        }
        let mut mapper = self
            .root_mapper(root)
            .map_err(|_| UnmappingError::PageNotMapped)?;
        let mapped_address = mapper
            .translate_addr(page.start_address())
            .ok_or(UnmappingError::PageNotMapped)?;
        let frame = PhysFrame::containing_address(mapped_address);
        if !self.frame_allocator.is_allocatable_frame(frame) {
            return Err(UnmappingError::FrameNotAllocatorOwned);
        }
        let (unmapped_frame, flush) = mapper.unmap(page).map_err(UnmappingError::Mapper)?;
        assert_eq!(unmapped_frame, frame, "mapping changed during unmap");
        flush.flush();
        assert!(self.frame_allocator.reclaim_frame(frame));
        unsafe {
            mapper.clean_up_addr_range(
                PageRangeInclusive {
                    start: page,
                    end: page,
                },
                &mut self.frame_allocator,
            );
        }
        Ok(())
    }

    /// Maps a caller-owned frame and invalidates this CPU's translation.
    ///
    /// On failure, newly created empty page tables are pruned and their frames
    /// returned to the allocator. The supplied frame remains caller-owned.
    ///
    /// # Safety
    ///
    /// The page must be unused, the frame must be exclusively owned or
    /// intentionally shared without creating Rust aliases, and the mapping
    /// flags must be valid for all existing aliases. This kernel currently
    /// runs on one CPU. SMP requires TLB shootdowns on every CPU that can use
    /// the address space before the mapping is used or reclaimed.
    pub unsafe fn map_to(
        &mut self,
        page: Page<Size4KiB>,
        frame: PhysFrame<Size4KiB>,
        flags: PageTableFlags,
    ) -> Result<(), MappingError> {
        let frame_start = frame.start_address().as_u64();
        if frame_start >= self.physical_limit || frame_start + PAGE_SIZE > self.physical_limit {
            return Err(MappingError::PhysicalAddressOutOfRange);
        }
        match unsafe {
            self.mapper
                .map_to(page, frame, flags, &mut self.frame_allocator)
        } {
            Ok(flush) => {
                flush.flush();
                Ok(())
            }
            Err(error) => {
                unsafe {
                    self.mapper.clean_up_addr_range(
                        PageRangeInclusive {
                            start: page,
                            end: page,
                        },
                        &mut self.frame_allocator,
                    );
                }
                x86_64::instructions::tlb::flush(page.start_address());
                Err(MappingError::Mapper(error))
            }
        }
    }

    /// Allocates a frame and maps it, returning the frame to the allocator if
    /// mapping fails.
    ///
    /// # Safety
    ///
    /// The virtual page must be unused and the flags must not create
    /// conflicting aliases. The same single-CPU and future TLB shootdown
    /// requirements as [`Self::map_to`] apply.
    pub unsafe fn allocate_and_map(
        &mut self,
        page: Page<Size4KiB>,
        flags: PageTableFlags,
    ) -> Result<PhysFrame<Size4KiB>, MappingError> {
        let frame = self
            .frame_allocator
            .allocate_frame()
            .ok_or(MappingError::Mapper(MapToError::FrameAllocationFailed))?;
        match unsafe { self.map_to(page, frame, flags) } {
            Ok(()) => Ok(frame),
            Err(error) => {
                assert!(
                    self.frame_allocator.reclaim_frame(frame),
                    "internal allocated-frame reclaim capacity exceeded"
                );
                Err(error)
            }
        }
    }

    /// Unmaps a frame allocated by this manager and returns it to the allocator.
    ///
    /// # Safety
    ///
    /// The mapping must refer to a frame allocated by this manager, with no
    /// other mappings or users. Keep use of this operation to the single CPU.
    pub unsafe fn unmap_and_deallocate(
        &mut self,
        page: Page<Size4KiB>,
    ) -> Result<(), UnmappingError> {
        // Unmapping may prune up to three empty page-table pages as well as
        // returning the leaf frame. Reserve capacity before changing any mapping
        // so reclamation cannot panic halfway through the operation.
        if self.frame_allocator.run_count
            > RECLAIMED_RUN_CAPACITY - MAX_FRAMES_RECLAIMED_PER_UNMAP
        {
            return Err(UnmappingError::ReclaimCapacityExceeded);
        }
        let mapped_address = self
            .mapper
            .translate_addr(page.start_address())
            .ok_or(UnmappingError::PageNotMapped)?;
        let frame = PhysFrame::containing_address(mapped_address);
        if !self.frame_allocator.is_allocatable_frame(frame) {
            return Err(UnmappingError::FrameNotAllocatorOwned);
        }

        let (unmapped_frame, flush) = self.mapper.unmap(page).map_err(UnmappingError::Mapper)?;
        assert_eq!(unmapped_frame, frame, "mapping changed during unmap");
        flush.flush();
        assert!(self.frame_allocator.reclaim_frame(frame));

        // Reclaim any page-table pages made empty by removing this mapping. This
        // is especially important when a failed heap growth rolls back all of
        // its leaf mappings: otherwise each failed attempt leaks page tables.
        unsafe {
            self.mapper.clean_up_addr_range(
                PageRangeInclusive {
                    start: page,
                    end: page,
                },
                &mut self.frame_allocator,
            );
        }
        Ok(())
    }
}

/// Configure PAT on the current CPU before it accesses a WC framebuffer mapping.
pub fn configure_framebuffer_pat() -> bool {
    framebuffer_wc_active() && install_framebuffer_pat()
}

pub fn framebuffer_wc_active() -> bool {
    FRAMEBUFFER_WC_ACTIVE.load(core::sync::atomic::Ordering::Acquire)
}

fn install_framebuffer_pat() -> bool {
    let features = core::arch::x86_64::__cpuid(1);
    if features.edx & (1 << 16) == 0 {
        return false;
    }

    let shift = WC_PAT_INDEX * 8;
    let mask = 0xffu64 << shift;
    let pat = unsafe { x86::msr::rdmsr(IA32_PAT) };
    if (pat & mask) >> shift != WC_MEMORY_TYPE {
        let updated = (pat & !mask) | (WC_MEMORY_TYPE << shift);
        unsafe {
            core::arch::asm!("wbinvd", options(nostack, preserves_flags));
            x86::msr::wrmsr(IA32_PAT, updated);
            core::arch::asm!("wbinvd", options(nostack, preserves_flags));
        }
    }
    (unsafe { x86::msr::rdmsr(IA32_PAT) } & mask) >> shift == WC_MEMORY_TYPE
}

/// Returns exclusive access to the active level-4 page table.
///
/// # Safety
///
/// The caller must ensure `physical_memory_offset + CR3` is a canonical,
/// page-aligned virtual address mapped to the active root frame by the current
/// page tables. It must also guarantee the pointed-to table remains live and
/// that no mutable or shared Rust reference aliases it for the returned
/// lifetime. The memory manager calls this exactly once during one-shot
/// initialization while boot-time interrupts are disabled.
unsafe fn active_level_4_table(
    physical_memory_offset: VirtAddr,
) -> Result<&'static mut PageTable, MemoryError> {
    let (level_4_table_frame, _) = Cr3::read();
    let physical_address = level_4_table_frame.start_address();
    let virtual_address = physical_memory_offset
        .as_u64()
        .checked_add(physical_address.as_u64())
        .and_then(|address| VirtAddr::try_new(address).ok())
        .ok_or(MemoryError::InvalidPhysicalMemoryOffset)?;

    if physical_address.as_u64() & PAGE_MASK != 0 || virtual_address.as_u64() & PAGE_MASK != 0 {
        return Err(MemoryError::InvalidPageTableRoot);
    }

    let page_table_pointer = virtual_address.as_mut_ptr::<PageTable>();
    // SAFETY: guaranteed by this function's caller after validating the
    // loader-provided direct-map offset and CR3 root.
    Ok(unsafe { &mut *page_table_pointer })
}

/// Constructs a manager over the loader-installed direct map.
///
/// # Safety
///
/// `boot_info` and its memory map must be valid, correctly aligned/readable,
/// and remain alive for the kernel lifetime. The loader must have transferred
/// ownership of its final UEFI memory map and retained all non-conventional
/// allocations as reserved descriptors. The direct map must map every RAM
/// frame (including the active page-table root) at `physical_memory_offset`.
/// Initialization must happen once, before interrupts or other CPUs can
/// access the mapper.
unsafe fn create<'a>(
    boot_info: &'a BootInfo,
    boot_info_address: u64,
) -> Result<MemoryManager<'a>, MemoryError> {
    if boot_info.version != EFI_MEMORY_MAP_VERSION
        || boot_info.descriptor_version != EFI_MEMORY_DESCRIPTOR_VERSION
        || boot_info.page_table_root & PAGE_MASK != 0
    {
        return Err(MemoryError::InvalidBootInfo);
    }

    let (active_root, _) = Cr3::read();
    if active_root.start_address().as_u64() != boot_info.page_table_root {
        return Err(MemoryError::InvalidPageTableRoot);
    }

    let physical_limit = physical_address_limit()?;
    let root_address = PhysAddr::try_new(boot_info.page_table_root)
        .map_err(|_| MemoryError::InvalidPageTableRoot)?;
    if boot_info.page_table_root >= physical_limit {
        return Err(MemoryError::InvalidPageTableRoot);
    }

    let physical_memory_offset = VirtAddr::try_new(boot_info.physical_memory_offset)
        .map_err(|_| MemoryError::InvalidPhysicalMemoryOffset)?;
    let root_virtual_address = boot_info
        .physical_memory_offset
        .checked_add(root_address.as_u64())
        .and_then(|address| VirtAddr::try_new(address).ok())
        .ok_or(MemoryError::InvalidPhysicalMemoryOffset)?;

    let frame_allocator =
        unsafe { BootInfoFrameAllocator::new(boot_info, boot_info_address, physical_limit)? };
    unsafe {
        x86_64::registers::model_specific::Efer::update(|flags| {
            flags.insert(x86_64::registers::model_specific::EferFlags::NO_EXECUTE_ENABLE);
        });
    }
    let level_4_table = unsafe { active_level_4_table(physical_memory_offset)? };
    let mapper = unsafe { OffsetPageTable::new(level_4_table, physical_memory_offset) };

    if mapper.translate_addr(root_virtual_address) != Some(root_address) {
        return Err(MemoryError::InvalidPhysicalMemoryOffset);
    }

    Ok(MemoryManager {
        mapper,
        frame_allocator,
        physical_limit,
        kernel_root: active_root,
    })
}

/// Initializes the global memory manager exactly once during single-CPU boot.
///
/// Success or failure is permanent: a failed handoff is fatal for this boot,
/// so callers must not expect a retry with modified `BootInfo`.
///
/// # Safety
///
/// `boot_info` must be the live, loader-owned structure passed at kernel entry,
/// and its memory-map allocation must remain readable for the manager's
/// lifetime. Call only before enabling interrupts or starting other CPUs.
pub unsafe fn initialize(boot_info: &'static BootInfo) -> Result<(), MemoryError> {
    let boot_info_address = boot_info as *const BootInfo as u64;
    let result = MEMORY_MANAGER
        .call_once(|| unsafe { create(boot_info, boot_info_address) }.map(Mutex::new));
    result.as_ref().map(|_| ()).map_err(|error| *error)
}

/// Runs with local interrupts disabled while holding the manager lock.
///
/// SMP still requires TLB shootdowns before paging changes are safe.
pub fn with_manager<R>(
    operation: impl FnOnce(&mut MemoryManager<'static>) -> R,
) -> Result<R, MemoryError> {
    let initialized = MEMORY_MANAGER.get().ok_or(MemoryError::NotInitialized)?;
    let manager = initialized.as_ref().map_err(|error| *error)?;
    Ok(x86_64::instructions::interrupts::without_interrupts(|| {
        let mut manager = manager.lock();
        operation(&mut manager)
    }))
}

pub fn map_mmio_page(physical: u64) -> Result<VirtAddr, MemoryError> {
    with_manager(|manager| manager.map_mmio_page(physical))?
}

pub fn map_framebuffer_write_combining(
    physical_address: u64,
    size: usize,
) -> Result<bool, MemoryError> {
    with_manager(|manager| manager.map_framebuffer_write_combining(physical_address, size))?
}

pub fn map_physical_page_at(virtual_address: u64, physical: u64) -> Result<(), MemoryError> {
    let virtual_address = VirtAddr::new(virtual_address);
    with_manager(|manager| manager.map_physical_page_at(virtual_address, physical))?
}

pub fn create_address_space() -> Result<AddressSpace, AddressSpaceError> {
    with_manager(MemoryManager::create_address_space)
        .map_err(AddressSpaceError::Memory)?
        .map_err(AddressSpaceError::Memory)
}

/// Restore the address space installed by the bootloader.
///
/// # Safety
///
/// Call only when executing on a stack and code mapped by the boot address
/// space, with interrupts disabled during the CR3 transition.
pub unsafe fn activate_kernel_address_space() -> Result<(), MemoryError> {
    let root = with_manager(|manager| manager.kernel_root).map_err(|error| error)?;
    if Cr3::read().0 != root {
        unsafe { Cr3::write(root, x86_64::registers::control::Cr3Flags::empty()) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MAP_CAPACITY: usize = 192;

    fn descriptor(memory_type: u32, start: u64, pages: u64) -> EfiMemoryDescriptor {
        EfiMemoryDescriptor {
            memory_type,
            _padding: 0,
            physical_start: start,
            _virtual_start: 0,
            number_of_pages: pages,
            _attributes: 0,
        }
    }

    fn map_bytes(
        descriptors: &[EfiMemoryDescriptor],
        descriptor_size: usize,
    ) -> ([u8; TEST_MAP_CAPACITY], usize) {
        let mut bytes = [0; TEST_MAP_CAPACITY];
        let length = descriptors.len() * descriptor_size;
        assert!(length <= TEST_MAP_CAPACITY);
        for (index, descriptor) in descriptors.iter().enumerate() {
            unsafe {
                bytes
                    .as_mut_ptr()
                    .add(index * descriptor_size)
                    .cast::<EfiMemoryDescriptor>()
                    .write_unaligned(*descriptor);
            }
        }
        (bytes, length)
    }

    #[test_case]
    fn validates_descriptor_layout_and_ranges() {
        let (valid, length) = map_bytes(&[descriptor(EFI_CONVENTIONAL_MEMORY, 0x1000, 4)], 48);
        assert_eq!(validate_memory_map(&valid[..length], 48, 1 << 32), Ok(1));
        assert_eq!(
            validate_memory_map(&valid[..length], EFI_DESCRIPTOR_MIN_SIZE - 1, 1 << 32),
            Err(MemoryError::InvalidMemoryMap)
        );
        assert_eq!(
            validate_memory_map(&valid[..length - 1], 48, 1 << 32),
            Err(MemoryError::InvalidMemoryMap)
        );
    }

    #[test_case]
    fn rejects_misaligned_empty_overflowing_and_out_of_width_ranges() {
        for invalid in [
            descriptor(EFI_CONVENTIONAL_MEMORY, 1, 1),
            descriptor(EFI_CONVENTIONAL_MEMORY, 0x1000, 0),
            descriptor(EFI_CONVENTIONAL_MEMORY, u64::MAX - PAGE_MASK, 2),
            descriptor(EFI_CONVENTIONAL_MEMORY, 1 << 32, 1),
        ] {
            let (bytes, length) = map_bytes(&[invalid], 40);
            assert_eq!(
                validate_memory_map(&bytes[..length], 40, 1 << 32),
                Err(MemoryError::InvalidMemoryMap)
            );
        }
    }

    #[test_case]
    fn rejects_overlapping_descriptors_in_either_order() {
        for descriptors in [
            [
                descriptor(EFI_CONVENTIONAL_MEMORY, 0x1000, 3),
                descriptor(1, 0x3000, 2),
            ],
            [
                descriptor(1, 0x3000, 2),
                descriptor(EFI_CONVENTIONAL_MEMORY, 0x1000, 3),
            ],
        ] {
            let (bytes, length) = map_bytes(&descriptors, 40);
            assert_eq!(
                validate_memory_map(&bytes[..length], 40, 1 << 32),
                Err(MemoryError::InvalidMemoryMap)
            );
        }
    }

    #[test_case]
    fn accepts_adjacent_firmware_and_conventional_ranges() {
        let (bytes, length) = map_bytes(
            &[
                descriptor(1, 0x1000, 1),
                descriptor(EFI_CONVENTIONAL_MEMORY, 0x2000, 2),
                descriptor(1, 0x4000, 1),
            ],
            48,
        );
        assert_eq!(validate_memory_map(&bytes[..length], 48, 1 << 32), Ok(3));
    }

    #[test_case]
    fn allocator_skips_explicit_reserved_frames() {
        let (bytes, length) = map_bytes(
            &[descriptor(EFI_CONVENTIONAL_MEMORY, 0x1000, 4)],
            EFI_DESCRIPTOR_MIN_SIZE,
        );
        let reserved = [
            PhysicalRange {
                start: 0x2000,
                end: 0x3000,
            },
            PhysicalRange::EMPTY,
            PhysicalRange::EMPTY,
            PhysicalRange::EMPTY,
            PhysicalRange::EMPTY,
            PhysicalRange::EMPTY,
        ];
        let mut allocator = BootInfoFrameAllocator {
            memory_map: &bytes[..length],
            descriptor_size: EFI_DESCRIPTOR_MIN_SIZE,
            descriptor_count: 1,
            descriptor_index: 0,
            page_index: 0,
            physical_limit: 1 << 32,
            reserved_ranges: reserved,
            runs: [ReclaimedRun::default(); RECLAIMED_RUN_CAPACITY],
            run_count: 0,
            reclaimed_count: 0,
        };

        assert_eq!(allocator.available_frame_count(), 3);
        assert_eq!(
            allocator
                .allocate_frame()
                .map(|frame| frame.start_address().as_u64()),
            Some(0x1000)
        );
        assert_eq!(allocator.available_frame_count(), 2);
        assert_eq!(
            allocator
                .allocate_frame()
                .map(|frame| frame.start_address().as_u64()),
            Some(0x3000)
        );
        assert_eq!(allocator.available_frame_count(), 1);
        assert_eq!(
            allocator
                .allocate_frame()
                .map(|frame| frame.start_address().as_u64()),
            Some(0x4000)
        );
        assert_eq!(allocator.available_frame_count(), 0);
        assert_eq!(allocator.allocate_frame(), None);
    }

    #[test_case]
    fn reclaimed_frame_allocator_round_trips_frames_under_stress() {
        const FRAME_COUNT: usize = 320;
        const ROUNDS: usize = 100;

        let (bytes, length) = map_bytes(
            &[descriptor(
                EFI_CONVENTIONAL_MEMORY,
                0x1000,
                FRAME_COUNT as u64,
            )],
            EFI_DESCRIPTOR_MIN_SIZE,
        );
        let mut allocator = BootInfoFrameAllocator {
            memory_map: &bytes[..length],
            descriptor_size: EFI_DESCRIPTOR_MIN_SIZE,
            descriptor_count: 1,
            descriptor_index: 0,
            page_index: 0,
            physical_limit: 1 << 32,
            reserved_ranges: [PhysicalRange::EMPTY; 6],
            runs: [ReclaimedRun::default(); RECLAIMED_RUN_CAPACITY],
            run_count: 0,
            reclaimed_count: 0,
        };

        assert_eq!(allocator.available_frame_count(), FRAME_COUNT);

        let mut original = [None; FRAME_COUNT];
        for slot in &mut original {
            *slot = allocator.allocate_frame();
            assert!(slot.is_some());
        }
        assert_eq!(allocator.allocate_frame(), None);
        assert_eq!(allocator.available_frame_count(), 0);

        for frame in original.iter().flatten().copied() {
            assert!(allocator.reclaim_frame(frame));
        }
        assert_eq!(allocator.available_frame_count(), FRAME_COUNT);

        for _ in 0..ROUNDS {
            // Reclaiming in reverse order restores the same LIFO stack after
            // each complete drain, allowing both order and uniqueness checks.
            for index in (0..FRAME_COUNT).rev() {
                let frame = allocator.allocate_frame().expect("reclaimed frame missing");
                assert_eq!(Some(frame), original[index]);
            }
            assert_eq!(allocator.allocate_frame(), None);
            for frame in original.iter().flatten().copied() {
                assert!(allocator.reclaim_frame(frame));
            }
            assert_eq!(allocator.reclaimed_count, FRAME_COUNT);
            assert_eq!(allocator.available_frame_count(), FRAME_COUNT);
        }

        // Simulate closing a 64 MiB image with interspersed page tables,
        // then allocating every returned frame in exact reverse order.
        let first = 0x1000_0000;
        let address = |i: u64| first + (i + i / 512) * PAGE_SIZE;
        for i in (0..16384).rev() {
            let frame = PhysFrame::from_start_address(PhysAddr::new(address(i))).unwrap();
            assert!(allocator.reclaim_frame(frame));
        }
        assert_eq!(allocator.available_frame_count(), FRAME_COUNT + 16384);
        for i in 0..16384 {
            let frame = allocator.allocate_frame().unwrap();
            assert_eq!(frame.start_address().as_u64(), address(i));
        }
        assert_eq!(allocator.available_frame_count(), FRAME_COUNT);
    }
}
