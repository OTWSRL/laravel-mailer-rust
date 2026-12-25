//! Email → Connections: what a mail can go through, each with a service and what was typed for it.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use laravel::mail::{self, Message};
use laravel::prelude::*;
use otwdesign_admin::{
    Action, AdminUser, Answer, Asks, BulkAction, Button, Card, Column, Field, Invalid, ListQuery, Listing, Notice,
    Press, Resource, Row, Values, When, fingerprint, seen, shown,
};

use super::{TOP, access, managing, now, number, person, quoted, standing};
use crate::engine::{Test, Unsent};
use crate::names::{MAILER, MANAGE_MAIL};
use crate::notice;
use crate::presses::{self, What};
use crate::secret;
use crate::service::{Mailer, Offered, Problem, Settings, in_a_line, is_secret};
use crate::store::{self, Choices, Connection, MOST_CONNECTIONS, Stored};

const NEEDED: &str = "This is needed.";

const NAME: &str = "name";
const SERVICE: &str = "service";
const TO: &str = "to";
const TEST: &str = "test";
const DELETE: &str = "delete";

/// The most a connection's settings weigh as they are written, and its secrets once they are encrypted,
/// in bytes: a little less than MySQL's `TEXT` holds.
const LARGEST: usize = 60_000;

pub(super) struct Connections<U> {
    user: PhantomData<fn() -> U>,
}

impl<U> Connections<U> {
    pub(super) const fn new() -> Self {
        Self { user: PhantomData }
    }
}

impl<U: AdminUser> Resource for Connections<U> {
    fn slug(&self) -> &str {
        TOP
    }

    fn label(&self) -> &str {
        "Connections"
    }

    fn noun(&self) -> (&str, &str) {
        ("connection", "connections")
    }

    fn capability(&self, _: Action<'_>) -> &str {
        MANAGE_MAIL
    }

    /// Whoever sets a connection up receives every link to a new password.
    fn managers_only(&self) -> bool {
        true
    }

    fn asks(&self) -> Asks {
        Asks::EachTime
    }

    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new(NAME, "Name"),
            Column::new(SERVICE, "Service"),
            Column::new("used", "Used as"),
            Column::new("status", "Status"),
        ]
    }

    fn bulk_actions(&self) -> Vec<BulkAction> {
        vec![
            BulkAction::new(DELETE, "Delete")
                .confirm("Delete the selected connections, with their passwords and keys?")
                .on_row(),
        ]
    }

    fn creatable(&self) -> bool {
        true
    }

    fn editable(&self) -> bool {
        true
    }

    async fn list(&self, request: &Request, query: &ListQuery) -> laravel::Result<Listing> {
        managing(request).await?;
        let mailer = laravel::resolve::<Mailer>().await?;
        let choices = store::state(None).await?.choices;
        let connections = store::connections(Some((query.offset(), query.per_page))).await?;

        Ok(Listing {
            total: store::count().await?,
            rows: connections.iter().map(|one| row(one, &choices, &mailer)).collect(),
        })
    }

    async fn fields(&self, _: &Request, id: Option<&str>) -> laravel::Result<Vec<Field>> {
        let mailer = laravel::resolve::<Mailer>().await?;
        let name = Field::text(NAME, "Name")
            .required()
            .max(100)
            .help("What you call it, such as Office mailbox.");
        let Some(id) = id else {
            return Ok(new_fields(name, &mailer));
        };
        let Some(connection) = find(id).await? else {
            return Ok(vec![name]);
        };
        let state = store::state(None).await?;

        Ok(fields_of(name, &connection, &state.choices, &mailer))
    }

    async fn find(&self, _: &Request, id: &str) -> laravel::Result<Option<Values>> {
        let mailer = laravel::resolve::<Mailer>().await?;

        Ok(find(id).await?.map(|connection| values_of(&connection, &mailer)))
    }

    async fn withholds(&self, _: &Request, id: &str) -> laravel::Result<Vec<String>> {
        let choices = store::state(None).await?.choices;
        let used = id.parse().is_ok_and(|id| role(id, &choices).is_some());

        Ok(if used { vec![DELETE.to_owned()] } else { Vec::new() })
    }

    async fn create(&self, request: &Request, values: &Values) -> laravel::Result<Result<String, Invalid>> {
        let mailer = laravel::resolve::<Mailer>().await?;
        let Some(service) = values.get(SERVICE).and_then(|id| mailer.find(id)) else {
            return Ok(Err(Invalid::field(SERVICE, "Choose one of the services.")));
        };
        let name = match name_in(values) {
            Ok(name) => name,
            Err(invalid) => return Ok(Err(invalid)),
        };
        let stored = match judged(&service, values, None).await? {
            Ok(stored) => stored,
            Err(invalid) => return Ok(Err(invalid)),
        };
        let what = format!(
            "email connection {} ({}) added{}",
            quoted(&name),
            service.id,
            recorded(&service, values, None, &stored)
        );
        let add = async move {
            if store::is_named(&name, None).await? {
                return Err(name_taken().into());
            }
            if store::count().await? >= MOST_CONNECTIONS {
                return Err(Invalid::form(format!(
                    "There are {MOST_CONNECTIONS} connections already, and there can't be more. Delete one first."
                ))
                .into());
            }

            store::add(&name, &service.id, &stored).await
        };

        Ok(Ok(access(request)?.manage(MANAGE_MAIL, what, add).await?.to_string()))
    }

    async fn update(
        &self,
        request: &Request,
        id: &str,
        values: &Values,
    ) -> laravel::Result<Option<Result<(), Invalid>>> {
        let Some(held) = find(id).await? else {
            return Ok(None);
        };
        let mailer = laravel::resolve::<Mailer>().await?;
        // The form may show what somebody changed since. The admin compared a moment ago; what is
        // compared here is the row this save goes on from, and behind the lock it has to be the same.
        let drawn = shown(&self.fields(request, Some(id)).await?, &values_of(&held, &mailer));
        if seen(request).is_some_and(|seen| seen != fingerprint(&drawn)) {
            return Ok(Some(Err(Invalid::stale())));
        }
        let name = match name_in(values) {
            Ok(name) => name,
            Err(invalid) => return Ok(Some(Err(invalid))),
        };
        // What the managers are told of it, when mail goes elsewhere after it.
        let mut about = None;
        let mut what = format!("email connection {} {} changed", held.id, quoted(&held.name));
        if name != held.name {
            what.push_str(&format!(", its name to {}", quoted(&name)));
        }
        let stored = match mailer.find(&held.service) {
            Some(service) => match judged(&service, values, Some(&held)).await? {
                Ok(stored) => {
                    what.push_str(&recorded(&service, values, Some(&held), &stored));
                    // A new name takes no mail anywhere else.
                    about = (!stored.is_as_in(&held))
                        .then(|| format!("what was typed for it (connection {}, {})", held.id, service.label));
                    Some(stored)
                }
                Err(invalid) => return Ok(Some(Err(invalid))),
            },
            // Its service isn't there, so nothing of it was on the form, and all of it stays.
            None => None,
        };

        let by = person::<U>(request).await?;
        let change = async move {
            if store::connection(held.id).await?.as_ref() != Some(&held) {
                return Err(Invalid::stale().into());
            }
            if store::is_named(&name, Some(held.id)).await? {
                return Err(name_taken().into());
            }
            let before = store::state(None).await?;
            store::change(held.id, &name, stored.as_ref()).await?;
            if let Some((role, about)) = role(held.id, &before.choices).zip(about) {
                let about = format!("the {role} connection: {about}");
                notice::after::<U>(&by, before, vec![&about]).await?;
            }

            Ok(())
        };
        access(request)?.manage(MANAGE_MAIL, what, change).await?;

        Ok(Some(Ok(())))
    }

    async fn bulk(&self, request: &Request, action: &str, ids: &[String]) -> laravel::Result<Notice> {
        if action != DELETE {
            laravel::abort!(403);
        }
        let ids: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
        let names = store::names(ids.iter().copied()).await?;
        let named: Vec<String> = names
            .iter()
            .map(|(id, name)| format!("{id} {}", quoted(name)))
            .collect();
        let what = format!("email connections deleted: {}", named.join(", "));
        let delete = async move {
            if used(&ids).await? {
                return Err(InUse.into());
            }

            store::delete(&ids).await
        };
        let gone = match access(request)?.manage(MANAGE_MAIL, what, delete).await {
            Ok(gone) => gone,
            Err(error) if error.downcast_ref::<InUse>().is_some() => return Ok(Notice::error(InUse.to_string())),
            Err(error) => return Err(error),
        };

        Ok(Notice::success(match gone {
            1 => "1 connection deleted.".to_owned(),
            _ => format!("{gone} connections deleted."),
        }))
    }

    async fn card(&self, request: &Request, id: Option<&str>) -> laravel::Result<Option<Card>> {
        managing(request).await?;
        let Some(id) = id else {
            let state = store::state(None).await?;

            let stands = standing(&state).await?;
            // A warning says what to do itself.
            let is_next = stands.is_fine && state.choices.main.is_none();
            let card = stands.card();

            return Ok(Some(if is_next {
                card.text("To change that, add a connection, send a test email from its own page, then choose it under Email, Settings.")
            } else {
                card
            }));
        };
        let Some(connection) = find(id).await? else {
            return Ok(None);
        };
        let mailer = laravel::resolve::<Mailer>().await?;
        let card = Card::new().heading("Send a test email");
        if let Err(why) = connection.ready(&mailer) {
            return Ok(Some(card.notice(Notice::error(why.said()))));
        }

        Ok(Some(
            card.text(
                "It goes through this connection as it was last saved, whatever is chosen under Email, Settings, and \
                 always says the same.",
            )
            .field(
                Field::email(TO, "Send to")
                    .required()
                    .max(254)
                    .initial(person::<U>(request).await?.email()),
            )
            .buttons([Button::new(TEST, "Send test email").primary()]),
        ))
    }

    async fn press(&self, request: &Request, press: &Press) -> laravel::Result<Answer> {
        if press.action() != TEST {
            laravel::abort!(404);
        }
        let Some(connection) = find(press.id().unwrap_or_default()).await? else {
            laravel::abort!(404);
        };
        let to = press.value(TO).trim();
        if !is_address(to) {
            return Ok(Answer::refused(Invalid::field(
                TO,
                "Enter one email address, such as name@example.com.",
            )));
        }
        let now = now::<U>(request).await?;
        if !now.manages().await? {
            laravel::abort!(403);
        }
        let who = number(&now)?;
        if !presses::may(who, What::Test, Some(to)).await? {
            return Ok(Answer::refused(Invalid::form(What::Test.refused())));
        }
        // Before it goes: whoever sends it may leave while it does.
        tracing::info!(
            actor = who,
            connection = connection.id,
            "Email: a test email is sent from the admin"
        );
        let sent = mail::mailer(MAILER)
            .to(to)
            .send(test_message().with(Test {
                connection: connection.id,
            }))
            .await;
        tracing::info!(
            actor = who,
            connection = connection.id,
            went = sent.is_ok(),
            "Email: a test email from the admin has ended"
        );

        Ok(match sent {
            Ok(_) => Answer::done(format!(
                "\u{201c}{}\u{201d} took the test email for {to}. Look whether it arrives, among the junk email too.",
                connection.name
            )),
            Err(error) => Answer::refused(Invalid::form(why_not(&error))),
        })
    }
}

/// Why a test email didn't go: ours, and the service's own words, which nobody else is shown.
fn why_not(error: &laravel::Error) -> String {
    let Some((why, words)) = error.downcast_ref::<Unsent>().and_then(Unsent::words) else {
        tracing::error!(%error, "Email: a test email couldn't be sent");
        return "The test email wasn't sent. The application's log says why.".to_owned();
    };

    match words {
        Some(words) => format!("The test email wasn't sent. {why} It answered: {words}"),
        None => format!("The test email wasn't sent. {why}"),
    }
}

/// The same for everybody and every time, so that nobody can write to strangers with it.
fn test_message() -> Message {
    let app = &laravel::config().app;
    let site = in_a_line(&app.name);

    Message::new().subject(format!("Test email from {site}")).text(format!(
        "This is a test email from {site} ({}). It arrived, so the connection it was sent through works.\n",
        app.url
    ))
}

async fn find(id: &str) -> laravel::Result<Option<Connection>> {
    match id.parse() {
        Ok(id) => store::connection(id).await,
        Err(_) => Ok(None),
    }
}

/// Why a connection isn't deleted.
#[derive(Debug)]
struct InUse;

impl fmt::Display for InUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "Nothing was deleted: this site's email goes through one of these connections. Choose another under \
             Email, Settings, then delete it.",
        )
    }
}

impl std::error::Error for InUse {}

/// Whether the settings name one of these connections.
async fn used(ids: &[i64]) -> laravel::Result<bool> {
    let choices = store::state(None).await?.choices;

    Ok(ids.iter().any(|id| role(*id, &choices).is_some()))
}

fn role(id: i64, choices: &Choices) -> Option<&'static str> {
    if choices.main == Some(id) {
        Some("main")
    } else if choices.backup == Some(id) {
        Some("backup")
    } else {
        None
    }
}

fn row(connection: &Connection, choices: &Choices, mailer: &Mailer) -> Row {
    let role = role(connection.id, choices);
    let row = Row::new(connection.id)
        .cell(NAME, &connection.name)
        .cell(SERVICE, label(connection, mailer))
        .cell(
            "used",
            match role {
                Some("main") => "Main connection",
                Some(_) => "Backup connection",
                None => "",
            },
        )
        .cell(
            "status",
            match connection.ready(mailer) {
                Ok(_) => "Ready",
                Err(why) => why.said(),
            },
        );

    if role.is_some() { row.without(DELETE) } else { row }
}

fn label(connection: &Connection, mailer: &Mailer) -> String {
    mailer
        .find(&connection.service)
        .map_or_else(|| connection.service.clone(), |service| service.label.clone())
}

/// The name the form brought. One of letters that don't show is no name.
fn name_in(values: &Values) -> Result<String, Invalid> {
    let name = in_a_line(values.get(NAME).map_or("", String::as_str));
    if name.is_empty() {
        return Err(Invalid::field(NAME, NEEDED));
    }

    Ok(name)
}

/// What a save writes of a connection's settings, for the application's log: what differs from `held`, or
/// all of them for a new one. Of a password or a key only that it was typed.
fn recorded(service: &Offered, values: &Values, held: Option<&Connection>, stored: &Stored) -> String {
    let before = held.and_then(Connection::settings).unwrap_or_default();
    let mut words = String::new();
    for field in &service.fields {
        let label = in_a_line(&field.label);
        if is_secret(field) {
            if values
                .get(&service.form_key(&field.key))
                .is_some_and(|typed| !typed.is_empty())
            {
                words.push_str(&format!(", {label} typed anew"));
            }
            continue;
        }
        let of = |settings: &Values| settings.get(&field.key).cloned().unwrap_or_default();
        let (before, after) = (of(&before), of(&stored.settings));
        if before == after {
            continue;
        }
        words.push_str(&match held {
            Some(_) => format!(", {label} from {} to {}", quoted(&before), quoted(&after)),
            None => format!(", {label} {}", quoted(&after)),
        });
    }

    words
}

fn name_taken() -> Invalid {
    Invalid::field(NAME, "There is a connection of that name already.")
}

fn new_fields(name: Field, mailer: &Mailer) -> Vec<Field> {
    let services = mailer.services();
    let choices = services.iter().map(|one| (one.id.clone(), one.label.clone()));
    let chosen = Field::select(SERVICE, "Service", choices)
        .required()
        .help("It can't be changed later. For another service, add another connection.");
    let theirs = services.iter().flat_map(|service| {
        service
            .fields
            .iter()
            .map(|field| drawn(service, field).when(When::is(SERVICE, service.id.clone())))
    });

    [name, chosen].into_iter().chain(theirs).collect()
}

fn fields_of(name: Field, connection: &Connection, choices: &Choices, mailer: &Mailer) -> Vec<Field> {
    let name = match role(connection.id, choices) {
        Some(_) => name.help(
            "This site's email goes through this connection now, sign-in codes and links to a new password too. After \
             you save a change, send a test email below.",
        ),
        None => name,
    };
    let chosen = Field::text(SERVICE, "Service").disabled();
    let Some(service) = mailer.find(&connection.service) else {
        return vec![
            name,
            chosen.help(
                "This service is no longer part of this site. What was typed for it is kept, for when it comes back.",
            ),
        ];
    };
    let has_its_secrets = connection.ready(mailer).is_ok();
    let theirs = service.fields.iter().map(|field| {
        let field = drawn(&service, field);
        if !is_secret(&field) {
            return field;
        }
        let kept = if has_its_secrets {
            "Leave it empty to keep the one there is, unless you change where it goes."
        } else {
            "The one there was can't be read any more. Type it again."
        };
        let help = match &field.help {
            Some(help) => format!("{kept} {help}"),
            None => kept.to_owned(),
        };

        field.help(help)
    });

    [name, chosen].into_iter().chain(theirs).collect()
}

/// A service's field as the form has it, beside those of the other services.
fn drawn(service: &Offered, field: &Field) -> Field {
    let mut field = field.clone();
    field.key = service.form_key(&field.key);

    field
}

fn values_of(connection: &Connection, mailer: &Mailer) -> Values {
    let mut values: Values = [
        (NAME.to_owned(), connection.name.clone()),
        (SERVICE.to_owned(), label(connection, mailer)),
    ]
    .into();
    if let Some(service) = mailer.find(&connection.service) {
        // What can't be read any more is shown as a new form shows it.
        let settings = connection.settings();
        for field in service.fields.iter().filter(|field| !is_secret(field)) {
            let value = match &settings {
                Some(settings) => settings.get(&field.key).cloned().unwrap_or_default(),
                None => field.initial.clone(),
            };
            values.insert(service.form_key(&field.key), value);
        }
    }

    values
}

/// What the form brought for `service`, once the service itself finds nothing wrong with it. With
/// nothing held: a service may take its time.
async fn judged(
    service: &Arc<Offered>,
    values: &Values,
    held: Option<&Connection>,
) -> laravel::Result<Result<Stored, Invalid>> {
    let Typed {
        settings,
        secrets,
        typed_with,
    } = match taken_apart(service, values, held) {
        Ok(typed) => typed,
        Err(invalid) => return Ok(Err(invalid)),
    };
    let whole: Settings = settings.clone().into_iter().chain(secrets.clone()).collect();
    if let Err(problem) = service.check(&whole).await {
        return Ok(Err(on_the_form(service, &problem)));
    }
    let stored = Stored {
        secrets: secret::seal(&service.id, &typed_with, &secrets)?,
        settings,
    };
    // Weighed as it is written: a quote takes two letters there, and what is encrypted a third more.
    let settings = serde_json::to_string(&stored.settings)?.len();
    let secrets = stored.secrets.as_ref().map_or(0, String::len);
    if settings > LARGEST || secrets > LARGEST {
        return Ok(Err(Invalid::form("That is too much text for one connection.")));
    }

    Ok(Ok(stored))
}

fn on_the_form(service: &Offered, problem: &Problem) -> Invalid {
    match problem
        .key()
        .filter(|key| service.fields.iter().any(|field| field.key == *key))
    {
        Some(key) => Invalid::field(service.form_key(key), problem.why()),
        None => Invalid::form(problem.why()),
    }
}

/// What the form brought.
struct Typed {
    settings: Values,
    secrets: Values,
    /// The settings the secrets were typed with. One that says nothing of where they go may have changed
    /// since, and says it with the service's next version, perhaps.
    typed_with: Values,
}

/// The settings and the secrets the form brought. A secret that was left empty is the one there is,
/// as long as nothing changed that says where it goes.
fn taken_apart(service: &Offered, values: &Values, held: Option<&Connection>) -> Result<Typed, Invalid> {
    let typed = |field: &Field| values.get(&service.form_key(&field.key)).cloned().unwrap_or_default();
    let settings: Values = service
        .fields
        .iter()
        .filter(|field| !is_secret(field))
        .map(|field| (field.key.clone(), typed(field)))
        .collect();

    let there = held.and_then(|held| held.opened().ok());
    let is_for = |settings: &Values| {
        there
            .as_ref()
            .is_some_and(|there| there.is_for(settings, service.telling()))
    };
    let is_kept = is_for(&settings);
    let kept = |field: &Field| {
        let there = there.as_ref()?;

        there.secrets.get(&field.key).filter(|value| !value.is_empty())
    };
    let missing = |field: &Field| match held {
        Some(_) if there.is_none() => "Type it again: the one there was can't be read any more.",
        Some(held) if kept(field).is_some() => {
            if held.settings().is_some_and(|settings| is_for(&settings)) {
                "Type it again: you changed something that says where it goes, and it is sent only where it was typed \
                 for."
            } else {
                "Type it again: it was typed for other settings than these."
            }
        }
        _ => NEEDED,
    };
    let mut secrets = Values::new();
    let mut is_all_new = true;
    let mut problems: Option<Invalid> = None;
    for field in service.secrets() {
        let mut value = typed(field);
        if value.is_empty()
            && let Some(kept) = kept(field).filter(|_| is_kept)
        {
            is_all_new = false;
            value.clone_from(kept);
        }
        if value.is_empty() && field.required {
            let key = service.form_key(&field.key);
            problems = Some(match problems {
                Some(others) => others.and(key, missing(field)),
                None => Invalid::field(key, missing(field)),
            });
        }
        secrets.insert(field.key.clone(), value);
    }
    if let Some(invalid) = problems {
        return Err(invalid);
    }

    let mut typed_with = settings.clone();
    if let Some(there) = there.as_ref().filter(|_| !is_all_new) {
        typed_with.extend(there.typed_with().clone());
    }

    Ok(Typed {
        settings,
        secrets,
        typed_with,
    })
}

/// Whether `text` is one address. The mail server says whether there is such a one.
fn is_address(text: &str) -> bool {
    let is_letter = |letter: char| letter.is_ascii_graphic() && !"()<>[]:;@\\,\"".contains(letter);
    let Some((name, domain)) = text.split_once('@') else {
        return false;
    };

    text.len() <= 254
        && !name.is_empty()
        && name.chars().all(is_letter)
        && domain.contains('.')
        && domain.split('.').all(|label| !label.is_empty())
        && domain
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || "-.".contains(letter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_address_and_nothing_else() {
        for address in ["ada@example.com", "a.b+c@mail.example.co.uk"] {
            assert!(is_address(address), "{address}");
        }
        for text in [
            "",
            "ada",
            "ada@example",
            "@example.com",
            "ada@",
            "ada@.com",
            "ada@example.com, eve@example.com",
            "Ada <ada@example.com>",
            "a@b@example.com",
            "ada@example.com\nBcc: eve@example.com",
        ] {
            assert!(!is_address(text), "{text}");
        }
    }
}
