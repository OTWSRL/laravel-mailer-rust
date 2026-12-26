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
//! Of one kind the pages of the application take turns as well, so a flood of one page's mails holds up that page's own.
//! Which page a mail is from nobody can tell but whoever wrote it: they name its [`Line`](otwdesign_admin::mail::Line).
//! A mail without one goes by its subject, without the numbers in it: a page's mails have the same one. Where a page
//! puts a stranger's words there, each looks like a page that wasn't seen before, and those have one turn together.
//!
//! Among the first two kinds the newest goes first: somebody is there who waits for it, and of the oldest nobody
//! knows. One whose address has none under way goes before one whose address has, and no address has all places.
//!
//! Some services count by the second instead, and say so when they are asked too often. Then all but the first kind
//! rest for a second, and what the service takes next is for those.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::Instant;

/// The most places a connection can have.
pub(crate) const MOST_PLACES: usize = 100;

/// How many mails of each kind wait at one connection. With one more, the page that has the most of them loses one,
/// which is told so at once: it would wait in vain, and the memory they wait in is everybody's.
const MOST_WAITING: usize = 200;

/// How many pages are known by the subject of their mails, those that had their turn last. The others have one turn
/// together, so nobody who makes up subjects puts more than so many turns before anybody's.
const MOST_KNOWN: usize = 16;

/// How many lines have a name. Names stand in programs, and so many are in none.
const MOST_NAMED: usize = 100;

/// As much of a subject says which page it is from.
const SUBJECT: usize = 200;

/// How long all but the awaited mails rest after the service was asked too often.
const REST: Duration = Duration::from_secs(1);

/// How long a mail does before it is tried again.
const PAUSE: Duration = Duration::from_millis(500);

/// The gates of the connections that were used since the application started.
#[derive(Default)]
pub(crate) struct Gates {
    gates: Mutex<HashMap<i64, Arc<Gate>>>,
}

/// Tells pages by the subjects of their mails, in this copy of the application.
#[derive(Default)]
pub(crate) struct Subjects(RandomState);

#[derive(Default)]
struct Gate(Mutex<Queue>);

/// Which mail asks for a place.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Asks {
    Ordinary(Page),
    /// With the address it is for.
    Private(String, Page),
    Awaited(String),
}

/// Which page of the application a mail is from, as far as that can be told.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Page {
    /// By the name its line was given.
    Named(String),
    /// By its subject.
    Like(u64),
}

impl Asks {
    /// Whether it goes through the places that everybody can fill.
    const fn is_anybodys(&self) -> bool {
        !matches!(self, Self::Awaited(_))
    }

    /// The address it is for, of a kind that lets no address have all places.
    fn whom(&self) -> Option<&str> {
        match self {
            Self::Ordinary(_) => None,
            Self::Private(whom, _) | Self::Awaited(whom) => Some(whom),
        }
    }

    const fn page(&self) -> Option<&Page> {
        match self {
            Self::Ordinary(page) | Self::Private(_, page) => Some(page),
            Self::Awaited(_) => None,
        }
    }
}

#[derive(Default)]
struct Queue {
    /// How many mails the connection says it sends at once, and how many may be under way here.
    said: usize,
    places: usize,
    /// Those that are, and which of them stood beside more than the connection says.
    under_way: BTreeMap<u64, bool>,
    /// How many of them are in the places for everybody.
    anybodys: usize,
    ordinary: Kind,
    private: Kind,
    awaited: Kind,
    /// Whether the last place for everybody went to a private mail.
    was_private: bool,
    last_number: u64,
    /// Until when all but the awaited mails rest.
    rests: Option<Instant>,
}

/// The mails of one kind.
#[derive(Default)]
struct Kind {
    /// Those that wait, the oldest first.
    waiting: VecDeque<Waiting>,
    /// How many are under way to each address.
    of: HashMap<String, usize>,
    /// When each page had its last turn, counted in turns.
    named: HashMap<String, u64>,
    known: HashMap<u64, u64>,
    /// The same of all the others together.
    strange: u64,
    turns: u64,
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
    /// The service was asked too often: all but the awaited mails rest. Not where it had more mails from here at once
    /// than the connection says it takes: that was this gate's doing, and the others have no part in it.
    pub(crate) fn rest(&self) {
        let mut queue = self.gate.queue();
        if queue.under_way.get(&self.number) != Some(&true) {
            queue.rests = Some(Instant::now() + REST);
        }
    }

    /// Waits until this mail may be tried again, or until `end`, and says whether there is time for it then.
    pub(crate) async fn may_go_again(&self, end: Instant) -> bool {
        let rested = async {
            tokio::time::sleep(PAUSE).await;
            if self.asks.is_anybodys() {
                self.gate.rested().await;
            }
        };

        tokio::time::timeout_at(end, rested).await.is_ok() && Instant::now() + PAUSE < end
    }
}

/// Whoever stops waiting, or goes on without their place, leaves it to the next.
impl Drop for Place {
    fn drop(&mut self) {
        self.gate.queue().leave(self.number, &self.asks);
    }
}

impl Kind {
    /// The page of `asks`, or `None` for one that wasn't seen before.
    fn known<'a>(&self, asks: &'a Asks) -> Option<&'a Page> {
        asks.page().filter(|page| match page {
            Page::Named(_) => true,
            Page::Like(subject) => self.known.contains_key(subject),
        })
    }

    /// When the page of `asks` had its last turn. A name that is new had none.
    fn last_turn(&self, asks: &Asks) -> u64 {
        match self.known(asks) {
            Some(Page::Named(name)) => self.named.get(name).copied().unwrap_or(0),
            Some(Page::Like(subject)) => self.known.get(subject).copied().unwrap_or(self.strange),
            None => self.strange,
        }
    }

    /// Where the one stands whose turn it is: one of the page that waited longest for a turn, and of those the newest or
    /// the oldest, of the addresses that have the fewest under way. An address has `most` of them, or one.
    fn next(&self, is_newest: bool, most: usize) -> Option<usize> {
        let mut next: Option<((u64, usize), usize)> = None;
        for (at, one) in self.waiting.iter().enumerate() {
            let theirs = one.asks.whom().and_then(|whom| self.of.get(whom)).copied().unwrap_or(0);
            if theirs >= most.max(1) {
                continue;
            }
            let rank = (self.last_turn(&one.asks), theirs);
            if next.is_none_or(|(best, _)| rank < best || is_newest && rank == best) {
                next = Some((rank, at));
            }
        }

        next.map(|(_, at)| at)
    }

    /// The one that stands at `at` goes, and its page had its turn.
    fn take(&mut self, at: usize) -> Option<Waiting> {
        let next = self.waiting.remove(at)?;
        if let Some(whom) = next.asks.whom() {
            *self.of.entry(whom.to_owned()).or_default() += 1;
        }
        self.turns += 1;
        match next.asks.page() {
            Some(Page::Named(name)) => {
                if self.named.len() >= MOST_NAMED && !self.named.contains_key(name) {
                    self.named.clear();
                }
                self.named.insert(name.clone(), self.turns);
            }
            Some(Page::Like(subject)) => {
                if self.known.insert(*subject, self.turns).is_none() {
                    self.strange = self.turns;
                }
                if self.known.len() > MOST_KNOWN {
                    let oldest = self.known.iter().min_by_key(|(_, turn)| **turn).map(|(page, _)| *page);
                    oldest.map(|page| self.known.remove(&page));
                }
            }
            None => {}
        }

        Some(next)
    }

    /// One that was under way isn't any more.
    fn is_over(&mut self, asks: &Asks) {
        let Some(whom) = asks.whom() else {
            return;
        };
        if let Some(theirs) = self.of.get_mut(whom) {
            *theirs -= 1;
            if *theirs == 0 {
                self.of.remove(whom);
            }
        }
    }

    /// With more than there is room for, the page with the most of them loses one, and so the one whose turn comes
    /// last: its oldest, or its newest where the oldest goes first.
    fn make_room(&mut self, is_newest: bool) {
        if self.waiting.len() <= MOST_WAITING {
            return;
        }
        let mut many: HashMap<Option<&Page>, usize> = HashMap::new();
        for one in &self.waiting {
            *many.entry(self.known(&one.asks)).or_default() += 1;
        }
        let Some((most, _)) = many.into_iter().max_by_key(|(_, many)| *many) else {
            return;
        };
        let is_of_it = |one: &Waiting| self.known(&one.asks) == most;
        let last = if is_newest {
            self.waiting.iter().position(is_of_it)
        } else {
            self.waiting.iter().rposition(is_of_it)
        };
        last.map(|at| self.waiting.remove(at));
    }
}

impl Queue {
    /// Lets those go who may.
    fn go_on(&mut self) {
        while self.under_way.len() < self.places {
            let Some(next) = self.next() else {
                return;
            };
            self.under_way.insert(next.number, false);
            if self.under_way.len() > self.said {
                self.under_way.values_mut().for_each(|is_beside| *is_beside = true);
            }
            self.anybodys += usize::from(next.asks.is_anybodys());
            // Whoever isn't there any more gives the place back when their `Place` goes.
            let _ = next.tell.send(());
        }
    }

    fn next(&mut self) -> Option<Waiting> {
        let for_everybody = self.places - 1;
        if let Some(at) = self.awaited.next(true, for_everybody) {
            return self.awaited.take(at);
        }
        if self.anybodys >= for_everybody {
            return None;
        }
        let is_anothers_turn = self.was_private && !self.ordinary.waiting.is_empty();
        let private = self.private.next(true, for_everybody - 1).filter(|_| !is_anothers_turn);
        self.was_private = private.is_some();
        if let Some(at) = private {
            return self.private.take(at);
        }

        self.ordinary.take(self.ordinary.next(false, 1)?)
    }

    fn leave(&mut self, number: u64, asks: &Asks) {
        if self.under_way.remove(&number).is_none() {
            self.kind_of(asks).waiting.retain(|one| one.number != number);
            return;
        }
        self.anybodys -= usize::from(asks.is_anybodys());
        self.kind_of(asks).is_over(asks);
        self.go_on();
    }

    const fn kind_of(&mut self, asks: &Asks) -> &mut Kind {
        match asks {
            Asks::Ordinary(_) => &mut self.ordinary,
            Asks::Private(..) => &mut self.private,
            Asks::Awaited(_) => &mut self.awaited,
        }
    }
}

impl Gate {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stands in the line for one of `places`, and says when it is one's turn.
    fn stand(self: &Arc<Self>, places: usize, asks: Asks) -> (Place, oneshot::Receiver<()>) {
        let (tell, told) = oneshot::channel();
        let mut queue = self.queue();
        queue.said = places.clamp(1, MOST_PLACES);
        queue.places = queue.said.max(2);
        queue.last_number += 1;
        let number = queue.last_number;
        let kind = queue.kind_of(&asks);
        kind.waiting.push_back(Waiting {
            number,
            asks: asks.clone(),
            tell,
        });
        kind.make_room(!matches!(asks, Asks::Ordinary(_)));
        queue.go_on();
        drop(queue);

        let gate = Arc::clone(self);
        (Place { gate, number, asks }, told)
    }

    /// Waits until the mails have rested. One that is under way may make it longer.
    async fn rested(&self) {
        loop {
            let until = self.queue().rests;
            match until.filter(|until| *until > Instant::now()) {
                Some(until) => tokio::time::sleep_until(until).await,
                None => return,
            }
        }
    }
}

impl Subjects {
    /// The page whose mails stand in the line called `name`, or else have this `subject`.
    pub(crate) fn page(&self, name: Option<String>, subject: &str) -> Page {
        name.map_or_else(
            || {
                let letters = subject.chars().take(SUBJECT).filter(|letter| !letter.is_numeric());

                Page::Like(self.0.hash_one(letters.collect::<String>()))
            },
            Page::Named,
        )
    }
}

impl Gates {
    /// A place at the connection `id`, which sends `places` mails at once, or `None` when there was
    /// none `within` the time.
    pub(crate) async fn place(&self, id: i64, places: usize, asks: Asks, within: Duration) -> Option<Place> {
        let gate = self.gate(id);
        let is_anybodys = asks.is_anybodys();
        let (place, told) = gate.stand(places, asks);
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
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);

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
        Asks::Private(who.to_owned(), Page::Like(0))
    }

    fn an_order() -> Asks {
        Asks::Ordinary(Page::Like(0))
    }

    #[tokio::test]
    async fn one_place_is_kept_for_mails_that_are_waited_for() {
        let gates = Gates::default();
        let ordinary = || gates.place(1, 3, an_order(), SOON);
        let (first, second) = (ordinary().await, ordinary().await);
        assert!(first.is_some() && second.is_some());
        assert!(ordinary().await.is_none(), "the third place isn't an ordinary mail's");
        let link = gates.place(1, 3, a_link("cy"), SOON).await;
        assert!(link.is_none(), "nor that of a mail that anybody can have sent");
        let code = gates.place(1, 3, a_code(), SOON).await;
        assert!(code.is_some());
        assert!(gates.place(1, 3, a_code(), SOON).await.is_none(), "there are three");
        assert!(
            gates.place(2, 3, an_order(), SOON).await.is_some(),
            "each connection has its own"
        );

        drop(first);
        assert!(ordinary().await.is_some());
        drop((second, code));
    }

    #[tokio::test]
    async fn at_a_connection_with_one_place_a_code_goes_beside_the_others() {
        let gates = Gates::default();
        let under_way = gates.place(1, 1, an_order(), SOON).await.unwrap();
        assert!(
            gates.place(1, 1, an_order(), SOON).await.is_none(),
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
        assert!(gates.place(1, 1, an_order(), SOON).await.is_some());
    }

    #[tokio::test]
    async fn a_service_that_was_asked_too_often_gets_codes_alone_for_a_second() {
        let gates = Gates::default();
        let place = gates.place(1, 5, an_order(), SOON).await.unwrap();
        place.rest();
        assert!(gates.place(1, 5, an_order(), SOON).await.is_none());
        assert!(gates.place(1, 5, a_link("cy"), SOON).await.is_none());
        assert!(gates.place(1, 5, a_code(), SOON).await.is_some());
        assert!(
            gates.place(2, 5, an_order(), SOON).await.is_some(),
            "it is this one's alone"
        );
        assert!(gates.place(1, 5, an_order(), REST * 2).await.is_some());
    }

    #[tokio::test]
    async fn a_mail_too_many_is_told_at_once() {
        let gates = Arc::new(Gates::default());
        let held = gates.place(1, 2, an_order(), SOON).await.unwrap();
        let mut waiting = Vec::new();
        for _ in 0..MOST_WAITING {
            let gates = Arc::clone(&gates);
            waiting.push(tokio::spawn(async move {
                gates.place(1, 2, an_order(), Duration::from_secs(5)).await.is_some()
            }));
        }
        all_stand(&gates, MOST_WAITING).await;
        let begun = std::time::Instant::now();
        assert!(gates.place(1, 2, an_order(), Duration::from_secs(5)).await.is_none());
        assert!(begun.elapsed() < Duration::from_secs(4));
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
        let _held = gates.place(1, 2, an_order(), SOON).await.unwrap();
        assert!(gates.place(1, 2, an_order(), SOON).await.is_none());
        let _other = gates.place(1, 3, an_order(), SOON).await.unwrap();
        // Those that are under way are counted, whatever the number was when they came.
        assert!(gates.place(1, 3, an_order(), SOON).await.is_none());
        assert!(gates.place(1, 2, an_order(), SOON).await.is_none());
        let _third = gates.place(1, 5, an_order(), SOON).await.unwrap();
        // A smaller number, too.
        assert!(gates.place(1, 4, an_order(), SOON).await.is_none());
        assert!(gates.place(1, 5, an_order(), SOON).await.is_some());
    }

    /// Returns once `many` mails stand in the line of the first connection.
    async fn all_stand(gates: &Gates, many: usize) {
        loop {
            {
                let gate = gates.gate(1);
                let line = gate.queue();
                if line.ordinary.waiting.len() + line.private.waiting.len() + line.awaited.waiting.len() == many {
                    return;
                }
            }
            tokio::task::yield_now().await;
        }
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
            all_stand(&gates, 4).await;
            drop(one);
        };
        let mails = vec![
            ("old", a_code()),
            ("ordinary", an_order()),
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
            all_stand(&gates, 3).await;
            drop(bo);
            drop(two);
        };
        let mails = vec![("bo", to("bo")), ("ada", to("ada")), ("ada again", to("ada"))];
        let (went, ()) = tokio::join!(order(&gates, 3, mails), release);
        assert_eq!(went[0], "bo");
        let line = gates.gate(1);
        let line = line.queue();
        assert_eq!(
            (line.under_way.len(), line.awaited.of.len(), line.awaited.waiting.len()),
            (0, 0, 0)
        );
    }

    /// Whoever sends a thousand of one kind keeps the other waiting for one mail's time.
    #[tokio::test]
    async fn private_and_ordinary_mails_that_wait_take_turns() {
        for places in [1, 2] {
            let gates = Arc::new(Gates::default());
            let held = gates.place(1, places, an_order(), SOON).await;
            assert!(held.is_some());
            let release = async {
                all_stand(&gates, 5).await;
                drop(held);
            };
            let mails = vec![
                ("an order", an_order()),
                ("a note", an_order()),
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

    /// A private mail from a page: by its subject, or by the name of its line.
    fn from(gates: &Subjects, who: &str, subject: &str, name: Option<&str>) -> Asks {
        Asks::Private(who.to_owned(), gates.page(name.map(ToOwned::to_owned), subject))
    }

    /// Whoever floods one page holds up the mails of that page, and of no other.
    #[tokio::test]
    async fn the_pages_of_one_kind_take_turns() {
        for is_private in [true, false] {
            let gates = Arc::new(Gates::default());
            let subjects = Subjects::default();
            let held = gates.place(1, 2, an_order(), SOON).await;
            let asks = |who: usize, subject: &str| {
                let page = subjects.page(None, subject);
                if is_private {
                    Asks::Private(who.to_string(), page)
                } else {
                    Asks::Ordinary(page)
                }
            };
            let release = async {
                all_stand(&gates, 33).await;
                drop(held);
            };
            let mut mails = vec![
                ("lost", asks(0, "Choose a new password")),
                ("invoice", asks(1, "Invoice 17")),
                ("invoice 2", asks(2, "Invoice 18")),
            ];
            mails.extend((0..30).map(|nth| ("flood", asks(10 + nth, &format!("Your table for {nth}")))));
            let (went, ()) = tokio::join!(order(&gates, 2, mails), release);
            let honest = went.iter().rposition(|one| *one != "flood").unwrap();
            assert!(honest < 7, "{is_private}: {went:?}");
        }
    }

    /// With a stranger's words in the subject each mail looks like a page of its own.
    #[tokio::test]
    async fn made_up_subjects_have_one_turn_together() {
        let gates = Arc::new(Gates::default());
        let subjects = Subjects::default();
        let asks = |who: &str, subject: &str, name| from(&subjects, who, subject, name);
        // Its page had a turn already.
        drop(
            gates
                .place(1, 2, asks("eve", "Choose a new password", None), SOON)
                .await
                .unwrap(),
        );
        let held = gates.place(1, 2, an_order(), SOON).await;
        let release = async {
            all_stand(&gates, 32).await;
            drop(held);
        };
        let made_up = |nth: usize| asks(&nth.to_string(), &format!("{} wrote", "x".repeat(nth + 1)), None);
        let mut mails = vec![
            ("lost", asks("ada", "Choose a new password", None)),
            ("named", asks("bo", "x wrote to you", Some("shop.orders"))),
        ];
        mails.extend((0..30).map(|nth| ("flood", made_up(nth))));
        let (went, ()) = tokio::join!(order(&gates, 2, mails), release);
        let at = |name: &str| went.iter().position(|one| *one == name).unwrap();
        assert!(at("lost") < 4 && at("named") < 4, "{went:?}");
    }

    /// Where too many wait, those are sent away whose page has the most.
    #[tokio::test]
    async fn a_flood_sends_its_own_mails_away_and_no_other_pages() {
        for is_private in [true, false] {
            let gates = Arc::new(Gates::default());
            let subjects = Subjects::default();
            let asks = |who: usize, subject: &str| {
                let page = subjects.page(None, subject);
                if is_private {
                    Asks::Private(who.to_string(), page)
                } else {
                    Asks::Ordinary(page)
                }
            };
            // The flooded page is known by the first of its mails that goes.
            drop(gates.place(1, 2, asks(0, "Your table"), SOON).await.unwrap());
            let held = gates.place(1, 2, an_order(), SOON).await;
            let wait = |asks: Asks| {
                let gates = Arc::clone(&gates);

                tokio::spawn(async move { gates.place(1, 2, asks, Duration::from_secs(5)).await.is_some() })
            };
            let first = wait(asks(0, "Invoice 17"));
            tokio::task::yield_now().await;
            let flood: Vec<_> = (1..=2 * MOST_WAITING)
                .map(|nth| wait(asks(nth, "Your table")))
                .collect();
            tokio::task::yield_now().await;
            let last = wait(asks(9_999, "Invoice 18"));
            let all = 4 + 2 * MOST_WAITING;
            while gates.gate(1).queue().last_number < all as u64 {
                tokio::task::yield_now().await;
            }
            let waits = {
                let gate = gates.gate(1);
                let line = gate.queue();
                line.private.waiting.len() + line.ordinary.waiting.len()
            };
            assert_eq!(waits, MOST_WAITING, "{is_private}");
            drop(held);
            assert!(first.await.unwrap() && last.await.unwrap(), "{is_private}");
            let mut went = 0;
            for one in flood {
                went += usize::from(one.await.unwrap());
            }
            assert_eq!(went, MOST_WAITING - 2, "{is_private}");
        }
    }

    /// A code stands beside the one mail that the connection says it takes. When the server turns either away, that
    /// was to be expected, and nobody else rests for it.
    #[tokio::test]
    async fn nobody_rests_for_a_code_that_stands_beside_the_one_place() {
        let gates = Gates::default();
        let order = gates.place(1, 1, an_order(), SOON).await.unwrap();
        let code = gates.place(1, 1, a_code(), SOON).await.unwrap();
        order.rest();
        code.rest();
        drop((order, code));
        let next = gates.place(1, 1, an_order(), SOON).await.unwrap();
        next.rest();
        drop(next);
        assert!(gates.place(1, 1, an_order(), SOON).await.is_none(), "it was alone");
    }

    /// A service that says it was asked too often isn't asked again by a private mail before it has rested.
    #[tokio::test]
    async fn all_but_a_code_rest_before_they_are_tried_again() {
        let gates = Gates::default();
        for (asks, least) in [(an_order(), REST), (a_link("ada"), REST), (a_code(), PAUSE)] {
            let place = gates.place(1, 5, asks, REST * 2).await.unwrap();
            place.rest();
            let begun = Instant::now();
            assert!(place.may_go_again(begun + Duration::from_secs(5)).await);
            assert!(
                begun.elapsed() >= least && begun.elapsed() < least + PAUSE,
                "{:?}",
                place.asks
            );
            assert!(
                !place.may_go_again(Instant::now() + PAUSE).await,
                "there is no time left for it"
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
        let line = line.queue();
        assert_eq!(
            (line.under_way.len(), line.awaited.waiting.len(), line.anybodys),
            (0, 0, 0)
        );
    }
}
