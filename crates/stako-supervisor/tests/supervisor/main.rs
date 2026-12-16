mod crash;
mod health;
mod logs;
mod ordering;
mod protocol;
mod requests;
mod restarts;
mod shutdown;
mod support;

#[test]
fn supervisor_harness() {
    support::run_harness();
}
