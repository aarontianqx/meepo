//! Exact-text replacement with a fuzzy fallback, on text whose line breaks are already `\n`.

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

/// One replacement the model asked for.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Edit {
    #[serde(rename = "oldText")]
    pub old_text: String,
    #[serde(rename = "newText")]
    pub new_text: String,
}

/// Replacement of `length` bytes at `index` with `new_text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replacement {
    pub index: usize,
    pub length: usize,
    pub new_text: String,
}

/// The edited text and the replacements that turn the input into it, in order.
pub(crate) struct Applied {
    pub new_content: String,
    pub replacements: Vec<Replacement>,
}

/// Turns `\r\n` and lone `\r` into `\n`.
pub(crate) fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Applies every edit to `content`, each matched against the same original text.
///
/// An edit that is not found exactly is looked for after normalizing both sides (trailing
/// whitespace, smart quotes, dashes, special spaces). When any edit needs that, all of them match
/// in normalized space and only the lines they touch are rewritten; every other line keeps its
/// original text.
pub(crate) fn apply_edits(content: &str, edits: &[Edit], path: &str) -> Result<Applied, String> {
    let total = edits.len();
    let edits: Vec<Edit> = edits
        .iter()
        .map(|edit| Edit {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();
    if let Some(index) = edits.iter().position(|edit| edit.old_text.is_empty()) {
        return Err(if total == 1 {
            format!("oldText must not be empty in {path}.")
        } else {
            format!("edits[{index}].oldText must not be empty in {path}.")
        });
    }

    let used_fuzzy = edits.iter().any(|edit| {
        !content.contains(&edit.old_text) && find_fuzzy(content, &edit.old_text).is_some()
    });
    let base = if used_fuzzy {
        normalize_for_fuzzy(content)
    } else {
        content.to_owned()
    };
    // Occurrences are counted in normalized space even when the match is exact, so two
    // lookalike spots are an ambiguity the model must resolve.
    let counted = if used_fuzzy {
        base.clone()
    } else {
        normalize_for_fuzzy(&base)
    };

    let mut matched: Vec<(usize, Replacement)> = Vec::with_capacity(total);
    for (index, edit) in edits.iter().enumerate() {
        let Some((at, length)) = find_in(&base, &edit.old_text) else {
            return Err(not_found(path, index, total));
        };
        let needle = normalize_for_fuzzy(&edit.old_text);
        let occurrences = if needle.is_empty() {
            1
        } else {
            counted.matches(needle.as_str()).count()
        };
        if occurrences > 1 {
            return Err(duplicate(path, index, total, occurrences));
        }
        matched.push((
            index,
            Replacement {
                index: at,
                length,
                new_text: edit.new_text.clone(),
            },
        ));
    }

    matched.sort_by_key(|(_, replacement)| replacement.index);
    for pair in matched.windows(2) {
        let (previous, current) = (&pair[0], &pair[1]);
        if previous.1.index + previous.1.length > current.1.index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                previous.0, current.0
            ));
        }
    }

    let matched: Vec<Replacement> = matched.into_iter().map(|(_, r)| r).collect();
    let replacements = if used_fuzzy {
        widen_to_lines(content, &base, &matched)?
    } else {
        matched
    };
    let new_content = apply_replacements(content, &replacements, 0);
    if new_content == content {
        return Err(if total == 1 {
            format!(
                "No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
            )
        } else {
            format!("No changes made to {path}. The replacements produced identical content.")
        });
    }
    Ok(Applied {
        new_content,
        replacements,
    })
}

/// Applies replacements matched in the LF-normalized text to the original text, so untouched
/// text keeps its bytes, line endings included. A line break in new text takes the line ending
/// of the line where the replaced range starts.
pub(crate) fn apply_replacements_to_original(
    original: &str,
    replacements: &[Replacement],
) -> String {
    // Only CRLF changes length when normalizing: the LF of the n-th CRLF (at original offset p)
    // sits at p - n in the normalized text. Adding the CRLFs before a normalized offset gives
    // the original offset, and a range covering that LF covers the whole CRLF.
    let mut crlf_before = 0usize;
    let mut next_crlf = original.find("\r\n");
    let mut to_original = |offset: usize| -> usize {
        while let Some(at) = next_crlf {
            if at - crlf_before >= offset {
                break;
            }
            crlf_before += 1;
            next_crlf = original[at + 2..].find("\r\n").map(|found| at + 2 + found);
        }
        offset + crlf_before
    };

    let mut out = Joined::default();
    let mut position = 0;
    for replacement in replacements {
        let start = to_original(replacement.index);
        out.push(&original[position..start]);
        let ending = line_ending_at(original, start);
        out.push(&replacement.new_text.replace('\n', ending));
        position = to_original(replacement.index + replacement.length);
    }
    out.push(&original[position..]);
    out.text
}

/// Text built from parts that never lets a CR before a seam and an LF after it merge into one
/// CRLF the diff did not show.
#[derive(Default)]
struct Joined {
    text: String,
    ends_with_cr: bool,
}

impl Joined {
    fn push(&mut self, part: &str) {
        if part.is_empty() {
            return;
        }
        if self.ends_with_cr && part.starts_with('\n') {
            self.text.push('\n');
        }
        self.text.push_str(part);
        self.ends_with_cr = part.ends_with('\r');
    }
}

/// Line ending of the line containing `offset`: its own LF or CRLF, or that of the line before
/// for an unterminated last line. A lone CR only counts in files without any LF.
fn line_ending_at(content: &str, offset: usize) -> &'static str {
    let line_feed = content[offset..]
        .find('\n')
        .map(|found| offset + found)
        .or_else(|| content[..offset].rfind('\n'));
    match line_feed {
        None if content.contains('\r') => "\r",
        None => "\n",
        Some(at) if at > 0 && content.as_bytes()[at - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
    }
}

/// Normalizes text for fuzzy matching: compatibility forms, no trailing whitespace on a line,
/// ASCII quotes, dashes and spaces.
fn normalize_for_fuzzy(text: &str) -> String {
    let composed: String = text.nfkc().collect();
    composed
        .split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(|c| match c {
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

fn find_fuzzy(content: &str, needle: &str) -> Option<(usize, usize)> {
    let fuzzy_needle = normalize_for_fuzzy(needle);
    if fuzzy_needle.is_empty() {
        return None;
    }
    normalize_for_fuzzy(content)
        .find(&fuzzy_needle)
        .map(|at| (at, fuzzy_needle.len()))
}

/// Finds `needle` in `base`: exactly, else after normalizing both (then `base` is already
/// normalized).
fn find_in(base: &str, needle: &str) -> Option<(usize, usize)> {
    if let Some(at) = base.find(needle) {
        return Some((at, needle.len()));
    }
    let fuzzy_needle = normalize_for_fuzzy(needle);
    if fuzzy_needle.is_empty() {
        return None;
    }
    base.find(&fuzzy_needle).map(|at| (at, fuzzy_needle.len()))
}

/// Byte ranges of the lines of `content`, each with its line break.
fn line_spans(content: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for line in content.split_inclusive('\n') {
        spans.push((start, start + line.len()));
        start += line.len();
    }
    spans
}

fn apply_replacements(content: &str, replacements: &[Replacement], offset: usize) -> String {
    let mut result = content.to_owned();
    for replacement in replacements.iter().rev() {
        let at = replacement.index - offset;
        result.replace_range(at..at + replacement.length, &replacement.new_text);
    }
    result
}

/// Turns replacements matched in `base` (a normalized view of `original`) into replacements of
/// `original` that rewrite the lines they touch from `base` and keep every other line.
fn widen_to_lines(
    original: &str,
    base: &str,
    replacements: &[Replacement],
) -> Result<Vec<Replacement>, String> {
    let original_lines = line_spans(original);
    let base_lines = line_spans(base);
    if original_lines.len() != base_lines.len() {
        return Err(
            "Cannot preserve unchanged lines because the base content has a different line count."
                .to_owned(),
        );
    }

    struct Group {
        start_line: usize,
        end_line: usize,
        replacements: Vec<Replacement>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut sorted = replacements.to_vec();
    sorted.sort_by_key(|replacement| replacement.index);
    for replacement in sorted {
        let (start_line, end_line) = line_range(&base_lines, &replacement)?;
        match groups.last_mut() {
            Some(group) if start_line < group.end_line => {
                group.end_line = group.end_line.max(end_line);
                group.replacements.push(replacement);
            }
            _ => groups.push(Group {
                start_line,
                end_line,
                replacements: vec![replacement],
            }),
        }
    }

    Ok(groups
        .into_iter()
        .map(|group| {
            let group_start = base_lines[group.start_line].0;
            let group_end = base_lines[group.end_line - 1].1;
            let original_start = original_lines[group.start_line].0;
            Replacement {
                index: original_start,
                length: original_lines[group.end_line - 1].1 - original_start,
                new_text: apply_replacements(
                    &base[group_start..group_end],
                    &group.replacements,
                    group_start,
                ),
            }
        })
        .collect())
}

/// The lines `[start, end)` a replacement touches.
fn line_range(
    lines: &[(usize, usize)],
    replacement: &Replacement,
) -> Result<(usize, usize), String> {
    let outside = || "Replacement range is outside the base content.".to_owned();
    let replacement_end = replacement.index + replacement.length;
    let start = lines
        .iter()
        .position(|&(from, to)| replacement.index >= from && replacement.index < to)
        .ok_or_else(outside)?;
    let mut end = start;
    while end < lines.len() && lines[end].1 < replacement_end {
        end += 1;
    }
    if end >= lines.len() {
        return Err(outside());
    }
    Ok((start, end + 1))
}

fn not_found(path: &str, index: usize, total: usize) -> String {
    if total == 1 {
        format!(
            "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines."
        )
    } else {
        format!(
            "Could not find edits[{index}] in {path}. The oldText must match exactly including all whitespace and newlines."
        )
    }
}

fn duplicate(path: &str, index: usize, total: usize, occurrences: usize) -> String {
    if total == 1 {
        format!(
            "Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
        )
    } else {
        format!(
            "Found {occurrences} occurrences of edits[{index}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old_text: old.to_owned(),
            new_text: new.to_owned(),
        }
    }

    fn apply(content: &str, edits: &[Edit]) -> Result<String, String> {
        apply_edits(content, edits, "f.txt").map(|applied| applied.new_content)
    }

    #[test]
    fn an_exact_match_is_replaced() {
        assert_eq!(
            apply("a\nb\nc\n", &[edit("b", "B")]),
            Ok("a\nB\nc\n".to_owned())
        );
    }

    #[test]
    fn edits_match_the_original_not_each_other() {
        // Applied one after the other, `y` would exist twice for the second edit.
        assert_eq!(
            apply("x y", &[edit("x", "y"), edit("y", "z")]),
            Ok("y z".to_owned())
        );
    }

    #[test]
    fn a_missing_text_is_reported_by_position() {
        assert_eq!(
            apply("abc", &[edit("zzz", "q")]),
            Err("Could not find the exact text in f.txt. The old text must match exactly including all whitespace and newlines.".to_owned())
        );
        assert_eq!(
            apply("abc", &[edit("a", "A"), edit("zzz", "q")]),
            Err("Could not find edits[1] in f.txt. The oldText must match exactly including all whitespace and newlines.".to_owned())
        );
    }

    #[test]
    fn a_repeated_text_is_ambiguous() {
        assert!(
            apply("a a", &[edit("a", "b")]).is_err_and(|e| e.starts_with("Found 2 occurrences"))
        );
    }

    #[test]
    fn overlapping_edits_are_refused() {
        let error = apply("abcdef", &[edit("abcd", "1"), edit("cdef", "2")]);
        assert_eq!(
            error,
            Err("edits[0] and edits[1] overlap in f.txt. Merge them into one edit or target disjoint regions.".to_owned())
        );
    }

    #[test]
    fn an_empty_old_text_is_refused() {
        assert_eq!(
            apply("abc", &[edit("", "x")]),
            Err("oldText must not be empty in f.txt.".to_owned())
        );
    }

    #[test]
    fn an_edit_that_changes_nothing_is_refused() {
        assert!(apply("abc", &[edit("b", "b")]).is_err_and(|e| e.starts_with("No changes made")));
    }

    #[test]
    fn smart_quotes_and_trailing_spaces_match_fuzzily_and_other_lines_stay() {
        let content = "keep  \nsay \u{201C}hi\u{201D}   \nend\n";
        let result = apply(content, &[edit("say \"hi\"", "say \"yo\"")]);
        // Only the touched line is rewritten from normalized text; "keep  " keeps its spaces.
        assert_eq!(result, Ok("keep  \nsay \"yo\"\nend\n".to_owned()));
    }

    #[test]
    fn crlf_files_keep_their_line_endings() {
        let original = "a\r\nb\r\nc\r\n";
        let normalized = normalize_to_lf(original);
        let applied = apply_edits(&normalized, &[edit("b", "b1\nb2")], "f.txt");
        let applied = applied.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            apply_replacements_to_original(original, &applied.replacements),
            "a\r\nb1\r\nb2\r\nc\r\n"
        );
    }

    #[test]
    fn untouched_lone_carriage_returns_survive() {
        let original = "a\rb\rc";
        let normalized = normalize_to_lf(original);
        let applied =
            apply_edits(&normalized, &[edit("b", "B")], "f.txt").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            apply_replacements_to_original(original, &applied.replacements),
            "a\rB\rc"
        );
    }
}
