//! Line and byte limits for what a tool shows the model: the head of a file, the tail of output.

/// Lines a tool result shows before it is cut.
pub(crate) const MAX_LINES: usize = 2000;

/// Bytes a tool result shows before it is cut.
pub(crate) const MAX_BYTES: usize = 50 * 1024;

/// Which limit cut the text; whichever is hit first wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    Lines,
    Bytes,
}

/// A text cut to the limits, with what the original held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Truncation {
    pub content: String,
    /// `None` when the text fit.
    pub truncated_by: Option<Limit>,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub output_lines: usize,
    pub output_bytes: usize,
    /// The last line was cut at a character boundary because it alone exceeded the byte limit.
    pub last_line_partial: bool,
    /// The first line alone exceeds the byte limit, so a head cut is empty.
    pub first_line_exceeds_limit: bool,
}

impl Truncation {
    pub fn truncated(&self) -> bool {
        self.truncated_by.is_some()
    }
}

/// Longest line a `grep` match shows, in UTF-16 code units like the TypeScript tools count.
pub(crate) const MAX_MATCH_LINE: usize = 500;

/// Cuts a line to [`MAX_MATCH_LINE`] units, never splitting a surrogate pair. The flag tells
/// whether anything was cut.
pub(crate) fn truncate_line(line: &str) -> (String, bool) {
    let mut units = 0;
    for (at, c) in line.char_indices() {
        units += c.len_utf16();
        if units > MAX_MATCH_LINE {
            return (format!("{}... [truncated]", &line[..at]), true);
        }
    }
    (line.to_owned(), false)
}

/// A listing with its notices in one trailing bracket: `[first. second]`.
pub(crate) fn with_notices(text: String, notices: &[String]) -> String {
    if notices.is_empty() {
        text
    } else {
        format!("{text}\n\n[{}]", notices.join(". "))
    }
}

/// `512B`, `1.5KB`, `2.0MB`.
pub(crate) fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Keeps the first lines that fit, never a partial line.
pub(crate) fn truncate_head(content: &str) -> Truncation {
    truncate_head_to(content, MAX_LINES)
}

/// Like [`truncate_head`], but only the byte limit applies: listings are cut by count before.
pub(crate) fn truncate_head_by_bytes(content: &str) -> Truncation {
    truncate_head_to(content, usize::MAX)
}

fn truncate_head_to(content: &str, max_lines: usize) -> Truncation {
    let lines = split_lines(content);
    let total_bytes = content.len();
    if lines.len() <= max_lines && total_bytes <= MAX_BYTES {
        return untruncated(content, lines.len());
    }
    if lines.first().is_some_and(|line| line.len() > MAX_BYTES) {
        return Truncation {
            content: String::new(),
            truncated_by: Some(Limit::Bytes),
            total_lines: lines.len(),
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
        };
    }
    let mut kept = 0;
    let mut bytes = 0;
    let mut limit = Limit::Lines;
    for (index, line) in lines.iter().enumerate().take(max_lines) {
        let needed = line.len() + usize::from(index > 0);
        if bytes + needed > MAX_BYTES {
            limit = Limit::Bytes;
            break;
        }
        kept += 1;
        bytes += needed;
    }
    if kept >= max_lines && bytes <= MAX_BYTES {
        limit = Limit::Lines;
    }
    let content = lines[..kept].join("\n");
    Truncation {
        output_bytes: content.len(),
        content,
        truncated_by: Some(limit),
        total_lines: lines.len(),
        total_bytes,
        output_lines: kept,
        last_line_partial: false,
        first_line_exceeds_limit: false,
    }
}

/// Keeps the last lines that fit; a last line over the byte limit by itself is cut from its start.
pub(crate) fn truncate_tail(content: &str) -> Truncation {
    let lines = split_lines(content);
    let total_bytes = content.len();
    if lines.len() <= MAX_LINES && total_bytes <= MAX_BYTES {
        return untruncated(content, lines.len());
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut partial = String::new();
    let mut bytes = 0;
    let mut limit = Limit::Lines;
    let mut last_line_partial = false;
    for line in lines.iter().rev() {
        if kept.len() >= MAX_LINES {
            break;
        }
        let needed = line.len() + usize::from(!kept.is_empty());
        if bytes + needed > MAX_BYTES {
            limit = Limit::Bytes;
            if kept.is_empty() {
                partial = tail_within(line, MAX_BYTES).to_owned();
                bytes = partial.len();
                last_line_partial = true;
            }
            break;
        }
        kept.push(line);
        bytes += needed;
    }
    kept.reverse();
    let content = if last_line_partial {
        partial
    } else {
        kept.join("\n")
    };
    let output_lines = if last_line_partial { 1 } else { kept.len() };
    if output_lines >= MAX_LINES && bytes <= MAX_BYTES {
        limit = Limit::Lines;
    }
    Truncation {
        output_bytes: content.len(),
        content,
        truncated_by: Some(limit),
        total_lines: lines.len(),
        total_bytes,
        output_lines,
        last_line_partial,
        first_line_exceeds_limit: false,
    }
}

fn untruncated(content: &str, lines: usize) -> Truncation {
    Truncation {
        content: content.to_owned(),
        truncated_by: None,
        total_lines: lines,
        total_bytes: content.len(),
        output_lines: lines,
        output_bytes: content.len(),
        last_line_partial: false,
        first_line_exceeds_limit: false,
    }
}

/// Lines as a count sees them: a final newline ends a line instead of starting an empty one.
fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// The longest suffix of `text` within `max` bytes that starts on a character boundary.
pub(crate) fn tail_within(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The longest prefix of `text` within `max` bytes that ends on a character boundary.
pub(crate) fn head_within(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_text_passes_untouched() {
        let cut = truncate_head("a\nb\n");
        assert_eq!(cut.truncated_by, None);
        assert_eq!(cut.total_lines, 2);
        assert_eq!(cut.content, "a\nb\n");
    }

    #[test]
    fn head_stops_at_the_line_limit() {
        let text = (0..2500)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let cut = truncate_head(&text);
        assert_eq!(cut.truncated_by, Some(Limit::Lines));
        assert_eq!(cut.output_lines, 2000);
        assert_eq!(cut.total_lines, 2500);
    }

    #[test]
    fn head_stops_at_the_byte_limit_on_a_line_boundary() {
        let line = "x".repeat(99);
        let text = vec![line.as_str(); 1000].join("\n");
        let cut = truncate_head(&text);
        assert_eq!(cut.truncated_by, Some(Limit::Bytes));
        assert!(cut.output_bytes <= MAX_BYTES);
        assert!(cut.content.ends_with(&line));
        assert_eq!(cut.content.len(), cut.output_lines * 100 - 1);
    }

    #[test]
    fn a_first_line_over_the_limit_yields_nothing() {
        let cut = truncate_head(&"y".repeat(MAX_BYTES + 1));
        assert!(cut.first_line_exceeds_limit);
        assert_eq!(cut.content, "");
    }

    #[test]
    fn tail_keeps_the_end() {
        let text = (0..2500)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let cut = truncate_tail(&text);
        assert_eq!(cut.truncated_by, Some(Limit::Lines));
        assert!(cut.content.ends_with("2499"));
        assert_eq!(cut.output_lines, 2000);
    }

    #[test]
    fn tail_cuts_one_huge_line_at_a_character_boundary() {
        let text = "é".repeat(MAX_BYTES);
        let cut = truncate_tail(&text);
        assert!(cut.last_line_partial);
        assert!(cut.output_bytes <= MAX_BYTES);
        assert!(cut.content.chars().all(|c| c == 'é'));
    }

    #[test]
    fn sizes_are_formatted_like_the_other_tools() {
        assert_eq!(format_size(512), "512B");
        assert_eq!(format_size(1536), "1.5KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0MB");
    }
}
