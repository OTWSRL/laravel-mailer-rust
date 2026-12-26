//! How many mails one connection sends at once, and who goes first.
//!
//! A mail server takes a few calls at a time from one sender and turns the others away. So whoever can make the
//! application send mail could fill that room, and nobody's sign-in code would leave. Here each connection has as
//! many places as its server takes, in each copy of the application, and who can cause a mail says which it gets:
//!
//! - **A mail that is waited for** ([`Awaited`](otwdesign_admin::mail::Awaited)) goes before all others, and the last
//!   place is kept for these alone. Nobody can have one sent who hasn't shown who they are. Where a connection has a
//!   single place it goes beside the mail that has it: a server that takes no second call says so.
//! - **A private mail** is a link or a code for one person, but it may be a page for everybody that sends it. It goes
//!   before the ordinary ones, and when some of these wait too they take turns. So a flood of either keeps the other
//!   waiting for one mail's time and no longer.
//! - **All others** go in the order they came.
//!
//! Among the first two kinds the newest goes first: somebody is there who waits for it, and of the oldest nobody
//! knows. One whose address has none under way goes before one whose address has, and no address has all places.
//!
//! Some services count by the second instead, and say so when they are asked too often. Then all but the first kind
//! rest for a second, and what the service takes next is for those.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::Instant;

/// The most places a connection can have.
pub(crate) const MOST_PLACES: usize = 100;

/// How many mails of each kind wait at one connection. One ordinary mail more is told at once that there is no
/// room, and one more of another kind has the oldest of its kind told so: they would wait in vain, and the memory
/// they wait in is everybody's.
const MOST_WAITING: usize = 200;

/// How long all but the awaited mails rest after the service was asked too often.
const REST: Duration = Duration::from_secs(1);

/// How long an awaited one does, which goes before them.
const PAUSE: Duration = Duration::from_millis(500);

/// The gates of the connections that were used since the application started.
#[derive(Default)]
pub(crate) struct Gates(Mutex<HashMap<i64, Arc<Gate>>>);

#[derive(Default)]
struct Gate(Mutex<Line>);

/// Which mail asks for a place, and by the address it is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Asks {
    Ordinary,
    Private(String),
    Awaited(String),
}

impl Asks {
    /// Whether it goes through the places that everybody can fill.
    const fn is_anybodys(&self) -> bool {
        !matches!(self, Self::Awaited(_))
    }
}

#[derive(Default)]
struct Line {
    /// How many mails may be under way together, as the last one that came said.
    places: usize,
    under_way: HashSet<u64>,
    /// How many of them are in the places for everybody, and how many there are of each kind and address.
    anybodys: usize,
    of: HashMap<Asks, usize>,
    /// Those that wait, the oldest first.
    ordinary: VecDeque<Waiting>,
    private: VecDeque<Waiting>,
    awaited: VecDeque<Waiting>,
    /// Whether the last place for everybody went to a private mail.
    was_private: bool,
    last_number: u64,
    /// Until when all but the awaited mails rest.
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
    /// The service was asked too often: all but the awaited mails rest.
    pub(crate) fn rest(&self) {
        self.gate.line().rests = Some(Instant::now() + REST);
    }

    /// Waits until this mail may be tried again, or until `end`, and says whether there is time for it then.
    pub(crate) async fn may_go_again(&self, end: Instant) -> bool {
        let rested = async {
            if self.asks.is_anybodys() {
                self.gate.rested().await;
            } else {
                tokio::time::sleep(PAUSE).await;
            }
        };

        tokio::time::timeout_at(end, rested).await.is_ok() && Instant::now() + PAUSE < end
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
            self.anybodys += usize::from(next.asks.is_anybodys());
            *self.of.entry(next.asks).or_default() += 1;
            // Whoever isn't there any more gives the place back when their `Place` goes.
            let _ = next.tell.send(());
        }
    }

    fn next(&mut self) -> Option<Waiting> {
        if let Some(at) = self.newest(&self.awaited, self.places - 1) {
            return self.awaited.remove(at);
        }
        let for_everybody = self.places - 1;
        if self.anybodys >= for_everybody {
            return None;
        }
        let is_anothers_turn = self.was_private && !self.ordinary.is_empty();
        let private = self
            .newest(&self.private, for_everybody - 1)
            .filter(|_| !is_anothers_turn);
        self.was_private = private.is_some();
        match private {
            Some(at) => self.private.remove(at),
            None => self.ordinary.pop_front(),
        }
    }

    /// Where in `waiting` the one stands whose turn it is: the newest of those whose address has the fewest under
    /// way. An address has `most` places, or one.
    fn newest(&self, waiting: &VecDeque<Waiting>, most: usize) -> Option<usize> {
        waiting
            .iter()
            .enumerate()
            .rev()
            .map(|(at, one)| (at, self.of.get(&one.asks).copied().unwrap_or(0)))
            .filter(|(_, theirs)| *theirs < most.max(1))
            .min_by_key(|(_, theirs)| *theirs)
            .map(|(at, _)| at)
    }

    fn leave(&mut self, number: u64, asks: &Asks) {
        if !self.under_way.remove(&number) {
            self.line_of(asks).retain(|one| one.number != number);
            return;
        }
        self.anybodys -= usize::from(asks.is_anybodys());
        if let Some(theirs) = self.of.get_mut(asks) {
            *theirs -= 1;
            if *theirs == 0 {
                self.of.remove(asks);
            }
        }
        self.go_on();
    }

    const fn line_of(&mut self, asks: &Asks) -> &mut VecDeque<Waiting> {
        match asks {
            Asks::Ordinary => &mut self.ordinary,
            Asks::Private(_) => &mut self.private,
            Asks::Awaited(_) => &mut self.awaited,
        }
    }
}

impl Gate {
    fn line(&self) -> MutexGuard<'_, Line> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stands in the line for one of `places`, and says when it is one's turn.
    fn stand(self: &Arc<Self>, places: usize, asks: Asks) -> Option<(Place, oneshot::Receiver<()>)> {
        let (tell, told) = oneshot::channel();
        let mut line = self.line();
        line.places = places.clamp(2, MOST_PLACES);
        line.last_number += 1;
        let number = line.last_number;
        let waiting = Waiting {
            number,
            asks: asks.clone(),
            tell,
        };
        let line_of_it = line.line_of(&asks);
        if line_of_it.len() >= MOST_WAITING {
            if asks == Asks::Ordinary {
                return None;
            }
            line_of_it.pop_front();
        }
        line_of_it.push_back(waiting);
        line.go_on();
        drop(line);
        let place = Place {
            gate: Arc::clone(self),
            number,
            asks,
        };

        Some((place, told))
    }

    /// Waits until the mails have rested. One that is under way may make it longer.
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
        let gate = self.gate(id);
        let is_anybodys = asks.is_anybodys();
        let (place, told) = gate.stand(places, asks)?;
        let turn = async {
            told.await.ok()?;
            if is_anybodys {
                gate.rested().await;
            }
            Some(())
        };

        tokio::time::timeout(within, turn).await.ok()?.map(|()| place)
    }

    fn gate(&self, id: i64) -> Arc<Gate> {
        let mut gates = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        Arc::clone(gates.entry(id).or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(20);

    /// A mail that is waited for, to an address nobody else has one for.
    fn a_code() -> Asks {
        static NTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

        to(&NTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string())
    }

    fn to(who: &str) -> Asks {
        Asks::Awaited(who.to_owned())
    }

    /// A private mail that anybody can have sent.
    fn a_link(who: &str) -> Asks {
        Asks::Private(who.to_owned())
    }

    #[tokio::test]
    async fn one_place_is_kept_for_mails_that_are_waited_for() {
        let gates = Gates::default();
        let ordinary = || gates.place(1, 3, Asks::Ordinary, SOON);
        let (first, second) = (ordinary().await, ordinary().await);
        assert!(first.is_some() && second.is_some());
        assert!(ordinary().await.is_none(), "the third place isn't an ordinary mail's");
        let link = gates.place(1, 3, a_link("cy"), SOON).await;
        assert!(link.is_none(), "nor that of a mail that anybody can have sent");
        let code = gates.place(1, 3, a_code(), SOON).await;
        assert!(code.is_some());
        assert!(gates.place(1, 3, a_code(), SOON).await.is_none(), "there are three");
        assert!(
            gates.place(2, 3, Asks::Ordinary, SOON).await.is_some(),
            "each connection has its own"
        );

        drop(first);
        assert!(ordinary().await.is_some());
        drop((second, code));
    }

    #[tokio::test]
    async fn at_a_connection_with_one_place_a_code_goes_beside_the_others() {
        let gates = Gates::default();
        let under_way = gates.place(1, 1, Asks::Ordinary, SOON).await.unwrap();
        assert!(
            gates.place(1, 1, Asks::Ordinary, SOON).await.is_none(),
            "one after the other"
        );
        assert!(gates.place(1, 1, a_link("cy"), SOON).await.is_none());
        let code = gates.place(1, 1, a_code(), SOON).await;
        assert!(code.is_some());
        assert!(
            gates.place(1, 1, a_code(), SOON).await.is_none(),
            "there is one beside it"
        );
        drop(under_way);
        assert!(gates.place(1, 1, Asks::Ordinary, SOON).await.is_some());
    }

    #[tokio::test]
    async fn a_service_that_was_asked_too_often_gets_codes_alone_for_a_second() {
        let gates = Gates::default();
        let place = gates.place(1, 5, Asks::Ordinary, SOON).await.unwrap();
        place.rest();
        assert!(gates.place(1, 5, Asks::Ordinary, SOON).await.is_none());
        assert!(gates.place(1, 5, a_link("cy"), SOON).await.is_none());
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
            "a code isn't counted"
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
        let _other = gates.place(1, 3, Asks::Ordinary, SOON).await.unwrap();
        // Those that are under way are counted, whatever the number was when they came.
        assert!(gates.place(1, 3, Asks::Ordinary, SOON).await.is_none());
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
    async fn of_the_mails_that_are_waited_for_the_newest_goes_first() {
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
        let line = gates.gate(1);
        let line = line.line();
        assert_eq!((line.under_way.len(), line.of.len(), line.awaited.len()), (0, 0, 0));
    }

    /// Whoever sends a thousand of one kind keeps the other waiting for one mail's time.
    #[tokio::test]
    async fn private_and_ordinary_mails_that_wait_take_turns() {
        for places in [1, 2] {
            let gates = Arc::new(Gates::default());
            let held = gates.place(1, places, Asks::Ordinary, SOON).await;
            assert!(held.is_some());
            let release = async {
                tokio::time::sleep(SOON).await;
                drop(held);
            };
            let mails = vec![
                ("an order", Asks::Ordinary),
                ("a note", Asks::Ordinary),
                ("a link", a_link("ada")),
                ("another", a_link("bo")),
                ("the last", a_link("cy")),
            ];
            let (went, ()) = tokio::join!(order(&gates, places, mails), release);
            assert_eq!(
                went,
                ["the last", "an order", "another", "a note", "a link"],
                "{places}"
            );
        }
    }

    /// The address a stranger floods has places left for the one who gave a password there.
    #[tokio::test]
    async fn links_to_an_address_hold_back_neither_its_codes_nor_the_links_of_others() {
        let gates = Gates::default();
        let link = gates.place(1, 4, a_link("ada"), SOON).await.unwrap();
        let other = gates.place(1, 4, a_link("ada"), SOON).await.unwrap();
        assert!(gates.place(1, 4, a_link("ada"), SOON).await.is_none(), "two of three");
        assert!(gates.place(1, 4, to("ada"), SOON).await.is_some());
        assert!(gates.place(1, 4, a_link("bo"), SOON).await.is_some());
        drop((link, other));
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
    async fn one_code_too_many_sends_the_oldest_away() {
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
        let line = gates.gate(1);
        let line = line.line();
        assert_eq!((line.under_way.len(), line.awaited.len(), line.anybodys), (0, 0, 0));
    }
}
