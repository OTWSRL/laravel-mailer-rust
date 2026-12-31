//! The mail server a manager types, which this server then connects to.
//!
//! It is taken and connected to by the admin's rules for every address that somebody types
//! ([`otwdesign_admin::outside`]): by a name of the public internet, and only when every address that name stands for is
//! one of the public internet's, at exactly the addresses that were looked at.
//!
//! Whoever runs the application names their own servers in the environment, which no manager
//! can: `MAILER_HOSTS_INSIDE=mail.corp:587,127.0.0.1:1025`.
//!
//! A [`Service`](crate::Service) with a server for a field asks here, as this package's SMTP does:
//! [`is_public_name`] and [`is_inside`] when what was typed is checked, and [`addresses`] right
//! before it connects, to nothing but what that gave.

use std::net::SocketAddr;

use otwdesign_admin::outside;
/// The admin's own question, for the field a mail server's name is typed into.
pub use otwdesign_admin::outside::is_public_name;

use crate::config;

/// Whether whoever runs the application named the server `host` on `port` as their own
/// (`MAILER_HOSTS_INSIDE`): one that may be inside the site's network, and that a password may go to
/// without encryption.
#[must_use]
pub fn is_inside(host: &str, port: u16) -> bool {
    config::inside().holds(None, host, port)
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
    outside::addresses(host, port, &config::inside()).await.ok()
}

#[cfg(test)]
mod tests {
    use otwdesign_admin::outside::{Outside, is_public};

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
        let inside = config::servers(" mail.corp:587, 127.0.0.1:1025,[::1]:25 , Mailpit:1025,").unwrap();

        assert!(inside.holds(None, "mail.corp", 587) && inside.holds(None, "127.0.0.1", 1025));
        assert!(inside.holds(None, "::1", 25) && inside.holds(None, "mailpit", 1025));
        for (host, port) in [
            ("mail.corp", 25),
            ("127.0.0.1", 6379),
            ("mail.corp.evil.test", 587),
            ("", 0),
        ] {
            assert!(!inside.holds(None, host, port), "{host}:{port}");
        }
        assert!(!config::servers("").unwrap().holds(None, "", 0));
        for wrong in [
            "mail.corp",
            "mail.corp:",
            "mail.corp:0",
            "mail.corp:99999",
            "*:25",
            "smtp://a:25",
            "a b:25",
        ] {
            let why = config::servers(wrong).unwrap_err();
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
    fn a_server_in_figures_is_asked_only_when_it_was_named_as_ones_own() {
        let rule = Outside::any().or(config::servers("files:8080,[::1]:443,10.0.0.7:443").unwrap());
        let may_be_asked = |host: &str, port: u16| rule.read(&format!("https://{host}:{port}/")).is_ok();
        for (host, port) in [
            ("files.example.com", 443),
            ("Files.Example.com", 8443),
            ("files", 8080),
            ("[::1]", 443),
        ] {
            assert!(may_be_asked(host, port), "{host}:{port}");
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
            assert!(!may_be_asked(host, port), "{host}:{port}");
        }
    }

    #[laravel::test]
    async fn a_server_is_connected_to_where_its_name_leads_outside_or_where_it_was_named() -> laravel::Result<()> {
        laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("MAILER_HOSTS_INSIDE", "127.0.0.1:1025")
            .with_config(|config, env| {
                config.discover(env!("CARGO_CRATE_NAME"), env);
            })
            .create()
            .scope(async || {
                for host in ["127.0.0.1", "localhost", "169.254.169.254", "::1", ""] {
                    assert_eq!(addresses(host, 25).await, None, "{host}");
                }
                assert!(is_inside("127.0.0.1", 1025) && !is_inside("127.0.0.1", 25));
                assert_eq!(
                    addresses("127.0.0.1", 1025).await,
                    Some(vec!["127.0.0.1:1025".parse().unwrap()])
                );

                Ok(())
            })
            .await
    }
}
