//! Wire compatibility and observations for smoltcp's DHCP client. The
//! socket still owns retries, validation, lease selection and renewal.
use crate::devices::net::MAX_FRAME_SIZE;
use crate::net::DhcpProgress;
use smoltcp::wire::{
    DHCP_CLIENT_PORT, DHCP_SERVER_PORT, DhcpFlags, DhcpMessageType, DhcpPacket, DhcpRepr,
    ETHERNET_HEADER_LEN, EthernetAddress, EthernetFrame, EthernetProtocol, IpProtocol, Ipv4Packet,
    UDP_HEADER_LEN, UdpPacket,
};

const BOOTP_MIN: usize = 300; // RFC 1542 section 2.1, excluding the UDP header.

fn datagram(frame: &[u8]) -> Option<(Ipv4Packet<&[u8]>, UdpPacket<&[u8]>)> {
    let eth = EthernetFrame::new_checked(frame).ok()?;
    if eth.ethertype() != EthernetProtocol::Ipv4 {
        return None;
    }
    let ip = Ipv4Packet::new_checked(eth.payload()).ok()?;
    if ip.version() != 4
        || ip.next_header() != IpProtocol::Udp
        || ip.frag_offset() != 0
        || ip.more_frags()
    {
        return None;
    }
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    Some((ip, udp))
}

pub(super) struct Message {
    mac: EthernetAddress,
    xid: u32,
    kind: DhcpMessageType,
    secs: u16,
}

/// smoltcp 0.14 emits short messages with the broadcast flag clear and
/// doesn't expose either setting. Adjust only initial DHCP client traffic.
pub(super) fn prepare(
    frame: &mut [u8; MAX_FRAME_SIZE],
    len: usize,
    exchange: &Exchange,
) -> (usize, Option<Message>) {
    let Some((ip, udp)) = datagram(&frame[..len]) else {
        return (len, None);
    };
    if udp.src_port() != DHCP_CLIENT_PORT
        || udp.dst_port() != DHCP_SERVER_PORT
        || usize::from(udp.len()) != ip.payload().len()
        || !ip.src_addr().is_unspecified()
        || !ip.dst_addr().is_broadcast()
    {
        return (len, None);
    }
    let Ok(packet) = DhcpPacket::new_checked(udp.payload()) else {
        return (len, None);
    };
    let Ok(repr) = DhcpRepr::parse(&packet) else {
        return (len, None);
    };
    if !matches!(
        repr.message_type,
        DhcpMessageType::Discover | DhcpMessageType::Request
    ) || !repr.client_ip.is_unspecified()
    {
        return (len, None);
    }
    // Initial REQUESTs must carry the same secs as the corresponding
    // DISCOVER so that relays make the same forwarding decision.
    let secs = if repr.message_type == DhcpMessageType::Discover {
        exchange.elapsed(super::now_ms())
    } else {
        exchange.active.as_ref().map_or(0, |m| m.secs)
    };
    let message = Message {
        mac: repr.client_hardware_address,
        xid: repr.transaction_id,
        kind: repr.message_type,
        secs,
    };
    let udp_len = UDP_HEADER_LEN + udp.payload().len().max(BOOTP_MIN);
    let ip_len = usize::from(ip.header_len()) + udp_len;
    let wire_len = ETHERNET_HEADER_LEN + ip_len;
    // Pad after END, inside both length fields. Extra Ethernet padding
    // alone is invisible to BOOTP relays.
    let end = ETHERNET_HEADER_LEN + usize::from(ip.total_len());
    frame[end..wire_len].fill(0);
    let mut ip = Ipv4Packet::new_unchecked(&mut frame[ETHERNET_HEADER_LEN..wire_len]);
    ip.set_total_len(ip_len as u16);
    ip.fill_checksum();
    let src = ip.src_addr().into();
    let dst = ip.dst_addr().into();
    let mut udp = UdpPacket::new_unchecked(ip.payload_mut());
    udp.set_len(udp_len as u16);
    let mut packet = DhcpPacket::new_unchecked(udp.payload_mut());
    // Ask for broadcast delivery until the interface owns an IPv4 address
    // (RFC 2131 section 4.1).
    packet.set_flags(DhcpFlags::BROADCAST);
    // Relays may defer forwarding until the client has been trying for
    // several seconds (RFC 1542 section 5.2). smoltcp emits zero on retries.
    packet.set_secs(secs);
    udp.fill_checksum(&src, &dst);
    (wire_len, Some(message))
}

#[derive(Default)]
pub(super) struct Exchange {
    active: Option<Message>,
    started_ms: Option<i64>,
    last_discover_ms: i64,
    retry_on_traffic: bool,
    pub progress: DhcpProgress,
}

impl Exchange {
    // Keep acquisition timing for ip after the lease is installed. Renewals
    // have no initial Discover and must leave this measurement unchanged.
    pub fn bound(&mut self, now: i64) {
        if let Some(start) = self.started_ms.take() {
            self.progress.bound_ms = Some(now.saturating_sub(start).max(0) as u64);
        }
        self.active = None;
    }

    pub fn elapsed(&self, now: i64) -> u16 {
        let start = self.started_ms.unwrap_or(now);
        (now.saturating_sub(start) / 1000).clamp(0, i64::from(u16::MAX)) as u16
    }

    pub fn sent(&mut self, message: Message) {
        let now = super::now_ms();
        let count = match message.kind {
            DhcpMessageType::Discover => {
                self.last_discover_ms = now;
                &mut self.progress.discover
            }
            DhcpMessageType::Request => &mut self.progress.request,
            _ => return,
        };
        *count = count.saturating_add(1);
        self.started_ms.get_or_insert(now);
        self.retry_on_traffic = false;
        self.active = Some(message);
    }

    // A previously silent LAN has started delivering traffic. Advance one
    // pending Discover, leaving at least the initial jittered interval since
    // the last transmission. Any DHCP reply in the same batch takes priority.
    pub fn take_early_retry(&mut self, now: i64, min_ms: u64) -> bool {
        if !self.retry_on_traffic
            || self.progress.replies != 0
            || self.progress.request != 0
            || now.saturating_sub(self.last_discover_ms) < min_ms as i64
        {
            return false;
        }
        self.retry_on_traffic = false;
        true
    }

    pub fn received(&mut self, frame: &[u8], now: i64) {
        let Some(active) = &self.active else { return };
        let elapsed_ms = now.saturating_sub(self.started_ms.unwrap_or(now)).max(0) as u64;
        let p = &mut self.progress;
        if p.first_rx_ms.is_none() {
            p.first_rx_ms = Some(elapsed_ms);
            // Only the first frame after two or more unanswered Discovers
            // can trigger this. Ordinary traffic cannot keep retriggering it.
            self.retry_on_traffic = p.discover >= 2
                && matches!(frame.get(12..14), Some([8, 6] | [8, 0]))
                && frame.get(6..12) != Some(&active.mac.0[..]);
        }
        match frame.get(12..14) {
            Some([8, 6]) => p.arp = p.arp.saturating_add(1),
            Some([8, 0]) => p.ipv4 = p.ipv4.saturating_add(1),
            Some([0x81, 0] | [0x88, 0xa8]) => p.vlan = p.vlan.saturating_add(1),
            _ => {}
        }
        let Some((ip, udp)) = datagram(frame) else {
            return;
        };
        if udp.src_port() != DHCP_SERVER_PORT || udp.dst_port() != DHCP_CLIENT_PORT {
            return;
        }
        p.replies = p.replies.saturating_add(1);
        let Ok(packet) = DhcpPacket::new_checked(udp.payload()) else {
            return;
        };
        // A shared LAN can have unrelated clients broadcasting simultaneously.
        if packet.client_hardware_address() != active.mac {
            p.other_client = p.other_client.saturating_add(1);
            return;
        }
        if packet.transaction_id() != active.xid {
            p.issue = Some("old xid");
            return;
        }
        if !ip.verify_checksum()
            || (udp.checksum() != 0
                && !udp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()))
        {
            p.issue = Some("checksum");
            return;
        }
        let Ok(reply) = DhcpRepr::parse(&packet) else {
            p.issue = Some("bad reply");
            return;
        };
        let count = match reply.message_type {
            DhcpMessageType::Offer => {
                if reply.server_identifier.is_some() {
                    p.first_offer_ms.get_or_insert(elapsed_ms);
                }
                &mut p.offer
            }
            DhcpMessageType::Ack => &mut p.ack,
            DhcpMessageType::Nak => &mut p.nak,
            _ => return,
        };
        *count = count.saturating_add(1);
        p.issue = if reply.server_identifier.is_none() {
            Some("no server id")
        } else if reply.message_type == DhcpMessageType::Ack && reply.subnet_mask.is_none() {
            Some("no mask")
        } else {
            None
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A compact Ethernet/IPv4/UDP fixture. Keep nonzero tail bytes to
    // detect accidentally exposing uninitialized padding to the wire.
    fn discover(frame: &mut [u8; MAX_FRAME_SIZE]) -> usize {
        let len = 42 + 244;
        frame[..len].fill(0);
        frame[12..15].copy_from_slice(&[8, 0, 0x45]);
        frame[16..18].copy_from_slice(&((len - 14) as u16).to_be_bytes());
        frame[23] = 17;
        frame[30..34].fill(255);
        frame[34..38].copy_from_slice(&[0, 68, 0, 67]);
        frame[38..40].copy_from_slice(&((len - 34) as u16).to_be_bytes());
        frame[42..50].copy_from_slice(&[1, 1, 6, 0, 1, 2, 3, 4]);
        frame[70..76].copy_from_slice(&[2, 1, 2, 3, 4, 5]);
        frame[278..len].copy_from_slice(&[99, 130, 83, 99, 53, 1, 1, 255]);
        len
    }

    #[test_case]
    fn dhcp_padding_and_broadcast_preserve_checksums_and_skip_renewals() {
        let mut frame = [0xaa; MAX_FRAME_SIZE];
        let len = discover(&mut frame);
        let mut exchange = Exchange::default();
        exchange.started_ms = Some(crate::net::now_ms() - 10_000);
        let (padded, msg) = prepare(&mut frame, len, &exchange);
        assert_eq!(msg.unwrap().xid, 0x01020304);
        assert_eq!(padded, 342);
        assert!(frame[len..padded].iter().all(|b| *b == 0));
        let (ip, udp) = datagram(&frame[..padded]).unwrap();
        assert!(ip.verify_checksum());
        assert!(udp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
        assert_eq!(udp.payload().len(), BOOTP_MIN);
        assert_eq!(&udp.payload()[8..10], &[0, 10]);
        assert_eq!(&udp.payload()[10..12], &[128, 0]);

        let len = discover(&mut frame);
        frame[284] = 3; // REQUEST with assigned IP and ciaddr
        frame[26..30].copy_from_slice(&[10, 0, 2, 15]);
        frame[54..58].copy_from_slice(&[10, 0, 2, 15]);
        let before = frame;
        assert!(prepare(&mut frame, len, &exchange).1.is_none());
        assert_eq!(&frame[..], &before[..]);
    }

    #[test_case]
    fn late_lan_traffic_can_advance_only_one_discovery() {
        let mut frame = [0; MAX_FRAME_SIZE];
        let len = discover(&mut frame);
        let mut exchange = Exchange::default();
        let (len, msg) = prepare(&mut frame, len, &exchange);
        exchange.sent(msg.unwrap());
        let start = exchange.started_ms.unwrap();
        exchange.progress.discover = 4;
        exchange.last_discover_ms = start + 8100;
        let mut arp = [0; 42];
        arp[6..14].copy_from_slice(&[2, 0, 0, 0, 0, 1, 8, 6]);
        assert!(!exchange.take_early_retry(start + 10590, 1620));
        exchange.received(&arp, start + 10600);
        assert!(exchange.take_early_retry(start + 10610, 1620));
        exchange.received(&arp, start + 10620);
        assert!(!exchange.take_early_retry(start + 12620, 1620));

        // A normal retry wins if it was sent in the same poll.
        let mut other = Exchange::default();
        for _ in 0..2 {
            other.sent(prepare(&mut frame, len, &other).1.unwrap());
        }
        let last = other.last_discover_ms;
        other.received(&arp, last + 100);
        assert!(!other.take_early_retry(last + 1500, 1620));
        other.sent(prepare(&mut frame, len, &other).1.unwrap());
        assert!(!other.take_early_retry(last + 3000, 1620));
    }

    #[test_case]
    fn dhcp_diagnostics_only_count_matching_replies() {
        let mut frame = [0; MAX_FRAME_SIZE];
        let len = discover(&mut frame);
        let mut exchange = Exchange::default();
        let (len, msg) = prepare(&mut frame, len, &exchange);
        exchange.sent(msg.unwrap());
        exchange.sent(prepare(&mut frame, len, &exchange).1.unwrap());
        let start = exchange.started_ms.unwrap();
        assert_eq!(exchange.elapsed(start + 10_099), 10);
        assert_eq!(exchange.elapsed(start + 80_000_000), u16::MAX);
        frame[34..38].copy_from_slice(&[0, 67, 0, 68]);
        frame[40..42].fill(0); // UDP checksum omitted, legal on IPv4
        frame[42] = 2;
        frame[284] = 2; // OFFER
        frame[285..292].copy_from_slice(&[54, 4, 10, 0, 2, 2, 255]);
        frame[75] ^= 1;
        exchange.received(&frame[..len], start + 300);
        assert_eq!(exchange.progress.first_rx_ms, Some(300));
        assert_eq!(exchange.progress.offer, 0);
        frame[75] ^= 1;
        frame[46] ^= 1;
        exchange.received(&frame[..len], start + 1000);
        assert_eq!(exchange.progress.issue, Some("old xid"));
        assert_eq!(exchange.progress.first_offer_ms, None);
        frame[46] ^= 1;
        exchange.received(&frame[..len], start + 8050);
        assert_eq!(exchange.progress.offer, 1);
        assert!(!exchange.take_early_retry(start + 8060, 1500));
        assert_eq!(exchange.progress.issue, None);
        frame[284] = 5; // ACK without a subnet mask
        exchange.received(&frame[..len], start + 8100);
        assert_eq!(exchange.progress.ack, 1);
        assert_eq!(exchange.progress.issue, Some("no mask"));
        assert_eq!(exchange.progress.replies, 4);
        assert_eq!(exchange.progress.other_client, 1);
        assert_eq!(exchange.progress.ipv4, 4);
        exchange.bound(start + 10_250);
        exchange.bound(start + 60_000);
        exchange.received(&frame[..len], start + 60_100);
        assert_eq!(exchange.progress.bound_ms, Some(10_250));
        assert_eq!(exchange.progress.first_rx_ms, Some(300));
        assert_eq!(exchange.progress.first_offer_ms, Some(8050));
        assert_eq!(exchange.progress.discover, 2);
        assert_eq!(exchange.progress.replies, 4);
    }
}
