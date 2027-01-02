//! One local stdio server, one thread and one turn per invocation. Never tee the
//! wire to the step log: resume responses include history and account/config
//! notifications can contain private data unrelated to this turn.
use super::*;
use crate::adapters::{pi::json_value_preview as encode, CaptureFile};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::thread;
use std::time::Instant;

// A resume response can contain the entire thread, including tool results.
const MAX_RECORD_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn thread_request(
    agent: &AgentSpec,
    workspace: &Path,
    resume: Option<&str>,
    yolo: bool,
) -> Result<String> {
    let cwd = workspace
        .to_str()
        .ok_or_else(|| Error::runtime("Codex workspace must be UTF-8", None))?;
    let mut params = format!("\"cwd\":{}", json_string(cwd));
    let method = if let Some(id) = resume {
        params.push_str(&format!(",\"threadId\":{}", json_string(id)));
        "thread/resume"
    } else {
        params.push_str(&format!(",\"ephemeral\":{}", agent.retries == 0));
        "thread/start"
    };
    for (name, value) in [
        ("model", &agent.vars.model),
        ("baseInstructions", &agent.system_prompt),
        ("developerInstructions", &agent.instructions),
    ] {
        if let Some(text) = value {
            params.push_str(&format!(",\"{name}\":{}", json_string(text)));
        }
    }
    if let Some(level) = agent.vars.thinking.as_deref() {
        let effort = if level == "off" { "none" } else { level };
        params.push_str(&format!(
            ",\"config\":{{\"model_reasoning_effort\":{}}}",
            json_string(effort)
        ));
    }
    if yolo {
        params.push_str(r#","approvalPolicy":"never","sandbox":"danger-full-access""#);
    }
    Ok(format!(
        r#"{{"id":2,"method":"{method}","params":{{{params}}}}}"#
    ))
}

fn protocol(message: impl std::fmt::Display) -> Error {
    Error::runtime(format!("Codex app-server: {message}"), None)
}

fn required<'a>(object: &'a Json, key: &str) -> Result<&'a str> {
    string(object, key)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| protocol(format!("missing {key}")))
}

#[derive(Default, Clone, Copy)]
struct Usage {
    input: u64,
    cached: u64,
    output: u64,
}

impl Usage {
    fn parse(value: &Json) -> Result<Self> {
        let count = |key| match value.get(key) {
            Some(Json::UInt(n)) => Ok(*n),
            None if key == "cachedInputTokens" => Ok(0),
            _ => Err(protocol(format!("invalid codex usage field '{key}'"))),
        };
        let usage = Self {
            input: count("inputTokens")?,
            cached: count("cachedInputTokens")?,
            output: count("outputTokens")?,
        };
        if usage.cached > usage.input {
            return Err(protocol("codex cached tokens exceed input"));
        }
        Ok(usage)
    }
    // A cumulative snapshot must cover both cached and uncached input.
    fn covers(self, earlier: Self) -> bool {
        self.cached >= earlier.cached
            && self.input - self.cached >= earlier.input - earlier.cached
            && self.output >= earlier.output
    }
    fn since(self, earlier: Self) -> Result<Self> {
        let diff = |a: u64, b| {
            a.checked_sub(b)
                .ok_or_else(|| protocol("decreasing codex usage"))
        };
        Ok(Self {
            input: diff(self.input, earlier.input)?,
            cached: diff(self.cached, earlier.cached)?,
            output: diff(self.output, earlier.output)?,
        })
    }
}

struct Exchange<'a> {
    tx: Option<SyncSender<String>>,
    log: File,
    stream: &'a mut CodexStream,
    thread_request: String,
    resume: Option<&'a str>,
    prompt: &'a str,
    pending: u64,
    history: HashSet<String>,
    infer_history: bool,
    latest_history: Option<String>,
    turn: Option<String>,
    baseline: Option<Usage>,
    usage: Option<Usage>,
}

impl Exchange<'_> {
    // Overlay the cumulative snapshot on tool stats only for callbacks. The
    // normalized turn.completed event remains the sole source of final usage.
    fn live_stats(&self) -> PiStats {
        let mut stats = self.stream.stats().clone();
        if self.stream.phase == Phase::Turn {
            // Never report a resumed thread's history while waiting for replay.
            if let (Some(total), Some(baseline)) = (self.usage, self.baseline) {
                if let Ok(u) = total.since(baseline) {
                    // Validate strictly at completion, not during late replay.
                    let _ = stats.set_codex_usage(u.input, u.cached, u.output);
                }
            }
        }
        stats
    }

    fn send(&self, line: String) -> Result<()> {
        self.tx
            .as_ref()
            .ok_or_else(|| protocol("unexpected request after completion"))?
            .try_send(line)
            .map_err(|e| match e {
                TrySendError::Disconnected(_) => protocol("failed to write request"),
                TrySendError::Full(_) => protocol("request queue full"),
            })
    }
    fn emit(&mut self, line: &str) -> Result<()> {
        self.stream.feed_line(line).map_err(protocol)?;
        writeln!(self.log, "{line}").map_err(protocol)
    }
    fn receive(&mut self, line: &str) -> Result<()> {
        let msg = parse_json_line(line).ok_or_else(|| protocol("invalid JSONL record"))?;
        if let Some(method) = string(&msg, "method") {
            if let Some(id) = msg.get("id") {
                // Noninteractive agents cannot grant permissions or answer questions.
                if !matches!(id, Json::String(_) | Json::UInt(_)) {
                    return Err(protocol("invalid request id"));
                }
                let reply = match method {
                    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                        r#""result":{"decision":"decline"}"#
                    }
                    "item/permissions/requestApproval" => {
                        r#""result":{"permissions":{},"scope":"turn"}"#
                    }
                    "mcpServer/elicitation/request" => {
                        r#""result":{"action":"decline","content":null,"_meta":null}"#
                    }
                    _ => {
                        r#""error":{"code":-32601,"message":"Unsupported noninteractive request"}"#
                    }
                };
                return self.send(format!("{{\"id\":{},{reply}}}", encode(id)));
            }
            return self.notification(method, msg.get("params").unwrap_or(&Json::Null));
        }
        if self.pending == 0 || msg.get("id") != Some(&Json::UInt(self.pending)) {
            return Err(protocol("unexpected response id"));
        }
        if let Some(error) = msg.get("error") {
            let method = match self.pending {
                1 => "initialize",
                2 if self.resume.is_some() => "thread/resume",
                2 => "thread/start",
                _ => "turn/start",
            };
            // Messages and data can contain private server state.
            let code = error
                .get("code")
                .and_then(Json::as_f64)
                .filter(|n| *n == (*n as i32) as f64)
                .map(|n| format!(" (RPC code {n})"))
                .unwrap_or_default();
            return Err(protocol(format!("{method} failed{code}")));
        }
        let result = msg
            .get("result")
            .filter(|v| matches!(v, Json::Object(_)))
            .ok_or_else(|| protocol("missing result"))?;
        match self.pending {
            1 => {
                self.pending = 2;
                self.send(r#"{"method":"initialized","params":{}}"#.into())?;
                let request = std::mem::take(&mut self.thread_request);
                self.send(request)?;
            }
            2 => {
                let thread = result
                    .get("thread")
                    .ok_or_else(|| protocol("missing thread"))?;
                let id = required(thread, "id")?;
                if self.resume.is_some_and(|expected| expected != id) {
                    return Err(crate::adapters::session_error());
                }
                if self.resume.is_some() {
                    if let Some(turns) = thread.get("turns") {
                        let turns = turns
                            .as_array()
                            .ok_or_else(|| protocol("invalid history"))?;
                        for turn in turns {
                            self.history.insert(required(turn, "id")?.to_owned());
                        }
                        if let Some(last) = turns.last() {
                            self.latest_history = Some(required(last, "id")?.to_owned());
                        } else {
                            self.baseline = Some(Usage::default());
                        }
                    } else {
                        self.infer_history = true;
                    }
                }
                self.emit(&format!(
                    r#"{{"type":"thread.started","thread_id":{}}}"#,
                    json_string(id)
                ))?;
                self.pending = 3;
                self.send(format!(
                    r#"{{"id":3,"method":"turn/start","params":{{"threadId":{},"input":[{{"type":"text","text":{}}}]}}}}"#,
                    json_string(id), json_string(self.prompt)
                ))?;
            }
            _ => {
                let turn = result.get("turn").ok_or_else(|| protocol("missing turn"))?;
                let id = required(turn, "id")?;
                if self.history.contains(id)
                    || self.turn.as_deref().is_some_and(|early| early != id)
                {
                    return Err(protocol("unexpected turn id"));
                }
                if !matches!(string(turn, "status"), None | Some("inProgress")) {
                    return Err(protocol("turn/start did not start a turn"));
                }
                self.turn = Some(id.to_owned());
                self.pending = 0;
                self.emit(r#"{"type":"turn.started"}"#)?;
            }
        }
        Ok(())
    }

    fn notification(&mut self, method: &str, params: &Json) -> Result<()> {
        let delta = match method {
            "item/agentMessage/delta" => Some("agent_message"),
            "item/reasoning/summaryTextDelta" => Some("reasoning"),
            "item/commandExecution/outputDelta" => Some("command_execution"),
            "item/started"
            | "item/completed"
            | "thread/tokenUsage/updated"
            | "turn/started"
            | "turn/completed"
            | "error" => None,
            _ => return Ok(()), // Including raw reasoning and new optional events.
        };
        if Some(required(params, "threadId")?) != self.stream.thread_id.as_deref() {
            return Ok(()); // A subagent's events never supply the main result.
        }
        if self.tx.is_none() {
            return Err(protocol("unexpected event after turn/completed"));
        }
        let is_turn = matches!(method, "turn/started" | "turn/completed");
        let turn = params.get("turn").unwrap_or(&Json::Null);
        let id = if is_turn {
            required(turn, "id")?
        } else {
            required(params, "turnId")?
        };
        if method == "thread/tokenUsage/updated" {
            let total = Usage::parse(
                params
                    .get("tokenUsage")
                    .and_then(|u| u.get("total"))
                    .ok_or_else(|| protocol("missing token usage"))?,
            )?;
            // Without thread.turns, learn replay IDs only until the new turn is known.
            if self.infer_history && self.turn.is_none() {
                if self.history.is_empty() {
                    self.baseline = Some(total);
                }
                self.history.insert(id.to_owned());
            }
            // Known replay IDs can recur even after the first current-turn update.
            if self.history.contains(id) {
                if self.infer_history {
                    // Without a turn order, only comparable cumulative totals are safe.
                    if let Some(previous) = self.baseline {
                        if total.covers(previous) {
                            self.baseline = Some(total);
                        } else if !previous.covers(total) {
                            self.baseline = None;
                        }
                    }
                } else if self.latest_history.as_deref() == Some(id)
                    && total.since(self.baseline.unwrap_or_default()).is_ok()
                {
                    self.baseline = Some(total);
                }
                return Ok(());
            }
            if self.turn.as_deref() == Some(id) {
                self.usage = Some(total);
                return Ok(());
            }
            return Err(protocol("unexpected turn id"));
        }
        if method == "turn/started"
            && self.pending == 3
            && self.turn.is_none()
            && !self.history.contains(id)
        {
            // Remember an early notification, but wait for the matching RPC result.
            self.turn = Some(id.to_owned());
            return Ok(());
        }
        if self.pending != 0 || self.turn.as_deref() != Some(id) {
            return Err(protocol("unexpected turn id"));
        }
        if let Some(kind) = delta {
            let item = required(params, "itemId")?;
            let text = string(params, "delta").ok_or_else(|| protocol("missing delta"))?;
            writeln!(
                self.log,
                r#"{{"type":"item.delta","item":{{"id":{},"type":"{kind}"}},"delta":{}}}"#,
                json_string(item),
                json_string(text)
            )
            .map_err(protocol)?;
            return Ok(());
        }
        match method {
            "turn/started" => Ok(()),
            "error" if params.get("willRetry").and_then(Json::as_bool) == Some(true) => Ok(()),
            "error" => Err(protocol("turn failed")),
            "turn/completed" => {
                match required(turn, "status")? {
                    "completed" if matches!(turn.get("error"), None | Some(Json::Null)) => {}
                    "interrupted" => return Err(protocol("turn interrupted")),
                    _ => return Err(protocol("turn failed")),
                }
                let usage = self
                    .usage
                    .zip(self.baseline)
                    .map(|(total, baseline)| total.since(baseline))
                    .transpose()?;
                let usage = usage.map(|u| format!(
                    r#","usage":{{"input_tokens":{},"cached_input_tokens":{},"output_tokens":{}}}"#,
                    u.input, u.cached, u.output
                )).unwrap_or_default();
                self.emit(&format!(r#"{{"type":"turn.completed"{usage}}}"#))?;
                self.tx.take(); // EOF gracefully shuts down the private server.
                Ok(())
            }
            _ => {
                let item = params.get("item").ok_or_else(|| protocol("missing item"))?;
                if let Some(item) = normalize_item(item, &self.stream.display.workspace)? {
                    let event = if method == "item/started" {
                        "item.started"
                    } else {
                        "item.completed"
                    };
                    self.emit(&format!(r#"{{"type":"{event}","item":{}}}"#, encode(&item)))?;
                }
                Ok(())
            }
        }
    }
}

// A pipeline can have several actions. Never pick just one or copy the raw
// action (which includes another command and may gain private fields).
fn command_action(actions: &Json) -> Option<Json> {
    let [action] = actions.as_array()? else {
        return None;
    };
    let text = |key| string(action, key).filter(|s| !s.trim().is_empty());
    let kind = text("type")?;
    let mut fields = vec![("type".into(), Json::String(kind.into()))];
    let path = match kind {
        "read" => Some(text("path").or_else(|| text("name"))?),
        "search" | "listFiles" => {
            if kind == "search" {
                fields.push(("query".into(), Json::String(text("query")?.into())));
            }
            match action.get("path") {
                None | Some(Json::Null) => None,
                _ => Some(text("path")?),
            }
        }
        _ => return None,
    };
    if let Some(path) = path {
        fields.push(("path".into(), Json::String(path.into())));
    }
    Some(Json::Object(fields))
}

// Project only recognized tool fields, public summaries and assistant messages.
// Never forward user messages, raw reasoning content, or arbitrary metadata.
fn normalize_item(item: &Json, workspace: &Path) -> Result<Option<Json>> {
    let kind = match required(item, "type")? {
        "agentMessage" => "agent_message",
        "reasoning" => "reasoning",
        "commandExecution" => "command_execution",
        "fileChange" => "file_change",
        "mcpToolCall" => "mcp_tool_call",
        "dynamicToolCall" => "dynamic_tool_call",
        "collabAgentToolCall" => "collab_tool_call",
        "webSearch" => "web_search",
        "imageView" => "image_view",
        _ => return Ok(None),
    };
    let mut fields = vec![
        ("type".into(), Json::String(kind.into())),
        ("id".into(), Json::String(required(item, "id")?.to_owned())),
    ];
    let keys: &[&str] = match kind {
        "reasoning" => {
            let text = item
                .get("summary")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(Json::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            fields.push(("text".into(), Json::String(text)));
            &[]
        }
        "agent_message" => &["text", "phase"],
        "command_execution" => {
            if let Some(actions) = item.get("commandActions") {
                fields.push((
                    "command_action".into(),
                    command_action(actions).unwrap_or(Json::Null),
                ));
            }
            &["command", "aggregatedOutput", "exitCode", "status"]
        }
        "file_change" => &["changes", "status"],
        "mcp_tool_call" => &["server", "tool", "arguments", "result", "error", "status"],
        "dynamic_tool_call" => &["tool", "arguments", "contentItems", "status"],
        "collab_tool_call" => &["tool", "senderThreadId", "receiverThreadIds", "status"],
        "web_search" => &["query", "action"],
        _ => &["path"],
    };
    for key in keys {
        if let Some(value) = item.get(key) {
            let name = match *key {
                "aggregatedOutput" => "aggregated_output",
                "exitCode" => "exit_code",
                "senderThreadId" => "sender_thread_id",
                "receiverThreadIds" => "receiver_thread_ids",
                "contentItems" => "result",
                name => name,
            };
            fields.push((name.into(), value.clone()));
        }
    }
    let mut normalized = Json::Object(fields);
    // Replay may run outside the original workspace. Only record a prefix
    // already present in the tool path, never the caller's current directory.
    if let Some((_, inputs)) = activity_tool(&normalized) {
        if let Some(root) = workspace.to_str().filter(|_| {
            workspace.is_absolute()
                && string(inputs, "path").is_some_and(|p| Path::new(p).starts_with(workspace))
        }) {
            if let Json::Object(fields) = &mut normalized {
                fields.push(("display_root".into(), Json::String(root.into())));
            }
        }
    }
    Ok(Some(normalized))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    mut command: Command,
    scratch: &Path,
    log: File,
    deadline: &AgentDeadline,
    stream: &mut CodexStream,
    thread_request: String,
    resume: Option<&str>,
    prompt: &str,
    on_stats: Option<&dyn Fn(&PiStats)>,
) -> Result<()> {
    // Use an unlinked, private capture instead of a blocking pipe: descendants
    // retaining stdout must not keep DFL alive or expose the raw wire in logs.
    let (capture, output) = CaptureFile::create(&scratch.join("rpc"))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        fs::remove_file(&capture.path).map_err(protocol)?;
        command.process_group(0);
    }
    deadline.check()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(output)
        .spawn()
        .map_err(|e| protocol(format!("failed to start {}: {e}", deadline.what)))?;
    drop(command);
    let mut input = child.stdin.take().expect("piped stdin");
    // A large prompt can exceed the pipe capacity. Keep deadline checks on
    // the supervisor thread even when the child stops reading requests.
    let (tx, rx) = sync_channel::<String>(8);
    let writer = thread::spawn(move || -> std::io::Result<()> {
        for line in rx {
            writeln!(input, "{line}")?;
        }
        Ok(())
    });
    let mut rpc = Exchange {
        tx: Some(tx),
        log,
        stream,
        thread_request,
        resume,
        prompt,
        pending: 1,
        history: HashSet::new(),
        infer_history: false,
        latest_history: None,
        turn: None,
        baseline: resume.is_none().then(Usage::default),
        usage: None,
    };
    let mut reader = BufReader::new(&capture.reader);
    let mut exited: Option<std::process::ExitStatus> = None;
    let mut deadline_stop = false;
    let result = (|| {
        rpc.send(format!(
            r#"{{"id":1,"method":"initialize","params":{{"clientInfo":{{"name":"dfl","version":"{}"}}}}}}"#,
            env!("CARGO_PKG_VERSION")
        ))?;
        let mut line = Vec::new();
        let mut shutdown = None;
        let mut reported = rpc.stream.stats().clone();
        loop {
            if let Err(error) = deadline.check() {
                deadline_stop = true;
                return Err(error);
            }
            if shutdown.is_some_and(|start: Instant| start.elapsed() > Duration::from_secs(3)) {
                return Err(protocol("server failed to shut down"));
            }
            if rpc.tx.is_some() && writer.is_finished() {
                return Err(protocol("failed to write request"));
            }
            // Check cancellation even while the server continuously appends data.
            if reader
                .by_ref()
                .take(64 * 1024)
                .read_until(b'\n', &mut line)
                .map_err(protocol)?
                != 0
            {
                if line.len() > MAX_RECORD_BYTES {
                    return Err(protocol("JSONL record too large"));
                }
                if line.ends_with(b"\n") {
                    rpc.receive(
                        std::str::from_utf8(&line).map_err(|_| protocol("invalid UTF-8"))?,
                    )?;
                    if let Some(callback) = on_stats {
                        let stats = rpc.live_stats();
                        if stats != reported {
                            callback(&stats);
                            reported = stats;
                        }
                    }
                    if rpc.tx.is_none() {
                        shutdown.get_or_insert_with(Instant::now);
                    }
                    line.clear();
                }
                continue;
            }
            if let Some(status) = exited {
                if !status.success() {
                    return Err(protocol(format!(
                        "{} exited with an error: {status}",
                        deadline.what
                    )));
                }
                if !line.is_empty() {
                    return Err(protocol("JSONL stream does not end with LF"));
                }
                if rpc.tx.is_some() {
                    return Err(protocol("missing turn/completed"));
                }
                if writer.is_finished() {
                    return match writer.join() {
                        Ok(Ok(())) => Ok(()),
                        _ => Err(protocol("failed to write request")),
                    };
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            exited = child.try_wait().map_err(protocol)?;
            if exited.is_none() {
                thread::sleep(Duration::from_millis(5));
            }
        }
    })();
    if result.is_err() {
        if let (Some(t), Some(id), Some(_)) = (&rpc.stream.thread_id, &rpc.turn, &rpc.tx) {
            let _ = rpc.send(format!(
                r#"{{"id":4,"method":"turn/interrupt","params":{{"threadId":{},"turnId":{}}}}}"#,
                json_string(t),
                json_string(id)
            ));
            rpc.tx.take();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(300)
                && matches!(child.try_wait(), Ok(None))
            {
                thread::sleep(Duration::from_millis(5));
            }
        }
        cancel::terminate_and_reap(&mut child, &mut cancel::ChildCancel::new());
        // Cancellation during shutdown supersedes a timeout, not a protocol error.
        if deadline_stop {
            deadline.check()?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(actions: &str) -> Json {
        let wire = format!(
            r#"{{"type":"commandExecution","id":"c","command":"raw command","commandActions":{actions}}}"#
        );
        normalize_item(&parse_json_line(&wire).unwrap(), Path::new("/repo"))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn dashboard_projects_only_a_single_useful_command_action() {
        for (actions, name, key, target) in [
            (
                r#"[{"type":"read","command":"private","path":"src/main.rs","name":"main.rs","metadata":"private"}]"#,
                "read",
                "path",
                "src/main.rs",
            ),
            (
                r#"[{"type":"read","name":"notes.md"}]"#,
                "read",
                "path",
                "notes.md",
            ),
            (
                r#"[{"type":"search","query":"needle","path":"src"}]"#,
                "search",
                "query",
                "needle",
            ),
            (
                r#"[{"type":"listFiles","path":"docs"}]"#,
                "list",
                "path",
                "docs",
            ),
        ] {
            let item = command(actions);
            let (tool, args) = activity_tool(&item).unwrap();
            assert_eq!(tool, name);
            assert_eq!(string(args, key), Some(target));
            if name == "search" {
                assert_eq!(string(args, "path"), Some("src"));
            }
            assert!(!encode(&item).contains("private"));
            assert_eq!(tool_name(&item, "command_execution"), Some("bash"));
            assert_eq!(string(&item, "command"), Some("raw command"));
        }
        let list = command(r#"[{"type":"listFiles","path":null}]"#);
        assert_eq!(activity_tool(&list).unwrap().0, "list");
        let search = command(r#"[{"type":"search","query":"needle"}]"#);
        assert_eq!(activity_tool(&search).unwrap().0, "search");
    }

    #[test]
    fn compact_replay_uses_the_original_workspace_only_for_local_paths() {
        let local = command(r#"[{"type":"read","path":"/repo/src/main.rs"}]"#);
        assert_eq!(string(&local, "display_root"), Some("/repo"));
        let external = command(r#"[{"type":"read","path":"/repo-other/main.rs"}]"#);
        assert!(external.get("display_root").is_none());
    }

    #[test]
    fn ambiguous_or_missing_command_actions_keep_bash() {
        for actions in [
            "null",
            "{}",
            "[]",
            "[null]",
            r#"[{"type":"unknown"}]"#,
            r#"[{"type":"futureAction"}]"#,
            r#"[{"type":"read","path":"a"},{"type":"read","path":"b"}]"#,
            r#"[{"type":"read","path":"a"},{"type":"unknown"}]"#,
            r#"[{"type":"search","query":null,"path":"src"}]"#,
            r#"[{"type":"read","path":"  "}]"#,
            r#"[{"type":"listFiles","path":false}]"#,
        ] {
            let item = command(actions);
            let (tool, args) = activity_tool(&item).unwrap();
            assert_eq!(tool, "bash", "{actions}");
            assert_eq!(string(args, "command"), Some("raw command"));
        }
        let old =
            parse_json_line(r#"{"type":"command_execution","command":"cat README.md"}"#).unwrap();
        assert!(activity_tool(&old).is_none());
        assert_eq!(tool_name(&old, "command_execution"), Some("bash"));
    }

    #[test]
    fn single_file_change_has_an_edit_preview_only() {
        let item =
            parse_json_line(r#"{"type":"file_change","changes":[{"path":"file","diff":"body"}]}"#)
                .unwrap();
        let (tool, args) = activity_tool(&item).unwrap();
        assert_eq!(tool, "edit");
        assert_eq!(string(args, "path"), Some("file"));
        assert_eq!(tool_name(&item, "file_change"), Some("file_change"));
        let multi =
            parse_json_line(r#"{"type":"file_change","changes":[{"path":"a"},{"path":"b"}]}"#)
                .unwrap();
        assert!(activity_tool(&multi).is_none());
    }
}
