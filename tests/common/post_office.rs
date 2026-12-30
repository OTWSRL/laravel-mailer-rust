//! A mail server of the tests' own, which does what it is told: it takes mails, refuses them,
//! asks for a password, speaks TLS with a certificate made for one run, breaks off, or never
//! answers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// A mail the server took.
#[derive(Debug, Clone)]
pub struct Taken {
    pub from: String,
    pub to: Vec<String>,
    /// The mail's text as it came, with its files.
    pub mime: String,
    /// Who signed in to send it.
    pub user: Option<String>,
    pub encrypted: bool,
}

impl Taken {
    /// The mail's head, its folded lines put back into one.
    pub fn head(&self) -> String {
        let head = self.mime.split("\r\n\r\n").next().unwrap_or_default();

        head.replace("\r\n ", " ").replace("\r\n\t", " ")
    }
}

#[derive(Default)]
pub struct Office {
    pub taken: Vec<Taken>,
    /// Every line it was told, passwords and all.
    pub told: Vec<String>,
    pub calls: usize,
    /// When each of them came.
    pub called_at: Vec<std::time::Instant>,
    /// What it answers to a command, by the command's first word, in the place of a yes. An empty
    /// answer breaks the connection off, and `...` never comes.
    pub answers: HashMap<&'static str, &'static str>,
    /// The user name and the password it asks for.
    pub user: Option<(&'static str, &'static str)>,
    /// Whether it offers STARTTLS, or speaks TLS from the first byte.
    pub encryption: Encryption,
    /// How many calls it takes at once. It turns the next one away, as mail servers do.
    pub room: Option<usize>,
    /// How many calls it answers at all.
    pub calls_in_all: Option<usize>,
    /// How many calls there are, and the most there were.
    pub here: (usize, usize),
    /// How long it takes over each mail.
    pub pace: Duration,
    /// How many mails it is at, each for its [`pace`](Self::pace), and the most it was at together.
    pub at_work: (usize, usize),
    /// How many recipients it takes in one mail.
    pub most: Option<usize>,
    /// The addresses there is nobody at.
    pub nobody: Vec<String>,
    /// How many recipients it takes in one call, and what it says to a mail after them.
    pub in_a_call: Option<(usize, &'static str)>,
    /// How many recipients it takes in one call, and with what words it ends the call at the next one.
    pub hangs_up_after: Option<(usize, &'static str)>,
    /// The addresses it takes nothing for as often as it says there.
    pub not_yet: HashMap<&'static str, usize>,
    /// What it says at an address, and to everybody with an empty one, in the place of a yes.
    pub says_at: HashMap<&'static str, &'static str>,
    /// The addresses it ends the call at, with these words or without a word.
    pub ends_at: HashMap<&'static str, &'static str>,
    /// After how many addresses there is nobody at it ends a call.
    pub most_wrong: Option<usize>,
    /// The mail it takes and then breaks off without a word, counted from one.
    pub silent_at: Option<usize>,
    /// The mail whose text it refuses with these words, counted from one, and each after it.
    pub refuses_from: Option<(usize, &'static str)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Encryption {
    #[default]
    None,
    Offered,
    FromTheStart,
}

/// The running server. It ends with the test's runtime.
#[derive(Clone)]
pub struct PostOffice {
    pub port: u16,
    /// The certificate its own is signed with, as a file.
    pub authority: PathBuf,
    office: Arc<Mutex<Office>>,
}

impl PostOffice {
    /// A server on a free port of this machine, by the name `localhost`.
    pub async fn open() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (authority, acceptor) = certificates(port);
        let office = Arc::new(Mutex::new(Office::default()));
        let theirs = Arc::clone(&office);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (office, acceptor) = (Arc::clone(&theirs), acceptor.clone());
                tokio::spawn(async move {
                    {
                        let mut state = held(&office);
                        state.calls += 1;
                        state.called_at.push(std::time::Instant::now());
                    }
                    let _here = Here::of(&office);
                    if held(&office).encryption == Encryption::FromTheStart {
                        if let Ok(stream) = acceptor.accept(stream).await {
                            Talk::new(office, true).with(stream, None).await;
                        }
                        return;
                    }
                    if let Some(stream) = Talk::new(Arc::clone(&office), false).with(stream, Some(())).await
                        && let Ok(stream) = acceptor.accept(stream).await
                    {
                        Talk::new(office, true).with(stream, None).await;
                    }
                });
            }
        });

        Self {
            port,
            authority,
            office,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, Office> {
        held(&self.office)
    }

    /// The mails it took since the last look.
    pub fn taken(&self) -> Vec<Taken> {
        std::mem::take(&mut self.state().taken)
    }
}

/// A call, for as long as it lasts.
struct Here(Arc<Mutex<Office>>);

impl Here {
    fn of(office: &Arc<Mutex<Office>>) -> Self {
        let mut state = held(office);
        state.here.0 += 1;
        state.here.1 = state.here.1.max(state.here.0);

        Self(Arc::clone(office))
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        held(&self.0).here.0 -= 1;
    }
}

fn held(office: &Mutex<Office>) -> MutexGuard<'_, Office> {
    office.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A certificate for `localhost`, and the file of the one it is signed with. The keys are made
/// here and end with the run.
fn certificates(port: u16) -> (PathBuf, TlsAcceptor) {
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&key, &authority)
        .unwrap();

    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("authority-{}-{port}.pem", std::process::id()));
    std::fs::write(&path, authority.pem()).unwrap();
    let chain: Vec<CertificateDer<'static>> = vec![certificate.der().clone()];
    let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();

    (path, TlsAcceptor::from(Arc::new(config)))
}

/// One conversation.
struct Talk {
    office: Arc<Mutex<Office>>,
    encrypted: bool,
    user: Option<String>,
    from: String,
    to: Vec<String>,
    /// How many recipients it took in this call.
    so_far: usize,
    /// How many there was nobody at.
    wrong: usize,
}

impl Talk {
    fn new(office: Arc<Mutex<Office>>, encrypted: bool) -> Self {
        Self {
            office,
            encrypted,
            user: None,
            from: String::new(),
            to: Vec::new(),
            so_far: 0,
            wrong: 0,
        }
    }

    /// Talks until the end, or until TLS begins: then it gives the stream back. After a STARTTLS
    /// the caller begins with EHLO, without a greeting.
    async fn with<S: AsyncRead + AsyncWrite + Unpin>(mut self, stream: S, may_encrypt: Option<()>) -> Option<S> {
        let mut stream = BufReader::new(stream);
        let is_full = {
            let office = held(&self.office);
            office.room.is_some_and(|room| office.here.0 > room)
                || office.calls_in_all.is_some_and(|most| office.calls > most)
        };
        if is_full {
            let _ = stream.write_all(b"421 4.7.0 too many calls\r\n").await;
            return None;
        }
        let greets = !self.encrypted || held(&self.office).encryption == Encryption::FromTheStart;
        if greets && !self.says(&mut stream, "GREETING", "220 the tests' post office").await {
            return None;
        }
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return None;
            }
            let line = line.trim_end().to_owned();
            held(&self.office).told.push(line.clone());
            if held(&self.office).most_wrong.is_some_and(|most| self.wrong >= most) {
                let _ = stream.write_all(b"421 4.7.0 too many errors\r\n").await;
                return None;
            }
            let word = line.split([' ', ':']).next().unwrap_or_default().to_ascii_uppercase();
            let goes_on = match word.as_str() {
                "EHLO" => {
                    let mut offers = vec!["250-localhost"];
                    let (user, encryption) = {
                        let office = held(&self.office);
                        (office.user, office.encryption)
                    };
                    if encryption == Encryption::Offered && !self.encrypted {
                        offers.push("250-STARTTLS");
                    }
                    if user.is_some() {
                        offers.push("250-AUTH PLAIN LOGIN");
                    }
                    offers.push("250 8BITMIME");
                    self.says(&mut stream, "EHLO", &offers.join("\r\n")).await
                }
                "STARTTLS" => {
                    if !self.says(&mut stream, "STARTTLS", "220 go on").await {
                        return None;
                    }
                    if may_encrypt.is_some() {
                        return Some(stream.into_inner());
                    }
                    false
                }
                "AUTH" => self.signs_in(&mut stream, &line).await,
                "MAIL" => {
                    self.from = between(&line);
                    let in_a_call = held(&self.office).in_a_call;
                    match in_a_call.filter(|(most, _)| self.so_far >= *most) {
                        Some((_, no)) => self.says(&mut stream, "ENOUGH", no).await,
                        None => self.says(&mut stream, "MAIL", "250 ok").await,
                    }
                }
                "RCPT" => {
                    let to = between(&line);
                    let last = held(&self.office).ends_at.get(to.as_str()).copied();
                    let too_many = held(&self.office).hangs_up_after;
                    let last = last.or(too_many.filter(|(most, _)| self.so_far >= *most).map(|(_, last)| last));
                    if let Some(last) = last {
                        let _ = stream.write_all(last.as_bytes()).await;
                        return None;
                    }
                    let no = {
                        let office = held(&self.office);
                        let no = office.says_at.get(to.as_str()).or_else(|| office.says_at.get(""));

                        no.copied()
                    };
                    if let Some(no) = no {
                        let _ = stream.write_all(format!("{no}\r\n").as_bytes()).await;
                        continue;
                    }
                    let (is_early, is_somebody, is_room) = {
                        let mut office = held(&self.office);
                        let not_yet = office.not_yet.get_mut(to.as_str()).filter(|times| **times > 0);
                        (
                            not_yet.map(|times| *times -= 1).is_some(),
                            !office.nobody.contains(&to),
                            office.most.is_none_or(|most| self.to.len() < most),
                        )
                    };
                    if is_early {
                        self.says(&mut stream, "EARLY", "451 4.7.1 come back later").await
                    } else if !is_somebody {
                        self.wrong += 1;
                        self.says(&mut stream, "NOBODY", "550 5.1.1 nobody is there").await
                    } else if !is_room {
                        self.says(&mut stream, "MORE", "452 4.5.3 too many recipients").await
                    } else {
                        self.to.push(to);
                        self.so_far += 1;
                        self.says(&mut stream, "RCPT", "250 ok").await
                    }
                }
                "DATA" => {
                    if self.to.is_empty() {
                        return None;
                    }
                    if !self.says(&mut stream, "DATA", "354 go on").await {
                        return None;
                    }
                    if held(&self.office).answers.contains_key("DATA") {
                        true
                    } else {
                        self.takes(&mut stream).await
                    }
                }
                "QUIT" => {
                    self.says(&mut stream, "QUIT", "221 bye").await;
                    false
                }
                _ => self.says(&mut stream, "OTHER", "500 what").await,
            };
            if !goes_on {
                return None;
            }
        }
    }

    async fn takes<S: AsyncRead + AsyncWrite + Unpin>(&mut self, stream: &mut BufReader<S>) -> bool {
        let mut mime = Vec::new();
        while !mime.ends_with(b"\r\n.\r\n") {
            match stream.read_u8().await {
                Ok(byte) => mime.push(byte),
                Err(_) => return false,
            }
        }
        mime.truncate(mime.len() - 3);
        let pace = {
            let mut office = held(&self.office);
            office.at_work.0 += 1;
            office.at_work.1 = office.at_work.1.max(office.at_work.0);

            office.pace
        };
        tokio::time::sleep(pace).await;
        let refused = {
            let mut office = held(&self.office);
            office.at_work.0 -= 1;

            office.refuses_from.filter(|(nth, _)| office.taken.len() + 1 >= *nth)
        };
        if let Some((_, answer)) = refused {
            let _ = stream.write_all(format!("{answer}\r\n").as_bytes()).await;
            return true;
        }
        let refuses = held(&self.office)
            .answers
            .get("TEXT")
            .is_some_and(|answer| answer.starts_with(['4', '5']));
        if !refuses {
            let mut office = held(&self.office);
            office.taken.push(Taken {
                from: self.from.clone(),
                to: std::mem::take(&mut self.to),
                mime: String::from_utf8_lossy(&mime).replace("\r\n..", "\r\n."),
                user: self.user.clone(),
                encrypted: self.encrypted,
            });
            if office.silent_at == Some(office.taken.len()) {
                return false;
            }
        }

        self.says(stream, "TEXT", "250 taken").await
    }

    async fn signs_in<S: AsyncRead + AsyncWrite + Unpin>(&mut self, stream: &mut BufReader<S>, line: &str) -> bool {
        let Some((user, password)) = held(&self.office).user else {
            return self.says(stream, "AUTH", "503 nobody signs in here").await;
        };
        let right = line == format!("AUTH PLAIN {}", base64(&format!("\0{user}\0{password}")));
        if right {
            self.user = Some(user.to_owned());
        }

        self.says(stream, "AUTH", if right { "235 ok" } else { "535 wrong, you said it" })
            .await
    }

    /// Answers `yes`, or what the test put in its place. `false` when it breaks off.
    async fn says<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut BufReader<S>,
        to: &'static str,
        yes: &str,
    ) -> bool {
        let answer = held(&self.office).answers.get(to).copied().unwrap_or(yes).to_owned();
        match answer.as_str() {
            "" => false,
            "..." => std::future::pending().await,
            answer => {
                let is_heard =
                    stream.write_all(format!("{answer}\r\n").as_bytes()).await.is_ok() && stream.flush().await.is_ok();
                // Whoever says that hangs up.
                is_heard && !answer.starts_with("421")
            }
        }
    }
}

/// What stands between `<` and `>`.
fn between(line: &str) -> String {
    let start = line.find('<').map_or(0, |at| at + 1);
    let end = line.find('>').unwrap_or(line.len());

    line[start..end].to_owned()
}

fn base64(text: &str) -> String {
    use base64::Engine;

    base64::engine::general_purpose::STANDARD.encode(text)
}
