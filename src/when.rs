//! Times as people read them: in the time zone the environment names, `MAILER_TIMEZONE` for this package or
//! `ADMIN_TIMEZONE` for the whole site.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use otwdesign_admin::time_zone;

use crate::config::MailerConfig;

/// The zone `name` names in the time zone database, such as `Europe/Rome`.
pub(crate) fn zone(name: &str) -> Option<TimeZone> {
    TimeZone::get(name).ok()
}

/// The zone times are shown in: this package's own, or the site's where it has none. An unknown name stops the
/// application when it starts, so here it never stands for the site's.
fn of_application() -> TimeZone {
    zone(&laravel::config().section::<MailerConfig>().timezone).unwrap_or_else(time_zone)
}

/// The zone times are shown in, as people read it: `Europe/Rome`.
pub(crate) fn zone_name() -> String {
    of_application().iana_name().unwrap_or("UTC").replace('_', " ")
}

/// `at` in WordPress's form: `2026/12/22 at 2:30 pm`.
pub(crate) fn shown(at: Timestamp) -> String {
    at.to_zoned_datetime(of_application())
        .strftime("%Y/%m/%d at %-I:%M %P")
        .to_string()
}
