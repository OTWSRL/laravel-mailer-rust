"""What two copies of the application do at the same moment, on one database.

    python3 -I tests/races.py sqlite|postgres|mysql|mariadb

tests/races.sh starts two copies of the example site on one database. Each round here does the same
thing, or two things that touch, over both copies at once, each from a browser of its own, and looks
at what went out and what the database holds afterwards. It exits 1 if any round ends wrong.
"""
import concurrent.futures
import http.client
import http.cookiejar
import json
import os
import pathlib
import re
import signal
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

DATABASE = sys.argv[1]
PORTS = [8991, 8992]
HERE = pathlib.Path(__file__).resolve().parent.parent
RUN = HERE / "e2e" / ".run"
PASSWORD = re.search(r"export const PASSWORD = '([^']+)'", (HERE / "playwright.config.ts").read_text()).group(1)
OUTBOX = RUN / "storage" / "app" / "outbox.jsonl"
CLIENTS = {
    "postgres": ["docker", "exec", "mailer-tests-postgres-1", "psql", "-U", "postgres", "-d", "mailer_e2e", "-tAc"],
    "mysql": ["docker", "exec", "mailer-tests-mysql-1", "mysql", "-uroot", "-N", "mailer_e2e", "-e"],
    "mariadb": ["docker", "exec", "mailer-tests-mariadb-1", "mariadb", "-uroot", "-N", "mailer_e2e", "-e"],
}
CONNECTIONS = "/admin/email-connections"
LOG = "/admin/email-log"
SETTINGS = "/admin/settings/email"
TESTS_AN_HOUR = 20
MOST_CONNECTIONS = 100


def sql(statement):
    if DATABASE == "sqlite":
        import sqlite3

        with sqlite3.connect(RUN / "storage" / "app" / "e2e.sqlite", timeout=20) as database:
            return [str(row[0]) for row in database.execute(statement).fetchall()]
    done = subprocess.run(CLIENTS[DATABASE] + [statement], capture_output=True, text=True, check=True)

    return [line.strip() for line in done.stdout.splitlines() if line.strip()]


def one(statement):
    return int(sql(statement)[0])


class Browser:
    """One person's browser, on one copy of the site."""

    def __init__(self, copy, email):
        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None

        self.port = PORTS[copy % len(PORTS)]
        self.base = f"http://127.0.0.1:{self.port}"
        self.jar = http.cookiejar.CookieJar()
        self.session = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar), NoRedirect)
        status, _, _ = self.send("/admin/login", {"email": email, "password": PASSWORD})
        assert status in (302, 303), (email, status)

    def headers(self, kind=None):
        own = {"Sec-Fetch-Site": "same-origin", "Origin": self.base}

        return own | ({"Content-Type": kind, "Accept": "application/json"} if kind else {})

    def send(self, path, form=None, values=None, method=None):
        data, headers = None, self.headers()
        if form is not None:
            data = urllib.parse.urlencode(form, doseq=True).encode()
        if values is not None:
            data, headers = json.dumps(values).encode(), self.headers("application/json")
        request = urllib.request.Request(self.base + path, data=data, headers=headers, method=method)
        try:
            answer = self.session.open(request, timeout=60)
        except urllib.error.HTTPError as error:
            answer = error

        return answer.status, answer.headers.get("Location", ""), answer.read().decode()

    def shown(self, path):
        """What the page at `path` was given to show."""
        page = self.send(path)[2]
        given = re.search(r'<script[^>]*type="application/json"[^>]*>(.*?)</script>', page, re.S)

        return json.loads(given.group(1))["props"]

    def settings(self, **changed):
        """The settings form as it is drawn now, with `changed` in it, to be sent later."""
        options = self.shown(SETTINGS)["options"]
        values = options["values"] | changed

        return saved(values) | {"seen": options["seen"]}

    def press(self, path, action, **values):
        sent = {"action": action, "values": values, "secrets": {}, "password": json.dumps(PASSWORD)}
        status, _, body = self.send(f"{path}/card", values=sent)

        return status, body

    def slowly(self, method, path, kind, body, meanwhile):
        """Sends half of a request, does `meanwhile`, and sends the rest."""
        cookies = "; ".join(f"{cookie.name}={cookie.value}" for cookie in self.jar)
        line = http.client.HTTPConnection("127.0.0.1", self.port, timeout=60)
        line.putrequest(method, path)
        for name, value in (self.headers(kind) | {"Cookie": cookies, "Content-Length": str(len(body))}).items():
            line.putheader(name, value)
        line.endheaders()
        half = len(body) // 2
        line.send(body[:half])
        time.sleep(0.4)
        meanwhile()
        line.send(body[half:])
        answer = line.getresponse()
        answer.read()

        return answer.status


def saved(values):
    return {f"values[{name}]": value for name, value in values.items()} | {"password": json.dumps(PASSWORD)}


def postbox(name, number="12"):
    """The form of a new connection with the example site's own service."""
    return saved({
        "name": name, "service": "postbox", "postbox_number": number, "postbox_key": json.dumps("brass"), "postbox_note": "",
    })


def problems(body):
    """What a form that wasn't taken says, or nothing."""
    try:
        return json.dumps(json.loads(body).get("errors", {}))
    except ValueError:
        return body[:300]


def at_once(works):
    """Every one of `works` at the same moment, and what each gave."""
    gate = threading.Barrier(len(works))

    def after_the_gate(work):
        gate.wait()

        return work()

    with concurrent.futures.ThreadPoolExecutor(len(works)) as crowd:
        return list(crowd.map(after_the_gate, works))


def every_mail():
    """What the site and its postboxes sent, the newest last."""
    # Whole lines only: what stands behind the last newline is still being written, and may end inside a letter.
    whole = OUTBOX.read_bytes().rpartition(b"\n")[0] if OUTBOX.exists() else b""

    return [json.loads(line) for line in whole.splitlines()]


def outbox(subject):
    return [mail for mail in every_mail() if mail["subject"] == subject]


def write_to_us(browser, name):
    """A mail the application sends of its own, from the copy `browser` is on."""
    status, _, body = browser.send("/write-to-us", {"name": name, "message": "Hello."})
    assert status == 200, (status, body[:300])


def connection(name):
    return one(f"select id from mailer_connections where name = '{name}'")


FAILED = []


def check(right, what):
    if not right:
        FAILED.append(what)
        print(f"  WRONG: {what}", flush=True)


# The sign-in limits are kept in the cache table, and these rounds sign in more often than people do.
sql("delete from cache")
ADA = [Browser(copy, "ada-chromium@example.test") for copy in range(6)]
BO = [Browser(copy, "bo-chromium@example.test") for copy in range(2)]
"""Nobody's numbers in a name are used twice."""
NEXT = iter(range(1, 10_000))


def one_name_six_times(rounds):
    for _ in range(rounds):
        name = f"Box {next(NEXT)}"
        answers = at_once([lambda browser=browser: browser.send(CONNECTIONS, postbox(name))[0] for browser in ADA])
        check(all(status < 500 for status in answers), f"adding one name at once: {answers}")
        count = one(f"select count(*) from mailer_connections where name = '{name}'")
        check(count == 1, f"{count} connections are called {name}")


def two_forms_of_the_settings(rounds):
    """Both forms were drawn before either was sent: one is kept, and the other is told."""
    for _ in range(rounds):
        nth = next(NEXT)
        forms = [browser.settings(from_name=f"Sender {nth} {copy}") for copy, browser in enumerate((ADA[0], BO[1]))]
        before = sql("select changed_at from mailer_settings")
        answers = at_once([
            lambda: ADA[0].send(SETTINGS, forms[0], method="PUT"),
            lambda: BO[1].send(SETTINGS, forms[1], method="PUT"),
        ])
        kept = [copy for copy, browser in enumerate((ADA[0], BO[1]))
                if "Settings saved" in browser.send(SETTINGS)[2]]
        name = sql("select from_name from mailer_settings")[0]
        check(len(kept) == 1 and name == f"Sender {nth} {kept[0]}",
              f"the settings {name!r} are kept, and {kept} were told so: {[answer[:2] for answer in answers]}")
        check(before != sql("select changed_at from mailer_settings"), "a change of the settings moves their mark on")


def chosen_and_deleted(rounds):
    """A connection is chosen while it is deleted: the settings never name one that isn't there."""
    for _ in range(rounds):
        name = f"Box {next(NEXT)}"
        ADA[0].send(CONNECTIONS, postbox(name))
        number = connection(name)
        form = BO[1].settings(main=str(number))
        answers = at_once([
            lambda: BO[1].send(SETTINGS, form, method="PUT")[0],
            lambda: ADA[0].send(f"{CONNECTIONS}/bulk", {"action": "delete", "ids[]": [str(number)], "password": json.dumps(PASSWORD)})[0],
        ])
        check(all(status < 500 for status in answers), f"choosing beside deleting: {answers}")
        named = sql("select coalesce(main_id, 0) from mailer_settings")[0]
        there = one(f"select count(*) from mailer_connections where id = {named}")
        check(named == "0" or there == 1, f"the settings name {named}, which isn't there")
        BO[1].send(SETTINGS, BO[1].settings(main=""), method="PUT")


def the_next_mail_goes_the_new_way(rounds):
    """What is chosen on one copy holds for the next mail of the other, with no restart."""
    for _ in range(rounds):
        nth = next(NEXT)
        for box in ("3", "4"):
            ADA[0].send(CONNECTIONS, postbox(f"Way {nth} {box}", box))
        for box in ("3", "4"):
            ADA[0].send(SETTINGS, ADA[0].settings(main=str(connection(f"Way {nth} {box}"))), method="PUT")
            write_to_us(ADA[1], f"{nth} {box}")
            went = [mail["by"] for mail in outbox(f"A message from {nth} {box}")]
            check(went == [f"postbox {box}"], f"the mail after the change went {went}")


def one_mail_sent_again_at_once(rounds):
    ADA[0].send(SETTINGS, ADA[0].settings(keeps_content="1", from_name=""), method="PUT")
    for _ in range(rounds):
        name = str(next(NEXT))
        write_to_us(ADA[0], name)
        entry = one(f"select id from mailer_log where subject = 'A message from {name}'")
        answers = at_once([lambda browser=browser: browser.press(f"{LOG}/{entry}", "again")[0] for browser in ADA])
        went = len(outbox(f"A message from {name}"))
        check(went == 2 and answers.count(200) == 1, f"it went {went} times in all, and the answers are {answers}")


def test_emails_beyond_the_limit(_):
    """Twenty an hour for a person, over all their browsers and both copies, and nobody else's count."""
    number = connection("Box 1")
    sql("delete from mailer_presses")
    before = len(outbox("Test email from Acme Site"))
    presses = [lambda browser=browser: browser.press(f"{CONNECTIONS}/{number}", "test", to="reader@example.test")[0]
               for browser in ADA for _ in range(5)]
    answers = at_once(presses)
    went = len(outbox("Test email from Acme Site")) - before
    # Of many at the same moment some may be refused that would have gone one after the other. More never go.
    check(went == answers.count(200) and 0 < went <= TESTS_AN_HOUR, f"{went} test emails went: {sorted(answers)}")
    while (status := ADA[0].press(f"{CONNECTIONS}/{number}", "test", to="reader@example.test")[0]) == 200:
        went += 1
    check(status == 422 and went == TESTS_AN_HOUR, f"{went} test emails went in the hour, then {status}")
    # The address has had its twenty too, whoever sends. Another one hasn't, and nor has Bo.
    for address, right in (("Reader@example.test", 422), ("bo@example.test", 200)):
        status, _ = BO[0].press(f"{CONNECTIONS}/{number}", "test", to=address)
        check(status == right, f"somebody else's test email to {address}: {status}")


def the_most_connections(_):
    """At one below the most there can be, one more is taken."""
    held = one("select count(*) from mailer_connections")
    row = "'postbox', '{}', '2026-12-25 00:00:00', '2026-12-25 00:00:00'"
    for nth in range(held, MOST_CONNECTIONS - 1):
        sql(f"insert into mailer_connections (name, service, settings, created_at, updated_at) values ('Filled {nth}', {row})")
    at_once([lambda browser=browser, nth=nth: browser.send(CONNECTIONS, postbox(f"Last {nth}")) for nth, browser in enumerate(ADA)])
    count = one("select count(*) from mailer_connections")
    check(count == MOST_CONNECTIONS, f"there are {count} connections")
    sql("delete from mailer_connections where name like 'Filled %' or name like 'Last %'")


def the_right_is_taken_while_the_request_arrives(rounds):
    """Half of a request has arrived when its sender's role is taken away: it changes nothing."""
    role = sql("select id from roles where name = 'administrator'")[0]
    user = sql("select id from accounts where email = 'bo-webkit@example.test'")[0]
    ADA[0].send(CONNECTIONS, postbox("Theirs"))
    theirs = connection("Theirs")
    write_to_us(ADA[0], "somebody")
    entry = one("select max(id) from mailer_log")
    as_json = lambda action, **values: json.dumps(  # noqa: E731
        {"action": action, "values": values, "secrets": {}, "password": json.dumps(PASSWORD)}).encode()
    as_form = lambda form: urllib.parse.urlencode(form, doseq=True).encode()  # noqa: E731
    deletion = {"action": "delete", "ids[]": [str(entry)], "password": json.dumps(PASSWORD)}
    form, plain = "application/x-www-form-urlencoded", "application/json"
    requests = [
        ("deleting an entry", f"{LOG}/bulk", form, as_form(deletion)),
        ("deleting the log", f"{LOG}/card", plain, as_json("clear")),
        ("sending an entry again", f"{LOG}/{entry}/card", plain, as_json("again")),
        ("a test email", f"{CONNECTIONS}/{theirs}/card", plain, as_json("test", to="reader@example.test")),
        ("a new connection", CONNECTIONS, form, as_form(postbox("Slipped in"))),
        ("deleting a connection", f"{CONNECTIONS}/bulk", form, as_form(deletion | {"ids[]": [str(theirs)]})),
    ]
    left = lambda: (one("select count(*) from mailer_log"), sql("select cleared_to from mailer_settings where not stopped"),  # noqa: E731
                    one("select count(*) from mailer_connections"),
                    len(every_mail()))
    for _ in range(rounds):
        for what, path, kind, body in requests + [("saving the settings", SETTINGS, form, None)]:
            sql("delete from cache")
            browser = Browser(1, "bo-webkit@example.test")
            method = "PUT" if body is None else "POST"
            body = body or as_form(browser.settings(stopped="1"))
            before = left()
            status = browser.slowly(method, path, kind, body, lambda: sql(f"delete from model_has_roles where model_id = {user}"))
            check(status == 403 and left() == before, f"{what} with a role that was taken: {status}, {before} and {left()}")
            morph = sql("select model_type from model_has_roles limit 1")[0]
            quoted = morph.replace("\\", "\\\\") if DATABASE in ("mysql", "mariadb") else morph
            sql(f"insert into model_has_roles (role_id, model_type, model_id) values ({role}, '{quoted}', {user})")


def mails_beside_a_clean_up(rounds):
    """The log is deleted from both copies while mails are written into it: nothing fails, and what is shown came after."""
    for _ in range(rounds):
        names = [str(next(NEXT)) for _ in range(4)]
        works = [lambda copy=copy, name=name: write_to_us(ADA[copy], name) for copy, name in enumerate(names)]
        answers = at_once(works + [lambda browser=browser: browser.press(LOG, "clear")[0] for browser in BO])
        check(answers[-2:] == [200, 200], f"deleting the log from both copies: {answers[-2:]}")
        went = [len(outbox(f"A message from {name}")) for name in names]
        check(went == [1] * 4, f"the mails beside it went {went} times")
        write_to_us(ADA[0], f"{names[0]} after")
        body = ADA[1].send(LOG)[2]
        check(f"A message from {names[0]} after" in body, "a mail after the deletion is in the log")


def a_sender_leaves_while_the_site_stops(_):
    """What stops takes no work on, so the mail is sent while its sender waits, and ends when they leave. It is out by
    then, and the log knows it."""
    ADA[0].send(CONNECTIONS, postbox("Slow", "77"))
    ADA[0].send(SETTINGS, ADA[0].settings(main=str(connection("Slow"))), method="PUT")
    name = f"{next(NEXT)} leaving"
    browser = ADA[1]
    copy = int(subprocess.run(["lsof", "-nP", f"-iTCP:{browser.port}", "-sTCP:LISTEN", "-t"], capture_output=True, text=True).stdout.split()[0])
    cookies = "; ".join(f"{cookie.name}={cookie.value}" for cookie in browser.jar)
    body = urllib.parse.urlencode({"name": name, "message": "Hello."}).encode()
    line = http.client.HTTPConnection("127.0.0.1", browser.port, timeout=60)
    line.putrequest("POST", "/write-to-us")
    for key, value in (browser.headers("application/x-www-form-urlencoded") | {"Cookie": cookies, "Content-Length": str(len(body))}).items():
        line.putheader(key, value)
    line.endheaders()
    line.send(body[:5])
    time.sleep(0.5)
    os.kill(copy, signal.SIGTERM)
    time.sleep(0.5)
    line.send(body[5:])
    until = time.monotonic() + 10
    while not outbox(f"A message from {name}") and time.monotonic() < until:
        time.sleep(0.05)
    line.close()
    time.sleep(1)
    went = len(outbox(f"A message from {name}"))
    entries = sql(f"select status from mailer_log where subject = 'A message from {name}'")
    check(went == 1, f"the mail left {went} times")
    check(entries == ["unsure"], f"it left, and the log says {entries}")


ROUNDS = [
    ("one name for a connection, six times at once", one_name_six_times, 4),
    ("two forms of the settings at once", two_forms_of_the_settings, 6),
    ("a connection chosen while it is deleted", chosen_and_deleted, 8),
    ("a mail after a change on the other copy", the_next_mail_goes_the_new_way, 3),
    ("one mail sent again six times at once", one_mail_sent_again_at_once, 4),
    ("thirty test emails at once", test_emails_beyond_the_limit, 1),
    ("the most connections there can be", the_most_connections, 1),
    ("a role taken while a request arrives", the_right_is_taken_while_the_request_arrives, 1),
    ("mails beside the log's deletion", mails_beside_a_clean_up, 4),
    # The last one: it stops a copy.
    ("a sender who leaves while the site stops", a_sender_leaves_while_the_site_stops, 1),
]
for name, work, rounds in ROUNDS:
    before = len(FAILED)
    work(rounds)
    print(f"{DATABASE}: {name}, {rounds} rounds: {'ok' if len(FAILED) == before else 'WRONG'}", flush=True)
sys.exit(1 if FAILED else 0)
