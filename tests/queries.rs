//! What the package costs: nothing on a page but its items in the menu, one statement with a mail
//! while nothing is chosen, and two once a connection is.

mod common;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::*;
use laravel::db::{self, values};

/// Every statement run since the last look.
#[derive(Clone, Default)]
struct Queries(Arc<Mutex<Vec<String>>>);

impl Queries {
    fn listen() -> Self {
        let queries = Self::default();
        let seen = queries.clone();
        db::listen(move |query| {
            seen.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(query.sql.clone());
        });

        queries
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Waits until nothing is run any more, and says what was: a mail that was sent earlier may have work of its own
    /// behind it.
    async fn quiet(&self) -> Vec<String> {
        let mut ran = self.take();
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let more = self.take();
            if more.is_empty() {
                return ran;
            }
            ran.extend(more);
        }
    }

    /// What `work` comes to, and the statements it runs. Behind one mail in a hundred the log is cleaned up, which is
    /// none of the mail's own: then it is counted once more. The clean-up begins with the presses of people, and by the time
    /// the mail is through it may have come no further, or not have begun.
    async fn of<T>(&self, mut work: impl AsyncFnMut() -> laravel::Result<T>) -> laravel::Result<(T, Vec<String>)> {
        self.quiet().await;
        loop {
            let done = work().await?;
            let ran = self.take();
            let behind = self.quiet().await;
            if !ran.iter().chain(&behind).any(|sql| sql.contains("mailer_presses")) {
                return Ok((done, ran));
            }
        }
    }
}

/// The pages the README's table is about, and how many bytes of data the package may add to each.
/// It is the four items of its menu.
const PAGES: [(&str, usize); 6] = [
    ("/admin", 326),
    ("/admin/packages", 326),
    ("/admin/roles", 326),
    ("/admin/users", 326),
    ("/admin/users/new", 326),
    ("/admin/profile", 326),
];

/// The bytes of `page`, each number counted as one. A server goes on counting rows where the test before stopped, and
/// "10" is longer than "9".
fn weight(page: &str) -> usize {
    let next = page.bytes().skip(1).chain(*b" ");

    page.bytes()
        .zip(next)
        .filter(|(one, next)| !(one.is_ascii_digit() && next.is_ascii_digit()))
        .count()
}

/// What a sign-in runs, and each page after it with the weight of its data.
async fn cost(app: &laravel::Application) -> laravel::Result<(Vec<String>, Vec<(Vec<String>, usize)>)> {
    let ada = account("Ada", "administrator").await?;
    let queries = Queries::listen();
    let mut browser = Browser::new(app);
    browser.get("/admin/login").await;
    queries.quiet().await;
    browser.signs_in(&ada.email, PASSWORD).await.assert_redirect();
    let sign_in = queries.take();
    // The first answer after a sign-in carries what only that one does.
    browser.page("/admin").await;
    let mut pages = Vec::new();
    for (path, _) in PAGES {
        queries.take();
        let page = browser.page(path).await;
        pages.push((queries.take(), weight(&page.to_string())));
    }

    Ok((sign_in, pages))
}

#[laravel::test]
async fn a_page_and_a_sign_in_run_no_statement_of_it() -> laravel::Result<()> {
    let world = World::default();
    let app = without(&world).create();
    let (sign_in, pages) = app.scope(async || cost(&app).await).await?;
    let app = with(&world).create();
    let (installed_sign_in, installed) = app.scope(async || cost(&app).await).await?;
    let app = with(&world).create();
    let (used_sign_in, used) = app
        .scope(async || {
            let main = loft("Coop").await?;
            choose(Some(main), None).await?;
            send("One").await?;

            cost(&app).await
        })
        .await?;

    assert_eq!(sign_in, installed_sign_in);
    assert_eq!(sign_in, used_sign_in);
    for (nth, (path, most)) in PAGES.iter().enumerate() {
        assert_eq!(pages[nth].0, installed[nth].0, "{path} runs other statements");
        assert_eq!(pages[nth].0, used[nth].0, "{path} runs other statements");
        let (more, in_use) = (installed[nth].1 - pages[nth].1, used[nth].1 - pages[nth].1);
        println!(
            "{path}: {} statements; {} bytes without it, {more} more installed, {in_use} more in use",
            pages[nth].0.len(),
            pages[nth].1
        );
        assert!(
            more <= *most && in_use <= *most,
            "{path}: {more} and {in_use} bytes more"
        );
    }

    Ok(())
}

#[laravel::test]
async fn a_mail_runs_what_is_written_here() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let queries = Queries::listen();
        let (_, own) = queries.of(async || send("Before anybody chose").await).await?;
        assert_eq!(own.len(), 1, "how mail goes is read, and nothing is written: {own:#?}");

        let (main, backup) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(main), Some(backup)).await?;
        let (_, own) = queries.of(async || send("Through a connection").await).await?;
        assert_eq!(
            own.len(),
            2,
            "how mail goes with both connections, and the entry: {own:#?}"
        );

        world.loft("Coop", Mood::Later);
        let (_, own) = queries.of(async || send("Through the backup").await).await?;
        assert_eq!(own.len(), 2, "a second try costs no statement: {own:#?}");
        world.loft("Coop", Mood::Well);

        settings(values! { keeps_content: true }).await?;
        let (_, own) = queries.of(async || send("Kept whole").await).await?;
        let own: Vec<_> = own.iter().filter(|sql| sql.contains("mailer_")).collect();
        assert_eq!(
            own.len(),
            4,
            "and what it says, with a look whether that is still to be kept: {own:#?}"
        );

        settings(values! { keeps_log: false }).await?;
        let (_, own) = queries.of(async || send("Without a log").await).await?;
        assert_eq!(own.len(), 1, "{own:#?}");

        settings(values! { stopped: true, keeps_log: true, keeps_content: false }).await?;
        let (_, own) = queries.of(async || send("Not sent").await).await?;
        assert_eq!(own.len(), 2, "{own:#?}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_screens_run_what_is_written_here() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let main = loft("Coop").await?;
        choose(Some(main), None).await?;
        for nth in 0..30 {
            send(&format!("Mail {nth}")).await?;
        }
        let entry: i64 = db::table("mailer_log")
            .max("id")
            .await?
            .expect("thirty mails were sent");
        let mut browser = Browser::of(&app, &ada).await;
        let queries = Queries::listen();
        for (path, most) in [
            // How mail stands for the list and for what is under it, the connections, and how many.
            ("/admin/email-connections".to_owned(), 5),
            // The admin asks for the fields, the values and the card apart, and may have them at once.
            (format!("/admin/email-connections/{main}/edit"), 5),
            ("/admin/settings/email".to_owned(), 4),
            // How mail stands twice, a page of entries, the names of their connections, their
            // number, and whether there is anything to delete.
            ("/admin/email-log".to_owned(), 6),
            (format!("/admin/email-log/{entry}/card"), 4),
        ] {
            let (page, own) = queries.of(async || Ok(browser.page(&path).await)).await?;
            let own: Vec<_> = own.iter().filter(|sql| sql.contains("mailer_")).collect();
            println!("{path}: {} statements, {} bytes", own.len(), page.to_string().len());
            assert!(own.len() <= most, "{path}: {own:#?}");
        }

        Ok(())
    })
    .await
}
