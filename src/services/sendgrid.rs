//! SendGrid, by its HTTP API.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::mail::{Address, SentMessage};
use otwdesign_admin::Field;
use serde_json::{Map, Value, json};

use super::{apart, headers_of, key_field};
use crate::http;
use crate::letter::Letter;
use crate::service::{Failure, Service, Settings};

const LABEL: &str = "SendGrid";

pub(super) struct SendGrid;

impl Service for SendGrid {
    fn id(&self) -> &str {
        "sendgrid"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            key_field(
                "key",
                "API key",
                "In your SendGrid account: Settings, then API Keys. The key needs Mail Send and nothing more.",
            ),
            Field::select("region", "Region", [("global", "Global"), ("eu", "European Union")])
                .required()
                .initial("global")
                .help("European Union is for an account's EU subuser, whose keys work there only."),
        ]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        letter.says_when();
        let host = if settings.get("region") == "eu" {
            "https://api.eu.sendgrid.com"
        } else {
            "https://api.sendgrid.com"
        };
        let request = http::client()
            .post(format!("{host}/v3/mail/send"))
            .token(settings.get("key"))
            .json(body(letter).await?);
        letter.handing_over();
        let answer = http::ask(LABEL, request).await?;
        // Its answer to a yes is empty, and the id stands beside it.
        let id = answer.header("x-message-id").map(ToOwned::to_owned);
        answer.accepted(words)?;

        Ok(id.map_or_else(SentMessage::default, SentMessage::new))
    }
}

/// `{"errors": [{"message": ".."}, ..]}`
fn words(said: &Value) -> Option<String> {
    let errors = said.get("errors")?.as_array()?;
    let words: Vec<&str> = errors
        .iter()
        .filter_map(|error| error.get("message")?.as_str())
        .collect();

    (!words.is_empty()).then(|| words.join(" "))
}

async fn body(letter: &Letter<'_>) -> Result<Value, Failure> {
    let addresses = |addresses: &[Address]| -> Value { addresses.iter().map(apart).collect() };
    let mut people = Map::new();
    people.insert("to".to_owned(), addresses(letter.to()));
    for (key, list) in [("cc", letter.cc()), ("bcc", letter.bcc())] {
        if !list.is_empty() {
            people.insert(key.to_owned(), addresses(list));
        }
    }
    // The plain text has to come first, and neither may be empty.
    let mut content = Vec::new();
    for (kind, text) in [("text/plain", letter.text()), ("text/html", letter.html())] {
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            content.push(json!({ "type": kind, "value": text }));
        }
    }

    let mut body = Map::new();
    body.insert("personalizations".to_owned(), json!([people]));
    body.insert("from".to_owned(), apart(letter.from()));
    body.insert("subject".to_owned(), letter.subject().into());
    body.insert("content".to_owned(), content.into());
    if !letter.reply_to().is_empty() {
        body.insert("reply_to_list".to_owned(), addresses(letter.reply_to()));
    }
    if let Some(headers) = headers_of(letter) {
        body.insert("headers".to_owned(), headers);
    }
    let files = letter.files().await?;
    if !files.is_empty() {
        let files = files.iter().map(|file| {
            let mut entry = json!({
                "filename": file.name(),
                "type": file.mime_type(),
                "content": STANDARD.encode(file.data()),
                "disposition": "attachment",
            });
            if let Some(id) = file.content_id() {
                entry["disposition"] = "inline".into();
                entry["content_id"] = id.into();
            }
            entry
        });
        body.insert("attachments".to_owned(), files.collect());
    }

    Ok(body.into())
}
