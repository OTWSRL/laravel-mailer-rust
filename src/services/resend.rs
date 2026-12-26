//! Resend, by its HTTP API.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::mail::SentMessage;
use laravel::mail::resend::{Template, Topic};
use otwdesign_admin::Field;
use serde_json::{Map, Value, json};

use super::{headers_of, key_field, written};
use crate::http::{self, text_of};
use crate::letter::Letter;
use crate::options::Reads;
use crate::service::{Failure, Service, Settings};

const LABEL: &str = "Resend";
const ENDPOINT: &str = "https://api.resend.com";

pub(super) struct Resend;

impl Service for Resend {
    fn id(&self) -> &str {
        "resend"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![key_field("key", "API key", "In your Resend account, under API Keys.")]
    }

    fn fetches_files(&self) -> bool {
        true
    }

    fn reads(&self) -> Vec<Reads> {
        vec![Reads::option::<Template>(), Reads::option::<Topic>()]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        send(ENDPOINT, settings.get("key"), letter).await
    }
}

/// Sends `letter` with `key`. The application's own Resend mailer, which this package stands in
/// front of, goes this way too, to the address its configuration names.
pub(crate) async fn send(endpoint: &str, key: &str, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    letter.says_when();
    // The same mail tried again within a day is sent once.
    letter.goes_once();
    let request = http::client()
        .post(format!("{}/emails", endpoint.trim_end_matches('/')))
        .token(key)
        .header("Idempotency-Key", letter.id())
        .json(body(letter).await?);
    letter.handing_over();
    let answer = http::ask(LABEL, request)
        .await?
        .accepted(|said| text_of(said, "message"))?;

    Ok(text_of(&answer, "id").map_or_else(SentMessage::default, SentMessage::new))
}

async fn body(letter: &Letter<'_>) -> Result<Value, Failure> {
    let mut body = Map::new();
    body.insert("from".to_owned(), letter.from().to_string().into());
    body.insert("to".to_owned(), written(letter.to()).into());
    for (key, addresses) in [
        ("cc", letter.cc()),
        ("bcc", letter.bcc()),
        ("reply_to", letter.reply_to()),
    ] {
        if !addresses.is_empty() {
            body.insert(key.to_owned(), written(addresses).into());
        }
    }
    if !letter.subject().is_empty() {
        body.insert("subject".to_owned(), letter.subject().into());
    }
    if let Some(html) = letter.html() {
        body.insert("html".to_owned(), html.into());
    }
    if let Some(text) = letter.text() {
        body.insert("text".to_owned(), text.into());
    }
    if let Some(headers) = headers_of(letter) {
        body.insert("headers".to_owned(), headers);
    }
    if !letter.tags().is_empty() {
        let tags = letter
            .tags()
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }));
        body.insert("tags".to_owned(), tags.collect());
    }
    if !letter.attachments().is_empty() {
        let mut files = Vec::with_capacity(letter.attachments().len());
        for attachment in letter.attachments() {
            let mut entry = json!({
                "filename": attachment.file_name(),
                "content_type": attachment.mime_type(),
            });
            match attachment.url() {
                // Resend fetches it, as it does for the framework's own mailer: this server asks no
                // address that somebody else may have named.
                Some(url) => entry["path"] = url.into(),
                None => entry["content"] = STANDARD.encode(letter.read(attachment).await?).into(),
            }
            if let Some(id) = attachment.content_id() {
                entry["content_id"] = id.into();
            }
            files.push(entry);
        }
        body.insert("attachments".to_owned(), files.into());
    }
    if let Some(template) = letter.option::<Template>()? {
        if letter.html().is_some() || letter.text().is_some() {
            return Err(Failure::refused(
                "The mail names a Resend template, which is its whole text, and has a text of its own too.",
            ));
        }
        let template = serde_json::to_value(template)
            .map_err(|_| Failure::refused("The mail's Resend template can't be written out."))?;
        body.insert("template".to_owned(), template);
    }
    if let Some(topic) = letter.option::<Topic>()? {
        let topic = serde_json::to_value(topic)
            .map_err(|_| Failure::refused("The mail's Resend topic can't be written out."))?;
        body.insert("topic_id".to_owned(), topic["id"].clone());
    }

    Ok(body.into())
}
