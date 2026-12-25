//! Any mail server that speaks SMTP.

use std::fmt;
use std::time::Duration;

use laravel::mail::SentMessage;
use lettre::Address;
use lettre::transport::smtp::Error;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Certificate, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::response::Response;
use otwdesign_admin::Field;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::config::{self, MailerConfig};
use crate::gate::MOST_PLACES;
use crate::host::{self, Inside};
use crate::letter::Letter;
use crate::service::{End, Failure, Problem, Service, Settings};

/// How long one of a server's addresses may take to answer a call.
const CONNECT: Duration = Duration::from_secs(3);

/// How many of a server's addresses are called, one after the other.
const MOST_CALLS: usize = 2;

/// How many mails a server is given at once by each copy of the application, unless the connection says
/// otherwise. Microsoft 365 takes three from one mailbox, and is the narrowest of those people use.
const AT_ONCE: usize = 3;

/// How long a goodbye is waited for, once the mail is taken.
const GOODBYE: Duration = Duration::from_millis(500);

pub(super) struct Smtp;

impl Service for Smtp {
    fn id(&self) -> &str {
        "smtp"
    }

    fn label(&self) -> &str {
        "Other SMTP"
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            Field::text("host", "SMTP server")
                .required()
                .max(253)
                .help("Its name, such as smtp.example.com."),
            Field::select(
                "encryption",
                "Encryption",
                [
                    ("starttls", "STARTTLS (usually port 587)"),
                    ("tls", "TLS from the start (usually port 465)"),
                    ("none", "None (usually port 25)"),
                ],
            )
            .required()
            .initial("starttls")
            .help(
                "With None, everybody between this site and the server can read the mails, sign-in codes too. A \
                 password isn't sent that way.",
            ),
            Field::text("port", "Port")
                .max(5)
                .help("Empty means the usual one for the encryption chosen."),
            Field::text("user", "User name")
                .max(255)
                .help("Empty for a server that asks for no sign-in."),
            Field::password("password", "Password")
                .optional()
                .max(500)
                .help("For a mailbox with two-step sign-in, an app password made for it."),
            Field::text("at_once", "Emails at once").max(3).help(
                "How many the server is given at the same time by each copy of this site. Empty means 3, which every \
                 server takes. More of them wait for a moment, and one place is kept for sign-in codes.",
            ),
        ]
    }

    /// It says nothing of where the password goes.
    fn free(&self) -> &[&str] {
        &["at_once"]
    }

    fn at_once(&self, settings: &Settings) -> usize {
        at_once(settings).unwrap_or(AT_ONCE)
    }

    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Problem>> {
        if at_once(settings).is_none() {
            return Ok(Err(Problem::field(
                "at_once",
                format!("Enter a number from 1 to {MOST_PLACES}, or leave it empty."),
            )));
        }

        Ok(match Server::read(settings, &config::inside()) {
            Ok(_) => Ok(()),
            Err((field, why)) => Err(Problem::field(field, why)),
        })
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        let server = Server::read(settings, &config::inside()).map_err(|_| {
            Failure::not_now("This connection's settings can't be used any more. Open it and save it again.")
        })?;
        let mail = Outgoing::of(letter).await?;
        let addresses = host::addresses(&server.host, server.port).await.ok_or_else(|| {
            Failure::not_now("The mail server couldn't be reached: its name leads nowhere this site may go.")
        })?;

        // The library writes what it says to a server into the log, the password with it, when
        // another crate of the application switches that on. So it runs where nobody listens.
        deliver(&server, &addresses[..addresses.len().min(MOST_CALLS)], &mail)
            .with_subscriber(NoSubscriber::default())
            .await
    }
}

/// How many mails at once the connection says, or `None` when that can't be read.
fn at_once(settings: &Settings) -> Option<usize> {
    match settings.get("at_once").trim() {
        "" => Some(AT_ONCE),
        typed => typed.parse().ok().filter(|places| (1..=MOST_PLACES).contains(places)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encryption {
    StartTls,
    Tls,
    None,
}

impl Encryption {
    const fn usual_port(self) -> u16 {
        match self {
            Self::StartTls => 587,
            Self::Tls => 465,
            Self::None => 25,
        }
    }
}

/// A connection's settings, read.
#[derive(Clone, PartialEq, Eq)]
struct Server {
    host: String,
    port: u16,
    encryption: Encryption,
    /// The user name and the password.
    sign_in: Option<(String, String)>,
}

/// Without the user name and the password.
impl fmt::Debug for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Server")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("encryption", &self.encryption)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Reads what was typed, or names the field that is wrong and why.
    fn read(settings: &Settings, inside: &Inside) -> Result<Self, (&'static str, String)> {
        let host = settings.get("host").trim().to_ascii_lowercase();
        let encryption = match settings.get("encryption") {
            "starttls" => Encryption::StartTls,
            "tls" => Encryption::Tls,
            "none" => Encryption::None,
            _ => return Err(("encryption", "Choose one.".to_owned())),
        };
        let port = match settings.get("port").trim() {
            "" => encryption.usual_port(),
            typed => typed
                .parse()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| ("port", "Enter a number from 1 to 65535, or leave it empty.".to_owned()))?,
        };
        let own = inside.holds(&host, port);
        if !own && !host::is_public_name(&host) {
            return Err((
                "host",
                format!(
                    "Enter the server's name on the internet and nothing else, such as smtp.example.com. A server \
                     inside the site's own network is used only when whoever runs the site has named it in the site's \
                     environment: MAILER_HOSTS_INSIDE={}:{port}",
                    if host.is_empty() { "mail.corp" } else { &host }
                ),
            ));
        }
        let (user, password) = (settings.get("user"), settings.get("password"));
        let sign_in = match (user.is_empty(), password.is_empty()) {
            (true, true) => None,
            (true, false) => return Err(("user", "Enter the user name the password belongs to.".to_owned())),
            (false, true) => {
                return Err((
                    "password",
                    "Type the user's password. The one that was kept is not used once the server, the port, the \
                     encryption or the user name is another."
                        .to_owned(),
                ));
            }
            (false, false) => Some((user.to_owned(), password.to_owned())),
        };
        if encryption == Encryption::None && sign_in.is_some() && !own {
            return Err((
                "encryption",
                format!(
                    "The password would go over the internet for anybody to read. Choose STARTTLS or TLS. If this \
                     server is reached without leaving a network of your own, whoever runs the site can name it in the \
                     site's environment: MAILER_HOSTS_INSIDE={host}:{port}"
                ),
            ));
        }

        Ok(Self {
            host,
            port,
            encryption,
            sign_in,
        })
    }

    /// The certificate has to be this server's, and one the system trusts or the environment
    /// adds. There is no way to go without.
    async fn tls(&self) -> Result<TlsParameters, Failure> {
        let mut parameters = TlsParameters::builder(self.host.clone());
        if let Some(certificates) = own_certificates().await? {
            parameters = parameters.add_root_certificate(certificates);
        }

        parameters.build().map_err(|_| {
            Failure::not_now(
                "The encryption couldn't be set up: this system's certificates, or those in MAILER_CA_FILE, can't be \
                 read.",
            )
        })
    }
}

/// Whether every certificate in `written` is one that a connection can be set up with. Reading the file
/// doesn't tell: a broken one is found when the connection is.
pub(super) fn reads_certificates(written: &[u8]) -> bool {
    let set_up = |own: Option<Certificate>| {
        let parameters = TlsParameters::builder("localhost".to_owned());
        let parameters = match own {
            Some(own) => parameters.add_root_certificate(own),
            None => parameters,
        };

        parameters.build().is_ok()
    };

    // When this system's own can't be read, the file isn't at fault.
    Certificate::from_pem(written).is_ok_and(|own| set_up(Some(own)) || !set_up(None))
}

/// The certificates of `MAILER_CA_FILE`.
async fn own_certificates() -> Result<Option<Certificate>, Failure> {
    let path = laravel::config().section::<MailerConfig>().ca_file.clone();
    if path.is_empty() {
        return Ok(None);
    }
    let unreadable = || Failure::not_now("The certificates named in MAILER_CA_FILE can't be read.");
    let written = tokio::fs::read(path).await.map_err(|_| unreadable())?;

    // One file holds as many as it likes, one after the other.
    Certificate::from_pem(&written).map(Some).map_err(|_| unreadable())
}

/// A mail as a mail server is given it.
struct Outgoing<'a> {
    letter: &'a Letter<'a>,
    from: Address,
    to: Vec<Address>,
    mime: &'a [u8],
}

impl<'a> Outgoing<'a> {
    async fn of(letter: &'a Letter<'a>) -> Result<Self, Failure> {
        let read = |address: &laravel::mail::Address| {
            address
                .email()
                .parse::<Address>()
                .map_err(|_| Failure::refused("An address of this mail isn't one a mail server takes."))
        };

        Ok(Self {
            letter,
            from: read(letter.from())?,
            to: letter.recipients().map(read).collect::<Result<_, _>>()?,
            mime: letter.to_mime().await?,
        })
    }

    fn has_other_letters(&self) -> bool {
        std::iter::once(&self.from)
            .chain(&self.to)
            .any(|address| !address.to_string().is_ascii())
    }
}

/// Says everything a mail server is told, one thing after the other. Each step says for itself
/// what it means when it fails: up to the mail's own text nothing was handed over.
async fn deliver(
    server: &Server,
    addresses: &[std::net::SocketAddr],
    mail: &Outgoing<'_>,
) -> Result<SentMessage, Failure> {
    // Who is calling, by a name that is this site's own.
    let hello = ClientId::Domain(mail.from.domain().to_owned());
    let from_the_start = match server.encryption {
        Encryption::Tls => Some(server.tls().await?),
        _ => None,
    };
    let mut smtp = AsyncSmtpConnection::connect_tokio1(addresses, Some(CONNECT), &hello, from_the_start, None)
        .await
        .map_err(|error| before_the_mail(&error))?;

    if server.encryption == Encryption::StartTls {
        if !smtp.can_starttls() {
            smtp.abort().await;
            return Err(Failure::not_now(
                "The mail server offers no encryption on this port, so nothing was sent to it.",
            ));
        }
        smtp.starttls(server.tls().await?, &hello)
            .await
            .map_err(|error| before_the_mail(&error))?;
    }
    if let Some((user, password)) = &server.sign_in {
        let credentials = Credentials::new(user.clone(), password.clone());
        smtp.auth(&[Mechanism::Plain, Mechanism::Login], &credentials)
            .await
            .map_err(|error| at_sign_in(&error))?;
    }

    let mut options = Vec::new();
    if mail.has_other_letters() {
        if !smtp.server_info().supports_feature(Extension::SmtpUtfEight) {
            smtp.abort().await;
            return Err(Failure::refused(
                "The mail server takes only addresses in plain letters and digits, and this mail has another.",
            ));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !mail.mime.is_ascii() && smtp.server_info().supports_feature(Extension::EightBitMime) {
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }

    let mut rest: &[Address] = &mail.to;
    let mut left_out = Vec::new();
    let mut is_sent = false;
    // One round for most mails. A server that takes only so many recipients at a time is given the
    // same mail again for the others.
    while !rest.is_empty() {
        match a_round(&mut smtp, mail, &options, rest, &mut left_out).await {
            Ok(asked) => {
                is_sent |= asked.is_taken;
                rest = &rest[asked.recipients..];
            }
            // Some have it already, and must not get it from the backup as well.
            Err(failure) if is_sent => {
                left_out.extend(rest.iter().map(|address| (address.clone(), failure.clone())));
                break;
            }
            Err(failure) => return Err(failure),
        }
    }
    // What becomes of the goodbye is nobody's concern.
    let _ = tokio::time::timeout(GOODBYE, smtp.quit()).await;
    if !is_sent {
        return Err(nobody_taken(left_out));
    }
    for (address, why) in &left_out {
        mail.letter.left_out(address.as_ref(), why.why());
    }

    Ok(SentMessage::default())
}

/// What came of one round.
struct Round {
    /// How many of the recipients the server was asked about.
    recipients: usize,
    /// Whether it took the mail for one of them.
    is_taken: bool,
}

/// Hands the server the mail for as many of `recipients` as it takes at a time, one after the other.
/// Those it doesn't take go into `left_out` with the reason: whoever writes a wrong address into a form
/// must not keep the mail from everybody else it goes to.
async fn a_round(
    smtp: &mut AsyncSmtpConnection,
    mail: &Outgoing<'_>,
    options: &[MailParameter],
    recipients: &[Address],
    left_out: &mut Vec<(Address, Failure)>,
) -> Result<Round, Failure> {
    let from = Mail::new(Some(mail.from.clone()), options.to_vec());
    let answer = smtp.command(from).await.map_err(|error| before_the_mail(&error))?;
    if !is_yes(&answer) {
        return Err(out_of_turn(smtp).await);
    }

    let mut asked = 0;
    let mut taken = 0;
    for address in recipients {
        match smtp.command(Rcpt::new(address.clone(), Vec::new())).await {
            Ok(answer) if is_yes(&answer) => taken += 1,
            Ok(_) => return Err(out_of_turn(smtp).await),
            Err(error) if error.status().is_none() => return Err(before_the_mail(&error)),
            // It takes no more of them at a time.
            Err(error) if taken > 0 && error.status().map(u16::from) == Some(452) => break,
            Err(error) => left_out.push((address.clone(), at_an_address(&error))),
        }
        asked += 1;
    }
    let round = Round {
        recipients: asked,
        is_taken: taken > 0,
    };
    if taken == 0 {
        return Ok(round);
    }

    let go = smtp.command(Data).await.map_err(|error| before_the_mail(&error))?;
    if !go.has_code(354) {
        return Err(out_of_turn(smtp).await);
    }
    mail.letter.handing_over();
    let answer = smtp.message(mail.mime).await.map_err(|error| after_the_mail(&error))?;
    if !answer.has_code(250) {
        return Err(Failure::not_known(
            "The mail server answered something else than a yes or a no, so the mail may have gone.",
        ));
    }

    Ok(round)
}

/// Whether the server took the sender or a recipient.
fn is_yes(answer: &Response) -> bool {
    matches!(u16::from(answer.code()), 250..=252)
}

/// The server's answers don't belong to what it was asked. It would read the mail as commands, on the
/// connection this site signed in to, and they would be whatever a stranger wrote into the mail. So
/// nothing more is said to it.
async fn out_of_turn(smtp: &mut AsyncSmtpConnection) -> Failure {
    smtp.abort().await;

    Failure::not_now("The mail server answered out of turn, so the mail wasn't handed to it.")
}

/// Why the mail went to nobody. It is refused for good only when each address was.
fn nobody_taken(left_out: Vec<(Address, Failure)>) -> Failure {
    let mut left_out = left_out.into_iter().map(|(_, failure)| failure);
    let first = left_out
        .next()
        .unwrap_or_else(|| Failure::refused("The mail goes to nobody."));

    if first.end() == End::Refused {
        left_out.find(|failure| failure.end() != End::Refused).unwrap_or(first)
    } else {
        first
    }
}

/// The number a server gives beside its answer, such as 5.1.1 (RFC 3463): it says what the answer is
/// about, where the answer's own number says only yes or no.
fn about(error: &Error) -> Option<(u8, u16, u16)> {
    let words = causes(error).last()?.to_string();
    let mut parts = words.split_whitespace().next()?.split('.');
    let mut number = || parts.next()?.parse::<u16>().ok();
    let (class, subject, detail) = (number()?, number()?, number()?);
    let class = u8::try_from(class).ok().filter(|class| matches!(class, 2 | 4 | 5))?;

    parts.next().is_none().then_some((class, subject, detail))
}

/// What a server's no to one address means. For good is only that there is no such address: a server
/// that takes nothing from this site, or not today, says so here too.
fn at_an_address(error: &Error) -> Failure {
    let failure = match (error.status().map(u16::from), about(error)) {
        // 5.1.7 and 5.1.8 are about the sender's address.
        (Some(code @ 500..), Some((5, 1, detail))) if !matches!(detail, 7 | 8) => Failure::refused(format!(
            "The mail server doesn't take this address (SMTP {code}, 5.1.{detail})."
        )),
        (Some(code @ 500..), _) => {
            Failure::not_now(format!("The mail server doesn't take this address (SMTP {code})."))
        }
        _ => return before_the_mail(error),
    };

    with_words(failure, error)
}

/// What a failure means while the mail's text is still here.
fn before_the_mail(error: &Error) -> Failure {
    let failure = match error.status().map(u16::from) {
        Some(530) => Failure::not_now("The mail server asks for a user name and a password (SMTP 530)."),
        // It is about this site, its address or what it may send today, and not about the mail, which the
        // server hasn't seen.
        Some(code @ 500..) => Failure::not_now(format!("The mail server takes no mail from this site (SMTP {code}).")),
        Some(code @ (421 | 432)) => Failure::busy(format!(
            "The mail server has too many calls and can't take the mail right now (SMTP {code})."
        )),
        Some(code) => Failure::not_now(format!("The mail server can't take the mail right now (SMTP {code}).")),
        None if is_about_encryption(error) => Failure::not_now(
            "No encrypted connection came about: the port and the encryption may not belong together, or the server's \
             certificate isn't valid for its name.",
        ),
        None => Failure::not_now("The mail server couldn't be reached, or broke the connection off."),
    };

    with_words(failure, error)
}

/// Whether the encryption didn't come about. The library says so of its own settings only: a
/// certificate that isn't trusted, and a server that speaks plainly, come from below it, as data
/// that can't be read.
fn is_about_encryption(error: &Error) -> bool {
    error.is_tls()
        || causes(error)
            .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
            .any(|error| error.kind() == std::io::ErrorKind::InvalidData)
}

/// What an error came of, the nearest cause first.
fn causes(error: &Error) -> impl Iterator<Item = &(dyn std::error::Error + 'static)> {
    std::iter::successors(std::error::Error::source(error), |cause| cause.source())
}

fn at_sign_in(error: &Error) -> Failure {
    let failure = match error.status().map(u16::from) {
        Some(code @ 500..) => Failure::not_now(format!(
            "The mail server didn't accept the user name and the password (SMTP {code})."
        )),
        Some(code) => Failure::not_now(format!(
            "The mail server can't sign the site in right now (SMTP {code})."
        )),
        None if error.is_client() => {
            Failure::not_now("The mail server offers no way of signing in that this site knows (PLAIN and LOGIN).")
        }
        None => return before_the_mail(error),
    };

    with_words(failure, error)
}

/// What a failure means once the mail's text was handed over.
fn after_the_mail(error: &Error) -> Failure {
    let failure = match (error.status().map(u16::from), about(error)) {
        // 5.4 is about the way there and what may be sent in a day, 5.7 about who may send.
        (Some(500..), Some((_, 4 | 7, _))) | (Some(..500), _) => return before_the_mail(error),
        (Some(code), _) => Failure::refused(format!("The mail server refused the mail (SMTP {code}).")),
        (None, _) => {
            Failure::not_known("The connection to the mail server broke before it answered, so the mail may have gone.")
        }
    };

    with_words(failure, error)
}

/// What the server said, or the system under it.
fn with_words(failure: Failure, error: &Error) -> Failure {
    match causes(error).last() {
        Some(cause) => failure.said(cause.to_string()),
        None => failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(changes: &[(&str, &str)]) -> Settings {
        let mut settings = vec![("host", "smtp.example.com"), ("encryption", "starttls")];
        settings.extend(changes);

        settings.into_iter().collect()
    }

    fn read(changes: &[(&str, &str)]) -> Result<Server, (&'static str, String)> {
        Server::read(
            &settings(changes),
            &Inside::read("mail.corp:25,127.0.0.1:1025").unwrap(),
        )
    }

    #[test]
    fn a_port_left_empty_is_the_usual_one() {
        for (encryption, port) in [("starttls", 587), ("tls", 465), ("none", 25)] {
            assert_eq!(read(&[("encryption", encryption)]).unwrap().port, port);
        }
        assert_eq!(read(&[("port", " 2525 ")]).unwrap().port, 2525);
        for port in ["0", "-1", "65536", "smtp", "25 26"] {
            assert_eq!(read(&[("port", port)]).unwrap_err().0, "port", "{port}");
        }
    }

    #[test]
    fn a_server_is_one_of_the_internet_or_one_the_environment_names() {
        assert_eq!(read(&[("host", "SMTP.Example.com")]).unwrap().host, "smtp.example.com");
        assert!(read(&[("host", "mail.corp"), ("port", "25")]).is_ok());
        assert!(read(&[("host", "127.0.0.1"), ("port", "1025")]).is_ok());
        for (host, port) in [
            ("127.0.0.1", "25"),
            ("localhost", "1025"),
            ("", ""),
            ("mail corp", ""),
            ("10.0.0.1", "587"),
        ] {
            let (field, why) = read(&[("host", host), ("port", port)]).unwrap_err();
            assert_eq!(field, "host", "{host}:{port}");
            assert!(why.contains("MAILER_HOSTS_INSIDE"), "{why}");
        }
    }

    #[test]
    fn a_password_goes_nowhere_unencrypted_but_to_a_server_the_environment_names() {
        let with_password = [("user", "ada"), ("password", "s3cret"), ("encryption", "none")];

        let (field, why) = read(&with_password).unwrap_err();
        assert_eq!(field, "encryption");
        assert!(why.contains("MAILER_HOSTS_INSIDE=smtp.example.com:25"), "{why}");
        let own = [&with_password[..], &[("host", "mail.corp")]].concat();
        assert!(read(&own).is_ok());
        assert!(
            read(&[("encryption", "none")]).is_ok(),
            "without a password there is none to read"
        );
    }

    #[test]
    fn a_user_name_and_a_password_go_together() {
        assert_eq!(read(&[]).unwrap().sign_in, None);
        assert_eq!(read(&[("user", "ada")]).unwrap_err().0, "password");
        assert_eq!(read(&[("password", "s3cret")]).unwrap_err().0, "user");
        let server = read(&[("user", "ada"), ("password", "s3cret")]).unwrap();
        assert_eq!(server.sign_in, Some(("ada".to_owned(), "s3cret".to_owned())));
        let printed = format!("{server:?}");
        assert!(!printed.contains("ada") && !printed.contains("s3cret"), "{printed}");
    }
}
