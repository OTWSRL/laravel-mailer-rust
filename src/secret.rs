//! The passwords and keys of a connection: encrypted with the application's key, together with
//! what they were typed for.

use std::collections::BTreeMap;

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

#[cfg(test)]
mod tests {
    use super::*;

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
