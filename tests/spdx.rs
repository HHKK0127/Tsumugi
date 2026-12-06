// SPDX-License-Identifier: MIT OR Apache-2.0
//! Every Rust source under `src/` and `tests/` (plus `build.rs`, when present)
//! starts with an SPDX license header on its first line.

use std::fs;
use std::path::PathBuf;

const HEADER: &str = "// SPDX-License-Identifier: MIT OR Apache-2.0";

fn rust_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in ["src", "tests"] {
        for entry in ignore::WalkBuilder::new(root).build() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path.to_path_buf());
            }
        }
    }
    // `build.rs` is optional, but must carry the header when present.
    out.push(PathBuf::from("build.rs"));
    out
}

#[test]
fn every_rust_source_has_an_spdx_header() {
    let files = rust_files();
    assert!(
        files.len() > 20,
        "the walk found too few files: {}",
        files.len()
    );
    let mut missing = Vec::new();
    for path in files {
        if !path.exists() {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let first = text.lines().next().unwrap_or_default();
        if first.trim_end() != HEADER {
            missing.push(path.display().to_string());
        }
    }
    assert!(missing.is_empty(), "missing SPDX header: {missing:?}");
}
