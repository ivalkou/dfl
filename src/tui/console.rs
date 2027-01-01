//! Thread-safe, line/block-atomic console output for DFL.
//!
//! Standard terminal colors are enabled on an interactive stdout unless
//! `NO_COLOR` is set or `TERM=dumb`. Unicode markers and the activity spinner
//! require an interactive terminal with `TERM` not `dumb` (they are not
//! affected by `NO_COLOR`). Piped output and JSONL mode use plain ASCII text
//! without escape sequences. Real text-mode runs on an interactive terminal
//! also maintain an OSC 2 terminal title that is cleared on completion.

mod live;
mod notifications;
pub(crate) mod program_status;
pub use dfl::backend::StatusUsage;
use dfl::backend::{Backend, TrackOutcome};
use dfl::style::fit_diagnostic;
#[allow(unused_imports)]
pub use dfl::style::{
    bold, bold_cyan, bold_green, bold_red, bold_yellow, compact_run_error, current_indent, cyan,
    decorations_enabled, dim, ellipsis, error_prefix, final_response_block, fit_output_line, green,
    line_indent, magenta, marker_failed, marker_interrupted, marker_log, marker_ok, marker_return,
    marker_run_file, marker_step_start, marker_tool_active, marker_tool_error, marker_tool_ok,
    marker_until, pane_markdown as live_markdown, red, return_block, saved_output_block, selected,
    set_indent, set_verbose, stderr_bold, stderr_bold_cyan, stderr_colors_enabled, stderr_cyan,
    stderr_dim, stderr_error_line, stderr_red, stderr_warn, stderr_warning_line, stderr_yellow,
    terminal_size_for_fd, warning_prefix, yellow, IndentGuard, ReportBlock,
};
#[allow(unused_imports)]
pub use dfl::style::{
    compact_stderr, diagnostic_text, fit_output_lines, output_wrap_width, parallel_label,
    stdout_tty, terminal_width, VERBOSE,
};
#[cfg(test)]
pub use dfl::text::error_excerpt;
pub use dfl::text::omitted_lines;
use dfl::text::wrap_output_block;
pub use dfl::text::{
    agent_label, char_width, format_cost, format_count, format_duration, truncate_visible,
    visible_width, wrap_visible_line, wrap_visible_words,
};
pub use live::*;
use std::any::Any;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

// Each double-space separator is a safe break between complete shortcuts.
pub(super) fn shortcut_rows(text: &str, width: usize, rows: usize) -> Vec<String> {
    if rows == 0 || width == 0 {
        return vec![];
    }
    let pack = |gap: &str, compact: bool, keys_only: bool| {
        let mut lines = Vec::new();
        let mut line = String::new();
        let mut used = 0;
        for hint in text.split("  ") {
            let item = if keys_only {
                hint.split_once(' ').map_or(hint, |(key, _)| key)
            } else if compact {
                match hint {
                    "[Enter] details" => "[Enter] info",
                    "[Ctrl+C] interrupt" => "[Ctrl+C] stop",
                    "[↑] edit parameters" => "[↑] edit",
                    "[Backspace] delete" => "[Backspace] del",
                    _ => hint,
                }
            } else {
                hint
            };
            let size = visible_width(item);
            if size > width {
                if keys_only {
                    continue;
                }
                return None;
            }
            if used > 0 && used + gap.len() + size > width {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.push_str(gap);
                used += gap.len();
            }
            line.push_str(item);
            used += size;
        }
        if !line.is_empty() {
            lines.push(line);
        }
        Some(lines)
    };
    for (gap, compact) in [("  ", false), (" ", false), (" ", true)] {
        if let Some(lines) = pack(gap, compact, false).filter(|lines| lines.len() <= rows) {
            if gap == "  " && lines.len() > 1 {
                if let Some(tighter) =
                    pack(" ", false, false).filter(|other| other.len() < lines.len())
                {
                    return tighter;
                }
            }
            return lines;
        }
    }
    pack(" ", false, true)
        .unwrap_or_default()
        .into_iter()
        .take(rows)
        .collect()
}

static STDERR_LOCK: Mutex<()> = Mutex::new(());

static NEXT_ACTIVITY: AtomicU64 = AtomicU64::new(1);
static NEXT_TITLE_RUN: AtomicU64 = AtomicU64::new(1);

const TITLE_MAX_CHARS: usize = 120;
const TITLE_OSC_PREFIX: &str = "\x1b]2;";
const TITLE_OSC_SUFFIX: &str = "\x1b\\";

#[derive(Clone)]
struct Activity {
    id: u64,
    step: usize,
    agent: String,
    profile: Option<String>,
    model: Option<String>,
    started: Instant,
}

struct StatusFooter {
    workspace: String,
    branch: Option<String>,
    started: Instant,
    usage: StatusUsage,
}

struct ActiveToolLine {
    key: String,
    lines: Vec<String>,
}

struct StdoutState {
    activities: Vec<Activity>,
    active_tools: Vec<ActiveToolLine>,
    status_lines: usize,
    cursor_hidden: bool,
    footer: Option<StatusFooter>,
    ticker_started: bool,
    title_run_id: Option<u64>,
}

static STDOUT_STATE: Mutex<StdoutState> = Mutex::new(StdoutState {
    activities: Vec::new(),
    active_tools: Vec::new(),
    status_lines: 0,
    cursor_hidden: false,
    footer: None,
    ticker_started: false,
    title_run_id: None,
});

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_stdout_state() -> MutexGuard<'static, StdoutState> {
    STDOUT_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the activity spinner may be drawn on stdout.
pub fn spinner_enabled() -> bool {
    !live_active() && !VERBOSE.load(Ordering::Relaxed) && decorations_enabled()
}

/// Whether transient live tool previews may be redrawn on stdout.
pub fn live_output_enabled() -> bool {
    !VERBOSE.load(Ordering::Relaxed) && decorations_enabled()
}

pub(crate) fn echo_step_stderr(
    path: &std::path::Path,
    prefix: &str,
    verbose: bool,
    text_mode: bool,
) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let compact = text_mode && !verbose && compact_stderr();
    let lines: Vec<_> = content.lines().collect();
    let start = if verbose {
        0
    } else {
        lines.len().saturating_sub(5)
    };
    for line in &lines[start..] {
        if compact {
            stderr_line(&fit_diagnostic(&format!(
                "{prefix}{}",
                diagnostic_text(line)
            )));
        } else {
            stderr_line(&format!("{prefix}{line}"));
        }
    }
    if compact && start > 0 {
        stderr_line(&fit_diagnostic(&stderr_dim(&format!(
            "    {}",
            omitted_lines(start)
        ))));
    }
}

/// Registers a running agent activity. The returned guard removes it on drop.
pub fn start_activity(
    step: usize,
    agent: &str,
    profile: Option<&str>,
    model: Option<&str>,
) -> ActivityGuard {
    live_agent(step, agent, profile.or(model));
    register_activity(step, agent, profile, model)
}

pub(crate) fn register_activity(
    step: usize,
    agent: &str,
    profile: Option<&str>,
    model: Option<&str>,
) -> ActivityGuard {
    let id = NEXT_ACTIVITY.fetch_add(1, Ordering::Relaxed);
    let mut state = lock_stdout_state();
    state.activities.push(Activity {
        id,
        step,
        agent: agent.to_string(),
        profile: profile.map(live::plain).filter(|s| !s.is_empty()),
        model: model.map(live::plain).filter(|s| !s.is_empty()),
        started: Instant::now(),
    });
    publish_activity(&state.activities);
    if spinner_enabled() {
        ensure_ticker(&mut state);
        draw_status(&mut state);
    }
    ActivityGuard { id }
}

// Keep updates ordered under the activity lock. Only step labels are public;
// live progress text may contain prompts, commands, paths or model output.
fn activity_label(activities: &[Activity]) -> std::borrow::Cow<'_, str> {
    match activities {
        [] => "Running".into(),
        [one] => one.agent.as_str().into(),
        many => format!("{} active steps", many.len()).into(),
    }
}

fn publish_activity(activities: &[Activity]) {
    program_status::activity(&activity_label(activities));
}

/// Number of currently running agent activities.
pub fn active_count() -> usize {
    lock_stdout_state().activities.len()
}

/// Sets the persistent footer drawn below the spinner status line.
pub fn set_status_footer(
    workspace: String,
    branch: Option<String>,
    started: Instant,
    usage: StatusUsage,
) {
    let mut state = lock_stdout_state();
    state.footer = Some(StatusFooter {
        workspace,
        branch,
        started,
        usage,
    });
    if state.activities.is_empty() {
        clear_status(&mut state);
    } else {
        draw_status(&mut state);
    }
}

/// Updates the live usage shown in the status footer.
pub fn set_status_usage(usage: StatusUsage) {
    let mut state = lock_stdout_state();
    if let Some(footer) = state.footer.as_mut() {
        footer.usage = usage;
    }
    if state.activities.is_empty() {
        clear_status(&mut state);
    } else {
        draw_status(&mut state);
    }
}

/// Clears the persistent status footer.
pub fn clear_status_footer() {
    let mut state = lock_stdout_state();
    state.footer = None;
    if state.activities.is_empty() {
        clear_status(&mut state);
    } else {
        draw_status(&mut state);
    }
}

pub struct ActivityGuard {
    id: u64,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        let mut state = lock_stdout_state();
        state.activities.retain(|activity| activity.id != self.id);
        publish_activity(&state.activities);
        if state.activities.is_empty() {
            clear_status(&mut state);
        } else if spinner_enabled() {
            draw_status(&mut state);
        }
    }
}

fn wrap_tool_block(block: &str) -> Vec<String> {
    let mut lines: Vec<String> = block.split('\n').map(str::to_string).collect();
    if lines.is_empty() {
        lines.push(String::new());
    }
    if VERBOSE.load(Ordering::Relaxed) || !stdout_tty() {
        return lines;
    }
    let Some(width) = terminal_width(1) else {
        return lines;
    };
    let width = width.max(1);
    let mut wrapped = Vec::new();
    for line in lines {
        wrapped.extend(wrap_visible_line(&line, width));
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }
    wrapped
}

fn active_line_count(state: &StdoutState) -> usize {
    state.active_tools.iter().map(|tool| tool.lines.len()).sum()
}

fn erase_active_lines(state: &mut StdoutState) {
    let count = active_line_count(state);
    if count == 0 {
        return;
    }
    let mut sequence = String::new();
    for _ in 0..count {
        sequence.push_str("\x1b[1A\r\x1b[K");
    }
    write_stdout_raw(sequence.as_bytes());
}

fn write_lines_raw(lines: &[String]) {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    if !out.is_empty() {
        write_stdout_raw(out.as_bytes());
    }
}

fn rewrite_active_lines_raw(state: &StdoutState) {
    let mut out = String::new();
    for tool in &state.active_tools {
        for line in &tool.lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !out.is_empty() {
        write_stdout_raw(out.as_bytes());
    }
}

/// Prints an active tool line to stdout and keeps it above the spinner status
/// area until the tool finishes.
pub fn begin_tool_line(key: &str, line: &str) {
    if live_active() {
        return live_tool(key, line, false);
    }
    let wrapped = wrap_tool_block(line);
    let mut state = lock_stdout_state();
    clear_status_area(&mut state);
    write_lines_raw(&wrapped);
    if let Some(existing) = state.active_tools.iter_mut().find(|tool| tool.key == key) {
        existing.lines = wrapped;
    } else {
        state.active_tools.push(ActiveToolLine {
            key: key.to_string(),
            lines: wrapped,
        });
    }
    draw_status(&mut state);
}

/// Replaces an active tool line with its final block (success line or error
/// text) and rewrites any remaining active tool lines above the status area.
pub fn finish_tool_line(key: &str, block: &str) {
    if live_active() {
        live_tool(key, block, true);
        return;
    }
    let final_lines = wrap_tool_block(block);
    let mut state = lock_stdout_state();
    clear_status_area(&mut state);
    if let Some(position) = state.active_tools.iter().position(|tool| tool.key == key) {
        erase_active_lines(&mut state);
        state.active_tools.remove(position);
        write_lines_raw(&final_lines);
        rewrite_active_lines_raw(&state);
    } else {
        write_lines_raw(&final_lines);
    }
    draw_status(&mut state);
}

/// Removes an active tool line without printing a final block.
pub fn discard_tool_line(key: &str) {
    if live_active() {
        return live_tool(key, "", true);
    }
    let mut state = lock_stdout_state();
    let Some(position) = state.active_tools.iter().position(|tool| tool.key == key) else {
        return;
    };
    clear_status_area(&mut state);
    erase_active_lines(&mut state);
    state.active_tools.remove(position);
    rewrite_active_lines_raw(&state);
    draw_status(&mut state);
}

pub fn title_enabled(text: bool) -> bool {
    dfl::style::title_enabled(text) && !program_status::owns_or_preserves_title()
}

fn title_part(text: &str, limit: usize) -> String {
    let mut result = String::new();
    let mut space = false;
    let mut remaining = limit;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            space = !result.is_empty();
            continue;
        }
        let needed = 1 + usize::from(space);
        if remaining < needed {
            if remaining == 0 {
                result.pop();
            }
            result.push('…');
            break;
        }
        if space {
            result.push(' ');
            space = false;
        }
        result.push(ch);
        remaining -= needed;
    }
    result
}

pub fn workflow_name(file: &std::path::Path) -> String {
    title_part(&file.file_stem().unwrap_or_default().to_string_lossy(), 35)
}

pub fn workflow_title(file: &std::path::Path) -> String {
    format!("dfl - {}", workflow_name(file))
}
pub(crate) fn sanitize_title(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(TITLE_MAX_CHARS)
        .collect()
}

fn encode_title_osc(title: &str) -> String {
    let sanitized = sanitize_title(title);
    format!("{TITLE_OSC_PREFIX}{sanitized}{TITLE_OSC_SUFFIX}")
}

fn write_title_sequence(bytes: &[u8]) {
    #[cfg(not(test))]
    write_stdout_raw(bytes);
    #[cfg(test)]
    let _ = bytes;
}

/// Starts maintaining the terminal title for a real run. The title is cleared
/// on drop; disabled guards are no-ops.
pub fn begin_run_title(enabled: bool, title: &str) -> RunTitleGuard {
    if !enabled {
        return RunTitleGuard { id: None };
    }
    let id = NEXT_TITLE_RUN.fetch_add(1, Ordering::Relaxed);
    let mut state = lock_stdout_state();
    state.title_run_id = Some(id);
    write_title_sequence(encode_title_osc(title).as_bytes());
    RunTitleGuard { id: Some(id) }
}

pub struct RunTitleGuard {
    id: Option<u64>,
}

impl Drop for RunTitleGuard {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let mut state = lock_stdout_state();
        if state.title_run_id != Some(id) {
            return;
        }
        state.title_run_id = None;
        write_title_sequence(b"\x1b]2;\x1b\\");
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

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(super) fn format_elapsed_short(elapsed: Duration) -> String {
    if elapsed.as_secs() < 60 {
        format!("{}s", elapsed.as_secs())
    } else {
        format_duration(elapsed)
    }
}

pub fn spinner_frame(elapsed: Duration) -> &'static str {
    SPINNER_FRAMES[(elapsed.as_millis() / 100) as usize % SPINNER_FRAMES.len()]
}

fn render_activity(activity: &Activity, parallel: bool, tools: Option<&str>) -> String {
    let mut line = if parallel {
        parallel_label(
            activity.step,
            &format!("{} {}", activity.step, activity.agent),
        )
    } else {
        format!(
            "{} {}  {}",
            dim("step"),
            bold(&activity.step.to_string()),
            cyan(&activity.agent),
        )
    };
    if let Some(tools) = tools {
        // Keep the tool next to its step when a long model is clipped on the right.
        line.push_str(tools);
        if activity.profile.is_some() || activity.model.is_some() {
            line.push_str("  ·");
        }
    }
    if let Some(profile) = &activity.profile {
        line.push_str(&format!("  {}", cyan(profile)));
    }
    if let Some(model) = &activity.model {
        line.push_str(&format!("  {}", dim(model)));
    }
    format!(
        "{} {line}",
        format_elapsed_short(activity.started.elapsed())
    )
}

fn render_spinner_line(state: &StdoutState) -> String {
    let elapsed = state
        .activities
        .first()
        .map(|activity| activity.started.elapsed())
        .unwrap_or_default();
    let frame = cyan(spinner_frame(elapsed));
    let parts: Vec<_> = state
        .activities
        .iter()
        .map(|activity| render_activity(activity, state.activities.len() > 1, None))
        .collect();
    format!("{frame} {}", parts.join(&dim(" · ")))
}

fn render_usage(usage: StatusUsage, width: usize) -> String {
    let mut cost = if usage.cost_reported {
        format_cost(usage.cost_total)
    } else {
        String::new()
    };
    if usage.total_tokens == 0 {
        return cost;
    }
    if !cost.is_empty() {
        cost.insert_str(0, "  ");
    }
    let total = format!("{} tok", format_count(usage.total_tokens));
    let detailed = format!(
        "{total} (in {}, out {}, cache {}){cost}",
        format_count(usage.input_tokens),
        format_count(usage.output_tokens),
        format_count(usage.cache_read_tokens),
    );
    if visible_width(&detailed) <= width {
        detailed
    } else {
        format!("{total}{cost}")
    }
}

fn render_footer_line(footer: &StatusFooter, width: usize) -> String {
    let separator = format!("  {}  ", dim("·"));
    let mut line = dim("[Ctrl+C] interrupt");
    let mut location = footer.workspace.clone();
    if let Some(branch) = footer.branch.as_deref().filter(|branch| !branch.is_empty()) {
        if !location.is_empty() {
            location.push_str("  ");
        }
        location.push_str(branch);
    }
    if !location.is_empty() {
        line.push_str(&separator);
        line.push_str(&location);
    }
    line.push_str(&separator);
    let elapsed = format_elapsed_short(footer.started.elapsed());
    line.push_str(&elapsed);
    let remaining = width.saturating_sub(visible_width(&line) + visible_width(&separator));
    let usage = render_usage(footer.usage, remaining);
    if !usage.is_empty() {
        if visible_width(&usage) <= remaining {
            line.push_str(&separator);
            line.push_str(&usage);
        } else {
            // Drop the location before clipping the total or reported cost.
            line = format!("{}  {elapsed}  {usage}", dim("[Ctrl+C] interrupt"));
            if visible_width(&line) > width {
                line = format!("{elapsed}  {usage}");
            }
        }
    }
    line
}

fn render_status_lines(state: &StdoutState) -> Vec<String> {
    let mut lines = vec![fit_output_line(&render_spinner_line(state))];
    if let Some(footer) = &state.footer {
        let width = terminal_width(1).unwrap_or(usize::MAX).saturating_sub(1);
        lines.push(fit_output_line(&render_footer_line(footer, width)));
    }
    lines
}

pub(crate) fn write_stdout_raw(bytes: &[u8]) {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let _ = handle.write_all(bytes);
    let _ = handle.flush();
}

fn clear_status_area(state: &mut StdoutState) {
    if state.status_lines == 0 {
        return;
    }
    let mut sequence = String::new();
    for index in 0..state.status_lines {
        if index > 0 {
            sequence.push_str("\x1b[1A");
        }
        sequence.push_str("\r\x1b[K");
    }
    write_stdout_raw(sequence.as_bytes());
    state.status_lines = 0;
}

fn show_cursor(state: &mut StdoutState) {
    if state.cursor_hidden {
        write_stdout_raw(b"\x1b[?25h");
        state.cursor_hidden = false;
    }
}

fn clear_status(state: &mut StdoutState) {
    clear_status_area(state);
    show_cursor(state);
}

fn draw_status(state: &mut StdoutState) {
    if state.activities.is_empty() || !spinner_enabled() {
        clear_status(state);
        return;
    }
    clear_status_area(state);
    let lines = render_status_lines(state);
    let mut sequence = String::new();
    if !state.cursor_hidden {
        sequence.push_str("\x1b[?25l");
        state.cursor_hidden = true;
    }
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            sequence.push_str("\r\n");
        }
        sequence.push_str("\r\x1b[K");
        sequence.push_str(line);
    }
    write_stdout_raw(sequence.as_bytes());
    state.status_lines = lines.len();
}

pub fn stdout_line(line: &str) {
    let fitted = fit_output_lines(line);
    let mut out = String::with_capacity(fitted.len() + 1);
    out.push_str(&fitted);
    out.push('\n');
    write_stdout(out.as_bytes());
}

/// Writes one stdout line without terminal-width truncation.
pub fn stdout_unlimited_line(line: &str) {
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    write_stdout(out.as_bytes());
}

/// Writes a stdout block without terminal-width truncation.
pub fn stdout_unlimited_block(block: &str) {
    if live_active() {
        return live::defer(block, false);
    }
    let mut out = String::with_capacity(block.len() + 1);
    out.push_str(block);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    write_stdout(out.as_bytes());
}

pub fn stdout_block(block: &str) {
    let fitted = fit_output_lines(block);
    let mut out = String::with_capacity(fitted.len() + 1);
    out.push_str(&fitted);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    write_stdout(out.as_bytes());
}

/// Writes a stdout block, wrapping long lines to the terminal width for a TTY
/// instead of truncating them with an ellipsis. Non-TTY output and `--verbose`
/// keep the original lines unchanged.
pub fn stdout_wrapped_block(block: &str) {
    if VERBOSE.load(Ordering::Relaxed) || !stdout_tty() {
        stdout_block(block);
        return;
    }
    let Some(width) = terminal_width(1) else {
        stdout_block(block);
        return;
    };
    let wrapped = wrap_output_block(block, width.max(1));
    stdout_block(&wrapped);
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
    if live_active() {
        return;
    }
    let mut state = lock_stdout_state();
    clear_status_area(&mut state);
    let had_active = !state.active_tools.is_empty();
    if had_active {
        erase_active_lines(&mut state);
    }
    write_stdout_raw(bytes);
    if had_active {
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            write_stdout_raw(b"\n");
        }
        rewrite_active_lines_raw(&state);
    }
    draw_status(&mut state);
}

pub fn stderr_line(line: &str) {
    if live_active() && io::stderr().is_terminal() {
        return live::defer(line, true);
    }
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    let mut state = lock_stdout_state();
    clear_status_area(&mut state);
    {
        let _guard = lock(&STDERR_LOCK);
        let stderr = io::stderr();
        let mut handle = stderr.lock();
        let _ = handle.write_all(out.as_bytes());
        let _ = handle.flush();
    }
    draw_status(&mut state);
}

struct ConsoleBackend;

static CONSOLE_BACKEND: ConsoleBackend = ConsoleBackend;

/// Installs the terminal console as the process output and progress backend.
pub fn install_backend() {
    // The CLI installs its backend once at startup. Repeated installation is
    // harmless in tests and nested entry points, so keep the first backend.
    let _ = dfl::backend::install(&CONSOLE_BACKEND);
}

impl Backend for ConsoleBackend {
    fn stdout_jsonl(&self, line: &str) {
        stdout_jsonl(line);
    }

    fn stdout_line(&self, line: &str) {
        stdout_line(line);
    }

    fn stdout_block(&self, block: &str) {
        stdout_block(block);
    }

    fn stdout_wrapped_block(&self, block: &str) {
        stdout_wrapped_block(block);
    }

    fn stdout_unlimited_line(&self, line: &str) {
        stdout_unlimited_line(line);
    }

    fn stdout_unlimited_block(&self, block: &str) {
        stdout_unlimited_block(block);
    }

    fn stderr_line(&self, line: &str) {
        stderr_line(line);
    }

    fn echo_step_stderr(
        &self,
        path: &std::path::Path,
        prefix: &str,
        verbose: bool,
        text_mode: bool,
    ) {
        echo_step_stderr(path, prefix, verbose, text_mode);
    }

    fn active_count(&self) -> usize {
        active_count()
    }

    fn begin_tool_line(&self, key: &str, line: &str) {
        begin_tool_line(key, line);
    }

    fn finish_tool_line(&self, key: &str, block: &str) {
        finish_tool_line(key, block);
    }

    fn discard_tool_line(&self, key: &str) {
        discard_tool_line(key);
    }

    fn defer_block(&self, block: ReportBlock, stderr: bool) {
        live::defer_block(block, stderr);
    }

    fn live_active(&self) -> bool {
        live_active()
    }

    fn live_activity(&self, text: &str) {
        live_activity(text);
    }

    fn live_iteration(&self, iteration: u32, max: u32) {
        live_iteration(iteration, max);
    }

    fn live_answer(&self, text: Option<&str>) {
        live_answer(text);
    }

    fn live_failed(&self) {
        live_failed();
    }

    fn live_set_run_dir(&self, dir: &std::path::Path) {
        live_set_run_dir(dir);
    }

    fn live_agent_log(&self, path: &std::path::Path) {
        live_agent_log(path);
    }

    fn live_agent_step(&self) -> Option<usize> {
        live::live_agent_step()
    }

    fn defer(&self, text: &str, stderr: bool) {
        live::defer(text, stderr);
    }

    fn set_status_footer(
        &self,
        workspace: String,
        branch: Option<String>,
        started: Instant,
        usage: StatusUsage,
    ) {
        set_status_footer(workspace, branch, started, usage);
    }

    fn set_status_usage(&self, usage: StatusUsage) {
        set_status_usage(usage);
    }

    fn clear_status_footer(&self) {
        clear_status_footer();
    }

    fn start_activity(
        &self,
        step: usize,
        agent: &str,
        profile: Option<&str>,
        model: Option<&str>,
    ) -> Box<dyn Any> {
        Box::new(start_activity(step, agent, profile, model))
    }

    fn register_activity(&self, step: usize, agent: &str, model: Option<&str>) -> Box<dyn Any> {
        Box::new(register_activity(step, agent, None, model))
    }

    fn external(&self, line: &str) -> Box<dyn Any> {
        Box::new(live::external(line))
    }

    fn live_summary(&self, text: String, stats: String, resume_line: Option<String>) {
        live_summary(text, stats, resume_line);
    }

    fn live_output_enabled(&self) -> bool {
        live_output_enabled()
    }

    fn track_begin(&self, addr: &str) -> Box<dyn Any> {
        live::track_begin(addr)
    }

    fn track_end(&self, guard: Box<dyn Any>, outcome: TrackOutcome<'_>) {
        live::track_end(guard, outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfl::style::{color_for, decorations_for, final_response_block_with, title_enabled_for};
    use dfl::text::paint;

    pub(super) fn strip_sgr(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for escape_char in chars.by_ref() {
                    if ('@'..='~').contains(&escape_char) {
                        break;
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn short_elapsed_truncates_fractions_at_minute_and_hour_boundaries() {
        for (millis, expected) in [
            (999, "0s"),
            (43_750, "43s"),
            (59_999, "59s"),
            (60_000, "1m00s"),
            (3_599_999, "59m59s"),
            (3_600_000, "1h00m00s"),
            (90_123_999, "25h02m03s"),
        ] {
            assert_eq!(
                format_elapsed_short(Duration::from_millis(millis)),
                expected
            );
        }
    }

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
    fn error_previews_keep_context_and_count_nonempty_lines() {
        assert_eq!(
            error_excerpt("start\n\n ERROR[E01]\n  at x\nnoise", 2),
            (vec![" ERROR[E01]", "  at x"], 2)
        );
        assert_eq!(error_excerpt("a\nb\nc", 2), (vec!["b", "c"], 1));
        assert_eq!(error_excerpt("a\nb\nFatal", 2), (vec!["Fatal"], 2));
        assert_eq!(error_excerpt("one\ntwo", 2), (vec!["one", "two"], 0));
        assert_eq!(error_excerpt(" \n", 2), (vec![], 0));
    }

    #[test]
    fn truncates_visible_width_preserving_ansi() {
        assert_eq!(truncate_visible("short", 10, "…"), "short");
        assert_eq!(truncate_visible("abcdefghij", 5, "…"), "abcd…");
        let styled = "\x1b[36mabcdefghij\x1b[0m";
        let fitted = truncate_visible(styled, 5, "…");
        assert_eq!(visible_width(&fitted), 5);
        assert!(fitted.starts_with("\x1b[36m"));
        assert!(fitted.ends_with("…\x1b[0m"));
        assert_eq!(truncate_visible("abcdef", 1, "…"), "…");
        assert_eq!(truncate_visible("abcdef", 0, "…"), "");
        assert_eq!(visible_width("\x1b[1;36mabc\x1b[0m"), 3);
        assert_eq!(visible_width("界界界"), 6);
        assert_eq!(truncate_visible("界界界", 5, "…"), "界界…");
        assert_eq!(visible_width("e\u{0301}"), 1);
        assert_eq!(visible_width("a\tb"), 9);
        let osc = "\x1b]8;;http://example.com\x1b\\link\x1b]8;;\x1b\\";
        assert_eq!(truncate_visible(osc, 3, "…"), osc);
    }

    #[test]
    fn wraps_visible_width_preserving_ansi_and_indent() {
        assert_eq!(wrap_visible_line("short", 10), vec!["short"]);
        let wrapped = wrap_visible_line("      abcdefghij", 8);
        assert_eq!(
            wrapped,
            vec!["      ab", "      cd", "      ef", "      gh", "      ij"]
        );
        let styled = "    \x1b[2mabcdefghij\x1b[0m";
        let wrapped = wrap_visible_line(styled, 8);
        assert_eq!(wrapped.len(), 3);
        for part in &wrapped {
            assert!(visible_width(part) <= 8, "{part:?}");
            assert!(part.starts_with("    \x1b[2m"), "{part:?}");
            assert!(part.ends_with("\x1b[0m"), "{part:?}");
        }
        for prefix_codes in ["\x1b[1m\x1b[38;5;0m", "\x1b[38;2;255;0;0m"] {
            let styled = format!("    {prefix_codes}abcdefghij\x1b[0m");
            let wrapped = wrap_visible_line(&styled, 8);
            assert_eq!(wrapped.len(), 3, "{wrapped:?}");
            for part in &wrapped {
                assert!(visible_width(part) <= 8, "{part:?}");
                assert!(part.starts_with(&format!("    {prefix_codes}")), "{part:?}");
                assert!(part.ends_with("\x1b[0m"), "{part:?}");
            }
        }
        let wide = wrap_visible_line("    界", 5);
        assert_eq!(wide, vec!["   界"]);
        assert!(wide.iter().all(|part| visible_width(part) <= 5));
        let narrow = wrap_visible_line("    abc", 4);
        assert_eq!(narrow, vec!["   a", "   b", "   c"]);
        let tabbed = wrap_visible_line("    a\tb", 8);
        assert!(tabbed.iter().all(|part| visible_width(part) <= 8));
        assert_eq!(tabbed.join("").replace(' ', ""), "a\tb");
        let block = wrap_output_block("a\n   0123456789\nb", 8);
        assert_eq!(block, "a\n   01234\n   56789\nb");
    }

    #[test]
    fn wraps_visible_words_at_boundaries_preserving_indent() {
        assert_eq!(wrap_visible_words("short", 10), vec!["short"]);
        assert_eq!(wrap_visible_words("", 4), vec![""]);
        assert_eq!(
            wrap_visible_words("    alpha beta gamma", 12),
            vec!["    alpha", "    beta", "    gamma"]
        );
        assert_eq!(
            wrap_visible_words("    a  b c", 9),
            vec!["    a  b", "    c"]
        );
        assert_eq!(wrap_visible_words("    a   b", 7), vec!["    a", "    b"]);
        assert_eq!(
            wrap_visible_words("    abcdefghij", 8),
            vec!["    abcd", "    efgh", "    ij"]
        );
        assert_eq!(
            wrap_visible_words("    a\tb cd", 11),
            vec!["    a\tb", "    cd"]
        );
        assert_eq!(wrap_visible_words("abcdef", 0), vec!["abcdef"]);
        let osc = "\x1b]8;;http://example.com\x1b\\link\x1b]8;;\x1b\\";
        assert_eq!(wrap_visible_words(osc, 4), vec![osc]);
    }

    #[test]
    fn wraps_visible_words_by_unicode_width() {
        assert_eq!(
            wrap_visible_words("    résumé day", 10),
            vec!["    résumé", "    day"]
        );
        let wide = wrap_visible_words("    界界 界", 7);
        assert_eq!(wide.len(), 3, "{wide:?}");
        assert!(wide.iter().all(|part| visible_width(part) <= 7), "{wide:?}");
        assert_eq!(
            wide.join("").split_whitespace().collect::<String>(),
            "界界界"
        );
        assert_eq!(
            wrap_visible_words("    e\u{0301} ab", 8),
            vec!["    e\u{0301} ab"]
        );
        let tiny = wrap_visible_words("    界", 5);
        assert_eq!(tiny, vec!["   界"]);
        assert!(tiny.iter().all(|part| visible_width(part) <= 5));
    }

    #[test]
    fn wraps_visible_words_preserving_ansi() {
        let styled = "    \x1b[1mabcdefghij\x1b[0m";
        let wrapped = wrap_visible_words(styled, 8);
        assert_eq!(
            wrapped,
            vec![
                "    \x1b[1mabcd\x1b[0m",
                "    \x1b[1mefgh\x1b[0m",
                "    \x1b[1mij\x1b[0m"
            ]
        );
        for part in &wrapped {
            assert!(visible_width(part) <= 8, "{part:?}");
            let resets = part.matches("\x1b[0m").count();
            let opens = part.matches("\x1b[").count() - resets;
            assert_eq!(opens, resets, "unbalanced SGR in {part:?}");
            assert!(part.starts_with("    \x1b[1m"), "{part:?}");
            assert!(part.ends_with("\x1b[0m"), "{part:?}");
        }
    }

    #[test]
    fn status_lines_include_spinner_model_and_footer() {
        let state = StdoutState {
            activities: vec![Activity {
                id: 1,
                step: 1,
                agent: "writer".to_string(),
                profile: Some("smart · high".into()),
                model: Some("deepseek-v4.1-flash".to_string()),
                started: Instant::now(),
            }],
            active_tools: Vec::new(),
            status_lines: 0,
            cursor_hidden: false,
            footer: Some(StatusFooter {
                workspace: "~/code/dfl".to_string(),
                branch: Some("main".to_string()),
                started: Instant::now() - Duration::from_secs(134),
                usage: StatusUsage {
                    input_tokens: 10_000,
                    output_tokens: 300,
                    cache_read_tokens: 2_000,
                    total_tokens: 12_300,
                    cost_total: 0.0123,
                    cost_reported: true,
                },
            }),
            ticker_started: false,
            title_run_id: None,
        };
        let lines = render_status_lines(&state);
        assert_eq!(lines.len(), 2, "{lines:?}");
        let spinner = strip_sgr(&lines[0]);
        assert!(spinner.contains("step 1"), "{spinner:?}");
        assert!(spinner.contains("writer"), "{spinner:?}");
        assert!(
            spinner.ends_with("writer  smart · high  deepseek-v4.1-flash"),
            "{spinner:?}"
        );
        let footer = strip_sgr(&lines[1]);
        assert!(footer.contains("[Ctrl+C] interrupt"), "{footer:?}");
        assert!(footer.contains("~/code/dfl  main"), "{footer:?}");
        assert!(footer.contains("2m14s"), "{footer:?}");
        assert!(footer.contains("12.3k tok"), "{footer:?}");
        assert!(footer.contains("$0.012"), "{footer:?}");
        assert!(!footer.contains("run "), "{footer:?}");
        let mut empty = StdoutState {
            footer: None,
            ..state
        };
        assert_eq!(render_status_lines(&empty).len(), 1);

        // The streaming spinner still shares one line across parallel agents.
        empty.activities.push(Activity {
            id: 2,
            step: 2,
            agent: "reviewer".into(),
            profile: None,
            model: None,
            started: Instant::now(),
        });
        let lines = render_status_lines(&empty);
        assert_eq!(lines.len(), 1);
        let spinner = strip_sgr(&lines[0]);
        assert_eq!(spinner.lines().count(), 1);
        assert!(
            spinner.contains("1 writer") && spinner.contains(" · 0s 2 reviewer"),
            "{spinner:?}"
        );
    }

    #[test]
    fn footer_reserves_cost_before_selecting_token_detail() {
        let mut footer = StatusFooter {
            workspace: "project".into(),
            branch: None,
            started: Instant::now(),
            usage: StatusUsage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 20,
                total_tokens: 35,
                ..StatusUsage::default()
            },
        };
        let wide = render_footer_line(&footer, 100);
        assert!(wide.ends_with("35 tok (in 10, out 5, cache 20)"));
        footer.usage.cost_reported = true;
        let compact = render_footer_line(&footer, visible_width(&wide));
        assert!(compact.ends_with("35 tok  $0"));
        assert!(render_footer_line(&footer, 100).ends_with("cache 20)  $0"));
        let narrow = render_footer_line(&footer, 24);
        assert!(visible_width(&narrow) <= 24 && narrow.ends_with("35 tok  $0"));
    }

    #[test]
    fn footer_omits_missing_branch_and_usage() {
        let footer = StatusFooter {
            workspace: "~/code/dfl".to_string(),
            branch: None,
            started: Instant::now(),
            usage: StatusUsage::default(),
        };
        let line = strip_sgr(&render_footer_line(&footer, 80));
        assert_eq!(line, "[Ctrl+C] interrupt  ·  ~/code/dfl  ·  0s");
    }

    #[test]
    fn spinner_omits_missing_model() {
        let state = StdoutState {
            activities: vec![Activity {
                id: 1,
                step: 2,
                agent: "writer".to_string(),
                profile: None,
                model: None,
                started: Instant::now(),
            }],
            active_tools: Vec::new(),
            status_lines: 0,
            cursor_hidden: false,
            footer: None,
            ticker_started: false,
            title_run_id: None,
        };
        let line = strip_sgr(&render_spinner_line(&state));
        assert!(line.ends_with("0s step 2  writer"), "{line:?}");
    }

    #[test]
    fn paint_uses_standard_sgr_codes_only() {
        assert_eq!(paint(true, "36", "x"), "\x1b[36mx\x1b[0m");
        assert_eq!(paint(true, "1;31", "x"), "\x1b[1;31mx\x1b[0m");
        assert_eq!(paint(false, "36", "x"), "x");
    }

    static TITLE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_title_tests() -> MutexGuard<'static, ()> {
        TITLE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn title_osc_encodes_regular_and_empty() {
        assert_eq!(encode_title_osc("dfl run r1"), "\x1b]2;dfl run r1\x1b\\");
        assert_eq!(encode_title_osc(""), "\x1b]2;\x1b\\");
        assert!(!encode_title_osc("dfl run r1").contains('\n'));
    }

    #[test]
    fn title_gating_requires_text_tty_and_sane_term() {
        assert!(title_enabled_for(true, true, Some("xterm-256color")));
        assert!(title_enabled_for(true, true, None));
        assert!(!title_enabled_for(false, true, Some("xterm-256color")));
        assert!(!title_enabled_for(true, false, Some("xterm-256color")));
        assert!(!title_enabled_for(true, true, Some("dumb")));
    }

    #[test]
    fn status_uses_only_step_labels_and_parallel_counts() {
        let step = Activity {
            id: 1,
            step: 1,
            agent: "draft (writer)".into(),
            profile: Some("private profile".into()),
            model: Some("private model".into()),
            started: Instant::now(),
        };
        let mut active = vec![step.clone(), step];
        assert_eq!(activity_label(&active), "2 active steps");
        active.pop();
        assert_eq!(activity_label(&active), "draft (writer)");
        active.pop();
        assert_eq!(activity_label(&active), "Running");
    }

    #[test]
    fn title_uses_only_the_workflow_stem() {
        let title = workflow_title(std::path::Path::new("/repo/research.dfl"));
        assert_eq!(title, "dfl - research");
    }
    #[test]
    fn title_sanitizes_control_characters() {
        let encoded = encode_title_osc("a\x1b]2;EVIL\x07b\nc\rd\te\u{009b}f\u{007f}g");
        let payload = encoded
            .strip_prefix("\x1b]2;")
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap();
        assert!(!payload.contains('\x1b'));
        assert!(!payload.contains('\x07'));
        assert!(payload.chars().all(|ch| !ch.is_control()));
        assert_eq!(encoded.matches("\x1b]").count(), 1);
        assert_eq!(payload, "a ]2;EVIL b c d e f g");
    }

    #[test]
    fn title_limits_length_on_char_boundaries() {
        let ascii = encode_title_osc(&"a".repeat(300));
        let ascii_payload = ascii
            .strip_prefix("\x1b]2;")
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap();
        assert_eq!(ascii_payload.chars().count(), TITLE_MAX_CHARS);
        assert_eq!(ascii_payload.len(), TITLE_MAX_CHARS);

        let utf8 = encode_title_osc(&"界".repeat(200));
        let utf8_payload = utf8
            .strip_prefix("\x1b]2;")
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap();
        assert_eq!(utf8_payload.chars().count(), TITLE_MAX_CHARS);
        assert_eq!(utf8_payload.len(), TITLE_MAX_CHARS * 3);
        assert!(utf8.ends_with("\x1b\\"));
    }

    #[test]
    fn title_guards_only_clear_their_own_run() {
        let _lock = lock_title_tests();
        let running = begin_run_title(true, "dfl - research");
        let interrupted = begin_run_title(true, "dfl - research [interrupted]");
        let id = lock_stdout_state().title_run_id.unwrap();
        drop(running);
        drop(begin_run_title(false, "ignored"));
        assert_eq!(lock_stdout_state().title_run_id, Some(id));
        drop(interrupted);
        assert_eq!(lock_stdout_state().title_run_id, None);
    }
    #[test]
    fn plain_result_header_preserves_body_and_indent() {
        let text = "# Title\n**bold** and `code`";
        let block = final_response_block_with(text, "", 2, "writer", false, false, None);
        assert_eq!(
            block,
            "  result step 2 writer:\n    # Title\n    **bold** and `code`"
        );
        assert!(!block.contains('\x1b'));
        let nested = final_response_block_with("line", "    ", 1, "a", false, false, None);
        assert_eq!(nested, "      result step 1 a:\n        line");
    }

    #[test]
    fn final_block_decorated_with_colors_renders_markdown() {
        let text =
            "# Heading\nThis is **bold** and *italic* and `code` and [link](https://x.test).";
        let block = final_response_block_with(text, "", 2, "writer", true, true, None);
        assert!(
            block.starts_with("\n  \x1b[1;36m◆ result step 2 writer\x1b[0m\n"),
            "{block:?}"
        );
        assert!(block.ends_with("\n\n"), "{block:?}");
        assert!(block.contains("    \x1b[1;36mHeading\x1b[0m"), "{block:?}");
        assert!(block.contains("\x1b[1mbold\x1b[0m"), "{block:?}");
        assert!(block.contains("\x1b[3mitalic\x1b[0m"), "{block:?}");
        assert!(block.contains("\x1b[33mcode\x1b[0m"), "{block:?}");
        assert!(block.contains("\x1b[36mlink\x1b[0m"), "{block:?}");
        assert!(block.contains("\x1b[2mhttps://x.test\x1b[0m"), "{block:?}");
        assert!(!block.contains("**"), "{block:?}");
        assert!(!block.contains("*italic*"), "{block:?}");
        assert!(!block.contains("`code`"), "{block:?}");
        assert!(!block.contains("[link]"), "{block:?}");
        let resets = block.matches("\x1b[0m").count();
        let opens = block.matches("\x1b[").count() - resets;
        assert_eq!(opens, resets, "unbalanced SGR in {block:?}");
    }

    #[test]
    fn final_block_decorated_without_colors_has_structure_only() {
        let text = "# Heading\n**bold** *italic* `code` [link](https://x.test)\n- item\n> quote";
        let block = final_response_block_with(text, "", 3, "worker", true, false, None);
        assert!(!block.contains('\x1b'), "{block:?}");
        assert!(
            block.starts_with("\n  ◆ result step 3 worker\n"),
            "{block:?}"
        );
        assert!(block.ends_with("\n\n"), "{block:?}");
        assert!(block.contains("    Heading\n"), "{block:?}");
        assert!(
            block.contains("    bold italic code link (https://x.test)"),
            "{block:?}"
        );
        assert!(block.contains("    • item"), "{block:?}");
        assert!(block.contains("    › quote"), "{block:?}");
    }

    #[test]
    fn final_block_renders_fenced_code_without_inline_markdown() {
        let text =
            "```rust\nlet x = **not bold**;\n\n  indented\n```\nafter\n~~~\n# not heading\n~~~";
        let block = final_response_block_with(text, "", 1, "a", true, true, None);
        assert!(!block.contains("```"), "{block:?}");
        assert!(!block.contains("~~~"), "{block:?}");
        assert!(!block.contains("rust"), "{block:?}");
        assert!(block.contains("      let x = **not bold**;"), "{block:?}");
        assert!(block.contains("        indented"), "{block:?}");
        assert!(block.contains("    after"), "{block:?}");
        assert!(block.contains("      # not heading"), "{block:?}");
        assert!(!block.contains("\x1b[1mnot bold"), "{block:?}");

        let unclosed =
            final_response_block_with("```\nline **x**\nmore", "", 1, "a", true, false, None);
        assert!(unclosed.contains("      line **x**"), "{unclosed:?}");
        assert!(unclosed.contains("      more"), "{unclosed:?}");
    }

    #[test]
    fn final_block_renders_lists_quotes_and_blank_lines() {
        let text = "- item\n  * nested\n1. **ordered**\n> quote **b**\nplain\n\nend";
        let block = final_response_block_with(text, "", 1, "a", true, false, None);
        assert!(block.contains("    • item\n"), "{block:?}");
        assert!(block.contains("      • nested\n"), "{block:?}");
        assert!(block.contains("    1. ordered\n"), "{block:?}");
        assert!(block.contains("    › quote b\n"), "{block:?}");
        assert!(block.contains("    plain\n\n    end\n"), "{block:?}");

        let single = final_response_block_with("single", "", 1, "a", true, false, None);
        assert_eq!(single, "\n  ◆ result step 1 a\n    single\n\n");
    }

    #[test]
    fn final_table_aligns_unicode_and_preserves_literal_pipes() {
        let text = "Имя | Тип | N\n:---|:---:|---:\n**界** | `a|b` | 42\nx\\|y | z | 1\nend";
        let plain = final_response_block_with(text, "", 1, "a", true, false, None);
        assert!(plain.contains("    ┌─────┬─────┬────┐\n    │ Имя │ Тип │  N │\n    ├─────┼─────┼────┤\n    │ 界  │ a|b │ 42 │\n    │ x|y │  z  │  1 │\n    └─────┴─────┴────┘\n    end"), "{plain}");
        let colored = final_response_block_with(text, "", 1, "a", true, true, None);
        assert_eq!(strip_sgr(&colored), plain);
    }

    #[test]
    fn final_table_wraps_cells_or_stacks_records() {
        let text = "| ID | Notes |\n|---|---|\n| 1 | **alpha beta gamma** |\n| 2 | delta\x1b[2J |";
        for colors in [false, true] {
            let grid = final_response_block_with(text, "  ", 1, "a", true, colors, Some(25));
            for line in grid.lines().skip(2).filter(|s| !s.is_empty()) {
                assert_eq!(visible_width(line), 25, "{line:?}");
            }
            let plain = strip_sgr(&grid);
            assert!(plain.contains("│ 1  │ alpha beta │"), "{plain}");
            assert!(plain.contains("│    │ gamma      │"), "{plain}");
            assert!(plain.contains("delta^[[2J"));
            let narrow = final_response_block_with(text, "", 1, "a", true, colors, Some(20));
            assert!(
                strip_sgr(&narrow)
                    .contains("    ID: 1\n    Notes: alpha\n    beta gamma\n\n    ID: 2"),
                "{narrow}"
            );
        }
    }

    #[test]
    fn final_table_does_not_wrap_without_width_or_repeat_huge_labels() {
        let label = "x".repeat(5000);
        let table = format!("{label} | N\n---|---\na | 1\n");
        let full = final_response_block_with(&table, "", 1, "a", true, false, None);
        assert!(full.contains(&label));
        assert!(full.contains('┌'));
        let many = format!("{table}{}", "b | 2\n".repeat(100));
        for width in [None, Some(18)] {
            let block = final_response_block_with(&many, "", 1, "a", true, false, width);
            assert_eq!(block.matches('x').count(), label.len());
            assert_eq!(block.matches("b | 2").count(), 100);
        }
    }

    #[test]
    fn final_tasks_and_rules_wrap_under_text() {
        let text = "- [x] alpha beta gamma\n- [ ] todo\n---\n10. alpha beta gamma";
        let block = final_response_block_with(text, "", 1, "a", true, false, Some(18));
        assert!(block.contains("    ☑ alpha beta\n      gamma\n    ☐ todo\n    ──────────────\n    10. alpha beta\n        gamma"), "{block}");
    }

    #[test]
    fn final_block_falls_back_to_literal_unsupported_markdown() {
        let text = "| a | b |\n|---|oops|\n<b>x</b>\n--\n#not-a-heading\nunclosed **bold and `code and [label](url";
        let block = final_response_block_with(text, "", 1, "a", true, false, None);
        for expected in [
            "| a | b |",
            "|---|oops|",
            "<b>x</b>",
            "--",
            "#not-a-heading",
            "unclosed **bold and `code and [label](url",
        ] {
            assert!(
                block.contains(expected),
                "missing {expected:?} in {block:?}"
            );
        }
    }

    #[test]
    fn final_block_without_width_keeps_long_and_unicode_lines_unwrapped() {
        let long = "x".repeat(500);
        let text = format!("{long}\nrésumé 界 e\u{0301}");
        let block = final_response_block_with(&text, "", 1, "a", true, false, None);
        assert_eq!(block.matches(&long).count(), 1, "{block:?}");
        assert!(block.contains("résumé 界 e\u{0301}"), "{block:?}");
        let body_lines: Vec<&str> = block.lines().collect();
        assert!(body_lines.iter().any(|line| line == &format!("    {long}")));
    }

    #[test]
    fn final_block_plain_with_width_wraps_words_and_keeps_prefix() {
        let text = "alpha beta gamma delta";
        let block = final_response_block_with(text, "", 1, "a", false, false, Some(14));
        assert_eq!(
            block,
            "  result step 1 a:\n    alpha beta\n    gamma\n    delta"
        );
        assert!(!block.contains('\x1b'));
    }

    #[test]
    fn final_block_decorated_with_width_wraps_body_and_structure() {
        let text = "one two three four five six\n- item with several words here\n> quoted words that should wrap\n```\nlet value = alpha beta gamma delta;\n```";
        let width = 24;
        let block = final_response_block_with(text, "", 1, "a", true, false, Some(width));
        assert!(block.starts_with("\n  ◆ result step 1 a\n"), "{block:?}");
        assert!(block.ends_with("\n\n"), "{block:?}");
        let lines: Vec<&str> = block.lines().collect();
        for line in &lines[2..lines.len() - 1] {
            assert!(visible_width(line) <= width, "{line:?}");
            if !line.is_empty() {
                assert!(line.starts_with("    "), "{line:?}");
            }
        }
        for word in [
            "one", "six", "item", "here", "quoted", "wrap", "value", "delta;",
        ] {
            assert!(block.contains(word), "missing {word:?} in {block:?}");
        }
        assert!(block.contains('•'), "{block:?}");
        assert!(block.contains('›'), "{block:?}");
        assert!(!block.contains("```"), "{block:?}");
        assert_eq!(block.matches("one two three").count(), 1, "{block:?}");
    }

    #[test]
    fn final_block_decorated_with_colors_wraps_styled_text_balanced() {
        let text = "plain **verylongboldword** end";
        let width = 18;
        let block = final_response_block_with(text, "", 1, "a", true, true, Some(width));
        let body: Vec<&str> = block
            .lines()
            .skip(2)
            .filter(|line| !line.is_empty())
            .collect();
        assert!(body.len() >= 3, "{block:?}");
        let mut styled_lines = 0;
        for line in &body {
            assert!(visible_width(line) <= width, "{line:?}");
            assert!(line.starts_with("    "), "{line:?}");
            let resets = line.matches("\x1b[0m").count();
            let opens = line.matches("\x1b[").count() - resets;
            assert_eq!(opens, resets, "unbalanced SGR in {line:?}");
            if line.starts_with("    \x1b[1m") {
                styled_lines += 1;
            }
        }
        assert!(styled_lines >= 2, "{block:?}");
        let compact: String = strip_sgr(&block)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        assert!(compact.ends_with("plainverylongboldwordend"), "{block:?}");

        let plain = final_response_block_with(text, "", 1, "a", true, false, Some(width));
        assert_eq!(strip_sgr(&block), plain);
    }

    #[test]
    fn final_block_header_is_not_wrapped() {
        let agent = "a".repeat(100);
        let block = final_response_block_with("short", "", 1, &agent, true, false, Some(20));
        assert!(
            block.contains(&format!("  ◆ result step 1 {agent}\n")),
            "{block:?}"
        );
        let line = block.lines().nth(1).unwrap();
        assert!(visible_width(line) > 20);
        assert!(block.lines().last().unwrap().is_empty());
    }

    #[test]
    fn final_block_neutralizes_control_sequences_only_in_decorated_mode() {
        let text = "safe\x1b[31mred\x1b]2;evil\x07 \u{009b}end\nplain\u{0001}tail";
        let block = final_response_block_with(text, "", 1, "a", true, true, None);
        assert!(!block.contains("\x1b[31m"), "{block:?}");
        assert!(!block.contains("\x1b]2;"), "{block:?}");
        assert!(!block.contains('\x07'), "{block:?}");
        assert!(!block.contains('\u{009b}'), "{block:?}");
        assert!(!block.contains('\u{0001}'), "{block:?}");
        assert!(block.contains("^["), "{block:?}");
        assert!(block.contains('\u{fffd}'), "{block:?}");
        let resets = block.matches("\x1b[0m").count();
        let opens = block.matches("\x1b[").count() - resets;
        assert_eq!(opens, resets, "unbalanced SGR in {block:?}");

        let legacy = final_response_block_with(text, "", 1, "a", false, false, None);
        assert!(legacy.contains("\x1b[31m"), "{legacy:?}");
        assert!(legacy.contains('\x07'), "{legacy:?}");
    }

    #[test]
    fn final_block_renders_large_markdown_linear() {
        let unit = "A résumé with **bold** text and `code` ";
        let text = unit.repeat(15_000);
        assert!(text.len() >= 512 * 1024);
        let block = final_response_block_with(&text, "", 1, "a", true, true, None);
        assert!(block.len() > text.len());
        assert_eq!(block.matches("bold").count(), 15_000);
        assert!(!block.contains("**"));
        assert!(!block.contains('`'));
        assert!(block.starts_with("\n  \x1b[1;36m◆ result step 1 a\x1b[0m\n"));

        let wrapped = final_response_block_with(&text, "", 1, "a", true, true, Some(70));
        assert!(wrapped.len() > text.len());
        assert_eq!(wrapped.matches("bold").count(), 15_000);
        assert!(!wrapped.contains("**"));
        assert!(!wrapped.contains('`'));
        assert!(wrapped.len() > block.len());
        for line in wrapped.lines() {
            assert!(visible_width(line) <= 70, "{line:?}");
        }
    }
}
