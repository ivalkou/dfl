//! Index Git's --no-renames patch once. Layout only the selected file, without
//! another Git invocation, and bound the work for generated files.
use crate::tui::console;

pub(super) fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

// Git uses these short escapes for consecutive control bytes 7 through 13.
const CONTROL_ESCAPES: &[u8] = b"abtnvfr";

// With --no-renames both sides have the same path, even for adds and deletes.
// Splitting in the middle also handles literal " b/" in an unquoted filename.
fn path(header: &str) -> String {
    let left = header.get(..header.len() / 2).unwrap_or(header);
    let Some(quoted) = left.strip_prefix("\"a/").and_then(|s| s.strip_suffix('"')) else {
        return left.strip_prefix("a/").unwrap_or(left).to_owned();
    };
    // Git C-quotes controls and, by default, non-ASCII bytes (in octal).
    let mut bytes = quoted.bytes().peekable();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            match bytes.peek() {
                Some(b'0'..=b'3') => {
                    let octal: String = bytes.by_ref().take(3).map(char::from).collect();
                    out.push(u8::from_str_radix(&octal, 8).unwrap_or(b'?'));
                    continue;
                }
                Some(b'"' | b'\\') => {
                    out.push(bytes.next().unwrap());
                    continue;
                }
                Some(c) => {
                    if let Some(i) = CONTROL_ESCAPES.iter().position(|escape| escape == c) {
                        bytes.next();
                        out.push(7 + i as u8);
                        continue;
                    }
                }
                None => {}
            }
        }
        out.push(b);
    }
    String::from_utf8_lossy(&out).into_owned()
}

// Keep Git's short control escapes visible without sending controls to the terminal.
fn display_name(path: &str) -> String {
    let mut name = String::new();
    for c in path.chars() {
        match c {
            '\x07'..='\x0d' => {
                name.push('\\');
                name.push(CONTROL_ESCAPES[c as usize - 7] as char);
            }
            c if c.is_control() => name.push(' '),
            c => name.push(c),
        }
    }
    name
}

pub(super) struct File {
    pub path: String,
    pub name: String,
    pub status: char,
    pub added: usize,
    pub removed: usize,
    start: usize,
}

#[derive(Default)]
pub(super) struct Patch {
    pub files: Vec<File>,
    pub summary: String,
    pub error: Option<String>,
    pub raw: String,
}

#[derive(Default)]
pub(super) struct Layout {
    pub rows: Vec<String>,
    // First wrapped row of each visible source line.
    pub starts: Vec<usize>,
}

impl Patch {
    pub fn unavailable(message: &str) -> Self {
        Self {
            summary: "Diff unavailable".into(),
            error: Some(plain(message)),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.error.is_none() && self.raw.is_empty() && self.files.is_empty()
    }

    pub fn parse(raw: String) -> Self {
        let mut files = Vec::new();
        let mut offset = 0;
        let mut hunk = false;
        let (mut added, mut removed) = (0, 0);
        for line in raw.split_inclusive('\n') {
            offset += line.len();
            if let Some(header) = line.strip_prefix("diff --git ") {
                let path = path(header.trim_end_matches('\n'));
                files.push(File {
                    name: display_name(&path),
                    path,
                    status: 'M',
                    added: 0,
                    removed: 0,
                    start: offset,
                });
                hunk = false;
            } else if let Some(file) = files.last_mut() {
                if line.starts_with("new file mode ") {
                    file.status = 'A';
                } else if line.starts_with("deleted file mode ") {
                    file.status = 'D';
                } else if line.starts_with("@@ ") {
                    hunk = true;
                } else if hunk && line.starts_with('+') {
                    file.added += 1;
                    added += 1;
                } else if hunk && line.starts_with('-') {
                    file.removed += 1;
                    removed += 1;
                }
            }
        }
        let n = files.len();
        let mut patch = Self {
            files,
            raw,
            ..Self::default()
        };
        if patch.is_empty() {
            patch.summary = "No changes".into();
        } else if n == 0 {
            return Self {
                raw: patch.raw,
                ..Self::unavailable("Cannot identify files in the diff")
            };
        } else {
            let unit = if n == 1 { "file" } else { "files" };
            patch.summary = format!("{n} {unit}  +{added} -{removed}");
        }
        patch
    }

    pub fn layout(&self, index: usize, width: usize) -> Layout {
        let mut layout = Layout::default();
        let rows = &mut layout.rows;
        let mut hunk = false;
        let mut remaining = 2 * 1024 * 1024;
        for line in self.raw[self.files[index].start..].lines() {
            if line.starts_with("diff --git ") {
                break;
            }
            if line.starts_with("@@ ") {
                hunk = true;
            } else if !hunk
                && (line.starts_with("index ")
                    || line.starts_with("--- ")
                    || line.starts_with("+++ "))
            {
                continue;
            }
            let color: fn(&str) -> String = if line.starts_with("@@ ") {
                console::cyan
            } else if hunk && line.starts_with('+') {
                console::green
            } else if hunk && line.starts_with('-') {
                console::red
            } else if !hunk || line.starts_with('\\') {
                console::dim
            } else {
                str::to_owned
            };
            layout.starts.push(rows.len());
            if rows.len() >= 20_000 || line.len() > 64 * 1024 || line.len() > remaining {
                rows.push("Preview truncated. Use dfl diff for the full patch.".into());
                break;
            }
            remaining -= line.len();
            let text = plain(&line.replace('\t', "    "));
            // Hard wrap without repeating indentation on continuation lines.
            let mut start = 0;
            let mut used = 0;
            for (i, c) in text.char_indices() {
                let size = console::char_width(c);
                if used > 0 && used + size > width {
                    rows.push(color(&text[start..i]));
                    if rows.len() == 20_000 {
                        rows.push("Preview truncated. Use dfl diff for the full patch.".into());
                        return layout;
                    }
                    start = i;
                    used = 0;
                }
                used += size;
            }
            rows.push(color(&text[start..]));
        }
        layout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_paths_preserve_controls_and_distinguish_literal_escapes() {
        let quoted = r#"\303\251 file\a\b\t\n\v\f\r\033\"\\n"#;
        let patch = Patch::parse(format!(
            "diff --git \"a/{quoted}\" \"b/{quoted}\"\ndiff --git a/文 b/x  b/文 b/x \n"
        ));
        let file = &patch.files[0];
        assert_eq!(file.path, "é file\x07\x08\t\n\x0b\x0c\r\x1b\"\\n");
        assert_eq!(file.name, r#"é file\a\b\t\n\v\f\r "\n"#);
        assert_eq!(patch.files[1].path, "文 b/x ");
        assert_eq!(patch.files[1].name, "文 b/x ");
    }

    #[test]
    fn git_paths_counts_and_safe_single_file_layout() {
        let patch = Patch::parse(concat!(
            "diff --git a/a b/a b/a b/a\n--- a/a b/a\n+++ b/a b/a\n@@ -1 +1 @@\n--- old\n+++ new\n",
            "diff --git \"a/\\303\\251 file\" \"b/\\303\\251 file\"\nnew file mode 100644\n@@ -0,0 +1 @@\n+hello\x1b[2J\tworld\x07\n",
            "diff --git a/文 b/文\ndeleted file mode 100644\nBinary files a/文 and /dev/null differ\n"
        ).into());
        assert_eq!(patch.summary, "3 files  +2 -1");
        let files = patch
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.status, f.added, f.removed))
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                ("a b/a", 'M', 1, 1),
                ("é file", 'A', 1, 0),
                ("文", 'D', 0, 0)
            ]
        );
        let rows = patch.layout(1, 12).rows;
        assert!(rows.iter().all(|l| console::visible_width(l) <= 12));
        let text = rows.join("\n");
        assert!(text.contains("hello") && !text.contains("old") && !text.contains("Binary"));
        assert!(!text.contains("\x1b[2J") && !text.contains(['\t', '\x07']));
        assert!(patch.layout(2, 60).rows.join("\n").contains("Binary files"));
    }
}
