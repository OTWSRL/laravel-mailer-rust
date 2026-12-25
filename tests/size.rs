//! The log of a site that sends a lot: a million mails, each with the longest subject there can be
//! and one in a hundred to the most people there can be. `./tests/size.sh` runs it on each database;
//! by itself `cargo test` leaves it out.

mod common;

use std::time::Instant;

use common::*;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;

const LOG: &str = "/admin/email-log";
const MILLION: i64 = 1_000_000;

/// Fills the log with a million entries, a tenth of them older than any is kept.
async fn fill(connection: i64) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    let long = "A subject as long as they come, ".repeat(10);
    let others: String = (0..99)
        .map(|nth| format!("cc somebody.with.a.long.name.{nth}@department.example.test\n"))
        .collect();
    for nth in 1..=1_000_i64 {
        db::table("mailer_log")
            .insert(values! {
                mail: format!("m{nth}"),
                status: ["sent", "failed", "unsure", "stopped"][usize::from(nth % 50 == 0) * (nth as usize / 50 % 4)],
                connection_id: connection,
                to_address: format!("person{nth}@example.test"),
                others: (nth % 100 == 0).then(|| others.clone()),
                subject: long[..250].to_owned(),
                content: "off",
                created_at: now,
                updated_at: now,
            })
            .await?;
    }
    // Each round doubles them. The databases leave gaps between the ids of rows that are copied, so
    // a round takes so many rows and not so many ids.
    let mut there = 1_000;
    while there < MILLION {
        let more = there.min(MILLION - there);
        db::query!(
            "insert into mailer_log (mail, status, tries, connection_id, to_address, others, more, subject, content, created_at, updated_at) \
             select concat('m', id, '-', id + {there}), status, tries, connection_id, concat('person', id + {there}, '@example.test'), others, \
             more, subject, content, created_at, updated_at from mailer_log order by id limit {more}"
        )
        .insert()
        .await?;
        there += more;
    }
    let old = nth(MILLION / 10).await?;
    db::table("mailer_log")
        .filter(col("id").lt(old))
        .update(values! { created_at: now - (24 * 400).hours() })
        .await?;
    db::table("mailer_log")
        .filter(col("id").eq(old))
        .update(values! { subject: "The needle" })
        .await?;

    Ok(())
}

/// The id of the entry that so many are older than.
async fn nth(older: i64) -> laravel::Result<i64> {
    let id: Option<i64> = db::table("mailer_log")
        .order_by(col("id").asc())
        .offset(older.unsigned_abs())
        .limit(1)
        .value("id")
        .await?;

    Ok(id.expect("there are that many"))
}

#[laravel::test]
#[ignore = "it writes a million rows: ./tests/size.sh"]
async fn a_log_of_a_million_mails() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        let began = Instant::now();
        fill(coop).await?;
        println!("filled in {:?}", began.elapsed());
        assert_eq!(rows("mailer_log").await?, 1_000_000);
        let mut browser = Browser::of(&app, &ada).await;

        for (what, path, most) in [
            ("the first page", LOG.to_owned(), 3_000),
            ("page 100", format!("{LOG}?paged=100"), 3_000),
            ("the last page", format!("{LOG}?paged=50000"), 5_000),
            ("the failed ones", format!("{LOG}?view=failed"), 3_000),
            ("a search that finds much", format!("{LOG}?s=person"), 5_000),
            ("a search that finds one", format!("{LOG}?s=needle"), 5_000),
            ("a search that finds nothing", format!("{LOG}?s=nobody-has-this"), 5_000),
            ("an entry with a hundred people", format!("{LOG}/{}/card", nth(MILLION / 2 + 99).await?), 1_000),
        ] {
            let began = Instant::now();
            let page = browser.page(&path).await;
            let took = began.elapsed();
            println!("{what}: {took:?}, {} bytes", page.to_string().len());
            assert!(took.as_millis() < most, "{what} took {took:?}");
        }

        // A mail costs what it does with an empty log.
        let began = Instant::now();
        for nth in 0..50 {
            send(&format!("Beside a million, {nth}")).await?;
        }
        println!("a mail: {:?}", began.elapsed() / 50);

        // What the night does: a tenth of them is too old.
        let began = Instant::now();
        let mut slowest = std::time::Duration::ZERO;
        let night = app.command("mailer:clean");
        let mails = async {
            for nth in 0..40 {
                let began = Instant::now();
                send(&format!("Beside the night, {nth}")).await?;
                slowest = slowest.max(began.elapsed());
                laravel::task::sleep(25.milliseconds()).await;
            }

            Ok::<(), laravel::Error>(())
        };
        let (_, mails) = tokio::join!(night, mails);
        mails?;
        println!("the night: {:?}; the slowest mail beside it: {slowest:?}", began.elapsed());
        assert!(rows("mailer_log").await? < 900_200);

        // Somebody was deleted who is named in one entry of a hundred.
        let began = Instant::now();
        app.command("mailer:forget somebody.with.a.long.name.7@department.example.test").await;
        println!("forgetting an address: {:?}", began.elapsed());
        assert!(rows("mailer_log").await? < 892_000);

        // All of it: nobody waits for the rows to go, and a mail beside it comes through.
        let newest: Option<i64> = db::table("mailer_log").max("id").await?;
        let newest = newest.expect("most of them are left");
        let began = Instant::now();
        let body = serde_json::json!({ "action": "clear", "password": serde_json::to_string(PASSWORD).unwrap() });
        browser
            .send(app.post(format!("{LOG}/card")).json(body))
            .await
            .assert_ok();
        let answered = began.elapsed();
        let page = browser.page(LOG).await.to_string();
        assert!(!page.contains("person"), "nobody is shown one any more");
        let mut slowest = std::time::Duration::ZERO;
        let mut sent = 0;
        // Counting what is left would slow the servers down more than the deletion does.
        let mut oldest = 0;
        while let Some(left) = db::table("mailer_log")
            .filter(col("id").between(oldest, newest))
            .order_by(col("id").asc())
            .limit(1)
            .value::<i64>("id")
            .await?
        {
            oldest = left;
            let began = Instant::now();
            send(&format!("Beside the end, {sent}")).await?;
            slowest = slowest.max(began.elapsed());
            sent += 1;
            laravel::task::sleep(100.milliseconds()).await;
            assert!(began.elapsed().as_secs() < 5);
        }
        println!(
            "deleting all: answered after {answered:?}, gone after {:?}; the slowest of {sent} mails beside it: {slowest:?}",
            began.elapsed()
        );
        assert!(answered.as_secs() < 2, "{answered:?}");

        Ok(())
    })
    .await
}
