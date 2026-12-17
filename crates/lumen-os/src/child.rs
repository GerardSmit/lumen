//! Waiting on a spawned child process within a budget.

use std::io;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// Polls `child` every `poll` until it exits, or until `give_up` (checked between polls: a
/// deadline, a progress or memory check) returns true; the child is then killed and reaped and
/// the result is `Ok(None)`.
pub fn wait_or_kill(
    child: &mut Child,
    poll: Duration,
    mut give_up: impl FnMut() -> bool,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if give_up() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(poll);
    }
}

/// [`wait_or_kill`] with a wall-clock `limit` from now.
pub fn wait_timeout(
    child: &mut Child,
    limit: Duration,
    poll: Duration,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    wait_or_kill(child, poll, || Instant::now() >= deadline)
}

/// Capture a child's output with a deadline. Drain both pipes while it runs:
/// waiting for exit first can deadlock on a full stdout or stderr pipe.
/// A descendant can inherit the pipes, so EOF also has a bounded wait.
pub fn output_timeout(mut child: Child, limit: Duration) -> io::Result<Output> {
    type Reader = std::sync::mpsc::Receiver<io::Result<Vec<u8>>>;

    fn drain(pipe: Option<impl io::Read + Send + 'static>) -> io::Result<Option<Reader>> {
        let Some(mut pipe) = pipe else { return Ok(None) };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(result);
        })?;
        Ok(Some(rx))
    }

    fn finish(pipe: Option<Reader>, until: Instant) -> io::Result<Vec<u8>> {
        use std::sync::mpsc::RecvTimeoutError;
        let Some(rx) = pipe else { return Ok(Vec::new()) };
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(bytes) => bytes,
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("output reader stopped")),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "output pipe still open after child exited",
            )),
        }
    }

    let started = Instant::now();
    drop(child.stdin.take());
    let waited = (|| {
        let out = drain(child.stdout.take())?;
        let err = drain(child.stderr.take())?;
        let status = wait_timeout(&mut child, limit.saturating_sub(started.elapsed()), Duration::from_millis(2))?;
        Ok((out, err, status))
    })();
    let (out, err, status) = match waited {
        Ok(result) => result,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let Some(status) = status else {
        let until = Instant::now() + Duration::from_millis(500);
        let stdout = finish(out, until).unwrap_or_default();
        let stderr = finish(err, until).unwrap_or_default();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "process did not exit within {limit:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ),
        ));
    };
    let until = Instant::now() + Duration::from_secs(5);
    Ok(Output { status, stdout: finish(out, until)?, stderr: finish(err, until)? })
}

/// Like `Command::output`, with no input and a deadline.
pub fn run_timeout(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    output_timeout(child, limit)
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn drains_both_pipes_and_reaps_after_timeout() {
        const CHILD: &str = "LUMEN_CAPTURE_TEST";
        if let Ok(mode) = std::env::var(CHILD) {
            if mode == "slow" {
                std::thread::sleep(Duration::from_secs(30));
            } else {
                for _ in 0..32 {
                    std::io::stdout().write_all(&[b'X'; 8192]).unwrap();
                    std::io::stderr().write_all(&[b'Y'; 8192]).unwrap();
                }
            }
            return;
        }

        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "child::capture_tests::drains_both_pipes_and_reaps_after_timeout", "--nocapture"]);
        let output = run_timeout(cmd.env(CHILD, "write"), Duration::from_secs(10)).unwrap();
        assert!(output.status.success());
        assert!(output.stdout.iter().filter(|&&b| b == b'X').count() >= 32 * 8192);
        assert!(output.stderr.iter().filter(|&&b| b == b'Y').count() >= 32 * 8192);
        let started = Instant::now();
        let error = run_timeout(cmd.env(CHILD, "slow"), Duration::from_millis(150)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

/// Makes the command's child the leader of a new process group, so that it and everything it
/// spawns can be killed together with [`kill_group`]. A no-op off Unix.
pub fn new_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// Sends SIGKILL to every process in the group led by `child` (spawned with [`new_group`]).
/// Members outlive the leader, so this also works after the leader has been reaped. Off Unix it
/// kills the child only.
pub fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: killpg only signals; a stale group id yields ESRCH, which is ignored.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = child.kill();
}

/// [`wait_or_kill`] for a child spawned with [`new_group`]: whether the leader exits or is given
/// up on, the whole group is killed afterwards, so no grandchild outlives the run.
pub fn wait_or_kill_group(
    child: &mut Child,
    poll: Duration,
    give_up: impl FnMut() -> bool,
) -> io::Result<Option<ExitStatus>> {
    let waited = wait_or_kill(child, poll, give_up);
    kill_group(child);
    waited
}

/// [`wait_or_kill_group`] with a wall-clock `limit` from now.
pub fn wait_timeout_group(
    child: &mut Child,
    limit: Duration,
    poll: Duration,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    wait_or_kill_group(child, poll, || Instant::now() >= deadline)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn exits_or_is_killed() {
        let mut quick = Command::new("true").spawn().unwrap();
        let status = wait_timeout(
            &mut quick,
            Duration::from_secs(10),
            Duration::from_millis(5),
        )
        .unwrap();
        assert!(status.is_some_and(|s| s.success()));
        let mut slow = Command::new("sleep").arg("10").spawn().unwrap();
        let started = Instant::now();
        let status = wait_timeout(
            &mut slow,
            Duration::from_millis(50),
            Duration::from_millis(5),
        )
        .unwrap();
        assert!(status.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    fn alive(pid: &str) -> bool {
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn group_kill_reaches_grandchildren() {
        let dir = std::env::temp_dir().join(format!("lumen-os-child-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("grandchild.pid");
        let script = format!("sleep 30 & echo $! > {}; exit 0", pidfile.display());
        let mut child = new_group(Command::new("sh").args(["-c", &script]))
            .spawn()
            .unwrap();
        let status = wait_timeout_group(
            &mut child,
            Duration::from_secs(10),
            Duration::from_millis(5),
        )
        .unwrap();
        assert!(status.is_some_and(|s| s.success()));
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(&pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(&pid), "grandchild survived the group kill");
        std::fs::remove_file(&pidfile).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
