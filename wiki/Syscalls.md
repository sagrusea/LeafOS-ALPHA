# LeafOS System Calls

This page documents every system call exposed by the LeafOS kernel to ring 3
applications. The C declarations and constants live in `userland/leafos.h`, and
the freestanding assembly wrappers live in `userland/leafos_syscall.S`.

## Calling convention

Applications invoke a system call with the `syscall` instruction:

- `RAX` holds the syscall number.
- Arguments are passed in `RDI`, `RSI`, `RDX`, `R10`, `R8`, `R9` (in that order).
- The result is returned in `RAX`. Negative values are two's-complement error
  codes (see [Error codes](#error-codes)).
- `RCX` and `R11` are clobbered by `syscall`; the kernel restores the user
  context on return.

The C wrappers in `userland/leafos_syscall.S` follow the System V calling
convention, so C code calls them like ordinary functions. The kernel validates
every user pointer and length against the calling task's mapped pages before
accessing them; invalid buffers return `LEAFOS_EFAULT`.

### Common limits

| Limit | Value | Constant |
| --- | ---: | --- |
| Default I/O limit per call | 4096 bytes | `LEAFOS_MAX_SYSCALL_BUFFER` |
| `fd_write` on a writable file from `open` | 65536 bytes | `LEAFOS_MAX_FILE_WRITE` |
| Path length | 255 bytes | `LEAFOS_MAX_SYSCALL_PATH` |
| Sleep duration | 360000 ticks (3600 s) | `LEAFOS_MAX_SYSCALL_SLEEP_TICKS` |
| Timer rate | 100 Hz | `LEAFOS_TICKS_PER_SECOND` |
| Open descriptors per task | 16 | `LEAFOS_MAX_FDS` |
| Additional program arguments | 16 | — |
| Total argument string bytes | 1024 | — |
| Pipe capacity | 4096 bytes | — |
| GUI windows | 8 | — |
| Retained rectangles per window | 32 | — |
| Retained text items per window | 32 | — |
| Pixel surfaces per task | 8 | — |

Paths are byte spans, not NUL-terminated strings. They must be valid UTF-8,
non-empty (except where noted), and contain no NUL bytes.

## Error codes

| Constant | Value | Meaning |
| --- | ---: | --- |
| `LEAFOS_ENOENT` | `-2` | Missing file, directory, or task |
| `LEAFOS_EIO` | `-5` | I/O error |
| `LEAFOS_E2BIG` | `-7` | Request exceeds size, path, argument, or sleep limit |
| `LEAFOS_EAGAIN` | `-11` | No input or GUI event available, or window limit reached |
| `LEAFOS_ENOMEM` | `-12` | Out of memory or memory limit exceeded (not defined in `leafos.h`) |
| `LEAFOS_EFAULT` | `-14` | Invalid or unmapped user buffer pointer |
| `LEAFOS_EEXIST` | `-17` | Directory already exists |
| `LEAFOS_EINVAL` | `-22` | Invalid argument, descriptor, geometry, or format |
| `LEAFOS_EMFILE` | `-24` | Descriptor table full |
| `LEAFOS_ENOSPC` | `-28` | No space left on device |
| `LEAFOS_EPIPE` | `-32` | Write to a pipe with no open read ends |
| `LEAFOS_ENOSYS` | `-38` | Unknown syscall number |
| `LEAFOS_ENOTEMPTY` | `-39` | Directory is not empty |
| `LEAFOS_ECONNRESET` | `-104` | TCP connection reset |
| `LEAFOS_ETIMEDOUT` | `-110` | Operation timed out |

## Syscall summary

| Number | Name | C wrapper |
| ---: | --- | --- |
| 0 | `get_ticks` | `leafos_get_ticks` |
| 1 | `exit` | `leafos_exit` |
| 2 | `write` | `leafos_write` |
| 3 | `read` | `leafos_read` |
| 4 | `read_file` | `leafos_read_file` |
| 5 | `write_file` | `leafos_write_file` |
| 6 | `yield` | `leafos_yield` |
| 7 | `sleep` | `leafos_sleep` |
| 8 | `spawn` | `leafos_spawn` |
| 9 | `wait` | `leafos_wait` |
| 10 | `spawn_with_arguments` | `leafos_spawn_with_arguments`, `leafos_spawn_with_arguments_and_fd_closes` |
| 11 | `fd_read` | `leafos_fd_read` |
| 12 | `fd_write` | `leafos_fd_write` |
| 13 | `pipe` | `leafos_pipe` |
| 14 | `close` | `leafos_close` |
| 15 | `dup2` | `leafos_dup2` |
| 16 | `list_dir` | `leafos_list_dir` |
| 17 | `gui_create_window` | `leafos_gui_create_window` |
| 18 | `gui_poll_event` | `leafos_gui_poll_event` |
| 19 | `gui_close_window` | `leafos_gui_close_window` |
| 20 | `gui_draw_rect` | `leafos_gui_draw_rect` |
| 21 | `gui_draw_text` | `leafos_gui_draw_text` |
| 22 | `mkdir` | `leafos_mkdir` |
| 23 | `remove` | `leafos_remove` |
| 24 | `kill` | `leafos_kill` |
| 25 | `sysinfo` | `leafos_sysinfo` |
| 26 | `shutdown` | `leafos_shutdown` |
| 27 | `gui_draw_text_rows` | `leafos_gui_draw_text_rows` |
| 28 | `task_list` | `leafos_task_list` |
| 29 | `open` | `leafos_open` |
| 30 | `seek` | `leafos_seek` |
| 31 | `mmap` | `leafos_mmap` |
| 32 | `munmap` | `leafos_munmap` |
| 33 | `memory_limit` | `leafos_memory_limit` |
| 34 | `surface_create` | `leafos_surface_create` |
| 35 | `surface_present` | `leafos_surface_present` |
| 36 | `surface_destroy` | `leafos_surface_destroy` |
| 62 | `resolve` | `leafos_resolve` |
| 63 | `dns_server` | `leafos_dns_server` |
| 64 | `perf_sample` | `leafos_perf_sample` |
| 65 | `clipboard_set` | `leafos_clipboard_set` |
| 66 | `clipboard_get` | `leafos_clipboard_get` |
| 67 | `clipboard_get_versioned` | `leafos_clipboard_get_versioned`, `leafos_clipboard_get_sized` |
| 68 | `wallpaper` | `leafos_wallpaper(mode, path, length)` |
| 69 | `spawn_detached` | `leafos_spawn_detached(path, length, arguments, count)` |

---

## Clipboard IPC

The kernel owns one volatile clipboard. Any task can replace or clear it.
Only tasks with the last writer's UID can read it. Other UIDs see an empty
clipboard. The last successful SET wins, even across UIDs. The data survives
writer exit until replaced, cleared or rebooted. The kernel scrubs the
entire slot on replacement, clear and orderly shutdown, and scrubs temporary
transfer buffers even on failure. Applications own their own copies.

Children inherit the parent's UID. The initial shell waits for unlock,
and locking or unlocking neither changes credentials nor clears the slot.
The lock screen gates UI access only. Same-UID tasks can still read while
locked. Root and privileged helpers have no cross-UID read exception.
The lockscreen and compositor run in kernel context. Neither accesses the
clipboard. Input services route application keys to the focused window's
owner, which polls events under its own credentials. Keep copy/paste in
that application. A system service's UID may differ from the window owner's.

All three calls take a user pointer in RDI, a byte count in RSI and a MIME tag
in RDX. The only supported tag is `LEAFOS_CLIPBOARD_TEXT_PLAIN` (1),
meaning `text/plain;charset=utf-8`. Embedded NUL bytes count as data.
Neither call requires or adds a terminator.

* `SYS_CLIPBOARD_SET(src, len, mime)` copies up to
  `LEAFOS_CLIPBOARD_MAX_BYTES` (16 KiB, 16384 bytes) into kernel memory, validates
  UTF-8 and atomically replaces the clipboard. It returns the byte count.
  Zero length ignores the pointer and still validates the MIME tag.
  Clear with `leafos_clipboard_set(NULL, 0, LEAFOS_CLIPBOARD_TEXT_PLAIN)`.
  An unsupported tag returns `-EINVAL` even on clear. Failed writes preserve
  the previous contents. The caller can immediately reuse its buffer.
* `SYS_CLIPBOARD_GET(dst, capacity, mime)` copies one complete snapshot
  without consuming it and returns the byte count, or zero when empty.
  Zero capacity queries the current size without accessing the pointer.
  A later GET may see a different value. A short nonzero buffer returns
  `-ERANGE` without writing any bytes. Retry or use a 16 KiB buffer.
* `SYS_CLIPBOARD_GET_VERSIONED(dst, capacity, mime, generation)` also
  writes the snapshot's 64-bit generation to the separate writable word
  pointed to by R10 on success (including size queries) and on `-ERANGE`.
  RAX holds the usual GET result. RDX returns the full byte length on
  success and `-ERANGE`, and zero on other errors. The C wrapper
  `leafos_clipboard_get_sized` exposes both as `result` and `required`.
  The original wrapper returns RAX alone. A short read leaves the payload
  buffer untouched. The kernel captures length, generation and any copied
  bytes under one lock, then releases it before writing user memory.
  A retry can observe a newer snapshot. Compare the generation with
  the last successful read to detect changes. The per-boot counter starts
  at zero and advances on every successful SET, including clear and identical
  writes. It wraps to 1 after the maximum value. Other UIDs receive zero
  for both size and generation. A different UID replacing the slot can
  therefore make a previously visible generation disappear.

Unsupported tags and invalid UTF-8 return `-EINVAL`. Oversized writes return
`-E2BIG`. No operation truncates data. Invalid pointers return `-EFAULT`
when a copy is required. Overlapping generation and payload outputs return
`-EINVAL`. Transfer buffer allocation failure returns `-ENOMEM`.

### GUI editor shortcuts

In `edit` and `textedit`, drag in either direction across lines to select
text, or press Ctrl+A to select the document. Ctrl+C copies the selection,
Ctrl+X cuts it after a successful copy, and Ctrl+V replaces the selection
or inserts at the caret. Both editors accept documents up to 16 KiB.
Pasting never truncates the text to fit. The status line shows the generation
of the pasted snapshot, including after a retry. The fixed-width display
uses `?` for unsupported glyphs and NULs while preserving the original bytes.

## Performance counters

`leafos_perf_sample(&sample, sizeof(sample))` fills a `leafos_perf_sample_t`
and returns zero. The ten 64-bit words contain the timestamp counter, its
reported Hz (zero if unavailable), initial APIC ID, base MHz, APERF, MPERF,
feature flags from `leafos.h`, desktop output count, cumulative output TSC
ticks and the low 32 bits of HD Audio WALLCLK (all ones if unavailable).
Use same-CPU deltas for APERF/MPERF. The call only reads the supported
Intel counters on bare metal and never enables HWP or changes CPU policy.
Desktop totals measure backend submissions across all clients.

## DNS

`leafos_resolve(host, length)` accepts a numeric IPv4 address or an ASCII
hostname of up to 253 characters plus an optional trailing dot. Exclude the
terminating NUL. The result is a nonnegative IPv4 value, most significant
octet first, suitable for `leafos_connect` or `leafos_ping`. Numeric addresses
skip DNS. A failed lookup returns `LEAFOS_EHOSTUNREACH` and the eight-second
deadline returns `LEAFOS_ETIMEDOUT`.

`leafos_dns_server(0, 0)` returns the active IPv4 resolver. Root can call
`leafos_dns_server(1, ipv4)` to set the override and save it on ext2 or pass zero as the
address to follow DHCP. The default and fallback are `1.1.1.1`.
`leafos_net_info` continues to report the address advertised by DHCP.

## Console and input

### 0 — `get_ticks`

- **Arguments:** none
- **Returns:** current kernel timer tick count (100 ticks per second)
- **C wrapper:** `leafos_u64 leafos_get_ticks(void)`

### 1 — `exit`

- **Arguments:** `RDI=status`
- **Returns:** does not return
- **C wrapper:** `void leafos_exit(leafos_u64 status)`

Terminates the calling task with the given exit status. The parent can collect
the status with `wait`.

### 2 — `write`

- **Arguments:** `RDI=buffer`, `RSI=length`
- **Returns:** bytes written (`length`), or `LEAFOS_E2BIG` if `length > 4096`,
  `LEAFOS_EFAULT` on a bad buffer
- **C wrapper:** `leafos_result_t leafos_write(const void *buffer, leafos_size_t length)`

Writes directly to the active console (the shell terminal window, or serial
when no framebuffer is available). It is not connected to shell pipes or
redirection; use `fd_write` on `LEAFOS_STDOUT` for that.

### 3 — `read`

- **Arguments:** `RDI=buffer`, `RSI=capacity`
- **Returns:** bytes read (`0` when no keystrokes are queued), or
  `LEAFOS_E2BIG` if `capacity > 4096`, `LEAFOS_EFAULT` on a bad buffer
- **C wrapper:** `leafos_result_t leafos_read(void *buffer, leafos_size_t capacity)`

Nonblocking read from the keyboard input queue. Returns `0` immediately when
no input is available.

---

## Filesystem (ext2 data disk)

All file syscalls operate on the writable ext2 data disk, not the read-only
initrd.

### 4 — `read_file`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=buffer`, `R10=capacity`
- **Returns:** bytes read (up to `capacity`), or `LEAFOS_ENOENT`,
  `LEAFOS_EINVAL`, `LEAFOS_E2BIG`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_read_file(const void *path, leafos_size_t path_length, void *buffer, leafos_size_t capacity)`

Reads the beginning of a file into `buffer`. `capacity` is limited to 4096
bytes per call.

### 5 — `write_file`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=buffer`, `R10=length`
- **Returns:** `0` on success, or `LEAFOS_ENOENT` (missing parent directory),
  `LEAFOS_EINVAL`, `LEAFOS_E2BIG`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_write_file(const void *path, leafos_size_t path_length, const void *buffer, leafos_size_t length)`

Creates or replaces a file with the given contents. `length` is limited to
4096 bytes per call. An empty file is valid and does not require `buffer` to
be mapped.

### 16 — `list_dir`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=buffer`, `R10=capacity`
- **Returns:** bytes written to `buffer`, or `LEAFOS_EINVAL`, `LEAFOS_E2BIG`,
  `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_list_dir(const void *path, leafos_size_t path_length, void *buffer, leafos_size_t capacity)`

Writes newline-separated entries of the form `<size> <name>`, with a trailing
`/` on directory names. Entries that do not fit in `capacity` are omitted.

### 22 — `mkdir`

- **Arguments:** `RDI=path`, `RSI=path length`
- **Returns:** `0` on success, or `LEAFOS_EEXIST`, `LEAFOS_ENOENT` (missing
  parent), `LEAFOS_EINVAL`, `LEAFOS_E2BIG`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_mkdir(const void *path, leafos_size_t path_length)`

Creates a directory on the ext2 data disk.

### 23 — `remove`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=kind` (`0` = file,
  `1` = empty directory)
- **Returns:** `0` on success, or `LEAFOS_ENOENT`, `LEAFOS_ENOTEMPTY`,
  `LEAFOS_EINVAL`, `LEAFOS_E2BIG`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_remove(const void *path, leafos_size_t path_length, leafos_u64 kind)`

Removes a file or an empty directory. Any `kind` other than `0` or `1` returns
`LEAFOS_EINVAL`.

### 29 — `open`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=flags` (`LEAFOS_O_RDONLY` = `0`,
  `LEAFOS_O_WRONLY` = `1`, `LEAFOS_O_RDWR` = `2`, optionally combined with
  `LEAFOS_O_CREAT` = `0x40` and `LEAFOS_O_TRUNC` = `0x200`)
- **Returns:** new file descriptor, or `LEAFOS_EMFILE` (descriptor
  table full), `LEAFOS_ENOENT`, `LEAFOS_EINVAL`, `LEAFOS_E2BIG`,
  `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_open(const void *path, leafos_size_t path_length, leafos_u64 flags)`

Opens a regular ext2 file with an independent file offset. `LEAFOS_O_RDONLY`
returns a read-only descriptor; `LEAFOS_O_WRONLY` and `LEAFOS_O_RDWR` return a
seekable descriptor that supports `fd_write` (and `fd_read` for
`LEAFOS_O_RDWR`). Unknown flag bits, `LEAFOS_O_WRONLY | LEAFOS_O_RDWR`, and
`LEAFOS_O_TRUNC` without write access return `LEAFOS_EINVAL`. With
`LEAFOS_O_CREAT`, a missing file is created as an empty file; without it a
missing file returns `LEAFOS_ENOENT`. `LEAFOS_O_TRUNC` truncates an existing
file to zero bytes when combined with write access. Read it with `fd_read`,
write it with `fd_write`, and reposition it with `seek`.

### 30 — `seek`

- **Arguments:** `RDI=descriptor`, `RSI=offset` (signed 64-bit), `RDX=whence`
  (`LEAFOS_SEEK_SET` = `0`, `LEAFOS_SEEK_CUR` = `1`, `LEAFOS_SEEK_END` = `2`)
- **Returns:** new absolute offset, or `LEAFOS_EINVAL` (invalid descriptor,
  unsupported descriptor type, invalid whence, or negative/overflowing result),
  `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_seek(leafos_u64 descriptor, long long offset, leafos_u64 whence)`

Repositions the offset of a file descriptor opened with `open`.
Console, stdin, pipe, and append-style write descriptors do not support seeking
and return `LEAFOS_EINVAL`.

---

## File descriptors and pipes

Descriptors `0`, `1`, and `2` are standard input, output, and error
(`LEAFOS_STDIN`, `LEAFOS_STDOUT`, `LEAFOS_STDERR`). Descriptor tables hold up
to 16 entries and are inherited by spawned children.

### 11 — `fd_read`

- **Arguments:** `RDI=descriptor`, `RSI=buffer`, `RDX=capacity`
- **Returns:** up to 4096 bytes read, or `LEAFOS_EINVAL` (invalid descriptor),
  `LEAFOS_EAGAIN`, `LEAFOS_ECONNRESET`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_fd_read(leafos_u64 descriptor, void *buffer, leafos_size_t capacity)`

Reads from a descriptor:

- **Stdin (0):** nonblocking; returns `LEAFOS_EAGAIN` when no keystrokes are
  queued.
- **Pipe read end:** blocks the task while the pipe is empty and a writer is
  still open; returns `0` (EOF) once all write ends are closed.
- **File read descriptor:** returns bytes from the current offset and advances
  it; returns `0` at end of file.
- **TCP socket** returns `0` on clean EOF and `LEAFOS_ECONNRESET` on reset
  once any buffered data has been read. This also applies to `fd_try_read`.

### 12 — `fd_write`

- **Arguments:** `RDI=descriptor`, `RSI=buffer`, `RDX=length`
- **Returns:** bytes written, or `LEAFOS_EINVAL` (invalid descriptor),
  `LEAFOS_EPIPE` (pipe with no readers), `LEAFOS_ENOSPC`, `LEAFOS_EFAULT`,
  `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_fd_write(leafos_u64 descriptor, const void *buffer, leafos_size_t length)`

Each call can write up to 65536 bytes to a writable regular file from
`open` or 4096 bytes to other descriptors. Short writes are possible.
Advance the buffer by the returned byte count and retry the remaining bytes.

- **Console (1, 2):** writes to the owning task's terminal window (or serial
  when no framebuffer is available).
- **Pipe write end:** blocks while the pipe is full; returns `LEAFOS_EPIPE`
  when all read ends are closed.
- **Writable file from `open`:** writes at the current offset and advances it.
- **File write descriptor from redirection:** appends to the file on ext2.

### 13 — `pipe`

- **Arguments:** `RDI=read-descriptor output`, `RSI=write-descriptor output`
  (both writable 8-byte user pointers)
- **Returns:** packed descriptors `read_fd | (write_fd << 32)`, or
  `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_pipe(leafos_u64 *read_descriptor, leafos_u64 *write_descriptor)`

Creates a bounded in-memory pipe with a 4096-byte buffer. The C wrapper
unpacks the result into the two output pointers and returns `0` on success.

### 14 — `close`

- **Arguments:** `RDI=descriptor`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (invalid or already closed
  descriptor), `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_close(leafos_u64 descriptor)`

Closes a descriptor. Closing the last write end of a pipe makes readers see
EOF; closing the last read end makes writers get `LEAFOS_EPIPE`.

### 15 — `dup2`

- **Arguments:** `RDI=source descriptor`, `RSI=target descriptor`
- **Returns:** target descriptor, or `LEAFOS_EINVAL` (invalid source or target),
  `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_dup2(leafos_u64 source_descriptor, leafos_u64 target_descriptor)`

Duplicates `source` onto `target`, closing any descriptor previously in
`target`. Used to wire pipe ends onto standard input/output before spawning a
child.

---

## Processes and scheduling

### 6 — `yield`

- **Arguments:** none
- **Returns:** `0`
- **C wrapper:** `leafos_result_t leafos_yield(void)`

Voluntarily yields the CPU to another runnable task.

### 7 — `sleep`

- **Arguments:** `RDI=ticks`
- **Returns:** `0` on success, or `LEAFOS_E2BIG` if `ticks > 360000`,
  `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_sleep(leafos_u64 ticks)`

Blocks the calling task for the requested number of scheduler ticks (100 per
second). `leafos_sleep_seconds(seconds)` is an inline helper that converts
seconds to ticks and rejects values above `LEAFOS_MAX_SLEEP_SECONDS` with
`LEAFOS_E2BIG`.

### 8 — `spawn`

- **Arguments:** `RDI=path`, `RSI=path length`
- **Returns:** child task ID, or `LEAFOS_ENOENT`, `LEAFOS_EINVAL` (bad path or
  invalid `.app` format/version), `LEAFOS_E2BIG` (path too long or image too
  large), `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_spawn(const void *path, leafos_size_t path_length)`

Loads and starts an `.app` (or legacy `.bin`) from the ext2 data disk as a
child of the calling task. The child starts with only `argv[0]` set to the
path and inherits the parent's descriptor table.

### 10 — `spawn_with_arguments`

- **Arguments:** `RDI=path`, `RSI=path length`, `RDX=argv pointer array`,
  `R10=argument count`, `R8=close mask`
- **Returns:** child task ID, or `LEAFOS_ENOENT`, `LEAFOS_EINVAL`,
  `LEAFOS_E2BIG`, `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrappers:** `leafos_spawn_with_arguments(path, path_length, arguments, argument_count)` and `leafos_spawn_with_arguments_and_fd_closes(path, path_length, arguments, argument_count, close_mask)`

Like `spawn`, but passes additional arguments. `RDX` points to an array of
`argument_count` NUL-terminated string pointers; `argv[0]` is still the path.
Limits: at most 16 additional arguments, each shorter than 255 bytes, and at
most 1024 bytes of argument strings including terminators.

`R8` is a bitmask of descriptors to close in the child before it starts.
Bits for standard descriptors `0`–`2` and bits `16` and above are rejected with
`LEAFOS_EINVAL`. `LEAFOS_CLOEXEC_ALL_NONSTANDARD_FDS` (`0xfff8`) closes every
non-standard descriptor.

### 9 — `wait`

- **Arguments:** `RDI=child task ID` (or `0` for any child), `RSI=writable
  8-byte exit-status pointer`
- **Returns:** reaped child task ID, or `LEAFOS_ENOENT` (no such child),
  `LEAFOS_EINVAL` (task is not a child), `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_wait(leafos_u64 child_task, leafos_u64 *exit_status)`

Blocks until the specified child (or any child when `0`) terminates, writes its
exit status to `*exit_status`, and reaps the child.

### 24 — `kill`

- **Arguments:** `RDI=task ID` (must be nonzero)
- **Returns:** `0` on success, or `LEAFOS_ENOENT` (unknown task),
  `LEAFOS_EINVAL` (task is running or idle), `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_kill(leafos_u64 task_id)`

Terminates a non-running task with exit status `137`.

### 28 — `task_list`

- **Arguments:** `RDI=record buffer`, `RSI=buffer length in bytes`
- **Returns:** number of records copied, or `LEAFOS_EINVAL` (buffer smaller
  than one record), `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_task_list(leafos_task_info_t *tasks, leafos_size_t buffer_length)`

Copies up to `buffer_length / 64` task records (capped at `8 * MAX_CPUS`).
Each record is a 64-byte `leafos_task_info_t`:

| Offset | Size | Field | Meaning |
| ---: | ---: | --- | --- |
| 0 | 8 | `id` | Task ID |
| 8 | 8 | `parent_id` | Parent task ID (`0` if none) |
| 16 | 8 | `exit_code` | Exit status, or `UINT64_MAX` if not terminated |
| 24 | 8 | `state` | `0` ready, `1` running, `2` blocked, `3` sleeping, `4` terminated |
| 32 | 8 | `flags` | Bit 0: idle task; bit 1: user task |
| 40 | 32 | `name` | NUL-terminated task name |

### 25 — `sysinfo`

- **Arguments:** `RDI=buffer`, `RSI=buffer length` (must be at least 40)
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (buffer too small),
  `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_sysinfo(leafos_sysinfo_t *info, leafos_size_t buffer_length)`

The first 40 bytes of `leafos_sysinfo_t` contain five little-endian `u64` fields
`uptime_ticks`, `heap_mapped_bytes`, `active_task_count`, `max_task_count`,
and `cpu_count`.
Buffers of at least 48 bytes also receive `battery`. At 64 bytes the kernel
appends `ram_total_bytes` and `ram_free_bytes`. Their difference is the
physical RAM currently in use from the kernel's usable memory pool.
Pass `&report.info` and `sizeof(report)` for a 96-byte `leafos_system_report_t`.
The last 32 bytes hold the NUL-terminated kernel version from Cargo.

### 26 — `shutdown`

- **Arguments:** none
- **Returns:** does not return
- **C wrapper:** `void leafos_shutdown(void)`

Requests an ACPI S5 shutdown of the machine.

---

## Memory management

User space spans `0x7f8000000000`–`0x7f8080000000` (512 GiB). Pages are 4096
bytes. `mmap` allocates anonymous pages in the calling task's address space;
there is no file-backed mapping.

### 31 — `mmap`

- **Arguments:** `RDI=address hint` (`0` lets the kernel choose), `RSI=length`,
  `RDX=protection`, `R10=flags`
- **Returns:** mapped base address, or `LEAFOS_EINVAL`, `LEAFOS_E2BIG`
  (length larger than user space), `LEAFOS_ENOMEM` (memory limit exceeded or
  no free range), `LEAFOS_EFAULT`, `LEAFOS_EIO`
- **C wrapper:** `void *leafos_mmap(void *addr, leafos_size_t length, int prot, int flags, int fd, leafos_size_t offset)`

`length` must be nonzero and page-aligned. A nonzero `addr` must be
page-aligned and inside user space; if the range overlaps an existing mapping
it is rejected unless `LEAFOS_MAP_FIXED` (`16`) is set, in which case the
overlapping pages are replaced. Mappings that overlap the user stack are
rejected.

Accepted `prot` values (other combinations return `LEAFOS_EINVAL`):

| Value | Constant | Access |
| ---: | --- | --- |
| `1` | `LEAFOS_PROT_READ` | Read-only |
| `3` | `LEAFOS_PROT_READ \| LEAFOS_PROT_WRITE` | Read/write |
| `5` | `LEAFOS_PROT_READ \| LEAFOS_PROT_EXEC` | Read/execute |

`LEAFOS_MAP_SHARED`, `LEAFOS_MAP_PRIVATE`, and `LEAFOS_MAP_ANONYMOUS` are
accepted but have no effect; all mappings are private anonymous pages. The C
wrapper's `fd` and `offset` arguments are ignored.

### 32 — `munmap`

- **Arguments:** `RDI=address`, `RSI=length`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (unaligned, out of range, or
  any page not mapped), `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_munmap(void *addr, leafos_size_t length)`

Unmaps a page-aligned range that was previously mapped with `mmap`. Every page
in the range must currently be mapped.

### 33 — `memory_limit`

- **Arguments:** `RDI=limit in bytes` (`0` queries the current limit)
- **Returns:** the previous limit (or the current limit when querying), or
  `LEAFOS_EINVAL` if the new limit is below current dynamic usage, `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_memory_limit(leafos_size_t limit)`

Gets or sets the per-task limit on dynamically mapped memory (`mmap` pages).
A limit of `0` means unlimited and is only meaningful as a query; setting a
nonzero limit returns the previous limit. `mmap` fails with `LEAFOS_ENOMEM`
when a request would exceed the limit.

---

## GUI

The GUI is a retained-mode window compositor. Windows are owned by the task
that created them; drawing and closing another task's window returns
`LEAFOS_EINVAL`. Colors are `0x00RRGGBB`.

### 17 — `gui_create_window`

- **Arguments:** `RDI=x`, `RSI=y`, `RDX=width`, `R10=height`, `R8=title`,
  `R9=title length`
- **Returns:** window ID, or `LEAFOS_EAGAIN` (all 8 window slots in use),
  `LEAFOS_EINVAL` (title longer than 32 bytes or out-of-range geometry),
  `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_gui_create_window(leafos_size_t x, leafos_size_t y, leafos_size_t width, leafos_size_t height, const void *title, leafos_size_t title_length)`

Creates and focuses a window. Pass `LEAFOS_GUI_CENTER` (`(leafos_size_t)-1`)
for `x` or `y` to center the window on that axis. The title is capped at 32
bytes.

### 18 — `gui_poll_event`

- **Arguments:** `RDI=event buffer`, `RSI=buffer length` (must be at least 32)
- **Returns:** `0` when an event was written, `LEAFOS_EAGAIN` when no event is
  pending, `LEAFOS_EINVAL` (buffer too small), `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_gui_poll_event(void *event, leafos_size_t capacity)`

Polls one event for the calling task's windows into a 32-byte
`leafos_gui_event_t`:

| Offset | Size | Field | Meaning |
| ---: | ---: | --- | --- |
| 0 | 8 | `kind` | Event type (see below) |
| 8 | 8 | `x_or_key` | Key byte for key events; signed x for mouse/click |
| 16 | 8 | `y` | Signed y for mouse/click |
| 24 | 1 | `buttons` | Button bitmask for mouse events; button for click events |
| 25 | 4 | `wheel_delta` | Signed little-endian `i32` wheel delta (mouse events) |
| 29 | 3 | `reserved` | Zero |

Event kinds:

| Value | Constant | Payload |
| ---: | --- | --- |
| `1` | `LEAFOS_GUI_EVENT_KEY` | `x_or_key` = key byte |
| `2` | `LEAFOS_GUI_EVENT_MOUSE` | Window-local `x`, `y`, `buttons`, `wheel_delta` |
| `3` | `LEAFOS_GUI_EVENT_CLOSED` | Window was closed |
| `4` | `LEAFOS_GUI_EVENT_CLICK` | Window-local `x`, `y`, `buttons` = button |

Mouse button bits: `LEAFOS_MOUSE_BUTTON_LEFT` (`1`),
`LEAFOS_MOUSE_BUTTON_RIGHT` (`2`), `LEAFOS_MOUSE_BUTTON_MIDDLE` (`4`).

A press inside the client area captures the pointer for that window until
all buttons are released or capture is cancelled. Continue handling signed
window-local coordinates outside the client bounds during a drag. A move
may replace an older move with the same button mask. A release keeps its
own coordinates even if the pointer moves again before the app polls.
Minimizing the captured window or locking the desktop ends the gesture
with a zero-button mouse event. The window manager handles title-bar moves
and resize-grip drags itself.

### 19 — `gui_close_window`

- **Arguments:** `RDI=window ID`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (unknown window or not owned)
- **C wrapper:** `leafos_result_t leafos_gui_close_window(leafos_u64 window_id)`

Closes a window owned by the calling task.

### 20 — `gui_draw_rect`

- **Arguments:** `RDI=window ID`, `RSI=x`, `RDX=y`, `R10=width`, `R8=height`,
  `R9=RGB`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (invalid geometry, unknown or
  unowned window, or 32 retained rectangles already used)
- **C wrapper:** `leafos_result_t leafos_gui_draw_rect(leafos_u64 window_id, leafos_size_t x, leafos_size_t y, leafos_size_t width, leafos_size_t height, leafos_u64 rgb)`

Combine RGB with `LEAFOS_GUI_RADIUS(px)` for rounded corners. The radius
occupies bits 24 through 31 and accepts 0 through 16 pixels.

Adds a retained rectangle in window-local coordinates. Rectangles must be
non-empty and fully inside the window. Drawing at the same position and size
replaces the existing rectangle. Retained primitives are replayed after
desktop redraws.

### 21 — `gui_draw_text`

- **Arguments:** `RDI=window ID`, `RSI=x`, `RDX=y`, `R10=text`, `R8=text
  length`, `R9=RGB`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (empty or oversized text,
  text does not fit, unknown or unowned window, or 32 retained text items
  already used), `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_gui_draw_text(leafos_u64 window_id, leafos_size_t x, leafos_size_t y, const void *text, leafos_size_t length, leafos_u64 rgb)`

Single-line ASCII text can use a desktop font by combining RGB with
`LEAFOS_GUI_CAPTION` (13 px), `LEAFOS_GUI_LABEL` (15 px),
`LEAFOS_GUI_HEADING` (26 px), or `LEAFOS_GUI_MONO` (14 px). These styles
use bits 24 through 31. Leave extra room for the rendered glyphs.

For a single stock icon use `LEAFOS_GUI_SYMBOL` (20 px) or
`LEAFOS_GUI_SYMBOL_LARGE` (60 px) and pass a single ASCII byte. The full
square must fit in the window. The available symbols are folder (F),
application (A), video (V), music (M), image (I), text (T), binary (B),
code (C), archive (Z), home (H), up (U) and refresh (R).

The default is the kernel's fixed 8x8 font. A single line is at most
64 bytes and must pass the bounds check (`x + length * 9 <= width`,
`y + 8 <= height`). If the text contains `\n`, it is treated as a text block of
up to 32 lines, each at most 64 bytes (up to 2080 bytes total). Drawing at the
same `(x, y)` replaces the existing text item.

### 27 — `gui_draw_text_rows`

- **Arguments:** `RDI=window ID`, `RSI=rows array`, `RDX=row count` (`1`–`32`)
- **Returns:** `0` on success, or `LEAFOS_EINVAL`, `LEAFOS_EFAULT`
- **C wrapper:** `leafos_result_t leafos_gui_draw_text_rows(leafos_u64 window_id, const leafos_gui_text_row_t *rows, leafos_size_t count)`

Draws up to 32 `leafos_gui_text_row_t` entries (96 bytes each) in a single
composition and presentation. Each row contains `x`, `y`, `color`, `length`,
and a 64-byte `text` buffer.

### 34 — `surface_create`

- **Arguments:** `RDI=window ID`, `RSI=width`, `RDX=height`, `R10=user pixel
  buffer`
- **Returns:** surface ID, or `LEAFOS_EINVAL` (zero geometry, unknown or
  unowned window), `LEAFOS_EFAULT` (buffer not readable for
  `width * height * 4` bytes), `LEAFOS_ENOMEM` (8 surfaces already in use),
  `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_surface_create(leafos_u64 window_id, leafos_size_t width, leafos_size_t height, const void *pixel_buffer)`

Registers a per-task pixel surface backed by a user buffer of
`width * height * 4` bytes in RGBA byte order (alpha `0xff` is opaque). The
buffer must remain mapped while the surface exists. Up to 8 surfaces can exist
per task.

### 35 — `surface_present`

- **Arguments:** `RDI=surface ID`, `RSI=x`, `RDX=y`, `R10=width`, `R8=height`
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (unknown surface or window),
  `LEAFOS_EFAULT` (buffer no longer readable), `LEAFOS_ENOMEM` (snapshot allocation failed)
- **C wrapper:** `leafos_result_t leafos_surface_present(leafos_u64 surface_id, leafos_size_t x, leafos_size_t y, leafos_size_t width, leafos_size_t height)`

Copies the dirty sub-rectangle `(x, y, width, height)` from the user buffer
to the window's retained pixel layer. Coordinates are relative to the client
area, which excludes the 40-pixel title bar and one-pixel side and bottom
borders. The compositor clips the update, preserves other pixels and queues
the result for the next frame. A failed copy leaves the previous frame intact.
Within a `gui_frame` transaction the replacement becomes visible on commit.

Applications decode images and video in user space and submit pixels through
the same surface API. The compositor draws rectangles and text over the
snapshot. A full client background clears the snapshot. See the
[viewer and benchmarks](cmd.md#image-viewer).

### 36 — `surface_destroy`

- **Arguments:** `RDI=surface ID` (must be nonzero)
- **Returns:** `0` on success, or `LEAFOS_EINVAL` (unknown surface), `LEAFOS_EIO`
- **C wrapper:** `leafos_result_t leafos_surface_destroy(leafos_u64 surface_id)`

Releases a surface slot owned by the calling task. The user pixel buffer is
not freed.

### 68 — `wallpaper`

The caller must own a visible window. Mode 0 returns the active choice.
Modes 1 through 4 select Aurora Slate, Horizon Dusk, Minimal Grid and Blue
Hour respectively. Mode 5 takes a readable BMP or JPEG path and its byte
length. Changes return 0 when saved to `/etc/wallpaper.conf`, 1 when
applied for this session only, or a negative error on failure.

### 69 — `spawn_detached`

Takes the same arguments as `leafos_spawn_with_arguments` and uses the same
executable permission checks. The kernel supplies argv[0]. A successful
call returns the task ID and schedules automatic cleanup when the app
exits. File Explorer uses this to keep browsing while a viewer is open.
