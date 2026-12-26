use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TerminalKeyBuffer {
    pub(super) bytes: [u8; KEY_BUFFER_CAPACITY],
    pub(super) head: usize,
    pub(super) length: usize,
}

impl TerminalKeyBuffer {
    pub(super) const fn new() -> Self {
        Self {
            bytes: [0; KEY_BUFFER_CAPACITY],
            head: 0,
            length: 0,
        }
    }

    pub(super) fn push(&mut self, byte: u8) {
        if self.length == KEY_BUFFER_CAPACITY {
            return;
        }
        let tail = (self.head + self.length) % KEY_BUFFER_CAPACITY;
        self.bytes[tail] = byte;
        self.length += 1;
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > KEY_BUFFER_CAPACITY.saturating_sub(self.length) {
            return false;
        }
        for byte in bytes.iter().copied() {
            self.push(byte);
        }
        true
    }

    pub(super) fn pop(&mut self) -> Option<u8> {
        if self.length == 0 {
            return None;
        }
        let byte = self.bytes[self.head];
        self.head = (self.head + 1) % KEY_BUFFER_CAPACITY;
        self.length -= 1;
        Some(byte)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TerminalLine {
    pub(super) bytes: [u8; TERMINAL_COLUMNS],
    pub(super) color: u32,
    pub(super) length: usize,
}

impl TerminalLine {
    const EMPTY: Self = Self {
        bytes: [0; TERMINAL_COLUMNS],
        color: 0,
        length: 0,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalBuffer {
    pub(super) lines: alloc::vec::Vec<TerminalLine>,
    pub(super) first_line: usize,
    pub(super) line_count: usize,
    pub(super) cursor_column: usize,
    pub(super) scrollback_offset: usize,
    pub(super) input_anchor: Option<(usize, usize)>,
    pub(super) input_cursor: Option<(usize, usize)>,
    pub(super) pending_rows: Option<(usize, usize)>,
    pub(super) pending_full_redraw: bool,
    pub(super) foreground: (u8, u8, u8),
}

impl TerminalBuffer {
    // Regular GUI windows never need a kernel terminal's scrollback.
    pub(super) const fn empty() -> Self {
        Self {
            lines: alloc::vec::Vec::new(),
            first_line: 0,
            line_count: 1,
            cursor_column: 0,
            scrollback_offset: 0,
            input_anchor: None,
            input_cursor: None,
            pending_rows: None,
            pending_full_redraw: false,
            foreground: DEFAULT_TERMINAL_TEXT,
        }
    }

    pub(super) fn try_new() -> Option<Self> {
        let mut buffer = Self::empty();
        buffer.lines.try_reserve_exact(TERMINAL_ROWS).ok()?;
        buffer.lines.resize(TERMINAL_ROWS, TerminalLine::EMPTY);
        Some(buffer)
    }

    pub(super) fn reset(&mut self) {
        self.lines.fill(TerminalLine::EMPTY);
        self.first_line = 0;
        self.line_count = 1;
        self.cursor_column = 0;
        self.scrollback_offset = 0;
        self.input_anchor = None;
        self.input_cursor = None;
        self.pending_rows = None;
        self.pending_full_redraw = false;
        self.foreground = DEFAULT_TERMINAL_TEXT;
    }

    pub(super) fn set_foreground(&mut self, color: (u8, u8, u8)) {
        self.foreground = color;
    }

    pub(super) fn append(&mut self, bytes: &[u8]) -> (usize, usize, bool) {
        let start_row = self.line_count - 1;
        let first_line = self.first_line;
        if !bytes.is_empty() {
            self.scrollback_offset = 0;
        }
        for byte in bytes.iter().copied() {
            match byte {
                b'\n' => self.new_line(),
                b'\r' => {
                    let line = self.current_line_mut();
                    line.bytes = [0; TERMINAL_COLUMNS];
                    line.color = 0;
                    line.length = 0;
                    self.cursor_column = 0;
                }
                b'\t' => {
                    for _ in 0..4 {
                        self.append_byte(b' ');
                    }
                }
                byte if byte >= b' ' && byte != 0x7f => self.append_byte(byte),
                _ => {}
            }
        }
        (
            start_row,
            self.line_count - 1,
            self.first_line != first_line,
        )
    }

    pub(super) fn append_byte(&mut self, byte: u8) {
        if self.cursor_column == TERMINAL_COLUMNS {
            self.new_line();
        }
        let column = self.cursor_column;
        let color = (u32::from(self.foreground.0) << 16)
            | (u32::from(self.foreground.1) << 8)
            | u32::from(self.foreground.2);
        let line = self.current_line_mut();
        if line.length == 0 {
            line.color = color;
        }
        line.bytes[column] = byte;
        line.length = line.length.max(column + 1);
        self.cursor_column += 1;
    }

    pub(super) fn new_line(&mut self) {
        let next_line = if self.line_count < TERMINAL_ROWS {
            let next_line = (self.first_line + self.line_count) % TERMINAL_ROWS;
            self.line_count += 1;
            next_line
        } else {
            self.first_line = (self.first_line + 1) % TERMINAL_ROWS;
            (self.first_line + self.line_count - 1) % TERMINAL_ROWS
        };
        self.lines[next_line] = TerminalLine::EMPTY;
        self.cursor_column = 0;
        self.scrollback_offset = 0;
    }

    pub(super) fn current_line_mut(&mut self) -> &mut TerminalLine {
        let index = (self.first_line + self.line_count - 1) % TERMINAL_ROWS;
        &mut self.lines[index]
    }

    pub(super) fn begin_input(&mut self) {
        let line = (self.first_line + self.line_count - 1) % TERMINAL_ROWS;
        self.input_anchor = Some((line, self.cursor_column));
        self.input_cursor = None;
    }

    pub(super) fn redraw_input(&mut self, bytes: &[u8], cursor: usize) {
        let Some((anchor_line, anchor_column)) = self.input_anchor else {
            return;
        };
        let anchor_row = (anchor_line + TERMINAL_ROWS - self.first_line) % TERMINAL_ROWS;
        if anchor_row >= self.line_count {
            return;
        }

        let anchor = &mut self.lines[anchor_line];
        anchor.bytes[anchor_column..].fill(0);
        if anchor_column == 0 {
            anchor.color = 0;
        }
        anchor.length = anchor_column;
        for row in anchor_row + 1..self.line_count {
            let line_index = (self.first_line + row) % TERMINAL_ROWS;
            self.lines[line_index] = TerminalLine::EMPTY;
        }
        self.line_count = anchor_row + 1;
        self.cursor_column = anchor_column;
        self.input_cursor = None;

        for (index, byte) in bytes.iter().copied().enumerate() {
            if index == cursor {
                self.mark_input_cursor();
            }
            self.append(&[byte]);
        }
        if cursor >= bytes.len() {
            self.mark_input_cursor();
        }
    }

    pub(super) fn mark_input_cursor(&mut self) {
        if self.cursor_column == TERMINAL_COLUMNS {
            self.new_line();
        }
        let line = (self.first_line + self.line_count - 1) % TERMINAL_ROWS;
        self.input_cursor = Some((line, self.cursor_column));
    }

    pub(super) fn record_pending_damage(&mut self, rows: (usize, usize), full_redraw: bool) {
        if full_redraw {
            self.pending_full_redraw = true;
            self.pending_rows = None;
        } else if !self.pending_full_redraw {
            self.pending_rows = Some(match self.pending_rows {
                Some((start, end)) => (start.min(rows.0), end.max(rows.1)),
                None => rows,
            });
        }
    }

    pub(super) fn take_pending_damage(&mut self) -> Option<Option<(usize, usize)>> {
        if !self.pending_full_redraw && self.pending_rows.is_none() {
            return None;
        }
        let rows = if self.pending_full_redraw {
            None
        } else {
            self.pending_rows
        };
        self.pending_full_redraw = false;
        self.pending_rows = None;
        Some(rows)
    }

    pub(super) fn scroll(&mut self, delta: i32, visible_rows: usize) -> bool {
        let max_offset = self.line_count.saturating_sub(visible_rows);
        let new_offset =
            (self.scrollback_offset as i64 + i64::from(delta)).clamp(0, max_offset as i64) as usize;
        let changed = self.scrollback_offset != new_offset;
        self.scrollback_offset = new_offset;
        changed
    }

    #[cfg(test)]
    pub(super) fn line(&self, row: usize) -> &[u8] {
        let index = (self.first_line + row) % TERMINAL_ROWS;
        &self.lines[index].bytes[..self.lines[index].length]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WindowRect {
    pub(super) radius: u8,
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) color: (u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WindowText {
    pub(super) style: u8,
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) bytes: [u8; MAX_TEXT_BYTES],
    pub(super) length: usize,
    pub(super) color: (u8, u8, u8),
}

impl WindowText {
    pub(super) const EMPTY: Self = Self {
        style: 0,
        x: 0,
        y: 0,
        bytes: [0; MAX_TEXT_BYTES],
        length: 0,
        color: (0, 0, 0),
    };
}

impl WindowRect {
    pub(super) const EMPTY: Self = Self {
        radius: 0,
        x: 0,
        y: 0,
        width: 0,
        height: 0,
        color: (0, 0, 0),
    };
}
