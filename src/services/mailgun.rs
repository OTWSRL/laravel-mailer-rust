//! Mailgun, by its HTTP API.

use laravel::http::client::Attachment;
use laravel::mail::SentMessage;
use otwdesign_admin::Field;

use super::{key_field, written};
use crate::host;
use crate::http::{self, text_of};
use crate::letter::Letter;
use crate::service::{Failure, Problem, Service, Settings};

const LABEL: &str = "Mailgun";

pub(super) struct Mailgun;

impl Service for Mailgun {
    fn id(&self) -> &str {
        "mailgun"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            key_field(
                "key",
                "API key",
                "In your Mailgun account: a sending key of the domain, under Domain settings. It can do nothing but \
                 send.",
            ),
            Field::text("domain", "Domain")
                .required()
                .max(253)
                .help("The sending domain as Mailgun lists it, such as mg.example.com."),
            Field::select("region", "Region", [("us", "United States"), ("eu", "European Union")])
                .required()
                .initial("us")
                .help("Where the domain was added. Mailgun's two regions know nothing of each other."),
        ]
    }

    /// The domain stands in the address that is asked.
    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Problem>> {
        Ok(if host::is_public_name(settings.get("domain")) {
            Ok(())
        } else {
            Err(Problem::field(
                "domain",
                "Enter the domain's name and nothing else, such as mg.example.com.",
            ))
        })
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        letter.says_when();
        let domain = settings.get("domain");
        if !host::is_public_name(domain) {
            return Err(Failure::not_now(
                "The domain of this connection can't be read. Type it again.",
            ));
        }
        let host = if settings.get("region") == "eu" {
            "https://api.eu.mailgun.net"
        } else {
            "https://api.mailgun.net"
        };
        let mut request = http::client()
            .post(format!("{host}/v3/{domain}/messages"))
            .basic_auth("api", settings.get("key"))
            .form(fields(letter));
        for file in letter.files().await? {
            // A picture inside the text is named by its file name.
            let (field, name) = match file.content_id() {
                Some(id) => ("inline", id),
                None => ("attachment", file.name()),
            };
            let attachment = Attachment::from_data(file.data().to_vec(), name).mime(file.mime_type());
            request = request.attach(field, attachment);
        }
        letter.handing_over();
        let answer = http::ask(LABEL, request)
            .await?
            .accepted(|said| text_of(said, "message"))?;

        Ok(text_of(&answer, "id").map_or_else(SentMessage::default, SentMessage::new))
    }
}

fn fields(letter: &Letter<'_>) -> Vec<(String, String)> {
    let mut fields = vec![("from".to_owned(), letter.from().to_string())];
    for (key, addresses) in [("to", letter.to()), ("cc", letter.cc()), ("bcc", letter.bcc())] {
        fields.extend(written(addresses).into_iter().map(|address| (key.to_owned(), address)));
    }
    if !letter.reply_to().is_empty() {
        fields.push(("h:Reply-To".to_owned(), written(letter.reply_to()).join(", ")));
    }
    fields.push(("subject".to_owned(), letter.subject().to_owned()));
    if let Some(html) = letter.html() {
        fields.push(("html".to_owned(), html.to_owned()));
    }
    if let Some(text) = letter.text() {
        fields.push(("text".to_owned(), text.to_owned()));
    }
    fields.extend(
        letter
            .headers()
            .iter()
            .map(|(name, value)| (format!("h:{name}"), value.clone())),
    );

    fields
}
