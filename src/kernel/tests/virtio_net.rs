//! QEMU user networking smoke test. Exercise both rings beyond their capacity.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use kernel::boot_info::BootInfo;
use kernel::devices::net::{LinkKind, MAX_FRAME_SIZE, NetDevice, TransmitError};
use kernel::{QemuExitCode, drivers, mm, net, scheduler, serial_println, timer};

// Exercise the same carrier changes reported by a physical NIC while keeping
// QEMU's real DHCP server and VirtIO packet path.
static CARRIER: AtomicBool = AtomicBool::new(true);
// Simulate a delayed Offer through three full retry intervals. Release all
// Offers together to check stale transaction handling. Then hold the ACK
// until Ring 3 has inspected the intermediate state.
static DHCP_SENT: AtomicUsize = AtomicUsize::new(0);
static RELEASED: AtomicUsize = AtomicUsize::new(0);
static RECOVER_AFTER: AtomicUsize = AtomicUsize::new(usize::MAX);
static HOLD_UNTIL: AtomicUsize = AtomicUsize::new(0);
static RELEASE_ARP: AtomicBool = AtomicBool::new(false);
struct TestLink(drivers::net::virtio::VirtioNet, [u8; 42], Option<[u8; 87]>);

// Intercept only DNS in the test NIC. No public DNS or Internet access is
// needed. Echo the transaction and question, mapping leafos.test to the host.
fn dns_reply(query: &[u8]) -> [u8; 87] {
    assert_eq!(&query[30..34], &[1, 1, 1, 1]);
    assert_eq!(&query[54..], b"\x06leafos\x04test\0\0\x01\0\x01");
    let mut reply = [0; 87];
    reply[..71].copy_from_slice(query);
    for (first, second, width) in [(0, 6, 6), (26, 30, 4), (34, 36, 2)] {
        for i in 0..width {
            reply.swap(first + i, second + i);
        }
    }
    reply[16..18].copy_from_slice(&73u16.to_be_bytes());
    reply[24..26].fill(0);
    let mut sum = reply[14..34]
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]) as u32)
        .sum::<u32>();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    reply[24..26].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    reply[38..40].copy_from_slice(&53u16.to_be_bytes());
    reply[40..42].fill(0); // Optional UDP checksum on IPv4.
    reply[44..46].copy_from_slice(&[0x81, 0x80]);
    reply[48..50].copy_from_slice(&1u16.to_be_bytes());
    reply[71..].copy_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 2, 2]);
    reply
}

impl NetDevice for TestLink {
    fn rx_recovery_pending(&self) -> bool {
        DHCP_SENT.load(Ordering::Acquire) >= RECOVER_AFTER.load(Ordering::Acquire)
    }

    fn recover_rx(&mut self) {
        assert_eq!(net::ipv4_config(), None);
        // A hardware reset can sleep and must run outside the stack lock.
        timer::sleep_ticks(1);
        RECOVER_AFTER.store(usize::MAX, Ordering::Release);
    }

    fn link_up(&mut self) -> bool {
        CARRIER.load(Ordering::Acquire) && self.0.link_up()
    }

    fn mac_address(&self) -> [u8; 6] {
        self.0.mac_address()
    }

    fn receive(&mut self, out: &mut [u8; MAX_FRAME_SIZE]) -> Option<usize> {
        if let Some(reply) = self.2.take() {
            out[..reply.len()].copy_from_slice(&reply);
            return Some(reply.len());
        }
        if RELEASE_ARP.swap(false, Ordering::AcqRel) {
            out[..42].copy_from_slice(&self.1);
            return Some(42);
        }
        if DHCP_SENT.load(Ordering::Acquire) < HOLD_UNTIL.load(Ordering::Acquire) {
            return None;
        }
        let allowed = RELEASED.load(Ordering::Acquire);
        if self.rx_recovery_pending()
            || (allowed < 5 && DHCP_SENT.load(Ordering::Acquire) > allowed)
        {
            return None;
        }
        self.0.receive(out)
    }

    fn can_transmit(&mut self) -> bool {
        self.0.can_transmit()
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), TransmitError> {
        if frame.len() >= 42
            && frame[12..15] == [8, 0, 0x45]
            && frame[23] == 17
            && frame[36..38] == [0, 53]
        {
            self.2 = Some(dns_reply(frame));
            return Ok(());
        }
        // Emitted DHCP packets have a 14-byte Ethernet and 20-byte IPv4 header.
        let dhcp = frame.len() >= 42
            && frame[12..15] == [8, 0, 0x45]
            && frame[23] == 17
            && frame[34..38] == [0, 68, 0, 67];
        if dhcp {
            assert!(frame.len() >= 342);
            assert_eq!(
                u16::from_be_bytes([frame[16], frame[17]]) as usize,
                frame.len() - 14
            );
            assert_eq!(
                u16::from_be_bytes([frame[38], frame[39]]) as usize,
                frame.len() - 34
            );
            assert_eq!(&frame[52..54], &[0x80, 0]);
            let secs = u16::from_be_bytes([frame[50], frame[51]]);
            match DHCP_SENT.load(Ordering::Acquire) {
                0 => assert_eq!(secs, 0),
                1 => assert_eq!(secs, 1, "first DHCP retry"),
                2 => assert!((4..=5).contains(&secs), "second DHCP retry at {secs}s"),
                3 | 4 => assert!((7..=8).contains(&secs), "DHCP elapsed time was {secs}s"),
                _ => {}
            }
        }
        self.0.transmit(frame)?;
        if dhcp {
            DHCP_SENT.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text._start")]
pub extern "C" fn _start(info: *const BootInfo) -> ! {
    let info = unsafe { BootInfo::from_ptr(info) }.expect("valid boot info");
    unsafe { mm::initialize(info) }.expect("physical memory");
    unsafe { kernel::fs::initialize(info) }.expect("network app initrd");
    drivers::acpi::initialize(info.acpi_rsdp, info.physical_memory_offset);
    unsafe { mm::heap::initialize() }.expect("heap");
    kernel::init();
    if option_env!("LEAFOS_TEST_DOWNLOAD").is_some() {
        drivers::storage::ata::register();
        kernel::fs::ext2::initialize().expect("writable test disk");
    }
    let mut nic = drivers::net::virtio::initialize()
        .expect("modern PCI transport")
        .expect("virtio-net-pci");
    let mac = nic.mac_address();
    assert_eq!(nic.transmit(&[]), Err(TransmitError::InvalidLength));
    assert_eq!(
        nic.transmit(&[0; MAX_FRAME_SIZE + 1]),
        Err(TransmitError::InvalidLength)
    );

    // Ask the default QEMU gateway (10.0.2.2) for its Ethernet address.
    let mut request = [0; 60];
    request[..6].fill(0xff);
    request[6..12].copy_from_slice(&mac);
    request[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    request[22..28].copy_from_slice(&mac);
    request[28..32].copy_from_slice(&[10, 0, 2, 15]);
    request[38..42].copy_from_slice(&[10, 0, 2, 2]);
    let mut reply = [0; MAX_FRAME_SIZE];
    for sequence in 0..65 {
        nic.transmit(&request).expect("transmit ARP request");
        let start = timer::ticks();
        loop {
            if let Some(len) = nic.receive(&mut reply)
                && len >= 42
                && reply[12..14] == [8, 6]
                && reply[20..22] == [0, 2]
                && reply[28..32] == [10, 0, 2, 2]
                && reply[32..38] == mac
            {
                break;
            }
            assert!(
                timer::ticks() - start < 3 * timer::TICKS_PER_SECOND,
                "ARP timeout at {}",
                sequence
            );
            timer::sleep_ticks(1);
        }
    }
    serial_println!("[NET] 65 ARP exchanges passed");
    let gateway_arp = reply[..42].try_into().unwrap();
    net::start(TestLink(nic, gateway_arp, None)).expect("start detached network task");
    scheduler::spawn("check-dhcp", check_dhcp).expect("schedule DHCP check");
    scheduler::run_tasks().expect("run scheduler");
    panic!("scheduler returned before DHCP completed");
}

fn wait_for_lease() -> net::Ipv4Config {
    let start = timer::ticks();
    loop {
        if let Some(config) = net::ipv4_config() {
            return config;
        }
        assert!(
            timer::ticks() - start < 10 * timer::TICKS_PER_SECOND,
            "DHCP timeout"
        );
        timer::sleep_ticks(1);
    }
}

fn run_offline_ip() {
    let task = kernel::user_program::launch_with_arguments("apps/ip.app", &[])
        .expect("launch ip without a lease");
    let (_, status) = scheduler::wait_for_child(Some(task)).expect("reap offline ip");
    assert_eq!(status, Some(1));
}

fn check_dhcp() {
    for step in [4, 5] {
        let start = timer::ticks();
        while DHCP_SENT.load(Ordering::Acquire) < step {
            assert!(
                timer::ticks() - start < 14 * timer::TICKS_PER_SECOND,
                "DHCP step timeout"
            );
            timer::sleep_ticks(1);
        }
        timer::sleep_ticks(1);
        assert_eq!(net::routed_link(), None);
        run_offline_ip();
        RELEASED.store(step, Ordering::Release);
    }
    let config = wait_for_lease();
    assert_eq!(net::routed_link(), Some(LinkKind::Ethernet));
    assert_eq!(config.address.octets(), [10, 0, 2, 15]);
    assert_eq!(config.prefix_len, 24);
    assert_eq!(config.gateway.unwrap().octets(), [10, 0, 2, 2]);
    assert_eq!(config.dns.unwrap().octets(), [10, 0, 2, 3]);
    serial_println!("[NET] Detached service DHCP passed");
    run_app("apps/ip.app", &[]);
    // A restart request must be ignored once a lease is bound.
    let sent = DHCP_SENT.load(Ordering::Acquire);
    RECOVER_AFTER.store(sent, Ordering::Release);
    timer::sleep_ticks(5);
    assert_eq!(RECOVER_AFTER.load(Ordering::Acquire), sent);
    assert_eq!(net::ipv4_config(), Some(config));
    CARRIER.store(false, Ordering::Release);
    let start = timer::ticks();
    while net::ipv4_config().is_some() {
        assert!(
            timer::ticks() - start < timer::TICKS_PER_SECOND,
            "lease remained after link loss"
        );
        timer::sleep_ticks(1);
    }
    assert_eq!(net::routed_link(), None);
    run_offline_ip();
    // Stall RX after the first Discover. The service must reset the DHCP
    // transaction and immediately issue another Discover before the retry.
    RECOVER_AFTER.store(sent + 1, Ordering::Release);
    let restart = timer::ticks();
    CARRIER.store(true, Ordering::Release);
    assert_eq!(wait_for_lease(), config);
    assert_eq!(RECOVER_AFTER.load(Ordering::Acquire), usize::MAX);
    assert!(DHCP_SENT.load(Ordering::Acquire) >= sent + 3);
    assert!(timer::ticks() - restart < 3 * timer::TICKS_PER_SECOND);
    assert_eq!(net::routed_link(), Some(LinkKind::Ethernet));
    serial_println!("[NET] RX recovery restarted DHCP and preserved bound leases");
    serial_println!("[NET] DHCP recovered after simulated cable reconnect");
    let before = DHCP_SENT.load(Ordering::Acquire);
    run_app("apps/ip.app", &["static", "10.0.2.15/24", "10.0.2.2"]);
    assert_eq!(net::routed_link(), Some(LinkKind::Ethernet));
    assert_eq!(net::ipv4_config().unwrap().dns, None);
    run_app("apps/ip.app", &[]);
    run_app("apps/ping.app", &["10.0.2.2", "2"]);
    assert_eq!(DHCP_SENT.load(Ordering::Acquire), before);
    run_app("apps/ip.app", &["dhcp"]);
    assert_eq!(wait_for_lease(), config);
    assert!(DHCP_SENT.load(Ordering::Acquire) >= before + 2);
    serial_println!("[NET] Static IPv4 and DHCP restart passed");
    // Keep the link quiet until 2s after the second Discover, then replay
    // the gateway's ARP reply. The third Discover should go out before the
    // normal 3–3.5s timer, without losing the elapsed acquisition time.
    let before = DHCP_SENT.load(Ordering::Acquire);
    HOLD_UNTIL.store(before + 3, Ordering::Release);
    run_app("apps/ip.app", &["dhcp"]);
    let start = timer::ticks();
    while DHCP_SENT.load(Ordering::Acquire) < before + 2 {
        assert!(timer::ticks() - start < 3 * timer::TICKS_PER_SECOND);
        timer::sleep_ticks(1);
    }
    timer::sleep_ticks(2 * timer::TICKS_PER_SECOND);
    assert_eq!(DHCP_SENT.load(Ordering::Acquire), before + 2);
    let activity = timer::ticks();
    RELEASE_ARP.store(true, Ordering::Release);
    assert_eq!(wait_for_lease(), config);
    assert!(timer::ticks() - activity < timer::TICKS_PER_SECOND);
    assert_eq!(DHCP_SENT.load(Ordering::Acquire), before + 4);
    serial_println!("[NET] Late ARP advanced one pending DHCP Discover");
    for _ in 0..65 {
        net::ping(config.gateway.unwrap()).expect("ICMP echo through network service");
    }
    serial_println!("[NET] 65 ICMP echoes passed");
    for _ in 0..5 {
        assert_eq!(net::resolve("leafos.test"), Ok(config.gateway.unwrap()));
    }
    run_app("apps/ping.app", &["leafos.test", "1"]);
    serial_println!("[NET] DNS A lookup, slot reuse and Ring 3 ping passed");
    run_app("apps/ip.app", &[]);
    run_app("apps/ping.app", &["10.0.2.2", "2"]);
    check_exit_cleanup();
    if option_env!("LEAFOS_TEST_DOWNLOAD").is_some() {
        check_downloads();
    }
    // Optional host fixture. No external server or port forwarding is needed
    // for the ordinary QEMU DHCP, ARP and ICMP tests.
    if let Some(url) = option_env!("LEAFOS_TEST_HTTP_URL") {
        run_app("apps/fetch.app", &[url]);
        run_app("apps/nc.app", &["-l", "18081", "hello-from-LeafOS"]);
    }
    serial_println!("[NET] Ring 3 utilities passed");
    kernel::exit_qemu(QemuExitCode::Success);
    kernel::hlt_loop()
}

// Run tests/fixtures/fetch.js on the QEMU host and attach a snapshot of
// the ext2 disk as IDE index 1 when building with LEAFOS_TEST_DOWNLOAD=1.
fn check_downloads() {
    use kernel::fs::ext2;
    scheduler::set_current_credentials(1000, 0).unwrap();
    run_app("apps/config-test.app", &[]);
    scheduler::set_current_credentials(0, scheduler::CAP_ALL).unwrap();
    serial_println!("[TEST] uid 1000 protected writes denied");
    run_app("apps/settings.app", &["dns", "8.8.8.8"]);
    assert_eq!(ext2::read_file_vec("etc/dns.conf", 32).unwrap().unwrap(), b"8.8.8.8\n");
    run_app("apps/config-test.app", &["1.1.1.1"]);
    assert_eq!(ext2::read_file_vec("etc/dns.conf", 32).unwrap().unwrap(), b"1.1.1.1\n");
    serial_println!("[TEST] settings and shell DNS writes passed");
    const FILE: &str = "/home/user/Downloads/fetch-test.bin";
    run_app("apps/fetch.app", &["http://leafos.test:18085/raw"]);
    for (url, expected) in [
        ("http://leafos.test:18085/start", 0),
        ("http://leafos.test:18085/loop", 1),
        ("http://leafos.test:18085/secure", 1),
        ("http://leafos.test:18085/empty", 1),
        ("http://leafos.test:18085/length?q=1#fragment", 0),
        ("http://leafos.test:18085/short", 1),
        ("http://leafos.test:18085/short-chunk", 1),
        ("http://leafos.test:18085/encoded", 1),
        ("http://leafos.test:18085/missing", 1),
        ("http://leafos.test:18085/conflict", 1),
        ("http://leafos.test:18085/chunked", 0),
        ("http://leafos.test:18085/close", 0),
    ] {
        let task =
            kernel::user_program::launch_with_arguments("apps/fetch.app", &[url, "-o", "fetch-test.bin"])
                .expect("launch fetch");
        let (_, status) = scheduler::wait_for_child(Some(task)).expect("wait for fetch");
        assert_eq!(status, Some(expected), "fetch {}", url);
        let data = kernel::fs::ext2::read_file_vec(FILE, 10000)
            .unwrap()
            .unwrap();
        ext2::for_each_entry("var/tmp", |name, _, _| {
            assert!(!name.starts_with(".fetch-"), "orphan after {}", url);
        }).unwrap();
        assert_eq!(data.len(), 9001);
        assert!(data.iter().enumerate().all(|(i, b)| *b == i as u8));
    }
    // Replace the same destination across direct, single and double indirect
    // blocks. Replacing it again must release every block of the large file.
    run_app("apps/fetch.app", &["http://leafos.test:18085/photo", "-o", FILE]);
    let photo = include_bytes!("../../../tests/fixtures/odd-progressive.jpg");
    assert_eq!(ext2::read_file_vec(FILE, photo.len()).unwrap().unwrap(), photo);
    let before = ext2::free_block_count().unwrap();
    run_app("apps/fetch.app", &["http://leafos.test:18085/large", "-o", FILE]);
    let large = ext2::read_file_vec(FILE, 300 * 1024 + 17).unwrap().unwrap();
    assert_eq!(large.len(), 300 * 1024 + 17);
    assert!(large.iter().enumerate().all(|(i, b)| *b == (i * 37 + (i >> 8)) as u8));
    run_app("apps/fetch.app", &["http://leafos.test:18085/photo", "-o", FILE]);
    assert_eq!(ext2::read_file_vec(FILE, photo.len()).unwrap().unwrap(), photo);
    assert_eq!(ext2::free_block_count().unwrap(), before);
    ext2::for_each_entry("var/tmp", |name, _, _| assert!(!name.starts_with(".fetch-"))).unwrap();
    serial_println!("[NET] Ring 3 DNS and HTTP binary downloads passed");
    if let Some(url) = option_env!("LEAFOS_TEST_LAN_URL") {
        run_app("apps/fetch.app", &["-o", FILE, url]);
        let data = kernel::fs::ext2::read_file_vec(FILE, 65537)
            .unwrap()
            .unwrap();
        let mut crc = !0u32;
        for &byte in &data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ ((crc & 1).wrapping_neg() & 0xedb88320);
            }
        }
        serial_println!("[NET] LAN download {} bytes CRC32 {:08x}", data.len(), !crc);
        assert_eq!(data.len(), 65537);
        assert_eq!(!crc, 0x956c6348);
        assert!(
            data.iter()
                .enumerate()
                .all(|(i, b)| *b == (i * 37 + (i >> 8)) as u8)
        );
    }
}

fn check_exit_cleanup() {
    let task = kernel::user_program::launch_with_arguments("apps/nc.app", &["-l", "18083"])
        .expect("launch listening child");
    // Let nc enter its blocking accept syscall. The scheduler may already
    // have moved the child from Sleeping to Ready at the next timer tick.
    timer::sleep_ticks(5);
    let other = net::Socket::open().expect("second socket");
    let any = core::net::Ipv4Addr::UNSPECIFIED;
    assert_eq!(other.bind(any, 18083), Err(net::Error::InUse));
    scheduler::terminate_task(task, 137).expect("terminate waiting child");
    let (_, status) = scheduler::wait_for_child(Some(task)).expect("reap listener");
    assert_eq!(status, Some(137));
    other.bind(any, 18083).expect("task exit freed listener");
    serial_println!("[NET] Listener cleanup passed");
}

fn run_app(path: &str, args: &[&str]) {
    let task = kernel::user_program::launch_with_arguments(path, args).expect("launch network app");
    let (_, status) = scheduler::wait_for_child(Some(task)).expect("wait for network app");
    assert_eq!(status, Some(0), "{} failed", path);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}
