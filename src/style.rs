//! Env/TTY-dependent presentation and Markdown rendering for DFL.
//!
//! This layer may inspect environment variables, terminal size, and the
//! verbose flag to build styled strings, report blocks, and Markdown output.
//! It never writes to the terminal or touches filesystem or live state.

mod table;

use crate::text::{
    error_excerpt, omitted_lines, paint, truncate_visible, visible_width, wrap_visible_words,
};
use std::cell::Cell;
use std::env;
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub(crate) static VERBOSE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static INDENT: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn stdout_tty() -> bool {
    static TTY: OnceLock<bool> = OnceLock::new();
    *TTY.get_or_init(|| io::stdout().is_terminal())
}

pub(crate) fn stderr_tty() -> bool {
    static TTY: OnceLock<bool> = OnceLock::new();
    *TTY.get_or_init(|| io::stderr().is_terminal())
}

/// Disables line-length truncation of stdout console lines.
pub fn set_verbose(enabled: bool) {
    VERBOSE.store(enabled, Ordering::Relaxed);
}

#[repr(C)]
struct Winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[cfg(unix)]
pub fn terminal_size_for_fd(fd: i32) -> Option<(usize, usize)> {
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64"
    )))]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;

    extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }
    let mut winsize = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let result = unsafe { ioctl(fd, TIOCGWINSZ, &mut winsize as *mut Winsize) };
    if result == 0 && winsize.ws_col > 0 && winsize.ws_row > 0 {
        Some((winsize.ws_row as usize, winsize.ws_col as usize))
    } else {
        None
    }
}

#[cfg(not(unix))]
pub fn terminal_size_for_fd(_fd: i32) -> Option<(usize, usize)> {
    None
}

pub(crate) fn terminal_width(fd: i32) -> Option<usize> {
    terminal_size_for_fd(fd)
        .map(|(_, columns)| columns)
        .or_else(|| {
            env::var("COLUMNS")
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .filter(|width| *width > 0)
        })
}

pub fn fit_output_line(line: &str) -> String {
    // Status-area lines are redrawn in place with cursor-up sequences, so they
    // must never wrap even in verbose mode. Leave one spare column so a
    // terminal that wraps eagerly at the last column cannot shift the cursor
    // row counting used by clear_status_area.
    if !stdout_tty() {
        return line.to_string();
    }
    let Some(width) = terminal_width(1) else {
        return line.to_string();
    };
    let limit = width.saturating_sub(1).max(1);
    truncate_visible(line, limit, ellipsis())
}

pub(crate) fn fit_output_lines(text: &str) -> String {
    if VERBOSE.load(Ordering::Relaxed) || !stdout_tty() {
        return text.to_string();
    }
    let Some(width) = terminal_width(1) else {
        return text.to_string();
    };
    text.split('\n')
        .map(|line| truncate_visible(line, width, ellipsis()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn decorations_for(tty: bool, term: Option<&str>) -> bool {
    tty && term != Some("dumb")
}

pub(crate) fn title_enabled_for(text_mode: bool, tty: bool, term: Option<&str>) -> bool {
    text_mode && decorations_for(tty, term)
}

pub(crate) fn color_for(tty: bool, term: Option<&str>, no_color: bool) -> bool {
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

/// Whether a text-mode run may update the terminal title on stdout.
pub fn title_enabled(text_mode: bool) -> bool {
    let term = term_value();
    title_enabled_for(text_mode, stdout_tty(), term.as_deref())
}

pub(crate) fn color_out() -> bool {
    let term = term_value();
    color_for(stdout_tty(), term.as_deref(), no_color_set())
}

pub(crate) fn color_err() -> bool {
    let term = term_value();
    color_for(stderr_tty(), term.as_deref(), no_color_set())
}

pub fn bold(text: &str) -> String {
    paint(color_out(), "1", text)
}

pub fn dim(text: &str) -> String {
    paint(color_out(), "2", text)
}

pub fn magenta(text: &str) -> String {
    paint(color_out(), "35", text)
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

/// Keep parallel labels distinct without using success or failure colors.
pub(crate) fn parallel_label(step: usize, text: &str) -> String {
    let palette = ["1;36", "1;35", "1;94", "1;33"];
    paint(
        color_out(),
        palette[step.saturating_sub(1) % palette.len()],
        text,
    )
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

pub fn selected(text: &str) -> String {
    paint(color_out(), "48;5;236", text)
}

pub fn bold_yellow(text: &str) -> String {
    paint(color_out(), "1;33", text)
}

pub(crate) fn output_wrap_width() -> Option<usize> {
    if VERBOSE.load(Ordering::Relaxed) || !stdout_tty() {
        None
    } else {
        terminal_width(1).map(|width| width.max(1))
    }
}

/// Keep Markdown until the destination pane's width is known.
#[derive(Clone)]
pub enum ReportBlock {
    Text(String),
    Resume(String),
    Markdown {
        text: String,
        indent: String,
        header: String,
    },
}

impl ReportBlock {
    fn markdown(text: &str, indent: &str, header: String) -> Self {
        Self::Markdown {
            text: text.to_owned(),
            indent: indent.to_owned(),
            header,
        }
    }

    pub(crate) fn render(&self, width: Option<usize>, colors: bool) -> String {
        match self {
            Self::Text(text) | Self::Resume(text) => text.clone(),
            Self::Markdown {
                text,
                indent,
                header,
            } => decorated_response_block(text, indent, header, colors, width),
        }
    }

    pub fn lines(&self, width: usize) -> Vec<String> {
        self.render(Some(width), color_out())
            .lines()
            .flat_map(|line| wrap_visible_words(line, width))
            .collect()
    }
}

/// Use the final response renderer on terminals, and keep plain logs on one line.
pub fn return_block(text: Option<&str>, indent: &str) -> ReportBlock {
    let Some(text) = text else {
        return ReportBlock::Text(format!(
            "{indent}{} {} {}",
            cyan(marker_return()),
            bold("return"),
            dim("(no output)")
        ));
    };
    let header = format!("{} return", marker_return());
    if decorations_enabled() {
        return ReportBlock::markdown(text, indent, header);
    }
    let mut line = format!("{indent}{header} ");
    for ch in text.chars() {
        match ch {
            '\n' => line.push_str("\\n"),
            '\r' => line.push_str("\\r"),
            '\t' => line.push_str("\\t"),
            ch if ch.is_control() => line.extend(ch.escape_unicode()),
            ch => line.push(ch),
        }
    }
    ReportBlock::Text(line)
}

/// Renders the final agent response block for text mode. On decorated TTYs
/// (TTY stdout with `TERM` not `dumb`) this returns a prominent Markdown-styled
/// block; otherwise it preserves the legacy plain `final:` layout.
pub fn final_response_block(text: &str, indent: &str, step: usize, agent: &str) -> ReportBlock {
    final_block(
        text,
        indent,
        step,
        agent,
        decorations_enabled(),
        output_wrap_width(),
    )
}

/// Saved leaves have an ordinal but no reliable agent or execution step ID.
pub fn saved_output_block(text: &str, ordinal: usize) -> ReportBlock {
    ReportBlock::markdown(text, "", format!("◆ Output {ordinal}"))
}

#[cfg(test)]
pub(crate) fn final_response_block_with(
    text: &str,
    indent: &str,
    step: usize,
    agent: &str,
    decorated: bool,
    colors: bool,
    wrap_width: Option<usize>,
) -> String {
    final_block(text, indent, step, agent, decorated, wrap_width).render(wrap_width, colors)
}

fn final_block(
    text: &str,
    indent: &str,
    step: usize,
    agent: &str,
    decorated: bool,
    wrap_width: Option<usize>,
) -> ReportBlock {
    if !decorated {
        let mut block_lines = vec![format!("{indent}  final:")];
        for line in text.lines() {
            let body = format!("{indent}    {line}");
            match wrap_width {
                Some(width) => block_lines.extend(wrap_visible_words(&body, width)),
                None => block_lines.push(body),
            }
        }
        return ReportBlock::Text(block_lines.join("\n"));
    }
    let header_text = format!("◆ final  step {step}  {}", sanitize_decorated_line(agent));
    ReportBlock::markdown(text, indent, header_text)
}

fn decorated_response_block(
    text: &str,
    indent: &str,
    header_text: &str,
    colors: bool,
    wrap_width: Option<usize>,
) -> String {
    let body_indent = format!("{indent}    ");
    let header = paint(colors, "1;36", header_text);
    let mut out = String::with_capacity(text.len() + 64);
    out.push('\n');
    out.push_str(indent);
    out.push_str("  ");
    out.push_str(&header);
    out.push('\n');
    for line in render_decorated_lines(text, &body_indent, colors, wrap_width) {
        match wrap_width {
            Some(width) => {
                for part in wrap_visible_words(&line, width) {
                    out.push_str(&part);
                    out.push('\n');
                }
            }
            None => {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out.push('\n');
    out
}

fn sanitize_decorated_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        match ch {
            '\t' => out.push('\t'),
            '\x1b' => out.push_str("^["),
            ch if ch.is_control() => out.push('\u{fffd}'),
            ch => out.push(ch),
        }
    }
    out
}

fn emit_styled(out: &mut String, colors: bool, base: &str, extra: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if !colors || (base.is_empty() && extra.is_empty()) {
        out.push_str(text);
        return;
    }
    out.push_str("\x1b[");
    out.push_str(base);
    if !base.is_empty() && !extra.is_empty() {
        out.push(';');
    }
    out.push_str(extra);
    out.push('m');
    out.push_str(text);
    out.push_str("\x1b[0m");
}

fn flush_pending(out: &mut String, colors: bool, base: &str, pending: &mut String) {
    if !pending.is_empty() {
        emit_styled(out, colors, base, "", pending);
        pending.clear();
    }
}

fn inline_render(text: &str, colors: bool, base: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n == 0 {
        return String::new();
    }
    let mut next_backtick = vec![n; n + 1];
    let mut next_double_star = vec![n; n + 1];
    let mut next_single_star = vec![n; n + 1];
    let mut next_double_under = vec![n; n + 1];
    let mut next_single_under = vec![n; n + 1];
    let mut next_bracket = vec![n; n + 1];
    let mut next_paren = vec![n; n + 1];
    for index in (0..n).rev() {
        let ch = chars[index];
        let next = index + 1;

        let mut backtick = next_backtick[next];
        if ch == '`' {
            backtick = index;
        }
        next_backtick[index] = backtick;

        let mut double_star = next_double_star[next];
        if ch == '*' && next < n && chars[next] == '*' {
            double_star = index;
        }
        next_double_star[index] = double_star;

        let mut single_star = next_single_star[next];
        if ch == '*' && (index == 0 || chars[index - 1] != '*') && (next >= n || chars[next] != '*')
        {
            single_star = index;
        }
        next_single_star[index] = single_star;

        let mut double_under = next_double_under[next];
        if ch == '_' && next < n && chars[next] == '_' {
            double_under = index;
        }
        next_double_under[index] = double_under;

        let mut single_under = next_single_under[next];
        if ch == '_' && (index == 0 || chars[index - 1] != '_') && (next >= n || chars[next] != '_')
        {
            single_under = index;
        }
        next_single_under[index] = single_under;

        let mut bracket = next_bracket[next];
        if ch == ']' {
            bracket = index;
        }
        next_bracket[index] = bracket;

        let mut paren = next_paren[next];
        if ch == ')' {
            paren = index;
        }
        next_paren[index] = paren;
    }

    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut pending = String::new();
    let mut index = 0;
    while index < n {
        let ch = chars[index];
        if ch == '`' {
            let close = next_backtick[index + 1];
            if close < n && close > index + 1 {
                flush_pending(&mut out, colors, base, &mut pending);
                let content: String = chars[index + 1..close].iter().collect();
                emit_styled(&mut out, colors, base, "33", &content);
                index = close + 1;
                continue;
            }
            pending.push(ch);
            index += 1;
            continue;
        }
        if ch == '*' || ch == '_' {
            let (next_double, next_single) = if ch == '*' {
                (&next_double_star, &next_single_star)
            } else {
                (&next_double_under, &next_single_under)
            };
            if index + 1 < n && chars[index + 1] == ch {
                let close = next_double[index + 2];
                if close < n && close > index + 2 {
                    flush_pending(&mut out, colors, base, &mut pending);
                    let content: String = chars[index + 2..close].iter().collect();
                    emit_styled(&mut out, colors, base, "1", &content);
                    index = close + 2;
                    continue;
                }
                pending.push(ch);
                index += 1;
                continue;
            }
            let can_open = ch != '_' || index == 0 || !chars[index - 1].is_alphanumeric();
            if can_open {
                let close = next_single[index + 1];
                if close < n && close > index + 1 {
                    let can_close =
                        ch != '_' || close + 1 >= n || !chars[close + 1].is_alphanumeric();
                    if can_close {
                        flush_pending(&mut out, colors, base, &mut pending);
                        let content: String = chars[index + 1..close].iter().collect();
                        emit_styled(&mut out, colors, base, "3", &content);
                        index = close + 1;
                        continue;
                    }
                }
            }
            pending.push(ch);
            index += 1;
            continue;
        }
        if ch == '[' {
            let close_label = next_bracket[index + 1];
            if close_label < n && close_label + 1 < n && chars[close_label + 1] == '(' {
                let close_url = next_paren[close_label + 2];
                if close_url < n {
                    flush_pending(&mut out, colors, base, &mut pending);
                    let label: String = chars[index + 1..close_label].iter().collect();
                    let url: String = chars[close_label + 2..close_url].iter().collect();
                    emit_styled(&mut out, colors, base, "36", &label);
                    out.push_str(" (");
                    emit_styled(&mut out, colors, base, "2", &url);
                    out.push(')');
                    index = close_url + 1;
                    continue;
                }
            }
            pending.push(ch);
            index += 1;
            continue;
        }
        pending.push(ch);
        index += 1;
    }
    flush_pending(&mut out, colors, base, &mut pending);
    out
}

fn split_leading_indent(line: &str) -> (&str, &str) {
    let mut end = 0;
    for (index, ch) in line.char_indices() {
        if ch == ' ' || ch == '\t' {
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    line.split_at(end)
}

fn render_heading(line: &str, colors: bool) -> Option<String> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let leading = &line[..line.len() - trimmed.len()];
    if leading.chars().count() > 3 {
        return None;
    }
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = trimmed.trim_start_matches('#');
    match after.chars().next() {
        Some(' ') | Some('\t') => {}
        _ => return None,
    }
    let content = after.trim_start_matches([' ', '\t']).trim_end();
    Some(inline_render(content, colors, "1;36"))
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let run = trimmed
        .chars()
        .take_while(|candidate| *candidate == ch)
        .count();
    if run < 3 {
        return None;
    }
    let rest = trimmed.trim_start_matches(ch);
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some((ch, run))
}

fn push_body_line(lines: &mut Vec<String>, body_indent: &str, rendered: &str) {
    if rendered.is_empty() {
        lines.push(String::new());
    } else {
        lines.push(format!("{body_indent}{rendered}"));
    }
}

fn list_marker(rest: &str, colors: bool) -> Option<(String, &str)> {
    let (marker, tail) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
    if marker == ">" {
        return Some((paint(colors, "36", "›"), tail));
    }
    if marker.len() == rest.len() {
        return None;
    }
    if matches!(marker, "-" | "+" | "*") {
        for (prefix, symbol, style) in [("[x]", "☑", "32"), ("[X]", "☑", "32"), ("[ ]", "☐", "36")]
        {
            if let Some(task) = tail.strip_prefix(prefix).and_then(|s| s.strip_prefix(' ')) {
                return Some((paint(colors, style, symbol), task));
            }
        }
        return Some((paint(colors, "36", "•"), tail));
    }
    let number = marker.strip_suffix(['.', ')'])?;
    (!number.is_empty() && number.len() <= 9 && number.bytes().all(|b| b.is_ascii_digit()))
        .then(|| (paint(colors, "36", marker), tail))
}

/// Render Markdown for a live pane at its own width, not the full terminal.
pub fn pane_markdown(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    render_decorated_lines(&text.replace('\t', "    "), "", color_out(), Some(width))
        .into_iter()
        .flat_map(|line| wrap_visible_words(&line, width))
        .collect()
}

fn render_decorated_lines(
    text: &str,
    body_indent: &str,
    colors: bool,
    width: Option<usize>,
) -> Vec<String> {
    let available = width.map(|w| w.saturating_sub(visible_width(body_indent)));
    let mut lines = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut input = text.lines().peekable();
    while let Some(raw_line) = input.next() {
        let line = sanitize_decorated_line(raw_line);
        if let Some((fence_ch, fence_len)) = fence {
            let trimmed = line.trim_start();
            let run = trimmed.chars().take_while(|ch| *ch == fence_ch).count();
            let rest = trimmed.trim_start_matches(fence_ch);
            if run >= fence_len && rest.trim().is_empty() {
                fence = None;
                continue;
            }
            if line.is_empty() {
                lines.push(String::new());
            } else {
                lines.push(format!("{body_indent}  {line}"));
            }
            continue;
        }
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = parse_opening_fence(trimmed) {
            fence = Some((fence_ch, fence_len));
            continue;
        }
        if let Some(rendered) = render_heading(&line, colors) {
            push_body_line(&mut lines, body_indent, &rendered);
            continue;
        }
        if line.contains('|') {
            if let Some(table) = table::render(&line, &mut input, colors, available) {
                for row in table {
                    push_body_line(&mut lines, body_indent, &row);
                }
                continue;
            }
        }
        let (lead, rest) = split_leading_indent(&line);
        let rule = rest.trim_end();
        if ["---", "***", "___"].iter().any(|prefix| {
            rule.starts_with(prefix) && rule.bytes().all(|b| b == prefix.as_bytes()[0])
        }) {
            let length = available.unwrap_or(48).clamp(1, 72);
            push_body_line(
                &mut lines,
                body_indent,
                &paint(colors, "2", &"─".repeat(length)),
            );
            continue;
        }
        if let Some((marker, tail)) = list_marker(rest, colors) {
            let prefix = format!("{lead}{marker} ");
            let indent = visible_width(&prefix);
            let rendered = inline_render(tail, colors, "");
            if let Some(space) = available
                .and_then(|w| w.checked_sub(indent))
                .filter(|&w| w >= 2)
            {
                let continuation = " ".repeat(indent);
                for (i, part) in wrap_visible_words(&rendered, space).iter().enumerate() {
                    let start = if i == 0 || rest.starts_with('>') {
                        &prefix
                    } else {
                        &continuation
                    };
                    lines.push(format!("{body_indent}{start}{part}"));
                }
            } else {
                lines.push(format!("{body_indent}{prefix}{rendered}"));
            }
            continue;
        }
        let rendered = inline_render(&line, colors, "");
        push_body_line(&mut lines, body_indent, &rendered);
    }
    lines
}

pub(crate) fn diagnostic_text(line: &str) -> String {
    sanitize_decorated_line(line).replace('\t', "    ")
}

pub(crate) fn terminal_diagnostics() -> bool {
    decorations_enabled() && stderr_tty()
}

pub(crate) fn compact_stderr() -> bool {
    terminal_diagnostics() && !VERBOSE.load(Ordering::Relaxed)
}

pub(crate) fn fit_diagnostic(line: &str) -> String {
    match terminal_width(2) {
        Some(width) => truncate_visible(line, width.saturating_sub(1).max(1), "…"),
        None => line.to_string(),
    }
}

/// Format the CLI diagnostic only; keep the original error for logs and JSONL.
pub fn compact_run_error(mut err: crate::error::Error) -> crate::error::Error {
    if !compact_stderr() {
        return err;
    }
    let message = std::mem::take(&mut err.message);
    let (lines, omitted) = error_excerpt(&message, 5);
    // main adds the error prefix and source location after terminal cleanup.
    let prefix = visible_width(&stderr_error_line(&err.to_string()));
    let mut first = diagnostic_text(lines.first().copied().unwrap_or_default());
    if let Some(width) = terminal_width(2) {
        first = truncate_visible(&first, width.saturating_sub(prefix + 1).max(1), "…");
    }
    let mut out = vec![first];
    for line in lines.iter().skip(1) {
        out.push(fit_diagnostic(&format!(
            "    {}",
            stderr_red(&diagnostic_text(line))
        )));
    }
    if omitted > 0 {
        out.push(fit_diagnostic(&stderr_dim(&format!(
            "    {}",
            omitted_lines(omitted)
        ))));
    }
    err.message = out.join("\n");
    err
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

/// Whether standard colors may be used on stderr.
pub fn stderr_colors_enabled() -> bool {
    color_err()
}

/// Bold stderr text for interactive prompts.
pub fn stderr_bold(text: &str) -> String {
    paint(color_err(), "1", text)
}

/// Cyan stderr text for interactive prompts.
pub fn stderr_cyan(text: &str) -> String {
    paint(color_err(), "36", text)
}

/// Bold cyan stderr text for interactive prompts.
pub fn stderr_bold_cyan(text: &str) -> String {
    paint(color_err(), "1;36", text)
}

/// Yellow stderr text for interactive prompts.
pub fn stderr_yellow(text: &str) -> String {
    paint(color_err(), "33", text)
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

pub fn marker_tool_active() -> &'static str {
    if decorations_enabled() {
        "▸"
    } else {
        ">"
    }
}

pub fn marker_tool_ok() -> &'static str {
    if decorations_enabled() {
        "✓"
    } else {
        "ok"
    }
}

pub fn marker_tool_error() -> &'static str {
    if decorations_enabled() {
        "✗"
    } else {
        "x"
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

pub fn marker_return() -> &'static str {
    if decorations_enabled() {
        "↩"
    } else {
        "<-"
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
