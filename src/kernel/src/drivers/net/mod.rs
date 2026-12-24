use crate::{serial_println, sync::Mutex};
use alloc::string::String;
use core::fmt::Write;

pub mod rtl8168;
pub mod virtio;

#[derive(Clone, Copy)]
enum Probe {
    Unprobed,
    Missing,
    Virtio,
    VirtioFailed,
    Realtek(Option<rtl8168::Error>),
    ServiceFailed,
}

static PROBE: Mutex<Probe> = Mutex::new(Probe::Unprobed);

/// Keep diagnostics accessible before DHCP succeeds, including on machines
/// with no serial console. Never touch live NIC registers from a syscall.
pub(crate) fn status() -> String {
    let probe = *PROBE.lock();
    let mut report = String::from("Net: ");
    match probe {
        Probe::Missing => report.push_str("no supported NIC"),
        Probe::VirtioFailed => report.push_str("VirtIO initialization failed"),
        Probe::ServiceFailed => report.push_str("service failed to start"),
        Probe::Realtek(error) => {
            let d = rtl8168::diagnostics();
            let _ = write!(report, "RTL8168 rev={:02x} XID={:03x} ", d.revision, d.xid);
            if let Some(error) = error {
                let _ = write!(report, "init failed ({error:?})");
            } else {
                let _ = write!(
                    report,
                    "{} PHY={:02x} TX={}/{} RX={} drop={}",
                    crate::net::link_status(),
                    d.phy,
                    d.completed,
                    d.sent,
                    d.received,
                    d.dropped
                );
            }
        }
        Probe::Virtio | Probe::Unprobed => {
            if matches!(probe, Probe::Virtio) {
                report.push_str("VirtIO ");
            }
            report.push_str(crate::net::link_status());
        }
    }
    report.push('\n');
    crate::net::append_dhcp_status(&mut report);
    if matches!(probe, Probe::Realtek(_)) {
        let d = rtl8168::diagnostics();
        if let Some(check) = d.loopback {
            let _ = writeln!(
                report,
                "Loopback {}/{} {} rx-resets={}",
                check.matched,
                rtl8168::TEST_FRAMES,
                check.result,
                d.recoveries
            );
        }
        if let Some(error) = d.recovery_error {
            let _ = writeln!(report, "RX restart failed ({error:?})");
            return report;
        }
        if matches!(probe, Probe::Realtek(Some(_))) {
            return report;
        }
        let _ = writeln!(
            report,
            "MAC tx-ok={} tx-err={} rx-ok={} rx-err={} overflow={}",
            d.tx_ok, d.tx_error, d.rx_ok, d.rx_error, d.overflow
        );
        let _ = write!(
            report,
            "Ring wraps={} bad-addr={} empty={} untouched={} late={} gaps={} ipv6={}",
            d.wraps, d.bad_addr, d.empty, d.untouched, d.late, d.gaps, d.ipv6
        );
        if let Some(kind) = d.other_type {
            let _ = write!(report, " other={kind:04x}");
        }
        report.push('\n');
        if let Some(ms) = d.first_link_ms
            && crate::net::ipv4_config().is_some()
        {
            let _ = write!(
                report,
                "NIC start to link={ms}ms recovery={}ms",
                d.recovery_ms
            );
            if let Some(outage) = d.last_outage_ms {
                let _ = write!(report, " last-down={outage}ms");
            }
            report.push('\n');
        }
    }
    report
}

/// LeafOS currently runs one interface. Keep the existing QEMU preference.
pub fn start() {
    let task = match virtio::initialize() {
        Ok(Some(nic)) => {
            *PROBE.lock() = Probe::Virtio;
            crate::net::start(nic)
        }
        result => {
            if let Err(ref error) = result {
                serial_println!("[WARN] VirtIO network initialization failed: {:?}", error);
            }
            match rtl8168::initialize() {
                Ok(Some(nic)) => {
                    *PROBE.lock() = Probe::Realtek(None);
                    crate::net::start(nic)
                }
                Ok(None) => {
                    *PROBE.lock() = if result.is_err() {
                        Probe::VirtioFailed
                    } else {
                        Probe::Missing
                    };
                    serial_println!("[NET] No supported NIC, continuing offline");
                    return;
                }
                Err(error) => {
                    *PROBE.lock() = Probe::Realtek(Some(error));
                    serial_println!("[WARN] RTL8168 initialization failed: {:?}", error);
                    return;
                }
            }
        }
    };
    match task {
        Ok(task) => {
            serial_println!("[NET] Started network service task {}", task.get());
        }
        Err(error) => {
            *PROBE.lock() = Probe::ServiceFailed;
            serial_println!("[WARN] Network service unavailable: {:?}", error);
        }
    }
}
