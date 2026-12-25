//! A mail as a service is handed it.

use laravel::mail::{Address, Email, TransportOption};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as Written;
use tokio::sync::OnceCell;

use crate::service::Failure;

/// The most the files of one mail may weigh together, in bytes. The framework's own limit for a
/// mail it writes itself, which a service that is handed the files one by one is held to here.
const MOST_FILES: usize = 25 * 1024 * 1024;

/// One mail, as a [`Service`](crate::Service) sends it.
///
/// It is the framework's [`Email`] with the sender the mail settings may put in its place. Its
/// files are read once, however many connections are tried.
///
/// Printed for debugging it shows the mail's id and nothing else.
pub struct Letter<'a> {
    email: &'a Email,
    from: Address,
    files: OnceCell<Vec<File>>,
    mime: OnceCell<Vec<u8>>,
}

/// A file that goes with a mail, read and ready to be handed over.
pub struct File {
    name: String,
    mime_type: String,
    content_id: Option<String>,
    data: Vec<u8>,
}

impl File {
    /// The file's name, as the reader of the mail sees it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its type, such as `application/pdf`.
    #[must_use]
    pub fn mime_type(&self) -> &str {
        &self.mime_type
    }

    /// The name the mail's HTML shows it by (`cid:`), when it is a picture shown inside the text.
    #[must_use]
    pub fn content_id(&self) -> Option<&str> {
        self.content_id.as_deref()
    }

    /// Its bytes.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

impl std::fmt::Debug for File {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("File")
            .field("size", &self.data.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Letter<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Letter")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl<'a> Letter<'a> {
    pub(crate) fn new(email: &'a Email, from: Address) -> Self {
        Self {
            email,
            from,
            files: OnceCell::new(),
            mime: OnceCell::new(),
        }
    }

    /// The mail's own id. It is the same each time the queue tries this mail again, so a service
    /// that takes a key against sending twice is given this one.
    #[must_use]
    pub fn id(&self) -> &str {
        self.email.id()
    }

    /// Who it is from.
    #[must_use]
    pub const fn from(&self) -> &Address {
        &self.from
    }

    /// Where answers go. Empty when they go to the sender.
    #[must_use]
    pub fn reply_to(&self) -> &[Address] {
        self.email.reply_to()
    }

    /// Who it is to.
    #[must_use]
    pub fn to(&self) -> &[Address] {
        self.email.to()
    }

    /// Who gets a copy that the others see.
    #[must_use]
    pub fn cc(&self) -> &[Address] {
        self.email.cc()
    }

    /// Who gets a copy that nobody else may learn of. They are in no part of
    /// [`to_mime`](Self::to_mime).
    #[must_use]
    pub fn bcc(&self) -> &[Address] {
        self.email.bcc()
    }

    /// Everybody it goes to.
    pub fn recipients(&self) -> impl Iterator<Item = &Address> {
        self.to().iter().chain(self.cc()).chain(self.bcc())
    }

    /// The subject.
    #[must_use]
    pub fn subject(&self) -> &str {
        self.email.subject()
    }

    /// The HTML, when it has some.
    #[must_use]
    pub fn html(&self) -> Option<&str> {
        self.email.html()
    }

    /// The plain text, when it has some.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.email.text()
    }

    /// The headers the application added. None of them is one that the mail's own parts make.
    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        self.email.headers()
    }

    /// The tags the application gave it, for a service that counts by them.
    #[must_use]
    pub fn tags(&self) -> &[(String, String)] {
        self.email.tags()
    }

    /// What the application wrote on it for one kind of service, such as Resend's
    /// [topic](laravel::mail::resend::Topic). One that can't be read is a failure, since the
    /// application asked for something that would silently not happen.
    ///
    /// # Errors
    ///
    /// Fails when the option is there and can't be read.
    pub fn option<T: TransportOption>(&self) -> Result<Option<T>, Failure> {
        self.email
            .option()
            .map_err(|_| Failure::refused(format!("The mail's option `{}` can't be read.", T::NAME)))
    }

    /// The files that go with it, read. One the application named by an address on the web is
    /// fetched from there.
    ///
    /// # Errors
    ///
    /// Fails when a file can't be read, and when they weigh more than 25 MB together.
    pub async fn files(&self) -> Result<&[File], Failure> {
        let read = async || {
            let mut files = Vec::with_capacity(self.email.attachments().len());
            let mut weight = 0;
            for attachment in self.email.attachments() {
                // The error names a path or an address inside the application: it is said in
                // the application's log by whoever sends, and not in the words for people.
                let data = attachment.bytes().await.map_err(|error| {
                    tracing::error!(
                        mail = self.id(),
                        error = format!("{error:#}"),
                        "Email: a mail's file couldn't be read"
                    );
                    Failure::not_now("A file that goes with the mail couldn't be read.")
                })?;
                weight += data.len();
                if weight > MOST_FILES {
                    return Err(too_large());
                }
                files.push(File {
                    name: attachment.file_name().to_owned(),
                    mime_type: attachment.mime_type().to_owned(),
                    content_id: attachment.content_id().map(ToOwned::to_owned),
                    data: data.to_vec(),
                });
            }

            Ok(files)
        };

        self.files.get_or_try_init(read).await.map(Vec::as_slice)
    }

    /// The whole mail as one text of the internet's own form (RFC 5322), with its files in it and
    /// without the hidden copies' addresses: what SMTP carries, and what some services take.
    ///
    /// # Errors
    ///
    /// Fails when a file can't be read, and when they weigh more than 25 MB together.
    pub async fn to_mime(&self) -> Result<&[u8], Failure> {
        let write = async || {
            let mime = self.email.to_mime().await.map_err(|error| {
                tracing::error!(
                    mail = self.id(),
                    error = format!("{error:#}"),
                    "Email: a mail couldn't be written out"
                );
                Failure::not_now("The mail couldn't be written out: one of its files can't be read, or is too large.")
            })?;
            if self.from == *self.email.from() {
                return Ok(mime);
            }

            from_another(&mime, &self.from)
                .ok_or_else(|| Failure::refused("The sender can't be written into the mail."))
        };

        self.mime.get_or_try_init(write).await.map(Vec::as_slice)
    }

    /// About how much there is to send, in bytes. A file on the web counts as nothing: its
    /// weight isn't known before it is fetched.
    pub(crate) async fn weight(&self) -> usize {
        let mut weight = self.html().map_or(0, str::len) + self.text().map_or(0, str::len);
        for attachment in self.email.attachments() {
            if attachment.url().is_none()
                && let Ok(data) = attachment.bytes().await
            {
                weight += data.len();
            }
        }

        weight
    }
}

fn too_large() -> Failure {
    Failure::refused("The mail's files weigh more than 25 MB together.")
}

/// `mime` with `from` as its sender: the one line of its head that says who it is from is
/// written anew, and nothing else is touched.
fn from_another(mime: &[u8], from: &Address) -> Option<Vec<u8>> {
    let head = MessageBuilder::new()
        .from(Written::new_address(from.name(), from.email()))
        .text_body("")
        .write_to_vec()
        .ok()?;
    let line = &head[senders_line(&head)?];
    let old = senders_line(mime)?;

    let mut written = Vec::with_capacity(mime.len() + line.len());
    written.extend_from_slice(&mime[..old.start]);
    written.extend_from_slice(line);
    written.extend_from_slice(&mime[old.end..]);

    Some(written)
}

/// Where the `From:` line of a mail begins and ends, the lines it was folded into and its line
/// end included. A line that goes on with the one before begins with a space, so nothing a
/// header holds can look like the beginning of another.
fn senders_line(mime: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    let mut found = None;
    for line in mime.split_inclusive(|byte| *byte == b'\n') {
        let end = start + line.len();
        let goes_on = line.starts_with(b" ") || line.starts_with(b"\t");
        match found {
            Some(from) if !goes_on => return Some(from..start),
            None if line == b"\r\n" => return None,
            None if line.len() >= 5 && line[..5].eq_ignore_ascii_case(b"from:") => found = Some(start),
            _ => {}
        }
        start = end;
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(mime: &[u8]) -> String {
        String::from_utf8(mime.to_vec()).unwrap()
    }

    #[test]
    fn a_senders_line_is_written_anew_and_nothing_else_changes() {
        let mime = b"Message-ID: <1@old.test>\r\nFrom: \"Old\"\r\n <old@old.test>\r\nSubject: one\r\n From: trick\r\n\
            To: <ada@example.test>\r\n\r\nFrom: the body\r\n";
        let new = from_another(mime, &Address::new("new@new.test").with_name("New, \"One\"")).unwrap();
        let new = head(&new);

        assert!(new.starts_with("Message-ID: <1@old.test>\r\nFrom: "), "{new}");
        assert!(
            new.contains("<new@new.test>\r\nSubject: one\r\n From: trick\r\nTo: "),
            "{new}"
        );
        assert!(new.ends_with("\r\n\r\nFrom: the body\r\n"), "{new}");
        assert!(!new.contains("<old@old.test>") && !new.contains("\"Old\""), "{new}");
    }

    #[test]
    fn a_senders_name_can_not_begin_a_line_of_its_own() {
        let mime = b"From: <old@old.test>\r\nSubject: one\r\n\r\nbody";
        let name = format!("{}\r\nBcc: evil@example.test", "é".repeat(200));
        let new = head(&from_another(mime, &Address::new("new@new.test").with_name(name)).unwrap());

        for line in new.split("\r\n").take_while(|line| !line.is_empty()) {
            assert!(
                line.starts_with(' ')
                    || line.starts_with('\t')
                    || line.starts_with("From:")
                    || line.starts_with("Subject:"),
                "{line}"
            );
        }
    }

    #[test]
    fn a_text_without_a_sender_has_no_senders_line() {
        assert!(senders_line(b"Subject: one\r\n\r\nFrom: body\r\n").is_none());
        assert!(senders_line(b"").is_none());
        assert_eq!(senders_line(b"From: a\r\nTo: b\r\n\r\n"), Some(0..9));
    }
}
