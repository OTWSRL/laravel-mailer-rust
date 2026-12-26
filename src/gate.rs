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
//! Which page a mail is from nobody can tell but whoever wrote it, and only what stands in the program counts: the name
//! of its [`Line`](otwdesign_admin::mail::Line), which the application says at its start. **All mails without such a
//! name are one line,** so nobody who chooses the words of a mail gets more turns by it. Among themselves these go by
//! their subject, without the numbers in it: a page's mails have the same one. Where a page puts a stranger's words
//! there, each looks like a page that wasn't seen before, and those have one turn together. A flood of such mails leaves
//! nothing for the others without a name.
//!
//! Among the first two kinds the newest goes first: somebody is there who waits for it, and of the oldest nobody
//! knows. One whose address has none under way goes before one whose address has, and no address has all places.
//!
//! Some services count by the second instead, and say so when they are asked too often. Then all but the first kind
//! rest for a second, and what the service takes next is for those. But a service may say so of a single address, and
//! whoever writes that address into a form must not make the others rest. So one other mail asks meanwhile, the one
//! whose turn it is. When the service answers it, the rest is over. When it says the same to it, all go on resting, and
//! half a second later the next one asks.
//!
//! **A mail has its place only while the service is asked.** One that was told so stands in the line again, so nobody
//! fills the places with mails that a service takes nothing for.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::{Either, select};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

/// The most places a connection can have.
pub(crate) const MOST_PLACES: usize = 100;

/// How many mails of each kind wait at one connection. With one more, the page that has the most of them loses one,
/// which is told so at once: it would wait in vain, and the memory they wait in is everybody's.
const MOST_WAITING: usize = 200;

/// How many pages without a name are known by the subject of their mails, those that had their turn last. The others
/// have one turn together.
const MOST_KNOWN: usize = 16;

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
    /// Tells pages by the subjects of their mails, in this copy of the application.
    subjects: RandomState,
}

#[derive(Default)]
struct Gate {
    queue: Mutex<Queue>,
    /// Told when another mail may have a place earlier than those that wait were told.
    changed: Notify,
}

/// Which mail asks for a place.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Asks {
    Ordinary(Page),
    /// With the address it is for.
    Private(String, Page),
    Awaited(String),
}

/// Which page of the application a mail is from, as far as that can be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Page {
    /// By the name of its line, which stands in the program.
    Named(&'static str),
    /// By its subject.
    Like(u64),
}

/// What takes turns with others: a page with a name, or all those without one.
type Row = Option<&'static str>;

/// How soon a mail goes, the smaller the sooner: when its row and its page had their last turn, and how many are under
/// way to its address.
type Rank = ((u64, u64), usize);

impl Page {
    pub(crate) const fn row(self) -> Row {
        match self {
            Self::Named(name) => Some(name),
            Self::Like(_) => None,
        }
    }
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

    const fn page(&self) -> Option<Page> {
        match self {
            Self::Ordinary(page) | Self::Private(_, page) => Some(*page),
            Self::Awaited(_) => None,
        }
    }
}

#[derive(Default)]
struct Queue {
    /// How many mails the connection says it sends at once, and how many may be under way here.
    said: usize,
    places: usize,
    under_way: BTreeMap<u64, UnderWay>,
    /// How many of them are in the places for everybody.
    anybodys: usize,
    ordinary: Kind,
    private: Kind,
    awaited: Kind,
    /// Whether the last place for everybody went to a private mail.
    was_private: bool,
    last_number: u64,
    rests: Option<Rest>,
    /// The awaited mails that the service had too much to do for, and that will ask it again.
    again: BTreeSet<u64>,
}

/// A mail that has a place.
#[derive(Default)]
struct UnderWay {
    /// Whether it stood beside more than the connection says.
    is_beside: bool,
}

/// While all but the awaited mails rest.
struct Rest {
    until: Instant,
    /// The mail it began with, as long as nobody else was told the same. Whether it is about all of them another one
    /// has to find out.
    began_with: Option<u64>,
    asks: Meanwhile,
}

/// Who asks the service while all others rest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Meanwhile {
    /// The next one, from this moment on.
    Next(Instant),
    /// The next one, once an awaited mail has asked again: what the service takes next is for that one.
    AfterACode,
    /// This one is asking.
    This(u64),
}

/// The mails of one kind.
#[derive(Default)]
struct Kind {
    /// Those that wait, the oldest first.
    waiting: VecDeque<Waiting>,
    /// How many are under way to each address.
    of: HashMap<String, usize>,
    /// When each row had its last turn, counted in turns.
    rows: HashMap<Row, u64>,
    /// The same of the pages without a name that are known by a subject, and of all others of these together.
    known: HashMap<u64, u64>,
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
    /// The service has too much to do for this mail: all but the awaited ones rest, and it gives its place back. Not
    /// where the service had more mails from here at once than the connection says it takes: that was this gate's doing,
    /// and the others have no part in it.
    pub(crate) fn rest(&self) {
        self.gate.change(|queue| queue.turned_away(self.number, &self.asks));
    }

    /// The service answered this mail, whatever it said but that it has too much to do.
    pub(crate) fn is_answered(&self) {
        self.gate.change(|queue| queue.answered(self.number));
    }

    /// Waits until this mail may be tried again, or until `end`, and says whether there is time for it then.
    pub(crate) async fn may_go_again(&self, end: Instant) -> bool {
        let again = async {
            tokio::time::sleep(PAUSE).await;
            self.gate.change(|queue| queue.leave(self.number, &self.asks));

            self.gate.turn(self.gate.stand(self.number, self.asks.clone())).await
        };

        tokio::time::timeout_at(end, again).await == Ok(true) && Instant::now() + PAUSE < end
    }
}

/// Whoever stops waiting, or goes on without their place, leaves it to the next.
impl Drop for Place {
    fn drop(&mut self) {
        self.gate.change(|queue| {
            queue.leave(self.number, &self.asks);
            queue.gone(self.number);
        });
    }
}

impl Kind {
    /// When the row of `asks` had its last turn, and its page there.
    fn last_turn(&self, asks: &Asks) -> (u64, u64) {
        let Some(page) = asks.page() else {
            return (0, 0);
        };
        let row = self.rows.get(&page.row()).copied().unwrap_or(0);

        match page {
            Page::Named(_) => (row, 0),
            Page::Like(subject) => (row, self.known.get(&subject).copied().unwrap_or(self.strange)),
        }
    }

    /// Where the one stands whose turn it is: one of the page that waited longest for a turn, and of those the newest or
    /// the oldest, of the addresses that have the fewest under way. An address has `most` of them, or one. The mail
    /// `but` for which it may be anybody's.
    fn next(&self, is_newest: bool, most: usize, but: Option<u64>) -> Option<usize> {
        let mut next: Option<(Rank, usize)> = None;
        for (at, one) in self.waiting.iter().enumerate() {
            let theirs = one.asks.whom().and_then(|whom| self.of.get(whom)).copied().unwrap_or(0);
            if theirs >= most.max(1) || Some(one.number) == but {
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
        if let Some(page) = next.asks.page() {
            self.rows.insert(page.row(), self.turns);
        }
        if let Some(Page::Like(subject)) = next.asks.page() {
            if self.known.insert(subject, self.turns).is_none() {
                self.strange = self.turns;
            }
            if self.known.len() > MOST_KNOWN {
                let oldest = self.known.iter().min_by_key(|(_, turn)| **turn).map(|(page, _)| *page);
                oldest.map(|page| self.known.remove(&page));
            }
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

    /// With more than there is room for, the row with the most of them loses one, of its page that has the most, and so
    /// the one whose turn comes last: its oldest, or its newest where the oldest goes first.
    fn make_room(&mut self, is_newest: bool) {
        if self.waiting.len() <= MOST_WAITING {
            return;
        }
        let row = |one: &Waiting| one.asks.page().and_then(Page::row);
        let page = |one: &Waiting| match one.asks.page() {
            Some(Page::Like(subject)) if self.known.contains_key(&subject) => Some(subject),
            _ => None,
        };
        let Some(fullest) = most_of(self.waiting.iter().map(row)) else {
            return;
        };
        let Some(most) = most_of(self.waiting.iter().filter(|one| row(one) == fullest).map(page)) else {
            return;
        };
        let is_of_it = |one: &Waiting| row(one) == fullest && page(one) == most;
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
            self.under_way.insert(next.number, UnderWay::default());
            if self.under_way.len() > self.said {
                self.under_way.values_mut().for_each(|one| one.is_beside = true);
            }
            self.anybodys += usize::from(next.asks.is_anybodys());
            // Whoever isn't there any more gives the place back when their `Place` goes.
            let _ = next.tell.send(());
        }
    }

    fn next(&mut self) -> Option<Waiting> {
        let for_everybody = self.places - 1;
        if let Some(at) = self.awaited.next(true, for_everybody, None) {
            return self.awaited.take(at);
        }
        if self.anybodys >= for_everybody {
            return None;
        }
        let now = Instant::now();
        let rest = self.rests.as_mut().filter(|rest| rest.until > now);
        let but = match &rest {
            Some(rest) if matches!(rest.asks, Meanwhile::Next(from) if from <= now) => rest.began_with,
            Some(_) => return None,
            None => None,
        };
        let private = self.private.next(true, for_everybody - 1, but);
        let ordinary = self.ordinary.next(false, 1, but);
        let is_private = private.is_some() && !(self.was_private && ordinary.is_some());
        let next = if is_private {
            self.private.take(private?)
        } else {
            self.ordinary.take(ordinary?)
        }?;
        self.was_private = is_private;
        if let Some(rest) = rest {
            rest.asks = Meanwhile::This(next.number);
        }

        Some(next)
    }

    /// The service has too much to do for the mail with this `number`, which has its place no longer.
    fn turned_away(&mut self, number: u64, asks: &Asks) {
        if self.under_way.get(&number).is_none_or(|one| one.is_beside) {
            return;
        }
        let is_awaited = !asks.is_anybodys();
        if is_awaited {
            self.again.insert(number);
        }
        let now = Instant::now();
        let until = now + REST;
        let is_asked_meanwhile = if let Some(rest) = self.rests.as_mut().filter(|rest| rest.until > now) {
            rest.until = until;
            if rest.asks == Meanwhile::This(number) {
                rest.began_with = None;
                rest.asks = Meanwhile::Next(now + PAUSE);

                false
            } else {
                is_awaited && !matches!(rest.asks, Meanwhile::This(_))
            }
        } else {
            self.rests = Some(Rest {
                until,
                began_with: Some(number),
                asks: Meanwhile::Next(now),
            });

            true
        };
        self.leave(number, asks);
        self.next_asks(is_asked_meanwhile);
    }

    /// Somebody may ask the service meanwhile, right now or in a while. Only right now, while an awaited mail waits to
    /// ask it again.
    fn next_asks(&mut self, is_now: bool) {
        if let Some(rest) = self.rests.as_mut().filter(|_| is_now) {
            rest.asks = Meanwhile::Next(Instant::now());
            self.go_on();
        }
        if let Some(rest) = &mut self.rests
            && matches!(rest.asks, Meanwhile::Next(_))
            && !self.again.is_empty()
        {
            rest.asks = Meanwhile::AfterACode;
        }
    }

    fn answered(&mut self, number: u64) {
        self.rests.take_if(|rest| rest.asks == Meanwhile::This(number));
        self.gone(number);
    }

    /// The mail with this `number` asks no more. So the next one does, when that was to ask after it.
    fn gone(&mut self, number: u64) {
        let was_awaited = self.again.remove(&number);
        let is_asked = |rest: &Rest| match rest.asks {
            Meanwhile::This(asking) => asking == number,
            _ => was_awaited,
        };
        let is_asked = self.rests.as_ref().is_some_and(is_asked);
        self.next_asks(is_asked);
    }

    /// The mail with this `number` neither has a place nor waits for one.
    fn leave(&mut self, number: u64, asks: &Asks) {
        if self.under_way.remove(&number).is_some() {
            self.anybodys -= usize::from(asks.is_anybodys());
            self.kind_of(asks).is_over(asks);
        } else {
            self.kind_of(asks).waiting.retain(|one| one.number != number);
        }
    }

    /// When somebody who rests may have a place although nothing happens.
    fn changes_at(&self) -> Option<Instant> {
        let now = Instant::now();
        let rest = self.rests.as_ref().filter(|rest| rest.until > now)?;

        Some(match rest.asks {
            Meanwhile::Next(from) if from > now => from.min(rest.until),
            _ => rest.until,
        })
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
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the queue, and lets those go who may then.
    fn change<T>(&self, how: impl FnOnce(&mut Queue) -> T) -> T {
        let mut queue = self.queue();
        let before = queue.changes_at();
        let made = how(&mut queue);
        queue.go_on();
        let after = queue.changes_at();
        drop(queue);
        if after.is_some_and(|after| before.is_none_or(|before| after < before)) {
            self.changed.notify_waiters();
        }

        made
    }

    /// Has the mail with this `number` stand in the line, where it is as old as it is, and says when it is its turn.
    fn stand(&self, number: u64, asks: Asks) -> oneshot::Receiver<()> {
        let (tell, told) = oneshot::channel();
        self.change(|queue| {
            let is_newest = !matches!(asks, Asks::Ordinary(_));
            let kind = queue.kind_of(&asks);
            let at = kind.waiting.partition_point(|one| one.number < number);
            kind.waiting.insert(at, Waiting { number, asks, tell });
            kind.make_room(is_newest);
        });

        told
    }

    /// Waits for one's turn, and says whether it came.
    async fn turn(&self, mut told: oneshot::Receiver<()>) -> bool {
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            let changes_at = self.queue().changes_at();
            let woken = select(&mut told, changed);
            let woken = match changes_at {
                Some(at) => tokio::time::timeout_at(at, woken).await.ok(),
                None => Some(woken.await),
            };
            match woken {
                Some(Either::Left((told, _))) => return told.is_ok(),
                Some(Either::Right(_)) => {}
                None => self.queue().go_on(),
            }
        }
    }
}

/// The one there are the most of.
fn most_of<T: Eq + Hash>(all: impl Iterator<Item = T>) -> Option<T> {
    let mut many: HashMap<T, usize> = HashMap::new();
    for one in all {
        *many.entry(one).or_default() += 1;
    }

    many.into_iter().max_by_key(|(_, many)| *many).map(|(one, _)| one)
}

impl Gates {
    /// The page whose mails stand in the line called `name`, or else have this `subject`.
    pub(crate) fn page(&self, name: Option<&'static str>, subject: &str) -> Page {
        name.map_or_else(
            || {
                let letters = subject.chars().take(SUBJECT).filter(|letter| !letter.is_numeric());

                Page::Like(self.subjects.hash_one(letters.collect::<String>()))
            },
            Page::Named,
        )
    }

    /// A place at the connection `id`, which sends `places` mails at once, or `None` when there was
    /// none `within` the time.
    pub(crate) async fn place(&self, id: i64, places: usize, asks: Asks, within: Duration) -> Option<Place> {
        let gate = self.gate(id);
        let number = gate.change(|queue| {
            queue.said = places.clamp(1, MOST_PLACES);
            queue.places = queue.said.max(2);
            queue.last_number += 1;

            queue.last_number
        });
        let place = Place { gate, number, asks };
        let turn = place.gate.turn(place.gate.stand(number, place.asks.clone()));
        let has_come = tokio::time::timeout(within, turn).await == Ok(true);

        has_come.then_some(place)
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
    async fn a_service_that_was_asked_too_often_gets_codes_and_one_other_mail_for_a_second() {
        let gates = Gates::default();
        let first = gates.place(1, 5, an_order(), SOON).await.unwrap();
        first.rest();
        let asks = gates.place(1, 5, an_order(), SOON).await;
        assert!(asks.is_some(), "one may ask whether it meant them all");
        assert!(gates.place(1, 5, an_order(), SOON).await.is_none());
        assert!(gates.place(1, 5, a_link("cy"), SOON).await.is_none());
        assert!(gates.place(1, 5, a_code(), SOON).await.is_some());
        assert!(
            gates.place(2, 5, an_order(), SOON).await.is_some(),
            "it is this one's alone"
        );
        // It says the same to that one, so all go on resting, and the next one asks after a while.
        asks.unwrap().rest();
        assert!(gates.place(1, 5, a_link("cy"), SOON).await.is_none());
        assert!(gates.place(1, 5, a_code(), SOON).await.is_some());
        assert!(gates.place(1, 5, an_order(), REST * 2).await.is_some());
    }

    /// Whoever writes an address into a form for which a service says that it has too much to do holds up their own mail.
    #[tokio::test]
    async fn a_no_that_is_about_one_mail_makes_the_others_rest_no_longer_than_one_asks() {
        let gates = Gates::default();
        let theirs = gates.place(1, 5, a_link("eve"), SOON).await.unwrap();
        theirs.rest();
        // One that leaves without an answer lets the next one ask.
        drop(gates.place(1, 5, a_link("bo"), SOON).await.expect("the next may ask"));
        let asks = gates.place(1, 5, a_link("ada"), SOON).await.expect("the next may ask");
        assert!(
            gates.place(1, 5, a_link("bo"), SOON).await.is_none(),
            "one after the other"
        );
        asks.is_answered();
        drop(asks);
        assert!(
            gates.place(1, 5, a_link("bo"), SOON).await.is_some(),
            "the rest is over"
        );
        // It has no place while it waits, and others go meanwhile.
        for _ in 0..3 {
            theirs.rest();
            let end = Instant::now() + REST * 3;
            let (all, goes_again) = tokio::join!(
                async {
                    gates
                        .place(1, 5, an_order(), SOON)
                        .await
                        .expect("the next may ask")
                        .is_answered();
                    let all: Vec<_> =
                        futures_util::future::join_all((0..4).map(|_| gates.place(1, 5, an_order(), SOON))).await;
                    all.iter().filter(|place| place.is_some()).count()
                },
                theirs.may_go_again(end),
            );
            assert_eq!((all, goes_again), (4, true));
        }
    }

    /// Somebody signs in with an address that the service always says no to. What it takes next is for the code, and
    /// right after that has asked another one does.
    #[tokio::test(start_paused = true)]
    async fn while_a_code_is_told_no_again_and_again_one_other_mail_asks_after_it() {
        let gates = Gates::default();
        let code = gates.place(1, 5, to("eve"), SOON).await.unwrap();
        code.rest();
        assert!(
            gates.place(1, 5, an_order(), PAUSE - SOON).await.is_none(),
            "the code is first"
        );
        let begun = Instant::now();
        for _ in 0..3 {
            let (order, goes_again) = tokio::join!(gates.place(1, 5, an_order(), PAUSE * 3), async {
                let goes_again = code.may_go_again(Instant::now() + REST * 3).await;
                code.rest();
                goes_again
            });
            assert!(goes_again);
            order.expect("it asks right after the code").rest();
        }
        assert_eq!(begun.elapsed().as_millis(), 3 * PAUSE.as_millis());
        // Without the code there is nobody to wait for.
        drop(code);
        let asks = gates.place(1, 5, an_order(), SOON).await;
        assert!(asks.is_some());
        assert!(
            gates.place(1, 5, an_order(), SOON).await.is_none(),
            "one after the other"
        );
    }

    /// A service that takes so many mails in a second, needs a while for each, and always says that it has too much to
    /// do for one stranger.
    struct Counts {
        most: usize,
        takes: Duration,
        given: Mutex<(Option<Instant>, usize)>,
    }

    impl Counts {
        async fn takes(&self, is_the_strangers: bool) -> bool {
            tokio::time::sleep(self.takes / 2).await;
            let has_time = {
                let mut given = self.given.lock().unwrap();
                if given.0.is_none_or(|since| since.elapsed() >= Duration::from_secs(1)) {
                    *given = (Some(Instant::now()), 0);
                }
                given.1 += 1;
                given.1 <= self.most
            };
            tokio::time::sleep(self.takes / 2).await;

            has_time && !is_the_strangers
        }
    }

    /// Sends a mail as the engine does, and says after how long it went.
    async fn goes(gates: Arc<Gates>, counts: Arc<Counts>, asks: Asks, is_strange: bool) -> Option<Duration> {
        let begun = Instant::now();
        let (in_line, patient) = match asks {
            Asks::Ordinary(_) => (15, 5),
            Asks::Private(..) | Asks::Awaited(_) => (6, 12),
        };
        let place = gates.place(1, 10, asks, Duration::from_secs(in_line)).await?;
        let end = Instant::now() + Duration::from_secs(patient);
        loop {
            if counts.takes(is_strange).await {
                place.is_answered();
                return Some(begun.elapsed());
            }
            place.rest();
            if !place.may_go_again(end).await {
                return None;
            }
        }
    }

    type Flood = fn(usize) -> Asks;

    /// How many of eight orders, links and codes go, which pages with names send while a `flood` comes, and the longest
    /// that one of these took.
    async fn beside(flood: (Flood, bool, u64), most: usize, takes: u64) -> [(usize, Duration); 3] {
        let gates = Arc::new(Gates::default());
        let counts = Arc::new(Counts {
            most,
            takes: Duration::from_millis(takes),
            given: Mutex::default(),
        });
        let send = {
            let (gates, counts) = (Arc::clone(&gates), Arc::clone(&counts));
            move |asks, is_strange| tokio::spawn(goes(Arc::clone(&gates), Arc::clone(&counts), asks, is_strange))
        };
        let (asks, is_strange, every) = flood;
        let floods = {
            let send = send.clone();
            tokio::spawn(async move {
                for nth in 0..usize::MAX {
                    drop(send(asks(nth), is_strange));
                    tokio::time::sleep(Duration::from_millis(every)).await;
                }
            })
        };
        let mut honest = Vec::new();
        for nth in 0..8 {
            tokio::time::sleep(Duration::from_millis(1370)).await;
            honest.push((0, send(Asks::Ordinary(Page::Named("orders")), false)));
            honest.push((1, send(Asks::Private(format!("ada{nth}"), Page::Named("links")), false)));
            honest.push((2, send(to(&format!("ada{nth}")), false)));
        }
        let mut went = [(0, Duration::ZERO); 3];
        for (kind, sent) in honest {
            if let Some(after) = sent.await.unwrap() {
                went[kind] = (went[kind].0 + 1, went[kind].1.max(after));
            }
        }
        floods.abort();

        went
    }

    /// Whatever strangers have an application send: a code goes at once, and a page with a name has its mails sent as
    /// long as the service takes as many as that.
    #[tokio::test(start_paused = true)]
    async fn at_a_service_that_counts_no_flood_keeps_a_code_or_a_page_with_a_name() {
        let floods: [(&str, Flood, bool); 5] = [
            ("orders", |_| an_order(), false),
            ("links", |nth| a_link(&nth.to_string()), false),
            ("orders to one it takes nothing for", |_| an_order(), true),
            ("links to one it takes nothing for", |_| a_link("eve"), true),
            (
                "links to many it takes nothing for",
                |nth| a_link(&nth.to_string()),
                true,
            ),
        ];
        for (name, asks, is_strange) in floods {
            for (most, takes) in [(2, 0), (2, 150), (5, 150), (10, 400), (1000, 600)] {
                for every in [1000, 50] {
                    let went = beside((asks, is_strange, every), most, takes).await;
                    let said = format!("{name}, every {every} ms; {most} a second, {takes} ms each: {went:?}");
                    assert!(went[2].0 == 8 && went[2].1 < Duration::from_secs(3), "{said}");
                    if most > 2 {
                        assert!(went.iter().all(|(sent, _)| *sent == 8), "{said}");
                    }
                }
            }
        }
        // Somebody who signs in again and again, with an address that it takes nothing for.
        let went = beside((|_| to("eve"), true, 1000), 1000, 600).await;
        assert!(went.iter().all(|(sent, _)| *sent == 8), "{went:?}");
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
    fn from(gates: &Gates, who: &str, subject: &str, name: Option<&'static str>) -> Asks {
        Asks::Private(who.to_owned(), gates.page(name, subject))
    }

    /// Whoever floods one page holds up the mails of that page, and of no other.
    #[tokio::test]
    async fn the_pages_of_one_kind_take_turns() {
        for is_private in [true, false] {
            let gates = Arc::new(Gates::default());
            let subjects = Gates::default();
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
        let subjects = Gates::default();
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
        assert_eq!(
            gates.gate(1).queue().private.known.len(),
            MOST_KNOWN,
            "it remembers no more"
        );
    }

    /// Whatever a stranger does with the words of a mail, a page with a name waits for one of theirs and no longer.
    #[tokio::test]
    async fn a_page_with_a_name_waits_for_one_mail_of_all_those_without() {
        for (subjects, is_private) in [(1, true), (16, true), (17, false), (200, true), (200, false)] {
            let gates = Arc::new(Gates::default());
            let asks = |who: String, subject: &str, name| {
                let page = gates.page(name, subject);
                if is_private {
                    Asks::Private(who, page)
                } else {
                    Asks::Ordinary(page)
                }
            };
            let made_up = |nth: usize| asks(nth.to_string(), &"x".repeat(nth % subjects + 1), None);
            // Each of them had a turn already, and the names had, too.
            for nth in 0..60 {
                drop(gates.place(1, 2, made_up(nth), SOON).await.unwrap());
            }
            for name in ["orders", "links"] {
                drop(
                    gates
                        .place(1, 2, asks("ada".to_owned(), "x", Some(name)), SOON)
                        .await
                        .unwrap(),
                );
            }
            let held = gates.place(1, 2, an_order(), SOON).await;
            let release = async {
                all_stand(&gates, 45).await;
                drop(held);
            };
            let mut mails: Vec<_> = (100..140).map(|nth| ("flood", made_up(nth))).collect();
            for (nth, name) in ["orders", "links", "orders", "links", "orders"].into_iter().enumerate() {
                mails.push((name, asks(format!("honest{nth}"), "x wrote", Some(name))));
            }
            let (went, ()) = tokio::join!(order(&gates, 2, mails), release);
            let floods: Vec<usize> = went.split(|one| *one != "flood").take(5).map(<[&str]>::len).collect();
            assert!(
                floods.iter().all(|many| *many <= 1),
                "{subjects}, {is_private}: {went:?}"
            );
        }
    }

    /// Where too many wait, those are sent away whose page has the most.
    #[tokio::test]
    async fn a_flood_sends_its_own_mails_away_and_no_other_pages() {
        for is_private in [true, false] {
            let gates = Arc::new(Gates::default());
            let subjects = Gates::default();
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
        assert!(gates.gate(1).queue().rests.is_none());
        let next = gates.place(1, 1, an_order(), SOON).await.unwrap();
        next.rest();
        drop(next);
        let asks = gates.place(1, 1, an_order(), SOON).await.expect("one may ask");
        drop(asks);
        assert!(gates.place(1, 1, an_order(), SOON).await.is_some(), "and the next");
        assert!(gates.gate(1).queue().rests.is_some(), "it was alone");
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
