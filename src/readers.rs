//! How many lists of the log are read at once.
//!
//! A search walks through the whole log, and a page far behind through all that stands in front of it: on a
//! million entries that is a second or more of everything the database has. Sixteen at once, from one browser
//! that opens tabs, and visitors and sign-ins stand behind them. So each copy of the application reads two
//! of these at once for everybody, and one for the same person, who has two lists at most of any kind. The
//! first pages of the log wait for nobody but the same person's own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The searches and far pages that are read at once, in each copy of the application.
const DEAR: usize = 2;

/// The lists one person reads at once, and how many more of theirs wait. One more is told at once: it
/// would wait in vain, and the memory it waits in is everybody's.
const LISTS: usize = 2;
const WAITING: usize = 10;

/// How many entries may stand in front of a page before it is a far one.
const FAR: u64 = 1_000;

/// How long a list waits for its place.
const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) struct Readers {
    dear: Arc<Semaphore>,
    /// Those who read, or wait to.
    people: Mutex<HashMap<i64, Arc<Reader>>>,
    patience: Duration,
}

struct Reader {
    lists: Arc<Semaphore>,
    dear: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
}

/// A place to read a list, for as long as it is held.
pub(crate) struct Place {
    _reader: Arc<Reader>,
    _list: OwnedSemaphorePermit,
    _dear: Option<[OwnedSemaphorePermit; 2]>,
}

impl Default for Readers {
    fn default() -> Self {
        Self {
            dear: Arc::new(Semaphore::new(DEAR)),
            people: Mutex::default(),
            patience: PATIENCE,
        }
    }
}

impl Reader {
    fn new() -> Self {
        Self {
            lists: Arc::new(Semaphore::new(LISTS)),
            dear: Arc::new(Semaphore::new(1)),
            waiting: Arc::new(Semaphore::new(WAITING)),
        }
    }
}

impl Readers {
    /// Whether a list is one of the dear ones: a search, or a page with `offset` entries in front of it.
    pub(crate) fn is_dear(is_search: bool, offset: u64) -> bool {
        is_search || offset > FAR
    }

    /// A place for a list the person `who` asked for, or `None` when there was none in ten seconds, or when too
    /// many of theirs are waiting already.
    pub(crate) async fn place(&self, who: i64, is_dear: bool) -> Option<Place> {
        let reader = self.reader(who);

        tokio::time::timeout(self.patience, self.of(reader, is_dear))
            .await
            .ok()?
    }

    async fn of(&self, reader: Arc<Reader>, is_dear: bool) -> Option<Place> {
        let _waiting = Arc::clone(&reader.waiting).try_acquire_owned().ok()?;
        // First the places only this person can hold. Whoever has theirs waits for the others', in the order
        // they came, and keeps no list of their own from its place meanwhile.
        let dear = if is_dear {
            Some([
                Arc::clone(&reader.dear).acquire_owned().await.ok()?,
                Arc::clone(&self.dear).acquire_owned().await.ok()?,
            ])
        } else {
            None
        };

        Some(Place {
            _list: Arc::clone(&reader.lists).acquire_owned().await.ok()?,
            _dear: dear,
            _reader: reader,
        })
    }

    /// The places of the person `who`. Of those who read nothing any more nothing is kept.
    fn reader(&self, who: i64) -> Arc<Reader> {
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        people.retain(|_, reader| Arc::strong_count(reader) > 1);

        Arc::clone(people.entry(who).or_insert_with(|| Arc::new(Reader::new())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readers() -> Readers {
        Readers {
            patience: Duration::from_millis(30),
            ..Readers::default()
        }
    }

    #[test]
    fn a_search_and_a_far_page_are_dear() {
        assert!(Readers::is_dear(true, 0) && Readers::is_dear(false, 1_001));
        assert!(!Readers::is_dear(false, 0) && !Readers::is_dear(false, 1_000));
    }

    #[tokio::test]
    async fn one_person_reads_one_search_beside_one_other_list() {
        let readers = readers();
        let search = readers.place(1, true).await;
        assert!(search.is_some());
        assert!(
            readers.place(1, true).await.is_none(),
            "a second search of theirs waits"
        );
        let first_page = readers.place(1, false).await;
        assert!(first_page.is_some(), "and holds no list of theirs up");
        assert!(
            readers.place(1, false).await.is_none(),
            "two lists are what one person has"
        );
        drop(search);
        assert!(readers.place(1, false).await.is_some());
    }

    #[tokio::test]
    async fn two_searches_are_read_at_once_and_first_pages_wait_for_nobody_else() {
        let readers = readers();
        let (one, two) = (readers.place(1, true).await, readers.place(2, true).await);
        assert!(one.is_some() && two.is_some());
        assert!(readers.place(3, true).await.is_none());
        assert!(readers.place(3, false).await.is_some());
        drop(one);
        assert!(readers.place(3, true).await.is_some());
    }

    #[tokio::test]
    async fn too_many_of_one_person_are_told_at_once_and_nobody_else_is() {
        let readers = Arc::new(Readers::default());
        let held = readers.place(1, true).await;
        let waiting: Vec<_> = (0..WAITING)
            .map(|_| {
                let readers = Arc::clone(&readers);
                tokio::spawn(async move { readers.place(1, true).await.is_some() })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let one_more = tokio::time::timeout(Duration::from_millis(20), readers.place(1, true)).await;
        assert!(matches!(one_more, Ok(None)));
        assert!(readers.place(2, true).await.is_some());

        drop(held);
        for one in waiting {
            assert!(one.await.unwrap(), "each of them has its turn");
        }
        assert!(readers.place(3, false).await.is_some());
        assert_eq!(
            readers.people.lock().unwrap().len(),
            1,
            "who reads nothing is forgotten"
        );
    }
}
