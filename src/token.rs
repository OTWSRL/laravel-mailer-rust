//! Whether a mail carries something that lets its reader in: a link to choose a new password, to
//! confirm an address, to accept an invitation.
//!
//! A package marks such a mail as [private](otwdesign_admin::mail::Private), and one that forgot
//! is recognised here, before its content is kept. Nobody can list what a token looks like, so
//! this lists what is plain: words, short numbers, dates and lengths. A link with anything else in
//! it counts as one that carries a token, and so does a long run of mixed letters and digits
//! wherever it stands. What it can't tell is a code without a link, `Your code is 123456`.

use std::borrow::Cow;

/// A run of letters, digits, `-` and `_` this long is looked at wherever it stands.
const LONG: usize = 16;

/// The longest plain word, in letters.
const LONGEST_WORD: usize = 16;

/// The longest plain number in a link, in digits: an order's, and no code of six.
const LONGEST_NUMBER: usize = 5;

/// What the HTML of many mails holds, by the standards or by habit: how it begins, the head Outlook
/// asks for, a font of the reader's own machine, and where web fonts come from. Nothing in them is
/// anybody's.
const STANDARDS: [&str; 11] = [
    "-//W3C//DTD XHTML 1.0 Transitional//EN",
    "-//W3C//DTD XHTML 1.0 Strict//EN",
    "-//W3C//DTD HTML 4.01 Transitional//EN",
    "-//W3C//DTD HTML 4.01//EN",
    "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd",
    "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd",
    "http://www.w3.org/1999/xhtml",
    "http://www.w3.org/TR/html4/loose.dtd",
    "BlinkMacSystemFont",
    "OfficeDocumentSettings",
    "fonts.googleapis.com/css2",
];

/// Names in a link whose value counts as a token whatever it looks like.
const TELLING: [&str; 24] = [
    "access",
    "auth",
    "code",
    "confirm",
    "expires",
    "hash",
    "hmac",
    "invite",
    "jwt",
    "key",
    "magic",
    "nonce",
    "otp",
    "pass",
    "password",
    "pin",
    "pwd",
    "reset",
    "secret",
    "session",
    "sig",
    "signature",
    "ticket",
    "token",
];

/// Lengths in a style, such as the `12px/1.5em` of a font.
const UNITS: [&str; 9] = ["px", "em", "rem", "pt", "cm", "mm", "vh", "vw", "ex"];

/// Whether `content`, a mail's text or its HTML, carries something like a token. `own` is the
/// site's own host, which is plain whatever it is called.
pub(crate) fn is_in(content: &str, own: &str) -> bool {
    let content = read(content);
    // An address that every other one in the mail is joined to.
    if content.to_ascii_lowercase().contains("<base") {
        return true;
    }

    content
        .split(|letter: char| !(letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_')))
        .any(|run| run.len() >= LONG && !run.split(['-', '_']).all(is_plain))
        || content
            .split(|letter: char| {
                letter.is_whitespace() || matches!(letter, '"' | '\'' | '<' | '>' | '(' | ')' | '`' | '{' | '}' | ';')
            })
            .any(|chunk| is_link(chunk) && carries(chunk, own))
}

/// `content` as its reader's program reads it: the letters that HTML and addresses write as
/// numbers are letters again, and what the standards write is left out.
fn read(content: &str) -> String {
    let mut content = without_closing_tags(content);
    for standard in STANDARDS {
        if content.contains(standard) {
            content = Cow::Owned(content.replace(standard, " "));
        }
    }
    let mut read = entities(&content);
    // An address inside an address is written so twice, and one inside that three times.
    for _ in 0..3 {
        let again = percents(&read);
        if again == read {
            break;
        }
        read = again;
    }

    read
}

/// `content` without the ends of its elements: `</h1>` leads nowhere, and looks like the address
/// `/h1`, as `<o:AllowPNG/>` does.
fn without_closing_tags(content: &str) -> Cow<'_, str> {
    if !content.contains("</") && !content.contains("/>") {
        return Cow::Borrowed(content);
    }
    let content = content.replace("/>", " >");
    let mut read = String::with_capacity(content.len());
    let mut rest = content.as_str();
    while let Some(at) = rest.find("</") {
        read.push_str(&rest[..at]);
        rest = &rest[at + 2..];
        let name = rest
            .find(|letter: char| !(letter.is_ascii_alphanumeric() || matches!(letter, ':' | '-')))
            .unwrap_or(rest.len());
        match rest[name..].trim_start().strip_prefix('>') {
            Some(after) => {
                read.push(' ');
                rest = after;
            }
            None => read.push_str("</"),
        }
    }
    read.push_str(rest);

    Cow::Owned(read)
}

/// `&#x2F;` and `&#47;` as the letter they stand for, `&amp;` as `&`, and any other name as a space.
fn entities(content: &str) -> String {
    let mut read = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find('&') {
        read.push_str(&rest[..at]);
        rest = &rest[at..];
        let named = &rest[1..];
        let digits = named.strip_prefix('#');
        let (length, letter) = match digits {
            Some(digits) => {
                let (digits, base) = match digits.strip_prefix(['x', 'X']) {
                    Some(digits) => (digits, 16),
                    None => (digits, 10),
                };
                let number = digits
                    .find(|letter: char| !letter.is_digit(base))
                    .unwrap_or(digits.len());
                let before = rest.len() - digits.len();
                (
                    before + number,
                    u32::from_str_radix(&digits[..number], base)
                        .ok()
                        .and_then(char::from_u32),
                )
            }
            None => {
                let name = named
                    .find(|letter: char| !letter.is_ascii_alphanumeric())
                    .unwrap_or(named.len());
                // `&token=` of an address that nobody escaped is no name.
                let ends = named[name..].starts_with(';');
                (
                    1 + name,
                    ends.then_some(if &named[..name] == "amp" { '&' } else { ' ' }),
                )
            }
        };
        match letter {
            Some(letter) => {
                read.push(letter);
                rest = &rest[length..];
                rest = rest.strip_prefix(';').unwrap_or(rest);
            }
            None => {
                read.push('&');
                rest = &rest[1..];
            }
        }
    }
    read.push_str(rest);

    read
}

/// `%2F` as the letter it stands for.
fn percents(content: &str) -> String {
    let bytes = content.as_bytes();
    let mut read = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let written = bytes.get(at + 1..at + 3).and_then(|two| std::str::from_utf8(two).ok());
        match written.and_then(|two| u8::from_str_radix(two, 16).ok()) {
            Some(byte) if bytes[at] == b'%' => {
                read.push(byte);
                at += 3;
            }
            _ => {
                read.push(bytes[at]);
                at += 1;
            }
        }
    }

    String::from_utf8_lossy(&read).into_owned()
}

/// Whether a piece of the mail can lead somewhere: an address, whole or from this site's root or
/// from where the reader is, with or without its `https://`.
fn is_link(chunk: &str) -> bool {
    chunk.contains(['/', '?', '\\']) || chunk.contains("www.") || chunk.contains("mailto:")
}

fn carries(chunk: &str, own: &str) -> bool {
    let (place, rest) = match chunk.split_once("//") {
        Some((_, after)) => {
            let host = after.find(['/', '?', '#', '\\']).unwrap_or(after.len());
            (&after[..host], &after[host..])
        }
        None => ("", chunk),
    };
    // A name and a password in front of a host.
    if place.contains('@') {
        return true;
    }
    let host = place.split(':').next().unwrap_or_default();
    if !(host.eq_ignore_ascii_case(own) || host.split('.').all(is_plain_label)) {
        return true;
    }

    rest.split(['/', '\\', '?', '&', '#', ',', '|']).any(|part| {
        let telling = part
            .split_once(['=', ':'])
            .is_some_and(|(name, value)| !value.is_empty() && is_telling(name));

        telling
            || is_code(part)
            || !part
                .split(|letter: char| !letter.is_alphanumeric())
                .all(|word| is_plain(word) || is_length(word))
    })
}

/// Whether `name`, the name of a value in an address, says that the value is a token. A name of
/// several words says it with any of them: `reset_password_token`, `accessToken`.
fn is_telling(name: &str) -> bool {
    let mut words = String::with_capacity(name.len() + 4);
    for letter in name.chars() {
        if letter.is_ascii_uppercase() {
            words.push(' ');
        }
        words.push(if letter.is_ascii_alphanumeric() {
            letter.to_ascii_lowercase()
        } else {
            ' '
        });
    }

    TELLING.contains(&name.to_ascii_lowercase().as_str()) || words.split(' ').any(|word| TELLING.contains(&word))
}

/// `subject` with `…` in the place of what may be a code: a number of six digits or more, also in
/// groups, and a word of six letters and digits or more that is none. A code mostly stands in the
/// subject, and one in a mail that nobody marked as private would be in the log.
pub(crate) fn without_codes(subject: &str) -> String {
    let mut read = String::with_capacity(subject.len());
    let mut rest = subject;
    while let Some(first) = rest.chars().next() {
        let (whole, after) = rest.split_at(run_of_groups(rest).max(first.len_utf8()));
        let core = whole.trim_matches(SEPARATORS);
        if is_a_code(core) {
            read.push_str(&whole.replacen(core, "…", 1));
        } else {
            read.push_str(whole);
        }
        rest = after;
    }

    read
}

/// What stands between the groups of one number.
const SEPARATORS: [char; 3] = ['-', '_', '.'];

/// How long the run of letters, digits and what joins them is that `text` begins with. Groups of
/// digits with a space between them, `123 456`, are one run.
fn run_of_groups(text: &str) -> usize {
    let run_at = |text: &str| {
        text.find(|letter: char| {
            !(letter.is_ascii_alphanumeric() || letter.is_numeric() || SEPARATORS.contains(&letter))
        })
        .unwrap_or(text.len())
    };
    let is_group = |run: &str| {
        let digits = run.trim_matches(SEPARATORS);
        digits.chars().count() >= 3 && digits.chars().all(char::is_numeric)
    };

    let mut end = run_at(text);
    let mut last = &text[..end];
    while is_group(last) {
        let Some(space) = text[end..].chars().next().filter(|letter| letter.is_whitespace()) else {
            break;
        };
        let from = end + space.len_utf8();
        let next = &text[from..from + run_at(&text[from..])];
        if !is_group(next) {
            break;
        }
        end = from + next.len();
        last = next;
    }

    end
}

fn is_a_code(run: &str) -> bool {
    if run.chars().all(|letter| letter.is_numeric() || is_between(letter)) {
        return is_long_number(run);
    }
    let odd: usize = run
        .split(SEPARATORS)
        .filter(|word| !is_plain(word) && !is_plain_label(word))
        .map(|word| word.chars().count())
        .sum();

    odd >= 6 && run.chars().any(char::is_numeric)
}

fn is_between(letter: char) -> bool {
    letter.is_whitespace() || SEPARATORS.contains(&letter)
}

/// Whether `part` is a number written in groups, such as `1234-5678`, and no date.
fn is_code(part: &str) -> bool {
    part.contains(is_between)
        && part.chars().all(|letter| letter.is_numeric() || is_between(letter))
        && is_long_number(part)
}

/// Whether `number`, digits and what stands between them, has six digits or more and is no date.
fn is_long_number(number: &str) -> bool {
    let groups: Vec<usize> = number.split(is_between).map(|group| group.chars().count()).collect();

    // A date has a year, a month and a day.
    groups.iter().sum::<usize>() >= 6 && !matches!(groups[..], [4, 1..=2, 1..=2] | [1..=2, 1..=2, 4] | [4, 1..=2])
}

/// Whether `word`, letters and digits with nothing between them, says nothing: a word in small or
/// capital letters or with a capital in front, or a short number.
fn is_plain(word: &str) -> bool {
    if word.is_empty() || word.chars().all(|letter| !letter.is_ascii()) {
        return true;
    }
    if word.bytes().all(|byte| byte.is_ascii_digit()) {
        return word.len() <= LONGEST_NUMBER;
    }
    if word.chars().count() > LONGEST_WORD || !word.chars().all(char::is_alphabetic) {
        return false;
    }
    let mut letters = word.chars();
    let first = letters.next();
    let rest = letters.as_str();

    rest.chars().all(|letter| !letter.is_uppercase())
        || (first.is_some_and(char::is_uppercase) && rest.chars().all(|letter| !letter.is_lowercase()))
}

/// A part of a host's name: a word, a short number, or a word with a number of three digits at most
/// behind it, such as `cdn2`. Nobody hands out a way in as the name of a host, and what is longer is
/// one's guess.
fn is_plain_label(label: &str) -> bool {
    label.split('-').all(|word| {
        let name = word.trim_end_matches(|letter: char| letter.is_ascii_digit());

        is_plain(name) && word.len() - name.len() <= 3
    })
}

fn is_length(word: &str) -> bool {
    UNITS.iter().any(|unit| {
        word.strip_suffix(unit)
            .is_some_and(|number| (1..=4).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "dBjftJeZ4CVPmB92K27uhbUJU1p1rwW1gFWFOEjXk";

    #[test]
    fn a_link_that_lets_somebody_in_is_one_however_it_is_written() {
        let percent: String = TOKEN.bytes().map(|byte| format!("%{byte:02X}")).collect();
        let twice = percent.replace('%', "%25");
        let numbers: String = TOKEN.bytes().map(|byte| format!("&#{byte};")).collect();
        let hexadecimal: String = TOKEN.bytes().map(|byte| format!("&#x{byte:x}")).collect();
        for mail in [
            format!("https://example.com/reset-password/{TOKEN}?email=ada%40example.com"),
            format!("<a href=\"https://example.com/reset-password/{TOKEN}\">Reset</a>"),
            format!("<a href='/reset-password/{TOKEN}'>Reset</a>"),
            format!("<a href=//example.com/r/{TOKEN}>Reset</a>"),
            format!("<a href=\"https://example.com/#/{TOKEN}\">Reset</a>"),
            format!("<a href=\"?t={TOKEN}\">Reset</a>"),
            format!("example.com/r/{TOKEN}"),
            format!("Copy this: {TOKEN}"),
            format!("https://example.com/r/{percent}"),
            format!("https://example.com/go?to=https%3A%2F%2Fexample.com%2Fr%2F{twice}"),
            format!("<a href=\"https&#58;&#x2f;&#x2F;example.com/r/{numbers}\">Reset</a>"),
            format!("<a href=\"https://example.com/r/{hexadecimal}\">Reset</a>"),
            "https://example.com/verify-email/7/3f786850e387550fdab836ed7e6dc881de23001b?expires=1&signature=ab"
                .to_owned(),
            "https://example.com/verify/550e8400-e29b-41d4-a716-446655440000".to_owned(),
            // Short ones: what tells is that they are no words.
            "https://s.example/x7Kq".to_owned(),
            "https://example.com/i/k3j9x2".to_owned(),
            "https://example.com/verify/123456".to_owned(),
            "https://example.com/verify/1234-5678".to_owned(),
            "https://example.com/verify?step=2&code=1234".to_owned(),
            "https://example.com/verify?step=2&amp;code=1234".to_owned(),
            "https://example.com/verify?resetToken=welcome".to_owned(),
            "/join?invite_key=blue".to_owned(),
            "https://ada:secret@example.com/".to_owned(),
            "mailto:stop-k3j9x2@example.com".to_owned(),
            "<div style=\"background:url(https://example.com/p/k3j9x2.png)\">".to_owned(),
            "{\"url\":\"https:\\/\\/example.com\\/r\\/k3j9x2\"}".to_owned(),
            "<base href=\"https://example.com/r/\"><a href=\"#x\">".to_owned(),
            "https://a7k2m9q4.example.com/".to_owned(),
            "</k3j9x2".to_owned(),
            "<a href=\"</k3j9x2\">".to_owned(),
        ] {
            assert!(is_in(&mail, "example.com"), "{mail}");
        }
    }

    #[test]
    fn an_ordinary_mail_is_plain() {
        let page = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \
                    \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\
                    <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:o=\"urn:schemas-microsoft-com:office:office\"><head>\
                    <!--[if mso]><xml><o:OfficeDocumentSettings><o:AllowPNG/><o:PixelsPerInch>96</o:PixelsPerInch>\
                    </o:OfficeDocumentSettings></xml><![endif]-->\
                    <link href=\"https://fonts.googleapis.com/css2?family=Inter:wght@400;600&display=swap\" rel=\"stylesheet\">\
                    <meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\" />\
                    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\
                    <style>.button-primary-large { font: 14px/1.5 -apple-system, BlinkMacSystemFont, sans-serif; color: #1a2b3c }</style>\
                    </head><body style=\"margin:0;background-color:#f4f4f7\">\
                    <table width=\"600\" cellpadding=\"0\" bgcolor=\"#EAEAEC\"><tr><td><h1>Your order</h1 ><hr/>\
                    <a href=\"https://www.example.com/orders/10245\">View your order</a> &nbsp; &copy; 2026 \
                    <img src=\"https://cdn2.example.net/images/logo.png\" alt=\"\" /></td></tr></table></body></html>";
        for mail in [
            page,
            "Hello Ada,\n\nyour order 100245 is on its way. It comes on 24/12/2026, between 9 and/or 11.\n\n\
             https://www.example.com/orders/10245\n\nQuestions? ada99@example.com, +44 20 7946 0958",
            "Read more: https://example.com/blog/2026/12/25/what-is-new?page=2#comments",
            "https://example.com/blog/2026-12-25/",
            "https://example.com/בלוג/שלום",
            "http://127.0.0.1:8000/admin/mail-log",
            "Your code is 123456.",
        ] {
            assert!(!is_in(mail, "127.0.0.1"), "{mail}");
        }
        assert!(!is_in("https://b2b4you99999.example/shop", "b2b4you99999.example"));
    }

    #[test]
    fn a_code_in_a_subject_is_left_out_of_it() {
        for (subject, left) in [
            ("Your code is 123456", "Your code is …"),
            ("123456 is your code", "… is your code"),
            ("[Acme] 123 456: your code", "[Acme] …: your code"),
            ("Code 123\u{a0}456\u{a0}789.", "Code …."),
            ("Your code: 123-456!", "Your code: …!"),
            ("G-123456 is your verification code", "… is your verification code"),
            ("Use A1B2C3 to sign in", "Use … to sign in"),
            ("Your code is k3j9-x2q7", "Your code is …"),
            ("您的验证码是123456，请勿告诉他人", "您的验证码是…，请勿告诉他人"),
            ("رمزك هو ١٢٣٤٥٦", "رمزك هو …"),
            ("Two codes, 123456 and 654321", "Two codes, … and …"),
        ] {
            assert_eq!(without_codes(subject), left, "{subject}");
        }
        for subject in [
            "",
            "Your order 10245 is on its way",
            "Invoice INV-2026-0042",
            "What is new in December 2026",
            "On 2026-12-25, 25.12.2026 and 25/12/2026",
            "Version 1.2.3-beta4 of the B2B-shop",
            "The 4th-quarter report",
            "Dec 24 2026, 10:30 to 12:45",
            "Ada, Bo und 3 weitere – 50% off…",
        ] {
            assert_eq!(without_codes(subject), subject);
        }
    }

    #[test]
    fn half_an_escape_is_read_without_a_fall() {
        for mail in [
            "</",
            "</h1",
            "</é>",
            "&",
            "&#",
            "&#x",
            "&#x110000;",
            "&#55296;",
            "%",
            "%2",
            "%zz",
            "&;",
            "é&é%é",
            "%C3",
            "&#48",
        ] {
            is_in(mail, "");
            is_in(&format!("https://example.com/{mail}"), "");
        }
        assert_eq!(entities("a&amp;b&#x41c&#66;&nbsp;&token=1"), "a&b\u{41c}B &token=1");
        assert_eq!(percents("%41%2f%"), "A/%");
    }
}
