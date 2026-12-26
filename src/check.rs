//! Whether mail reaches people, for whoever asks the admin: a package that sends sign-in codes,
//! say.
//!
//! A "no" opens a door: somebody whose role needs a second step, and who can get no code, is let in
//! without one. So it is said only of a site that was never set up to send mail. A site whose mail
//! stands still at the moment, because somebody switched it off or a key can't be read, gives no
//! answer, and everybody is asked as before. Where somebody had it so, the reason it gives is
//! [`SwitchedOff`], and a page that promises a mail says that none can be sent.

use otwdesign_admin::mail::{MailCheck, SwitchedOff, check_of};

use crate::config;
use crate::service::Mailer;
use crate::store;

tokio::task_local! {
    /// There while the application's own mailer is asked.
    static ASKED: ();
}

/// What the connections say of themselves.
pub(crate) struct Reaches;

impl MailCheck for Reaches {
    /// Yes when the main connection or its backup has all it needs. While no connection is chosen it is
    /// what the application's own mailer says, but for a no where one was ever chosen. Everything else is a
    /// failure, which is neither yes nor no.
    async fn reaches_people(&self) -> laravel::Result<bool> {
        let Some(state) = store::settled(None).await? else {
            return own().await;
        };
        if state.choices.stopped {
            return Err(laravel::Error::from(SwitchedOff)
                .context("\"Do not send any email\" is on in the mail settings, so no email goes out at the moment"));
        }
        if state.choices.main.is_none() {
            let reaches = own().await?;
            // A site that had a connection and has none now isn't one that was never set up. People got their
            // codes by it, and nobody may come in without one because somebody took it away.
            if !reaches && state.was_set_up() {
                let why = "no connection is chosen in the mail settings any more, and the application's own mailer \
                           reaches nobody, so no email goes out at the moment";
                // The own mailer takes what it is given, into the log, say, where a link would be for whoever reads
                // it. Without one the mail is refused, and a failover in front goes on to its next member.
                return Err(if is_handed_on() {
                    laravel::Error::from(SwitchedOff).context(why)
                } else {
                    laravel::Error::msg(why)
                });
            }
            return Ok(reaches);
        }
        let mailer = laravel::resolve::<Mailer>().await?;
        let is_ready = [state.choices.main, state.choices.backup]
            .into_iter()
            .filter_map(|id| state.connection(id))
            .any(|connection| connection.ready(&mailer).is_ok());

        if is_ready {
            Ok(true)
        } else {
            Err(laravel::Error::msg(
                "the connection the mail settings name can't be used as it is, so no email goes out at the moment",
            ))
        }
    }
}

async fn own() -> laravel::Result<bool> {
    // While none is chosen the connections reach nobody by themselves: they are asked here by a failover
    // that has them among its members, and it asks the others itself.
    match config::own() {
        Some(own) if is_handed_on() => ASKED.scope((), check_of(&own.name)).await,
        _ => Ok(false),
    }
}

/// Whether a mail goes on to the application's own mailer while no connection is chosen. It doesn't where there is
/// none, or where that one asks the connections.
fn is_handed_on() -> bool {
    config::own().is_some() && ASKED.try_with(|()| ()).is_err()
}
