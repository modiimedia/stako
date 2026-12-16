use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

static CHILD_PROCESSES: RwLock<()> = RwLock::new(());

pub(crate) fn spawning_children() -> RwLockReadGuard<'static, ()> {
    CHILD_PROCESSES
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn no_children_spawning() -> RwLockWriteGuard<'static, ()> {
    CHILD_PROCESSES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
