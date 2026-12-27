use crate::tui::console;
use dfl::{adapters::pi::ToolReplay, json::parse_json_line};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

// Keep only the selected step, reflowing from the original log on resize.
#[derive(Default)]
pub(super) struct StepLog {
    path: PathBuf,
    width: usize,
    expanded: bool,
    replay: ToolReplay,
    committed: usize,
    offset: u64,
    lines: Vec<String>,
    last_message: Option<(usize, String)>,
}

impl StepLog {
    pub fn lines(
        &mut self,
        path: &Path,
        width: usize,
        expanded: bool,
        answer: Option<&str>,
    ) -> Option<&[String]> {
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
                if let Some((message, text)) = std::str::from_utf8(&line)
                    .ok()
                    .and_then(parse_json_line)
                    .as_ref()
                    .and_then(|event| self.replay.event(event, expanded))
                {
                    if message {
                        let text = text
                            .chars()
                            .map(|c| {
                                if c.is_control() && c != '\n' && c != '\t' {
                                    ' '
                                } else {
                                    c
                                }
                            })
                            .collect::<String>();
                        if !text.trim().is_empty() {
                            let start = self.lines.len();
                            self.lines.extend(console::live_markdown(&text, width));
                            self.last_message = Some((start, text));
                        }
                    } else {
                        self.last_message = None;
                        append_tool(&mut self.lines, &text, width);
                    }
                }
                line.clear();
            }
            self.committed = self.lines.len();
            for preview in self.replay.active() {
                append_tool(&mut self.lines, &preview, width);
            }
        }
        let end = match &self.last_message {
            Some((start, text)) if answer.is_some_and(|s| s.trim() == text.trim()) => *start,
            _ => self.lines.len(),
        };
        Some(&self.lines[..end])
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
