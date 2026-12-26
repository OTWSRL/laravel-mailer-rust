//! The SMTP service against a mail server of the tests' own: what it says to the server, over
//! which connection, and what it makes of every way a server can fail.
#![cfg(feature = "smtp")]

mod common;

use std::time::{Duration, Instant};

use common::post_office::{Encryption, PostOffice};
use common::*;
use laravel::db::{self, values};
use laravel::mail::{self, Attachment, Message};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use otwdesign_admin::RegistersAdmin;
use otwdesign_admin::mail::{Line, Private};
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
        assert!(why.contains("wasn't done after 1"), "{why}");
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
        office.state().nobody = vec!["wrong@example.test".to_owned()];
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
        assert_eq!(entry.status, "partly");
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
            problem.contains("Perhaps not to 02@example.test, 03@example.test: ") && problem.contains("may have gone"),
            "{problem}"
        );
        office.state().silent_at = None;
        // One that ends the call at each address may have had too many calls, and says nothing of the address.
        office.state().answers = [("RCPT", "421 4.7.0 enough")].into();
        let why = mail::to(some(3)).send(note("To many")).await.unwrap_err().to_string();
        assert!(why.contains("ended the call") && !why.contains("broke"), "{why}");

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

/// Whoever writes an address into a form or a list keeps the mail from nobody else, whatever the server does there.
#[laravel::test]
async fn an_address_at_which_a_server_ends_the_call_is_left_to_the_end() -> laravel::Result<()> {
    let world = World::default();
    let (office, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&office, &other]).create();
    app.scope(async || {
        let main = smtp(&office, json!({}), "").await?;
        let backup = smtp_called("Other", &other, json!({}), "").await?;
        choose(Some(main), Some(backup)).await?;
        let (shop, stranger) = ("shop@example.test", "stranger@example.test");
        for last in ["421 4.7.0 come back later\r\n", ""] {
            office.state().ends_at = [(stranger, last)].into();
            for to in [[shop, stranger], [stranger, shop]] {
                office.state().calls = 0;
                mail::to(to).send(note("A question")).await?;
                assert_eq!(whom(&office), [shop], "{last:?} {to:?}");
                assert_eq!(office.state().calls, 3, "{last:?} {to:?}");
                assert_eq!(whom(&other), [stranger], "{last:?} {to:?}");
                let entry = entries().await?.pop().unwrap();
                let problem = entry.problem.unwrap_or_default();
                assert_eq!(entry.status, "sent", "{problem}");
                assert!(problem.contains("after 1 had it: The mail server"), "{problem}");
            }
            // With nobody else to bring it to, the backup has its turn at once.
            office.state().calls = 0;
            mail::to(stranger).send(note("An answer")).await?;
            assert_eq!((office.state().calls, whom(&other)), (1, vec![stranger.to_owned()]));
        }

        // Nor does an answer that is neither a yes nor a no lose whoever it said yes to before.
        {
            let mut state = office.state();
            (state.most, state.ends_at) = (Some(2), [(stranger, "220 what\r\n")].into());
        }
        let to = [some(3), vec![stranger.to_owned()]].concat();
        mail::to(to).send(note("A question")).await?;
        assert_eq!((whom(&office), whom(&other)), (some(3), vec![stranger.to_owned()]));
        office.state().most = None;

        // One it has asked to wait before that isn't at fault, and neither is whoever comes after.
        {
            let mut state = office.state();
            state.ends_at = [(stranger, "421 4.7.0 come back later\r\n")].into();
            state.not_yet = [("00@example.test", 99)].into();
        }
        mail::to(["00@example.test", stranger, shop])
            .send(note("A question"))
            .await?;
        assert_eq!(whom(&office), [shop]);
        assert_eq!(whom(&other), ["00@example.test", stranger]);
        office.state().not_yet.clear();

        choose(Some(main), None).await?;
        // Postfix ends a call after twenty addresses that don't exist, and after one when it has much to do.
        office.state().ends_at.clear();
        for (most, wrong, right) in [
            (20, 19, 30),
            (20, 20, 30),
            (20, 21, 30),
            (20, 45, 30),
            (1, 1, 3),
            (1, 3, 1),
        ] {
            let gone: Vec<String> = (0..wrong).map(|nth| format!("gone{nth:02}@example.test")).collect();
            {
                let mut state = office.state();
                (state.most_wrong, state.nobody) = (Some(most), gone.clone());
            }
            for to in [
                [some(right), gone.clone()].concat(),
                [gone.clone(), some(right)].concat(),
            ] {
                mail::to(to).send(note("To a list")).await?;
                assert_eq!(
                    whom(&office),
                    some(right),
                    "{wrong} are gone, and it hangs up after {most}"
                );
                let entry = entries().await?.pop().unwrap();
                let problem = entry.problem.unwrap_or_default();
                assert_eq!(entry.status, "partly");
                assert_eq!(problem.matches("gone").count(), wrong, "{problem}");
            }
        }

        Ok(())
    })
    .await
}

/// A no for good is one tomorrow, too. The queue would ask again for a mail that a stranger's wrong address is on, and
/// keep it with its files.
#[laravel::test]
async fn whom_a_server_takes_nothing_for_ever_gets_no_mail_later() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office)
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for (answer, later) in [
            ("550 5.1.1 nobody is there", 0),
            ("550 no such user", 0),
            ("554 5.7.1 not from you", 0),
            ("450 4.1.2 there is no such domain", 1),
        ] {
            {
                let mut state = office.state();
                state.not_yet = [("stranger@example.test", 99)].into();
                state.answers = [("EARLY", answer)].into();
            }
            mail::to("shop@example.test")
                .cc("stranger@example.test")
                .send(note("A question"))
                .await?;
            assert_eq!(whom(&office), ["shop@example.test"], "{answer}");
            assert_eq!(entries().await?.pop().unwrap().status, "partly", "{answer}");
            assert_eq!(rows("jobs").await?, later, "{answer}");
        }

        Ok(())
    })
    .await
}

/// A server that ends each call after a few of them says nothing about whoever was next. Where mails go at once, no
/// queue would bring it to them later.
#[laravel::test]
async fn everybody_gets_the_mail_from_a_server_that_hangs_up_after_a_few() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office)
        .with_env("QUEUE_CONNECTION", "sync")
        .create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for last in ["421 4.5.3 enough for one call\r\n", ""] {
            for (most, many) in [(1, 10), (2, 10), (2, 40), (3, 60)] {
                office.state().hangs_up_after = Some((most, last));
                mail::to(some(many)).send(note("To many")).await?;
                assert_eq!(whom(&office), some(many), "{most} in a call, {last:?}");
                assert_eq!(entries().await?.pop().unwrap().status, "sent");
            }
            // One at whom it ends each call is still left out, and nobody else.
            {
                let mut state = office.state();
                state.hangs_up_after = Some((1, last));
                state.ends_at = [("stranger@example.test", last)].into();
            }
            let to = [vec!["stranger@example.test".to_owned()], some(6)].concat();
            mail::to(to).send(note("To many")).await?;
            assert_eq!(whom(&office), some(6), "{last:?}");
            office.state().ends_at.clear();
        }

        Ok(())
    })
    .await
}

/// However many addresses of a list are wrong, whoever is there gets the mail, as long as there is time. What one server
/// said of them the next is asked about last.
#[laravel::test]
async fn many_wrong_addresses_keep_a_mail_from_nobody() -> laravel::Result<()> {
    let world = World::default();
    let (office, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&office, &other]).create();
    app.scope(async || {
        let main = smtp(&office, json!({}), "").await?;
        let backup = smtp_called("Other", &other, json!({}), "").await?;
        choose(Some(main), None).await?;
        for (most, wrong) in [(1, 14), (2, 25), (20, 210)] {
            let gone: Vec<String> = (0..wrong).map(|nth| format!("gone{nth:03}@example.test")).collect();
            for one in [&office, &other] {
                let mut state = one.state();
                (state.most_wrong, state.nobody) = (Some(most), gone.clone());
            }
            for to in [[some(2), gone.clone()].concat(), [gone.clone(), some(2)].concat()] {
                mail::to(to).send(note("To a list")).await?;
                assert_eq!(whom(&office), some(2), "{wrong} are gone, and it hangs up after {most}");
                assert_eq!(entries().await?.pop().unwrap().status, "partly");
            }
        }

        // At each of these both servers end the call. There are too many of them for one server's time.
        choose(Some(main), Some(backup)).await?;
        let strangers: Vec<&'static str> = (0..60).map(|nth| &*format!("s{nth:02}@example.test").leak()).collect();
        for one in [&office, &other] {
            let mut state = one.state();
            (state.most_wrong, state.nobody) = (None, Vec::new());
            state.ends_at = strangers
                .iter()
                .map(|one| (*one, "421 4.7.0 come back later\r\n"))
                .collect();
        }
        let to = [strangers.iter().map(|one| (*one).to_owned()).collect(), some(2)].concat();
        mail::to(to).send(note("To a list")).await?;
        let mut had = [whom(&office), whom(&other)].concat();
        had.sort();
        assert_eq!(had, some(2));

        Ok(())
    })
    .await
}

/// A server that takes the text for some and refuses it for others says nothing about their addresses.
#[laravel::test]
async fn a_text_that_a_server_refuses_for_some_goes_to_them_through_the_backup() -> laravel::Result<()> {
    let world = World::default();
    let (office, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&office, &other]).create();
    app.scope(async || {
        let main = smtp(&office, json!({}), "").await?;
        let backup = smtp_called("Other", &other, json!({}), "").await?;
        choose(Some(main), Some(backup)).await?;
        {
            let mut state = office.state();
            (state.most, state.refuses_from) = (Some(2), Some((2, "554 5.6.0 spam")));
        }
        mail::to(some(9)).send(note("To a list")).await?;
        assert_eq!((whom(&office), whom(&other)), (some(2), some(9)[2..].to_vec()));
        let entry = entries().await?.pop().unwrap();
        assert_eq!(entry.status, "sent", "{:?}", entry.problem);

        Ok(())
    })
    .await
}

/// Whatever becomes of a server in the middle of a mail, the backup brings it to those who are still without it.
#[laravel::test]
async fn a_server_that_goes_away_in_the_middle_leaves_the_others_to_the_backup() -> laravel::Result<()> {
    let world = World::default();
    let (office, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&office, &other]).create();
    app.scope(async || {
        let main = smtp(&office, json!({}), "").await?;
        let backup = smtp_called("Other", &other, json!({}), "").await?;
        choose(Some(main), Some(backup)).await?;
        let list = |private: bool| {
            let message = if private {
                note("To a list").with(otwdesign_admin::mail::Private)
            } else {
                note("To a list")
            };
            // Hidden, but for the first.
            mail::to("00@example.test").bcc(some(9)[1..].to_vec()).send(message)
        };
        for (private, last) in [
            (false, "451 4.3.2 enough for today"),
            (true, "421 4.3.2 shutting down"),
            (true, "554 5.7.1 enough for ever"),
        ] {
            {
                let mut state = office.state();
                (state.most, state.in_a_call) = (Some(2), Some((2, last)));
                // Whoever comes for a second call finds nobody.
                state.calls_in_all = Some(1);
                state.calls = 0;
            }
            list(private).await?;
            assert_eq!(whom(&office), some(2), "{private} {last}");
            assert_eq!(whom(&other), some(9)[2..], "{private} {last}");
            let entry = entries().await?.pop().unwrap();
            assert_eq!((entry.status.as_str(), entry.connection_id), ("sent", Some(backup)));
        }
        for private in [false, true] {
            // Of two of them nobody can tell whether they have it.
            {
                let mut state = office.state();
                (state.in_a_call, state.silent_at, state.calls_in_all) = (None, Some(2), None);
            }
            list(private).await?;
            assert_eq!(whom(&office), some(9), "{private}");
            assert_eq!(whom(&other), some(4)[2..], "{private}");
        }

        Ok(())
    })
    .await
}

/// A mail for those who are left ends without a failed job only when it is their address that every connection says no to,
/// and when the log says so. What a server says of itself it says to everybody, and whoever runs the site has to hear of
/// that.
#[laravel::test]
async fn a_mail_for_those_who_are_left_is_a_failed_job_unless_it_is_their_address() -> laravel::Result<()> {
    let world = World::default();
    let (office, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&office, &other])
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    let not_yet = "450 4.2.0 come back in a while";
    let works = async |seconds: &[i64]| {
        for one in seconds {
            app.travel(one.seconds());
            app.command("queue:work --stop-when-empty").await;
        }
    };
    let failed = async || rows("failed_jobs").await;
    // What the server says later, and to whom, whether there is a backup and what it says, whether a log is kept.
    for (whom, later, backup, keeps_log, jobs) in [
        ("ada@example.test", not_yet, None, true, 0),
        ("ada@example.test", "550 5.1.1 nobody is there", None, true, 0),
        ("ada@example.test", "450 not now", None, true, 0),
        ("ada@example.test", not_yet, Some(not_yet), true, 0),
        // Nobody would hear of it.
        ("ada@example.test", not_yet, None, false, 1),
        ("ada@example.test", "550 5.1.1 nobody is there", None, false, 1),
        (
            "ada@example.test",
            not_yet,
            Some("451 4.3.0 queue file write error"),
            true,
            1,
        ),
        (
            "ada@example.test",
            "550 5.1.1 nobody is there",
            Some("451 4.3.0 queue file write error"),
            true,
            1,
        ),
        ("", "451 4.3.0 queue file write error", None, true, 1),
        ("", "452 4.3.1 insufficient system storage", None, true, 1),
        ("", "450 4.7.1 client host rejected", None, true, 1),
        ("", "554 5.7.1 client host blocked", None, true, 1),
        ("", "450 4.1.8 the sender's domain isn't found", None, true, 1),
        ("", "451 error in processing", None, true, 1),
        ("", "554 no", None, true, 1),
    ] {
        let case = format!("{whom:?} {later} {backup:?} {keeps_log}");
        app.scope(async || {
            for table in ["mailer_log", "failed_jobs", "mailer_connections"] {
                db::table(table).delete().await?;
            }
            settings(values! { keeps_log: keeps_log }).await?;
            office.state().says_at = [("ada@example.test", not_yet)].into();
            let spare = match backup {
                Some(says) => {
                    other.state().says_at = [("", says)].into();
                    Some(smtp_called("Spare", &other, json!({}), "").await?)
                }
                None => None,
            };
            choose(Some(smtp(&office, json!({}), "").await?), spare).await?;
            mail::to("shop@example.test")
                .cc("ada@example.test")
                .send(note("A question"))
                .await
                .map(drop)
        })
        .await?;
        office.state().says_at = [(whom, later)].into();
        works(&[16, 11, 61, 200]).await;
        app.scope(async || {
            assert_eq!((rows("jobs").await?, failed().await?), (0, jobs), "{case}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// A queue may stand still for minutes, and somebody may have it try what failed once more.
#[laravel::test]
async fn a_mail_for_those_who_are_left_has_all_its_tries_whenever_they_come() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office)
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    let stands = async || {
        app.scope(async || {
            let one = entries().await?.pop().expect("an entry");

            Ok::<_, laravel::Error>((one.status, one.tries, rows("failed_jobs").await?))
        })
        .await
    };
    app.scope(async || choose(Some(smtp(&office, json!({}), "").await?), None).await)
        .await?;
    for late in [16_i64, 61, 600] {
        office.state().says_at = [("ada@example.test", "450 4.2.0 come back in a while")].into();
        app.scope(async || {
            let mail = mail::to("shop@example.test").cc("ada@example.test");
            mail.send(note("A question")).await.map(drop)
        })
        .await?;
        for (nth, seconds) in [late, 11, 61].into_iter().enumerate() {
            assert_eq!(whom(&office).len(), usize::from(nth == 0), "{late}");
            if nth == 2 {
                office.state().says_at.clear();
            }
            app.travel(seconds.seconds());
            app.command("queue:work --stop-when-empty").await;
        }
        assert_eq!(whom(&office), ["ada@example.test"], "{late}");
        assert_eq!(stands().await?, ("sent".to_owned(), 3, 0), "{late}");
    }

    // The server was away, and somebody has the failed mail tried again by hand: it stays theirs.
    app.scope(async || {
        office.state().says_at = [("ada@example.test", "450 4.2.0 come back in a while")].into();
        let mail = mail::to("shop@example.test").cc("ada@example.test");
        mail.send(note("A question")).await.map(drop)
    })
    .await?;
    office.state().says_at = [("", "451 4.3.0 queue file write error")].into();
    for seconds in [16, 11, 61] {
        app.travel(seconds.seconds());
        app.command("queue:work --stop-when-empty").await;
    }
    assert_eq!(stands().await?, ("failed".to_owned(), 3, 1));
    office.state().says_at = [("ada@example.test", "450 4.2.0 come back in a while")].into();
    app.command("queue:retry all").await.assert_successful();
    for seconds in [1, 11, 61] {
        app.travel(seconds.seconds());
        app.command("queue:work --stop-when-empty").await;
    }
    assert_eq!(stands().await?, ("failed".to_owned(), 6, 1));

    Ok(())
}

/// A server that ends a call at one address says nothing of the site, so the other mails go on.
#[laravel::test]
async fn nobody_rests_for_an_address_at_which_a_server_ends_the_call() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        // Two at once: at a server that says so of the site, the second would wait for what the first one hears.
        office.state().pace = Duration::from_millis(600);
        for answer in ["421 4.7.0 come back later\r\n", "432 4.7.12 come back later\r\n"] {
            office.state().ends_at = [("stranger@example.test", answer)].into();
            let strange = mail::to("stranger@example.test").send(note("A question"));
            let order = async {
                sleep(Duration::from_millis(250)).await;
                let began = Instant::now();
                let (one, other) = tokio::join!(send("An order"), send("Another"));
                one?;
                other?;

                Ok::<_, laravel::Error>(began.elapsed())
            };
            let (strange, order) = tokio::join!(strange, order);
            assert!(strange.is_err());
            let took = order?;
            assert!(
                took < Duration::from_millis(1_000),
                "{answer}: the orders took {took:?}"
            );
            // Nor does the one mail call the server again and again. It asks once more, and leaves the rest to the queue.
            assert_eq!(std::mem::take(&mut office.state().calls), 4, "{answer}");
        }

        // With one to several each is asked about once more after the others, and then left to the queue.
        office.state().ends_at = [("stranger@example.test", "421 4.7.0 come back later\r\n")].into();
        mail::to(["ada@example.test", "stranger@example.test"])
            .send(note("To two"))
            .await?;
        assert_eq!(std::mem::take(&mut office.state().calls), 3);
        let answer = "421 4.7.0 come back later\r\n";
        office.state().ends_at = [("stranger@example.test", answer), ("another@example.test", answer)].into();
        let nobody = mail::to(["another@example.test", "stranger@example.test"]).send(note("To two"));
        assert!(nobody.await.is_err());
        assert_eq!(std::mem::take(&mut office.state().calls), 4);

        // A server under load says so once, with a number or without a word. Nobody tries a mail again that came by no
        // queue, and whoever waits for a code has no time for one.
        office.state().pace = Duration::ZERO;
        for answer in ["421 4.3.2 not accepting messages\r\n", ""] {
            for private in [false, true] {
                office.state().ends_at = [("ada@example.test", answer)].into();
                let mail = if private {
                    note("Hello").with(Private)
                } else {
                    note("Hello")
                };
                let again = async {
                    sleep(Duration::from_millis(250)).await;
                    office.state().ends_at.clear();
                };
                let (sent, ()) = tokio::join!(mail::to("ada@example.test").send(mail), again);
                sent?;
                assert_eq!(std::mem::take(&mut office.state().calls), 2, "{answer:?}, {private}");
            }
        }

        Ok(())
    })
    .await
}

/// A server that says once that it has too much to do has all but one mail rest. As soon as it takes that one, the others
/// go, and not one after the other.
#[laravel::test]
async fn as_soon_as_a_server_takes_a_mail_again_all_go() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({ "at_once": "20" }), "").await?), None).await?;
        {
            let mut state = office.state();
            state.pace = Duration::from_millis(200);
            state.answers = [("MAIL", "421 4.3.2 too many calls")].into();
        }
        let orders = async {
            sleep(Duration::from_millis(100)).await;
            office.state().answers.clear();
            let began = Instant::now();
            let orders = futures_util::future::join_all((0..8).map(|_| send("An order"))).await;

            (orders, began.elapsed())
        };
        let (first, (orders, took)) = tokio::join!(send("The first"), orders);
        first?;
        assert!(orders.iter().all(Result::is_ok));
        assert!(took < Duration::from_millis(850), "{took:?}");

        Ok(())
    })
    .await
}

/// A mail to many takes its time. When there is no more, those who have it don't get it from the backup, and the
/// others do.
#[laravel::test]
async fn a_mail_that_went_to_some_in_time_goes_to_the_others_alone() -> laravel::Result<()> {
    let world = World::default();
    let (slow, other) = (PostOffice::open().await, PostOffice::open().await);
    let app = with_offices(&world, [&slow, &other])
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    app.scope(async || {
        let main = smtp(&slow, json!({}), "").await?;
        choose(Some(main), Some(smtp_called("Other", &other, json!({}), "").await?)).await?;
        {
            let mut state = slow.state();
            (state.most, state.pace) = (Some(1), Duration::from_millis(1_700));
        }
        // A private one isn't waited for longer than six seconds.
        let code = note("To many").with(otwdesign_admin::mail::Private);
        mail::to(some(6)).send(code).await?;
        sleep(Duration::from_secs(2)).await;
        // The backup brings it to the others. Of the one whose copy was under way nobody can tell, so they may have two.
        let (first, second) = (whom(&slow), whom(&other));
        assert!((3..=4).contains(&first.len()), "{first:?}");
        assert_eq!(second, some(6)[3..], "{first:?}");
        let entry = entries().await?.pop().unwrap();
        let problem = entry.problem.unwrap_or_default();
        assert_eq!(entry.status, "sent");
        assert!(
            problem.contains("after 3 had it: There was no time left") && !problem.contains("Not to"),
            "{problem}"
        );

        // Without a backup those whose copy wasn't on its way get a mail of their own.
        choose(Some(main), None).await?;
        slow.state().pace = Duration::from_millis(3_400);
        let code = note("To many").with(otwdesign_admin::mail::Private);
        mail::to(some(6)).send(code).await?;
        let entry = entries().await?.pop().unwrap();
        let problem = entry.problem.unwrap_or_default();
        assert_eq!(entry.status, "partly");
        assert!(
            problem.contains("Perhaps not to 03@example.test: There was no time left for this address, so it may not")
                && problem.contains("Not to 04@example.test, 05@example.test: It wasn't asked about")
                && problem.contains("waits in the queue `default` for those without it (2 of 3)"),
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

/// A server that starts anew is away for some seconds, and one that is asked all the time doesn't come back sooner.
#[laravel::test]
async fn a_server_that_is_away_is_called_at_longer_and_longer_intervals() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        {
            let mut state = office.state();
            (state.most, state.in_a_call) = (Some(2), Some((2, "421 4.7.0 enough for one call")));
            state.calls_in_all = Some(1);
        }
        mail::to(some(4)).send(note("To many")).await?;
        assert_eq!(whom(&office), some(2));
        let called_at = office.state().called_at.clone();
        let between: Vec<u64> = called_at
            .windows(2)
            .map(|two| (two[1] - two[0]).as_millis() as u64 / 500)
            .collect();
        // Half a second, one, two, four, eight, and no call after that.
        assert_eq!(between, [0, 2, 4, 8, 16]);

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

/// The name of a line counts when the application said it at its start. Whatever words a visitor can have a page write
/// there or into a subject, a page with a name waits for one of theirs.
#[laravel::test]
async fn a_line_whose_name_a_visitor_wrote_is_none() -> laravel::Result<()> {
    /// Another package's own type of the name.
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct Own(String);
    impl mail::TransportOption for Own {
        const NAME: &'static str = "mail.line";
    }

    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office)
        .with_services(|app| {
            app.admin().mail_line("shop.orders");
        })
        .create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({ "at_once": "3" }), "").await?), None).await?;
        office.state().pace = Duration::from_millis(200);
        let flood = |is_private: bool| {
            for nth in 0..120 {
                let message = note(&format!("{} wrote", "x".repeat(nth))).with(Own(format!("contact.{nth}")));
                let message = if is_private { message.with(Private) } else { message };
                laravel::task::spawn(async move { mail::to(format!("s{nth}@example.test")).send(message).await });
            }
        };
        flood(true);
        flood(false);
        until(async || !office.taken().is_empty()).await;
        for is_private in [true, false] {
            for nth in 0..4 {
                let order = note("Your order").with(Line::of("shop.orders"));
                let order = if is_private { order.with(Private) } else { order };
                let begun = Instant::now();
                mail::to(format!("ada{nth}@example.test")).send(order).await?;
                assert!(
                    begun.elapsed() < Duration::from_secs(3),
                    "{is_private}: {:?}",
                    begun.elapsed()
                );
            }
        }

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
            let code = a_code();
            mail::to("ada@example.test").send(code).await.map(|_| began.elapsed())
        };
        let (sent, code) = tokio::join!(flood, code);
        assert!(code? < Duration::from_secs(2));
        assert!(sent.iter().all(Result::is_ok), "each has its turn");
        assert!(office.state().here.1 <= 3);

        // Another of the server's customers has its calls for a moment: then each is tried again.
        office.state().room = Some(0);
        let theirs = async {
            sleep(Duration::from_millis(1_200)).await;
            office.state().room = Some(3);
        };
        let code = mail::to("ada@example.test").send(a_code());
        let (ordinary, code, ()) = tokio::join!(send("Contact"), code, theirs);
        ordinary?;
        code?;

        // For good: an ordinary one has five tries, with its place, and gives up.
        office.state().room = Some(0);
        let began = Instant::now();
        let error = send("Contact").await.unwrap_err().to_string();
        assert!(error.contains("too many calls"), "{error}");
        assert!(began.elapsed() < Duration::from_millis(5_500), "{:?}", began.elapsed());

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
            let code = a_code();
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

/// Whoever may name a file's address may name one inside. The servers that are named there are named for mail.
#[laravel::test]
async fn a_file_is_fetched_from_no_server_inside_not_even_a_named_one() -> laravel::Result<()> {
    let world = World::default();
    let office = PostOffice::open().await;
    let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = inside.local_addr().unwrap().port();
    let named = format!("localhost:{},localhost:{port},127.0.0.1:{port}", office.port);
    let app = with(&world).with_env("MAILER_HOSTS_INSIDE", named).create();
    app.scope(async || {
        choose(Some(smtp(&office, json!({}), "").await?), None).await?;
        for host in ["localhost", "127.0.0.1"] {
            let file = Attachment::from_url(format!("https://{host}:{port}/salaries.txt"));
            let sent = mail::to("ada@example.test").send(note("Your export").attach(file));
            tokio::select! {
                sent = sent => {
                    let why = sent.unwrap_err().to_string();
                    assert!(why.contains("leads nowhere this site may go"), "{host}: {why}");
                }
                _ = inside.accept() => panic!("{host} was called"),
            }
        }
        send("Hello").await?;
        assert_eq!(office.taken().len(), 1, "the mail server that was named is reached");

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
