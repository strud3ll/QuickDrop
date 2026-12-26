use crate::config::{HTTP_PORT, UDP_DISCOVERY_PORT};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::windows::process::CommandExt;
use std::process::Command;
use tokio::net::UdpSocket;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetworkInfo {
    pub lan_ips: Vec<String>,
    pub ts_ip: Option<String>,
    pub ts_dns: Option<String>,
}

/// Checks if an IPv4 address belongs to Tailscale's CGNAT range (100.64.0.0/10).
pub fn is_tailscale_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] >= 64 && octets[1] <= 127)
}

/// Filters out commercial VPN / virtual tunnel adapters (Happ, Xray, WireGuard, Wintun, etc.)
/// while keeping physical Wi-Fi / Ethernet adapters and Tailscale.
fn is_ignored_vpn_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("tailscale") {
        return false;
    }
    const BLOCKED_KEYWORDS: &[&str] = &[
        "happ",
        "xray",
        "v2ray",
        "sing-box",
        "singbox",
        "clash",
        "mihomo",
        "wireguard",
        "wintun",
        "openvpn",
        "tap-windows",
        "nordlynx",
        "mullvad",
        "proton",
        "amnezia",
        "nekoray",
        "v2rayn",
        "tun",
        "vpn",
        "wsl",
        "hyper-v",
        "vethernet",
        "docker",
        "vmware",
        "virtualbox",
        "loopback",
    ];
    BLOCKED_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_private_lan_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// Reads Tailscale IP and MagicDNS name via `tailscale status --json` (hidden window, no flash).
fn query_tailscale_cli() -> (Option<String>, Option<String>) {
    let output = Command::new("tailscale")
        .args(["status", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(out) = output else {
        return (None, None);
    };
    if !out.status.success() {
        return (None, None);
    }

    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return (None, None);
    };

    let self_node = json.get("Self");
    let ts_ip = self_node
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|arr| arr.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .find(|s| s.parse::<Ipv4Addr>().is_ok())
        })
        .map(|s| s.to_string());

    let ts_dns = self_node
        .and_then(|s| s.get("DNSName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());

    (ts_ip, ts_dns)
}

/// Inspects all Windows network interfaces, separating physical LAN IPs from Tailscale
/// and ignoring third-party commercial VPN adapters.
pub fn collect_network_info() -> NetworkInfo {
    let mut lan_ips = Vec::new();
    let (mut ts_ip, ts_dns) = query_tailscale_cli();

    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let IpAddr::V4(v4) = iface.ip() {
                if v4.is_link_local() || v4.is_unspecified() {
                    continue;
                }
                if is_tailscale_ip(v4) {
                    if ts_ip.is_none() {
                        ts_ip = Some(v4.to_string());
                    }
                    continue;
                }
                if is_ignored_vpn_adapter(&iface.name) {
                    continue;
                }
                if is_private_lan_ip(v4) {
                    let s = v4.to_string();
                    if !lan_ips.contains(&s) {
                        lan_ips.push(s);
                    }
                }
            }
        }
    }

    NetworkInfo {
        lan_ips,
        ts_ip,
        ts_dns,
    }
}

/// Publishes `_quickdrop._tcp.local.` mDNS service on physical LAN interfaces.
pub fn start_mdns_advertiser(
    device_id: &str,
    device_name: &str,
    net_info: &NetworkInfo,
) -> Option<ServiceDaemon> {
    let mdns = ServiceDaemon::new().ok()?;
    let service_type = "_quickdrop._tcp.local.";
    let instance_name = format!(
        "QuickDrop-{}",
        device_name.replace(|c: char| !c.is_alphanumeric() && c != '-', "")
    );
    let host_name = format!("{}.local.", instance_name);

    let mut props = HashMap::new();
    props.insert("id".to_string(), device_id.to_string());
    props.insert("name".to_string(), device_name.to_string());
    props.insert("ver".to_string(), "1".to_string());
    if let Some(ref ts) = net_info.ts_ip {
        props.insert("ts_ip".to_string(), ts.clone());
    }
    if let Some(ref dns) = net_info.ts_dns {
        props.insert("ts_dns".to_string(), dns.clone());
    }

    let ip_list: Vec<IpAddr> = net_info
        .lan_ips
        .iter()
        .filter_map(|s| s.parse::<IpAddr>().ok())
        .collect();

    let ip_refs: Vec<IpAddr> = if ip_list.is_empty() {
        vec![]
    } else {
        ip_list
    };

    let service_info = ServiceInfo::new(
        service_type,
        &instance_name,
        &host_name,
        ip_refs.as_slice(),
        HTTP_PORT,
        Some(props),
    )
    .ok()?;

    let _ = mdns.register(service_info);
    Some(mdns)
}

#[derive(Debug, Deserialize)]
struct UdpBeaconRequest {
    #[serde(rename = "type")]
    msg_type: String,
}

#[derive(Debug, Serialize)]
struct UdpBeaconResponse {
    #[serde(rename = "type")]
    msg_type: &'static str,
    device_id: String,
    name: String,
    port: u16,
    lan_ips: Vec<String>,
    ts_ip: Option<String>,
    ts_dns: Option<String>,
}

/// Listens on UDP 53318 for Zero-Config discovery probes from Android (sent over Wi-Fi bypass).
pub async fn run_udp_discovery_responder(device_id: String, device_name: String) {
    let bind_addr = SocketAddr::from(([0, 0, 0, 0], UDP_DISCOVERY_PORT));
    let Ok(socket) = UdpSocket::bind(bind_addr).await else {
        return;
    };
    let _ = socket.set_broadcast(true);

    let mut buf = [0u8; 1024];
    loop {
        let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
            continue;
        };
        let Ok(req) = serde_json::from_slice::<UdpBeaconRequest>(&buf[..len]) else {
            continue;
        };
        if req.msg_type == "discover" {
            let net = collect_network_info();
            let resp = UdpBeaconResponse {
                msg_type: "announce",
                device_id: device_id.clone(),
                name: device_name.clone(),
                port: HTTP_PORT,
                lan_ips: net.lan_ips,
                ts_ip: net.ts_ip,
                ts_dns: net.ts_dns,
            };
            if let Ok(bytes) = serde_json::to_vec(&resp) {
                let _ = socket.send_to(&bytes, peer).await;
            }
        }
    }
}
