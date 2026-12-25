//! How many mails one connection sends at once, and who goes first.
//!
//! A mail server takes a few calls at a time from one sender and turns the others away. So whoever
//! can make the application send mail, by its contact form, say, could fill that room, and nobody's
//! sign-in code would leave. Here each connection has as many places as its server takes, in each
//! copy of the application, and all of them but one are for ordinary mails: a private mail, which is
//! a code or a link somebody waits for, stands behind no ordinary one. Where a connection has a single
//! place, a private mail goes beside the one that has it: a server that takes no second call says so.
//!
//! Private mails can be a flood too, where a page sends one to whoever types an address. Among those that
//! wait the newest goes first: somebody is there who waits for it, and of the oldest nobody knows. One
//! whose address has none under way goes before one whose address has, and no address ever has all places.
//!
//! Some services count by the second instead, and say so when they are asked too often. Then the
//! ordinary mails rest for a second, and what the service takes next is for a private one.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::Instant;

/// The most places a connection can have.
pub(crate) const MOST_PLACES: usize = 100;

/// How many mails of each kind wait at one connection. One ordinary mail more is told at once that there is no
/// room, and one private one more has the oldest that waits told so: they would wait in vain, and the memory
/// they wait in is everybody's.
const MOST_WAITING: usize = 200;

/// How long the ordinary mails rest after the service was asked too often.
const REST: Duration = Duration::from_secs(1);

/// The gates of the connections that were used since the application started.
#[derive(Default)]
pub(crate) struct Gates(Mutex<HashMap<i64, Arc<Gate>>>);

struct Gate {
    places: usize,
    line: Mutex<Line>,
}

/// Which mail asks for a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Asks {
    Ordinary,
    /// A private one, by the address it is for.
    First(String),
}

#[derive(Default)]
struct Line {
    /// How many mails may be under way together.
    places: usize,
    under_way: HashSet<u64>,
    /// How many of them are ordinary ones, and how many private ones are for each address.
    ordinary: usize,
    of: HashMap<String, usize>,
    /// Those that wait, the oldest first.
    waiting: VecDeque<Waiting>,
    first: VecDeque<Waiting>,
    last_number: u64,
    /// Until when the ordinary mails rest.
    rests: Option<Instant>,
}

struct Waiting {
    number: u64,
    asks: Asks,
    /// Dropped when there will be no place.
    tell: oneshot::Sender<()>,
}

/// A place at a connection, or the wish for one, for as long as it is held.
pub(crate) struct Place {
    gate: Arc<Gate>,
    number: u64,
    asks: Asks,
}

impl Place {
    /// The service was asked too often.
    pub(crate) fn rest(&self) {
        self.gate.line().rests = Some(Instant::now() + REST);
    }
}

/// Whoever stops waiting, or goes on without their place, leaves it to the next.
impl Drop for Place {
    fn drop(&mut self) {
        self.gate.line().leave(self.number, &self.asks);
    }
}

impl Line {
    /// Lets those go who may.
    fn go_on(&mut self) {
        while self.under_way.len() < self.places {
            let Some(next) = self.next() else {
                return;
            };
            self.under_way.insert(next.number);
            match next.asks {
                Asks::Ordinary => self.ordinary += 1,
                Asks::First(who) => *self.of.entry(who).or_default() += 1,
            }
            // Whoever isn't there any more gives the place back when their `Place` goes.
            let _ = next.tell.send(());
        }
    }

    fn next(&mut self) -> Option<Waiting> {
        let theirs = |asks: &Asks| match asks {
            Asks::First(who) => self.of.get(who).copied().unwrap_or(0),
            Asks::Ordinary => 0,
        };
        let newest = self
            .first
            .iter()
            .enumerate()
            .rev()
            .map(|(at, one)| (at, theirs(&one.asks)))
            .filter(|(_, theirs)| *theirs + 1 < self.places)
            .min_by_key(|(_, theirs)| *theirs);
        if let Some((at, _)) = newest {
            return self.first.remove(at);
        }
        if self.ordinary + 1 < self.places {
            return self.waiting.pop_front();
        }

        None
    }

    fn leave(&mut self, number: u64, asks: &Asks) {
        if self.under_way.remove(&number) {
            match asks {
                Asks::Ordinary => self.ordinary -= 1,
                Asks::First(who) => {
                    if let Some(theirs) = self.of.get_mut(who) {
                        *theirs -= 1;
                        if *theirs == 0 {
                            self.of.remove(who);
                        }
                    }
                }
            }
            self.go_on();
        } else {
            let wait = match asks {
                Asks::Ordinary => &mut self.waiting,
                Asks::First(_) => &mut self.first,
            };
            wait.retain(|one| one.number != number);
        }
    }
}

impl Gate {
    fn new(places: usize) -> Self {
        let line = Line {
            places: places.max(2),
            ..Line::default()
        };

        Self {
            places,
            line: Mutex::new(line),
        }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stands in the line, and says when it is one's turn.
    fn stand(self: &Arc<Self>, asks: Asks) -> Option<(Place, oneshot::Receiver<()>)> {
        let (tell, told) = oneshot::channel();
        let mut line = self.line();
        line.last_number += 1;
        let number = line.last_number;
        let waiting = Waiting {
            number,
            asks: asks.clone(),
            tell,
        };
        if asks == Asks::Ordinary {
            if line.waiting.len() >= MOST_WAITING {
                return None;
            }
            line.waiting.push_back(waiting);
        } else {
            if line.first.len() >= MOST_WAITING {
                line.first.pop_front();
            }
            line.first.push_back(waiting);
        }
        line.go_on();
        drop(line);
        let place = Place {
            gate: Arc::clone(self),
            number,
            asks,
        };

        Some((place, told))
    }

    /// Waits until the ordinary mails have rested. One that is under way may make it longer.
    async fn rested(&self) {
        loop {
            let until = self.line().rests;
            match until.filter(|until| *until > Instant::now()) {
                Some(until) => tokio::time::sleep_until(until).await,
                None => return,
            }
        }
    }
}

impl Gates {
    /// A place at the connection `id`, which sends `places` mails at once, or `None` when there was
    /// none `within` the time.
    pub(crate) async fn place(&self, id: i64, places: usize, asks: Asks, within: Duration) -> Option<Place> {
        let gate = self.gate(id, places.clamp(1, MOST_PLACES));
        let is_ordinary = asks == Asks::Ordinary;
        let (place, told) = gate.stand(asks)?;
        let turn = async {
            told.await.ok()?;
            if is_ordinary {
                gate.rested().await;
            }
            Some(())
        };

        tokio::time::timeout(within, turn).await.ok()?.map(|()| place)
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

    /// A private mail to an address nobody else has one for.
    fn a_code() -> Asks {
        static NTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

        to(&NTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string())
    }

    fn to(who: &str) -> Asks {
        Asks::First(who.to_owned())
    }

    #[tokio::test]
    async fn one_place_is_kept_for_private_mails() {
        let gates = Gates::default();
        let ordinary = || gates.place(1, 3, Asks::Ordinary, SOON);
        let (first, second) = (ordinary().await, ordinary().await);
        assert!(first.is_some() && second.is_some());
        assert!(ordinary().await.is_none(), "the third place isn't an ordinary mail's");
        let private = gates.place(1, 3, a_code(), SOON).await;
        assert!(private.is_some());
        assert!(gates.place(1, 3, a_code(), SOON).await.is_none(), "there are three");
        assert!(
            gates.place(2, 3, Asks::Ordinary, SOON).await.is_some(),
            "each connection has its own"
        );

        drop(first);
        assert!(ordinary().await.is_some());
        drop((second, private));
    }

    #[tokio::test]
    async fn at_a_connection_with_one_place_a_private_mail_goes_beside_the_others() {
        let gates = Gates::default();
        let under_way = gates.place(1, 1, Asks::Ordinary, SOON).await.unwrap();
        assert!(
            gates.place(1, 1, Asks::Ordinary, SOON).await.is_none(),
            "one after the other"
        );
        let private = gates.place(1, 1, a_code(), SOON).await;
        assert!(private.is_some());
        assert!(
            gates.place(1, 1, a_code(), SOON).await.is_none(),
            "there is one beside it"
        );
        drop(under_way);
        assert!(gates.place(1, 1, Asks::Ordinary, SOON).await.is_some());
    }

    #[tokio::test]
    async fn a_service_that_was_asked_too_often_gets_private_mails_for_a_second() {
        let gates = Gates::default();
        let place = gates.place(1, 5, Asks::Ordinary, SOON).await.unwrap();
        place.rest();
        assert!(gates.place(1, 5, Asks::Ordinary, SOON).await.is_none());
        assert!(gates.place(1, 5, a_code(), SOON).await.is_some());
        assert!(
            gates.place(2, 5, Asks::Ordinary, SOON).await.is_some(),
            "it is this one's alone"
        );
        assert!(gates.place(1, 5, Asks::Ordinary, REST * 2).await.is_some());
    }

    #[tokio::test]
    async fn a_mail_too_many_is_told_at_once() {
        let gates = Arc::new(Gates::default());
        let held = gates.place(1, 2, Asks::Ordinary, SOON).await.unwrap();
        let mut waiting = Vec::new();
        for _ in 0..MOST_WAITING {
            let gates = Arc::clone(&gates);
            waiting.push(tokio::spawn(async move {
                gates
                    .place(1, 2, Asks::Ordinary, Duration::from_secs(5))
                    .await
                    .is_some()
            }));
        }
        tokio::time::sleep(SOON).await;
        let begun = std::time::Instant::now();
        assert!(
            gates
                .place(1, 2, Asks::Ordinary, Duration::from_secs(5))
                .await
                .is_none()
        );
        assert!(begun.elapsed() < Duration::from_secs(1));
        assert!(
            gates.place(1, 2, a_code(), SOON).await.is_some(),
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
        let _held = gates.place(1, 2, Asks::Ordinary, SOON).await.unwrap();
        assert!(gates.place(1, 2, Asks::Ordinary, SOON).await.is_none());
        assert!(gates.place(1, 5, Asks::Ordinary, SOON).await.is_some());
    }

    /// Those that wait for one place, in the order they get it. Each is there before the next one comes.
    async fn order(gates: &Arc<Gates>, places: usize, asks: Vec<(&'static str, Asks)>) -> Vec<&'static str> {
        let went = Arc::new(Mutex::new(Vec::new()));
        let mut waiting = Vec::new();
        for (name, asks) in asks {
            let (gates, went) = (Arc::clone(gates), Arc::clone(&went));
            waiting.push(tokio::spawn(async move {
                let place = gates.place(1, places, asks, Duration::from_secs(5)).await;
                went.lock().unwrap().push(name);
                tokio::time::sleep(SOON).await;
                drop(place);
            }));
            tokio::task::yield_now().await;
        }
        for one in waiting {
            one.await.unwrap();
        }

        Arc::into_inner(went).unwrap().into_inner().unwrap()
    }

    #[tokio::test]
    async fn of_the_private_mails_that_wait_the_newest_goes_first() {
        let gates = Arc::new(Gates::default());
        let (one, other) = (
            gates.place(1, 2, a_code(), SOON).await,
            gates.place(1, 2, a_code(), SOON).await,
        );
        assert!(one.is_some() && other.is_some());
        let release = async {
            tokio::time::sleep(SOON).await;
            drop(one);
        };
        let mails = vec![
            ("old", a_code()),
            ("ordinary", Asks::Ordinary),
            ("newer", a_code()),
            ("newest", a_code()),
        ];
        let (went, ()) = tokio::join!(order(&gates, 2, mails), release);
        assert_eq!(went, ["newest", "newer", "old", "ordinary"]);
        drop(other);
    }

    #[tokio::test]
    async fn an_address_with_one_under_way_stands_behind_the_others_and_never_has_all_places() {
        let gates = Arc::new(Gates::default());
        let two = [
            gates.place(1, 3, to("ada"), SOON).await.unwrap(),
            gates.place(1, 3, to("ada"), SOON).await.unwrap(),
        ];
        assert!(
            gates.place(1, 3, to("ada"), SOON).await.is_none(),
            "the third is for others"
        );
        let bo = gates.place(1, 3, to("bo"), SOON).await.unwrap();
        let release = async {
            tokio::time::sleep(SOON).await;
            drop(bo);
            drop(two);
        };
        let mails = vec![("bo", to("bo")), ("ada", to("ada")), ("ada again", to("ada"))];
        let (went, ()) = tokio::join!(order(&gates, 3, mails), release);
        assert_eq!(went[0], "bo");
        let line = gates.gate(1, 3);
        let line = line.line();
        assert_eq!((line.under_way.len(), line.of.len(), line.first.len()), (0, 0, 0));
    }

    /// Not the newest, when their address has a place already and another one's has none.
    #[tokio::test]
    async fn an_address_that_has_no_place_goes_before_a_newer_mail_to_one_that_has() {
        let gates = Arc::new(Gates::default());
        let mut held = Vec::new();
        for who in ["ada", "bo", "cy", "dee"] {
            held.push(gates.place(1, 4, to(who), SOON).await.unwrap());
        }
        let release = async {
            tokio::time::sleep(SOON).await;
            held.pop();
        };
        let mails = vec![("eve", to("eve")), ("ada again", to("ada"))];
        let (went, ()) = tokio::join!(order(&gates, 4, mails), release);
        assert_eq!(went, ["eve", "ada again"]);
    }

    #[tokio::test]
    async fn one_private_mail_too_many_sends_the_oldest_away() {
        let gates = Arc::new(Gates::default());
        let held = [
            gates.place(1, 2, a_code(), SOON).await,
            gates.place(1, 2, a_code(), SOON).await,
        ];
        let wait =
            |gates: Arc<Gates>| async move { gates.place(1, 2, a_code(), Duration::from_secs(5)).await.is_some() };
        let oldest = tokio::spawn(wait(Arc::clone(&gates)));
        tokio::task::yield_now().await;
        let others: Vec<_> = (0..MOST_WAITING)
            .map(|_| tokio::spawn(wait(Arc::clone(&gates))))
            .collect();
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), oldest)
                .await
                .unwrap()
                .unwrap()
        );
        drop(held);
        for one in others {
            assert!(one.await.unwrap());
        }
    }

    /// Whoever stops waiting takes no place with them, also when their turn came in that moment.
    #[tokio::test]
    async fn who_leaves_leaves_the_place_to_the_next() {
        let gates = Arc::new(Gates::default());
        for _ in 0..200 {
            let held = [
                gates.place(1, 2, a_code(), SOON).await,
                gates.place(1, 2, a_code(), SOON).await,
            ];
            let waits = tokio::spawn({
                let gates = Arc::clone(&gates);
                async move { gates.place(1, 2, a_code(), Duration::from_micros(300)).await.is_some() }
            });
            tokio::time::sleep(Duration::from_micros(250)).await;
            drop(held);
            waits.await.unwrap();
        }
        let line = gates.gate(1, 2);
        let line = line.line();
        assert_eq!((line.under_way.len(), line.first.len(), line.ordinary), (0, 0, 0));
    }
}
