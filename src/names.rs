//! The names this package stores and registers things under.

/// The mailer, and the driver of it, that sends through the connections set up in the admin.
/// `MAIL_MAILER=connections` picks it by hand.
pub const MAILER: &str = "connections";
/// The capability that sends a logged mail again and deletes from the log. For somebody who manages
/// users too it opens the connections and the mail settings, and sends a test email.
pub const MANAGE_MAIL: &str = "manage_mail";
/// The capability that opens the email log: who was sent an email, when, through which connection
/// and whether it went. An email's subject, and what it said where that is kept, are shown only to
/// somebody who manages users too.
pub const READ_MAIL_LOG: &str = "read_mail_log";
