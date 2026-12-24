#include "leafos.h"
#include "brackets.h"

static unsigned long edit_width = 920, edit_height = 620;
static unsigned long columns = 64, visible_lines = 29;
#define EDIT_CAPACITY LEAFOS_MAX_SYSCALL_BUFFER
#define EDIT_LINE_HEIGHT 18
#define COLOR_BACKGROUND 0x101923
#define COLOR_TEXT 0xd9e4ef
#define COLOR_ACCENT 0x67d2ac
#define COLOR_MUTED 0x8fa4ba

static leafos_u64 window_id;
static char file_path[LEAFOS_MAX_SYSCALL_PATH + 1];
static char document[EDIT_CAPACITY];
static unsigned long document_length;
static unsigned long cursor_position;
static unsigned long first_visible_line;
static int modified;
static int saved;
static const char *save_error;
static const char *read_only_reason;
#define SAVE_X (edit_width - 116)
#define SAVE_Y (edit_height - 47)

static unsigned long text_length(const char *text) {
    unsigned long length = 0;
    while (text[length] != '\0') {
        ++length;
    }
    return length;
}

static void move_bytes(char *destination, const char *source, unsigned long count) {
    if (destination < source) {
        for (unsigned long index = 0; index < count; ++index) {
            destination[index] = source[index];
        }
    } else {
        while (count != 0) {
            --count;
            destination[count] = source[count];
        }
    }
}

static unsigned long line_start(unsigned long position) {
    while (position != 0 && document[position - 1] != '\n') {
        --position;
    }
    return position;
}

static unsigned long line_end(unsigned long position) {
    while (position < document_length && document[position] != '\n') {
        ++position;
    }
    return position;
}

static unsigned long cursor_line(void) {
    unsigned long line = 0;
    for (unsigned long index = 0; index < cursor_position; ++index) {
        if (document[index] == '\n') {
            ++line;
        }
    }
    return line;
}

static void ensure_cursor_visible(void) {
    unsigned long line = cursor_line();
    if (line < first_visible_line) {
        first_visible_line = line;
    } else if (line >= first_visible_line + visible_lines) {
        first_visible_line = line - visible_lines + 1;
    }
}

static void draw_text_line(
    unsigned long row,
    const char *text,
    unsigned long length,
    leafos_u64 color
) {
    char visible[65];
    for (unsigned long index = 0; index < columns; ++index) {
        visible[index] = ' ';
    }
    if (length > columns) {
        length = columns;
    }
    for (unsigned long index = 0; index < length; ++index) {
        unsigned char byte = (unsigned char)text[index];
        visible[index] = byte >= 0x20 && byte <= 0x7e ? (char)byte : '?';
    }
    visible[columns] = '\0';
    (void)leafos_gui_draw_text(
        window_id,
        16,
        68 + row * EDIT_LINE_HEIGHT,
        visible,
        columns,
        color
    );
}

static void draw_content(void) {
    char title[65];
    unsigned long path_length = text_length(file_path);
    const char *state = modified ? " *" : "  ";
    const char *suffix = read_only_reason ? "  Read only" : "  Ctrl+S saves";
    unsigned long state_length = text_length(state);
    unsigned long suffix_length = text_length(suffix);
    unsigned long max_path_length = columns - state_length - suffix_length;
    if (path_length > max_path_length) {
        path_length = max_path_length;
    }
    for (unsigned long index = 0; index < path_length; ++index) {
        title[index] = file_path[index];
    }
    for (unsigned long index = 0; index < state_length; ++index) {
        title[path_length + index] = state[index];
    }
    for (unsigned long index = 0; index < suffix_length; ++index) {
        title[path_length + state_length + index] = suffix[index];
    }
    title[path_length + state_length + suffix_length] = '\0';

    (void)leafos_gui_draw_rect(
        window_id, 0, 40, edit_width, edit_height - 40, COLOR_BACKGROUND
    );
    (void)leafos_gui_draw_text(
        window_id, 16, 48, title, text_length(title), COLOR_ACCENT
    );

    unsigned long current_document_line = 0;
    unsigned long start = 0;
    while (current_document_line < first_visible_line && start < document_length) {
        if (document[start++] == '\n') {
            ++current_document_line;
        }
    }
    unsigned long cursor_col = cursor_position - line_start(cursor_position);
    unsigned long left = cursor_col >= columns ? cursor_col - columns + 1 : 0;
    int past_end = 0;
    for (unsigned long row = 0; row < visible_lines; ++row) {
        if (past_end) {
            draw_text_line(row, "", 0, COLOR_TEXT);
            continue;
        }
        unsigned long end = line_end(start);
        start += left < end - start ? left : end - start;
        unsigned long length = end - start;
        char line[65];
        unsigned long shown = length > columns ? columns : length;
        for (unsigned long index = 0; index < shown; ++index) {
            line[index] = document[start + index];
        }
        line[shown] = '\0';
        if (cursor_position >= start && cursor_position <= end
            && cursor_position - start < columns) {
            line[cursor_position - start] = '_';
            if (shown <= cursor_position - start) {
                shown = cursor_position - start + 1;
                line[shown] = '\0';
            }
        }
        draw_text_line(row, line, shown, COLOR_TEXT);
        if (end == document_length) {
            past_end = 1;
        } else {
            start = end + 1;
        }
    }
    (void)leafos_gui_draw_rect(
        window_id, 8, edit_height - 47, edit_width - 24, 22, 0x1b2a38
    );
    const char *help = saved ? "Saved to disk" :
        "Left/Right move  Home/End line  Del erase  Esc quit";
    char failure[65] = "Save failed - ";
    if (save_error) {
        unsigned long offset = text_length(failure);
        for (unsigned long i = 0; save_error[i] && offset < columns; ++i) {
            failure[offset++] = save_error[i];
        }
        failure[offset] = 0;
        help = failure;
    }
    if (read_only_reason) {
        help = read_only_reason;
    }
    unsigned long help_cols = ((read_only_reason ? edit_width - 16 : SAVE_X) - 16) / 9;
    (void)leafos_gui_draw_text(
        window_id,
        16,
        edit_height - 44,
        help,
        text_length(help) < help_cols ? text_length(help) : help_cols,
        save_error ? 0xff9285 : saved ? COLOR_ACCENT : COLOR_MUTED
    );
    if (read_only_reason) {
        return;
    }
    (void)leafos_gui_draw_rect(window_id, SAVE_X, SAVE_Y, 96, 22, 0x245447);
    (void)leafos_gui_draw_text(window_id, SAVE_X + 8, SAVE_Y + 3, "Save", 4, COLOR_TEXT);
}

static void redraw(void) {
    leafos_gui_frame(window_id, 1);
    draw_content();
    leafos_gui_frame(window_id, 0);
}

static void insert_byte(unsigned char byte) {
    if (read_only_reason) return;
    if (skip_closer(byte, document, cursor_position, document_length)) {
        ++cursor_position;
        ensure_cursor_visible();
        return;
    }
    char close = closing_bracket(byte);
    unsigned long width = close ? 2 : 1;
    if (document_length + width > EDIT_CAPACITY) {
        return;
    }
    move_bytes(
        document + cursor_position + width,
        document + cursor_position,
        document_length - cursor_position
    );
    document[cursor_position++] = (char)byte;
    if (close) document[cursor_position] = close;
    document_length += width;
    modified = 1;
    saved = 0;
    ensure_cursor_visible();
}

static void backspace(void) {
    if (read_only_reason) return;
    if (cursor_position == 0) {
        return;
    }
    unsigned long extra = empty_pair(document, cursor_position, document_length);
    move_bytes(document + cursor_position - 1, document + cursor_position + extra,
               document_length - cursor_position - extra);
    --cursor_position;
    document_length -= 1 + extra;
    modified = 1;
    saved = 0;
    ensure_cursor_visible();
}

static void delete_byte(void) {
    if (read_only_reason) return;
    if (cursor_position == document_length) {
        return;
    }
    move_bytes(
        document + cursor_position,
        document + cursor_position + 1,
        document_length - cursor_position - 1
    );
    --document_length;
    modified = 1;
    saved = 0;
}

static void move_vertical(int direction) {
    unsigned long start = line_start(cursor_position);
    unsigned long column = cursor_position - start;
    unsigned long target_start = start;
    if (direction < 0) {
        if (start == 0) {
            return;
        }
        target_start = line_start(start - 1);
    } else {
        unsigned long end = line_end(cursor_position);
        if (end == document_length) {
            return;
        }
        target_start = end + 1;
    }
    unsigned long target_end = line_end(target_start);
    unsigned long target_length = target_end - target_start;
    cursor_position = target_start + (column < target_length ? column : target_length);
    ensure_cursor_visible();
}

static void save_file(void) {
    if (read_only_reason) return;
    leafos_result_t result = leafos_write_file(
        file_path, text_length(file_path), document, document_length
    );
    save_error = 0;
    if (result < 0) {
        save_error = leafos_strerror(result);
    } else if (leafos_sync() < 0) {
        save_error = "Write completed but disk sync failed";
    }
    if (save_error) {
        saved = 0;
        modified = 1;
    } else {
        saved = 1;
        modified = 0;
    }
}

static void resize_window(unsigned long width, unsigned long height) {
    edit_width = width;
    edit_height = height;
    columns = (edit_width - 32) / 9;
    if (columns > 64) columns = 64;
    visible_lines = (SAVE_Y - 68) / EDIT_LINE_HEIGHT;
    if (visible_lines > 29) visible_lines = 29;
    ensure_cursor_visible();
    redraw();
}

int main(int argc, char **argv) {
    if (argc < 2 || text_length(argv[1]) == 0
        || text_length(argv[1]) > LEAFOS_MAX_SYSCALL_PATH) {
        return 1;
    }
    for (unsigned long index = 0; index < text_length(argv[1]); ++index) {
        file_path[index] = argv[1][index];
    }
    file_path[text_length(argv[1])] = '\0';

    leafos_result_t read_result = leafos_read_file(
        file_path, text_length(file_path), document, sizeof(document)
    );
    if (read_result >= 0) {
        document_length = (unsigned long)read_result;
        // A full read may be just a prefix. Never replace the unseen suffix.
        if (document_length == sizeof(document)) {
            leafos_stat_t info;
            if (leafos_stat(file_path, text_length(file_path), &info, sizeof(info)) < 0) {
                read_only_reason = "Read only - could not verify file size";
            } else if (info.size != document_length) {
                read_only_reason = "Read only - showing first 4096 bytes";
            }
        }
    } else if (read_result != LEAFOS_ENOENT) {
        return 2;
    }
    leafos_result_t created = leafos_gui_create_window(
        LEAFOS_GUI_CENTER,
        LEAFOS_GUI_CENTER,
        edit_width,
        edit_height,
        "LeafOS Editor",
        12
    );
    if (created < 0) {
        return 3;
    }
    window_id = (leafos_u64)created;
    redraw();

    leafos_gui_event_t event;
    for (;;) {
        leafos_result_t result = leafos_gui_poll_event(&event, sizeof(event));
        if (result == LEAFOS_EAGAIN) {
            (void)leafos_sleep(1);
            continue;
        }
        if (result < 0) {
            leafos_exit(4);
        }
        if (event.kind == LEAFOS_GUI_EVENT_CLOSED) {
            leafos_exit(0);
        }
        if (event.kind == LEAFOS_GUI_EVENT_RESIZED) {
            resize_window(event.x_or_key, event.y);
            continue;
        }
        if (event.kind == LEAFOS_GUI_EVENT_CLICK &&
            (event.buttons & LEAFOS_MOUSE_BUTTON_LEFT) &&
            event.x_or_key >= SAVE_X && event.x_or_key < SAVE_X + 96 &&
            event.y >= SAVE_Y && event.y < SAVE_Y + 22) {
            save_file();
            redraw();
            continue;
        }
        if (event.kind != LEAFOS_GUI_EVENT_KEY) {
            continue;
        }
        unsigned long key = event.x_or_key;
        if (key == 0x13) {
            save_file();
        } else if (key == 0x1b) {
            (void)leafos_gui_close_window(window_id);
            leafos_exit(saved || !modified ? 0 : 1);
        } else if (key == '\n') {
            insert_byte('\n');
        } else if (key == '\t') {
            insert_byte(' ');
            insert_byte(' ');
        } else if (key == 0x08) {
            backspace();
        } else if (key == 0x86) {
            delete_byte();
        } else if (key == 0x80) {
            if (cursor_position != 0) {
                --cursor_position;
                ensure_cursor_visible();
            }
        } else if (key == 0x81) {
            if (cursor_position < document_length) {
                ++cursor_position;
                ensure_cursor_visible();
            }
        } else if (key == 0x82) {
            move_vertical(-1);
        } else if (key == 0x83) {
            move_vertical(1);
        } else if (key == 0x84) {
            cursor_position = line_start(cursor_position);
        } else if (key == 0x85) {
            cursor_position = line_end(cursor_position);
        } else if (key >= 0x20 && key <= 0x7e) {
            insert_byte((unsigned char)key);
        }
        redraw();
    }
}
