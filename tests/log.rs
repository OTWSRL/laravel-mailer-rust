//! What the email log keeps of a mail, what it never keeps, and how its entries end.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::*;
use laravel::auth::{Passwords, ResetPasswordEmail, VerificationEmail};
use laravel::db::{self, col, values};
use laravel::foundation::ApplicationBuilder;
use laravel::mail::{self, Attachment, Message, SentMessage};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use otwdesign_admin::mail::Private;
use otwdesign_mailer::{Failure, Letter, Settings};
use serde_json::{Value, json};

/// The loft Coop as the main connection.
async fn coop() -> laravel::Result<i64> {
    let coop = loft("Coop").await?;
    choose(Some(coop), None).await?;

    Ok(coop)
}

#[laravel::test]
async fn an_entry_says_who_was_sent_what_and_whether_it_went() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = coop().await?;
        mail::to(("Ada@Example.test", "Ada"))
            .cc("Bo@example.test")
            .bcc("cy@example.test")
            .send(note("Hello\u{202e}  there"))
            .await?;
        world.loft("Coop", Mood::Refuses);
        let _ = send("Refused").await;
        world.loft("Coop", Mood::Unsure);
        let _ = send("Unsure").await;
        settings(values! { stopped: true }).await?;
        send("Stopped").await?;

        let entries = entries().await?;
        let one = &entries[0];
        assert_eq!(
            (one.status.as_str(), one.tries, one.connection_id),
            ("sent", 1, Some(coop))
        );
        assert_eq!(one.to_address, "ada@example.test");
        assert_eq!(one.others.as_deref(), Some("› bo@example.test\n‹ cy@example.test\n"));
        assert_eq!(
            one.subject.as_deref(),
            Some("Hello there"),
            "in one line of plain letters"
        );
        assert_eq!(
            (one.more, one.content.as_str(), one.problem.as_deref()),
            (0, "off", None)
        );
        assert_eq!(one.service_id, Some(format!("pigeon-{}", one.mail)));
        assert_eq!(rows("mailer_contents").await?, 0, "nobody asked for it");

        let ends: Vec<(&str, Option<&str>)> = entries[1..]
            .iter()
            .map(|one| (one.status.as_str(), one.problem.as_deref()))
            .collect();
        assert_eq!(
            ends,
            [
                ("failed", Some("Coop: The pigeons refused the mail (feather 5).")),
                ("unsure", Some("Coop: The pigeon didn't come back.")),
                ("stopped", None),
            ],
            "in the service's own number and our words"
        );

        // A mail the backup took says why the main connection didn't.
        settings(values! { stopped: false }).await?;
        let backup = loft("Backup").await?;
        choose(Some(coop), Some(backup)).await?;
        world.loft("Coop", Mood::Later);
        send("Backup").await?;
        let last = common::entries().await?.pop().unwrap();
        assert_eq!((last.status.as_str(), last.connection_id), ("sent", Some(backup)));
        assert_eq!(last.problem.as_deref(), Some("Coop: The pigeons are asleep."));

        // Switched off, nothing is written.
        settings(values! { keeps_log: false }).await?;
        send("Unseen").await?;
        assert_eq!(rows("mailer_log").await?, 5);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_private_mail_leaves_who_and_when_and_no_word_of_it() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        for mood in [Mood::Well, Mood::Refuses] {
            world.loft("Coop", mood);
            let _ = mail::to("ada@example.test")
                .send(note("Your code is 482913").with(Private))
                .await;
        }
        for one in entries().await? {
            assert_eq!((one.subject.as_deref(), one.content.as_str()), (None, "private"));
            assert_eq!(one.to_address, "ada@example.test");
            assert!(!format!("{one:?}").contains("482913"), "{one:?}");
        }
        assert_eq!(rows("mailer_contents").await?, 0);

        Ok(())
    })
    .await
}

/// The framework's own layout is what most mails of a site are written in. It has to count as plain,
/// or keeping what mails say would keep next to nothing.
#[laravel::test]
async fn a_code_that_nobody_marked_is_left_out_of_the_subject() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        send("123456 is your code, and your order is 10245").await?;

        assert_eq!(
            entries().await?[0].subject.as_deref(),
            Some("… is your code, and your order is 10245")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_ordinary_mail_in_the_frameworks_own_layout_is_kept() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        mail::to("ada@example.test")
            .send(
                Message::new()
                    .subject("Order 10245")
                    .view(laravel::view::view("laravel::mail.message", ())),
            )
            .await?;
        mail::to("ada@example.test")
            .send(note("Autumn").html(
                "<h1>Autumn</h1><h2 class=\"a\">Books</h2><p style=\"color:#a03000\">Twelve<br/>new <b>books</b>.</p>\
                 <img src=\"https://pictures.example.test/autumn.png\"/>",
            ))
            .await?;
        let content: Vec<String> = entries().await?.into_iter().map(|entry| entry.content).collect();
        assert_eq!(content, ["kept", "kept"]);

        Ok(())
    })
    .await
}

/// What is kept of the mail of the entry `id`: what the log shows, the letter, and what they weigh.
async fn kept(id: i64) -> laravel::Result<(Value, Option<String>, i64)> {
    let (shown, letter, weight): (String, Option<String>, i64) = db::table("mailer_contents")
        .filter(col("log_id").eq(id))
        .select(["shown", "letter", "weight"])
        .first()
        .await?
        .expect("it is kept");
    let stored = shown.len() + letter.as_ref().map_or(0, String::len);
    assert_eq!(usize::try_from(weight).ok(), Some(stored), "it weighs what is stored");

    Ok((serde_json::from_str(&shown)?, letter, weight))
}

/// Whoever reads the database, a copy of it or the log has the words, and nothing else of the letter.
#[laravel::test]
async fn what_a_mail_said_is_kept_once_somebody_switched_it_on() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        let page = "<style>p { color: red }</style><p title=\"unseen\">On its\0 <b>way</b></p>";
        mail::to(("ada@example.test", "Lovelace"))
            .send(note("Order 10245").html(page).header("X-Shop", "autumn"))
            .await?;
        mail::to("ada@example.test")
            .send(note("Bill").attach(Attachment::from_bytes("x", "bill.txt")))
            .await?;
        mail::to("ada@example.test")
            .send(note("Pictures").html("<img src=\"https://example.test/a.png\">"))
            .await?;
        let ids: Vec<i64> = entries().await?.iter().map(|entry| entry.id).collect();
        assert!(entries().await?.iter().all(|entry| entry.content == "kept"));

        let (shown, letter, _) = kept(ids[0]).await?;
        assert_eq!(
            shown,
            json!({
                "from": "The site <site@example.test>",
                "files": [],
                "words": "On its way",
                "is_page": true,
                "text": "The text of Order 10245.",
                "lacks": null,
            })
        );
        let letter = letter.expect("it can be sent again");
        // Three letters alone would be in one of four hundred letters by chance: it is encrypted.
        for piece in ["<b>way", "unseen", "ada@", "Lovelace", "Order", "autumn"] {
            assert!(
                !letter.contains(piece) && !letter.contains(&STANDARD.encode(piece)),
                "{piece}"
            );
        }
        let opened: Value = laravel::crypt::decrypt(&letter)?;
        assert_eq!(
            (&opened["html"], &opened["to"][0]["name"]),
            (&json!(page), &json!("Lovelace"))
        );

        let (shown, letter, _) = kept(ids[1]).await?;
        assert_eq!(
            (&shown["files"], &shown["words"], &shown["is_page"], &shown["text"]),
            (
                &json!(["bill.txt"]),
                &json!("The text of Bill."),
                &json!(false),
                &json!(null)
            )
        );
        assert_eq!(letter, None, "nobody sends it again without its file");
        assert_eq!(kept(ids[2]).await?.0["words"], "The text of Pictures.");

        // Two halves that say the same.
        mail::to("ada@example.test")
            .send(note("Twice").html("<h1>The text</h1>\n<b>of</b> Twice."))
            .await?;
        let twice = entries().await?.last().expect("an entry").id;
        assert_eq!(kept(twice).await?.0["text"], json!(null));
        db::table("mailer_contents")
            .filter(col("log_id").eq(twice))
            .delete()
            .await?;
        db::table("mailer_log").filter(col("id").eq(twice)).delete().await?;

        // Too large, whatever is in it, and to too many.
        let way_in = "<a href=\"https://example.test/in/k3j9x2q7zw\">In</a>";
        mail::to("ada@example.test")
            .send(note("Large").html(format!("{way_in}{}", "a ".repeat(100_000))))
            .await?;
        let many: Vec<String> = (0..120).map(|nth| format!("a{nth}@example.test")).collect();
        mail::to(many).send(note("Many")).await?;
        // It is over once it is encrypted.
        mail::to("ada@example.test")
            .send(note("Large enough").html("a ".repeat(40_000)))
            .await?;
        let entries = entries().await?;
        let content: Vec<&str> = entries[3..].iter().map(|entry| entry.content.as_str()).collect();
        assert_eq!(content, ["large", "many", "large"]);
        assert_eq!(entries[4].more, 20);
        assert_eq!(entries[4].others.as_ref().unwrap().lines().count(), 99);
        assert_eq!(rows("mailer_contents").await?, 3);

        Ok(())
    })
    .await
}

#[laravel::auth::page(reset_password)]
async fn choose_password() -> &'static str {
    "reset"
}

async fn verify() -> &'static str {
    "verify"
}

async fn forgot(passwords: Passwords<Account>) -> laravel::Result<&'static str> {
    passwords.send_reset_link("ada@example.test").await?;

    Ok("sent")
}

/// What the framework sends to an address that isn't verified, with the link it makes for it.
async fn unverified() -> laravel::Result<&'static str> {
    let hash = "3f786850e387550fdab836ed7e6dc881de23001b";
    let url = laravel::url::temporary_signed_route(verify, 60.minutes(), [("id", "7"), ("hash", hash)])?;
    mail::to("ada@example.test").send(VerificationEmail { url }).await?;

    Ok("sent")
}

/// The framework's own mails carry no mark, and each lets its reader in.
#[laravel::test]
async fn the_frameworks_own_links_are_not_kept_in_any_form_they_can_have() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world)
        .with_env("CACHE_STORE", "memory")
        .with_auth(|auth, _| {
            auth.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_routing(|routing, _| {
            routing.web(|routes| {
                routes.post("/forgot", forgot);
                routes.post("/unverified", unverified);
                routes.get("/reset-password/{token}", choose_password);
                routes.get("/verify-email/{id}/{hash}", verify);
            });
        })
        .create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        account("Ada", "").await
    })
    .await?;
    app.post("/forgot").await.assert_ok();
    app.post("/unverified").await.assert_ok();

    app.scope(async || {
        let arrived = world.arrived();
        assert_eq!(arrived.len(), 2, "both went out");
        assert!(arrived[0].html.contains("/reset-password/") && arrived[1].html.contains("signature="));

        // The link where an application puts it itself: another path, a query, a fragment, a
        // page of another host, without a scheme.
        let token = "dBjftJeZ4CVPmB92K27uhbUJU1p1rwW1gFWFOEjXk8c";
        for url in [
            format!("https://app.example.test/reset-password/{token}?email=ada%40example.test"),
            format!("https://app.example.test/#/reset/{token}"),
            format!("https://app.example.test/?reset={token}"),
            format!("app://reset?token={token}"),
            format!("/reset-password/{token}"),
            format!("app.example.test/r/{token}"),
        ] {
            mail::to("ada@example.test")
                .send(ResetPasswordEmail {
                    url,
                    token: token.to_owned(),
                })
                .await?;
        }
        // In what a mail carries that nobody reads: a header and a tag.
        mail::to("ada@example.test")
            .send(note("Hello").header("X-Way", "https://s.example/x7Kq"))
            .await?;
        mail::to("ada@example.test")
            .send(note("Hello").tag("way", "k3J9x2Q7mZ4vT8pL"))
            .await?;
        // With letters between that nobody sees; and dots for a camera in the half that programs show who draw none.
        let hidden = "k3j9x2q7zw".split("").collect::<Vec<_>>().join("\u{200b}");
        mail::to("ada@example.test")
            .send(note("Hello").text(format!("Open https://app.example.test/in/{hidden} now")))
            .await?;
        mail::to("ada@example.test")
            .send(
                Message::new()
                    .subject("Hello")
                    .html("<p>Point your camera at the square.</p>")
                    .text("█▀▄ \n".repeat(40)),
            )
            .await?;
        // Where a link leads, which the log doesn't show; an address that a program wrote in pieces, or as several links;
        // and dots for a camera.
        for page in [
            "<a>https://app.example.test/in/</a><a>k3j9</a><a>x2q7</a>".to_owned(),
            "<a href=\"https://app.example.test/in/k3j9x2q7\">Enter</a>".to_owned(),
            "<p>Open https://app.example.test/in/<!-- -->k3j9x2q7<!-- --> now</p>".to_owned(),
            format!("<pre>{}</pre>", "█▀▄ \n".repeat(40)),
        ] {
            mail::to("ada@example.test")
                .send(Message::new().subject("Hello").html(page))
                .await?;
        }
        // And in a subject.
        mail::to("ada@example.test")
            .send(note("https://s.example/x7Kq"))
            .await?;

        let entries = entries().await?;
        assert_eq!(entries.len(), 17);
        for one in &entries {
            assert_eq!(one.content, "link", "{one:?}");
        }
        assert!(entries[0].subject.is_some() && entries[16].subject.is_none());
        assert_eq!(rows("mailer_contents").await?, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_mail_the_queue_tries_again_has_one_entry() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        coop().await?;
        world.loft("Coop", Mood::Later);
        mail::to("ada@example.test").queue(note("Later")).await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    let first = app.scope(async || entries().await).await?;
    assert_eq!(
        (first.len(), first[0].status.as_str(), first[0].tries),
        (1, "failed", 1)
    );

    app.travel(11.seconds());
    world.loft("Coop", Mood::Well);
    app.command("queue:work --stop-when-empty").await;
    let then = app.scope(async || entries().await).await?;
    assert_eq!((then.len(), then[0].status.as_str(), then[0].tries), (1, "sent", 2));
    assert_eq!(then[0].problem, None);

    Ok(())
}

#[laravel::test]
async fn what_went_out_stays_sent_whatever_a_later_try_says() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        coop().await?;
        world.loft("Coop", Mood::Later);
        mail::to("ada@example.test").queue(note("Twice")).await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    // The first try went out after all, and the worker ended before it could say so to the queue.
    app.scope(async || db::table("mailer_log").update(values! { status: "sent" }).await)
        .await?;
    app.travel(11.seconds());
    app.command("queue:work --stop-when-empty").await;
    let then = app.scope(async || entries().await).await?;
    assert_eq!((then[0].status.as_str(), then[0].tries), ("sent", 2));

    Ok(())
}

/// Whoever reads "Failed" sends it again, and the person may have it already.
#[laravel::test]
async fn a_mail_that_may_have_gone_is_called_so_whatever_a_later_try_says() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        coop().await?;
        world.loft("Coop", Mood::Unsure);
        mail::to("ada@example.test").queue(note("Twice")).await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    let first = app.scope(async || entries().await).await?.remove(0);
    assert_eq!((first.status.as_str(), first.tries), ("unsure", 1));
    for (mood, status, tries) in [(Mood::Later, "unsure", 2), (Mood::Well, "sent", 3)] {
        app.travel(120.seconds());
        world.loft("Coop", mood);
        app.command("queue:work --stop-when-empty").await;
        let then = app.scope(async || entries().await).await?.remove(0);
        assert_eq!((then.status.as_str(), then.tries), (status, tries));
        assert_eq!(then.problem.is_some(), status == "unsure");
        if status == "unsure" {
            assert_eq!(then.problem, first.problem, "the reason is the one of that try");
        }
    }

    Ok(())
}

#[laravel::test]
async fn a_log_that_cannot_be_written_fails_no_mail() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        db::default_connection()?.schema().drop("mailer_log").await?;
        send("One").await?;
        assert_eq!(world.brought_by(), ["Coop"]);
        // The database's own words quote what it was given, or the statement. They are said nowhere.
        let lines = logged("couldn't be written into the email log");
        assert_eq!(lines.len(), 1, "{lines:?}");
        for said in ["mailer_log", "example.test", "insert"] {
            assert!(!lines[0].to_lowercase().contains(said), "{lines:?}");
        }
        if ["mysql", "mariadb"].contains(&database().0.as_str()) {
            left_out("the part inside a transaction: a table that goes ends the test's own there");
            return Ok(());
        }
        // Nor does it take the caller's work with it.
        db::transaction(async |_| {
            send("Two").await?;
            db::table("mailer_presses")
                .insert(values! { user_id: 1, what: "x", created_at: laravel::now().timestamp() })
                .await?;
            Ok(())
        })
        .await?;
        assert_eq!((world.brought_by().len(), rows("mailer_presses").await?), (1, 1));

        Ok(())
    })
    .await
}

/// `count` entries, of which the first is `days` old and each one after it as old or younger.
async fn aged(count: i64, days: i64, content: bool) -> laravel::Result<()> {
    let at = laravel::now().timestamp() - (days * 24).hours();
    for nth in 0..count {
        let id = entry_of(&format!("old-{days}-{nth}"), at).await?;
        if content {
            db::table("mailer_contents")
                .insert(values! { log_id: id, shown: "{}", letter: "x" })
                .await?;
        }
    }

    Ok(())
}

/// The entry of a mail that was sent `at` that time.
async fn entry_of(mail: &str, at: Timestamp) -> laravel::Result<i64> {
    db::table("mailer_log")
        .insert_get_id(
            values! {
                mail: mail,
                status: "sent",
                to_address: "ada@example.test",
                content: "kept",
                created_at: at,
                updated_at: at,
            },
            "id",
        )
        .await
}

#[laravel::test]
async fn old_entries_end_with_what_their_mails_said() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        settings(values! { keeps_content: true, days: 7 }).await?;
        aged(3, 8, true).await?;
        aged(2, 6, true).await
    })
    .await?;
    let ran = app.command("mailer:clean").await;
    ran.assert_successful();
    ran.assert_error_output_contains("Deleted 3 entries");
    app.scope(async || {
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (2, 2));
        // Switched off, what is kept goes and the entries stay.
        settings(values! { keeps_content: false }).await
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    app.scope(async || {
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (2, 0));

        Ok(())
    })
    .await
}

/// A newsletter is many mails in one second, and a database that is asked for the newest entry may name any of them:
/// PostgreSQL names the first, once it was written again.
#[laravel::test]
async fn old_entries_of_one_second_end_together() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        settings(values! { days: 7 }).await?;
        aged(100, 8, false).await?;
        aged(1, 6, false).await?;
        let tried_again = db::table("mailer_log").filter(col("mail").eq("old-8-0"));
        tried_again
            .update(values! { status: "failed", tries: 2 })
            .await
            .map(drop)
    })
    .await?;
    let ran = app.command("mailer:clean").await;
    ran.assert_successful();
    ran.assert_error_output_contains("Deleted 100 entries");
    app.scope(async || {
        assert_eq!(mails().await?, ["old-6-0"]);

        Ok(())
    })
    .await
}

/// An entry has the time at which it began to wait for the database, which may take a minute, by the clock of the copy that
/// wrote it. So one can have a higher number than younger ones.
#[laravel::test]
async fn an_old_entry_that_was_written_late_ends_with_those_before_it() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        settings(values! { days: 7 }).await?;
        let old = laravel::now().timestamp() - (8 * 24).hours();
        // A mail in each second of the minute, and in a second of them more than one.
        for nth in 0..66 {
            entry_of(&format!("in-time-{nth}"), old + nth.seconds()).await?;
        }
        entry_of("in-time-too", old + 65.seconds()).await?;
        entry_of("late", old).await?;
        entry_of("young", laravel::now().timestamp() - (6 * 24).hours())
            .await
            .map(drop)
    })
    .await?;
    let ran = app.command("mailer:clean").await;
    ran.assert_successful();
    ran.assert_error_output_contains("Deleted 68 entries");
    app.scope(async || {
        assert_eq!(mails().await?, ["young"]);

        Ok(())
    })
    .await
}

/// The mails that have an entry.
async fn mails() -> laravel::Result<Vec<String>> {
    db::table("mailer_log").order_by("id").pluck("mail").await
}

/// The clean-up does other things beside. One of them that fails is said, and keeps nothing that has to go.
#[laravel::test]
async fn old_entries_end_also_when_nobody_can_say_who_manages_users() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "no_roles", |builder| builder).await;
    app.scope(async || {
        account("Ada", "administrator").await?;
        settings(values! { days: 7 }).await?;
        aged(3, 8, false).await?;
        db::default_connection()?.schema().drop("model_has_roles").await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("mailer:clean").await.assert_failed();
    app.scope(async || {
        assert_eq!(rows("mailer_log").await?, 0);

        Ok(())
    })
    .await
}

/// By chance and not by the entry's number: two masters give each other's numbers a wide berth, and
/// none of these ends in two noughts.
#[laravel::test]
async fn a_site_without_a_scheduler_is_cleaned_with_one_mail_in_a_hundred() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        aged(1, 40, true).await?;
        for _ in 0..3_000 {
            send("One of many").await?;
            let last = entry_ids().await?.pop().unwrap();
            assert_ne!(last % 100, 0);
            if last % 2 == 1 {
                skip_a_number().await?;
            }
            if rows("mailer_contents").await? == 0 {
                return Ok(());
            }
        }
        panic!("three thousand mails, and the old entry is still there");
    })
    .await
}

async fn entry_ids() -> laravel::Result<Vec<i64>> {
    db::table("mailer_log")
        .order_by(col("id").desc())
        .limit(1)
        .pluck("id")
        .await
}

/// Uses one number up, so that the next mail gets an odd one again.
async fn skip_a_number() -> laravel::Result<()> {
    let at = laravel::now().timestamp();
    db::table("mailer_log")
        .insert(values! {
            mail: laravel::str::uuid7().to_string(),
            status: "sent",
            to_address: "bo@example.test",
            content: "off",
            created_at: at,
            updated_at: at,
        })
        .await?;

    Ok(())
}

/// Whoever switched the keeping off is told that what was kept is deleted, and so is what a mail on
/// its way said: its text is written after their clean-up is over.
#[laravel::test]
async fn nothing_is_kept_of_a_mail_that_was_on_its_way_when_the_keeping_ended() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        world.state().meanwhile = Some(Box::new(|| {
            Box::pin(async {
                settings(values! { keeps_content: false }).await?;
                Ok::<_, laravel::Error>(())
            })
        }));
        send("On its way").await?;
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (1, 0));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn what_is_kept_has_a_bound_and_the_oldest_goes_first() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAILER_CONTENTS_MB", "1").create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        for nth in 0..8 {
            mail::to("ada@example.test")
                .send(note(&format!("Letter {nth}")).html("a ".repeat(34_000)))
                .await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    app.scope(async || {
        let kept: Vec<i64> = db::table("mailer_contents")
            .order_by(col("log_id").asc())
            .pluck("log_id")
            .await?;
        let all: Vec<i64> = entries().await?.iter().map(|entry| entry.id).collect();
        assert_eq!(all.len(), 8, "the entries stay");
        assert_eq!(
            kept,
            all[3..],
            "five of 190 kB as they are stored fit into one megabyte, the newest"
        );

        Ok(())
    })
    .await
}

/// What some mails said, each with its entry's id and its weight.
async fn weighed(letters: &[(i64, i64)]) -> laravel::Result<()> {
    for some in letters.chunks(200) {
        let rows = some
            .iter()
            .map(|(id, weight)| values! { log_id: *id, shown: "{}", weight: *weight });
        db::table("mailer_contents").insert(rows.collect::<Vec<_>>()).await?;
    }

    Ok(())
}

/// The entries of which it is still kept what their mails said.
async fn still_kept() -> laravel::Result<Vec<i64>> {
    db::table("mailer_contents")
        .use_write_connection()
        .order_by(col("log_id").asc())
        .pluck("log_id")
        .await
}

#[laravel::test]
async fn the_newest_that_fit_stay_and_no_other() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAILER_CONTENTS_MB", "1").create();
    app.scope(async || settings(values! { keeps_content: true }).await)
        .await?;
    let light = |ids: std::ops::Range<i64>| ids.map(|nth| (nth * 3, 1_000)).collect::<Vec<_>>();
    // What it is, what is kept, and how many of the newest stay.
    let cases = [
        ("nothing", vec![], 0),
        (
            "exactly the bound",
            vec![(1, 250_000), (2, 250_000), (3, 250_000), (4, 250_000)],
            4,
        ),
        ("a byte over", vec![(1, 1), (2, 500_000), (3, 500_000)], 2),
        (
            "a byte over, in a large one",
            vec![(1, 500_001), (2, 250_000), (3, 250_000)],
            2,
        ),
        ("the newest alone is the bound", vec![(1, 5), (2, 1_000_000)], 1),
        ("the newest alone is over it", vec![(1, 5), (2, 5), (3, 1_000_001)], 0),
        (
            "an older one alone is over it",
            vec![(1, 5), (2, 1_000_001), (3, 500_000), (4, 500_000)],
            2,
        ),
        (
            "some weigh nothing",
            vec![(1, 1), (2, 0), (3, 500_000), (4, 0), (5, 500_000), (6, 0)],
            5,
        ),
        (
            "ids that are gone",
            vec![
                (3, 400_000),
                (5_000, 400_000),
                (70_000, 400_000),
                (8_000_000_000_000, 400_000),
            ],
            2,
        ),
        ("many", light(1..1_501), 1_000),
        (
            "the oldest weighs nothing",
            vec![(1, 0), (2, 1), (3, 0), (4, 1_000_000)],
            2,
        ),
    ];
    for (what, letters, stay) in cases {
        app.scope(async || weighed(&letters).await).await?;
        app.command("mailer:clean").await.assert_successful();
        app.scope(async || {
            let newest: Vec<i64> = letters[letters.len() - stay..].iter().map(|(id, _)| *id).collect();
            assert_eq!(still_kept().await?, newest, "{what}");

            db::table("mailer_contents").delete().await.map(drop)
        })
        .await?;
    }

    Ok(())
}

/// Does all of `work`, that of another copy of the application, while this one stands still.
fn meanwhile(work: impl AsyncFnOnce() -> laravel::Result<()> + Send + 'static) {
    let whole = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(work()).unwrap();
    });
    whole.join().unwrap();
}

/// Each copy of the application cleans up by itself, at the same time every night, and behind a mail now and then. Whatever
/// the one has weighed, the other may delete before the first does. Here the other goes through from its beginning to its end
/// before each statement in turn that the one has about what mails said.
#[laravel::test]
async fn two_clean_ups_at_once_leave_all_that_fits() -> laravel::Result<()> {
    let world = World::default();
    let build = |site: ApplicationBuilder| site.with_env("MAILER_CONTENTS_MB", "1");
    let app = apart(&world, "twice", build).await;
    let before = Arc::new(AtomicUsize::new(usize::MAX));
    let left = before.clone();
    app.scope(async || {
        settings(values! { keeps_content: true }).await?;
        db::manager().before_executing(move |query| {
            if !query.sql.contains("mailer_contents") || left.fetch_sub(1, Ordering::Relaxed) != 0 {
                return Ok(());
            }
            let other = another(&world, "twice", build);
            meanwhile(async move || {
                other.command("mailer:clean").await.assert_successful();
                // And a mail is sent.
                other.scope(async || weighed(&[(601, 5_000)]).await).await
            });

            Ok(())
        });

        Ok::<_, laravel::Error>(())
    })
    .await?;
    let letters: Vec<(i64, i64)> = (1..=600).map(|id| (id, 5_000)).collect();
    let mut met = 0;
    loop {
        app.scope(async || {
            db::table("mailer_contents").delete().await?;
            weighed(&letters).await
        })
        .await?;
        before.store(met, Ordering::Relaxed);
        app.command("mailer:clean").await.assert_successful();
        // Past nothing, it goes round to the highest number there is.
        let is_through = before.swap(usize::MAX, Ordering::Relaxed) < usize::MAX / 2;
        let kept = app.scope(async || still_kept().await).await?;
        if is_through {
            break;
        }
        let newest: Vec<i64> = (402..=601).collect();
        assert!(
            kept.ends_with(&newest) && kept.len() <= 201,
            "two hundred of 5 kB fit into one megabyte, and with the other before statement {met} these stay: {kept:?}"
        );
        met += 1;
    }
    assert!(met >= 6, "the two met {met} times: once more for each statement");

    Ok(())
}

/// Somebody switches the keeping `on` or off in the settings, right before a clean-up reads them or right after it, and what
/// two mails said is there already. Gives what is kept after that clean-up, and the application to go on with.
async fn switched(world: &World, on: bool, right_after: bool) -> laravel::Result<(Application, Vec<String>)> {
    let name = if on { "switched_on" } else { "switched_off" };
    // Two copies of one application have one key.
    let build =
        |site: ApplicationBuilder| site.with_env("APP_KEY", "base64:BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=");
    let app = apart(world, name, build).await;
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: !on }).await?;
        aged(2, 1, true).await?;
        let other = Mutex::new(Some(another(world, name, build)));
        let are_read = AtomicBool::new(false);
        db::manager().before_executing(move |query| {
            let reads_them = query.sql.starts_with("select") && query.sql.contains("kept_after");
            let is_now = if right_after {
                are_read.load(Ordering::Relaxed)
            } else {
                reads_them
            };
            are_read.fetch_or(reads_them, Ordering::Relaxed);
            let other = if is_now { other.lock().unwrap().take() } else { None };
            if let Some(other) = other {
                meanwhile(async move || {
                    other
                        .scope(async || {
                            if !on {
                                send("In between").await?;
                                return settings(values! { keeps_content: false }).await;
                            }
                            // As the screen saves them.
                            let newest: Option<i64> = db::table("mailer_log").max("id").await?;
                            settings(values! { keeps_content: true, kept_after: newest }).await?;
                            send("In between").await.map(drop)
                        })
                        .await
                });
            }

            Ok(())
        });

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    assert_eq!(
        world.brought_by(),
        ["Coop"],
        "nobody switched it while the clean-up ran"
    );
    let kept = kept_of(&app).await?;

    Ok((app, kept))
}

/// The subjects of the mails of which it is still kept what they said. An [`aged`] one has none.
async fn kept_of(app: &Application) -> laravel::Result<Vec<String>> {
    app.scope(async || {
        let kept = still_kept().await?;
        let of_them = entries().await?.into_iter().filter(|entry| kept.contains(&entry.id));

        Ok(of_them.map(|entry| entry.subject.unwrap_or_default()).collect())
    })
    .await
}

#[laravel::test]
async fn what_a_mail_said_since_keeping_was_switched_on_stays() -> laravel::Result<()> {
    for right_after in [false, true] {
        let (_, kept) = switched(&World::default(), true, right_after).await?;
        assert_eq!(
            kept,
            ["In between"],
            "switched on right after the settings were read: {right_after}"
        );
    }

    Ok(())
}

#[laravel::test]
async fn nothing_is_kept_once_keeping_was_switched_off() -> laravel::Result<()> {
    for right_after in [false, true] {
        let (app, _) = switched(&World::default(), false, right_after).await?;
        app.command("mailer:clean").await.assert_successful();
        let kept = kept_of(&app).await?;
        assert!(
            kept.is_empty(),
            "switched off right after the settings were read: {right_after}, {kept:?}"
        );
    }

    Ok(())
}

/// A form that writes "Dear {name}" lets a stranger choose the name.
#[laravel::test]
async fn a_long_name_weighs_as_much_as_a_long_text() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAILER_CONTENTS_MB", "1").create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        let named = |length: usize| ("ada@example.test", "N".repeat(length));
        mail::to(named(900_000)).send(note("Too long")).await?;
        assert_eq!(entries().await?[0].content, "large");
        for nth in 0..8 {
            mail::to(named(100_000)).send(note(&format!("Letter {nth}"))).await?;
        }
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(rows("mailer_contents").await?, 5, "as many as fit into one megabyte");

        Ok(())
    })
    .await
}

/// Whoever may answer to `reply+k3j9...@` writes in its reader's name.
#[laravel::test]
async fn an_answers_address_that_is_a_way_in_is_not_kept() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        let way_in = "reply+k3j9x2q7m4n8p1q5@example.test";
        for message in [
            note("A comment").reply_to(way_in),
            note("A comment").from(way_in),
            note("A comment").from(("site@example.test", "k3j9x2q7m4n8p1q5")),
            note("A comment").reply_to("bo@example.test"),
        ] {
            mail::to("ada@example.test").send(message).await?;
        }
        let contents: Vec<String> = entries().await?.into_iter().map(|one| one.content).collect();
        assert_eq!(contents, ["link", "link", "link", "kept"]);

        Ok(())
    })
    .await
}

/// Two connections with long names, each of a service that gives its reason in a few sentences.
#[laravel::test]
async fn long_reasons_of_two_connections_are_all_in_the_entry() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let name = |nth: char| nth.to_string().repeat(100);
        let mut ids = Vec::new();
        for nth in ['a', 'b'] {
            let id = connection(
                &name(nth),
                "pigeons",
                serde_json::json!({ "loft": name(nth) }),
                serde_json::json!({ "whistle": format!("whistle of {}", name(nth)) }),
            )
            .await?;
            world.loft(&name(nth), Mood::Explains);
            ids.push(id);
        }
        choose(Some(ids[0]), Some(ids[1])).await?;
        assert!(send("Two long reasons").await.is_err());

        let problem = entries().await?.pop().expect("the entry is there").problem.unwrap();
        assert!(
            problem.starts_with(&name('a')) && problem.contains(&name('b')),
            "{problem}"
        );
        // Each has 250 letters at most, the name in front of it a hundred.
        assert_eq!(problem.chars().count(), 2 * (100 + 2 + 250) + 1);

        Ok(())
    })
    .await
}

/// A form may put a stranger's text into a subject. A worker reads each in no time.
#[laravel::test]
async fn a_subject_of_two_megabytes_is_read_as_fast_as_a_short_one() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        let mut fastest = std::time::Duration::MAX;
        for _ in 0..3 {
            let subject = "1a-2 b/3%4".repeat(200_000);
            let message = Message::new().subject(&subject).text("x");
            let begun = std::time::Instant::now();
            mail::to("ada@example.test").send(message).await?;
            fastest = fastest.min(begun.elapsed());
        }
        assert!(fastest < std::time::Duration::from_millis(250), "{fastest:?}");

        Ok(())
    })
    .await
}

/// Whether the log waits to be looked through for somebody.
async fn not_through() -> laravel::Result<bool> {
    db::table("mailer_forget")
        .filter(col("is_through").eq(false))
        .exists()
        .await
}

/// Whose addresses are kept: until the log was looked through twice.
async fn remembered() -> laravel::Result<u64> {
    db::table("mailer_forget")
        .filter(col("address").is_not_null())
        .count()
        .await
}

/// A mail server may take its time, and the deletion of the mail's reader doesn't wait for it.
#[laravel::test]
async fn a_mail_on_its_way_to_somebody_who_is_deleted_leaves_no_entry_that_stays() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        let ada = account("Ada", "").await?;
        let address = ada.email.clone();
        world.state().meanwhile = Some(Box::new(|| {
            Box::pin(async {
                ada.delete().await?;
                until(async || !not_through().await.expect("the table is there")).await;
                Ok::<_, laravel::Error>(())
            })
        }));
        mail::to(address.as_str()).send(note("Goodbye")).await?;
        mail::to("bo@example.test").send(note("Another's")).await?;
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (2, 2));

        // Too early: others may be on their way still.
        app.travel(9.minutes());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(remembered().await?, 1);

        // Somebody else has the address since.
        app.travel(3.minutes());
        entered(&address, 0).await?;
        app.command("mailer:clean").await.assert_successful();
        let left: Vec<String> = entries().await?.into_iter().filter_map(|one| one.subject).collect();
        assert_eq!(left, ["Another's", "ada@example.test, 0 s"]);
        assert_eq!((rows("mailer_contents").await?, remembered().await?), (1, 0));

        // The same with the command, for whoever asks for it.
        app.command("mailer:forget Ada@example.test").await.assert_successful();
        assert_eq!((rows("mailer_log").await?, remembered().await?), (1, 1));
        entered(&address, 0).await?;
        app.travel(12.minutes());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!((rows("mailer_log").await?, remembered().await?), (1, 0));

        Ok(())
    })
    .await
}

/// A worker that was stopped, a mail that is sent with a delay: it was written to somebody who is gone when it goes.
#[laravel::test]
async fn a_mail_that_waited_since_before_its_reader_was_deleted_has_no_entry() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    let queued = async |who: &str, subject: &str| mail::to(who).cc("bo@example.test").queue(note(subject)).await;
    let gone = async |name: &str| {
        account(name, "").await?.delete().await?;
        until(async || !not_through().await.expect("the table is there")).await;

        Ok::<_, laravel::Error>(())
    };
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        // Deleted twenty minutes before these are written, and after.
        app.travel(-(20.minutes()));
        gone("Cy").await?;
        app.travel(20.minutes());
        queued("ada@example.test", "To Ada").await?;
        queued("cy@example.test", "To the new Cy").await?;
        queued("dee@example.test", "To Dee").await?;
        gone("Ada").await?;
        app.travel(12.minutes());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!((rows("mailer_forget").await?, remembered().await?), (2, 0));

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.brought_by().len(), 3, "they go, all of them");
        let mut entries = subjects().await?;
        entries.sort();
        assert_eq!(entries, ["To Dee", "To the new Cy"]);
        assert_eq!(rows("mailer_contents").await?, 2);

        // The day comes when nobody is known by it any more.
        app.travel((365 * 24).hours());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(rows("mailer_forget").await?, 2);
        app.travel(48.hours());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(rows("mailer_forget").await?, 0);

        Ok(())
    })
    .await
}

/// The first of several isn't reached, as long as there are others.
fn all_but_the_first(_: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<_> = letter.recipients().collect();
    if all.len() == 1 {
        return Ok(SentMessage::default());
    }
    letter.went_to_all_but([all[0]]);

    Err(Failure::not_now("Coop was tired."))
}

/// Whoever is left gets a mail of their own, which is written when the first one goes and is as old as that one: whether
/// it goes after the log was looked through for a deleted reader, or before.
#[laravel::test]
async fn a_mail_for_those_who_are_left_is_as_old_as_the_first() -> laravel::Result<()> {
    for is_looked_through in [true, false] {
        let world = World::default();
        world.state().answer = Some(all_but_the_first);
        let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
        app.scope(async || {
            coop().await?;
            settings(values! { keeps_content: true }).await?;
            for who in ["ada", "dee"] {
                mail::to(format!("{who}@example.test"))
                    .cc("bo@example.test")
                    .queue(note(&format!("To {who}")))
                    .await?;
            }
            account("Ada", "").await?.delete().await?;
            until(async || !not_through().await.expect("the table is there")).await;

            Ok::<_, laravel::Error>(())
        })
        .await?;
        let looks = async || {
            app.travel(12.minutes());
            app.command("mailer:clean").await.assert_successful();
        };
        if is_looked_through {
            looks().await;
        }
        // A mail's number has the machine's own time, and one of the next five seconds counts as written before.
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        for _ in 0..2 {
            app.command("queue:work --stop-when-empty").await;
            app.travel(1.minutes());
        }
        if !is_looked_through {
            looks().await;
        }
        app.scope(async || {
            assert_eq!((rows("jobs").await?, rows("failed_jobs").await?), (0, 0));
            assert_eq!(subjects().await?, ["To dee", "To dee"], "{is_looked_through}");
            assert_eq!(rows("mailer_contents").await?, 2);

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// The number of a mail that was written `ago` seconds ago: it begins with the time.
fn written(ago: i64) -> String {
    let at = laravel::now().timestamp() - ago.seconds();
    let digits = format!("{:012x}", at.as_millisecond());
    let rest = laravel::str::uuid7().to_string();

    format!("{}-{}{}", &digits[..8], &digits[8..], &rest[13..])
}

/// An entry of now, of a mail to `address` that was written `ago` seconds ago.
async fn entered(address: &str, ago: i64) -> laravel::Result<()> {
    let at = laravel::now().timestamp();
    db::table("mailer_log")
        .insert(values! {
            mail: written(ago),
            status: "sent",
            to_address: address,
            subject: format!("{address}, {ago} s"),
            content: "off",
            created_at: at,
            updated_at: at,
        })
        .await?;

    Ok(())
}

async fn subjects() -> laravel::Result<Vec<String>> {
    Ok(entries().await?.into_iter().filter_map(|one| one.subject).collect())
}

/// Somebody is deleted and added again, by mistake or with the same address for somebody else, and is sent the mails of a
/// new user. Those are the new one's.
#[laravel::test]
async fn who_is_added_again_at_once_keeps_the_entries_since() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        entered("ada@example.test", 300).await?;
        app.travel(-(1.minute()));
        account("Ada", "").await?.delete().await?;
        until(async || !not_through().await.expect("the table is there")).await;
        assert_eq!(rows("mailer_log").await?, 0);
        app.travel(1.minute());

        account("Ada", "").await?;
        for _ in 0..2 {
            mail::to("ada@example.test").send(note("Welcome")).await?;
        }
        // On its way since before the deletion: its server took a while, or the queue tried it again.
        entered("ada@example.test", 90).await?;
        // And a number that says nothing of when goes too, as it did.
        app.travel(12.minutes());
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(subjects().await?, ["Welcome", "Welcome"]);
        assert_eq!(remembered().await?, 0);
        // Whose address it was the application's log doesn't say, and how many went it does.
        assert!(
            logged("went with the people who were deleted")
                .iter()
                .any(|line| line.contains("entries=1"))
        );
        assert!(logged("went with the people").iter().all(|line| !line.contains("ada@")));

        Ok(())
    })
    .await
}

/// The clean-up is at it for somebody else, or the site stood still: the first look comes late.
#[laravel::test]
async fn who_is_added_again_keeps_the_entries_since_when_the_first_look_comes_late() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        entered("ada@example.test", 300).await?;
        entered("ada@example.test", 30).await?;
        db::table("mailer_forget")
            .insert(values! {
                address: "ada@example.test",
                mark: "",
                created_at: laravel::now().timestamp() - 1.minute(),
            })
            .await?;
        app.command("mailer:clean").await.assert_successful();
        assert!(!not_through().await?);
        assert_eq!(subjects().await?, ["ada@example.test, 30 s"]);

        Ok(())
    })
    .await
}

/// Several people deleted within minutes of each other are looked for together, and each has a moment of their own.
#[laravel::test]
async fn the_second_look_takes_those_of_the_same_minutes_together() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        let note = async |address: &str, ago: i64| {
            let at = laravel::now().timestamp() - ago.seconds();
            db::table("mailer_forget")
                .insert(values! { address: address, mark: "", is_through: true, created_at: at })
                .await?;

            Ok::<_, laravel::Error>(())
        };
        note("ada@example.test", 1200).await?;
        note("bo@example.test", 900).await?;
        note("ada@example.test", 700).await?;
        app.travel(-(11.minutes()));
        for address in ["ada@example.test", "bo@example.test", "cy@example.test"] {
            // Seen from now, they were written 1,260, 860 and 665 seconds ago.
            for ago in [600, 200, 5] {
                entered(address, ago).await?;
            }
        }
        app.travel(11.minutes());
        let looked = Arc::new(AtomicUsize::new(0));
        let seen = looked.clone();
        db::listen(move |query| {
            let looks = query.sql.starts_with("select") && query.sql.contains("to_address");
            let in_their_minutes = looks && query.sql.contains("created_at");
            seen.fetch_add(usize::from(in_their_minutes), Ordering::Relaxed);
        });
        app.command("mailer:clean").await.assert_successful();
        assert_eq!(looked.load(Ordering::Relaxed), 1, "one look for the three of them");
        assert_eq!(
            subjects().await?,
            [
                "ada@example.test, 5 s",
                "bo@example.test, 200 s",
                "bo@example.test, 5 s",
                "cy@example.test, 600 s",
                "cy@example.test, 200 s",
                "cy@example.test, 5 s"
            ]
        );

        Ok(())
    })
    .await
}

/// Where people can make and delete accounts themselves, a script does it all day. What is past its days ends all the same.
#[laravel::test]
async fn old_entries_end_while_one_account_after_the_other_is_deleted() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        aged(3, 200, false).await?;
        let deleting = async {
            loop {
                db::table("mailer_forget")
                    .insert(values! { mark: "", address: "ada@example.com", created_at: laravel::now().timestamp() })
                    .await?;
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            said = tokio::time::timeout(std::time::Duration::from_secs(5), async { app.command("mailer:clean").await }) => {
                said.expect("it ends").assert_successful();
            }
            failed = deleting => return failed,
        }
        assert_eq!(rows("mailer_log").await?, 0);

        Ok(())
    })
    .await
}

/// The framework writes such a domain in letters every mail server knows, and the log has it so.
#[laravel::test]
async fn an_address_with_a_domain_in_other_letters_is_found() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        let address = "ada@bücher.example";
        let mut ada = account("Ada", "").await?;
        address.clone_into(&mut ada.email);
        db::table("accounts")
            .filter(col("id").eq(ada.id))
            .update(values! { email: address })
            .await?;
        mail::to(address).send(note("To her")).await?;
        mail::to("bo@example.test").cc(address).send(note("A copy")).await?;
        mail::to("bo@example.test").send(note("Another's")).await?;
        assert_eq!(entries().await?[0].to_address, "ada@xn--bcher-kva.example");
        ada.delete().await?;
        until(async || !not_through().await.expect("the table is there")).await;
        assert_eq!(rows("mailer_log").await?, 1, "the entries go with their reader");

        mail::to(address).send(note("To her")).await?;
        app.command("mailer:forget ada@BÜCHER.example")
            .await
            .assert_successful();
        assert_eq!(rows("mailer_log").await?, 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_deleted_user_takes_every_entry_that_names_them_with_them() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        settings(values! { keeps_content: true }).await?;
        let ada = account("Ada", "").await?;
        mail::to("ADA@example.test").send(note("To her")).await?;
        mail::to("bo@example.test")
            .cc("ada@example.test")
            .send(note("A copy"))
            .await?;
        mail::to("bo@example.test")
            .bcc("ada@example.test")
            .send(note("A hidden copy"))
            .await?;
        mail::to("bo@example.test")
            .cc("dada@example.test")
            .send(note("Another"))
            .await?;
        mail::to("bo@example.test")
            .cc("ada@example.test.example")
            .send(note("And another"))
            .await?;
        // For the collation of MySQL and MariaDB these are hers too.
        for other in ["áda@example.test", "adä@example.test"] {
            mail::to(other).send(note("Another's")).await?;
            mail::to("bo@example.test").cc(other).send(note("Another's")).await?;
        }

        // Undone, the deletion takes nothing.
        let undone = db::transaction(async |_| {
            ada.clone().delete().await?;
            Err::<(), _>(laravel::Error::msg("no"))
        })
        .await;
        assert!(undone.is_err());
        assert_eq!((rows("mailer_forget").await?, rows("mailer_log").await?), (0, 9));

        ada.delete().await?;
        for _ in 0..100 {
            if !not_through().await? {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let left: Vec<String> = entries().await?.into_iter().filter_map(|one| one.subject).collect();
        assert_eq!(
            left,
            [
                "Another",
                "And another",
                "Another's",
                "Another's",
                "Another's",
                "Another's"
            ]
        );
        assert_eq!((rows("mailer_contents").await?, rows("mailer_forget").await?), (6, 1));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_commands_say_how_mail_stands_and_put_the_own_mailer_back() -> laravel::Result<()> {
    let world = World::default();
    let picked = with(&world).with_env("MAILER_TAKE_OVER", "false").create();
    let said = picked.command("mailer:status").await;
    said.assert_output_contains("The application's own mailer sends: own");
    drop(picked);
    let app = with(&world).create();
    let said = app.command("mailer:status").await;
    said.assert_successful();
    said.assert_output_contains("The application's own mailer sends: own");
    said.assert_output_contains("Mail reaches people");

    app.scope(async || {
        let (main, backup) = (loft("Coop").await?, loft("Attic").await?);
        choose(Some(main), Some(backup)).await?;
        settings(values! { stopped: true }).await?;
        db::table("mailer_connections")
            .filter(col("id").eq(backup))
            .update(values! { secrets: "not a cipher" })
            .await
    })
    .await?;
    let said = app.command("mailer:status").await;
    said.assert_error_output_contains("nothing leaves this site");
    said.assert_output_contains("Main connection: Coop (Pigeon post), ready");
    said.assert_output_contains("Backup connection: Attic. Its password or key can't be read any more");
    said.assert_output_contains("Mail reaches nobody while that is on.");

    let said = app.command("mailer:own").await;
    said.assert_successful();
    said.assert_error_output_contains("Mail goes through the application's own mailer `own` again.");
    app.scope(async || {
        send("Again").await?;
        assert_eq!(world.brought_by(), ["own"]);
        assert_eq!(rows("mailer_connections").await?, 2, "the connections stay");

        aged(2, 1, true).await
    })
    .await?;
    app.command("mailer:forget nobody").await.assert_failed();
    let said = app.command("mailer:forget Ada@example.test").await;
    said.assert_successful();
    said.assert_error_output_contains("Deleted 2 entries");
    app.scope(async || {
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (0, 0));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_mail_to_somebody_of_a_message_without_a_name_is_logged() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        // The longest there is of everything.
        let long = format!(
            "{}@{}.test",
            "a".repeat(64),
            ["b".repeat(60), "c".repeat(60), "d".repeat(60)].join(".")
        );
        mail::to(long.as_str())
            .send(Message::new().subject("s".repeat(100_000)).text("x"))
            .await?;
        let one = entries().await?.pop().unwrap();
        assert_eq!(one.to_address, long);
        assert!(one.subject.is_none_or(|subject| subject.chars().count() <= 250));

        Ok(())
    })
    .await
}

/// The sign for kelvin has the small letter `k`. Whoever takes an address with it takes nobody's
/// entries with them.
#[laravel::test]
async fn an_address_in_a_sign_that_looks_like_a_letter_is_another_one() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        mail::to("kim@example.test").send(note("To Kim")).await
    })
    .await?;
    app.command("mailer:forget \u{212a}im@example.test")
        .await
        .assert_successful();
    app.scope(async || {
        assert_eq!(rows("mailer_log").await?, 1);

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("mailer:forget KIM@example.test").await.assert_successful();
    app.scope(async || {
        assert_eq!(rows("mailer_log").await?, 0);

        Ok(())
    })
    .await
}

/// The framework takes an address with a letter that nobody sees. Whoever has an account with one takes nobody's entries
/// with them when it is deleted, and the log shows what is different about it.
#[laravel::test]
async fn an_address_with_a_letter_that_nobody_sees_is_another_one() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        mail::to("ada@example.test").send(note("To Ada")).await?;
        let far = format!("@{}.{}", "a".repeat(60), "b".repeat(60));
        let unseen = format!("{}{far}.test", "\u{200b}".repeat(21));
        let cut = format!(
            "{}{}…4267c950c5cc146ede4827083b9fae26",
            r"\u{200b}".repeat(21),
            &far[..53]
        );
        for (typed, shown) in [
            ("\u{200b}ada@example.test", r"\u{200b}ada@example.test"),
            ("a\u{ad}da@example.test", r"a\u{ad}da@example.test"),
            ("ada\u{feff}@example.test", r"ada\u{feff}@example.test"),
            // The sign for angstrom has the same small letter as the one of the alphabet.
            ("\u{212b}sa@example.test", "\u{212b}sa@example.test"),
            // Written as numbers it is longer than the column, and every database takes it.
            (&unseen, &cut),
        ] {
            let other = account_at(typed, "Eve", "").await?;
            mail::to(typed).send(note("To Eve")).await?;
            assert_eq!(
                entries().await?.last().map(|one| one.to_address.clone()).as_deref(),
                Some(shown)
            );
            other.delete().await?;
            until(async || rows("mailer_log").await.is_ok_and(|rows| rows < 2)).await;
            assert_eq!(
                entries().await?.pop().map(|one| one.to_address).as_deref(),
                Some("ada@example.test")
            );
        }

        Ok(())
    })
    .await
}

/// Whoever may type an address may make one of any length. One that is longer than its column stands there with a number of
/// its own, and is nobody else's.
#[laravel::test]
async fn addresses_that_begin_alike_are_several_peoples() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    let far = |end: &str| {
        let long = "a".repeat(58);

        format!("{}@{long}.{long}.{long}.{end}.test", "\u{200b}".repeat(21))
    };
    let named = async || {
        let all = entries().await?;

        Ok::<_, laravel::Error>(all.into_iter().map(|one| one.to_address).collect::<Vec<_>>())
    };
    app.scope(async || {
        coop().await?;
        let eve = account_at(&far("eve"), "Eve", "").await?;
        for who in ["bob", "eve", "zoe"] {
            mail::to(far(who).as_str()).send(note(&format!("To {who}"))).await?;
        }
        let all = named().await?;
        assert!(all.iter().all(|one| one.chars().count() == 254), "{all:?}");
        eve.delete().await?;
        until(async || rows("mailer_log").await.is_ok_and(|rows| rows < 3)).await;
        assert_eq!(named().await?, [all[0].as_str(), &all[2]]);

        // One waits in the queue while its reader is deleted.
        let zoe = account_at(&far("zoe"), "Zoe", "").await?;
        mail::to(far("zoe").as_str()).queue(note("Too late")).await?;
        mail::to(far("bob").as_str()).queue(note("For Bob")).await?;
        zoe.delete().await?;
        until(async || rows("mailer_log").await.is_ok_and(|rows| rows < 2)).await;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.travel(1.hour());
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(subjects().await?, ["To bob", "For Bob"]);

        Ok(())
    })
    .await
}

/// However somebody writes the address: a mail that waited in the queue meanwhile leaves no entry of them either.
#[laravel::test]
async fn whoever_was_forgotten_is_in_no_entry_of_a_mail_that_waited() -> laravel::Result<()> {
    let long = "a".repeat(58);
    let far = format!("{}@{long}.{long}.{long}.zoe.test", "\u{200b}".repeat(21));
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        coop().await?;
        for to in ["ada@bücher.example", &far, "bo@example.test"] {
            mail::to(to).queue(note("Later")).await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    for named in ["ADA@BÜCHER.example", &far] {
        app.command_args(["mailer:forget", named]).await.assert_successful();
    }
    app.travel(1.hour());
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.arrived().len(), 3);
        let left = entries().await?;
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].to_address, "bo@example.test");

        Ok(())
    })
    .await
}

/// The command is for whoever has to answer a person: it finds what it names, or says that it was named nothing.
#[laravel::test]
async fn whoever_is_named_by_more_than_an_address_is_told_so() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        coop().await?;
        for to in ["ada@example.test", "\u{200b}ada@example.test", "\"a, b\"@example.test"] {
            mail::to(to).send(note("Hello")).await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    let left = async || app.scope(async || rows("mailer_log").await).await;
    for named in [
        "Ada <ada@example.test>",
        "mailto:ada@example.test",
        "ada@example.test.",
        "ada@example.test,bo@example.test",
        "ada@example.test bo@example.test",
    ] {
        let said = app.command_args(["mailer:forget", named]).await;
        said.assert_failed();
        said.assert_error_output_contains("is no email address");
        assert_eq!(left().await?, 3, "{named}");
    }
    // As the log writes it, and as it was typed.
    app.command_args(["mailer:forget", r"\u{200b}ada@example.test"])
        .await
        .assert_successful();
    assert_eq!(left().await?, 2);
    app.command_args(["mailer:forget", r#""a, b"@example.test"#])
        .await
        .assert_successful();
    app.command("mailer:forget ada@example.test").await.assert_successful();
    assert_eq!(left().await?, 0);
    app.command("mailer:forget ada@example.test").await.assert_successful();

    Ok(())
}

/// A database that others read from may be a moment behind. What is deleted is looked for where it
/// is written. Here the copy has the tables and none of the entries.
///
/// A mail may begin the clean-up, which goes on beside this test. So each look has a scope of its own: in the one the mails
/// were sent in, everything is read where it is written while the clean-up changes something. And how many entries the
/// command deleted itself says nothing, for the clean-up may have been the quicker of the two.
#[laravel::test]
async fn what_is_deleted_is_looked_for_where_it_is_written() -> laravel::Result<()> {
    let world = World::default();
    apart(&world, "behind_copy", |site| site).await;
    let app = apart(&world, "behind", |site| {
        site.with_env("DB_READ_HOSTS", database_called(&world, "behind_copy"))
            .with_env("DB_STICKY", "false")
            .with_env("MAILER_CONTENTS_MB", "1")
    })
    .await;
    let copied = async || app.scope(async || rows("mailer_log").await).await;
    let written = async || {
        app.scope(async || db::table("mailer_log").use_write_connection().count().await)
            .await
    };
    app.scope(async || {
        coop().await?;
        send("One").await?;
        send("Two").await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(copied().await?, 0, "the copy is behind");
    assert_eq!(written().await?, 2);
    app.command("mailer:forget ada@example.test").await.assert_successful();
    assert_eq!(written().await?, 0);

    app.scope(async || {
        send("Three").await?;
        db::table("mailer_log")
            .update(values! { created_at: laravel::now().timestamp() - (31 * 24).hours() })
            .await
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    assert_eq!(written().await?, 0, "an old entry goes, too");

    app.scope(async || {
        settings(values! { keeps_content: true }).await?;
        weighed(&[(7, 600_000), (8, 600_000)]).await
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    let kept = app.scope(async || still_kept().await).await?;
    assert_eq!(kept, [8], "and what is over the bound");

    Ok(())
}
