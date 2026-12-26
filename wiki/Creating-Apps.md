# Creating LeafOS Applications

LeafOS user applications are freestanding 64-bit (`x86_64`) programs packaged in the versioned `.app` format (see [App-Format.md](./App-Format.md)). Apps run in ring 3 inside their own isolated address space and talk to the kernel through the C SDK in `userland/`.

## Runtime environment and constraints

Before writing code, keep the current user-mode runtime limits in mind:

- **No libc**: Standard headers (`stdio.h`, `stdlib.h`, etc.) are not available. Use `userland/leafos.h` for all OS interactions. Buffers can live on the stack, in static/global arrays, or in memory obtained from the optional freestanding heap allocator in `userland/heap.c` (`leafos_malloc`, `leafos_free`, `leafos_realloc`), which grows the heap with `leafos_mmap`.
- **64 KiB image limit**: Combined `.text` + `.rodata` + `.data` + `.bss` size cannot exceed `65536` bytes (`64 KiB`). Dynamically mapped memory (`mmap`) is not part of the image and is limited only by available RAM and the optional per-task `leafos_memory_limit`.
- **Fixed virtual load address**: Code and read-only data load at `0x7f8000001000`. Initialized data and BSS load on the next 4 KiB page boundary. There are no relocations or dynamic libraries.
- **32 KiB stack**: Each user task gets a 32 KiB non-executable stack. Keep large buffers out of deep call stacks.
- **Argument limits**: Up to `16` additional arguments (`argv[1..]` excluding `argv[0]`) and `1024` bytes of total argument strings.
- **Syscall transfer limits**: Console, pipe, and file I/O calls accept at most `4096` bytes (`LEAFOS_MAX_SYSCALL_BUFFER`) per call, and paths are limited to `255` bytes (`LEAFOS_MAX_SYSCALL_PATH`).
- **Descriptor limit**: Each task has at most `16` descriptors (`LEAFOS_MAX_FDS`), including stdin/stdout/stderr.

For the full ABI reference of every syscall, see [Syscalls.md](./Syscalls.md).

## Prerequisites

Building a C or assembly `.app` requires the following tools on `PATH`:

- `clang` (targeting `x86_64-unknown-none`)
- `ld` or `ld.lld`
- `llvm-objcopy` or `objcopy`
- `llvm-objdump` or `objdump` (recommended when inspecting `.bss` size)
- PowerShell (used by `tools/pack-leaf-app.ps1` and the `tools/build-*.ps1` scripts)

## The `userland/` SDK

All files needed to build an app live in `userland/`:

| File | Purpose |
| --- | --- |
| `userland/leafos.h` | Syscall numbers, constants, structs, error codes, and C declarations |
| `userland/leafos_start.S` | `_start` entry point; calls `main(argc, argv)` and passes the return code to `leafos_exit` |
| `userland/leafos_syscall.S` | Freestanding `x86_64` `syscall` wrappers |
| `userland/apps/shared/runtime.c` | Freestanding `memset`, `memcpy`, and `memmove` implementations (link this if the compiler emits implicit memory intrinsic calls) |
| `userland/heap.c` | Optional freestanding heap allocator (`leafos_malloc`, `leafos_free`, `leafos_realloc`) backed by `leafos_mmap` |
| `userland/app.ld` | Linker script placing `.text`/`.rodata` at `0x7f8000001000`, page-aligning `.data`, and placing `.bss` contiguously |

---

## Step 1: Write a console app

Create a C source file (for example, `userland/apps/hello/hello.c`). Include `"leafos.h"` and define `main`:

```c
#include "leafos.h"

static leafos_size_t str_len(const char *s) {
    leafos_size_t n = 0;
    while (s[n] != '\0') {
        n++;
    }
    return n;
}

static int write_all(leafos_u64 fd, const char *buf, leafos_size_t len) {
    leafos_size_t offset = 0;
    while (offset < len) {
        leafos_size_t chunk = len - offset;
        if (chunk > LEAFOS_MAX_SYSCALL_BUFFER) {
            chunk = LEAFOS_MAX_SYSCALL_BUFFER;
        }
        leafos_result_t written = leafos_fd_write(fd, buf + offset, chunk);
        if (written <= 0) {
            return -1;
        }
        offset += (leafos_size_t)written;
    }
    return 0;
}

int main(int argc, char **argv) {
    static const char greeting[] = "Hello from LeafOS!\n";
    if (write_all(LEAFOS_STDOUT, greeting, sizeof(greeting) - 1) < 0) {
        return 1;
    }

    for (int i = 1; i < argc; i++) {
        write_all(LEAFOS_STDOUT, "arg: ", 5);
        write_all(LEAFOS_STDOUT, argv[i], str_len(argv[i]));
        write_all(LEAFOS_STDOUT, "\n", 1);
    }

    return 0;
}
```

### Reading standard input

Use `leafos_fd_read(LEAFOS_STDIN, buffer, capacity)` when your app should work with both interactive keyboard input and shell pipelines (`|`) or `<` redirection:

- On a pipe or redirected file, `leafos_fd_read` blocks until data arrives or returns `0` on EOF.
- On interactive console stdin, `leafos_fd_read` is nonblocking and returns `LEAFOS_EAGAIN` (`-11`) when no keystrokes are queued. Sleep or yield briefly before retrying:

```c
char buf[128];
for (;;) {
    leafos_result_t n = leafos_fd_read(LEAFOS_STDIN, buf, sizeof(buf));
    if (n == 0) {
        break; /* EOF */
    }
    if (n == LEAFOS_EAGAIN) {
        leafos_sleep(1);
        continue;
    }
    if (n < 0) {
        return 1;
    }
    /* Process buf[0..n] */
}
```

Using `leafos_fd_write(LEAFOS_STDOUT, ...)` instead of `leafos_write(...)` ensures your output works with shell pipes (`|`) and file redirection (`>`).

### Reading files and directories

- `leafos_open(path, path_length, LEAFOS_O_RDONLY)` opens an ext2 file for reading and returns a descriptor. Read it with `leafos_fd_read` and reposition it with `leafos_seek(fd, offset, LEAFOS_SEEK_SET | LEAFOS_SEEK_CUR | LEAFOS_SEEK_END)`. Pass `LEAFOS_O_WRONLY` or `LEAFOS_O_RDWR` (optionally combined with `LEAFOS_O_CREAT` and `LEAFOS_O_TRUNC`) to open a seekable descriptor that also supports `leafos_fd_write`.
- `leafos_read_file(path, path_length, buffer, capacity)` reads up to `4096` bytes in one call without managing a descriptor.
- `leafos_list_dir(path, path_length, buffer, capacity)` writes newline-separated `<size> <name>` entries (directories end with `/`).
- `leafos_mkdir` and `leafos_remove(path, path_length, kind)` (`0` = file, `1` = empty directory) modify the ext2 data disk.

### Dynamic memory

If your app needs heap allocation, compile and link `userland/heap.c` and use `leafos_malloc`, `leafos_free`, and `leafos_realloc`. The allocator requests pages from the kernel with `leafos_mmap`. You can also call `leafos_mmap` / `leafos_munmap` directly for page-aligned anonymous memory, and `leafos_memory_limit(bytes)` to cap (or query, with `0`) how many dynamically mapped bytes the task may use. `mmap` returns `(void *)-1` on failure.

### Spawning child apps

- `leafos_spawn(path, path_length)` starts a child `.app` from ext2 with only `argv[0]`.
- `leafos_spawn_with_arguments(path, path_length, argv, argc)` passes additional arguments (up to `16` arguments and `1024` bytes total).
- `leafos_spawn_with_arguments_and_fd_closes(..., close_mask)` also closes descriptors selected by a bitmask in the child; `LEAFOS_CLOEXEC_ALL_NONSTANDARD_FDS` closes every descriptor above `2`.
- `leafos_wait(child_task, &exit_status)` blocks until a child (or any child when `0`) exits and reaps it.
- `leafos_kill(task_id)` terminates a non-running task with status `137`.

For complete CLI examples in the repository, see:

- `tests/fixtures/echo_app.c`
- `tests/fixtures/cat_app.c`
- `tests/fixtures/wc_app.c`
- `tests/fixtures/ls_app.c`
- `tests/fixtures/grep_app.c`
- `tests/fixtures/head_app.c`
- `tests/fixtures/c_app_smoke.c`

---

## Step 2: Write a GUI app (optional)

LeafOS includes a retained-mode window compositor exposed through `leafos.h`:

1. Create a window with `leafos_gui_create_window(x, y, width, height, title, title_length)`. Pass `LEAFOS_GUI_CENTER` for `x` or `y` to center the window. Title length is capped at `32` bytes, and up to `8` windows can exist at once.
2. Draw retained primitives into the window:
   - `leafos_gui_draw_rect(window, x, y, w, h, rgb)` — up to `32` retained rectangles per window.
   - `leafos_gui_draw_text(window, x, y, text, length, rgb)` — fixed `8x8` font, up to `64` bytes per single line (or newline-separated text block) and up to `32` retained text items per window.
   - `leafos_gui_draw_text_rows(window, rows, count)` — batches up to `32` `leafos_gui_text_row_t` entries in a single redraw.
   - Colors use `0x00RRGGBB` format (for example, `0x18263c`).
3. Poll `leafos_gui_event_t` in a loop with `leafos_gui_poll_event(&event, sizeof(event))`, sleeping (`leafos_sleep(1)`) or yielding (`leafos_yield()`) when it returns `LEAFOS_EAGAIN`.
4. Close the window on exit with `leafos_gui_close_window(window)`.

Event kinds are `LEAFOS_GUI_EVENT_KEY` (`x_or_key` holds the key byte), `LEAFOS_GUI_EVENT_MOUSE` (window-local `x`, `y`, `buttons`, and signed `wheel_delta`), `LEAFOS_GUI_EVENT_CLICK` (window-local `x`, `y`, and pressed button), and `LEAFOS_GUI_EVENT_CLOSED`. Mouse button bits are `LEAFOS_MOUSE_BUTTON_LEFT`, `LEAFOS_MOUSE_BUTTON_RIGHT`, and `LEAFOS_MOUSE_BUTTON_MIDDLE`.

### Pixel surfaces

For apps that render their own pixels instead of retained rectangles and text:

1. Create a window with `leafos_gui_create_window`.
2. Allocate a `width * height * 4` byte RGBA buffer (for example with `leafos_malloc` or `leafos_mmap`).
3. Register it with `leafos_surface_create(window, width, height, pixels)`, which returns a surface ID (up to `8` surfaces per task).
4. Fill the buffer and call `leafos_surface_present(surface, x, y, width, height)` to blit a dirty sub-rectangle into the window. The rectangle is clipped to the surface, window, and screen.
5. Release the surface with `leafos_surface_destroy(surface)` before closing the window.

The pixel buffer must stay mapped while the surface exists; destroying the surface does not free it.

Minimal GUI template:

```c
#include "leafos.h"

int main(void) {
    leafos_result_t win = leafos_gui_create_window(
        LEAFOS_GUI_CENTER, LEAFOS_GUI_CENTER, 320, 180, "Hello GUI", 9
    );
    if (win < 0) {
        return 1;
    }

    leafos_u64 window = (leafos_u64)win;
    leafos_gui_draw_rect(window, 16, 48, 288, 112, 0x18263c);
    leafos_gui_draw_text(window, 28, 64, "Press Esc or close window", 25, 0xebf5ff);

    leafos_gui_event_t event;
    for (;;) {
        leafos_result_t r = leafos_gui_poll_event(&event, sizeof(event));
        if (r == 0) {
            if (event.kind == LEAFOS_GUI_EVENT_CLOSED) {
                return 0;
            }
            if (event.kind == LEAFOS_GUI_EVENT_KEY &&
                (event.x_or_key == 0x1b || event.x_or_key == 0x03)) {
                break;
            }
        } else if (r == LEAFOS_EAGAIN) {
            leafos_sleep(1);
        } else {
            break;
        }
    }

    leafos_gui_close_window(window);
    return 0;
}
```

For full GUI examples in the repository, see `tests/fixtures/gui_demo_app.c` and `userland/apps/calculator/calculator.c`.

---

## Step 3: Compile, link, and package as `.app`

Compile your source together with `userland/leafos_start.S`, `userland/leafos_syscall.S`, and (if needed) `userland/apps/shared/runtime.c`, link with `userland/app.ld`, extract the `.text`+`.rodata` and `.data` sections, and package them with `tools/pack-leaf-app.ps1`.

Here is a PowerShell build script template (`tools/build-hello-app.ps1`):

```powershell
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$build = Join-Path $root "build\hello-app"
$clang = (Get-Command clang -ErrorAction Stop).Source
$ld = (Get-Command ld.lld -ErrorAction Stop).Source

$objcopyCmd = Get-Command llvm-objcopy -ErrorAction SilentlyContinue
if (-not $objcopyCmd) { $objcopyCmd = Get-Command objcopy -ErrorAction Stop }
$objcopy = $objcopyCmd.Source

$objdumpCmd = Get-Command llvm-objdump -ErrorAction SilentlyContinue
if (-not $objdumpCmd) { $objdumpCmd = Get-Command objdump -ErrorAction Stop }
$objdump = $objdumpCmd.Source

New-Item -ItemType Directory -Path $build -Force | Out-Null

$compileFlags = @(
    "-target", "x86_64-unknown-none",
    "-ffreestanding",
    "-fno-stack-protector",
    "-fno-builtin",
    "-mcmodel=large",
    "-mno-red-zone",
    "-O2",
    "-I", (Join-Path $root "userland")
)

$units = @(
    @{ Src = (Join-Path $root "userland\apps\hello\hello.c"); Obj = (Join-Path $build "hello.o") },
    @{ Src = (Join-Path $root "userland\apps\shared\runtime.c"); Obj = (Join-Path $build "runtime.o") },
    @{ Src = (Join-Path $root "userland\leafos_start.S"); Obj = (Join-Path $build "leafos_start.o") },
    @{ Src = (Join-Path $root "userland\leafos_syscall.S"); Obj = (Join-Path $build "leafos_syscall.o") }
)

foreach ($u in $units) {
    & $clang @compileFlags -c $u.Src -o $u.Obj
    if ($LASTEXITCODE -ne 0) { throw "Failed to compile $($u.Src)" }
}

$elf = Join-Path $build "hello.elf"
& $ld -flavor gnu -m elf_x86_64 -T (Join-Path $root "userland\app.ld") `
    (Join-Path $build "leafos_start.o") `
    (Join-Path $build "hello.o") `
    (Join-Path $build "runtime.o") `
    (Join-Path $build "leafos_syscall.o") `
    -o $elf
if ($LASTEXITCODE -ne 0) { throw "Failed to link ELF." }

$code = Join-Path $build "hello.code"
$data = Join-Path $build "hello.data"
& $objcopy --only-section=.text --only-section=.rodata -O binary $elf $code
if ($LASTEXITCODE -ne 0) { throw "Failed to extract code." }
& $objcopy --only-section=.data -O binary $elf $data
if ($LASTEXITCODE -ne 0) { throw "Failed to extract data." }

# Read .bss size from the ELF so the kernel allocates zero-filled BSS at load time.
$bssSize = [UInt64]0
foreach ($line in (& $objdump -h $elf)) {
    if ($line -match '^\s*\d+\s+\.bss\s+([0-9a-fA-F]+)') {
        $bssSize = [Convert]::ToUInt64($Matches[1], 16)
    }
}

& (Join-Path $root "tools\pack-leaf-app.ps1") `
    -CodePath $code `
    -DataPath $data `
    -BssSize $bssSize `
    -OutputPath (Join-Path $root "rootfs\apps\hello.app")
if ($LASTEXITCODE -ne 0) { throw "Failed to package .app." }

Write-Output "Created rootfs\apps\hello.app"
```

> [!NOTE]
> If your app uses uninitialized globals or `static` arrays (`.bss`), you **must** pass `-BssSize` to `tools/pack-leaf-app.ps1` (which defaults to `0`). See `tools/build-interactive-apps.ps1` for an example that also verifies the ELF section layout matches the loader's contiguous `.data` + `.bss` mapping.

Run your build script from the repository root:

```powershell
.\tools\build-hello-app.ps1
```

If you want `src/kernel/make.ps1` to rebuild your app automatically during kernel builds, add your script name to `$app_builders` in `src/kernel/make.ps1`.

---

## Step 4: Include in the OS image and run

Placing the `.app` under `rootfs/apps/` makes it available for the OS images:

1. **Read-only initrd (`build/initrd.tar`)**: Rebuilt automatically from `rootfs/` every time `src/bootloader/UEFI/build_and_run.sh` runs.
2. **ext2 data disk (`build/ext2.img`)**: `build_and_run.sh` only generates `build/ext2.img` if it does not already exist so persistent changes are preserved. To update `build/ext2.img` with your new app from `rootfs/` (note: this replaces `build/ext2.img` and discards prior edits on the virtual disk):

```powershell
.\tools\build-ext2-image.ps1 -Root .\rootfs -Output .\build\ext2.img
```

> [!IMPORTANT]
> `build-ext2-image.ps1` only accepts filenames containing `[A-Za-z0-9._-]+`.

Once booted into the LeafOS shell, launch your app from the initrd or ext2 disk:

```text
run apps/hello.app one two
diskrun apps/hello.app one two
```

Apps loaded from ext2 also support shell pipelines and I/O redirection:

```text
diskrun apps/hello.app world | diskrun apps/cat.app
diskrun apps/hello.app world > out.txt
```

Press `Ctrl+C` in the shell to interrupt a running foreground app (exits with status `130`).

---

## C SDK quick reference

All declarations live in `userland/leafos.h`. Negative return values use negative errno codes.

### Console and file descriptors

- `leafos_write(buffer, length)` / `leafos_read(buffer, capacity)` — Direct console write and nonblocking keyboard read.
- `leafos_fd_read(fd, buffer, capacity)` / `leafos_fd_write(fd, buffer, length)` — Read/write standard descriptors (`LEAFOS_STDIN` = `0`, `LEAFOS_STDOUT` = `1`, `LEAFOS_STDERR` = `2`), pipe descriptors, or file descriptors (up to `LEAFOS_MAX_FDS` = `16`).
- `leafos_pipe(&read_fd, &write_fd)` — Create a bounded in-memory pipe (4096 bytes).
- `leafos_dup2(source_fd, target_fd)` / `leafos_close(fd)` — Duplicate or close descriptors. Always close unused inherited pipe write ends so readers receive EOF.

### Filesystem (ext2 data disk)

- `leafos_open(path, path_len, LEAFOS_O_RDONLY | LEAFOS_O_WRONLY | LEAFOS_O_RDWR | LEAFOS_O_CREAT | LEAFOS_O_TRUNC)` / `leafos_seek(fd, offset, whence)` — Open a file and reposition its offset (`LEAFOS_SEEK_SET`, `LEAFOS_SEEK_CUR`, `LEAFOS_SEEK_END`).
- `leafos_read_file(path, path_len, buffer, capacity)`
- `leafos_write_file(path, path_len, buffer, length)`
- `leafos_list_dir(path, path_len, buffer, capacity)`
- `leafos_mkdir(path, path_len)`
- `leafos_remove(path, path_len, kind)` (`0` for file, `1` for empty directory)

### Memory

- `leafos_mmap(addr, length, prot, flags, fd, offset)` / `leafos_munmap(addr, length)` — Map or unmap page-aligned anonymous pages in the task's address space. `prot` must be `LEAFOS_PROT_READ`, `LEAFOS_PROT_READ | LEAFOS_PROT_WRITE`, or `LEAFOS_PROT_READ | LEAFOS_PROT_EXEC`. `LEAFOS_MAP_FIXED` replaces overlapping mappings; `fd` and `offset` are ignored.
- `leafos_memory_limit(limit)` — Query (`0`) or set the per-task limit on dynamically mapped bytes.
- `leafos_malloc(size)` / `leafos_free(ptr)` / `leafos_realloc(ptr, size)` — Heap allocator from `userland/heap.c` (link it if used).

### Processes, scheduling, and system

- `leafos_exit(status)` — Terminate the current task.
- `leafos_yield()` — Yield the CPU to another runnable task.
- `leafos_sleep(ticks)` / `leafos_sleep_seconds(seconds)` — Sleep for PIT timer ticks (`LEAFOS_TICKS_PER_SECOND` = `100`, max `360000` ticks / `3600` seconds).
- `leafos_get_ticks()` — Current kernel tick count.
- `leafos_spawn(path, path_len)` / `leafos_spawn_with_arguments(path, path_len, argv, argc)` / `leafos_spawn_with_arguments_and_fd_closes(...)` — Launch a child `.app` from ext2.
- `leafos_wait(child_task, &exit_status)` — Wait for a specific child task ID (or `0` for any child) and reap it.
- `leafos_kill(task_id)` — Terminate a non-running task (exit code `137`).
- `leafos_task_list(tasks, buffer_len)` — Copy `leafos_task_info_t` records (including a NUL-terminated task name) into user memory.
- `leafos_sysinfo(&info, sizeof(info))` — Read `leafos_sysinfo_t` (uptime, heap bytes, task counts, CPU count).
- `leafos_shutdown()` — Request ACPI S5 shutdown.

### GUI

- `leafos_gui_create_window(x, y, width, height, title, title_len)`
- `leafos_gui_poll_event(&event, sizeof(event))` (`LEAFOS_GUI_EVENT_KEY`, `LEAFOS_GUI_EVENT_MOUSE`, `LEAFOS_GUI_EVENT_CLOSED`, `LEAFOS_GUI_EVENT_CLICK`)
- `leafos_gui_draw_rect(window_id, x, y, width, height, rgb)`
- `leafos_gui_draw_text(window_id, x, y, text, length, rgb)`
- `leafos_gui_draw_text_rows(window_id, rows, count)`
- `leafos_gui_close_window(window_id)`
- `leafos_surface_create(window_id, width, height, pixel_buffer)` / `leafos_surface_present(surface_id, x, y, width, height)` / `leafos_surface_destroy(surface_id)` — Per-task RGBA pixel surfaces (up to `8` per task).

### Error codes

| Constant | Value | Meaning |
| --- | ---: | --- |
| `LEAFOS_ENOENT` | `-2` | Missing file, directory, or task |
| `LEAFOS_EIO` | `-5` | I/O error |
| `LEAFOS_E2BIG` | `-7` | Request exceeds size, path, argument, or sleep limit |
| `LEAFOS_EAGAIN` | `-11` | No input or GUI event available (or window limit reached) |
| `LEAFOS_ENOMEM` | `-12` | Out of memory or memory limit exceeded (kernel value; not defined in `leafos.h`) |
| `LEAFOS_EFAULT` | `-14` | Invalid or unmapped user buffer pointer |
| `LEAFOS_EEXIST` | `-17` | Directory already exists |
| `LEAFOS_EINVAL` | `-22` | Invalid argument, descriptor, geometry, or format |
| `LEAFOS_EMFILE` | `-24` | Descriptor table full |
| `LEAFOS_EPIPE` | `-32` | Write to a pipe with no open read ends |
| `LEAFOS_ENOSYS` | `-38` | Unknown syscall number |
| `LEAFOS_ENOTEMPTY` | `-39` | Directory is not empty |

For the complete per-syscall reference (arguments, return values, limits, and struct layouts), see [Syscalls.md](./Syscalls.md).
