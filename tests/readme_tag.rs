// SPDX-License-Identifier: MIT OR Apache-2.0
//! Task 4: the README install snippets must reference the crate's own version,
//! so a release cannot leave `--tag vX.Y.Z` pointing at an old tag.

use std::fs;

#[test]
fn readme_install_tag_matches_the_crate_version() {
    let readme = fs::read_to_string("README.md").unwrap();
    let version = env!("CARGO_PKG_VERSION");

    // Collect the `vX.Y.Z` following every `--tag v` occurrence.
    let mut found = Vec::new();
    let needle = "--tag v";
    let mut cursor = 0;
    while let Some(offset) = readme[cursor..].find(needle) {
        let start = cursor + offset + needle.len();
        let end = readme[start..]
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map(|len| start + len)
            .unwrap_or(readme.len());
        found.push(readme[start..end].to_string());
        cursor = end.max(start);
    }

    assert!(
        !found.is_empty(),
        "no `--tag vX.Y.Z` install snippet found in README.md"
    );
    for tag in &found {
        assert_eq!(
            tag, version,
            "README install tag must match Cargo.toml ({version})"
        );
    }
}
