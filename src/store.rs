//! The connections and the settings as they are stored, and the one statement that reads them
//! with every mail.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use laravel::db::{self, Builder, Driver, col, values};
use laravel::time::Timestamp;
use otwdesign_admin::Field;
use serde::{Deserialize, Serialize};

use crate::secret::{self, Opened, Values};
use crate::service::{Mailer, Offered, Settings};

pub(crate) const CONNECTIONS: &str = "mailer_connections";
pub(crate) const SETTINGS: &str = "mailer_settings";
/// The one row of the settings.
pub(crate) const ROW: i64 = 1;

pub(crate) fn now() -> Timestamp {
    laravel::now().timestamp()
}

/// What the settings' row says. By default: nothing is set up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Choices {
    pub(crate) main: Option<i64>,
    pub(crate) backup: Option<i64>,
    pub(crate) from_address: String,
    pub(crate) from_name: String,
    /// Whether every mail gets that sender, or only one that carries the application's own.
    pub(crate) from_always: bool,
    /// Whether nothing is sent, whatever is set up.
    pub(crate) stopped: bool,
    pub(crate) keeps_log: bool,
    pub(crate) keeps_content: bool,
    pub(crate) days: i64,
    pub(crate) cleared_to: i64,
    /// Nothing that the mails up to this entry said is kept any more.
    pub(crate) kept_after: i64,
}

/// How long an entry of the log is kept unless the settings say otherwise, in days.
pub(crate) const DAYS: i64 = 30;
/// The longest it can be kept, in days.
pub(crate) const MOST_DAYS: i64 = 365;

impl Default for Choices {
    fn default() -> Self {
        Self {
            main: None,
            backup: None,
            from_address: String::new(),
            from_name: String::new(),
            from_always: false,
            stopped: false,
            keeps_log: true,
            keeps_content: false,
            days: DAYS,
            cleared_to: 0,
            kept_after: 0,
        }
    }
}

/// A connection as its row holds it.
#[derive(Clone, PartialEq, Eq, db::FromRow, Serialize, Deserialize)]
pub(crate) struct Connection {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) service: String,
    settings: String,
    secrets: Option<String>,
}

/// Without what it holds.
impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

/// The most connections there can be: every one stands in a drop-down of the settings.
pub(crate) const MOST_CONNECTIONS: u64 = 100;

/// Why a connection can't be used as it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// No service of its name is part of the application any more.
    NoService,
    /// Its settings can't be read.
    Settings,
    /// Its passwords and keys can't be read.
    Secrets,
    /// They were typed for other settings than it has.
    Elsewhere,
    /// Its service asks for a password or a key that was never typed.
    Missing,
}

impl Unusable {
    /// What a person is told, in the log and on the connections' screen.
    pub(crate) const fn said(self) -> &'static str {
        match self {
            Self::NoService => "The service it was made for is no longer part of this site.",
            Self::Settings => "What was typed for it can't be read. Open it and type it again.",
            Self::Secrets => {
                "Its password or key can't be read any more, since the site's own key (APP_KEY) is another one. Open it \
                 and type them again."
            }
            Self::Elsewhere => {
                "Its password or key was typed for other settings than it has now, so it isn't used. Open it and type \
                 them again."
            }
            Self::Missing => "Its service asks for a password or a key that it doesn't have. Open it and type it.",
        }
    }
}

impl Connection {
    /// The service, and everything that was typed for it.
    pub(crate) fn ready(&self, mailer: &Mailer) -> Result<(Arc<Offered>, Settings), Unusable> {
        let service = mailer.find(&self.service).ok_or(Unusable::NoService)?;
        let settings = self.settings().ok_or(Unusable::Settings)?;
        let opened = self.opened()?;
        if !opened.is_for(&settings, service.telling()) {
            return Err(Unusable::Elsewhere);
        }
        let is_there = |field: &Field| opened.secrets.get(&field.key).is_some_and(|value| !value.is_empty());
        if service.secrets().any(|field| field.required && !is_there(field)) {
            return Err(Unusable::Missing);
        }

        Ok((service, settings.into_iter().chain(opened.secrets).collect()))
    }

    /// Its secrets, whatever they were typed for.
    pub(crate) fn opened(&self) -> Result<Opened, Unusable> {
        secret::open(self.secrets.as_deref(), &self.service).ok_or(Unusable::Secrets)
    }

    /// What was typed for it that is no secret.
    pub(crate) fn settings(&self) -> Option<Values> {
        serde_json::from_str(&self.settings).ok()
    }
}

/// What is written of a connection, beside its name and its service.
pub(crate) struct Stored {
    pub(crate) settings: Values,
    /// Encrypted.
    pub(crate) secrets: Option<String>,
}

impl Stored {
    /// Whether it is what `connection` holds already. The same secret, encrypted twice, is not the
    /// same text, so what is compared is what was typed.
    pub(crate) fn is_as_in(&self, connection: &Connection) -> bool {
        let new = secret::open(self.secrets.as_deref(), &connection.service);
        let held = connection.settings().zip(connection.opened().ok());

        held.zip(new).is_some_and(|((settings, held), new)| {
            secret::same(&settings, &self.settings) && secret::same(&held.secrets, &new.secrets)
        })
    }
}

/// The settings, and the connections they name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) choices: Choices,
    connections: Vec<Connection>,
    is_set_up: bool,
    /// The newest change that somebody hasn't heard of yet: see [`notice`](crate::notice).
    #[serde(skip)]
    pub(crate) owed: Option<i64>,
    /// Whether the settings had no row, so that nobody can say what they were.
    #[serde(skip)]
    pub(crate) is_lost: bool,
}

/// What is said while the settings have no row. The migration makes that row, so a table without it is no new
/// site: part of a backup was put back, say, and "Do not send any email" may have been on.
pub(crate) const LOST: &str = "the mail settings have no row in the database, so nobody can tell how this site's \
                               email goes, and none does. Save Email, Settings in the admin, or run the command \
                               mailer:own";

impl State {
    /// What a screen shows where the settings have no row: those of a new site. It counts as one that sent mail:
    /// nobody comes in without a code because a row is gone.
    fn lost() -> Self {
        Self {
            is_set_up: true,
            is_lost: true,
            ..Self::default()
        }
    }

    /// Whether mail goes through the same connections as with `other`.
    pub(crate) fn goes_like(&self, other: &Self) -> bool {
        let chosen = |state: &Self| (state.choices.main, state.choices.backup);

        chosen(self) == chosen(other)
            && self.connection(self.choices.main) == other.connection(other.choices.main)
            && self.connection(self.choices.backup) == other.connection(other.choices.backup)
    }

    /// Whether a connection was ever chosen, or is.
    pub(crate) const fn was_set_up(&self) -> bool {
        self.is_set_up || self.choices.main.is_some()
    }

    /// The connection with the id `id`, when the settings name it and it is there.
    pub(crate) fn connection(&self, id: Option<i64>) -> Option<&Connection> {
        let id = id?;

        self.connections.iter().find(|connection| connection.id == id)
    }
}

#[derive(db::FromRow)]
struct Read {
    main_id: Option<i64>,
    backup_id: Option<i64>,
    from_address: Option<String>,
    from_name: Option<String>,
    from_always: bool,
    stopped: bool,
    keeps_log: bool,
    keeps_content: bool,
    days: i64,
    cleared_to: i64,
    kept_after: i64,
    set_up: bool,
    owed: Option<i64>,
    id: Option<i64>,
    name: Option<String>,
    service: Option<String>,
    settings: Option<String>,
    secrets: Option<String>,
}

const OURS: [&str; 13] = [
    "main_id",
    "backup_id",
    "from_address",
    "from_name",
    "from_always",
    "stopped",
    "keeps_log",
    "keeps_content",
    "days",
    "cleared_to",
    "kept_after",
    "set_up",
    "owed",
];
const THEIRS: [&str; 5] = ["id", "name", "service", "settings", "secrets"];

/// The settings and the connections they name, in one statement; with `also`, that connection
/// too. It is asked of the database that is written to: every copy of the application goes by a
/// change at once.
///
/// Inside a transaction of the caller's it stands in a savepoint, since on PostgreSQL a statement
/// that fails would take the caller's transaction with it.
///
/// Settings without a row fail: see [`LOST`].
pub(crate) async fn state(also: Option<i64>) -> laravel::Result<State> {
    let state = if db::in_transaction()? {
        db::transaction(async move |_| read(also).await).await?
    } else {
        read(also).await?
    };

    state.ok_or_else(|| laravel::Error::msg(LOST))
}

/// The same for a screen where somebody can write the settings anew: it opens without the row too.
pub(crate) async fn shown() -> laravel::Result<State> {
    Ok(read(None).await?.unwrap_or_else(State::lost))
}

/// Puts the settings' row back where there is none, and says whether there was none.
pub(crate) async fn put_back() -> laravel::Result<bool> {
    let written = db::table(SETTINGS)
        .insert_or_ignore(vec![values! { id: ROW, set_up: true }])
        .await?;

    Ok(written > 0)
}

/// Holds the settings' row until the caller's transaction ends, once nobody else does, and says whether there is one.
///
/// What is read before this may be old by the time it is written back. On MySQL and MariaDB that goes for what is read
/// after it too, where the transaction read anything before: they show it everything as it was then.
pub(crate) async fn hold() -> laravel::Result<bool> {
    let row: Option<i64> = settings_row().lock_for_update().value("id").await?;

    Ok(row.is_some())
}

/// The settings behind [`hold`]. Their row is put back where there was none, which is looked up before, with nothing held:
/// on MySQL and MariaDB two who ask to hold a row that isn't there keep each other from writing it.
pub(crate) async fn held(is_there: bool) -> laravel::Result<State> {
    if !is_there && put_back().await? {
        return Ok(State::lost());
    }
    if !hold().await? {
        return Err(laravel::Error::msg(LOST));
    }

    shown().await
}

async fn read(also: Option<i64>) -> laravel::Result<Option<State>> {
    let ours = |column: &str| col(format!("{SETTINGS}.{column}"));
    let theirs = |column: &str| col(format!("{CONNECTIONS}.{column}"));
    let named = db::any([
        theirs("id").eq(ours("main_id")),
        theirs("id").eq(ours("backup_id")),
        // No connection has the id 0.
        theirs("id").eq(also.unwrap_or(0)),
    ]);

    let rows: Vec<Read> = db::table(SETTINGS)
        .left_join(CONNECTIONS, named)
        .filter(ours("id").eq(ROW))
        .select(OURS.map(ours).into_iter().chain(THEIRS.map(theirs)).collect::<Vec<_>>())
        .use_write_connection()
        .get()
        .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };

    Ok(Some(State {
        choices: Choices {
            main: first.main_id,
            backup: first.backup_id,
            from_address: first.from_address.clone().unwrap_or_default(),
            from_name: first.from_name.clone().unwrap_or_default(),
            from_always: first.from_always,
            stopped: first.stopped,
            keeps_log: first.keeps_log,
            keeps_content: first.keeps_content,
            days: first.days,
            cleared_to: first.cleared_to,
            kept_after: first.kept_after,
        },
        is_set_up: first.set_up,
        owed: first.owed,
        is_lost: false,
        connections: rows
            .into_iter()
            .filter_map(|row| {
                Some(Connection {
                    id: row.id?,
                    name: row.name?,
                    service: row.service?,
                    settings: row.settings?,
                    secrets: row.secrets,
                })
            })
            .collect(),
    }))
}

fn rows() -> Builder {
    db::table(CONNECTIONS).use_write_connection()
}

/// The connections by their names: all of them, or `limit` after the first `offset`.
pub(crate) async fn connections(part: Option<(u64, u64)>) -> laravel::Result<Vec<Connection>> {
    let (offset, limit) = part.unwrap_or((0, MOST_CONNECTIONS));

    rows()
        .select(THEIRS)
        .order_by(col("name").asc())
        .order_by(col("id").asc())
        .offset(offset)
        .limit(limit)
        .get()
        .await
}

pub(crate) async fn connection(id: i64) -> laravel::Result<Option<Connection>> {
    rows().filter(col("id").eq(id)).select(THEIRS).first().await
}

pub(crate) async fn count() -> laravel::Result<u64> {
    rows().count().await
}

/// The names of some connections, by their ids. One that was deleted isn't among them.
pub(crate) async fn names(ids: impl Iterator<Item = i64>) -> laravel::Result<BTreeMap<i64, String>> {
    let ids: BTreeSet<i64> = ids.collect();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let named: Vec<Name> = rows()
        .filter(col("id").is_in(ids.into_iter().collect::<Vec<_>>()))
        .select(["id", "name"])
        .get()
        .await?;

    Ok(named.into_iter().map(|one| (one.id, one.name)).collect())
}

#[derive(db::FromRow)]
struct Name {
    id: i64,
    name: String,
}

/// Whether a connection other than `but` has this name, as the database compares names.
pub(crate) async fn is_named(name: &str, but: Option<i64>) -> laravel::Result<bool> {
    rows()
        .filter(col("name").eq(name))
        .filter(col("id").ne(but.unwrap_or(0)))
        .exists()
        .await
}

pub(crate) async fn add(name: &str, service: &str, stored: &Stored) -> laravel::Result<i64> {
    let at = now();

    rows()
        .insert_get_id(
            values! {
                name: name,
                service: service,
                settings: serde_json::to_string(&stored.settings)?,
                secrets: stored.secrets.as_deref(),
                created_at: at,
                updated_at: at,
            },
            "id",
        )
        .await
}

/// Changes the connection's name, and what was typed for it unless that is to stay.
pub(crate) async fn change(id: i64, name: &str, stored: Option<&Stored>) -> laravel::Result<()> {
    let row = rows().filter(col("id").eq(id));
    match stored {
        None => row.update(values! { name: name, updated_at: now() }).await?,
        Some(stored) => {
            row.update(values! {
                name: name,
                settings: serde_json::to_string(&stored.settings)?,
                secrets: stored.secrets.as_deref(),
                updated_at: now(),
            })
            .await?
        }
    };

    Ok(())
}

/// Deletes them, and says how many there were. The ids are those of one page of the list.
pub(crate) async fn delete(ids: &[i64]) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }

    rows().filter(col("id").is_in(ids.to_vec())).delete().await
}

/// Whether this package's tables were ever made. An application that was put online with the package
/// and hasn't run its migrations yet has nothing set up, which is something else than a database that
/// doesn't answer.
///
/// That the settings' table isn't seen doesn't tell: some databases show nobody a table they have no
/// right to. So a table that isn't seen was never made only when the application's own list of the
/// migrations that ran can be read, and this package's isn't in it.
pub(crate) async fn is_installed() -> laravel::Result<bool> {
    if db::default_connection()?.schema().has_table(SETTINGS).await? {
        return Ok(true);
    }

    db::table("migrations")
        .filter(col("migration").eq(MIGRATION))
        .use_write_connection()
        .exists()
        .await
}

/// The first of this package's migrations, by its name in the application's list.
const MIGRATION: &str = "2026_12_25_000000_create_mailer_tables";

/// The same as [`state`], or `None` when nothing can be set up yet, because the tables aren't there: the
/// application's mail goes as it went before. Any other failure is one. To hand the mail to the
/// application's own mailer then could write a sign-in code into the log.
pub(crate) async fn settled(also: Option<i64>) -> laravel::Result<Option<State>> {
    let failed = match state(also).await {
        Ok(state) => return Ok(Some(state)),
        Err(error) => error,
    };
    let looked = if db::in_transaction()? {
        db::transaction(async |_| is_installed().await).await
    } else {
        is_installed().await
    };

    match looked {
        Ok(false) => Ok(None),
        Ok(true) | Err(_) => Err(failed),
    }
}

/// The same inside the transaction of whoever sends, on their connection. Whoever holds one of the tables, a
/// migration, say, would hold that transaction too, with all it holds itself. So the tables are asked for with a
/// limit that the server keeps: a statement that is only waited for no longer goes on there.
pub(crate) async fn settled_here(also: Option<i64>) -> laravel::Result<Option<State>> {
    let failed = match db::transaction(async |tx| {
        // Once they were read in this transaction, nobody can take them for themselves before it ends.
        let asks: &[&'static str] = match tx.driver() {
            Driver::Sqlite => &[],
            Driver::Postgres => &["lock table mailer_settings, mailer_connections in access share mode nowait"],
            Driver::MySql => &[
                "select /*+ MAX_EXECUTION_TIME(1000) */ id from mailer_settings limit 1",
                "select /*+ MAX_EXECUTION_TIME(1000) */ id from mailer_connections limit 1",
            ],
            Driver::MariaDb => &[
                "set statement max_statement_time=1 for select id from mailer_settings limit 1",
                "set statement max_statement_time=1 for select id from mailer_connections limit 1",
            ],
        };
        for ask in asks {
            tx.query(*ask).unprepared().await?;
        }
        state(also).await
    })
    .await
    {
        Ok(state) => return Ok(Some(state)),
        Err(error) => error,
    };

    match db::transaction(async |_| is_installed().await).await {
        Ok(false) => Ok(None),
        Ok(true) | Err(_) => Err(failed),
    }
}

pub(crate) fn settings_row() -> Builder {
    db::table(SETTINGS).filter(col("id").eq(ROW)).use_write_connection()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_migration_is_called_as_it_is_looked_for() {
        let file = format!("{}/database/migrations/{MIGRATION}.rs", env!("CARGO_MANIFEST_DIR"));
        assert!(std::path::Path::new(&file).exists(), "{file}");
    }
}
