use std::process::ExitCode;

use xtask::{Language, files, find_comments, position, strip::strip};

const USAGE: &str = "usage: cargo xtask comments [--strip] [--diff]
       cargo xtask scenarios [NUMBER...]

Checks Rust, TOML, YAML and shell files for comments.
  --strip   remove comments instead of reporting them
  --diff    only look at files changed against origin/master (or master)

Runs the v0.1 validation scenarios against examples/shopfront (needs Docker).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("comments") => {}
        Some("scenarios") => return xtask::scenarios::main(&args[1..]),
        Some("-h" | "--help") | None => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => return usage_error(&format!("unknown task {other:?}")),
    }
    let mut strip_mode = false;
    let mut diff_only = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "--strip" => strip_mode = true,
            "--diff" => diff_only = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => return usage_error(&format!("unknown option {other:?}")),
        }
    }
    match run(strip_mode, diff_only) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("error: {message}\n\n{USAGE}");
    ExitCode::from(2)
}

fn run(strip_mode: bool, diff_only: bool) -> Result<ExitCode, String> {
    let root = files::repo_root()?;
    let mut reported = 0;
    let mut stripped_files = 0;
    for path in files::candidates(&root, diff_only)? {
        let full = root.join(&path);
        if full.is_symlink() || !full.is_file() {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&full) else {
            continue;
        };
        let Some(language) = Language::detect(&path, &src) else {
            continue;
        };
        if strip_mode {
            let stripped = strip(language, &src);
            if stripped != src {
                std::fs::write(&full, stripped)
                    .map_err(|error| format!("cannot write {path}: {error}"))?;
                println!("stripped {path}");
                stripped_files += 1;
            }
            continue;
        }
        for found in find_comments(language, &src) {
            if found.allowed {
                continue;
            }
            let at = position(&src, found.comment.start);
            let first_line = src[found.comment.start..found.comment.end]
                .lines()
                .next()
                .unwrap_or_default();
            println!("{path}:{}:{}: {first_line}", at.line, at.column);
            reported += 1;
        }
    }
    if strip_mode {
        println!("stripped comments from {stripped_files} file(s)");
        return Ok(ExitCode::SUCCESS);
    }
    if reported > 0 {
        eprintln!(
            "\nfound {reported} comment(s). Source files contain no comments: see AGENTS.md.\n\
             Run `cargo xtask comments --strip --diff` to remove them from changed files."
        );
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}
