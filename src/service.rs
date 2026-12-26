//! What sends the mail of a connection: a [`Service`], by this package, an application or
//! another package.

use std::collections::BTreeMap;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use laravel::container::Registrar;
use laravel::mail::SentMessage;
use otwdesign_admin::Field;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::gate::Gates;
use crate::letter::Letter;
use crate::notice::Notices;
use crate::options::{Options, Reads};
use crate::quiet::{Quietly, quietly};
use crate::readers::Readers;
use crate::room::Room;
use crate::secret;
use crate::sweep::Turns;
use crate::work::Lane;

/// The longest text of a failure that is kept or shown, in characters.
const LONGEST: usize = 250;

/// How many mails a service is given at once unless it says otherwise.
const AT_ONCE: usize = 10;

/// How many mails at once read the settings, or write their entry. Each takes a thousandth of a second
/// or a few, so nobody waits for a place but behind a table that is held. The framework gives a copy
/// of the application ten connections to the database.
const LANE: usize = 3;

/// How long a service has to judge what was typed. Somebody waits for the form.
const JUDGING: Duration = Duration::from_secs(5);

/// How much memory the log's entries that aren't written yet may take, in thousands of bytes: somebody may hold
/// the log's table while mails go. That is some ten thousand entries, or some hundred with large contents.
const WAITING: usize = 16_000;

/// How many judgements of one service are under way at once, with those that nobody waits for any more. One
/// that blocks its thread can't be ended, and the threads are those that passwords are hashed on.
const JUDGES: usize = 4;

/// An email service, or another way out for mail, that a connection can be made with.
///
/// Its fields are data: the admin draws them on the connection's form, checks them, and hands
/// back what was typed, the passwords too, to [`check`](Self::check) and to [`send`](Self::send).
/// This package's own seven are nothing but users of this trait.
///
/// Its id, its label and its fields are asked for once, when it is added. They are the same for
/// everybody and for as long as the application runs.
///
/// ```ignore
/// struct Pigeons;
///
/// impl Service for Pigeons {
///     fn id(&self) -> &str { "pigeons" }
///
///     fn label(&self) -> &str { "Pigeon post" }
///
///     fn fields(&self) -> Vec<Field> {
///         vec![
///             Field::text("loft", "Loft").required(),
///             Field::password("whistle", "Whistle").required(),
///         ]
///     }
///
///     async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
///         let bird = loft(settings.get("loft"), settings.get("whistle")).await
///             .map_err(|_| Failure::not_now("The loft can't be reached."))?;
///         bird.carry(letter.recipients(), letter.text()).await
///             .map(SentMessage::new)
///             .map_err(|_| Failure::not_known("The bird left and didn't come back."))
///     }
/// }
///
/// // In a provider's `register`, or in the application's `with_services`:
/// app.mailer().service(Pigeons);
/// ```
pub trait Service: Send + Sync + 'static {
    /// The service's name in the database: lowercase letters, digits and `-`, beginning with a
    /// letter, 32 characters at most. A connection is kept under it, so it stays as it is.
    fn id(&self) -> &str;

    /// What people call it: "Postmark".
    fn label(&self) -> &str;

    /// What a connection with it needs. A [password](Field::password) field is a secret: it is
    /// kept encrypted and never shown again.
    ///
    /// Of the admin's fields, text, email, password, textarea, select and checkbox fields can be
    /// used, without a [condition](Field::when) of their own. A field's help says where a person
    /// finds what it asks for.
    fn fields(&self) -> Vec<Field>;

    /// The keys of the fields that may change while the secrets stay as they are.
    ///
    /// Any other field, once changed, asks for the secrets again: a password was typed for one
    /// server, and whoever may change the server's name must not be able to send it to another.
    /// So name a field here only when nothing in it says where the secrets go. Another version of the service
    /// may name others: a field that is free no longer has to be as it was when the secrets were typed.
    fn free(&self) -> &[&str] {
        &[]
    }

    /// Judges what was typed, beyond what the fields themselves ask for. The outer result is for
    /// something that went wrong while judging; the inner one is the person's to mend.
    ///
    /// It has five seconds. Nothing is held while it works. When it fails, hangs or panics the
    /// person is told that nothing was saved.
    fn check(&self, settings: &Settings) -> impl Future<Output = laravel::Result<Result<(), Problem>>> + Send {
        let _ = settings;

        async { Ok(Ok(())) }
    }

    /// How many mails the service takes at once from one sender, for each copy of the application.
    ///
    /// More of them wait for a moment, and a mail that waited too long is a failure like another.
    /// One of the places is kept for private mails, such as sign-in codes, so that no number of others
    /// keeps them from going out.
    fn at_once(&self, settings: &Settings) -> usize {
        let _ = settings;

        AT_ONCE
    }

    /// Whether the service is given the addresses of a mail's files on the web and fetches them by itself, from
    /// [`Letter::attachments`]. For every other one they are fetched before its turn.
    fn fetches_files(&self) -> bool {
        false
    }

    /// Whether a mail has to name somebody in [`Letter::to`]. After a service that took a mail for some, the others may
    /// all be hidden recipients. A service that needs somebody there is given the mail for one after the other, each
    /// alone. One that is told beside the mail whom it goes to, as a mail server is, says no.
    fn needs_to(&self) -> bool {
        true
    }

    /// The transport options that the service reads from a mail ([`Letter::option`]), such as `resend::Topic`:
    /// `vec![Reads::option::<Topic>()]`. A mail with an option that the service of a connection doesn't read isn't sent
    /// through it, unless the application [may lose](Mailer::ignores) that option.
    fn reads(&self) -> Vec<Reads> {
        Vec::new()
    }

    /// Sends one mail.
    ///
    /// It has a few seconds, more for a mail with large files, and is dropped after that: the
    /// backup connection has to have its turn while somebody still waits. Say
    /// [`Letter::handing_over`] right before the mail itself leaves: an answer to a mail that is out
    /// of the house is waited for longer. Say [`Letter::says_when`] first of all, so that a mail which never
    /// left counts as one. Nothing is held while it works, and one that panics is a
    /// failure like another. Wait, never block the thread: it is everybody's.
    ///
    /// Send it yourself. A mail that you send with the application's mail comes round to the connections, and
    /// they refuse it.
    ///
    /// Say how a failure ended with [`Failure::refused`], [`Failure::not_now`], [`Failure::busy`] or
    /// [`Failure::not_known`]. Don't write the mail or the settings into a log.
    fn send(
        &self,
        settings: &Settings,
        letter: &Letter<'_>,
    ) -> impl Future<Output = Result<SentMessage, Failure>> + Send;
}

/// What a connection's fields hold, the secrets with them, by the fields' keys.
///
/// A field nobody filled in is empty here. Printed for debugging it shows the names and none of
/// the values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings(BTreeMap<String, String>);

impl Settings {
    /// The value of the field `key`, or an empty text.
    #[must_use]
    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).map_or("", String::as_str)
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for Settings {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(values: T) -> Self {
        Self(
            values
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        )
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Settings ")?;
        formatter.debug_set().entries(self.0.keys()).finish()
    }
}

/// How a mail that didn't go ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The service won't take this mail, now or later: a recipient that doesn't exist, a mail
    /// that is too large.
    Refused,
    /// The service couldn't take it now: it can't be reached, it asked to wait, it didn't accept
    /// the key.
    NotNow,
    /// The mail was handed over and no answer came: it may have gone.
    NotKnown,
}

/// Why a mail didn't go through a connection.
///
/// Whichever it was, the backup connection is tried. The queue tries again later, unless every
/// connection refused the mail.
#[derive(Clone)]
pub struct Failure {
    end: End,
    is_busy: bool,
    /// Whether it is so for this mail alone, as far as anybody can tell.
    is_its_own: bool,
    /// Whether it was said of one address, and is true of the service or of this site.
    is_general: bool,
    is_repeatable: bool,
    /// Whether this service will say the same another time, while the next one may take the mail.
    is_its_last_word: bool,
    why: String,
    /// Whether the reason ends with a number in brackets.
    is_numbered: bool,
    said: Option<String>,
}

impl Failure {
    /// This mail will never go through this connection.
    ///
    /// `why` is written into the email log and the application's log, which people read who are shown neither the
    /// mail nor the key. So it is a sentence that stands in your program, and what the service calls the reason goes
    /// beside it as a [number](Self::numbered). What a service answers may repeat the mail or the key, in whatever
    /// writing: it goes into [`said`](Self::said) and nowhere else.
    ///
    /// ```
    /// use otwdesign_mailer::Failure;
    ///
    /// let failure = Failure::refused("Postmark refused the mail.").numbered("HTTP", 422);
    /// assert_eq!(failure.why(), "Postmark refused the mail (HTTP 422).");
    /// ```
    ///
    /// A reason that is put together while the mail is on its way isn't taken:
    ///
    /// ```compile_fail
    /// # let answer = String::from("no such code: 482913");
    /// otwdesign_mailer::Failure::refused(&format!("Postmark refused the mail: {answer}"));
    /// ```
    #[must_use]
    pub fn refused(why: &'static str) -> Self {
        Self::of(End::Refused, why)
    }

    /// The service couldn't take the mail now. `why` as for [`refused`](Self::refused).
    #[must_use]
    pub fn not_now(why: &'static str) -> Self {
        Self::of(End::NotNow, why)
    }

    /// The service takes no more mails at this moment, and will in the next: it has too many calls, or
    /// was asked too often. It is [`not_now`](Self::not_now), and a private mail, which somebody waits
    /// for, is tried again while there is time. `why` as for [`refused`](Self::refused).
    #[must_use]
    pub fn busy(why: &'static str) -> Self {
        Self::not_now(why).for_a_moment()
    }

    /// The mail was handed over and no answer came, so it may have gone. `why` as for
    /// [`refused`](Self::refused).
    #[must_use]
    pub fn not_known(why: &'static str) -> Self {
        Self::of(End::NotKnown, why)
    }

    /// The same with the service's number for it behind the reason, and what kind of number that is: `"HTTP"` and
    /// 422. One more goes beside the first.
    #[must_use]
    pub fn numbered(mut self, kind: &'static str, number: u16) -> Self {
        let (end, before) = if self.is_numbered { (").", ", ") } else { (".", " (") };
        let words = self.why.strip_suffix(end).unwrap_or(&self.why);
        self.why = cleaned(&format!("{words}{before}{kind} {number})."));
        self.is_numbered = true;

        self
    }

    /// The service's own words. They are shown to the person who sends a test email, whose text
    /// is always the same, and kept nowhere.
    #[must_use]
    pub fn said(mut self, words: impl AsRef<str>) -> Self {
        let words = cleaned(words.as_ref());
        self.said = (!words.is_empty()).then_some(words);
        self
    }

    /// A reason of this package's own, which holds a name or a number that the program knows, and nothing that came
    /// with a mail or an answer.
    pub(crate) fn of(end: End, why: impl AsRef<str>) -> Self {
        Self {
            end,
            is_busy: false,
            is_its_own: false,
            is_general: false,
            is_repeatable: false,
            is_its_last_word: false,
            why: cleaned(why.as_ref()),
            is_numbered: false,
            said: None,
        }
    }

    /// The same, for as long as the service has too much to do.
    pub(crate) const fn for_a_moment(mut self) -> Self {
        self.is_busy = true;

        self
    }

    /// The same, for what the service said when it was asked about one of the mail's addresses.
    #[cfg(feature = "smtp")]
    pub(crate) const fn about_this_mail(mut self) -> Self {
        self.is_its_own = true;

        self
    }

    /// The same, for what it said there and would say of everybody.
    #[cfg(feature = "smtp")]
    pub(crate) const fn about_everybody(mut self) -> Self {
        self.is_general = true;

        self
    }

    /// Whether what it was said of is all that it is about.
    pub(crate) const fn is_about_that_alone(&self) -> bool {
        !self.is_general
    }

    /// The same without the service's own words when they repeat one of `secrets`: whoever reads them may not be who
    /// typed it.
    pub(crate) fn without_secrets<'a>(mut self, mut secrets: impl Iterator<Item = &'a str>) -> Self {
        if let Some(said) = &self.said
            && secrets.any(|secret| secret::is_in(said, secret))
        {
            self.said = Some("words that repeat the password or key, so they aren't shown.".to_owned());
        }

        self
    }

    /// The same, and whether the service would know the mail again.
    pub(crate) fn repeatable(mut self, is_repeatable: bool) -> Self {
        self.is_repeatable = is_repeatable;

        self
    }

    /// Whether another try brings the mail no second time.
    pub(crate) const fn is_repeatable(&self) -> bool {
        self.is_repeatable
    }

    /// How it ended.
    #[must_use]
    pub const fn end(&self) -> End {
        self.end
    }

    /// Whether the service answered, about this one mail as far as anybody can tell: the next one may go.
    pub(crate) const fn is_an_answer(&self) -> bool {
        !self.is_busy && (self.is_numbered || matches!(self.end, End::Refused))
    }

    /// The same, but not for good: what one service refuses another may take.
    #[cfg(feature = "smtp")]
    pub(crate) const fn for_now(mut self) -> Self {
        if matches!(self.end, End::Refused) {
            self.end = End::NotNow;
            self.is_its_last_word = true;
        }

        self
    }

    /// The same for somebody the service wasn't handed the mail for yet: they don't have it.
    pub(crate) fn before_it_left(self) -> Self {
        match self.end {
            End::NotKnown => Self::not_now("It wasn't asked about this address any more."),
            _ => self,
        }
    }

    /// Whether it makes sense to ask the same service another time.
    pub(crate) const fn may_change(&self) -> bool {
        matches!(self.end, End::NotNow) && !self.is_its_last_word
    }

    /// Whether the service only had too much to do at that moment.
    pub(crate) const fn is_busy(&self) -> bool {
        self.is_busy
    }

    /// Whether other mails had better wait before the service is asked again.
    pub(crate) const fn is_everybodys(&self) -> bool {
        self.is_busy && !self.is_its_own
    }

    /// Why, in the words of whoever wrote the service.
    #[must_use]
    pub fn why(&self) -> &str {
        &self.why
    }

    /// The service's own words, for the person who sends a test email.
    pub(crate) fn words(&self) -> Option<&str> {
        self.said.as_deref()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.why)
    }
}

/// Without the service's own words, which may repeat what it was sent.
impl fmt::Debug for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Failure")
            .field("end", &self.end)
            .field("why", &self.why)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for Failure {}

/// `text` in one line of plain letters.
pub(crate) fn in_a_line(text: &str) -> String {
    let plain: String = text
        .chars()
        .map(|letter| if is_plain(letter) { letter } else { ' ' })
        .collect();

    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The reason `why`, or a word in its place when it repeats one of `secrets`.
fn not_repeating<'a>(why: String, mut secrets: impl Iterator<Item = &'a str>) -> String {
    if secrets.any(|secret| secret::is_telling(secret) && secret::is_in(&why, secret)) {
        return "It gave a reason that repeats the password or key, so it isn't shown.".to_owned();
    }

    why
}

/// `text` in one line of plain letters, no longer than what is kept.
pub(crate) fn cleaned(text: &str) -> String {
    let words = in_a_line(text);
    if words.chars().count() <= LONGEST {
        return words;
    }

    let mut cut: String = words.chars().take(LONGEST - 1).collect();
    cut.push('…');
    cut
}

/// Whether `letter` can stand in a line without changing how the rest is read: no control
/// characters, and none of those that turn the direction of a text around or don't show. (Those are
/// Unicode's default ignorable characters, and the empty pattern of braille.)
pub(crate) fn is_plain(letter: char) -> bool {
    !letter.is_control()
        && !matches!(
            letter,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fff8}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// What is wrong with what was typed for a connection, as [`Service::check`] says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    field: Option<String>,
    why: String,
}

impl Problem {
    /// The field `key` is wrong, and why, in words for the person who typed it.
    pub fn field(key: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            field: Some(key.into()),
            why: why.into(),
        }
    }

    /// All of it together is wrong, and why.
    pub fn form(why: impl Into<String>) -> Self {
        Self {
            field: None,
            why: why.into(),
        }
    }

    /// The same with no more words than a person reads, for a service may have put a whole answer in,
    /// and with none that repeat one of `secrets`: a kept one is judged whoever changes something else.
    fn without_secrets<'a>(self, secrets: impl Iterator<Item = &'a str>) -> Self {
        Self {
            field: self.field.map(|key| key.chars().take(LONGEST).collect()),
            why: not_repeating(cleaned(&self.why), secrets),
        }
    }

    /// The key of the field it is about.
    pub(crate) fn key(&self) -> Option<&str> {
        self.field.as_deref()
    }

    pub(crate) fn why(&self) -> &str {
        &self.why
    }
}

pub(crate) type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What of a [`Service`] runs while the application does.
trait Works: Send + Sync {
    fn check<'a>(&'a self, settings: &'a Settings) -> Pending<'a, laravel::Result<Result<(), Problem>>>;
    fn at_once(&self, settings: &Settings) -> usize;
    fn send<'a>(&'a self, settings: &'a Settings, letter: &'a Letter<'a>) -> Pending<'a, Result<SentMessage, Failure>>;
}

impl<S: Service> Works for S {
    fn check<'a>(&'a self, settings: &'a Settings) -> Pending<'a, laravel::Result<Result<(), Problem>>> {
        Box::pin(Service::check(self, settings))
    }

    fn at_once(&self, settings: &Settings) -> usize {
        Service::at_once(self, settings)
    }

    fn send<'a>(&'a self, settings: &'a Settings, letter: &'a Letter<'a>) -> Pending<'a, Result<SentMessage, Failure>> {
        Box::pin(Service::send(self, settings, letter))
    }
}

/// A service that was added: what it says of itself, read once, and its work.
///
/// So a list and a form run none of its code, and nothing it does can break them.
pub(crate) struct Offered {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) fields: Vec<Field>,
    pub(crate) free: Vec<String>,
    pub(crate) fetches_files: bool,
    pub(crate) needs_to: bool,
    pub(crate) reads: Vec<Reads>,
    /// Whether this package brought it.
    pub(crate) is_ours: bool,
    works: Box<dyn Works>,
    judges: Arc<Semaphore>,
}

impl Offered {
    fn of(service: impl Service, is_ours: bool) -> Self {
        Self {
            id: service.id().to_owned(),
            label: service.label().to_owned(),
            fields: service.fields(),
            free: service.free().iter().map(|key| (*key).to_owned()).collect(),
            fetches_files: service.fetches_files(),
            needs_to: service.needs_to(),
            reads: service.reads(),
            is_ours,
            works: Box::new(service),
            judges: Arc::new(Semaphore::new(JUDGES)),
        }
    }

    /// What the service says of `settings`. It is another's code: it may fail, take for ever, block its
    /// thread or panic, and none of them says that the settings are right.
    pub(crate) async fn check(self: &Arc<Self>, settings: &Settings) -> Result<(), Problem> {
        let place = tokio::time::timeout(JUDGING, Arc::clone(&self.judges).acquire_owned()).await;
        let Ok(Ok(place)) = place else {
            tracing::error!(
                service = self.id,
                "Email: a service is still at work on what was typed for it before, and takes no more"
            );
            return Err(self.cant_judge());
        };
        let (service, typed) = (Arc::clone(self), settings.clone());
        // On a thread of its own: one that blocks it keeps nobody else waiting, and is not waited for.
        let judging = laravel::task::spawn_blocking(move || {
            let _place = place;
            let judging = async { tokio::time::timeout(JUDGING, Quietly(service.works.check(&typed))).await };

            tokio::runtime::Handle::current().block_on(judging)
        });
        let late = || format!("it took more than {} seconds", JUDGING.as_secs());
        let why = match tokio::time::timeout(JUDGING, judging).await {
            Ok(Ok(Ok(Ok(judged)))) => {
                return judged.map_err(|problem| problem.without_secrets(self.secrets_in(settings)));
            }
            Ok(Ok(Ok(Err(error)))) => {
                // It may quote what it was handed, so only its kind is said.
                format!("it failed with the status {}", error.status().as_u16())
            }
            Ok(Err(_)) => "it panicked".to_owned(),
            Ok(Ok(Err(_))) | Err(_) => late(),
        };
        tracing::error!(
            service = self.id,
            "Email: a service couldn't judge what was typed for it: {why}"
        );

        Err(self.cant_judge())
    }

    fn cant_judge(&self) -> Problem {
        Problem::form(format!(
            "What you typed for {} couldn't be checked now, so nothing was saved. Try again in a moment.",
            self.label
        ))
    }

    /// How many mails it takes at once. It is another's code, too, and may panic: the mail hasn't left then.
    pub(crate) fn at_once(&self, settings: &Settings) -> Result<usize, Failure> {
        std::panic::catch_unwind(AssertUnwindSafe(|| quietly(|| self.works.at_once(settings)))).map_err(|_| {
            let why = format!("{} broke down before the mail was handed to it.", self.label);

            Failure::of(End::NotNow, why)
        })
    }

    pub(crate) async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        Quietly(self.works.send(settings, letter)).await
    }

    /// The name of its field `key` on a form that has the other services' fields too. No two are the
    /// same: [`Mailer::problem`] looks.
    pub(crate) fn form_key(&self, key: &str) -> String {
        format!("{}_{key}", self.id.replace('-', "_"))
    }

    /// The fields that hold its passwords and keys.
    pub(crate) fn secrets(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|field| is_secret(field))
    }

    /// The keys of its fields that say where the secrets go.
    pub(crate) fn telling(&self) -> impl Iterator<Item = &str> {
        self.fields
            .iter()
            .filter(|field| !is_secret(field) && !self.free.contains(&field.key))
            .map(|field| field.key.as_str())
    }

    /// Its passwords and keys in `settings`.
    pub(crate) fn secrets_in<'a>(&self, settings: &'a Settings) -> impl Iterator<Item = &'a str> {
        self.secrets().map(|field| settings.get(&field.key))
    }
}

pub(crate) fn is_secret(field: &Field) -> bool {
    matches!(field.kind, otwdesign_admin::FieldKind::Password)
}

/// The registry of email services. Reach it with [`RegistersMailer::mailer`] inside a provider's
/// `register` or the application's `with_services`.
#[derive(Default)]
pub struct Mailer {
    services: Vec<Arc<Offered>>,
    turns: Turns,
    gates: Gates,
    lanes: Lanes,
    readers: Readers,
    notices: Notices,
    options: Options,
    /// Writes down who manages users: the provider alone knows the application's user type.
    looks: Option<fn() -> Pending<'static, laravel::Result<()>>>,
}

/// The places for what is asked of the database on a mail's way, so that a table that is held keeps
/// no more than these connections from the rest of the application.
pub(crate) struct Lanes {
    /// How mail goes.
    pub(crate) settings: Lane,
    /// The entries of the log.
    pub(crate) entries: Lane,
    /// Not of the database: the memory for the files that are fetched from the web.
    pub(crate) files: Arc<Room>,
    /// The memory of entries that aren't written yet, in thousands of bytes.
    waiting: Arc<Semaphore>,
}

impl Lanes {
    /// Room for `weight` bytes of an entry, or `None` when those that aren't written yet have it all.
    pub(crate) fn room(&self, weight: usize) -> Option<OwnedSemaphorePermit> {
        let thousands = u32::try_from(weight.div_ceil(1_000)).ok()?;

        Arc::clone(&self.waiting).try_acquire_many_owned(thousands).ok()
    }
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            settings: Lane::new(LANE),
            entries: Lane::new(LANE),
            files: Arc::default(),
            waiting: Arc::new(Semaphore::new(WAITING)),
        }
    }
}

impl fmt::Debug for Mailer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<&str> = self.services.iter().map(|service| service.id.as_str()).collect();

        formatter.debug_struct("Mailer").field("services", &ids).finish()
    }
}

impl Mailer {
    /// Adds a service. With two of one [id](Service::id) the application doesn't start, and says
    /// which two.
    pub fn service(&mut self, service: impl Service) -> &mut Self {
        self.services.push(Arc::new(Offered::of(service, false)));
        self
    }

    /// Adds one that this package brings. It is a service like any other, whose code is this package's own.
    pub(crate) fn our(&mut self, service: impl Service) -> &mut Self {
        self.services.push(Arc::new(Offered::of(service, true)));
        self
    }

    /// Carries the transport option `T` over to the application's own mailer, which gets a copy of each mail
    /// while no connection is chosen.
    ///
    /// The framework gives an option of a mail only to whoever knows its type. A mail with one that nobody
    /// named here isn't sent through that mailer: the option may be what keeps it from the person it is
    /// addressed to. The private mark, `resend::Template` and `resend::Topic` are known. It says nothing of the mails
    /// that go through a connection: see [`ignores`](Self::ignores).
    ///
    /// ```ignore
    /// app.mailer().carries::<Sandbox>();
    /// ```
    pub fn carries<T: laravel::mail::TransportOption>(&mut self) -> &mut Self {
        self.options.carry::<T>();
        self
    }

    /// Says that a mail may go through a connection whose service doesn't read the transport option `T`: it is a
    /// note, and nothing that decides who gets the mail or what it says.
    ///
    /// A mail with an option that is neither read by the service nor named here isn't sent through that connection. A
    /// service says what it reads with [`Service::reads`]. The marks of the admin are known.
    ///
    /// ```ignore
    /// app.mailer().ignores::<Campaign>();
    /// ```
    pub fn ignores<T: laravel::mail::TransportOption>(&mut self) -> &mut Self {
        self.options.ignore::<T>();
        self
    }

    pub(crate) const fn options(&self) -> &Options {
        &self.options
    }

    /// Whose turn it is to clean the log up.
    pub(crate) const fn turns(&self) -> &Turns {
        &self.turns
    }

    /// The places of each connection.
    pub(crate) const fn gates(&self) -> &Gates {
        &self.gates
    }

    pub(crate) const fn lanes(&self) -> &Lanes {
        &self.lanes
    }

    /// The places to read the log at.
    pub(crate) const fn readers(&self) -> &Readers {
        &self.readers
    }

    /// The words that are owed to the managers.
    pub(crate) const fn notices(&self) -> &Notices {
        &self.notices
    }

    pub(crate) fn look_with(&mut self, looks: fn() -> Pending<'static, laravel::Result<()>>) {
        self.looks = Some(looks);
    }

    /// Writes down who manages users now.
    pub(crate) fn looks(&self) -> Pending<'static, laravel::Result<()>> {
        self.looks
            .map_or_else(|| Box::pin(async { Ok(()) }) as _, |looks| looks())
    }

    /// The services, in the order they were added.
    pub(crate) fn services(&self) -> &[Arc<Offered>] {
        &self.services
    }

    pub(crate) fn find(&self, id: &str) -> Option<Arc<Offered>> {
        self.services.iter().find(|service| service.id == id).cloned()
    }

    /// What is wrong with the services that were added, in words for the developer.
    pub(crate) fn problem(&self) -> Option<String> {
        for (nth, service) in self.services.iter().enumerate() {
            let id = &service.id;
            if !is_id(id) {
                return Some(format!(
                    "the service `{}` has the id `{id}`: an id is lowercase letters, digits and `-`, begins with a \
                     letter and has 32 characters at most",
                    service.label
                ));
            }
            if let Some(other) = self.services[..nth].iter().find(|other| &other.id == id) {
                return Some(format!(
                    "the services `{}` and `{}` both have the id `{id}`: remove one of them",
                    other.label, service.label
                ));
            }
            if let Some(problem) = problem_of_fields(service) {
                return Some(format!("the service `{}` {problem}", service.label));
            }
        }
        // `a-b` with a field `c` and `a` with a field `b_c` would be one field of the form.
        let mut form: BTreeMap<String, &str> = BTreeMap::new();
        for service in &self.services {
            for field in &service.fields {
                if let Some(other) = form.insert(service.form_key(&field.key), &service.id) {
                    return Some(format!(
                        "the field `{}` of the service `{}` has the name of a field of `{other}` on the connection's form: \
                         give it another key",
                        field.key, service.id
                    ));
                }
            }
        }

        None
    }
}

/// What is wrong with a service's fields.
fn problem_of_fields(service: &Offered) -> Option<String> {
    use otwdesign_admin::FieldKind;

    let fields = &service.fields;
    for (nth, field) in fields.iter().enumerate() {
        let key = &field.key;
        if !is_key(key) {
            return Some(format!(
                "has a field with the key `{key}`: a key is lowercase letters, digits and `_`, begins with a letter \
                 and has 32 characters at most"
            ));
        }
        if fields[..nth].iter().any(|other| &other.key == key) {
            return Some(format!("has two fields with the key `{key}`"));
        }
        if !matches!(
            field.kind,
            FieldKind::Text
                | FieldKind::Email
                | FieldKind::Password
                | FieldKind::Textarea
                | FieldKind::Select(_)
                | FieldKind::Checkbox
        ) {
            return Some(format!(
                "has the field `{key}` of a kind a connection's form doesn't take: use a text, an email, a password, \
                 a textarea, a select or a checkbox field"
            ));
        }
        if field.when.is_some() {
            return Some(format!(
                "has the field `{key}` with a condition of its own: a connection's form shows a service's fields when \
                 that service is chosen"
            ));
        }
        if is_secret(field) && service.free.contains(key) {
            return Some(format!("names its secret `{key}` as a field that is free to change"));
        }
    }

    None
}

fn is_id(id: &str) -> bool {
    is_name(id, b'-')
}

fn is_key(key: &str) -> bool {
    is_name(key, b'_')
}

fn is_name(name: &str, joined_by: u8) -> bool {
    name.len() <= 32
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == joined_by)
}

/// Gives a provider's `register` and the application's `with_services` the registry of email
/// services: `app.mailer()`.
pub trait RegistersMailer {
    /// The registry.
    fn mailer(&mut self) -> &mut Mailer;
}

impl RegistersMailer for Registrar {
    fn mailer(&mut self) -> &mut Mailer {
        self.builder()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Named(&'static str, Vec<Field>);

    impl Service for Named {
        fn id(&self) -> &str {
            self.0
        }

        fn label(&self) -> &str {
            "Named"
        }

        fn fields(&self) -> Vec<Field> {
            self.1.clone()
        }

        fn free(&self) -> &[&str] {
            &["free"]
        }

        async fn send(&self, _: &Settings, _: &Letter<'_>) -> Result<SentMessage, Failure> {
            Ok(SentMessage::default())
        }
    }

    #[test]
    fn the_entries_that_wait_have_so_much_room_and_no_more() {
        let lanes = Lanes::default();
        let held: Vec<_> = (0..100).map_while(|_| lanes.room(400_000)).collect();
        assert_eq!(held.len(), 40, "sixteen megabytes of them");
        assert!(lanes.room(1).is_none());
        drop(held);
        assert!(lanes.room(1).is_some());
    }

    fn problem(services: Vec<Named>) -> String {
        let mut mailer = Mailer::default();
        for service in services {
            mailer.service(service);
        }

        mailer.problem().unwrap_or_default()
    }

    #[test]
    fn a_service_is_added_under_a_name_of_its_own() {
        assert_eq!(problem(vec![Named("one", vec![]), Named("two-2", vec![])]), "");
        assert!(problem(vec![Named("one", vec![]), Named("one", vec![])]).contains("both have the id `one`"));
        for id in ["", "One", "1one", "one_two", "one two", &"a".repeat(33)] {
            let id: &'static str = String::from(id).leak();
            assert!(
                problem(vec![Named(id, vec![])]).contains("begins with a letter"),
                "{id}"
            );
        }
    }

    #[test]
    fn a_service_takes_the_fields_a_form_can_draw_for_it() {
        let fields = |fields: Vec<Field>| problem(vec![Named("one", fields)]);

        assert_eq!(
            fields(vec![Field::text("host", "Host"), Field::password("key", "Key")]),
            ""
        );
        assert!(fields(vec![Field::text("Host", "Host")]).contains("key `Host`"));
        assert!(fields(vec![Field::text("a", "A"), Field::text("a", "B")]).contains("two fields"));
        assert!(fields(vec![Field::rich_text("a", "A")]).contains("doesn't take"));
        assert!(fields(vec![Field::password("free", "Key")]).contains("free to change"));
    }

    #[test]
    fn no_two_fields_have_one_name_on_the_form() {
        let one = || Field::text("c", "C");
        let other = Field::text("b_c", "C");

        assert_eq!(problem(vec![Named("a", vec![one()]), Named("a-b", vec![one()])]), "");
        assert!(problem(vec![Named("a", vec![other]), Named("a-b", vec![one()])]).contains("another key"));
    }

    #[test]
    fn neither_settings_nor_a_failure_print_what_they_hold() {
        let settings: Settings = [("key", "s3cret"), ("host", "mail.example.com")].into_iter().collect();
        assert_eq!(settings.get("key"), "s3cret");
        assert_eq!(settings.get("none"), "");
        assert_eq!(format!("{settings:?}"), r#"Settings {"host", "key"}"#);

        let failure = Failure::refused("It refused the mail.")
            .numbered("HTTP", 422)
            .said("no such key s3cret");
        assert_eq!(failure.words(), Some("no such key s3cret"));
        for printed in [format!("{failure}"), format!("{failure:?}"), format!("{failure:#?}")] {
            assert!(printed.contains("HTTP 422") && !printed.contains("s3cret"), "{printed}");
        }
    }

    #[test]
    fn a_reason_has_the_services_numbers_behind_it() {
        let failure = Failure::not_now("It takes no mail now.").numbered("HTTP", 422);
        assert_eq!(failure.why(), "It takes no mail now (HTTP 422).");
        let failure = failure.numbered("error", 300);
        assert_eq!(failure.why(), "It takes no mail now (HTTP 422, error 300).");
        assert_eq!(Failure::busy("Wait").numbered("SMTP", 421).why(), "Wait (SMTP 421).");
        assert_eq!(
            Failure::busy("Wait (a bit).").numbered("SMTP", 421).why(),
            "Wait (a bit) (SMTP 421)."
        );
    }

    #[test]
    fn words_from_outside_are_one_plain_line_of_a_bounded_length() {
        assert_eq!(cleaned("  one\r\n\ttwo\u{202e}three\0four "), "one two three four");
        assert_eq!(cleaned("plain"), "plain");
        let long = cleaned(&"é".repeat(5000));
        assert_eq!(long.chars().count(), LONGEST);
        assert!(long.ends_with('…'));
        assert!(Failure::not_now("no").said(" \n ").words().is_none());
    }
}
