//! Thread-safe, line/block-atomic console output for DFL.

use std::io::{self, Write};
use std::sync::Mutex;
use std::time::Duration;

static STDOUT_LOCK: Mutex<()> = Mutex::new(());
static STDERR_LOCK: Mutex<()> = Mutex::new(());

fn lock(mutex: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    let _guard = lock(&STDOUT_LOCK);
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let _ = handle.write_all(bytes);
    let _ = handle.flush();
}

pub fn stderr_line(line: &str) {
    let mut out = String::with_capacity(line.len() + 1);
    out.push_str(line);
    out.push('\n');
    let _guard = lock(&STDERR_LOCK);
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    let _ = handle.write_all(out.as_bytes());
    let _ = handle.flush();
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
}
