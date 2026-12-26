//! The words of a mail's HTML, which is all of it that the log shows. No element, no address and nothing of how it
//! looks is among them, so what may be read in it is only what stands there as text, and that is
//! [judged](crate::token) once more as such.
//!
//! It isn't what somebody saw who got the mail: a style can hide words, and draw others.

use crate::service::is_plain;
use crate::token::entities;

/// Elements whose content no reader is shown. It has no elements in it, and goes on to the end of the one it began with.
const UNSEEN: [&str; 6] = ["iframe", "noembed", "noframes", "script", "style", "title"];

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
const LINES: [&str; 24] = [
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
    "section",
    "summary",
    "table",
    "tr",
];

/// A tag, as far as somebody who reads the words needs it.
struct Tag<'a> {
    name: String,
    is_end: bool,
    /// What stands for a picture that isn't there.
    alt: &'a str,
}

/// The words of `html`, in lines as its elements part them.
pub(crate) fn of(html: &str) -> String {
    let mut words = Words::default();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        words.add(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = after_a_note(rest) {
            rest = after;
        } else if let Some((tag, after)) = tag(rest) {
            words.pass(&tag);
            rest = after;
            if !tag.is_end && UNSEEN.contains(&tag.name.as_str()) {
                rest = from_the_end_of(&tag.name, rest);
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
        alt: "",
    };
    loop {
        rest = rest.trim_start_matches(|letter| is_space(letter) || letter == '/');
        let Some(first) = rest.chars().next() else {
            // It has no end, and nobody is shown it.
            return Some((tag, ""));
        };
        if first == '>' {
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
        if tag.name == "img" && named.eq_ignore_ascii_case("alt") {
            tag.alt = value;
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
struct Words {
    words: String,
    lines: usize,
    spaces: String,
    /// Whether its spaces and lines are the writer's own.
    is_as_written: bool,
}

impl Words {
    /// Adds a text that stands between two tags.
    fn add(&mut self, text: &str) {
        for letter in entities(text).chars() {
            if letter == '\n' && self.is_as_written {
                self.lines += 1;
                self.spaces.clear();
            } else if letter.is_whitespace() {
                self.space();
            } else if is_plain(letter) {
                self.write(letter);
            }
        }
    }

    fn space(&mut self) {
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
        } else if !tag.alt.trim().is_empty() {
            self.space();
            self.add(tag.alt);
            self.space();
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
            of(page),
            "Your order\n\nHello Ada,\nit is on its way.\n\n2 Red shoes\n1 Hat & scarf\nThe \"Shop\" See it"
        );
        assert_eq!(of("<pre>a  b\n  c\n\n\n\nd</pre>e  f"), "a  b\n  c\n\nd\n\ne f");
        assert_eq!(
            of("Caf&eacute; &euro;5 &ndash; &#8220;yes&#8221; &yuml;&frac12;&nbsp;&zwnj;"),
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
        ] {
            assert_eq!(of(html), words, "{html}");
        }
    }

    #[test]
    fn signs_that_nobody_sees_part_no_word() {
        let word =
            "a\u{200b}b&shy;c&#8203;d&zwnj;e&ZeroWidthSpace;f&NoBreak;g\u{202e}h&#0;i\u{7}j<!-- -->k<wbr>l<o:p></o:p>m";
        assert_eq!(of(word), "abcdefghijklm");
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
        ] {
            let page = piece.repeat(200_000 / piece.len());
            let begun = std::time::Instant::now();
            assert!(of(&page).len() <= page.len());
            assert!(begun.elapsed().as_secs() < 2, "{piece}: {:?}", begun.elapsed());
        }
    }
}
