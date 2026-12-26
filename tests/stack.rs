//! How much of a thread's stack a mail needs, in a build without optimization. It is here alone: what runs out of
//! stack ends the whole run.

mod common;

use laravel::mail;
use serde_json::json;

use common::post_office::PostOffice;
use common::{World, choose, entries, note, smtp, with_office};

/// A thread has 2 MB, and an application puts layers of its own around a mail.
const ENOUGH: usize = 800;

#[test]
fn a_mail_needs_less_than_half_of_a_threads_stack() {
    let enough = std::env::var("STACK_KB")
        .ok()
        .and_then(|kb| kb.parse().ok())
        .unwrap_or(ENOUGH);
    let sending = std::thread::Builder::new().stack_size(enough * 1024).spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let world = World::default();
            let office = PostOffice::open().await;
            let app = with_office(&world, &office).create();
            app.scope(async || {
                choose(Some(smtp(&office, json!({}), "").await?), None).await?;
                mail::to("ada@example.test").send(note("A mail")).await?;
                assert_eq!((office.taken().len(), entries().await?.len()), (1, 1));

                Ok::<_, laravel::Error>(())
            })
            .await
        })
    });
    sending.unwrap().join().unwrap().unwrap();
}
