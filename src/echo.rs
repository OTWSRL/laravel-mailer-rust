//! What a service's words repeat of the mail it was handed. They are written down and read by people who aren't
//! shown the mail, and the service is another's code, which may pass on what its provider answered.

use std::ops::Range;

use crate::service::in_a_line;

/// Shorter words stand in half the sentences there are, and hold nothing.
const SHORTEST: usize = 4;

/// So short may a number be that is a word of its own in the subject: half of a code that is written `482 913`.
const SHORTEST_NUMBER: usize = 3;

/// As much of a subject is looked at. Nobody writes a code behind so many letters.
const LONGEST_SUBJECT: usize = 10_000;

/// What `words` may repeat.
pub(crate) struct Mail<'a> {
    pub(crate) subject: &'a str,
    pub(crate) texts: &'a [&'a str],
    /// Whether it has the private mark. Then a single word of its subject is too much. In another one a word that
    /// two sentences share is chance.
    pub(crate) is_private: bool,
}

/// `words` with a mark in place of what they repeat of `mail`: of its subject the codes and whatever is more than a
/// word, and of its texts what has the look of a code.
pub(crate) fn without(words: &str, mail: &Mail<'_>) -> String {
    let subject: String = mail.subject.chars().take(LONGEST_SUBJECT).collect();
    let subject = in_a_line(&subject);
    let words = if subject.chars().count() >= SHORTEST {
        words.replace(&subject, "…")
    } else {
        words.to_owned()
    };
    let parts: Vec<Part> = parts(&words).map(|range| Part::of(&words, range)).collect();
    let mut is_repeated: Vec<bool> = parts
        .iter()
        .map(|part| mail.texts.iter().any(|text| part.is_code_in(text)))
        .collect();
    let mut before: Option<Part> = None;
    for range in self::parts(&subject) {
        let known = Part::of(&subject, range);
        for (at, part) in parts.iter().enumerate() {
            if part.repeats_code(&known) || mail.is_private && part.is_word(&known) {
                is_repeated[at] = true;
            }
            if let (Some(before), Some(last)) = (&before, at.checked_sub(1))
                && part.bare == known.bare
                && parts[last].bare == before.bare
                && part.length + before.length >= SHORTEST * 2
            {
                is_repeated[last..=at].fill(true);
            }
        }
        before = Some(known);
    }

    let mut kept = String::with_capacity(words.len());
    let mut from = 0;
    for (part, _) in parts.iter().zip(is_repeated).filter(|(_, is_repeated)| *is_repeated) {
        kept.push_str(&words[from..part.range.start]);
        kept.push('…');
        from = part.range.end;
    }
    kept.push_str(&words[from..]);

    kept
}

/// A word, or a number with the signs between its groups.
struct Part<'a> {
    range: Range<usize>,
    text: &'a str,
    /// Its letters and digits, in small letters.
    bare: String,
    length: usize,
    has_digit: bool,
    /// Whether it has a capital that no sentence would give it.
    has_capitals: bool,
    /// Whether the text was cut here.
    is_cut: bool,
}

impl<'a> Part<'a> {
    fn of(all: &'a str, range: Range<usize>) -> Self {
        let text = &all[range.clone()];
        let bare: String = text
            .chars()
            .filter(|letter| letter.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();

        Self {
            length: bare.chars().count(),
            has_digit: text.contains(char::is_numeric),
            has_capitals: text.chars().skip(1).any(char::is_uppercase),
            is_cut: all[range.end..].starts_with('…'),
            range,
            text,
            bare,
        }
    }

    /// Whether it is the word `known` of a subject.
    fn is_word(&self, known: &Self) -> bool {
        self.length >= SHORTEST && self.bare == known.bare
    }

    /// Whether it says `known`, or a part of it, and that has the look of a code.
    fn repeats_code(&self, known: &Self) -> bool {
        if !(known.has_digit || known.has_capitals) {
            return false;
        }

        self.length >= SHORTEST_NUMBER && self.has_digit && self.bare == known.bare
            || self.length >= SHORTEST_NUMBER && self.is_cut && known.bare.starts_with(&self.bare)
            || self.length >= SHORTEST && self.has_digit && known.bare.contains(&self.bare)
            || known.length >= SHORTEST && self.bare.contains(&known.bare)
    }

    /// Whether it has the look of a code and stands in `text`.
    fn is_code_in(&self, text: &str) -> bool {
        if self.length < SHORTEST || !(self.has_digit || self.has_capitals) {
            return false;
        }
        let in_other_letters = || {
            self.has_digit
                && [self.text.to_lowercase(), self.text.to_uppercase(), self.bare.clone()]
                    .iter()
                    .any(|form| text.contains(form))
        };

        text.contains(self.text) || in_other_letters()
    }
}

/// The words of `text`. Groups of digits with one sign between them are one number: `482 913`, `12-34-56`.
fn parts(text: &str) -> impl Iterator<Item = Range<usize>> {
    let mut letters = text.char_indices().peekable();

    std::iter::from_fn(move || {
        let (start, mut last) = letters.find(|(_, letter)| letter.is_alphanumeric())?;
        let mut end = start + last.len_utf8();
        loop {
            let mut ahead = letters.clone();
            let mut next = ahead.next();
            if let Some((_, sign)) = next
                && last.is_numeric()
                && matches!(sign, ' ' | '-' | '.' | '\u{a0}')
            {
                next = ahead.next().filter(|(_, letter)| letter.is_numeric());
            }
            let Some((at, letter)) = next.filter(|(_, letter)| letter.is_alphanumeric()) else {
                return Some(start..end);
            };
            (last, end) = (letter, at + letter.len_utf8());
            letters = ahead;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST: &str = "The mail server doesn't take this address (SMTP 550).";

    fn of(subject: &str, is_private: bool, words: &str) -> String {
        let mail = Mail {
            subject,
            texts: &[],
            is_private,
        };

        without(words, &mail)
    }

    #[test]
    fn a_code_of_the_subject_goes_however_it_is_written() {
        for (subject, words, kept) in [
            ("Your code is 482913", "no: Your code is 482913.", "no: …."),
            ("Your code is 482913", "no: xx482913yy", "no: …"),
            ("Your code is 482913", "no: 4829-13", "no: …"),
            ("Your code is 482913", "no: 4829…", "no: ……"),
            ("Your code is 482 913", "no: 482913, 482, 913", "no: …, 482, 913"),
            ("Your code is KXWQ-PLRT", "no: kxwq-plrt", "no: …-…"),
            ("Your code is KXWQ-PLRT", "no: kxwqplrt", "no: …"),
            ("Your code is KXWQPLRT", "no: KXWQP…", "no: ……"),
            ("A 77", "no: 77", "no: 77"),
            ("", "no: nothing", "no: nothing"),
        ] {
            for is_private in [true, false] {
                assert_eq!(of(subject, is_private, words), kept, "{subject} / {words}");
            }
        }
    }

    #[test]
    fn a_word_is_chance_and_two_in_a_row_are_not() {
        for (subject, words, private, ordinary) in [
            ("Papers for Miller", "no: papers for MILLER", "no: … … …", "no: … … …"),
            ("Papers for Miller", "refused: miller", "refused: …", "refused: miller"),
            ("Örder von Müller", "no: MÜLLER", "no: …", "no: MÜLLER"),
            (
                "Order refused",
                "The shop refused it",
                "The shop … it",
                "The shop refused it",
            ),
            (
                "It is of the shop",
                "none of the mails",
                "none of the mails",
                "none of the mails",
            ),
        ] {
            assert_eq!(of(subject, true, words), private, "{subject} / {words}");
            assert_eq!(of(subject, false, words), ordinary, "{subject} / {words}");
        }
    }

    #[test]
    fn of_a_text_a_code_goes_and_no_word() {
        let text = "Hello Ada, the server says 482 913 or KXWQ. https://shop.test/reset/aB3dE6gH9 <b>HELLO</b>";
        for (words, kept) in [
            ("no: 482 913", "no: …"),
            ("no: KXWQ", "no: …"),
            ("no: aB3dE6gH9", "no: …"),
            ("no: aB3dE6", "no: …"),
            (LOST, LOST),
        ] {
            let mail = Mail {
                subject: "Hi",
                texts: &["", text],
                is_private: true,
            };
            assert_eq!(without(words, &mail), kept, "{words}");
        }
    }

    #[test]
    fn a_reason_stays_as_it_is_beside_an_ordinary_subject() {
        for subject in ["Order 550123 is on its way", "Welcome", "Reset your password", "SMS 5"] {
            for is_private in [true, false] {
                assert_eq!(of(subject, is_private, LOST), LOST, "{subject}");
            }
        }
    }
}
