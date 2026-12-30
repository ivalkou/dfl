//! Interactive session discovery and replay. Neither operation repairs a journal,
//! writes a PID, opens workflow sources, or invokes an adapter.
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::tui::console;
use crate::tui::terminal::{Key, Terminal};
use dfl::adapters::pi::PiStats;
use dfl::error::{Error, Result};
use dfl::journal::{self, Journal, JOURNAL_FILE};
use dfl::json::{parse_json_line, Json};

// Treat historic prompts, paths and model output as text, never terminal commands.
fn clean(text: &str, multiline: bool) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' if multiline => c,
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

fn timestamp(ms: u64) -> String {
    // Gregorian years repeat every 400 years. Skip complete cycles first so
    // even a corrupt timestamp takes bounded time to format.
    let days = ms / 86_400_000;
    let mut year = 1970 + days / 146_097 * 400;
    let mut day = days % 146_097;
    let february = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let length = 365 + u64::from(leap);
        if day < length {
            break 28 + u64::from(leap);
        }
        day -= length;
        year += 1;
    };
    let months = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    while day >= months[month - 1] {
        day -= months[month - 1];
        month += 1;
    }
    let (day, hour, minute) = (day + 1, ms / 3_600_000 % 24, ms / 60_000 % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

fn duration(ms: u64) -> String {
    console::format_duration(Duration::from_millis(ms))
}

fn records(raw: &str) -> impl DoubleEndedIterator<Item = &str> {
    // The writer may have been interrupted in the middle of the final line.
    raw.rsplit_once('\n')
        .map_or("", |(complete, _)| complete)
        .lines()
        .filter(|line| !line.is_empty())
}

#[derive(Default)]
struct Timing {
    start: Option<u64>,
    latest: Option<u64>,
    elapsed: u64,
}

fn timing(raw: &str, now: Option<u64>) -> Timing {
    let mut time = Timing::default();
    let mut running_since = None;
    for event in records(raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            break;
        }
        let Some(ts) = event.get("ts").and_then(Json::as_u64) else {
            continue;
        };
        match event.get("type").and_then(Json::as_str) {
            Some("meta") => {
                time.start = Some(ts);
                running_since = Some(ts);
            }
            Some("status") => {
                let resume = event.get("status").and_then(Json::as_str) == Some("running");
                if let Some(start) = running_since {
                    // A crash leaves no closing status. Count only up to the
                    // last recorded activity before the next resume.
                    let end = if resume {
                        time.latest.unwrap_or(start)
                    } else {
                        ts
                    };
                    time.elapsed = time.elapsed.saturating_add(end.saturating_sub(start));
                }
                running_since = resume.then_some(ts);
            }
            _ => {}
        }
        time.latest = Some(ts);
    }
    if let Some((start, end)) = running_since.zip(now.or(time.latest)) {
        time.elapsed = time.elapsed.saturating_add(end.saturating_sub(start));
    }
    time
}

struct Session {
    dir: PathBuf,
    id: String,
    workflow: String,
    inputs: String,
    status: String,
    auto_apply: Option<bool>,
    time: Timing,
}

impl Session {
    fn new(dir: &Path, journal: &Journal, raw: &str, active: bool) -> Self {
        let meta = journal.meta();
        let now = if active {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64)
        } else {
            None
        };
        let status = match journal.status().as_str() {
            _ if active => "active".to_owned(),
            _ if journal.pending_gate().is_some() => "waiting".to_owned(),
            "running" => "interrupted".to_owned(),
            other => other.to_owned(),
        };
        Self {
            id: meta.run_id.clone(),
            workflow: clean(
                &meta.root.file_name().unwrap_or_default().to_string_lossy(),
                false,
            ),
            inputs: meta
                .params
                .iter()
                .map(|(key, value)| format!("{}: {}", clean(key, false), clean(value, false)))
                .collect::<Vec<_>>()
                .join(" · "),
            status,
            auto_apply: journal.isolated().then(|| journal.auto_apply()),
            dir: dir.to_owned(),
            time: timing(raw, now),
        }
    }

    fn read_only(&self) -> bool {
        matches!(self.status.as_str(), "done" | "rejected")
            || (self.status != "active"
                && self.auto_apply.is_some()
                && dfl::isolation::publication_status(&self.dir) != "pending")
    }

    fn input_line(&self) -> &str {
        if self.inputs.is_empty() {
            "No inputs"
        } else {
            &self.inputs
        }
    }

    fn details(&self) -> String {
        let start = self
            .time
            .start
            .map(timestamp)
            .unwrap_or_else(|| "unknown time".into());
        let elapsed = self
            .time
            .start
            .map(|_| duration(self.time.elapsed))
            .unwrap_or_else(|| "?".into());
        let status = match self.status.as_str() {
            "done" => console::green("✓ done"),
            "failed" => console::red("✗ failed"),
            "waiting" => console::yellow("■ waiting"),
            "rejected" => console::red("■ rejected"),
            "active" => console::cyan("● active"),
            _ => console::yellow("! interrupted"),
        };
        format!("{status}  {start}  {elapsed}  {}", clean(&self.id, false))
    }

    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [&self.workflow, &self.inputs, &self.id]
                .iter()
                .any(|field| field.to_lowercase().contains(query))
    }
}

fn inspect(base: &Path, id: &str) -> Option<Session> {
    let dir = journal::locate_run_dir(base, id).ok()?;
    let path = dir.join(JOURNAL_FILE);
    let (journal, raw) = Journal::inspect_snapshot(&path).ok()?;
    if journal.meta().run_id != id || dir.file_name()? != id {
        return None;
    }
    // Probe the same advisory lock as the runner, without creating or changing it.
    let lock = dir.join(".lock");
    let active = match fs::symlink_metadata(&lock) {
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Ok(info) if info.is_file() => {
            !dfl::cancel::try_lock_exclusive(&fs::File::open(lock).ok()?).ok()?
        }
        _ => return None,
    };
    Some(Session::new(&dir, &journal, &raw, active))
}

fn read_only_snapshot(base: &Path, session: &Session) -> Result<(Journal, String)> {
    let dir = journal::locate_run_dir(base, &session.id)?;
    if dir != session.dir {
        return Err(Error::runtime(
            "session directory changed during selection",
            None,
        ));
    }
    let (journal, raw) = Journal::inspect_snapshot(&dir.join(JOURNAL_FILE))?;
    let current = Session::new(&dir, &journal, &raw, false);
    if current.id != session.id || current.status != session.status || !current.read_only() {
        return Err(Error::runtime(
            if session.status == "done" {
                "completed session changed during selection"
            } else {
                "session changed during selection"
            },
            None,
        ));
    }
    Ok((journal, raw))
}

fn check_cancelled() -> Result<()> {
    if dfl::cancel::stopping() {
        return Err(Error::interrupted("session selection interrupted"));
    }
    Ok(())
}

pub(crate) fn saved_ids(base: &Path) -> Result<Vec<String>> {
    check_cancelled()?;
    let canonical = base.canonicalize().map_err(|err| {
        Error::runtime(
            format!("cannot resolve workspace '{}': {err}", base.display()),
            None,
        )
    })?;
    let base = canonical.as_path();
    let runs = base.join(".dfl/runs");
    let dir = match runs.canonicalize() {
        Ok(dir) if dir.starts_with(base) => dir,
        Ok(_) => {
            return Err(Error::runtime(
                "session directory resolves outside the workspace",
                None,
            ))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::runtime(
                format!("cannot resolve '{}': {err}", runs.display()),
                None,
            ))
        }
    };
    let entries = fs::read_dir(&dir)
        .map_err(|err| Error::runtime(format!("cannot list '{}': {err}", dir.display()), None))?;
    let mut ids = BTreeSet::new();
    for entry in entries.flatten() {
        check_cancelled()?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            ids.insert(name);
        } else if kind.is_file() {
            if let Some(id) = name.strip_suffix(".locator") {
                ids.insert(id.to_owned());
            }
        }
    }
    Ok(ids.into_iter().rev().collect())
}

fn sessions(base: &Path) -> Result<Vec<Session>> {
    let mut items = Vec::new();
    for id in saved_ids(base)? {
        check_cancelled()?;
        if let Some(session) = inspect(base, &id) {
            items.push(session);
        }
    }
    check_cancelled()?;
    items.sort_by_key(|s| std::cmp::Reverse(s.time.latest));
    Ok(items)
}

pub fn pick(base: &Path, terminal: &mut Terminal) -> Result<Option<String>> {
    let _title = console::begin_run_title(console::title_enabled(true), "DFL · Resume");
    let mut items = sessions(base)?;
    if items.is_empty() {
        console::stdout_line("No sessions found in this workspace.");
        return Ok(None);
    }
    let mut query = String::new();
    let mut searching = false;
    let mut selected = 0usize;
    // Restore the previous screen on cancellation and terminal errors too.
    struct Screen;
    impl Drop for Screen {
        fn drop(&mut self) {
            console::stdout_line("\x1b[?1049l");
        }
    }
    console::stdout_line("\x1b[?1049h");
    let _screen = Screen;
    loop {
        let needle = query.to_lowercase();
        let found: Vec<_> = items.iter().filter(|s| s.matches(&needle)).collect();
        selected = selected.min(found.len().saturating_sub(1));
        let action = match found.get(selected) {
            Some(s) if s.read_only() => "view",
            Some(s) if s.status == "waiting" => "review",
            Some(s) if s.status == "failed" => "retry",
            Some(s) if s.status == "active" => "refresh",
            _ => "resume",
        };
        let search = if searching {
            "[Esc] clear"
        } else {
            "[/] search  [Esc] cancel"
        };
        let mut screen = format!(
            "\x1b[H\x1b[2JResume sessions ({})  [↑/↓] select  [Enter] {action}  {search}\n",
            found.len()
        );
        let active = found.get(selected).is_some_and(|s| s.status == "active");
        let rows = console::terminal_size_for_fd(1).map_or(24, |(rows, _)| rows);
        // Reserve the header, optional footer lines and the final newline.
        let available = rows.saturating_sub(2 + usize::from(active) + usize::from(searching));
        let page = (available / 3).max(1);
        let first = selected.saturating_sub(page - 1);
        for (i, session) in found.iter().enumerate().skip(first).take(page) {
            let mut title = session.workflow.clone();
            if let Some(auto) = session.auto_apply {
                let state = dfl::isolation::publication_status(&session.dir);
                let label = crate::tui::dashboard::publication_label(state, Some(auto));
                let _ = write!(title, "  ·  {label}");
            }
            if i == selected {
                let _ = writeln!(screen, "{}", console::bold_cyan(&format!("❯ {title}")));
            } else {
                let _ = writeln!(screen, "  {title}");
            }
            if available >= 2 {
                let _ = writeln!(screen, "  {}", session.details());
            }
            if available >= 3 {
                let _ = writeln!(screen, "  {}", session.input_line());
            }
        }
        if found.is_empty() {
            screen.push_str("No matching sessions.\n");
        }
        if active {
            screen.push_str("Session is active. Press [Enter] to refresh.\n");
        }
        if searching {
            let _ = writeln!(screen, "Search: {query}");
        }
        let lines = screen
            .lines()
            .map(console::fit_output_line)
            .collect::<Vec<_>>();
        console::stdout_unlimited_block(&lines.join("\n"));
        let key = terminal.key()?;
        match if searching { key } else { key.shortcut() } {
            Key::Exit => return Err(Error::interrupted("session selection interrupted")),
            Key::Esc if searching => {
                searching = false;
                query.clear();
                selected = 0;
            }
            Key::Esc => return Ok(None),
            Key::Enter => {
                if let Some(session) = found.get(selected) {
                    if session.read_only() {
                        drop(_screen);
                        let (journal, raw) = read_only_snapshot(base, session)?;
                        view(&session.dir, &journal, &raw, terminal)?;
                        return Ok(None);
                    }
                    if session.status != "active" {
                        return Ok(Some(session.id.clone()));
                    }
                    items = sessions(base)?;
                }
            }
            Key::Up => selected = selected.saturating_sub(1),
            Key::Down => selected += 1,
            Key::Char('/') if !searching => searching = true,
            Key::Char(c) if searching && !c.is_control() => {
                query.push(c);
                selected = 0;
            }
            Key::Backspace if searching => {
                query.pop();
                selected = 0;
            }
            _ => continue,
        }
    }
}

#[derive(Default)]
struct Usage {
    tokens: Option<u64>,
    cost: Option<f64>,
}

impl Usage {
    fn read_logs(&mut self, logs: &Path, rejected: &BTreeSet<PathBuf>) {
        use std::io::{BufRead, BufReader, Read};
        let Ok(entries) = fs::read_dir(logs) else {
            return;
        };
        let mut total = PiStats::default();
        let mut tokens_reported = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(number) = name.to_str().and_then(|s| s.strip_suffix("-agent.jsonl")) else {
                continue;
            };
            if number.len() < 3
                || !number.bytes().all(|b| b.is_ascii_digit())
                || rejected.contains(&entry.path())
                || !entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                continue;
            }
            let Ok(file) = fs::File::open(entry.path()) else {
                continue;
            };
            let mut attempt = PiStats::default();
            // Stopped attempts may include complete events drained only for
            // diagnostics. Legacy logs and normal exits have no byte limit.
            let marker = entry.path().with_extension("summary-bytes");
            let limit = match fs::symlink_metadata(&marker) {
                Err(err) if err.kind() == ErrorKind::NotFound => u64::MAX,
                Ok(meta) if meta.is_file() && meta.len() == 8 => {
                    let mut bytes = [0; 8];
                    if fs::File::open(marker)
                        .and_then(|mut file| file.read_exact(&mut bytes))
                        .is_err()
                    {
                        continue;
                    }
                    u64::from_le_bytes(bytes)
                }
                _ => continue,
            };
            let mut reader = BufReader::new(file.take(limit));
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                if dfl::cancel::stopping() {
                    return;
                }
                if !line.ends_with('\n') {
                    break;
                }
                if let Some(event) = parse_json_line(&line) {
                    // Like the adapter, keep only the prefix before a bad turn.
                    match add_turn(&mut attempt, &event) {
                        Ok(reported) => tokens_reported |= reported,
                        Err(_) => break,
                    }
                }
                line.clear();
            }
            if total.merge(&attempt).is_err() {
                // Older logs lack rejection markers. Directory order cannot
                // tell us which parallel attempt won, so omit both totals.
                return;
            }
        }
        self.tokens = tokens_reported.then_some(total.total_tokens);
        self.cost = total.cost_reported.then_some(total.cost_total);
    }
}

fn add_turn(stats: &mut PiStats, event: &Json) -> std::result::Result<bool, String> {
    match event.get("type").and_then(Json::as_str) {
        Some("turn_end") => {
            let usage = event.get("message").and_then(|m| m.get("usage"));
            let mut turn = PiStats::pi_turn(usage)?;
            if !turn.cost_total.is_finite() || turn.cost_total < 0.0 {
                turn.cost_total = 0.0;
                turn.cost_reported = false;
            }
            stats.merge(&turn)?;
            Ok(usage.is_some_and(|usage| {
                ["totalTokens", "input", "output", "cacheRead", "cacheWrite"]
                    .iter()
                    .any(|key| usage.get(key).and_then(Json::as_u64).is_some())
            }))
        }
        Some("turn.completed") => {
            let usage = event.get("usage");
            stats.merge(&PiStats::codex_turn(usage)?)?;
            Ok(usage.is_some())
        }
        _ => Ok(false),
    }
}

struct LoggedStep {
    agent_log: Option<PathBuf>,
    name: String,
    elapsed: Duration,
    ok: Option<bool>,
    end: u64,
}

#[derive(Default)]
struct StepSummary {
    logs: Option<PathBuf>,
    steps: HashMap<String, std::collections::VecDeque<LoggedStep>>,
    usage: Usage,
    rejected_stats: BTreeSet<PathBuf>,
}

impl StepSummary {
    fn match_leaf(&mut self, event: &Json, id: &str) -> Option<LoggedStep> {
        // Parallel branches can finish out of order. Never guess from timestamps
        // alone: earlier logs without IDs retain numbered labels.
        let attempts = self.steps.get_mut(id)?;
        let ts = event.get("ts")?.as_u64()?;
        // A correction consumes a successful adapter attempt before the final leaf.
        let ok = match event.get("type")?.as_str()? {
            "retry" if event.get("feedback").and_then(Json::as_str).is_some() => true,
            "leaf" => event.get("ok")?.as_bool()?,
            _ => return None,
        };
        while attempts.front().is_some_and(|s| s.end <= ts) {
            let step = attempts.pop_front()?;
            if step.ok == Some(ok) {
                return Some(step);
            }
        }
        None
    }
}

// Log files are optional and are not authoritative. Never follow step_log paths
// from records or expose the recorded environment, commands or system prompts.
fn agent_log(logs: &Path, recorded: &str) -> Option<PathBuf> {
    let name = Path::new(recorded).file_name()?.to_str()?;
    let number = name.strip_suffix("-agent.jsonl")?;
    (number.len() >= 3 && number.bytes().all(|b| b.is_ascii_digit())).then(|| logs.join(name))
}

fn step_summary(dir: &Path, journal: &Journal) -> Option<StepSummary> {
    let meta = journal.meta();
    let logs = match &meta.log_root {
        Some(root) => root.join(&meta.run_id),
        None => dir.join("logs"),
    };
    if !fs::symlink_metadata(&logs).ok()?.is_dir() {
        return None;
    }
    if let Some(base) = &meta.log_base {
        if !logs.canonicalize().ok()?.starts_with(base) {
            return None;
        }
    }
    let path = logs.join("run.jsonl");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let mut summary = StepSummary {
        logs: Some(logs.clone()),
        ..StepSummary::default()
    };
    let mut names = HashMap::new();
    for event in records(&raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            return None;
        }
        if event.get("run_id").and_then(Json::as_str) != Some(&meta.run_id) {
            continue;
        }
        if event.get("type").and_then(Json::as_str) == Some("stats") {
            summary.usage.tokens = event.get("total_tokens").and_then(Json::as_u64);
            summary.usage.cost = event.get("cost").and_then(Json::as_f64);
            continue;
        }
        let Some(step) = event.get("step").and_then(Json::as_u64) else {
            continue;
        };
        let kind = event.get("kind").and_then(Json::as_str).unwrap_or("step");
        match event.get("type").and_then(Json::as_str) {
            Some("step_start") => {
                let name = event.get("name").and_then(Json::as_str);
                let label = match event.get("agent").and_then(Json::as_str) {
                    Some(agent) => console::agent_label(name.unwrap_or(agent), agent),
                    None => name.unwrap_or(kind).to_string(),
                };
                let id = event
                    .get("step_id")
                    .and_then(Json::as_str)
                    .map(str::to_owned);
                names.insert(step, (clean(&label, false), id));
            }
            Some("step_end") => {
                let (name, id) = names
                    .remove(&step)
                    .unwrap_or_else(|| (clean(kind, false), None));
                let ok = event.get("ok").and_then(Json::as_bool);
                let ms = event.get("duration_ms").and_then(Json::as_u64);
                let end = event.get("ts").and_then(Json::as_u64);
                let agent_log = event
                    .get("step_log")
                    .and_then(Json::as_str)
                    .filter(|_| kind == "agent" && meta.agent_command.is_none())
                    .and_then(|path| agent_log(&logs, path));
                if event.get("stats_rejected").and_then(Json::as_bool) == Some(true) {
                    if let Some(path) = &agent_log {
                        summary.rejected_stats.insert(path.clone());
                    }
                }
                let (Some(id), Some(end)) = (id, end) else {
                    continue;
                };
                summary.steps.entry(id).or_default().push_back(LoggedStep {
                    agent_log,
                    name,
                    elapsed: ms.map(Duration::from_millis).unwrap_or(Duration::ZERO),
                    ok,
                    end,
                });
            }
            _ => {}
        }
    }
    Some(summary)
}

pub fn restore_logs(journal: &Journal, raw: &str) {
    let mut summary = journal
        .path()
        .parent()
        .and_then(|dir| step_summary(dir, journal));
    let mut logs = HashMap::new();
    for event in records(raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            break;
        }
        let Some(stmt) = event.get("stmt").and_then(Json::as_str) else {
            continue;
        };
        let log = summary
            .as_mut()
            .and_then(|s| s.match_leaf(&event, &journal::static_step_id(stmt)));
        if event.get("type").and_then(Json::as_str) == Some("leaf") {
            logs.insert(stmt.to_owned(), log.and_then(|s| s.agent_log));
        }
    }
    console::live_restore_logs(logs);
}

fn replay_steps(
    raw: &str,
    summary: &mut StepSummary,
    report: &mut Vec<console::ReportBlock>,
) -> Vec<(String, String, console::LiveStep)> {
    let mut steps = Vec::new();
    let mut previous: Option<(usize, String)> = None;
    for event in records(raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            break;
        }
        let kind = event.get("type").and_then(Json::as_str);
        if !matches!(kind, Some("leaf" | "decision" | "retry")) {
            continue;
        }
        let count = steps.len() + 1;
        let stmt = event.get("stmt").and_then(Json::as_str).unwrap_or_default();
        let id = journal::static_step_id(stmt);
        if kind == Some("retry") {
            summary.match_leaf(&event, &id);
            continue;
        }
        if kind == Some("decision") {
            let Some(value) = event.get("value").and_then(Json::as_bool) else {
                continue;
            };
            // Decisions record the tested value, not the source's optional else or limit.
            let (title, activity) = match id
                .rsplit_once("/cond:")
                .and_then(|(_, i)| i.parse::<u32>().ok())
            {
                Some(i) => (
                    "until",
                    format!("Iteration {i}: {}", if value { "#t → done" } else { "#f" }),
                ),
                None => (
                    "if",
                    if value {
                        "if #t → then"
                    } else {
                        "if #f → then skipped"
                    }
                    .to_owned(),
                ),
            };
            steps.push((
                format!("decision:{count}"),
                if title == "if" {
                    activity.clone()
                } else {
                    format!("until · {activity}")
                },
                console::LiveStep {
                    live_addr: None,
                    status: "done",
                    elapsed: Duration::ZERO,
                    order: count,
                    iteration: None,
                    answer: None,
                    activity: vec![activity],
                    agent_log: None,
                },
            ));
            continue;
        }
        let (name, elapsed, agent_log) = match summary.match_leaf(&event, &id) {
            Some(log) => (log.name, log.elapsed, log.agent_log),
            None => (format!("Step {count}"), Duration::ZERO, None),
        };
        let output = event.get("output").and_then(Json::as_str);
        let step = console::LiveStep {
            live_addr: None,
            status: if event.get("ok").and_then(Json::as_bool) == Some(true) {
                "done"
            } else {
                "failed"
            },
            elapsed,
            order: count,
            iteration: None,
            agent_log,
            answer: output.map(|s| clean(s, true).into()),
            activity: event
                .get("error")
                .and_then(Json::as_str)
                .map(|s| clean(s, false))
                .into_iter()
                .collect(),
        };
        // Static IDs collapse loop iterations. The ordinal distinguishes every leaf.
        steps.push((format!("leaf:{count}"), name, step));
        if let Some(output) = output.filter(|s| !s.is_empty()) {
            if let Some((index, last)) = &previous {
                if last == output {
                    report.push(console::ReportBlock::Text(console::dim(&format!(
                        "  Output {count}: same as output {index}"
                    ))));
                    continue;
                }
            }
            report.push(console::saved_output_block(&clean(output, true), count));
            previous = Some((count, output.to_owned()));
        } else {
            previous = None;
        }
    }
    steps
}

pub fn view(dir: &Path, journal: &Journal, raw: &str, terminal: &mut Terminal) -> Result<()> {
    let session = Session::new(dir, journal, raw, false);
    let mut title = console::workflow_title(&journal.meta().root);
    if matches!(session.status.as_str(), "waiting" | "rejected") {
        title = format!("{} · {title}", session.status);
    }
    let _title = console::begin_run_title(console::title_enabled(true), &title);
    use console::ReportBlock::Text;
    let status = match session.status.as_str() {
        "done" => "completed",
        other => other,
    };
    let mut report = vec![
        Text(format!(
            "Read only — {status} session: {}",
            session.workflow
        )),
        Text(session.details()),
        Text(session.input_line().to_owned()),
    ];
    if status == "waiting" {
        report.push(Text(format!(
            "Inspect the request: dfl gate {}",
            clean(&session.id, false)
        )));
    }
    let mut summary = step_summary(dir, journal).unwrap_or_default();
    let steps = replay_steps(raw, &mut summary, &mut report);
    if dfl::cancel::stopping() {
        return Ok(());
    }
    let count = steps.len();
    if let Some(logs) = summary.logs {
        if journal.meta().agent_command.is_none()
            && summary.usage.tokens.is_none()
            && summary.usage.cost.is_none()
        {
            summary.usage.read_logs(&logs, &summary.rejected_stats);
        }
        report.push(Text(format!(
            "Logs: {}",
            clean(&logs.to_string_lossy(), false)
        )));
    }
    report.push(Text(format!(
        "Artifacts: {}",
        clean(&dir.join("artifacts").to_string_lossy(), false)
    )));
    let elapsed = session
        .time
        .start
        .map(|_| duration(session.time.elapsed))
        .unwrap_or_else(|| "?".into());
    let mut stats = vec![
        format!("Elapsed: {elapsed}"),
        format!("Recorded steps: {count}"),
    ];
    if let Some(tokens) = summary.usage.tokens {
        stats.push(format!("Tokens: {}", console::format_count(tokens)));
    }
    if let Some(cost) = summary.usage.cost {
        stats.push(format!("Cost: {}", console::format_cost(cost)));
    }
    crate::tui::dashboard::read_only(
        terminal,
        dir,
        session.auto_apply,
        title,
        steps,
        report,
        stats,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfl::journal::{JournalMeta, RunLock};

    #[test]
    fn utc_dates_handle_leap_years_and_centuries() {
        assert_eq!(timestamp(0), "1970-01-01 00:00 UTC");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29 00:00 UTC");
        assert_eq!(timestamp(4_107_542_460 * 1000), "2100-03-01 00:01 UTC");
        assert_eq!(timestamp(146_097 * 86_400_000), "2370-01-01 00:00 UTC");
    }

    #[test]
    fn replay_keeps_unicode_and_only_complete_records() {
        assert_eq!(clean("日\n🌱\x1b[2J\r", true), "日\n🌱 [2J ");
        assert_eq!(
            records("ok\n\nnext\npartial").collect::<Vec<_>>(),
            ["ok", "next"]
        );
    }

    #[test]
    fn replay_keeps_loop_occurrences_even_when_outputs_repeat() {
        let raw = r#"{"type":"leaf","stmt":"root/6:iter:1/6:stmt:0","ok":true,"ts":10,"output":"same"}
{"type":"retry","stmt":"root/6:iter:2/6:stmt:0","feedback":"fix","ts":16}
{"type":"leaf","stmt":"root/6:iter:2/6:stmt:0","ok":true,"ts":20,"output":"same"}
{"type":"leaf","stmt":"root/6:stmt:1","ok":false,"ts":21,"output":null}
"#;
        let mut summary = StepSummary::default();
        for end in [9, 15, 19] {
            summary
                .steps
                .entry("root/stmt:0".into())
                .or_default()
                .push_back(LoggedStep {
                    name: "writer".into(),
                    agent_log: Some(format!("{end:03}-agent.jsonl").into()),
                    elapsed: Duration::from_millis(end),
                    ok: Some(true),
                    end,
                });
        }
        let mut report = Vec::new();
        let steps = replay_steps(raw, &mut summary, &mut report);
        assert_eq!(steps.len(), 3);
        assert_ne!(steps[0].0, steps[1].0);
        assert_eq!(
            steps[1].2.agent_log.as_deref(),
            Some(Path::new("019-agent.jsonl"))
        );
        assert_eq!(
            agent_log(Path::new("logs"), "../009-agent.jsonl"),
            Some("logs/009-agent.jsonl".into())
        );
        assert!(agent_log(Path::new("logs"), "../env").is_none());
        assert_eq!(steps[1].1, "writer");
        assert_eq!(steps[1].2.answer.as_deref(), Some("same"));
        assert_eq!(steps[1].2.elapsed, Duration::from_millis(19));
        assert!(report
            .iter()
            .flat_map(|block| block.lines(80))
            .any(|line| line.contains("same as output 1")));
        assert_eq!(steps[2].2.status, "failed");
        assert_eq!(steps[2].2.elapsed, Duration::ZERO);
    }

    #[test]
    fn usage_counts_only_completed_turns() {
        let (base, _journal) = history_journal();
        let lines = [
            r#"{"type":"message_end","message":{"usage":{"totalTokens":42}}}"#,
            r#"{"type":"turn_end","message":{"usage":{"totalTokens":42,"cost":{"total":0.125}}}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":3,"output_tokens":2}}"#,
        ];
        fs::write(base.join("001-agent.jsonl"), lines.join("\n") + "\n").unwrap();
        let mut usage = Usage::default();
        usage.read_logs(&base, &BTreeSet::new());
        assert_eq!(usage.tokens, Some(54));
        assert_eq!(usage.cost, Some(0.125));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn usage_ignores_complete_turns_drained_after_stop() {
        let (base, _journal) = history_journal();
        let pi = "{\"type\":\"turn_end\",\"message\":{\"usage\":{\"totalTokens\":42,\"cost\":{\"total\":0.125}}}}\r\n";
        let codex = r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":2}}"#;
        let log = base.join("001-agent.jsonl");
        fs::write(&log, format!("{pi}{codex}\n{pi}")).unwrap();
        let marker = log.with_extension("summary-bytes");
        fs::write(&marker, (pi.len() as u64).to_le_bytes()).unwrap();
        let mut usage = Usage::default();
        usage.read_logs(&base, &BTreeSet::new());
        assert_eq!((usage.tokens, usage.cost), (Some(42), Some(0.125)));
        fs::write(&marker, 0u64.to_le_bytes()).unwrap();
        usage.read_logs(&base, &BTreeSet::new());
        assert_eq!((usage.tokens, usage.cost), (None, None));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn elapsed_excludes_pauses_and_unrecorded_downtime() {
        let raw = r#"{"type":"meta","ts":100}
{"type":"status","status":"interrupted","ts":120}
{"type":"status","status":"running","ts":1000}
{"type":"leaf","ts":1050}
{"type":"status","status":"running","ts":2000}
{"type":"leaf","ts":2010}
"#;
        let time = timing(raw, None);
        assert_eq!(time.start, Some(100));
        assert_eq!(time.latest, Some(2010));
        assert_eq!(time.elapsed, 80);
        assert_eq!(timing(raw, Some(2020)).elapsed, 90);
        let done = raw.to_owned() + "{\"type\":\"status\",\"status\":\"done\",\"ts\":2030}\n";
        assert_eq!(timing(&done, Some(3000)).elapsed, 100);
    }

    fn history_journal() -> (PathBuf, Journal) {
        let base = std::env::temp_dir().join(format!(
            "dfl-history-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let workspace = base.join("sub");
        let id = "run-1";
        let dir = workspace.join(".dfl/runs").join(id);
        let path = dir.join(JOURNAL_FILE);
        let journal = Journal::create(
            &path,
            JournalMeta {
                run_id: id.into(),
                root: base.join("Example.dfl"),
                root_fingerprint: "abc".into(),
                base_workspace: base.clone(),
                program_workspace: workspace.clone(),
                params: [("prompt".into(), "Привет\n🌱".into())].into(),
                log_root: None,
                log_base: None,
                pi_tokens: Some(vec!["pi".into()]),
                codex_tokens: None,
                agent_command: None,
                models: Default::default(),
                agent_vars: Default::default(),
                agent_timeout: Duration::from_secs(1),
                bash_timeout: Duration::from_secs(1),
            },
        )
        .unwrap();
        (base, journal)
    }

    #[test]
    fn history_decodes_turn_types_before_checking_usage_overflow() {
        let (base, _journal) = history_journal();
        for (events, cost) in [
            (
                r#"{"type":"turn\u005fend","message":{"usage":{"totalTokens":18446744073709551615,"cost":{"total":0.5}}}}
{"type":"turn_end","message":{"usage":{"totalTokens":1,"cost":{"total":1}}}}
"#,
                Some(0.5),
            ),
            (
                r#"{"type":"turn\u002ecompleted","usage":{"input_tokens":18446744073709551615,"output_tokens":0}}
{"type":"turn.completed","usage":{"input_tokens":0,"output_tokens":1}}
"#,
                None,
            ),
        ] {
            fs::write(base.join("001-agent.jsonl"), events).unwrap();
            let mut usage = Usage::default();
            usage.read_logs(&base, &BTreeSet::new());
            assert_eq!(usage.tokens, Some(u64::MAX), "{events}");
            assert_eq!(usage.cost, cost, "{events}");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn history_excludes_rejected_attempts_and_stops_at_overflowing_turns() {
        let (base, journal) = history_journal();
        let dir = journal.path().parent().unwrap();
        let logs = dir.join("logs");
        fs::create_dir(&logs).unwrap();
        let first = logs.join("001-agent.jsonl");
        let second = logs.join("002-agent.jsonl");
        fs::write(
            first,
            r#"{"type":"turn_end","message":{"usage":{"totalTokens":1,"cost":{"total":1}}}}
{"type":"turn_end","message":{"usage":{"totalTokens":9223372036854775807}}}
"#,
        )
        .unwrap();
        fs::write(&second, r#"{"type":"turn_end","message":{"usage":{"input":1,"cacheWrite":9223372036854775807,"cost":{"total":0.25}}}}
"#).unwrap();
        let mut legacy = Usage::default();
        legacy.read_logs(&logs, &BTreeSet::new());
        assert_eq!((legacy.tokens, legacy.cost), (None, None));

        // The earlier log belongs to the branch that finished last. An
        // execution error can mask the overflow in the step's error text.
        fs::write(logs.join("run.jsonl"), r#"{"run_id":"run-1","step":2,"kind":"agent","type":"step_end","step_log":"002-agent.jsonl","ok":true}
{"run_id":"run-1","step":1,"kind":"agent","type":"step_end","step_log":"001-agent.jsonl","ok":false,"error":"exit 7","stats_rejected":true}
"#).unwrap();
        let mut summary = step_summary(dir, &journal).unwrap();
        summary.usage.read_logs(&logs, &summary.rejected_stats);
        assert_eq!(summary.usage.tokens, Some(1 << 63));
        assert_eq!(summary.usage.cost, Some(0.25));

        let later = r#"{"type":"turn_end","message":{"usage":{"cost":{"total":2}}}}"#;
        for (tokens, invalid) in [
            (
                0,
                r#"{"type":"turn_end","message":{"usage":{"input":18446744073709551615,"cacheWrite":1,"cost":{"total":1}}}}"#,
            ),
            (
                0,
                r#"{"type":"turn.completed","usage":{"input_tokens":18446744073709551615,"output_tokens":1}}"#,
            ),
            (
                u64::MAX,
                r#"{"type":"turn_end","message":{"usage":{"totalTokens":1,"cost":{"total":1}}}}"#,
            ),
        ] {
            let valid = format!(
                r#"{{"type":"turn_end","message":{{"usage":{{"totalTokens":{tokens},"cost":{{"total":0.5}}}}}}}}"#
            );
            fs::write(&second, format!("{valid}\n{invalid}\n{later}\n")).unwrap();
            let mut usage = Usage::default();
            usage.read_logs(&logs, &summary.rejected_stats);
            assert_eq!(usage.tokens, Some(tokens), "{invalid}");
            assert_eq!(usage.cost, Some(0.5), "{invalid}");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn discovery_respects_locators_locks_and_journal_contents() {
        let (base, journal) = history_journal();
        let workspace = base.join("sub");
        let id = "run-1";
        let path = journal.path().to_path_buf();
        let dir = path.parent().unwrap().to_path_buf();
        let unrelated = base.join("other");
        journal::write_locator(&unrelated, id, &dir).unwrap();
        assert!(sessions(&unrelated).unwrap().is_empty());
        journal::write_locator(&base, id, &dir).unwrap();
        journal::write_locator(&base, "alias", &dir).unwrap();
        journal::write_locator(&workspace, id, &dir).unwrap();
        let lock = RunLock::acquire(&dir, id).unwrap();
        fs::write(dir.join(".lock"), "1234").unwrap();
        #[cfg(unix)]
        assert_eq!(sessions(&base).unwrap()[0].status, "active");
        drop(lock);
        assert_eq!(sessions(&base).unwrap()[0].status, "interrupted");
        assert_eq!(fs::read_to_string(dir.join(".lock")).unwrap(), "1234");
        for status in ["waiting", "rejected"] {
            journal.set_status(status).unwrap();
            let session = inspect(&base, id).unwrap();
            assert_eq!(session.read_only(), status == "rejected");
            assert!(session.details().contains(status));
            if session.read_only() {
                read_only_snapshot(&base, &session).unwrap();
            }
        }
        journal.record_leaf_ok("stmt:0", Some("result")).unwrap();
        journal.set_status("done").unwrap();
        let raw = fs::read_to_string(&path).unwrap() + "{\"incomplete\":";
        fs::write(&path, &raw).unwrap();
        for root in [&base, &workspace] {
            let list = sessions(root).unwrap();
            assert_eq!(list.len(), 1);
            let session = &list[0];
            assert_eq!(session.status, "done");
            assert!(!session.matches("пример"));
            for query in ["example", "привет 🌱", "run-1"] {
                assert!(session.matches(query));
            }
        }
        let selected = inspect(&base, id).unwrap();
        let (_, snapshot) = read_only_snapshot(&base, &selected).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        fs::write(&path, snapshot).unwrap();
        journal.set_status("running").unwrap();
        assert!(read_only_snapshot(&base, &selected).is_err());
        let raw = fs::read_to_string(&path).unwrap();
        fs::write(&path, raw.replacen('{', r#"{"isolate":true,"#, 1)).unwrap();
        let stopped = inspect(&base, id).unwrap();
        assert!(!stopped.read_only());
        fs::write(dir.join("discarded"), "").unwrap();
        assert!(stopped.read_only());
        let (isolated, raw) = read_only_snapshot(&base, &stopped).unwrap();
        assert!(!Session::new(&dir, &isolated, &raw, true).read_only());
        journal.set_status("failed").unwrap();
        assert!(inspect(&base, id).unwrap().read_only());
        assert!(step_summary(&dir, &journal).is_none());
        fs::create_dir(dir.join("logs")).unwrap();
        fs::write(dir.join("logs/run.jsonl"), concat!(
            "{\"run_id\":\"run-1\",\"step\":1,\"type\":\"step_start\",\"agent\":\"writer\",\"prompt\":\"sensitive prompt\"}\n",
            "{\"run_id\":\"run-1\",\"step\":1,\"type\":\"step_end\",\"ok\":true,\"duration_ms\":1000}\n",
        )).unwrap();
        let summary = step_summary(&dir, &journal).unwrap();
        assert_eq!(summary.logs.unwrap(), dir.join("logs"));
        assert!(summary.steps.is_empty(), "legacy log without step IDs");
        fs::remove_dir_all(base).unwrap();
    }
}
