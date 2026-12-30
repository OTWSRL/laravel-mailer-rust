//! Email → Settings: which connections send, who mails are from, and what the log keeps.

use std::marker::PhantomData;

use laravel::db::{self, col, values};
use laravel::prelude::*;
use otwdesign_admin::{AdminUser, Asks, Field, Group, Invalid, Person, SettingsScreen, Values, When};

use super::{SETTINGS, quoted, standing};
use crate::log;
use crate::names::MANAGE_MAIL;
use crate::notice;
use crate::service::{Mailer, in_a_line};
use crate::store::{self, Choices, MOST_DAYS, State, now};
use crate::sweep;

const MAIN: &str = "main";
const BACKUP: &str = "backup";
const STOPPED: &str = "stopped";
const FROM_ADDRESS: &str = "from_address";
const FROM_NAME: &str = "from_name";
const FROM_ALWAYS: &str = "from_always";
const KEEPS_LOG: &str = "keeps_log";
const KEEPS_CONTENT: &str = "keeps_content";
const DAYS: &str = "days";

pub(super) struct Settings<U> {
    user: PhantomData<fn() -> U>,
}

impl<U> Settings<U> {
    pub(super) const fn new() -> Self {
        Self { user: PhantomData }
    }
}

impl<U: AdminUser> SettingsScreen for Settings<U> {
    fn slug(&self) -> &str {
        SETTINGS
    }

    fn label(&self) -> &str {
        "Email Settings"
    }

    fn capability(&self) -> &str {
        MANAGE_MAIL
    }

    /// Whoever chooses the connection receives every link to a new password.
    fn managers_only(&self) -> bool {
        true
    }

    fn asks(&self) -> Asks {
        Asks::EachTime
    }

    async fn groups(&self, _: &Request) -> laravel::Result<Vec<Group>> {
        let mailer = laravel::resolve::<Mailer>().await?;
        let connections: Vec<(String, String)> = store::connections(None)
            .await?
            .iter()
            .map(|connection| {
                let label = match connection.ready(&mailer) {
                    Ok((service, _)) => format!("{} ({})", connection.name, service.label),
                    Err(_) => format!("{} (can't be used as it is)", connection.name),
                };
                (connection.id.to_string(), label)
            })
            .collect();
        let state = store::shown().await?;
        let stands = standing(&state).await?;

        Ok(vec![
            Group::new("How email is sent")
                .text(format!(
                    "{} Sign-in codes and links to a new password go the same way as all other email. While email doesn't \
                     go out, somebody who gets their sign-in code by email can't get in without another way or a backup \
                     code. So send a test email from a connection's own page before you choose it here.",
                    stands.words
                ))
                .field(
                    Field::select(MAIN, "Main connection", connections.clone())
                        .help("With none chosen, email goes the way it went before: through the site's own mailer."),
                )
                .field(
                    Field::select(BACKUP, "Backup connection", connections)
                        .help("It sends what the main connection doesn't take."),
                )
                .field(Field::checkbox(STOPPED, "Do not send any email").help(
                    "Nothing this site sends by itself leaves it but test emails and the word to its managers that this page \
                     was changed: no sign-in codes and no links to a new password. Only what the site's own code gives to \
                     another mailer by its name goes all the same. Whoever gets their sign-in code by email then can't get \
                     in, unless they have another way or a backup code, and that can be you. If nobody can get in any more, \
                     whoever runs the site switches this off on the server with the command mailer:own.",
                )),
            Group::new("Sender")
                .text(
                    "Whom emails are from. It takes the place of the site's own sender, and most email services send only \
                     from an address or a domain you proved to them that you own.",
                )
                .field(Field::email(FROM_ADDRESS, "From address").max(254).help("Empty keeps the site's own."))
                .field(Field::text(FROM_NAME, "From name").max(200).help("Empty keeps the site's own."))
                .field(
                    Field::checkbox(FROM_ALWAYS, "For every email")
                        .help("Also for one that names a sender of its own."),
                ),
            Group::new("Email log")
                .field(
                    Field::checkbox(KEEPS_LOG, "Keep a log of emails")
                        .initial("1")
                        .help("Who was sent what, and whether it went."),
                )
                .field_when(
                    Field::checkbox(KEEPS_CONTENT, "Keep what emails say too").help(
                        "Then people who manage users can read the words of the emails in the log, and send one again. A \
                         private email is never kept, nor one with a link that looks like it lets its reader in. A code, or \
                         a link in two pieces, can still be among the words of one that nobody marked as private. Files \
                         aren't kept. Switching this off deletes what was kept.",
                    ),
                    When::is(KEEPS_LOG, "1"),
                )
                .field(
                    Field::text(DAYS, "Days an entry is kept")
                        .required()
                        .max(3)
                        .initial(store::DAYS.to_string())
                        .help(format!("From 1 to {MOST_DAYS}. Older entries are deleted.")),
                ),
        ])
    }

    async fn load(&self) -> laravel::Result<Values> {
        Ok(values_of(&store::shown().await?.choices))
    }

    async fn save(&self, values: Values, by: &Person) -> laravel::Result<Result<(), Invalid>> {
        let before = store::shown().await?;
        let new = match read(&values, &before.choices) {
            Ok(new) => new,
            Err(invalid) => return Ok(Err(invalid)),
        };
        for (field, id, held) in [
            (MAIN, new.main, before.choices.main),
            (BACKUP, new.backup, before.choices.backup),
        ] {
            // One that is chosen already may stay: something else is being saved here.
            if let Some(id) = id
                && Some(id) != held
                && let Err(why) = usable(id).await?
            {
                return Ok(Err(Invalid::field(field, why)));
            }
        }

        if before.is_lost {
            store::put_back().await?;
        }
        // What was kept until it was switched off stays deleted, whether or not the clean-up came to it.
        let kept_after = match new.keeps_content && !before.choices.keeps_content {
            true => log::newest().await?.unwrap_or(0),
            false => new.kept_after,
        };
        let held = &before.choices;
        // The saves of the screens come one after another, and the command `mailer:own` in between: what it has changed
        // since the settings were read stays.
        let as_read = store::settings_row()
            .filter(col("main_id").eq(held.main) & col("backup_id").eq(held.backup) & col("stopped").eq(held.stopped));
        let written = as_read
            .clone()
            .update(values! {
                main_id: new.main,
                backup_id: new.backup,
                from_address: none_if_empty(&new.from_address),
                from_name: none_if_empty(&new.from_name),
                from_always: new.from_always,
                stopped: new.stopped,
                keeps_log: new.keeps_log,
                keeps_content: new.keeps_content,
                kept_after: kept_after,
                days: new.days,
                set_up: before.was_set_up() || new.main.is_some(),
                changed_at: now(),
            })
            .await?;
        // MySQL and MariaDB count no row that has these values already: the same settings, saved twice within a second. It is
        // asked for with a lock, since without one they show it as it was when the transaction began.
        let is_saved = written > 0 || as_read.lock_for_update().value::<i64>("id").await?.is_some();
        if !is_saved && !before.is_lost {
            return Ok(Err(Invalid::stale()));
        }
        if !is_saved {
            return Ok(Err(Invalid::form(
                "Nothing was saved: the mail settings have no row in the database, and none could be written.",
            )));
        }
        said(&before, &new, by).await?;
        if before.is_lost || goes_elsewhere(&before.choices, &new) {
            let anew = before.is_lost.then_some(ANEW).into_iter();
            let about = anew
                .chain(changes(&before.choices, &new).iter().map(|one| one.about))
                .collect();
            notice::after::<U>(by, before, about).await?;
        }

        Ok(Ok(()))
    }
}

/// What is said of settings that had no row and were saved.
const ANEW: &str = "all of them: they were gone from the database, and are written anew";

/// Writes who changed what, and lets go what isn't to be kept any more, once the change is kept.
async fn said(before: &State, new: &Choices, by: &Person) -> laravel::Result<()> {
    let (is_lost, before) = (before.is_lost, &before.choices);
    let changes = changes(before, new);
    if changes.is_empty() && !is_lost {
        return Ok(());
    }
    let mut changed = recorded(&changes);
    if is_lost {
        changed = format!("{ANEW}. Different from a new site's: {changed}");
    }
    let actor = by.id().to_owned();
    let lets_go = new.days < before.days || (before.keeps_content && !new.keeps_content);

    db::after_commit(async move || {
        tracing::info!(actor, changed, "Email: the email settings were changed");
        if lets_go {
            sweep::in_the_background();
        }

        Ok(())
    })
    .await
}

/// Why the connection `id` can't be chosen.
async fn usable(id: i64) -> laravel::Result<Result<(), String>> {
    let Some(connection) = store::connection(id).await? else {
        return Ok(Err("That connection isn't there any more. Choose another.".to_owned()));
    };
    let mailer = laravel::resolve::<Mailer>().await?;

    Ok(connection.ready(&mailer).map(drop).map_err(|why| why.said().to_owned()))
}

/// The settings as the form brought them. What it didn't bring, because it didn't show, stays.
fn read(values: &Values, held: &Choices) -> Result<Choices, Invalid> {
    let text = |key: &str| values.get(key).map(|value| value.trim());
    let ticked = |key: &str, held: bool| text(key).map_or(held, |value| value == "1");
    let named = |key: &str, held: Option<i64>| match text(key) {
        None => Ok(held),
        Some("") => Ok(None),
        Some(id) => id
            .parse()
            .map(Some)
            .map_err(|_| Invalid::field(key, "Choose one of the connections.")),
    };

    let (main, backup) = (named(MAIN, held.main)?, named(BACKUP, held.backup)?);
    if backup.is_some() && main.is_none() {
        return Err(Invalid::field(
            BACKUP,
            "Choose a main connection first. The backup sends what that one doesn't take.",
        ));
    }
    if backup.is_some() && backup == main {
        return Err(Invalid::field(
            BACKUP,
            "Choose another connection than the main one, or none.",
        ));
    }
    let days = match text(DAYS) {
        None => held.days,
        Some(typed) => typed
            .parse()
            .ok()
            .filter(|days| (1..=MOST_DAYS).contains(days))
            .ok_or_else(|| Invalid::field(DAYS, format!("Enter a number from 1 to {MOST_DAYS}.")))?,
    };

    Ok(Choices {
        main,
        backup,
        from_address: text(FROM_ADDRESS).unwrap_or(&held.from_address).to_owned(),
        from_name: in_a_line(text(FROM_NAME).unwrap_or(&held.from_name)),
        from_always: ticked(FROM_ALWAYS, held.from_always),
        stopped: ticked(STOPPED, held.stopped),
        keeps_log: ticked(KEEPS_LOG, held.keeps_log),
        keeps_content: ticked(KEEPS_CONTENT, held.keeps_content),
        days,
        cleared_to: held.cleared_to,
        kept_after: held.kept_after,
    })
}

fn values_of(choices: &Choices) -> Values {
    let ticked = |is: bool| if is { "1" } else { "" }.to_owned();
    let named = |id: Option<i64>| id.map(|id| id.to_string()).unwrap_or_default();

    [
        (MAIN, named(choices.main)),
        (BACKUP, named(choices.backup)),
        (STOPPED, ticked(choices.stopped)),
        (FROM_ADDRESS, choices.from_address.clone()),
        (FROM_NAME, choices.from_name.clone()),
        (FROM_ALWAYS, ticked(choices.from_always)),
        (KEEPS_LOG, ticked(choices.keeps_log)),
        (KEEPS_CONTENT, ticked(choices.keeps_content)),
        (DAYS, choices.days.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

/// One setting that a save changes: what it is about, and its values before and after. A connection is
/// there by its number.
struct Change {
    about: &'static str,
    before: String,
    after: String,
}

/// The changes with their values, for the application's log.
fn recorded(changes: &[Change]) -> String {
    let one = |change: &Change| {
        let Change { about, before, after } = change;

        format!("{about} from {} to {}", quoted(before), quoted(after))
    };

    changes.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// What changed, in the words of the form.
fn changes(before: &Choices, new: &Choices) -> Vec<Change> {
    let (mut before, mut new) = (values_of(before), values_of(new));

    [
        (MAIN, "the main connection"),
        (BACKUP, "the backup connection"),
        (STOPPED, "whether any email is sent"),
        (FROM_ADDRESS, "the from address"),
        (FROM_NAME, "the from name"),
        (FROM_ALWAYS, "which emails get that sender"),
        (KEEPS_LOG, "whether a log is kept"),
        (KEEPS_CONTENT, "whether the log keeps what emails say"),
        (DAYS, "how long the log is kept"),
    ]
    .into_iter()
    .filter_map(|(key, about)| {
        let (before, after) = (before.remove(key)?, new.remove(key)?);

        (before != after).then_some(Change { about, before, after })
    })
    .collect()
}

/// Whether mail goes another way after the change, or says it is from somebody else.
fn goes_elsewhere(before: &Choices, new: &Choices) -> bool {
    let way = |choices: &Choices| {
        (
            choices.main,
            choices.backup,
            choices.stopped,
            choices.from_address.clone(),
            choices.from_name.clone(),
            choices.from_always,
        )
    };

    way(before) != way(new)
}

fn none_if_empty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(pairs: &[(&str, &str)]) -> Values {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn what_a_form_does_not_bring_stays_as_it_is() {
        let held = Choices {
            main: Some(3),
            keeps_content: true,
            from_name: "Post".to_owned(),
            days: 9,
            ..Choices::default()
        };

        assert_eq!(read(&Values::new(), &held), Ok(held.clone()));
        assert_eq!(read(&values_of(&held), &held), Ok(held.clone()));
        let new = read(&typed(&[(MAIN, ""), (KEEPS_LOG, "")]), &held).unwrap();
        assert_eq!((new.main, new.keeps_log, new.keeps_content), (None, false, true));
        let changed = changes(&held, &new);
        assert_eq!(
            recorded(&changed),
            "the main connection from \u{201c}3\u{201d} to nothing, whether a log is kept from \u{201c}1\u{201d} to nothing"
        );
        assert!(goes_elsewhere(&held, &new) && !goes_elsewhere(&held, &held));
    }

    #[test]
    fn what_makes_no_sense_is_named() {
        let held = Choices::default();
        let problem = |pairs: &[(&str, &str)]| read(&typed(pairs), &held).unwrap_err();

        for (pairs, field) in [
            (vec![(MAIN, "x")], MAIN),
            (vec![(BACKUP, "2")], BACKUP),
            (vec![(MAIN, "2"), (BACKUP, "2")], BACKUP),
            (vec![(DAYS, "0")], DAYS),
            (vec![(DAYS, "366")], DAYS),
            (vec![(DAYS, "")], DAYS),
        ] {
            let printed = format!("{:?}", problem(&pairs));
            assert!(printed.contains(field), "{pairs:?}: {printed}");
        }
    }
}
