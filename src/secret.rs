//! The passwords and keys of a connection: encrypted with the application's key, together with
//! what they were typed for.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use laravel::crypt;
use serde::{Deserialize, Serialize};

/// The values of a connection's fields, by the fields' keys.
pub(crate) type Values = BTreeMap<String, String>;

/// What is encrypted: the secrets, and the service and the settings they belong to. So a secret
/// that was typed for one server opens for no other, whoever wrote the other into the row.
#[derive(Serialize, Deserialize)]
struct Sealed {
    service: String,
    bound: Values,
    secrets: Values,
}

/// Encrypts `secrets` for `service` with the settings `bound`. `None` when there are none.
pub(crate) fn seal(service: &str, bound: &Values, secrets: &Values) -> laravel::Result<Option<String>> {
    if secrets.values().all(String::is_empty) {
        return Ok(None);
    }
    let sealed = Sealed {
        service: service.to_owned(),
        bound: bound.clone(),
        secrets: secrets.clone(),
    };

    crypt::encrypt(&sealed).map(Some)
}

/// The secrets in `sealed`, when they were typed for `service` with the settings `bound`.
///
/// `None` when they can't be read, because the application's key is another one now, and when
/// they were typed for something else. Either way they have to be typed again.
pub(crate) fn open(sealed: Option<&str>, service: &str, bound: &Values) -> Option<Values> {
    let Some(sealed) = sealed else {
        return Some(Values::new());
    };
    let sealed: Sealed = crypt::decrypt(sealed).ok()?;

    (sealed.service == service && same(&sealed.bound, bound)).then_some(sealed.secrets)
}

/// Whether two lists of settings are the same. One that isn't there is one that is empty: a
/// service gets a new field with an update, and nobody has filled it in yet.
pub(crate) fn same(one: &Values, other: &Values) -> bool {
    let holds = |these: &Values, those: &Values| {
        these
            .iter()
            .all(|(key, value)| those.get(key).map_or("", String::as_str) == value)
    };

    holds(one, other) && holds(other, one)
}

/// How much of a secret in a row gives it away, in bytes.
pub(crate) const PART: usize = 8;

/// Whether `text` repeats `secret` or a good part of it: as it is, or as a mail server is given it, in
/// base64 with the user's name in front.
pub(crate) fn is_in(text: &str, secret: &str) -> bool {
    let holds = |form: &[u8]| {
        !form.is_empty()
            && form
                .windows(PART.min(form.len()))
                .any(|part| text.as_bytes().windows(part.len()).any(|found| found == part))
    };

    holds(secret.as_bytes())
        // What stands in front moves a text by none, one or two places of the three that make four
        // letters. The letters at both ends hold something of the neighbours and are left out.
        || (0..3).any(|before| {
            let written = STANDARD_NO_PAD.encode([&vec![0; before], secret.as_bytes()].concat());
            let from = if before == 0 { 0 } else { 4 };
            let to = written.len() - written.len() % 4;

            from < to && to - from >= PART && holds(&written.as_bytes()[from..to])
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_found_as_it_is_and_as_a_mail_server_is_given_it() {
        let secret = "correct-horse-battery";
        for said in [
            "535 wrong password correct-horse-battery".to_owned(),
            "the key rrect-horse-ba… is unknown".to_owned(),
            format!(
                "bad line: AUTH PLAIN {}",
                STANDARD_NO_PAD.encode(format!("\0ada\0{secret}"))
            ),
            format!(
                "bad line: AUTH PLAIN {}",
                STANDARD_NO_PAD.encode(format!("\0bo\0{secret}"))
            ),
            format!(
                "bad line: AUTH PLAIN {}",
                STANDARD_NO_PAD.encode(format!("\0user\0{secret}"))
            ),
            format!("bad line: {}", STANDARD_NO_PAD.encode(secret)),
        ] {
            assert!(is_in(&said, secret), "{said}");
        }
        for said in ["", "535 5.7.8 the password is wrong", "correct your horse"] {
            assert!(!is_in(said, secret), "{said}");
        }
        assert!(is_in("no user with abc", "abc"));
        assert!(!is_in("anything", ""));
    }

    #[test]
    fn a_setting_that_is_empty_is_one_that_is_not_there() {
        let values = |pairs: &[(&str, &str)]| -> Values {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect()
        };
        let typed = values(&[("host", "smtp.example.com"), ("port", "")]);

        assert!(same(&typed, &values(&[("host", "smtp.example.com")])));
        assert!(same(&values(&[("host", "smtp.example.com")]), &typed));
        for other in [
            values(&[]),
            values(&[("host", "evil.example.com")]),
            values(&[("host", "smtp.example.com"), ("port", "25")]),
        ] {
            assert!(!same(&typed, &other) && !same(&other, &typed), "{other:?}");
        }
    }

    #[test]
    fn without_a_secret_nothing_is_kept_and_nothing_is_missing() {
        let empty: Values = [("password".to_owned(), String::new())].into();

        assert_eq!(seal("smtp", &Values::new(), &empty).unwrap(), None);
        assert_eq!(open(None, "smtp", &Values::new()), Some(Values::new()));
    }
}
