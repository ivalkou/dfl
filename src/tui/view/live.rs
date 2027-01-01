use super::{console, screen, HashSet, Key, Layout, Node, Path, Preview, Program};
use crate::tui::console::LiveStep;
use crate::tui::terminal::Tail;
use std::collections::HashMap;

pub struct Live {
    root: Node,
    selected: String,
    folded: HashSet<usize>,
    graph: bool,
    graph_leaves: HashSet<usize>,
    details: bool,
    expanded: bool,
    reveal_log: bool,
    log: super::step_log::StepLog,
    follow: bool,
    details_scroll: Tail,
    left: usize,
    panned: bool,
    other_pan: (usize, bool),
}

fn elapsed_time(step: &LiveStep) -> String {
    let secs = step.elapsed.as_secs();
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn badge(step: &LiveStep) -> String {
    let symbol = match step.status {
        "running" => console::spinner_frame(step.elapsed),
        "done" => "✓",
        "restored" => return "✓ restored ".into(),
        "failed" => "✗",
        "interrupted" => "■",
        _ => "○",
    };
    format!("{symbol} {} ", elapsed_time(step))
}

impl Node {
    // A running container is a target only if none of its descendants are running.
    fn refresh(&mut self, steps: &HashMap<String, LiveStep>) -> Option<(usize, &str)> {
        let step = steps.get(&self.step_id);
        if !self.step_id.is_empty() {
            self.badge = step.map_or_else(|| "○ ".into(), badge);
            self.live_title = step.and_then(|s| {
                if s.status == "restored" && !s.elapsed.is_zero() {
                    Some(format!("{} · {}", self.title, elapsed_time(s)))
                } else {
                    s.iteration.map(|(iteration, max)| {
                        if self.kind == super::Kind::ForIn {
                            let item = s.item.map(|i| format!(" · item {i}")).unwrap_or_default();
                            format!("{} · {iteration}/{max} done{item}", self.title)
                        } else {
                            format!("until · {iteration}/{max}")
                        }
                    })
                }
            });
        }
        self.children
            .iter_mut()
            .chain(self.handler.as_deref_mut())
            .filter_map(|child| child.refresh(steps))
            .max_by_key(|&(order, _)| order)
            .or_else(|| {
                step.filter(|s| s.status == "running")
                    .map(|s| (s.order, self.step_id.as_str()))
            })
    }
}

impl Live {
    pub fn new(program: &Program, base: &Path, file: &Path) -> Self {
        let canonical = file.canonicalize().unwrap_or_else(|_| file.to_owned());
        let source_root = canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| base.to_path_buf());
        let mut preview = Preview {
            stack: vec![canonical],
            source_roots: vec![source_root],
            isolate: program.isolate,
            ..Preview::default()
        };
        Self::from_root(preview.tree(program, base, "root"))
    }

    // Replay the recorded order, never today's workflow source. A completed
    // workflow can contain only log statements and have no journal leaves.
    pub fn recorded(steps: &[(String, String, LiveStep)]) -> Self {
        let mut root = Node::new(super::Kind::Workflow, "Recorded steps");
        for (id, name, _) in steps {
            let mut node = Node::new(super::Kind::Step, name);
            node.step_id = id.clone();
            root.children.push(node);
        }
        if root.children.is_empty() {
            root.title = "No recorded steps".into();
            root.step_id = "empty".into();
        }
        Self::from_root(root)
    }

    fn from_root(root: Node) -> Self {
        Self {
            selected: root.children.first().unwrap_or(&root).step_id.clone(),
            root,
            folded: HashSet::new(),
            graph: false,
            graph_leaves: HashSet::new(),
            details: false,
            expanded: false,
            reveal_log: false,
            log: Default::default(),
            follow: true,
            details_scroll: Tail::default(),
            left: 0,
            panned: false,
            other_pan: (0, false),
        }
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    pub fn thinking_hint(&self) -> &'static str {
        if !self.log.has_thinking() {
            ""
        } else if self.log.thinking {
            "  [t] hide thinking"
        } else {
            "  [t] show thinking"
        }
    }

    // Discover summaries before the dashboard sizes the shortcut rows.
    pub fn prepare_details(&mut self, steps: &HashMap<String, LiveStep>, width: usize) {
        if !self.details {
            return;
        }
        let path = steps
            .get(&self.selected)
            .and_then(|step| step.agent_log.as_deref());
        if path
            .and_then(|path| self.log.load(path, width, self.expanded))
            .is_none()
        {
            self.log = Default::default();
        }
    }

    pub fn following(&self) -> bool {
        self.follow && !self.details
    }

    pub fn step_title(&self, id: &str) -> Option<&str> {
        fn find<'a>(node: &'a Node, id: &str) -> Option<&'a str> {
            if node.step_id == id {
                return Some(&node.title);
            }
            node.children
                .iter()
                .chain(node.handler.as_deref())
                .find_map(|child| find(child, id))
        }
        find(&self.root, id)
    }

    pub fn selected(&self) -> &str {
        &self.selected
    }

    pub fn graph(&self) -> bool {
        self.graph
    }

    pub fn mode(&self) -> &'static str {
        if self.details {
            "Details"
        } else if self.graph {
            "Graph"
        } else {
            "Tree"
        }
    }

    pub fn key(&mut self, key: &Key) {
        match key {
            Key::Char('f') => {
                self.follow = true;
                self.details = false;
                self.panned = false;
            }
            Key::Char('\t') => {
                // Tree initially hides leaf fields; Graph initially shows them.
                // Share group folds, but keep each mode's leaf toggles separate.
                for (_, _, node) in Layout::compact(&self.root, &HashSet::new()).positions() {
                    if node.group() {
                        continue;
                    }
                    let id = node.id();
                    let previous = self.folded.remove(&id);
                    if self.graph_leaves.remove(&id) {
                        self.folded.insert(id);
                    }
                    if previous {
                        self.graph_leaves.insert(id);
                    }
                }
                self.graph = !self.graph;
                self.details = false;
                std::mem::swap(&mut self.left, &mut self.other_pan.0);
                std::mem::swap(&mut self.panned, &mut self.other_pan.1);
            }
            Key::Enter if self.details => {}
            Key::Enter | Key::Backspace | Key::Esc => {
                self.details = matches!(key, Key::Enter);
                self.expanded = false;
                self.reveal_log = false;
                self.log = Default::default();
                self.details_scroll = Tail::default();
            }
            Key::Char('t') if self.details && self.log.has_thinking() => {
                self.log.toggle_thinking();
                self.reveal_log = self.log.thinking;
                self.details_scroll = Tail::default();
            }
            Key::Char('l') if self.details => {
                self.expanded = !self.expanded;
                self.reveal_log = self.expanded;
                self.details_scroll = Tail::default();
            }
            Key::Up if self.details => self.details_scroll.up(),
            Key::Down if self.details => self.details_scroll.down(),
            _ if self.details => {}
            Key::Left | Key::Right => {
                self.follow = false;
                self.panned = true;
                self.left = if matches!(key, Key::Left) {
                    self.left.saturating_sub(8)
                } else {
                    self.left + 8
                };
            }
            Key::Up | Key::Down | Key::Char(' ') => {
                // Synthetic branch labels and workflow headers have no runtime identity.
                let layout = Layout::compact(&self.root, &self.folded);
                let mut positions = layout.positions();
                positions.retain(|p| !p.2.step_id.is_empty());
                let i = positions
                    .iter()
                    .position(|p| p.2.step_id == self.selected)
                    .unwrap();
                let node = positions[i].2;
                match key {
                    Key::Up => self
                        .selected
                        .clone_from(&positions[i.saturating_sub(1)].2.step_id),
                    Key::Down => self
                        .selected
                        .clone_from(&positions[(i + 1).min(positions.len() - 1)].2.step_id),
                    _ if node.foldable() => {
                        if !self.folded.remove(&node.id()) {
                            self.folded.insert(node.id());
                        }
                    }
                    _ => return,
                }
                self.follow = false;
                self.panned = false;
            }
            _ => {}
        }
    }

    pub fn refresh(&mut self, steps: &HashMap<String, LiveStep>) {
        let following = self.following();
        if let Some((_, id)) = self.root.refresh(steps) {
            if following && self.selected != id {
                self.selected = id.to_owned();
                self.panned = false;
                // Reopen only ancestors of the running step, preserving unrelated folds.
                if !self.folded.is_empty() {
                    for (_, _, node) in Layout::compact(&self.root, &HashSet::new()).positions() {
                        if self
                            .selected
                            .strip_prefix(&node.step_id)
                            .is_some_and(|s| s.starts_with('/'))
                        {
                            self.folded.remove(&node.id());
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn render(
        &mut self,
        rows: usize,
        cols: usize,
        steps: &HashMap<String, LiveStep>,
    ) -> Vec<String> {
        self.prepare_details(steps, cols);
        self.render_with_activity(rows, cols, steps, 0).0
    }

    pub fn render_with_activity(
        &mut self,
        rows: usize,
        cols: usize,
        steps: &HashMap<String, LiveStep>,
        activity: usize,
    ) -> (Vec<String>, usize) {
        self.refresh(steps);
        if rows == 0 || cols == 0 {
            return (vec![], 0);
        }
        let layout = if self.graph && !self.details {
            Layout::new(&self.root, true, Some(&self.folded))
        } else {
            Layout::compact(&self.root, &self.folded)
        };
        let (y, x, node) = layout
            .positions()
            .into_iter()
            .find(|p| p.2.step_id == self.selected)
            .unwrap();
        if self.details {
            let mut lines = screen::details(node, cols);
            let mut events: &[String] = &[];
            let mut thoughts: &[String] = &[];
            let mut output = Vec::new();
            if let Some(step) = steps.get(&self.selected) {
                let label = if step.status == "restored" {
                    format!(
                        "{} ·  {}",
                        node.badge,
                        node.live_title.as_deref().unwrap_or(&node.title)
                    )
                } else {
                    format!(
                        "{}{}  ·  {}",
                        node.badge,
                        step.status,
                        node.live_title.as_deref().unwrap_or(&node.title)
                    )
                };
                lines.push(match step.status {
                    "done" | "restored" => console::bold_green(&label),
                    "failed" => console::bold_red(&label),
                    "interrupted" => console::bold_yellow(&label),
                    _ => console::bold_cyan(&label),
                });
                if self.expanded || step.agent_log.is_some() {
                    lines.push(console::bold_cyan("Activity"));
                    if step.agent_log.is_some() {
                        match self.log.cached_lines(step.answer.as_deref()) {
                            Some(log) => (events, thoughts) = log,
                            None => lines.push(console::dim("Log unavailable")),
                        }
                    }
                    let empty = events.is_empty() && thoughts.is_empty();
                    if empty || step.status == "failed" {
                        // Runtime diagnostics are not part of the adapter stream.
                        let target = if empty { &mut lines } else { &mut output };
                        for event in &step.activity {
                            for line in event.lines() {
                                target.extend(console::wrap_visible_words(line, cols));
                            }
                        }
                    }
                }
                if let Some(answer) = step.answer.as_deref() {
                    output.push(String::new());
                    output.push(console::bold_cyan("Output"));
                    output.extend(console::live_markdown(answer, cols));
                }
            } else {
                lines.push(console::bold_cyan("Activity"));
                lines.push(console::dim("Not visited"));
            }
            // A long answer would otherwise hide the entire newly expanded log.
            let before_output = lines.len() + events.len() + thoughts.len();
            if std::mem::take(&mut self.reveal_log) && output.len() >= rows {
                self.details_scroll.show(before_output, rows);
            }
            let start = self
                .details_scroll
                .start(before_output + output.len(), rows);
            return (
                lines
                    .iter()
                    .chain(events)
                    .chain(thoughts)
                    .chain(&output)
                    .skip(start)
                    .take(rows)
                    .map(|s| console::truncate_visible(s, cols, "…"))
                    .collect(),
                0,
            );
        }
        let (start, end, right) = layout.bounds(y, node);
        let activity = if self.graph {
            match activity.min(rows.saturating_sub(end - start)) {
                0 | 1 => 0,
                available => available,
            }
        } else {
            activity
        };
        let rows = rows - activity;
        let gutter = if self.graph { 0 } else { cols.min(2) };
        let width = cols - gutter;
        let top = y
            .saturating_sub(rows / 3)
            .min(layout.rows.len().saturating_sub(rows));
        // Keep both borders visible when possible, and the title even in one row.
        let top = if self.graph && rows > 1 {
            top.max(end.saturating_sub(rows)).min(start)
        } else {
            top
        };
        if !self.panned {
            self.left = x.saturating_sub(width.saturating_sub(right - x) / 2);
        }
        self.left = self.left.min(layout.w.saturating_sub(width));
        let left = self.left;
        let lines = (top..(top + rows).min(layout.rows.len()))
            .map(|row| {
                let marker = match (gutter, row == y) {
                    (0, _) => "",
                    (1, true) => "▶",
                    (1, false) => " ",
                    (_, true) => "▶ ",
                    (_, false) => "  ",
                };
                let cut = !self.graph && width > 0 && layout.clipped_right(row, left + width);
                let line = layout.line(row, left, width - usize::from(cut), Some(node.id()));
                format!("{marker}{line}{}", if cut { "…" } else { "" })
            })
            .collect();
        (lines, activity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pane(source: &str) -> Live {
        let program = dfl::check_source(source).unwrap();
        Live::new(&program, Path::new("."), Path::new("workflow.dfl"))
    }

    fn step(status: &'static str, order: usize) -> LiveStep {
        LiveStep {
            status,
            elapsed: Duration::from_millis(1250),
            order,
            iteration: None,
            item: None,
            agent_log: None,
            activity: vec!["reading notes".into()],
            answer: None,
        }
    }

    #[test]
    fn tree_and_graph_show_the_current_iteration_and_reset_pinned_details() {
        let source = r#"(dfl 1) (agent probe) (agent writer)
            (until #f :max 5 :on-limit (log "end")
              (run probe "start") (run writer "write") (run probe "finish"))"#;
        let frames = console::loop_snapshots(source);
        let mut live = pane(source);
        let first = &frames[1];
        let second = &frames[2];
        live.refresh(first);
        live.key(&Key::Up);
        assert_eq!(live.selected(), "root/stmt:0/stmt:1");
        live.key(&Key::Enter);
        live.key(&Key::Char('l'));
        let before = live.render(40, 100, first).join("\n");
        assert!(before.contains("previous activity") && before.contains("previous answer"));
        let after = live.render(40, 100, second).join("\n");
        assert!(after.contains("Not visited"), "{after}");
        assert!(!after.contains("previous activity") && !after.contains("previous answer"));
        live.key(&Key::Esc);
        for mode in ["Tree", "Graph"] {
            assert_eq!(live.mode(), mode);
            let lines = live.render(80, 120, second);
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("until") && line.contains("2/5")),
                "{lines:?}"
            );
            assert!(
                lines.iter().any(|line| line.contains("○ run writer")),
                "{lines:?}"
            );
            live.key(&Key::Char('\t'));
        }
    }

    #[test]
    fn for_in_progress_is_visible_in_tree_graph_and_details() {
        let mut live = pane(r#"(dfl 1) (for-in task ("A" "B") :parallel 3 (log "visit"))"#);
        let mut parent = step("running", 1);
        parent.iteration = Some((1, 2));
        parent.item = Some(2);
        let steps = HashMap::from([("root/stmt:0".into(), parent)]);
        for mode in ["Tree", "Graph", "Details"] {
            assert_eq!(live.mode(), mode);
            let text = live.render(40, 120, &steps).join("\n");
            for part in ["for-in task", "parallel 3", "1/2 done", "item 2"] {
                assert!(text.contains(part), "{text}");
            }
            assert!(!text.contains("until") && !text.contains("limit → fail"));
            if mode == "Graph" {
                assert!(text.contains("repeat"));
            }
            if mode == "Details" {
                assert!(text.contains("Steps per item"));
            }
            live.key(&if mode == "Tree" {
                Key::Char('\t')
            } else {
                Key::Enter
            });
        }
    }

    #[test]
    fn follows_running_leaves_and_reopens_a_folded_branch() {
        let mut live = pane(r#"(dfl 1) (parallel (log "left") (log "right")) (log "last")"#);
        let mut steps = HashMap::from([
            ("root/stmt:0".into(), step("running", 9)),
            ("root/stmt:0/branch:0".into(), step("running", 1)),
            ("root/stmt:0/branch:1".into(), step("running", 2)),
        ]);
        assert_eq!(live.mode(), "Tree");
        let view = live.render(20, 80, &steps).join("\n");
        assert!(view.contains("⠹ 00:01"));
        assert!(view
            .lines()
            .any(|line| line.starts_with('▶') && line.contains("right")));
        assert!(live.following());
        assert_eq!(live.selected(), "root/stmt:0/branch:1");
        steps.get_mut("root/stmt:0/branch:1").unwrap().status = "done";
        assert!(live.render(20, 80, &steps).join("\n").contains("✓"));
        assert_eq!(live.selected(), "root/stmt:0/branch:0");
        live.key(&Key::Up);
        assert!(!live.following());
        live.key(&Key::Char(' '));
        assert!(!live.render(20, 80, &steps).join("\n").contains("left"));
        live.key(&Key::Down);
        live.key(&Key::Char('\t'));
        assert_eq!(live.mode(), "Graph");
        live.render(20, 80, &steps);
        assert_eq!(live.selected(), "root/stmt:1");
        live.key(&Key::Char('f'));
        assert!(live.render(40, 100, &steps).join("\n").contains("left"));
        assert_eq!(live.selected(), "root/stmt:0/branch:0");
    }

    #[test]
    fn details_pin_the_step_and_scroll_activity_and_fields() {
        let mut live = pane(r#"(dfl 1) (shell "echo compact") (log "finished")"#);
        let mut steps = HashMap::from([("root/stmt:0".into(), step("running", 1))]);
        assert!(!live
            .render(20, 80, &steps)
            .join("\n")
            .contains("echo compact"));
        live.key(&Key::Enter);
        assert_eq!(live.mode(), "Details");
        steps.insert("root/stmt:1".into(), step("running", 2));
        steps.get_mut("root/stmt:0").unwrap().answer = Some("long answer".into());
        let collapsed = live.render(20, 80, &steps).join("\n");
        assert!(collapsed.contains("long answer") && !collapsed.contains("reading notes"));
        live.key(&Key::Char('l'));
        let details = live.render(20, 80, &steps).join("\n");
        assert!(details.find("Activity").unwrap() < details.find("long answer").unwrap());
        assert!(details.contains("reading notes") && details.contains("echo compact"));
        live.key(&Key::Char('l'));
        assert_eq!(live.render(20, 80, &steps).join("\n"), collapsed);
        live.key(&Key::Char('l'));
        assert!(live
            .render(2, 80, &steps)
            .join("\n")
            .contains("reading notes"));
        live.key(&Key::Char('l'));
        assert!(live.render(1, 80, &steps)[0].contains("long answer"));
        live.key(&Key::Up);
        assert!(live.render(1, 80, &steps)[0].contains("Output"));
        live.key(&Key::Backspace);
        assert_eq!(live.mode(), "Tree");
        live.render(20, 80, &steps);
        assert_eq!(live.selected(), "root/stmt:1");
    }

    #[test]
    fn thinking_is_local_to_details_and_independent_of_log_expansion() {
        use std::io::Write;
        let mut live = pane(r#"(dfl 1) (agent a) (run a "test")"#);
        let dir = std::env::temp_dir().join(format!("dfl-thinking-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("agent.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        let mut agent = step("running", 1);
        agent.agent_log = Some(path);
        agent.answer = Some("answer".into());
        let steps = HashMap::from([("root/stmt:0".into(), agent)]);
        file.write_all(br#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","redacted":true,"thinking":"private"}]}}
{"type":"message_end","message":{"role":"user","content":[{"type":"thinking","thinking":"private"}]}}
"#).unwrap();
        live.key(&Key::Enter);
        live.render(40, 80, &steps);
        assert_eq!(live.thinking_hint(), "");
        file.write_all(br#"{"type":"message_update","message":{"role":"assistant","content":[{"type":"thinking","thinking":"preview"}]}}
"#).unwrap();
        assert!(!live.render(40, 80, &steps).join("\n").contains("preview"));
        assert!(live.thinking_hint().contains("[t] show"));
        live.key(&Key::Char('t'));
        assert!(live.render(40, 80, &steps).join("\n").contains("preview"));
        file.write_all(br#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"first\u001b[2J"},{"type":"text","text":"progress"}]}}
{"type":"item.completed","item":{"type":"reasoning","text":"second"}}
{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}
"#).unwrap();
        let shown = live.render(40, 80, &steps).join("\n");
        assert!(live.thinking_hint().contains("[t] hide"));
        assert_eq!(shown.matches("◇ thinking").count(), 2);
        assert!(
            !shown.contains("private")
                && !shown.contains("preview")
                && !shown.contains("progress")
                && !shown.contains("\x1b[2J")
        );
        live.key(&Key::Char('l'));
        let full = live.render(40, 60, &steps).join("\n");
        assert!(full.find("first").unwrap() < full.find("progress").unwrap());
        assert!(full.find("progress").unwrap() < full.find("second").unwrap());
        assert_eq!(full.matches("answer").count(), 1);
        live.key(&Key::Char('t'));
        let hidden = live.render(40, 60, &steps).join("\n");
        assert!(
            hidden.contains("progress") && !hidden.contains("second") && !hidden.contains("first")
        );
        live.key(&Key::Char('t'));
        live.key(&Key::Esc);
        live.key(&Key::Enter);
        assert!(!live
            .render(40, 80, &steps)
            .join("\n")
            .contains("◇ thinking"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn details_drop_cached_timeout_tail_and_reopen_only_summarized_activity() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("dfl-timeout-details-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        let prefix = r#"{"type":"item.completed","item":{"type":"command_execution","command":"echo kept-tool","exit_code":0}}
{"type":"item.completed","item":{"type":"reasoning","text":"kept-thought"}}
{"type":"item.completed","item":{"type":"agent_message","text":"kept-message"}}
"#;
        let tail = prefix.replace("kept", "drained");
        fs::write(&path, format!("{prefix}{tail}")).unwrap();
        let mut live = pane(r#"(dfl 1) (agent a) (run a "test")"#);
        let mut agent = step("failed", 1);
        agent.agent_log = Some(path.clone());
        agent.activity = vec!["agent timed out".into()];
        let steps = HashMap::from([("root/stmt:0".into(), agent)]);
        live.key(&Key::Enter);
        live.key(&Key::Char('l'));
        live.render(40, 80, &steps);
        live.key(&Key::Char('t'));
        let full = live.render(40, 80, &steps).join("\n");
        for event in ["drained-tool", "drained-thought", "drained-message"] {
            assert!(full.contains(event), "{full}");
        }

        // The adapter can publish the boundary after the view has read the raw log.
        fs::write(
            path.with_extension("summary-bytes"),
            (prefix.len() as u64).to_le_bytes(),
        )
        .unwrap();
        let cached = live.render(40, 80, &steps).join("\n");
        assert!(
            cached.contains("kept-message") && cached.contains("kept-thought"),
            "{cached}"
        );
        assert!(!cached.contains("drained"), "{cached}");

        live.key(&Key::Esc);
        for (key, expanded, thinking) in [
            (Key::Enter, false, false),
            (Key::Char('l'), true, false),
            (Key::Char('t'), true, true),
            (Key::Char('l'), false, true),
        ] {
            live.key(&key);
            let activity = live.render(40, 80, &steps).join("\n");
            assert!(
                activity.contains("kept-tool") && activity.contains("agent timed out"),
                "{activity}"
            );
            assert_eq!(activity.contains("kept-message"), expanded, "{activity}");
            assert_eq!(activity.contains("kept-thought"), thinking, "{activity}");
            assert!(!activity.contains("drained"), "{activity}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn details_never_replay_unbounded_activity_for_invalid_or_empty_limits() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("dfl-details-limit-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        let marker = path.with_extension("summary-bytes");
        fs::write(&path, br#"{"type":"message_update","message":{"role":"assistant","content":[{"type":"thinking","thinking":"preview"}]}}
{"type":"tool_execution_start","toolName":"read","args":{"path":"drained.txt"}}
"#).unwrap();
        let mut live = pane(r#"(dfl 1) (agent a) (run a "test")"#);
        let mut agent = step("failed", 1);
        agent.agent_log = Some(path);
        let steps = HashMap::from([("root/stmt:0".into(), agent)]);
        live.key(&Key::Enter);
        for limit in [&[0xff; 7][..], &[0xff; 8], &[0xff; 9], &0u64.to_le_bytes()] {
            let full = live.render(40, 80, &steps).join("\n");
            assert!(full.contains("drained.txt"), "{full}");
            assert!(!live.thinking_hint().is_empty());
            fs::write(&marker, limit).unwrap();
            let limited = live.render(40, 80, &steps).join("\n");
            assert!(!limited.contains("drained.txt"), "{limit:?}: {limited}");
            assert_eq!(live.thinking_hint(), "");
            fs::remove_file(&marker).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn details_follow_new_events_unless_scrolled_up() {
        let mut live = pane(r#"(dfl 1) (log "example")"#);
        let id = live.selected().to_owned();
        let mut running = step("running", 1);
        running.activity = (0..5).map(|i| format!("event-{i}")).collect();
        let mut steps = HashMap::from([(id.clone(), running)]);
        live.key(&Key::Enter);
        live.key(&Key::Char('l'));
        assert_eq!(live.render(2, 80, &steps), ["event-3", "event-4"]);
        steps.get_mut(&id).unwrap().activity.push("event-5".into());
        assert_eq!(live.render(2, 80, &steps), ["event-4", "event-5"]);

        live.key(&Key::Up);
        assert_eq!(live.render(2, 80, &steps), ["event-3", "event-4"]);
        steps.get_mut(&id).unwrap().activity.push("event-6".into());
        assert_eq!(live.render(2, 80, &steps), ["event-3", "event-4"]);
        live.key(&Key::Down);
        live.key(&Key::Down);
        assert_eq!(live.render(2, 80, &steps), ["event-5", "event-6"]);
        steps.get_mut(&id).unwrap().answer = Some("first line\nlast line".into());
        assert_eq!(live.render(1, 80, &steps), ["last line"]);

        live.key(&Key::Up);
        live.key(&Key::Esc);
        live.key(&Key::Enter);
        assert_eq!(live.render(1, 80, &steps), ["last line"]);
    }

    #[test]
    fn details_render_saved_markdown_and_escape_returns_to_graph() {
        let mut live = pane(r#"(dfl 1)(agent a)(run a "test")"#);
        let mut done = step("done", 1);
        done.answer = Some("**Success** for \x60src/lib.rs\x60".into());
        let steps = HashMap::from([("root/stmt:0".into(), done)]);
        live.key(&Key::Char('\t'));
        live.key(&Key::Enter);
        let result = live.render(20, 40, &steps).join("\n");
        assert!(result.contains("Success for src/lib.rs"));
        live.key(&Key::Esc);
        assert_eq!(live.mode(), "Graph");
    }

    #[test]
    fn horizontal_pan_moves_and_returns_to_the_same_slice() {
        let mut live = pane(r#"(dfl 1) (log "abcdefghijklmnopqrstuvwxyz")"#);
        let steps = HashMap::new();
        let initial = live.render(1, 16, &steps);
        live.key(&Key::Right);
        assert_ne!(live.render(1, 16, &steps), initial);
        live.key(&Key::Left);
        assert_eq!(live.render(1, 16, &steps), initial);
    }

    #[test]
    fn switching_views_keeps_each_horizontal_pan() {
        let mut live = pane(r#"(dfl 1) (log "abcdefghijklmnopqrstuvwxyz")"#);
        let steps = HashMap::new();
        live.key(&Key::Right);
        let tree_panned = live.render(2, 16, &steps);
        live.key(&Key::Char('\t'));
        let graph_initial = live.render(2, 16, &steps);
        live.key(&Key::Right);
        let graph_panned = live.render(2, 16, &steps);
        assert_ne!(graph_panned, graph_initial);
        live.key(&Key::Char('\t'));
        assert_eq!(live.render(2, 16, &steps), tree_panned);
        live.key(&Key::Char('\t'));
        assert_eq!(live.render(2, 16, &steps), graph_panned);
    }

    #[test]
    fn skips_synthetic_labels_and_clips_both_layouts() {
        let mut live = pane(
            r#"(dfl 1) (until #f :max 2 :on-limit (log "end")
            (if #t (shell "true" :on-fail (log "error")) (log "skip")))"#,
        );
        let steps = HashMap::from([
            ("root/stmt:0/stmt:0/then".into(), step("failed", 1)),
            ("root/stmt:0/on-limit".into(), step("interrupted", 2)),
        ]);
        for id in [
            "stmt:0",
            "stmt:0/then",
            "stmt:0/then/on-fail",
            "stmt:0/else",
            "on-limit",
        ] {
            live.key(&Key::Down);
            assert_eq!(live.selected(), format!("root/stmt:0/{id}"));
        }
        for _ in 0..2 {
            let full = live.render(100, 160, &steps).join("\n");
            assert!(full.contains('✗') && full.contains('■'));
            for cols in [0, 1, 2, 11] {
                let lines = live.render(3, cols, &steps);
                assert!(lines.len() <= 3);
                assert!(lines.iter().all(|l| console::visible_width(l) <= cols));
            }
            live.key(&Key::Right);
            live.render(3, 11, &steps);
            live.key(&Key::Left);
            live.key(&Key::Char('\t'));
        }
    }
}
