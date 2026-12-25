//! Amazon SES, by its HTTP API (version 2), signed as every Amazon service asks (version 4).

use std::fmt::Write as _;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use laravel::mail::{Address, SentMessage};
use otwdesign_admin::Field;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::key_field;
use crate::http::{self, text_of};
use crate::letter::Letter;
use crate::service::{Failure, Problem, Service, Settings};

const LABEL: &str = "Amazon SES";
const PATH: &str = "/v2/email/outbound-emails";
const REGION: &str = "us-east-1";

/// The kinds of a "no" that has nothing to do with the mail, which SES gives the same number as
/// one that has: too many mails at once, or an account that may send none for now.
const NOT_THIS_MAIL: [&str; 7] = [
    "ThrottlingException",
    "TooManyRequestsException",
    "LimitExceededException",
    "SendingPausedException",
    "AccountSuspendedException",
    "MailFromDomainNotVerifiedException",
    // The configuration set isn't there, say.
    "NotFoundException",
];

/// The kind with which SES refuses a mail for what is in it, and one whose sender it doesn't know yet, or whose
/// recipient while the account is on trial. Only its words tell which.
const REJECTED: &str = "MessageRejected";
const NOT_VERIFIED: &str = "not verified";

pub(super) struct Ses;

impl Service for Ses {
    fn id(&self) -> &str {
        "ses"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            Field::text("key", "Access key ID")
                .required()
                .max(128)
                .help("Of a user in AWS IAM who may do ses:SendRawEmail and nothing more."),
            key_field(
                "secret",
                "Secret access key",
                "AWS shows it once, when the access key is made.",
            ),
            Field::text("region", "Region")
                .required()
                .max(32)
                .initial(REGION)
                .help("Where your sender is verified in SES, such as eu-west-1."),
            Field::text("set", "Configuration set")
                .max(64)
                .help("Only if you made one in SES, to follow what happens to your mail."),
        ]
    }

    /// It says how SES keeps count, and nothing of where the key goes.
    fn free(&self) -> &[&str] {
        &["set"]
    }

    /// The region stands in the address that is asked.
    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Problem>> {
        Ok(if is_region(settings.get("region")) {
            Ok(())
        } else {
            Err(Problem::field(
                "region",
                "Enter the region's name as AWS writes it, such as eu-west-1.",
            ))
        })
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        letter.says_when();
        let region = settings.get("region");
        if !is_region(region) {
            return Err(Failure::not_now(
                "The region of this connection can't be read. Type it again.",
            ));
        }
        let body = serde_json::to_vec(&body(settings.get("set"), letter).await?)
            .map_err(|_| Failure::refused("The mail can't be written out for Amazon SES."))?;
        let host = format!("email.{region}.amazonaws.com");
        let time = laravel::now().strftime("%Y%m%dT%H%M%SZ").to_string();
        let hash = hash_of(&body);
        let authorization = Signing {
            key: settings.get("key"),
            secret: settings.get("secret"),
            region,
            service: "ses",
            time: &time,
        }
        .of(&Asked {
            method: "POST",
            path: PATH,
            query: "",
            headers: &[
                ("content-type", "application/json"),
                ("host", &host),
                ("x-amz-content-sha256", &hash),
                ("x-amz-date", &time),
            ],
            body: &hash,
        });
        let request = http::client()
            .post(format!("https://{host}{PATH}"))
            .header("X-Amz-Date", &time)
            .header("X-Amz-Content-Sha256", &hash)
            .header("Authorization", &authorization)
            .body(body, "application/json");
        letter.handing_over();
        let answer = http::ask(LABEL, request).await?;
        let kind = answer.header("x-amzn-errortype").unwrap_or_default().to_owned();
        let status = answer.status();
        let said = answer.accepted(|said| text_of(said, "message").or_else(|| text_of(said, "Message")));
        let answer = match said {
            Err(failure) if is_about_the_account(&kind, failure.words().unwrap_or_default()) => {
                let words = failure.words().unwrap_or_default().to_owned();
                return Err(Failure::not_now(format!(
                    "{LABEL} takes no mail from this account right now (HTTP {status})."
                ))
                .said(words));
            }
            said => said?,
        };

        Ok(text_of(&answer, "MessageId").map_or_else(SentMessage::default, SentMessage::new))
    }
}

fn is_about_the_account(kind: &str, words: &str) -> bool {
    NOT_THIS_MAIL.iter().any(|known| kind.starts_with(known))
        || kind.starts_with(REJECTED) && words.to_lowercase().contains(NOT_VERIFIED)
}

/// `eu-west-1`, `us-gov-east-1`: letters, digits and hyphens, and so one part of a host's name.
fn is_region(region: &str) -> bool {
    let parts: Vec<&str> = region.split('-').collect();

    region.len() <= 32
        && parts.len() >= 3
        && parts.iter().all(|part| !part.is_empty())
        && region
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && region.starts_with(|first: char| first.is_ascii_lowercase())
}

async fn body(set: &str, letter: &Letter<'_>) -> Result<Value, Failure> {
    let bare =
        |addresses: &[Address]| -> Vec<String> { addresses.iter().map(|address| address.email().to_owned()).collect() };
    let mut body = json!({
        // Without the name: here it may hold no letters but ASCII's, and the mail itself says it.
        "FromEmailAddress": letter.from().email(),
        "Destination": {
            "ToAddresses": bare(letter.to()),
            "CcAddresses": bare(letter.cc()),
            "BccAddresses": bare(letter.bcc()),
        },
        "Content": { "Raw": { "Data": STANDARD.encode(letter.to_mime().await?) } },
    });
    if !set.is_empty() {
        body["ConfigurationSetName"] = set.into();
    }
    if !letter.tags().is_empty() {
        let tags = letter
            .tags()
            .iter()
            .map(|(name, value)| json!({ "Name": name, "Value": value }));
        body["EmailTags"] = tags.collect();
    }

    Ok(body)
}

/// Who signs, for which of Amazon's services, and when.
struct Signing<'a> {
    key: &'a str,
    secret: &'a str,
    region: &'a str,
    service: &'a str,
    /// `20260101T120000Z`
    time: &'a str,
}

/// A request as the signature covers it.
struct Asked<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a str,
    /// In the order of their names, which are in small letters.
    headers: &'a [(&'a str, &'a str)],
    /// The hash of the body.
    body: &'a str,
}

impl Signing<'_> {
    /// The `Authorization` header of a request: AWS Signature Version 4, by its four steps.
    fn of(&self, asked: &Asked<'_>) -> String {
        let names = asked
            .headers
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(";");
        let headers = asked.headers.iter().fold(String::new(), |mut lines, (name, value)| {
            let _ = writeln!(lines, "{name}:{value}");
            lines
        });
        let request = format!(
            "{}\n{}\n{}\n{headers}\n{names}\n{}",
            asked.method, asked.path, asked.query, asked.body
        );
        let day = &self.time[..8];
        let scope = format!("{day}/{}/{}/aws4_request", self.region, self.service);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
            self.time,
            hash_of(request.as_bytes())
        );
        let key = signing_key(self.secret, day, self.region, self.service);
        let signature = hex(&keyed(&key, to_sign.as_bytes()));

        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            self.key
        )
    }
}

fn hash_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn signing_key(secret: &str, day: &str, region: &str, service: &str) -> Vec<u8> {
    let mut key = format!("AWS4{secret}").into_bytes();
    for part in [day, region, service, "aws4_request"] {
        key = keyed(&key, part.as_bytes());
    }

    key
}

fn keyed(key: &[u8], text: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length");
    mac.update(text);

    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key that AWS prints in its own documentation of the signature.
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    #[test]
    fn the_signing_key_is_the_one_amazon_prints() {
        assert_eq!(
            hex(&signing_key(SECRET, "20150830", "us-east-1", "iam")),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    /// The request, and the signature of it, that AWS prints in its own documentation.
    #[test]
    fn a_request_is_signed_as_amazon_signs_its_example() {
        let authorization = Signing {
            key: "AKIDEXAMPLE",
            secret: SECRET,
            region: "us-east-1",
            service: "iam",
            time: "20150830T123600Z",
        }
        .of(&Asked {
            method: "GET",
            path: "/",
            query: "Action=ListUsers&Version=2010-05-08",
            headers: &[
                ("content-type", "application/x-www-form-urlencoded; charset=utf-8"),
                ("host", "iam.amazonaws.com"),
                ("x-amz-date", "20150830T123600Z"),
            ],
            body: &hash_of(b""),
        });

        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
    }

    #[test]
    fn a_region_is_one_part_of_a_hosts_name() {
        for region in ["us-east-1", "eu-central-2", "us-gov-west-1", "ap-southeast-7"] {
            assert!(is_region(region), "{region}");
        }
        for region in [
            "",
            "us",
            "us-east",
            "us-east-1.evil.test/",
            "US-EAST-1",
            "us-east-1@x",
            "-a-b-c",
            "a--b-1",
        ] {
            assert!(!is_region(region), "{region}");
        }
    }
}
