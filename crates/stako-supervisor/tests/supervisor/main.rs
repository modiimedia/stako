mod compose;
mod compose_commands;
mod concurrency;
mod crash;
mod health;
mod logs;
mod ordering;
mod protocol;
mod requests;
mod restarts;
mod shutdown;
mod spawning;
mod support;
mod updates;

#[test]
fn supervisor_harness() {
    support::run_harness();
}

#[test]
fn closed_fds_harness() {
    spawning::run_closed_fds_harness();
}
