use std::net::Ipv4Addr;

use url::{Host, Url};

/// Whether the URL's literal host is this machine or the local network: loopback, private, link-local,
/// unspecified, IPv6 unique-local and IPv4-mapped forms of those, and `localhost`.
/// shortcut: checks the literal host only, not the addresses a name resolves to (DNS rebinding and
/// public names pointing into the LAN pass); resolve and check in a custom reqwest resolver if that matters.
pub fn is_local_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => is_local_ipv4(ip),
        Some(Host::Ipv6(ip)) => {
            ip.to_ipv4_mapped().is_some_and(is_local_ipv4)
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
        }
        None => false,
    }
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(text: &str) -> bool {
        is_local_host(&Url::parse(text).unwrap())
    }

    #[test]
    fn loopback_private_and_link_local_hosts_are_local() {
        for text in [
            "http://127.0.0.1/",
            "http://127.8.9.10:8080/a",
            "http://2130706433/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[::ffff:192.168.1.1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost/",
            "http://LOCALHOST.:8080/",
            "http://app.localhost/",
        ] {
            assert!(local(text), "{text}");
        }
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
            "file:///tmp/a",
        ] {
            assert!(!local(text), "{text}");
        }
    }
}
