#include "../shared/net.h"

_Static_assert(sizeof(leafos_gui_event_t) == 32, "GUI event ABI mismatch");
_Static_assert(sizeof(leafos_gui_text_row_t) == 96, "GUI row ABI mismatch");
_Static_assert(sizeof(leafos_task_info_t) == 72, "task info ABI mismatch");

#define SHELL_WIDTH 900
#define SHELL_HEIGHT 590
#define OUTPUT_START_Y 74
#define OUTPUT_LINE_HEIGHT 15
#define SCROLLBACK_BYTES 32768
#define MAX_COLUMNS 512
#define CHUNK_COLUMNS 64
static unsigned long visible_rows, columns;
static unsigned long shell_width, shell_height;
#define INPUT_CAPACITY 255
#define HISTORY_CAPACITY 8
#define TOKEN_CAPACITY 36
#define COMMAND_ARGUMENT_CAPACITY 17
#define INPUT_BACKUP_FD 13
#define OUTPUT_BACKUP_FD 14
#define ERROR_BACKUP_FD 15
#define COLOR_BACKGROUND 0x101923
#define COLOR_TEXT 0xd9e4ef
#define COLOR_PROMPT 0x67d2ac
#define COLOR_MUTED 0x8fa4ba
#define KEY_PAGE_UP 0x87
#define KEY_PAGE_DOWN 0x88
#define WHEEL_LINES 3

typedef struct {
    char bytes[INPUT_CAPACITY + 1];
    unsigned long length;
    unsigned long cursor;
} input_line_t;

typedef enum {
    TOKEN_WORD,
    TOKEN_PIPE,
    TOKEN_INPUT,
    TOKEN_OUTPUT
} token_kind_t;

typedef struct {
    token_kind_t kind;
    char *text;
} token_t;

typedef struct {
    char *arguments[COMMAND_ARGUMENT_CAPACITY];
    unsigned long count;
    const char *input_path;
    const char *output_path;
} command_t;

static leafos_u64 window_id;
static char scrollback[SCROLLBACK_BYTES];
static leafos_gui_text_row_t gui_text_rows[LEAFOS_GUI_TEXT_ROW_CAPACITY];
static unsigned long output_length;
static unsigned long last_displayed_rows;
static unsigned long scroll_offset;
static leafos_u64 output_color = COLOR_TEXT;
static int inverse_mouse_scroll;
static unsigned long history_count;
static unsigned long history_next;
static unsigned long history_browse = HISTORY_CAPACITY;
static char history[HISTORY_CAPACITY][INPUT_CAPACITY + 1];
static unsigned long history_lengths[HISTORY_CAPACITY];
static char history_draft[INPUT_CAPACITY + 1];
static unsigned long history_draft_length;
static char current_directory[LEAFOS_MAX_SYSCALL_PATH + 1] = "/";

static int run_external(command_t *command, int run_command);
static void clear_bytes(char *bytes, unsigned long count);
static void output_bytes(const char *bytes, unsigned long length);

static unsigned long text_length(const char *text) {
    unsigned long length = 0;
    while (text[length] != '\0') {
        ++length;
    }
    return length;
}

static void output_task_name(const leafos_task_info_t *task) {
    unsigned long length = 0;
    while (length < sizeof(task->name) && task->name[length] != '\0') {
        ++length;
    }
    output_bytes((const char *)task->name, length);
}

static int text_equal(const char *left, const char *right) {
    unsigned long index = 0;
    while (left[index] != '\0' && right[index] != '\0') {
        if (left[index] != right[index]) {
            return 0;
        }
        ++index;
    }
    return left[index] == right[index];
}

static void clear_input_line(input_line_t *line) {
    clear_bytes(line->bytes, sizeof(line->bytes));
    line->length = 0;
    line->cursor = 0;
    history_browse = HISTORY_CAPACITY;
}

static int text_has_suffix(const char *text, const char *suffix) {
    unsigned long text_size = text_length(text);
    unsigned long suffix_size = text_length(suffix);
    if (text_size < suffix_size) {
        return 0;
    }
    for (unsigned long index = 0; index < suffix_size; ++index) {
        if (text[text_size - suffix_size + index] != suffix[index]) {
            return 0;
        }
    }
    return 1;
}

static void copy_text(char *destination, const char *source, unsigned long capacity) {
    unsigned long index = 0;
    while (index + 1 < capacity && source[index] != '\0') {
        destination[index] = source[index];
        ++index;
    }
    if (capacity != 0) {
        destination[index] = '\0';
    }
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

static void clear_bytes(char *bytes, unsigned long count) {
    for (unsigned long index = 0; index < count; ++index) {
        bytes[index] = 0;
    }
}

#include "terminal.h"
#include "shell_clipboard.h"

static void output_text(const char *text) {
    output_bytes(text, text_length(text));
}

static void echo_command_line(const input_line_t *line) {
    unsigned long directory_length = text_length(current_directory);
    unsigned long directory_start = directory_length > 38 ? directory_length - 38 : 0;
    output_bytes(
        current_directory + directory_start,
        directory_length - directory_start
    );
    output_text("$ ");
    output_bytes(line->bytes, line->length);
    output_text("\n");
}

static unsigned long wrapped_rows(void) {
    unsigned long rows = 1, col = 0;
    for (unsigned long i = 0; i < output_length; ++i) {
        if (scrollback[i] == '\n') {
            ++rows;
            col = 0;
        } else if (++col > columns) {
            ++rows;
            col = 1;
        }
    }
    return rows;
}

static void build_prompt(char *prompt, const input_line_t *line) {
    unsigned long limit = columns / 2;
    if (limit + 2 >= columns) limit = columns - 3;
    unsigned long length = text_length(current_directory);
    unsigned long shown = length < limit ? length : limit;
    for (unsigned long i = 0; i < shown; ++i)
        prompt[i] = current_directory[length - shown + i];
    prompt[shown++] = '$';
    prompt[shown++] = ' ';
    unsigned long available = columns - shown;
    prompt_col = shown;
    unsigned long caret = char_count(line->bytes, 0, line->cursor);
    if (!marked.prompt || (!marked.dragging && marked.anchor == marked.focus))
        prompt_start = at_column(line->bytes, 0, line->length,
                                 caret >= available ? caret - available + 1 : 0);
    unsigned long index = prompt_start;
    int selected = marked.prompt && marked.anchor != marked.focus;
    for (unsigned long i = 0; i < available; ++i) {
        unsigned char c = index < line->length ? line->bytes[index] : ' ';
        prompt[shown + i] = index == line->cursor && !selected ? '_' : c >= 128 ? '?' : c;
        if (index < line->length) index = next_char(line->bytes, index, line->length);
        else ++index;
    }
    if (selected && mark_last() > prompt_start) {
        unsigned long left = char_count(line->bytes, prompt_start, mark_first());
        unsigned long right = char_count(line->bytes, prompt_start, mark_last());
        if (right > available) right = available;
        if (left < right) highlight(last_displayed_rows, shown + left, right - left, 1);
    }
}

static void flush_rows(unsigned long *count) {
    if (*count) leafos_gui_draw_text_rows(window_id, gui_text_rows, *count);
    *count = 0;
}

// The syscall transports at most 32 chunks of 64 bytes per call.
static void add_row(unsigned long *count, unsigned long row, unsigned long offset, const char *text,
                    unsigned long length, leafos_u64 color) {
    for (unsigned long col = 0; col < length; col += CHUNK_COLUMNS) {
        if (*count == LEAFOS_GUI_TEXT_ROW_CAPACITY) flush_rows(count);
        leafos_gui_text_row_t *entry = &gui_text_rows[(*count)++];
        entry->x = 16 + (offset + col) * 9;
        entry->y = OUTPUT_START_Y + row * OUTPUT_LINE_HEIGHT;
        entry->color = color;
        entry->length = length - col < CHUNK_COLUMNS ? length - col : CHUNK_COLUMNS;
        for (unsigned long i = 0; i < entry->length; ++i)
            entry->text[i] = text[col + i];
    }
}

static void draw_prompt(const input_line_t *line, unsigned long *count) {
    char prompt[MAX_COLUMNS];
    build_prompt(prompt, line);
    add_row(count, last_displayed_rows, 0, prompt, columns, COLOR_PROMPT);
    flush_rows(count);
}

static void redraw_prompt(const input_line_t *line) {
    unsigned long count = 0;
    draw_prompt(line, &count);
}

static void redraw(const input_line_t *line) {
    unsigned long total = wrapped_rows();
    unsigned long rows = total < visible_rows ? total : visible_rows;
    if (scroll_offset > total - rows) scroll_offset = total - rows;
    unsigned long skip = total - rows - scroll_offset;
    unsigned long count = 0, row = 0, start = 0;

    unsigned long extra = LEAFOS_GUI_RETAINED_TEXT_CAPACITY - 1 - (rows + 1) * ((columns + 63) / 64);
    leafos_gui_frame(window_id, 1);
    leafos_gui_draw_rect(window_id, 0, 40, shell_width, shell_height - 40, COLOR_BACKGROUND);
    if (clip_message) {
        unsigned long n = text_length(clip_message);
        add_row(&count, 0, 0, clip_message, n < columns ? n : columns, COLOR_MUTED);
        gui_text_rows[0].y = 50;
    }
    for (unsigned long i = 0; i <= output_length && row < rows; ++i) {
        int newline = i == output_length || scrollback[i] == '\n';
        if (!newline && i - start < columns) continue;
        if (skip) --skip;
        else {
            displayed[row].start = start;
            displayed[row].end = i;
            // Reserve enough retained text slots for every row and the prompt.
            for (unsigned long j = start; j < i;) {
                ink_t style = inks[j];
                unsigned long end = j + 1;
                while (end < i && inks[end].fg == style.fg && inks[end].bg == style.bg) ++end;
                if (end < i) {
                    if (extra) --extra;
                    else end = i;
                }
                if (style.bg != COLOR_BACKGROUND)
                    leafos_gui_draw_rect(window_id, 16 + (j - start) * 9,
                        OUTPUT_START_Y + row * OUTPUT_LINE_HEIGHT, (end - j) * 9,
                        OUTPUT_LINE_HEIGHT, style.bg);
                add_row(&count, row, j - start, scrollback + j, end - j,
                        style.fg == DEFAULT_INK ? output_color : style.fg);
                j = end;
            }
            ++row;
        }
        start = i + newline;
    }
    last_displayed_rows = rows;
    highlight_output();
    if (line) draw_prompt(line, &count);
    else flush_rows(&count);
    leafos_gui_frame(window_id, 0);
}

static void print_u64(leafos_u64 value) {
    char digits[24];
    unsigned long count = 0;
    do {
        digits[count++] = (char)('0' + value % 10);
        value /= 10;
    } while (value != 0 && count < sizeof(digits));
    while (count != 0) {
        char digit = digits[--count];
        output_bytes(&digit, 1);
    }
}

static void print_two_digits(leafos_u64 value) {
    if (value < 10) {
        output_text("0");
    }
    print_u64(value);
}

static void print_error(const char *operation, leafos_result_t error) {
    output_text(operation);
    output_text(": error ");
    if (error < 0) {
        output_text("-");
        print_u64((leafos_u64)(-error));
        output_text(" (");
        output_text(leafos_strerror(error));
        output_text(")");
    } else {
        print_u64((leafos_u64)error);
    }
    output_text("\n");
}


static leafos_result_t create_pipe(int *read_fd, int *write_fd) {
    leafos_u64 read_descriptor = 0;
    leafos_u64 write_descriptor = 0;
    leafos_result_t result = leafos_pipe(&read_descriptor, &write_descriptor);
    if (result < 0) {
        return result;
    }
    *read_fd = (int)read_descriptor;
    *write_fd = (int)write_descriptor;
    return 0;
}

static void set_dns(const command_t *command) {
    unsigned ip = 0;
    const char *value = command->count == 3 ? command->arguments[2] : "";
    if (command->count > 3 || (command->count == 3 && !text_equal(value, "dhcp")
            && (!parse_ip(&value, &ip) || *value || !ip))) {
        output_text("usage: set dns [IPv4|dhcp]\n");
        return;
    }
    leafos_result_t result = command->count == 3 ? leafos_dns_server(1, ip) : 0;
    if (!result) result = leafos_dns_server(0, 0);
    if (result < 0) {
        print_error("set dns", result);
        return;
    }
    output_text("DNS  ");
    for (int shift = 24; shift >= 0; shift -= 8) {
        print_u64((result >> shift) & 255);
        output_text(shift ? "." : "\n");
    }
}

static int resolve_path(const char *path, char output[LEAFOS_MAX_SYSCALL_PATH + 1]) {
    char combined[LEAFOS_MAX_SYSCALL_PATH * 2 + 2];
    unsigned long combined_length = 0;
    if (path[0] == '/') {
        copy_text(combined, path, sizeof(combined));
    } else {
        unsigned long directory_length = text_length(current_directory);
        if (directory_length + text_length(path) + 2 > sizeof(combined)) {
            return 0;
        }
        for (unsigned long index = 0; index < directory_length; ++index) {
            combined[combined_length++] = current_directory[index];
        }
        if (combined_length == 0 || combined[combined_length - 1] != '/') {
            combined[combined_length++] = '/';
        }
        for (unsigned long index = 0; path[index] != '\0'; ++index) {
            combined[combined_length++] = path[index];
        }
        combined[combined_length] = '\0';
    }

    unsigned long output_length = 1;
    output[0] = '/';
    output[1] = '\0';
    const char *cursor = combined;
    while (*cursor != '\0') {
        while (*cursor == '/') {
            ++cursor;
        }
        const char *component = cursor;
        while (*cursor != '\0' && *cursor != '/') {
            ++cursor;
        }
        unsigned long component_length = (unsigned long)(cursor - component);
        if (component_length == 0
            || (component_length == 1 && component[0] == '.')) {
            continue;
        }
        if (component_length == 2 && component[0] == '.' && component[1] == '.') {
            if (output_length > 1) {
                while (output_length > 1 && output[output_length - 1] != '/') {
                    --output_length;
                }
                if (output_length > 1) {
                    --output_length;
                }
                output[output_length] = '\0';
            }
            continue;
        }
        unsigned long extra = component_length + (output_length > 1 ? 1 : 0);
        if (output_length + extra > LEAFOS_MAX_SYSCALL_PATH) {
            return 0;
        }
        if (output_length > 1) {
            output[output_length++] = '/';
        }
        for (unsigned long index = 0; index < component_length; ++index) {
            output[output_length++] = component[index];
        }
        output[output_length] = '\0';
    }
    return 1;
}

static int resolve_program_path(
    const char *name,
    int from_run_command,
    char output[LEAFOS_MAX_SYSCALL_PATH + 1]
) {
    char path[LEAFOS_MAX_SYSCALL_PATH + 1];
    unsigned long length = text_length(name);
    int has_slash = 0;
    for (unsigned long index = 0; index < length; ++index) {
        if (name[index] == '/') {
            has_slash = 1;
        }
    }
    if (!from_run_command && !has_slash && name[0] != '/') {
        const char prefix[] = "/apps/";
        unsigned long prefix_length = sizeof(prefix) - 1;
        if (prefix_length + length + 5 > sizeof(path)) {
            return 0;
        }
        for (unsigned long index = 0; index < prefix_length; ++index) {
            path[index] = prefix[index];
        }
        for (unsigned long index = 0; index < length; ++index) {
            path[prefix_length + index] = name[index];
        }
        path[prefix_length + length] = '\0';
    } else {
        copy_text(path, name, sizeof(path));
    }
    if (!text_has_suffix(path, ".app") && !text_has_suffix(path, ".bin")) {
        unsigned long path_length = text_length(path);
        if (path_length + 5 > sizeof(path)) {
            return 0;
        }
        path[path_length++] = '.';
        path[path_length++] = 'a';
        path[path_length++] = 'p';
        path[path_length++] = 'p';
        path[path_length] = '\0';
    }
    return resolve_path(path, output);
}

static int parse_u64(const char *text, leafos_u64 *value) {
    if (*text == '\0') {
        return 0;
    }
    leafos_u64 result = 0;
    for (unsigned long index = 0; text[index] != '\0'; ++index) {
        if (text[index] < '0' || text[index] > '9') {
            return 0;
        }
        unsigned digit = (unsigned)(text[index] - '0');
        if (result > (0xffffffffffffffffULL - digit) / 10) {
            return 0;
        }
        result = result * 10 + digit;
    }
    *value = result;
    return 1;
}

static int list_directory(const char *path) {
    char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
    char output[LEAFOS_MAX_SYSCALL_BUFFER];
    if (!resolve_path(path, resolved)) {
        output_text("ls: path too long\n");
        return 0;
    }
    leafos_result_t count = leafos_list_dir(
        resolved, text_length(resolved), output, sizeof(output)
    );
    if (count < 0) {
        print_error("ls", count);
        return 0;
    }
    output_bytes(output, (unsigned long)count);
    return 1;
}

static int read_file(const char *path, char *buffer, unsigned long capacity, unsigned long *length) {
    char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
    if (!resolve_path(path, resolved)) {
        return 0;
    }
    leafos_result_t result = leafos_read_file(
        resolved, text_length(resolved), buffer, capacity
    );
    if (result < 0) {
        print_error("read", result);
        return 0;
    }
    *length = (unsigned long)result;
    return 1;
}

static void show_sysinfo(const char *heading) {
    leafos_sysinfo_t info = {0};
    leafos_result_t result = leafos_sysinfo(&info, sizeof(info));
    if (result < 0) {
        print_error("sysinfo", result);
        return;
    }
    output_text(heading);
    leafos_u64 seconds = info.uptime_ticks / LEAFOS_TICKS_PER_SECOND;
    output_text("\nUptime: ");
    print_u64(seconds / 86400);
    output_text("d ");
    print_two_digits((seconds / 3600) % 24);
    output_text(":");
    print_two_digits((seconds / 60) % 60);
    output_text(":");
    print_two_digits(seconds % 60);
    if (info.ram_total_bytes && info.ram_free_bytes <= info.ram_total_bytes) {
        output_text("\nRAM used: ");
        print_u64((info.ram_total_bytes - info.ram_free_bytes) / 1024);
        output_text(" / ");
        print_u64(info.ram_total_bytes / 1024);
        output_text(" KiB");
    }
    output_text("\nHeap mapped: ");
    print_u64(info.heap_mapped_bytes / 1024);
    output_text(" KiB\nScheduled tasks: ");
    print_u64(info.active_task_count);
    output_text("/");
    print_u64(info.max_task_count);
    output_text("\nCPUs online: ");
    print_u64(info.cpu_count);
    output_text("\n");
}

static const char *task_state_name(leafos_u64 state) {
    switch (state) {
    case 0: return "Ready";
    case 1: return "Running";
    case 2: return "Blocked";
    case 3: return "Sleeping";
    case 4: return "Terminated";
    default: return "Unknown";
    }
}

static const char *task_type_name(leafos_u64 flags) {
    if ((flags & 1) != 0) {
        return "idle";
    }
    return (flags & 2) != 0 ? "user" : "kernel";
}

static unsigned long decimal_width(leafos_u64 value) {
    unsigned long width = 1;
    while (value >= 10) {
        value /= 10;
        ++width;
    }
    return width;
}

static void pad_field(unsigned long used, unsigned long width, char fill) {
    while (used++ < width) append_output(fill);
}

static void task_number(leafos_u64 value, unsigned long width) {
    pad_field(decimal_width(value), width, ' ');
    print_u64(value);
    output_text("  ");
}

static void task_label(const char *text, unsigned long width) {
    output_text(text);
    pad_field(text_length(text), width, ' ');
    output_text("  ");
}

static unsigned long task_snapshot_count(leafos_task_info_t *tasks) {
    leafos_result_t count = leafos_task_list(
        tasks, LEAFOS_MAX_TASKS * sizeof(*tasks)
    );
    if (count < 0) {
        print_error("ps", count);
        return 0;
    }
    if ((unsigned long)count > LEAFOS_MAX_TASKS) {
        output_text("ps: invalid task list\n");
        return 0;
    }
    return (unsigned long)count;
}

static void show_process_list(void) {
    leafos_task_info_t tasks[LEAFOS_MAX_TASKS];
    unsigned long count = task_snapshot_count(tasks);
    for (unsigned long index = 1; index < count; ++index) {
        leafos_task_info_t current = tasks[index];
        unsigned long position = index;
        while (position != 0 && tasks[position - 1].id > current.id) {
            tasks[position] = tasks[position - 1];
            --position;
        }
        tasks[position] = current;
    }
    unsigned long pid_width = 3, parent_width = 4, exit_width = 4;
    const leafos_u64 no_exit = 0xffffffffffffffffULL;
    for (unsigned long index = 0; index < count; ++index) {
        const leafos_task_info_t *task = &tasks[index];
        unsigned long width = decimal_width(task->id);
        if (width > pid_width) pid_width = width;
        width = decimal_width(task->parent_id);
        if (width > parent_width) parent_width = width;
        if (task->exit_code != no_exit) {
            width = decimal_width(task->exit_code);
            if (width > exit_width) exit_width = width;
        }
    }
    pad_field(3, pid_width, ' ');
    output_text("PID  ");
    pad_field(4, parent_width, ' ');
    output_text("PPID  ");
    task_label("STATE", 10);
    pad_field(4, exit_width, ' ');
    output_text("EXIT  TYPE    NAME\n");
    pad_field(0, pid_width, '-');
    output_text("  ");
    pad_field(0, parent_width, '-');
    output_text("  ----------  ");
    pad_field(0, exit_width, '-');
    output_text("  ------  ----\n");
    for (unsigned long index = 0; index < count; ++index) {
        leafos_task_info_t *task = &tasks[index];
        task_number(task->id, pid_width);
        task_number(task->parent_id, parent_width);
        task_label(task_state_name(task->state), 10);
        if (task->exit_code == no_exit) {
            pad_field(1, exit_width, ' ');
            output_text("-  ");
        } else {
            task_number(task->exit_code, exit_width);
        }
        task_label(task_type_name(task->flags), 6);
        output_task_name(task);
        output_text("\n");
    }
    if (count == LEAFOS_MAX_TASKS) {
        output_text("showing up to 64 task records\n");
    }
    print_u64(count);
    output_text(" scheduled task(s).\n");
}

static void show_software_info(void) {
    leafos_task_info_t tasks[LEAFOS_MAX_TASKS];
    unsigned long count = task_snapshot_count(tasks);
    unsigned long ready = 0;
    unsigned long running = 0;
    unsigned long blocked = 0;
    unsigned long sleeping = 0;
    for (unsigned long index = 0; index < count; ++index) {
        switch (tasks[index].state) {
        case 0: ++ready; break;
        case 1: ++running; break;
        case 2: ++blocked; break;
        case 3: ++sleeping; break;
        default: break;
        }
    }
    output_text("Software state\nScheduler: ");
    print_u64(ready + running + blocked + sleeping);
    output_text(" active task(s) (");
    print_u64(ready);
    output_text(" ready, ");
    print_u64(running);
    output_text(" running, ");
    print_u64(blocked);
    output_text(" blocked, ");
    print_u64(sleeping);
    output_text(" sleeping)\nTimer: ");
    print_u64(LEAFOS_TICKS_PER_SECOND);
    output_text(" Hz\n");
    char entries[LEAFOS_MAX_SYSCALL_BUFFER];
    leafos_result_t listed = leafos_list_dir("/", 1, entries, sizeof(entries));
    output_text("ext2 data disk: ");
    output_text(listed < 0 ? "unavailable\n" : "mounted\n");
}

static void cpuid(unsigned int leaf, unsigned int subleaf, unsigned int *a,
    unsigned int *b, unsigned int *c, unsigned int *d) {
    __asm__ volatile(
        "cpuid"
        : "=a"(*a), "=b"(*b), "=c"(*c), "=d"(*d)
        : "a"(leaf), "c"(subleaf)
    );
}

static void show_hardware_info(void) {
    unsigned int a, b, c, d;
    char vendor[13];
    cpuid(0, 0, &a, &b, &c, &d);
    for (unsigned int index = 0; index < 4; ++index) {
        vendor[index] = (char)(b >> (index * 8));
        vendor[index + 4] = (char)(d >> (index * 8));
        vendor[index + 8] = (char)(c >> (index * 8));
    }
    vendor[12] = '\0';
    output_text("Hardware information\nCPU vendor: ");
    output_text(vendor);
    output_text("\nCPU: ");
    cpuid(0x80000000u, 0, &a, &b, &c, &d);
    if (a >= 0x80000004u) {
        char brand[49];
        for (unsigned int index = 0; index < 3; ++index) {
            cpuid(0x80000002u + index, 0, &a, &b, &c, &d);
            unsigned int values[4] = { a, b, c, d };
            for (unsigned int register_index = 0; register_index < 4; ++register_index) {
                for (unsigned int byte_index = 0; byte_index < 4; ++byte_index) {
                    brand[index * 16 + register_index * 4 + byte_index] =
                        (char)(values[register_index] >> (byte_index * 8));
                }
            }
        }
        brand[48] = '\0';
        unsigned long brand_length = 48;
        while (brand_length != 0 && brand[brand_length - 1] == ' ') {
            brand[--brand_length] = '\0';
        }
        output_bytes(brand, brand_length);
    } else {
        output_text("unknown CPU");
    }
    output_text("\nArchitecture: x86_64\n");
    leafos_sysinfo_t info;
    info.battery = 0;
    if (leafos_sysinfo(&info, sizeof(info)) >= 0 && (info.battery & LEAFOS_BATTERY_PRESENT)) {
        output_text("Battery: ");
        leafos_u64 percent = LEAFOS_BATTERY_PERCENT(info.battery);
        if (percent != LEAFOS_BATTERY_UNKNOWN) {
            print_u64(percent);
            output_text("% ");
        }
        output_text(leafos_battery_mode(info.battery));
        if (info.battery & LEAFOS_BATTERY_CRITICAL) output_text(" (critical)");
        output_text("\n");
    }
    char report[512];
    leafos_result_t length = leafos_hwinfo(report, sizeof(report));
    if (length < 0) {
        print_error("hwinfo", length);
    } else {
        output_bytes(report, (unsigned long)length);
    }
}

static void show_os_info(void) {
    output_text(
        "Operating system\nSystem: LeafOS\nShell: " LEAFOS_SHELL_VERSION "\n"
        "Architecture: x86_64\nFirmware interface: UEFI\n"
    );
}

static int parse_color(const char *text, leafos_u64 *color) {
    static const struct {
        const char *name;
        leafos_u64 value;
    } colors[] = {
        { "green", 0x67d2ac }, { "white", 0xd9e4ef }, { "red", 0xff6b6b },
        { "yellow", 0xffd27a }, { "cyan", 0x67d9e8 }, { "default", COLOR_TEXT },
    };
    for (unsigned long index = 0; index < sizeof(colors) / sizeof(colors[0]); ++index) {
        if (text_equal(text, colors[index].name)) {
            *color = colors[index].value;
            return 1;
        }
    }
    if (text[0] != '#' || text_length(text) != 7) {
        return 0;
    }
    leafos_u64 value = 0;
    for (unsigned long index = 1; index < 7; ++index) {
        char digit = text[index];
        unsigned int nibble;
        if (digit >= '0' && digit <= '9') {
            nibble = (unsigned int)(digit - '0');
        } else if (digit >= 'a' && digit <= 'f') {
            nibble = (unsigned int)(digit - 'a') + 10;
        } else if (digit >= 'A' && digit <= 'F') {
            nibble = (unsigned int)(digit - 'A') + 10;
        } else {
            return 0;
        }
        value = (value << 4) | nibble;
    }
    *color = value;
    return 1;
}

static void history_record(const input_line_t *line) {
    if (line->length == 0) {
        history_browse = HISTORY_CAPACITY;
        return;
    }
    if (history_count != 0) {
        unsigned long previous = (history_next + HISTORY_CAPACITY - 1) % HISTORY_CAPACITY;
        if (history_lengths[previous] == line->length) {
            unsigned long index = 0;
            while (index < line->length && history[previous][index] == line->bytes[index]) {
                ++index;
            }
            if (index == line->length) {
                history_browse = HISTORY_CAPACITY;
                return;
            }
        }
    }
    for (unsigned long index = 0; index < line->length; ++index) {
        history[history_next][index] = line->bytes[index];
    }
    history[history_next][line->length] = '\0';
    history_lengths[history_next] = line->length;
    history_next = (history_next + 1) % HISTORY_CAPACITY;
    if (history_count < HISTORY_CAPACITY) {
        ++history_count;
    }
    history_browse = HISTORY_CAPACITY;
}

static void line_replace(input_line_t *line, const char *text, unsigned long length) {
    if (length > INPUT_CAPACITY) {
        length = INPUT_CAPACITY;
    }
    for (unsigned long index = 0; index < length; ++index) {
        line->bytes[index] = text[index];
    }
    line->length = length;
    line->cursor = length;
    line->bytes[length] = '\0';
}

static int tokenize(const char *input, token_t *tokens, unsigned long *token_count) {
    static char token_storage[INPUT_CAPACITY + 1];
    unsigned long read = 0;
    unsigned long write = 0;
    unsigned long count = 0;

    while (input[read] != '\0') {
        while (input[read] == ' ' || input[read] == '\t') {
            ++read;
        }
        if (input[read] == '\0') {
            break;
        }
        if (count == TOKEN_CAPACITY) {
            return 0;
        }
        char symbol = input[read];
        if (symbol == '|') {
            tokens[count++] = (token_t){ TOKEN_PIPE, 0 };
            ++read;
            continue;
        }
        if (symbol == '<') {
            tokens[count++] = (token_t){ TOKEN_INPUT, 0 };
            ++read;
            continue;
        }
        if (symbol == '>') {
            tokens[count++] = (token_t){ TOKEN_OUTPUT, 0 };
            ++read;
            continue;
        }

        unsigned long word_start = write;
        char quote = 0;
        while (input[read] != '\0') {
            char byte = input[read];
            if (quote == 0 && (byte == ' ' || byte == '\t' || byte == '|'
                    || byte == '<' || byte == '>')) {
                break;
            }
            if (byte == '\\' && quote != '\'' && input[read + 1] != '\0') {
                ++read;
                token_storage[write++] = input[read++];
            } else if (byte == '\'' || byte == '"') {
                if (quote == 0) {
                    quote = byte;
                    ++read;
                } else if (quote == byte) {
                    quote = 0;
                    ++read;
                } else {
                    token_storage[write++] = input[read++];
                }
            } else {
                token_storage[write++] = input[read++];
            }
            if (write >= sizeof(token_storage) - 1) {
                return 0;
            }
        }
        if (quote != 0) {
            return 0;
        }
        token_storage[write++] = '\0';
        tokens[count++] = (token_t){ TOKEN_WORD, &token_storage[word_start] };
    }
    *token_count = count;
    return 1;
}

static int parse_commands(
    const char *line,
    command_t commands[2],
    unsigned long *command_count
) {
    token_t tokens[TOKEN_CAPACITY];
    unsigned long token_count = 0;
    if (!tokenize(line, tokens, &token_count)) {
        return 0;
    }
    unsigned long stage = 0;
    unsigned long stages = 1;
    for (unsigned long index = 0; index < token_count; ++index) {
        token_t token = tokens[index];
        if (token.kind == TOKEN_PIPE) {
            if (stages != 1) {
                return 0;
            }
            stages = 2;
            stage = 1;
            continue;
        }
        if (token.kind == TOKEN_INPUT || token.kind == TOKEN_OUTPUT) {
            if (index + 1 >= token_count || tokens[index + 1].kind != TOKEN_WORD) {
                return 0;
            }
            const char **target = token.kind == TOKEN_INPUT
                ? &commands[stage].input_path
                : &commands[stage].output_path;
            if (*target != 0) {
                return 0;
            }
            *target = tokens[++index].text;
            continue;
        }
        if (commands[stage].count == COMMAND_ARGUMENT_CAPACITY) {
            return 0;
        }
        commands[stage].arguments[commands[stage].count++] = token.text;
    }
    if (commands[0].count == 0 || (stages == 2 && commands[1].count == 0)) {
        return 0;
    }
    if (stages == 2 && (commands[0].output_path != 0 || commands[1].input_path != 0)) {
        return 0;
    }
    *command_count = stages;
    return 1;
}

static int is_builtin(const char *name) {
    return text_equal(name, "help") || text_equal(name, "clear")
        || text_equal(name, "cls") || text_equal(name, "clr")
        || text_equal(name, "echo") || text_equal(name, "ls")
        || text_equal(name, "dir") || text_equal(name, "diskls")
        || text_equal(name, "cat") || text_equal(name, "diskcat")
        || text_equal(name, "mkdir")
        || text_equal(name, "rm") || text_equal(name, "rmdir")
        || text_equal(name, "write") || text_equal(name, "diskwrite")
        || text_equal(name, "mem")
        || text_equal(name, "uptime") || text_equal(name, "sleep")
        || text_equal(name, "ps") || text_equal(name, "processes")
        || text_equal(name, "kill")
        || text_equal(name, "info") || text_equal(name, "shutdown")
        || text_equal(name, "sd")
        || text_equal(name, "cd") || text_equal(name, "pwd")
        || text_equal(name, "run") || text_equal(name, "diskrun")
        || text_equal(name, "edit") || text_equal(name, "set")
        || text_equal(name, "settings");
}

static void echo_arguments(const command_t *command) {
    int escapes = command->count > 1 && text_equal(command->arguments[1], "-e");
    unsigned long first = escapes ? 2 : 1;
    for (unsigned long i = first; i < command->count; ++i) {
        if (i != first) output_text(" ");
        const char *s = command->arguments[i];
        if (!escapes) {
            output_text(s);
            continue;
        }
        while (*s) {
            char c = *s++;
            if (c == '\\' && *s) {
                switch (*s++) {
                case 'e': case 'E': c = 27; break;
                case 'n': c = '\n'; break;
                case 'r': c = '\r'; break;
                case 't': c = '\t'; break;
                case 'b': c = '\b'; break;
                case '\\': break;
                default: --s; break;
                }
            }
            output_bytes(&c, 1);
        }
    }
    output_text("\n");
}

static void command_help(void) {
    output_text(
        "help\n  Show this list of commands and examples.\n"
        "clear | cls | clr\n  Clear output and scrollback.\n"
        "echo [-e] <text>\n  Try echo -e '\\e[32mgreen\\e[0m' for ANSI colors.\n"
        "ls [path] | dir [path]\n  List a directory; defaults to pwd.\n"
        "diskls [path]\n  List a directory on the ext2 data disk.\n"
        "cat <path> | diskcat <path>\n  Print a file (up to 4096 bytes).\n"
        "cd [path] | pwd\n  Change or print the current directory.\n"
        "mkdir <path>\n  Create an ext2 directory.\n"
        "rm <path> | rmdir <path>\n  Remove a file or an empty directory.\n"
        "write <path> [text ...]\n  Create or replace an ext2 text file.\n"
        "diskwrite <path> [text ...]\n  Alias for write.\n"
        "edit <path>\n  Open a file in the text editor.\n"
        "mem | uptime\n  Show memory/tasks or elapsed system time.\n"
        "sleep <seconds>\n  Wait for 0-3600 seconds.\n"
        "ps | processes\n  List PID, parent, state, exit, type, and name.\n"
        "kill <pid>\n  Terminate a task. Ctrl+C interrupts the foreground command.\n"
        "info [-os|-sw|-hw]\n  Show system, OS, software, or hardware details.\n"
        "ip | ifconfig | ping <host> [count]\n  Inspect the interface or send ICMP echoes.\n"
        "ip static <IPv4/prefix> <gateway> | ip dhcp\n  Set a temporary address or restart DHCP (root).\n"
        "fetch [--quiet] [--resume] http[s]://<host>[:port][/path] [-o file]\n"
        "  Print the response or save its body. --quiet hides download progress and summary.\n"
        "  Retry with --resume and the same -o file to continue a partial download.\n"
        "nc <host> <port> [text] | nc -l <port> [text]\n  Connect or accept one TCP stream.\n"
        "run <app> [args] | diskrun <app> [args]\n  Run an app and wait for it.\n"
        "<app> [args]\n  Run an app from /apps by its name.\n"
        "run app < file | run app > file | app1 | app2\n  Redirect or pipe app I/O.\n"
        "set col <name|#RRGGBB>\n  Set text color.\n"
        "set res <width>:<height>\n  Report/change display resolution (boot-only).\n"
        "set mouse inverse\n  Toggle mouse-wheel scroll direction.\n"
        "set dns [IPv4|dhcp]\n  Show or change DNS (default 1.1.1.1).\n"
        "shutdown | sd\n  Power off the system.\n"
        "Keys: Up/Down history, PgUp/PgDn or wheel scroll, Esc returns live.\n"
    );
}

static void command_builtin(command_t *command, input_line_t *line) {
    char *name = command->arguments[0];
    if (text_equal(name, "help")) {
        command_help();
    } else if (text_equal(name, "clear") || text_equal(name, "cls")
        || text_equal(name, "clr")) {
        clear_console_output();
    } else if (text_equal(name, "echo")) {
        echo_arguments(command);
    } else if (text_equal(name, "pwd")) {
        output_text(current_directory);
        output_text("\n");
    } else if (text_equal(name, "cd")) {
        char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
        const char *path = command->count < 2 ? "/" : command->arguments[1];
        if (!resolve_path(path, resolved)) {
            output_text("cd: path too long\n");
        } else {
            // Spawned programs inherit the directory used for relative paths.
            leafos_result_t result = leafos_chdir(resolved, text_length(resolved));
            if (result < 0) {
                print_error("cd", result);
            } else {
                copy_text(current_directory, resolved, sizeof(current_directory));
            }
        }
    } else if (text_equal(name, "ls") || text_equal(name, "dir")
        || text_equal(name, "diskls")) {
        (void)list_directory(command->count < 2 ? current_directory : command->arguments[1]);
    } else if (text_equal(name, "cat") || text_equal(name, "diskcat")) {
        if (command->count < 2) {
            output_text("usage: cat <path>\n");
        } else {
            char contents[LEAFOS_MAX_SYSCALL_BUFFER];
            unsigned long length = 0;
            if (read_file(command->arguments[1], contents, sizeof(contents), &length)) {
                output_bytes(contents, length);
                if (length != 0 && contents[length - 1] != '\n') {
                    output_text("\n");
                }
            }
        }
    } else if (text_equal(name, "mkdir") || text_equal(name, "rm")
        || text_equal(name, "rmdir")) {
        if (command->count < 2) {
            output_text("usage: mkdir|rm|rmdir <path>\n");
        } else {
            char path[LEAFOS_MAX_SYSCALL_PATH + 1];
            if (!resolve_path(command->arguments[1], path)) {
                output_text("path too long\n");
            } else {
                leafos_result_t result = text_equal(name, "mkdir")
                    ? leafos_mkdir(path, text_length(path))
                    : leafos_remove(path, text_length(path), text_equal(name, "rmdir"));
                if (result < 0) {
                    print_error(name, result);
                } else {
                    output_text("ok\n");
                }
            }
        }
    } else if (text_equal(name, "write") || text_equal(name, "diskwrite")) {
        if (command->count < 2) {
            output_text("usage: write <path> [text ...]\n");
        } else {
            char path[LEAFOS_MAX_SYSCALL_PATH + 1];
            char contents[LEAFOS_MAX_SYSCALL_BUFFER];
            unsigned long length = 0;
            if (!resolve_path(command->arguments[1], path)) {
                output_text("path too long\n");
            } else {
                for (unsigned long index = 2; index < command->count; ++index) {
                    if (index != 2 && length < sizeof(contents)) {
                        contents[length++] = ' ';
                    }
                    unsigned long word_length = text_length(command->arguments[index]);
                    if (word_length > sizeof(contents) - length) {
                        length = sizeof(contents) + 1;
                        break;
                    }
                    for (unsigned long byte = 0; byte < word_length; ++byte) {
                        contents[length++] = command->arguments[index][byte];
                    }
                }
                if (length > sizeof(contents)) {
                    output_text("write: content exceeds 4096 bytes\n");
                } else {
                    leafos_result_t result = leafos_write_file(
                        path, text_length(path), contents, length
                    );
                    if (result < 0) {
                        print_error("write", result);
                    } else {
                        output_text("written\n");
                    }
                }
            }
        }
    } else if (text_equal(name, "mem")) {
        show_sysinfo("Memory and task summary");
    } else if (text_equal(name, "ps") || text_equal(name, "processes")) {
        show_process_list();
    } else if (text_equal(name, "uptime")) {
        leafos_sysinfo_t info;
        leafos_result_t result = leafos_sysinfo(&info, sizeof(info));
        if (result < 0) {
            print_error("uptime", result);
        } else {
            leafos_u64 seconds = info.uptime_ticks / LEAFOS_TICKS_PER_SECOND;
            output_text("Uptime: ");
            print_u64(seconds / 86400);
            output_text("d ");
            print_two_digits((seconds / 3600) % 24);
            output_text(":");
            print_two_digits((seconds / 60) % 60);
            output_text(":");
            print_two_digits(seconds % 60);
            output_text("\n");
        }
    } else if (text_equal(name, "sleep")) {
        leafos_u64 seconds;
        if (command->count < 2 || !parse_u64(command->arguments[1], &seconds)) {
            output_text("usage: sleep <seconds>\n");
        } else if (seconds > LEAFOS_MAX_SLEEP_SECONDS) {
            output_text("sleep: duration too long\n");
        } else {
            leafos_result_t result = leafos_sleep(seconds * LEAFOS_TICKS_PER_SECOND);
            if (result < 0) {
                print_error("sleep", result);
            }
        }
    } else if (text_equal(name, "kill")) {
        leafos_u64 task_id;
        if (command->count < 2 || !parse_u64(command->arguments[1], &task_id)) {
            output_text("usage: kill <task-id>\n");
        } else {
            leafos_result_t result = leafos_kill(task_id);
            if (result < 0) {
                print_error("kill", result);
            } else {
                output_text("termination requested\n");
            }
        }
    } else if (text_equal(name, "info")) {
        if (command->count == 1) {
            show_os_info();
            show_sysinfo("LeafOS system overview");
            show_software_info();
            show_hardware_info();
        } else if (text_equal(command->arguments[1], "-os")) {
            show_os_info();
        } else if (text_equal(command->arguments[1], "-hw")) {
            show_hardware_info();
        } else if (text_equal(command->arguments[1], "-sw")) {
            show_software_info();
        } else {
            output_text("usage: info [-os|-sw|-hw]\n");
        }
    } else if (text_equal(name, "set") || text_equal(name, "settings")) {
        if (command->count >= 2 && text_equal(command->arguments[1], "dns")) {
            set_dns(command);
        } else if (command->count >= 3 && text_equal(command->arguments[1], "col")) {
            leafos_u64 color;
            if (parse_color(command->arguments[2], &color)) {
                output_color = color;
                output_text("text color updated\n");
            } else {
                output_text("use green, white, red, yellow, cyan, default, or #RRGGBB\n");
            }
        } else if (command->count >= 3 && text_equal(command->arguments[1], "res")) {
            char *resolution = command->arguments[2];
            char *separator = 0;
            for (unsigned long index = 0; resolution[index] != '\0'; ++index) {
                if (resolution[index] == ':') {
                    separator = &resolution[index];
                    break;
                }
            }
            if (separator == 0 || separator == resolution || separator[1] == '\0') {
                output_text("usage: set res <width>:<height>\n");
            } else {
                int valid = 1;
                for (char *digit = resolution; digit < separator; ++digit) {
                    if (*digit < '0' || *digit > '9') valid = 0;
                }
                for (char *digit = separator + 1; *digit != '\0'; ++digit) {
                    if (*digit < '0' || *digit > '9') valid = 0;
                }
                if (!valid) {
                    output_text("usage: set res <width>:<height>\n");
                } else {
                    output_text("resolution is selected by UEFI at boot and cannot be changed yet\n");
                }
            }
        } else if (command->count >= 3
            && text_equal(command->arguments[1], "mouse")
            && text_equal(command->arguments[2], "inverse")) {
            inverse_mouse_scroll = !inverse_mouse_scroll;
            output_text(inverse_mouse_scroll
                ? "mouse scrolling: natural\n"
                : "mouse scrolling: standard\n");
        } else {
            output_text("usage: set col <color> | set res <w>:<h> | set mouse inverse | set dns [IPv4|dhcp]\n");
        }
    } else if (text_equal(name, "edit")) {
        if (command->count < 2) {
            output_text("usage: edit <path>\n");
        } else {
            char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
            if (!resolve_path(command->arguments[1], resolved)) {
                output_text("edit: path too long\n");
            } else {
                command->arguments[1] = resolved;
                (void)run_external(command, 0);
            }
        }
    } else if (text_equal(name, "shutdown") || text_equal(name, "sd")) {
        leafos_shutdown();
    } else if (text_equal(name, "run") || text_equal(name, "diskrun")) {
        if (command->count < 2) {
            output_text("usage: run <path> [arguments ...]\n");
        } else {
            (void)run_external(command, 1);
        }
    }
    (void)line;
}

static int prepare_program(
    const command_t *command,
    int run_command,
    char path[LEAFOS_MAX_SYSCALL_PATH + 1],
    const char *arguments[16],
    unsigned long *argument_count
) {
    unsigned long first_argument = run_command ? 2 : 1;
    const char *name = command->arguments[run_command ? 1 : 0];
    if (!resolve_program_path(name, run_command, path)) {
        return 0;
    }
    *argument_count = 0;
    for (unsigned long index = first_argument; index < command->count; ++index) {
        if (*argument_count == 16) {
            return 0;
        }
        arguments[(*argument_count)++] = command->arguments[index];
    }
    return 1;
}

static leafos_result_t spawn_with_io(
    const char *path,
    const char *const *arguments,
    unsigned long argument_count,
    int input_fd,
    int output_fd,
    int error_fd,
    leafos_u64 *task_id
) {
    int input_saved = 0;
    int output_saved = 0;
    int error_saved = 0;
    leafos_result_t result = 0;
    if (input_fd >= 0) {
        result = leafos_dup2(LEAFOS_STDIN, INPUT_BACKUP_FD);
        if (result < 0) {
            return result;
        }
        input_saved = 1;
        result = leafos_dup2((leafos_u64)input_fd, LEAFOS_STDIN);
        if (result < 0) {
            goto restore;
        }
    }
    if (output_fd >= 0) {
        result = leafos_dup2(LEAFOS_STDOUT, OUTPUT_BACKUP_FD);
        if (result < 0) {
            goto restore;
        }
        output_saved = 1;
        result = leafos_dup2((leafos_u64)output_fd, LEAFOS_STDOUT);
        if (result < 0) {
            goto restore;
        }
    }
    if (error_fd >= 0) {
        result = leafos_dup2(LEAFOS_STDERR, ERROR_BACKUP_FD);
        if (result < 0) {
            goto restore;
        }
        error_saved = 1;
        result = leafos_dup2((leafos_u64)error_fd, LEAFOS_STDERR);
        if (result < 0) {
            goto restore;
        }
    }
    result = leafos_spawn_with_arguments_and_fd_closes(
        path,
        text_length(path),
        arguments,
        argument_count,
        LEAFOS_CLOEXEC_ALL_NONSTANDARD_FDS
    );
    if (result >= 0) {
        *task_id = (leafos_u64)result;
    }

restore:
    if (error_saved) {
        (void)leafos_dup2(ERROR_BACKUP_FD, LEAFOS_STDERR);
        (void)leafos_close(ERROR_BACKUP_FD);
    }
    if (output_saved) {
        (void)leafos_dup2(OUTPUT_BACKUP_FD, LEAFOS_STDOUT);
        (void)leafos_close(OUTPUT_BACKUP_FD);
    }
    if (input_saved) {
        (void)leafos_dup2(INPUT_BACKUP_FD, LEAFOS_STDIN);
        (void)leafos_close(INPUT_BACKUP_FD);
    }
    return result;
}

static int feed_input(int write_fd, const char *data, unsigned long length) {
    unsigned long position = 0;
    while (position < length) {
        unsigned long chunk = length - position;
        if (chunk > 256) {
            chunk = 256;
        }
        leafos_result_t written = leafos_fd_write(
            (leafos_u64)write_fd, data + position, chunk
        );
        if (written <= 0) {
            return 0;
        }
        position += (unsigned long)written;
    }
    return 1;
}

static void resize_window(unsigned long width, unsigned long height, const input_line_t *line);

// Pump both directions so an app waiting for a key can display its prompt first.
// The shell owns the focused window. Only its foreground pipeline receives keys.
static int read_output_pipe(
    int read_fd,
    int input_fd,
    leafos_u64 first_task,
    leafos_u64 second_task,
    const char *output_path,
    char contents[LEAFOS_MAX_SYSCALL_BUFFER],
    unsigned long *contents_length,
    int *overflow
) {
    char buffer[256];
    static char pending[LEAFOS_CLIPBOARD_MAX_BYTES];
    unsigned long pending_length = 0;
    int eof = 0;
    int dirty = 0;
    int ok = 1;
    *contents_length = 0;
    *overflow = 0;
    for (;;) {
        leafos_result_t count = leafos_fd_try_read(read_fd, buffer, sizeof(buffer));
        if (count == 0) break;
        leafos_gui_event_t event;
        leafos_result_t event_status = leafos_gui_poll_event(&event, sizeof(event));
        if (event_status == 0) {
            if (event.kind == LEAFOS_GUI_EVENT_CLOSED) leafos_exit(0);
            if (event.kind == LEAFOS_GUI_EVENT_RESIZED)
                resize_window(event.x_or_key, event.y, NULL);
            // Keep interrupts available even after EOF or when stdin is full.
            if (event.kind == LEAFOS_GUI_EVENT_KEY && event.x_or_key == 0x03) {
                output_text("^C\n");
                leafos_u64 tasks[] = { first_task, second_task };
                for (unsigned i = 0; i < 2; ++i) {
                    if (!tasks[i]) continue;
                    leafos_result_t result = leafos_kill(tasks[i]);
                    if (result < 0 && result != LEAFOS_ENOENT)
                        print_error("kill", result);
                }
                ok = 0;
                break;
            }
            if (dirty && event.kind == LEAFOS_GUI_EVENT_CLICK) redraw(NULL);
            if (shell_pointer(&event, NULL) ||
                (event.kind == LEAFOS_GUI_EVENT_KEY &&
                 shell_chord(event.x_or_key, NULL, input_fd >= 0 && !eof ? pending : NULL, &pending_length))) {
                redraw(NULL);
            } else if (event.kind == LEAFOS_GUI_EVENT_KEY && input_fd >= 0 && !eof) {
                if (event.x_or_key == 0x04) { // Ctrl+D
                    eof = 1;
                } else if (pending_length < sizeof(pending)) {
                    pending[pending_length++] = (char)event.x_or_key;
                }
            }
        }
        if (pending_length) {
            leafos_result_t sent = leafos_fd_try_write(input_fd, pending, pending_length);
            if (sent > 0) {
                pending_length -= (unsigned long)sent;
                move_bytes(pending, pending + sent, pending_length);
            } else if (sent != LEAFOS_EAGAIN) {
                pending_length = 0;
                eof = 1;
            }
        }
        if (eof && !pending_length && input_fd >= 0) {
            leafos_close(input_fd);
            input_fd = -1;
        }
        if (count == LEAFOS_EAGAIN) {
            if (dirty) redraw(NULL);
            dirty = 0;
            if (event_status == LEAFOS_EAGAIN) (void)leafos_sleep(1);
            continue;
        }
        if (count < 0) {
            print_error("pipe read", count);
            ok = 0;
            break;
        }
        if (output_path != 0) {
            unsigned long available = LEAFOS_MAX_SYSCALL_BUFFER - *contents_length;
            unsigned long copied = (unsigned long)count < available
                ? (unsigned long)count
                : available;
            for (unsigned long index = 0; index < copied; ++index) {
                contents[*contents_length + index] = buffer[index];
            }
            *contents_length += copied;
            if (copied != (unsigned long)count) {
                *overflow = 1;
            }
        } else {
            unmark();
            output_bytes(buffer, (unsigned long)count);
            dirty = 1;
        }
    }
    if (input_fd >= 0) leafos_close(input_fd);
    unmark();
    clear_bytes(pending, sizeof(pending));
    mode = PLAIN;
    reset_style();
    return ok;
}

static void wait_for_task(leafos_u64 task_id) {
    leafos_u64 status = 0;
    leafos_result_t waited = leafos_wait(task_id, &status);
    if (waited < 0) {
        print_error("wait", waited);
    } else if (status != 0) {
        output_text("program exited with status ");
        print_u64(status);
        output_text("\n");
    }
}

// GUI editors consume window events, not stdin. Keep the prompt available
// while they are open. Explicit redirection still uses the normal pipe path.
static int launch_editor(const command_t *command, const char *path,
                         const char *const *arguments, unsigned long count) {
    if (command->input_path || command->output_path ||
        (!text_equal(path, "/apps/edit.app") && !text_equal(path, "/apps/textedit.app")))
        return 0;
    leafos_result_t task = leafos_spawn_detached(path, text_length(path), arguments, count);
    if (task < 0) print_error("editor", task);
    return 1;
}

static int run_external(command_t *command, int run_command) {
    char path[LEAFOS_MAX_SYSCALL_PATH + 1];
    const char *arguments[16];
    unsigned long argument_count = 0;
    if (!prepare_program(command, run_command, path, arguments, &argument_count)) {
        output_text("invalid program path or too many arguments\n");
        return 0;
    }

    if (launch_editor(command, path, arguments, argument_count)) return 1;

    int output_read = -1;
    int output_write = -1;
    int input_read = -1;
    int input_write = -1;
    char input_data[LEAFOS_MAX_SYSCALL_BUFFER];
    unsigned long input_length = 0;
    if (command->input_path != 0
        && !read_file(command->input_path, input_data, sizeof(input_data), &input_length)) {
        return 0;
    }
    if (create_pipe(&output_read, &output_write) < 0) {
        output_text("could not create output pipe\n");
        return 0;
    }
    if (create_pipe(&input_read, &input_write) < 0) {
        (void)leafos_close(output_read);
        (void)leafos_close(output_write);
        output_text("could not create input pipe\n");
        return 0;
    }

    leafos_u64 task_id = 0;
    leafos_result_t spawned = spawn_with_io(
        path,
        arguments,
        argument_count,
        input_read,
        output_write,
        output_write,
        &task_id
    );
    if (input_read >= 0) {
        (void)leafos_close(input_read);
    }
    (void)leafos_close(output_write);
    if (spawned < 0) {
        if (input_write >= 0) {
            (void)leafos_close(input_write);
        }
        (void)leafos_close(output_read);
        print_error("run", spawned);
        return 0;
    }
    if (command->input_path != 0) {
        int fed = feed_input(input_write, input_data, input_length);
        (void)leafos_close(input_write);
        input_write = -1;
        if (!fed) {
            output_text("input pipe write failed\n");
        }
    }

    char output_data[LEAFOS_MAX_SYSCALL_BUFFER];
    unsigned long output_length = 0;
    int overflow = 0;
    int read_ok = read_output_pipe(
        output_read,
        input_write,
        task_id,
        0,
        command->output_path,
        output_data,
        &output_length,
        &overflow
    );
    (void)leafos_close(output_read);
    wait_for_task(task_id);
    if (command->output_path != 0 && read_ok) {
        char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
        if (overflow) {
            output_text("redirection output exceeds 4096 bytes\n");
        } else if (!resolve_path(command->output_path, resolved)) {
            output_text("redirection path too long\n");
        } else {
            leafos_result_t result = leafos_write_file(
                resolved,
                text_length(resolved),
                output_data,
                output_length
            );
            if (result < 0) {
                print_error("redirect", result);
            }
        }
    }
    return read_ok;
}

static int run_pipeline(command_t commands[2]) {
    char first_path[LEAFOS_MAX_SYSCALL_PATH + 1];
    char second_path[LEAFOS_MAX_SYSCALL_PATH + 1];
    const char *first_arguments[16];
    const char *second_arguments[16];
    unsigned long first_count = 0;
    unsigned long second_count = 0;
    if (!prepare_program(&commands[0], text_equal(commands[0].arguments[0], "run"),
            first_path, first_arguments, &first_count)
        || !prepare_program(&commands[1], text_equal(commands[1].arguments[0], "run"),
            second_path, second_arguments, &second_count)) {
        output_text("invalid pipeline command\n");
        return 0;
    }

    int middle_read = -1;
    int middle_write = -1;
    int output_read = -1;
    int output_write = -1;
    int input_read = -1;
    int input_write = -1;
    char input_data[LEAFOS_MAX_SYSCALL_BUFFER];
    unsigned long input_length = 0;
    if (commands[0].input_path != 0
        && !read_file(commands[0].input_path, input_data, sizeof(input_data), &input_length)) {
        return 0;
    }
    if (create_pipe(&middle_read, &middle_write) < 0) {
        output_text("could not create pipeline\n");
        return 0;
    }
    if (create_pipe(&output_read, &output_write) < 0) {
        (void)leafos_close(middle_read);
        (void)leafos_close(middle_write);
        output_text("could not create pipeline output\n");
        return 0;
    }
    if (create_pipe(&input_read, &input_write) < 0) {
        (void)leafos_close(middle_read);
        (void)leafos_close(middle_write);
        (void)leafos_close(output_read);
        (void)leafos_close(output_write);
        output_text("could not create pipeline input\n");
        return 0;
    }

    leafos_u64 second_task = 0;
    leafos_result_t second_spawn = spawn_with_io(
        second_path,
        second_arguments,
        second_count,
        middle_read,
        output_write,
        output_write,
        &second_task
    );
    if (second_spawn < 0) {
        if (input_read >= 0) {
            (void)leafos_close(input_read);
        }
        if (input_write >= 0) {
            (void)leafos_close(input_write);
        }
        (void)leafos_close(middle_read);
        (void)leafos_close(middle_write);
        (void)leafos_close(output_read);
        (void)leafos_close(output_write);
        output_text("could not start second pipeline command\n");
        return 0;
    }
    leafos_u64 first_task = 0;
    leafos_result_t first_spawn = spawn_with_io(
        first_path,
        first_arguments,
        first_count,
        input_read,
        middle_write,
        output_write,
        &first_task
    );
    if (input_read >= 0) {
        (void)leafos_close(input_read);
    }
    (void)leafos_close(middle_read);
    (void)leafos_close(middle_write);
    (void)leafos_close(output_write);

    if (first_spawn < 0) {
        if (input_write >= 0) {
            (void)leafos_close(input_write);
        }
        output_text("could not start first pipeline command\n");
        input_write = -1;
    } else if (commands[0].input_path != 0) {
        if (!feed_input(input_write, input_data, input_length)) {
            output_text("pipeline input write failed\n");
        }
        (void)leafos_close(input_write);
        input_write = -1;
    }

    char output_data[LEAFOS_MAX_SYSCALL_BUFFER];
    unsigned long output_length = 0;
    int overflow = 0;
    int read_ok = read_output_pipe(
        output_read,
        input_write,
        first_task,
        second_task,
        commands[1].output_path,
        output_data,
        &output_length,
        &overflow
    );
    (void)leafos_close(output_read);
    if (first_spawn >= 0) {
        wait_for_task(first_task);
    }
    wait_for_task(second_task);
    if (commands[1].output_path != 0 && read_ok) {
        char resolved[LEAFOS_MAX_SYSCALL_PATH + 1];
        if (overflow) {
            output_text("redirection output exceeds 4096 bytes\n");
        } else if (!resolve_path(commands[1].output_path, resolved)) {
            output_text("redirection path too long\n");
        } else {
            leafos_result_t result = leafos_write_file(
                resolved,
                text_length(resolved),
                output_data,
                output_length
            );
            if (result < 0) {
                print_error("redirect", result);
            }
        }
    }
    return read_ok;
}

static void execute_line(input_line_t *line) {
    command_t commands[2] = { 0 };
    unsigned long command_count = 0;
    if (!parse_commands(line->bytes, commands, &command_count)) {
        output_text("syntax error\n");
        return;
    }
    if (command_count == 1 && commands[0].input_path == 0
        && commands[0].output_path == 0
        && is_builtin(commands[0].arguments[0])
        && !(commands[0].count == 1 && text_equal(commands[0].arguments[0], "settings"))) {
        command_builtin(&commands[0], line);
        return;
    }
    if (command_count == 1) {
        (void)run_external(
            &commands[0],
            text_equal(commands[0].arguments[0], "run")
        );
        return;
    }
    if (is_builtin(commands[0].arguments[0]) && !text_equal(commands[0].arguments[0], "run")) {
        output_text("built-ins in a pipeline must use their /apps command\n");
        return;
    }
    if (is_builtin(commands[1].arguments[0]) && !text_equal(commands[1].arguments[0], "run")) {
        output_text("built-ins in a pipeline must use their /apps command\n");
        return;
    }
    (void)run_pipeline(commands);
}

static void input_insert(input_line_t *line, unsigned char byte) {
    if (line->length == INPUT_CAPACITY) {
        return;
    }
    move_bytes(
        line->bytes + line->cursor + 1,
        line->bytes + line->cursor,
        line->length - line->cursor
    );
    line->bytes[line->cursor++] = (char)byte;
    line->length++;
    line->bytes[line->length] = '\0';
    history_browse = HISTORY_CAPACITY;
}

static void input_backspace(input_line_t *line) {
    if (line->cursor == 0) {
        return;
    }
    unsigned long prev = prev_char(line->bytes, line->cursor);
    move_bytes(
        line->bytes + prev,
        line->bytes + line->cursor,
        line->length - line->cursor
    );
    line->length -= line->cursor - prev;
    line->cursor = prev;
    line->bytes[line->length] = '\0';
    history_browse = HISTORY_CAPACITY;
}

static void input_delete(input_line_t *line) {
    if (line->cursor == line->length) {
        return;
    }
    unsigned long next = next_char(line->bytes, line->cursor, line->length);
    move_bytes(line->bytes + line->cursor, line->bytes + next, line->length - next);
    line->length -= next - line->cursor;
    line->bytes[line->length] = '\0';
    history_browse = HISTORY_CAPACITY;
}

static void history_older(input_line_t *line) {
    if (history_count == 0) {
        return;
    }
    if (history_browse == HISTORY_CAPACITY) {
        history_draft_length = line->length;
        for (unsigned long index = 0; index < line->length; ++index) {
            history_draft[index] = line->bytes[index];
        }
        history_draft[history_draft_length] = '\0';
        history_browse = 0;
    } else if (history_browse + 1 < history_count) {
        ++history_browse;
    }
    unsigned long entry = (history_next + HISTORY_CAPACITY - 1 - history_browse)
        % HISTORY_CAPACITY;
    line_replace(line, history[entry], history_lengths[entry]);
}

static void history_newer(input_line_t *line) {
    if (history_browse == HISTORY_CAPACITY) {
        return;
    }
    if (history_browse == 0) {
        history_browse = HISTORY_CAPACITY;
        line_replace(line, history_draft, history_draft_length);
        return;
    }
    --history_browse;
    unsigned long entry = (history_next + HISTORY_CAPACITY - 1 - history_browse)
        % HISTORY_CAPACITY;
    line_replace(line, history[entry], history_lengths[entry]);
}

static int event_wheel_delta(const leafos_gui_event_t *event) {
    unsigned int value = (unsigned int)event->wheel_delta[0]
        | ((unsigned int)event->wheel_delta[1] << 8)
        | ((unsigned int)event->wheel_delta[2] << 16)
        | ((unsigned int)event->wheel_delta[3] << 24);
    return (int)value;
}

static void scroll_output(input_line_t *line, int delta) {
    long long adjustment = delta;
    if (inverse_mouse_scroll) adjustment = -adjustment;
    unsigned long total = wrapped_rows();
    unsigned long maximum = total > visible_rows
        ? total - visible_rows
        : 0;
    if (scroll_offset > maximum) {
        scroll_offset = maximum;
    }
    if (adjustment > 0) {
        unsigned long increase = (unsigned long)adjustment;
        scroll_offset = increase > maximum - scroll_offset
            ? maximum
            : scroll_offset + increase;
    } else if (adjustment < 0) {
        unsigned long decrease = (unsigned long)(-adjustment);
        scroll_offset = decrease > scroll_offset ? 0 : scroll_offset - decrease;
    }
    redraw(line);
}

static void resize_window(unsigned long width, unsigned long height, const input_line_t *line) {
    shell_width = width;
    shell_height = height;
    columns = width >= 68 ? (width - 32) / 9 : 4;
    if (columns > MAX_COLUMNS) columns = MAX_COLUMNS;
    visible_rows = height >= OUTPUT_START_Y + 30
        ? (height - OUTPUT_START_Y - 15) / OUTPUT_LINE_HEIGHT : 1;
    unsigned long chunks = (columns + CHUNK_COLUMNS - 1) / CHUNK_COLUMNS;
    unsigned long capacity = (LEAFOS_GUI_RETAINED_TEXT_CAPACITY - 1) / chunks - 1;
    if (visible_rows > capacity) visible_rows = capacity;
    redraw(line);
}

int main(void) {
    leafos_result_t created = leafos_gui_create_window(
        LEAFOS_GUI_CENTER,
        LEAFOS_GUI_CENTER,
        SHELL_WIDTH,
        SHELL_HEIGHT,
        "Shell",
        5
    );
    if (created < 0) {
        return 1;
    }
    window_id = (leafos_u64)created;
    output_text("LeafOS shell. Type help to see available commands\n");

    input_line_t line = { { 0 }, 0, 0 };
    resize_window(SHELL_WIDTH, SHELL_HEIGHT, &line);
    leafos_gui_event_t event;
    for (;;) {
        leafos_result_t result = leafos_gui_poll_event(&event, sizeof(event));
        if (result == LEAFOS_EAGAIN) {
            // Yield alone immediately selects the shell again on an idle CPU.
            (void)leafos_sleep(1);
            continue;
        }
        if (result < 0) {
            leafos_exit(2);
        }
        if (event.kind == LEAFOS_GUI_EVENT_CLOSED) {
            leafos_exit(0);
        }
        if (event.kind == LEAFOS_GUI_EVENT_RESIZED) {
            resize_window(event.x_or_key, event.y, &line);
            continue;
        }
        if (shell_pointer(&event, &line)) {
            redraw(&line);
            continue;
        }
        if (event.kind == LEAFOS_GUI_EVENT_MOUSE) {
            int wheel_delta = event_wheel_delta(&event);
            if (wheel_delta != 0) {
                scroll_output(&line, wheel_delta * WHEEL_LINES);
            }
            continue;
        }
        if (event.kind != LEAFOS_GUI_EVENT_KEY) {
            continue;
        }
        unsigned long key = event.x_or_key;
        if (shell_chord(key, &line, NULL, NULL)) {
            if (key == LEAFOS_KEY_CTRL_SHIFT_V || key == 0x16) scroll_offset = 0;
            redraw(&line);
            continue;
        }
        int repaint = marked.anchor != marked.focus || clip_message != NULL;
        if (marked.prompt && marked.anchor != marked.focus &&
            (key == 8 || key == 0x86 || (key >= 32 && key <= 126))) {
            char byte = (char)key;
            replace_input(&line, &byte, key == 8 || key == 0x86 ? 0 : 1);
            redraw(&line);
            continue;
        }
        unmark();
        if (key == KEY_PAGE_UP) {
            scroll_output(&line, (int)visible_rows);
            continue;
        } else if (key == KEY_PAGE_DOWN) {
            scroll_output(&line, -(int)visible_rows);
            continue;
        } else if (key == 0x1b && scroll_offset != 0) {
            scroll_offset = 0;
            redraw(&line);
            continue;
        }
        if (scroll_offset != 0) {
            scroll_offset = 0;
            redraw(&line);
        }
        if (key == '\n') {
            input_line_t submitted = line;
            history_record(&line);
            echo_command_line(&submitted);
            clear_input_line(&line);
            redraw(&line);
            execute_line(&submitted);
            mode = PLAIN;
            reset_style();
            cursor = output_length;
            clear_input_line(&line);
            redraw(&line);
            continue;
        } else if (key == 0x08) {
            input_backspace(&line);
        } else if (key == 0x86) {
            input_delete(&line);
        } else if (key == 0x80) {
            if (line.cursor != 0) {
                line.cursor = prev_char(line.bytes, line.cursor);
            }
        } else if (key == 0x81) {
            if (line.cursor < line.length) {
                line.cursor = next_char(line.bytes, line.cursor, line.length);
            }
        } else if (key == 0x84) {
            line.cursor = 0;
        } else if (key == 0x85) {
            line.cursor = line.length;
        } else if (key == 0x82) {
            history_older(&line);
        } else if (key == 0x83) {
            history_newer(&line);
        } else if (key >= 0x20 && key <= 0x7e) {
            input_insert(&line, (unsigned char)key);
        }
        if (repaint) redraw(&line);
        else redraw_prompt(&line);
    }
}
