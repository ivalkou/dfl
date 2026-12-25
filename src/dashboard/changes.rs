//! Run one observation at a time. Git and patch layout never run on the
//! terminal thread or under the live console lock.
use crate::{terminal::Key, view::Live};
use dfl::{console, isolation, journal, recovery};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq)]
enum Range {
    #[default]
    All,
    Live,
    Step(usize),
}

#[derive(Default)]
struct Patch {
    lines: Vec<String>,
    files: Vec<usize>,
    summary: String,
}

fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl Patch {
    fn render(diff: &str, width: usize) -> Self {
        let mut patch = Self::default();
        let (mut added, mut removed) = (0, 0);
        let mut hunk = false;
        let mut truncated = false;
        let mut files = 0;
        for line in diff.lines() {
            let file = line.starts_with("diff --git ");
            if file {
                files += 1;
                hunk = false;
            } else if line.starts_with("@@ ") {
                hunk = true;
            }
            let plus = hunk && line.starts_with('+');
            let minus = hunk && line.starts_with('-');
            added += usize::from(plus);
            removed += usize::from(minus);
            // Bound layout work for generated files and very long lines. The
            // summary still includes the whole diff; the CLI has no UI cap.
            if width == 0 {
                continue;
            }
            if truncated || patch.lines.len() >= 20_000 || line.len() > 64 * 1024 {
                truncated = true;
                continue;
            }
            if file {
                patch.files.push(patch.lines.len());
            }
            for row in console::wrap_visible_line(&plain(&line.replace('\t', "    ")), width) {
                patch.lines.push(if file {
                    console::bold_cyan(&row)
                } else if plus {
                    console::green(&row)
                } else if minus {
                    console::red(&row)
                } else if line.starts_with("@@ ") {
                    console::dim(&row)
                } else {
                    row
                });
            }
        }
        if truncated {
            patch
                .lines
                .push("Preview truncated. Use dfl diff for the full patch.".into());
        }
        patch.summary = format!(
            "{files} {}  +{added} -{removed}",
            if files == 1 { "file" } else { "files" }
        );
        patch
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Query {
    range: Range,
    width: usize, // zero for the Graph summary
}

#[derive(Default)]
struct Observation {
    workspace: String,
    steps: Vec<(usize, String)>,
    patch: Patch,
}

impl Observation {
    fn read(run: &Path, query: Query) -> Self {
        let isolated = isolation::isolated(run);
        let mode = if isolated { "Isolated" } else { "Shared" };
        let mut data = Self::default();
        let result = (|| {
            let dir = isolation::workspace(run)?;
            let id = run.file_name().unwrap_or_default().to_string_lossy();
            data.workspace = plain(&format!("{mode}  {id}  ·  {}", dir.display()));
            if isolated {
                data.steps = recovery::steps(run)?;
            }
            match query.range {
                Range::All => recovery::diff(run, None),
                Range::Live => recovery::live_diff(run, data.steps.last().map(|s| s.0)),
                Range::Step(n) => recovery::diff(run, Some(n)),
            }
        })();
        match result {
            Ok(diff) => data.patch = Patch::render(&diff, query.width),
            Err(err) => {
                data.patch.summary = "Diff unavailable".into();
                data.patch.lines =
                    console::wrap_visible_line(&plain(&err.to_string()), query.width);
            }
        }
        data
    }
}

#[derive(Default)]
pub(super) struct Changes {
    pub run: Option<PathBuf>,
    pub auto_apply: Option<bool>,
    publication: Option<&'static str>,
    range: Range,
    pending: Option<(Query, Receiver<Observation>)>,
    displayed: Option<Query>,
    next: Option<Instant>,
    data: Observation,
    scroll: usize,
    page: usize,
}

impl Changes {
    pub fn attach_live(&mut self, run: PathBuf) {
        if isolation::isolated(&run) {
            self.auto_apply = journal::Journal::inspect_snapshot(&run.join(journal::JOURNAL_FILE))
                .ok()
                .map(|(journal, _)| journal.auto_apply());
            self.publication = Some(isolation::publication_status(&run));
        }
        self.run = Some(run);
    }

    // Publication can change from another terminal while the finished run is open.
    // Never use the background patch (which can predate completion) for this label.
    pub fn publication_changed(&mut self) -> bool {
        let Some(run) = &self.run else { return false };
        if self.publication.is_none() && self.auto_apply.is_none() {
            return false;
        }
        let state = isolation::publication_status(run);
        if self.publication == Some(state) {
            return false;
        }
        self.publication = Some(state);
        self.displayed = None;
        self.invalidate();
        true
    }

    pub fn publication_label(&self) -> Option<String> {
        Some(super::publication_label(self.publication?, self.auto_apply))
    }

    pub fn invalidate(&mut self) {
        self.next = None;
    }

    pub fn has_steps(&self) -> bool {
        !self.data.steps.is_empty()
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn refresh(&mut self, width: usize, running: bool) {
        let Some(run) = &self.run else { return };
        let query = Query {
            range: if width == 0 { Range::All } else { self.range },
            width,
        };
        if let Some((request, rx)) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.next = None,
                Ok(_) if self.next.is_none() => {} // Invalidated while reading.
                Ok(data) => {
                    self.data = data;
                    self.displayed = Some(*request);
                }
            }
            self.pending = None;
        }
        if self.displayed == Some(query)
            && self.next.is_some_and(|t| !running || Instant::now() < t)
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let path = run.clone();
        self.next = Some(
            Instant::now()
                + Duration::from_millis(if width == 0 || matches!(query.range, Range::Step(_)) {
                    1800
                } else {
                    800
                }),
        );
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(Observation::read(&path, query));
            })
            .is_ok()
        {
            self.pending = Some((query, rx));
        } else {
            self.displayed = Some(query);
            self.data.patch = Patch {
                summary: "Diff unavailable".into(),
                lines: vec!["Cannot start diff viewer".into()],
                ..Patch::default()
            };
        }
    }

    pub fn summary(&self, selected: &str) -> String {
        if !self.displayed.is_some_and(|q| q.range == Range::All) {
            return String::new();
        }
        let mut text = format!("  ·  Changes: {}", self.data.patch.summary);
        if let Some((last, _)) = self.data.steps.last() {
            text.push_str(&format!("  ·  latest #{last}"));
            if let Some((n, _)) = self
                .data
                .steps
                .iter()
                .rev()
                .find(|(_, addr)| journal::static_step_id(addr) == selected)
            {
                text.push_str(&format!("  ·  selected #{n}"));
            }
        }
        text
    }

    pub fn key(&mut self, key: &Key) {
        match key {
            Key::Up => self.scroll = self.scroll.saturating_sub(1),
            Key::Down => self.scroll += 1,
            Key::Char(' ') => self.scroll += self.page,
            Key::Backspace => self.scroll = self.scroll.saturating_sub(self.page),
            Key::Char('[') => {
                self.scroll = self
                    .data
                    .patch
                    .files
                    .iter()
                    .rev()
                    .find(|&&i| i < self.scroll)
                    .copied()
                    .unwrap_or(0)
            }
            Key::Char(']') => {
                if let Some(&next) = self.data.patch.files.iter().find(|&&i| i > self.scroll) {
                    self.scroll = next;
                }
            }
            Key::Left | Key::Right if !self.data.steps.is_empty() => {
                let mut ranges = vec![Range::All, Range::Live];
                ranges.extend(
                    self.data
                        .steps
                        .iter()
                        .filter(|(n, _)| *n > 0)
                        .map(|&(n, _)| Range::Step(n)),
                );
                let index = ranges.iter().position(|&r| r == self.range).unwrap_or(0);
                let advance = if matches!(key, Key::Right) {
                    1
                } else {
                    ranges.len() - 1
                };
                self.range = ranges[(index + advance) % ranges.len()];
                self.scroll = 0;
            }
            _ => {}
        }
    }

    pub fn lines(&mut self, rows: usize, width: usize, pane: &Live) -> Vec<String> {
        if rows == 0 {
            return vec![];
        }
        let steps = &self.data.steps;
        let range = match self.range {
            Range::All => "All changes".to_owned(),
            Range::Live => format!("Live since #{}", steps.last().map_or(0, |s| s.0)),
            Range::Step(n) => format!("Step #{n}"),
        };
        if self.run.is_none() {
            return vec!["Waiting for run workspace…".into()];
        }
        if self.displayed
            != Some(Query {
                range: self.range,
                width,
            })
        {
            return vec![format!("{range}  ·  Loading…")];
        }
        let patch = &self.data.patch;
        self.page = rows - usize::from(rows >= 2) - usize::from(rows >= 6);
        self.scroll = self.scroll.min(patch.lines.len().saturating_sub(self.page));
        let mut lines = vec![];
        if rows >= 2 {
            let mut heading = format!("{range}  ·  {}", patch.summary);
            if patch.lines.len() > self.page {
                heading.push_str(&format!(
                    "  ·  {}–{}/{}",
                    self.scroll + 1,
                    self.scroll + self.page,
                    patch.lines.len()
                ));
            }
            lines.push(console::bold_cyan(&heading));
        }
        if rows >= 6 {
            let context = match self.range {
                Range::Step(n) => steps
                    .iter()
                    .find(|s| s.0 == n)
                    .map(|s| {
                        let id = journal::static_step_id(&s.1);
                        plain(pane.step_title(&id).unwrap_or(&id))
                    })
                    .unwrap_or_default(),
                _ => self.data.workspace.clone(),
            };
            lines.push(console::dim(&context));
        }

        if patch.lines.is_empty() {
            lines.push("No changes".into());
        } else {
            lines.extend(
                patch
                    .lines
                    .iter()
                    .skip(self.scroll)
                    .take(self.page)
                    .cloned(),
            );
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n--- old\n+++ new\ndiff --git a/b b/b\n@@ -0,0 +1 @@\n+hello\x1b[2J\tworld\x07\n";

    #[test]
    fn publication_is_independent_of_diff_and_policy() {
        let mut changes = Changes::default();
        assert!(changes.publication_label().is_none());
        changes.auto_apply = Some(true);
        changes.publication = Some("pending");
        let pending = changes.publication_label().unwrap();
        assert!(pending.contains("Isolated") && pending.contains("pending"));
        assert!(pending.contains("auto-apply: on"));
        changes.publication = Some("applied");
        assert!(!changes.publication_label().unwrap().contains("pending"));
        changes.auto_apply = Some(false);
        changes.publication = Some("rolled_back");
        let rolled_back = changes.publication_label().unwrap();
        assert!(rolled_back.contains("rolled_back") && rolled_back.contains("auto-apply: off"));
    }

    #[test]
    fn patch_counts_only_hunks_and_renders_control_characters_as_text() {
        let patch = Patch::render(DIFF, 12);
        assert_eq!(patch.summary, "2 files  +2 -1");
        assert_eq!(patch.files.len(), 2);
        assert!(patch.lines.iter().all(|l| console::visible_width(l) <= 12));
        let text = patch.lines.join("\n");
        assert!(!text.contains("\x1b[2J") && !text.contains(['\t', '\x07']));
        let graph = Patch::render(DIFF, 0);
        assert_eq!(graph.summary, patch.summary);
        assert!(graph.lines.is_empty());
    }

    #[test]
    fn navigation_scrolls_files_and_never_labels_a_stale_response_as_a_step() {
        let mut screen = super::super::test_dashboard();
        screen.key(&Key::Char('4'));
        let changes = &mut screen.changes;
        changes.run = Some("test".into());
        let query = Query {
            range: Range::All,
            width: 80,
        };
        changes.displayed = Some(query);
        changes.data = Observation {
            workspace: "Isolated".into(),
            steps: vec![(0, "root".into()), (1, "root/6:stmt:0".into())],
            patch: Patch::render(DIFF, 80),
        };
        assert!(changes.summary("root/stmt:0").contains("selected #1"));
        screen.key(&Key::Char(']'));
        assert!(screen.workflow(4, 80, &Default::default())[1].contains("b/b"));
        screen.key(&Key::Char('['));
        assert!(screen.workflow(4, 80, &Default::default())[1].contains("a/a"));
        screen.key(&Key::Char(' '));
        assert_eq!(screen.changes.scroll, 3);
        screen.key(&Key::Backspace);
        assert_eq!(screen.changes.scroll, 0);
        screen.key(&Key::Right);
        assert!(screen.workflow(4, 80, &Default::default())[0].contains("Live since #1"));
        screen.key(&Key::Right);
        let lines = screen.workflow(6, 80, &Default::default()).join("\n");
        assert!(lines.contains("Step #1") && !lines.contains("a/a"));
        screen.key(&Key::Right);
        assert!(screen.changes.range == Range::All);
        screen.key(&Key::Left);
        assert!(screen.changes.range == Range::Step(1));
    }

    #[test]
    fn unavailable_workspace_is_not_an_empty_patch() {
        let observation = Observation::read(
            Path::new(""),
            Query {
                range: Range::All,
                width: 40,
            },
        );
        assert_eq!(observation.patch.summary, "Diff unavailable");
        assert!(!observation.patch.lines.is_empty());
    }

    #[test]
    fn pending_observation_does_not_block_navigation_or_queue_another_scan() {
        let mut changes = Changes {
            run: Some("test".into()),
            ..Default::default()
        };
        let query = Query {
            range: Range::All,
            width: 40,
        };
        let (tx, rx) = mpsc::channel();
        changes.pending = Some((query, rx));
        changes.next = Some(Instant::now() + Duration::from_secs(60));
        changes.refresh(40, true);
        changes.key(&Key::Down);
        tx.send(Observation {
            patch: Patch::render(DIFF, 40),
            ..Default::default()
        })
        .unwrap();
        changes.refresh(40, true);
        assert!(!changes.waiting());
        assert_eq!(changes.scroll, 1);
        assert!(changes.summary("").contains("2 files"));
    }
}
