#pragma once
#include "../shared/text_clipboard.h"

// Output positions are terminal cells, prompt positions are UTF-8 byte offsets.
static struct {
    unsigned long anchor, focus;
    int prompt, dragging;
} marked;
static struct { unsigned long start, end; } displayed[LEAFOS_GUI_RETAINED_TEXT_CAPACITY];
static unsigned long prompt_col, prompt_start;
static leafos_u64 paste_generation;
static const char *clip_message;

static unsigned long mark_first(void) {
    return marked.anchor < marked.focus ? marked.anchor : marked.focus;
}
static unsigned long mark_last(void) {
    return marked.anchor > marked.focus ? marked.anchor : marked.focus;
}
static void unmark(void) {
    marked.anchor = marked.focus = 0;
    marked.prompt = marked.dragging = 0;
    clip_message = NULL;
}

static int shell_pointer(const leafos_gui_event_t *event, input_line_t *line) {
    int press = event->kind == LEAFOS_GUI_EVENT_CLICK && (event->buttons & LEAFOS_MOUSE_BUTTON_LEFT);
    if (!press && (event->kind != LEAFOS_GUI_EVENT_MOUSE || !marked.dragging)) return 0;
    long x = (long)event->x_or_key - 16, y = (long)event->y - OUTPUT_START_Y;
    unsigned long row = y < 0 ? 0 : (unsigned long)y / OUTPUT_LINE_HEIGHT;
    unsigned long col = x < 0 ? 0 : ((unsigned long)x + 4) / 9;
    if (press) {
        unmark();
        if (y < 0 || row > last_displayed_rows || (!line && row == last_displayed_rows)) return 1;
        marked.prompt = row == last_displayed_rows;
    }
    if (marked.prompt && line) {
        if (col > columns) col = columns;
        unsigned long offset = col > prompt_col ? col - prompt_col : 0;
        marked.focus = line->cursor = at_column(line->bytes, prompt_start, line->length, offset);
    } else {
        if (!last_displayed_rows) return 0;
        if (row >= last_displayed_rows) {
            row = last_displayed_rows - 1;
            col = columns;
        }
        unsigned long pos = displayed[row].start + col;
        marked.focus = pos < displayed[row].end ? pos : displayed[row].end;
    }
    if (press) marked.anchor = marked.focus;
    marked.dragging = (event->buttons & LEAFOS_MOUSE_BUTTON_LEFT) != 0;
    return 1;
}

static void highlight(unsigned long row, unsigned long col, unsigned long width, unsigned long rows) {
    if (width && rows)
        leafos_gui_draw_rect(window_id, 16 + col * 9, OUTPUT_START_Y + row * OUTPUT_LINE_HEIGHT,
                             width * 9, rows * OUTPUT_LINE_HEIGHT, 0x325782);
}

static void highlight_output(void) {
    if (marked.prompt || marked.anchor == marked.focus) return;
    unsigned long a = mark_first(), b = mark_last(), first = last_displayed_rows, whole = 0;
    for (unsigned long r = 0; r < last_displayed_rows; ++r) {
        unsigned long start = displayed[r].start, end = displayed[r].end;
        if (b <= start || a > end) continue;
        unsigned long left = a > start ? a - start : 0;
        unsigned long right = b > end ? columns : b - start;
        if (!left && right == columns) {
            if (!whole) first = r;
            ++whole;
        } else if (right > left) highlight(r, left, right - left, 1);
    }
    highlight(first, 0, columns, whole);
}

static void replace_input(input_line_t *line, const char *src, unsigned long n) {
    unsigned long a = line->cursor, b = a;
    if (marked.prompt && marked.anchor != marked.focus) {
        a = mark_first();
        b = mark_last();
    }
    move_bytes(line->bytes + a + n, line->bytes + b, line->length - b + 1);
    for (unsigned long i = 0; i < n; ++i) line->bytes[a + i] = src[i];
    line->length = line->length - (b - a) + n;
    line->cursor = a + n;
    history_browse = HISTORY_CAPACITY;
    unmark();
}

static leafos_result_t copy_output(unsigned long a, unsigned long b) {
    if (b > output_length) return LEAFOS_EINVAL;
    unsigned long n = 0;
    for (unsigned long i = a; i < b; ++i) {
        const unsigned char *bytes = cell_utf8[i];
        unsigned long size = 1;
        if (*bytes) while (size < 4 && bytes[size]) ++size;
        if (size > sizeof(clipboard_bytes) - n) {
            wipe_clipboard_bytes(n);
            return LEAFOS_E2BIG;
        }
        if (!*bytes) clipboard_bytes[n++] = scrollback[i];
        else for (unsigned long j = 0; j < size; ++j) clipboard_bytes[n++] = bytes[j];
    }
    leafos_result_t result = leafos_clipboard_set(clipboard_bytes, n, LEAFOS_CLIPBOARD_TEXT_PLAIN);
    wipe_clipboard_bytes(n);
    return result;
}

// Never synthesize Enter or terminal control keys from clipboard data.
static void paste_shell(input_line_t *line, char *pending, unsigned long *queued) {
    if (!line && !pending) { clip_message = "Input closed"; return; }
    leafos_u64 id;
    leafos_result_t result = read_clipboard(&id);
    if (result <= 0) {
        clip_message = result ? "Paste failed" : "Clipboard empty";
        return;
    }
    unsigned long n = 0;
    for (unsigned long i = 0; i < (unsigned long)result; ++i) {
        unsigned char c = clipboard_bytes[i];
        if (c == '\r' && i + 1 < (unsigned long)result && clipboard_bytes[i + 1] == '\n') continue;
        if (c == '\r' || c == '\n' || c == '\t') c = ' ';
        if (c < 32 || c == 127) {
            clip_message = "Paste blocked: control bytes";
            wipe_clipboard_bytes(result);
            return;
        }
        clipboard_bytes[n++] = c;
    }
    unsigned long room = line ? INPUT_CAPACITY - line->length +
        (marked.prompt ? mark_last() - mark_first() : 0) : LEAFOS_CLIPBOARD_MAX_BYTES - *queued;
    if (n > room) clip_message = "Paste too long";
    else {
        if (line) replace_input(line, clipboard_bytes, n);
        else {
            for (unsigned long i = 0; i < n; ++i) pending[(*queued)++] = clipboard_bytes[i];
            unmark();
        }
        paste_generation = id;
    }
    wipe_clipboard_bytes(result);
}

static int shell_chord(unsigned long key, input_line_t *line, char *pending, unsigned long *queued) {
    if (key == LEAFOS_KEY_CTRL_SHIFT_V || (line && key == 0x16)) {
        paste_shell(line, pending, queued);
        return 1;
    }
    if (key != LEAFOS_KEY_CTRL_SHIFT_C && key != LEAFOS_KEY_CTRL_SHIFT_X) return 0;
    unsigned long a = mark_first(), b = mark_last();
    if (a == b) { clip_message = "Select text first"; return 1; }
    int cut = key == LEAFOS_KEY_CTRL_SHIFT_X;
    if (cut && !marked.prompt) { clip_message = "Output is read only"; return 1; }
    leafos_result_t result = marked.prompt && line
        ? leafos_clipboard_set(line->bytes + a, b - a, LEAFOS_CLIPBOARD_TEXT_PLAIN)
        : copy_output(a, b);
    if (result < 0) clip_message = result == LEAFOS_E2BIG ? "Selection exceeds 16 KiB" : "Copy failed";
    else if (cut && line && (unsigned long)result == b - a) replace_input(line, NULL, 0);
    else clip_message = "Copied";
    return 1;
}
