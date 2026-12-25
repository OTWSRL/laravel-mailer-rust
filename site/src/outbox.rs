//! Where this example's mails go: a file, a line of JSON each. A site has a mail service instead.
//! The file has the mails in it, so it is for a machine nobody else uses.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use laravel::mail::{Email, SentMessage, Transport};
use serde_json::{Value, json};

/// The mailer's name: MAIL_MAILER=outbox.
pub const MAILER: &str = "outbox";

/// The file, in the application's own folder.
fn file() -> PathBuf {
    laravel::config().app.base_path.join("storage/app/outbox.jsonl")
}

/// Writes a line at the end of the file.
///
/// # Errors
///
/// Fails when the file can't be written.
pub fn write(line: &Value) -> laravel::Result<()> {
    let mut outbox = OpenOptions::new().create(true).append(true).open(file())?;
    // One write for a line, so that two at a time don't run into each other.
    outbox.write_all(format!("{line}\n").as_bytes())?;

    Ok(())
}

/// The mailer the application had before the package was added.
pub struct Outbox;

impl Transport for Outbox {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        for to in email.to() {
            write(&json!({
                "by": MAILER,
                "to": to.email(),
                "from": email.from().to_string(),
                "subject": email.subject(),
                "text": email.text(),
            }))?;
        }

        Ok(SentMessage::new("outbox"))
    }
}
