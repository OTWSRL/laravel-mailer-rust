use laravel::console::{Console, command};
use laravel::mail::Message;
use laravel::model::create;
use otwdesign_admin::capability::{ADMINISTRATOR, EDITOR};
use otwdesign_mailer::READ_MAIL_LOG;
use spatie_permission::{HasRoles, PermissionRegistrar};

use crate::models::Account;

/// Send a mail from a process beside the site, as a worker does.
#[command("e2e:send")]
async fn send(to: String, subject: String, html: String, console: &mut Console) -> laravel::Result<()> {
    let letter = Message::new().subject(subject).html(html).text("In plain text.");
    laravel::mail::to(to).cc("copy@example.test").send(letter).await?;
    console.line("Sent");

    Ok(())
}

/// Create the test accounts, with the password in E2E_PASSWORD: for each browser the tests run in
/// an administrator, somebody who reads the email log, and an editor.
#[command("e2e:seed")]
async fn seed(console: &mut Console) -> laravel::Result<()> {
    let password = std::env::var("E2E_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty())
        .ok_or_else(|| laravel::Error::msg("Set E2E_PASSWORD to the password the test accounts should have"))?;

    otwdesign_admin::install().await?;
    let registrar = laravel::resolve::<PermissionRegistrar>().await?;
    let clerk = registrar.find_or_create_role("clerk", "web", None).await?;
    registrar
        .role(&clerk)
        .await?
        .give_permissions_to(["access_admin", READ_MAIL_LOG])
        .await?;

    for browser in ["chromium", "firefox", "webkit"] {
        for (name, role) in [
            ("Ada Admin", ADMINISTRATOR),
            ("Bo Admin", ADMINISTRATOR),
            ("Cleo Clerk", "clerk"),
            ("Eve Editor", EDITOR),
        ] {
            let first = name.split(' ').next().unwrap_or(name).to_lowercase();
            let account = create!(Account {
                name: name,
                email: format!("{first}-{browser}@example.test"),
                password: password.as_str(),
                staff: role == ADMINISTRATOR
            })
            .await?;
            account.assign_role(role).await?;
        }
    }
    console.line("Created the test accounts");

    Ok(())
}
