use laravel::config::mail::MailerConfig;
use laravel::foundation::ApplicationBuilder;
use laravel::mail::{self, Message};
use laravel::prelude::*;
use laravel::{Application, model};
use otwdesign_admin::RegistersAdmin;
use otwdesign_admin::mail::Private;
use otwdesign_mailer::RegistersMailer;

use crate::models::Account;
use crate::outbox::{self, Outbox};
use crate::postbox::Postbox;

laravel::db::migrations!(fn migrations = "database/migrations");

/// What the page for writing to the office sends.
#[laravel::input]
struct Written {
    name: String,
    message: String,
}

/// A mail with what a stranger typed: the application knows nothing of connections, and sends as it
/// always did.
async fn write_to_us(request: Request) -> laravel::Result<&'static str> {
    let written = request.parse::<Written>()?;
    let subject = format!("A message from {}", written.name.replace(char::is_control, " "));

    mail::to("office@example.test")
        .send(Message::new().subject(subject).text(written.message))
        .await?;

    Ok("Thank you. We'll write back.")
}

/// A mail nobody but its reader may see, which the application says of it.
async fn door_code() -> laravel::Result<&'static str> {
    mail::to("guest@example.test")
        .send(
            Message::new()
                .subject("The door's code is 4711")
                .text("Type 4711 at the door.")
                .with(Private),
        )
        .await?;

    Ok("The code is on its way.")
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_config(|config, _| {
            config
                .mail
                .add_mailer(outbox::MAILER, MailerConfig::custom(outbox::MAILER));
            // As the last: the mailer above was set up after the package took its place.
            otwdesign_mailer::take_over(config);
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<Account>>();
        })
        .with_providers(|providers| {
            providers.add(otwdesign_admin::service_provider::<Account>());
            providers.add(otwdesign_mailer::service_provider::<Account>());
        })
        .with_services(|app| {
            app.mail().extend(outbox::MAILER, async |_, _| Ok(Outbox));
            app.mailer().service(Postbox);
            // This application is a member of the package's workspace, so the lock file is one up.
            app.admin().packages(otwdesign_admin::packages!("../Cargo.lock"));
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", async || "The site's own home page.");
                route.post("/write-to-us", write_to_us);
                route.post("/door-code", door_code);
            });
            routing.health("/up");
        })
}
