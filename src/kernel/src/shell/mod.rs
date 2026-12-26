use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const INPUT_CAPACITY: usize = 256;
const QUEUE_CAPACITY: usize = 256;
const QUEUE_MASK: usize = QUEUE_CAPACITY - 1;

static INPUT_QUEUE: [AtomicU8; QUEUE_CAPACITY] = [const { AtomicU8::new(0) }; QUEUE_CAPACITY];
static QUEUE_HEAD: AtomicUsize = AtomicUsize::new(0);
static QUEUE_TAIL: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
#[path = "legacy.rs"]
mod legacy;

pub fn enqueue_key(byte: u8) {
    let head = QUEUE_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) & QUEUE_MASK;
    if next == QUEUE_TAIL.load(Ordering::Acquire) {
        return;
    }
    INPUT_QUEUE[head].store(byte, Ordering::Relaxed);
    QUEUE_HEAD.store(next, Ordering::Release);
}

fn dequeue_key() -> Option<u8> {
    let tail = QUEUE_TAIL.load(Ordering::Relaxed);
    if tail == QUEUE_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let byte = INPUT_QUEUE[tail].load(Ordering::Relaxed);
    QUEUE_TAIL.store((tail + 1) & QUEUE_MASK, Ordering::Release);
    Some(byte)
}

pub fn run_primary_shell_task() {
    let mut reason_buf = [0u8; 160];
    let mut reason_len = 0usize;
    let shell = crate::user_program::launch_from_ext2_with_arguments("/apps/shell.app", &[])
        .or_else(|ext2_error| {
            crate::serial_println!(
                "[WARN] Could not start /apps/shell.app from ext2: {:?}; trying initrd",
                ext2_error
            );
            crate::user_program::launch_with_arguments("apps/shell.app", &[])
        });
    match shell {
        Ok(task) => match crate::tasking::scheduler::wait_for_child(Some(task)) {
            Ok((_, Some(0))) => return,
            Ok((_, status)) => {
                crate::serial_println!(
                    "[WARN] Ring 3 shell exited during startup with status {:?}; starting rescue shell",
                    status
                );
                reason_len = format_into(&mut reason_buf, format_args!("shell exited: {:?}", status));
            }
            Err(error) => {
                crate::serial_println!(
                    "[WARN] Could not supervise the Ring 3 shell: {:?}; starting rescue shell",
                    error
                );
                reason_len = format_into(&mut reason_buf, format_args!("supervise err: {:?}", error));
            }
        },
        Err(error) => {
            crate::serial_println!(
                "[WARN] Could not start /apps/shell.app: {:?}; starting rescue shell",
                error
            );
            reason_len = format_into(&mut reason_buf, format_args!("launch err: {:?}", error));
        }
    }
    run_rescue_shell(&reason_buf[..reason_len])
}

fn format_into(buf: &mut [u8], args: core::fmt::Arguments<'_>) -> usize {
    struct SliceWriter<'a> {
        buf: &'a mut [u8],
        pos: usize,
    }
    impl core::fmt::Write for SliceWriter<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let bytes = s.as_bytes();
            let avail = self.buf.len().saturating_sub(self.pos);
            let n = bytes.len().min(avail);
            self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
            self.pos += n;
            Ok(())
        }
    }
    let mut w = SliceWriter { buf, pos: 0 };
    let _ = core::fmt::write(&mut w, args);
    w.pos
}

fn run_rescue_shell(reason: &[u8]) -> ! {
    let owner = crate::tasking::scheduler::current_task_id()
        .map(|task| task.get())
        .unwrap_or(0);
    let has_gui =
        crate::framebuffer::is_initialized() && crate::gui::open_terminal_window(owner).is_some();
    if !reason.is_empty() {
        rescue_write(owner, has_gui, b"\n[WARN] ");
        rescue_write(owner, has_gui, reason);
    }
    rescue_write(
        owner,
        has_gui,
        b"\nLeafOS kernel rescue shell\nType help for commands.\n",
    );
    loop {
        rescue_write(owner, has_gui, b"rescue> ");
        let mut line = [0u8; INPUT_CAPACITY];
        let mut length = 0;
        loop {
            let key = loop {
                if has_gui && let Some(key) = crate::gui::poll_terminal_key(owner) {
                    break key;
                }
                if let Some(key) = dequeue_key() {
                    break key;
                }
                let _ = crate::tasking::scheduler::sleep_ticks(1);
            };
            match key {
                b'\n' => {
                    rescue_write(owner, has_gui, b"\n");
                    break;
                }
                0x08 if length != 0 => {
                    length -= 1;
                    rescue_write(owner, has_gui, b"\x08 \x08");
                }
                byte if (0x20..=0x7e).contains(&byte) && length + 1 < line.len() => {
                    line[length] = byte;
                    length += 1;
                    rescue_write(owner, has_gui, &[byte]);
                }
                _ => {}
            }
        }
        let command = core::str::from_utf8(&line[..length]).unwrap_or("");
        run_rescue_command(owner, has_gui, command);
    }
}

fn rescue_write(owner: u64, has_gui: bool, bytes: &[u8]) {
    if has_gui && crate::gui::write_terminal(owner, bytes) {
        return;
    }
    let text = core::str::from_utf8(bytes).unwrap_or("[non-text output]");
    crate::gop_print!("{}", text);
}

fn run_rescue_command(owner: u64, has_gui: bool, command: &str) {
    let command = command.trim();
    if command.is_empty() {
        return;
    }
    let (name, argument) = command
        .split_once(char::is_whitespace)
        .map(|(name, rest)| (name, rest.trim()))
        .unwrap_or((command, ""));
    match name {
        "help" => rescue_write(
            owner,
            has_gui,
            b"help ls cat mem ps run <path> gui shutdown\n",
        ),
        "ls" => rescue_list(owner, has_gui, argument),
        "cat" if !argument.is_empty() => rescue_cat(owner, has_gui, argument),
        "cat" => rescue_write(owner, has_gui, b"usage: cat <path>\n"),
        "mem" => rescue_memory(owner, has_gui),
        "ps" => rescue_processes(owner, has_gui),
        "run" if !argument.is_empty() => rescue_run(owner, has_gui, argument),
        "run" => rescue_write(owner, has_gui, b"usage: run <path>\n"),
        "gui" => {
            crate::gui::enable();
            rescue_write(owner, has_gui, b"GUI enabled.\n");
        }
        "shutdown" => crate::shutdown(),
        _ => rescue_write(owner, has_gui, b"unknown command; type help\n"),
    }
}

fn rescue_list(owner: u64, has_gui: bool, path: &str) {
    let path = if path.is_empty() { "/" } else { path };
    let mut output = String::new();
    match crate::fs::ext2::for_each_entry(path, |name, is_directory, size| {
        output.push_str(&format!(
            "{} {}{}\n",
            size,
            name,
            if is_directory { "/" } else { "" }
        ));
    }) {
        Ok(()) => rescue_write(owner, has_gui, output.as_bytes()),
        Err(error) => rescue_write(owner, has_gui, format!("ls: {:?}\n", error).as_bytes()),
    }
}

fn rescue_cat(owner: u64, has_gui: bool, path: &str) {
    let mut output = [0u8; crate::arch::syscall::MAX_SYSCALL_BUFFER];
    match crate::fs::ext2::read_file(path, &mut output) {
        Ok(Some((length, _))) => rescue_write(owner, has_gui, &output[..length]),
        Ok(None) => rescue_write(owner, has_gui, b"cat: file not found\n"),
        Err(error) => rescue_write(owner, has_gui, format!("cat: {:?}\n", error).as_bytes()),
    }
}

fn rescue_memory(owner: u64, has_gui: bool) {
    let mut text = format!(
        "uptime: {} ticks\nheap mapped: {} bytes\n",
        crate::timer::ticks(),
        crate::mm::heap::mapped_bytes()
    );
    if let Ok((total, free)) = crate::mm::with_manager(|m| m.ram_bytes()) {
        use core::fmt::Write;
        let used = total.saturating_sub(free);
        let _ = writeln!(text, "RAM used: {} / {} KiB", used / 1024, total / 1024);
    }
    rescue_write(owner, has_gui, text.as_bytes());
}

fn rescue_processes(owner: u64, has_gui: bool) {
    let mut tasks = alloc::vec::Vec::new();
    crate::tasking::scheduler::collect_task_snapshot(&mut tasks);
    tasks.sort_unstable_by_key(|task| task.id.get());
    let width = tasks.last().map_or(3, |task| {
        (task.id.get().ilog10() as usize + 1).max(3)
    });
    let mut output = format!("{:>width$}  STATE       TYPE    NAME\n", "PID");
    output.push_str(&format!("{:->width$}  ----------  ------  ----\n", ""));
    for task in tasks {
        if task.is_idle {
            continue;
        }
        output.push_str(&format!(
            "{:>width$}  {:<10}  {:<6}  {}\n",
            task.id.get(),
            format!("{:?}", task.state),
            if task.is_user { "user" } else { "kernel" },
            task.display_name()
        ));
    }
    rescue_write(owner, has_gui, output.as_bytes());
}

fn rescue_run(owner: u64, has_gui: bool, path: &str) {
    match crate::user_program::launch_from_ext2_with_arguments(path, &[]) {
        Ok(task) => match crate::tasking::scheduler::wait_for_child(Some(task)) {
            Ok((_, status)) => rescue_write(
                owner,
                has_gui,
                format!("task exited with status {:?}\n", status).as_bytes(),
            ),
            Err(error) => rescue_write(owner, has_gui, format!("run: {:?}\n", error).as_bytes()),
        },
        Err(error) => rescue_write(owner, has_gui, format!("run: {:?}\n", error).as_bytes()),
    }
}
