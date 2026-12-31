//! Which hosts are on the public internet.
//!
//! A gateway's address comes from a contract, so it must not lead to this
//! machine or into the network it is in. And a node in such a network can be
//! reset at any time, so nothing of its state is kept.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use ureq::{
    Timeout,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::NextTimeout,
    },
};

/// Endings that only name something in a network of one's own.
const LOCAL_ENDINGS: [&str; 8] = [
    "localhost",
    "local",
    "localdomain",
    "internal",
    "intranet",
    "lan",
    "home",
    "arpa",
];

/// Whether an address can be reached from anywhere. Everything that some
/// standard sets apart is not.
pub(crate) fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_documentation()
        // Shared by the customers of one carrier.
        || (a == 100 && b & 0xc0 == 64)
        || (a, b, c) == (192, 0, 0)
        // For measuring devices.
        || (a == 198 && b & 0xfe == 18)
        // Multicast, reserved and broadcast.
        || a >= 224)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let parts = address.segments();
    let [.., high, low] = parts;
    let inner = Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    match parts {
        // A network with IPv6 alone reaches an IPv4 address through these.
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => is_public_v4(inner),
        // Teredo and 6to4 have an IPv4 address inside, and nobody serves there.
        [0x2001, 0 | 0xdb8, ..] | [0x2002, ..] => false,
        // For measuring devices, and the second block for documents.
        [0x2001, 2, 0, ..] | [0x3fff, 0..=0xfff, ..] => false,
        [first, ..] => first & 0xe000 == 0x2000,
    }
}

/// Whether a host, as it is written in a URL, can be public. A name still has
/// to be looked up to know, which [`PublicOnly`] does.
pub(crate) fn may_be_public(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = bare.parse::<IpAddr>() {
        return is_public_ip(address);
    }
    let name = bare.trim_end_matches('.').to_ascii_lowercase();
    let Some((_, ending)) = name.rsplit_once('.') else {
        // One word is a name in this network, or an address as one number.
        return false;
    };
    // `127.1` and `0x7f.1` are addresses to a system's own lookup.
    let is_number = ending.starts_with(|first: char| first.is_ascii_digit());
    !is_number && !LOCAL_ENDINGS.contains(&ending)
}

/// The same for the host of a URL.
pub(crate) fn url_may_be_public(url: &str) -> bool {
    url.parse::<Uri>()
        .is_ok_and(|url| url.host().is_some_and(may_be_public))
}

/// Whether each name was looked up to public addresses alone, for as long as
/// this process runs. One that ever led elsewhere is not public again.
static LOOKED_UP: Mutex<BTreeMap<String, bool>> = Mutex::new(BTreeMap::new());

/// How long a lookup may take that no request waits for.
const LOOKUP: Duration = Duration::from_secs(5);

/// Whether a URL leads to the public internet, by its name and by every
/// address that the name led to. The addresses are those that requests went
/// to. Before the first request it is looked up here, and a name that leads
/// nowhere is not public.
pub(crate) fn is_public(url: &Uri) -> bool {
    let Some(host) = url.host().filter(|host| may_be_public(host)) else {
        return false;
    };
    let known = || {
        let known = LOOKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(&host.to_ascii_lowercase()).copied()
    };
    known().unwrap_or_else(|| {
        let config = ureq::Agent::config_builder().build();
        let timeout = NextTimeout {
            after: LOOKUP.into(),
            reason: Timeout::Resolve,
            per_read: None,
            per_write: None,
        };
        let found = <Noted>::default().resolve(url, &config, timeout);
        found.is_ok() && known() == Some(true)
    })
}

/// Looks a host up, and notes whether it is on the public internet.
#[derive(Default)]
pub(crate) struct Noted<R = DefaultResolver>(pub(crate) R);

impl<R> std::fmt::Debug for Noted<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Noted")
    }
}

impl<R: Resolver> Resolver for Noted<R> {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.0.resolve(uri, config, timeout)?;
        let is_public = found.iter().all(|it| is_public_ip(it.ip()));
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        let mut known = LOOKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
        *known.entry(host).or_insert(true) &= is_public;
        Ok(found)
    }
}

/// Looks a host up and gives only public addresses. The connection goes to
/// the address that was looked at, so a name cannot answer a second time with
/// another one.
#[derive(Debug)]
pub(crate) struct PublicOnly;

impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = DefaultResolver::default().resolve(uri, config, timeout)?;
        let mut public = self.empty();
        for address in found.iter().filter(|it| is_public_ip(it.ip())) {
            public.push(*address);
        }
        if public.is_empty() {
            return Err(std::io::Error::other("the host is not on the public internet").into());
        }
        Ok(public)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of each block that an RFC sets apart, and its nearest neighbours
    /// that are not.
    #[test]
    fn what_a_standard_sets_apart_is_not_public() {
        for host in [
            "127.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "[::1]",
            "[::]",
            "[fe80::1]",
            "[fd00::1]",
            "[::ffff:127.0.0.1]",
            "[::ffff:10.0.0.1]",
            "[64:ff9b::a00:1]",
            "[2002:7f00:1::]",
            "[2001:db8::1]",
            "[2001:2::1]",
            "[3fff::1]",
            "[3fff:fff::1]",
        ] {
            assert!(!may_be_public(host), "{host}");
        }
        for host in [
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "198.20.0.1",
            "[2606:4700:4700::1111]",
            "[64:ff9b::101:101]",
            "[2001:2:1::1]",
            "[3fff:1000::1]",
        ] {
            assert!(may_be_public(host), "{host}");
        }
    }

    #[test]
    fn a_name_of_this_machine_or_its_network_is_not_public() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "app.localhost",
            "node",
            "node.local",
            "node.lan",
            "metadata.google.internal",
            // Addresses to `getaddrinfo`, and no IP address to a parser.
            "2130706433",
            "127.1",
            "0x7f.0.0.1",
        ] {
            assert!(!may_be_public(host), "{host}");
        }
        assert!(may_be_public("ccip-v3.ens.xyz"));
        assert!(url_may_be_public("https://gateway.example:8443/{sender}"));
        assert!(!url_may_be_public("https://user@127.0.0.1/"));
        assert!(!url_may_be_public("not a url"));
    }
}
