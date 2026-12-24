//! Thread-safe, line/block-atomic console output for DFL.
//!
//! Standard terminal colors are enabled on an interactive stdout unless
//! `NO_COLOR` is set or `TERM=dumb`. Unicode markers and the activity spinner
//! require an interactive terminal with `TERM` not `dumb` (they are not
//! affected by `NO_COLOR`). Piped output and JSONL mode use plain ASCII text
//! without escape sequences. Real text-mode runs on an interactive terminal
//! also maintain an OSC 2 terminal title that is cleared on completion.

use std::cell::Cell;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static STDERR_LOCK: Mutex<()> = Mutex::new(());

static NEXT_ACTIVITY: AtomicU64 = AtomicU64::new(1);
static NEXT_TITLE_RUN: AtomicU64 = AtomicU64::new(1);
static NEXT_TITLE_STEP: AtomicU64 = AtomicU64::new(1);
static VERBOSE: AtomicBool = AtomicBool::new(false);
const TITLE_MAX_CHARS: usize = 120;
const TITLE_OSC_PREFIX: &str = "\x1b]2;";
const TITLE_OSC_SUFFIX: &str = "\x1b\\";

thread_local! {
    static INDENT: Cell<usize> = const { Cell::new(0) };
}

struct Activity {
    id: u64,
    step: usize,
    agent: String,
    model: Option<String>,
    started: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatusUsage {
    pub total_tokens: u64,
    pub cost_total: f64,
    pub cost_reported: bool,
}

struct StatusFooter {
    workspace: String,
    branch: Option<String>,
    started: Instant,
    usage: StatusUsage,
}

struct TitleStep {
    id: u64,
    step: usize,
    agent: String,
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
    title_base: Option<String>,
    title_steps: Vec<TitleStep>,
    title_run_id: Option<u64>,
}

static STDOUT_STATE: Mutex<StdoutState> = Mutex::new(StdoutState {
    activities: Vec::new(),
    active_tools: Vec::new(),
    status_lines: 0,
    cursor_hidden: false,
    footer: None,
    ticker_started: false,
    title_base: None,
    title_steps: Vec::new(),
    title_run_id: None,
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

fn terminal_width(fd: i32) -> Option<usize> {
    terminal_size_for_fd(fd)
        .map(|(_, columns)| columns)
        .or_else(|| {
            env::var("COLUMNS")
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .filter(|width| *width > 0)
        })
}

fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if code < 0x20 || (0x7f..0xa0).contains(&code) {
        return 0;
    }
    if matches!(
        code,
        0x0300..=0x036f
            | 0x1ab0..=0x1aff
            | 0x1dc0..=0x1dff
            | 0x20d0..=0x20ff
            | 0xfe20..=0xfe2f
            | 0xfe00..=0xfe0f
            | 0x200b..=0x200f
            | 0x2060..=0x2064
    ) {
        return 0;
    }
    if matches!(
        code,
        0x1100..=0x115f
            | 0x2329..=0x232a
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd
    ) {
        return 2;
    }
    1
}

fn next_width(ch: char, column: usize) -> usize {
    if ch == '\t' {
        8 - (column % 8)
    } else {
        char_width(ch)
    }
}

fn visible_width(text: &str) -> usize {
    let mut width = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape(&mut chars);
        } else {
            width += next_width(ch, width);
        }
    }
    width
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        }
        Some(']') => {
            let mut previous_escape = false;
            for ch in chars.by_ref() {
                if ch == '\x07' || (previous_escape && ch == '\\') {
                    break;
                }
                previous_escape = ch == '\x1b';
            }
        }
        _ => {}
    }
}

fn truncate_visible(line: &str, width: usize, ellipsis: &str) -> String {
    if line.contains("\x1b]") || visible_width(line) <= width {
        return line.to_string();
    }
    let ellipsis_width = visible_width(ellipsis);
    if width <= ellipsis_width {
        return ellipsis.chars().take(width).collect();
    }
    let keep = width - ellipsis_width;
    let mut out = String::new();
    let mut used = 0usize;
    let mut had_escape = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            had_escape = true;
            match chars.next() {
                Some('[') => {
                    out.push('[');
                    for escape_char in chars.by_ref() {
                        out.push(escape_char);
                        if ('@'..='~').contains(&escape_char) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    out.push(']');
                    let mut previous_escape = false;
                    for escape_char in chars.by_ref() {
                        out.push(escape_char);
                        if escape_char == '\x07' || (previous_escape && escape_char == '\\') {
                            break;
                        }
                        previous_escape = escape_char == '\x1b';
                    }
                }
                Some(other) => out.push(other),
                None => {}
            }
            continue;
        }
        let char_width = next_width(ch, used);
        if char_width == 0 {
            out.push(ch);
            continue;
        }
        if used + char_width > keep {
            break;
        }
        out.push(ch);
        used += char_width;
    }
    out.push_str(ellipsis);
    if had_escape {
        out.push_str("\x1b[0m");
    }
    out
}

fn sgr_effects(body: &str) -> (bool, bool) {
    let mut resets = body.is_empty();
    let mut sets_style = false;
    let mut parameters = body.split(';');
    while let Some(parameter) = parameters.next() {
        if parameter.is_empty() || parameter == "0" {
            resets = true;
            continue;
        }
        let code = parameter.split(':').next().unwrap_or(parameter);
        if matches!(code, "38" | "48" | "58") && !parameter.contains(':') {
            sets_style = true;
            match parameters.next() {
                Some("5") => {
                    let _ = parameters.next();
                }
                Some("2") => {
                    for _ in 0..3 {
                        let _ = parameters.next();
                    }
                }
                Some(_) => {}
                None => {}
            }
            continue;
        }
        sets_style = true;
    }
    (resets, sets_style)
}

fn push_wrapped_chunk(
    lines: &mut Vec<String>,
    prefix: &str,
    current: &mut String,
    active_sgr: &str,
) {
    if current.is_empty() {
        return;
    }
    let mut chunk = std::mem::take(current);
    if !active_sgr.is_empty() && !chunk.ends_with("\x1b[0m") {
        chunk.push_str("\x1b[0m");
    }
    let mut line = String::with_capacity(prefix.len() + chunk.len());
    line.push_str(prefix);
    line.push_str(&chunk);
    lines.push(line);
    if !active_sgr.is_empty() {
        current.push_str(active_sgr);
    }
}

fn wrap_visible_line(line: &str, width: usize) -> Vec<String> {
    if width == 0 || line.contains("\x1b]") || visible_width(line) <= width {
        return vec![line.to_string()];
    }
    let mut prefix_end = 0usize;
    for (index, ch) in line.char_indices() {
        if ch == ' ' {
            prefix_end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    let raw_prefix = &line[..prefix_end];
    let mut prefix: String = raw_prefix.chars().take(width.saturating_sub(1)).collect();
    let mut prefix_width = prefix.chars().count();
    if prefix_width >= width {
        prefix.clear();
        prefix_width = 0;
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut active_sgr = String::new();
    let mut used = prefix_width;
    let mut chars = line[prefix_end..].chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            let mut sequence = String::from(ch);
            match chars.next() {
                Some('[') => {
                    sequence.push('[');
                    for escape_char in chars.by_ref() {
                        sequence.push(escape_char);
                        if ('@'..='~').contains(&escape_char) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    sequence.push(']');
                    let mut previous_escape = false;
                    for escape_char in chars.by_ref() {
                        sequence.push(escape_char);
                        if escape_char == '\x07' || (previous_escape && escape_char == '\\') {
                            break;
                        }
                        previous_escape = escape_char == '\x1b';
                    }
                }
                Some(other) => sequence.push(other),
                None => {}
            }
            if let Some(body) = sequence
                .strip_prefix("\x1b[")
                .and_then(|value| value.strip_suffix('m'))
            {
                let (resets, sets_style) = sgr_effects(body);
                if resets {
                    active_sgr.clear();
                }
                if sets_style {
                    active_sgr.push_str(&sequence);
                }
            }
            current.push_str(&sequence);
            continue;
        }
        let mut char_width = next_width(ch, used);
        if char_width > 0 && used + char_width > width {
            if used > prefix_width {
                push_wrapped_chunk(&mut lines, &prefix, &mut current, &active_sgr);
                used = prefix_width;
                char_width = next_width(ch, used);
            }
            while used + char_width > width && used == prefix_width && prefix_width > 0 {
                let overflow = (used + char_width - width).min(prefix_width);
                for _ in 0..overflow {
                    prefix.pop();
                }
                prefix_width -= overflow;
                used = prefix_width;
                char_width = next_width(ch, used);
            }
        }
        current.push(ch);
        used += char_width;
    }
    push_wrapped_chunk(&mut lines, &prefix, &mut current, &active_sgr);
    if lines.is_empty() {
        lines.push(line.to_string());
    }
    lines
}

fn collect_escape_sequence(
    first: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> String {
    let mut sequence = String::new();
    sequence.push(first);
    match chars.next() {
        Some('[') => {
            sequence.push('[');
            for escape_char in chars.by_ref() {
                sequence.push(escape_char);
                if ('@'..='~').contains(&escape_char) {
                    break;
                }
            }
        }
        Some(']') => {
            sequence.push(']');
            let mut previous_escape = false;
            for escape_char in chars.by_ref() {
                sequence.push(escape_char);
                if escape_char == '\x07' || (previous_escape && escape_char == '\\') {
                    break;
                }
                previous_escape = escape_char == '\x1b';
            }
        }
        Some(other) => sequence.push(other),
        None => {}
    }
    sequence
}

fn update_active_sgr(sequence: &str, active_sgr: &mut String) {
    if let Some(body) = sequence
        .strip_prefix("\x1b[")
        .and_then(|value| value.strip_suffix('m'))
    {
        let (resets, sets_style) = sgr_effects(body);
        if resets {
            active_sgr.clear();
        }
        if sets_style {
            active_sgr.push_str(sequence);
        }
    }
}

fn append_text_updating_sgr(text: &str, current: &mut String, active_sgr: &mut String) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            let sequence = collect_escape_sequence(ch, &mut chars);
            update_active_sgr(&sequence, active_sgr);
            current.push_str(&sequence);
        } else {
            current.push(ch);
        }
    }
}

fn whitespace_width(text: &str, column: usize) -> usize {
    let mut current = column;
    for ch in text.chars() {
        current += next_width(ch, current);
    }
    current - column
}

struct WrapUnit {
    sep: String,
    text: String,
    width: usize,
}

struct WordWrapState {
    lines: Vec<String>,
    prefix: String,
    prefix_width: usize,
    current: String,
    active_sgr: String,
    used: usize,
    line_empty: bool,
}

fn place_wrapped_word(text: &str, width: usize, state: &mut WordWrapState) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            let sequence = collect_escape_sequence(ch, &mut chars);
            update_active_sgr(&sequence, &mut state.active_sgr);
            state.current.push_str(&sequence);
            continue;
        }
        let mut char_width = next_width(ch, state.used);
        if char_width > 0 && state.used + char_width > width {
            if !state.line_empty {
                push_wrapped_chunk(
                    &mut state.lines,
                    &state.prefix,
                    &mut state.current,
                    &state.active_sgr,
                );
                state.used = state.prefix_width;
                state.line_empty = true;
                char_width = next_width(ch, state.used);
            }
            while state.line_empty
                && state.used + char_width > width
                && state.used == state.prefix_width
                && state.prefix_width > 0
            {
                let overflow = (state.used + char_width - width).min(state.prefix_width);
                for _ in 0..overflow {
                    state.prefix.pop();
                }
                state.prefix_width -= overflow;
                state.used = state.prefix_width;
                char_width = next_width(ch, state.used);
            }
        }
        state.current.push(ch);
        state.used += char_width;
        state.line_empty = false;
    }
}

fn wrap_visible_words(line: &str, width: usize) -> Vec<String> {
    if width == 0 || line.contains("\x1b]") || visible_width(line) <= width {
        return vec![line.to_string()];
    }
    let mut prefix_end = 0usize;
    for (index, ch) in line.char_indices() {
        if ch == ' ' {
            prefix_end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    let raw_prefix = &line[..prefix_end];
    let mut prefix: String = raw_prefix.chars().take(width.saturating_sub(1)).collect();
    let mut prefix_width = prefix.chars().count();
    if prefix_width >= width {
        prefix.clear();
        prefix_width = 0;
    }

    let rest = &line[prefix_end..];
    let mut units: Vec<WrapUnit> = Vec::new();
    let mut sep = String::new();
    let mut leading_escapes = String::new();
    let mut unit_sep = String::new();
    let mut unit_text = String::new();
    let mut in_word = false;
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            let sequence = collect_escape_sequence(ch, &mut chars);
            if in_word {
                unit_text.push_str(&sequence);
            } else {
                leading_escapes.push_str(&sequence);
            }
            continue;
        }
        if ch.is_whitespace() {
            if in_word {
                let width = visible_width(&unit_text);
                units.push(WrapUnit {
                    sep: std::mem::take(&mut unit_sep),
                    text: std::mem::take(&mut unit_text),
                    width,
                });
                in_word = false;
            }
            sep.push(ch);
            continue;
        }
        if !in_word {
            in_word = true;
            unit_sep = std::mem::take(&mut sep);
            unit_text = std::mem::take(&mut leading_escapes);
        }
        unit_text.push(ch);
    }
    if in_word {
        let width = visible_width(&unit_text);
        units.push(WrapUnit {
            sep: std::mem::take(&mut unit_sep),
            text: std::mem::take(&mut unit_text),
            width,
        });
    }
    if !leading_escapes.is_empty() {
        if let Some(last) = units.last_mut() {
            last.text.push_str(&leading_escapes);
        }
    }
    let trailing_whitespace = sep;

    let mut state = WordWrapState {
        lines: Vec::new(),
        prefix,
        prefix_width,
        current: String::new(),
        active_sgr: String::new(),
        used: prefix_width,
        line_empty: true,
    };

    for unit in units {
        let mut sep: Option<&str> = Some(&unit.sep);
        if !state.line_empty {
            let sep_w = whitespace_width(&unit.sep, state.used);
            if state.used + sep_w + unit.width > width {
                push_wrapped_chunk(
                    &mut state.lines,
                    &state.prefix,
                    &mut state.current,
                    &state.active_sgr,
                );
                state.used = state.prefix_width;
                state.line_empty = true;
                sep = None;
            }
        }
        if let Some(sep_text) = sep {
            if !sep_text.is_empty() {
                let sep_w = whitespace_width(sep_text, state.used);
                state.current.push_str(sep_text);
                state.used += sep_w;
                state.line_empty = false;
            }
        }
        let remaining = width.saturating_sub(state.used);
        if unit.width <= remaining {
            append_text_updating_sgr(&unit.text, &mut state.current, &mut state.active_sgr);
            state.used += unit.width;
            state.line_empty = false;
        } else {
            place_wrapped_word(&unit.text, width, &mut state);
        }
    }
    if !trailing_whitespace.is_empty() {
        place_wrapped_word(&trailing_whitespace, width, &mut state);
    }
    if !state.line_empty {
        push_wrapped_chunk(
            &mut state.lines,
            &state.prefix,
            &mut state.current,
            &state.active_sgr,
        );
    }
    if state.lines.is_empty() {
        state.lines.push(line.to_string());
    }
    state.lines
}

fn wrap_output_block(block: &str, width: usize) -> String {
    let mut out = String::with_capacity(block.len());
    for (line_index, line) in block.split('\n').enumerate() {
        if line_index > 0 {
            out.push('\n');
        }
        for (part_index, part) in wrap_visible_line(line, width).iter().enumerate() {
            if part_index > 0 {
                out.push('\n');
            }
            out.push_str(part);
        }
    }
    out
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

fn fit_output_lines(text: &str) -> String {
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

fn decorations_for(tty: bool, term: Option<&str>) -> bool {
    tty && term != Some("dumb")
}

fn title_enabled_for(text_mode: bool, tty: bool, term: Option<&str>) -> bool {
    text_mode && decorations_for(tty, term)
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

/// Whether transient live tool previews may be redrawn on stdout.
pub fn live_output_enabled() -> bool {
    decorations_enabled()
}

/// Whether a text-mode run may update the terminal title on stdout.
pub fn title_enabled(text_mode: bool) -> bool {
    let term = term_value();
    title_enabled_for(text_mode, stdout_tty(), term.as_deref())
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

pub fn bold_yellow(text: &str) -> String {
    paint(color_out(), "1;33", text)
}

/// Renders the final agent response block for text mode. On decorated TTYs
/// (TTY stdout with `TERM` not `dumb`) this returns a prominent Markdown-styled
/// block; otherwise it preserves the legacy plain `final:` layout.
pub fn final_response_block(text: &str, indent: &str, step: usize, agent: &str) -> String {
    let wrap_width = if VERBOSE.load(Ordering::Relaxed) || !stdout_tty() {
        None
    } else {
        terminal_width(1).map(|width| width.max(1))
    };
    final_response_block_with(
        text,
        indent,
        step,
        agent,
        decorations_enabled(),
        color_out(),
        wrap_width,
    )
}

pub fn agent_label(name: &str, agent: &str) -> String {
    if name == agent {
        agent.to_string()
    } else {
        format!("{name} ({agent})")
    }
}

/// Saved leaves have an ordinal but no reliable agent or execution step ID.
pub fn saved_output_block(text: &str, ordinal: usize) -> String {
    let width = if VERBOSE.load(Ordering::Relaxed) {
        None
    } else {
        terminal_width(1)
    };
    decorated_response_block(text, "", &format!("◆ Output {ordinal}"), color_out(), width)
}

fn final_response_block_with(
    text: &str,
    indent: &str,
    step: usize,
    agent: &str,
    decorated: bool,
    colors: bool,
    wrap_width: Option<usize>,
) -> String {
    if !decorated {
        let mut block_lines = vec![format!("{indent}  final:")];
        for line in text.lines() {
            let body = format!("{indent}    {line}");
            match wrap_width {
                Some(width) => block_lines.extend(wrap_visible_words(&body, width)),
                None => block_lines.push(body),
            }
        }
        return block_lines.join("\n");
    }
    let header_text = format!("◆ final  step {step}  {}", sanitize_decorated_line(agent));
    decorated_response_block(text, indent, &header_text, colors, wrap_width)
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

mod table;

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

/// Pick the first useful error and its context, or the tail for unstructured text.
pub(crate) fn error_excerpt(text: &str, limit: usize) -> (Vec<&str>, usize) {
    let lines: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() <= limit {
        return (lines, 0);
    }
    let start = lines
        .iter()
        .position(|line| {
            let lower = line.to_ascii_lowercase();
            ["error", "failed", "fatal", "exception", "panic"]
                .iter()
                .any(|word| lower.contains(word))
        })
        .unwrap_or(lines.len() - limit);
    let shown = &lines[start..(start + limit).min(lines.len())];
    (shown.to_vec(), lines.len() - shown.len())
}

pub(crate) fn omitted_lines(n: usize) -> String {
    format!("… {n} more {}", if n == 1 { "line" } else { "lines" })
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

fn fit_diagnostic(line: &str) -> String {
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

/// Registers a running agent activity. The returned guard removes it on drop.
pub fn start_activity(step: usize, agent: &str, model: Option<&str>) -> ActivityGuard {
    let id = NEXT_ACTIVITY.fetch_add(1, Ordering::Relaxed);
    let mut state = lock_stdout_state();
    state.activities.push(Activity {
        id,
        step,
        agent: agent.to_string(),
        model: model.filter(|value| !value.is_empty()).map(str::to_string),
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

/// Only use task-like inputs, never arbitrary parameter values.
pub fn workflow_title(
    file: &std::path::Path,
    params: &crate::ast::Params,
    declared: &[crate::ast::ParamSpec],
) -> String {
    // Leave room for the task, status and at least 27 activity characters.
    let mut title = title_part(&file.file_stem().unwrap_or_default().to_string_lossy(), 35);
    for key in ["prompt", "question", "task"] {
        let value = params
            .get(key)
            .or_else(|| declared.iter().find(|p| p.name == key)?.default.as_ref());
        let Some(value) = value else { continue };
        let preview = title_part(value, 50);
        if !preview.is_empty() {
            title.push_str(" · ");
            title.push_str(&preview);
            break;
        }
    }
    title
}

fn format_step_title(base: &str, steps: &[(usize, &str)]) -> String {
    match steps.len() {
        0 => base.to_string(),
        n @ 1..=3 => {
            let budget = TITLE_MAX_CHARS.saturating_sub(base.chars().count() + 3 * n);
            let labels = steps
                .iter()
                .map(|(_, label)| title_part(label, budget / n))
                .collect::<Vec<_>>();
            format!("{base} · {}", labels.join(" + "))
        }
        n => format!("{base} · {n} parallel"),
    }
}

fn sanitize_title(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(TITLE_MAX_CHARS)
        .collect()
}

fn encode_title_osc(title: &str) -> String {
    let sanitized = sanitize_title(title);
    format!("{TITLE_OSC_PREFIX}{sanitized}{TITLE_OSC_SUFFIX}")
}

fn current_run_title(state: &StdoutState) -> Option<String> {
    let base = state.title_base.as_ref()?;
    let mut steps: Vec<(usize, &str)> = state
        .title_steps
        .iter()
        .map(|step| (step.step, step.agent.as_str()))
        .collect();
    steps.sort_unstable_by_key(|(step, _)| *step);
    Some(format_step_title(base, &steps))
}

fn write_title_sequence(bytes: &[u8]) {
    #[cfg(not(test))]
    write_stdout_raw(bytes);
    #[cfg(test)]
    let _ = bytes;
}

fn write_state_title(state: &StdoutState) {
    if let Some(title) = current_run_title(state) {
        let sequence = encode_title_osc(&title);
        write_title_sequence(sequence.as_bytes());
    }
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
    state.title_base = Some(title.to_owned());
    state.title_steps.clear();
    write_state_title(&state);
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
        state.title_base = None;
        state.title_steps.clear();
        write_title_sequence(b"\x1b]2;\x1b\\");
    }
}

/// Registers an active step in the terminal title. The step is removed on
/// drop; guards created after a run ended or while disabled are no-ops.
pub fn begin_step_title(enabled: bool, step: usize, agent: &str) -> TitleStepGuard {
    if !enabled {
        return TitleStepGuard { id: None };
    }
    let mut state = lock_stdout_state();
    if state.title_base.is_none() {
        return TitleStepGuard { id: None };
    }
    let id = NEXT_TITLE_STEP.fetch_add(1, Ordering::Relaxed);
    state.title_steps.push(TitleStep {
        id,
        step,
        agent: agent.to_string(),
    });
    write_state_title(&state);
    TitleStepGuard { id: Some(id) }
}

pub struct TitleStepGuard {
    id: Option<u64>,
}

impl Drop for TitleStepGuard {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let mut state = lock_stdout_state();
        let previous_len = state.title_steps.len();
        state.title_steps.retain(|step| step.id != id);
        if state.title_steps.len() == previous_len || state.title_base.is_none() {
            return;
        }
        write_state_title(&state);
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

fn render_spinner_line(state: &StdoutState) -> String {
    let elapsed = state
        .activities
        .first()
        .map(|activity| activity.started.elapsed())
        .unwrap_or_default();
    let frame = SPINNER_FRAMES[(elapsed.as_millis() / 100) as usize % SPINNER_FRAMES.len()];
    let frame = cyan(frame);
    if state.activities.len() == 1 {
        let activity = &state.activities[0];
        let mut line = format!(
            "{frame} {} {}  {}",
            dim("step"),
            bold(&activity.step.to_string()),
            cyan(&activity.agent),
        );
        if let Some(model) = &activity.model {
            line.push_str(&format!("  {}", cyan(model)));
        }
        line.push_str(&format!(
            "  {}",
            format_elapsed_short(activity.started.elapsed())
        ));
        line
    } else {
        let parts: Vec<String> = state
            .activities
            .iter()
            .map(|activity| {
                let mut part = parallel_label(
                    activity.step,
                    &format!("{} {}", activity.step, activity.agent),
                );
                if let Some(model) = &activity.model {
                    part.push_str(&format!("  {}", cyan(model)));
                }
                part.push_str(&format!(
                    "  {}",
                    format_elapsed_short(activity.started.elapsed())
                ));
                part
            })
            .collect();
        format!("{frame} {}", parts.join(&dim(" · ")))
    }
}

fn render_footer_line(footer: &StatusFooter) -> String {
    let separator = format!("  {}  ", dim("·"));
    let mut line = dim(if crate::cancel::interactive() {
        "Esc pause · Ctrl+C stop"
    } else {
        "Ctrl+C interrupt"
    });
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
    line.push_str(&format_elapsed_short(footer.started.elapsed()));
    if footer.usage.total_tokens > 0 {
        line.push_str(&separator);
        line.push_str(&format!("{} tok", format_count(footer.usage.total_tokens)));
    }
    if footer.usage.cost_reported {
        line.push_str(&separator);
        line.push_str(&format_cost(footer.usage.cost_total));
    }
    line
}

fn render_status_lines(state: &StdoutState) -> Vec<String> {
    let mut lines = vec![fit_output_line(&render_spinner_line(state))];
    if let Some(footer) = &state.footer {
        lines.push(fit_output_line(&render_footer_line(footer)));
    }
    lines
}

fn write_stdout_raw(bytes: &[u8]) {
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

    fn strip_sgr(text: &str) -> String {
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
                    total_tokens: 12_300,
                    cost_total: 0.0123,
                    cost_reported: true,
                },
            }),
            ticker_started: false,
            title_base: None,
            title_steps: Vec::new(),
            title_run_id: None,
        };
        let lines = render_status_lines(&state);
        assert_eq!(lines.len(), 2, "{lines:?}");
        let spinner = strip_sgr(&lines[0]);
        assert!(spinner.contains("step 1"), "{spinner:?}");
        assert!(spinner.contains("writer"), "{spinner:?}");
        assert!(spinner.contains("deepseek-v4.1-flash"), "{spinner:?}");
        let footer = strip_sgr(&lines[1]);
        assert!(footer.contains("Ctrl+C interrupt"), "{footer:?}");
        assert!(footer.contains("~/code/dfl  main"), "{footer:?}");
        assert!(footer.contains("2m14s"), "{footer:?}");
        assert!(footer.contains("12.3k tok"), "{footer:?}");
        assert!(footer.contains("$0.012"), "{footer:?}");
        assert!(!footer.contains("run "), "{footer:?}");
        let empty = StdoutState {
            footer: None,
            ..state
        };
        assert_eq!(render_status_lines(&empty).len(), 1);
    }

    #[test]
    fn footer_omits_missing_branch_and_usage() {
        let footer = StatusFooter {
            workspace: "~/code/dfl".to_string(),
            branch: None,
            started: Instant::now(),
            usage: StatusUsage::default(),
        };
        let line = strip_sgr(&render_footer_line(&footer));
        assert_eq!(line, "Ctrl+C interrupt  ·  ~/code/dfl  ·  0s");
    }

    #[test]
    fn spinner_omits_missing_model() {
        let state = StdoutState {
            activities: vec![Activity {
                id: 1,
                step: 2,
                agent: "writer".to_string(),
                model: None,
                started: Instant::now(),
            }],
            active_tools: Vec::new(),
            status_lines: 0,
            cursor_hidden: false,
            footer: None,
            ticker_started: false,
            title_base: None,
            title_steps: Vec::new(),
            title_run_id: None,
        };
        let line = strip_sgr(&render_spinner_line(&state));
        assert!(line.contains("step 2  writer  0s"), "{line:?}");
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

    fn reset_title_state() {
        let mut state = lock_stdout_state();
        state.title_base = None;
        state.title_steps.clear();
        state.title_run_id = None;
    }

    fn current_title_snapshot() -> Option<String> {
        let state = lock_stdout_state();
        current_run_title(&state)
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
    fn title_uses_task_inputs_and_compact_parallel_labels() {
        let path = std::path::Path::new("/repo/research.dfl");
        let mut params = crate::ast::Params::new();
        params.insert("token".into(), "private".into());
        assert_eq!(workflow_title(path, &params, &[]), "research");
        params.insert("task".into(), "other".into());
        params.insert("question".into(), "  How\n  does it work?  ".into());
        params.insert("prompt".into(), " ".into());
        assert_eq!(
            workflow_title(path, &params, &[]),
            "research · How does it work?"
        );
        for n in [49, 50, 51] {
            params.insert("prompt".into(), "界".repeat(n));
            let title = workflow_title(path, &params, &[]);
            assert_eq!(
                title.strip_prefix("research · ").unwrap().chars().count(),
                n.min(50)
            );
            assert_eq!(title.ends_with('…'), n > 50);
        }
        let long = format!(
            "▶ {}",
            workflow_title(std::path::Path::new(&"a".repeat(125)), &params, &[])
        );
        let active = format_step_title(&long, &[(1, "analyst")]);
        assert!(active.ends_with(" · analyst"));
        assert!(active.chars().count() <= TITLE_MAX_CHARS);
        let steps = [(1, "a"), (2, "b"), (3, "c"), (4, "d")];
        assert_eq!(
            format_step_title("▶ research", &steps[..3]),
            "▶ research · a + b + c"
        );
        assert_eq!(
            format_step_title("▶ research", &steps),
            "▶ research · 4 parallel"
        );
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
    fn title_tracks_parallel_steps_deterministically() {
        let _lock = lock_title_tests();
        reset_title_state();
        let run = begin_run_title(true, "▶ r1");
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r1"));

        let first = begin_step_title(true, 1, "alpha");
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r1 · alpha"));
        let second = begin_step_title(true, 2, "beta");
        assert_eq!(
            current_title_snapshot().as_deref(),
            Some("▶ r1 · alpha + beta")
        );

        drop(first);
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r1 · beta"));
        drop(second);
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r1"));

        drop(run);
        assert_eq!(current_title_snapshot(), None);
        {
            let state = lock_stdout_state();
            assert!(state.title_base.is_none());
            assert!(state.title_steps.is_empty());
            assert!(state.title_run_id.is_none());
        }
    }

    #[test]
    fn title_stale_guards_are_noops_after_run_changes() {
        let _lock = lock_title_tests();
        reset_title_state();
        let old_run = begin_run_title(true, "▶ r1");
        let old_step = begin_step_title(true, 1, "old");
        let new_run = begin_run_title(true, "▶ r2");

        drop(old_run);
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r2"));
        drop(old_step);
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r2"));

        drop(new_run);
        assert_eq!(current_title_snapshot(), None);
    }

    #[test]
    fn title_disabled_guards_do_not_change_state() {
        let _lock = lock_title_tests();
        reset_title_state();
        let disabled_run = begin_run_title(false, "▶ ignored");
        let disabled_step = begin_step_title(false, 1, "ignored");
        assert_eq!(current_title_snapshot(), None);
        drop(disabled_step);
        drop(disabled_run);
        assert_eq!(current_title_snapshot(), None);

        let run = begin_run_title(true, "▶ r3");
        let disabled_step = begin_step_title(false, 1, "ignored");
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r3"));
        drop(disabled_step);
        assert_eq!(current_title_snapshot().as_deref(), Some("▶ r3"));
        drop(run);
        assert_eq!(current_title_snapshot(), None);
    }

    #[test]
    fn final_block_legacy_layout_is_byte_identical() {
        let text = "# Title\n**bold** and `code`";
        let block = final_response_block_with(text, "", 2, "writer", false, false, None);
        assert_eq!(block, "  final:\n    # Title\n    **bold** and `code`");
        assert!(!block.contains('\x1b'));
        let nested = final_response_block_with("line", "    ", 1, "a", false, false, None);
        assert_eq!(nested, "      final:\n        line");
    }

    #[test]
    fn final_block_decorated_with_colors_renders_markdown() {
        let text =
            "# Heading\nThis is **bold** and *italic* and `code` and [link](https://x.test).";
        let block = final_response_block_with(text, "", 2, "writer", true, true, None);
        assert!(
            block.starts_with("\n  \x1b[1;36m◆ final  step 2  writer\x1b[0m\n"),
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
            block.starts_with("\n  ◆ final  step 3  worker\n"),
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
        assert_eq!(single, "\n  ◆ final  step 1  a\n    single\n\n");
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
        assert_eq!(block, "  final:\n    alpha beta\n    gamma\n    delta");
        assert!(!block.contains('\x1b'));
    }

    #[test]
    fn final_block_decorated_with_width_wraps_body_and_structure() {
        let text = "one two three four five six\n- item with several words here\n> quoted words that should wrap\n```\nlet value = alpha beta gamma delta;\n```";
        let width = 24;
        let block = final_response_block_with(text, "", 1, "a", true, false, Some(width));
        assert!(block.starts_with("\n  ◆ final  step 1  a\n"), "{block:?}");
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
            block.contains(&format!("  ◆ final  step 1  {agent}\n")),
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
        assert!(block.starts_with("\n  \x1b[1;36m◆ final  step 1  a\x1b[0m\n"));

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
