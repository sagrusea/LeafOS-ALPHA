//! C bindings linked into LeafOS applications. All allocations belong to the caller's task.
#![no_std]
#![feature(allocator_ext)]

extern crate alloc;
#[path = "../../src/image/mod.rs"]
mod image;
use alloc::boxed::Box;
use core::alloc::{GlobalAlloc, Layout};
use core::{ptr, slice};
use image::{Error, Image};

unsafe extern "C" {
    fn leafos_malloc(size: usize) -> *mut u8;
    fn leafos_free(p: *mut u8);
    fn leafos_exit(code: u64) -> !;
}

struct Heap;

// LeafOS heap blocks have 16-byte alignment. The viewer is single-threaded.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > 16 || layout.size() > isize::MAX as usize {
            return ptr::null_mut();
        }
        unsafe { leafos_malloc(layout.size()) }
    }

    unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
        unsafe { leafos_free(p) }
    }
}

#[global_allocator]
static HEAP: Heap = Heap;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { leafos_exit(1) }
}

#[unsafe(no_mangle)]
pub extern "C" fn leaf_image_max_file() -> usize {
    image::PHOTO.max_file
}

/// Safety: input is readable for len bytes and out points to a writable handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn leaf_image_decode(
    input: *const u8,
    len: usize,
    out: *mut *mut Image,
) -> i32 {
    if input.is_null() || out.is_null() || len > image::PHOTO.max_file {
        return -22;
    }
    let data = unsafe { slice::from_raw_parts(input, len) };
    match image::PHOTO.decode(data).and_then(|i| Box::try_new(i).map_err(|_| Error::NoMemory)) {
        Ok(image) => {
            unsafe { out.write(Box::into_raw(image)) };
            0
        }
        Err(Error::NoMemory) => -12,
        Err(Error::TooLarge) => -7,
        Err(_) => -22,
    }
}

/// Safety: handle is live and dst is an exclusive buffer of len bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn leaf_image_fit(
    handle: *const Image,
    dst: *mut u8,
    len: usize,
    w: usize,
    h: usize,
) -> i32 {
    if handle.is_null()
        || dst.is_null()
        || len > isize::MAX as usize
        || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(len)
    {
        return -22;
    }
    let image = unsafe { &*handle };
    let pixels = unsafe { slice::from_raw_parts_mut(dst, len) };
    if image.dimensions() != (w, h) {
        pixels.as_chunks_mut::<4>().0.fill([16, 25, 35, 255]);
    }
    image.fit(pixels, w, w, h).map_or(-22, |_| 0)
}

/// Safety: consume exactly one handle returned by leaf_image_decode.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn leaf_image_free(handle: *mut Image) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}
