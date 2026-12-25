//! The application's own mailer, while no connection is chosen.
//!
//! Adding the package changes nothing: until a manager chooses a connection, a mail goes where it
//! went before. A mail the framework has handed to one mailer can't be handed on to another, so
//! the framework's plain ones are done here, with the same mail: the log, Resend, and a failover
//! by its members. Any other is given a mail made anew from this one, which has another id.

use std::pin::Pin;
use std::time::Duration;

use laravel::config::mail::{MailerConfig as Definition, Resend};
use laravel::mail::resend::{Template, Topic};
use laravel::mail::{self, Address, Email, Message, SentMessage};
use otwdesign_admin::mail::Private;

use crate::config;
use crate::engine::Unsent;
use crate::letter::Letter;
use crate::names::MAILER;
use crate::service::Failure;
use crate::services::resend;

/// What the framework writes its mails into the log under.
const LOG: &str = "laravel::mail";

pub(crate) async fn send(email: &Email) -> laravel::Result<SentMessage> {
    let Some(own) = config::own() else {
        return Err(laravel::Error::msg(
            "no connection is chosen in the admin's mail settings, and the application names no mailer behind them \
             (MAIL_MAILER is `connections`), so the mail wasn't sent",
        ));
    };

    through(&own, email).await
}

/// On the heap, since a failover has members.
fn through<'a>(
    name: &'a str,
    email: &'a Email,
) -> Pin<Box<dyn Future<Output = laravel::Result<SentMessage>> + Send + 'a>> {
    Box::pin(async move {
        let definition = laravel::config().mail.mailers.get(name).cloned();
        match definition {
            None => Err(laravel::Error::msg(format!(
                "the application's own mailer `{name}` isn't configured, so the mail wasn't sent"
            ))),
            Some(Definition::Log) => {
                write_into_log(email);
                Ok(SentMessage::default())
            }
            Some(Definition::Resend(settings)) => by_resend(name, &settings, email).await,
            Some(Definition::Failover(failover)) => {
                let mut last = None;
                for member in &failover.mailers {
                    match through(member, email).await {
                        Ok(sent) => return Ok(sent),
                        Err(error) => {
                            tracing::warn!(
                                target: LOG,
                                failover = name,
                                mailer = member.as_str(),
                                error = %error,
                                "Mailer failed, trying the next one"
                            );
                            last = Some(error);
                        }
                    }
                }
                Err(last.unwrap_or_else(|| laravel::Error::msg(format!("the failover mailer `{name}` has no mailers"))))
            }
            // It would come round to here again.
            Some(Definition::Custom(custom)) if custom.driver.eq_ignore_ascii_case(MAILER) => Err(laravel::Error::msg(
                format!("the application's own mailer `{name}` is the connections themselves, of which none is chosen"),
            )),
            Some(_) => anew(name, email).await,
        }
    })
}

/// What the framework's own `log` mailer writes.
fn write_into_log(email: &Email) {
    let written = |addresses: &[Address]| addresses.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    tracing::info!(
        target: LOG,
        id = email.id(),
        from = %email.from(),
        to = written(email.to()),
        cc = written(email.cc()),
        bcc = written(email.bcc()),
        subject = email.subject(),
        attachments = email.attachments().len(),
        text = email.text(),
        "Mail logged",
    );
    if let Some(html) = email.html() {
        tracing::debug!(target: LOG, id = email.id(), html, "Mail logged HTML");
    }
}

/// The application's own Resend account, by its configuration: with the mail's own id, so that one
/// tried again is sent once.
async fn by_resend(name: &str, settings: &Resend, email: &Email) -> laravel::Result<SentMessage> {
    if settings.key.is_empty() {
        return Err(laravel::Error::msg(
            "the Resend mailer has no API key; set `RESEND_API_KEY`, or choose a connection in the admin's mail settings",
        ));
    }
    let letter = Letter::new(email, email.from().clone());
    let patience = Duration::try_from(settings.timeout).unwrap_or(Duration::from_secs(10));
    let sent = match tokio::time::timeout(patience, resend::send(&settings.endpoint, &settings.key, &letter)).await {
        Ok(sent) => sent,
        Err(_) => Err(Failure::not_known(
            "Resend didn't answer in time, so the mail may have gone.",
        )),
    };

    sent.map_err(|failure| Unsent::of(vec![(name.to_owned(), failure)]))
}

/// The same mail once more, for a mailer that takes only what the framework hands it.
async fn anew(name: &str, email: &Email) -> laravel::Result<SentMessage> {
    let mut message = Message::new()
        .from(email.from().clone())
        .reply_to(email.reply_to().to_vec())
        .subject(email.subject());
    if let Some(html) = email.html() {
        message = message.html(html.to_owned());
    }
    if let Some(text) = email.text() {
        message = message.text(text.to_owned());
    }
    for attachment in email.attachments() {
        message = match attachment.content_id() {
            Some(id) => message.embed(id, attachment.clone()),
            None => message.attach(attachment.clone()),
        };
    }
    for (header, value) in email.headers() {
        message = message.header(header, value);
    }
    for (tag, value) in email.tags() {
        message = message.tag(tag, value);
    }
    // The options that are known here. Another package's can't be read without its type.
    if Private::marks(email) {
        message = message.with(Private);
    }
    if let Some(template) = email.option::<Template>()? {
        message = message.with(template);
    }
    if let Some(topic) = email.option::<Topic>()? {
        message = message.with(topic);
    }

    mail::mailer(name)
        .to(email.to().to_vec())
        .cc(email.cc().to_vec())
        .bcc(email.bcc().to_vec())
        .send(message)
        .await
}
