use crate::sync::Lazy;
use crate::sync::Mutex;
use uart_16550::{Config, Uart16550Tty, backend::PioBackend};

pub static SERIAL1: Lazy<Mutex<Option<Uart16550Tty<PioBackend>>>> = Lazy::new(|| {
    Mutex::new(unsafe { Uart16550Tty::new_port(0x3F8, Config::default()).ok() })
});

#[doc(hidden)]
pub fn _print(args: ::core::fmt::Arguments) {
    use core::fmt::Write;
    x86_64::instructions::interrupts::without_interrupts(|| {
        if let Some(serial) = SERIAL1.lock().as_mut() {
            let _ = serial.write_fmt(args);
        }
    });
}

/// Write a byte buffer to the serial console. The console is text-oriented;
/// non-ASCII bytes are shown as `?` rather than being expanded as UTF-8.
pub fn write_bytes(bytes: &[u8]) {
    use core::fmt::Write;
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut guard = SERIAL1.lock();
        let Some(serial) = guard.as_mut() else {
            return;
        };
        for byte in bytes.iter().copied() {
            let character = if byte.is_ascii() {
                char::from(byte)
            } else {
                '?'
            };
            let _ = serial.write_char(character);
        }
    });
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {
        $crate::serial::_print(format_args!($($arg)*));
    };
}

#[macro_export]
macro_rules! serial_println {
    () => ($crate::serial_print!("\n"));
    ($fmt:expr) => ($crate::serial_print!(concat!($fmt, "\n")));
    ($fmt:expr, $($arg:tt)*) => ($crate::serial_print!(
        concat!($fmt, "\n"), $($arg)*));
}
