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
use otwdesign_admin::{Field, Invalid};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::config::{self, MailerConfig};
use crate::host::{self, Inside};
use crate::letter::Letter;
use crate::service::{Failure, Service, Settings};

/// How long one of a server's addresses may take to answer a call.
const CONNECT: Duration = Duration::from_secs(3);

/// How many of a server's addresses are called, one after the other.
const MOST_CALLS: usize = 2;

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
        ]
    }

    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Invalid>> {
        Ok(match Server::read(settings, &config::inside()) {
            Ok(_) => Ok(()),
            Err((field, why)) => Err(Invalid::field(field, why)),
        })
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        let server = Server::read(settings, &config::inside()).map_err(|_| {
            Failure::not_now("This connection's settings can't be used any more. Open it and save it again.")
        })?;
        let mail = Outgoing::of(letter).await?;
        let addresses = host::addresses(&server.host, server.port, &config::inside())
            .await
            .ok_or_else(|| {
                Failure::not_now("The mail server couldn't be reached: its name leads nowhere this site may go.")
            })?;

        // The library writes what it says to a server into the log, the password with it, when
        // another crate of the application switches that on. So it runs where nobody listens.
        deliver(&server, &addresses[..addresses.len().min(MOST_CALLS)], &mail)
            .with_subscriber(NoSubscriber::default())
            .await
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
            Failure::not_now("The encryption couldn't be set up: this system's certificates can't be read.")
        })
    }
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
    from: Address,
    to: Vec<Address>,
    mime: &'a [u8],
}

impl<'a> Outgoing<'a> {
    async fn of(letter: &'a Letter<'_>) -> Result<Self, Failure> {
        let read = |address: &laravel::mail::Address| {
            address
                .email()
                .parse::<Address>()
                .map_err(|_| Failure::refused("An address of this mail isn't one a mail server takes."))
        };

        Ok(Self {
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
    smtp.command(Mail::new(Some(mail.from.clone()), options))
        .await
        .map_err(|error| before_the_mail(&error))?;
    for address in &mail.to {
        // One that is refused refuses the mail: who would have got it and who not would be known
        // to nobody.
        if let Err(error) = smtp.command(Rcpt::new(address.clone(), Vec::new())).await {
            smtp.abort().await;
            return Err(before_the_mail(&error));
        }
    }
    smtp.command(Data).await.map_err(|error| before_the_mail(&error))?;

    let taken = smtp.message(mail.mime).await.map_err(|error| after_the_mail(&error))?;
    if !taken.has_code(250) {
        return Err(Failure::not_known(
            "The mail server answered something else than a yes or a no, so the mail may have gone.",
        ));
    }
    // It has the mail. What becomes of the goodbye is nobody's concern.
    let _ = tokio::time::timeout(GOODBYE, smtp.quit()).await;

    Ok(SentMessage::default())
}

/// What a failure means while the mail's text is still here.
fn before_the_mail(error: &Error) -> Failure {
    let failure = match error.status().map(u16::from) {
        Some(530) => Failure::not_now("The mail server asks for a user name and a password (SMTP 530)."),
        Some(code @ 500..) => Failure::refused(format!("The mail server refused the mail (SMTP {code}).")),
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
    if error.status().is_some() {
        return before_the_mail(error);
    }

    with_words(
        Failure::not_known("The connection to the mail server broke before it answered, so the mail may have gone."),
        error,
    )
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
