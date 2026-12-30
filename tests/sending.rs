//! What happens to a mail beside others, inside a transaction, when whoever sent it leaves, when its
//! service is slow, and when it was queued before this package was there.

mod common;

use std::time::{Duration, Instant};

use common::post_office::PostOffice;
use common::*;
use futures_util::future::join_all;
use laravel::db::{self, values};
use laravel::mail::{self, SentMessage};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use otwdesign_admin::Field;
use otwdesign_admin::mail::{Awaited, Line, Private, Reach, reaches_people};
use otwdesign_mailer::{Failure, Letter, Reads, RegistersMailer, Service, Settings};
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

/// Something that takes `long` happens the next time a pigeon is out.
fn meanwhile(world: &World, long: Duration) {
    world.state().meanwhile = Some(Box::new(move || {
        Box::pin(async move {
            sleep(long).await;
            Ok(())
        })
    }));
}

async fn code() -> laravel::Result<mail::SentMessage> {
    mail::to("ada@example.test").send(note("Your code").with(Private)).await
}

/// Sends a code beside a crowd, and says how many of the crowd's mails were brought from then on until it was. A slow
/// machine is slow for them all, so this says whom it waited for, and a clock would say how busy the machine is.
async fn code_beside_a_crowd(world: &World) -> laravel::Result<usize> {
    let before = world.state().arrived.len();
    code().await?;
    let arrived = &world.state().arrived;
    let codes = arrived.iter().skip(before).position(|one| one.subject == "Your code");

    Ok(codes.expect("it was brought"))
}

/// What `sending` comes to, and how long it goes on once its `mails` are out: it waits for nothing but their entries
/// then. What a slow machine needs to send them isn't in it.
async fn once_they_are_out<T>(world: &World, mails: usize, sending: impl Future<Output = T>) -> (T, Duration) {
    let sending = async { (sending.await, Instant::now()) };
    let are_out = async {
        while world.state().arrived.len() < mails {
            sleep(Duration::from_millis(10)).await;
        }
        Instant::now()
    };
    let are_out = timeout(Duration::from_secs(60), are_out);
    let ((sent, ended), out) = tokio::join!(sending, are_out);

    (sent, ended.duration_since(out.expect("they went out")))
}

/// The framework ends a request at its next wait once the browser has gone.
#[laravel::test]
async fn whoever_leaves_while_a_mail_is_out_takes_neither_its_entry_nor_its_backup_away() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Main").await?), Some(loft("Backup").await?)).await?;
        for (nth, (mood, by)) in [(Mood::Well, "Main"), (Mood::Later, "Backup")].into_iter().enumerate() {
            world.loft("Main", mood);
            meanwhile(&world, Duration::from_millis(200));
            let left = timeout(Duration::from_millis(100), send("Left")).await;
            assert!(left.is_err(), "{mood:?}: it is still out");
            until(async || rows("mailer_log").await.is_ok_and(|entries| entries == nth as u64 + 1)).await;
            assert_eq!(world.brought_by(), [by], "{mood:?}");
            assert_eq!(entries().await?[nth].status, "sent", "{mood:?}");
        }

        Ok(())
    })
    .await
}

/// Whoever can make the site send mail, by its contact form, say, sends a lot of it.
#[laravel::test]
async fn a_flood_of_mails_leaves_room_for_a_code() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        world.loft("Coop", Mood::Crowded);
        world.state().room = Some(3);
        let flood = join_all((0..40).map(|_| async {
            let began = Instant::now();
            (send("Contact").await, began.elapsed())
        }));
        let private = async {
            sleep(Duration::from_millis(300)).await;
            code_beside_a_crowd(&world).await
        };
        let (sent, behind) = tokio::join!(flood, private);
        let behind = behind?;
        assert!(behind <= 8, "it waited for {behind} of 40");
        assert!(world.state().out.1 <= 3, "it is given no more than it takes at once");
        // Whoever comes together with twenty others is served all the same: at one a second in each of two
        // places there is room for fifteen seconds' worth, thirty or so. A slow machine makes it fewer or more.
        let went = sent.iter().filter(|(one, _)| one.is_ok()).count();
        assert!(went >= 20, "{went} went");
        // And nobody is turned away before the fifteen seconds are over, on any machine, nor long after them: whoever
        // stood in the line first has next to nothing but the wait in it.
        let in_vain = sent.into_iter().filter_map(|(one, took)| Some((one.err()?, took)));
        let (why, took) = in_vain.min_by_key(|(_, took)| *took).expect("some waited in vain");
        assert!(
            took >= Duration::from_secs(15) && took < Duration::from_millis(16_500),
            "{took:?}"
        );
        let why = why.to_string();
        assert!(why.contains("waited in vain"), "{why}");

        Ok(())
    })
    .await
}

/// A page that sends a link to a new password, or a code for the door, sends one to whoever types an address.
#[laravel::test]
async fn a_flood_of_private_mails_leaves_room_for_a_code() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        world.loft("Coop", Mood::Crowded);
        world.state().room = Some(3);
        let flood = join_all((0..60).map(|nth| async move {
            let mail = note("A link").with(Private);
            mail::to(format!("stranger{nth}@example.test")).send(mail).await
        }));
        let codes = async {
            let mut behind = Vec::new();
            for _ in 0..3 {
                sleep(Duration::from_millis(700)).await;
                behind.push(code_beside_a_crowd(&world).await);
            }
            behind
        };
        let (_, codes) = tokio::join!(flood, codes);
        for behind in codes {
            let behind = behind?;
            assert!(behind <= 8, "it waited for {behind} of 60");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_service_that_has_the_mail_and_dawdles_is_waited_for_unless_somebody_waits_for_a_code() -> laravel::Result<()>
{
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        choose(Some(loft("Main").await?), Some(loft("Backup").await?)).await?;
        world.loft("Main", Mood::Dawdles);
        let began = Instant::now();
        let (ordinary, private) = tokio::join!(send("Order"), async { code().await.map(|_| began.elapsed()) });
        ordinary?;
        assert!(private? < Duration::from_secs(8), "the backup sent the code");
        let mut arrived: Vec<_> = world.arrived().into_iter().map(|one| (one.subject, one.by)).collect();
        arrived.sort();
        let went = |subject: &str, by: &str| (subject.to_owned(), by.to_owned());
        assert_eq!(arrived, [went("Order", "Main"), went("Your code", "Backup")]);

        Ok(())
    })
    .await
}

/// With each try it may go once more, by the main connection and by the backup.
#[laravel::test]
async fn a_queued_mail_that_may_have_gone_is_tried_once_more_and_not_again() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        world.loft("Coop", Mood::Unsure);
        mail::to("ada@example.test").queue(note("Unsure")).await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;
    for (tries, waiting) in [(1, 1), (2, 0), (2, 0)] {
        app.command("queue:work --stop-when-empty").await;
        app.scope(async || {
            assert_eq!(rows("jobs").await?, waiting, "after {tries}");
            let entry = entries().await?.pop().expect("an entry");
            assert_eq!((entry.status.as_str(), entry.tries), ("unsure", tries));

            Ok::<_, laravel::Error>(())
        })
        .await?;
        app.travel(120.seconds());
    }
    assert_eq!(world.asked(), 2);

    Ok(())
}

/// What an earlier try came to stands in the mail's entry. Without one nobody can tell, so there is no other try.
#[laravel::test]
async fn a_mail_that_may_have_gone_is_not_tried_again_where_nothing_remembers_it() -> laravel::Result<()> {
    for how in ["switched off", "no table"] {
        let world = World::default();
        let app = with(&world).with_env("QUEUE_CONNECTION", "database").create();
        app.scope(async || {
            choose(Some(loft("Main").await?), Some(loft("Backup").await?)).await?;
            if how == "no table" {
                db::default_connection()?.schema().drop("mailer_log").await?;
            } else {
                settings(values! { keeps_log: false }).await?;
            }
            world.loft("Main", Mood::Unsure);
            world.loft("Backup", Mood::Unsure);
            mail::to("ada@example.test").queue(note("Invoice")).await
        })
        .await?;
        for _ in 0..3 {
            app.command("queue:work --stop-when-empty").await;
            app.travel(120.seconds());
        }
        assert_eq!(world.asked(), 2, "{how}: once by each connection");
    }

    Ok(())
}

/// An application may have put its own mailer in the place of one of the framework's: the driver's name
/// says nothing of what it does.
#[laravel::test]
async fn what_an_application_put_in_the_place_of_a_driver_goes_on_sending() -> laravel::Result<()> {
    for driver in ["log", "resend", "failover", "array"] {
        let world = World::default();
        let app = in_the_place_of(driver, with(&world), &world)
            .with_env("MAIL_MAILER", driver)
            .with_env("RESEND_API_KEY", "none")
            .with_config(move |config, _| {
                config
                    .mail
                    .mailers
                    .entry(driver.to_owned())
                    .or_insert_with(|| laravel::config::mail::MailerConfig::custom(driver).into());
            })
            .create();
        app.scope(async || {
            send("Hello").await?;
            assert_eq!(world.brought_by(), ["own"], "{driver}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// A job names the mailer it was queued with, which before this package was there was the
/// application's own.
#[laravel::test]
async fn what_was_queued_before_goes_the_way_mail_goes_now() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let passed_by = || logged("goes past the connections").len();
    // The tests' host sets its mailer up after the package's provider.
    with(&world).create().scope(async || ()).await;
    assert!(passed_by() > 0, "whoever runs the site is told");
    // One that keeps its name was told where such a mail goes.
    let app = with(&world)
        .with_env("MAILER_KEEPS_NAME", "true")
        .with_env("MAIL_MAILER", "keeps")
        .with_config(|config, _| {
            config
                .mail
                .add_mailer("keeps", laravel::config::mail::MailerConfig::custom("own"));
        })
        .create();
    app.scope(async || ()).await;
    assert_eq!(logged("its mailer `keeps` up after").len(), 0);
    let app = with(&world)
        .with_env("QUEUE_CONNECTION", "database")
        .with_config(|config, _| otwdesign_mailer::take_over(config))
        .create();
    let queued = async |subject: &str| {
        mail::mailer("own")
            .to("ada@example.test")
            .queue(note(subject))
            .await
            .map(drop)
    };
    app.scope(async || {
        settings(values! { stopped: true }).await?;
        queued("While nothing goes").await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.asked(), 0);
        assert_eq!(
            (rows("jobs").await?, entries().await?[0].status.as_str()),
            (0, "stopped")
        );
        settings(values! { stopped: false }).await?;
        choose(Some(loft("Coop").await?), None).await?;
        queued("Through a connection").await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!(world.brought_by(), ["Coop"]);
        choose(None, None).await?;
        queued("The old way").await
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    assert_eq!(world.brought_by(), ["own"]);

    Ok(())
}

/// What a package tells its own mailer about a mail: that it isn't for the person it is addressed to, say.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Sandbox {
    #[serde(default)]
    only: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SandboxOfBefore {}

#[derive(serde::Serialize, serde::Deserialize)]
struct SandboxOfTomorrow {
    only: bool,
    until: i64,
}

impl mail::TransportOption for Sandbox {
    const NAME: &'static str = "sandbox";
}

impl mail::TransportOption for SandboxOfBefore {
    const NAME: &'static str = "sandbox";
}

impl mail::TransportOption for SandboxOfTomorrow {
    const NAME: &'static str = "sandbox";
}

/// The application's own mailer gets a copy of each mail, and the framework tells nobody which options a mail
/// carries.
#[laravel::test]
async fn what_a_package_told_its_mailer_is_carried_over_or_the_mail_stays() -> laravel::Result<()> {
    /// Whether a mail was for the sandbox only, whether it was private, and its template.
    type Read = (bool, bool, Option<String>);

    #[derive(Clone, Default)]
    struct Careful(std::sync::Arc<std::sync::Mutex<Vec<Read>>>);

    impl mail::Transport for Careful {
        async fn send(&self, email: &mail::Email) -> laravel::Result<mail::SentMessage> {
            let sandbox = email.option::<Sandbox>()?.is_some_and(|sandbox| sandbox.only);
            let template = email
                .option::<mail::resend::Template>()?
                .map(|one| serde_json::to_string(&one).unwrap());
            self.0.lock().unwrap().push((sandbox, Private::marks(email), template));

            Ok(mail::SentMessage::default())
        }
    }

    for is_named in [false, true] {
        let careful = Careful::default();
        let (world, given) = (World::default(), careful.clone());
        let app = with(&world)
            .with_services(move |app| {
                let careful = careful.clone();
                app.mail().extend("own", move |_, _| {
                    let careful = careful.clone();
                    async move { Ok(careful) }
                });
                if is_named {
                    app.mailer().carries::<Sandbox>();
                }
            })
            .create();
        app.scope(async || {
            let send = async |message| mail::to("ada@example.test").send(message).await;
            let sandbox = Sandbox { only: true };
            let said = send(note("Not for Ada").with(sandbox).with(Private)).await;
            if is_named {
                said?;
                assert_eq!(*given.0.lock().unwrap(), [(true, true, None)]);
            } else {
                let said = said.unwrap_err().to_string();
                assert!(said.contains("app.mailer().carries::<TheOption>()"), "{said}");
                assert!(given.0.lock().unwrap().is_empty());
            }
            given.0.lock().unwrap().clear();
            // One that waited in the queue may be from an earlier version of that package, or a later one.
            if is_named {
                send(note("Not for Ada").with(SandboxOfBefore {})).await?;
                let later = SandboxOfTomorrow { only: true, until: 9 };
                send(note("Not for Ada").with(later)).await?;
                let given = std::mem::take(&mut *given.0.lock().unwrap());
                assert_eq!(given, [(false, false, None), (true, false, None)]);
            }
            let template = mail::resend::Template::new("order").variable("name", "Ada");
            send(note("For Ada").with(template)).await?;
            send(note("For Ada too")).await?;
            let given = given.0.lock().unwrap().clone();
            assert!(given[0].2.as_ref().unwrap().contains("order") && !given[0].0 && !given[0].1);
            assert_eq!(given[1], (false, false, None));

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// A service that reads the sandbox's mark, as its author says.
struct SandboxPost;

impl Service for SandboxPost {
    fn id(&self) -> &str {
        "careful"
    }

    fn label(&self) -> &str {
        "Careful post"
    }

    fn fields(&self) -> Vec<Field> {
        vec![]
    }

    fn reads(&self) -> Vec<Reads> {
        vec![Reads::option::<Sandbox>()]
    }

    async fn send(&self, _: &Settings, letter: &Letter<'_>) -> Result<mail::SentMessage, Failure> {
        match letter.option::<Sandbox>()? {
            Some(sandbox) if sandbox.only => Ok(mail::SentMessage::new("in the sandbox")),
            _ => Ok(mail::SentMessage::default()),
        }
    }
}

/// With a connection chosen the application's own mailer sends nothing any more, and what a package told it is read
/// by the connection's service or by nobody. Then the mail doesn't go: it may not be for the person it names.
#[laravel::test]
async fn a_connection_sends_no_mail_with_an_option_that_nobody_reads() -> laravel::Result<()> {
    for (carried, ignored) in [(false, false), (true, false), (false, true)] {
        let world = World::default();
        let office = PostOffice::open().await;
        let app = with_office(&world, &office)
            .with_services(move |app| {
                app.mailer().service(SandboxPost);
                if carried {
                    app.mailer().carries::<Sandbox>();
                }
                if ignored {
                    app.mailer().ignores::<Sandbox>();
                }
            })
            .create();
        app.scope(async || {
            let (coop, server) = (loft("Coop").await?, smtp(&office, json!({}), "").await?);
            let careful = connection("Careful", "careful", json!({}), json!({})).await?;
            let sandbox = || note("Not for Ada").with(Sandbox { only: true });
            let send = async |message| mail::to("ada@example.test").send(message).await;
            for main in [coop, server] {
                choose(Some(main), None).await?;
                let sent = send(sandbox()).await;
                let arrived = world.arrived().len() + office.taken().len();
                assert_eq!((sent.is_ok(), arrived), (ignored, usize::from(ignored)));
                // One that waited in the queue may be from another version of that package.
                let sent = send(note("Not for Ada").with(SandboxOfTomorrow { only: true, until: 9 })).await;
                let arrived = world.arrived().len() + office.taken().len();
                assert_eq!((sent.is_ok(), arrived), (ignored, usize::from(ignored)));
                if !ignored {
                    let problem = entries().await?.pop().expect("an entry").problem.unwrap_or_default();
                    let named = if carried {
                        "the transport option `sandbox`"
                    } else {
                        "with neither `carries` nor `ignores`"
                    };
                    assert!(problem.contains(&format!("{named})")), "{problem}");
                }

                // What the mail says stands at the service that doesn't get it: it would go out empty.
                let template = mail::Message::new()
                    .subject("Hello")
                    .with(mail::resend::Template::new("order"));
                assert!(send(template).await.is_err());
                // And whoever wants no news of a topic would get them. The option's name says what to look for.
                let topic = note("News").with(mail::resend::Topic::new("news"));
                let why = send(topic).await.map(drop).unwrap_err().to_string();
                assert!(
                    why.contains(<mail::resend::Topic as mail::TransportOption>::NAME),
                    "{why}"
                );
                assert_eq!(world.arrived().len() + office.taken().len(), 0);

                // The marks of the admin say nothing that a service has to know.
                let marked = note("For Ada")
                    .with(Private)
                    .with(Awaited)
                    .with(Line::of("shop.orders"));
                send(marked).await?;
                assert_eq!(world.arrived().len() + office.taken().len(), 1);

                // The backup has its turn, and reads the mark.
                choose(Some(main), Some(careful)).await?;
                let sent = send(sandbox()).await?;
                assert_eq!(sent.id() == Some("in the sandbox"), !ignored);
                assert_eq!(world.arrived().len() + office.taken().len(), usize::from(ignored));
            }

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// The framework says which options a mail has only by writing the whole mail out. With one of ten megabytes that
/// takes a while, and nobody else waits for it.
#[test]
fn a_large_mail_for_the_applications_own_mailer_holds_up_nobody() {
    let world = World::default();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    runtime.unwrap().block_on(async {
        let app = with(&world).create();
        app.scope(async || {
            let text = "a\u{7}\"é".repeat(2_000_000);
            // Other tests run beside this one, so the best of three counts.
            let mut best = f64::MAX;
            for _ in 0..3 {
                let began = Instant::now();
                assert!(format!("{text:?}").len() > text.len());
                let alone = began.elapsed();

                let mail = mail::Message::new().subject("x").text(text.clone());
                let mut sent = std::pin::pin!(mail::to("ada@example.test").send(mail).into_future());
                let mut longest = Duration::ZERO;
                let ended = loop {
                    let since = Instant::now();
                    let ended = tokio::select! {
                        biased;
                        ended = &mut sent => Some(ended),
                        () = sleep(Duration::from_millis(1)) => None,
                    };
                    longest = longest.max(since.elapsed());
                    if let Some(ended) = ended {
                        break ended;
                    }
                };
                ended?;
                assert_eq!(world.brought_by(), ["own"]);
                best = best.min(longest.as_secs_f64() / alone.as_secs_f64());
            }
            assert!(best < 0.5, "it holds the thread for {best} of the time");

            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    });
}

/// The connections stand in front of the mailer the application sends with, and of no other: a mail that names
/// `log` is for the log.
#[laravel::test]
async fn a_mailer_the_application_sends_with_no_more_has_its_name_back() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world)
        .with_env("MAIL_MAILER", "log")
        .with_config(|config, _| {
            config.mail.default = "own".into();
            otwdesign_mailer::take_over(config);
        })
        .create();
    app.scope(async || {
        mail::mailer("log")
            .to("ada@example.test")
            .send(note("For the log"))
            .await?;
        assert_eq!(world.asked(), 0);
        mail::mailer("own").to("ada@example.test").send(note("One")).await?;
        send("Two").await?;
        assert_eq!(world.brought_by(), ["own", "own"]);
        choose(Some(loft("Coop").await?), None).await?;
        mail::mailer("log")
            .to("ada@example.test")
            .send(note("For the log"))
            .await?;
        mail::mailer("own").to("ada@example.test").send(note("One")).await?;
        assert_eq!(world.brought_by(), ["Coop"]);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Named once more: the connections stand under that name by now.
    keep_the_log();
    let app = with(&world)
        .with_config(|config, _| {
            otwdesign_mailer::take_over(config);
            config.mail.default = "own".into();
            otwdesign_mailer::take_over(config);
        })
        .create();
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        send("Three").await?;
        assert_eq!(world.brought_by(), ["Coop"]);
        choose(None, None).await?;
        send("Four").await?;
        assert_eq!(world.brought_by(), ["own"]);
        assert_eq!(laravel::config().mail.default, "connections");

        Ok(())
    })
    .await
}

/// A job names the mailer it was queued with. One that was the default until lately can be named too.
#[laravel::test]
async fn what_waits_for_a_mailer_of_before_is_held_with_the_rest() -> laravel::Result<()> {
    let world = World::default();
    let old = |builder: laravel::foundation::ApplicationBuilder| {
        builder
            .with_env("QUEUE_CONNECTION", "database")
            .with_env("MAILER_INSTEAD_OF", "old, older")
            .with_config(|config, _| {
                let own = laravel::config::mail::MailerConfig::custom("own");
                config.mail.add_mailer("old", own);
                otwdesign_mailer::take_over(config);
            })
    };
    let app = old(with(&world)).create();
    app.scope(async || {
        settings(values! { stopped: true }).await?;
        for mailer in ["old", "older"] {
            mail::mailer(mailer).to("ada@example.test").queue(note(mailer)).await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    app.scope(async || {
        assert_eq!((world.asked(), rows("jobs").await?), (0, 0));
        let held: Vec<String> = entries().await?.into_iter().map(|entry| entry.status).collect();
        assert_eq!(held, ["stopped", "stopped"]);

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// The mailer of before is a member of today's, and the application's own has to reach it as it did: the next member
/// may be the log, which writes a code out in full.
#[laravel::test]
async fn a_mailer_of_before_is_still_there_for_the_applications_own() -> laravel::Result<()> {
    use laravel::config::mail::MailerConfig as Definition;

    keep_the_log();
    let world = World::default();
    let today = |builder: laravel::foundation::ApplicationBuilder, instead: &str| {
        builder
            .with_env("MAILER_INSTEAD_OF", instead)
            .with_env("MAIL_MAILER", "both")
    };
    let both = |config: &mut laravel::config::Config| {
        config.mail.add_mailer("inner", Definition::failover(["own", "log"]));
        config.mail.add_mailer("both", Definition::failover(["inner", "log"]));
    };
    for (nth, instead) in ["", "own", "own, inner"].into_iter().enumerate() {
        let app = today(with(&world), instead)
            .with_config(move |config, _| {
                both(config);
                otwdesign_mailer::take_over(config);
                otwdesign_mailer::take_over(config);
            })
            .create();
        app.scope(async || {
            let subject = format!("Code number {nth}.");
            let called = if instead.is_empty() { "both" } else { "own" };
            mail::mailer(called).to("ada@example.test").send(note(&subject)).await?;
            send(&subject).await?;
            assert_eq!(world.brought_by(), ["own", "own"], "{instead}");
            assert_eq!(logged(&subject).len(), 0, "{instead}");
            choose(Some(loft("Coop").await?), None).await?;
            send(&subject).await?;
            assert_eq!(world.brought_by(), ["Coop"], "{instead}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }
    // Two that both reach people: it is said of the application's own as it was before.
    let app = today(with(&world), "own")
        .with_config(|config, _| {
            config.mail.add_mailer("spare", Definition::custom("own"));
            config.mail.add_mailer("both", Definition::failover(["own", "spare"]));
            otwdesign_mailer::take_over(config);
        })
        .create();
    app.scope(async || {
        assert_eq!(reaches_people().await, Reach::People);
    })
    .await;

    // Set up after the connections took their place: it stops the start where the mails would go round, and is said
    // where they would go past the connections.
    let app = today(with(&world), "resend")
        .with_config(|config, _| {
            config.mail.add_mailer("both", Definition::failover(["resend", "log"]));
        })
        .create();
    let said = app.boot().await.expect_err("it doesn't start").to_string();
    assert!(
        said.contains("`both` hands its mails to `resend`") && said.contains("take_over(config)"),
        "{said}"
    );
    // Where the own failover keeps its name and one of its members doesn't, it is said which of the two to change.
    let app = today(with(&world), "both")
        .with_env("MAILER_KEEPS_NAME", "true")
        .with_env("MAILER_INSTEAD_OF", "spare")
        .with_config(|config, _| {
            config.mail.add_mailer("spare", Definition::custom("own"));
            config.mail.add_mailer("both", Definition::failover(["own", "spare"]));
            otwdesign_mailer::take_over(config);
        })
        .create();
    let said = app.boot().await.expect_err("it doesn't start").to_string();
    assert!(
        said.contains("Take `spare` out of MAILER_INSTEAD_OF, or leave MAILER_KEEPS_NAME out"),
        "{said}"
    );
    let app = with(&world)
        .with_env("MAILER_INSTEAD_OF", "set-up-late")
        .with_config(|config, _| {
            otwdesign_mailer::take_over(config);
            config.mail.add_mailer("set-up-late", Definition::custom("own"));
        })
        .create();
    app.boot().await?;
    assert_eq!(logged("its mailer `set-up-late` up after").len(), 1);

    Ok(())
}

/// The framework finds a mailer that isn't there when the application starts, and so it stays.
#[laravel::test]
async fn a_mailer_that_is_not_there_is_found_when_the_application_starts() {
    for (name, value, named) in [
        ("MAIL_MAILER", "arry", "MAIL_MAILER names the mailer `arry`"),
        ("MAILER_INSTEAD_OF", "ses, own", "MAILER_INSTEAD_OF names `own`"),
        // Written in other letters it is no mailer's name, and its mail would go past the connections.
        (
            "MAILER_INSTEAD_OF",
            "Own",
            "MAILER_INSTEAD_OF names `Own`, and the application calls its mailer `own`",
        ),
    ] {
        let app = with(&World::default()).with_env(name, value).create();
        let said = app.boot().await.expect_err("it doesn't start").to_string();
        assert!(said.contains(named), "{said}");
    }

    let app = with(&World::default())
        .with_env("MAILER_TAKE_OVER", "false")
        .with_env("MAILER_INSTEAD_OF", "ses")
        .create();
    let said = app.boot().await.expect_err("it doesn't start").to_string();
    assert!(
        said.contains("the connections aren't this application's mailer"),
        "{said}"
    );

    // The mailer of a year ago may be gone for good, or its name have a slip in it.
    keep_the_log();
    let app = with(&World::default())
        .with_env("MAILER_INSTEAD_OF", "resend, ownn")
        .create();
    app.boot().await.expect("it starts");
    assert_eq!(logged("names `ownn`").len(), 1);
    assert_eq!(logged("names `resend`").len(), 0);
}

// ── On a database that others use at the same time ──────────────────────────────────────────────

/// Mails in a transaction that lasts leave the rest of the application its database, and each has its
/// entry in the end, whether or not the transaction's work is kept.
#[laravel::test]
async fn a_long_transaction_full_of_mails_holds_up_nobody() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "transaction", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        for is_kept in [true, false] {
            let (begun, has_begun) = oneshot::channel();
            let work = db::transaction(async move |_| {
                db::table("mailer_presses")
                    .insert(values! { user_id: 1, what: "x", created_at: laravel::now().timestamp() })
                    .await?;
                for _ in 0..30 {
                    send("Import").await?;
                }
                let _ = begun.send(());
                sleep(Duration::from_secs(1)).await;
                if is_kept {
                    Ok(())
                } else {
                    Err(laravel::Error::msg("undone"))
                }
            });
            let other = async {
                has_begun.await.expect("the transaction begins");
                let began = Instant::now();
                laravel::task::spawn(async { rows("accounts").await }).await??;
                Ok::<_, laravel::Error>(began.elapsed())
            };
            let (work, other) = tokio::join!(work, other);
            assert_eq!(work.is_ok(), is_kept);
            assert!(other? < Duration::from_millis(500), "somebody else's page waits");
            assert_eq!(world.arrived().len(), 30);
            let all = if is_kept { 30 } else { 60 };
            until(async || rows("mailer_log").await.is_ok_and(|entries| entries == all)).await;
        }

        Ok(())
    })
    .await
}

/// A transaction may see the database as it was when it began. How mail goes is read as it is now.
#[laravel::test]
async fn a_change_of_the_settings_counts_inside_a_transaction_that_began_before() -> laravel::Result<()> {
    if database().0 == "sqlite" {
        left_out("nobody can change anything there while a transaction writes");
        return Ok(());
    }
    let world = World::default();
    let app = apart(&world, "snapshot", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        db::transaction(async |_| {
            db::table("mailer_settings").count().await?;
            changed_meanwhile(async || settings(values! { stopped: true }).await).await?;
            send("Stopped").await?;
            assert_eq!(world.asked(), 0);
            changed_meanwhile(async || {
                settings(values! { stopped: false }).await?;
                choose(Some(loft("Other").await?), None).await
            })
            .await?;
            send("Through the other").await?;
            assert_eq!(world.brought_by(), ["Other"]);
            Ok(())
        })
        .await
    })
    .await
}

/// Runs `change` as another request would, outside the caller's transaction.
async fn changed_meanwhile<F: Future<Output = laravel::Result<()>> + Send + 'static>(
    change: impl FnOnce() -> F + Send + 'static,
) -> laravel::Result<()> {
    let (tell, told) = oneshot::channel();
    laravel::task::background(async move {
        let _ = tell.send(change().await);
        Ok(())
    })?;

    told.await.expect("it ends")
}

/// A migration, say, holds the log's table: the mail goes all the same, and nobody waits longer than two
/// seconds for its entry.
#[laravel::test]
async fn a_log_that_is_locked_holds_a_mail_for_two_seconds() -> laravel::Result<()> {
    let lock = match database().0.as_str() {
        "postgres" => "lock table mailer_log in access exclusive mode",
        "mysql" | "mariadb" => "lock tables mailer_log write",
        _ => {
            left_out("a test can't lock one table there and use the others");
            return Ok(());
        }
    };
    let world = World::default();
    let app = apart(&world, "locked_log", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold(lock, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let began = Instant::now();
        let (sent, waited) = once_they_are_out(&world, 1, send("Hello")).await;
        let took = began.elapsed();
        sent?;
        assert!(
            took >= Duration::from_secs(2) && waited < Duration::from_millis(2_800),
            "{took:?}, and {waited:?} once it was out"
        );
        assert_eq!(world.brought_by(), ["Coop"]);
        drop(free);

        Ok(())
    })
    .await
}

/// Something else holds the queue's table when a mail for those who are left is to be queued. The database may take it
/// once the table is free, so the entry mustn't say that they get nothing.
#[laravel::test]
async fn a_queue_that_is_locked_leaves_it_open_whether_the_rest_get_the_mail() -> laravel::Result<()> {
    let lock = match database().0.as_str() {
        "postgres" => "lock table jobs in access exclusive mode",
        "mysql" | "mariadb" => "lock tables jobs write",
        _ => {
            left_out("a test can't lock one table there and use the others");
            return Ok(());
        }
    };
    let world = World::default();
    world.state().answer = Some(|_, letter| {
        letter.left_out(&"bo@example.test".into(), &Failure::not_now("The pigeons are tired."));

        Ok(SentMessage::default())
    });
    let app = apart(&world, "locked_queue", |builder| {
        builder.with_env("QUEUE_CONNECTION", "database")
    })
    .await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold(lock, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let began = Instant::now();
        mail::to(["ada@example.test", "bo@example.test"])
            .send(note("News"))
            .await?;
        assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
        let entry = entries().await?.pop().expect("an entry");
        let problem = entry.problem.unwrap_or_default();
        assert_eq!(entry.status, "partly");
        assert!(problem.contains("may still come to those without it."), "{problem}");
        assert!(!problem.contains("waits in the queue"), "{problem}");
        drop(free);

        Ok(())
    })
    .await
}

/// Somebody writes for longer than a mail waits. The entries go on by themselves, and each is there in the end.
#[laravel::test]
async fn entries_that_have_to_wait_are_written_when_there_is_room() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "waiting_entries", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold_the_log(locked, is_free))?;
        is_locked.await.expect("it is locked");
        let orders = join_all((0..20).map(|_| async { send("Order").await.is_ok() }));
        let (sent, waited) = once_they_are_out(&world, 20, orders).await;
        assert_eq!(sent.iter().filter(|went| **went).count(), 20);
        assert!(waited < Duration::from_secs(3), "{waited:?}");
        sleep(Duration::from_millis(500)).await;
        drop(free);
        for _ in 0..50 {
            if rows("mailer_log").await? == 20 {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(rows("mailer_log").await?, 20);
        assert_eq!(world.arrived().len(), 20);

        Ok(())
    })
    .await
}

/// SQLite gives up on a write that waits for five seconds. The entry has a minute there as elsewhere. And one with
/// what the mail said is written in a transaction, which can't go on in another task than it began in.
#[laravel::test]
async fn an_entry_waits_longer_than_the_database_does() -> laravel::Result<()> {
    let world = World::default();
    let app = apart(&world, "patient", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        settings(values! { keeps_content: true }).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold_the_log(locked, is_free))?;
        is_locked.await.expect("it is locked");
        for sent in join_all((0..3).map(|_| async { send("Order").await })).await {
            sent?;
        }
        sleep(Duration::from_secs(6)).await;
        drop(free);
        for _ in 0..100 {
            if rows("mailer_contents").await? == 3 {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (3, 3));
        let tries: Vec<i64> = db::table("mailer_log").pluck("tries").await?;
        assert_eq!(tries, [1, 1, 1]);

        Ok(())
    })
    .await
}

/// An application that is told to stop waits for a while and then ends what is under way. A mail that may have gone,
/// and one whose entry wasn't written, are named in the application's log.
#[test]
fn what_ends_with_the_application_is_named_in_its_log() {
    keep_the_log();
    let world = World::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (free, is_free) = oneshot::channel::<()>();
    let first = runtime.block_on(async {
        let app = apart(&world, "ended", |builder| builder).await;
        app.scope(async || {
            choose(Some(loft("Coop").await?), None).await?;
            let (locked, is_locked) = oneshot::channel();
            laravel::task::background(hold_the_log(locked, is_free))?;
            is_locked.await.expect("it is locked");
            send("Its entry waits").await?;
            let first = world.arrived().remove(0).id;
            assert_eq!(world.asked(), 1);

            // This one's service has it and says nothing.
            world.loft("Coop", Mood::Dawdles);
            laravel::task::background(async { send("On its way").await.map(drop) })?;
            for _ in 0..500 {
                if world.state().asked > 0 {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }

            Ok::<_, laravel::Error>(first)
        })
        .await
        .unwrap()
    });
    let names_first = |words: &str| logged(words).iter().any(|line| line.contains(&first));
    assert!(
        names_first("waits for the email log"),
        "whoever ends it may do so without a word"
    );
    assert!(logged("while a mail was on its way").is_empty());
    runtime.shutdown_timeout(Duration::from_secs(1));
    assert!(names_first("ended before the email log had room"));
    assert_eq!(logged("while a mail was on its way").len(), 1);
    drop(free);
}

/// The clean-up takes the rows of the log and of what emails say in the order a mail writes them. MySQL and
/// MariaDB hold the room behind the last row too: the other way round a mail that has written its entry and
/// not yet what it says would wait for the clean-up, and the clean-up for the mail, until one is ended.
#[laravel::test]
async fn a_mail_and_the_clean_up_never_wait_for_each_other() -> laravel::Result<()> {
    if !["mysql", "mariadb"].contains(&database().0.as_str()) {
        left_out("the room behind the last row is held on MySQL and MariaDB alone");
        return Ok(());
    }
    keep_the_log();
    let world = World::default();
    let app = apart(&world, "beside", |builder| builder).await;
    let (stopped, is_stopped) = oneshot::channel();
    let sending = app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let settings = || db::table("mailer_settings");
        settings().update(values! { keeps_content: true }).await?;
        send("The first").await?;
        send("The second").await?;
        settings().update(values! { cleared_to: 2 }).await?;

        // The next mail writes its entry and stops there.
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        let behind_the_last = "select log_id from mailer_contents where log_id > 2 for update";
        laravel::task::background(hold(behind_the_last, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let next = laravel::task::spawn(send("The third"));
        sleep(Duration::from_millis(300)).await;
        let _ = stopped.send(());
        sleep(Duration::from_millis(500)).await;
        drop(free);
        next.await.expect("no task panics")?;

        Ok::<_, laravel::Error>(())
    });
    let cleaning = async {
        is_stopped.await.expect("the mail is on its way");
        app.command("mailer:clean").await.assert_successful();
    };
    let (sent, ()) = tokio::join!(sending, cleaning);
    sent?;
    // Other tests write lines of their own.
    let mine: Vec<String> = world.arrived().into_iter().map(|one| one.id).collect();
    let mut lines = logged("written into the email log");
    lines.retain(|line| mine.iter().any(|id| line.contains(id)));
    assert_eq!((mine.len(), lines), (3, Vec::new()));
    app.scope(async || {
        assert_eq!(rows("mailer_log").await?, 1);
        assert_eq!(rows("mailer_contents").await?, 1);

        Ok(())
    })
    .await
}

/// Somebody deletes an email from the log that the clean-up is at. Both take the entry before what it said: the
/// other way round each would hold what the other waits for, and the database would end one of them.
#[laravel::test]
async fn a_deletion_and_the_clean_up_never_wait_for_each_other() -> laravel::Result<()> {
    if database().0 == "sqlite" {
        left_out("one connection writes there at a time, so neither holds a row that the other waits for");
        return Ok(());
    }
    let world = World::default();
    let app = apart(&world, "crossed", |builder| builder).await;
    let (stopped, is_stopped) = oneshot::channel();
    let deleting = app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let mut browser = Browser::of(&app, &ada).await;
        choose(Some(loft("Coop").await?), None).await?;
        settings(values! { keeps_content: true }).await?;
        send("The first").await?;
        send("The second").await?;
        settings(values! { cleared_to: 2 }).await?;

        // The clean-up has both entries, and waits for what the first one said.
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        let theirs = "select log_id from mailer_contents where log_id = 1 for update";
        laravel::task::background(hold(theirs, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let _ = stopped.send(());
        sleep(Duration::from_millis(500)).await;
        let freeing = async {
            sleep(Duration::from_millis(500)).await;
            drop(free);
        };
        let (answer, ()) = tokio::join!(browser.bulk("/admin/email-log", "delete", &[2]), freeing);
        answer.assert_redirect();
        let said = answer.notice();
        assert!(said.contains("deleted from the log"), "{said}");

        Ok::<_, laravel::Error>(())
    });
    let cleaning = async {
        is_stopped.await.expect("it is held");
        app.command("mailer:clean").await.assert_successful();
    };
    let (deleted, ()) = tokio::join!(deleting, cleaning);
    deleted?;
    app.scope(async || {
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (0, 0));

        Ok(())
    })
    .await
}

/// The clean-up holds the room of the log's newest entries while it deletes what their mails said, and
/// waits there for whoever holds that. It gives up, at the server too, and mails have their entries again.
///
/// The application is as one that is served: in the environment `testing` a change is a part of a test's
/// transaction, so the server isn't told how long this one may take.
#[laravel::test]
async fn a_clean_up_that_has_to_wait_holds_the_log_for_ten_seconds() -> laravel::Result<()> {
    if !["mysql", "mariadb"].contains(&database().0.as_str()) {
        left_out("the room of the newest entries is held on MySQL and MariaDB alone");
        return Ok(());
    }
    keep_the_log();
    let world = World::default();
    let app = apart(&world, "held", |builder| builder.with_env("APP_ENV", "staging")).await;
    let (stopped, is_stopped) = oneshot::channel();
    let (gave_up, has_given_up) = oneshot::channel();
    let holding = app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let settings = || db::table("mailer_settings");
        settings().update(values! { keeps_content: true }).await?;
        send("The first").await?;
        send("The second").await?;
        settings()
            .update(values! { cleared_to: 2, keeps_content: false })
            .await?;

        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        let theirs = "select log_id from mailer_contents where log_id = 1 for update";
        laravel::task::background(hold(theirs, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let _ = stopped.send(());
        let took: Duration = has_given_up.await.expect("the clean-up ends");
        assert!(took < Duration::from_secs(14), "{took:?}");
        // What it held is free, though the other one still holds the text. The server ends the clean-up by itself,
        // a second or two after it gave up, so the entry may come after the mail has gone. Left to its own limit
        // the server would hold the room for forty seconds more.
        send("The third").await?;
        let free_again = Instant::now() + Duration::from_secs(10);
        while !entries()
            .await?
            .iter()
            .any(|one| one.subject.as_deref() == Some("The third"))
        {
            assert!(Instant::now() < free_again, "the server still holds the log's room");
            sleep(Duration::from_millis(50)).await;
        }
        drop(free);

        Ok::<_, laravel::Error>(())
    });
    let cleaning = async {
        is_stopped.await.expect("the text is held");
        let began = Instant::now();
        let ended = app.command("mailer:clean").await;
        ended.assert_failed();
        let _ = gave_up.send(began.elapsed());
    };
    let (held, ()) = tokio::join!(holding, cleaning);
    held?;
    app.scope(async || {
        assert_eq!(
            rows("mailer_log").await?,
            3,
            "nothing of a stretch that was given up is made"
        );

        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("mailer:clean").await.assert_successful();
    app.scope(async || {
        assert_eq!((rows("mailer_log").await?, rows("mailer_contents").await?), (1, 0));

        Ok(())
    })
    .await
}

/// Holds the log so that nobody can write into it, until `is_free` is told or dropped.
async fn hold_the_log(locked: oneshot::Sender<()>, is_free: oneshot::Receiver<()>) -> laravel::Result<()> {
    match database().0.as_str() {
        "postgres" => hold("lock table mailer_log in access exclusive mode", locked, is_free).await,
        "sqlite" => {
            db::transaction(async move |_| {
                // There a single writer keeps all the others out.
                db::table("mailer_presses")
                    .insert(values! { user_id: 1, what: "x", created_at: laravel::now().timestamp() })
                    .await?;
                let _ = locked.send(());
                let _ = is_free.await;
                Ok(())
            })
            .await
        }
        _ => hold("lock tables mailer_log write", locked, is_free).await,
    }
}

/// Holds a table with the statement `lock` until `is_free` is told or dropped.
async fn hold(lock: &'static str, locked: oneshot::Sender<()>, is_free: oneshot::Receiver<()>) -> laravel::Result<()> {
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
}

/// A migration, say, holds the settings' table.
#[laravel::test]
async fn settings_that_are_locked_are_waited_for_three_seconds_and_hold_no_connections() -> laravel::Result<()> {
    let lock = match database().0.as_str() {
        "postgres" => "lock table mailer_settings in access exclusive mode",
        "mysql" | "mariadb" => "lock tables mailer_settings write",
        _ => {
            left_out("a test can't lock one table there and use the others");
            return Ok(());
        }
    };
    let world = World::default();
    let app = apart(&world, "locked", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold(lock, locked, is_free))?;
        is_locked.await.expect("it is locked");
        // What the first of them asked still stands behind the lock when the next ones come.
        for _ in 0..4 {
            let began = Instant::now();
            let codes = join_all((0..30).map(|_| laravel::task::spawn(code())));
            let page = async {
                sleep(Duration::from_millis(500)).await;
                let began = Instant::now();
                rows("accounts").await.map(|_| began.elapsed())
            };
            let (codes, page) = tokio::join!(codes, page);
            assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
            assert!(page? < Duration::from_millis(500), "somebody else's page waits");
            for one in codes {
                let why = format!("{:#}", one?.unwrap_err());
                assert!(why.contains("the mail settings can't be read"), "{why}");
            }
        }
        drop(free);
        assert_eq!(world.asked(), 0);
        sleep(Duration::from_millis(500)).await;
        code().await?;
        assert_eq!(world.brought_by(), ["Coop"]);

        Ok(())
    })
    .await
}

/// The settings can be read by nobody, and each connection to the database is in a transaction that sends a mail.
/// The transactions end in a moment all the same, and give their connections back.
#[laravel::test]
async fn settings_that_are_locked_hold_no_transaction_that_sends_a_mail() -> laravel::Result<()> {
    let lock = match database().0.as_str() {
        "postgres" => "lock table mailer_settings in access exclusive mode",
        "mysql" | "mariadb" => "lock tables mailer_settings write",
        _ => {
            left_out("a test can't lock one table there and use the others");
            return Ok(());
        }
    };
    let world = World::default();
    let app = apart(&world, "locked_inside", |builder| builder).await;
    app.scope(async || {
        choose(Some(loft("Coop").await?), None).await?;
        let (locked, is_locked) = oneshot::channel();
        let (free, is_free) = oneshot::channel::<()>();
        laravel::task::background(hold(lock, locked, is_free))?;
        is_locked.await.expect("it is locked");
        let began = Instant::now();
        let mails = join_all((0..10).map(|_| {
            laravel::task::spawn(async {
                db::transaction(async |_| {
                    rows("accounts").await?;
                    let why = format!("{:#}", send("Order").await.unwrap_err());
                    // What the transaction did before the mail is whole.
                    rows("accounts").await?;
                    Ok(why)
                })
                .await
            })
        }));
        let page = async {
            sleep(Duration::from_millis(500)).await;
            let began = Instant::now();
            rows("accounts").await.map(|_| began.elapsed())
        };
        let (mails, page) = tokio::join!(mails, page);
        assert!(began.elapsed() < Duration::from_secs(6), "{:?}", began.elapsed());
        assert!(page? < Duration::from_secs(5), "somebody else's page waits");
        for one in mails {
            let why = one??;
            assert!(why.contains("the mail settings can't be read"), "{why}");
        }
        drop(free);
        sleep(Duration::from_millis(500)).await;
        db::transaction(async |_| send("Order").await).await?;
        assert_eq!(world.brought_by(), ["Coop"]);

        Ok(())
    })
    .await
}
