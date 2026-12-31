use crate::tui::console;
use dfl::{
    adapters::pi::ToolReplay,
    json::{parse_json_line, Json},
};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

// Keep only the selected step, reflowing from the original log on resize.
#[derive(Default)]
pub(super) struct StepLog {
    path: PathBuf,
    width: usize,
    expanded: bool,
    pub(super) thinking: bool,
    has_thinking: bool,
    pending: Vec<String>,
    replay: ToolReplay,
    committed: usize,
    offset: u64,
    lines: Vec<String>,
    last_message: Option<LastMessage>,
}

struct LastMessage {
    start: usize,
    text: String,
    thinking: Vec<String>,
}

impl StepLog {
    pub fn load(&mut self, path: &Path, width: usize, expanded: bool) -> Option<()> {
        if !fs::symlink_metadata(path.parent()?).ok()?.is_dir() {
            return None;
        }
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        if self.path != path
            || self.width != width
            || self.expanded != expanded
            || self.offset > meta.len()
        {
            *self = Self {
                path: path.to_owned(),
                width,
                expanded,
                thinking: self.thinking,
                ..Self::default()
            };
        }
        if self.offset < meta.len() {
            let mut file = File::open(path).ok()?;
            file.seek(SeekFrom::Start(self.offset)).ok()?;
            self.lines.truncate(self.committed);
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).ok()? != 0 {
                // The live writer may still be appending this record.
                if !line.ends_with(b"\n") {
                    break;
                }
                self.offset += line.len() as u64;
                let event = std::str::from_utf8(&line).ok().and_then(parse_json_line);
                line.clear();
                let Some(event) = event else { continue };
                let parts = self.read_thinking(&event);
                if let Some((message, text)) = self.replay.event(&event, expanded) {
                    if message {
                        self.record_message(&text, parts);
                    } else {
                        self.last_message = None;
                        append_tool(&mut self.lines, &text, width);
                    }
                }
            }
            self.committed = self.lines.len();
            if self.thinking {
                for text in &self.pending {
                    append_thinking(&mut self.lines, text, width);
                }
            }
            for preview in self.replay.active() {
                append_tool(&mut self.lines, &preview, width);
            }
        }
        Some(())
    }

    pub(super) fn cached_lines(&self, answer: Option<&str>) -> Option<(&[String], &[String])> {
        if self.path.as_os_str().is_empty() {
            return None;
        }
        if let Some(last) = &self.last_message {
            if answer.is_some_and(|s| s.trim() == last.text.trim()) {
                return Some((&self.lines[..last.start], &last.thinking));
            }
        }
        Some((&self.lines, &[]))
    }

    pub(super) fn has_thinking(&self) -> bool {
        self.has_thinking || !self.pending.is_empty()
    }

    pub(super) fn toggle_thinking(&mut self) {
        self.thinking = !self.thinking;
        self.path.clear(); // Replay the selected log with the new visibility.
    }

    fn read_thinking<'a>(&mut self, event: &'a Json) -> Option<&'a [Json]> {
        let kind = event.get("type").and_then(Json::as_str);

        match kind {
            Some("message_update" | "message_end") => {
                let msg = event.get("message")?;
                if msg.get("role").and_then(Json::as_str) != Some("assistant") {
                    return None;
                }
                let parts = msg.get("content")?.as_array()?;
                // Pi updates contain snapshots, not additional completed blocks.
                self.pending.clear();
                if kind == Some("message_end") && self.expanded && self.thinking {
                    return Some(parts);
                }
                for text in parts.iter().filter_map(thinking_text) {
                    if kind == Some("message_end") {
                        self.record_thinking(text);
                    } else {
                        self.pending.push(text.to_owned());
                    }
                }
            }
            Some("item.completed") => {
                let item = event.get("item")?;
                if item.get("type").and_then(Json::as_str) == Some("reasoning") {
                    if let Some(text) = item.get("text").and_then(Json::as_str) {
                        self.record_thinking(text);
                    }
                }
            }
            _ => {}
        }
        None
    }

    fn record_message(&mut self, text: &str, parts: Option<&[Json]>) {
        let mut last = LastMessage {
            start: self.lines.len(),
            text: clean_message(text),
            thinking: Vec::new(),
        };
        if let Some(parts) = parts {
            // Keep adjacent text together for Markdown, splitting only at visible thoughts.
            let mut chunk = Vec::new();
            for part in parts {
                if let Some(thought) = thinking_text(part) {
                    append_message(&mut self.lines, &chunk.join("\n"), self.width);
                    chunk.clear();
                    let start = self.lines.len();
                    self.record_thinking(thought);
                    if start == last.start {
                        // Leading thoughts are already in the retained prefix.
                        last.start = self.lines.len();
                    } else {
                        last.thinking.extend_from_slice(&self.lines[start..]);
                    }
                } else if part.get("type").and_then(Json::as_str) == Some("text") {
                    if let Some(text) = part.get("text").and_then(Json::as_str) {
                        chunk.push(text);
                    }
                }
            }
            append_message(&mut self.lines, &chunk.join("\n"), self.width);
        } else if !last.text.trim().is_empty() {
            self.lines
                .extend(console::live_markdown(&last.text, self.width));
        }
        if !last.text.trim().is_empty() {
            self.last_message = Some(last);
        }
    }

    fn record_thinking(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.has_thinking = true;
            if self.thinking {
                self.last_message = None;
                append_thinking(&mut self.lines, text, self.width);
            }
        }
    }
}

fn thinking_text(part: &Json) -> Option<&str> {
    if part.get("type")?.as_str()? != "thinking"
        || part.get("redacted").and_then(Json::as_bool) == Some(true)
    {
        return None;
    }
    part.get("thinking")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

fn clean_message(text: &str) -> String {
    text.replace(|c: char| c.is_control() && c != '\n' && c != '\t', " ")
}

fn append_message(lines: &mut Vec<String>, text: &str, width: usize) {
    let text = clean_message(text);
    if !text.trim().is_empty() {
        lines.extend(console::live_markdown(&text, width));
    }
}

fn append_thinking(lines: &mut Vec<String>, text: &str, width: usize) {
    let style = |s: &str| console::dim(&console::magenta(s));
    lines.push(style("◇ thinking"));
    for line in text.lines() {
        let clean = line.replace(char::is_control, " ");
        for row in console::wrap_visible_words(&clean, width.saturating_sub(2).max(1)) {
            lines.push(style(&format!("│ {row}")));
        }
    }
}

fn append_tool(lines: &mut Vec<String>, block: &str, width: usize) {
    for line in console::replay_tool_block(block).lines() {
        lines.extend(console::wrap_visible_words(line, width));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    impl StepLog {
        fn lines(
            &mut self,
            path: &Path,
            width: usize,
            expanded: bool,
            answer: Option<&str>,
        ) -> Option<Vec<String>> {
            self.load(path, width, expanded)?;
            let (events, thoughts) = self.cached_lines(answer)?;
            Some([events, thoughts].concat())
        }
    }

    #[test]
    fn interleaved_pi_message_keeps_thinking_when_answer_is_suppressed() {
        let dir = std::env::temp_dir().join(format!("dfl-interleaved-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        fs::write(&path, br#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"before"},{"type":"thinking","thinking":"middle"},{"type":"text","text":"after"},{"type":"thinking","thinking":"last thought"}]}}
"#).unwrap();
        let mut log = StepLog::default();
        let hidden = log.lines(&path, 80, true, None).unwrap().join("\n");
        assert!(!hidden.contains("middle"));
        log.toggle_thinking();
        let shown = log.lines(&path, 80, true, None).unwrap().join("\n");
        let positions =
            ["before", "middle", "after", "last thought"].map(|s| shown.find(s).unwrap());
        assert!(positions.windows(2).all(|p| p[0] < p[1]), "{shown}");
        let suppressed = log.lines(&path, 80, true, Some("before\nafter")).unwrap();
        assert_eq!(suppressed, log.lines(&path, 80, false, None).unwrap());
        let thoughts = suppressed.join("\n");
        assert!(thoughts.contains("middle") && thoughts.contains("last thought"));
        assert!(!thoughts.contains("before") && !thoughts.contains("after"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parallel_calls_keep_their_arguments_and_replace_previews() {
        let mut replay = ToolReplay::default();
        for (id, path) in [("a", "one"), ("b", "two")] {
            let start = format!(
                r#"{{"type":"tool_execution_start","toolName":"read","toolCallId":"{id}","args":{{"path":"{path}"}}}}"#
            );
            replay.event(&parse_json_line(&start).unwrap(), false);
        }
        assert_eq!(replay.active().count(), 2);
        let end =
            parse_json_line(r#"{"type":"tool_execution_end","toolName":"read","toolCallId":"b"}"#)
                .unwrap();
        let (_, block) = replay.event(&end, false).unwrap();
        assert!(block.contains("two") && !block.contains("one"));
        assert_eq!(replay.active().count(), 1);
        assert!(replay.active().next().unwrap().contains("one"));
    }

    #[test]
    fn follows_complete_events_and_omits_prompts_and_duplicate_answer() {
        let dir = std::env::temp_dir().join(format!("dfl-log-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut log = StepLog::default();
        file.write_all(br#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"secret"}]}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"**working**"}]}}
{"type":"tool_execution_start","toolName":"read","args":{"path":"file.txt"}}
{"type":"tool_execution_end","toolName":"read","result":{"content":[{"type":"text","text":"data\u001b[2J"}]}}
{"type":"item.started","item":{"type":"command_execution","command":"echo test"}}
{"type":"item.completed","item":{"type":"command_execution","exit_code":1,"aggregated_output":"failure"}}
{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}"#).unwrap();
        let compact = log.lines(&path, 80, false, None).unwrap().join("\n");
        assert!(
            compact.contains("read file.txt") && compact.contains("bash echo test"),
            "{compact}"
        );
        assert!(!compact.contains("working") && !compact.contains("data"));
        let lines = log.lines(&path, 80, true, None).unwrap().join("\n");
        assert!(!lines.contains("**working**") && !lines.contains("path="));
        assert!(lines.contains("working") && lines.contains("file.txt") && lines.contains("data"));
        assert!(lines.contains("echo test") && lines.contains("bash") && lines.contains("failure"));
        assert!(!lines.contains("secret") && !lines.contains('\x1b') && !lines.contains("answer"));
        writeln!(file).unwrap();
        assert_eq!(
            log.lines(&path, 80, true, None).unwrap().last().unwrap(),
            "answer"
        );
        assert_eq!(
            log.lines(&path, 80, true, Some("answer"))
                .unwrap()
                .join("\n"),
            lines
        );
        assert!(!log
            .lines(&path, 10, true, Some("answer"))
            .unwrap()
            .join("\n")
            .contains("answer"));
        file.write_all(&[0xe2]).unwrap();
        assert_eq!(
            log.lines(&path, 80, true, Some("answer"))
                .unwrap()
                .join("\n"),
            lines
        );
        fs::remove_file(&path).unwrap();
        assert!(log.lines(&path, 80, true, None).is_none());
        fs::remove_dir(dir).unwrap();
    }
}
