//! secondary ranking over hits a matcher already accepted: which of these best matches the query, not whether it matches.
//! cheap and order-stable by design; callers add kind/origin weighting and use recency only to break ties.

/// A scorer prepared once from a free-text query, then applied to many texts.
pub struct Relevance {
    phrase: String,
    terms: Vec<String>,
}

/// dominant so an exact phrase hit outranks a text that merely contains the words apart.
const PHRASE_BONUS: u32 = 40;
const ONE_LINE_BONUS: u32 = 20;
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

    /// `0` means no term overlap at all.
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
