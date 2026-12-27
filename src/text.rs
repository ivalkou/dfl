//! Stateless presentation helpers for text layout, ANSI width, and formatting.
//!
//! This leaf module only transforms strings and numbers. It has no terminal,
//! environment, I/O, or shared state dependencies.

use std::time::Duration;

pub fn char_width(ch: char) -> usize {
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

pub fn visible_width(text: &str) -> usize {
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

pub(crate) fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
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

pub fn truncate_visible(line: &str, width: usize, ellipsis: &str) -> String {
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

pub fn wrap_visible_line(line: &str, width: usize) -> Vec<String> {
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

pub(crate) fn collect_escape_sequence(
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

pub fn wrap_visible_words(line: &str, width: usize) -> Vec<String> {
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

pub(crate) fn wrap_output_block(block: &str, width: usize) -> String {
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

pub(crate) fn paint(enabled: bool, code: &str, text: &str) -> String {
    if enabled {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn agent_label(name: &str, agent: &str) -> String {
    if name == agent {
        agent.to_string()
    } else {
        format!("{name} ({agent})")
    }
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
