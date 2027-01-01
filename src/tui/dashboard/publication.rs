//! Actions are offered only by the stopped, writable dashboard. Revalidate
//! the run and its publication state under the same lock as the CLI.
use super::{changes::Changes, Action};
use crate::tui::console;
use crate::tui::terminal::{Frame, Key, Terminal};
use dfl::{
    isolation,
    journal::{Journal, RunLock, JOURNAL_FILE},
    Error, Result,
};
use std::{io, path::Path};

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Apply,
    Discard,
}

// The execution journal is append-only. A different length means another
// invocation has advanced this run since the stopped screen was opened.
pub(super) fn revision(run: &Path) -> Option<u64> {
    if run.canonicalize().ok()? != run {
        return None;
    }
    let meta = run.join(JOURNAL_FILE).symlink_metadata().ok()?;
    meta.is_file().then_some(meta.len())
}

// Never decide whether to warn from a truncated preview or a stale diff.
pub(super) fn exit_prompt(
    tty: &mut Terminal,
    frame: &mut Frame,
    changes: &mut Changes,
) -> Result<Key> {
    dfl::cancel::clear_interrupt();
    if dfl::cancel::stopping() {
        return Ok(Key::Exit);
    }
    changes.invalidate();
    let mut checking = true;
    loop {
        if changes.publication_changed() {
            return Ok(Key::Other);
        }
        if checking {
            changes.refresh(0, false);
            if !changes.waiting() {
                if changes.all_empty() {
                    return Ok(Key::Exit);
                }
                if !tty.fresh_prompt()? {
                    if !dfl::cancel::stopping() {
                        return Ok(Key::Exit);
                    }
                    dfl::cancel::clear_interrupt();
                    if dfl::cancel::stopping() {
                        return Ok(Key::Exit);
                    }
                }
                checking = false;
            }
        }
        let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
        let width = size.1.saturating_sub(1).max(1);
        let mut lines = if checking {
            vec!["Checking the isolated workspace…".into()]
        } else {
            let mut rows = vec![console::bold_yellow("Unapplied changes")];
            rows.extend(super::shortcut_rows(
                &format!(
                    "{}  [3] Review  [q] Exit without applying  [Esc] Back",
                    Operation::Apply.hint()
                ),
                width,
                4,
            ));
            let summary = changes
                .all_summary()
                .unwrap_or("Could not verify the diff. The workspace may contain edits.");
            rows.extend(console::wrap_visible_words(summary, width));
            rows.extend(console::wrap_visible_words(
                "Exiting keeps the isolated run. Your project will not change.",
                width,
            ));
            if let Some(run) = &changes.run {
                let id = run.file_name().unwrap_or_default().to_string_lossy();
                let mut command = format!("Apply later: dfl apply {id}");
                if let Some(root) = run.ancestors().nth(3) {
                    if std::env::current_dir().ok().as_deref() != Some(root) {
                        command.push_str(" --workspace ");
                        command.push_str(&dfl::runner::shell_quote(&root.to_string_lossy()));
                    }
                }
                if !command.contains(char::is_control) {
                    rows.extend(console::wrap_visible_line(&command, width));
                }
            }
            rows
        };
        lines.truncate(size.0);
        for line in &mut lines {
            *line = console::truncate_visible(line, width, "…");
        }
        frame
            .draw(&mut io::stdout().lock(), &lines, size)
            .map_err(|e| Error::runtime(format!("terminal output: {e}"), None))?;
        let key = if checking {
            tty.tick_key()?
        } else {
            tty.view_key(size)?
        };
        match key.shortcut() {
            Key::Esc => return Ok(Key::Other),
            Key::Exit if checking && dfl::cancel::stopping() => {
                dfl::cancel::clear_interrupt();
                if dfl::cancel::stopping() {
                    return Ok(Key::Exit);
                }
            }
            Key::Exit => return Ok(Key::Exit),
            Key::Char('q') if !checking => return Ok(Key::Exit),
            key @ Key::Char('p' | '3') if !checking => return Ok(key),
            _ => {}
        }
    }
}

impl Operation {
    pub fn available(changes: &Changes) -> Vec<Self> {
        if changes.fullscreen() {
            return vec![];
        }
        match changes.publication() {
            Some("pending") => vec![Self::Apply, Self::Discard],
            Some("applied" | "rolled_back" | "conflicted") => vec![Self::Discard],
            _ => vec![],
        }
    }

    pub fn binding(self) -> (char, &'static str) {
        match self {
            Self::Apply => ('p', "Apply"),
            Self::Discard => ('d', "Discard"),
        }
    }

    pub fn hint(self) -> String {
        let (key, verb) = self.binding();
        match self {
            Self::Apply => format!("[{key}] {verb} to workspace"),
            Self::Discard => format!("[{key}] {verb}"),
        }
    }

    fn execute(self, run: &Path, expected: &str, observed: Option<u64>) -> Result<()> {
        let changed = || {
            Error::runtime(
                "Run changed since execution stopped. Reopen it before continuing.",
                None,
            )
        };
        if observed.is_none() || revision(run) != observed {
            return Err(changed());
        }
        let id = run
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::runtime("Invalid run directory", None))?;
        let _lock = RunLock::acquire(run, id)?;
        if revision(run) != observed {
            return Err(changed());
        }
        let (journal, _) = Journal::inspect_snapshot(&run.join(JOURNAL_FILE))?;
        let meta = journal.meta();
        if !journal.isolated()
            || meta.run_id != id
            || meta.program_workspace.join(".dfl/runs").join(id) != run
            || isolation::publication_status(run) != expected
        {
            return Err(Error::runtime(
                "Run or publication state changed. Review Changes again.",
                None,
            ));
        }
        match self {
            Self::Apply => isolation::apply(run),
            Self::Discard => isolation::discard(run),
        }
    }

    pub fn confirm(
        self,
        tty: &mut Terminal,
        frame: &mut Frame,
        changes: &Changes,
        partial: bool,
        observed: Option<u64>,
    ) -> Result<Option<Action>> {
        let (Some(run), Some(expected)) = (&changes.run, changes.publication()) else {
            return Ok(None);
        };
        let (_, verb) = self.binding();
        let mut title = match self {
            Self::Apply => String::from("Apply changes?"),
            Self::Discard => String::from("Discard run data?"),
        };
        let explanation = match self {
            Self::Apply if partial => "Merge all partial edits into the original workspace. This ends resume. Resolve conflicts in Git.",
            Self::Apply => "Merge all private changes into the original workspace, not just the selected file. Resolve conflicts in Git.",
            Self::Discard => "Permanently remove the isolated workspace. This ends resume. Published changes stay in the project.",
        };
        let mut body = format!(
            "{explanation}\n\nRun: {}",
            run.file_name().unwrap_or_default().to_string_lossy()
        );
        if matches!(self, Self::Apply) {
            if let Some(root) = run.ancestors().nth(3) {
                body.push_str(&format!("\nTarget: {}", root.display()));
            }
            if let Some(summary) = changes.all_summary() {
                body.push_str(&format!("\n{summary}"));
            }
        }
        if !tty.fresh_prompt()? {
            return Ok(Some(Action::Exit));
        }
        let mut failed = false;
        loop {
            let size = console::terminal_size_for_fd(1).unwrap_or((24, 80));
            let (rows, width) = (size.0.max(1), size.1.saturating_sub(1).max(1));
            let mut lines = vec![if failed {
                console::bold_red(&title)
            } else {
                console::bold_yellow(&title)
            }];
            for line in body.lines() {
                let clean = line.replace(char::is_control, " ");
                lines.extend(console::wrap_visible_words(&clean, width));
            }
            let fits = lines.len() < rows && console::visible_width(&title) <= width;
            lines.truncate(rows - 1);
            let hint = if failed {
                "[Esc] back".into()
            } else if fits {
                let full = format!("[Enter] {verb}  ·  [Esc] cancel");
                if console::visible_width(&full) <= width {
                    full
                } else {
                    console::shortcut_rows(&format!("[Enter] {verb}  [Esc]"), width, 1).join("")
                }
            } else {
                "[Esc] cancel  ·  Enlarge terminal to confirm".into()
            };
            lines.push(console::bold_cyan(&hint));
            for line in &mut lines {
                *line = console::truncate_visible(line, width, "…");
            }
            frame
                .draw(&mut io::stdout().lock(), &lines, size)
                .map_err(|e| Error::runtime(format!("terminal output: {e}"), None))?;
            match tty.view_key(size)? {
                Key::Exit => return Ok(Some(Action::Exit)),
                Key::Esc => return Ok(None),
                Key::Enter if fits && !failed => match self.execute(run, expected, observed) {
                    Ok(()) => return Ok(None),
                    Err(e) => {
                        title = if matches!(self, Self::Apply)
                            && isolation::publication_status(run) == "conflicted"
                        {
                            "Published with Git conflicts".into()
                        } else {
                            format!("{verb} failed")
                        };
                        body = e.to_string();
                        failed = true;
                    }
                },
                _ => {}
            }
        }
    }
}
