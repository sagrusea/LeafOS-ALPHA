use crate::framebuffer as framebuffer_driver;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// Draw and output happen asynchronously from SYS_SURFACE_PRESENT. Keep
// cumulative totals so a client can sample a whole playback interval.
static FRAMES: AtomicUsize = AtomicUsize::new(0);
static OUTPUT_TSC: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn output_totals() -> (u64, u64) {
    (FRAMES.load(Ordering::Acquire) as u64, OUTPUT_TSC.load(Ordering::Relaxed) as u64)
}

fn time_output(f: impl FnOnce()) {
    let start = unsafe { core::arch::x86_64::_rdtsc() };
    f();
    let elapsed = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(start);
    OUTPUT_TSC.fetch_add(elapsed as usize, Ordering::Relaxed);
    FRAMES.fetch_add(1, Ordering::Release);
}

fn log_frame() {
    static FRAMES: AtomicUsize = AtomicUsize::new(0);
    if FRAMES.load(Ordering::Relaxed) < 60 {
        let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        if matches!(frame, 1 | 60) {
            crate::serial_println!(
                "[GPU] Desktop frame {} submitted via {}",
                frame,
                crate::drivers::gpu::output_name()
            );
        }
    }
}

pub(super) fn configure_pointer(width: usize, rows: &[u16], color: (u8, u8, u8)) {
    if !crate::drivers::gpu::virtio::is_initialized() {
        framebuffer_driver::configure_pointer(width, rows, color);
    }
}

pub(super) fn move_pointer((x, y): (i32, i32)) -> bool {
    !crate::drivers::gpu::virtio::is_initialized() && framebuffer_driver::move_pointer(x, y)
}

pub(super) fn try_move_pointer((x, y): (i32, i32)) -> bool {
    !crate::drivers::gpu::virtio::is_initialized() && framebuffer_driver::try_move_pointer(x, y)
}

fn present_virtio(damage: Option<&[(usize, usize, usize, usize)]>) {
    if let Err(error) = crate::drivers::gpu::virtio::present_frame(damage) {
        crate::serial_println!(
            "[GPU] VirtIO presentation failed: {:?}, switching to GOP framebuffer",
            error
        );
        crate::drivers::gpu::virtio::disable_presentation();
        if let Some((width, height)) = framebuffer_driver::dimensions() {
            framebuffer_driver::flush_rect(0, 0, width, height);
        }
    }
}

pub(super) trait DisplayRenderer: Sync {
    fn is_initialized(&self) -> bool;
    fn dimensions(&self) -> Option<(usize, usize)>;
    fn draw_rect(&self, x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8));
    fn draw_text(&self, x: usize, y: usize, text: &[u8], color: (u8, u8, u8));
    fn draw_bitmap(&self, x: usize, y: usize, width: usize, rows: &[u16], color: (u8, u8, u8));
    fn blit_rgba_snapshot_rect(
        &self,
        x: usize,
        y: usize,
        source_x: usize,
        source_y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        pixels: &[u8],
    ) -> bool;
    fn flush_opaque_scanline(&self, x: usize, y: usize, width: usize, source: &[u8]) -> bool;
    fn flush_opaque_rect(
        &self,
        x: usize,
        y: usize,
        source_x: usize,
        source_y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        pixels: &[u8],
    ) -> bool;
    fn begin_frame(&self);
    fn end_frame(&self);
    fn end_frame_with_rects(&self, rects: &[(usize, usize, usize, usize)]);
}

struct RendererAdapter {
    virtio_output: bool,
}

impl DisplayRenderer for RendererAdapter {
    fn is_initialized(&self) -> bool {
        framebuffer_driver::is_initialized()
    }

    fn dimensions(&self) -> Option<(usize, usize)> {
        framebuffer_driver::dimensions()
    }

    fn draw_rect(&self, x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8)) {
        framebuffer_driver::draw_rect(x, y, width, height, color);
    }

    fn draw_text(&self, x: usize, y: usize, text: &[u8], color: (u8, u8, u8)) {
        framebuffer_driver::draw_text(x, y, text, color);
    }

    fn draw_bitmap(&self, x: usize, y: usize, width: usize, rows: &[u16], color: (u8, u8, u8)) {
        framebuffer_driver::draw_bitmap(x, y, width, rows, color);
    }

    fn blit_rgba_snapshot_rect(
        &self,
        x: usize,
        y: usize,
        source_x: usize,
        source_y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        pixels: &[u8],
    ) -> bool {
        framebuffer_driver::blit_rgba_snapshot_rect(
            x,
            y,
            source_x,
            source_y,
            width,
            height,
            source_width,
            source_height,
            pixels,
        )
    }

    fn flush_opaque_scanline(&self, x: usize, y: usize, width: usize, source: &[u8]) -> bool {
        framebuffer_driver::flush_opaque_scanline(x, y, width, source)
    }

    fn flush_opaque_rect(
        &self,
        x: usize,
        y: usize,
        source_x: usize,
        source_y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        pixels: &[u8],
    ) -> bool {
        framebuffer_driver::flush_opaque_rect(
            x,
            y,
            source_x,
            source_y,
            width,
            height,
            source_width,
            source_height,
            pixels,
        )
    }

    fn begin_frame(&self) {
        framebuffer_driver::begin_frame();
    }

    fn end_frame(&self) {
        if self.virtio_output {
            framebuffer_driver::discard_pending_flush();
            present_virtio(None);
        } else {
            framebuffer_driver::end_frame();
        }
    }

    fn end_frame_with_rects(&self, rects: &[(usize, usize, usize, usize)]) {
        if self.virtio_output {
            framebuffer_driver::discard_pending_flush();
            present_virtio(Some(rects));
        } else {
            framebuffer_driver::end_frame_with_rects(rects);
        }
    }
}

static FRAMEBUFFER_RENDERER: RendererAdapter = RendererAdapter {
    virtio_output: false,
};
static VIRTIO_GPU_RENDERER: RendererAdapter = RendererAdapter {
    virtio_output: true,
};

fn active() -> &'static dyn DisplayRenderer {
    if crate::drivers::gpu::virtio::is_initialized() {
        &VIRTIO_GPU_RENDERER
    } else {
        &FRAMEBUFFER_RENDERER
    }
}

pub(super) fn is_initialized() -> bool {
    active().is_initialized()
}

pub(super) fn dimensions() -> Option<(usize, usize)> {
    active().dimensions()
}

pub(super) fn draw_rect(x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8)) {
    active().draw_rect(x, y, width, height, color);
}

pub(super) fn draw_text(x: usize, y: usize, text: &[u8], color: (u8, u8, u8)) {
    active().draw_text(x, y, text, color);
}

pub(super) fn draw_bitmap(x: usize, y: usize, width: usize, rows: &[u16], color: (u8, u8, u8)) {
    active().draw_bitmap(x, y, width, rows, color);
}

pub(super) fn blit_rgba_snapshot_rect(
    x: usize,
    y: usize,
    source_x: usize,
    source_y: usize,
    width: usize,
    height: usize,
    source_width: usize,
    source_height: usize,
    pixels: &[u8],
) -> bool {
    active().blit_rgba_snapshot_rect(
        x,
        y,
        source_x,
        source_y,
        width,
        height,
        source_width,
        source_height,
        pixels,
    )
}

pub(super) fn flush_opaque_rect(
    x: usize,
    y: usize,
    source_x: usize,
    source_y: usize,
    width: usize,
    height: usize,
    source_width: usize,
    source_height: usize,
    pixels: &[u8],
) -> bool {
    active().flush_opaque_rect(
        x,
        y,
        source_x,
        source_y,
        width,
        height,
        source_width,
        source_height,
        pixels,
    )
}

pub(super) fn begin_frame() {
    active().begin_frame();
}

pub(super) fn paint_scanout(
    width: usize,
    height: usize,
    replace_all: bool,
    paint: impl FnOnce(&mut [u8], usize),
) -> bool {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let direct = crate::drivers::gpu::intel::is_initialized()
        && framebuffer_driver::paint_scanout(width, height, replace_all, paint);
    if direct && !LOGGED.load(Ordering::Relaxed) && !LOGGED.swap(true, Ordering::Relaxed) {
        crate::serial_println!("[GPU] Desktop compositor drawing into cached RGBX RAM");
    }
    direct
}

pub(super) fn end_frame() {
    time_output(|| active().end_frame());
    log_frame();
}

pub(super) fn end_frame_with_rects(rects: &[(usize, usize, usize, usize)]) {
    if rects.is_empty() {
        active().end_frame_with_rects(rects);
    } else {
        time_output(|| active().end_frame_with_rects(rects));
        log_frame();
    }
}
