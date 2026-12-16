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
    #[cfg(target_os = "macos")]
    assert!(
        supported,
        "the temporary directory on macOS should be on APFS, which supports clonefile"
    );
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

#[test]
fn the_artifacts_lock_excludes_other_holders() {
    let (_dir, paths) = setup();
    let lock = lock_artifacts(&paths, ID).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let waiter_paths = paths.clone();
    let waiter = std::thread::spawn(move || {
        let lock = lock_artifacts(&waiter_paths, ID).unwrap();
        sender.send(()).unwrap();
        drop(lock);
    });
    assert!(
        receiver
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_err(),
        "a second holder got the lock"
    );
    drop(lock);
    receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the waiter gets the lock once it is released");
    waiter.join().unwrap();
}

#[test]
fn a_lock_on_a_removed_stack_directory_is_refused() {
    let (_dir, paths) = setup();
    let lock = lock_artifacts(&paths, ID).unwrap();
    let waiter_paths = paths.clone();
    let waiter = std::thread::spawn(move || lock_artifacts(&waiter_paths, ID));
    std::thread::sleep(std::time::Duration::from_millis(200));
    fs::remove_dir_all(paths.stack_dir(ID).unwrap()).unwrap();
    drop(lock);
    assert!(matches!(
        waiter.join().unwrap(),
        Err(Error::StackNotFound(_))
    ));
}

#[test]
fn setuid_and_setgid_bits_are_dropped() {
    let (dir, paths) = setup();
    let source = dir.path().join("tool");
    fs::write(&source, "x").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o6755)).unwrap();
    let pinned = pin_artifact_with(&paths, ID, "tool", &source, CloneMode::Never).unwrap();
    assert_eq!(mode(&pinned.path), 0o755);
    let cloned = pin_artifact(&paths, ID, "tool", &source).unwrap();
    assert_eq!(mode(&cloned.path), 0o755);
}

#[test]
fn a_symbolic_link_artifact_copies_what_it_points_to() {
    let (dir, paths) = setup();
    let file = dir.path().join("real-app");
    write_executable(&file, "app");
    let tree = dir.path().join("real-site");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("index.html"), "hi").unwrap();
    std::os::unix::fs::symlink(&file, dir.path().join("app")).unwrap();
    std::os::unix::fs::symlink(&tree, dir.path().join("site")).unwrap();

    let app = pin_artifact(&paths, ID, "app", &dir.path().join("app")).unwrap();
    assert!(fs::symlink_metadata(&app.path).unwrap().is_file());
    assert_eq!(fs::read_to_string(&app.path).unwrap(), "app");
    assert_eq!(mode(&app.path), 0o751);
    let site = pin_artifact(&paths, ID, "site", &dir.path().join("site")).unwrap();
    assert!(fs::symlink_metadata(&site.path).unwrap().is_dir());
    assert_eq!(
        fs::read_to_string(site.path.join("index.html")).unwrap(),
        "hi"
    );
}

#[test]
fn a_failed_directory_copy_leaves_nothing_and_is_not_retried() {
    let (dir, paths) = setup();
    let source = dir.path().join("site");
    fs::create_dir_all(source.join("a/b")).unwrap();
    fs::write(source.join("a/b/file"), "x").unwrap();
    fs::set_permissions(source.join("a"), fs::Permissions::from_mode(0o555)).unwrap();
    let fifo = std::ffi::CString::new(
        source
            .join("a/b/pipe")
            .as_os_str()
            .to_str()
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    fs::set_permissions(source.join("a/b"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);

    let error = pin_artifact(&paths, ID, "site", &source).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("neither a file, a directory nor a symbolic link"),
        "{error}"
    );
    assert!(artifact_copies(&paths, ID, "site").unwrap().is_empty());
    fs::set_permissions(source.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_tree_that_contains_the_state_root_is_refused() {
    let (dir, paths) = setup();
    let error = pin_artifact(&paths, ID, "everything", dir.path()).unwrap_err();
    assert!(
        matches!(error, Error::ArtifactContainsState { .. }),
        "{error}"
    );
    assert!(
        artifact_copies(&paths, ID, "everything")
            .unwrap()
            .is_empty()
    );
    std::os::unix::fs::symlink(paths.root(), dir.path().join("link-to-state")).unwrap();
    assert!(matches!(
        pin_artifact(&paths, ID, "state", &dir.path().join("link-to-state")).unwrap_err(),
        Error::ArtifactContainsState { .. }
    ));
}

#[test]
fn deep_trees_are_copied_without_a_descriptor_per_level() {
    let (dir, paths) = setup();
    let source = dir.path().join("deep");
    let mut leaf = source.clone();
    for _ in 0..300 {
        leaf.push("d");
    }
    fs::create_dir_all(&leaf).unwrap();
    fs::write(leaf.join("bottom"), "deep").unwrap();
    let pinned = pin_artifact(&paths, ID, "deep", &source).unwrap();
    let mut copied = pinned.path.clone();
    for _ in 0..300 {
        copied.push("d");
    }
    assert_eq!(fs::read_to_string(copied.join("bottom")).unwrap(), "deep");
}

#[test]
fn a_directory_without_files_is_never_reported_as_cloned() {
    let (dir, paths) = setup();
    let source = dir.path().join("empty");
    fs::create_dir_all(source.join("sub")).unwrap();
    for mode in [CloneMode::Never, CloneMode::Auto] {
        let pinned = pin_artifact_with(&paths, ID, "empty", &source, mode).unwrap();
        assert_eq!(pinned.method, CopyMethod::Copied);
    }
}
