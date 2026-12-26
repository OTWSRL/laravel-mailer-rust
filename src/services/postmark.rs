//! Postmark, by its HTTP API.

use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::mail::SentMessage;
use otwdesign_admin::Field;
use serde_json::{Map, Value, json};

use super::{key_field, written};
use crate::http::{self, text_of};
use crate::letter::Letter;
use crate::service::{End, Failure, Service, Settings};
use crate::whom::mailbox;

const LABEL: &str = "Postmark";
/// The stream a new Postmark server sends single mails through.
const STREAM: &str = "outbound";

/// The numbers of a no that isn't about the mail: the service is being worked on, the sender isn't
/// confirmed, the account has no credit left, waits for its approval or may not send.
const NOT_THIS_MAIL: [u16; 6] = [100, 400, 401, 405, 412, 413];

pub(super) struct Postmark;

impl Service for Postmark {
    fn id(&self) -> &str {
        "postmark"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            key_field(
                "token",
                "Server API token",
                "In your Postmark account: open the server, then API Tokens.",
            ),
            Field::text("stream", "Message stream").max(100).initial(STREAM).help(
                "The stream for single mails, not one for newsletters. Empty means outbound, which every server has.",
            ),
        ]
    }

    /// Which stream of the server the token opens.
    fn free(&self) -> &[&str] {
        &["stream"]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        letter.says_when();
        let request = http::client()
            .post("https://api.postmarkapp.com/email")
            .accept_json()
            .header("X-Postmark-Server-Token", settings.get("token"))
            .json(body(settings.get("stream"), letter).await?);
        letter.handing_over();
        let answer = http::ask(LABEL, request).await?;
        let status = answer.status();
        // It says every no with one status, and which it is with a number in the answer.
        let mut code = 0;
        let said = answer.accepted(|said| {
            code = said["ErrorCode"]
                .as_u64()
                .and_then(|code| u16::try_from(code).ok())
                .unwrap_or_default();
            text_of(said, "Message")
        });
        let answer = match said {
            Err(failure) if failure.end() == End::Refused && NOT_THIS_MAIL.contains(&code) => {
                let words = failure.words().unwrap_or_default().to_owned();
                let why = "Postmark takes no mail from this account or this sender right now.";
                let failure = Failure::not_now(why).numbered("HTTP", status);

                return Err(failure.numbered("error", code).said(words));
            }
            said => said?,
        };
        // It takes a mail for those it delivers to, and names the others in a sentence.
        let words = text_of(&answer, "Message").unwrap_or_default();
        let words = words.split([' ', ',', ':']).map(|word| word.trim_end_matches('.'));
        let named: HashSet<String> = words.filter(|word| word.contains('@')).map(mailbox).collect();
        for address in letter.recipients() {
            if named.contains(&mailbox(address.email())) {
                // Its reader complained, or there is no such mailbox any more. The backup had better not go on.
                let why = "Postmark delivers nothing to this address, which it has marked as inactive.";
                letter.left_out(address, &Failure::refused(why));
            }
        }

        Ok(text_of(&answer, "MessageID").map_or_else(SentMessage::default, SentMessage::new))
    }
}

async fn body(stream: &str, letter: &Letter<'_>) -> Result<Value, Failure> {
    let mut body = Map::new();
    body.insert("From".to_owned(), letter.from().to_string().into());
    for (key, addresses) in [
        ("To", letter.to()),
        ("Cc", letter.cc()),
        ("Bcc", letter.bcc()),
        ("ReplyTo", letter.reply_to()),
    ] {
        if !addresses.is_empty() {
            body.insert(key.to_owned(), written(addresses).join(", ").into());
        }
    }
    body.insert("Subject".to_owned(), letter.subject().into());
    if let Some(html) = letter.html() {
        body.insert("HtmlBody".to_owned(), html.into());
    }
    if let Some(text) = letter.text() {
        body.insert("TextBody".to_owned(), text.into());
    }
    let stream = if stream.is_empty() { STREAM } else { stream };
    body.insert("MessageStream".to_owned(), stream.into());
    if !letter.headers().is_empty() {
        let headers = letter
            .headers()
            .iter()
            .map(|(name, value)| json!({ "Name": name, "Value": value }));
        body.insert("Headers".to_owned(), headers.collect());
    }
    let files = letter.files().await?;
    if !files.is_empty() {
        let files = files.iter().map(|file| {
            let mut entry = json!({
                "Name": file.name(),
                "ContentType": file.mime_type(),
                "Content": STANDARD.encode(file.data()),
            });
            if let Some(id) = file.content_id() {
                entry["ContentID"] = format!("cid:{id}").into();
            }
            entry
        });
        body.insert("Attachments".to_owned(), files.collect());
    }

    Ok(body.into())
}
