//! Many who search the log at once, beside somebody who does something else.
//!
//! Only the database servers show it: they let a table be held while the rest is used.

mod common;

use std::time::{Duration, Instant};

use common::*;
use futures_util::future::join_all;
use laravel::db;
use laravel::testing::prelude::*;
use otwdesign_mailer::READ_MAIL_LOG;
use spatie_permission::HasRoles;
use tokio::sync::oneshot;
use tokio::time::sleep;

const SEARCH: &str = "/admin/email-log?s=nobody-has-this";
const FAR: &str = "/admin/email-log?paged=4000";

/// Holds the log's table until the other side is dropped.
fn hold(lock: &'static str) -> laravel::Result<(oneshot::Receiver<()>, oneshot::Sender<()>)> {
    let (locked, is_locked) = oneshot::channel();
    let (free, is_free) = oneshot::channel::<()>();
    laravel::task::background(async move {
        db::transaction(async move |tx| {
            tx.query(lock).unprepared().await?;
            let _ = locked.send(());
            let _ = is_free.await;
            if lock.starts_with("lock tables") {
                tx.query("unlock tables").unprepared().await?;
            }
            Ok(())
        })
        .await
    })?;

    Ok((is_locked, free))
}

/// The statement that holds it, or none on a database where a test can't.
fn lock() -> Option<&'static str> {
    match database().0.as_str() {
        "postgres" => Some("lock table mailer_log in access exclusive mode"),
        "mysql" | "mariadb" => Some("lock tables mailer_log write"),
        _ => None,
    }
}

/// Each page of the list says how many entries there are. On a large log that takes a while, and six people
/// who have it open in three tabs each are no more than a morning at an office.
#[laravel::test]
async fn the_log_in_everybodys_tabs_leaves_the_database_to_everybody_else() -> laravel::Result<()> {
    let Some(lock) = lock() else {
        left_out("a test can't lock one table there and use the others");
        return Ok(());
    };
    let world = World::default();
    let app = apart(&world, "tabs", |builder| builder.with_env("APP_DEBUG", "false")).await;
    app.scope(async || {
        role_with("reader", &[READ_MAIL_LOG]).await?;
        let eve = account("Eve", "").await?;
        let mut tabs = Vec::new();
        for name in ["Bob", "Cy", "Di", "Ed", "Flo", "Gus"] {
            let browser = Browser::of(&app, &account(name, "reader").await?).await;
            for path in [
                "/admin/email-log",
                "/admin/email-log?view=sent",
                "/admin/email-log?paged=2",
            ] {
                tabs.push((browser.clone(), path));
            }
        }
        let (is_locked, free) = hold(lock)?;
        is_locked.await.expect("it is locked");
        let tabs = join_all(tabs.iter_mut().map(|(tab, path)| tab.get(path)));
        let others = async {
            sleep(Duration::from_millis(500)).await;
            let began = Instant::now();
            app.get("/admin/login").await.assert_ok();
            let credentials = [("email", eve.email.as_str()), ("password", PASSWORD)];
            app.post("/admin/login").form(credentials).await;
            let took = began.elapsed();
            drop(free);

            took
        };
        let (tabs, others) = tokio::join!(tabs, others);
        assert!(
            others < Duration::from_secs(1),
            "a page and a sign-in waited for {others:?}"
        );
        for tab in &tabs {
            assert!(tab.status().as_u16() < 400, "each has its turn: {}", tab.status());
        }

        Ok(())
    })
    .await
}

/// The log is held here, so each statement that reads it takes as long as the test likes: what a search
/// on millions of entries is for the rest of the application.
#[laravel::test]
async fn sixteen_searches_at_once_leave_the_database_to_everybody_else() -> laravel::Result<()> {
    let Some(lock) = lock() else {
        left_out("a test can't lock one table there and use the others");
        return Ok(());
    };
    let world = World::default();
    let app = apart(&world, "readers", |builder| builder.with_env("APP_DEBUG", "false")).await;
    app.scope(async || {
        role_with("reader", &[READ_MAIL_LOG]).await?;
        let (bob, eve) = (account("Bob", "reader").await?, account("Eve", "reader").await?);
        let (mut bobs, mut eves) = (Browser::of(&app, &bob).await, Browser::of(&app, &eve).await);
        let (is_locked, free) = hold(lock)?;
        is_locked.await.expect("it is locked");

        // Sixteen tabs of one browser, which are closed again after a second: that stops no statement.
        let opened = bobs.clone();
        let tabs = || {
            join_all((0..16).map(|nth| {
                let mut tab = opened.clone();
                async move { tab.get(if nth % 2 == 0 { SEARCH } else { FAR }).await }
            }))
        };
        assert!(tokio::time::timeout(Duration::from_secs(1), tabs()).await.is_err());

        let began = Instant::now();
        let others = async {
            sleep(Duration::from_millis(500)).await;
            let began = Instant::now();
            app.get("/admin/login").await.assert_ok();
            Browser::of(&app, &eve).await;

            began.elapsed()
        };
        let hers = async {
            let search = eves.get(SEARCH).await;

            (search, began.elapsed())
        };
        let freeing = async {
            sleep(Duration::from_secs(12)).await;
            drop(free);
        };
        let (tabs, others, (hers, after), ()) = tokio::join!(tabs(), others, hers, freeing);
        assert!(
            others < Duration::from_secs(1),
            "a page and a sign-in waited for {others:?}"
        );
        for tab in &tabs {
            tab.assert_status(429);
            // The admin's own page, which has words for it.
            assert!(tab.text().contains("\"error\":{\"status\":429"), "{}", tab.text());
        }
        hers.assert_ok();
        assert!(
            after >= Duration::from_secs(12),
            "hers had its place, beside his: {after:?}"
        );

        // Once it is free, he searches again.
        bobs.get(SEARCH).await.assert_ok();
        bobs.get(FAR).await.assert_redirect();

        Ok(())
    })
    .await
}

/// A list waits for its place and then for the database, and an entry for the database. Whoever asked may be
/// nobody any more by the time there is an answer.
#[laravel::test]
async fn an_answer_that_took_long_is_for_who_may_have_it_then() -> laravel::Result<()> {
    let Some(lock) = lock() else {
        left_out("a test can't lock one table there and use the others");
        return Ok(());
    };
    let world = World::default();
    let app = apart(&world, "late", |builder| builder.with_env("APP_DEBUG", "false")).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        settings(laravel::db::values! { keeps_content: true }).await?;
        send("An invoice").await?;
        let (ada, eve) = (
            account("Ada", "administrator").await?,
            account("Eve", "administrator").await?,
        );
        let (adas, eves) = (Browser::of(&app, &ada).await, Browser::of(&app, &eve).await);
        let (is_locked, free) = hold(lock)?;
        is_locked.await.expect("it is locked");
        let asked = async |browser: Browser<'_>| {
            let (mut list, mut entry) = (browser.clone(), browser);
            let (list, entry) = tokio::join!(list.get("/admin/email-log"), entry.get("/admin/email-log/1/card"));

            [list, entry]
        };
        let dismissing = async {
            sleep(Duration::from_millis(600)).await;
            eve.sync_roles(["subscriber"]).await?;
            sleep(Duration::from_millis(900)).await;
            drop(free);

            Ok::<_, laravel::Error>(())
        };
        let (still, gone, dismissed) = tokio::join!(asked(adas), asked(eves), dismissing);
        dismissed?;
        for answer in &still {
            answer.assert_ok();
            assert!(answer.text().contains("An invoice"));
        }
        for (answer, status) in gone.iter().zip([403, 404]) {
            answer.assert_status(status);
            assert!(!answer.text().contains("An invoice"));
        }

        Ok(())
    })
    .await
}
