use super::intel;
use crate::boot_info::{self, BootInfo};
use crate::sync::{Mutex, Once};
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ptr::NonNull;
use font::{get_glyph, get_glyph_coverage};

pub(crate) mod font;

#[derive(Debug, Clone, Copy)]
pub struct FramebufferBuffer {
    ptr: NonNull<u8>,
    size: usize,
}

unsafe impl Send for FramebufferBuffer {}
unsafe impl Sync for FramebufferBuffer {}

impl FramebufferBuffer {
    pub unsafe fn new(ptr: *mut u8, size: usize) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, size })
    }

    #[inline]
    pub fn write_volatile(&mut self, offset: usize, value: u8) {
        if offset < self.size {
            unsafe {
                self.ptr.as_ptr().add(offset).write_volatile(value);
            }
        }
    }

    pub fn xor_byte(&mut self, offset: usize, value: u8) {
        if offset < self.size {
            unsafe {
                let byte = self.ptr.as_ptr().add(offset);
                byte.write_volatile(byte.read_volatile() ^ value);
            }
        }
    }

    pub fn write_bytes(&mut self, offset: usize, count: usize, value: u8) {
        if offset + count <= self.size {
            unsafe {
                core::ptr::write_bytes(self.ptr.as_ptr().add(offset), value, count);
            }
        }
    }

    pub fn copy_within(&mut self, src_offset: usize, dst_offset: usize, count: usize) {
        if src_offset + count <= self.size && dst_offset + count <= self.size {
            unsafe {
                core::ptr::copy(
                    self.ptr.as_ptr().add(src_offset),
                    self.ptr.as_ptr().add(dst_offset),
                    count,
                );
            }
        }
    }
}

pub struct FramebufferInfo {
    pub buffer: FramebufferBuffer,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub bytes_per_pixel: usize,
    pub bgr: bool,
}

impl FramebufferInfo {
    pub unsafe fn from_boot_info(boot_info: &BootInfo) -> Option<Self> {
        if boot_info.framebuffer_base == 0
            || boot_info.framebuffer_pixel_format == boot_info::PIXEL_FORMAT_BLT_ONLY
        {
            return None;
        }

        let bytes_per_pixel = 4usize;
        let width = boot_info.framebuffer_width as usize;
        let height = boot_info.framebuffer_height as usize;
        let stride = boot_info.framebuffer_pixels_per_scan_line as usize * bytes_per_pixel;
        let size = stride * height;

        let buffer =
            unsafe { FramebufferBuffer::new(boot_info.framebuffer_base as *mut u8, size)? };

        Some(Self {
            buffer,
            width,
            height,
            stride,
            bytes_per_pixel,
            bgr: boot_info.framebuffer_pixel_format != boot_info::PIXEL_FORMAT_RGB,
        })
    }
}

impl FramebufferBuffer {
    pub fn addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    pub fn size(&self) -> usize {
        self.size
    }
}

const MARGIN: usize = 8;
const CHAR_WIDTH: usize = 9;
const GLYPH_WIDTH: usize = 8;
const LINE_HEIGHT: usize = 16;
const INPUT_LINE_CAPACITY: usize = 256;
const SCROLLBACK_LINE_CAPACITY: usize = 256;
const SCROLLBACK_COLUMN_CAPACITY: usize = 256;
const EDITOR_MAX_COLUMNS: usize = 256;
const EDITOR_MAX_ROWS: usize = 128;
const DEFAULT_FG: (u8, u8, u8) = (0, 255, 0); // terminal green

#[derive(Clone, Copy)]
struct TerminalLine {
    id: u64,
    bytes: [u8; SCROLLBACK_COLUMN_CAPACITY],
    colors: [u32; SCROLLBACK_COLUMN_CAPACITY],
}

impl TerminalLine {
    const fn new(id: u64) -> Self {
        Self {
            id,
            bytes: [b' '; SCROLLBACK_COLUMN_CAPACITY],
            colors: [0; SCROLLBACK_COLUMN_CAPACITY],
        }
    }
}

// All reads, blending and snapshots use ordinary cached memory. The Intel
// presenter only ever consumes this image and writes inactive scanout.
struct BackBuffer {
    ram: Vec<u8>,
    scanout: Option<intel::Scanout>,
    direct: Option<intel::Direct>,
}

impl BackBuffer {
    fn pointer(&mut self) -> Option<&mut intel::Pointer> {
        match &mut self.scanout {
            Some(display) => display.cursor.as_mut(),
            None => self.direct.as_mut()?.cursor.as_mut(),
        }
    }
}

impl core::ops::Deref for BackBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.ram }
}

impl core::ops::DerefMut for BackBuffer {
    fn deref_mut(&mut self) -> &mut [u8] { &mut self.ram }
}

pub struct FramebufferWriter {
    info: FramebufferInfo,
    back_buffer: BackBuffer,
    defer_flush: bool,
    dirty: Option<(usize, usize, usize, usize)>,
    x: usize,
    y: usize,
    fg: (u8, u8, u8),
    input_origin: Option<(usize, usize)>,
    input_cells: [(usize, usize); INPUT_LINE_CAPACITY],
    input_bytes: [u8; INPUT_LINE_CAPACITY],
    input_cell_count: usize,
    cursor_overlay: Option<(usize, usize, u8)>,
    editor_active: bool,
    editor_cells: [[u8; EDITOR_MAX_COLUMNS]; EDITOR_MAX_ROWS],
    history: VecDeque<TerminalLine>,
    current_line_id: u64,
    scrollback_offset: usize,
    input_origin_history: Option<(u64, usize)>,
    input_history_cells: [(u64, usize); INPUT_LINE_CAPACITY],
}

impl FramebufferWriter {
    pub fn new(info: FramebufferInfo) -> Self {
        let back_buffer_size = info.stride * info.height;
        let mut writer = Self {
            info,
            back_buffer: BackBuffer {
                ram: vec![0; back_buffer_size],
                scanout: None,
                direct: None,
            },
            defer_flush: false,
            dirty: None,
            x: MARGIN,
            y: MARGIN,
            fg: DEFAULT_FG,
            input_origin: None,
            input_cells: [(0, 0); INPUT_LINE_CAPACITY],
            input_bytes: [b' '; INPUT_LINE_CAPACITY],
            input_cell_count: 0,
            cursor_overlay: None,
            editor_active: false,
            editor_cells: [[b' '; EDITOR_MAX_COLUMNS]; EDITOR_MAX_ROWS],
            history: VecDeque::new(),
            current_line_id: 0,
            scrollback_offset: 0,
            input_origin_history: None,
            input_history_cells: [(0, 0); INPUT_LINE_CAPACITY],
        };
        writer.clear();
        writer
    }

    pub fn set_color(&mut self, r: u8, g: u8, b: u8) {
        self.fg = (r, g, b);
    }

    pub fn clear(&mut self) {
        let total_size = self.info.stride * self.info.height;
        self.back_buffer[..total_size].fill(0);
        self.dirty = Some((0, 0, self.info.width, self.info.height));
        self.history.clear();
        self.history.push_back(TerminalLine::new(0));
        self.current_line_id = 0;
        self.scrollback_offset = 0;
        self.x = MARGIN;
        self.y = MARGIN;
        self.input_origin = None;
        self.input_origin_history = None;
        self.input_cell_count = 0;
        self.cursor_overlay = None;
        self.editor_active = false;
        for row in &mut self.editor_cells {
            row.fill(b' ');
        }
    }

    pub fn backspace(&mut self) {
        if self.x == MARGIN {
            if self.y <= MARGIN {
                return;
            }
            self.y -= LINE_HEIGHT;
            let available = self.info.width.saturating_sub(2 * MARGIN + CHAR_WIDTH + 1);
            self.x = MARGIN + available / CHAR_WIDTH * CHAR_WIDTH + CHAR_WIDTH;
        }
        self.x -= CHAR_WIDTH;
        for y in self.y..self.y + 8 {
            for x in self.x..self.x + CHAR_WIDTH {
                self.write_pixel(x, y, 0, 0, 0);
            }
        }
    }

    fn begin_input_line(&mut self) {
        self.input_origin = Some((self.x, self.y));
        self.input_origin_history = Some((
            self.current_line_id,
            self.x.saturating_sub(MARGIN) / CHAR_WIDTH,
        ));
        self.input_cell_count = 0;
    }

    fn finish_input_line(&mut self) {
        self.remove_cursor_overlay();
        self.input_origin = None;
        self.input_origin_history = None;
        self.input_cell_count = 0;
    }

    fn redraw_input_line(&mut self, bytes: &[u8], cursor: usize) {
        let Some((origin_x, origin_y)) = self.input_origin else {
            return;
        };
        self.remove_cursor_overlay();
        let old_cell_count = self.input_cell_count;
        for index in 0..old_cell_count {
            let (line_id, column) = self.input_history_cells[index];
            self.set_history_cell(line_id, column, b' ', 0);
        }
        let Some((origin_line, _)) = self.input_origin_history else {
            return;
        };
        self.current_line_id = origin_line;
        self.x = origin_x;
        self.y = origin_y;
        let history_color =
            (u32::from(self.fg.0) << 16) | (u32::from(self.fg.1) << 8) | u32::from(self.fg.2);
        for (index, byte) in bytes.iter().copied().enumerate() {
            self.wrap_if_needed();
            let new_cell = (self.x, self.y);
            let history_cell = (
                self.current_line_id,
                self.x.saturating_sub(MARGIN) / CHAR_WIDTH,
            );
            self.input_history_cells[index] = history_cell;
            self.set_history_cell(history_cell.0, history_cell.1, byte, history_color);
            let old_cell = self.input_cells.get(index).copied();
            let changed = index >= old_cell_count
                || self.input_bytes[index] != byte
                || old_cell != Some(new_cell);
            if let Some((old_x, old_y)) = old_cell.filter(|_| index < old_cell_count) {
                if (old_x, old_y) != new_cell {
                    self.clear_character(old_x, old_y);
                }
            }
            if changed {
                self.clear_character(new_cell.0, new_cell.1);
                self.draw_ascii_char(byte);
            } else {
                self.x += CHAR_WIDTH;
            }
            self.input_cells[index] = new_cell;
            self.input_bytes[index] = byte;
            self.input_cell_count = old_cell_count.max(index + 1);
        }
        for index in bytes.len()..old_cell_count {
            let (x, y) = self.input_cells[index];
            self.clear_character(x, y);
        }
        self.trim_history_after(self.current_line_id);
        self.input_cell_count = bytes.len();
        if cursor < bytes.len() {
            (self.x, self.y) = self.input_cells[cursor];
        } else {
            self.wrap_if_needed();
        }
        let cursor_byte = bytes.get(cursor).copied().unwrap_or(b' ');
        self.draw_cursor_overlay(self.x, self.y, cursor_byte);
    }

    fn clear_character(&mut self, x: usize, y: usize) {
        for row in y..y + 8 {
            for col in x..x + CHAR_WIDTH {
                self.write_pixel(col, row, 0, 0, 0);
            }
        }
    }

    fn draw_character_at(&mut self, x: usize, y: usize, byte: u8) {
        self.draw_character_with_color(x, y, byte, self.fg);
    }

    fn draw_character_with_color(&mut self, x: usize, y: usize, byte: u8, color: (u8, u8, u8)) {
        let glyph = get_glyph(byte);
        let (r, g, b) = color;
        for (row, row_data) in glyph.iter().copied().enumerate() {
            for col in 0..GLYPH_WIDTH {
                if (row_data >> (7 - col)) & 1 == 1 {
                    self.write_pixel(x + col, y + row, r, g, b);
                }
            }
        }
    }

    fn draw_cursor_overlay(&mut self, x: usize, y: usize, byte: u8) {
        let (r, g, b) = self.fg;
        let glyph = get_glyph(byte);
        for (row, row_data) in glyph.iter().copied().enumerate() {
            for col in 0..GLYPH_WIDTH {
                let foreground = (row_data >> (7 - col)) & 1 == 1;
                if foreground {
                    self.write_pixel(x + col, y + row, 0, 0, 0);
                } else {
                    self.write_pixel(x + col, y + row, r, g, b);
                }
            }
        }
        self.cursor_overlay = Some((x, y, byte));
    }

    fn remove_cursor_overlay(&mut self) {
        if let Some((x, y, byte)) = self.cursor_overlay.take() {
            self.clear_character(x, y);
            if byte != b' ' {
                self.draw_character_at(x, y, byte);
            }
        }
    }

    fn write_editor_row(&mut self, row: usize, contents: &[u8], columns: usize) {
        if row >= EDITOR_MAX_ROWS || columns > EDITOR_MAX_COLUMNS {
            return;
        }
        let y = MARGIN + row * LINE_HEIGHT;
        for column in 0..columns {
            let byte = contents.get(column).copied().unwrap_or(b' ');
            if self.editor_cells[row][column] == byte {
                continue;
            }
            let x = MARGIN + column * CHAR_WIDTH;
            self.clear_character(x, y);
            if byte != b' ' {
                self.draw_character_at(x, y, byte);
            }
            self.editor_cells[row][column] = byte;
        }
    }

    fn render_editor(&mut self, name: &str, text: &str, cursor: usize, dirty: bool) {
        if !self.editor_active {
            self.clear();
            self.editor_active = true;
        }
        self.remove_cursor_overlay();

        let columns = self
            .info
            .width
            .saturating_sub(2 * MARGIN)
            .checked_div(CHAR_WIDTH)
            .unwrap_or(0)
            .min(EDITOR_MAX_COLUMNS);
        let rows = self
            .info
            .height
            .saturating_sub(2 * MARGIN)
            .checked_div(LINE_HEIGHT)
            .unwrap_or(0)
            .min(EDITOR_MAX_ROWS);
        if columns == 0 || rows < 6 {
            return;
        }

        let cursor = cursor.min(text.len());
        let mut cursor_line: usize = 0;
        let mut cursor_column: usize = 0;
        for character in text[..cursor].chars() {
            if character == '\n' {
                cursor_line += 1;
                cursor_column = 0;
            } else {
                cursor_column += 1;
            }
        }
        let total_lines = text.chars().filter(|character| *character == '\n').count() + 1;
        let content_start = 3;
        let footer_start = rows - 2;
        let content_rows = footer_start - content_start;
        let first_line = cursor_line.saturating_sub(content_rows - 1);
        let horizontal_start = cursor_column.saturating_sub(columns - 1);

        let mut line = [b' '; EDITOR_MAX_COLUMNS];
        let mut length = 0;
        append_editor_text(&mut line, &mut length, "EDIT  /", columns);
        append_editor_text(&mut line, &mut length, name, columns);
        if dirty {
            append_editor_text(&mut line, &mut length, "  * modified", columns);
        }
        self.write_editor_row(0, &line, columns);

        line.fill(b' ');
        length = 0;
        append_editor_text(
            &mut line,
            &mut length,
            "Arrows move | Enter newline | Ctrl+S save | Ctrl+Q/Esc quit",
            columns,
        );
        self.write_editor_row(1, &line, columns);

        line.fill(b'-');
        self.write_editor_row(2, &line, columns);

        for (visible_row, file_line) in text
            .split('\n')
            .skip(first_line)
            .take(content_rows)
            .enumerate()
        {
            line.fill(b' ');
            for (column, character) in file_line
                .chars()
                .skip(horizontal_start)
                .take(columns)
                .enumerate()
            {
                line[column] = editor_display_byte(character);
            }
            self.write_editor_row(content_start + visible_row, &line, columns);
        }
        let rendered_content_rows = text.split('\n').skip(first_line).take(content_rows).count();
        for row in rendered_content_rows..content_rows {
            line.fill(b' ');
            self.write_editor_row(content_start + row, &line, columns);
        }

        line.fill(b' ');
        length = 0;
        append_editor_text(&mut line, &mut length, "Ln ", columns);
        append_editor_number(&mut line, &mut length, cursor_line + 1, columns);
        append_editor_text(&mut line, &mut length, "/", columns);
        append_editor_number(&mut line, &mut length, total_lines, columns);
        append_editor_text(&mut line, &mut length, "  Col ", columns);
        append_editor_number(&mut line, &mut length, cursor_column + 1, columns);
        append_editor_text(&mut line, &mut length, "  |  ", columns);
        append_editor_number(&mut line, &mut length, text.len(), columns);
        append_editor_text(&mut line, &mut length, " bytes", columns);
        self.write_editor_row(footer_start, &line, columns);

        line.fill(b' ');
        length = 0;
        append_editor_text(
            &mut line,
            &mut length,
            if dirty { "Unsaved changes" } else { "Saved" },
            columns,
        );
        self.write_editor_row(rows - 1, &line, columns);

        let cursor_row = content_start + cursor_line.saturating_sub(first_line);
        let cursor_column = cursor_column
            .saturating_sub(horizontal_start)
            .min(columns - 1);
        let x = MARGIN + cursor_column * CHAR_WIDTH;
        let y = MARGIN + cursor_row * LINE_HEIGHT;
        let byte = text[cursor..]
            .chars()
            .next()
            .filter(|character| *character != '\n')
            .map(editor_display_byte)
            .unwrap_or(b' ');
        self.x = x;
        self.y = y;
        self.draw_cursor_overlay(x, y, byte);
    }

    fn wrap_if_needed(&mut self) {
        if self.x + CHAR_WIDTH + MARGIN >= self.info.width {
            self.new_line();
        }
    }

    fn clear_rows(&mut self, start_row: usize, count: usize) {
        let stride = self.info.stride;
        let offset = start_row * stride;
        self.back_buffer[offset..offset + count * stride].fill(0);
    }

    fn scroll_up(&mut self, rows: usize) {
        let stride = self.info.stride;
        let height = self.info.height;
        if rows == 0 {
            return;
        }
        if rows >= height {
            self.clear();
            return;
        }
        let src_offset = rows * stride;
        let count = (height - rows) * stride;

        self.back_buffer
            .copy_within(src_offset..src_offset + count, 0);
        self.clear_rows(height - rows, rows);
        if self.dirty.is_none() && !self.defer_flush
            && self.back_buffer.scanout.as_mut().is_some_and(|s| s.scroll(rows))
        {
            self.mark_dirty(0, height - rows, self.info.width, rows);
        } else {
            self.mark_dirty(0, 0, self.info.width, height);
        }
        if let Some((_, origin_y)) = self.input_origin.as_mut() {
            *origin_y = origin_y.saturating_sub(rows);
        }
        if let Some((_, cursor_y, _)) = self.cursor_overlay.as_mut() {
            *cursor_y = cursor_y.saturating_sub(rows);
        }
        for (_, cell_y) in &mut self.input_cells[..self.input_cell_count] {
            *cell_y = cell_y.saturating_sub(rows);
        }
    }

    pub fn write_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x >= self.info.width || y >= self.info.height {
            return;
        }
        let offset = y * self.info.stride + x * self.info.bytes_per_pixel;

        if self.info.bytes_per_pixel == 4 {
            let packed = if self.info.bgr {
                0xff00_0000 | u32::from(b) | (u32::from(g) << 8) | (u32::from(r) << 16)
            } else {
                0xff00_0000 | u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
            };
            unsafe {
                self.back_buffer
                    .as_mut_ptr()
                    .add(offset)
                    .cast::<u32>()
                    .write_unaligned(packed);
            }
        } else if self.info.bgr {
            self.back_buffer[offset] = b;
            self.back_buffer[offset + 1] = g;
            self.back_buffer[offset + 2] = r;
        } else {
            self.back_buffer[offset] = r;
            self.back_buffer[offset + 1] = g;
            self.back_buffer[offset + 2] = b;
        }
        self.mark_dirty(x, y, 1, 1);
    }

    fn blend_pixel(&mut self, x: usize, y: usize, color: (u8, u8, u8), coverage: u8) {
        if coverage == u8::MAX {
            self.write_pixel(x, y, color.0, color.1, color.2);
            return;
        }
        if x >= self.info.width || y >= self.info.height || coverage == 0 {
            return;
        }
        let offset = y * self.info.stride + x * self.info.bytes_per_pixel;
        let destination = if self.info.bgr {
            (
                self.back_buffer[offset + 2],
                self.back_buffer[offset + 1],
                self.back_buffer[offset],
            )
        } else {
            (
                self.back_buffer[offset],
                self.back_buffer[offset + 1],
                self.back_buffer[offset + 2],
            )
        };
        let coverage = u16::from(coverage);
        let inverse = u16::from(u8::MAX) - coverage;
        let blend = |foreground: u8, background: u8| {
            ((u16::from(foreground) * coverage + u16::from(background) * inverse + 127) / 255) as u8
        };
        self.write_pixel(
            x,
            y,
            blend(color.0, destination.0),
            blend(color.1, destination.1),
            blend(color.2, destination.2),
        );
    }

    pub fn fill_rect(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        color: (u8, u8, u8),
    ) {
        let start_x = x.min(self.info.width);
        let start_y = y.min(self.info.height);
        let end_x = x.saturating_add(width).min(self.info.width);
        let end_y = y.saturating_add(height).min(self.info.height);
        if start_x >= end_x || start_y >= end_y {
            return;
        }
        self.mark_dirty(
            start_x,
            start_y,
            end_x.saturating_sub(start_x),
            end_y.saturating_sub(start_y),
        );
        if self.info.bytes_per_pixel != 4 {
            for row in start_y..end_y {
                for column in start_x..end_x {
                    self.write_pixel(column, row, color.0, color.1, color.2);
                }
            }
            return;
        }
        let packed = if self.info.bgr {
            0xff00_0000
                | u32::from(color.2)
                | (u32::from(color.1) << 8)
                | (u32::from(color.0) << 16)
        } else {
            0xff00_0000
                | u32::from(color.0)
                | (u32::from(color.1) << 8)
                | (u32::from(color.2) << 16)
        };
        for row in start_y..end_y {
            let pixels = end_x - start_x;
            unsafe {
                let offset = row * self.info.stride + start_x * self.info.bytes_per_pixel;
                let row = self.back_buffer.as_mut_ptr().add(offset) as *mut u32;
                for column in 0..pixels {
                    row.add(column).write_unaligned(packed);
                }
            }
        }
    }

    fn set_pixel_order(&mut self, bgr: bool) {
        if self.info.bgr != bgr {
            // Preserve pixels already drawn by the boot console, or the last
            // desktop frame on fallback. Never convert on the hot path.
            for row in self.back_buffer.chunks_exact_mut(self.info.stride) {
                for pixel in row[..self.info.width * 4].chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }
            self.info.bgr = bgr;
        }
    }

    pub fn flush_rect(&mut self, x: usize, y: usize, width: usize, height: usize) {
        self.flush_rects(&[(x, y, width, height)]);
    }

    fn fallback_to_direct(&mut self) {
        self.back_buffer.direct = self.back_buffer.scanout.take().map(intel::Scanout::into_direct);
        let full = (0, 0, self.info.width, self.info.height);
        let mut dest = self.info.buffer;
        dest.copy_rect_from(&self.info, &self.back_buffer, full);
        finish_direct_copy();
    }

    fn flush_rects(&mut self, rects: &[(usize, usize, usize, usize)]) {
        if let Some(scanout) = &mut self.back_buffer.scanout {
            if !scanout.present(&self.back_buffer.ram, rects) {
                self.fallback_to_direct();
            }
            return;
        }
        let mut dest = self.info.buffer;
        let start = intel::stats::tsc();
        let mut copied = 0;
        for &rect in rects {
            dest.copy_rect_from(&self.info, &self.back_buffer, rect);
            let width = rect.2.min(self.info.width.saturating_sub(rect.0));
            let height = rect.3.min(self.info.height.saturating_sub(rect.1));
            copied += (width * height * self.info.bytes_per_pixel) as u64;
        }
        finish_direct_copy();
        if intel::single_buffer() {
            intel::stats::single(start, copied);
        }
    }
}

fn finish_direct_copy() {
    if crate::mm::framebuffer_wc_active() {
        unsafe { core::arch::x86_64::_mm_sfence() }
    } else {
        intel::finish_direct();
    }
}

// RAM to GOP only. Never read or merge pixels from the WC destination.
// SAFETY: dst must be writable for src.len() bytes and disjoint from src.
unsafe fn copy_gop_row(dst: *mut u8, src: &[u8]) {
    let head = dst.align_offset(8).min(src.len());
    let words = (src.len() - head) / 8;
    let tail = head + words * 8;
    unsafe {
        core::ptr::copy_nonoverlapping(src.as_ptr(), dst, head);
        core::arch::asm!("rep movsq",
            inout("rsi") src.as_ptr().add(head) => _,
            inout("rdi") dst.add(head) => _,
            inout("rcx") words => _,
            options(nostack, preserves_flags));
        core::ptr::copy_nonoverlapping(src.as_ptr().add(tail), dst.add(tail), src.len()-tail);
    }
}

impl FramebufferBuffer {
    pub(super) fn copy_rect_from(
        &mut self,
        info: &FramebufferInfo,
        pixels: &[u8],
        (x, y, width, height): (usize, usize, usize, usize),
    ) {
        let start_x = x.min(info.width);
        let start_y = y.min(info.height);
        let end_x = x.saturating_add(width).min(info.width);
        let end_y = y.saturating_add(height).min(info.height);
        if start_x >= end_x || start_y >= end_y {
            return;
        }
        let bytes = (end_x - start_x) * info.bytes_per_pixel;
        for row in start_y..end_y {
            let offset = row * info.stride + start_x * info.bytes_per_pixel;
            let source = &pixels[offset..offset + bytes];
            assert!(offset + bytes <= self.size);
            unsafe {
                let dst = self.ptr.as_ptr().add(offset);
                copy_gop_row(dst, source);
            }
        }
    }
}

impl FramebufferWriter {
    pub fn flush(&mut self) {
        self.flush_rect(0, 0, self.info.width, self.info.height);
    }

    fn mark_dirty(&mut self, x: usize, y: usize, width: usize, height: usize) {
        let end_x = x.saturating_add(width).min(self.info.width);
        let end_y = y.saturating_add(height).min(self.info.height);
        if x >= end_x || y >= end_y {
            return;
        }
        self.dirty = Some(match self.dirty {
            Some((old_x, old_y, old_end_x, old_end_y)) => (
                old_x.min(x),
                old_y.min(y),
                old_end_x.max(end_x),
                old_end_y.max(end_y),
            ),
            None => (x, y, end_x, end_y),
        });
    }

    pub fn flush_dirty(&mut self) {
        if let Some((x, y, end_x, end_y)) = self.dirty.take() {
            self.flush_rect(x, y, end_x.saturating_sub(x), end_y.saturating_sub(y));
        }
    }

    pub fn new_line(&mut self) {
        self.x = MARGIN;
        self.current_line_id = self.current_line_id.wrapping_add(1);
        self.ensure_history_line(self.current_line_id);
        if self.y + LINE_HEIGHT + MARGIN + LINE_HEIGHT > self.info.height {
            self.scroll_up(LINE_HEIGHT);
        } else {
            self.y += LINE_HEIGHT;
        }
    }

    pub fn draw_ascii_char(&mut self, c: u8) {
        let column = self.x.saturating_sub(MARGIN) / CHAR_WIDTH;
        let color =
            (u32::from(self.fg.0) << 16) | (u32::from(self.fg.1) << 8) | u32::from(self.fg.2);
        self.set_history_cell(self.current_line_id, column, c, color);
        let glyph = get_glyph_coverage(c);
        let (r, g, b) = self.fg;
        for row in 0..8 {
            for col in 0..GLYPH_WIDTH {
                let coverage = glyph[row * 8 + col];
                if coverage != 0 {
                    self.blend_pixel(self.x + col, self.y + row, (r, g, b), coverage);
                }
            }
        }
        self.x += CHAR_WIDTH;
    }

    fn ensure_history_line(&mut self, id: u64) {
        while self.history.back().is_none_or(|line| line.id < id) {
            let next_id = self.history.back().map_or(id, |line| line.id + 1);
            self.history.push_back(TerminalLine::new(next_id));
            if self.history.len() > SCROLLBACK_LINE_CAPACITY {
                self.history.pop_front();
            }
        }
    }

    fn set_history_cell(&mut self, id: u64, column: usize, byte: u8, color: u32) {
        if column >= SCROLLBACK_COLUMN_CAPACITY {
            return;
        }
        if let Some(line) = self.history.iter_mut().find(|line| line.id == id) {
            line.bytes[column] = byte;
            line.colors[column] = color;
        } else if id >= self.history.back().map_or(0, |line| line.id) {
            self.ensure_history_line(id);
            if let Some(line) = self.history.back_mut().filter(|line| line.id == id) {
                line.bytes[column] = byte;
                line.colors[column] = color;
            }
        }
    }

    fn trim_history_after(&mut self, id: u64) {
        while self.history.back().is_some_and(|line| line.id > id) {
            self.history.pop_back();
        }
    }

    fn visible_rows(&self) -> usize {
        self.info
            .height
            .saturating_sub(2 * MARGIN)
            .checked_div(LINE_HEIGHT)
            .unwrap_or(0)
    }

    fn scrollback_page(&mut self, up: bool) {
        let oldest = self
            .history
            .front()
            .map_or(self.current_line_id, |line| line.id);
        let available = self.current_line_id.saturating_sub(oldest) as usize;
        let page = (self.visible_rows() / 2).max(1);
        if up {
            self.scrollback_offset = self.scrollback_offset.saturating_add(page).min(available);
        } else {
            self.scrollback_offset = self.scrollback_offset.saturating_sub(page);
        }
        self.render_history_view();
    }

    fn render_history_view(&mut self) {
        let total_size = self.info.stride * self.info.height;
        self.back_buffer[..total_size].fill(0);
        let rows = self.visible_rows();
        if rows == 0 {
            return;
        }
        let viewing_history = self.scrollback_offset != 0;
        let content_rows = rows.saturating_sub(usize::from(viewing_history));
        let current_screen_row = self.y.saturating_sub(MARGIN) / LINE_HEIGHT;
        let bottom_row = if viewing_history {
            rows.saturating_sub(2)
        } else {
            current_screen_row.min(rows - 1)
        };
        let oldest = self
            .history
            .front()
            .map_or(self.current_line_id, |line| line.id);
        let end_id = self
            .current_line_id
            .saturating_sub(self.scrollback_offset as u64)
            .max(oldest);
        let visible_count = content_rows.min(bottom_row + 1);
        let first_id = end_id
            .saturating_sub(visible_count.saturating_sub(1) as u64)
            .max(oldest);
        for line_id in first_id..=end_id {
            let screen_row = bottom_row.saturating_sub((end_id - line_id) as usize);
            let Some(line) = self.history.iter().find(|line| line.id == line_id).copied() else {
                continue;
            };
            for column in 0..self.info.width.saturating_sub(2 * MARGIN) / CHAR_WIDTH {
                if column >= SCROLLBACK_COLUMN_CAPACITY {
                    break;
                }
                let byte = line.bytes[column];
                let color = line.colors[column];
                if byte != b' ' {
                    let color = (
                        ((color >> 16) & 0xff) as u8,
                        ((color >> 8) & 0xff) as u8,
                        (color & 0xff) as u8,
                    );
                    self.draw_character_with_color(
                        MARGIN + column * CHAR_WIDTH,
                        MARGIN + screen_row * LINE_HEIGHT,
                        byte,
                        color,
                    );
                }
            }
        }
        if viewing_history {
            let status = b"SCROLLBACK PgUp/PgDn | Esc: live";
            let y = MARGIN + (rows - 1) * LINE_HEIGHT;
            for (column, byte) in status.iter().copied().enumerate() {
                if MARGIN + column * CHAR_WIDTH + CHAR_WIDTH > self.info.width {
                    break;
                }
                self.draw_character_with_color(MARGIN + column * CHAR_WIDTH, y, byte, self.fg);
            }
        }
    }
}

impl fmt::Write for FramebufferWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            match byte {
                b'\n' => self.new_line(),
                b'\r' => {}
                byte => {
                    self.wrap_if_needed();
                    self.draw_ascii_char(byte);
                }
            }
        }
        if self.scrollback_offset != 0 {
            self.render_history_view();
        }
        Ok(())
    }
}

fn editor_display_byte(character: char) -> u8 {
    if character.is_ascii_graphic() || character == ' ' {
        character as u8
    } else {
        b'?'
    }
}

fn append_editor_text(
    line: &mut [u8; EDITOR_MAX_COLUMNS],
    length: &mut usize,
    text: &str,
    limit: usize,
) {
    for character in text.chars() {
        if *length >= limit {
            break;
        }
        line[*length] = editor_display_byte(character);
        *length += 1;
    }
}

fn append_editor_number(
    line: &mut [u8; EDITOR_MAX_COLUMNS],
    length: &mut usize,
    mut number: usize,
    limit: usize,
) {
    let mut digits = [0; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (number % 10) as u8;
        count += 1;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    while count > 0 && *length < limit {
        count -= 1;
        line[*length] = digits[count];
        *length += 1;
    }
}

// Global writer and macros

static WRITER: Once<Mutex<FramebufferWriter>> = Once::new();
// The boot mode stays fixed even when the scanout backend changes. Input
// handlers must not wait on a full frame copy just to clamp a coordinate.
static DIMENSIONS: Once<(usize, usize)> = Once::new();

pub fn init(info: FramebufferInfo) {
    WRITER.call_once(|| {
        let writer = FramebufferWriter::new(info);
        DIMENSIONS.call_once(|| (writer.info.width, writer.info.height));
        Mutex::new(writer)
    });
}

pub(crate) fn display_memory() -> Option<(usize, usize, usize, usize)> {
    let writer = WRITER.get()?.lock();
    let info = &writer.info;
    let count = if writer.back_buffer.scanout.is_some() { 2 } else { 1 };
    Some((info.width, info.height, info.stride * info.height * count, count))
}

pub fn enable_intel(boot: &BootInfo) {
    if let Some(writer) = WRITER.get() {
        let mut writer = writer.lock();
        if intel::is_initialized() {
            return;
        }
        let previous = writer.info.bgr;
        let result = intel::initialize(&mut writer.info, boot);
        let firmware_bgr = writer.info.bgr;
        writer.info.bgr = previous;
        writer.set_pixel_order(result.is_err() && firmware_bgr);
        let result = match result {
            Ok(intel::Output::Flipping(display)) => display.start(&writer.back_buffer.ram),
            other => other,
        };
        match result {
            Ok(intel::Output::Flipping(display)) => {
                writer.back_buffer.scanout = Some(display);
                drop(writer);
                crate::gop_println!("Intel: two pinned RGBX surfaces, cached desktop buffer");
            }
            Ok(intel::Output::Existing(reason, direct)) => {
                let capacity = direct.as_ref().map(|d| d.capacity(writer.info.height * writer.info.stride));
                writer.back_buffer.direct = direct;
                writer.flush();
                drop(writer);
                crate::serial_println!("[GPU] Intel single-buffer RGBX verified, page flips unavailable: {}", reason);
                crate::gop_println!("Intel: page flips unavailable - {}", reason);
                if let Some((largest, pages)) = capacity {
                    crate::gop_println!("GGTT pages: largest aligned={} per RGBX frame={}", largest, pages);
                }
            }
            Err(reason) => {
                writer.set_pixel_order(firmware_bgr);
                // Printing through GOP re-enters the writer lock.
                drop(writer);
                crate::serial_println!("[GPU] Intel probe: {}", reason);
                crate::gop_println!("Intel: {}", reason);
            }
        }
    }
}

/// Finish the last submitted frame while the shutdown renderer owns the canvas.
pub(crate) fn finish_shutdown_frame() {
    if !intel::needs_service() {
        return;
    }
    if let Some(writer) = WRITER.get() {
        let mut writer = writer.lock();
        let back = &mut writer.back_buffer;
        if let Some(scanout) = &mut back.scanout
            && !scanout.drain_for_shutdown(&back.ram)
        {
            writer.fallback_to_direct();
        }
    }
}

/// GUI service context only. A pending frame must retire even when the
/// compositor is idle, and never while a deferred paint is incomplete.
pub(crate) fn service_intel() {
    let dump = intel::stats::take_request();
    if !dump && !intel::needs_service() {
        return;
    }
    if let Some(writer) = WRITER.get() {
        // All idle CPUs service flips. One writer is enough, and another
        // service pass will retry as long as a flip is pending.
        let Some(mut writer) = writer.try_lock() else {
            if dump {
                intel::stats::request_dump();
            }
            return;
        };
        if !writer.defer_flush && writer.back_buffer.scanout.is_some() {
            writer.flush_rects(&[]);
        }
        if dump {
            if let Some(scanout) = &writer.back_buffer.scanout {
                scanout.dump();
            } else if let Some(direct) = &writer.back_buffer.direct {
                direct.dump();
            }
            drop(writer);
            intel::stats::dump();
            crate::drivers::input::elan_i2c::dump_stats();
        }
    }
}

pub(crate) fn configure_pointer(width: usize, rows: &[u16], color: (u8, u8, u8)) {
    if let Some(writer) = WRITER.get() {
        if let Some(pointer) = writer.lock().back_buffer.pointer() {
            pointer.configure(width, rows, color);
        } else if intel::is_initialized() {
            crate::serial_println!("[GPU] Intel cursor plane unavailable, using software cursor");
        }
    }
}

/// Returns true when the cursor plane handles this position, including hide.
pub(crate) fn move_pointer(x: i32, y: i32) -> bool {
    WRITER.get().is_some_and(|writer| {
        writer.lock().back_buffer.pointer().is_some_and(|pointer| pointer.move_to(x, y))
    })
}

/// Input must never spin waiting for a scanout copy. The pending GUI
/// frame will retry the latest position if the device is busy.
pub(crate) fn try_move_pointer(x: i32, y: i32) -> bool {
    WRITER.get().and_then(|writer| writer.try_lock()).is_some_and(|mut writer| {
        writer.back_buffer.pointer().is_some_and(|pointer| pointer.move_to(x, y))
    })
}

pub fn is_initialized() -> bool {
    WRITER.get().is_some()
}

pub fn dimensions() -> Option<(usize, usize)> {
    DIMENSIONS.get().copied()
}

pub fn clear() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.clear();
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn backspace() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.backspace();
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn begin_input_line() {
    if let Some(owner) = current_terminal_owner()
        && crate::gui::begin_terminal_input(owner)
    {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.begin_input_line();
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn finish_input_line() {
    if let Some(owner) = current_terminal_owner()
        && crate::gui::finish_terminal_input(owner)
    {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.finish_input_line();
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn redraw_input_line(bytes: &[u8], cursor: usize) {
    if let Some(owner) = current_terminal_owner()
        && crate::gui::redraw_terminal_input(owner, bytes, cursor)
    {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.redraw_input_line(bytes, cursor.min(bytes.len()));
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn scrollback_page_up() {
    if current_terminal_owner().is_some() {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().scrollback_page(true);
        }
    });
}

pub fn scrollback_page_down() {
    if current_terminal_owner().is_some() {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().scrollback_page(false);
        }
    });
}

pub fn scrollback_to_bottom() -> bool {
    if current_terminal_owner().is_some() {
        return false;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            if writer.scrollback_offset == 0 {
                return false;
            }
            writer.scrollback_offset = 0;
            writer.render_history_view();
            return true;
        }
        false
    })
}

pub fn is_scrollback_active() -> bool {
    if current_terminal_owner().is_some() {
        return false;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        WRITER
            .get()
            .is_some_and(|writer| writer.lock().scrollback_offset != 0)
    })
}

pub fn render_editor(name: &str, text: &str, cursor: usize, dirty: bool) {
    if let Some(owner) = current_terminal_owner()
        && crate::gui::render_terminal_editor(
            owner,
            name.as_bytes(),
            text.as_bytes(),
            cursor,
            dirty,
        )
    {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().render_editor(name, text, cursor, dirty);
        }
    });
}

fn current_terminal_owner() -> Option<u64> {
    let owner = crate::tasking::scheduler::current_task_id()?.get();
    crate::gui::has_terminal(owner).then_some(owner)
}

pub fn finish_editor() {
    if let Some(owner) = current_terminal_owner()
        && crate::gui::clear_terminal(owner)
    {
        return;
    }
    clear();
}

pub fn set_color(r: u8, g: u8, b: u8) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().set_color(r, g, b);
        }
    });
}

pub fn draw_rect(x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8)) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.fill_rect(x, y, width, height, color);
            if !writer.defer_flush {
                writer.flush_rect(x, y, width, height);
            }
        }
    });
}

pub fn xor_rect(x: usize, y: usize, width: usize, height: usize, color: (u8, u8, u8)) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            let end_y = y.saturating_add(height).min(writer.info.height);
            let end_x = x.saturating_add(width).min(writer.info.width);
            for row in y.min(end_y)..end_y {
                for column in x.min(end_x)..end_x {
                    let offset = row * writer.info.stride + column * writer.info.bytes_per_pixel;
                    let bgr = writer.info.bgr;
                    if writer.info.bytes_per_pixel == 4 {
                        let packed = if bgr {
                            u32::from(color.2)
                                | (u32::from(color.1) << 8)
                                | (u32::from(color.0) << 16)
                        } else {
                            u32::from(color.0)
                                | (u32::from(color.1) << 8)
                                | (u32::from(color.2) << 16)
                        };
                        unsafe {
                            let pixel = writer.back_buffer.as_mut_ptr().add(offset).cast::<u32>();
                            let current = pixel.read_unaligned();
                            pixel.write_unaligned(current ^ packed);
                        }
                    }
                }
            }
            if !writer.defer_flush {
                writer.flush_rect(x, y, width, height);
            }
        }
    });
}

pub fn draw_bitmap(x: usize, y: usize, width: usize, rows: &[u16], color: (u8, u8, u8)) {
    if width == 0 || width > u16::BITS as usize || rows.is_empty() {
        return;
    }

    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            let end_x = x.saturating_add(width).min(writer.info.width);
            let end_y = y.saturating_add(rows.len()).min(writer.info.height);
            let start_x = x.min(end_x);
            let start_y = y.min(end_y);

            for row in start_y..end_y {
                let mask = rows[row - y];
                for column in start_x..end_x {
                    if mask & (1 << (width - 1 - (column - x))) == 0 {
                        continue;
                    }
                    writer.write_pixel(column, row, color.0, color.1, color.2);
                }
            }

            if !writer.defer_flush {
                writer.flush_rect(x, y, width, rows.len());
            }
        }
    });
}

pub fn draw_text(x: usize, y: usize, text: &[u8], color: (u8, u8, u8)) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            for (index, byte) in text.iter().copied().enumerate() {
                let glyph = get_glyph_coverage(byte);
                let origin_x = x.saturating_add(index.saturating_mul(CHAR_WIDTH));
                for row in 0..8 {
                    for column in 0..GLYPH_WIDTH {
                        let coverage = glyph[row * 8 + column];
                        if coverage != 0 {
                            writer.blend_pixel(origin_x + column, y + row, color, coverage);
                        }
                    }
                }
            }
            if !writer.defer_flush {
                writer.flush_rect(x, y, text.len().saturating_mul(CHAR_WIDTH), 8);
            }
        }
    });
}

pub fn snapshot_rect(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> Option<(usize, usize, Vec<u8>)> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let writer = WRITER.get()?;
        let writer = writer.lock();
        let start_x = x.min(writer.info.width);
        let start_y = y.min(writer.info.height);
        let end_x = x.saturating_add(width).min(writer.info.width);
        let end_y = y.saturating_add(height).min(writer.info.height);
        if start_x >= end_x || start_y >= end_y {
            return None;
        }
        let row_bytes = end_x
            .saturating_sub(start_x)
            .checked_mul(writer.info.bytes_per_pixel)?;
        let snapshot_size = row_bytes.checked_mul(end_y.saturating_sub(start_y))?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(snapshot_size).ok()?;
        pixels.resize(snapshot_size, 0);
        for row in 0..end_y.saturating_sub(start_y) {
            let source_offset =
                (start_y + row) * writer.info.stride + start_x * writer.info.bytes_per_pixel;
            let destination_offset = row * row_bytes;
            pixels[destination_offset..destination_offset + row_bytes]
                .copy_from_slice(&writer.back_buffer[source_offset..source_offset + row_bytes]);
        }
        Some((end_x - start_x, end_y - start_y, pixels))
    })
}

pub fn copy_bgra_rect_to(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    destination: &mut [u8],
    destination_width: usize,
) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let Some(writer) = WRITER.get() else {
            return false;
        };
        let writer = writer.lock();
        if writer.info.bytes_per_pixel != 4 {
            return false;
        }
        let start_x = x.min(writer.info.width);
        let start_y = y.min(writer.info.height);
        let end_x = x.saturating_add(width).min(writer.info.width);
        let end_y = y.saturating_add(height).min(writer.info.height);
        if start_x >= end_x
            || start_y >= end_y
            || end_x > destination_width
            || end_y
                .checked_mul(destination_width)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_none_or(|required| required > destination.len())
        {
            return false;
        }

        let Some(row_bytes) = (end_x - start_x).checked_mul(4) else {
            return false;
        };
        let bgr = writer.info.bgr;
        for row in start_y..end_y {
            let source = row * writer.info.stride + start_x * 4;
            let target = (row * destination_width + start_x) * 4;
            let source_row = &writer.back_buffer[source..source + row_bytes];
            let destination_row = &mut destination[target..target + row_bytes];
            destination_row.copy_from_slice(source_row);
            for pixel in destination_row.chunks_exact_mut(4) {
                if !bgr {
                    pixel.swap(0, 2);
                }
                pixel[3] = 0xff;
            }
        }
        true
    })
}

pub fn blit_rect(x: usize, y: usize, width: usize, height: usize, pixels: &[u8]) -> bool {
    blit_snapshot_rect(x, y, 0, 0, width, height, width, height, pixels)
}

pub fn blit_snapshot_rect(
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
    x86_64::instructions::interrupts::without_interrupts(|| {
        let Some(writer) = WRITER.get() else {
            return false;
        };
        let mut writer = writer.lock();
        let start_x = x.min(writer.info.width);
        let start_y = y.min(writer.info.height);
        let end_x = x.saturating_add(width).min(writer.info.width);
        let end_y = y.saturating_add(height).min(writer.info.height);
        if start_x >= end_x || start_y >= end_y {
            return false;
        }
        let copied_width = end_x.saturating_sub(start_x);
        let copied_height = end_y.saturating_sub(start_y);
        if source_x.saturating_add(copied_width) > source_width
            || source_y.saturating_add(copied_height) > source_height
        {
            return false;
        }
        let Some(source_stride) = source_width.checked_mul(writer.info.bytes_per_pixel) else {
            return false;
        };
        let Some(required_size) = source_stride.checked_mul(source_height) else {
            return false;
        };
        if pixels.len() < required_size {
            return false;
        }
        let copied_row_bytes = copied_width * writer.info.bytes_per_pixel;
        for row in 0..copied_height {
            let source_offset =
                (source_y + row) * source_stride + source_x * writer.info.bytes_per_pixel;
            let destination_offset =
                (start_y + row) * writer.info.stride + start_x * writer.info.bytes_per_pixel;
            writer.back_buffer[destination_offset..destination_offset + copied_row_bytes]
                .copy_from_slice(&pixels[source_offset..source_offset + copied_row_bytes]);
        }
        writer.mark_dirty(start_x, start_y, copied_width, copied_height);
        if !writer.defer_flush {
            writer.flush_rect(start_x, start_y, copied_width, copied_height);
        }
        true
    })
}

/// Copies an RGBA surface region into the framebuffer back buffer.
///
/// `source_x`/`source_y` address the region inside the source surface; the
/// destination is clipped to the framebuffer. RGBA is deliberately the
/// compositor's stable pixel format, independent of GOP RGB/BGR ordering.
pub fn blit_rgba_snapshot_rect(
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
    x86_64::instructions::interrupts::without_interrupts(|| {
        let Some(writer) = WRITER.get() else {
            return false;
        };
        let mut writer = writer.lock();
        if writer.info.bytes_per_pixel != 4 {
            return false;
        }

        let start_x = x.min(writer.info.width);
        let start_y = y.min(writer.info.height);
        let end_x = x.saturating_add(width).min(writer.info.width);
        let end_y = y.saturating_add(height).min(writer.info.height);
        if start_x >= end_x || start_y >= end_y {
            return false;
        }

        let copied_width = end_x - start_x;
        let copied_height = end_y - start_y;
        if source_x
            .checked_add(copied_width)
            .is_none_or(|end| end > source_width)
            || source_y
                .checked_add(copied_height)
                .is_none_or(|end| end > source_height)
        {
            return false;
        }
        let Some(source_stride) = source_width.checked_mul(4) else {
            return false;
        };
        let Some(required_size) = source_stride.checked_mul(source_height) else {
            return false;
        };
        if pixels.len() < required_size {
            return false;
        }

        let bgr = writer.info.bgr;
        for row in 0..copied_height {
            let source_row_start = (source_y + row) * source_stride + source_x * 4;
            let destination_row_start = (start_y + row) * writer.info.stride + start_x * 4;
            let source_row = &pixels[source_row_start..source_row_start + copied_width * 4];
            let destination_row = &mut writer.back_buffer
                [destination_row_start..destination_row_start + copied_width * 4];
            let mut column = 0;
            while column < copied_width {
                let offset = column * 4;
                let alpha = source_row[offset + 3];
                if alpha == 0 {
                    column += 1;
                    continue;
                }
                if alpha == 0xff {
                    let run_start = column;
                    column += 1;
                    while column < copied_width && source_row[column * 4 + 3] == 0xff {
                        column += 1;
                    }
                    let start = run_start * 4;
                    let end = column * 4;
                    let opaque_source = &source_row[start..end];
                    let opaque_destination = &mut destination_row[start..end];
                    opaque_destination.copy_from_slice(opaque_source);
                    if bgr {
                        for pixel in opaque_destination.chunks_exact_mut(4) {
                            pixel.swap(0, 2);
                        }
                    }
                    continue;
                }

                let red = u16::from(source_row[offset]);
                let green = u16::from(source_row[offset + 1]);
                let blue = u16::from(source_row[offset + 2]);
                let alpha = u16::from(alpha);
                let inverse = 255 - alpha;
                let destination = &mut destination_row[offset..offset + 4];
                let (old_red, old_green, old_blue) = if bgr {
                    (
                        u16::from(destination[2]),
                        u16::from(destination[1]),
                        u16::from(destination[0]),
                    )
                } else {
                    (
                        u16::from(destination[0]),
                        u16::from(destination[1]),
                        u16::from(destination[2]),
                    )
                };
                let out_red = ((red * alpha + old_red * inverse) / 255) as u8;
                let out_green = ((green * alpha + old_green * inverse) / 255) as u8;
                let out_blue = ((blue * alpha + old_blue * inverse) / 255) as u8;
                if bgr {
                    destination[0] = out_blue;
                    destination[1] = out_green;
                    destination[2] = out_red;
                } else {
                    destination[0] = out_red;
                    destination[1] = out_green;
                    destination[2] = out_blue;
                }
                destination[3] = 0xff;
                column += 1;
            }
        }

        writer.mark_dirty(start_x, start_y, copied_width, copied_height);
        if !writer.defer_flush {
            writer.flush_rect(start_x, start_y, copied_width, copied_height);
        }
        true
    })
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            use core::fmt::Write;
            let mut writer = writer.lock();
            writer.write_fmt(args).ok();
            if !writer.defer_flush {
                writer.flush_dirty();
            }
        }
    });
}

pub fn begin_frame() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().defer_flush = true;
        }
    });
}

/// Lend an RGBX target to the compositor under the writer lock. Single-buffer
/// Intel uses the RAM shadow so blending never reads the write-combined BAR.
/// The callback must only paint pixels and must not re-enter this driver.
pub(crate) fn paint_scanout(
    width: usize,
    height: usize,
    replace_all: bool,
    paint: impl FnOnce(&mut [u8], usize),
) -> bool {
    let Some(writer) = WRITER.get() else {
        return false;
    };
    let mut writer = writer.lock();
    if !writer.defer_flush
        || writer.info.bgr
        || (width, height) != (writer.info.width, writer.info.height)
    {
        return false;
    }
    let stride = writer.info.stride;
    if writer.back_buffer.scanout.is_none() && !intel::single_buffer() {
        return false;
    }
    let start = intel::stats::tsc();
    paint(&mut writer.back_buffer.ram, stride);
    intel::stats::draw(start);
    // Partial desktop updates supply exact damage to end_frame_with_rects.
    if replace_all {
        writer.mark_dirty(0, 0, width, height);
    }
    true
}

pub fn end_frame() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.defer_flush = false;
            writer.flush_dirty();
        }
    });
}

/// Ends a deferred frame without copying the back buffer to GOP memory.
///
/// VirtIO presentation reads the back buffer directly, so the GOP mapping
/// should not be flushed when VirtIO is the active output.
pub fn discard_pending_flush() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.defer_flush = false;
            writer.dirty = None;
        }
    });
}

pub fn end_frame_with_rect(x: usize, y: usize, width: usize, height: usize) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.defer_flush = false;
            writer.dirty = None;
            writer.flush_rect(x, y, width, height);
        }
    });
}

/// Ends a deferred frame by flushing only the supplied damage rectangles.
///
/// This is intended for compositor updates where the changed regions may be
/// disjoint; it avoids turning them into one large bounding rectangle.
pub fn end_frame_with_rects(rects: &[(usize, usize, usize, usize)]) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            writer.defer_flush = false;
            writer.dirty = None;
            writer.flush_rects(rects);
        }
    });
}

/// Flushes an opaque rectangle from a RAM RGBA surface into the framebuffer
/// back buffer under a single lock acquisition.
///
/// The destination rectangle is clipped once against the framebuffer bounds and
/// the source rectangle against the source surface bounds. Rows are copied as
/// contiguous spans using the framebuffer pitch (`info.stride`), never assuming
/// tightly packed rows. When the framebuffer expects BGR ordering, each row is
/// swizzled through a stack-allocated normal-RAM buffer before being written.
pub fn flush_opaque_rect(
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
    x86_64::instructions::interrupts::without_interrupts(|| {
        let Some(writer) = WRITER.get() else {
            return false;
        };
        let mut writer = writer.lock();
        if writer.info.bytes_per_pixel != 4 {
            return false;
        }

        let start_x = x.min(writer.info.width);
        let start_y = y.min(writer.info.height);
        let end_x = x.saturating_add(width).min(writer.info.width);
        let end_y = y.saturating_add(height).min(writer.info.height);
        if start_x >= end_x || start_y >= end_y {
            return false;
        }

        let copied_width = end_x - start_x;
        let copied_height = end_y - start_y;
        if source_x
            .checked_add(copied_width)
            .is_none_or(|end| end > source_width)
            || source_y
                .checked_add(copied_height)
                .is_none_or(|end| end > source_height)
        {
            return false;
        }

        let Some(source_stride) = source_width.checked_mul(4) else {
            return false;
        };
        let Some(required_size) = source_stride.checked_mul(source_height) else {
            return false;
        };
        if pixels.len() < required_size {
            return false;
        }

        let Some(row_bytes) = copied_width.checked_mul(4) else {
            return false;
        };
        let Some(required_back_buffer_size) = writer.info.stride.checked_mul(writer.info.height)
        else {
            return false;
        };
        if writer.back_buffer.len() < required_back_buffer_size {
            return false;
        }

        let bgr = writer.info.bgr;
        let mmio_start = writer.info.buffer.addr();
        let mmio_size = writer.info.buffer.size();
        let source_base = pixels.as_ptr() as usize;
        let destination_base = writer.back_buffer.as_ptr() as usize;

        for row in 0..copied_height {
            let Some(source_row_start) = (source_y + row)
                .checked_mul(source_stride)
                .and_then(|offset| offset.checked_add(source_x.checked_mul(4)?))
            else {
                return false;
            };
            let Some(destination_row_start) = (start_y + row)
                .checked_mul(writer.info.stride)
                .and_then(|offset| offset.checked_add(start_x.checked_mul(4)?))
            else {
                return false;
            };
            let Some(source_row_end) = source_row_start.checked_add(row_bytes) else {
                return false;
            };
            let Some(destination_row_end) = destination_row_start.checked_add(row_bytes) else {
                return false;
            };
            if source_row_end > pixels.len() || destination_row_end > writer.back_buffer.len() {
                return false;
            }

            let Some(source_address) = source_base.checked_add(source_row_start) else {
                return false;
            };
            let Some(destination_address) = destination_base.checked_add(destination_row_start)
            else {
                return false;
            };
            if ranges_overlap(source_address, row_bytes, mmio_start, mmio_size)
                || ranges_overlap(source_address, row_bytes, destination_address, row_bytes)
            {
                return false;
            }

            if bgr {
                let mut row_buffer = [0u8; 256];
                let mut offset = 0;
                while offset < row_bytes {
                    let chunk = (row_bytes - offset).min(row_buffer.len());
                    let source_chunk =
                        &pixels[source_row_start + offset..source_row_start + offset + chunk];
                    for (dst, src) in row_buffer[..chunk]
                        .chunks_exact_mut(4)
                        .zip(source_chunk.chunks_exact(4))
                    {
                        dst[0] = src[2];
                        dst[1] = src[1];
                        dst[2] = src[0];
                        dst[3] = src[3];
                    }
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            row_buffer.as_ptr(),
                            writer
                                .back_buffer
                                .as_mut_ptr()
                                .add(destination_row_start + offset),
                            chunk,
                        );
                    }
                    offset += chunk;
                }
            } else {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        pixels.as_ptr().add(source_row_start),
                        writer.back_buffer.as_mut_ptr().add(destination_row_start),
                        row_bytes,
                    );
                }
            }
        }

        writer.mark_dirty(start_x, start_y, copied_width, copied_height);
        if !writer.defer_flush {
            writer.flush_rect(start_x, start_y, copied_width, copied_height);
        }
        true
    })
}

fn ranges_overlap(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    if a_len == 0 || b_len == 0 {
        return false;
    }
    let Some(a_end) = a_start.checked_add(a_len) else {
        return true;
    };
    let Some(b_end) = b_start.checked_add(b_len) else {
        return true;
    };
    a_start < b_end && b_start < a_end
}

/// Flushes a single opaque scanline from a RAM buffer to the framebuffer back buffer.
/// This is a fast path for the compositor's fully-opaque output surface.
/// `source` must be exactly `width * 4` bytes (RGBA, alpha=0xff).
pub fn flush_opaque_scanline(
    x: usize,
    y: usize,
    width: usize,
    source: &[u8],
) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let Some(writer) = WRITER.get() else {
            return false;
        };
        let mut writer = writer.lock();
        if writer.info.bytes_per_pixel != 4 {
            return false;
        }
        if y >= writer.info.height || x >= writer.info.width {
            return false;
        }
        let end_x = x.saturating_add(width).min(writer.info.width);
        let copied_width = end_x - x;
        if copied_width == 0 {
            return false;
        }
        if source.len() < copied_width * 4 {
            return false;
        }
        let bgr = writer.info.bgr;
        let destination_row_start = y * writer.info.stride + x * 4;
        let destination_row = &mut writer.back_buffer
            [destination_row_start..destination_row_start + copied_width * 4];
        let source_row = &source[..copied_width * 4];
        if bgr {
            // Convert RGBA -> BGRA in-place while copying
            for (dst, src) in destination_row.chunks_exact_mut(4).zip(source_row.chunks_exact(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
        } else {
            // Direct copy for RGB framebuffers
            destination_row.copy_from_slice(source_row);
        }
        true
    })
}

pub fn flush_rect(x: usize, y: usize, width: usize, height: usize) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            writer.lock().flush_rect(x, y, width, height);
        }
    });
}

/// Render a byte-oriented console write without first treating user data as a
/// NUL-terminated string or constructing a UTF-8 string from it.
pub fn write_bytes(bytes: &[u8]) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(writer) = WRITER.get() {
            let mut writer = writer.lock();
            for byte in bytes.iter().copied() {
                match byte {
                    b'\n' => writer.new_line(),
                    b'\r' => {}
                    byte => {
                        writer.wrap_if_needed();
                        writer.draw_ascii_char(byte);
                    }
                }
            }
            if writer.scrollback_offset != 0 {
                writer.render_history_view();
            }
        }
    });
}

#[macro_export]
macro_rules! gop_print {
    ($($arg:tt)*) => ($crate::console::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! gop_println {
    () => ($crate::gop_print!("\n"));
    ($($arg:tt)*) => ($crate::gop_print!("{}\n", format_args!($($arg)*)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt::Write;

    const TEST_WIDTH: usize = 640;
    const TEST_HEIGHT: usize = 480;
    const TEST_STRIDE: usize = TEST_WIDTH * 4;

    static mut TEST_BUFFER: [u8; TEST_STRIDE * TEST_HEIGHT] = [0; TEST_STRIDE * TEST_HEIGHT];

    #[test_case]
    fn gop_copy_keeps_unaligned_edges_and_padding_intact() {
        let src = [0x5a; 97];
        for offset in 0..8 {
            for n in 0..=96 {
                let mut dst = [0xa5; 112];
                unsafe { copy_gop_row(dst.as_mut_ptr().add(offset), &src[1..1+n]) };
                assert!(dst[..offset].iter().all(|&b| b == 0xa5));
                assert_eq!(&dst[offset..offset+n], &src[1..1+n]);
                assert!(dst[offset+n..].iter().all(|&b| b == 0xa5));
            }
        }
    }

    fn init_test_framebuffer() {
        let buffer = unsafe {
            FramebufferBuffer::new(
                core::ptr::addr_of_mut!(TEST_BUFFER).cast::<u8>(),
                TEST_STRIDE * TEST_HEIGHT,
            )
            .expect("test framebuffer pointer must not be null")
        };

        init(FramebufferInfo {
            buffer,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            stride: TEST_STRIDE,
            bytes_per_pixel: 4,
            bgr: false,
        });
    }

    fn reset_writer() {
        WRITER
            .get()
            .expect("test framebuffer must be initialized")
            .lock()
            .clear();
    }

    #[test_case]
    fn intel_pixel_order_round_trip_preserves_console_and_padding() {
        let mut bytes = [0u8; 16];
        let buffer = unsafe { FramebufferBuffer::new(bytes.as_mut_ptr(), bytes.len()) }.unwrap();
        let mut writer = FramebufferWriter::new(FramebufferInfo {
            buffer, width: 1, height: 2, stride: 8, bytes_per_pixel: 4, bgr: true,
        });
        writer.write_pixel(0, 0, 1, 2, 3);
        writer.back_buffer[4..8].copy_from_slice(&[5, 6, 7, 8]);
        writer.set_pixel_order(false);
        writer.set_pixel_order(false);
        assert_eq!(&writer.back_buffer[..8], &[1, 2, 3, 255, 5, 6, 7, 8]);
        writer.write_pixel(0, 1, 33, 22, 11);
        writer.set_pixel_order(true);
        assert_eq!(&writer.back_buffer[..12], &[3, 2, 1, 255, 5, 6, 7, 8, 11, 22, 33, 255]);
    }

    #[test_case]
    fn cached_rectangles_round_trip_through_the_back_buffer() {
        init_test_framebuffer();
        reset_writer();
        draw_rect(12, 14, 3, 2, (12, 34, 56));
        let (width, height, pixels) =
            snapshot_rect(12, 14, 3, 2).expect("visible rectangle should be captured");
        assert_eq!((width, height), (3, 2));
        draw_rect(24, 28, width, height, (0, 0, 0));
        begin_frame();
        assert!(blit_rect(24, 28, width, height, &pixels));
        end_frame();

        let writer = WRITER.get().unwrap().lock();
        let source_offset = 14 * writer.info.stride + 12 * writer.info.bytes_per_pixel;
        let destination_offset = 28 * writer.info.stride + 24 * writer.info.bytes_per_pixel;
        let row_bytes = width * writer.info.bytes_per_pixel;
        for row in 0..height {
            let source = source_offset + row * writer.info.stride;
            let destination = destination_offset + row * writer.info.stride;
            assert_eq!(
                &writer.back_buffer[source..source + row_bytes],
                &writer.back_buffer[destination..destination + row_bytes]
            );
        }
        drop(writer);

        begin_frame();
        assert!(blit_snapshot_rect(
            32, 40, 1, 1, 2, 1, width, height, &pixels
        ));
        end_frame();

        let writer = WRITER.get().unwrap().lock();
        let destination = 40 * writer.info.stride + 32 * writer.info.bytes_per_pixel;
        let source = (width + 1) * writer.info.bytes_per_pixel;
        assert_eq!(
            &writer.back_buffer[destination..destination + 2 * writer.info.bytes_per_pixel],
            &pixels[source..source + 2 * writer.info.bytes_per_pixel]
        );
    }

    #[test_case]
    fn bgra_copy_preserves_pixel_channels_and_rejects_out_of_bounds_targets() {
        init_test_framebuffer();
        reset_writer();
        draw_rect(10, 20, 2, 2, (0x12, 0x34, 0x56));
        let mut destination = alloc::vec![0; 22 * TEST_WIDTH * 4];
        assert!(copy_bgra_rect_to(
            10,
            20,
            2,
            2,
            &mut destination,
            TEST_WIDTH,
        ));
        let offset = (20 * TEST_WIDTH + 10) * 4;
        assert_eq!(&destination[offset..offset + 4], &[0x56, 0x34, 0x12, 0xff]);
        let next_row = offset + TEST_WIDTH * 4;
        assert_eq!(
            &destination[next_row..next_row + 4],
            &[0x56, 0x34, 0x12, 0xff]
        );
        {
            let mut writer = WRITER.get().unwrap().lock();
            writer.info.bgr = true;
            writer.write_pixel(12, 20, 0x12, 0x34, 0x56);
        }
        assert!(copy_bgra_rect_to(
            12,
            20,
            1,
            1,
            &mut destination,
            TEST_WIDTH,
        ));
        let bgr_offset = (20 * TEST_WIDTH + 12) * 4;
        assert_eq!(
            &destination[bgr_offset..bgr_offset + 4],
            &[0x56, 0x34, 0x12, 0xff]
        );
        assert!(!copy_bgra_rect_to(
            TEST_WIDTH,
            0,
            1,
            1,
            &mut destination,
            TEST_WIDTH,
        ));
    }

    #[test_case]
    fn opaque_rect_blit_respects_pitch_clips_and_swizzles_bgr() {
        init_test_framebuffer();
        reset_writer();
        begin_frame();
        let pitched_stride = TEST_STRIDE + 64;
        {
            let mut writer = WRITER.get().unwrap().lock();
            writer.info.bgr = true;
            writer.info.stride = pitched_stride;
            writer.back_buffer.ram = alloc::vec![0; pitched_stride * TEST_HEIGHT];
        }

        let source_width = 4;
        let source_height = 2;
        let mut pixels = alloc::vec![0u8; source_width * source_height * 4];
        for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[index as u8, 0x10, 0x20, 0xff]);
        }

        assert!(flush_opaque_rect(
            TEST_WIDTH - 2,
            TEST_HEIGHT - 1,
            0,
            0,
            4,
            2,
            source_width,
            source_height,
            &pixels,
        ));
        assert!(!flush_opaque_rect(
            TEST_WIDTH - 2,
            TEST_HEIGHT - 1,
            3,
            0,
            4,
            2,
            source_width,
            source_height,
            &pixels,
        ));

        {
            let writer = WRITER.get().unwrap().lock();
            let offset = (TEST_HEIGHT - 1) * pitched_stride + (TEST_WIDTH - 2) * 4;
            assert_eq!(
                &writer.back_buffer[offset..offset + 8],
                &[0x20, 0x10, 0x00, 0xff, 0x20, 0x10, 0x01, 0xff]
            );
        }

        {
            let mut writer = WRITER.get().unwrap().lock();
            writer.info.bgr = false;
            writer.info.stride = TEST_STRIDE;
            writer.back_buffer.ram = alloc::vec![0; TEST_STRIDE * TEST_HEIGHT];
        }
        discard_pending_flush();
    }

    #[test_case]
    fn bitmap_draw_respects_mask_without_touching_transparent_pixels() {
        init_test_framebuffer();
        reset_writer();
        let before = WRITER.get().unwrap().lock().back_buffer.to_vec();
        let rows = [0b1000, 0b1100];
        draw_bitmap(20, 30, 4, &rows, (255, 255, 255));

        let after = WRITER.get().unwrap().lock().back_buffer.to_vec();
        let pixel = |x: usize, y: usize| (y * TEST_STRIDE) + x * 4;
        assert_ne!(after[pixel(20, 30)], before[pixel(20, 30)]);
        assert_eq!(after[pixel(21, 30)], before[pixel(21, 30)]);
        assert_ne!(after[pixel(21, 31)], before[pixel(21, 31)]);
    }

    #[test_case]
    fn test_gop_println_simple() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            gop_println!("test_gop_println_simple output");

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.x, MARGIN);
            assert_eq!(writer.y, MARGIN + LINE_HEIGHT);
        });
    }

    #[test_case]
    fn text_cells_include_one_pixel_of_letter_spacing() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            gop_print!("AB");

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(CHAR_WIDTH, 9);
            assert_eq!(writer.x, MARGIN + 2 * 9);
        });
    }

    #[test_case]
    fn test_gop_println_many() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            for _ in 0..200 {
                gop_println!("test_gop_println_many output");
            }

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.x, MARGIN);
            assert_eq!(writer.y, TEST_HEIGHT - MARGIN - LINE_HEIGHT);
        });
    }

    #[test_case]
    fn terminal_scrollback_is_bounded_and_pages_through_history() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            let mut writer = WRITER.get().unwrap().lock();
            for index in 0..300 {
                writeln!(writer, "row {}", index).unwrap();
            }

            assert_eq!(writer.history.len(), SCROLLBACK_LINE_CAPACITY);
            assert_eq!(
                writer.history.front().map(|line| line.id),
                Some(writer.current_line_id - (SCROLLBACK_LINE_CAPACITY as u64 - 1))
            );
            writer.scrollback_page(true);
            assert_eq!(writer.scrollback_offset, (writer.visible_rows() / 2).max(1));
            writer.scrollback_page(false);
            assert_eq!(writer.scrollback_offset, 0);
        });
    }

    #[test_case]
    fn input_redraw_updates_scrollback_text() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            begin_input_line();
            redraw_input_line(b"abc", 3);
            redraw_input_line(b"ab", 2);

            let writer = WRITER.get().unwrap().lock();
            let current = writer.history.back().unwrap();
            assert_eq!(&current.bytes[..3], b"ab ");
        });
    }

    #[test_case]
    fn test_gop_println_output() {
        init_test_framebuffer();
        let text = "Some test string that fits on a single line";

        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            gop_println!("{}", text);

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.y, MARGIN + LINE_HEIGHT);

            for (char_index, byte) in text.bytes().enumerate() {
                let glyph = get_glyph_coverage(byte);
                for row in 0..8 {
                    for col in 0..GLYPH_WIDTH {
                        let expected_green = glyph[row * 8 + col];
                        let pixel_offset = (MARGIN + row) * writer.info.stride
                            + (MARGIN + char_index * CHAR_WIDTH + col)
                                * writer.info.bytes_per_pixel;
                        let green = unsafe {
                            writer
                                .info
                                .buffer
                                .ptr
                                .as_ptr()
                                .add(pixel_offset + 1)
                                .read_volatile()
                        };

                        assert_eq!(green, expected_green);
                    }
                }
            }
        });
    }

    #[test_case]
    fn test_gop_print_handles_crlf() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            gop_print!("first\r\nsecond");

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.x, MARGIN + "second".len() * CHAR_WIDTH);
            assert_eq!(writer.y, MARGIN + LINE_HEIGHT);
        });
    }

    #[test_case]
    fn redraw_input_line_replaces_old_text_and_tracks_cursor() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            begin_input_line();
            redraw_input_line(b"abcd", 2);
            {
                let writer = WRITER.get().unwrap().lock();
                assert_eq!(writer.x, MARGIN + 2 * CHAR_WIDTH);
            }

            redraw_input_line(b"abXcd", 3);
            redraw_input_line(b"abd", 2);
            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.x, MARGIN + 2 * CHAR_WIDTH);
            for y in MARGIN..MARGIN + 8 {
                for x in MARGIN + 3 * CHAR_WIDTH..MARGIN + 4 * CHAR_WIDTH {
                    let offset = y * writer.info.stride + x * writer.info.bytes_per_pixel;
                    for component in 0..3 {
                        let pixel = unsafe {
                            writer
                                .info
                                .buffer
                                .ptr
                                .as_ptr()
                                .add(offset + component)
                                .read_volatile()
                        };
                        assert_eq!(pixel, 0);
                    }
                }
            }
        });
    }

    #[test_case]
    fn finishing_input_line_removes_cursor_without_erasing_text() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            begin_input_line();
            redraw_input_line(b"abcH", 3);
            finish_input_line();

            let writer = WRITER.get().unwrap().lock();
            assert_eq!(writer.cursor_overlay, None);
            assert_eq!(writer.input_cell_count, 0);
            let x = MARGIN + 3 * CHAR_WIDTH;
            let y = MARGIN;
            let offset = y * writer.info.stride + x * writer.info.bytes_per_pixel;
            let pixel = unsafe { writer.info.buffer.ptr.as_ptr().add(offset).read_volatile() };
            assert_eq!(pixel, DEFAULT_FG.0);
        });
    }

    #[test_case]
    fn editor_scrolls_the_document_and_tracks_the_visible_cursor() {
        init_test_framebuffer();
        x86_64::instructions::interrupts::without_interrupts(|| {
            reset_writer();
            let mut bytes = [0; 80];
            for line in bytes.chunks_exact_mut(2) {
                line.copy_from_slice(b"x\n");
            }
            let text = core::str::from_utf8(&bytes).unwrap();

            render_editor("LONG.TXT", text, text.len(), true);
            let writer = WRITER.get().unwrap().lock();
            let content_rows = 24;
            let visible_cursor_row = 3 + content_rows - 1;
            assert_eq!(writer.editor_cells[3][0], b'x');
            assert!(writer.editor_cells[27].starts_with(b"Ln 41/41"));
            assert_eq!(
                writer.cursor_overlay.map(|(_, y, _)| y),
                Some(MARGIN + visible_cursor_row * LINE_HEIGHT)
            );
        });
    }
}
