//! A mail to several people: each address is a delivery of its own. Whoever has the mail isn't sent it again, and nobody
//! else's address keeps it from the others.

mod common;

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use common::post_office::PostOffice;
use common::*;
use laravel::db;
use laravel::http::client::{self, response};
use laravel::mail::{self, Address, Attachment, Message, SentMessage};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use otwdesign_admin::mail::Private;
use otwdesign_mailer::{Failure, Letter, Settings};
use serde_json::{Value, json};

/// What the services of a test brought, each time to whom, and which of their ways the test is at.
struct Carried {
    way: usize,
    was_busy: bool,
    to: Vec<Vec<String>>,
    /// What the mails said, and where each of them stood.
    said: Vec<(String, [usize; 3])>,
}

static CARRIED: Mutex<Carried> = Mutex::new(NOTHING);

const NOTHING: Carried = Carried {
    way: 0,
    was_busy: false,
    to: Vec::new(),
    said: Vec::new(),
};

/// The tests of this file share it, so each is alone while it runs, and finds nothing of the one before.
async fn alone() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let alone = ONE_AT_A_TIME.lock().await;
    *carried() = NOTHING;

    alone
}

fn carried() -> MutexGuard<'static, Carried> {
    CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whom it brought the mail since the last question.
fn brought() -> Vec<Vec<String>> {
    std::mem::take(&mut carried().to)
}

fn names(addresses: &[&Address]) -> Vec<String> {
    addresses.iter().map(|one| one.email().to_owned()).collect()
}

fn list(many: usize) -> Vec<String> {
    (0..many).map(|nth| format!("{nth:02}@example.test")).collect()
}

const WAYS: [&str; 6] = ["refused", "not now", "left out", "nobody knows", "taken", "taken later"];

/// Coop brings it to whoever may be seen and is tired then. Barn is asked for each hidden one alone, and doesn't take it
/// to one of them.
fn one_is_not_taken(settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    letter.handing_over();
    let all: Vec<&Address> = letter.recipients().collect();
    if settings.get("loft") == "Coop" {
        letter.went_to_all_but(letter.bcc());
        carried().to.push(names(&all[..all.len() - letter.bcc().len()]));
        return Err(Failure::not_now("The pigeons are tired."));
    }
    assert!(
        all.len() == 1 && letter.to().len() == 1,
        "hidden ones never see one another"
    );
    if all[0].email() == "02@example.test" {
        let refused = Failure::refused("Barn refused the mail.").numbered("HTTP", 422);
        let way = carried().way;
        match WAYS[way] {
            "refused" => return Err(refused),
            "not now" => return Err(Failure::not_now("Barn can't take it now.").numbered("HTTP", 403)),
            "nobody knows" => return Err(Failure::not_known("Barn failed.").numbered("HTTP", 500)),
            "taken later" if !std::mem::replace(&mut carried().was_busy, true) => {
                return Err(Failure::busy("Barn was asked too often.").numbered("HTTP", 429));
            }
            "left out" => {
                letter.left_out(all[0], &refused);
                return Ok(SentMessage::default());
            }
            _ => {}
        }
    }
    carried().to.push(names(&all));

    Ok(SentMessage::default())
}

/// What a service says of one hidden recipient says nothing of the next: each has a turn.
#[laravel::test]
async fn one_hidden_recipient_who_is_turned_down_holds_up_no_other() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(one_is_not_taken);
    let app = with(&world).create();
    app.scope(async || {
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        for (way, said) in WAYS.iter().enumerate() {
            choose(Some(coop), Some(barn)).await?;
            carried().way = way;
            let is_taken = said.starts_with("taken");
            mail::to("shop@example.test").bcc(list(6)).send(note("News")).await?;
            let mut all = brought().concat();
            all.sort();
            let mut expected = [list(6), vec!["shop@example.test".to_owned()]].concat();
            expected.retain(|one| one != "02@example.test" || is_taken);
            assert_eq!(all, expected, "{said}");
            let entry = entries().await?.pop().expect("an entry");
            let problem = entry.problem.unwrap_or_default();
            if is_taken {
                assert_eq!(entry.status, "sent", "{problem}");
            } else {
                assert_eq!(entry.status, "partly", "{said}: {problem}");
                assert!(
                    problem.contains(if said.starts_with("nobody") {
                        "Barn: Perhaps not to 02@example.test: Barn"
                    } else {
                        "Barn: Not to 02@example.test: Barn"
                    }),
                    "{said}: {problem}"
                );
                assert_eq!(problem.matches("@example.test").count(), 1, "{said}: {problem}");
            }

            // A mail to hidden ones alone goes to each of them in the same way, from the first connection on.
            choose(Some(barn), None).await?;
            carried().was_busy = false;
            mail::to(Vec::<String>::new()).bcc(list(6)).send(note("News")).await?;
            let mut all = brought().concat();
            all.sort();
            expected.retain(|one| one != "shop@example.test");
            assert_eq!(all, expected, "{said}");
        }

        Ok(())
    })
    .await
}

/// Coop is down after the first address. Barn takes the mail for everybody.
fn down_after_one(settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<&Address> = letter.recipients().collect();
    if settings.get("loft") == "Coop" {
        letter.left_out(all[0], &Failure::not_now("Coop broke off at this address."));
        return Err(Failure::not_now("Coop is down."));
    }
    carried().to.push(names(&all));

    Ok(SentMessage::default())
}

/// What went wrong at an address may go wrong there again, and then the others have the mail already.
#[laravel::test]
async fn the_next_connection_is_asked_last_about_whoever_was_turned_down() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(down_after_one);
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), Some(loft("Barn").await?)).await?;
        mail::to(list(2)).cc("02@example.test").send(note("News")).await?;
        assert_eq!(brought(), [["01@example.test", "02@example.test", "00@example.test"]]);

        Ok(())
    })
    .await
}

/// Coop breaks off at one of the hidden ones, and Barn is closed.
fn broken_off_at_one(settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<&Address> = letter.recipients().collect();
    if settings.get("loft") == "Barn" {
        return Err(Failure::not_now("Barn is closed."));
    }
    letter.handing_over();
    if all[0].email() == "01@example.test" {
        return Err(Failure::not_known("Coop broke off."));
    }
    carried().to.push(names(&all));

    Ok(SentMessage::default())
}

/// Nobody knows of the one a connection broke off at, so that one isn't sent it again, whatever the next connection
/// says. Whoever would have been next is named and gets it later.
#[laravel::test]
async fn hidden_recipients_whose_turn_didnt_come_get_the_mail_later() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(broken_off_at_one);
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        let (coop, barn) = (loft("Coop").await?, loft("Barn").await?);
        for backup in [None, Some(barn)] {
            choose(Some(coop), backup).await?;
            mail::to(Vec::<String>::new()).bcc(list(4)).send(note("News")).await?;
            assert_eq!(brought(), [["00@example.test"]]);
            let entry = entries().await?.pop().expect("an entry");
            let problem = entry.problem.unwrap_or_default();
            assert_eq!(entry.status, "partly", "{problem}");
            assert!(
                problem.contains("waits in the queue `default` for those without it (2 of "),
                "{problem}"
            );
            for left in &list(4)[1..] {
                assert!(problem.contains(left), "{problem}");
            }
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.travel(1.minutes());
    app.command("queue:work --stop-when-empty").await;
    let later = [["02@example.test"], ["03@example.test"]];
    assert_eq!(brought(), [later, later].concat());

    Ok(())
}

/// Two at a time, in a second and a half, and then it was asked too often.
fn busy_after_two(_: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<&Address> = letter.recipients().collect();
    let (two, others) = all.split_at(all.len().min(2));
    std::thread::sleep(Duration::from_millis(1_500));
    carried().to.push(names(two));
    letter.went_to_all_but(others.iter().copied());
    if others.is_empty() {
        return Ok(SentMessage::default());
    }

    Err(Failure::busy("The pigeons were asked too often.").numbered("HTTP", 429))
}

/// A mail is tried again for five seconds, and for as long again whenever somebody more has it.
#[laravel::test]
async fn a_mail_that_gets_on_is_tried_again_until_all_have_it() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(busy_after_two);
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        mail::to(list(8)).send(note("News")).await?;
        assert_eq!(brought().concat(), list(8));
        assert_eq!(entries().await?.pop().expect("an entry").status, "sent");

        Ok(())
    })
    .await
}

/// Two for a call, and it ends the call at the third.
fn two_at_a_time(_: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let all: Vec<&Address> = letter.recipients().collect();
    let (two, others) = all.split_at(all.len().min(2));
    letter.handing_over();
    carried().to.push(names(two));
    let files: Vec<(&str, &str)> = letter
        .attachments()
        .iter()
        .map(|one| (one.file_name(), one.mime_type()))
        .collect();
    let is_private = matches!(letter.option::<Private>(), Ok(Some(_)));
    carried().said.push((
        format!(
            "{} {:?} {} {:?} {:?} {:?} {files:?} {is_private}",
            letter.from(),
            letter.reply_to(),
            letter.subject(),
            letter.text(),
            letter.html(),
            letter.headers()
        ),
        [letter.to().len(), letter.cc().len(), letter.bcc().len()],
    ));
    letter.went_to_all_but(others.iter().copied());
    if others.is_empty() {
        return Ok(SentMessage::default());
    }

    Err(match carried().way {
        0 => Failure::not_now("The pigeons are tired."),
        1 => {
            letter.handing_over();
            Failure::not_known("The pigeons didn't come back.")
        }
        _ => Failure::refused("The pigeons want no more of this."),
    })
}

/// Whoever stands on a mail twice, in whatever letters, has it once.
#[laravel::test]
async fn whoever_stands_on_a_mail_twice_has_it_once() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(two_at_a_time);
    let app = with(&world).with_env("QUEUE_CONNECTION", "sync").create();
    app.scope(async || {
        carried().way = 0;
        choose(Some(loft("Coop").await?), Some(loft("Barn").await?)).await?;
        let twice = Address::new("ADA@example.test").with_name("Ada");
        mail::to(["ada@example.test", "bo@bücher.test"])
            .cc(vec![twice, Address::new("cy@example.test")])
            .bcc(["bo@xn--bcher-kva.test", "Bo@Bücher.test", "cy@example.test"])
            .send(note("News"))
            .await?;
        assert_eq!(
            brought(),
            [
                vec!["ada@example.test", "bo@xn--bcher-kva.test"],
                vec!["cy@example.test"]
            ]
        );
        let entry = entries().await?.pop().expect("an entry");
        assert_eq!(
            (entry.status.as_str(), entry.problem.as_deref()),
            ("sent", Some("Coop, after 2 had it: The pigeons are tired."))
        );

        // One that only looks like another is somebody else's: whoever types it into a form can't take the shop's place.
        for typed in [
            "\u{200b}shop@example.test",
            "s\u{ad}hop@example.test",
            "\u{212a}@example.test",
        ] {
            let own = if typed.contains('p') {
                "shop@example.test"
            } else {
                "k@example.test"
            };
            mail::to(typed).bcc(own).send(note("An order")).await?;
            assert_eq!(brought(), [[typed, own]]);
        }

        Ok(())
    })
    .await
}

/// On SQLite a sender who is inside a transaction holds the only connection that writes: the queue could take nothing
/// before its end, and the sender would wait for the queue.
#[laravel::test]
async fn inside_a_transaction_nobody_waits_for_a_queue_that_waits_for_them() -> laravel::Result<()> {
    if database().0 != "sqlite" {
        left_out("a queue takes jobs there while a transaction goes on");
        return Ok(());
    }
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(not_the_stranger);
    let app = apart(&world, "in_a_transaction", |app| {
        app.with_env("QUEUE_CONNECTION", "database")
    })
    .await;
    app.scope(async || {
        carried().way = 0;
        choose(Some(loft("Coop").await?), None).await?;
        let began = std::time::Instant::now();
        db::transaction(async |_| {
            mail::to("shop@example.test")
                .cc("stranger@example.test")
                .send(note("An invoice"))
                .await
                .map(drop)
        })
        .await?;
        assert!(began.elapsed() < Duration::from_millis(1_500), "{:?}", began.elapsed());
        assert_eq!(rows("jobs").await?, 0);
        let problem = entries().await?.pop().expect("an entry").problem.unwrap_or_default();
        assert!(problem.contains("Not to stranger@example.test"), "{problem}");
        assert!(!problem.contains("may still come"), "{problem}");

        Ok(())
    })
    .await
}

fn not_the_stranger(_: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
    let addresses: Vec<&Address> = letter.recipients().collect();
    carried().to.push(names(&addresses));
    let way = carried().way;
    let tries = carried().to.len();
    let is_strange = |one: &&&Address| one.email() == "stranger@example.test";
    let why = match way {
        0 => Failure::not_now("Its server says nothing."),
        1 => Failure::refused("Nobody is there."),
        // Nobody can tell yet, and then nobody is there.
        3 if addresses.len() == 1 => Failure::refused("Nobody is there."),
        // The last try breaks off, so the mail may be there.
        4 if tries == 4 => Failure::not_known("The pigeon didn't come back."),
        _ => Failure::not_now("The pigeons are away."),
    };
    match addresses.iter().find(is_strange) {
        Some(stranger) if addresses.len() > 1 => letter.left_out(stranger, &why),
        // The third says it of itself, and the others of the address.
        Some(stranger) if [0, 3, 4].contains(&way) => {
            letter.left_out(stranger, &why);
            return Err(why);
        }
        Some(_) => return Err(why),
        None => {}
    }

    Ok(SentMessage::default())
}

/// Whoever types a wrong address into a form gets a copy of nothing. Its mail and its file must not stay with the failed
/// jobs, which nothing deletes.
#[laravel::test]
async fn a_mail_for_an_address_that_nobody_takes_is_over_with_its_entry() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(not_the_stranger);
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || choose(Some(loft("Coop").await?), None).await)
        .await?;
    // How often the later mail is tried, and whether it is a failed job then: when it is about the address, and when the
    // service is away, which whoever runs the site has to know of. A no for good is the last word at the first try.
    // One that may have it after all is a failed job too.
    for (way, (tries, failed)) in [(3, 0), (0, 0), (3, 1), (1, 0), (3, 1)].into_iter().enumerate() {
        app.scope(async || {
            carried().way = way;
            carried().to.clear();
            db::table("mailer_log").delete().await?;
            db::table("failed_jobs").delete().await?;
            mail::to("shop@example.test")
                .cc("stranger@example.test")
                .send(note("A question").attach(Attachment::from_bytes("a file", "file.txt")))
                .await
                .map(drop)
        })
        .await?;
        for seconds in [16, 11, 61, 200, 200] {
            app.travel(seconds.seconds());
            app.command("queue:work --stop-when-empty").await;
        }
        app.scope(async || {
            assert_eq!(brought().len(), 1 + tries, "{way}");
            assert_eq!((rows("jobs").await?, rows("failed_jobs").await?), (0, failed), "{way}");
            let all = entries().await?;
            let status: Vec<&str> = all.iter().map(|one| one.status.as_str()).collect();
            assert_eq!(
                status,
                match way {
                    1 => vec!["partly"],
                    4 => vec!["partly", "unsure"],
                    _ => vec!["partly", "failed"],
                },
                "{way}"
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// The queue tries a mail as often as `MAIL_TRIES` says. The last of those is the one after which such a mail is over.
#[laravel::test]
async fn a_mail_that_nobody_takes_has_as_many_tries_as_the_application_gives_its_mails() -> laravel::Result<()> {
    let _alone = alone().await;
    for tries in [1, 2, 5] {
        let world = World::default();
        world.state().answer = Some(not_the_stranger);
        let app = with(&world)
            .with_env("QUEUE_CONNECTION", "database")
            .with_env("MAIL_TRIES", tries.to_string())
            .with_env("MAIL_BACKOFF", "20")
            .create();
        app.scope(async || {
            choose(Some(loft("Coop").await?), None).await?;
            carried().way = 0;
            carried().to.clear();
            mail::to("shop@example.test")
                .cc("stranger@example.test")
                .send(note("A question"))
                .await
                .map(drop)
        })
        .await?;
        for _ in 0..7 {
            app.travel(21.seconds());
            app.command("queue:work --stop-when-empty").await;
        }
        app.scope(async || {
            assert_eq!(brought().len(), 1 + tries, "of {tries}");
            assert_eq!((rows("jobs").await?, rows("failed_jobs").await?), (0, 0), "of {tries}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Whoever is without a mail that others have gets it later, as a mail that says the same and is for them alone.
#[laravel::test]
async fn whoever_is_left_gets_the_mail_later_as_one_of_their_own() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(two_at_a_time);
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    let works = async || {
        for _ in 0..5 {
            app.command("queue:work --stop-when-empty").await;
            app.travel(2.minutes());
        }
    };
    let sent = async || {
        let message = Message::new()
            .from(("shop@example.test", "The shop"))
            .reply_to("answers@example.test")
            .subject("News")
            .text("words")
            .html("<p>words</p>")
            .header("X-Shop", "yes")
            .attach(Attachment::from_bytes("a file", "file.txt"))
            .with(Private);
        mail::to("00@example.test")
            .cc(["01@example.test", "02@example.test"])
            .bcc(["03@example.test", "04@example.test"])
            .send(message)
            .await
            .map(drop)
    };
    for (way, tries) in [("not now", 3), ("nobody knows", 1), ("refused", 1)].iter().enumerate() {
        let (said, tries) = *tries;
        app.scope(async || {
            db::table("mailer_log").delete().await?;
            carried().way = way;
            carried().said.clear();
            if way == 0 {
                choose(Some(loft("Coop").await?), None).await?;
            }
            sent().await
        })
        .await?;
        works().await;
        app.scope(async || {
            // Whoever may have it isn't sent it again, and whoever a service wants nothing for doesn't get it either.
            assert_eq!(brought().concat(), list(if tries == 3 { 5 } else { 2 }), "{said}");
            let all = entries().await?;
            let status: Vec<&str> = all.iter().map(|one| one.status.as_str()).collect();
            let problem = all[0].problem.clone().unwrap_or_default();
            assert_eq!(
                status,
                if tries == 3 {
                    vec!["partly", "partly", "sent"]
                } else {
                    vec!["partly"]
                },
                "{said}"
            );
            assert_eq!(
                problem.contains("waits in the queue `default` for those without it (3 of "),
                tries == 3,
                "{said}: {problem}"
            );
            for left in &list(5)[2..] {
                assert!(problem.contains(left), "{said}: {problem}");
            }
            assert_eq!((rows("jobs").await?, rows("failed_jobs").await?), (0, 0), "{said}");
            if tries == 3 {
                let (texts, stood): (Vec<String>, Vec<[usize; 3]>) = carried().said.drain(..).unzip();
                assert!(texts.iter().all(|text| *text == texts[0]), "{texts:?}");
                assert!(
                    texts[0].contains("X-Shop") && texts[0].ends_with("true"),
                    "{}",
                    texts[0]
                );
                // As the services are given them: of the hidden ones each is alone.
                assert_eq!(stood, [[1, 2, 2], [1, 0, 2], [1, 0, 0]]);
            }

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Where the application keeps its own mailer as the usual one, the later mail goes the way of the first all the same.
#[laravel::test]
async fn whoever_is_left_gets_it_by_the_connections_where_these_are_not_the_usual_mailer() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(two_at_a_time);
    let app = with(&world)
        .with_env("QUEUE_CONNECTION", "database")
        .with_env("MAILER_TAKE_OVER", "false")
        .create();
    app.scope(async || {
        carried().way = 0;
        choose(Some(loft("Coop").await?), None).await?;
        mail::mailer("connections").to(list(4)).send(note("News")).await
    })
    .await?;
    app.travel(1.minutes());
    app.command("queue:work --stop-when-empty").await;
    assert_eq!(brought(), [&list(4)[..2], &list(4)[2..]]);

    Ok(())
}

/// Without a queue that somebody works through, the email log names whoever is left, and that is all.
#[laravel::test]
async fn where_mails_go_at_once_nobody_waits_for_a_second_try() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(two_at_a_time);
    let app = with(&world).with_env("QUEUE_CONNECTION", "sync").create();
    app.scope(async || {
        carried().way = 0;
        choose(Some(loft("Coop").await?), None).await?;
        mail::to(list(4)).send(note("News")).await?;
        assert_eq!(brought(), [&list(4)[..2]]);
        let entry = entries().await?.pop().expect("an entry");
        assert_eq!(
            entry.problem.as_deref(),
            Some("Coop: Not to 02@example.test, 03@example.test: The pigeons are tired.")
        );

        Ok(())
    })
    .await
}

/// A queue that says nothing for longer than anybody waits for it.
struct Silent;

/// What it never gives anybody.
enum NoJob {}

impl laravel::queue::Driver for Silent {
    type Job = NoJob;

    async fn push(&self, _: &str, _: String, _: Duration) -> laravel::Result<()> {
        laravel::task::sleep(60.seconds()).await;

        Ok(())
    }

    async fn reserve(&self, _: &[String]) -> laravel::Result<Option<NoJob>> {
        Ok(None)
    }

    async fn clear(&self, _: &str) -> laravel::Result<u64> {
        Ok(0)
    }
}

impl laravel::queue::ReservedJob for NoJob {
    fn queue(&self) -> &str {
        match *self {}
    }

    fn payload(&self) -> &str {
        match *self {}
    }

    fn attempts(&self) -> u32 {
        match *self {}
    }

    async fn renew(&self) -> laravel::Result<laravel::queue::Reservation> {
        match *self {}
    }

    async fn delete(&self) -> laravel::Result<laravel::queue::Reservation> {
        match *self {}
    }

    async fn release(&self, _: Duration) -> laravel::Result<laravel::queue::Reservation> {
        match *self {}
    }
}

/// The application may have its mails wait elsewhere than its other jobs. The entry says where the rest of one waits,
/// and nothing of the kind where it doesn't.
#[laravel::test]
async fn whoever_is_left_waits_where_the_applications_mails_wait() -> laravel::Result<()> {
    let _alone = alone().await;
    // In a test all jobs go to the connection of the others, whatever is said of mails.
    for (others, mails, said) in [
        (
            "database",
            "database",
            Some("waits in the queue `letters` for those without it (2 of 2)"),
        ),
        ("database", "sync", None),
        ("database", "discard", None),
        ("silent", "silent", Some("may still come to those without it")),
    ] {
        let world = World::default();
        world.state().answer = Some(two_at_a_time);
        let app = with(&world)
            .with_env("QUEUE_CONNECTION", others)
            .with_env("MAIL_QUEUE_CONNECTION", mails)
            .with_env("MAIL_QUEUE", "letters")
            .with_config(|config, _| {
                let silent = laravel::config::queue::ConnectionConfig::custom("silent");
                config.queue.add_connection("silent", silent);
            })
            .with_services(|app| {
                app.queue().extend("silent", |_, _| async { Ok(Silent) });
            })
            .create();
        app.scope(async || {
            carried().way = 0;
            choose(Some(loft("Coop").await?), None).await?;
            mail::to(list(4)).send(note("News")).await?;
            assert_eq!(brought(), [&list(4)[..2]], "{mails}");
            let problem = entries().await?.remove(0).problem.unwrap_or_default();
            match said {
                Some(said) => assert!(problem.contains(said), "{mails}: {problem}"),
                None => assert!(!problem.contains("of its own"), "{mails}: {problem}"),
            }
            let waiting = db::table("jobs").filter(db::col("queue").eq("letters")).count().await?;
            assert_eq!(
                (waiting, rows("jobs").await?),
                if mails == "database" { (1, 1) } else { (0, 0) },
                "{mails}"
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// A key against sending twice belongs to one request. Resend answers with a no to another one that has the same.
#[laravel::test]
async fn each_of_a_mails_requests_has_a_key_of_its_own() -> laravel::Result<()> {
    let _alone = alone().await;
    static KNOWN: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    let world = World::default();
    let office = PostOffice::open().await;
    let app = with_office(&world, &office)
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    let resend = |fails: usize| {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        client::fake().with("https://api.resend.com/emails", move |request: &client::Request| {
            let key = request.header("Idempotency-Key").unwrap_or_default().to_owned();
            let body: Value = serde_json::from_slice(request.body()).unwrap();
            if asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < fails {
                return response().status(502);
            }
            let mut known = KNOWN.lock().unwrap();
            match known.iter().find(|(before, _)| *before == key) {
                Some((_, before)) if *before != body => response().status(409).json(json!({ "statusCode": 409 })),
                Some(_) => response().json(json!({ "id": "r-1" })),
                None => {
                    known.push((key, body));
                    response().json(json!({ "id": "r-1" }))
                }
            }
        })
    };
    app.scope(async || {
        let main = smtp(&office, json!({}), "").await?;
        let backup = connection("Resend", "resend", json!({}), json!({ "key": "k3y-of-the-service" })).await?;

        choose(Some(main), Some(backup)).await
    })
    .await?;
    for hidden in [true, false] {
        KNOWN.lock().unwrap().clear();
        app.scope(async || {
            {
                let mut state = office.state();
                state.calls = 0;
                (state.most, state.in_a_call) = (Some(3), Some((3, "451 4.3.2 enough for today")));
                state.calls_in_all = Some(1);
            }
            let _http = resend(0);
            let to = mail::to("shop@example.test");
            if hidden { to.bcc(list(8)) } else { to.cc(list(8)) }
                .send(note("News"))
                .await?;
            let known = KNOWN.lock().unwrap().clone();
            let to: Vec<Value> = known.iter().map(|(_, body)| body["to"].clone()).collect();
            let expected = &list(8)[2..];
            if hidden {
                assert_eq!(to, expected.iter().map(|one| json!([one])).collect::<Vec<_>>());
            } else {
                assert_eq!(to, [json!(expected)]);
            }
            let entry = entries().await?.pop().expect("an entry");
            assert_eq!(entry.status, "sent", "{:?}", entry.problem);

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    // It stays the same when the queue tries the same request again, and whatever a server before it did.
    KNOWN.lock().unwrap().clear();
    app.scope(async || {
        office.state().calls_in_all = Some(0);
        mail::to(list(3)).queue(note("News")).await
    })
    .await?;
    let mut keys = Vec::new();
    for fails in [9, 9, 0] {
        app.scope(async || {
            let http = resend(fails);
            app.command("queue:work --stop-when-empty").await;
            let asked = http.sent();
            keys.extend(
                asked
                    .iter()
                    .filter_map(|one| one.header("Idempotency-Key").map(str::to_owned)),
            );
        })
        .await;
        app.travel(2.minutes());
    }
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(keys.iter().all(|key| *key == keys[0]), "{keys:?}");

    Ok(())
}

/// Postmark has shut an address off after a complaint, or because nobody is there. The backup doesn't go on with it.
#[laravel::test]
async fn whom_postmark_has_shut_off_gets_nothing_from_the_backup() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let settings = json!({ "stream": "" });
        let main = connection(
            "Postmark",
            "postmark",
            settings,
            json!({ "token": "k3y-of-the-service" }),
        )
        .await?;
        choose(Some(main), Some(loft("Barn").await?)).await?;
        let _http = client::fake().with(
            "https://api.postmarkapp.com/email",
            response().json(json!({
                "ErrorCode": 0,
                "Message": "Message OK, but will not deliver to these inactive addresses: Bo@example.test, \u{212a}im@example.test.",
                "MessageID": "p-1",
            })),
        );
        // The sign for kelvin is no k: Kim has it.
        mail::to(["kim@example.test", "bo@example.test", "\u{212a}im@example.test"])
            .send(note("Hello"))
            .await?;
        assert_eq!(world.arrived().len(), 0);
        let entry = entries().await?.remove(0);
        assert_eq!((entry.status.as_str(), entry.connection_id), ("partly", Some(main)));
        assert!(
            entry
                .problem
                .as_deref()
                .is_some_and(|why| why.contains("Not to bo@example.test, \u{212a}im@example.test: Postmark")),
            "{:?}",
            entry.problem
        );

        Ok(())
    })
    .await
}

/// A service may name thousands one after the other, in whatever letters.
#[laravel::test]
async fn a_long_list_that_a_service_leaves_out_is_read_in_a_moment() -> laravel::Result<()> {
    let _alone = alone().await;
    let world = World::default();
    world.state().answer = Some(|_, letter| {
        let all: Vec<Address> = letter
            .recipients()
            .skip(1)
            .map(|one| Address::new(one.email().to_uppercase()))
            .collect();
        for one in &all {
            letter.left_out(one, &Failure::refused("No such person."));
        }
        letter.went_to_all_but(&all);

        Ok(SentMessage::default())
    });
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let all: Vec<String> = (0..5_000).map(|nth| format!("somebody.{nth}@example.test")).collect();
        let begun = Instant::now();
        mail::to(all).send(note("News")).await?;
        assert!(begun.elapsed() < Duration::from_secs(3), "{:?}", begun.elapsed());
        let entry = entries().await?.pop().expect("an entry");
        assert_eq!(entry.status, "partly");
        let why = entry.problem.expect("why");
        // By those alone whom the entry names, too: the first hundred, of whom one has it.
        assert!(why.contains(" and 4900 more: No such person."), "{why}");
        assert_eq!(why.matches("@example.test").count(), 99, "{why}");

        // Long addresses leave room for the reason, and for how many there are.
        let long = "a".repeat(60);
        let all: Vec<String> = (0..150)
            .map(|nth| format!("{nth}.{long}@{long}.{long}.{long}.test"))
            .collect();
        mail::to(all).send(note("News")).await?;
        let why = entries().await?.pop().and_then(|entry| entry.problem).expect("why");
        assert!(why.ends_with(" more: No such person."), "{why}");
        let (named, more) = why.rsplit_once(" and ").expect("how many more");
        let more: usize = more
            .split(' ')
            .next()
            .and_then(|more| more.parse().ok())
            .expect("a number");
        assert_eq!(named.matches(".test").count() + more, 149, "{why}");

        // When somebody is deleted their entries are found by whom these name.
        world.state().answer = Some(|_, letter| {
            let last: Vec<Address> = letter.recipients().skip(140).cloned().collect();
            for one in &last {
                letter.left_out(one, &Failure::refused("No such person."));
            }

            Ok(SentMessage::default())
        });
        let all: Vec<String> = (0..142).map(|nth| format!("p{nth}@example.test")).collect();
        mail::to(all).send(note("News")).await?;
        let why = entries().await?.pop().and_then(|entry| entry.problem).expect("why");
        assert_eq!(why, "Coop: Not to 2 of those who aren't named here: No such person.");

        Ok(())
    })
    .await
}
