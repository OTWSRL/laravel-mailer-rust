//! A mail of its own for those whom a mail didn't come to while others have it.
//!
//! The queue tries a mail again only as a whole, and then everybody who has it would get it once more. So those who are
//! still without it get a mail that says the same and is for them alone. The queue tries it as any other, and gives it
//! up as any other when no connection works. When it is only their address that nobody takes, it is over with its entry
//! in the log: a stranger may have typed that, and a queue keeps what failed for good, with its files.

use std::time::Duration;

use laravel::mail::{Email, TransportOption};
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::MAILER;
use crate::own;
use crate::service::Mailer;
use crate::store::now;
use crate::whom::Open;

/// How long the queue leaves the mail before its first try, in seconds: whatever was wrong was wrong just now.
const LATER: i64 = 15;

/// How long the queue may take to accept it.
pub(crate) const ACCEPTING: Duration = Duration::from_secs(2);

/// From when on a try is the last, in seconds: the queue's third comes 85 seconds after the mail was made at the
/// earliest. Clocks of two machines may differ by the rest.
const LAST: i64 = 60;

/// Marks such a mail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RestOf {
    /// The id of the one it is the rest of: it is as old as that one, and when somebody it goes to was deleted since,
    /// the log keeps nothing of it.
    mail: String,
    /// When it was made.
    at: Timestamp,
}

impl TransportOption for RestOf {
    const NAME: &'static str = "mailer.rest-of";
}

impl RestOf {
    fn on(email: &Email) -> Option<Self> {
        email.option::<Self>().ok().flatten()
    }

    /// The id that says how old `email` is.
    pub(crate) fn first(email: &Email) -> String {
        Self::on(email).map_or_else(|| email.id().to_owned(), |of| of.mail)
    }

    /// Whether `email` is such a mail and this was its last try, or one of a mail that nobody takes: `is_refused`.
    pub(crate) fn is_over(email: &Email, is_refused: bool) -> bool {
        Self::on(email).is_some_and(|of| is_refused || now().as_second() - of.at.as_second() >= LAST)
    }
}

/// Whether those who are still without a mail get one of their own.
#[derive(Debug)]
pub(crate) enum Later {
    /// It waits in the queue of this name, for so many of them. A mail doesn't say which queue it came from itself.
    Waits(usize, String),
    /// The queue said nothing in time. A database that was held up may still take what it was told.
    MayCome,
    No,
}

/// Has `email` go on to those in `open`. To none where the application has no queue that would try it later: then the
/// email log names them, and that is all.
pub(crate) async fn goes_on(mailer: &Mailer, email: &Email, open: Open) -> Later {
    let many = open.how_many();
    let Some(queue) = queue().filter(|_| many > 0) else {
        return Later::No;
    };
    let message = match own::once_more(mailer, email).await {
        Ok(Some(message)) => message.with(RestOf {
            mail: RestOf::first(email),
            at: now(),
        }),
        Ok(None) => {
            tracing::warn!(
                mail = email.id(),
                "Email: a mail can't go on to those who are without it, since it carries what a package told its mailer \
                 about it (a transport option). Name the option with `app.mailer().carries::<TheOption>()`"
            );
            return Later::No;
        }
        Err(error) => {
            tracing::error!(
                mail = email.id(),
                error = format!("{error:#}"),
                "Email: a mail couldn't be made anew"
            );
            return Later::No;
        }
    };
    let queued = laravel::mail::mailer(MAILER)
        .to(open.to)
        .cc(open.cc)
        .bcc(open.bcc)
        .queue(message)
        .delay(LATER.seconds());
    let (later, problem) = match tokio::time::timeout(ACCEPTING, queued.into_future()).await {
        Ok(Ok(())) => return Later::Waits(many, queue),
        Ok(Err(error)) => (Later::No, format!("{error:#}")),
        Err(_) => (Later::MayCome, "the queue didn't answer in time".to_owned()),
    };
    tracing::error!(
        mail = email.id(),
        error = problem,
        "Email: the queue didn't take a mail for those who are without it"
    );

    later
}

/// The queue in which mails wait for a worker, if they do. Otherwise whoever sends the mail would wait for its second
/// try.
fn queue() -> Option<String> {
    let config = laravel::config();
    let name = config.mail.queue_connection.as_ref().unwrap_or(&config.queue.default);
    let connection = config.queue.connections.get(name)?;
    let queue = config.mail.queue.as_deref().unwrap_or_else(|| connection.queue());

    (!matches!(connection.driver(), "sync" | "discard")).then(|| queue.to_owned())
}
