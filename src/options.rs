//! What packages tell a mailer about a mail (the framework's transport options).
//!
//! The framework gives an option only to whoever knows its type, and has no list of those a mail carries. So
//! where a mail is written anew, an option nobody knows would be left out without a word: the mark of a mail
//! that is for a sandbox, say. Here is what tells.

use std::collections::BTreeMap;
use std::fmt::{self, Write};
use std::marker::PhantomData;

use laravel::mail::resend::{Template, Topic};
use laravel::mail::{Email, Message, TransportOption};
use otwdesign_admin::mail::{Awaited, Private};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::Repeats;

/// Reads the option from a mail, and puts it on the one that is written anew.
type Carries = fn(&Email, Message, &mut Known) -> laravel::Result<Message>;

/// The options that were found on a mail, by their names.
type Known = BTreeMap<&'static str, Value>;

/// The options that are carried over to a mail written anew.
pub(crate) struct Options(Vec<Carries>);

impl Default for Options {
    fn default() -> Self {
        Self(vec![
            carry::<Private>,
            carry::<Awaited>,
            carry::<Template>,
            carry::<Topic>,
        ])
    }
}

impl Options {
    pub(crate) fn add<T: TransportOption>(&mut self) {
        self.0.push(carry::<T>);
    }

    /// `message`, which is `email` written anew, with the options of `email`; or `None` when it has one that
    /// isn't known.
    pub(crate) async fn put_on(&self, mut message: Message, email: &Email) -> laravel::Result<Option<Message>> {
        let mut known = known(email)?;
        for carries in &self.0 {
            message = carries(email, message, &mut known)?;
        }
        let texts = [email.html(), email.text()].into_iter().flatten();
        let is_whole = if texts.map(str::len).sum::<usize>() > LARGE {
            let email = email.clone();
            tokio::task::spawn_blocking(move || has_no_others(&email, &known))
                .await
                .map_err(|error| laravel::Error::new(500, error))?
        } else {
            has_no_others(email, &known)
        };

        Ok(is_whole.then_some(message))
    }
}

/// A mail with more text than this is looked through on a thread of its own: a megabyte takes up to ten
/// milliseconds, and as long nothing else would go on beside it.
const LARGE: usize = 256 * 1024;

/// Whether the mail carries options of other packages than this.
pub(crate) fn is_instructed(email: &Email) -> bool {
    !known(email).is_ok_and(|known| has_no_others(email, &known))
}

/// This package's own mark on a mail that is sent again. It says nothing to a mailer.
fn known(email: &Email) -> laravel::Result<Known> {
    let repeats = email.option::<Repeats>()?.map(serde_json::to_value).transpose()?;

    Ok(repeats.map(|value| (Repeats::NAME, value)).into_iter().collect())
}

/// The option as it stands in the mail, and not as its type reads it: one that waited in the queue may be from
/// another version of its package, and what goes by that name may be another package's type.
fn carry<T: TransportOption>(email: &Email, message: Message, known: &mut Known) -> laravel::Result<Message> {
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

    let Some(option) = email.option::<AsItIs<T>>()? else {
        return Ok(message);
    };
    known.insert(T::NAME, option.value.clone());

    Ok(message.with(option))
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
