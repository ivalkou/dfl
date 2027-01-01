//! Graph, Changes and the exit warning use the same full-run comparison.
//! Git and patch layout never run on the terminal thread or under the live
//! console lock. Resizing and file selection only reflow the cached patch.
mod external;
pub(crate) use external::finish_viewers;
mod patch;
mod render;
#[cfg(test)]
mod tests;

use crate::tui::{console, terminal::Key};
use dfl::{isolation, journal};
use patch::Patch;
use std::{
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq)]
enum Focus {
    #[default]
    Files,
    Diff,
}

fn read_patch(run: &Path, previous: Arc<Patch>) -> Arc<Patch> {
    match isolation::diff(run) {
        Ok(diff) if !diff.is_empty() && previous.error.is_none() && previous.raw == diff => {
            previous
        }
        Ok(diff) => Arc::new(Patch::parse(diff)),
        Err(err) => Arc::new(Patch::unavailable(&err.to_string())),
    }
}

#[derive(Default)]
pub(super) struct Changes {
    pub run: Option<PathBuf>,
    pub location: String,
    pub auto_apply: Option<bool>,
    publication: Option<&'static str>,
    focus: Focus,
    pending: Option<Receiver<Arc<Patch>>>,
    next: Option<Instant>,
    patch: Arc<Patch>,
    fresh: bool,
    file: usize,
    scroll: usize,
    page: usize,
    preview: render::Preview,
    external: external::Viewer,
}

impl Changes {
    pub fn attach_live(&mut self, run: PathBuf) {
        let isolated = isolation::isolated(&run);
        if isolated {
            self.auto_apply = journal::Journal::inspect_snapshot(&run.join(journal::JOURNAL_FILE))
                .ok()
                .map(|(journal, _)| journal.auto_apply());
        }
        self.attach(run, isolated, true);
    }

    pub fn attach(&mut self, run: PathBuf, isolated: bool, live: bool) {
        self.publication = isolated.then(|| isolation::publication_status(&run));
        let (mut location, branch) = dfl::runner::run_location(&run, isolated, live);
        if let Some(branch) = branch {
            location.push_str(&format!("  ·  {branch}"));
        }
        self.location = console::diagnostic_text(&location);
        self.run = Some(run);
    }

    fn isolated(&self) -> bool {
        self.publication.is_some() || self.auto_apply.is_some()
    }

    // Publication can change from another terminal while the finished run is open.
    // Never use the background patch (which can predate completion) for this label.
    pub fn publication_changed(&mut self) -> bool {
        let Some(run) = &self.run else { return false };
        if !self.isolated() {
            return false;
        }
        let state = isolation::publication_status(run);
        if self.publication == Some(state) {
            return false;
        }
        self.publication = Some(state);
        self.invalidate();
        if state == "discarded" {
            self.patch = Arc::default();
            self.pending = None;
            self.preview = render::Preview::default();
            self.focus = Focus::Files;
        }
        true
    }

    pub fn publication(&self) -> Option<&'static str> {
        self.publication
    }

    pub fn show_all(&mut self) {
        self.focus = Focus::Files;
        self.file = 0;
        self.scroll = 0;
    }

    pub fn all_empty(&self) -> bool {
        self.fresh && self.patch.is_empty()
    }

    pub fn all_summary(&self) -> Option<&str> {
        (self.fresh && self.patch.error.is_none()).then_some(self.patch.summary.as_str())
    }

    pub fn publication_label(&self) -> Option<String> {
        Some(super::publication_label(self.publication?, self.auto_apply))
    }

    pub fn invalidate(&mut self) {
        // Keep the patch identity for file selection and layout reuse, but
        // don't advertise its totals while the replacement scan is pending.
        self.fresh = false;
        self.next = None;
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some() || self.preview.waiting()
    }

    pub fn needs_poll(&self) -> bool {
        self.waiting() || self.external.waiting()
    }

    fn accept(&mut self, patch: Arc<Patch>) {
        if !Arc::ptr_eq(&self.patch, &patch) {
            // A live edit can insert files before the cursor. Keep following the
            // same path, or select its nearest neighbour if the file disappears.
            let files = &patch.files;
            let retained = self
                .patch
                .files
                .get(self.file)
                .and_then(|f| files.iter().position(|new| new.name == f.name));
            if retained.is_none() {
                self.scroll = 0;
            }
            self.file = retained.unwrap_or_else(|| self.file.min(files.len().saturating_sub(1)));
            if files.is_empty() {
                self.focus = Focus::Files;
            }
        }
        self.patch = patch;
        self.fresh = true;
    }

    pub fn refresh(&mut self, width: usize, running: bool) {
        self.external.poll();
        self.preview.poll();
        if self.run.is_none() || self.publication == Some("discarded") {
            self.pending = None;
            return;
        }
        let delay = Duration::from_millis(if width == 0 { 1800 } else { 800 });
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.next = None,
                Ok(patch) if self.next.is_some() => {
                    self.accept(patch);
                    self.next = Some(Instant::now() + delay);
                }
                Ok(_) => {} // Invalidated while reading.
            }
            self.pending = None;
        }
        if self.next.is_some_and(|t| !running || Instant::now() < t) {
            return;
        }
        let previous = self.patch.clone();
        let (tx, rx) = mpsc::channel();
        let path = self.run.clone().unwrap();
        self.next = Some(Instant::now() + delay);
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(read_patch(&path, previous));
            })
            .is_ok()
        {
            self.pending = Some(rx);
        } else {
            self.accept(Arc::new(Patch::unavailable("Cannot start diff viewer")));
        }
    }

    pub fn summary(&self) -> String {
        if self.fresh {
            format!("  ·  Changes: {}", self.patch.summary)
        } else {
            String::new()
        }
    }

    pub fn fullscreen(&self) -> bool {
        self.focus == Focus::Diff
    }

    pub fn review_hints(&self, width: usize) -> Vec<String> {
        let hints = match self.focus {
            Focus::Diff => "[↑/↓] scroll  [Space]/[Backspace] page  [←/→] file  [Enter] files",
            Focus::Files => self.hints(),
        };
        console::shortcut_rows(
            &format!("[3]/[Esc] review  {}{hints}", self.external_hint()),
            width,
            3,
        )
    }

    pub fn external_hint(&self) -> &'static str {
        if self.run.is_some()
            && self.publication != Some("discarded")
            && !self.patch.files.is_empty()
            && dfl::config::diff_command().is_some()
        {
            if self.external.waiting() {
                "External viewer active  "
            } else {
                "[o] Open external  "
            }
        } else {
            ""
        }
    }

    pub fn hints(&self) -> &'static str {
        if self.publication == Some("discarded") {
            return "";
        }
        match self.focus {
            Focus::Files => "[↑/↓] file  [Enter] full diff",
            Focus::Diff => "[↑/↓] scroll  [Space]/[Backspace] page  [←/→] file  [Esc] back",
        }
    }

    pub fn key(&mut self, key: &Key) {
        let count = self.patch.files.len();
        if *key != Key::Other {
            self.external.error = None;
        }
        match (self.focus, key) {
            (_, Key::Char('o')) if count > 0 && self.publication != Some("discarded") => {
                if let (Some(run), Some(argv)) = (&self.run, dfl::config::diff_command()) {
                    self.external.open(run.clone(), argv);
                }
            }
            (Focus::Files, Key::Enter) if count > 0 => self.focus = Focus::Diff,
            (Focus::Files, Key::Up) | (Focus::Diff, Key::Left) if self.file > 0 => {
                self.file -= 1;
                self.scroll = 0;
            }
            (Focus::Files, Key::Down) | (Focus::Diff, Key::Right) if self.file + 1 < count => {
                self.file += 1;
                self.scroll = 0;
            }
            (Focus::Diff, Key::Esc) => {
                self.focus = Focus::Files;
                self.scroll = 0;
            }
            (Focus::Diff, Key::Up) => self.scroll = self.scroll.saturating_sub(1),
            (Focus::Diff, Key::Down) => self.scroll += 1,
            (Focus::Diff, Key::Char(' ')) => self.scroll += self.page,
            (Focus::Diff, Key::Backspace) => self.scroll = self.scroll.saturating_sub(self.page),
            _ => {}
        }
    }
}
