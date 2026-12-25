//! The word to everybody who manages users about a change to where this site's mail goes, by the way it
//! went before.
//!
//! Whoever takes over a manager's session and turns the site's mail to themselves receives every
//! password link from then on. The mail about it goes to each manager, by the address they had when
//! the change was made, and the old way, which the new settings can't stop. The one whose session it
//! was is the last who would tell the others.

use futures_util::future::join_all;
use laravel::db;
use laravel::mail::{self, Message};
use otwdesign_admin::mail::managers;
use otwdesign_admin::{AdminUser, Person};

use crate::engine;
use crate::service::in_a_line;
use crate::store::{State, now};
use crate::when;

/// How many of them are written to at once, so that a site's other mail finds room beside them.
const AT_ONCE: usize = 2;

/// Sends it once the change it is called in is kept. Nobody waits for it, and nothing is held while
/// it goes. `before` is how mail stood before the change.
pub(super) async fn after<U: AdminUser>(by: &Person, mut before: State, what: String) -> laravel::Result<()> {
    // "Do not send any email" holds back everything but this: it would be the first thing to switch on.
    before.choices.stopped = false;
    let mut people = managers::<U>().await?;
    if !people.iter().any(|one| one.id() == by.id()) {
        people.push(by.clone());
    }
    let by = by.clone();
    db::after_commit(async move || {
        laravel::task::background(async move {
            for few in people.chunks(AT_ONCE) {
                join_all(few.iter().map(|person| tell(person, &by, &before, &what))).await;
            }

            Ok(())
        })
    })
    .await
}

async fn tell(person: &Person, by: &Person, before: &State, what: &str) {
    let address = person.email();
    if address.is_empty() {
        return;
    }
    let sent = engine::as_before(before.clone(), async {
        mail::mailer(crate::names::MAILER)
            .to(address)
            .send(message(person, by, what))
            .await
    });
    if let Err(error) = sent.await {
        tracing::warn!(
            manager = person.id(),
            actor = by.id(),
            "Email: somebody who manages users couldn't be told by email that how this site's mail goes was changed: \
             {error}"
        );
    }
}

fn message(person: &Person, by: &Person, what: &str) -> Message {
    let app = &laravel::config().app;
    let site = in_a_line(&app.name);
    let is_theirs = person.id() == by.id();
    let who = if is_theirs {
        "somebody signed in as you".to_owned()
    } else {
        format!("{} ({})", in_a_line(by.name()), in_a_line(by.email()))
    };
    let otherwise = if is_theirs {
        "If that was you, there is nothing to do.\n\nIf it wasn't, choose a new password now and tell whoever runs the site"
    } else {
        "You get this because you manage the users of the site. If you know of the change, there is nothing to do.\n\n\
         If you don't, ask them, and not by email. If it wasn't them, look at Email, Settings, give their account a new \
         password and tell whoever runs the site"
    };

    Message::new()
        .subject(format!("The email settings of {site} were changed"))
        .text(format!(
            "On {}, {who} changed how {site} ({}) sends its email: {what}.\n\n\
             {otherwise}: links to choose a new password and sign-in codes may be going to somebody else.\n\n\
             This email went the way the site's email went before the change.\n",
            when::shown(now()),
            app.url,
        ))
}
