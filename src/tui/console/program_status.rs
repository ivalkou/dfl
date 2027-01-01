//! One OSC 7501 record per foreground workflow, never per adapter or step.
use crate::tui::console;
use dfl::journal::JournalSetup;
use std::sync::Mutex;

#[derive(Default)]
struct Status {
    workflow: String,
    last: String,
    last_gate: String,
    working_title: Option<String>,
    expanded: bool,
    orca: bool,
    notifications: String,
    bell: bool,
}

static CURRENT: Mutex<Option<Status>> = Mutex::new(None);

fn nested(has: impl Fn(&str) -> bool, custom: Option<&str>) -> bool {
    has("ORCA_PI_STATUS_OWNED")
        || has("CODEX_THREAD_ID")
        || has("CLAUDECODE")
        || has("ORCA_STRUCTURED_SESSION")
        || has("DFL_RUN_ID")
        || match custom {
            Some(id) => id != "dfl",
            None => has("ORCA_AGENT_LAUNCH") || has("ORCA_AGENT_LAUNCH_TOKEN"),
        }
}

fn in_orca() -> bool {
    std::env::var_os("ORCA_PANE_KEY").is_some_and(|key| !key.is_empty())
}

fn parent_agent() -> bool {
    nested(
        |key| std::env::var_os(key).is_some_and(|s| !s.is_empty()),
        std::env::var("ORCA_CUSTOM_CLI_AGENT_ID").ok().as_deref(),
    )
}

// The ordinary run, dashboard and gate title guards must not overwrite the
// status title or an enclosing agent's title.
pub fn owns_or_preserves_title() -> bool {
    in_orca() && (parent_agent() || CURRENT.lock().unwrap().is_some())
}

fn open(workflow: &str, setup: &JournalSetup, state: &str, label: &str, gate: Option<&str>) {
    if parent_agent() {
        return;
    }
    let mut current = CURRENT.lock().unwrap();
    let orca = in_orca();
    if orca && current.is_none() {
        // Save the window title before the first update, not on gate refresh.
        console::write_stdout_raw(b"\x1b[22;2t");
    }
    let status = current.get_or_insert_with(Status::default);
    status.orca = orca;
    status.bell = setup.bell;
    status.notifications.clone_from(&setup.notifications);
    workflow.clone_into(&mut status.workflow);
    let repeated = gate.is_some_and(|id| id == status.last_gate);
    if let Some(id) = gate {
        id.clone_into(&mut status.last_gate);
    }
    status.publish(state, label, repeated);
}

pub fn start(workflow: &str, setup: &JournalSetup) {
    open(workflow, setup, "working", "Running", None);
}

pub fn close() {
    if CURRENT.lock().unwrap().take().is_some_and(|s| s.orca) {
        console::write_stdout_raw(b"\x1b[23;2t");
    }
}

// Orca infers cancellation from a lone ESC for generic agents. Like Pi,
// request Kitty key disambiguation so navigation sends CSI 27 u instead.
// Scope it to the running screen: the keyboard stack is per screen.
pub struct RunningKeys(bool);

pub fn running_keys() -> RunningKeys {
    let enabled = CURRENT.lock().unwrap().as_ref().is_some_and(|s| s.orca);
    if enabled {
        console::write_stdout_raw(b"\x1b[>1u");
    }
    RunningKeys(enabled)
}

impl Drop for RunningKeys {
    fn drop(&mut self) {
        if self.0 {
            console::write_stdout_raw(b"\x1b[<u");
        }
    }
}

// Orca may still see a plain Esc and infer cancellation if the status
// stays unchanged for 500 ms. It deduplicates identical OSC reports, so
// alternate two descriptions of the same activity without changing OSC 2.
pub fn navigation_escape() {
    let mut current = CURRENT.lock().unwrap();
    let Some(status) = current.as_mut() else {
        return;
    };
    let Some(title) = &status.working_title else {
        return;
    };
    status.expanded = !status.expanded;
    let prefix = if status.expanded { "Running: " } else { "" };
    console::write_stdout_raw(report("working", &format!("{prefix}{title}")).as_bytes());
}

pub fn activity(label: &str) {
    update("working", label);
}

pub fn blocked(workflow: &str, setup: &JournalSetup, question: bool, request: &str) {
    if question {
        open(
            workflow,
            setup,
            "blocked:kind=question",
            "Input required",
            Some(request),
        );
    } else {
        open(
            workflow,
            setup,
            "blocked:kind=permission",
            "Approval required",
            Some(request),
        );
    }
}

pub fn finish(state: &str) {
    match state {
        "done" => update("done", "Completed"),
        "idle" => update("idle", "Interrupted"),
        "waiting" => update("idle", "Suspended"),
        "rejected" => update("idle", "Rejected"),
        _ => update("error", "Failed"),
    }
}

fn update(state: &str, label: &str) {
    if let Some(status) = CURRENT.lock().unwrap().as_mut() {
        status.publish(state, label, false);
    }
}

impl Status {
    fn publish(&mut self, state: &str, label: &str, repeated: bool) {
        let key = if self.orca {
            let title = activity_title(&self.workflow, label);
            self.working_title = (state == "working").then(|| title.clone());
            packet(state, &title)
        } else {
            state.to_owned()
        };
        if self.last == key {
            return;
        }
        if self.orca {
            self.expanded = false;
            console::write_stdout_raw(key.as_bytes());
        }
        self.last = key;
        if matches!(state, "done" | "error") || (!repeated && state.starts_with("blocked:")) {
            super::notifications::send(
                &self.notifications,
                self.bell,
                self.orca,
                &self.workflow,
                label,
            );
        }
    }
}

fn activity_title(workflow: &str, label: &str) -> String {
    console::sanitize_title(&format!("DFL · {workflow} · {label}"))
}

fn report(state: &str, message: &str) -> String {
    let msg = base64(message.as_bytes());
    format!("\x1b]7501;state={state}:app=dfl:msg={msg}\x1b\\")
}

fn packet(state: &str, title: &str) -> String {
    format!("{}\x1b]2;{title}\x1b\\", report(state, title))
}

// OSC 7501 encodes UTF-8 message bytes as standard base64.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut word = [0; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(word);
        for i in 0..4 {
            out.push(if i > chunk.len() {
                '='
            } else {
                ALPHABET[((bits >> (18 - i * 6)) & 63) as usize] as char
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_custom_dfl_own_the_pane_but_nested_agents_do_not() {
        assert!(!nested(|k| k == "ORCA_AGENT_PANE", None));
        assert!(!nested(|k| k == "ORCA_AGENT_LAUNCH", Some("dfl")));
        assert!(nested(|_| false, Some("other")));
        for key in [
            "ORCA_AGENT_LAUNCH",
            "ORCA_PI_STATUS_OWNED",
            "CODEX_THREAD_ID",
            "DFL_RUN_ID",
        ] {
            assert!(nested(|k| k == key, None));
        }
    }

    #[test]
    fn protocol_uses_one_root_and_safe_bounded_text() {
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        let packet = packet(
            "blocked:kind=permission",
            &activity_title("fix\x07", &format!("\x1b]2;bad{}", "😃".repeat(500))),
        );
        assert!(packet.starts_with("\x1b]7501;state=blocked:kind=permission:app=dfl:msg="));
        assert_eq!(packet.matches('\x1b').count(), 4);
        assert!(!packet.contains('\x07'));
        assert!(packet.len() < 2048);
    }
}
