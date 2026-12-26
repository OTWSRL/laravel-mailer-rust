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
            // The newest entry when keeping what mails say was switched on: whatever was kept before belongs to nobody
            // any more, also when a clean-up was stopped before it came to it.
            table.big_integer("kept_after").default(0);
            // Whether a connection was ever chosen. A site that never had one sends no mail, and some doors
            // open for that; one that had one and has none now is no new site.
            table.boolean("set_up").default(false);
            // The newest change that somebody hasn't heard of yet: see `mailer_changes`. It stands here
            // because this row is read with every mail, so each of them can see that a word is owed.
            table.big_integer("owed").nullable();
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
            // Why it didn't go, or whom it didn't go to: a mail has many recipients.
            table.text("problem").nullable();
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
            // What the log shows of it, as JSON.
            table.long_text("shown");
            // The mail itself, encrypted with the application's key, to be sent again.
            table.long_text("letter").nullable();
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
            // The address it went to, hashed: whoever can make accounts writes to one all the same.
            table.string("about").length(64).nullable();
            table.timestamp("created_at");
            table.index(["user_id", "what", "created_at"]);
            table.index(["created_at"]);
        })
        .await?;

    // The addresses of those who manage users, for a while also of those who did until lately: whoever
    // changes where mail goes could take the others' rights away first.
    tx.schema()
        .create("mailer_managers", |table| {
            table.charset("utf8mb4");
            table.id();
            // The address in small letters, hashed: databases don't agree on which letters are the same.
            table.string("mark").length(64);
            table.string("address").length(254);
            // When it was last the address of somebody who manages users.
            table.timestamp("seen_at");
            // The last change they were told of by the way mail went before it, and by today's way.
            table.big_integer("told").default(0);
            table.big_integer("told_besides").default(0);
            // How often the word they are owed was tried, and when it is their turn again.
            table.integer("tries").default(0);
            table.timestamp("next_at");
            // The sender's address the last word to them went with, empty for the application's own.
            table.string("sender").length(254).nullable();
            table.unique(["mark"]);
        })
        .await?;

    // Each change to where mail goes that somebody hasn't heard of yet, with the way it went before.
    tx.schema()
        .create("mailer_changes", |table| {
            table.charset("utf8mb4");
            table.id();
            // Whoever made it, by their address, and what it was about.
            table.string("by_address").length(254);
            table.string("about").length(500);
            // The settings and the connections they named, as JSON. The secrets are encrypted in it as they
            // are in `mailer_connections`. Null where there were many already: then the last one counts.
            table.medium_text("before").nullable();
            table.timestamp("created_at");
        })
        .await?;

    // Addresses whose entries have to go, written down with the deletion of the person they
    // belonged to and worked off after it.
    tx.schema()
        .create("mailer_forget", |table| {
            table.charset("utf8mb4");
            table.id();
            // Null once the log was looked through twice.
            table.string("address").length(254).nullable();
            // The address as a hash. A mail that waited in the queue since before the deletion is known by it.
            table.string("mark").length(64);
            // The whole log was looked through once. Only a mail that was on its way then can still
            // write an entry.
            table.boolean("is_through").default(false);
            table.timestamp("created_at");
            table.index(["mark"]);
        })
        .await
}
