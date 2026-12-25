//! The email log: who was sent what, and whether it went.

use laravel::mail::Email;

use crate::store::Choices;

/// How a mail ended, as the log keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Sent,
    /// No connection took it.
    Failed,
    /// It was handed over and no answer came.
    Unsure,
    /// The settings say that nothing is sent.
    Stopped,
}

/// What came of one try to send a mail.
#[derive(Debug, Clone)]
pub(crate) struct Outcome {
    pub(crate) status: Status,
    pub(crate) connection: Option<i64>,
    pub(crate) service_id: Option<String>,
    pub(crate) problem: Option<String>,
}

impl Outcome {
    pub(crate) const fn of(status: Status) -> Self {
        Self {
            status,
            connection: None,
            service_id: None,
            problem: None,
        }
    }
}

pub(crate) async fn write(_email: &Email, _choices: &Choices, _outcome: Outcome) {}
