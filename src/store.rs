//! The connections and the settings as they are stored, and the one statement that reads them
//! with every mail.

use std::sync::Arc;

use laravel::db::{self, Builder, col};
use laravel::time::Timestamp;

use crate::secret::{self, Values};
use crate::service::{AnyService, Mailer, Settings};

pub(crate) const CONNECTIONS: &str = "mailer_connections";
pub(crate) const SETTINGS: &str = "mailer_settings";
/// The one row of the settings.
pub(crate) const ROW: i64 = 1;

pub(crate) fn now() -> Timestamp {
    laravel::now().timestamp()
}

/// What the settings' row says. By default: nothing is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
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
        }
    }
}

/// A connection as its row holds it.
#[derive(Clone, PartialEq, Eq)]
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

/// Why a connection can't be used as it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// No service of its name is part of the application any more.
    NoService,
    /// Its settings can't be read.
    Settings,
    /// Its passwords and keys can't be read, or were typed for other settings than these.
    Secrets,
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
        }
    }
}

impl Connection {
    /// The service, and everything that was typed for it.
    pub(crate) fn ready(&self, mailer: &Mailer) -> Result<(Arc<dyn AnyService>, Settings), Unusable> {
        let service = mailer.find(&self.service).ok_or(Unusable::NoService)?;
        let settings = self.settings().ok_or(Unusable::Settings)?;
        let secrets = secret::open(
            self.secrets.as_deref(),
            &self.service,
            &bound(service.as_ref(), &settings),
        )
        .ok_or(Unusable::Secrets)?;

        Ok((service, settings.into_iter().chain(secrets).collect()))
    }

    /// What was typed for it that is no secret.
    pub(crate) fn settings(&self) -> Option<Values> {
        serde_json::from_str(&self.settings).ok()
    }
}

/// The settings a connection's secrets were typed for: all but those that say nothing of where
/// the secrets go.
pub(crate) fn bound(service: &dyn AnyService, settings: &Values) -> Values {
    settings
        .iter()
        .filter(|(key, _)| !service.free().contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The settings, and the connections they name.
#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub(crate) choices: Choices,
    connections: Vec<Connection>,
}

impl State {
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
    id: Option<i64>,
    name: Option<String>,
    service: Option<String>,
    settings: Option<String>,
    secrets: Option<String>,
}

const OURS: [&str; 10] = [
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
];
const THEIRS: [&str; 5] = ["id", "name", "service", "settings", "secrets"];

/// The settings and the connections they name, in one statement; with `also`, that connection
/// too. It is asked of the database that is written to: every copy of the application goes by a
/// change at once.
///
/// Inside a transaction of the caller's it stands in a savepoint, since on PostgreSQL a statement
/// that fails would take the caller's transaction with it.
pub(crate) async fn state(also: Option<i64>) -> laravel::Result<State> {
    if db::in_transaction()? {
        return db::transaction(async move |_| read(also).await).await;
    }

    read(also).await
}

async fn read(also: Option<i64>) -> laravel::Result<State> {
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
        return Ok(State::default());
    };

    Ok(State {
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
        },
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
    })
}

/// Whether this package's tables are there at all. An application that was put online with the
/// package and hasn't run its migrations yet has nothing set up, which is something else than a
/// database that doesn't answer.
pub(crate) async fn is_installed() -> laravel::Result<bool> {
    db::default_connection()?.schema().has_table(SETTINGS).await
}

pub(crate) fn settings_row() -> Builder {
    db::table(SETTINGS).filter(col("id").eq(ROW)).use_write_connection()
}
