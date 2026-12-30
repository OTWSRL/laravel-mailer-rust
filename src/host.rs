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

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use laravel::http::client::reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use crate::config;

/// How long a name's addresses are waited for.
const LOOKUP: Duration = Duration::from_secs(3);

/// How many of a name's addresses are looked at. A name with more is refused.
const MOST_ADDRESSES: usize = 32;

/// How many names are looked up at once that come with a mail: whoever may name a file's address could
/// otherwise keep every thread at it.
const MOST_STRANGE: usize = 16;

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

    /// Whether one of them is called `host`, on whatever port: see [`at`](Self::at).
    fn names(&self, host: &str) -> bool {
        self.0.iter().any(|(name, _)| name == host)
    }

    /// The list for a call to `host` on `port`, without that server when it was named with other ports
    /// only: a look-up is asked for a name and doesn't say what for.
    pub(crate) fn at(mut self, host: &str, port: u16) -> Self {
        let host = host.to_ascii_lowercase();
        if !self.holds(&host, port) {
            self.0.retain(|(name, _)| *name != host);
        }

        self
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
    let found = found(host, None).await;

    match judged(found, own, is_this_machine) {
        Ok(found) => Some(
            found
                .into_iter()
                .map(|address| SocketAddr::new(address, port))
                .collect(),
        ),
        Err(why) => {
            tracing::warn!(host, "Email: a mail server was refused: {why}");
            None
        }
    }
}

/// What a name was found to stand for, once that is known.
type Told = watch::Receiver<Option<Vec<IpAddr>>>;

/// The look-ups that are under way, by the names.
///
/// The system's own look-up takes a thread and can't be ended, and a name server that doesn't answer
/// holds it for half a minute. So a name is looked up once at a time, and everybody who asks for it
/// meanwhile waits for that one: a thousand mails to one server take one thread.
static UNDER_WAY: LazyLock<Mutex<HashMap<String, Told>>> = LazyLock::new(Mutex::default);

/// The places for the names that come with a mail.
static STRANGE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MOST_STRANGE)));

/// The addresses `host` stands for, or none when it couldn't be looked up in time. Of `places`, when
/// there are any, one is held for as long as the look-up takes.
async fn found(host: &str, places: Option<&Arc<Semaphore>>) -> Vec<IpAddr> {
    let answer = async {
        // A look-up ends without an answer when the runtime does that it began on, and that may be another than this
        // one: each test has its own. Whoever waited for it looks anew, once.
        for _ in 0..2 {
            let mut told = under_way(host, places)?;
            if let Ok(found) = told.wait_for(Option::is_some).await {
                return found.clone();
            }
        }

        None
    };

    tokio::time::timeout(LOOKUP, answer)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// The look-up of `host` that is under way, or one that begins now. `None` when there is no place for it.
fn under_way(host: &str, places: Option<&Arc<Semaphore>>) -> Option<Told> {
    let (looks, told) = {
        let mut under_way = UNDER_WAY.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(told) = under_way.get(host) {
            return Some(told.clone());
        }
        let place = match places {
            Some(places) => Some(Arc::clone(places).try_acquire_owned().ok()?),
            None => None,
        };

        LookUp::begin(host, place, &mut under_way)
    };
    // Not under the lock: a runtime that is ending drops it at once, and it takes itself out.
    tokio::spawn(async move {
        let found = tokio::net::lookup_host((&*looks.name, 0)).await;
        let found = found.map(|found| found.take(MOST_ADDRESSES + 1).map(|one| one.ip()).collect());
        let _ = looks.tell.send(Some(found.unwrap_or_default()));
    });

    Some(told)
}

/// A look-up under way. It takes itself out of the list when it ends in any way, one that never began too, and only
/// then do those hear of it who wait for it: the next one who asks looks anew.
pub(crate) struct LookUp {
    name: String,
    tell: watch::Sender<Option<Vec<IpAddr>>>,
    _place: Option<OwnedSemaphorePermit>,
}

impl LookUp {
    fn begin(host: &str, place: Option<OwnedSemaphorePermit>, under_way: &mut HashMap<String, Told>) -> (Self, Told) {
        let (tell, told) = watch::channel(None);
        under_way.insert(host.to_owned(), told.clone());
        let looks = Self {
            name: host.to_owned(),
            tell,
            _place: place,
        };

        (looks, told)
    }
}

impl Drop for LookUp {
    fn drop(&mut self) {
        UNDER_WAY
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

/// Looks names up for the HTTP client, each once at a time.
#[derive(Debug, Clone)]
pub(crate) enum Names {
    /// Those of the email services, which this package's own code names.
    Known,
    /// Those that a person names: they are judged as a mail server's is, with the servers that whoever
    /// runs the application named as their own ([`Inside::at`] the port that is called).
    Named(Inside),
    /// Those that came with a mail, which may lead to no server inside at all. They have a few places of their
    /// own, so that nobody's mail keeps a person's server from being looked up.
    Strange,
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let (own, places) = match self {
            Self::Known => (None, None),
            Self::Named(inside) => (Some(inside.names(&host)), None),
            Self::Strange => (Some(false), Some(&*STRANGE)),
        };
        Box::pin(async move {
            let found = found(&host, places).await;
            let judged = match own {
                None if found.is_empty() => Err("its name could not be looked up"),
                None => Ok(found),
                Some(own) => judged(found, own, is_this_machine),
            };
            let addresses = judged.map_err(|why| {
                tracing::warn!(host, "Email: an address was refused: {why}");
                std::io::Error::other(why)
            })?;

            Ok(Box::new(addresses.into_iter().map(|address| SocketAddr::new(address, 0))) as Addrs)
        })
    }
}

/// Whether the server `host` on `port` may be asked at all, by its name: a name of the public internet,
/// or one of `MAILER_HOSTS_INSIDE`. An address in figures is looked up by nobody, so it is only taken
/// from that list. What a name stands for is judged when it is looked up.
pub(crate) fn may_be_asked(host: &str, port: u16, inside: &Inside) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(&host);

    is_public_name(host) || inside.holds(host, port)
}

/// What a name's addresses say of it: every one of them has to be public, unless the server is
/// one's own. A name that stands for one public address and one inside is refused, since nobody
/// chooses which is connected to. `is_ours` tells the addresses of this machine, a public one too.
fn judged(found: Vec<IpAddr>, own: bool, is_ours: impl Fn(IpAddr) -> bool) -> Result<Vec<IpAddr>, &'static str> {
    if found.is_empty() || found.len() > MOST_ADDRESSES {
        return Err("its name could not be looked up, or stands for too many addresses");
    }
    if !own && !found.iter().all(|found| is_public(*found) && !is_ours(*found)) {
        return Err(
            "its name leads to this server's own machine or network. If it is a server of your own, name it in \
             MAILER_HOSTS_INSIDE",
        );
    }

    Ok(found)
}

/// Whether `address` is one of this machine's own: then the system would call it from that very address.
/// A machine can have a public one, and what listens there for the machine alone would answer. To ask
/// for it sends nothing.
fn is_this_machine(address: IpAddr) -> bool {
    let any: IpAddr = match address {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };

    UdpSocket::bind((any, 0))
        .and_then(|socket| {
            // Any port will do, since nothing is sent to it.
            socket.connect((address, 9))?;
            socket.local_addr()
        })
        .is_ok_and(|from| from.ip() == address)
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

/// Has every look-up of `name` wait until the one it gives is dropped.
#[cfg(test)]
pub(crate) fn never_found(name: &str) -> LookUp {
    LookUp::begin(name, None, &mut UNDER_WAY.lock().unwrap()).0
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::task::Poll;

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Asks for `host` and goes away before there is an answer.
    fn asks_and_ends(host: &str) -> tokio::runtime::Runtime {
        let first = runtime();
        let mut asked = Box::pin(found(host, None));
        first.block_on(async { assert!(is_waiting(asked.as_mut()).await) });

        first
    }

    async fn is_waiting(mut asked: Pin<&mut impl Future<Output = Vec<IpAddr>>>) -> bool {
        poll_fn(|context| Poll::Ready(asked.as_mut().poll(context).is_pending())).await
    }

    /// Each test of an application has a runtime of its own, and the look-ups under way are all of one program.
    #[test]
    fn who_waits_for_a_look_up_that_ended_with_its_runtime_looks_anew() {
        let host = "127.0.0.2";
        let first = asks_and_ends(host);
        let second = runtime();
        let mut asked = Box::pin(found(host, None));
        second.block_on(async { assert!(is_waiting(asked.as_mut()).await) });
        drop(first);

        assert_eq!(second.block_on(asked), [host.parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn a_look_up_that_never_began_is_waited_for_by_nobody() {
        let host = "127.0.0.3";
        drop(asks_and_ends(host));

        assert_eq!(runtime().block_on(found(host, None)), [host.parse::<IpAddr>().unwrap()]);
    }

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
        let at =
            |addresses: &[&str]| -> Vec<IpAddr> { addresses.iter().map(|address| address.parse().unwrap()).collect() };
        let no_ours = |_| false;

        assert!(judged(at(&["1.1.1.1", "2606:4700:4700::1111"]), false, no_ours).is_ok());
        for found in [
            at(&["127.0.0.1"]),
            at(&["1.1.1.1", "10.0.0.5"]),
            at(&["1.1.1.1", "::1"]),
        ] {
            assert!(
                judged(found.clone(), false, no_ours)
                    .unwrap_err()
                    .contains("own machine or network"),
                "{found:?}"
            );
            assert_eq!(judged(found.clone(), true, no_ours), Ok(found));
        }
        assert!(judged(Vec::new(), true, no_ours).is_err());
        assert!(judged(at(&["1.1.1.1"; 33]), false, no_ours).is_err());

        let ours = |address: IpAddr| address == Ipv4Addr::new(1, 1, 1, 1);
        assert!(judged(at(&["1.0.0.1"]), false, ours).is_ok());
        assert!(judged(at(&["1.0.0.1", "1.1.1.1"]), false, ours).is_err());
        assert!(judged(at(&["1.1.1.1"]), true, ours).is_ok());
    }

    #[test]
    fn an_address_of_this_machine_is_known_as_one() {
        assert!(is_this_machine("127.0.0.1".parse().unwrap()));
        assert!(!is_this_machine("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn a_server_in_figures_is_asked_only_when_it_was_named_as_ones_own() {
        let inside = Inside::read("files:8080,[::1]:443,10.0.0.7:443").unwrap();
        for (host, port) in [
            ("files.example.com", 443),
            ("Files.Example.com", 8443),
            ("files", 8080),
            ("[::1]", 443),
        ] {
            assert!(may_be_asked(host, port, &inside), "{host}:{port}");
        }
        for (host, port) in [
            ("127.0.0.1", 443),
            ("169.254.169.254", 80),
            ("[::1]", 80),
            ("[::ffff:10.0.0.7]", 443),
            ("2130706433", 443),
            ("localhost", 443),
            ("files", 443),
            ("10.0.0.7", 80),
        ] {
            assert!(!may_be_asked(host, port, &inside), "{host}:{port}");
        }
    }

    #[tokio::test]
    async fn a_name_is_looked_up_once_at_a_time_and_everybody_is_told() {
        let name = "slow.example.test";
        let looks = never_found(name);
        let asked: Vec<_> = (0..500).map(|_| tokio::spawn(found(name, None))).collect();
        tokio::task::yield_now().await;
        assert_eq!(UNDER_WAY.lock().unwrap().keys().filter(|one| *one == name).count(), 1);
        let address: IpAddr = "1.1.1.1".parse().unwrap();
        looks.tell.send(Some(vec![address])).unwrap();
        for one in asked {
            assert_eq!(one.await.unwrap(), [address]);
        }
        drop(looks);
        assert!(!UNDER_WAY.lock().unwrap().contains_key(name));
    }

    /// For a test that takes all places for strange names, which are there once in a process.
    static ALL_PLACES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// An address in figures leads to itself, and nobody is asked for it.
    #[tokio::test]
    async fn names_that_come_with_mails_have_a_few_places_that_nobody_else_needs() {
        let _mine = ALL_PLACES.lock().await;
        let resolve = async |names: Names| names.resolve("1.1.1.1".parse().unwrap()).await.is_ok();
        assert!(resolve(Names::Strange).await);
        let places = u32::try_from(MOST_STRANGE).unwrap();
        let taken = Arc::clone(&STRANGE).acquire_many_owned(places).await.unwrap();
        assert!(!resolve(Names::Strange).await);
        assert!(resolve(Names::Named(Inside::default())).await && resolve(Names::Known).await);
        drop(taken);
        assert!(resolve(Names::Strange).await);
    }

    #[tokio::test]
    async fn the_http_client_is_told_only_addresses_that_may_be_asked() {
        let name = "leads-inside.example.test";
        let looks = never_found(name);
        looks.tell.send(Some(vec!["127.0.0.1".parse().unwrap()])).unwrap();
        let resolve = async |names: Names| names.resolve(name.parse().unwrap()).await.map(|found| found.count());

        assert!(resolve(Names::Named(Inside::default())).await.is_err());
        assert_eq!(
            resolve(Names::Named(Inside::read(&format!("{name}:80")).unwrap()))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            resolve(Names::Known).await.unwrap(),
            1,
            "this package's own code named it"
        );
        let inside = Inside::read(&format!("{name}:587,{name}:80,mail.corp:25")).unwrap();
        assert!(resolve(Names::Named(inside.clone().at(name, 80))).await.is_ok());
        assert!(
            resolve(Names::Named(inside.at("Leads-Inside.example.test", 443)))
                .await
                .is_err(),
            "it was named for other ports"
        );
    }

    #[tokio::test]
    async fn a_server_that_a_person_names_is_looked_up_beside_any_number_of_strange_ones() {
        let resolve = async |names: Names| {
            // No other test looks this one up.
            let found = names.resolve("127.0.0.8".parse().unwrap()).await;
            found.err().map(|error| error.to_string())
        };
        let inside = Inside::read("127.0.0.8:80").unwrap();
        let _mine = ALL_PLACES.lock().await;
        let held = Arc::clone(&STRANGE)
            .acquire_many_owned(u32::try_from(MOST_STRANGE).unwrap())
            .await
            .unwrap();
        let why = resolve(Names::Strange).await.unwrap();
        assert!(why.contains("could not be looked up"), "there is no place: {why}");
        assert_eq!(resolve(Names::Named(inside)).await, None);
        drop(held);
        let why = resolve(Names::Strange).await.unwrap();
        assert!(why.contains("own machine or network"), "whoever named it: {why}");
    }

    #[tokio::test]
    async fn names_that_come_with_a_mail_take_no_more_than_their_places() {
        let places = Arc::new(Semaphore::new(1));
        let _held = Arc::clone(&places).acquire_owned().await.unwrap();
        // No other test looks this one up: what one is told, all are.
        assert!(found("127.0.0.9", Some(&places)).await.is_empty(), "there is no place");
        assert!(!found("127.0.0.9", None).await.is_empty());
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
