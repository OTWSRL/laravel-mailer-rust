//! "Lost your password?" of the admin, where a mail that is promised is one this package sends, or keeps back.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use laravel::config::mail::MailerConfig;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use otwdesign_admin::mail::{Leaving, Reach, leaves_site, reaches_people};

const LOST: &str = "/admin/login/lost-password";
const NO_MAIL: &str = "send email at the moment, so no link can be sent";

/// Asks for a link for `email`, gives a mail that shouldn't go the time to go, and says what the page says.
async fn asks(app: &Application, email: &str) -> String {
    let answer = app.post(LOST).form([("email", email)]).await;
    answer.assert_redirect_to(LOST);
    laravel::task::sleep(300.milliseconds()).await;

    app.get(LOST).with_cookies_from(&answer).await.text()
}

/// Waits until a mail was brought, and says by whom: the link goes out beside the answer.
async fn brought(world: &World) -> Vec<String> {
    until(async || !world.state().arrived.is_empty()).await;

    world.brought_by()
}

/// "Do not send any email" is no moment's trouble: nothing leaves until somebody takes the tick out. So the page
/// says that no mail can be sent, and promises none.
#[laravel::test]
async fn no_link_is_promised_while_the_settings_keep_every_mail_back() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        app.get(LOST).await.assert_see("Get New Password");
        settings(values! { stopped: true }).await?;
        assert_eq!(leaves_site().await, Leaving::SwitchedOff);
        assert_eq!(reaches_people().await, Reach::CantTell, "nobody's code falls away");
        app.get(LOST)
            .await
            .assert_see(NO_MAIL)
            .assert_dont_see("Get New Password");
        for email in ["ada@example.test", "nobody@example.test"] {
            assert!(asks(&app, email).await.contains(NO_MAIL), "{email}");
        }
        assert_eq!(world.asked(), 0);
        assert_eq!(rows("admin_password_links").await?, 0, "nobody's turn is used up");

        // The tick is taken out: the link goes at once.
        settings(values! { stopped: false }).await?;
        assert!(asks(&app, "ada@example.test").await.contains("is on its way"));
        assert_eq!(brought(&world).await, ["Coop"]);

        Ok(())
    })
    .await
}

/// The connection was taken away again, and behind it the application writes its mail into the log. It is no new site,
/// so nobody is let in without a code. But a link in a log is one for whoever reads the log.
#[laravel::test]
async fn no_link_goes_into_the_log_where_the_connection_was_taken_away() -> laravel::Result<()> {
    keep_the_log();
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "log").create();
    app.scope(async || {
        account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        settings(values! { set_up: true }).await?;
        choose(None, None).await?;
        assert_eq!(leaves_site().await, Leaving::SwitchedOff);
        assert_eq!(reaches_people().await, Reach::CantTell, "nobody's code falls away");
        let page = asks(&app, "ada@example.test").await;
        let lines = logged("new-password#");
        assert!(lines.is_empty(), "{lines:#?}");
        assert!(page.contains(NO_MAIL), "{page}");
        assert_eq!(rows("admin_password_links").await?, 0);

        Ok(())
    })
    .await
}

/// Each state of the settings, and what a page may promise in it.
#[laravel::test]
async fn only_what_somebody_had_so_is_called_switched_off() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).with_env("MAIL_MAILER", "log").create();
    app.scope(async || {
        assert_eq!(leaves_site().await, Leaving::NeverSetUp, "a new site");
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        assert_eq!(leaves_site().await, Leaving::MayArrive);
        // A connection that broke is somebody's to mend: its mails fail, and the log says so.
        db::table("mailer_connections")
            .filter(col("id").eq(coop))
            .update(values! { secrets: "?" })
            .await?;
        assert_eq!(leaves_site().await, Leaving::MayArrive);
        // Switched off, whatever else is wrong, and whether one is chosen or not.
        settings(values! { stopped: true, set_up: true }).await?;
        assert_eq!(leaves_site().await, Leaving::SwitchedOff);
        choose(None, None).await?;
        assert_eq!(leaves_site().await, Leaving::SwitchedOff);
        // Settings that can't be read say nothing of what somebody chose.
        db::table("mailer_settings").delete().await?;
        assert_eq!(leaves_site().await, Leaving::MayArrive);
        assert_eq!(reaches_people().await, Reach::CantTell);

        Ok(())
    })
    .await
}

/// The connections in a failover beside a mailer that sends. While nothing may be sent they take each mail and keep
/// it back. While none is chosen they refuse it, and it goes out by the next member.
#[laravel::test]
async fn in_a_failover_the_next_member_sends_what_the_connections_refuse() -> laravel::Result<()> {
    // By the application's own choice, and with the connections in front of that failover as well as in it.
    for in_front in [false, true] {
        let world = World::default();
        let app = with(&world)
            .with_env("MAILER_TAKE_OVER", "false")
            .with_config(move |config, _| {
                config
                    .mail
                    .add_mailer("both", MailerConfig::failover(["connections", "own"]));
                config.mail.default = "both".to_owned();
                if in_front {
                    otwdesign_mailer::take_over(config);
                }
            })
            .create();
        app.scope(async || {
            account("Ada", "administrator").await?;
            settings(values! { stopped: true, set_up: true }).await?;
            assert_eq!(leaves_site().await, Leaving::SwitchedOff, "{in_front}");
            send("Kept back").await?;
            assert_eq!(world.brought_by(), [""; 0], "{in_front}");
            settings(values! { stopped: false }).await?;
            assert_eq!(leaves_site().await, Leaving::MayArrive, "{in_front}");
            assert!(asks(&app, "ada@example.test").await.contains("is on its way"));
            assert_eq!(brought(&world).await, ["own"], "{in_front}");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// What the page and an ask cost with this package: the settings and the connections in one read, whatever they say.
#[laravel::test]
async fn a_promise_costs_one_read_of_the_settings() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        let heard = Arc::new(Mutex::new(Vec::new()));
        db::listen({
            let heard = Arc::clone(&heard);
            move |query| heard.lock().unwrap().push(query.sql.clone())
        });
        for stopped in [false, true] {
            settings(values! { stopped: stopped }).await?;
            heard.lock().unwrap().clear();
            app.get(LOST).await.assert_ok();
            let ran = std::mem::take(&mut *heard.lock().unwrap());
            assert_eq!(ran.len(), 1, "{stopped}: {ran:#?}");
        }

        Ok(())
    })
    .await
}
