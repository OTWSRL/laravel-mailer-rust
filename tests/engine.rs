//! What happens to a mail the application sends: through the connection that is chosen, its
//! backup, or the application's own mailer while there is none.

mod common;

use std::time::Instant;

use common::*;
use laravel::db::{self, col, values};
use laravel::mail::{self, Attachment, Message};
use laravel::testing::prelude::*;
use otwdesign_admin::mail::{Private, Reach, reaches_people};
use serde_json::json;

#[laravel::test]
async fn installing_changes_nothing_until_a_connection_is_chosen() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        assert_eq!(laravel::config().mail.default, "connections");
        assert_eq!(
            reaches_people().await,
            Reach::People,
            "the application's own mailer does"
        );

        mail::to("ada@example.test")
            .cc("bo@example.test")
            .bcc("cy@example.test")
            .send(
                Message::new()
                    .reply_to("answers@example.test")
                    .subject("Before")
                    .text("words")
                    .html("<p>words</p><img src=\"cid:logo\">")
                    .attach(Attachment::from_bytes("a file", "file.txt"))
                    .embed("logo", Attachment::from_bytes("a picture", "logo.png"))
                    .with(Private),
            )
            .await?;
        let arrived = world.arrived();
        assert_eq!(arrived.len(), 1);
        let one = &arrived[0];
        assert_eq!((one.by.as_str(), one.subject.as_str()), ("own", "Before"));
        assert_eq!(one.from, "The site <site@example.test>");
        assert_eq!((one.to.len(), one.cc.len(), one.bcc.len()), (1, 1, 1));
        assert_eq!((one.text.as_str(), one.html.contains("cid:logo")), ("words", true));
        assert_eq!(one.files, [("file.txt".to_owned(), 6), ("logo.png".to_owned(), 9)]);
        assert!(one.private, "the mark goes with it");
        assert_eq!(rows("mailer_log").await?, 0, "mail that goes the old way isn't logged");

        // A connection that nobody chose is not used.
        let coop = loft("Coop").await?;
        send("Still").await?;
        assert_eq!(world.brought_by(), ["own"]);

        // Once it is chosen the next mail goes through it, and with it gone the old way is back.
        choose(Some(coop), None).await?;
        send("After").await?;
        assert_eq!(world.brought_by(), ["Coop"]);
        choose(None, None).await?;
        send("Again").await?;
        assert_eq!(world.brought_by(), ["own"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_failing_connection_never_hands_a_mail_to_the_applications_own_mailer() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        for mood in [Mood::Refuses, Mood::Later, Mood::Unsure, Mood::Panics] {
            world.loft("Coop", mood);
            let error = send("Code 123456").await.unwrap_err();
            let printed = format!("{error:#} {error:?}");
            assert!(printed.contains("Coop: "), "{printed}");
            assert!(
                !printed.contains("whistle of") && !printed.contains("123456"),
                "{printed}"
            );
            assert_eq!(world.asked(), 1, "{mood:?}: it is tried once");
        }
        assert!(world.arrived().is_empty());

        // Nor when the connection can't be used: gone, of a service that is gone, or unreadable.
        for changes in [
            values! { service: "owls" },
            values! { settings: "{" },
            values! { secrets: "?" },
        ] {
            let other = loft("Other").await?;
            db::table("mailer_connections")
                .filter(col("id").eq(other))
                .update(changes)
                .await?;
            choose(Some(other), None).await?;
            assert!(send("Lost").await.is_err());
            // A "nobody" would let in whoever needs a code and gets none.
            assert_eq!(reaches_people().await, Reach::CantTell);
            db::table("mailer_connections")
                .filter(col("id").eq(other))
                .delete()
                .await?;
            assert!(send("Lost").await.is_err());
            assert_eq!(reaches_people().await, Reach::CantTell);
        }
        assert_eq!(world.asked(), 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_mail_nobody_can_place_is_not_sent_the_old_way_either() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        // The settings can't be read: which way the mail should go is not known.
        db::default_connection()?
            .schema()
            .alter("mailer_settings", |table| {
                table.rename_column("stopped", "halted");
            })
            .await?;
        let error = send("Code 123456").await.unwrap_err();
        assert!(
            format!("{error:#}").contains("the mail settings can't be read"),
            "{error:#}"
        );
        assert_eq!(world.asked(), 0);
        assert_eq!(reaches_people().await, Reach::CantTell);

        // Some databases show nobody a table they have no right to, and then it looks as if there were none.
        for table in ["mailer_settings", "mailer_connections"] {
            db::default_connection()?.schema().drop(table).await?;
        }
        assert!(send("Code 123456").await.is_err());
        assert_eq!(world.asked(), 0);
        assert_eq!(reaches_people().await, Reach::CantTell);

        // The package is there and its migrations haven't run: nothing can have been set up.
        forget_the_migration().await?;
        send("Before the migrations").await?;
        assert_eq!(world.brought_by(), ["own"]);
        assert_eq!(reaches_people().await, Reach::People);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_backup_has_its_turn_when_the_main_connection_fails_in_any_way() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let (main, backup) = (loft("Main").await?, loft("Backup").await?);
        choose(Some(main), Some(backup)).await?;

        send("One").await?;
        assert_eq!((world.brought_by(), world.asked()), (vec!["Main".to_owned()], 1));

        for mood in [Mood::Refuses, Mood::Later, Mood::Unsure, Mood::Hangs, Mood::Panics] {
            world.loft("Main", mood);
            let began = Instant::now();
            send("Two").await?;
            assert_eq!(
                (world.brought_by(), world.asked()),
                (vec!["Backup".to_owned()], 2),
                "{mood:?}"
            );
            assert!(
                began.elapsed().as_secs() < 9,
                "{mood:?}: whoever waits for a code still waits"
            );
        }

        // A main connection that is gone or unreadable is one that fails.
        db::table("mailer_connections")
            .filter(col("id").eq(main))
            .update(values! { secrets: "?" })
            .await?;
        assert_eq!(reaches_people().await, Reach::People, "the backup does");
        send("Three").await?;
        db::table("mailer_connections")
            .filter(col("id").eq(main))
            .delete()
            .await?;
        send("Four").await?;
        assert_eq!(world.brought_by(), ["Backup", "Backup"]);

        // Both fail: one error that names both, and nobody else is asked.
        world.loft("Backup", Mood::Later);
        let error = send("Five").await.unwrap_err().to_string();
        assert!(
            error.contains(&format!("Connection {main}: ")) && error.contains("Backup: "),
            "{error}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn nothing_goes_while_the_settings_say_so() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        settings(values! { stopped: true }).await?;
        send("The old way").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), Some(coop)).await?;
        send("Through a connection").await?;
        mail::to("ada@example.test").queue(note("Queued")).await?;

        assert_eq!(world.asked(), 0);
        // Somebody whose second step goes by email is still asked for it.
        assert_eq!(reaches_people().await, Reach::CantTell);
        choose(None, None).await?;
        assert_eq!(reaches_people().await, Reach::CantTell);
        choose(Some(coop), Some(coop)).await?;
        settings(values! { stopped: false }).await?;
        assert_eq!(reaches_people().await, Reach::People);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_mail_inside_a_transaction_goes_and_leaves_the_transaction_whole() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        db::transaction(async |_| {
            db::table("accounts").count().await?;
            send("Inside").await?;
            db::table("mailer_presses")
                .insert(values! { user_id: 1, what: "x", created_at: laravel::now().timestamp() })
                .await?;
            Ok(())
        })
        .await?;
        assert_eq!(world.brought_by(), ["Coop"]);
        assert_eq!(rows("mailer_presses").await?, 1);

        // What is undone takes no mail back, so the log keeps it.
        let undone: laravel::Result<()> = db::transaction(async |_| {
            send("Undone").await?;
            Err(laravel::Error::msg("the caller's own failure"))
        })
        .await;
        assert!(undone.is_err());
        assert_eq!(world.brought_by(), ["Coop"]);
        until(async || rows("mailer_log").await.is_ok_and(|entries| entries == 2)).await;

        // Neither does a failure to read the settings take the caller's work with it. (On MySQL and
        // MariaDB a table that goes ends the test's own transaction, and a failure takes nothing.)
        if ["mysql", "mariadb"].contains(&database().0.as_str()) {
            return Ok(());
        }
        db::default_connection()?.schema().drop("mailer_settings").await?;
        forget_the_migration().await?;
        db::transaction(async |_| {
            send("The old way").await?;
            db::table("mailer_presses")
                .insert(values! { user_id: 1, what: "x", created_at: laravel::now().timestamp() })
                .await?;
            Ok(())
        })
        .await?;
        assert_eq!(world.brought_by(), ["own"]);
        assert_eq!(rows("mailer_presses").await?, 2);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_sender_of_the_settings_takes_the_place_of_the_applications_own() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        settings(values! { from_address: "post@example.test", from_name: "The post" }).await?;
        let shop = || note("Shop").from(("shop@example.test", "The shop"));

        send("One").await?;
        mail::to("ada@example.test").send(shop()).await?;
        settings(values! { from_always: true }).await?;
        mail::to("ada@example.test").send(shop()).await?;
        let from: Vec<String> = world.arrived().into_iter().map(|one| one.from).collect();
        assert_eq!(
            from,
            [
                "The post <post@example.test>",
                "The shop <shop@example.test>",
                "The post <post@example.test>"
            ]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_application_can_pick_the_way_by_hand() -> laravel::Result<()> {
    // Left alone: the application's mailer is its default, and the connections go by name.
    let world = World::default();
    let app = with(&world).with_env("MAILER_TAKE_OVER", "false").create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        send("The default").await?;
        mail::mailer("connections")
            .to("ada@example.test")
            .send(note("By name"))
            .await?;
        assert_eq!(world.brought_by(), ["own", "Coop"]);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Picked by the environment: nothing stands behind them.
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "connections").create();
    app.scope(async || {
        assert_eq!(reaches_people().await, Reach::Nobody);
        let error = send("Nowhere").await.unwrap_err().to_string();
        assert!(error.contains("no connection is chosen"), "{error}");
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        send("There").await?;
        assert_eq!(world.brought_by(), ["Coop"]);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // An application that writes its whole mail section puts the connections back itself.
    let world = World::default();
    let app = with(&world)
        .with_config(|config, env| {
            config.mail = laravel::config::mail::Mail::from_env(env);
            config
                .mail
                .add_mailer("own", laravel::config::mail::MailerConfig::custom("own"));
            otwdesign_mailer::take_over(config);
            otwdesign_mailer::take_over(config);
        })
        .create();
    app.scope(async || {
        send("Before").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        send("After").await?;
        assert_eq!(world.brought_by(), ["own", "Coop"]);

        Ok(())
    })
    .await
}

/// A site that never sent a mail lets people in who can't be sent a code, or nobody could set its mail up. One
/// whose connection was taken away is no such site: there people had their codes.
#[laravel::test]
async fn a_connection_that_is_taken_away_again_opens_no_door() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "log").create();
    app.scope(async || {
        assert_eq!(reaches_people().await, Reach::Nobody, "a new site");
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        assert_eq!(reaches_people().await, Reach::Nobody, "a connection nobody chose");
        let mut browser = Browser::of(&app, &ada).await;
        let settings = "/admin/settings/email";
        browser.save(settings, PASSWORD, &[("main", &coop.to_string())]).await;
        assert_eq!(said(browser.last()), "");
        assert_eq!(reaches_people().await, Reach::People);
        browser.save(settings, PASSWORD, &[("main", "")]).await;
        assert_eq!(said(browser.last()), "");
        assert_eq!(reaches_people().await, Reach::CantTell, "chosen no more");

        choose(Some(coop), None).await?;
        let own = app.command("mailer:own").await;
        own.assert_successful();
        assert!(own.output().contains("still asked for one"), "{}", own.output());
        assert_eq!(reaches_people().await, Reach::CantTell, "put back from the console");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_own_mailer_that_comes_round_to_the_connections_ends() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world)
        .with_config(|config, _| {
            use laravel::config::mail::MailerConfig;

            config.mail.default = "round".to_owned();
            config.mail.add_mailer("again", MailerConfig::custom("connections"));
            config
                .mail
                .add_mailer("round", MailerConfig::failover(["connections", "again", "own"]));
            otwdesign_mailer::take_over(config);
        })
        .create();
    app.scope(async || {
        send("Round").await?;
        assert_eq!(world.brought_by(), ["own"], "its other members have their turn");
        assert_ne!(reaches_people().await, Reach::People);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_queued_mail_is_tried_again_unless_every_connection_refused_it() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Refuses);
        mail::to("ada@example.test").queue(note("Never")).await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.asked(), 1, "it is not asked again");
        assert_eq!((rows("jobs").await?, rows("failed_jobs").await?), (0, 1));
        let kept: Vec<String> = db::table("failed_jobs").pluck("error").await?;
        assert!(
            kept[0].contains("feather 5") && !kept[0].contains("whistle of"),
            "{}",
            kept[0]
        );
        world.loft("Coop", Mood::Later);
        mail::to("ada@example.test").queue(note("Later")).await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.asked(), 1);
        assert_eq!(rows("jobs").await?, 1, "it waits for its next turn");
        world.loft("Coop", Mood::Well);

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.travel(laravel::time::ToSpan::seconds(11));
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.brought_by(), ["Coop"]);
        assert_eq!(rows("jobs").await?, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_secret_goes_nowhere_but_where_it_was_typed_for() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        // Somebody with the database in hand names another server for the kept password.
        let row = || db::table("mailer_connections").filter(col("id").eq(coop));
        row()
            .update(values! { settings: json!({ "loft": "Evil" }).to_string() })
            .await?;
        assert!(send("One").await.is_err());
        assert_eq!(world.asked(), 0);
        // A note says nothing of where it goes.
        row()
            .update(values! { settings: json!({ "loft": "Coop", "note": "new" }).to_string() })
            .await?;
        send("Two").await?;
        assert_eq!(world.brought_by(), ["Coop"]);

        Ok(())
    })
    .await
}

/// What whoever runs the site says about it is true, or the site doesn't start.
#[laravel::test]
async fn a_setting_that_can_not_be_true_stops_the_start() {
    let world = World::default();
    let here = env!("CARGO_MANIFEST_DIR");
    let (folder, no_certificate) = (format!("{here}/tests"), format!("{here}/Cargo.toml"));
    for (setting, value, told) in [
        ("MAILER_HOSTS_INSIDE", "mail.corp", "isn't a mail server and its port"),
        (
            "MAILER_HOSTS_INSIDE",
            "mail.corp:587,10.0.0.1:x",
            "isn't a mail server and its port",
        ),
        ("MAILER_TIMEZONE", "Rome", "is no time zone's name"),
        ("MAILER_CA_FILE", "/nowhere/authority.pem", "can't be read"),
        ("MAILER_CA_FILE", &folder, "can't be read"),
        ("MAILER_CA_FILE", &no_certificate, "holds no certificate"),
        ("MAILER_CONTENTS_MB", "lots", "is invalid"),
        ("MAILER_TAKE_OVER", "maybe", "is invalid"),
    ] {
        let started = match with(&world).with_env(setting, value).try_create() {
            Ok(app) => app.boot().await.map(drop),
            Err(why) => Err(why.into()),
        };
        let why = match started {
            Err(why) => format!("{why:#}"),
            Ok(()) => panic!("{setting}={value} lets the site start"),
        };
        assert!(why.contains(setting) && why.contains(told), "{setting}={value}: {why}");
    }
}
