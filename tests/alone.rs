//! What only a process of its own shows: what it writes on its error stream, and what its environment does to it.
//! Each test here starts this program once more, for the one test beside it that does the work.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

use common::*;
use otwdesign_mailer::http;

const ALONE: &str = "MAILER_TEST_ALONE";

/// Whether this process was started for the test that asks.
fn is_alone() -> bool {
    std::env::var(ALONE).is_ok()
}

/// Runs the test `name` in a process of its own, and gives what that wrote.
fn alone(name: &str, environment: &[(&str, String)]) -> String {
    let done = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(ALONE, "1")
        .envs(environment.iter().map(|(key, value)| (key, value)))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success() && said.contains("1 passed"), "{said}");

    said.into_owned()
}

/// A server on this machine that answers everything with its `name`, and its port.
fn server(name: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4_096]);
            let body = format!("{{\"by\":\"{name}\"}}");
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    port
}

/// A service is another's code, and its last words may be the key it was given.
#[test]
fn a_service_that_breaks_down_prints_no_key() {
    let said = alone("breaks_down", &[]);
    assert_eq!(
        said.matches("a connection's service broke down at tests/common/mod.rs")
            .count(),
        3,
        "{said}"
    );
    assert!(!said.contains("a cat with") && !said.contains("whistle of"), "{said}");
    // Everybody else's are printed as they were.
    assert!(said.contains("somebody else's last words"), "{said}");
}

#[laravel::test]
async fn breaks_down() -> laravel::Result<()> {
    if !is_alone() {
        left_out("`breaks_down`: the test above starts it in a process of its own, where it does its work.");
        return Ok(());
    }
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        let ada = account("Ada", "administrator").await?;
        let coop = loft("Coop").await?;
        choose(Some(coop), None).await?;
        world.loft("Coop", Mood::Panics);
        assert!(send("Hello").await.is_err());
        world.state().cant_count = true;
        assert!(send("Hello").await.is_err());
        world.state().cant_count = false;

        world.state().judging = Mood::Panics;
        let mut browser = Browser::of(&app, &ada).await.with_password(PASSWORD);
        let saved = browser
            .saves(
                &format!("/admin/email-connections/{coop}/edit"),
                &[("pigeons_loft", "Barn"), ("pigeons_whistle", "whistle of Barn")],
            )
            .await;
        assert!(said(&saved).contains("couldn't be checked now"));
        std::thread::spawn(|| panic!("somebody else's last words"))
            .join()
            .unwrap_err();

        Ok(())
    })
    .await
}

/// A proxy looks a name up itself, and could be led elsewhere than where this side looked.
#[test]
fn a_server_that_somebody_named_is_asked_without_a_proxy() {
    let (inside, proxy) = (server("the server"), server("the proxy"));
    alone(
        "asks_two_servers",
        &[
            ("HTTP_PROXY", format!("http://127.0.0.1:{proxy}")),
            ("http_proxy", format!("http://127.0.0.1:{proxy}")),
            ("MAILER_TEST_INSIDE", inside.to_string()),
        ],
    );
}

#[laravel::test]
async fn asks_two_servers() -> laravel::Result<()> {
    if !is_alone() {
        left_out("`asks_two_servers`: the test above starts it in a process of its own, where it does its work.");
        return Ok(());
    }
    let port = std::env::var("MAILER_TEST_INSIDE")?;
    let app = with(&World::default())
        .with_env("MAILER_HOSTS_INSIDE", format!("localhost:{port}"))
        .create();
    app.scope(async || {
        let by = async |client: &laravel::http::client::Client, url: &str| -> laravel::Result<String> {
            let answer = http::ask("Pigeon post", client.get(url)).await?.accepted(|_| None)?;

            Ok(answer["by"].as_str().unwrap_or_default().to_owned())
        };
        let url = format!("http://localhost:{port}/");
        assert_eq!(by(&http::client_to(&url)?, &url).await?, "the server");
        // What this package's own code names goes as the environment says.
        assert_eq!(by(http::client(), "http://api.pigeons.example/").await?, "the proxy");

        Ok(())
    })
    .await
}
