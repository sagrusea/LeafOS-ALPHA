#include "leafos.h"

#define EDIT_WIDTH 920
#define EDIT_HEIGHT 620
#define EDIT_CAPACITY LEAFOS_MAX_SYSCALL_BUFFER
#define EDIT_COLUMNS 64
// The GUI retains 32 text entries, including the title, status and Save label.
#define VISIBLE_LINES 29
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
#define SAVE_X (EDIT_WIDTH - 116)
#define SAVE_Y (EDIT_HEIGHT - 47)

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
    } else if (line >= first_visible_line + VISIBLE_LINES) {
        first_visible_line = line - VISIBLE_LINES + 1;
    }
}

static void draw_text_line(
    unsigned long row,
    const char *text,
    unsigned long length,
    leafos_u64 color
) {
    char visible[EDIT_COLUMNS + 1];
    for (unsigned long index = 0; index < EDIT_COLUMNS; ++index) {
        visible[index] = ' ';
    }
    if (length > EDIT_COLUMNS) {
        length = EDIT_COLUMNS;
    }
    for (unsigned long index = 0; index < length; ++index) {
        unsigned char byte = (unsigned char)text[index];
        visible[index] = byte >= 0x20 && byte <= 0x7e ? (char)byte : '?';
    }
    visible[EDIT_COLUMNS] = '\0';
    (void)leafos_gui_draw_text(
        window_id,
        16,
        42 + row * EDIT_LINE_HEIGHT,
        visible,
        EDIT_COLUMNS,
        color
    );
}

static void redraw(void) {
    char title[EDIT_COLUMNS + 1];
    unsigned long path_length = text_length(file_path);
    const char *state = modified ? " *" : "  ";
    const char *suffix = read_only_reason ? "  Read only" : "  Ctrl+S saves";
    unsigned long state_length = text_length(state);
    unsigned long suffix_length = text_length(suffix);
    unsigned long max_path_length = EDIT_COLUMNS - state_length - suffix_length;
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
        window_id, 8, 8, EDIT_WIDTH - 24, EDIT_HEIGHT - 24, COLOR_BACKGROUND
    );
    (void)leafos_gui_draw_text(
        window_id, 16, 12, title, text_length(title), COLOR_ACCENT
    );

    unsigned long current_document_line = 0;
    unsigned long start = 0;
    while (current_document_line < first_visible_line && start < document_length) {
        if (document[start++] == '\n') {
            ++current_document_line;
        }
    }
    int past_end = 0;
    for (unsigned long row = 0; row < VISIBLE_LINES; ++row) {
        if (past_end) {
            draw_text_line(row, "", 0, COLOR_TEXT);
            continue;
        }
        unsigned long end = line_end(start);
        unsigned long length = end - start;
        char line[EDIT_COLUMNS + 1];
        unsigned long shown = length > EDIT_COLUMNS ? EDIT_COLUMNS : length;
        for (unsigned long index = 0; index < shown; ++index) {
            line[index] = document[start + index];
        }
        line[shown] = '\0';
        if (cursor_position >= start && cursor_position <= end
            && cursor_position - start < EDIT_COLUMNS) {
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
        window_id, 8, EDIT_HEIGHT - 47, EDIT_WIDTH - 24, 22, 0x1b2a38
    );
    const char *help = saved ? "Saved to disk" :
        "Left/Right move  Home/End line  Del erase  Esc quit";
    char failure[EDIT_COLUMNS + 1] = "Save failed - ";
    if (save_error) {
        unsigned long offset = text_length(failure);
        for (unsigned long i = 0; save_error[i] && offset < EDIT_COLUMNS; ++i) {
            failure[offset++] = save_error[i];
        }
        failure[offset] = 0;
        help = failure;
    }
    if (read_only_reason) {
        help = read_only_reason;
    }
    (void)leafos_gui_draw_text(
        window_id,
        16,
        EDIT_HEIGHT - 44,
        help,
        text_length(help),
        save_error ? 0xff9285 : saved ? COLOR_ACCENT : COLOR_MUTED
    );
    if (read_only_reason) {
        return;
    }
    (void)leafos_gui_draw_rect(window_id, SAVE_X, SAVE_Y, 96, 22, 0x245447);
    (void)leafos_gui_draw_text(window_id, SAVE_X + 8, SAVE_Y + 3, "Save", 4, COLOR_TEXT);
}

static void insert_byte(unsigned char byte) {
    if (read_only_reason) return;
    if (document_length == EDIT_CAPACITY) {
        return;
    }
    move_bytes(
        document + cursor_position + 1,
        document + cursor_position,
        document_length - cursor_position
    );
    document[cursor_position++] = (char)byte;
    ++document_length;
    modified = 1;
    saved = 0;
    ensure_cursor_visible();
}

static void backspace(void) {
    if (read_only_reason) return;
    if (cursor_position == 0) {
        return;
    }
    move_bytes(
        document + cursor_position - 1,
        document + cursor_position,
        document_length - cursor_position
    );
    --cursor_position;
    --document_length;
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
        EDIT_WIDTH,
        EDIT_HEIGHT,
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
