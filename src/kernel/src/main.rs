#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![feature(alloc_error_handler)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use kernel::boot_info::BootInfo;
use kernel::framebuffer::{self, FramebufferInfo};
use kernel::{gop_println, serial_println};

static PANIC_LOCK: AtomicBool = AtomicBool::new(false);
static RAW_FB_BASE: AtomicU64 = AtomicU64::new(0);
static RAW_FB_STRIDE: AtomicUsize = AtomicUsize::new(0);
static RAW_FB_WIDTH: AtomicUsize = AtomicUsize::new(0);
static RAW_FB_HEIGHT: AtomicUsize = AtomicUsize::new(0);

fn raw_fb_init(boot_info: &BootInfo) {
    if boot_info.framebuffer_base == 0
        || boot_info.framebuffer_pixel_format == kernel::boot_info::PIXEL_FORMAT_BLT_ONLY
    {
        return;
    }
    RAW_FB_BASE.store(boot_info.framebuffer_base, Ordering::Relaxed);
    RAW_FB_STRIDE.store(
        boot_info.framebuffer_pixels_per_scan_line as usize,
        Ordering::Relaxed,
    );
    RAW_FB_WIDTH.store(boot_info.framebuffer_width as usize, Ordering::Relaxed);
    RAW_FB_HEIGHT.store(boot_info.framebuffer_height as usize, Ordering::Relaxed);
}

fn raw_boot_bar(color: u32, step: usize) {
    let base = RAW_FB_BASE.load(Ordering::Relaxed);
    let stride = RAW_FB_STRIDE.load(Ordering::Relaxed);
    let width = RAW_FB_WIDTH.load(Ordering::Relaxed);
    let height = RAW_FB_HEIGHT.load(Ordering::Relaxed);
    if base == 0 || stride == 0 || width == 0 || height == 0 {
        return;
    }
    let bar_w = 100usize;
    let bar_h = 24usize;
    let x_start = step.saturating_mul(bar_w + 8);
    let x_end = (x_start + bar_w).min(width);
    let y_end = bar_h.min(height);
    if x_start >= x_end {
        return;
    }
    let ptr = base as *mut u32;
    for y in 0..y_end {
        let row = y * stride;
        for x in x_start..x_end {
            unsafe {
                ptr.add(row + x).write_volatile(color);
            }
        }
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text._start")]
pub extern "C" fn _start(boot_info: *const BootInfo) -> ! {
    let boot_info: &'static BootInfo = match unsafe { BootInfo::from_ptr(boot_info) } {
        Some(info) => info,
        None => {
            serial_println!("[FATAL] Missing or invalid BootInfo");
            kernel::hlt_loop();
        }
    };

    raw_fb_init(boot_info);
    raw_boot_bar(0x00FFFFFF, 0); // Step 0: White - entered _start

    serial_println!("LeafOS kernel entered, boot_info={:p}", boot_info);

    if let Err(error) = unsafe { kernel::mm::initialize(boot_info) } {
        serial_println!("[FATAL] Memory initialization failed: {:?}", error);
        raw_boot_bar(0x00FF0000, 0);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Physical memory manager initialized");
    raw_boot_bar(0x00FFFF00, 1); // Step 1: Yellow - mm::initialize succeeded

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
    raw_boot_bar(0x0000FFFF, 2); // Step 2: Cyan - acpi::initialize succeeded

    if let Err(error) = unsafe { kernel::fs::initialize(boot_info) } {
        serial_println!("[FATAL] Initrd validation failed: {:?}", error);
        raw_boot_bar(0x00FF0000, 0);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Read-only initrd mounted");
    raw_boot_bar(0x000080FF, 3); // Step 3: Blue - fs::initialize (initrd) succeeded

    if let Err(error) = unsafe { kernel::mm::heap::initialize() } {
        serial_println!("[FATAL] Heap initialization failed: {:?}", error);
        raw_boot_bar(0x00FF0000, 0);
        kernel::hlt_loop();
    }
    serial_println!("[OK] Kernel heap initialized");
    raw_boot_bar(0x0000FF00, 4); // Step 4: Green - heap::initialize succeeded

    let framebuffer = unsafe { FramebufferInfo::from_boot_info(boot_info) };
    match framebuffer {
        Some(fb_info) => {
            let fb_size = fb_info.stride * fb_info.height;
            match kernel::mm::map_framebuffer_write_combining(boot_info.framebuffer_base, fb_size) {
                Ok(true) => {
                    serial_println!("[OK] GOP framebuffer mapped as write-combining");
                }
                Ok(false) => {
                    serial_println!("[INFO] GOP framebuffer retains its firmware cache mapping");
                }
                Err(error) => {
                    serial_println!(
                        "[WARN] GOP framebuffer write-combining mapping unavailable: {:?}",
                        error
                    );
                }
            }
            serial_println!(
                "Framebuffer {}x{} @ {:#x}",
                fb_info.width,
                fb_info.height,
                fb_info.buffer.addr()
            );
            framebuffer::init(fb_info);
        }
        None => {
            serial_println!(
                "[WARN] No usable framebuffer -- BootInfo missing/invalid or GOP unavailable"
            );
        }
    }

    kernel::drivers::battery::initialize(boot_info.acpi_rsdp, boot_info.physical_memory_offset);
    let usb_initialized = kernel::drivers::usb::initialize();
    kernel::devices::audio::initialize();

    let i2c_count = kernel::drivers::bus::i2c_dw::initialize();
    let elan_touchpad_ready = if i2c_count > 0 {
        kernel::drivers::input::elan_i2c::initialize()
    } else {
        false
    };

    if usb_initialized && kernel::drivers::usb::msc::is_available() {
        kernel::devices::partition::register_with_gpt_fallback(
            &kernel::drivers::usb::msc::USB_MSC_DEVICE,
            "LEAFOS-EXT2",
        );
        serial_println!("[OK] USB Mass Storage block device registered");
    } else if kernel::drivers::usb::msc::was_detected() {
        // A failed USB probe must not redirect saves to an internal disk.
        gop_println!("[MSC] USB storage detected but unavailable");
    } else if kernel::drivers::storage::ahci::probe() {
        kernel::drivers::storage::ahci::register();
        serial_println!("[OK] AHCI SATA block device registered");
    } else {
        kernel::drivers::storage::ata::register();
        serial_println!("[OK] ATA block device registered");
    }

    let ext2_status = kernel::fs::ext2::initialize();
    if framebuffer::is_initialized() {
        gop_println!("LEAFOS ALPHA kernel v{}", env!("CARGO_PKG_VERSION"));
        gop_println!(
            "USB: init={} slots={} msc={} hid={}",
            usb_initialized,
            kernel::drivers::usb::xhci::connected_slots().len(),
            kernel::drivers::usb::msc::is_available(),
            kernel::drivers::usb::hid::has_devices()
        );
        match &ext2_status {
            Ok(()) => gop_println!("EXT2: mounted OK"),
            Err(e) => gop_println!("EXT2: {:?}", e),
        }
    }
    match &ext2_status {
        Ok(()) => {
            serial_println!("[OK] ext2 data disk mounted");
        }
        Err(error) => {
            serial_println!("[WARN] ext2 data disk unavailable: {:?}", error);
        }
    }

    if framebuffer::is_initialized() {
        gop_println!("LEAFOS ALPHA kernel v{}", env!("CARGO_PKG_VERSION"));
        gop_println!("KERNEL BOOT OK");
    }

    if let Some((width, height)) = framebuffer::dimensions() {
        serial_println!("[GPU] Probing VirtIO GPU, then Intel HD 620");
        match kernel::drivers::gpu::virtio::initialize() {
            Ok(true) => {}
            Ok(false) => framebuffer::enable_intel(boot_info),
            Err(error) => {
                serial_println!("[GPU] VirtIO initialization failed: {:?}, trying Intel", error);
                framebuffer::enable_intel(boot_info);
            }
        }
        let output = kernel::drivers::gpu::output_name();
        serial_println!("[GPU] Desktop output: {} {}x{}, CPU rasterization", output, width, height);
        gop_println!("GPU: {}  {}x{}", output, width, height);
        if kernel::drivers::gpu::intel::single_buffer() {
            gop_println!("Intel: RGBX plane verified, single buffer, F12 dumps statistics to serial");
        } else if kernel::drivers::gpu::intel::is_initialized() {
            gop_println!("Intel: RGBX hardware page flips, F12 dumps statistics to serial");
        } else if kernel::drivers::gpu::virtio::is_initialized() {
            gop_println!("VirtIO: ready for desktop frames");
        } else {
            gop_println!("GOP: software framebuffer active");
        }
    } else {
        serial_println!("[AUTH] No graphical login available. User session disabled.");
        kernel::hlt_loop();
    }

    kernel::gui::lockscreen::initialize();
    kernel::init();
    if ext2_status.is_ok() && framebuffer::is_initialized() {
        kernel::gui::restore_wallpaper();
    }
    serial_println!("[OK] Essential kernel startup complete");
    serial_println!("[AUTH] Waiting for desktop authentication");

    let shell_task = match kernel::scheduler::spawn("shell-launcher", || {
        while kernel::gui::lockscreen::is_locked() {
            kernel::timer::sleep_ticks(1);
        }
        serial_println!("[AUTH] Starting authenticated shell");
        kernel::shell::run_primary_shell_task();
    }) {
        Ok(task) => task,
        Err(error) => {
            serial_println!("[FATAL] Failed to schedule shell task: {:?}", error);
            kernel::hlt_loop();
        }
    };

    if framebuffer::is_initialized() {
        match kernel::scheduler::spawn_detached("ps2-mouse", kernel::drivers::mouse::run_service_task) {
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

    // Keep watching root ports even when there were no HID devices at boot.
    if usb_initialized {
        match kernel::scheduler::spawn_detached("usb-hid", kernel::drivers::usb::hid::run_service_task) {
            Ok(task) => {
                serial_println!(
                    "[INFO] Started persistent USB HID service task {}",
                    task.get()
                );
            }
            Err(error) => {
                serial_println!(
                    "[WARN] Failed to schedule USB HID service task: {:?}",
                    error
                );
            }
        }
    }

    if elan_touchpad_ready {
        match kernel::scheduler::spawn_detached("elan-i2c", kernel::drivers::input::elan_i2c::run_service_task) {
            Ok(task) => {
                serial_println!(
                    "[INFO] Started persistent ELAN0618 I2C touchpad service task {}",
                    task.get()
                );
            }
            Err(error) => {
                serial_println!(
                    "[WARN] Failed to schedule ELAN0618 I2C touchpad service task: {:?}",
                    error
                );
            }
        }
    }

    kernel::net::restore_dns();
    kernel::drivers::net::start();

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
    kernel::drivers::gpu::intel::restore_for_panic();
    raw_boot_bar(0x00FF0000, 0);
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
    kernel::drivers::gpu::intel::restore_for_panic();
    raw_boot_bar(0x00FF0000, 0);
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
