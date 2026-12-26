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

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use laravel::http::client::{Client, Error, PendingRequest, reqwest};
use laravel::time::ToSpan;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config;
use crate::host::{self, Inside, Names};
use crate::service::Failure;

/// The most of an answer that is read, in bytes. A service answers with an id or a sentence.
const MOST: usize = 64 * 1024;

/// How long the rest of an answer is waited for, once its status is there. The status says whether the
/// mail was taken, and a service that lets its sentence drip must not bring the mail a second time.
const REST: Duration = Duration::from_secs(2);

static CLIENT: LazyLock<Client> = LazyLock::new(|| of(Names::Known));

/// Who named an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// Whoever runs the site, in a connection.
    Person,
    /// Whoever wrote the mail.
    Mail,
}

/// The client for addresses that somebody names, for each list of servers that are one's own. An
/// application has one list for as long as it runs, and that list without one of its servers.
static TO_NAMED: Mutex<Vec<(Inside, By, Client)>> = Mutex::new(Vec::new());

fn of(names: Names) -> Client {
    let names = Arc::new(names);

    Client::for_provider()
        .connect_timeout(4.seconds())
        .configure_transport(move |transport| transport.dns_resolver(Arc::clone(&names)))
}

/// Without the proxy an application may have in its environment: that one would look the name up itself,
/// and might be led elsewhere than where this side looked.
fn to_named(inside: Inside, by: By) -> Client {
    let mut clients = TO_NAMED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((.., client)) = clients.iter().find(|(of, whose, _)| *of == inside && *whose == by) {
        return client.clone();
    }
    let names = match by {
        By::Person => Names::Named(inside.clone()),
        By::Mail => Names::Strange,
    };
    let client = of(names).configure_transport(reqwest::ClientBuilder::no_proxy);
    clients.push((inside, by, client.clone()));

    client
}

/// The client to ask a service with: it follows no redirect and tries nothing again.
///
/// It is for a service whose address you wrote into your code. For one that a person types see
/// [`client_to`].
#[must_use]
pub fn client() -> &'static Client {
    &CLIENT
}

/// The client to ask `url` with, when a person or a mail named it.
///
/// Whoever may name an address could aim this server at its own machine and at the network behind it.
/// So this one connects only to the public internet, at exactly the addresses the name was judged by,
/// and to the servers that whoever runs the application named in `MAILER_HOSTS_INSIDE`. It follows no
/// redirect: judge the address it leads to by asking here again.
///
/// # Errors
///
/// Fails when `url` isn't an address on the web, or names a server that may not be asked. Which names
/// lead where inside is said in the application's log and not in the failure.
pub fn client_to(url: &str) -> Result<Client, Failure> {
    client_for(url, By::Person)
}

fn client_for(url: &str, by: By) -> Result<Client, Failure> {
    // The servers inside were named for the site's own mail, by who runs it. A stranger may have written the mail.
    let inside = match by {
        By::Person => config::inside(),
        By::Mail => Inside::default(),
    };
    let called = reqwest::Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| Some((url.host_str()?.to_owned(), url.port_or_known_default()?)))
        .filter(|(host, port)| host::may_be_asked(host, *port, &inside));

    called
        .map(|(host, port)| to_named(inside.at(&host, port), by))
        .ok_or_else(|| Failure::not_now("The address that is to be asked leads nowhere this site may go."))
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
    let read = async {
        while body.len() < MOST {
            match chunks.next().await {
                Some(Ok(chunk)) => body.extend_from_slice(&chunk[..chunk.len().min(MOST - body.len())]),
                Some(Err(_)) | None => break,
            }
        }
    };
    // With an error or without one, whole or not: what was read is enough.
    let _ = tokio::time::timeout(REST, read).await;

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
    /// Fails when the service didn't take the mail, and says how that ended by the status. Only 400, 413 and 422
    /// are about the mail itself, and refuse it for good. A service that failed (500, 502, 504) may have taken it.
    /// Everything else is for now: a key it doesn't accept, an account that isn't paid for, an address that isn't
    /// there, a wish to wait. The queue tries the mail again, and somebody may have mended it by then.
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
            402 => Failure::not_now(format!(
                "{service} takes no mail from this account until it is paid for (HTTP {status})."
            )),
            429 => Failure::busy(format!(
                "{service} was asked too often and can't take the mail right now (HTTP {status})."
            )),
            400 | 413 | 422 => Failure::refused(format!("{service} refused the mail (HTTP {status}).")),
            503 => Failure::not_now(format!("{service} can't take the mail right now (HTTP {status}).")),
            500.. => Failure::not_known(format!(
                "{service} failed, and the mail may have gone all the same (HTTP {status})."
            )),
            _ => Failure::not_now(format!("{service} can't take the mail right now (HTTP {status}).")),
        };

        Err(match words(&said) {
            Some(words) => failure.said(words),
            None => failure,
        })
    }
}

/// The most redirects of a file's address that are followed.
const MOST_MOVES: usize = 3;

/// So many bytes of a mail's files are kept without a share of the [`room`] there is: an invoice has fewer, and
/// a mail's own text may have more.
const SMALL: usize = 256 * 1024;

/// How much is taken of the room at once.
const SHARE: usize = 64 * 1024;

/// The most that the files of all mails take together in each copy of the application, but for [`SMALL`] of each.
const MOST_KEPT: usize = 100 * 1024 * 1024;

/// The room for the files of all mails, in shares.
pub(crate) fn room() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MOST_KEPT / SHARE))
}

/// What a mail keeps of files from the web, with its share of the room until it lets them go.
///
/// What counts is what has come. So an address that never answers holds nothing of what others need, and one that
/// lets its bytes drip holds those. Nobody waits for a share: they would keep what they have meanwhile, and wait for
/// one another.
pub(crate) struct Kept {
    room: Arc<Semaphore>,
    share: Option<OwnedSemaphorePermit>,
    bytes: usize,
}

impl Kept {
    pub(crate) const fn new(room: Arc<Semaphore>) -> Self {
        Self {
            room,
            share: None,
            bytes: 0,
        }
    }

    /// Whether there is room for `more` bytes.
    fn takes(&mut self, more: usize) -> bool {
        self.bytes += more;
        let needed = self.bytes.saturating_sub(SMALL).div_ceil(SHARE);
        let held = self.share.as_ref().map_or(0, OwnedSemaphorePermit::num_permits);
        let Ok(missing) = u32::try_from(needed.saturating_sub(held)) else {
            return false;
        };
        if missing == 0 {
            return true;
        }
        let Ok(another) = Arc::clone(&self.room).try_acquire_many_owned(missing) else {
            return false;
        };
        match &mut self.share {
            Some(share) => share.merge(another),
            share => *share = Some(another),
        }

        true
    }
}

/// The file at `url`, which came with a mail, or `None` when it weighs more than `most` bytes.
///
/// Whoever wrote the mail may have let a stranger name the address. So each address it leads to is
/// judged like one that a person types, and none inside is reached, whatever the environment names.
pub(crate) async fn file(url: &str, most: usize, kept: &mut Kept) -> Result<Option<Vec<u8>>, Failure> {
    let unread = || Failure::not_now("A file that goes with the mail couldn't be fetched from its address.");
    let mut url = reqwest::Url::parse(url).map_err(|_| unread())?;
    for _ in 0..=MOST_MOVES {
        let answer = client_for(url.as_str(), By::Mail)?
            .get(url.as_str())
            .redact_url()
            .stream()
            .await
            .map_err(|_| unread())?;
        if answer.status().is_redirection() {
            let next = answer.header("location").and_then(|to| url.join(to).ok());
            url = next.filter(|next| next.scheme() == "https").ok_or_else(unread)?;
            continue;
        }
        if !answer.status().is_success() {
            return Err(unread());
        }
        let mut data = Vec::new();
        let mut chunks = answer.chunks();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| unread())?;
            if data.len() + chunk.len() > most {
                return Ok(None);
            }
            if !kept.takes(chunk.len()) {
                return Err(Failure::not_now(
                    "This site has too many large files at once on their way with emails, so there was no room for \
                     this one's.",
                ));
            }
            data.extend_from_slice(&chunk);
        }

        return Ok(Some(data));
    }

    Err(unread())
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
    fn a_mail_takes_room_for_what_has_come_and_gives_all_of_it_back() {
        let room = room();
        let free = || room.available_permits() * SHARE;
        let mut kept = Kept::new(Arc::clone(&room));
        assert!(kept.takes(SMALL) && free() == MOST_KEPT, "a small file needs none");
        assert!(kept.takes(1) && free() == MOST_KEPT - SHARE);
        assert!(kept.takes(SHARE - 1) && free() == MOST_KEPT - SHARE);
        assert!(kept.takes(10 * SHARE) && free() == MOST_KEPT - 11 * SHARE);

        let mut other = Kept::new(Arc::clone(&room));
        assert!(!other.takes(MOST_KEPT + SMALL), "there isn't so much");
        assert_eq!(free(), MOST_KEPT - 11 * SHARE, "and nothing is held for it");
        drop((kept, other));
        assert_eq!(free(), MOST_KEPT);
    }

    #[laravel::test]
    async fn a_file_is_read_no_further_than_it_may_weigh() -> laravel::Result<()> {
        application()
            .scope(async || {
                let url = "https://files.example.com/file.txt";
                let _http = laravel::http::client::fake()
                    .with(url, laravel::http::client::response().body("eleven byte"))
                    .prevent_stray_requests();
                let weighs = async |most| {
                    let read = file(url, most, &mut Kept::new(room())).await;
                    read.map(|data| data.map(|data| data.len()))
                };
                assert_eq!(weighs(11).await.unwrap(), Some(11));
                assert_eq!(weighs(10).await.unwrap(), None);

                Ok(())
            })
            .await
    }

    fn application() -> laravel::Application {
        laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_config(|config, _| {
                config.set(config::MailerConfig {
                    take_over: true,
                    hosts_inside: String::new(),
                    instead_of: String::new(),
                    ca_file: String::new(),
                    timezone: "UTC".to_owned(),
                    contents_mb: 500,
                });
            })
            .create()
    }

    /// Whoever wrote the mail named the first address, and the first server names the next one.
    #[laravel::test]
    async fn a_file_is_followed_to_encrypted_addresses_only() -> laravel::Result<()> {
        use laravel::http::client::{self, response};

        application()
            .scope(async || {
                let begin = "https://files.example.com/file.txt";
                for (next, is_followed) in [
                    ("https://cdn.example.com/file.txt", true),
                    ("http://cdn.example.com/file.txt", false),
                    ("ftp://cdn.example.com/file.txt", false),
                    ("https://10.0.0.7/file.txt", false),
                ] {
                    let http = client::fake()
                        .with(begin, response().status(302).header("Location", next))
                        .with("*", response().body("its bytes"));
                    let read = file(begin, 100, &mut Kept::new(room())).await;
                    assert_eq!(read.is_ok_and(|read| read.is_some()), is_followed, "{next}");
                    http.assert_sent_count(if is_followed { 2 } else { 1 });
                }

                Ok(())
            })
            .await
    }

    #[laravel::test]
    async fn no_more_of_an_answer_is_kept_than_a_sentence_needs() -> laravel::Result<()> {
        application()
            .scope(async || {
                let _http = laravel::http::client::fake()
                    .with("*", laravel::http::client::response().body("coo ".repeat(100_000)));
                let answer = ask("Pigeon post", client().post("https://api.pigeons.example/fly"))
                    .await
                    .unwrap();
                assert_eq!(answer.body.len(), MOST);

                Ok(())
            })
            .await
    }

    #[test]
    fn a_status_says_how_a_try_ended() {
        for (status, end) in [
            (301, End::NotNow),
            (400, End::Refused),
            (401, End::NotNow),
            (403, End::NotNow),
            (404, End::NotNow),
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
