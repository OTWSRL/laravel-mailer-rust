//! The screens under Email: who gets in, what they take, and what they leave.

mod common;

use common::*;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use otwdesign_mailer::{MANAGE_MAIL, READ_MAIL_LOG, RegistersMailer};
use serde_json::{Value, json};
use spatie_permission::HasRoles;

const CONNECTIONS: &str = "/admin/email-connections";
const NEW: &str = "/admin/email-connections/new";
const SETTINGS: &str = "/admin/settings/email";
const LOG: &str = "/admin/email-log";

fn edit(id: i64) -> String {
    format!("{CONNECTIONS}/{id}/edit")
}

/// The cells of the list at `path`, a row each.
async fn list(browser: &mut Browser<'_>, path: &str) -> Vec<Vec<String>> {
    let page = browser.page(path).await;
    let columns: Vec<String> = page["props"]["resource"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["key"].as_str().unwrap().to_owned())
        .collect();

    page["props"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            columns
                .iter()
                .map(|key| row["cells"][key].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .collect()
}

/// A connection as its row holds it: its name, its settings and whether it has secrets.
#[derive(Debug, Clone, PartialEq, Eq, laravel::db::FromRow)]
struct Held {
    name: String,
    settings: String,
    secrets: Option<String>,
}

async fn held(id: i64) -> laravel::Result<Held> {
    Ok(db::table("mailer_connections")
        .filter(col("id").eq(id))
        .select(["name", "settings", "secrets"])
        .first()
        .await?
        .expect("the connection is there"))
}

const COOP: [(&str, &str); 5] = [
    ("name", "Coop"),
    ("service", "pigeons"),
    ("pigeons_loft", "Coop"),
    ("pigeons_note", "by the barn"),
    ("pigeons_whistle", "whistle of Coop"),
];

// ── Connections ─────────────────────────────────────────────────────────────────────────────────

#[laravel::test]
async fn a_connection_is_added_with_its_secret_encrypted_and_tried_and_chosen() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(NEW, &COOP).await;
        saved.assert_redirect();
        assert_eq!(said(&saved), "");
        let id: i64 = db::table("mailer_connections").value("id").await?.unwrap();
        let row = held(id).await?;
        assert_eq!(row.name, "Coop");
        assert_eq!(row.settings, r#"{"loft":"Coop","note":"by the barn"}"#);
        assert!(!row.secrets.unwrap().contains("whistle of Coop"));
        assert_eq!(
            list(&mut browser, CONNECTIONS).await,
            [["Coop", "Pigeon post", "", "Ready"]]
        );
        send("Before").await?;
        assert_eq!(world.brought_by(), ["own"], "adding one changes nothing");

        // The page has the settings and not the secret.
        let page = browser.page(&edit(id)).await;
        assert_eq!(page["props"]["values"]["pigeons_note"], "by the barn");
        assert!(!page.to_string().contains("whistle of"), "{page}");

        // A test email goes through it, though nobody chose it.
        let shown = browser.card(&edit(id)).await;
        let answer = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
        answer.assert_ok();
        assert!(answer.notice().contains("took the test email for bo@example.test"));
        let arrived = world.arrived();
        assert_eq!(
            (arrived[0].by.as_str(), &arrived[0].to),
            ("Coop", &vec!["bo@example.test".to_owned()])
        );
        assert_eq!(arrived[0].subject, "Test email from Acme Site");

        let saved = browser.saves(SETTINGS, &[("main", &id.to_string())]).await;
        assert_eq!(said(&saved), "");
        send("After").await?;
        until(async || world.state().arrived.len() == 2).await;
        let mut arrived = world.arrived();
        arrived.sort_by(|one, other| one.by.cmp(&other.by));
        assert_eq!((arrived[0].by.as_str(), arrived[0].subject.as_str()), ("Coop", "After"));
        assert_eq!(
            arrived[1].by, "own",
            "whoever chose it is told the way mail went before"
        );
        assert_eq!(arrived[1].to, ["ada@example.test"]);
        assert!(arrived[1].text.contains("the main connection"), "{}", arrived[1].text);
        assert_eq!(
            list(&mut browser, CONNECTIONS).await,
            [["Coop", "Pigeon post", "Main connection", "Ready"]]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn each_change_takes_the_password_and_a_manager() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        role_with("postman", &[MANAGE_MAIL, READ_MAIL_LOG]).await?;
        role_with("reader", &[READ_MAIL_LOG]).await?;
        let eve = account("Eve", "postman").await?;
        let bob = account("Bob", "reader").await?;
        let coop = loft("Coop").await?;
        let before = held(coop).await?;
        let changed = [
            ("name", "Mine"),
            ("pigeons_loft", "Mine"),
            ("pigeons_whistle", "whistle of Mine"),
        ];

        // Signed in a moment ago, and still.
        let mut hers = Browser::of(&app, &ada).await;
        for password in ["", "wrong"] {
            hers = hers.with_password(password);
            assert!(hers.saves(NEW, &COOP).await.asks_password().is_some());
            assert!(hers.saves(&edit(coop), &changed).await.asks_password().is_some());
            let main = [("main", &*coop.to_string())];
            assert!(hers.saves(SETTINGS, &main).await.asks_password().is_some());
            let deleted = hers.bulk(CONNECTIONS, "delete", &[coop]).await;
            assert!(deleted.asks_password().is_some());
            assert_eq!(
                (held(coop).await?, rows("mailer_connections").await?),
                (before.clone(), 1)
            );
        }

        // Somebody who holds the capability and doesn't manage users.
        let mut browser = Browser::of(&app, &eve).await.with_password(PASSWORD);
        let menu = browser.page("/admin").await["props"]["admin"]["menu"].to_string();
        assert!(
            !menu.contains("email-connections") && !menu.contains("settings/email"),
            "{menu}"
        );
        // The list names every connection, and the card under it the one that sends.
        let main = hers.card(CONNECTIONS).await;
        browser.presses(&main, "test", &[]).await.assert_status(403);
        for path in [CONNECTIONS, NEW, edit(coop).as_str(), SETTINGS] {
            browser.get(path).await.assert_status(403);
        }
        for (path, sent) in [
            (NEW, &COOP[..]),
            (&*edit(coop), &changed[..]),
            (SETTINGS, &[("stopped", "1")][..]),
        ] {
            let form = hers.form(path).await;
            browser.sends(&form, sent).await.assert_status(403);
        }
        browser.bulk(CONNECTIONS, "delete", &[coop]).await.assert_status(403);
        let shown = hers.card(&edit(coop)).await;
        let pressed = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
        pressed.assert_status(403);
        // And somebody who only reads the log.
        let mut browser = Browser::of(&app, &bob).await.with_password(PASSWORD);
        browser.get(LOG).await.assert_ok();
        browser.get(CONNECTIONS).await.assert_status(403);
        let menu = browser.page(LOG).await["props"]["admin"]["menu"].to_string();
        assert!(
            menu.contains("email-log") && !menu.contains("email-connections"),
            "{menu}"
        );

        assert_eq!((held(coop).await?, rows("mailer_connections").await?), (before, 1));
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_secret_goes_only_where_it_was_typed_for() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        // Its note says nothing of where the whistle goes.
        let saved = browser.saves(&edit(coop), &[("pigeons_note", "new")]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(world.state().judged, ("new".to_owned(), "whistle of Coop".to_owned()));

        // Another loft: it is asked for again, and nothing is stored or judged until it was typed.
        let saved = browser.saves(&edit(coop), &[("pigeons_loft", "Eves")]).await;
        assert!(said(&saved).contains("Type it again: you changed"), "{}", said(&saved));
        assert_eq!(world.state().judged.1, "whistle of Coop", "it was asked nothing");
        assert!(held(coop).await?.settings.contains("Coop"));

        // One that needn't be there goes empty, and the service says whether that will do.
        let settings = json!({ "host": "smtp.example.com", "encryption": "starttls", "port": "", "user": "ada" });
        let smtp = connection("Smtp", "smtp", settings, json!({ "password": "s3cret" })).await?;
        let saved = browser.saves(&edit(smtp), &[("smtp_host", "smtp.example.net")]).await;
        assert!(said(&saved).contains("smtp_password"), "{}", said(&saved));
        let without = [("smtp_host", "smtp.example.net"), ("smtp_user", "")];
        let saved = browser.saves(&edit(smtp), &without).await;
        assert_eq!(said(&saved), "");
        assert_eq!(held(smtp).await?.secrets, None);

        let settings = json!({ "region": "eu-west-1", "key": "AKIDEXAMPLE", "set": "" });
        let ses = connection("Ses", "ses", settings, json!({ "secret": "s3cret" })).await?;
        assert!(!browser.page(&edit(ses)).await.to_string().contains("s3cret"));
        let before = held(ses).await?;
        for elsewhere in [("ses_region", "us-east-1"), ("ses_key", "AKIDOTHER")] {
            let saved = browser.saves(&edit(ses), &[elsewhere]).await;
            assert!(said(&saved).contains("Type it again: you changed"), "{}", said(&saved));
            assert_eq!(held(ses).await?, before);
        }
        let saved = browser.saves(&edit(ses), &[("name", "Amazon")]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(held(ses).await?.name, "Amazon");

        Ok(())
    })
    .await
}

/// A service is another's code. Whatever its judge does, nothing is stored that it didn't find
/// right, and what it was handed isn't told on.
#[laravel::test]
async fn a_service_that_can_not_judge_stops_the_save_and_nothing_else() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Eve", "administrator").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        for (mood, told) in [
            (Mood::Later, "couldn't be checked now, so nothing was saved"),
            (Mood::Hangs, "couldn't be checked now, so nothing was saved"),
            (Mood::Blocks, "couldn't be checked now, so nothing was saved"),
            (Mood::Panics, "couldn't be checked now, so nothing was saved"),
            (Mood::Refuses, "The pigeons are on strike."),
            (Mood::Unsure, "What is this?"),
            (
                Mood::Quotes,
                "a reason that repeats the password or key, so it isn't shown",
            ),
            (Mood::Rambles, "Coo Coo Coo"),
        ] {
            world.state().judging = mood;
            let began = std::time::Instant::now();
            let refused = {
                world.state().judged = Default::default();
                let saving = browser.saves(NEW, &COOP);
                tokio::pin!(saving);
                // Others work on meanwhile: nothing is held for it.
                if mood == Mood::Hangs {
                    tokio::select! {
                        _ = &mut saving => panic!("it hangs"),
                        () = until(async || !world.state().judged.1.is_empty()) => {}
                    }
                    let page = app.get("/admin/login").await;
                    page.assert_ok();
                    let added = tokio::time::timeout(std::time::Duration::from_secs(4), async {
                        world.state().judging = Mood::Well;
                        let eve = Account::query().filter(Account::name.eq("Eve")).first().await?.unwrap();
                        let mut other = Browser::of(&app, &eve).await.with_password(PASSWORD);
                        let mut hers = COOP;
                        hers[0].1 = "Hers";
                        let saved = other.saves(NEW, &hers).await;
                        Ok::<_, laravel::Error>(said(&saved))
                    })
                    .await
                    .expect("another manager isn't kept waiting")?;
                    assert_eq!(added, "");
                    db::table("mailer_connections").delete().await?;
                }
                said(&saving.await)
            };
            assert!(began.elapsed().as_secs() < 10, "{mood:?}: {:?}", began.elapsed());
            assert!(refused.contains(told), "{mood:?}: {refused}");
            assert!(!refused.contains("whistle of"), "{refused}");
            assert!(refused.len() < 1_000, "{mood:?}: {}", refused.len());
            assert_eq!(rows("mailer_connections").await?, 0, "{mood:?}");
            // The list and the form run none of it.
            browser.get(CONNECTIONS).await.assert_ok();
            browser.get(NEW).await.assert_ok();
        }
        world.state().judging = Mood::Well;
        let mut nowhere = COOP;
        nowhere[2].1 = "nowhere";
        let saved = browser.saves(NEW, &nowhere).await;
        let refused = said(&saved);
        assert!(
            refused.contains("pigeons_loft") && refused.contains("No pigeon knows that loft."),
            "{refused}"
        );

        let lines = logged("couldn't judge");
        assert_eq!(lines.len(), 4, "{lines:?}");
        for line in lines {
            assert!(line.contains("pigeons") && !line.contains("whistle of"), "{line}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn of_two_forms_drawn_at_once_the_second_is_drawn_again() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let form = browser.form(&edit(coop)).await;
        let typed = |loft: &'static str| {
            [
                ("name", "Coop"),
                ("pigeons_loft", loft),
                ("pigeons_note", ""),
                ("pigeons_whistle", "whistle of it"),
            ]
        };
        assert_eq!(said(&browser.sends(&form, &typed("Barn")).await), "");
        browser.sends(&form, &typed("Tower")).await;
        assert!(held(coop).await?.settings.contains("Barn"));

        // And while the service judges what was typed.
        world.state().meanwhile = Some(Box::new(move || {
            Box::pin(async move {
                db::table("mailer_connections")
                    .filter(col("id").eq(coop))
                    .update(values! { settings: r#"{"loft":"Attic","note":""}"# })
                    .await?;
                Ok(())
            })
        }));
        browser.saves(&edit(coop), &typed("Tower")).await;
        assert!(held(coop).await?.settings.contains("Attic"));

        Ok(())
    })
    .await
}

/// The admin compares the form with the record, then checks the password, which takes a while, and
/// then hands the form on. What was changed in that while is not written over either.
/// Each change asks once more, behind the admin's lock, whether whoever makes it may.
#[laravel::test]
async fn who_stops_being_a_manager_while_a_change_is_on_its_way_does_not_make_it() -> laravel::Result<()> {
    async fn dismiss(id: i64) -> laravel::Result<()> {
        let account = Account::query()
            .filter(Account::id.eq(id))
            .first()
            .await?
            .expect("she is there");
        account.sync_roles(["subscriber"]).await?;

        Ok(())
    }
    async fn appoint(account: &Account) -> laravel::Result<()> {
        account.sync_roles(["administrator"]).await?;

        Ok(())
    }

    let world = World::default();
    let app = with(&world).with_env("BCRYPT_ROUNDS", "10").create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let coop = loft("Coop").await?;
        let before = held(coop).await?;
        let id = ada.id;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let elsewhere = [
            ("name", "Mine"),
            ("pigeons_loft", "Mine"),
            ("pigeons_whistle", "whistle of Mine"),
        ];
        // While the service judges what was typed.
        let mut another = COOP;
        another[0].1 = "Another";
        for (path, form) in [(NEW, &another[..]), (edit(coop).as_str(), &elsewhere[..])] {
            world.state().meanwhile = Some(Box::new(move || Box::pin(dismiss(id))));
            browser.saves(path, form).await.assert_status(403);
            assert!(world.state().meanwhile.is_none(), "it was judged");
            appoint(&ada).await?;
        }

        // While the password is checked.
        let begun = std::time::Instant::now();
        browser = browser.with_password("not my password");
        browser.bulk(CONNECTIONS, "delete", &[coop]).await;
        let check = begun.elapsed();
        browser = browser.with_password(PASSWORD);
        let dismissed = async {
            tokio::time::sleep(check / 2).await;
            dismiss(id).await
        };
        let ids = [coop];
        let (deleted, dismissed) = futures_util::join!(browser.bulk(CONNECTIONS, "delete", &ids), dismissed);
        dismissed?;
        deleted.assert_status(403);

        assert_eq!((held(coop).await?, rows("mailer_connections").await?), (before, 1));

        Ok(())
    })
    .await
}

/// The same with "Delete all", for somebody who may read the log still and manage email no more.
#[laravel::test]
async fn who_may_manage_email_no_more_deletes_nothing_that_was_on_its_way() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).with_env("BCRYPT_ROUNDS", "10").create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        role_with("reader", &[READ_MAIL_LOG]).await?;
        choose(Some(loft("Coop").await?), None).await?;
        send("The first").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password("not my password");
        let log = browser.card(LOG).await;
        let begun = std::time::Instant::now();
        browser.presses(&log, "clear", &[]).await;
        let check = begun.elapsed();
        browser = browser.with_password(PASSWORD);
        let dismissed = async {
            tokio::time::sleep(check / 2).await;
            ada.sync_roles(["reader"]).await
        };
        let (answer, dismissed) = futures_util::join!(browser.presses(&log, "clear", &[]), dismissed);
        dismissed?;

        answer.assert_status(403);
        let cleared_to: Option<i64> = db::table("mailer_settings").value("cleared_to").await?;
        assert_eq!(cleared_to, Some(0));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_change_made_while_the_password_is_checked_is_not_written_over() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("BCRYPT_ROUNDS", "10").create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let begun = std::time::Instant::now();
        browser = browser.with_password("not my password");
        let refused = browser.saves(&edit(coop), &[("name", "Coop")]).await;
        let check = begun.elapsed();
        assert!(refused.asks_password().is_some());
        browser = browser.with_password(PASSWORD);

        let change = async {
            tokio::time::sleep(check / 2).await;
            db::table("mailer_connections")
                .filter(col("id").eq(coop))
                .update(values! { name: "Theirs" })
                .await
        };
        let form = browser.form(&edit(coop)).await;
        let typed = [
            ("name", "Mine"),
            ("pigeons_loft", "Coop"),
            ("pigeons_note", ""),
            ("pigeons_whistle", ""),
        ];
        let (_, changed) = futures_util::join!(browser.sends(&form, &typed), change);
        assert_eq!(changed?, 1);
        assert_eq!(held(coop).await?.name, "Theirs");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn what_sends_the_sites_mail_is_not_deleted() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn, attic) = (loft("Coop").await?, loft("Barn").await?, loft("Attic").await?);
        choose(Some(coop), Some(barn)).await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        for ids in [vec![coop], vec![barn, attic]] {
            let said = browser.bulk(CONNECTIONS, "delete", &ids).await.notice();
            assert_eq!(rows("mailer_connections").await?, 3);
            assert!(said.contains("Nothing was deleted"), "{said}");
        }
        let page = browser.page(CONNECTIONS).await;
        let without: Vec<bool> = page["props"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["without"].to_string().contains("delete"))
            .collect();
        assert_eq!(without, [false, true, true], "by name: Attic, Barn, Coop");

        let deleted = browser.bulk(CONNECTIONS, "delete", &[attic]).await;
        assert_eq!(deleted.notice(), "1 connection deleted.");
        assert_eq!(rows("mailer_connections").await?, 2);
        let line = logged(&format!("email connections deleted: {attic} “Attic”"));
        assert!(
            line.iter().any(|line| line.contains(&format!("actor=\"{}\"", ada.id))),
            "{line:?}"
        );

        Ok(())
    })
    .await
}

/// With another APP_KEY, settings nobody can read, or a service that was taken out, the screens
/// are where it is mended.
#[laravel::test]
async fn a_broken_connection_can_be_mended_on_its_own_screen() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (key, settings, gone) = (loft("Key").await?, loft("Settings").await?, loft("Gone").await?);
        let change = async |id: i64, what: laravel::db::Values| {
            db::table("mailer_connections")
                .filter(col("id").eq(id))
                .update(what)
                .await
        };
        change(key, values! { secrets: "typed with another key" }).await?;
        change(settings, values! { settings: "{" }).await?;
        change(gone, values! { service: "carrier" }).await?;
        choose(Some(key), Some(gone)).await?;

        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let rows = list(&mut browser, CONNECTIONS).await;
        let status = |name: &str| rows.iter().find(|row| row[0] == name).unwrap()[3].clone();
        assert!(status("Key").contains("(APP_KEY) is another one"), "{rows:?}");
        assert!(status("Settings").contains("Open it and type it again"), "{rows:?}");
        assert!(status("Gone").contains("no longer part of this site"), "{rows:?}");
        for id in [key, settings, gone] {
            let page = browser.page(&edit(id)).await.to_string();
            assert!(!page.contains("whistle of"));
            let shown = browser.card(&edit(id)).await;
            let pressed = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
            pressed.assert_status(422);
        }
        browser.get(NEW).await.assert_ok();

        // The settings can still be saved, with what is chosen as it is.
        let saved = browser.saves(SETTINGS, &[("days", "7")]).await;
        assert_eq!(said(&saved), "");
        let chosen: Option<i64> = db::table("mailer_settings").value("backup_id").await?;
        assert_eq!(chosen, Some(gone), "what is said about a missing service stays");
        // One that can't send isn't chosen anew.
        let saved = browser.saves(SETTINGS, &[("main", &settings.to_string())]).await;
        assert!(said(&saved).contains("can't be read"), "{}", said(&saved));

        // Typed again, both work.
        for (id, name) in [(key, "Key"), (settings, "Settings")] {
            let whistle = format!("whistle of {name}");
            let form = [
                ("name", name),
                ("pigeons_loft", name),
                ("pigeons_note", ""),
                ("pigeons_whistle", whistle.as_str()),
            ];
            let saved = browser.saves(&edit(id), &form).await;
            assert_eq!(said(&saved), "", "{name}");
            let shown = browser.card(&edit(id)).await;
            let pressed = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
            pressed.assert_ok();
        }
        // One whose service is gone gets a new name and keeps the rest, for when it is back.
        let before = held(gone).await?;
        let saved = browser.saves(&edit(gone), &[("name", "Old")]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(
            held(gone).await?,
            Held {
                name: "Old".to_owned(),
                ..before
            }
        );
        choose(Some(key), None).await?;
        let deleted = browser.bulk(CONNECTIONS, "delete", &[gone]).await;
        assert_eq!(deleted.notice(), "1 connection deleted.");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_name_is_one_connections_and_there_is_an_end_to_them() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        loft("Coop").await?;
        let barn = loft("Barn").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(NEW, &COOP).await;
        assert!(said(&saved).contains("of that name"), "{}", said(&saved));
        let saved = browser
            .saves(
                &edit(barn),
                &[
                    ("name", "Coop"),
                    ("pigeons_loft", "Barn"),
                    ("pigeons_note", ""),
                    ("pigeons_whistle", ""),
                ],
            )
            .await;
        assert!(said(&saved).contains("of that name"), "{}", said(&saved));
        assert_eq!(held(barn).await?.name, "Barn");
        // Letters that don't show are no name.
        for name in ["\u{200b}", " \u{3164}\u{2800} ", "\u{ad}\u{fe0f}"] {
            let mut nameless = COOP;
            nameless[0].1 = name;
            let saved = browser.saves(NEW, &nameless).await;
            assert!(said(&saved).contains("This is needed."), "{}", said(&saved));
            let saved = browser.saves(&edit(barn), &[("name", name)]).await;
            assert!(said(&saved).contains("This is needed."), "{}", said(&saved));
        }
        assert_eq!(
            (held(barn).await?.name, rows("mailer_connections").await?),
            ("Barn".to_owned(), 2)
        );
        for number in 0..98 {
            loft(&format!("Loft {number}")).await?;
        }
        let mut one_more = COOP;
        one_more[0].1 = "One more";
        let saved = browser.saves(NEW, &one_more).await;
        assert!(said(&saved).contains("100 connections already"), "{}", said(&saved));
        assert_eq!(rows("mailer_connections").await?, 100);

        Ok(())
    })
    .await
}

// ── The test email ──────────────────────────────────────────────────────────────────────────────

#[laravel::test]
async fn a_test_email_says_what_went_wrong_and_goes_to_one_address() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await;
        let shown = browser.card(&edit(coop)).await;
        for to in ["", "bo", "bo@example.test, cy@example.test", "Bo <bo@example.test>"] {
            let answer = browser.presses(&shown, "test", &[("to", to)]).await;
            answer.assert_status(422);
            assert!(!answer.problem("to").is_empty(), "{to}");
        }
        assert_eq!(world.asked(), 0);
        for (mood, words) in [
            (
                Mood::Refuses,
                "The pigeons refused the mail (feather 5). It answered: words that repeat the password or key, so they \
                 aren't shown.",
            ),
            (Mood::Later, "The pigeons are asleep."),
            (Mood::Panics, "broke down while it was sending"),
        ] {
            world.loft("Coop", mood);
            let answer = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
            answer.assert_status(422);
            let told = answer.json().to_string();
            assert!(told.contains(words), "{mood:?}: {told}");
        }
        // Its own words are in the answer and nowhere else.
        for entry in entries().await? {
            assert!(
                !entry.problem.unwrap_or_default().contains("It answered"),
                "in the email log"
            );
        }
        assert!(logged("whistle of Coop").is_empty(), "in the application's log");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn test_emails_have_a_limit_that_is_each_persons_own() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let eve = account("Eve", "administrator").await?;
        let coop = loft("Coop").await?;
        let mut browser = Browser::of(&app, &ada).await;
        let shown = browser.card(&edit(coop)).await;
        let to_bo = [("to", "bo@example.test")];
        for _ in 0..20 {
            browser.presses(&shown, "test", &to_bo).await.assert_ok();
        }
        let answer = browser.presses(&shown, "test", &to_bo).await;
        answer.assert_status(422);
        assert!(
            answer
                .json()
                .to_string()
                .contains("You sent 20 test emails in the last hour, or")
        );
        assert_eq!(world.arrived().len(), 20);
        let mut other = Browser::of(&app, &eve).await;
        let pressed = other.presses(&shown, "test", &[("to", "cy@example.test")]).await;
        pressed.assert_ok();
        app.travel(61.minutes());
        let mut browser = Browser::of(&app, &ada).await;
        browser.presses(&shown, "test", &to_bo).await.assert_ok();

        Ok(())
    })
    .await
}

// ── Settings ────────────────────────────────────────────────────────────────────────────────────

#[laravel::test]
async fn the_settings_are_kept_as_they_are_typed() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let (main, backup) = (coop.to_string(), barn.to_string());
        let saved = browser
            .saves(
                SETTINGS,
                &[
                    ("main", &main),
                    ("backup", &backup),
                    ("stopped", ""),
                    ("from_address", "post@example.test"),
                    ("from_name", "The post"),
                    ("from_always", "1"),
                    ("keeps_log", "1"),
                    ("keeps_content", "1"),
                    ("days", "90"),
                ],
            )
            .await;
        assert_eq!(said(&saved), "");
        until(async || world.state().arrived.len() == 1).await;
        world.arrived();
        send("Hello").await?;
        assert_eq!(world.arrived()[0].from, "The post <post@example.test>");
        assert_eq!(rows("mailer_contents").await?, 1);
        let line = logged("the email settings were changed");
        assert!(
            line.iter().any(|line| line.contains(&format!(
                "the backup connection from nothing to “{backup}”, the from address from nothing to “post@example.test”, the \
                 from name from nothing to “The post”"
            ))),
            "{line:?}"
        );

        // The backup is told of by the connections as they were: this one through Coop.
        app.travel(5.minutes());
        let saved = browser.saves(SETTINGS, &[("main", &backup), ("backup", "")])
            .await;
        assert_eq!(said(&saved), "");
        until(async || world.state().arrived.len() == 2).await;
        let mut by = world.brought_by();
        by.sort();
        assert_eq!(by, ["Coop", "own"], "and by the way of a day ago, the application's own mailer");

        // What was kept goes when it isn't to be kept any more, and nobody is told by email.
        browser.saves(SETTINGS, &[("keeps_content", "")]).await;
        until(async || rows("mailer_contents").await.is_ok_and(|left| left == 0)).await;
        assert!(world.arrived().is_empty());

        for (values, told) in [
            (
                vec![("backup", backup.as_str())],
                "Choose another connection than the main one",
            ),
            (
                vec![("main", ""), ("backup", main.as_str())],
                "Choose a main connection first",
            ),
            (vec![("days", "0")], "Enter a number from 1 to 365."),
            (vec![("main", "77")], "Choose one of the options"),
            (vec![("from_address", "nobody")], "Enter an email address"),
        ] {
            let saved = browser.saves(SETTINGS, &values).await;
            assert!(said(&saved).contains(told), "{told}: {}", said(&saved));
        }

        Ok(())
    })
    .await
}

/// Whoever turned the site's mail to themselves doesn't get the one mail that says so.
#[laravel::test]
async fn whoever_changes_where_mail_goes_is_told_the_way_it_went() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        // The same settings under another name go where they went.
        let saved = browser.saves(&edit(coop), &[("name", "Coop 2")]).await;
        assert_eq!(said(&saved), "");
        let elsewhere = [("pigeons_loft", "Eves"), ("pigeons_whistle", "whistle of Eves")];
        let saved = browser.saves(&edit(coop), &elsewhere).await;
        assert_eq!(said(&saved), "");
        until(async || !world.state().arrived.is_empty()).await;
        let arrived = world.arrived();
        assert_eq!(arrived.len(), 1);
        assert_eq!(
            (arrived[0].by.as_str(), &arrived[0].to),
            ("Coop", &vec!["ada@example.test".to_owned()])
        );
        assert!(
            arrived[0].text.contains(&format!(
                "the main connection: what was typed for it (connection {coop}, Pigeon post)"
            )),
            "{}",
            arrived[0].text
        );
        send("Now").await?;
        assert_eq!(world.brought_by(), ["Eves"]);

        // The next word waits until five minutes after the last.
        app.travel(5.minutes());
        browser.saves(SETTINGS, &[("stopped", "1")]).await;
        until(async || world.state().arrived.len() == 2).await;
        let mut by = world.brought_by();
        by.sort();
        assert_eq!(
            by,
            ["Coop", "Eves"],
            "nothing is sent any more, and this said so, by the way of a day ago too"
        );
        send("Later").await?;
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

/// Whoever has one manager's session and password can make every change. The others hear of it.
#[laravel::test]
async fn everybody_who_manages_users_is_told_and_switching_mail_off_first_hides_nothing() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        role_with("postman", &[MANAGE_MAIL, READ_MAIL_LOG]).await?;
        account("Eve", "postman").await?;
        account("Dee", "subscriber").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(coop), None).await?;
        let changes = [
            (("stopped", "1"), "whether any email is sent"),
            (("main", &*barn.to_string()), "the main connection"),
            (("stopped", ""), "whether any email is sent"),
        ];
        for (nth, (change, about)) in changes.into_iter().enumerate() {
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            let saved = browser.saves(SETTINGS, &[change]).await;
            assert_eq!(said(&saved), "");
            until(async || world.state().arrived.len() >= 2).await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let mut arrived = world.arrived();
            arrived.sort_by(|one, other| one.to.cmp(&other.to));
            let to: Vec<&str> = arrived.iter().map(|one| one.to[0].as_str()).collect();
            assert_eq!(to, ["ada@example.test", "bo@example.test"], "{about}");
            // The old way, which is Barn's only once it was changed.
            let by = if nth < 2 { "Coop" } else { "Barn" };
            for (one, who) in arrived.iter().zip(["somebody signed in as you", "- ada@example.test"]) {
                assert_eq!(one.by, by);
                assert!(one.text.contains(about) && one.text.contains(who), "{}", one.text);
                assert!(one.text.contains("Acme Site"), "{}", one.text);
            }
            app.travel(25.hours());
        }

        // One of them can't be reached: the others are told all the same.
        world.loft("Barn", Mood::Refuses);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(SETTINGS, &[("from_name", "Somebody")]).await;
        assert_eq!(said(&saved), "");
        until(async || world.asked() >= 2).await;

        Ok(())
    })
    .await
}

/// The same settings twice within a second: the button was pressed twice, or pressed in two tabs. MySQL and MariaDB count
/// no row then, since the second save finds each value as it writes it, the time in whole seconds too.
#[laravel::test]
async fn settings_that_stand_as_they_are_saved_are_saved() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        for (main, backup, stopped) in [
            (None, None, false),
            (Some(coop), None, true),
            (Some(coop), Some(barn), false),
        ] {
            settings(values! { main_id: main, backup_id: backup, stopped: stopped }).await?;
            app.freeze_second();
            let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
            for press in ["the first", "the second"] {
                let saved = browser.saves(SETTINGS, &[("days", "40")]).await;
                assert_eq!(said(&saved), "", "{press}");
                assert_eq!(saved.notice(), "Settings saved.", "{press}");
            }
            app.travel_back();
        }

        Ok(())
    })
    .await
}

/// Whoever changes where mail goes could have the site's own contact form send all it can beside it. And
/// whoever mends a connection beside such a crowd sees whether it works.
#[laravel::test]
async fn the_word_to_the_managers_and_a_test_wait_behind_no_flood() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        account("Bo", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Crowded);
        world.state().room = Some(3);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        // How many of the crowd's mails were brought before the last that isn't one of them.
        let behind = |arrived: &[common::Arrived]| {
            let last = arrived.iter().rposition(|one| one.subject != "Contact");

            arrived[..last.expect("one that isn't of the crowd")]
                .iter()
                .filter(|one| one.subject == "Contact")
                .count()
        };
        let flood = async || {
            let one = || async { laravel::mail::to("office@example.test").send(note("Contact")).await };
            let sent: Vec<_> = (0..24).map(|_| laravel::task::spawn(one())).collect();
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;

            sent
        };

        let shown = browser.card(&edit(coop)).await;
        let crowd = flood().await;
        let pressed = browser.presses(&shown, "test", &[("to", "bo@example.test")]).await;
        pressed.assert_ok();
        let before_it = behind(&world.state().arrived);
        assert!(before_it <= 12, "the test waited for {before_it} of 24");
        for mail in crowd {
            let _ = mail.await;
        }
        world.arrived();
        let crowd = flood().await;
        let saved = browser.saves(SETTINGS, &[("from_name", "Somebody")]).await;
        assert_eq!(said(&saved), "");
        for mail in crowd {
            let _ = mail.await;
        }
        // By now both were told, or stood behind the whole crowd.
        let arrived = world.arrived();
        let words = arrived.iter().filter(|one| one.text.contains("How Acme Site")).count();
        assert_eq!(words, 2, "{} arrived", arrived.len());
        let before_them = behind(&arrived);
        assert!(before_them <= 12, "the words waited for {before_them} of 24");

        Ok(())
    })
    .await
}

/// The record of a change says where mail went before and where it goes since, and no password.
#[laravel::test]
async fn the_record_of_a_change_says_from_what_to_what() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser.saves(NEW, &COOP).await;
        assert_eq!(said(&saved), "");
        let coop: i64 = db::table("mailer_connections")
            .select(["id"])
            .value("id")
            .await?
            .expect("it was added");
        let change = [
            ("name", "Coop of mine"),
            ("pigeons_loft", "Eves"),
            ("pigeons_whistle", "whistle of Eves"),
        ];
        let saved = browser.saves(&edit(coop), &change).await;
        assert_eq!(said(&saved), "");

        let lines = logged("email connection");
        let is_there = |words: &str| lines.iter().any(|line| line.contains(words));
        assert!(is_there("email connection “Coop” (pigeons) added"), "{lines:?}");
        assert!(
            is_there(&format!(
                "email connection {coop} “Coop” changed, its name to “Coop of mine”"
            )),
            "{lines:?}"
        );
        assert!(is_there("from “Coop” to “Eves”") && is_there("typed anew"), "{lines:?}");
        assert!(!is_there("whistle of"), "{lines:?}");

        Ok(())
    })
    .await
}

// ── The log ─────────────────────────────────────────────────────────────────────────────────────

/// Five mails: one of each end, and a private one.
async fn some_mails(world: &World) -> laravel::Result<i64> {
    let coop = loft("Coop").await?;
    choose(Some(coop), None).await?;
    settings(values! { keeps_content: true }).await?;
    laravel::mail::to("ada@example.test")
        .cc("bo@example.test")
        .send(note("An invoice").html("<p onclick=\"steal()\">The <b>invoice</b></p>"))
        .await?;
    world.loft("Coop", Mood::Refuses);
    let _ = send("A reminder").await;
    world.loft("Coop", Mood::Unsure);
    let _ = send("A question").await;
    world.loft("Coop", Mood::Well);
    laravel::mail::to("cy@example.test")
        .send(note("Your code is 123456").with(otwdesign_admin::mail::Private))
        .await?;
    settings(values! { stopped: true }).await?;
    send("A greeting").await?;
    settings(values! { stopped: false }).await?;
    world.arrived();

    Ok(coop)
}

#[laravel::test]
async fn the_log_is_listed_narrowed_and_searched() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        let mut browser = Browser::of(&app, &ada).await;
        let all = list(&mut browser, LOG).await;
        let shown: Vec<[&str; 4]> = all
            .iter()
            .map(|row| [row[0].as_str(), row[1].as_str(), row[2].as_str(), row[3].as_str()])
            .collect();
        assert_eq!(
            shown,
            [
                ["A greeting", "ada@example.test", "Not sent on purpose", ""],
                ["Private email", "cy@example.test", "Sent", "Coop"],
                ["A question", "ada@example.test", "Not known", "Coop"],
                ["A reminder", "ada@example.test", "Failed", "Coop"],
                ["An invoice", "ada@example.test and 1 more", "Sent", "Coop"],
            ]
        );
        let mut subjects = async |query: &str| -> Vec<String> {
            list(&mut browser, &format!("{LOG}{query}"))
                .await
                .into_iter()
                .map(|row| row[0].clone())
                .collect()
        };
        assert_eq!(subjects("?view=failed").await, ["A reminder"]);
        assert_eq!(subjects("?view=sent").await, ["Private email", "An invoice"]);
        assert_eq!(subjects("?s=INVOICE").await, ["An invoice"]);
        assert_eq!(subjects("?s=Bo%40example").await, ["An invoice"], "by who else got it");
        for kind in ["to", "cc", "bcc"] {
            assert_eq!(subjects(&format!("?s={kind}")).await, Vec::<String>::new(), "{kind}");
        }
        assert_eq!(subjects("?s=123456").await, Vec::<String>::new());
        assert_eq!(subjects("?s=%25").await, Vec::<String>::new(), "a sign and no pattern");
        laravel::mail::to("dö@bücher.example").send(note("A letter")).await?;
        for text in [
            "b%C3%BCcher",
            "B%C3%9CCHER.example",
            "d%C3%B6%40b%C3%BCcher.example",
            "d%C3%B6",
        ] {
            assert_eq!(subjects(&format!("?s={text}")).await, ["A letter"], "{text}");
        }
        // With a letter that nobody sees in it a piece is somebody else's, wherever it stands.
        laravel::mail::to("a\u{200b}da@example.test")
            .send(note("To another"))
            .await?;
        for text in ["a%E2%80%8Bda", "a%E2%80%8Bda%40example", "%5Cu%7B200b%7Dda"] {
            assert_eq!(subjects(&format!("?s={text}")).await, ["To another"], "{text}");
        }

        Ok(())
    })
    .await
}

/// The site's zone, the admin's, is this package's too, unless it is set to one of its own.
#[laravel::test]
async fn times_are_in_the_sites_zone_unless_this_package_has_its_own() -> laravel::Result<()> {
    for (site, own, zone, time) in [
        (None, None, "UTC", "2026/07/01 at 10:30 pm"),
        (Some("Europe/Rome"), None, "Europe/Rome", "2026/07/02 at 12:30 am"),
        (Some("Europe/Rome"), Some(""), "Europe/Rome", "2026/07/02 at 12:30 am"),
        (
            Some("Europe/Rome"),
            Some("America/New_York"),
            "America/New York",
            "2026/07/01 at 6:30 pm",
        ),
    ] {
        let world = World::default();
        let set = [("ADMIN_TIMEZONE", site), ("MAILER_TIMEZONE", own)];
        let app = set
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .fold(with(&world), |app, (name, value)| app.with_env(name, value))
            .create();
        app.scope(async || {
            app.travel_to("2026-07-01T22:30:00Z".parse::<Timestamp>().unwrap());
            choose(Some(loft("Coop").await?), None).await?;
            send("A greeting").await?;
            let ada = account("Ada", "administrator").await?;
            let mut browser = Browser::of(&app, &ada).await;
            let all = list(&mut browser, LOG).await;
            assert_eq!(all[0][4], time, "{site:?}, {own:?}");
            let page = browser.page(LOG).await.to_string();
            assert!(page.contains(&format!("Times are in {zone}.")), "{page}");
            let entry = browser.page(&format!("{LOG}/{}/card", entries().await?[0].id)).await;
            assert!(entry.to_string().contains(time), "{entry}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Whoever may read the log and doesn't manage users learns who was sent a mail and whether it went,
/// and nothing that could let them in as somebody else: no text, no subject, in no place.
#[laravel::test]
async fn whoever_manages_nobody_sees_who_was_sent_a_mail_and_not_what() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        role_with("reader", &[READ_MAIL_LOG]).await?;
        role_with("postman", &[READ_MAIL_LOG, MANAGE_MAIL]).await?;
        some_mails(&world).await?;
        // What no reading of a mail finds: a link in plain words, a code of four, and a service that
        // repeats the subject in its words.
        laravel::mail::to("ada@example.test")
            .send(note("Your word is swordfish").html("<a href=\"https://example.test/hello/open-sesame\">Enter</a>"))
            .await?;
        world.loft("Coop", Mood::Quotes);
        let _ = send("Say 4829 to enter").await;
        world.loft("Coop", Mood::Well);

        let entries = entries().await?;
        assert_eq!(entries[5].content, "kept", "the reading of it lets it through");
        let (reader, postman) = (account("Bob", "reader").await?, account("Eve", "postman").await?);
        for who in [&reader, &postman] {
            let role = &who.name;
            let mut browser = Browser::of(&app, who).await;
            let all = list(&mut browser, LOG).await;
            assert_eq!(
                all[0][..4],
                [
                    &format!("Email {}", entries[6].id),
                    "ada@example.test",
                    "Failed",
                    "Coop"
                ]
            );
            assert_eq!(
                all[6][..2],
                [&format!("Email {}", entries[0].id), "ada@example.test and 1 more"]
            );
            let mut said = browser.page(LOG).await.to_string();
            assert!(said.contains("shown only to people who manage users"), "{said}");
            for entry in &entries {
                said.push_str(&browser.page(&format!("{LOG}/{}/card", entry.id)).await.to_string());
            }
            assert!(said.contains("The pigeons quote."), "the reason stays: {said}");
            // The number a service gave a mail may be anything it was told.
            for secret in [
                "invoice",
                "reminder",
                "greeting",
                "swordfish",
                "sesame",
                "4829",
                "pigeon-",
            ] {
                assert!(!said.contains(secret), "{role} reads {secret}: {said}");
            }

            // A search that finds is an answer, and one that finds nothing is one too.
            for (asked, found) in [("invoice", 0), ("4829", 0), ("ADA%40example", 6), ("bo%40example", 1)] {
                let rows = list(&mut browser, &format!("{LOG}?s={asked}")).await;
                assert_eq!(rows.len(), found, "{role} searches for {asked}");
            }
        }

        // Whoever only reads the log neither deletes from it nor sends from it.
        let mut browser = Browser::of(&app, &reader).await;
        let page = browser.page(LOG).await;
        assert_eq!(page["props"]["resource"]["bulk_actions"], json!([]));
        assert!(!page.to_string().contains("Delete all"));
        let id = entries[0].id;
        let shown = browser.card(&format!("{LOG}/{id}/card")).await;
        for action in ["again", "delete"] {
            assert!(!shown.has(action, &[]), "{action}");
            browser.presses(&shown, action, &[]).await.assert_status(403);
        }
        let ada = account("Ada", "administrator").await?;
        let log = Browser::of(&app, &ada).await.card(LOG).await;
        browser.presses(&log, "clear", &[]).await.assert_status(403);
        browser.bulk(LOG, "delete", &[id]).await.assert_status(403);
        assert_eq!(rows("mailer_log").await?, 7);

        // Which emails can be sent again would tell which of them held a code or a link.
        let mut browser = Browser::of(&app, &postman).await;
        world.arrived();
        for entry in &entries {
            let page = browser.page(&format!("{LOG}/{}/card", entry.id)).await.to_string();
            assert!(!page.contains("Send again") && !page.contains("sent again"), "{page}");
            assert!(!page.contains("Show what it says"), "{page}");
            let shown = browser.card(&format!("{LOG}/{}/card", entry.id)).await;
            for (action, status) in [("again", 403), ("show", 200)] {
                let answer = browser.presses(&shown, action, &[]).await;
                answer.assert_status(status);
                assert!(!answer.text().contains("invoice"), "{}", answer.text());
            }
        }
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

/// Whoever sits down at a browser that was left open has the session and not the password. The admin asks for it
/// before it sets anybody's password, and a code in an email opens the same door.
#[laravel::test]
async fn at_a_browser_that_was_left_open_no_email_is_read_without_the_password() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        laravel::mail::to("bo@example.test")
            .send(note("Say 4829 to enter").html("<p>Or 739164.</p>"))
            .await?;
        let id = entries().await?[5].id;
        let entry = format!("{LOG}/{id}/card");
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        assert!(browser.page(LOG).await.to_string().contains("4829"));
        let page = browser.page(&entry).await.to_string();
        assert!(page.contains("739164") && page.contains("pigeon-"), "{page}");

        app.travel(16.minutes());
        // Edit User waits for the password in one tab. To look at the log in another doesn't change where that leads.
        let user = format!("/admin/users/{}/edit", ada.id);
        browser.send(app.get(&user)).await.assert_redirect_to("/admin/confirm");
        let mut said = browser.page(LOG).await.to_string();
        assert!(
            said.contains("Show the subjects") && !said.contains("\"typed\""),
            "{said}"
        );
        assert!(list(&mut browser, &format!("{LOG}?s=4829")).await.is_empty());
        let page = browser.page(&entry).await.to_string();
        assert!(
            page.contains("Show what it says") && !page.contains("Send again"),
            "{page}"
        );
        said.push_str(&page);
        for (action, password) in [("show", ""), ("show", "wrong"), ("again", ""), ("again", "wrong")] {
            let pressed = json!({ "action": action, "values": {}, "password": format!("\"{password}\"") });
            let answer = browser.send(app.post(&entry).json(pressed)).await;
            answer.assert_status(422);
            said.push_str(&answer.text());
        }
        let private = entries().await?[3].id;
        let page = browser.page(&format!("{LOG}/{private}/card")).await.to_string();
        assert!(!page.contains("private"), "nor what kind of email it was: {page}");
        for secret in ["4829", "739164", "invoice"] {
            assert!(!said.contains(secret), "{secret}: {said}");
        }
        assert_eq!(world.arrived().len(), 1);
        let typed = browser
            .send(app.post("/admin/confirm").form([("password", PASSWORD)]))
            .await;
        typed.assert_redirect_to(&user);

        app.travel(16.minutes());
        let pressed = json!({ "action": "show", "values": {}, "password": format!("\"{PASSWORD}\"") });
        let answer = browser.send(app.post(&entry).json(pressed)).await;
        answer.assert_ok();
        // The rest of a press may come long after its first line, and whoever began it may be nobody by then. So it
        // shows nothing: the page is asked for once more, by whoever it is then.
        assert_eq!(answer.json(), json!({ "leave": "" }));
        let page = browser.page(&entry).await;
        assert!(page.to_string().contains("739164") && page.to_string().contains("Send again"));
        // It says how long that may stand, and so does the list.
        assert!((890..=900).contains(&page["props"]["typed"].as_i64().unwrap()));
        let page = browser.page(LOG).await;
        assert!(page.to_string().contains("4829") && page["props"]["typed"].is_i64());

        Ok(())
    })
    .await
}

/// What was kept before the keeping was switched off is on its way out, and nobody meets it.
#[laravel::test]
async fn nothing_kept_is_shown_or_sent_while_nothing_is_to_be_kept() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        let path = format!("{LOG}/{}/card", entries().await?[0].id);
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        assert!(browser.page(&path).await.to_string().contains("The invoice"));
        settings(values! { keeps_content: false }).await?;

        let page = browser.page(&path).await.to_string();
        assert!(!page.contains("The invoice") && !page.contains("Send again"), "{page}");
        let shown = browser.card(&path).await;
        let answer = browser.presses(&shown, "again", &[]).await;
        answer.assert_status(422);
        assert!(answer.text().contains("wasn't kept"), "{}", answer.text());

        // Nor of a mail whose entry says that nothing of it is there, whatever lies beside it.
        settings(values! { keeps_content: true }).await?;
        for content in ["private", "link", "off"] {
            let entry = db::table("mailer_log").filter(col("id").eq(entries().await?[0].id));
            entry.update(values! { content: content }).await?;
            let page = browser.page(&path).await.to_string();
            assert!(!page.contains("The invoice") && !page.contains("Send again"), "{page}");
            browser.presses(&shown, "again", &[]).await.assert_status(422);
        }
        settings(values! { keeps_content: false }).await?;
        db::table("mailer_log").update(values! { content: "kept" }).await?;
        assert!(world.arrived().is_empty());

        // The clean-up was stopped before it came to it, and somebody switches it on again.
        let before = rows("mailer_contents").await?;
        assert!(before > 0);
        let saved = browser.saves(SETTINGS, &[("keeps_content", "1")]).await;
        assert_eq!(said(&saved), "");
        assert_eq!(rows("mailer_contents").await?, before);
        let page = browser.page(&path).await.to_string();
        assert!(
            !page.contains("The invoice") && page.contains("isn't there to be read any more"),
            "{page}"
        );
        browser.presses(&shown, "again", &[]).await.assert_status(422);
        laravel::mail::to("bo@example.test").send(note("The reminder")).await?;
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(rows("mailer_contents").await?, 1);
        let newest = entries().await?.last().expect("an entry").id;
        let page = browser.page(&format!("{LOG}/{newest}/card")).await.to_string();
        assert!(page.contains("The reminder") && page.contains("Send again"), "{page}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_entry_has_a_page_that_says_what_is_kept_and_why_not() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = some_mails(&world).await?;
        let mut browser = Browser::of(&app, &ada).await;
        let entries = entries().await?;
        let mut parts = async |id: i64| -> Value {
            browser.page(&format!("{LOG}/{id}/card")).await["props"]["options"]["sections"][0]["card"]["parts"].clone()
        };
        let invoice = parts(entries[0].id).await;
        assert!(invoice.to_string().contains("bo@example.test"));
        let said = json!({ "part": "lines", "label": "The words of the email", "text": "The invoice" });
        assert!(invoice.as_array().unwrap().contains(&said), "{invoice}");
        assert!(!invoice.to_string().contains("steal"), "{invoice}");
        // Whoever sends it again sends both halves of it.
        let text = json!({
            "part": "lines",
            "label": "The email as plain text, for programs that don't draw it",
            "text": "The text of An invoice.",
        });
        assert!(invoice.as_array().unwrap().contains(&text), "{invoice}");
        assert!(invoice.to_string().contains("How it is drawn can hide"), "{invoice}");

        let refused = parts(entries[1].id).await.to_string();
        assert!(
            refused.contains("Coop: The pigeons refused the mail (feather 5)."),
            "{refused}"
        );
        assert!(!refused.contains("whistle of"), "{refused}");
        let private = parts(entries[3].id).await.to_string();
        assert!(private.contains("This is a private email"), "{private}");
        assert!(!private.contains("123456") && !private.contains("again"), "{private}");

        browser.get(&format!("{LOG}/999999/card")).await.assert_status(404);

        // Written by another version, say.
        let kept = entries[0].id;
        db::table("mailer_contents")
            .filter(col("log_id").eq(kept))
            .update(values! { shown: "{}" })
            .await?;
        let mut browser = Browser::of(&app, &ada).await;
        let page = browser.page(&format!("{LOG}/{kept}/card")).await.to_string();
        assert!(page.contains("bo@example.test"), "{page}");
        assert!(
            page.contains("isn't there to be read any more") && !page.contains("The invoice"),
            "{page}"
        );

        choose(None, None).await?;
        db::table("mailer_connections")
            .filter(col("id").eq(coop))
            .delete()
            .await?;
        assert_eq!(list(&mut browser, LOG).await[1][3], "A deleted connection");

        Ok(())
    })
    .await
}

/// What a mailer of another package reads of a mail.
#[derive(serde::Serialize, serde::Deserialize)]
struct Colour(String);

impl laravel::mail::TransportOption for Colour {
    const NAME: &'static str = "painter.colour";
}

#[laravel::test]
async fn a_logged_mail_is_sent_again_to_the_people_it_went_to() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world)
        .with_services(|app| {
            app.mailer().ignores::<Colour>();
        })
        .create();
    app.scope(async || {
        // The tests of this file write into one log, and none beside this has a ninth person who sends.
        for name in ["Cy", "Dee", "Eve", "Fay", "Gus", "Hal", "Ivy", "Jo"] {
            account(name, "editor").await?;
        }
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        laravel::mail::to("ada@example.test")
            .send(note("A bill").attach(laravel::mail::Attachment::from_bytes("x", "bill.txt")))
            .await?;
        laravel::mail::to("ada@example.test")
            .send(note("A letter").with(Colour("blue".to_owned())))
            .await?;
        world.arrived();
        let mut browser = Browser::of(&app, &ada).await;
        let entries = entries().await?;
        let (letter, copy) = (entries[6].id, entries[6].id + 1);
        let path = |nth: usize| match nth {
            6 => format!("{LOG}/{copy}/card"),
            7 => format!("{LOG}/{letter}/card"),
            _ => format!("{LOG}/{}/card", entries[nth].id),
        };
        let coloured = browser.page(&path(7)).await.to_string();
        assert!(
            coloured.contains("another package gave instructions") && !coloured.contains("Send again"),
            "{coloured}"
        );
        let bill = browser.page(&path(5)).await.to_string();
        assert!(
            bill.contains("bill.txt") && bill.contains("had files with it"),
            "{bill}"
        );
        assert!(!bill.contains("Send again"), "{bill}");
        // What a browser adds to the press counts for nothing.
        let shown = browser.card(&path(0)).await;
        let answer = browser.presses(&shown, "again", &[("to", "eve@example.test")]).await;
        answer.assert_ok();
        assert!(
            answer
                .json()
                .to_string()
                .contains("It was sent again. That has an entry")
        );
        let arrived = world.arrived();
        assert_eq!(
            (arrived.len(), arrived[0].to.as_slice(), arrived[0].cc.as_slice()),
            (
                1,
                &["ada@example.test".to_owned()][..],
                &["bo@example.test".to_owned()][..]
            )
        );
        // Before it goes, and once it has: whoever sends it may leave meanwhile.
        for what in ["an email of the log is sent again", "was sent again"] {
            let lines = logged(what);
            let hers = lines.iter().filter(|line| line.contains(&format!("actor={}", ada.id)));
            assert_eq!(hers.count(), 1, "{lines:?}");
        }

        let mut refused = async |nth: usize| {
            let shown = browser.card(&path(nth)).await;
            let answer = browser.presses(&shown, "again", &[]).await;
            answer.assert_status(422);
            answer.json().to_string()
        };
        assert!(refused(0).await.contains("a moment ago"));
        // The copy that was sent is an entry of its own, and counts with the one it began with.
        assert!(refused(6).await.contains("a moment ago"));
        assert!(refused(5).await.contains("had files with it"));
        assert!(refused(7).await.contains("another package gave instructions"));
        assert!(refused(3).await.contains("wasn't kept"));
        settings(values! { stopped: true }).await?;
        assert!(refused(1).await.contains("reaches nobody now"));
        settings(values! { stopped: false }).await?;
        world.loft("Coop", Mood::Refuses);
        let told = refused(1).await;
        assert!(
            told.contains("It wasn't sent. Coop: The pigeons refused the mail (feather 5)."),
            "{told}"
        );
        assert!(!told.contains("whistle of"), "{told}");

        world.loft("Coop", Mood::Well);
        settings(values! { keeps_log: false }).await?;
        app.travel(1.minutes());
        let answer = browser.presses(&shown, "again", &[]).await;
        answer.assert_ok();
        let said = answer.json().to_string();
        assert!(said.contains("It was sent again.") && !said.contains("entry"), "{said}");

        Ok(())
    })
    .await
}

/// Everything a browser is answered, and every line of the application's log, is without the letter: what it held is the
/// words and what let its reader in, and what is stored is only as good as the key.
#[laravel::test]
async fn the_letter_that_is_kept_is_in_no_answer_and_in_no_line_of_the_log() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        choose(Some(loft("Coop").await?), None).await?;
        settings(values! { keeps_content: true }).await?;
        laravel::mail::to("ada@example.test")
            .send(note("A parcel").html("<p title=\"parcel-unseen\">On its way</p>"))
            .await?;
        let id = entries().await?[0].id;
        let letter: String = db::table("mailer_contents").value("letter").await?.expect("it is kept");
        let mut browser = Browser::of(&app, &ada).await;
        let path = format!("{LOG}/{id}/card");
        let piece = &letter[..40];
        let mut answers = vec![
            browser.page(LOG).await.to_string(),
            browser.page(&path).await.to_string(),
            browser.page(&format!("{LOG}?s=parcel-unseen")).await.to_string(),
        ];
        for search in [piece, "parcel-unseen", "On%20its%20way"] {
            assert_eq!(
                list(&mut browser, &format!("{LOG}?s={search}")).await.len(),
                0,
                "{search}"
            );
        }
        let shown = browser.card(&path).await;
        for _ in 0..2 {
            answers.push(browser.presses(&shown, "again", &[]).await.json().to_string());
        }
        assert_eq!(world.arrived().len(), 2, "it was sent again once");
        answers.extend(logged(""));
        for answer in answers {
            assert!(!answer.contains(piece), "{answer}");
            assert!(
                !answer.contains("parcel-unseen") || answer.contains("s=parcel-unseen"),
                "{answer}"
            );
        }

        Ok(())
    })
    .await
}

/// The key was changed, somebody wrote in the row, or it is something else that was encrypted here.
#[laravel::test]
async fn a_letter_that_cannot_be_opened_is_not_sent_and_says_so() -> laravel::Result<()> {
    const OTHER: &str = "base64:b3RoZXIga2V5IG90aGVyIGtleSBvdGhlciBrZXkgISE=";
    keep_the_log();
    let world = World::default();
    let app = apart(&world, "letters", |app| app).await;
    let (ada, id) = app
        .scope(async || {
            let ada = account("Ada", "administrator").await?;
            choose(Some(loft("Coop").await?), None).await?;
            settings(values! { keeps_content: true }).await?;
            laravel::mail::to(["ada@example.test", "bo@example.test"])
                .send(note("A parcel"))
                .await?;

            Ok::<_, laravel::Error>((ada, entries().await?[0].id))
        })
        .await?;
    let path = format!("{LOG}/{id}/card");
    let key = app.scope(async || laravel::config().app.key.clone().unwrap()).await;
    let other = another(&world, "letters", |app| app.with_env("APP_KEY", OTHER));
    let mut there = Browser::of(&other, &ada).await;
    let page = there.page(&path).await.to_string();
    assert!(page.contains("The text of A parcel."), "{page}");
    world.arrived();
    let shown = there.card(&path).await;
    let answer = there.presses(&shown, "again", &[]).await;
    answer.assert_status(422);
    assert!(
        answer.json().to_string().contains("can't be opened"),
        "{}",
        answer.json()
    );

    app.scope(async || {
        let mut browser = Browser::of(&app, &ada).await;
        let whole: String = db::table("mailer_contents").value("letter").await?.unwrap();
        let turned: String = whole.chars().rev().collect();
        let mut letter: Value = laravel::crypt::decrypt(&whole)?;
        assert_eq!(letter["subject"], "A parcel");
        letter["mail"] = "another".into();
        let strange = laravel::crypt::encrypt(letter)?;
        for (letter, why) in [
            (Some(turned), "can't be opened"),
            (Some(whole[..whole.len() / 2].to_owned()), "can't be opened"),
            (Some(String::new()), "can't be opened"),
            (
                Some(laravel::crypt::encrypt(json!({ "secrets": {} }))?),
                "can't be opened",
            ),
            // Whoever writes in the database lays another mail's letter beside this one's words.
            (Some(strange), "can't be opened"),
            (None, "wasn't kept"),
        ] {
            db::table("mailer_contents").update(values! { letter: letter }).await?;
            let page = browser.page(&path).await.to_string();
            assert!(page.contains("The text of A parcel."), "{page}");
            let answer = browser.presses(&shown, "again", &[]).await;
            answer.assert_status(422);
            assert!(answer.json().to_string().contains(why), "{}", answer.json());
        }
        assert_eq!(world.arrived().len(), 0);
        assert_eq!(
            (
                rows("mailer_log").await?,
                logged("letter that was kept of an email").len()
            ),
            (1, 6)
        );

        // None of these counts as sent, so the right one goes at once.
        db::table("mailer_contents")
            .update(values! { letter: Some(whole) })
            .await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    let later = another(&world, "letters", |app| {
        app.with_env("APP_KEY", OTHER).with_env("APP_PREVIOUS_KEYS", &key)
    });
    let mut browser = Browser::of(&later, &ada).await;
    browser.presses(&shown, "again", &[]).await.assert_ok();
    assert_eq!(world.arrived()[0].to, ["ada@example.test", "bo@example.test"]);

    Ok(())
}

#[laravel::test]
async fn entries_are_deleted_one_by_one_and_all_at_once() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        let mut browser = Browser::of(&app, &ada).await;
        let ids: Vec<i64> = entries().await?.iter().map(|entry| entry.id).collect();
        let deleted = browser.bulk(LOG, "delete", &ids[..1]).await;
        assert_eq!(deleted.notice(), "1 email deleted from the log.");
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (4, 3));
        let entry = browser.card(&format!("{LOG}/{}/card", ids[1])).await;
        let answer = browser.presses(&entry, "delete", &[]).await;
        assert_eq!(answer.json(), json!({ "leave": LOG }));
        assert_eq!(answer.notice(), "1 email deleted from the log.");
        assert_eq!(rows("mailer_log").await?, 3);

        // A button somewhere else than on its own page, and one there isn't.
        let entry = browser.card(&format!("{LOG}/{}/card", ids[2])).await;
        let all = browser.card(LOG).await;
        for (shown, action) in [(&all, "again"), (&all, "delete"), (&all, "test"), (&entry, "test")] {
            browser.presses(shown, action, &[]).await.assert_status(404);
        }
        let mut typed = Browser::of(&app, &ada).await.with_password(PASSWORD);
        typed.presses(&entry, "clear", &[]).await.assert_status(404);
        assert_eq!(list(&mut browser, LOG).await.len(), 3);

        // All of it takes the password, however lately it was typed.
        let answer = browser.presses(&all, "clear", &[]).await;
        assert!(answer.asks_password().is_some(), "{}", answer.text());
        assert_eq!(list(&mut browser, LOG).await.len(), 3);
        let answer = typed.presses(&all, "clear", &[]).await;
        answer.assert_ok();
        assert_eq!(answer.notice(), "Every email was deleted from the log.");
        assert!(list(&mut browser, LOG).await.is_empty());
        browser.get(&format!("{LOG}/{}/card", ids[2])).await.assert_status(404);
        until(async || rows("mailer_log").await.is_ok_and(|left| left == 0)).await;
        assert_eq!(rows("mailer_contents").await?, 0);
        for line in [
            "entries were deleted from the email log",
            "the whole email log was deleted",
        ] {
            let lines = logged(line);
            assert!(
                lines.iter().any(|line| line.contains(&format!("actor={}", ada.id))),
                "{lines:?}"
            );
        }

        Ok(())
    })
    .await
}

/// "Delete all" answers at once and the rows go afterwards. Until they are gone nobody meets them.
#[laravel::test]
async fn what_was_deleted_is_gone_for_everybody_before_its_rows_are() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        some_mails(&world).await?;
        let ids: Vec<i64> = entries().await?.iter().map(|entry| entry.id).collect();
        let mut browser = Browser::of(&app, &ada).await;
        let entry = browser.card(&format!("{LOG}/{}/card", ids[0])).await;
        settings(values! { cleared_to: ids[3] }).await?;

        assert_eq!(browser.page(LOG).await["props"]["shown"]["total"], 1);
        assert_eq!(list(&mut browser, LOG).await[0][0], "A greeting");
        assert!(list(&mut browser, &format!("{LOG}?s=invoice")).await.is_empty());
        assert!(list(&mut browser, &format!("{LOG}?view=sent")).await.is_empty());
        browser.get(&format!("{LOG}/{}/card", ids[0])).await.assert_status(404);
        browser.presses(&entry, "again", &[]).await.assert_status(404);
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

/// Each limit is one person's: what one uses up is nobody else's. That a role taken while a request
/// arrives stops it is a round of `tests/races.py`.
#[laravel::test]
async fn sixty_emails_an_hour_are_sent_again_by_one_person() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let bo = account("Bo", "administrator").await?;
        some_mails(&world).await?;
        let entry = entries().await?[0].id;
        let path = format!("{LOG}/{entry}/card");
        for _ in 0..60 {
            db::table("mailer_presses")
                .insert(values! { user_id: ada.id, what: "again", created_at: laravel::now().timestamp() })
                .await?;
        }
        let mut hers = Browser::of(&app, &ada).await;
        let shown = hers.card(&path).await;
        let answer = hers.presses(&shown, "again", &[]).await;
        answer.assert_status(422);
        assert!(
            answer
                .json()
                .to_string()
                .contains("You sent 60 emails again in the last hour, or")
        );
        assert_eq!(world.arrived().len(), 0);
        Browser::of(&app, &bo)
            .await
            .presses(&shown, "again", &[])
            .await
            .assert_ok();
        assert_eq!(world.arrived().len(), 1);
        app.travel(61.minutes());
        let mut later = Browser::of(&app, &ada).await;
        later.presses(&shown, "again", &[]).await.assert_ok();
        assert_eq!(world.arrived().len(), 1);

        Ok(())
    })
    .await
}

/// Whoever manages users can make themselves as many accounts as they like, with a limit each.
#[laravel::test]
async fn one_address_gets_twenty_test_emails_an_hour_whoever_sends_them() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let path = edit(loft("Coop").await?);
        for (name, sent) in [("Ada", 12), ("Bo", 8)] {
            let account = account(name, "administrator").await?;
            let mut browser = Browser::of(&app, &account).await;
            let shown = browser.card(&path).await;
            for _ in 0..sent {
                let answer = browser.presses(&shown, "test", &[("to", "eve@example.test")]).await;
                answer.assert_ok();
            }
        }
        assert_eq!(world.arrived().len(), 20);
        let cy = account("Cy", "administrator").await?;
        let mut browser = Browser::of(&app, &cy).await;
        let shown = browser.card(&path).await;
        let answer = browser.presses(&shown, "test", &[("to", "Eve@Example.test")]).await;
        answer.assert_status(422);
        assert!(answer.text().contains("this address got as many"), "{}", answer.text());
        let answer = browser.presses(&shown, "test", &[("to", "dee@example.test")]).await;
        answer.assert_ok();
        assert_eq!(world.arrived().len(), 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn one_person_deletes_from_the_log_sixty_times_an_hour() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        role_with("postman", &[MANAGE_MAIL, READ_MAIL_LOG]).await?;
        let eve = account("Eve", "postman").await?;
        some_mails(&world).await?;
        let mut browser = Browser::of(&app, &eve).await;
        let id = entries().await?[0].id;
        let deleted = browser.bulk(LOG, "delete", &[id]).await;
        assert_eq!(deleted.notice(), "1 email deleted from the log.");
        for number in 0..59 {
            browser.bulk(LOG, "delete", &[number + 1000]).await;
        }
        let refused = browser.bulk(LOG, "delete", &[id + 1]).await;
        assert!(refused.notice().contains("60 times in the last hour"));
        assert_eq!(rows("mailer_log").await?, 4);
        // By every way there is: one entry from its own page, and all of them at once.
        let entry = browser.card(&format!("{LOG}/{}/card", id + 1)).await;
        let answer = browser.presses(&entry, "delete", &[]).await;
        assert_eq!(answer.json(), json!({ "leave": LOG }));
        assert!(answer.notice().contains("60 times in the last hour"));
        let all = browser.card(LOG).await;
        browser = browser.with_password(PASSWORD);
        let answer = browser.presses(&all, "clear", &[]).await;
        answer.assert_status(422);
        assert!(
            answer.json().to_string().contains("60 times in the last hour"),
            "{}",
            answer.text()
        );
        assert_eq!((rows("mailer_log").await?, list(&mut browser, LOG).await.len()), (4, 4));

        Ok(())
    })
    .await
}

// ── The menu, and a site that doesn't use it ────────────────────────────────────────────────────

#[laravel::test]
async fn everything_stands_under_one_item_of_the_menu() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let mut browser = Browser::of(&app, &ada).await;
        let menu = browser.page("/admin").await["props"]["admin"]["menu"].clone();
        let of_ours: Vec<(&str, &str, Option<&str>)> = menu
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["path"].as_str().unwrap().contains("email"))
            .map(|item| {
                (
                    item["label"].as_str().unwrap(),
                    item["path"].as_str().unwrap(),
                    item["under"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            of_ours,
            [
                ("Email", "email-connections", None),
                ("Connections", "email-connections", Some("email-connections")),
                ("Email Log", "email-log", Some("email-connections")),
                ("Settings", "settings/email", Some("email-connections")),
            ]
        );
        // What the screens say while nothing is set up.
        let page = browser.page(CONNECTIONS).await.to_string();
        assert!(
            page.contains("email goes the way it went before, through this site's own mailer “own”"),
            "{page}"
        );

        Ok(())
    })
    .await
}

/// Whoever presses is asked once more who they are, right before the mail goes: their role may have been taken from
/// them while the request was under way.
#[laravel::test]
async fn who_lost_their_role_while_they_pressed_sends_no_test_email() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "second_look", |builder| builder).await;
    app.scope(async || {
        let (ada, _bo) = (
            account("Ada", "administrator").await?,
            account("Bo", "administrator").await?,
        );
        let path = edit(loft("Coop").await?);
        let looked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&looked);
        db::listen(move |query| {
            if query.sql.contains("mailer_connections") {
                seen.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        // Where the request is the quicker of the two the mail goes, and rightly: then once more.
        for _ in 0..12 {
            ada.sync_roles(["administrator"]).await?;
            let mut browser = Browser::of(&app, &ada).await;
            let shown = browser.card(&path).await;
            looked.store(false, std::sync::atomic::Ordering::Release);
            let answer = {
                let to_ada = [("to", "ada@example.test")];
                let mut press = std::pin::pin!(browser.presses(&shown, "test", &to_ada));
                while !looked.load(std::sync::atomic::Ordering::Acquire) {
                    assert!(
                        futures_util::poll!(&mut press).is_pending(),
                        "it ended before it was looked at"
                    );
                    tokio::time::sleep(std::time::Duration::from_micros(200)).await;
                }
                // By now the admin let the request in, and the connection was read for it.
                db::table("model_has_roles")
                    .filter(col("model_id").eq(ada.id))
                    .delete()
                    .await?;
                press.await
            };
            if world.asked() == 0 {
                answer.assert_status(403);
                return Ok(());
            }
        }

        panic!("twelve times the mail went after its sender lost the role");
    })
    .await
}
