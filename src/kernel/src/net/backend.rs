//! All smoltcp-specific types and protocol state stay inside this module.
mod dhcp;
use super::{Error, Ipv4Config, NetworkStack, NetworkStatus, Result, now_ms};
use crate::devices::net::{MAX_FRAME_SIZE, NetDevice};
use alloc::{boxed::Box, vec};
use core::net::Ipv4Addr;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet, SocketStorage};
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::socket::dhcpv4;
use smoltcp::socket::{dns, icmp, tcp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{DnsQueryType, EthernetAddress, IpCidr};
use smoltcp::wire::{Icmpv4Packet, Icmpv4Repr, IpAddress};

struct Ethernet<'a> {
    nic: &'a mut dyn NetDevice,
    dhcp: &'a mut dhcp::Exchange,
    rx: [u8; MAX_FRAME_SIZE],
    budget: usize,
}

struct Rx<'a>(&'a [u8]);
struct Tx<'a>(&'a mut dyn NetDevice, &'a mut dhcp::Exchange);

impl phy::RxToken for Rx<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = [0; MAX_FRAME_SIZE];
        let result = f(&mut frame[..len]);
        let (len, message) = dhcp::prepare(&mut frame, len, self.1);
        // The token exclusively borrows a NIC with a free TX slot.
        match self.0.transmit(&frame[..len]) {
            Ok(()) => {
                if let Some(message) = message {
                    self.1.sent(message);
                }
            }
            Err(error) => {
                crate::serial_println!("[NET] Dropped TX frame: {:?}", error);
            }
        }
        result
    }
}

impl Device for Ethernet<'_> {
    type RxToken<'a>
        = Rx<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = Tx<'a>
    where
        Self: 'a;

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = MAX_FRAME_SIZE;
        caps
    }

    fn receive(&mut self, now: Instant) -> Option<(Rx<'_>, Tx<'_>)> {
        // smoltcp needs a transmit token for an immediate reply. Leave the
        // RX descriptor queued if we cannot provide one.
        if self.budget == 0 || !self.nic.can_transmit() {
            return None;
        }
        let len = self.nic.receive(&mut self.rx)?;
        self.dhcp.received(&self.rx[..len], now.total_millis());
        self.budget -= 1;
        Some((Rx(&self.rx[..len]), Tx(self.nic, self.dhcp)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        self.nic.can_transmit().then(|| Tx(self.nic, self.dhcp))
    }
}

const SOCKET_COUNT: usize = 32;
const LOOKUP_COUNT: usize = 4;
const ECHO_ID: u16 = 0x4c46;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Free,
    Open,
    Listening,
    Connecting(i64),
    Stream,
    Closing(i64),
}

struct Slot {
    handle: SocketHandle,
    role: Role,
    port: u16,
}

struct Echo {
    sequence: u16,
    peer: Ipv4Addr,
    sent: i64,
    elapsed: Option<u64>,
}

struct Lookup {
    ticket: u64,
    handle: dns::QueryHandle,
    deadline: i64,
}

struct Stack {
    interface: Interface,
    sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    first_retry_ms: u64,
    manual: Option<Ipv4Config>,
    exchange: dhcp::Exchange,
    config: Option<Ipv4Config>,
    tcp: [Slot; SOCKET_COUNT],
    ephemeral: u16,
    icmp: SocketHandle,
    sequence: u16,
    pending: Option<Echo>,
    dns: SocketHandle,
    lookups: [Option<Lookup>; LOOKUP_COUNT],
    next_ticket: u64,
}

// Allocate this fixed pool just once for the permanent kernel service.
// smoltcp borrows the buffers. No per-connection allocation or raw handles
// cross the backend boundary.
fn storage<T: Clone>(value: T, count: usize) -> &'static mut [T] {
    Box::leak(vec![value; count].into_boxed_slice())
}

pub(super) fn new(nic: &mut dyn NetDevice, now: i64, seed: u64) -> Box<dyn NetworkStack> {
    let mut config = Config::new(EthernetAddress(nic.mac_address()).into());
    config.random_seed = seed;
    let mut exchange = dhcp::Exchange::default();
    let mut device = Ethernet {
        nic,
        dhcp: &mut exchange,
        rx: [0; MAX_FRAME_SIZE],
        budget: 0,
    };
    let interface = Interface::new(config, &mut device, Instant::from_millis(now));
    let mut slots = alloc::vec::Vec::with_capacity(SOCKET_COUNT + 3);
    slots.resize_with(SOCKET_COUNT + 3, SocketStorage::default);
    let mut sockets = SocketSet::new(Box::leak(slots.into_boxed_slice()));
    let dhcp = sockets.add(dhcpv4::Socket::new());
    let queries = Box::leak(Box::new([const { None }; LOOKUP_COUNT]));
    let dns = sockets.add(dns::Socket::new(&[], &mut queries[..]));
    let packets =
        || icmp::PacketBuffer::new(storage(icmp::PacketMetadata::EMPTY, 4), storage(0u8, 1024));
    let mut echo = icmp::Socket::new(packets(), packets());
    echo.bind(icmp::Endpoint::Ident(ECHO_ID))
        .expect("ICMP identifier");
    let icmp = sockets.add(echo);
    let tcp = core::array::from_fn(|_| {
        // Accommodate a full 32-frame poll and give readers time to commit
        // data to disk without advertising a zero receive window.
        let rx = tcp::SocketBuffer::new(storage(0u8, 64 * 1024));
        let tx = tcp::SocketBuffer::new(storage(0u8, 8192));
        let handle = sockets.add(tcp::Socket::new(rx, tx));
        Slot {
            handle,
            role: Role::Free,
            port: 0,
        }
    });
    Box::new(Stack {
        interface,
        sockets,
        dhcp: Some(dhcp),
        first_retry_ms: 1500 + seed % 250,
        manual: None,
        exchange,
        config: None,
        tcp,
        ephemeral: seed as u16,
        icmp,
        sequence: seed as u16,
        pending: None,
        dns,
        lookups: [const { None }; LOOKUP_COUNT],
        next_ticket: 0,
    })
}

impl Stack {
    fn apply_address(&mut self, config: Option<Ipv4Config>) {
        if self.config != config {
            self.cancel_lookups();
        }
        self.interface.update_ip_addrs(|addresses| {
            addresses.clear();
            if let Some(ip) = config {
                addresses
                    .push(IpCidr::new(ip.address.into(), ip.prefix_len))
                    .expect("one IPv4 address");
            }
        });
        let routes = self.interface.routes_mut();
        routes.remove_default_ipv4_route();
        if let Some(router) = config.and_then(|ip| ip.gateway) {
            routes
                .add_default_ipv4_route(router)
                .expect("one default route");
        }
        self.config = config;
    }

    fn socket(&mut self, id: usize) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(self.tcp[id].handle)
    }

    fn available(&self) -> Result<usize> {
        self.tcp
            .iter()
            .position(|slot| slot.role == Role::Free)
            .ok_or(Error::Full)
    }

    fn port_busy(&self, port: u16) -> bool {
        self.tcp
            .iter()
            .any(|slot| slot.role != Role::Free && slot.port == port)
    }

    fn maintain(&mut self, now: i64) {
        // Reclaim queries even if a waiting process has exited. Tickets
        // prevent late callers from consuming a recycled slot's result.
        for slot in &mut self.lookups {
            if let Some(query) = slot
                && now >= query.deadline
            {
                self.sockets
                    .get_mut::<dns::Socket>(self.dns)
                    .cancel_query(query.handle);
                *slot = None;
            }
        }
        for id in 0..SOCKET_COUNT {
            let slot = &mut self.tcp[id];
            let socket = self.sockets.get_mut::<tcp::Socket>(slot.handle);
            match slot.role {
                Role::Closing(deadline) if !socket.is_open() || now >= deadline => {
                    socket.abort();
                    slot.role = Role::Free;
                }
                Role::Listening if !socket.is_open() => {
                    // A reset during the passive handshake must not disable the listener.
                    let _ = socket.listen(slot.port);
                }
                _ => {}
            }
        }
        let socket = self.sockets.get_mut::<icmp::Socket>(self.icmp);
        while let Ok((bytes, source)) = socket.recv() {
            let Some(probe) = self.pending.as_mut() else {
                continue;
            };
            if source != IpAddress::Ipv4(probe.peer) {
                continue;
            }
            let Ok(packet) = Icmpv4Packet::new_checked(bytes) else {
                continue;
            };
            if let Ok(Icmpv4Repr::EchoReply {
                ident: ECHO_ID,
                seq_no,
                data,
            }) = Icmpv4Repr::parse(&packet, &phy::ChecksumCapabilities::default())
                && seq_no == probe.sequence
                && data == probe.sent.to_be_bytes()
            {
                probe.elapsed = Some(now.saturating_sub(probe.sent).max(0) as u64);
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now - p.sent >= 2000 && p.elapsed.is_none())
        {
            self.pending = None;
        }
    }
}

// A switch may start forwarding several seconds after carrier. Split the
// 6–7s wait after Discover #3 in half, retaining the retry at 10.5–12.25s
// and the normal outage interval. Only discovery uses this schedule.
fn discovery_interval(first_ms: u64, sent: u16) -> Duration {
    match sent {
        0 => Duration::from_millis(first_ms),
        1..=3 => Duration::from_millis(2 * first_ms),
        _ => dhcpv4::RetryConfig::default().discover_timeout,
    }
}

#[test_case]
fn discovery_covers_delayed_link_and_returns_to_normal_backoff() {
    for first_ms in [1500, 1749] {
        let mut elapsed = Duration::from_millis(0);
        for (sent, multiple) in [1, 3, 5, 7].into_iter().enumerate() {
            elapsed += discovery_interval(first_ms, sent as u16);
            assert_eq!(elapsed, Duration::from_millis(multiple * first_ms));
        }
        for sent in [4, 5, u16::MAX] {
            assert_eq!(discovery_interval(first_ms, sent), Duration::from_secs(10));
        }
    }
}

impl NetworkStack for Stack {
    fn configure(&mut self, config: Option<Ipv4Config>) {
        // A DHCP socket still in the set would continue to send Discover
        // and eventually overwrite a manual address.
        if let Some(handle) = self.dhcp.take() {
            self.sockets.remove(handle);
        }
        if config.is_none() {
            self.dhcp = Some(self.sockets.add(dhcpv4::Socket::new()));
        }
        self.exchange = dhcp::Exchange::default();
        self.manual = config;
        self.apply_address(config);
    }

    fn poll(&mut self, nic: &mut dyn NetDevice, carrier: bool, now: i64) -> NetworkStatus {
        if self.manual.is_some() {
            let current = if carrier { self.manual } else { None };
            if self.config != current {
                self.apply_address(current);
            }
        }
        if carrier {
            // smoltcp schedules the next Discover during dispatch, before
            // TxToken increments the number of successful transmissions.
            if self.config.is_none()
                && let Some(handle) = self.dhcp
            {
                let socket = self.sockets.get_mut::<dhcpv4::Socket>(handle);
                if self.exchange.take_early_retry(now, self.first_retry_ms) {
                    // This is the same acquisition. Keep the current XID
                    // valid for queued Offers until smoltcp sends again.
                    socket.reset();
                }
                let mut retry = socket.get_retry_config();
                retry.discover_timeout =
                    discovery_interval(self.first_retry_ms, self.exchange.progress.discover);
                socket.set_retry_config(retry);
            }
            let mut device = Ethernet {
                nic,
                dhcp: &mut self.exchange,
                rx: [0; MAX_FRAME_SIZE],
                budget: 32,
            };
            self.interface
                .poll(Instant::from_millis(now), &mut device, &mut self.sockets);
        } else if self.dhcp.is_some()
            && (self.config.is_some() || self.exchange.progress.discover != 0)
        {
            // Socket::reset retains the old transaction ID. A queued Offer
            // could then be accepted before our first new Discover. Replace
            // the socket once per interrupted exchange, reusing its slot.
            self.configure(None);
        }
        self.maintain(now);
        let event = self
            .dhcp
            .and_then(|handle| self.sockets.get_mut::<dhcpv4::Socket>(handle).poll());
        match event {
            Some(dhcpv4::Event::Configured(lease)) => {
                self.exchange.bound(now);
                let ip = Ipv4Config {
                    address: lease.address.address(),
                    prefix_len: lease.address.prefix_len(),
                    gateway: lease.router,
                    dns: lease.dns_servers.first().copied(),
                    mac: nic.mac_address(),
                };
                self.apply_address(Some(ip));
            }
            Some(dhcpv4::Event::Deconfigured) => {
                if self.config.is_some() {
                    self.exchange = dhcp::Exchange::default();
                }
                self.apply_address(None);
            }
            None => {}
        }
        NetworkStatus {
            mac: nic.mac_address(),
            kind: nic.link_kind(),
            carrier,
            manual: self.manual.is_some(),
            config: self.config,
            dhcp: self.exchange.progress,
        }
    }

    fn open(&mut self) -> Result<usize> {
        let id = self.available()?;
        self.tcp[id].role = Role::Open;
        self.tcp[id].port = 0;
        Ok(id)
    }

    fn bind(&mut self, id: usize, ip: Ipv4Addr, port: u16) -> Result<()> {
        if self.tcp[id].role != Role::Open
            || self.tcp[id].port != 0
            || port == 0
            || (!ip.is_unspecified() && self.config.map(|c| c.address) != Some(ip))
        {
            return Err(Error::Invalid);
        }
        if self.port_busy(port) {
            return Err(Error::InUse);
        }
        self.tcp[id].port = port;
        Ok(())
    }

    fn listen(&mut self, id: usize) -> Result<()> {
        let port = self.tcp[id].port;
        if self.tcp[id].role != Role::Open || port == 0 {
            return Err(Error::Invalid);
        }
        self.socket(id).listen(port).map_err(|_| Error::Invalid)?;
        self.tcp[id].role = Role::Listening;
        Ok(())
    }

    fn accept(&mut self, id: usize) -> Result<usize> {
        if self.tcp[id].role != Role::Listening {
            return Err(Error::Invalid);
        }
        if !matches!(
            self.socket(id).state(),
            tcp::State::Established | tcp::State::CloseWait
        ) {
            return Err(Error::WouldBlock);
        }
        // smoltcp turns a listener into the connected stream. Re-arm a spare
        // handle first and swap it into the original FD's stable slot.
        let child = self.available()?;
        let port = self.tcp[id].port;
        self.socket(child)
            .listen(port)
            .map_err(|_| Error::Invalid)?;
        self.tcp.swap(id, child);
        self.tcp[id].role = Role::Listening;
        self.tcp[id].port = port;
        self.tcp[child].role = Role::Stream;
        Ok(child)
    }

    fn connect(&mut self, id: usize, ip: Ipv4Addr, port: u16) -> Result<()> {
        if self.tcp[id].role != Role::Open
            || port == 0
            || ip.is_unspecified()
            || ip.is_multicast()
            || ip.is_broadcast()
        {
            return Err(Error::Invalid);
        }
        self.config.ok_or(Error::Offline)?;
        if self.tcp[id].port == 0 {
            loop {
                self.ephemeral = self.ephemeral.wrapping_add(1) | 0xc000;
                if !self.port_busy(self.ephemeral) {
                    break;
                }
            }
            self.tcp[id].port = self.ephemeral;
        }
        let slot = &mut self.tcp[id];
        self.sockets
            .get_mut::<tcp::Socket>(slot.handle)
            .connect(self.interface.context(), (ip, port), slot.port)
            .map_err(|_| Error::Invalid)?;
        slot.role = Role::Connecting(now_ms() + 10_000);
        Ok(())
    }

    fn connected(&mut self, id: usize) -> Result<()> {
        let Role::Connecting(deadline) = self.tcp[id].role else {
            return Err(Error::Invalid);
        };
        match self.socket(id).state() {
            tcp::State::Established | tcp::State::CloseWait => {
                self.tcp[id].role = Role::Stream;
                Ok(())
            }
            tcp::State::Closed => {
                self.tcp[id].role = Role::Open;
                Err(Error::Refused)
            }
            _ if now_ms() >= deadline => {
                self.socket(id).abort();
                self.tcp[id].role = Role::Open;
                Err(Error::Timeout)
            }
            _ => Err(Error::WouldBlock),
        }
    }

    fn read(&mut self, id: usize, data: &mut [u8]) -> Result<usize> {
        if self.tcp[id].role != Role::Stream {
            return Err(Error::Invalid);
        }
        let socket = self.socket(id);
        // A reset must not look like a clean EOF for close-delimited HTTP.
        if socket.state() == tcp::State::Closed && !socket.can_recv() {
            return Err(Error::BrokenPipe);
        }
        if data.is_empty() || !socket.may_recv() {
            return Ok(0);
        }
        if !socket.can_recv() {
            return Err(Error::WouldBlock);
        }
        socket.recv_slice(data).map_err(|_| Error::BrokenPipe)
    }

    fn write(&mut self, id: usize, data: &[u8]) -> Result<usize> {
        if self.tcp[id].role != Role::Stream {
            return Err(Error::Invalid);
        }
        let socket = self.socket(id);
        if !socket.may_send() {
            return Err(Error::BrokenPipe);
        }
        if !socket.can_send() {
            return Err(Error::WouldBlock);
        }
        socket.send_slice(data).map_err(|_| Error::BrokenPipe)
    }

    fn close(&mut self, id: usize) {
        let socket = self.socket(id);
        socket.close();
        // Keep queued writes until FIN is acknowledged, with a bounded wait
        // for peers that disappeared or left their half of the stream open.
        self.tcp[id].role = if socket.is_open() {
            Role::Closing(now_ms() + 10_000)
        } else {
            Role::Free
        };
    }

    fn cancel_lookups(&mut self) {
        for query in self.lookups.iter_mut().filter_map(Option::take) {
            self.sockets
                .get_mut::<dns::Socket>(self.dns)
                .cancel_query(query.handle);
        }
    }

    fn start_lookup(&mut self, host: &str, server: Ipv4Addr) -> Result<u64> {
        self.config.ok_or(Error::Offline)?;
        let slot = self
            .lookups
            .iter_mut()
            .find(|q| q.is_none())
            .ok_or(Error::Full)?;
        let socket = self.sockets.get_mut::<dns::Socket>(self.dns);
        socket.update_servers(&[IpAddress::Ipv4(server)]);
        let handle = socket
            .start_query(self.interface.context(), host, DnsQueryType::A)
            .map_err(|_| Error::Invalid)?;
        self.next_ticket = self.next_ticket.wrapping_add(1);
        *slot = Some(Lookup {
            ticket: self.next_ticket,
            handle,
            deadline: now_ms() + 8_000,
        });
        Ok(self.next_ticket)
    }

    fn lookup_result(&mut self, ticket: u64) -> Result<Ipv4Addr> {
        let slot = self
            .lookups
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|q| q.ticket == ticket))
            .ok_or(Error::Timeout)?;
        let handle = slot.as_ref().unwrap().handle;
        let result = self
            .sockets
            .get_mut::<dns::Socket>(self.dns)
            .get_query_result(handle);
        if matches!(result, Err(dns::GetQueryResultError::Pending)) {
            return Err(Error::WouldBlock);
        }
        // smoltcp releases the handle on both success and failure.
        *slot = None;
        match result.ok().and_then(|addresses| addresses.first().copied()) {
            Some(IpAddress::Ipv4(ip)) => Ok(ip),
            None => Err(Error::DnsFailed),
        }
    }

    fn echo(&mut self, ip: Ipv4Addr) -> Result<u16> {
        self.config.ok_or(Error::Offline)?;
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
            return Err(Error::Invalid);
        }
        let sent = now_ms();
        if self.pending.as_ref().is_some_and(|p| sent - p.sent < 2000) {
            return Err(Error::WouldBlock);
        }
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        let data = sent.to_be_bytes();
        let request = Icmpv4Repr::EchoRequest {
            ident: ECHO_ID,
            seq_no: sequence,
            data: &data,
        };
        let buffer = self
            .sockets
            .get_mut::<icmp::Socket>(self.icmp)
            .send(request.buffer_len(), ip.into())
            .map_err(|_| Error::WouldBlock)?;
        request.emit(
            &mut Icmpv4Packet::new_unchecked(buffer),
            &phy::ChecksumCapabilities::default(),
        );
        self.pending = Some(Echo {
            sequence,
            peer: ip,
            sent,
            elapsed: None,
        });
        Ok(sequence)
    }

    fn echo_reply(&mut self, sequence: u16) -> Result<u64> {
        let probe = self
            .pending
            .as_ref()
            .filter(|p| p.sequence == sequence)
            .ok_or(Error::Timeout)?;
        let elapsed = probe.elapsed.ok_or(Error::WouldBlock)?;
        self.pending = None;
        Ok(elapsed)
    }
}
