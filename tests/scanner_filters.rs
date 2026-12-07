// SPDX-License-Identifier: MIT OR Apache-2.0
//! C3/C4: hidden dirs are scanned (`.github`), `.git` is not, and comment
//! kinds are matched case-insensitively.

use tsumugi::comments;

fn kinds(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn hidden_dirs_are_scanned_but_git_is_excluded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("src/a.rs"), "// TODO: src\n").unwrap();
    std::fs::write(root.join(".github/workflows/x.yml"), "# TODO: hidden\n").unwrap();
    std::fs::write(root.join(".git/probe.txt"), "# TODO: in git\n").unwrap();

    let found = comments::scan(
        &kinds(&["."]),
        &kinds(&["TODO"]),
        &kinds(&[".git"]),
        root,
        100,
    )
    .unwrap();
    let paths: Vec<&str> = found.iter().map(|c| c.path.as_str()).collect();
    assert!(paths.iter().any(|p| p.contains(".github")), "{paths:?}");
    assert!(paths.iter().any(|p| p.contains("a.rs")), "{paths:?}");
    assert!(
        !paths.iter().any(|p| p.contains(".git/")),
        "must not scan .git: {paths:?}"
    );
}

#[test]
fn comment_kinds_are_case_insensitive() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/l.rs"), "// todo: lower\n").unwrap();
    std::fs::write(root.join("src/m.rs"), "// Todo: mixed\n").unwrap();
    std::fs::write(root.join("src/u.rs"), "// TODO: upper\n").unwrap();

    let found = comments::scan(
        &kinds(&["."]),
        &kinds(&["TODO"]),
        &kinds(&[".git"]),
        root,
        100,
    )
    .unwrap();
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().all(|c| c.kind == "TODO"), "{found:?}");
}
