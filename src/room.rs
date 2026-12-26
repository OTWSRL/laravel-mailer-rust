//! The memory for the files that mails name by an address on the web.
//!
//! They are kept until their mail has gone, and whoever may name such an address may name many large files. So there is
//! so much room for all of them in each copy of the application, and whoever finds none is told so at once: they would
//! keep what they have meanwhile, and wait for one another.
//!
//! The room is shared as the [places](crate::gate) at a connection are, by the names of the lines that stand in the
//! program: **one of these holds as much as is left for the others, and no more,** and all mails without a name are one
//! of them. So one page alone comes to half of the room, and however much it is flooded, the same is there for the next.
//! Within a page it is the same with its mails, but for one that is alone: it holds as much as it leaves of the page's
//! share. So one mail with 25 MB goes at a time, and others with 1 MB go beside it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The most that the files of all mails take together, in bytes, but for [`SMALL`] of each.
const ALL: usize = 100 * 1024 * 1024;

/// So many bytes of a mail's files are kept without a share of the room: an invoice has fewer, and a mail's own text
/// may have more.
const SMALL: usize = 256 * 1024;

/// The name of the line that a page's mails stand in. Those without one are one page.
type Name = Option<&'static str>;

#[derive(Default)]
pub(crate) struct Room {
    /// How many bytes each page holds.
    held: Mutex<HashMap<Name, usize>>,
}

/// What a mail keeps of files from the web, with its share of the room until it lets them go.
///
/// What counts is what has come. So an address that never answers holds nothing of what others need, and one that
/// lets its bytes drip holds those.
pub(crate) struct Kept {
    room: Arc<Room>,
    page: Name,
    bytes: usize,
    share: usize,
}

impl Room {
    fn held(&self) -> MutexGuard<'_, HashMap<Name, usize>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Kept {
    pub(crate) const fn new(room: Arc<Room>, page: Name) -> Self {
        Self {
            room,
            page,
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
        let before = held.get(&self.page).copied().unwrap_or(0);
        let others = held.values().sum::<usize>() - before;
        let theirs = before + missing;
        // Of what the other pages leave it has half. Of that the mail has as much as it leaves, or all while it is alone.
        let share = ALL.saturating_sub(others) / 2;
        if theirs > share || before > self.share && self.share + missing > share - theirs {
            return false;
        }
        held.insert(self.page, theirs);
        self.share += missing;

        true
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.share == 0 {
            return;
        }
        let mut held = self.room.held();
        if let Some(theirs) = held.get_mut(&self.page) {
            *theirs -= self.share;
            if *theirs == 0 {
                held.remove(&self.page);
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

    /// As many mails of `page` with files of so many bytes as there is room for, a piece at a time.
    fn flood(room: &Arc<Room>, page: Name, bytes: usize) -> Vec<Kept> {
        let mut kept = Vec::new();
        while kept.len() < 2_000 {
            let mut one = Kept::new(Arc::clone(room), page);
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
        let mut kept = Kept::new(Arc::clone(&room), Some("a"));
        assert!(kept.takes(SMALL) && all(&room) == 0, "a small file needs none");
        assert!(kept.takes(1) && all(&room) == 1);
        assert!(kept.takes(10 * MB) && all(&room) == 10 * MB + 1);

        let mut other = Kept::new(Arc::clone(&room), Some("a"));
        assert!(!other.takes(41 * MB), "there isn't so much for one page");
        assert_eq!(all(&room), 10 * MB + 1, "and nothing is held for it");
        drop((kept, other));
        assert!(room.held().is_empty());
    }

    #[test]
    fn a_page_that_is_flooded_leaves_as_much_to_the_others() {
        for bytes in [25 * MB, 5 * MB, MB + SMALL] {
            for (flooded, shop) in [
                (Some("flooded"), Some("shop")),
                (None, Some("shop")),
                (Some("flooded"), None),
            ] {
                let room = Arc::new(Room::default());
                let held = flood(&room, flooded, bytes);
                assert!(all(&room) <= ALL / 2, "{bytes}: {}", all(&room));
                assert!(!Kept::new(Arc::clone(&room), flooded).takes(bytes));
                // The largest mail there is goes from another page meanwhile.
                assert_eq!(flood(&room, shop, 24 * MB).len(), 1, "{bytes}");
                drop(held);
                assert!(room.held().is_empty());
            }
        }
    }

    /// Whoever has the page fetch the largest files keeps the others of that page from nothing.
    #[test]
    fn a_large_mail_leaves_room_to_the_others_of_its_page() {
        for (large, least) in [(1, 5), (3, 5), (8, 2), (16, 1)] {
            let room = Arc::new(Room::default());
            let mut all: Vec<Kept> = (0..large).map(|_| Kept::new(Arc::clone(&room), None)).collect();
            // They come a piece at a time, all at once, and each stays as large as it could get.
            for _ in 0..25 * 16 {
                for one in &mut all {
                    one.takes(MB / 16);
                }
            }
            assert!(!flood(&room, None, least * MB).is_empty(), "beside {large}");
        }
    }
}
