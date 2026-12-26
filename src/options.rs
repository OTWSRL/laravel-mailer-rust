//! What packages tell a mailer about a mail (the framework's transport options).
//!
//! The framework gives an option only to whoever knows its type, and has no list of those a mail carries. So one
//! that nobody reads would be left out without a word: the mark of a mail that is for a sandbox, say, and the mail
//! would go to the person. Here is what tells.

use std::collections::BTreeMap;
use std::fmt::{self, Write};
use std::marker::PhantomData;

use laravel::mail::resend::{Template, Topic};
use laravel::mail::{Email, Message, TransportOption};
use otwdesign_admin::mail::{Awaited, Line, Private};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{Repeats, Test};
use crate::rest::RestOf;

/// Reads the option from a mail, and puts it on the one that is written anew.
type Carries = fn(&Email, Message, &mut Known) -> Message;

/// Finds the option on a mail. One that can't be read isn't known, and such a mail counts as one with others.
type Finds = fn(&Email, &mut Known);

/// The options that were found on a mail, by their names.
type Known = BTreeMap<&'static str, Value>;

/// A transport option that a service reads from the mails it sends: see [`Service::reads`](crate::Service::reads).
#[derive(Clone, Copy)]
pub struct Reads(Finds);

impl Reads {
    /// The option `T`, which the service gets with [`Letter::option`](crate::Letter::option).
    #[must_use]
    pub fn option<T: TransportOption>() -> Self {
        Self(find::<T>)
    }
}

impl fmt::Debug for Reads {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Reads").finish_non_exhaustive()
    }
}

/// What is known of the options that mails carry.
pub(crate) struct Options {
    /// Those that are carried over to a mail written anew.
    carried: Vec<Carries>,
    /// Those that a mail may lose, since the application said so.
    ignored: Vec<Finds>,
}

/// The marks that say how a mail is treated here, and that a mail through a connection may carry.
const MARKS: [Finds; 6] = [
    find::<Repeats>,
    find::<RestOf>,
    find::<Test>,
    find::<Private>,
    find::<Awaited>,
    find::<Line>,
];

impl Default for Options {
    fn default() -> Self {
        Self {
            carried: vec![
                carry::<Private>,
                carry::<Awaited>,
                carry::<Line>,
                carry::<Template>,
                carry::<Topic>,
            ],
            ignored: Vec::new(),
        }
    }
}

impl Options {
    pub(crate) fn carry<T: TransportOption>(&mut self) {
        self.carried.push(carry::<T>);
    }

    pub(crate) fn ignore<T: TransportOption>(&mut self) {
        self.ignored.push(find::<T>);
    }

    /// `message`, which is `email` written anew, with the options of `email`; or `None` when it has one that
    /// isn't known.
    pub(crate) async fn put_on(&self, mut message: Message, email: &Email) -> Option<Message> {
        // This package's own marks on a mail that is sent again say nothing to another mailer.
        let mut known = known(email, &[find::<Repeats>, find::<RestOf>], &self.ignored);
        for carries in &self.carried {
            message = carries(email, message, &mut known);
        }

        has_only(email, known).await.then_some(message)
    }

    /// The names of those options of `email` that somebody here knows, and that aren't among those a service `reads`.
    /// They stand in the program, and not in the mail.
    pub(crate) fn unread(&self, email: &Email, reads: &[Reads]) -> Vec<&'static str> {
        let mut read = Known::new();
        for Reads(find) in reads {
            find(email, &mut read);
        }
        let mut all = Known::new();
        for carries in &self.carried {
            let _ = carries(email, Message::new(), &mut all);
        }
        let ours = known(email, &MARKS, &self.ignored);
        all.retain(|name, _| !read.contains_key(name) && !ours.contains_key(name));

        all.into_keys().collect()
    }

    /// Whether whoever sends `email` through a connection leaves nothing of what a package said about it unread. A
    /// service reads the options in `reads`.
    pub(crate) async fn are_read(&self, email: &Email, reads: &[Reads]) -> bool {
        let mut known = known(email, &MARKS, &self.ignored);
        for Reads(find) in reads {
            find(email, &mut known);
        }

        has_only(email, known).await
    }
}

/// A mail with more text than this is looked through on a thread of its own: a megabyte takes up to ten
/// milliseconds, and as long nothing else would go on beside it.
const LARGE: usize = 256 * 1024;

async fn has_only(email: &Email, known: Known) -> bool {
    let texts = [email.html(), email.text()].into_iter().flatten();
    if texts.map(str::len).sum::<usize>() <= LARGE {
        return has_no_others(email, &known);
    }
    let email = email.clone();

    tokio::task::spawn_blocking(move || has_no_others(&email, &known))
        .await
        .unwrap_or(false)
}

/// Whether the mail carries options of other packages than this.
pub(crate) fn is_instructed(email: &Email) -> bool {
    !has_no_others(
        email,
        &known(email, &[find::<Repeats>, find::<RestOf>, find::<Line>], &[]),
    )
}

fn known(email: &Email, marks: &[Finds], ignored: &[Finds]) -> Known {
    let mut known = Known::new();
    for find in marks.iter().chain(ignored) {
        find(email, &mut known);
    }

    known
}

/// The option as it stands in the mail, and not as its type reads it: one that waited in the queue may be from
/// another version of its package, and what goes by that name may be another package's type.
#[derive(Serialize, Deserialize)]
#[serde(bound = "", transparent)]
struct AsItIs<T> {
    value: Value,
    #[serde(skip)]
    _of: PhantomData<T>,
}

impl<T: TransportOption> TransportOption for AsItIs<T> {
    const NAME: &'static str = T::NAME;
}

fn find<T: TransportOption>(email: &Email, known: &mut Known) {
    if let Ok(Some(option)) = email.option::<AsItIs<T>>() {
        known.insert(T::NAME, option.value);
    }
}

fn carry<T: TransportOption>(email: &Email, message: Message, known: &mut Known) -> Message {
    let Ok(Some(option)) = email.option::<AsItIs<T>>() else {
        return message;
    };
    known.insert(T::NAME, option.value.clone());

    message.with(option)
}

/// Whether the mail has no option but the `known` ones. All of them stand in what the framework writes of a mail
/// for a developer, at the end; should it write that in another way one day, each mail counts as one that has
/// others.
fn has_no_others(email: &Email, known: &Known) -> bool {
    let end = format!("options: {known:?} }}");
    let mut tail = Tail {
        most: end.len(),
        kept: String::new(),
    };

    write!(tail, "{email:?}").is_ok() && tail.kept.ends_with(&end)
}

/// Keeps the end of what is written to it: a mail may be long, and only its last words are asked for.
struct Tail {
    most: usize,
    kept: String,
}

impl Write for Tail {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        let end = |text: &str| {
            (0..=text.len().saturating_sub(self.most))
                .rev()
                .find(|at| text.is_char_boundary(*at))
        };
        let last = &part[end(part).unwrap_or(0)..];
        if last.len() < part.len() {
            self.kept.clear();
        }
        self.kept.push_str(last);
        if self.kept.len() > 2 * self.most + 4096 {
            let from = end(&self.kept).unwrap_or(0);
            self.kept.drain(..from);
        }

        Ok(())
    }
}
