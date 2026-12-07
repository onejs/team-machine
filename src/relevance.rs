//! Lightweight relevance scoring shared by ranked `search` and `origin`.
//!
//! This is a *secondary* ranking applied over hits a [`crate::commands::search`]
//! matcher already accepted (or, for `origin`, over the candidate human turns in
//! a session): it answers "of these, which best matches the query", not "does
//! this match". It is deliberately cheap and order-stable — no tokenizer, no
//! index — because the corpus is one machine's session logs, not the web.
//!
//! Scoring favors, in order: an exact phrase hit, then all query terms on a
//! single line, then all terms anywhere, then per-term coverage. A caller adds
//! its own kind/origin weighting on top (a human turn outranks a tool call at
//! equal textual relevance) and uses recency only to break ties.

/// A scorer prepared once from a free-text query, then applied to many texts.
pub struct Relevance {
    /// Lowercased, trimmed query — matched as a contiguous phrase.
    phrase: String,
    /// Distinct lowercased word tokens (≥2 chars) of the query.
    terms: Vec<String>,
}

/// Score awarded when the query appears as a contiguous phrase. Dominant so an
/// exact "RPG game" hit outranks a text that merely contains both words apart.
const PHRASE_BONUS: u32 = 40;
/// Score awarded when every term appears on one line (tighter than scattered).
const ONE_LINE_BONUS: u32 = 20;
/// Score awarded when every term appears somewhere in the text.
const ALL_TERMS_BONUS: u32 = 10;

impl Relevance {
    pub fn new(query: &str) -> Self {
        let phrase = query.trim().to_ascii_lowercase();
        let terms = phrase
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| t.chars().count() >= 2)
            .map(str::to_string)
            .collect::<Vec<_>>();
        Relevance { phrase, terms }
    }

    /// Higher = more relevant. `0` means no term overlap at all (the query had
    /// no usable terms, or none appear in `text`).
    pub fn score(&self, text: &str) -> u32 {
        if self.terms.is_empty() {
            return 0;
        }
        let lower = text.to_ascii_lowercase();
        let covered = self
            .terms
            .iter()
            .filter(|t| lower.contains(t.as_str()))
            .count();
        let mut score = covered as u32;
        if covered == self.terms.len() {
            score += ALL_TERMS_BONUS;
        }
        if text.lines().any(|line| {
            let line = line.to_ascii_lowercase();
            self.terms.iter().all(|t| line.contains(t.as_str()))
        }) {
            score += ONE_LINE_BONUS;
        }
        if lower.contains(&self.phrase) {
            score += PHRASE_BONUS;
        }
        score
    }
}
