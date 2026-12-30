//! The word to everybody who manages users about a change to where this site's mail goes, by the way it
//! went before.
//!
//! Whoever takes over a manager's session and turns the site's mail to themselves receives every
//! password link from then on. The one whose session it was is the last who would tell the others, so
//! each manager gets a mail about it, by the old way, which the new settings can't stop. That mail is
//! worth as much as its weakest moment, so nothing of it hangs on one:
//!
//! - **It is owed, and written down with the change itself,** in the same transaction: the change and
//!   the way mail went before it ([`CHANGES`]). A mail server that is out, a service whose day is used up
//!   and an application that is stopped put it off. It is tried again for three days, by whichever copy
//!   of the application comes to it.
//! - **"The way before" is the one of a day ago.** Whoever turns the mail to themselves, back and to themselves
//!   once more would have the last way before be theirs. And a way that is gone for good hides nothing: what is
//!   changed after it was mended goes by the way that works since, too.
//! - **It goes to who managed users before, too** ([`MANAGERS`]). Otherwise whoever changes the others'
//!   addresses or takes their role away first would be the only one to hear.
//! - **It stands in no line** with the site's other mail, which whoever changed something may fill.
//! - **It holds nobody's own words,** no name of a connection and no name of a person: it comes from the
//!   site itself, and whoever changed something would have a letter to every manager to write.
//! - **It comes once for the changes of five minutes,** so that nobody can fill the managers' mailboxes
//!   with it.

use laravel::container::Inject;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use laravel::db::{self, Builder, col, values};
use laravel::mail::{self, Message};
use laravel::time::{Timestamp, ToSpan};
use otwdesign_admin::mail::{Reach, mailer_reaches_people, managers};
use otwdesign_admin::{AdminUser, Person, transaction_within};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify};

use crate::log::as_sent;
use crate::names::MAILER;
use crate::secret::hex;
use crate::service::{Mailer, in_a_line};
use crate::store::{self, State, now};
use crate::sweep::HOLDS;
use crate::whom::mailbox;
use crate::{config, engine, when, work};

/// Who manages users, and who did until lately.
const MANAGERS: &str = "mailer_managers";
/// The changes that somebody hasn't heard of yet.
const CHANGES: &str = "mailer_changes";

/// What stands in the place of an address when a change was made by a command. It has no `@`.
const ON_THE_SERVER: &str = "somebody on the server, with the command mailer:own";

/// Stands at a change for whoever made it, once their address is to be forgotten.
const SOMEBODY: &str = "somebody whose address was deleted from this site's email since";

/// How long somebody who manages users no more is still told, in days.
const KNOWN_FOR: i64 = 30;

/// How long after a word the next one waits, for the changes that come meanwhile, in minutes.
const COLLECTED: i64 = 5;

/// How long whoever tells somebody has them alone, in minutes: longer than any mail takes by both ways.
const CLAIMED: i64 = 3;

/// How long one way has to bring it, in seconds: more than a mail has by all its connections, and three of these are
/// no longer than [`CLAIMED`]. The application's own mailer may know no limit, and a word is waited for.
const BY_ONE_WAY: u64 = 55;
const _: () = assert!(3 * BY_ONE_WAY < 60 * CLAIMED.unsigned_abs());

/// How long the word is put off when it couldn't be brought, in minutes, one time after the other. From
/// then on it is the last of them.
const PUT_OFF: [i64; 6] = [1, 5, 15, 60, 240, 480];

/// How long a way counts as the one before after it was changed, in hours, and so how long it is kept.
const SETTLED: i64 = 24;

/// How long a word is tried, in days.
const TRIED_FOR: i64 = 3;

/// How many people one look at the table brings.
const FEW: u64 = 20;

/// How many ways before are kept at most. One for each change is what an ordinary site has; whoever saves a
/// thousand times fills no disk with them.
const WAYS: u64 = 50;

/// How many different changes, and how many people who made them, one mail names.
const NAMED: u64 = 200;

/// How often each copy of the application looks who manages users while it sends mail, in seconds.
const LOOKS: i64 = 600;

/// The longest a copy waits before it looks again whether somebody can be told, in seconds.
const LONGEST_WAIT: i64 = 600;

/// What this copy of the application does about the words that are owed.
pub(crate) struct Notices {
    /// Whether a task of this copy is at it, which sleeps between two tries.
    is_at_it: AtomicBool,
    /// Wakes that task: a word was written down.
    owed: Notify,
    /// When this copy last looked who manages users, in seconds since 1970.
    looked: AtomicI64,
    /// Held while somebody is told: the clean-up tells people beside that task, and a word takes no place at the
    /// connection, so of two at once the service may turn one away.
    telling: Mutex<()>,
}

impl Default for Notices {
    fn default() -> Self {
        Self {
            is_at_it: AtomicBool::new(false),
            owed: Notify::new(),
            looked: AtomicI64::new(i64::MAX),
            telling: Mutex::default(),
        }
    }
}

/// The task ended, or broke down: the next word finds another.
struct AtIt<'a>(&'a AtomicBool);

impl Drop for AtIt<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(db::FromRow)]
struct Known {
    id: i64,
    address: String,
    seen_at: Timestamp,
    told: i64,
    told_besides: i64,
    tries: i64,
    sender: Option<String>,
}

/// The changes that somebody hasn't heard of.
struct Unheard {
    first: i64,
    /// When the first of them was made, and the last.
    from: Timestamp,
    to: Timestamp,
    /// Whoever made them, by their addresses.
    by: BTreeSet<String>,
    /// What they were about.
    about: Vec<String>,
}

/// A way that mail goes: the mailer's name, and how the settings stood, when they aren't today's.
struct Way {
    mailer: String,
    before: Option<State>,
}

impl Way {
    fn of_today() -> Self {
        Self {
            mailer: laravel::config().mail.default.clone(),
            before: None,
        }
    }

    /// Whether both go through the same connections, whatever else was set up.
    fn is(&self, other: &Self) -> bool {
        self.mailer == other.mailer
            && match (&self.before, &other.before) {
                (Some(one), Some(other)) => one.goes_like(other),
                _ => false,
            }
    }
}

/// Writes down that the managers have to hear of a change, inside the transaction that makes it, and tells
/// them once it is kept. `before` is how mail stood before, and `about` each thing that was changed, in words
/// of ours.
pub(crate) async fn after<U: AdminUser>(by: &Person, before: State, about: Vec<&str>) -> laravel::Result<()> {
    owe::<U>(Some(by), before, about).await?;
    let mailer = laravel::resolve::<Mailer>().await?;

    db::after_commit(async move || {
        begin(&mailer);
        Ok(())
    })
    .await
}

/// The first half of [`after`]: writes it down, and leaves the telling to whoever calls. `by` is `None` when the
/// change is made on the server, by a command.
pub(crate) async fn owe<U: AdminUser>(by: Option<&Person>, mut before: State, about: Vec<&str>) -> laravel::Result<()> {
    // "Do not send any email" holds back everything but this: it would be the first thing to switch on.
    before.choices.stopped = false;
    // The managers are told up to a number: behind this row a change that comes later has the higher one. They are read
    // behind it, too: see [`forget`]. First this row, then theirs: whoever else writes several of those does it so.
    store::hold().await?;
    let mut people = addresses::<U>().await?;
    if let Some(by) = by {
        people.insert(mark(by.email()), by.email().to_owned());
    }
    let by = by.map_or_else(|| ON_THE_SERVER.to_owned(), |by| as_sent(by.email()));
    let is_kept = db::table(CHANGES).use_write_connection().count().await? < WAYS;
    let mut way = if is_kept {
        Some(serde_json::to_string(&before)?)
    } else {
        None
    };
    let (mut first, mut id) = (None, 0);
    for about in about {
        id = db::table(CHANGES)
            .insert_get_id(
                values! {
                    by_address: by.as_str(),
                    about: about,
                    // Of several that were made together the first has it.
                    before: way.take(),
                    created_at: now(),
                },
                "id",
            )
            .await?;
        first.get_or_insert(id);
    }
    let Some(first) = first else {
        return Ok(());
    };
    store::settings_row().update(values! { owed: id }).await?;
    // Everybody who is known is told of it, those of now and those from before.
    remember(people, first - 1).await?;
    // Whoever couldn't be told of an earlier one waits for hours by now.
    let soon = now() + COLLECTED.minutes();
    db::table(MANAGERS)
        .filter(col("tries").gt(0))
        .filter(col("next_at").gt(soon))
        .update(values! { next_at: soon })
        .await?;

    Ok(())
}

/// Those who manage users now, by the hash of their address.
async fn addresses<U: AdminUser>() -> laravel::Result<BTreeMap<String, String>> {
    let people = managers::<U>().await?;

    Ok(people
        .iter()
        .map(|person| (mark(person.email()), person.email().to_owned()))
        .filter(|(_, address)| address.contains('@'))
        .collect())
}

/// An address as the log [writes](as_sent) it, hashed: databases don't agree on which letters are the same.
pub(crate) fn mark(address: &str) -> String {
    mark_of(&as_sent(address))
}

fn mark_of(written: &str) -> String {
    hex(&Sha256::digest(written))
}

/// Writes down that `people` manage users now. Those who weren't known yet have heard of every change up
/// to `told`.
async fn remember(people: BTreeMap<String, String>, told: i64) -> laravel::Result<()> {
    let marks: Vec<String> = people.keys().cloned().collect();
    let theirs = db::table(MANAGERS)
        .filter(col("mark").is_in(marks))
        .use_write_connection();
    let at = now();
    theirs.clone().update(values! { seen_at: at }).await?;
    let known: Vec<String> = theirs.pluck("mark").await?;
    let new: Vec<db::Values> = people
        .into_iter()
        .filter(|(mark, _)| !known.contains(mark))
        .map(|(mark, address)| values! { mark: mark, address: address, seen_at: at, told: told, next_at: at })
        .collect();
    if !new.is_empty() {
        db::table(MANAGERS).insert_or_ignore(new).await?;
    }

    Ok(())
}

/// Writes down who manages users now, and lets go who did a month ago.
pub(crate) async fn look<U: AdminUser>() -> laravel::Result<()> {
    transaction_within(HOLDS, async |_| {
        // Behind the same row as a change, so that neither waits for the other in a circle.
        let owed: Option<Option<i64>> = store::settings_row().lock_for_update().value("owed").await?;
        // Whoever is new has heard of nothing, and is owed nothing: they came after the change.
        let owed = owed.flatten();
        let_go(owed).await?;
        let newest: Option<i64> = match owed {
            Some(owed) => Some(owed),
            None => db::table(CHANGES).use_write_connection().max("id").await?,
        };
        // Read behind that row: see [`forget`].
        remember(addresses::<U>().await?, newest.unwrap_or(0)).await
    })
    .await?;
    db::table(MANAGERS)
        .filter(col("seen_at").le(forgotten()))
        .delete()
        .await?;

    Ok(())
}

/// Deletes the changes that everybody heard of, or that were given up, and that no word needs any more: one goes the
/// way of a day before the first change it is about.
async fn let_go(owed: Option<i64>) -> laravel::Result<()> {
    let heard: Option<i64> = match owed {
        Some(newest) => owing(newest).min("told").await?,
        None => None,
    };
    let Some(heard) = heard else {
        let old = now() - SETTLED.hours();
        db::table(CHANGES).filter(col("created_at").lt(old)).delete().await?;
        return Ok(());
    };
    let first: Option<Timestamp> = db::table(CHANGES)
        .filter(col("id").gt(heard))
        .use_write_connection()
        .order_by(col("id").asc())
        .limit(1)
        .value("created_at")
        .await?;
    let old = first.unwrap_or_else(now) - SETTLED.hours();
    db::table(CHANGES)
        // Whatever the clocks of two copies say.
        .filter(col("id").le(heard))
        .filter(col("created_at").lt(old))
        .delete()
        .await?;

    Ok(())
}

/// Whoever managed users before this is told no more.
fn forgotten() -> Timestamp {
    now() - (KNOWN_FOR * 24).hours()
}

/// Forgets an address, given as the log [writes](as_sent) it.
///
/// It holds the settings' row, as everybody does who writes down who manages users, and they read that only behind it.
/// Otherwise one who had read it already would write the address down again.
pub(crate) async fn forget(written: &str) -> laravel::Result<()> {
    let theirs = mark_of(written);
    transaction_within(HOLDS, async move |_| {
        store::hold().await?;
        // Compared here: databases don't agree on which letters are the same.
        let by: Vec<String> = db::table(CHANGES)
            .use_write_connection()
            .distinct()
            .pluck("by_address")
            .await?;
        for by in by.iter().filter(|by| mark(by) == theirs) {
            db::table(CHANGES)
                .filter(col("by_address").eq(by.as_str()))
                .update(values! { by_address: SOMEBODY })
                .await?;
        }
        db::table(MANAGERS).filter(col("mark").eq(theirs)).delete().await?;

        Ok(())
    })
    .await
}

/// With each mail that goes: tells whoever is owed a word, `owed` says whether somebody is, and looks now
/// and then who manages users. Nobody waits for either, and mostly there is nothing to do.
pub(crate) fn beside_a_mail(mailer: &Inject<Mailer>, owed: Option<i64>) {
    let notices = mailer.notices();
    if owed.is_some() && !notices.is_at_it.load(Ordering::Acquire) {
        begin(mailer);
    }
    let at = now().as_second();
    let looked = notices.looked.load(Ordering::Acquire);
    // The first mail only sets the clock: a copy that lives for a mail or two has nothing to add.
    if looked == i64::MAX || at - looked >= LOOKS {
        let is_mine = notices
            .looked
            .compare_exchange(looked, at, Ordering::AcqRel, Ordering::Acquire);
        if is_mine.is_ok() && looked != i64::MAX {
            let looking = mailer.looks();
            // Refused while the application stops.
            let _ = laravel::task::background(looking);
        }
    }
}

/// Has a task of this copy tell whoever is owed a word, now and until nobody is.
fn begin(mailer: &Inject<Mailer>) {
    let mailer = mailer.clone();
    mailer.notices().owed.notify_one();
    if mailer.notices().is_at_it.swap(true, Ordering::AcqRel) {
        return;
    }
    // Not the application's own work: that would have its end wait for the next try, hours away.
    drop(laravel::task::spawn(async move {
        let notices = mailer.notices();
        loop {
            let at_it = AtIt(&notices.is_at_it);
            while let Some(wait) = until_the_next().await {
                let _ = tokio::time::timeout(wait, notices.owed.notified()).await;
            }
            drop(at_it);
            // One that was written down between the last look and here found this task at it.
            let is_asked = notices.owed.notified().now_or_never().is_some();
            if !is_asked || notices.is_at_it.swap(true, Ordering::AcqRel) {
                break;
            }
        }
    }));
}

/// Tells everybody whose turn it is, and says how long there is to wait for the next of them, or `None`
/// when nobody is owed anything.
async fn until_the_next() -> Option<Duration> {
    let told = work::to_its_end(tell_all()).await.and_then(|told| told);
    let seconds = match told {
        Ok(None) => return None,
        Ok(Some(next)) => (next.as_second() - now().as_second()).clamp(1, LONGEST_WAIT),
        Err(error) => {
            tracing::error!(
                error = format!("{error:#}"),
                "Email: whether somebody who manages users is to be told of a change can't be read"
            );
            60
        }
    };

    Some(Duration::from_secs(seconds.unsigned_abs()))
}

/// Those who haven't heard of the change `newest` yet, or of one before it.
fn owing(newest: i64) -> Builder {
    db::table(MANAGERS)
        .filter(col("told").lt(newest))
        .filter(col("seen_at").gt(forgotten()))
        .use_write_connection()
}

/// Tells everybody whose turn it is. Says when the next one's is, or `None` when nobody is owed a word.
pub(crate) async fn tell_all() -> laravel::Result<Option<Timestamp>> {
    let Some(newest) = store::settings_row().value::<Option<i64>>("owed").await?.flatten() else {
        return Ok(None);
    };
    let mailer = laravel::resolve::<Mailer>().await?;
    loop {
        let due: Vec<Known> = owing(newest)
            .filter(col("next_at").le(now()))
            .select(["id", "address", "seen_at", "told", "told_besides", "tries", "sender"])
            // Whoever is known longest first: whoever makes managers of a thousand strangers puts them behind.
            .order_by(col("id").asc())
            .limit(FEW)
            .get()
            .await?;
        if due.is_empty() {
            break;
        }
        // One after the other, whoever else of this copy is at it: they take no place at the connection, and it has one
        // that is kept free of the ordinary mails.
        for one in &due {
            let _one_at_a_time = mailer.notices().telling.lock().await;
            tell(one, newest).await?;
        }
    }
    let next: Option<Timestamp> = owing(newest)
        .order_by(col("next_at").asc())
        .limit(1)
        .value("next_at")
        .await?;
    if next.is_some() {
        return Ok(next);
    }
    let is_newest = transaction_within(HOLDS, async move |_| {
        let ended = store::settings_row()
            .filter(col("owed").eq(newest))
            .update(values! { owed: None::<i64> })
            .await?;

        Ok(ended > 0)
    })
    .await?;

    // Another change was made meanwhile.
    Ok((!is_newest).then(now))
}

/// Tells one of them of what they haven't heard, unless somebody else is at it.
async fn tell(one: &Known, newest: i64) -> laravel::Result<()> {
    let row = || db::table(MANAGERS).filter(col("id").eq(one.id));
    let is_mine = row()
        .filter(col("told").eq(one.told))
        .filter(col("tries").eq(one.tries))
        .update(values! { tries: one.tries + 1, next_at: now() + CLAIMED.minutes() })
        .await?;
    if is_mine == 0 {
        return Ok(());
    }
    let Some(changes) = unheard(one.told, newest).await? else {
        row().update(values! { told: newest, tries: 0 }).await?;
        return Ok(());
    };
    let is_told = async |up_to: i64| {
        row()
            .update(values! { told: up_to, tries: 0, next_at: now() + COLLECTED.minutes() })
            .await
    };
    let goes = async |way: Way| {
        let message = message(one, &changes, way.before.is_some());
        goes(way, &one.address, message).await
    };

    // First by the way of whoever hasn't been told since: the one below may take its time to say no.
    let settled = settled_way(&changes).await?;
    let mut besides = false;
    if one.told_besides < newest {
        let since = way_before(one.told_besides.max(one.told), newest).await?;
        if let Some(since) = since.filter(|since| !settled.as_ref().is_some_and(|settled| settled.is(since))) {
            besides = goes(since).await;
        }
    }
    let is_settled = settled.is_some();
    let mut went = false;
    if let Some(mut way) = settled {
        let sender = way.before.as_mut().map(|before| {
            let choices = &mut before.choices;
            if let Some(sender) = sender_of(one, &choices.from_address) {
                (choices.from_address, choices.from_name) = (sender, String::new());
            }
            choices.from_address.clone()
        });
        went = goes(way).await;
        if went && sender != one.sender {
            row().update(values! { sender: sender }).await?;
        }
    }
    if !went && !besides && one.told_besides < newest {
        besides = goes(Way::of_today()).await;
    }
    // Where mail reached nobody a day ago, there is no better way than the others.
    if went || !is_settled && besides {
        is_told(newest).await?;
        return Ok(());
    }
    if besides {
        row().update(values! { told_besides: newest }).await?;
    }
    let old = now() - (TRIED_FOR * 24).hours();
    let given_up: Option<i64> = db::table(CHANGES)
        .filter(col("id").between(changes.first, newest))
        .filter(col("created_at").lt(old))
        .max("id")
        .await?;
    if let Some(given_up) = given_up {
        tracing::error!(
            manager = one.id,
            change = given_up,
            by_another_way = besides || one.told_besides >= given_up,
            "Email: for {TRIED_FOR} days somebody who manages users couldn't be told, by the way email went before, that \
             where this site's email goes was changed. It isn't tried any more"
        );
        is_told(given_up).await?;
        return Ok(());
    }
    let tries = usize::try_from(one.tries).unwrap_or(usize::MAX);
    let wait = PUT_OFF.get(tries).or(PUT_OFF.last()).copied().unwrap_or(1);
    row().update(values! { next_at: now() + wait.minutes() }).await?;
    tracing::warn!(
        manager = one.id,
        by_another_way = besides || one.told_besides >= newest,
        "Email: somebody who manages users couldn't be told yet, by the way email went before, that where this site's \
         email goes was changed. It is tried again in {wait} minutes"
    );

    Ok(())
}

/// What was changed after the change `told`, up to `newest`.
async fn unheard(told: i64, newest: i64) -> laravel::Result<Option<Unheard>> {
    #[derive(db::FromRow)]
    struct When {
        id: i64,
        created_at: Timestamp,
    }

    let changes = || {
        db::table(CHANGES)
            .filter(col("id").gt(told))
            .filter(col("id").le(newest))
            .use_write_connection()
    };
    let when = changes().select(["id", "created_at"]).limit(1);
    let first: Option<When> = when.clone().order_by(col("id").asc()).first().await?;
    let last: Option<When> = when.order_by(col("id").desc()).first().await?;
    let Some((first, last)) = first.zip(last) else {
        return Ok(None);
    };
    // Each of them once, however often it was made: whoever makes many small ones hides no other behind them.
    let by: Vec<String> = changes().distinct().limit(NAMED).pluck("by_address").await?;
    let about: Vec<String> = changes()
        .distinct()
        .order_by(col("about").asc())
        .limit(NAMED)
        .pluck("about")
        .await?;

    Ok(Some(Unheard {
        first: first.id,
        from: first.created_at,
        to: last.created_at,
        by: by.into_iter().collect(),
        about,
    }))
}

/// Another sender than the settings named before the change, when the word didn't go with that one. A server
/// takes no mail from an address it doesn't know, and whoever is about to change the connection could name
/// one first. So the tries take turns: the sender of then, the one the last word went with, the
/// application's own.
fn sender_of(one: &Known, of_then: &str) -> Option<String> {
    let mut others: Vec<&str> = one.sender.iter().map(String::as_str).chain([""]).collect();
    others.retain(|other| *other != of_then);
    others.dedup();
    let turn = usize::try_from(one.tries).unwrap_or(0) % (others.len() + 1);

    turn.checked_sub(1).map(|nth| others[nth].to_owned())
}

/// The way the site's mail went a day before the first of `changes`, or the first way since that brought it to
/// anybody. `None` when there is none, as on a new site.
async fn settled_way(changes: &Unheard) -> laravel::Result<Option<Way>> {
    let from = changes.from - SETTLED.hours();
    let written = db::table(CHANGES)
        .filter(col("id").le(changes.first))
        .filter(col("created_at").ge(from));

    first_that_reaches(written.order_by(col("id").asc())).await
}

/// The way it went before the first change after `told`, up to `newest`.
async fn way_before(told: i64, newest: i64) -> laravel::Result<Option<Way>> {
    let next: Option<i64> = db::table(CHANGES)
        .filter(col("id").gt(told))
        .filter(col("id").le(newest))
        .use_write_connection()
        .min("id")
        .await?;
    let Some(next) = next else {
        return Ok(None);
    };
    let written = db::table(CHANGES).filter(col("id").le(next)).limit(1);

    first_that_reaches(written.order_by(col("id").desc())).await
}

/// The first of the ways that `written` names that brings mail to people.
async fn first_that_reaches(written: Builder) -> laravel::Result<Option<Way>> {
    let ways: Vec<String> = written
        .filter(col("before").is_not_null())
        .use_write_connection()
        .pluck("before")
        .await?;
    for before in ways {
        let Ok(before) = serde_json::from_str::<State>(&before) else {
            continue;
        };
        if before.choices.main.is_some() {
            return Ok(Some(Way {
                mailer: MAILER.to_owned(),
                before: Some(before),
            }));
        }
        if let Some(own) = config::without_connections()
            && mailer_reaches_people(&own.name).await != Reach::Nobody
        {
            return Ok(Some(Way {
                mailer: own.name,
                before: Some(before),
            }));
        }
    }

    Ok(None)
}

/// Whether the mail went that way.
async fn goes(way: Way, address: &str, message: Message) -> bool {
    let sending = async { mail::mailer(&way.mailer).to(address).send(message).await };

    let sending = engine::as_a_word(way.before, sending);
    let sent = tokio::time::timeout(Duration::from_secs(BY_ONE_WAY), sending).await;

    matches!(sent, Ok(Ok(_)))
}

/// What they read. It holds no word that somebody chose but the addresses of those who made the changes.
fn message(one: &Known, changes: &Unheard, is_before: bool) -> Message {
    let app = &laravel::config().app;
    let site = in_a_line(&app.name);
    let (from, to) = (when::shown(changes.from), when::shown(changes.to));
    let at = if from == to {
        format!("on {from}")
    } else {
        format!("between {from} and {to}")
    };
    let mut text = format!("How {site} ({}) sends its email was changed {at}.\n\n", app.url);
    let own = mailbox(&one.address);
    let is_theirs = changes.by.iter().all(|by| mailbox(by) == own);
    // Whoever manages users no more is told that something was changed, and not by whom or what.
    let is_manager = one.seen_at >= changes.from;
    if is_manager {
        text.push_str("What was changed:\n");
        for about in &changes.about {
            let _ = writeln!(text, "- {about}");
        }
        text.push_str("\nWho changed it:\n");
        for by in &changes.by {
            let _ = if mailbox(by) == own {
                writeln!(text, "- somebody signed in as you ({by})")
            } else {
                writeln!(text, "- {by}")
            };
        }
        text.push('\n');
    }
    let why = match (is_manager, is_theirs) {
        (true, true) => {
            "If that was you, there is nothing to do.\n\nIf it wasn't, choose a new password now and tell whoever runs \
             the site"
        }
        (true, false) => {
            "You get this because you manage the users of the site. If you know of it, there is nothing to do.\n\nIf \
             you don't, ask them, and not by email. If it wasn't them, look at Email, Settings, give their account a \
             new password and tell whoever runs the site"
        }
        (false, _) => {
            "You get this because you managed the users of the site until lately. If you know why you don't any more, \
             there is nothing to do.\n\nIf you don't, tell whoever runs the site, and not by email"
        }
    };
    let which = if is_before {
        "This email went the way the site's email went before the change."
    } else {
        "This email went the way the site's email goes since the change."
    };
    let _ = write!(
        text,
        "{why}: links to choose a new password and sign-in codes may be going to somebody else.\n\n{which}\n"
    );

    Message::new()
        .subject(format!("The email settings of {site} were changed"))
        .text(text)
}
