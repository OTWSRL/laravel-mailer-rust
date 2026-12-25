//! What the email package keeps. A person is named by their key in the users table, without a
//! foreign key: that table is the application's, and its name isn't known when these are made.

use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // The ways out for mail that were set up.
    tx.schema()
        .create("mailer_connections", |table| {
            // A name may hold any letter, whatever the database's own character set.
            table.charset("utf8mb4");
            table.id();
            table.string("name").length(100);
            // The service's id. It stays as it is for as long as the connection is there.
            table.string("service").length(32);
            // What was typed that is no secret, as JSON.
            table.text("settings");
            // The passwords and keys, encrypted with the application's key, and with them what they
            // were typed for.
            table.text("secrets").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.unique(["name"]);
        })
        .await?;

    // One row, which is there from the start: it is read with every mail, in the same statement as
    // the two connections it names.
    tx.schema()
        .create("mailer_settings", |table| {
            table.charset("utf8mb4");
            table.id();
            table.big_integer("main_id").nullable();
            table.big_integer("backup_id").nullable();
            table.string("from_address").length(254).nullable();
            table.string("from_name").length(200).nullable();
            // Whether every mail gets that sender, or only one with the application's own.
            table.boolean("from_always").default(false);
            // Nothing is sent, whatever is set up.
            table.boolean("stopped").default(false);
            table.boolean("keeps_log").default(true);
            table.boolean("keeps_content").default(false);
            table.integer("days").default(30);
            // The newest entry of the log that somebody deleted with all the others. Nobody is
            // shown one up to it, also while they are still being deleted.
            table.big_integer("cleared_to").default(0);
            // Moves on with each change, so that a form that was opened before it is told.
            table.timestamp("changed_at").nullable();
        })
        .await?;
    tx.query("INSERT INTO mailer_settings (id) VALUES (1)").insert().await?;

    // Who was sent what, and whether it went: one row for each mail, however often it was tried.
    tx.schema()
        .create("mailer_log", |table| {
            table.charset("utf8mb4");
            table.id();
            // The mail's own id, the same for each time the queue tries it.
            table.string("mail").length(64);
            // `sent`, `failed`, `unsure` or `stopped`.
            table.string("status").length(10);
            table.integer("tries").default(1);
            table.big_integer("connection_id").nullable();
            // The first one it is to, in small letters.
            table.string("to_address").length(254);
            // Everybody else, a line for each: `cc ada@example.com`, in small letters.
            table.text("others").nullable();
            table.integer("more").default(0);
            table.string("subject").length(250).nullable();
            // `kept`, or why the content isn't: `off`, `private`, `link`, `large`, `many`.
            table.string("content").length(10);
            // The id the service gave the mail.
            table.string("service_id").length(250).nullable();
            table.string("problem").length(600).nullable();
            // The entry of the mail this one repeats.
            table.big_integer("repeats").nullable();
            // When somebody last sent it again, so that two presses at once send it once.
            table.timestamp("repeated_at").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.unique(["mail"]);
            table.index(["to_address", "id"]);
            table.index(["created_at"]);
            // The lists by status, the newest first.
            table.index(["status", "id"]);
        })
        .await?;

    // What a mail said, for those whose content is kept. In a table of its own, so that the log's
    // rows stay narrow and a list never reads it.
    tx.schema()
        .create("mailer_contents", |table| {
            table.charset("utf8mb4");
            table.big_integer("log_id").primary();
            // Who it is from and to, its headers, as JSON.
            table.long_text("envelope");
            table.long_text("html").nullable();
            table.long_text("text").nullable();
            // Its size in bytes. All of them together have a bound, and an index of these alone is
            // read to know the sum.
            table.big_integer("weight").default(0);
            table.index(["weight"]);
        })
        .await?;

    // Who sent a test email, sent a mail again or deleted from the log, and when: the limits per
    // person, which hold for every copy of the application.
    tx.schema()
        .create("mailer_presses", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("what").length(16);
            table.timestamp("created_at");
            table.index(["user_id", "what", "created_at"]);
            table.index(["created_at"]);
        })
        .await?;

    // Addresses whose entries have to go, written down with the deletion of the person they
    // belonged to and worked off after it.
    tx.schema()
        .create("mailer_forget", |table| {
            table.charset("utf8mb4");
            table.id();
            table.string("address").length(254);
            table.timestamp("created_at");
        })
        .await
}
