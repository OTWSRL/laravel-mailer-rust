//! How many mails one connection sends at once, and who goes first.
//!
//! A mail server takes a few calls at a time from one sender and turns the others away. So whoever
//! can make the application send mail, by its contact form, say, could fill that room, and nobody's
//! sign-in code would leave. Here each connection has as many places as its server takes, in each
//! copy of the application, and all of them but one are for ordinary mails: a private mail, which is
//! a code or a link somebody waits for, never stands behind more than the mail that is under way.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The most places a connection can have.
pub(crate) const MOST_PLACES: usize = 100;

/// How many ordinary mails wait at one connection. One more is told at once that there is no room: it
/// would wait in vain, and the memory it waits in is everybody's.
const MOST_WAITING: usize = 200;

/// The gates of the connections that were used since the application started.
#[derive(Default)]
pub(crate) struct Gates(Mutex<HashMap<i64, Arc<Gate>>>);

struct Gate {
    places: usize,
    all: Arc<Semaphore>,
    /// Those of an ordinary mail, which needs one of `all` too: so a private mail that waits stands
    /// in front of every ordinary one that comes after it.
    ordinary: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
}

/// A place at a connection, for as long as it is held.
pub(crate) struct Place {
    _of_all: OwnedSemaphorePermit,
    _of_ordinary: Option<OwnedSemaphorePermit>,
}

impl Gate {
    fn new(places: usize) -> Self {
        Self {
            places,
            all: Arc::new(Semaphore::new(places)),
            ordinary: Arc::new(Semaphore::new(places.saturating_sub(1).max(1))),
            waiting: Arc::new(Semaphore::new(MOST_WAITING)),
        }
    }

    async fn place(&self, is_first: bool) -> Option<Place> {
        let of_ordinary = if is_first {
            None
        } else {
            let _waiting = Arc::clone(&self.waiting).try_acquire_owned().ok()?;
            Some(Arc::clone(&self.ordinary).acquire_owned().await.ok()?)
        };

        Some(Place {
            _of_all: Arc::clone(&self.all).acquire_owned().await.ok()?,
            _of_ordinary: of_ordinary,
        })
    }
}

impl Gates {
    /// A place at the connection `id`, which sends `places` mails at once, or `None` when there was
    /// none `within` the time. `is_first` is for a mail that goes before the ordinary ones.
    pub(crate) async fn place(&self, id: i64, places: usize, is_first: bool, within: Duration) -> Option<Place> {
        let gate = self.gate(id, places.clamp(1, MOST_PLACES));

        tokio::time::timeout(within, gate.place(is_first)).await.ok()?
    }

    /// The gate of the connection `id`. With another number of places than before it is a new one:
    /// those that are under way through the old one end by themselves.
    fn gate(&self, id: i64, places: usize) -> Arc<Gate> {
        let mut gates = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(gate) = gates.get(&id).filter(|gate| gate.places == places) {
            return Arc::clone(gate);
        }
        let gate = Arc::new(Gate::new(places));
        gates.insert(id, Arc::clone(&gate));

        gate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(20);

    #[tokio::test]
    async fn one_place_is_kept_for_private_mails() {
        let gates = Gates::default();
        let ordinary = || gates.place(1, 3, false, SOON);
        let (first, second) = (ordinary().await, ordinary().await);
        assert!(first.is_some() && second.is_some());
        assert!(ordinary().await.is_none(), "the third place isn't an ordinary mail's");
        let private = gates.place(1, 3, true, SOON).await;
        assert!(private.is_some());
        assert!(gates.place(1, 3, true, SOON).await.is_none(), "there are three");
        assert!(
            gates.place(2, 3, false, SOON).await.is_some(),
            "each connection has its own"
        );

        drop(first);
        assert!(ordinary().await.is_some());
        drop((second, private));
    }

    #[tokio::test]
    async fn at_a_connection_with_one_place_a_private_mail_is_next() {
        let gates = Arc::new(Gates::default());
        let under_way = gates.place(1, 1, false, SOON).await.unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut waiting = Vec::new();
        for (name, is_first) in [("one", false), ("two", false), ("code", true)] {
            let (gates, order) = (Arc::clone(&gates), Arc::clone(&order));
            waiting.push(tokio::spawn(async move {
                let place = gates.place(1, 1, is_first, Duration::from_secs(5)).await;
                assert!(place.is_some());
                order.lock().unwrap().push(name);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(under_way);
        for one in waiting {
            one.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), ["code", "one", "two"]);
    }

    #[tokio::test]
    async fn a_mail_too_many_is_told_at_once() {
        let gates = Arc::new(Gates::default());
        let held = gates.place(1, 2, false, SOON).await.unwrap();
        let mut waiting = Vec::new();
        for _ in 0..MOST_WAITING {
            let gates = Arc::clone(&gates);
            waiting.push(tokio::spawn(async move {
                gates.place(1, 2, false, Duration::from_secs(5)).await.is_some()
            }));
        }
        tokio::time::sleep(SOON).await;
        let begun = std::time::Instant::now();
        assert!(gates.place(1, 2, false, Duration::from_secs(5)).await.is_none());
        assert!(begun.elapsed() < Duration::from_secs(1));
        assert!(
            gates.place(1, 2, true, SOON).await.is_some(),
            "a private one isn't counted"
        );
        drop(held);
        for one in waiting {
            assert!(one.await.unwrap());
        }
    }

    #[tokio::test]
    async fn another_number_of_places_counts_from_the_next_mail_on() {
        let gates = Gates::default();
        let _held = gates.place(1, 2, false, SOON).await.unwrap();
        assert!(gates.place(1, 2, false, SOON).await.is_none());
        assert!(gates.place(1, 5, false, SOON).await.is_some());
    }
}
