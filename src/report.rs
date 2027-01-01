//! Console output format selection and JSON event emission.
//!
//! `OutputFormat::Text` keeps the existing human-readable console output;
//! `OutputFormat::Jsonl` turns every emitted console event into a single-line
//! JSON object (NDJSON) on stdout.

use crate::backend::backend;
use crate::error::{Error, Result};

pub(crate) use crate::backend::StatusUsage;
pub(crate) use crate::style::IndentGuard;
pub use crate::style::ReportBlock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputFormat {
    #[default]
    Text,
    Jsonl,
    /// Internal mode for `dfl exec`: console events are suppressed and only
    /// the root `return` value is written to stdout by the CLI.
    Exec,
}

impl OutputFormat {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "text" => Ok(Self::Text),
            "jsonl" => Ok(Self::Jsonl),
            other => Err(Error::parse(
                format!("unknown output format '{other}'; available formats: text, jsonl"),
                None,
            )),
        }
    }

    pub fn is_jsonl(self) -> bool {
        matches!(self, Self::Jsonl)
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::Text)
    }
}

/// Writes one JSON object as a single NDJSON line to stdout.
pub fn emit_jsonl(event: impl FnOnce() -> String) {
    backend().stdout_jsonl(&event());
}

/// Render the same pending request during execution and for `dfl gate ID`.
pub fn print_gate_request(
    run_id: &str,
    request: &crate::journal::GateRequest,
    output: OutputFormat,
) {
    let actions: &[&str] = if request.allow_revise {
        &["approve", "revise", "reject", "refresh"]
    } else {
        &["approve", "reject", "refresh"]
    };
    match output {
        OutputFormat::Exec => {}
        OutputFormat::Jsonl => emit_jsonl(|| {
            format!(
                r#"{{"type":"gate_pending","run_id":{},"request_id":{},"gate":{},"round":{},"instructions":{},"reads":{},"writes":{},"actions":[{}]{}}}"#,
                json_string(run_id),
                json_string(&request.request_id),
                json_string(&request.name),
                request.round,
                json_string(&request.instructions),
                json_string_array(&request.reads),
                json_string_array(&request.writes),
                actions
                    .iter()
                    .map(|action| json_string(action))
                    .collect::<Vec<_>>()
                    .join(","),
                request
                    .choices
                    .as_ref()
                    .map(|options| format!(r#","choices":{}"#, options.json()))
                    .unwrap_or_default(),
            )
        }),
        OutputFormat::Text => {
            let mut text = format!(
                "gate {}  round {}  run {}\n  request {}\n  instructions:",
                diagnostic_text(&request.name),
                request.round,
                diagnostic_text(run_id),
                diagnostic_text(&request.request_id),
            );
            for line in request.instructions.lines() {
                text.push_str(&format!("\n    {}", diagnostic_text(line)));
            }
            for (label, paths) in [("reads", &request.reads), ("writes", &request.writes)] {
                for path in paths {
                    text.push_str(&format!("\n  {label} {}", diagnostic_text(path)));
                }
            }
            if let Some(options) = &request.choices {
                for line in options.preview().lines() {
                    text.push_str(&format!("\n  {}", diagnostic_text(line)));
                }
            }
            text.push_str(&format!("\n  actions: {}", actions.join(", ")));
            stdout_wrapped_block(&text);
        }
    }
}

/// Emits a single console line: `text` in text mode, or the JSON object
/// returned by `event` as one NDJSON line in `jsonl` mode.
pub fn emit_line(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => backend().stdout_line(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

/// Emits a console block (possibly multi-line): `text` in text mode, or the
/// JSON object returned by `event` as one NDJSON line in `jsonl` mode.
pub fn emit_block(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => backend().stdout_block(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

/// Like [`emit_block`], but text-mode long lines are wrapped to the terminal
/// width instead of truncated (used for tool blocks).
pub fn emit_wrapped_block(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => backend().stdout_wrapped_block(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

pub(crate) fn agent_result_label(name: &str, agent: &str) -> String {
    if name == agent {
        agent.to_owned()
    } else {
        format!("{agent} {name}")
    }
}

/// Stream every attempt, but leave dashboard publication to the interpreter.
pub(crate) fn emit_agent_attempt(
    format: OutputFormat,
    text: impl FnOnce() -> ReportBlock,
    event: impl FnOnce() -> String,
) {
    if format.is_text() && backend().live_agent_step().is_some() {
        return;
    }
    emit_unlimited_block(format, text, event);
}

pub(crate) fn publish_agent_result(text: &str, name: &str, agent: &str) {
    let backend = backend();
    if let Some(step) = backend.live_agent_step() {
        let label = agent_result_label(name, agent);
        backend.defer_block(
            final_response_block(text, &line_indent(), step, &label),
            false,
        );
    }
}

/// Like [`emit_block`], but text-mode lines are not truncated to the terminal
/// width (used for full agent responses).
pub fn emit_unlimited_block(
    format: OutputFormat,
    text: impl FnOnce() -> ReportBlock,
    event: impl FnOnce() -> String,
) {
    match format {
        OutputFormat::Text => {
            let block = text();
            let backend = backend();
            if backend.live_active() {
                backend.defer_block(block, false);
            } else {
                let rendered =
                    block.render(crate::style::output_wrap_width(), crate::style::color_out());
                backend.stdout_unlimited_block(&rendered);
            }
        }
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

// ---------------------------------------------------------------------------
// Presentation facade for core modules.
//
// Core code uses these thin forwarders instead of naming output, styling, or
// text modules directly. `report` selects text/JSONL/exec output and delegates
// terminal writes and live progress to the installed `backend`; pure
// rendering and formatting lives in `style` and `text`. Keep this section as
// pure forwarding and update it when core needs a new presentation helper.
// ---------------------------------------------------------------------------

/// Returns the number of currently registered active activities.
pub(crate) fn active_count() -> usize {
    backend().active_count()
}

/// Formats a run/step label, adding the agent name only when it differs.
pub(crate) fn agent_label(name: &str, agent: &str) -> String {
    crate::text::agent_label(name, agent)
}

/// Starts or updates an active tool line until it finishes.
pub(crate) fn begin_tool_line(key: &str, line: &str) {
    backend().begin_tool_line(key, line)
}

/// Styles text bold for standard output.
pub(crate) fn bold(text: &str) -> String {
    crate::style::bold(text)
}

/// Styles text bold cyan for standard output.
pub(crate) fn bold_cyan(text: &str) -> String {
    crate::style::bold_cyan(text)
}

/// Styles text bold green for standard output.
pub(crate) fn bold_green(text: &str) -> String {
    crate::style::bold_green(text)
}

/// Styles text bold red for standard output.
pub(crate) fn bold_red(text: &str) -> String {
    crate::style::bold_red(text)
}

/// Whether echoed diagnostics use compact terminal formatting.
pub(crate) fn compact_stderr() -> bool {
    crate::style::compact_stderr()
}

/// Styles text cyan for standard output.
pub(crate) fn cyan(text: &str) -> String {
    crate::style::cyan(text)
}

/// Whether decorative markers and the spinner may be used on stdout.
pub(crate) fn decorations_enabled() -> bool {
    crate::style::decorations_enabled()
}

/// Sanitizes one diagnostic line for terminal display.
pub(crate) fn diagnostic_text(line: &str) -> String {
    crate::style::diagnostic_text(line)
}

/// Styles text dim for standard output.
pub(crate) fn dim(text: &str) -> String {
    crate::style::dim(text)
}

/// Removes an active tool line without printing a final block.
pub(crate) fn discard_tool_line(key: &str) {
    backend().discard_tool_line(key)
}

/// Echoes the tail of a step stderr log with optional compaction.
pub(crate) fn echo_step_stderr(
    path: &std::path::Path,
    prefix: &str,
    verbose: bool,
    text_mode: bool,
) {
    backend().echo_step_stderr(path, prefix, verbose, text_mode)
}

/// Returns the ellipsis marker for the current output mode.
pub(crate) fn ellipsis() -> &'static str {
    crate::style::ellipsis()
}

/// Picks the first useful error and its context, or the tail for plain text.
pub(crate) fn error_excerpt(text: &str, limit: usize) -> (Vec<&str>, usize) {
    crate::text::error_excerpt(text, limit)
}

/// Renders the final agent response block for text mode.
pub(crate) fn final_response_block(
    text: &str,
    indent: &str,
    step: usize,
    label: &str,
) -> ReportBlock {
    crate::style::final_response_block(text, indent, step, label)
}

/// Replaces an active tool line with its final block.
pub(crate) fn finish_tool_line(key: &str, block: &str) {
    backend().finish_tool_line(key, block)
}

/// Fits one status-area line to the terminal width.
pub(crate) fn fit_output_line(line: &str) -> String {
    crate::style::fit_output_line(line)
}

/// Formats a cost value for summaries.
pub(crate) fn format_cost(cost: f64) -> String {
    crate::text::format_cost(cost)
}

/// Formats a token or item count for summaries.
pub(crate) fn format_count(value: u64) -> String {
    crate::text::format_count(value)
}

/// Formats a duration for summaries.
pub(crate) fn format_duration(duration: std::time::Duration) -> String {
    crate::text::format_duration(duration)
}

/// Styles text green for standard output.
pub(crate) fn green(text: &str) -> String {
    crate::style::green(text)
}

/// Returns the current visual indentation prefix.
pub(crate) fn line_indent() -> String {
    crate::style::line_indent()
}

/// Returns the failure marker for the current output mode.
pub(crate) fn marker_failed() -> &'static str {
    crate::style::marker_failed()
}

/// Returns the interrupted marker for the current output mode.
pub(crate) fn marker_interrupted() -> &'static str {
    crate::style::marker_interrupted()
}

/// Returns the log marker for the current output mode.
pub(crate) fn marker_log() -> &'static str {
    crate::style::marker_log()
}

/// Returns the success marker for the current output mode.
pub(crate) fn marker_ok() -> &'static str {
    crate::style::marker_ok()
}

/// Returns the nested-file marker for the current output mode.
pub(crate) fn marker_run_file() -> &'static str {
    crate::style::marker_run_file()
}

/// Returns the step-start marker for the current output mode.
pub(crate) fn marker_step_start() -> &'static str {
    crate::style::marker_step_start()
}

/// Returns the active-tool marker for the current output mode.
pub(crate) fn marker_tool_active() -> &'static str {
    crate::style::marker_tool_active()
}

/// Returns the failed-tool marker for the current output mode.
pub(crate) fn marker_tool_error() -> &'static str {
    crate::style::marker_tool_error()
}

/// Returns the completed-tool marker for the current output mode.
pub(crate) fn marker_tool_ok() -> &'static str {
    crate::style::marker_tool_ok()
}

/// Returns the loop marker for the current output mode.
pub(crate) fn marker_until() -> &'static str {
    crate::style::marker_until()
}

/// Formats the "more lines omitted" note.
pub(crate) fn omitted_lines(n: usize) -> String {
    crate::text::omitted_lines(n)
}

/// Returns the width for wrapped output, if output is width-limited.
pub(crate) fn output_wrap_width() -> Option<usize> {
    crate::style::output_wrap_width()
}

/// Styles a parallel step label without success or failure colors.
pub(crate) fn parallel_label(step: usize, text: &str) -> String {
    crate::style::parallel_label(step, text)
}

/// Styles text red for standard output.
pub(crate) fn red(text: &str) -> String {
    crate::style::red(text)
}

/// Renders the `return` block for text mode.
pub(crate) fn return_block(text: Option<&str>, indent: &str) -> ReportBlock {
    crate::style::return_block(text, indent)
}

/// Sets the visual nesting level for the calling thread until the guard drops.
pub(crate) fn set_indent(level: usize) -> IndentGuard {
    crate::style::set_indent(level)
}

/// Styles text dim for stderr diagnostics.
pub(crate) fn stderr_dim(text: &str) -> String {
    crate::style::stderr_dim(text)
}

/// Writes one stderr line atomically.
pub(crate) fn stderr_line(line: &str) {
    backend().stderr_line(line)
}

/// Styles text red for stderr diagnostics.
pub(crate) fn stderr_red(text: &str) -> String {
    crate::style::stderr_red(text)
}

/// Styles text for echoed stderr warnings.
pub(crate) fn stderr_warn(text: &str) -> String {
    crate::style::stderr_warn(text)
}

/// Formats a prefixed warning line for stderr diagnostics.
pub(crate) fn stderr_warning_line(message: &str) -> String {
    crate::style::stderr_warning_line(message)
}

/// Writes a stdout block with terminal-width fitting.
pub(crate) fn stdout_block(block: &str) {
    backend().stdout_block(block)
}

/// Writes one stdout line with terminal-width fitting.
pub(crate) fn stdout_line(line: &str) {
    backend().stdout_line(line)
}

/// Writes one stdout line without terminal-width truncation.
pub(crate) fn stdout_unlimited_line(line: &str) {
    backend().stdout_unlimited_line(line)
}

/// Writes a stdout block, wrapping long lines on interactive terminals.
pub(crate) fn stdout_wrapped_block(block: &str) {
    backend().stdout_wrapped_block(block)
}

/// Whether diagnostics use terminal decorations on stderr.
pub(crate) fn terminal_diagnostics() -> bool {
    crate::style::terminal_diagnostics()
}

/// Returns the visible display width of text, ignoring ANSI escapes.
pub(crate) fn visible_width(text: &str) -> usize {
    crate::text::visible_width(text)
}

/// Wraps a line on visible word boundaries to the given width.
pub(crate) fn wrap_visible_words(line: &str, width: usize) -> Vec<String> {
    crate::text::wrap_visible_words(line, width)
}

/// Styles text yellow for standard output.
pub(crate) fn yellow(text: &str) -> String {
    crate::style::yellow(text)
}

/// Quotes a string as a JSON string literal.
pub fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn json_string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| json_string(value)).collect();
    format!("[{}]", items.join(","))
}

pub fn json_optional_list(values: Option<&[String]>) -> String {
    match values {
        None => "null".to_string(),
        Some(values) => json_string_array(values),
    }
}

pub fn json_optional_string(value: Option<&str>) -> String {
    match value {
        None => "null".to_string(),
        Some(value) => json_string(value),
    }
}

pub fn json_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value}")
    } else {
        "null".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_output_formats() {
        assert_eq!(OutputFormat::parse("text").unwrap(), OutputFormat::Text);
        assert_eq!(OutputFormat::parse("jsonl").unwrap(), OutputFormat::Jsonl);
        assert_eq!(OutputFormat::default(), OutputFormat::Text);
        let err = OutputFormat::parse("bogus").unwrap_err();
        assert!(err.message.contains("unknown output format 'bogus'"));
        assert!(err.message.contains("text, jsonl"));
        assert!(OutputFormat::parse("").is_err());
        assert!(OutputFormat::parse("exec").is_err());
        assert!(OutputFormat::Text.is_text() && !OutputFormat::Text.is_jsonl());
        assert!(OutputFormat::Jsonl.is_jsonl() && !OutputFormat::Jsonl.is_text());
        assert!(!OutputFormat::Exec.is_text() && !OutputFormat::Exec.is_jsonl());
    }

    #[test]
    fn json_string_escapes_special_characters_and_controls() {
        assert_eq!(json_string(""), "\"\"");
        assert_eq!(
            json_string("a\"b\\c\nd\re\tf\u{08}g\u{0c}h\u{01}i"),
            "\"a\\\"b\\\\c\\nd\\re\\tf\\bg\\fh\\u0001i\""
        );
        assert_eq!(json_string("résumé 🌙"), "\"résumé 🌙\"");
        let serialized = json_string("line1\nline2\r\n\ttab");
        assert!(
            !serialized.contains('\n') && !serialized.contains('\r') && !serialized.contains('\t'),
            "serialized JSON string contains a literal control character: {serialized:?}"
        );
    }

    #[test]
    fn json_helpers_format_optional_values() {
        assert_eq!(json_optional_string(None), "null");
        assert_eq!(json_optional_string(Some("x")), "\"x\"");
        assert_eq!(json_optional_list(None), "null");
        assert_eq!(json_optional_list(Some(&[])), "[]");
        assert_eq!(
            json_optional_list(Some(&["a".to_string(), "b\"c".to_string()])),
            "[\"a\",\"b\\\"c\"]"
        );
        assert_eq!(json_f64(0.0123), "0.0123");
        assert_eq!(json_f64(f64::NAN), "null");
    }
}
