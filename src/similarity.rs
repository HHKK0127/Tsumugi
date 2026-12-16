// SPDX-License-Identifier: MIT OR Apache-2.0
//! Duplicate detection: title normalisation and similarity scoring (spec 3.1).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Thresholds for the similarity score (see the fixtures in `tests/fixtures`).
///
/// `suggest` is tuned against `tests/fixtures/similarity.jsonl`; `auto` is the
/// point at which a merge may happen automatically when `auto_merge` is on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SimConfig {
    pub auto_threshold: f64,
    pub suggest_threshold: f64,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            auto_threshold: 0.95,
            suggest_threshold: 0.50,
        }
    }
}

/// The subset of a task that similarity compares.
#[derive(Debug, Clone, Default)]
pub struct SimInput {
    pub title: String,
    /// Description + notes (used to corroborate a title match when both sides
    /// have a body; empty bodies fall back to not penalising).
    pub body: String,
    pub files: HashSet<String>,
    pub tags: HashSet<String>,
}

/// Normalise a title for comparison.
///
/// Lower-cases, drops a leading `todo:`/`fixme:`/… prefix, blanks out tags
/// (`#x`), assignees (`@x`), dates, punctuation and symbols, then collapses
/// whitespace. The result is what both `bigrams` and `normalized_levenshtein`
/// operate on.
pub fn normalize(title: &str) -> String {
    let mut text = title.trim().to_lowercase();
    for keyword in ["todo", "fixme", "hack", "xxx", "bug"] {
        if let Some(rest) = text.strip_prefix(keyword) {
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                text = rest.trim_start().to_string();
                break;
            }
        }
    }

    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            // Drop whole `#tag` / `@owner` tokens.
            '#' | '@' => {
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace() {
                        break;
                    }
                    chars.next();
                }
                out.push(' ');
            }
            _ if ch.is_alphanumeric() => out.push(ch),
            _ => out.push(' '),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Character bigrams of a normalised string, packed into `u32` values.
pub fn bigrams(s: &str) -> HashSet<u32> {
    let chars: Vec<char> = s.chars().collect();
    let mut set = HashSet::new();
    match chars.len() {
        0 => {}
        1 => {
            set.insert(chars[0] as u32);
        }
        _ => {
            for window in chars.windows(2) {
                set.insert(((window[0] as u32) << 16) | (window[1] as u32));
            }
        }
    }
    set
}

fn jaccard(a: &HashSet<u32>, b: &HashSet<u32>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

/// Components of [`similarity`], so callers can show why a pair scored.
///
/// `score` is the combined value that thresholds compare against:
/// `min(1.0, title_sim * sqrt(body_sim) + bonus)` when both tasks have a body,
/// otherwise `min(1.0, title_sim + bonus)`. `bonus` is the shared-file (+0.10)
/// plus overlapping-tag (+0.05) bonus, so the printed fields reconstruct
/// `score`. `body_sim` is `None` when either side has no body (the title-only
/// path).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimilarityBreakdown {
    pub title_sim: f64,
    pub body_sim: Option<f64>,
    /// Shared-file (+0.10) and overlapping-tag (+0.05) bonus.
    pub bonus: f64,
    pub score: f64,
}

/// Similarity score in `0.0..=1.0` (spec 3.1).
///
/// `0.7 * jaccard(bigrams) + 0.3 * normalized_levenshtein`, plus small bonuses
/// for a shared source file and overlapping tags.
///
/// NOTE (spec vs. intent): the spec writes the second term as
/// `0.3 * (1.0 - normalized_levenshtein)`. Because `normalized_levenshtein`
/// already returns a similarity (`1.0` for identical strings), the written form
/// scores identical titles at only `0.7` and rewards *more* dissimilar titles.
/// We use the term as a similarity so identical titles score `1.0`.
pub fn similarity(a: &SimInput, b: &SimInput, cfg: &SimConfig) -> f64 {
    similarity_breakdown(a, b, cfg).score
}

/// Like [`similarity`], but returns the title/body components alongside the
/// combined score.
pub fn similarity_breakdown(a: &SimInput, b: &SimInput, _cfg: &SimConfig) -> SimilarityBreakdown {
    let title_sim = text_similarity(&a.title, &b.title);
    // When both tasks have a body, the title match must be corroborated by the
    // body: a shared template title with unrelated bodies is not a duplicate.
    // Geometric combination (`title * sqrt(body)`) keeps a near-identical title
    // at full weight when the body matches, while an unrelated body drags an
    // otherwise-high title score well below the suggest threshold. If either
    // side has no body, the title score stands on its own.
    let body_sim = if a.body.trim().is_empty() || b.body.trim().is_empty() {
        None
    } else {
        Some(text_similarity(&a.body, &b.body))
    };
    let body_factor = body_sim.map_or(1.0, f64::sqrt);
    let same_file = if a.files.is_disjoint(&b.files) {
        0.0
    } else {
        0.10
    };
    let tag_overlap = if a.tags.is_disjoint(&b.tags) {
        0.0
    } else {
        0.05
    };
    let bonus = same_file + tag_overlap;
    SimilarityBreakdown {
        title_sim,
        body_sim,
        bonus,
        score: (title_sim * body_factor + bonus).clamp(0.0, 1.0),
    }
}

fn text_similarity(a: &str, b: &str) -> f64 {
    let na = normalize(a);
    let nb = normalize(b);
    let jac = jaccard(&bigrams(&na), &bigrams(&nb));
    let lev = strsim::normalized_levenshtein(&na, &nb);
    0.7 * jac + 0.3 * lev
}

/// Short titles only count as candidates when they share a source file.
pub fn is_candidate(a: &SimInput, b: &SimInput) -> bool {
    let short = |s: &str| s.chars().count() < 8;
    if short(&normalize(&a.title)) && short(&normalize(&b.title)) {
        return !a.files.is_disjoint(&b.files);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_prefix_tags_owner_and_symbols() {
        assert_eq!(
            normalize("TODO: Refactor the auth module"),
            "refactor the auth module"
        );
        assert_eq!(
            normalize("TODO Handle 404 responses"),
            "handle 404 responses"
        );
        assert_eq!(normalize("#12 fix parser @alice"), "fix parser");
        assert_eq!(normalize("Handle  404  responses!"), "handle 404 responses");
    }

    #[test]
    fn normalize_keeps_cjk() {
        assert_eq!(normalize("TODO: 設定を読み込む"), "設定を読み込む");
    }

    #[test]
    fn identical_titles_score_one() {
        let a = SimInput {
            title: "cache invalidation".into(),
            ..Default::default()
        };
        assert!((similarity(&a, &a, &SimConfig::default()) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn reversal_scores_lower_than_paraphrase() {
        let cfg = SimConfig::default();
        let paraphrase_a = SimInput {
            title: "the network client needs a retry".into(),
            ..Default::default()
        };
        let paraphrase_b = SimInput {
            title: "the network client should retry".into(),
            ..Default::default()
        };
        let add = SimInput {
            title: "add logging to the parser".into(),
            ..Default::default()
        };
        let remove = SimInput {
            title: "remove logging from the parser".into(),
            ..Default::default()
        };

        let para = similarity(&paraphrase_a, &paraphrase_b, &cfg);
        let rev = similarity(&add, &remove, &cfg);
        assert!(para > rev, "paraphrase {para} should beat reversal {rev}");
    }

    #[test]
    fn short_titles_need_a_shared_file() {
        let a = SimInput {
            title: "fix bug".into(),
            ..Default::default()
        };
        let b = SimInput {
            title: "add bug".into(),
            ..Default::default()
        };
        assert!(!is_candidate(&a, &b));
        let mut c = b.clone();
        c.files.insert("src/main.rs".into());
        let mut d = a.clone();
        d.files.insert("src/main.rs".into());
        assert!(is_candidate(&d, &c));
    }
}
