//! Finds receivers on the local network. They answer directly, so no port has to be opened in the
//! firewall.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::wire::{self, Header};

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The MAC address of the receiver.
    pub id: String,
    pub name: String,
    pub address: SocketAddr,
    pub dac: Option<String>,
    pub max_pcm_rate: u32,
    /// Bit rate, 0 if it takes no DSD.
    pub max_dsd_rate: u32,
}

fn is_mac(s: &str) -> bool {
    s.len() == 17 && s.split(':').count() == 6 && s.split(':').all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn parse(description: &Value, address: SocketAddr) -> Option<Found> {
    let text = |k: &str| description[k].as_str().map(|s| s.chars().filter(|c| !c.is_control()).take(40).collect::<String>());
    let id = text("id").filter(|i| is_mac(i))?.to_ascii_lowercase();
    let highest = |k: &str| description["caps"][k].as_array().into_iter().flatten().filter_map(Value::as_u64).max().unwrap_or(0) as u32;
    Some(Found {
        id,
        name: text("name").map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "rooNAA".into()),
        address,
        dac: text("dac"),
        max_pcm_rate: highest("pcm_rates"),
        max_dsd_rate: highest("dsd_native").max(highest("dsd_dop")),
    })
}

/// A broadcast leaves through one network card only, so each one gets its own.
fn own_addresses() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::UNSPECIFIED];
    #[cfg(windows)]
    let list = std::net::ToSocketAddrs::to_socket_addrs(&(std::env::var("COMPUTERNAME").unwrap_or_default().as_str(), 0));
    #[cfg(windows)]
    for a in list.into_iter().flatten() {
        if let IpAddr::V4(ip) = a.ip() {
            if !ip.is_loopback() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    #[cfg(not(windows))]
    out.push(Ipv4Addr::LOCALHOST);
    out
}

fn is_local(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() || v4.is_link_local())
}

/// Asks once and collects the answers for `time`. `known` are asked directly as well.
pub fn search(port: u16, known: &[SocketAddr], time: Duration) -> Vec<Found> {
    let mut question = Vec::new();
    wire::encode(&Header { kind: wire::DISCOVER, stream: 0, offset: 0, seq: 0, flags: 0 }, &[], &mut question);
    let sockets: Vec<UdpSocket> = own_addresses()
        .into_iter()
        .filter_map(|ip| {
            let s = UdpSocket::bind((ip, 0)).ok()?;
            s.set_broadcast(true).ok()?;
            s.set_nonblocking(true).ok()?;
            let to = if ip.is_loopback() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::BROADCAST };
            let _ = s.send_to(&question, (to, port));
            if ip.is_unspecified() {
                for k in known {
                    let _ = s.send_to(&question, k);
                }
            }
            Some(s)
        })
        .collect();
    let mut found = HashMap::new();
    let mut buf = [0u8; 9000];
    let deadline = Instant::now() + time;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        for s in &sockets {
            while let Ok((n, from)) = s.recv_from(&mut buf) {
                let Some((_, payload)) = wire::decode(&buf[..n]).filter(|(h, _)| h.kind == wire::ANNOUNCE && is_local(from.ip())) else { continue };
                if let Some(f) = serde_json::from_slice(payload).ok().and_then(|v| parse(&v, from)) {
                    found.insert(f.id.clone(), f);
                }
            }
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_is_read_and_nonsense_refused() {
        let at: SocketAddr = "192.168.1.7:39850".parse().unwrap();
        let v = serde_json::json!({ "id": "DC:A6:32:01:02:03", "name": "rooNAA", "dac": "T+A",
            "caps": { "pcm_rates": [44100, 384000], "dsd_native": [2822400, 22579200], "dsd_dop": [2822400] } });
        let f = parse(&v, at).unwrap();
        assert_eq!((f.id.as_str(), f.max_pcm_rate, f.max_dsd_rate), ("dc:a6:32:01:02:03", 384_000, 22_579_200));
        let none = parse(&serde_json::json!({ "id": "dc:a6:32:01:02:03", "caps": null }), at).unwrap();
        assert_eq!((none.name.as_str(), none.dac, none.max_pcm_rate, none.max_dsd_rate), ("rooNAA", None, 0, 0));
        assert_eq!(parse(&serde_json::json!({ "id": "../../x" }), at), None);
    }
}
