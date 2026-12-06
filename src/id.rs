// SPDX-License-Identifier: MIT OR Apache-2.0
//! Task-id spelling.
//!
//! Bare `#NNN` is the ai-todo id space. A tsumugi task is written `t#NNN`
//! (see AGENTS.md / README). Both spellings, plus a bare `NNN`, normalise to
//! the same tsumugi id here, so a reader can always paste what a document
//! shows.

/// Normalise a user-supplied task id.
///
/// `t#87`, `T#87`, `#87` and `87` all become `87`. The `t#` prefix is the
/// documented spelling for a tsumugi id; it is stripped **before** any other
/// resolution, and a bare `#87` keeps resolving to the tsumugi task (it is not
/// reinterpreted as an ai-todo id).
pub fn clean(value: &str) -> String {
    let trimmed = value.trim();
    let rest = trimmed
        .strip_prefix("t#")
        .or_else(|| trimmed.strip_prefix("T#"))
        .unwrap_or(trimmed);
    rest.trim_start_matches('#').to_string()
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn t_hash_and_bare_all_normalise() {
        assert_eq!(clean("t#87"), "87");
        assert_eq!(clean("T#87"), "87");
        assert_eq!(clean("#87"), "87");
        assert_eq!(clean("87"), "87");
        assert_eq!(clean("  t#87  "), "87");
    }
}
