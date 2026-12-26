// Terminal output is a stream. Keep partial sequences across pipe reads.
#define DEFAULT_INK 0x1000000u
typedef struct { unsigned fg, bg; } ink_t;
static ink_t inks[SCROLLBACK_BYTES];
// One display cell per Unicode scalar. Preserve its original UTF-8 bytes
// for copying even when the bitmap font can only show a placeholder.
static unsigned char cell_utf8[SCROLLBACK_BYTES][4];
static unsigned char partial_utf8[4];
static unsigned partial_len, partial_need;
static unsigned long cursor, saved_cursor;
static ink_t ink = {DEFAULT_INK, COLOR_BACKGROUND};
static int bold, inverse;
static int basic_fg = -1;
static enum { PLAIN, ESCAPE, CSI, SKIP_CSI, STRING, STRING_ESC, CHARSET } mode;
static unsigned params[16], last_param;

static void reset_style(void) {
    ink = (ink_t){DEFAULT_INK, COLOR_BACKGROUND};
    basic_fg = -1;
    bold = inverse = 0;
}

static void clear_console_output(void) {
    partial_len = 0;
    output_length = scroll_offset = cursor = saved_cursor = 0;
    mode = PLAIN;
}

static void move_cells(unsigned long to, unsigned long from, unsigned long n) {
    move_bytes(scrollback + to, scrollback + from, n);
    move_bytes((char *)cell_utf8[to], (char *)cell_utf8[from], n * sizeof(*cell_utf8));
    move_bytes((char *)(inks + to), (char *)(inks + from), n * sizeof(*inks));
}

static ink_t current_ink(void) {
    if (!inverse) return ink;
    return (ink_t){ink.bg, ink.fg == DEFAULT_INK ? (unsigned)output_color : ink.fg};
}

// Keep explicit newlines only, so resizing still reflows ordinary text.
static void append_output(char byte) {
    if (byte == '\n') {
        while (cursor < output_length && scrollback[cursor] != '\n') ++cursor;
        if (cursor < output_length) { ++cursor; return; }
    }
    if (cursor == output_length || scrollback[cursor] == '\n') {
        if (output_length == SCROLLBACK_BYTES) {
            unsigned long drop = SCROLLBACK_BYTES / 8;
            while (drop < SCROLLBACK_BYTES / 4 && scrollback[drop - 1] != '\n') ++drop;
            if (cursor < drop) {
                // Inserting near the start of a full buffer: discard the last cell.
                --output_length;
            } else {
                output_length -= drop;
                move_cells(0, drop, output_length);
                cursor -= drop;
                saved_cursor = saved_cursor > drop ? saved_cursor - drop : 0;
            }
        }
        if (cursor < output_length) move_cells(cursor + 1, cursor, output_length - cursor);
        ++output_length;
    }
    scrollback[cursor] = byte;
    cell_utf8[cursor][0] = 0;
    inks[cursor++] = current_ink();
}

static unsigned palette(unsigned n) {
    static const unsigned colors[] = {
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
        0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff
    };
    static const unsigned level[] = {0, 95, 135, 175, 215, 255};
    if (n < 16) return colors[n];
    if (n >= 232) return (8 + 10 * (n - 232)) * 0x010101;
    n -= 16;
    return level[n / 36] << 16 | level[n / 6 % 6] << 8 | level[n % 6];
}

static void set_graphics(void) {
    for (unsigned i = 0; i <= last_param; ++i) {
        unsigned p = params[i];
        if (!p) reset_style();
        else if (p == 1 || p == 22) bold = p == 1;
        else if (p == 7 || p == 27) inverse = p == 7;
        else if (p >= 30 && p <= 37) basic_fg = p - 30;
        else if (p >= 40 && p <= 47) ink.bg = palette(p - 40);
        else if (p == 49) ink.bg = COLOR_BACKGROUND;
        else if (p >= 100 && p <= 107) ink.bg = palette(p - 100 + 8);
        else if (p == 39 || (p >= 90 && p <= 97)) {
            basic_fg = -1;
            ink.fg = p == 39 ? DEFAULT_INK : palette(p - 90 + 8);
        } else if (p == 38 || p == 48) {
            unsigned rgb;
            if (i + 2 <= last_param && params[i + 1] == 5) {
                i += 2;
                if (params[i] > 255) continue;
                rgb = palette(params[i]);
            } else if (i + 4 <= last_param && params[i + 1] == 2) {
                i += 4;
                unsigned r = params[i - 2], g = params[i - 1], b = params[i];
                if ((r | g | b) > 255) continue;
                rgb = r << 16 | g << 8 | b;
            } else break;
            if (p == 38) { basic_fg = -1; ink.fg = rgb; }
            else ink.bg = rgb;
        }
        if (basic_fg >= 0) ink.fg = palette(basic_fg + 8 * bold);
    }
}

static unsigned long wrapped_rows(void);

// Locate a visual row without inserting hard breaks at soft wraps.
static unsigned long row_end(unsigned long start) {
    unsigned long end = start;
    while (end < output_length && end - start < columns && scrollback[end] != '\n') ++end;
    return end;
}

static unsigned long row_start(unsigned long pos) {
    unsigned long start = pos;
    while (start && scrollback[start - 1] != '\n') --start;
    if (!columns || pos == start) return start;
    unsigned long offset = pos - start;
    if (pos == output_length || scrollback[pos] == '\n') --offset;
    return start + offset / columns * columns;
}

static void position_cursor(unsigned long row, unsigned long col) {
    if (!columns || !visible_rows) return;
    unsigned long total = wrapped_rows();
    if (row >= visible_rows) row = visible_rows - 1;
    if (col >= columns) col = columns - 1;
    if (total > visible_rows) row += total - visible_rows;
    cursor = 0;
    while (row--) {
        cursor = row_end(cursor);
        if (cursor == output_length) append_output('\n');
        else if (scrollback[cursor] == '\n') ++cursor;
    }
    while (col--) {
        if (cursor == output_length || scrollback[cursor] == '\n') append_output(' ');
        else ++cursor;
    }
}

static void erase_cells(unsigned long start, unsigned long end) {
    for (unsigned long i = start; i < end; ++i) {
        if (scrollback[i] == '\n') continue;
        scrollback[i] = ' ';
        cell_utf8[i][0] = 0;
        inks[i] = current_ink();
    }
}

static void control(unsigned char op) {
    unsigned p = params[0], n = p ? p : 1;
    if (op == 'm') { set_graphics(); return; }
    if (op == 's') { saved_cursor = cursor; return; }
    if (op == 'u') { cursor = saved_cursor < output_length ? saved_cursor : output_length; return; }
    if (op == 'J' && (p == 2 || p == 3)) { clear_console_output(); return; }
    if (!columns || !visible_rows) return;
    unsigned long start = row_start(cursor), col = cursor - start;
    unsigned long end = row_end(start);
    if (op == 'K' && p <= 2) {
        erase_cells(p == 0 ? cursor : start, p == 1 && cursor < end ? cursor + 1 : end);
    } else if (op == 'J' && p <= 1) {
        if (!p) output_length = cursor;
        else erase_cells(0, cursor < output_length ? cursor + 1 : cursor);
    } else if (op == 'H' || op == 'f') {
        position_cursor(n - 1, last_param && params[1] ? params[1] - 1 : 0);
    } else if (op == 'D') {
        cursor = n > col ? start : cursor - n;
    } else if (op == 'C' || op == 'G' || (op >= 'A' && op <= 'F')) {
        unsigned long row = 0;
        for (unsigned long i = 0; i < start; ++row) {
            i = row_end(i);
            if (i < output_length && scrollback[i] == '\n') ++i;
        }
        unsigned long total = wrapped_rows();
        if (total > visible_rows) {
            unsigned long top = total - visible_rows;
            row = row > top ? row - top : 0;
        }
        if (op == 'A' || op == 'F') row = n > row ? 0 : row - n;
        if (op == 'B' || op == 'E') row += n;
        if (op == 'C') col += n;
        if (op == 'G') col = n - 1;
        if (op == 'E' || op == 'F') col = 0;
        position_cursor(row, col);
    }
}

static void output_bytes(const char *bytes, unsigned long length) {
    if (length) scroll_offset = 0;
    for (unsigned long i = 0; i < length; ++i) {
        unsigned char c = bytes[i];
        if (partial_len && (c & 0xc0) != 0x80) partial_len = 0;
        if (mode == PLAIN && c >= 0x80) {
            if (c >= 0xc2 && c <= 0xf4) {
                partial_need = c < 0xe0 ? 2 : c < 0xf0 ? 3 : 4;
                partial_utf8[0] = c;
                partial_len = 1;
            } else if (partial_len) {
                unsigned char lead = partial_utf8[0];
                if (partial_len == 1 && ((lead == 0xe0 && c < 0xa0) || (lead == 0xed && c >= 0xa0)
                    || (lead == 0xf0 && c < 0x90) || (lead == 0xf4 && c >= 0x90))) {
                    partial_len = 0;
                    continue;
                }
                partial_utf8[partial_len++] = c;
                if (partial_len == partial_need) {
                    append_output('?');
                    for (unsigned j = 0; j < 4; ++j)
                        cell_utf8[cursor - 1][j] = j < partial_len ? partial_utf8[j] : 0;
                    partial_len = 0;
                }
            }
            continue;
        }
        if (c == 0x18 || c == 0x1a) { mode = PLAIN; continue; }
        if (mode == STRING || mode == STRING_ESC) {
            if (c == 7 || (mode == STRING_ESC && c == '\\')) mode = PLAIN;
            else mode = c == 27 ? STRING_ESC : STRING;
            continue;
        }
        if (c == 27) { mode = ESCAPE; continue; }
        if (mode == ESCAPE) {
            mode = PLAIN;
            if (c == '[') { mode = CSI; last_param = params[0] = 0; }
            else if (c == ']' || c == 'P' || c == '^' || c == '_') mode = STRING;
            else if (c == '(' || c == ')') mode = CHARSET;
            else if (c == '7' || c == '8') control(c == '7' ? 's' : 'u');
            else if (c == 'c') { clear_console_output(); reset_style(); }
        } else if (mode == CHARSET) mode = PLAIN;
        else if (mode == CSI || mode == SKIP_CSI) {
            if (c >= 0x40 && c <= 0x7e) {
                if (mode == CSI) control(c);
                mode = PLAIN;
            } else if (c >= '0' && c <= '9' && params[last_param] < 1000)
                params[last_param] = params[last_param] * 10 + c - '0';
            else if (c == ';' && last_param + 1 < sizeof(params) / sizeof(*params))
                params[++last_param] = 0;
            else mode = SKIP_CSI;
        } else if (c == '\r') cursor = row_start(cursor);
        else if (c == '\b') { if (cursor && scrollback[cursor - 1] != '\n') --cursor; }
        else if (c == '\t') { for (int j = 0; j < 4; ++j) append_output(' '); }
        else if (c == '\n' || (c >= 0x20 && c <= 0x7e)) append_output(c);
    }
}
