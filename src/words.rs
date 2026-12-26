//! The words of a mail's HTML, which is all of it that the log shows. No element, no address and nothing of how it
//! looks is among them, so what may be read in it is only what stands there as text, and that is
//! [judged](crate::token) once more as such.
//!
//! It isn't what somebody saw who got the mail: a style can hide words, turn them round and add others.

use crate::service::is_plain;
use crate::token::entities;

/// Elements whose content no reader is shown. It has no elements in it, and goes on to the end of the one it began with.
const UNSEEN: [&str; 6] = ["iframe", "noembed", "noframes", "script", "style", "title"];

/// Elements whose content has no elements in it either, and is shown as it is written.
const WRITTEN: [&str; 3] = ["plaintext", "textarea", "xmp"];

/// Drawings and formulas. In them the others are elements like any other, up to the end of the drawing.
const DRAWN: [&str; 2] = ["math", "svg"];

/// Fields of a form that show nothing of their value.
const WITHOUT_WORDS: [&str; 8] = [
    "checkbox", "color", "file", "hidden", "image", "password", "radio", "range",
];

/// Stands where two links touch: no page shows it, and no text brings it.
const JOINT: char = '\0';

/// Elements that stand apart from what is before and behind them.
const PARAGRAPHS: [&str; 12] = [
    "blockquote",
    "dl",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ol",
    "p",
    "pre",
    "ul",
];

/// Elements that begin a line.
const LINES: [&str; 25] = [
    "address",
    "article",
    "aside",
    "body",
    "caption",
    "center",
    "dd",
    "details",
    "div",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "option",
    "section",
    "summary",
    "table",
    "tr",
];

/// A tag, as far as somebody who reads the words needs it.
struct Tag<'a> {
    name: String,
    is_end: bool,
    /// Whether it says itself that it has no content.
    is_empty: bool,
    /// What stands for a picture that isn't there, or in a field.
    text: &'a str,
}

/// What can be read of a page.
pub(crate) struct Words {
    /// In lines as its elements part them.
    pub(crate) shown: String,
    /// The addresses that go on from one link to the next beside it. Among the words the two are parted, as every page
    /// parts them by its style: `FacebookInstagram` is nothing that anybody wrote.
    pub(crate) across: Vec<String>,
}

/// The words of `html`.
pub(crate) fn of(html: &str) -> Words {
    let read = read(html);
    let across = read
        .split_whitespace()
        .filter(|word| word.contains(JOINT))
        .map(|word| word.replace(JOINT, ""))
        .filter(|word| word.contains('/'))
        .collect();

    Words {
        shown: read.replace(JOINT, " "),
        across,
    }
}

fn read(html: &str) -> String {
    let mut words = Reader::default();
    let mut drawings = 0_usize;
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        words.add(&rest[..at]);
        rest = &rest[at..];
        if let Some(text) = rest.strip_prefix("<![CDATA[").filter(|_| drawings > 0) {
            let (text, after) = text.split_once("]]>").unwrap_or((text, ""));
            words.add_as_written(text);
            rest = after;
        } else if let Some(after) = after_a_note(rest) {
            rest = after;
        } else if let Some((tag, after)) = tag(rest) {
            words.pass(&tag);
            rest = after;
            let name = tag.name.as_str();
            if DRAWN.contains(&name) {
                drawings = if tag.is_end {
                    drawings.saturating_sub(1)
                } else {
                    drawings + usize::from(!tag.is_empty)
                };
            } else if !tag.is_end && drawings == 0 && UNSEEN.contains(&name) {
                rest = from_the_end_of(name, rest);
            } else if !tag.is_end && drawings == 0 && WRITTEN.contains(&name) {
                let end = if name == "plaintext" {
                    ""
                } else {
                    from_the_end_of(name, rest)
                };
                let text = &rest[..rest.len() - end.len()];
                let has_names = name == "textarea";
                words.add_as_written(&if has_names { entities(text) } else { text.into() });
                rest = end;
            }
        } else {
            words.add("<");
            rest = &rest[1..];
        }
    }
    words.add(rest);

    words.words
}

/// What comes after the comment that `html` begins with, or after what a program that reads HTML takes for one.
fn after_a_note(html: &str) -> Option<&str> {
    if let Some(note) = html.strip_prefix("<!--") {
        if let Some(after) = note.strip_prefix('>').or_else(|| note.strip_prefix("->")) {
            return Some(after);
        }
        // Whichever sign comes first: to look for the one and then for the other reads the rest of the mail at each note.
        let end = note.match_indices('-').find_map(|(at, _)| {
            let end = &note[at..];

            end.strip_prefix("-->").or_else(|| end.strip_prefix("--!>"))
        });

        return Some(end.unwrap_or_default());
    }
    let is_one = html.starts_with("<!")
        || html.starts_with("<?")
        || (html.starts_with("</") && !html[2..].starts_with(|letter: char| letter.is_ascii_alphabetic()));

    is_one.then(|| html.split_once('>').map_or("", |(_, after)| after))
}

/// The tag that `html` begins with, and what comes after it. A `>` in the quotes of a value ends none.
fn tag(html: &str) -> Option<(Tag<'_>, &str)> {
    let is_space = |letter: char| letter.is_ascii_whitespace();
    let html = html.strip_prefix('<')?;
    let (is_end, html) = html.strip_prefix('/').map_or((false, html), |html| (true, html));
    if !html.starts_with(|letter: char| letter.is_ascii_alphabetic()) {
        return None;
    }
    let ends = |letter: char| is_space(letter) || matches!(letter, '/' | '>');
    let (name, mut rest) = html.split_at(html.find(ends).unwrap_or(html.len()));
    let mut tag = Tag {
        name: name.to_ascii_lowercase(),
        is_end,
        is_empty: false,
        text: "",
    };
    let mut shows = true;
    loop {
        let before = rest;
        rest = rest.trim_start_matches(|letter| is_space(letter) || letter == '/');
        let Some(first) = rest.chars().next() else {
            // It has no end, and nobody is shown it.
            return Some((tag, ""));
        };
        if first == '>' {
            tag.is_empty = before[..before.len() - rest.len()].ends_with('/');
            if !shows {
                tag.text = "";
            }
            return Some((tag, &rest[1..]));
        }
        // A `=` that nothing stands in front of begins a name.
        let after_first = &rest[first.len_utf8()..];
        let length = after_first
            .find(|letter| ends(letter) || letter == '=')
            .unwrap_or(after_first.len());
        let (named, after) = rest.split_at(first.len_utf8() + length);
        let Some(value) = after.trim_start_matches(is_space).strip_prefix('=') else {
            rest = after;
            continue;
        };
        let value = value.trim_start_matches(is_space);
        let (value, after) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split_once(quote).unwrap_or((&value[1..], "")),
            _ => value.split_at(
                value
                    .find(|letter| is_space(letter) || letter == '>')
                    .unwrap_or(value.len()),
            ),
        };
        let is = |element: &str, one: &str| tag.name == element && named.eq_ignore_ascii_case(one);
        if is("input", "type") {
            shows = !WITHOUT_WORDS.iter().any(|kind| value.eq_ignore_ascii_case(kind));
        } else if is("img", "alt") || is("input", "value") {
            tag.text = value;
        }
        rest = after;
    }
}

/// `html` from where the element `name` ends in it, or nothing of it when that is nowhere.
fn from_the_end_of<'a>(name: &str, html: &'a str) -> &'a str {
    html.match_indices("</")
        .map(|(at, _)| &html[at..])
        .find(|end| {
            let after = end[2..].get(name.len()..).unwrap_or_default();

            end[2..]
                .get(..name.len())
                .is_some_and(|one| one.eq_ignore_ascii_case(name))
                && after.starts_with(|letter: char| letter.is_ascii_whitespace() || matches!(letter, '/' | '>'))
        })
        .unwrap_or_default()
}

/// The words so far, and what parts them from the next one.
#[derive(Default)]
struct Reader {
    words: String,
    lines: usize,
    spaces: String,
    /// Whether its spaces and lines are the writer's own.
    is_as_written: bool,
    /// Whether a link ended and nothing came since.
    is_behind_a_link: bool,
}

/// Turns the letters behind it round, or says which way they go. Somebody who reads the words sees them as whoever got
/// the mail did.
const fn is_turning(letter: char) -> bool {
    matches!(letter, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

impl Reader {
    /// Adds a text that stands between two tags.
    fn add(&mut self, text: &str) {
        self.add_letters(&entities(text));
    }

    /// Adds a text that has nothing in it but letters, in the lines that it has.
    fn add_as_written(&mut self, text: &str) {
        let before = std::mem::replace(&mut self.is_as_written, true);
        self.add_letters(text);
        self.is_as_written = before;
    }

    fn add_letters(&mut self, text: &str) {
        for letter in text.chars() {
            if letter == '\n' && self.is_as_written {
                self.lines += 1;
                self.spaces.clear();
            } else if letter.is_whitespace() {
                self.space();
            } else if is_plain(letter) || is_turning(letter) {
                self.write(letter);
            }
        }
    }

    fn space(&mut self) {
        self.is_behind_a_link = false;
        if self.is_as_written || self.spaces.is_empty() {
            self.spaces.push(' ');
        }
    }

    fn write(&mut self, letter: char) {
        if self.words.is_empty() {
            self.lines = 0;
        }
        self.words.extend(std::iter::repeat_n('\n', self.lines.min(2)));
        let begins = self.words.is_empty() || self.lines > 0;
        if self.is_as_written || !begins {
            self.words.push_str(&self.spaces);
        }
        self.words.push(letter);
        self.lines = 0;
        self.spaces.clear();
        self.is_behind_a_link = false;
    }

    /// Goes past a `tag`.
    fn pass(&mut self, tag: &Tag<'_>) {
        let name = tag.name.as_str();
        if name == "br" {
            self.lines += 1;
        } else if PARAGRAPHS.contains(&name) {
            self.lines = self.lines.max(2);
        } else if LINES.contains(&name) {
            self.lines = self.lines.max(1);
        } else if matches!(name, "td" | "th") {
            self.space();
        } else if !tag.text.trim().is_empty() {
            self.space();
            self.add(tag.text);
            self.space();
        } else if matches!(name, "a" | "button") {
            if !tag.is_end && self.is_behind_a_link && self.lines == 0 {
                self.write(JOINT);
            }
            self.is_behind_a_link = tag.is_end;
        }
        if name == "pre" {
            self.is_as_written = !tag.is_end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_of_a_page_stand_in_its_lines() {
        let page = "<!DOCTYPE html><html><head><title>Order 7</title><style>p { color: red } </styles> b { } </style>\
                    <!--[if mso]><p>Outlook</p><![endif]--></head><body>\n<h1>Your order</h1>\n <p>Hello <b>A</b>da,<br>it is\n on \
                    its&nbsp;way.</p><table><tr><td>2</td><td>Red shoes</td></tr><tr><td>1</td><td>Hat &amp; scarf</td></tr>\
                    </table><img src=\"https://example.com/a.png\" alt='The \"Shop\"'><script>steal(\"</p>\")</script>\
                    <a href=\"https://example.com/in?token=k3j9\" title='>'>See it</a></body></html>";
        assert_eq!(
            of(page).shown,
            "Your order\n\nHello Ada,\nit is on its way.\n\n2 Red shoes\n1 Hat & scarf\nThe \"Shop\" See it"
        );
        assert_eq!(of("<pre>a  b\n  c\n\n\n\nd</pre>e  f").shown, "a  b\n  c\n\nd\n\ne f");
        assert_eq!(
            of("Caf&eacute; &euro;5 &ndash; &#8220;yes&#8221; &yuml;&frac12;&nbsp;&zwnj;").shown,
            "Café €5 – “yes” ÿ½"
        );
    }

    #[test]
    fn whatever_is_no_text_is_left_out_as_a_browser_leaves_it() {
        for (html, words) in [
            ("a < b <3 c", "a < b <3 c"),
            ("a<!-->b<!--->c<!-- d --!>e<!-- f -- > -->g", "abceg"),
            ("a<![if !mso]>b<![endif]>c<?php d ?>e</ f>g</>h", "abcegh"),
            ("a<b title='>' x=\"y>\">c</b>", "ac"),
            ("a<b title=it's>c</b>", "ac"),
            ("a<b =\">c</b>d", "acd"),
            ("a<b/title=x/>c", "ac"),
            ("a<img alt=b src=x>c<img ALT = 'd'/>e<img alt=' '>f", "a b c d ef"),
            ("a<style>b</STYLE >c<style>d", "ac"),
            ("a<b title='c>d", "a"),
            ("a<!-- b", "a"),
            ("a<", "a<"),
            ("<b>é</b><", "é<"),
            ("", ""),
            // What a browser shows of it all the same.
            ("a<svg><style></svg><p>b</p>", "a\n\nb"),
            (
                "a<svg><title>b</title><![CDATA[c<d>&amp;]]></svg><style>e</style>f",
                "abc<d>&amp;f",
            ),
            ("a<svg/><style>b</style>c<![CDATA[d>e", "ace"),
            ("a<textarea><!--</textarea>b", "a<!--b"),
            ("a <textarea>b\n c&amp;</TEXTAREA> d", "a b\n c& d"),
            (
                "a <xmp>&amp;<b></xmp>b<plaintext>c</plaintext>",
                "a &amp;<b>bc</plaintext>",
            ),
            (
                "<input value='a b'><input type=hidden value=c><input value=d type='Checkbox'><input>",
                "a b",
            ),
            ("<select><option>a<option>b</select>", "a\nb"),
        ] {
            assert_eq!(of(html).shown, words, "{html}");
        }
    }

    #[test]
    fn signs_that_nobody_sees_part_no_word() {
        let word = "a\u{200b}b&shy;c&#8203;d&zwnj;e&ZeroWidthSpace;f&NoBreak;g&NegativeThinSpace;h&#0;i\u{7}j<!-- -->k<wbr>l<o:p></o:p>m";
        assert_eq!(of(word).shown, "abcdefghijklm");
    }

    /// Whoever reads the words sees an order that whoever got the mail saw.
    #[test]
    fn a_text_that_is_turned_round_stays_turned_round() {
        let turned = "Pay to \u{202e}4321-8765\u{202c} now";
        assert_eq!(of(turned).shown, turned);
        assert_eq!(of("Pay to &rlm;a<b>&lrm;</b>").shown, "Pay to \u{200f}a\u{200e}");
    }

    #[test]
    fn links_side_by_side_are_words_of_their_own_and_an_address_goes_on() {
        for (html, shown, across) in [
            (
                "<a>Facebook</a><a href=x>Instagram</a><!-- --><A>X</A>",
                "Facebook Instagram X",
                "",
            ),
            ("<td><a><span>Men</span></a><span><a>Women</a></td>", "Men Women", ""),
            ("<a>Men</a>'s<a> shoes</a>", "Men's shoes", ""),
            ("<a>Men</a><br><a>Women</a>", "Men\nWomen", ""),
            (
                "See <a>https://b.example/in/</a><a>k3j9</a><button>x2q7</button> now",
                "See https://b.example/in/ k3j9 x2q7 now",
                "https://b.example/in/k3j9x2q7",
            ),
        ] {
            let words = of(html);
            assert_eq!(
                (words.shown.as_str(), words.across.concat().as_str()),
                (shown, across),
                "{html}"
            );
        }
    }

    /// What somebody writes to hold the reader up: each is read once.
    #[test]
    fn a_page_of_any_kind_is_read_in_no_time() {
        for piece in [
            "<",
            "<!--",
            "<!-- -->",
            "<!-- --!>",
            "<!-->",
            "<!x",
            "<style>x</style>",
            "<title></x>",
            "<style>",
            "</style",
            "<b title='",
            "<b a=",
            "&",
            "&#",
            "<img alt=<",
            "<pre> ",
            "<br>",
            "<svg>",
            "<svg><![CDATA[",
            "<textarea>",
            "</a><a>",
            "&thetasym;",
            "&nosuchname;",
        ] {
            let page = piece.repeat(200_000 / piece.len());
            let begun = std::time::Instant::now();
            assert!(of(&page).shown.len() <= page.len());
            assert!(begun.elapsed().as_secs() < 2, "{piece}: {:?}", begun.elapsed());
        }
    }
}
