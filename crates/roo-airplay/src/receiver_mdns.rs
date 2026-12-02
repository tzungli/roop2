//! Pure-Rust RFC 6762 mDNS responder for advertising rooPlayer as an AirPlay 1 (RAOP) receiver
//! (`_raop._tcp.local.`) on Windows and macOS without requiring Apple Bonjour.

use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;

#[derive(Debug, Clone)]
pub struct RaopMdnsConfig {
    pub hw_addr_hex: String,
    pub friendly_name: String,
    pub host_label: String,
    pub port: u16,
    pub local_ip: Ipv4Addr,
    pub rsa_enabled: bool,
}

impl RaopMdnsConfig {
    pub fn instance_fqdn(&self) -> String {
        format!("{}@{}._raop._tcp.local", self.hw_addr_hex, self.friendly_name)
    }

    pub fn host_fqdn(&self) -> String {
        format!("{}.local", self.host_label)
    }
}

pub fn is_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

/// Detect the primary non-loopback IPv4 LAN address via UDP route probing,
/// skipping Tailscale CGNAT (`100.64.0.0/10`) unless no other interface is reachable.
pub fn detect_lan_ipv4() -> Ipv4Addr {
    let mut cgnat_fallback: Option<Ipv4Addr> = None;
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(SocketAddr::V4(addr)) = sock.local_addr() {
                    let ip = *addr.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        if !is_cgnat(ip) {
                            return ip;
                        }
                        if cgnat_fallback.is_none() {
                            cgnat_fallback = Some(ip);
                        }
                    }
                }
            }
        }
    }
    cgnat_fallback.unwrap_or(Ipv4Addr::new(127, 0, 0, 1))
}

fn write_dns_name(buf: &mut Vec<u8>, fqdn: &str) {
    for label in fqdn.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let len = bytes.len().min(63);
        buf.push(len as u8);
        buf.extend_from_slice(&bytes[..len]);
    }
    buf.push(0);
}

fn write_rr_header(buf: &mut Vec<u8>, name: &str, rtype: u16, rclass: u16, ttl: u32, rdata: &[u8]) {
    write_dns_name(buf, name);
    buf.extend_from_slice(&rtype.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    buf.extend_from_slice(rdata);
}

/// Build an mDNS response packet advertising `_raop._tcp.local.` PTR + SRV + TXT + A records.
/// Set `ttl = 0` to build a goodbye packet when shutting down the receiver.
pub fn build_raop_mdns_response(cfg: &RaopMdnsConfig, ttl: u32) -> Vec<u8> {
    let instance = cfg.instance_fqdn();
    let host = cfg.host_fqdn();

    let mut pkt = Vec::with_capacity(512);
    // Header: ID=0, Flags=0x8400 (QR=1, AA=1), QD=0, AN=4, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    // 1. PTR: _raop._tcp.local -> <MAC>@<Name>._raop._tcp.local
    let mut ptr_rdata = Vec::new();
    write_dns_name(&mut ptr_rdata, &instance);
    write_rr_header(&mut pkt, "_raop._tcp.local", 12, 0x0001, ttl, &ptr_rdata);

    // 2. SRV: <instance> -> priority=0, weight=0, port, target=<host>.local
    let mut srv_rdata = Vec::new();
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&cfg.port.to_be_bytes());
    write_dns_name(&mut srv_rdata, &host);
    write_rr_header(&mut pkt, &instance, 33, 0x8001, ttl, &srv_rdata);

    // 3. TXT: standard AirPlay 1 RAOP capabilities (16-bit / 44.1kHz PCM & ALAC, metadata)
    let et_entry = if cfg.rsa_enabled { "et=0,1" } else { "et=0" };
    let txt_entries = [
        "txtvers=1",
        "ch=2",
        "cn=0,1",
        et_entry,
        "md=0,1,2",
        "pw=false",
        "sr=44100",
        "ss=16",
        "tp=UDP",
        "vs=130.14",
        "am=rooPlayer1,1",
        "da=true",
        "vn=65537",
    ];
    let mut txt_rdata = Vec::new();
    for entry in txt_entries {
        let b = entry.as_bytes();
        txt_rdata.push(b.len() as u8);
        txt_rdata.extend_from_slice(b);
    }
    write_rr_header(&mut pkt, &instance, 16, 0x8001, ttl, &txt_rdata);

    // 4. A: <host>.local -> IPv4
    write_rr_header(&mut pkt, &host, 1, 0x8001, ttl, &cfg.local_ip.octets());

    pkt
}

/// Lightweight check whether an incoming mDNS query packet asks for `_raop._tcp`,
/// our service instance, or our `.local` host.
fn packet_mentions_raop_or_host(packet: &[u8], cfg: &RaopMdnsConfig) -> bool {
    if packet.len() < 12 {
        return false;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    // Must be a query (QR bit == 0)
    if (flags & 0x8000) != 0 {
        return false;
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    if qdcount == 0 {
        return false;
    }
    // Fast case-insensitive ASCII needle scan over question section
    let lower: Vec<u8> = packet[12..].iter().map(|b| b.to_ascii_lowercase()).collect();
    let host_needle = cfg.host_label.to_ascii_lowercase();
    let has_needle = |needle: &[u8]| {
        !needle.is_empty() && lower.windows(needle.len()).any(|w| w == needle)
    };
    has_needle(b"_raop")
        || has_needle(b"_services")
        || has_needle(host_needle.as_bytes())
}

fn bind_mdns_socket(local_ip: Ipv4Addr) -> anyhow::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    {
        let _ = sock.set_reuse_port(true);
    }
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT);
    sock.bind(&bind_addr.into())?;
    if !local_ip.is_loopback() {
        let _ = sock.set_multicast_if_v4(&local_ip);
    }
    let udp: UdpSocket = sock.into();
    let _ = udp.join_multicast_v4(&MDNS_ADDR, &local_ip);
    let _ = udp.join_multicast_v4(&MDNS_ADDR, &Ipv4Addr::UNSPECIFIED);
    let _ = udp.set_multicast_ttl_v4(255);
    let _ = udp.set_multicast_loop_v4(true);
    let _ = udp.set_read_timeout(Some(Duration::from_millis(250)));
    Ok(udp)
}

/// Spawns a background thread that advertises the RAOP service via mDNS until `stop_flag` is set.
pub fn spawn_raop_mdns_responder(
    cfg: RaopMdnsConfig,
    stop_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mdns_dest = SocketAddr::new(IpAddr::V4(MDNS_ADDR), MDNS_PORT);
        let sock = match bind_mdns_socket(cfg.local_ip) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    "mDNS port 5353 bind failed ({}); falling back to ephemeral announce socket",
                    e
                );
                match UdpSocket::bind("0.0.0.0:0") {
                    Ok(s) => {
                        if !cfg.local_ip.is_loopback() {
                            let _ = socket2::SockRef::from(&s).set_multicast_if_v4(&cfg.local_ip);
                        }
                        let _ = s.set_multicast_ttl_v4(255);
                        let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
                        s
                    }
                    Err(e2) => {
                        tracing::error!("Failed to open fallback mDNS socket: {}", e2);
                        return;
                    }
                }
            }
        };

        let announce_pkt = build_raop_mdns_response(&cfg, 120);
        // Initial burst of 3 unsolicited announcements (RFC 6762)
        for _ in 0..3 {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let _ = sock.send_to(&announce_pkt, mdns_dest);
            std::thread::sleep(Duration::from_millis(350));
        }

        let mut buf = [0u8; 2048];
        let mut last_reannounce = std::time::Instant::now();
        while !stop_flag.load(Ordering::Relaxed) {
            if last_reannounce.elapsed() >= Duration::from_secs(45) {
                let _ = sock.send_to(&announce_pkt, mdns_dest);
                last_reannounce = std::time::Instant::now();
            }
            match sock.recv_from(&mut buf) {
                Ok((len, src)) => {
                    if packet_mentions_raop_or_host(&buf[..len], &cfg) {
                        let _ = sock.send_to(&announce_pkt, mdns_dest);
                        if src.port() != MDNS_PORT {
                            let _ = sock.send_to(&announce_pkt, src);
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }

        // Send goodbye packet (TTL=0) so iPhone/Mac immediately removes rooPlayer
        let goodbye = build_raop_mdns_response(&cfg, 0);
        let _ = sock.send_to(&goodbye, mdns_dest);
        tracing::info!("AirPlay mDNS responder stopped cleanly for {}", cfg.friendly_name);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_raop_mdns_response_contains_records() {
        let cfg = RaopMdnsConfig {
            hw_addr_hex: "524F4F504C59".to_string(),
            friendly_name: "rooPlayer".to_string(),
            host_label: "rooplayer-host".to_string(),
            port: 5000,
            local_ip: Ipv4Addr::new(192, 168, 1, 50),
            rsa_enabled: false,
        };
        let pkt = build_raop_mdns_response(&cfg, 120);
        assert!(pkt.len() > 100);
        // QR=1, AA=1
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 0x8400);
        // ANCOUNT=4
        assert_eq!(u16::from_be_bytes([pkt[6], pkt[7]]), 4);
        assert!(pkt.windows(b"txtvers=1".len()).any(|w| w == b"txtvers=1"));
        assert!(pkt.windows(b"_raop".len()).any(|w| w == b"_raop"));
    }

    #[test]
    fn test_is_cgnat_excludes_tailscale_range() {
        assert!(is_cgnat(Ipv4Addr::new(100, 88, 76, 42)));
        assert!(is_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_cgnat(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_cgnat(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!is_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_cgnat(Ipv4Addr::new(192, 168, 50, 83)));
    }
}
