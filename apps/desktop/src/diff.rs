//! Word-level diff for comparing raw recognition output against final text in History.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffKind {
    Equal,
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffSpan {
    pub(crate) text: String,
    pub(crate) kind: DiffKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SideBySideDiff {
    pub(crate) raw: Vec<DiffSpan>,
    pub(crate) final_text: Vec<DiffSpan>,
}

/// Tokenize text into words, whitespace runs, and individual punctuation marks
/// so added commas or periods do not mark adjacent unchanged words as changed.
fn tokenize(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let ch = rest.chars().next().unwrap();
        let len = if ch.is_whitespace() {
            rest.char_indices()
                .find(|&(_, c)| !c.is_whitespace())
                .map_or(rest.len(), |(i, _)| i)
        } else if ch.is_alphanumeric() {
            rest.char_indices()
                .find(|&(_, c)| !(c.is_alphanumeric() || matches!(c, '\'' | '’' | '-')))
                .map_or(rest.len(), |(i, _)| i)
        } else {
            ch.len_utf8()
        };
        tokens.push(&rest[..len]);
        at += len;
    }
    tokens
}

fn push_span(spans: &mut Vec<DiffSpan>, text: &str, kind: DiffKind) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.kind == kind
    {
        last.text.push_str(text);
        return;
    }
    spans.push(DiffSpan {
        text: text.to_owned(),
        kind,
    });
}

const MAX_DP_CELLS: usize = 250_000;

/// Computes side-by-side highlighted spans for `raw` and `final_text`.
/// Concatenating each side's spans always reproduces its input verbatim.
pub(crate) fn diff_texts(raw: &str, final_text: &str) -> SideBySideDiff {
    let a = tokenize(raw);
    let b = tokenize(final_text);

    let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let remaining_a = a.len() - prefix;
    let remaining_b = b.len() - prefix;
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take(remaining_a.min(remaining_b))
        .take_while(|(x, y)| x == y)
        .count();

    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];

    let mut raw_spans = Vec::new();
    let mut final_spans = Vec::new();

    for token in &a[..prefix] {
        push_span(&mut raw_spans, token, DiffKind::Equal);
        push_span(&mut final_spans, token, DiffKind::Equal);
    }

    if mid_a.is_empty()
        || mid_b.is_empty()
        || mid_a.len().saturating_mul(mid_b.len()) > MAX_DP_CELLS
    {
        for token in mid_a {
            push_span(&mut raw_spans, token, DiffKind::Changed);
        }
        for token in mid_b {
            push_span(&mut final_spans, token, DiffKind::Changed);
        }
    } else {
        let rows = mid_a.len();
        let cols = mid_b.len();
        let stride = cols + 1;
        let mut dp = vec![0u32; (rows + 1) * stride];
        for i in (0..rows).rev() {
            for j in (0..cols).rev() {
                dp[i * stride + j] = if mid_a[i] == mid_b[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < rows && j < cols {
            if mid_a[i] == mid_b[j] {
                push_span(&mut raw_spans, mid_a[i], DiffKind::Equal);
                push_span(&mut final_spans, mid_b[j], DiffKind::Equal);
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                push_span(&mut raw_spans, mid_a[i], DiffKind::Changed);
                i += 1;
            } else {
                push_span(&mut final_spans, mid_b[j], DiffKind::Changed);
                j += 1;
            }
        }
        while i < rows {
            push_span(&mut raw_spans, mid_a[i], DiffKind::Changed);
            i += 1;
        }
        while j < cols {
            push_span(&mut final_spans, mid_b[j], DiffKind::Changed);
            j += 1;
        }
    }

    for token in &a[a.len() - suffix..] {
        push_span(&mut raw_spans, token, DiffKind::Equal);
        push_span(&mut final_spans, token, DiffKind::Equal);
    }

    SideBySideDiff {
        raw: raw_spans,
        final_text: final_spans,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(spans: &[DiffSpan]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn diff_reproduces_both_sides_verbatim_and_highlights_only_changes() {
        let raw = "um the microphone test is ready i'll send it after lunch";
        let final_text = "The microphone test is ready. I'll send it after lunch.";
        let diff = diff_texts(raw, final_text);
        assert_eq!(join(&diff.raw), raw);
        assert_eq!(join(&diff.final_text), final_text);

        // Unchanged words stay Equal on both sides.
        assert!(
            diff.raw
                .iter()
                .any(|s| s.kind == DiffKind::Equal && s.text.contains("microphone test is ready"))
        );
        assert!(
            diff.final_text
                .iter()
                .any(|s| s.kind == DiffKind::Equal && s.text.contains("microphone test is ready"))
        );
        // Removed filler and added period are marked Changed.
        assert!(
            diff.raw
                .iter()
                .any(|s| s.kind == DiffKind::Changed && s.text.contains("um"))
        );
        assert!(
            diff.final_text
                .iter()
                .any(|s| s.kind == DiffKind::Changed && s.text.contains('.'))
        );
    }

    #[test]
    fn identical_and_large_texts_stay_bounded_and_lossless() {
        let same = diff_texts("Hello world.", "Hello world.");
        assert_eq!(
            same.raw,
            vec![DiffSpan {
                text: "Hello world.".into(),
                kind: DiffKind::Equal
            }]
        );
        assert_eq!(same.final_text, same.raw);

        // Exceeds MAX_DP_CELLS: falls back cleanly without excessive memory or loss.
        let large_a = (0..600)
            .map(|i| format!("old{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let large_b = (0..600)
            .map(|i| format!("new{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let large = diff_texts(&large_a, &large_b);
        assert_eq!(join(&large.raw), large_a);
        assert_eq!(join(&large.final_text), large_b);
    }
}
