// SPDX-License-Identifier: MIT OR Apache-2.0
//! The license allow-lists in `deny.toml` (cargo-deny) and `about.toml`
//! (cargo-about) must stay identical, or one tool can silently drift.

use std::collections::BTreeSet;
use std::fs;

/// Collect the quoted strings in the array literal `key = [ ... ]`.
fn quoted_after(text: &str, key: &str) -> BTreeSet<String> {
    let needle = format!("{key} = [");
    let start = text
        .find(&needle)
        .unwrap_or_else(|| panic!("`{key} = [` not found"));
    let rest = &text[start + needle.len()..];
    let end = rest.find(']').expect("array is not closed");
    let body = &rest[..end];

    let mut set = BTreeSet::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut value = String::new();
        for c in chars.by_ref() {
            if c == '"' {
                break;
            }
            value.push(c);
        }
        set.insert(value);
    }
    set
}

#[test]
fn deny_and_about_license_lists_match() {
    let deny = fs::read_to_string("deny.toml").unwrap();
    let about = fs::read_to_string("about.toml").unwrap();

    let deny_allow = quoted_after(&deny, "allow");
    let about_accepted = quoted_after(&about, "accepted");

    assert!(!deny_allow.is_empty(), "deny.toml allow list is empty");
    assert!(
        !about_accepted.is_empty(),
        "about.toml accepted list is empty"
    );
    assert_eq!(
        deny_allow, about_accepted,
        "deny.toml allow and about.toml accepted must list the same licenses"
    );
}
