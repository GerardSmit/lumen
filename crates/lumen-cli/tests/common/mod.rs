use std::process::{Command, Output};
use std::time::Duration;

/// A child keeping its loop alive must fail the test within its budget.
pub fn output_within(mut command: Command, deadline: Duration) -> Output {
    lumen_os::child::run_timeout(&mut command, deadline)
        .unwrap_or_else(|error| panic!("lumen-cli {command:?} failed: {error}"))
}
