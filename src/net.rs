use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// Resolved socket bind IP and mobile-reachable advertisement IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkBinding {
    /// Address passed to `TcpListener::bind`.
    pub bind_ip: IpAddr,
    /// Reachable IP embedded into the QR code URL.
    pub advertise_ip: IpAddr,
    /// True when no non-loopback LAN IPv4 could be found and localhost was used.
    pub is_loopback_fallback: bool,
}

/// Auto-detects the active outbound LAN IPv4 address using a non-transmitting UDP route probe.
///
/// Connecting a UDP socket does not transmit network packets; it asks the OS routing table
/// which local interface IPv4 would be used to reach the target subnet.
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let probes = [
        "1.1.1.1:80",
        "8.8.8.8:80",
        "192.0.2.1:80",
        "10.255.255.255:1",
    ];

    for target in probes {
        if let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            if socket.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(local)) = socket.local_addr() {
                    let ip = *local.ip();
                    if !ip.is_unspecified() && !ip.is_loopback() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

/// Resolves bind and advertisement IP addresses given an optional `--host` flag.
pub fn resolve_binding(requested_host: Option<IpAddr>) -> NetworkBinding {
    resolve_binding_with_detector(requested_host, detect_lan_ipv4)
}

fn resolve_binding_with_detector<F>(requested_host: Option<IpAddr>, detect: F) -> NetworkBinding
where
    F: FnOnce() -> Option<Ipv4Addr>,
{
    match requested_host {
        Some(ip) if ip.is_unspecified() => match detect() {
            Some(lan) => NetworkBinding {
                bind_ip: ip,
                advertise_ip: IpAddr::V4(lan),
                is_loopback_fallback: false,
            },
            None => NetworkBinding {
                bind_ip: ip,
                advertise_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                is_loopback_fallback: true,
            },
        },
        Some(ip) => NetworkBinding {
            bind_ip: ip,
            advertise_ip: ip,
            is_loopback_fallback: ip.is_loopback(),
        },
        None => match detect() {
            Some(lan) => NetworkBinding {
                bind_ip: IpAddr::V4(lan),
                advertise_ip: IpAddr::V4(lan),
                is_loopback_fallback: false,
            },
            None => NetworkBinding {
                bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                advertise_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                is_loopback_fallback: true,
            },
        },
    }
}

/// Builds the authenticated session URL embedded in the QR code and startup banner.
pub fn build_session_url(host: IpAddr, port: u16, token: &str) -> String {
    match host {
        IpAddr::V4(v4) => format!("http://{v4}:{port}/?token={token}"),
        IpAddr::V6(v6) => format!("http://[{v6}]:{port}/?token={token}"),
    }
}

/// Returns a human-readable network classification for diagnostics and startup output.
pub fn classify_ip(ip: IpAddr) -> &'static str {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            if v4.is_loopback() {
                "Loopback (local machine only)"
            } else if v4.is_unspecified() {
                "All interfaces (0.0.0.0)"
            } else if a == 100 && (b & 0b1100_0000) == 64 {
                "Tailscale / CGNAT (100.64.0.0/10)"
            } else if v4.is_private() {
                "Private LAN (RFC1918)"
            } else if v4.is_link_local() {
                "Link-Local (169.254.0.0/16)"
            } else {
                "Routable IPv4"
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                "IPv6 Loopback"
            } else if v6.is_unspecified() {
                "All IPv6 interfaces (::)"
            } else {
                "IPv6"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn auto_detect_binds_and_advertises_lan_ip() {
        let lan = Ipv4Addr::new(192, 168, 1, 42);
        let binding = resolve_binding_with_detector(None, || Some(lan));
        assert_eq!(binding.bind_ip, IpAddr::V4(lan));
        assert_eq!(binding.advertise_ip, IpAddr::V4(lan));
        assert!(!binding.is_loopback_fallback);
    }

    #[test]
    fn wildcard_host_binds_all_interfaces_and_advertises_lan() {
        let lan = Ipv4Addr::new(10, 0, 0, 15);
        let binding =
            resolve_binding_with_detector(Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)), || Some(lan));
        assert_eq!(binding.bind_ip, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(binding.advertise_ip, IpAddr::V4(lan));
        assert!(!binding.is_loopback_fallback);
    }

    #[test]
    fn explicit_tailscale_ip_is_preserved() {
        let ts = IpAddr::V4(Ipv4Addr::new(100, 88, 12, 5));
        let binding = resolve_binding_with_detector(Some(ts), || None);
        assert_eq!(binding.bind_ip, ts);
        assert_eq!(binding.advertise_ip, ts);
        assert!(!binding.is_loopback_fallback);
        assert_eq!(classify_ip(ts), "Tailscale / CGNAT (100.64.0.0/10)");
    }

    #[test]
    fn offline_fallback_uses_loopback() {
        let binding = resolve_binding_with_detector(None, || None);
        assert_eq!(binding.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(binding.advertise_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(binding.is_loopback_fallback);
    }

    #[test]
    fn builds_ipv4_and_ipv6_urls() {
        assert_eq!(
            build_session_url(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 9)), 8080, "abc"),
            "http://192.168.0.9:8080/?token=abc"
        );
        assert_eq!(
            build_session_url(IpAddr::V6(Ipv6Addr::LOCALHOST), 9000, "xyz"),
            "http://[::1]:9000/?token=xyz"
        );
    }
}
