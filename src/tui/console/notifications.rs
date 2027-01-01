//! Best-effort desktop alerts. Only public workflow names and fixed event labels.
use std::env;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) fn send(mode: &str, bell: bool, orca: bool, workflow: &str, event: &str) {
    let ci =
        env::var("CI").is_ok_and(|s| !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false"));
    if ci || (orca && mode == "auto") {
        return;
    }
    let title = format!("DFL · {workflow}");
    if bell {
        super::write_stdout_raw(b"\x07");
    }
    let terminal = match mode {
        "auto" => !native(&title, event),
        "native" => {
            native(&title, event);
            false
        }
        "terminal" => true,
        _ => false,
    };
    if terminal {
        let program = env::var("TERM_PROGRAM").unwrap_or_default();
        let term = env::var("TERM").unwrap_or_default();
        if let Some(message) = terminal_message(&program, &term, &title, event) {
            super::write_stdout_raw(message.as_bytes());
        }
    }
}

fn terminal_message(program: &str, term: &str, title: &str, event: &str) -> Option<String> {
    // Do not send unsupported passthrough sequences through multiplexers.
    if term.starts_with("screen") || term.starts_with("tmux") {
        return None;
    }
    let title = title.replace([';', '\\'], " ");
    if program == "WezTerm" || term == "rxvt-unicode" || term == "rxvt-unicode-256color" {
        Some(format!("\x1b]777;notify;{title};{event}\x1b\\"))
    } else if matches!(program, "iTerm.app" | "ghostty")
        || matches!(term, "xterm-ghostty" | "xterm-kitty")
    {
        Some(format!("\x1b]9;{title}: {event}\x1b\\"))
    } else {
        None
    }
}

fn native(title: &str, event: &str) -> bool {
    if ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|k| env::var_os(k).is_some())
    {
        return false;
    }
    let mut cmd = match env::consts::OS {
        "macos" => {
            let mut cmd = Command::new("/usr/bin/osascript");
            // Never interpolate a filename into AppleScript source.
            cmd.args(["-e", "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run", title, event]);
            cmd
        }
        "linux" => {
            let mut cmd = Command::new("notify-send");
            cmd.args(["--app-name=DFL", "--", title, event]);
            cmd
        }
        _ => return false,
    };
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    // A missing or unresponsive desktop service must not hang the dashboard.
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < Duration::from_millis(750) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_terminals_only_and_no_extra_fields() {
        let message = |program, term| terminal_message(program, term, "DFL · a;b", "Failed");
        assert_eq!(
            message("WezTerm", "xterm").unwrap(),
            "\x1b]777;notify;DFL · a b;Failed\x1b\\"
        );
        assert_eq!(
            message("iTerm.app", "xterm").unwrap(),
            "\x1b]9;DFL · a b: Failed\x1b\\"
        );
        assert!(message("ghostty", "tmux-256color").is_none());
        assert!(message("", "xterm-256color").is_none());
    }
}
