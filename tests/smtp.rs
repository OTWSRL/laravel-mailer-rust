//! The SMTP service against a mail server of the tests' own: what it says to the server, over
//! which connection, and what it makes of every way a server can fail.
#![cfg(feature = "smtp")]

mod common;

use std::time::{Duration, Instant};

use common::post_office::{Encryption, PostOffice};
use common::*;
use laravel::db::values;
use laravel::mail::{self, Attachment, Message};
use serde_json::json;
use tokio::time::sleep;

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
            (
                "GREETING",
                "554 go away",
                "takes no mail from this site (SMTP 554)",
                false,
            ),
            ("GREETING", "421 full", "has too many calls", false),
            ("GREETING", "", "broke the connection off", false),
            (
                "MAIL",
                "550 not from you",
                "takes no mail from this site (SMTP 550)",
                false,
            ),
            ("MAIL", "530 sign in first", "asks for a user name", false),
            // For good is only what is said of the address itself.
            (
                "RCPT",
                "550 5.1.1 nobody",
                "doesn't take this address (SMTP 550, 5.1.1)",
                true,
            ),
            (
                "RCPT",
                "550 5.7.1 blocked",
                "doesn't take this address (SMTP 550)",
                false,
            ),
            ("RCPT", "550 5.4.5 quota", "doesn't take this address (SMTP 550)", false),
            (
                "RCPT",
                "553 5.1.8 not you",
                "doesn't take this address (SMTP 553)",
                false,
            ),
            ("RCPT", "550 nobody", "doesn't take this address (SMTP 550)", false),
            (
                "RCPT",
                "451 come back",
                "can't take the mail right now (SMTP 451)",
                false,
            ),
            ("DATA", "452 full", "can't take the mail right now (SMTP 452)", false),
            ("DATA", "", "broke the connection off", false),
            ("TEXT", "554 looks bad", "refused the mail (SMTP 554)", true),
            ("TEXT", "552 5.3.4 too large", "refused the mail (SMTP 552)", true),
            (
                "TEXT",
                "550 5.4.5 quota",
                "takes no mail from this site (SMTP 550)",
                false,
            ),
            (
                "TEXT",
                "550 5.7.1 blocked",
                "takes no mail from this site (SMTP 550)",
                false,
            ),
            ("TEXT", "421 closing", "has too many calls", false),
            ("TEXT", "", "may have gone", false),
            ("TEXT", "354 what else", "may have gone", false),
        ] {
            office.state().answers = [(step, answer)].into();
            let error = send("Hello").await.unwrap_err();
            let said = format!("{error:#} {error:?}");
            assert!(said.contains(words), "{step} {answer}: {said}");
            // The server's own words are not ours to repeat.
            for theirs in ["go away", "nobody", "looks bad", "come back", "quota", "blocked"] {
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
        // Twelve, less what the mail took to get there.
        assert!(why.contains("didn't answer in 1"), "{why}");
        assert!((11..14).contains(&began.elapsed().as_secs()));

        Ok(())
    })
    .await
}

/// What a stranger wrote into a mail would be read as commands, on the connection the site signed in to.
#[laravel::test]
async fn a_server_that_answers_out_of_turn_is_told_nothing_of_the_mail() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for (step, answer) in [
            ("DATA", "250 ok"),
            ("DATA", "250-2.0.0\r\n250 ok"),
            ("DATA", "334 go on"),
            ("MAIL", "354 go on"),
            ("MAIL", "221 bye"),
            ("RCPT", "354 go on"),
            ("RCPT", "220 hello"),
        ] {
            office.state().told.clear();
            office.state().answers = [(step, answer)].into();
            let sent = mail::to("ada@example.test")
                .send(
                    Message::new()
                        .subject("Hello")
                        .text("x\nMAIL FROM:<boss@example.test>\nRCPT TO:<eve@example.test>\nDATA\nPay eve."),
                )
                .await;
            let why = sent.unwrap_err().to_string();
            assert!(why.contains("answered out of turn"), "{step} {answer}: {why}");
            sleep(Duration::from_millis(50)).await;
            let told = office.state().told.join("\n");
            assert!(
                !told.contains("Subject") && !told.contains("eve") && !told.contains("boss"),
                "{step} {answer}: {told}"
            );
        }
        assert!(office.taken().is_empty());

        Ok(())
    })
    .await
}

/// Whoever writes a wrong address into an order form keeps the shop's own copy from nobody.
#[laravel::test]
async fn an_address_nobody_has_is_left_out_and_the_others_get_the_mail() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        office.state().nobody = vec!["wrong@example.test"];
        let order = || {
            mail::to("wrong@example.test")
                .cc("ada@example.test")
                .bcc("shop@example.test")
                .send(note("Order"))
        };
        order().await?;
        assert_eq!(office.taken()[0].to, ["ada@example.test", "shop@example.test"]);
        let entry = entries().await?.pop().expect("an entry");
        let problem = entry.problem.unwrap_or_default();
        assert_eq!(entry.status, "sent");
        assert!(
            problem.contains("Office: Not to wrong@example.test: The mail server doesn't take this address")
                && !problem.contains("nobody is there"),
            "{problem}"
        );

        // To nobody else: for good, and no mail goes out.
        let error = mail::to("wrong@example.test").send(note("Order")).await.unwrap_err();
        assert!(laravel_queue::queue::delivery::refused(&error));
        assert!(!office.state().told.iter().any(|line| line == "DATA") || office.taken().is_empty());

        // A server that takes two at a time is given the mail as often as it takes.
        office.state().most = Some(2);
        let others: Vec<String> = (0..5).map(|nth| format!("{nth}@example.test")).collect();
        mail::to(others.clone())
            .cc("wrong@example.test")
            .send(note("To many"))
            .await?;
        let taken: Vec<Vec<String>> = office.taken().into_iter().map(|one| one.to).collect();
        assert_eq!(taken.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        assert_eq!(taken.concat(), others);

        Ok(())
    })
    .await
}

/// Whom a mail went to, each time it was taken, in the order of their names.
fn whom(office: &PostOffice) -> Vec<String> {
    let mut whom: Vec<String> = office.taken().into_iter().flat_map(|one| one.to).collect();
    whom.sort();

    whom
}

fn some(many: usize) -> Vec<String> {
    (0..many).map(|nth| format!("{nth:02}@example.test")).collect()
}

/// Some servers take a few mails in one call, or tell one of the recipients to wait. Those who have the mail
/// already must not get it twice, so nobody sends it again for the others.
#[laravel::test]
async fn whom_a_server_takes_nothing_for_yet_is_asked_for_again() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for no in ["451 4.3.2 enough for one call", "421 4.7.0 enough for one call"] {
            {
                let mut state = office.state();
                (state.most, state.in_a_call) = (Some(2), Some((4, no)));
            }
            mail::to(some(11)).send(note("To many")).await?;
            assert_eq!(whom(&office), some(11), "{no}");
            assert_eq!(entries().await?.pop().unwrap().problem, None);
        }
        // Whom it may have taken the mail for is asked for no more, and the others are.
        {
            let mut state = office.state();
            (state.in_a_call, state.silent_at) = (None, Some(2));
        }
        mail::to(some(6)).send(note("To many")).await?;
        assert_eq!(whom(&office), some(6));
        let problem = entries().await?.pop().unwrap().problem.unwrap_or_default();
        assert!(
            problem.contains("Not to 02@example.test, 03@example.test: ") && problem.contains("may have gone"),
            "{problem}"
        );
        office.state().silent_at = None;
        // One that ends the call at an address has had too many calls, and says nothing of that address.
        office.state().answers = [("RCPT", "421 4.7.0 enough")].into();
        let why = mail::to(some(3)).send(note("To many")).await.unwrap_err().to_string();
        assert!(why.contains("has too many calls") && !why.contains("broke"), "{why}");

        {
            let mut state = office.state();
            state.answers.clear();
            (state.most, state.in_a_call) = (None, None);
            state.not_yet = [("00@example.test", 1), ("02@example.test", 9)].into();
        }
        mail::to(some(4)).send(note("Some wait")).await?;
        assert_eq!(whom(&office), ["00@example.test", "01@example.test", "03@example.test"]);
        let problem = entries().await?.pop().unwrap().problem.unwrap_or_default();
        assert!(
            problem.contains("Not to 02@example.test: ") && problem.contains("SMTP 451"),
            "{problem}"
        );
        assert_eq!(problem.matches("Not to").count(), 1, "{problem}");
        let said = logged("some of its recipients");
        assert!(said.iter().any(|line| line.contains("left_out=1")), "{said:?}");

        Ok(())
    })
    .await
}

/// A mail to many takes its time. When there is no more, those who have it don't get it from the backup.
#[laravel::test]
async fn a_mail_that_went_to_some_in_time_goes_to_nobody_twice() -> laravel::Result<()> {
    let world = World::default();
    let (slow, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&slow, &other]).create();
    app.scope(async || {
        choose(
            Some(smtp(&slow, json!({}), "").await?),
            Some(smtp_called("Other", &other, json!({}), "").await?),
        )
        .await?;
        {
            let mut state = slow.state();
            (state.most, state.pace) = (Some(1), Duration::from_millis(1_700));
        }
        // A private one isn't waited for longer than six seconds.
        let code = note("To many").with(otwdesign_admin::mail::Private);
        mail::to(some(6)).send(code).await?;
        sleep(Duration::from_secs(2)).await;
        let whom = whom(&slow);
        assert!((3..=4).contains(&whom.len()), "{whom:?}");
        assert_eq!(other.taken().len(), 0);
        let entry = entries().await?.pop().unwrap();
        let problem = entry.problem.unwrap_or_default();
        assert_eq!(entry.status, "sent");
        assert!(
            problem.contains("05@example.test: ") && !problem.contains("01@example.test"),
            "{problem}"
        );

        Ok(())
    })
    .await
}

/// Nobody else can bring it to the rest of them: the others would get it twice.
#[laravel::test]
async fn a_server_that_is_away_between_two_calls_is_called_again() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for greeting in ["421 4.3.2 shutting down", ""] {
            {
                let mut state = office.state();
                state.calls = 0;
                (state.most, state.in_a_call) = (Some(2), Some((2, "421 4.7.0 enough for one call")));
            }
            let theirs = office.clone();
            let away = async move {
                until(async || theirs.state().calls == 3).await;
                theirs.state().answers = [("GREETING", greeting)].into();
                sleep(Duration::from_secs(2)).await;
                theirs.state().answers.clear();
            };
            let (sent, ()) = tokio::join!(mail::to(some(12)).send(note("To many")), away);
            sent?;
            assert_eq!(whom(&office), some(12), "{greeting}");
            assert_eq!(entries().await?.pop().unwrap().problem, None);
        }

        Ok(())
    })
    .await
}

/// Nothing of the mail has left then, so it comes from the backup once, and the queue may try it again.
#[laravel::test]
async fn a_server_that_never_speaks_has_no_mail() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        let id = smtp(&office, json!({}), "").await?;
        choose(Some(id), None).await?;
        for step in ["GREETING", "DATA"] {
            office.state().answers = [(step, "...")].into();
            let code = note("Your code").with(otwdesign_admin::mail::Private);
            let error = mail::to("ada@example.test").send(code).await.unwrap_err().to_string();
            assert!(!error.contains("may have gone"), "{step}: {error}");
            let entry = entries().await?.pop().unwrap();
            assert_eq!(entry.status, "failed", "{step}");
        }

        // It says no, and never answers the goodbye.
        let began = Instant::now();
        office.state().answers = [("MAIL", "354 go on"), ("QUIT", "...")].into();
        let error = send("Hello").await.unwrap_err().to_string();
        assert!(
            error.contains("out of turn") && began.elapsed() < Duration::from_secs(3),
            "{error}"
        );

        Ok(())
    })
    .await
}

/// One customer's address in other letters keeps the mail from nobody but that customer.
#[laravel::test]
async fn an_address_in_letters_the_server_takes_none_of_is_left_out() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        mail::to("j\u{f6}rg@example.test")
            .bcc("ada@example.test")
            .send(note("Order"))
            .await?;
        assert_eq!(whom(&office), ["ada@example.test"]);
        let problem = entries().await?.pop().unwrap().problem.unwrap_or_default();
        assert!(
            problem.contains("Not to j\u{f6}rg@example.test: ") && problem.contains("plain letters"),
            "{problem}"
        );
        let error = mail::to("j\u{f6}rg@example.test")
            .send(note("Order"))
            .await
            .unwrap_err();
        assert!(laravel_queue::queue::delivery::refused(&error), "{error}");

        Ok(())
    })
    .await
}

/// A mail server takes a few calls at once and turns the others away. A contact form, say, could take
/// them all.
#[laravel::test]
async fn a_flood_of_mails_never_takes_a_servers_every_call() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({ "at_once": "" }), "").await?), None).await?;
        {
            let mut state = office.state();
            (state.room, state.pace) = (Some(3), Duration::from_millis(700));
        }
        let flood = futures_util::future::join_all((0..12).map(|_| send("Contact")));
        let code = async {
            sleep(Duration::from_millis(200)).await;
            let began = Instant::now();
            let code = note("Your code").with(otwdesign_admin::mail::Private);
            mail::to("ada@example.test").send(code).await.map(|_| began.elapsed())
        };
        let (sent, code) = tokio::join!(flood, code);
        assert!(code? < Duration::from_secs(2));
        assert!(sent.iter().all(Result::is_ok), "each has its turn");
        assert!(office.state().here.1 <= 3);

        // Another of the server's customers has its calls: a code is tried again, an ordinary mail isn't.
        office.state().room = Some(0);
        let theirs = async {
            sleep(Duration::from_millis(1_200)).await;
            office.state().room = Some(3);
        };
        let private = mail::to("ada@example.test").send(note("Your code").with(otwdesign_admin::mail::Private));
        let (ordinary, private, ()) = tokio::join!(send("Contact"), private, theirs);
        assert!(ordinary.unwrap_err().to_string().contains("too many calls"));
        private?;

        Ok(())
    })
    .await
}

/// One place is for ordinary mails then, and a slow server is no reason to leave a code behind it.
#[laravel::test]
async fn where_mails_go_one_at_a_time_a_code_goes_beside_them() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({ "at_once": "1" }), "").await?), None).await?;
        office.state().pace = Duration::from_secs(3);
        let code = async {
            sleep(Duration::from_millis(300)).await;
            let began = Instant::now();
            let code = note("Your code").with(otwdesign_admin::mail::Private);
            mail::to("ada@example.test").send(code).await.map(|_| began.elapsed())
        };
        let (one, two, code) = tokio::join!(send("One"), send("Two"), code);
        assert!(code? < Duration::from_secs(4));
        one?;
        two?;
        assert_eq!(office.state().here.1, 2, "ordinary ones go one after the other");

        Ok(())
    })
    .await
}

/// Whoever may name a file's address may name one that never answers.
#[laravel::test]
async fn a_file_that_never_comes_keeps_no_other_mail_waiting() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let called = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls = std::sync::Arc::clone(&called);
    tokio::spawn(async move {
        while let Ok((call, _)) = silent.accept().await {
            calls.lock().unwrap().push(call);
        }
    });
    let inside = format!("localhost:{},localhost:{port}", office.port);
    let app = with(&world).with_env("MAILER_HOSTS_INSIDE", inside).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        let flood = futures_util::future::join_all((0..12).map(|_| async move {
            let file = Attachment::from_url(format!("https://localhost:{port}/file.txt"));
            mail::to("ada@example.test")
                .send(note("Your export").attach(file))
                .await
        }));
        let others = async {
            sleep(Duration::from_millis(300)).await;
            let began = Instant::now();
            for _ in 0..5 {
                send("Contact").await?;
            }
            // Each that is fetched holds memory and a call to somebody's server.
            assert_eq!(called.lock().unwrap().len(), 4);
            Ok::<_, laravel::Error>(began.elapsed())
        };
        let (flood, others) = tokio::join!(flood, others);
        assert!(others? < Duration::from_secs(2));
        for sent in flood {
            let why = sent.unwrap_err().to_string();
            assert!(why.contains("file") && !why.contains("may have gone"), "{why}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_mails_id_is_of_the_domain_it_is_from() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for (from, domain) in [("", "example.test"), ("post@shop.example", "shop.example")] {
            settings(values! { from_address: from }).await?;
            send("Hello").await?;
            let head = office.taken()[0].head();
            let ids: Vec<&str> = head
                .lines()
                .filter(|line| line.to_lowercase().starts_with("message-id:"))
                .collect();
            assert_eq!(ids.len(), 1, "{head}");
            assert!(ids[0].ends_with(&format!("@{domain}>")), "{head}");
        }

        Ok(())
    })
    .await
}

/// A stranger may have named the address, in a form say. The framework's own reading of it follows it
/// anywhere.
#[laravel::test]
async fn a_file_named_by_an_address_is_fetched_from_the_public_internet_only() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = inside.local_addr().unwrap().port();
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        let export = |url: String| {
            mail::to("ada@example.test").send(
                Message::new()
                    .subject("Your export")
                    .text("x")
                    .html("<img src=\"cid:logo\">")
                    .embed("logo", Attachment::from_bytes("a picture", "logo.png"))
                    .attach(Attachment::from_url(url)),
            )
        };
        for host in ["localhost", "127.0.0.1", "[::1]", "2130706433", "169.254.169.254"] {
            let called = async { inside.accept().await.map(|_| ()) };
            tokio::select! {
                sent = export(format!("https://{host}:{port}/file.txt")) => {
                    let why = sent.unwrap_err().to_string();
                    assert!(why.contains("leads nowhere this site may go"), "{host}: {why}");
                }
                _ = called => panic!("{host} was called"),
            }
        }
        // Nor where a server outside sends it on to.
        let http = laravel::http::client::fake()
            .with(
                "https://files.example.com/moved",
                laravel::http::client::response()
                    .status(302)
                    .header("Location", &format!("https://localhost:{port}/file.txt")),
            )
            .with(
                "https://files.example.com/once",
                laravel::http::client::response()
                    .status(302)
                    .header("Location", "/file.txt"),
            )
            .with(
                "https://files.example.com/round",
                laravel::http::client::response()
                    .status(302)
                    .header("Location", "/round"),
            )
            .with(
                "https://files.example.com/file.txt",
                laravel::http::client::response().body("what it holds"),
            )
            .prevent_stray_requests();
        let why = export("https://files.example.com/moved".to_owned())
            .await
            .unwrap_err()
            .to_string();
        assert!(why.contains("leads nowhere this site may go"), "{why}");
        http.assert_sent_count(1);
        let why = export("https://files.example.com/round".to_owned())
            .await
            .unwrap_err()
            .to_string();
        assert!(why.contains("couldn't be fetched"), "{why}");
        http.assert_sent_count(1 + 4);
        assert!(office.taken().is_empty());

        export("https://files.example.com/once".to_owned()).await?;
        let taken = office.taken();
        let mime = &taken[0].mime;
        assert!(
            mime.contains("d2hhdCBpdCBob2xkcw==") && mime.contains("YSBwaWN0dXJl"),
            "{mime}"
        );
        assert!(
            mime.contains("multipart/related") && mime.contains("filename=\"once\""),
            "{mime}"
        );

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

/// The library writes every line it sends into the log at the level `debug` when some crate of
/// the application switches its `tracing` on, as this test's own manifest does: the password, in
/// base64, and the mail.
#[laravel::test]
async fn neither_a_password_nor_a_mail_is_in_the_log_at_any_level() -> laravel::Result<()> {
    use base64::Engine;

    keep_the_log();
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

    let lines = logged("").join("\n");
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
