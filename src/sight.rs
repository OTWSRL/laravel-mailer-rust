//! How much of the mails in the log somebody is shown. This is the one place that decides it.
//!
//! A subject and a text can hold what lets their reader in, a code or a link, and nobody can tell
//! by reading them. So they are for people who manage users: they could give anybody another
//! password anyway, and learn nothing here that opens a door they couldn't open.
//!
//! The admin asks a manager for their own password again before it lets them set somebody else's,
//! when they typed it more than fifteen minutes ago: whoever sits down at a browser that was left
//! open holds the session and not the password. A code read here opens the same door, so the same
//! question stands before it.

use std::collections::BTreeSet;

use laravel::db::{self, Condition, col};
use laravel::prelude::Request;
use otwdesign_admin::{Access, confirm};

use crate::log::{Logged, as_sent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Sight {
    /// Who was sent a mail, when, by which connection and whether it went.
    Envelope,
    /// The same, until they type their password.
    Asked,
    /// Its subject and its text, too.
    Whole,
}

impl Sight {
    /// What the person `access` is about, who sent `request`, is shown.
    pub(crate) async fn of(request: &Request, access: &Access) -> laravel::Result<Self> {
        if !access.manages().await? {
            return Ok(Self::Envelope);
        }

        Ok(if confirm::is_typed(request) {
            Self::Whole
        } else {
            Self::Asked
        })
    }

    pub(crate) fn is_whole(self) -> bool {
        self == Self::Whole
    }

    /// `entry` with what this sight leaves of it.
    pub(crate) fn of_entry(self, mut entry: Logged) -> Logged {
        if !self.is_whole() {
            entry.subject = None;
            // A service of another author may pass on what it was handed as its number for the mail.
            entry.service_id = None;
        }

        entry
    }

    /// The entries a search for `text` finds: those that name it in an address, and in the subject
    /// for whoever is shown that. A search that finds is an answer.
    pub(crate) fn finds(self, text: &str) -> Condition {
        // In both forms: `bücher.example` is in the log as `xn--bcher-kva.example`, and an address may have
        // other letters in front of its `@`.
        let addresses = BTreeSet::from([text.to_lowercase(), as_sent(text)]);
        let addresses = addresses.into_iter().flat_map(|address| {
            [
                col("to_address").contains(address.as_str()),
                col("others").contains(address),
            ]
        });

        db::any(
            self.is_whole()
                .then(|| col("subject").contains(text))
                .into_iter()
                .chain(addresses),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The screen has its own words in that place. This is the wall behind it.
    #[test]
    fn an_entry_has_its_subject_for_whoever_is_shown_all_of_it() {
        let entry = Logged {
            id: 1,
            status: "sent".to_owned(),
            tries: 1,
            connection_id: None,
            to_address: "ada@example.test".to_owned(),
            others: None,
            more: 0,
            subject: Some("Say 4829 to enter".to_owned()),
            content: "kept".to_owned(),
            service_id: Some("482913-1".to_owned()),
            problem: None,
            repeats: None,
            created_at: laravel::time::Timestamp::UNIX_EPOCH,
            updated_at: laravel::time::Timestamp::UNIX_EPOCH,
        };
        for (sight, is_shown) in [(Sight::Envelope, false), (Sight::Asked, false), (Sight::Whole, true)] {
            let entry = sight.of_entry(entry.clone());
            assert_eq!(entry.subject.is_some(), is_shown, "{sight:?}");
            assert_eq!(entry.service_id.is_some(), is_shown, "{sight:?}");
        }
        assert!(Sight::Envelope < Sight::Asked && Sight::Asked < Sight::Whole);
    }
}
