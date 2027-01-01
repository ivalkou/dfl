use super::*;
use std::sync::Weak;

// Layout has its own identity: a scan can complete or the cursor and terminal
// can move while rows are wrapping. Never present old rows under a new title.
#[derive(Default)]
pub(super) struct Preview {
    patch: Weak<Patch>,
    file: usize,
    width: usize,
    pending: Option<Receiver<patch::Layout>>,
    layout: patch::Layout,
    // Keep the last *shown* line map across superseded resize requests.
    shown: Vec<usize>,
}

impl Preview {
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn poll(&mut self) {
        if let Some(rx) = &self.pending {
            self.layout = match rx.try_recv() {
                Ok(layout) => layout,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => patch::Layout {
                    rows: vec!["Preview unavailable".into()],
                    starts: vec![],
                },
            };
            self.pending = None;
        }
    }

    fn layout(
        &mut self,
        patch: &Arc<Patch>,
        file: usize,
        width: usize,
        scroll: &mut usize,
    ) -> Option<&[String]> {
        if self.pending.is_some() {
            return None;
        }
        let same_file = self.patch.ptr_eq(&Arc::downgrade(patch)) && self.file == file;
        if same_file && self.width == width {
            if !self.layout.starts.is_empty() {
                if let Some(line) = self
                    .shown
                    .partition_point(|row| row <= scroll)
                    .checked_sub(1)
                {
                    *scroll = self
                        .layout
                        .starts
                        .get(line)
                        .copied()
                        .unwrap_or(self.layout.rows.len());
                }
                self.shown = std::mem::take(&mut self.layout.starts);
            }
            return Some(&self.layout.rows);
        }
        if !same_file {
            self.shown.clear();
        }
        self.patch = Arc::downgrade(patch);
        self.file = file;
        self.width = width;
        let patch = patch.clone();
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(patch.layout(file, width));
            })
            .is_err()
        {
            self.layout.starts.clear();
            self.layout.rows = vec!["Cannot start diff viewer".into()];
            return Some(&self.layout.rows);
        }
        self.pending = Some(rx);
        None
    }
}

fn fit(text: &str, width: usize) -> String {
    console::truncate_visible(text, width, "…")
}

fn pad(text: &str, width: usize) -> String {
    let mut line = fit(text, width);
    line.push_str(&" ".repeat(width.saturating_sub(console::visible_width(&line))));
    line
}

fn heading(title: &str, active: bool) -> String {
    if active {
        console::bold_cyan(&format!("▶ {title}"))
    } else {
        console::bold(&format!("  {title}"))
    }
}

fn item(text: &str, counts: &str, width: usize, selected: bool, active: bool) -> String {
    let cursor = if selected && active {
        "▶ "
    } else if selected {
        "• "
    } else {
        "  "
    };
    let room = width.saturating_sub(2);
    let size = console::visible_width(counts);
    let (suffix, space) = if size > 0 && room >= size + 5 {
        (counts, room - size - 1)
    } else {
        ("", room)
    };
    let label = pad(text, space);
    let row = if let Some((added, removed)) =
        suffix.split_once(' ').filter(|(a, _)| a.starts_with('+'))
    {
        format!(
            "{cursor}{label} {} {}",
            console::green(added),
            console::red(removed)
        )
    } else if suffix.is_empty() {
        format!("{cursor}{label}")
    } else {
        format!("{cursor}{label} {suffix}")
    };
    if selected && active {
        console::selected(&row)
    } else if selected {
        console::cyan(&row)
    } else {
        row
    }
}

fn window(cursor: usize, len: usize, rows: usize) -> std::ops::Range<usize> {
    let start = cursor
        .saturating_sub(rows / 2)
        .min(len.saturating_sub(rows));
    start..len.min(start + rows)
}

impl Changes {
    fn file_list(&self, rows: usize, width: usize) -> Vec<String> {
        let active = self.focus == Focus::Files;
        let mut lines = vec![];
        let files = &self.patch.files;
        if rows > 1 {
            let label = if files.is_empty() {
                "FILES".into()
            } else {
                format!("FILES  {}/{}", self.file + 1, files.len())
            };
            lines.push(heading(&label, active));
        }
        if files.is_empty() {
            let empty = if !self.fresh {
                "Loading…"
            } else if self.patch.error.is_some() {
                "Unavailable"
            } else {
                "No changes"
            };
            lines.push(format!("  {empty}"));
        }
        for i in window(self.file, files.len(), rows - lines.len()) {
            let f = &files[i];
            let counts = format!("+{} -{}", f.added, f.removed);
            // Prefer a distinguishing filename over a shared directory prefix.
            let mut label = format!("{} {}", f.status, f.name);
            if console::visible_width(&label) + counts.len() + 3 > width {
                if let Some((_, name)) = f.name.rsplit_once('/') {
                    label = format!("{} …/{name}", f.status);
                }
            }
            lines.push(item(&label, &counts, width, self.file == i, active));
        }
        lines.resize(rows, String::new());
        lines
    }

    fn diff(&mut self, rows: usize, width: usize) -> Vec<String> {
        let mut lines = vec![];
        if rows > 1 {
            let title = match self.patch.files.get(self.file) {
                Some(f) => format!("DIFF  {} {}", f.status, f.name),
                None => "DIFF".into(),
            };
            lines.push(heading(&title, self.fullscreen()));
        }
        self.page = rows - lines.len();
        let patch = &self.patch;
        if !self.fresh {
            lines.push("Loading…".into());
        } else if let Some(error) = &patch.error {
            lines.extend(
                console::wrap_visible_line(error, width)
                    .into_iter()
                    .take(self.page),
            );
        } else if patch.files.is_empty() {
            lines.push("No changes".into());
        } else if let Some(content) = self
            .preview
            .layout(patch, self.file, width, &mut self.scroll)
        {
            self.scroll = self.scroll.min(content.len().saturating_sub(self.page));
            if content.len() > self.page && !lines.is_empty() {
                let counter = format!(
                    " {}–{}/{}",
                    self.scroll + 1,
                    self.scroll + self.page,
                    content.len()
                );
                let left = width.saturating_sub(console::visible_width(&counter));
                if left >= 14 {
                    lines[0] = pad(&lines[0], left) + &console::dim(&counter);
                }
            }
            lines.extend(content.iter().skip(self.scroll).take(self.page).cloned());
        } else {
            lines.push("Loading…".into());
        }
        lines
    }

    pub fn lines(&mut self, rows: usize, width: usize) -> Vec<String> {
        if rows == 0 || width == 0 {
            return vec![];
        }
        if self.run.is_none() {
            return vec![fit("All changes  ·  Waiting for run workspace…", width)];
        }
        if self.publication == Some("discarded") {
            return vec![fit("Discarded · run workspace no longer available", width)];
        }
        let mut lines = vec![];
        if let Some(error) = &self.external.error {
            lines.push(fit(&console::diagnostic_text(error), width));
        } else if rows >= 2 || !self.fullscreen() {
            let summary = if self.fresh {
                self.patch.summary.as_str()
            } else {
                "Loading…"
            };
            let context = if !self.isolated() && width >= 50 {
                "  ·  Direct"
            } else {
                ""
            };
            lines.push(console::bold_cyan(&format!(
                " All changes  ·  {summary}{context}"
            )));
        }
        let body = rows - lines.len();
        if body == 0 {
            return vec![fit(&lines[0], width)];
        }
        if self.fullscreen() {
            lines.extend(self.diff(body, width));
        } else if width >= 64 && body >= 2 {
            let left = (width * 2 / 5).clamp(28, 54);
            let right = width - left - 3;
            let side = self.file_list(body, left);
            let mut preview = self.diff(body, right);
            preview.resize(body, String::new());
            let separator = console::dim(" │ ");
            for (list, patch) in side.into_iter().zip(preview) {
                lines.push(pad(&list, left) + &separator + &patch);
            }
        } else {
            // Stack narrow panes. Shrink the lists first; never spend the last
            // row on a header instead of the current selection or preview.
            let files = if body > 1 { (body / 2).clamp(1, 5) } else { 0 };
            if files > 0 {
                lines.extend(self.file_list(files, width));
            }
            lines.extend(self.diff(body - files, width));
        }
        lines.into_iter().map(|line| fit(&line, width)).collect()
    }
}
