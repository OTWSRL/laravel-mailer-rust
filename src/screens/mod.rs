//! The screens under Email: the connections, the log and the settings.
//!
//! Who receives this site's password links is decided on two of them. So a change there is for
//! people who manage users, takes their password each time, and is made behind the admin's lock
//! with the person asked once more.

mod connections;
mod log;
mod settings;

use laravel::prelude::*;
use otwdesign_admin::mail::{Reach, mailer_reaches_people};
use otwdesign_admin::{Access, Admin, AdminUser, Card, Notice, Person};

use crate::config;
use crate::names::{MAILER, MANAGE_MAIL};
use crate::service::{Mailer, cleaned};
use crate::store::State;

/// Where the menu's item leads, and what stands under it.
const TOP: &str = "email-connections";
const LOG: &str = "email-log";
const SETTINGS: &str = "email";

/// Behind Users and Roles, in front of an application's own settings.
const ORDER: i32 = 75;

pub(crate) fn add_to<U: AdminUser>(admin: &mut Admin) {
    admin
        .menu("Email", TOP)
        .icon("email")
        .order(ORDER)
        .capability(MANAGE_MAIL)
        .managers_only(true);
    admin
        .resource(connections::Connections::<U>::new())
        .under(TOP)
        .order(ORDER)
        .managers_only(true);
    admin.resource(log::Log::<U>::new()).under(TOP).order(ORDER + 1);
    let settings = admin
        .settings(settings::Settings::<U>::new())
        .under(TOP)
        .order(ORDER + 2);
    "Settings".clone_into(&mut settings.label);
}

/// Who is asking. The admin lets nobody else this far.
fn access(request: &Request) -> laravel::Result<Access> {
    let Some(access) = Access::of(request) else {
        laravel::abort!(403);
    };

    Ok(access)
}

/// Who is asking, looked at once more right before something is changed or sent: the request may have
/// been long on its way. It is somebody who may do that still.
async fn now<U: AdminUser>(request: &Request) -> laravel::Result<Access> {
    let now = access(request)?.now::<U>().await?;
    if !now.can(MANAGE_MAIL).await? {
        laravel::abort!(403);
    }

    Ok(now)
}

/// Who is asking, when it is somebody who manages users: they alone are shown where mail goes. The admin
/// asks that of every way to a connection but its list, which it leaves to the package.
async fn managing(request: &Request) -> laravel::Result<Access> {
    let access = access(request)?;
    if !access.manages().await? {
        laravel::abort!(403);
    }

    Ok(access)
}

/// A setting as the application's log names it: in one line, and no longer than a person reads.
fn quoted(value: &str) -> String {
    match cleaned(value).as_str() {
        "" => "nothing".to_owned(),
        value => format!("\u{201c}{value}\u{201d}"),
    }
}

async fn person<U: AdminUser>(request: &Request) -> laravel::Result<Person> {
    let Some(user) = request.user::<U>().await? else {
        laravel::abort!(403);
    };

    Person::of(&user).await
}

/// The key of whoever is asking, as the limits per person count by it.
fn number(access: &Access) -> laravel::Result<i64> {
    let Ok(number) = access.user_id().parse() else {
        laravel::abort!(403);
    };

    Ok(number)
}

/// How this site's mail goes now, for the screens that decide it.
async fn standing(state: &State) -> laravel::Result<Standing> {
    let default = &laravel::config().mail.default;
    if default != MAILER {
        return Ok(Standing::warning(format!(
            "The connections aren't used: this site's own configuration sends its email with the mailer \u{201c}{default}\u{201d}. \
             Whoever runs the site can change that."
        )));
    }
    if state.is_lost {
        return Ok(Standing::warning(
            "The email settings are gone from the database, so no email leaves this site. Look through them under Email, \
             Settings and save them: that writes them anew.",
        ));
    }
    let choices = &state.choices;
    if choices.stopped {
        return Ok(Standing::warning(
            "\u{201c}Do not send any email\u{201d} is on: no email leaves this site.",
        ));
    }
    let Some(main) = choices.main else {
        let own = config::own();
        let reaches = match &own {
            Some(own) => mailer_reaches_people(&own.name).await,
            None => Reach::Nobody,
        };

        return Ok(match (own.map(|own| own.called), reaches) {
            (Some(own), Reach::Nobody) => Standing::warning(format!(
                "No connection is chosen yet, and this site's own mailer \u{201c}{own}\u{201d} reaches nobody. Add a connection, send a \
                 test email through it, then choose it under Email, Settings."
            )),
            (Some(own), _) => Standing::fine(format!(
                "No connection is chosen yet, so email goes the way it went before, through this site's own mailer \
                 \u{201c}{own}\u{201d}."
            )),
            (None, _) => Standing::warning(
                "No connection is chosen yet, so no email leaves this site. Add a connection, send a test email \
                 through it, then choose it under Email, Settings.",
            ),
        });
    };
    let named = |id: i64| match state.connection(Some(id)) {
        Some(connection) => format!("\u{201c}{}\u{201d}", connection.name),
        None => "a connection that isn't there any more".to_owned(),
    };
    let mut words = format!("Email goes through {}.", named(main));
    if let Some(backup) = choices.backup {
        words.push_str(&format!(" What that doesn't take goes through {}.", named(backup)));
    }

    let mailer = laravel::resolve::<Mailer>().await?;
    let is_ready = [Some(main), choices.backup]
        .into_iter()
        .filter_map(|id| state.connection(id))
        .any(|connection| connection.ready(&mailer).is_ok());

    Ok(if is_ready {
        Standing::fine(words)
    } else {
        Standing::warning(format!(
            "{words} That can't send anything as it is set up now, so no email leaves this site."
        ))
    })
}

/// How mail stands, in a sentence, and whether somebody should do something about it.
struct Standing {
    words: String,
    is_fine: bool,
}

impl Standing {
    fn fine(words: impl Into<String>) -> Self {
        Self {
            words: words.into(),
            is_fine: true,
        }
    }

    fn warning(words: impl Into<String>) -> Self {
        Self {
            words: words.into(),
            is_fine: false,
        }
    }

    fn card(self) -> Card {
        let card = Card::new();
        if self.is_fine {
            card.text(self.words)
        } else {
            card.notice(Notice::error(self.words))
        }
    }
}
