use crate::tui::{console, history::summary_limit};
use dfl::{
    adapters::pi::{extract_tool_result_text, ToolReplay},
    json::{parse_json_line, Json},
};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

// Keep only the selected step, reflowing from the original log on resize.
#[derive(Default)]
pub(super) struct StepLog {
    path: PathBuf,
    width: usize,
    expanded: bool,
    pub(super) thinking: bool,
    has_thinking: bool,
    pending: Vec<Preview>,
    replay: ToolReplay,
    committed: usize,
    limit: u64,
    offset: u64,
    lines: Vec<String>,
    last_message: Option<LastMessage>,
}

// Retain a UTF-8 tail per in-flight item, never a copy of every update.
const PREVIEW_BYTES: usize = 16 * 1024;
const PREVIEW_COUNT: usize = 32;

#[derive(PartialEq)]
enum Source {
    Pi(u64),
    Codex(String),
    Tool(String),
}

struct Preview {
    source: Source,
    thinking: bool,
    text: String,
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
        let limit = summary_limit(path, meta.len())?;
        let end = meta.len().min(limit);
        if self.path != path
            || self.width != width
            || self.expanded != expanded
            || self.limit != limit
            || self.offset > end
        {
            *self = Self {
                path: path.to_owned(),
                width,
                expanded,
                limit,
                thinking: self.thinking,
                ..Self::default()
            };
        }
        if self.offset < end {
            let mut file = File::open(path).ok()?;
            file.seek(SeekFrom::Start(self.offset)).ok()?;
            self.lines.truncate(self.committed);
            let mut reader = BufReader::new(file.take(end - self.offset));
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
                let parts = self.update_previews(&event);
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
            for preview in &self.pending {
                if matches!(preview.source, Source::Tool(_)) || preview.text.trim().is_empty() {
                    continue;
                }
                if !preview.thinking {
                    append_message(&mut self.lines, &preview.text, width);
                } else if self.thinking {
                    append_thinking(&mut self.lines, &preview.text, width);
                }
            }
            for (id, header) in self.replay.active_with_ids() {
                append_tool(&mut self.lines, &header, width);
                if let Some(output) = self
                    .pending
                    .iter()
                    .find(|p| matches!(&p.source, Source::Tool(key) if key == id))
                {
                    for row in output.text.lines() {
                        let row = row.replace(char::is_control, " ");
                        self.lines
                            .extend(console::wrap_visible_words(&format!("│ {row}"), width));
                    }
                }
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
        self.has_thinking
            || self
                .pending
                .iter()
                .any(|p| p.thinking && !p.text.trim().is_empty())
    }

    pub(super) fn toggle_thinking(&mut self) {
        self.thinking = !self.thinking;
        self.path.clear(); // Replay the selected log with the new visibility.
    }

    fn preview(&mut self, source: Source, thinking: bool, text: &str, snapshot: bool) {
        if matches!(&source, Source::Codex(id) | Source::Tool(id) if id.len() > PREVIEW_BYTES) {
            return;
        }
        let index = self
            .pending
            .iter()
            .position(|p| p.source == source && p.thinking == thinking)
            .unwrap_or_else(|| {
                if self.pending.len() == PREVIEW_COUNT {
                    self.pending.remove(0);
                }
                self.pending.push(Preview {
                    source,
                    thinking,
                    text: String::new(),
                });
                self.pending.len() - 1
            });
        let buffer = &mut self.pending[index].text;
        if snapshot || text.len() >= PREVIEW_BYTES {
            buffer.clear();
        }
        let tail = |s: &str, limit: usize| {
            let mut start = s.len().saturating_sub(limit);
            while !s.is_char_boundary(start) {
                start += 1;
            }
            start
        };
        let text = &text[tail(text, PREVIEW_BYTES)..];
        buffer.drain(..tail(buffer, PREVIEW_BYTES - text.len()));
        buffer.push_str(text);
    }

    fn update_previews<'a>(&mut self, event: &'a Json) -> Option<&'a [Json]> {
        let kind = event.get("type")?.as_str()?;
        match kind {
            "message_update" | "message_end" => {
                let msg = event.get("message");
                if msg.is_some_and(|m| m.get("role").and_then(Json::as_str) != Some("assistant")) {
                    return None;
                }
                let parts = msg
                    .and_then(|m| m.get("content"))
                    .and_then(Json::as_array)
                    .unwrap_or_default();
                if kind == "message_end" || !parts.is_empty() {
                    self.pending.retain(|p| !matches!(p.source, Source::Pi(_)));
                }
                if kind == "message_end" {
                    if self.expanded && self.thinking {
                        return Some(parts);
                    }
                    for text in parts.iter().filter_map(thinking_text) {
                        self.record_thinking(text);
                    }
                } else if !parts.is_empty() {
                    // A cumulative Pi snapshot already includes the current delta.
                    for (i, part) in parts.iter().enumerate() {
                        if let Some(text) = thinking_text(part) {
                            self.preview(Source::Pi(i as u64), true, text, true);
                        } else if part.get("type").and_then(Json::as_str) == Some("text") {
                            if let Some(text) = part.get("text").and_then(Json::as_str) {
                                self.preview(Source::Pi(i as u64), false, text, true);
                            }
                        }
                    }
                } else {
                    let update = event.get("assistantMessageEvent")?;
                    if update.get("redacted").and_then(Json::as_bool) == Some(true) {
                        return None;
                    }
                    let thinking = match update.get("type")?.as_str()? {
                        "thinking_delta" => true,
                        "text_delta" => false,
                        _ => return None,
                    };
                    let index = update
                        .get("contentIndex")
                        .and_then(Json::as_u64)
                        .unwrap_or(0);
                    self.preview(
                        Source::Pi(index),
                        thinking,
                        update.get("delta")?.as_str()?,
                        false,
                    );
                }
            }
            "tool_execution_update" | "tool_execution_end" if self.expanded => {
                let id = event
                    .get("toolCallId")
                    .or_else(|| event.get("toolName"))?
                    .as_str()?;
                let source = Source::Tool(id.to_owned());
                if kind == "tool_execution_end" {
                    self.pending.retain(|p| p.source != source);
                } else {
                    self.preview(
                        source,
                        false,
                        &extract_tool_result_text(event.get("partialResult")?),
                        true,
                    );
                }
            }
            "item.delta" | "item.completed" => {
                let item = event.get("item")?;
                let ty = item.get("type")?.as_str()?;
                if let Some(id) = item.get("id").and_then(Json::as_str) {
                    let source = match ty {
                        "agent_message" | "reasoning" => Source::Codex(id.to_owned()),
                        "command_execution" if self.expanded => Source::Tool(id.to_owned()),
                        _ => return None,
                    };
                    if kind == "item.delta" {
                        self.preview(
                            source,
                            ty == "reasoning",
                            event.get("delta")?.as_str()?,
                            false,
                        );
                    } else {
                        self.pending.retain(|p| p.source != source);
                    }
                }
                if kind == "item.completed" && ty == "reasoning" {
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
    fn live_deltas_are_replaced_by_snapshots_and_completions() {
        let dir = std::env::temp_dir().join(format!("dfl-deltas-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        let mut file = File::create(&path).unwrap();
        file.write_all(br#"{"type":"item.delta","item":{"id":"a","type":"agent_message"},"delta":"co"}
{"type":"item.delta","item":{"id":"b","type":"reasoning"},"delta":"summary"}
{"type":"item.delta","item":{"id":"a","type":"agent_message"},"delta":"dex"}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"thought"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"hel"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"lo"}}
"#).unwrap();
        let mut log = StepLog::default();
        let hidden = log.lines(&path, 80, false, None).unwrap().join("\n");
        assert!(hidden.contains("codex") && hidden.contains("hello"));
        assert!(log.has_thinking() && !hidden.contains("summary") && !hidden.contains("thought"));
        log.toggle_thinking();
        let shown = log.lines(&path, 80, true, None).unwrap().join("\n");
        assert!(shown.contains("summary") && shown.contains("thought"));
        file.write_all(br#"{"type":"message_update","message":{"role":"assistant","content":[{"type":"thinking","redacted":true,"thinking":"private"},{"type":"text","text":"hello!"}]},"assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"!"}}
{"type":"item.completed","item":{"id":"b","type":"reasoning","text":"summary"}}
{"type":"item.completed","item":{"id":"a","type":"agent_message","text":"codex"}}
"#).unwrap();
        let snapshot = log.lines(&path, 80, true, None).unwrap().join("\n");
        for text in ["hello", "!", "summary", "codex"] {
            assert_eq!(snapshot.matches(text).count(), 1, "{snapshot}");
        }
        assert!(!snapshot.contains("private") && !snapshot.contains("thought"));
        file.write_all(br#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello!"}]}}
"#).unwrap();
        assert!(!log
            .lines(&path, 80, true, Some("hello!"))
            .unwrap()
            .join("\n")
            .contains("hello"));
        assert!(log.pending.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expanded_tool_previews_follow_their_calls_until_completion() {
        let dir = std::env::temp_dir().join(format!("dfl-partial-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        let mut file = File::create(&path).unwrap();
        file.write_all(br#"{"type":"item.started","item":{"id":"a","type":"command_execution","command":"first"}}
{"type":"tool_execution_start","toolCallId":"b","toolName":"bash","args":{"command":"second"}}
{"type":"tool_execution_update","toolCallId":"b","partialResult":{"text":"stale"}}
{"type":"item.delta","item":{"id":"a","type":"command_execution"},"delta":"stream"}
{"type":"tool_execution_update","toolCallId":"b","partialResult":{"content":[{"type":"text","text":"latest\u001b[2J"}]}}
{"type":"item.delta","item":{"id":"a","type":"command_execution"},"delta":"ing"}
"#).unwrap();
        let mut log = StepLog::default();
        let compact = log.lines(&path, 80, false, None).unwrap().join("\n");
        assert!(!compact.contains("streaming") && !compact.contains("latest"));
        let live = log.lines(&path, 80, true, None).unwrap().join("\n");
        let order = ["first", "streaming", "second", "latest"].map(|s| live.find(s).unwrap());
        assert!(order.windows(2).all(|p| p[0] < p[1]), "{live}");
        assert!(!live.contains("stale") && !live.contains("\x1b[2J"));
        file.write_all(br#"{"type":"tool_execution_end","toolCallId":"b","toolName":"bash","result":{"text":"latest"}}
{"type":"item.completed","item":{"id":"a","type":"command_execution","exit_code":0,"aggregated_output":"streaming"}}
"#).unwrap();
        let done = log.lines(&path, 80, true, None).unwrap().join("\n");
        assert_eq!(done.matches("latest").count(), 1);
        assert_eq!(done.matches("streaming").count(), 1);
        assert!(log.pending.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn previews_keep_bounded_utf8_tails() {
        let mut log = StepLog::default();
        for i in 0..=PREVIEW_COUNT {
            log.preview(
                Source::Pi(i as u64),
                false,
                &"界".repeat(PREVIEW_BYTES),
                false,
            );
            log.preview(Source::Pi(i as u64), false, "end", false);
        }
        assert_eq!(log.pending.len(), PREVIEW_COUNT);
        for p in log.pending {
            assert!(p.text.len() <= PREVIEW_BYTES && p.text.ends_with("界end"));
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
    fn codex_completions_without_starts_show_results_only_when_expanded() {
        for (event, summary) in [
            (
                r#"{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"lookup","result":{"content":[{"type":"text","text":"reply-body"}]}}}"#,
                "lookup",
            ),
            (
                r#"{"type":"item.completed","item":{"type":"dynamic_tool_call","tool":"inspect","aggregated_output":"reply-body"}}"#,
                "inspect",
            ),
            (
                r#"{"type":"item.completed","item":{"type":"dynamic_tool_call","tool":"inspect","aggregated_output":null,"result":"reply-body"}}"#,
                "inspect",
            ),
            (
                r#"{"type":"item.completed","item":{"type":"web_search","query":"needle","result":"reply-body"}}"#,
                r#"web_search query="needle""#,
            ),
            (
                r#"{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"lookup","arguments":{"result":"input"},"result":"reply-body"}}"#,
                r#"lookup result="input""#,
            ),
            (
                r#"{"type":"item.completed","item":{"type":"command_execution","command":"cargo check","exit_code":0,"aggregated_output":"reply-body"}}"#,
                "bash cargo check",
            ),
            (
                r#"{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"read","path":"notes.txt","offset":2,"limit":3,"result":"reply-body"}}"#,
                "read notes.txt:2-4",
            ),
        ] {
            let event = parse_json_line(event).unwrap();
            let (_, compact) = ToolReplay::default().event(&event, false).unwrap();
            assert!(compact.contains(summary), "{compact}");
            assert!(!compact.contains("reply-body"), "{compact}");
            let (_, expanded) = ToolReplay::default().event(&event, true).unwrap();
            assert_eq!(expanded.matches("reply-body").count(), 1, "{expanded}");
        }
    }

    #[test]
    fn pi_details_shorten_only_workspace_paths_until_expanded() {
        let dir = std::env::temp_dir().join(format!("dfl-pi-paths-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("001-agent.jsonl");
        fs::write(&path, br#"{"type":"session","cwd":"/repo"}
{"type":"tool_execution_start","toolCallId":"a","toolName":"read","args":{"path":"/repo/src/main.rs"}}
{"type":"tool_execution_end","toolCallId":"a","toolName":"read"}
{"type":"tool_execution_start","toolCallId":"b","toolName":"edit","args":{"path":"/repo-other/file.rs"}}
{"type":"tool_execution_end","toolCallId":"b","toolName":"edit"}
"#).unwrap();
        let mut log = StepLog::default();
        for expanded in [false, true, false] {
            let text = log.lines(&path, 120, expanded, None).unwrap().join("\n");
            assert!(text.contains("src/main.rs"), "{text}");
            assert_eq!(text.contains("/repo/src/main.rs"), expanded, "{text}");
            assert!(text.contains("/repo-other/file.rs"), "{text}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_compact_replay_keeps_relative_previews_until_completion() {
        for (fields, label, original) in [
            (
                r#""type":"command_execution","command":"cat notes.txt","command_action":{"type":"read","path":"/repo/notes.txt"}"#,
                "read",
                "cat notes.txt",
            ),
            (
                r#""type":"file_change","changes":[{"path":"/repo/notes.txt"}]"#,
                "edit",
                "/repo/notes.txt",
            ),
        ] {
            let start = parse_json_line(&format!(
                r#"{{"type":"item.started","item":{{"id":"c","display_root":"/repo",{fields}}}}}"#
            ))
            .unwrap();
            let kind = start
                .get("item")
                .unwrap()
                .get("type")
                .unwrap()
                .as_str()
                .unwrap();
            let end = parse_json_line(&format!(
                r#"{{"type":"item.completed","item":{{"id":"c","type":"{kind}"}}}}"#
            ))
            .unwrap();
            for expanded in [false, true] {
                let mut replay = ToolReplay::default();
                replay.event(&start, expanded);
                let active = replay.active().next().unwrap();
                let (_, done) = replay.event(&end, expanded).unwrap();
                if expanded {
                    assert!(done.contains(original), "{done}");
                } else {
                    for block in [active, done] {
                        assert!(
                            block.contains(label) && block.contains("notes.txt"),
                            "{block}"
                        );
                        assert!(
                            !block.contains("/repo/") && !block.contains(original),
                            "{block}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn codex_item_inputs_keep_structured_fields_without_result_bodies() {
        for (kind, inputs, expected) in [
            (
                "file_change",
                r#""changes":[{"path":"one.rs","kind":"update","diff":"private-diff"},{"path":"two.rs","kind":"add"}]"#,
                &["changes", "one.rs", "update", "two.rs", "add"][..],
            ),
            (
                "web_search",
                r#""query":"needle","action":{"type":"find_in_page","pattern":"phrase","url":"example.org"}"#,
                &["needle", "find_in_page", "phrase", "example.org"][..],
            ),
            (
                "collab_tool_call",
                r#""tool":"send_input","receiver_thread_ids":["worker-a","worker-b"],"prompt":"check docs","agents_states":{"worker-a":"private-state"}"#,
                &["send_input", "worker-a", "worker-b", "check docs"][..],
            ),
            (
                "image_view",
                r#""arguments":null,"path":"plot.png""#,
                &["plot.png"][..],
            ),
        ] {
            let event = |phase: &str, fields: &str| {
                parse_json_line(&format!(
                    r#"{{"type":"item.{phase}","item":{{"id":"a","type":"{kind}",{fields}}}}}"#
                ))
                .unwrap()
            };
            let result = r#""result":"reply-body""#;
            let start = event("started", inputs);
            let preview = event("started", r#""status":"in_progress""#);
            let end = event("completed", result);
            let single = event("completed", &format!("{inputs},{result}"));
            for expanded in [false, true] {
                for (initial, completion) in [
                    (Some(&start), &end),
                    (Some(&preview), &single),
                    (None, &single),
                ] {
                    let mut replay = ToolReplay::default();
                    if let Some(initial) = initial {
                        assert!(replay.event(initial, expanded).is_none());
                    }
                    let (_, block) = replay.event(completion, expanded).unwrap();
                    for field in expected {
                        assert!(block.contains(*field), "{block}");
                    }
                    assert!(!block.contains("private-"), "{block}");
                    assert_eq!(
                        block.matches("reply-body").count(),
                        usize::from(expanded),
                        "{block}"
                    );
                }
            }
        }
    }

    #[test]
    fn paired_codex_calls_fill_missing_inputs_without_replacing_start_values() {
        for (kind, initial, completion, expected) in [
            (
                "command_execution",
                r#""status":"in_progress""#,
                r#""command":"cargo check","aggregated_output":"reply-body""#,
                &["bash", "cargo check"][..],
            ),
            (
                "web_search",
                r#""query":"needle""#,
                r#""action":{"type":"find_in_page","pattern":"phrase","url":"example.org","result":"private-result"},"result":"reply-body""#,
                &["needle", "find_in_page", "phrase", "example.org"][..],
            ),
            (
                "mcp_tool_call",
                r#""tool":"lookup","arguments":{"query":"needle"}"#,
                r#""tool":"lookup","arguments":{"query":"replacement","limit":5},"result":"reply-body""#,
                &["lookup", "needle", "limit", "5"][..],
            ),
            (
                "mcp_tool_call",
                r#""tool":"read","path":"notes.txt","offset":2"#,
                r#""tool":"read","limit":3,"result":"reply-body""#,
                &["read", "notes.txt:2-4"][..],
            ),
            (
                "mcp_tool_call",
                r#""tool":"read","path":"notes.txt","offset":2"#,
                r#""limit":3,"result":"reply-body""#,
                &["read", "notes.txt:2-4"][..],
            ),
            (
                "dynamic_tool_call",
                r#""tool":"read","path":"notes.txt","offset":2"#,
                r#""limit":3,"result":"reply-body""#,
                &["read", "notes.txt:2-4"][..],
            ),
        ] {
            let event = |phase: &str, fields: &str| {
                parse_json_line(&format!(
                    r#"{{"type":"item.{phase}","item":{{"id":"a","type":"{kind}",{fields}}}}}"#
                ))
                .unwrap()
            };
            let start = event("started", initial);
            let end = event("completed", completion);
            for expanded in [false, true] {
                let mut replay = ToolReplay::default();
                assert!(replay.event(&start, expanded).is_none());
                let (_, block) = replay.event(&end, expanded).unwrap();
                for field in expected {
                    assert!(block.contains(*field), "{block}");
                }
                assert!(
                    !block.contains("replacement") && !block.contains("private-result"),
                    "{block}"
                );
                assert_eq!(
                    block.matches("reply-body").count(),
                    usize::from(expanded),
                    "{block}"
                );
                assert_eq!(replay.active().count(), 0);
            }
        }
    }

    #[test]
    fn unpaired_codex_failure_with_null_result_shows_error_in_both_views() {
        let event = parse_json_line(
            r#"{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"lookup","status":"failed","result":null,"error":{"message":"lookup failed"}}}"#,
        )
        .unwrap();
        for expanded in [false, true] {
            let (_, block) = ToolReplay::default().event(&event, expanded).unwrap();
            assert_eq!(block.matches("lookup failed").count(), 1, "{block}");
        }
    }

    #[test]
    fn paired_codex_call_keeps_start_arguments_and_error_diagnostic() {
        let mut replay = ToolReplay::default();
        let start = parse_json_line(
            r#"{"type":"item.started","item":{"id":"a","type":"mcp_tool_call","tool":"lookup","arguments":{"query":"needle"}}}"#,
        )
        .unwrap();
        let end = parse_json_line(
            r#"{"type":"item.completed","item":{"id":"a","type":"mcp_tool_call","tool":"lookup","status":"failed","error":{"message":"lookup failed"}}}"#,
        )
        .unwrap();
        assert!(replay.event(&start, false).is_none());
        let (_, compact) = replay.event(&end, false).unwrap();
        assert!(compact.contains(r#"query="needle""#), "{compact}");
        assert!(compact.contains("lookup failed"), "{compact}");
        assert_eq!(replay.active().count(), 0);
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
