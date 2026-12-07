//! network interface enumeration for reachability — phone pairing
//! (`tm app connect`) and `--bind <iface>` resolution. One getifaddrs walk
//! powers both "resolve a named interface" and "list every reachable address".

use anyhow::Result;
use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// How a reachable address is most useful to a phone client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrKind {
    /// Tailscale CGNAT range (100.64.0.0/10) — reachable from anywhere on the tailnet.
    Tailnet,
    /// A private LAN address (10/8, 172.16/12, 192.168/16) — same-network only.
    Lan,
}

#[derive(Debug, Clone)]
pub struct ReachableAddr {
    pub ip: Ipv4Addr,
    pub kind: AddrKind,
}

/// Reachable IPv4 addresses on this host, **tailnet first then LAN** — the
/// order we want candidate connect URLs (anywhere-reachable wins).
pub fn reachable_ipv4s() -> Vec<ReachableAddr> {
    let mut out: Vec<ReachableAddr> = enumerate()
        .into_iter()
        .filter_map(|(_, ip)| match ip {
            IpAddr::V4(v4) => classify(v4).map(|kind| ReachableAddr { ip: v4, kind }),
            IpAddr::V6(_) => None,
        })
        .collect();
    out.sort_by_key(|a| match a.kind {
        AddrKind::Tailnet => 0,
        AddrKind::Lan => 1,
    });
    out.dedup_by_key(|a| a.ip);
    out
}

/// Classify an IPv4 as tailnet or LAN; `None` for loopback / link-local / other.
pub(crate) fn classify(ip: Ipv4Addr) -> Option<AddrKind> {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
        return None;
    }
    let o = ip.octets();
    // Tailscale CGNAT 100.64.0.0/10 (RFC 6598): first octet 100, second 64..=127.
    if o[0] == 100 && (o[1] & 0xC0) == 0x40 {
        return Some(AddrKind::Tailnet);
    }
    if ip.is_private() {
        return Some(AddrKind::Lan);
    }
    None
}

/// Resolve an interface name (e.g. "en0", "utun0") to its first non-loopback
/// address, preferring IPv4. Used by `serve --bind <iface>`.
pub fn interface_addr(name: &str) -> Result<Option<IpAddr>> {
    let mut found: Option<IpAddr> = None;
    for (if_name, ip) in enumerate() {
        if if_name != name {
            continue;
        }
        match ip {
            IpAddr::V4(_) => return Ok(Some(ip)), // IPv4 wins immediately
            IpAddr::V6(_) if found.is_none() => found = Some(ip),
            _ => {}
        }
    }
    Ok(found)
}

/// Walk getifaddrs once, yielding (interface name, non-loopback/unspecified IP).
fn enumerate() -> Vec<(String, IpAddr)> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let entry = &*cur;
            if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
                let if_name = CStr::from_ptr(entry.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                let family = (*entry.ifa_addr).sa_family as i32;
                if family == libc::AF_INET {
                    let s: *const libc::sockaddr_in = entry.ifa_addr as *const _;
                    let raw = u32::from_be((*s).sin_addr.s_addr);
                    let ip = Ipv4Addr::from(raw);
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        out.push((if_name, IpAddr::V4(ip)));
                    }
                } else if family == libc::AF_INET6 {
                    let s: *const libc::sockaddr_in6 = entry.ifa_addr as *const _;
                    let ip = Ipv6Addr::from((*s).sin6_addr.s6_addr);
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        out.push((if_name, IpAddr::V6(ip)));
                    }
                }
            }
            cur = (*cur).ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_tailnet_and_lan() {
        assert_eq!(
            classify("100.64.0.11".parse().unwrap()),
            Some(AddrKind::Tailnet)
        );
        assert_eq!(
            classify("100.64.0.1".parse().unwrap()),
            Some(AddrKind::Tailnet)
        );
        assert_eq!(
            classify("100.127.255.255".parse().unwrap()),
            Some(AddrKind::Tailnet)
        );
        assert_eq!(
            classify("192.168.12.176".parse().unwrap()),
            Some(AddrKind::Lan)
        );
        assert_eq!(classify("10.0.0.5".parse().unwrap()), Some(AddrKind::Lan));
        assert_eq!(classify("172.16.3.4".parse().unwrap()), Some(AddrKind::Lan));
        // 100.128.x is outside the /10 → not tailnet, not private → None
        assert_eq!(classify("100.128.0.1".parse().unwrap()), None);
        assert_eq!(classify("127.0.0.1".parse().unwrap()), None);
        assert_eq!(classify("169.254.1.1".parse().unwrap()), None);
        assert_eq!(classify("8.8.8.8".parse().unwrap()), None);
    }
}
