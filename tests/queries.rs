//! What the package costs: nothing on a page but its items in the menu, one statement with a mail
//! while nothing is chosen, and two once a connection is.

mod common;

use std::sync::{Arc, Mutex, PoisonError};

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

    /// Those since the last look that name a table of this package's.
    fn own(&self) -> Vec<String> {
        self.take().into_iter().filter(|sql| sql.contains("mailer_")).collect()
    }
}

/// The pages the README's table is about, and how many bytes of data the package may add to each.
/// It is the four items of its menu.
const PAGES: [(&str, usize); 6] = [
    ("/admin", 330),
    ("/admin/packages", 330),
    ("/admin/roles", 330),
    ("/admin/users", 330),
    ("/admin/users/new", 330),
    ("/admin/profile", 330),
];

/// What a sign-in runs, and each page after it with the length of its data.
async fn cost(app: &laravel::Application) -> laravel::Result<(Vec<String>, Vec<(Vec<String>, usize)>)> {
    let ada = account("Ada", "administrator").await?;
    let queries = Queries::listen();
    let mut browser = Browser::new(app);
    browser.get("/admin/login").await;
    // A mail that was sent before this has work of its own behind it.
    loop {
        queries.take();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if queries.take().is_empty() {
            break;
        }
    }
    browser
        .post("/admin/login", &[("email", ada.email.as_str()), ("password", PASSWORD)])
        .await
        .assert_redirect();
    let sign_in = queries.take();
    // The first answer after a sign-in carries what only that one does.
    browser.page("/admin").await;
    let mut pages = Vec::new();
    for (path, _) in PAGES {
        queries.take();
        let page = browser.page(path).await;
        pages.push((queries.take(), page.to_string().len()));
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
        send("Before anybody chose").await?;
        let own = queries.take();
        assert_eq!(own.len(), 1, "how mail goes is read, and nothing is written: {own:#?}");

        let (main, backup) = (loft("Coop").await?, loft("Barn").await?);
        choose(Some(main), Some(backup)).await?;
        queries.take();
        send("Through a connection").await?;
        let own = queries.take();

        assert_eq!(
            own.len(),
            2,
            "how mail goes with both connections, and the entry: {own:#?}"
        );

        world.loft("Coop", Mood::Later);
        send("Through the backup").await?;
        let own = queries.take();
        assert_eq!(own.len(), 2, "a second try costs no statement: {own:#?}");
        world.loft("Coop", Mood::Well);

        settings(values! { keeps_content: true }).await?;
        queries.take();
        send("Kept whole").await?;
        assert_eq!(
            queries.own().len(),
            4,
            "and what it says, with a look whether that is still to be kept"
        );

        settings(values! { keeps_log: false }).await?;
        queries.take();
        send("Without a log").await?;
        assert_eq!(queries.take().len(), 1);

        settings(values! { stopped: true, keeps_log: true, keeps_content: false }).await?;
        queries.take();
        send("Not sent").await?;
        let own = queries.take();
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
            ("/admin/email-log/1/card".to_owned(), 4),
        ] {
            queries.take();
            let page = browser.page(&path).await;
            let own = queries.own();
            println!("{path}: {} statements, {} bytes", own.len(), page.to_string().len());
            assert!(own.len() <= most, "{path}: {own:#?}");
        }

        Ok(())
    })
    .await
}
