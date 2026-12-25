//! What the environment says.

use laravel::config::mail::MailerConfig as Definition;
use laravel::config::{Config, Section};

use crate::host::Inside;
use crate::names::MAILER;
use crate::{services, when};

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
    /// The names of other mailers of the application, with commas between them, whose mail goes through the
    /// connections as well: one that was `MAIL_MAILER` until lately, say. A mail that waits in the queue names
    /// the mailer it was queued with, and would go past the connections and past "Do not send any email".
    #[env("MAILER_INSTEAD_OF", default = String::new())]
    pub instead_of: String,
    /// The time zone the email screens show times in, by its name in the time zone database, such
    /// as `Europe/Rome`.
    #[env("MAILER_TIMEZONE", default = "UTC")]
    pub timezone: String,
    /// How much of what emails say is kept, all of them together, in megabytes, where the settings ask
    /// for keeping it at all. Past it the oldest go first, and their entries stay.
    #[env("MAILER_CONTENTS_MB", default = 500)]
    pub contents_mb: u32,
}

/// The mailer the application had before this package took its place, by the name the application gave
/// it: `None` when the application itself picked the connections, and nothing stands behind them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Own(pub(crate) Option<String>);

/// The name the application's own mailer goes by once the connections stand under the one it had.
const BEHIND: &str = "connections.own";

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
/// An application that adds its own mailer in `with_config` does the same, after it. The connections
/// then stand under that mailer's name too, and a mail that was queued with it before this package was
/// there goes through them like any other.
///
/// With `MAILER_TAKE_OVER=false` it adds the mailer `connections` and leaves the default alone.
pub fn take_over(config: &mut Config) {
    config.mail.add_mailer(MAILER, Definition::custom(MAILER));
    let is_theirs = config
        .mail
        .mailers
        .get(&config.mail.default)
        .is_none_or(|mailer| !is_the_connections(mailer));
    if is_theirs && config.section::<MailerConfig>().take_over {
        give_back(config);
        let own = std::mem::replace(&mut config.mail.default, MAILER.to_owned());
        config.set(Own(Some(own)));
    } else if config.section::<MailerConfig>().take_over {
        // The application named its mailer once more, and the connections stand under that name by now.
        MAILER.clone_into(&mut config.mail.default);
    }
    if config.get::<Own>().is_none() {
        config.set(Own::default());
    }

    if config.mail.default != MAILER {
        return;
    }
    // A job in the queue names the mailer it was queued with, and one that was queued before names the
    // application's own.
    if let Some(own) = config.get::<Own>().and_then(|own| own.0.clone())
        && let Some(mailer) = config.mail.mailers.get(&own).cloned()
        && !is_the_connections(&mailer)
    {
        config.mail.add_mailer(BEHIND, mailer);
        config.mail.add_mailer(own, Definition::custom(MAILER));
    }
    for name in others(&config.section::<MailerConfig>().instead_of) {
        config.mail.add_mailer(name, Definition::custom(MAILER));
    }
}

/// Gives the mailer that stood behind the connections its name back, before another one takes its place: a
/// mail that names it is meant for it, and `log` may be what it is.
fn give_back(config: &mut Config) {
    let Some(name) = config.get::<Own>().and_then(|own| own.0.clone()) else {
        return;
    };
    // The application may have set up another under that name meanwhile.
    if !config.mail.mailers.get(&name).is_some_and(is_the_connections) {
        return;
    }
    if let Some(mailer) = config.mail.mailers.remove(BEHIND) {
        config.mail.add_mailer(name, mailer);
    }
}

/// The names in a list with commas.
fn others(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Whether `mailer` is the connections, under whatever name.
fn is_the_connections(mailer: &Definition) -> bool {
    mailer.driver().eq_ignore_ascii_case(MAILER)
}

/// The mailer that stands behind the connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Behind {
    /// What the application calls it.
    pub(crate) called: String,
    /// The name it goes by here.
    pub(crate) name: String,
}

pub(crate) fn own() -> Option<Behind> {
    let config = laravel::config();
    let called = config.section::<Own>().0.clone()?;

    Some(behind(&config, called))
}

/// What sends where no connection is chosen: the mailer behind the connections, or the default one where
/// they were never put in front of it. `None` when that is the connections themselves.
pub(crate) fn without_connections() -> Option<Behind> {
    own().or_else(|| {
        let default = laravel::config().mail.default.clone();

        (default != MAILER).then(|| Behind {
            called: default.clone(),
            name: default,
        })
    })
}

fn behind(config: &Config, called: String) -> Behind {
    let is_moved =
        config.mail.mailers.get(&called).is_some_and(is_the_connections) && config.mail.mailers.contains_key(BEHIND);

    Behind {
        name: if is_moved { BEHIND.to_owned() } else { called.clone() },
        called,
    }
}

/// Whether mails that were queued before this package was there go past the connections: the
/// application's own mailer was set up after they took its place.
pub(crate) fn is_passed_by(config: &Config) -> bool {
    config.mail.default == MAILER
        && config
            .get::<Own>()
            .and_then(|own| own.0.as_ref())
            .and_then(|own| config.mail.mailers.get(own))
            .is_some_and(|mailer| !is_the_connections(mailer))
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
    let own = config.get::<Own>().and_then(|own| own.0.as_deref());
    // The framework looks for the default one alone, and that is the connections now.
    if let Some(own) = own.filter(|own| !config.mail.mailers.contains_key(*own)) {
        return Some(format!(
            "MAIL_MAILER names the mailer `{own}`, and the application has none of that name"
        ));
    }
    let instead = others(&settings.instead_of);
    if let Some(name) = instead
        .iter()
        .find(|name| Some(name.as_str()) == own || **name == config.mail.default)
    {
        return Some(format!(
            "MAILER_INSTEAD_OF names `{name}`, which is the mailer the application sends with: the connections stand \
             in front of that one already"
        ));
    }
    if !instead.is_empty() && config.mail.default != MAILER {
        return Some("MAILER_INSTEAD_OF is set, and the connections aren't this application's mailer".to_owned());
    }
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
    if !settings.ca_file.is_empty() {
        let named = |why: String| Some(format!("MAILER_CA_FILE names `{}`, which {why}", settings.ca_file));
        match std::fs::read(&settings.ca_file) {
            Err(error) => return named(format!("can't be read: {error}")),
            // Without one every mail server with a certificate of one's own would be refused, and nothing
            // would say why.
            Ok(written) if !String::from_utf8_lossy(&written).contains("-----BEGIN CERTIFICATE-----") => {
                return named("holds no certificate in PEM".to_owned());
            }
            Ok(written) if !services::reads_certificates(&written) => {
                return named("holds a certificate that can't be read".to_owned());
            }
            Ok(_) => {}
        }
    }

    None
}

/// Whether the application's own configuration took the connections' place, though the settings
/// say they are in front.
pub(crate) fn is_left_out(config: &Config) -> bool {
    config.section::<MailerConfig>().take_over && config.mail.default != MAILER
}
