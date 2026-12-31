//! Observe the selected comparison independently of checkpoint totals.
//! Git and patch layout never run on the terminal thread or under the live
//! console lock. Resizing and file selection only reflow the cached patch.
mod patch;
mod render;
#[cfg(test)]
mod tests;

use crate::tui::{console, terminal::Key, view::Live};
use dfl::{isolation, journal, recovery};
use patch::{plain, Patch};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq)]
enum Range {
    #[default]
    All,
    Live,
    Step(usize),
}

impl Range {
    fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Live => 1,
            Self::Step(n) => n + 2,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Focus {
    #[default]
    Checkpoints,
    Files,
    Diff,
}

#[derive(Default)]
struct Observation {
    steps: Vec<(usize, String)>,
    patch: Arc<Patch>,
}

impl Observation {
    fn read(run: &Path, isolated: bool, range: Range, previous: Option<Arc<Patch>>) -> Self {
        let mut data = Self::default();
        let result = (|| {
            if isolated {
                data.steps = recovery::steps(run)?;
            }
            // Past checkpoints are immutable. While running, poll only the
            // journal for new choices, not Git for the same two trees.
            if let Range::Step(n) = range {
                if previous.as_ref().is_some_and(|p| p.error.is_none()) {
                    return Ok(None);
                }
                if n == 0 {
                    return Ok(Some(String::new()));
                }
            }
            match range {
                Range::All => recovery::diff(run, None),
                Range::Live => recovery::live_diff(run, data.steps.last().map(|s| s.0)),
                Range::Step(n) => recovery::diff(run, Some(n)),
            }
            .map(Some)
        })();
        data.patch = match result {
            Ok(None) => previous.unwrap(),
            Ok(Some(diff)) => match previous {
                Some(old) if old.error.is_none() && old.raw == diff => old,
                _ => Arc::new(Patch::parse(diff)),
            },
            Err(err) => Arc::new(Patch::unavailable(&err.to_string())),
        };
        data
    }
}

// Missing entries are pending. Even a nonempty patch (e.g. a mode change)
// can have zero added and removed lines.
enum Totals {
    Empty,
    Counts(String),
    Unavailable,
}

impl Totals {
    fn from_patch(patch: &Patch) -> Self {
        if patch.error.is_some() {
            Self::Unavailable
        } else if patch.is_empty() {
            Self::Empty
        } else {
            Self::Counts(patch.totals.clone())
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Request {
    Graph,
    Changes(Range),
}

#[derive(Default)]
pub(super) struct Changes {
    pub run: Option<PathBuf>,
    pub location: String,
    pub auto_apply: Option<bool>,
    publication: Option<&'static str>,
    range: Range,
    focus: Focus,
    pending: Option<(Request, Receiver<Observation>)>,
    graph: Option<Observation>,
    displayed: Option<Range>,
    fresh: bool,
    next: Option<Instant>,
    data: Observation,
    totals: BTreeMap<usize, Totals>,
    counting: Option<(usize, Receiver<Totals>)>,
    last_queued: usize,
    file: usize,
    scroll: usize,
    page: usize,
    preview: render::Preview,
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
            self.displayed = None;
            self.data = Observation::default();
            self.counting = None;
            self.last_queued = 0;
            self.totals.clear();
            self.preview = render::Preview::default();
            self.range = Range::All;
            self.focus = Focus::Checkpoints;
        }
        true
    }

    pub fn publication(&self) -> Option<&'static str> {
        self.publication
    }

    fn all(&self) -> Option<&Observation> {
        self.graph
            .as_ref()
            .or_else(|| (self.fresh && self.displayed == Some(Range::All)).then_some(&self.data))
    }

    pub fn show_all(&mut self) {
        self.range = Range::All;
        self.focus = Focus::Checkpoints;
        self.file = 0;
        self.scroll = 0;
        self.invalidate();
    }

    pub fn all_empty(&self) -> bool {
        self.all().is_some_and(|o| o.patch.is_empty())
    }

    pub fn all_summary(&self) -> Option<&str> {
        let patch = &self.all()?.patch;
        patch.error.is_none().then_some(patch.summary.as_str())
    }

    pub fn publication_label(&self) -> Option<String> {
        Some(super::publication_label(self.publication?, self.auto_apply))
    }

    pub fn invalidate(&mut self) {
        // Keep the patch identity for file selection and layout reuse, but
        // don't advertise its totals while the replacement scan is pending.
        self.fresh = false;
        self.graph = None;
        self.next = None;
    }

    pub fn waiting(&self) -> bool {
        // Graph and the exit check invalidate Changes and need only the All diff.
        self.pending.is_some() || self.preview.waiting() || (self.fresh && self.counting.is_some())
    }

    fn cache_totals(&mut self, n: usize, totals: Totals) {
        // A foreground request can finish while the same checkpoint is being
        // counted. Never replace a successful comparison with a failed one.
        if matches!(totals, Totals::Unavailable) {
            self.totals.entry(n).or_insert(totals);
        } else {
            self.totals.insert(n, totals);
        }
    }

    fn refresh_totals(&mut self) {
        if !self.isolated() {
            return;
        }
        if let Some((n, rx)) = &self.counting {
            let totals = match rx.try_recv() {
                Ok(totals) => totals,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Totals::Unavailable,
            };
            self.cache_totals(*n, totals);
            self.counting = None;
        }
        // Checkpoints are numbered from #0 and only appended. Walk them once,
        // skipping comparisons already supplied by the selected diff.
        while self.last_queued + 1 < self.data.steps.len() {
            self.last_queued += 1;
            let n = self.last_queued;
            if self.totals.contains_key(&n) {
                continue;
            }
            let path = self.run.clone().unwrap();
            let (tx, rx) = mpsc::channel();
            // A failed spawn also disconnects the channel.
            let _ = std::thread::Builder::new().spawn(move || {
                let totals = match recovery::diff(&path, Some(n)) {
                    Ok(raw) => Totals::from_patch(&Patch::parse(raw)),
                    Err(_) => Totals::Unavailable,
                };
                let _ = tx.send(totals);
            });
            self.counting = Some((n, rx));
            break;
        }
    }

    fn accept(&mut self, range: Range, data: Observation) {
        if let Range::Step(n) = range {
            if n != 0 && self.isolated() {
                self.cache_totals(n, Totals::from_patch(&data.patch));
            }
        }
        if !Arc::ptr_eq(&self.data.patch, &data.patch) {
            // A live edit can insert files before the cursor. Keep following the
            // same path, or select its nearest neighbour if the file disappears.
            let files = &data.patch.files;
            let old = self.data.patch.files.get(self.file);
            let retained = old
                .filter(|_| self.displayed == Some(range))
                .and_then(|f| files.iter().position(|new| new.name == f.name));
            if retained.is_none() {
                self.scroll = 0;
            }
            self.file = retained.unwrap_or_else(|| self.file.min(files.len().saturating_sub(1)));
            if self.fullscreen() && files.is_empty() {
                self.focus = Focus::Files;
            }
        }
        self.data = data;
        self.displayed = Some(range);
        self.fresh = true;
        self.graph = None;
    }

    fn complete(&mut self, request: Request, data: Observation) {
        match request {
            Request::Graph => self.graph = Some(data),
            Request::Changes(range) => {
                self.accept(range, data);
                self.refresh_totals();
            }
        }
    }

    pub fn refresh(&mut self, width: usize, running: bool) {
        self.preview.poll();
        if self.run.is_none() || self.publication == Some("discarded") {
            self.pending = None;
            self.counting = None;
            return;
        }
        let (target, range) = if width == 0 {
            (Request::Graph, Range::All)
        } else {
            (Request::Changes(self.range), self.range)
        };
        let delay = Duration::from_millis(if width == 0 || matches!(range, Range::Step(_)) {
            1800
        } else {
            800
        });
        if let Some((request, rx)) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.next = None,
                Ok(data) if *request == target && self.next.is_some() => {
                    self.complete(target, data);
                    self.next = Some(Instant::now() + delay);
                }
                Ok(_) => {} // Changed comparison or invalidated while reading.
            }
            self.pending = None;
        } else if width != 0 && self.fresh && self.displayed == Some(range) {
            self.refresh_totals();
        }
        let previous = match target {
            Request::Graph => self.graph.as_ref(),
            Request::Changes(_) => (self.displayed == Some(range)).then_some(&self.data),
        };
        if previous.is_some()
            && (target == Request::Graph || self.fresh)
            && self.next.is_some_and(|t| !running || Instant::now() < t)
        {
            return;
        }
        let previous = previous.map(|data| data.patch.clone());
        let (tx, rx) = mpsc::channel();
        let path = self.run.clone().unwrap();
        let isolated = self.isolated();
        self.next = Some(Instant::now() + delay);
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(Observation::read(&path, isolated, range, previous));
            })
            .is_ok()
        {
            self.pending = Some((target, rx));
        } else {
            self.complete(
                target,
                Observation {
                    patch: Arc::new(Patch::unavailable("Cannot start diff viewer")),
                    ..Observation::default()
                },
            );
        }
    }

    pub fn summary(&self, selected_addr: Option<&str>) -> String {
        let Some(data) = self.all() else {
            return String::new();
        };
        let mut text = format!("  ·  Changes: {}", data.patch.summary);
        if let Some((last, _)) = data.steps.last() {
            text.push_str(&format!("  ·  latest #{last}"));
            // A static node can have checkpoints from earlier loop iterations.
            if let Some((n, _)) = selected_addr
                .and_then(|selected| data.steps.iter().rev().find(|(_, addr)| addr == selected))
            {
                text.push_str(&format!("  ·  selected #{n}"));
            }
        }
        text
    }

    fn focus(&self) -> Focus {
        if !self.isolated() && self.focus == Focus::Checkpoints {
            Focus::Files
        } else {
            self.focus
        }
    }

    pub fn fullscreen(&self) -> bool {
        self.focus == Focus::Diff
    }

    pub fn selected_checkpoint(&self) -> Option<usize> {
        match self.range {
            Range::Step(n) => Some(n),
            _ => None,
        }
    }

    pub fn review_hints(&self, width: usize) -> Vec<String> {
        let hints = match self.focus() {
            Focus::Files if self.isolated() => "[↑/↓] file  [Enter] full diff  [←] checkpoints",
            Focus::Diff => "[↑/↓] scroll  [Space]/[Backspace] page  [←/→] file  [Enter] files",
            _ => self.hints(),
        };
        console::shortcut_rows(&format!("[4]/[Esc] review  {hints}"), width, 3)
    }

    pub fn hints(&self) -> &'static str {
        if self.publication == Some("discarded") {
            return "";
        }
        match self.focus() {
            Focus::Checkpoints => "[↑/↓] checkpoint  [→]/[Enter] files",
            Focus::Files if self.isolated() => {
                "[↑/↓] file  [Enter] full diff  [←]/[Esc] checkpoints"
            }
            Focus::Files => "[↑/↓] file  [Enter] full diff",
            Focus::Diff => "[↑/↓] scroll  [Space]/[Backspace] page  [←/→] file  [Esc] back",
        }
    }

    fn files(&self) -> &[patch::File] {
        if self.displayed == Some(self.range) {
            &self.data.patch.files
        } else {
            &[]
        }
    }

    pub fn key(&mut self, key: &Key) {
        let count = self.files().len();
        match (self.focus(), key) {
            (Focus::Checkpoints, Key::Up | Key::Down) => {
                let i = self.range.index();
                let target = if *key == Key::Up {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(self.data.steps.len() + 1)
                };
                if target != i {
                    self.range = match target {
                        0 => Range::All,
                        1 => Range::Live,
                        n => Range::Step(n - 2),
                    };
                    self.file = 0;
                    self.scroll = 0;
                }
            }
            (Focus::Checkpoints, Key::Right | Key::Enter) => self.focus = Focus::Files,
            (Focus::Files, Key::Left | Key::Esc) if self.isolated() => {
                self.focus = Focus::Checkpoints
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
