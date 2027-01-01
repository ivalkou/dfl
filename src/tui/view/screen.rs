use super::{console, io, io_error, HashSet, Key, Layout, Node, Result, Terminal, Write};

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = write!(io::stdout(), "\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}
fn draw(frame: &mut crate::tui::terminal::Frame, lines: &[String]) -> Result<()> {
    let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
    let lines: Vec<_> = lines
        .iter()
        .take(size.0)
        .map(|s| console::truncate_visible(s, size.1, "…"))
        .collect();
    frame
        .draw(&mut io::stdout().lock(), &lines, size)
        .map_err(io_error)
}
pub(super) fn details(node: &Node, w: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in console::wrap_visible_words(&node.title, w) {
        lines.push(node.kind.paint(&line, true));
    }
    for detail in node.details.iter().chain(&node.expanded) {
        lines.push(String::new());
        for (i, line) in detail
            .split('\n')
            .flat_map(|part| console::wrap_visible_words(part, w))
            .enumerate()
        {
            if i == 0 {
                if let Some((key, value)) = line.split_once(':') {
                    lines.push(format!(
                        "{}{}",
                        node.kind.paint(&format!("{key}:"), true),
                        value
                    ));
                    continue;
                }
            }
            lines.push(line);
        }
    }
    use super::Kind;
    if !node.children.is_empty() {
        let heading = match node.kind {
            Kind::Choice => "Alternatives",
            Kind::Parallel => "Parallel branches",
            Kind::Loop => "Loop body and condition",
            Kind::ForIn => "Steps per item",
            Kind::Call => "Child workflow",
            _ => "Steps",
        };
        lines.push(String::new());
        lines.push(console::bold(heading));
        for child in &node.children {
            let (label, step) = if node.kind == Kind::Choice && !child.children.is_empty() {
                (format!("{}: ", child.title), &child.children[0])
            } else {
                ("• ".into(), child)
            };
            for line in console::wrap_visible_words(&format!("{label}{}", step.title), w) {
                lines.push(step.kind.paint(&line, true));
            }
        }
    }
    if let Some(handler) = &node.handler {
        lines.push(String::new());
        lines.push(handler.kind.paint(&handler.title, true));
        for step in &handler.children {
            for line in console::wrap_visible_words(&step.title, w) {
                lines.push(step.kind.paint(&line, true));
            }
        }
    }
    lines
}
fn view_labels(graph: bool) -> (&'static str, &'static str) {
    if graph {
        ("Graph", "[v] Tree")
    } else {
        ("Tree", "[v] Graph")
    }
}
fn shortcuts(tab: &str, action: &str, detail: bool, rows: usize, cols: usize) -> Vec<String> {
    let hints = if detail {
        format!("[Esc] back  {tab}  [↑/↓] scroll  [Enter] back")
    } else {
        format!("[Esc] quit  {tab}  {action}[Enter] details  [↑/↓] step  [←/→] pan  [j]/[k] scroll")
    };
    console::shortcut_rows(&hints, cols, rows.saturating_sub(2).min(3))
}
#[test]
fn preview_preserves_bindings_in_both_modes() {
    for cols in 25..=110 {
        for detail in [false, true] {
            let hints = shortcuts("[v] Graph", "[Space] unfold  ", detail, 12, cols);
            assert!(hints.len() <= 3 && hints.iter().all(|s| console::visible_width(s) <= cols));
            let text = hints.join(" ");
            for key in ["[Esc]", "[v]", "[↑/↓]", "[Enter]"] {
                assert!(text.contains(key), "{cols}: {text}");
            }
            if !detail {
                for key in ["[Space]", "[←/→]", "[j]/[k]"] {
                    assert!(text.contains(key), "{cols}: {text}");
                }
            }
        }
    }
}
#[test]
fn toggle_names_the_destination() {
    assert_eq!(view_labels(true), ("Graph", "[v] Tree"));
    assert_eq!(view_labels(false), ("Tree", "[v] Graph"));
}
pub(super) fn browse(tty: &mut Terminal, root: &Node) -> Result<()> {
    let mut graph = true;
    let _screen = Screen;
    let mut frame = crate::tui::terminal::Frame::default();
    write!(io::stdout(), "\x1b[?1049h\x1b[?25l").map_err(io_error)?;
    let mut folded = HashSet::new();
    let mut selected = root.id();
    loop {
        let layout = Layout::new(root, graph, Some(&folded));
        let positions = layout.ordered_positions(root);
        let mut i = positions
            .iter()
            .position(|p| p.2.id() == selected)
            .unwrap_or(0);
        let mut pan = None;
        let mut follow = true;
        let mut detail = false;
        let mut offset = 0usize;
        loop {
            let (rows, cols) = console::terminal_size_for_fd(1).unwrap_or((24, 80));
            let w = cols.saturating_sub(2).max(1);
            let (y, x, node) = positions[i];
            selected = node.id();
            let (view, tab) = view_labels(graph);
            let action = if folded.contains(&selected) {
                "[Space] unfold  "
            } else if node.foldable() {
                "[Space] fold  "
            } else {
                ""
            };
            let hints = shortcuts(tab, action, detail, rows, cols);
            let h = rows.saturating_sub(1 + hints.len()).max(1);
            let mode = if detail { "Details" } else { view };
            let mut lines = vec![node.kind.paint(
                &format!("{mode}  {}/{}   {}", i + 1, positions.len(), node.title),
                true,
            )];
            if detail {
                let content = details(node, w);
                offset = offset.min(content.len().saturating_sub(h));
                lines.extend(content.into_iter().skip(offset).take(h));
            } else {
                let viewport = pan.get_or_insert_with(|| {
                    (
                        y.saturating_sub(h / 3)
                            .min(layout.rows.len().saturating_sub(h)),
                        x.saturating_sub(w.saturating_sub(48) / 2)
                            .min(layout.w.saturating_sub(w)),
                    )
                });
                if follow {
                    let (start, end, right) = layout.bounds(y, node);
                    viewport.0 = viewport
                        .0
                        .min(start)
                        .max(end.min(start + h).saturating_sub(h));
                    viewport.1 = viewport.1.min(x).max(right.min(x + w).saturating_sub(w));
                    follow = false;
                }
                let (top, left) = *viewport;
                let mut edges = String::new();
                for (visible, arrow) in [
                    (left > 0, '◀'),
                    (top > 0, '▲'),
                    (top + h < layout.rows.len(), '▼'),
                    (left + w < layout.w, '▶'),
                ] {
                    if visible {
                        edges.push(arrow)
                    }
                }
                if !edges.is_empty() {
                    lines[0] = format!("{} {}", console::bold_yellow(&edges), lines[0]);
                }
                for r in top..(top + h).min(layout.rows.len()) {
                    let marker = if r == y && !graph { "▶ " } else { "  " };
                    let cut = !graph && layout.clipped_right(r, left + w);
                    let content = layout.line(r, left, w - usize::from(cut), Some(selected));
                    lines.push(format!("{marker}{content}{}", if cut { "…" } else { "" }));
                }
            }
            lines.resize(h + 1, String::new());
            lines.extend(hints);
            draw(&mut frame, &lines)?;
            match tty.view_key((rows, cols))?.shortcut() {
                Key::Other => {
                    pan = None;
                    follow = true;
                }
                Key::Exit | Key::Char('q') => return Ok(()),
                Key::Esc if !detail => return Ok(()),
                Key::Esc | Key::Enter => {
                    detail = !detail;
                    offset = 0
                }
                Key::Up if detail => offset = offset.saturating_sub(1),
                Key::Down if detail => offset += 1,
                Key::Char('v') => {
                    graph = !graph;
                    break;
                }
                _ if detail => {}
                Key::Char(' ') if node.foldable() => {
                    if !folded.remove(&selected) {
                        folded.insert(selected);
                    }
                    break;
                }
                Key::Up => {
                    i = i.saturating_sub(1);
                    follow = true
                }
                Key::Down => {
                    i = (i + 1).min(positions.len() - 1);
                    follow = true
                }
                key => {
                    let (top, left) = pan.as_mut().unwrap();
                    match key {
                        Key::Left => *left = left.saturating_sub(8),
                        Key::Right => *left = (*left + 8).min(layout.w.saturating_sub(w)),
                        Key::Char('j') => {
                            *top = (*top + 1).min(layout.rows.len().saturating_sub(h))
                        }
                        Key::Char('k') => *top = top.saturating_sub(1),
                        _ => {}
                    }
                }
            }
        }
    }
}
#[test]
fn group_details_show_steps_and_failure_handler() {
    use super::Kind::*;
    let mut n = Node::new(Step, "seq");
    n.children.push(Node::new(Shell, "shell build"));
    n.handler = Some(Box::new(Node::new(Handler, "on-fail")));
    let lines = details(&n, 80);
    assert!(lines[3].contains("shell build"));
    assert!(lines[5].contains("on-fail"));
}
