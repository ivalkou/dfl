//! The terminal monitor owns the alternate screen. Workers only publish progress.
mod changes;
pub(crate) use changes::finish_viewers;
mod publication;
pub mod summary;
use publication::Operation;
mod repeat;
use crate::tui::console::{self, shortcut_rows};
use crate::tui::{
    artifacts::Artifacts,
    terminal::{Frame, Key, Tail},
    view::Live,
};
use changes::Changes;
use dfl::ast::Program;
use std::{
    io::{self, Write},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy, PartialEq)]
enum View {
    Workflow,
    Result,
    Changes,
    Artifacts,
}

enum Status {
    ReadOnly,
    Completed,
    AutoApplyFailed,
    Failed,
    Interrupted,
}

impl Status {
    fn outcome(result: &dfl::Result<()>) -> (Self, &'static str) {
        match result {
            Ok(()) => (Self::Completed, "completed"),
            Err(err) if err.is_publication_failure() => {
                (Self::AutoApplyFailed, "completed; auto-apply failed")
            }
            Err(err) if err.is_interrupted() => (Self::Interrupted, "interrupted"),
            Err(_) => (Self::Failed, "failed"),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::ReadOnly => "Read only".into(),
            Self::Completed | Self::AutoApplyFailed => console::bold_green("Completed"),
            Self::Failed => console::bold_red("Failed"),
            Self::Interrupted => console::bold_yellow("Interrupted"),
        }
    }

    fn notice(&self) -> Option<String> {
        match self {
            Self::Completed => Some(console::bold_green("✓ Workflow completed")),
            Self::AutoApplyFailed => Some(format!(
                "{}  ·  {}",
                console::bold_green("✓ Workflow completed"),
                console::bold_red("Auto-apply failed")
            )),
            Self::Failed => Some(console::bold_red("✗ Workflow failed")),
            Self::Interrupted => Some(console::bold_yellow("■ Workflow interrupted")),
            _ => None,
        }
    }
}

pub struct Dashboard {
    pane: Live,
    title: String,
    started: Instant,
    frame: Frame,
    view: View,
    changes: Changes,
    artifacts: Artifacts,
    editor_error: Option<String>,
    result_scroll: Tail,
    read_only: bool,
    partial: Vec<String>,
    partial_width: usize,
    seen: usize,
}

pub enum Action {
    Exit,
    Resume,
    Rerun(dfl::ast::Params),
}

type Steps = std::collections::HashMap<String, console::LiveStep>;

pub fn publication_label(state: &str, auto_apply: Option<bool>) -> String {
    let policy = match auto_apply {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    };
    let state = match state {
        "pending" => "Private",
        "applied" => "Applied",
        "conflicted" => "Conflicted",
        "rolled_back" => "Rolled back",
        "discarded" => "Discarded",
        other => other,
    };
    format!("Isolated  ·  {state}  ·  Auto-apply {policy}")
}

/// Borrow the gate screen to inspect changes. Only navigation is available:
/// never enter the stopped-run publication or confirmation handlers here.
pub(crate) fn review_changes(
    tty: &mut crate::tui::terminal::Terminal,
    frame: &mut Frame,
    run: &Path,
    policy: &str,
) -> dfl::Result<()> {
    let mut changes = Changes::default();
    changes.attach_live(run.to_owned());
    loop {
        let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
        let (h, w) = (size.0, size.1.saturating_sub(1).max(1));
        changes.publication_changed();
        changes.refresh(w, false);
        let mut lines = vec![format!(
            " {}  ·  {}  ·  {}",
            console::bold_cyan("[3] Changes"),
            console::yellow("Read only"),
            console::dim("Workspace diff excludes artifacts")
        )];
        if h >= 6 {
            lines.push(format!(" {}", console::dim(policy)));
            lines.push(console::dim(&"─".repeat(w)));
        }
        let hints = changes.review_hints(w);
        let body = h.saturating_sub(lines.len() + hints.len());
        lines.extend(changes.lines(body, w));
        lines.resize(h.saturating_sub(hints.len()), String::new());
        lines.extend(hints.iter().map(|line| console::dim(line)));
        for line in &mut lines {
            *line = console::truncate_visible(line, w, "…");
        }
        frame
            .draw(&mut io::stdout().lock(), &lines, size)
            .map_err(|e| dfl::Error::runtime(format!("gate display: {e}"), None))?;
        let key = if changes.needs_poll() {
            tty.tick_key()?
        } else {
            tty.view_key(size)?
        };
        match key.shortcut() {
            Key::Exit | Key::Esc | Key::Char('3' | 'q') => return Ok(()),
            Key::Enter if changes.fullscreen() => changes.key(&Key::Esc),
            key => changes.key(&key),
        }
    }
}

pub fn read_only(
    tty: &mut crate::tui::terminal::Terminal,
    dir: &Path,
    auto_apply: Option<bool>,
    title: String,
    steps: Vec<(String, String, console::LiveStep)>,
    report: Vec<console::ReportBlock>,
    stats: Vec<String>,
) -> dfl::Result<()> {
    let mut screen = Dashboard::new(Live::recorded(&steps), title, true);
    screen
        .changes
        .attach(dir.to_owned(), auto_apply.is_some(), false);
    screen.changes.auto_apply = auto_apply;
    let saved = steps.into_iter().map(|(id, _, step)| (id, step)).collect();
    screen.browse(
        tty,
        Status::ReadOnly,
        &report,
        &stats.join("  ·  "),
        &saved,
        None,
    )?;
    Ok(())
}

fn view_header(left: &str, width: usize, active: View, unread: bool) -> String {
    let compact = 23 + usize::from(unread);
    if width < compact {
        return console::truncate_visible(left, width, "…");
    }
    let tab = |view, number, name: &str| {
        let marker = if view == View::Result && unread {
            console::bold_green("● ")
        } else {
            String::new()
        };
        let label = if width >= 66 {
            format!("[{number}] {marker}{name}")
        } else {
            format!("[{number}]{}", marker.trim_end())
        };
        if active == view {
            console::bold_cyan(&format!("▶ {label}"))
        } else {
            format!("  {label}")
        }
    };
    let tabs = format!(
        "{} {} {} {}",
        tab(View::Workflow, 1, "Workflow"),
        tab(View::Result, 2, "Result"),
        tab(View::Changes, 3, "Changes"),
        tab(View::Artifacts, 4, "Artifacts")
    );
    pair(left, &tabs, width)
}

fn pair(left: &str, right: &str, width: usize) -> String {
    let room = width.saturating_sub(console::visible_width(right));
    let left = console::truncate_visible(left, room.saturating_sub(1), "…");
    format!(
        "{left}{}{right}",
        " ".repeat(room.saturating_sub(console::visible_width(&left)))
    )
}

impl Dashboard {
    fn new(pane: Live, title: String, read_only: bool) -> Self {
        let _ = write!(io::stdout(), "\x1b[?1049h\x1b[?25l");
        Self {
            pane,
            title,
            started: Instant::now(),
            frame: Frame::default(),
            view: View::Workflow,
            changes: Changes::default(),
            artifacts: Artifacts::default(),
            editor_error: None,
            result_scroll: Tail::default(),
            read_only,
            partial: vec![],
            partial_width: 0,
            seen: 0,
        }
    }
    pub fn open(program: &Program, base: &Path, file: &Path) -> Self {
        let mut screen = Self::new(
            Live::new(program, base, file),
            console::workflow_title(file),
            false,
        );
        console::live_start();
        screen.draw();
        screen
    }
    pub fn finish(
        &mut self,
        tty: &mut crate::tui::terminal::Terminal,
        result: &dfl::Result<()>,
        program: &Program,
        params: &dfl::ast::Params,
    ) -> dfl::Result<Action> {
        self.frame = Frame::default();
        // Validation and locking can fail before a run exists. Never wait for those.
        let (status, suffix) = Status::outcome(result);
        let failed = matches!(status, Status::Failed | Status::AutoApplyFailed);
        let Some((mut report, stats)) = console::live_report(failed) else {
            return Ok(Action::Exit);
        };
        if let Some(err) = result.as_ref().err().filter(|_| failed) {
            if err.is_workflow_failure() {
                report.push(console::ReportBlock::Text(console::bold("Reason")));
                report.extend(err.message.lines().map(|line| {
                    console::ReportBlock::Text(console::red(&console::diagnostic_text(line)))
                }));
            } else {
                report.extend(
                    err.to_string()
                        .lines()
                        .map(console::red)
                        .map(console::ReportBlock::Text),
                );
            }
        }
        let _title = console::begin_run_title(
            console::title_enabled(true),
            &format!("{} [{suffix}]", self.title),
        );
        self.browse(
            tty,
            status,
            &report,
            &stats,
            &console::live_steps(),
            Some((program, params)),
        )
    }

    fn browse(
        &mut self,
        tty: &mut crate::tui::terminal::Terminal,
        status: Status,
        report: &[console::ReportBlock],
        stats: &str,
        steps: &Steps,
        rerun: Option<(&Program, &dfl::ast::Params)>,
    ) -> dfl::Result<Action> {
        self.changes.invalidate();
        let interrupted = matches!(status, Status::Interrupted);
        let partial = matches!(status, Status::Failed | Status::Interrupted);
        let publication_failed = matches!(status, Status::AutoApplyFailed);
        let rerun_key = if partial { '\u{12}' } else { 'r' };
        let notice = status.notice();
        let status = status.label();
        let mut unread = notice.is_some();
        let mut report_width = 0;
        let can_resume = partial
            && !self.read_only
            && report
                .iter()
                .any(|block| matches!(block, console::ReportBlock::Resume(_)));
        let mut hide_resume = false;
        let mut content = Vec::new();
        self.attach_run();
        let revision = self.changes.run.as_deref().and_then(publication::revision);
        loop {
            let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
            let h = size.0.max(1);
            let w = size.1.saturating_sub(1).max(1);
            // Reserve at least one content row, even in a short split pane.
            self.observe(w, false);
            let changes = self.view == View::Changes;
            let show_notice = (!changes || publication_failed) && notice.is_some() && h >= 5;
            let pending = !self.read_only && self.changes.publication() == Some("pending");
            let offer_apply = pending && !(changes && self.changes.fullscreen());
            let publication = h >= 6 && self.changes.publication().is_some();
            let apply_hint = offer_apply && publication;
            let metadata = self.metadata(h, w);
            let notices = usize::from(show_notice) + metadata.len() + usize::from(apply_hint);
            if partial
                && !hide_resume
                && !matches!(self.changes.publication(), None | Some("pending"))
            {
                hide_resume = true;
                report_width = 0;
                console::live_clear_resume();
            }
            let resumable = can_resume && !hide_resume;
            let operations = if changes && !self.read_only {
                Operation::available(&self.changes)
            } else if offer_apply {
                vec![Operation::Apply]
            } else {
                vec![]
            };
            let mut actions = String::new();
            for op in &operations {
                if matches!(op, Operation::Apply) && apply_hint {
                    continue;
                }
                actions.push_str(&op.hint());
                actions.push_str("  ");
            }
            actions.push_str(if self.read_only {
                "[q] exit"
            } else if resumable && interrupted {
                "[r] resume  [Ctrl+R] rerun  [q] exit"
            } else if resumable {
                "[r] retry  [Ctrl+R] rerun  [q] exit"
            } else if partial {
                "[Ctrl+R] rerun  [q] exit"
            } else {
                "[r] rerun  [q] exit"
            });
            self.pane.prepare_details(steps, w);
            let shortcuts = self.browse_shortcuts(&actions, h, w, notices);
            let reserved = 1 + shortcuts.len() + notices;
            let footer: Vec<_> = stats
                .lines()
                .flat_map(|line| console::wrap_visible_words(line, w))
                .take(if matches!(self.view, View::Changes | View::Artifacts) {
                    0
                } else {
                    h.saturating_sub(reserved + 1)
                })
                .collect();
            let rows = h.saturating_sub(reserved + footer.len());
            let mode = self.mode();
            if mode == "Result" && rows > 0 {
                unread = false;
            }
            let label = &status;
            let header = format!(" {label}  ·  {mode}  ·  {}", self.title);
            let mut lines = vec![view_header(&header, w, self.view, unread)];
            lines.extend(metadata);
            let body_end = lines.len() + rows;
            if mode == "Result" {
                if w != report_width {
                    report_width = w;
                    content = report
                        .iter()
                        .filter(|block| {
                            !hide_resume || !matches!(block, console::ReportBlock::Resume(_))
                        })
                        .flat_map(|block| block.lines(w))
                        .collect();
                }
                lines.extend(Self::result_rows(&mut self.result_scroll, &content, rows));
            } else {
                lines.extend(self.workflow(rows, w, steps));
            }
            if h >= 2 {
                lines.resize(body_end, String::new());
                if let Some(message) = notice.as_ref().filter(|_| show_notice) {
                    let hint = if unread {
                        "  ·  Press [2] to view result"
                    } else {
                        ""
                    };
                    lines.push(format!(" {message}{hint}"));
                }
                if apply_hint {
                    let review = if changes { "" } else { "  [3] Review" };
                    lines.push(format!(
                        " {}{review}",
                        console::bold_yellow(&Operation::Apply.hint())
                    ));
                }
                lines.extend(footer);
                lines.extend(shortcuts.iter().map(|line| console::bold_cyan(line)));
            }
            for line in &mut lines {
                *line = console::truncate_visible(line, w, "…");
            }
            self.frame
                .draw(&mut io::stdout().lock(), &lines, size)
                .map_err(|e| dfl::Error::runtime(format!("terminal output: {e}"), None))?;
            let key = if (changes || self.workflow_graph()) && self.changes.needs_poll() {
                tty.tick_key()?
            } else if publication {
                loop {
                    let key = tty.tick_key()?;
                    if key != Key::Other
                        || self.changes.publication_changed()
                        || console::terminal_size_for_fd(1).unwrap_or((24, 80)) != size
                    {
                        break key;
                    }
                }
            } else {
                tty.view_key(size)?
            };
            let mut key = key.shortcut();
            let leaving = pending && matches!(key, Key::Exit | Key::Char('q'));
            if leaving {
                key = publication::exit_prompt(tty, &mut self.frame, &mut self.changes)?;
                if key == Key::Char('3') {
                    self.changes.show_all();
                }
            }
            let operation = if leaving && key == Key::Char(Operation::Apply.binding().0) {
                Some(Operation::Apply)
            } else {
                operations
                    .into_iter()
                    .find(|op| key == Key::Char(op.binding().0))
            };
            if let Some(operation) = operation {
                if let Some(action) =
                    operation.confirm(tty, &mut self.frame, &self.changes, partial, revision)?
                {
                    // A pending confirmation can be interrupted with Ctrl+C.
                    // Leave the signal set so the next read uses the exit prompt.
                    if !pending || !matches!(action, Action::Exit) {
                        return Ok(action);
                    }
                }
                self.changes.invalidate();
                continue;
            }
            match key {
                Key::Char('r') if resumable => {
                    // Keep the selected view, but rebuild Result for the next attempt.
                    self.partial_width = 0;
                    self.result_scroll = Default::default();
                    console::live_start();
                    return Ok(Action::Resume);
                }
                Key::Exit | Key::Char('q') => return Ok(Action::Exit),
                Key::Char(ch) if ch == rerun_key => {
                    if let Some((program, params)) = rerun {
                        if let Some(values) =
                            repeat::edit(tty, &mut self.frame, program, params, &self.title, stats)?
                        {
                            return Ok(Action::Rerun(values));
                        }
                    }
                }
                key => self.command(&key, |run, path| tty.edit_artifact(run, path)),
            }
        }
    }
    fn workflow_graph(&self) -> bool {
        self.view == View::Workflow && self.pane.graph()
    }
    fn mode(&self) -> &'static str {
        match self.view {
            View::Changes => "Changes",
            View::Artifacts => "Artifacts",
            View::Result if !self.in_details() => "Result",
            _ => self.pane.mode(),
        }
    }
    fn browse_shortcuts(&self, actions: &str, h: usize, w: usize, notices: usize) -> Vec<String> {
        // Keep the header, notices (including Apply) and one body row before shortcuts.
        let spare = h.saturating_sub(2 + notices);
        let max_hints = spare.saturating_sub(1).clamp(1, 3).min(spare);
        let mut hints = self.hints(actions);
        if self.view == View::Artifacts && !self.read_only {
            hints.push_str("  [e] editor");
        }
        shortcut_rows(&hints, w, max_hints)
    }
    fn hints(&self, actions: &str) -> String {
        let nav = match self.mode() {
            "Changes" => {
                return format!(
                    "{}{}  {actions}",
                    self.changes.external_hint(),
                    self.changes.hints()
                )
            }
            "Artifacts" => "[↑/↓] navigate  [Enter] full view  [Esc] back",
            "Tree" => "[↑/↓] step  [Enter] details  [Space] fold  [v] Graph",
            "Graph" => "[↑/↓] step  [Enter] details  [←/→] pan  [v] Tree",
            "Details" if self.pane.expanded() => "[Esc] back  [l] collapse  [↑/↓] scroll",
            "Details" => "[Esc] back  [l] expand  [↑/↓] scroll",
            _ => "[↑/↓] scroll  [Enter] details",
        };
        if self.in_details() {
            format!("{nav}{}  {actions}", self.pane.thinking_hint())
        } else {
            format!("{actions}  {nav}")
        }
    }
    fn result_rows(scroll: &mut Tail, content: &[String], rows: usize) -> Vec<String> {
        let start = scroll.start(content.len(), rows);
        content.iter().skip(start).take(rows).cloned().collect()
    }
    pub fn changes_summary(&self) -> Option<&str> {
        self.changes.all_summary()
    }

    pub fn in_details(&self) -> bool {
        self.pane.mode() == "Details"
    }
    fn command(&mut self, key: &Key, edit: impl FnOnce(&Path, &Path) -> dfl::Result<()>) {
        if *key != Key::Other {
            self.editor_error = None;
        }
        if !self.read_only && self.view == View::Artifacts && *key == Key::Char('e') {
            let Some(run) = &self.changes.run else { return };
            if let Some(path) = self.artifacts.selected_file(&run.join("artifacts")) {
                self.editor_error = edit(run, &path)
                    .err()
                    .map(|e| console::diagnostic_text(&e.to_string()));
                self.frame = Frame::default();
            }
        } else {
            self.key(key);
        }
    }
    pub(super) fn key(&mut self, key: &Key) {
        let tabs = [View::Workflow, View::Result, View::Changes, View::Artifacts];
        let current = self.view as usize;
        let target = match key {
            Key::Char(n @ '1'..='4') => Some(tabs[*n as usize - '1' as usize]),
            Key::Char('\t') => Some(tabs[(current + 1) % tabs.len()]),
            Key::BackTab => Some(tabs[(current + tabs.len() - 1) % tabs.len()]),
            _ => None,
        };
        if let Some(view) = target {
            if self.view != view {
                self.changes.invalidate();
            }
            self.view = view;
            if self.in_details() {
                self.pane.key(&Key::Esc);
            }
            return;
        }
        match key {
            _ if self.view == View::Changes => self.changes.key(key),
            _ if self.view == View::Artifacts => {
                if self.artifacts.key(key.clone()) {
                    self.view = View::Workflow;
                }
            }
            Key::Esc if !self.in_details() => {}
            Key::Char('f') if self.read_only || self.in_details() => {}
            Key::Enter => self.pane.key(key),
            _ if self.in_details() => self.pane.key(key),
            Key::Char('v') if self.view == View::Workflow => {
                self.changes.invalidate();
                self.pane.key(&Key::Char('\t'));
            }
            Key::Up if self.view == View::Result => self.result_scroll.up(),
            Key::Down if self.view == View::Result => self.result_scroll.down(),
            Key::Char('f') => self.pane.key(key),
            _ if self.view != View::Result => self.pane.key(key),
            _ => {}
        }
    }
    pub fn draw(&mut self) {
        let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
        let lines = self.lines(size.0, size.1.saturating_sub(1).max(1));
        console::live_draw(|reset| {
            if reset {
                self.frame = Frame::default();
            }
            let _ = self.frame.draw(&mut io::stdout().lock(), &lines, size);
        });
    }
    fn attach_run(&mut self) {
        if self.read_only {
            return;
        }
        if let Some(run) = console::live_run_dir() {
            if self.changes.run.as_ref() != Some(&run) {
                self.artifacts = Artifacts::default();
                self.editor_error = None;
                self.changes = Changes::default();
                self.changes.attach_live(run);
            }
        }
    }
    fn observe(&mut self, width: usize, running: bool) {
        self.attach_run();
        self.changes.publication_changed();
        match self.view {
            View::Changes => self.changes.refresh(width, running),
            _ if self.workflow_graph() => self.changes.refresh(0, running),
            _ => {}
        }
    }
    fn metadata(&self, h: usize, w: usize) -> Vec<String> {
        if h < 6 {
            return vec![];
        }
        let run = self.changes.run.as_deref();
        let mut line = run
            .and_then(Path::file_name)
            .map_or_else(String::new, |id| {
                format!("Run: {}", console::diagnostic_text(&id.to_string_lossy()))
            });
        let mut lines = Vec::new();
        if let Some(label) = self
            .changes
            .publication_label()
            .or_else(|| run.map(|_| "direct".into()))
        {
            if !line.is_empty()
                && console::visible_width(&line) + 5 + console::visible_width(&label) > w
            {
                lines.push(console::dim(&line));
                line = label;
            } else if line.is_empty() {
                line = label;
            } else {
                line.push_str(&format!("  ·  {label}"));
            }
        }
        let path = &self.changes.location;
        if h >= 12 && !path.is_empty() {
            if !line.is_empty()
                && console::visible_width(&line) + 5 + console::visible_width(path) > w
            {
                lines.push(console::dim(&line));
                line.clear();
            }
            if !line.is_empty() {
                line.push_str("  ·  ");
            }
            line.push_str(path);
        }
        if !line.is_empty() {
            lines.push(console::dim(&console::truncate_visible(&line, w, "…")));
        }
        lines
    }
    fn lines(&mut self, h: usize, w: usize) -> Vec<String> {
        self.observe(w, true);
        let mode = self.mode();
        let mut lines = Vec::new();
        let reviewing = matches!(self.view, View::Changes | View::Artifacts);
        if h >= 4 {
            let tick = if mode == "Result" {
                "Partial"
            } else if !reviewing && self.pane.following() {
                "Follow"
            } else {
                ""
            };
            let title = if w < 60 || self.view == View::Workflow {
                format!(" {mode}  ·  {}", self.title)
            } else {
                format!(" {}  ·  {mode}", self.title)
            };
            let header = format!("{}  {}", console::bold(&title), console::bold_cyan(tick));
            lines.push(view_header(&header, w, self.view, false));
        }
        lines.extend(self.metadata(h, w));
        if h >= 12 && !reviewing {
            lines.push(console::dim(&"─".repeat(w)));
        }
        let status = if h >= 5 { console::live_status() } else { None };
        let actions = if self.in_details() || reviewing {
            "[Ctrl+C] interrupt"
        } else {
            "[Ctrl+C] interrupt  [f] follow"
        };
        let stats = usize::from(h >= 3);
        let max_hints = h
            .saturating_sub(lines.len() + stats + usize::from(status.is_some()) + 1)
            .min(3);
        let steps = console::live_steps();
        self.pane.prepare_details(&steps, w);
        let shortcuts = shortcut_rows(&self.hints(actions), w, max_hints);
        // Leave at least half the remaining space for the selected view.
        let footer = stats + shortcuts.len();
        let available = h.saturating_sub(lines.len() + footer);
        let rows: Vec<_> = status.as_deref().unwrap_or_default().lines().collect();
        let panel = rows.len().min(available / 2);
        let body = available - panel;
        if mode == "Result" {
            self.pane.refresh(&steps);
            if self.partial_width != w {
                self.partial.clear();
                self.seen = 0;
                self.partial_width = w;
            }
            let incoming = console::partial_report(self.seen);
            self.seen += incoming.len();
            for block in incoming {
                self.partial.extend(block.lines(w));
            }
            if self.partial.is_empty() && body > 0 {
                lines.push(console::dim(" No output yet"));
            } else {
                lines.extend(Self::result_rows(
                    &mut self.result_scroll,
                    &self.partial,
                    body,
                ));
            }
        } else {
            lines.extend(self.workflow(body, w, &steps));
        }
        if h >= 3 {
            lines.resize(h - footer - panel, String::new());
            let mut heading = format!(
                " {}  {}  ",
                console::bold_cyan("stats"),
                console::format_elapsed_short(self.started.elapsed())
            );
            let remaining = w.saturating_sub(console::visible_width(&heading));
            let usage = console::live_usage(remaining);
            if console::visible_width(&usage) <= remaining {
                heading.push_str(&usage);
            }
            Self::inline_rule(&mut heading, w);
            lines.push(heading);
            if panel > 0 {
                let shown = panel - usize::from(rows.len() > panel);
                lines.extend(rows[..shown].iter().map(|row| format!(" {row}")));
                let hidden = rows.len() - shown;
                if hidden > 0 {
                    let label = format!(" {hidden} more steps");
                    lines.push(if label.len() <= w {
                        label
                    } else {
                        format!("+{hidden}")
                    });
                }
            }
        }
        lines.extend(shortcuts.iter().map(|line| console::dim(line)));
        lines
            .into_iter()
            .take(h)
            .map(|s| console::truncate_visible(&s, w, "…"))
            .collect()
    }
    fn inline_rule(line: &mut String, width: usize) {
        // Keep the existing leading space and never truncate content for decoration.
        let spare = width.saturating_sub(console::visible_width(line));
        if spare >= 3 && line.starts_with(' ') {
            line.insert_str(0, &console::dim("─"));
            line.push(' ');
            line.push_str(&console::dim(&"─".repeat(spare - 2)));
        }
    }
    fn activity_rows(rows: usize) -> usize {
        if rows < 3 {
            0
        } else {
            (rows / 3).clamp(2, 10)
        }
    }
    fn workflow(&mut self, body: usize, w: usize, steps: &Steps) -> Vec<String> {
        let mode = self.mode();
        if self.view == View::Artifacts {
            let Some(run) = &self.changes.run else {
                return vec![console::dim(" Waiting for run directory")];
            };
            let mut lines = self.artifacts.lines(&run.join("artifacts"), w, body);
            if let (Some(error), Some(first)) = (&self.editor_error, lines.first_mut()) {
                *first = console::bold_red(error);
            }
            return lines;
        }
        if mode == "Changes" {
            self.pane.refresh(steps);
            return self.changes.lines(body, w);
        }
        let side = w >= 119 && mode == "Tree" && body >= 4;
        let activity = if side || mode == "Details" {
            0
        } else {
            Self::activity_rows(body)
        };
        let width = if side { w / 2 } else { w };
        let (mut pane, activity) = self.pane.render_with_activity(body, width, steps, activity);
        if !side && activity == 0 {
            return pane;
        }
        let selected = steps.get(self.pane.selected());
        let events = selected.map(|s| s.activity.as_slice()).unwrap_or_default();
        let available = if side { body } else { activity };
        let room = available - 1;
        let text_width = if side {
            w - width - 4
        } else {
            w.saturating_sub(1)
        }
        .max(1);
        let mut content: Vec<_> = events
            .iter()
            .flat_map(|event| event.lines())
            .flat_map(|line| console::wrap_visible_words(line, text_width))
            .map(|line| format!(" {line}"))
            .collect();
        if content.is_empty() {
            content.push(if let Some(step) = selected {
                format!(
                    " {}  {}",
                    step.status,
                    self.pane.step_title(self.pane.selected()).unwrap_or("Step")
                )
            } else {
                console::dim(" Not visited")
            });
        }
        let preview = selected
            .and_then(|s| s.answer.as_deref())
            .filter(|_| room >= 3)
            .map(|text| console::live_markdown(text, text_width))
            .unwrap_or_default();
        let count = preview.len().min(room.saturating_sub(1) / 2);
        let slots = room - count - usize::from(count > 0);
        let mut heading = format!(" {}", console::bold_cyan("Activity"));
        if mode == "Graph" {
            heading.push_str(&self.changes.summary());
        }
        Self::inline_rule(&mut heading, if side { w - width - 3 } else { w });
        let mut recent = vec![heading];
        let start = content.len().saturating_sub(slots);
        recent.extend(content.into_iter().skip(start));
        if count > 0 {
            recent.push(console::bold_cyan(" Output"));
            recent.extend(
                preview
                    .into_iter()
                    .take(count)
                    .map(|line| format!(" {line}")),
            );
        }
        if side {
            pane.resize(body, String::new());
            for (i, line) in pane.iter_mut().enumerate() {
                let gap = width.saturating_sub(console::visible_width(line));
                line.push_str(&" ".repeat(gap));
                line.push_str(&console::dim(" │ "));
                if let Some(event) = recent.get(i) {
                    line.push_str(event);
                }
            }
        } else if activity > 0 {
            pane.resize(body - activity, String::new());
            pane.extend(recent);
        }
        pane
    }
}
impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = write!(io::stdout(), "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
        if !self.read_only {
            console::live_finish();
        }
    }
}

#[test]
fn publication_failure_is_not_an_execution_failure() {
    let error = dfl::Error::publication_failure("conflict".into());
    let spoof = dfl::Error::runtime(error.message.clone(), None);
    let (status, title) = Status::outcome(&Err(error));
    assert!(matches!(status, Status::AutoApplyFailed));
    assert_eq!(title, "completed; auto-apply failed");
    let notice = status.notice().unwrap();
    assert!(notice.contains("Workflow completed") && notice.contains("Auto-apply failed"));
    assert!(matches!(Status::outcome(&Err(spoof)).0, Status::Failed));
}

#[test]
fn shortcuts_wrap_without_splitting_bindings() {
    let hints = "[q] exit  [r] rerun  [↑/↓] step  [Enter] details  [Space] fold";
    for width in [35, 42, 55, 79, 119] {
        let rows = shortcut_rows(hints, width, 3);
        assert!(
            rows.len() <= 3
                && rows
                    .iter()
                    .all(|line| console::visible_width(line) <= width)
        );
        for binding in hints.split("  ") {
            assert!(
                rows.iter().any(|line| line.contains(binding)),
                "{width}: {rows:?}"
            );
        }
    }
    assert_eq!(shortcut_rows(hints, 79, 3).len(), 1);
}

#[cfg(test)]
fn test_dashboard() -> std::mem::ManuallyDrop<Dashboard> {
    let program = dfl::check_source("(dfl 1)(shell test \"echo test\")").unwrap();
    std::mem::ManuallyDrop::new(Dashboard {
        pane: Live::new(&program, Path::new("."), Path::new("test.dfl")),
        title: "dfl - test".into(),
        started: Instant::now(),
        frame: Frame::default(),
        view: View::Workflow,
        changes: Changes::default(),
        artifacts: Artifacts::default(),
        editor_error: None,
        result_scroll: Tail::default(),
        read_only: false,
        partial: vec![],
        partial_width: 0,
        seen: 0,
    })
}

#[test]
fn run_metadata_follows_live_attempts_but_not_in_history() {
    console::with_live_test(|| {
        let mut screen = test_dashboard();
        let dir = Path::new("/repo/.dfl/runs/1700000000000-12345-0");
        assert!(screen.metadata(24, 79).is_empty());
        console::live_set_run_dir(dir);
        for tab in ['1', 'v', '2', '3', '4'] {
            screen.key(&Key::Char(tab));
            let lines = screen.lines(24, 79);
            assert!(
                lines[1].contains("Run: 1700000000000-12345-0  ·  direct  ·  /repo"),
                "{lines:?}"
            );
        }
        console::live_start();
        // Retry keeps the same run while the runner reattaches.
        assert!(screen.lines(24, 79)[1].contains("1700000000000-12345-0"));
        let mut rerun = test_dashboard();
        assert!(!rerun.lines(24, 79).join("\n").contains("Run: "));
        console::live_set_run_dir(Path::new("/other/.dfl/runs/second"));
        assert!(rerun.lines(24, 79)[1].contains("Run: second  ·  direct  ·  /other"));
        screen.read_only = true;
        screen.attach_run();
        assert!(
            screen.metadata(24, 79)[0].contains("Run: 1700000000000-12345-0  ·  direct  ·  /repo")
        );
    });
}

#[test]
fn run_metadata_uses_saved_branch_across_resume_and_history() {
    use std::{fs, process::Command};
    let root = std::env::temp_dir().join(format!("dfl-meta-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    git(&["init", "-q"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/feature/dev"]);
    let run = root.join(".dfl/runs/example");
    fs::create_dir_all(&run).unwrap();
    dfl::isolation::start(&run, &root, true).unwrap();
    git(&["symbolic-ref", "HEAD", "refs/heads/other"]);
    let check = |text: String| {
        assert!(
            text.contains("dfl-meta-") && text.contains("feature/dev"),
            "{text}"
        );
        assert!(text.contains("Isolated") && text.contains("Auto-apply"));
        assert!(!text.contains("workspace") && !text.contains("master") && !text.contains("other"));
    };
    console::with_live_test(|| {
        let mut screen = test_dashboard();
        console::live_set_run_dir(&run);
        console::set_status_footer(
            "private/workspace".into(),
            Some("master".into()),
            screen.started,
            Default::default(),
        );
        check(screen.lines(24, 79).join("\n"));
        console::clear_status_footer();
        check(screen.metadata(24, 79).join("\n"));
    });
    let mut history = test_dashboard();
    history.read_only = true;
    history.changes.attach(run.clone(), true, false);
    history.changes.auto_apply = Some(false);
    check(history.metadata(24, 79).join("\n"));
    fs::write(run.join("isolated"), "legacy").unwrap();
    assert_eq!(dfl::runner::run_location(&run, true, true).1, None);
    let mut direct = test_dashboard();
    let direct_run = root.join(".dfl/runs/direct-id");
    direct.changes.attach_live(direct_run.clone());
    let text = direct.metadata(24, 79).join("\n");
    assert!(
        text.contains("  ·  direct  ·  ") && text.contains("dfl-meta-") && text.contains("other")
    );
    let mut history = test_dashboard();
    history.read_only = true;
    history.changes.attach(direct_run, false, false);
    let text = history.metadata(24, 79).join("\n");
    assert!(text.contains("direct-id  ·  direct  ·  ") && text.contains("dfl-meta-"));
    assert!(!text.contains("other"), "{text}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn run_metadata_drops_path_before_publication_or_id() {
    let mut screen = test_dashboard();
    screen.changes.run = Some("/repo/.dfl/runs/1700000000000-12345-0".into());
    screen.changes.auto_apply = Some(false);
    screen.changes.publication_changed();
    let prefix = "Run: 1700000000000-12345-0";
    let label = screen.changes.publication_label().unwrap();
    screen.changes.location = "界".repeat(80);
    let wide = screen.metadata(24, 79);
    assert_eq!(wide.len(), 2);
    assert!(wide[0].contains(&format!("{prefix}  ·  {label}")));
    assert!(wide[1].contains('…') && console::visible_width(&wide[1]) <= 79);
    let compact = screen.metadata(8, 42);
    assert!(compact[0].contains(prefix));
    assert!(compact[1].contains(&label));
}

#[test]
fn wrapped_pending_metadata_leaves_room_for_completed_and_live_results() {
    console::with_live_test(|| {
        let mut screen = test_dashboard();
        screen.view = View::Result;
        screen.changes.run = Some("/repo/.dfl/runs/1700000000000-12345-0".into());
        screen.changes.auto_apply = Some(false);
        screen.changes.publication_changed();
        assert_eq!(screen.changes.publication(), Some("pending"));
        for h in 6..=8 {
            let metadata = screen.metadata(h, 42);
            assert_eq!(metadata.len(), 2);
            let notices = metadata.len() + 2; // Completion and Apply.
            let shortcuts = screen.browse_shortcuts("[r] rerun  [q] exit", h, 42, notices);
            assert!(1 + notices + shortcuts.len() < h);
            let live = screen.lines(h, 42);
            assert_eq!(live.len(), h);
            assert!(live[3].contains("No output yet"), "{live:?}");
        }
    });
}

#[test]
fn publication_shortcuts_and_private_status_fit_standard_width() {
    assert_eq!(Operation::Apply.hint(), "[p] Apply to workspace");
    assert_eq!(Operation::Discard.hint(), "[d] Discard");
    for (auto, policy) in [(true, "on"), (false, "off")] {
        let label = publication_label("pending", Some(auto));
        assert_eq!(
            label,
            format!("Isolated  ·  Private  ·  Auto-apply {policy}")
        );
        let line = format!(" {}  [3] Review  ·  {label}", Operation::Apply.hint());
        assert!(console::visible_width(&line) <= 79);
    }
}

#[test]
fn graph_reserves_the_selected_card_before_activity_on_resize() {
    let mut screen = test_dashboard();
    let program = dfl::check_source(
        r#"(dfl 1)
        (shell "first")
        (shell "one\ntwo\nthree\nfour\nfive\nsix\nseven")
        (shell "last")"#,
    )
    .unwrap();
    screen.pane = Live::new(&program, Path::new("."), Path::new("test.dfl"));
    screen.key(&Key::Char('v'));
    screen.key(&Key::Down);
    let steps = Steps::new();
    let full = screen.workflow(40, 80, &steps);
    let title = full.iter().position(|line| line.contains('▶')).unwrap();
    let start = title - 1;
    let end = title
        + full[title..]
            .iter()
            .position(|line| line.contains('╰'))
            .unwrap()
        + 1;
    let height = end - start;
    assert!(Dashboard::activity_rows(height + 2) > 2);
    for body in (0..=height + 3).rev().chain(0..=height + 3) {
        let lines = screen.workflow(body, 80, &steps);
        assert!(lines.len() <= body);
        assert_eq!(
            lines.iter().any(|line| line.contains("Activity")),
            body >= height + 2
        );
        if body >= height {
            assert!(lines.windows(height).any(|card| card == &full[start..end]));
        } else if body > 0 {
            assert!(lines.iter().any(|line| line.contains('▶')));
        }
    }
    assert_eq!(screen.workflow(40, 80, &steps), full);
}

#[test]
fn activity_and_details_show_latest_events() {
    let mut screen = test_dashboard();
    for key in [Key::Other, Key::Char('v')] {
        screen.key(&key);
        let id = screen.pane.selected().to_owned();
        let mut steps = Steps::new();
        steps.insert(
            id.clone(),
            console::LiveStep {
                status: "running",
                elapsed: Default::default(),
                order: 1,
                iteration: None,
                item: None,
                agent_log: None,
                activity: (0..20).map(|i| format!("event-{i}")).collect(),
                answer: None,
            },
        );
        for width in [80, 120] {
            screen.key(&Key::Char('a'));
            assert!(screen.pane.following());
            assert!(!screen.hints("").contains("a activity"));
            let pane = screen.workflow(12, width, &steps);
            let heading = pane
                .iter()
                .position(|line| line.contains("Activity"))
                .unwrap();
            assert!(pane[heading].contains("──"));
            assert_eq!(console::visible_width(&pane[heading]), width);
            assert!(pane[heading + 1].contains("event-"));
            let lines = pane.join("\n");
            assert!(lines.contains("event-19") && !lines.contains("event-0"));
            assert!(!lines.contains("[a]"));
        }
        screen.key(&Key::Enter);
        assert!(screen.hints("").contains("[l] expand"));
        assert!(!screen
            .workflow(8, 80, &steps)
            .join("\n")
            .contains("event-19"));
        screen.key(&Key::Char('l'));
        assert!(screen.hints("").contains("[l] collapse"));
        assert!(screen
            .workflow(8, 80, &steps)
            .join("\n")
            .contains("event-19"));
        screen.key(&Key::Up);
        assert!(!screen
            .workflow(8, 80, &steps)
            .join("\n")
            .contains("event-19"));
        screen.key(&Key::Esc);
    }
}

#[test]
fn tabs_cycle_without_escape_history() {
    let mut screen = test_dashboard();
    for (key, mode) in [
        (Key::BackTab, "Artifacts"),
        (Key::BackTab, "Changes"),
        (Key::BackTab, "Result"),
        (Key::BackTab, "Tree"),
        (Key::Char('v'), "Graph"),
        (Key::Char('\t'), "Result"),
        (Key::Char('\t'), "Changes"),
        (Key::Char('\t'), "Artifacts"),
        (Key::Char('\t'), "Graph"),
        (Key::Char('4'), "Artifacts"),
        (Key::Char('2'), "Result"),
        (Key::Char('3'), "Changes"),
        (Key::Char('1'), "Graph"),
        (Key::Char('v'), "Tree"),
    ] {
        screen.key(&key);
        assert_eq!(screen.mode(), mode);
        if mode != "Artifacts" {
            assert!(!screen.hints("").contains("Esc"));
            screen.key(&Key::Enter);
            assert_eq!(screen.in_details(), mode != "Changes");
            for _ in 0..2 {
                screen.key(&Key::Esc);
                assert_eq!(screen.mode(), mode);
            }
        }
        let (number, tab) = match mode {
            "Tree" | "Graph" => (1, "Workflow"),
            "Result" => (2, "Result"),
            "Changes" => (3, "Changes"),
            _ => (4, "Artifacts"),
        };
        let wide = screen.lines(8, 80);
        assert!(
            wide[0].contains(&format!("▶ [{number}] {tab}"))
                && wide[0].contains("[1] Workflow")
                && wide[0].contains("[2] Result")
                && wide[0].contains("[3] Changes")
                && wide[0].contains(mode)
                && wide[0].contains("[4] Artifacts")
        );
        let narrow = screen.lines(8, 24).join("\n");
        assert!(
            narrow
                .lines()
                .next()
                .unwrap()
                .contains(&format!("▶ [{number}]"))
                && narrow.contains("[1]")
                && narrow.contains("[2]")
                && narrow.contains("[3]")
                && narrow.contains("[4]")
        );
    }
}

#[test]
fn artifacts_use_the_attached_run_in_live_and_recorded_views() {
    use std::fs;
    let run = std::env::temp_dir().join(format!("dfl-dashboard-artifacts-{}", std::process::id()));
    fs::create_dir(&run).unwrap();
    let run = run.canonicalize().unwrap();
    fs::create_dir(run.join("artifacts")).unwrap();
    fs::write(run.join("artifacts/report.txt"), "saved review").unwrap();
    console::with_live_test(|| {
        let mut screen = test_dashboard();
        screen.key(&Key::Char('4'));
        assert!(screen.lines(24, 79).join("\n").contains("Waiting for run"));
        console::live_set_run_dir(&run);
        let lines = screen.lines(24, 79).join("\n");
        assert!(lines.contains("report.txt") && !lines.contains("[e] editor"));
        screen.key(&Key::Char('e'));
        assert_eq!(screen.mode(), "Artifacts");
        screen.command(&Key::Char('У').shortcut(), |_, path| {
            assert_eq!(path, run.join("artifacts/report.txt"));
            Err(dfl::Error::runtime("editor unavailable", None))
        });
        assert!(screen
            .lines(24, 79)
            .join("\n")
            .contains("editor unavailable"));
        screen.command(&Key::Enter, |_, _| unreachable!());
        assert!(screen.editor_error.is_none());
        assert!(screen.lines(24, 79).join("\n").contains("saved review"));
        screen.key(&Key::Esc);
        assert_eq!(screen.mode(), "Artifacts");
        screen.key(&Key::Esc);
        assert_eq!(screen.mode(), "Tree");
        screen.command(&Key::Char('e'), |_, _| unreachable!());
        screen.read_only = true;
        console::live_start();
        screen.key(&Key::Char('4'));
        assert!(screen
            .workflow(12, 100, &Steps::new())
            .join("\n")
            .contains("saved review"));
        screen.command(&Key::Char('e'), |_, _| unreachable!());
        screen.read_only = false;
        screen.command(&Key::Char('e'), |_, path| {
            fs::write(path, "edited review").unwrap();
            Ok(())
        });
        assert!(screen
            .workflow(12, 100, &Steps::new())
            .join("\n")
            .contains("edited review"));
    });
    fs::remove_dir_all(run).unwrap();
}

#[test]
fn workflow_toggle_preserves_selection_and_follow_and_is_local_to_workflow() {
    let mut screen = test_dashboard();
    let program = dfl::check_source(r#"(dfl 1)(shell "first")(shell "second")"#).unwrap();
    screen.pane = Live::new(&program, Path::new("."), Path::new("test.dfl"));
    assert!(screen.hints("").contains("[v] Graph"));
    screen.key(&Key::Char('v'));
    assert!(screen.pane.following());
    assert!(screen.hints("").contains("[v] Tree"));
    let first = screen.pane.selected().to_owned();
    screen.key(&Key::Down);
    let selected = screen.pane.selected().to_owned();
    assert_ne!(selected, first);
    for key in [Key::Enter, Key::Char('2'), Key::Char('3'), Key::Char('4')] {
        screen.key(&key);
        let mode = screen.mode();
        assert!(!screen.hints("").contains("[v]"));
        screen.key(&Key::Char('v'));
        assert_eq!(screen.mode(), mode);
        screen.key(&Key::Char('1'));
        assert_eq!(screen.mode(), "Graph");
    }
    screen.key(&Key::Char('v'));
    assert_eq!(screen.mode(), "Tree");
    assert_eq!(screen.pane.selected(), selected);
    assert!(!screen.pane.following());
}

#[test]
fn result_follows_until_scrolled_up_and_resumes_at_the_end() {
    let mut screen = test_dashboard();
    screen.key(&Key::Char('2'));
    let mut content = (0..5).map(|i| i.to_string()).collect::<Vec<_>>();
    let page = |screen: &mut Dashboard, content: &[String]| {
        Dashboard::result_rows(&mut screen.result_scroll, content, 2)
    };
    assert_eq!(page(&mut screen, &content), ["3", "4"]);
    screen.key(&Key::Up);
    content.push("5".into());
    screen.key(&Key::Char('1'));
    screen.key(&Key::Char('2'));
    assert_eq!(page(&mut screen, &content), ["2", "3"]);
    screen.key(&Key::Down);
    screen.key(&Key::Down);
    assert_eq!(page(&mut screen, &content), ["4", "5"]);
    content.push("6".into());
    assert_eq!(page(&mut screen, &content), ["5", "6"]);
}

#[test]
fn narrow_status_keeps_tools_ahead_of_long_models() {
    let model = "provider/very-long-model-name-with-a-version";
    let label = dfl::text::agent_label("draft", "writer");
    let width = 38;
    let (narrow, wide, single) = console::with_live_test(|| {
        let mut screen = test_dashboard();
        screen.key(&Key::Char('2'));
        let _scope = console::track_begin("root/4:test");
        let _writer = console::start_activity(7, &label, Some("smart · high"), Some(model));
        let other = console::register_activity(8, "shell build", None, None);
        console::begin_tool_line("run:7:writer:call", "▸ edit draft.md");
        let narrow = screen.lines(16, width);
        let medium = screen.lines(16, 62);
        assert!(
            medium
                .iter()
                .any(|row| row.contains("smart · high") && !row.contains(model)),
            "{medium:?}"
        );
        let wide = screen.lines(16, 120);
        drop(other);
        (narrow, wide, screen.lines(16, width))
    });
    for frame in [&narrow, &single] {
        assert!(frame.iter().all(|row| console::visible_width(row) <= width));
        assert!(
            frame
                .iter()
                .any(|row| row.contains("draft (writer)") && row.contains("▸ edit")),
            "{frame:?}"
        );
        assert!(!frame
            .iter()
            .any(|row| row.contains("shell") && row.contains("edit")));
    }
    let stats = wide.iter().position(|row| row.contains("stats")).unwrap();
    assert!(wide[stats].contains("──"));
    assert_eq!(console::visible_width(&wide[stats]), 120);
    let agents = &wide[stats + 1..=stats + 2];
    assert!(agents.iter().all(|row| !row.contains('─')));
    assert!(agents.iter().any(|row| row.contains("shell build")));
    assert!(agents.iter().any(|row| row.contains("draft (writer)")
        && row.contains("▸ edit draft.md")
        && row.contains(model)));
}

#[test]
fn parallel_status_recounts_hidden_steps_on_resize_and_completion() {
    let labels = [
        "shell build",
        "script lint",
        "writer",
        "reviewer",
        "worker-a",
        "worker-b",
        "worker-c",
        "worker-d",
        "worker-e",
        "worker-f",
        "worker-g",
        "worker-h",
    ];
    let frames = console::with_live_test(|| {
        let mut screen = test_dashboard();
        screen.key(&Key::Char('2')); // Keep step names out of the workflow pane.
        let mut active: Vec<_> = labels
            .iter()
            .enumerate()
            .map(|(i, label)| console::register_activity(i + 1, label, None, None))
            .collect();
        let mut frames = Vec::new();
        for (h, w, count) in [
            (48, 79, 12),
            (8, 79, 12),
            (5, 8, 12),
            (4, 16, 12),
            (1, 1, 12),
            (48, 79, 12),
            (8, 79, 10),
            (8, 79, 2),
            (8, 79, 0),
        ] {
            active.truncate(count);
            frames.push((h, w, count, screen.lines(h, w)));
        }
        frames
    });
    for (h, w, count, lines) in frames {
        assert!(lines.len() <= h && lines.iter().all(|line| console::visible_width(line) <= w));
        if h == 5 {
            // Only the indicator fits; it must count every active step.
            assert_eq!(lines[3], "+12");
        }
        if h < 8 {
            continue;
        }
        let text = lines.join("\n");
        for part in [
            "No output yet",
            "stats",
            "[Ctrl+C] interrupt",
            "[↑/↓] scroll",
        ] {
            assert!(text.contains(part), "{lines:?}");
        }
        let mut shown = 0;
        for (i, label) in labels.iter().enumerate() {
            let occurrences = text.matches(*label).count();
            assert!(occurrences <= usize::from(i < count), "{lines:?}");
            shown += occurrences;
        }
        let rows = lines
            .iter()
            .filter(|row| labels.iter().any(|label| row.contains(*label)))
            .count();
        assert_eq!(rows, shown, "{lines:?}");
        let indicator = lines
            .iter()
            .find(|row| row.contains("hidden") || row.contains("more"));
        if h == 48 || count <= 2 {
            assert_eq!(shown, count, "{lines:?}");
            assert!(indicator.is_none(), "{lines:?}");
        } else {
            assert!(shown < count, "{lines:?}");
            let hidden = (count - shown).to_string();
            assert!(
                indicator.is_some_and(|row| row
                    .split(|c: char| !c.is_ascii_digit())
                    .any(|n| n == hidden)),
                "{lines:?}"
            );
        }
    }
}

#[test]
fn running_stats_show_whole_seconds_and_total_hours() {
    let mut screen = test_dashboard();
    for (seconds, expected) in [
        (43, "43s"),
        (59, "59s"),
        (60, "1m00s"),
        (2_589, "43m09s"),
        (3_599, "59m59s"),
        (3_600, "1h00m00s"),
        (3_723, "1h02m03s"),
        (90_123, "25h02m03s"),
    ] {
        screen.started = Instant::now() - std::time::Duration::from_secs(seconds);
        let lines = screen.lines(8, 79);
        let stats = lines.iter().find(|line| line.contains("stats")).unwrap();
        assert_eq!(stats.split_whitespace().nth(2), Some(expected), "{stats:?}");
    }
}

#[test]
fn long_running_stats_keep_hints_and_restore_usage_on_resize() {
    let widths = [79, 48, 30, 24, 79];
    let frames = console::with_live_test(|| {
        let mut screen = test_dashboard();
        screen.started = Instant::now() - std::time::Duration::from_secs(90_123);
        console::set_status_footer(
            "project".into(),
            None,
            screen.started,
            console::StatusUsage {
                input_tokens: 10_000,
                output_tokens: 300,
                cache_read_tokens: 2_000,
                total_tokens: 12_300,
                cost_total: 1.25,
                cost_reported: true,
            },
        );
        let frames = widths.map(|w| screen.lines(8, w));
        console::clear_status_footer();
        frames
    });
    for (w, lines) in widths.into_iter().zip(frames) {
        assert!(lines.len() <= 8 && lines.iter().all(|line| console::visible_width(line) <= w));
        let stats = lines
            .iter()
            .position(|line| line.contains("stats"))
            .unwrap();
        assert!(lines[stats].contains("25h02m03s"), "{lines:?}");
        if w == 79 {
            assert!(
                lines[stats].contains("12.3k tok (in 10k, out 300, cache 2k)  $1.25"),
                "{lines:?}"
            );
        } else if w == 48 {
            assert!(lines[stats].contains("12.3k tok  $1.25"), "{lines:?}");
        } else if w == 30 {
            assert!(lines[stats].contains("12.3k tok"), "{lines:?}");
        }
        let hints = lines[stats + 1..].join("\n");
        for hint in [
            if w == 24 {
                "[Ctrl+C] stop"
            } else {
                "[Ctrl+C] interrupt"
            },
            "[f] follow",
            "[↑/↓] step",
            if w == 24 {
                "[Enter] info"
            } else {
                "[Enter] details"
            },
            "[Space] fold",
            "[v] Graph",
        ] {
            assert!(hints.contains(hint), "{lines:?}");
        }
    }
}

#[test]
fn fits_resized_viewports_in_all_modes() {
    let mut screen = test_dashboard();
    for key in [
        Key::Other,
        Key::Char('v'),
        Key::Char('\t'),
        Key::Enter,
        Key::Char('3'),
        Key::Char('4'),
    ] {
        screen.key(&key);
        for (h, w) in [(24, 79), (16, 119), (8, 40), (4, 16), (1, 1)] {
            let lines = screen.lines(h, w);
            assert!(lines.len() <= h && lines.iter().all(|l| console::visible_width(l) <= w));
            if h >= 4 {
                let stats = lines
                    .iter()
                    .position(|line| line.contains("stats"))
                    .unwrap();
                assert!(stats < h - 1);
                assert!(lines[stats + 1..].iter().all(|line| !line.contains('…')));
            }
        }
    }
}
