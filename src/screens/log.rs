//! Email → Email Log: who was sent what, whether it went, and what it said when that is kept.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use laravel::db::{Builder, col};
use laravel::prelude::*;
use otwdesign_admin::mail::{Reach, mailer_reaches_people};
use otwdesign_admin::{
    Action, AdminUser, Answer, Asks, BulkAction, Button, Card, Column, Invalid, ListQuery, Listing, Notice, Press,
    Resource, Row, View,
};

use super::{LOG, access, number};
use crate::engine::Unsent;
use crate::log::{self, Content, Kept, Logged, Status};
use crate::names::{MAILER, MANAGE_MAIL, READ_MAIL_LOG};
use crate::presses::{self, What};
use crate::store::{self, Choices};
use crate::{sweep, when};

const ALL: &str = "all";
const AGAIN: &str = "again";
const DELETE: &str = "delete";
const CLEAR: &str = "clear";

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
            Action::List => READ_MAIL_LOG,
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

    /// Without counts: on a large log each would be a walk through all of it.
    async fn views(&self, _: &Request) -> laravel::Result<Vec<View>> {
        Ok(std::iter::once(View::new(ALL, "All"))
            .chain(Status::ALL.map(|status| View::new(status.key(), status.label())))
            .collect())
    }

    async fn list(&self, _: &Request, query: &ListQuery) -> laravel::Result<Listing> {
        let choices = store::state(None).await?.choices;
        let found = matching(&choices, query);
        let entries = log::page(&found, query.offset(), query.per_page).await?;
        let names = store::names(entries.iter().filter_map(|entry| entry.connection_id)).await?;

        Ok(Listing {
            total: log::count(&found, query.offset(), query.per_page, entries.len()).await?,
            rows: entries.iter().map(|entry| row(entry, &names)).collect(),
        })
    }

    async fn bulk(&self, request: &Request, action: &str, ids: &[String]) -> laravel::Result<Notice> {
        if action != DELETE {
            laravel::abort!(403);
        }
        let who = self.may(request).await?;
        if !presses::may(who, What::Delete).await? {
            return Ok(Notice::error(What::Delete.refused()));
        }
        let ids: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
        let gone = log::delete(&ids).await?;
        tracing::info!(actor = who, entries = ?ids, gone, "Email: entries were deleted from the email log");

        Ok(Notice::success(match gone {
            1 => "1 email deleted from the log.".to_owned(),
            _ => format!("{gone} emails deleted from the log."),
        }))
    }

    async fn card(&self, request: &Request, id: Option<&str>) -> laravel::Result<Option<Card>> {
        let choices = store::state(None).await?.choices;
        let manages = access(request)?.can(MANAGE_MAIL).await?;
        let Some(id) = id else {
            return Ok(Some(under_the_list(&choices, manages).await?));
        };
        let Some(entry) = found(&choices, id).await? else {
            return Ok(None);
        };
        let names = store::names(entry.connection_id.into_iter()).await?;
        let kept = match Content::of(&entry.content) {
            Content::Kept => log::kept(entry.id).await?,
            _ => None,
        };

        Ok(Some(page(&entry, &names, kept.as_ref(), manages)))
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
    /// Who is asking, looked at once more right before a change: the request may be an old one.
    async fn may(&self, request: &Request) -> laravel::Result<i64> {
        let now = access(request)?.now::<U>().await?;
        if !now.can(MANAGE_MAIL).await? {
            laravel::abort!(403);
        }

        number(&now)
    }

    async fn clear(&self, request: &Request) -> laravel::Result<Answer> {
        let who = self.may(request).await?;
        if !presses::may(who, What::Delete).await? {
            return Ok(Answer::refused(Invalid::form(What::Delete.refused())));
        }
        log::clear().await?;
        tracing::info!(actor = who, "Email: the whole email log was deleted");
        sweep::in_the_background();

        Ok(Answer::to_list("Every email was deleted from the log."))
    }

    async fn again(&self, request: &Request, id: &str) -> laravel::Result<Answer> {
        let refused = |why: String| Ok(Answer::refused(Invalid::form(why)));
        let who = self.may(request).await?;
        let choices = store::state(None).await?.choices;
        let Some(entry) = found(&choices, id).await? else {
            laravel::abort!(404);
        };
        if mailer_reaches_people(MAILER).await == Reach::Nobody {
            return refused(
                "This site's email reaches nobody now. Look at Email, Settings, then send it again.".to_owned(),
            );
        }
        if !presses::may(who, What::Again).await? {
            return refused(What::Again.refused().to_owned());
        }
        let sent = match log::again(entry.id).await? {
            Ok(sent) => sent,
            Err(not) => return refused(not.said().to_owned()),
        };
        tracing::info!(
            actor = who,
            entry = entry.id,
            went = sent.is_ok(),
            "Email: an email of the log was sent again"
        );

        match sent {
            Ok(_) => Ok(Answer::done(
                "It was sent again. That has an entry of its own in the log.",
            )),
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

async fn found(choices: &Choices, id: &str) -> laravel::Result<Option<Logged>> {
    match id.parse() {
        Ok(id) => log::find(choices, id).await,
        Err(_) => Ok(None),
    }
}

fn matching(choices: &Choices, query: &ListQuery) -> Builder {
    let mut entries = log::entries(choices);
    if let Some(status) = query.view.as_deref().and_then(Status::of) {
        entries = entries.filter(col("status").eq(status.key()));
    }
    if let Some(text) = &query.search {
        entries = entries.filter(log::holds(text));
    }

    entries
}

fn row(entry: &Logged, names: &BTreeMap<i64, String>) -> Row {
    let more =
        i64::try_from(entry.others.as_deref().map_or(0, |lines| lines.lines().count())).unwrap_or(0) + entry.more;

    Row::new(entry.id)
        .cell("subject", subject(entry))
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

fn subject(entry: &Logged) -> &str {
    match entry.subject.as_deref() {
        Some("") => "(no subject)",
        Some(subject) => subject,
        None if Content::of(&entry.content) == Content::Private => "Private email",
        None => "(subject not kept)",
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
async fn under_the_list(choices: &Choices, manages: bool) -> laravel::Result<Card> {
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
    let card = Card::new().text(format!(
        "{words} Only email that goes through a connection is in the log."
    ));
    if !manages || !log::entries(choices).exists().await? {
        return Ok(card);
    }

    Ok(card.buttons([Button::new(CLEAR, "Delete all")
        .removes()
        .confirm(format!("Delete every email from the log? {GONE_FOR_GOOD}"))]))
}

/// One entry's page.
fn page(entry: &Logged, names: &BTreeMap<i64, String>, kept: Option<&Kept>, manages: bool) -> Card {
    let mut card = Card::new()
        .row("Subject", subject(entry), None)
        .row("Status", status(entry), None);
    let listed = |kind: &str| -> String {
        let prefix = format!("{kind} ");
        let mut addresses: Vec<&str> = entry
            .others
            .iter()
            .flat_map(|lines| lines.lines())
            .filter_map(|line| line.strip_prefix(prefix.as_str()))
            .collect();
        if kind == "to" {
            addresses.insert(0, &entry.to_address);
        }

        addresses.join(", ")
    };
    let more = match entry.more {
        0 => String::new(),
        more => format!("{more} more, who aren't named here"),
    };
    let from = kept.map(|kept| kept.envelope.from.to_string()).unwrap_or_default();
    let files = kept.map(|kept| kept.envelope.files.join(", ")).unwrap_or_default();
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
        ("To", listed("to")),
        ("Cc", listed("cc")),
        ("Bcc", listed("bcc")),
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
    card = match kept {
        None => card.text(Content::of(&entry.content).why()),
        Some(Kept { html, text, .. }) => {
            if let Some(html) = html {
                card = card.html("The email", html);
            }
            if let Some(text) = text {
                if html.is_some() {
                    card = card.heading("Its plain text");
                }
                card = card.lines("The email as plain text", text);
            }
            if html.is_none() && text.is_none() {
                card = card.text("It has no text.");
            }
            card
        }
    };
    if !manages {
        return card;
    }

    let delete = Button::new(DELETE, "Delete")
        .removes()
        .confirm(format!("Delete this email from the log? {GONE_FOR_GOOD}"));
    let again = kept.filter(|kept| kept.envelope.files.is_empty()).map(|_| {
        Button::new(AGAIN, "Send again")
            .primary()
            .confirm("Send this email again, to everybody it went to?")
    });
    if kept.is_some() && again.is_none() {
        card = card.text(log::Not::Whole.said());
    }

    card.buttons(again.into_iter().chain([delete]))
}
