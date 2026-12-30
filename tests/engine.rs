//! What happens to a mail the application sends: through the connection that is chosen, its
//! backup, or the application's own mailer while there is none.

mod common;

use std::time::{Duration, Instant};

use common::post_office::PostOffice;
use common::*;
use laravel::db::{self, col, values};
use laravel::mail::{self, Attachment, Message, SentMessage};
use laravel::testing::prelude::*;
use otwdesign_admin::mail::{Private, Reach, reaches_people};
use otwdesign_mailer::{Failure, Letter, Settings};
use serde_json::json;

const COOP: [(&str, &str); 5] = [
    ("name", "Coop"),
    ("service", "pigeons"),
    ("pigeons_loft", "Coop"),
    ("pigeons_note", "by the barn"),
    ("pigeons_whistle", "whistle of Coop"),
];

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

/// The migration makes the settings' one row, so a table without it is no new site: part of a backup was put
/// back, say. Where the own mailer is the log, "nothing was ever chosen" would let in whoever has a password.
#[laravel::test]
async fn settings_that_lost_their_row_are_not_those_of_a_new_site() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "log").create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let lose = async || db::table("mailer_settings").delete().await;
        lose().await?;
        assert_eq!(reaches_people().await, Reach::CantTell);
        let said = format!("{:#}", send("Code 123456").await.unwrap_err());
        assert!(said.contains("have no row in the database"), "{said}");
        let status = app.command("mailer:status").await;
        status.assert_failed();
        status.assert_error_output_contains("have no row in the database");

        // The screens open, say so, and write it anew.
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        for path in ["/admin/email-connections", "/admin/settings/email"] {
            let page = browser.page(path).await.to_string();
            assert!(
                page.contains("The email settings are gone from the database"),
                "{path}: {page}"
            );
        }
        let saved = browser.saves("/admin/settings/email", &[]).await;
        assert!(saved.problems().is_empty());
        assert_eq!(reaches_people().await, Reach::CantTell, "it is no new site either");
        browser
            .saves("/admin/settings/email", &[("main", &coop.to_string())])
            .await;
        assert_eq!(reaches_people().await, Reach::People);

        // So does the command.
        lose().await?;
        app.command("mailer:own").await.assert_successful();
        assert_eq!(rows("mailer_settings").await?, 1);
        assert_eq!(reaches_people().await, Reach::CantTell);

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
            left_out("the part without the settings: a table that goes ends the test's own transaction there");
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

/// The connections stand under the own mailer's name. A driver that goes by its mailer's name gets it when the
/// environment says so, and else the error says what to do.
#[laravel::test]
async fn a_driver_that_goes_by_its_mailers_name_can_keep_it() -> laravel::Result<()> {
    for keeps in [false, true] {
        let world = World::default();
        let own = world.clone();
        let app = with(&world)
            .with_env("MAIL_MAILER", "shop")
            .with_env("MAILER_KEEPS_NAME", if keeps { "true" } else { "false" })
            .with_config(|config, _| {
                config
                    .mail
                    .add_mailer("shop", laravel::config::mail::MailerConfig::custom("keyed"));
                otwdesign_mailer::take_over(config);
            })
            .with_services(move |app| {
                app.mail().extend("keyed", move |_, definition| {
                    let own = own.clone();
                    async move {
                        match definition.name() {
                            "shop" => Ok(common::Own(own)),
                            other => Err(laravel::Error::msg(format!("no key for the mailer `{other}`"))),
                        }
                    }
                });
            })
            .create();
        app.scope(async || {
            let sent = send("Before").await;
            if keeps {
                sent?;
                assert_eq!(world.brought_by(), ["own"]);
            } else {
                let why = format!("{:#}", sent.unwrap_err());
                assert!(
                    why.contains("MAILER_KEEPS_NAME=true") && why.contains("no key for"),
                    "{why}"
                );
            }
            choose(Some(loft("Coop").await?), None).await?;
            send("After").await?;
            assert_eq!(world.brought_by(), ["Coop"]);
            // Whoever names the own mailer means it, where it has its name.
            mail::mailer("shop")
                .to("ada@example.test")
                .send(note("By name"))
                .await?;
            assert_eq!(world.brought_by(), [if keeps { "own" } else { "Coop" }]);

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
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
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let settings = "/admin/settings/email";
        let saved = browser.saves(settings, &[("main", &coop.to_string())]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(reaches_people().await, Reach::People);
        let saved = browser.saves(settings, &[("main", "")]).await;
        assert_eq!(said(&saved), "");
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

/// A service may send with the application's mail, which is these connections.
#[laravel::test]
async fn a_service_that_sends_through_the_connections_itself_is_told_no() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), Some(loft("Barn").await?)).await?;
        world.loft("Coop", Mood::GoesRound);
        let began = Instant::now();
        send("Round").await?;
        assert_eq!((world.brought_by(), world.asked()), (vec!["Barn".to_owned()], 2));
        assert!(began.elapsed() < Duration::from_secs(1));

        Ok(())
    })
    .await
}

/// Some services count what they take in a second, and a flood takes all of it.
#[laravel::test]
async fn a_code_gets_through_a_flood_at_a_service_that_counts_by_the_second() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        world.state().in_a_second = Some(2);
        let flood = futures_util::future::join_all((0..200).map(|nth| async move {
            tokio::time::sleep(Duration::from_millis(50 * nth)).await;
            send("Contact").await.is_ok()
        }));
        let codes = futures_util::future::join_all((1..8).map(|nth| async move {
            tokio::time::sleep(Duration::from_millis(1_130 * nth)).await;
            let began = Instant::now();
            let sent = mail::to("ada@example.test").send(a_code()).await;

            (sent.is_ok(), began.elapsed())
        }));
        let (flood, codes) = tokio::join!(flood, codes);
        for (is_sent, after) in &codes {
            assert!(*is_sent && *after < Duration::from_secs(4), "{codes:?}");
        }
        assert!(flood.iter().filter(|is_sent| **is_sent).count() > 5, "the others go on");

        Ok(())
    })
    .await
}

/// A page that mails a private link to whoever is typed: a stranger sends it a thousand addresses. Neither the orders
/// nor the codes of those who gave their password may wait for that, not even a code to an address that is flooded.
///
/// At a service that counts by the second this goes for the codes alone. It takes five where ten ask at once, and an
/// ordinary mail is given up after five seconds: some of the orders are lost there, as the README says.
#[laravel::test]
async fn a_flood_of_private_links_holds_back_neither_an_order_nor_a_code() -> laravel::Result<()> {
    for (counts, to_ada) in [(false, false), (false, true), (true, false)] {
        let world = World::default();
        let app = with(&world).create();
        app.scope(async || {
            choose(Some(loft("Coop").await?), None).await?;
            if counts {
                world.state().in_a_second = Some(5);
            } else {
                // Three at once, a second for each.
                world.state().room = Some(3);
                world.loft("Coop", Mood::Crowded);
            }
            let flood = futures_util::future::join_all((0..600).map(|nth| async move {
                tokio::time::sleep(Duration::from_millis(17 * nth)).await;
                let to = if to_ada {
                    "ada@example.test".to_owned()
                } else {
                    format!("s{nth}@example.test")
                };
                mail::to(to).send(note("A link").with(Private)).await.is_ok()
            }));
            let honest = |is_code: bool| {
                futures_util::future::join_all((1..5).map(move |nth| async move {
                    tokio::time::sleep(Duration::from_millis(1_930 * nth)).await;
                    let began = Instant::now();
                    let message = if is_code { a_code() } else { note("Order") };

                    (
                        mail::to("ada@example.test").send(message).await.is_ok(),
                        began.elapsed(),
                    )
                }))
            };
            let (flood, orders, codes) = tokio::join!(flood, honest(false), honest(true));
            let slowest = |all: &[(bool, Duration)]| all.iter().map(|(_, after)| *after).max();
            assert!(codes.iter().all(|(is_sent, _)| *is_sent), "{counts} {to_ada} {codes:?}");
            assert!(slowest(&codes) < Some(Duration::from_secs(3)), "{codes:?}");
            if counts {
                let went = orders.iter().filter(|(is_sent, _)| *is_sent).count();
                says(&format!(
                    "Beside a flood, where five a second are taken, orders that went: {went} of {}",
                    orders.len()
                ));
            } else {
                assert!(
                    orders.iter().all(|(is_sent, _)| *is_sent),
                    "{counts} {to_ada} {orders:?}"
                );
                assert!(slowest(&orders) < Some(Duration::from_secs(7)), "{orders:?}");
            }
            assert!(flood.iter().filter(|is_sent| **is_sent).count() > 5, "the links go on");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Files are kept until their mail has gone, and a stranger may send many mails with large ones. There is room for a
/// hundred megabytes of them, and whoever finds none is told at once. A mail with a small file needs no room.
#[laravel::test]
async fn large_files_have_so_much_room_together_and_small_ones_need_none() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        // Long enough for all of them to have asked, however busy the machine is.
        world.loft("Coop", Mood::Dawdles);
        let of = |megabytes: usize| laravel::http::client::response().body(vec![b'x'; megabytes * 1024 * 1024]);
        let _http = laravel::http::client::fake()
            .with("https://files.example.com/large", of(12))
            .with(
                "https://files.example.com/small",
                laravel::http::client::response().body("small"),
            )
            .prevent_stray_requests();
        let with_a_file = |name: &str| {
            let file = Attachment::from_url(format!("https://files.example.com/{name}"));
            mail::to("ada@example.test").send(note(name).attach(file))
        };
        let large = futures_util::future::join_all((0..12).map(|_| async { with_a_file("large").await }));
        let small = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            with_a_file("small").await
        };
        let (large, small) = tokio::join!(large, small);
        small?;
        // Whoever waited for room would have had it from those that went.
        let refused: Vec<_> = large.iter().filter_map(|sent| sent.as_ref().err()).collect();
        assert_eq!(refused.len(), 9, "three of one page have room: {large:?}");
        for why in refused.iter().map(ToString::to_string) {
            assert!(
                why.contains("large files at once") && !why.contains("may have gone"),
                "{why}"
            );
        }
        with_a_file("large").await?;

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

/// Whom a service left out and the number it gave a mail stand in the log, which people read who are shown
/// neither the mail nor the connection's key.
#[laravel::test]
async fn what_a_service_says_of_a_mail_that_went_holds_no_key_and_nothing_of_the_mail() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        world.loft("Coop", Mood::LeavesOut);
        for is_private in [true, false] {
            let mut mail = note("Your code is 482913");
            if is_private {
                mail = mail.with(Private);
            }
            mail::to(["bo@example.test", "ada@example.test"]).send(mail).await?;
            let entry = entries().await?.pop().expect("an entry");
            assert_eq!(entry.status, "partly");
            assert_eq!(entry.service_id, None, "it held the key");
            assert_eq!(
                entry.problem.as_deref(),
                Some("Coop: Not to bo@example.test: no such loft")
            );
        }

        Ok(())
    })
    .await
}

/// What a mail says, in the writings a provider's answer may repeat it in.
fn repeated(settings: &Settings, letter: &Letter<'_>) -> String {
    let text = letter.text().unwrap_or_default();
    let percent: String = text.bytes().map(|byte| format!("%{byte:02X}")).collect();
    let digits: Vec<String> = text.chars().filter(char::is_ascii_digit).map(String::from).collect();
    let as_json = json!({ "text": format!("\n{text}") });
    let whistle = settings.get("whistle");

    format!(
        "{} {text} {as_json} {percent} {} {whistle}",
        letter.subject(),
        digits.join(",")
    )
}

/// What a service of another author was answered goes into no log, in whatever writing: it may hold a code or a link
/// that lets its reader in. A reason can't hold it, for it stands in the program, and the number the service gives a
/// private mail isn't kept.
#[laravel::test]
async fn a_service_that_passes_on_what_it_was_told_puts_none_of_it_into_the_log() -> laravel::Result<()> {
    keep_the_log();
    let answers: [(&str, Answer, &str); 5] = [
        (
            "the words of a no",
            |settings, letter| {
                let failure = Failure::refused("Not taken.").numbered("HTTP", 422);

                Err(failure.said(repeated(settings, letter)))
            },
            "Coop: Not taken (HTTP 422).",
        ),
        (
            "an answer as the address",
            |settings, letter| {
                let line = format!("bo@example.test: {}", repeated(settings, letter));
                letter.left_out(&line.as_str().into(), &Failure::not_now("no such loft").said(&line));
                Ok(SentMessage::new("1"))
            },
            "Coop: The service named somebody the mail isn't for, so nobody can tell who has it.",
        ),
        (
            "an answer as whom it hasn't brought it",
            |settings, letter| {
                letter.handing_over();
                letter.went_to_all_but([&repeated(settings, letter).as_str().into()]);
                Err(Failure::not_now("no wind"))
            },
            "Coop: The service named somebody the mail isn't for, so nobody can tell who has it.",
        ),
        (
            "an address in other letters",
            |_, letter| {
                letter.left_out(&" BO@Example.test".into(), &Failure::not_now("no such loft"));
                Ok(SentMessage::new("1"))
            },
            "An email of its own, with its own entry, waits in the queue `default` for those without it (1 of 1). Coop: Not to bo@example.test: no such loft",
        ),
        (
            "an answer as the mail's number",
            |_, letter| Ok(SentMessage::new(repeated(&Settings::default(), letter))),
            "",
        ),
    ];
    for code in ["KXWQ-PLRT", "482913", "https://site.test/new-password#1.17983.043accb6"] {
        for (how, answer, said) in answers {
            let world = World::default();
            world.state().answer = Some(answer);
            let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
            app.scope(async || {
                choose(Some(loft("Coop").await?), None).await?;
                let mail = Message::new()
                    .subject(format!("Your code is {code}"))
                    .text(format!("Hello, it is\n{code}\nfor ten minutes."))
                    .with(Private);
                let to = mail::to(["ada@example.test", "bo@example.test"]);
                to.queue(mail).await?;

                Ok::<_, laravel::Error>(())
            })
            .await?;
            app.command("queue:work --stop-when-empty").await;
            app.scope(async || {
                let entry = entries().await?.pop().expect("an entry");
                assert_eq!(entry.problem.unwrap_or_default(), said, "{how}, {code}");
                assert_eq!(entry.service_id, None, "{how}, {code}");
                let failed: Vec<String> = db::table("failed_jobs").pluck("error").await?;
                assert_eq!(failed.len(), usize::from(how == "the words of a no"), "{how}");
                for error in failed {
                    assert!(error.contains("Not taken (HTTP 422)."), "{error}");
                    assert!(!error.contains("whistle of") && !error.contains(code), "{error}");
                }

                Ok::<_, laravel::Error>(())
            })
            .await?;
        }
        let percent: String = code.bytes().map(|byte| format!("%{byte:02X}")).collect();
        for part in [code, percent.as_str(), "whistle of", "4,8,2,9,1,3"] {
            assert!(logged(part).is_empty(), "{part}: {:?}", logged(part));
        }
    }

    Ok(())
}

/// A service is another's code, also where it says how many mails it takes at once.
#[laravel::test]
async fn a_service_that_breaks_down_before_the_mail_leaves_it_to_the_backup() -> laravel::Result<()> {
    let world = World::default();
    let own = PostOffice::open().await;
    let app = with_office(&world, &own).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), Some(smtp(&own, json!({}), "").await?)).await?;
        world.state().cant_count = true;
        send("By the backup").await?;
        assert_eq!(own.taken().len(), 1);
        let entry = entries().await?.pop().expect("an entry");
        assert_eq!(entry.status, "sent");
        let problem = entry.problem.unwrap_or_default();
        assert!(problem.contains("Coop: Pigeon post broke down before"), "{problem}");

        choose(entry.connection_id.and(None).or(Some(1)), None).await?;
        assert!(send("By nobody").await.is_err());
        assert_eq!(entries().await?.len(), 2, "it is in the log");

        Ok(())
    })
    .await
}

/// A service's next version may say something else of its fields, or ask for another key.
#[laravel::test]
async fn a_connection_outlives_a_new_version_of_its_service() -> laravel::Result<()> {
    let world = World::default();
    let with_the_key = |site: laravel::foundation::ApplicationBuilder| {
        site.with_env("APP_KEY", "base64:BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=")
    };
    let app = apart(&world, "version", with_the_key).await;
    let edit = app
        .scope(async || {
            let ada = account("Ada", "administrator").await?;
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves("/admin/email-connections/new", &COOP).await;
            assert_eq!(said(&saved), "");
            choose(Some(1), None).await?;

            Ok::<_, laravel::Error>("/admin/email-connections/1/edit")
        })
        .await?;
    drop(app);

    let status = async |browser: &mut Browser<'_>| {
        browser.page("/admin/email-connections").await["props"]["rows"][0]["cells"]["status"].to_string()
    };
    for (version, note, says) in [
        (Version::TellingNote, None, "\"Ready\""),
        (Version::FreeLoft, None, "\"Ready\""),
        (Version::First, Some("by the pond"), "\"Ready\""),
        (Version::TellingNote, None, "typed for other settings"),
        (
            Version::WithABell,
            None,
            "asks for a password or a key that it doesn't have",
        ),
    ] {
        world.state().version = version;
        let app = another(&world, "version", with_the_key);
        app.scope(async || {
            let ada: Account = Account::query().first().await?.expect("Ada is there");
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            if let Some(note) = note {
                let saved = browser.saves(edit, &[("pigeons_note", note)]).await;
                assert_eq!(said(&saved), "", "a field that is free changes alone");
            }
            let is = status(&mut browser).await;
            assert!(is.contains(says), "{version:?}: {is}");
            let is_ready = says == "\"Ready\"";
            assert_eq!(send("A mail").await.is_ok(), is_ready, "{version:?}");
            let arrived = world.arrived().iter().filter(|one| one.subject == "A mail").count();
            assert_eq!(arrived, usize::from(is_ready));
            if !is_ready {
                assert_eq!(reaches_people().await, Reach::CantTell);
                let saved = browser.saves(edit, &[]).await;
                let why = said(&saved);
                let asks = if version == Version::WithABell {
                    "This is needed"
                } else {
                    "typed for other settings"
                };
                assert!(why.contains(asks), "{version:?}: {why}");
            }

            Ok::<_, laravel::Error>(())
        })
        .await?;
        drop(app);
    }

    Ok(())
}

/// A check that blocks its thread can't be ended, and a password is hashed on such a thread, too.
#[laravel::test]
async fn a_check_that_blocks_takes_four_threads_and_no_more() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        world.state().judging = Mood::Blocks;
        let mut browsers = Vec::new();
        for name in ["Ada", "Bo", "Cy", "Dee", "Eve", "Flo"] {
            browsers.push(
                Browser::of(&app, &account(name, "administrator").await?)
                    .await
                    .with_password(PASSWORD),
            );
        }
        let saves = browsers.iter_mut().map(|browser| async {
            let saved = browser.saves("/admin/email-connections/new", &COOP).await;
            said(&saved)
        });
        for why in futures_util::future::join_all(saves).await {
            assert!(why.contains("couldn't be checked now"), "{why}");
        }
        assert_eq!(world.state().judges.1, 4);
        assert_eq!(rows("mailer_connections").await?, 0);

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
    let good = std::fs::read_to_string(&PostOffice::open().await.authority).unwrap();
    let broken = std::env::temp_dir().join(format!("mailer-{}-broken.pem", std::process::id()));
    let written = format!("{good}\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n");
    std::fs::write(&broken, written).unwrap();
    let broken = broken.display().to_string();
    for (setting, value, told) in [
        ("MAILER_HOSTS_INSIDE", "mail.corp", "isn't a server and its port"),
        (
            "MAILER_HOSTS_INSIDE",
            "mail.corp:587,10.0.0.1:x",
            "isn't a server and its port",
        ),
        ("MAILER_TIMEZONE", "Rome", "is no time zone's name"),
        ("MAILER_CA_FILE", "/nowhere/authority.pem", "can't be read"),
        ("MAILER_CA_FILE", &folder, "can't be read"),
        ("MAILER_CA_FILE", &no_certificate, "holds no certificate"),
        ("MAILER_CA_FILE", &broken, "holds a certificate that can't be read"),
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

/// A service that takes a mail for a few at a time says who has it. Whatever ends it then, nobody gets it twice, and
/// the others get it from the backup.
#[laravel::test]
async fn who_has_a_mail_gets_it_no_more_and_the_others_get_it_from_the_backup() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    let four = ["a@example.test", "b@example.test", "c@example.test", "d@example.test"];
    let queued = async |marks: &[bool]| {
        for is_private in marks.iter().copied() {
            let mut message = note("To four");
            if is_private {
                message = message.with(Private);
            }
            mail::to(four.map(str::to_owned).to_vec()).queue(message).await?;
        }

        Ok::<_, laravel::Error>(())
    };
    let works = async || {
        for _ in 0..4 {
            app.command("queue:work --stop-when-empty").await;
            app.travel(2.minutes());
        }
    };
    app.scope(async || {
        world.loft("Coop", Mood::Tires);
        choose(Some(loft("Coop").await?), Some(loft("Barn").await?)).await?;
        queued(&[false, true]).await
    })
    .await?;
    works().await;
    app.scope(async || {
        let arrived: Vec<(String, Vec<String>)> = world.arrived().into_iter().map(|one| (one.by, one.to)).collect();
        let by = |name: &str, whom: &[&str]| (name.to_owned(), whom.iter().map(|one| (*one).to_owned()).collect());
        // For a private one the service itself is asked once more, and has room for two again.
        assert_eq!(
            arrived,
            [
                by("Coop", &four[..2]),
                by("Barn", &four[2..]),
                by("Coop", &four[..2]),
                by("Coop", &four[2..])
            ]
        );
        let all = entries().await?.into_iter().map(|entry| (entry.status, entry.problem));
        let first = "Coop, after 2 had it: The pigeons have too many letters.".to_owned();
        assert_eq!(
            all.collect::<Vec<_>>(),
            [("sent".to_owned(), Some(first)), ("sent".to_owned(), None)]
        );
        // Where it says that nobody has it, the backup brings it to everybody.
        world.state().room = Some(0);
        mail::to("a@example.test").send(note("To one")).await?;
        assert_eq!(world.brought_by(), ["Barn"]);

        // When nothing brings it to the others, the log says who they are, and it goes on to them as a mail of its own:
        // whoever has it isn't sent it again, whatever the queue does.
        world.state().room = None;
        world.loft("Barn", Mood::Later);
        db::table("mailer_log").delete().await?;
        queued(&[false]).await
    })
    .await?;
    works().await;
    app.scope(async || {
        let arrived: Vec<Vec<String>> = world.arrived().into_iter().map(|one| one.to).collect();
        assert_eq!(arrived, [&four[..2], &four[2..]]);
        let mut all = entries().await?;
        let (last, entry) = (all.pop().expect("its own entry"), all.pop().expect("an entry"));
        assert_eq!((entry.status.as_str(), entry.tries), ("partly", 1));
        assert_eq!(
            entry.problem.as_deref(),
            Some(
                "Coop, after 2 had it: The pigeons have too many letters. An email of its own, with its own \
                 entry, waits in the queue `default` for those without it (2 of 2). Barn: Not to c@example.test, \
                 d@example.test: The pigeons are asleep."
            )
        );
        assert_eq!((last.status.as_str(), last.tries, last.problem), ("sent", 1, None));
        assert!(all.is_empty(), "{all:?}");
        assert_eq!(rows("failed_jobs").await?, 0);

        Ok(())
    })
    .await
}

/// How many are asked for at once in the next test, and since when the service had enough.
static CARRIED: std::sync::Mutex<(usize, Vec<Vec<String>>)> = std::sync::Mutex::new((0, Vec::new()));

/// Ten at a time, and too many letters at each second call.
fn ten_at_a_time(settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<_> = letter.recipients().cloned().collect();
    let mut carried = CARRIED.lock().unwrap();
    if settings.get("loft") == "Coop" {
        for (nth, ten) in all.chunks(10).enumerate() {
            carried.0 += 1;
            if nth == 1 {
                return Err(Failure::busy("The pigeons have too many letters."));
            }
            carried.1.push(ten.iter().map(|one| one.email().to_owned()).collect());
            letter.went_to_all_but(&all[(nth + 1) * 10.min(all.len())..]);
        }
    }

    Ok(SentMessage::default())
}

/// A service that has too much to do in the middle of a mail is asked again for those who don't have it yet.
#[laravel::test]
async fn a_service_that_tires_is_asked_again_for_the_others() -> laravel::Result<()> {
    let world = World::default();
    world.state().answer = Some(ten_at_a_time);
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let all: Vec<String> = (0..60).map(|nth| format!("{nth:02}@example.test")).collect();
        for is_private in [false, true] {
            CARRIED.lock().unwrap().1.clear();
            let mut message = note("To sixty");
            if is_private {
                message = message.with(Private);
            }
            mail::to(all.clone()).send(message).await?;
            assert_eq!(CARRIED.lock().unwrap().1.concat(), all, "private: {is_private}");
            let entry = entries().await?.pop().expect("an entry");
            assert_eq!((entry.status.as_str(), entry.problem), ("sent", None));
        }

        Ok(())
    })
    .await
}

/// Hidden recipients never see one another, also when a mail goes on for them alone.
#[laravel::test]
async fn hidden_recipients_who_are_left_get_a_mail_of_their_own() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        world.loft("Coop", Mood::Tires);
        choose(Some(loft("Coop").await?), Some(loft("Barn").await?)).await?;
        let list = || {
            mail::to("list@example.test")
                .cc(["see1@example.test", "see2@example.test"])
                .bcc(["hid1@example.test", "hid2@example.test", "hid3@example.test"])
                .send(note("News"))
        };
        let heads = |arrived: Vec<common::Arrived>| -> Vec<String> {
            let arrived = arrived.into_iter().filter(|one| one.by == "Barn");

            arrived
                .map(|one| format!("{} / {} / {}", one.to.join(" "), one.cc.join(" "), one.bcc.join(" ")))
                .collect()
        };
        for (room, expected) in [
            (
                1,
                vec!["see1@example.test see2@example.test /  / hid1@example.test hid2@example.test hid3@example.test"],
            ),
            (
                3,
                vec![
                    "hid1@example.test /  / ",
                    "hid2@example.test /  / ",
                    "hid3@example.test /  / ",
                ],
            ),
            (5, vec!["hid3@example.test /  / "]),
        ] {
            world.state().room = Some(room);
            list().await?;
            assert_eq!(heads(world.arrived()), expected, "after {room}");
            let entry = entries().await?.pop().expect("an entry");
            assert_eq!(entry.status, "sent", "after {room}");
        }

        // One of them nobody takes. The others get theirs.
        world.state().room = Some(3);
        world.loft("Barn", Mood::LeavesOut);
        list().await?;
        let entry = entries().await?.pop().expect("an entry");
        assert_eq!(entry.status, "partly");
        let problem = entry.problem.unwrap_or_default();
        for nth in 1..=3 {
            assert!(problem.contains(&format!("hid{nth}@example.test")), "{problem}");
        }

        Ok(())
    })
    .await
}

/// An address that a service has nothing for today gets the mail from the backup. One that it refuses gets it from
/// nobody.
#[laravel::test]
async fn whom_a_service_leaves_out_for_now_gets_the_mail_from_the_backup() -> laravel::Result<()> {
    let world = World::default();
    world.state().answer = Some(|settings, letter| {
        let whom = letter.recipients().map(|one| one.email()).collect::<Vec<_>>().join(" ");
        if settings.get("loft") == "Coop" {
            letter.left_out(&"ada@example.test".into(), &Failure::not_now("The mailbox is full."));
            letter.left_out(&"bo@example.test".into(), &Failure::refused("No such person."));
        } else {
            assert_eq!(whom, "ada@example.test", "the backup is asked for her alone");
        }

        Ok(SentMessage::new("1"))
    });
    let app = with(&world).create();
    app.scope(async || {
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        let to = ["ada@example.test", "bo@example.test", "cy@example.test"];
        choose(Some(coop), Some(barn)).await?;
        mail::to(to).send(note("News")).await?;
        choose(Some(coop), None).await?;
        mail::to(to).send(note("News")).await?;
        let problems: Vec<String> = entries().await?.into_iter().filter_map(|entry| entry.problem).collect();
        assert_eq!(
            problems,
            [
                "Coop, after 1 had it: The mailbox is full. Coop: Not to bo@example.test: No such person.",
                "Coop: Not to bo@example.test: No such person. Coop: Not to ada@example.test: The mailbox is full.",
            ]
        );

        Ok(())
    })
    .await
}

/// A service that takes a mail and leaves everybody out has sent it to nobody.
#[laravel::test]
async fn a_mail_that_nobody_gets_is_not_sent() -> laravel::Result<()> {
    let world = World::default();
    world.state().answer = Some(|settings, letter| {
        if settings.get("loft") == "Coop" {
            let left_out = |who: &str, why: &'static str| letter.left_out(&who.into(), &Failure::not_now(why));
            left_out("Ada@example.test", "The mailbox is full.");
            left_out("bo@example.test", "No such person.");
        }

        Ok(SentMessage::new("1"))
    });
    let app = with(&world).create();
    app.scope(async || {
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        let to = ["ada@example.test", "bo@example.test"];
        choose(Some(coop), None).await?;
        let said = mail::to(to).send(note("News")).await.map(drop).unwrap_err();
        assert!(said.to_string().contains("The mailbox is full"), "{said}");
        // One of three has it.
        mail::to([to[0], to[1], "cy@example.test"]).send(note("News")).await?;
        // And the backup gets it to both.
        choose(Some(coop), Some(barn)).await?;
        mail::to(to).send(note("News")).await?;

        let all = entries().await?;
        let status: Vec<&str> = all.iter().map(|entry| entry.status.as_str()).collect();
        assert_eq!(status, ["failed", "partly", "sent"]);
        let problems: Vec<&str> = all.iter().filter_map(|entry| entry.problem.as_deref()).collect();
        assert!(problems[0].contains("The mailbox is full"), "{problems:?}");
        assert!(problems[1].contains("Not to ada@example.test"), "{problems:?}");
        assert!(problems[2].contains("Coop: Nobody got it"), "{problems:?}");

        Ok(())
    })
    .await
}
