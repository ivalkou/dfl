//! Process interruption handling and child process supervision.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Installs handlers for SIGINT and SIGTERM that request cooperative cancellation.
pub fn install() {
    #[cfg(unix)]
    {
        unsafe {
            imp::signal(imp::SIGINT, handle_signal);
            imp::signal(imp::SIGTERM, handle_signal);
        }
    }
}

/// Returns true after SIGINT or SIGTERM was received.
pub fn is_cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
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

    /// Forwards a pending cancellation to the child process group with a grace period.
    pub fn poll(&mut self, pid: u32) {
        if !is_cancelled() {
            return;
        }
        match self.signalled_at {
            None => {
                terminate_process_group(pid, false);
                self.signalled_at = Some(Instant::now());
            }
            Some(at) if !self.forced && at.elapsed() >= Duration::from_secs(2) => {
                terminate_process_group(pid, true);
                self.forced = true;
            }
            Some(_) => {}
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
extern "C" fn handle_signal(_signal: i32) {
    CANCELLED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
mod imp {
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
    pub const SIGKILL: i32 = 9;
    pub const LOCK_EX: i32 = 2;
    pub const LOCK_NB: i32 = 4;

    extern "C" {
        pub fn signal(signal: i32, handler: extern "C" fn(i32)) -> usize;
        pub fn kill(pid: i32, signal: i32) -> i32;
        pub fn flock(fd: i32, operation: i32) -> i32;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn process_alive_checks_current_pid() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(u32::MAX));
    }
}
