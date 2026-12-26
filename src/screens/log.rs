//! Email → Email Log: who was sent what, whether it went, and what it said when that is kept.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use laravel::db::{Builder, col};
use laravel::prelude::*;
use otwdesign_admin::mail::{Reach, mailer_reaches_people};
use otwdesign_admin::{
    Action, AdminUser, Answer, Asks, BulkAction, Button, Card, Column, Invalid, ListQuery, Listing, Notice, Press,
    Resource, Row, View,
};

use super::{LOG, access, now, number};
use crate::engine::Unsent;
use crate::log::{self, Content, Logged, Not, Shown, Status};
use crate::names::{MAILER, MANAGE_MAIL, READ_MAIL_LOG};
use crate::presses::{self, What};
use crate::readers::Readers;
use crate::service::Mailer;
use crate::sight::Sight;
use crate::store::{self, Choices};
use crate::{sweep, when, work};

const AGAIN: &str = "again";
const DELETE: &str = "delete";
const CLEAR: &str = "clear";
const SHOW: &str = "show";

/// Beside the words of a mail in HTML.
const DRAWN: &str =
    "These are the words in its HTML. How it is drawn can hide some of them, turn them round or add others.";

const NOT_SHOWN: &str = "The subject of an email, and what it says, are shown only to people who manage users.";
const ASKED: &str = "Emails can hold codes and links that let their reader in, so the subjects, and what the emails say, are \
                     shown for fifteen minutes after you typed your password.";
/// How long an answer may take on the rights its request came with.
const A_MOMENT: Duration = Duration::from_secs(1);

const GONE_FOR_GOOD: &str = "This can't be undone.";

pub(super) struct Log<U> {
    user: PhantomData<fn() -> U>,
}

impl<U> Log<U> {
    pub(super) const fn new() -> Self {
        Self { user: PhantomData }
    }
}

impl<U: AdminUser> Resource for Log<U> {
    fn slug(&self) -> &str {
        LOG
    }

    fn label(&self) -> &str {
        "Email Log"
    }

    fn noun(&self) -> (&str, &str) {
        ("email", "emails")
    }

    /// Whoever reads the log neither empties it nor sends from it.
    fn capability(&self, action: Action<'_>) -> &str {
        match action {
            Action::List | Action::Bulk(SHOW) => READ_MAIL_LOG,
            _ => MANAGE_MAIL,
        }
    }

    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("subject", "Subject"),
            Column::new("to", "To"),
            Column::new("status", "Status"),
            Column::new("through", "Connection"),
            Column::new("at", "Date"),
        ]
    }

    fn searchable(&self) -> bool {
        true
    }

    fn viewable(&self) -> bool {
        true
    }

    fn asks(&self) -> Asks {
        Asks::Lately
    }

    fn bulk_actions(&self) -> Vec<BulkAction> {
        vec![
            BulkAction::new(DELETE, "Delete")
                .confirm(format!("Delete the selected emails from the log? {GONE_FOR_GOOD}"))
                .on_row(),
        ]
    }

    /// The admin writes "All" before these. Without counts: on a large log each would be a walk
    /// through all of it.
    async fn views(&self, _: &Request) -> laravel::Result<Vec<View>> {
        Ok(Status::ALL.map(|status| View::new(status.key(), status.label())).into())
    }

    async fn list(&self, request: &Request, query: &ListQuery) -> laravel::Result<Listing> {
        let began = Instant::now();
        let access = access(request)?;
        let sight = Sight::of(request, &access).await?;
        let choices = store::state(None).await?.choices;
        let (found, offset, limit) = (matching(&choices, query, sight), query.offset(), query.per_page);
        let is_dear = Readers::is_dear(query.search.is_some(), offset);
        let mailer = laravel::resolve::<Mailer>().await?;
        let Some(place) = mailer.readers().place(number(&access)?, is_dear).await else {
            // The asker's own doing, and no error of the site's: that would be a line in its log each time.
            // The admin's page for it says to try again.
            laravel::abort!(429);
        };
        // Whoever leaves doesn't stop the statement, so its place is taken until it has ended.
        let (entries, total) = work::to_its_end(async move {
            let _place = place;
            let entries = log::page(&found, offset, limit, sight).await?;
            let total = log::count(&found, offset, limit, entries.len()).await?;

            Ok::<_, laravel::Error>((entries, total))
        })
        .await??;
        let names = store::names(entries.iter().filter_map(|entry| entry.connection_id)).await?;
        if !still::<U>(request, began, sight).await? {
            laravel::abort!(403);
        }

        Ok(Listing {
            total,
            rows: entries.iter().map(|entry| row(entry, &names, sight)).collect(),
        })
    }

    async fn bulk(&self, request: &Request, action: &str, ids: &[String]) -> laravel::Result<Notice> {
        if action != DELETE {
            laravel::abort!(403);
        }
        let who = number(&now::<U>(request).await?)?;
        if !presses::may(who, What::Delete, None).await? {
            return Ok(Notice::error(What::Delete.refused()));
        }
        let ids: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
        // Whoever leaves while it is under way doesn't take the line about it with them.
        let gone = work::to_its_end(async move {
            let gone = log::delete(&ids).await?;
            tracing::info!(actor = who, entries = ?ids, gone, "Email: entries were deleted from the email log");

            Ok::<_, laravel::Error>(gone)
        })
        .await??;

        Ok(Notice::success(match gone {
            1 => "1 email deleted from the log.".to_owned(),
            _ => format!("{gone} emails deleted from the log."),
        }))
    }

    async fn card(&self, request: &Request, id: Option<&str>) -> laravel::Result<Option<Card>> {
        let began = Instant::now();
        let choices = store::state(None).await?.choices;
        let access = access(request)?;
        let sight = Sight::of(request, &access).await?;
        let manages = access.can(MANAGE_MAIL).await?;
        let Some(id) = id else {
            return Ok(Some(under_the_list(&choices, manages, sight).await?));
        };
        let Some(entry) = found(&choices, id, sight).await? else {
            return Ok(None);
        };
        let names = store::names(entry.connection_id.into_iter()).await?;
        let shown = if sight.is_whole() {
            log::shown(&choices, &entry).await?
        } else {
            None
        };
        if !still::<U>(request, began, sight).await? {
            return Ok(None);
        }

        Ok(Some(page(&entry, &names, shown.as_ref(), manages, sight)))
    }

    /// All of it at once is what somebody who came in with another's session would want gone.
    fn press_asks(&self, action: &str) -> Asks {
        match action {
            CLEAR => Asks::EachTime,
            _ => Asks::Lately,
        }
    }

    async fn press(&self, request: &Request, press: &Press) -> laravel::Result<Answer> {
        match (press.action(), press.id()) {
            // Their password was typed by now. What they may see is the page's own to say, when it is asked for: the
            // rest of a press may come long after its first line.
            (SHOW, _) => Ok(Answer::afresh()),
            (CLEAR, None) => self.clear(request).await,
            (AGAIN, Some(id)) => self.again(request, id).await,
            (DELETE, Some(id)) => {
                let notice = self.bulk(request, DELETE, &[id.to_owned()]).await?;

                Ok(Answer::to_list("").say(notice))
            }
            _ => laravel::abort!(404),
        }
    }
}

impl<U: AdminUser> Log<U> {
    async fn clear(&self, request: &Request) -> laravel::Result<Answer> {
        let who = number(&now::<U>(request).await?)?;
        if !presses::may(who, What::Delete, None).await? {
            return Ok(Answer::refused(Invalid::form(What::Delete.refused())));
        }
        work::to_its_end(async move {
            log::clear().await?;
            tracing::info!(actor = who, "Email: the whole email log was deleted");
            sweep::in_the_background();

            Ok::<_, laravel::Error>(())
        })
        .await??;

        Ok(Answer::to_list("Every email was deleted from the log."))
    }

    async fn again(&self, request: &Request, id: &str) -> laravel::Result<Answer> {
        let refused = |why: String| Ok(Answer::refused(Invalid::form(why)));
        let access = now::<U>(request).await?;
        let who = number(&access)?;
        let sight = Sight::of(request, &access).await?;
        // Whether there is something to send again says what kind of mail it was, so it is for whoever is shown
        // that.
        if !sight.is_whole() {
            laravel::abort!(403);
        }
        let choices = store::state(None).await?.choices;
        let Some(entry) = found(&choices, id, sight).await? else {
            laravel::abort!(404);
        };
        if choices.stopped || mailer_reaches_people(MAILER).await == Reach::Nobody {
            return refused(
                "This site's email reaches nobody now. Look at Email, Settings, then send it again.".to_owned(),
            );
        }
        if !presses::may(who, What::Again, Some(&entry.to_address)).await? {
            return refused(What::Again.refused().to_owned());
        }
        // Before it goes: whoever sends it may leave while it does.
        tracing::info!(
            actor = who,
            entry = entry.id,
            "Email: an email of the log is sent again"
        );
        let sent = match log::again(&choices, &entry).await? {
            Ok(sent) => sent,
            Err(not) => return refused(not.said().to_owned()),
        };
        tracing::info!(
            actor = who,
            entry = entry.id,
            went = sent.is_ok(),
            "Email: an email of the log that was sent again has ended"
        );

        match sent {
            Ok(_) => Ok(Answer::done(if choices.keeps_log {
                "It was sent again. That has an entry of its own in the log."
            } else {
                "It was sent again."
            })),
            Err(error) => refused(match error.downcast_ref::<Unsent>() {
                Some(unsent) => format!("It wasn't sent. {}", unsent.told()),
                None => {
                    tracing::error!(%error, entry = entry.id, "Email: an email of the log couldn't be sent again");
                    "It wasn't sent. The application's log says why.".to_owned()
                }
            }),
        }
    }
}

/// Whether whoever asked may still have an answer they are shown as `sight`. One that took long may be for somebody
/// who doesn't read the log any more, or is shown less of it. An ordinary one is looked at once, when it is asked
/// for.
async fn still<U: AdminUser>(request: &Request, began: Instant, sight: Sight) -> laravel::Result<bool> {
    if began.elapsed() < A_MOMENT {
        return Ok(true);
    }
    let now = access(request)?.now::<U>().await?;

    Ok(now.can(READ_MAIL_LOG).await? && Sight::of(request, &now).await? >= sight)
}

async fn found(choices: &Choices, id: &str, sight: Sight) -> laravel::Result<Option<Logged>> {
    match id.parse() {
        Ok(id) => log::find(choices, id, sight).await,
        Err(_) => Ok(None),
    }
}

fn matching(choices: &Choices, query: &ListQuery, sight: Sight) -> Builder {
    let mut entries = log::entries(choices);
    if let Some(status) = query.view.as_deref().and_then(Status::of) {
        entries = entries.filter(col("status").eq(status.key()));
    }
    if let Some(text) = &query.search {
        entries = entries.filter(sight.finds(text));
    }

    entries
}

fn row(entry: &Logged, names: &BTreeMap<i64, String>, sight: Sight) -> Row {
    let more =
        i64::try_from(entry.others.as_deref().map_or(0, |lines| lines.lines().count())).unwrap_or(0) + entry.more;

    Row::new(entry.id)
        .cell("subject", subject(entry, sight))
        .cell(
            "to",
            match more {
                0 => entry.to_address.clone(),
                _ => format!("{} and {more} more", entry.to_address),
            },
        )
        .cell("status", status(entry))
        .cell("through", through(entry, names))
        .cell("at", when::shown(entry.created_at))
}

/// What stands for the mail in the list and on its page.
fn subject(entry: &Logged, sight: Sight) -> Cow<'_, str> {
    match entry.subject.as_deref() {
        _ if !sight.is_whole() => format!("Email {}", entry.id).into(),
        Some("") => "(no subject)".into(),
        Some(subject) => subject.into(),
        None if Content::of(&entry.content) == Content::Private => "Private email".into(),
        None => "(subject not kept)".into(),
    }
}

fn status(entry: &Logged) -> &str {
    match Status::of(&entry.status) {
        Some(status) => status.label(),
        None => &entry.status,
    }
}

fn through(entry: &Logged, names: &BTreeMap<i64, String>) -> String {
    match entry.connection_id {
        None => String::new(),
        Some(id) => names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| "A deleted connection".to_owned()),
    }
}

/// What stands under the list: what the log holds, and its end.
async fn under_the_list(choices: &Choices, manages: bool, sight: Sight) -> laravel::Result<Card> {
    let days = match choices.days {
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    };
    let words = if !choices.keeps_log {
        format!("No log is kept now. Entries from before are deleted after {days}.")
    } else if choices.keeps_content {
        format!("Entries are kept for {days}, with what the emails say. Private emails keep neither subject nor text.")
    } else {
        format!("Entries are kept for {days}. What the emails say isn't kept.")
    };
    let mut card = Card::new().text(format!(
        "{words} Only email that goes through a connection is in the log. Times are in {}.",
        when::zone_name()
    ));
    card = less(card, sight);
    let show = (sight == Sight::Asked).then(|| Button::new(SHOW, "Show the subjects"));
    let clear = (manages && log::entries(choices).exists().await?).then(|| {
        Button::new(CLEAR, "Delete all")
            .removes()
            .confirm(format!("Delete every email from the log? {GONE_FOR_GOOD}"))
    });

    Ok(card.buttons(show.into_iter().chain(clear)))
}

/// `card` with why somebody is shown less than there is.
fn less(card: Card, sight: Sight) -> Card {
    match sight {
        Sight::Envelope => card.text(NOT_SHOWN),
        Sight::Asked => card.text(ASKED),
        Sight::Whole => card,
    }
}

/// `card` with what a mail said, for somebody who may be about to send it again: both halves of it, and that the one was
/// drawn in a way that isn't seen here.
fn said(card: Card, shown: &Shown) -> Card {
    let card = card.lines("The words of the email", &shown.words);
    let Some(text) = shown.text.as_deref() else {
        return if shown.is_page { card.text(DRAWN) } else { card };
    };

    card.text(DRAWN)
        .lines("The email as plain text, for programs that don't draw it", text)
}

/// One entry's page. `shown` is what there is of what the mail said, for whoever is shown that.
fn page(entry: &Logged, names: &BTreeMap<i64, String>, shown: Option<&Shown>, manages: bool, sight: Sight) -> Card {
    let mut card = Card::new();
    if sight.is_whole() {
        card = card.row("Subject", subject(entry, sight), None);
    }
    card = card.row("Status", status(entry), None);
    let listed = |kind: &str| -> String {
        let prefix = format!("{kind} ");
        let mut addresses: Vec<&str> = entry
            .others
            .iter()
            .flat_map(|lines| lines.lines())
            .filter_map(|line| line.strip_prefix(prefix.as_str()))
            .collect();
        if kind == log::TO {
            addresses.insert(0, &entry.to_address);
        }

        addresses.join(", ")
    };
    let more = match entry.more {
        0 => String::new(),
        more => format!("{more} more, who aren't named here"),
    };
    let from = shown.map(|shown| shown.from.clone()).unwrap_or_default();
    let files = shown.map(|shown| shown.files.join(", ")).unwrap_or_default();
    let changed = (entry.updated_at != entry.created_at).then(|| when::shown(entry.updated_at));
    for (label, text) in [
        ("What went wrong", entry.problem.clone().unwrap_or_default()),
        ("Date", when::shown(entry.created_at)),
        ("Last try", changed.unwrap_or_default()),
        (
            "Tries",
            if entry.tries > 1 {
                entry.tries.to_string()
            } else {
                String::new()
            },
        ),
        ("From", from),
        ("To", listed(log::TO)),
        ("Cc", listed(log::CC)),
        ("Bcc", listed(log::BCC)),
        ("And", more),
        ("Connection", through(entry, names)),
        (
            "The service's number for it",
            entry.service_id.clone().unwrap_or_default(),
        ),
        ("Files, which aren't kept", files),
        (
            "Sent again from",
            entry.repeats.map(|id| format!("entry {id}")).unwrap_or_default(),
        ),
    ] {
        if !text.is_empty() {
            card = card.row(label, text, None);
        }
    }

    card = card.heading("What it says");
    card = match shown {
        None if !sight.is_whole() => less(card, sight),
        None => card.text(Content::of(&entry.content).why()),
        Some(shown) if shown.words.trim().is_empty() => card.text("It has no text."),
        Some(shown) => said(card, shown),
    };
    let show = (sight == Sight::Asked).then(|| Button::new(SHOW, "Show what it says").primary());
    if !manages {
        return card.buttons(show);
    }

    let delete = Button::new(DELETE, "Delete")
        .removes()
        .confirm(format!("Delete this email from the log? {GONE_FOR_GOOD}"));
    let lacks = shown.and_then(|shown| shown.lacks);
    if let Some(lacks) = lacks {
        card = card.text(Not::Whole(lacks).said());
    }
    let again = (shown.is_some() && lacks.is_none()).then(|| {
        Button::new(AGAIN, "Send again")
            .primary()
            .confirm("Send this email again, to everybody it went to?")
    });

    card.buttons(show.into_iter().chain(again).chain([delete]))
}
