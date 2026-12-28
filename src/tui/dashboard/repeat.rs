use crate::tui::console;
use crate::tui::terminal::{Frame, Key, Terminal};
use dfl::ast::{parse_template, Params, Program, Stmt, StmtKind, TemplatePart};
use dfl::{Error, Result};
use std::io;

pub(super) fn edit(
    tty: &mut Terminal,
    frame: &mut Frame,
    program: &Program,
    params: &Params,
    title: &str,
    stats: &str,
) -> Result<Option<Params>> {
    let mut editor = Editor::new(program, params);
    loop {
        let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
        let lines = editor.lines(size.0, size.1.saturating_sub(1), title, stats);
        frame
            .draw(&mut io::stdout().lock(), &lines, size)
            .map_err(|err| Error::runtime(format!("terminal output: {err}"), None))?;
        match tty.view_key(size)? {
            Key::Esc | Key::Exit => return Ok(None),
            key if editor.key(&key) => return Ok(Some(editor.fields.into_iter().collect())),
            _ => {}
        }
    }
}

// Only runtime templates consume an external prompt, not literal log or agent text.
fn uses_prompt(stmt: &Stmt) -> bool {
    let template = |s: &str| parse_template(s).contains(&TemplatePart::Placeholder("prompt"));
    match &stmt.kind {
        StmtKind::Run {
            prompt, on_fail, ..
        } => template(prompt) || on_fail.as_deref().is_some_and(uses_prompt),
        StmtKind::RunFile {
            params, on_fail, ..
        } => params.values().any(|s| template(s)) || on_fail.as_deref().is_some_and(uses_prompt),
        StmtKind::Shell {
            command,
            env,
            on_fail,
            ..
        } => {
            template(command)
                || env.iter().any(|(_, s)| template(s))
                || on_fail.as_deref().is_some_and(uses_prompt)
        }
        StmtKind::RunScript {
            args, env, on_fail, ..
        } => {
            args.iter().any(|s| template(s))
                || env.iter().any(|(_, s)| template(s))
                || on_fail.as_deref().is_some_and(uses_prompt)
        }
        StmtKind::Validate { on_fail, .. } => on_fail.as_deref().is_some_and(uses_prompt),
        StmtKind::Seq { body } | StmtKind::Parallel { body } => body.iter().any(uses_prompt),
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => uses_prompt(then_branch) || else_branch.as_deref().is_some_and(uses_prompt),
        StmtKind::Until { body, on_limit, .. } => {
            body.iter().any(uses_prompt) || on_limit.as_deref().is_some_and(uses_prompt)
        }
        StmtKind::Log { .. } | StmtKind::Fail { .. } | StmtKind::Return { .. } => false,
    }
}

struct Editor {
    fields: Vec<(String, String)>,
    // One past the last field is the confirmation screen.
    index: usize,
    cursor: usize,
}

impl Editor {
    fn new(program: &Program, params: &Params) -> Self {
        let fields: Vec<_> = if let Some(specs) = &program.params {
            specs
                .iter()
                .map(|spec| {
                    let value = params.get(&spec.name).or(spec.default.as_ref());
                    (spec.name.clone(), value.cloned().unwrap_or_default())
                })
                .collect()
        } else {
            let mut fields = params.clone();
            if !fields.contains_key("prompt") && program.body.iter().any(uses_prompt) {
                fields.insert("prompt".into(), String::new());
            }
            fields.into_iter().collect()
        };
        let cursor = fields.first().map_or(0, |(_, value)| value.len());
        Self {
            fields,
            index: 0,
            cursor,
        }
    }

    // Return true only on explicit confirmation, even when there are no fields.
    fn key(&mut self, key: &Key) -> bool {
        if *key == Key::Enter && self.index == self.fields.len() {
            return true;
        }
        if matches!(key, Key::Up | Key::Down | Key::Enter) {
            let next = if *key == Key::Up {
                self.index.saturating_sub(1)
            } else {
                (self.index + 1).min(self.fields.len())
            };
            if next != self.index {
                self.index = next;
                self.cursor = self.fields.get(next).map_or(0, |(_, value)| value.len());
            }
            return false;
        }
        let Some((_, value)) = self.fields.get_mut(self.index) else {
            return false;
        };
        match key {
            Key::Left | Key::Backspace if self.cursor > 0 => {
                self.cursor = value[..self.cursor].char_indices().next_back().unwrap().0;
                if *key == Key::Backspace {
                    value.remove(self.cursor);
                }
            }
            Key::Right if self.cursor < value.len() => {
                self.cursor += value[self.cursor..].chars().next().unwrap().len_utf8();
            }
            Key::Char('\u{15}') => {
                value.clear();
                self.cursor = 0;
            }
            Key::Char(ch) if !ch.is_control() => {
                value.insert(self.cursor, *ch);
                self.cursor += ch.len_utf8();
            }
            _ => {}
        }
        false
    }

    // Keep the insertion point visible even when the value is wider than its row.
    fn input(&self, value: &str, width: usize) -> String {
        let (left, right) = value.split_at(self.cursor);
        let mut room = width.saturating_sub(1);
        let mut before = Vec::new();
        for ch in left.chars().rev().map(printable) {
            let n = console::char_width(ch);
            if n > room {
                break;
            }
            room -= n;
            before.push(ch);
        }
        let mut line: String = before.into_iter().rev().collect();
        line.push('│');
        for ch in right.chars().map(printable) {
            let n = console::char_width(ch);
            if n > room {
                break;
            }
            room -= n;
            line.push(ch);
        }

        line
    }

    fn lines(&self, height: usize, width: usize, title: &str, stats: &str) -> Vec<String> {
        if height == 0 || width == 0 {
            return vec![];
        }
        let count = self.fields.len();
        let confirm = self.index == count;
        let mut lines = Vec::new();
        if height >= 3 {
            let phase = if confirm {
                "Confirm".to_owned()
            } else {
                format!("Edit  {}/{}", self.index + 1, count)
            };
            lines.push(super::pair(
                &console::bold(&format!(" Rerun workflow  ·  {title}")),
                &console::bold_cyan(&phase),
                width,
            ));
        }
        if height >= 9 {
            lines.push(console::dim(&"─".repeat(width)));
        }
        let hints = if !confirm {
            "Enter next  Esc back  ↑↓ field  ←→ move  Ctrl+U clear  Backspace delete"
        } else if count > 0 {
            "Enter start  Esc back  ↑ edit parameters"
        } else {
            "Enter start  Esc back"
        };
        let max_hints = height.saturating_sub(lines.len() + 1).min(3);
        let shortcuts = super::shortcut_rows(hints, width, max_hints);
        let footer: Vec<_> = stats
            .lines()
            .flat_map(|line| console::wrap_visible_words(line, width))
            .take(height.saturating_sub(8))
            .collect();
        let bottom = height - footer.len() - shortcuts.len();
        let space = bottom - lines.len();
        let framed = space >= 6 && width >= 32;
        let card = if framed { (width - 4).min(100) } else { width };
        let margin = " ".repeat((width - card) / 2);
        let inner = card - if framed { 4 } else { 0 };
        let mut body = Vec::new();
        let room = space - if framed { 2 } else { 0 };
        if confirm || room >= 3 {
            body.push(if confirm {
                console::bold_yellow("Start a new run?")
            } else {
                console::bold_cyan("Parameters")
            });
        }
        if room >= 5 {
            body.push(console::dim(if confirm {
                "Starts at step 1 with a new run ID."
            } else {
                "Edit the values from the previous run."
            }));
            body.push(String::new());
        }
        let rows = room - body.len();
        let shown = rows.min(count);
        let start = self.index.saturating_sub(shown / 2).min(count - shown);
        let label = self
            .fields
            .iter()
            .map(|(name, _)| console::visible_width(name))
            .max()
            .unwrap_or(0)
            .min(inner / 3);
        if count == 0 && rows > 0 {
            body.push(console::dim("No parameters"));
        }
        for (i, (name, value)) in self.fields.iter().enumerate().skip(start).take(shown) {
            let active = i == self.index;
            let prefix = if inner >= 9 {
                let name =
                    console::truncate_visible(&name.replace(char::is_control, "�"), label, "…");
                let padding = " ".repeat(label.saturating_sub(console::visible_width(&name)));
                format!("{} {name}{padding}  ", if active { "▶" } else { " " })
            } else {
                String::new()
            };
            let available = inner.saturating_sub(console::visible_width(&prefix));
            let text = if active {
                self.input(value, available)
            } else if value.is_empty() {
                console::dim("(empty)")
            } else {
                let preview: String = value.chars().take(available + 1).map(printable).collect();
                console::truncate_visible(&preview, available, "…")
            };
            let row = format!("{prefix}{text}");
            if active {
                let padding = " ".repeat(inner.saturating_sub(console::visible_width(&row)));
                body.push(console::selected(&console::bold_cyan(&format!(
                    "{row}{padding}"
                ))));
            } else {
                body.push(format!("{}{text}", console::cyan(&prefix)));
            }
        }
        if framed {
            let bar = "─".repeat(card - 2);
            let rail = console::dim("│");
            lines.resize(lines.len() + (room - body.len()) / 3, String::new());
            lines.push(format!("{margin}{}", console::dim(&format!("╭{bar}╮"))));
            for row in body {
                let row = console::truncate_visible(&row, inner, "…");
                let pad = " ".repeat(inner.saturating_sub(console::visible_width(&row)));
                lines.push(format!("{margin}{rail} {row}{pad} {rail}"));
            }
            lines.push(format!("{margin}{}", console::dim(&format!("╰{bar}╯"))));
        } else {
            lines.extend(body);
        }
        lines.resize(bottom, String::new());
        lines.extend(footer);
        lines.extend(shortcuts.iter().map(|line| console::bold_cyan(line)));
        lines
            .into_iter()
            .map(|line| console::truncate_visible(&line, width, "…"))
            .collect()
    }
}

fn printable(ch: char) -> char {
    if ch.is_control() {
        '�'
    } else {
        ch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_order_defaults_and_unicode_edits() {
        let program =
            dfl::check_source(r#"(dfl 1 :params ((zeta) (alpha :default "fallback"))) (log "ok")"#)
                .unwrap();
        let params = Params::from([("zeta".into(), "界é".into())]);
        let mut editor = Editor::new(&program, &params);
        assert_eq!(editor.fields[0].0, "zeta");
        assert_eq!(editor.fields[1].1, "fallback");
        for key in [
            Key::Left,
            Key::Backspace,
            Key::Char('y'),
            Key::Right,
            Key::Char('!'),
            Key::Enter,
            Key::Char('\u{15}'),
            Key::Down,
            Key::Up,
            Key::Char('x'),
            Key::Enter,
        ] {
            assert!(!editor.key(&key));
        }
        assert_eq!(editor.fields[0].1, "yé!");
        assert_eq!(editor.fields[1].1, "x");
        assert!(!editor.key(&Key::Char('y')));
        assert!(!editor.key(&Key::Char('\u{12}')));
        assert!(editor.key(&Key::Enter));
    }

    #[test]
    fn open_inputs_include_missing_prompt_only_for_templates() {
        let program = dfl::check_source(r#"(dfl 1)(agent a)(seq (run a "{{prompt}}"))"#).unwrap();
        let mut params = Params::from([("a".into(), "value".into())]);
        let editor = Editor::new(&program, &params);
        assert_eq!(editor.fields[0].1, "value");
        assert_eq!(editor.fields[1], ("prompt".into(), String::new()));
        params.insert("prompt".into(), "prior".into());
        assert_eq!(Editor::new(&program, &params).fields[1].1, "prior");
        let literal = dfl::check_source(r#"(dfl 1)(log "{{prompt}}")"#).unwrap();
        let mut empty = Editor::new(&literal, &Params::new());
        assert!(empty.fields.is_empty());
        assert!(!empty.key(&Key::Char('Y')));
        assert!(!empty.key(&Key::Char('\u{12}')));
        assert!(empty.key(&Key::Enter));
    }

    #[test]
    fn resize_and_control_text_stay_inside_frame() {
        let program = dfl::check_source(r#"(dfl 1)(log "ok")"#).unwrap();
        let value = "\x1b]bad\n界".repeat(50);
        let params = Params::from([("prompt".into(), value.clone())]);
        let mut editor = Editor::new(&program, &params);
        for key in [Key::Other, Key::Enter] {
            editor.key(&key);
            for (h, w) in [(0, 0), (1, 1), (2, 8), (4, 17), (24, 79)] {
                let lines = editor.lines(h, w, "dfl - example", "stats  3 steps");
                assert!(lines.len() <= h);
                assert!(lines
                    .iter()
                    .all(|s| console::visible_width(s) <= w && !s.contains(char::is_control)));
            }
        }
        assert_eq!(editor.fields[0].1, value);
    }
}
