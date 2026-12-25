//! How much of the mails in the log somebody is shown. This is the one place that decides it.
//!
//! A subject and a text can hold what lets their reader in, a code or a link, and nobody can tell
//! by reading them. So they are for people who manage users: they could give anybody another
//! password anyway, and learn nothing here that opens a door they couldn't open.

use laravel::db::{self, Condition, col};
use otwdesign_admin::Access;

use crate::log::Logged;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sight {
    /// Who was sent a mail, when, by which connection and whether it went.
    Envelope,
    /// Its subject and its text, too.
    Whole,
}

impl Sight {
    /// What the person `access` is about is shown.
    pub(crate) async fn of(access: &Access) -> laravel::Result<Self> {
        Ok(if access.manages().await? {
            Self::Whole
        } else {
            Self::Envelope
        })
    }

    pub(crate) fn is_whole(self) -> bool {
        self == Self::Whole
    }

    /// `entry` with what this sight leaves of it.
    pub(crate) fn of_entry(self, mut entry: Logged) -> Logged {
        if !self.is_whole() {
            entry.subject = None;
        }

        entry
    }

    /// The entries a search for `text` finds: those that name it in an address, and in the subject
    /// for whoever is shown that. A search that finds is an answer.
    pub(crate) fn finds(self, text: &str) -> Condition {
        let address = text.to_lowercase();
        let addresses = [
            col("to_address").contains(address.as_str()),
            col("others").contains(address.as_str()),
        ];

        db::any(
            self.is_whole()
                .then(|| col("subject").contains(text))
                .into_iter()
                .chain(addresses),
        )
    }
}
