//! Local text transformations. Recognition output is never modified in place.
use crate::{Replacement, ends_sentence};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TextCleanupOptions {
    pub smart_punctuation: bool,
    /// English rules can be disabled independently of recognition language.
    pub english: bool,
    pub remove_fillers: bool,
    pub spoken_commands: bool,
    pub normalize_numbers_dates: bool,
    /// Experimental recognition bias; disabled until evaluated on recorded speech.
    pub experimental_prompt_bias: bool,
}
impl Default for TextCleanupOptions {
    fn default() -> Self {
        Self {
            smart_punctuation: true,
            english: true,
            remove_fillers: true,
            spoken_commands: true,
            normalize_numbers_dates: true,
            experimental_prompt_bias: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    Space,
    Break,
    Mark,
    Literal,
}
#[derive(Clone, Debug)]
struct Token {
    text: String,
    kind: Kind,
    generated: bool,
}
fn token(text: impl Into<String>, kind: Kind) -> Token {
    Token {
        text: text.into(),
        kind,
        generated: false,
    }
}

// Byte indices always come from char boundaries. Quotes and whitespace-delimited
// addresses are opaque, so prose rules cannot modify their contents.
fn scan(input: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < input.len() {
        let rest = &input[at..];
        let c = rest.chars().next().unwrap();
        let span = if c.is_alphanumeric() {
            rest.split_whitespace().next().unwrap_or("")
        } else {
            ""
        };
        if !c.is_whitespace()
            && (span.contains("://") || span.contains('@') || span.starts_with("www."))
        {
            out.push(token(span, Kind::Literal));
            at += span.len();
            continue;
        }
        let closing = match c {
            '"' => Some('"'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '\'' => Some('\''),
            _ => None,
        };
        if let Some(close) = closing {
            if let Some(end) = rest[c.len_utf8()..].find(close) {
                let len = c.len_utf8() + end + close.len_utf8();
                out.push(token(&rest[..len], Kind::Literal));
                at += len;
                continue;
            }
        }
        let kind = if c == '\n' || c == '\r' {
            Kind::Break
        } else if c.is_whitespace() {
            Kind::Space
        } else if c.is_alphanumeric() {
            Kind::Word
        } else {
            Kind::Mark
        };
        let mut len = c.len_utf8();
        if kind == Kind::Word {
            for (i, ch) in rest.char_indices().skip(1) {
                if ch.is_alphanumeric() || matches!(ch, '\'' | '’' | '-') {
                    len = i + ch.len_utf8();
                } else {
                    break;
                }
            }
        } else if kind == Kind::Space {
            for (i, ch) in rest.char_indices().skip(1) {
                if ch.is_whitespace() && ch != '\n' && ch != '\r' {
                    len = i + ch.len_utf8();
                } else {
                    break;
                }
            }
        }
        if c != '\r' {
            out.push(token(&rest[..len], kind));
        } else if !rest.starts_with("\r\n") {
            out.push(token("\n", Kind::Break));
        }
        at += len;
    }
    out
}
fn phrase(ts: &[Token], at: usize, words: &str) -> Option<usize> {
    let mut i = at;
    for (n, word) in words.split(' ').enumerate() {
        if n > 0 {
            if ts.get(i)?.kind != Kind::Space {
                return None;
            }
            i += 1;
        }
        let t = ts.get(i)?;
        if t.kind != Kind::Word || !t.text.eq_ignore_ascii_case(word) {
            return None;
        }
        i += 1;
    }
    Some(i)
}
const COMMANDS: [(&str, &str); 4] = [
    ("new paragraph", "\n\n"),
    ("new line", "\n"),
    ("comma", ","),
    ("period", "."),
];
fn commands(ts: Vec<Token>) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < ts.len() {
        let escaped = phrase(&ts, i, "literal")
            .filter(|&end| ts.get(end).is_some_and(|t| t.kind == Kind::Space));
        let start = escaped.map_or(i, |end| end + 1);
        if let Some((name, symbol, end)) = COMMANDS
            .iter()
            .find_map(|(name, symbol)| phrase(&ts, start, name).map(|end| (*name, *symbol, end)))
        {
            let kind = if escaped.is_some() {
                Kind::Literal
            } else if symbol.starts_with('\n') {
                Kind::Break
            } else {
                Kind::Mark
            };
            if escaped.is_none() && matches!(symbol, "," | ".") {
                while out.last().is_some_and(|t: &Token| t.kind == Kind::Space) {
                    out.pop();
                }
                if out.last().is_some_and(|t| t.text == symbol) {
                    out.pop();
                }
            }
            let mut expanded = token(if escaped.is_some() { name } else { symbol }, kind);
            expanded.generated = escaped.is_none();
            out.push(expanded);
            i = end;
            // Recognition commonly adds a comma or period after a command.
            if escaped.is_none()
                && ts
                    .get(i)
                    .is_some_and(|t| matches!(t.text.as_str(), "," | "."))
            {
                i += 1;
            }
        } else {
            out.push(ts[i].clone());
            i += 1;
        }
    }
    out
}
fn fillers(ts: Vec<Token>) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    while i < ts.len() {
        let found = ["you know", "sort of", "basically", "like", "um", "uh"]
            .iter()
            .find_map(|word| phrase(&ts, i, word).map(|end| (*word, end)));
        if let Some((word, end)) = found {
            let prev = out.iter().rposition(|t| t.kind != Kind::Space);
            let next = (end..ts.len()).find(|&j| ts[j].kind != Kind::Space);
            let left_comma = prev.is_some_and(|j| out[j].text == "," && !out[j].generated);
            let right_comma = next.is_some_and(|j| ts[j].text == "," && !ts[j].generated);
            let at_end = next.is_none_or(|j| {
                ts[j].kind == Kind::Break || matches!(ts[j].text.as_str(), "." | "!" | "?")
            });
            let at_start = prev.is_none_or(|j| {
                out[j].kind == Kind::Break || matches!(out[j].text.as_str(), "." | "!" | "?")
            });
            let remove = matches!(word, "um" | "uh")
                || (left_comma && right_comma)
                || (word != "like" && (at_start && right_comma || left_comma && at_end));
            if remove {
                // Remove the pair of delimiters belonging to a parenthetical filler.
                if left_comma && (right_comma || at_end) {
                    out.truncate(prev.unwrap());
                }
                if at_start {
                    while out.last().is_some_and(|t| t.kind == Kind::Space) {
                        out.pop();
                    }
                }
                i = if right_comma
                    || (at_start
                        && next.is_some_and(|j| {
                            !ts[j].generated && matches!(ts[j].text.as_str(), "." | "!" | "?")
                        }))
                {
                    next.unwrap() + 1
                } else {
                    end
                };
                continue;
            }
        }
        out.push(ts[i].clone());
        i += 1;
    }
    out
}

/// Apply the default cleanup options.
pub fn clean_text(input: &str, replacements: &[Replacement]) -> String {
    clean_text_with_options(input, replacements, &TextCleanupOptions::default())
}
pub fn clean_text_with_options(
    input: &str,
    replacements: &[Replacement],
    options: &TextCleanupOptions,
) -> String {
    let mut ts = scan(input);
    let originally_substantive = ts
        .iter()
        .any(|t| matches!(t.kind, Kind::Word | Kind::Literal));
    if options.english {
        if options.spoken_commands {
            ts = commands(ts);
        }
        if options.remove_fillers {
            ts = fillers(ts);
        }
        if options.normalize_numbers_dates {
            ts = normalize(ts);
        }
    }
    let substantive = ts
        .iter()
        .any(|t| matches!(t.kind, Kind::Word | Kind::Literal));
    let explicit_command = ts.iter().any(|t| t.generated);
    if !substantive && !explicit_command && originally_substantive {
        return String::new();
    }
    let mut output = format_tokens(&ts, options.smart_punctuation);
    for replacement in replacements {
        if !replacement.from.is_empty() {
            output = output.replace(&replacement.from, &replacement.to);
        }
    }
    output
}

fn format_tokens(ts: &[Token], smart: bool) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut capitalize = true;
    let mut after_sentence_period = false;
    for (i, t) in ts.iter().enumerate() {
        match t.kind {
            Kind::Space => {
                pending_space = true;
                continue;
            }
            Kind::Break => {
                while out.ends_with(' ') {
                    out.pop();
                }
                // A paragraph is a sentence boundary; a single newline isn't.
                let paragraph =
                    t.text.len() > 1 || ts.get(i + 1).is_some_and(|n| n.kind == Kind::Break);
                if smart && paragraph {
                    finish_paragraph(&mut out);
                    capitalize = true;
                }
                out.push_str(&t.text);
                pending_space = false;
                continue;
            }
            _ => {}
        }
        let closing = t.kind == Kind::Mark
            && matches!(
                t.text.as_str(),
                "," | "." | "!" | "?" | ";" | ":" | ")" | "]" | "}"
            );
        let prior = out.chars().next_back();
        let separated = prior.is_some_and(|c| matches!(c, ',' | ';' | '!' | '?' | ':'))
            || after_sentence_period;
        let numeric_separator = matches!(prior, Some(':' | ','))
            && t.text.chars().next().is_some_and(|c| c.is_ascii_digit())
            && !pending_space;
        if !(out.is_empty() || out.ends_with('\n') || smart && closing)
            && (pending_space || (smart && separated && !numeric_separator))
            && !prior.is_some_and(|c| matches!(c, '(' | '[' | '{'))
        {
            out.push(' ');
        }
        if smart && capitalize && t.kind == Kind::Word {
            let mut word = t.text.clone();
            if let Some(c) = word.chars().next().filter(|c| c.is_alphabetic()) {
                word.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
            }
            out.push_str(&word);
            capitalize = false;
        } else {
            out.push_str(&t.text);
            if t.kind == Kind::Literal {
                capitalize = false;
            }
        }
        if smart && matches!(t.text.as_str(), "!" | "?") {
            capitalize = true;
        }
        after_sentence_period = smart && sentence_period(ts, i);
        if after_sentence_period {
            capitalize = true;
        }
        pending_space = false;
    }
    if smart {
        finish_paragraph(&mut out);
    }
    out
}
fn sentence_period(ts: &[Token], i: usize) -> bool {
    if ts[i].text != "." {
        return false;
    }
    if ts[i].generated {
        return true;
    }
    let Some(previous) = i.checked_sub(1).and_then(|j| ts.get(j)) else {
        return false;
    };
    if previous.kind != Kind::Word {
        return false;
    }
    let word = previous.text.to_ascii_lowercase();
    if word.chars().count() <= 1
        || word.chars().all(|c| c.is_ascii_digit())
        || matches!(
            word.as_str(),
            "mr" | "mrs"
                | "ms"
                | "dr"
                | "prof"
                | "sr"
                | "jr"
                | "st"
                | "vs"
                | "etc"
                | "eg"
                | "ie"
                | "approx"
                | "no"
        )
    {
        return false;
    }
    // Adjacent periods belong to an ellipsis, not separate sentence endings.
    ts.get(i + 1).is_none_or(|t| t.text != ".")
}
fn finish_paragraph(out: &mut String) {
    let trailing_newlines = out.len() - out.trim_end_matches('\n').len();
    let end = out.len() - trailing_newlines;
    let text = &out[..end];
    if text.trim().is_empty() || ends_sentence(text) {
        return;
    }
    let last_line = text.rsplit('\n').next().unwrap_or("");
    if !last_line.chars().any(char::is_alphanumeric) {
        return;
    }
    let insertion = text.trim_end_matches(['"', '\'', '”', '’', ')', ']']).len();
    if text[..insertion]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        out.insert(insertion, '.');
    }
}

fn small_number(s: &str) -> Option<u32> {
    [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ]
    .iter()
    .position(|&v| v == s)
    .map(|n| n as u32)
    .or_else(|| {
        [
            "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
        ]
        .iter()
        .position(|&v| v == s)
        .map(|n| 20 + n as u32 * 10)
    })
}
fn ordinal(s: &str) -> Option<u32> {
    [
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
        "twentieth",
    ]
    .iter()
    .position(|&v| v == s)
    .map(|n| n as u32 + 1)
    .or_else(|| (s == "thirtieth").then_some(30))
}
fn number(ts: &[Token], i: usize, ord: bool) -> Option<(u32, usize)> {
    let t = ts.get(i)?;
    if t.kind != Kind::Word {
        return None;
    }
    let s = t.text.to_ascii_lowercase();
    if let Some((a, b)) = s.split_once('-') {
        let a = small_number(a)?;
        let b = if ord { ordinal(b)? } else { small_number(b)? };
        return (a >= 20 && a % 10 == 0 && (1..10).contains(&b)).then_some((a + b, i + 1));
    }
    if ord {
        if let Some(n) = ordinal(&s) {
            return Some((n, i + 1));
        }
    }
    let n = s.parse::<u32>().ok().or_else(|| small_number(&s))?;
    if (20..=90).contains(&n) && n % 10 == 0 && ts.get(i + 1).is_some_and(|t| t.kind == Kind::Space)
    {
        if let Some(next) = ts.get(i + 2).filter(|t| t.kind == Kind::Word) {
            let lower = next.text.to_ascii_lowercase();
            let unit = if ord {
                ordinal(&lower)
            } else {
                small_number(&lower)
            };
            if let Some(unit) = unit.filter(|n| (1..10).contains(n)) {
                return Some((n + unit, i + 3));
            }
        }
    }
    Some((n, i + 1))
}
fn next_word(ts: &[Token], i: usize) -> Option<usize> {
    (ts.get(i)?.kind == Kind::Space && ts.get(i + 1)?.kind == Kind::Word).then_some(i + 1)
}
fn numeric_word(t: &Token) -> bool {
    let s = t.text.to_ascii_lowercase();
    small_number(&s).is_some()
        || ordinal(&s).is_some()
        || s.chars().all(|c| c.is_ascii_digit())
        || matches!(
            s.as_str(),
            "hundred"
                | "thousand"
                | "million"
                | "billion"
                | "and"
                | "point"
                | "half"
                | "third"
                | "quarters"
        )
        || s.contains('-')
}
fn normalize(ts: Vec<Token>) -> Vec<Token> {
    let months = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let mut out = Vec::new();
    let mut i = 0;
    while i < ts.len() {
        let lower = ts[i].text.to_ascii_lowercase();
        if ts[i].kind == Kind::Word {
            if let Some(month) = months.iter().position(|&m| m == lower) {
                if let Some((day, end)) = next_word(&ts, i + 1).and_then(|j| number(&ts, j, true)) {
                    let year_start = if ts.get(end).is_some_and(|t| t.text == ",") {
                        end + 1
                    } else {
                        end
                    };
                    let year =
                        next_word(&ts, year_start).and_then(|j| ts[j].text.parse::<u32>().ok());
                    let leap = year.is_none_or(|y| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
                    let max = match month {
                        1 => {
                            if leap {
                                29
                            } else {
                                28
                            }
                        }
                        3 | 5 | 8 | 10 => 30,
                        _ => 31,
                    };
                    let last_day_word = ts[end - 1].text.to_ascii_lowercase();
                    let explicit_day = last_day_word.parse::<u32>().is_ok()
                        || ordinal(last_day_word.rsplit('-').next().unwrap_or("")).is_some();
                    if explicit_day
                        && year.is_none_or(|y| (1..=9999).contains(&y))
                        && (1..=max).contains(&day)
                        && !next_word(&ts, year_start)
                            .is_some_and(|j| numeric_word(&ts[j]) && year.is_none())
                    {
                        let mut name = lower.clone();
                        name[..1].make_ascii_uppercase();
                        out.push(token(format!("{name} {day}"), Kind::Literal));
                        i = end;
                        continue;
                    }
                }
                // Do not partially normalize an invalid date.
                out.push(ts[i].clone());
                i += 1;
                while i < ts.len() && (ts[i].kind == Kind::Space || numeric_word(&ts[i])) {
                    out.push(ts[i].clone());
                    i += 1;
                }
                continue;
            }
            let preceding_numeric = out
                .iter()
                .rev()
                .find(|t: &&Token| t.kind != Kind::Space)
                .is_some_and(numeric_word);
            if !preceding_numeric {
                if let Some((n, end)) = number(&ts, i, false) {
                    if let Some(j) = next_word(&ts, end) {
                        let mut time = None;
                        if matches!(ts[j].text.to_ascii_lowercase().as_str(), "am" | "pm") {
                            time = Some((0, j));
                        } else if let Some((minute, stop)) = number(&ts, j, false) {
                            if let Some(k) = next_word(&ts, stop).filter(|&k| {
                                matches!(ts[k].text.to_ascii_lowercase().as_str(), "am" | "pm")
                            }) {
                                time = Some((minute, k));
                            }
                        }
                        if let Some((minute, stop)) = time {
                            if (1..=12).contains(&n) && minute < 60 {
                                let suffix = ts[stop].text.to_ascii_lowercase();
                                out.push(token(
                                    if minute == 0 {
                                        format!("{n}{suffix}")
                                    } else {
                                        format!("{n}:{minute:02}{suffix}")
                                    },
                                    Kind::Literal,
                                ));
                                i = stop + 1;
                                continue;
                            }
                        }
                        // Deliberately bounded unit vocabulary, not an arbitrary noun.
                        if n <= 99
                            && !matches!(lower.as_str(), "one" | "a")
                            && matches!(
                                ts[j].text.to_ascii_lowercase().as_str(),
                                "items"
                                    | "people"
                                    | "minutes"
                                    | "hours"
                                    | "days"
                                    | "weeks"
                                    | "months"
                                    | "years"
                                    | "apples"
                                    | "pages"
                                    | "files"
                                    | "meters"
                                    | "miles"
                            )
                        {
                            out.push(token(n.to_string(), Kind::Word));
                            i = end;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(ts[i].clone());
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn all() -> TextCleanupOptions {
        TextCleanupOptions {
            english: true,
            spoken_commands: true,
            normalize_numbers_dates: true,
            ..Default::default()
        }
    }
    #[test]
    fn rule_examples() {
        for (input, expected) in [
            ("hello ,world", "Hello, world."),
            ("Really?", "Really?"),
            ("um, hello", "Hello."),
            ("I, like, agree", "I agree."),
            ("I like it", "I like it."),
            ("Do you know the answer?", "Do you know the answer?"),
            ("a sort of bird", "A sort of bird."),
            ("thumb umbrella", "Thumb umbrella."),
            (
                "hello comma world period new paragraph next thought",
                "Hello, world.\n\nNext thought.",
            ),
            ("hello new line world", "Hello\nworld."),
            ("new line", "\n"),
            ("hello new line", "Hello.\n"),
            ("literal period", "period."),
            ("meet at three pm", "Meet at 3pm."),
            ("three thirty pm", "3:30pm."),
            ("twenty three items", "23 items."),
            ("one hundred three items", "One hundred three items."),
            ("September twenty second", "September 22."),
            ("February thirtieth", "February thirtieth."),
            ("February twenty ninth 2023", "February twenty ninth 2023."),
            ("3.14", "3.14."),
            ("visit https://example.com", "Visit https://example.com."),
            ("\"um\"", "\"um.\""),
            ("um, uh.", ""),
        ] {
            assert_eq!(
                clean_text_with_options(input, &[], &all()),
                expected,
                "{input}"
            );
        }
    }
    #[test]
    fn preserves_breaks_and_replacements() {
        assert_eq!(
            clean_text("first thought\n\nsecond thought!", &[]),
            "First thought.\n\nSecond thought!"
        );
        assert_eq!(clean_text("hello\nworld", &[]), "Hello\nworld.");
        assert_eq!(
            clean_text_with_options(
                "hello",
                &[Replacement {
                    from: "Hello.".into(),
                    to: "um new line".into()
                }],
                &all()
            ),
            "um new line"
        );
    }
    #[test]
    fn punctuation_and_protected_spans() {
        for (input, expected) in [
            ("hello.world", "Hello. World."),
            ("hello period next thought", "Hello. Next thought."),
            ("hello, comma world", "Hello, world."),
            ("hello. period", "Hello."),
            (
                "Dr. smith uses 3.14 at 3:30pm",
                "Dr. smith uses 3.14 at 3:30pm.",
            ),
            ("email a@example.com", "Email a@example.com."),
            ("hello... world", "Hello... world."),
            ("don't change NASA", "Don't change NASA."),
            ("école déjà", "École déjà."),
            ("um. hello", "Hello."),
            ("hello, um.", "Hello."),
            ("hello, uh", "Hello."),
            ("hello, basically.", "Hello."),
            ("hello um comma", "Hello,"),
            ("um period", "."),
            (
                "September twenty second, twenty twenty four",
                "September twenty second, twenty twenty four.",
            ),
            ("comma", ","),
            ("period", "."),
            ("new paragraph", "\n\n"),
            ("new line hello", "\nHello."),
            ("hello\r\nworld", "Hello\nworld."),
            (
                "February twenty ninth, 2023",
                "February twenty ninth, 2023.",
            ),
            ("February twenty ninth 2024", "February 29 2024."),
            ("next Friday 03/04", "Next Friday 03/04."),
            ("thirteen pm", "Thirteen pm."),
            ("three sixty pm", "Three sixty pm."),
            ("twenty three hundred items", "Twenty three hundred items."),
            ("three point five items", "Three point five items."),
            ("march three miles", "March three miles."),
        ] {
            let cleaned = clean_text_with_options(input, &[], &all());
            assert_eq!(cleaned, expected, "{input}");
            assert_eq!(
                clean_text_with_options(&cleaned, &[], &all()),
                cleaned,
                "second pass: {input}"
            );
        }
    }
    #[test]
    fn options_are_independent() {
        let mut options = all();
        options.smart_punctuation = false;
        assert_eq!(
            clean_text_with_options("um, hello new line world", &[], &options),
            "hello\nworld"
        );
        options.remove_fillers = false;
        assert_eq!(
            clean_text_with_options("um hello", &[], &options),
            "um hello"
        );
        options.spoken_commands = false;
        assert_eq!(
            clean_text_with_options("new line", &[], &options),
            "new line"
        );
        options.normalize_numbers_dates = false;
        assert_eq!(
            clean_text_with_options("three pm", &[], &options),
            "three pm"
        );
    }
    #[test]
    fn config_defaults_are_backward_compatible() {
        let config: crate::UserConfig =
            serde_json::from_str(r#"{"microphone":null,"model":"test","automatic_delivery":true}"#)
                .unwrap();
        assert_eq!(config.text_cleanup, TextCleanupOptions::default());
        assert!(!config.save_audio_snippets);
        let partial: TextCleanupOptions = serde_json::from_str(r#"{"english":true}"#).unwrap();
        assert!(partial.english && partial.remove_fillers && partial.smart_punctuation);
        assert!(
            partial.spoken_commands
                && partial.normalize_numbers_dates
                && !partial.experimental_prompt_bias
        );
        let encoded = serde_json::to_string(&all()).unwrap();
        assert_eq!(
            serde_json::from_str::<TextCleanupOptions>(&encoded).unwrap(),
            all()
        );
    }
    #[test]
    fn joined_chunks_match_whole_transcript() {
        let words = "um hello comma world period new paragraph meet at three pm"
            .split(' ')
            .collect::<Vec<_>>();
        let expected = clean_text_with_options(&words.join(" "), &[], &all());
        for split in 1..words.len() {
            let pieces = [
                crate::SpokenPiece {
                    start_ms: 0,
                    end_ms: 1000,
                    text: words[..split].join(" "),
                },
                crate::SpokenPiece {
                    start_ms: 1600,
                    end_ms: 2000,
                    text: words[split..].join(" "),
                },
            ];
            let raw = crate::join_pieces(&pieces);
            let mut machine = crate::SessionMachine::default();
            let id = machine.start().unwrap();
            machine
                .transition(id, crate::SessionPhase::Finalizing)
                .unwrap();
            machine
                .transition(id, crate::SessionPhase::Transcribing)
                .unwrap();
            let result = machine.finish(id, raw.clone(), &[], &all()).unwrap();
            assert_eq!(result.raw, raw);
            assert_eq!(result.cleaned, expected);
        }
    }
    #[test]
    fn filler_only_output_is_empty_but_commands_are_deliverable() {
        for input in ["um", "uh.", "um, uh.", "basically, um."] {
            assert!(
                clean_text_with_options(input, &[], &all()).is_empty(),
                "{input}"
            );
        }
        for input in ["comma", "period", "new line", "new paragraph"] {
            assert!(
                !clean_text_with_options(input, &[], &all()).is_empty(),
                "{input}"
            );
        }
    }
    #[test]
    #[ignore = "manual release-mode latency measurement"]
    fn cleanup_latency() {
        for repeats in [1, 80] {
            let input = "um, hello comma world period new paragraph meet at three thirty pm on September twenty second with twenty three people. ".repeat(repeats);
            let start = std::time::Instant::now();
            for _ in 0..1000 {
                std::hint::black_box(clean_text_with_options(
                    std::hint::black_box(&input),
                    &[],
                    &all(),
                ));
            }
            eprintln!(
                "{} bytes: {:?} per cleanup",
                input.len(),
                start.elapsed() / 1000
            );
        }
    }
    #[test]
    fn english_rules_default_on_and_can_be_disabled() {
        assert_eq!(clean_text("um new line three pm", &[]), "\n3pm.");
        assert_eq!(
            clean_text_with_options(
                "um new line three pm",
                &[],
                &TextCleanupOptions {
                    english: false,
                    ..Default::default()
                }
            ),
            "Um new line three pm."
        );
    }
}
