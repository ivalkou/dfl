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
    let mut forms = parse(source)?;
    // The reader reports character offsets, not byte offsets. Only gaps between
    // siblings can contain comments; never scan string contents for semicolons.
    let printer = Printer {
        source: source.chars().collect(),
        width,
    };
    let mut result = String::new();
    let mut end = 0;
    for form in &mut forms {
        printer.gap(&mut result, end, form.span.start, 0, true);
        result.push_str(&printer.top_level(form));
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

fn include_key(item: &Sexp) -> Option<(&str, Option<&str>)> {
    match &item.kind {
        SexpKind::String(path) | SexpKind::ResourcePath(path) => Some((path, None)),
        SexpKind::List(pair) => {
            let [prefix, path] = pair.as_slice() else {
                return None;
            };
            let path = match &path.kind {
                SexpKind::String(path) | SexpKind::ResourcePath(path) => path,
                _ => return None,
            };
            Some((path, Some(prefix.symbol()?)))
        }
        _ => None,
    }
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

fn ordinary_string(value: &str, col: usize, target: usize) -> String {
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
    ordinary_string(value, col, target)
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

    fn top_level(&self, form: &mut Sexp) -> String {
        let SexpKind::List(items) = &mut form.kind else {
            return self.render(form, 0);
        };
        // Leave single imports and unrecognized syntax to the normal printer.
        if items.len() < 3
            || items[0].symbol() != Some("include")
            || items[1..].iter().any(|item| include_key(item).is_none())
        {
            return self.render(form, 0);
        }

        let mut out = String::from("(");
        let head = items[0].span;
        if self.source[form.span.start + 1..head.start].contains(&';') {
            self.gap(&mut out, form.span.start + 1, head.start, 2, false);
        }
        out.push_str("include");
        // A same-line comment follows the preceding token. Subsequent lines
        // introduce the next item, or stay at the end of the declaration.
        let close = form.span.end - 1;
        let (header, mut start) = self.inline_comment(head.end, items[1].span.start);
        out.push_str(&header);
        let mut entries = Vec::new();
        let mut imports = items.split_off(1).into_iter().peekable();
        while let Some(item) = imports.next() {
            let next = imports.peek().map_or(close, |next| next.span.start);
            let (comment, end) = self.inline_comment(item.span.end, next);
            entries.push((item, start, comment));
            start = end;
        }
        entries.sort_by(|a, b| include_key(&a.0).cmp(&include_key(&b.0)));
        let mut trailing = false;
        for (item, leading, comment) in entries {
            self.gap(&mut out, leading, item.span.start, 2, false);
            out.push_str(&self.render(&item, 2));
            trailing = !comment.is_empty();
            out.push_str(&comment);
            // Compare reparsed values against the same intentional permutation.
            items.push(item);
        }
        self.close_list(&mut out, start, close, 0, trailing);
        out
    }

    fn inline_comment(&self, start: usize, end: usize) -> (String, usize) {
        let line = self.source[start..end]
            .split(|c| *c == '\n')
            .next()
            .unwrap();
        let comment = if line.contains(&';') {
            format!(" {}", line.iter().collect::<String>().trim())
        } else {
            String::new()
        };
        (comment, start + line.len())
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
            SexpKind::ResourcePath(s) => format!("#{}", quoted(s)),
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
            SexpKind::ResourcePath(value) => {
                format!("#{}", ordinary_string(value, col + 1, self.width))
            }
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
                Some("agent" | "adapter" | "dfl" | "set" | "spec" | "section" | "validate") => {
                    i == 1
                }
                Some("for-in") => {
                    i == 1
                        || (i == 2
                            && self
                                .flat(item, self.width.saturating_sub(column + 1))
                                .is_some())
                }
                Some("run" | "gate" | "shell" | "run-file" | "run-script") => {
                    i <= 2 && item.symbol().is_some()
                }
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
                let blank = (i > 1 && matches!(head, Some("until" | "parallel" | "seq"))
                    || i > 2 && head == Some("for-in"))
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
        self.close_list(&mut out, end, form.span.end - 1, col, false);
        out
    }

    fn close_list(&self, out: &mut String, end: usize, close: usize, col: usize, trailing: bool) {
        if trailing || self.source[end..close].contains(&';') {
            self.gap(out, end, close, col + 2, false);
            out.truncate(out.len() - 2);
        }
        out.push(')');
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
    fn includes_sort_each_block_stably_with_comments() {
        let source = r#"(dfl 1 :type library)
(include ; group
 ; about z
 (qa ; inside
 "z.dfl") ; last
 (b "a.dfl") ; first b
 "a.dfl" (a "a.dfl")
 ; about b
 (b "a.dfl") ; second b
 "A.dfl"
 ; footer
)
(include "x.dfl" "missing.dfl")
(include (qa "other.dfl"))"#;
        assert_eq!(
            stable(source),
            r#"(dfl 1 :type library)

(include ; group
  "A.dfl"
  "a.dfl"
  (a "a.dfl")
  (b "a.dfl") ; first b
  ; about b
  (b "a.dfl") ; second b
  ; about z
  (qa ; inside
    "z.dfl") ; last
  ; footer
)

(include
  "missing.dfl"
  "x.dfl")

(include (qa "other.dfl"))
"#
        );
    }

    #[test]
    fn preserves_explicit_workflow_isolation() {
        for flag in ["#t", "#f"] {
            assert_eq!(
                stable(&format!("(dfl 1  :isolate   {flag}) (return)")),
                format!("(dfl 1 :isolate {flag})\n\n(return)\n")
            );
        }
    }

    #[test]
    fn includes_use_decoded_paths_and_never_resolve_dependencies() {
        let source = r#"(dfl 1 :type workflow :hidden #t)
(include "A.dfl" ; A
 "\t.dfl")
(agent a :instructions (concat #"absent.txt" "!"))"#;
        assert_eq!(
            stable(source),
            r#"(dfl 1 :type workflow :hidden #t)

(include
  "\t.dfl"
  "A.dfl" ; A
)

(agent a :instructions (concat #"absent.txt" "!"))
"#
        );
        let single = format_with_width(r#"(include "missing.dfl")"#, 16).unwrap();
        assert_eq!(single, "(include\n  \"missing.dfl\")\n");
        assert_eq!(format_with_width(&single, 16).unwrap(), single);
        assert_eq!(
            stable(r#"(include "z" :as qa "a")"#),
            "(include \"z\" :as qa \"a\")\n"
        );
    }

    #[test]
    fn contracts_keep_headings_and_names_in_headers() {
        let source = r#"(spec report :format markdown :title "Report" :sections ((section "Summary" :nonempty #t :instructions "List all unresolved items in the project.")))
(validate report (artifact "report.md") :on-fail (fail "Invalid project report"))
(gate review "Review the report" :reads ((artifact "report.md" :spec report)) :on-reject (log "Rejected"))"#;
        let printed = stable(source);
        assert!(printed.contains("(spec report\n"));
        assert!(printed.contains("(section \"Summary\"\n"));
        assert!(printed.contains("(validate report"));
        assert!(printed.contains("(gate review\n"));
    }

    #[test]
    fn gate_choices_preserve_order_comments_and_recommendations() {
        let printed = stable(
            r#"(gate checks "Pick checks" :choices ((unit "Unit" "Fast" :recommended #t)
            ; Slower
            (all "All checks")) :multiple #t :custom #t)
            (if (selected? "checks" "unit") (log "Unit"))"#,
        );
        assert!(printed.contains("  :choices ((unit \"Unit\" \"Fast\" :recommended #t)\n            ; Slower\n            (all \"All checks\"))"));
        assert!(printed.contains("  :multiple #t\n  :custom #t)"));
        assert!(printed.contains(r#"(selected? "checks" "unit")"#));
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
    fn for_in_groups_the_binding_and_separates_body_steps() {
        let source = r#"(for-in task (output "plan") :parallel 3 (run worker "Perform {{task}}") (log "done"))"#;
        assert_eq!(
            stable(source),
            "(for-in task (output \"plan\")\n  :parallel 3\n\n  (run worker \"Perform {{task}}\")\n\n  (log \"done\"))\n"
        );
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
    fn resource_locators_round_trip_and_sort_with_includes() {
        let source = r#"(dfl 1)
(include #"z.dfl" (qa #"a.dfl") "b.dfl" (b "a.dfl"))
(agent a :instructions (concat #"part\n.txt" "!"))
(shell result "echo #\\\"x\\\"")"#;
        assert_eq!(
            stable(source),
            r#"(dfl 1)

(include
  (b "a.dfl")
  (qa #"a.dfl")
  "b.dfl"
  #"z.dfl")

(agent a :instructions (concat #"part\n.txt" "!"))

(shell result "echo #\\\"x\\\"")
"#
        );
        let long = format!("(log #\"{}\")", "a".repeat(100));
        assert_eq!(
            stable(&long),
            format!("(log\n  #\"{}\")\n", "a".repeat(100))
        );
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
