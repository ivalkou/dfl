//! Console output format selection and JSON event emission.
//!
//! `OutputFormat::Text` keeps the existing human-readable console output;
//! `OutputFormat::Jsonl` turns every emitted console event into a single-line
//! JSON object (NDJSON) on stdout.

use crate::console;
use crate::error::{Error, Result};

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
    console::stdout_jsonl(&event());
}

/// Emits a single console line: `text` in text mode, or the JSON object
/// returned by `event` as one NDJSON line in `jsonl` mode.
pub fn emit_line(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => console::stdout_line(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

/// Emits a console block (possibly multi-line): `text` in text mode, or the
/// JSON object returned by `event` as one NDJSON line in `jsonl` mode.
pub fn emit_block(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => console::stdout_block(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

/// Like [`emit_block`], but text-mode long lines are wrapped to the terminal
/// width instead of truncated (used for tool blocks).
pub fn emit_wrapped_block(format: OutputFormat, text: &str, event: impl FnOnce() -> String) {
    match format {
        OutputFormat::Text => console::stdout_wrapped_block(text),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
}

/// Like [`emit_block`], but text-mode lines are not truncated to the terminal
/// width (used for full agent responses).
pub fn emit_unlimited_block(
    format: OutputFormat,
    text: impl FnOnce() -> console::ReportBlock,
    event: impl FnOnce() -> String,
) {
    match format {
        OutputFormat::Text => text().emit(),
        OutputFormat::Jsonl => emit_jsonl(event),
        OutputFormat::Exec => {}
    }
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
