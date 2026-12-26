//! How many lists of the log are read at once.
//!
//! The admin says how many entries a list has, so each page of it walks through all of them: on a million
//! entries that is up to half a second, and a search or a page far behind takes some seconds more of everything the
//! database has. A few people with a few tabs each, or one browser that opens sixteen, and visitors and sign-ins
//! stand behind them. So there are two lines in each copy of the application, a short one for the dear lists and
//! another for the first pages, which wait for no search. In each line a person has one place at a time, and the
//! line has a few for everybody together: what is left of the database's connections is for the rest of the site.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The searches and far pages that are read at once, in each copy of the application.
const DEAR: usize = 2;

/// The first pages that are read at once.
const FIRST: usize = 3;

/// How many more lists of one person wait. One more is told at once: it would wait in vain, and the memory it
/// waits in is everybody's.
const WAITING: usize = 10;

/// How many entries may stand in front of a page before it is a far one.
const FAR: u64 = 1_000;

/// How long a list waits for its place.
const PATIENCE: Duration = Duration::from_secs(10);

/// One of something for each line.
struct Lines<T> {
    dear: T,
    first: T,
}

pub(crate) struct Readers {
    everybody: Lines<Arc<Semaphore>>,
    /// Those who read, or wait to.
    people: Mutex<HashMap<i64, Arc<Reader>>>,
    patience: Duration,
}

struct Reader {
    own: Lines<Arc<Semaphore>>,
    waiting: Arc<Semaphore>,
}

/// A place to read a list, for as long as it is held.
pub(crate) struct Place {
    _own: OwnedSemaphorePermit,
    _of_all: OwnedSemaphorePermit,
    _reader: Arc<Reader>,
}

impl Lines<Arc<Semaphore>> {
    fn with(dear: usize, first: usize) -> Self {
        Self {
            dear: Arc::new(Semaphore::new(dear)),
            first: Arc::new(Semaphore::new(first)),
        }
    }

    async fn place(&self, is_dear: bool) -> Option<OwnedSemaphorePermit> {
        let line = if is_dear { &self.dear } else { &self.first };

        Arc::clone(line).acquire_owned().await.ok()
    }
}

impl Default for Readers {
    fn default() -> Self {
        Self {
            everybody: Lines::with(DEAR, FIRST),
            people: Mutex::default(),
            patience: PATIENCE,
        }
    }
}

impl Reader {
    fn new() -> Self {
        Self {
            own: Lines::with(1, 1),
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

        Some(Place {
            // First the place only this person can hold: so in the line for everybody each of them stands once.
            _own: reader.own.place(is_dear).await?,
            _of_all: self.everybody.place(is_dear).await?,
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
    async fn one_person_reads_one_search_beside_one_first_page() {
        let readers = readers();
        let search = readers.place(1, true).await;
        assert!(search.is_some());
        assert!(
            readers.place(1, true).await.is_none(),
            "a second search of theirs waits"
        );
        let first_page = readers.place(1, false).await;
        assert!(first_page.is_some(), "and holds no first page of theirs up");
        assert!(readers.place(1, false).await.is_none(), "one at a time");
        drop(first_page);
        assert!(readers.place(1, false).await.is_some());
    }

    #[tokio::test]
    async fn each_line_has_its_places_for_everybody_together() {
        for (is_dear, places) in [(true, 2), (false, 3)] {
            let readers = readers();
            let mut held = Vec::new();
            for who in 0..places {
                held.push(readers.place(who, is_dear).await.expect("there is one"));
            }
            assert!(readers.place(9, is_dear).await.is_none(), "{is_dear}: all are taken");
            assert!(readers.place(9, !is_dear).await.is_some(), "the other line is free");
            held.pop();
            assert!(readers.place(9, is_dear).await.is_some());
        }
    }

    #[tokio::test]
    async fn too_many_of_one_person_are_told_at_once_and_nobody_else_is() {
        let readers = Arc::new(Readers::default());
        let held = readers.place(1, true).await;
        // Ten, as the README says.
        let waiting: Vec<_> = (0..10)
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
