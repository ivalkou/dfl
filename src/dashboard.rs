//! The terminal monitor owns the alternate screen. Workers only publish progress.
mod repeat;
use crate::{
    terminal::{Frame, Key, Tail},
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

enum Status {
    ReadOnly,
    Completed,
    Failed,
    Interrupted,
}

impl Status {
    fn label(&self) -> String {
        match self {
            Self::ReadOnly => "Read only".into(),
            Self::Completed => console::bold_green("Completed"),
            Self::Failed => console::bold_red("Failed"),
            Self::Interrupted => console::bold_yellow("Interrupted"),
        }
    }

    fn notice(&self) -> Option<String> {
        match self {
            Self::Completed => Some(console::bold_green("✓ Workflow completed")),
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
    result: bool,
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

pub fn read_only(
    tty: &mut crate::terminal::Terminal,
    title: String,
    steps: Vec<(String, String, console::LiveStep)>,
    report: Vec<console::ReportBlock>,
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
                    "Ctrl+C interrupt" => "^C interrupt",
                    "↑ edit parameters" => "↑ edit",
                    "Backspace delete" => "Backspace del",
                    "Ctrl+U clear" => "^U clear",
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

fn view_header(left: &str, width: usize, active: View, unread: bool) -> String {
    let compact = 17 + usize::from(unread) * 2;
    if width < compact {
        return console::truncate_visible(left, width, "…");
    }
    let tab = |view, number, name: &str| {
        let marker = if view == View::Result && unread {
            console::bold_green("● ")
        } else {
            String::new()
        };
        let label = if width >= 55 {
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
        "{} {} {}",
        tab(View::Tree, 1, "Tree"),
        tab(View::Graph, 2, "Graph"),
        tab(View::Result, 3, "Result")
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
            result: false,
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
        tty: &mut crate::terminal::Terminal,
        result: &dfl::Result<()>,
        program: &Program,
        params: &dfl::ast::Params,
    ) -> dfl::Result<Action> {
        self.frame = Frame::default();
        // Validation and locking can fail before a run exists. Never wait for those.
        let failed = result.as_ref().is_err_and(|e| !e.is_interrupted());
        let Some((mut report, stats)) = console::live_report(failed) else {
            return Ok(Action::Exit);
        };
        let (status, suffix) = match result {
            Ok(()) => (Status::Completed, "completed"),
            Err(err) if err.is_interrupted() => (Status::Interrupted, "interrupted"),
            Err(err) => {
                report.extend(
                    err.to_string()
                        .lines()
                        .map(console::red)
                        .map(console::ReportBlock::Text),
                );
                (Status::Failed, "failed")
            }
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
            Some((program, params)),
        )
    }

    fn browse(
        &mut self,
        tty: &mut crate::terminal::Terminal,
        status: Status,
        report: &[console::ReportBlock],
        stats: &str,
        steps: &Steps,
        rerun: Option<(&Program, &dfl::ast::Params)>,
    ) -> dfl::Result<Action> {
        let interrupted = matches!(status, Status::Interrupted);
        let rerun_key = if interrupted { '\u{12}' } else { 'r' };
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
            let actions = if self.read_only {
                "q exit"
            } else if interrupted {
                "r resume  Ctrl+R rerun  q exit"
            } else {
                "r rerun  q exit"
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
            let mut lines = vec![view_header(&header, w, self.view(), unread)];
            if mode == "Result" {
                if w != report_width {
                    report_width = w;
                    content = report.iter().flat_map(|block| block.lines(w)).collect();
                }
                lines.extend(Self::result_rows(&mut self.result_scroll, &content, rows));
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
            match tty.view_key(size)?.shortcut() {
                Key::Char('r') if interrupted => return Ok(Action::Resume),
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
        let nav = match self.mode() {
            "Tree" => "↑↓ step  Enter details  Space fold",
            "Graph" => "↑↓ step  Enter details  ←→ pan",
            "Details" if self.pane.expanded() => "Esc back  l collapse  ↑↓ scroll",
            "Details" => "Esc back  l expand  ↑↓ scroll",
            _ => "↑↓ scroll  Enter details",
        };
        if self.in_details() {
            format!("{nav}  {actions}")
        } else {
            format!("{actions}  {nav}")
        }
    }
    fn result_rows(scroll: &mut Tail, content: &[String], rows: usize) -> Vec<String> {
        let start = scroll.start(content.len(), rows);
        content.iter().skip(start).take(rows).cloned().collect()
    }
    pub fn in_details(&self) -> bool {
        self.pane.mode() == "Details"
    }
    fn view(&self) -> View {
        if self.result {
            View::Result
        } else if self.pane.graph() {
            View::Graph
        } else {
            View::Tree
        }
    }
    pub fn key(&mut self, key: &Key) {
        let target = match key {
            Key::Char('1') => Some(View::Tree),
            Key::Char('2') => Some(View::Graph),
            Key::Char('3') => Some(View::Result),
            Key::Char('\t') => Some(match self.view() {
                View::Tree => View::Graph,
                View::Graph => View::Result,
                View::Result => View::Tree,
            }),
            Key::BackTab => Some(match self.view() {
                View::Tree => View::Result,
                View::Graph => View::Tree,
                View::Result => View::Graph,
            }),
            _ => None,
        };
        if let Some(view) = target {
            self.result = view == View::Result;
            if self.in_details() {
                self.pane.key(&Key::Esc);
            }
            if !self.result && self.pane.graph() != (view == View::Graph) {
                self.pane.key(&Key::Char('\t'));
            }
            return;
        }
        match key {
            Key::Esc if !self.in_details() => {}
            Key::Char('f') if self.read_only || self.in_details() => {}
            Key::Enter => self.pane.key(key),
            _ if self.in_details() => self.pane.key(key),
            Key::Up if self.result => self.result_scroll.up(),
            Key::Down if self.result => self.result_scroll.down(),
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
            lines.push(view_header(&header, w, self.view(), false));
        }
        if h >= 12 {
            lines.push(console::dim(&format!(" {path}")));
            lines.push(console::dim(&"─".repeat(w)));
        }
        let status = if h >= 5 { console::live_status() } else { None };
        let actions = if self.in_details() {
            "Ctrl+C interrupt"
        } else {
            "Ctrl+C interrupt  f follow"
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
    fn workflow(&mut self, body: usize, w: usize, steps: &Steps) -> Vec<String> {
        let mode = self.mode();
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
        let preview = selected
            .and_then(|s| s.answer.as_deref())
            .filter(|_| room >= 3)
            .map(|text| console::live_markdown(text, text_width))
            .unwrap_or_default();
        let count = preview.len().min(room.saturating_sub(1) / 2);
        let slots = room - count - usize::from(count > 0);
        let mut recent = vec![console::bold_cyan(" Activity")];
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
fn shortcuts_wrap_without_splitting_bindings() {
    let hints = "q exit  r rerun  ↑↓ step  Enter details  Space fold";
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
    let program = dfl::check_source("(dfl 1)(bash test \"echo test\")").unwrap();
    std::mem::ManuallyDrop::new(Dashboard {
        pane: Live::new(&program, Path::new("."), Path::new("test.dfl")),
        title: "dfl - test".into(),
        started: Instant::now(),
        frame: Frame::default(),
        result: false,
        result_scroll: Tail::default(),
        read_only: false,
        partial: vec![],
        partial_width: 0,
        seen: 0,
    })
}

#[test]
fn graph_reserves_the_selected_card_before_activity_on_resize() {
    let mut screen = test_dashboard();
    let program = dfl::check_source(
        r#"(dfl 1)
        (bash "first")
        (bash "one\ntwo\nthree\nfour\nfive\nsix\nseven")
        (bash "last")"#,
    )
    .unwrap();
    screen.pane = Live::new(&program, Path::new("."), Path::new("test.dfl"));
    screen.key(&Key::Char('2'));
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
    for key in [Key::Other, Key::Char('2')] {
        screen.key(&key);
        let id = screen.pane.selected().to_owned();
        let mut steps = Steps::new();
        steps.insert(
            id.clone(),
            console::LiveStep {
                status: "running",
                elapsed: Default::default(),
                order: 1,
                agent_log: None,
                activity: (0..20).map(|i| format!("event-{i}")).collect(),
                answer: None,
            },
        );
        for width in [80, 120] {
            screen.key(&Key::Char('a'));
            assert!(screen.pane.following());
            assert!(!screen.hints("").contains("a activity"));
            let lines = screen.workflow(12, width, &steps).join("\n");
            assert!(lines.contains("event-19") && !lines.contains("event-0"));
            assert!(!lines.contains("[a]"));
        }
        screen.key(&Key::Enter);
        assert!(screen.hints("").contains("l expand"));
        assert!(!screen
            .workflow(8, 80, &steps)
            .join("\n")
            .contains("event-19"));
        screen.key(&Key::Char('l'));
        assert!(screen.hints("").contains("l collapse"));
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
        (Key::BackTab, "Result"),
        (Key::BackTab, "Graph"),
        (Key::BackTab, "Tree"),
        (Key::Char('3'), "Result"),
        (Key::Char('\t'), "Tree"),
    ] {
        screen.key(&key);
        assert_eq!(screen.mode(), mode);
        assert!(!screen.hints("").contains("Esc"));
        screen.key(&Key::Enter);
        assert!(screen.in_details());
        for _ in 0..2 {
            screen.key(&Key::Esc);
            assert_eq!(screen.mode(), mode);
        }
        let number = match mode {
            "Tree" => 1,
            "Graph" => 2,
            _ => 3,
        };
        let wide = screen.lines(8, 80).join("\n");
        assert!(
            wide.contains(&format!("▶ [{number}] {mode}"))
                && wide.contains("[1] Tree")
                && wide.contains("[2] Graph")
                && wide.contains("[3] Result")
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
        );
    }
}

#[test]
fn result_follows_until_scrolled_up_and_resumes_at_the_end() {
    let mut screen = test_dashboard();
    screen.key(&Key::Char('3'));
    let mut content = (0..5).map(|i| i.to_string()).collect::<Vec<_>>();
    let page = |screen: &mut Dashboard, content: &[String]| {
        Dashboard::result_rows(&mut screen.result_scroll, content, 2)
    };
    assert_eq!(page(&mut screen, &content), ["3", "4"]);
    screen.key(&Key::Up);
    content.push("5".into());
    screen.key(&Key::Char('1'));
    screen.key(&Key::Char('3'));
    assert_eq!(page(&mut screen, &content), ["2", "3"]);
    screen.key(&Key::Down);
    screen.key(&Key::Down);
    assert_eq!(page(&mut screen, &content), ["4", "5"]);
    content.push("6".into());
    assert_eq!(page(&mut screen, &content), ["5", "6"]);
}

#[test]
fn fits_resized_viewports_in_all_modes() {
    let mut screen = test_dashboard();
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
