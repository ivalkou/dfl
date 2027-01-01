//! In-memory progress for the live workflow view. Never write to the terminal here:
//! adapter callbacks can enter this module while holding the stdout lock.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use dfl::backend::TrackOutcome;
use dfl::style::{color_out, output_wrap_width, ReportBlock};
use dfl::text::{collect_escape_sequence, format_cost, format_count, skip_escape};

#[derive(Clone, Debug)]
pub struct LiveStep {
    pub status: &'static str,
    pub elapsed: Duration,
    pub order: usize,
    pub iteration: Option<(u32, u32)>,
    pub item: Option<u32>,
    pub activity: Vec<String>,
    pub agent_log: Option<std::path::PathBuf>,
    pub answer: Option<Arc<str>>,
}

const MAX_ACTIVITY: usize = 32;
const MAX_CHARS: usize = 512;

struct Entry {
    status: &'static str,
    started: Instant,
    elapsed: Option<Duration>,
    order: usize,
    iteration: Option<(u32, u32)>,
    items: Option<Box<Items>>,
    agent_step: Option<usize>,
    agent_log: Option<std::path::PathBuf>,
    activity: Vec<(Option<String>, String)>,
    answer: Option<Arc<str>>,
}

impl Entry {
    fn finish(&mut self, status: &'static str) {
        if self.status == "running" {
            // Restored entries already carry the duration of the recorded attempt.
            self.elapsed.get_or_insert_with(|| self.started.elapsed());
            self.status = status;
            self.agent_step = None;
            // An interrupted step may still have more previews than the history limit.
            let excess = self.activity.len().saturating_sub(MAX_ACTIVITY);
            self.activity.drain(..excess);
        }
    }

    fn update(&mut self, key: Option<&str>, text: &str, finished: bool) {
        let line = if key.is_some() {
            tool_block(text)
        } else {
            plain(text)
        };
        let preview = if finished {
            None
        } else {
            key.map(str::to_owned)
        };
        let existing = key.and_then(|key| {
            self.activity
                .iter()
                .position(|(id, _)| id.as_deref() == Some(key))
        });
        match existing {
            Some(i) if line.is_empty() => {
                self.activity.remove(i);
            }
            Some(i) => self.activity[i] = (preview, line),
            None if !line.is_empty() => self.activity.push((preview, line)),
            None => return,
        }
        // Only concurrent calls may exceed the limit. Trim again on completion.
        if self.activity.len() > MAX_ACTIVITY {
            if let Some(i) = self.activity.iter().position(|(id, _)| id.is_none()) {
                self.activity.remove(i);
            }
        }
    }
}

// Preserve the compact adapter renderer's typography and error rows. Never
// forward cursor commands, OSC links, or arbitrary styling from tool arguments.
fn tool_block(text: &str) -> String {
    safe_block(text.trim_start(), MAX_CHARS)
}
pub fn replay_tool_block(text: &str) -> String {
    safe_block(text.trim_start(), usize::MAX)
}

fn safe_block(text: &str, mut remaining: usize) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut styled = false;
    while let Some(c) = chars.next() {
        if remaining == 0 {
            out.push('…');
            break;
        }
        remaining -= 1;
        match c {
            '\x1b' => {
                let code = collect_escape_sequence(c, &mut chars);
                if color_out()
                    && matches!(
                        code.as_str(),
                        "\x1b[0m"
                            | "\x1b[1m"
                            | "\x1b[2m"
                            | "\x1b[3m"
                            | "\x1b[33m"
                            | "\x1b[35m"
                            | "\x1b[1;31m"
                            | "\x1b[1;32m"
                            | "\x1b[1;33m"
                            | "\x1b[31m"
                            | "\x1b[32m"
                            | "\x1b[36m"
                            | "\x1b[1;35m"
                            | "\x1b[1;36m"
                    )
                {
                    styled = code != "\x1b[0m";
                    out.push_str(&code);
                }
            }
            '\n' => out.push(c),
            c if c.is_control() => out.push(' '),
            _ => out.push(c),
        }
    }
    if styled {
        out.push_str("\x1b[0m");
    }
    out
}

pub(super) fn plain(text: &str) -> String {
    let mut chars = text.chars().peekable();
    let mut line = String::new();
    let mut count = 0;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape(&mut chars);
            continue;
        }
        if count == MAX_CHARS {
            line.push('…');
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if line.is_empty() || line.ends_with(' ') {
                continue;
            }
            line.push(' ');
        } else {
            line.push(ch);
        }
        count += 1;
    }
    if line.ends_with(' ') {
        line.pop();
    }
    line
}

// A journaled step may have a recorded duration but no agent log (e.g. shell).
type RestoredLogs = HashMap<String, (Option<std::path::PathBuf>, Duration)>;

#[derive(Default)]
struct State {
    run_dir: Option<std::path::PathBuf>,
    messages: Vec<(ReportBlock, bool)>,
    steps: HashMap<String, Entry>,
    restored_logs: RestoredLogs,
    summary: Option<String>,
    resume_line: Option<String>,
    stats: String,
    current: HashMap<ThreadId, Vec<String>>,
    order: usize,
}

impl State {
    fn current(&mut self) -> Option<&mut Entry> {
        let id = self.current.get(&thread::current().id())?.last()?;
        self.steps.get_mut(id)
    }
}

// External shell adapters inherit the terminal. Hand it back once per overlapping
// group, then force a complete redraw even if no monitor tick saw the handoff.
static EXTERNAL: Mutex<(usize, bool)> = Mutex::new((0, false));

pub fn live_draw(draw: impl FnOnce(bool)) {
    let mut external = super::lock(&EXTERNAL);
    if external.0 == 0 {
        draw(std::mem::take(&mut external.1));
    }
}

pub(crate) struct External;
impl Drop for External {
    fn drop(&mut self) {
        let mut external = super::lock(&EXTERNAL);
        external.0 -= 1;
        if external.0 == 0 {
            super::write_stdout_raw(b"\x1b[?1049h\x1b[?25l");
            external.1 = true;
        }
    }
}
pub(crate) fn external(line: &str) -> External {
    let mut external = super::lock(&EXTERNAL);
    if external.0 == 0 {
        super::write_stdout_raw(b"\x1b[0m\x1b[?25h\x1b[?1049l");
    }
    external.0 += 1;
    super::write_stdout_raw(format!("{}  [Ctrl+C] interrupt\n", plain(line)).as_bytes());
    External
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn live_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn live_set_run_dir(dir: &std::path::Path) {
    if let Some(state) = lock().as_mut() {
        state.run_dir = Some(dir.to_owned());
    }
}

pub fn live_run_dir() -> Option<std::path::PathBuf> {
    lock().as_ref()?.run_dir.clone()
}

pub fn live_start() {
    let mut state = lock();
    *state = Some(State::default());
    ACTIVE.store(true, Ordering::Release);
}

fn live_stop() {
    let mut state = lock();
    ACTIVE.store(false, Ordering::Release);
    *state = None;
}

pub(crate) fn defer(text: &str, stderr: bool) {
    let text = safe_block(text, usize::MAX);
    defer_block(ReportBlock::Text(text), stderr);
}

pub(super) fn defer_block(text: ReportBlock, stderr: bool) {
    if let Some(state) = lock().as_mut() {
        state.messages.push((text, stderr));
    }
}

// Only copy new output; a long answer should not block the runner on every tick.
pub fn partial_report(from: usize) -> Vec<ReportBlock> {
    let state = lock();
    let Some(state) = state.as_ref() else {
        return vec![];
    };
    state
        .messages
        .iter()
        .filter(|(_, stderr)| !stderr)
        .skip(from)
        .map(|(text, _)| text.clone())
        .collect()
}

pub fn live_report(failed: bool) -> Option<(Vec<ReportBlock>, String)> {
    let state = lock();
    let state = state.as_ref()?;
    Some((
        state
            .messages
            .iter()
            .filter(|(_, stderr)| !stderr)
            .map(|(text, _)| text.clone())
            .chain(std::iter::once(ReportBlock::Text(state.summary.clone()?)))
            .chain(state.resume_line.clone().map(ReportBlock::Resume))
            .chain(
                state
                    .messages
                    .iter()
                    .filter(|(_, stderr)| failed && *stderr)
                    .map(|(text, _)| text.clone()),
            )
            .collect(),
        state.stats.clone(),
    ))
}

// Replace only the dashboard's final statistics, keeping the runner's exact
// recovery command (including its workspace and read-only distinction).
pub fn live_exit_report(report: String) {
    if let Some(state) = lock().as_mut() {
        state.summary = Some(report);
        state.stats.clear();
    }
}

pub fn live_finish() {
    let state = lock().take();
    live_stop();
    if let Some(state) = state {
        let width = output_wrap_width();
        for (block, stderr) in state.messages {
            let text = block.render(width, color_out());
            if stderr {
                super::stderr_line(&text);
            } else {
                super::stdout_unlimited_block(&text);
            }
        }
        if let Some(text) = state.summary {
            super::stdout_unlimited_block(&state.stats);
            super::stdout_unlimited_block(&text);
            if let Some(line) = state.resume_line {
                super::stdout_unlimited_line(&line);
            }
        }
    }
}

pub fn live_clear_resume() {
    if let Some(state) = lock().as_mut() {
        state.resume_line = None;
    }
}

pub(crate) fn live_summary(text: String, stats: String, resume_line: Option<String>) {
    if let Some(state) = lock().as_mut() {
        state.stats = stats;
        state.summary = Some(text);
        state.resume_line = resume_line;
    }
}

/// Execution status is independent of the selected node and Follow mode.
pub fn live_status() -> Option<String> {
    // Snapshot the guards separately: never hold the stdout and live locks together.
    let activities = super::lock_stdout_state().activities.clone();
    if activities.is_empty() {
        return None;
    }
    let mut tools = HashMap::<usize, String>::new();
    if let Some(state) = lock().as_ref() {
        for entry in state.steps.values() {
            let Some(step) = entry.agent_step else {
                continue;
            };
            for (key, tool) in &entry.activity {
                if key.is_some() {
                    let previews = tools.entry(step).or_default();
                    previews.push(' ');
                    previews.push_str(tool.lines().next().unwrap_or_default());
                }
            }
        }
    }
    let parallel = activities.len() > 1;
    let mut status = String::new();
    for mut activity in activities {
        if !status.is_empty() {
            status.push('\n');
        }
        activity.agent = plain(&activity.agent);
        status.push_str(&super::cyan(super::spinner_frame(
            activity.started.elapsed(),
        )));
        status.push(' ');
        status.push_str(&super::render_activity(
            &activity,
            parallel,
            tools.get(&activity.step).map(String::as_str),
        ));
    }
    Some(status)
}

pub fn live_usage() -> String {
    let stdout = super::lock_stdout_state();
    let Some(footer) = &stdout.footer else {
        return String::new();
    };
    let mut usage = String::new();
    if footer.usage.total_tokens > 0 {
        usage = format!("{} tok", format_count(footer.usage.total_tokens));
    }
    if footer.usage.cost_reported {
        usage.push_str(&format!("  {}", format_cost(footer.usage.cost_total)));
    }
    usage
}

// Keep worker events separate by runtime address. The static tree has one
// body, so show the newest active item, then the last completed one.
#[derive(Default)]
struct Items {
    active: Vec<u32>,
    retained: Option<(u32, ItemOutcome)>,
}

// Higher priority wins regardless of worker completion order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ItemOutcome {
    Done,
    Suspended,
    Failed,
    Interrupted,
}

impl Items {
    fn visible(&self) -> Option<u32> {
        self.active
            .last()
            .copied()
            .or(self.retained.map(|(i, _)| i))
    }
}

fn item_parent(addr: &str) -> Option<(&str, u32)> {
    let (parent, segment) = addr.rsplit_once('/')?;
    let (_, index) = segment.split_once(":iter:")?;
    Some((parent, index.parse().ok()?))
}

struct ItemGuard {
    parent: String,
    index: u32,
    outcome: ItemOutcome,
}

impl Drop for ItemGuard {
    fn drop(&mut self) {
        let mut guard = lock();
        let Some(state) = guard.as_mut() else { return };
        let Some(step) = state.steps.get_mut(&self.parent) else {
            return;
        };
        let Some(items) = &mut step.items else { return };
        items.active.retain(|i| *i != self.index);
        if self.outcome == ItemOutcome::Done {
            if let Some((completed, total)) = &mut step.iteration {
                *completed = completed.saturating_add(1).min(*total);
            }
        }
        // Keep the last success, but break ties between errors by input index.
        let discard = match items.retained {
            Some((index, outcome))
                if outcome > self.outcome
                    || (outcome == self.outcome
                        && outcome != ItemOutcome::Done
                        && index < self.index) =>
            {
                Some(self.index)
            }
            _ => items
                .retained
                .replace((self.index, self.outcome))
                .map(|(i, _)| i),
        };
        if let Some(previous) = discard {
            let addr = dfl::journal::extend_addr(&self.parent, &format!("iter:{previous}"));
            let prefix = format!("{addr}/");
            state.steps.retain(|key, _| !key.starts_with(&prefix));
        }
    }
}

pub fn live_steps() -> HashMap<String, LiveStep> {
    let state = lock();
    let Some(state) = state.as_ref() else {
        return HashMap::new();
    };
    let mut visible: HashMap<String, &Entry> = HashMap::new();
    for (addr, step) in &state.steps {
        // Never mix answers, logs or badges from different concurrent items.
        if addr.match_indices('/').any(|(i, _)| {
            item_parent(&addr[..i]).is_some_and(|(parent, index)| {
                state
                    .steps
                    .get(parent)
                    .and_then(|e| e.items.as_ref())
                    .is_some_and(|items| items.visible() != Some(index))
            })
        }) {
            continue;
        }
        let id = dfl::journal::static_step_id(addr);
        if !visible.get(&id).is_some_and(|old| old.order > step.order) {
            visible.insert(id, step);
        }
    }
    visible
        .into_iter()
        .map(|(id, step)| {
            let elapsed = step.elapsed.unwrap_or_else(|| step.started.elapsed());
            let snapshot = LiveStep {
                status: step.status,
                elapsed,
                answer: step.answer.clone(),
                agent_log: step.agent_log.clone(),
                order: step.order,
                iteration: step.iteration,
                item: step.items.as_ref().and_then(|items| items.visible()),
                activity: step
                    .activity
                    .iter()
                    .map(|(key, line)| {
                        if key.is_some() && step.status == "running" {
                            line.replacen('▸', super::spinner_frame(elapsed), 1)
                        } else {
                            line.clone()
                        }
                    })
                    .collect(),
            };
            (id, snapshot)
        })
        .collect()
}

// A scoped stack restores the enclosing statement after nested calls and unwinding.
struct Scope(&'static str);

impl Drop for Scope {
    fn drop(&mut self) {
        let mut state = lock();
        let Some(state) = state.as_mut() else { return };
        let thread = thread::current().id();
        if let Some(stack) = state.current.get_mut(&thread) {
            if let Some(id) = stack.pop() {
                if let Some(step) = state.steps.get_mut(&id) {
                    step.finish(self.0);
                }
            }
            if stack.is_empty() {
                state.current.remove(&thread);
            }
        }
    }
}

struct TrackGuard {
    restored: bool,
    scope: Scope,
}

pub fn track_begin(addr: &str) -> Box<dyn std::any::Any> {
    if !live_active() {
        return Box::new(());
    }
    let id = addr.to_owned();
    let mut restored = false;
    {
        let mut guard = lock();
        if let Some(state) = guard.as_mut() {
            if let Some((parent, index)) = item_parent(addr) {
                if let Some(items) = state
                    .steps
                    .get_mut(parent)
                    .and_then(|step| step.items.as_mut())
                {
                    items.active.push(index);
                    return Box::new(ItemGuard {
                        parent: parent.into(),
                        index,
                        outcome: ItemOutcome::Failed,
                    });
                }
            }
            state.order += 1;
            let log = state.restored_logs.remove(addr);
            restored = log.is_some();
            let (agent_log, elapsed) = log.unwrap_or_default();
            let entry = Entry {
                status: "running",
                started: Instant::now(),
                elapsed: restored.then_some(elapsed),
                order: state.order,
                iteration: None,
                items: None,
                agent_step: None,
                agent_log,
                activity: Vec::new(),
                answer: None,
            };
            state.steps.insert(id.clone(), entry);
            state
                .current
                .entry(thread::current().id())
                .or_default()
                .push(id);
        }
    }
    Box::new(TrackGuard {
        restored,
        scope: Scope("failed"),
    })
}

pub fn track_end(mut guard: Box<dyn std::any::Any>, outcome: TrackOutcome<'_>) {
    if let Some(item) = guard.downcast_mut::<ItemGuard>() {
        item.outcome = match outcome {
            TrackOutcome::Done => ItemOutcome::Done,
            TrackOutcome::Suspended => ItemOutcome::Suspended,
            TrackOutcome::Failed(_) => ItemOutcome::Failed,
            TrackOutcome::Interrupted => ItemOutcome::Interrupted,
        };
        return;
    }
    let Some(tracked) = guard.downcast_mut::<TrackGuard>() else {
        return;
    };
    match outcome {
        TrackOutcome::Done if tracked.restored => tracked.scope.0 = "restored",
        TrackOutcome::Done => tracked.scope.0 = "done",
        TrackOutcome::Suspended => tracked.scope.0 = "suspended",
        TrackOutcome::Interrupted => tracked.scope.0 = "interrupted",
        TrackOutcome::Failed(message) => {
            live_activity(message);
            tracked.scope.0 = "failed";
        }
    }
    drop(guard);
}

// A successful :on-fail branch must not turn its failed caller into a success.
pub(crate) fn live_failed() {
    if live_active() {
        if let Some(step) = lock().as_mut().and_then(State::current) {
            step.finish("failed");
        }
    }
}

pub fn live_restore_logs(logs: RestoredLogs) {
    if let Some(state) = lock().as_mut() {
        state.restored_logs = logs;
    }
}

pub(crate) fn live_agent_log(path: &std::path::Path) {
    if live_active() {
        if let Some(step) = lock().as_mut().and_then(State::current) {
            step.agent_log = Some(path.to_owned());
        }
    }
}

pub(super) fn live_agent_step() -> Option<usize> {
    lock().as_mut()?.current()?.agent_step
}

pub(crate) fn live_answer(text: Option<&str>) {
    if live_active() {
        if let Some(step) = lock().as_mut().and_then(State::current) {
            step.answer = text.map(Into::into);
        }
    }
}

pub(crate) fn live_iteration(iteration: u32, max: u32) {
    if !live_active() {
        return;
    }
    let mut guard = lock();
    let Some(state) = guard.as_mut() else { return };
    let Some(id) = state
        .current
        .get(&thread::current().id())
        .and_then(|stack| stack.last())
    else {
        return;
    };
    if let Some(step) = state.steps.get_mut(id) {
        step.iteration = Some((iteration, max));
        // Until starts at one. For-in declares its size once, before spawning workers.
        if iteration == 0 {
            step.items = Some(Box::default());
        }
        // Clear only the live subtree. Restored logs use full iteration addresses.
        let prefix = format!("{id}/");
        state.steps.retain(|key, _| !key.starts_with(&prefix));
    }
}

pub(crate) fn live_activity(text: &str) {
    if live_active() {
        if let Some(step) = lock().as_mut().and_then(State::current) {
            step.update(None, text, true);
        }
    }
}

pub(super) fn live_agent(step: usize, agent: &str, model: Option<&str>) {
    if !live_active() {
        return;
    }
    if let Some(entry) = lock().as_mut().and_then(State::current) {
        entry.agent_step = Some(step);
        let line = match model.filter(|s| !s.is_empty()) {
            Some(model) => format!("{agent} · {model}"),
            None => agent.to_owned(),
        };
        entry.update(None, &line, true);
    }
}

pub(super) fn live_tool(key: &str, text: &str, finished: bool) {
    if !live_active() {
        return;
    }
    // Pi and Codex emit run_id:step:agent:call_id from adapter reader threads.
    let Some(step) = key.split(':').nth(1).and_then(|n| n.parse::<usize>().ok()) else {
        return;
    };
    if let Some(state) = lock().as_mut() {
        if let Some(entry) = state
            .steps
            .values_mut()
            .find(|e| e.agent_step == Some(step))
        {
            entry.update(Some(key), text, finished);
        }
    }
}

#[cfg(test)]
pub(crate) use tests::{loop_snapshots, with_live_test};

#[cfg(test)]
mod tests {
    use super::*;
    use dfl::error::Error;

    #[test]
    fn tool_preview_preserves_error_rows_but_not_terminal_controls() {
        let preview = tool_block("  ✗ bash\n    error\x1b[2J\x1b]2;title\x07");
        assert_eq!(preview, "✗ bash\n    error");
    }

    #[test]
    fn plain_activity_strips_terminal_commands_and_bounds_unicode() {
        assert_eq!(
            plain("\x1b[32mread\x1b[0m\t\x1b]2;title\x07file\r\n\0"),
            "read file"
        );
        let prefix = "界".repeat(MAX_CHARS);
        assert_eq!(plain(&format!("{prefix}x")), format!("{prefix}…"));
    }

    fn live_track<T>(addr: &str, exec: impl FnOnce() -> dfl::Result<T>) -> dfl::Result<T> {
        let guard = track_begin(addr);
        let result = exec();
        let outcome = match &result {
            Ok(_) => TrackOutcome::Done,
            Err(err) if err.is_interrupted() => TrackOutcome::Interrupted,
            Err(err) => TrackOutcome::Failed(&err.message),
        };
        track_end(guard, outcome);
        result
    }

    static LIVE_TEST: Mutex<()> = Mutex::new(());

    pub(crate) fn with_live_test<T>(capture: impl FnOnce() -> T) -> T {
        let _guard = LIVE_TEST.lock().unwrap();
        live_start();
        let snapshots = capture();
        live_stop();
        snapshots
    }

    #[test]
    fn parallel_calls_keep_their_names_when_tools_start_and_finish() {
        let (before, during, after) = with_live_test(|| {
            let mut guards = Vec::new();
            for (step, name) in [(1, "audit"), (2, "verify"), (3, "reviewer")] {
                let scope = track_begin(&format!("root/8:branch:{step}"));
                let label = dfl::text::agent_label(name, "reviewer");
                let activity = super::super::start_activity(
                    step,
                    &label,
                    Some("smart · high"),
                    Some(&format!("\x1b[31mprovider/model-{step}\x1b[0m\n")),
                );
                guards.push((scope, activity));
            }
            let before = live_status().unwrap();
            live_tool("run:2:reviewer:t", "read-doc", false);
            let during = live_status().unwrap();
            live_tool("run:2:reviewer:t", "done", true);
            let after = live_status().unwrap();
            for (scope, activity) in guards.into_iter().rev() {
                drop(activity);
                track_end(scope, TrackOutcome::Done);
            }
            (before, during, after)
        });
        for raw in [&before, &during, &after] {
            assert!(!raw.contains("\x1b[31m"), "{raw:?}");
            if color_out() {
                for step in 1..=3 {
                    let suffix = format!("\x1b[2mprovider/model-{step}\x1b[0m");
                    assert!(raw.lines().any(|line| line.ends_with(&suffix)), "{raw:?}");
                }
            }
        }
        let [before, during, after] =
            [before, during, after].map(|s| super::super::tests::strip_sgr(&s));
        for status in [before, after] {
            for (step, label) in [
                (1, "1 audit (reviewer)"),
                (2, "2 verify (reviewer)"),
                (3, "3 reviewer"),
            ] {
                assert!(
                    status.contains(&format!("{label}  smart · high  provider/model-{step}")),
                    "{status}"
                );
            }
            assert!(!status.contains("read-doc"));
            assert_eq!(status.lines().count(), 3);
        }
        assert!(
            during.contains("2 verify (reviewer) read-doc  ·  smart · high  provider/model-2"),
            "{during}"
        );
        assert_eq!(during.matches("read-doc").count(), 1);
    }

    #[test]
    fn parallel_status_pairs_tools_by_step_not_registration_order() {
        use crate::tui::console::start_activity;

        let (both, remaining, finished) = with_live_test(|| {
            let first = track_begin("root/8:branch:0");
            let writer = start_activity(42, "writer", None, Some("draft-model"));
            let second = track_begin("root/8:branch:1");
            let reviewer = start_activity(17, "reviewer", None, None);
            let both = thread::spawn(|| {
                live_tool("run:17:reviewer:t", "check-doc", false);
                live_tool("run:42:writer:t", "edit-doc\nsecond line", false);
                live_tool("run:42:writer:u", "read-notes", false);
                live_status().unwrap_or_default()
            })
            .join()
            .unwrap();
            // The activity can disappear before its tracking scope closes.
            drop(writer);
            let remaining = live_status().unwrap_or_default();
            live_tool("run:17:reviewer:t", "checked", true);
            let finished = live_status().unwrap_or_default();
            drop(reviewer);
            track_end(second, TrackOutcome::Done);
            track_end(first, TrackOutcome::Done);
            (both, remaining, finished)
        });

        assert_eq!(both.lines().count(), 2, "{both:?}");
        let writer = both.lines().find(|row| row.contains("writer")).unwrap();
        let reviewer = both.lines().find(|row| row.contains("reviewer")).unwrap();
        for part in ["42", "draft-model", "edit-doc", "read-notes"] {
            assert!(
                writer.contains(part) && !reviewer.contains(part),
                "{both:?}"
            );
        }
        assert!(reviewer.contains("17") && reviewer.contains("check-doc"));
        assert!(!writer.contains("check-doc") && !both.contains("second line"));
        assert!(remaining.contains("reviewer") && remaining.contains("check-doc"));
        for stale in ["writer", "edit-doc", "read-notes"] {
            assert!(!remaining.contains(stale), "{remaining:?}");
        }
        assert!(finished.contains("reviewer") && !finished.contains("check"));
    }

    #[test]
    fn active_tool_survives_history_eviction_until_it_finishes() {
        let (running, crowded, finished, history) = with_live_test(|| {
            let scope = track_begin("root/4:test");
            let writer = crate::tui::console::start_activity(7, "writer", None, None);
            let key = "run:7:writer:long";
            live_tool(key, "long-running", false);
            for i in 0..MAX_ACTIVITY {
                live_tool(&format!("run:7:writer:{i}"), "short", false);
                live_tool(&format!("run:7:writer:{i}"), "done", true);
            }
            let running = live_status().unwrap_or_default();
            for i in 0..MAX_ACTIVITY {
                live_tool(&format!("run:7:writer:{i}"), "pending", false);
            }
            let crowded = live_status().unwrap_or_default();
            live_tool(key, "complete", true);
            let finished = live_status().unwrap_or_default();
            drop(writer);
            track_end(scope, TrackOutcome::Done);
            (running, crowded, finished, live_steps())
        });
        assert!(running.contains("long-running") && !running.contains("short"));
        assert!(crowded.contains("long-running"));
        assert_eq!(crowded.matches("pending").count(), MAX_ACTIVITY);
        assert!(!finished.contains("long-running") && !finished.contains("complete"));
        assert_eq!(finished.matches("pending").count(), MAX_ACTIVITY);
        assert_eq!(history["root/test"].activity.len(), MAX_ACTIVITY);
    }

    // Capture real interpreter progress at each probe, before later steps are revisited.
    pub(crate) fn loop_snapshots(source: &str) -> Vec<HashMap<String, LiveStep>> {
        #[derive(Default)]
        struct Probe(Mutex<Vec<HashMap<String, LiveStep>>>);

        impl dfl::interp::AgentRunner for Probe {
            fn is_mock(&self) -> bool {
                true // Visit parallel branches in source order.
            }

            fn run(
                &self,
                agent: &dfl::ast::AgentSpec,
                _: &std::path::Path,
            ) -> dfl::Result<Option<String>> {
                if agent.name == "probe" {
                    self.0.lock().unwrap().push(live_steps());
                    return Ok(None);
                }
                live_activity("previous activity");
                Ok(Some("previous answer".into()))
            }
        }

        let program = dfl::check_source(source).unwrap();
        let _guard = LIVE_TEST.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("dfl-live-loop-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut probe = Probe::default();
        crate::tui::console::install_backend();
        live_start();
        let result = dfl::interp::run_program(&program, &dir, &mut probe);
        live_stop();
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
        probe.0.into_inner().unwrap()
    }

    fn child_gate_progress(
        action: &str,
        handler: dfl::Result<Option<String>>,
    ) -> (dfl::Result<()>, HashMap<String, LiveStep>) {
        use dfl::journal::{GateDecision, GateRequest};
        use std::path::Path;

        struct Review<'a> {
            action: &'a str,
            handler: dfl::Result<Option<String>>,
        }

        impl dfl::interp::AgentRunner for Review<'_> {
            fn is_mock(&self) -> bool {
                true
            }

            fn mock_gate(&self, request: &GateRequest, _: &Path) -> dfl::Result<GateDecision> {
                Ok(GateDecision {
                    request_id: request.request_id.clone(),
                    action: self.action.into(),
                    comment: Some("Feedback".into()),
                    selected: vec![],
                    custom: None,
                })
            }

            fn run(&self, _: &dfl::ast::AgentSpec, _: &Path) -> dfl::Result<Option<String>> {
                self.handler.clone()
            }
        }

        let parent = dfl::check_source(
            r#"(dfl 1) (run-file "child.dfl" :on-fail (return)) (log "continued")"#,
        )
        .unwrap();
        crate::tui::console::install_backend();
        with_live_test(|| {
            let dir = std::env::temp_dir().join(format!("dfl-live-gate-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("child.dfl"),
                r#"(dfl 1) (agent worker)
                (gate review "Review."
                  :on-reject (run worker "Clean up")
                  :on-revise (run worker "Revise"))"#,
            )
            .unwrap();
            let result = dfl::interp::run_program(&parent, &dir, &mut Review { action, handler });
            std::fs::remove_dir_all(dir).unwrap();
            (result, live_steps())
        })
    }

    #[test]
    fn failed_rejection_handler_marks_gate_and_run_file_failed() {
        let (result, steps) =
            child_gate_progress("reject", Err(Error::runtime("cleanup failed", None)));
        assert_eq!(result.unwrap_err().message, "cleanup failed");
        assert!(!steps.contains_key("root/stmt:0/on-fail"));
        for id in [
            "root/stmt:0/child/stmt:0/on-reject",
            "root/stmt:0/child/stmt:0",
            "root/stmt:0",
        ] {
            assert_eq!(steps[id].status, "failed", "{id}");
        }
    }

    #[test]
    fn interrupted_revision_marks_gate_and_run_file_interrupted() {
        let (result, steps) = child_gate_progress("revise", Err(Error::interrupted("cancelled")));
        assert!(result.unwrap_err().is_interrupted());
        assert!(!steps.contains_key("root/stmt:0/on-fail"));
        for id in [
            "root/stmt:0/child/stmt:0/on-revise",
            "root/stmt:0/child/stmt:0",
            "root/stmt:0",
        ] {
            assert_eq!(steps[id].status, "interrupted", "{id}");
        }
    }

    #[test]
    fn ordinary_gate_decisions_finish_steps_but_only_approval_continues() {
        for action in ["approve", "reject"] {
            let (result, steps) = child_gate_progress(action, Ok(None));
            result.unwrap();
            assert_eq!(steps["root/stmt:0/child/stmt:0"].status, "done", "{action}");
            assert_eq!(steps["root/stmt:0"].status, "done", "{action}");
            assert!(!steps.contains_key("root/stmt:0/on-fail"));
            assert_eq!(steps.contains_key("root/stmt:1"), action == "approve");
        }
    }

    #[test]
    fn new_iterations_clear_only_their_own_descendants() {
        let frames = loop_snapshots(
            r#"(dfl 1) (agent probe) (agent writer)
            (parallel (log "sibling")
              (until #f :max 2 :on-limit (log "outer end")
                (run probe "outer start")
                (until #f :max 2 :on-limit (log "inner end")
                  (run probe "inner start")
                  (run writer "write")
                  (run probe "inner end"))))"#,
        );
        let outer = "root/stmt:0/branch:1";
        let inner = format!("{outer}/stmt:1");
        let writer = format!("{inner}/stmt:1");
        let first = &frames[2];
        assert_eq!(first[&writer].answer.as_deref(), Some("previous answer"));
        let next_inner = &frames[3];
        assert_eq!(next_inner[outer].iteration, Some((1, 2)));
        assert_eq!(next_inner[&inner].iteration, Some((2, 2)));
        assert_eq!(next_inner[&inner].status, "running");
        assert_eq!(next_inner[&format!("{outer}/stmt:0")].status, "done");
        assert!(!next_inner.contains_key(&writer));
        let next_outer = &frames[5];
        assert_eq!(next_outer[outer].iteration, Some((2, 2)));
        assert_eq!(next_outer[outer].status, "running");
        assert!(!next_outer.contains_key(&inner));
        assert!(!next_outer.contains_key(&writer));
        assert!(!next_outer.contains_key(&format!("{inner}/on-limit")));
        assert_eq!(next_outer["root/stmt:0/branch:0"].activity, ["sibling"]);
    }

    #[test]
    fn clearing_resume_preserves_summary_and_agent_text() {
        let _guard = LIVE_TEST.lock().unwrap();
        live_start();
        defer("dfl resume test", false);
        live_summary(
            "interrupted".into(),
            "stats".into(),
            Some("dfl resume test".into()),
        );
        let (before, _) = live_report(false).unwrap();
        live_clear_resume();
        let (after, stats) = live_report(false).unwrap();
        live_stop();
        assert!(matches!(
            before.last(),
            Some(dfl::style::ReportBlock::Resume(_))
        ));
        assert_eq!(stats, "stats");
        let lines: Vec<_> = after.iter().flat_map(|block| block.lines(80)).collect();
        assert_eq!(lines, ["dfl resume test", "interrupted"]);
    }

    #[test]
    fn failed_item_survives_other_workers_finishing() {
        with_live_test(|| {
            let parent = track_begin("root/6:stmt:0");
            live_iteration(0, 2);
            let first = track_begin("root/6:stmt:0/6:iter:1");
            let second = track_begin("root/6:stmt:0/6:iter:2");
            track_end(first, TrackOutcome::Failed("failed"));
            track_end(second, TrackOutcome::Done);
            track_end(parent, TrackOutcome::Failed("failed"));
            let steps = live_steps();
            assert_eq!(steps["root/stmt:0"].iteration, Some((1, 2)));
            assert_eq!(steps["root/stmt:0"].item, Some(1));
        });
    }

    #[test]
    fn item_errors_follow_input_order_unless_interrupted() {
        with_live_test(|| {
            for interrupted in [false, true] {
                let parent = track_begin("root/6:stmt:0");
                live_iteration(0, 3);
                let workers = [1, 2, 3].map(|i| track_begin(&format!("root/6:stmt:0/6:iter:{i}")));
                for (i, worker) in workers.into_iter().enumerate().rev() {
                    let child = track_begin(&format!("root/6:stmt:0/6:iter:{}/6:stmt:0", i + 1));
                    live_answer(Some(&format!("answer {}", i + 1)));
                    let outcome = || {
                        if interrupted && i == 1 {
                            TrackOutcome::Interrupted
                        } else {
                            TrackOutcome::Failed("failed")
                        }
                    };
                    track_end(child, outcome());
                    track_end(worker, outcome());
                }
                track_end(
                    parent,
                    if interrupted {
                        TrackOutcome::Interrupted
                    } else {
                        TrackOutcome::Failed("failed")
                    },
                );
                let steps = live_steps();
                assert_eq!(
                    steps["root/stmt:0"].item,
                    Some(if interrupted { 2 } else { 1 })
                );
                assert_eq!(
                    steps["root/stmt:0/stmt:0"].answer.as_deref(),
                    Some(if interrupted { "answer 2" } else { "answer 1" })
                );
            }
        });
    }

    #[test]
    fn suspended_gate_keeps_the_current_item_without_counting_it() {
        with_live_test(|| {
            let parent = track_begin("root/6:stmt:0");
            live_iteration(0, 2);
            track_end(track_begin("root/6:stmt:0/6:iter:1"), TrackOutcome::Done);
            track_end(
                track_begin("root/6:stmt:0/6:iter:2"),
                TrackOutcome::Suspended,
            );
            track_end(parent, TrackOutcome::Done);
            let steps = live_steps();
            assert_eq!(steps["root/stmt:0"].iteration, Some((1, 2)));
            assert_eq!(steps["root/stmt:0"].item, Some(2));
        });
    }

    #[test]
    fn parallel_items_keep_distinct_logs_and_restore_the_remaining_worker() {
        with_live_test(|| {
            let parent = "root/6:stmt:0";
            let first = format!("{parent}/6:iter:1");
            let second = format!("{parent}/6:iter:2");
            let leaf = format!("{first}/6:stmt:0");
            let id = "root/stmt:0/stmt:0";
            live_restore_logs(HashMap::from([(
                leaf.clone(),
                (Some("saved".into()), Duration::from_secs(3)),
            )]));
            let scope = track_begin(parent);
            live_iteration(0, 2);
            let worker = track_begin(&first);
            let child = track_begin(&leaf);
            live_answer(Some("saved answer"));
            thread::spawn(move || {
                let worker = track_begin(&second);
                assert!(!live_steps().contains_key(id));
                let child = track_begin(&format!("{second}/6:stmt:0"));
                live_answer(Some("new answer"));
                let steps = live_steps();
                assert_eq!(steps["root/stmt:0"].item, Some(2));
                assert_eq!(steps[id].answer.as_deref(), Some("new answer"));
                assert!(steps[id].agent_log.is_none());
                track_end(child, TrackOutcome::Done);
                track_end(worker, TrackOutcome::Done);
            })
            .join()
            .unwrap();
            let steps = live_steps();
            assert_eq!(steps["root/stmt:0"].iteration, Some((1, 2)));
            assert_eq!(steps["root/stmt:0"].item, Some(1));
            assert_eq!(steps[id].answer.as_deref(), Some("saved answer"));
            assert_eq!(steps[id].status, "running");
            track_end(child, TrackOutcome::Done);
            track_end(worker, TrackOutcome::Done);
            track_end(scope, TrackOutcome::Done);
            let steps = live_steps();
            assert_eq!(steps["root/stmt:0"].iteration, Some((2, 2)));
            assert_eq!(steps[id].status, "restored");
            assert_eq!(
                steps[id].agent_log.as_deref(),
                Some(std::path::Path::new("saved"))
            );
        });
    }

    #[test]
    fn tracks_nested_and_parallel_steps_and_replaces_tool_previews() {
        let _guard = LIVE_TEST.lock().unwrap();
        live_start();
        let dir = std::path::Path::new("workspace/.dfl/runs/test");
        live_set_run_dir(dir);
        assert_eq!(live_run_dir().as_deref(), Some(dir));
        live_track("root/4:test", || {
            live_activity("before");
            thread::scope(|scope| {
                scope.spawn(|| {
                    live_track("root/4:test/6:iter:1/8:branch:0", || {
                        let _writer = crate::tui::console::start_activity(
                            54321,
                            "writer",
                            None,
                            Some("model"),
                        );
                        let _other =
                            crate::tui::console::register_activity(54322, "bash build", None, None);
                        thread::spawn(|| {
                            live_tool("run:54321:writer:t", "working", false);
                            let line = live_status().unwrap();
                            for part in ["54321 writer", "model", "54322 bash build", "working"] {
                                assert!(line.contains(part), "{line:?}");
                            }
                            live_tool("run:54321:writer:x", "discard", false);
                            live_tool("run:54321:writer:t", "finished", true);
                            live_tool("run:54321:writer:x", "", true);
                            assert!(!live_status().unwrap().contains("working"));
                        })
                        .join()
                        .unwrap();
                        Ok(())
                    })
                    .unwrap();
                });
                live_track("root/4:test/8:branch:1", || {
                    live_failed();
                    Ok(())
                })
                .unwrap();
            });
            live_activity("after");
            let first = live_steps();
            assert_eq!(first["root/test"].status, "running");
            assert_eq!(
                first["root/test/branch:0"].activity,
                ["writer · model", "finished"]
            );
            assert_eq!(first["root/test/branch:1"].status, "failed");
            live_track("root/4:test/6:iter:2/8:branch:0", || {
                for i in 0..=MAX_ACTIVITY {
                    live_activity(&i.to_string());
                }
                Err::<(), _>(Error::interrupted("cancelled"))
            })
            .unwrap_err();
            let second = live_steps();
            let branch = &second["root/test/branch:0"];
            assert!(branch.order > first["root/test/branch:0"].order);
            assert_eq!(branch.status, "interrupted");
            assert_eq!(branch.activity.len(), MAX_ACTIVITY);
            assert_eq!(branch.activity[0], "1");
            Ok(())
        })
        .unwrap();
        let snapshots = live_steps();
        let parent = &snapshots["root/test"];
        assert_eq!(parent.status, "done");
        assert_eq!(parent.activity, ["before", "after"]);
        assert_eq!(parent.elapsed, live_steps()["root/test"].elapsed);
        live_stop();
        assert!(live_run_dir().is_none());
        assert!(!live_active());
        assert!(live_steps().is_empty());
    }
}
