//! Asking an email service over HTTP: for this package's own services, and for one that an
//! application or another package brings.
//!
//! The rules are the same for every service, so they are written once. A key goes to the address
//! it was typed for and is carried on by no redirect. Nothing is asked twice behind the caller's
//! back. An answer is read up to a limit. And what a service answers, which may repeat the mail
//! or the key, reaches no log.
//!
//! ```ignore
//! let body = json!({ "to": letter.to()[0].email(), "text": letter.text() });
//! let request = http::client().post("https://api.pigeons.example/fly").token(settings.get("whistle")).json(body);
//! let answer = http::ask("Pigeon post", request).await?.accepted(|said| said["reason"].as_str().map(Into::into))?;
//!
//! Ok(SentMessage::new(answer["bird"].as_str().unwrap_or_default()))
//! ```

use std::sync::LazyLock;

use futures_util::StreamExt;
use laravel::http::client::{Client, Error, PendingRequest, reqwest};
use laravel::time::ToSpan;
use serde_json::Value;

use crate::service::Failure;

/// The most of an answer that is read, in bytes. A service answers with an id or a sentence.
const MOST: usize = 64 * 1024;

static CLIENT: LazyLock<Client> = LazyLock::new(|| Client::for_provider().connect_timeout(4.seconds()));

/// The client to ask a service with: it follows no redirect and tries nothing again.
#[must_use]
pub fn client() -> &'static Client {
    &CLIENT
}

/// What a service answered.
pub struct Answer {
    service: String,
    status: u16,
    headers: laravel::http::HeaderMap,
    body: Vec<u8>,
}

/// Without the body and the headers.
impl std::fmt::Debug for Answer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Answer")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Asks `service`, named as people call it, and reads its answer.
///
/// # Errors
///
/// Fails when no connection was made, which is [`not_now`](Failure::not_now), and when the
/// connection broke or ran out of time after that, which is [`not_known`](Failure::not_known).
pub async fn ask(service: &str, request: PendingRequest) -> Result<Answer, Failure> {
    let answer = request
        .redact_url()
        .stream()
        .await
        .map_err(|error| unanswered(service, &error))?;
    let status = answer.status().as_u16();
    let headers = answer.headers().clone();
    let mut body = Vec::new();
    let mut chunks = answer.chunks();
    while body.len() < MOST {
        match chunks.next().await {
            Some(Ok(chunk)) => body.extend_from_slice(&chunk[..chunk.len().min(MOST - body.len())]),
            // The status has been read, and it says whether the mail was taken.
            Some(Err(_)) | None => break,
        }
    }

    Ok(Answer {
        service: service.to_owned(),
        status,
        headers,
        body,
    })
}

/// A request that got no answer: never sent, or sent and then nothing.
fn unanswered(service: &str, error: &Error) -> Failure {
    let connected = match error {
        Error::Connection(connection) => !std::error::Error::source(connection)
            .and_then(|source| source.downcast_ref::<reqwest::Error>())
            .is_some_and(reqwest::Error::is_connect),
        // It wasn't written, so it wasn't sent: a key with a line break in it, say.
        _ => {
            return Failure::not_now(format!(
                "What is typed for this connection can't be sent to {service}. Type its key again."
            ));
        }
    };
    if connected {
        Failure::not_known(format!(
            "The connection to {service} broke before it answered, so the mail may have gone."
        ))
    } else {
        Failure::not_now(format!("{service} couldn't be reached."))
    }
}

impl Answer {
    /// The status, such as 200.
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    /// A header of the answer.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The answer's JSON when the service took the mail, `null` when it said yes and nothing that
    /// can be read. `words` finds the service's own words in the JSON of a "no".
    ///
    /// # Errors
    ///
    /// Fails when the service didn't take the mail, and says how that ended by the status: a
    /// key it doesn't accept, a wish to wait and a redirect are for now; a service that failed
    /// (500, 502, 504) may have taken it; anything else is a refusal of this mail.
    pub fn accepted(self, words: impl FnOnce(&Value) -> Option<String>) -> Result<Value, Failure> {
        let said: Value = serde_json::from_slice(&self.body).unwrap_or_default();
        if (200..300).contains(&self.status) {
            return Ok(said);
        }

        let (service, status) = (&self.service, self.status);
        let failure = match status {
            300..=399 => Failure::not_now(format!(
                "{service} answered with another address, which isn't followed (HTTP {status})."
            )),
            401 | 403 => Failure::not_now(format!(
                "{service} didn't accept the key, or the key may not send this mail (HTTP {status})."
            )),
            408 | 409 | 425 | 429 | 503 => {
                Failure::not_now(format!("{service} can't take the mail right now (HTTP {status})."))
            }
            500.. => Failure::not_known(format!(
                "{service} failed, and the mail may have gone all the same (HTTP {status})."
            )),
            _ => Failure::refused(format!("{service} refused the mail (HTTP {status}).")),
        };

        Err(match words(&said) {
            Some(words) => failure.said(words),
            None => failure,
        })
    }
}

/// The text under `key` of a service's answer.
pub(crate) fn text_of(answer: &Value, key: &str) -> Option<String> {
    answer.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::service::End;

    fn answer(status: u16, body: &[u8]) -> Answer {
        Answer {
            service: "Pigeon post".to_owned(),
            status,
            headers: Default::default(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn a_status_says_how_a_try_ended() {
        for (status, end) in [
            (301, End::NotNow),
            (400, End::Refused),
            (401, End::NotNow),
            (403, End::NotNow),
            (404, End::Refused),
            (408, End::NotNow),
            (413, End::Refused),
            (422, End::Refused),
            (429, End::NotNow),
            (500, End::NotKnown),
            (502, End::NotKnown),
            (503, End::NotNow),
            (504, End::NotKnown),
        ] {
            let failure = answer(status, br#"{"message":"no, s3cret"}"#)
                .accepted(|said| text_of(said, "message"))
                .unwrap_err();
            assert_eq!(failure.end(), end, "{status}");
            assert!(failure.why().contains(&format!("HTTP {status}")), "{failure}");
            assert!(!failure.why().contains("s3cret"), "{failure}");
            assert_eq!(failure.words(), Some("no, s3cret"));
        }
    }

    #[test]
    fn a_yes_is_a_yes_whatever_comes_with_it() {
        assert_eq!(
            answer(200, br#"{"id":"7"}"#).accepted(|_| None).unwrap(),
            json!({"id": "7"})
        );
        assert_eq!(answer(202, b"").accepted(|_| None).unwrap(), Value::Null);
        assert_eq!(answer(200, b"<html>").accepted(|_| None).unwrap(), Value::Null);
    }
}
