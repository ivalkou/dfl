use super::{inline_render, sanitize_decorated_line};
use crate::text::{paint, visible_width, wrap_visible_words};

fn cells(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut code = false;
    let mut chars = line.strip_prefix('|').unwrap_or(line).chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => cell.push(chars.next().unwrap()),
            '`' => {
                code = !code;
                cell.push(ch);
            }
            '|' if !code => row.push(std::mem::take(&mut cell)),
            '\t' => cell.push(' '),
            _ => cell.push(ch),
        }
    }
    if !cell.is_empty() || !line.ends_with('|') {
        row.push(cell);
    }
    (row.len() >= 2 || (row.len() == 1 && line.starts_with('|') && line.ends_with('|')))
        .then_some(row)
}

// Only consume the separator after validating both rows.
pub(super) fn render(
    header: &str,
    input: &mut std::iter::Peekable<std::str::Lines<'_>>,
    colors: bool,
    width: Option<usize>,
) -> Option<Vec<String>> {
    let separator = input.peek()?.trim();
    if !separator.contains('|') || !separator.contains('-') {
        return None;
    }
    let markers = cells(separator)?;
    let header = cells(header)?;
    let count = header.len();
    if markers.len() != count || count > 64 {
        return None;
    }
    let mut align = Vec::new();
    for marker in markers {
        let marker = marker.trim();
        let left = marker.strip_prefix(':');
        let rest = left.unwrap_or(marker);
        let right = rest.strip_suffix(':');
        let rule = right.unwrap_or(rest);
        if rule.is_empty() || !rule.bytes().all(|b| b == b'-') {
            return None;
        }
        align.push((left.is_some(), right.is_some()));
    }
    // Account for two spaces per cell and the vertical borders.
    let budget = width.unwrap_or(usize::MAX).saturating_sub(3 * count + 1);
    input.next();
    let mut rows = vec![header];
    while let Some(line) = input.peek().filter(|s| s.contains('|')) {
        if super::parse_opening_fence(line.trim_start()).is_some() {
            break;
        }
        let Some(row) = cells(line).filter(|r| r.len() == count) else {
            break;
        };
        rows.push(row);
        input.next();
    }
    let mut widths = vec![2; count];
    for (i, row) in rows.iter_mut().enumerate() {
        for (cell, size) in row.iter_mut().zip(&mut widths) {
            *cell = inline_render(
                &sanitize_decorated_line(cell.trim()),
                colors,
                if i == 0 { "1;36" } else { "" },
            );
            *size = (*size).max(visible_width(cell));
        }
    }
    // One huge label or cell must not multiply the output size by the row count.
    let stacked = widths.iter().map(|&w| w.min(8)).sum::<usize>() > budget;
    let repeated = if stacked {
        rows[0].iter().map(String::len).sum::<usize>()
    } else {
        widths.iter().sum::<usize>().min(budget)
    };
    let content = rows.iter().flatten().map(String::len).sum::<usize>();
    if repeated.saturating_mul(rows.len()) > content.saturating_mul(16).max(65536) {
        return Some(
            rows.iter()
                .map(|row| format!("| {} |", row.join(" | ")))
                .collect(),
        );
    }
    // Avoid splitting prose into fragments just to keep the grid.
    if stacked {
        let mut lines = Vec::new();
        if rows.len() == 1 {
            return Some(rows.remove(0));
        }
        for row in &rows[1..] {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            for (label, value) in rows[0].iter().zip(row) {
                lines.push(format!("{label}: {value}"));
            }
        }
        return Some(lines);
    }
    // Give short columns their natural width before sharing the rest.
    let mut order: Vec<_> = (0..count).collect();
    order.sort_unstable_by_key(|&i| widths[i]);
    let mut remaining = budget;
    for (pos, i) in order.into_iter().enumerate() {
        widths[i] = widths[i].min(remaining / (count - pos));
        remaining -= widths[i];
    }
    let rule = |start: &str, joint: &str, end: &str| {
        let spans: Vec<_> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        paint(colors, "2", &format!("{start}{}{end}", spans.join(joint)))
    };
    let bar = paint(colors, "2", "│");
    let mut lines = vec![rule("┌", "┬", "┐")];
    let last = rows.len() - 1;
    let multiline = rows[1..]
        .iter()
        .flatten()
        .zip(widths.iter().cycle())
        .any(|(s, &w)| visible_width(s) > w);
    for (index, row) in rows.into_iter().enumerate() {
        let parts: Vec<_> = row
            .iter()
            .zip(&widths)
            .map(|(s, &w)| wrap_visible_words(s, w))
            .collect();
        for n in 0..parts.iter().map(Vec::len).max().unwrap_or(0) {
            let mut line = bar.clone();
            for i in 0..count {
                let value = parts[i].get(n).map_or("", String::as_str);
                let padding = widths[i].saturating_sub(visible_width(value));
                let left = match align[i] {
                    (true, true) => padding / 2,
                    (false, true) => padding,
                    _ => 0,
                };
                line.push_str(&" ".repeat(left + 1));
                line.push_str(value);
                line.push_str(&" ".repeat(padding - left + 1));
                line.push_str(&bar);
            }
            lines.push(line);
        }
        if index < last && (index == 0 || multiline) {
            lines.push(rule("├", "┼", "┤"));
        }
    }
    lines.push(rule("└", "┴", "┘"));
    Some(lines)
}
