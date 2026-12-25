//! What the environment says.

use laravel::config::{Config, Section};

use crate::host::Inside;
use crate::names::MAILER;
use crate::when;

/// This package's settings that aren't on its screens. An application overrides them with
/// environment variables or with `config.section_mut::<MailerConfig>()` in `with_config`.
#[derive(Debug, Clone, Section)]
pub struct MailerConfig {
    /// Whether the application's mail goes through the connections set up in the admin, once
    /// there is one. With `false` the application sends as it did before the package was added,
    /// and only `MAIL_MAILER=connections` or a mail that names the mailer `connections` uses
    /// them.
    #[env("MAILER_TAKE_OVER", default = true)]
    pub take_over: bool,
    /// The site's own mail servers, which aren't on the public internet: each by its host and its
    /// port, with commas between them, such as `mail.corp:587,127.0.0.1:1025`. Only these are
    /// reached inside the site's network, and only to these may a password go unencrypted.
    #[env("MAILER_HOSTS_INSIDE", default = String::new())]
    pub hosts_inside: String,
    /// A file of certificates (PEM) that mail servers' certificates may be signed with, beside
    /// those the system trusts: for a server of one's own with a certificate of one's own.
    #[env("MAILER_CA_FILE", default = String::new())]
    pub ca_file: String,
    /// The time zone the email screens show times in, by its name in the time zone database, such
    /// as `Europe/Rome`.
    #[env("MAILER_TIMEZONE", default = "UTC")]
    pub timezone: String,
    /// How much of what emails say is kept, all of them together, in megabytes, where the settings ask
    /// for keeping it at all. Past it the oldest go first, and their entries stay.
    #[env("MAILER_CONTENTS_MB", default = 500)]
    pub contents_mb: u32,
}

/// The mailer the application had before this package took its place: `None` when the
/// application itself picked the connections, and nothing stands behind them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Own(pub(crate) Option<String>);

/// Puts the connections in front of the mailer the application has, and remembers that one.
///
/// The package's provider does it, and nothing else is needed in an application that says by
/// `MAIL_MAILER` how it sends. One that writes its whole mail section itself (a function marked
/// `#[config::section]` that returns a `Mail`) puts it in the place of what the provider did, and
/// so does it once more in `with_config`, which comes last:
///
/// ```ignore
/// .with_config(|config, _env| otwdesign_mailer::take_over(config))
/// ```
///
/// With `MAILER_TAKE_OVER=false` it adds the mailer `connections` and leaves the default alone.
pub fn take_over(config: &mut Config) {
    config
        .mail
        .add_mailer(MAILER, laravel::config::mail::MailerConfig::custom(MAILER));
    if config.mail.default != MAILER && config.section::<MailerConfig>().take_over {
        let own = std::mem::replace(&mut config.mail.default, MAILER.to_owned());
        config.set(Own(Some(own)));
    } else if config.get::<Own>().is_none() {
        config.set(Own::default());
    }
}

/// The mailer that stands behind the connections.
pub(crate) fn own() -> Option<String> {
    laravel::config().section::<Own>().0.clone()
}

/// The mail servers whoever runs the application named as their own. The list was read when the
/// application started, and stopped it if it couldn't be.
pub(crate) fn inside() -> Inside {
    Inside::read(&laravel::config().section::<MailerConfig>().hosts_inside).unwrap_or_default()
}

/// The most that all kept contents weigh, in bytes.
pub(crate) fn most_kept() -> i64 {
    i64::from(laravel::config().section::<MailerConfig>().contents_mb) * 1_000_000
}

/// What is wrong with the settings, in words for whoever wrote them.
pub(crate) fn problem(config: &Config) -> Option<String> {
    let settings = config.section::<MailerConfig>();
    if let Err(problem) = Inside::read(&settings.hosts_inside) {
        return Some(problem);
    }
    if when::zone(&settings.timezone).is_none() {
        return Some(format!(
            "MAILER_TIMEZONE is `{}`, which is no time zone's name. Name one from the time zone database, such as \
             Europe/Rome",
            settings.timezone
        ));
    }
    if !settings.ca_file.is_empty()
        && let Err(error) = std::fs::metadata(&settings.ca_file)
    {
        return Some(format!(
            "MAILER_CA_FILE names `{}`, which can't be read: {error}",
            settings.ca_file
        ));
    }

    None
}

/// Whether the application's own configuration took the connections' place, though the settings
/// say they are in front.
pub(crate) fn is_left_out(config: &Config) -> bool {
    config.section::<MailerConfig>().take_over && config.mail.default != MAILER
}
