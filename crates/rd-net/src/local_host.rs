use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// Whether the URL's literal host is this machine or the local network (see [`is_local_ip`]), or a
/// local name ([`LOCAL_SUFFIXES`], Q-316). Other names are not resolved here; the guarded client
/// checks the addresses they resolve to.
pub fn is_local_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            LOCAL_SUFFIXES
                .iter()
                .any(|suffix| name == *suffix || name.ends_with(&format!(".{suffix}")))
        }
        Some(Host::Ipv4(ip)) => is_local_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_local_ip(IpAddr::V6(ip)),
        None => false,
    }
}

/// Names only a local network or this machine answers to: mDNS, the home-network zone, common
/// router defaults and the private-use TLDs (Q-316).
const LOCAL_SUFFIXES: [&str; 6] = [
    "localhost",
    "local",
    "home.arpa",
    "lan",
    "internal",
    "fritz.box",
];

/// Addresses a found link must not reach: loopback, private, link-local, unspecified/"this network",
/// carrier-grade NAT (also cloud metadata at 100.100.100.200), IETF protocol assignments
/// (192.0.0.0/24), benchmarking (198.18.0.0/15), reserved and broadcast (240.0.0.0/4), multicast,
/// IPv6 unique-local, site-local (fec0::/10) and local-use NAT64 (64:ff9b:1::/48), and the
/// IPv4-mapped, IPv4-compatible, NAT64 and 6to4 forms of local IPv4 addresses.
pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_local_ipv4(ip),
        IpAddr::V6(ip) => {
            embedded_ipv4(ip).is_some_and(is_local_ipv4)
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || ip.to_bits() >> 118 == 0x3fb
                || ip.to_bits() >> 80 == 0x0064_ff9b_0001
        }
    }
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    let [first, second, third, _] = ip.octets();
    let carrier_grade_nat = first == 100 && second & 0b1100_0000 == 64;
    let protocol_assignments = first == 192 && second == 0 && third == 0;
    let benchmarking = first == 198 && second & 0b1111_1110 == 18;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || first == 0
        || carrier_grade_nat
        || protocol_assignments
        || benchmarking
        || first >= 240
        || ip.is_multicast()
}

/// The IPv4 address inside an IPv4-mapped (`::ffff:a.b.c.d`), IPv4-compatible (`::a.b.c.d`), NAT64
/// (`64:ff9b::a.b.c.d`) or 6to4 (`2002:aabb:ccdd::`) address.
fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let bits = ip.to_bits();
    if let Some(mapped) = ip.to_ipv4_mapped() {
        Some(mapped)
    } else if bits >> 32 == 0 || bits >> 32 == 0x0064_ff9b_u128 << 64 {
        Some(Ipv4Addr::from_bits(bits as u32))
    } else if bits >> 112 == 0x2002 {
        Some(Ipv4Addr::from_bits((bits >> 80) as u32))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(text: &str) -> bool {
        is_local_host(&Url::parse(text).unwrap())
    }

    fn assert_all_local(texts: &[&str]) {
        for text in texts {
            assert!(local(text), "{text}");
        }
    }

    #[test]
    fn loopback_private_and_link_local_hosts_are_local() {
        assert_all_local(&[
            "http://127.0.0.1/",
            "http://127.8.9.10:8080/a",
            "http://2130706433/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[::ffff:192.168.1.1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost/",
            "http://LOCALHOST.:8080/",
            "http://app.localhost/",
            "http://nas.local/",
            "http://NAS.LOCAL./share",
            "http://router.home.arpa/",
            "http://printer.lan/",
            "http://metadata.google.internal/",
            "http://fritz.box/",
            "http://myfritz.fritz.box/",
        ]);
    }

    #[test]
    fn this_network_block_is_local() {
        assert_all_local(&["http://0.0.0.0/", "http://0.1.2.3/", "http://[::]/"]);
    }

    #[test]
    fn carrier_grade_nat_block_and_its_metadata_address_are_local() {
        assert_all_local(&[
            "http://100.64.0.1/",
            "http://100.100.100.200/latest/meta-data",
            "http://100.127.255.255/",
        ]);
        assert!(!local("http://100.63.255.255/"));
        assert!(!local("http://100.128.0.1/"));
    }

    #[test]
    fn special_purpose_blocks_are_local() {
        assert_all_local(&[
            "http://192.0.0.170/",
            "http://198.19.0.1/",
            "http://240.0.0.1/",
        ]);
        assert!(!local("http://192.0.1.1/"));
        assert!(!local("http://198.20.0.1/"));
    }

    #[test]
    fn site_local_and_local_use_nat64_are_local() {
        assert_all_local(&["http://[fec0::1]/", "http://[64:ff9b:1::808:808]/"]);
    }

    #[test]
    fn broadcast_and_multicast_are_local() {
        assert_all_local(&[
            "http://255.255.255.255/",
            "http://224.0.0.1/",
            "http://239.255.255.250/",
            "http://[ff02::1]/",
            "http://[ff0e::1]/",
        ]);
    }

    #[test]
    fn ipv4_compatible_nat64_and_6to4_count_by_their_embedded_ipv4() {
        assert_all_local(&[
            "http://[64:ff9b::7f00:1]/",
            "http://[64:ff9b::a9fe:a9fe]/",
            "http://[2002:7f00:1::]/",
            "http://[2002:c0a8:101::1]/",
            "http://[::7f00:1]/",
            "http://[::c0a8:101]/",
        ]);
        assert!(!local("http://[64:ff9b::808:808]/"));
        assert!(!local("http://[2002:808:808::1]/"));
        assert!(!local("http://[::808:808]/"));
    }

    #[test]
    fn public_hosts_are_not_local() {
        for text in [
            "http://93.184.216.34/",
            "http://172.32.0.1/",
            "http://[2606:4700::1111]/",
            "http://[::ffff:8.8.8.8]/",
            "https://example.com/video.mp4",
            "https://localhost.example.com/",
            "https://local.example.com/",
            "https://example.internal.example.org/",
            "https://fritz.box.example.com/",
            "file:///tmp/a",
        ] {
            assert!(!local(text), "{text}");
        }
    }
}
