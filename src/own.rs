//! The application's own mailer, while no connection is chosen.
//!
//! Adding the package changes nothing: until a manager chooses a connection, a mail goes where it
//! went before. The framework sends it, by the mailer the application set up and by whatever driver
//! stands behind that mailer's name: an application may have put its own in the place of the
//! framework's, and nothing here can tell. A mail the framework has handed to one mailer can't be
//! handed on to another, so it is given one made anew from this one, which has another id.

use laravel::mail::resend::{Template, Topic};
use laravel::mail::{self, Email, Message, SentMessage};
use otwdesign_admin::mail::Private;

use crate::config;

tokio::task_local! {
    /// There while a mail is with the application's own mailer.
    static HANDED_ON: ();
}

pub(crate) async fn send(email: &Email) -> laravel::Result<SentMessage> {
    let Some(own) = config::own() else {
        return Err(laravel::Error::msg(
            "no connection is chosen in the admin's mail settings, and the application names no mailer behind them \
             (MAIL_MAILER is `connections`), so the mail wasn't sent",
        ));
    };
    // A failover that has `connections` among its members comes round to here again.
    if HANDED_ON.try_with(|()| ()).is_ok() {
        return Err(laravel::Error::msg(format!(
            "no connection is chosen in the admin's mail settings, and the application's own mailer `{}` is what \
             asked them, so they sent nothing",
            own.called
        )));
    }

    HANDED_ON.scope((), anew(&own.name, email)).await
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
