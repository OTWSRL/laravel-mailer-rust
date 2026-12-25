//! The names this package stores and registers things under.

/// The mailer, and the driver of it, that sends through the connections set up in the admin.
/// `MAIL_MAILER=connections` picks it by hand.
pub const MAILER: &str = "connections";
/// The capability that opens the connections and the mail settings, sends a test email and
/// sends a logged mail again. Only a manager uses it.
pub const MANAGE_MAIL: &str = "manage_mail";
/// The capability that opens the email log: who was sent what and whether it went, never what a
/// mail said.
pub const READ_MAIL_LOG: &str = "read_mail_log";
