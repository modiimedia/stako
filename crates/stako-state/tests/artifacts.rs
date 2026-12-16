use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use stako_state::{
    CloneMode, CopyMethod, Error, Paths, artifact_copies, copy_artifact, lock_artifacts,
    pin_artifact, pin_artifact_with, remove_old_copies,
};

const ID: &str = "art1fact";

fn setup() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_root(dir.path().join("home")).unwrap();
    paths.ensure_root().unwrap();
    fs::create_dir(paths.stack_dir(ID).unwrap()).unwrap();
    (dir, paths)
}

fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o751)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn copies_get_new_numbers_and_keep_permissions() {
    let (dir, paths) = setup();
    let source = dir.path().join("api");
    write_executable(&source, "#!/bin/sh\necho one\n");

    let first = pin_artifact(&paths, ID, "api", &source).unwrap();
    assert_eq!(first.number, 1);
    assert_eq!(first.path, paths.artifacts_dir(ID).unwrap().join("api.1"));
    assert_eq!(mode(&first.path), 0o751);

    write_executable(&source, "#!/bin/sh\necho two\n");
    let second = pin_artifact(&paths, ID, "api", &source).unwrap();
    assert_eq!(second.number, 2);
    assert_eq!(
        fs::read_to_string(&first.path).unwrap(),
        "#!/bin/sh\necho one\n"
    );
    assert_eq!(
        fs::read_to_string(&second.path).unwrap(),
        "#!/bin/sh\necho two\n"
    );
    assert_eq!(mode(&second.path), 0o751);
    assert_eq!(mode(&paths.artifacts_dir(ID).unwrap()), 0o700);

    let other = pin_artifact(&paths, ID, "api-v2", &source).unwrap();
    assert_eq!(other.number, 1);
    let numbers: Vec<u32> = artifact_copies(&paths, ID, "api")
        .unwrap()
        .iter()
        .map(|copy| copy.number)
        .collect();
    assert_eq!(numbers, [1, 2]);
}

#[test]
fn an_existing_copy_is_never_overwritten() {
    let (dir, paths) = setup();
    let source = dir.path().join("api");
    write_executable(&source, "new");
    let destination = dir.path().join("taken");
    fs::write(&destination, "old").unwrap();
    let error = copy_artifact(&source, &destination, CloneMode::Auto).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&destination).unwrap(), "old");

    let first = pin_artifact(&paths, ID, "api", &source).unwrap();
    let inode = fs::metadata(&first.path).unwrap().ino();
    let second = pin_artifact(&paths, ID, "api", &source).unwrap();
    assert_ne!(first.path, second.path);
    assert_eq!(fs::metadata(&first.path).unwrap().ino(), inode);
}

#[test]
fn the_plain_copy_fallback_keeps_contents_and_permissions() {
    let (dir, paths) = setup();
    let source = dir.path().join("tool");
    write_executable(&source, "#!/bin/sh\necho fallback\n");
    let pinned = pin_artifact_with(&paths, ID, "tool", &source, CloneMode::Never).unwrap();
    assert_eq!(pinned.method, CopyMethod::Copied);
    assert_eq!(
        fs::read_to_string(&pinned.path).unwrap(),
        "#!/bin/sh\necho fallback\n"
    );
    assert_eq!(mode(&pinned.path), 0o751);
}

#[test]
fn copy_on_write_is_used_where_the_file_system_supports_it() {
    let (dir, paths) = setup();
    let source = dir.path().join("tool");
    write_executable(&source, "#!/bin/sh\necho cloned\n");
    let pinned = pin_artifact_with(&paths, ID, "tool", &source, CloneMode::Auto).unwrap();
    assert_eq!(
        fs::read_to_string(&pinned.path).unwrap(),
        "#!/bin/sh\necho cloned\n"
    );
    assert_eq!(mode(&pinned.path), 0o751);
    let supported = file_system_clones(dir.path());
    eprintln!("copy-on-write supported here: {supported}");
    let expected = if supported {
        CopyMethod::Cloned
    } else {
        CopyMethod::Copied
    };
    assert_eq!(pinned.method, expected);
    write_executable(&source, "changed");
    assert_eq!(
        fs::read_to_string(&pinned.path).unwrap(),
        "#!/bin/sh\necho cloned\n"
    );
}

#[cfg(target_os = "macos")]
fn file_system_clones(dir: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let probe = dir.join("probe-source");
    let target = dir.join("probe-target");
    fs::write(&probe, "x").unwrap();
    let from = CString::new(probe.as_os_str().as_bytes()).unwrap();
    let to = CString::new(target.as_os_str().as_bytes()).unwrap();
    unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) == 0 }
}

#[cfg(target_os = "linux")]
fn file_system_clones(dir: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let probe = dir.join("probe-source");
    fs::write(&probe, "x").unwrap();
    let from = fs::File::open(&probe).unwrap();
    let to = fs::File::create(dir.join("probe-target")).unwrap();
    unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) == 0 }
}

#[test]
fn directories_are_copied_recursively() {
    let (dir, paths) = setup();
    let source = dir.path().join("site");
    fs::create_dir_all(source.join("assets/img")).unwrap();
    fs::write(source.join("index.html"), "<h1>hi</h1>").unwrap();
    write_executable(&source.join("assets/serve"), "#!/bin/sh\n");
    fs::write(source.join("assets/img/logo.svg"), "<svg/>").unwrap();
    std::os::unix::fs::symlink("index.html", source.join("home.html")).unwrap();
    fs::set_permissions(source.join("assets/img"), fs::Permissions::from_mode(0o555)).unwrap();

    let pinned = pin_artifact(&paths, ID, "site", &source).unwrap();
    assert!(pinned.path.is_dir());
    assert_eq!(
        fs::read_to_string(pinned.path.join("index.html")).unwrap(),
        "<h1>hi</h1>"
    );
    assert_eq!(
        fs::read_to_string(pinned.path.join("assets/img/logo.svg")).unwrap(),
        "<svg/>"
    );
    assert_eq!(mode(&pinned.path.join("assets/serve")), 0o751);
    assert_eq!(
        fs::read_link(pinned.path.join("home.html")).unwrap(),
        Path::new("index.html")
    );
    assert_eq!(mode(&pinned.path.join("assets/img")), 0o755);

    let second = pin_artifact(&paths, ID, "site", &source).unwrap();
    let third = pin_artifact(&paths, ID, "site", &source).unwrap();
    let removed = remove_old_copies(&paths, ID, "site", &third.path).unwrap();
    assert_eq!(removed, std::slice::from_ref(&pinned.path));
    assert!(!pinned.path.exists());
    assert!(second.path.exists());
    fs::set_permissions(source.join("assets/img"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn old_copies_are_removed_but_the_current_and_previous_are_kept() {
    let (dir, paths) = setup();
    let source = dir.path().join("api");
    write_executable(&source, "x");
    let copies: Vec<_> = (0..5)
        .map(|_| pin_artifact(&paths, ID, "api", &source).unwrap().path)
        .collect();
    let removed = remove_old_copies(&paths, ID, "api", &copies[3]).unwrap();
    assert_eq!(
        removed,
        [copies[0].clone(), copies[1].clone(), copies[4].clone()]
    );
    let left: Vec<u32> = artifact_copies(&paths, ID, "api")
        .unwrap()
        .iter()
        .map(|copy| copy.number)
        .collect();
    assert_eq!(left, [3, 4]);

    let unknown = remove_old_copies(&paths, ID, "api", &dir.path().join("elsewhere")).unwrap();
    assert!(unknown.is_empty());
    assert_eq!(artifact_copies(&paths, ID, "api").unwrap().len(), 2);
}

#[test]
fn a_missing_artifact_names_the_service_and_path() {
    let (dir, paths) = setup();
    let missing = dir.path().join("target/debug/api");
    let error = pin_artifact(&paths, ID, "api", &missing).unwrap_err();
    assert!(matches!(error, Error::ArtifactMissing { .. }), "{error}");
    let message = error.to_string();
    assert!(message.contains("`api`"), "{message}");
    assert!(message.contains("target/debug/api"), "{message}");
    assert!(artifact_copies(&paths, ID, "api").unwrap().is_empty());
}

#[test]
fn the_artifacts_lock_needs_the_stack_directory() {
    let (_dir, paths) = setup();
    let lock = lock_artifacts(&paths, ID).unwrap();
    drop(lock);
    assert!(matches!(
        lock_artifacts(&paths, "nostack1"),
        Err(Error::StackNotFound(_))
    ));
}
