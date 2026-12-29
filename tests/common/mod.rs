//! A host application for the tests: its own users table, the admin, this package, a mailer of its
//! own that keeps what it is given, and an email service of its own that does what it is told.
#![allow(dead_code)]

pub mod post_office;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use laravel::auth::{Authenticatable, RememberToken};
use laravel::config::mail::MailerConfig;
use laravel::db::{self, col, values};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::mail::{Email, Message, SentMessage, Transport};
use laravel::model::{self, create, model};
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use otwdesign_admin::Field;
use otwdesign_admin::mail::{Awaited, Private};
use otwdesign_mailer::{Failure, Letter, Problem, RegistersMailer, Service, Settings};
use serde_json::{Value, json};
use spatie_permission::{HasRoles, PermissionRegistrar};

use post_office::PostOffice;

laravel::db::migrations!(fn migrations = "tests/migrations");

pub const PASSWORD: &str = "correct-horse-battery";

#[model(table = "accounts")]
#[derive(Authenticatable)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    /// The application's own mark, which neither the admin nor this package reads.
    pub staff: bool,
}

impl From<&Account> for laravel::mail::Address {
    fn from(account: &Account) -> Self {
        Self::new(&account.email).with_name(&account.name)
    }
}

otwdesign_admin::admin_user!(Account, new { staff: false });

/// An account with the role `role`, or with none when `role` is empty.
pub async fn account(name: &str, role: &str) -> laravel::Result<Account> {
    account_at(&format!("{}@example.test", name.to_lowercase()), name, role).await
}

/// Somebody whose address is `email`, as an application's own form took it.
pub async fn account_at(email: &str, name: &str, role: &str) -> laravel::Result<Account> {
    otwdesign_admin::install().await?;
    let account = create!(Account {
        name: name,
        email: email,
        password: PASSWORD,
        staff: false,
    })
    .await?;
    if !role.is_empty() {
        account.assign_role(role).await?;
    }

    Ok(account)
}

/// The id of the role `name`.
pub async fn role(name: &str) -> laravel::Result<String> {
    otwdesign_admin::install().await?;
    let registrar = laravel::resolve::<PermissionRegistrar>().await?;

    Ok(registrar.find_role(name, "web", None).await?.id.to_string())
}

// ── Everything outside the application ──────────────────────────────────────────────────────

/// How something that sends does it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Well,
    /// It will never take this mail.
    Refuses,
    /// It can't take it now.
    Later,
    /// It took it, and nobody knows whether it went.
    Unsure,
    /// It sends it on with the application's own mail.
    GoesRound,
    /// It took it for the others and not for the first, and says why with the mail's own words and its key.
    LeavesOut,
    /// It took it for the first two, or for as many as there is room for, and has too many then.
    Tires,
    /// It will never take this mail, and says so with the mail's own words.
    Quotes,
    /// It can't take it now, and says why in a few sentences.
    Explains,
    /// It takes a mail in a second, and turns away whoever comes when it has as many as it takes at once.
    Crowded,
    /// It has the mail at once and says so after thirteen seconds.
    Dawdles,
    /// It keeps its thread to itself for eight seconds.
    Blocks,
    /// It says no, with twenty million letters.
    Rambles,
    Hangs,
    Panics,
}

/// A mail that arrived.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arrived {
    /// `own`, or the loft of the pigeon that brought it.
    pub by: String,
    pub id: String,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub files: Vec<(String, usize)>,
    pub private: bool,
}

/// A mail with a code in it, as it goes out after the right password.
pub fn a_code() -> Message {
    note("Your code").with(Private).with(Awaited)
}

/// What a service says to a mail.
pub type Answer = fn(&Settings, &Letter<'_>) -> Result<SentMessage, Failure>;

#[derive(Default)]
pub struct Outside {
    pub arrived: Vec<Arrived>,
    pub own: Mood,
    /// How each loft's pigeons fly.
    pub lofts: BTreeMap<String, Mood>,
    /// How the pigeons judge what is typed for a connection.
    pub judging: Mood,
    /// What was typed for the last connection they judged: the note and the whistle.
    pub judged: (String, String),
    /// What happens while a pigeon is out, or while one judges, once.
    pub meanwhile: Option<Meanwhile>,
    /// How many times something was asked to send.
    pub asked: usize,
    /// How many mails a loft takes at once.
    pub room: Option<usize>,
    /// How many are out from a loft that is crowded, and the most there were.
    pub out: (usize, usize),
    /// What the pigeons say to a mail, instead of what they do otherwise.
    pub answer: Option<Answer>,
    /// A sender the pigeons carry nothing for.
    pub unwanted: Option<String>,
    /// How many they carry in a second, and how many they were given since when.
    pub in_a_second: Option<usize>,
    pub given: Option<(std::time::Instant, usize)>,
    /// Whether they break down when they are asked how many they carry at once.
    pub cant_count: bool,
    /// How many judge what was typed at the moment, and the most there were.
    pub judges: (usize, usize),
    /// Which version of the pigeons an application is made with.
    pub version: Version,
}

/// The versions of the pigeons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Version {
    #[default]
    First,
    /// The note says where the whistle goes.
    TellingNote,
    /// The loft doesn't say so any more.
    FreeLoft,
    /// They hear a bell.
    WithABell,
}

pub type Meanwhile = Box<dyn FnOnce() -> futures_util::future::BoxFuture<'static, laravel::Result<()>> + Send>;

#[derive(Clone, Default)]
pub struct World(Arc<Mutex<Outside>>);

impl World {
    pub fn state(&self) -> MutexGuard<'_, Outside> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What arrived since the last look.
    pub fn arrived(&self) -> Vec<Arrived> {
        std::mem::take(&mut self.state().arrived)
    }

    /// Who brought the mails that arrived since the last look.
    pub fn brought_by(&self) -> Vec<String> {
        self.arrived().into_iter().map(|one| one.by).collect()
    }

    pub fn loft(&self, name: &str, mood: Mood) {
        self.state().lofts.insert(name.to_owned(), mood);
    }

    /// How many times something was asked to send since the last look.
    pub fn asked(&self) -> usize {
        std::mem::take(&mut self.state().asked)
    }
}

/// The application's own mailer.
pub struct Own(pub World);

impl Transport for Own {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        let mood = {
            let mut state = self.0.state();
            state.asked += 1;
            state.own
        };
        match mood {
            Mood::Well => {}
            Mood::Hangs => std::future::pending().await,
            _ => return Err(laravel::Error::msg("the application's own mailer failed")),
        }
        let mut files = Vec::new();
        for file in email.attachments() {
            files.push((file.file_name().to_owned(), file.bytes().await?.len()));
        }
        let bare = |addresses: &[laravel::mail::Address]| addresses.iter().map(|one| one.email().to_owned()).collect();
        self.0.state().arrived.push(Arrived {
            by: "own".to_owned(),
            id: email.id().to_owned(),
            from: email.from().to_string(),
            to: bare(email.to()),
            cc: bare(email.cc()),
            bcc: bare(email.bcc()),
            subject: email.subject().to_owned(),
            text: email.text().unwrap_or_default().to_owned(),
            html: email.html().unwrap_or_default().to_owned(),
            files,
            private: Private::marks(email),
        });

        Ok(SentMessage::new("own-1"))
    }
}

/// An email service that another package adds.
pub struct Pigeons {
    world: World,
    version: Version,
}

impl Pigeons {
    fn of(world: &World) -> Self {
        Self {
            world: world.clone(),
            version: world.state().version,
        }
    }
}

/// More than a person reads.
const LONG_REASON: &str = "The pigeons are out. The pigeons are out. The pigeons are out. The pigeons are out. The pigeons \
                           are out. The pigeons are out. The pigeons are out. The pigeons are out. The pigeons are \
                           out. The pigeons are out. The pigeons are out. The pigeons are out. The pigeons are out. ";

impl Service for Pigeons {
    fn id(&self) -> &str {
        "pigeons"
    }

    fn label(&self) -> &str {
        "Pigeon post"
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            Field::text("loft", "Loft").required(),
            Field::text("note", "Note"),
            match self.version {
                Version::WithABell => Field::password("bell", "Bell").required(),
                _ => Field::password("whistle", "Whistle"),
            },
        ]
    }

    fn free(&self) -> &[&str] {
        match self.version {
            Version::TellingNote => &[],
            Version::FreeLoft => &["note", "loft"],
            Version::First | Version::WithABell => &["note"],
        }
    }

    fn at_once(&self, _: &Settings) -> usize {
        let state = self.world.state();
        assert!(!state.cant_count, "a pigeon that can't count");
        state.room.unwrap_or(10)
    }

    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Problem>> {
        let whistle = settings.get("whistle").to_owned();
        let (mood, meanwhile) = {
            let mut state = self.world.state();
            state.judged = (settings.get("note").to_owned(), whistle.clone());
            (state.judging, state.meanwhile.take())
        };
        if let Some(meanwhile) = meanwhile {
            meanwhile().await?;
        }
        match mood {
            Mood::Well if settings.get("loft") == "nowhere" => {
                Ok(Err(Problem::field("loft", "No pigeon knows that loft.")))
            }
            Mood::Well => Ok(Ok(())),
            Mood::Refuses | Mood::LeavesOut | Mood::GoesRound | Mood::Tires => {
                Ok(Err(Problem::form("The pigeons are on strike.")))
            }
            Mood::Quotes => Ok(Err(Problem::field(
                "whistle",
                format!("Nobody hears {whistle} up here."),
            ))),
            // A field nobody has.
            Mood::Unsure => Ok(Err(Problem::field("_form\"><script>", "What is this?"))),
            Mood::Rambles => Ok(Err(Problem::form("Coo ".repeat(5_000_000)))),
            Mood::Later | Mood::Explains => Err(laravel::Error::msg(format!("no judge for {whistle}"))),
            Mood::Hangs | Mood::Crowded | Mood::Dawdles => std::future::pending().await,
            Mood::Blocks => {
                {
                    let mut state = self.world.state();
                    state.judges.0 += 1;
                    state.judges.1 = state.judges.1.max(state.judges.0);
                }
                std::thread::sleep(Duration::from_secs(8));
                self.world.state().judges.0 -= 1;
                Ok(Ok(()))
            }
            Mood::Panics => panic!("a cat with {whistle}"),
        }
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        let loft = settings.get("loft").to_owned();
        self.world.state().asked += 1;
        assert_eq!(
            settings.get("whistle"),
            format!("whistle of {loft}"),
            "the secret is this loft's"
        );
        let (mood, meanwhile) = {
            let mut state = self.world.state();
            (
                state.lofts.get(&loft).copied().unwrap_or_default(),
                state.meanwhile.take(),
            )
        };
        if let Some(meanwhile) = meanwhile {
            meanwhile().await.expect("what happens meanwhile works");
        }
        if self.world.state().unwanted.as_deref() == Some(letter.from().email()) {
            return Err(Failure::not_now("The pigeons don't know this sender."));
        }
        {
            let mut state = self.world.state();
            if let Some(most) = state.in_a_second {
                let (since, given) = match state.given {
                    Some((since, given)) if since.elapsed() < Duration::from_secs(1) => (since, given + 1),
                    _ => (std::time::Instant::now(), 1),
                };
                state.given = Some((since, given));
                if given > most {
                    return Err(Failure::busy("The pigeons carried enough for this second."));
                }
            }
        }
        let answer = self.world.state().answer;
        if let Some(answer) = answer {
            return answer(settings, letter);
        }
        match mood {
            Mood::Well => {}
            Mood::GoesRound => {
                let sent = laravel::mail::to("ada@example.test").send(note("Round")).await;
                return sent.map_err(|_| Failure::not_now("The pigeons flew in a circle."));
            }
            Mood::LeavesOut => {
                let first = letter.to().first().expect("somebody to leave out");
                let said = format!("no loft for {}, says {}", letter.subject(), settings.get("whistle"));
                letter.left_out(first, &Failure::refused("no such loft").said(said));
                return Ok(SentMessage::new(format!(
                    "id-{}",
                    settings.get("whistle").to_uppercase()
                )));
            }
            Mood::Refuses => {
                return Err(Failure::refused("The pigeons refused the mail.")
                    .numbered("feather", 5)
                    .said(format!("not {}, says {}", letter.subject(), settings.get("whistle"))));
            }
            Mood::Tires => {
                letter.handing_over();
                let all: Vec<_> = letter.recipients().cloned().collect();
                let mut state = self.world.state();
                let (all, others) = all.split_at(state.room.unwrap_or(2).min(all.len()));
                let all: Vec<String> = all.iter().map(|one| one.email().to_owned()).collect();
                if !all.is_empty() {
                    state.arrived.push(Arrived {
                        by: loft,
                        to: all,
                        ..Arrived::default()
                    });
                }
                drop(state);
                letter.went_to_all_but(others);
                return Err(Failure::busy("The pigeons have too many letters."));
            }
            Mood::Quotes => {
                let said = format!("Pigeons that quote: “{}”.", letter.subject());

                return Err(Failure::refused("The pigeons quote.").said(said));
            }
            Mood::Explains => return Err(Failure::not_now(LONG_REASON)),
            Mood::Later => return Err(Failure::not_now("The pigeons are asleep.")),
            Mood::Rambles => return Err(Failure::refused("They coo.").said("Coo ".repeat(5_000_000))),
            Mood::Unsure => return Err(Failure::not_known("The pigeon didn't come back.")),
            Mood::Hangs => std::future::pending().await,
            Mood::Panics => panic!("a cat with {}", settings.get("whistle")),
            Mood::Crowded => {
                {
                    let mut state = self.world.state();
                    if state.out.0 >= state.room.unwrap_or(10) {
                        return Err(Failure::not_now("There is no pigeon left."));
                    }
                    state.out.0 += 1;
                    state.out.1 = state.out.1.max(state.out.0);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                self.world.state().out.0 -= 1;
            }
            Mood::Blocks => std::thread::sleep(Duration::from_secs(8)),
            Mood::Dawdles => {
                letter.handing_over();
                tokio::time::sleep(Duration::from_secs(13)).await;
            }
        }
        let bare = |addresses: &[laravel::mail::Address]| addresses.iter().map(|one| one.email().to_owned()).collect();
        let files = letter.files().await?;
        self.world.state().arrived.push(Arrived {
            by: loft,
            id: letter.id().to_owned(),
            from: letter.from().to_string(),
            to: bare(letter.to()),
            cc: bare(letter.cc()),
            bcc: bare(letter.bcc()),
            subject: letter.subject().to_owned(),
            text: letter.text().unwrap_or_default().to_owned(),
            html: letter.html().unwrap_or_default().to_owned(),
            files: files
                .iter()
                .map(|file| (file.name().to_owned(), file.data().len()))
                .collect(),
            private: false,
        });

        Ok(SentMessage::new(format!("pigeon-{}", letter.id())))
    }
}

// ── The application ─────────────────────────────────────────────────────────────────────────

/// The database the tests run on: SQLite in memory, or the server that `MAILER_TEST_DATABASE_URL`
/// names, such as `mysql://root@127.0.0.1:33991/mailer_tests`. On a server, the framework gives
/// each running test a copy of that database of its own.
pub fn database() -> (String, String) {
    match std::env::var("MAILER_TEST_DATABASE_URL") {
        Ok(url) if !url.is_empty() => {
            let connection = match url.split("://").next().unwrap_or_default() {
                "postgresql" => "postgres",
                scheme => scheme,
            };
            (connection.to_owned(), url)
        }
        _ => ("sqlite".to_owned(), "sqlite::memory:".to_owned()),
    }
}

/// A host whose own mailer gives its mails to `world`, with the admin and nothing of this package.
///
/// The framework runs all of it in one transaction that is undone in the end, so there is one
/// connection to the database and nothing happens at the same time. For that see [`apart`].
pub fn without(world: &World) -> ApplicationBuilder {
    let (_, url) = database();

    host(world, &url).refresh_database()
}

/// The same with this package, in a database called `name` that is this test's alone and that many
/// connections can use at once. It stays there afterwards, and is emptied when the test runs again.
pub async fn apart(world: &World, name: &str, build: impl Fn(ApplicationBuilder) -> ApplicationBuilder) -> Application {
    let app = another(world, name, build);
    app.command("migrate:fresh --force").await.assert_successful();

    app
}

/// Another copy of the application of [`apart`], beside it or after it.
pub fn another(world: &World, name: &str, build: impl Fn(ApplicationBuilder) -> ApplicationBuilder) -> Application {
    build(installed(host(world, &database_called(name)), world)).create()
}

/// The address of another database on the server the tests run on, or of another file.
pub fn database_called(name: &str) -> String {
    match database().1.rsplit_once('/') {
        Some((server, _)) => format!("{server}/mailer_{name}"),
        None => {
            let file = std::env::temp_dir().join(format!("mailer-{}-{name}.db", std::process::id()));

            format!("sqlite://{}?mode=rwc", file.display())
        }
    }
}

fn host(world: &World, url: &str) -> ApplicationBuilder {
    let (connection, _) = database();
    let world = world.clone();

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", &connection)
        .with_env("DATABASE_URL", url)
        .with_env("ADMIN_NAME", "Acme")
        .with_env("APP_NAME", "Acme Site")
        .with_env("MAIL_MAILER", "own")
        .with_env("MAIL_FROM_ADDRESS", "site@example.test")
        .with_env("MAIL_FROM_NAME", "The site")
        .with_env("QUEUE_CONNECTION", "sync")
        .with_config(|config, _| {
            config.mail.add_mailer("own", MailerConfig::custom("own"));
        })
        .with_migrations(migrations())
        .with_auth(|auth, _| {
            auth.session::<model::Users<Account>>();
        })
        .with_providers(|providers| {
            providers.add(otwdesign_admin::service_provider::<Account>());
        })
        .with_services(move |app| {
            app.mail().extend("own", move |_, _| {
                let world = world.clone();
                async move { Ok(Own(world)) }
            });
        })
}

/// The same, with that mailer of its own in the place of the framework's driver `driver`.
pub fn in_the_place_of(driver: &'static str, builder: ApplicationBuilder, world: &World) -> ApplicationBuilder {
    let world = world.clone();

    builder.with_services(move |app| {
        app.mail().extend(driver, move |_, _| {
            let world = world.clone();
            async move { Ok(Own(world)) }
        });
    })
}

/// The same with this package, and pigeons beside its own services.
pub fn with(world: &World) -> ApplicationBuilder {
    installed(without(world), world)
}

fn installed(builder: ApplicationBuilder, world: &World) -> ApplicationBuilder {
    let pigeons = world.clone();

    builder
        .with_providers(|providers| {
            providers.add(otwdesign_mailer::service_provider::<Account>());
        })
        .with_services(move |app| {
            app.mailer().service(Pigeons::of(&pigeons));
        })
}

/// The same, with the mail server `office` named as the application's own.
pub fn with_office(world: &World, office: &PostOffice) -> ApplicationBuilder {
    with(world)
        .with_env("MAILER_HOSTS_INSIDE", format!("localhost:{}", office.port))
        .with_env("MAILER_CA_FILE", office.authority.display().to_string())
}

/// The same with two, who speak without encryption.
pub fn with_offices(world: &World, [one, other]: [&PostOffice; 2]) -> ApplicationBuilder {
    let inside = format!("localhost:{},localhost:{}", one.port, other.port);

    with(world).with_env("MAILER_HOSTS_INSIDE", inside)
}

// ── What is set up ──────────────────────────────────────────────────────────────────────────

/// Stores a connection as the screen would, without its rules, and gives its id.
pub async fn connection(name: &str, service: &str, settings: Value, secrets: Value) -> laravel::Result<i64> {
    let mut bound = settings.clone();
    if service == "pigeons" {
        bound.as_object_mut().unwrap().remove("note");
    }
    let sealed = laravel::crypt::encrypt(json!({ "service": service, "bound": bound, "secrets": secrets }))?;
    let now = laravel::now().timestamp();

    db::table("mailer_connections")
        .insert_get_id(
            values! {
                name: name,
                service: service,
                settings: settings.to_string(),
                secrets: sealed,
                created_at: now,
                updated_at: now,
            },
            "id",
        )
        .await
}

/// A connection to the loft `loft`, called as it is.
pub async fn loft(loft: &str) -> laravel::Result<i64> {
    connection(
        loft,
        "pigeons",
        json!({ "loft": loft }),
        json!({ "whistle": format!("whistle of {loft}") }),
    )
    .await
}

/// A connection to the mail server `office` with `more` settings.
pub async fn smtp(office: &PostOffice, more: Value, password: &str) -> laravel::Result<i64> {
    smtp_called("Office", office, more, password).await
}

pub async fn smtp_called(name: &str, office: &PostOffice, more: Value, password: &str) -> laravel::Result<i64> {
    let mut settings =
        json!({ "host": "localhost", "port": office.port.to_string(), "encryption": "none", "user": "" });
    for (key, value) in more.as_object().unwrap() {
        settings[key] = value.clone();
    }

    connection(name, "smtp", settings, json!({ "password": password })).await
}

/// Stores the settings as the screen would, without its rules.
pub async fn settings(changes: laravel::db::Values) -> laravel::Result<()> {
    db::table("mailer_settings")
        .filter(col("id").eq(1))
        .update(changes)
        .await?;

    Ok(())
}

pub async fn choose(main: Option<i64>, backup: Option<i64>) -> laravel::Result<()> {
    settings(values! { main_id: main, backup_id: backup }).await
}

/// The entries of the log, the oldest first: status, tries, who to, the others, the subject and
/// what is said of the content.
pub async fn entries() -> laravel::Result<Vec<Entry>> {
    db::table("mailer_log").order_by(col("id").asc()).get().await
}

#[derive(Debug, Clone, laravel::db::FromRow)]
pub struct Entry {
    pub id: i64,
    pub mail: String,
    pub status: String,
    pub tries: i64,
    pub connection_id: Option<i64>,
    pub to_address: String,
    pub others: Option<String>,
    pub more: i64,
    pub subject: Option<String>,
    pub content: String,
    pub service_id: Option<String>,
    pub problem: Option<String>,
}

/// How many rows of `table` there are.
pub async fn rows(table: &'static str) -> laravel::Result<u64> {
    db::table(table).count().await
}

/// A mail with a subject and a text.
pub fn note(subject: &str) -> Message {
    Message::new().subject(subject).text(format!("The text of {subject}."))
}

/// Sends a [`note`] to Ada.
pub async fn send(subject: &str) -> laravel::Result<SentMessage> {
    laravel::mail::to("ada@example.test").send(note(subject)).await
}

/// A form as the page sends it.
fn form(password: &str, seen: Option<&str>, values: &[(&str, &str)]) -> Vec<(String, String)> {
    let quoted = |text: &str| serde_json::to_string(text).unwrap();
    let is_secret = |key: &str| ["pigeons_whistle", "smtp_password", "ses_secret"].contains(&key);

    values
        .iter()
        .map(|(key, value)| {
            let value = if is_secret(key) && !value.is_empty() {
                quoted(value)
            } else {
                (*value).to_owned()
            };
            (format!("values[{key}]"), value)
        })
        .chain((!password.is_empty()).then(|| ("password".to_owned(), quoted(password))))
        .chain(seen.map(|seen| ("seen".to_owned(), seen.to_owned())))
        .collect()
}

/// What a form was refused for.
pub fn said(response: &TestResponse) -> String {
    response.session("errors").map(ToString::to_string).unwrap_or_default()
}

/// A role that holds `capabilities` and what it takes to enter the admin.
pub async fn role_with(name: &str, capabilities: &[&'static str]) -> laravel::Result<()> {
    otwdesign_admin::install().await?;
    let registrar = laravel::resolve::<PermissionRegistrar>().await?;
    let role = registrar.find_or_create_role(name, "web", None).await?;

    registrar
        .role(&role)
        .await?
        .give_permissions_to(capabilities.iter().copied().chain(["access_admin"]))
        .await
}

/// Takes this package's migration out of the list of those that ran, as if it never had.
pub async fn forget_the_migration() -> laravel::Result<()> {
    db::table("migrations")
        .filter(col("migration").like("%create_mailer_tables"))
        .delete()
        .await?;

    Ok(())
}

/// Waits until the application's background work ended with what `done` waits for.
pub async fn until(mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..2000 {
        if done().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("it didn't happen in twenty seconds");
}

// ── The application's log ───────────────────────────────────────────────────────────────────

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps every line and every span of the whole program, whatever its level.
struct KeptLog;

struct Line<'a>(&'a mut String);

impl tracing::field::Visit for Line<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;

        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for KeptLog {
    // The statements of the database are a developer's to switch on, and the tests write a
    // password's cipher with them.
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        !metadata.target().contains("sql") && !metadata.target().contains("::db")
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut line = format!("{} ", attributes.metadata().target());
        attributes.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);

        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, record: &tracing::span::Record<'_>) {
        let mut line = String::new();
        record.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = format!("{} {} ", event.metadata().level(), event.metadata().target());
        event.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Listens to the application's log from here on, at every level.
pub fn keep_the_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::subscriber::set_global_default(KeptLog).expect("no other log is installed"));
}

/// The lines of the log that hold `what`. The tests of one file run beside each other and write
/// into one log, so look for what only one of them writes.
pub fn logged(what: &str) -> Vec<String> {
    let lines = LINES.lock().unwrap();

    lines.iter().filter(|line| line.contains(what)).cloned().collect()
}

// ── A browser ───────────────────────────────────────────────────────────────────────────────

/// A browser: it keeps the cookies it was sent.
pub struct Browser<'a> {
    app: &'a Application,
    seen: Vec<TestResponse>,
}

impl<'a> Browser<'a> {
    pub const fn new(app: &'a Application) -> Self {
        Self { app, seen: Vec::new() }
    }

    /// One that `account` signed in with.
    pub async fn of(app: &'a Application, account: &Account) -> Self {
        let mut browser = Self::new(app);
        let email = account.email.clone();
        browser
            .post("/admin/login", &[("email", email.as_str()), ("password", PASSWORD)])
            .await
            .assert_redirect();

        browser
    }

    pub fn cookies(&self, mut request: TestRequest) -> TestRequest {
        for response in &self.seen {
            request = request.with_cookies_from(response);
        }

        request
    }

    pub async fn send(&mut self, request: TestRequest) -> &TestResponse {
        let response = self.cookies(request).await;
        self.seen.push(response);

        self.last()
    }

    pub fn last(&self) -> &TestResponse {
        self.seen.last().expect("an answer")
    }

    pub async fn get(&mut self, path: &str) -> &TestResponse {
        self.send(self.app.get(path)).await
    }

    pub async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> &TestResponse {
        self.send(self.app.post(path).form(form.to_vec())).await
    }

    pub async fn put(&mut self, path: &str, form: &[(&str, &str)]) -> &TestResponse {
        self.send(self.app.put(path).form(form.to_vec())).await
    }

    /// Presses a button of the card at `path`, as the page does.
    pub async fn press(&mut self, path: &str, action: &str, values: Value) -> &TestResponse {
        self.send(self.app.post(path).json(json!({ "action": action, "values": values })))
            .await
    }

    /// Sends the form at `path` with the person's own password, as the page does: a new record's, or
    /// one that is there, with what it shows wherever `values` says nothing else.
    pub async fn save(&mut self, path: &str, password: &str, values: &[(&str, &str)]) -> &TestResponse {
        if path.ends_with("/new") {
            let request = self.app.post(path.trim_end_matches("/new"));

            return self.send(request.form(form(password, None, values))).await;
        }
        let page = self.page(path).await;
        let drawn = if page["props"]["seen"].is_null() {
            &page["props"]["options"]
        } else {
            &page["props"]
        };
        let shown = drawn["values"].as_object().expect("the form says what it holds");
        let whole: Vec<(&str, &str)> = shown
            .iter()
            .filter(|(key, _)| !values.iter().any(|(given, _)| given == key))
            .map(|(key, value)| (key.as_str(), value.as_str().unwrap_or_default()))
            .chain(values.iter().copied())
            .collect();
        let seen = drawn["seen"].as_str().expect("the form says what it showed");

        self.save_as_seen(path, password, seen, &whole).await
    }

    /// The same for a form that was drawn at another time.
    pub async fn save_as_seen(
        &mut self,
        path: &str,
        password: &str,
        seen: &str,
        values: &[(&str, &str)],
    ) -> &TestResponse {
        self.send(self.app.put(path).form(form(password, Some(seen), values)))
            .await
    }

    /// Runs an action on the rows `ids` of the list at `path`.
    pub async fn bulk(&mut self, path: &str, password: &str, action: &str, ids: &[i64]) -> &TestResponse {
        let mut sent = form(password, None, &[]);
        sent.push(("action".to_owned(), action.to_owned()));
        sent.extend(ids.iter().map(|id| ("ids[]".to_owned(), id.to_string())));

        self.send(self.app.post(format!("{path}/bulk")).form(sent)).await
    }

    /// The message at the top of the page at `path`.
    pub async fn notice(&mut self, path: &str) -> String {
        self.page(path).await["props"]["admin"]["notice"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// What the page says, as the Inertia client gets it.
    pub async fn page(&mut self, path: &str) -> Value {
        let first = self.app.get("/admin/login").await;
        first.assert_ok();
        let html = first.text();
        let start = html.find("\"version\":\"").expect("the page object carries a version") + 11;
        let end = html[start..].find('"').unwrap() + start;
        let version = html[start..end].replace("\\/", "/");
        let request = self
            .app
            .get(path)
            .header("x-inertia", "true")
            .header("x-inertia-version", &version);
        let response = self.send(request).await;
        response.assert_ok();

        response.json()
    }
}
