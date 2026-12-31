//! Foreground review of durable requests between interpreter invocations.
mod choices;
mod inbox;
mod review;
pub(crate) use inbox::{pick, Item};

use super::artifacts::Artifacts;
use super::terminal::{edit_line, input_line, Frame, Terminal};
use super::{console, Key};
use dfl::error::{Error, Result};
use dfl::journal::{GateDecision, GateRequest, Journal};
use dfl::report::OutputFormat;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

// locate_run_dir returns a canonical path. Only direct runs may follow
// links inside the program workspace, which can be narrower than the base.
pub(crate) fn matches_run_dir(journal: &Journal, run: &Path) -> bool {
    let meta = journal.meta();
    let expected = meta.program_workspace.join(".dfl/runs").join(&meta.run_id);
    if journal.isolated() {
        return expected == run;
    }
    run.starts_with(&meta.program_workspace) && expected.canonicalize().is_ok_and(|dir| dir == run)
}

// A path in the saved request may have been replaced while the run was stopped.
fn check_path(path: &Path, workspace: &Path, artifacts: &Path) -> bool {
    if !(path.starts_with(workspace) || path.starts_with(artifacts)) {
        return false;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.is_file() && path.canonicalize().is_ok_and(|p| p == path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => path
            .parent()
            .is_some_and(|parent| parent.canonicalize().is_ok_and(|p| p == parent)),
        _ => false,
    }
}

// Use the same alternate screen, incremental updates and resize events as the dashboard.
struct Screen(Frame);

impl Screen {
    fn open() -> Self {
        let _ = write!(io::stdout(), "\x1b[?1049h\x1b[?25l");
        Self(Frame::default())
    }

    fn key(
        &mut self,
        tty: &mut Terminal,
        render: impl FnOnce(usize, usize) -> Vec<String>,
    ) -> Result<Key> {
        let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
        let lines = render(size.0, size.1.saturating_sub(1).max(1));
        self.0
            .draw(&mut io::stdout().lock(), &lines, size)
            .map_err(|e| Error::runtime(format!("gate display: {e}"), None))?;
        tty.view_key(size)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = write!(io::stdout(), "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}

fn writable_artifact(browser: &Artifacts, root: &Path, writes: &[String]) -> Option<PathBuf> {
    browser
        .selected_file(root)
        .filter(|path| writes.iter().any(|file| Path::new(file) == path))
}

fn artifact_lines(
    browser: &mut Artifacts,
    root: &Path,
    writes: &[String],
    h: usize,
    w: usize,
) -> Vec<String> {
    let hints = console::shortcut_rows(
        "[Esc] back  [4] return to gate",
        w,
        h.saturating_sub(2).min(2),
    );
    let body = browser.lines(root, w, h.saturating_sub(1 + hints.len()));
    let mode = if writable_artifact(browser, root, writes).is_some() {
        console::cyan("[e] Edit")
    } else {
        console::yellow("Read only")
    };
    let mut lines = vec![format!(
        " {}  ·  {mode}",
        console::bold_cyan("[4] Artifacts")
    )];
    lines.extend(body);
    lines.resize(h.saturating_sub(hints.len()), String::new());
    lines.extend(hints.iter().map(|line| console::dim(line)));
    for line in &mut lines {
        *line = console::truncate_visible(line, w, "…");
    }
    lines
}

#[test]
fn artifact_review_has_no_decision_or_publication_actions() {
    let mut browser = Artifacts::default();
    let root = std::env::temp_dir().join(format!("dfl-gate-artifacts-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("note.txt"), "review text").unwrap();
    let lines = artifact_lines(&mut browser, &root, &[], 10, 79).join("\n");
    assert!(lines.contains("[4] Artifacts") && lines.contains("Read only"));
    assert!(lines.contains("note.txt") && lines.contains("return to gate"));
    for key in ['a', 'r', 'c', 'e', 'f', 'p'] {
        assert!(!browser.key(Key::Char(key)));
    }
    for action in ["Approve", "Reject", "Edit", "Apply", "Request changes"] {
        assert!(!lines.contains(action));
    }
    for (h, w) in [(0, 1), (1, 1), (5, 24)] {
        let lines = artifact_lines(&mut browser, &root, &[], h, w);
        assert!(lines.len() <= h && lines.iter().all(|l| console::visible_width(l) <= w));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn artifact_edit_requires_the_selected_file_in_gate_writes() {
    let mut browser = Artifacts::default();
    let root = std::env::temp_dir().join(format!("dfl-gate-edit-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let path = root.join("draft.txt");
    fs::write(&path, "draft").unwrap();
    fs::write(root.join("notes.txt"), "notes").unwrap();
    let writes = [path.display().to_string()];
    let lines = artifact_lines(&mut browser, &root, &writes, 10, 79).join("\n");
    assert!(lines.contains("[e] Edit") && !lines.contains("Read only"));
    assert_eq!(writable_artifact(&browser, &root, &writes), Some(path));
    browser.key(Key::Down);
    let lines = artifact_lines(&mut browser, &root, &writes, 10, 79).join("\n");
    assert!(lines.contains("Read only") && !lines.contains("[e] Edit"));
    assert_eq!(writable_artifact(&browser, &root, &writes), None);
    fs::remove_dir_all(root).unwrap();
}

fn preview(path: &Path) -> String {
    const LIMIT: usize = 64 * 1024;
    let mut bytes = Vec::new();
    let Ok(file) = fs::File::open(path) else {
        return "No preview available. The file may not exist yet.".into();
    };
    if file
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.contains(&0)
    {
        return "Preview unavailable. Inspect the original file before approval.".into();
    }
    if bytes.len() > LIMIT {
        return format!(
            "Preview truncated. Inspect the full file before approval.\n\n{}",
            String::from_utf8_lossy(&bytes[..LIMIT])
        );
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(super) fn edit(path: &Path) -> Result<()> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "vi".to_owned());
    let tokens = dfl::adapters::pi::parse_command_line(&editor)
        .map_err(|_| Error::runtime("invalid editor command in VISUAL or EDITOR", None))?;
    let status = Command::new(&tokens[0])
        .args(&tokens[1..])
        .arg(path)
        .status()
        .map_err(|e| Error::runtime(format!("cannot open editor: {e}"), None))?;
    if !status.success() {
        return Err(Error::runtime(format!("editor exited with {status}"), None));
    }
    Ok(())
}

// Refresh replaces the durable request, not the terminal session. Keep the
// previous frame for incremental redraw and restore the viewport after edits.
#[derive(Default)]
pub(crate) struct Refresh {
    screen: Option<(Screen, console::RunTitleGuard)>,
    index: usize,
    top: usize,
    details: bool,
}

pub(crate) fn review(
    terminal: &mut Option<Terminal>,
    refresh: &mut Refresh,
    run: &Path,
    journal: &Journal,
    request: &GateRequest,
    program: &dfl::ast::Program,
    notice: String,
) -> Result<Option<GateDecision>> {
    let id = &journal.meta().run_id;
    if !matches_run_dir(journal, run)
        || journal.isolated() != dfl::isolation::isolated(run)
        || (journal.isolated() && dfl::isolation::publication_status(run) != "pending")
    {
        return Err(Error::runtime("run is not available for review", None));
    }
    let workspace = if journal.isolated() {
        run.join("workspace")
    } else {
        journal.meta().program_workspace.clone()
    };
    let artifacts = run.join("artifacts");
    let workflow = journal
        .meta()
        .root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let policy = match (journal.isolated(), journal.auto_apply()) {
        (false, _) => "Direct workspace  ·  Rejection does not undo edits",
        (true, false) => "Isolated  ·  Manual publication  ·  Edits stay private until applied",
        (true, true) => "Isolated  ·  Auto-apply on  ·  Publishes after workflow success",
    };
    let mut view = review::Review::new(request, &workflow, id, policy);
    view.select(refresh.index as isize, &workspace, &artifacts);
    view.top = refresh.top;
    view.details = refresh.details;
    view.notice = notice;
    let (mut screen, title) = refresh.screen.take().unwrap_or_else(|| {
        (
            Screen::open(),
            console::begin_run_title(console::title_enabled(true), "DFL · Review"),
        )
    });
    *refresh = Refresh::default();
    let mut fresh = true;
    let mut answer = None;
    let (action, comment) = loop {
        let Some(tty) = terminal.as_mut() else {
            return Ok(None);
        };
        if fresh && !tty.fresh_prompt()? {
            return Ok(None);
        }
        fresh = false;
        let key = screen.key(tty, |h, w| view.lines(h, w))?;
        if key == Key::Exit {
            return Ok(None);
        }
        if let Some(action) = view.action {
            match key {
                Key::Esc => {
                    view.action = None;
                    view.comment.clear();
                    view.cursor = 0;
                    view.notice.clear();
                    fresh = true;
                }
                Key::Enter if action == "revise" && view.comment.trim().is_empty() => {
                    view.notice = "A review comment is required.".into();
                }
                Key::Enter => {
                    break (
                        action,
                        (!view.comment.trim().is_empty()).then_some(view.comment),
                    )
                }
                _ => edit_line(&mut view.comment, &mut view.cursor, &key),
            }
            continue;
        }
        if let Some(choices) = view.choices.as_mut().filter(|choices| choices.editing()) {
            choices.edit(key, &mut view.notice);
            fresh = !choices.editing();
            continue;
        }
        let key = key.shortcut();
        if let Some(choices) = &mut view.choices {
            match key {
                Key::Up | Key::Down => {
                    choices.navigate(key == Key::Down);
                    view.notice.clear();
                    continue;
                }
                Key::Char(' ') => {
                    choices.toggle();
                    view.notice.clear();
                    continue;
                }
                Key::Enter => {
                    answer = choices.confirm(&mut view.notice);
                    if answer.is_some() {
                        break ("approve", None);
                    }
                    continue;
                }
                Key::Char('k') => view.top = view.top.saturating_sub(1),
                Key::Char('j') => view.top += 1,
                _ => {}
            }
        }
        match key {
            Key::Esc | Key::Char('q') => return Ok(None),
            Key::Up => view.top = view.top.saturating_sub(1),
            Key::Down => view.top += 1,
            Key::Left | Key::BackTab => view.select(-1, &workspace, &artifacts),
            Key::Right | Key::Char('\t') => view.select(1, &workspace, &artifacts),
            Key::Char('3') => {
                let pane = super::view::Live::new(
                    program,
                    &journal.meta().base_workspace,
                    &journal.meta().root,
                );
                super::dashboard::review_changes(tty, &mut screen.0, run, &pane, policy)?;
                fresh = true;
            }
            Key::Char('d') => view.toggle_details(),
            Key::Char('a') if view.choices.is_none() => break ("approve", None),
            Key::Char('f') => {
                refresh.screen = Some((screen, title));
                break ("refresh", None);
            }
            Key::Char('c') if request.allow_revise => view.action = Some("revise"),
            Key::Char('r') => view.action = Some("reject"),
            Key::Char(which @ ('4' | 'e')) => {
                let path = if which == '4' {
                    // Drain queued keys before accepting a decision on return.
                    fresh = true;
                    let mut browser = Artifacts::default();
                    loop {
                        let key = screen.key(tty, |h, w| {
                            artifact_lines(&mut browser, &artifacts, &request.writes, h, w)
                        })?;
                        match key.shortcut() {
                            Key::Exit => return Ok(None),
                            Key::Char('4' | 'q') => break None,
                            Key::Char('e') => {
                                if let Some(path) =
                                    writable_artifact(&browser, &artifacts, &request.writes)
                                {
                                    break Some(path);
                                }
                            }
                            key => {
                                if browser.key(key) {
                                    break None;
                                }
                            }
                        }
                    }
                } else {
                    view.writable().map(PathBuf::from)
                };
                let Some(path) = path else { continue };
                // Release the screen for the editor but prevent approval mid-edit.
                let (_lock, current) = journal.lock_for_edit()?;
                if !current
                    .pending_gate()
                    .is_some_and(|r| r.request_id == request.request_id)
                    || (journal.isolated() && dfl::isolation::publication_status(run) != "pending")
                {
                    return Err(Error::runtime(
                        "gate is no longer available for editing",
                        None,
                    ));
                }
                current.verify_sources()?;
                if !check_path(&path, &workspace, &artifacts) {
                    view.notice =
                        "Cannot open this file. Check its location and refresh the request.".into();
                    continue;
                }
                drop(screen);
                let stats = terminal
                    .take()
                    .map(|mut tty| std::mem::take(&mut tty.stats));
                let result = edit(&path);
                *terminal = Terminal::open(OutputFormat::Text)?;
                if let (Some(tty), Some(stats)) = (terminal.as_mut(), stats) {
                    tty.stats = stats;
                }
                if let Err(e) = result {
                    view.notice = e.to_string();
                    screen = Screen::open();
                    fresh = true;
                    continue;
                }
                break ("refresh", None);
            }
            _ => {}
        }
    };
    if action == "refresh" {
        refresh.index = view.index;
        refresh.top = view.top;
        refresh.details = view.details;
    }
    let (selected, custom) = answer.unwrap_or_default();
    Ok(Some(GateDecision {
        request_id: request.request_id.clone(),
        action: action.to_owned(),
        comment,
        selected,
        custom,
    }))
}
