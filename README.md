# Email for the Laravel Rust admin

The mail of a [Laravel Rust](https://laravel.com/rust) application, set up in
[the WordPress-style admin panel](https://crates.io/crates/otwdesign-laravel-admin): an SMTP server or an email service, a
backup for when it fails, a test email, and a log of who was sent what and whether it went.

The application goes on sending with `laravel::mail`, as it does now. No code of its own names this package, and nothing
changes until somebody chooses a connection.

It is early, and so is everything under it: Laravel Rust is in beta (0.7).

- [Installing](#installing) and [the first connection](#the-first-connection)
- [What goes through a connection](#what-goes-through-a-connection), [when a connection fails](#when-a-connection-fails)
  and [when a mail can come twice](#when-a-mail-can-come-twice)
- [Services](#services), and [one of your own](#a-service-of-your-own)
- [The settings](#the-settings), [the log](#the-log) and [who may do what](#who-may-do-what)
- [When mail doesn't go out](#when-mail-doesnt-go-out)
- [The environment](#the-environment), [what is stored](#what-is-stored) and [what it costs](#what-it-costs)

## Installing

Add the crate beside the admin:

```toml
[dependencies]
otwdesign-laravel-admin = "0.4"
otwdesign-laravel-mailer = "0.3"
```

Register the provider after the admin's own, naming the same user type:

```rust
.with_providers(|providers| {
    providers.add(otwdesign_admin::service_provider::<User>());
    providers.add(otwdesign_mailer::service_provider::<User>());
})
```

```sh
cargo run -- migrate          # the eight mailer_ tables
cargo run -- admin:install    # the capabilities manage_mail and read_mail_log, for administrators
```

- **`APP_KEY` has to be set.** The passwords and keys of connections are encrypted with it. When it changes, put the old one
  into `APP_PREVIOUS_KEYS`. Without that they have to be typed again, and until then those connections send nothing. An
  email that is kept in the log can't be sent again then.
- **An application that writes its whole mail section itself** (a function marked `#[config::section]` that returns a
  `Mail`) puts it in the place of what this package did, and one that sets the mail up in `with_config` may do it after this
  package. The log says so at each start. Add one line, as the last that touches the mail:

  ```rust
  .with_config(|config, _env| otwdesign_mailer::take_over(config))
  ```

- **Until the migrations have run** the application's mail goes as it went before, and the log says so with each one.
- **Every database the framework runs on is supported:** PostgreSQL, MySQL (the framework asks for 8.0.19), MariaDB (for 10.6:
  its `upsert` fails on an earlier one) and SQLite.

## Upgrading from 0.2

- **It needs the admin's 0.4.** Change the lines of all the admin's packages in your `Cargo.toml` at once: each is made for one
  version of the admin.
- Nothing else changes: no table, no setting and no screen.

## Upgrading from 0.1

- **`MAILER_TIMEZONE` is empty unless it is set, and then the site's zone counts,** the admin's `ADMIN_TIMEZONE`, which is UTC
  unless it is set. A site that sets `MAILER_TIMEZONE` goes on by it.
- **For whoever wrote a service of their own: a client from `http::client_to(url)` asks nothing but what its rule allows.** Until now it
  judged `url` alone, and asked any other address too. Get a client for each address.
- **`MAILER_HOSTS_INSIDE` counts as it did,** and so do the networks that the site names in the admin's `ADMIN_NETWORKS_INSIDE`
  now.
- No table changes.

## The first connection

In the admin, somebody who manages users:

1. types the **From address** and **From name** under **Email → Settings**, with an address the service lets this site send
   from. Left empty, they are the application's own (`MAIL_FROM_ADDRESS` and `MAIL_FROM_NAME`): `hello@example.com` on a
   fresh site, named after `APP_NAME`, which a mail service refuses, and so the test email would fail;
2. opens **Email → Connections**, adds a connection, chooses its service and types what the form asks for;
3. opens that connection again and presses **Send test email**. It goes through this connection, whatever is chosen;
4. looks whether it arrived, among the junk email too;
5. chooses it as **Main connection** under **Email → Settings**.

From then on every mail goes through it: at once, in every copy of the application and in every queue worker, without a
restart. Take the choice back, and mail goes through the application's own mailer again.

**Sign-in codes and links to a new password go the same way.** While email doesn't go out, somebody who gets their sign-in
code by email needs another way or a backup code, and one whose role must use a code and who set nothing up can't get in at
all. "Do not send any email", a connection whose password can't be read and one that was deleted all keep them out: nobody is
let in on their password for it. So send the test email before you choose, and see
[the way back](#when-mail-doesnt-go-out). Only where no connection is chosen and the application's own mailer reaches nobody,
as on a fresh site, may the package that asks for codes let people in without one, or nobody could begin.

## What goes through a connection

| A mail that is sent | The connection and its backup | The sender of the settings | "Do not send" | The log |
| --- | --- | --- | --- | --- |
| with `mail::to(..).send(..)`, at once or by the queue, and by a notification | yes | yes | holds | yes |
| the same, while no connection is chosen | no: the application's own mailer | no | holds | only what "Do not send" held back |
| again, from the log | yes | yes | is refused | yes, as an entry of its own |
| as a test email | the one it was sent from, without a backup | yes | goes all the same | yes |
| with `mail::mailer("connections")` | yes | yes | holds | yes |
| with the mailer that `MAIL_MAILER` names, by its name | yes, unless [it keeps its name](#the-environment) | yes | holds | yes |
| with another mailer by its name, `mail::mailer("ses")` | **no** | **no** | **goes all the same** | **no** |

**The last line is the application's own choice, and this package doesn't see those mails.** Look for `mail::mailer(` in
the application before you rely on "Do not send any email" or on the log. A mail in the queue names the mailer that was the
default when it was queued. When `MAIL_MAILER` had another value until lately, name that one in `MAILER_INSTEAD_OF`: its
mails then go through the connections, and are held, like all others. A `failover` that is the application's mailer today
still reaches it as a member.

**Picking by hand.** With `MAILER_TAKE_OVER=false` the application sends as `MAIL_MAILER` says, and the mailer
`connections` is there beside the others: for one mail, `mail::mailer("connections")`, or for all, `MAIL_MAILER=connections`.
Then nothing stands behind the connections, and while none is chosen a mail fails and says so. `connections` may be a member
of a `failover`: the next member has its turn when the connection and its backup both fail.

**A driver of your own that goes by its mailer's name.** The connections stand under the name that `MAIL_MAILER` has, so
your mailer is made under another one, `connections.behind.` and its name. A driver that asks for the name, to look up a key
say, doesn't know that one: each mail fails and says so, or goes where the driver sends what it doesn't know. With
`MAILER_KEEPS_NAME=true` your mailer keeps its name. Then a mail that names it, `mail::mailer("shop")` or one that was
queued before this package was there, goes past the connections and past "Do not send any email".

**While no connection is chosen** a mail goes through the mailer that `MAIL_MAILER` names, whatever it is, also one of
the application's own in the place of the framework's `log` or `resend`. The framework doesn't let one mailer hand a
mail to another, so it gets a copy, which has another id. What a package told the mailer about the mail (a transport
option) is carried over when its type is known: the private mark, `Template` and `Topic` are, and yours is once the
application names it, `app.mailer().carries::<Sandbox>()`. A mail with one that isn't known fails and says so: it may be
what keeps the mail from the person it is addressed to. **With the application's own `resend` mailer a queued mail can come
twice:** Resend knows by its id a mail that it had before, and the copy has another id at each try. So one that Resend took
without an answer goes once more. A Resend connection has no such gap.

## When a connection fails

- **The backup connection has its turn,** whatever the reason was. The log's entry says why the first one didn't take it.
- **When the backup fails too, the mail fails,** and whoever sent it gets the error. It never goes to the application's own
  mailer instead: with `log` that would write a sign-in code into the application's log.
- **It takes twelve seconds at most:** six for each, or twelve for a connection without a backup, and one more for each
  1.5 megabytes of files, up to 25, and [its place in the line](#many-at-once) where many are sent at once. After fifty
  seconds it has failed in any case. The log's entry has two seconds of its own. So somebody who waits for a code waits for
  less than the fifteen seconds they are given. An ordinary mail that was handed over and has no answer yet is waited for
  longer, 25 seconds at most: a slow answer is no reason to send it a second time.
- **A mail goes its way to the end,** and so does its entry in the log, when whoever sent it leaves, and past a transaction
  of the caller's that is undone. An orderly stop of the application waits for it. What stops takes no new work on, though:
  a mail that is sent while it stops ends when its sender leaves, and its entry says "Not known".
- **A queued mail is tried again** by the queue, as often as `MAIL_TRIES` says and after the seconds in `MAIL_BACKOFF`, or
  as the email says itself: three times unless they are set, ten seconds and a minute apart. It is given up at once only
  when every connection refused this very mail, because an address doesn't exist, say. A wrong key, a quota that is used
  up, a sender's address that the service doesn't know yet or a server that can't be reached is no such reason: somebody
  may mend it meanwhile.
- **An address that a mail server doesn't take is left out,** and the others get the mail. When none of them is taken, the
  mail is refused.
- **When some have the mail and a connection fails for the others,** it goes on for the others alone: the same service is
  asked again when it only had too much to do, and then the backup is. Nobody who is known to have it gets it a second
  time, and hidden recipients don't see one another. Each address gets a mail once, however often it stands on it. An
  address at which a mail server ends the call is asked about after all the others, and when the mail is for that one
  alone, once more.
- **Whoever is still without it then gets it later, as an email of their own:** through the queue, with an entry of its own,
  and to nobody else. That needs a queue that a worker works through: the one that `MAIL_QUEUE_CONNECTION` and `MAIL_QUEUE`
  name, or the application's default. A mail doesn't say how it was queued itself, so one that went with `on_queue("..")` or
  `on_connection("..")` changes nothing about that: when only these are worked through, name them in the two settings. With
  `QUEUE_CONNECTION=sync`, and for an email that is sent inside a transaction on SQLite, they stay without it. Those whom
  each service refuses for good do so as well, and those who may have it already. The log's entry says "Not to everybody" and
  in which queue the email waits, names those of them with the reason whom it names among the first hundred (fewer when the
  addresses are long), and counts the rest. The queue doesn't try the first email again: it would go to all of them once more.
- **An email of their own that nobody takes is over with its entry,** "Failed", when it is their address that every
  connection says no to: a stranger may have typed that into a form, and the queue would keep the email and its files
  among the failed jobs for good. It has all of the queue's tries before (`MAIL_TRIES`), or one where the no is for good.
  In every other case it is a failed job like any other: when a connection can't be reached or a server says no for a
  reason of its own, when somebody had it tried again by hand, and where no log is kept, since nobody would hear of it.
- **A mail with an option that the connection's service doesn't read isn't sent through it.** A package tells its own mailer
  about a mail with a transport option, and it may be what keeps the mail from the person it is addressed to. Resend reads
  `Template` and `Topic`. Of one that is a mere note the application says so, with `app.mailer().ignores::<Campaign>()`.
- **When the settings themselves can't be read,** the mail fails. It doesn't go the old way.

### Many at once

A mail server takes a few calls at a time from one sender and turns the others away. So each connection has its places, in
each copy of the application: three for SMTP unless its form says another number under "Emails at once", and ten for a
service that is asked over HTTP. Who can cause a mail says how it gets one:

- **A sign-in code goes first**, and one place is kept for these alone. Only somebody who gave the right password has one
  sent, so within one copy of the application no flood takes its place. The mark `otwdesign_admin::mail::Awaited` says so on a
  mail, and a test email counts as one. Never put it on a mail that a page sends for a stranger.
- **A private mail**, such as a link to a new password, goes before the ordinary ones. When some of these wait too, they
  take turns. So neither a contact form nor a page that sends a link to whoever types an address stops the other's mails.
- **All others** go in the order they came.

**The pages of your application take turns as well.** However many mails somebody has one page send, the next page's mail
waits for one or two of them and no longer. Nobody but you knows which page a mail is from, so **give its line a name.** Say
the name when the application starts, `app.admin().mail_line("shop.orders")` in a provider's `register`, and with each mail:
`.with(otwdesign_admin::mail::Line::of("shop.orders"))`. Only a name that was said at the start counts, so nobody makes one up.

**All mails without a name are one page together.** A flooded page among them leaves nothing for the others in it: a contact
form without a name can keep an order without one from going. So name the lines of the pages that matter: a password, an order,
a booking. A page that is flooded still holds up its own mails, named or not. So a public form that sends mail needs a limit of
its own on how often one visitor may ask, as the framework's `throttle` does.

**The number is each copy's own, so divide it by the copies.** With three copies of the application a server that takes six
calls at once needs a "2" under "Emails at once". With more the server turns some away, and a flood in one copy takes the
others' calls. A queue worker counts as a copy when it sends several at once (`--concurrency`). Only SMTP has this field: a
service that is asked over HTTP gets up to ten at once from every copy.

Of several codes or private mails that wait the newest goes first, and one address never has all places. When more than 200
wait, the page that has the most loses one.

When a service says that it was asked too often, all but the codes rest for a second and are then tried again, an ordinary
mail for up to five seconds. One other mail asks meanwhile, since a service may say so of a single address, and one more
for each second that it hears nothing. When it goes, the rest is over. Two things are left that a name doesn't help against:

- **A service that takes fewer mails a second than all copies together send at once** has too few beside a flood. With one
  copy some mails of the other pages are lost then, too. With several copies many of them are, and some sign-in codes come
  late or not at all. Choose a service that takes five a second or more, since one or two are too few in any case, and limit
  the page that can be flooded, as a whole, to half of what the service takes in a second. Whoever floods it then closes
  that page for everybody else for as long, and keeps nobody from signing in.
- **Whoever signs in again and again with a password that is right,** five times a second or more, when the codes go to an
  address that the service says "too often" of: each code asks anew, and the others' mails wait meanwhile. Two-step sign-in
  sends an address one code a minute, so there it takes many accounts. Put a rate limit on the sign-in page at the proxy, as
  the admin's README says. The application's log names the accounts.

A mail waits for a place for half of its time at most. Then it is the backup's turn, or the queue's. An ordinary one waits
for up to fifteen seconds at its last connection. **What comes in bursts belongs into the queue:** `mail::to(..).queue(..)`.
When hundreds of mails are sent at once with `send(..)`, those for whom there is no room in time fail, and whoever waits for
the page gets the error. Queued, they are tried again.

### When a mail can come twice

When a connection breaks, or takes too long, after it was handed the mail, nobody knows whether the mail went. The log then
says "Not known". The backup sends it all the same, and so does the queue's next try, since a mail that comes twice is
better than a sign-in code that never comes. The queue gives such a mail one more try at most, so with a backup it comes
four times at the very most. It knows from the log that there was a try: without one, or when its entry couldn't be
written, the queue doesn't try such a mail again. A queued mail may also come twice when its worker is stopped right after
the mail went and before the queue was told, as with everything a queue does.

Resend is told a key with each mail, its own id, and sends it once, however often it is asked within a day, so the queue
tries such a mail as often as any other. With a `MAIL_BACKOFF` that goes on for more than a day, one that may have gone
could come once more. The other services take no such id. A newsletter that must not come twice needs a service that keeps
count itself.

A mail server that takes the call and then says nothing at all was never handed the mail. That counts as one that can't be
reached, and nobody gets a mail twice by it.

## Services

| Service | What it asks for |
| --- | --- |
| Other SMTP | The server's name, the encryption, and a user name with a password where it asks for them |
| Amazon SES | An access key that may do `ses:SendRawEmail`, its secret, the region |
| Resend | An API key |
| SendGrid | An API key with Mail Send, the region |
| Mailgun | A sending key of the domain, the domain, the region |
| Postmark | The token of a server, the message stream |
| Brevo | An API key, not the SMTP key |

**None of the six services was tried against the real service.** Each is tested against a stand-in that is asked what its
published documentation says. SMTP is tested against a mail server of the tests' own, over a real connection with real
certificates. So send a test email before you choose one, and look whether it arrives.

- **A password or key is never shown again,** not in a page, a log or an error. Leave its field empty to keep it.
- **It goes only where it was typed for.** Change the server, the port, the encryption or the user name, and the password
  has to be typed again. Otherwise whoever may change the server's name could send the password to a server of theirs.
- **A mail server is one of the public internet.** A name that leads to the application's own machine or network is
  refused, so nobody can use the form to look around there. Whoever runs the application names servers of their own in the
  environment: `MAILER_HOSTS_INSIDE=mail.corp:587,127.0.0.1:1025`. A public address that this machine has itself counts as
  its own. One that only the network round it knows as this machine's, as in most clouds, can't be told from here.
  Networks that are your own though their addresses are in public space are named for every package at once, in the admin's
  `ADMIN_NETWORKS_INSIDE`.
- **A file that a mail names by its address** (`Attachment::from_url`) is fetched from the public internet alone, not even
  from a server in `MAILER_HOSTS_INSIDE`, and through no proxy. Resend is given the address and fetches it itself. Files
  from the web stay in memory until their mail has gone. Those of all mails take 100 MB together in each copy of the
  application, not counting the first 256 KB of each mail. The mails of one [line](#many-at-once) take no more than what they
  leave to the others: 50 MB, and those without a name are one line here, too. Within a line a mail takes no more than it leaves
  to the next, unless it is the only one: so one with 25 MB goes at a time, and smaller ones beside it. A mail that finds no room is let
  down at once, and the backup or the queue has its turn.
- **Encryption that was asked for isn't done without.** With STARTTLS a server that doesn't offer it gets no mail, and a
  certificate that isn't valid for the server's name is refused. There is no box to switch that off: for a certificate of
  your own, name its file in `MAILER_CA_FILE`. "None" with a password is refused, unless the server is one of
  `MAILER_HOSTS_INSIDE`.
- **An address in other letters** (`jörg@…`) goes by SMTP only to a server that says it takes them.

Without the crate's feature `smtp` (`default-features = false`) the six services stay, and the program is smaller.

## The settings

**Email → Settings**, with the password each time:

| Setting | |
| --- | --- |
| Main connection, Backup connection | None at first |
| Do not send any email | For a copy of a site that must not write to anybody. The application is told each mail was sent, and the log holds it as "Not sent on purpose". Codes by email are not offered meanwhile, and nobody's second step falls away: whoever has no other way and no backup code can't get in. "Lost your password?" says that no email can be sent, and so does a manager's "Send password reset". Test emails still go, and so does the word to the managers that these settings were changed |
| From address, From name | In the place of the application's own sender (`MAIL_FROM_ADDRESS`). A mail that names another sender keeps it |
| For every email | Also for a mail that names a sender of its own |
| Keep a log of emails | On at first |
| Keep what emails say too | Off at first |
| Days an entry is kept | 30 at first, 365 at most |

Each change is a line in the application's log that names who changed what, from what and to what, and of a password or a
key only that it was typed.

**When a change sends mail another way, everybody who manages users is told,** by a mail of their own that goes the way mail
went before the change, also while "Do not send any email" is on. Whoever has one manager's session can turn the site's mail
to themselves, but not without the others hearing of it:

- **It is written down with the change** and brought by whichever copy of the application comes to it. When it doesn't go, it
  goes the new way as well, and is tried again by the old one for three days. The application's log says when it is given up.
- **The way "before" is the one of a day ago,** so nobody hides a change behind an earlier one of the same day. When the way
  was changed more than once since then, the mail also goes the way it went before the latest news, and may come twice.
- **Whoever managed users until lately is told too,** for a month, by the address they had then: somebody could change the
  others' addresses or roles first, or delete them. They read that something was changed, and not by whom or what.
  `mailer:forget` lets such an address go, also where it stands at a change. The managers are written down every night and
  with each change, and every ten minutes while mail goes: one who was made after that and is gone before the change isn't
  known.
- **It holds no name that somebody chose.** A connection stands there by its number and its service, and whoever changed it
  by their email address.
- **The changes of five minutes come in one mail,** so nobody's mailbox is filled with them.

On a site with one manager nobody else hears of anything.

## The log

**Email → Email Log** says who was sent an email, when, through which connection, and whether it went. "Sent" means that
the service or the server took the email. Whether it reached the inbox isn't known here.

- **An email's subject and text are shown only to people who manage users,** whatever other rights somebody has: in the
  list, on an entry's page, in a search. Either may hold a code or a link that lets its reader in, and nobody can tell
  which by looking. Everybody else who may read the log sees "Email 123" in the subject's place, and a search of theirs
  looks in the addresses alone.
- **What emails say isn't kept** until somebody switches it on. Then the log has two things of an email:
  - **Its words, to be read.** Of an email in HTML they are what stands there as text, line by line, with the descriptions of
    its pictures. How it looked, its addresses and where its links lead aren't shown, and neither is its HTML. So these need
    not be the words that somebody saw who got it: a style can hide some, turn them round and add others. The plain text that
    such an email has for programs that don't draw it stands beside them where it says something else.
  - **The email itself, to be sent again,** encrypted with `APP_KEY`. It is shown to nobody, and "Send again" alone opens it,
    for the people it went to. When it can't be opened, that says so and sends nothing.
- **Files are never kept.** An email that had files can't be sent again, nor one that another package gave its mailer
  instructions with (a transport option), and only the words of these are kept. An email that takes more than 200 kB in the
  log, or that went to more than a hundred people, is logged without its words. It is kept twice there, encrypted and as its
  words, so that is one of about 70 kB, HTML and text together, or of 100 kB where most of the HTML is no words. Quotes and
  line ends count double.
- **Switching it off** takes what was kept from everybody's sight at once and deletes it in the background. All of it together
  takes 500 MB at most as it is stored (`MAILER_CONTENTS_MB`): past that the clean-up deletes what the oldest emails said,
  and their entries stay.
- **A private mail keeps neither its subject nor its text,** only who, when and whether it went. Whoever sends a code or
  a link that opens an account marks the mail, in an application as in a package:

  ```rust
  use otwdesign_admin::mail::Private;

  mail::to(address).send(Message::new().subject("Your code").text(code).with(Private)).await?;
  ```

- **A mail that nobody marked** is read before it is kept, as a second wall behind the first. It isn't kept when it holds a
  link or a long run of letters that looks like it lets its reader in, and a subject that holds one isn't. The
  framework's own mails to choose a new password and to confirm an address are such mails. In a subject a number of six
  digits or more stands as `…`, however it is spaced, and so does a word like `A1B2C3`. Nobody can list what a secret looks
  like, so the rule is the other way round: a link may hold words, numbers of up to five digits and dates, and with anything
  else in it, or with anything behind a step like `/login/` or `/invite/` but a page everybody has, `/login/help` say, it
  counts as one that lets its reader in. So harmless mails aren't kept either: one with a parcel's or an order's number of
  six digits or more in a link, a video's link, a link with `utm_content=button-1a`, or one to
  `/activate-your-offer/winter`. What a button of a form in a mail sends along counts as a link.
- **A picture that an email holds itself** (`data:image/…`) is such a long run of letters, so that email isn't kept either.
  Nor is a text with more than a hundred letters that are blocks or dots, or with fewer that have more than four hundred dots
  together, as in braille: they may be the square of dots that signs its reader in.
- **That wall has holes.** In a mail that nobody marked these are kept where keeping is switched on, and people who manage
  users can read them: "Your code is 123456"; a link whose secret looks like a word or a short number, `/go/kqzvxjwbplmr`,
  `myapp:kqzvxjwbpl` or `?k=48213`; an address of which one half stands in the next line or the next cell; and a square of dots
  that is written with other letters, `##` say. One that is drawn with coloured cells or as a drawing is in the
  encrypted email and not among the words. Look at what your packages send, and ask their authors for the mark.
- **At a browser that was left open nobody reads a subject or a text.** Whoever manages users is shown them for fifteen
  minutes after they typed their password, as with the admin's own form of a user, and presses "Show" and types it again
  after that. `ADMIN_CONFIRM_PASSWORD=false` switches off both questions.
- **Entries end** after the days in the settings, once a night by the application's scheduler
  (`cargo run -- schedule:work`) and with about one mail in a hundred. "Delete all" takes them from everybody's sight at
  once, and the rows go in the background.
- **When a user is deleted,** every entry of an email to their address goes with them, also one that went to others as well,
  with what it said. That holds when the application deletes them as a model, as the Users screen does; a mass deletion by
  a query tells nobody. For those, and for anybody else who asks: `cargo run -- mailer:forget ada@example.com`. An email
  that is on its way at that moment still gets its entry, and the first clean-up after ten minutes takes it. One that goes
  later, though it was written before the deletion, gets none: the queue stood still, say, or it was sent with a delay.
- **It goes by the address, not by whose it is.** Where people register without confirming their address, somebody can make
  an account with another's and delete it, and the entries of that address are gone, emails to guests and copies to your
  shop among them. The application's log says how many went. So let nobody delete an account of their own whose address
  was never confirmed.
- **What stays then until its days are over:** an email to an address they had before, unless you name that one too; an
  email to somebody else that speaks of them, or that names them as its sender or for the answer; and one that was written
  more than five seconds after the deletion, to whoever has the address then: the same person, added again, or another.
- **Mail that doesn't go through a connection isn't in it:** see [the table above](#what-goes-through-a-connection).
- **A log that can't be written fails no mail.** A mail waits two seconds for its entry, which may take a minute more by
  itself, as long as those that wait fill no more than 16 MB. The application's log names a mail whose entry has to wait by
  its id, and says so again when it was never written. It names a mail, too, that was on its way when the application was
  ended: whoever stops one waits `SERVER_SHUTDOWN_TIMEOUT` for it, twenty seconds unless the application says another
  number, and an email can take fifty.
- **Searching a large log is work for the whole database,** and so is a page more than a thousand emails back. Each copy of
  the application does two of these at once, and one at once for the same person. Of all other pages of the log it reads
  three at once, since each counts the emails there are. The others wait up to ten seconds for their turn, ten of one person
  at the most, and are then told to try again.

## Who may do what

| | |
| --- | --- |
| `read_mail_log` | See the log: who, when, through which connection, whether it went |
| `read_mail_log`, for somebody who manages users too | The subjects, and what emails say where that is kept, a while after typing their password |
| `manage_mail` | Delete from the log |
| `manage_mail`, for somebody who manages users too | Send logged emails again. Connections, settings and test emails, which nobody else sees |

Whoever chooses the connection receives every link to a new password. So connections and settings are for people who could
change everybody's password anyway, and each change takes their password again and asks once more who they are before it is
written.

One person sends 20 test emails an hour, sends 60 logged emails again, and deletes from the log 60 times. An address gets
as many of the first two in an hour as one person may send, whoever sends them. The counts are in the database, for all copies
of the application together. A test email always says the same, so nobody can write to strangers with it. An email is sent
again only to those it went to, and once in half a minute.

## When mail doesn't go out

The connections' screen says how mail stands, and so does the console, which sends nothing and shows no password:

```sh
cargo run -- mailer:status
```

- **"Its password or key can't be read any more":** `APP_KEY` was changed. Open the connection, type them again, save.
- **"The service it was made for is no longer part of this site":** a package or the application's own service was taken out.
  The connection stays as it is, for when it comes back, or can be deleted.
- **Nobody can sign in to mend it,** because their codes don't arrive or "Do not send any email" is on:

  ```sh
  cargo run -- mailer:own
  ```

  No connection is chosen any more, "Do not send any email" is off, and mail goes through the application's own mailer
  again. The connections stay, to be chosen again. Whoever manages users is told by email. The command says when that
  mailer reaches nobody either, as `log` does: then sign in with a backup code, or set `MAIL_MAILER` to one that sends
  and start the application again. "Lost your password?" makes no link meanwhile, since it would end up in the log. A role that must use a code still must: only a site where no connection was ever
  chosen counts as one that sends no mail. With [two-step sign-in](https://crates.io/crates/otwdesign-laravel-otp),
  `OTP_DISABLED=true` in the environment and a restart let everybody in on their password, until it is taken out again.
  Its `otp:reset` isn't enough for somebody whose role must use a code: they are asked for one by email.
- **"The mail settings have no row in the database":** part of a backup was put back, say. No email goes out, and nobody
  comes in without a code for it. Save Email, Settings, or run `mailer:own`: both write the row anew.
- **Nothing is wrong and nothing arrives:** look at the log's entry. "Sent" with a number of the service's means that the
  service has it: look for that number in your account there.

## The environment

| | |
| --- | --- |
| `MAILER_TAKE_OVER` | `true` at first. With `false` the application's mail goes as `MAIL_MAILER` says, and [the connections are picked by hand](#what-goes-through-a-connection) |
| `MAILER_INSTEAD_OF` | Other mailers of the application whose mail goes through the connections too, by their names with commas between them: one that was `MAIL_MAILER` until lately, whose mails may still wait in the queue. A name that no mailer has is said in the application's log at the start |
| `MAILER_KEEPS_NAME` | `false` at first. For an application whose own mail driver goes by its mailer's name: [the own mailer keeps it](#what-goes-through-a-connection) |
| `MAILER_HOSTS_INSIDE` | Your own mail servers that aren't on the public internet, each with its port, with commas between them: `mail.corp:587,127.0.0.1:1025`. Only these are reached inside the network, and only to these may a password go unencrypted |
| `MAILER_CA_FILE` | A file of certificates (PEM) that a mail server's certificate may be signed with, beside those the system trusts |
| `MAILER_CONTENTS_MB` | 500 at first: how much of what emails said is kept, all of it together, where the settings ask for keeping it |
| `MAILER_TIMEZONE` | The time zone the email screens show times in, such as `Europe/Rome`. Unset, it is the site's, which the admin's `ADMIN_TIMEZONE` names: `UTC` unless that is set |

One that can't be read stops the application when it starts, and says which, and so does a `MAIL_MAILER` that names no
mailer. No password belongs here: they are typed in the
admin.

The package keeps nothing on the disk and nothing in memory between two mails, so the application may run in as many
copies as you like.

## A service of your own

Whatever carries a mail is a `Service`. The seven above are nothing else, and one of yours has the same form, the same
encryption, the same test email and the same place in the log.

```rust
use laravel::mail::SentMessage;
use otwdesign_admin::Field;
use otwdesign_mailer::{Failure, Letter, RegistersMailer, Service, Settings, http};
use serde_json::json;

pub struct Pigeons;

impl Service for Pigeons {
    /// Its name in the database: small letters, digits and `-`.
    fn id(&self) -> &str {
        "pigeons"
    }

    fn label(&self) -> &str {
        "Pigeon post"
    }

    /// What the form asks for. A password field is kept encrypted and never shown again.
    fn fields(&self) -> Vec<Field> {
        vec![
            Field::text("loft", "Loft").required().help("As it is painted on the door."),
            Field::password("whistle", "Whistle").required(),
        ]
    }

    async fn send(&self, settings: &Settings, letter: &Letter<'_>) -> Result<SentMessage, Failure> {
        let to: Vec<&str> = letter.recipients().map(|address| address.email()).collect();
        let request = http::client()
            .post("https://api.pigeons.example/fly")
            .token(settings.get("whistle"))
            .json(json!({ "from": settings.get("loft"), "to": to, "says": letter.text() }));
        letter.handing_over();
        let answer = http::ask("Pigeon post", request)
            .await?
            .accepted(|said| said["reason"].as_str().map(Into::into))?;

        Ok(SentMessage::new(answer["bird"].as_str().unwrap_or_default()))
    }
}

// In a provider's `register`, or in the application's `with_services`:
app.mailer().service(Pigeons);
```

- **Say how a failure ended:** `Failure::refused` when it will never take this mail, `not_now` when it may later, and
  `not_known` when the mail was handed over and no answer came. `http::ask` and `accepted` say it for a service that is
  asked over HTTP: only the answers 400, 413 and 422 are a no to the mail itself. The reason is written into the log, so it is
  a sentence that stands in your program, and nothing else is taken: `Failure::refused("Postmark refused the mail.")`. The
  service's number for it goes behind it with `.numbered("HTTP", 422)`. What the service answered goes into `said`, which only
  the person who sends a test email is shown.
- **The number your service gives a mail,** the text of the `SentMessage`, stands on the mail's page in the log for people who
  are shown its subject. For a private mail none is kept: it is whatever your service answered.
- **`check` judges what was typed,** beyond what the fields ask for, and has five seconds. When it fails, hangs or panics,
  nothing is saved and the person is told so. They are shown 250 characters of what it answers.
- **`at_once` says how many mails your service is given at once** by each copy of the application: ten unless you say another
  number. Answer `Failure::busy` when it has too many all the same, or was asked too often: the others rest for a moment then,
  and the mail is tried again.
- **Say `letter.handing_over()` right before the mail leaves.** From then on an ordinary mail's slow answer is waited for,
  and the backup doesn't send the same mail meanwhile. With `letter.says_when()` before it you promise that nothing leaves
  earlier, so a mail that never got that far is known not to have gone.
- **`letter.goes_once()` gives you a key against sending twice,** for a service that takes one. By asking for it you say
  that your service gets it, and a mail without an answer is tried again as often as any other. A mail to hidden recipients
  is given to your service several times, to somebody else each time, and has another key each time. So don't take `letter.id()`.
- **Not everybody:** say `letter.left_out(address, &why)`, with a `Failure` as the reason, for an address that your service
  didn't take while it took the others, and `letter.went_to_all_but(others)` as it goes, when it takes the mail for a few at a
  time. Say `letter.handing_over()` again before the next few. Both take the `Address` that the letter gave you. Capital
  letters make no difference, and an address that isn't on the mail makes it one of which nobody knows who has it. When your
  service fails then, the mail goes on for the others: `letter.to()`, `cc()` and `bcc()` hold those who don't have it
  yet and nobody else. When only hidden recipients are left, your service is given the mail for each of them alone, in
  `to()`, unless `needs_to` says that it can do with none.
- **Say with `reads` which transport options your service reads** from `letter.option::<T>()`:
  `vec![Reads::option::<Sandbox>()]`. A mail with any other isn't given to it.
- **Files** come from `letter.files()`, read, with those that are named by an address fetched by the rule above, or from
  `letter.attachments()` as they were named, for a service that fetches them itself.
- **Don't block the thread:** a call that isn't `async` belongs into `tokio::task::spawn_blocking`.
- **`free` names the fields that may change while the password stays,** and only those that say nothing of where it goes.
- **When sending hangs or panics,** it is a failure like another, and the backup has its turn. No lock and no transaction
  of this package's is held while your code runs. Of a panic the application's log has the place and not the words, which
  may hold a key. That holds for the task your code was called in and not for one it starts itself.
- **Don't send with the application's mail from within a service:** `mail::to(..)` comes back to the same connection, and can
  wait for the very place its own mail holds.
- **A server that a person types** is asked with `http::client_to(url)`, which connects to nothing but the addresses that the
  rule about the application's own network allows, and asks nothing that the rule wouldn't take: get one for each address. It
  uses no proxy, which would look the name up again, and follows no redirect. For anything but HTTP,
  `otwdesign_mailer::host::addresses` gives the addresses to connect to.
- **Two services with one id,** or with fields the form can't draw, stop the application when it starts, and it says which.

The example site adds one (`site/src/postbox.rs`).

## What is stored

Eight tables:

| | |
| --- | --- |
| `mailer_connections` | Passwords and keys encrypted with `APP_KEY`, together with what they were typed for |
| `mailer_settings` | One row |
| `mailer_log` | The entries, for the days in the settings |
| `mailer_contents` | What emails said, where that is kept: their words, and the email encrypted with `APP_KEY` |
| `mailer_presses` | Who sent a test email, sent one again or deleted from the log, for the limits, until the first clean-up after two hours |
| `mailer_managers` | The addresses of those who manage users, and for a month of those who did |
| `mailer_changes` | Who changed where mail goes, and the connections before it, with their encrypted keys, until a day after everybody was told: five days at most |
| `mailer_forget` | The addresses of deleted users until their entries are gone: about ten minutes, for the emails that were on their way. After that a hash of the address with `APP_KEY`, for a year, so that an email that waited in the queue all the while leaves no entry |

People are named by the user's key, and in the log and the last three by their email address.

## What it costs

| | |
| --- | --- |
| Not installed | Nothing |
| A page of the admin, and a sign-in | No statement. The menu's four items, 326 bytes of page data, for people who manage email |
| The script of any page | Nothing: this package has none. Its screens are drawn by the admin's |
| A mail while no connection is chosen | One statement |
| A mail through a connection | Two: how mail goes, and the log's entry. The backup's turn costs none more. Two more where what emails say is kept, and one more for a mail that waited in the queue for ten minutes, or whose last try failed when it was for those who were left |
| The screens | Between three and six statements, and two to five kilobytes of page data |
| The time of a mail | 0.1 ms more while no connection is chosen. Through a connection 0.7 ms more, with a mail server on the same machine: with a real one, its answer is what takes time |
| The program | 3.5 MB more of 43.6 MB, stripped (1.5 MB gzipped). Without the feature `smtp` 3.1 MB (1.3 MB gzipped) |
| Memory | 2 MB more of 34 MB after 1,500 pages, and 3 MB more after 1,000 mails by SMTP |

`tests/queries.rs` holds the statements and the page data.

**With a million emails in the log,** each with the longest subject there is and one in a hundred to a hundred people, in
seconds (`tests/size.sh`, a build without optimization, on a server with the database beside it):

| | SQLite | PostgreSQL | MySQL | MariaDB |
| --- | --- | --- | --- | --- |
| The first page of the log | 0.2 | 0.1 | 0.5 | 1.8 |
| The last page | 0.4 | 0.5 | 1.2 | 1.1 |
| Those of one status | 0.02 | 0.04 | 0.1 | 0.1 |
| A search | 0.8 | 1.2 | 2.7 | 3.7 |
| A mail | 0.001 | 0.001 | 0.001 | 0.001 |
| "Delete all": until nobody sees them, and until the rows are gone | 0.01, 13 | 0.02, 10 | 0.03, 25 | 0.03, 19 |
| The clean-up at night, with a tenth of them too old | 3.3 | 1.2 | 1.8 | 2.0 |
| All entries of a deleted user, or `mailer:forget` | 11 | 9 | 12 | 12 |
| The slowest mail sent while one of these three deletes | 0.3 | 0.01 | 0.04 | 0.04 |

Deleting runs in the background and holds the database for a thousand rows at a time.

## Not in this version

Rules that send some mails through one connection and some through another, a word to somebody when mail fails, reports,
a look at the domain's DNS records, signing in to Google or Microsoft in place of a password, what happens to a mail after
the service took it, and other services than these seven.

## Developing

The repository is cloned beside `laravel-admin-rust`, which `Cargo.toml` names by its path.

```sh
./test-all.sh --quick    # format, lint, the Rust tests and the races on SQLite: before a push
```

`./test-all.sh` is the check before a release. It also runs the Rust tests and the races on PostgreSQL, MySQL and
MariaDB, the Rust tests on MySQL 8.0.19 and MariaDB 10.6 too, those of the log, its clean-up and the word to the managers on
PostgreSQL 11 (the oldest versions the crate was run on), and the browser tests (`e2e/`) in Chromium, Firefox and WebKit. If
a server ends in the middle of a step, the script says so as its reason, with the server's last words. It needs Node, the
three browsers (`npm ci && npx playwright install chromium firefox webkit`), the oldest Rust that `Cargo.toml` promises
beside the newest (`tests/oldest-rust.sh` checks the package with it, and says how it is installed) and six servers, which
it never starts or removes. The image of MySQL 8.0.19 is for `amd64` alone; on another processor Docker has to translate it:

```sh
docker compose -p mailer-tests -f tests/databases.yml up -d --wait
./test-all.sh
docker compose -p mailer-tests -f tests/databases.yml down --volumes
```

The races (`tests/races.sh sqlite|postgres|mysql|mariadb`) run two copies of the example site on one database and do the same
thing in both at the same moment. `tests/size.sh` fills the log with a million emails and measures it. No test asks a real
service or uses a real key.

To look at the screens in a browser:

```sh
E2E_PASSWORD='<a password you choose>' ./e2e/serve.sh
```

Then open http://127.0.0.1:8991/admin and sign in with that password as `ada-chromium@example.test` (an administrator),
`cleo-chromium@example.test` (somebody who reads the log) or `eve-chromium@example.test` (an editor). Every mail the site
sends is a line in `e2e/.run/storage/app/outbox.jsonl`. The script empties the database it runs on, so it runs on its own
SQLite file or, with `E2E_DATABASE`, on `mailer_e2e` on one of the three servers, and takes no address.

## License

GNU General Public License, version 2 or (at your option) any later version; see [LICENSE](LICENSE) and
[NOTICE](NOTICE). Copyright 2026 OTW SRL.

Some crates the framework is built with are under the Apache License 2.0 alone, which goes with version 3 of the GPL and
not with version 2, so a program built from all of them is distributed under version 3 or later.
