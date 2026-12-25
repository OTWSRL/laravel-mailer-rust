//! Whether mail reaches people, for whoever asks the admin: a package that sends sign-in codes,
//! say.

use otwdesign_admin::mail::{MailCheck, check_of};

use crate::config;
use crate::service::Mailer;
use crate::store;

/// What the connections say of themselves.
pub(crate) struct Reaches;

impl MailCheck for Reaches {
    /// Yes when the main connection or its backup has all it needs, no when nothing is sent on
    /// purpose or nothing is there to send with, and what the application's own mailer says while
    /// no connection is chosen. What can't be read is a failure, which is neither.
    async fn reaches_people(&self) -> laravel::Result<bool> {
        let state = match store::state(None).await {
            Ok(state) => state,
            Err(_) if matches!(store::is_installed().await, Ok(false)) => return own().await,
            Err(error) => return Err(error),
        };
        if state.choices.stopped {
            return Ok(false);
        }
        if state.choices.main.is_none() {
            return own().await;
        }
        let mailer = laravel::resolve::<Mailer>().await?;

        Ok([state.choices.main, state.choices.backup]
            .into_iter()
            .filter_map(|id| state.connection(id))
            .any(|connection| connection.ready(&mailer).is_ok()))
    }
}

async fn own() -> laravel::Result<bool> {
    match config::own() {
        Some(mailer) => check_of(&mailer).await,
        None => Ok(false),
    }
}
