use crate::tui::{console, terminal::Key};
use dfl::ast::{ParamSpec, Params, Program};
use dfl::error::{Error, Result};
use dfl::workflows::WorkflowCandidate;
use std::io::{BufRead, Write};

/// A selected workflow index and the parameter values collected before launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub index: usize,
    pub params: Params,
}

/// Outcome of the interactive workflow selection and parameter dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOutcome {
    Selected(Selection),
    Cancelled,
}

/// Escapes metadata values so they fit on a single output line.
pub fn escape_info_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

struct PickerStyle {
    enabled: bool,
}

impl PickerStyle {
    fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    fn bold(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_bold(text)
        } else {
            text.to_string()
        }
    }

    fn dim(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_dim(text)
        } else {
            text.to_string()
        }
    }

    fn cyan(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_cyan(text)
        } else {
            text.to_string()
        }
    }

    fn bold_cyan(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_bold_cyan(text)
        } else {
            text.to_string()
        }
    }

    fn yellow(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_yellow(text)
        } else {
            text.to_string()
        }
    }

    fn red(&self, text: &str) -> String {
        if self.enabled {
            console::stderr_red(text)
        } else {
            text.to_string()
        }
    }
}

fn selection_choices(count: usize) -> String {
    if count == 1 {
        "1".to_string()
    } else {
        format!("1-{count}")
    }
}

/// Prints the numbered workflow list to the given writer.
pub fn write_workflow_list<W: Write>(
    candidates: &[WorkflowCandidate],
    writer: &mut W,
    styled: bool,
) -> Result<()> {
    let style = PickerStyle::new(styled);
    write_prompt(
        writer,
        &format!(
            "{}\n\n",
            style.bold(&format!("Available workflows ({}):", candidates.len()))
        ),
    )?;
    for (index, candidate) in candidates.iter().enumerate() {
        let number = style.bold_cyan(&format!("{:>2}", index + 1));
        let name = style.bold(&escape_info_value(&candidate.name));
        let description = style.dim(&escape_info_value(&candidate.description));
        let entry = format!(
            "  {number}  {name}  {description}\n      {}\n\n",
            style.dim(&candidate.path.display().to_string())
        );
        write_prompt(writer, &entry)?;
    }
    Ok(())
}

/// Runs the numbered selection dialog and then asks for missing declared
/// parameters in declaration order.
pub fn select_workflow<R: BufRead, W: Write>(
    candidates: &[WorkflowCandidate],
    initial_params: &Params,
    reader: &mut R,
    writer: &mut W,
    styled: bool,
) -> Result<SelectionOutcome> {
    if candidates.is_empty() {
        return Err(Error::runtime("no workflows available to select", None));
    }

    write_workflow_list(candidates, writer, styled)?;
    let Some(selected_index) = select_number(candidates.len(), reader, writer, styled)? else {
        return Ok(SelectionOutcome::Cancelled);
    };
    prompt_params(
        &candidates[selected_index],
        selected_index,
        initial_params,
        reader,
        writer,
        styled,
    )
}

pub(super) fn select_number(
    count: usize,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    styled: bool,
) -> Result<Option<usize>> {
    let style = PickerStyle::new(styled);
    let choices = selection_choices(count);
    let selected_index = loop {
        write_prompt(
            writer,
            &format!(
                "{} Select workflow number [{}] (empty line or [q] to cancel): ",
                style.bold_cyan("?"),
                choices
            ),
        )?;
        flush_prompt(writer)?;
        let Some(line) = read_input_line(reader)? else {
            return Ok(None);
        };
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed
                .parse::<char>()
                .is_ok_and(|ch| Key::Char(ch).shortcut() == Key::Char('q'))
            || trimmed.eq_ignore_ascii_case("quit")
        {
            return Ok(None);
        }
        match trimmed.parse::<usize>() {
            Ok(number) if (1..=count).contains(&number) => break number - 1,
            _ => {
                write_prompt(
                    writer,
                    &format!(
                        "{}\n",
                        style.red(&format!(
                            "Invalid selection '{}'.",
                            escape_info_value(trimmed)
                        ))
                    ),
                )?;
            }
        }
    };
    Ok(Some(selected_index))
}

pub fn prompt_params<R: BufRead, W: Write>(
    candidate: &WorkflowCandidate,
    selected_index: usize,
    initial_params: &Params,
    reader: &mut R,
    writer: &mut W,
    styled: bool,
) -> Result<SelectionOutcome> {
    let style = PickerStyle::new(styled);
    let mut params = initial_params.clone();
    if !collect_missing_params(&candidate.program, &mut params, reader, writer, &style)? {
        return Ok(SelectionOutcome::Cancelled);
    }
    Ok(SelectionOutcome::Selected(Selection {
        index: selected_index,
        params,
    }))
}

fn collect_missing_params<R: BufRead, W: Write>(
    program: &Program,
    params: &mut Params,
    reader: &mut R,
    writer: &mut W,
    style: &PickerStyle,
) -> Result<bool> {
    let Some(specs) = &program.params else {
        return Ok(true);
    };
    let total = specs.len();
    let mut position = 0;
    for spec in specs {
        position += 1;
        if params.contains_key(&spec.name) {
            continue;
        }
        loop {
            write_parameter_prompt(spec, writer, style, position, total)?;
            flush_prompt(writer)?;
            let Some(line) = read_input_line(reader)? else {
                return Ok(false);
            };
            if line.eq_ignore_ascii_case("q") || line.eq_ignore_ascii_case("quit") {
                return Ok(false);
            }
            if line.is_empty() {
                if let Some(default) = &spec.default {
                    params.insert(spec.name.clone(), default.clone());
                    break;
                }
                write_prompt(
                    writer,
                    &format!(
                        "{}\n",
                        style.yellow(&format!(
                            "Parameter '{}' is required.",
                            escape_info_value(&spec.name)
                        ))
                    ),
                )?;
                continue;
            }
            params.insert(spec.name.clone(), line);
            break;
        }
    }
    Ok(true)
}

fn write_parameter_prompt<W: Write>(
    spec: &ParamSpec,
    writer: &mut W,
    style: &PickerStyle,
    position: usize,
    total: usize,
) -> Result<()> {
    let mut header = format!(
        "Parameter {position}/{total}: {}",
        style.bold_cyan(&escape_info_value(&spec.name))
    );
    match &spec.default {
        Some(default) => header.push_str(&format!(
            " {}",
            style.dim(&format!(
                "(optional, default: \"{}\")",
                escape_info_value(default)
            ))
        )),
        None => header.push_str(&format!(" {}", style.dim("(required)"))),
    }
    write_prompt(writer, &format!("\n{header}\n"))?;
    if let Some(description) = &spec.description {
        write_prompt(
            writer,
            &format!("  {}\n", style.dim(&escape_info_value(description))),
        )?;
    }
    match &spec.default {
        Some(default) => write_prompt(
            writer,
            &format!(
                "{} (empty line uses default \"{}\", [q] to cancel): ",
                style.cyan("Value"),
                escape_info_value(default)
            ),
        )?,
        None => write_prompt(
            writer,
            &format!("{} ([q] to cancel): ", style.cyan("Value")),
        )?,
    }
    Ok(())
}

fn read_input_line<R: BufRead>(reader: &mut R) -> Result<Option<String>> {
    let mut raw = String::new();
    let bytes = reader
        .read_line(&mut raw)
        .map_err(|err| Error::runtime(format!("failed to read input: {err}"), None))?;
    if bytes == 0 {
        return Ok(None);
    }
    if raw.ends_with('\n') {
        raw.pop();
        if raw.ends_with('\r') {
            raw.pop();
        }
    }
    Ok(Some(raw))
}

fn write_prompt<W: Write>(writer: &mut W, text: &str) -> Result<()> {
    writer
        .write_all(text.as_bytes())
        .map_err(|err| Error::runtime(format!("failed to write prompt: {err}"), None))
}

fn flush_prompt<W: Write>(writer: &mut W) -> Result<()> {
    writer
        .flush()
        .map_err(|err| Error::runtime(format!("failed to flush prompt: {err}"), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;

    fn candidate(name: &str, description: &str, source: &str) -> WorkflowCandidate {
        WorkflowCandidate {
            path: PathBuf::from(format!("/tmp/{name}.dfl")),
            name: name.to_string(),
            description: description.to_string(),
            program: dfl::check_source(source).expect("valid test program"),
            source_fingerprint: dfl::journal::fingerprint_bytes(source.as_bytes()),
        }
    }

    fn params_candidate() -> WorkflowCandidate {
        candidate(
            "params",
            "parameterized",
            r#"(dfl 1
                 :name "params"
                 :description "parameterized"
                 :params (
                   (zeta :description "first")
                   (alpha :default "fallback" :description "second")
                   (middle :description "third")))
               (agent a)
               (run a "{{zeta}} {{alpha}} {{middle}}")"#,
        )
    }

    fn run_dialog(
        candidates: &[WorkflowCandidate],
        params: &Params,
        input: &str,
    ) -> (SelectionOutcome, String) {
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut output = Vec::new();
        let outcome = select_workflow(candidates, params, &mut reader, &mut output, false)
            .expect("dialog should succeed");
        (
            outcome,
            String::from_utf8(output).expect("utf8 prompt output"),
        )
    }

    #[test]
    fn list_escapes_multiline_metadata_and_shows_path() {
        let item = candidate("multi", "line one\nline two", "(dfl 1)\n(log \"x\")\n");
        let mut output = Vec::new();
        write_workflow_list(&[item], &mut output, false).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("Available workflows (1):"), "{text}");
        assert!(
            text.contains("   1  multi  line one\\nline two\n      /tmp/multi.dfl\n\n"),
            "{text}"
        );
    }

    #[test]
    fn accepts_valid_selection_and_repeats_invalid_input() {
        let first = candidate("first", "one", "(dfl 1)\n(log \"x\")\n");
        let second = candidate("second", "two", "(dfl 1)\n(log \"x\")\n");
        let (outcome, output) = run_dialog(&[first, second], &Params::new(), "0\nabc\n2\n");
        assert_eq!(
            outcome,
            SelectionOutcome::Selected(Selection {
                index: 1,
                params: Params::new(),
            })
        );
        assert_eq!(output.matches("Invalid selection").count(), 2, "{output}");
    }

    #[test]
    fn selection_can_be_cancelled_in_all_ways() {
        let item = candidate("one", "desc", "(dfl 1)\n(log \"x\")\n");
        for input in ["\n", "q\n", "Q\n", "й\n", "Й\n", "quit\n", ""] {
            let (outcome, _) = run_dialog(std::slice::from_ref(&item), &Params::new(), input);
            assert_eq!(
                outcome,
                SelectionOutcome::Cancelled,
                "input {input:?} should cancel"
            );
        }
    }

    #[test]
    fn russian_quit_key_only_cancels_at_selection() {
        let item = params_candidate();
        let (outcome, output) = run_dialog(&[item], &Params::new(), "Й\n1\nx\n\nx\n");
        assert_eq!(outcome, SelectionOutcome::Cancelled);
        assert!(!output.contains("Invalid selection"));
        let (outcome, _) = run_dialog(&[params_candidate()], &Params::new(), "1\nй\nЙ\nё\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected literal input")
        };
        assert_eq!(selection.params["zeta"], "й");
        assert_eq!(selection.params["alpha"], "Й");
        assert_eq!(selection.params["middle"], "ё");
    }

    #[test]
    fn prompts_params_in_declaration_order_with_defaults() {
        let item = params_candidate();
        let (outcome, output) =
            run_dialog(&[item], &Params::new(), "1\nfirst value\n\nthird value\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("zeta").map(String::as_str),
            Some("first value")
        );
        assert_eq!(
            selection.params.get("alpha").map(String::as_str),
            Some("fallback")
        );
        assert_eq!(
            selection.params.get("middle").map(String::as_str),
            Some("third value")
        );
        let zeta = output.find("Parameter 1/3: zeta").unwrap();
        let alpha = output.find("Parameter 2/3: alpha").unwrap();
        let middle = output.find("Parameter 3/3: middle").unwrap();
        assert!(zeta < alpha && alpha < middle, "{output}");
        assert!(output.contains("\n  first\n"), "{output}");
        assert!(output.contains("default: \"fallback\""), "{output}");
    }

    #[test]
    fn skips_already_passed_params_and_retries_empty_required() {
        let item = params_candidate();
        let mut initial = Params::new();
        initial.insert("zeta".to_string(), "cli".to_string());
        initial.insert("middle".to_string(), "given".to_string());
        let (outcome, output) = run_dialog(&[item], &initial, "1\n\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("zeta").map(String::as_str),
            Some("cli")
        );
        assert_eq!(
            selection.params.get("alpha").map(String::as_str),
            Some("fallback")
        );
        assert_eq!(
            selection.params.get("middle").map(String::as_str),
            Some("given")
        );
        assert!(!output.contains("Parameter 1/3"), "{output}");
        assert!(!output.contains("Parameter 3/3"), "{output}");

        let required = candidate(
            "required",
            "needs input",
            "(dfl 1 :params ((name)))\n(agent a)\n(run a \"{{name}}\")",
        );
        let (outcome, output) = run_dialog(&[required], &Params::new(), "1\n\nval\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("name").map(String::as_str),
            Some("val")
        );
        assert!(output.contains("Parameter 'name' is required."), "{output}");
    }

    #[test]
    fn params_preserve_spaces_and_handle_crlf() {
        let required = candidate(
            "spaces",
            "needs input",
            "(dfl 1 :params ((name)))\n(agent a)\n(run a \"{{name}}\")",
        );
        let (outcome, _) = run_dialog(&[required], &Params::new(), "1\n  keep me  \r\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection");
        };
        assert_eq!(
            selection.params.get("name").map(String::as_str),
            Some("  keep me  ")
        );
    }

    #[test]
    fn cancels_during_parameter_input_and_skips_undeclared_params() {
        let item = params_candidate();
        for input in ["1\nq\n", "1\nquit\n", "1\nfirst\n"] {
            let (outcome, _) = run_dialog(std::slice::from_ref(&item), &Params::new(), input);
            assert_eq!(
                outcome,
                SelectionOutcome::Cancelled,
                "input {input:?} should cancel"
            );
        }

        let no_params = candidate("plain", "none", "(dfl 1)\n(log \"x\")\n");
        let (outcome, output) = run_dialog(&[no_params], &Params::new(), "1\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection");
        };
        assert_eq!(selection.index, 0);
        assert!(selection.params.is_empty());
        assert!(!output.contains("Parameter "), "{output}");
    }

    #[test]
    fn dialog_reports_reader_and_writer_errors() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "write failed",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct FailingReader;
        impl std::io::Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "read failed",
                ))
            }
        }

        let item = candidate("one", "desc", "(dfl 1)\n(log \"x\")\n");
        let mut reader = Cursor::new(b"1\n".to_vec());
        let err = select_workflow(
            std::slice::from_ref(&item),
            &Params::new(),
            &mut reader,
            &mut FailingWriter,
            false,
        )
        .unwrap_err();
        assert!(err.message.contains("failed to write prompt"), "{err}");

        let mut reader = std::io::BufReader::new(FailingReader);
        let mut output = Vec::new();
        let err =
            select_workflow(&[item], &Params::new(), &mut reader, &mut output, false).unwrap_err();
        assert!(err.message.contains("failed to read input"), "{err}");
    }
}
