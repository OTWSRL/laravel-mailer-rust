//! Brevo, by its HTTP API.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::mail::SentMessage;
use otwdesign_admin::Field;
use serde_json::{Map, Value, json};

use super::{apart, headers_of, key_field};
use crate::http::{self, text_of};
use crate::letter::Letter;
use crate::service::{Failure, Service, Settings};

const LABEL: &str = "Brevo";

pub(super) struct Brevo;

impl Service for Brevo {
    fn id(&self) -> &str {
        "brevo"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![key_field(
            "key",
            "API key",
            "In your Brevo account: SMTP & API, then API Keys. Not the SMTP key. A picture shown inside a mail's text \
             goes as a file beside it: Brevo takes no other kind.",
        )]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        letter.says_when();
        let request = http::client()
            .post("https://api.brevo.com/v3/smtp/email")
            .accept_json()
            .header("api-key", settings.get("key"))
            .json(body(letter).await?);
        letter.handing_over();
        let answer = http::ask(LABEL, request)
            .await?
            .accepted(|said| text_of(said, "message"))?;

        Ok(text_of(&answer, "messageId").map_or_else(SentMessage::default, SentMessage::new))
    }
}

async fn body(letter: &Letter<'_>) -> Result<Value, Failure> {
    let mut body = Map::new();
    body.insert("sender".to_owned(), apart(letter.from()));
    for (key, addresses) in [("to", letter.to()), ("cc", letter.cc()), ("bcc", letter.bcc())] {
        if !addresses.is_empty() {
            body.insert(key.to_owned(), addresses.iter().map(apart).collect());
        }
    }
    // It takes one address for answers.
    if let Some(first) = letter.reply_to().first() {
        body.insert("replyTo".to_owned(), apart(first));
    }
    body.insert("subject".to_owned(), letter.subject().into());
    if let Some(html) = letter.html() {
        body.insert("htmlContent".to_owned(), html.into());
    }
    if let Some(text) = letter.text() {
        body.insert("textContent".to_owned(), text.into());
    }
    if let Some(headers) = headers_of(letter) {
        body.insert("headers".to_owned(), headers);
    }
    let files = letter.files().await?;
    if !files.is_empty() {
        let files = files
            .iter()
            .map(|file| json!({ "name": file.name(), "content": STANDARD.encode(file.data()) }));
        body.insert("attachment".to_owned(), files.collect());
    }

    Ok(body.into())
}
