//! The word to the managers that where this site's mail goes was changed: who gets it, by which way, and
//! what becomes of it when that way is out.

mod common;

use common::*;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::{Span, Timestamp, ToSpan};
use serde_json::{Value, json};
use spatie_permission::HasRoles;
use tokio::sync::oneshot;

const SETTINGS: &str = "/admin/settings/email";

/// Runs the clean-up, and waits until nobody has a word in hand: the application's own task may be at it already, and then
/// the command leaves it to that one.
async fn clean(app: &Application) {
    app.command("mailer:clean").await.assert_successful();
    app.scope(async || until(async || !is_busy().await.unwrap()).await)
        .await;
}

/// Moves the clock on, and not while somebody has a word in hand. Whoever has puts it off from the time it is by then,
/// and that would be hours past the test's next look.
async fn later(app: &Application, by: Span) {
    app.scope(async || until(async || !is_busy().await.unwrap()).await)
        .await;
    app.travel(by);
}

/// Whether somebody's turn to be told is now, or somebody is being told: whoever does that has them for three minutes,
/// and no try is put off by as many.
async fn is_busy() -> laravel::Result<bool> {
    let Some(newest) = newest().await? else {
        return Ok(false);
    };
    let lately = laravel::now().timestamp() - (30 * 24).hours();
    let owed: Vec<(i64, Timestamp)> = db::table("mailer_managers")
        .filter(col("told").lt(newest) & col("seen_at").gt(lately))
        .select(["tries", "next_at"])
        .get()
        .await?;
    // The clock is read after the rows. Whoever has one of them in hand read it before they wrote the row, so their three
    // minutes end within three from now, however long the database took. With a clock from before the question, somebody
    // who was taken in hand meanwhile would have theirs a moment longer than that, and pass for one who was put off.
    let now = laravel::now().timestamp();
    let is_in_hand = |until: Timestamp| until > now + 2.minutes() && until <= now + 3.minutes();

    Ok(owed
        .into_iter()
        .any(|(tries, next_at)| next_at <= now || tries > 0 && is_in_hand(next_at)))
}

/// The words that arrived since the last look: by whom, and to whom, in the order of the addresses.
fn words(world: &World) -> Vec<(String, String)> {
    let mut words: Vec<(String, String)> = world
        .arrived()
        .into_iter()
        .filter(|one| one.text.contains("How Acme Site"))
        .map(|one| (one.by, one.to[0].clone()))
        .collect();
    words.sort_by(|one, other| one.1.cmp(&other.1));

    words
}

/// Waits until something was asked to send since the last look and nobody has a word in hand, and says how often it was.
async fn at_rest(world: &World) -> usize {
    let mut asked = 0;
    until(async || {
        let is_at_rest = !is_busy().await.unwrap();
        asked += world.asked();

        is_at_rest && asked > 0
    })
    .await;

    asked
}

/// Has `mailer:forget` take `address` away once `who` manages nobody any more.
async fn forget(app: &Application, who: &Account, address: &str) -> laravel::Result<()> {
    who.remove_role("administrator").await?;
    app.command_args(["mailer:forget", address]).await.assert_successful();

    Ok(())
}

/// Makes `change` in a transaction of its own and begins `other` before it is kept, which it is as soon as another
/// transaction waits for what it holds.
async fn while_it_is_held<T>(
    app: &Application,
    change: impl AsyncFnOnce() -> laravel::Result<()>,
    other: impl AsyncFnOnce() -> T,
) -> laravel::Result<T> {
    while_it_is_held_by(
        app,
        change,
        async || Ok(()),
        async |_, free| {
            drop(free);

            other().await
        },
    )
    .await
}

/// The same with `more` that is changed once one waits. `other` is told of that, and says when the change may be kept by
/// letting go what it was given.
async fn while_it_is_held_by<T>(
    app: &Application,
    change: impl AsyncFnOnce() -> laravel::Result<()>,
    more: impl AsyncFnOnce() -> laravel::Result<()>,
    other: impl AsyncFnOnce(oneshot::Receiver<()>, oneshot::Sender<()>) -> T,
) -> laravel::Result<T> {
    let (made, is_made) = oneshot::channel();
    let (waits, one_waits) = oneshot::channel();
    let (free, is_free) = oneshot::channel::<()>();
    let holding = app.scope(async || {
        db::transaction(async |_| {
            change().await?;
            let _ = made.send(());
            until(async || is_waited_for_by(1).await.unwrap()).await;
            let _ = waits.send(());
            let _ = is_free.await;

            more().await
        })
        .await
    });
    let other = async {
        is_made.await.expect("it is made");

        other(one_waits, free).await
    };
    let (held, other) = tokio::join!(holding, other);
    held?;

    Ok(other)
}

/// Whether as many other transactions wait for the one this is asked in. SQLite doesn't tell: there one waits before its
/// first statement, and is given half a second to come to it.
async fn is_waited_for_by(many: i64) -> laravel::Result<bool> {
    let (after, waiting) = match database().0.as_str() {
        "sqlite" => (500, "select 99"),
        "postgres" => (
            0,
            "select count(*) from pg_locks where not granted and pg_backend_pid() = any(pg_blocking_pids(pid))",
        ),
        // The two look again no sooner than a tenth of a second after they were asked last.
        _ => (
            150,
            "select count(*) from information_schema.innodb_trx one join information_schema.processlist theirs \
             on theirs.id = one.trx_mysql_thread_id where one.trx_state = 'LOCK WAIT' and theirs.db = database()",
        ),
    };
    tokio::time::sleep(std::time::Duration::from_millis(after)).await;
    let waiting: Option<i64> = db::default_connection()?.query(waiting).scalar().await?;

    Ok(waiting.unwrap_or(0) >= many)
}

/// The newest change that somebody is owed a word of.
async fn newest() -> laravel::Result<Option<i64>> {
    let newest: Option<Option<i64>> = db::table("mailer_settings").value("owed").await?;

    Ok(newest.flatten())
}

/// How many are still owed a word.
async fn owed() -> laravel::Result<u64> {
    let Some(newest) = newest().await? else {
        return Ok(0);
    };

    db::table("mailer_managers")
        .filter(col("told").lt(newest))
        .count()
        .await
}

/// Whoever took a manager's session gives the others other addresses, takes their role away or deletes them
/// first, and turns the mail to themselves then.
#[laravel::test]
async fn whose_address_or_role_was_taken_first_is_told_all_the_same() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (bo, cy) = (
            account("Bo", "administrator").await?,
            account("Cy", "administrator").await?,
        );
        let dee = account("Dee", "administrator").await?;
        account("Eve", "subscriber").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        clean(&app).await;
        assert_eq!(rows("mailer_managers").await?, 4);

        later(&app, 1.hour()).await;
        let named = |id: i64| db::table("accounts").filter(col("id").eq(id));
        named(bo.id).update(values! { email: "nobody@example.test" }).await?;
        cy.sync_roles(["subscriber"]).await?;
        dee.delete().await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(said(&saved), "");
        until(async || world.state().arrived.len() >= 5).await;
        let arrived = world.arrived();
        let to = |address: &str| {
            let mut theirs = arrived.iter().filter(|one| one.to == [address]);
            let word = theirs.next().unwrap_or_else(|| panic!("{address} hears of it"));
            assert!(theirs.next().is_none());
            assert_eq!(word.by, "Coop", "the way before");

            word.text.clone()
        };
        assert!(to("nobody@example.test").contains("- the main connection\n"));
        assert!(to("ada@example.test").contains("somebody signed in as you"));
        // Whoever manages users no more isn't told who and what.
        for gone in ["bo@example.test", "cy@example.test", "dee@example.test"] {
            let text = to(gone);
            assert!(
                text.contains("until lately") && text.contains("tell whoever runs the site"),
                "{text}"
            );
            assert!(!text.contains("ada@") && !text.contains("main connection"), "{text}");
        }
        until(async || owed().await.unwrap() == 0).await;

        // A month later they are strangers.
        later(&app, 31.days()).await;
        clean(&app).await;
        let known: Vec<String> = db::table("mailer_managers")
            .order_by(col("address").asc())
            .pluck("address")
            .await?;
        assert_eq!(known, ["ada@example.test", "nobody@example.test"]);
        app.command("mailer:forget nobody@example.test")
            .await
            .assert_successful();
        assert_eq!(rows("mailer_managers").await?, 1);

        Ok(())
    })
    .await
}

/// A mail server that is out, or a service whose day is used up, puts the word off.
#[laravel::test]
async fn a_word_that_does_not_go_is_brought_later_by_the_way_before() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Later);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(said(&saved), "");
        assert!(
            at_rest(&world).await >= 4,
            "one for each of them, and one by today's way"
        );
        let both = |by: &str| {
            [
                (by.to_owned(), "ada@example.test".to_owned()),
                (by.to_owned(), "bo@example.test".to_owned()),
            ]
        };
        assert_eq!(words(&world), both("Barn"));
        assert_eq!(owed().await?, 2, "today's way may be somebody else's");
        clean(&app).await;
        assert_eq!(world.asked(), 0, "not again at once");

        // Its connection may be gone by then.
        browser.saves(SETTINGS, &[("backup", "")]).await;
        db::table("mailer_connections")
            .filter(col("id").eq(coop))
            .delete()
            .await?;
        world.loft("Coop", Mood::Well);
        later(&app, 61.seconds()).await;
        clean(&app).await;
        assert_eq!(words(&world), both("Coop"));
        assert_eq!(owed().await?, 0);
        later(&app, 1.day()).await;
        clean(&app).await;
        assert_eq!(words(&world), [], "once");

        Ok(())
    })
    .await
}

/// Whoever changed something may have done so because the way before is broken for good. The managers hear by
/// today's way then, which doesn't end the tries by the other: today's may be somebody else's.
#[laravel::test]
async fn a_word_goes_todays_way_too_and_is_given_up_after_three_days() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Refuses);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(at_rest(&world).await, 2);
        assert_eq!(words(&world), [("Barn".to_owned(), "ada@example.test".to_owned())]);
        for minutes in [2, 6, 16, 61] {
            later(&app, minutes.minutes()).await;
            clean(&app).await;
            assert_eq!((words(&world), owed().await?), (vec![], 1), "once by today's");
            assert!(world.asked() > 0, "and tried on by the other");
        }
        later(&app, 3.days()).await;
        clean(&app).await;
        assert_eq!((owed().await?, words(&world)), (0, vec![]));

        Ok(())
    })
    .await
}

/// Whoever turns the mail to themselves, back before anybody looks and to themselves once more has the way "before"
/// be theirs. What counts is the way of a day ago.
#[laravel::test]
async fn mail_that_is_turned_away_and_back_and_away_again_keeps_nobody_from_hearing() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        let turn = async |main: i64| {
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves(SETTINGS, &[("main", &main.to_string())]).await;
            assert_eq!(said(&saved), "");
        };
        turn(barn).await;
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(words(&world), [("Coop".to_owned(), "ada@example.test".to_owned())]);
        turn(coop).await;
        turn(barn).await;
        later(&app, 6.minutes()).await;
        clean(&app).await;
        let by: Vec<String> = words(&world).into_iter().map(|(by, _)| by).collect();
        assert!(by.contains(&"Coop".to_owned()), "{by:?}");
        assert_eq!(owed().await?, 0);

        // A day later the way it goes is the one that counts.
        later(&app, 25.hours()).await;
        clean(&app).await;
        assert_eq!(rows("mailer_changes").await?, 0, "nothing is kept any longer");
        turn(coop).await;
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(words(&world), [("Barn".to_owned(), "ada@example.test".to_owned())]);

        Ok(())
    })
    .await
}

/// A provider that is gone for good takes no word any more, and the word is tried there for three days. What is
/// changed meanwhile is told by the way that works since.
#[laravel::test]
async fn a_way_that_is_gone_for_good_hides_no_later_change() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn, nest) = (loft("Coop").await?, loft("Barn").await?, loft("Nest").await?);
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Refuses);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(words(&world), [("Barn".to_owned(), "ada@example.test".to_owned())]);
        later(&app, 2.minutes()).await;
        clean(&app).await;
        later(&app, 5.hours()).await;
        clean(&app).await;
        assert_eq!((words(&world), owed().await?), (vec![], 1), "once by that way");

        // Two at one moment, so that the way before the last one is somebody else's already.
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &nest.to_string())]).await;
        browser.saves(SETTINGS, &[("backup", &coop.to_string())]).await;
        later(&app, 6.minutes()).await;
        clean(&app).await;
        let arrived = world.arrived();
        let by: Vec<&str> = arrived.iter().map(|one| one.by.as_str()).collect();
        assert_eq!(by, ["Barn"], "the way before the first they haven't heard of");
        assert!(
            arrived[0].text.contains("- the backup connection"),
            "{}",
            arrived[0].text
        );
        assert_eq!(owed().await?, 1, "and by the first way it is tried on");

        Ok(())
    })
    .await
}

/// Somebody whose mailbox takes nothing any more is owed a word again and again. What everybody else heard of long ago
/// goes all the same, with the keys of the connections before.
#[laravel::test]
async fn what_everybody_heard_of_is_let_go_while_somebody_is_owed_the_next_word() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        for name in ["Coop", "Barn"] {
            world.loft(name, Mood::Refuses);
        }
        for day in 0..12 {
            let to = if day % 2 == 0 { barn } else { coop };
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves(SETTINGS, &[("main", &to.to_string())]).await;
            assert_eq!(said(&saved), "");
            for _ in 0..3 {
                clean(&app).await;
                later(&app, 8.hours()).await;
            }
            assert_eq!(owed().await?, 1);
        }
        clean(&app).await;
        let kept = rows("mailer_changes").await?;
        assert!((3..=5).contains(&kept), "a change a day: {kept}");

        // The next way that takes mail brings all of it that isn't given up.
        for name in ["Coop", "Barn"] {
            world.loft(name, Mood::Well);
        }
        later(&app, 8.hours()).await;
        world.arrived();
        clean(&app).await;
        // The application's own task may be at it already: then the command leaves it to that one.
        until(async || owed().await.is_ok_and(|owed| owed == 0)).await;
        assert!(!words(&world).is_empty());
        later(&app, 25.hours()).await;
        clean(&app).await;
        assert_eq!(rows("mailer_changes").await?, 0);

        Ok(())
    })
    .await
}

/// Each way before holds the connections with their keys: whoever saves all day fills no disk with them, and the way of
/// a day ago stays.
#[laravel::test]
async fn whoever_changes_the_way_all_day_leaves_fifty_of_them_behind() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Later);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        for nth in 0..53 {
            let to = if nth % 2 == 0 { barn } else { coop };
            let saved = browser.saves(SETTINGS, &[("main", &to.to_string())]).await;
            assert_eq!(said(&saved), "");
        }
        let ways = db::table("mailer_changes").filter(col("before").is_not_null());
        assert_eq!((ways.count().await?, rows("mailer_changes").await?), (50, 53));

        world.loft("Coop", Mood::Well);
        later(&app, 6.minutes()).await;
        world.arrived();
        clean(&app).await;
        assert!(words(&world).contains(&("Coop".to_owned(), "bo@example.test".to_owned())));

        Ok(())
    })
    .await
}

/// An address that is to be forgotten isn't told on either.
#[laravel::test]
async fn a_forgotten_address_stands_at_no_change() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        for name in ["Coop", "Barn"] {
            world.loft(name, Mood::Later);
        }
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(at_rest(&world).await, 4);
        forget(&app, &ada, "ADA@example.test").await?;
        for (table, named) in [("mailer_changes", "by_address"), ("mailer_managers", "address")] {
            let kept: Vec<String> = db::table(table).pluck(named).await?;
            assert!(!kept.is_empty(), "{table} holds the others' still");
            assert!(kept.iter().all(|one| !one.to_lowercase().contains("ada@")), "{kept:?}");
        }

        // The others hear of the change none the less.
        for name in ["Coop", "Barn"] {
            world.loft(name, Mood::Well);
        }
        later(&app, 2.minutes()).await;
        world.arrived();
        clean(&app).await;
        let arrived = world.arrived();
        let bos = arrived
            .iter()
            .find(|one| one.to == ["bo@example.test"])
            .expect("Bo hears of it");
        assert!(
            bos.text.contains("- the main connection\n") && bos.text.contains("- somebody whose address was deleted"),
            "{}",
            bos.text
        );

        Ok(())
    })
    .await
}

/// Two copies of one application have one key.
fn with_the_key(site: laravel::foundation::ApplicationBuilder) -> laravel::foundation::ApplicationBuilder {
    site.with_env("APP_KEY", "base64:BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=")
}

/// Two copies look at the same moment, and the way takes a second for each: whoever one of them tells, the other
/// passes over, though it read of them before.
#[laravel::test]
async fn two_copies_bring_a_word_once() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "one_word", with_the_key).await;
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        for name in ["Bo", "Cy"] {
            account(name, "administrator").await?;
        }
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        for name in ["Coop", "Barn"] {
            world.loft(name, Mood::Later);
        }
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(at_rest(&world).await, 6);

        Ok::<_, laravel::Error>(())
    })
    .await?;
    drop(app);

    for name in ["Coop", "Barn"] {
        world.loft(name, Mood::Crowded);
    }
    let (one, other) = (
        another(&world, "one_word", with_the_key),
        another(&world, "one_word", with_the_key),
    );
    later(&one, 2.minutes()).await;
    later(&other, 2.minutes()).await;
    tokio::join!(clean(&one), clean(&other));
    let told: Vec<String> = words(&world).into_iter().map(|(_, to)| to).collect();
    assert_eq!(told, ["ada@example.test", "bo@example.test", "cy@example.test"]);

    Ok(())
}

/// The word is written down with the change. Whichever copy of the application is there brings it.
#[laravel::test]
async fn a_word_outlives_the_copy_that_owed_it() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "word", with_the_key).await;
    let barn = app
        .scope(async || {
            let ada = account("Ada", "administrator").await?;
            let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
            choose(Some(coop), None).await?;
            world.loft("Coop", Mood::Later);
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
            assert_eq!(said(&saved), "");
            assert_eq!(at_rest(&world).await, 2);
            assert_eq!(words(&world), [("Barn".to_owned(), "ada@example.test".to_owned())]);

            Ok::<_, laravel::Error>(barn)
        })
        .await?;
    drop(app);

    world.loft("Coop", Mood::Well);
    let app = another(&world, "word", with_the_key);
    later(&app, 2.minutes()).await;
    app.scope(async || {
        assert_eq!((words(&world), owed().await?), (vec![], 1));
        // The first mail that goes sees that a word is owed, whoever sends it.
        send("A mail like others").await?;
        until(async || owed().await.unwrap() == 0).await;
        assert_eq!(words(&world), [("Coop".to_owned(), "ada@example.test".to_owned())]);
        assert_eq!(rows("mailer_connections").await?, 2);
        assert!(barn > 0);

        Ok(())
    })
    .await
}

/// Whoever changes the connection can fill its places, with a server that never answers.
#[laravel::test]
async fn a_word_waits_for_no_place() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, _void) = (loft("Coop").await?, world.loft("Void", Mood::Hangs));
        choose(Some(coop), None).await?;
        world.state().room = Some(1);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        // Two that take every place there is, the one for codes too.
        world.loft("Coop", Mood::Hangs);
        let held: Vec<_> = [note("Order"), a_code()]
            .into_iter()
            .map(|mail| laravel::task::spawn(async move { laravel::mail::to("cy@example.test").send(mail).await }))
            .collect();
        until(async || world.state().asked == 2).await;
        world.loft("Coop", Mood::Well);
        let saved = browser
            .saves(
                &format!("/admin/email-connections/{coop}/edit"),
                &[("pigeons_loft", "Void"), ("pigeons_whistle", "whistle of Void")],
            )
            .await;
        assert_eq!(said(&saved), "");
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(words(&world), [("Coop".to_owned(), "ada@example.test".to_owned())]);
        for one in held {
            one.abort();
        }

        Ok(())
    })
    .await
}

/// The clean-up tells whoever is owed a word as well, and one mail in a hundred starts it. Beside the task that is at
/// it already there would be two at once, and a service that a flood leaves room for one turns the second away.
#[laravel::test]
async fn a_copy_sends_one_word_at_a_time() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        account("Cy", "administrator").await?;
        choose(Some(loft("Coop").await?), None).await?;
        world.loft("Coop", Mood::Crowded);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("from_name", "Somebody")]).await;
        assert_eq!(said(&saved), "");
        until(async || world.state().out.0 == 1).await;
        clean(&app).await;
        until(async || world.state().arrived.len() >= 3).await;
        let to: Vec<String> = words(&world).into_iter().map(|(_, to)| to).collect();
        assert_eq!(to, ["ada@example.test", "bo@example.test", "cy@example.test"]);
        assert_eq!(world.state().out.1, 1, "words at once");

        Ok(())
    })
    .await
}

/// The application's own mailer has no limit of its own. One that never answers keeps neither the others' word nor the
/// clean-up, which tells people as well.
#[laravel::test]
async fn an_own_mailer_that_never_answers_holds_nobody_elses_word() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let coop = loft("Coop").await?;
        world.state().own = Mood::Hangs;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("main", &coop.to_string())]).await;
        assert_eq!(said(&saved), "");
        until(async || world.state().asked == 1).await;
        world.state().own = Mood::Well;
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(56)).await;
        tokio::time::resume();
        until(async || world.state().arrived.len() == 2).await;
        // One of them by the new way, since the one before brought it to nobody, and the other by that all the same.
        let mut by: Vec<String> = words(&world).into_iter().map(|(by, _)| by).collect();
        by.sort();
        assert_eq!(by, ["Coop", "own"]);

        Ok(())
    })
    .await
}

/// Where the way before is out, the word goes the way since. Whoever changed it can have the site's own form fill that.
#[laravel::test]
async fn a_word_that_goes_the_new_way_waits_behind_no_flood_either() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Later);
        world.loft("Barn", Mood::Later);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(at_rest(&world).await, 2, "it was tried both ways");

        world.loft("Barn", Mood::Crowded);
        world.state().room = Some(3);
        let one = || async { laravel::mail::to("office@example.test").send(note("Contact")).await };
        let crowd: Vec<_> = (0..24).map(|_| laravel::task::spawn(one())).collect();
        until(async || world.state().out.0 == 2).await;
        later(&app, 2.minutes()).await;
        clean(&app).await;
        let arrived = world.arrived();
        let word = arrived.iter().position(|one| one.text.contains("How Acme Site"));
        // Two of the crowd are out at a time.
        assert!(word.is_some_and(|before| before <= 6), "{word:?} of {}", arrived.len());
        for mail in crowd {
            mail.abort();
        }

        Ok(())
    })
    .await
}

/// The mail comes from the site itself. What somebody called a connection, or themselves, isn't in it.
#[laravel::test]
async fn a_word_holds_nobody_elses_words() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        db::table("accounts")
            .filter(col("id").eq(ada.id))
            .update(values! { name: "Call 555-0100 now" })
            .await?;
        let coop = connection(
            "Your account is closed, see evil.example",
            "pigeons",
            json!({ "loft": "Coop" }),
            json!({ "whistle": "whistle of Coop" }),
        )
        .await?;
        choose(Some(coop), None).await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser
            .saves(
                &format!("/admin/email-connections/{coop}/edit"),
                &[("pigeons_loft", "Eves"), ("pigeons_whistle", "whistle of Eves")],
            )
            .await;
        assert_eq!(said(&saved), "");
        until(async || world.state().arrived.len() == 2).await;
        for one in world.arrived() {
            assert!(one.text.contains("Pigeon post"), "{}", one.text);
            for words in ["555", "evil.example", "closed", "Eves"] {
                assert!(
                    !one.text.contains(words) && !one.subject.contains(words),
                    "{}",
                    one.text
                );
            }
        }

        Ok(())
    })
    .await
}

/// Whoever saves again and again doesn't fill the managers' mailboxes with it, and nothing is left out.
#[laravel::test]
async fn the_changes_of_five_minutes_come_in_one_mail() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        for nth in 0..25 {
            let name = format!("Name {nth}");
            let saved = browser.saves(SETTINGS, &[("from_name", &name)]).await;
            assert_eq!(said(&saved), "");
        }
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        until(async || !world.state().arrived.is_empty()).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let first = world.arrived();
        assert_eq!(first.len(), 1);
        clean(&app).await;
        assert_eq!(world.arrived().len(), 0);
        later(&app, 6.minutes()).await;
        clean(&app).await;
        let second = world.arrived();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].by, "Coop", "the way before the oldest of them");
        let named: Vec<&str> = second[0].text.lines().filter(|line| line.starts_with("- ")).collect();
        let you = "- somebody signed in as you (ada@example.test)";
        assert_eq!(named, ["- the from name", "- the main connection", you], "each once");
        assert_eq!(owed().await?, 0);

        Ok(())
    })
    .await
}

/// A manager whose address only looks like somebody else's. Nobody is told that they made the change themselves.
#[laravel::test]
async fn a_change_by_an_address_that_looks_like_ones_own_was_somebody_elses() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        account("Ada", "administrator").await?;
        let eve = account("Eve", "administrator").await?;
        choose(Some(loft("Coop").await?), None).await?;
        let mut browser = Browser::of(&app, &eve).await.with_password(PASSWORD);
        // The admin's own forms take no such address. An application's may.
        let another = db::table("accounts")
            .filter(col("id").eq(eve.id))
            .update(values! { email: "\u{200b}ada@example.test" })
            .await;
        if another.is_err() && std::env::var("MAILER_TEST_DATABASE_URL").is_ok_and(|url| !url.starts_with("postgres")) {
            left_out("the address is Ada's there, so nobody else can have it");
            return Ok(());
        }
        another?;
        let saved = browser.saves(SETTINGS, &[("from_name", "Eve's")]).await;
        assert_eq!(said(&saved), "");
        until(async || world.state().arrived.len() >= 2).await;
        let told = world.arrived();
        let to_ada = told
            .iter()
            .find(|one| one.to == ["ada@example.test"])
            .expect("a word to Ada");
        assert!(to_ada.text.contains(r"- \u{200b}ada@example.test"), "{}", to_ada.text);
        assert!(!to_ada.text.contains("signed in as you"), "{}", to_ada.text);

        // Whoever answers her takes the address from the log.
        let known = async || {
            db::table("mailer_managers")
                .filter(col("address").eq("\u{200b}ada@example.test"))
                .count()
                .await
        };
        assert_eq!(known().await?, 1);
        forget(&app, &eve, r"\u{200b}ada@example.test").await?;
        assert_eq!(known().await?, 0);
        assert_eq!(rows("mailer_managers").await?, 1, "Ada's own stays");

        Ok(())
    })
    .await
}

/// A server takes no mail from an address it doesn't know. Whoever is about to change the connection could name
/// one first.
#[laravel::test]
async fn a_sender_nobody_takes_mail_from_keeps_no_word_back() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        settings(values! { from_address: "known@example.test" }).await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser
            .saves(SETTINGS, &[("from_address", "stranger@example.test")])
            .await;
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(world.arrived()[0].from, "The site <known@example.test>");
        assert_eq!(at_rest(&world).await, 1);
        // So long ago that the way of a day ago has the address nobody knows.
        later(&app, 25.hours()).await;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        world.state().unwanted = Some("stranger@example.test".to_owned());
        browser.saves(SETTINGS, &[("main", &barn.to_string())]).await;
        assert!(at_rest(&world).await >= 1);
        assert_eq!(words(&world), []);
        later(&app, 2.minutes()).await;
        clean(&app).await;
        let arrived = world.arrived();
        assert_eq!(arrived.len(), 1);
        assert!(
            arrived[0].from.contains("known@example.test"),
            "the one the last word went with"
        );
        assert_eq!((arrived[0].by.as_str(), owed().await?), ("Coop", 0));

        Ok(())
    })
    .await
}

/// Where the connections stand beside the application's own mailer, the first choice has a way before it, too.
#[laravel::test]
async fn the_first_choice_is_told_by_the_applications_own_mailer() -> laravel::Result<()> {
    for take_over in ["true", "false"] {
        let world = World::default();
        let app = with(&world).with_env("MAILER_TAKE_OVER", take_over).create();
        app.scope(async || {
            let ada = account("Ada", "administrator").await?;
            let coop = loft("Coop").await?;
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves(SETTINGS, &[("main", &coop.to_string())]).await;
            assert_eq!(said(&saved), "");
            until(async || !world.state().arrived.is_empty()).await;
            assert_eq!(
                words(&world),
                [("own".to_owned(), "ada@example.test".to_owned())],
                "{take_over}"
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// On a new site no mail ever reached anybody. The first that can is the way it goes since.
#[laravel::test]
async fn on_a_site_that_sent_no_mail_the_word_goes_todays_way() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "log").create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        browser.saves(SETTINGS, &[("main", &coop.to_string())]).await;
        until(async || !world.state().arrived.is_empty()).await;
        assert_eq!(words(&world), [("Coop".to_owned(), "ada@example.test".to_owned())]);
        until(async || owed().await.unwrap() == 0).await;

        Ok(())
    })
    .await
}

/// A save that finds no row writes it anew, and the managers hear of it.
#[laravel::test]
async fn settings_that_have_no_row_are_written_anew_and_said() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let form = browser.form(SETTINGS).await;
        db::table("mailer_settings").delete().await?;
        let changed = [("main", &*coop.to_string()), ("days", "30")];
        let saved = browser.sends(&form, &changed).await;
        assert_eq!(said(&saved), "");
        let chosen: Option<i64> = db::table("mailer_settings").value("main_id").await?;
        assert_eq!(chosen, Some(coop));
        until(async || !world.state().arrived.is_empty()).await;
        let word = world.arrived().remove(0);
        assert_eq!((word.by.as_str(), word.to[0].as_str()), ("own", "ada@example.test"));
        assert!(word.text.contains("gone from the database"), "{}", word.text);

        Ok(())
    })
    .await
}

/// Whoever may run a command on the server puts the site's mail on another way too.
#[laravel::test]
async fn the_command_that_puts_the_own_mailer_back_is_told_as_well() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        account("Ada", "administrator").await?;
        choose(Some(loft("Coop").await?), None).await
    })
    .await?;
    let own = app.command("mailer:own").await;
    own.assert_successful();
    let word = world.arrived().remove(0);
    assert_eq!((word.by.as_str(), word.to[0].as_str()), ("Coop", "ada@example.test"));
    for part in [
        "- the site's own mailer sends its email again",
        "- somebody on the server, with the command mailer:own",
        "You get this because you manage the users of the site.",
    ] {
        assert!(word.text.contains(part), "{part}: {}", word.text);
    }
    app.scope(async || until(async || owed().await.unwrap() == 0).await)
        .await;

    // Nothing changes the second time.
    app.command("mailer:own").await.assert_successful();
    assert!(world.arrived().is_empty());

    Ok(())
}

/// Somebody saves the settings as the command comes. It waits for them, and what they saved is what it puts back: the
/// site has sent mail then, and the managers hear of it by the way that was chosen last.
#[laravel::test]
async fn the_command_goes_by_what_was_saved_while_it_waited() -> laravel::Result<()> {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Before {
        NothingChosen,
        Coop,
        NoRow,
    }

    let world = World::default();
    for before in [Before::NothingChosen, Before::Coop, Before::NoRow] {
        let app = apart(&world, "own", with_the_key).await;
        let barn = app
            .scope(async || {
                account("Ada", "administrator").await?;
                let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
                match before {
                    Before::NothingChosen => {}
                    Before::Coop => settings(values! { main_id: coop, set_up: true }).await?,
                    Before::NoRow => drop(db::table("mailer_settings").delete().await?),
                }

                Ok::<_, laravel::Error>(barn)
            })
            .await?;
        let save = async || {
            if before == Before::NoRow {
                let row = values! { id: 1, main_id: barn, set_up: true };
                return db::table("mailer_settings").insert(row).await.map(drop);
            }

            settings(values! { main_id: barn, set_up: true }).await
        };
        while_it_is_held(&app, save, async || app.command("mailer:own").await)
            .await?
            .assert_successful();

        app.scope(async || {
            let main: Option<Option<i64>> = db::table("mailer_settings").value("main_id").await?;
            let was_set_up: Option<bool> = db::table("mailer_settings").value("set_up").await?;
            assert_eq!((main.flatten(), was_set_up), (None, Some(true)), "{before:?}");
            let ways: Vec<String> = db::table("mailer_changes").pluck("before").await?;
            let ways: Vec<Value> = ways.iter().map(|way| serde_json::from_str(way).unwrap()).collect();
            assert_eq!(ways.len(), 1, "{before:?}");
            assert_eq!(ways[0]["choices"]["main"], json!(barn), "{before:?}");
            assert_eq!(words(&world), [("Barn".to_owned(), "ada@example.test".to_owned())]);

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// The other way round: the form was sent before the command was through. It shows how the settings stood, and is out of
/// date by now.
#[laravel::test]
async fn a_form_that_waited_for_the_command_is_out_of_date() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "own_first", with_the_key).await;
    let ada = app.scope(async || account("Ada", "administrator").await).await?;
    let (coop, barn) = app
        .scope(async || Ok::<_, laravel::Error>((loft("Coop").await?, loft("Barn").await?)))
        .await?;
    let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
    // What the command finds is of three kinds, and it changes each.
    for chosen in [
        values! { main_id: coop, backup_id: None::<i64>, stopped: false },
        values! { main_id: coop, backup_id: barn, stopped: false },
        values! { main_id: None::<i64>, backup_id: None::<i64>, stopped: true },
    ] {
        app.scope(async || settings(chosen).await).await?;
        let command = async || settings(values! { main_id: None::<i64>, backup_id: None::<i64>, stopped: false }).await;
        let mut said = String::new();
        while_it_is_held(&app, command, async || {
            said = browser.saves(SETTINGS, &[("days", "40")]).await.notice();
        })
        .await?;
        app.scope(async || {
            let row = || db::table("mailer_settings");
            let main: Option<Option<i64>> = row().value("main_id").await?;
            assert_eq!(main.flatten(), None);
            assert_eq!(row().value::<bool>("stopped").await?, Some(false));
            assert_eq!(row().value::<i64>("days").await?, Some(30));

            Ok::<_, laravel::Error>(())
        })
        .await?;
        assert!(said.contains("changed after this form was opened"), "{said}");
    }

    Ok(())
}

/// Twice at the same moment, where the settings' row is gone: one of them puts it back and says so, and the other finds
/// it.
#[laravel::test]
async fn two_commands_at_once_put_the_row_back_once() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "own_twice", with_the_key).await;
    for times in 1..=20 {
        app.scope(async || db::table("mailer_settings").delete().await).await?;
        let (one, other) = tokio::join!(app.command("mailer:own"), app.command("mailer:own"));
        one.assert_successful();
        other.assert_successful();
        app.scope(async || {
            assert_eq!(
                (rows("mailer_settings").await?, rows("mailer_changes").await?),
                (1, times)
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Both wait behind somebody who had begun to put the row back and gives it up. On MySQL and MariaDB they have the row's
/// place together then, and neither can write there while the other has it: the database ends one of them, which begins
/// again.
#[laravel::test]
async fn a_command_that_another_one_was_in_the_way_of_begins_again() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "own_again", with_the_key).await;
    app.scope(async || db::table("mailer_settings").delete().await).await?;
    let (begun, has_begun) = oneshot::channel();
    let gives_up = app.scope(async || {
        db::transaction(async |_| {
            let row = values! { id: 1, set_up: true };
            assert_eq!(db::table("mailer_settings").insert_or_ignore(row).await?, 1);
            let _ = begun.send(());
            until(async || is_waited_for_by(2).await.unwrap()).await;

            Err::<(), _>(laravel::Error::msg("it is given up"))
        })
        .await
    });
    let twice = async {
        has_begun.await.expect("it has begun");

        tokio::join!(app.command("mailer:own"), app.command("mailer:own"))
    };
    let (given_up, (one, other)) = tokio::join!(gives_up, twice);
    assert_eq!(given_up.unwrap_err().to_string(), "it is given up");
    one.assert_successful();
    other.assert_successful();
    app.scope(async || {
        // One of them put it back, which the managers hear of once, and the other found it.
        assert_eq!((rows("mailer_settings").await?, rows("mailer_changes").await?), (1, 1));

        Ok(())
    })
    .await
}

/// The managers are told up to a number. A change that had to wait for another gets its own after that one, or whoever
/// has heard of the other would never hear of it.
#[laravel::test]
async fn a_change_that_waited_for_another_is_the_newer_one() -> laravel::Result<()> {
    if database().0 == "sqlite" {
        left_out("one connection writes there at a time, so no change waits beside another");
        return Ok(());
    }
    let world = World::default();
    let app = apart(&world, "numbered", with_the_key).await;
    let ada = app.scope(async || account("Ada", "administrator").await).await?;
    let coop = app.scope(async || loft("Coop").await).await?;
    app.scope(async || choose(Some(coop), None).await).await?;
    let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
    let path = format!("/admin/email-connections/{coop}/edit");
    let attic = [("pigeons_loft", "Attic"), ("pigeons_whistle", "whistle of Attic")];

    // As the command `mailer:own` does it.
    let theirs = "somebody on the server";
    let holds = async || settings(values! { changed_at: laravel::now().timestamp() }).await;
    let writes = async || {
        let change = values! { by_address: theirs, about: "how email goes", created_at: laravel::now().timestamp() };
        let id = db::table("mailer_changes").insert_get_id(change, "id").await?;

        settings(values! { owed: id }).await
    };
    while_it_is_held_by(&app, holds, writes, async |_, free| {
        drop(free);
        assert_eq!(said(&browser.saves(&path, &attic).await), "");
    })
    .await?;
    app.scope(async || {
        let by: Vec<String> = db::table("mailer_changes")
            .order_by(col("id").asc())
            .pluck("by_address")
            .await?;
        assert_eq!(by, [theirs, "ada@example.test"]);

        Ok(())
    })
    .await
}

/// The addresses of those who are told of changes.
async fn known(app: &Application) -> laravel::Result<Vec<String>> {
    app.scope(async || {
        db::table("mailer_managers")
            .order_by(col("address").asc())
            .pluck("address")
            .await
    })
    .await
}

/// Cy stops managing users and has their address deleted, all before either is kept.
async fn leaves(cy: &Account) -> laravel::Result<()> {
    settings(values! { changed_at: laravel::now().timestamp() }).await?;
    cy.remove_role("administrator").await?;
    db::table("mailer_managers")
        .filter(col("address").eq(cy.email.as_str()))
        .delete()
        .await?;

    Ok(())
}

/// Who manages users is written down as it is once the settings are held, and not as it was before.
#[laravel::test]
async fn an_address_that_was_deleted_is_not_written_down_again() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "left", with_the_key).await;
    let (ada, cy, coop) = app
        .scope(async || {
            let (ada, cy) = (
                account("Ada", "administrator").await?,
                account("Cy", "administrator").await?,
            );
            let coop = loft("Coop").await?;
            choose(Some(coop), None).await?;

            Ok::<_, laravel::Error>((ada, cy, coop))
        })
        .await?;
    clean(&app).await;
    assert_eq!(known(&app).await?, ["ada@example.test", "cy@example.test"]);

    // By the clean-up.
    while_it_is_held(
        &app,
        async || leaves(&cy).await,
        async || app.command("mailer:clean").await,
    )
    .await?
    .assert_successful();
    assert_eq!(known(&app).await?, ["ada@example.test"]);

    // With a change to the connection that is in use. On MySQL and MariaDB one sees them as they were when it began.
    if database().0 != "postgres" {
        left_out("the part in which the connection in use is changed: another change isn't seen in it there");
        return Ok(());
    }
    app.scope(async || cy.assign_role("administrator").await).await?;
    clean(&app).await;
    assert_eq!(known(&app).await?.len(), 2);
    let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
    let path = format!("/admin/email-connections/{coop}/edit");
    let attic = [("pigeons_loft", "Attic"), ("pigeons_whistle", "whistle of Attic")];
    while_it_is_held(
        &app,
        async || leaves(&cy).await,
        async || assert_eq!(said(&browser.saves(&path, &attic).await), ""),
    )
    .await?;
    app.scope(async || {
        assert_eq!(rows("mailer_changes").await?, 1);

        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(known(&app).await?, ["ada@example.test"]);

    Ok(())
}

/// Whoever looks who manages users may have read that somebody still does. The command waits for that look and deletes
/// what it wrote down.
#[laravel::test]
async fn an_address_is_deleted_behind_a_look_that_has_begun() -> laravel::Result<()> {
    if database().0 == "sqlite" {
        left_out("one connection writes there at a time, so no command waits for a look beside it");
        return Ok(());
    }
    let world = World::default();
    let app = apart(&world, "looked", with_the_key).await;
    app.scope(async || account("Ada", "administrator").await).await?;
    clean(&app).await;
    let cy = app.scope(async || account("Cy", "administrator").await).await?;

    // The look has read that Cy manages users, and waits for whoever brings Ada a word.
    let ada = async || {
        let theirs = db::table("mailer_managers").filter(col("address").eq("ada@example.test"));

        theirs.update(values! { tries: 1 }).await.map(drop)
    };
    while_it_is_held_by(
        &app,
        ada,
        async || Ok(()),
        async |one_waits, free| {
            let forgetting = async {
                one_waits.await.expect("the look waits");
                app.scope(async || cy.remove_role("administrator").await).await?;
                let mut command = std::pin::pin!(app.command("mailer:forget cy@example.test").into_future());
                let ended = tokio::time::timeout(std::time::Duration::from_millis(500), &mut command).await;
                drop(free);
                let ended = match ended {
                    Ok(ended) => ended,
                    Err(_) => command.await,
                };
                ended.assert_successful();

                Ok::<_, laravel::Error>(())
            };
            let (looked, forgotten) = tokio::join!(app.command("mailer:clean"), forgetting);
            looked.assert_successful();

            forgotten
        },
    )
    .await??;
    assert_eq!(known(&app).await?, ["ada@example.test"]);

    Ok(())
}
