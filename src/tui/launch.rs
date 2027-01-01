//! Full-screen workflow selection on stderr. Parameter input stays line-based.
use crate::tui::console;
use crate::tui::terminal::{Key, Terminal};
use crate::tui::workflow_picker::escape_info_value;
use dfl::error::{Error, Result};
use dfl::workflows::WorkflowCandidate;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

fn clean(value: &str) -> String {
    escape_info_value(value).replace(char::is_control, "�")
}

struct Entry {
    index: usize,
    name: String,
    description: String,
    source: String,
    params: String,
    search: String,
}

impl Entry {
    fn named_match(index: usize, scope: &str, path: &Path) -> Self {
        let source = clean(&path.to_string_lossy());
        Self {
            index,
            name: scope.into(),
            description: source.clone(),
            search: format!("{scope}\n{source}").to_lowercase(),
            source,
            params: String::new(),
        }
    }

    fn new(index: usize, item: &WorkflowCandidate, local: &Path) -> Self {
        let scope = if item.path.parent() == Some(local) {
            "local"
        } else {
            "global"
        };
        let file = item.path.file_name().unwrap_or_default().to_string_lossy();
        let name = clean(&item.name);
        let description = clean(&item.description);
        let mut source = format!("{scope} · {}", clean(&file));
        if let Some(author) = &item.program.author {
            source.push_str(&format!(" · {}", clean(author)));
        }
        let params = item
            .program
            .params
            .iter()
            .flatten()
            .map(|p| {
                let suffix = if p.default.is_some() { "?" } else { "" };
                format!("{}{suffix}", clean(&p.name))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let search = format!("{name}\n{description}\n{source}\n{params}").to_lowercase();
        Self {
            index,
            name,
            description,
            source,
            params,
            search,
        }
    }
}

fn render(
    title: &str,
    found: &[&Entry],
    selected: usize,
    query: Option<&str>,
    rows: usize,
    cols: usize,
) -> String {
    let mut lines = Vec::new();
    let position = if found.is_empty() { 0 } else { selected + 1 };
    if rows >= 3 {
        lines.push(console::stderr_bold(&format!(
            "{title}   {position}/{}",
            found.len()
        )));
    }
    let width = cols.saturating_sub(1).max(1);
    let footer = match query {
        Some(q) => vec![format!("/ {q}▏")],
        None => {
            let full = "[↑/↓] select  [/] search  [Enter] choose  [Esc] cancel";
            let compact = "[↑/↓]  [/] find  [Enter] choose  [Esc] quit";
            let hints = if width >= console::visible_width(full) {
                full
            } else {
                compact
            };
            console::shortcut_rows(hints, width, if rows >= 4 { 2 } else { 1 })
        }
    };
    let space = rows.saturating_sub(lines.len() + footer.len()).max(1);
    if let Some(current) = found.get(selected) {
        let mut details = Vec::new();
        if space >= 4 {
            details.push(console::stderr_bold(&format!("  {}", current.name)));
        }
        if space >= 5 {
            let mut description =
                console::wrap_visible_words(&format!("  {}", current.description), width);
            let limit = (space / 4).min(3);
            if description.len() > limit {
                description.truncate(limit);
                description[limit - 1].push('…');
            }
            details.extend(description);
        }
        if space >= 7 && !current.params.is_empty() {
            details.push(format!("  Parameters: {}", current.params));
        }
        let page = space - details.len();
        let first = selected
            .saturating_sub(page / 2)
            .min(found.len().saturating_sub(page));
        for (i, item) in found.iter().enumerate().skip(first).take(page) {
            let label = if i == selected {
                console::stderr_bold_cyan(&format!("❯ {}", item.name))
            } else {
                format!("  {}", item.name)
            };
            lines.push(format!("{label}   {}", console::stderr_dim(&item.source)));
        }
        if lines.len() + details.len() + footer.len() < rows {
            lines.push(String::new());
        }
        lines.extend(details);
        if lines.len() + footer.len() < rows {
            lines.push(String::new());
        }
    } else {
        lines.push("No matching workflows.".into());
    }
    if rows > 1 {
        lines.extend(footer);
    }
    lines
        .iter()
        .map(|line| console::truncate_visible(line, width, "…"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Choose between explicit name matches (project first, user second), even if
/// hidden. Only the caller loads the chosen workflow and handles parameters.
pub fn pick_matches(paths: &[PathBuf]) -> Result<Option<usize>> {
    let [project, user] = paths else {
        return Err(Error::runtime(
            "expected project and user workflow paths",
            None,
        ));
    };
    let entries = [
        Entry::named_match(0, "project", project),
        Entry::named_match(1, "user", user),
    ];
    let stdin = io::stdin();
    let stderr = io::stderr();
    if !stdin.is_terminal() || !stderr.is_terminal() {
        return Err(Error::runtime(
            format!(
                "ambiguous workflow name: {} and {}; select one with --scope project or --scope user",
                entries[0].source, entries[1].source
            ),
            None,
        ));
    }
    let mut writer = stderr.lock();
    if let Some(mut terminal) = Terminal::open_keys()? {
        let choice = pick_entries("Run workflow", &entries, || terminal.key(), &mut writer)?;
        if dfl::cancel::stopping() {
            return Err(Error::interrupted("workflow selection interrupted"));
        }
        Ok(choice)
    } else {
        for entry in &entries {
            writeln!(
                writer,
                "  {}  {}  {}",
                entry.index + 1,
                entry.name,
                entry.source
            )
            .map_err(|err| Error::runtime(format!("failed to write prompt: {err}"), None))?;
        }
        super::workflow_picker::select_number(
            entries.len(),
            &mut stdin.lock(),
            &mut writer,
            console::stderr_colors_enabled(),
        )
    }
}

pub fn pick(
    items: &[WorkflowCandidate],
    local: &Path,
    key: impl FnMut() -> Result<Key>,
    writer: &mut impl Write,
) -> Result<Option<usize>> {
    pick_for("Run workflow", items, local, key, writer)
}

pub fn pick_for(
    title: &str,
    items: &[WorkflowCandidate],
    local: &Path,
    key: impl FnMut() -> Result<Key>,
    writer: &mut impl Write,
) -> Result<Option<usize>> {
    let entries: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, item)| Entry::new(i, item, local))
        .collect();
    pick_entries(title, &entries, key, writer)
}

fn pick_entries(
    title: &str,
    entries: &[Entry],
    mut key: impl FnMut() -> Result<Key>,
    writer: &mut impl Write,
) -> Result<Option<usize>> {
    let mut query = None::<String>;
    let mut selected = 0usize;
    struct Screen<'a>(&'a mut dyn Write);
    impl Drop for Screen<'_> {
        fn drop(&mut self) {
            let _ = self.0.write_all(b"\x1b[?25h\x1b[?1049l");
            let _ = self.0.flush();
        }
    }
    let screen = Screen(writer);
    let mut display = crate::tui::terminal::Frame::default();
    let output_error = |e| Error::runtime(format!("failed to draw workflow picker: {e}"), None);
    screen
        .0
        .write_all(b"\x1b[?1049h\x1b[?25l")
        .map_err(output_error)?;
    loop {
        let needle = clean(query.as_deref().unwrap_or_default()).to_lowercase();
        let found: Vec<_> = entries
            .iter()
            .filter(|e| e.search.contains(&needle))
            .collect();
        selected = selected.min(found.len().saturating_sub(1));
        let (rows, cols) = console::terminal_size_for_fd(2).unwrap_or((24, 80));
        let frame = render(title, &found, selected, query.as_deref(), rows, cols);
        display
            .draw(
                screen.0,
                &frame.split('\n').map(str::to_owned).collect::<Vec<_>>(),
                (rows, cols),
            )
            .map_err(output_error)?;
        let key = key()?;
        match if query.is_none() { key.shortcut() } else { key } {
            Key::Exit if dfl::cancel::stopping() => {
                return Err(Error::interrupted("workflow selection interrupted"))
            }
            Key::Exit => return Ok(None),
            Key::Esc if query.take().is_some() => selected = 0,
            Key::Esc => return Ok(None),
            Key::Char('q') if query.is_none() => return Ok(None),
            Key::Up => selected = selected.saturating_sub(1),
            Key::Down => selected += 1,
            Key::Enter => {
                if let Some(item) = found.get(selected) {
                    return Ok(Some(item.index));
                }
            }
            Key::Char('/') if query.is_none() => query = Some(String::new()),
            Key::Char(c) if !c.is_control() => {
                if let Some(q) = &mut query {
                    q.push(c);
                    selected = 0;
                }
            }
            Key::Backspace => {
                if let Some(q) = &mut query {
                    q.pop();
                    selected = 0;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> WorkflowCandidate {
        WorkflowCandidate {
            name: name.into(),
            description: "A long description with a hidden keyword".into(),
            path: Path::new("local").join(format!("{name}.dfl")),
            source_fingerprint: String::new(),
            program: dfl::check_source(
                r#"(dfl 1 :params ((task) (mode :default "private"))) (return)"#,
            )
            .unwrap(),
        }
    }

    #[test]
    fn named_matches_show_both_scopes_and_keep_path_order() {
        let entries = [
            Entry::named_match(0, "project", Path::new("/repo/hidden.dfl")),
            Entry::named_match(1, "user", Path::new("/home/hidden.dfl")),
        ];
        let mut output = Vec::new();
        let mut keys = [Key::Down, Key::Enter].into_iter();
        let choice = pick_entries(
            "Run workflow",
            &entries,
            || Ok(keys.next().unwrap()),
            &mut output,
        )
        .unwrap();
        assert_eq!(choice, Some(1));
        let screen = String::from_utf8(output).unwrap();
        assert!(screen.contains("project") && screen.contains("user"));
        assert!(screen.contains("/repo/hidden.dfl") && screen.contains("/home/hidden.dfl"));
    }

    #[test]
    fn filter_preserves_original_index_and_ignores_enter_on_no_match() {
        let mut keys = [
            Key::Down,
            Key::Char('/'),
            Key::Char('Я'),
            Key::Char('z'),
            Key::Enter,
            Key::Backspace,
            Key::Enter,
        ]
        .into_iter();
        let mut output = Vec::new();
        let result = pick(
            &[item("a"), item("b"), item("я")],
            Path::new("local"),
            || Ok(keys.next().unwrap()),
            &mut output,
        )
        .unwrap();
        assert_eq!(result, Some(2));
        let screen = String::from_utf8(output).unwrap();
        assert!(screen.contains("No matching workflows."));
        assert!(screen.ends_with("\x1b[?1049l"));
    }

    #[test]
    fn eof_cancels_and_search_matches_literal_quotes() {
        let list = [item("a"), item("say \"hello\"")];
        let local = Path::new("local");
        let mut keys = "/say \"hello\"".chars().map(Key::Char).chain([Key::Enter]);
        assert_eq!(
            pick(&list, local, || Ok(keys.next().unwrap()), &mut Vec::new()).unwrap(),
            Some(1)
        );
        assert_eq!(
            pick(&list, local, || Ok(Key::Exit), &mut Vec::new()).unwrap(),
            None
        );
    }

    #[test]
    fn russian_search_keeps_shortcut_letters_literal() {
        let literal = "йЙкКаОлёЁ.,/Q?";
        for search in "/?.,ёЁ".chars() {
            let mut keys = std::iter::once(search)
                .chain(literal.chars())
                .map(Key::Char)
                .chain([Key::Enter]);
            let result = pick(
                &[item("qrfjk"), item(literal)],
                Path::new("local"),
                || Ok(keys.next().unwrap()),
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(result, Some(1));
        }
    }

    #[test]
    fn escape_clears_search_before_cancelling() {
        let mut keys = [Key::Char('/'), Key::Char('q'), Key::Esc, Key::Esc].into_iter();
        assert_eq!(
            pick(
                &[item("a")],
                Path::new("local"),
                || Ok(keys.next().unwrap()),
                &mut Vec::new()
            )
            .unwrap(),
            None
        );
        assert!(keys.next().is_none());
    }

    #[test]
    fn preview_fits_and_never_renders_control_sequences_or_defaults() {
        let a = Entry::new(0, &item("a"), Path::new("local"));
        let b = Entry::new(1, &item("b\x1b]bad"), Path::new("local"));
        let list = [&a, &a, &a, &a, &b];
        let full = render("Run workflow", &list, 4, None, 18, 80);
        assert!(full.contains("Parameters: task, mode?"));
        assert!(full.contains("[↑/↓] select  [/] search  [Enter] choose  [Esc] cancel"));
        for cols in 18..=55 {
            let frame = render("Run workflow", &list, 4, None, 8, cols);
            for key in ["[↑/↓]", "[/]", "[Enter]", "[Esc]"] {
                assert!(frame.contains(key), "{cols}: {frame}");
            }
            assert!(
                !frame.lines().last().unwrap().contains('…'),
                "{cols}: {frame}"
            );
        }
        assert!(!full.contains("private"));
        assert!(!full.contains("\x1b]bad"));
        for rows in 1..16 {
            let frame = render("Run workflow", &list, 4, None, rows, 18);
            assert!(frame.lines().count() <= rows);
            assert!(frame.contains("❯ b"));
        }
    }
}
