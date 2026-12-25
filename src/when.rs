//! Times as people read them: in the time zone the environment names.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

use crate::config::MailerConfig;

/// The zone `name` names in the time zone database, such as `Europe/Rome`.
pub(crate) fn zone(name: &str) -> Option<TimeZone> {
    TimeZone::get(name).ok()
}

/// The zone times are shown in, as people read it: `Europe/Rome`.
pub(crate) fn zone_name() -> String {
    laravel::config().section::<MailerConfig>().timezone.replace('_', " ")
}

/// `at` in WordPress's form: `2026/12/22 at 2:30 pm`. An unknown zone stops the application when it
/// starts, so here it is only ever UTC that stands in.
pub(crate) fn shown(at: Timestamp) -> String {
    let zone = zone(&laravel::config().section::<MailerConfig>().timezone).unwrap_or(TimeZone::UTC);

    at.to_zoned_datetime(zone).strftime("%Y/%m/%d at %-I:%M %P").to_string()
}
