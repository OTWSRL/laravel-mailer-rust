//! The application's own mailer, while no connection is chosen.
//!
//! Adding the package changes nothing: until a manager chooses a connection, a mail goes where it
//! went before. The framework sends it, by the mailer the application set up and by whatever driver
//! stands behind that mailer's name: an application may have put its own in the place of the
//! framework's, and nothing here can tell. A mail the framework has handed to one mailer can't be
//! handed on to another, so it is given one made anew from this one, which has another id.

use laravel::mail::{self, Email, Message, SentMessage};

use crate::config::{self, Behind};
use crate::service::Mailer;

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

    HANDED_ON.scope((), anew(own, email)).await
}

/// What `email` says, for a mail that is made anew, with what packages told its mailer about it. `None` when one of
/// these isn't known.
pub(crate) async fn once_more(mailer: &Mailer, email: &Email) -> laravel::Result<Option<Message>> {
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

    Ok(mailer.options().put_on(message, email).await)
}

/// The same mail once more, for a mailer that takes only what the framework hands it.
async fn anew(own: Behind, email: &Email) -> laravel::Result<SentMessage> {
    let mailer = laravel::resolve::<Mailer>().await?;
    let Some(message) = once_more(&mailer, email).await? else {
        return Err(laravel::Error::msg(format!(
            "the mail carries what a package told its mailer about it (a transport option), and none that this one can \
             hand on to the application's own mailer `{}`, so it wasn't sent. Name the option with \
             `app.mailer().carries::<TheOption>()`",
            own.called
        )));
    };

    let sent = mail::mailer(own.name.clone())
        .to(email.to().to_vec())
        .cc(email.cc().to_vec())
        .bcc(email.bcc().to_vec())
        .send(message)
        .await;

    sent.map_err(|error| {
        if own.name == own.called || !format!("{error:#}").contains(&own.name) {
            return error;
        }

        error.context(format!(
            "the application's own mailer `{}` goes by the name `{}` while the connections stand in front of it. When \
             its driver asks for the mailer's name, set MAILER_KEEPS_NAME=true",
            own.called, own.name
        ))
    })
}
