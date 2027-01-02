//! Crash-safe run journal and run-directory discovery for `dfl resume`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ast::{is_valid_param_name, AgentVars, ModelProfile, ModelProfiles, Params};
use crate::config::{DEFAULT_AGENT_TIMEOUT, DEFAULT_BASH_TIMEOUT};
use crate::error::{Error, Result};
use crate::interp::PinnedDir;
use crate::json::{parse_json_line, Json};
use crate::report::{json_optional_list, json_optional_string, json_string, json_string_array};

mod snapshots;
use snapshots::Snapshot;

pub const JOURNAL_FILE: &str = "journal.jsonl";
pub const JOURNAL_VERSION: u32 = 1;

/// Launch settings stored in the journal `meta` record.
#[derive(Debug, Clone)]
pub struct JournalMeta {
    pub run_id: String,
    pub root: PathBuf,
    pub root_fingerprint: String,
    pub base_workspace: PathBuf,
    pub program_workspace: PathBuf,
    pub params: Params,
    pub log_root: Option<PathBuf>,
    pub log_base: Option<PathBuf>,
    pub pi_tokens: Option<Vec<String>>,
    pub codex_tokens: Option<Vec<String>>,
    pub agent_command: Option<String>,
    pub models: ModelProfiles,
    pub agent_vars: AgentVars,
    pub notifications: String,
    pub bell: bool,
    pub agent_timeout: Duration,
    pub bash_timeout: Duration,
}

/// Launch inputs passed by the CLI for a fresh resumable run.
#[derive(Debug, Clone)]
pub struct JournalSetup {
    pub isolate: bool,
    pub auto_apply: bool,
    pub notifications: String,
    pub bell: bool,
    pub root_fingerprint: String,
    pub log_root: Option<PathBuf>,
    pub log_base: Option<PathBuf>,
    pub pi_tokens: Option<Vec<String>>,
    pub codex_tokens: Option<Vec<String>>,
    pub agent_command: Option<String>,
    pub agent_timeout: Duration,
    pub bash_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafOutcome {
    Ok { output: Option<String> },
    Failed { error: String },
}

#[derive(Clone, PartialEq, Eq)]
struct SourceRecord {
    fingerprint: String,
    // Older source records stored only the content fingerprint.
    target: Option<PathBuf>,
}

impl SourceRecord {
    fn root(meta: &JournalMeta) -> Self {
        Self {
            fingerprint: meta.root_fingerprint.clone(),
            target: Some(meta.root.clone()),
        }
    }

    fn check_target(&self, path: &str, actual: &Path) -> Result<()> {
        if self
            .target
            .as_deref()
            .is_some_and(|target| target != actual)
        {
            return Err(Error::runtime(
                format!("source file '{path}' changed since the run started (canonical target mismatch)"), None,
            ));
        }
        Ok(())
    }
}

/// State for replaying a single pending turn. Feedback contains only DFL
/// diagnostics, never the adapter transcript or an intermediate answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetryTurn {
    pub session_dir: PathBuf,
    pub workspace: PathBuf,
    pub identity: String,
    pub native_id: Option<String>,
    pub remaining: usize,
    pub feedback: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GateRequest {
    pub addr: String,
    pub request_id: String,
    pub name: String,
    pub round: usize,
    pub instructions: String,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub allow_revise: bool,
    pub choices: Option<crate::choices::Options>,
    pub revision: String,
}

#[derive(Clone, Debug)]
pub struct GateDecision {
    pub request_id: String,
    pub action: String,
    pub comment: Option<String>,
    pub selected: Vec<String>,
    pub custom: Option<String>,
}

impl GateRequest {
    fn parse(value: &Json) -> std::result::Result<Self, String> {
        let materials = |key| {
            value
                .get(key)
                .and_then(Json::as_array)
                .ok_or_else(|| format!("gate '{key}' must be an array"))?
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| format!("gate '{key}' must contain strings"))
                })
                .collect::<std::result::Result<Vec<_>, _>>()
        };
        let Some(Json::UInt(round)) = value.get("round") else {
            return Err("invalid gate round".into());
        };
        Ok(Self {
            addr: required_str(value, "stmt")?,
            request_id: required_str(value, "request_id")?,
            name: required_str(value, "name")?,
            round: usize::try_from(*round).map_err(|_| "gate round out of range")?,
            instructions: required_str(value, "instructions")?,
            choices: value
                .get("choices")
                .map(crate::choices::Options::parse)
                .transpose()?,
            reads: materials("reads")?,
            writes: materials("writes")?,
            allow_revise: value
                .get("allow_revise")
                .and_then(Json::as_bool)
                .ok_or("invalid gate allow_revise flag")?,
            revision: required_str(value, "revision")?,
        })
    }
}

impl GateDecision {
    fn parse(value: &Json) -> std::result::Result<Self, String> {
        Ok(Self {
            request_id: required_str(value, "request_id")?,
            action: required_str(value, "action")?,
            selected: match value.get("selected") {
                None => vec![],
                Some(v) => v
                    .as_array()
                    .ok_or("invalid gate selections")?
                    .iter()
                    .map(|id| id.as_str().map(str::to_owned).ok_or("invalid selection ID"))
                    .collect::<std::result::Result<_, _>>()?,
            },
            custom: match value.get("custom") {
                None | Some(Json::Null) => None,
                Some(Json::String(text)) => Some(text.clone()),
                _ => return Err("invalid custom answer".into()),
            },
            comment: match value.get("comment") {
                Some(Json::Null) => None,
                Some(Json::String(text)) => Some(text.clone()),
                _ => return Err("gate comment must be a string or null".into()),
            },
        })
    }
}

#[derive(Default)]
struct GateHistory {
    pending: Option<GateRequest>,
    // A revision or rejection keeps its gate open during handler recovery.
    unfinished: HashSet<String>,
    resolved: HashMap<String, (GateRequest, GateDecision)>,
    // Include superseded refresh IDs so stale replies can never become valid again.
    ids: HashSet<String>,
}

// The last address segment identifies a particular review round.
fn gate_address(addr: &str) -> &str {
    addr.rsplit_once('/').map_or(addr, |(parent, _)| parent)
}

impl GateHistory {
    fn check_request(&self, request: &GateRequest) -> std::result::Result<(), &'static str> {
        if request.round == 0
            || request.addr.trim().is_empty()
            || request.request_id.trim().is_empty()
            || request.name.trim().is_empty()
            || request.instructions.trim().is_empty()
            || request.revision.trim().is_empty()
        {
            return Err("invalid gate request");
        }
        if self.ids.contains(&request.request_id) {
            return Err("duplicate gate request ID");
        }
        if self.resolved.contains_key(&request.addr) {
            return Err("gate round already resolved");
        }
        if let Some(old) = &self.pending {
            if old.addr != request.addr
                || old.name != request.name
                || old.round != request.round
                || old.allow_revise != request.allow_revise
            {
                return Err("gate request conflicts with pending round");
            }
        }
        Ok(())
    }

    fn open(&mut self, request: GateRequest) {
        self.unfinished
            .insert(gate_address(&request.addr).to_owned());
        self.ids.insert(request.request_id.clone());
        self.pending = Some(request);
    }

    fn check_decision(&self, decision: &GateDecision) -> std::result::Result<(), &'static str> {
        let request = self.pending.as_ref().ok_or("no pending gate request")?;
        if request.request_id != decision.request_id {
            return Err("stale gate request ID");
        }
        request.validate_answer(decision)?;
        match decision.action.as_str() {
            "approve" | "reject" => Ok(()),
            "revise" if !request.allow_revise => Err("gate does not allow revision"),
            "revise"
                if decision
                    .comment
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .is_empty() =>
            {
                Err("revise requires a nonblank comment")
            }
            "revise" => Ok(()),
            _ => Err("invalid gate decision"),
        }
    }

    fn resolve(&mut self, decision: GateDecision) {
        let request = self.pending.take().expect("validated pending gate");
        if decision.action == "approve" {
            self.unfinished.remove(gate_address(&request.addr));
        }
        self.resolved
            .insert(request.addr.clone(), (request, decision));
    }
}

struct JournalInner {
    gates: GateHistory,
    turns: HashMap<String, RetryTurn>,
    decisions: HashMap<String, bool>,
    loops: HashMap<String, Vec<String>>,
    leaves: HashMap<String, LeafOutcome>,
    sources: BTreeMap<String, SourceRecord>,
    snapshots: BTreeMap<PathBuf, Snapshot>,
    // Incidental workspace files belong to the script tree, not the loader.
    script_files: BTreeMap<PathBuf, Snapshot>,
    sealed_sources: usize,
    // First capture wins if a later child adds an enclosing directory.
    trees: Vec<(PathBuf, HashSet<u64>)>,
    // Older runs saved a separate import set per Python script.
    legacy_bundles: HashMap<u64, HashSet<u64>>,
    status: String,
}

pub struct Journal {
    isolated: bool,
    auto_apply: bool,
    policy_override: Option<bool>,
    gate_reply: Option<GateDecision>,
    path: PathBuf,
    dir: PinnedDir,
    log_root_target: Option<PathBuf>,
    log_dir_target: Option<PathBuf>,
    meta: JournalMeta,
    inner: Mutex<JournalInner>,
}

impl Journal {
    /// Creates a new journal file and writes the `meta` record.
    pub fn create(path: &Path, meta: JournalMeta) -> Result<Self> {
        Self::create_run(path, meta, false, false)
    }

    pub(crate) fn create_run(
        path: &Path,
        meta: JournalMeta,
        isolated: bool,
        snapshots: bool,
    ) -> Result<Self> {
        let run_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(run_dir).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to create run directory '{}': {err}",
                    run_dir.display()
                ),
                None,
            )
        })?;
        let dir = PinnedDir::for_file(path, "run journal")?;
        let mut line = meta_json(&meta);
        if snapshots {
            line.insert_str(line.len() - 1, r#","snapshots":true"#);
        }
        // Keep the configured path for the runner, but remember where an
        // unrestricted CLI, environment or config root originally resolved.
        let log_root_target = if let (Some(root), None) = (&meta.log_root, &meta.log_base) {
            let target = fs::create_dir_all(root)
                .and_then(|_| fs::canonicalize(root))
                .map_err(|err| {
                    Error::runtime(
                        format!(
                            "failed to prepare log directory '{}': {err}",
                            root.display()
                        ),
                        None,
                    )
                })?;
            Some(target)
        } else {
            None
        };
        let log_dir_target = crate::interp::log_dir_target(&meta, run_dir)?;
        for (key, target) in [
            ("journal_dir_target", Some(dir.canonical())),
            ("log_root_target", log_root_target.as_deref()),
            ("log_dir_target", Some(log_dir_target.as_path())),
        ] {
            if let Some(target) = target {
                let text = target.to_str().ok_or_else(|| {
                    Error::runtime(format!("'{key}' path is not valid UTF-8"), None)
                })?;
                line.insert_str(
                    line.len() - 1,
                    &format!(r#","{key}":{}"#, json_string(text)),
                );
            }
        }
        if isolated {
            line.insert_str(line.len() - 1, r#","isolate":true"#);
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(|err| {
                Error::runtime(
                    format!("failed to create run journal '{}': {err}", path.display()),
                    None,
                )
            })?;
        writeln!(file, "{line}")
            .and_then(|_| file.sync_data())
            .map_err(|err| {
                Error::runtime(
                    format!("failed to write run journal '{}': {err}", path.display()),
                    None,
                )
            })?;
        let mut sources = BTreeMap::new();
        if !snapshots {
            sources.insert(
                meta.root.to_string_lossy().into_owned(),
                SourceRecord::root(&meta),
            );
        }
        Ok(Self {
            isolated,
            auto_apply: false,
            policy_override: None,
            gate_reply: None,
            path: path.to_path_buf(),
            dir,
            log_root_target,
            log_dir_target: Some(log_dir_target),
            meta,
            inner: Mutex::new(JournalInner {
                gates: GateHistory::default(),
                turns: HashMap::new(),
                decisions: HashMap::new(),
                loops: HashMap::new(),
                leaves: HashMap::new(),
                sources,
                snapshots: BTreeMap::new(),
                script_files: BTreeMap::new(),
                sealed_sources: 0,
                trees: Vec::new(),
                legacy_bundles: HashMap::new(),
                status: "running".to_string(),
            }),
        })
    }

    /// Loads an existing journal, ignoring and truncating a trailing incomplete line.
    pub fn load(path: &Path) -> Result<Self> {
        Self::read(path, true).map(|(journal, _)| journal)
    }

    /// Return the journal and the same complete records for read-only display.
    pub fn inspect_snapshot(path: &Path) -> Result<(Self, String)> {
        Self::read(path, false)
    }

    fn read(path: &Path, repair: bool) -> Result<(Self, String)> {
        let metadata = fs::symlink_metadata(path).map_err(|err| {
            Error::runtime(
                format!("failed to inspect run journal '{}': {err}", path.display()),
                None,
            )
        })?;
        if !metadata.file_type().is_file() {
            return Err(Error::runtime(
                format!("run journal '{}' must be a regular file", path.display()),
                None,
            ));
        }
        let dir = PinnedDir::for_file(path, "run journal")?;
        let mut raw = fs::read(path).map_err(|err| {
            Error::runtime(
                format!("failed to read run journal '{}': {err}", path.display()),
                None,
            )
        })?;
        let valid_len = raw.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let partial = valid_len < raw.len();
        raw.truncate(valid_len);
        let content = String::from_utf8(raw).map_err(|err| {
            Error::runtime(
                format!("invalid UTF-8 in journal '{}': {err}", path.display()),
                None,
            )
        })?;
        let mut meta: Option<JournalMeta> = None;
        let mut log_root_target = None;
        let mut log_dir_target = None;
        let mut saw_meta = false;
        let mut next_checkpoint = 0_u64;
        let mut snapshots = false;
        let mut isolated = false;
        let mut auto_apply = false;
        let mut inner = JournalInner {
            gates: GateHistory::default(),
            turns: HashMap::new(),
            decisions: HashMap::new(),
            loops: HashMap::new(),
            leaves: HashMap::new(),
            sources: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            script_files: BTreeMap::new(),
            sealed_sources: 0,
            trees: Vec::new(),
            legacy_bundles: HashMap::new(),
            status: "running".to_string(),
        };
        for (index, line) in content.split('\n').enumerate() {
            if line.is_empty() {
                continue;
            }
            let value = parse_json_line(line).ok_or_else(|| {
                Error::runtime(
                    format!(
                        "failed to load run journal '{}': invalid JSON record at line {}",
                        path.display(),
                        index + 1
                    ),
                    None,
                )
            })?;
            let kind = value
                .get("type")
                .and_then(Json::as_str)
                .ok_or_else(|| journal_error(path, index, "record has no string type"))?;
            if !saw_meta {
                if kind != "meta" {
                    return Err(journal_error(path, index, "first record is not meta"));
                }
                meta = Some(
                    parse_meta(&value).map_err(|message| journal_error(path, index, &message))?,
                );
                if let Some(target) =
                    optional_path(value.get("journal_dir_target"), "journal_dir_target")
                        .map_err(|message| journal_error(path, index, &message))?
                {
                    if target != dir.canonical() {
                        return Err(journal_error(
                            path,
                            index,
                            &format!(
                                "journal directory differs from its original target '{}'",
                                target.display()
                            ),
                        ));
                    }
                }
                log_root_target = optional_path(value.get("log_root_target"), "log_root_target")
                    .map_err(|message| journal_error(path, index, &message))?;
                log_dir_target = optional_path(value.get("log_dir_target"), "log_dir_target")
                    .map_err(|message| journal_error(path, index, &message))?;
                isolated = match value.get("isolate") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| journal_error(path, index, "invalid isolation flag"))?,
                };
                if let Some(flag) = value.get("snapshots") {
                    snapshots = flag
                        .as_bool()
                        .ok_or_else(|| journal_error(path, index, "invalid snapshots flag"))?;
                }
                saw_meta = true;
                continue;
            }
            // Validate legacy Git checkpoints without retaining their trees for replay.
            if kind == "checkpoint" || value.get("checkpoint").is_some() {
                let field = |key| {
                    required_str(&value, key)
                        .map_err(|message| journal_error(path, index, &message))
                };
                let stmt = field("stmt")?;
                if !isolated
                    || value.get("checkpoint").and_then(Json::as_u64) != Some(next_checkpoint)
                    || (next_checkpoint == 0) != (stmt == "root")
                    || !(kind == "checkpoint"
                        || (kind == "leaf"
                            && value.get("ok").and_then(Json::as_bool) == Some(true)))
                {
                    return Err(journal_error(path, index, "invalid isolation checkpoint"));
                }
                field("workspace_tree")?;
                field("artifacts_tree")?;
                next_checkpoint += 1;
            }
            match kind {
                "checkpoint" => {}
                "source_tree" | "python_bundle" => {
                    let invalid = || journal_error(path, index, "invalid source tree");
                    let legacy = kind == "python_bundle";
                    let anchor = value
                        .get(if legacy { "script" } else { "anchor" })
                        .and_then(Json::as_u64)
                        .ok_or_else(invalid)?;
                    let members = value
                        .get(if legacy { "modules" } else { "files" })
                        .and_then(Json::as_array)
                        .ok_or_else(invalid)?
                        .iter()
                        .map(Json::as_u64)
                        .collect::<Option<HashSet<_>>>()
                        .ok_or_else(invalid)?;
                    if !members.contains(&anchor) {
                        return Err(invalid());
                    }
                    if legacy {
                        if inner.legacy_bundles.insert(anchor, members).is_some() {
                            return Err(invalid());
                        }
                    } else {
                        let depth = value
                            .get("depth")
                            .and_then(Json::as_u64)
                            .ok_or_else(invalid)?;
                        inner
                            .restore_tree(anchor, depth, members)
                            .map_err(|_| invalid())?;
                    }
                }
                "sources_ready" => {
                    let count = inner.snapshot_count();
                    if value.get("count") != Some(&Json::UInt(count as u64)) {
                        return Err(journal_error(path, index, "incomplete source snapshot"));
                    }
                    inner.sealed_sources = count;
                }
                "auto_apply" if isolated => {
                    auto_apply = value
                        .get("enabled")
                        .and_then(Json::as_bool)
                        .ok_or_else(|| {
                            journal_error(path, index, "invalid automatic publication policy")
                        })?;
                }
                "meta" => {
                    return Err(journal_error(path, index, "duplicate meta record"));
                }
                "source" | "script_file" => {
                    let source_path = required_str(&value, "path")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let fingerprint = required_str(&value, "fingerprint")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let target = optional_path(value.get("target"), "target")
                        .map_err(|message| journal_error(path, index, &message))?;
                    if kind == "script_file" || value.get("copy").is_some() {
                        let snapshot = Snapshot::parse(&value, target, fingerprint)
                            .map_err(|message| journal_error(path, index, message))?;
                        let index_by_path = if kind == "script_file" {
                            &mut inner.script_files
                        } else {
                            &mut inner.snapshots
                        };
                        if index_by_path.insert(source_path.into(), snapshot).is_some() {
                            return Err(journal_error(path, index, "duplicate source snapshot"));
                        }
                        continue;
                    }
                    let record = SourceRecord {
                        fingerprint,
                        target,
                    };
                    if let Some(previous) = inner.sources.get(&source_path) {
                        if previous != &record {
                            return Err(journal_error(
                                path,
                                index,
                                "conflicting source fingerprints",
                            ));
                        }
                    } else {
                        inner.sources.insert(source_path, record);
                    }
                }
                "for_in" => {
                    let stmt = required_str(&value, "stmt")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let items =
                        value
                            .get("items")
                            .and_then(Json::string_list)
                            .ok_or_else(|| {
                                journal_error(path, index, "for_in requires an array of strings")
                            })?;
                    if inner.loops.insert(stmt, items).is_some() {
                        return Err(journal_error(path, index, "duplicate for_in snapshot"));
                    }
                }
                "decision" => {
                    let stmt = required_str(&value, "stmt")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let decision = value.get("value").and_then(Json::as_bool).ok_or_else(|| {
                        journal_error(path, index, "decision has no boolean value")
                    })?;
                    inner.decisions.insert(stmt, decision);
                }
                "gate_request" => {
                    let request = GateRequest::parse(&value)
                        .map_err(|msg| journal_error(path, index, &msg))?;
                    inner
                        .gates
                        .check_request(&request)
                        .map_err(|msg| journal_error(path, index, msg))?;
                    inner.gates.open(request);
                }
                "gate_decision" => {
                    let decision = GateDecision::parse(&value)
                        .map_err(|msg| journal_error(path, index, &msg))?;
                    inner
                        .gates
                        .check_decision(&decision)
                        .map_err(|msg| journal_error(path, index, msg))?;
                    inner.gates.resolve(decision);
                }
                "retry_session" => {
                    let stmt = required_str(&value, "stmt")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let id = required_str(&value, "native_id")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let turn = inner
                        .turns
                        .get_mut(&stmt)
                        .filter(|t| t.native_id.is_none() && t.feedback.is_none() && !id.is_empty())
                        .ok_or_else(|| {
                            journal_error(path, index, "invalid native retry session")
                        })?;
                    turn.native_id = Some(id);
                }
                "retry" => {
                    let field = |key| {
                        required_str(&value, key)
                            .map_err(|message| journal_error(path, index, &message))
                    };
                    let stmt = field("stmt")?;
                    let remaining = value
                        .get("remaining")
                        .and_then(Json::as_u64)
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| {
                            journal_error(path, index, "invalid remaining retry budget")
                        })?;
                    let feedback = match value.get("feedback") {
                        Some(Json::Null) => None,
                        Some(Json::String(text)) if !text.is_empty() => Some(text.clone()),
                        _ => return Err(journal_error(path, index, "invalid correction feedback")),
                    };
                    let turn = RetryTurn {
                        session_dir: field("session_dir")?.into(),
                        workspace: field("workspace")?.into(),
                        identity: field("identity")?,
                        native_id: inner.turns.get(&stmt).and_then(|t| t.native_id.clone()),
                        remaining,
                        feedback,
                    };
                    if let Some(previous) = inner.turns.get(&stmt) {
                        if previous.session_dir != turn.session_dir
                            || previous.identity != turn.identity
                            || previous.workspace != turn.workspace
                            || turn.feedback.is_none()
                            || previous.remaining.checked_sub(1) != Some(turn.remaining)
                        {
                            return Err(journal_error(
                                path,
                                index,
                                "inconsistent retry session or budget",
                            ));
                        }
                    } else if turn.feedback.is_some() {
                        return Err(journal_error(
                            path,
                            index,
                            "correction without an initial session",
                        ));
                    }
                    inner.turns.insert(stmt, turn);
                }
                "leaf" => {
                    let stmt = required_str(&value, "stmt")
                        .map_err(|message| journal_error(path, index, &message))?;
                    let ok = value
                        .get("ok")
                        .and_then(Json::as_bool)
                        .ok_or_else(|| journal_error(path, index, "leaf has no boolean ok"))?;
                    let outcome = if ok {
                        let output = match value.get("output") {
                            Some(Json::Null) | None => None,
                            Some(Json::String(text)) => Some(text.clone()),
                            Some(_) => {
                                return Err(journal_error(
                                    path,
                                    index,
                                    "leaf output must be a string or null",
                                ))
                            }
                        };
                        LeafOutcome::Ok { output }
                    } else {
                        let error = required_str(&value, "error")
                            .map_err(|message| journal_error(path, index, &message))?;
                        LeafOutcome::Failed { error }
                    };
                    inner.turns.remove(&stmt);
                    inner.leaves.insert(stmt, outcome);
                }
                "status" => {
                    let status = required_str(&value, "status")
                        .map_err(|message| journal_error(path, index, &message))?;
                    match status.as_str() {
                        "running" | "interrupted" | "failed" | "done" | "waiting" | "rejected" => {
                            inner.status = status;
                        }
                        other => {
                            return Err(journal_error(
                                path,
                                index,
                                &format!("unknown status '{other}'"),
                            ))
                        }
                    }
                }
                other => {
                    return Err(journal_error(
                        path,
                        index,
                        &format!("unknown journal record type '{other}'"),
                    ))
                }
            }
        }
        let meta = meta.ok_or_else(|| {
            Error::runtime(
                format!(
                    "failed to load run journal '{}': missing meta record",
                    path.display()
                ),
                None,
            )
        })?;
        if !snapshots && inner.snapshot_count() == 0 {
            inner
                .sources
                .entry(meta.root.to_string_lossy().into_owned())
                .or_insert_with(|| SourceRecord::root(&meta));
        } else if !inner
            .snapshots
            .get(&meta.root)
            .is_some_and(|s| s.target == meta.root && s.fingerprint == meta.root_fingerprint)
        {
            return Err(Error::runtime(
                "missing or inconsistent root source snapshot",
                None,
            ));
        }
        if repair && partial {
            dir.check_file(path)?;
            let file = OpenOptions::new().write(true).open(path).map_err(|err| {
                Error::runtime(
                    format!("failed to truncate run journal '{}': {err}", path.display()),
                    None,
                )
            })?;
            file.set_len(valid_len as u64).map_err(|err| {
                Error::runtime(
                    format!("failed to truncate run journal '{}': {err}", path.display()),
                    None,
                )
            })?;
            let _ = file.sync_data();
        }
        Ok((
            Self {
                isolated,
                auto_apply,
                policy_override: None,
                gate_reply: None,
                path: path.to_path_buf(),
                dir,
                log_root_target,
                log_dir_target,
                meta,
                inner: Mutex::new(inner),
            },
            content,
        ))
    }

    pub fn auto_apply(&self) -> bool {
        self.policy_override.unwrap_or(self.auto_apply)
    }

    pub fn with_auto_apply_override(mut self, value: Option<bool>) -> Self {
        self.policy_override = value;
        self
    }

    fn check_log_root(&self) -> Result<()> {
        if let (Some(root), Some(target)) = (&self.meta.log_root, &self.log_root_target) {
            if fs::canonicalize(root).ok().as_ref() != Some(target) {
                return Err(Error::runtime(
                    format!(
                        "log directory '{}' no longer resolves to its original target '{}'",
                        root.display(),
                        target.display()
                    ),
                    None,
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn check_log_dir(&self, run_dir: &Path) -> Result<()> {
        self.check_log_root()?;
        if let Some(target) = &self.log_dir_target {
            let current = crate::interp::log_dir_target(&self.meta, run_dir)?;
            if current != *target {
                return Err(Error::runtime(
                    format!(
                        "log directory for run '{}' resolves to '{}' instead of its original target '{}'",
                        self.meta.run_id,
                        current.display(),
                        target.display()
                    ),
                    None,
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn lock_run(&self) -> Result<RunLock> {
        self.dir.check_parent(&self.path)?;
        RunLock::acquire(self.path.parent().unwrap(), &self.meta.run_id)
    }

    /// Recheck a pending review under the original lock without repairing the journal.
    pub fn lock_for_edit(&self) -> Result<(RunLock, Self)> {
        let lock = self.lock_run()?;
        let (current, _) = Self::inspect_snapshot(self.path())?;
        Ok((lock, current))
    }

    // A reviewer can suspend without submitting a decision. Persist the policy
    // before showing it, but never hold the run lock while waiting for input.
    pub fn save_review_policy(&mut self, request_id: &str) -> Result<()> {
        if self.policy_override.is_none() {
            return Ok(());
        }
        let _lock = self.lock_run()?;
        let dir = self.path.parent().unwrap();
        let mut current = self.reload_for_resume()?;
        if current.meta.run_id != self.meta.run_id
            || !current
                .pending_gate()
                .is_some_and(|r| r.request_id == request_id)
        {
            return Err(Error::runtime("stale gate request ID", None));
        }
        crate::recovery::execution_workspace(dir, &current)?;
        current.verify_sources()?;
        current.save_policy()?;
        *self = current;
        Ok(())
    }

    // Reload under the exclusive run lock before persisting a CLI override.
    pub(crate) fn reload_for_resume(&self) -> Result<Self> {
        self.dir.check_file(&self.path)?;
        let mut journal = Self::load(self.path())?.with_auto_apply_override(self.policy_override);
        // A competing response or refresh may have won the lock first. Reject
        // stale CLI input before replay can execute any new steps.
        if let Some(reply) = self.gate_reply() {
            if !journal
                .pending_gate()
                .is_some_and(|request| request.request_id == reply.request_id)
            {
                return Err(Error::runtime("stale gate request ID", None));
            }
            if journal.auto_apply() != self.auto_apply() {
                return Err(Error::runtime(
                    "publication policy changed; reopen the gate before deciding",
                    None,
                ));
            }
            journal.set_gate_reply(reply);
        }
        Ok(journal)
    }

    pub(crate) fn save_policy(&mut self) -> Result<()> {
        if let Some(enabled) = self.policy_override.take() {
            if !self.isolated {
                if enabled {
                    return Err(Error::runtime(
                        "automatic publication requires isolation",
                        None,
                    ));
                }
                return Ok(());
            }
            self.append_line(&format!(
                r#"{{"type":"auto_apply","ts":{},"enabled":{enabled}}}"#,
                unix_millis()
            ))?;
            self.auto_apply = enabled;
        }
        Ok(())
    }

    pub fn isolated(&self) -> bool {
        self.isolated
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn append_line(&self, line: &str) -> Result<()> {
        let path = self.path();
        self.dir.check_file(path)?;
        let mut file = OpenOptions::new().append(true).open(path).map_err(|err| {
            Error::runtime(
                format!("failed to append run journal '{}': {err}", path.display()),
                None,
            )
        })?;
        file.write_all(line.as_bytes())
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.sync_data())
            .map_err(|err| {
                Error::runtime(
                    format!("failed to write run journal '{}': {err}", path.display()),
                    None,
                )
            })
    }

    pub fn meta(&self) -> &JournalMeta {
        &self.meta
    }

    pub fn status(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .status
            .clone()
    }

    pub fn set_gate_reply(&mut self, decision: GateDecision) {
        self.gate_reply = Some(decision);
    }

    pub fn gate_reply(&self) -> Option<GateDecision> {
        self.gate_reply.clone()
    }

    pub fn gate(&self, addr: &str) -> Option<(GateRequest, Option<GateDecision>)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((request, decision)) = inner.gates.resolved.get(addr) {
            return Some((request.clone(), Some(decision.clone())));
        }
        inner
            .gates
            .pending
            .as_ref()
            .filter(|request| request.addr == addr)
            .map(|request| (request.clone(), None))
    }

    pub(crate) fn unfinished_gate_under(&self, addr: &str) -> bool {
        let prefix = format!("{addr}/");
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .gates
            .unfinished
            .iter()
            .any(|gate| gate.starts_with(&prefix))
    }

    pub fn pending_gate(&self) -> Option<GateRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .gates
            .pending
            .clone()
    }

    /// A refresh replaces the pending request in one durable record.
    pub fn record_gate(&self, request: &GateRequest) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .gates
            .check_request(request)
            .map_err(|msg| Error::runtime(msg, None))?;
        let line = format!(
            r#"{{"type":"gate_request","ts":{},"stmt":{},"request_id":{},"name":{},"round":{},"instructions":{},"reads":{},"writes":{},"allow_revise":{},"revision":{}{}}}"#,
            unix_millis(),
            json_string(&request.addr),
            json_string(&request.request_id),
            json_string(&request.name),
            request.round,
            json_string(&request.instructions),
            json_string_array(&request.reads),
            json_string_array(&request.writes),
            request.allow_revise,
            json_string(&request.revision),
            request
                .choices
                .as_ref()
                .map(|o| format!(r#","choices":{}"#, o.json()))
                .unwrap_or_default()
        );
        self.append_line(&line)?;
        inner.gates.open(request.clone());
        Ok(())
    }

    pub fn resolve_gate(&self, decision: &GateDecision) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .gates
            .check_decision(decision)
            .map_err(|msg| Error::runtime(msg, None))?;
        let line = format!(
            r#"{{"type":"gate_decision","ts":{},"request_id":{},"action":{},"comment":{},"selected":{},"custom":{}}}"#,
            unix_millis(),
            json_string(&decision.request_id),
            json_string(&decision.action),
            json_optional_string(decision.comment.as_deref()),
            json_string_array(&decision.selected),
            json_optional_string(decision.custom.as_deref())
        );
        self.append_line(&line)?;
        inner.gates.resolve(decision.clone());
        Ok(())
    }

    pub(crate) fn loop_items(&self, key: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .loops
            .get(key)
            .cloned()
    }

    pub(crate) fn record_loop(&self, key: &str, items: &[String]) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let line = format!(
            r#"{{"type":"for_in","ts":{},"stmt":{},"items":{}}}"#,
            unix_millis(),
            json_string(key),
            json_string_array(items)
        );
        self.append_line(&line)?;
        inner.loops.insert(key.to_owned(), items.to_vec());
        Ok(())
    }

    pub fn decision(&self, key: &str) -> Option<bool> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .decisions
            .get(key)
            .copied()
    }

    pub fn leaf(&self, key: &str) -> Option<LeafOutcome> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .leaves
            .get(key)
            .cloned()
    }

    pub(crate) fn into_pending_turns(self) -> impl Iterator<Item = RetryTurn> {
        self.inner
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .turns
            .into_values()
    }

    pub(crate) fn retry_turn(&self, key: &str) -> Option<RetryTurn> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .turns
            .get(key)
            .cloned()
    }

    pub(crate) fn record_retry(&self, key: &str, turn: &RetryTurn) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let line = format!(
            "{{\"type\":\"retry\",\"ts\":{},\"stmt\":{},\"session_dir\":{},\"identity\":{},\"workspace\":{},\"remaining\":{},\"feedback\":{}}}",
            unix_millis(), json_string(key), json_string(&turn.session_dir.to_string_lossy()),
            json_string(&turn.identity), json_string(&turn.workspace.to_string_lossy()),
            turn.remaining, json_optional_string(turn.feedback.as_deref())
        );
        self.append_line(&line)?;
        inner.turns.insert(key.to_owned(), turn.clone());
        Ok(())
    }

    pub(crate) fn record_native_id(&self, key: &str, id: &str) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let turn = inner
            .turns
            .get_mut(key)
            .ok_or_else(|| Error::runtime("missing pending retry session", None))?;
        let line = format!(
            "{{\"type\":\"retry_session\",\"ts\":{},\"stmt\":{},\"native_id\":{}}}",
            unix_millis(),
            json_string(key),
            json_string(id)
        );
        self.append_line(&line)?;
        turn.native_id = Some(id.to_owned());
        Ok(())
    }

    pub fn record_decision(&self, key: &str, value: bool) -> Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "{{\"type\":\"decision\",\"ts\":{},\"stmt\":{},\"value\":{}}}",
            unix_millis(),
            json_string(key),
            value
        );
        self.append_line(&line)?;
        inner.decisions.insert(key.to_string(), value);
        Ok(())
    }

    pub fn record_leaf_ok(&self, key: &str, output: Option<&str>) -> Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "{{\"type\":\"leaf\",\"ts\":{},\"stmt\":{},\"ok\":true,\"output\":{},\"error\":null}}",
            unix_millis(),
            json_string(key),
            json_optional_string(output)
        );
        self.append_line(&line)?;
        inner.turns.remove(key);
        inner.leaves.insert(
            key.to_string(),
            LeafOutcome::Ok {
                output: output.map(str::to_string),
            },
        );
        Ok(())
    }

    pub fn record_leaf_failed(&self, key: &str, error: &str) -> Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "{{\"type\":\"leaf\",\"ts\":{},\"stmt\":{},\"ok\":false,\"output\":null,\"error\":{}}}",
            unix_millis(),
            json_string(key),
            json_string(error)
        );
        self.append_line(&line)?;
        inner.turns.remove(key);
        inner.leaves.insert(
            key.to_string(),
            LeafOutcome::Failed {
                error: error.to_string(),
            },
        );
        Ok(())
    }

    pub fn set_status(&self, status: &str) -> Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "{{\"type\":\"status\",\"ts\":{},\"pid\":{},\"status\":{}}}",
            unix_millis(),
            std::process::id(),
            json_string(status)
        );
        self.append_line(&line)?;
        inner.status = status.to_string();
        Ok(())
    }

    /// Verifies that every recorded source file still matches its fingerprint.
    pub fn verify_sources(&self) -> Result<()> {
        let sources = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for snapshot in inner.all_snapshots() {
                snapshot.read(self.dir.canonical())?;
            }
            inner.sources.clone()
        };
        for (path, expected) in sources {
            let target = source_target(Path::new(&path))?;
            expected.check_target(&path, &target)?;
            let bytes = fs::read(target).map_err(|err| {
                Error::runtime(
                    format!(
                        "source file '{path}' recorded in the run journal is no longer readable: {err}"
                    ),
                    None,
                )
            })?;
            let actual = fingerprint_bytes(&bytes);
            if actual != expected.fingerprint {
                return Err(Error::runtime(
                    format!(
                        "source file '{path}' changed since the run started (journal fingerprint mismatch)"
                    ),
                    None,
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_root_path(&self, path: &Path) -> Result<()> {
        let root = &self.meta.root;
        let bytes = fs::read(path).map_err(|e| {
            Error::runtime(format!("cannot snapshot '{}': {e}", path.display()), None)
        })?;
        if source_target(path)? != *root || fingerprint_bytes(&bytes) != self.meta.root_fingerprint
        {
            return Err(Error::runtime("workflow changed during launch", None));
        }
        self.freeze_source(root, root, &bytes)?;
        if let Some(dir) = root.ancestors().find(|p| p.ends_with(".dfl/workflows")) {
            self.freeze_tree(dir, root)?;
        }
        Ok(())
    }

    pub(crate) fn ensure_dependencies(
        &self,
        dependencies: &[crate::ast::Dependency],
    ) -> Result<()> {
        let snapshots = self.has_snapshots();
        for input in dependencies {
            if snapshots {
                self.freeze_source(&input.path, &input.target, input.text.as_bytes())?;
            } else {
                self.ensure_loaded_source(&input.path, &input.target, input.text.as_bytes())?;
            }
        }
        // Missing records must not turn a previously loaded child's inputs
        // into new live dependencies on replay. Seal each expanded set once.
        if snapshots {
            for input in dependencies.iter().filter(|input| input.script) {
                self.freeze_script_dir(&input.target)?;
            }
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let count = inner.snapshot_count();
            if inner.sealed_sources != count {
                self.append_line(&format!(r#"{{"type":"sources_ready","count":{count}}}"#))?;
                inner.sealed_sources = count;
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_loaded_source(
        &self,
        path: &Path,
        target: &Path,
        bytes: &[u8],
    ) -> Result<()> {
        self.record_target(path, fingerprint_bytes(bytes), Some(target))
    }

    /// Records a newly loaded source file or verifies an already known one.
    pub fn ensure_source(&self, path: &Path, content: &str) -> Result<()> {
        self.ensure_fingerprint(path, fingerprint_bytes(content.as_bytes()))
    }

    /// Records a newly loaded binary source file or verifies an already known one.
    pub fn ensure_source_bytes(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.ensure_fingerprint(path, fingerprint_bytes(bytes))
    }

    fn ensure_fingerprint(&self, path: &Path, fingerprint: String) -> Result<()> {
        self.record_target(path, fingerprint, None)
    }

    fn record_target(&self, path: &Path, fingerprint: String, loaded: Option<&Path>) -> Result<()> {
        let target = source_target(path)?;
        if loaded.is_some_and(|expected| expected != target) {
            return Err(Error::runtime(
                format!(
                    "source file '{}' changed canonical target after loading",
                    path.display()
                ),
                None,
            ));
        }
        let key = path.to_string_lossy().into_owned();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(expected) = inner.sources.get(&key) {
            expected.check_target(&key, &target)?;
            if expected.fingerprint != fingerprint {
                return Err(Error::runtime(
                    format!(
                        "source file '{key}' changed since the run started (journal fingerprint mismatch)"
                    ),
                    None,
                ));
            }
            return Ok(());
        }
        let line = format!(
            "{{\"type\":\"source\",\"ts\":{},\"path\":{},\"target\":{},\"fingerprint\":{}}}",
            unix_millis(),
            json_string(&key),
            json_string(&target.to_string_lossy()),
            json_string(&fingerprint)
        );
        self.append_line(&line)?;
        inner.sources.insert(
            key,
            SourceRecord {
                fingerprint,
                target: Some(target),
            },
        );
        Ok(())
    }
}

fn source_target(path: &Path) -> Result<PathBuf> {
    let target = fs::canonicalize(path).map_err(|err| {
        Error::runtime(
            format!(
                "source file '{}' is no longer readable: {err}",
                path.display()
            ),
            None,
        )
    })?;
    if !target.is_file() {
        return Err(Error::runtime(
            format!("source file '{}' must be a regular file", path.display()),
            None,
        ));
    }
    Ok(target)
}

/// Returns a stable FNV-1a fingerprint for source content.
pub fn fingerprint_bytes(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Builds a readable, unambiguous statement address component.
pub fn extend_addr(parent: &str, segment: &str) -> String {
    if parent.is_empty() {
        format!("{}:{segment}", segment.len())
    } else {
        format!("{parent}/{}:{segment}", segment.len())
    }
}

// Project a runtime address onto the static preview. Child filenames may
// contain slashes and colons, so consume the byte lengths from extend_addr.
pub fn static_step_id(addr: &str) -> String {
    let mut id = String::from("root");
    let mut rest = addr.strip_prefix("root").unwrap_or(addr);
    while let Some(encoded) = rest.strip_prefix('/') {
        let Some((length, tail)) = encoded.split_once(':') else {
            break;
        };
        let Some(segment) = length.parse::<usize>().ok().and_then(|n| tail.get(..n)) else {
            break;
        };
        rest = &tail[segment.len()..];
        if segment.starts_with("iter:") || segment.starts_with("round:") {
            continue;
        }
        id.push('/');
        id.push_str(if segment.starts_with("child:") {
            "child"
        } else {
            segment
        });
    }
    id
}

pub fn validate_run_id(run_id: &str) -> Result<()> {
    if run_id.is_empty()
        || run_id == "."
        || run_id == ".."
        || run_id.contains('/')
        || run_id.contains('\\')
        || run_id.chars().any(char::is_whitespace)
    {
        return Err(Error::parse(format!("invalid run id '{run_id}'"), None));
    }
    Ok(())
}

/// Locates the run directory for `run_id` under the given base workspace.
pub fn locate_run_dir(base: &Path, run_id: &str) -> Result<PathBuf> {
    validate_run_id(run_id)?;
    let canonical_base = fs::canonicalize(base).map_err(|err| {
        Error::runtime(
            format!(
                "failed to resolve base workspace '{}': {err}",
                base.display()
            ),
            None,
        )
    })?;
    let runs = canonical_base.join(".dfl").join("runs");
    let direct = runs.join(run_id);
    if direct.join(JOURNAL_FILE).is_file() {
        let canonical_direct = fs::canonicalize(&direct).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to resolve run directory '{}': {err}",
                    direct.display()
                ),
                None,
            )
        })?;
        if !canonical_direct.starts_with(&canonical_base) {
            return Err(Error::runtime(
                format!(
                    "run directory '{}' resolves outside the base workspace",
                    direct.display()
                ),
                None,
            ));
        }
        return Ok(canonical_direct);
    }
    if direct.is_dir() {
        return Err(Error::runtime(
            format!(
                "run '{run_id}' is not resumable: '{}' is missing",
                direct.join(JOURNAL_FILE).display()
            ),
            None,
        ));
    }
    let locator = runs.join(format!("{run_id}.locator"));
    match fs::symlink_metadata(&locator) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(Error::runtime(
                format!(
                    "run '{run_id}' was not found under '{}'; pass --workspace <dir> if it was started from another workspace",
                    runs.display()
                ),
                None,
            ));
        }
        Err(err) => {
            return Err(Error::runtime(
                format!(
                    "failed to inspect run locator '{}': {err}",
                    locator.display()
                ),
                None,
            ));
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(Error::runtime(
                format!("run locator '{}' must be a regular file", locator.display()),
                None,
            ));
        }
        Ok(_) => {}
    }
    match fs::read_to_string(&locator) {
        Ok(text) => {
            let target = PathBuf::from(text.trim());
            let canonical_target = fs::canonicalize(&target).map_err(|err| {
                Error::runtime(
                    format!(
                        "run locator '{}' points to an unavailable run directory '{}': {err}",
                        locator.display(),
                        target.display()
                    ),
                    None,
                )
            })?;
            if !canonical_target.starts_with(&canonical_base)
                || !canonical_target.join(JOURNAL_FILE).is_file()
            {
                return Err(Error::runtime(
                    format!(
                        "run locator '{}' does not point to a resumable run",
                        locator.display()
                    ),
                    None,
                ));
            }
            Ok(canonical_target)
        }
        Err(err) => Err(Error::runtime(
            format!("failed to read run locator '{}': {err}", locator.display()),
            None,
        )),
    }
}

/// Writes a pointer from the base workspace to a run directory in a header workspace.
pub fn write_locator(base_workspace: &Path, run_id: &str, run_dir: &Path) -> Result<()> {
    validate_run_id(run_id)?;
    let runs = base_workspace.join(".dfl").join("runs");
    fs::create_dir_all(&runs).map_err(|err| {
        Error::runtime(
            format!(
                "failed to create run locator directory '{}': {err}",
                runs.display()
            ),
            None,
        )
    })?;
    let locator = runs.join(format!("{run_id}.locator"));
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&locator)
        .and_then(|mut file| writeln!(file, "{}", run_dir.display()))
        .map_err(|err| {
            Error::runtime(
                format!("failed to write run locator '{}': {err}", locator.display()),
                None,
            )
        })
}

/// Exclusive advisory run lock; the OS releases it when the process exits.
#[derive(Debug)]
pub struct RunLock {
    _file: fs::File,
}

impl RunLock {
    pub fn acquire(run_dir: &Path, run_id: &str) -> Result<Self> {
        let path = run_dir.join(".lock");
        let mut file = match OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                PinnedDir::for_file(&path, "run lock")?.check_file(&path)?;
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(|err| {
                        Error::runtime(
                            format!("failed to open run lock '{}': {err}", path.display()),
                            None,
                        )
                    })?
            }
            Err(err) => {
                return Err(Error::runtime(
                    format!("failed to create run lock '{}': {err}", path.display()),
                    None,
                ));
            }
        };
        let locked = crate::cancel::try_lock_exclusive(&file).map_err(|err| {
            Error::runtime(
                format!("failed to lock run '{}': {err}", path.display()),
                None,
            )
        })?;
        if !locked {
            let pid = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            let detail = match pid {
                Some(pid) => format!("run '{run_id}' is still active (pid {pid})"),
                None => format!("run '{run_id}' is already active"),
            };
            return Err(Error::runtime(detail, None));
        }
        let _ = file.set_len(0);
        writeln!(file, "{}", std::process::id()).map_err(|err| {
            Error::runtime(
                format!("failed to write run lock '{}': {err}", path.display()),
                None,
            )
        })?;
        let _ = file.sync_data();
        Ok(Self { _file: file })
    }
}

fn journal_error(path: &Path, index: usize, message: &str) -> Error {
    Error::runtime(
        format!(
            "failed to load run journal '{}': {message} at line {}",
            path.display(),
            index + 1
        ),
        None,
    )
}

fn required_str(value: &Json, field: &str) -> std::result::Result<String, String> {
    value
        .get(field)
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("record has no string '{field}'"))
}

fn optional_path(
    value: Option<&Json>,
    field: &str,
) -> std::result::Result<Option<PathBuf>, String> {
    match value {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => Ok(Some(PathBuf::from(text))),
        Some(_) => Err(format!("'{field}' must be a string or null")),
    }
}

fn parse_meta(value: &Json) -> std::result::Result<JournalMeta, String> {
    let Some(Json::UInt(version)) = value.get("version") else {
        return Err("meta.version must be an unsigned integer".into());
    };
    if *version != u64::from(JOURNAL_VERSION) {
        return Err(format!(
            "unsupported journal version {version} (expected {JOURNAL_VERSION})"
        ));
    }
    let run_id = required_str(value, "run_id")?;
    let root = PathBuf::from(required_str(value, "root")?);
    let root_fingerprint = required_str(value, "root_fingerprint")?;
    let base_workspace = PathBuf::from(required_str(value, "base_workspace")?);
    let program_workspace = PathBuf::from(required_str(value, "program_workspace")?);
    let params = parse_params(
        value
            .get("params")
            .ok_or_else(|| "meta has no params".to_string())?,
    )?;
    let log_root = optional_path(value.get("log_root"), "log_root")?;
    let log_base = optional_path(value.get("log_base"), "log_base")?;
    let parse_tokens = |field: &str| match value.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Array(items)) => {
            let mut tokens = Vec::with_capacity(items.len());
            for item in items {
                tokens.push(
                    item.as_str()
                        .ok_or_else(|| format!("{field} must contain strings"))?
                        .to_string(),
                );
            }
            Ok(Some(tokens))
        }
        Some(_) => Err(format!("{field} must be an array or null")),
    };
    let pi_tokens = parse_tokens("pi_tokens")?;
    let codex_tokens = parse_tokens("codex_tokens")?;
    let agent_command = match value.get("agent_command") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => Some(text.clone()),
        Some(_) => return Err("agent_command must be a string or null".to_string()),
    };
    if !matches!(
        (&pi_tokens, &codex_tokens, &agent_command),
        (Some(_), None, None) | (None, Some(_), None) | (None, None, Some(_))
    ) {
        return Err(
            "meta must specify exactly one of pi_tokens, codex_tokens or agent_command".to_string(),
        );
    }
    let models = parse_models(
        value
            .get("models")
            .ok_or_else(|| "meta has no models object".to_string())?,
    )?;
    let agent_vars = parse_agent_vars(
        value
            .get("agent_vars")
            .ok_or_else(|| "meta has no agent_vars object".to_string())?,
    )?;
    let notifications = match value.get("notifications") {
        None => "auto".to_owned(),
        Some(Json::String(mode)) if crate::config::valid_notifications(mode) => mode.clone(),
        Some(_) => return Err("notifications must be auto, native, terminal or off".to_owned()),
    };
    let bell = match value.get("bell") {
        None => true,
        Some(value) => value.as_bool().ok_or("bell must be a boolean")?,
    };
    let agent_timeout = match value.get("agent_timeout_secs") {
        None | Some(Json::Null) => DEFAULT_AGENT_TIMEOUT,
        Some(Json::UInt(seconds)) => {
            if *seconds == 0 {
                return Err("agent_timeout_secs must be a positive integer".to_string());
            }
            Duration::from_secs(*seconds)
        }
        Some(Json::Number(number)) => {
            if !number.is_finite()
                || *number < 1.0
                || number.fract() != 0.0
                || *number >= u64::MAX as f64
            {
                return Err("agent_timeout_secs must be a positive integer".to_string());
            }
            Duration::from_secs(*number as u64)
        }
        Some(_) => return Err("agent_timeout_secs must be a positive integer".to_string()),
    };
    let bash_timeout = match value.get("bash_timeout_secs") {
        None | Some(Json::Null) => DEFAULT_BASH_TIMEOUT,
        Some(Json::UInt(seconds)) => {
            if *seconds == 0 {
                return Err("bash_timeout_secs must be a positive integer".to_string());
            }
            Duration::from_secs(*seconds)
        }
        Some(Json::Number(number)) => {
            if !number.is_finite()
                || *number < 1.0
                || number.fract() != 0.0
                || *number >= u64::MAX as f64
            {
                return Err("bash_timeout_secs must be a positive integer".to_string());
            }
            Duration::from_secs(*number as u64)
        }
        Some(_) => return Err("bash_timeout_secs must be a positive integer".to_string()),
    };
    Ok(JournalMeta {
        run_id,
        root,
        root_fingerprint,
        base_workspace,
        program_workspace,
        params,
        log_root,
        log_base,
        pi_tokens,
        codex_tokens,
        agent_command,
        models,
        agent_vars,
        agent_timeout,
        bash_timeout,
        notifications,
        bell,
    })
}

fn parse_params(value: &Json) -> std::result::Result<Params, String> {
    let Json::Object(entries) = value else {
        return Err("params must be an object".to_string());
    };
    let mut params = Params::new();
    for (key, value) in entries {
        if !is_valid_param_name(key) {
            return Err(format!("invalid parameter name '{key}' in params"));
        }
        let text = value
            .as_str()
            .ok_or_else(|| format!("parameter '{key}' must be a string"))?;
        params.insert(key.clone(), text.to_string());
    }
    Ok(params)
}

fn parse_models(value: &Json) -> std::result::Result<ModelProfiles, String> {
    let Json::Object(entries) = value else {
        return Err("models must be an object".to_string());
    };
    let mut models = ModelProfiles::new();
    for (name, value) in entries {
        let Json::Object(fields) = value else {
            return Err(format!("model profile '{name}' must be an object"));
        };
        let mut model = None;
        let mut thinking = None;
        for (field, item) in fields {
            match field.as_str() {
                "model" => {
                    model = Some(
                        item.as_str()
                            .ok_or_else(|| {
                                format!("model profile '{name}' model must be a string")
                            })?
                            .to_string(),
                    );
                }
                "thinking" => {
                    thinking = match item {
                        Json::Null => None,
                        Json::String(text) => Some(text.clone()),
                        _ => {
                            return Err(format!(
                                "model profile '{name}' thinking must be a string or null"
                            ))
                        }
                    };
                }
                other => return Err(format!("unknown field '{other}' in model profile '{name}'")),
            }
        }
        let profile = ModelProfile {
            model: model.ok_or_else(|| format!("model profile '{name}' has no model"))?,
            thinking,
        };
        profile
            .validate()
            .map_err(|message| format!("model profile '{name}': {message}"))?;
        models.insert(name.clone(), profile);
    }
    Ok(models)
}

fn parse_agent_vars(value: &Json) -> std::result::Result<AgentVars, String> {
    let Json::Object(entries) = value else {
        return Err("agent_vars must be an object".to_string());
    };
    let mut vars = AgentVars::default();
    for (field, item) in entries {
        let parsed = match item {
            Json::Null => None,
            Json::String(text) => Some(text.clone()),
            _ => return Err(format!("agent_vars '{field}' must be a string or null")),
        };
        match field.as_str() {
            "model" => vars.model = parsed,
            "thinking" => vars.thinking = parsed,
            other => return Err(format!("unknown field '{other}' in agent_vars")),
        }
    }
    vars.validate()
        .map_err(|message| format!("agent_vars: {message}"))?;
    Ok(vars)
}

fn meta_json(meta: &JournalMeta) -> String {
    let params: Vec<String> = meta
        .params
        .iter()
        .map(|(key, value)| format!("{}:{}", json_string(key), json_string(value)))
        .collect();
    let models: Vec<String> = meta
        .models
        .iter()
        .map(|(name, profile)| {
            format!(
                "{}:{{\"model\":{},\"thinking\":{}}}",
                json_string(name),
                json_string(&profile.model),
                json_optional_string(profile.thinking.as_deref())
            )
        })
        .collect();
    let log_root = meta
        .log_root
        .as_ref()
        .map(|path| json_string(&path.to_string_lossy()))
        .unwrap_or_else(|| "null".to_string());
    let log_base = meta
        .log_base
        .as_ref()
        .map(|path| json_string(&path.to_string_lossy()))
        .unwrap_or_else(|| "null".to_string());
    let pi_tokens = json_optional_list(meta.pi_tokens.as_deref());
    let codex_tokens = json_optional_list(meta.codex_tokens.as_deref());
    let agent_command = json_optional_string(meta.agent_command.as_deref());
    format!(
        "{{\"type\":\"meta\",\"version\":{},\"ts\":{},\"run_id\":{},\"root\":{},\"root_fingerprint\":{},\"base_workspace\":{},\"program_workspace\":{},\"params\":{{{}}},\"log_root\":{},\"log_base\":{},\"pi_tokens\":{},\"codex_tokens\":{},\"agent_command\":{},\"models\":{{{}}},\"agent_vars\":{{\"model\":{},\"thinking\":{}}},\"agent_timeout_secs\":{},\"bash_timeout_secs\":{},\"notifications\":{},\"bell\":{}}}",
        JOURNAL_VERSION,
        unix_millis(),
        json_string(&meta.run_id),
        json_string(&meta.root.to_string_lossy()),
        json_string(&meta.root_fingerprint),
        json_string(&meta.base_workspace.to_string_lossy()),
        json_string(&meta.program_workspace.to_string_lossy()),
        params.join(","),
        log_root,
        log_base,
        pi_tokens,
        codex_tokens,
        agent_command,
        models.join(","),
        json_optional_string(meta.agent_vars.model.as_deref()),
        json_optional_string(meta.agent_vars.thinking.as_deref()),
        meta.agent_timeout.as_secs(),
        meta.bash_timeout.as_secs(),
        json_string(&meta.notifications),
        meta.bell,
    )
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("dfl-journal-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::canonicalize(path).unwrap()
    }

    fn meta_for(temp: &Path) -> JournalMeta {
        JournalMeta {
            run_id: "run-1".to_string(),
            root: temp.join("workflow.dfl"),
            root_fingerprint: "abc".to_string(),
            base_workspace: temp.to_path_buf(),
            program_workspace: temp.to_path_buf(),
            params: Params::from([("prompt".to_string(), "hello".to_string())]),
            log_root: None,
            log_base: None,
            pi_tokens: Some(vec!["pi".to_string()]),
            codex_tokens: None,
            agent_command: None,
            models: ModelProfiles::new(),
            agent_vars: AgentVars::default(),
            agent_timeout: DEFAULT_AGENT_TIMEOUT,
            bash_timeout: DEFAULT_BASH_TIMEOUT,
            notifications: "auto".into(),
            bell: true,
        }
    }

    #[test]
    fn parse_meta_requires_the_supported_integer_version() {
        let base = meta_json(&meta_for(Path::new("/tmp")));
        let parse = |line: &str| parse_meta(&parse_json_line(line).unwrap());
        assert_eq!(parse(&base).unwrap().run_id, "run-1");

        for field in [
            r#""version":1.5,"#,
            r#""version":1.0,"#,
            r#""version":1e0,"#,
            r#""version":1.0000000000000001,"#,
            r#""version":-1,"#,
            r#""version":"1","#,
            "",
            r#""version":2,"#,
        ] {
            let line = base.replacen(r#""version":1,"#, field, 1);
            let err = parse(&line).unwrap_err();
            assert!(err.contains("version"), "{field:?}: {err}");
        }
    }

    #[test]
    fn adapter_settings_are_exclusive_and_legacy_meta_is_supported() {
        let mut meta = meta_for(Path::new("/tmp"));
        let parse = |line: &str| parse_meta(&parse_json_line(line).unwrap());
        let legacy = meta_json(&meta).replace(r#","codex_tokens":null"#, "");
        assert_eq!(parse(&legacy).unwrap().pi_tokens, meta.pi_tokens);
        meta.codex_tokens = Some(vec!["subcodex".into(), "--yolo".into()]);
        assert!(parse(&meta_json(&meta)).is_err());
        meta.pi_tokens = None;
        assert_eq!(
            parse(&meta_json(&meta)).unwrap().codex_tokens,
            meta.codex_tokens
        );
        meta.agent_command = Some("external".into());
        assert!(parse(&meta_json(&meta)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resumed_log_directory_accepts_an_alias_to_the_original_target() {
        use std::os::unix::fs::symlink;

        let temp = temp_dir("log-dir-alias");
        let logs = temp.join("logs");
        let run = temp.join("run");
        let path = run.join(JOURNAL_FILE);
        fs::create_dir_all(logs.join("original")).unwrap();
        let mut meta = meta_for(&temp);
        let alias = logs.join(&meta.run_id);
        symlink("original", &alias).unwrap();
        meta.log_root = Some(logs.clone());
        Journal::create(&path, meta).unwrap();
        fs::remove_file(&alias).unwrap();
        symlink(logs.join("original"), &alias).unwrap();
        Journal::load(&path).unwrap().check_log_dir(&run).unwrap();
        fs::remove_dir_all(temp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn journal_append_rechecks_file_and_parent_after_load() {
        use std::os::unix::fs::symlink;

        for replace_parent in [false, true] {
            let temp = temp_dir("journal-redirect");
            let work = temp.join("work");
            let run = work.join(".dfl/runs/run-1");
            let path = run.join(JOURNAL_FILE);
            let journal = Journal::create(&path, meta_for(&work)).unwrap();
            journal.set_status("failed").unwrap();
            let journal = Journal::load(&path).unwrap();
            let outside = temp.join("outside");
            fs::create_dir(&outside).unwrap();
            let target = outside.join(JOURNAL_FILE);
            fs::write(&target, "safe").unwrap();
            if replace_parent {
                fs::rename(&run, temp.join("original")).unwrap();
                symlink(&outside, &run).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
                symlink(&target, &path).unwrap();
            }

            let result = journal.set_status("running");
            assert_eq!(fs::read_to_string(target).unwrap(), "safe");
            let err = result.unwrap_err();
            assert!(err.message.contains("journal"), "{err}");
            assert_eq!(journal.status(), "failed");
            fs::remove_dir_all(temp).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn journal_append_rejects_a_hard_link_to_another_file() {
        let temp = temp_dir("journal-hard-link");
        let run = temp.join("run");
        let path = run.join(JOURNAL_FILE);
        let journal = Journal::create(&path, meta_for(&temp)).unwrap();
        let target = temp.join("target");
        fs::write(&target, "safe").unwrap();
        fs::remove_file(&path).unwrap();
        fs::hard_link(&target, &path).unwrap();
        assert!(journal
            .set_status("done")
            .unwrap_err()
            .message
            .contains("journal"));
        assert_eq!(fs::read_to_string(target).unwrap(), "safe");
        fs::remove_dir_all(temp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rechecks_recorded_dependencies_even_when_symlink_contents_match() {
        use std::os::unix::fs::symlink;
        let temp = temp_dir("dependencies");
        let path = temp.join(JOURNAL_FILE);
        let mut meta = meta_for(&temp);
        fs::write(&meta.root, "root").unwrap();
        meta.root_fingerprint = fingerprint_bytes(b"root");
        let journal = Journal::create(&path, meta).unwrap();
        let alias = temp.join("instructions");
        let library = temp.join("library.dfl");
        fs::write(&library, "library").unwrap();
        for name in ["first", "second"] {
            fs::write(temp.join(name), "text").unwrap();
        }
        symlink("first", &alias).unwrap();
        let inputs = [library.clone(), alias.clone()].map(|path| crate::ast::Dependency {
            target: path.canonicalize().unwrap(),
            text: fs::read_to_string(&path).unwrap(),
            script: false,
            path,
        });
        journal.ensure_dependencies(&inputs).unwrap();
        let loaded = Journal::load(&path).unwrap();
        loaded.verify_sources().unwrap();
        fs::remove_file(&alias).unwrap();
        assert!(loaded.verify_sources().is_err());
        symlink("second", &alias).unwrap();
        assert!(loaded
            .verify_sources()
            .unwrap_err()
            .message
            .contains("canonical target"));
        assert!(loaded.ensure_dependencies(&inputs).is_err());
        fs::remove_file(&alias).unwrap();
        symlink("first", &alias).unwrap();
        fs::write(&library, "changed").unwrap();
        assert!(loaded
            .verify_sources()
            .unwrap_err()
            .message
            .contains("fingerprint"));
        fs::write(&library, "library").unwrap();
        loaded.verify_sources().unwrap();
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn old_source_records_without_targets_still_check_content() {
        let temp = temp_dir("legacy-source");
        let path = temp.join(JOURNAL_FILE);
        let mut meta = meta_for(&temp);
        fs::write(&meta.root, "root").unwrap();
        meta.root_fingerprint = fingerprint_bytes(b"root");
        let child = temp.join("child.dfl");
        fs::write(&child, "child").unwrap();
        let journal = Journal::create(&path, meta).unwrap();
        journal
            .append_line(&format!(
                r#"{{"type":"source","path":{},"fingerprint":{}}}"#,
                json_string(&child.to_string_lossy()),
                json_string(&fingerprint_bytes(b"child"))
            ))
            .unwrap();
        let loaded = Journal::load(&path).unwrap();
        loaded.verify_sources().unwrap();
        fs::write(&child, "changed").unwrap();
        assert!(loaded.verify_sources().is_err());
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn legacy_isolated_journal_replays_complete_leaves_and_accepts_new_progress() {
        let temp = temp_dir("isolation-journal");
        let path = temp.join(JOURNAL_FILE);
        let journal = Journal::create_run(&path, meta_for(&temp), true, false).unwrap();
        journal.append_line(r#"{"type":"checkpoint","stmt":"root","checkpoint":0,"workspace_tree":"a","artifacts_tree":"b"}"#).unwrap();
        let leaf = r#"{"type":"leaf","stmt":"child","ok":true,"output":"done","checkpoint":1,"workspace_tree":"c","artifacts_tree":"d"}"#;
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        write!(file, "{leaf}").unwrap();
        let (before, _) = Journal::inspect_snapshot(&path).unwrap();
        assert!(before.isolated());
        assert!(before.leaf("child").is_none());
        writeln!(file).unwrap();
        let after = Journal::load(&path).unwrap();
        assert_eq!(
            after.leaf("child"),
            Some(LeafOutcome::Ok {
                output: Some("done".into())
            })
        );
        after.record_leaf_ok("next", None).unwrap();
        let (resumed, raw) = Journal::inspect_snapshot(&path).unwrap();
        assert_eq!(resumed.leaf("child"), after.leaf("child"));
        assert_eq!(resumed.leaf("next"), Some(LeafOutcome::Ok { output: None }));
        let next = raw.lines().last().unwrap();
        for field in ["checkpoint", "workspace_tree", "artifacts_tree"] {
            assert!(!next.contains(field), "{next}");
        }
    }

    #[test]
    fn rejects_malformed_legacy_checkpoints() {
        let temp = temp_dir("invalid-legacy-checkpoints");
        let path = temp.join(JOURNAL_FILE);
        let journal = Journal::create_run(&path, meta_for(&temp), true, false).unwrap();
        assert!(Journal::load(&path).is_ok());
        journal.append_line(r#"{"type":"checkpoint","stmt":"root","checkpoint":0,"workspace_tree":"a","artifacts_tree":"b"}"#).unwrap();
        let prefix = fs::read_to_string(&path).unwrap();
        for record in [
            r#"{"type":"checkpoint","stmt":"join","checkpoint":1,"workspace_tree":"c"}"#,
            r#"{"type":"checkpoint","stmt":"root","checkpoint":1,"workspace_tree":"c","artifacts_tree":"d"}"#,
            r#"{"type":"leaf","stmt":"child","ok":true,"output":"done","checkpoint":0,"workspace_tree":"c","artifacts_tree":"d"}"#,
            r#"{"type":"leaf","stmt":"child","ok":true,"output":"done","checkpoint":1,"workspace_tree":null,"artifacts_tree":"d"}"#,
        ] {
            fs::write(&path, format!("{prefix}{record}\n")).unwrap();
            assert!(Journal::load(&path).is_err(), "accepted {record}");
        }
    }

    fn gate_request(id: &str) -> GateRequest {
        GateRequest {
            addr: "review/1".into(),
            request_id: id.into(),
            name: "review".into(),
            round: 1,
            instructions: "Review \"scope\".\nCheck impact.".into(),
            reads: vec!["draft.md".into(), "notes.md".into()],
            writes: vec!["draft.md".into()],
            allow_revise: true,
            choices: None,
            revision: "first".into(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn gate_edit_does_not_repair_or_lock_a_redirected_journal() {
        let temp = temp_dir("gate-edit-redirect");
        let run = temp.join("run");
        let path = run.join(JOURNAL_FILE);
        let journal = Journal::create(&path, meta_for(&temp)).unwrap();
        journal.record_gate(&gate_request("a")).unwrap();
        journal.set_status("waiting").unwrap();
        let (review, _) = Journal::inspect_snapshot(&path).unwrap();
        let partial = format!("{}unfinished", fs::read_to_string(&path).unwrap());
        fs::write(&path, &partial).unwrap();
        {
            let (_lock, current) = review.lock_for_edit().unwrap();
            assert_eq!(current.pending_gate().unwrap().request_id, "a");
            assert_eq!(fs::read_to_string(&path).unwrap(), partial);
        }

        let outside = temp.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join(JOURNAL_FILE), &partial).unwrap();
        fs::write(outside.join(".lock"), "safe").unwrap();
        fs::rename(&run, temp.join("original")).unwrap();
        std::os::unix::fs::symlink(&outside, &run).unwrap();
        assert!(review
            .lock_for_edit()
            .is_err_and(|e| e.message.contains("journal")));
        assert_eq!(fs::read_to_string(outside.join(".lock")).unwrap(), "safe");
        assert_eq!(
            fs::read_to_string(outside.join(JOURNAL_FILE)).unwrap(),
            partial
        );
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn gate_refresh_and_decisions_survive_restart_but_cli_reply_does_not() {
        let temp = temp_dir("gate-roundtrip");
        let path = temp.join(JOURNAL_FILE);
        let _lock = RunLock::acquire(&temp, "run-1").unwrap();
        let mut journal = Journal::create(&path, meta_for(&temp)).unwrap();
        let first = gate_request("a");
        journal.record_gate(&first).unwrap();
        journal.set_status("waiting").unwrap();
        let reply = GateDecision {
            request_id: "a".into(),
            action: "refresh".into(),
            selected: vec![],
            custom: None,
            comment: None,
        };
        journal.set_gate_reply(reply);
        let journal = journal.reload_for_resume().unwrap();
        assert_eq!(journal.gate_reply().unwrap().action, "refresh");
        assert_eq!(journal.status(), "waiting");
        let mut refreshed = gate_request("b");
        refreshed.revision = "edited".into();
        journal.record_gate(&refreshed).unwrap();
        assert!(journal.reload_for_resume().is_err());
        let (journal, _) = Journal::inspect_snapshot(&path).unwrap();
        assert!(journal.gate_reply().is_none());
        let request = journal.pending_gate().unwrap();
        assert_eq!(request.request_id, "b");
        assert_eq!(request.revision, "edited");
        assert_eq!(request.instructions, first.instructions);
        assert_eq!(request.reads, first.reads);
        assert_eq!(request.writes, first.writes);
        assert!(journal.gate(&first.addr).unwrap().1.is_none());
        assert!(journal.record_gate(&first).is_err());
        let mut decision = GateDecision {
            request_id: "a".into(),
            action: "revise".into(),
            comment: Some("More\n\"details\".".into()),
            selected: vec![],
            custom: None,
        };
        assert!(journal.resolve_gate(&decision).is_err());
        decision.request_id = "b".into();
        journal.resolve_gate(&decision).unwrap();
        let journal = Journal::load(&path).unwrap();
        assert!(journal.pending_gate().is_none());
        assert!(journal.resolve_gate(&decision).is_err());
        assert!(journal.record_gate(&gate_request("c")).is_err());
        let mut next = gate_request("c");
        next.round = 2;
        next.addr = "review/2".into();
        journal.record_gate(&next).unwrap();
        assert!(journal.resolve_gate(&decision).is_err());
        journal
            .resolve_gate(&GateDecision {
                request_id: "c".into(),
                action: "reject".into(),
                selected: vec![],
                custom: None,
                comment: None,
            })
            .unwrap();
        journal.set_status("rejected").unwrap();
        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.status(), "rejected");
        assert_eq!(
            journal.gate(&first.addr).unwrap().1.unwrap().comment,
            decision.comment
        );
        let rejection = journal.gate(&next.addr).unwrap().1.unwrap();
        assert_eq!(rejection.action, "reject");
        assert!(rejection.comment.is_none());
        assert!(journal.pending_gate().is_none());
    }

    #[test]
    fn invalid_gate_transitions_are_rejected_on_write_and_replay() {
        let temp = temp_dir("gate-invalid");
        let path = temp.join(JOURNAL_FILE);
        let journal = Journal::create(&path, meta_for(&temp)).unwrap();
        let mut request = gate_request("a");
        let mut decision = GateDecision {
            request_id: "a".into(),
            action: "revise".into(),
            comment: Some("  \n".into()),
            selected: vec![],
            custom: None,
        };
        assert!(journal.resolve_gate(&decision).is_err());
        journal.record_gate(&request).unwrap();
        assert!(journal.resolve_gate(&decision).is_err());
        assert!(journal.record_gate(&request).is_err());
        request.request_id = "b".into();
        request.addr = "other".into();
        assert!(journal.record_gate(&request).is_err());
        decision.action = "refresh".into();
        assert!(journal.resolve_gate(&decision).is_err());
        decision.action = "approve".into();
        journal.resolve_gate(&decision).unwrap();
        request.allow_revise = false;
        journal.record_gate(&request).unwrap();
        decision.request_id = "b".into();
        decision.action = "revise".into();
        decision.comment = Some("Change this".into());
        assert!(journal.resolve_gate(&decision).is_err());
        let records = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = records.lines().collect();
        assert_eq!(lines.len(), 4);
        for invalid in [
            lines[1].to_owned(),
            lines[2].to_owned(),
            r#"{"type":"gate_decision","request_id":"b","action":"revise","comment":"Change this"}"#.to_owned(),
            r#"{"type":"gate_decision","request_id":"b","action":"approve","comment":false}"#.to_owned(),
        ] {
            fs::write(&path, format!("{records}{invalid}\n")).unwrap();
            assert!(Journal::load(&path).is_err());
        }
        for invalid in [
            lines[1].replace("\"round\":1", "\"round\":1.5"),
            lines[1].replace("\"notes.md\"", "false"),
            lines[2].to_owned(),
        ] {
            fs::write(&path, format!("{}\n{invalid}\n", lines[0])).unwrap();
            assert!(Journal::load(&path).is_err());
        }
    }

    #[test]
    fn writes_and_loads_journal_records() {
        let temp = temp_dir("roundtrip");
        let path = temp.join(JOURNAL_FILE);
        let meta = meta_for(&temp);
        let journal = Journal::create(&path, meta.clone()).unwrap();
        journal.set_status("running").unwrap();
        journal.record_decision("stmt", true).unwrap();
        journal.record_leaf_ok("leaf", Some("done")).unwrap();
        journal.record_leaf_failed("bad", "boom").unwrap();
        fs::write(temp.join("child.dfl"), "child").unwrap();
        journal
            .ensure_source(&temp.join("child.dfl"), "child")
            .unwrap();
        journal.set_status("interrupted").unwrap();
        journal.set_status("running").unwrap();
        journal.set_status("done").unwrap();

        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().run_id, meta.run_id);
        assert_eq!(loaded.meta().agent_timeout, meta.agent_timeout);
        assert_eq!(
            loaded.meta().params.get("prompt").map(String::as_str),
            Some("hello")
        );
        assert_eq!(loaded.decision("stmt"), Some(true));
        assert_eq!(
            loaded.leaf("leaf"),
            Some(LeafOutcome::Ok {
                output: Some("done".to_string())
            })
        );
        assert_eq!(
            loaded.leaf("bad"),
            Some(LeafOutcome::Failed {
                error: "boom".to_string()
            })
        );
        assert_eq!(loaded.status(), "done");
    }

    #[test]
    fn roundtrips_custom_agent_timeout() {
        let temp = temp_dir("timeout-roundtrip");
        let path = temp.join(JOURNAL_FILE);
        let mut meta = meta_for(&temp);
        meta.agent_timeout = Duration::from_secs(90);
        let journal = Journal::create(&path, meta.clone()).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().agent_timeout, Duration::from_secs(90));
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"agent_timeout_secs\":90"), "{raw}");
        drop(journal);

        for seconds in [9_007_199_254_740_993u64, u64::MAX] {
            let path = temp.join(format!("journal-{seconds}.jsonl"));
            let mut meta = meta_for(&temp);
            meta.agent_timeout = Duration::from_secs(seconds);
            let journal = Journal::create(&path, meta).unwrap();
            let loaded = Journal::load(&path).unwrap();
            assert_eq!(loaded.meta().agent_timeout, Duration::from_secs(seconds));
            drop(journal);
        }
    }

    #[test]
    fn loads_old_journal_without_agent_timeout_field_as_default() {
        let temp = temp_dir("timeout-old-meta");
        let path = temp.join(JOURNAL_FILE);
        let meta = meta_for(&temp);
        let line = meta_json(&meta).replace(",\"agent_timeout_secs\":1800", "");
        assert!(!line.contains("agent_timeout_secs"), "{line}");
        fs::write(&path, format!("{line}\n")).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().agent_timeout, DEFAULT_AGENT_TIMEOUT);
        assert_eq!(loaded.meta().agent_timeout.as_secs(), 1800);
    }

    #[test]
    fn meta_null_timeout_uses_default_and_rejects_malformed() {
        let temp = temp_dir("timeout-malformed-meta");
        let path = temp.join(JOURNAL_FILE);
        let meta = meta_for(&temp);
        let base = meta_json(&meta);
        let null_line = base.replace("\"agent_timeout_secs\":1800", "\"agent_timeout_secs\":null");
        fs::write(&path, format!("{null_line}\n")).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().agent_timeout, DEFAULT_AGENT_TIMEOUT);

        for raw in ["0", "-1", "1.5", "\"1800\"", "{}", "18446744073709551616"] {
            let line = base.replace(
                "\"agent_timeout_secs\":1800",
                &format!("\"agent_timeout_secs\":{raw}"),
            );
            fs::write(&path, format!("{line}\n")).unwrap();
            let err = match Journal::load(&path) {
                Ok(_) => panic!("malformed timeout {raw} was accepted"),
                Err(err) => err,
            };
            assert!(
                err.message.contains("agent_timeout_secs"),
                "{raw}: {}",
                err.message
            );
        }
    }

    #[test]
    fn notifications_roundtrip_and_default_only_for_missing_fields() {
        let temp = temp_dir("notifications");
        let path = temp.join(JOURNAL_FILE);
        let mut meta = meta_for(&temp);
        meta.notifications = "terminal".into();
        meta.bell = false;
        drop(Journal::create(&path, meta).unwrap());
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().notifications, "terminal");
        assert!(!loaded.meta().bell);

        let raw = fs::read_to_string(&path).unwrap();
        let old = raw.replace(r#","notifications":"terminal","bell":false"#, "");
        fs::write(&path, old).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().notifications, "auto");
        assert!(loaded.meta().bell);

        for (field, valid, invalid) in [
            ("notifications", "\"terminal\"", "\"unknown\""),
            ("notifications", "\"terminal\"", "false"),
            ("bell", "false", "\"false\""),
            ("bell", "false", "null"),
        ] {
            let line = raw.replace(
                &format!("\"{field}\":{valid}"),
                &format!("\"{field}\":{invalid}"),
            );
            fs::write(&path, line).unwrap();
            let err = Journal::load(&path).err().expect("invalid field accepted");
            assert!(err.message.contains(field), "{err:?}");
        }
    }

    #[test]
    fn bash_timeout_roundtrips_and_defaults_for_old_journals() {
        let temp = temp_dir("bash-timeout");
        let path = temp.join(JOURNAL_FILE);
        let mut meta = meta_for(&temp);
        meta.bash_timeout = Duration::from_secs(9);
        let journal = Journal::create(&path, meta.clone()).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().bash_timeout, Duration::from_secs(9));
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"bash_timeout_secs\":9"), "{raw}");
        assert!(raw.contains("\"agent_timeout_secs\":1800"), "{raw}");
        drop(journal);

        let base = meta_json(&meta);
        let old = base.replace(",\"bash_timeout_secs\":9", "");
        fs::write(&path, format!("{old}\n")).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().bash_timeout, DEFAULT_BASH_TIMEOUT);

        let null_line = base.replace("\"bash_timeout_secs\":9", "\"bash_timeout_secs\":null");
        fs::write(&path, format!("{null_line}\n")).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.meta().bash_timeout, DEFAULT_BASH_TIMEOUT);

        for raw in ["0", "-1", "1.5", "\"9\"", "{}"] {
            let line = base.replace(
                "\"bash_timeout_secs\":9",
                &format!("\"bash_timeout_secs\":{raw}"),
            );
            fs::write(&path, format!("{line}\n")).unwrap();
            let err = match Journal::load(&path) {
                Ok(_) => panic!("malformed bash timeout {raw} was accepted"),
                Err(err) => err,
            };
            assert!(
                err.message.contains("bash_timeout_secs"),
                "{raw}: {}",
                err.message
            );
        }
    }

    #[test]
    fn ignores_trailing_partial_line_and_detects_changed_sources() {
        let temp = temp_dir("partial");
        let path = temp.join(JOURNAL_FILE);
        let meta = meta_for(&temp);
        let root = temp.join("workflow.dfl");
        fs::write(&root, "program").unwrap();
        let mut meta = meta;
        meta.root_fingerprint = fingerprint_bytes(b"program");
        let journal = Journal::create(&path, meta).unwrap();
        journal.record_decision("x", false).unwrap();
        drop(journal);
        let mut content = fs::read_to_string(&path).unwrap();
        content.push_str("{\"type\":\"decision\",\"value\":");
        let mut partial = content.into_bytes();
        partial.push(0xe2);
        fs::write(&path, &partial).unwrap();
        let (_, snapshot) = Journal::inspect_snapshot(&path).unwrap();
        assert_eq!(snapshot.lines().count(), 2);
        assert_eq!(fs::read(&path).unwrap(), partial);
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.decision("x"), Some(false));
        let truncated = fs::read_to_string(&path).unwrap();
        assert!(truncated.ends_with('\n'));
        assert_eq!(truncated.lines().count(), 2);
        loaded.record_decision("y", true).unwrap();
        let reloaded = Journal::load(&path).unwrap();
        assert_eq!(reloaded.decision("y"), Some(true));
        loaded.verify_sources().unwrap();
        fs::write(&root, "changed").unwrap();
        let err = loaded.verify_sources().unwrap_err();
        assert!(err.message.contains("changed since the run started"));
    }

    #[test]
    fn locates_direct_and_header_workspace_runs() {
        let temp = temp_dir("locate").canonicalize().unwrap();
        let run_id = "123-45-0";
        let run_dir = temp.join("sub/.dfl/runs").join(run_id);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join(JOURNAL_FILE), "x").unwrap();
        assert_eq!(locate_run_dir(&temp.join("sub"), run_id).unwrap(), run_dir);
        write_locator(&temp, run_id, &run_dir).unwrap();
        assert_eq!(locate_run_dir(&temp, run_id).unwrap(), run_dir);
        assert!(locate_run_dir(&temp, "../x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_lock_rejects_a_hard_link_to_the_journal_before_writing_pid() {
        let run = temp_dir("lock-hard-link");
        let path = run.join(JOURNAL_FILE);
        let journal = Journal::create(&path, meta_for(&run)).unwrap();
        let before = fs::read(&path).unwrap();
        fs::hard_link(&path, run.join(".lock")).unwrap();

        let result = journal.lock_run();
        assert_eq!(fs::read(&path).unwrap(), before);
        let err = result.unwrap_err();
        assert!(err.message.contains("hard-linked run lock"), "{err}");
        fs::remove_dir_all(run).unwrap();
    }

    #[test]
    fn acquires_exclusive_run_lock_and_releases_on_drop() {
        let temp = temp_dir("lock");
        let first = RunLock::acquire(&temp, "run-1").unwrap();
        let err = RunLock::acquire(&temp, "run-1").unwrap_err();
        assert!(err.message.contains("still active"), "{}", err.message);
        drop(first);
        // Another test may fork while the lock file is open; the child keeps
        // the inherited flock until it execs, then the lock becomes free.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let second = loop {
            match RunLock::acquire(&temp, "run-1") {
                Ok(lock) => break lock,
                Err(err)
                    if err.message.contains("still active")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(err) => panic!("{err}"),
            }
        };
        drop(second);
    }
}
