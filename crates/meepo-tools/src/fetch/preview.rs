//! Keep evidence near the front of the model's result, even for a late heading.
pub(super) const LIMIT: usize = 10 * 1024;

pub(super) struct Selection<'a> {
    pub text: &'a str,
    pub line: usize,
    pub matched: &'static str,
    pub truncated: bool,
}

fn locate(text: &str, focus: &str) -> Option<(usize, &'static str)> {
    let query = focus.to_lowercase();
    let mut terms: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() > 1)
        .take(12)
        .collect();
    terms.sort_unstable();
    terms.dedup();
    let mut best = (0, false);
    let mut found = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let lower = line.to_lowercase();
        let phrase = lower.find(&query);
        let mut at = phrase;
        let mut count = 0;
        if phrase.is_some() {
            count = terms.len() + 1;
        } else {
            for term in &terms {
                if let Some(pos) = lower.find(term) {
                    at = Some(at.map_or(pos, |old| old.min(pos)));
                    count += 1;
                }
            }
        }
        let score = (count, line.starts_with('#'));
        if count > 0 && score > best {
            best = score;
            // Unicode case folding can change byte length. Recover the original offset
            // only for long lines where starting at the line boundary would miss the hit.
            let inside = at.filter(|&i| i > LIMIT / 2).map_or(0, |i| {
                let mut bytes = 0;
                for (pos, ch) in line.char_indices() {
                    if bytes >= i {
                        return pos;
                    }
                    bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
                }
                0
            });
            found = Some((
                offset + inside,
                if phrase.is_some() {
                    "phrase"
                } else {
                    "keywords"
                },
            ));
            if phrase.is_some() && score.1 {
                break;
            }
        }
        offset += line.len();
    }
    found
}

pub(super) fn select<'a>(
    text: &'a str,
    anchor: Option<usize>,
    requested: bool,
    focus: Option<&str>,
) -> Selection<'a> {
    let (at, matched) = anchor
        .map(|v| (v, "anchor"))
        .or_else(|| focus.and_then(|q| locate(text, q)))
        .unwrap_or((
            0,
            if requested || focus.is_some() {
                "not_found"
            } else {
                "none"
            },
        ));
    let long = text.len() > LIMIT;
    let start = if long {
        let left = text.ceil_char_boundary(at.saturating_sub(360));
        text[left..at].find('\n').map_or(left, |n| left + n + 1)
    } else {
        0
    };
    let mut end = text.floor_char_boundary((start + LIMIT).min(text.len()));
    if end < text.len()
        && let Some(n) = text[start..end].rfind('\n')
        && n > LIMIT * 3 / 4
    {
        end = start + n;
    }
    Selection {
        text: &text[start..end],
        line: text[..start].bytes().filter(|b| *b == b'\n').count() + 1,
        matched,
        truncated: long,
    }
}
