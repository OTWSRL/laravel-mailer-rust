//! The mailer `connections`: what happens to a mail the application sends.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use laravel::mail::{Address, Email, SentMessage, Transport, TransportOption};
use laravel_queue::queue::delivery::Refused;
use otwdesign_admin::mail::{Awaited, Line, Private};
use serde::{Deserialize, Serialize};

use crate::gate::Asks;
use crate::letter::Letter;
use crate::log::{self, Before, Outcome, Status};
use crate::notice;
use crate::own;
use crate::rest::{self, Later, RestOf};
use crate::secret;
use crate::service::{End, Failure, Mailer, Offered, Settings};
use crate::store::{self, Choices, Connection, State};
use crate::whom::{Came, Left};
use crate::work::{self, Asker};

/// How long there is for a small mail, for the main connection and its backup together. Whoever
/// waits for a sign-in code is given fifteen seconds for the whole of it, and the entry in the
/// log is written in them too. A connection without a backup behind it has them alone.
const TRIES: Duration = Duration::from_secs(12);

/// How long the settings are waited for, out of the same time.
const READING: Duration = Duration::from_secs(3);

/// How long a mail that is sent inside a transaction waits for a connection of its own to read them. It
/// is there at once, unless every connection is in a transaction that sends a mail.
const READING_ASIDE: Duration = Duration::from_millis(500);

/// How long the word that the way was changed waits before it asks a service again that has too much to do.
const PAUSE: Duration = Duration::from_millis(500);

/// How long an ordinary mail asks one again, at the last connection there is for it. Whoever sends it waits meanwhile,
/// and a service may say the same for the rest of the day.
const AGAIN: Duration = Duration::from_secs(5);

/// How much longer a connection has for each of so many bytes: a line that carries 12 megabits a second.
const FOR_A_SECOND: usize = 1_500_000;

/// The most it has for a mail with large files, and for the answer to an ordinary one that is out of the
/// house.
const LONGEST_TRY: Duration = Duration::from_secs(25);

/// How long an ordinary mail waits for a place at the last connection there is for it. One that is sent at
/// once has no other try, so it is let down only when so many are before it that nobody would wait longer.
const IN_LINE: Duration = Duration::from_secs(15);

/// The most a mail has by all its connections together, from its beginning on, with its files and its waiting:
/// a queue's worker gives a mail a minute.
const WHOLE: Duration = Duration::from_secs(50);

/// How many addresses a mail didn't go to are named with one reason.
const MOST_LISTED: usize = 100;

/// How long all the named addresses are together, in characters. The log keeps twice that, so the reasons fit beside them.
const LONGEST_LIST: usize = 8_000;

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
    /// There for the word that the way was changed, with the way it goes when that isn't today's.
    static WORD: Option<State>;
    /// There while a connection's service has a mail.
    static WITH_A_SERVICE: ();
}

/// Runs `sending`, which sends the word that the way was changed: with the settings and connections as they were in
/// `before`, whatever they are now, or as they are now.
pub(crate) async fn as_a_word<T>(before: Option<State>, sending: impl Future<Output = T>) -> T {
    WORD.scope(before, sending).await
}

async fn send(email: &Email) -> laravel::Result<SentMessage> {
    if WITH_A_SERVICE.try_with(|()| ()).is_ok() {
        return Err(laravel::Error::msg(
            "a connection's service sent this mail with the application's mail, which goes through the connections \
             again, so it was not sent",
        ));
    }
    let test: Option<Test> = email.option()?;
    let also = test.map(|test| test.connection);
    let place = log::Place::of_this_task().await?;
    let word = WORD.try_with(Clone::clone).ok();
    let is_word = word.is_some();
    let mut known = match word.flatten() {
        Some(before) => Some(Ok(Some(before))),
        None if place.is_asked_here() => Some(store::settled(also).await),
        None => None,
    };
    let mut place = Some(place);
    let begun = Instant::now();
    loop {
        let delivery = Delivery {
            email: email.clone(),
            test,
            known: known.take(),
            in_transaction: place.as_ref().is_some_and(log::Place::is_in_transaction),
            rank: if is_word {
                Rank::Word
            } else if test.is_some() || Private::marks(email) || Awaited::marks(email) {
                Rank::First
            } else {
                Rank::Ordinary
            },
            begun,
        };
        let place_of_it = place.take();
        // Each part of the way is on the heap: a build without optimization puts the whole of it on the stack several
        // times over.
        match work::to_its_end_if_it_can(move |asker| Box::pin(delivery.run(place_of_it, asker))).await? {
            Next::Ended(ended) => return ended,
            // In this task, where the application's own code is asked as it was before.
            Next::Own => return own::send(email).await,
            Next::AskHere(back) => {
                place = back;
                known = Some(store::settled_here(also).await);
            }
        }
    }
}

/// What a mail needs to go its way without whoever sent it.
struct Delivery {
    email: Email,
    test: Option<Test>,
    /// The settings and connections, when they are known already: see [`store::settled`].
    known: Option<laravel::Result<Option<State>>>,
    in_transaction: bool,
    rank: Rank,
    begun: Instant,
}

/// Which mails go before which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rank {
    Ordinary,
    /// A private one, which somebody waits for, and a test email, with which a connection is mended.
    First,
    /// The word that where mail goes was changed. It takes no place: whoever changed it could fill them all
    /// with a flood of others, or with a server that never answers. A copy sends one of them at a time.
    Word,
}

/// How it goes on with a mail.
enum Next {
    /// It went, or it didn't.
    Ended(laravel::Result<SentMessage>),
    /// No connection is chosen: it is the application's own mailer's.
    Own,
    /// There was no connection to the database but the caller's to ask how mail goes.
    AskHere(Option<log::Place>),
}

impl Delivery {
    async fn run(self, place: Option<log::Place>, asker: Asker) -> Next {
        let mailer = match laravel::resolve::<Mailer>().await {
            Ok(mailer) => mailer,
            Err(error) => return Next::Ended(Err(error)),
        };
        let also = self.test.map(|test| test.connection);
        let state = match self.known {
            Some(known) => known,
            None => {
                let within = if self.in_transaction { READING_ASIDE } else { READING };
                match mailer.lanes().settings.ask(within, store::settled(also)).await {
                    Some(state) => state,
                    None if self.in_transaction => return Next::AskHere(place),
                    None => Err(laravel::Error::msg("the database didn't answer in time")),
                }
            }
        };
        let state = match state {
            Ok(Some(state)) => state,
            // No connection can be tried where there are no tables for one.
            Ok(None) if self.test.is_some() => {
                return Next::Ended(Err(laravel::Error::msg("the tables of the email package aren't there")));
            }
            Ok(None) => {
                tracing::warn!(
                    "Email: the tables of the email package aren't there yet. Run the application's `migrate`"
                );
                return Next::Own;
            }
            Err(error) => {
                return Next::Ended(Err(
                    error.context("the mail settings can't be read, so the mail wasn't sent")
                ));
            }
        };
        if self.rank != Rank::Word {
            notice::beside_a_mail(&mailer, state.owed);
        }
        let (email, choices) = (&self.email, &state.choices);
        let place = place.unwrap_or_default();

        let mut named = Vec::with_capacity(2);
        if let Some(test) = self.test {
            named.push(Named::of(&state, Some(test.connection)));
        } else if choices.stopped {
            log::write(email, choices, Outcome::of(Status::Stopped), place, None).await;
            return Next::Ended(Ok(SentMessage::default()));
        } else if choices.main.is_none() {
            return Next::Own;
        } else {
            named.push(Named::of(&state, choices.main));
            if choices.backup.is_some() && choices.backup != choices.main {
                named.push(Named::of(&state, choices.backup));
            }
        }

        // Whoever leaves while the application stops takes the rest of this work with them: the mail may be
        // out by then, so its entry is there before it.
        let ahead = match asker {
            Asker::MayLeave => None,
            Asker::EndsIt if place.is_in_transaction() => {
                tracing::error!(
                    mail = email.id(),
                    "Email: a mail goes while the application stops and inside a transaction, so the email log can't \
                     name it"
                );
                None
            }
            Asker::EndsIt => log::ahead_of(email, choices, named.first().and_then(|one| one.id)).await,
        };
        let entry = EntryOf { place, ahead };

        let ended = Box::pin(through(&mailer, email, choices, &named, entry, self.rank, self.begun));

        Next::Ended(ended.await)
    }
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

/// Where a mail's entry in the log is written.
struct EntryOf {
    place: log::Place,
    /// There when it was written already, before the mail.
    ahead: Option<Before>,
}

/// Gives the mail to one connection after the other until one takes it, and writes down what
/// came of it.
async fn through(
    mailer: &Mailer,
    email: &Email,
    choices: &Choices,
    named: &[Named<'_>],
    entry: EntryOf,
    rank: Rank,
    begun: Instant,
) -> laravel::Result<SentMessage> {
    let EntryOf { place, ahead } = entry;
    let from = sender(choices, email.from(), &laravel::config().mail.from);
    let line = Line::known_of(email).await;
    let mut letter = Letter::new(email, from, line, Arc::clone(&mailer.lanes().files));
    let gone = begun.elapsed();
    let mut turn = Turn {
        patience: patience(letter.weight().await, named.len(), gone),
        rank,
        is_last: false,
        last: tokio::time::Instant::now() + WHOLE.saturating_sub(gone),
    };

    let unsaid = log::Unsaid::of(email, ahead);
    let mut tried = Vec::with_capacity(named.len());
    // Which connection took it last.
    let mut taker = None;
    let mut sent = None;
    for (nth, one) in named.iter().enumerate() {
        turn.is_last = nth + 1 == named.len();
        let before = letter.whom.reached();
        letter.whom.has_its_turn(one.name());
        let ended = Box::pin(attempt(mailer, one, &mut letter, turn)).await;
        let more = letter.whom.reached() - before;
        if more > 0 {
            taker = one.id;
        }
        match ended {
            Ok(taken) => {
                sent = Some(taken);
                break;
            }
            Err(failure) => {
                letter.whom.ends_with(&failure);
                tracing::warn!(
                    mail = email.id(),
                    connection = one.name(),
                    end = ?failure.end(),
                    why = failure.why(),
                    "Email: a connection didn't take a mail"
                );
                let name = match more {
                    0 => one.name(),
                    _ => format!("{}, after {more} had it", one.name()),
                };
                tried.push((name, failure));
            }
        }
    }

    if sent.is_some() || letter.whom.reached() > 0 {
        if sent.is_none() {
            // The last connection's reasons stand beside those it left out.
            tried.pop();
        }
        let left = letter.whom.left();
        let how_many = left.len();
        let mut later = Later::No;
        if how_many > 0 {
            // Inside a transaction on SQLite the queue has to wait for its end, and the sender with it.
            if rank != Rank::Word && !place.is_asked_here() {
                later = rest::goes_on(mailer, email, letter.whom.open()).await;
            }
            tracing::warn!(
                mail = email.id(),
                connection = left.first().map(|one| &one.by),
                left_out = how_many,
                ?later,
                "Email: a mail went to some of its recipients and not to others. The email log names them, when one is \
                 kept"
            );
        }
        let mut problem: Vec<String> = (!tried.is_empty()).then(|| told(&tried)).into_iter().collect();
        let addresses = listed(&left, &log::named(email));
        // Before the long list, since a text that is too long loses its end.
        problem.extend(match later {
            Later::Waits(many, queue) => Some(format!(
                "An email of its own, with its own entry, waits in the queue `{queue}` for those without it ({many} of \
                 {how_many})."
            )),
            Later::MayCome => Some(
                "The queue didn't answer in time, so an email of its own may still come to those without it."
                    .to_owned(),
            ),
            Later::No => None,
        });
        problem.extend(addresses);
        let problem = problem.join(" ");
        let sent = sent.unwrap_or_default();
        let outcome = Outcome {
            connection: taker,
            service_id: sent.id().map(ToOwned::to_owned),
            problem: (!problem.is_empty()).then_some(problem),
            ..Outcome::of(if how_many > 0 { Status::Partly } else { Status::Sent })
        };
        unsaid.over();
        log::write(email, choices, outcome, place, ahead).await;
        return Ok(sent);
    }

    let unsure = tried.iter().any(|(_, failure)| failure.end() == End::NotKnown);
    // A service that knows the mail again sends it once, however often it is handed it.
    let may_come_twice = tried
        .iter()
        .any(|(_, failure)| failure.end() == End::NotKnown && !failure.is_repeatable());
    let outcome = Outcome {
        connection: named.first().and_then(|one| one.id),
        problem: Some(told(&tried)),
        ..Outcome::of(if unsure { Status::Unsure } else { Status::Failed })
    };
    unsaid.over();
    let before = log::write(email, choices, outcome, place, ahead).await;

    let is_refused = tried.iter().all(|(_, failure)| failure.end() == End::Refused);
    if letter.whom.is_turned_down() && RestOf::is_over(email, is_refused).await {
        tracing::warn!(
            mail = email.id(),
            "Email: no connection takes the addresses of a mail for those whom an earlier one didn't come to, so it \
             isn't tried again"
        );
        return Ok(SentMessage::default());
    }

    // Where nobody can tell what an earlier try came to, there is no other one.
    Err(Unsent::of(tried, may_come_twice && before != Before::Here))
}

/// How a mail has its turn at a connection.
#[derive(Debug, Clone, Copy)]
struct Turn {
    /// How long there is for it.
    patience: Duration,
    rank: Rank,
    /// Whether no other connection comes after this one.
    is_last: bool,
    /// When there is no more time for the mail at all.
    last: tokio::time::Instant,
}

impl Turn {
    /// How long the mail waits for a place, of the time until `end`.
    fn in_line(self, end: tokio::time::Instant) -> Duration {
        let now = tokio::time::Instant::now();
        let half = end.saturating_duration_since(now) / 2;
        if self.rank != Rank::Ordinary || !self.is_last {
            return half;
        }
        // What the connection needs for the mail itself stays.
        let most = self.last.saturating_duration_since(now + self.patience / 2);

        half.max(IN_LINE.min(most))
    }
}

/// Whom a mail didn't go to, in words for people: those with one reason together. Only those are `named` whom its entry
/// names beside this. By them it is found when somebody is deleted, and the others are counted.
fn listed(left: &[Left], named: &HashSet<String>) -> Vec<String> {
    let mut by_reason: BTreeMap<(&str, bool, &str), (Vec<&str>, usize)> = BTreeMap::new();
    for one in left {
        let reason = (one.by.as_str(), one.may_have_it, one.why.as_str());
        let (addresses, all) = by_reason.entry(reason).or_default();
        *all += 1;
        if named.contains(&one.address) {
            addresses.push(&one.address);
        }
    }
    let mut room = LONGEST_LIST;

    by_reason
        .into_iter()
        .map(|((by, may_have_it, why), (addresses, all))| {
            let fitting = addresses.iter().take(MOST_LISTED).take_while(|address| {
                let left = room.checked_sub(address.chars().count());
                room = left.unwrap_or(0);

                left.is_some()
            });
            // Each reason names one, when there is one to name.
            let named = fitting.count().max(1).min(addresses.len());
            let whom = match (named, all - named) {
                (0, more) => format!("{more} of those who aren't named here"),
                (_, 0) => addresses[..named].join(", "),
                (_, more) => format!("{} and {more} more", addresses[..named].join(", ")),
            };
            let not = if may_have_it { "Perhaps not" } else { "Not" };

            format!("{by}: {not} to {whom}: {why}")
        })
        .collect()
}

/// One connection's turn. Its service is another's code: it may fail, take for ever or panic, and
/// each of them is a failure to go on from.
async fn attempt(
    mailer: &Mailer,
    named: &Named<'_>,
    letter: &mut Letter<'_>,
    turn: Turn,
) -> Result<SentMessage, Failure> {
    let connection = named
        .connection
        .ok_or_else(|| Failure::not_now("The connection the mail settings name isn't there any more."))?;
    let (service, settings) = connection
        .ready(mailer)
        .map_err(|why| Failure::of(End::NotNow, why.said()))?;
    // One that nobody reads may be what keeps the mail from the person it is addressed to.
    if !mailer.options().are_read(letter.email(), &service.reads).await {
        let names = mailer.options().unread(letter.email(), &service.reads).join("`, `");
        let named = if names.is_empty() {
            "a transport option that this application named with neither `carries` nor `ignores`".to_owned()
        } else {
            format!("the transport option `{names}`")
        };

        return Err(Failure::of(
            End::Refused,
            format!(
                "The mail carries what a package told its mailer about it ({named}), and this \
                 connection doesn't know what that means."
            ),
        ));
    }
    let now = tokio::time::Instant::now;
    let mut end = turn.last.min(now() + turn.patience);
    if !service.fetches_files {
        letter.fetch(turn.patience).await?;
    }
    let place = if turn.rank == Rank::Word {
        None
    } else {
        let places = service.at_once(&settings)?;
        let page = letter.line();
        let asks = if letter.is_awaited() {
            Asks::Awaited(letter.whom())
        } else if turn.rank == Rank::First {
            Asks::Private(letter.whom(), page)
        } else {
            Asks::Ordinary(page)
        };
        let place = mailer.gates().place(connection.id, places, asks, turn.in_line(end));
        let place = place.await.ok_or_else(|| {
            let label = &service.label;
            let why = if letter.is_awaited() || letter.line().is_some() {
                format!("{label} sends as many emails as it takes at once, and this one waited in vain.")
            } else {
                format!(
                    "{label} sends as many emails as it takes at once, and this one waited in vain. It has no line of \
                     its own, so it stands behind all others without one: name one for its page (Line)."
                )
            };

            Failure::of(End::NotNow, why).for_a_moment()
        })?;
        end = turn.last.min(end.max(now() + turn.patience / 2));

        Some(place)
    };

    let mut patient_until = if turn.rank == Rank::Ordinary {
        now() + AGAIN
    } else {
        end
    };
    letter.whom.arrange(service.needs_to);
    let begun = now();
    let mut was_put_off = false;
    loop {
        let (sent, failure) = match Box::pin(once(&service, &settings, letter, turn, [begun, end])).await {
            Ok(sent) => (sent, None),
            Err(failure) => (SentMessage::default(), Some(failure)),
        };
        let is_over = failure.is_none();
        let is_about_these = failure.as_ref().is_none_or(Failure::is_an_answer);
        if let Some(place) = place.as_ref().filter(|_| is_about_these) {
            place.is_answered();
        }
        let came = letter.whom.after(failure);
        // What a service says of one hidden recipient says nothing of the next.
        if is_about_these && now() < end && letter.whom.goes_to_the_next() {
            continue;
        }
        let failure = match came {
            Came::Through => return Ok(taken(sent, letter, &service, &settings)),
            Came::On(why) => {
                patient_until = patient_until.max(end.min(now() + AGAIN));
                why
            }
            Came::Nowhere(why) => why,
        };
        // What it left out by itself it was asked about often enough.
        let is_tried_again = failure.is_busy()
            && !is_over
            && match (&place, turn.rank) {
                (Some(place), rank) => {
                    let is_everybodys = failure.is_everybodys();
                    if is_everybodys {
                        place.rest();
                    }
                    // An address of its own at which the service has enough is the queue's to try later, and somebody who
                    // waits for a mail has no time for that. A mail to one alone may have come by no queue, and nobody
                    // else has it: it is asked about once more.
                    let is_put_off = !std::mem::replace(&mut was_put_off, true) && letter.whom.is_for_one();
                    (rank == Rank::First || turn.is_last && (is_everybodys || is_put_off))
                        && place.may_go_again(end.min(patient_until)).await
                }
                (None, _) => tokio::time::timeout_at(end - PAUSE, tokio::time::sleep(PAUSE))
                    .await
                    .is_ok(),
            };
        if !is_tried_again {
            return Err(failure
                .repeatable(letter.goes_only_once())
                .without_secrets(service.secrets_in(&settings)));
        }
        letter.whom.arrange(service.needs_to);
    }
}

/// What a service that took a mail says of it.
fn taken(sent: SentMessage, letter: &Letter<'_>, service: &Offered, settings: &Settings) -> SentMessage {
    // The number a service gives a mail comes from its provider, and one of another author may pass on anything as
    // that. So there is none for a mail that is for nobody else's eyes.
    let is_kept = |id: &str| {
        (service.is_ours || !letter.is_private())
            && !service.secrets_in(settings).any(|secret| secret::is_in(id, secret))
    };

    match sent.id() {
        Some(id) if !is_kept(id) => SentMessage::default(),
        _ => sent,
    }
}

/// Asks the service once, and waits for it until `end`. It was asked about this mail first when that had `begun`.
async fn once(
    service: &Offered,
    settings: &Settings,
    letter: &Letter<'_>,
    turn: Turn,
    [begun, end]: [tokio::time::Instant; 2],
) -> Result<SentMessage, Failure> {
    letter.is_back();
    let asked = tokio::time::Instant::now();
    let sending = AssertUnwindSafe(WITH_A_SERVICE.scope((), async { service.send(settings, letter).await }));
    let sending = sending.catch_unwind();
    let mut sending = std::pin::pin!(sending);
    let mut ended = tokio::time::timeout_at(end, &mut sending).await;
    if ended.is_err() && (letter.is_out() || letter.whom.is_with_some()) && turn.rank != Rank::First {
        // The service has the mail and says nothing, or has it for some and goes on with the others. Whoever waits for a
        // code gets it from the backup now, though it may come twice. For any other mail the answer is worth more.
        ended = tokio::time::timeout_at(turn.last.min(asked + LONGEST_TRY), &mut sending).await;
    }

    let took = begun.elapsed().as_secs().max(1);
    let label = &service.label;
    let is_over = ended.is_err();
    let failure = match ended {
        Ok(Ok(Ok(sent))) => return Ok(sent),
        Ok(Ok(Err(failure))) => Some(failure),
        _ => None,
    };
    if let Some(failure) = failure {
        return Err(failure);
    }
    if is_over && letter.whom.is_with_some() {
        let failure = Failure::not_known("There was no time left for this address, so it may not have got the mail.");

        return Err(if letter.is_here() {
            failure.before_it_left()
        } else {
            failure
        });
    }

    Err(match (is_over, letter.is_here()) {
        (true, true) => Failure::of(
            End::NotNow,
            format!("{label} wasn't done after {took} seconds, and the mail wasn't handed to it."),
        ),
        (true, false) => Failure::of(
            End::NotKnown,
            format!("{label} wasn't done after {took} seconds, so the mail may have gone."),
        ),
        (false, true) => Failure::of(
            End::NotNow,
            format!("{label} broke down before the mail was handed to it."),
        ),
        (false, false) => Failure::of(
            End::NotKnown,
            format!("{label} broke down while it was sending, so the mail may have gone."),
        ),
    })
}

/// How long each of `connections` has for a mail of `weight` bytes, when so much of the time is `gone`.
fn patience(weight: usize, connections: usize, gone: Duration) -> Duration {
    let more = u64::try_from(weight / FOR_A_SECOND).unwrap_or(u64::MAX);
    let each = TRIES.saturating_sub(gone) / u32::try_from(connections.max(1)).unwrap_or(1);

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
    /// There when every connection refused this mail for good, and when it was tried often enough. The
    /// framework's queue looks for it among an error's causes, and tries no more.
    refused: Option<Refused>,
}

impl Unsent {
    /// `is_enough` is for a mail that may have gone twice already, or once where nobody could tell the next
    /// time: the queue doesn't ask again.
    fn of(tried: Vec<(String, Failure)>, is_enough: bool) -> laravel::Error {
        let refused = !tried.is_empty() && tried.iter().all(|(_, failure)| failure.end() == End::Refused);

        laravel::Error::new(
            500,
            Self {
                tried,
                refused: if refused {
                    Some(Refused("no connection takes this mail".to_owned()))
                } else if is_enough {
                    Some(Refused(
                        "the mail may have gone, and another try could bring it once more".to_owned(),
                    ))
                } else {
                    None
                },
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
        let none = Duration::ZERO;
        assert_eq!((patience(0, 1, none), patience(0, 2, none)), (TRIES, TRIES / 2));
        assert!(patience(100_000, 2, none) * 2 + Duration::from_secs(2) < Duration::from_secs(15));
        assert_eq!(patience(6_000_000, 2, none), Duration::from_secs(10));
        assert_eq!(patience(usize::MAX, 1, none), LONGEST_TRY);
        assert_eq!(
            patience(0, 2, READING) * 2 + READING,
            TRIES,
            "the reading is part of it"
        );
        // With the reading, the queue's yes to a mail for those who are left, the entry in the log, and a little of the
        // queue's own.
        assert!(READING + WHOLE + rest::ACCEPTING + Duration::from_secs(2) < Duration::from_secs(60));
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
    fn each_reason_names_somebody_however_little_room_is_left() {
        let left = |by: &str, address: String| Left {
            address,
            by: by.to_owned(),
            may_have_it: false,
            why: "No.".to_owned(),
        };
        let mut all: Vec<Left> = (0..90).map(|nth| left("A", format!("{nth:0>200}"))).collect();
        all.extend([
            left("B", "bo@example.test".to_owned()),
            left("C", "cy@example.test".to_owned()),
        ]);
        let mut named: HashSet<String> = all.iter().map(|one| one.address.clone()).collect();
        named.remove("cy@example.test");
        let said = listed(&all, &named);

        assert!(said[0].ends_with(" and 50 more: No."), "{said:?}");
        assert_eq!(
            said[1..],
            [
                "B: Not to bo@example.test: No.",
                "C: Not to 1 of those who aren't named here: No."
            ]
        );
    }

    #[test]
    fn only_a_mail_every_connection_refused_is_given_up() {
        let named = |failure: Failure| ("One".to_owned(), failure);
        let is_final =
            |tried: Vec<(String, Failure)>| laravel_queue::queue::delivery::refused(&Unsent::of(tried, false));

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
        let twice = Unsent::of(vec![named(Failure::not_known("?"))], true);
        assert!(
            laravel_queue::queue::delivery::refused(&twice),
            "it may have gone twice"
        );
    }

    #[test]
    fn a_failure_names_the_connections_and_repeats_no_service() {
        let error = Unsent::of(
            vec![(
                "Main".to_owned(),
                Failure::refused("It refused the mail.")
                    .numbered("HTTP", 422)
                    .said("the key s3cret is wrong"),
            )],
            false,
        );

        for printed in [format!("{error}"), format!("{error:#}"), format!("{error:?}")] {
            assert!(printed.contains("HTTP 422") && printed.contains("Main"), "{printed}");
            assert!(!printed.contains("s3cret"), "{printed}");
        }
    }
}
