//! The detached service owns the NIC. FD operations briefly borrow the
//! protocol state, never holding the stack lock across a scheduler call.
mod backend;
pub(crate) mod settings;
pub use settings::restore_dns;

use crate::devices::net::{LinkKind, NetDevice};
use crate::scheduler::{self, SchedulerError, TaskId};
use crate::sync::Mutex;
use crate::{serial_println, timer};
use alloc::boxed::Box;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Config {
    pub address: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Option<Ipv4Addr>,
    pub mac: [u8; 6],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Offline,
    Invalid,
    Full,
    InUse,
    WouldBlock,
    Refused,
    Timeout,
    BrokenPipe,
    ConfigIo,
    DnsFailed,
}

type Result<T> = core::result::Result<T, Error>;

/// DHCP traffic for this interface since the last carrier transition.
#[derive(Default, Debug, Clone, Copy)]
struct DhcpProgress {
    bound_ms: Option<u64>,
    first_rx_ms: Option<u64>,
    first_offer_ms: Option<u64>,
    arp: u32,
    ipv4: u32,
    vlan: u32,
    replies: u32,
    other_client: u32,
    discover: u16,
    offer: u16,
    request: u16,
    ack: u16,
    nak: u16,
    issue: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct NetworkStatus {
    mac: [u8; 6],
    kind: LinkKind,
    carrier: bool,
    config: Option<Ipv4Config>,
    manual: bool,
    dhcp: DhcpProgress,
}

trait NetworkStack: Send {
    fn configure(&mut self, config: Option<Ipv4Config>);
    fn poll(&mut self, nic: &mut dyn NetDevice, carrier: bool, now_ms: i64) -> NetworkStatus;
    fn open(&mut self) -> Result<usize>;
    fn bind(&mut self, id: usize, ip: Ipv4Addr, port: u16) -> Result<()>;
    fn listen(&mut self, id: usize) -> Result<()>;
    fn accept(&mut self, id: usize) -> Result<usize>;
    fn connect(&mut self, id: usize, ip: Ipv4Addr, port: u16) -> Result<()>;
    fn connected(&mut self, id: usize) -> Result<()>;
    fn read(&mut self, id: usize, data: &mut [u8]) -> Result<usize>;
    fn write(&mut self, id: usize, data: &[u8]) -> Result<usize>;
    fn close(&mut self, id: usize);
    fn echo(&mut self, ip: Ipv4Addr) -> Result<u16>;
    fn echo_reply(&mut self, sequence: u16) -> Result<u64>;
    fn start_lookup(&mut self, host: &str, server: Ipv4Addr) -> Result<u64>;
    fn lookup_result(&mut self, ticket: u64) -> Result<Ipv4Addr>;
    fn cancel_lookups(&mut self);
}

static STACK: Mutex<Option<Box<dyn NetworkStack>>> = Mutex::new(None);
const DEFAULT_DNS: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
// None follows DHCP. Keep the advertised address intact for SYS_NET_INFO.
static DNS_OVERRIDE: Mutex<Option<Ipv4Addr>> = Mutex::new(Some(DEFAULT_DNS));

pub fn dns_server() -> Ipv4Addr {
    let server = *DNS_OVERRIDE.lock();
    server.or_else(|| ipv4_config()?.dns).unwrap_or(DEFAULT_DNS)
}

pub(crate) fn set_dns(server: Option<Ipv4Addr>) -> Result<()> {
    if server.is_some_and(|ip| matches!(ip.octets()[0], 0 | 127 | 224..=255)) {
        return Err(Error::Invalid);
    }
    let mut stack = STACK.lock();
    if let Some(stack) = stack.as_mut() {
        stack.cancel_lookups();
    }
    *DNS_OVERRIDE.lock() = server;
    Ok(())
}

fn valid_hostname(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.len() <= 253
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub fn resolve(host: &str) -> Result<Ipv4Addr> {
    if let Ok(ip) = host.parse() {
        return Ok(ip);
    }
    if !valid_hostname(host) {
        return Err(Error::Invalid);
    }
    let ticket = with_stack(|stack| stack.start_lookup(host, dns_server()))?;
    loop {
        match with_stack(|stack| stack.lookup_result(ticket)) {
            Err(Error::WouldBlock) => timer::sleep_ticks(1),
            result => return result,
        }
    }
}

#[test_case]
fn dns_validates_hosts_before_starting_queries() {
    assert_eq!(resolve("192.0.2.1"), Ok(Ipv4Addr::new(192, 0, 2, 1)));
    assert!(valid_hostname("Test-2.example."));
    for bad in [
        "",
        ".",
        "a..b",
        "-bad",
        "bad-.test",
        "a/b",
        "a\0b",
        "999.1.1.1",
    ] {
        assert_eq!(resolve(bad), Err(Error::Invalid));
    }
    assert!(!valid_hostname(&"a".repeat(64)));
    assert!(!valid_hostname(&"abc.".repeat(64)));
}

fn with_stack<T>(operation: impl FnOnce(&mut dyn NetworkStack) -> Result<T>) -> Result<T> {
    let mut stack = STACK.lock();
    operation(stack.as_deref_mut().ok_or(Error::Offline)?)
}

/// One open file description, shared by dup2 and inherited descriptors.
/// The backend cannot reuse its slot until the final reference disappears.
pub struct Socket(usize);

impl Socket {
    pub fn open() -> Result<Self> {
        with_stack(|stack| stack.open()).map(Self)
    }

    pub fn bind(&self, ip: Ipv4Addr, port: u16) -> Result<()> {
        with_stack(|stack| stack.bind(self.0, ip, port))
    }

    pub fn listen(&self) -> Result<()> {
        with_stack(|stack| stack.listen(self.0))
    }

    pub fn accept(&self) -> Result<Self> {
        with_stack(|stack| stack.accept(self.0)).map(Self)
    }

    pub fn connect(&self, ip: Ipv4Addr, port: u16) -> Result<()> {
        with_stack(|stack| stack.connect(self.0, ip, port))
    }

    pub fn connected(&self) -> Result<()> {
        with_stack(|stack| stack.connected(self.0))
    }

    pub fn read(&self, data: &mut [u8]) -> Result<usize> {
        with_stack(|stack| stack.read(self.0, data))
    }

    pub fn write(&self, data: &[u8]) -> Result<usize> {
        with_stack(|stack| stack.write(self.0, data))
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Some(stack) = STACK.lock().as_mut() {
            stack.close(self.0);
        }
    }
}

/// Send a single ICMP echo. The service expires unanswered probes even if
/// their caller exits while sleeping.
pub fn ping(ip: Ipv4Addr) -> Result<u64> {
    let sequence = with_stack(|stack| stack.echo(ip))?;
    loop {
        match with_stack(|stack| stack.echo_reply(sequence)) {
            Err(Error::WouldBlock) => timer::sleep_ticks(1),
            result => return result,
        }
    }
}

// None until the service has completed its first poll.
static STATUS: Mutex<Option<NetworkStatus>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
// The scheduler accepts a plain fn(). Hand off the device once, without
// holding any lock while processing frames or sleeping.
static PENDING: Mutex<Option<Box<dyn NetDevice + Send>>> = Mutex::new(None);

pub fn ipv4_config() -> Option<Ipv4Config> {
    STATUS.lock().and_then(|s| s.config)
}

/// Local routing state for the shell and desktop. No external probe is sent.
pub fn routed_link() -> Option<LinkKind> {
    let status = (*STATUS.lock())?;
    let gateway = status.config?.gateway?;
    (status.carrier && !gateway.is_unspecified()).then_some(status.kind)
}

pub(crate) fn mac_address() -> Option<[u8; 6]> {
    STATUS.lock().map(|s| s.mac)
}

fn valid_host(ip: Ipv4Addr, prefix: u8) -> bool {
    if !(1..=30).contains(&prefix) || matches!(ip.octets()[0], 0 | 127 | 224..=255) {
        return false;
    }
    let mask = u32::MAX >> prefix;
    let host = ip.to_bits() & mask;
    host != 0 && host != mask
}

#[test_case]
fn static_ipv4_rejects_bad_addresses_and_off_link_gateways() {
    let host = Ipv4Addr::new(10, 0, 2, 15);
    let router = Ipv4Addr::new(10, 0, 2, 2);
    for prefix in [0, 31, 32, 255] {
        assert_eq!(configure(host, prefix, router), Err(Error::Invalid));
    }
    for other in [
        host,
        Ipv4Addr::new(10, 0, 2, 255),
        Ipv4Addr::new(10, 0, 3, 1),
        Ipv4Addr::new(10, 0, 2, 0),
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::UNSPECIFIED,
    ] {
        assert_eq!(configure(host, 24, other), Err(Error::Invalid));
    }
}

/// A manual address is explicit and never guessed from
/// incoming traffic. Three zeroes return the interface to DHCP.
pub(crate) fn configure(address: Ipv4Addr, prefix: u8, gateway: Ipv4Addr) -> Result<()> {
    let manual = if address.is_unspecified() && prefix == 0 && gateway.is_unspecified() {
        None
    } else {
        if !valid_host(address, prefix)
            || !valid_host(gateway, prefix)
            || gateway == address
            || (address.to_bits() ^ gateway.to_bits()) >> (32 - prefix) != 0
        {
            return Err(Error::Invalid);
        }
        Some(Ipv4Config {
            address,
            prefix_len: prefix,
            gateway: Some(gateway),
            dns: None,
            mac: mac_address().ok_or(Error::Offline)?,
        })
    };
    with_stack(|stack| {
        let mut status = STATUS.lock();
        let s = status.as_mut().ok_or(Error::Offline)?;
        if !s.carrier && manual.is_some() {
            return Err(Error::Offline);
        }
        stack.configure(manual);
        s.config = manual;
        s.manual = manual.is_some();
        s.dhcp = DhcpProgress::default();
        Ok(())
    })
}

pub(crate) fn link_status() -> &'static str {
    match *STATUS.lock() {
        None => "starting",
        Some(s) if !s.carrier => "link down",
        Some(s) if s.manual => "link up, static IPv4",
        Some(s) if s.config.is_none() => "link up, waiting for DHCP",
        Some(_) => "link up, DHCP bound",
    }
}

pub(crate) fn append_dhcp_status(report: &mut alloc::string::String) {
    use core::fmt::Write;
    let status = *STATUS.lock();
    if let Some(s) = status
        && s.config.is_some()
        && !s.manual
        && let Some(ms) = s.dhcp.bound_ms
    {
        let _ = write!(
            report,
            "DHCP {ms}ms discover={} request={}",
            s.dhcp.discover, s.dhcp.request
        );
        if let Some(rx) = s.dhcp.first_rx_ms {
            let _ = write!(report, " first-rx={rx}ms");
        }
        if let Some(offer) = s.dhcp.first_offer_ms {
            let _ = write!(report, " offer={offer}ms");
        }
        report.push('\n');
    }
    if let Some(s) = status
        && s.carrier
        && s.config.is_none()
    {
        let d = s.dhcp;
        let _ = write!(
            report,
            "DHCP discover={} offer={} request={} ack={} nak={}",
            d.discover, d.offer, d.request, d.ack, d.nak
        );
        if let Some(issue) = d.issue {
            let _ = write!(report, " ({issue})");
        }
        report.push('\n');
        let _ = writeln!(
            report,
            "RX arp={} ipv4={} vlan={} udp68={} other-client={}",
            d.arp, d.ipv4, d.vlan, d.replies, d.other_client
        );
    }
}

pub fn start(
    device: impl NetDevice + Send + 'static,
) -> core::result::Result<TaskId, SchedulerError> {
    if STARTED.swap(true, Ordering::AcqRel) {
        return Err(SchedulerError::AlreadyStarted);
    }
    *PENDING.lock() = Some(Box::new(device));
    scheduler::spawn_detached("network", run_service_task).inspect_err(|_| {
        PENDING.lock().take();
        STARTED.store(false, Ordering::Release);
    })
}

fn now_ms() -> i64 {
    (timer::ticks().saturating_mul(1000) / timer::TICKS_PER_SECOND) as i64
}

fn run_service_task() {
    let Some(mut device) = PENDING.lock().take() else {
        return;
    };
    serial_println!("[NET] Ethernet MAC {:02x?}", device.mac_address());
    let seed = crate::arch::syscall::next_random_u64(false);
    let stack = backend::new(&mut *device, now_ms(), seed);
    *STACK.lock() = Some(stack);
    let mut previous = None;
    let mut restore_address = true;
    loop {
        let mut carrier = device.link_up();
        if carrier && device.rx_recovery_pending() {
            // Claim a restart window under the same lock as configure().
            // Static addressing can't race the reset once carrier is false.
            let restart = {
                let mut status = STATUS.lock();
                if let Some(s) = status.as_mut()
                    && !s.manual
                    && s.config.is_none()
                {
                    s.carrier = false;
                    true
                } else {
                    false
                }
            };
            if restart {
                device.recover_rx();
                // Invalidate any pending DHCP transaction even if the
                // physical link is already back on the next poll.
                carrier = false;
            }
        }
        // Publish under the same lock as configure() to avoid restoring an
        // old lease after a manual address change on another CPU.
        let status = {
            let mut stack = STACK.lock();
            let status = stack
                .as_mut()
                .unwrap()
                .poll(&mut *device, carrier, now_ms());
            *STATUS.lock() = Some(status);
            status
        };
        if restore_address && status.carrier {
            restore_address = false;
            settings::restore_address();
            continue;
        }
        let current = status.config;
        if current != previous {
            previous = current;
            match current {
                Some(ip) => {
                    serial_println!(
                        "[NET] {} IPv4 {}/{} gateway {:?} DNS {:?}",
                        if status.manual { "Static" } else { "DHCP" },
                        ip.address,
                        ip.prefix_len,
                        ip.gateway,
                        ip.dns
                    );
                }
                None => {
                    serial_println!("[NET] IPv4 configuration lost");
                }
            }
        }
        timer::sleep_ticks(1);
    }
}
