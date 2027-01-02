//! Rank one candidate at a time. Only metadata and bounded excerpts survive a row.
use meepo_core::{DomainError, MemoryEntry, MemorySearchHit, MemorySnippet};
use std::{cmp::Reverse, collections::BTreeMap};

struct Term {
    text: String,
    folded: String,
    required: bool,
}

type Results = BTreeMap<(Reverse<usize>, String), MemorySearchHit>;

pub struct MemoryQuery {
    terms: Vec<Term>,
    phrase: String,
    offset: usize,
    keep: usize,
    full: Results,
    partial: Results,
}

impl MemoryQuery {
    pub fn new(input: &str, offset: usize, limit: usize) -> Result<Self, DomainError> {
        let mut terms: Vec<Term> = Vec::new();
        for (i, part) in input.split('"').enumerate() {
            let required = i % 2 == 1;
            let mut add = |text: &str| {
                if text.is_empty() {
                    return;
                }
                let folded = text.to_lowercase();
                if let Some(term) = terms.iter_mut().find(|t| t.folded == folded) {
                    term.required |= required;
                } else {
                    terms.push(Term {
                        text: text.to_owned(),
                        folded,
                        required,
                    });
                }
            };
            if required {
                add(part.trim());
            } else {
                part.split_whitespace().for_each(add);
            }
        }
        if terms.is_empty()
            || !input.matches('"').count().is_multiple_of(2)
            || input.contains('\0')
            || input.chars().count() > 200
        {
            return Err(DomainError::Validation(
                "Use 1–200 characters with balanced double quotes".into(),
            ));
        }
        let phrase = terms
            .iter()
            .map(|t| t.folded.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(Self {
            terms,
            phrase,
            offset,
            keep: offset.saturating_add(limit),
            full: Results::new(),
            partial: Results::new(),
        })
    }

    /// Any hit must contain at least one of these strings. A required phrase alone suffices as a filter.
    pub fn candidates(&self) -> Vec<String> {
        if let Some(term) = self
            .terms
            .iter()
            .filter(|t| t.required)
            .max_by_key(|t| t.text.len())
        {
            return vec![term.text.clone()];
        }
        self.terms.iter().map(|t| t.text.clone()).collect()
    }

    pub fn consider(&mut self, entry: MemoryEntry) {
        let meta = entry.meta;
        let path = meta.path.to_lowercase();
        let description = meta.description.to_lowercase();
        let keywords: Vec<_> = meta.keywords.iter().map(|k| k.to_lowercase()).collect();
        let body = entry.content.to_lowercase();
        let mut matched_terms = Vec::new();
        let mut fields = [false; 4];
        let mut positions = Vec::new();
        let mut distinctive = false;
        let mut score = usize::from(meta.pinned) * 30;
        for t in &self.terms {
            let key = t.folded.as_str();
            let pos = body.find(key);
            let matches = [
                path.contains(key),
                description.contains(key),
                keywords.iter().any(|k| k.contains(key)),
                pos.is_some(),
            ];
            if !matches.contains(&true) {
                if t.required || !self.full.is_empty() {
                    return;
                }
                continue;
            }
            for ((seen, hit), weight) in fields.iter_mut().zip(matches).zip([35, 18, 25, 4]) {
                if hit {
                    *seen = true;
                    score += weight;
                }
            }
            distinctive |= key.chars().count() >= 6
                && (path.split('/').any(|p| p == key) || keywords.iter().any(|k| k == key));
            matched_terms.push(t.text.clone());
            if let Some(p) = pos {
                positions.push(p);
            }
        }
        let partial = matched_terms.len() != self.terms.len();
        if partial
            && !(distinctive
                || (matched_terms.len() >= 2 && matched_terms.len() * 3 >= self.terms.len() * 2))
        {
            return;
        }
        if !partial {
            self.partial.clear();
        }
        let (out, limit) = if partial {
            (&mut self.partial, self.keep.min(3))
        } else {
            (&mut self.full, self.keep)
        };
        positions.sort_unstable();
        score +=
            matched_terms.len() * 100 + 16usize.saturating_sub((1 + body.len()).ilog2() as usize);
        if positions.len() > 1 && positions[positions.len() - 1] - positions[0] <= 240 {
            score += 20;
        }
        if let Some(p) = body.find(&self.phrase) {
            score += 35;
            positions.insert(0, p);
        }
        if path == self.phrase || keywords.contains(&self.phrase) {
            score += 60;
        }
        let key = (Reverse(score), meta.path.clone());
        if out.len() >= limit && out.last_key_value().is_some_and(|(last, _)| last <= &key) {
            return;
        }
        let mut snippets: Vec<MemorySnippet> = Vec::new();
        for p in positions {
            // Case folding can change UTF-8 lengths, so offsets always refer to the original.
            let p = if entry.content.is_ascii() {
                p
            } else {
                let mut bytes = 0;
                entry
                    .content
                    .char_indices()
                    .find_map(|(i, c)| {
                        bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                        (bytes > p).then_some(i)
                    })
                    .unwrap_or(entry.content.len())
            };
            if snippets
                .iter()
                .any(|s| (s.offset..s.offset + s.length).contains(&(p as u64)))
            {
                continue;
            }
            let start = entry.content[..p]
                .char_indices()
                .rev()
                .nth(48)
                .map_or(0, |(i, _)| i);
            let text: String = entry.content[start..].chars().take(250).collect();
            snippets.push(MemorySnippet {
                offset: start as u64,
                length: text.len() as u64,
                text,
            });
            if snippets.len() == 3 {
                break;
            }
        }
        let matched_fields = ["path", "description", "keywords", "content"]
            .into_iter()
            .zip(fields)
            .filter(|(_, found)| *found)
            .map(|(f, _)| f.to_owned())
            .collect();
        out.insert(
            key,
            MemorySearchHit {
                meta,
                matched_fields,
                matched_terms,
                partial,
                snippets,
            },
        );
        if out.len() > limit {
            out.pop_last();
        }
    }

    pub fn finish(self) -> Vec<MemorySearchHit> {
        self.full
            .into_values()
            .chain(self.partial.into_values())
            .skip(self.offset)
            .collect()
    }
}
