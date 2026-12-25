//! An email service of the application's own: mail into one of the postboxes on the wall. It stands
//! in for whatever a site has that the package doesn't bring, and shows all there is to adding one.

use std::time::Duration;

use laravel::mail::SentMessage;
use otwdesign_admin::Field;
use otwdesign_mailer::{Failure, Letter, Problem, Service, Settings};
use serde_json::json;

use crate::outbox;

pub struct Postbox;

impl Service for Postbox {
    fn id(&self) -> &str {
        "postbox"
    }

    fn label(&self) -> &str {
        "Postbox on the wall"
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            Field::text("number", "Its number")
                .required()
                .max(4)
                .help("As it is painted on the box."),
            Field::password("key", "Its key").required().max(40),
            Field::text("note", "Note").max(100),
        ]
    }

    /// The note says nothing of where the key goes.
    fn free(&self) -> &[&str] {
        &["note"]
    }

    async fn check(&self, settings: &Settings) -> laravel::Result<Result<(), Problem>> {
        let is_number = settings.get("number").bytes().all(|byte| byte.is_ascii_digit());

        Ok(if is_number {
            Ok(())
        } else {
            Err(Problem::field("number", "A postbox has a number of up to four digits."))
        })
    }

    /// The box 404 isn't there, the box 13 is always full, and at the box 77 the lid falls shut slowly.
    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        match settings.get("number") {
            "404" => return Err(Failure::refused("There is no such box on the wall.").said("404 of 12 boxes")),
            "13" => return Err(Failure::not_now("The box is full.")),
            _ => {}
        }
        for to in letter.recipients() {
            let line = json!({
                "by": format!("postbox {}", settings.get("number")),
                "to": to.email(),
                "from": letter.from().to_string(),
                "subject": letter.subject(),
                "text": letter.text(),
            });
            outbox::write(&line).map_err(|_| Failure::not_known("The box fell off the wall."))?;
        }

        if settings.get("number") == "77" {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }

        Ok(SentMessage::new(format!("postbox-{}", letter.id())))
    }
}
