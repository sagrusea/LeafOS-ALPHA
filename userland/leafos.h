#ifndef LEAFOS_H
#define LEAFOS_H

typedef unsigned long leafos_size_t;
typedef unsigned long long leafos_u64;
typedef long long leafos_result_t;

#ifndef NULL
#define NULL ((void *)0)
#endif

#define LEAFOS_SYS_GET_TICKS 0
#define LEAFOS_SYS_EXIT 1
#define LEAFOS_SYS_WRITE 2
#define LEAFOS_SYS_READ 3
#define LEAFOS_SYS_READ_FILE 4
#define LEAFOS_SYS_WRITE_FILE 5
#define LEAFOS_SYS_YIELD 6
#define LEAFOS_SYS_SLEEP 7
#define LEAFOS_SYS_SPAWN 8
#define LEAFOS_SYS_WAIT 9
#define LEAFOS_SYS_SPAWN_WITH_ARGUMENTS 10
#define LEAFOS_SYS_FD_READ 11
#define LEAFOS_SYS_FD_WRITE 12
#define LEAFOS_SYS_PIPE 13
#define LEAFOS_SYS_CLOSE 14
#define LEAFOS_SYS_DUP2 15
#define LEAFOS_SYS_LIST_DIR 16
#define LEAFOS_SYS_GUI_CREATE_WINDOW 17
#define LEAFOS_SYS_GUI_POLL_EVENT 18
#define LEAFOS_SYS_GUI_CLOSE_WINDOW 19
#define LEAFOS_SYS_GUI_DRAW_RECT 20
#define LEAFOS_SYS_GUI_DRAW_TEXT 21
#define LEAFOS_SYS_MKDIR 22
#define LEAFOS_SYS_REMOVE 23
#define LEAFOS_SYS_KILL 24
#define LEAFOS_SYS_SYSINFO 25
#define LEAFOS_SYS_SHUTDOWN 26
#define LEAFOS_SYS_GUI_DRAW_TEXT_ROWS 27
#define LEAFOS_SYS_TASK_LIST 28
#define LEAFOS_SYS_OPEN 29
#define LEAFOS_SYS_SEEK 30
#define LEAFOS_SYS_MMAP 31
#define LEAFOS_SYS_MUNMAP 32
#define LEAFOS_SYS_MEMORY_LIMIT 33
#define LEAFOS_SYS_SURFACE_CREATE 34
#define LEAFOS_SYS_SURFACE_PRESENT 35
#define LEAFOS_SYS_SURFACE_DESTROY 36
#define LEAFOS_SYS_STAT 37
#define LEAFOS_SYS_FSTAT 38
#define LEAFOS_SYS_CHDIR 39
#define LEAFOS_SYS_GETCWD 40
#define LEAFOS_SYS_RENAME 41
#define LEAFOS_SYS_SYNC 42
#define LEAFOS_SYS_CLOCK_GETTIME 43
#define LEAFOS_SYS_GETTIMEOFDAY 44
#define LEAFOS_SYS_MPROTECT 45
#define LEAFOS_SYS_GETRANDOM 46
#define LEAFOS_SYS_CHMOD 47
#define LEAFOS_SYS_UMASK 48
#define LEAFOS_SYS_HWINFO 49
#define LEAFOS_SYS_GUI_FRAME 50
#define LEAFOS_SYS_AUDIO_WRITE 51
#define LEAFOS_SYS_FD_TRY_READ 52
#define LEAFOS_SYS_FD_TRY_WRITE 53
#define LEAFOS_SYS_SOCKET 54
#define LEAFOS_SYS_CONNECT 55
#define LEAFOS_SYS_BIND 56
#define LEAFOS_SYS_LISTEN 57
#define LEAFOS_SYS_ACCEPT 58
#define LEAFOS_SYS_NET_INFO 59
#define LEAFOS_SYS_PING 60
#define LEAFOS_SYS_NET_CONFIG 61
#define LEAFOS_SYS_RESOLVE 62
#define LEAFOS_SYS_DNS_SERVER 63
#define LEAFOS_SYS_PERF_SAMPLE 64
#define LEAFOS_SYS_CLIPBOARD_SET 65
#define LEAFOS_SYS_CLIPBOARD_GET 66
#define LEAFOS_SYS_CLIPBOARD_GET_VERSIONED 67
#define LEAFOS_CLIPBOARD_TEXT_PLAIN 1 /* text/plain;charset=utf-8 */
#define LEAFOS_CLIPBOARD_MAX_BYTES 16384
#define LEAFOS_AF_INET 2
#define LEAFOS_SOCK_STREAM 1
#define LEAFOS_IPPROTO_TCP 6

#define LEAFOS_GRND_NONBLOCK 1
#define LEAFOS_GRND_RANDOM 2

#define LEAFOS_FILE_TYPE_REGULAR 0
#define LEAFOS_FILE_TYPE_DIRECTORY 1

#define LEAFOS_CLOCK_REALTIME 0
#define LEAFOS_CLOCK_MONOTONIC 1

#define LEAFOS_MAX_SYSCALL_BUFFER 4096
#define LEAFOS_MAX_FILE_WRITE (64 * 1024)
#define LEAFOS_MAX_SYSCALL_PATH 255
#define LEAFOS_TICKS_PER_SECOND 100
#define LEAFOS_MAX_SYSCALL_SLEEP_TICKS 360000
#define LEAFOS_MAX_TASKS 64
#define LEAFOS_GUI_TEXT_ROW_CAPACITY 32
#define LEAFOS_GUI_RETAINED_TEXT_CAPACITY 1024
#define LEAFOS_GUI_CENTER ((leafos_size_t)-1)
#define LEAFOS_MAX_SLEEP_SECONDS \
    (LEAFOS_MAX_SYSCALL_SLEEP_TICKS / LEAFOS_TICKS_PER_SECOND)
#define LEAFOS_SYS_WALLPAPER 68
#define LEAFOS_SYS_SPAWN_DETACHED 69
#define LEAFOS_SHELL_VERSION "Ring 3 userland"
#define LEAFOS_GUI_EVENT_KEY 1
#define LEAFOS_GUI_EVENT_MOUSE 2
#define LEAFOS_GUI_EVENT_CLOSED 3
#define LEAFOS_GUI_EVENT_CLICK 4
#define LEAFOS_GUI_EVENT_RESIZED 5
#define LEAFOS_KEY_CTRL_SHIFT_C 0x89
#define LEAFOS_KEY_CTRL_SHIFT_V 0x8a
#define LEAFOS_KEY_CTRL_SHIFT_X 0x8b
#define LEAFOS_MOUSE_BUTTON_LEFT 1
#define LEAFOS_MOUSE_BUTTON_RIGHT 2
#define LEAFOS_MOUSE_BUTTON_MIDDLE 4
#define LEAFOS_STDIN 0
#define LEAFOS_STDOUT 1
#define LEAFOS_STDERR 2
#define LEAFOS_MAX_FDS 64
#define LEAFOS_CLOEXEC_ALL_NONSTANDARD_FDS 0xfffffffffffffff8ULL
#define LEAFOS_O_RDONLY 0
#define LEAFOS_O_WRONLY 1
#define LEAFOS_O_RDWR 2
#define LEAFOS_O_CREAT 0x40
#define LEAFOS_O_TRUNC 0x200
#define LEAFOS_SEEK_SET 0
#define LEAFOS_SEEK_CUR 1
#define LEAFOS_SEEK_END 2

/* Memory protection flags for mmap */
#define LEAFOS_PROT_READ 1
#define LEAFOS_PROT_WRITE 2
#define LEAFOS_PROT_EXEC 4

/* Memory mapping flags for mmap */
#define LEAFOS_MAP_SHARED 1
#define LEAFOS_MAP_PRIVATE 2
#define LEAFOS_MAP_FIXED 16
#define LEAFOS_MAP_ANONYMOUS 32
#define LEAFOS_MAP_ANON LEAFOS_MAP_ANONYMOUS

/*
 * GUI events: 1=key, 2=window-local mouse state, 3=window closed,
 * 4=window-local button press, 5=resized (x_or_key=width, y=height in pixels).
 * Mouse wheel_delta is a signed little-endian i32.
 */
typedef struct {
    leafos_u64 kind;
    leafos_u64 x_or_key;
    leafos_u64 y;
    unsigned char buttons;
    unsigned char wheel_delta[4];
    unsigned char reserved[3];
} leafos_gui_event_t;

typedef struct {
    leafos_u64 x;
    leafos_u64 y;
    leafos_u64 color;
    leafos_u64 length;
    unsigned char text[64];
} leafos_gui_text_row_t;

typedef struct {
    leafos_u64 id;
    leafos_u64 parent_id;
    leafos_u64 exit_code;
    leafos_u64 state;
    leafos_u64 flags;
    unsigned char name[32];
} leafos_task_info_t;

#define LEAFOS_ROOT_UID 0U
#define LEAFOS_CAP_SYS_BOOT (1ULL << 0)
#define LEAFOS_CAP_KILL (1ULL << 1)

#define LEAFOS_EPERM (-1LL)
#define LEAFOS_E2BIG (-7LL)
#define LEAFOS_EIO (-5LL)
#define LEAFOS_ENOSPC (-28LL)
#define LEAFOS_EPIPE (-32LL)
#define LEAFOS_ENFILE (-23LL)
#define LEAFOS_EADDRINUSE (-98LL)
#define LEAFOS_ENETDOWN (-100LL)
#define LEAFOS_ECONNRESET (-104LL)
#define LEAFOS_ETIMEDOUT (-110LL)
#define LEAFOS_ECONNREFUSED (-111LL)
#define LEAFOS_EHOSTUNREACH (-113LL)
#define LEAFOS_EAGAIN (-11LL)
#define LEAFOS_ENOMEM (-12LL)
#define LEAFOS_EFAULT (-14LL)
#define LEAFOS_EINVAL (-22LL)
#define LEAFOS_ENOENT (-2LL)
#define LEAFOS_EEXIST (-17LL)
#define LEAFOS_ENOTDIR (-20LL)
#define LEAFOS_EMFILE (-24LL)
#define LEAFOS_ERANGE (-34LL)
#define LEAFOS_ENOTEMPTY (-39LL)
#define LEAFOS_ENOSYS (-38LL)

typedef struct {
    leafos_u64 size;
    leafos_u64 kind;
} leafos_stat_t;

typedef struct {
    long long tv_sec;
    long long tv_nsec;
} leafos_timespec_t;

typedef struct {
    long long tv_sec;
    long long tv_usec;
} leafos_timeval_t;

typedef struct {
    leafos_u64 uptime_ticks;
    leafos_u64 heap_mapped_bytes;
    leafos_u64 active_task_count;
    leafos_u64 max_task_count;
    leafos_u64 cpu_count;
    leafos_u64 battery;
    leafos_u64 ram_total_bytes;
    leafos_u64 ram_free_bytes;
} leafos_sysinfo_t;

typedef struct {
    leafos_sysinfo_t info;
    char kernel_version[32];
} leafos_system_report_t;

/* Query (0), select preset (1..4), or use an image file (5).
 * Changes return 0 when saved, 1 for session only, or a negative error. */
leafos_result_t leafos_wallpaper(leafos_u64 mode, const char *path, leafos_size_t length);
leafos_result_t leafos_spawn_detached(const char *path, leafos_size_t length,
                                      const char *const *args, leafos_size_t count);

#define LEAFOS_BATTERY_PRESENT 1ULL
#define LEAFOS_BATTERY_DISCHARGING 2ULL
#define LEAFOS_BATTERY_CHARGING 4ULL
#define LEAFOS_BATTERY_CRITICAL 8ULL
#define LEAFOS_BATTERY_STATUS_UNAVAILABLE 16ULL
#define LEAFOS_BATTERY_PERCENT(status) (((status) >> 8) & 255ULL)
#define LEAFOS_BATTERY_UNKNOWN 255ULL

static inline const char *leafos_battery_mode(leafos_u64 status) {
    if (status & LEAFOS_BATTERY_STATUS_UNAVAILABLE) return "Status unavailable";
    if (status & LEAFOS_BATTERY_CHARGING) return "Charging";
    if (status & LEAFOS_BATTERY_DISCHARGING) return "Discharging";
    return LEAFOS_BATTERY_PERCENT(status) == 100 ? "Full" : "Not charging";
}

leafos_u64 leafos_get_ticks(void);
void leafos_exit(leafos_u64 status) __attribute__((noreturn));
leafos_result_t leafos_yield(void);
leafos_result_t leafos_sleep(leafos_u64 ticks);
leafos_result_t leafos_spawn(const void *path, leafos_size_t path_length);
leafos_result_t leafos_spawn_with_arguments(
    const void *path,
    leafos_size_t path_length,
    const char *const *arguments,
    leafos_size_t argument_count
);
leafos_result_t leafos_spawn_with_arguments_and_fd_closes(
    const void *path,
    leafos_size_t path_length,
    const char *const *arguments,
    leafos_size_t argument_count,
    leafos_u64 close_mask
);
leafos_result_t leafos_wait(leafos_u64 child_task, leafos_u64 *exit_status);
leafos_result_t leafos_open(
    const void *path,
    leafos_size_t path_length,
    leafos_u64 flags
);
leafos_result_t leafos_fd_try_read(leafos_u64 descriptor, void *buffer, leafos_size_t capacity);
leafos_result_t leafos_fd_try_write(leafos_u64 descriptor, const void *buffer, leafos_size_t length);
leafos_result_t leafos_fd_read(
    leafos_u64 descriptor,
    void *buffer,
    leafos_size_t capacity
);
leafos_result_t leafos_fd_write(
    leafos_u64 descriptor,
    const void *buffer,
    leafos_size_t length
);
leafos_result_t leafos_seek(
    leafos_u64 descriptor,
    long long offset,
    leafos_u64 whence
);
leafos_result_t leafos_pipe(leafos_u64 *read_descriptor, leafos_u64 *write_descriptor);
leafos_result_t leafos_close(leafos_u64 descriptor);

typedef struct {
    unsigned char mac[6], prefix_len, reserved;
    unsigned char address[4], gateway[4], dns[4];
} leafos_net_info_t;

/* Pass &report.info and sizeof(report) to leafos_net_info for an additional
   NUL-terminated status line. On LEAFOS_ENETDOWN the extended report
   includes the status and the interface MAC if known. */
typedef struct {
    leafos_net_info_t info;
    char status[384];
} leafos_net_report_t;

/* Numeric IPv4 in dotted order (10.0.2.2 = 0x0a000202), ordinary integer ports.
   Bind address 0 selects any interface. Listen supports one pending connection. */
leafos_result_t leafos_net_info(leafos_net_info_t *info, leafos_size_t size);
/* Root only. Set a temporary address and on-link gateway, or pass 0,0,0 for DHCP. */
leafos_result_t leafos_net_config(leafos_u64 ipv4, leafos_u64 prefix, leafos_u64 gateway);
leafos_result_t leafos_socket(leafos_u64 family, leafos_u64 type, leafos_u64 protocol);
leafos_result_t leafos_connect(leafos_u64 fd, leafos_u64 ipv4, leafos_u64 port);
leafos_result_t leafos_bind(leafos_u64 fd, leafos_u64 ipv4, leafos_u64 port);
leafos_result_t leafos_listen(leafos_u64 fd, leafos_u64 backlog);
leafos_result_t leafos_accept(leafos_u64 fd);
/* Returns round-trip milliseconds, or a negative error. */
leafos_result_t leafos_ping(leafos_u64 ipv4);
/* IPv4 values use the same high-octet-first convention as leafos_connect. */
leafos_result_t leafos_resolve(const char *host, leafos_size_t length);
/* Mode 0 reads the effective server. Mode 1 sets it and saves on ext2 (0 follows DHCP). */
leafos_result_t leafos_dns_server(leafos_u64 mode, leafos_u64 ipv4);
leafos_result_t leafos_dup2(leafos_u64 source_descriptor, leafos_u64 target_descriptor);

static inline leafos_result_t leafos_sleep_seconds(leafos_u64 seconds) {
    if (seconds > LEAFOS_MAX_SLEEP_SECONDS) {
        return LEAFOS_E2BIG;
    }
    return leafos_sleep(seconds * LEAFOS_TICKS_PER_SECOND);
}

leafos_result_t leafos_write(const void *buffer, leafos_size_t length);
/* 48 kHz signed 16-bit stereo PCM. Zero return means retry, zero length stops playback. */
leafos_result_t leafos_audio_write(const void *buffer, leafos_size_t length);
typedef struct {
    leafos_u64 tsc, tsc_hz, cpu, base_mhz, aperf, mperf, flags, outputs, output_tsc, hda_wall;
} leafos_perf_sample_t;
#define LEAFOS_PERF_GOP_WC 1
#define LEAFOS_PERF_HWP_SUPPORTED 2
#define LEAFOS_PERF_HWP_ENABLED 4
#define LEAFOS_PERF_APERF 8
#define LEAFOS_PERF_VIRTIO 16
#define LEAFOS_PERF_INTEL_FLIP 32
leafos_result_t leafos_perf_sample(leafos_perf_sample_t *sample, leafos_size_t size);

/* UTF-8 byte spans include embedded NULs. No terminator is added.
 * SET copies immediately (zero clears with a valid MIME), returning -E2BIG above 16 KiB
 * or -EINVAL for invalid UTF-8 or an unsupported MIME tag.
 * GET copies the last same-UID snapshot without consuming it. Zero capacity
 * queries its size. A short nonzero buffer returns -ERANGE without copying. */
leafos_result_t leafos_clipboard_set(const void *src, leafos_size_t len, leafos_u64 mime);
leafos_result_t leafos_clipboard_get(void *dst, leafos_size_t capacity, leafos_u64 mime);
/* Same GET, also returning a snapshot ID on success and -ERANGE in a separate writable word.
 * Compare IDs for equality within a boot. Zero means no visible generation. */
leafos_result_t leafos_clipboard_get_versioned(void *dst, leafos_size_t capacity,
                                               leafos_u64 mime, leafos_u64 *generation);
/* SysV AMD64 returns these two words in RAX and RDX. On -ERANGE the
 * destination is untouched and required gives the full snapshot size. */
typedef struct {
    leafos_result_t result;
    leafos_u64 required;
} leafos_clipboard_read_t;
leafos_clipboard_read_t leafos_clipboard_get_sized(void *dst, leafos_size_t capacity,
                                                  leafos_u64 mime, leafos_u64 *generation);
leafos_result_t leafos_read(void *buffer, leafos_size_t capacity);
leafos_result_t leafos_read_file(
    const void *path,
    leafos_size_t path_length,
    void *buffer,
    leafos_size_t capacity
);
leafos_result_t leafos_write_file(
    const void *path,
    leafos_size_t path_length,
    const void *buffer,
    leafos_size_t length
);
leafos_result_t leafos_list_dir(
    const void *path,
    leafos_size_t path_length,
    void *buffer,
    leafos_size_t capacity
);
/* Pass LEAFOS_GUI_CENTER for x or y to center the window in that axis. */
leafos_result_t leafos_gui_create_window(
    leafos_size_t x,
    leafos_size_t y,
    leafos_size_t width,
    leafos_size_t height,
    const void *title,
    leafos_size_t title_length
);
leafos_result_t leafos_gui_poll_event(void *event, leafos_size_t capacity);
leafos_result_t leafos_gui_close_window(leafos_u64 window_id);
/* Begin (1) a replacement layout or publish it (0) on the next compositor frame. */
leafos_result_t leafos_gui_frame(leafos_u64 window_id, leafos_u64 begin);
/* Painting the entire client area (0, 40, width, height - 40) resets retained drawing commands. */
/* Optional high byte of RGB for rectangles (0..16 px radius) or
 * single-line ASCII text. Zero preserves bitmap text and square corners. */
#define LEAFOS_GUI_RADIUS(px) ((leafos_u64)(px) << 24)
#define LEAFOS_GUI_CAPTION (1u << 24)
#define LEAFOS_GUI_LABEL   (2u << 24)
#define LEAFOS_GUI_HEADING (3u << 24)
#define LEAFOS_GUI_MONO    (4u << 24)
/* One stock symbol per call, rendered at 20 or 60 pixels. */
#define LEAFOS_GUI_SYMBOL  (5u << 24)
#define LEAFOS_GUI_SYMBOL_LARGE (6u << 24)
leafos_result_t leafos_gui_draw_rect(
    leafos_u64 window_id,
    leafos_size_t x,
    leafos_size_t y,
    leafos_size_t width,
    leafos_size_t height,
    leafos_u64 rgb
);
leafos_result_t leafos_gui_draw_text(
    leafos_u64 window_id,
    leafos_size_t x,
    leafos_size_t y,
    const void *text,
    leafos_size_t length,
    leafos_u64 rgb
);
leafos_result_t leafos_gui_draw_text_rows(
    leafos_u64 window_id,
    const leafos_gui_text_row_t *rows,
    leafos_size_t count
);
leafos_result_t leafos_task_list(leafos_task_info_t *tasks, leafos_size_t buffer_length);
leafos_result_t leafos_mkdir(const void *path, leafos_size_t path_length);
leafos_result_t leafos_remove(
    const void *path,
    leafos_size_t path_length,
    leafos_u64 kind
);
leafos_result_t leafos_kill(leafos_u64 task_id);
leafos_result_t leafos_sysinfo(leafos_sysinfo_t *info, leafos_size_t buffer_length);
void leafos_shutdown(void) __attribute__((noreturn));

/* Memory management syscalls */
void *leafos_mmap(void *addr, leafos_size_t length, int prot, int flags, int fd, leafos_size_t offset);
leafos_result_t leafos_munmap(void *addr, leafos_size_t length);
leafos_result_t leafos_mprotect(void *addr, leafos_size_t length, int prot);
leafos_result_t leafos_memory_limit(leafos_size_t limit);

/* Per-process pixel surface syscalls */
leafos_result_t leafos_surface_create(
    leafos_u64 window_id,
    leafos_size_t width,
    leafos_size_t height,
    const void *pixel_buffer
);
leafos_result_t leafos_surface_present(
    leafos_u64 surface_id,
    leafos_size_t x,
    leafos_size_t y,
    leafos_size_t width,
    leafos_size_t height
);
leafos_result_t leafos_surface_destroy(leafos_u64 surface_id);

/* Filesystem metadata, cwd, rename, sync, and time syscalls */
leafos_result_t leafos_stat(
    const void *path,
    leafos_size_t path_length,
    leafos_stat_t *out,
    leafos_size_t buffer_length
);
leafos_result_t leafos_fstat(
    leafos_u64 descriptor,
    leafos_stat_t *out,
    leafos_size_t buffer_length
);
leafos_result_t leafos_chdir(const void *path, leafos_size_t path_length);
leafos_result_t leafos_getcwd(void *buffer, leafos_size_t capacity);
leafos_result_t leafos_rename(
    const void *old_path,
    leafos_size_t old_length,
    const void *new_path,
    leafos_size_t new_length
);
leafos_result_t leafos_sync(void);
leafos_result_t leafos_clock_gettime(
    leafos_u64 clock_id,
    leafos_timespec_t *out,
    leafos_size_t buffer_length
);
leafos_result_t leafos_gettimeofday(leafos_timeval_t *tv, void *tz);
leafos_result_t leafos_getrandom(void *buf, leafos_size_t length, leafos_u64 flags);
leafos_result_t leafos_chmod(const void *path, leafos_size_t path_length, leafos_u64 mode);
leafos_u64 leafos_umask(leafos_u64 mask);
/* Returns the report byte count, without a trailing NUL, or a negative error. */
leafos_result_t leafos_hwinfo(char *buffer, leafos_size_t length);

static inline const char *leafos_strerror(leafos_result_t err) {
    switch (err) {
        case LEAFOS_EPERM:     return "Operation not permitted";
        case LEAFOS_ENOENT:    return "No such file or process";
        case LEAFOS_EIO:       return "I/O error";
        case LEAFOS_ENOSPC:    return "No space left on device";
        case LEAFOS_E2BIG:     return "Argument or path too long";
        case LEAFOS_EAGAIN:    return "Resource temporarily unavailable";
        case LEAFOS_ENOMEM:    return "Not enough memory";
        case LEAFOS_EFAULT:    return "Bad address";
        case LEAFOS_EEXIST:    return "Already exists";
        case LEAFOS_ENOTDIR:   return "Not a directory";
        case LEAFOS_EINVAL:    return "Invalid argument";
        case LEAFOS_EMFILE:    return "Too many open files";
        case LEAFOS_EPIPE:     return "Broken pipe";
        case LEAFOS_ENFILE:    return "Socket pool full";
        case LEAFOS_EADDRINUSE: return "Address in use";
        case LEAFOS_ENETDOWN:  return "Network unavailable";
        case LEAFOS_ETIMEDOUT: return "Timed out";
        case LEAFOS_ECONNRESET: return "Connection reset";
        case LEAFOS_ECONNREFUSED: return "Connection refused";
        case LEAFOS_EHOSTUNREACH: return "DNS lookup failed";
        case LEAFOS_ERANGE:    return "Result too large";
        case LEAFOS_ENOSYS:    return "Function not implemented";
        case LEAFOS_ENOTEMPTY: return "Directory not empty";
        default:               return "Unknown error";
    }
}


/* Heap allocator functions */
void *leafos_malloc(leafos_size_t size);
void leafos_free(void *ptr);
void *leafos_realloc(void *ptr, leafos_size_t size);

#endif
