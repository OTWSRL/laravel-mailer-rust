//! What ends: the log's old entries, all of them after "Delete all", those of a deleted user, and
//! the marks of the limits per person.
//!
//! It runs once a day by the application's scheduler, with every hundredth mail, and after what
//! asks for it. Each statement takes a stretch of ids and no list of them, and each stretch is a
//! transaction of its own: mails go on being written between two of them, on every database.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::db::{self, Condition, col, values};
use laravel::event::Event;
use laravel::model::Deleted;
use laravel::time::ToSpan;
use otwdesign_admin::AdminUser;

use crate::log::{CONTENTS, LOG, lowered};
use crate::presses;
use crate::store::{self, now};

const FORGET: &str = "mailer_forget";

/// How many ids one stretch covers.
const STRETCH: i64 = 1_000;

/// How long others have the database to themselves between two stretches. On SQLite one writer
/// holds all of it.
const BREATH: Duration = Duration::from_millis(5);

/// How many addresses are looked for in one pass over the log.
const ADDRESSES: u64 = 20;

/// Whether this copy of the application is at it. Two of them do no harm, only the same work.
static AT_IT: AtomicBool = AtomicBool::new(false);

struct Turn;

impl Turn {
    fn take() -> Option<Self> {
        (!AT_IT.swap(true, Ordering::AcqRel)).then_some(Self)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        AT_IT.store(false, Ordering::Release);
    }
}

/// Runs [`sweep`] without anybody waiting for it.
pub(crate) fn in_the_background() {
    let begun = laravel::task::background(async {
        let Some(_turn) = Turn::take() else {
            return Ok(());
        };
        sweep().await.map(|_| ())
    });
    if begun.is_err() {
        // The application is shutting down. The next one of them does it.
        tracing::debug!("Email: the email log's clean-up waits for its next turn");
    }
}

/// Deletes what has to go, and says how many entries that were.
pub(crate) async fn sweep() -> laravel::Result<u64> {
    presses::sweep().await?;
    let forgotten = forget_all().await?;
    let choices = store::state(None).await?.choices;
    let old = now() - (choices.days.clamp(1, store::MOST_DAYS) * 24).hours();
    // The newest of the old ones. Ids and times grow together, so nothing past it is looked at.
    let newest: Option<i64> = db::table(LOG)
        .filter(col("created_at").lt(old))
        .order_by(col("created_at").desc())
        .select(["id"])
        .limit(1)
        .value("id")
        .await?;
    let end = newest.unwrap_or(0).max(choices.cleared_to);
    let gone = stretches(end, col("id").le(choices.cleared_to) | col("created_at").lt(old)).await?;
    if !choices.keeps_content {
        forget_contents().await?;
    }

    Ok(forgotten + gone)
}

/// Deletes the entries up to `end` that `which` holds for, and what their mails said.
async fn stretches(end: i64, which: Condition) -> laravel::Result<u64> {
    let mut gone = 0;
    let mut done = 0;
    while let Some(from) = next(LOG, "id", done).await?.filter(|from| *from <= end) {
        let to = end.min(from + STRETCH - 1);
        let which = which.clone();
        gone += db::transaction(async move |_| {
            let entries = db::table(LOG).filter(col("id").between(from, to)).filter(which);
            db::table(CONTENTS)
                .filter(col("log_id").between(from, to))
                .filter(col("log_id").is_in(entries.clone().select(["id"])))
                .delete()
                .await?;

            entries.delete().await
        })
        .await?;
        done = to;
        tokio::time::sleep(BREATH).await;
    }

    Ok(gone)
}

/// The first id of `table` after `done`: ids that are gone take no time.
async fn next(table: &'static str, id: &'static str, done: i64) -> laravel::Result<Option<i64>> {
    db::table(table)
        .filter(col(id).gt(done))
        .order_by(col(id).asc())
        .limit(1)
        .value(id)
        .await
}

/// Deletes what every mail said. Whoever switched the keeping off meant what is there, too.
async fn forget_contents() -> laravel::Result<()> {
    let mut done = 0;
    while let Some(from) = next(CONTENTS, "log_id", done).await? {
        done = from + STRETCH - 1;
        db::table(CONTENTS)
            .filter(col("log_id").between(from, done))
            .delete()
            .await?;
        tokio::time::sleep(BREATH).await;
    }

    Ok(())
}

/// Deletes the entries of the people who were deleted.
async fn forget_all() -> laravel::Result<u64> {
    #[derive(db::FromRow)]
    struct Asked {
        id: i64,
        address: String,
    }

    let mut gone = 0;
    loop {
        let asked: Vec<Asked> = db::table(FORGET)
            .order_by(col("id").asc())
            .select(["id", "address"])
            .limit(ADDRESSES)
            .use_write_connection()
            .get()
            .await?;
        let Some(last) = asked.last().map(|one| one.id) else {
            return Ok(gone);
        };
        gone += forget(asked.iter().map(|one| one.address.as_str())).await?;
        // Those written down meanwhile have a greater id.
        db::table(FORGET).filter(col("id").le(last)).delete().await?;
    }
}

/// Deletes the entries that name one of `addresses`, wherever they name it.
pub(crate) async fn forget(addresses: impl Iterator<Item = &str>) -> laravel::Result<u64> {
    let named: Vec<Condition> = addresses
        .flat_map(|address| {
            let address = lowered(address);
            [
                col("others").contains(format!(" {address}\n")),
                col("to_address").eq(address),
            ]
        })
        .collect();
    let newest: Option<i64> = db::table(LOG).max("id").await?;

    stretches(newest.unwrap_or(0), db::any(named)).await
}

/// Writes down that the entries of a deleted user have to go. It runs inside the transaction that
/// deletes them, so both happen or neither does; the entries themselves go after it, since there
/// may be many.
pub(crate) async fn goes_with<U: AdminUser>(event: Event<Deleted<U>>) -> laravel::Result<()> {
    let address = lowered(&event.model.admin_email());
    if address.is_empty() || !store::is_installed().await? {
        return Ok(());
    }
    db::table(FORGET)
        .insert(values! { address: address, created_at: now() })
        .await?;
    db::after_commit(async || {
        in_the_background();
        Ok(())
    })
    .await
}
