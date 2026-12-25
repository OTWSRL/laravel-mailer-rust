//! The mail server a manager types, which this server then connects to.
//!
//! Whoever may type one can aim the server at whatever the server can reach: its own machine,
//! the network behind it, the address a cloud hands a machine its credentials at. So a server is
//! taken only by a name of the public internet, and is connected to only when every address
//! that name stands for is one of the public internet's, at exactly the addresses that were
//! looked at. Which addresses those are is said by what is known to be public, never by a list
//! of what isn't.
//!
//! Whoever runs the application names their own servers in the environment, which no manager
//! can: `MAILER_HOSTS_INSIDE=mail.corp:587,127.0.0.1:1025`.
//!
//! A [`Service`](crate::Service) with a server for a field asks here, as this package's SMTP does:
//! [`is_public_name`] and [`is_inside`] when what was typed is checked, and [`addresses`] right
//! before it connects, to nothing but what that gave.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use crate::config;

/// How long a name's addresses are waited for.
const LOOKUP: Duration = Duration::from_secs(3);

/// How many of a name's addresses are looked at. A name with more is refused.
const MOST_ADDRESSES: usize = 32;

/// Whether `name` is a host's name on the public internet: at least two parts of letters, digits
/// and hyphens, the last of which is no number.
#[must_use]
pub fn is_public_name(name: &str) -> bool {
    let labels: Vec<&str> = name.split('.').collect();

    name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|label| is_label(label))
        && labels
            .last()
            .is_some_and(|last| last.bytes().any(|byte| byte.is_ascii_lowercase()))
}

/// Whether whoever runs the application named the server `host` on `port` as their own
/// (`MAILER_HOSTS_INSIDE`): one that may be inside the site's network, and that a password may go to
/// without encryption.
#[must_use]
pub fn is_inside(host: &str, port: u16) -> bool {
    config::inside().holds(host, port)
}

/// Whether `label` is one part of a host's name, with a letter or a digit at each end.
fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The servers whoever runs the application named as their own, each by its host and its port.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Inside(Vec<(String, u16)>);

impl Inside {
    /// The list as the environment writes it, or which entry can't be read.
    pub(crate) fn read(list: &str) -> Result<Self, String> {
        list.split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                named(entry).ok_or_else(|| {
                    format!(
                        "MAILER_HOSTS_INSIDE names `{entry}`, which isn't a mail server and its port. Name each like \
                         `mail.corp:587`, with commas between them"
                    )
                })
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Whether the server `host` on `port` is one of them.
    pub(crate) fn holds(&self, host: &str, port: u16) -> bool {
        self.0.iter().any(|(name, at)| name == host && *at == port)
    }
}

/// `mail.corp:587`, `127.0.0.1:1025` or `[::1]:1025` in its two parts.
fn named(entry: &str) -> Option<(String, u16)> {
    if let Ok(address) = entry.parse::<SocketAddr>() {
        return (address.port() != 0).then(|| (address.ip().to_string(), address.port()));
    }
    let (host, port) = entry.rsplit_once(':')?;
    let host = host.to_ascii_lowercase();
    let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
    let is_name = host.len() <= 253 && host.split('.').all(is_label);

    is_name.then_some((host, port))
}

/// The addresses of a server a manager typed, each one of the public internet's; or, of a server
/// that whoever runs the application named, whatever it stands for. Connect to one of these and look
/// the name up no second time: it may lead elsewhere by then.
///
/// `None` when its name couldn't be looked up in time, stands for no address or for too many, or
/// leads to this machine or into a network that isn't the public internet. Which of them it was
/// is said in the application's log and to nobody at the screen: which names lead where inside
/// is nobody's to learn there.
pub async fn addresses(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
    looked_up(host, port, is_inside(host, port)).await
}

async fn looked_up(host: &str, port: u16, own: bool) -> Option<Vec<SocketAddr>> {
    if !own && !is_public_name(host) {
        return None;
    }
    let answer = tokio::time::timeout(LOOKUP, tokio::net::lookup_host((host, port))).await;
    let found = match answer {
        Ok(Ok(found)) => found.take(MOST_ADDRESSES + 1).collect(),
        _ => Vec::new(),
    };

    match judged(found, own) {
        Ok(found) => Some(found),
        Err(why) => {
            tracing::warn!(host, "Email: a mail server was refused: {why}");
            None
        }
    }
}

/// What a name's addresses say of it: every one of them has to be public, unless the server is
/// one's own. A name that stands for one public address and one inside is refused, since nobody
/// chooses which is connected to.
fn judged(found: Vec<SocketAddr>, own: bool) -> Result<Vec<SocketAddr>, &'static str> {
    if found.is_empty() || found.len() > MOST_ADDRESSES {
        return Err("its name could not be looked up, or stands for too many addresses");
    }
    if !own && !found.iter().all(|found| is_public(found.ip())) {
        return Err(
            "its name leads to this server's own machine or network. If it is a server of your own, name it in \
             MAILER_HOSTS_INSIDE",
        );
    }

    Ok(found)
}

/// Whether `address` is one of the public internet's, by what is known to be public.
///
/// For IPv4 that is every address but the ranges set aside for something else: this network,
/// private networks, shared address space, loopback, link-local (where clouds hand a machine
/// its credentials), the protocol and documentation ranges, the relay of 6to4, benchmarking,
/// multicast and what is reserved. For IPv6 it is the one range given out for the internet,
/// `2000::/3`, without what was set aside inside it: so an IPv4 address written as an IPv6 one,
/// a unique local address, and a translated one are not public whatever they hold.
fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => public_v4(address),
        IpAddr::V6(address) => public_v6(address),
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, d] = address.octets();
    let set_aside = a == 0
        || a == 10
        || (a == 100 && (64..128).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224
        // An address in public space that a cloud answers a machine's own questions at.
        || (a, b, c, d) == (168, 63, 129, 16);

    !set_aside
}

fn public_v6(address: Ipv6Addr) -> bool {
    let [first, second, ..] = address.segments();
    let given_out = first & 0xe000 == 0x2000;
    let set_aside = (first == 0x2001 && second < 0x0200)
        || (first == 0x2001 && second == 0x0db8)
        || first == 0x2002
        || (first == 0x3fff && second < 0x1000);

    given_out && !set_aside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_named_by_a_name_of_the_internet() {
        for name in [
            "smtp.example.com",
            "a-b.c-d.example",
            "1.example",
            "xn--bcher-kva.example",
        ] {
            assert!(is_public_name(name), "{name}");
        }
        for name in [
            "",
            "localhost",
            "metadata",
            "127.0.0.1",
            "169.254.169.254",
            "2130706433",
            "0x7f.1",
            "127.1",
            "[::1]",
            "smtp.example.com.",
            "Smtp.example.com",
            "smtp.example.com:25",
            "smtp.example.com/x",
            "my_mail.example.com",
            "-a.example.com",
            "a..example.com",
            "a b.example.com",
            &format!("{}.example.com", "a".repeat(64)),
        ] {
            assert!(!is_public_name(name), "{name}");
        }
    }

    #[test]
    fn a_server_of_ones_own_is_named_with_its_port_and_only_it_is_meant() {
        let inside = Inside::read(" mail.corp:587, 127.0.0.1:1025,[::1]:25 , Mailpit:1025,").unwrap();

        assert!(inside.holds("mail.corp", 587) && inside.holds("127.0.0.1", 1025));
        assert!(inside.holds("::1", 25) && inside.holds("mailpit", 1025));
        for (host, port) in [
            ("mail.corp", 25),
            ("127.0.0.1", 6379),
            ("mail.corp.evil.test", 587),
            ("", 0),
        ] {
            assert!(!inside.holds(host, port), "{host}:{port}");
        }
        assert_eq!(Inside::read("").unwrap(), Inside::default());
        for wrong in [
            "mail.corp",
            "mail.corp:",
            "mail.corp:0",
            "mail.corp:99999",
            "*:25",
            "smtp://a:25",
            "a b:25",
        ] {
            let why = Inside::read(wrong).unwrap_err();
            assert!(
                why.contains("MAILER_HOSTS_INSIDE") && why.contains(wrong),
                "{wrong}: {why}"
            );
        }
    }

    #[test]
    fn only_addresses_of_the_public_internet_are_public() {
        for address in [
            "1.1.1.1",
            "52.95.110.1",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.1",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2a00:1450:4001:81b::200e",
            "2001:4860:4860::8888",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.192",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "168.63.129.16",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "64:ff9b::7f00:1",
            "100::1",
            "2001::1",
            "2001:20::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff:0:1::1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "ff02::1",
            "4000::1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn a_name_is_judged_by_every_address_it_stands_for() {
        let at = |addresses: &[&str]| -> Vec<SocketAddr> {
            addresses
                .iter()
                .map(|address| SocketAddr::new(address.parse().unwrap(), 587))
                .collect()
        };

        assert!(judged(at(&["1.1.1.1", "2606:4700:4700::1111"]), false).is_ok());
        for found in [
            at(&["127.0.0.1"]),
            at(&["1.1.1.1", "10.0.0.5"]),
            at(&["1.1.1.1", "::1"]),
        ] {
            assert!(
                judged(found.clone(), false)
                    .unwrap_err()
                    .contains("own machine or network"),
                "{found:?}"
            );
            assert_eq!(judged(found.clone(), true), Ok(found));
        }
        assert!(judged(Vec::new(), true).is_err());
        assert!(judged(at(&["1.1.1.1"; 33]), false).is_err());
    }

    #[tokio::test]
    async fn a_server_is_connected_to_where_its_name_leads_outside_or_where_it_was_named() {
        for host in ["127.0.0.1", "localhost", "169.254.169.254", "::1", ""] {
            assert_eq!(looked_up(host, 25, false).await, None, "{host}");
        }
        let inside = Inside::read("127.0.0.1:1025").unwrap();
        assert_eq!(
            looked_up("127.0.0.1", 1025, inside.holds("127.0.0.1", 1025)).await,
            Some(vec!["127.0.0.1:1025".parse().unwrap()])
        );
        assert_eq!(looked_up("127.0.0.1", 25, inside.holds("127.0.0.1", 25)).await, None);
    }
}
