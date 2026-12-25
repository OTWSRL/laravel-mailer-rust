//! The mailer `connections`: what happens to a mail the application sends.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;
use laravel::mail::{Address, Email, SentMessage, Transport, TransportOption};
use laravel_queue::queue::delivery::Refused;
use serde::{Deserialize, Serialize};

use crate::letter::Letter;
use crate::log::{self, Outcome, Status};
use crate::own;
use crate::service::{End, Failure, Mailer};
use crate::store::{self, Choices, Connection, State};

/// How long there is for a small mail, for the main connection and its backup together. Whoever
/// waits for a sign-in code is given fifteen seconds for the whole of it, and the entry in the
/// log is written in them too. A connection without a backup behind it has them alone.
const TRIES: Duration = Duration::from_secs(12);

/// How much longer a connection has for each of so many bytes: a line that carries 12 megabits a second.
const FOR_A_SECOND: usize = 1_500_000;

/// The most it has for a mail with large files: a queue's worker gives a mail a minute.
const LONGEST_TRY: Duration = Duration::from_secs(25);

/// The driver, which holds nothing: what is set up is read with every mail, so a change counts
/// at once in every copy of the application and in every worker.
pub(crate) struct Connections;

impl Transport for Connections {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        send(email).await
    }
}

/// Marks a test email: it goes through the connection it names and through no other, whatever the
/// settings say. Only this package's own screen writes it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Test {
    pub(crate) connection: i64,
}

impl TransportOption for Test {
    const NAME: &'static str = "mailer.test";
}

/// Marks a mail that is a logged one sent again, by the logged one's entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Repeats {
    pub(crate) entry: i64,
}

impl TransportOption for Repeats {
    const NAME: &'static str = "mailer.repeats";
}

tokio::task_local! {
    static BEFORE: State;
}

/// Runs `sending` with the settings and connections as they were in `before`, whatever they are now:
/// for the word to whoever changed them.
pub(crate) async fn as_before<T>(before: State, sending: impl Future<Output = T>) -> T {
    BEFORE.scope(before, sending).await
}

async fn send(email: &Email) -> laravel::Result<SentMessage> {
    let test: Option<Test> = email.option()?;
    let state = match BEFORE.try_with(Clone::clone) {
        Ok(before) => Ok(before),
        Err(_) => store::state(test.map(|test| test.connection)).await,
    };
    let state = match state {
        Ok(state) => state,
        // The package was put online and its migrations haven't run: the application's mail goes
        // as it went before. Any other failure is one: to hand the mail to the application's own
        // mailer then could write a sign-in code into the log.
        Err(error) => {
            if test.is_none() && matches!(store::is_installed().await, Ok(false)) {
                tracing::warn!(
                    "Email: the tables of the email package aren't there yet. Run the application's `migrate`"
                );
                return own::send(email).await;
            }
            return Err(error.context("the mail settings can't be read, so the mail wasn't sent"));
        }
    };

    if let Some(test) = test {
        let named = Named::of(&state, Some(test.connection));
        return through(email, &state.choices, &[named]).await;
    }
    if state.choices.stopped {
        log::write(email, &state.choices, Outcome::of(Status::Stopped)).await;
        return Ok(SentMessage::default());
    }
    if state.choices.main.is_none() {
        return own::send(email).await;
    }
    let mut named = vec![Named::of(&state, state.choices.main)];
    if state.choices.backup.is_some() && state.choices.backup != state.choices.main {
        named.push(Named::of(&state, state.choices.backup));
    }

    through(email, &state.choices, &named).await
}

/// A connection the settings name, which may be gone.
struct Named<'a> {
    id: Option<i64>,
    connection: Option<&'a Connection>,
}

impl<'a> Named<'a> {
    fn of(state: &'a State, id: Option<i64>) -> Self {
        Self {
            id,
            connection: state.connection(id),
        }
    }

    fn name(&self) -> String {
        match (self.connection, self.id) {
            (Some(connection), _) => connection.name.clone(),
            (None, Some(id)) => format!("Connection {id}"),
            (None, None) => "Connection".to_owned(),
        }
    }
}

/// Gives the mail to one connection after the other until one takes it, and writes down what
/// came of it.
async fn through(email: &Email, choices: &Choices, named: &[Named<'_>]) -> laravel::Result<SentMessage> {
    let letter = Letter::new(email, sender(choices, email.from(), &laravel::config().mail.from));
    let mailer = laravel::resolve::<Mailer>().await?;
    let patience = patience(letter.weight().await, named.len());

    let mut tried = Vec::with_capacity(named.len());
    for one in named {
        match attempt(&mailer, one, &letter, patience).await {
            Ok(sent) => {
                let outcome = Outcome {
                    connection: one.id,
                    service_id: sent.id().map(ToOwned::to_owned),
                    problem: (!tried.is_empty()).then(|| told(&tried)),
                    ..Outcome::of(Status::Sent)
                };
                log::write(email, choices, outcome).await;
                return Ok(sent);
            }
            Err(failure) => {
                tracing::warn!(
                    mail = email.id(),
                    connection = one.name(),
                    end = ?failure.end(),
                    why = failure.why(),
                    "Email: a connection didn't take a mail"
                );
                tried.push((one.name(), failure));
            }
        }
    }

    let unsure = tried.iter().any(|(_, failure)| failure.end() == End::NotKnown);
    let outcome = Outcome {
        connection: named.first().and_then(|one| one.id),
        problem: Some(told(&tried)),
        ..Outcome::of(if unsure { Status::Unsure } else { Status::Failed })
    };
    log::write(email, choices, outcome).await;

    Err(Unsent::of(tried))
}

/// One connection's turn. Its service is another's code: it may fail, take for ever or panic, and
/// each of them is a failure to go on from.
async fn attempt(
    mailer: &Mailer,
    named: &Named<'_>,
    letter: &Letter<'_>,
    patience: Duration,
) -> Result<SentMessage, Failure> {
    let connection = named
        .connection
        .ok_or_else(|| Failure::not_now("The connection the mail settings name isn't there any more."))?;
    let (service, settings) = connection.ready(mailer).map_err(|why| Failure::not_now(why.said()))?;

    let sending = AssertUnwindSafe(async { service.send(&settings, letter).await }).catch_unwind();
    match tokio::time::timeout(patience, sending).await {
        Ok(Ok(ended)) => ended.map_err(|failure| failure.without(letter.subject())),
        Ok(Err(_)) => Err(Failure::not_known(format!(
            "{} broke down while it was sending, so the mail may have gone.",
            service.label
        ))),
        Err(_) => Err(Failure::not_known(format!(
            "{} didn't answer in {} seconds, so the mail may have gone.",
            service.label,
            patience.as_secs()
        ))),
    }
}

/// How long each of `connections` has for a mail of `weight` bytes.
fn patience(weight: usize, connections: usize) -> Duration {
    let more = u64::try_from(weight / FOR_A_SECOND).unwrap_or(u64::MAX);
    let each = if connections > 1 { TRIES / 2 } else { TRIES };

    each.saturating_add(Duration::from_secs(more)).min(LONGEST_TRY)
}

/// Who a mail is from: the sender the settings name, for a mail that carries the application's
/// own, and for every mail when they say so.
fn sender(choices: &Choices, from: &Address, own: &Address) -> Address {
    if !choices.from_always && !from.email().eq_ignore_ascii_case(own.email()) {
        return from.clone();
    }
    let address = if choices.from_address.is_empty() {
        from.email()
    } else {
        &choices.from_address
    };
    let name = if choices.from_name.is_empty() {
        from.name()
    } else {
        Some(choices.from_name.as_str())
    };

    match name {
        Some(name) => Address::new(address).with_name(name),
        None => Address::new(address),
    }
}

/// What was tried and why it failed, in a line for people.
fn told(tried: &[(String, Failure)]) -> String {
    let lines: Vec<String> = tried
        .iter()
        .map(|(name, failure)| format!("{name}: {failure}"))
        .collect();

    lines.join(" ")
}

/// A mail that no connection took.
///
/// Its text is ours, with the services' numbers: a queue keeps it with the job and an application
/// writes it into its log. The services' own words are in none of that.
pub(crate) struct Unsent {
    tried: Vec<(String, Failure)>,
    /// There when every connection refused this mail for good. The framework's queue looks for it
    /// among an error's causes, and tries no more.
    refused: Option<Refused>,
}

impl Unsent {
    pub(crate) fn of(tried: Vec<(String, Failure)>) -> laravel::Error {
        let refused = !tried.is_empty() && tried.iter().all(|(_, failure)| failure.end() == End::Refused);

        laravel::Error::new(
            500,
            Self {
                tried,
                refused: refused.then(|| Refused("no connection takes this mail".to_owned())),
            },
        )
    }

    /// What was tried and why it failed, in our words.
    pub(crate) fn told(&self) -> String {
        told(&self.tried)
    }

    /// The last connection's words, for the person who sent a test email through it.
    pub(crate) fn words(&self) -> Option<(&str, Option<&str>)> {
        self.tried.last().map(|(_, failure)| (failure.why(), failure.words()))
    }
}

impl fmt::Display for Unsent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "the mail wasn't sent. {}", told(&self.tried))
    }
}

impl fmt::Debug for Unsent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Unsent")
            .field("tried", &self.tried)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for Unsent {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.refused
            .as_ref()
            .map(|refused| refused as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_and_backup_fit_into_what_somebody_waits_for_a_code() {
        assert_eq!((patience(0, 1), patience(0, 2)), (TRIES, TRIES / 2));
        assert!(patience(100_000, 2) * 2 + Duration::from_secs(2) < Duration::from_secs(15));
        assert_eq!(patience(6_000_000, 2), Duration::from_secs(10));
        assert_eq!(patience(usize::MAX, 1), LONGEST_TRY);
        assert!(LONGEST_TRY * 2 < Duration::from_secs(60));
    }

    #[test]
    fn the_settings_sender_takes_the_place_of_the_applications_own() {
        let own = Address::new("site@example.test").with_name("The site");
        let shop = Address::new("shop@example.test").with_name("The shop");
        let choices = |address: &str, name: &str, always: bool| Choices {
            from_address: address.to_owned(),
            from_name: name.to_owned(),
            from_always: always,
            ..Choices::default()
        };

        assert_eq!(sender(&choices("", "", false), &own, &own), own);
        assert_eq!(sender(&choices("", "", true), &shop, &own), shop);
        let post = choices("post@example.test", "", false);
        assert_eq!(
            sender(&post, &own, &own),
            Address::new("post@example.test").with_name("The site")
        );
        assert_eq!(
            sender(&post, &shop, &own),
            shop,
            "a mail with a sender of its own keeps it"
        );
        let named = choices("post@example.test", "Post", true);
        assert_eq!(
            sender(&named, &shop, &own),
            Address::new("post@example.test").with_name("Post")
        );
        let bare = Address::new("SITE@example.test");
        assert_eq!(
            sender(&choices("", "Post", false), &bare, &own),
            bare.clone().with_name("Post")
        );
    }

    #[test]
    fn only_a_mail_every_connection_refused_is_given_up() {
        let named = |failure: Failure| ("One".to_owned(), failure);
        let is_final = |tried: Vec<(String, Failure)>| laravel_queue::queue::delivery::refused(&Unsent::of(tried));

        assert!(is_final(vec![
            named(Failure::refused("no")),
            named(Failure::refused("no"))
        ]));
        assert!(!is_final(vec![
            named(Failure::refused("no")),
            named(Failure::not_now("wait"))
        ]));
        assert!(!is_final(vec![
            named(Failure::not_known("?")),
            named(Failure::refused("no"))
        ]));
        assert!(!is_final(vec![]));
    }

    #[test]
    fn a_failure_names_the_connections_and_repeats_no_service() {
        let error = Unsent::of(vec![(
            "Main".to_owned(),
            Failure::refused("It refused the mail (HTTP 422).").said("the key s3cret is wrong"),
        )]);

        for printed in [format!("{error}"), format!("{error:#}"), format!("{error:?}")] {
            assert!(printed.contains("HTTP 422") && printed.contains("Main"), "{printed}");
            assert!(!printed.contains("s3cret"), "{printed}");
        }
    }
}
