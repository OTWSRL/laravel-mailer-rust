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
use otwdesign_admin::outside::Own;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::config::{self, MailerConfig};
use crate::gate::MOST_PLACES;
use crate::host;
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

/// How long a server is left alone before it is called again for the rest of a mail's recipients, and how long after a
/// call that got somewhere.
const BETWEEN_CALLS: Duration = Duration::from_millis(500);
const AFTER_A_GOOD_ONE: Duration = Duration::from_millis(125);

/// How many calls in a row may fail before the rest of the recipients are given up, each with twice the pause
/// before it: a server that starts anew is away for some seconds.
const IN_VAIN: u32 = 4;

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
                "How many the server is given at the same time by each copy of this site: with several copies, divide what \
                 the server takes by their number. Empty means 3, which every server takes. More of them wait for a \
                 moment, and one place is kept for sign-in codes. With 1, a code goes beside the email that is under way.",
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

    fn needs_to(&self) -> bool {
        false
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
        letter.says_when();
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
    fn read(settings: &Settings, inside: &Own) -> Result<Self, (&'static str, String)> {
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
        let own = inside.holds(None, &host, port);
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
        let read = |address: &laravel::mail::Address| address.email().parse::<Address>();
        let from =
            read(letter.from()).map_err(|_| Failure::refused("The sender's address isn't one a mail server takes."))?;
        let mut to = Vec::new();
        for address in letter.recipients() {
            match read(address) {
                Ok(address) => to.push(address),
                Err(_) => {
                    let why = Failure::refused("It isn't an address a mail server takes.");
                    letter.left_out(address, &why);
                }
            }
        }
        if to.is_empty() {
            return Err(Failure::refused("No address of this mail is one a mail server takes."));
        }

        Ok(Self {
            letter,
            from,
            to,
            mime: letter.to_mime().await?,
        })
    }
}

/// Whether an address needs a server that takes others than plain letters and digits.
fn has_other_letters(address: &Address) -> bool {
    !address.to_string().is_ascii()
}

/// How far a mail has come, over all the calls it takes.
struct Way<'a> {
    mail: &'a Outgoing<'a>,
    /// Whom the server wasn't asked about yet.
    rest: Vec<Address>,
    /// How many of these, the first ones, it said yes to before it ended the call at another address. They get the mail
    /// before it is asked about anybody else.
    sure: usize,
    /// Whom it took nothing for yet, and why.
    waiting: Vec<(Address, Failure)>,
    /// At whose address it ended a call, and for nothing that it turned down before in it. They are asked about again
    /// after all the others.
    aside: Vec<Address>,
    is_their_turn: bool,
    /// How many addresses it was asked about in this call.
    asked: usize,
    /// Whether it turned an address down for good in this call.
    turned_down: bool,
    /// Whom it takes nothing for.
    left_out: Vec<Failure>,
    /// How many have the mail.
    reached: usize,
}

/// The address as the mail has it.
fn named(address: &Address) -> laravel::mail::Address {
    laravel::mail::Address::new(address.to_string())
}

impl<'a> Way<'a> {
    fn of(mail: &'a Outgoing<'a>) -> Self {
        Self {
            mail,
            rest: mail.to.clone(),
            sure: 0,
            waiting: Vec::new(),
            aside: Vec::new(),
            is_their_turn: false,
            asked: 0,
            turned_down: false,
            left_out: Vec::new(),
            reached: 0,
        }
    }

    /// How many the server is still to be asked about, but for those that stand aside.
    fn open(&self) -> usize {
        self.rest.len() + self.waiting.len()
    }

    /// The server ended the call at the first of the rest. After others that it turned down it had enough of those,
    /// and the next call begins with this one.
    fn ended_there(&mut self, why: Failure) {
        if self.turned_down {
            return;
        }
        let address = self.rest.remove(0);
        self.mail.letter.whom.doubts(&named(&address));
        // It ends a call for this one only where it wasn't asked about anybody before: it may take a few in each.
        if self.is_their_turn && self.asked == 1 {
            self.missed(address, why, false);
        } else {
            self.aside.push(address);
        }
    }

    /// Those that were turned down for now have been asked about often enough.
    fn wait_no_more(&mut self) {
        for (address, why) in std::mem::take(&mut self.waiting) {
            self.missed(address, why, false);
        }
    }

    /// The server took nothing for `address`. For now, or for as long as this try lasts.
    fn missed(&mut self, address: Address, why: Failure, is_for_now: bool) {
        if is_for_now {
            self.mail.letter.whom.doubts(&named(&address));
            self.waiting.push((address, why));
        } else {
            self.mail.letter.left_out(&named(&address), &why);
            self.left_out.push(why);
        }
    }

    /// The server has the mail for `many` more. From here on nobody may send it to all of them again.
    fn reached(&mut self, many: usize) {
        self.reached += many;
        let waiting = self.waiting.iter().map(|(address, _)| address);
        let others: Vec<_> = self.rest.iter().chain(waiting).chain(&self.aside).map(named).collect();
        self.mail.letter.went_to_all_but(&others);
    }

    /// Nothing more comes of those that aren't through yet.
    fn end(mut self, why: Option<&Failure>) -> Result<SentMessage, Failure> {
        self.wait_no_more();
        if let Some(why) = why {
            // Whatever it says of the mail or of this site, it is no word about somebody's address.
            for address in [std::mem::take(&mut self.rest), std::mem::take(&mut self.aside)].concat() {
                self.missed(address, why.clone().for_now(), false);
            }
        }

        if self.reached > 0 {
            Ok(SentMessage::default())
        } else {
            Err(nobody_taken(self.left_out))
        }
    }
}

/// Brings a mail to a mail server. One call does for most. A server that takes only so many mails in one,
/// or that wants to be asked again for one of the recipients, is called again for those: the others have the
/// mail already, so nobody can send it once more for all.
async fn deliver(
    server: &Server,
    addresses: &[std::net::SocketAddr],
    mail: &Outgoing<'_>,
) -> Result<SentMessage, Failure> {
    let mut way = Way::of(mail);
    // How many calls in a row got nowhere. One that settles an address or more did, whether or not that one has the mail:
    // a server hangs up when so many addresses of a list don't exist. What ends these is the time there is.
    let mut in_vain = 0;
    loop {
        let (reached, open) = (way.reached, way.open());
        let is_one_alone = open + way.aside.len() == 1;
        let ended = a_call(server, addresses, &mut way).await;
        let is_further = way.open() < open && !is_one_alone;
        match ended {
            _ if way.reached > reached => in_vain = 0,
            // The next call is about fewer of them, and the one that ended this one isn't the first there.
            Err(failure) if failure.end() == End::NotNow && is_further => {}
            Err(failure) if way.reached == 0 => return Err(failure),
            Err(failure) if failure.end() == End::Refused || in_vain == IN_VAIN => {
                return way.end(Some(&failure));
            }
            Err(_) => in_vain += 1,
            Ok(()) => way.wait_no_more(),
        }
        if way.open() == 0 {
            if way.aside.is_empty() {
                return way.end(None);
            }
            way.is_their_turn = true;
            way.rest = std::mem::take(&mut way.aside);
        }
        let pause = if way.waiting.is_empty() && (is_further || way.reached > reached) {
            AFTER_A_GOOD_ONE
        } else {
            BETWEEN_CALLS * 2_u32.pow(in_vain)
        };
        way.rest
            .extend(std::mem::take(&mut way.waiting).into_iter().map(|(address, _)| address));
        tokio::time::sleep(pause).await;
    }
}

/// Says everything a mail server is told in one call, one thing after the other. Each step says for
/// itself what it means when it fails: up to the mail's own text nothing was handed over.
async fn a_call(server: &Server, addresses: &[std::net::SocketAddr], way: &mut Way<'_>) -> Result<(), Failure> {
    (way.asked, way.turned_down) = (0, false);
    // Who is calling, by a name that is this site's own.
    let hello = ClientId::Domain(way.mail.from.domain().to_owned());
    let from_the_start = match server.encryption {
        Encryption::Tls => Some(server.tls().await?),
        _ => None,
    };
    let mut smtp = AsyncSmtpConnection::connect_tokio1(addresses, Some(CONNECT), &hello, from_the_start, None)
        .await
        .map_err(|error| before_the_mail(&error))?;

    // Where a call ends with a failure below, the connection is dropped without a goodbye. One that is
    // said is waited for, and a server that doesn't answer it would keep the backup waiting.
    if server.encryption == Encryption::StartTls {
        if !smtp.can_starttls() {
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

    let options = options(&smtp, way)?;
    while !way.rest.is_empty() {
        a_round(&mut smtp, &options, way).await?;
    }
    // What becomes of the goodbye is nobody's concern.
    let _ = tokio::time::timeout(GOODBYE, smtp.quit()).await;

    Ok(())
}

/// What is said of the mail before the server takes it. Whoever it can't reach through this server is
/// left out.
fn options(smtp: &AsyncSmtpConnection, way: &mut Way<'_>) -> Result<Vec<MailParameter>, Failure> {
    let mut options = Vec::new();
    let is_other = has_other_letters(&way.mail.from) || way.rest.iter().any(has_other_letters);
    if is_other && smtp.server_info().supports_feature(Extension::SmtpUtfEight) {
        options.push(MailParameter::SmtpUtfEight);
    } else if is_other {
        if has_other_letters(&way.mail.from) {
            return Err(Failure::refused(
                "The mail server takes only addresses in plain letters and digits, and the sender's has another.",
            ));
        }
        let (others, plain) = std::mem::take(&mut way.rest).into_iter().partition(has_other_letters);
        way.rest = plain;
        for address in others {
            let why = "The mail server takes only addresses in plain letters and digits, and this one has another.";
            way.missed(address, Failure::refused(why), false);
        }
    }
    if !way.mail.mime.is_ascii() && smtp.server_info().supports_feature(Extension::EightBitMime) {
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }

    Ok(options)
}

/// Hands the server the mail for as many of the rest as it takes at a time, one after the other. Those it
/// doesn't take are left out with the reason: whoever writes a wrong address into a form must not keep the
/// mail from everybody else it goes to.
async fn a_round(smtp: &mut AsyncSmtpConnection, options: &[MailParameter], way: &mut Way<'_>) -> Result<(), Failure> {
    let from = Mail::new(Some(way.mail.from.clone()), options.to_vec());
    let answer = smtp.command(from).await.map_err(|error| before_the_mail(&error))?;
    if !is_yes(&answer) {
        return Err(out_of_turn());
    }

    let sure = std::mem::take(&mut way.sure);
    let mut taken = Vec::new();
    while let Some(address) = way.rest.first().cloned() {
        way.asked += 1;
        let ended = match smtp.command(Rcpt::new(address.clone(), Vec::new())).await {
            Ok(answer) if is_yes(&answer) => {
                taken.push(address);
                None
            }
            Ok(_) => Some(out_of_turn()),
            // The call ends here. Without a number the connection broke.
            Err(error) if matches!(error.status().map(u16::from), None | Some(421)) => {
                let failure = at_the_end(&error);
                way.ended_there(failure.clone());
                Some(failure)
            }
            // It takes no more of them at a time.
            Err(error) if !taken.is_empty() && error.status().map(u16::from) == Some(452) => break,
            Err(error) => {
                way.turned_down |= !error.is_transient();
                way.missed(address, at_an_address(&error), error.is_transient());
                None
            }
        };
        if let Some(failure) = ended {
            way.sure = taken.len();
            way.rest.splice(..0, taken);

            return Err(failure);
        }
        way.rest.remove(0);
        if taken.len() == sure && sure > 0 {
            break;
        }
    }
    if taken.is_empty() {
        return Ok(());
    }

    match the_text(smtp, way.mail, &taken).await {
        Ok(()) => {
            way.reached(taken.len());
            Ok(())
        }
        Err(failure) => {
            // Whoever may have it isn't sent it again, and a text it refuses is refused for the next, too. The backup may
            // take it.
            let is_for_now = failure.end() == End::NotNow;
            for address in taken {
                way.missed(address, failure.clone().for_now(), is_for_now);
            }
            Err(failure)
        }
    }
}

/// Hands over the mail's own text, for those the server said yes to.
async fn the_text(smtp: &mut AsyncSmtpConnection, mail: &Outgoing<'_>, taken: &[Address]) -> Result<(), Failure> {
    let go = smtp.command(Data).await.map_err(|error| before_the_mail(&error))?;
    if !go.has_code(354) {
        return Err(out_of_turn());
    }
    let taken: Vec<_> = taken.iter().map(named).collect();
    mail.letter.whom.is_handed_to(&taken);
    mail.letter.handing_over();
    let answer = smtp.message(mail.mime).await.map_err(|error| after_the_mail(&error))?;
    if !answer.has_code(250) {
        return Err(Failure::not_known(
            "The mail server answered something else than a yes or a no, so the mail may have gone.",
        ));
    }

    Ok(())
}

/// Whether the server took the sender or a recipient.
fn is_yes(answer: &Response) -> bool {
    matches!(u16::from(answer.code()), 250..=252)
}

/// The server's answers don't belong to what it was asked. It would read the mail as commands, on the
/// connection this site signed in to, and they would be whatever a stranger wrote into the mail. So
/// nothing more is said to it.
fn out_of_turn() -> Failure {
    Failure::not_now("The mail server answered out of turn, so the mail wasn't handed to it.")
}

/// Why the mail went to nobody. It is refused for good only when each address was.
fn nobody_taken(why: Vec<Failure>) -> Failure {
    let mut why = why.into_iter();
    let first = why
        .next()
        .unwrap_or_else(|| Failure::refused("The mail goes to nobody."));

    if first.end() == End::Refused {
        why.find(|failure| failure.end() != End::Refused).unwrap_or(first)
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
    let failure = no_to_an_address(error);

    if is_about_the_address(error) {
        failure
    } else {
        failure.about_everybody()
    }
}

/// Whether a server's no is about the address or its mailbox: by the number beside the answer (x.1 and x.2, but for what
/// is about the sender), or else by the answer's own.
fn is_about_the_address(error: &Error) -> bool {
    match about(error) {
        Some((_, 1, detail)) => !matches!(detail, 0 | 7 | 8),
        Some((_, subject, _)) => subject == 2,
        None => matches!(error.status().map(u16::from), Some(450 | 550 | 551 | 553)),
    }
}

fn no_to_an_address(error: &Error) -> Failure {
    let failure = match (error.status().map(u16::from), about(error)) {
        // 5.1.7 and 5.1.8 are about the sender's address.
        (Some(code @ 500..), Some((5, 1, detail))) if !matches!(detail, 7 | 8) => Failure::of(
            End::Refused,
            format!("The mail server doesn't take this address (SMTP {code}, 5.1.{detail})."),
        ),
        (Some(code @ 500..), _) => Failure::refused("The mail server doesn't take this address.")
            .numbered("SMTP", code)
            .for_now(),
        _ => return before_the_mail(error).about_this_mail(),
    };

    with_words(failure, error)
}

/// What it means that the server ends the call when it is asked about an address. It may be about that one alone, so
/// no other mail has to rest for it.
fn at_the_end(error: &Error) -> Failure {
    let failure = match error.status().map(u16::from) {
        Some(code) => Failure::busy("The mail server ended the call when it was asked who the mail is for.")
            .numbered("SMTP", code),
        None => Failure::busy("The mail server broke the connection off when it was asked who the mail is for."),
    };

    with_words(failure.about_this_mail(), error)
}

/// What a failure means while the mail's text is still here.
fn before_the_mail(error: &Error) -> Failure {
    let failure = match error.status().map(u16::from) {
        Some(530) => Failure::not_now("The mail server asks for a user name and a password.").numbered("SMTP", 530),
        // It is about this site, its address or what it may send today, and not about the mail, which the
        // server hasn't seen.
        Some(code @ 500..) => Failure::not_now("The mail server takes no mail from this site.").numbered("SMTP", code),
        Some(code @ (421 | 432)) => {
            Failure::busy("The mail server has too many calls and can't take the mail right now.")
                .numbered("SMTP", code)
        }
        Some(code) => Failure::not_now("The mail server can't take the mail right now.").numbered("SMTP", code),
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
        Some(code @ 500..) => {
            Failure::not_now("The mail server didn't accept the user name and the password.").numbered("SMTP", code)
        }
        Some(code) => Failure::not_now("The mail server can't sign the site in right now.").numbered("SMTP", code),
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
        (Some(code), _) => Failure::refused("The mail server refused the mail.").numbered("SMTP", code),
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
            &config::servers("mail.corp:25,127.0.0.1:1025").unwrap(),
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
