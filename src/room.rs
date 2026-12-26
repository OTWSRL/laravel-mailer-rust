//! The memory for the files that mails name by an address on the web.
//!
//! They are kept until their mail has gone, and whoever may name such an address may name many large files. So there is
//! so much room for all of them in each copy of the application, and whoever finds none is told so at once: they would
//! keep what they have meanwhile, and wait for one another.
//!
//! The room is shared as the [places](crate::gate) at a connection are: **a page of the application may hold as much as
//! is left for the others, and no more.** One page alone comes to half of the room, and however much it is flooded, the
//! same is there for the next page. A page is known by its [`Line`](otwdesign_admin::mail::Line), or by the subject of
//! its mails. Subjects can be made up, so [`MOST_KNOWN`] of them have a share of their own at a time and the others one
//! together: with all of these flooded a sixteenth is still left for the pages whose lines have names.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::gate::{Page, Subjects};

/// The most that the files of all mails take together, in bytes, but for [`SMALL`] of each.
const ALL: usize = 100 * 1024 * 1024;

/// So many bytes of a mail's files are kept without a share of the room: an invoice has fewer, and a mail's own text
/// may have more.
const SMALL: usize = 256 * 1024;

/// How many pages have a share by the subject of their mails.
const MOST_KNOWN: usize = 3;

#[derive(Default)]
pub(crate) struct Room {
    /// How many bytes each page holds. `None` are those that are known by no name and no subject.
    held: Mutex<HashMap<Option<Page>, usize>>,
    pub(crate) subjects: Subjects,
}

/// What a mail keeps of files from the web, with its share of the room until it lets them go.
///
/// What counts is what has come. So an address that never answers holds nothing of what others need, and one that
/// lets its bytes drip holds those.
pub(crate) struct Kept {
    room: Arc<Room>,
    page: Page,
    /// Under which name the page holds its share, once it has one.
    under: Option<Option<Page>>,
    bytes: usize,
    share: usize,
}

impl Room {
    fn held(&self) -> MutexGuard<'_, HashMap<Option<Page>, usize>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Kept {
    pub(crate) const fn new(room: Arc<Room>, page: Page) -> Self {
        Self {
            room,
            page,
            under: None,
            bytes: 0,
            share: 0,
        }
    }

    /// Whether there is room for `more` bytes.
    pub(crate) fn takes(&mut self, more: usize) -> bool {
        self.bytes += more;
        let missing = self.bytes.saturating_sub(SMALL).saturating_sub(self.share);
        if missing == 0 {
            return true;
        }
        let mut held = self.room.held();
        let under = self.under.get_or_insert_with(|| {
            let is_by_subject = |page: &Option<Page>| matches!(page, Some(Page::Like(_)));
            let page = Some(self.page.clone());
            let is_known = !is_by_subject(&page)
                || held.contains_key(&page)
                || held.keys().filter(|page| is_by_subject(page)).count() < MOST_KNOWN;

            page.filter(|_| is_known)
        });
        let theirs = held.get(under).copied().unwrap_or(0) + missing;
        let all = held.values().sum::<usize>() + missing;
        if theirs > ALL.saturating_sub(all) {
            return false;
        }
        held.insert(under.clone(), theirs);
        self.share += missing;

        true
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let Some(under) = self.under.take().filter(|_| self.share > 0) else {
            return;
        };
        let mut held = self.room.held();
        if let Some(theirs) = held.get_mut(&under) {
            *theirs -= self.share;
            if *theirs == 0 {
                held.remove(&under);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: usize = 1024 * 1024;

    fn all(room: &Room) -> usize {
        room.held().values().sum()
    }

    fn named(name: &str) -> Page {
        Page::Named(name.to_owned())
    }

    /// As many mails with files of so many bytes as there is room for, a piece at a time.
    fn flood(room: &Arc<Room>, page: impl Fn(usize) -> Page, bytes: usize) -> Vec<Kept> {
        let mut kept = Vec::new();
        while kept.len() < 2_000 {
            let mut one = Kept::new(Arc::clone(room), page(kept.len()));
            if !(0..bytes.div_ceil(MB / 16)).all(|_| one.takes(MB / 16)) {
                break;
            }
            kept.push(one);
        }

        kept
    }

    #[test]
    fn a_mail_takes_room_for_what_has_come_and_gives_all_of_it_back() {
        let room = Arc::new(Room::default());
        let mut kept = Kept::new(Arc::clone(&room), named("a"));
        assert!(kept.takes(SMALL) && all(&room) == 0, "a small file needs none");
        assert!(kept.takes(1) && all(&room) == 1);
        assert!(kept.takes(10 * MB) && all(&room) == 10 * MB + 1);

        let mut other = Kept::new(Arc::clone(&room), named("a"));
        assert!(!other.takes(41 * MB), "there isn't so much for one page");
        assert_eq!(all(&room), 10 * MB + 1, "and nothing is held for it");
        drop((kept, other));
        assert!(room.held().is_empty());
    }

    #[test]
    fn a_page_that_is_flooded_leaves_as_much_to_the_others() {
        for bytes in [25 * MB, 5 * MB, MB + SMALL] {
            let room = Arc::new(Room::default());
            let flooded = flood(&room, |_| named("flooded"), bytes);
            assert!(all(&room) <= ALL / 2, "{bytes}: {}", all(&room));
            assert!(!Kept::new(Arc::clone(&room), named("flooded")).takes(bytes));
            // The largest mail there is goes from another page meanwhile.
            assert_eq!(flood(&room, |_| named("shop"), 25 * MB).len(), 1, "{bytes}");
            drop(flooded);
            assert!(room.held().is_empty());
        }
    }

    #[test]
    fn whoever_makes_up_subjects_leaves_room_to_the_pages_with_names() {
        for bytes in [25 * MB, 5 * MB, MB + SMALL, SMALL + 1] {
            let room = Arc::new(Room::default());
            let made_up = |nth: usize| room.subjects.page(None, &format!("{} wrote", "x".repeat(nth + 1)));
            let flooded: Vec<Kept> = (0..20).flat_map(|_| flood(&room, made_up, bytes)).collect();
            assert!(ALL - all(&room) >= ALL / 16, "{bytes}: {}", all(&room));
            assert!(!flood(&room, |_| named("shop"), 3 * MB).is_empty(), "{bytes}");
            drop(flooded);
            assert!(room.held().is_empty());
        }
    }
}
