//! File snapshots live in a private Git store, separate from both the user's
//! index and the repository that agents can edit, commit to, or reset.
use crate::error::{Error, Result};
use crate::interp::{checked_path, MissingPath};
use crate::journal::{Journal, JOURNAL_FILE};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

mod git;
mod guard;
mod publish;
#[cfg(test)]
mod tests;
use git::*;
pub use publish::{apply, discard, publication_status, recover_publication};

fn error(message: impl std::fmt::Display) -> Error {
    Error::runtime(format!("run snapshot: {message}"), None)
}

fn directory(path: &Path) -> Result<()> {
    if !path.is_dir() || fs::canonicalize(path).map_err(error)? != path {
        return Err(error(format!(
            "missing or unsafe directory '{}'",
            path.display()
        )));
    }
    Ok(())
}

fn original(run: &Path) -> Result<&Path> {
    directory(run)?;
    let root = run
        .ancestors()
        .nth(3)
        .ok_or_else(|| error("invalid run path"))?;
    if run.parent() != Some(root.join(".dfl/runs").as_path()) {
        return Err(error("invalid run directory"));
    }
    Ok(root)
}

/// The caller supplies the canonical run directory. Only direct runs may
/// follow links within the program workspace, which can be narrower than the base.
pub fn matches_run_dir(journal: &Journal, run: &Path) -> bool {
    let meta = journal.meta();
    let expected = meta.program_workspace.join(".dfl/runs").join(&meta.run_id);
    if journal.isolated() {
        return expected == run;
    }
    // A link may leave the workspace and point back to the same run.
    checked_path(
        &meta.program_workspace,
        &expected,
        &meta.program_workspace,
        MissingPath::Reject,
        "program workspace",
        |message| error(format!("run directory {message}")),
    )
    .is_ok_and(|dir| dir == run)
}

// Changes can receive the lexical path, whereas CLI lookup returns the
// physical path. Use the latter for all access to the private Git store.
fn direct_run(run: &Path) -> Result<(PathBuf, PathBuf)> {
    if !exists(&run.join(JOURNAL_FILE)) {
        // Standalone snapshots have no saved owner and require the strict layout.
        return Ok((run.to_owned(), original(run)?.to_owned()));
    }
    let dir = run.canonicalize().map_err(error)?;
    let (journal, _) = Journal::inspect_snapshot(&dir.join(JOURNAL_FILE))?;
    let meta = journal.meta();
    let expected = meta.program_workspace.join(".dfl/runs").join(&meta.run_id);
    // The physical parent is excluded from Git listings. It must be the
    // runs directory, not the workspace itself or a redirected ID's parent.
    if journal.isolated()
        || (run != dir && run != expected)
        || expected.is_symlink()
        || dir.parent() == Some(meta.program_workspace.as_path())
        || dir.file_name().and_then(|id| id.to_str()) != Some(meta.run_id.as_str())
        || !matches_run_dir(&journal, &dir)
    {
        return Err(error("workspace does not own this run"));
    }
    Ok((dir, meta.program_workspace.clone()))
}

fn identity(path: &Path) -> Result<String> {
    directory(path)?;
    let meta = fs::metadata(path).map_err(error)?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

fn exists(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(error)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(error)
}

pub fn isolated(run: &Path) -> bool {
    exists(&run.join("isolated"))
        || exists(&run.join("isolating"))
        || exists(&run.join("workspace"))
        || File::open(run.join("journal.jsonl"))
            .ok()
            .and_then(|file| {
                let line = io::BufReader::new(file).lines().next()?.ok()?;
                crate::json::parse_json_line(&line)?
                    .get("isolate")?
                    .as_bool()
            })
            .unwrap_or(false)
}

fn baseline(run: &Path) -> Result<String> {
    let path = run.join("baseline");
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(error("Git baseline unavailable for this run"));
    }
    let id = fs::read_to_string(path).map_err(error)?;
    check_id(&id)?;
    Ok(id)
}

pub fn workspace(run: &Path) -> Result<PathBuf> {
    if !isolated(run) {
        return direct_run(run).map(|(_, work)| work);
    }
    let work = isolated_workspace(run)?;
    check_checkout(&work, true)?;
    Ok(work)
}

// Validate private Git paths between steps without spawning Git.
pub(crate) fn check_step_dirs(run: &Path, cwd: &Path) -> Result<()> {
    let work = isolated_workspace(run)?;
    if cwd != work {
        if !cwd.starts_with(&work) {
            return Err(error("working directory outside isolated workspace"));
        }
        directory(cwd)?;
    }
    directory(&run.join("artifacts"))
}

fn isolated_workspace(run: &Path) -> Result<PathBuf> {
    let root = original(run)?;
    if exists(&run.join("discarded")) {
        return Err(error("isolated workspace was discarded"));
    }
    let work = run.join("workspace");
    if marker(run)?.lines().next()
        != Some(&format!(
            "{} {} {}",
            identity(root)?,
            identity(&work)?,
            baseline(run)?
        ))
    {
        return Err(error("missing or mismatched isolated workspace metadata"));
    }
    private_git(&work.join(".git"))?;
    private_git(&store(run))?;
    Ok(work)
}

fn marker(run: &Path) -> Result<String> {
    let path = run.join("isolated");
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(error("missing or mismatched isolated workspace metadata"));
    }
    fs::read_to_string(path).map_err(error)
}

pub(crate) fn saved_branch(run: &Path) -> Option<String> {
    use std::io::Read;
    const LIMIT: u64 = 64 * 1024;
    let path = run.join("isolated");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut text = String::new();
    let size = File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    if size as u64 > LIMIT {
        return None;
    }
    guard::saved_branch(text.split_once('\n')?.1)
}

fn initial_guard(run: &Path) -> Result<String> {
    let marker = marker(run)?;
    match marker.split_once('\n') {
        Some((_, initial)) => Ok(initial.into()),
        // Pre-guard runs have only the original identity line.
        None => guard::initial(original(run)?),
    }
}

pub fn ensure_pending(run: &Path) -> Result<()> {
    if isolated(run) {
        workspace(run)?;
        if publication_status(run) != "pending" || exists(&run.join("apply.pending")) {
            return Err(error(
                "isolated changes were already applied or publication is unfinished",
            ));
        }
        entries(run, &baseline(run)?)?;
    }
    Ok(())
}

pub fn start(run: &Path, original: &Path, isolate: bool) -> Result<()> {
    let capture = || {
        if isolate {
            if self::original(run)? != original {
                return Err(error("workspace does not own this run"));
            }
            create(&run.join("isolating"), b"")?;
        } else {
            let (dir, owner) = direct_run(run)?;
            if dir != run || owner != original {
                return Err(error("workspace does not own this run"));
            }
        }
        let top = check_checkout(original, false)?;
        let initial = isolate.then(|| guard::initial(original)).transpose()?;
        let configured = excludes(original, None)?;
        let names = names(
            run,
            original,
            isolate,
            BTreeSet::new(),
            false,
            configured.as_deref(),
        )?;
        init(&store(run), true)?;
        let (base, deleted) = save_with_deleted(run, original, names, None)?;
        create(&run.join("baseline"), base.as_bytes())?;
        if let Some(initial) = initial {
            save_excludes(run, &top, original, &base, &deleted, configured.as_deref())?;
            checkout(run, &base, &initial)?;
        }
        Ok(())
    };
    if isolate {
        capture()?;
        fs::remove_file(run.join("isolating")).map_err(error)
    } else {
        let _ = capture();
        Ok(())
    }
}

fn checkout(run: &Path, tree: &str, initial: &str) -> Result<()> {
    let work = run.join("workspace");
    init(&work, false)?;
    seed(run, &work, tree)?;
    restore(run, &work, tree)?;
    create(
        &run.join("isolated"),
        format!(
            "{} {} {}\n{initial}",
            identity(original(run)?)?,
            identity(&work)?,
            baseline(run)?
        )
        .as_bytes(),
    )
}

fn live(run: &Path, retain: bool) -> Result<String> {
    capture(run, &workspace(run)?, retain, None)
}

fn capture(run: &Path, work: &Path, directories: bool, scratch: Option<&Path>) -> Result<String> {
    // Filter older baselines and current Git paths together: either can
    // contain nested run data, including paths behind a .dfl symlink.
    let baseline_paths = entries(run, &baseline(run)?)?
        .into_keys()
        .filter(|name| !is_run_path(name))
        .collect();
    let private = isolated(run);
    let configured = excludes(work, private.then_some(run))?;
    let paths = names(
        run,
        work,
        directories,
        baseline_paths,
        private,
        configured.as_deref(),
    )?;
    save(run, work, paths, scratch)
}

/// Compare current working files to the launch snapshot, never to a moving HEAD.
pub fn diff(run: &Path) -> Result<String> {
    compare(run, &[], |_, _, patch| {
        Ok(String::from_utf8_lossy(patch).into_owned())
    })
}

#[derive(Debug)]
pub struct DiffSnapshot {
    root: PathBuf,
    pub before: PathBuf,
    pub after: PathBuf,
}

impl Drop for DiffSnapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn external_diff(run: &Path) -> Result<DiffSnapshot> {
    compare(run, &["--raw", "--no-abbrev", "-z"], |run, scratch, raw| {
        let root = temporary(&fs::canonicalize(std::env::temp_dir()).map_err(error)?);
        private_dir(&root)?;
        let snapshot = DiffSnapshot {
            before: root.join("before"),
            after: root.join("after"),
            root,
        };
        private_dir(&snapshot.before)?;
        private_dir(&snapshot.after)?;
        if !raw.is_empty() {
            export_changes(run, scratch, raw, &snapshot)?;
        }
        Ok(snapshot)
    })
}

fn compare<T>(
    run: &Path,
    format: &[&str],
    render: impl FnOnce(&Path, &Path, &[u8]) -> Result<T>,
) -> Result<T> {
    let (dir, work) = if isolated(run) {
        (run.to_owned(), workspace(run)?)
    } else {
        direct_run(run)?
    };
    let run = dir.as_path();
    let base = baseline(run)?;
    check_id(&base)?;
    let scratch = temporary(run);
    private_dir(&scratch)?;
    let result = capture(run, &work, false, Some(&scratch)).and_then(|current| {
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &base,
            &current,
            "--",
        ];
        args.extend(RUN_EXCLUDES);
        // Legacy snapshots can still contain files behind nested .dfl links.
        let mut list = args.clone();
        list.splice(1..1, ["--name-only", "-z"]);
        let raw = objects(run, Some(&scratch), &list, &[])?;
        if raw.is_empty() {
            return render(run, &scratch, &[]);
        }
        let names = std::str::from_utf8(&raw)
            .map_err(error)?
            .split_terminator('\0');
        let exclusions: Vec<String> = run_aliases(&work, names)
            .into_iter()
            .map(|dir| format!(":(exclude,literal){}", dir.display()))
            .collect();
        args.extend(exclusions.iter().map(String::as_str));
        args.splice(1..1, format.iter().copied());
        let data = objects(run, Some(&scratch), &args, &[])?;
        render(run, &scratch, &data)
    });
    let _ = fs::remove_dir_all(scratch);
    result
}
