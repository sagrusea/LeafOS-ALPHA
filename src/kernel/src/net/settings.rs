use super::{Error, Ipv4Addr, Mutex, Result, configure, set_dns};
use crate::fs::ext2;
use alloc::format;

const DNS: &str = "etc/dns.conf";
const NET: &str = "etc/net.conf";
static SETTINGS: Mutex<()> = Mutex::new(());

fn read<'a>(path: &str, buffer: &'a mut [u8]) -> Option<&'a str> {
    let bytes = if ext2::is_initialized() {
        let (size, total) = ext2::read_file(path, buffer).ok()??;
        if size as u64 != total {
            return None;
        }
        &buffer[..size]
    } else {
        crate::fs::read_file(path).ok()??
    };
    core::str::from_utf8(bytes).ok().map(str::trim)
}

fn save(path: &str, value: &str) -> Result<()> {
    // Initrd-only boots and pre-layout disks retain session settings.
    if ext2::is_initialized() && ext2::directory_exists("etc").map_err(|_| Error::ConfigIo)? {
        ext2::write_config(path, value.as_bytes()).map_err(|_| Error::ConfigIo)?;
    }
    Ok(())
}

pub(super) fn restore_address() {
    let _guard = SETTINGS.lock();
    let mut buffer = [0; 64];
    if let Some(value) = read(NET, &mut buffer)
        && let Some((local, router)) = value.split_once(' ')
        && let Some((ip, prefix)) = local.split_once('/')
        && let (Ok(ip), Ok(prefix), Ok(router)) = (ip.parse(), prefix.parse(), router.parse())
    {
        let _ = configure(ip, prefix, router);
    }
}

pub fn restore_dns() {
    let _guard = SETTINGS.lock();
    let mut buffer = [0; 32];
    match read(DNS, &mut buffer) {
        Some("dhcp") => {
            let _ = set_dns(None);
        }
        Some(value) => {
            if let Ok(ip) = value.parse() {
                let _ = set_dns(Some(ip));
            }
        }
        None => {}
    }
}

pub(crate) fn change_dns(server: Option<Ipv4Addr>) -> Result<()> {
    let _guard = SETTINGS.lock();
    set_dns(server)?;
    match server {
        Some(ip) => save(DNS, &format!("{ip}\n")),
        None => save(DNS, "dhcp\n"),
    }
}

pub(crate) fn change_address(ip: Ipv4Addr, prefix: u8, router: Ipv4Addr) -> Result<()> {
    let _guard = SETTINGS.lock();
    configure(ip, prefix, router)?;
    if prefix == 0 {
        save(NET, "dhcp\n")
    } else {
        save(NET, &format!("{ip}/{prefix} {router}\n"))
    }
}
