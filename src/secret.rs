//! The passwords and keys of a connection: encrypted with the application's key, together with
//! what they were typed for.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use base64::Engine;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use hmac::{Hmac, KeyInit, Mac};
use laravel::crypt;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::token;

/// The values of a connection's fields, by the fields' keys.
pub(crate) type Values = BTreeMap<String, String>;

/// What only whoever has the `key` can make of a `text`.
pub(crate) fn keyed(key: &[u8], text: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length");
    mac.update(text);

    mac.finalize().into_bytes().to_vec()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// What is encrypted: the secrets, and the service and the settings they were typed with. So a secret
/// that was typed for one server opens for no other, whoever wrote the other into the row.
///
/// All the settings are in it, and which of them say where the secrets go is looked at when they are
/// needed: a service may name others with its next version.
#[derive(Serialize, Deserialize)]
struct Sealed {
    service: String,
    bound: Values,
    secrets: Values,
}

/// Encrypts `secrets` for `service`, typed with `settings`. `None` when there are none.
pub(crate) fn seal(service: &str, settings: &Values, secrets: &Values) -> laravel::Result<Option<String>> {
    if secrets.values().all(String::is_empty) {
        return Ok(None);
    }
    let sealed = Sealed {
        service: service.to_owned(),
        bound: settings.clone(),
        secrets: secrets.clone(),
    };

    crypt::encrypt(&sealed).map(Some)
}

/// The secrets of a connection, and what they were typed with.
pub(crate) struct Opened {
    /// `None` when there are no secrets, which go nowhere.
    settings: Option<Values>,
    pub(crate) secrets: Values,
}

impl Opened {
    /// Whether they were typed for `settings`: every one of the fields `telling`, which say where the
    /// secrets go, is as it was then.
    pub(crate) fn is_for<'a>(&self, settings: &Values, mut telling: impl Iterator<Item = &'a str>) -> bool {
        let Some(then) = &self.settings else {
            return true;
        };
        let of = |settings: &Values, key: &str| settings.get(key).cloned().unwrap_or_default();

        telling.all(|key| of(then, key) == of(settings, key))
    }

    /// The settings they were typed with.
    pub(crate) fn typed_with(&self) -> &Values {
        static NONE: Values = Values::new();

        self.settings.as_ref().unwrap_or(&NONE)
    }
}

/// The secrets in `sealed`, or `None` when they can't be read, because the application's key is another one
/// now or they are another service's. Then they have to be typed again.
pub(crate) fn open(sealed: Option<&str>, service: &str) -> Option<Opened> {
    let Some(sealed) = sealed else {
        return Some(Opened {
            settings: None,
            secrets: Values::new(),
        });
    };
    let sealed: Sealed = crypt::decrypt(sealed).ok()?;

    (sealed.service == service).then_some(Opened {
        settings: Some(sealed.bound),
        secrets: sealed.secrets,
    })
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

/// How many letters of a secret give it away, wherever they stand in a text: two of three, and no more than
/// this many.
const PART: usize = 8;

/// How many of them have to stand in a row to count. Fewer stand in any two texts.
const RUN: usize = 4;

/// Whether `text` repeats `secret` or a good part of it, however it is written: with other signs or none
/// between its letters, in capitals, in pieces, as an address or a program writes signs, in base64 as a
/// mail server is given it, or as the numbers of its bytes.
pub(crate) fn is_in(text: &str, secret: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let bare = bare(secret);

    readings(text)
        .iter()
        .any(|reading| reading.contains(secret) || holds(&self::bare(reading), &bare))
}

/// Whether a text can't hold `secret` by chance: one that is a short word in small letters stands in many a
/// sentence, and to hide the sentence would say that one of its words is the secret.
pub(crate) fn is_telling(secret: &str) -> bool {
    secret.chars().count() >= PART || !secret.chars().all(|letter| letter.is_ascii_lowercase())
}

/// The letters and digits of `text`, the letters small.
fn bare(text: &str) -> Vec<char> {
    text.chars()
        .filter(|letter| letter.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether the letters of `text` hold enough of `secret`: all of a short one, or a good [`PART`] in runs of
/// [`RUN`] or more.
fn holds(text: &[char], secret: &[char]) -> bool {
    if secret.len() < RUN {
        return false;
    }
    if secret.len() < PART {
        return text.windows(secret.len()).any(|part| part == secret);
    }
    let there: BTreeSet<&[char]> = text.windows(RUN).collect();
    let mut held = 0;
    let mut end = 0;
    for (at, run) in secret.windows(RUN).enumerate() {
        if there.contains(run) {
            held += at + RUN - end.max(at);
            end = at + RUN;
        }
    }

    held >= PART.min(secret.len() * 2 / 3)
}

/// `text` as it stands, and as each way of writing something down reads it.
fn readings(text: &str) -> Vec<String> {
    let mut readings = vec![text.to_owned(), token::written_out(text)];
    for read in readings.clone() {
        // What stands in front moves a text by none to three of the four letters that make three bytes.
        readings.extend((0..4).map(|from| from_base64(&read, from)));
        readings.push(from_numbers(&read, 16));
        readings.push(from_numbers(&read, 10));
    }

    readings
}

/// What the runs of `text` say that may be base64, each from its letter `from` on.
fn from_base64(text: &str, from: usize) -> String {
    let is_of_it = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '/' | '-' | '_');
    let mut bytes = Vec::new();
    for run in text.split(|letter| !is_of_it(letter)) {
        let run = run.replace('-', "+").replace('_', "/");
        let run = run.get(from..).unwrap_or_default();
        // The letters behind the last four hold bytes of their own.
        for length in [run.len() - run.len() % 4, run.len()] {
            if let Ok(said) = LENIENT.decode(&run[..length]) {
                bytes.extend(said);
            }
        }
    }

    String::from_utf8_lossy(&bytes).into_owned()
}

/// Base64 without its end, whatever the last letter holds beside its byte.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// What the numbers in `text` say when each is a byte, or several one after the other in hexadecimal:
/// `73337265`, `73:33:72:65`, `0x73, 0x33`, `[115, 51]`.
fn from_numbers(text: &str, base: u32) -> String {
    let mut bytes = Vec::new();
    for number in text.split(|letter: char| !letter.is_ascii_alphanumeric()) {
        let number = number.trim_start_matches("0x").trim_start_matches(['x', 'X']);
        if base == 10 {
            bytes.extend(number.parse::<u8>());
        } else if number.is_ascii() && number.len().is_multiple_of(2) {
            let read = (0..number.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&number[at..at + 2], base));
            bytes.extend(read.collect::<Result<Vec<_>, _>>().unwrap_or_default());
        }
    }

    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE};

    use super::*;

    /// `secret` in many forms that a service or a library may repeat it in.
    fn forms(secret: &str) -> Vec<String> {
        let bytes = secret.as_bytes();
        let each = |form: fn(&u8) -> String, between: &str| bytes.iter().map(form).collect::<Vec<_>>().join(between);
        let spaced = |by: &str| secret.chars().map(String::from).collect::<Vec<_>>().join(by);
        let pieces: Vec<String> = secret
            .chars()
            .collect::<Vec<_>>()
            .chunks(7)
            .map(String::from_iter)
            .collect();
        let hex = each(|byte| format!("{byte:02x}"), "");
        let mut forms = vec![
            secret.to_owned(),
            secret.to_uppercase(),
            spaced(" "),
            spaced("-"),
            pieces.join(" and "),
            hex.to_uppercase(),
            hex,
            each(|byte| format!("{byte:02x}"), ":"),
            each(|byte| format!("0x{byte:02X}"), ", "),
            each(|byte| format!("%{byte:02X}"), ""),
            each(|byte| format!("%25{byte:02X}"), ""),
            each(|byte| format!("\\x{byte:02x}"), ""),
            secret
                .chars()
                .map(|letter| format!("&#{};", u32::from(letter)))
                .collect(),
            secret
                .chars()
                .map(|letter| format!("&#x{:x};", u32::from(letter)))
                .collect(),
            secret
                .chars()
                .map(|letter| format!("\\u{:04x}", u32::from(letter)))
                .collect(),
            format!("{bytes:?}"),
        ];
        for user in ["", "a", "bo", "ada", "adam", "adams", "someone@example.com"] {
            forms.push(STANDARD_NO_PAD.encode(format!("\0{user}\0{secret}")));
            forms.push(STANDARD.encode(format!("{user}:{secret}")));
            forms.push(URL_SAFE.encode(format!("{user}{secret}?")));
        }

        forms
    }

    #[test]
    fn a_secret_is_found_however_it_is_written() {
        for secret in [
            "correct-horse-battery",
            "S3cret!",
            "k9Qz",
            "re_8dHk2LmPq0sTvWx4",
            "pässwörd-1",
        ] {
            for form in forms(secret) {
                let said = format!("535 5.7.8 no such line: {form} (try again)");
                assert!(is_in(&said, secret), "{secret} in {said}");
            }
        }
        assert!(is_in("the key rrect-horse-ba… is unknown", "correct-horse-battery"));
        assert!(is_in("the key corre…ttery is unknown", "correct-horse-battery"));
        assert!(is_in("no user with abc", "abc"));
        assert!(is_in("no $$!$$ here", "$$!$$"));
    }

    #[test]
    fn what_a_server_says_of_itself_holds_no_secret() {
        for said in [
            "",
            "535 5.7.8 Username and Password not accepted. For more information, go to \
             https://support.google.com/mail/?p=BadCredentials a640c23a62f3a-ab5c0 - gsmtp",
            "554 5.7.1 <ada@example.com>: Relay access denied",
            "452 4.3.1 Insufficient system resources (id 8f3c2d1e90ab7765)",
            "correct it",
        ] {
            for secret in ["correct-horse-battery", "S3cret!", "k9Qz", "re_8dHk2LmPq0sTvWx4", ""] {
                assert!(!is_in(said, secret), "{secret} in {said}");
            }
        }
        assert!(is_telling("k9qz") && is_telling("Abcd") && is_telling("password") && !is_telling("mail"));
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
        let opened = open(None, "smtp").unwrap();
        assert!(opened.secrets.is_empty() && opened.is_for(&Values::new(), ["host"].into_iter()));
    }
}
