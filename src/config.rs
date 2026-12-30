//! What the environment says.

use std::collections::BTreeMap;

use laravel::config::mail::MailerConfig as Definition;
use laravel::config::{Config, Section};
use otwdesign_admin::outside;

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
    /// Whether the application's own mailer keeps its name, for one whose driver goes by its mailer's name. Else that
    /// name is the connections' while they stand in front of it, and the driver is asked for `connections.behind.` and
    /// the name. With `true` a mail that names the own mailer goes past the connections and past "Do not send any
    /// email", one that waited in the queue as well.
    #[env("MAILER_KEEPS_NAME", default = false)]
    pub keeps_name: bool,
    /// The time zone the email screens show times in, by its name in the time zone database, such
    /// as `Europe/Rome`. Empty, as it is unless it is set, it is the site's, which the admin's
    /// `ADMIN_TIMEZONE` names.
    #[env("MAILER_TIMEZONE", default = "")]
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

/// The mailers whose names the connections stand under now, as the application set them up.
#[derive(Debug, Clone, Default)]
struct Before(BTreeMap<String, Definition>);

/// What stands before the name of a mailer that only the application's own one hands mails to.
const BEHIND: &str = "connections.behind.";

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
    // From what the application set up, however often this is asked and whatever was set up meanwhile.
    give_back(config);
    config.mail.add_mailer(MAILER, Definition::custom(MAILER));
    if config.section::<MailerConfig>().take_over {
        let own = std::mem::replace(&mut config.mail.default, MAILER.to_owned());
        if !config.mail.mailers.get(&own).is_some_and(is_the_connections) {
            config.set(Own(Some(own)));
        }
    }
    if config.get::<Own>().is_none() {
        config.set(Own::default());
    }

    if config.mail.default != MAILER {
        return;
    }
    // A job in the queue names the mailer it was queued with, and one that was queued before names the
    // application's own.
    let keeps_name = config.section::<MailerConfig>().keeps_name;
    let own = config.section::<Own>().0.clone().filter(|_| !keeps_name);
    let is_there = |name: &String| config.mail.mailers.contains_key(name);
    let mut names: Vec<String> = own.iter().filter(|own| is_there(own)).cloned().collect();
    names.extend(others(&config.section::<MailerConfig>().instead_of));
    let theirs = names.iter().filter_map(|name| {
        let mailer = config
            .mail
            .mailers
            .get(name)
            .filter(|mailer| !is_the_connections(mailer))?;

        Some((name.clone(), mailer.clone()))
    });
    let before = Before(theirs.collect());
    if let Some(own) = &own {
        behind(config, &before, own);
    }
    for name in names {
        config.mail.add_mailer(name, Definition::custom(MAILER));
    }
    config.set(before);
}

/// Gives each mailer its name back: a mail that names it is meant for it, and `log` may be what it is.
fn give_back(config: &mut Config) {
    let Before(before) = config.get::<Before>().cloned().unwrap_or_default();
    for (name, mailer) in before {
        // The application may have set up another under that name meanwhile.
        if config.mail.mailers.get(&name).is_some_and(is_the_connections) {
            config.mail.add_mailer(name, mailer);
        }
    }
    config.mail.mailers.retain(|name, _| !name.starts_with(BEHIND));
}

/// Sets the mailer `name` up once more under a name of its own, before the connections take that name, and says
/// the other one. So with each that a failover hands its mails to: the application's own mailer reaches every
/// one of them as it did.
fn behind(config: &mut Config, before: &Before, name: &str) -> String {
    let Some(mailer) = config.mail.mailers.get(name).cloned() else {
        return name.to_owned();
    };
    let other = format!("{BEHIND}{name}");
    // One that comes round to itself does so here too, and the framework says that it does.
    if config.mail.mailers.contains_key(&other) {
        return other;
    }
    if let Definition::Failover(failover) = &mailer {
        config.mail.add_mailer(other.clone(), mailer.clone());
        let members: Vec<String> = failover
            .mailers
            .iter()
            .map(|member| behind(config, before, member))
            .collect();
        config.mail.add_mailer(other.clone(), Definition::failover(members));
    } else if before.0.contains_key(name) {
        config.mail.add_mailer(other.clone(), mailer);
    } else {
        return name.to_owned();
    }

    other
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

    Some(found(&config, called))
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

fn found(config: &Config, called: String) -> Behind {
    let other = format!("{BEHIND}{called}");
    let is_moved =
        config.mail.mailers.get(&called).is_some_and(is_the_connections) && config.mail.mailers.contains_key(&other);

    Behind {
        name: if is_moved { other } else { called.clone() },
        called,
    }
}

/// The names that the application's own mailer hands its mails on to although the connections stand under them:
/// the one that does it, and its member. They would ask each other in a circle, and whoever is next in the
/// failover would have the mail.
fn goes_round(config: &Config, own: &str, instead: &[String]) -> Option<(String, String)> {
    let mut seen = vec![found(config, own.to_owned()).name];
    let mut at = 0;
    while let Some(name) = seen.get(at).cloned() {
        at += 1;
        let Some(Definition::Failover(failover)) = config.mail.mailers.get(&name) else {
            continue;
        };
        for member in &failover.mailers {
            let is_theirs = member == own || instead.contains(member);
            if is_theirs && config.mail.mailers.get(member).is_some_and(is_the_connections) {
                return Some((name.trim_start_matches(BEHIND).to_owned(), member.clone()));
            }
            if !seen.contains(member) {
                seen.push(member.clone());
            }
        }
    }

    None
}

/// The names in MAILER_INSTEAD_OF that no mailer had: one that is gone for good, or a slip.
pub(crate) fn unheard_of(config: &Config) -> Vec<String> {
    let before = config.get::<Before>().cloned().unwrap_or_default();
    let mut names = others(&config.section::<MailerConfig>().instead_of);
    names.retain(|name| !before.0.contains_key(name) && config.mail.mailers.get(name).is_some_and(is_the_connections));

    names
}

/// The mailer whose mails in the queue go past the connections: the application's own, or one that
/// MAILER_INSTEAD_OF names, when it was set up after they took its place.
pub(crate) fn passed_by(config: &Config) -> Option<String> {
    let settings = config.section::<MailerConfig>();
    let own = config.get::<Own>().and_then(|own| own.0.clone());
    let own = own.filter(|_| !settings.keeps_name);
    let named = others(&settings.instead_of);
    let goes_past = |name: &String| {
        let mailer = config.mail.mailers.get(name);

        mailer.is_some_and(|mailer| !is_the_connections(mailer))
    };

    own.into_iter()
        .chain(named)
        .find(goes_past)
        .filter(|_| config.mail.default == MAILER)
}

/// The mail servers whoever runs the application named as their own. The list was read when the
/// application started, and stopped it if it couldn't be.
pub(crate) fn inside() -> outside::Own {
    servers(&laravel::config().section::<MailerConfig>().hosts_inside).unwrap_or_default()
}

/// The same of `list`, or which entry of it can't be read.
pub(crate) fn servers(list: &str) -> Result<outside::Own, String> {
    outside::Own::hosts("MAILER_HOSTS_INSIDE", list)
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
    // The mailers' names are told apart by the size of their letters, and nobody means that.
    if let Some((name, mailer)) = instead.iter().find_map(|name| {
        let is_meant = |mailer: &&String| *mailer != name && mailer.eq_ignore_ascii_case(name);

        Some((name, config.mail.mailers.keys().find(is_meant)?))
    }) {
        return Some(format!(
            "MAILER_INSTEAD_OF names `{name}`, and the application calls its mailer `{mailer}`"
        ));
    }
    if !instead.is_empty() && config.mail.default != MAILER {
        return Some("MAILER_INSTEAD_OF is set, and the connections aren't this application's mailer".to_owned());
    }
    if let Some((one, member)) = own.and_then(|own| goes_round(config, own, &instead)) {
        if settings.keeps_name && instead.contains(&member) {
            return Some(format!(
                "the mailer `{one}` hands its mails to `{member}`, and MAILER_INSTEAD_OF puts the connections in the place \
                 of that one, while MAILER_KEEPS_NAME leaves `{one}` as it is. Take `{member}` out of MAILER_INSTEAD_OF, \
                 or leave MAILER_KEEPS_NAME out"
            ));
        }
        return Some(format!(
            "the mailer `{one}` hands its mails to `{member}`, and the connections stand in the place of that one. Call \
             `otwdesign_mailer::take_over(config)` in `with_config`, after the mailer"
        ));
    }
    if let Err(problem) = servers(&settings.hosts_inside) {
        return Some(problem);
    }
    if !settings.timezone.is_empty() && when::zone(&settings.timezone).is_none() {
        return Some(format!(
            "MAILER_TIMEZONE is `{}`, which is no time zone's name. Name one from the time zone database, such as \
             Europe/Rome, or leave it unset for the site's, which ADMIN_TIMEZONE names",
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
