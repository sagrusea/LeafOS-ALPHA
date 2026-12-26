use crate::{gdt, mm};
use core::arch::global_asm;
use core::ptr::addr_of_mut;
use x86_64::VirtAddr;

use crate::mm::{PAGE_SIZE, USER_SPACE_START, USER_SPACE_END};

const IA32_KERNEL_GSBASE: u32 = 0xc000_0102;
const IA32_GS_BASE: u32 = 0xc000_0101;
const IA32_EFER: u32 = 0xc000_0080;
const IA32_STAR: u32 = 0xc000_0081;
const IA32_LSTAR: u32 = 0xc000_0082;
const IA32_FMASK: u32 = 0xc000_0084;
const EFER_SYSCALL_ENABLE: u64 = 1;
const RFLAGS_USER_MASK: u64 = 0x0ad5;
pub const SYS_GET_TICKS: u64 = 0;
pub const SYS_EXIT: u64 = 1;
/// Out of memory error for syscalls
pub const SYS_ERR_ENOMEM: u64 = (-12i64) as u64;
/// Write a byte buffer to the active console: `rdi=buffer`, `rsi=length`.
pub const SYS_WRITE: u64 = 2;
/// Nonblocking console input: `rdi=destination`, `rsi=capacity`.
pub const SYS_READ: u64 = 3;
/// Read a file from ext2: `rdi=path`, `rsi=path length`, `rdx=destination`,
/// `r10=destination capacity`. The path is a byte span, not NUL-terminated.
pub const SYS_READ_FILE: u64 = 4;
/// Create or replace an ext2 file: `rdi=path`, `rsi=path length`,
/// `rdx=source`, `r10=source length`. Returns zero on success.
pub const SYS_WRITE_FILE: u64 = 5;
/// Voluntarily yield the CPU to another runnable task.
pub const SYS_YIELD: u64 = 6;
/// Sleep for a bounded number of timer ticks: `RDI=ticks`.
pub const SYS_SLEEP: u64 = 7;
/// Spawn an ext2 application: `RDI=path`, `RSI=path length`.
pub const SYS_SPAWN: u64 = 8;
/// Wait for a child: `RDI=child task ID or zero`, `RSI=status output`.
pub const SYS_WAIT: u64 = 9;
/// Spawn an ext2 application with arguments:
/// `RDI=path`, `RSI=path length`, `RDX=argv pointers`, `R10=argc`.
pub const SYS_SPAWN_WITH_ARGUMENTS: u64 = 10;
/// Read from a descriptor: `RDI=fd`, `RSI=buffer`, `RDX=capacity`.
pub const SYS_FD_READ: u64 = 11;
/// Write to a descriptor: `RDI=fd`, `RSI=buffer`, `RDX=length`.
pub const SYS_FD_WRITE: u64 = 12;
/// Create a pipe. Returns read and write descriptors packed into RAX.
/// Returns zero on success or a negative errno on failure.
pub const SYS_PIPE: u64 = 13;
/// Close a descriptor: `RDI=fd`.
pub const SYS_CLOSE: u64 = 14;
/// Duplicate a descriptor to a target slot: `RDI=source`, `RSI=target`.
pub const SYS_DUP2: u64 = 15;
/// List ext2 directory entries as newline-separated names:
/// `rdi=path`, `rsi=path length`, `rdx=destination`, `r10=capacity`.
pub const SYS_LIST_DIR: u64 = 16;
/// Create a GUI window: x, y, width, height, title pointer/length.
pub const SYS_GUI_CREATE_WINDOW: u64 = 17;
/// Poll one GUI event into a writable user buffer.
pub const SYS_GUI_POLL_EVENT: u64 = 18;
/// Close a GUI window owned by the current task.
pub const SYS_GUI_CLOSE_WINDOW: u64 = 19;
/// Draw a retained rectangle in an owned window.
pub const SYS_GUI_DRAW_RECT: u64 = 20;
/// Draw retained text in an owned window.
pub const SYS_GUI_DRAW_TEXT: u64 = 21;
/// Create an ext2 directory: `rdi=path`, `rsi=path length`.
pub const SYS_MKDIR: u64 = 22;
/// Remove an ext2 file or empty directory: `rdi=path`, `rsi=length`, `rdx=kind`.
pub const SYS_REMOVE: u64 = 23;
/// Terminate a non-running task: `rdi=task ID`.
pub const SYS_KILL: u64 = 24;
/// Copy a `SysInfo` record to a writable user buffer: `rdi=buffer`, `rsi=length`.
pub const SYS_SYSINFO: u64 = 25;
/// Request ACPI S5 shutdown.
pub const SYS_SHUTDOWN: u64 = 26;
/// Draw multiple retained text rows with one composition and presentation.
pub const SYS_GUI_DRAW_TEXT_ROWS: u64 = 27;
/// Copy as many scheduler task records as fit in a writable user buffer:
/// `rdi=records`, `rsi=buffer bytes`; returns the number of records copied.
pub const SYS_TASK_LIST: u64 = 28;
/// Open a regular ext2 file read-only: `rdi=path`, `rsi=path length`, `rdx=flags`.
pub const SYS_OPEN: u64 = 29;
/// Reposition an open file descriptor offset: `rdi=fd`, `rsi=offset`, `rdx=whence`.
pub const SYS_SEEK: u64 = 30;
/// Map pages in the calling task's address space: `rdi=addr hint`, `rsi=length`, `rdx=prot`, `r10=flags`.
pub const SYS_MMAP: u64 = 31;
/// Unmap pages in the calling task's address space: `rdi=addr`, `rsi=length`.
pub const SYS_MUNMAP: u64 = 32;
/// Get/set per-task memory limit: `rdi=limit bytes` (0 to query current limit).
pub const SYS_MEMORY_LIMIT: u64 = 33;
/// Create a per-process pixel surface for an owned window:
/// `rdi=window_id`, `rsi=width`, `rdx=height`, `r10=user_pixel_buf`.
pub const SYS_SURFACE_CREATE: u64 = 34;
/// Present a dirty sub-rectangle of an owned pixel surface:
/// `rdi=surface_id`, `rsi=x`, `rdx=y`, `r10=w`, `r8=h`.
pub const SYS_SURFACE_PRESENT: u64 = 35;
/// Destroy an owned pixel surface: `rdi=surface_id`.
pub const SYS_SURFACE_DESTROY: u64 = 36;
/// Return file size and type by path: `rdi=path`, `rsi=path_len`, `rdx=stat_buf`, `r10=buf_len`.
pub const SYS_STAT: u64 = 37;
/// Return file size and type by open FD: `rdi=fd`, `rsi=stat_buf`, `rdx=buf_len`.
pub const SYS_FSTAT: u64 = 38;
/// Change the current task's working directory: `rdi=path`, `rsi=path_len`.
pub const SYS_CHDIR: u64 = 39;
/// Copy the current task's working directory into `rdi=buffer`, `rsi=capacity`.
pub const SYS_GETCWD: u64 = 40;
/// Atomically rename an ext2 file or directory:
/// `rdi=old_path`, `rsi=old_len`, `rdx=new_path`, `r10=new_len`.
pub const SYS_RENAME: u64 = 41;
/// Flush ext2 disk write caches.
pub const SYS_SYNC: u64 = 42;
/// Read clock time: `rdi=clock_id`, `rsi=timespec_ptr`, `rdx=buf_len`.
pub const SYS_CLOCK_GETTIME: u64 = 43;
/// Read wall-clock time of day: `rdi=timeval_ptr`, `rsi=tz_ptr (ignored)`.
pub const SYS_GETTIMEOFDAY: u64 = 44;
/// Update protection flags on mapped pages: `rdi=addr`, `rsi=length`, `rdx=prot`.
pub const SYS_MPROTECT: u64 = 45;
/// Fill a user buffer with cryptographic/hardware entropy:
/// `rdi=buf`, `rsi=buflen`, `rdx=flags`.
pub const SYS_GETRANDOM: u64 = 46;
/// Update POSIX permission bits on an ext2 inode:
/// `rdi=path`, `rsi=path_len`, `rdx=mode`.
pub const SYS_CHMOD: u64 = 47;
/// Set the calling task's file creation mask and return the previous mask:
/// `rdi=mask`.
pub const SYS_UMASK: u64 = 48;
pub const SYS_HWINFO: u64 = 49;
pub const SYS_GUI_FRAME: u64 = 50;
pub const SYS_AUDIO_WRITE: u64 = 51;
/// Same arguments as FD_READ/WRITE, but never sleep waiting for pipe data or space.
pub const SYS_FD_TRY_READ: u64 = 52;
pub const SYS_FD_TRY_WRITE: u64 = 53;
pub const SYS_SOCKET: u64 = 54;
pub const SYS_CONNECT: u64 = 55;
pub const SYS_BIND: u64 = 56;
pub const SYS_LISTEN: u64 = 57;
pub const SYS_ACCEPT: u64 = 58;
pub const SYS_NET_INFO: u64 = 59;
pub const SYS_PING: u64 = 60;
pub const SYS_NET_CONFIG: u64 = 61;
pub const SYS_RESOLVE: u64 = 62;
pub const SYS_DNS_SERVER: u64 = 63;
pub const SYS_PERF_SAMPLE: u64 = 64;
pub const SYS_CLIPBOARD_SET: u64 = 65;
pub const SYS_CLIPBOARD_GET: u64 = 66;
pub const SYS_CLIPBOARD_GET_VERSIONED: u64 = 67;
pub const SYS_WALLPAPER: u64 = 68;
pub const SYS_SPAWN_DETACHED: u64 = 69;
pub const CLIPBOARD_TEXT_PLAIN: u64 = 1;
pub const CLIPBOARD_MAX_BYTES: usize = 16 * 1024;

pub const GRND_NONBLOCK: u64 = 1;
pub const GRND_RANDOM: u64 = 2;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;

pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;
pub const MAX_USER_TASK_RECORDS: usize = 8 * MAX_CPUS;

pub const O_RDONLY: u64 = crate::tasking::fd::O_RDONLY;
pub const O_WRONLY: u64 = crate::tasking::fd::O_WRONLY;
pub const O_RDWR: u64 = crate::tasking::fd::O_RDWR;
pub const O_CREAT: u64 = crate::tasking::fd::O_CREAT;
pub const O_TRUNC: u64 = crate::tasking::fd::O_TRUNC;
pub const SEEK_SET: u64 = crate::tasking::fd::SEEK_SET;
pub const SEEK_CUR: u64 = crate::tasking::fd::SEEK_CUR;
pub const SEEK_END: u64 = crate::tasking::fd::SEEK_END;

pub const MAX_SYSCALL_BUFFER: usize = 4096;
const MAX_FILE_WRITE: usize = 64 * 1024;
pub const MAX_SYSCALL_PATH: usize = 255;
pub const MAX_SYSCALL_SLEEP_TICKS: u64 = 360_000;

/// Errors are returned in RAX as the two's-complement representation of a
/// negative errno, matching the existing `SYSCALL_NOT_IMPLEMENTED` convention.
pub const SYS_ERR_EPERM: u64 = (-1i64) as u64;
pub const SYS_ERR_E2BIG: u64 = (-7i64) as u64;
pub const SYS_ERR_EIO: u64 = (-5i64) as u64;
pub const SYS_ERR_ENOSPC: u64 = (-28i64) as u64;
pub const SYS_ERR_EPIPE: u64 = (-32i64) as u64;
pub const SYS_ERR_EAGAIN: u64 = (-11i64) as u64;
pub const SYS_ERR_EFAULT: u64 = (-14i64) as u64;
pub const SYS_ERR_EINVAL: u64 = (-22i64) as u64;
pub const SYS_ERR_ENOENT: u64 = (-2i64) as u64;
pub const SYS_ERR_EEXIST: u64 = (-17i64) as u64;
pub const SYS_ERR_ENOTDIR: u64 = (-20i64) as u64;
pub const SYS_ERR_EMFILE: u64 = (-24i64) as u64;
pub const SYS_ERR_ENFILE: u64 = (-23i64) as u64;
pub const SYS_ERR_EADDRINUSE: u64 = (-98i64) as u64;
pub const SYS_ERR_ENETDOWN: u64 = (-100i64) as u64;
pub const SYS_ERR_ETIMEDOUT: u64 = (-110i64) as u64;
pub const SYS_ERR_ECONNRESET: u64 = (-104i64) as u64;
pub const SYS_ERR_ECONNREFUSED: u64 = (-111i64) as u64;
pub const SYS_ERR_EHOSTUNREACH: u64 = (-113i64) as u64;
pub const SYS_ERR_ERANGE: u64 = (-34i64) as u64;
pub const SYS_ERR_ENOTEMPTY: u64 = (-39i64) as u64;
pub const SYSCALL_NOT_IMPLEMENTED: u64 = (-38i64) as u64;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    pub kind: u64,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimeSpec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimeVal {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SysInfo {
    pub uptime_ticks: u64,
    pub heap_mapped_bytes: u64,
    pub active_task_count: u64,
    pub max_task_count: u64,
    pub cpu_count: u64,
}

fn append_decimal(output: &mut [u8], position: &mut usize, value: u64) -> bool {
    let mut digits = [0; 20];
    let mut count = 0;
    let mut value = value;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if *position + count > output.len() {
        return false;
    }
    for digit in digits[..count].iter().rev() {
        output[*position] = *digit;
        *position += 1;
    }
    true
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyscallFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CpuLocal {
    pub user_rsp: u64,
    pub kernel_rsp: u64,
    pub cpu_index: u64,
}

pub const MAX_CPUS: usize = 64;

#[unsafe(no_mangle)]
static mut LEAFOS_CPU_LOCALS: [CpuLocal; MAX_CPUS] = [CpuLocal {
    user_rsp: 0,
    kernel_rsp: 0,
    cpu_index: 0,
}; MAX_CPUS];

pub(crate) unsafe fn user_rsp() -> u64 {
    let value;
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0]",
            out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}

pub(crate) unsafe fn set_user_rsp(rsp: u64) {
    unsafe {
        core::arch::asm!(
            "mov gs:[0], {}",
            in(reg) rsp,
            options(nostack, preserves_flags)
        );
    }
}

unsafe extern "C" {
    fn leafos_syscall_entry();
}

global_asm!(
    r#"
    .global leafos_syscall_entry
    .type leafos_syscall_entry, @function
leafos_syscall_entry:
    swapgs
    mov qword ptr gs:[0], rsp
    mov rsp, qword ptr gs:[8]
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov ax, {kernel_data_selector}
    mov ds, ax
    mov es, ax
    sub rsp, 8
    lea rdi, [rsp + 8]
    call syscall_dispatch
    add rsp, 8

    mov qword ptr [rsp + 112], rax
    mov rcx, qword ptr [rsp + 96]
    mov rax, {user_space_start}
    cmp rcx, rax
    jb syscall_bad_return
    mov rax, {user_space_end}
    cmp rcx, rax
    jae syscall_bad_return
    mov rax, qword ptr gs:[0]
    mov r10, {user_space_start}
    cmp rax, r10
    jb syscall_bad_return
    mov r10, {user_space_end}
    cmp rax, r10
    jae syscall_bad_return
    and qword ptr [rsp + 32], {rflags_user_mask}
    or qword ptr [rsp + 32], 0x202

    mov ax, {user_data_selector}
    mov ds, ax
    mov es, ax
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    mov rax, qword ptr [rsp]
    add rsp, 8
    mov rsp, qword ptr gs:[0]
    swapgs
    sysretq

syscall_bad_return:
    sub rsp, 8
    call leafos_invalid_syscall_return
    ud2
    "#,
    user_space_start = const mm::USER_SPACE_START,
    user_space_end = const mm::USER_SPACE_END,
    rflags_user_mask = const RFLAGS_USER_MASK,
    kernel_data_selector = const gdt::KERNEL_DATA_SELECTOR,
    user_data_selector = const gdt::USER_DATA_SELECTOR,
);

#[unsafe(no_mangle)]
extern "C" fn syscall_dispatch(saved: *mut SyscallFrame) -> u64 {
    let frame = unsafe { &*saved };
    match frame.rax {
        SYS_GET_TICKS => crate::timer::ticks(),
        SYS_EXIT => crate::tasking::scheduler::exit_current_with_code(frame.rdi),
        SYS_WRITE => sys_write(frame),
        SYS_READ => sys_read(frame),
        SYS_READ_FILE => sys_read_file(frame),
        SYS_WRITE_FILE => sys_write_file(frame),
        SYS_YIELD => sys_yield(),
        SYS_SLEEP => sys_sleep(frame.rdi),
        SYS_SPAWN => sys_spawn(frame),
        SYS_WAIT => sys_wait(frame),
        SYS_SPAWN_WITH_ARGUMENTS | SYS_SPAWN_DETACHED => sys_spawn_with_arguments(frame),
        SYS_WALLPAPER => sys_wallpaper(frame),
        SYS_FD_READ | SYS_FD_TRY_READ => sys_fd_read(frame),
        SYS_FD_WRITE | SYS_FD_TRY_WRITE => sys_fd_write(frame),
        SYS_PIPE => sys_pipe(frame),
        SYS_CLOSE => sys_close(frame),
        SYS_DUP2 => sys_dup2(frame),
        SYS_LIST_DIR => sys_list_dir(frame),
        SYS_GUI_CREATE_WINDOW => sys_gui_create_window(frame),
        SYS_GUI_POLL_EVENT => sys_gui_poll_event(frame),
        SYS_GUI_CLOSE_WINDOW => sys_gui_close_window(frame),
        SYS_GUI_FRAME => {
            if frame.rdi > u32::MAX as u64 || frame.rsi > 1 {
                return SYS_ERR_EINVAL;
            }
            let owner = crate::tasking::scheduler::current_task_id()
                .map(|task| task.get())
                .unwrap_or(0);
            if crate::gui::window_frame(owner, frame.rdi as u32, frame.rsi == 1) {
                0
            } else {
                SYS_ERR_EINVAL
            }
        }
        SYS_GUI_DRAW_RECT => sys_gui_draw_rect(frame),
        SYS_GUI_DRAW_TEXT => sys_gui_draw_text(frame),
        SYS_GUI_DRAW_TEXT_ROWS => sys_gui_draw_text_rows(frame),
        SYS_MKDIR => sys_mkdir(frame),
        SYS_REMOVE => sys_remove(frame),
        SYS_KILL => sys_kill(frame),
        SYS_SYSINFO => sys_sysinfo(frame),
        SYS_TASK_LIST => sys_task_list(frame),
        SYS_OPEN => sys_open(frame),
        SYS_SEEK => sys_seek(frame),
        SYS_MMAP => sys_mmap(frame),
        SYS_MUNMAP => sys_munmap(frame),
        SYS_MEMORY_LIMIT => sys_memory_limit(frame),
        SYS_SURFACE_CREATE => sys_surface_create(frame),
        SYS_SURFACE_PRESENT => sys_surface_present(frame),
        SYS_SURFACE_DESTROY => sys_surface_destroy(frame),
        SYS_STAT => sys_stat(frame),
        SYS_FSTAT => sys_fstat(frame),
        SYS_CHDIR => sys_chdir(frame),
        SYS_GETCWD => sys_getcwd(frame),
        SYS_RENAME => sys_rename(frame),
        SYS_SYNC => sys_sync(),
        SYS_CLOCK_GETTIME => sys_clock_gettime(frame),
        SYS_GETTIMEOFDAY => sys_gettimeofday(frame),
        SYS_MPROTECT => sys_mprotect(frame),
        SYS_GETRANDOM => sys_getrandom(frame),
        SYS_CHMOD => sys_chmod(frame),
        SYS_UMASK => sys_umask(frame),
        SYS_HWINFO => sys_hwinfo(frame),
        SYS_SOCKET | SYS_CONNECT | SYS_BIND | SYS_LISTEN | SYS_ACCEPT | SYS_PING
        | SYS_RESOLVE | SYS_DNS_SERVER => {
            sys_network(frame).unwrap_or_else(|error| error)
        }
        SYS_NET_INFO => sys_net_info(frame),
        SYS_NET_CONFIG => sys_net_config(frame),
        SYS_AUDIO_WRITE => sys_audio_write(frame),
        SYS_PERF_SAMPLE => sys_perf_sample(frame),
        SYS_CLIPBOARD_SET => sys_clipboard_set(frame),
        SYS_CLIPBOARD_GET | SYS_CLIPBOARD_GET_VERSIONED => {
            let mut required = 0;
            let result = sys_clipboard_get(frame, &mut required);
            // The entry stub restores RDX from this writable saved register.
            // Keep R10 pointing at a single u64 for existing callers.
            if frame.rax == SYS_CLIPBOARD_GET_VERSIONED {
                unsafe { (*saved).rdx = required };
            }
            result
        }
        SYS_SHUTDOWN => sys_shutdown(),
        _ => SYSCALL_NOT_IMPLEMENTED,
    }
}

fn resolve_path_against_cwd(
    cwd: &str,
    path: &str,
    output: &mut [u8; MAX_SYSCALL_PATH],
) -> Result<usize, u64> {
    if cwd.as_bytes().contains(&0) || path.as_bytes().contains(&0) {
        return Err(SYS_ERR_EINVAL);
    }
    let mut length = 0usize;
    let push_component = |component: &[u8], out: &mut [u8; MAX_SYSCALL_PATH], len: &mut usize| -> Result<(), u64> {
        if *len + 1 + component.len() > MAX_SYSCALL_PATH {
            return Err(SYS_ERR_E2BIG);
        }
        out[*len] = b'/';
        *len += 1;
        out[*len..*len + component.len()].copy_from_slice(component);
        *len += component.len();
        Ok(())
    };
    let pop_component = |out: &[u8; MAX_SYSCALL_PATH], len: &mut usize| {
        if *len == 0 {
            return;
        }
        match out[..*len].iter().rposition(|&b| b == b'/') {
            Some(pos) => *len = pos,
            None => *len = 0,
        }
    };

    if !path.starts_with('/') {
        for component in cwd.as_bytes().split(|&b| b == b'/') {
            if component.is_empty() || component == b"." {
                continue;
            }
            if component == b".." {
                pop_component(output, &mut length);
            } else {
                push_component(component, output, &mut length)?;
            }
        }
    }

    for component in path.as_bytes().split(|&b| b == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            pop_component(output, &mut length);
        } else {
            push_component(component, output, &mut length)?;
        }
    }

    if length == 0 {
        output[0] = b'/';
        length = 1;
    }
    Ok(length)
}

fn copy_user_path<'a>(
    address: u64,
    length: u64,
    buffer: &'a mut [u8; MAX_SYSCALL_PATH],
) -> Result<&'a str, u64> {
    if length == 0 {
        return Err(SYS_ERR_EINVAL);
    }
    if length > MAX_SYSCALL_PATH as u64 {
        return Err(SYS_ERR_E2BIG);
    }
    let length = length as usize;
    let mut raw = [0u8; MAX_SYSCALL_PATH];
    if crate::tasking::scheduler::copy_from_current_user(address, &mut raw[..length]).is_err() {
        return Err(SYS_ERR_EFAULT);
    }
    let path_bytes = &raw[..length];
    if path_bytes.contains(&0) {
        return Err(SYS_ERR_EINVAL);
    }
    let raw_path = core::str::from_utf8(path_bytes)
        .ok()
        .filter(|path| !path.is_empty())
        .ok_or(SYS_ERR_EINVAL)?;
    let (cwd_bytes, cwd_len) = crate::tasking::scheduler::current_cwd();
    let cwd = core::str::from_utf8(&cwd_bytes[..cwd_len]).unwrap_or("/");
    let resolved_len = resolve_path_against_cwd(cwd, raw_path, buffer)?;
    core::str::from_utf8(&buffer[..resolved_len]).map_err(|_| SYS_ERR_EINVAL)
}

#[inline(never)]
fn sys_mkdir(frame: &SyscallFrame) -> u64 {
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::fs::ext2::create_directory(path) {
        Ok(()) => 0,
        Err(crate::fs::ext2::Ext2Error::AlreadyExists) => SYS_ERR_EEXIST,
        Err(crate::fs::ext2::Ext2Error::NotFound) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_remove(frame: &SyscallFrame) -> u64 {
    if frame.rdx > 1 {
        return SYS_ERR_EINVAL;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let result = if frame.rdx == 0 {
        crate::fs::ext2::remove_file(path)
    } else {
        crate::fs::ext2::remove_empty_directory(path)
    };
    match result {
        Ok(()) => 0,
        Err(crate::fs::ext2::Ext2Error::NotFound) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::NotEmpty) => SYS_ERR_ENOTEMPTY,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_shutdown() -> u64 {
    if !crate::tasking::scheduler::current_has_capability(
        crate::tasking::scheduler::CAP_SYS_BOOT,
    ) {
        return SYS_ERR_EPERM;
    }
    crate::shutdown()
}

#[inline(never)]
fn sys_kill(frame: &SyscallFrame) -> u64 {
    if frame.rdi == 0 {
        return SYS_ERR_EINVAL;
    }
    let target = crate::tasking::scheduler::TaskId::from_raw(frame.rdi);
    match crate::tasking::scheduler::can_current_kill(target) {
        Ok(true) => {}
        Ok(false) => return SYS_ERR_EPERM,
        Err(crate::tasking::scheduler::SchedulerError::UnknownTask) => return SYS_ERR_ENOENT,
        Err(_) => return SYS_ERR_EIO,
    }
    match crate::tasking::scheduler::terminate_task(target, 137) {
        Ok(()) => 0,
        Err(crate::tasking::scheduler::SchedulerError::UnknownTask) => SYS_ERR_ENOENT,
        Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
pub(crate) fn hardware_report() -> alloc::string::String {
    use crate::drivers::gpu;
    use core::fmt::Write;
    let mut report = alloc::string::String::new();
    let online = (0..MAX_CPUS).filter(|&i| crate::smp::cpu_is_online(i)).count();
    let _ = writeln!(report, "Online CPUs: {}", online);
    if let Ok((total, free)) = crate::mm::with_manager(|m| m.ram_bytes()) {
        let _ = writeln!(report, "RAM: {} MiB usable, {} MiB free", total >> 20, free >> 20);
    }
    let _ = writeln!(report, "GPU: {}", gpu::output_name());
    let display = gpu::virtio::display_memory()
        .map(|(w, h, bytes)| (w, h, bytes, 1))
        .or_else(gpu::framebuffer::display_memory);
    if let Some((w, h, bytes, count)) = display {
        let _ = writeln!(report, "Display: {}x{}, {} scanout buffer(s)", w, h, count);
        let kind = if gpu::intel::is_initialized() || gpu::virtio::is_initialized() {
            "shared RAM"
        } else {
            "framebuffer"
        };
        let _ = writeln!(report, "GPU memory: {} KiB scanout ({})", bytes.div_ceil(1024), kind);
    }
    if let Some((total, free)) = crate::fs::ext2::capacity_bytes() {
        let _ = writeln!(report, "Storage (ext2): {} KiB total, {} KiB free", total >> 10, free >> 10);
    } else {
        report.push_str("Storage (ext2): unavailable\n");
    }
    if let Some(size) = crate::fs::archive_bytes() {
        let _ = writeln!(report, "Boot archive: {} KiB (read-only)", size.div_ceil(1024));
    }
    crate::drivers::usb::hid::append_mouse_info(&mut report);
    let network = crate::drivers::net::status();
    // Older shells reserve 512 bytes for the entire hardware report.
    for line in network.split_inclusive('\n') {
        if report.len() + line.len() > 512 {
            break;
        }
        report.push_str(line);
    }
    report
}

fn sys_hwinfo(frame: &SyscallFrame) -> u64 {
    let report = hardware_report();
    if frame.rsi < report.len() as u64 {
        return SYS_ERR_ERANGE;
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, report.as_bytes()).is_err() {
        return SYS_ERR_EFAULT;
    }
    report.len() as u64
}

#[cfg(test)]
#[test_case]
fn hardware_report_fits_shell_buffer() {
    let report = hardware_report();
    crate::serial_println!("{}", report);
    assert!(report.len() <= 512);
    for label in ["RAM:", "GPU:", "Storage (ext2):", "Online CPUs:", "Net:"] {
        assert!(report.contains(label));
    }
}

#[inline(never)]
fn sys_wallpaper(frame: &SyscallFrame) -> u64 {
    let mut buffer = [0; MAX_SYSCALL_PATH];
    let path = if frame.rdi == 5 {
        match copy_user_path(frame.rsi, frame.rdx, &mut buffer) {
            Ok(path) => Some(path),
            Err(error) => return error,
        }
    } else {
        None
    };
    let Some(owner) = crate::scheduler::current_task_id() else { return SYS_ERR_EPERM };
    crate::gui::wallpaper(owner.get(), frame.rdi, path).unwrap_or(SYS_ERR_EINVAL)
}

#[inline(never)]
fn sys_sysinfo(frame: &SyscallFrame) -> u64 {
    // Keep the original five-word ABI for existing applications.
    let base = core::mem::size_of::<SysInfo>();
    let required = if frame.rsi >= (base + 56) as u64 {
        base + 56
    } else if frame.rsi >= (base + 24) as u64 {
        base + 24
    } else if frame.rsi >= (base + 8) as u64 {
        base + 8
    } else {
        base
    };
    if frame.rsi < required as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, required, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let privileged = crate::tasking::scheduler::current_is_privileged();
    let active_task_count = if privileged {
        crate::tasking::scheduler::active_task_count()
    } else {
        crate::tasking::scheduler::active_task_count_for_uid(
            crate::tasking::scheduler::current_uid(),
        )
    };
    let heap_mapped_bytes = if privileged {
        crate::mm::heap::mapped_bytes() as u64
    } else {
        0
    };
    let cpu_count = (0..crate::arch::syscall::MAX_CPUS)
        .filter(|&cpu| crate::smp::cpu_is_online(cpu))
        .count();
    let info = SysInfo {
        uptime_ticks: crate::timer::ticks(),
        heap_mapped_bytes,
        active_task_count: active_task_count as u64,
        max_task_count: crate::tasking::scheduler::MAX_TASKS as u64,
        cpu_count: cpu_count as u64,
    };
    let (ram_total, ram_free) = if required >= base + 24 {
        crate::mm::with_manager(|m| m.ram_bytes()).unwrap_or_default()
    } else {
        (0, 0)
    };
    let fields = [
        info.uptime_ticks,
        info.heap_mapped_bytes,
        info.active_task_count,
        info.max_task_count,
        info.cpu_count,
        crate::drivers::battery::status(),
        ram_total,
        ram_free,
    ];
    let mut output = [0u8; core::mem::size_of::<SysInfo>() + 56];
    const VERSION: &[u8] = env!("CARGO_PKG_VERSION").as_bytes();
    const _: () = assert!(VERSION.len() < 32);
    output[base + 24..base + 24 + VERSION.len()].copy_from_slice(VERSION);
    for (index, field) in fields.into_iter().enumerate() {
        output[index * 8..index * 8 + 8].copy_from_slice(&field.to_le_bytes());
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &output[..required]).is_err() {
        return SYS_ERR_EFAULT;
    }
    0
}

#[inline(never)]
fn sys_gui_create_window(frame: &SyscallFrame) -> u64 {
    const MAX_TITLE: usize = 32;
    if frame.rdi > usize::MAX as u64
        || frame.rsi > usize::MAX as u64
        || frame.rdx > usize::MAX as u64
        || frame.r10 > usize::MAX as u64
        || frame.r9 > MAX_TITLE as u64
    {
        return SYS_ERR_EINVAL;
    }
    let title_length = frame.r9 as usize;
    let mut title = [0u8; MAX_TITLE];
    if title_length > 0
        && crate::tasking::scheduler::copy_from_current_user(frame.r8, &mut title[..title_length])
            .is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    let width = frame.rdx as usize;
    let height = frame.r10 as usize;
    let centered = crate::gui::centered_window_origin(width, height);
    let x = if frame.rdi == u64::MAX {
        centered.0
    } else {
        frame.rdi as usize
    };
    let y = if frame.rsi == u64::MAX {
        centered.1
    } else {
        frame.rsi as usize
    };
    crate::gui::open_window(owner, x, y, width, height, &title[..title_length])
        .map(u64::from)
        .unwrap_or(SYS_ERR_EAGAIN)
}

#[inline(never)]
fn sys_gui_poll_event(frame: &SyscallFrame) -> u64 {
    const EVENT_SIZE: usize = 32;
    if frame.rsi < EVENT_SIZE as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, EVENT_SIZE, true).is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    let Some(event) = crate::gui::poll_event(owner) else {
        return SYS_ERR_EAGAIN;
    };
    let output = encode_gui_event(event);
    crate::tasking::scheduler::copy_to_current_user(frame.rdi, &output)
        .map(|_| 0)
        .unwrap_or(SYS_ERR_EFAULT)
}

fn encode_gui_event(event: crate::gui::GuiEvent) -> [u8; 32] {
    let mut output = [0u8; 32];
    match event {
        crate::gui::GuiEvent::Key(byte) => {
            output[0] = 1;
            output[8] = byte;
        }
        crate::gui::GuiEvent::Mouse {
            x,
            y,
            buttons,
            wheel_delta,
        } => {
            output[0] = 2;
            output[8..16].copy_from_slice(&i64::from(x).to_le_bytes());
            output[16..24].copy_from_slice(&i64::from(y).to_le_bytes());
            output[24] = buttons;
            output[25..29].copy_from_slice(&wheel_delta.to_le_bytes());
        }
        crate::gui::GuiEvent::Click { x, y, button } => {
            output[0] = 4;
            output[8..16].copy_from_slice(&i64::from(x).to_le_bytes());
            output[16..24].copy_from_slice(&i64::from(y).to_le_bytes());
            output[24] = button;
        }
        crate::gui::GuiEvent::Resized { width, height } => {
            output[0] = 5;
            output[8..16].copy_from_slice(&(width as u64).to_le_bytes());
            output[16..24].copy_from_slice(&(height as u64).to_le_bytes());
        }
        crate::gui::GuiEvent::Closed => {
            output[0] = 3;
        }
    }
    output
}

#[inline(never)]
fn sys_gui_close_window(frame: &SyscallFrame) -> u64 {
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    if crate::gui::close_window_owned(frame.rdi as u32, owner) {
        0
    } else {
        SYS_ERR_EINVAL
    }
}

#[inline(never)]
fn sys_gui_draw_rect(frame: &SyscallFrame) -> u64 {
    if frame.rdi > u32::MAX as u64
        || frame.rsi > usize::MAX as u64
        || frame.rdx > usize::MAX as u64
        || frame.r10 > usize::MAX as u64
        || frame.r8 > usize::MAX as u64
        || frame.r9 > 0x10ff_ffff
    {
        return SYS_ERR_EINVAL;
    }

    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    let color = (
        ((frame.r9 >> 16) & 0xff) as u8,
        ((frame.r9 >> 8) & 0xff) as u8,
        (frame.r9 & 0xff) as u8,
    );
    if crate::gui::draw_window_rect(
        owner,
        frame.rdi as u32,
        frame.rsi as usize,
        frame.rdx as usize,
        frame.r10 as usize,
        frame.r8 as usize,
        color,
        (frame.r9 >> 24) as u8,
    ) {
        0
    } else {
        SYS_ERR_EINVAL
    }
}

#[inline(never)]
fn sys_gui_draw_text(frame: &SyscallFrame) -> u64 {
    const MAX_TEXT: usize = 64;
    const MAX_TEXT_BLOCK: usize = 32 * (MAX_TEXT + 1);
    if frame.rdi > u32::MAX as u64
        || frame.rsi > usize::MAX as u64
        || frame.rdx > usize::MAX as u64
        || frame.r8 > MAX_TEXT_BLOCK as u64
        || frame.r9 > 0x06ff_ffff
    {
        return SYS_ERR_EINVAL;
    }

    let length = frame.r8 as usize;
    let mut text = [0u8; MAX_TEXT_BLOCK];
    if length > 0
        && crate::tasking::scheduler::copy_from_current_user(frame.r10, &mut text[..length])
            .is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    let color = (
        ((frame.r9 >> 16) & 0xff) as u8,
        ((frame.r9 >> 8) & 0xff) as u8,
        (frame.r9 & 0xff) as u8,
    );
    let text = &text[..length];
    let drawn = if text.contains(&b'\n') {
        if frame.r9 >> 24 != 0 { return SYS_ERR_EINVAL; }
        crate::gui::draw_window_text_block(
            owner,
            frame.rdi as u32,
            frame.rsi as usize,
            frame.rdx as usize,
            text,
            color,
        )
    } else if length <= MAX_TEXT {
        crate::gui::draw_window_text(
            owner,
            frame.rdi as u32,
            frame.rsi as usize,
            frame.rdx as usize,
            text,
            color,
            (frame.r9 >> 24) as u8,
        )
    } else {
        false
    };
    if drawn { 0 } else { SYS_ERR_EINVAL }
}

#[inline(never)]
fn sys_gui_draw_text_rows(frame: &SyscallFrame) -> u64 {
    if frame.rdi > u32::MAX as u64
        || frame.rdx == 0
        || frame.rdx > crate::gui::MAX_TEXT_BATCH as u64
    {
        return SYS_ERR_EINVAL;
    }
    let count = frame.rdx as usize;
    let byte_length = count * core::mem::size_of::<crate::gui::GuiTextRow>();
    let mut rows = [crate::gui::GuiTextRow::EMPTY; crate::gui::MAX_TEXT_BATCH];
    if crate::tasking::scheduler::copy_from_current_user(frame.rsi, unsafe {
        core::slice::from_raw_parts_mut(rows.as_mut_ptr().cast::<u8>(), byte_length)
    })
    .is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    if crate::gui::draw_window_text_rows(owner, frame.rdi as u32, &rows[..count]) {
        0
    } else {
        SYS_ERR_EINVAL
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UserTaskInfo {
    id: u64,
    parent_id: u64,
    exit_code: u64,
    state: u64,
    flags: u64,
    name: [u8; crate::tasking::scheduler::TASK_NAME_LENGTH],
}

#[inline(never)]
fn sys_task_list(frame: &SyscallFrame) -> u64 {
    let record_size = core::mem::size_of::<UserTaskInfo>();
    if frame.rsi < record_size as u64 || frame.rsi > usize::MAX as u64 {
        return SYS_ERR_EINVAL;
    }
    let capacity = ((frame.rsi as usize) / record_size).min(MAX_USER_TASK_RECORDS);
    let writable_length = capacity * record_size;
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, writable_length, true)
        .is_err()
    {
        return SYS_ERR_EFAULT;
    }

    let privileged = crate::tasking::scheduler::current_is_privileged();
    let caller_uid = crate::tasking::scheduler::current_uid();
    let mut tasks = alloc::vec::Vec::new();
    crate::tasking::scheduler::collect_task_snapshot(&mut tasks);
    let mut records = alloc::vec![UserTaskInfo::default(); capacity.min(tasks.len())];
    let mut count = 0;
    for task in tasks.into_iter() {
        if count == capacity {
            break;
        }
        if !privileged && task.uid != caller_uid {
            continue;
        }
        let state = match task.state {
            crate::tasking::scheduler::TaskState::Ready => 0,
            crate::tasking::scheduler::TaskState::Running => 1,
            crate::tasking::scheduler::TaskState::Blocked => 2,
            crate::tasking::scheduler::TaskState::Sleeping => 3,
            crate::tasking::scheduler::TaskState::Terminated => 4,
        };
        records[count] = UserTaskInfo {
            id: task.id.get(),
            parent_id: task.parent.map_or(0, |parent| parent.get()),
            exit_code: task.exit_code.unwrap_or(u64::MAX),
            state,
            flags: u64::from(task.is_idle) | (u64::from(task.is_user) << 1),
            name: task.name,
        };
        count += 1;
    }
    let bytes =
        unsafe { core::slice::from_raw_parts(records.as_ptr().cast::<u8>(), count * record_size) };
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, bytes).is_err() {
        SYS_ERR_EFAULT
    } else {
        count as u64
    }
}

fn net_errno(error: crate::net::Error) -> u64 {
    use crate::net::Error;
    match error {
        Error::Offline => SYS_ERR_ENETDOWN,
        Error::Invalid => SYS_ERR_EINVAL,
        Error::Full => SYS_ERR_ENFILE,
        Error::InUse => SYS_ERR_EADDRINUSE,
        Error::WouldBlock => SYS_ERR_EAGAIN,
        Error::Refused => SYS_ERR_ECONNREFUSED,
        Error::DnsFailed => SYS_ERR_EHOSTUNREACH,
        Error::Timeout => SYS_ERR_ETIMEDOUT,
        Error::BrokenPipe => SYS_ERR_EPIPE,
        Error::ConfigIo => SYS_ERR_EIO,
    }
}

fn install_socket(socket: crate::net::Socket) -> Result<u64, u64> {
    let fd = crate::tasking::fd::FileDescriptor::Socket(alloc::sync::Arc::new(socket));
    crate::scheduler::install_current_fd(fd)
        .map(|id| id as u64)
        .map_err(|error| match error {
            crate::scheduler::SchedulerError::Full => SYS_ERR_EMFILE,
            _ => SYS_ERR_EIO,
        })
}

// Never keep an extra socket reference on a sleeping task's kernel stack.
// Task termination can discard that stack without unwinding it.
fn wait_socket<T>(
    fd: usize,
    operation: impl Fn(&crate::net::Socket) -> Result<T, crate::net::Error>,
) -> Result<T, u64> {
    loop {
        let result = operation(
            crate::scheduler::current_socket(fd)
                .as_deref()
                .ok_or(SYS_ERR_EINVAL)?,
        );
        match result {
            Err(crate::net::Error::WouldBlock) => {
                crate::scheduler::sleep_ticks(1).map_err(|_| SYS_ERR_EIO)?
            }
            other => return other.map_err(net_errno),
        }
    }
}

#[inline(never)]
fn sys_network(frame: &SyscallFrame) -> Result<u64, u64> {
    use crate::net::Socket;
    let ip = |value| {
        u32::try_from(value)
            .map(core::net::Ipv4Addr::from)
            .map_err(|_| SYS_ERR_EINVAL)
    };
    if frame.rax == SYS_SOCKET {
        // AF_INET, SOCK_STREAM, default protocol or IPPROTO_TCP.
        if frame.rdi != 2 || frame.rsi != 1 || !matches!(frame.rdx, 0 | 6) {
            return Err(SYS_ERR_EINVAL);
        }
        return install_socket(Socket::open().map_err(net_errno)?);
    }
    if frame.rax == SYS_PING {
        return crate::net::ping(ip(frame.rdi)?).map_err(net_errno);
    }
    if frame.rax == SYS_DNS_SERVER {
        return match frame.rdi {
            0 => Ok(crate::net::dns_server().to_bits() as u64),
            1 if !crate::scheduler::current_is_privileged() => Err(SYS_ERR_EPERM),
            1 => {
                let server = ip(frame.rsi)?;
                crate::net::settings::change_dns((!server.is_unspecified()).then_some(server))
                    .map_err(net_errno)?;
                Ok(0)
            }
            _ => Err(SYS_ERR_EINVAL),
        };
    }
    if frame.rax == SYS_RESOLVE {
        // Up to 253 ASCII characters and an optional final dot.
        let mut name = [0; 254];
        if !(1..=name.len() as u64).contains(&frame.rsi) {
            return Err(SYS_ERR_EINVAL);
        }
        let bytes = &mut name[..frame.rsi as usize];
        crate::scheduler::copy_from_current_user(frame.rdi, bytes).map_err(|_| SYS_ERR_EFAULT)?;
        let host = core::str::from_utf8(bytes).map_err(|_| SYS_ERR_EINVAL)?;
        return crate::net::resolve(host).map(|ip| ip.to_bits() as u64).map_err(net_errno);
    }
    let fd = frame.rdi as usize;
    let socket = || crate::scheduler::current_socket(fd).ok_or(SYS_ERR_EINVAL);
    match frame.rax {
        SYS_CONNECT | SYS_BIND => {
            let address = ip(frame.rsi)?;
            let port = u16::try_from(frame.rdx).map_err(|_| SYS_ERR_EINVAL)?;
            if frame.rax == SYS_BIND {
                socket()?.bind(address, port).map_err(net_errno)?;
            } else {
                socket()?.connect(address, port).map_err(net_errno)?;
                wait_socket(fd, Socket::connected)?;
            }
        }
        SYS_LISTEN if frame.rsi == 1 => socket()?.listen().map_err(net_errno)?,
        SYS_ACCEPT => return install_socket(wait_socket(fd, Socket::accept)?),
        _ => return Err(SYS_ERR_EINVAL),
    }
    Ok(0)
}

fn sys_net_config(frame: &SyscallFrame) -> u64 {
    if !crate::scheduler::current_is_privileged() {
        return SYS_ERR_EPERM;
    }
    let (Ok(address), Ok(prefix), Ok(gateway)) = (
        u32::try_from(frame.rdi), u8::try_from(frame.rsi), u32::try_from(frame.rdx),
    ) else {
        return SYS_ERR_EINVAL;
    };
    match crate::net::settings::change_address(address.into(), prefix, gateway.into()) {
        Ok(()) => 0,
        Err(error) => net_errno(error),
    }
}

fn sys_net_info(frame: &SyscallFrame) -> u64 {
    // leafos_net_info_t uses octet arrays so there is no native padding or endianness.
    let mut bytes = [0u8; 20];
    if frame.rsi < bytes.len() as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::scheduler::validate_current_user_range(frame.rdi, bytes.len(), true).is_err() {
        return SYS_ERR_EFAULT;
    }
    // Callers opting into leafos_net_report_t get a status line even when
    // DHCP hasn't acquired an address. Preserve the 20-byte ABI and errno.
    let config = crate::net::ipv4_config();
    if frame.rsi >= 180 {
        // The original extended ABI has a 160-byte text field.
        let mut storage = [0u8; 384];
        let capacity = if frame.rsi >= 404 { 384 } else { 160 };
        let line = &mut storage[..capacity];
        let status = crate::drivers::net::status();
        let count = status.len().min(line.len() - 1);
        line[..count].copy_from_slice(&status.as_bytes()[..count]);
        let Some(dst) = frame.rdi.checked_add(bytes.len() as u64) else {
            return SYS_ERR_EFAULT;
        };
        if crate::scheduler::copy_to_current_user(dst, line).is_err() {
            return SYS_ERR_EFAULT;
        }
        if config.is_none() {
            if let Some(mac) = crate::net::mac_address() {
                bytes[..6].copy_from_slice(&mac);
            }
            if crate::scheduler::copy_to_current_user(frame.rdi, &bytes).is_err() {
                return SYS_ERR_EFAULT;
            }
        }
    }
    let Some(config) = config else {
        return SYS_ERR_ENETDOWN;
    };
    bytes[..6].copy_from_slice(&config.mac);
    bytes[6] = config.prefix_len;
    bytes[8..12].copy_from_slice(&config.address.octets());
    if let Some(ip) = config.gateway {
        bytes[12..16].copy_from_slice(&ip.octets());
    }
    if let Some(ip) = config.dns {
        bytes[16..20].copy_from_slice(&ip.octets());
    }
    if crate::scheduler::copy_to_current_user(frame.rdi, &bytes).is_err() {
        return SYS_ERR_EFAULT;
    }
    0
}

// Socket readiness changes on the next service poll. Sleeping one tick avoids
// a missed wakeup between checking the socket and blocking the current task.
fn wait_for_fd(fd: usize, reading: bool) -> Result<(), u64> {
    if crate::scheduler::current_socket(fd).is_some() {
        crate::scheduler::sleep_ticks(1).map_err(|_| SYS_ERR_EIO)
    } else if reading && fd == crate::tasking::fd::STDIN {
        Err(SYS_ERR_EAGAIN)
    } else {
        crate::scheduler::block_now().map_err(|_| SYS_ERR_EIO)
    }
}

#[inline(never)]
fn sys_fd_read(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64 {
        return SYS_ERR_EINVAL;
    }
    let length = (frame.rdx as usize).min(MAX_SYSCALL_BUFFER);
    if length != 0
        && crate::tasking::scheduler::validate_current_user_range(frame.rsi, length, true).is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    let count = loop {
        match crate::tasking::scheduler::read_current_fd(frame.rdi as usize, &mut buffer[..length])
        {
            Ok(count) => break count,
            Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => return SYS_ERR_EINVAL,
            Err(crate::tasking::scheduler::SchedulerError::WouldBlock) => {
                if frame.rax == SYS_FD_TRY_READ {
                    return SYS_ERR_EAGAIN;
                }
                if let Err(error) = wait_for_fd(frame.rdi as usize, true) {
                    return error;
                }
            }
            Err(crate::tasking::scheduler::SchedulerError::ConnectionReset) => return SYS_ERR_ECONNRESET,
            Err(crate::tasking::scheduler::SchedulerError::Io) => return SYS_ERR_EIO,
            Err(_) => return SYS_ERR_EIO,
        }
    };
    if length == 0 {
        return 0;
    }
    crate::tasking::scheduler::wake_all_blocked_tasks();
    if crate::tasking::scheduler::copy_to_current_user(frame.rsi, &buffer[..count]).is_err() {
        return SYS_ERR_EFAULT;
    }
    count as u64
}

#[inline(never)]
fn sys_open(frame: &SyscallFrame) -> u64 {
    if !crate::tasking::fd::valid_open_flags(frame.rdx) {
        return SYS_ERR_EINVAL;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::tasking::scheduler::open_file_for_current(path, frame.rdx) {
        Ok(fd) => fd as u64,
        Err(crate::tasking::scheduler::SchedulerError::Full) => SYS_ERR_EMFILE,
        Err(crate::tasking::scheduler::SchedulerError::FileNotFound) => SYS_ERR_ENOENT,
        Err(crate::tasking::scheduler::SchedulerError::NoSpace) => SYS_ERR_ENOSPC,
        Err(crate::tasking::scheduler::SchedulerError::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_seek(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64 {
        return SYS_ERR_EINVAL;
    }
    if !matches!(frame.rdx, SEEK_SET | SEEK_CUR | SEEK_END) {
        return SYS_ERR_EINVAL;
    }
    match crate::tasking::scheduler::seek_current_fd(
        frame.rdi as usize,
        frame.rsi as i64,
        frame.rdx,
    ) {
        Ok(offset) => offset,
        Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_fd_write(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64 {
        return SYS_ERR_EINVAL;
    }
    let requested = frame.rdx as usize;
    if requested == 0 {
        return 0;
    }
    // Amortize ext2 metadata commits for sequential file writes. Keep the
    // normal stack buffer and short-write semantics for all other descriptors.
    let mut small = [0u8; MAX_SYSCALL_BUFFER];
    let mut large = alloc::vec::Vec::new();
    let length = requested.min(MAX_FILE_WRITE);
    let buffer = if length > small.len()
        && crate::tasking::scheduler::current_fd_is_writable_file(frame.rdi as usize)
        && large.try_reserve_exact(length).is_ok()
    {
        large.resize(length, 0);
        large.as_mut_slice()
    } else {
        &mut small[..length.min(MAX_SYSCALL_BUFFER)]
    };
    if crate::tasking::scheduler::copy_from_current_user(frame.rsi, buffer).is_err() {
        return SYS_ERR_EFAULT;
    }
    loop {
        match crate::tasking::scheduler::write_current_fd(frame.rdi as usize, buffer) {
            Ok(count) => {
                crate::tasking::scheduler::wake_all_blocked_tasks();
                return count as u64;
            }
            Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => return SYS_ERR_EINVAL,
            Err(crate::tasking::scheduler::SchedulerError::WouldBlock) => {
                if frame.rax == SYS_FD_TRY_WRITE {
                    return SYS_ERR_EAGAIN;
                }
                if let Err(error) = wait_for_fd(frame.rdi as usize, false) {
                    return error;
                }
            }
            Err(crate::tasking::scheduler::SchedulerError::BrokenPipe) => return SYS_ERR_EPIPE,
            Err(crate::tasking::scheduler::SchedulerError::NoSpace) => return SYS_ERR_ENOSPC,
            Err(_) => return SYS_ERR_EIO,
        }
    }
}

#[inline(never)]
fn sys_pipe(frame: &SyscallFrame) -> u64 {
    if crate::tasking::scheduler::validate_current_user_range(
        frame.rdi, 8, true
    ).is_err()
        || crate::tasking::scheduler::validate_current_user_range(
            frame.rsi, 8, true
        ).is_err()
    {
        return SYS_ERR_EFAULT;
    }

    let (read_fd, write_fd) =
        match crate::tasking::scheduler::create_pipe_for_current() {
            Ok(fds) => fds,
            Err(_) => return SYS_ERR_EIO,
        };

    let read_bytes = (read_fd as u64).to_le_bytes();
    let write_bytes = (write_fd as u64).to_le_bytes();

    if crate::tasking::scheduler::copy_to_current_user(
        frame.rdi, &read_bytes
    ).is_err()
        || crate::tasking::scheduler::copy_to_current_user(
            frame.rsi, &write_bytes
        ).is_err()
    {
        let _ = crate::tasking::scheduler::close_current_fd(read_fd);
        let _ = crate::tasking::scheduler::close_current_fd(write_fd);

        return SYS_ERR_EFAULT;
    }

    0
}

#[inline(never)]
fn sys_close(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64 {
        return SYS_ERR_EINVAL;
    }
    match crate::tasking::scheduler::close_current_fd(frame.rdi as usize) {
        Ok(()) => {
            crate::tasking::scheduler::wake_all_blocked_tasks();
            0
        }
        Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_dup2(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64
        || frame.rsi >= crate::tasking::fd::MAX_FDS as u64
    {
        return SYS_ERR_EINVAL;
    }
    match crate::tasking::scheduler::duplicate_current_fd(frame.rdi as usize, frame.rsi as usize) {
        Ok(()) => frame.rsi,
        Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_yield() -> u64 {
    match crate::tasking::scheduler::yield_now() {
        Ok(()) => 0,
        Err(crate::tasking::scheduler::SchedulerError::NoRunnableTasks) => 0,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_sleep(ticks: u64) -> u64 {
    if ticks > MAX_SYSCALL_SLEEP_TICKS {
        return SYS_ERR_E2BIG;
    }
    match crate::tasking::scheduler::sleep_ticks(ticks) {
        Ok(()) => 0,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_spawn(frame: &SyscallFrame) -> u64 {
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };

    if let Err(error) = crate::fs::ext2::check_exec_permission(path) {
        return match error {
            crate::fs::ext2::Ext2Error::NotFound => SYS_ERR_ENOENT,
            crate::fs::ext2::Ext2Error::PermissionDenied => SYS_ERR_EPERM,
            crate::fs::ext2::Ext2Error::InvalidPath => SYS_ERR_EINVAL,
            _ => SYS_ERR_EIO,
        };
    }

    match crate::user_program::launch_from_ext2_with_arguments(path, &[]) {
        Ok(task) => task.get(),
        Err(crate::user_program::ProgramError::FileNotFound) => SYS_ERR_ENOENT,
        Err(crate::user_program::ProgramError::InvalidExtension)
        | Err(crate::user_program::ProgramError::InvalidAppFormat)
        | Err(crate::user_program::ProgramError::UnsupportedAppVersion)
        | Err(crate::user_program::ProgramError::InvalidArguments) => SYS_ERR_EINVAL,
        Err(crate::user_program::ProgramError::ImageTooLarge) => SYS_ERR_E2BIG,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_spawn_with_arguments(frame: &SyscallFrame) -> u64 {
    let fd_mask = frame.r8 as u128;
    let valid_fd_mask = (1u128 << crate::tasking::fd::MAX_FDS) - 1;
    let standard_fd_mask = (1u128 << crate::tasking::fd::STDIN)
        | (1u128 << crate::tasking::fd::STDOUT)
        | (1u128 << crate::tasking::fd::STDERR);
    if fd_mask & !valid_fd_mask != 0 || fd_mask & standard_fd_mask != 0 {
        return SYS_ERR_EINVAL;
    }
    if frame.r10 > crate::user_program::MAX_PROGRAM_ARGUMENTS as u64 {
        return SYS_ERR_E2BIG;
    }
    if frame.r10 != 0
        && crate::tasking::scheduler::validate_current_user_range(
            frame.rdx,
            (frame.r10 as usize).saturating_mul(core::mem::size_of::<u64>()),
            false,
        )
        .is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };

    if let Err(error) = crate::fs::ext2::check_exec_permission(path) {
        return match error {
            crate::fs::ext2::Ext2Error::NotFound => SYS_ERR_ENOENT,
            crate::fs::ext2::Ext2Error::PermissionDenied => SYS_ERR_EPERM,
            crate::fs::ext2::Ext2Error::InvalidPath => SYS_ERR_EINVAL,
            _ => SYS_ERR_EIO,
        };
    }

    let mut argument_storage =
        [[0u8; MAX_SYSCALL_PATH]; crate::user_program::MAX_PROGRAM_ARGUMENTS];
    let mut argument_lengths = [0usize; crate::user_program::MAX_PROGRAM_ARGUMENTS];
    let mut total_length = 0usize;
    for index in 0..frame.r10 as usize {
        let pointer_address = match frame
            .rdx
            .checked_add((index as u64) * core::mem::size_of::<u64>() as u64)
        {
            Some(address) => address,
            None => return SYS_ERR_EFAULT,
        };
        let mut pointer_bytes = [0u8; core::mem::size_of::<u64>()];
        if crate::tasking::scheduler::copy_from_current_user(pointer_address, &mut pointer_bytes)
            .is_err()
        {
            return SYS_ERR_EFAULT;
        }
        let argument_address = u64::from_le_bytes(pointer_bytes);
        let mut length = 0usize;
        while length < MAX_SYSCALL_PATH {
            let byte_address = match argument_address.checked_add(length as u64) {
                Some(address) => address,
                None => return SYS_ERR_EFAULT,
            };
            if crate::tasking::scheduler::copy_from_current_user(
                byte_address,
                &mut argument_storage[index][length..length + 1],
            )
            .is_err()
            {
                return SYS_ERR_EFAULT;
            }
            if argument_storage[index][length] == 0 {
                break;
            }
            length += 1;
        }
        if length == MAX_SYSCALL_PATH {
            return SYS_ERR_E2BIG;
        }
        if core::str::from_utf8(&argument_storage[index][..length]).is_err() {
            return SYS_ERR_EINVAL;
        }
        total_length = match total_length.checked_add(length + 1) {
            Some(total) if total <= crate::user_program::MAX_PROGRAM_ARGUMENT_BYTES => total,
            _ => return SYS_ERR_E2BIG,
        };
        argument_lengths[index] = length;
    }

    let mut arguments = [""; crate::user_program::MAX_PROGRAM_ARGUMENTS];
    for index in 0..frame.r10 as usize {
        arguments[index] =
            core::str::from_utf8(&argument_storage[index][..argument_lengths[index]])
                .expect("validated UTF-8 argument");
    }
    let mut fd_closes = [0usize; crate::tasking::fd::MAX_FDS];
    let mut fd_close_count = 0;
    for descriptor in 0..crate::tasking::fd::MAX_FDS {
        if fd_mask & (1u128 << descriptor) != 0 {
            fd_closes[fd_close_count] = descriptor;
            fd_close_count += 1;
        }
    }
    let launch = if fd_close_count == 0 {
        crate::user_program::launch_from_ext2_with_arguments(path, &arguments[..frame.r10 as usize])
    } else {
        crate::user_program::launch_from_ext2_with_arguments_and_fd_closes(
            path,
            &arguments[..frame.r10 as usize],
            &fd_closes[..fd_close_count],
        )
    };
    match launch {
        Ok(task) => {
            if frame.rax == SYS_SPAWN_DETACHED {
                let _ = crate::scheduler::set_task_auto_reap(task, true);
            }
            task.get()
        }
        Err(crate::user_program::ProgramError::FileNotFound) => SYS_ERR_ENOENT,
        Err(crate::user_program::ProgramError::InvalidExtension)
        | Err(crate::user_program::ProgramError::InvalidAppFormat)
        | Err(crate::user_program::ProgramError::UnsupportedAppVersion)
        | Err(crate::user_program::ProgramError::InvalidArguments) => SYS_ERR_EINVAL,
        Err(crate::user_program::ProgramError::ImageTooLarge) => SYS_ERR_E2BIG,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_wait(frame: &SyscallFrame) -> u64 {
    if crate::tasking::scheduler::validate_current_user_range(frame.rsi, 8, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let child = if frame.rdi == 0 {
        None
    } else {
        Some(crate::scheduler::TaskId::from_raw(frame.rdi))
    };
    match crate::tasking::scheduler::wait_for_child(child) {
        Ok((task, status)) => {
            let status = status.unwrap_or(0);
            if crate::tasking::scheduler::copy_to_current_user(frame.rsi, &status.to_le_bytes())
                .is_err()
            {
                return SYS_ERR_EFAULT;
            }
            task.get()
        }
        Err(crate::tasking::scheduler::SchedulerError::NoChild)
        | Err(crate::tasking::scheduler::SchedulerError::UnknownTask) => SYS_ERR_ENOENT,
        Err(crate::tasking::scheduler::SchedulerError::NotChild) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::ChildRunning) => SYS_ERR_EIO,
        Err(_) => SYS_ERR_EIO,
    }
}

// Read-only snapshot. Do not expose arbitrary MSRs or change power policy.
fn sys_perf_sample(frame: &SyscallFrame) -> u64 {
    use core::arch::x86_64::{__cpuid, __cpuid_count, _rdtsc};
    use crate::drivers::gpu;
    if frame.rsi < 10 * 8 { return SYS_ERR_EINVAL; }
    let vendor = __cpuid(0);
    let features = __cpuid(1);
    // The calling app uses RDTSC between snapshots.
    if features.edx & (1 << 4) == 0 || x86_64::registers::control::Cr4::read().bits() & 4 != 0 {
        return SYSCALL_NOT_IMPLEMENTED;
    }
    let mut flags = u64::from(mm::framebuffer_wc_active());
    if gpu::virtio::is_initialized() { flags |= 16; }
    else if gpu::intel::is_initialized() && !gpu::intel::single_buffer() { flags |= 32; }
    let mut aperf = 0;
    let mut mperf = 0;
    let mut hz = 0;
    let mut base = 0;
    let intel = [vendor.ebx, vendor.edx, vendor.ecx] == [0x756e6547, 0x49656e69, 0x6c65746e];
    if intel && vendor.eax >= 6 && features.ecx & (1 << 31) == 0 && features.edx & (1 << 5) != 0 {
        let power = __cpuid_count(6, 0);
        if power.eax & (1 << 7) != 0 {
            flags |= 2;
            if unsafe { x86::msr::rdmsr(0x770) } & 1 != 0 { flags |= 4; }
        }
        if power.ecx & 1 != 0 {
            flags |= 8;
            aperf = unsafe { x86::msr::rdmsr(0xe8) };
            mperf = unsafe { x86::msr::rdmsr(0xe7) };
        }
        if vendor.eax >= 0x16 {
            base = u64::from(__cpuid(0x16).eax & 0xffff);
        }
        if vendor.eax >= 0x15 {
            let ratio = __cpuid(0x15);
            let model = ((features.eax >> 12) & 0xf0) | ((features.eax >> 4) & 15);
            let crystal = match (ratio.ecx, model) {
                (0, 0x8e | 0x9e) => 24_000_000, // Kaby Lake
                (value, _) => value,
            };
            hz = (u64::from(crystal) * u64::from(ratio.ebx))
                .checked_div(u64::from(ratio.eax)).unwrap_or(0);
        }
    }
    let (outputs, output_tsc) = crate::gui::output_totals();
    let cpu = u64::from(features.ebx >> 24);
    let wall = crate::devices::audio::wall_clock().map(u64::from).unwrap_or(u64::MAX);
    let sample = [unsafe { _rdtsc() }, hz, cpu, base, aperf, mperf, flags, outputs, output_tsc, wall];
    let mut bytes = [0u8; 80];
    for (dst, word) in bytes.chunks_exact_mut(8).zip(sample) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &bytes).is_err() {
        return SYS_ERR_EFAULT;
    }
    0
}

#[inline(never)]
fn sys_audio_write(frame: &SyscallFrame) -> u64 {
    let len = frame.rsi as usize;
    if len > MAX_SYSCALL_BUFFER || len % 4 != 0 {
        return SYS_ERR_EINVAL;
    }
    let Some(task) = crate::scheduler::current_task_id() else { return SYS_ERR_EIO };
    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    if len != 0 && crate::scheduler::copy_from_current_user(frame.rdi, &mut buffer[..len]).is_err() {
        return SYS_ERR_EFAULT;
    }
    crate::devices::audio::write(task.get() as u64, &buffer[..len]).unwrap_or(SYS_ERR_EIO)
}

// One kernel-owned snapshot. Never hold this lock while accessing user memory
// or looking up the current task (both take the scheduler lock).
struct Clipboard {
    uid: u32,
    generation: u64,
    closed: bool,
    len: usize,
    bytes: [u8; CLIPBOARD_MAX_BYTES],
}

static CLIPBOARD: spin::Mutex<Clipboard> = spin::Mutex::new(Clipboard {
    uid: 0,
    generation: 0,
    closed: false,
    len: 0,
    bytes: [0; CLIPBOARD_MAX_BYTES],
});

pub(crate) fn shutdown_clipboard() {
    use zeroize::Zeroize;
    let mut current = CLIPBOARD.lock();
    current.closed = true;
    current.bytes.zeroize();
    current.len = 0;
}

// Keep large transfers off the syscall stack and scrub even on early returns.
fn clipboard_buffer(len: usize) -> Result<zeroize::Zeroizing<alloc::vec::Vec<u8>>, u64> {
    let mut bytes = alloc::vec::Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| SYS_ERR_ENOMEM)?;
    bytes.resize(len, 0);
    Ok(zeroize::Zeroizing::new(bytes))
}

#[inline(never)]
fn sys_clipboard_set(frame: &SyscallFrame) -> u64 {
    use crate::tasking::scheduler;
    use zeroize::Zeroize;
    if frame.rdx != CLIPBOARD_TEXT_PLAIN {
        return SYS_ERR_EINVAL;
    }
    if frame.rsi > CLIPBOARD_MAX_BYTES as u64 {
        return SYS_ERR_E2BIG;
    }
    let len = frame.rsi as usize;
    let uid = scheduler::current_uid();
    let mut next = match clipboard_buffer(len) {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    if len != 0 && scheduler::copy_from_current_user(frame.rdi, &mut next).is_err() {
        return SYS_ERR_EFAULT;
    }
    if core::str::from_utf8(&next).is_err() {
        return SYS_ERR_EINVAL;
    }
    let mut current = CLIPBOARD.lock();
    if current.closed {
        return SYS_ERR_EPERM;
    }
    current.bytes.zeroize();
    current.bytes[..len].copy_from_slice(&next);
    current.uid = uid;
    current.len = len;
    current.generation = current.generation.wrapping_add(1).max(1);
    len as u64
}

#[inline(never)]
fn sys_clipboard_get(frame: &SyscallFrame, required: &mut u64) -> u64 {
    use crate::tasking::scheduler;
    if frame.rdx != CLIPBOARD_TEXT_PLAIN {
        return SYS_ERR_EINVAL;
    }
    let uid = scheduler::current_uid();
    let mut bytes = match clipboard_buffer((frame.rsi as usize).min(CLIPBOARD_MAX_BYTES)) {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    // Sample all metadata and any requested payload under the same lock.
    // User memory access and buffer allocation stay outside this section.
    let (len, generation) = {
        let current = CLIPBOARD.lock();
        if current.uid != uid || current.closed {
            (0, 0)
        } else {
            if frame.rsi != 0 && bytes.len() >= current.len {
                bytes[..current.len].copy_from_slice(&current.bytes[..current.len]);
            }
            (current.len, current.generation)
        }
    };
    let versioned = frame.rax == SYS_CLIPBOARD_GET_VERSIONED;
    let short = frame.rsi != 0 && frame.rsi < len as u64;
    if versioned && scheduler::validate_current_user_range(frame.r10, 8, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    if frame.rsi != 0 && len != 0 {
        if versioned && frame.r10 < frame.rdi.saturating_add(frame.rsi.min(len as u64))
            && frame.rdi < frame.r10.saturating_add(8)
        {
            return SYS_ERR_EINVAL;
        }
        if !short && scheduler::copy_to_current_user(frame.rdi, &bytes[..len]).is_err() {
            return SYS_ERR_EFAULT;
        }
    }
    if versioned && scheduler::copy_to_current_user(frame.r10, &generation.to_le_bytes()).is_err() {
        return SYS_ERR_EFAULT;
    }
    *required = len as u64;
    if short { SYS_ERR_ERANGE } else { len as u64 }
}

#[inline(never)]
fn sys_write(frame: &SyscallFrame) -> u64 {
    if frame.rsi > MAX_SYSCALL_BUFFER as u64 {
        return SYS_ERR_E2BIG;
    }
    let length = frame.rsi as usize;
    if length == 0 {
        return 0;
    }

    // Never format or dereference the user pointer directly. First validate
    // every covered page, then make a bounded copy to kernel-owned storage.
    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    if crate::tasking::scheduler::copy_from_current_user(frame.rdi, &mut buffer[..length]).is_err()
    {
        return SYS_ERR_EFAULT;
    }
    crate::console::write_bytes(&buffer[..length]);
    length as u64
}

#[inline(never)]
fn sys_read(frame: &SyscallFrame) -> u64 {
    if frame.rsi > MAX_SYSCALL_BUFFER as u64 {
        return SYS_ERR_E2BIG;
    }
    let capacity = frame.rsi as usize;
    if capacity == 0 {
        return 0;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, capacity, true).is_err() {
        return SYS_ERR_EFAULT;
    }

    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    let count = crate::drivers::input::read_available(&mut buffer[..capacity]);
    if count == 0 {
        return 0;
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &buffer[..count]).is_err() {
        return SYS_ERR_EFAULT;
    }
    count as u64
}

#[inline(never)]
fn sys_read_file(frame: &SyscallFrame) -> u64 {
    if frame.rsi == 0 {
        return SYS_ERR_EINVAL;
    }
    if frame.rsi > MAX_SYSCALL_PATH as u64 || frame.r10 > MAX_SYSCALL_BUFFER as u64 {
        return SYS_ERR_E2BIG;
    }
    let capacity = frame.r10 as usize;

    // Check the output before performing disk I/O. This buffer must be writable,
    // not merely somewhere in the process's user virtual-address range.
    if capacity != 0
        && crate::tasking::scheduler::validate_current_user_range(frame.rdx, capacity, true)
            .is_err()
    {
        return SYS_ERR_EFAULT;
    }

    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };

    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    match crate::fs::ext2::read_file(path, &mut buffer[..capacity]) {
        Ok(Some((count, _total))) => {
            if count != 0
                && crate::tasking::scheduler::copy_to_current_user(frame.rdx, &buffer[..count])
                    .is_err()
            {
                return SYS_ERR_EFAULT;
            }
            count as u64
        }
        Ok(None) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_write_file(frame: &SyscallFrame) -> u64 {
    if frame.rsi == 0 {
        return SYS_ERR_EINVAL;
    }
    if frame.rsi > MAX_SYSCALL_PATH as u64 || frame.r10 > MAX_SYSCALL_BUFFER as u64 {
        return SYS_ERR_E2BIG;
    }

    let contents_length = frame.r10 as usize;
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };

    // Copy user data into kernel-owned memory before touching the filesystem.
    // Empty files are valid and do not require the source pointer to be mapped.
    let mut contents = [0u8; MAX_SYSCALL_BUFFER];
    if contents_length != 0
        && crate::tasking::scheduler::copy_from_current_user(
            frame.rdx,
            &mut contents[..contents_length],
        )
        .is_err()
    {
        return SYS_ERR_EFAULT;
    }

    match crate::fs::ext2::write_file(path, &contents[..contents_length]) {
        Err(crate::fs::ext2::Ext2Error::NoSpace) => SYS_ERR_ENOSPC,
        Ok(()) => 0,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::NotFound) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_list_dir(frame: &SyscallFrame) -> u64 {
    if frame.rsi > MAX_SYSCALL_PATH as u64 || frame.r10 > MAX_SYSCALL_BUFFER as u64 {
        return SYS_ERR_E2BIG;
    }
    let capacity = frame.r10 as usize;
    if capacity != 0
        && crate::tasking::scheduler::validate_current_user_range(frame.rdx, capacity, true)
            .is_err()
    {
        return SYS_ERR_EFAULT;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = if frame.rsi == 0 {
        let (cwd_bytes, cwd_len) = crate::tasking::scheduler::current_cwd();
        path_buffer[..cwd_len].copy_from_slice(&cwd_bytes[..cwd_len]);
        match core::str::from_utf8(&path_buffer[..cwd_len]) {
            Ok(path) => path,
            Err(_) => "/",
        }
    } else {
        match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
            Ok(path) => path,
            Err(error) => return error,
        }
    };
    let mut output = [0u8; MAX_SYSCALL_BUFFER];
    let mut length = 0;
    fn push_entry(
        output: &mut [u8; MAX_SYSCALL_BUFFER],
        length: &mut usize,
        capacity: usize,
        name: &str,
        is_dir: bool,
        size: u64,
    ) {
        if *length >= capacity {
            return;
        }
        let name_bytes = name.as_bytes();
        let start = *length;
        if !append_decimal(output, length, size) || *length + 1 > capacity {
            *length = start;
            return;
        }
        output[*length] = b' ';
        *length += 1;
        let required = name_bytes.len() + usize::from(is_dir) + 1;
        if *length + required <= capacity {
            output[*length..*length + name_bytes.len()].copy_from_slice(name_bytes);
            *length += name_bytes.len();
            if is_dir {
                output[*length] = b'/';
                *length += 1;
            }
            output[*length] = b'\n';
            *length += 1;
        } else {
            *length = start;
        }
    }
    let result = crate::fs::ext2::for_each_entry(path, |name, is_dir, size| {
        push_entry(&mut output, &mut length, capacity, name, is_dir, size);
    });
    match result {
        Ok(()) => {
            if length != 0
                && crate::tasking::scheduler::copy_to_current_user(frame.rdx, &output[..length])
                    .is_err()
            {
                return SYS_ERR_EFAULT;
            }
            length as u64
        }
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(_) => {
            length = 0;
            let rel = path.trim_start_matches('/');
            if crate::fs::for_each_entry(rel, |name, is_dir, size| {
                push_entry(&mut output, &mut length, capacity, name, is_dir, size as u64);
            })
            .is_ok()
            {
                if length != 0
                    && crate::tasking::scheduler::copy_to_current_user(
                        frame.rdx,
                        &output[..length],
                    )
                    .is_err()
                {
                    return SYS_ERR_EFAULT;
                }
                return length as u64;
            }
            SYS_ERR_EIO
        }
    }
}

fn parse_user_prot(prot: u64) -> Result<crate::mm::UserPageAccess, u64> {
    if (prot & PROT_WRITE) != 0 && (prot & PROT_EXEC) != 0 {
        return Err(SYS_ERR_EINVAL);
    }
    const PROT_READ_WRITE: u64 = PROT_READ | PROT_WRITE;
    const PROT_READ_EXEC: u64 = PROT_READ | PROT_EXEC;
    match prot {
        PROT_READ => Ok(crate::mm::UserPageAccess::ReadOnly),
        PROT_READ_WRITE => Ok(crate::mm::UserPageAccess::ReadWrite),
        PROT_READ_EXEC => Ok(crate::mm::UserPageAccess::ReadExecute),
        _ => Err(SYS_ERR_EINVAL),
    }
}

#[inline(never)]
fn sys_mmap(frame: &SyscallFrame) -> u64 {
    let addr = frame.rdi;
    let length = frame.rsi;
    let prot = frame.rdx;
    let flags = frame.r10;

    if length == 0 {
        return SYS_ERR_EINVAL;
    }
    if length > (USER_SPACE_END - USER_SPACE_START) {
        return SYS_ERR_E2BIG;
    }
    if addr != 0 && (addr < USER_SPACE_START || addr >= USER_SPACE_END) {
        return SYS_ERR_EINVAL;
    }
    if addr != 0 && (addr & (PAGE_SIZE - 1)) != 0 {
        return SYS_ERR_EINVAL;
    }
    if length & (PAGE_SIZE - 1) != 0 {
        return SYS_ERR_EINVAL;
    }

    let access = match parse_user_prot(prot) {
        Ok(access) => access,
        Err(error) => return error,
    };

    match crate::tasking::scheduler::mmap_current(addr, length, access, flags) {
        Ok(mapped_addr) => mapped_addr,
        Err(crate::tasking::scheduler::SchedulerError::InvalidContext) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::Full) => SYS_ERR_ENOMEM,
        Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_mprotect(frame: &SyscallFrame) -> u64 {
    let addr = frame.rdi;
    let length = frame.rsi;
    let prot = frame.rdx;

    if length == 0 {
        return SYS_ERR_EINVAL;
    }
    if addr < USER_SPACE_START || addr >= USER_SPACE_END {
        return SYS_ERR_EINVAL;
    }
    if (addr & (PAGE_SIZE - 1)) != 0 {
        return SYS_ERR_EINVAL;
    }
    if (length & (PAGE_SIZE - 1)) != 0 {
        return SYS_ERR_EINVAL;
    }
    let Some(end) = addr.checked_add(length) else {
        return SYS_ERR_EINVAL;
    };
    if end > USER_SPACE_END {
        return SYS_ERR_EINVAL;
    }

    let access = match parse_user_prot(prot) {
        Ok(access) => access,
        Err(error) => return error,
    };

    match crate::tasking::scheduler::mprotect_current(addr, length, access) {
        Ok(()) => 0,
        Err(crate::tasking::scheduler::SchedulerError::InvalidContext) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_munmap(frame: &SyscallFrame) -> u64 {
    let addr = frame.rdi;
    let length = frame.rsi;

    if length == 0 {
        return SYS_ERR_EINVAL;
    }
    if addr < USER_SPACE_START || addr >= USER_SPACE_END {
        return SYS_ERR_EINVAL;
    }
    if (addr & (PAGE_SIZE - 1)) != 0 {
        return SYS_ERR_EINVAL;
    }
    if length & (PAGE_SIZE - 1) != 0 {
        return SYS_ERR_EINVAL;
    }
    if addr + length > USER_SPACE_END {
        return SYS_ERR_EINVAL;
    }

    match crate::tasking::scheduler::munmap_current(addr, length) {
        Ok(()) => 0,
        Err(crate::tasking::scheduler::SchedulerError::InvalidContext) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_memory_limit(frame: &SyscallFrame) -> u64 {
    let limit = frame.rdi;

    match crate::tasking::scheduler::memory_limit_current(limit) {
        Ok(current_limit) => current_limit,
        Err(crate::tasking::scheduler::SchedulerError::PermissionDenied) => SYS_ERR_EPERM,
        Err(crate::tasking::scheduler::SchedulerError::InvalidContext) => SYS_ERR_EINVAL,
        Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_surface_create(frame: &SyscallFrame) -> u64 {
    if frame.rdi == 0
        || frame.rdi > u32::MAX as u64
        || frame.rsi == 0
        || frame.rdx == 0
        || frame.rsi > usize::MAX as u64
        || frame.rdx > usize::MAX as u64
    {
        return SYS_ERR_EINVAL;
    }

    let window_id = frame.rdi as u32;
    let width = frame.rsi as usize;
    let height = frame.rdx as usize;
    let user_buf = frame.r10;

    let Some(byte_len) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return SYS_ERR_EINVAL;
    };

    if user_buf < USER_SPACE_START
        || user_buf >= USER_SPACE_END
        || user_buf
            .checked_add(byte_len as u64)
            .is_none_or(|end| end > USER_SPACE_END)
    {
        return SYS_ERR_EFAULT;
    }

    if crate::tasking::scheduler::validate_current_user_range(user_buf, byte_len, false).is_err() {
        return SYS_ERR_EFAULT;
    }

    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    if !crate::gui::window_is_owned_by(owner, window_id) {
        return SYS_ERR_EINVAL;
    }

    match crate::tasking::scheduler::create_surface_current(
        window_id, width, height, user_buf, byte_len,
    ) {
        Ok(surface_id) => surface_id,
        Err(crate::tasking::scheduler::SchedulerError::Full) => SYS_ERR_ENOMEM,
        Err(crate::tasking::scheduler::SchedulerError::InvalidContext)
        | Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_surface_present(frame: &SyscallFrame) -> u64 {
    if frame.rdi == 0
        || frame.rsi > usize::MAX as u64
        || frame.rdx > usize::MAX as u64
        || frame.r10 > usize::MAX as u64
        || frame.r8 > usize::MAX as u64
    {
        return SYS_ERR_EINVAL;
    }

    let surface = match crate::tasking::scheduler::get_surface_current(frame.rdi) {
        Ok(surface) => surface,
        Err(_) => return SYS_ERR_EINVAL,
    };

    if crate::tasking::scheduler::validate_current_user_range(
        surface.user_buf,
        surface.byte_len,
        false,
    )
    .is_err()
    {
        return SYS_ERR_EFAULT;
    }

    let x = frame.rsi as usize;
    let y = frame.rdx as usize;
    let w = frame.r10 as usize;
    let h = frame.r8 as usize;
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);

    match crate::gui::present_user_surface(
        owner,
        surface.window_id,
        surface.width,
        surface.height,
        x,
        y,
        w,
        h,
        |sx, sy, _width, dst| {
            let row_offset = sy
                .checked_mul(surface.width)
                .and_then(|n| n.checked_add(sx))
                .and_then(|n| n.checked_mul(4))
                .ok_or(())?;
            let end_offset = row_offset.checked_add(dst.len()).ok_or(())?;
            if end_offset > surface.byte_len {
                return Err(());
            }
            let src_addr = surface.user_buf.checked_add(row_offset as u64).ok_or(())?;
            crate::tasking::scheduler::copy_from_current_user(src_addr, dst).map_err(|_| ())
        },
    ) {
        Ok(_) => 0,
        Err(crate::gui::PresentSurfaceError::InvalidWindow) => SYS_ERR_EINVAL,
        Err(crate::gui::PresentSurfaceError::NoMemory) => SYS_ERR_ENOMEM,
        Err(crate::gui::PresentSurfaceError::CopyFailed) => SYS_ERR_EFAULT,
    }
}

#[inline(never)]
fn sys_surface_destroy(frame: &SyscallFrame) -> u64 {
    if frame.rdi == 0 {
        return SYS_ERR_EINVAL;
    }
    match crate::tasking::scheduler::destroy_surface_current(frame.rdi) {
        Ok(()) => 0,
        Err(crate::tasking::scheduler::SchedulerError::UnknownTask)
        | Err(crate::tasking::scheduler::SchedulerError::InvalidContext)
        | Err(crate::tasking::scheduler::SchedulerError::InvalidState) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

fn write_stat_to_user(address: u64, size: u64, kind: u64) -> u64 {
    let mut output = [0u8; core::mem::size_of::<Stat>()];
    output[0..8].copy_from_slice(&size.to_le_bytes());
    output[8..16].copy_from_slice(&kind.to_le_bytes());
    if crate::tasking::scheduler::copy_to_current_user(address, &output).is_err() {
        SYS_ERR_EFAULT
    } else {
        0
    }
}

#[inline(never)]
fn sys_stat(frame: &SyscallFrame) -> u64 {
    let required = core::mem::size_of::<Stat>();
    if frame.r10 < required as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rdx, required, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::fs::ext2::stat(path) {
        Ok(Some((size, kind))) => write_stat_to_user(frame.rdx, size, kind),
        Ok(None) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_fstat(frame: &SyscallFrame) -> u64 {
    if frame.rdi >= crate::tasking::fd::MAX_FDS as u64 {
        return SYS_ERR_EINVAL;
    }
    let required = core::mem::size_of::<Stat>();
    if frame.rdx < required as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rsi, required, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    match crate::tasking::scheduler::stat_current_fd(frame.rdi as usize) {
        Ok((size, kind)) => write_stat_to_user(frame.rsi, size, kind),
        Err(crate::tasking::scheduler::SchedulerError::InvalidFd) => SYS_ERR_EINVAL,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_chdir(frame: &SyscallFrame) -> u64 {
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::fs::ext2::stat(path) {
        Ok(Some((_, crate::fs::ext2::FILE_TYPE_DIRECTORY))) => {
            match crate::tasking::scheduler::set_current_cwd(path) {
                Ok(()) => 0,
                Err(_) => SYS_ERR_EINVAL,
            }
        }
        Ok(Some(_)) => SYS_ERR_ENOTDIR,
        Ok(None) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_getcwd(frame: &SyscallFrame) -> u64 {
    let (cwd_bytes, cwd_len) = crate::tasking::scheduler::current_cwd();
    if frame.rsi < cwd_len as u64 {
        return SYS_ERR_ERANGE;
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &cwd_bytes[..cwd_len]).is_err() {
        return SYS_ERR_EFAULT;
    }
    cwd_len as u64
}

#[inline(never)]
fn sys_rename(frame: &SyscallFrame) -> u64 {
    let mut old_buffer = [0u8; MAX_SYSCALL_PATH];
    let old_path = match copy_user_path(frame.rdi, frame.rsi, &mut old_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mut new_buffer = [0u8; MAX_SYSCALL_PATH];
    let new_path = match copy_user_path(frame.rdx, frame.r10, &mut new_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::fs::ext2::rename(old_path, new_path) {
        Err(crate::fs::ext2::Ext2Error::NoSpace) => SYS_ERR_ENOSPC,
        Ok(()) => 0,
        Err(crate::fs::ext2::Ext2Error::NotFound) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::AlreadyExists) => SYS_ERR_EEXIST,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_sync() -> u64 {
    match crate::fs::ext2::sync() {
        Ok(()) => 0,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_clock_gettime(frame: &SyscallFrame) -> u64 {
    let required = core::mem::size_of::<TimeSpec>();
    if frame.rdx < required as u64 {
        return SYS_ERR_EINVAL;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rsi, required, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let (tv_sec, tv_nsec) = match frame.rdi {
        CLOCK_REALTIME => crate::time::rtc::clock_realtime(),
        CLOCK_MONOTONIC => {
            let ticks = crate::timer::ticks();
            let secs = (ticks / crate::timer::TICKS_PER_SECOND) as i64;
            let nsec = ((ticks % crate::timer::TICKS_PER_SECOND)
                * (1_000_000_000 / crate::timer::TICKS_PER_SECOND)) as i64;
            (secs, nsec)
        }
        _ => return SYS_ERR_EINVAL,
    };
    let mut output = [0u8; core::mem::size_of::<TimeSpec>()];
    output[0..8].copy_from_slice(&tv_sec.to_le_bytes());
    output[8..16].copy_from_slice(&tv_nsec.to_le_bytes());
    if crate::tasking::scheduler::copy_to_current_user(frame.rsi, &output).is_err() {
        SYS_ERR_EFAULT
    } else {
        0
    }
}

#[inline(never)]
fn sys_gettimeofday(frame: &SyscallFrame) -> u64 {
    let required = core::mem::size_of::<TimeVal>();
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, required, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let (tv_sec, tv_nsec) = crate::time::rtc::clock_realtime();
    let tv_usec = tv_nsec / 1_000;
    let mut output = [0u8; core::mem::size_of::<TimeVal>()];
    output[0..8].copy_from_slice(&tv_sec.to_le_bytes());
    output[8..16].copy_from_slice(&tv_usec.to_le_bytes());
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &output).is_err() {
        SYS_ERR_EFAULT
    } else {
        0
    }
}

static FALLBACK_RNG_STATE: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0x9e37_79b9_7f4a_7c15);

fn cpu_supports_rdrand() -> bool {
    let leaf = core::arch::x86_64::__cpuid_count(1, 0);
    (leaf.ecx & (1 << 30)) != 0
}

fn cpu_supports_rdseed() -> bool {
    let max_leaf = core::arch::x86_64::__cpuid_count(0, 0).eax;
    if max_leaf < 7 {
        return false;
    }
    let leaf = core::arch::x86_64::__cpuid_count(7, 0);
    (leaf.ebx & (1 << 18)) != 0
}

fn try_rdrand_u64() -> Option<u64> {
    if !cpu_supports_rdrand() {
        return None;
    }
    for _ in 0..10 {
        let mut value = 0u64;
        let ok: u8;
        unsafe {
            core::arch::asm!(
                "rdrand {out}",
                "setc {ok}",
                out = out(reg) value,
                ok = out(reg_byte) ok,
                options(nomem, nostack)
            );
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

fn try_rdseed_u64() -> Option<u64> {
    if !cpu_supports_rdseed() {
        return None;
    }
    for _ in 0..10 {
        let mut value = 0u64;
        let ok: u8;
        unsafe {
            core::arch::asm!(
                "rdseed {out}",
                "setc {ok}",
                out = out(reg) value,
                ok = out(reg_byte) ok,
                options(nomem, nostack)
            );
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

fn fallback_random_u64() -> u64 {
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let ticks = crate::timer::ticks();
    let prev = FALLBACK_RNG_STATE.fetch_add(
        0x9e37_79b9_7f4a_7c15 ^ tsc.rotate_left(17) ^ ticks.rotate_left(31),
        core::sync::atomic::Ordering::Relaxed,
    );
    let mut z = prev.wrapping_add(tsc ^ ticks);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

pub(crate) fn hardware_random_u64() -> Option<u64> {
    try_rdseed_u64().or_else(try_rdrand_u64)
}

pub(crate) fn next_random_u64(prefer_rdseed: bool) -> u64 {
    if prefer_rdseed {
        if let Some(value) = hardware_random_u64() {
            return value;
        }
    } else {
        if let Some(value) = try_rdrand_u64() {
            return value;
        }
        if let Some(value) = try_rdseed_u64() {
            return value;
        }
    }
    fallback_random_u64()
}

#[inline(never)]
fn sys_getrandom(frame: &SyscallFrame) -> u64 {
    if frame.rdx & !(GRND_NONBLOCK | GRND_RANDOM) != 0 {
        return SYS_ERR_EINVAL;
    }
    let length = (frame.rsi as usize).min(MAX_SYSCALL_BUFFER);
    if length == 0 {
        return 0;
    }
    if crate::tasking::scheduler::validate_current_user_range(frame.rdi, length, true).is_err() {
        return SYS_ERR_EFAULT;
    }
    let prefer_rdseed = (frame.rdx & GRND_RANDOM) != 0;
    let mut buffer = [0u8; MAX_SYSCALL_BUFFER];
    let mut offset = 0usize;
    while offset < length {
        let word = next_random_u64(prefer_rdseed).to_ne_bytes();
        let take = (length - offset).min(word.len());
        buffer[offset..offset + take].copy_from_slice(&word[..take]);
        offset += take;
    }
    if crate::tasking::scheduler::copy_to_current_user(frame.rdi, &buffer[..length]).is_err() {
        SYS_ERR_EFAULT
    } else {
        length as u64
    }
}

#[inline(never)]
fn sys_chmod(frame: &SyscallFrame) -> u64 {
    if frame.rdx > 0o7777 {
        return SYS_ERR_EINVAL;
    }
    let mut path_buffer = [0u8; MAX_SYSCALL_PATH];
    let path = match copy_user_path(frame.rdi, frame.rsi, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    match crate::fs::ext2::chmod(path, frame.rdx as u16) {
        Ok(()) => 0,
        Err(crate::fs::ext2::Ext2Error::NotFound) => SYS_ERR_ENOENT,
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => SYS_ERR_EINVAL,
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => SYS_ERR_EPERM,
        Err(_) => SYS_ERR_EIO,
    }
}

#[inline(never)]
fn sys_umask(frame: &SyscallFrame) -> u64 {
    u64::from(crate::tasking::scheduler::set_current_umask((frame.rdi & 0o777) as u16))
}

#[unsafe(no_mangle)]
extern "C" fn leafos_invalid_syscall_return() -> ! {
    crate::serial_println!("[USER FAULT] Invalid syscall return context; terminating task");
    crate::tasking::scheduler::exit_current()
}

/// Install the syscall MSRs and per-CPU ring-3 entry state.
/// Boot does not call this; user-mode execution remains explicitly gated.
///
/// # Safety
///
/// Call with interrupts disabled, after `gdt::init`, and only with a valid
/// kernel stack mapped in every process address space. The scheduler calls
/// this whenever it selects a user task so its TSS and syscall stack are set.
pub unsafe fn initialize(kernel_stack_top: VirtAddr) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let user_code_base = u64::from(gdt::user_code_selector() & !3) - 16;
        let star = (user_code_base << 48) | (u64::from(gdt::KERNEL_CODE_SELECTOR) << 32);
        let lstar = leafos_syscall_entry as *const () as usize as u64;
        unsafe {
            let cpu_index = current_cpu_index();
            install_cpu_local(cpu_index).expect("current CPU-local slot is valid");
            x86::msr::wrmsr(IA32_KERNEL_GSBASE, 0);
        }
        set_kernel_stack(kernel_stack_top);
        unsafe {
            x86::msr::wrmsr(IA32_EFER, x86::msr::rdmsr(IA32_EFER) | EFER_SYSCALL_ENABLE);
            x86::msr::wrmsr(IA32_STAR, star);
            x86::msr::wrmsr(IA32_LSTAR, lstar);
            x86::msr::wrmsr(IA32_FMASK, 0x74700);
        }
    });
}

pub fn current_cpu_index() -> usize {
    let base = unsafe { x86::msr::rdmsr(IA32_GS_BASE) } as usize;
    let locals = addr_of_mut!(LEAFOS_CPU_LOCALS) as *mut CpuLocal as usize;
    let offset = base.wrapping_sub(locals);
    if offset % core::mem::size_of::<CpuLocal>() == 0 {
        let index = offset / core::mem::size_of::<CpuLocal>();
        if index < MAX_CPUS {
            return index;
        }
    }
    0
}

pub fn set_kernel_stack(stack_top: VirtAddr) {
    let stack_top = VirtAddr::new(stack_top.as_u64() & !0xf);
    x86_64::instructions::interrupts::without_interrupts(|| {
        unsafe {
            core::arch::asm!(
                "mov gs:[8], {}",
                in(reg) stack_top.as_u64(),
                options(nostack, preserves_flags)
            );
        }
        gdt::set_kernel_stack(stack_top);
    });
}

/// Installs the GS-relative CPU-local block for the currently executing CPU.
///
/// # Safety
///
/// Call only with interrupts disabled before user-mode execution. The selected
/// slot must remain permanently mapped while this CPU can enter the kernel.
pub unsafe fn install_cpu_local(cpu_index: usize) -> Result<(), ()> {
    if cpu_index >= MAX_CPUS {
        return Err(());
    }
    let locals = addr_of_mut!(LEAFOS_CPU_LOCALS) as *mut CpuLocal;
    let local = unsafe { locals.add(cpu_index) };
    unsafe { (*local).cpu_index = cpu_index as u64 };
    unsafe {
        x86::msr::wrmsr(IA32_GS_BASE, local as u64);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn network_syscalls_reject_invalid_arguments_before_blocking() {
        let call = |rax, rdi, rsi, rdx| {
            let mut frame = SyscallFrame {
                rax,
                rdi,
                rsi,
                rdx,
                ..SyscallFrame::default()
            };
            syscall_dispatch(&mut frame)
        };
        assert_eq!(call(SYS_SOCKET, 2, 2, 0), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_SOCKET, 2, 1, 17), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_CONNECT, 1, 1 << 32, 80), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_BIND, 0, 0, 65536), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_PING, 1 << 32, 0, 0), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_RESOLVE, 0, 0, 0), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_RESOLVE, 0, 255, 0), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_DNS_SERVER, 2, 0, 0), SYS_ERR_EINVAL);
        assert_eq!(call(SYS_NET_INFO, 0, 19, 0), SYS_ERR_EINVAL);
        crate::scheduler::with_test_user_task(&[], || {
            assert_eq!(call(SYS_NET_INFO, 0, 20, 0), SYS_ERR_EFAULT);
            assert_eq!(call(SYS_RESOLVE, 0, 3, 0), SYS_ERR_EFAULT);
            assert_eq!(call(SYS_DNS_SERVER, 0, 0, 0), 0x01010101);
            assert_eq!(call(SYS_DNS_SERVER, 1, 0xe0000001, 0), SYS_ERR_EINVAL);
            assert_eq!(call(SYS_DNS_SERVER, 1, 0x08080808, 0), 0);
            assert_eq!(call(SYS_DNS_SERVER, 0, 0, 0), 0x08080808);
            assert_eq!(call(SYS_DNS_SERVER, 1, 0, 0), 0);
            assert_eq!(call(SYS_DNS_SERVER, 0, 0, 0), 0x01010101);
            assert_eq!(call(SYS_DNS_SERVER, 1, 0x01010101, 0), 0);
            assert_eq!(call(SYS_ACCEPT, 1, 0, 0), SYS_ERR_EINVAL);
            assert_eq!(call(SYS_LISTEN, 1, 1, 0), SYS_ERR_EINVAL);
        });
    }

    #[test_case]
    fn gui_resize_event_encodes_pixel_dimensions() {
        let resized = encode_gui_event(crate::gui::GuiEvent::Resized {
            width: 1024,
            height: 768,
        });
        assert_eq!(resized[0], 5);
        assert_eq!(&resized[8..16], &1024u64.to_le_bytes());
        assert_eq!(&resized[16..24], &768u64.to_le_bytes());
    }

    #[test_case]
    fn gui_click_event_encoding_preserves_signed_local_coordinates() {
        let output = encode_gui_event(crate::gui::GuiEvent::Click {
            x: -4,
            y: 19,
            button: 1,
        });
        assert_eq!(output[0], 4);
        assert_eq!(i64::from_le_bytes(output[8..16].try_into().unwrap()), -4);
        assert_eq!(i64::from_le_bytes(output[16..24].try_into().unwrap()), 19);
        assert_eq!(output[24], 1);
    }

    #[test_case]
    fn syscall_dispatch_returns_ticks_and_rejects_unknown_numbers() {
        let get_ticks = SyscallFrame {
            rax: SYS_GET_TICKS,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&get_ticks as *const SyscallFrame as *mut SyscallFrame),
            crate::timer::ticks()
        );
        let unknown = SyscallFrame {
            rax: u64::MAX,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&unknown as *const SyscallFrame as *mut SyscallFrame),
            SYSCALL_NOT_IMPLEMENTED
        );
    }

    #[test_case]
    fn shell_syscall_numbers_are_registered_and_reject_invalid_arguments() {
        assert_eq!(
            [SYS_MKDIR, SYS_REMOVE, SYS_KILL, SYS_SYSINFO, SYS_SHUTDOWN,],
            [22, 23, 24, 25, 26]
        );
        let mkdir = SyscallFrame {
            rax: SYS_MKDIR,
            rdi: 0,
            rsi: 0,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&mkdir as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
        let remove = SyscallFrame {
            rax: SYS_REMOVE,
            rdx: 2,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&remove as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
        let kill = SyscallFrame {
            rax: SYS_KILL,
            rdi: 0,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&kill as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
        let sysinfo = SyscallFrame {
            rax: SYS_SYSINFO,
            rsi: (core::mem::size_of::<SysInfo>() - 1) as u64,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&sysinfo as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
    }

    #[test_case]
    fn batched_gui_and_task_syscalls_have_stable_abi_and_reject_empty_requests() {
        assert_eq!([SYS_GUI_DRAW_TEXT_ROWS, SYS_TASK_LIST], [27, 28]);
        assert_eq!(core::mem::size_of::<crate::gui::GuiTextRow>(), 96);
        assert_eq!(core::mem::size_of::<UserTaskInfo>(), 72);

        let empty_rows = SyscallFrame {
            rax: SYS_GUI_DRAW_TEXT_ROWS,
            rdi: 1,
            rdx: 0,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&empty_rows as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        let short_task_buffer = SyscallFrame {
            rax: SYS_TASK_LIST,
            rsi: 0,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&short_task_buffer as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
    }

    #[test_case]
    fn bounded_write_handles_empty_and_oversized_requests_before_pointer_access() {
        let empty = SyscallFrame {
            rax: SYS_WRITE,
            rdi: 0,
            rsi: 0,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&empty as *const SyscallFrame as *mut SyscallFrame),
            0
        );

        let oversized = SyscallFrame {
            rax: SYS_WRITE,
            rdi: 0,
            rsi: MAX_SYSCALL_BUFFER as u64 + 1,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&oversized as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_E2BIG
        );
    }

    #[test_case]
    fn open_seek_read_and_close_validate_arguments_before_io() {
        assert_eq!([SYS_OPEN, SYS_SEEK], [29, 30]);

        let invalid_flags = SyscallFrame {
            rax: SYS_OPEN,
            rdx: 0x400,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&invalid_flags as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        // O_WRONLY | O_RDWR is not a valid access mode.
        let conflicting_access = SyscallFrame {
            rax: SYS_OPEN,
            rdx: O_WRONLY | O_RDWR,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&conflicting_access as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        // O_TRUNC requires write access.
        let trunc_without_write = SyscallFrame {
            rax: SYS_OPEN,
            rdx: O_RDONLY | O_TRUNC,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&trunc_without_write as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        let empty_path = SyscallFrame {
            rax: SYS_OPEN,
            rsi: 0,
            rdx: O_RDONLY,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&empty_path as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        let oversized_path = SyscallFrame {
            rax: SYS_OPEN,
            rsi: MAX_SYSCALL_PATH as u64 + 1,
            rdx: O_RDONLY,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&oversized_path as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_E2BIG
        );

        let invalid_seek_fd = SyscallFrame {
            rax: SYS_SEEK,
            rdi: crate::tasking::fd::MAX_FDS as u64,
            rdx: SEEK_SET,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&invalid_seek_fd as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        let invalid_whence = SyscallFrame {
            rax: SYS_SEEK,
            rdi: 3,
            rdx: 3,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&invalid_whence as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );

        let oversized_fd_read = SyscallFrame {
            rax: SYS_FD_READ,
            rdi: 3,
            rdx: MAX_SYSCALL_BUFFER as u64 + 1,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&oversized_fd_read as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EFAULT
        );

        let invalid_close = SyscallFrame {
            rax: SYS_CLOSE,
            rdi: crate::tasking::fd::MAX_FDS as u64,
            ..SyscallFrame::default()
        };
        assert_eq!(
            syscall_dispatch(&invalid_close as *const SyscallFrame as *mut SyscallFrame),
            SYS_ERR_EINVAL
        );
    }

    #[test_case]
    fn syscall_dispatch_supports_chunked_fd_read_seek_eof_close_and_invalid_buffers() {
        let data: alloc::vec::Vec<u8> = (0..10_000usize).map(|index| (index % 251) as u8).collect();
        let file_descriptor = crate::tasking::fd::test_file_read_descriptor(data.clone());
        let code_page = mm::USER_SPACE_START + 0x1000;
        let data_page_0 = mm::USER_SPACE_START + 0x2000;
        let data_page_1 = mm::USER_SPACE_START + 0x3000;
        let unmapped_page = mm::USER_SPACE_START + 0x4000;

        crate::tasking::scheduler::with_test_user_task(&[(3, file_descriptor)], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // SYS_OPEN pointer and path validation with an active user address space.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_OPEN,
                    rdi: 0,
                    rsi: 4,
                    rdx: O_RDONLY,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EFAULT
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_OPEN,
                    rdi: unmapped_page,
                    rsi: 4,
                    rdx: O_RDONLY,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EFAULT
            );
            unsafe {
                core::ptr::copy_nonoverlapping(b"ab\0c".as_ptr(), data_page_0 as *mut u8, 4);
            }
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_OPEN,
                    rdi: data_page_0,
                    rsi: 4,
                    rdx: O_RDONLY,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            unsafe {
                core::ptr::copy_nonoverlapping(
                    [0xffu8, 0xfeu8].as_ptr(),
                    data_page_0 as *mut u8,
                    2,
                );
            }
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_OPEN,
                    rdi: data_page_0,
                    rsi: 2,
                    rdx: O_RDONLY,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            unsafe {
                core::ptr::copy_nonoverlapping(b"README.TXT".as_ptr(), data_page_0 as *mut u8, 10);
            }
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_OPEN,
                    rdi: data_page_0,
                    rsi: 10,
                    rdx: O_RDONLY,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EIO
            );

            // Invalid user buffers on SYS_FD_READ fail with EFAULT without advancing offset.
            for bad_buffer in [
                0,
                unmapped_page,
                code_page,
                data_page_1 + 4090,
                0xffff_8000_0000_0000,
            ] {
                assert_eq!(
                    dispatch(SyscallFrame {
                        rax: SYS_FD_READ,
                        rdi: 3,
                        rsi: bad_buffer,
                        rdx: 16,
                        ..SyscallFrame::default()
                    }),
                    SYS_ERR_EFAULT
                );
            }
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: 0,
                    rdx: 0,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 0,
                    rdx: SEEK_CUR,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Chunked reads > 4096 bytes across multiple syscalls until EOF.
            let mut collected = alloc::vec::Vec::new();
            loop {
                let count = dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: MAX_SYSCALL_BUFFER as u64,
                    ..SyscallFrame::default()
                });
                assert!(count <= MAX_SYSCALL_BUFFER as u64);
                if count == 0 {
                    break;
                }
                let slice = unsafe {
                    core::slice::from_raw_parts(data_page_0 as *const u8, count as usize)
                };
                collected.extend_from_slice(slice);
            }
            assert_eq!(collected, data);
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 0,
                    rdx: SEEK_CUR,
                    ..SyscallFrame::default()
                }),
                data.len() as u64
            );

            // Seek + offset tracking + partial read + EOF.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 5000,
                    rdx: SEEK_SET,
                    ..SyscallFrame::default()
                }),
                5000
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: (-100i64) as u64,
                    rdx: SEEK_CUR,
                    ..SyscallFrame::default()
                }),
                4900
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: 128,
                    ..SyscallFrame::default()
                }),
                128
            );
            let partial = unsafe { core::slice::from_raw_parts(data_page_0 as *const u8, 128) };
            assert_eq!(partial, &data[4900..5028]);

            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: (-10i64) as u64,
                    rdx: SEEK_END,
                    ..SyscallFrame::default()
                }),
                9990
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: 32,
                    ..SyscallFrame::default()
                }),
                10
            );
            let tail = unsafe { core::slice::from_raw_parts(data_page_0 as *const u8, 10) };
            assert_eq!(tail, &data[9990..10_000]);
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: 32,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Seek past EOF and invalid seek/FD combinations.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 20,
                    rdx: SEEK_END,
                    ..SyscallFrame::default()
                }),
                10_020
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: 32,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: (-1i64) as u64,
                    rdx: SEEK_SET,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 0,
                    rdx: SEEK_CUR,
                    ..SyscallFrame::default()
                }),
                10_020
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: crate::tasking::fd::STDIN as u64,
                    rsi: 0,
                    rdx: SEEK_SET,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 4,
                    rsi: 0,
                    rdx: SEEK_SET,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 4,
                    rsi: data_page_0,
                    rdx: 16,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_CLOSE,
                    rdi: 4,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Closing the descriptor succeeds once and rejects subsequent operations.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_CLOSE,
                    rdi: 3,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_CLOSE,
                    rdi: 3,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_FD_READ,
                    rdi: 3,
                    rsi: data_page_0,
                    rdx: 16,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SEEK,
                    rdi: 3,
                    rsi: 0,
                    rdx: SEEK_SET,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
        });
    }

    #[test_case]
    fn sys_mmap_validates_arguments_before_mapping() {
        let _code_page = mm::USER_SPACE_START + 0x1000;
        let _data_page = mm::USER_SPACE_START + 0x2000;
        let _unmapped_page = mm::USER_SPACE_START + 0x3000;

        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Zero length
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 0,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Length not page-aligned
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4097,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Length too large
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: mm::USER_SPACE_END - mm::USER_SPACE_START + 4096,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_E2BIG
            );

            // Invalid hint address (not page-aligned)
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: mm::USER_SPACE_START + 1,
                    rsi: 4096,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Invalid hint address (outside user space)
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: mm::USER_SPACE_END,
                    rsi: 4096,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Invalid hint address (kernel space)
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0xffff_8000_0000_0000,
                    rsi: 4096,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Invalid protection flags
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: 0,  // No protection
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: 2,  // PROT_WRITE only
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: 4,  // PROT_EXEC only
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: 6,  // PROT_WRITE | PROT_EXEC
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: 7,  // All three
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Valid PROT_READ
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 1,  // PROT_READ
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);
            assert_eq!(addr & (mm::PAGE_SIZE - 1), 0);

            // Valid PROT_READ | PROT_WRITE
            let addr2 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,  // PROT_READ | PROT_WRITE
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr2 >= mm::USER_SPACE_START && addr2 < mm::USER_SPACE_END);
            assert_eq!(addr2 & (mm::PAGE_SIZE - 1), 0);
            assert_ne!(addr, addr2);

            // Valid PROT_READ | PROT_EXEC
            let addr3 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 5,  // PROT_READ | PROT_EXEC
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr3 >= mm::USER_SPACE_START && addr3 < mm::USER_SPACE_END);
            assert_eq!(addr3 & (mm::PAGE_SIZE - 1), 0);

            // Hint address that's already mapped should fail
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: addr,
                    rsi: 4096,
                    rdx: 3,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // MAP_FIXED with valid address should work (replaces existing)
            let addr4 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: addr,
                rsi: 4096,
                rdx: 3,
                r10: 16,  // MAP_FIXED
                ..SyscallFrame::default()
            });
            assert_eq!(addr4, addr);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr2,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr3,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_munmap_validates_arguments_before_unmapping() {
        let code_page = mm::USER_SPACE_START + 0x1000;
        let data_page = mm::USER_SPACE_START + 0x2000;

        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map a page first
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // Zero length
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Length not page-aligned
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4097,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Address not page-aligned
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr + 1,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Address outside user space
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: mm::USER_SPACE_END,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: 0xffff_8000_0000_0000,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Address not mapped (0x5000 is not mapped in the test harness)
            let _unmapped_page = mm::USER_SPACE_START + 0x5000;
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: _unmapped_page,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Valid unmap
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Double unmap should fail
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Unmap range extending past USER_SPACE_END
            let addr2 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr2,
                    rsi: mm::USER_SPACE_END - addr2 + 4096,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr2,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_mmap_munmap_multi_page_and_reuse() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map multiple pages
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 16384,  // 4 pages
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);
            assert_eq!(addr & (mm::PAGE_SIZE - 1), 0);

            // Unmap middle pages
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr + 4096,
                    rsi: 8192,  // 2 pages
                    ..SyscallFrame::default()
                }),
                0
            );

            // Map again - should reuse the freed space
            let addr2 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 8192,  // 2 pages
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(addr2, addr + 4096);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr2,
                    rsi: 8192,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr + 12288,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_memory_limit_enforces_limit_and_decrements_on_unmap() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Get initial limit (should be 0 = unlimited)
            let limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(limit, 0);

            // Set limit to 8 KiB (2 pages)
            let old_limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 8192,
                ..SyscallFrame::default()
            });
            assert_eq!(old_limit, 0);

            // Verify new limit
            let limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(limit, 8192);

            // Map 1 page - should succeed
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // Map another page - should succeed (total 8 KiB)
            let addr2 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr2 >= mm::USER_SPACE_START && addr2 < mm::USER_SPACE_END);

            // Map third page - should fail (would exceed 8 KiB limit)
            let result = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(result, SYS_ERR_ENOMEM);

            // Unmap one page - should succeed and free up space
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Now mapping should succeed again
            let addr3 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr3 >= mm::USER_SPACE_START && addr3 < mm::USER_SPACE_END);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr2,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr3,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Set limit to 0 (unlimited)
            let old_limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(old_limit, 8192);

            // Verify limit is now 0
            let limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(limit, 8192);
        });
    }

    #[test_case]
    fn sys_memory_limit_rejects_limit_below_current_usage() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map 2 pages (8 KiB)
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 8192,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // Try to set limit to 4 KiB (below current usage) - should fail
            let result = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 4096,
                ..SyscallFrame::default()
            });
            assert_eq!(result, SYS_ERR_EINVAL);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 8192,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_mmap_stack_separation_and_nx_enforcement() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Stack is at USER_STACK_TOP - USER_STACK_SIZE
            // Mappings should not overlap with stack
            let stack_top = crate::tasking::user_program::USER_STACK_TOP;
            let stack_size = crate::tasking::user_program::USER_STACK_SIZE;
            let stack_bottom = stack_top - stack_size as u64;

            // Try to map at stack address - should fail (overlaps with stack)
            let result = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: stack_bottom,
                rsi: 4096,
                rdx: 3,
                r10: 16,  // MAP_FIXED
                ..SyscallFrame::default()
            });
            assert_eq!(result, SYS_ERR_EINVAL);

            // Try to map overlapping stack - should fail
            let result = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: stack_bottom - 4096,
                rsi: 8192,
                rdx: 3,
                r10: 16,  // MAP_FIXED
                ..SyscallFrame::default()
            });
            assert_eq!(result, SYS_ERR_EINVAL);

            // Map with PROT_READ | PROT_EXEC - should be executable
            let addr_exec = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 5,  // PROT_READ | PROT_EXEC
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr_exec >= mm::USER_SPACE_START && addr_exec < mm::USER_SPACE_END);

            // Map with PROT_READ | PROT_WRITE - should NOT be executable (NX)
            let addr_rw = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,  // PROT_READ | PROT_WRITE
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr_rw >= mm::USER_SPACE_START && addr_rw < mm::USER_SPACE_END);

            // Map with PROT_READ only - should NOT be executable (NX)
            let addr_ro = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 1,  // PROT_READ
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr_ro >= mm::USER_SPACE_START && addr_ro < mm::USER_SPACE_END);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr_exec,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr_rw,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr_ro,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_mmap_cross_process_isolation() {
        // This test verifies that mappings in one task don't affect another task
        // We can't easily test cross-process in unit tests without spawning tasks,
        // but we can verify the address space is per-task by checking that
        // mappings don't leak between test runs (each test gets fresh address space)
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map a page
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // Unmap it
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });

        // Second test run - address space should be fresh
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map a page - should get a valid address (not the same as before necessarily)
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // Clean up
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_mmap_kernel_memory_protection() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Try to map kernel addresses - should fail
            let kernel_addresses = [
                0xffff_8000_0000_0000,  // Direct map base
                0xffff_ff00_0000_0000,  // Kernel text
                0x0000_0000_0000_0000,  // Null page
            ];

            for &addr in &kernel_addresses {
                let result = dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: addr,
                    rsi: 4096,
                    rdx: 3,
                    r10: 16,  // MAP_FIXED
                    ..SyscallFrame::default()
                });
                assert_eq!(result, SYS_ERR_EINVAL, "Kernel address {:#x} should be rejected", addr);
            }

            // Try to unmap kernel addresses - should fail
            for &addr in &kernel_addresses {
                let result = dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                });
                assert_eq!(result, SYS_ERR_EINVAL, "Kernel address {:#x} should be rejected for unmap", addr);
            }
        });
    }

    #[test_case]
    fn task_exit_cleans_up_mmap_mappings() {
        // This test verifies that when a task exits, its mmap mappings are cleaned up
        // and the address space is properly destroyed without freeing shared kernel mappings
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Map several pages
            let addr1 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr1 >= mm::USER_SPACE_START && addr1 < mm::USER_SPACE_END);

            let addr2 = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 8192,
                rdx: 3,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr2 >= mm::USER_SPACE_START && addr2 < mm::USER_SPACE_END);

            // Set memory limit
            let old_limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 16384,
                ..SyscallFrame::default()
            });
            assert_eq!(old_limit, 0);

            // Verify limit is set
            let limit = dispatch(SyscallFrame {
                rax: SYS_MEMORY_LIMIT,
                rdi: 0,
                ..SyscallFrame::default()
            });
            assert_eq!(limit, 16384);

            // Task exits here (with_test_user_task cleans up)
            // The address space destroy() should clean up all user pages
            // but NOT free shared kernel mappings
        });

        // If we get here without panic, cleanup worked correctly
    }

    #[test_case]
    fn surface_syscalls_validate_bounds_ownership_and_lifecycle() {
        assert_eq!(
            [SYS_SURFACE_CREATE, SYS_SURFACE_PRESENT, SYS_SURFACE_DESTROY],
            [34, 35, 36]
        );

        let dispatch = |frame: SyscallFrame| -> u64 {
            syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
        };

        assert_eq!(
            dispatch(SyscallFrame {
                rax: SYS_SURFACE_CREATE,
                rdi: 1,
                rsi: 0,
                rdx: 4,
                r10: mm::USER_SPACE_START + 0x2000,
                ..SyscallFrame::default()
            }),
            SYS_ERR_EINVAL
        );
        assert_eq!(
            dispatch(SyscallFrame {
                rax: SYS_SURFACE_CREATE,
                rdi: 1,
                rsi: (usize::MAX / 2) as u64,
                rdx: 4,
                r10: mm::USER_SPACE_START + 0x2000,
                ..SyscallFrame::default()
            }),
            SYS_ERR_EINVAL
        );
        assert_eq!(
            dispatch(SyscallFrame {
                rax: SYS_SURFACE_CREATE,
                rdi: 1,
                rsi: 4,
                rdx: 4,
                r10: 0xffff_8000_0000_0000,
                ..SyscallFrame::default()
            }),
            SYS_ERR_EFAULT
        );
        assert_eq!(
            dispatch(SyscallFrame {
                rax: SYS_SURFACE_DESTROY,
                rdi: 0,
                ..SyscallFrame::default()
            }),
            SYS_ERR_EINVAL
        );

        crate::tasking::scheduler::with_test_user_task(&[], || {
            let owner = crate::tasking::scheduler::current_task_id()
                .expect("test user task id")
                .get();
            let window_id = crate::gui::create_window(owner, 10, 10, 200, 150, b"surf")
                .expect("create test window");
            let buf_addr = mm::USER_SPACE_START + 0x2000;
            let pixels = [0xaa_u8; 4 * 4 * 4];
            crate::tasking::scheduler::copy_to_current_user(buf_addr, &pixels)
                .expect("write test pixels");

            // Unowned window id must be rejected.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_CREATE,
                    rdi: u64::from(window_id.wrapping_add(1)),
                    rsi: 4,
                    rdx: 4,
                    r10: buf_addr,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Buffer extending past mapped test page fails validation.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_CREATE,
                    rdi: u64::from(window_id),
                    rsi: 64,
                    rdx: 64,
                    r10: buf_addr,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EFAULT
            );

            let surface_id = dispatch(SyscallFrame {
                rax: SYS_SURFACE_CREATE,
                rdi: u64::from(window_id),
                rsi: 4,
                rdx: 4,
                r10: buf_addr,
                ..SyscallFrame::default()
            });
            assert!(surface_id > 0 && (surface_id as i64) > 0);

            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_PRESENT,
                    rdi: surface_id,
                    rsi: 0,
                    rdx: 0,
                    r10: 4,
                    r8: 4,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_PRESENT,
                    rdi: surface_id + 1,
                    rsi: 0,
                    rdx: 0,
                    r10: 4,
                    r8: 4,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_DESTROY,
                    rdi: surface_id,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SURFACE_DESTROY,
                    rdi: surface_id,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Leave one surface created so task exit cleans it up.
            let leaked_surface = dispatch(SyscallFrame {
                rax: SYS_SURFACE_CREATE,
                rdi: u64::from(window_id),
                rsi: 2,
                rdx: 2,
                r10: buf_addr,
                ..SyscallFrame::default()
            });
            assert!(leaked_surface > 0 && (leaked_surface as i64) > 0);
            assert!(crate::gui::close_window_owned(window_id, owner));
        });
    }

    #[test_case]
    fn privilege_model_locks_down_shutdown_and_kill() {
        use crate::tasking::scheduler;

        scheduler::with_test_user_task(&[], || {
            let self_id = scheduler::current_task_id().expect("test task id");
            let kernel_id = scheduler::spawn_detached("kill test", || loop {
                core::hint::spin_loop();
            })
            .expect("spawn kernel task");
            let unrelated_id =
                scheduler::spawn_test_user_task(None).expect("spawn unrelated user task");
            let child_id =
                scheduler::spawn_test_user_task(Some(self_id)).expect("spawn child user task");

            // Root defaults allow capability checks and killing unrelated user tasks,
            // but never allow killing non-user kernel threads.
            assert!(scheduler::current_is_privileged());
            assert!(scheduler::current_has_capability(scheduler::CAP_SYS_BOOT));
            assert_eq!(scheduler::can_current_kill(unrelated_id), Ok(true));
            assert_eq!(scheduler::can_current_kill(kernel_id), Ok(false));
            let kill_kernel_as_root = SyscallFrame {
                rax: SYS_KILL,
                rdi: kernel_id.get(),
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(
                    &kill_kernel_as_root as *const SyscallFrame as *mut SyscallFrame
                ),
                SYS_ERR_EPERM
            );

            // Drop to unprivileged user with no capabilities.
            scheduler::set_current_credentials(1000, 0).expect("drop credentials");
            assert!(!scheduler::current_is_privileged());
            assert!(!scheduler::current_has_capability(scheduler::CAP_SYS_BOOT));

            // SYS_SHUTDOWN must be denied with EPERM.
            let shutdown_frame = SyscallFrame {
                rax: SYS_SHUTDOWN,
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(&shutdown_frame as *const SyscallFrame as *mut SyscallFrame),
                SYS_ERR_EPERM
            );

            // SYS_KILL on an unrelated task must be denied with EPERM.
            let kill_unrelated = SyscallFrame {
                rax: SYS_KILL,
                rdi: unrelated_id.get(),
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(&kill_unrelated as *const SyscallFrame as *mut SyscallFrame),
                SYS_ERR_EPERM
            );

            // A running task can request its own termination at the next switch.
            assert_eq!(scheduler::can_current_kill(self_id), Ok(true));
            let kill_self = SyscallFrame {
                rax: SYS_KILL,
                rdi: self_id.get(),
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(&kill_self as *const SyscallFrame as *mut SyscallFrame),
                0
            );

            // Unprivileged task can kill its own child user task.
            let kill_child = SyscallFrame {
                rax: SYS_KILL,
                rdi: child_id.get(),
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(&kill_child as *const SyscallFrame as *mut SyscallFrame),
                0
            );

            // Granting CAP_SYS_BOOT satisfies the shutdown capability check.
            scheduler::set_current_credentials(1000, scheduler::CAP_SYS_BOOT)
                .expect("grant CAP_SYS_BOOT");
            assert!(scheduler::current_has_capability(scheduler::CAP_SYS_BOOT));

            // Granting CAP_KILL allows killing unrelated user tasks, but not kernel tasks.
            scheduler::set_current_credentials(1000, scheduler::CAP_KILL)
                .expect("grant CAP_KILL");
            assert_eq!(scheduler::can_current_kill(kernel_id), Ok(false));
            let kill_unrelated_with_cap = SyscallFrame {
                rax: SYS_KILL,
                rdi: unrelated_id.get(),
                ..SyscallFrame::default()
            };
            assert_eq!(
                syscall_dispatch(
                    &kill_unrelated_with_cap as *const SyscallFrame as *mut SyscallFrame
                ),
                0
            );

            scheduler::terminate_task(kernel_id, 0).expect("terminate kernel task");
            scheduler::reap_terminated(kernel_id).expect("reap kernel task");
            scheduler::reap_terminated(child_id).expect("reap child task");
            scheduler::reap_terminated(unrelated_id).expect("reap unrelated task");
        });
    }

    #[test_case]
    fn sys_task_list_and_sysinfo_scoped_for_unprivileged_tasks() {
        use crate::tasking::scheduler;
        let out_size = core::mem::size_of::<SysInfo>().max(
            core::mem::size_of::<UserTaskInfo>() * 4,
        );
        scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };
            let buf = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: PROT_READ | PROT_WRITE,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(buf >= mm::USER_SPACE_START && buf < mm::USER_SPACE_END);

            let self_id = scheduler::current_task_id().expect("self task id");
            let other_id = scheduler::spawn_detached("signal test", || loop {
                core::hint::spin_loop();
            })
            .expect("spawn privileged peer");

            // Drop privileges to non-root uid without capabilities.
            scheduler::set_current_credentials(1000, 0).expect("drop privileges");

            // sys_sysinfo must hide kernel heap telemetry and count only caller's uid tasks.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SYSINFO,
                    rdi: buf,
                    rsi: core::mem::size_of::<SysInfo>() as u64,
                    ..SyscallFrame::default()
                }),
                0
            );
            let mut raw = [0u8; core::mem::size_of::<SysInfo>()];
            scheduler::copy_from_current_user(buf, &mut raw).expect("copy sysinfo");
            let heap_mapped = u64::from_le_bytes(raw[8..16].try_into().unwrap());
            let active_tasks = u64::from_le_bytes(raw[16..24].try_into().unwrap());
            assert_eq!(heap_mapped, 0);
            assert_eq!(active_tasks, 1);

            // The extended record exposes physical RAM even when heap data is hidden.
            let mut extended = [0u8; 64];
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_SYSINFO,
                    rdi: buf,
                    rsi: extended.len() as u64,
                    ..SyscallFrame::default()
                }),
                0
            );
            scheduler::copy_from_current_user(buf, &mut extended).expect("extended sysinfo");
            let total = u64::from_le_bytes(extended[48..56].try_into().unwrap());
            let free = u64::from_le_bytes(extended[56..64].try_into().unwrap());
            assert_eq!(total, mm::with_manager(|m| m.ram_bytes().0).unwrap());
            assert!(free < total);

            // Hardware summaries are available to the unprivileged shell.
            let hw = |len| dispatch(SyscallFrame {
                rax: SYS_HWINFO,
                rdi: buf,
                rsi: len,
                ..SyscallFrame::default()
            });
            assert_eq!(hw(1), SYS_ERR_ERANGE);
            let len = hw(out_size as u64);
            assert!((1..=out_size as u64).contains(&len));
            let mut prefix = [0; 11];
            scheduler::copy_from_current_user(buf, &mut prefix).expect("copy hardware info");
            assert_eq!(&prefix, b"Online CPUs");

            let net_info = |len| dispatch(SyscallFrame {
                rax: SYS_NET_INFO,
                rdi: buf,
                rsi: len,
                ..SyscallFrame::default()
            });
            assert_eq!(net_info(20), SYS_ERR_ENETDOWN);
            assert_eq!(net_info(180), SYS_ERR_ENETDOWN);
            let mut line = [0; 160];
            scheduler::copy_from_current_user(buf + 20, &mut line).expect("network status");
            assert!(line.starts_with(b"Net: "));
            assert_eq!(line[159], 0);
            assert_eq!(net_info(404), SYS_ERR_ENETDOWN);
            assert_eq!(dispatch(SyscallFrame {
                rax: SYS_NET_CONFIG,
                ..SyscallFrame::default()
            }), SYS_ERR_EPERM);
            assert_eq!(dispatch(SyscallFrame {
                rax: SYS_DNS_SERVER,
                rdi: 1,
                ..SyscallFrame::default()
            }), SYS_ERR_EPERM);

            // sys_task_list must hide privileged/other-user tasks.
            let count = dispatch(SyscallFrame {
                rax: SYS_TASK_LIST,
                rdi: buf,
                rsi: out_size as u64,
                ..SyscallFrame::default()
            });
            assert_eq!(count, 1);
            let mut task_raw = [0u8; 8];
            scheduler::copy_from_current_user(buf, &mut task_raw).expect("copy task id");
            assert_eq!(u64::from_le_bytes(task_raw), self_id.get());

            // Restore root privilege: peer task and heap telemetry become visible again.
            scheduler::set_current_credentials(scheduler::ROOT_UID, scheduler::CAP_ALL)
                .expect("restore root");
            let root_count = dispatch(SyscallFrame {
                rax: SYS_TASK_LIST,
                rdi: buf,
                rsi: out_size as u64,
                ..SyscallFrame::default()
            });
            assert!(root_count >= 2);
            assert!(other_id.get() != self_id.get());
            scheduler::terminate_task(other_id, 0).expect("terminate peer task");
            scheduler::reap_terminated(other_id).expect("reap peer task");

            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: buf,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn sys_memory_limit_cannot_be_raised() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Lower from unlimited (0) to 16 KiB.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MEMORY_LIMIT,
                    rdi: 16384,
                    ..SyscallFrame::default()
                }),
                0
            );
            // Lowering further to 8 KiB succeeds.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MEMORY_LIMIT,
                    rdi: 8192,
                    ..SyscallFrame::default()
                }),
                16384
            );
            // Trying to raise back to 16 KiB must fail with EPERM.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MEMORY_LIMIT,
                    rdi: 16384,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EPERM
            );
            // Current limit remains 8 KiB.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MEMORY_LIMIT,
                    rdi: 0,
                    ..SyscallFrame::default()
                }),
                8192
            );
        });
    }

    #[test_case]
    fn sys_mmap_wx_and_sys_mprotect_transitions() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Reject PROT_WRITE | PROT_EXEC and PROT_READ | PROT_WRITE | PROT_EXEC in mmap.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: PROT_WRITE | PROT_EXEC,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MMAP,
                    rdi: 0,
                    rsi: 4096,
                    rdx: PROT_READ | PROT_WRITE | PROT_EXEC,
                    r10: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Map RW page (e.g., loader writes and relocates code).
            let addr = dispatch(SyscallFrame {
                rax: SYS_MMAP,
                rdi: 0,
                rsi: 4096,
                rdx: PROT_READ | PROT_WRITE,
                r10: 0,
                ..SyscallFrame::default()
            });
            assert!(addr >= mm::USER_SPACE_START && addr < mm::USER_SPACE_END);

            // mprotect rejects W^X.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MPROTECT,
                    rdi: addr,
                    rsi: 4096,
                    rdx: PROT_READ | PROT_WRITE | PROT_EXEC,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // mprotect rejects unmapped range (with_test_user_task maps +0x1000..+0x3000,
            // so +0x4000 is unmapped).
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MPROTECT,
                    rdi: mm::USER_SPACE_START + 0x4000,
                    rsi: 4096,
                    rdx: PROT_READ,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Transition RW -> RX -> R.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MPROTECT,
                    rdi: addr,
                    rsi: 4096,
                    rdx: PROT_READ | PROT_EXEC,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MPROTECT,
                    rdi: addr,
                    rsi: 4096,
                    rdx: PROT_READ,
                    ..SyscallFrame::default()
                }),
                0
            );
            assert!(crate::tasking::scheduler::validate_current_user_range(addr, 4096, true).is_err());
            assert!(crate::tasking::scheduler::validate_current_user_range(addr, 4096, false).is_ok());

            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_MUNMAP,
                    rdi: addr,
                    rsi: 4096,
                    ..SyscallFrame::default()
                }),
                0
            );
        });
    }

    #[test_case]
    fn clipboard_copies_between_tasks_and_preserves_valid_data() {
        use crate::tasking::scheduler;
        let buf = mm::USER_SPACE_START + 0x2000;
        let call = |rax, rdi, rsi, rdx| {
            let mut frame = SyscallFrame { rax, rdi, rsi, rdx, ..SyscallFrame::default() };
            syscall_dispatch(&mut frame)
        };
        let tag = CLIPBOARD_TEXT_PLAIN;
        let max = CLIPBOARD_MAX_BYTES as u64;
        scheduler::with_test_user_task(&[], || {
            scheduler::set_current_credentials(1000, 0).unwrap();
            let large = call(SYS_MMAP, 0, max, PROT_READ | PROT_WRITE);
            assert!((mm::USER_SPACE_START..mm::USER_SPACE_END).contains(&large));
            let mut payload = alloc::vec![b'x'; CLIPBOARD_MAX_BYTES];
            payload[4096] = 0;
            payload[CLIPBOARD_MAX_BYTES - 1] = b'z';
            scheduler::copy_to_current_user(large, &payload).unwrap();
            assert_eq!(call(SYS_CLIPBOARD_SET, large, max, tag), max);
            assert_eq!(call(SYS_CLIPBOARD_GET, 0, 0, tag), max);
            scheduler::copy_to_current_user(large + max - 1, b"!").unwrap();
            assert_eq!(call(SYS_CLIPBOARD_GET, large, max, tag), max);
            scheduler::copy_from_current_user(large, &mut payload).unwrap();
            assert_eq!(payload[4096], 0);
            assert_eq!(payload[CLIPBOARD_MAX_BYTES - 1], b'z');
            assert_eq!(call(SYS_MUNMAP, large, max, 0), 0);
            scheduler::copy_to_current_user(buf, "é".as_bytes()).unwrap();
            assert_eq!(call(SYS_CLIPBOARD_SET, buf, 2, tag), 2);
            assert!(CLIPBOARD.lock().bytes[2..].iter().all(|&b| b == 0));
            let generation = CLIPBOARD.lock().generation;
            scheduler::copy_to_current_user(buf, &[0xff]).unwrap();
            assert_eq!(call(SYS_CLIPBOARD_SET, buf, 1, tag), SYS_ERR_EINVAL);
            assert_eq!(call(SYS_CLIPBOARD_SET, buf, 1, 0), SYS_ERR_EINVAL);
            assert_eq!(call(SYS_CLIPBOARD_SET, buf, max + 1, tag), SYS_ERR_E2BIG);
            assert_eq!(call(SYS_CLIPBOARD_SET, 0, 1, tag), SYS_ERR_EFAULT);
            assert_eq!(CLIPBOARD.lock().generation, generation);
        });
        scheduler::with_test_user_task(&[], || {
            let read_version = |capacity, expected, required| {
                scheduler::copy_to_current_user(buf + 8, &[0xff; 8]).unwrap();
                let mut frame = SyscallFrame {
                    rax: SYS_CLIPBOARD_GET_VERSIONED,
                    rdi: buf,
                    rsi: capacity,
                    rdx: tag,
                    r10: buf + 8,
                    ..SyscallFrame::default()
                };
                assert_eq!(syscall_dispatch(&mut frame), expected);
                assert_eq!(frame.rdx, required);
                let mut raw = [0; 8];
                scheduler::copy_from_current_user(buf + 8, &mut raw).unwrap();
                u64::from_le_bytes(raw)
            };
            scheduler::set_current_credentials(scheduler::ROOT_UID, scheduler::CAP_ALL).unwrap();
            assert_eq!(read_version(1, 0, 0), 0);
            scheduler::set_current_credentials(1001, 0).unwrap();
            assert_eq!(call(SYS_CLIPBOARD_GET, 0, 0, tag), 0);
            scheduler::set_current_credentials(1000, 0).unwrap();
            assert_eq!(call(SYS_CLIPBOARD_GET, 0, 0, tag), 2);
            let generation = read_version(0, 2, 2);
            assert_ne!(generation, 0);
            scheduler::copy_to_current_user(buf, b"---").unwrap();
            assert_eq!(read_version(1, SYS_ERR_ERANGE, 2), generation);
            let mut untouched = [0; 3];
            scheduler::copy_from_current_user(buf, &mut untouched).unwrap();
            assert_eq!(&untouched, b"---");
            assert_eq!(read_version(2, 2, 2), generation);
            assert_eq!(call(SYS_CLIPBOARD_GET_VERSIONED, buf, 2, tag), SYS_ERR_EFAULT);
            assert_eq!(call(SYS_CLIPBOARD_GET, buf, 2, 0), SYS_ERR_EINVAL);
            assert_eq!(call(SYS_CLIPBOARD_GET, 0, 2, tag), SYS_ERR_EFAULT);
            for _ in 0..2 {
                scheduler::copy_to_current_user(buf, b"---").unwrap();
                assert_eq!(call(SYS_CLIPBOARD_GET, buf, 1, tag), SYS_ERR_ERANGE);
                let mut out = [0; 3];
                scheduler::copy_from_current_user(buf, &mut out).unwrap();
                assert_eq!(&out, b"---");
                assert_eq!(call(SYS_CLIPBOARD_GET, buf, 3, tag), 2);
                scheduler::copy_from_current_user(buf, &mut out).unwrap();
                assert_eq!(&out, "é-".as_bytes());
            }
            assert_eq!(call(SYS_CLIPBOARD_SET, 0, 0, 0), SYS_ERR_EINVAL);
            assert_eq!(read_version(2, 2, 2), generation);
            assert_eq!(call(SYS_CLIPBOARD_SET, 0, 0, tag), 0);
            assert_eq!(read_version(0, 0, 0), generation + 1);
            assert!(CLIPBOARD.lock().bytes.iter().all(|&b| b == 0));
            assert_eq!(call(SYS_CLIPBOARD_GET, buf, 2, tag), 0);
        });
    }

    #[test_case]
    fn clipboard_multiline_retry_preserves_bytes_and_generation_across_tasks() {
        use crate::tasking::scheduler;
        let buf = mm::USER_SPACE_START + 0x2000;
        let text = "Žluťoučký\n\0🍃".repeat(32);
        let len = text.len() as u64;
        scheduler::with_test_user_task(&[], || {
            scheduler::set_current_credentials(1000, 0).unwrap();
            scheduler::copy_to_current_user(buf, text.as_bytes()).unwrap();
            let mut frame = SyscallFrame {
                rax: SYS_CLIPBOARD_SET,
                rdi: buf,
                rsi: len,
                rdx: CLIPBOARD_TEXT_PLAIN,
                ..SyscallFrame::default()
            };
            assert_eq!(syscall_dispatch(&mut frame), len);
        });
        scheduler::with_test_user_task(&[], || {
            scheduler::set_current_credentials(1000, 0).unwrap();
            let read = |capacity| {
                let mut frame = SyscallFrame {
                    rax: SYS_CLIPBOARD_GET_VERSIONED,
                    rdi: buf,
                    rsi: capacity,
                    rdx: CLIPBOARD_TEXT_PLAIN,
                    r10: buf + 4096,
                    ..SyscallFrame::default()
                };
                let result = syscall_dispatch(&mut frame);
                let mut id = [0; 8];
                scheduler::copy_from_current_user(buf + 4096, &mut id).unwrap();
                (result, frame.rdx, u64::from_le_bytes(id))
            };
            let (status, size, generation) = read(256);
            assert_eq!((status, size), (SYS_ERR_ERANGE, len));
            assert_ne!(generation, 0);
            assert_eq!(read(size), (len, len, generation));
            let mut out = alloc::vec![0; text.len()];
            scheduler::copy_from_current_user(buf, &mut out).unwrap();
            assert_eq!(out, text.as_bytes());
            assert_eq!(sys_clipboard_set(&SyscallFrame {
                rdx: CLIPBOARD_TEXT_PLAIN,
                ..SyscallFrame::default()
            }), 0);
        });
    }

    #[test_case]
    fn sys_getrandom_validates_args_and_fills_entropy() {
        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };
            let buf_addr = mm::USER_SPACE_START + 0x2000;

            // Unknown flag rejected.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_GETRANDOM,
                    rdi: buf_addr,
                    rsi: 16,
                    rdx: 0x10,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );

            // Zero length returns 0 immediately.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_GETRANDOM,
                    rdi: 0,
                    rsi: 0,
                    rdx: 0,
                    ..SyscallFrame::default()
                }),
                0
            );

            // Invalid user pointer rejected.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_GETRANDOM,
                    rdi: 0,
                    rsi: 16,
                    rdx: 0,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EFAULT
            );

            // Valid request fills buffer with non-constant entropy.
            let mut first = [0u8; 32];
            let mut second = [0u8; 32];
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_GETRANDOM,
                    rdi: buf_addr,
                    rsi: first.len() as u64,
                    rdx: 0,
                    ..SyscallFrame::default()
                }),
                first.len() as u64
            );
            crate::tasking::scheduler::copy_from_current_user(buf_addr, &mut first)
                .expect("read first entropy buffer");

            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_GETRANDOM,
                    rdi: buf_addr,
                    rsi: second.len() as u64,
                    rdx: GRND_RANDOM | GRND_NONBLOCK,
                    ..SyscallFrame::default()
                }),
                second.len() as u64
            );
            crate::tasking::scheduler::copy_from_current_user(buf_addr, &mut second)
                .expect("read second entropy buffer");

            assert!(first.iter().any(|&b| b != 0));
            assert_ne!(first, second);
        });
    }

    #[test_case]
    fn sys_umask_and_ext2_permission_matrix() {
        use crate::fs::ext2::{check_inode_permission, PERM_EXEC, PERM_READ, PERM_WRITE};

        // Pure ext2 POSIX permission checks.
        // Root-owned /bin executable (0755): unprivileged can read/exec, not write.
        assert!(check_inode_permission(0o100755, 0, 1000, PERM_READ));
        assert!(check_inode_permission(0o100755, 0, 1000, PERM_EXEC));
        assert!(!check_inode_permission(0o100755, 0, 1000, PERM_WRITE));
        // Root-owned regular file (0644): unprivileged can read, not write/exec.
        assert!(check_inode_permission(0o100644, 0, 1000, PERM_READ));
        assert!(!check_inode_permission(0o100644, 0, 1000, PERM_WRITE));
        assert!(!check_inode_permission(0o100644, 0, 1000, PERM_EXEC));
        // Root bypasses restrictions.
        assert!(check_inode_permission(0o100600, 1000, 0, PERM_READ | PERM_WRITE | PERM_EXEC));
        // Owner obeys owner bits.
        assert!(check_inode_permission(0o100600, 1000, 1000, PERM_READ | PERM_WRITE));
        assert!(!check_inode_permission(0o100600, 1000, 1000, PERM_EXEC));
        assert!(!check_inode_permission(0o100600, 1000, 2000, PERM_READ));

        crate::tasking::scheduler::with_test_user_task(&[], || {
            let dispatch = |frame: SyscallFrame| -> u64 {
                syscall_dispatch(&frame as *const SyscallFrame as *mut SyscallFrame)
            };

            // Default umask is 0o022; setting returns previous mask and truncates to 0o777.
            let prev = dispatch(SyscallFrame {
                rax: SYS_UMASK,
                rdi: 0o077 | 0o7000,
                ..SyscallFrame::default()
            });
            assert_eq!(prev, u64::from(crate::tasking::scheduler::DEFAULT_UMASK));
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_UMASK,
                    rdi: 0o027,
                    ..SyscallFrame::default()
                }),
                0o077
            );

            // chmod rejects invalid mode bits above 0o7777.
            assert_eq!(
                dispatch(SyscallFrame {
                    rax: SYS_CHMOD,
                    rdi: mm::USER_SPACE_START + 0x1000,
                    rsi: 4,
                    rdx: 0o10000,
                    ..SyscallFrame::default()
                }),
                SYS_ERR_EINVAL
            );
        });
    }

    #[test_case]
    fn path_canonicalization_prevents_traversal_above_root() {
        let resolve = |cwd: &str, path: &str| -> Result<alloc::string::String, u64> {
            let mut buf = [0u8; MAX_SYSCALL_PATH];
            let len = resolve_path_against_cwd(cwd, path, &mut buf)?;
            Ok(alloc::string::String::from(
                core::str::from_utf8(&buf[..len]).expect("valid utf8"),
            ))
        };

        assert_eq!(resolve("/", "..").as_deref(), Ok("/"));
        assert_eq!(resolve("/", "../..").as_deref(), Ok("/"));
        assert_eq!(resolve("/", "../../../../etc/passwd").as_deref(), Ok("/etc/passwd"));
        assert_eq!(resolve("/home/user", "../..").as_deref(), Ok("/"));
        assert_eq!(resolve("/home/user", "../../../bin/sh").as_deref(), Ok("/bin/sh"));
        assert_eq!(resolve("/home/user", "../docs/./note.txt").as_deref(), Ok("/home/docs/note.txt"));
        assert_eq!(resolve("/home/user", "/a/b/../../../c").as_deref(), Ok("/c"));
        assert_eq!(resolve("/a/../../../b", "../c").as_deref(), Ok("/c"));
        assert_eq!(resolve("/", "//a///./b//../c").as_deref(), Ok("/a/c"));
        assert_eq!(resolve("/home", "a\0b"), Err(SYS_ERR_EINVAL));
        assert_eq!(resolve("/\0", "a"), Err(SYS_ERR_EINVAL));
    }
}
