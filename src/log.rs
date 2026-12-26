//! The email log: who was sent what, and whether it went.
//!
//! One row stands for one mail, however often the queue tried it. What the mail said is kept only
//! when somebody switched that on, in a table of its own, and never for a mail that is private or
//! that carries what lets its reader in: its words, which the log shows, and the letter itself, which it shows to
//! nobody. That one is encrypted, and is there to be sent again.

use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::Duration;

use laravel::crypt;
use laravel::db::{self, Builder, Values, col, values};
use laravel::mail::{Address, Email, Message, SentMessage};
use laravel::time::ToSpan;
use otwdesign_admin::mail::Private;
use otwdesign_admin::transaction_within;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::engine::Repeats;
use crate::names::MAILER;
use crate::rest::RestOf;
use crate::secret::hex;
use crate::service::{Mailer, cleaned, in_a_line};
use crate::sight::Sight;
use crate::store::{self, Choices, now};
use crate::whom::mailbox;
use crate::{options, sweep, token, words, work};

pub(crate) const LOG: &str = "mailer_log";
pub(crate) const CONTENTS: &str = "mailer_contents";

/// The most recipients an entry names. A mail with more says how many more there were.
const MOST_NAMED: usize = 100;

/// The most that is kept of one mail, in bytes, as it is stored.
const MOST_KEPT: usize = 200_000;

/// How long a mail waits for its entry to be written. Whoever waits for a sign-in code waits for this
/// too, on top of the time the connections have.
const WRITING: Duration = Duration::from_secs(2);

/// How long an entry may take that nobody waits for: somebody may hold the log's table for a while.
pub(crate) const WRITING_BEHIND: Duration = Duration::from_secs(60);

/// How long one waits before it asks again, where the database gave up on it.
const AGAIN: Duration = Duration::from_millis(500);

/// How much of a subject is read, in characters. More than the four hundred or so a column and a
/// code across its end need, and little enough to be read in no time, whoever wrote it.
const MOST_READ: usize = 1_000;

/// The longest text about what went wrong with a mail, in characters: whom it didn't go to can be a hundred
/// addresses.
const LONGEST_PROBLEM: usize = 16_000;

/// How many letters of an address are kept: the length of its column.
const LONGEST_ADDRESS: usize = 254;

/// How long the number of a longer one is, in letters.
const NUMBERED: usize = 32;

/// With one mail in so many the old entries are looked for, for an application that runs no
/// scheduler. It goes by chance: some databases give only every second id, or every tenth.
const SWEEPS_ONE_IN: u64 = 100;

/// How long after a mail was sent again it can be sent again once more, in seconds.
const BETWEEN: i64 = 30;

/// How an entry marks whom else a mail went to, and how. They are signs that nobody looks for: the list is
/// searched in the same column.
pub(crate) const TO: &str = "»";
pub(crate) const CC: &str = "›";
pub(crate) const BCC: &str = "‹";

/// How a mail ended, as the log keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Sent,
    /// Some of those it goes to have it, and others don't.
    Partly,
    /// No connection took it.
    Failed,
    /// It was handed over and no answer came.
    Unsure,
    /// The settings say that nothing is sent.
    Stopped,
}

impl Status {
    pub(crate) const ALL: [Self; 5] = [Self::Sent, Self::Partly, Self::Failed, Self::Unsure, Self::Stopped];

    /// Its name in the database and in an address.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Partly => "partly",
            Self::Failed => "failed",
            Self::Unsure => "unsure",
            Self::Stopped => "stopped",
        }
    }

    /// What a person reads.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Sent => "Sent",
            Self::Partly => "Not to everybody",
            Self::Failed => "Failed",
            Self::Unsure => "Not known",
            Self::Stopped => "Not sent on purpose",
        }
    }

    pub(crate) fn of(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.key() == key)
    }
}

/// Whether what a mail said is kept, and why it isn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Content {
    Kept,
    /// The settings don't ask for it.
    Off,
    /// Whoever sent it marked it as private.
    Private,
    /// It carries something like a token.
    Link,
    Large,
    /// It went to more people than an entry names.
    Many,
}

impl Content {
    const ALL: [Self; 6] = [
        Self::Kept,
        Self::Off,
        Self::Private,
        Self::Link,
        Self::Large,
        Self::Many,
    ];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Off => "off",
            Self::Private => "private",
            Self::Link => "link",
            Self::Large => "large",
            Self::Many => "many",
        }
    }

    pub(crate) fn of(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|content| content.key() == key)
            .unwrap_or(Self::Off)
    }

    /// Why there is nothing to show, for the entry's page.
    pub(crate) const fn why(self) -> &'static str {
        match self {
            Self::Kept => "What it said was kept, and isn't there to be read any more.",
            Self::Off => "What it said wasn't kept: the mail settings didn't ask for it when it was sent.",
            Self::Private => "This is a private email, such as one with a sign-in code. What it said is never kept.",
            Self::Link => {
                "What it said wasn't kept, because it holds a link or a text that looks like it lets its reader in, \
                 such as a link to choose a new password."
            }
            Self::Large => "What it said wasn't kept, because it is too large.",
            Self::Many => "What it said wasn't kept, because it went to more than a hundred people.",
        }
    }
}

/// What came of one try to send a mail.
#[derive(Debug, Clone)]
pub(crate) struct Outcome {
    pub(crate) status: Status,
    pub(crate) connection: Option<i64>,
    pub(crate) service_id: Option<String>,
    pub(crate) problem: Option<String>,
}

impl Outcome {
    pub(crate) const fn of(status: Status) -> Self {
        Self {
            status,
            connection: None,
            service_id: None,
            problem: None,
        }
    }
}

/// A mail as it is sent again.
#[derive(Serialize, Deserialize)]
struct Letter {
    /// The number of the mail it is of, as its entry has it.
    mail: String,
    from: Address,
    reply_to: Vec<Address>,
    to: Vec<Address>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    subject: String,
    headers: Vec<(String, String)>,
    tags: Vec<(String, String)>,
    html: Option<String>,
    text: Option<String>,
}

/// What the log shows of what a mail said.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Shown {
    pub(crate) from: String,
    /// The names of its files, which are not kept.
    pub(crate) files: Vec<String>,
    /// Its text, or the [words](words::of) of its HTML when it has one.
    pub(crate) words: String,
    /// Whether the words are those of its HTML.
    pub(crate) is_page: bool,
    /// Its text, when it has HTML beside it that says something else. A mail program shows the one or the other.
    pub(crate) text: Option<String>,
    /// Why there is no letter to send again.
    pub(crate) lacks: Option<Lacks>,
}

/// What a mail had with it that isn't kept: without that it is another mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Lacks {
    Files,
    /// What another package told a mailer to do with it.
    Instructions,
}

/// What is kept of a mail, as it is stored.
#[derive(Clone)]
struct Kept {
    /// [`Shown`], as JSON.
    shown: String,
    /// The [`Letter`], encrypted with the application's key.
    letter: Option<String>,
}

impl Kept {
    /// How much there is of it, in bytes.
    fn weight(&self) -> usize {
        self.shown.len() + self.letter.as_ref().map_or(0, String::len)
    }
}

/// An entry before it is written.
struct Entry {
    mail: String,
    /// The id that says when it was written.
    written: String,
    outcome: Outcome,
    to_address: String,
    others: Option<String>,
    more: i64,
    subject: Option<String>,
    content: Content,
    kept: Option<Kept>,
    repeats: Option<i64>,
    /// There when this try wrote the row already.
    ahead: Option<Before>,
}

/// Where a mail is sent from, as far as the database goes.
#[derive(Debug, Default)]
pub(crate) struct Place {
    in_transaction: bool,
    /// Tells when that transaction has ended, on a database that lets nobody else write before.
    ended: Option<oneshot::Receiver<()>>,
}

impl Place {
    pub(crate) async fn of_this_task() -> laravel::Result<Self> {
        if !db::in_transaction()? {
            return Ok(Self::default());
        }
        let mut ended = None;
        if db::default_connection()?.driver() == db::Driver::Sqlite {
            let (tell, told) = oneshot::channel();
            // It is told either way: work that waits for a transaction which is undone is let go of.
            db::after_commit(async move || {
                let _ = tell.send(());
                Ok(())
            })
            .await?;
            ended = Some(told);
        }

        Ok(Self {
            in_transaction: true,
            ended,
        })
    }

    pub(crate) const fn is_in_transaction(&self) -> bool {
        self.in_transaction
    }

    /// Whether the settings are read on the caller's own connection. On SQLite nobody else can have
    /// changed them since the transaction began, and there may be no other connection. Elsewhere the
    /// transaction may see them as they were when it began.
    pub(crate) const fn is_asked_here(&self) -> bool {
        self.ended.is_some()
    }
}

/// What is known of a mail's earlier tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Before {
    /// There was none, or none after which the mail may have gone.
    Here,
    /// After one of them nobody knew whether it went.
    MayHaveGone,
    /// There is no entry to ask, or it couldn't be asked in time.
    CantTell,
}

/// Writes down what came of a mail, and says what is known of the tries before. `ahead` is what was said
/// when this try had its entry [ahead](ahead_of) of the mail already.
///
/// It never fails a mail: one that went out went out. Inside a transaction of the caller's the
/// entry is written beside it, on a connection of its own: the mail is out whether or not the
/// caller's work is kept, and a statement that fails must not take that work with it.
pub(crate) async fn write(
    email: &Email,
    choices: &Choices,
    outcome: Outcome,
    place: Place,
    ahead: Option<Before>,
) -> Before {
    if !choices.keeps_log {
        return Before::CantTell;
    }
    let mut entry = Entry::of(email, choices, outcome);
    entry.ahead = ahead;
    if !place.in_transaction {
        return store(entry, WRITING).await;
    }
    // Refused while the application stops, or ended with it: then it says so as it goes.
    let unsaid = Unsaid::entry(&entry.mail);
    let _ = laravel::task::background(async move {
        if let Some(ended) = place.ended {
            let _ = ended.await;
        }
        unsaid.over();
        store(entry, WRITING_BEHIND).await;
        Ok(())
    });

    Before::CantTell
}

/// Writes a mail's entry before anything of the mail leaves, as one that may have gone: for one whose sender
/// can end this work at any moment.
pub(crate) async fn ahead_of(email: &Email, choices: &Choices, connection: Option<i64>) -> Option<Before> {
    if !choices.keeps_log {
        return None;
    }
    let outcome = Outcome {
        connection,
        problem: Some("This site was being stopped while the mail was sent, so it may have gone.".to_owned()),
        ..Outcome::of(Status::Unsure)
    };

    Some(store(Entry::of(email, choices, outcome), WRITING).await)
}

/// Says that a mail's end isn't written down, when what was to write it is let go of: the application was told to stop,
/// and ends whatever is still under way after a while.
pub(crate) struct Unsaid {
    mail: Option<String>,
    what: &'static str,
}

impl Unsaid {
    /// For a mail that is on its way. An entry that is there [ahead](ahead_of) of it says so already.
    pub(crate) fn of(email: &Email, ahead: Option<Before>) -> Self {
        let is_said = ahead.is_some_and(|before| before != Before::CantTell);

        Self {
            mail: (!is_said).then(|| email.id().to_owned()),
            what: "the application ended while a mail was on its way, so it may have gone",
        }
    }

    /// For the entry of a mail that ended.
    fn entry(mail: &str) -> Self {
        Self {
            mail: Some(mail.to_owned()),
            what: "the application ended before the email log had room for a mail's entry",
        }
    }

    /// It is written down, or said in another way.
    pub(crate) fn over(mut self) {
        self.mail = None;
    }
}

impl Drop for Unsaid {
    fn drop(&mut self) {
        if let Some(mail) = &self.mail {
            tracing::error!(mail, "Email: {}. The email log doesn't say so", self.what);
        }
    }
}

/// The error is the database's own and may quote the row, so its kind is said and no more.
fn unwritten(mail: &str, error: &laravel::Error) {
    tracing::error!(
        mail,
        status = error.status().as_u16(),
        "Email: a mail couldn't be written into the email log. The mail itself is not touched by it"
    );
}

/// Stores the entry, and waits for it as long as `within`. One that takes longer goes on by itself, as long
/// as those that do so don't fill the memory they may have.
async fn store(entry: Entry, within: Duration) -> Before {
    let mail = entry.mail.clone();
    let mailer = match laravel::resolve::<Mailer>().await {
        Ok(mailer) => mailer,
        Err(error) => {
            unwritten(&mail, &error);
            return Before::CantTell;
        }
    };
    let room = mailer.lanes().room(entry.weight());
    let most = if room.is_some() { WRITING_BEHIND } else { within };
    let name = mail.clone();
    let writing = async move {
        let unsaid = Unsaid::entry(&mail);
        let end = tokio::time::Instant::now() + most;
        let written = mailer.lanes().entries.ask(most, Box::pin(entry.store(end))).await;
        unsaid.over();
        drop(room);
        match written {
            Some(Ok(Written::New)) => {
                if by_chance(SWEEPS_ONE_IN) {
                    sweep::in_the_background();
                }
                return Before::Here;
            }
            Some(Ok(Written::Again { before })) => return before,
            Some(Ok(Written::Not)) => return Before::CantTell,
            Some(Err(error)) => unwritten(&mail, &error),
            None => tracing::error!(
                mail,
                "Email: a mail wasn't written into the email log in {} seconds. The mail itself is not touched by it",
                most.as_secs()
            ),
        }

        Before::CantTell
    };
    // In a task of its own from the start: what is kept of a mail is written in a transaction, which ends when it
    // changes the task it runs in. While the application stops there is none, and it ends with this wait.
    match tokio::time::timeout(within, work::to_its_end(Box::pin(writing))).await {
        Ok(written) => written.unwrap_or(Before::CantTell),
        Err(_) => {
            // Whoever ends the application may do it without a word.
            tracing::warn!(
                mail = name,
                "Email: a mail's entry waits for the email log, which takes none at the moment. Should the application \
                 end before it is written, this line is all there is"
            );

            Before::CantTell
        }
    }
}

/// What became of an entry.
enum Written {
    New,
    /// It was written to somebody who was deleted since.
    Not,
    /// It is there since an earlier try.
    Again {
        before: Before,
    },
}

/// True once in `one_in` times or so. The standard library gives each of these keys of its own.
fn by_chance(one_in: u64) -> bool {
    RandomState::new().build_hasher().finish().is_multiple_of(one_in)
}

/// Whom `email` is for, as its entry names them, and where each of them stands.
fn everybody(email: &Email) -> impl Iterator<Item = (&'static str, String)> {
    let lists = [(TO, email.to()), (CC, email.cc()), (BCC, email.bcc())];

    lists
        .into_iter()
        .flat_map(|(kind, addresses)| addresses.iter().map(move |one| (kind, as_sent(one.email()))))
}

/// Those whom the entry of `email` names.
pub(crate) fn named(email: &Email) -> HashSet<String> {
    everybody(email).take(MOST_NAMED).map(|(_, address)| address).collect()
}

impl Entry {
    fn of(email: &Email, choices: &Choices, outcome: Outcome) -> Self {
        let own = own_host();
        let mut everybody = everybody(email);
        let first = everybody.next().map(|(_, address)| address).unwrap_or_default();
        let others: Vec<(&str, String)> = everybody.collect();
        let more = others.len().saturating_sub(MOST_NAMED - 1);
        // Each line ends, so that an address in it can be looked for whole.
        let lines: String = others
            .iter()
            .take(MOST_NAMED - 1)
            .map(|(kind, address)| format!("{kind} {address}\n"))
            .collect();

        let is_private = Private::marks(email);
        let (content, kept) = if is_private {
            (Content::Private, None)
        } else {
            content(email, choices, more > 0, &own)
        };
        // Cut before it is read: a stranger's form may put a text of any length here.
        let subject: String = email.subject().chars().take(MOST_READ).collect();
        let subject = (!is_private && !token::is_in(&subject, &own))
            .then(|| cleaned(&token::without_codes(&in_a_line(&subject))));

        Self {
            mail: number(email),
            written: RestOf::first(email),
            to_address: first,
            others: (!lines.is_empty()).then_some(lines),
            more: i64::try_from(more).unwrap_or(i64::MAX),
            subject,
            content,
            kept,
            repeats: email.option::<Repeats>().ok().flatten().map(|one| one.entry),
            outcome,
            ahead: None,
        }
    }

    /// About how much memory it takes, in bytes.
    fn weight(&self) -> usize {
        let text = |text: &Option<String>| text.as_ref().map_or(0, String::len);

        1_000
            + text(&self.others)
            + text(&self.subject)
            + text(&self.outcome.problem)
            + self.kept.as_ref().map_or(0, Kept::weight)
    }

    /// Writes the entry, or what came of this try into the one that is there. Where one writer keeps all others out and
    /// the database gives up on them after some seconds, it is asked again until `end`.
    async fn store(self, end: tokio::time::Instant) -> laravel::Result<Written> {
        let others = self.others.iter().flat_map(|lines| lines.lines());
        let others = others.filter_map(|line| line.split_once(' ').map(|(_, address)| address));
        let everybody = std::iter::once(self.to_address.as_str()).chain(others);
        // One for the rest of a mail is younger than that one by its own number, and that is what the look goes by which
        // takes such entries away later.
        let is_for_the_rest = self.written != self.mail;
        if sweep::came_too_late(&self.written, is_for_the_rest, everybody).await? {
            return Ok(Written::Not);
        }
        let at = now();
        let service_id = self.outcome.service_id.as_deref().map(cleaned);
        let problem: Option<String> = self
            .outcome
            .problem
            .map(|problem| problem.chars().take(LONGEST_PROBLEM).collect());
        let row = values! {
            mail: self.mail.clone(),
            status: self.outcome.status.key(),
            connection_id: self.outcome.connection,
            to_address: self.to_address,
            others: self.others,
            more: self.more,
            subject: self.subject,
            content: self.content.key(),
            service_id: service_id.as_deref(),
            problem: problem.as_deref(),
            repeats: self.repeats,
            created_at: at,
            updated_at: at,
        };
        let mut next = Some((row, self.kept));
        let written = loop {
            let Some((row, kept)) = next.take() else {
                break Err(laravel::Error::msg("there is nothing to write"));
            };
            let has_one_writer = db::default_connection()?.driver() == db::Driver::Sqlite;
            next = has_one_writer.then(|| (row.clone(), kept.clone()));
            let written = insert(row, kept).await;
            let is_over = tokio::time::Instant::now() + AGAIN > end;
            if is_over || next.is_none() || !written.as_ref().is_err_and(is_locked) {
                break written;
            }
            tokio::time::sleep(AGAIN).await;
        };
        let written = match written {
            Ok(Some(id)) => only_while_kept(id).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        let error = match written {
            Ok(()) => return Ok(Written::New),
            Err(error) => error,
        };
        if !db::is_unique_violation(&error) {
            return Err(error);
        }

        // The queue tried it again, or this try had its entry ahead of the mail.
        let entry = db::table(LOG).filter(col("mail").eq(self.mail));
        let before = match self.ahead {
            Some(before) => before,
            None => {
                let was_unsure = entry
                    .clone()
                    .filter(col("status").eq(Status::Unsure.key()))
                    .use_write_connection()
                    .exists()
                    .await?;
                entry.clone().increment("tries", 1).await?;
                if was_unsure { Before::MayHaveGone } else { Before::Here }
            }
        };
        // What went out before stays so, whatever this try says, and what may have gone isn't said to have
        // stayed here: whoever reads that sends it again.
        let mut lesser = vec![Status::Failed.key(), Status::Stopped.key()];
        if matches!(self.outcome.status, Status::Sent | Status::Partly | Status::Unsure)
            || self.ahead == Some(Before::Here)
        {
            lesser.push(Status::Unsure.key());
        }
        entry
            .filter(col("status").is_in(lesser))
            .update(values! {
                status: self.outcome.status.key(),
                connection_id: self.outcome.connection,
                service_id: service_id,
                problem: problem,
                updated_at: at,
            })
            .await?;

        Ok(Written::Again { before })
    }
}

/// Writes the `row` of an entry, with what is `kept` of the mail. Gives the entry's id when something is.
async fn insert(row: Values, kept: Option<Kept>) -> laravel::Result<Option<i64>> {
    let Some(kept) = kept else {
        return db::table(LOG).insert_get_id(row, "id").await.map(|_| None);
    };
    let weight = i64::try_from(kept.weight()).unwrap_or(i64::MAX);

    db::transaction(async move |_| {
        let id: i64 = db::table(LOG).insert_get_id(row, "id").await?;
        db::table(CONTENTS)
            .insert(values! {
                log_id: id,
                shown: kept.shown,
                letter: kept.letter,
                weight: weight,
            })
            .await?;

        Ok(Some(id))
    })
    .await
}

/// Whether the database is held by somebody else's write, so that it takes this one later.
fn is_locked(error: &laravel::Error) -> bool {
    error
        .downcast_ref::<db::DatabaseError>()
        .and_then(db::DatabaseError::as_server_error)
        .is_some_and(|error| matches!(error.kind, db::ErrorKind::Busy | db::ErrorKind::Locked))
}

/// Takes what the mail of the entry `id` said out again, if somebody switched the keeping off while
/// the mail was on its way. Their clean-up is over by then, or it finds this too: whichever of the
/// two is later sees what the other did.
async fn only_while_kept(id: i64) -> laravel::Result<()> {
    let keeps: Option<bool> = store::settings_row().value("keeps_content").await?;
    if keeps != Some(true) {
        db::table(CONTENTS).filter(col("log_id").eq(id)).delete().await?;
    }

    Ok(())
}

/// How often `email` was tried, by its entry, or `None` when nobody can tell now.
pub(crate) async fn tries(email: &Email) -> Option<i64> {
    let entry = db::table(LOG).filter(col("mail").eq(number(email)));
    let asked = entry.use_write_connection().value("tries");

    tokio::time::timeout(WRITING, asked).await.ok()?.ok()?
}

/// The number of a mail, as its entry has it.
fn number(email: &Email) -> String {
    email.id().chars().take(64).collect()
}

/// The host this site is reached at: its own links are read by what follows it.
fn own_host() -> String {
    let url = &laravel::config().app.url;

    url.split_once("://")
        .map_or(url.as_str(), |(_, rest)| rest)
        .split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// What of the mail is kept, and why nothing is.
fn content(email: &Email, choices: &Choices, is_many: bool, own: &str) -> (Content, Option<Kept>) {
    if !choices.keeps_content {
        return (Content::Off, None);
    }
    if is_many {
        return (Content::Many, None);
    }
    let headers = || email.headers().iter().chain(email.tags());
    let written = || {
        [email.html(), email.text(), Some(email.subject())]
            .into_iter()
            .flatten()
            .chain(headers().map(|(_, value)| value.as_str()))
            .chain(email.attachments().iter().map(|file| file.file_name()))
    };
    // What is over by itself is over once it is encrypted, so nothing of it is read.
    if written().map(str::len).sum::<usize>() > MOST_KEPT {
        return (Content::Large, None);
    }
    let words = email.html().map(words::of);
    // An answer that goes to `reply+k3j9...@` is written in its reader's name.
    let senders = || {
        std::iter::once(email.from())
            .chain(email.reply_to())
            .flat_map(|address| [Some(address.email()), address.name()])
            .flatten()
    };
    let looks_private = {
        let shown = words.iter().map(|words| words.shown.as_str());
        let is_drawn = shown.clone().chain(email.text()).any(token::is_drawn);
        let across = words.iter().flat_map(|words| &words.across).map(String::as_str);
        let mut read = shown.chain(across).chain(written()).chain(senders());

        is_drawn || read.any(|part| token::is_in(&token::seen(part), own))
    };
    if looks_private {
        return (Content::Link, None);
    }

    match kept(email, words.map(|words| words.shown)) {
        Ok(kept) if kept.weight() > MOST_KEPT => (Content::Large, None),
        Ok(kept) => (Content::Kept, Some(kept)),
        Err(error) => {
            tracing::error!(%error, "Email: what a mail said isn't kept, because it couldn't be encrypted");

            (Content::Off, None)
        }
    }
}

/// The words of a mail, `page` those of its HTML, and the letter when it is whole.
fn kept(email: &Email, page: Option<String>) -> laravel::Result<Kept> {
    let text = email.text().unwrap_or_default();
    let page = page.filter(|page| !page.is_empty());
    let is_page = page.is_some();
    let says_else = page
        .as_ref()
        .is_some_and(|page| !page.split_whitespace().eq(text.split_whitespace()));
    let words = page.unwrap_or_else(|| text.to_owned());
    let lacks = if !email.attachments().is_empty() {
        Some(Lacks::Files)
    } else if options::is_instructed(email) {
        Some(Lacks::Instructions)
    } else {
        None
    };
    let letter = match lacks {
        Some(_) => None,
        None => Some(crypt::encrypt(Letter {
            mail: number(email),
            from: email.from().clone(),
            reply_to: email.reply_to().to_vec(),
            to: email.to().to_vec(),
            cc: email.cc().to_vec(),
            bcc: email.bcc().to_vec(),
            subject: email.subject().to_owned(),
            headers: email.headers().to_vec(),
            tags: email.tags().to_vec(),
            html: email.html().map(str::to_owned),
            text: email.text().map(str::to_owned),
        })?),
    };
    let shown = serde_json::to_string(&Shown {
        from: email.from().to_string(),
        files: email
            .attachments()
            .iter()
            .map(|file| file.file_name().to_owned())
            .collect(),
        words,
        is_page,
        text: (says_else && !text.trim().is_empty()).then(|| text.to_owned()),
        lacks,
    })?;

    Ok(Kept { shown, letter })
}

/// An address as the log keeps it: [whose it is](mailbox), no longer than its column. Of one that is longer the end is a
/// number made of the whole, so that it can't be taken for another one that begins the same.
pub(crate) fn as_sent(address: &str) -> String {
    let mailbox = mailbox(address);
    if mailbox.chars().count() <= LONGEST_ADDRESS {
        return mailbox;
    }
    let end = format!("…{}", &hex(&Sha256::digest(&mailbox))[..NUMBERED]);
    let begins = LONGEST_ADDRESS - end.chars().count();

    mailbox.chars().take(begins).chain(end.chars()).collect()
}

/// An address that somebody typed, as the log keeps it. They may have it from there already, `\u{200b}ada@example.test`.
pub(crate) fn as_typed(address: &str) -> String {
    let is_from_there = address.contains("\\u{") && address.chars().count() <= LONGEST_ADDRESS;

    if is_from_there {
        address.to_owned()
    } else {
        as_sent(address)
    }
}

/// An entry, as the list and its page read it.
#[derive(Debug, Clone, db::FromRow)]
pub(crate) struct Logged {
    pub(crate) id: i64,
    pub(crate) status: String,
    pub(crate) tries: i64,
    pub(crate) connection_id: Option<i64>,
    pub(crate) to_address: String,
    pub(crate) others: Option<String>,
    pub(crate) more: i64,
    pub(crate) subject: Option<String>,
    pub(crate) content: String,
    pub(crate) service_id: Option<String>,
    pub(crate) problem: Option<String>,
    pub(crate) repeats: Option<i64>,
    pub(crate) created_at: laravel::time::Timestamp,
    pub(crate) updated_at: laravel::time::Timestamp,
}

const COLUMNS: [&str; 14] = [
    "id",
    "status",
    "tries",
    "connection_id",
    "to_address",
    "others",
    "more",
    "subject",
    "content",
    "service_id",
    "problem",
    "repeats",
    "created_at",
    "updated_at",
];

/// The entries that are there for people: those up to the last "Delete all" are on their way out.
pub(crate) fn entries(choices: &Choices) -> Builder {
    db::table(LOG).filter(col("id").gt(choices.cleared_to))
}

/// The newest of `found`, `limit` after the first `offset`, as `sight` shows them.
pub(crate) async fn page(found: &Builder, offset: u64, limit: u64, sight: Sight) -> laravel::Result<Vec<Logged>> {
    let entries: Vec<Logged> = found
        .clone()
        .select(COLUMNS)
        .order_by(col("id").desc())
        .offset(offset)
        .limit(limit)
        .get()
        .await?;

    Ok(entries.into_iter().map(|entry| sight.of_entry(entry)).collect())
}

/// How many `found` are, after a page of them was read that held `got`. A page that isn't full is
/// the last, and needs no counting.
pub(crate) async fn count(found: &Builder, offset: u64, limit: u64, got: usize) -> laravel::Result<u64> {
    let got = got as u64;
    if got < limit && (got > 0 || offset == 0) {
        return Ok(offset + got);
    }

    found.count().await
}

/// The entry `id`, as `sight` shows it.
pub(crate) async fn find(choices: &Choices, id: i64, sight: Sight) -> laravel::Result<Option<Logged>> {
    let entry: Option<Logged> = entries(choices)
        .filter(col("id").eq(id))
        .select(COLUMNS)
        .first()
        .await?;

    Ok(entry.map(|entry| sight.of_entry(entry)))
}

/// The `part` of what was kept of the mail of `entry`, when it is to be kept still: what is on its way out after the
/// settings changed is nobody's any more.
async fn part_of(part: &'static str, choices: &Choices, entry: &Logged) -> laravel::Result<Option<String>> {
    let is_kept = choices.keeps_content && entry.id > choices.kept_after;
    if !is_kept || Content::of(&entry.content) != Content::Kept {
        return Ok(None);
    }
    let read: Option<Option<String>> = db::table(CONTENTS)
        .filter(col("log_id").eq(entry.id))
        .value(part)
        .await?;

    Ok(read.flatten())
}

/// What the log shows of what the mail of `entry` said, when that was kept.
pub(crate) async fn shown(choices: &Choices, entry: &Logged) -> laravel::Result<Option<Shown>> {
    let Some(shown) = part_of("shown", choices, entry).await? else {
        return Ok(None);
    };
    let shown = serde_json::from_str(&shown).ok();
    if shown.is_none() {
        // Another version of this package wrote it, say. The rest of the entry is there to be read.
        tracing::warn!(
            entry = entry.id,
            "Email: what is kept of an email in the log can't be read, so it counts as gone"
        );
    }

    Ok(shown)
}

/// Why a logged mail isn't sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Not {
    /// What it said isn't there.
    Kept,
    /// It can't be opened.
    Open,
    Whole(Lacks),
    /// Somebody did so a moment ago.
    Yet,
}

impl Not {
    pub(crate) const fn said(self) -> &'static str {
        match self {
            Self::Kept => "It can't be sent again, because what it said wasn't kept.",
            Self::Open => {
                "It can't be sent again, because the letter that was kept for it can't be opened or isn't its own. The first \
                 is so when the site has another APP_KEY now and its old one isn't in APP_PREVIOUS_KEYS, the second when \
                 somebody changed the database."
            }
            Self::Whole(Lacks::Files) => "It can't be sent again, because it had files with it and files aren't kept.",
            Self::Whole(Lacks::Instructions) => {
                "It can't be sent again: another package gave instructions with it for whoever sends it, and those aren't kept."
            }
            Self::Yet => "It was sent again a moment ago. Wait half a minute before you send it once more.",
        }
    }
}

/// Sends the mail of `entry` again, to the people it went to and to nobody else, as a mail of its
/// own with an entry of its own.
pub(crate) async fn again(
    choices: &Choices,
    entry: &Logged,
) -> laravel::Result<Result<laravel::Result<SentMessage>, Not>> {
    let Some(letter) = part_of("letter", choices, entry).await? else {
        let shown = shown(choices, entry).await?;
        let lacks = shown.and_then(|shown| shown.lacks);
        return Ok(Err(lacks.map_or(Not::Kept, Not::Whole)));
    };
    let mail: Option<String> = db::table(LOG).filter(col("id").eq(entry.id)).value("mail").await?;
    // The key opens every letter, and the row says only whose it lies with.
    let letter = crypt::decrypt::<Letter>(&letter)
        .ok()
        .filter(|letter| Some(&letter.mail) == mail.as_ref());
    let Some(letter) = letter else {
        // The error may say something of what was in it.
        tracing::warn!(
            entry = entry.id,
            "Email: the letter that was kept of an email in the log can't be opened with the application's key, or it is \
             another email's"
        );
        return Ok(Err(Not::Open));
    };
    // One statement on one row, so that of two presses at once one is first. A copy counts with the
    // entry it began with: each copy is an entry of its own, and could be sent again at once.
    let first = match entry.repeats {
        Some(first) if is_there(first).await? => first,
        _ => entry.id,
    };
    let at = now();
    let taken = db::table(LOG)
        .filter(col("id").eq(first))
        .filter(db::any([
            col("repeated_at").is_null(),
            col("repeated_at").lt(at - BETWEEN.seconds()),
        ]))
        .update(values! { repeated_at: at })
        .await?;
    if taken == 0 {
        return Ok(Err(Not::Yet));
    }

    let mut message = Message::new()
        .from(letter.from)
        .reply_to(letter.reply_to)
        .subject(letter.subject)
        .with(Repeats { entry: first });
    if let Some(html) = letter.html {
        message = message.html(html);
    }
    if let Some(text) = letter.text {
        message = message.text(text);
    }
    for (name, value) in letter.headers {
        message = message.header(&name, value);
    }
    for (name, value) in letter.tags {
        message = message.tag(&name, value);
    }

    Ok(Ok(laravel::mail::mailer(MAILER)
        .to(letter.to)
        .cc(letter.cc)
        .bcc(letter.bcc)
        .send(message)
        .await))
}

async fn is_there(id: i64) -> laravel::Result<bool> {
    db::table(LOG)
        .use_write_connection()
        .filter(col("id").eq(id))
        .exists()
        .await
}

/// Deletes every entry for whoever looks, at once. The rows go after it, in the background and with
/// the daily clean-up.
pub(crate) async fn clear() -> laravel::Result<()> {
    if let Some(newest) = newest().await? {
        store::settings_row()
            .filter(col("cleared_to").lt(newest))
            .update(values! { cleared_to: newest })
            .await?;
    }

    Ok(())
}

/// The newest entry's id. A copy of the database that others read from may not have it yet, and what
/// is to be deleted up to it would stay.
pub(crate) async fn newest() -> laravel::Result<Option<i64>> {
    db::table(LOG).use_write_connection().max("id").await
}

/// Deletes the entries `ids`, those of one page of the list, and what their mails said.
pub(crate) async fn delete(ids: &[i64]) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let ids = ids.to_vec();

    transaction_within(sweep::HOLDS, async move |_| {
        // In the order a mail writes them, so that neither waits for the other.
        let gone = db::table(LOG).filter(col("id").is_in(ids.clone())).delete().await?;
        db::table(CONTENTS).filter(col("log_id").is_in(ids)).delete().await?;

        Ok(gone)
    })
    .await
}
