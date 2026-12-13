#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![feature(alloc_error_handler)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::boot_info::BootInfo;
use kernel::framebuffer::{self, FramebufferInfo};
use kernel::{gop_println, serial_println};

static PANIC_LOCK: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text._start")]
pub extern "C" fn _start(boot_info: *const BootInfo) -> ! {
    serial_println!("LeafOS kernel entered, boot_info={:p}", boot_info);

    let boot_info: &'static BootInfo = match unsafe { BootInfo::from_ptr(boot_info) } {
        Some(info) => info,
        None => {
            serial_println!("[FATAL] Missing or invalid BootInfo");
            kernel::hlt_loop();
        }
    };

    if let Err(error) = unsafe { kernel::mm::initialize(boot_info) } {
        serial_println!("[FATAL] Memory initialization failed: {:?}", error);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Physical memory manager initialized");
    kernel::drivers::acpi::initialize(boot_info.acpi_rsdp, boot_info.physical_memory_offset);
    if let Some(info) = kernel::drivers::acpi::info() {
        serial_println!(
            "[OK] ACPI MADT: {} enabled processor(s), LAPIC={:#x}, IOAPIC={:#x}",
            info.processor_count,
            info.local_apic_address,
            info.io_apic_address
        );
    } else {
        serial_println!("[WARN] ACPI MADT unavailable; SMP topology is unknown");
    }

    if let Err(error) = unsafe { kernel::fs::initialize(boot_info) } {
        serial_println!("[FATAL] Initrd validation failed: {:?}", error);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Read-only initrd mounted");

    if let Err(error) = unsafe { kernel::mm::heap::initialize() } {
        serial_println!("[FATAL] Heap initialization failed: {:?}", error);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Kernel heap initialized");

    match kernel::fs::ext2::initialize() {
        Ok(()) => {
            serial_println!("[OK] ext2 data disk mounted");
        }
        Err(error) => {
            serial_println!("[WARN] ext2 data disk unavailable: {:?}", error);
        }
    }

    let framebuffer = unsafe { FramebufferInfo::from_boot_info(boot_info) };

    match framebuffer {
        Some(fb_info) => {
            serial_println!(
                "Framebuffer {}x{} @ {:#x}",
                fb_info.width,
                fb_info.height,
                fb_info.buffer.addr()
            );
            framebuffer::init(fb_info);
            gop_println!("LEAFOS ALPHA kernel v{}", env!("CARGO_PKG_VERSION"));
            gop_println!("KERNEL BOOT OK");
        }
        None => {
            serial_println!(
                "[WARN] No usable framebuffer -- BootInfo missing/invalid or GOP unavailable"
            );
        }
    }

    match kernel::drivers::gpu::virtio::initialize() {
        Ok(true) => {}
        Ok(false) => {
            serial_println!("[INFO] No VirtIO GPU PCI device found; keeping framebuffer output");
        }
        Err(error) => {
            serial_println!(
                "[WARN] VirtIO GPU PCI discovery failed: {:?}; keeping framebuffer output",
                error
            );
        }
    }

    kernel::init();
    serial_println!("[OK] Essential kernel startup complete");
    serial_println!("[INFO] Starting Ring 3 shell supervisor with rescue fallback");

    let shell_task = match kernel::scheduler::spawn(kernel::shell::run_primary_shell_task) {
        Ok(task) => task,
        Err(error) => {
            serial_println!("[FATAL] Failed to schedule shell task: {:?}", error);
            kernel::hlt_loop();
        }
    };

    if framebuffer::is_initialized() {
        match kernel::scheduler::spawn_detached(kernel::drivers::mouse::run_service_task) {
            Ok(task) => {
                serial_println!(
                    "[INFO] Started persistent mouse service task {}",
                    task.get()
                );
            }
            Err(error) => {
                serial_println!("[FATAL] Failed to schedule mouse service task: {:?}", error);
                kernel::hlt_loop();
            }
        }
    }

    let secondary_cpus = kernel::smp::start_secondaries();
    serial_println!(
        "[INFO] {} secondary CPU(s) entered the shared scheduler",
        secondary_cpus
    );

    if let Err(error) = kernel::scheduler::run_tasks() {
        serial_println!(
            "[FATAL] Scheduler failed while running shell task {}: {:?}",
            shell_task.get(),
            error
        );
        kernel::hlt_loop();
    }

    serial_println!(
        "[FATAL] Scheduler returned after shell task {} unexpectedly",
        shell_task.get()
    );
    kernel::hlt_loop();
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if PANIC_LOCK
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        x86_64::instructions::interrupts::disable();
        loop {
            x86_64::instructions::hlt();
        }
    }

    kernel::drivers::apic::panic_stop_other_cpus();
    serial_println!("--Kernel Panic--");
    serial_println!("{}", info);
    if framebuffer::is_initialized() {
        gop_println!("--KERNEL PANIC--");
        gop_println!("{}", info);
    }
    kernel::hlt_loop();
}

#[cfg(not(test))]
#[alloc_error_handler]
fn allocation_error(layout: core::alloc::Layout) -> ! {
    serial_println!("[FATAL] Heap allocation failed: {:?}", layout);
    kernel::hlt_loop();
}

#[cfg(test)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text._start")]
pub extern "C" fn _start() -> ! {
    test_main();
    loop {}
}

#[cfg(test)]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info);
}

#[test_case]
fn trivial_assertion() {
    assert_eq!(1, 1);
}
