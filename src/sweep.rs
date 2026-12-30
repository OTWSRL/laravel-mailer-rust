//! What ends: the log's old entries, all of them after "Delete all", those of a deleted user, and
//! the marks of the limits per person. Beside it, who manages users is written down, and whoever is
//! still owed the word about a change is told.
//!
//! It runs once a day by the application's scheduler, with one mail in a hundred, and after what
//! asks for it. Each statement takes a stretch of ids and no list of them, and each stretch is a
//! transaction of its own: mails go on being written between two of them, on every database.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use laravel::db::{self, Builder, Condition, IntoExpr, col, values};
use laravel::event::Event;
use laravel::model::Deleted;
use laravel::time::{Timestamp, ToSpan};
use otwdesign_admin::{AdminUser, transaction_within};

use crate::log::{self, CONTENTS, LOG, as_sent};
use crate::secret::{hex, keyed};
use crate::service::Mailer;
use crate::store::{self, now};
use crate::{config, notice, presses};

const FORGET: &str = "mailer_forget";

/// How many ids one stretch covers.
const STRETCH: i64 = 1_000;

/// How long one deletion may take, in seconds. It holds the room behind the log's last entry on MySQL and
/// MariaDB, where every mail writes its own. A thousand of the largest contents are gone in one.
pub(crate) const HOLDS: u16 = 10;

/// How many contents are weighed at once: two hundred of the largest are forty megabytes.
const HEAVY: u64 = 200;

/// How long others have the database to themselves between two stretches. On SQLite one writer
/// holds all of it.
const BREATH: Duration = Duration::from_millis(5);

/// How many addresses are looked for in one pass over the log.
const ADDRESSES: u64 = 20;

/// How long a mail that was on its way when its reader was deleted may take to have its entry, in minutes. With
/// the three tries that a mail has where `MAIL_TRIES` says nothing else, and an entry that waits for the database, it
/// is five at most. One that is tried for longer is known by its age: see [`came_too_late`].
const ON_ITS_WAY: i64 = 10;

/// How long a mail may wait in the queue and be known then as one to somebody who was deleted meanwhile, in days: one
/// that is sent with a delay of months, or tried again by hand.
const MAY_WAIT: i64 = 366;

/// How far the clocks of two copies of the application may be apart, in seconds.
const CLOCKS: i64 = 5;

/// How much older than the entry before it one can be: it has the time at which it began to wait for the database, by the
/// clock of the copy that wrote it.
const LATE: Duration = Duration::from_secs(log::WRITING_BEHIND.as_secs() + CLOCKS.unsigned_abs());

/// Whether this copy of the application is at it. Two copies at it do no harm, only the same work.
#[derive(Debug, Default)]
pub(crate) struct Turns(AtomicU8);

const IDLE: u8 = 0;
const AT_IT: u8 = 1;
/// Something asked for it while it ran, and may have come too late for that run.
const ONCE_MORE: u8 = 2;

impl Turns {
    /// Takes the turn, or tells whoever has it to go round once more.
    fn take(&self) -> Option<Turn<'_>> {
        if self.0.swap(ONCE_MORE, Ordering::AcqRel) != IDLE {
            return None;
        }
        // Whoever asked since then is served too: this round hasn't begun.
        self.0.store(AT_IT, Ordering::Release);

        Some(Turn(&self.0))
    }
}

struct Turn<'a>(&'a AtomicU8);

impl Turn<'_> {
    /// Ends the turn, or keeps it for another round when somebody asked for one since this one
    /// began. Both in one step, so that nobody who asks in between is forgotten.
    fn end(self) -> Option<Self> {
        let ended = self
            .0
            .compare_exchange(AT_IT, IDLE, Ordering::AcqRel, Ordering::Acquire);
        if ended.is_ok() {
            // It is somebody else's by now, and not this one's to give back.
            std::mem::forget(self);
            return None;
        }
        self.0.store(AT_IT, Ordering::Release);

        Some(self)
    }
}

/// Also when a round fails or panics: the next one who asks gets a turn.
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.store(IDLE, Ordering::Release);
    }
}

/// Runs [`sweep`] without anybody waiting for it.
pub(crate) fn in_the_background() {
    let begun = laravel::task::background(async {
        let mailer = laravel::resolve::<Mailer>().await?;
        let mut turn = mailer.turns().take();
        while let Some(mine) = turn {
            sweep().await?;
            turn = mine.end();
        }

        Ok(())
    });
    if begun.is_err() {
        // The application is shutting down. The next one of them does it.
        tracing::debug!("Email: the email log's clean-up waits for its next turn");
    }
}

/// Deletes what has to go, and says how many entries that were.
pub(crate) async fn sweep() -> laravel::Result<u64> {
    // What fails here is said in the end, and keeps nothing that has to go.
    let beside = async {
        presses::sweep().await?;
        laravel::resolve::<Mailer>().await?.looks().await
    }
    .await;
    let forgotten = forget_all().await?;
    // Asked for before the settings are read: somebody may switch the keeping on after that, and what a mail says that is sent
    // from then on stays. It has a higher number.
    let newest = log::newest().await?.unwrap_or(0);
    let choices = store::state(None).await?.choices;
    let old = now() - (choices.days.clamp(1, store::MOST_DAYS) * 24).hours();
    let end = newest_before(old).await?.unwrap_or(0).max(choices.cleared_to);
    let gone = stretches(end, col("id").le(choices.cleared_to) | col("created_at").lt(old)).await?;
    // Whoever switched the keeping off meant what was there, too, and whoever switches it on meanwhile not what comes.
    let up_to = if choices.keeps_content {
        choices.kept_after
    } else {
        newest
    };
    forget_contents(up_to).await?;
    if choices.keeps_content {
        lighten(config::most_kept()).await?;
    }
    // Last, for a mail server may keep it waiting.
    notice::tell_all().await?;
    beside?;

    Ok(forgotten + gone)
}

/// The highest id of an entry from before `old`: nothing past it is looked at.
///
/// Ids and times grow together, but for two things. Many mails have the time of one second, and a database that is asked
/// for the newest of them names any. And an entry that came [`LATE`] has a higher id than younger ones. So it is the
/// highest id among those of the time in which that can be.
async fn newest_before(old: Timestamp) -> laravel::Result<Option<i64>> {
    let entries = || db::table(LOG).use_write_connection();
    let newest: Option<Timestamp> = entries()
        .filter(col("created_at").lt(old))
        .order_by(col("created_at").desc())
        .limit(1)
        .value("created_at")
        .await?;
    let Some(newest) = newest else {
        return Ok(None);
    };

    entries()
        .filter(col("created_at").between(newest - LATE, newest))
        // Asked for the highest id itself, PostgreSQL may go through all the younger entries by their ids. For a sum it
        // reads these few by the index on `created_at`, as every other server does.
        .max(db::raw!("id + 0"))
        .await
}

/// Deletes the entries up to `end` that `which` holds for, and what their mails said.
async fn stretches(end: i64, which: Condition) -> laravel::Result<u64> {
    let mut gone = 0;
    let mut done = 0;
    while let Some(from) = next(LOG, "id", done).await?.filter(|from| *from <= end) {
        let to = end.min(from + STRETCH - 1);
        let which = which.clone();
        gone += transaction_within(HOLDS, async move |_| {
            // The entries before what they said, as a mail writes them: MySQL and MariaDB hold the room behind
            // the last row too, and the other way round each would wait for the other.
            let entries = || db::table(LOG).filter(col("id").between(from, to));
            let gone = entries().filter(which).delete().await?;
            db::table(CONTENTS)
                .filter(col("log_id").between(from, to))
                .filter(col("log_id").is_not_in(entries().select(["id"])))
                .delete()
                .await?;

            Ok(gone)
        })
        .await?;
        done = to;
        tokio::time::sleep(BREATH).await;
    }

    Ok(gone)
}

/// The first id of `table` after `done`: ids that are gone take no time. It is asked where it is
/// written, as everything is that decides what goes: a copy that others read from may be behind.
async fn next(table: &'static str, id: &'static str, done: i64) -> laravel::Result<Option<i64>> {
    db::table(table)
        .use_write_connection()
        .filter(col(id).gt(done))
        .order_by(col(id).asc())
        .limit(1)
        .value(id)
        .await
}

/// Deletes what the mails of the entries up to `end` said.
async fn forget_contents(end: i64) -> laravel::Result<()> {
    let mut done = 0;
    while let Some(from) = next(CONTENTS, "log_id", done).await?.filter(|from| *from <= end) {
        done = end.min(from + STRETCH - 1);
        db::table(CONTENTS)
            .filter(col("log_id").between(from, done))
            .delete()
            .await?;
        tokio::time::sleep(BREATH).await;
    }

    Ok(())
}

/// Deletes what the oldest mails said until all that is kept weighs `most` bytes or less. Whoever can
/// make the application send a mail can make it keep one, and the disk is everybody's.
///
/// It goes by what stays, counted from the newest back: a mail goes when it and all after it are over `most`. How much there
/// is before them says nothing, so two clean-ups at once delete no more than one. For that, one statement reads the oldest
/// and what everything weighs at that moment. Two statements would leave room between them for the other clean-up.
async fn lighten(most: i64) -> laravel::Result<()> {
    #[derive(db::FromRow)]
    struct Weighed {
        log_id: i64,
        weight: i64,
        everything: i64,
    }

    let contents = || db::table(CONTENTS).use_write_connection();
    // By the index of the weights alone, and for nearly every clean-up this is all.
    let everything: Option<i64> = contents().sum("weight").await?;
    let mut stays = everything.unwrap_or(0);
    while stays > most {
        let everything = db::table(CONTENTS).select([col("weight").sum()]).into_expr();
        let oldest: Vec<Weighed> = contents()
            .select(("log_id", "weight", everything.alias("everything")))
            .order_by(col("log_id").asc())
            .limit(HEAVY)
            .get()
            .await?;
        stays = oldest.first().map_or(0, |one| one.everything);
        let mut end = None;
        for one in &oldest {
            if stays <= most {
                break;
            }
            stays -= one.weight;
            end = Some(one.log_id);
        }
        let Some(end) = end else {
            break;
        };
        contents().filter(col("log_id").le(end)).delete().await?;
        tokio::time::sleep(BREATH).await;
    }

    Ok(())
}

/// Somebody whose entries have to go.
#[derive(db::FromRow)]
struct Asked {
    id: i64,
    address: String,
    created_at: Timestamp,
}

impl Asked {
    /// Whether the mail with this id was written before the entries had to go. One that was written since is for
    /// whoever has the address now, the same person again or another. The framework gives a mail an id that begins
    /// with the time in milliseconds, and keeps it while the queue tries it again.
    fn was_before(&self, mail: &str) -> bool {
        written(mail).is_none_or(|written| written <= (self.created_at + CLOCKS.seconds()).as_millisecond())
    }
}

/// When the mail with this id was written, in milliseconds. `None` when it doesn't say.
fn written(mail: &str) -> Option<i64> {
    let digits: String = mail.chars().filter(|one| *one != '-').take(12).collect();

    i64::from_str_radix(&digits, 16).ok()
}

/// Whether the mail with this id was written to somebody who was deleted since, going by the addresses of all it goes to.
/// Its entry would stay for all of the log's days: [`forget_all`] looked for the last time ten minutes after the deletion.
///
/// Only a mail that is as old asks the database, or one that that look can't know by its number, with `asks`.
pub(crate) async fn came_too_late(
    mail: &str,
    asks: bool,
    addresses: impl Iterator<Item = &str>,
) -> laravel::Result<bool> {
    let is_long_ago = |written: i64| written < (now() - (ON_ITS_WAY - 1).minutes()).as_millisecond();
    if !asks && !written(mail).is_some_and(is_long_ago) {
        return Ok(false);
    }
    let marks: BTreeSet<String> = addresses.flat_map(marks).collect();
    let deleted_at: Vec<Timestamp> = db::table(FORGET)
        .use_write_connection()
        .filter(col("mark").is_in(marks))
        .pluck("created_at")
        .await?;

    Ok(deleted_at.into_iter().any(|created_at| {
        let one = Asked {
            id: 0,
            address: String::new(),
            created_at,
        };
        one.was_before(mail)
    }))
}

/// What is left of the address of somebody who was deleted, as the log [writes](as_sent) it: nobody without the
/// application's key can try addresses against it. The first is of today's key, and the others of those that were in use
/// before.
fn marks(address: &str) -> Vec<String> {
    let app = &laravel::config().app;
    let before = app.previous_keys.iter().map(String::as_str);

    std::iter::once(app.key.as_deref().unwrap_or_default())
        .chain(before)
        .map(|key| hex(&keyed(key.as_bytes(), format!("{FORGET} {address}").as_bytes())))
        .collect()
}

/// The mark that is written down.
fn mark(address: &str) -> String {
    marks(address).swap_remove(0)
}

/// Those `which` holds for, twenty at a time.
async fn asked(which: Condition) -> laravel::Result<Vec<Asked>> {
    db::table(FORGET)
        .filter(which)
        .order_by(col("id").asc())
        .select(["id", "address", "created_at"])
        .limit(ADDRESSES)
        .use_write_connection()
        .get()
        .await
}

/// Deletes the entries of the people who were deleted: at once, and ten minutes later once more those of mails
/// that were on their way. Of a mail that takes longer no entry is [written](came_too_late). It is about those who were
/// deleted before it began: the log's old entries wait for it, and people may be deleted one after the other.
async fn forget_all() -> laravel::Result<u64> {
    let over = now() - ON_ITS_WAY.minutes() - CLOCKS.seconds();
    let last: Option<i64> = db::table(FORGET).use_write_connection().max("id").await?;
    let there = || col("id").le(last.unwrap_or(0));
    let mut gone = 0;
    loop {
        let new = asked(there() & col("is_through").eq(false)).await?;
        if new.is_empty() {
            break;
        }
        gone += forget(&new, None, Asked::was_before).await?;
        through(&new).update(values! { is_through: true }).await?;
    }
    loop {
        let once = col("is_through").eq(true) & col("address").is_not_null();
        let old = asked(there() & once & col("created_at").lt(over)).await?;
        if old.is_empty() {
            break;
        }
        // Those whose minutes run into one another are looked for together.
        for those in old.chunk_by(|one, next| next.created_at <= one.created_at + ON_ITS_WAY.minutes()) {
            let (Some(first), Some(last)) = (those.first(), those.last()) else {
                continue;
            };
            // An entry has the time at which it began to wait for the database.
            let until = last.created_at + ON_ITS_WAY.minutes() + CLOCKS.seconds();
            gone += forget(those, Some((first.created_at - LATE, until)), Asked::was_before).await?;
        }
        through(&old).update(values! { address: None::<String> }).await?;
    }
    db::table(FORGET)
        .filter(col("created_at").lt(now() - (MAY_WAIT * 24).hours()))
        .delete()
        .await?;
    if gone > 0 {
        // The address of whoever was deleted need not have been theirs, so somebody else may miss these.
        tracing::info!(
            entries = gone,
            "Email: entries of the email log went with the people who were deleted"
        );
    }

    Ok(gone)
}

fn through(asked: &[Asked]) -> Builder {
    let ids: Vec<i64> = asked.iter().map(|one| one.id).collect();

    db::table(FORGET).filter(col("id").is_in(ids))
}

/// Deletes the entries that name `address`, as the log [writes](as_sent) it, for somebody who asks for it, and writes
/// down that those of mails on their way to it go, too.
pub(crate) async fn forget_one(address: &str) -> laravel::Result<u64> {
    let one = Asked {
        id: 0,
        address: address.to_owned(),
        created_at: now(),
    };
    // Before the log is looked through, so that no mail falls between the two.
    let note: i64 = db::table(FORGET)
        .insert_get_id(
            values! {
                address: one.address.as_str(),
                mark: mark(&one.address),
                created_at: one.created_at,
            },
            "id",
        )
        .await?;
    let gone = forget(&[one], None, |_, _| true).await?;
    db::table(FORGET)
        .filter(col("id").eq(note))
        .update(values! { is_through: true })
        .await?;

    Ok(gone)
}

/// Deletes the entries that name the address of one of `asked`, wherever they name it, of the whole log or of what was
/// written `meanwhile`, when `goes` says so of the one and of the mail's id.
///
/// The database finds them by its own collation, for which `ada@` and `áda@` may be one address, and
/// the letters are compared here: nobody's entries go with somebody else's.
async fn forget(
    asked: &[Asked],
    meanwhile: Option<(Timestamp, Timestamp)>,
    goes: fn(&Asked, &str) -> bool,
) -> laravel::Result<u64> {
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        mail: String,
        to_address: String,
        others: Option<String>,
    }
    #[derive(db::FromRow)]
    struct Ends {
        first: Option<i64>,
        last: Option<i64>,
    }

    let addresses: BTreeSet<&str> = asked.iter().map(|one| one.address.as_str()).collect();
    if addresses.is_empty() {
        return Ok(0);
    }
    let named = db::any(addresses.iter().flat_map(|address| {
        [
            col("others").contains(format!(" {address}\n")),
            col("to_address").eq(*address),
        ]
    }));
    let has_to_go = |entry: &Named| {
        let others = entry.others.iter().flat_map(|lines| lines.lines());

        others
            .filter_map(|line| line.split_once(' ').map(|(_, address)| address))
            .chain([entry.to_address.as_str()])
            .any(|address| asked.iter().any(|one| one.address == address && goes(one, &entry.mail)))
    };

    let those = || {
        let entries = db::table(LOG).use_write_connection();
        match meanwhile {
            Some((from, until)) => entries.filter(col("created_at").between(from, until)),
            None => entries,
        }
    };
    let (mut done, end) = match meanwhile {
        // Sums, as in `newest_before`: asked for the lowest id itself, PostgreSQL may go through all the older entries.
        Some(_) => {
            let ends = those().select([
                db::raw!("min(id + 0)").alias("first"),
                db::raw!("max(id + 0)").alias("last"),
            ]);
            let Some(Ends {
                first: Some(first),
                last: Some(last),
            }) = ends.first().await?
            else {
                return Ok(0);
            };

            (first - 1, last)
        }
        None => (0, log::newest().await?.unwrap_or(0)),
    };
    let mut gone = 0;
    while let Some(from) = next(LOG, "id", done).await?.filter(|from| *from <= end) {
        let to = end.min(from + STRETCH - 1);
        let found: Vec<Named> = those()
            .filter(col("id").between(from, to))
            .filter(named.clone())
            .select(["id", "mail", "to_address", "others"])
            .get()
            .await?;
        let ids: Vec<i64> = found
            .iter()
            .filter(|entry| has_to_go(entry))
            .map(|entry| entry.id)
            .collect();
        gone += log::delete(&ids).await?;
        done = to;
        tokio::time::sleep(BREATH).await;
    }

    Ok(gone)
}

/// Writes down that the entries of a deleted user have to go. It runs inside the transaction that
/// deletes them, so both happen or neither does; the entries themselves go after it, since there
/// may be many.
pub(crate) async fn goes_with<U: AdminUser>(event: Event<Deleted<U>>) -> laravel::Result<()> {
    let address = as_sent(&event.model.admin_email());
    if address.is_empty() || !store::is_installed().await? {
        return Ok(());
    }
    db::table(FORGET)
        .insert(values! { mark: mark(&address), address: address, created_at: now() })
        .await?;
    db::after_commit(async || {
        in_the_background();
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clocks of two copies of the application are never quite the same.
    #[test]
    fn a_mail_was_before_when_its_number_says_so_or_nothing() {
        let one = Asked {
            id: 1,
            address: "ada@example.test".to_owned(),
            created_at: Timestamp::from_second(1_766_000_000).expect("a time"),
        };
        let written = |seconds: i64| {
            let digits = format!("{:012x}", (1_766_000_000 + seconds) * 1_000);
            format!("{}-{}-7abc-8def-0123456789ab", &digits[..8], &digits[8..])
        };
        for (mail, was_before) in [
            (written(-86_400), true),
            (written(0), true),
            (written(5), true),
            (written(6), false),
            (written(86_400), false),
            ("old-3-1".to_owned(), true),
            (String::new(), true),
        ] {
            assert_eq!(one.was_before(&mail), was_before, "{mail}");
        }
    }

    /// Whoever has a copy of the database could try the addresses they know.
    #[tokio::test]
    async fn the_mark_of_a_deleted_address_says_nothing_without_the_applications_key() {
        let marks_with = async |key: Option<&str>, before: &[&str]| {
            let (key, before) = (key.map(ToOwned::to_owned), before.iter().map(ToString::to_string));
            let before: Vec<String> = before.collect();
            let app = laravel::Application::configure()
                .replace_env(laravel::config::Env::default())
                .with_config(move |config, _| {
                    config.app.key.clone_from(&key);
                    config.app.previous_keys.clone_from(&before);
                })
                .create();

            app.scope(async || marks("ada@example.test")).await
        };
        let old = marks_with(Some("old"), &[]).await;
        assert_eq!(old.len(), 1);
        assert_ne!(old[0], notice::mark("ada@example.test"));
        assert_ne!(old, marks_with(None, &[]).await);

        let new = marks_with(Some("new"), &["older", "old"]).await;
        assert_eq!((new.len(), &new[2]), (3, &old[0]), "known after the key was changed");
        assert_ne!(new[0], old[0]);
    }

    #[test]
    fn whoever_asks_while_it_runs_gets_another_round() {
        let turns = Turns::default();
        let mine = turns.take().expect("nobody is at it");
        assert!(turns.take().is_none(), "one at a time");
        let again = mine.end().expect("somebody asked");
        assert!(again.end().is_none(), "nobody asked since");

        drop(turns.take().expect("it is free"));
        assert!(turns.take().is_some(), "free after a round that failed, too");
    }
}
