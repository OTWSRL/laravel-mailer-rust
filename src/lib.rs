//! Email for the WordPress-style admin panel for Laravel Rust: the application's mail through an
//! SMTP server or an email service that is set up in the admin, a backup for when it fails, a log
//! of what was sent, and a test email.
//!
//! Add the provider after the admin's own in `src/app.rs`, naming the application's user type:
//!
//! ```ignore
//! .with_providers(|providers| {
//!     providers.add(otwdesign_admin::service_provider::<User>());
//!     providers.add(otwdesign_mailer::service_provider::<User>());
//! })
//! ```
//!
//! Nothing changes until somebody chooses a connection under Email → Settings. From then on every
//! mail the application sends with `laravel::mail` goes through it, in every copy of the
//! application and in every worker, and no code of the application says so.
//!
//! Another email service is a [`Service`] that an application or another package adds with
//! [`Mailer::service`].

mod check;
mod config;
mod console;
mod engine;
mod gate;
pub mod host;
pub mod http;
mod letter;
mod log;
mod names;
mod notice;
mod options;
mod own;
mod presses;
mod quiet;
mod readers;
mod rest;
mod room;
mod screens;
mod secret;
mod service;
mod services;
mod sight;
mod store;
mod sweep;
mod token;
mod when;
mod whom;
mod words;
mod work;

use std::fmt;
use std::marker::PhantomData;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use otwdesign_admin::{AdminUser, RegistersAdmin};

pub use config::{MailerConfig, take_over};
pub use letter::{File, Letter};
pub use names::{MAILER, MANAGE_MAIL, READ_MAIL_LOG};
pub use options::Reads;
pub use service::{End, Failure, Mailer, Problem, RegistersMailer, Service, Settings};

laravel::db::migrations!(fn migrations = "database/migrations");

/// The package's service provider, for an application whose users are `U`.
pub struct MailerServiceProvider<U> {
    user: PhantomData<fn() -> U>,
}

impl<U> fmt::Debug for MailerServiceProvider<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MailerServiceProvider")
    }
}

/// The package's service provider, for an application whose users are `U`: the same type the
/// admin's provider is given.
#[must_use]
pub fn service_provider<U: AdminUser>() -> MailerServiceProvider<U> {
    MailerServiceProvider { user: PhantomData }
}

impl<U: AdminUser> ServiceProvider for MailerServiceProvider<U> {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
        take_over(config);
    }

    fn register(&self, app: &mut Registrar) {
        quiet::listen();
        app.migrations().add(migrations());
        services::add_to(app.mailer());
        app.mailer().look_with(|| Box::pin(notice::look::<U>()));
        app.mail().extend(MAILER, async |_, _| Ok(engine::Connections));
        let admin = app.admin();
        admin.mail_driver(MAILER, check::Reaches);
        admin.capability(MANAGE_MAIL, "Manage email");
        admin.capability(READ_MAIL_LOG, "Read the email log");
        screens::add_to::<U>(admin);
        app.commands()
            .add::<console::Status>()
            .add::<console::Own<U>>()
            .add::<console::Clean>()
            .add::<console::Forget>();
        // At an hour of its own, for a site whose other work begins on the hour.
        app.schedule().command("mailer:clean").daily_at("03:17");
        app.events().listen_at_dispatch(sweep::goes_with::<U>);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        if let Some(problem) = config::problem(app.config()) {
            return Err(laravel::Error::msg(format!("email: {problem}")));
        }
        if let Some(problem) = app.resolve::<Mailer>().await?.problem() {
            return Err(laravel::Error::msg(format!("email: {problem}")));
        }
        if config::is_left_out(app.config()) {
            tracing::warn!(
                "Email: this application writes its own mail configuration, so the connections set up in the admin \
                 aren't used. Call `otwdesign_mailer::take_over(config)` in `with_config`, or set \
                 MAILER_TAKE_OVER=false if that is meant"
            );
        } else if let Some(name) = config::passed_by(app.config()) {
            tracing::warn!(
                "Email: this application sets its mailer `{name}` up after this package took its place. An email in the \
                 queue that names it goes past the connections, and past \"Do not send any email\". Call \
                 `otwdesign_mailer::take_over(config)` in `with_config`, after the mailer"
            );
        }
        for name in config::unheard_of(app.config()) {
            tracing::warn!(
                "Email: MAILER_INSTEAD_OF names `{name}`, and the application has no mailer of that name. That is right \
                 for one that is gone, whose mails may still wait in the queue. If it is a slip, the mails of the one that \
                 was meant go past the connections, and past \"Do not send any email\""
            );
        }

        Ok(())
    }
}
