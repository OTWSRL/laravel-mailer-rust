//! The services this package brings. Each is a [`Service`](crate::Service) like one that an
//! application adds, and does nothing that one couldn't.

mod brevo;
mod mailgun;
mod postmark;
pub(crate) mod resend;
mod sendgrid;
mod ses;
#[cfg(feature = "smtp")]
mod smtp;

use laravel::mail::Address;
use otwdesign_admin::Field;
use serde_json::{Map, Value, json};

use crate::letter::Letter;
use crate::service::Mailer;

/// Adds them, in the order the form offers them.
pub(crate) fn add_to(mailer: &mut Mailer) {
    #[cfg(feature = "smtp")]
    mailer.service(smtp::Smtp);
    mailer
        .service(ses::Ses)
        .service(resend::Resend)
        .service(sendgrid::SendGrid)
        .service(mailgun::Mailgun)
        .service(postmark::Postmark)
        .service(brevo::Brevo);
}

/// Whether every certificate in `written` (PEM) is one that a connection can be set up with.
#[cfg(feature = "smtp")]
pub(crate) fn reads_certificates(written: &[u8]) -> bool {
    smtp::reads_certificates(written)
}

/// The same without SMTP: nothing uses them.
#[cfg(not(feature = "smtp"))]
pub(crate) const fn reads_certificates(_: &[u8]) -> bool {
    true
}

/// The field of a service's key, with where a person finds one.
fn key_field(key: &str, label: &str, help: &str) -> Field {
    Field::password(key, label).required().max(500).help(help)
}

/// Addresses as a mail's own lines write them, one text each: `"Ada" <ada@example.com>`.
fn written(addresses: &[Address]) -> Vec<String> {
    addresses.iter().map(ToString::to_string).collect()
}

/// An address as services that take one apart want it: `{"email": .., "name": ..}`.
fn apart(address: &Address) -> Value {
    match address.name().filter(|name| !name.is_empty()) {
        Some(name) => json!({ "email": address.email(), "name": name }),
        None => json!({ "email": address.email() }),
    }
}

/// The headers the application added, as an object of name and value. `None` when it added none.
fn headers_of(letter: &Letter<'_>) -> Option<Value> {
    let headers: Map<String, Value> = letter
        .headers()
        .iter()
        .map(|(name, value)| (name.clone(), value.clone().into()))
        .collect();

    (!headers.is_empty()).then(|| headers.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_packages_services_are_ones_that_could_be_added_from_outside() {
        let mut mailer = Mailer::default();
        add_to(&mut mailer);

        assert_eq!(mailer.problem(), None);
        let ids: Vec<&str> = mailer.services().iter().map(|service| service.id.as_str()).collect();
        let api = ["ses", "resend", "sendgrid", "mailgun", "postmark", "brevo"];
        #[cfg(feature = "smtp")]
        assert_eq!(ids, [&["smtp"], &api[..]].concat());
        #[cfg(not(feature = "smtp"))]
        assert_eq!(ids, api);
    }
}
