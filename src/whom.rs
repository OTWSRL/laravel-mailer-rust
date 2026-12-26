//! Whom a mail is with, and whom it is still for.
//!
//! A service may take a mail for some of the people it goes to and not for the others. Whoever has it isn't sent it
//! again, and it goes on for the others alone: to the same service, when that only had too much to do, and then to the
//! backup. Only an address that a service refuses for good is left out there and then.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use laravel::mail::{Address, Email};

use crate::log::lowered;
use crate::service::{End, Failure, in_a_line};

/// What stands for an address in the log that a service left out and called something else than the mail does.
const IN_OTHER_WORDS: &str = "an address it named in other words";

pub(crate) struct Whom<'a> {
    email: &'a Email,
    /// There once some have the mail and others don't.
    rest: Option<Rest>,
    /// How many have it.
    reached: usize,
    /// Those who don't get it, and why each.
    given_up: Vec<(String, String)>,
    /// What the service that has its turn says of single ones. `None` for an address that isn't one of the mail's.
    left_out: Mutex<Vec<(Option<String>, Failure)>>,
    /// Whom that service says the mail isn't with yet, now that it is with others.
    others: Mutex<Option<Vec<String>>>,
}

/// Those the mail is still for.
#[derive(Default)]
struct Rest {
    /// By their addresses in small letters: the address, and why it is without the mail.
    without: BTreeMap<String, (String, Failure)>,
    to: Vec<Address>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    /// Hidden ones whose turn at this connection is still to come, each alone.
    later: Vec<Address>,
}

/// What came of a try.
pub(crate) enum Came {
    /// Everybody has the mail, but for those who were given up.
    Through,
    /// Some more have it and others don't, for this reason.
    On(Failure),
    /// Nobody more has it.
    Nowhere(Failure),
}

impl<'a> Whom<'a> {
    pub(crate) fn of(email: &'a Email) -> Self {
        Self {
            email,
            rest: None,
            reached: 0,
            given_up: Vec::new(),
            left_out: Mutex::default(),
            others: Mutex::default(),
        }
    }

    pub(crate) fn to(&self) -> &[Address] {
        self.rest.as_ref().map_or(self.email.to(), |rest| &rest.to)
    }

    pub(crate) fn cc(&self) -> &[Address] {
        self.rest.as_ref().map_or(self.email.cc(), |rest| &rest.cc)
    }

    pub(crate) fn bcc(&self) -> &[Address] {
        self.rest.as_ref().map_or(self.email.bcc(), |rest| &rest.bcc)
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &Address> {
        self.to().iter().chain(self.cc()).chain(self.bcc())
    }

    /// The mail's own writing of `address`. What stands in the log is that, and never a service's text.
    fn known(&self, address: &str) -> Option<String> {
        let all = || self.all().map(Address::email);
        let small = lowered(address);
        let known = all()
            .find(|known| *known == address)
            .or_else(|| all().find(|known| lowered(known) == small));

        known.map(in_a_line)
    }

    pub(crate) fn leaves_out(&self, address: &str, why: &Failure) {
        held(&self.left_out).push((self.known(address), why.clone()));
    }

    pub(crate) fn is_with_all_but<'b>(&self, others: impl IntoIterator<Item = &'b str>) {
        *held(&self.others) = Some(others.into_iter().map(ToOwned::to_owned).collect());
    }

    /// Whether the service that has its turn said that the mail is with some.
    pub(crate) fn is_with_some(&self) -> bool {
        held(&self.others).is_some()
    }

    /// The next try begins.
    pub(crate) fn forget_what_was_said(&self) {
        held(&self.left_out).clear();
        *held(&self.others) = None;
    }

    pub(crate) const fn reached(&self) -> usize {
        self.reached
    }

    /// Those who were given up since the last look.
    pub(crate) fn given_up(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.given_up)
    }

    /// Those the mail is still for when others have it.
    pub(crate) fn still(&self) -> Vec<(String, String)> {
        let without = self.rest.iter().flat_map(|rest| rest.without.values());

        without
            .map(|(address, why)| (address.clone(), why.why().to_owned()))
            .collect()
    }

    /// Makes the mail ready for a connection. When it is only for those who are still without it, they stand where the
    /// application put them. A service that needs somebody in `To` finds those of the visible copies there, or one
    /// hidden recipient after the other, each alone: none of them may see the others.
    pub(crate) fn arrange(&mut self, needs_to: bool) {
        let Some(rest) = &mut self.rest else {
            return;
        };
        let without = &rest.without;
        let still = |all: &[Address]| -> Vec<Address> {
            let all = all.iter();
            all.filter(|one| without.contains_key(&lowered(one.email())))
                .cloned()
                .collect()
        };
        let (to, cc, bcc) = (still(self.email.to()), still(self.email.cc()), still(self.email.bcc()));
        (rest.to, rest.cc, rest.bcc, rest.later) = if !needs_to || !to.is_empty() {
            (to, cc, bcc, Vec::new())
        } else if !cc.is_empty() {
            (cc, Vec::new(), bcc, Vec::new())
        } else {
            let mut hidden = bcc.into_iter();

            (
                hidden.next().into_iter().collect(),
                Vec::new(),
                Vec::new(),
                hidden.collect(),
            )
        };
    }

    /// Whether another hidden recipient has a turn of their own now.
    pub(crate) fn goes_to_the_next(&mut self) -> bool {
        match &mut self.rest {
            Some(rest) if !rest.later.is_empty() => {
                rest.to = vec![rest.later.remove(0)];

                true
            }
            _ => false,
        }
    }

    /// Says what a try came to, when it ended well or with `failure`.
    pub(crate) fn after(&mut self, failure: Option<Failure>) -> Came {
        let left_out = std::mem::take(&mut *held(&self.left_out));
        let others = held(&self.others).take();
        let first = left_out.first().map(|(_, why)| why.clone());
        // Those who don't have it: for good when the service refused the address itself.
        let mut without = BTreeMap::new();
        let mut nameless = Vec::new();
        let mut is_without = |address: Option<String>, why: Failure, is_for_good: bool| match address {
            Some(address) => {
                let entry = without.entry(lowered(&address));
                entry.or_insert((address, why, is_for_good));
            }
            None => nameless.push(why),
        };
        for (address, why) in left_out {
            let is_for_good = why.end() == End::Refused;
            is_without(address, why, is_for_good);
        }
        if let Some(failure) = &failure {
            let all = || self.all().map(|one| one.email().to_owned()).collect();
            for address in others.unwrap_or_else(all) {
                is_without(self.known(&address), failure.clone(), false);
            }
        }

        let asked: Vec<String> = self.all().map(|one| lowered(one.email())).collect();
        let reached = asked.iter().filter(|one| !without.contains_key(*one)).count();
        let is_one_of_more = self.rest.as_ref().is_some_and(|rest| !rest.later.is_empty());
        if reached == 0 && (failure.is_some() || !is_one_of_more) {
            // Whoever is without it hears the last reason.
            for (address, (_, why, _)) in without {
                if let Some(known) = self.rest.as_mut().and_then(|rest| rest.without.get_mut(&address)) {
                    known.1 = why;
                }
            }
            return Came::Nowhere(failure.unwrap_or_else(|| {
                let why = first.as_ref().map_or("", Failure::why);

                Failure::of(End::NotNow, format!("Nobody got it. {why}"))
            }));
        }

        self.reached += reached;
        let nameless = nameless
            .iter()
            .map(|why| (IN_OTHER_WORDS.to_owned(), why.why().to_owned()));
        self.given_up.extend(nameless);
        let mut rest = self.rest.take().unwrap_or_default();
        for one in &asked {
            rest.without.remove(one);
        }
        for (small, (address, why, is_for_good)) in without {
            if is_for_good {
                self.given_up.push((address, why.why().to_owned()));
            } else {
                rest.without.insert(small, (address, why));
            }
        }
        let Some((_, why)) = rest.without.values().next().cloned() else {
            return Came::Through;
        };
        self.rest = Some(rest);

        Came::On(failure.unwrap_or(why))
    }
}

fn held<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}
