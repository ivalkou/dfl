use super::{check_path, choices::Choices, console, input_line, preview, GateRequest, Path};

pub(super) struct Review<'a> {
    pub request: &'a GateRequest,
    pub workflow: &'a str,
    pub run_id: &'a str,
    policy: &'a str,
    files: Vec<&'a str>,
    pub index: usize,
    text: String,
    label: String,
    pub details: bool,
    body: Vec<String>,
    width: usize,
    pub top: usize,
    pub action: Option<&'static str>,
    pub comment: String,
    pub cursor: usize,
    pub notice: String,
    pub choices: Option<Choices<'a>>,
}

impl<'a> Review<'a> {
    pub fn new(
        request: &'a GateRequest,
        workflow: &'a str,
        run_id: &'a str,
        policy: &'a str,
    ) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        let files = request
            .reads
            .iter()
            .chain(&request.writes)
            .map(String::as_str)
            .filter(|path| seen.insert(*path))
            .collect();
        Self {
            request,
            workflow,
            run_id,
            policy,
            files,
            index: 0,
            text: String::new(),
            label: String::new(),
            details: false,
            body: Vec::new(),
            width: 0,
            top: 0,
            action: None,
            comment: String::new(),
            cursor: 0,
            notice: String::new(),
            choices: request.choices.as_ref().map(Choices::new),
        }
    }

    fn file(&self) -> Option<&'a str> {
        self.files.get(self.index).copied()
    }

    pub fn writable(&self) -> Option<&'a str> {
        self.file()
            .filter(|path| self.request.writes.iter().any(|s| s == path))
    }

    pub fn select(&mut self, step: isize, workspace: &Path, artifacts: &Path) {
        if self.files.is_empty() {
            return;
        }
        self.index = (self.index as isize + step).rem_euclid(self.files.len() as isize) as usize;
        let path = Path::new(self.files[self.index]);
        self.label = if let Ok(rel) = path.strip_prefix(artifacts) {
            format!("artifacts/{}", rel.display())
        } else {
            path.strip_prefix(workspace)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        self.text = if check_path(path, workspace, artifacts) {
            preview(path)
        } else {
            "Preview unavailable. Check the file location and refresh.".into()
        };
        self.width = 0;
        self.top = 0;
    }

    pub fn toggle_details(&mut self) {
        self.details = !self.details;
        self.top = 0;
        self.width = 0;
    }

    fn content(&self, width: usize) -> Vec<String> {
        let w = width.saturating_sub(4).max(1);
        let (task, rules) = self
            .request
            .instructions
            .split_once("\n\nDocument contracts:\n")
            .unwrap_or((&self.request.instructions, ""));
        let mut lines: Vec<String> = console::live_markdown(task, w)
            .into_iter()
            .map(|s| format!("  {s}"))
            .collect();
        if let Some(path) = self.file() {
            let mode = if self.writable().is_some() {
                "editable"
            } else {
                "read only"
            };
            let file = console::diagnostic_text(&self.label);
            lines.push(String::new());
            lines.push(format!(
                " {}  {}  {}",
                console::bold_cyan(&format!("{}/{}", self.index + 1, self.files.len())),
                console::bold(&file),
                console::dim(mode)
            ));
            if self.details {
                lines.extend(
                    console::wrap_visible_line(&console::diagnostic_text(path), w)
                        .into_iter()
                        .map(|s| format!("  {}", console::dim(&s))),
                );
            }
            lines.push(String::new());
            let rendered = if self.details && !rules.is_empty() {
                Vec::new()
            } else if path.ends_with(".md") {
                console::live_markdown(&self.text, w)
            } else {
                self.text
                    .lines()
                    .flat_map(|line| console::wrap_visible_line(&console::diagnostic_text(line), w))
                    .collect()
            };
            lines.extend(
                rendered
                    .into_iter()
                    .map(|s| format!(" {} {s}", console::cyan("│"))),
            );
        }
        if self.details && !rules.is_empty() {
            lines.push(String::new());
            lines.push(format!(" {}", console::bold_cyan("Document contracts")));
            lines.extend(
                console::live_markdown(rules, w)
                    .into_iter()
                    .map(|s| format!("  {s}")),
            );
        }
        lines
    }

    fn footer(&self, w: usize) -> Vec<String> {
        if let Some(action) = self.action {
            let label = if action == "revise" {
                console::bold_yellow("Review comment:")
            } else {
                console::bold_red("Rejection reason (optional):")
            };
            let mut rows = vec![
                format!(" {label}"),
                format!(
                    " {} {}",
                    console::cyan("❯"),
                    input_line(&self.comment, self.cursor, w.saturating_sub(3))
                ),
            ];
            let hints = console::shortcut_rows(
                "[Enter] submit  [Esc] cancel  [←/→] move  [Ctrl+U] clear",
                w.saturating_sub(1),
                2,
            );
            rows.extend(hints.iter().map(|line| console::dim(&format!(" {line}"))));
            return rows;
        }
        let mut actions = if let Some(choices) = &self.choices {
            if choices.editing() {
                return console::shortcut_rows(
                    "[Tab] Save answer  [Enter] New line  [Esc] Cancel  [Ctrl+U] Clear",
                    w.saturating_sub(1),
                    2,
                )
                .into_iter()
                .map(|line| console::dim(&format!(" {line}")))
                .collect();
            }
            vec![
                console::bold_green("[Enter] Confirm"),
                console::cyan(choices.hints()),
            ]
        } else {
            vec![console::bold_green("[a] Approve step")]
        };
        if self.request.allow_revise {
            actions.push(console::bold_yellow("[c] Request changes"));
        }
        actions.push(console::bold_red("[r] Reject"));
        if self.writable().is_some() {
            actions.push(console::cyan("[e] Edit"));
        }
        actions.push(console::cyan("[f] Refresh"));
        actions.push(console::cyan("[3] Changes"));
        actions.push(console::cyan("[4] Artifacts"));
        actions.push(console::dim("[q] Suspend"));
        let mut rows = vec![];
        let mut row = String::new();
        for action in actions {
            if !row.is_empty()
                && console::visible_width(&row) + 2 + console::visible_width(&action) > w
            {
                rows.push(std::mem::take(&mut row));
            }
            row.push_str(if row.is_empty() { " " } else { "  " });
            row.push_str(&action);
        }
        rows.push(row);
        rows
    }

    pub fn lines(&mut self, h: usize, w: usize) -> Vec<String> {
        if h == 0 || w == 0 {
            return vec![];
        }
        let mut lines = Vec::new();
        let rule = console::dim(&"─".repeat(w));
        if h >= 4 {
            lines.push(format!(
                " {}  ·  {}  ·  {}  ·  round {}",
                console::bold_cyan(&console::diagnostic_text(self.workflow)),
                console::bold(&console::diagnostic_text(&self.request.name)),
                console::yellow("◇ Waiting for review"),
                self.request.round
            ));
        }
        if h >= 5 {
            lines.push(format!(" {}", console::cyan(self.policy)));
        }
        if h >= 10 {
            lines.push(console::dim(&format!(
                " run {}  ·  request {}",
                console::diagnostic_text(self.run_id),
                console::diagnostic_text(&self.request.request_id)
            )));
            lines.push(rule.clone());
        }
        let mut footer = self.footer(w);
        if !self.notice.is_empty() {
            footer.insert(
                0,
                format!(
                    " {}",
                    console::bold_yellow(&console::diagnostic_text(&self.notice))
                ),
            );
        }
        if self.width != w {
            self.body = self.content(w);
            self.width = w;
        }
        let choices = self.choices.as_ref().filter(|_| self.action.is_none());
        let show_hints = h >= 9 && self.action.is_none() && !choices.is_some_and(Choices::editing);
        if let Some(choices) = choices {
            let room =
                h.saturating_sub(lines.len() + usize::from(h >= 9) + usize::from(show_hints));
            // Keep both the question and focused answer visible on small screens.
            let budget = room.saturating_sub(usize::from(room > 1 && !self.body.is_empty()));
            footer.truncate(budget.saturating_sub(1));
            let height = (budget - footer.len()).min((h / 3).max(1));
            let mut rows = choices.lines(height, w);
            rows.extend(footer);
            footer = rows;
        }
        let reserved = footer.len() + usize::from(h >= 9) + usize::from(show_hints);
        let available = h.saturating_sub(lines.len() + reserved);
        let end = self.body.len().saturating_sub(available);
        self.top = self.top.min(end);
        lines.extend(self.body.iter().skip(self.top).take(available).cloned());
        lines.resize(lines.len().max(h.saturating_sub(reserved)), String::new());
        if show_hints {
            let mut hints = vec![];
            if end > 0 {
                hints.push(format!(
                    "[{}] scroll  {}–{}/{}",
                    if choices.is_some() { "k/j" } else { "↑/↓" },
                    self.top + 1,
                    self.top + available,
                    self.body.len()
                ));
            }
            if self.files.len() > 1 {
                hints.push("[←/→] or [Tab] documents".to_owned());
            }
            hints.push(
                if self.details {
                    "[d] hide details"
                } else if self
                    .request
                    .instructions
                    .contains("\n\nDocument contracts:\n")
                {
                    "[d] paths & contracts"
                } else {
                    "[d] details"
                }
                .to_owned(),
            );
            lines.push(console::dim(&format!(" {}", hints.join("   ·   "))));
        }
        if h >= 9 {
            lines.push(rule);
        }
        lines.extend(footer);
        lines
            .into_iter()
            .take(h)
            .map(|s| console::truncate_visible(&s, w, "…"))
            .collect()
    }
}
