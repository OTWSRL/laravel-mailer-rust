//! Whether a mail carries something that lets its reader in: a link to choose a new password, to
//! confirm an address, to accept an invitation.
//!
//! A package marks such a mail as [private](otwdesign_admin::mail::Private), and one that forgot
//! is recognised here, before its content is kept. Nobody can list what a token looks like, so
//! this lists what is plain: words, short numbers, dates and lengths. A link with anything else in
//! it counts as one that carries a token, and so does a long run of mixed letters and digits
//! wherever it stands. What it can't tell is a code without a link, `Your code is 123456`, and a link
//! whose secret looks like words. So it is a second wall and not the first: who is shown a subject or
//! a text at all is decided in [`Sight`](crate::sight::Sight).

use std::borrow::Cow;
use std::ops::Range;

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
const TELLING: [&str; 32] = [
    "access",
    "auth",
    "authcode",
    "code",
    "codigo",
    "confirm",
    "expires",
    "hash",
    "hmac",
    "invite",
    "jeton",
    "jwt",
    "key",
    "login",
    "magic",
    "nonce",
    "otp",
    "otpcode",
    "pass",
    "passcode",
    "password",
    "pin",
    "pwd",
    "reset",
    "secret",
    "session",
    "sig",
    "signature",
    "signin",
    "ticket",
    "token",
    "verification",
];

/// Words of a place in an address that lets somebody in: whatever stands behind it counts as a token.
const DOORS: [&str; 19] = [
    "activate",
    "activation",
    "auth",
    "confirm",
    "invitation",
    "invite",
    "join",
    "login",
    "magic",
    "onboarding",
    "password",
    "recover",
    "reset",
    "sign-in",
    "signin",
    "token",
    "unlock",
    "verification",
    "verify",
];

/// Such words where one of them is the whole place: `/code/48213`, and no `/code-of-conduct/en`.
const DOORS_ALONE: [&str; 11] = [
    "accept", "access", "code", "enter", "key", "otp", "register", "secret", "session", "sign-up", "signup",
];

/// The most words a door is written with. What has more is a title: `how-to-reset-your-password`.
const WORDS_OF_A_DOOR: usize = 4;

/// Pages behind a door that everybody has.
const PAGES: [&str; 14] = [
    "change", "comments", "contact", "edit", "email", "faq", "forgot", "help", "index", "new", "now", "settings",
    "success", "support",
];

/// What in HTML leads somewhere: an address stands behind it, however short, or what a button sends there.
const LEADS: [&str; 6] = ["href", "src", "action", "formaction", "url", "value"];

/// Files a page is made of. Their addresses often end in the time they were last changed, `?v=1613724589`.
const PARTS_OF_A_PAGE: [&str; 7] = [".css", ".gif", ".jpeg", ".jpg", ".png", ".svg", ".webp"];

/// Pictures that a mail holds itself.
const PICTURES: [&str; 5] = ["gif", "jpeg", "jpg", "png", "webp"];

/// What a mail puts in place of a picture that isn't kept.
const NOT_KEPT: &str = "(picture not kept)";

/// How much may be drawn in a mail out of what holds no words: the smallest square of dots that a camera reads has
/// 441 of them. One with a colour of its own counts as four, for a square can leave out the light ones and draw some
/// dark ones as one.
const MOST_DOTS: usize = 400;
const DOTS_OF_ONE_WITH_A_COLOUR: usize = 4;

/// How many letters that are blocks or dots may be in it.
const MOST_BLOCKS: usize = 100;

/// The longest value in a style or an attribute, in bytes, that isn't looked at. One that is longer and holds many
/// digits draws something by itself.
const LONGEST_VALUE: usize = 1_000;

/// Elements that change how a text looks, and don't end an address that goes on in them.
const LOOKS: [&str; 22] = [
    "a", "abbr", "b", "bdi", "bdo", "big", "code", "em", "font", "i", "ins", "kbd", "mark", "s", "samp", "small",
    "span", "strong", "sub", "sup", "u", "wbr",
];

/// Signs of an address that HTML can write by their names, and the blocks that it can.
const NAMED: [(&str, char); 20] = [
    ("amp", '&'),
    ("AMP", '&'),
    ("blk12", '▒'),
    ("blk14", '░'),
    ("blk34", '▓'),
    ("block", '█'),
    ("bsol", '\\'),
    ("colon", ':'),
    ("commat", '@'),
    ("equals", '='),
    ("lhblk", '▄'),
    ("lowbar", '_'),
    ("num", '#'),
    ("percnt", '%'),
    ("period", '.'),
    ("plus", '+'),
    ("quest", '?'),
    ("sol", '/'),
    ("uhblk", '▀'),
    ("UnderBar", '_'),
];

/// What an address in a mail ends at, beside a space, where it doesn't say itself where it ends.
const ENDS: [char; 10] = ['"', '\'', '<', '>', '(', ')', '`', '{', '}', ';'];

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
        .any(|run| run.len() >= LONG && !run.split(['-', '_']).all(|word| is_plain(word) || is_size(word)))
        || links(&content).any(|link| carries(link, own))
}

/// The pieces of the mail that can lead somewhere: what looks like an address, and what stands in
/// the place of one, `href="k3j9x2q7"`, with quotes and spaces or without.
fn links(content: &str) -> impl Iterator<Item = &str> {
    let leads = |name: &str| LEADS.iter().any(|one| name.eq_ignore_ascii_case(one));
    let (mut is_named, mut is_name) = (false, false);

    content
        .split(|letter: char| letter.is_whitespace() || ENDS.contains(&letter))
        .filter(move |chunk| {
            if chunk.is_empty() {
                return false;
            }
            let was_named = is_named;
            is_named = match chunk.strip_suffix('=') {
                Some("") => is_name,
                Some(name) => leads(name),
                None => false,
            };
            let in_one = chunk
                .split_once('=')
                .is_some_and(|(name, value)| !value.is_empty() && (leads(name) || (name.is_empty() && is_name)));
            is_name = leads(chunk);

            was_named || in_one || is_link(chunk)
        })
}

/// `content` as its reader's program reads it: an address goes on to where it ends there, the letters that HTML
/// and addresses write as numbers are letters again, and what the standards write is left out.
fn read(content: &str) -> String {
    let content = with_whole_values(&in_one_look(content));
    let mut content = without_closing_tags(&content);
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

    with_whole_addresses(&read)
}

/// `content` with each address in its text in one look: `https://example.com/in/<b>k3j9x2q7</b>` is read by whoever
/// copies it without the element.
fn in_one_look(content: &str) -> Cow<'_, str> {
    let ends = |letter: char| letter.is_whitespace() || matches!(letter, '"' | '\'' | '<' | '>');
    let mut read = String::new();
    let (mut kept, mut at) = (0, 0);
    let mut is_address = false;
    loop {
        // An address goes on to its end, over those that stand in it.
        let next = if is_address {
            content[at..].find(ends)
        } else {
            content[at..].find("://").map(|begins| begins + 3)
        };
        let Some(length) = next else { break };
        at += length;
        if !is_address {
            is_address = true;
        } else if let Some(after) = after_a_look(&content[at..]) {
            read.push_str(&content[kept..at]);
            at = content.len() - after.len();
            kept = at;
        } else {
            is_address = false;
        }
    }
    if kept == 0 {
        return Cow::Borrowed(content);
    }
    read.push_str(&content[kept..]);

    Cow::Owned(read)
}

/// What comes after the element's beginning or end that `rest` begins with, if it only changes how a text looks.
fn after_a_look(rest: &str) -> Option<&str> {
    let tag = rest.strip_prefix('<')?;
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let name = tag.find(|letter: char| !letter.is_ascii_alphanumeric())?;
    if !LOOKS.iter().any(|look| tag[..name].eq_ignore_ascii_case(look)) {
        return None;
    }
    // A `>` in an attribute's value ends no element. One that doesn't end is looked at so far and no further.
    let mut quote = None;
    let (end, _) = tag[name..]
        .char_indices()
        .take(LONGEST_VALUE)
        .find(|&(_, letter)| match quote {
            Some(one) => {
                quote = quote.filter(|_| letter != one);
                false
            }
            None => {
                quote = Some(letter).filter(|one| matches!(one, '"' | '\''));
                letter == '>'
            }
        })?;

    Some(&tag[name + end + 1..])
}

/// `address` in one piece: with `~` for what would end one that stands in a text.
fn in_one_piece(address: &str) -> impl Iterator<Item = char> {
    let ends = |letter: char| letter.is_whitespace() || ENDS.contains(&letter);

    address
        .chars()
        .map(move |letter| if ends(letter) { '~' } else { letter })
}

/// `content` with the values that lead somewhere in one piece each. A program that reads HTML goes on to the
/// quote a value began with, over every space and sign in it, and leaves its tabs and line ends out.
fn with_whole_values(content: &str) -> String {
    let mut read = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find('=') {
        let (before, after) = (&rest[..at], &rest[at + 1..]);
        let name = before.trim_end();
        let name = &name[name
            .trim_end_matches(|letter: char| letter.is_ascii_alphanumeric())
            .len()..];
        read.push_str(&rest[..=at]);
        rest = after;
        if !LEADS.iter().any(|one| name.eq_ignore_ascii_case(one)) {
            continue;
        }
        let value = after.trim_start();
        let (value, next) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split_once(quote).unwrap_or((&value[1..], "")),
            _ => value.split_at(
                value
                    .find(|letter: char| letter.is_whitespace() || letter == '>')
                    .unwrap_or(value.len()),
            ),
        };
        let value = entities(value).replace(['\t', '\r', '\n'], "");
        read.push('"');
        read.extend(in_one_piece(&value));
        read.push('"');
        rest = next;
    }
    read.push_str(rest);

    read
}

/// `content` with the addresses in its text in one piece each: a mail program makes a link of all of it, up to a
/// space, to a sign that no address holds, or to the other half of what the address stands in.
fn with_whole_addresses(content: &str) -> String {
    let mut read = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find("://") {
        let before = &rest[..at];
        let scheme = before
            .trim_end_matches(|letter: char| letter.is_ascii_alphabetic())
            .len();
        let half = match before[..scheme].chars().next_back() {
            Some('(') => ')',
            Some('[') => ']',
            Some('{') => '}',
            Some('\'') => '\'',
            _ => '"',
        };
        let address = &rest[scheme..];
        let end = address
            .find(|letter: char| letter.is_whitespace() || matches!(letter, '"' | '<' | '>' | '`') || letter == half)
            .unwrap_or(address.len());
        read.push_str(&before[..scheme]);
        read.extend(in_one_piece(&address[..end]));
        rest = &address[end..];
    }
    read.push_str(rest);

    read
}

/// `content` without the pictures it holds itself. They are long, and one may be the square of dots that signs its reader
/// in: nobody but a camera reads it. Nothing is left of what draws one out of elements, letters or a style.
pub(crate) fn without_pictures(content: &str) -> Cow<'_, str> {
    if draws(content) {
        return Cow::Owned(NOT_KEPT.to_owned());
    }

    match without_drawings(content) {
        Cow::Borrowed(content) => without_data(content),
        Cow::Owned(content) => Cow::Owned(without_data(&content).into_owned()),
    }
}

/// Whether so much of `content` holds no words that it may be a picture.
fn draws(content: &str) -> bool {
    let content = entities(content);
    let is_block =
        |letter: &char| matches!(letter, '\u{2580}'..='\u{259f}' | '\u{2801}'..='\u{28ff}' | '\u{1fb00}'..='\u{1fbff}');
    if content.chars().filter(is_block).count() > MOST_BLOCKS {
        return true;
    }
    if !content.contains('<') {
        return false;
    }
    let is_a_drawing = |value: &str| {
        let digits = value.bytes().filter(u8::is_ascii_digit).count();

        value.len() > LONGEST_VALUE && digits * 8 > value.len()
    };
    if content.split(['<', '>', '"', '\'', ';', '{', '}']).any(is_a_drawing) {
        return true;
    }
    let mut elements = content.split('<').skip(1).peekable();
    let mut dots = 0;
    while let Some(element) = elements.next() {
        dots += dots_of(element, elements.peek().copied().unwrap_or("/"));
    }

    dots > MOST_DOTS
}

/// What `element`, a tag without its `<` and the text behind it, counts for in a drawing. `next` is the one after it.
fn dots_of(element: &str, next: &str) -> usize {
    let (tag, text) = element.split_once('>').unwrap_or((element, ""));
    let name = tag
        .find(|letter: char| !letter.is_ascii_alphanumeric())
        .map_or(tag, |end| &tag[..end]);
    let is = |name: &str, one: &str| {
        name.get(..one.len())
            .is_some_and(|begins| begins.eq_ignore_ascii_case(one))
    };
    if name.eq_ignore_ascii_case("img") {
        return DOTS_OF_ONE_WITH_A_COLOUR;
    }
    let is_cell = |name: &str| is(name, "td") || is(name, "th");
    // Nobody has to write the end of a cell.
    let ends = next.starts_with(['/', '!']) || (is_cell(name) && (is_cell(next) || is(next, "tr")));
    if name.is_empty() || !ends {
        return 0;
    }
    let text = text.trim();
    let tag = tag.to_ascii_lowercase();
    // A letter can have the colour of what it stands on.
    if ["background", "bgcolor", "class"].iter().any(|one| tag.contains(one)) && text.chars().nth(1).is_none() {
        return DOTS_OF_ONE_WITH_A_COLOUR;
    }

    usize::from(text.is_empty())
}

/// `content` without what an `<svg>` in it draws.
fn without_drawings(content: &str) -> Cow<'_, str> {
    let small = content.to_ascii_lowercase();
    if !small.contains("<svg") {
        return Cow::Borrowed(content);
    }
    let mut read = String::new();
    let mut kept = 0;
    let mut deep = 0;
    for (at, _) in small.match_indices("svg") {
        if small[..at].ends_with('<') {
            if deep == 0 {
                read.push_str(&content[kept..at - 1]);
                read.push_str(NOT_KEPT);
            }
            deep += 1;
        } else if deep > 0 && small[..at].ends_with("</") {
            deep -= 1;
            kept = small[at..].find('>').map_or(content.len(), |end| at + end + 1);
        }
    }
    // One that doesn't end goes on to the end of the mail.
    if deep == 0 {
        read.push_str(&content[kept..]);
    }

    Cow::Owned(read)
}

/// `content` without the pictures whose files it holds.
fn without_data(content: &str) -> Cow<'_, str> {
    const BEGINS: &str = "data:image/";
    if !content.contains(BEGINS) {
        return Cow::Borrowed(content);
    }
    let is_of_one = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '/' | '=');
    let mut read = String::new();
    let mut parts = content.split(BEGINS);
    read.push_str(parts.next().unwrap_or_default());
    for part in parts {
        let data = part
            .split_once(";base64,")
            .filter(|(kind, _)| PICTURES.contains(kind))
            .map(|(_, data)| data.trim_start_matches(is_of_one));
        match data {
            Some(after) => {
                read.push_str(NOT_KEPT);
                read.push_str(after);
            }
            None => {
                read.push_str(BEGINS);
                read.push_str(part);
            }
        }
    }

    Cow::Owned(read)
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

/// `&#x2F;`, `&#47;` and `&sol;` as the letter they stand for, and a name that says nothing here as a space.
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
                let stands_for = || NAMED.iter().find(|(one, _)| *one == &named[..name]);
                (1 + name, ends.then(|| stands_for().map_or(' ', |(_, letter)| *letter)))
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

/// `text` with the letters that addresses, HTML and programs write as numbers written out: `%73`, `&#115;`,
/// `\u0073`, `\x73`.
pub(crate) fn written_out(text: &str) -> String {
    let mut read = entities(text);
    for _ in 0..3 {
        let again = escapes(&percents(&read));
        if again == read {
            break;
        }
        read = again;
    }

    read
}

/// `\u002F` and `\x2F` as the letter they stand for.
fn escapes(text: &str) -> String {
    let mut read = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        read.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let length = match rest.chars().next() {
            Some('u') => 4,
            Some('x') => 2,
            _ => continue,
        };
        let digits = rest.get(1..=length);
        let letter = digits
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .and_then(char::from_u32);
        if let Some(letter) = letter {
            read.push(letter);
            rest = &rest[length + 1..];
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
                // A space or a quote that was written so stood inside an address, and ends none.
                let ends = byte.is_ascii_whitespace() || ENDS.contains(&char::from(byte));
                read.push(if ends { b'~' } else { byte });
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
/// from where the reader is, with or without its `https://`. Or the rest of one behind a sign that ended it here and
/// doesn't in a mail program: `Hara&token=k3j9x2q7`, `token=k3j9x2q7`.
fn is_link(chunk: &str) -> bool {
    chunk.contains(['/', '?', '\\'])
        || chunk.contains("www.")
        || chunk.contains("mailto:")
        || (chunk.contains('&') && chunk.contains('='))
        || chunk
            .split_once('=')
            .is_some_and(|(name, value)| !value.is_empty() && is_telling(name))
}

fn carries(chunk: &str, own: &str) -> bool {
    // A number to call is known to whoever has it.
    if let Some(number) = chunk.strip_prefix("tel:")
        && number.len() <= 24
        && !number.contains(|letter: char| !(letter.is_ascii_digit() || matches!(letter, '+' | '-' | '.')))
    {
        return false;
    }
    let (place, rest) = match chunk.split_once("//") {
        Some((before, after)) => {
            // An address that carries another one: what stands in front of that is read as well. The
            // name of a scheme alone is none.
            let before = before.strip_suffix(':').unwrap_or(before);
            if before.contains(['/', '\\', '?', '#', '=']) && carries(before, own) {
                return true;
            }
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

    if is_behind_a_door(rest) {
        return true;
    }

    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let is_part_of_a_page = PARTS_OF_A_PAGE.iter().any(|end| path.ends_with(end));
    rest.split(['/', '\\', '?', '&', '#', ',', '|']).any(|part| {
        if is_part_of_a_page && is_version(part) {
            return false;
        }
        let telling = part
            .split_once(['=', ':'])
            .is_some_and(|(name, value)| !value.is_empty() && is_telling(name));

        telling
            || is_code(part)
            || !part
                .split(|letter: char| !letter.is_alphanumeric())
                .all(|word| is_plain(word) || is_length(word) || (is_part_of_a_page && is_size(word)))
    })
}

/// Whether something stands behind a door in `rest`, an address without its host: a step of the path, or what the
/// query or the end of the address says without a name.
fn is_behind_a_door(rest: &str) -> bool {
    let mut was_door = false;

    rest.split(['/', '\\', '?', '&', '#', ':', '~'])
        .filter(|step| !step.is_empty() && !step.contains('='))
        .any(|step| {
            if is_door(step) {
                was_door = true;
                return false;
            }
            // A language or a country is written with two letters.
            let is_page = PAGES.iter().any(|page| step.eq_ignore_ascii_case(page))
                || (step.len() <= 2 && step.bytes().all(|byte| byte.is_ascii_alphabetic()));

            was_door && !is_page
        })
}

/// Whether `step`, one of the names between the strokes of an address, is a door: `login`, `reset-password`,
/// `verifyEmail`.
fn is_door(step: &str) -> bool {
    let words = words_of(step);
    let words: Vec<&str> = words.split_whitespace().collect();
    let is_whole = |doors: &[&str]| doors.iter().any(|door| step.eq_ignore_ascii_case(door));

    is_whole(&DOORS)
        || is_whole(&DOORS_ALONE)
        || (words.len() <= WORDS_OF_A_DOOR && words.iter().any(|word| DOORS.contains(word)))
}

/// Whether `part` is when a file was changed last, or its number: `v=1613724589`.
fn is_version(part: &str) -> bool {
    part.split_once('=').is_some_and(|(name, value)| {
        ["v", "ver", "version"].contains(&name)
            && value.len() <= 10
            && value.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
    })
}

/// Whether `name`, the name of a value in an address, says that the value is a token. A name of
/// several words says it with any of them: `reset_password_token`, `accessToken`.
fn is_telling(name: &str) -> bool {
    TELLING.contains(&name.to_ascii_lowercase().as_str())
        || words_of(name).split_whitespace().any(|word| TELLING.contains(&word))
}

/// The words of `name` in small letters, with spaces between them: `reset_password_token`, `accessToken`,
/// `HTMLToken`.
fn words_of(name: &str) -> String {
    let mut words = String::with_capacity(name.len() + 4);
    let mut before = None;
    let mut letters = name.chars().peekable();
    while let Some(letter) = letters.next() {
        let begins = |other: Option<char>| other.is_some_and(|other| other.is_ascii_lowercase());
        if letter.is_ascii_uppercase() && (begins(before) || begins(letters.peek().copied())) {
            words.push(' ');
        }
        words.push(if letter.is_ascii_alphanumeric() {
            letter.to_ascii_lowercase()
        } else {
            ' '
        });
        before = Some(letter);
    }

    words
}

/// `subject` with `…` in the place of what may be a code: six digits or more, whatever signs and
/// spaces stand between them, and a run of letters and digits that is no word.
///
/// A code mostly stands in the subject, and one in a mail that nobody marked as private would be in
/// the log. This finds the most of them and not all: who is shown a subject at all is decided in
/// [`Sight`](crate::sight::Sight).
pub(crate) fn without_codes(subject: &str) -> String {
    let mut codes = numbers(subject);
    codes.extend(odd_runs(subject));
    codes.sort_unstable_by_key(|code| code.start);

    let mut read = String::with_capacity(subject.len());
    let mut done = 0;
    for code in codes {
        if code.start >= done {
            read.push_str(&subject[done..code.start]);
            read.push('…');
        }
        done = done.max(code.end);
    }
    read.push_str(&subject[done..]);

    read
}

/// A run of digits in a subject: where it stands, how many they are, and its number when that is
/// short.
struct Group {
    at: Range<usize>,
    length: usize,
    number: u32,
}

/// Where the digits of `subject` that no letter parts come to six or more, without the dates, the
/// times and the amounts among them.
fn numbers(subject: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut is_in_group = false;
    let mut end = |groups: &mut Vec<Group>| {
        let left = without_dates(subject, groups);
        if left.iter().map(|group| group.length).sum::<usize>() >= 6
            && let (Some(first), Some(last)) = (left.first(), left.last())
        {
            found.push(first.at.start..last.at.end);
        }
        groups.clear();
    };
    for (at, letter) in subject.char_indices() {
        if letter.is_numeric() {
            let after = at + letter.len_utf8();
            let digit = letter.to_digit(10).unwrap_or_default();
            match groups.last_mut().filter(|_| is_in_group) {
                Some(group) => {
                    group.at.end = after;
                    group.length += 1;
                    group.number = group.number.saturating_mul(10).saturating_add(digit);
                }
                None => groups.push(Group {
                    at: at..after,
                    length: 1,
                    number: digit,
                }),
            }
            is_in_group = true;
        } else {
            is_in_group = false;
            if letter.is_alphabetic() {
                end(&mut groups);
            }
        }
    }
    end(&mut groups);

    found
}

/// `groups` without those that are a date, a year, a time or an amount of money.
fn without_dates<'a>(subject: &str, groups: &'a [Group]) -> Vec<&'a Group> {
    let is_year = |group: &Group| group.length == 4 && (1900..2100).contains(&group.number);
    let is_part = |group: &Group| group.length <= 2 && (1..=31).contains(&group.number);
    let between = |one: &Group, other: &Group| &subject[one.at.end..other.at.start];
    let is_joined = |one: &Group, other: &Group| matches!(between(one, other), "-" | "/" | "." | " " | ", " | ". ");
    let mut left = Vec::with_capacity(groups.len());
    let mut at = 0;
    while at < groups.len() {
        let rest = &groups[at..];
        let plain = match rest {
            [year, month, day, ..]
                if is_year(year)
                    && is_part(month)
                    && is_part(day)
                    && is_joined(year, month)
                    && is_joined(month, day) =>
            {
                3
            }
            [day, month, year, ..]
                if is_year(year)
                    && is_part(month)
                    && is_part(day)
                    && is_joined(day, month)
                    && is_joined(month, year) =>
            {
                3
            }
            [hour, minute, ..]
                if minute.length == 2
                    && hour.length <= 2
                    && hour.number < 24
                    && minute.number < 60
                    && between(hour, minute) == ":" =>
            {
                2
            }
            [year, ..] if is_year(year) => 1,
            _ => money(subject, rest),
        };
        if plain == 0 {
            left.push(&groups[at]);
        }
        at += plain.max(1);
    }

    left
}

/// How many of the first `groups` are one amount of money, with its sign on one side: `€1,250.00`.
fn money(subject: &str, groups: &[Group]) -> usize {
    let is_sign = |letter: Option<char>| letter.is_some_and(|letter| "$€£¥₹₪₺₽₩".contains(letter));
    let mut count = 1;
    while let [last, next] = &groups[count - 1..groups.len().min(count + 1)]
        && matches!(&subject[last.at.end..next.at.start], "." | ",")
        && matches!(next.length, 2 | 3)
    {
        count += 1;
    }
    let Some(last) = groups.get(count - 1) else {
        return 0;
    };
    let before = subject[..groups[0].at.start].trim_end().chars().next_back();
    let after = subject[last.at.end..].trim_start().chars().next();

    if is_sign(before) || is_sign(after) { count } else { 0 }
}

/// Where the runs of letters, digits and signs without a space stand in `subject` that are no word:
/// `A1B2C3`, `k3j9-x2q7`, `Kx7!pQ2z`, `QWKZPL`.
fn odd_runs(subject: &str) -> Vec<Range<usize>> {
    let is_of_run = |letter: char| letter.is_ascii_graphic() && !matches!(letter, '(' | ')' | '[' | ']' | '"' | '/');
    let mut found = Vec::new();
    let mut rest = 0;
    while let Some(start) = subject[rest..].find(is_of_run).map(|at| rest + at) {
        let end = subject[start..]
            .find(|letter| !is_of_run(letter))
            .map_or(subject.len(), |length| start + length);
        let run = subject[start..end].trim_matches(|letter: char| !letter.is_ascii_alphanumeric());
        if is_odd(run) {
            let start = start + subject[start..end].find(run).unwrap_or_default();
            found.push(start..start + run.len());
        }
        rest = end;
    }

    found
}

fn is_odd(run: &str) -> bool {
    let words = || run.split(|letter: char| !letter.is_ascii_alphanumeric());
    let length = |word: &str| word.chars().count();
    if !run.contains(|letter: char| letter.is_ascii_alphabetic()) {
        return false;
    }
    let has_digit = run.contains(|letter: char| letter.is_ascii_digit());
    let odd: usize = words()
        .filter(|word| !is_plain(word) && !is_plain_label(word))
        .map(length)
        .sum();
    if has_digit && odd >= 6 {
        return true;
    }
    // `A1-B2-C3`: how often a letter follows a digit or the other way round.
    let signs: Vec<bool> = run
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|letter| letter.is_ascii_digit())
        .collect();
    if signs.windows(2).filter(|two| two[0] != two[1]).count() >= 4 {
        return true;
    }
    // Nobody can say `QWKZPL` or `BCDF-482`. The numbers of a date or of a version are no part of it.
    let is_said = |word: &str| word.contains(['a', 'e', 'i', 'o', 'u', 'A', 'E', 'I', 'O', 'U']);
    let letters: usize = words()
        .map(|word| word.chars().filter(char::is_ascii_alphabetic).count())
        .sum();
    let unsaid: usize = words()
        .filter(|word| !is_said(word) && !(word.len() == 4 && (word.starts_with("19") || word.starts_with("20"))))
        .map(length)
        .sum();

    letters >= 4 && !words().any(is_said) && unsaid >= 6
}

/// What stands between the groups of one number in an address.
const SEPARATORS: [char; 3] = ['-', '_', '.'];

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

/// Whether the digits `number` are a date without anything between its parts: `20261225`.
fn is_date(number: &str) -> bool {
    let is_in = |part: Option<&str>, among: std::ops::RangeInclusive<u32>| {
        part.and_then(|part| part.parse().ok())
            .is_some_and(|part: u32| among.contains(&part))
    };

    number.len() == 8
        && is_in(number.get(..4), 1900..=2099)
        && is_in(number.get(4..6), 1..=12)
        && is_in(number.get(6..), 1..=31)
}

/// Whether `word`, letters and digits with nothing between them, says nothing: a word in small or
/// capital letters or with a capital in front, a short number or a date, or a word with a year behind it.
fn is_plain(word: &str) -> bool {
    let name = word.trim_end_matches(|letter: char| letter.is_ascii_digit());
    let year = &word[name.len()..];
    if !name.is_empty() && year.len() == 4 && (year.starts_with("19") || year.starts_with("20")) {
        return is_plain(name);
    }
    if word.is_empty() || word.chars().all(|letter| !letter.is_ascii()) {
        return true;
    }
    if word.bytes().all(|byte| byte.is_ascii_digit()) {
        return word.len() <= LONGEST_NUMBER || is_date(word);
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

/// Whether `word` is how large a picture is: `1024x683`, `600x`.
fn is_size(word: &str) -> bool {
    word.split_once('x').is_some_and(|(width, height)| {
        !width.is_empty()
            && [width, height]
                .iter()
                .all(|side| side.len() <= 4 && side.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn is_length(word: &str) -> bool {
    // `logo@2x.png` is a picture for a fine screen.
    if matches!(word, "2x" | "3x") {
        return true;
    }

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
            // What was escaped inside an address ends none.
            "https://example.com/login?name=Ada%20Lovelace&code=482913".to_owned(),
            "https://example.com/login?name=O%27Hara&token=welcome".to_owned(),
            "<a href='https://example.com/login?name=%22Ada%22%3Bx&amp;code=48213'>".to_owned(),
            // Nor does what nobody escaped: a program that reads HTML goes on to the quote the address began with.
            "<a href=\"https://example.com/in?name=O'Hara&token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/in?name=Ada Lovelace&code=4829\">".to_owned(),
            "<a href=\"https://example.com/in?n=(Ada)&token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/in?n={x}&token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/in?n=<Ada>&token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/in?a=1;token=k3j9x2q7\">".to_owned(),
            "<a href='https://example.com/in?n=\"Ada\"&token=k3j9x2q7'>".to_owned(),
            "<a href = 'https://example.com/welcome to us/k3j9x2q7'>".to_owned(),
            "<a href=https://example.com/in?n='x'&token=k3j9x2q7>".to_owned(),
            "<a href=\"https://example.com/in?n=&#39;x&#39;&token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/a\n?token=k3j9x2q7\">".to_owned(),
            "<a href=\"https://example.com/in?to&#9;ken=welcome\">".to_owned(),
            "<img src=\"https://example.com/a b&code=4829\">".to_owned(),
            "<a href=\"https://example.com/in?n=O'Hara&token=k3j9x2q7".to_owned(),
            "See https://example.com/in?name=(Ada)&token=k3j9x2q7 today".to_owned(),
            "See https://example.com/in?name=O'Hara;token=k3j9x2q7 today".to_owned(),
            // Without the scheme, or in signs of its own, an address goes on behind a sign that may end one.
            "example.com/in?name=O'Hara&token=k3j9x2q7".to_owned(),
            "/in?name=O'Hara&token=k3j9x2q7".to_owned(),
            "/in?name=O'Hara&x=k3j9x2q7".to_owned(),
            "myapp:in?name=O'Hara&token=k3j9x2q7".to_owned(),
            "example.com/in?a=1;token=welcome".to_owned(),
            "(https://example.com/in?n=(Ada)&token=k3j9x2q7)".to_owned(),
            "[Sign in](https://example.com/in?n=(Ada)&token=k3j9x2q7)".to_owned(),
            "'https://example.com/in?name=O'Hara&token=k3j9x2q7'".to_owned(),
            "https://example.com/in?name=Ada Bianchi&token=k3j9x2q7".to_owned(),
            "<form action=\"https://example.com/in\"><input name=\"token\" value=\"k3j9x2q7\">".to_owned(),
            "<button name=t value=k3j9x2q7>Sign in</button>".to_owned(),
            // And what stands in front of an address inside an address is one.
            "example.com/login/k3j9x2q7?next=https://example.com/".to_owned(),
            "/login/k3j9x2q7?next=https://example.com/".to_owned(),
            "myapp:login?code=482913&next=https://example.com/".to_owned(),
            "<a href=\"k3j9x2q7\">".to_owned(),
            "<a HREF='#login=welcome'>".to_owned(),
            "https://example.com/in?passcode=48213".to_owned(),
            // Behind a door everything is a key, also a word or a short number.
            "https://example.com/login/48213".to_owned(),
            "https://example.com/login/4821/9081".to_owned(),
            "https://example.com/en/reset-password/welcome".to_owned(),
            "https://example.com/Invite/QWKZPLMTXV?lang=en".to_owned(),
            "/verify/20261225".to_owned(),
            // However the door is written, and by whatever sign the key hangs on it.
            "https://example.com/#/login/kqzvxjwbplmr".to_owned(),
            "https://example.com/app#/invite/48213".to_owned(),
            "https://example.com/login?kqzvxjwbplmr".to_owned(),
            "https://example.com/login.php?48213".to_owned(),
            "https://example.com/login#kqzvxjwbplmr".to_owned(),
            "https://example.com/login;kqzvxjwbplmr".to_owned(),
            "https://example.com/login:kqzvxjwbplmr".to_owned(),
            "https://example.com/?go=/login/48213".to_owned(),
            "https://example.com/resetPassword/kqzvxjwbplmr".to_owned(),
            "https://example.com/magicLink/kqzvxjwbplmr".to_owned(),
            "https://example.com/RESET-PASSWORD/kqzvxjwbplmr".to_owned(),
            "https://example.com/in?HTMLToken=welcome".to_owned(),
            "https://example.com/in?X_TOKEN=welcome".to_owned(),
            "https://example.com/accept/kqzvxjwbplmr".to_owned(),
            "https://example.com/register/kqzvxjwbplmr".to_owned(),
            "https://example.com/sign-up/kqzvxjwbplmr".to_owned(),
            "https://example.com/otp/48213".to_owned(),
            "https://example.com/session/kqzvxjwbplmr".to_owned(),
            "https://example.com/login/help/48213".to_owned(),
            // In every way HTML has to name an address.
            "<a href=k3j9x2q7>".to_owned(),
            "<a href = \"k3j9x2q7\">".to_owned(),
            "<a href =k3j9x2q7>".to_owned(),
            "<a href= 'k3j9x2q7'>".to_owned(),
            "<button formaction=\"k3j9x2q7\">".to_owned(),
            "<meta http-equiv=refresh content=\"0; URL=k3j9x2q7\">".to_owned(),
            // What looks like the parts of a page and is none.
            "https://example.com/in?v=1613724589".to_owned(),
            "https://example.com/logo.png?v=k3j9x2".to_owned(),
            "https://example.com/qr/k3j9x2.png".to_owned(),
            "https://example.com/i/20261399".to_owned(),
            "tel:k3j9x2/7".to_owned(),
            // An address that is shown in several looks is read as one.
            "https://example.com/in/<b>k3j9x2q7</b>".to_owned(),
            "https://example.com/<span class=\"a>\">login</span>/<b style=\"color:red\">kqzvxjwbplmr</b>".to_owned(),
            "<p>https://example.com/<i></i><wbr>in?<code>token=welcome</code></p>".to_owned(),
            // A sign can be written by its name.
            "https:&sol;&sol;example.com&sol;in&sol;k3j9x2q7".to_owned(),
            "https://example.com/in&quest;token&equals;welcome".to_owned(),
            "example.com&sol;login&sol;kqzvxjwbplmr".to_owned(),
            "myapp:in&quest;a=1&AMP;token&equals;welcome".to_owned(),
            "myapp&colon;k3j9x2q7&sol;".to_owned(),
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
            "<img src=\"https://pictures.example.com/shop/logo@2x.png?v=1613724589\" style=\"width:120px\">",
            "<img src=\"https://pictures.example.com/IMG_20261225.jpg\">",
            "https://example.com/sale?utm_source=newsletter&utm_medium=email&utm_campaign=winter2026",
            "<a href=\"tel:+44-20-7946-0958\">Call us</a>",
            "Sign in at https://example.com/auth/login or https://example.com/login?lang=en",
            // A page about a door, and a page behind one that everybody has.
            "https://example.com/blog/how-to-reset-your-password/comments",
            "https://example.com/account/password/change",
            "https://example.com/login/help?lang=en",
            "https://example.com/join/us",
            "(See https://example.com/shop; it's open.) Don't miss <a href='https://example.com/a'>it</a>;",
            "<img src=\"(picture not kept)\">",
            // Forms that say what they do.
            "<input type=\"submit\" value=\"Track my order\"><input name=\"q\" value=\"red shoes\"><li value=\"3\">",
            "Sizes: S=34, M=38 & L=42. AT&T = a company, x=y&z.",
            "<img src=\"https://pictures.example.com/2026/12/photo-1024x683.jpg\">",
            "<style>@media(max-width:600px){.a{background:url(https://example.com/x.png);color:#334455}}</style>",
            "<style>.a{background:url('https://example.com/x.png');color:#334455}</style>",
            "<p>https://example.com/shop <b>Autumn</b> <b>https://example.com/</b><br>Bye</p>",
            "Fish &amp; chips&colon; 2 &plus; 1 &equals; 3, and&sol;or",
        ] {
            assert!(!is_in(mail, "127.0.0.1"), "{mail}");
        }
        assert!(!is_in("https://b2b4you99999.example/shop", "b2b4you99999.example"));
    }

    /// The smallest square of dots that a camera reads: 21 rows of 21, half of them dark.
    fn square(row: (&str, &str), dark: &str, light: &str) -> String {
        (0..21)
            .map(|down| {
                let dots: String = (0..21)
                    .map(|across| if (down * 7 + across * 5) % 3 < 2 { dark } else { light })
                    .collect();

                format!("{}{dots}{}", row.0, row.1)
            })
            .collect()
    }

    #[test]
    fn a_square_of_dots_is_a_picture_however_it_is_drawn() {
        let rows = ("<tr>", "</tr>");
        let lines = ("", "\n");
        let path = "M0 0h7v1H0zM2 3h1v4h-1z".repeat(60);
        for picture in [
            "<svg viewBox=\"0 0 21 21\"><path d=\"M0 0h7v7H0z\"/></svg>".to_owned(),
            "<SVG><svg><rect width=1/></svg><rect width=2/></SVG >".to_owned(),
            "<svg><rect width=1/>".to_owned(),
        ] {
            assert_eq!(
                without_pictures(&format!("<p>Hello</p>{picture}")),
                "<p>Hello</p>(picture not kept)",
                "{picture}"
            );
        }
        assert_eq!(
            without_pictures("<svg>1</svg><p>Hello</p><svg>2</svg>"),
            "(picture not kept)<p>Hello</p>(picture not kept)"
        );
        for drawn in [
            square(rows, "<td bgcolor=\"#000\"></td>", "<td></td>"),
            square(rows, "<td class=a>&nbsp;</td>", "<td>&nbsp;</td>"),
            square(rows, "<TD BGCOLOR=black><!-- --></TD>", "<TD></TD>"),
            square(rows, "<td style=background:#000>", "<td>"),
            square(rows, "<td>&#160;</td>", "<td> </td>"),
            square(("<div>", "</div>"), "<i style=\"background:#000\"></i>", ""),
            square(("<div>", "</div>"), "<b style=\"background:#000\">x</b>", ""),
            square(
                ("<div>", "</div>"),
                "<img src=\"https://example.com/black.gif\" width=4>",
                "",
            ),
            square(lines, "██", "  "),
            square(lines, "&#9608;", "&#x2591;"),
            square(lines, "&block;", " "),
            square(lines, "⣿", " "),
            format!("<div style=\"box-shadow:{}\"></div>", "5px 10px red,".repeat(200)),
            format!(
                "<style>.a{{box-shadow:{}}}</style><p class=a>",
                "5px 10px red,".repeat(200)
            ),
            format!("<div style=\"clip-path:path('{path}')\"></div>"),
            format!("<v:shape path=\"{path}\"></v:shape>"),
            format!("<p title='>' style=\"clip-path:path('{path}')\"></p>"),
        ] {
            assert_eq!(without_pictures(&drawn), "(picture not kept)", "{drawn}");
        }
        let svg = "M0%200h7v7H0z".repeat(80);
        let svg = format!("<img src=\"data:image/svg+xml,%3Csvg%3E%3Cpath%20d='{svg}'/%3E\">");
        assert!(
            is_in(&without_pictures(&svg), "example.com") || without_pictures(&svg) != svg,
            "{svg}"
        );

        // A table of numbers, stripes, a bar that says how far something is, spaces between the parts, and long texts.
        let numbers = square(rows, "<td style=\"background:#eee\">1,024.00</td>", "<td>2,048.00</td>");
        let bar = "<td bgcolor=green></td>".repeat(40);
        let spaces =
            "<table><tr><td height=\"20\" style=\"font-size:0\">&nbsp;</td></tr></table><p>Hello</p>".repeat(150);
        let pictures = "<td><img src=\"https://example.com/a.jpg\"></td><td>Shoes</td>".repeat(60);
        let words = "<p>We are open again, and all that you asked for in 2026 is here now.</p>".repeat(100);
        let long = format!(
            "<p>{}</p>",
            "We are open again and all that you asked for is here now ".repeat(100)
        );
        let hidden = format!("<div style=\"display:none\">{}</div>", "&zwnj;&nbsp;".repeat(300));
        let line = "─".repeat(60).repeat(10) + &"-".repeat(400);
        for plain in [numbers, bar, spaces, pictures, words, long, hidden, line] {
            assert!(matches!(without_pictures(&plain), Cow::Borrowed(_)), "{plain}");
        }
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
        for code in [
            "48 29 13",
            "4 8 2 9 1 3",
            "482–913",
            "482\u{2011}913",
            "482·913",
            "482,913",
            "482/913",
            "482:913",
            "482+913",
            "4829-13",
            "48-29-1377",
            "4829 13",
            "482) 913",
            "482_913",
            "48.29.13",
            "４８２９１３",
            "QWKZPL",
            "QWK-ZPL",
            "kqzvxjwb",
            "WXYZ48",
            "BCDF-482",
            "A1-B2-C3",
            "Kx7!pQ2z",
        ] {
            assert_eq!(
                without_codes(&format!("Use {code} to sign in")),
                "Use … to sign in",
                "{code}"
            );
            assert_eq!(without_codes(code), "…", "{code}");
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
            "Dec 24, 2026, 10:30 – 24.12.2026 9:15",
            "Ada, Bo und 3 weitere – 50% off…",
            "Your receipt for €1,250.00",
            "Rechnung über 1.250,00 € vom 24.12.2026",
            "URGENT: your invoice, FYI",
            "Re: HTML and CSS for the PDF",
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
            without_codes(mail);
            without_codes(&format!("é1{mail}2–{mail}３4 €{mail}5,678.90"));
        }
        assert_eq!(entities("a&amp;b&#x41c&#66;&nbsp;&token=1"), "a&b\u{41c}B &token=1");
        assert_eq!(percents("%41%2f%"), "A/%");
    }
}
