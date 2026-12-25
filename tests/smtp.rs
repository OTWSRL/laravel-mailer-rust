//! The SMTP service against a mail server of the tests' own: what it says to the server, over
//! which connection, and what it makes of every way a server can fail.
#![cfg(feature = "smtp")]

mod common;

use std::sync::Mutex;
use std::time::Instant;

use common::post_office::{Encryption, PostOffice};
use common::*;
use laravel::db::values;
use laravel::mail::{self, Attachment, Message};
use laravel::testing::prelude::*;
use serde_json::json;

const USER: (&str, &str) = ("ada", "pass\u{e9} w0rd");

/// Chooses a connection to `office` with `more` settings, and gives what sending says.
async fn sent(office: &PostOffice, more: serde_json::Value, password: &str) -> laravel::Result<Result<(), String>> {
    laravel::db::table("mailer_settings")
        .update(values! { main_id: None::<i64> })
        .await?;
    laravel::db::table("mailer_connections").delete().await?;
    let id = smtp(office, more, password).await?;
    choose(Some(id), None).await?;

    Ok(send("Hello").await.map(|_| ()).map_err(|error| format!("{error:#}")))
}

#[laravel::test]
async fn a_mail_goes_with_all_its_parts_and_its_hidden_copies_stay_hidden() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        let id = smtp(&office, json!({}), "").await?;
        choose(Some(id), None).await?;
        settings(values! { from_address: "post@example.test", from_name: "Die Post, für alle" }).await?;
        mail::to(("ada@example.test", "Ada"))
            .cc("bo@example.test")
            .bcc("cy@example.test")
            .send(
                Message::new()
                    .reply_to("answers@example.test")
                    .subject("Grüße\u{1f426}")
                    .text("Ein Text.\n.\nMit einem Punkt.")
                    .html("<p>Ein Text.</p><img src=\"cid:logo\">")
                    .header("X-Shop", "yes")
                    .attach(Attachment::from_bytes("a file", "file.txt"))
                    .embed("logo", Attachment::from_bytes("a picture", "logo.png")),
            )
            .await?;

        let taken = office.taken();
        assert_eq!(taken.len(), 1);
        let one = &taken[0];
        assert_eq!(one.from, "post@example.test");
        assert_eq!(one.to, ["ada@example.test", "bo@example.test", "cy@example.test"]);
        let head = one.head();
        assert!(
            head.contains("<post@example.test>") && !head.contains("site@example.test>"),
            "{head}"
        );
        assert!(
            head.contains("answers@example.test") && head.contains("X-Shop: yes"),
            "{head}"
        );
        assert!(!one.mime.contains("cy@example.test"), "{}", one.mime);
        assert_eq!(
            head.lines()
                .filter(|line| line.to_lowercase().starts_with("from:"))
                .count(),
            1
        );
        for part in [
            "text/plain",
            "text/html",
            "file.txt",
            "Content-ID: <logo>",
            "multipart/mixed",
        ] {
            assert!(one.mime.contains(part), "{part}: {}", one.mime);
        }
        assert!(
            one.mime.contains("\r\n.\r\nMit einem Punkt."),
            "a line of one dot stays: {}",
            one.mime
        );
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn it_signs_in_and_goes_over_tls_with_a_certificate_that_is_checked() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    office.state().user = Some(USER);
    let app = with_office(&world, &office).create();
    app.scope(async || {
        for (offers, asks) in [(Encryption::Offered, "starttls"), (Encryption::FromTheStart, "tls")] {
            office.state().encryption = offers;
            office.state().told.clear();
            sent(&office, json!({ "user": USER.0, "encryption": asks }), USER.1)
                .await?
                .unwrap();
            let taken = office.taken();
            assert_eq!(taken.len(), 1, "{asks}");
            assert!(
                taken[0].encrypted && taken[0].user.as_deref() == Some("ada"),
                "{asks}: {taken:?}"
            );
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Without the certificate it is signed with, the same server is nobody.
    let app = with_office(&world, &office).with_env("MAILER_CA_FILE", "").create();
    app.scope(async || {
        for (offers, asks) in [(Encryption::Offered, "starttls"), (Encryption::FromTheStart, "tls")] {
            office.state().encryption = offers;
            office.state().told.clear();
            let why = sent(&office, json!({ "user": USER.0, "encryption": asks }), USER.1)
                .await?
                .unwrap_err();
            assert!(why.contains("certificate"), "{asks}: {why}");
            let told = office.state().told.join("\n");
            assert!(!told.contains("AUTH") && !told.contains("MAIL"), "{asks}: {told}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn encryption_that_was_asked_for_is_not_done_without() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    office.state().user = Some(USER);
    let app = with_office(&world, &office).create();
    app.scope(async || {
        // The server, or somebody in between, says it has no STARTTLS.
        let why = sent(&office, json!({ "user": USER.0, "encryption": "starttls" }), USER.1)
            .await?
            .unwrap_err();
        assert!(why.contains("offers no encryption"), "{why}");
        let told = office.state().told.join("\n");
        assert!(!told.contains("AUTH") && !told.contains("MAIL"), "{told}");
        // TLS from the start on a port that speaks plainly.
        let began = Instant::now();
        let why = sent(&office, json!({ "encryption": "tls" }), "").await?.unwrap_err();
        assert!(
            why.contains("encrypted connection") || why.contains("didn't answer"),
            "{why}"
        );
        assert!(began.elapsed().as_secs() < 9);
        assert!(office.taken().is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_server_that_is_not_named_as_ones_own_is_not_called() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with(&world).create();
    app.scope(async || {
        for host in ["localhost", "127.0.0.1", "metadata"] {
            let why = sent(&office, json!({ "host": host }), "").await?.unwrap_err();
            assert!(why.contains("settings can't be used any more"), "{host}: {why}");
        }
        assert_eq!(office.state().calls, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn each_answer_of_a_server_means_what_it_means() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        let id = smtp(&office, json!({}), "").await?;
        choose(Some(id), None).await?;
        // Whether the queue tries again is what the difference is for.
        for (step, answer, words, is_final) in [
            ("GREETING", "554 go away", "refused the mail (SMTP 554)", true),
            ("GREETING", "", "broke the connection off", false),
            ("MAIL", "550 not from you", "refused the mail (SMTP 550)", true),
            ("MAIL", "530 sign in first", "asks for a user name", false),
            ("RCPT", "550 nobody", "refused the mail (SMTP 550)", true),
            (
                "RCPT",
                "451 come back",
                "can't take the mail right now (SMTP 451)",
                false,
            ),
            ("DATA", "452 full", "can't take the mail right now (SMTP 452)", false),
            ("DATA", "", "broke the connection off", false),
            ("TEXT", "554 looks bad", "refused the mail (SMTP 554)", true),
            ("TEXT", "421 closing", "can't take the mail right now (SMTP 421)", false),
            ("TEXT", "", "may have gone", false),
        ] {
            office.state().answers = [(step, answer)].into();
            let error = send("Hello").await.unwrap_err();
            let said = format!("{error:#} {error:?}");
            assert!(said.contains(words), "{step} {answer}: {said}");
            // The server's own words are not ours to repeat.
            for theirs in ["go away", "nobody", "looks bad", "come back"] {
                assert!(!said.contains(theirs), "{step} {answer}: {said}");
            }
            let refused = laravel_queue::queue::delivery::refused(&error);
            assert_eq!(refused, is_final, "{step} {answer}");
        }
        // The goodbye is nobody's concern: the mail is taken.
        office.taken();
        office.state().answers = [("QUIT", "...")].into();
        let began = Instant::now();
        send("Hello").await?;
        assert_eq!(office.taken().len(), 1);
        assert!(began.elapsed().as_secs() < 3);
        // Nor does one that is asked for a password in vain hold up a mail for ever.
        office.state().answers = [("MAIL", "...")].into();
        let began = Instant::now();
        let why = send("Hello").await.unwrap_err().to_string();
        assert!(why.contains("didn't answer in 12 seconds"), "{why}");
        assert!(began.elapsed().as_secs() < 14);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_wrong_password_is_said_and_never_repeated() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    office.state().user = Some(USER);
    let app = with_office(&world, &office).create();
    app.scope(async || {
        let why = sent(&office, json!({ "user": USER.0 }), "not it").await?.unwrap_err();
        assert!(
            why.contains("didn't accept the user name and the password (SMTP 535)"),
            "{why}"
        );
        assert!(!why.contains("not it") && !why.contains("you said it"), "{why}");
        assert!(office.taken().is_empty());
        // A server without sign-in is not told a password.
        office.state().user = None;
        office.state().told.clear();
        let why = sent(&office, json!({ "user": USER.0 }), USER.1).await?.unwrap_err();
        assert!(why.contains("no way of signing in"), "{why}");
        assert!(!office.state().told.join("\n").contains("AUTH"));

        Ok(())
    })
    .await
}

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps every line and every span of the whole program, whatever its level.
struct Kept;

struct Line<'a>(&'a mut String);

impl tracing::field::Visit for Line<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;

        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Kept {
    // The statements of the database are a developer's to switch on, and the tests write a
    // password's cipher with them.
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        !metadata.target().contains("sql") && !metadata.target().contains("::db")
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut line = format!("{} ", attributes.metadata().target());
        attributes.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);

        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, record: &tracing::span::Record<'_>) {
        let mut line = String::new();
        record.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = format!("{} {} ", event.metadata().level(), event.metadata().target());
        event.record(&mut Line(&mut line));
        LINES.lock().unwrap().push(line);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// The library writes every line it sends into the log at the level `debug` when some crate of
/// the application switches its `tracing` on, as this test's own manifest does: the password, in
/// base64, and the mail.
#[laravel::test]
async fn neither_a_password_nor_a_mail_is_in_the_log_at_any_level() -> laravel::Result<()> {
    use base64::Engine;

    let _ = tracing::subscriber::set_global_default(Kept);
    let world = World::default();
    let office = PostOffice::open().await;
    office.state().user = Some(USER);
    let app = with_office(&world, &office).create();
    app.scope(async || {
        for answer in [None, Some("535 no such password as passé w0rd"), Some("")] {
            office.state().answers = answer.map(|answer| ("AUTH", answer)).into_iter().collect();
            let _ = sent(&office, json!({ "user": USER.0 }), USER.1).await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let lines = LINES.lock().unwrap().join("\n");
    assert!(
        lines.contains("Email: a connection didn't take a mail"),
        "the log is heard: {lines}"
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("\0{}\0{}", USER.0, USER.1));
    for secret in [USER.1, "w0rd", &encoded, "The text of Hello", "AUTH PLAIN"] {
        assert!(!lines.contains(secret), "{secret} is in the log: {lines}");
    }

    Ok(())
}
