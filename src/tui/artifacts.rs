//! Read-only browser shared by the dashboard and gate review.
use super::{console, terminal::Key};
use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 1024;
const MAX_DEPTH: usize = 24;
const MAX_BYTES: usize = 64 * 1024;

struct Entry {
    path: PathBuf,
    depth: usize,
    directory: bool,
}

#[derive(Default)]
pub(super) struct Artifacts {
    entries: Vec<Entry>,
    folded: BTreeSet<PathBuf>,
    cursor: usize,
    reading: bool,
    scroll: usize,
}

impl Artifacts {
    fn scan(&mut self, root: &Path) -> bool {
        let selected = self.entries.get(self.cursor).map(|e| e.path.clone());
        self.entries.clear();
        let mut budget = MAX_ENTRIES;
        let mut partial = false;
        let mut pending = vec![Entry {
            path: root.to_owned(),
            depth: 0,
            directory: true,
        }];
        while let Some(entry) = pending.pop() {
            let depth = entry.depth;
            if entry.directory && !self.folded.contains(&entry.path) {
                if depth >= MAX_DEPTH || budget == 0 {
                    partial = true;
                } else if let Some(dir) = entry
                    .path
                    .symlink_metadata()
                    .ok()
                    .filter(|m| m.is_dir())
                    .and_then(|_| fs::read_dir(&entry.path).ok())
                {
                    let start = pending.len();
                    for child in dir {
                        if budget == 0 {
                            partial = true;
                            break;
                        }
                        budget -= 1;
                        let Ok((child, kind)) = child.and_then(|e| e.file_type().map(|k| (e, k)))
                        else {
                            partial = true;
                            continue;
                        };
                        if kind.is_file() || kind.is_dir() {
                            pending.push(Entry {
                                path: child.path(),
                                depth: depth + 1,
                                directory: kind.is_dir(),
                            });
                        }
                    }
                    // Pop directories first, then files, each in lexical order.
                    pending[start..].sort_by(|a, b| {
                        a.directory
                            .cmp(&b.directory)
                            .then_with(|| b.path.cmp(&a.path))
                    });
                } else {
                    partial = true;
                }
            }
            if depth != 0 {
                self.entries.push(entry);
            }
        }
        if let Some(index) = self
            .entries
            .iter()
            .position(|e| Some(&e.path) == selected.as_ref())
        {
            self.cursor = index;
            self.reading &= !self.entries[index].directory;
        } else {
            self.cursor = self.entries.iter().position(|e| !e.directory).unwrap_or(0);
            self.reading = false;
            self.scroll = 0;
        }
        partial
    }

    pub(super) fn selected_file(&self, root: &Path) -> Option<PathBuf> {
        let entry = self.entries.get(self.cursor)?;
        if entry.directory {
            return None;
        }
        checked_file(root, &entry.path)?;
        Some(entry.path.clone())
    }

    pub(super) fn key(&mut self, key: Key) -> bool {
        let key = key.shortcut();
        match key {
            Key::Esc | Key::Left if self.reading => self.reading = false,
            Key::Esc => return true,
            Key::Up | Key::Char('k') if self.reading => self.scroll = self.scroll.saturating_sub(1),
            Key::Down | Key::Char('j') if self.reading => {
                self.scroll = self.scroll.saturating_add(1)
            }
            Key::Up | Key::Down | Key::Char('j' | 'k') if !self.entries.is_empty() => {
                let prev = self.cursor;
                if matches!(key, Key::Up | Key::Char('k')) {
                    self.cursor = self.cursor.saturating_sub(1);
                } else {
                    self.cursor = (self.cursor + 1).min(self.entries.len() - 1);
                }
                if prev != self.cursor {
                    self.scroll = 0;
                }
            }
            Key::Enter | Key::Right | Key::Left if !self.reading => {
                if let Some(entry) = self.entries.get(self.cursor) {
                    if entry.directory {
                        if key == Key::Left
                            || (key == Key::Enter && !self.folded.contains(&entry.path))
                        {
                            self.folded.insert(entry.path.clone());
                        } else {
                            self.folded.remove(&entry.path);
                        }
                    } else if key != Key::Left {
                        self.reading = true;
                    }
                }
            }
            _ => {}
        }
        false
    }

    pub(super) fn lines(&mut self, root: &Path, width: usize, height: usize) -> Vec<String> {
        if width == 0 || height == 0 {
            return vec![];
        }
        let partial = self.scan(root);
        let fit = |s: &str| console::truncate_visible(s, width, "…");
        let Some(selected) = self.entries.get(self.cursor) else {
            return vec![fit(if partial {
                "Artifacts unavailable"
            } else {
                "No artifacts yet"
            })];
        };
        let wide = !self.reading && width >= 80;
        let tree_width = if wide { (width / 3).min(48) } else { width };
        let preview_width = if wide { width - tree_width - 3 } else { width };
        let rows = height - usize::from(height > 1);
        let start = self
            .cursor
            .saturating_sub(rows / 2)
            .min(self.entries.len().saturating_sub(rows));
        let preview = if !wide && !self.reading {
            VecDeque::new()
        } else if selected.directory {
            VecDeque::from(["Directory".into()])
        } else {
            contents(
                root,
                &selected.path,
                preview_width,
                rows,
                self.reading.then_some(&mut self.scroll),
            )
        };
        let mut lines = Vec::new();
        if height > 1 {
            let hint = if self.reading {
                "↑↓ Scroll  Esc Back"
            } else if selected.directory {
                "Enter Toggle"
            } else {
                "Enter Open"
            };
            let label = selected.path.strip_prefix(root).unwrap_or(&selected.path);
            let warning = if partial { "Partial tree  " } else { "" };
            lines.push(fit(&format!(
                "{warning}{hint}  {}",
                console::diagnostic_text(&label.to_string_lossy())
            )));
        }
        for row in 0..rows {
            let text = preview.get(row).map_or("", String::as_str);
            if self.reading {
                lines.push(text.to_owned());
                continue;
            }
            let mut line = String::new();
            if let Some(entry) = self.entries.get(start + row) {
                let cursor = if start + row == self.cursor {
                    "▶ "
                } else {
                    "  "
                };
                let indent = "  ".repeat((entry.depth - 1).min(tree_width / 4));
                let icon = if !entry.directory {
                    ""
                } else if self.folded.contains(&entry.path) {
                    "▸ "
                } else {
                    "▾ "
                };
                let name = console::diagnostic_text(
                    &entry.path.file_name().unwrap_or_default().to_string_lossy(),
                );
                line = console::truncate_visible(
                    &format!("{cursor}{indent}{icon}{name}"),
                    tree_width,
                    "…",
                );
            }
            if wide {
                line.push_str(
                    &" ".repeat(tree_width.saturating_sub(console::visible_width(&line))),
                );
                line.push_str(" │ ");
                line.push_str(text);
            }
            lines.push(line);
        }
        lines
    }
}

fn contents(
    root: &Path,
    path: &Path,
    width: usize,
    rows: usize,
    scroll: Option<&mut usize>,
) -> VecDeque<String> {
    let markdown = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    let mut json = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    let target = scroll.as_deref().copied().unwrap_or(0);
    let message = |text| VecDeque::from([console::truncate_visible(text, width, "…")]);
    let Some(mut file) = open_file(root, path) else {
        return message("Preview unavailable");
    };
    // Keep only the viewport, including when a live file shrinks under the cursor.
    let mut page = VecDeque::new();
    let mut skipped = 0;
    let mut push = |line| {
        if page.len() == rows {
            page.pop_front();
            skipped += 1;
        }
        page.push_back(line);
        page.len() == rows && skipped == target
    };
    let mut bytes = Vec::with_capacity(MAX_BYTES + 1);
    let mut row = String::new();
    let mut used = 0;
    loop {
        let remaining = MAX_BYTES + 1 - bytes.len();
        if file
            .by_ref()
            .take(remaining as u64)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return message("Preview unavailable");
        }
        let more = bytes.len() > MAX_BYTES;
        let chunk = &bytes[..bytes.len().min(MAX_BYTES)];
        let text = match std::str::from_utf8(chunk) {
            Ok(text) if !text.contains('\0') => text,
            Err(err) if more && err.error_len().is_none() && !chunk.contains(&0) => {
                std::str::from_utf8(&chunk[..err.valid_up_to()]).unwrap()
            }
            _ => return message("Binary or non-UTF-8 file"),
        };
        // Carry incomplete UTF-8 and a possible CRLF across chunk boundaries.
        let text = if more {
            text.strip_suffix('\r').unwrap_or(text)
        } else {
            text
        };
        if markdown {
            // Keep partial lines for the next chunk when reading a large document.
            let block = if more && scroll.is_some() {
                text.rfind('\n').map_or(text, |end| &text[..=end])
            } else {
                text
            };
            for line in console::live_markdown(block, width) {
                if push(line) {
                    return page;
                }
            }
            if more && scroll.is_some() {
                bytes.drain(..block.len());
                continue;
            }
        } else {
            // Never interpret the last chunk of a large file as a standalone value.
            let formatted = if json && !more {
                dfl::json::pretty_json(text, 8 * MAX_BYTES)
            } else {
                None
            };
            json = false;
            for part in formatted.as_deref().unwrap_or(text).split_inclusive('\n') {
                let line = part
                    .strip_suffix('\n')
                    .map(|s| s.strip_suffix('\r').unwrap_or(s));
                for ch in console::diagnostic_text(line.unwrap_or(part)).chars() {
                    let size = console::char_width(ch);
                    // Bound even a row consisting entirely of zero-width marks.
                    if (used + size > width && used > 0) || row.len() >= MAX_BYTES {
                        if push(std::mem::take(&mut row)) {
                            return page;
                        }
                        used = 0;
                    }
                    row.push(if size > width { '…' } else { ch });
                    used += size.min(width);
                }
                if line.is_some() {
                    if push(std::mem::take(&mut row)) {
                        return page;
                    }
                    used = 0;
                }
            }
        }
        if !more || scroll.is_none() {
            if !row.is_empty() && push(row) {
                return page;
            }
            if more {
                push(console::truncate_visible("… Preview truncated", width, "…"));
            }
            if let Some(scroll) = scroll {
                *scroll = skipped;
            }
            return if page.is_empty() {
                message("Empty file")
            } else {
                page
            };
        }
        bytes.drain(..text.len());
    }
}

fn checked_file(root: &Path, path: &Path) -> Option<fs::Metadata> {
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file()
        || path.canonicalize().ok()?
            != root
                .canonicalize()
                .ok()?
                .join(path.strip_prefix(root).ok()?)
    {
        return None;
    }
    Some(meta)
}

fn open_file(root: &Path, path: &Path) -> Option<File> {
    let _meta = checked_file(root, path)?;
    let file = File::open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().ok()?;
        if (opened.dev(), opened.ino()) != (_meta.dev(), _meta.ino()) {
            return None;
        }
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "dfl-artifacts-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn json_preview_and_reader_decode_strings_without_changing_values_or_source() {
        let Temp(ref root) = Temp::new();
        let path = root.join("decisions.JSON");
        let raw =
            r#"{"reason":"\u0414\u0430 \ud83d\ude00\n\u001b","ids":[123456789012345678901,{},[]]}"#;
        fs::write(&path, raw).unwrap();
        let mut scroll = 0;
        for mode in [None, Some(&mut scroll)] {
            let lines = contents(root, &path, 80, 10, mode);
            assert_eq!(lines[1], r#"  "reason": "Да 😀\n\u001b","#);
            assert_eq!(lines[3], "    123456789012345678901,");
            assert_eq!(lines[4], "    {},");
            assert_eq!(lines[5], "    []");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        let deep = format!(
            "{}{}0{}",
            "[".repeat(100),
            "0,".repeat(3000),
            "]".repeat(100)
        );
        fs::write(&path, deep).unwrap();
        assert_eq!(contents(root, &path, 4, 1, None)[0], "[[[[");
        let partial = r#"{"reason":"\u0414""#;
        fs::write(&path, partial).unwrap();
        assert_eq!(contents(root, &path, 80, 10, None)[0], partial);
        fs::write(&path, format!("{}[1,2]", "\n".repeat(MAX_BYTES))).unwrap();
        scroll = MAX_BYTES;
        assert_eq!(contents(root, &path, 80, 1, Some(&mut scroll))[0], "[1,2]");
    }

    #[test]
    fn markdown_in_preview_and_reader_but_not_plain_text() {
        let Temp(ref root) = Temp::new();
        let text = "# Report\n**summary**\n```\n**literal**\n```\n\x1b[2J";
        fs::write(root.join("report.MD"), text).unwrap();
        let mut browser = Artifacts::default();
        for reading in [false, true] {
            if reading {
                browser.key(Key::Enter);
            }
            let view = browser.lines(root, 100, 10).join("\n");
            assert!(view.contains("summary") && !view.contains("**summary**"));
            assert!(view.contains("**literal**") && !view.contains("\x1b[2J"));
        }
        fs::write(root.join("raw.txt"), text).unwrap();
        assert!(
            contents(root, &root.join("raw.txt"), 80, 10, None).contains(&"**summary**".to_owned())
        );
    }

    #[test]
    fn live_tree_keeps_selection_and_refreshes_preview() {
        let Temp(ref root) = Temp::new();
        let mut browser = Artifacts::default();
        assert!(browser.lines(root, 90, 5)[0].contains("No artifacts"));
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/b"), "first").unwrap();
        assert!(browser.lines(root, 90, 5).join(" ").contains("first"));
        fs::write(root.join("dir/a"), "other").unwrap();
        fs::write(root.join("dir/b"), "second").unwrap();
        assert!(browser.lines(root, 90, 5).join(" ").contains("second"));
        browser.key(Key::Up);
        assert!(browser.lines(root, 90, 5).join(" ").contains("other"));
        browser.key(Key::Up);
        browser.key(Key::Left);
        browser.lines(root, 90, 5);
        assert_eq!(browser.entries.len(), 1);
        browser.key(Key::Right);
        browser.lines(root, 90, 5);
        assert_eq!(browser.entries.len(), 3);
    }

    #[test]
    fn narrow_preview_scrolls_and_returns_to_tree() {
        let Temp(ref root) = Temp::new();
        fs::write(root.join("report"), "first\nsecond\nthird").unwrap();
        let mut browser = Artifacts::default();
        assert!(!browser.lines(root, 42, 3).join(" ").contains("first"));
        assert!(!browser.key(Key::Enter));
        assert_eq!(browser.lines(root, 42, 3)[1], "first");
        browser.key(Key::Down);
        assert_eq!(browser.lines(root, 42, 3)[2], "third");
        assert!(!browser.key(Key::Esc));
        assert!(browser.lines(root, 42, 3)[1].contains("report"));
        browser.key(Key::Right);
        for width in [1, 2, 80] {
            for row in browser.lines(root, width, 3) {
                assert!(console::visible_width(&row) <= width);
            }
        }
        assert!(!browser.key(Key::Left));
        assert!(browser.key(Key::Esc));
    }

    #[test]
    fn wide_reader_hides_tree_and_wraps_past_preview_limit() {
        let Temp(ref root) = Temp::new();
        let path = root.join("report");
        let text = format!("{}界\r\nlast", "x".repeat(MAX_BYTES - 1));
        fs::write(&path, text).unwrap();
        let mut browser = Artifacts::default();
        assert!(browser.lines(root, 128, 3)[1].contains("▶ report"));
        assert_eq!(browser.selected_file(root), Some(path.clone()));
        browser.key(Key::Enter);
        assert_eq!(browser.lines(root, 128, 3)[1], "x".repeat(128));
        for _ in 0..MAX_BYTES / 128 - 1 {
            browser.key(Key::Down);
        }
        let page = browser.lines(root, 128, 3);
        assert_eq!(page[1], "x".repeat(127));
        assert_eq!(page[2], "界");
        browser.key(Key::Down);
        assert_eq!(&browser.lines(root, 128, 3)[1..], &["界", "last"]);
        browser.key(Key::Down);
        assert_eq!(&browser.lines(root, 128, 3)[1..], &["界", "last"]);
        assert!(!browser.key(Key::Esc));
        assert!(browser.lines(root, 128, 3)[1].contains("▶ report"));
        fs::write(&path, "updated").unwrap();
        browser.key(Key::Enter);
        assert_eq!(browser.lines(root, 128, 3)[1], "updated");
        assert_eq!(browser.scroll, 0);
    }

    #[test]
    fn reader_handles_split_crlf_and_bounds_zero_width_rows() {
        let Temp(ref root) = Temp::new();
        let path = root.join("report");
        let marks = "\u{0301}".repeat(MAX_BYTES);
        fs::write(
            &path,
            format!("{}x\r\n{marks}\nend", "a\n".repeat(MAX_BYTES / 2 - 1)),
        )
        .unwrap();
        let mut scroll = MAX_BYTES / 2 - 1;
        let page = contents(root, &path, 100, 4, Some(&mut scroll));
        assert_eq!(page[0], "x");
        assert_eq!(page[1].len(), MAX_BYTES);
        assert_eq!(page[2].len(), MAX_BYTES);
        assert_eq!(page[3], "end");
    }

    #[cfg(unix)]
    #[test]
    fn editor_rechecks_stale_selection_and_rejects_symlinks() {
        use std::os::unix::fs::symlink;
        let Temp(ref root) = Temp::new();
        let dir = root.join("dir");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("report");
        fs::write(&path, "first").unwrap();
        let mut browser = Artifacts::default();
        assert!(browser.selected_file(root).is_none());
        browser.lines(root, 80, 5);
        browser.key(Key::Up);
        assert!(browser.selected_file(root).is_none());
        browser.key(Key::Down);
        assert_eq!(browser.selected_file(root), Some(path.clone()));
        fs::remove_file(&path).unwrap();
        assert!(browser.selected_file(root).is_none());
        fs::write(root.join("other"), "second").unwrap();
        symlink(root.join("other"), &path).unwrap();
        assert!(browser.selected_file(root).is_none());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "third").unwrap();
        fs::rename(&dir, root.join("moved")).unwrap();
        symlink(root.join("moved"), &dir).unwrap();
        assert!(browser.selected_file(root).is_none());
    }

    #[test]
    fn sanitizes_names_and_contents_and_bounds_preview() {
        let Temp(ref root) = Temp::new();
        let path = root.join("name\n\x1b[2J");
        fs::write(&path, "界\x1b[2J\x07\t\rtest").unwrap();
        let mut browser = Artifacts::default();
        for width in [0, 1, 25, 80, 100] {
            for row in browser.lines(root, width, 4) {
                assert!(!row.chars().any(char::is_control));
                assert!(console::visible_width(&row) <= width);
            }
        }
        fs::write(&path, b"abc\0def").unwrap();
        assert!(contents(root, &path, 60, 4, None)[0].contains("Binary"));
        fs::write(&path, "界".repeat(MAX_BYTES)).unwrap();
        let lines = contents(root, &path, 60, MAX_BYTES, None);
        assert!(lines[0].starts_with('界'));
        assert!(lines.back().unwrap().contains("truncated"));
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlink_files_directories_and_roots() {
        use std::os::unix::fs::symlink;
        let Temp(ref base) = Temp::new();
        let root = base.join("artifacts");
        fs::create_dir(&root).unwrap();
        fs::write(base.join("secret"), "outside").unwrap();
        symlink(base.join("secret"), root.join("file")).unwrap();
        symlink(base, root.join("dir")).unwrap();
        let mut browser = Artifacts::default();
        assert!(browser.lines(&root, 80, 5)[0].contains("No artifacts"));
        assert!(browser.lines(&root.join("dir"), 80, 5)[0].contains("unavailable"));
        assert!(open_file(&root, &root.join("dir/secret")).is_none());
    }
}
