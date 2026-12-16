use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const SKIPPED_DIRS: [&str; 2] = ["target", "docs"];

pub fn candidates(root: &Path, diff_only: bool) -> Result<Vec<String>, String> {
    let listed = git(
        root,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )?;
    let mut paths: BTreeSet<String> = listed.lines().map(str::to_owned).collect();
    if diff_only {
        let changed = changed_files(root)?;
        paths.retain(|path| changed.contains(path));
    }
    Ok(paths.into_iter().filter(|path| !is_skipped(path)).collect())
}

pub fn is_skipped(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    parts
        .first()
        .is_some_and(|first| SKIPPED_DIRS.contains(first))
        || parts.contains(&"target")
}

pub fn repo_root() -> Result<PathBuf, String> {
    let current =
        std::env::current_dir().map_err(|error| format!("no current directory: {error}"))?;
    let top = git(&current, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(top.trim_end()))
}

fn changed_files(root: &Path) -> Result<BTreeSet<String>, String> {
    let base = ["origin/master", "master"]
        .into_iter()
        .find(|candidate| git(root, &["rev-parse", "--verify", "--quiet", candidate]).is_ok())
        .ok_or("--diff needs a branch named origin/master or master to compare against")?;
    let merge_base = git(root, &["merge-base", "HEAD", base])?;
    let merge_base = merge_base.trim();
    let mut changed = BTreeSet::new();
    for args in [
        vec!["diff", "--name-only", "--no-renames", merge_base],
        vec![
            "diff",
            "--name-only",
            "--no-renames",
            "--cached",
            merge_base,
        ],
        vec!["ls-files", "--others", "--exclude-standard"],
    ] {
        changed.extend(git(root, &args)?.lines().map(str::to_owned));
    }
    Ok(changed)
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "git printed a path that is not UTF-8".to_owned())
}
