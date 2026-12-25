//! A host application for the tests: its own users table, the admin, this package, a mailer of its
//! own that keeps what it is given, and an email service of its own that does what it is told.
#![allow(dead_code)]

pub mod post_office;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
use otwdesign_mailer::{Failure, Letter, RegistersMailer, Service, Settings};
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
    otwdesign_admin::install().await?;
    let account = create!(Account {
        name: name,
        email: format!("{}@example.test", name.to_lowercase()),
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

#[derive(Default)]
pub struct Outside {
    pub arrived: Vec<Arrived>,
    pub own: Mood,
    /// How each loft's pigeons fly.
    pub lofts: BTreeMap<String, Mood>,
    /// What happens while a pigeon is out, once.
    pub meanwhile: Option<Meanwhile>,
    /// How many times something was asked to send.
    pub asked: usize,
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
struct Own(World);

impl Transport for Own {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        let mood = {
            let mut state = self.0.state();
            state.asked += 1;
            state.own
        };
        if mood != Mood::Well {
            return Err(laravel::Error::msg("the application's own mailer failed"));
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
            private: otwdesign_admin::mail::Private::marks(email),
        });

        Ok(SentMessage::new("own-1"))
    }
}

/// An email service that another package adds.
pub struct Pigeons(pub World);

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
            Field::password("whistle", "Whistle"),
        ]
    }

    fn free(&self) -> &[&str] {
        &["note"]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        let loft = settings.get("loft").to_owned();
        assert_eq!(
            settings.get("whistle"),
            format!("whistle of {loft}"),
            "the secret is this loft's"
        );
        let (mood, meanwhile) = {
            let mut state = self.0.state();
            state.asked += 1;
            (
                state.lofts.get(&loft).copied().unwrap_or_default(),
                state.meanwhile.take(),
            )
        };
        if let Some(meanwhile) = meanwhile {
            meanwhile().await.expect("what happens meanwhile works");
        }
        match mood {
            Mood::Well => {}
            Mood::Refuses => {
                return Err(
                    Failure::refused("The pigeons refused the mail (feather 5).").said(format!(
                        "not {}, says {}",
                        letter.subject(),
                        settings.get("whistle")
                    )),
                );
            }
            Mood::Later => return Err(Failure::not_now("The pigeons are asleep.")),
            Mood::Unsure => return Err(Failure::not_known("The pigeon didn't come back.")),
            Mood::Hangs => std::future::pending().await,
            Mood::Panics => panic!("a cat with {}", settings.get("whistle")),
        }
        let bare = |addresses: &[laravel::mail::Address]| addresses.iter().map(|one| one.email().to_owned()).collect();
        let files = letter.files().await?;
        self.0.state().arrived.push(Arrived {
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
pub fn without(world: &World) -> ApplicationBuilder {
    let (connection, url) = database();
    let world = world.clone();

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", &connection)
        .with_env("DATABASE_URL", &url)
        .with_env("ADMIN_NAME", "Acme")
        .with_env("MAIL_MAILER", "own")
        .with_env("MAIL_FROM_ADDRESS", "site@example.test")
        .with_env("MAIL_FROM_NAME", "The site")
        .with_env("QUEUE_CONNECTION", "sync")
        .with_config(|config, _| {
            config.mail.add_mailer("own", MailerConfig::custom("own"));
        })
        .with_migrations(migrations())
        .refresh_database()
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

/// The same with this package, and pigeons beside its own services.
pub fn with(world: &World) -> ApplicationBuilder {
    let pigeons = world.clone();

    without(world)
        .with_providers(|providers| {
            providers.add(otwdesign_mailer::service_provider::<Account>());
        })
        .with_services(move |app| {
            app.mailer().service(Pigeons(pigeons.clone()));
        })
}

/// The same, with the mail server `office` named as the application's own.
pub fn with_office(world: &World, office: &PostOffice) -> ApplicationBuilder {
    with(world)
        .with_env("MAILER_HOSTS_INSIDE", format!("localhost:{}", office.port))
        .with_env("MAILER_CA_FILE", office.authority.display().to_string())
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
    let mut settings =
        json!({ "host": "localhost", "port": office.port.to_string(), "encryption": "none", "user": "" });
    for (key, value) in more.as_object().unwrap() {
        settings[key] = value.clone();
    }

    connection("Office", "smtp", settings, json!({ "password": password })).await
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
