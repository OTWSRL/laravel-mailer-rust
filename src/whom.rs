//! Whom a mail is with, and whom it is still for.
//!
//! A mail is a delivery to each address it goes to, and each has a state of its own: somebody has it, or it is open. A
//! service answers for deliveries, and whoever has the mail isn't sent it again. It goes on for the others alone: to the
//! same service, when that only had too much to do, then to the backup, and then as a mail of its own. Only an address
//! that a service refuses for good is left alone, once somebody has the mail.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use laravel::mail::{Address, Email};
use sha2::{Digest, Sha256};

use crate::log::as_sent;
use crate::secret::hex;
use crate::service::{End, Failure, is_plain};

pub(crate) struct Whom {
    /// The mail's own id.
    id: String,
    all: Vec<Delivery>,
    /// Where each address stands among them.
    places: HashMap<String, usize>,
    /// Those who are asked for now: where they stand, and as the service is given them.
    asked: Vec<usize>,
    to: Vec<Address>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    /// Hidden ones whose turn at this connection is still to come, each alone.
    later: VecDeque<usize>,
    /// What a service is given against sending the same twice.
    key: String,
    /// How many have the mail.
    reached: usize,
    /// The connection that has its turn, by its name, and which turn that is.
    by: String,
    turn: u32,
    said: Mutex<Said>,
}

struct Delivery {
    address: Address,
    stands: Stands,
    has_it: bool,
    /// Why not, and by which connection.
    without: Option<Without>,
    /// Whether a connection couldn't tell what became of it.
    may_have_it: bool,
    /// Whether one may take it another time.
    may_go_later: bool,
    /// Whether a connection said no to this address, and whether one didn't take the mail for any other reason: such a
    /// one says nothing of the address.
    is_turned_down: bool,
    is_held_up: bool,
    /// How often a service turned this one down by itself. Whoever has the most is asked about last.
    turned_down: u32,
}

struct Without {
    by: String,
    turn: u32,
    why: Failure,
    /// Whether the service refused the address itself, for good.
    is_refused: bool,
}

/// Where the application put somebody.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stands {
    To,
    Cc,
    Bcc,
}

/// What the service that has its turn says of single ones.
#[derive(Default)]
struct Said {
    left_out: HashMap<usize, Failure>,
    doubted: HashSet<usize>,
    /// Whom the mail isn't with yet, now that it is with others.
    others: Option<HashSet<usize>>,
    /// Whom the mail was on its way to last, where the service hands it over for a few at a time.
    handed: Option<HashSet<usize>>,
    /// Whether it named somebody the mail isn't for.
    is_unclear: bool,
}

/// What came of a try.
pub(crate) enum Came {
    /// Nobody is without the mail but whoever was refused it for good.
    Through,
    /// Some more have it and others don't, for this reason.
    On(Failure),
    /// Nobody more has it.
    Nowhere(Failure),
}

/// Somebody who is without the mail in the end.
pub(crate) struct Left {
    pub(crate) by: String,
    pub(crate) address: String,
    pub(crate) why: String,
    /// Whether nobody can tell that they are.
    pub(crate) may_have_it: bool,
}

/// Those a mail of their own is for.
#[derive(Default)]
pub(crate) struct Open {
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
}

/// Whose mailbox an address is, in letters that a line can show: whoever compares two addresses compares these.
///
/// Capital letters make no difference, and neither does a domain's way of writing: the framework sends to
/// `xn--bcher-kva.example`. Everything else does. A letter that nobody sees, or that turns the letters behind it round,
/// is written as its number, `\u{200b}ada@example.test`: whoever may type an address must not be taken for somebody
/// else, and a reader has to see that it isn't theirs. So is a `\`, or one could type that number. `text` can be a piece of
/// an address.
pub(crate) fn mailbox(text: &str) -> String {
    // Plain spaces around it belong to no address. Others may be letters of somebody's.
    let address = text.trim_ascii();
    let (local, domain) = address.split_at(address.rfind('@').map_or(0, |at| at + 1));
    let mut mailbox = String::with_capacity(address.len());
    let mut write = |part: &str| {
        for letter in part.chars() {
            if letter == '\\' || letter != ' ' && letter.is_whitespace() || !is_plain(letter) {
                mailbox.extend(letter.escape_unicode());
            } else {
                mailbox.push(small(letter));
            }
        }
    };
    write(local);
    // Of a piece nobody can tell whether it stands in front of the `@` or behind it. In a domain such letters are nothing.
    let is_domain = !local.is_empty() || domain.chars().all(is_plain);
    match idna::domain_to_ascii(domain) {
        Ok(domain) if is_domain => write(&domain),
        _ => write(domain),
    }

    mailbox
}

/// The small form of a capital letter. A letter that shares it with another one stays as it is, such as the sign for
/// kelvin, whose small form is `k`: two people's addresses must not become one.
fn small(letter: char) -> char {
    let mut small = letter.to_lowercase();
    match (small.next(), small.next()) {
        (Some(small), None) if small.to_uppercase().eq([letter]) => small,
        _ => letter,
    }
}

impl Whom {
    /// Whom `email` is for, each address once: where it stands first.
    pub(crate) fn of(email: &Email) -> Self {
        let lists = [
            (email.to(), Stands::To),
            (email.cc(), Stands::Cc),
            (email.bcc(), Stands::Bcc),
        ];
        let mut all = Vec::new();
        let mut places = HashMap::new();
        for (addresses, stands) in lists {
            for address in addresses {
                places.entry(mailbox(address.email())).or_insert_with(|| {
                    all.push(Delivery {
                        address: address.clone(),
                        stands,
                        has_it: false,
                        without: None,
                        may_have_it: false,
                        may_go_later: false,
                        is_turned_down: false,
                        is_held_up: false,
                        turned_down: 0,
                    });

                    all.len() - 1
                });
            }
        }

        let mut whom = Self {
            id: email.id().to_owned(),
            all,
            places,
            asked: Vec::new(),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            later: VecDeque::new(),
            key: String::new(),
            reached: 0,
            by: String::new(),
            turn: 0,
            said: Mutex::default(),
        };
        whom.arrange(false);

        whom
    }

    pub(crate) fn to(&self) -> &[Address] {
        &self.to
    }

    pub(crate) fn cc(&self) -> &[Address] {
        &self.cc
    }

    pub(crate) fn bcc(&self) -> &[Address] {
        &self.bcc
    }

    /// Those who are asked for now. Whoever was turned down by themselves before comes last.
    pub(crate) fn asked(&self) -> impl Iterator<Item = &Address> {
        self.asked.iter().map(|at| &self.all[*at].address)
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    pub(crate) const fn reached(&self) -> usize {
        self.reached
    }

    /// The connection called `name` has its turn from here on.
    pub(crate) fn has_its_turn(&mut self, name: String) {
        self.by = name;
        self.turn += 1;
    }

    fn said(&self) -> MutexGuard<'_, Said> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn place(&self, address: &Address) -> Option<usize> {
        self.places.get(&mailbox(address.email())).copied()
    }

    pub(crate) fn leaves_out(&self, address: &Address, why: &Failure) {
        let place = self.place(address);
        let mut said = self.said();
        match place {
            Some(at) => {
                said.left_out.insert(at, why.clone());
                said.doubted.insert(at);
            }
            None => said.is_unclear = true,
        }
    }

    /// Something went wrong when the service was asked about `address`, so the others go first the next time.
    #[cfg(feature = "smtp")]
    pub(crate) fn doubts(&self, address: &Address) {
        if let Some(at) = self.place(address) {
            self.said().doubted.insert(at);
        }
    }

    pub(crate) fn is_with_all_but<'b>(&self, others: impl IntoIterator<Item = &'b Address>) {
        let places: Vec<Option<usize>> = others.into_iter().map(|one| self.place(one)).collect();
        let mut said = self.said();
        said.is_unclear |= places.contains(&None);
        said.others = Some(places.into_iter().flatten().collect());
    }

    /// From here on the mail is on its way to `these` alone.
    #[cfg(feature = "smtp")]
    pub(crate) fn is_handed_to<'b>(&self, these: impl IntoIterator<Item = &'b Address>) {
        let places: Vec<Option<usize>> = these.into_iter().map(|one| self.place(one)).collect();
        let mut said = self.said();
        said.is_unclear |= places.contains(&None);
        said.handed = Some(places.into_iter().flatten().collect());
    }

    /// Whether the service that has its turn said that the mail is with some.
    pub(crate) fn is_with_some(&self) -> bool {
        self.said().others.is_some()
    }

    /// The next try begins.
    pub(crate) fn forget_what_was_said(&self) {
        *self.said() = Said::default();
    }

    /// Whether the mail is still for this one. For whoever was refused it only as long as nobody has it: then the
    /// service may have had its own reasons.
    fn is_open(&self, one: &Delivery) -> bool {
        !one.has_it && (self.reached == 0 || !one.without.as_ref().is_some_and(|without| without.is_refused))
    }

    /// Makes the mail ready for a connection, for those who are still without it. They stand where the application put
    /// them. A service that needs somebody in `To` finds those of the visible copies there, or one hidden recipient
    /// after the other, each alone: none of them may see the others.
    pub(crate) fn arrange(&mut self, needs_to: bool) {
        let open: Vec<usize> = (0..self.all.len()).filter(|at| self.is_open(&self.all[*at])).collect();
        let mut asked = open.clone();
        asked.sort_by_key(|at| self.all[*at].turned_down);
        let is_hidden = |at: &usize| self.all[*at].stands == Stands::Bcc;

        self.later.clear();
        if needs_to && !open.is_empty() && open.iter().all(is_hidden) {
            self.later = asked.into();
            self.goes_to_the_next();
            return;
        }
        let in_copy = |copy: Stands| -> Vec<Address> {
            let of_it = open.iter().map(|at| &self.all[*at]).filter(|one| one.stands == copy);

            of_it.map(|one| one.address.clone()).collect()
        };
        let (mut to, mut cc, bcc) = (in_copy(Stands::To), in_copy(Stands::Cc), in_copy(Stands::Bcc));
        if needs_to && to.is_empty() {
            to = std::mem::take(&mut cc);
        }
        (self.to, self.cc, self.bcc) = (to, cc, bcc);
        self.asks_for(asked);
    }

    fn asks_for(&mut self, places: Vec<usize>) {
        // One request differs from another by whom it is for. A service that is given the same key for both takes the
        // second for the first.
        self.key.clone_from(&self.id);
        if places.len() < self.all.len() {
            let mut sorted: Vec<String> = places.iter().map(|at| mailbox(self.all[*at].address.email())).collect();
            sorted.sort_unstable();
            let whom = hex(&Sha256::digest(sorted.join(" ")));
            self.key = format!("{}-{}", self.id, &whom[..16]);
        }
        self.asked = places;
    }

    /// Whether another hidden recipient has a turn of their own now.
    pub(crate) fn goes_to_the_next(&mut self) -> bool {
        let Some(at) = self.later.pop_front() else {
            return false;
        };
        self.to = vec![self.all[at].address.clone()];
        (self.cc, self.bcc) = (Vec::new(), Vec::new());
        self.asks_for(vec![at]);

        true
    }

    /// Says what a try came to, when it ended well or with `failure`.
    pub(crate) fn after(&mut self, failure: Option<Failure>) -> Came {
        let mut said = std::mem::take(&mut *self.said());
        let failure = if said.is_unclear {
            // It may be with everybody and with nobody.
            (said.others, said.handed) = (None, None);
            Some(Failure::not_known(
                "The service named somebody the mail isn't for, so nobody can tell who has it.",
            ))
        } else {
            failure
        };

        let is_one_alone = self.asked.len() == 1;
        let mut reached = 0;
        let mut first = None;
        for at in std::mem::take(&mut self.asked) {
            let by_itself = said.left_out.remove(&at);
            let is_without = said.others.as_ref().is_none_or(|others| others.contains(&at));
            let is_refused = by_itself.as_ref().is_some_and(|why| why.end() == End::Refused);
            let is_about_them = by_itself.as_ref().is_some_and(Failure::is_about_that_alone);
            let why = by_itself.or_else(|| {
                let was_handed = said.handed.as_ref().is_none_or(|handed| handed.contains(&at));

                failure
                    .clone()
                    .filter(|_| is_without)
                    .map(|why| if was_handed { why } else { why.before_it_left() })
            });
            let Some(why) = why else {
                let one = &mut self.all[at];
                (one.has_it, one.without) = (true, None);
                reached += 1;
                continue;
            };
            first.get_or_insert_with(|| why.clone());
            self.all[at].turned_down += u32::from(is_one_alone || said.doubted.contains(&at));
            self.goes_without(at, why, is_refused, is_about_them);
        }
        self.reached += reached;

        let why = first.or_else(|| {
            let mut open = self.all.iter().filter(|one| self.is_open(one));

            open.find_map(|one| one.without.as_ref().map(|without| without.why.clone()))
        });
        if self.reached > 0 && !self.all.iter().any(|one| self.is_open(one)) {
            return Came::Through;
        }
        let why = failure.unwrap_or_else(|| {
            let why = why.as_ref().map_or("", Failure::why);
            let nobody = if self.reached == 0 { "Nobody got it. " } else { "" };

            Failure::of(End::NotNow, format!("{nobody}{why}"))
        });
        if reached > 0 { Came::On(why) } else { Came::Nowhere(why) }
    }

    /// The connection that has its turn ended with `why`. So much is true of everybody it wasn't asked about.
    pub(crate) fn ends_with(&mut self, why: &Failure) {
        for at in 0..self.all.len() {
            let one = &self.all[at];
            let was_asked = one.without.as_ref().is_some_and(|without| without.turn == self.turn);
            if self.is_open(one) && !was_asked {
                self.goes_without(at, why.clone().before_it_left(), false, false);
            }
        }
    }

    /// The one at `at` didn't get the mail. `is_refused` and `is_about_them` are about their address: that it won't be taken
    /// at any other time, and that it is the reason.
    fn goes_without(&mut self, at: usize, why: Failure, is_refused: bool, is_about_them: bool) {
        let one = &mut self.all[at];
        one.may_have_it |= why.end() == End::NotKnown;
        one.may_go_later |= why.may_change();
        one.is_turned_down |= is_about_them;
        one.is_held_up |= !is_about_them;
        one.without = Some(Without {
            by: self.by.clone(),
            turn: self.turn,
            why,
            is_refused,
        });
    }

    /// Those who are without the mail, and why each. Their addresses are the mail's own, never a service's text.
    pub(crate) fn left(&self) -> Vec<Left> {
        let left = self.all.iter().filter(|one| !one.has_it);

        left.filter_map(|one| {
            let without = one.without.as_ref()?;

            Some(Left {
                by: without.by.clone(),
                address: as_sent(one.address.email()),
                why: without.why.why().to_owned(),
                may_have_it: one.may_have_it,
            })
        })
        .collect()
    }

    /// Whether the mail is for one address alone.
    pub(crate) fn is_for_one(&self) -> bool {
        self.all.len() == 1
    }

    /// Whether it is their address and nothing else that keeps the mail from each who is without it, at every connection.
    pub(crate) fn is_turned_down(&self) -> bool {
        let mut left = self.all.iter().filter(|one| !one.has_it);

        left.all(|one| one.is_turned_down && !one.is_held_up && !one.may_have_it)
    }

    /// Those who don't have the mail for certain, and may get it another time.
    pub(crate) fn open(&self) -> Open {
        let mut open = Open::default();
        for one in &self.all {
            if !self.is_open(one) || one.may_have_it || !one.may_go_later {
                continue;
            }
            let list = match one.stands {
                Stands::To => &mut open.to,
                Stands::Cc => &mut open.cc,
                Stands::Bcc => &mut open.bcc,
            };
            list.push(one.address.clone());
        }

        open
    }
}

impl Open {
    pub(crate) fn how_many(&self) -> usize {
        self.to.len() + self.cc.len() + self.bcc.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_persons_whatever_letters_it_has() {
        for (typed, shown) in [
            (" Ada@Example.test ", "ada@example.test"),
            ("ada@b\u{fc}cher.example", "ada@xn--bcher-kva.example"),
            ("\u{212a}im@example.test", "\u{212a}im@example.test"),
            ("\u{200b}ada@example.test", r"\u{200b}ada@example.test"),
            // Of the spaces only plain ones around it are nobody's.
            ("\u{a0}ada@example.test", r"\u{a0}ada@example.test"),
            ("ada\u{3000}@example.test", r"ada\u{3000}@example.test"),
            ("\"a b\"@example.test", "\"a b\"@example.test"),
            // Whoever types such a number has another mailbox than whoever has the letter.
            (r"\u{200b}ada@example.test", r"\u{5c}u{200b}ada@example.test"),
            // In a domain a letter that nobody sees is nothing: the framework sends to the same one.
            ("ada@exam\u{200b}ple.test", "ada@example.test"),
            // Of a piece of an address nobody can tell where it stood.
            ("b\u{fc}cher.example", "xn--bcher-kva.example"),
            ("a\u{200b}da", r"a\u{200b}da"),
        ] {
            assert_eq!(mailbox(typed), shown, "{typed:?}");
        }
    }
}
