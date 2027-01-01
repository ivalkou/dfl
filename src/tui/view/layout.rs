use super::{HashSet, Kind, Node};
use crate::tui::console::{self, visible_width as width};

// Keep text separate from geometry. Clip before styling, never through an ANSI sequence.
#[derive(Default)]
pub(super) struct Span<'a> {
    x: usize,
    text: String,
    node: Option<&'a Node>,
    // Only the title is a navigation target, even on a multi-line card.
    card: Option<Kind>,
    anchor: bool,
}
pub(super) struct Layout<'a> {
    pub(super) rows: Vec<Vec<Span<'a>>>,
    pub(super) w: usize,
    continues: bool,
    returns: bool,
}
impl<'a> Layout<'a> {
    fn empty() -> Self {
        Self {
            rows: vec![],
            w: 0,
            continues: true,
            returns: false,
        }
    }
    pub fn new(root: &'a Node, graph: bool, fold: Option<&HashSet<usize>>) -> Self {
        let mut l = Self::empty();
        if graph {
            l = Self::graph(root, fold)
        } else {
            l.tree(root, "", "", "", fold, false)
        }
        l
    }
    pub fn compact(root: &'a Node, fold: &HashSet<usize>) -> Self {
        let mut l = Self::empty();
        l.tree(root, "", "", "", Some(fold), true);
        l
    }
    // Follow source order, not the row order of side-by-side branches.
    pub fn ordered_positions(&self, root: &'a Node) -> Vec<(usize, usize, &'a Node)> {
        use std::collections::HashMap;
        fn visit<'a>(
            node: &'a Node,
            coords: &HashMap<usize, (usize, usize)>,
            out: &mut Vec<(usize, usize, &'a Node)>,
        ) {
            if let Some(&(y, x)) = coords.get(&node.id()) {
                out.push((y, x, node));
                for child in node.children.iter().chain(node.handler.as_deref()) {
                    visit(child, coords, out);
                }
            }
        }
        let coords = self
            .positions()
            .into_iter()
            .map(|(y, x, n)| (n.id(), (y, x)))
            .collect();
        let mut out = vec![];
        visit(root, &coords, &mut out);
        out
    }
    pub fn positions(&self) -> Vec<(usize, usize, &'a Node)> {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(y, row)| {
                row.iter().filter(|s| s.anchor).filter_map(move |s| {
                    // Tree navigation starts at the branch, not the indented label.
                    let x = if s.card.is_some() { s.x } else { 0 };
                    s.node.map(|n| (y, x, n))
                })
            })
            .collect()
    }
    // Exclusive bottom and right edges of the selected card (one row in the tree).
    pub fn bounds(&self, y: usize, node: &Node) -> (usize, usize, usize) {
        let owns = |s: &Span<'_>| s.node.is_some_and(|n| std::ptr::eq(n, node));
        let title = self.rows[y].iter().find(|s| owns(s)).unwrap();
        let top = if title.card.is_some() { y - 1 } else { y };
        let height = self.rows[y..]
            .iter()
            .take_while(|row| row.iter().any(owns))
            .count();
        (top, y + height, title.x + width(&title.text))
    }
    pub fn clipped_right(&self, y: usize, right: usize) -> bool {
        self.rows[y]
            .last()
            .is_some_and(|s| s.x + width(&s.text) > right)
    }
    pub fn line(&self, y: usize, left: usize, cols: usize, selected: Option<usize>) -> String {
        let mut line = String::new();
        let mut end = left;
        for span in &self.rows[y] {
            let active = span.node.is_some_and(|n| Some(n.id()) == selected);
            let mut x = span.x;
            let mut part = String::new();
            for c in span.text.chars() {
                let w = console::char_width(c);
                if x + w > left + cols {
                    break;
                }
                if x >= left {
                    if part.is_empty() {
                        line.push_str(&" ".repeat(x.saturating_sub(end)));
                    }
                    part.push(
                        if active && span.anchor && span.card.is_some() && x == span.x + 1 {
                            '▶'
                        } else {
                            c
                        },
                    );
                    end = x + w;
                }
                x += w;
            }
            if part.is_empty() {
                continue;
            }
            if selected.is_none() {
                line.push_str(&part);
                continue;
            }
            let status = span
                .node
                .filter(|_| span.anchor)
                .and_then(|n| n.badge.chars().next());
            let running = status.is_some_and(|c| {
                console::SPINNER_FRAMES
                    .iter()
                    .any(|frame| frame.starts_with(c))
            });
            // Apply the background to each painted segment: each color reset
            // also clears the background. Only the title carries status.
            let mut append = |styled: String| {
                if active {
                    line.push_str(&console::selected(&styled));
                } else {
                    line.push_str(&styled);
                }
            };
            if let Some(kind) = span.card {
                if !span.anchor {
                    append(kind.paint(&part, false));
                    continue;
                }
                let left_edge = part.strip_prefix('│').filter(|_| left <= span.x);
                let title = left_edge.unwrap_or(&part);
                let right_edge = title
                    .strip_suffix('│')
                    .filter(|_| end == span.x + width(&span.text));
                if left_edge.is_some() {
                    append(kind.paint("│", false));
                }
                append(style_label(
                    right_edge.unwrap_or(title),
                    Some(kind),
                    true,
                    status,
                    running,
                ));
                if right_edge.is_some() {
                    append(kind.paint("│", false));
                }
                continue;
            }
            let styled = style_label(
                &part,
                span.node.map(|n| n.kind),
                span.anchor,
                status,
                running,
            );
            append(styled);
        }
        line.trim_end().into()
    }
    fn row(&mut self, x: usize, text: String, node: Option<&'a Node>) {
        self.w = self.w.max(x + width(&text));
        self.rows.push(vec![Span {
            x,
            text,
            node,
            anchor: node.is_some(),
            card: None,
        }])
    }
    fn label(n: &Node, closed: bool, interactive: bool) -> String {
        let marker = if closed {
            "[+] "
        } else if interactive && n.foldable() {
            "[-] "
        } else {
            ""
        };
        let title = n.live_title.as_deref().unwrap_or(&n.title);
        format!("{marker}{}{title}", n.badge)
    }
    fn tree_row(&mut self, links: String, text: String, node: Option<&'a Node>) {
        self.row(width(&links), text, node);
        if !links.is_empty() {
            self.rows.last_mut().unwrap().insert(
                0,
                Span {
                    text: links,
                    ..Span::default()
                },
            );
        }
    }
    fn tree(
        &mut self,
        n: &'a Node,
        prefix: &str,
        edge: &str,
        tail: &str,
        fold: Option<&HashSet<usize>>,
        compact: bool,
    ) {
        // Live trees start with groups open and leaf fields hidden.
        let toggled = fold.is_some_and(|set| set.contains(&n.id()));
        let closed = if compact {
            !n.step_id.is_empty() && n.foldable() && (n.group() == toggled)
        } else {
            toggled
        };
        let interactive = fold.is_some() && (!compact || !n.step_id.is_empty());
        self.tree_row(
            format!("{prefix}{edge}"),
            Self::label(n, closed, interactive),
            Some(n),
        );
        if closed {
            return;
        }
        let indent = format!("{prefix}{tail}");
        let count = n.children.len() + usize::from(n.handler.is_some());
        for d in n.details.iter().filter(|_| !compact || !n.group()) {
            for line in d.split('\n') {
                self.tree_row(
                    format!("{indent}{}  ", if count > 0 { "│" } else { " " }),
                    line.to_owned(),
                    None,
                )
            }
        }
        for (i, c) in n.children.iter().chain(n.handler.as_deref()).enumerate() {
            let last = i + 1 == count;
            self.tree(
                c,
                &indent,
                if last { "└─ " } else { "├─ " },
                if last { "   " } else { "│  " },
                fold,
                compact,
            )
        }
    }
    fn card(title: &str, details: &[String], node: Option<&'a Node>, kind: Kind) -> Self {
        let mut l = Self::empty();
        // Two cards and the navigation gutter fit an 80-column terminal.
        let mut lines = console::wrap_visible_words(title, 33);
        let mut previous = None;
        for detail in details {
            let key = detail.split_once(':').map_or("", |(key, _)| key);
            let section = match key {
                "reads" | "writes" | "input" | "task" | "command" | "purpose" | "not expanded" => {
                    key
                }
                _ => "settings",
            };
            if previous != Some(section) {
                lines.push(String::new());
            }
            previous = Some(section);
            let prefix = match key {
                "reads" | "input" => "↓ ",
                "writes" => "↑ ",
                _ => "",
            };
            let text = format!("{prefix}{detail}");
            for (i, line) in text
                .split('\n')
                .flat_map(|line| console::wrap_visible_words(line, 31))
                .enumerate()
            {
                lines.push(if i == 0 { line } else { format!("  {line}") });
            }
        }
        let w = lines.iter().map(|s| width(s)).max().unwrap_or(1) | 1;
        let bar = "─".repeat(w + 2);
        l.row(0, format!("╭{bar}╮"), None);
        for (i, s) in lines.iter().enumerate() {
            l.row(
                0,
                format!("│ {s}{} │", " ".repeat(w - width(s))),
                if i == 0 { node } else { None },
            )
        }
        l.row(0, format!("╰{bar}╯"), None);
        for span in l.rows.iter_mut().flatten() {
            span.card = Some(kind);
            span.node = node;
        }
        l
    }
    fn shift(&mut self, dx: usize) {
        if dx == 0 {
            return;
        }
        for s in self.rows.iter_mut().flatten() {
            s.x += dx;
        }
    }
    // Stack blocks on a common center line. Do not draw a flow edge after return/fail.
    fn below(&mut self, mut b: Self) {
        let w = self.w.max(b.w);
        self.shift((w - self.w) / 2);
        b.shift((w - b.w) / 2);
        self.w = w;
        self.row(w / 2, if self.continues { "▼" } else { "·" }.into(), None);
        self.returns |= self.continues && b.returns;
        self.continues &= b.continues;
        self.rows.extend(b.rows);
    }
    fn fork(mut blocks: Vec<Self>, parallel: bool) -> Self {
        let mut l = Self::empty();
        let mut starts = vec![];
        let mut exits = vec![];
        let h = blocks.iter().map(|b| b.rows.len()).max().unwrap_or(0);
        l.rows.resize_with(h + 2, Vec::new);
        let mut x = 0;
        for b in &mut blocks {
            l.returns |= b.returns;
            let mid = x + b.w / 2;
            starts.push(mid);
            b.shift(x);
            l.rows[1].push(Span {
                x: mid,
                text: "▼".into(),
                ..Span::default()
            });
            if b.continues {
                exits.push(mid);
                for row in &mut l.rows[b.rows.len() + 2..] {
                    row.push(Span {
                        x: mid,
                        text: "│".into(),
                        ..Span::default()
                    })
                }
            }
            for (dst, src) in l.rows[2..].iter_mut().zip(b.rows.drain(..)) {
                dst.extend(src)
            }
            x += b.w + 3;
        }
        l.w = x.saturating_sub(3);
        l.continues = if parallel {
            exits.len() == starts.len()
        } else {
            !exits.is_empty()
        };
        l.rows[0].push(Span {
            x: 0,
            text: bus(l.w, &starts, true),
            ..Span::default()
        });
        if l.continues {
            l.row(0, bus(l.w, &exits, false), None)
        }
        l
    }
    fn graph(n: &'a Node, fold: Option<&HashSet<usize>>) -> Self {
        let looping = n.kind == Kind::Loop;
        let compact;
        let details = if fold.is_some() {
            compact = n
                .details
                .iter()
                .map(|d| compact_field(d))
                .collect::<Vec<_>>();
            &compact
        } else {
            &n.details
        };
        let mut l = Self::card(
            &Self::label(n, false, fold.is_some()),
            details,
            Some(n),
            n.kind,
        );
        if matches!(n.kind, Kind::Parallel | Kind::Choice) {
            l.below(Self::fork(
                n.children.iter().map(|c| Self::graph(c, fold)).collect(),
                n.kind == Kind::Parallel,
            ));
        } else {
            for c in &n.children {
                l.below(Self::graph(c, fold))
            }
        }
        let failed_child = n.kind == Kind::Call && !l.continues && !l.returns;
        if n.kind == Kind::Call {
            // A child return exits only the child. Failure may enter the caller’s handler.
            l.continues |= l.returns || n.handler.is_some();
            l.returns = false;
        }
        if looping || n.kind == Kind::ForIn {
            let bar = "─".repeat(l.w / 2 + 6);
            l.shift(7);
            l.w += 14;
            l.rows.insert(
                0,
                vec![Span {
                    x: 0,
                    text: format!("╭{bar}┤"),
                    ..Span::default()
                }],
            );
            for (i, row) in l.rows[1..].iter_mut().enumerate() {
                row.insert(
                    0,
                    Span {
                        x: 0,
                        text: if i == 0 { "▲" } else { "│" }.into(),
                        ..Span::default()
                    },
                )
            }
            l.row(
                0,
                format!("╰─ repeat {}┤", "─".repeat((l.w / 2).saturating_sub(10))),
                None,
            );
        }
        // An empty collection bypasses even a terminal loop body.
        if n.kind == Kind::ForIn {
            l.continues = true;
        }
        if n.handler.is_some() || looping {
            let mut ok = Self::empty();
            ok.row(0, if looping { "true " } else { "ok " }.into(), None);
            let fallback = match &n.handler {
                Some(h) => Self::graph(h, fold),
                None => {
                    let mut b = Self::card("limit → fail", &[], None, Kind::Stop);
                    b.continues = false;
                    b
                }
            };
            if failed_child {
                l.below(fallback);
            } else {
                l.below(Self::fork(vec![ok, fallback], false));
            }
        }
        if matches!(n.kind, Kind::Stop | Kind::Return) {
            l.continues = false;
            l.returns = n.kind == Kind::Return;
        }
        if fold.is_some_and(|set| set.contains(&n.id())) {
            let mut card = Self::card(&Self::label(n, true, true), &[], Some(n), n.kind);
            card.continues = l.continues;
            card.returns = l.returns;
            return card;
        }
        l
    }
}
fn compact_field(field: &str) -> String {
    if !matches!(
        field.split_once(": "),
        Some(("task" | "command" | "purpose", _))
    ) {
        return field.to_string();
    }
    let mut wrapped = field
        .split('\n')
        .flat_map(|line| console::wrap_visible_words(line, 31));
    let mut lines: Vec<_> = wrapped.by_ref().take(3).collect();
    if wrapped.next().is_some() {
        lines[2].push('…');
        lines[2] = console::truncate_visible(&lines[2], 31, "…");
    }
    lines.join("\n")
}

#[test]
fn navigation_follows_source_order_even_across_parallel_columns() {
    let mut root = Node::new(Kind::Parallel, "parallel");
    let mut left = Node::new(Kind::Step, "seq");
    left.children.push(Node::new(Kind::Step, "first"));
    root.children.push(left);
    root.children.push(Node::new(Kind::Step, "second"));
    for graph in [true, false] {
        let layout = Layout::new(&root, graph, Some(&HashSet::new()));
        let names: Vec<_> = layout
            .ordered_positions(&root)
            .into_iter()
            .map(|(_, _, n)| n.title.as_str())
            .collect();
        assert_eq!(names, ["parallel", "seq", "first", "second"]);
    }
}

#[test]
fn tree_connectors_are_outside_the_node_and_clip_at_cell_boundaries() {
    let mut root = Node::new(Kind::Workflow, "workflow");
    let mut group = Node::new(Kind::Parallel, "parallel");
    let mut step = Node::new(Kind::Step, "build");
    step.badge = "✓ ".into();
    group.children = vec![step, Node::new(Kind::Step, "check")];
    root.children = vec![group, Node::new(Kind::Step, "end")];
    let step = &root.children[0].children[0];
    let folded = HashSet::new();
    for layout in [
        Layout::new(&root, false, Some(&folded)),
        Layout::compact(&root, &folded),
    ] {
        let positions = layout.positions();
        assert_eq!(positions.len(), 5);
        let (y, x, node) = positions[2];
        assert_eq!((y, x, node.id()), (2, 0, step.id()));
        assert_eq!(layout.bounds(y, node), (2, 3, 13));
        assert!(layout.clipped_right(y, 12));
        assert!(!layout.clipped_right(y, 13));
        assert_eq!(layout.line(y, 0, 80, None), "│  ├─ ✓ build");
        assert_eq!(layout.line(y, 4, 5, None), "─ ✓ b");
        assert_eq!(layout.line(y, 6, 7, None), "✓ build");
        let title = layout.rows[y].iter().find(|s| s.anchor).unwrap();
        assert_eq!(title.text, "✓ build");
        assert!(layout.rows[y].iter().all(|s| s.x >= 6 || s.node.is_none()));
    }
}

#[test]
fn only_interactive_graphs_shorten_multiline_tasks() {
    let mut node = Node::new(Kind::Step, "run writer");
    node.detail("task", "first\r\nsecond\nthird\nfourth\x1b[2J");
    assert_eq!(
        compact_field(&node.details[0]),
        "task: first\nsecond\nthird…"
    );
    for graph in [true, false] {
        let layout = Layout::new(&node, graph, None);
        let text = (0..layout.rows.len())
            .map(|y| layout.line(y, 0, 80, None))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("fourth") && !text.contains("[-]") && !text.contains('\x1b'));
    }
}

#[test]
fn fold_step_details_and_groups_in_both_views() {
    let mut group = Node::new(Kind::Workflow, "workflow");
    let mut step = Node::new(Kind::Step, "run writer");
    step.detail("task", "Draft");
    group.children.push(step);
    let step = &group.children[0];
    assert!(group.foldable() && step.foldable());
    for graph in [true, false] {
        let render = |folded: &HashSet<usize>| {
            let l = Layout::new(&group, graph, Some(folded));
            (0..l.rows.len())
                .map(|y| l.line(y, 0, 80, None))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut folded = HashSet::from([step.id()]);
        let short = render(&folded);
        assert!(short.contains("[+] run writer") && !short.contains("Draft"));
        folded.insert(group.id());
        assert!(!render(&folded).contains("writer"));
        folded.remove(&group.id());
        assert_eq!(render(&folded), short);
        folded.remove(&step.id());
        assert!(render(&folded).contains("Draft"));
    }
}

#[test]
fn graph_groups_inputs_and_separates_outputs_and_settings() {
    let mut node = Node::new(Kind::Step, "run writer");
    for (key, value) in [
        ("task", "Draft"),
        ("reads", "a"),
        ("reads", "b"),
        ("writes", "c"),
        ("retries", "2"),
    ] {
        node.detail(key, value);
    }
    let layout = Layout::new(&node, true, Some(&HashSet::new()));
    let rows: Vec<_> = layout
        .rows
        .iter()
        .skip(1)
        .take(layout.rows.len() - 2)
        .map(|row| row[0].text.trim_matches('│').trim())
        .collect();
    assert_eq!(
        rows,
        [
            "[-] run writer",
            "",
            "task: Draft",
            "",
            "↓ reads: a",
            "↓ reads: b",
            "",
            "↑ writes: c",
            "",
            "retries: 2"
        ]
    );
    assert_eq!(layout.positions().len(), 1);
}

#[test]
fn parallel_cards_have_one_target_each_and_a_local_selection_marker() {
    let mut group = Node::new(Kind::Parallel, "parallel");
    let mut left = Node::new(Kind::Step, "left");
    left.detail("task", "read");
    let right = Node::new(Kind::Step, "right");
    group.children = vec![left, right];
    let layout = Layout::new(&group, true, Some(&HashSet::new()));
    let positions = layout.positions();
    assert_eq!(positions.len(), 3);
    let (y, _, selected) = positions[2];
    let line = layout.line(y, 0, 80, Some(selected.id()));
    assert!(
        line.contains("│ [-] left") && line.contains("│▶right"),
        "{line}"
    );
    assert_eq!(line.replace('▶', " "), layout.line(y, 0, 80, None));
    let x = positions[2].1;
    assert_eq!(layout.line(y, x, 1, Some(selected.id())), "│");
    assert_eq!(layout.line(y, x + 1, 1, Some(selected.id())), "▶");
    assert_eq!(layout.line(y, x + 2, 5, Some(selected.id())), "right");
    let left = positions[1].2;
    for row in &layout.rows[y - 1..=y + 2] {
        assert_eq!(row[0].node.map(Node::id), Some(left.id()));
    }
}

fn style_label(
    part: &str,
    kind: Option<Kind>,
    anchor: bool,
    status: Option<char>,
    running: bool,
) -> String {
    match status {
        Some('✓') => console::green(part),
        Some('✗') => console::red(part),
        Some('■') => console::yellow(part),
        Some('○') => console::dim(part),
        _ if running => console::bold_cyan(part),
        _ => match kind {
            Some(kind) => kind.paint(part, anchor),
            None if part.chars().any(char::is_alphanumeric) => part.to_owned(),
            None => console::dim(part),
        },
    }
}

fn bus(w: usize, ports: &[usize], split: bool) -> String {
    let mid = w / 2;
    let first = ports[0].min(mid);
    let last = ports[ports.len() - 1].max(mid);
    (0..=last)
        .map(|x| {
            if x < first {
                return ' ';
            }
            let port = ports.binary_search(&x).is_ok();
            let up = if split { x == mid } else { port };
            let down = if split { port } else { x == mid };
            match (x > first, x < last, up, down) {
                (false, false, _, _) => '│',
                (false, true, true, true) => '├',
                (true, false, true, true) => '┤',
                (_, _, true, true) => '┼',
                (false, _, true, _) => '╰',
                (false, _, _, true) => '╭',
                (_, false, true, _) => '╯',
                (_, false, _, true) => '╮',
                (_, _, true, _) => '┴',
                (_, _, _, true) => '┬',
                _ => '─',
            }
        })
        .collect()
}
