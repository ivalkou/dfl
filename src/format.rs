//! Format reader forms without evaluating workflows or loading settings.
use crate::error::{Error, Result};
use crate::sexp::{parse, Sexp, SexpKind};

pub const DEFAULT_WIDTH: usize = 80;

pub fn format_source(source: &str) -> Result<String> {
    format_with_width(source, DEFAULT_WIDTH)
}

pub fn format_with_width(source: &str, width: usize) -> Result<String> {
    if width == 0 {
        return Err(Error::parse("format width must be positive", None));
    }
    let forms = parse(source)?;
    // The reader reports character offsets, not byte offsets. Only gaps between
    // siblings can contain comments; never scan string contents for semicolons.
    let printer = Printer {
        source: source.chars().collect(),
        width,
    };
    let mut result = String::new();
    let mut end = 0;
    for form in &forms {
        printer.gap(&mut result, end, form.span.start, 0, true);
        result.push_str(&printer.render(form, 0));
        end = form.span.end;
    }
    printer.gap(&mut result, end, printer.source.len(), 0, true);
    result.truncate(result.trim_end().len());
    if !result.is_empty() {
        result.push('\n');
    }
    if !same_values(&forms, &parse(&result)?) {
        return Err(Error::parse("formatting would change the program", None));
    }
    Ok(result)
}

fn same_values(a: &[Sexp], b: &[Sexp]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| match (&a.kind, &b.kind) {
            (SexpKind::List(x), SexpKind::List(y)) => same_values(x, y),
            (x, y) => x == y,
        })
}

fn quoted(value: &str) -> String {
    let mut text = String::from("\"");
    for c in value.chars() {
        match c {
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            '\0' => text.push_str("\\0"),
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            _ => text.push(c),
        }
    }
    text.push('"');
    text
}

fn block(value: &str) -> bool {
    value.trim_end_matches('\n').contains('\n')
        && !value.contains(['\r', '\0'])
        && !value
            .lines()
            .any(|line| line.trim_start_matches([' ', '\t']).starts_with("\"\"\""))
}

fn string(value: &str, col: usize, target: usize) -> String {
    if block(value) {
        let pad = " ".repeat(col);
        let mut text = String::from("\"\"\"\n");
        for line in value.split('\n') {
            if !line.is_empty() {
                text.push_str(&pad);
                text.push_str(line);
            }
            text.push('\n');
        }
        return format!("{text}{pad}\"\"\"");
    }
    // Break only after spaces. A continuation discards following indentation,
    // so keep the entire run of spaces before the backslash.
    let escaped = quoted(value);
    let mut out = String::new();
    let mut width = col;
    for chunk in escaped.split_inclusive(' ') {
        let len = chunk.chars().count();
        if chunk != " " && width > col && width + len >= target {
            out.push_str("\\\n");
            out.push_str(&" ".repeat(col + 1));
            width = col + 1;
        }
        out.push_str(chunk);
        width += len;
    }
    out
}

struct Printer {
    source: Vec<char>,
    width: usize,
}

impl Printer {
    fn gap(&self, out: &mut String, start: usize, end: usize, indent: usize, blank: bool) {
        let pad = " ".repeat(indent);
        let gap: String = self.source[start..end].iter().collect();
        let follows_form = !out.is_empty();
        let mut previous = None;
        for (i, line) in gap.split('\n').enumerate() {
            let comment = line.trim();
            if comment.is_empty() {
                continue;
            }
            if i == 0 && !out.is_empty() {
                out.push(' ');
            } else {
                if !out.is_empty() {
                    out.push('\n');
                    if previous.map_or(blank, |n| i > n + 1) {
                        out.push('\n');
                    }
                }
                out.push_str(&pad);
            }
            out.push_str(comment);
            previous = Some(i);
        }
        if !out.is_empty() {
            out.push('\n');
            if blank && follows_form && (previous.is_none() || previous == Some(0)) {
                out.push('\n');
            }
        }
        out.push_str(&pad);
    }

    // A flat rendition is possible only when the entire subtree fits and
    // contains neither comments nor block strings.
    fn flat(&self, form: &Sexp, room: usize) -> Option<String> {
        let text = match &form.kind {
            SexpKind::List(items) => {
                let mut left = room.checked_sub(2)?;
                let mut out = String::from("(");
                let mut end = form.span.start + 1;
                for (i, item) in items.iter().enumerate() {
                    if self.source[end..item.span.start].contains(&';') {
                        return None;
                    }
                    if i != 0 {
                        left = left.checked_sub(1)?;
                        out.push(' ');
                    }
                    let child = self.flat(item, left)?;
                    left -= child.chars().count();
                    out.push_str(&child);
                    end = item.span.end;
                }
                if self.source[end..form.span.end - 1].contains(&';') {
                    return None;
                }
                out.push(')');
                out
            }
            SexpKind::String(s) if block(s) => return None,
            SexpKind::String(s) => quoted(s),
            _ => self.source[form.span.start..form.span.end].iter().collect(),
        };
        (text.chars().count() <= room).then_some(text)
    }

    fn render(&self, form: &Sexp, col: usize) -> String {
        if let Some(flat) = self.flat(form, self.width.saturating_sub(col)) {
            return flat;
        }
        match &form.kind {
            SexpKind::String(value) => string(value, col, self.width),
            SexpKind::List(items) => self.list(form, items, col),
            _ => self.source[form.span.start..form.span.end].iter().collect(),
        }
    }

    fn list(&self, form: &Sexp, items: &[Sexp], col: usize) -> String {
        let head = items.first().and_then(Sexp::symbol);
        let mut out = String::from("(");
        let mut end = form.span.start + 1;
        let mut column = col + 1;
        for (i, item) in items.iter().enumerate() {
            let key = i.checked_sub(1).and_then(|j| items[j].keyword());
            let keyword = item.keyword();
            let has_comment = self.source[end..item.span.start].contains(&';');
            let header = match head {
                Some("agent" | "adapter" | "dfl" | "set") => i == 1,
                Some("run" | "bash" | "run-file") => i <= 2 && item.symbol().is_some(),
                _ => false,
            };
            let indent = col
                + if head.is_none() {
                    1
                } else if key.is_some() {
                    4
                } else {
                    2
                };
            let inline_value = key.is_some()
                && (self
                    .flat(item, self.width.saturating_sub(column + 1))
                    .is_some()
                    || (matches!(&item.kind, SexpKind::List(xs) if xs.first().and_then(Sexp::symbol).is_none())
                        && column + 1 < self.width / 2));
            let inline = !has_comment && (i == 0 || header || inline_value);
            if inline {
                if i > 0 {
                    out.push(' ');
                    column += 1;
                }
            } else {
                let blank = i > 1
                    && matches!(head, Some("until" | "parallel" | "seq"))
                    && key.is_none()
                    && keyword.is_none();
                self.gap(&mut out, end, item.span.start, indent, blank);
                column = indent;
            }
            let rendered = self.render(item, column);
            if let Some((_, last)) = rendered.rsplit_once('\n') {
                column = last.chars().count();
            } else {
                column += rendered.chars().count();
            }
            out.push_str(&rendered);
            end = item.span.end;
        }
        if self.source[end..form.span.end - 1].contains(&';') {
            self.gap(&mut out, end, form.span.end - 1, col + 2, false);
            out.truncate(out.len() - 2);
        }
        out.push(')');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stable(source: &str) -> String {
        let formatted = format_source(source).unwrap();
        assert_eq!(format_source(&formatted).unwrap(), formatted);
        formatted
    }

    #[test]
    fn named_run_with_block_and_paths() {
        let source = r#"(run facts reviewer "Check {{topic}}.\n  Cite \"sources\".\n\nReport." :reads("a" "b"))"#;
        assert_eq!(
            stable(source),
            r#"(run facts reviewer
  """
  Check {{topic}}.
    Cite "sources".

  Report.
  """
  :reads ("a" "b"))
"#
        );
    }

    #[test]
    fn blank_lines_separate_steps_not_options_or_operands() {
        let source = r#"(agent a :instructions "one\ntwo" :restrictions "three\nfour")
(seq (run a "x\ny" :reads ("in") :writes ("out")) (log "done"))
(and (equal? "a\nb" "x") #t)"#;
        let formatted = stable(source);
        assert_eq!(formatted.matches("\n\n").count(), 3);
        assert!(formatted.contains("\n\n  (log \"done\")"));
        assert!(formatted.contains("\n\n(seq"));
        assert!(formatted.contains("\n\n(and"));
    }

    #[test]
    fn comments_stay_between_the_same_tokens() {
        let source = "\r\n ; top\r\n(dfl 1); header\n(agent a ; role\n:instructions \"é;📝\" ; end\n)\n; step\n(run a \"x\") ; last";
        assert_eq!(stable(source), "; top\n(dfl 1) ; header\n\n(agent a ; role\n  :instructions \"é;📝\" ; end\n)\n\n; step\n(run a \"x\") ; last\n");
        assert_eq!(stable(" ; only\n\n ; more"), "; only\n\n; more\n");
        assert_eq!(stable("  \n"), "");
        stable("(; comment before the head\nrun a ; prompt\n\"x\")");
    }

    #[test]
    fn wraps_at_eighty_columns_but_keeps_block_lines_intact() {
        let line = "word ".repeat(15) + "end";
        let ordinary = stable(&format!("(log {})", quoted(&line)));
        assert!(ordinary.contains(" \\\n"));
        assert!(ordinary.lines().all(|s| s.chars().count() <= 80));
        let block = stable(&format!(
            "(log {})",
            quoted(&format!("{line} more text\nend"))
        ));
        assert!(block.contains(&format!("  {line} more text\n  end")));
    }

    #[test]
    fn strings_round_trip_including_unsafe_delimiters_and_long_spaces() {
        for value in [
            "\n\n",
            "a\nb\n",
            "a\n \n\t;()\n",
            "a\n\"\"\"\nb",
            "a\nb\r\n\0",
            "x\\n\"\t",
            "привет   世界",
        ] {
            let long = format!("{}  {value}", "word  ".repeat(26));
            let result = stable(&format!("(log {})", quoted(&long)));
            let forms = parse(&result).unwrap();
            let SexpKind::List(items) = &forms[0].kind else {
                panic!()
            };
            assert_eq!(items[1].kind, SexpKind::String(long));
        }
    }

    #[test]
    fn short_forms_stay_compact_and_malformed_source_fails() {
        assert_eq!(
            stable(" ( dfl  1)(run a \"hi\")"),
            "(dfl 1)\n\n(run a \"hi\")\n"
        );
        assert!(format_source("(log \"\"\"\nx\n  \"\"\")").is_err());
    }
}
