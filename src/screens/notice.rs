//! The word to whoever changed where this site's mail goes, by the way it went before.
//!
//! Whoever takes over a manager's session and turns the site's mail to themselves receives every
//! password link from then on. The one mail about it goes to the manager the old way, which the new
//! settings can't stop.

use laravel::db;
use laravel::mail::{self, Message};
use otwdesign_admin::Person;

use crate::engine;
use crate::service::in_a_line;
use crate::store::{State, now};
use crate::when;

/// Sends it once the change it is called in is kept. Nobody waits for it, and nothing is held while
/// it goes. `before` is how mail stood before the change.
pub(super) async fn after(by: &Person, before: State, what: String) -> laravel::Result<()> {
    let (id, address) = (by.id().to_owned(), by.email().to_owned());
    if address.is_empty() {
        return Ok(());
    }
    db::after_commit(async move || {
        laravel::task::background(async move {
            let sent = engine::as_before(before, async {
                mail::mailer(crate::names::MAILER)
                    .to(address.as_str())
                    .send(message(&what))
                    .await
            });
            if let Err(error) = sent.await {
                tracing::warn!(
                    actor = id,
                    "Email: whoever changed how this site's mail goes couldn't be told by email: {error}"
                );
            }

            Ok(())
        })
    })
    .await
}

fn message(what: &str) -> Message {
    let app = &laravel::config().app;
    let site = in_a_line(&app.name);

    Message::new()
        .subject(format!("The email settings of {site} were changed"))
        .text(format!(
            "On {}, somebody signed in as you changed how {site} ({}) sends its email: {what}.\n\n\
             If that was you, there is nothing to do.\n\n\
             If it wasn't, choose a new password now and tell whoever runs the site: links to choose a new password \
             and sign-in codes may be going to somebody else.\n\n\
             This email went the way the site's email went before the change.\n",
            when::shown(now()),
            app.url,
        ))
}
