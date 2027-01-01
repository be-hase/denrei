//! Characters that don't show, or that change the order of those around them, made to show in what
//! an approval is decided by (docs/spec/07-ios-app.md#characters-that-dont-show): what the user
//! reads is then what will run. Only what is shown changes; the Mac is told the request's digest.

use std::fmt::Write;

use icu_properties::CodePointSetData;
use icu_properties::props::{DefaultIgnorableCodePoint, ExtendedPictographic};
use serde_json::Value;

use crate::json::Object;

const JOINER: char = '\u{200d}';
const BLACK_FLAG: char = '\u{1f3f4}';
/// What makes a black flag that of England, Scotland or Wales, the only ones in use, as tags.
const REGIONS: [&str; 3] = ["gbeng", "gbsct", "gbwls"];

/// The emoji that Unicode joins, each with those that come after it: the neighbours in its list of
/// them (emoji-zwj-sequences.txt of Unicode 18), without the colors of the skin.
const JOINED: [(&str, &str); 27] = [
    (
        "👨👩🧑",
        "⚕⚖✈❤🌾🍳🍼🎓🎤🎨🏫🏭🐰💻💼🔧🔬🚀🚒🤝🦯🦰🦱🦲🦳🦼🦽🫯",
    ),
    ("🧑", "🎄🩰"),
    (
        "⛹🏃🏄🏊🏋🏌👮👯👰👱👳👷💁💂💆💇🕵🙅🙆🙇🙋🙍🙎🚣🚴🚵🚶🤦🤵🤷🤸🤹🤼🤽🤾🦸🦹🧍🧎🧏🧔🧖🧗🧘🧙🧚🧛🧜🧝🧞🧟",
        "♀♂",
    ),
    ("❤🐰💋🤝🫯", "👨👩🧑"),
    ("👨", "👨👩👦👧"),
    ("👩", "👩👦👧"),
    ("🧑", "🧑🧒"),
    ("👦", "👦"),
    ("👧", "👦👧"),
    ("🧒", "🧒"),
    ("♀♂🏃🚶🦯🦼🦽🧎", "➡"),
    ("❤", "💋🔥🩹"),
    ("🫱", "🫲"),
    ("🏳", "⚧🌈"),
    ("🏴", "☠"),
    ("🙂", "↔↕"),
    ("👁", "🗨"),
    ("😮", "💨"),
    ("😵", "💫"),
    ("😶", "🌫"),
    ("⛓", "💥"),
    ("🐈🐦", "⬛"),
    ("🐦", "🔥"),
    ("🐕", "🦺"),
    ("🐻", "❄"),
    ("🍋", "🟩"),
    ("🍄", "🟫"),
];

/// Marks such characters, and keeps whether there were any.
#[derive(Default)]
pub(crate) struct Unseen {
    pub found: bool,
}

impl Unseen {
    /// `text` with each of them as its code, `‹U+202E›`.
    pub(crate) fn text(&mut self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let flag = region(&chars[i..]);
            if flag > 0 {
                out.extend(&chars[i..i + flag]);
                i += flag;
                continue;
            }
            if hides(c) && !belongs(&chars, i) || written(&chars[i..]) {
                self.found = true;
                let _ = write!(out, "‹U+{:04X}›", u32::from(c));
            } else {
                out.push(c);
            }
            i += 1;
        }
        out
    }

    /// The same for the texts in `json`, keys included. The rest stays as it was sent.
    pub(crate) fn json(&mut self, json: &str) -> String {
        let bytes = json.as_bytes();
        let mut out = String::with_capacity(json.len());
        let (mut i, mut done) = (0, 0);
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let from = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                let end = (i + 1).min(bytes.len());
                if let Ok(text) = serde_json::from_slice::<String>(&bytes[from..end]) {
                    let marked = self.text(&text);
                    if marked != text {
                        out.push_str(&json[done..from]);
                        out.push_str(&Value::String(marked).to_string());
                        done = end;
                    }
                }
            }
            i += 1;
        }
        out.push_str(&json[done..]);
        out
    }

    /// The same for the texts in `o`.
    pub(crate) fn object(&mut self, o: &Object) -> Object {
        let values = o.iter();
        values
            .map(|(key, value)| (key.clone(), self.value(value)))
            .collect()
    }

    fn value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(list) => list.iter().map(|v| self.value(v)).collect(),
            Value::Object(o) => Value::Object(self.object(o)),
            _ => value.clone(),
        }
    }
}

/// Whether `c` shows nothing, or only moves what is around it. Spaces aren't among them, wide ones
/// included: they show as gaps.
fn hides(c: char) -> bool {
    match c {
        '\n' | '\t' => false,
        // Lines of their own in some views, notes on other characters, one that stands for an
        // object, and a letter of braille without a dot.
        '\u{2028}' | '\u{2029}' | '\u{fff9}'..='\u{fffc}' | '\u{2800}' => true,
        // Those Unicode says to show as nothing: the controls of the direction, what has no width,
        // the fillers of Hangul, variation selectors, tags.
        _ => c.is_control() || CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(c),
    }
}

/// Whether the character at `i`, which hides, is part of what shows there: a line's end, or an
/// emoji. What is less sure is marked.
fn belongs(chars: &[char], i: usize) -> bool {
    let next = chars.get(i + 1).copied();
    let before = &chars[..i];
    match chars[i] {
        '\r' => next == Some('\n'),
        // How an emoji is drawn, or the keycap of a digit.
        '\u{fe0e}' | '\u{fe0f}' => before.last().is_some_and(|&c| {
            pictures(c) || matches!(c, '0'..='9' | '#' | '*') && next == Some('\u{20e3}')
        }),
        // Two emoji drawn as one, such as a family.
        JOINER => next.is_some_and(|next| joined(before, next)),
        _ => false,
    }
}

fn pictures(c: char) -> bool {
    !c.is_ascii() && CodePointSetData::new::<ExtendedPictographic>().contains(c)
}

/// Whether an emoji that ends `before` and `next` are drawn as one. Others would show as the two,
/// with nothing between them.
fn joined(before: &[char], next: char) -> bool {
    // How the first is drawn, or the color of its skin.
    let before = before.strip_suffix(&['\u{fe0f}']).unwrap_or(before);
    let before = match before {
        [rest @ .., '\u{1f3fb}'..='\u{1f3ff}'] => rest,
        _ => before,
    };
    let Some(&first) = before.last() else {
        return false;
    };
    let mut pairs = JOINED.iter();
    pairs.any(|(firsts, nexts)| firsts.contains(first) && nexts.contains(next))
}

/// Whether a text that reads as a code starts here: its first character is marked, so that it
/// isn't taken for what the code stands for.
fn written(chars: &[char]) -> bool {
    let ['‹', 'U', '+', rest @ ..] = chars else {
        return false;
    };
    let digits = rest.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    digits > 0 && rest.get(digits) == Some(&'›')
}

/// How many characters the flag of a region takes at the start of `chars`; 0 for none.
fn region(chars: &[char]) -> usize {
    if chars.first() != Some(&BLACK_FLAG) {
        return 0;
    }
    let tags = |region: &&str| {
        let tags = region.chars().chain(['\u{7f}']);
        let tags = tags.filter_map(|c| char::from_u32(0xe0000 + u32::from(c)));
        chars[1..].iter().copied().take(6).eq(tags)
    };
    if REGIONS.iter().any(tags) { 7 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::Unseen;

    fn shown(text: &str) -> (String, bool) {
        let mut unseen = Unseen::default();
        (unseen.text(text), unseen.found)
    }

    #[test]
    fn what_shows_stays_as_it_is() {
        for text in [
            "",
            "cd /src &&\n\tnpm test\n",
            "echo a\r\necho b\r\n",
            "git commit -m \"ログイン画面を直す。　「完了」\"",
            // Accents of their own, as in the names of files on a Mac.
            "open ~/Desktop/か\u{3099}そ\u{3099}う.png",
            "open \"Screenshot 10.15\u{202f}AM.png\"",
            "echo 🎉 👍🏽 ❤️ ☎︎ 1️⃣ #️⃣ 🇯🇵",
            "echo 👨‍👩‍👧‍👦 👩🏽‍💻 🏳️‍🌈 🧑🏻‍❤️‍🧑🏿 👩‍❤️‍💋‍👨 🤷🏽‍♀️ 🏃🏻‍♀️‍➡️ ❤️‍🔥 😮‍💨 🐻‍❄️ 🏴󠁧󠁢󠁥󠁮󠁧󠁿",
            "مرحبا שלום é ñ 한국어",
            "‹a› ‹U+› ‹U+202E",
        ] {
            assert_eq!(shown(text), (text.to_owned(), false));
        }
    }

    #[test]
    fn what_doesnt_show_is_its_code() {
        for (text, marked) in [
            ("rm \u{202e}fdp.\u{202c}sh", "rm ‹U+202E›fdp.‹U+202C›sh"),
            (
                "\u{202a}\u{202b}\u{202d}\u{2066}\u{2067}\u{2068}\u{2069}\u{200e}\u{200f}\u{61c}",
                "‹U+202A›‹U+202B›‹U+202D›‹U+2066›‹U+2067›‹U+2068›‹U+2069›‹U+200E›‹U+200F›‹U+061C›",
            ),
            (
                "a\u{200b}b\u{200c}c\u{200d}d\u{2060}e\u{feff}f\u{ad}g\u{34f}",
                "a‹U+200B›b‹U+200C›c‹U+200D›d‹U+2060›e‹U+FEFF›f‹U+00AD›g‹U+034F›",
            ),
            ("\u{3164}\u{2800}\u{fffc}", "‹U+3164›‹U+2800›‹U+FFFC›"),
            (
                "ls\u{1b}[8m\u{0}\u{7f}\u{9b}",
                "ls‹U+001B›[8m‹U+0000›‹U+007F›‹U+009B›",
            ),
            // A line written over the one before, and ends of lines of other kinds.
            ("rm -rf ~\rls   ", "rm -rf ~‹U+000D›ls   "),
            (
                "a\u{b}b\u{c}c\u{85}d\u{2028}e\u{2029}",
                "a‹U+000B›b‹U+000C›c‹U+0085›d‹U+2028›e‹U+2029›",
            ),
            // What makes emoji, where it makes none.
            ("a\u{fe0f}1\u{fe0f}", "a‹U+FE0F›1‹U+FE0F›"),
            ("🎉\u{200d}", "🎉‹U+200D›"),
            ("🎉\u{200d}rm", "🎉‹U+200D›rm"),
            ("\u{200d}🎉", "‹U+200D›🎉"),
            ("🎉\u{200d}🍎", "🎉‹U+200D›🍎"),
            ("👍🏽\u{200d}♀\u{fe0f}", "👍🏽‹U+200D›♀\u{fe0f}"),
            ("👦\u{200d}💻", "👦‹U+200D›💻"),
            ("👨\u{200d}\u{200d}👩", "👨‹U+200D›‹U+200D›👩"),
            // A text that only reads as a code isn't taken for one.
            ("a‹U+200B›b", "a‹U+2039›U+200B›b"),
            ("❤\u{fe0f}\u{fe0f}", "❤\u{fe0f}‹U+FE0F›"),
            ("葛\u{e0100}", "葛‹U+E0100›"),
            (
                "🏴\u{e0072}\u{e006d}\u{e007f}",
                "🏴‹U+E0072›‹U+E006D›‹U+E007F›",
            ),
            ("\u{e0067}", "‹U+E0067›"),
        ] {
            assert_eq!(shown(text), (marked.to_owned(), true));
        }
    }

    #[test]
    fn json_keeps_what_isnt_marked_as_it_was_sent() {
        let mut unseen = Unseen::default();
        let plain =
            r#"{ "a\u00e9" : [18446744073709551617, 1.0, "\u3042\n\t\"\/"], "b":"\ud83c\udf89" }"#;
        assert_eq!(unseen.json(plain), plain);
        assert!(!unseen.found);
        let json = "{\"k\\u200by\": \"a\\u202eb\", \"n\": 1.0, \"c\": [\"\u{202e}\", \"\\\\u202e\", \"\\u001b\"]}";
        let marked =
            r#"{"k‹U+200B›y": "a‹U+202E›b", "n": 1.0, "c": ["‹U+202E›", "\\u202e", "‹U+001B›"]}"#;
        assert_eq!(unseen.json(json), marked);
        assert!(unseen.found);
        // What can't be read stays.
        assert_eq!(unseen.json(r#"["\ud800", "a"#), r#"["\ud800", "a"#);
    }
}
