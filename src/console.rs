//! Thread-safe, line/block-atomic console output for DFL.
//!
//! Standard terminal colors are enabled on an interactive stdout unless
//! `NO_COLOR` is set or `TERM=dumb`. Unicode markers and the activity spinner
//! require an interactive terminal with `TERM` not `dumb` (they are not
//! affected by `NO_COLOR`). Piped output and JSONL mode use plain ASCII text
//! without escape sequences.

use std::cell::Cell;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static STDERR_LOCK: Mutex<()> = Mutex::new(());

static NEXT_ACTIVITY: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static INDENT: Cell<usize> = const { Cell::new(0) };
}

struct Activity {
    id: u64,
    step: usize,
    agent: String,
    started: Instant,
}

struct StdoutState {
    activities: Vec<Activity>,
    status_visible: bool,
    ticker_started: bool,
}

static STDOUT_STATE: Mutex<StdoutState> = Mutex::new(StdoutState {
    activities: Vec::new(),
    status_visible: false,
    ticker_started: false,
});

fn lock(mutex: &Mutex<()>) -> MutexGuard<'_, ()> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_stdout_state() -> MutexGuard<'static, StdoutState> {
    STDOUT_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn stdout_tty() -> bool {
    static TTY: OnceLock<bool> = OnceLock::new();
    *TTY.get_or_init(|| io::stdout().is_terminal())
}

fn stderr_tty() -> bool {
    static TTY: OnceLock<bool> = OnceLock::new();
    *TTY.get_or_init(|| io::stderr().is_terminal())
}

fn decorations_for(tty: bool, term: Option<&str>) -> bool {
    tty && term != Some("dumb")
}

fn color_for(tty: bool, term: Option<&str>, no_color: bool) -> bool {
    decorations_for(tty, term) && !no_color
}

fn term_value() -> Option<String> {
    env::var("TERM").ok()
}

fn no_color_set() -> bool {
    env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

/// Whether decorative Unicode markers and the spinner may be used on stdout.
pub fn decorations_enabled() -> bool {
    let term = term_value();
    decorations_for(stdout_tty(), term.as_deref())
}

/// Whether the activity spinner may be drawn on stdout.
pub fn spinner_enabled() -> bool {
    decorations_enabled()
}

fn color_out() -> bool {
    let term = term_value();
    color_for(stdout_tty(), term.as_deref(), no_color_set())
}

fn color_err() -> bool {
    let term = term_value();
    color_for(stderr_tty(), term.as_deref(), no_color_set())
}

fn paint(enabled: bool, code: &str, text: &str) -> String {
    if enabled {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(text: &str) -> String {
    paint(color_out(), "1", text)
}

pub fn dim(text: &str) -> String {
    paint(color_out(), "2", text)
}

pub fn cyan(text: &str) -> String {
    paint(color_out(), "36", text)
}

pub fn green(text: &str) -> String {
    paint(color_out(), "32", text)
}

pub fn red(text: &str) -> String {
    paint(color_out(), "31", text)
}

pub fn yellow(text: &str) -> String {
    paint(color_out(), "33", text)
}

pub fn bold_cyan(text: &str) -> String {
    paint(color_out(), "1;36", text)
}

pub fn bold_green(text: &str) -> String {
    paint(color_out(), "1;32", text)
}

pub fn bold_red(text: &str) -> String {
    paint(color_out(), "1;31", text)
}

pub fn bold_yellow(text: &str) -> String {
    paint(color_out(), "1;33", text)
}

/// Formats a `warning:` prefix for stderr diagnostics.
pub fn warning_prefix() -> String {
    paint(color_err(), "1;33", "warning")
}

/// Formats an `error:` prefix for stderr diagnostics.
pub fn error_prefix() -> String {
    paint(color_err(), "1;31", "error")
}

/// Returns a styled stderr line for a diagnostic message.
pub fn stderr_error_line(message: &str) -> String {
    format!("{}: {message}", error_prefix())
}

/// Returns a styled stderr line for a warning message.
pub fn stderr_warning_line(message: &str) -> String {
    format!("{}: {message}", warning_prefix())
}

/// Styled stderr text for echoed tool/child diagnostics.
pub fn stderr_warn(text: &str) -> String {
    paint(color_err(), "33", text)
}

/// Styled stderr text for muted echoed diagnostics.
pub fn stderr_dim(text: &str) -> String {
    paint(color_err(), "2", text)
}

/// Styled stderr text for error diagnostics.
pub fn stderr_red(text: &str) -> String {
    paint(color_err(), "31", text)
}

pub fn marker_step_start() -> &'static str {
    if decorations_enabled() {
        "▶"
    } else {
        ">"
    }
}

pub fn marker_tool(ok: bool) -> &'static str {
    match (decorations_enabled(), ok) {
        (true, true) => "▸",
        (true, false) => "✗",
        (false, true) => ">",
        (false, false) => "x",
    }
}

pub fn marker_ok() -> &'static str {
    if decorations_enabled() {
        "✓"
    } else {
        "ok"
    }
}

pub fn marker_failed() -> &'static str {
    if decorations_enabled() {
        "✗"
    } else {
        "failed"
    }
}

pub fn marker_interrupted() -> &'static str {
    if decorations_enabled() {
        "!"
    } else {
        "interrupted"
    }
}

pub fn marker_until() -> &'static str {
    if decorations_enabled() {
        "↻"
    } else {
        "~"
    }
}

pub fn marker_run_file() -> &'static str {
    if decorations_enabled() {
        "↪"
    } else {
        "->"
    }
}

pub fn marker_log() -> &'static str {
    if decorations_enabled() {
        "◆"
    } else {
        "*"
    }
}

pub fn ellipsis() -> &'static str {
    if decorations_enabled() {
        "…"
    } else {
        "..."
    }
}

/// Returns the current visual indentation prefix (two spaces per level).
pub fn line_indent() -> String {
    "  ".repeat(current_indent())
}

/// Returns the current visual nesting level for the calling thread.
pub fn current_indent() -> usize {
    INDENT.with(Cell::get)
}

/// Sets the visual nesting level for the calling thread until the guard drops.
pub fn set_indent(level: usize) -> IndentGuard {
    let previous = INDENT.with(|cell| cell.replace(level));
    IndentGuard { previous }
}

pub struct IndentGuard {
    previous: usize,
}

impl Drop for IndentGuard {
    fn drop(&mut self) {
        INDENT.with(|cell| cell.set(self.previous));
    }
}

/// Registers a running agent activity. The returned guard removes it on drop.
pub fn start_activity(step: usize, agent: &str) -> ActivityGuard {
    let id = NEXT_ACTIVITY.fetch_add(1, Ordering::Relaxed);
    let mut state = lock_stdout_state();
    state.activities.push(Activity {
        id,
        step,
        agent: agent.to_string(),
        started: Instant::now(),
    });
    if spinner_enabled() {
        ensure_ticker(&mut state);
        draw_status(&mut state);
    }
    ActivityGuard { id }
}

/// Number of currently running agent activities.
pub fn active_count() -> usize {
    lock_stdout_state().activities.len()
}

pub struct ActivityGuard {
    id: u64,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        let mut state = lock_stdout_state();
        state.activities.retain(|activity| activity.id != self.id);
        if state.activities.is_empty() {
            clear_status(&mut state);
        } else if spinner_enabled() {
            draw_status(&mut state);
        }
    }
}

fn ensure_ticker(state: &mut StdoutState) {
    if state.ticker_started {
        return;
    }
    state.ticker_started = true;
    let _ = thread::Builder::new()
        .name("dfl-spinner".to_string())
        .spawn(|| loop {
            thread::sleep(Duration::from_millis(100));
            let mut state = lock_stdout_state();
            if spinner_enabled() && !state.activities.is_empty() {
                draw_status(&mut state);
            }
        });
}

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn format_elapsed_short(elapsed: Duration) -> String {
    if elapsed.as_secs() < 60 {
        format!("{}s", elapsed.as_secs())
    } else {
        format_duration(elapsed)
    }
}

fn render_status(state: &StdoutState) -> String {
    let elapsed = state
        .activities
        .first()
        .map(|activity| activity.started.elapsed())
        .unwrap_or_default();
    let frame = SPINNER_FRAMES[(elapsed.as_millis() / 100) as usize % SPINNER_FRAMES.len()];
    let frame = cyan(frame);
    if state.activities.len() == 1 {
        let activity = &state.activities[0];
        format!(
            "{frame} {} {}  {}  {}",
            dim("step"),
            bold(&activity.step.to_string()),
            cyan(&activity.agent),
            format_elapsed_short(activity.started.elapsed())
        )
    } else {
        let parts: Vec<String> = state
            .activities
            .iter()
            .map(|activity| {
                format!(
                    "{} {}  {}",
                    dim(&activity.step.to_string()),
                    cyan(&activity.agent),
                    format_elapsed_short(activity.started.elapsed())
                )
            })
            .collect();
        format!("{frame} {}", parts.join(&dim(" · ")))
    }
}

fn write_stdout_raw(bytes: &[u8]) {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let _ = handle.write_all(bytes);
    let _ = handle.flush();
}

fn clear_status(state: &mut StdoutState) {
    if state.status_visible {
        write_stdout_raw(b"\r\x1b[K");
        state.status_visible = false;
    }
}

fn draw_status(state: &mut StdoutState) {
    if state.activities.is_empty() || !spinner_enabled() {
        clear_status(state);
        return;
    }
    let line = render_status(state);
    write_stdout_raw(format!("\r\x1b[K{line}").as_bytes());
    state.status_visible = true;
}

pub fn stdout_line(line: &str) {
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    write_stdout(out.as_bytes());
}

pub fn stdout_block(block: &str) {
    let mut out = String::with_capacity(block.len() + 1);
    out.push_str(block);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    write_stdout(out.as_bytes());
}

/// Writes one NDJSON line (the caller provides a serialized single-line JSON
/// object without a trailing newline) atomically under the stdout lock.
pub(crate) fn stdout_jsonl(line: &str) {
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    write_stdout(out.as_bytes());
}

fn write_stdout(bytes: &[u8]) {
    let mut state = lock_stdout_state();
    clear_status(&mut state);
    write_stdout_raw(bytes);
    draw_status(&mut state);
}

pub fn stderr_line(line: &str) {
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    let mut state = lock_stdout_state();
    clear_status(&mut state);
    {
        let _guard = lock(&STDERR_LOCK);
        let stderr = io::stderr();
        let mut handle = stderr.lock();
        let _ = handle.write_all(out.as_bytes());
        let _ = handle.flush();
    }
    draw_status(&mut state);
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{:.3}s", duration.as_secs_f64())
    } else if seconds < 3600 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}h{:02}m{:02}s",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        )
    }
}

pub fn format_count(value: u64) -> String {
    if value >= 1_000_000 {
        trim_fraction(value as f64 / 1_000_000.0, 2, "M")
    } else if value >= 100_000 {
        format!("{}k", (value as f64 / 1_000.0).round() as u64)
    } else if value >= 1_000 {
        trim_fraction(value as f64 / 1_000.0, 1, "k")
    } else {
        value.to_string()
    }
}

fn trim_fraction(value: f64, decimals: usize, suffix: &str) -> String {
    let text = format!("{value:.decimals$}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}{suffix}")
}

pub fn format_cost(cost: f64) -> String {
    if cost >= 1.0 {
        format!("${:.2}", cost)
    } else if cost >= 0.01 {
        format!("${:.3}", cost)
    } else if cost > 0.0 {
        format!("${:.4}", cost)
    } else {
        "$0".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_and_counts() {
        assert_eq!(format_duration(Duration::from_millis(12_345)), "12.345s");
        assert_eq!(format_duration(Duration::from_secs(2169)), "36m09s");
        assert_eq!(format_duration(Duration::from_secs(3723)), "1h02m03s");
        assert_eq!(format_count(300), "300");
        assert_eq!(format_count(1000), "1k");
        assert_eq!(format_count(1500), "1.5k");
        assert_eq!(format_count(127_554), "128k");
        assert_eq!(format_count(6_936_586), "6.94M");
        assert_eq!(format_cost(1.0477), "$1.05");
        assert_eq!(format_cost(0.0123), "$0.012");
        assert_eq!(format_cost(0.0), "$0");
    }

    #[test]
    fn decoration_and_color_gating() {
        assert!(decorations_for(true, Some("xterm-256color")));
        assert!(!decorations_for(false, Some("xterm-256color")));
        assert!(!decorations_for(true, Some("dumb")));
        assert!(decorations_for(true, None));
        assert!(color_for(true, Some("xterm"), false));
        assert!(!color_for(true, Some("xterm"), true));
        assert!(!color_for(true, Some("dumb"), false));
        assert!(!color_for(false, Some("xterm"), false));
    }

    #[test]
    fn paint_uses_standard_sgr_codes_only() {
        assert_eq!(paint(true, "36", "x"), "\x1b[36mx\x1b[0m");
        assert_eq!(paint(true, "1;31", "x"), "\x1b[1;31mx\x1b[0m");
        assert_eq!(paint(false, "36", "x"), "x");
    }
}
