//! A mail as a service is handed it.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use laravel::mail::{Address, Attachment, Email, Message, TransportOption};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as Written;
use otwdesign_admin::mail::{Awaited, Private};
use tokio::sync::{OnceCell, Semaphore};

use crate::echo;
use crate::engine::Test;
use crate::http::{self, Kept};
use crate::log::lowered;
use crate::service::{Failure, cleaned, in_a_line};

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
    /// Its files, and their share of the room for those from the web.
    files: OnceCell<(Vec<File>, Kept)>,
    mime: OnceCell<Vec<u8>>,
    is_out: AtomicBool,
    says_when: AtomicBool,
    goes_once: AtomicBool,
    /// Whom the service left out, and why each. `None` for an address that isn't one of the mail's.
    left_out: Mutex<Vec<(Option<String>, String)>>,
    /// Whom the mail isn't with yet, once it is with others.
    others: Mutex<Option<Vec<String>>>,
    /// The room for files from the web.
    room: Arc<Semaphore>,
}

/// A file that goes with a mail, read and ready to be handed over.
pub struct File {
    name: String,
    mime_type: String,
    content_id: Option<String>,
    data: Vec<u8>,
}

impl File {
    fn of(attachment: &Attachment, data: Vec<u8>) -> Self {
        Self {
            name: attachment.file_name().to_owned(),
            mime_type: attachment.mime_type().to_owned(),
            content_id: attachment.content_id().map(ToOwned::to_owned),
            data,
        }
    }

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
    pub(crate) fn new(email: &'a Email, from: Address, room: Arc<Semaphore>) -> Self {
        Self {
            email,
            from,
            files: OnceCell::new(),
            mime: OnceCell::new(),
            is_out: AtomicBool::new(false),
            says_when: AtomicBool::new(false),
            goes_once: AtomicBool::new(false),
            left_out: Mutex::default(),
            others: Mutex::default(),
            room,
        }
    }

    /// Says that the mail itself goes out to the service from here on. Until then a service that takes
    /// too long is given up. From then on nobody can call the mail back, and to give it to the backup
    /// as well would bring it twice: so the answer to an ordinary mail is waited for longer.
    pub fn handing_over(&self) {
        self.is_out.store(true, Ordering::Release);
    }

    /// Promises that [`handing_over`](Self::handing_over) will be said before anything of the mail leaves. So
    /// when the service's time is over without it, or it breaks down, nothing has gone, and the queue tries
    /// the mail again as often as it does. Without the promise it counts as a mail that may have gone.
    pub fn says_when(&self) {
        self.says_when.store(true, Ordering::Release);
    }

    /// Promises that the service is given the mail's [id](Self::id) as its key against sending twice, so that it
    /// knows a mail it has and brings it once, however often it is handed over. Then the queue tries a mail that
    /// may have gone as often as any other. Without the promise it does so one time only.
    pub fn goes_once(&self) {
        self.goes_once.store(true, Ordering::Release);
    }

    pub(crate) fn goes_only_once(&self) -> bool {
        self.goes_once.load(Ordering::Acquire)
    }

    /// Says that the service has the mail for everybody but `others`, when it takes it for a few at a time.
    /// Should it fail or its time be over before it has it for them, they are left out, and nobody gets it twice.
    pub fn went_to_all_but<'b>(&self, others: impl IntoIterator<Item = &'b str>) {
        let others = others.into_iter().map(in_a_line).collect();
        *self.others.lock().unwrap_or_else(PoisonError::into_inner) = Some(others);
    }

    /// Whom the mail isn't with, when it is with some.
    pub(crate) fn others(&self) -> Option<Vec<String>> {
        let others = self.others.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        let without: BTreeSet<String> = others.iter().map(|one| lowered(one)).collect();
        let has_it = |one: &Address| !without.contains(&lowered(one.email()));

        self.recipients().any(has_it).then_some(others)
    }

    /// Whether nothing of the mail has left, for certain.
    pub(crate) fn is_here(&self) -> bool {
        self.says_when.load(Ordering::Acquire) && !self.is_out()
    }

    /// Says that the service took the mail for the others and not for `address`, and `why`, in words as for
    /// [`Failure::refused`]. The email log names it, when it is one of the [`recipients`](Self::recipients). When
    /// nobody gets the mail, fail instead: with everyone left out it counts as a [`Failure::not_now`].
    pub fn left_out(&self, address: &str, why: &str) {
        // What stands in the log is the mail's own address and never the service's text.
        let all = || self.recipients().map(Address::email);
        let known = all().find(|known| *known == address).or_else(|| {
            let small = lowered(address);
            all().find(|known| lowered(known) == small)
        });
        let one = (known.map(in_a_line), cleaned(why));
        self.left_out.lock().unwrap_or_else(PoisonError::into_inner).push(one);
    }

    /// Whom the service that had its turn left out, and why each.
    pub(crate) fn whom_left_out(&self) -> Vec<(Option<String>, String)> {
        std::mem::take(&mut *self.left_out.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Why nobody got the mail, by a service that took it and left out everyone it was for.
    pub(crate) fn went_to_nobody(&self) -> Option<Failure> {
        let left_out = self.left_out.lock().unwrap_or_else(PoisonError::into_inner);
        let without: BTreeSet<String> = left_out
            .iter()
            .filter_map(|(one, _)| Some(lowered(one.as_ref()?)))
            .collect();
        let has_it = |one: &Address| !without.contains(&lowered(one.email()));
        let (_, why) = left_out.first().filter(|_| !self.recipients().any(has_it))?;

        Some(Failure::not_now(format!("Nobody got it. {why}")))
    }

    /// Whether the service that has its turn was handed the mail.
    pub(crate) fn is_out(&self) -> bool {
        self.is_out.load(Ordering::Acquire)
    }

    /// The next try begins, with this service or another.
    pub(crate) fn is_back(&self) {
        self.is_out.store(false, Ordering::Release);
        self.says_when.store(false, Ordering::Release);
        self.goes_once.store(false, Ordering::Release);
        self.whom_left_out();
        self.others();
    }

    /// `words` of a service without what they repeat of this mail.
    pub(crate) fn not_repeated(&self, words: &str) -> String {
        self.echoed(words, true)
    }

    /// Whether `id`, which the service gave the mail, repeats something of it. Every mail that goes has one, so
    /// the text is only read for it when the mail is private, and those are short.
    pub(crate) fn is_repeated_by(&self, id: &str) -> bool {
        self.echoed(id, Private::marks(self.email)) != id
    }

    fn echoed(&self, words: &str, reads_text: bool) -> String {
        let texts = [self.text(), self.html()].into_iter().flatten();
        let mail = echo::Mail {
            subject: self.subject(),
            texts: &texts.filter(|_| reads_text).collect::<Vec<_>>(),
            is_private: Private::marks(self.email),
        };

        echo::without(words, &mail)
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

    /// The first address it is for, in small letters.
    pub(crate) fn whom(&self) -> String {
        let all = [self.email.to(), self.email.cc(), self.email.bcc()];

        lowered(all.concat().first().map_or("", Address::email))
    }

    /// Whether somebody waits for it who has shown who they are: it has the mark, or is a test email.
    pub(crate) fn is_awaited(&self) -> bool {
        Awaited::marks(self.email) || !matches!(self.email.option::<Test>(), Ok(None))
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

    /// The files as the application named them, unread: by their content, or by an address on the web
    /// ([`Attachment::url`]). For a service that fetches such an address by itself; every other one
    /// uses [`files`](Self::files).
    #[must_use]
    pub fn attachments(&self) -> &[Attachment] {
        self.email.attachments()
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
    /// fetched from there: from the public internet, and from no server inside the application's network, not even
    /// one that its environment names.
    ///
    /// A service that fetches files by itself is given their addresses, [`attachments`](Self::attachments),
    /// and says so: [`Service::fetches_files`](crate::Service::fetches_files).
    ///
    /// # Errors
    ///
    /// Fails when a file can't be read, and when they weigh more than 25 MB together.
    pub async fn files(&self) -> Result<&[File], Failure> {
        let read = async || {
            let mut files = Vec::with_capacity(self.email.attachments().len());
            let mut weight = 0;
            let mut kept = Kept::new(Arc::clone(&self.room));
            for attachment in self.email.attachments() {
                let data = match attachment.url() {
                    Some(url) => http::file(url, MOST_FILES - weight, &mut kept)
                        .await?
                        .ok_or_else(too_large)?,
                    None => self.read(attachment).await?,
                };
                weight += data.len();
                if weight > MOST_FILES {
                    return Err(too_large());
                }
                files.push(File::of(attachment, data));
            }

            Ok((files, kept))
        };

        self.files
            .get_or_try_init(read)
            .await
            .map(|(files, _)| files.as_slice())
    }

    /// Fetches the files that are on the web, in half of the time a connection has for the mail: the other half is
    /// for sending it. Whoever may name a file's address may name one that never answers.
    pub(crate) async fn fetch(&self, patience: Duration) -> Result<(), Failure> {
        if !self.attachments().iter().any(|file| file.url().is_some()) {
            return Ok(());
        }

        match tokio::time::timeout(patience / 2, self.files()).await {
            Ok(fetched) => fetched.map(drop),
            Err(_) => Err(Failure::not_now(
                "A file that goes with the mail didn't come from its address in time.",
            )),
        }
    }

    /// The bytes of a file that isn't on the web.
    pub(crate) async fn read(&self, file: &Attachment) -> Result<Vec<u8>, Failure> {
        // The error names a path inside the application: it is said in the application's log, and not
        // in the words for people.
        let data = file.bytes().await.map_err(|error| {
            tracing::error!(
                mail = self.id(),
                error = format!("{error:#}"),
                "Email: a mail's file couldn't be read"
            );
            Failure::not_now("A file that goes with the mail couldn't be read.")
        })?;

        Ok(data.to_vec())
    }

    /// The whole mail as one text of the internet's own form (RFC 5322), with its files in it and
    /// without the hidden copies' addresses: what SMTP carries, and what some services take.
    ///
    /// # Errors
    ///
    /// Fails when a file can't be read, and when they weigh more than 25 MB together.
    pub async fn to_mime(&self) -> Result<&[u8], Failure> {
        let write = async || {
            let read = if self.email.attachments().iter().any(|one| one.url().is_some()) {
                Some(self.with_files_read().await?)
            } else {
                None
            };
            let mut mime = read.as_ref().unwrap_or(self.email).to_mime().await.map_err(|error| {
                tracing::error!(
                    mail = self.id(),
                    error = format!("{error:#}"),
                    "Email: a mail couldn't be written out"
                );
                Failure::not_now("The mail couldn't be written out: one of its files can't be read, or is too large.")
            })?;
            if self.from != *self.email.from() {
                mime = from_another(&mime, &self.from)
                    .ok_or_else(|| Failure::refused("The sender can't be written into the mail."))?;
            }
            // It stays the same however often the mail is tried, and it names the domain the mail is from.
            if read.is_some() || domain(&self.from) != domain(self.email.from()) {
                let id = format!("Message-ID: <{}@{}>\r\n", self.id(), domain(&self.from));
                mime = with_line(&mime, "message-id:", id.as_bytes()).unwrap_or(mime);
            }

            Ok(mime)
        };

        self.mime.get_or_try_init(write).await.map(Vec::as_slice)
    }

    /// The mail with every file in it, for the framework to write out: left to itself it fetches those on
    /// the web, from wherever their addresses lead.
    async fn with_files_read(&self) -> Result<Email, Failure> {
        let mut message = Message::new()
            .from(self.email.from().clone())
            .reply_to(self.reply_to().to_vec())
            .to(self.to().to_vec())
            .cc(self.cc().to_vec())
            .subject(self.subject());
        if let Some(html) = self.html() {
            message = message.html(html.to_owned());
        }
        if let Some(text) = self.text() {
            message = message.text(text.to_owned());
        }
        for (name, value) in self.headers() {
            message = message.header(name, value);
        }
        for file in self.files().await? {
            let read = Attachment::from_bytes(file.data.clone(), &file.name).content_type(&file.mime_type);
            message = match file.content_id() {
                Some(id) => message.embed(id, read),
                None => message.attach(read),
            };
        }

        laravel::mail::render(message).map_err(|_| Failure::refused("The mail can't be written out."))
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

    with_line(mime, SENDER, &head[line_of(&head, SENDER)?])
}

const SENDER: &str = "from:";

/// The domain of an address.
fn domain(address: &Address) -> &str {
    address
        .email()
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain)
}

/// `mime` with `line` in the place of the line of its head called `name`.
fn with_line(mime: &[u8], name: &str, line: &[u8]) -> Option<Vec<u8>> {
    let old = line_of(mime, name)?;
    let mut written = Vec::with_capacity(mime.len() + line.len());
    written.extend_from_slice(&mime[..old.start]);
    written.extend_from_slice(line);
    written.extend_from_slice(&mime[old.end..]);

    Some(written)
}

/// Where the line of a mail's head called `name`, in small letters and with its colon, begins and ends,
/// the lines it was folded into and its line end included. A line that goes on with the one before
/// begins with a space, so nothing a header holds can look like the beginning of another.
fn line_of(mime: &[u8], name: &str) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    let mut found = None;
    for line in mime.split_inclusive(|byte| *byte == b'\n') {
        let end = start + line.len();
        let goes_on = line.starts_with(b" ") || line.starts_with(b"\t");
        match found {
            Some(from) if !goes_on => return Some(from..start),
            None if line == b"\r\n" => return None,
            None if line.len() >= name.len() && line[..name.len()].eq_ignore_ascii_case(name.as_bytes()) => {
                found = Some(start);
            }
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
        assert!(line_of(b"Subject: one\r\n\r\nFrom: body\r\n", SENDER).is_none());
        assert!(line_of(b"", SENDER).is_none());
        assert_eq!(line_of(b"From: a\r\nTo: b\r\n\r\n", SENDER), Some(0..9));
    }

    /// A file has half of a connection's time: when it comes at the last moment, the other half is there to send.
    #[laravel::test]
    async fn a_file_that_does_not_come_leaves_time_to_send() -> laravel::Result<()> {
        struct Fetches;

        impl laravel::mail::Transport for Fetches {
            async fn send(&self, email: &Email) -> laravel::Result<laravel::mail::SentMessage> {
                let letter = Letter::new(email, email.from().clone(), http::room());
                let began = std::time::Instant::now();
                let why = letter.fetch(Duration::from_secs(1)).await.unwrap_err();
                assert!(why.why().contains("in time"), "{}", why.why());
                assert!(began.elapsed() < Duration::from_millis(900));

                Ok(laravel::mail::SentMessage::default())
            }
        }

        let _never = crate::host::never_found("never.example.test");
        let app = laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("MAIL_MAILER", "fetches")
            .with_config(|config, _| {
                config
                    .mail
                    .add_mailer("fetches", laravel::config::mail::MailerConfig::custom("fetches"));
            })
            .with_services(|app| {
                app.mail().extend("fetches", |_, _| async { Ok(Fetches) });
            })
            .create();
        app.scope(async || {
            let file = Attachment::from_url("https://never.example.test/a.pdf");
            let message = Message::new().subject("Hello").text("Hello").attach(file);
            laravel::mail::to("ada@example.test").send(message).await.map(drop)
        })
        .await
    }
}
