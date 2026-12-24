//! Process interruption handling and child process supervision.

use std::io;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static INTERRUPT: AtomicBool = AtomicBool::new(false);
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Installs handlers for SIGINT and SIGTERM that request cooperative cancellation.
pub fn install() {
    std::mem::forget(install_scoped());
}

pub struct SignalGuard {
    #[cfg(unix)]
    previous: [usize; 2],
}

// Restore normal signal handling before blocking on line-based parameter input.
pub fn install_scoped() -> SignalGuard {
    SignalGuard {
        #[cfg(unix)]
        previous: unsafe {
            let handler = handle_signal as *const () as usize;
            [
                imp::signal(imp::SIGINT, handler),
                imp::signal(imp::SIGTERM, handler),
            ]
        },
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            imp::signal(imp::SIGINT, self.previous[0]);
            imp::signal(imp::SIGTERM, self.previous[1]);
        }
    }
}

// A pause uses the same child teardown, but must never clear a concurrent signal.
static PAUSE: AtomicBool = AtomicBool::new(false);
static INTERACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_interactive(enabled: bool) {
    INTERACTIVE.store(enabled, Ordering::Relaxed);
}
pub fn interactive() -> bool {
    INTERACTIVE.load(Ordering::Relaxed)
}
pub fn request_pause() {
    PAUSE.store(true, Ordering::Relaxed);
}
pub fn take_pause() -> bool {
    PAUSE.swap(false, Ordering::Relaxed)
}
// Consume only SIGINT after children have stopped. SIGTERM is never cleared.
pub fn take_interrupt() -> bool {
    INTERRUPT.swap(false, Ordering::AcqRel)
}
pub fn request_stop() {
    CANCELLED.store(true, Ordering::Relaxed);
}
pub fn stopping() -> bool {
    CANCELLED.load(Ordering::Relaxed) || INTERRUPT.load(Ordering::Relaxed)
}

/// Returns true when the current attempt must stop.
pub fn is_cancelled() -> bool {
    stopping() || PAUSE.load(Ordering::Relaxed)
}

/// Sends SIGTERM (or SIGKILL when `force` is true) to a child process group.
pub fn terminate_process_group(pid: u32, force: bool) {
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return;
        }
        let signal = if force { imp::SIGKILL } else { imp::SIGTERM };
        unsafe {
            imp::kill(-(pid as i32), signal);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, force);
    }
}

/// Cooperative cancellation state for one child process group.
pub struct ChildCancel {
    signalled_at: Option<Instant>,
    forced: bool,
}

impl Default for ChildCancel {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildCancel {
    pub fn new() -> Self {
        Self {
            signalled_at: None,
            forced: false,
        }
    }

    /// Explicitly requests termination of the process group (for example after a timeout).
    pub fn request_stop(&mut self, pid: u32) {
        if self.signalled_at.is_none() {
            terminate_process_group(pid, false);
            self.signalled_at = Some(Instant::now());
        }
    }

    /// Forwards a pending cancellation to the child process group with a grace period
    /// and escalates an already requested stop to SIGKILL after the grace period.
    pub fn poll(&mut self, pid: u32) {
        let pending_cancel = is_cancelled();
        if pending_cancel && self.signalled_at.is_none() {
            self.request_stop(pid);
        }
        if let Some(at) = self.signalled_at {
            if !self.forced && at.elapsed() >= Duration::from_secs(2) {
                terminate_process_group(pid, true);
                self.forced = true;
            }
        }
    }

    /// Returns true once the escalation to SIGKILL has been sent.
    pub fn is_forced(&self) -> bool {
        self.forced
    }
}

/// Result of checking an agent deadline.
#[derive(Debug)]
pub enum DeadlineState {
    NotDue,
    Exited(ExitStatus),
    TimedOut,
}

/// Checks whether `timeout` has elapsed since `started`.
///
/// Before reporting a timeout, the direct child is polled so a process that
/// already exited at the boundary keeps its actual exit status.
pub fn check_deadline(
    child: &mut Child,
    started: Instant,
    timeout: Duration,
) -> io::Result<DeadlineState> {
    if started.elapsed() < timeout {
        return Ok(DeadlineState::NotDue);
    }
    match child.try_wait()? {
        Some(status) => Ok(DeadlineState::Exited(status)),
        None => Ok(DeadlineState::TimedOut),
    }
}

/// Guarantees termination and reaping of the direct child and its process
/// group after a stop was initiated or a supervision error occurred.
///
/// Requests SIGTERM if no stop was requested yet, escalates to SIGKILL after
/// the shared grace period even if non-blocking waits fail, reaps the direct
/// child, and waits until no process remains in the group.
pub fn terminate_and_reap(child: &mut Child, child_cancel: &mut ChildCancel) {
    #[cfg(not(unix))]
    {
        let _ = child_cancel;
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(unix)]
    {
        let pid = child.id();
        child_cancel.request_stop(pid);
        let mut reaped = false;
        loop {
            child_cancel.poll(pid);
            if !reaped {
                match child.try_wait() {
                    Ok(Some(_)) => reaped = true,
                    Ok(None) => {}
                    Err(_) => {
                        // A non-blocking wait can fail (for example after the child
                        // was reaped elsewhere). Keep escalating until SIGKILL has
                        // been sent, then reap the direct child with a blocking wait.
                        if child_cancel.is_forced() {
                            let _ = child.wait();
                            reaped = true;
                        }
                    }
                }
            }
            if reaped && !process_group_alive(pid) {
                break;
            }
            if !reaped && !process_group_alive(pid) {
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Returns true when any process remains in the child's process group.
pub fn process_group_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return false;
        }
        unsafe { imp::kill(-(pid as i32), 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Tries to take a non-blocking exclusive advisory lock on an open file.
pub fn try_lock_exclusive(file: &std::fs::File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let result = unsafe { imp::flock(file.as_raw_fd(), imp::LOCK_EX | imp::LOCK_NB) };
        if result == 0 {
            Ok(true)
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                Ok(false)
            } else {
                Err(err)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(true)
    }
}

/// Checks whether a process with the given PID is still alive.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return false;
        }
        unsafe { imp::kill(pid as i32, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(unix)]
extern "C" fn handle_signal(signal: i32) {
    if signal == imp::SIGINT {
        INTERRUPT.store(true, Ordering::SeqCst);
    } else {
        CANCELLED.store(true, Ordering::SeqCst);
    }
}

#[cfg(unix)]
mod imp {
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
    pub const SIGKILL: i32 = 9;
    pub const LOCK_EX: i32 = 2;
    pub const LOCK_NB: i32 = 4;

    extern "C" {
        pub fn signal(signal: i32, handler: usize) -> usize;
        pub fn kill(pid: i32, signal: i32) -> i32;
        pub fn flock(fd: i32, operation: i32) -> i32;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    fn process_alive_checks_current_pid() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(u32::MAX));
    }

    #[test]
    fn check_deadline_reports_exited_child_at_boundary() {
        let mut child = Command::new("sh").arg("-c").arg("exit 0").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now() - Duration::from_secs(5);
        match check_deadline(&mut child, started, Duration::from_secs(1)).unwrap() {
            DeadlineState::Exited(status) => assert!(status.success()),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("expected exited child status, got {other:?}");
            }
        }
    }

    #[test]
    fn check_deadline_splits_running_and_timeout_states() {
        let mut child = Command::new("sh").arg("-c").arg("sleep 5").spawn().unwrap();
        let running = check_deadline(&mut child, Instant::now(), Duration::from_secs(5)).unwrap();
        assert!(matches!(running, DeadlineState::NotDue));
        let elapsed = Instant::now() - Duration::from_secs(5);
        let timed_out = check_deadline(&mut child, elapsed, Duration::from_secs(1)).unwrap();
        assert!(matches!(timed_out, DeadlineState::TimedOut));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn terminate_and_reap_kills_group_ignoring_term_after_stop_requested() {
        let base = std::env::temp_dir().join(format!("dfl-cancel-cleanup-{}", std::process::id()));
        let pid_file = base.with_extension("parent.pid");
        let child_file = base.with_extension("child.pid");
        let _ = fs::remove_file(&pid_file);
        let _ = fs::remove_file(&child_file);
        let script = format!(
            "trap '' TERM\necho $$ > \"{}\"\n(sleep 30) &\necho $! > \"{}\"\nwait\n",
            pid_file.display(),
            child_file.display()
        );
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.process_group(0);
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let mut child_cancel = ChildCancel::new();
        let spawned = Instant::now();
        while !(pid_file.exists() && child_file.exists()) {
            assert!(
                spawned.elapsed() < Duration::from_secs(3),
                "test agent did not start"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        child_cancel.request_stop(pid);
        std::thread::sleep(Duration::from_millis(20));
        let started = Instant::now();
        terminate_and_reap(&mut child, &mut child_cancel);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(1500),
            "stop escalated too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "cleanup took too long: {elapsed:?}"
        );
        assert!(!process_group_alive(pid));
        for file in [&pid_file, &child_file] {
            let parsed: u32 = fs::read_to_string(file).unwrap().trim().parse().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while process_alive(parsed) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!process_alive(parsed), "process {parsed} is still alive");
        }
        let _ = fs::remove_file(&pid_file);
        let _ = fs::remove_file(&child_file);
    }
}
