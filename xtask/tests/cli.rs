use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

fn write(dir: &Path, path: &str, contents: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, contents).unwrap();
}

fn xtask(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("comments")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn repo(name: &str) -> PathBuf {
    let dir = scratch(name);
    git(&dir, &["init", "--quiet", "--initial-branch=master"]);
    write(&dir, ".gitignore", "ignored.rs\n");
    write(&dir, "clean.rs", "fn main() {}\n");
    write(&dir, "README.md", "# Title\n");
    write(&dir, "docs/example.yaml", "# documentation sample\n");
    write(&dir, "migrations/001.sql", "-- sql comment\n");
    write(&dir, "ignored.rs", "// ignored by git\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "init"]);
    dir
}

#[test]
fn clean_repo_passes() {
    let dir = repo("clean_repo_passes");
    let output = xtask(&dir, &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "");
}

#[test]
fn reports_tracked_and_untracked_files_with_positions() {
    let dir = repo("reports_tracked_and_untracked");
    write(&dir, "src/lib.rs", "fn f() {}\n    // tracked\n");
    git(&dir, &["add", "src/lib.rs"]);
    write(&dir, "Cargo.toml", "[package] # untracked\n");
    write(&dir, "scripts/run", "#!/bin/sh\necho hi # shell\n");
    let output = xtask(&dir, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        "Cargo.toml:1:11: # untracked\nscripts/run:2:9: # shell\nsrc/lib.rs:2:5: // tracked\n"
    );
}

#[test]
fn diff_mode_only_sees_changed_files() {
    let dir = repo("diff_mode_only_sees_changed_files");
    write(&dir, "old.rs", "// already on master\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "old"]);
    git(&dir, &["checkout", "--quiet", "-b", "feature"]);
    write(&dir, "committed.rs", "// committed on branch\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "branch"]);
    write(&dir, "staged.rs", "// staged\n");
    git(&dir, &["add", "staged.rs"]);
    write(&dir, "clean.rs", "fn main() {} // edited\n");
    write(&dir, "new.rs", "// untracked\n");

    let output = xtask(&dir, &["--diff"]);
    assert_eq!(output.status.code(), Some(1));
    let reported = stdout(&output);
    for path in ["committed.rs", "staged.rs", "clean.rs", "new.rs"] {
        assert!(
            reported.contains(&format!("{path}:1:")),
            "{path} in {reported}"
        );
    }
    assert!(!reported.contains("old.rs"), "{reported}");

    let output = xtask(&dir, &["--strip", "--diff"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("clean.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(std::fs::read_to_string(dir.join("new.rs")).unwrap(), "");
    assert_eq!(
        std::fs::read_to_string(dir.join("old.rs")).unwrap(),
        "// already on master\n"
    );
    let output = xtask(&dir, &["--diff"]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn strip_rewrites_every_file() {
    let dir = repo("strip_rewrites_every_file");
    write(&dir, "a.yml", "# top\nkey: value # trailing\n");
    write(&dir, "b.sh", "#!/bin/sh\n# drop\necho hi\n");
    let output = xtask(&dir, &["--strip"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.yml")).unwrap(),
        "key: value\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("b.sh")).unwrap(),
        "#!/bin/sh\necho hi\n"
    );
    assert!(xtask(&dir, &[]).status.success());
}

#[test]
fn unknown_options_fail() {
    let dir = repo("unknown_options_fail");
    assert_eq!(xtask(&dir, &["--nope"]).status.code(), Some(2));
}

#[test]
fn stripped_rust_still_compiles() {
    let src = r####"
//! Crate docs.

use std::fmt;

/// Docs on a plain struct.
pub struct Point {
    /// x
    pub x: i32, // trailing
    /* before y */ pub y: i32,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /* nested /* block */ comment */
        let label = "// not a comment";
        let raw = r#"/* "quoted" */"#;
        let c = '"';
        let slash = b'/';
        write!(f, "{label}{raw}{c}{slash}{}/*{}*/", self.x, self.y)
    }
}

/**
 * Block docs.
 */
pub fn total<'a>(points: &'a [Point]) -> i32 {
    points.iter().map(|p| p.x/*inline*/+p.y).sum() // sum
}
"####;
    let stripped = xtask::strip::strip(xtask::Language::Rust, src);
    assert!(!stripped.contains("before y"), "{stripped}");
    assert!(!stripped.contains("Block docs"), "{stripped}");
    assert!(stripped.contains("\"// not a comment\""), "{stripped}");

    let dir = scratch("stripped_rust_still_compiles");
    let file = dir.join("stripped.rs");
    std::fs::write(&file, &stripped).unwrap();
    let output = Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned()))
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--emit",
            "metadata",
            "-D",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&dir)
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{stripped}",
        String::from_utf8_lossy(&output.stderr)
    );
}
