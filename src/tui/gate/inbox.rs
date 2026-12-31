use super::Screen;
use crate::tui::console;
use crate::tui::terminal::{Key, Terminal};
use dfl::journal::GateRequest;

pub(crate) struct Item {
    pub id: String,
    pub workflow: String,
    pub request: GateRequest,
}

fn matches(items: &[Item], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            query.is_empty()
                || [
                    &item.workflow,
                    &item.request.name,
                    &item.id,
                    &item.request.instructions,
                ]
                .iter()
                .any(|value| value.to_lowercase().contains(&query))
        })
        .map(|(index, _)| index)
        .collect()
}

pub(crate) fn pick(tty: &mut Terminal, items: &[Item]) -> dfl::Result<Option<usize>> {
    let mut screen = Screen::open();
    let mut query = String::new();
    let mut searching = false;
    let mut selected = 0usize;
    let mut found = matches(items, "");
    loop {
        let key = screen.key(tty, |h, w| {
            render(items, &found, selected, searching.then_some(&query), h, w)
        })?;
        match if searching { key } else { key.shortcut() } {
            Key::Esc if searching => {
                searching = false;
                query.clear();
            }
            Key::Exit | Key::Esc => return Ok(None),
            Key::Enter if !found.is_empty() || items.is_empty() => {
                return Ok(found.get(selected).copied());
            }
            Key::Up => {
                selected = selected.saturating_sub(1);
                continue;
            }
            Key::Down => {
                selected = (selected + 1).min(found.len().saturating_sub(1));
                continue;
            }
            Key::Char(c) if searching && !c.is_control() => query.push(c),
            Key::Backspace if searching => {
                query.pop();
            }
            Key::Char('q') => return Ok(None),
            Key::Char('/') if !items.is_empty() => {
                searching = true;
                continue;
            }
            _ => continue,
        }
        found = matches(items, &query);
        selected = 0;
    }
}

fn render(
    items: &[Item],
    found: &[usize],
    selected: usize,
    query: Option<&str>,
    h: usize,
    w: usize,
) -> Vec<String> {
    if h == 0 || w == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let footer = h >= 3 || (h == 2 && query.is_some());
    let rules = h >= 8;
    let rule = console::dim(&"─".repeat(w));
    if h > 1 + usize::from(footer) {
        let count = if query.is_some() {
            format!("{}/{}", found.len(), items.len())
        } else {
            items.len().to_string()
        };
        lines.push(console::bold_cyan(&format!("Pending gates ({count})")));
    }
    if rules {
        lines.push(rule.clone());
    }
    let rows = h - lines.len() - usize::from(footer) - usize::from(rules);
    if found.is_empty() {
        lines.push(console::dim(if items.is_empty() {
            "No pending gates."
        } else {
            "No matching gates."
        }));
    } else {
        let stride = rows.min(3);
        let page = rows / stride;
        let first = selected
            .saturating_sub(page / 2)
            .min(found.len().saturating_sub(page));
        for (pos, &index) in found.iter().enumerate().skip(first).take(page) {
            let item = &items[index];
            let request = &item.request;
            let name = console::diagnostic_text(&request.name);
            let workflow = console::diagnostic_text(&item.workflow);
            let title = format!("{name}  ·  {workflow}");
            let mut line = if pos == selected {
                console::selected(&console::bold_cyan(&format!("❯ {title}")))
            } else {
                format!("  {}", console::bold(&title))
            };
            if stride == 1 {
                line.push_str(&format!("  ·  round {}", request.round));
            }
            lines.push(line);
            if stride >= 2 {
                lines.push(format!(
                    "  {}  {}",
                    console::yellow("waiting"),
                    console::dim(&format!(
                        "·  round {}  ·  {}",
                        request.round,
                        console::diagnostic_text(&item.id)
                    ))
                ));
            }
            if stride == 3 {
                let instruction = request
                    .instructions
                    .split("\n\nDocument contracts:\n")
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                lines.push(format!("  {}", console::diagnostic_text(&instruction)));
            }
        }
    }
    if footer {
        lines.resize(h - 1 - usize::from(rules), String::new());
        if rules {
            lines.push(rule);
        }
        lines.push(if let Some(query) = query {
            format!(
                "{} {}▏  {}",
                console::cyan("/"),
                console::diagnostic_text(query),
                console::dim("[Esc] clear")
            )
        } else if items.is_empty() {
            console::dim("[Enter]/[q]/[Esc] close")
        } else if w < 60 {
            let hints = if w < 40 {
                "[↑/↓]  [Enter] review  [/]  [q] quit"
            } else {
                "[↑/↓]  [Enter] review  [/] search  [q] quit"
            };
            console::dim(&console::shortcut_rows(hints, w, 1).join(""))
        } else {
            console::dim("[↑/↓] select  [Enter] review  [/] search  [q]/[Esc] close")
        });
    }
    lines
        .into_iter()
        .map(|line| console::truncate_visible(&line, w, "…"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(n: usize) -> Item {
        Item {
            id: format!("run-{n}"),
            workflow: "publish.dfl".into(),
            request: GateRequest {
                name: format!("review-{n}"),
                round: 2,
                instructions: "Check\n  the draft.".into(),
                addr: String::new(),
                request_id: String::new(),
                reads: vec![],
                writes: vec![],
                allow_revise: false,
                revision: String::new(),
                choices: None,
            },
        }
    }

    #[test]
    fn filtered_selection_keeps_source_index_and_request_details() {
        let items = [item(0), item(1)];
        let found = matches(&items, "RUN-1");
        assert_eq!(found, [1]);
        let text = render(&items, &found, 0, Some("RUN-1"), 12, 72).join("\n");
        for field in [
            "Pending gates (1/2)",
            "❯ review-1",
            "publish.dfl",
            "waiting",
            "round 2",
            "run-1",
            "Check the draft.",
            "RUN-1",
        ] {
            assert!(text.contains(field), "{text}");
        }
        assert!(!text.contains("review-0"));
    }

    #[test]
    fn viewport_follows_selection_and_fits_tiny_screens() {
        let items: Vec<_> = (0..10).map(item).collect();
        let found = matches(&items, "");
        for h in 0..15 {
            for w in [0, 1, 16, 60] {
                let lines = render(&items, &found, 9, Some("審査"), h, w);
                assert!(lines.len() <= h);
                assert!(lines.iter().all(|line| console::visible_width(line) <= w));
                if h > 0 && w >= 16 {
                    assert!(lines.iter().any(|line| line.contains("❯ review-9")));
                }
            }
        }
    }

    #[test]
    fn untrusted_fields_cannot_inject_terminal_controls() {
        let mut entry = item(0);
        entry.workflow = "foo\x1b]bar\x07".into();
        entry.request.name = "gate\r\nname".into();
        entry.id = "id\t\x08".into();
        entry.request.instructions = "\x1b[2J".into();
        for line in render(&[entry], &[0], 0, None, 10, 80) {
            assert!(!line.contains(['\n', '\r', '\t', '\x07', '\x08']));
            assert!(!line.contains("\x1b]") && !line.contains("\x1b[2J"));
        }
    }

    #[test]
    fn distinguishes_empty_inbox_from_empty_search() {
        assert!(render(&[], &[], 0, None, 6, 40)
            .join(" ")
            .contains("No pending gates."));
        assert!(render(&[item(0)], &[], 0, Some("xyz"), 6, 40)
            .join(" ")
            .contains("No matching gates."));
    }
}
