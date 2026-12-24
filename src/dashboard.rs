//! The terminal monitor owns the alternate screen. Workers only publish progress.
mod repeat;
use crate::{
    terminal::{Frame, Key},
    view::Live,
};
use dfl::{ast::Program, console};
use std::{
    io::{self, Write},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy, PartialEq)]
enum View {
    Tree,
    Graph,
    Result,
}

struct Location {
    view: View,
    activity: Option<usize>,
    details: Option<usize>,
}

enum Status {
    ReadOnly,
    Paused,
    Completed,
    Failed,
    Interrupted,
}

impl Status {
    fn label(&self) -> String {
        match self {
            Self::ReadOnly => "Read only".into(),
            Self::Paused => console::bold_yellow("Paused"),
            Self::Completed => console::bold_green("Completed"),
            Self::Failed => console::bold_red("Failed"),
            Self::Interrupted => console::bold_yellow("Interrupted"),
        }
    }

    fn notice(&self) -> Option<String> {
        match self {
            Self::Completed => Some(console::bold_green("✓ Workflow completed")),
            Self::Failed => Some(console::bold_red("✗ Workflow failed")),
            Self::Interrupted => Some(console::bold_yellow("Ⅱ Workflow interrupted")),
            _ => None,
        }
    }
}

pub struct Dashboard {
    pane: Live,
    title: String,
    started: Instant,
    frame: Frame,
    result: bool,
    history: Vec<Location>,
    offset: usize,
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

pub fn read_only(
    tty: &mut crate::terminal::Terminal,
    title: String,
    steps: Vec<(String, String, console::LiveStep)>,
    report: Vec<String>,
    stats: Vec<String>,
) -> dfl::Result<()> {
    let mut screen = Dashboard::new(Live::recorded(&steps), title, true);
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

// Each double-space separator is a safe break between complete shortcuts.
fn shortcut_rows(text: &str, width: usize, rows: usize) -> Vec<String> {
    if rows == 0 || width == 0 {
        return vec![];
    }
    let pack = |gap: &str, compact: bool, keys_only: bool| {
        let mut lines = Vec::new();
        let mut line = String::new();
        let mut used = 0;
        for hint in text.split("  ") {
            let item = if keys_only {
                hint.split_once(' ').map_or(hint, |(key, _)| key)
            } else if compact {
                match hint {
                    "Enter details" => "Enter info",
                    "a activity" => "a log",
                    "Ctrl+C exit" => "^C exit",
                    "↑ edit parameters" => "↑ edit",
                    "Backspace delete" => "Backspace del",
                    "Ctrl+U clear" => "^U clear",
                    "Tab graph" | "Tab tree" | "Tab result" => "Tab view",
                    _ => hint,
                }
            } else {
                hint
            };
            let size = console::visible_width(item);
            if size > width {
                if keys_only {
                    continue;
                }
                return None;
            }
            if used > 0 && used + gap.len() + size > width {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.push_str(gap);
                used += gap.len();
            }
            line.push_str(item);
            used += size;
        }
        if !line.is_empty() {
            lines.push(line);
        }
        Some(lines)
    };
    for (gap, compact) in [("  ", false), (" ", false), (" ", true)] {
        if let Some(lines) = pack(gap, compact, false).filter(|lines| lines.len() <= rows) {
            if gap == "  " && lines.len() > 1 {
                if let Some(tighter) =
                    pack(" ", false, false).filter(|other| other.len() < lines.len())
                {
                    return tighter;
                }
            }
            return lines;
        }
    }
    pack(" ", false, true)
        .unwrap_or_default()
        .into_iter()
        .take(rows)
        .collect()
}

fn view_header(left: &str, width: usize, unread: bool) -> String {
    let marker = if unread {
        console::bold_green("● ")
    } else {
        String::new()
    };
    let right = if width >= 56 {
        format!("1 Tree  2 Graph  3 {marker}Result")
    } else if unread && width >= 26 {
        format!("3 {marker}Result")
    } else {
        return console::truncate_visible(left, width, "…");
    };
    pair(left, &right, width)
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
            result: read_only,
            history: vec![],
            offset: 0,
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
        tty: &mut crate::terminal::Terminal,
        result: &dfl::Result<()>,
        paused: bool,
        program: &Program,
        params: &dfl::ast::Params,
    ) -> dfl::Result<Action> {
        self.frame = Frame::default();
        // Validation and locking can fail before a run exists. Never wait for those.
        let failed = result.as_ref().is_err_and(|e| !e.is_interrupted());
        let Some((mut report, stats)) = console::live_report(failed) else {
            return Ok(Action::Exit);
        };
        let status = match result {
            _ if paused => {
                report.push(
                    "Press r to resume from the journal and restart unfinished steps.".into(),
                );
                Status::Paused
            }
            Ok(()) => Status::Completed,
            Err(err) if err.is_interrupted() => Status::Interrupted,
            Err(err) => {
                report.extend(err.to_string().lines().map(console::red));
                Status::Failed
            }
        };
        let suffix = match status {
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Interrupted => "interrupted",
            _ => "paused",
        };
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
            (!paused).then_some((program, params)),
        )
    }

    fn browse(
        &mut self,
        tty: &mut crate::terminal::Terminal,
        status: Status,
        report: &[String],
        stats: &str,
        steps: &Steps,
        rerun: Option<(&Program, &dfl::ast::Params)>,
    ) -> dfl::Result<Action> {
        let paused = matches!(status, Status::Paused);
        let notice = status.notice();
        let status = status.label();
        let mut unread = notice.is_some();
        let mut report_width = 0;
        let mut content = Vec::new();
        loop {
            let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
            let h = size.0.max(1);
            let w = size.1.saturating_sub(1).max(1);
            // Reserve at least one content row, even in a short split pane.
            let show_notice = notice.is_some() && h >= 5;
            let actions = if paused {
                "r resume  q exit"
            } else if self.read_only {
                "q exit  Ctrl+C exit"
            } else {
                "q exit  r rerun"
            };
            let max_hints = h.saturating_sub(3 + usize::from(show_notice)).clamp(1, 3);
            let shortcuts = shortcut_rows(&self.hints(actions), w, max_hints);
            let reserved = 1 + shortcuts.len() + usize::from(show_notice);
            let footer: Vec<_> = stats
                .lines()
                .flat_map(|line| console::wrap_visible_words(line, w))
                .take(h.saturating_sub(reserved + 1))
                .collect();
            let rows = h.saturating_sub(reserved + footer.len());
            let mode = self.mode();
            if mode == "Result" && rows > 0 {
                unread = false;
            }
            let header = format!(" {status}  ·  {mode}  ·  {}", self.title);
            let mut lines = vec![view_header(&header, w, unread)];
            if mode == "Result" {
                if w != report_width {
                    report_width = w;
                    content = report
                        .iter()
                        .flat_map(|s| console::wrap_visible_words(s, w))
                        .collect();
                }
                lines.extend(Self::result_rows(&mut self.offset, &content, rows));
            } else {
                lines.extend(self.workflow(rows, w, steps));
            }
            if h >= 2 {
                lines.resize(1 + rows, String::new());
                if let Some(message) = notice.as_ref().filter(|_| show_notice) {
                    let hint = if unread {
                        "  ·  Press 3 to view result"
                    } else {
                        ""
                    };
                    lines.push(format!(" {message}{hint}"));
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
            match tty.view_key(size)? {
                Key::Char('r') if paused => return Ok(Action::Resume),
                Key::Exit | Key::Char('q') => return Ok(Action::Exit),
                Key::Char('r') => {
                    if let Some((program, params)) = rerun {
                        if let Some(values) =
                            repeat::edit(tty, &mut self.frame, program, params, &self.title, stats)?
                        {
                            return Ok(Action::Rerun(values));
                        }
                    }
                }
                key => self.key(&key),
            }
        }
    }
    fn mode(&self) -> &'static str {
        if self.result && !self.in_details() {
            "Result"
        } else {
            self.pane.mode()
        }
    }
    fn hints(&self, actions: &str) -> String {
        if self.pane.activity_offset.is_some() && !self.in_details() {
            return format!("↑↓ scroll  Esc back  Enter details  {actions}");
        }
        let nav = match self.mode() {
            "Tree" => "Tab graph  ↑↓ step  Enter details  Space fold",
            "Graph" => "Tab result  ↑↓ step  Enter details  ←→ pan",
            "Details" => "Esc back  ↑↓ scroll",
            _ => "Tab tree  ↑↓ scroll  Enter details",
        };
        if self.in_details() {
            format!("{nav}  {actions}")
        } else if self.result {
            format!("{actions}  {nav}  Esc back")
        } else {
            format!("{actions}  a activity  {nav}  Esc back")
        }
    }
    fn result_rows(offset: &mut usize, content: &[String], rows: usize) -> Vec<String> {
        *offset = (*offset).min(content.len().saturating_sub(rows));
        content.iter().skip(*offset).take(rows).cloned().collect()
    }
    pub fn in_details(&self) -> bool {
        self.pane.mode() == "Details"
    }
    fn location(&self) -> Location {
        let view = if self.result {
            View::Result
        } else if self.pane.graph() {
            View::Graph
        } else {
            View::Tree
        };
        Location {
            view,
            activity: self.pane.activity_offset,
            details: self.pane.details_offset(),
        }
    }
    fn show(&mut self, location: Location) {
        self.result = location.view == View::Result;
        if !self.result && self.pane.graph() != (location.view == View::Graph) {
            self.pane.key(&Key::Char('\t'));
        }
        self.pane.activity_offset = location.activity;
        self.pane.set_details(location.details);
    }
    pub fn key(&mut self, key: &Key) {
        if let Key::Char(ch @ ('1' | '2' | '3' | '\t')) = key {
            let previous = self.location();
            let view = match ch {
                '1' => View::Tree,
                '2' => View::Graph,
                '3' => View::Result,
                _ => match previous.view {
                    View::Tree => View::Graph,
                    View::Graph => View::Result,
                    View::Result => View::Tree,
                },
            };
            if previous.view != view || previous.activity.is_some() || previous.details.is_some() {
                self.history.push(previous);
                self.show(Location {
                    view,
                    activity: None,
                    details: None,
                });
            }
            return;
        }
        if !self.result && !self.in_details() {
            if let Some(offset) = self.pane.activity_offset.as_mut() {
                match key {
                    Key::Up => {
                        *offset = offset.saturating_sub(1);
                        return;
                    }
                    Key::Down => {
                        *offset = offset.saturating_add(1);
                        return;
                    }
                    Key::Esc | Key::Char('a') => {
                        self.pane.activity_offset = None;
                        return;
                    }
                    Key::Char('f') => self.pane.activity_offset = None,
                    Key::Enter => {}
                    _ => return,
                }
            } else if matches!(key, Key::Char('a')) {
                self.pane.activity_offset = Some(usize::MAX);
                return;
            }
        }
        match key {
            Key::Esc if !self.in_details() => {
                if let Some(previous) = self.history.pop() {
                    self.show(previous);
                }
            }
            Key::Char('f') if self.read_only || self.in_details() => {}
            Key::Enter => self.pane.key(key),
            _ if self.in_details() => self.pane.key(key),
            Key::Up if self.result => self.offset = self.offset.saturating_sub(1),
            Key::Down if self.result => self.offset = self.offset.saturating_add(1),
            Key::Char('f') => self.pane.key(key),
            _ if !self.result => self.pane.key(key),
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
    fn lines(&mut self, h: usize, w: usize) -> Vec<String> {
        let mode = self.mode();
        let mut lines = Vec::new();
        let seconds = self.started.elapsed().as_secs();
        let (path, usage) = console::live_metrics();
        if h >= 4 {
            let tick = if mode == "Result" {
                "Partial"
            } else if self.pane.following() {
                "Follow"
            } else {
                ""
            };
            let header = format!(
                "{}  {}",
                console::bold(&format!(" {}  ·  {mode}", self.title)),
                console::bold_cyan(tick)
            );
            lines.push(view_header(&header, w, false));
        }
        if h >= 12 {
            lines.push(console::dim(&format!(" {path}")));
            lines.push(console::dim(&"─".repeat(w)));
        }
        let status = if h >= 5 { console::live_status() } else { None };
        let actions = if self.in_details() {
            "p pause  ^C stop"
        } else {
            "p pause  ^C stop  f follow"
        };
        let reserved = usize::from(h >= 3) + usize::from(status.is_some());
        let max_hints = h.saturating_sub(lines.len() + reserved + 1).min(3);
        let shortcuts = shortcut_rows(&self.hints(actions), w, max_hints);
        let body = h.saturating_sub(lines.len() + reserved + shortcuts.len());
        if mode == "Result" {
            self.pane.refresh(&console::live_steps());
            if self.partial_width != w {
                self.partial.clear();
                self.seen = 0;
                self.partial_width = w;
            }
            let incoming = console::partial_report(self.seen);
            self.seen += incoming.len();
            for block in incoming {
                self.partial.extend(
                    block
                        .lines()
                        .flat_map(|line| console::wrap_visible_words(line, w)),
                );
            }
            if self.partial.is_empty() && body > 0 {
                lines.push(console::dim(" No output yet"));
            } else {
                lines.extend(Self::result_rows(&mut self.offset, &self.partial, body));
            }
        } else {
            lines.extend(self.workflow(body, w, &console::live_steps()));
        }
        if h >= 3 {
            lines.resize(h - reserved - shortcuts.len(), String::new());
            if let Some(status) = status {
                lines.push(format!(" {status}"));
            }
            lines.push(format!(
                " {}  {:02}:{:02}  {usage}",
                console::bold_cyan("stats"),
                seconds / 60,
                seconds % 60
            ));
        }
        lines.extend(shortcuts.iter().map(|line| console::dim(line)));
        lines
            .into_iter()
            .take(h)
            .map(|s| console::truncate_visible(&s, w, "…"))
            .collect()
    }
    fn activity_rows(rows: usize) -> usize {
        if rows < 3 {
            0
        } else {
            (rows / 3).clamp(2, 10)
        }
    }
    fn activity_window(&mut self, content: &[String], rows: usize) -> Vec<String> {
        let mut tail = usize::MAX;
        let focused = self.pane.activity_offset.is_some();
        let offset = self.pane.activity_offset.as_mut().unwrap_or(&mut tail);
        let visible = Self::result_rows(offset, content, rows.saturating_sub(1));
        let heading = if focused {
            format!(" ▶ Activity  {}/{}", *offset + visible.len(), content.len())
        } else {
            " Activity  [a]".into()
        };
        std::iter::once(console::bold_cyan(&heading))
            .chain(visible)
            .collect()
    }
    fn workflow(&mut self, body: usize, w: usize, steps: &Steps) -> Vec<String> {
        let mode = self.mode();
        let side = w >= 119 && mode == "Tree" && body >= 4;
        let activity = if side || mode == "Details" {
            0
        } else {
            Self::activity_rows(body)
        };
        let width = if side { w / 2 } else { w };
        let mut pane = self.pane.render(body - activity, width, steps);
        if !side && activity == 0 {
            return pane;
        }
        let selected = steps.get(self.pane.selected());
        let events = selected.map(|s| s.activity.as_slice()).unwrap_or_default();
        let available = if side { body } else { activity };
        let room = available.saturating_sub(1);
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
        let recent = if self.pane.activity_offset.is_some() {
            self.activity_window(&content, available)
        } else {
            let preview = selected
                .and_then(|s| s.answer.as_deref())
                .filter(|_| room >= 3)
                .map(|text| console::live_markdown(text, text_width))
                .unwrap_or_default();
            let count = preview.len().min(room.saturating_sub(1) / 2);
            let mut recent =
                self.activity_window(&content, available - count - usize::from(count > 0));
            if count > 0 {
                recent.push(console::bold_cyan(" Output"));
                recent.extend(
                    preview
                        .into_iter()
                        .take(count)
                        .map(|line| format!(" {line}")),
                );
            }
            recent
        };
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
fn shortcuts_wrap_without_splitting_bindings() {
    let hints =
        "q exit  r rerun  a activity  Tab graph  ↑↓ step  Enter details  Space fold  Esc back";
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

#[test]
fn fits_resized_viewports_in_all_modes() {
    let program = dfl::check_source("(dfl 1)(bash test \"echo test\")").unwrap();
    let mut screen = std::mem::ManuallyDrop::new(Dashboard {
        pane: Live::new(&program, Path::new("."), Path::new("test.dfl")),
        title: "dfl - test".into(),
        started: Instant::now(),
        frame: Frame::default(),
        result: false,
        history: vec![],
        offset: 0,
        read_only: false,
        partial: vec![],
        partial_width: 0,
        seen: 0,
    });
    for key in [Key::Other, Key::Char('\t'), Key::Enter] {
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
