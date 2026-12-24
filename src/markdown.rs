//! The line-based Markdown profile for DFL document contracts.

use crate::ast::{DocumentSpec, Section};
use crate::report::{json_string, json_string_array};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Debug, PartialEq, Eq)]
pub struct Violation {
    pub line: Option<usize>,
    pub rule: &'static str,
    pub message: String,
}

fn trim(line: &str) -> &str {
    line.trim_matches([' ', '\t'])
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    if (1..=6).contains(&level) && (rest.is_empty() || rest.starts_with([' ', '\t'])) {
        Some((level, trim(rest)))
    } else {
        None
    }
}

/// Fence character, run length and suffix, for both opening and closing lines.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let run = line.trim_start_matches(' ');
    if line.len() - run.len() > 3 || !run.starts_with(['`', '~']) {
        return None;
    }
    let marker = run.as_bytes()[0] as char;
    let suffix = run.trim_start_matches(marker);
    let length = run.len() - suffix.len();
    (length >= 3).then_some((marker, length, suffix))
}

/// Such a line cannot be the literal value of an enum section.
pub fn reserved_line(line: &str) -> bool {
    heading(line).is_some() || fence(line).is_some()
}

fn list_item(line: &str) -> bool {
    let rest = if let Some(rest) = line.strip_prefix(['-', '+', '*']) {
        rest
    } else {
        let after_digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
        if after_digits.len() == line.len() {
            return false;
        }
        let Some(rest) = after_digits.strip_prefix(['.', ')']) else {
            return false;
        };
        rest
    };
    rest.starts_with([' ', '\t']) && !trim(rest).is_empty()
}

struct Body<'a> {
    section: &'a Section,
    start: usize,
    content: bool,
    items: usize,
    enum_seen: bool,
    enum_error: Option<usize>,
}

impl<'a> Body<'a> {
    fn new(section: &'a Section, start: usize) -> Self {
        Self {
            section,
            start,
            content: false,
            items: 0,
            enum_seen: false,
            enum_error: None,
        }
    }

    // Called for every nonblank body line, including subheadings and fences.
    fn record(&mut self, number: usize, line: &str, content: bool, item: bool) {
        self.content |= content;
        self.items += usize::from(item);
        let values = &self.section.values;
        if !values.is_empty() {
            if self.enum_seen || !values.iter().any(|value| value == trim(line)) {
                self.enum_error.get_or_insert(number);
            }
            self.enum_seen = true;
        }
    }

    fn finish(self, errors: &mut Vec<Violation>) {
        let section = self.section;
        if section.nonempty && !self.content {
            errors.push(Violation {
                line: Some(self.start),
                rule: "nonempty",
                message: format!(
                    "section {} requires nonblank content",
                    json_string(&section.heading)
                ),
            });
        }
        if let Some(min) = section.min_items.filter(|&min| self.items < min) {
            errors.push(Violation {
                line: Some(self.start),
                rule: "min-items",
                message: format!(
                    "section {} requires at least {min} top-level list item(s); found {}",
                    json_string(&section.heading),
                    self.items
                ),
            });
        }
        if !section.values.is_empty() && (!self.enum_seen || self.enum_error.is_some()) {
            errors.push(Violation {
                line: Some(self.enum_error.unwrap_or(self.start)),
                rule: "enum",
                message: format!(
                    "section {} requires exactly one nonblank line from {}",
                    json_string(&section.heading),
                    json_string_array(&section.values)
                ),
            });
        }
    }
}

/// Check decoded document text. Diagnostics never quote text from the document.
pub fn check(spec: &DocumentSpec, text: &str) -> Vec<Violation> {
    let sections: BTreeMap<_, _> = spec
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| (section.heading.as_str(), index))
        .collect();
    let mut seen = BTreeSet::new();
    let mut next = 0;
    let mut errors = Vec::new();
    let mut first = true;
    let mut h1 = false;
    let mut open = None;
    let mut body: Option<Body> = None;
    let title_error = |line| Violation {
        line,
        rule: "title",
        message: format!(
            "expected H1 {} on the first nonblank line",
            json_string(&spec.title)
        ),
    };
    // str::lines removes LF and CRLF, but leaves any bare CR intact.
    for (index, line) in text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .enumerate()
    {
        let number = index + 1;
        for (character, rule, message) in [
            ('\0', "nul", "NUL is not allowed"),
            ('\r', "bare-cr", "expected LF or CRLF, not a bare CR"),
        ] {
            if line.contains(character) {
                errors.push(Violation {
                    line: Some(number),
                    rule,
                    message: message.into(),
                });
            }
        }
        if trim(line).is_empty() {
            continue;
        }
        let header = if open.is_none() { heading(line) } else { None };
        if first {
            if header != Some((1, spec.title.as_str())) {
                errors.push(title_error(Some(number)));
            }
            first = false;
        }
        if matches!(header, Some((1 | 2, _))) {
            if let Some(previous) = body.take() {
                previous.finish(&mut errors);
            }
        }
        match header {
            Some((1, _)) => {
                if h1 {
                    errors.push(Violation {
                        line: Some(number),
                        rule: "duplicate-title",
                        message: "expected only one H1 title".into(),
                    });
                }
                h1 = true;
                continue;
            }
            Some((2, name)) => {
                let duplicate = !seen.insert(name);
                if duplicate {
                    errors.push(Violation {
                        line: Some(number),
                        rule: "duplicate-section",
                        message: "each H2 section may appear only once".into(),
                    });
                }
                let Some(&position) = sections.get(name) else {
                    errors.push(Violation {
                        line: Some(number),
                        rule: "unknown-section",
                        message: "expected a declared H2 section".into(),
                    });
                    continue;
                };
                if !duplicate && position < next {
                    errors.push(Violation {
                        line: Some(number),
                        rule: "section-order",
                        message: format!(
                            "expected H2 {} before {}",
                            json_string(name),
                            json_string(&spec.sections[next - 1].heading)
                        ),
                    });
                }
                next = next.max(position + 1);
                body = Some(Body::new(&spec.sections[position], number));
                continue;
            }
            _ => {}
        }
        let marker = fence(line);
        let in_code = open.is_some();
        let delimiter = match (open, marker) {
            (None, Some((ch, length, _))) => {
                open = Some((ch, length, number));
                true
            }
            (Some((ch, length, _)), Some((end, count, suffix)))
                if ch == end && count >= length && trim(suffix).is_empty() =>
            {
                open = None;
                true
            }
            _ => false,
        };
        if let Some(body) = &mut body {
            body.record(
                number,
                line,
                header.is_none() && !delimiter,
                !in_code && list_item(line),
            );
        }
    }
    if first {
        errors.push(title_error(None));
    }
    if let Some(body) = body {
        body.finish(&mut errors);
    }
    if let Some((ch, length, number)) = open {
        errors.push(Violation {
            line: Some(number),
            rule: "unclosed-fence",
            message: format!("expected a closing fence of at least {length} '{ch}' characters"),
        });
    }
    errors.sort_by_key(|error| error.line);
    for section in &spec.sections {
        if section.required && !seen.contains(section.heading.as_str()) {
            errors.push(Violation {
                line: None,
                rule: "missing-section",
                message: format!(
                    "missing required H2 section {}",
                    json_string(&section.heading)
                ),
            });
        }
    }
    errors
}

/// Shared by input and output bindings. The caller supplies the path and role.
pub fn describe(spec: &DocumentSpec) -> String {
    let mut text = format!(
        "Markdown: regular UTF-8 file, LF or CRLF, optional initial BOM and final newline; no NUL or bare CR. \
         Blank lines and trimming use only spaces and tabs. Match literal text exactly, including case, without Unicode normalization.\n\
         Headings start at column one with 1–6 hashes followed by space, tab or end of line. Trim the remainder; closing hashes are literal. \
         First nonblank line: the only H1, title {}. Introductory text is allowed.\n\
         Fences: 0–3 leading spaces, then at least three backticks or tildes and any suffix. Close with the same character, at least as many, 0–3 leading spaces and only spaces or tabs after. Inside, headings and list markers are literal.\n\
         Only these H2 sections, once each in order (optional sections may be omitted). Each body ends at the next H2 or EOF. H3–H6 stay in the body:",
        json_string(&spec.title)
    );
    for section in &spec.sections {
        let status = if section.required {
            "required"
        } else {
            "optional"
        };
        write!(
            text,
            "\n- H2 {} ({status}): ",
            json_string(&section.heading)
        )
        .unwrap();
        if section.nonempty {
            text.push_str("nonempty; at least one nonblank line other than a heading or fence delimiter. Nonblank code counts.");
        } else if let Some(min) = section.min_items {
            write!(text, "at least {min} top-level list item(s) outside fences. Start at column one with -, +, *, or ASCII digits followed by . or ), then space or tab and nonblank text. Other text is allowed.").unwrap();
        } else if !section.values.is_empty() {
            write!(text, "exactly one nonblank line, trimmed, equal to one of {}. No code wrappers, subheadings or explanations.", json_string_array(&section.values)).unwrap();
        } else {
            text.push_str("body may be empty.");
        }
        if let Some(instructions) = &section.instructions {
            write!(
                text,
                " Author guidance for outputs; descriptive context for inputs (not checked): {}",
                json_string(instructions)
            )
            .unwrap();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sexp::Span;

    fn section(name: &str) -> Section {
        Section {
            heading: name.into(),
            required: true,
            nonempty: false,
            min_items: None,
            values: vec![],
            instructions: None,
        }
    }

    fn spec() -> DocumentSpec {
        DocumentSpec {
            name: "docs.test".into(),
            title: "Test".into(),
            sections: vec![
                Section {
                    nonempty: true,
                    ..section("Goal")
                },
                Section {
                    min_items: Some(1),
                    ..section("Items")
                },
                Section {
                    required: false,
                    values: vec!["PASS".into(), "FAIL".into()],
                    ..section("Verdict")
                },
            ],
            span: Span::new(0, 0, 1, 1),
        }
    }

    const VALID: &str = "# Test\n## Goal\nShip.\n## Items\n- One";

    fn rules(text: &str) -> Vec<(Option<usize>, &'static str)> {
        check(&spec(), text)
            .into_iter()
            .map(|error| (error.line, error.rule))
            .collect()
    }

    #[test]
    fn reserved_lines_use_profile_syntax() {
        for line in ["#", "######\t", "## X #", "```lang", "   ~~~~注", "``` `"] {
            assert!(reserved_line(line), "{line:?}");
        }
        for line in [
            "",
            "#######",
            "#text",
            "#\u{a0}text",
            " # X",
            "``",
            "~~`",
            "    ```",
            "\t~~~",
            "- text",
        ] {
            assert!(!reserved_line(line), "{line:?}");
        }
    }

    #[test]
    fn line_endings_bom_and_ascii_whitespace() {
        for end in ["\n", "\r\n"] {
            let text = "\u{feff}\t \n#\t Test \t\nintro\n##\tGoal \n\u{a0}\n## Items\n+\ttext"
                .replace('\n', end);
            assert!(rules(&text).is_empty());
            assert!(rules(&format!("{text}{end}")).is_empty());
        }
        assert_eq!(
            rules(&format!("{VALID}\n~~~\n\0\n~~~\nend\r")),
            [(Some(7), "nul"), (Some(9), "bare-cr")]
        );
        assert_eq!(
            rules(&format!("\u{feff}\u{feff}{VALID}")),
            [(Some(1), "title")]
        );
    }

    #[test]
    fn exact_title_and_section_text() {
        for title in [
            "# test",
            "# Test #",
            "# Test\u{a0}",
            " # Test",
            "intro\n# Test",
        ] {
            assert_eq!(rules(&VALID.replace("# Test", title)), [(Some(1), "title")]);
        }
        let mut contract = spec();
        contract.sections[0].heading = "Café".into();
        let wrong = check(&contract, &VALID.replace("Goal", "Cafe\u{301}"));
        assert_eq!(wrong[0].rule, "unknown-section");
        assert_eq!(wrong[1].rule, "missing-section");
        assert!(check(&contract, &VALID.replace("Goal", "Café")).is_empty());
        assert_eq!(
            rules("\t\n "),
            [
                (None, "title"),
                (None, "missing-section"),
                (None, "missing-section")
            ]
        );
    }

    #[test]
    fn structural_errors_do_not_hide_independent_body_failures() {
        assert_eq!(
            rules("# Test\n## Items\n## Goal\n# Test\nignored\n## Goal\n## Extra\nbody"),
            [
                (Some(2), "min-items"),
                (Some(3), "section-order"),
                (Some(3), "nonempty"),
                (Some(4), "duplicate-title"),
                (Some(6), "duplicate-section"),
                (Some(6), "nonempty"),
                (Some(7), "unknown-section"),
            ]
        );
    }

    #[test]
    fn unclosed_fence_precedes_later_errors_and_missing_sections() {
        let errors = check(
            &spec(),
            "# Test\n   ```rust\n## Goal\n- private\0\n## Items",
        );
        assert_eq!(errors[0].line, Some(2));
        assert_eq!(errors[0].rule, "unclosed-fence");
        assert_eq!(errors[1].line, Some(4));
        assert_eq!(errors[2].line, None);
        assert!(errors[2].message.contains("Goal"));
        assert!(errors[3].message.contains("Items"));
        assert!(!format!("{errors:?}").contains("private"));
    }

    #[test]
    fn fences_hide_headings_until_a_matching_close() {
        let text = VALID.replace("Ship.", "   ~~~~lang\n~~~\n## Goal\n````\n# Test\n~~~~ suffix\n## Unknown\n    ~~~~\n## Items\n ~~~~~\t");
        assert!(rules(&text).is_empty());
        assert!(rules(&VALID.replace("Ship.", "```\n# Test\n```")).is_empty());
    }

    #[test]
    fn nonempty_distinguishes_code_content_from_delimiters() {
        for body in [
            "",
            "\t ",
            "### title\n######",
            "```lang\n \t\n ```",
            "### title\n~~~\n~~~",
        ] {
            assert_eq!(
                rules(&VALID.replace("Ship.", body)),
                [(Some(2), "nonempty")]
            );
        }
        for body in [
            "<!-- TODO -->",
            "### title\nwords",
            "###text",
            "#######",
            "~~~\n-\n~~~",
        ] {
            assert!(rules(&VALID.replace("Ship.", body)).is_empty());
        }
    }

    #[test]
    fn count_only_top_level_markers_with_text_outside_fences() {
        for body in [
            " - one",
            "\t- one",
            "-\t ",
            "+no",
            "1)no",
            "1: no",
            "١. no",
            ". no",
            "```\n- one\n```",
            "### - one",
        ] {
            assert_eq!(
                rules(&VALID.replace("- One", body)),
                [(Some(4), "min-items")],
                "{body:?}"
            );
        }
        let mut contract = spec();
        contract.sections[1].min_items = Some(5);
        let text = VALID.replace(
            "- One",
            "### More\n- One\n+\tTwo\n* Three\n000. Four\n123456789012345678901234567890) Five",
        );
        assert!(check(&contract, &text).is_empty());
    }

    #[test]
    fn optional_enum_if_present_requires_one_exact_trimmed_line() {
        assert!(rules(VALID).is_empty());
        for body in ["PASS", "\tFAIL \n\n", "\n PASS\t"] {
            assert!(rules(&format!("{VALID}\n## Verdict\n{body}")).is_empty());
        }
        for (body, line) in [
            ("", 6),
            ("\t", 6),
            ("pass", 7),
            ("PASS.", 7),
            ("PASS\n\nFAIL", 9),
            ("PASS\n### More", 8),
            ("PASS\nwhy", 8),
            ("```\nPASS\n```", 7),
        ] {
            assert_eq!(
                rules(&format!("{VALID}\n## Verdict\n{body}")),
                [(Some(line), "enum")]
            );
        }
    }

    #[test]
    fn guidance_is_quoted_literal_context_not_a_body_constraint() {
        let mut contract = spec();
        contract.sections[0].instructions = Some("Use \"{{prompt}}\".\nExplain.".into());
        assert!(check(&contract, VALID).is_empty());
        let text = describe(&contract);
        for expected in [
            "title \"Test\"",
            "H2 \"Goal\" (required): nonempty",
            "at least 1 top-level list item",
            "H2 \"Verdict\" (optional)",
            "[\"PASS\",\"FAIL\"]",
            "Author guidance for outputs",
            "descriptive context for inputs (not checked)",
            r#""Use \"{{prompt}}\".\nExplain.""#,
        ] {
            assert!(text.contains(expected), "{expected:?} missing in {text}");
        }
    }
}
