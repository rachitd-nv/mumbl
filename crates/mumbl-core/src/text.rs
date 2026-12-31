//! Local text transformations. Recognition output is never modified in place.
use crate::{Replacement, ends_sentence, is_cjk, needs_word_space};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TextCleanupOptions {
    pub smart_punctuation: bool,
    /// English rules can be disabled independently of recognition language.
    pub english: bool,
    pub remove_fillers: bool,
    pub spoken_commands: bool,
    /// Keep only the corrected value in "two, actually three".
    pub self_corrections: bool,
    pub normalize_numbers_dates: bool,
    /// Write every spelled-out cardinal as digits, not just unambiguous quantities.
    pub numbers_as_digits: bool,
    /// Opt-in: saying "my clipboard" inserts the current clipboard text in quotes.
    pub spoken_clipboard_splice: bool,
    /// Legacy setting, ignored: example speech can leak into recognition output.
    #[serde(skip_serializing)]
    pub experimental_prompt_bias: bool,
    /// The user's vocabulary, set per recording: its spelling of a built-in
    /// term such as "GitHub" wins. Stored in `UserConfig`, not here.
    #[serde(skip)]
    pub vocabulary: Vec<String>,
    /// Vocabulary "sounds like" replacements, set per recording and applied
    /// after the phrase replacements. Stored in `UserConfig`, not here.
    #[serde(skip)]
    pub sounds_like: Vec<Replacement>,
}
impl Default for TextCleanupOptions {
    fn default() -> Self {
        Self {
            smart_punctuation: true,
            english: true,
            remove_fillers: true,
            spoken_commands: true,
            self_corrections: true,
            normalize_numbers_dates: true,
            numbers_as_digits: true,
            spoken_clipboard_splice: false,
            experimental_prompt_bias: false,
            vocabulary: Vec::new(),
            sounds_like: Vec::new(),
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
    /// A generated list marker such as "1." or "-"; the item is capitalized.
    Item,
    /// A spoken opening quote; the next word follows without a space. A
    /// spoken closing quote is a generated `"` mark.
    Open,
}
#[derive(Clone, Debug)]
struct Token {
    text: String,
    kind: Kind,
    generated: bool,
    /// Quoted clipboard text spliced via spoken "my clipboard"; never mutated by final punctuation.
    spliced: bool,
}
fn token(text: impl Into<String>, kind: Kind) -> Token {
    Token {
        text: text.into(),
        kind,
        generated: false,
        spliced: false,
    }
}
/// A word spelled exactly as given, even at a sentence start: "#launch", "iOS".
fn generated_word(text: String) -> Token {
    Token {
        text,
        kind: Kind::Word,
        generated: true,
        spliced: false,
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
        let domain = span.trim_end_matches(['.', ',', '!', '?', ';', ':', ')']);
        if looks_like_domain(domain) {
            out.push(token(domain, Kind::Literal));
            at += domain.len();
            continue;
        }
        let closing = match c {
            '"' => Some('"'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '\'' => Some('\''),
            _ => None,
        };
        if let Some(close) = closing
            && let Some(end) = rest[c.len_utf8()..].find(close)
        {
            let len = c.len_utf8() + end + close.len_utf8();
            out.push(token(&rest[..len], Kind::Literal));
            at += len;
            continue;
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
const TLDS: [&str; 16] = [
    "com", "org", "net", "io", "dev", "ai", "edu", "gov", "co", "uk", "in", "de", "app", "me",
    "us", "info",
];
fn looks_like_domain(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && TLDS.contains(&parts[parts.len() - 1].to_ascii_lowercase().as_str())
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
/// An empty symbol retracts the previous sentence.
const COMMANDS: [(&str, &str); 14] = [
    ("new paragraph", "\n\n"),
    ("open quote", "\""),
    ("close quote", "\""),
    ("end quote", "\""),
    ("new line", "\n"),
    ("scratch that", ""),
    ("question mark", "?"),
    ("exclamation point", "!"),
    ("exclamation mark", "!"),
    ("semicolon", ";"),
    ("colon", ":"),
    ("full stop", "."),
    ("comma", ","),
    ("period", "."),
];
const PUNCTUATION: [&str; 6] = [",", ".", "?", "!", ":", ";"];
/// "hashtag launch" -> "#launch". After one of these, or before one of these
/// or `CONNECTIVES`, "hashtag" is a noun: "add a hashtag", "the hashtag is".
const DETERMINERS: [&str; 28] = [
    "a",
    "an",
    "the",
    "this",
    "that",
    "these",
    "those",
    "my",
    "your",
    "our",
    "their",
    "his",
    "her",
    "its",
    "which",
    "what",
    "whose",
    "each",
    "every",
    "any",
    "some",
    "no",
    "one",
    "another",
    "whichever",
    "whatever",
    "either",
    "neither",
];
const CONNECTIVES: [&str; 25] = [
    "is", "are", "was", "were", "be", "has", "have", "had", "does", "did", "should", "would",
    "could", "can", "will", "must", "might", "may", "for", "to", "of", "in", "on", "and", "or",
];
/// Commands that act on the words after them.
const WORD_COMMANDS: [&str; 7] = [
    "bullet point",
    "all caps",
    "snake case",
    "camel case",
    "pascal case",
    "kebab case",
    "constant case",
];
/// Joins the words after a case command up to punctuation, a line break or
/// "end case": "camel case user id" -> "userId".
fn code_case(ts: &[Token], name: &str, after: usize) -> Option<(String, usize)> {
    let (mut words, mut stop, mut at) = (Vec::new(), after, after);
    while let Some(w) = next_word(ts, at) {
        if let Some(end) = phrase(ts, w, "end case") {
            stop = end;
            break;
        }
        words.extend(
            ts[w]
                .text
                .split('-')
                .map(|part| {
                    part.chars()
                        .filter(|c| c.is_alphanumeric())
                        .collect::<String>()
                        .to_lowercase()
                })
                .filter(|part| !part.is_empty()),
        );
        stop = w + 1;
        at = w + 1;
    }
    if words.is_empty() {
        return None;
    }
    let capital = |w: &str| {
        let mut chars = w.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default()
    };
    let text = match name {
        "snake case" => words.join("_"),
        "kebab case" => words.join("-"),
        "constant case" => words.join("_").to_uppercase(),
        "pascal case" => words.iter().map(|w| capital(w)).collect(),
        _ => {
            let rest: String = words[1..].iter().map(|w| capital(w)).collect();
            format!("{}{rest}", words[0])
        }
    };
    Some((text, stop))
}
/// Put a list marker at the start of a new line.
fn start_item(out: &mut Vec<Token>, marker: &str) {
    while out
        .last()
        .is_some_and(|t| t.kind == Kind::Space || t.text == "," && !t.generated)
    {
        out.pop();
    }
    if out.iter().any(|t| t.kind != Kind::Space)
        && out.last().is_some_and(|t| t.kind != Kind::Break)
    {
        let mut line = token("\n", Kind::Break);
        line.generated = true;
        out.push(line);
    }
    let mut item = token(marker, Kind::Item);
    item.generated = true;
    out.push(item);
    out.push(token(" ", Kind::Space));
}
/// "first, ... second, ..." becomes a numbered list. Each ordinal starts a
/// sentence or clause ("buy milk, and second, call mom") and is followed by a
/// comma; at least two must run in order from "first".
/// `open` is the last item of a list delivered just before this dictation;
/// an ordinal right at the start that follows it continues that list.
fn lists(ts: Vec<Token>, open: Option<u32>) -> Vec<Token> {
    // (ordinal, index where the marker and its connectors start, index after
    // the ordinal and its comma)
    let mut markers = Vec::new();
    for i in 0..ts.len() {
        let Some(n) =
            word_at(&ts, i).and_then(|w| ordinal(&w).or_else(|| ordinal(w.strip_suffix("ly")?)))
        else {
            continue;
        };
        // Swallow connectors: "..., and then second, ...".
        let mut start = i;
        let prev = loop {
            let mut k = start;
            while k > 0 && ts[k - 1].kind == Kind::Space {
                k -= 1;
            }
            match word_at(&ts, k.wrapping_sub(1)) {
                Some(w) if matches!(w.as_str(), "and" | "then") => start = k - 1,
                _ => break k.checked_sub(1),
            }
        };
        let at_start = prev.is_none_or(|p| {
            ts[p].kind == Kind::Break
                || matches!(ts[p].text.as_str(), "." | "!" | "?" | "," | ";" | ":")
        });
        if at_start
            && ts
                .get(i + 1)
                .is_some_and(|t| matches!(t.text.as_str(), "," | ":"))
        {
            markers.push((n, start, i + 2));
        }
    }
    let leading = |start: usize| ts[..start].iter().all(|t| t.kind == Kind::Space);
    let continues =
        |marker: &(u32, usize, usize)| open.is_some_and(|n| marker.0 == n + 1) && leading(marker.1);
    let mut items = Vec::new();
    let mut run: Vec<(u32, usize, usize)> = Vec::new();
    // A continued list is already established, so one item is enough.
    let complete =
        |run: &Vec<(u32, usize, usize)>| run.len() >= 2 || run.first().is_some_and(continues);
    for marker in markers {
        let starts = marker.0 == 1 || continues(&marker);
        if starts || run.last().is_none_or(|last| last.0 + 1 != marker.0) {
            if complete(&run) {
                items.append(&mut run);
            }
            run.clear();
            if !starts {
                continue;
            }
        }
        run.push(marker);
    }
    if complete(&run) {
        items.append(&mut run);
    }
    if items.is_empty() {
        return ts;
    }
    let mut out = Vec::new();
    let mut i = 0;
    for (n, start, end) in items {
        out.extend_from_slice(&ts[i..start]);
        if n > 1 {
            // The previous item ends here; drop its trailing pause marks.
            while out.last().is_some_and(|t| {
                t.kind == Kind::Space || matches!(t.text.as_str(), "." | "," | ";")
            }) {
                out.pop();
            }
        }
        start_item(&mut out, &format!("{n}."));
        i = end;
        while ts.get(i).is_some_and(|t| t.kind == Kind::Space) {
            i += 1;
        }
    }
    out.extend_from_slice(&ts[i..]);
    out
}
fn closing_quote(t: &Token) -> bool {
    t.kind == Kind::Mark && t.generated && t.text == "\""
}
/// Remove the sentence the speaker just retracted.
fn scratch(out: &mut Vec<Token>) {
    while out.last().is_some_and(|t| t.kind == Kind::Space) {
        out.pop();
    }
    if out.last().is_some_and(|t| t.kind == Kind::Break) {
        out.pop();
        return;
    }
    let mark = |t: &Token| t.kind == Kind::Mark && PUNCTUATION.contains(&t.text.as_str());
    // Ending punctuation may sit on either side of a closing quote: `"stop!".`
    if out.last().is_some_and(mark) {
        out.pop();
    }
    if out.last().is_some_and(closing_quote) {
        out.pop();
        if out.last().is_some_and(mark) {
            out.pop();
        }
    }
    let ends_sentence =
        |t: &Token| t.kind == Kind::Mark && matches!(t.text.as_str(), "." | "!" | "?");
    while let Some(t) = out.last() {
        // `"stop!"` ends the sentence before the retracted one.
        let quoted_end = closing_quote(t) && out.len() > 1 && ends_sentence(&out[out.len() - 2]);
        if t.kind == Kind::Break || ends_sentence(t) || quoted_end {
            break;
        }
        out.pop();
    }
}
/// Maximum characters spliced from the clipboard via spoken "my clipboard".
const MAX_CLIPBOARD_SPLICE_CHARS: usize = 16_000;

fn format_clipboard_splice(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_CLIPBOARD_SPLICE_CHARS {
        return None;
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        Some(trimmed.to_owned())
    } else {
        Some(format!("\"{trimmed}\""))
    }
}

/// Whether `input` contains an unescaped spoken "my clipboard" phrase outside quotes.
pub fn has_clipboard_splice_trigger(input: &str) -> bool {
    let ts = scan(input);
    let mut i = 0;
    while i < ts.len() {
        let escaped = phrase(&ts, i, "literal")
            .filter(|&end| ts.get(end).is_some_and(|t| t.kind == Kind::Space));
        let start = escaped.map_or(i, |end| end + 1);
        if let Some(end) = phrase(&ts, start, "my clipboard") {
            if escaped.is_none() {
                return true;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    false
}

fn commands(ts: Vec<Token>, splice_clipboard: bool, clipboard: Option<&str>) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < ts.len() {
        let escaped = phrase(&ts, i, "literal")
            .filter(|&end| ts.get(end).is_some_and(|t| t.kind == Kind::Space));
        let start = escaped.map_or(i, |end| end + 1);
        if splice_clipboard && let Some(end) = phrase(&ts, start, "my clipboard") {
            if escaped.is_some() {
                out.push(token("my clipboard", Kind::Literal));
                i = end;
                continue;
            }
            if let Some(quoted) = clipboard.and_then(format_clipboard_splice) {
                let mut spliced = token(quoted, Kind::Literal);
                spliced.generated = true;
                spliced.spliced = true;
                out.push(spliced);
                i = end;
                continue;
            }
        }
        if let Some((name, end)) = WORD_COMMANDS
            .iter()
            .find_map(|name| phrase(&ts, start, name).map(|end| (*name, end)))
        {
            if escaped.is_some() {
                out.push(token(name, Kind::Literal));
                i = end;
                continue;
            }
            if name == "bullet point" {
                start_item(&mut out, "-");
                i = end;
                if ts
                    .get(i)
                    .is_some_and(|t| matches!(t.text.as_str(), "," | "." | ":"))
                {
                    i += 1;
                }
                continue;
            }
            if name == "all caps" {
                if let Some(w) = next_word(&ts, end) {
                    out.push(token(ts[w].text.to_uppercase(), Kind::Literal));
                    i = w + 1;
                    continue;
                }
            } else if let Some((text, stop)) = code_case(&ts, name, end) {
                out.push(token(text, Kind::Literal));
                i = stop;
                continue;
            }
        }
        if let Some((name, end)) = ["hashtag", "hash tag"]
            .iter()
            .find_map(|name| phrase(&ts, start, name).map(|end| (*name, end)))
        {
            if escaped.is_some() {
                out.push(token(name, Kind::Literal));
                i = end;
                continue;
            }
            let is =
                |t: &Token, words: &[&str]| words.contains(&t.text.to_ascii_lowercase().as_str());
            let noun = out
                .iter()
                .rfind(|t| t.kind != Kind::Space)
                .is_some_and(|t| is(t, &DETERMINERS));
            if let Some(j) = next_word(&ts, end)
                .filter(|&j| !noun && !is(&ts[j], &DETERMINERS) && !is(&ts[j], &CONNECTIVES))
            {
                out.push(generated_word(format!("#{}", ts[j].text)));
                i = j + 1;
                continue;
            }
        }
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
            if escaped.is_none() && symbol == "\"" {
                let opening = name == "open quote";
                if !opening {
                    while out.last().is_some_and(|t| t.kind == Kind::Space) {
                        out.pop();
                    }
                    // Recognition often pauses with a comma before "close quote".
                    if out.last().is_some_and(|t| t.text == "," && !t.generated) {
                        out.pop();
                    }
                }
                // shortcut: a closing quote needs an open quote in the same recording;
                // carry quote state in clean_text_after if users split quotes.
                let closes = opening
                    || out
                        .iter()
                        .rfind(|t| t.kind == Kind::Open || closing_quote(t))
                        .is_some_and(|t| t.kind == Kind::Open);
                let ended = out
                    .last()
                    .is_some_and(|t| matches!(t.text.as_str(), "." | "!" | "?"));
                if closes {
                    let mut quote = token(symbol, if opening { Kind::Open } else { kind });
                    quote.generated = true;
                    out.push(quote);
                }
                i = end;
                // `"why?".`: the quoted sentence already ended.
                if closes
                    && !opening
                    && ended
                    && ts
                        .get(i)
                        .is_some_and(|t| matches!(t.text.as_str(), "." | ","))
                {
                    i += 1;
                }
                if opening {
                    // The quote hugs its first word.
                    if ts
                        .get(i)
                        .is_some_and(|t| PUNCTUATION.contains(&t.text.as_str()))
                    {
                        i += 1;
                    }
                    while ts.get(i).is_some_and(|t| t.kind == Kind::Space) {
                        i += 1;
                    }
                }
                continue;
            }
            if escaped.is_none() && symbol.is_empty() {
                scratch(&mut out);
                i = end;
                if ts
                    .get(i)
                    .is_some_and(|t| PUNCTUATION.contains(&t.text.as_str()))
                {
                    i += 1;
                }
                continue;
            }
            if escaped.is_none() && PUNCTUATION.contains(&symbol) {
                while out.last().is_some_and(|t: &Token| t.kind == Kind::Space) {
                    out.pop();
                }
                // Recognition often punctuates before the spoken mark.
                if out
                    .last()
                    .is_some_and(|t| t.text == symbol || matches!(t.text.as_str(), "," | "."))
                {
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
                    .is_some_and(|t| PUNCTUATION.contains(&t.text.as_str()))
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
/// Words a speaker stutters on. Doubles of other words are often meant:
/// "that that", "had had", "talk to to", "plan A a", "log in in".
const STUTTERS: [&str; 13] = [
    "i", "we", "he", "she", "they", "the", "an", "and", "but", "or", "of", "with", "this",
];
/// "I I think" -> "I think"; "we should, we should go" -> "we should go".
/// Phrases of two or three words must start with a subject pronoun and
/// restart after a comma: "give the dog the dog food" is meant.
fn repeats(mut ts: Vec<Token>) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    'scan: while i < ts.len() {
        if word_at(&ts, i).is_some_and(|w| STUTTERS.contains(&w.as_str())) {
            // A comma usually separates clauses ("thank you, you"), unless the
            // phrase opens one: "I, I think".
            let clause_start = out.iter().rfind(|t| t.kind != Kind::Space).is_none_or(|t| {
                t.kind == Kind::Break || matches!(t.text.as_str(), "," | "." | "!" | "?")
            });
            let subject = matches!(
                ts[i].text.to_ascii_lowercase().as_str(),
                "i" | "we" | "he" | "she" | "they"
            );
            for n in (1..=if subject { 3 } else { 1 }).rev() {
                let (mut words, mut end) = (vec![ts[i].text.as_str()], i + 1);
                while words.len() < n
                    && let Some(j) = next_word(&ts, end)
                {
                    words.push(&ts[j].text);
                    end = j + 1;
                }
                if words.len() < n {
                    continue;
                }
                let words = words.join(" ");
                let comma =
                    clause_start && ts.get(end).is_some_and(|t| t.text == "," && !t.generated);
                let mut again = end + usize::from(comma);
                // Filler removal can leave several spaces: "I uh I think".
                let gap = again;
                while ts.get(again).is_some_and(|t| t.kind == Kind::Space) {
                    again += 1;
                }
                // "the things we say we say for a reason" repeats on purpose;
                // a phrase only collapses when a comma marks the restart.
                if again == gap || n > 1 && !comma {
                    continue;
                }
                // "we won, we won!" and "I know, I know." repeat on purpose; a
                // restart goes on: "I, I think".
                let continues = |after: usize| {
                    ts[after..]
                        .iter()
                        .find(|t| t.kind != Kind::Space)
                        .is_some_and(|t| t.kind == Kind::Word)
                };
                if phrase(&ts, again, &words).is_some_and(|after| !comma || continues(after)) {
                    // Drop the first copy, keep its capital, and rescan for "I I I".
                    ts[again].text = ts[i].text.clone();
                    i = again;
                    continue 'scan;
                }
            }
        }
        out.push(ts[i].clone());
        i += 1;
    }
    out
}

/// Tech terms that recognition often lowercases.
const TERMS: &str = "AI API APIs AWS CI CLI CPU CPUs CSS CSV CUDA DNS GitHub GitLab GPU GPUs GraphQL HTML \
    HTTP HTTPS IDE IDEs JavaScript JSON JWT Kubernetes Linux LLM LLMs MySQL NVIDIA OAuth \
    OpenAI PDF PDFs PostgreSQL PR PRs PyTorch SDK SDKs SQL SQLite SSH TOML TypeScript Ubuntu \
    UI URL URLs USB UX VPN Wayland WebSocket YAML YouTube";
/// The built-in spelling of `word`, or the user's vocabulary spelling of it.
/// None when a user replacement mentions it or its `spoken` form ("a p i"),
/// or an older, case-sensitive replacement matches inside it ("hub").
fn term(
    word: &str,
    spoken: &str,
    vocabulary: &[String],
    replacements: &[Replacement],
) -> Option<String> {
    let found = TERMS
        .split_whitespace()
        .find(|t| t.eq_ignore_ascii_case(word))?;
    let spoken = spoken.to_lowercase();
    let mentions = |text: &str, word: &str| {
        replace_phrase(text, word, "\0", true, &mut Vec::new(), false) != text
    };
    if replacements.iter().any(|r| {
        let from = r.from.trim().to_lowercase();
        !from.is_empty()
            && (mentions(&from, found)
                || mentions(&from, &spoken)
                || !r.whole_word && spoken.contains(&from))
    }) {
        return None;
    }
    Some(
        vocabulary
            .iter()
            .map(|v| v.trim())
            .find(|v| v.eq_ignore_ascii_case(found))
            .unwrap_or(found)
            .to_owned(),
    )
}
fn single_letter(t: &Token) -> bool {
    t.kind == Kind::Word && t.text.chars().count() == 1 && t.text.chars().all(char::is_alphabetic)
}
/// Part of a path, file name or identifier: "/usr/bin/ssh", "file.json".
fn embedded(ts: &[Token], i: usize) -> bool {
    let mark = |t: Option<&Token>, marks: &str| {
        t.is_some_and(|t| t.kind == Kind::Mark && marks.contains(t.text.as_str()))
    };
    mark(i.checked_sub(1).and_then(|j| ts.get(j)), "/\\._~=-@#$")
        || mark(ts.get(i + 1), "/\\_=")
        || mark(ts.get(i + 1), ".") && ts.get(i + 2).is_some_and(|t| t.kind == Kind::Word)
}
/// "github" -> "GitHub", "prs" -> "PRs", "a p i" and "A-P-I" -> "API".
fn terms(ts: Vec<Token>, vocabulary: &[String], replacements: &[Replacement]) -> Vec<Token> {
    let longest = TERMS.split_whitespace().map(str::len).max().unwrap_or(0);
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    'scan: while i < ts.len() {
        // Spelled letters, at least three so "a I" stays prose.
        let mut letters = vec![i];
        while single_letter(&ts[i])
            && letters.len() < longest
            && let Some(j) = next_word(&ts, *letters.last().unwrap() + 1)
            && single_letter(&ts[j])
        {
            letters.push(j);
        }
        for n in (3..=letters.len()).rev() {
            let run = &letters[..n];
            if embedded(&ts, run[0]) || embedded(&ts, run[n - 1]) {
                continue;
            }
            let spoken: Vec<&str> = run.iter().map(|&j| ts[j].text.as_str()).collect();
            if let Some(text) = term(
                &spoken.concat(),
                &spoken.join(" "),
                vocabulary,
                replacements,
            ) {
                out.push(generated_word(text));
                i = letters[n - 1] + 1;
                continue 'scan;
            }
        }
        let mut t = ts[i].clone();
        if t.kind == Kind::Word && !embedded(&ts, i) {
            let (stem, suffix) = t
                .text
                .strip_suffix("'s")
                .map(|s| (s, "'s"))
                .or_else(|| t.text.strip_suffix("’s").map(|s| (s, "’s")))
                .unwrap_or((&t.text, ""));
            let spelled = stem.split('-').collect::<Vec<_>>();
            let stem = if spelled.len() > 1 && spelled.iter().all(|p| p.chars().count() == 1) {
                spelled.concat()
            } else {
                stem.to_owned()
            };
            if let Some(text) = term(&stem, &t.text, vocabulary, replacements) {
                t = generated_word(text + suffix);
            }
        }
        out.push(t);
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
    clean_text_after(input, replacements, options, None)
}
/// Number of the list item that `text` ends with, 0 for a bullet.
fn trailing_item(text: &str) -> Option<u32> {
    let line = text.trim_end().rsplit('\n').next()?;
    if line.starts_with("- ") {
        return Some(0);
    }
    let (number, rest) = line.split_once(". ")?;
    (!rest.is_empty() && !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
        .then(|| number.parse().ok())
        .flatten()
}
/// Cleans a dictation that will be inserted right after `previous`, the text
/// delivered to the same place moments ago: a list it ended with continues
/// ("seventh, ..." becomes "7."), and prose gets a space where needed.
pub fn clean_text_after(
    input: &str,
    replacements: &[Replacement],
    options: &TextCleanupOptions,
    previous: Option<&str>,
) -> String {
    clean_text_after_with_clipboard(input, replacements, options, previous, None)
}

/// Like [`clean_text_after`], supplying optional clipboard text for opt-in
/// spoken "my clipboard" splicing.
pub fn clean_text_after_with_clipboard(
    input: &str,
    replacements: &[Replacement],
    options: &TextCleanupOptions,
    previous: Option<&str>,
    clipboard: Option<&str>,
) -> String {
    let open_list = previous.and_then(trailing_item);
    let mut output = clean_tokens(input, replacements, options, open_list, clipboard);
    let Some(previous) = previous.filter(|p| !p.is_empty() && !output.is_empty()) else {
        return output;
    };
    let continues_list = open_list.is_some() && trailing_item(&format!("\n{output}")).is_some();
    if continues_list && !output.starts_with('\n') {
        output.insert(0, '\n');
    } else if needs_word_space(previous, &output)
        && !output.starts_with([',', '.', '?', '!', ';', ':', ')'])
    {
        output.insert(0, ' ');
    }
    output
}
fn clean_tokens(
    input: &str,
    replacements: &[Replacement],
    options: &TextCleanupOptions,
    open_list: Option<u32>,
    clipboard: Option<&str>,
) -> String {
    let mut ts = scan(input);
    let originally_substantive = ts
        .iter()
        .any(|t| matches!(t.kind, Kind::Word | Kind::Literal));
    if options.english {
        if options.spoken_commands {
            ts = commands(ts, options.spoken_clipboard_splice, clipboard);
        }
        if options.remove_fillers {
            ts = repeats(fillers(ts));
        }
        if options.self_corrections {
            ts = corrections(ts);
        }
        if options.spoken_commands {
            ts = lists(ts, open_list.filter(|&n| n > 0));
        }
        if options.normalize_numbers_dates {
            ts = normalize(ts, options.numbers_as_digits);
        }
        if options.smart_punctuation {
            ts = terms(ts, &options.vocabulary, replacements);
        }
    }
    let substantive = ts
        .iter()
        .any(|t| matches!(t.kind, Kind::Word | Kind::Literal));
    let explicit_command = ts.iter().any(|t| t.generated);
    if !substantive && !explicit_command && originally_substantive {
        return String::new();
    }
    let (output, protected_ranges, starts) = format_tokens(&ts, options.smart_punctuation);
    // Sounds-like spellings run last and never suppress built-in term casing.
    let user_rules = replacements.len();
    let replacements: Vec<Replacement> = replacements
        .iter()
        .chain(&options.sounds_like)
        .cloned()
        .collect();
    apply_replacements_preserving(
        &output,
        &protected_ranges,
        &starts,
        &replacements,
        user_rules,
    )
}

/// Applies ordered phrase replacements only outside `protected_ranges` so
/// spliced clipboard literals are never mutated by replacement rules. The first
/// `capitalize` rules, when whole-word, keep the capital of a sentence start.
fn apply_replacements_preserving(
    text: &str,
    protected_ranges: &[(usize, usize)],
    starts: &[usize],
    replacements: &[Replacement],
    capitalize: usize,
) -> String {
    if replacements.is_empty() {
        return text.to_owned();
    }
    let apply = |start: usize, end: usize| {
        let mut out = text[start..end].to_owned();
        let mut starts: Vec<(usize, bool)> = starts
            .iter()
            .filter(|&&s| (start..end).contains(&s))
            .map(|s| (s - start, false))
            .collect();
        for (n, rule) in replacements.iter().enumerate() {
            let (to, whole) = (&rule.to, rule.whole_word);
            let from = if whole { rule.from.trim() } else { &rule.from };
            if !from.is_empty() {
                // A rule that changes only the case, such as "npm", is there to set it.
                let recase = from.to_lowercase() == to.to_lowercase();
                let cased = recase || to.chars().any(char::is_uppercase);
                let capital = whole && n < capitalize && !cased;
                out = replace_phrase(&out, from, to, whole, &mut starts, capital);
            }
        }
        // Last, so every rule still sees exactly what the earlier ones wrote.
        for &(i, _) in starts.iter().rev().filter(|s| s.1) {
            if let Some(c) = out[i..].chars().next().filter(|_| plain_word_at(&out, i)) {
                out.replace_range(i..i + c.len_utf8(), &c.to_uppercase().to_string());
            }
        }
        out
    };
    if protected_ranges.is_empty() {
        return apply(0, text.len());
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for &(start, end) in protected_ranges {
        let start = start.clamp(cursor, text.len());
        let end = end.clamp(start, text.len());
        if start > cursor {
            out.push_str(&apply(cursor, start));
        }
        out.push_str(&text[start..end]);
        cursor = end;
    }
    if cursor < text.len() {
        out.push_str(&apply(cursor, text.len()));
    }
    out
}

/// Byte length of `needle` at the start of `hay`, compared case-insensitively.
fn match_len(hay: &str, needle: &str) -> Option<usize> {
    let mut chars = hay.char_indices();
    for n in needle.chars() {
        let (_, c) = chars.next()?;
        if !c.to_lowercase().eq(n.to_lowercase()) {
            return None;
        }
    }
    Some(chars.next().map_or(hay.len(), |(i, _)| i))
}
/// Whether the word at `i` can take a sentence's capital: plain and lowercase,
/// not "iPhone" or part of an address, path, option or call.
fn plain_word_at(text: &str, i: usize) -> bool {
    let opens = |c: char| c.is_whitespace() || matches!(c, '"' | '“' | '‘' | '\'' | '(' | '[');
    let word = text[i..].split_whitespace().next().unwrap_or_default();
    let closing = [',', '.', '!', '?', ';', ':', '"', '”', '’', '\'', ')', ']'];
    text[..i].chars().next_back().is_none_or(opens)
        && !word.contains("::")
        && word
            .trim_end_matches(closing)
            .chars()
            .all(|c| c.is_alphabetic() && !c.is_uppercase() || matches!(c, '\'' | '’' | '-'))
}
/// Replaces `from`, matching whole words in any case or else exact substrings.
/// `starts` holds the sentence starts `format_tokens` capitalized. They move to
/// their new offsets, and one that is replaced is marked with `capital`.
fn replace_phrase(
    text: &str,
    from: &str,
    to: &str,
    whole_word: bool,
    starts: &mut Vec<(usize, bool)>,
    capital: bool,
) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut moved = Vec::with_capacity(starts.len());
    let mut pending = starts.iter().copied().peekable();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let matched = if whole_word {
            match_len(rest, from).filter(|&len| {
                text[..i].chars().next_back().is_none_or(|c| !word(c))
                    && rest[len..].chars().next().is_none_or(|c| !word(c))
            })
        } else {
            rest.starts_with(from).then_some(from.len())
        };
        // Starts inside the phrase just replaced are gone.
        while pending.next_if(|s| s.0 < i).is_some() {}
        if let Some((_, marked)) = pending.next_if(|s| s.0 == i) {
            moved.push((out.len(), if matched.is_some() { capital } else { marked }));
        }
        if let Some(len) = matched {
            out.push_str(to);
            i += len;
            continue;
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    *starts = moved;
    out
}

/// Returns the text, the spliced clipboard ranges, and the byte offsets of the
/// sentence starts it capitalized.
fn format_tokens(ts: &[Token], smart: bool) -> (String, Vec<(usize, usize)>, Vec<usize>) {
    let mut out = String::new();
    let mut protected_ranges = Vec::new();
    let mut starts = Vec::new();
    let mut pending_space = false;
    let mut capitalize = true;
    let mut after_sentence_period = false;
    let mut paragraph_has_non_spliced = false;
    let mut last_was_spliced = false;
    for (i, t) in ts.iter().enumerate() {
        match t.kind {
            Kind::Space => {
                pending_space = true;
                continue;
            }
            Kind::Item => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(&t.text);
                capitalize = true;
                after_sentence_period = false;
                pending_space = false;
                paragraph_has_non_spliced = true;
                last_was_spliced = false;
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
                    finish_paragraph(&mut out, last_was_spliced, paragraph_has_non_spliced);
                    capitalize = true;
                    paragraph_has_non_spliced = false;
                    last_was_spliced = false;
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
        // Spoken quotes hug the words they enclose, even in raw style.
        let hugs = closing_quote(t)
            || ts[..i]
                .iter()
                .rfind(|t| t.kind != Kind::Space)
                .is_some_and(|t| t.kind == Kind::Open);
        let prior = out.chars().next_back();
        let separated = prior.is_some_and(|c| matches!(c, ',' | ';' | '!' | '?' | ':'))
            || after_sentence_period;
        let numeric_separator = matches!(prior, Some(':' | ','))
            && t.text.chars().next().is_some_and(|c| c.is_ascii_digit())
            && !pending_space;
        if !(out.is_empty() || out.ends_with('\n') || smart && closing || hugs)
            && (pending_space
                || (smart && separated && !numeric_separator && needs_word_space(&out, &t.text)))
            && !prior.is_some_and(|c| matches!(c, '(' | '[' | '{'))
        {
            out.push(' ');
        }
        if smart && capitalize && t.kind == Kind::Word && !t.generated {
            let mut word = t.text.clone();
            if let Some(c) = word.chars().next().filter(|c| c.is_alphabetic()) {
                word.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
            }
            starts.push(out.len());
            out.push_str(&word);
            capitalize = false;
        } else {
            let start = out.len();
            out.push_str(&t.text);
            if t.spliced {
                protected_ranges.push((start, out.len()));
            }
            if matches!(t.kind, Kind::Literal | Kind::Word) {
                capitalize = false;
            }
        }
        if t.spliced {
            last_was_spliced = true;
        } else if !(t.kind == Kind::Mark && matches!(t.text.as_str(), ")" | "]" | "}")) {
            paragraph_has_non_spliced = true;
            last_was_spliced = false;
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
        finish_paragraph(&mut out, last_was_spliced, paragraph_has_non_spliced);
    }
    (out, protected_ranges, starts)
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
    if closing_quote(previous) {
        return ts.get(i + 1).is_none_or(|t| t.text != ".");
    }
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
fn finish_paragraph(out: &mut String, last_was_spliced: bool, paragraph_has_non_spliced: bool) {
    let trailing_newlines = out.len() - out.trim_end_matches('\n').len();
    let end = out.len() - trailing_newlines;
    let text = &out[..end];
    let last_line = text.rsplit('\n').next().unwrap_or("");
    if text.trim().is_empty() {
        return;
    }
    if trailing_item(last_line).is_some() {
        // List items read as fragments; keep them uniform without periods.
        if text.ends_with('.') && !text.ends_with("..") {
            out.remove(end - 1);
        }
        return;
    }
    if last_was_spliced {
        // Never mutate spliced clipboard text by moving a period inside its quotes.
        if !paragraph_has_non_spliced || ends_sentence(text) {
            return;
        }
        out.insert(end, '.');
        return;
    }
    if ends_sentence(text) || !last_line.chars().any(char::is_alphanumeric) {
        return;
    }
    let insertion = text.trim_end_matches(['"', '\'', '”', '’', ')', ']']).len();
    if let Some(c) = text[..insertion].chars().next_back()
        && (c.is_alphanumeric() || c == '%')
    {
        out.insert(insertion, if is_cjk(c) { '。' } else { '.' });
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
    .or_else(|| {
        [
            "thirtieth",
            "fortieth",
            "fiftieth",
            "sixtieth",
            "seventieth",
            "eightieth",
            "ninetieth",
        ]
        .iter()
        .position(|&v| v == s)
        .map(|n| 30 + n as u32 * 10)
    })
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
    if ord && let Some(n) = ordinal(&s) {
        return Some((n, i + 1));
    }
    let n = s.parse::<u32>().ok().or_else(|| small_number(&s))?;
    if (20..=90).contains(&n)
        && n % 10 == 0
        && ts.get(i + 1).is_some_and(|t| t.kind == Kind::Space)
        && let Some(next) = ts.get(i + 2).filter(|t| t.kind == Kind::Word)
    {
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
    Some((n, i + 1))
}
/// Minutes spoken as "oh five" after a clock hour.
fn oh_minute(ts: &[Token], i: usize) -> Option<(u32, usize)> {
    if !ts.get(i)?.text.eq_ignore_ascii_case("oh") {
        return None;
    }
    number(ts, next_word(ts, i + 1)?, false).filter(|&(d, _)| (1..10).contains(&d))
}
/// A clock suffix and the index after it. `am`/`pm` joins the time (`3pm`);
/// Whisper's dotted `a.m.`/`p.m.` keeps its spelling after a space, and its
/// final dot stays a separate token so it can still end a sentence.
fn meridiem(ts: &[Token], i: usize) -> Option<(String, usize)> {
    let first = ts.get(i)?.text.to_ascii_lowercase();
    if matches!(first.as_str(), "am" | "pm") {
        return Some((first, i + 1));
    }
    let dotted = matches!(first.as_str(), "a" | "p")
        && ts.get(i + 1)?.text == "."
        && ts.get(i + 2)?.text.eq_ignore_ascii_case("m")
        // Not an initialism such as "A.M.E.".
        && !(ts.get(i + 3).is_some_and(|t| t.text == ".")
            && ts.get(i + 4).is_some_and(|t| t.kind == Kind::Word));
    dotted.then(|| {
        let text: String = ts[i..i + 3].iter().map(|t| t.text.as_str()).collect();
        (format!(" {text}"), i + 3)
    })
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
fn cardinal_word(s: &str) -> Option<u64> {
    if let Some((a, b)) = s.split_once('-') {
        let (a, b) = (small_number(a)?, small_number(b)?);
        return (a >= 20 && a % 10 == 0 && (1..10).contains(&b)).then_some((a + b) as u64);
    }
    small_number(s).map(u64::from)
}
/// Ordinal word value, including compounds such as "twenty-first".
fn ordinal_word(s: &str) -> Option<u64> {
    if let Some((a, b)) = s.split_once('-') {
        let (a, b) = (small_number(a)?, ordinal(b)?);
        return (a >= 20 && a % 10 == 0 && (1..10).contains(&b)).then_some((a + b) as u64);
    }
    ordinal(s).map(u64::from)
}
fn word_at(ts: &[Token], i: usize) -> Option<String> {
    ts.get(i)
        .filter(|t| t.kind == Kind::Word)
        .map(|t| t.text.to_ascii_lowercase())
}
struct Spoken {
    value: u64,
    end: usize,
    words: usize,
    ordinal: bool,
}
/// Parses a spelled-out number such as "one hundred and three", "twenty-one
/// thousand", "twenty first" or the year form "nineteen ninety nine".
fn cardinal(ts: &[Token], start: usize) -> Option<Spoken> {
    #[derive(PartialEq, Clone, Copy)]
    enum Last {
        None,
        Unit,
        Teen,
        Tens,
        Hundred,
        Scale,
    }
    let (mut total, mut current, mut last, mut last_scale) = (0u64, 0u64, Last::None, u64::MAX);
    let (mut i, mut end, mut words, mut is_ordinal) = (start, start, 0, false);
    while let Some(s) = word_at(ts, i) {
        let accepted = if s == "hundred" {
            if matches!(last, Last::Unit | Last::Teen | Last::Tens) && (1..100).contains(&current) {
                current *= 100;
                last = Last::Hundred;
                true
            } else {
                false
            }
        } else if let Some(scale) = match s.as_str() {
            "thousand" => Some(1_000),
            "million" => Some(1_000_000),
            "billion" => Some(1_000_000_000),
            _ => None,
        } {
            if last != Last::None && last != Last::Scale && current > 0 && scale < last_scale {
                total += current * scale;
                current = 0;
                last_scale = scale;
                last = Last::Scale;
                true
            } else {
                false
            }
        } else if s == "and" {
            // Only inside a number: "one hundred and three".
            if matches!(last, Last::Hundred | Last::Scale)
                && next_word(ts, i + 1).is_some_and(|j| {
                    let w = ts[j].text.to_ascii_lowercase();
                    cardinal_word(&w).is_some() || ordinal_word(&w).is_some()
                })
            {
                i += 2;
                continue;
            }
            false
        } else if let Some((n, ord)) = cardinal_word(&s)
            .map(|n| (n, false))
            .or_else(|| ordinal_word(&s).map(|n| (n, true)))
        {
            let open = matches!(last, Last::None | Last::Hundred | Last::Scale);
            let kind = if s.contains('-') || n >= 20 {
                Last::Tens
            } else if n >= 10 {
                Last::Teen
            } else {
                Last::Unit
            };
            let fits = open
                || (kind == Last::Unit
                    && n > 0
                    && last == Last::Tens
                    && current % 10 == 0
                    && !ts[end - 1].text.contains('-'));
            if fits && !(n == 0 && last != Last::None) {
                current += n;
                last = kind;
                is_ordinal = ord;
                true
            } else if !ord
                && total == 0
                && words > 0
                && (11..=20).contains(&current)
                && matches!(kind, Last::Teen | Last::Tens)
            {
                // Year form: "nineteen ninety nine", "twenty twenty four".
                let rest = cardinal(ts, i)?;
                if rest.ordinal || !(10..100).contains(&rest.value) {
                    break;
                }
                return Some(Spoken {
                    value: current * 100 + rest.value,
                    end: rest.end,
                    words: words + rest.words,
                    ordinal: false,
                });
            } else {
                false
            }
        } else {
            false
        };
        if !accepted {
            break;
        }
        words += 1;
        end = i + 1;
        if is_ordinal {
            break;
        }
        match next_word(ts, end) {
            Some(j) => i = j,
            None => break,
        }
    }
    (words > 0 && last != Last::None).then_some(Spoken {
        value: total + current,
        end,
        words,
        ordinal: is_ordinal,
    })
}
/// Three or more digits read one at a time: "five five five oh one".
fn digit_string(ts: &[Token], start: usize) -> Option<(String, usize)> {
    let (mut digits, mut end, mut i) = (String::new(), start, start);
    let mut pending_oh = 0;
    while let Some(s) = word_at(ts, i) {
        if s == "oh" && !digits.is_empty() {
            pending_oh += 1;
        } else if let Some(d) = small_number(&s).filter(|&d| d < 10) {
            // A trailing "oh" is more likely the interjection, so zeros are
            // only committed once another digit follows.
            digits.extend(std::iter::repeat_n('0', pending_oh));
            pending_oh = 0;
            digits.push(char::from_digit(d, 10).unwrap());
            end = i + 1;
        } else {
            break;
        }
        match next_word(ts, i + 1) {
            Some(j) => i = j,
            None => break,
        }
    }
    if digits.len() >= 3 {
        Some((digits, end))
    } else {
        None
    }
}
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    if n < 10_000 {
        return digits;
    }
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
fn ordinal_suffix(n: u64) -> &'static str {
    match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}
/// Words joined by spoken "dot": "example dot com".
fn dotted(ts: &[Token], start: usize) -> Option<(Vec<String>, usize)> {
    let valid = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let first = word_at(ts, start).filter(|w| valid(w))?;
    let (mut parts, mut end) = (vec![first], start + 1);
    while let Some(d) = next_word(ts, end).filter(|&d| ts[d].text.eq_ignore_ascii_case("dot")) {
        let Some(w) = next_word(ts, d + 1).filter(|&w| valid(&ts[w].text)) else {
            break;
        };
        parts.push(ts[w].text.to_ascii_lowercase());
        end = w + 1;
    }
    Some((parts, end))
}
fn domain(ts: &[Token], start: usize) -> Option<(String, usize)> {
    let (parts, end) = dotted(ts, start)?;
    let name = parts.join(".");
    looks_like_domain(&name).then_some((name, end))
}
/// "john at example dot com", "example dot com".
fn address(ts: &[Token], start: usize) -> Option<(String, usize)> {
    let (local, end) = dotted(ts, start)?;
    if let Some(at) = next_word(ts, end).filter(|&a| ts[a].text.eq_ignore_ascii_case("at"))
        && let Some((host, stop)) = next_word(ts, at + 1).and_then(|h| domain(ts, h))
    {
        return Some((format!("{}@{host}", local.join(".")), stop));
    }
    domain(ts, start)
}
fn spoken_day(s: &str) -> bool {
    matches!(
        s,
        "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
            | "today"
            | "tomorrow"
            | "tonight"
            | "yesterday"
    )
}
fn number_part(s: &str) -> bool {
    cardinal_word(s).is_some()
        || ordinal_word(s).is_some()
        || s.chars().all(|c| c.is_ascii_digit())
        || matches!(s, "hundred" | "thousand" | "million" | "billion" | "point")
}
/// A value that can be corrected, with an optional following noun or unit.
fn correctable(ts: &[Token], start: usize) -> Option<(bool, usize, Option<usize>)> {
    let first = word_at(ts, start)?;
    if spoken_day(&first) {
        return Some((false, start + 1, None));
    }
    if !number_part(&first) || first == "point" {
        return None;
    }
    let mut end = start + 1;
    while let Some(j) = next_word(ts, end) {
        let w = ts[j].text.to_ascii_lowercase();
        let joins = w == "and"
            && next_word(ts, j + 1).is_some_and(|k| number_part(&ts[k].text.to_ascii_lowercase()));
        if !number_part(&w) && !joins {
            break;
        }
        end = j + 1;
    }
    let unit = next_word(ts, end).filter(|&j| correction_marker(ts, j).is_none());
    Some((true, end, unit))
}
const CORRECTION_MARKERS: [&str; 7] = [
    "no wait",
    "i mean",
    "or rather",
    "make that",
    "actually",
    "sorry",
    "no",
];
fn correction_marker(ts: &[Token], at: usize) -> Option<usize> {
    CORRECTION_MARKERS.iter().find_map(|m| phrase(ts, at, m))
}
/// Skip spaces and pause punctuation between a value and its correction.
fn skip_pause(ts: &[Token], mut i: usize) -> usize {
    while ts.get(i).is_some_and(|t| {
        t.kind == Kind::Space
            || t.kind == Kind::Mark && matches!(t.text.as_str(), "," | "." | "…" | "-" | "—")
    }) {
        i += 1;
    }
    i
}
/// "two, actually three" -> "three"; "Tuesday, no, Wednesday" -> "Wednesday".
/// Only numbers and days are corrected; arbitrary words are too ambiguous.
fn corrections(ts: Vec<Token>) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    'scan: while i < ts.len() {
        if let Some((numeric, end, unit)) = correctable(&ts, i) {
            let mut candidates = vec![(end, None)];
            if let Some(u) = unit {
                candidates.insert(0, (u + 1, Some(u)));
            }
            for (after, unit) in candidates {
                let Some(marker_end) = correction_marker(&ts, skip_pause(&ts, after)) else {
                    continue;
                };
                let k = skip_pause(&ts, marker_end);
                let Some((same, end2, _)) = correctable(&ts, k) else {
                    continue;
                };
                if same != numeric {
                    continue;
                }
                // "two apples, no, three" keeps the noun for the new value.
                let bare = ts[end2..]
                    .iter()
                    .find(|t| t.kind != Kind::Space)
                    .is_none_or(|t| t.kind != Kind::Word);
                // A lone "one" is a pronoun unless it ends the sentence or takes
                // am/pm: "five, no one came", "actually one, sadly, never" and
                // "no one" are not corrections. Wrongly skipping beats deleting words.
                // Repeating the noun ("two tickets, no, one ticket") also ends it.
                let stem = |w: &str| w.to_ascii_lowercase().trim_end_matches('s').to_owned();
                let ends_value = ts[end2..]
                    .iter()
                    .find(|t| t.kind != Kind::Space)
                    .is_none_or(|t| {
                        matches!(
                            t.text.to_ascii_lowercase().as_str(),
                            "." | "!" | "?" | ";" | ":" | ")" | "am" | "pm"
                        ) || unit.is_some_and(|u| stem(&t.text) == stem(&ts[u].text))
                    });
                if end2 == k + 1
                    && ts[k].text.eq_ignore_ascii_case("one")
                    && (!ends_value
                        || ts[marker_end - 1].text.eq_ignore_ascii_case("no")
                            && ts[marker_end..k].iter().all(|t| t.kind == Kind::Space))
                {
                    continue;
                }
                if let Some(u) = unit.filter(|_| bare) {
                    out.extend_from_slice(&ts[k..end2]);
                    out.push(token(" ", Kind::Space));
                    out.push(ts[u].clone());
                    i = end2;
                } else {
                    // Rescan so "four, no five, no six" chains.
                    i = k;
                }
                continue 'scan;
            }
        }
        out.push(ts[i].clone());
        i += 1;
    }
    out
}
/// "one" is often a pronoun rather than a quantity.
fn pronoun_one(ts: &[Token], out: &[Token], end: usize) -> bool {
    let prev = out
        .iter()
        .rev()
        .find(|t| t.kind != Kind::Space)
        .filter(|t| t.kind == Kind::Word)
        .map(|t| t.text.to_ascii_lowercase());
    let next = next_word(ts, end).map(|j| ts[j].text.to_ascii_lowercase());
    prev.is_some_and(|p| {
        matches!(
            p.as_str(),
            "no" | "the"
                | "by"
                | "this"
                | "that"
                | "which"
                | "each"
                | "every"
                | "any"
                | "another"
                | "only"
                | "last"
                | "little"
                | "loved"
                | "same"
                | "right"
                | "wrong"
                | "big"
        )
    }) || next.is_some_and(|n| matches!(n.as_str(), "another" | "by" | "day" | "of"))
}
fn previous_word(out: &[Token]) -> Option<String> {
    out.iter()
        .rev()
        .find(|t| t.kind != Kind::Space)
        .filter(|t| t.kind == Kind::Word)
        .map(|t| t.text.to_ascii_lowercase())
}
/// Digits for the number starting at `i`, with its unit where one is spoken.
fn digits_at(ts: &[Token], out: &[Token], i: usize) -> Option<(Token, usize)> {
    if let Some((digits, end)) = digit_string(ts, i) {
        return Some((token(digits, Kind::Literal), end));
    }
    // "at three thirty" is a clock time even without am or pm.
    if previous_word(out).as_deref() == Some("at")
        && let Some((hour, e1)) = number(ts, i, false).filter(|&(h, _)| (1..=12).contains(&h))
        && let Some((minute, e2)) = next_word(ts, e1).and_then(|j| number(ts, j, false))
    {
        let more = next_word(ts, e2).is_some_and(|j| numeric_word(&ts[j]));
        if (10..60).contains(&minute) && !more {
            return Some((token(format!("{hour}:{minute:02}"), Kind::Literal), e2));
        }
    }
    let spoken = cardinal(ts, i)?;
    let lower = ts[i].text.to_ascii_lowercase();
    if spoken.words == 1 && lower == "one" && pronoun_one(ts, out, spoken.end) {
        return None;
    }
    if spoken.ordinal {
        // First to ninth read better as words.
        if spoken.words == 1 && spoken.value < 10 {
            return None;
        }
        let text = format!("{}{}", grouped(spoken.value), ordinal_suffix(spoken.value));
        return Some((token(text, Kind::Literal), spoken.end));
    }
    let mut text = grouped(spoken.value);
    let mut stop = spoken.end;
    // "three point one four" -> "3.14"
    if let Some(p) = next_word(ts, stop).filter(|&p| ts[p].text.eq_ignore_ascii_case("point")) {
        let mut fraction = String::new();
        let mut k = p + 1;
        while let Some((d, j)) = next_word(ts, k).and_then(|j| {
            small_number(&ts[j].text.to_ascii_lowercase())
                .filter(|&d| d < 10)
                .map(|d| (d, j))
        }) {
            fraction.push(char::from_digit(d, 10).unwrap());
            k = j + 1;
        }
        if !fraction.is_empty() {
            text = format!("{text}.{fraction}");
            stop = k;
        } else if lower == "one" && spoken.words == 1 {
            // "at one point"
            return None;
        }
    }
    if let Some(j) = next_word(ts, stop) {
        let unit = ts[j].text.to_ascii_lowercase();
        if let Some(end) = phrase(ts, j, "percent").or_else(|| phrase(ts, j, "per cent")) {
            return Some((token(format!("{text}%"), Kind::Literal), end));
        }
        let symbol = match unit.as_str() {
            "dollar" | "dollars" => Some("$"),
            "euro" | "euros" => Some("€"),
            "rupee" | "rupees" => Some("₹"),
            _ => None,
        };
        if let Some(symbol) = symbol {
            let mut end = j + 1;
            // "five dollars and twenty cents" -> "$5.20"
            if symbol == "$"
                && !text.contains('.')
                && let Some(cents) = next_word(ts, end)
                    .filter(|&a| ts[a].text.eq_ignore_ascii_case("and"))
                    .and_then(|a| next_word(ts, a + 1))
                    .and_then(|c| cardinal(ts, c))
                    .filter(|c| !c.ordinal && c.value < 100)
                && let Some(unit_end) = next_word(ts, cents.end)
                    .and_then(|u| phrase(ts, u, "cents").or_else(|| phrase(ts, u, "cent")))
            {
                text = format!("{text}.{:02}", cents.value);
                end = unit_end;
            }
            return Some((token(format!("{symbol}{text}"), Kind::Literal), end));
        }
    }
    Some((token(text, Kind::Literal), stop))
}
fn normalize(ts: Vec<Token>, digits: bool) -> Vec<Token> {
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
            if let Some((text, end)) = address(&ts, i) {
                out.push(token(text, Kind::Literal));
                i = end;
                continue;
            }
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
                .is_some_and(|t| {
                    if digits {
                        t.text.eq_ignore_ascii_case("point")
                    } else {
                        numeric_word(t)
                    }
                });
            if !preceding_numeric {
                if let Some((n, end)) = number(&ts, i, false)
                    && let Some(j) = next_word(&ts, end)
                {
                    let mut time = meridiem(&ts, j).map(|m| (0, m));
                    if time.is_none()
                        && let Some((minute, stop)) =
                            oh_minute(&ts, j).or_else(|| number(&ts, j, false))
                    {
                        time = next_word(&ts, stop)
                            .and_then(|k| meridiem(&ts, k))
                            .map(|m| (minute, m));
                    }
                    // The minutes of a written `10:05`, `10: 05` or `3.05` are not an hour.
                    let digits_only = |t: &Token| t.text.bytes().all(|b| b.is_ascii_digit());
                    let mut k = i;
                    if k > 0 && ts[k - 1].kind == Kind::Space {
                        k -= 1;
                    }
                    let written_minutes = digits_only(&ts[i])
                        && k >= 2
                        && matches!(ts[k - 1].text.as_str(), ":" | ".")
                        && digits_only(&ts[k - 2]);
                    if let Some((minute, (suffix, stop))) = time
                        && (1..=12).contains(&n)
                        && minute < 60
                        && !written_minutes
                    {
                        let clock = if minute == 0 {
                            n.to_string()
                        } else {
                            format!("{n}:{minute:02}")
                        };
                        out.push(token(clock + &suffix, Kind::Literal));
                        i = stop;
                        continue;
                    }
                    // Deliberately bounded unit vocabulary, not an arbitrary noun.
                    if !digits
                        && n <= 99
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
                if digits && let Some(token) = digits_at(&ts, &out, i) {
                    out.push(token.0);
                    i = token.1;
                    continue;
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
            numbers_as_digits: false,
            ..Default::default()
        }
    }
    #[test]
    fn lists_code_case_and_replacements() {
        let options = TextCleanupOptions::default();
        for (input, expected) in [
            (
                "Here is the plan. First, buy milk. Second, call mom. Third, rest.",
                "Here is the plan.\n1. Buy milk\n2. Call mom\n3. Rest",
            ),
            (
                "First, buy milk. Second, call mom.",
                "1. Buy milk\n2. Call mom",
            ),
            (
                "Okay, here's the plan. First, buy milk, second, call mom, third, paint the brush, and fourth, sign the autograph. And fifth, open the box, sixth, charge the cables, yeah.",
                "Okay, here's the plan.\n1. Buy milk\n2. Call mom\n3. Paint the brush\n4. Sign the autograph\n5. Open the box\n6. Charge the cables, yeah",
            ),
            (
                "Firstly, plan it, and then secondly, ship it.",
                "1. Plan it\n2. Ship it",
            ),
            (
                "wait a second, I'm first, okay",
                "Wait a second, I'm first, okay.",
            ),
            ("First, buy milk. Then rest.", "First, buy milk. Then rest."),
            (
                "groceries bullet point milk, bullet point eggs",
                "Groceries\n- Milk\n- Eggs",
            ),
            ("rename it to snake case user id", "Rename it to user_id."),
            (
                "use camel case get user name end case here",
                "Use getUserName here.",
            ),
            ("pascal case http client, then", "HttpClient, then."),
            ("kebab case main menu", "main-menu."),
            ("constant case max retries", "MAX_RETRIES."),
            ("literal snake case", "snake case."),
            ("literal all caps", "all caps."),
        ] {
            assert_eq!(
                clean_text_with_options(input, &[], &options),
                expected,
                "{input}"
            );
        }
        let rule = |from: &str, to: &str| Replacement {
            from: from.into(),
            to: to.into(),
            whole_word: true,
        };
        assert_eq!(
            clean_text("cat concatenate Cat.", &[rule("cat", "dog")]),
            "Dog concatenate dog."
        );
        // A replacement keeps the capital of a sentence start, and only there.
        let gonna = [rule("gonna", "going to")];
        for (input, expected) in [
            ("gonna be fine", "Going to be fine."),
            (
                "we meet at five period gonna be late",
                "We meet at 5. Going to be late.",
            ),
            (
                "first, gonna buy milk, second, gonna call mom",
                "1. Going to buy milk\n2. Going to call mom",
            ),
        ] {
            assert_eq!(clean_text(input, &gonna), expected, "{input}");
        }
        let mumble = [rule("mumble", "mumbl")];
        for (input, expected) in [
            (
                "mumble is great. mumble rocks, Mumble too",
                "Mumbl is great. Mumbl rocks, mumbl too.",
            ),
            ("ask Dr. Mumble about it", "Ask Dr. mumbl about it."),
            (
                "ask Dr. new line Mumble for help",
                "Ask Dr.\nmumbl for help.",
            ),
        ] {
            assert_eq!(clean_text(input, &mumble), expected, "{input}");
        }
        assert_eq!(
            clean_text("js is fun", &[rule("js", "JavaScript")]),
            "JavaScript is fun."
        );
        assert_eq!(
            clean_text("eye phone works", &[rule("eye phone", "iPhone")]),
            "iPhone works."
        );
        assert_eq!(
            clean_text(
                "see https://example.com/file.JSON now",
                &[rule("json", "yaml")]
            ),
            "See https://example.com/file.yaml now."
        );
        let mut options = TextCleanupOptions {
            spoken_clipboard_splice: true,
            ..TextCleanupOptions::default()
        };
        let splice = |input: &str, clipboard: &str, options: &TextCleanupOptions| {
            clean_text_after_with_clipboard(input, &mumble, options, None, Some(clipboard))
        };
        assert_eq!(
            splice("check my clipboard Mumble for me", "Mumble", &options),
            "Check \"Mumble\" mumbl for me."
        );
        assert_eq!(
            splice(
                "please rename my clipboard Mumble today",
                "Old name?",
                &options
            ),
            "Please rename \"Old name?\" mumbl today."
        );
        // An earlier substring rule moves the sentence starts it shifts.
        let nyc = Replacement {
            whole_word: false,
            ..rule("Boston", "NYC")
        };
        let rules = [nyc, rule("mumble", "whisper")];
        for (input, expected) in [
            (
                "we live in Boston. we mumble",
                "We live in NYC. We whisper.",
            ),
            (
                "we live in Boston. mumble now",
                "We live in NYC. Whisper now.",
            ),
        ] {
            assert_eq!(clean_text(input, &rules), expected, "{input}");
        }
        // Addresses, paths and identifiers are not ordinary words.
        for to in [
            "me@example.com",
            "https://example.com",
            "src/main.rs",
            "src/",
            "len()",
            "std::",
            "max_retries",
        ] {
            assert_eq!(
                clean_text("my snippet is here", &[rule("my snippet", to)]),
                format!("{to} is here.")
            );
        }
        assert_eq!(
            clean_text("my snippet", &[rule("my snippet", "std::")]),
            "std::."
        );
        // The finished word decides, wherever the rule matched.
        let part = |from: &str, to: &str| Replacement {
            whole_word: false,
            ..rule(from, to)
        };
        for (input, rules, expected) in [
            (
                "/src/bin is missing",
                vec![rule("src", "lib")],
                "/lib/bin is missing.",
            ),
            (
                "--colour is supported",
                vec![rule("colour", "color")],
                "--color is supported.",
            ),
            (
                "my snippet is here",
                vec![rule("my snippet", "iphone"), part("phone", "Phone")],
                "iPhone is here.",
            ),
            (
                "my inbox is down",
                vec![rule("my inbox", "old@example.com"), rule("old", "new")],
                "new@example.com is down.",
            ),
            (
                "open quote gonna go close quote",
                vec![rule("gonna", "going to")],
                "\"Going to go.\"",
            ),
        ] {
            assert_eq!(clean_text(input, &rules), expected, "{input}");
        }
        // A rule that only sets the case wins over the sentence start.
        assert_eq!(
            clean_text("npm install failed", &[rule("NPM", "npm")]),
            "npm install failed."
        );
        // A later rule sees exactly what the earlier one wrote.
        let address = Replacement {
            whole_word: false,
            ..rule("work email", "me@example.com")
        };
        assert_eq!(
            clean_text(
                "my inbox is down",
                &[rule("my inbox", "work email"), address]
            ),
            "me@example.com is down."
        );
        assert_eq!(
            splice("mumble my clipboard period mumble", "x", &options),
            "Mumbl \"x\". Mumbl."
        );
        // Sounds-like spellings keep the vocabulary's own spelling.
        options.sounds_like = vec![rule("git hub", "github")];
        assert_eq!(
            clean_text_with_options("git hub is down", &[], &options),
            "github is down."
        );
        // Without smart punctuation (Raw style) nothing is capitalized.
        options.smart_punctuation = false;
        assert_eq!(
            clean_text_with_options(
                "Kube control get pods",
                &[rule("kube control", "kubectl")],
                &options
            ),
            "kubectl get pods"
        );
        assert_eq!(
            clean_text("ask jira about it", &[rule("jira", "JIRA")]),
            "Ask JIRA about it."
        );
        assert_eq!(
            clean_text("my mumbl's name", &[rule("mumbl", "Mumbl")]),
            "My Mumbl's name."
        );
    }
    #[test]
    fn cjk_smart_punctuation_respects_existing_text() {
        for (input, expected) in [
            ("你好世界", "你好世界。"),
            ("東京に行きます", "東京に行きます。"),
            ("你好,世界", "你好,世界。"),
            ("どうですか？\n\nいいですね", "どうですか？\n\nいいですね。"),
            ("你好，世界！", "你好，世界！"),
            ("请使用 Rust 编程", "请使用 Rust 编程。"),
        ] {
            assert_eq!(clean_text(input, &[]), expected, "{input}");
        }
    }

    #[test]
    fn cjk_continuations_do_not_get_a_leading_space() {
        let mut options = TextCleanupOptions::default();
        assert_eq!(
            clean_text_after("世界", &[], &options, Some("你好")),
            "世界。"
        );
        options.smart_punctuation = false;
        assert_eq!(
            clean_text_after("続き", &[], &options, Some("はい。")),
            "続き"
        );
        assert_eq!(
            clean_text_after("again", &[], &options, Some("Hello")),
            " again"
        );
    }

    #[test]
    fn dictation_continues_previous_delivery() {
        let options = TextCleanupOptions::default();
        let previous = "Okay, here's the plan.\n1. Buy milk\n6. Charge my car";
        for (input, expected) in [
            (
                "Seventh, drop off the boxes. Eighth, plug the cable in the monitor.",
                "\n7. Drop off the boxes\n8. Plug the cable in the monitor",
            ),
            ("seventh, rest", "\n7. Rest"),
            ("bullet point eggs", "\n- Eggs"),
            ("And that's it.", " And that's it."),
            // Only the next number continues the list.
            ("Ninth, rest.", " Ninth, rest."),
        ] {
            assert_eq!(
                clean_text_after(input, &[], &options, Some(previous)),
                expected,
                "{input}"
            );
        }
        assert_eq!(
            clean_text_after("bullet point eggs", &[], &options, Some("List:\n- Milk")),
            "\n- Eggs"
        );
        assert_eq!(
            clean_text_after("second thought", &[], &options, Some("Hello.")),
            " Second thought."
        );
        assert_eq!(
            clean_text_after("next", &[], &options, Some("Hello.\n")),
            "Next."
        );
    }
    #[test]
    fn corrections_and_commands() {
        let options = TextCleanupOptions::default();
        for (input, expected) in [
            ("I need two, actually three", "I need 3."),
            ("meet at two pm, no, three", "Meet at 3pm."),
            ("buy two apples, sorry, three", "Buy 3 apples."),
            ("two apples, actually three oranges", "3 oranges."),
            ("see you Tuesday, I mean Wednesday", "See you Wednesday."),
            ("two actually", "2 actually."),
            ("four, no five, no six", "6."),
            ("at one point I left", "At one point I left."),
            ("one of the best", "One of the best."),
            ("one point five", "1.5."),
            ("I actually like three", "I actually like 3."),
            // Issue #34: pronoun "one" after a marker is not a correction.
            (
                "I called at three no one answered.",
                "I called at 3 no one answered.",
            ),
            (
                "We waited until five, no one came.",
                "We waited until 5, no one came.",
            ),
            (
                "Table two, actually one of them is broken.",
                "Table 2, actually one of them is broken.",
            ),
            (
                "Seats for four, sorry, one more question.",
                "Seats for 4, sorry, 1 more question.",
            ),
            ("I'll take two, no, one", "I'll take 1."),
            ("four, no five, make that one", "1."),
            (
                "We ordered two lunches, actually one never arrived.",
                "We ordered 2 lunches, actually 1 never arrived.",
            ),
            ("I need one more screw", "I need 1 more screw."),
            ("at two, sorry, one pm", "At 1pm."),
            ("two tickets, no, one ticket", "1 ticket."),
            ("it was two, I mean one; fine", "It was 1; fine."),
            (
                "We ordered two lunches, actually one, sadly, never arrived.",
                "We ordered 2 lunches, actually 1, sadly, never arrived.",
            ),
            ("meet at ten, no ten thirty", "Meet at 10:30."),
            (
                "hello period I hate this scratch that I love this",
                "Hello. I love this.",
            ),
            ("I hate this. Scratch that. I love this.", "I love this."),
            ("scratch that", ""),
            ("literal scratch that", "scratch that."),
            ("is it done question mark", "Is it done?"),
            ("wow exclamation point", "Wow!"),
            ("note colon buy milk", "Note: buy milk."),
            ("this is all caps nasa", "This is NASA."),
        ] {
            assert_eq!(
                clean_text_with_options(input, &[], &options),
                expected,
                "{input}"
            );
        }
    }
    #[test]
    fn numbers_as_digits() {
        let options = TextCleanupOptions::default();
        for (input, expected) in [
            ("I have one question", "I have 1 question."),
            ("one", "1."),
            ("give me two or three", "Give me 2 or 3."),
            ("twenty three items", "23 items."),
            ("twenty-three", "23."),
            ("one hundred three items", "103 items."),
            ("one hundred and five", "105."),
            ("twenty three hundred items", "2300 items."),
            ("two thousand twenty four", "2024."),
            ("three million four hundred thousand", "3,400,000."),
            ("nineteen ninety nine", "1999."),
            ("twenty twenty four", "2024."),
            ("three point one four", "3.14."),
            ("five five five", "555."),
            ("call five five five oh one two three", "Call 5550123."),
            ("twenty first century", "21st century."),
            ("the fifteenth", "The 15th."),
            ("the first time", "The first time."),
            ("wait one second", "Wait 1 second."),
            ("twelve thousand people", "12,000 people."),
            ("ten percent", "10%."),
            ("five dollars and twenty cents", "$5.20."),
            ("twenty euros", "€20."),
            ("see you at three thirty", "See you at 3:30."),
            ("nine oh five am", "9:05am."),
            ("nine oh 5 am", "9:05am."),
            ("at nine oh five pm", "At 9:05pm."),
            ("room three oh five", "Room 305."),
            // Whisper often writes dotted meridiems; keep them and their final dot.
            ("three thirty P.M. works", "3:30 P.M. works."),
            ("it ends at three p.m.", "It ends at 3 p.m."),
            ("at twelve oh five a.m. sharp", "At 12:05 a.m. sharp."),
            ("at 10:05 am today", "At 10:05 am today."),
            ("at 10:05 a.m. today", "At 10:05 a.m. today."),
            ("at 3.05 p.m.", "At 3.05 p.m."),
            ("at 10: 05 a.m.", "At 10: 05 a.m."),
            ("at 07 pm", "At 7pm."),
            ("option 2:three thirty pm", "Option 2:3:30pm."),
            ("agenda:three thirty pm", "Agenda:3:30pm."),
            (
                "meet at three thirty p.m. period bring the forms",
                "Meet at 3:30 p.m. Bring the forms.",
            ),
            (
                "arrive at three oh five p.m. question mark",
                "Arrive at 3:05 p.m?",
            ),
            // Without am or pm, "oh" minutes stay ambiguous with addresses.
            (
                "I live at four oh two Elm Street",
                "I live at 402 Elm Street.",
            ),
            (
                "meet at three thirty oh I forgot",
                "Meet at 3:30 oh I forgot.",
            ),
            ("email john at example dot com", "Email john@example.com."),
            ("visit example dot com today", "Visit example.com today."),
            ("visit example.com.", "Visit example.com."),
            ("meet at home", "Meet at home."),
            ("seventy", "70."),
            ("you and two others", "You and 2 others."),
            ("meet at three pm", "Meet at 3pm."),
            ("September twenty second", "September 22."),
            ("no one knows", "No one knows."),
            ("the one I like", "The one I like."),
            ("one by one", "One by one."),
            ("rock and roll", "Rock and roll."),
            ("someone", "Someone."),
        ] {
            let cleaned = clean_text_with_options(input, &[], &options);
            assert_eq!(cleaned, expected, "{input}");
            assert_eq!(
                clean_text_with_options(&cleaned, &[], &options),
                cleaned,
                "second pass: {input}"
            );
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
            (
                "we need three a.m.e. churches",
                "We need three a.m.e. churches.",
            ),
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
                    whole_word: false,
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
    fn built_in_cleanup_is_idempotent_for_mixed_dictation() {
        let fragments = [
            "hello",
            "um",
            "new line",
            "period",
            "three pm",
            "a@example.com",
            "école",
            "first buy milk",
            "I mean Wednesday",
            "scratch that",
            "open quote hi close quote",
            "I I think",
            "github api",
        ];
        for first in fragments {
            for second in fragments {
                let input = format!("{first} {second}");
                let once = clean_text_with_options(&input, &[], &all());
                let twice = clean_text_with_options(&once, &[], &all());
                assert_eq!(twice, once, "{input}");
            }
        }
    }
    #[test]
    fn quotes_hashtags_repeats_and_terms() {
        let options = TextCleanupOptions::default();
        for (input, expected) in [
            (
                "she said open quote hello world close quote and left",
                "She said \"hello world\" and left.",
            ),
            (
                "she said, open quote, hello, close quote. Then she left.",
                "She said, \"hello\". Then she left.",
            ),
            ("he said open quote stop! close quote", "He said \"stop!\""),
            (
                "he said open quote hello uh close quote",
                "He said \"hello.\"",
            ),
            (
                "he said open quote hello close quote. then left",
                "He said \"hello\". Then left.",
            ),
            ("he said open quote scratch that close quote", ""),
            (
                "keep this. she said open quote stop! close quote scratch that try again",
                "Keep this. Try again.",
            ),
            ("literal open quote", "open quote."),
            (
                "post it with hashtag launch day",
                "Post it with #launch day.",
            ),
            ("hashtag launch. then go", "#launch. Then go."),
            ("add a hashtag to the post", "Add a hashtag to the post."),
            ("the hashtag is trending", "The hashtag is trending."),
            (
                "these figures underscore growing concerns",
                "These figures underscore growing concerns.",
            ),
            ("I I I think so", "I think so."),
            ("I, I think so", "I think so."),
            ("we should, we should go", "We should go."),
            ("the the cat", "The cat."),
            ("give the dog the dog food", "Give the dog the dog food."),
            (
                "the things we say we say for a reason",
                "The things we say we say for a reason.",
            ),
            ("I uh I think we should go", "I think we should go."),
            (
                "who do I talk to to get a refund?",
                "Who do I talk to to get a refund?",
            ),
            ("give plan A a chance", "Give plan A a chance."),
            ("we won, we won!", "We won, we won!"),
            ("I know, I know.", "I know, I know."),
            (
                "she asked open quote why question mark close quote.",
                "She asked \"why?\"",
            ),
            (
                "she said open quote stop! close quote I went home. scratch that",
                "She said \"stop!\"",
            ),
            (
                "use whichever hashtag works best",
                "Use whichever hashtag works best.",
            ),
            ("which hashtag should I use?", "Which hashtag should I use?"),
            ("each hashtag needs a name", "Each hashtag needs a name."),
            (
                "open quote stop! close quote. scratch that try again",
                "Try again.",
            ),
            ("hello close quote", "Hello."),
            ("pass --json to curl", "Pass --json to curl."),
            ("rename /tmp/a p i.txt", "Rename /tmp/a p i.txt."),
            ("thank you, you were great", "Thank you, you were great."),
            ("do it, it will work", "Do it, it will work."),
            ("I know that that is true", "I know that that is true."),
            ("log in in the corner", "Log in in the corner."),
            (
                "open a pr on github for the api",
                "Open a PR on GitHub for the API.",
            ),
            ("github's prs use the a p i", "GitHub's PRs use the API."),
            ("check the a-p-i docs", "Check the API docs."),
            ("say a i to me", "Say a i to me."),
            ("use /usr/bin/ssh, not ssh", "Use /usr/bin/ssh, not SSH."),
            ("call five five five one two one two", "Call 5551212."),
        ] {
            assert_eq!(
                clean_text_with_options(input, &[], &options),
                expected,
                "{input}"
            );
        }
        // A closing quote needs an open quote in the same recording.
        let continued = clean_text_after("hello close quote", &[], &options, Some("She said \""));
        assert_eq!(continued, " Hello.");
        let custom = Replacement {
            from: "a p i".into(),
            to: "CUSTOM".into(),
            whole_word: false,
        };
        assert_eq!(
            clean_text_with_options("call the a p i", &[custom], &options),
            "Call the CUSTOM."
        );
        let substring = Replacement {
            from: "hub".into(),
            to: "lab".into(),
            whole_word: false,
        };
        assert_eq!(
            clean_text_with_options("push to github", &[substring], &options),
            "Push to gitlab."
        );
        let unrelated = Replacement {
            from: "project name".into(),
            to: "Mumbl".into(),
            whole_word: true,
        };
        assert_eq!(
            clean_text_with_options("we need a pr", &[unrelated], &options),
            "We need a PR."
        );
        // Spelled letters that are not a term stay fast.
        let letters = vec!["q"; 2000].join(" ");
        assert_eq!(
            clean_text_with_options(&letters, &[], &options).len(),
            letters.len() + 1
        );

        let mut options = TextCleanupOptions {
            vocabulary: vec![" openAI ".into()],
            ..Default::default()
        };
        assert_eq!(
            clean_text_with_options("openai works. openai runs.", &[], &options),
            "openAI works. openAI runs."
        );
        let legacy = Replacement {
            from: "github".into(),
            to: "my-repository".into(),
            whole_word: false,
        };
        assert_eq!(
            clean_text_with_options("push to github", &[legacy], &options),
            "Push to my-repository."
        );
        options.english = false;
        assert_eq!(
            clean_text_with_options("parlo ai clienti", &[], &options),
            "Parlo ai clienti."
        );
        options.english = true;
        options.smart_punctuation = false;
        assert_eq!(
            clean_text_with_options("github api", &[], &options),
            "github api"
        );
        options.remove_fillers = false;
        assert_eq!(
            clean_text_with_options("I I think", &[], &options),
            "I I think"
        );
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
    fn legacy_speech_bias_is_accepted_but_not_saved_or_applied() {
        let options: TextCleanupOptions =
            serde_json::from_str(r#"{"experimental_prompt_bias":true}"#).unwrap();
        assert!(options.experimental_prompt_bias);
        assert!(
            !serde_json::to_string(&options)
                .unwrap()
                .contains("experimental_prompt_bias")
        );
        let source = "please open the blue notebook";
        assert_eq!(
            clean_text_with_options(source, &[], &options),
            clean_text_with_options(source, &[], &TextCleanupOptions::default())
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

    #[test]
    fn spoken_clipboard_splice_quotes_clipboard_and_respects_escapes() {
        let mut options = TextCleanupOptions::default();
        // Disabled by default: never splices even if clipboard is supplied.
        assert_eq!(
            clean_text_after_with_clipboard(
                "please check my clipboard",
                &[],
                &options,
                None,
                Some("secret token")
            ),
            "Please check my clipboard."
        );

        options.spoken_clipboard_splice = true;
        assert!(has_clipboard_splice_trigger("please check my clipboard"));
        assert!(!has_clipboard_splice_trigger(
            "please check literal my clipboard"
        ));
        assert!(!has_clipboard_splice_trigger("she said \"my clipboard\""));
        assert!(!has_clipboard_splice_trigger("ordinary sentence"));

        // Splices quoted text without running cleanup inside the clipboard content.
        assert_eq!(
            clean_text_after_with_clipboard(
                "please review my clipboard comma thanks",
                &[],
                &options,
                None,
                Some("um three pm scratch that")
            ),
            "Please review \"um three pm scratch that\", thanks."
        );
        // Does not double-quote already quoted clipboard text.
        assert_eq!(
            clean_text_after_with_clipboard(
                "send my clipboard now",
                &[],
                &options,
                None,
                Some("\"already quoted\"")
            ),
            "Send \"already quoted\" now."
        );
        // Preserves literal escape and empty clipboard safely.
        assert_eq!(
            clean_text_after_with_clipboard(
                "say literal my clipboard",
                &[],
                &options,
                None,
                Some("unused")
            ),
            "Say my clipboard."
        );
        assert_eq!(
            clean_text_after_with_clipboard("check my clipboard", &[], &options, None, Some("   ")),
            "Check my clipboard."
        );
        // Standalone "my clipboard" delivers exact quoted clipboard text without mutating it.
        assert_eq!(
            clean_text_after_with_clipboard("my clipboard", &[], &options, None, Some("hello")),
            "\"hello\""
        );
        // Prose ending with "my clipboard" places the final period outside the closing quote,
        // including when followed by a closing delimiter like ')'.
        assert_eq!(
            clean_text_after_with_clipboard(
                "check my clipboard",
                &[],
                &options,
                None,
                Some("hello")
            ),
            "Check \"hello\"."
        );
        assert_eq!(
            clean_text_after_with_clipboard(
                "see (my clipboard)",
                &[],
                &options,
                None,
                Some("hello")
            ),
            "See (\"hello\")."
        );
        // Phrase replacements (whole-word and substring) apply to spoken prose only,
        // never mutating spliced clipboard content.
        let rules = [
            Replacement {
                from: "jira".into(),
                to: "JIRA".into(),
                whole_word: true,
            },
            Replacement {
                from: "foo".into(),
                to: "BAR".into(),
                whole_word: false,
            },
        ];
        assert_eq!(
            clean_text_after_with_clipboard(
                "open jira for foo and my clipboard",
                &rules,
                &options,
                None,
                Some("jira foo_id")
            ),
            "Open JIRA for BAR and \"jira foo_id\"."
        );
    }
}
