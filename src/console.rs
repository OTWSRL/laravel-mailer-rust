//! The commands: how mail stands, the application's own mailer back when nobody can sign in to
//! put it back, and what ends in the log.

use std::marker::PhantomData;
use std::time::Duration;

use laravel::console::{Command, Console, clap};
use laravel::db::values;
use laravel::validation::{Rule, Rules};
use otwdesign_admin::mail::{Reach, mailer_reaches_people};
use otwdesign_admin::{AdminUser, tried_within};
use serde_json::Map;

use crate::config::{self, Behind};
use crate::log::as_typed;
use crate::names::MAILER;
use crate::notice;
use crate::service::Mailer;
use crate::store::{self, now};
use crate::sweep::{self, HOLDS};

/// Say how the application's mail goes now.
///
/// It names the connections that are chosen and says whether each has all it needs. It sends
/// nothing, changes nothing, and shows no password and no key.
#[derive(clap::Parser)]
#[command(name = "mailer:status")]
pub(crate) struct Status;

impl Command for Status {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let default = laravel::config().mail.default.clone();
        if default != MAILER {
            console.warn(format!(
                "The application sends with its own mailer `{default}`, and not through the connections of the admin."
            ));
        }
        let state = store::shown().await?;
        if state.is_lost {
            console.error(format!("Email: {}.", store::LOST));
            return Ok(1);
        }
        let choices = &state.choices;
        if choices.stopped {
            console.warn("`Do not send any email` is on in the mail settings: nothing leaves this site.");
        }
        let mailer = laravel::resolve::<Mailer>().await?;
        for (role, id) in [("Main connection", choices.main), ("Backup connection", choices.backup)] {
            let Some(id) = id else {
                console.line(format!("{role}: none is chosen"));
                continue;
            };
            console.line(match state.connection(Some(id)) {
                None => format!("{role}: it was deleted (its number was {id})"),
                Some(connection) => match connection.ready(&mailer) {
                    Ok((service, _)) => format!("{role}: {} ({}), ready", connection.name, service.label),
                    Err(why) => format!("{role}: {}. {}", connection.name, why.said()),
                },
            });
        }
        if choices.main.is_none() {
            console.line(format!(
                "The application's own mailer sends: {}",
                config::without_connections().map_or_else(|| "it has none".to_owned(), |own| own.called)
            ));
        }
        if choices.stopped && default == MAILER {
            console
                .line("Mail reaches nobody while that is on. Whoever needs a code to sign in is still asked for one.");
            return Ok(0);
        }
        console.line(match mailer_reaches_people(&default).await {
            Reach::People => "Mail reaches people, as far as the settings tell.",
            Reach::Nobody => "Mail reaches nobody.",
            Reach::CantTell => "Whether mail reaches people can't be told now. The application's log says why.",
        });

        Ok(0)
    }
}

/// Send with the application's own mailer again.
///
/// For when no email goes out and nobody can sign in to mend it: no connection is chosen any
/// more, and `Do not send any email` is off. The connections stay as they are, to be chosen
/// again under Email, Settings. Everybody who manages users is told by email.
#[derive(clap::Parser)]
#[command(name = "mailer:own")]
pub(crate) struct Own<U: AdminUser> {
    #[arg(skip)]
    user: PhantomData<fn() -> U>,
}

/// How long the command waits for the managers to be told, in seconds. What is left then is brought by the
/// site itself, with its next mail.
const TELLS: u64 = 20;

impl<U: AdminUser> Command for Own<U> {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let is_there = store::settings_row().exists().await?;
        let set_up = tried_within(HOLDS, async |_| put_back::<U>(is_there).await)
            .await?
            .said(|_, kept| {
                tracing::info!(
                    kept,
                    "Email: the application's own mailer was put back from the console"
                )
            })?;
        match tokio::time::timeout(Duration::from_secs(TELLS), notice::tell_all()).await {
            Ok(Ok(_)) | Err(_) => {}
            Ok(Err(error)) => tracing::error!(
                error = format!("{error:#}"),
                "Email: whether somebody who manages users is to be told of a change can't be read"
            ),
        }
        let Some(own) = config::without_connections() else {
            console.warn(
                "No connection is chosen any more, and the application names no mailer of its own: MAIL_MAILER is \
                 `connections`. Set MAIL_MAILER to a mailer that sends and start the application again.",
            );
            return Ok(1);
        };
        let Behind { called: own, name } = own;
        console.success(format!("Mail goes through the application's own mailer `{own}` again."));
        match mailer_reaches_people(&name).await {
            Reach::People => {}
            Reach::Nobody => console.warn(format!(
                "`{own}` sends to nobody: it writes emails into the log or isn't set up. Set MAIL_MAILER to a mailer \
                 that sends and start the application again, or sign in without email and choose a connection."
            )),
            Reach::CantTell => console.warn(format!(
                "Whether `{own}` reaches people can't be told now. The application's log says why."
            )),
        }
        if set_up && !mailer_reaches_people(MAILER).await.is_people() {
            console.line(
                "Whoever needs a code to sign in is still asked for one. With two-step sign-in, OTP_DISABLED=true in the \
                 environment and a restart let everybody in on their password until it is taken out again.",
            );
        }

        Ok(0)
    }
}

/// Takes the connections and the stop out of the settings, and writes down that the managers have to hear of
/// it. Says whether the site ever had a connection. Whether the settings have a row is asked before.
async fn put_back<U: AdminUser>(is_there: bool) -> laravel::Result<bool> {
    // Whoever saves them at this moment is waited for, and what they saved counts.
    let before = store::held(is_there).await?;
    let set_up = before.was_set_up();
    store::settings_row()
        .update(values! {
            main_id: None::<i64>,
            backup_id: None::<i64>,
            stopped: false,
            // It stays a site that sent mail: nobody comes in without a code because none goes out.
            set_up: set_up,
            changed_at: now(),
        })
        .await?;
    let choices = &before.choices;
    if before.is_lost || choices.main.is_some() || choices.backup.is_some() || choices.stopped {
        notice::owe::<U>(None, before, vec!["the site's own mailer sends its email again"]).await?;
    }

    Ok(set_up)
}

/// Delete the old entries of the email log.
///
/// Those older than the days the mail settings name, those deleted in the admin that are still in
/// the database, and those of deleted users. The application's scheduler runs it every night.
#[derive(clap::Parser)]
#[command(name = "mailer:clean")]
pub(crate) struct Clean;

impl Command for Clean {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let gone = sweep::sweep().await?;
        console.success(deleted(gone));

        Ok(0)
    }
}

/// Delete every entry of the email log that names an address, and what else is kept of it.
///
/// For somebody who asks for what is kept about them. A deleted user's entries go by themselves. The address
/// of somebody who managed users is kept for a month after that, to tell them when somebody changes where the
/// site's mail goes: this lets it go at once.
#[derive(clap::Parser)]
#[command(name = "mailer:forget")]
pub(crate) struct Forget {
    /// The email address, whole.
    address: String,
}

impl Command for Forget {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let address = self.address.trim();
        if !address.contains('@') {
            console.error("Name a whole email address, such as ada@example.com. Nothing was deleted.");
            return Ok(1);
        }
        let written = as_typed(address);
        notice::forget(&written).await?;
        let gone = sweep::forget_one(&written).await?;
        if gone == 0 && !is_address(address).await {
            console.error(format!(
                "`{address}` is no email address, so nothing was deleted. Name one by itself, such as ada@example.com, \
                 or as the email log writes it."
            ));
            return Ok(1);
        }
        console.success(deleted(gone));
        console.line(
            "An email that is on its way to that address now goes from the log with the first clean-up in ten minutes.",
        );

        Ok(0)
    }
}

/// Whether the framework would send to it.
async fn is_address(text: &str) -> bool {
    let rules = Rules::new().field("address", [Rule::required(), Rule::email()]);
    let input = Map::from_iter([("address".to_owned(), text.into())]);

    rules.validate(&input).await.is_ok()
}

fn deleted(entries: u64) -> String {
    match entries {
        0 => "There was nothing to delete in the email log.".to_owned(),
        1 => "Deleted 1 entry of the email log.".to_owned(),
        _ => format!("Deleted {entries} entries of the email log."),
    }
}
