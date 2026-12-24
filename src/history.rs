//! Interactive session discovery and replay. Neither operation repairs a journal,
//! writes a PID, opens workflow sources, or invokes an adapter.
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::terminal::{Key, Terminal};
use dfl::console;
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
            dir: dir.to_owned(),
            time: timing(raw, now),
        }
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

fn completed_snapshot(base: &Path, session: &Session) -> Result<(Journal, String)> {
    let dir = journal::locate_run_dir(base, &session.id)?;
    if dir != session.dir {
        return Err(Error::runtime(
            "completed session directory changed during selection",
            None,
        ));
    }
    let (journal, raw) = Journal::inspect_snapshot(&dir.join(JOURNAL_FILE))?;
    if journal.meta().run_id != session.id || journal.status() != "done" {
        return Err(Error::runtime(
            "completed session changed during selection",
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

fn sessions(base: &Path) -> Result<Vec<Session>> {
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
    let mut items = Vec::new();
    for id in ids {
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
        let action = match found.get(selected).map(|s| s.status.as_str()) {
            Some("done") => "view",
            Some("failed") => "retry",
            Some("active") => "refresh",
            _ => "resume",
        };
        let esc = if searching { "clear" } else { "cancel" };
        let mut screen = format!(
            "\x1b[H\x1b[2JResume sessions ({})   ↑/↓ select   Enter {action}   / search   Esc {esc}\n",
            found.len()
        );
        let active = found.get(selected).is_some_and(|s| s.status == "active");
        let rows = console::terminal_size_for_fd(1).map_or(24, |(rows, _)| rows);
        // Reserve the header, optional footer lines and the final newline.
        let available = rows.saturating_sub(2 + usize::from(active) + usize::from(searching));
        let page = (available / 3).max(1);
        let first = selected.saturating_sub(page - 1);
        for (i, session) in found.iter().enumerate().skip(first).take(page) {
            if i == selected {
                let _ = writeln!(
                    screen,
                    "{}",
                    console::bold_cyan(&format!("❯ {}", session.workflow))
                );
            } else {
                let _ = writeln!(screen, "  {}", session.workflow);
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
            screen.push_str("Session is active. Press Enter to refresh.\n");
        }
        if searching {
            let _ = writeln!(screen, "Search: {query}");
        }
        let lines = screen
            .lines()
            .map(console::fit_output_line)
            .collect::<Vec<_>>();
        console::stdout_unlimited_block(&lines.join("\n"));
        match terminal.key()? {
            Key::Exit => return Err(Error::interrupted("session selection interrupted")),
            Key::Esc if searching => {
                searching = false;
                query.clear();
                selected = 0;
            }
            Key::Esc => return Ok(None),
            Key::Enter => {
                if let Some(session) = found.get(selected) {
                    if session.status == "done" {
                        drop(_screen);
                        let (journal, raw) = completed_snapshot(base, session)?;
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

// Log files are optional and are not authoritative. Never follow step_log paths
// from records or expose the recorded environment, commands or system prompts.
fn step_summary(dir: &Path, journal: &Journal) -> Option<String> {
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
    let mut text = format!("Logs: {}\n", clean(&logs.to_string_lossy(), false));
    let mut names = HashMap::new();
    for event in records(&raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            return None;
        }
        if event.get("run_id").and_then(Json::as_str) != Some(&meta.run_id) {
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
                names.insert(step, clean(&label, false));
            }
            Some("step_end") => {
                let name = names.remove(&step).unwrap_or_else(|| clean(kind, false));
                let status = if event.get("ok").and_then(Json::as_bool) == Some(true) {
                    "ok"
                } else {
                    "failed"
                };
                let elapsed = event
                    .get("duration_ms")
                    .and_then(Json::as_u64)
                    .map(duration)
                    .unwrap_or_default();
                let _ = writeln!(text, "  {step}. {name}  {status}  {elapsed}");
            }
            _ => {}
        }
    }
    Some(text)
}

pub fn view(dir: &Path, journal: &Journal, raw: &str, terminal: &mut Terminal) -> Result<()> {
    let meta = journal.meta();
    let title = console::workflow_title(&meta.root, &meta.params, &[]);
    let _title = console::begin_run_title(console::title_enabled(true), &format!("✓ {title}"));
    let session = Session::new(dir, journal, raw, false);
    console::stdout_unlimited_line(&format!(
        "Read only — completed session: {}\n{}\n{}",
        session.workflow,
        session.details(),
        session.input_line()
    ));
    if let Some(summary) = step_summary(dir, journal) {
        console::stdout_unlimited_block(&summary);
    }
    // Only the journal preserves execution order across nested programs and
    // retries. Leaf outputs can also come from bash, return and run-file.
    let mut count = 0;
    let mut previous: Option<(usize, String)> = None;
    for event in records(raw).filter_map(parse_json_line) {
        if dfl::cancel::stopping() {
            return Ok(());
        }
        if event.get("type").and_then(Json::as_str) != Some("leaf") {
            continue;
        }
        count += 1;
        if let Some(output) = event
            .get("output")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
        {
            // Older journals do not distinguish a return from another step.
            // Keep a reference for identical consecutive results, not a second copy.
            if let Some((index, last)) = &previous {
                if last == output {
                    console::stdout_unlimited_line(&console::dim(&format!(
                        "  Output {count}: same as output {index}"
                    )));
                    continue;
                }
            }
            console::stdout_unlimited_block(&console::saved_output_block(
                &clean(output, true),
                count,
            ));
            previous = Some((count, output.to_owned()));
        } else {
            previous = None;
        }
    }
    console::stdout_unlimited_line(&format!(
        "Done: {count} recorded steps.\nArtifacts: {}",
        clean(&dir.join("artifacts").to_string_lossy(), false)
    ));
    console::stdout_unlimited_line("Read only · Ctrl+C exit");
    while terminal.key()? != Key::Exit {}
    Ok(())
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

    #[test]
    fn discovery_respects_locators_locks_and_journal_contents() {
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
        let (_, snapshot) = completed_snapshot(&base, &selected).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        fs::write(&path, snapshot).unwrap();
        journal.set_status("running").unwrap();
        assert!(completed_snapshot(&base, &selected).is_err());
        assert!(step_summary(&dir, &journal).is_none());
        fs::create_dir(dir.join("logs")).unwrap();
        fs::write(dir.join("logs/run.jsonl"), concat!(
            "{\"run_id\":\"run-1\",\"step\":1,\"type\":\"step_start\",\"agent\":\"writer\",\"prompt\":\"sensitive prompt\"}\n",
            "{\"run_id\":\"run-1\",\"step\":1,\"type\":\"step_end\",\"ok\":true,\"duration_ms\":1000}\n",
        )).unwrap();
        let summary = step_summary(&dir, &journal).unwrap();
        assert!(summary.contains("writer  ok  1.000s"));
        assert!(!summary.contains("sensitive prompt"));
        fs::remove_dir_all(base).unwrap();
    }
}
