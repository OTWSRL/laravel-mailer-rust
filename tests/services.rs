//! The six services with an HTTP API: what each is asked, and what is made of its answers. The
//! framework's own fake stands in for them; no service is contacted. What only a connection can
//! do, such as break, is tried with a server of the test's own.

mod common;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::*;
use laravel::http::client::{self, response};
use laravel::mail::{self, Attachment, Message, resend};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use otwdesign_admin::mail::{Reach, reaches_people};
use otwdesign_mailer::{End, Failure, http};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const KEY: &str = "k3y-of-the-service";

/// A mail with all there is to a mail.
fn whole() -> Message {
    Message::new()
        .from(("shop@example.test", "The shop, \"open\""))
        .reply_to("answers@example.test")
        .subject("Grüße")
        .text("words")
        .html("<p>words</p><img src=\"cid:logo\">")
        .header("X-Shop", "yes")
        .tag("kind", "order")
        .attach(Attachment::from_bytes("a file", "file.txt"))
        .embed("logo", Attachment::from_bytes("a picture", "logo.png"))
}

async fn send_whole() -> laravel::Result<laravel::mail::SentMessage> {
    mail::to(("ada@example.test", "Ada"))
        .cc("bo@example.test")
        .bcc("cy@example.test")
        .send(whole())
        .await
}

async fn chosen(service: &str, settings: Value, secret: &str) -> laravel::Result<()> {
    laravel::db::table("mailer_connections").delete().await?;
    let id = connection("Service", service, settings, json!({ secret: KEY })).await?;

    choose(Some(id), None).await
}

const FROM: &str = "\"The shop, \\\"open\\\"\" <shop@example.test>";

#[laravel::test]
async fn resend_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("resend", json!({}), "key").await?;
        assert_eq!(reaches_people().await, Reach::People);
        let http = client::fake()
            .with(
                "https://api.resend.com/emails",
                response().json(json!({ "id": "re-1" })),
            )
            .prevent_stray_requests();
        let sent = send_whole().await?;
        assert_eq!(sent.id(), Some("re-1"));

        let asked = http.sent();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].has_header("Authorization", &format!("Bearer {KEY}")));
        assert_eq!(
            asked[0].header("Idempotency-Key").map(str::len),
            Some(36),
            "the mail's own id"
        );
        assert_eq!(
            asked[0].json::<Value>()?,
            json!({
                "from": FROM,
                "to": ["Ada <ada@example.test>"],
                "cc": ["bo@example.test"],
                "bcc": ["cy@example.test"],
                "reply_to": ["answers@example.test"],
                "subject": "Grüße",
                "text": "words",
                "html": "<p>words</p><img src=\"cid:logo\">",
                "headers": { "X-Shop": "yes" },
                "tags": [{ "name": "kind", "value": "order" }],
                "attachments": [
                    { "filename": "file.txt", "content_type": "text/plain", "content": STANDARD.encode("a file") },
                    {
                        "filename": "logo.png",
                        "content_type": "image/png",
                        "content": STANDARD.encode("a picture"),
                        "content_id": "logo"
                    },
                ],
            })
        );

        // What the framework's own options say to Resend it is told here too.
        mail::to("ada@example.test")
            .send(
                Message::new()
                    .subject("Hello")
                    .with(resend::Template::new("welcome").variable("name", "Ada"))
                    .with(resend::Topic::new("news")),
            )
            .await?;
        let asked: Value = http.sent()[1].json()?;
        assert_eq!(
            asked["template"],
            json!({ "id": "welcome", "variables": { "name": "Ada" } })
        );
        assert_eq!(asked["topic_id"], "news");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn postmark_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("postmark", json!({}), "token").await?;
        let http = client::fake()
            .with(
                "https://api.postmarkapp.com/email",
                response().json(json!({ "MessageID": "pm-1", "ErrorCode": 0 })),
            )
            .prevent_stray_requests();
        assert_eq!(send_whole().await?.id(), Some("pm-1"));

        let asked = &http.sent()[0];
        assert!(asked.has_header("X-Postmark-Server-Token", KEY));
        assert_eq!(
            asked.json::<Value>()?,
            json!({
                "From": FROM,
                "To": "Ada <ada@example.test>",
                "Cc": "bo@example.test",
                "Bcc": "cy@example.test",
                "ReplyTo": "answers@example.test",
                "Subject": "Grüße",
                "TextBody": "words",
                "HtmlBody": "<p>words</p><img src=\"cid:logo\">",
                "MessageStream": "outbound",
                "Headers": [{ "Name": "X-Shop", "Value": "yes" }],
                "Attachments": [
                    { "Name": "file.txt", "ContentType": "text/plain", "Content": STANDARD.encode("a file") },
                    {
                        "Name": "logo.png",
                        "ContentType": "image/png",
                        "Content": STANDARD.encode("a picture"),
                        "ContentID": "cid:logo"
                    },
                ],
            })
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn sendgrid_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("sendgrid", json!({ "region": "eu" }), "key").await?;
        let http = client::fake()
            .with(
                "https://api.eu.sendgrid.com/v3/mail/send",
                response().status(202).header("X-Message-Id", "sg-1").body(""),
            )
            .prevent_stray_requests();
        assert_eq!(send_whole().await?.id(), Some("sg-1"));

        let asked = &http.sent()[0];
        assert!(asked.has_header("Authorization", &format!("Bearer {KEY}")));
        assert_eq!(
            asked.json::<Value>()?,
            json!({
                "personalizations": [{
                    "to": [{ "email": "ada@example.test", "name": "Ada" }],
                    "cc": [{ "email": "bo@example.test" }],
                    "bcc": [{ "email": "cy@example.test" }],
                }],
                "from": { "email": "shop@example.test", "name": "The shop, \"open\"" },
                "reply_to_list": [{ "email": "answers@example.test" }],
                "subject": "Grüße",
                "content": [
                    { "type": "text/plain", "value": "words" },
                    { "type": "text/html", "value": "<p>words</p><img src=\"cid:logo\">" },
                ],
                "headers": { "X-Shop": "yes" },
                "attachments": [
                    {
                        "filename": "file.txt",
                        "type": "text/plain",
                        "content": STANDARD.encode("a file"),
                        "disposition": "attachment"
                    },
                    {
                        "filename": "logo.png",
                        "type": "image/png",
                        "content": STANDARD.encode("a picture"),
                        "disposition": "inline",
                        "content_id": "logo"
                    },
                ],
            })
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn brevo_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("brevo", json!({}), "key").await?;
        let http = client::fake()
            .with(
                "https://api.brevo.com/v3/smtp/email",
                response().status(201).json(json!({ "messageId": "<br-1>" })),
            )
            .prevent_stray_requests();
        assert_eq!(send_whole().await?.id(), Some("<br-1>"));

        let asked = &http.sent()[0];
        assert!(asked.has_header("api-key", KEY));
        assert_eq!(
            asked.json::<Value>()?,
            json!({
                "sender": { "email": "shop@example.test", "name": "The shop, \"open\"" },
                "to": [{ "email": "ada@example.test", "name": "Ada" }],
                "cc": [{ "email": "bo@example.test" }],
                "bcc": [{ "email": "cy@example.test" }],
                "replyTo": { "email": "answers@example.test" },
                "subject": "Grüße",
                "textContent": "words",
                "htmlContent": "<p>words</p><img src=\"cid:logo\">",
                "headers": { "X-Shop": "yes" },
                "attachment": [
                    { "name": "file.txt", "content": STANDARD.encode("a file") },
                    { "name": "logo.png", "content": STANDARD.encode("a picture") },
                ],
            })
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn mailgun_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("mailgun", json!({ "domain": "mg.example.com", "region": "us" }), "key").await?;
        let http = client::fake()
            .with(
                "https://api.mailgun.net/v3/mg.example.com/messages",
                response().json(json!({ "id": "<mg-1>", "message": "Queued. Thank you." })),
            )
            .prevent_stray_requests();
        assert_eq!(send_whole().await?.id(), Some("<mg-1>"));

        let asked = &http.sent()[0];
        let basic = STANDARD.encode(format!("api:{KEY}"));
        assert!(asked.has_header("Authorization", &format!("Basic {basic}")));
        assert!(asked.has_file("attachment", "file.txt") && asked.has_file("inline", "logo"));
        let fields = asked.data();
        for (name, value) in [
            ("from", FROM),
            ("to", "Ada <ada@example.test>"),
            ("cc", "bo@example.test"),
            ("bcc", "cy@example.test"),
            ("subject", "Grüße"),
            ("text", "words"),
            ("html", "<p>words</p><img src=\"cid:logo\">"),
            ("h:Reply-To", "answers@example.test"),
            ("h:X-Shop", "yes"),
        ] {
            assert_eq!(fields[name], value, "{name}: {fields}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn amazon_ses_is_asked_as_it_asks_to_be() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        let settings = json!({ "key": "AKIDEXAMPLE", "region": "eu-west-1", "set": "news" });
        let id = connection(
            "SES",
            "ses",
            json!({ "key": "AKIDEXAMPLE", "region": "eu-west-1" }),
            json!({ "secret": KEY }),
        )
        .await?;
        // The set is free to change: the secret stays readable.
        laravel::db::table("mailer_connections")
            .update(laravel::db::values! { settings: settings.to_string() })
            .await?;
        choose(Some(id), None).await?;
        let http = client::fake()
            .with(
                "https://email.eu-west-1.amazonaws.com/v2/email/outbound-emails",
                response().json(json!({ "MessageId": "ses-1" })),
            )
            .prevent_stray_requests();
        assert_eq!(send_whole().await?.id(), Some("ses-1"));

        let asked = &http.sent()[0];
        let signed = asked.header("Authorization").unwrap();
        assert!(
            signed.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
            "{signed}"
        );
        assert!(
            signed.contains("/eu-west-1/ses/aws4_request, SignedHeaders=content-type;host;"),
            "{signed}"
        );
        assert!(!signed.contains(KEY));
        assert_eq!(asked.header("Content-Type"), Some("application/json"));
        let body: Value = asked.json()?;
        // Amazon takes a name of other letters than ASCII's only in the mail itself.
        assert_eq!(body["FromEmailAddress"], "shop@example.test");
        assert_eq!(
            body["Destination"],
            json!({
                "ToAddresses": ["ada@example.test"],
                "CcAddresses": ["bo@example.test"],
                "BccAddresses": ["cy@example.test"],
            })
        );
        assert_eq!(body["ConfigurationSetName"], "news");
        assert_eq!(body["EmailTags"], json!([{ "Name": "kind", "Value": "order" }]));
        let mime = STANDARD
            .decode(body["Content"]["Raw"]["Data"].as_str().unwrap())
            .unwrap();
        let mime = String::from_utf8(mime).unwrap();
        assert!(
            mime.contains("shop@example.test") && mime.contains("X-Shop: yes"),
            "{mime}"
        );
        assert!(!mime.contains("cy@example.test"), "{mime}");

        // Too much at once is said with the same number as a bad mail.
        for (kind, is_final) in [("ThrottlingException", false), ("MessageRejected:http://x/", true)] {
            let _http = client::fake().with(
                "https://email.eu-west-1.amazonaws.com/*",
                response()
                    .status(400)
                    .header("x-amzn-ErrorType", kind)
                    .json(json!({ "message": "no" })),
            );
            let error = send("Hello").await.unwrap_err();
            assert_eq!(
                laravel_queue::queue::delivery::refused(&error),
                is_final,
                "{kind}: {error}"
            );
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_services_no_is_told_by_its_number_and_its_words_stay_out() -> laravel::Result<()> {
    let world = World::default();
    let app = with(&world).create();
    app.scope(async || {
        chosen("resend", json!({}), "key").await?;
        for (status, is_final) in [
            (401, false),
            (403, false),
            (422, true),
            (429, false),
            (500, false),
            (302, false),
        ] {
            let http = client::fake().with(
                "https://api.resend.com/emails",
                response()
                    .status(status)
                    .header("Location", "https://evil.example/")
                    .json(json!({ "message": format!("not with {KEY}, not The text of Hello") })),
            );
            let error = send("Hello").await.unwrap_err();
            let said = format!("{error:#} {error:?}");
            assert!(said.contains(&format!("HTTP {status}")), "{said}");
            assert!(!said.contains(KEY) && !said.contains("The text of"), "{said}");
            assert_eq!(laravel_queue::queue::delivery::refused(&error), is_final, "{status}");
            // It was asked too often at that moment, and may take it in the next.
            http.assert_sent_count(if status == 429 { 5 } else { 1 });
        }
        let _http = client::fake().with("*", client::failed_connection());
        let why = send("Hello").await.unwrap_err().to_string();
        assert!(why.contains("Resend"), "{why}");
        assert!(world.arrived().is_empty());

        Ok(())
    })
    .await
}

/// Postmark says every no with one status. Which it is says whether the queue's next try can help.
#[laravel::test]
async fn a_no_that_is_about_the_account_is_not_the_mails_end() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        for (service, secret, url, settings) in [
            (
                "postmark",
                "token",
                "https://api.postmarkapp.com/email",
                json!({ "stream": "" }),
            ),
            ("brevo", "key", "https://api.brevo.com/v3/smtp/email", json!({})),
        ] {
            chosen(service, settings, secret).await?;
            for (status, code, is_final) in [(422, 300, true), (422, 406, true), (422, 405, false), (402, 0, false)] {
                if service == "brevo" && status == 422 {
                    continue;
                }
                let _http = client::fake().with(
                    url,
                    response()
                        .status(status)
                        .json(json!({ "ErrorCode": code, "Message": "no credit", "message": "no credit" })),
                );
                let error = send("Hello").await.unwrap_err();
                assert_eq!(
                    laravel_queue::queue::delivery::refused(&error),
                    is_final,
                    "{service} {status} {code}: {error}"
                );
            }
        }

        Ok(())
    })
    .await
}

/// The number says whether it is about this mail. An address that isn't there, or a way of asking that a service
/// takes no more, is about the connection, and the mails that wait in the queue meanwhile aren't lost.
#[laravel::test]
async fn only_a_no_to_the_mail_itself_gives_the_mail_up() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        let services = [
            ("resend", json!({}), "https://api.resend.com/emails"),
            ("postmark", json!({ "stream": "" }), "https://api.postmarkapp.com/email"),
            (
                "sendgrid",
                json!({ "region": "" }),
                "https://api.sendgrid.com/v3/mail/send",
            ),
            ("brevo", json!({}), "https://api.brevo.com/v3/smtp/email"),
            (
                "mailgun",
                json!({ "domain": "mg.example.com", "region": "us" }),
                "https://api.mailgun.net/v3/mg.example.com/messages",
            ),
            (
                "ses",
                json!({ "key": "AK", "region": "eu-west-1", "set": "" }),
                "https://email.eu-west-1.amazonaws.com/v2/email/outbound-emails",
            ),
        ];
        for (service, settings, url) in services {
            chosen(service, settings, secret_of(service)).await?;
            for status in [
                400, 401, 402, 403, 404, 405, 406, 409, 410, 413, 415, 422, 429, 451, 500, 503,
            ] {
                let _http = client::fake().with(url, response().status(status).json(json!({})));
                let error = send("Hello").await.unwrap_err();
                assert!(
                    error.to_string().contains(&format!("HTTP {status}")),
                    "{service}: {error}"
                );
                assert_eq!(
                    laravel_queue::queue::delivery::refused(&error),
                    [400, 413, 422].contains(&status),
                    "{service} {status}: {error}"
                );
            }
        }
        for (status, kind, words, is_final) in [
            (400, "MailFromDomainNotVerifiedException", "", false),
            (404, "NotFoundException", "Configuration set <x> does not exist.", false),
            (
                400,
                "MessageRejected",
                "Email address is not verified. The following identities failed the check",
                false,
            ),
            (
                400,
                "MessageRejected:http://internal.amazon.com/",
                "The body holds what it must not.",
                true,
            ),
        ] {
            let _http = client::fake().with(
                "https://email.eu-west-1.amazonaws.com/v2/email/outbound-emails",
                response()
                    .status(status)
                    .header("x-amzn-ErrorType", kind)
                    .json(json!({ "message": words })),
            );
            let error = send("Hello").await.unwrap_err();
            assert_eq!(
                laravel_queue::queue::delivery::refused(&error),
                is_final,
                "{kind} {words}: {error}"
            );
        }

        Ok(())
    })
    .await
}

/// The key a service's connection has as its secret.
fn secret_of(service: &str) -> &'static str {
    match service {
        "postmark" => "token",
        "ses" => "secret",
        _ => "key",
    }
}

/// Resend is told the mail's id with each try, and brings a mail it knows no second time. So a mail that may have
/// gone is tried as often as any other.
#[laravel::test]
async fn resend_is_asked_again_when_nobody_knows_whether_it_took_a_mail() -> laravel::Result<()> {
    let app = with(&World::default())
        .with_env("QUEUE_CONNECTION", "database")
        .create();
    app.scope(async || {
        chosen("resend", json!({}), "key").await?;
        laravel::mail::to("ada@example.test").queue(note("Invoice")).await
    })
    .await?;
    let mut keys = Vec::new();
    for status in [502, 502, 200] {
        app.scope(async || {
            let http = client::fake().with("*", response().status(status).json(json!({ "id": "r-1" })));
            app.command("queue:work --stop-when-empty").await;
            let asked = http.sent();
            keys.extend(
                asked
                    .iter()
                    .map(|one| one.header("Idempotency-Key").unwrap_or_default().to_owned()),
            );
        })
        .await;
        app.travel(120.seconds());
    }
    assert_eq!(keys.len(), 3, "three tries");
    assert!(keys.iter().all(|key| *key == keys[0] && !key.is_empty()), "{keys:?}");
    let entry = app.scope(async || entries().await).await?.remove(0);
    assert_eq!((entry.status.as_str(), entry.tries), ("sent", 3));

    Ok(())
}

/// Postmark takes a mail for those it delivers to, and names the others beside its yes.
#[laravel::test]
async fn whom_postmark_leaves_out_is_in_the_log() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        chosen("postmark", json!({ "stream": "" }), "token").await?;
        let _http = client::fake().with(
            "https://api.postmarkapp.com/email",
            response().json(json!({
                "ErrorCode": 0,
                "Message": "Message OK, but will not deliver to these inactive addresses: Bo@example.test, x@y.test.",
                "MessageID": "p-1",
            })),
        );
        laravel::mail::to(["ada@example.test", "bo@example.test", "o@example.test"])
            .send(note("Hello"))
            .await?;
        let entry = entries().await?.remove(0);
        assert_eq!(entry.status, "partly");
        let problem = entry.problem.unwrap_or_default();
        assert!(problem.contains("Not to bo@example.test: Postmark"), "{problem}");
        assert!(!problem.contains("ada@") && !problem.contains(" o@"), "{problem}");

        Ok(())
    })
    .await
}

/// Resend fetches it by itself, as it does for the framework's own mailer. For the others it is
/// fetched here, where a stranger's address leads to nothing inside.
#[laravel::test]
async fn a_file_named_by_an_address_is_resends_to_fetch_and_not_this_servers() -> laravel::Result<()> {
    const FILE: &str = "https://files.example.com/file.txt";

    let app = with(&World::default()).create();
    app.scope(async || {
        let export = |url: &str| {
            mail::to("ada@example.test").send(
                Message::new()
                    .subject("Your export")
                    .text("x")
                    .attach(Attachment::from_url(url).content_type("text/plain")),
            )
        };
        chosen("resend", json!({}), "key").await?;
        let http = client::fake()
            .with(
                "https://api.resend.com/emails",
                response().json(json!({ "id": "re-1" })),
            )
            .with(
                "https://api.brevo.com/v3/smtp/email",
                response().json(json!({ "messageId": "b-1" })),
            )
            .with(FILE, response().body("what it holds"))
            .prevent_stray_requests();
        for url in [FILE, "https://localhost/file.txt"] {
            export(url).await?;
        }
        let asked: Vec<Value> = http.sent().iter().map(|one| one.json().unwrap()).collect();
        assert_eq!(asked.len(), 2, "this server fetched nothing");
        assert_eq!(
            asked[1]["attachments"],
            json!([{ "filename": "file.txt", "content_type": "text/plain", "path": "https://localhost/file.txt" }])
        );

        chosen("brevo", json!({}), "key").await?;
        assert!(export("https://localhost/file.txt").await.is_err());
        http.assert_sent_count(2);
        export(FILE).await?;
        let asked: Value = http.sent()[3].json()?;
        assert_eq!(asked["attachment"][0]["content"], STANDARD.encode("what it holds"));

        Ok(())
    })
    .await
}

/// For a package whose service asks an address that somebody typed.
#[laravel::test]
async fn an_address_that_somebody_named_leads_to_nothing_inside() -> laravel::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = with(&World::default()).create();
    app.scope(async || {
        for url in [
            format!("http://localhost:{port}/"),
            format!("http://127.0.0.1:{port}/"),
            format!("http://127.1:{port}/"),
            format!("http://[::ffff:127.0.0.1]:{port}/"),
            "http://169.254.169.254/latest/".to_owned(),
            "file:///etc/passwd".to_owned(),
            "ftp://files.example.com/".to_owned(),
            "not an address".to_owned(),
        ] {
            assert_eq!(http::client_to(&url).unwrap_err().end(), End::NotNow, "{url}");
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let app = with(&World::default())
        .with_env("MAILER_HOSTS_INSIDE", format!("localhost:{port}"))
        .create();
    app.scope(async || {
        let url = format!("http://localhost:{port}/");
        let client = http::client_to(&url)?;
        let asked = async { client.get(&url).stream().await.map(|_| ()) };
        tokio::select! {
            asked = asked => panic!("it ended: {:?}", asked.is_ok()),
            called = listener.accept() => assert!(called.is_ok(), "one's own is called"),
        }
        assert!(http::client_to(&format!("http://localhost:{}/", port ^ 1)).is_err());

        Ok(())
    })
    .await
}

/// The client for one address, given another.
#[laravel::test]
async fn a_client_asks_nothing_that_its_rule_would_not_take() -> laravel::Result<()> {
    let named = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = |listener: &TcpListener| listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{}/", port(&named));
    let app = with(&World::default())
        .with_env("MAILER_HOSTS_INSIDE", format!("127.0.0.1:{}", port(&named)))
        .create();
    app.scope(async || {
        let client = http::client_to(&url)?;
        tokio::select! {
            asked = async { client.get(&url).stream().await.is_ok() } => panic!("it ended: {asked}"),
            called = named.accept() => assert!(called.is_ok(), "the one it is for is called"),
        }
        let port = port(&other);
        for elsewhere in [
            format!("http://localhost:{port}/"),
            format!("http://127.0.0.1:{port}/"),
            format!("http://2130706433:{port}/"),
            format!("http://0x7f.1:{port}/"),
            format!("http://[::1]:{port}/"),
            format!("http://[::ffff:127.0.0.1]:{port}/"),
        ] {
            tokio::select! {
                asked = async { client.get(&elsewhere).stream().await.is_ok() } => assert!(!asked, "{elsewhere}"),
                _ = other.accept() => panic!("{elsewhere} was called"),
            }
        }

        Ok(())
    })
    .await
}

/// A name of the internet's own form may lead inside. Whoever runs the application names it with a port, and its
/// other ports stay out of reach.
#[laravel::test]
async fn a_server_of_ones_own_is_asked_at_the_port_that_was_named_and_at_no_other() -> laravel::Result<()> {
    let one = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = |listener: &TcpListener| listener.local_addr().unwrap().port();
    let (named, unnamed) = (port(&one), port(&other));
    let app = with(&World::default())
        .with_env("MAILER_HOSTS_INSIDE", format!("files.localhost:{named}"))
        .create();
    app.scope(async || {
        // A system may not know that every name under `localhost` is its own.
        if otwdesign_mailer::host::addresses("files.localhost", named)
            .await
            .is_none()
        {
            left_out("a server of one's own by the name `files.localhost`, which this system doesn't know.");
            return Ok(());
        }
        let ask = async |port: u16| {
            let url = format!("http://files.localhost:{port}/");
            let client = http::client_to(&url)?;
            let answer = client.get(&url).stream().await;

            Ok::<_, Failure>(answer.is_ok())
        };
        tokio::select! {
            asked = ask(named) => panic!("it ended: {asked:?}"),
            called = one.accept() => assert!(called.is_ok()),
        }
        tokio::select! {
            asked = ask(unnamed) => assert!(!asked.unwrap_or_default(), "it isn't asked"),
            _ = other.accept() => panic!("a port that nobody named was called"),
        }

        Ok(())
    })
    .await
}

/// A service on this machine that reads one request and then does what `answer` does.
async fn service<F: Future<Output = ()> + Send + 'static>(
    answer: impl FnOnce(TcpStream) -> F + Send + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !read.ends_with(b"{}") {
            assert!(stream.read_buf(&mut read).await.unwrap() > 0);
        }
        answer(stream).await;
    });

    format!("http://{address}/fly")
}

async fn asked(url: &str) -> Result<http::Answer, Failure> {
    let request = http::client().post(url).json(json!({}));

    tokio::time::timeout(std::time::Duration::from_secs(5), http::ask("Pigeon post", request))
        .await
        .expect("it ends")
}

#[laravel::test]
async fn an_answer_that_never_ends_is_read_up_to_a_limit() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        let url = service(async |mut stream| {
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n";
            stream.write_all(head).await.unwrap();
            while stream.write_all(&[b' '; 8192]).await.is_ok() {}
        })
        .await;
        assert_eq!(asked(&url).await?.status(), 200);

        Ok(())
    })
    .await
}

/// The status says whether the mail was taken. What comes after it, drop by drop, is only words.
#[laravel::test]
async fn an_answer_that_drips_is_not_waited_for() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        let url = service(async |mut stream| {
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n";
            stream.write_all(head).await.unwrap();
            while stream.write_all(b" ").await.is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await;
        let began = std::time::Instant::now();
        assert_eq!(asked(&url).await?.status(), 200);
        assert!(began.elapsed().as_secs() < 4);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_connection_that_breaks_before_the_answer_leaves_it_open() -> laravel::Result<()> {
    let app = with(&World::default()).create();
    app.scope(async || {
        let url = service(async |stream| drop(stream)).await;
        assert_eq!(asked(&url).await.unwrap_err().end(), End::NotKnown);

        // Nobody listens there any more, so nothing was handed over.
        assert_eq!(asked(&url).await.unwrap_err().end(), End::NotNow);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_application_that_sent_with_resend_goes_on_doing_so() -> laravel::Result<()> {
    let app = with(&World::default())
        .with_env("MAIL_MAILER", "failover")
        .with_env("RESEND_API_KEY", KEY)
        .create();
    app.scope(async || {
        let http = client::fake()
            .with(
                "https://api.resend.com/emails",
                response().json(json!({ "id": "re-1" })),
            )
            .prevent_stray_requests();
        assert_eq!(send("Hello").await?.id(), Some("re-1"));
        assert!(http.sent()[0].has_header("Authorization", &format!("Bearer {KEY}")));

        Ok(())
    })
    .await
}
