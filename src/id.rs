// SPDX-License-Identifier: MIT OR Apache-2.0
//! Task-id spelling.
//!
//! Bare `#NNN` is the ai-todo id space. A tsumugi task is written `t#NNN`
//! (see AGENTS.md / README). Both spellings, plus a bare `NNN`, normalise to
//! the same tsumugi id here, so a reader can always paste what a document
//! shows.
//!
//! The canonical spelling has **no leading zeros** (`1`, not `001`). The
//! export pads ids for column alignment (`#001`), and the sidebar shows the
//! same padded form, so a copy-pasted id must round-trip: `clean` strips the
//! zero padding of every dotted segment.

/// Normalise a user-supplied task id.
///
/// `t#87`, `T#87`, `#87`, `87`, `t#087` and `#087` all become `87`. The `t#`
/// prefix is the documented spelling for a tsumugi id; it is stripped **before**
/// any other resolution, and a bare `#87` keeps resolving to the tsumugi task
/// (it is not reinterpreted as an ai-todo id).
///
/// Every `.`-separated segment loses its leading zeros (`t#002.01` -> `2.1`),
/// so the padded form the export and the sidebar display round-trips through
/// `show`. A segment that is not all digits is left untouched.
pub fn clean(value: &str) -> String {
    let trimmed = value.trim();
    let rest = trimmed
        .strip_prefix("t#")
        .or_else(|| trimmed.strip_prefix("T#"))
        .unwrap_or(trimmed);
    let rest = rest.trim_start_matches('#');
    rest.split('.')
        .map(normalize_segment)
        .collect::<Vec<_>>()
        .join(".")
}

/// The **display** spelling of a task id.
///
/// `#` plus every `.`-separated segment left-padded with zeros to three digits:
/// `18` -> `#018`, `1.2` -> `#001.002`. Padding each segment (not just the last)
/// keeps the form unambiguous and equal to the zero-padded spelling the
/// round-trip test feeds back to `show`. This is the single source of the
/// display form: `list` (JSON `display_id` and `--format plain`) and the sidebar
/// all use it, so the padding cannot drift between them. The `id` field stays
/// bare — that is the input form [`clean`] accepts.
pub fn display_id(id: &str) -> String {
    let parts: Vec<String> = id
        .split('.')
        .map(|segment| {
            let width = segment.chars().count().max(3);
            format!("{segment:0>width$}")
        })
        .collect();
    format!("#{}", parts.join("."))
}

/// Strip the leading zeros of one dotted segment (`001` -> `1`, `000` -> `0`).
fn normalize_segment(segment: &str) -> String {
    if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()) {
        let trimmed = segment.trim_start_matches('0');
        if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        segment.to_string()
    }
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

    #[test]
    fn display_id_pads_each_segment_to_three() {
        assert_eq!(super::display_id("18"), "#018");
        assert_eq!(super::display_id("1"), "#001");
        assert_eq!(super::display_id("1234"), "#1234");
        // Every dotted segment is padded, so the form is uniform.
        assert_eq!(super::display_id("1.2"), "#001.002");
        assert_eq!(super::display_id("12.3"), "#012.003");
        assert_eq!(super::display_id("1.2.3"), "#001.002.003");
        // The display form round-trips through `clean`.
        for id in ["18", "1", "1234", "1.2", "12.3", "1.2.3"] {
            assert_eq!(clean(&super::display_id(id)), id, "round-trip {id}");
        }
    }

    #[test]
    fn leading_zeros_are_stripped() {
        assert_eq!(clean("001"), "1");
        assert_eq!(clean("#001"), "1");
        assert_eq!(clean("t#001"), "1");
        assert_eq!(clean("T#001"), "1");
        assert_eq!(clean("018"), "18");
        assert_eq!(clean("#018"), "18");
        // Each dotted segment, so the padded width form is safe.
        assert_eq!(clean("t#002.1"), "2.1");
        assert_eq!(clean("t#002.01"), "2.1");
        assert_eq!(clean("2.001"), "2.1");
        // All-zero segments collapse to a single `0`.
        assert_eq!(clean("0"), "0");
        assert_eq!(clean("000"), "0");
        assert_eq!(clean("1.000"), "1.0");
        // Non-numeric segments are untouched.
        assert_eq!(clean("t#abc"), "abc");
    }
}
