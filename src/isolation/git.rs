use super::*;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

pub(super) fn store(run: &Path) -> PathBuf {
    run.join("snapshots.git")
}

pub(super) fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // Never inherit a caller's alternate object database, index or config.
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_AUTHOR_NAME", "DFL")
        .env("GIT_COMMITTER_NAME", "DFL")
        .env("GIT_AUTHOR_EMAIL", "dfl@localhost")
        .env("GIT_COMMITTER_EMAIL", "dfl@localhost")
        .args([
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "commit.gpgSign=false",
        ]);
    cmd
}

pub(super) fn execute(cmd: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    execute_with_status(cmd, input, false)
}

fn execute_with_status(cmd: &mut Command, input: &[u8], allow_no_match: bool) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| error(format!("cannot run Git: {e}")))?;
    let mut stdin = child.stdin.take().unwrap();
    let (out, written) = std::thread::scope(|s| {
        let write = s.spawn(move || stdin.write_all(input));
        (child.wait_with_output(), write.join().unwrap())
    });
    let out = out.map_err(error)?;
    if !(out.status.success() || allow_no_match && out.status.code() == Some(1)) {
        return Err(error(format!(
            "Git failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    written.map_err(error)?;
    Ok(out.stdout)
}

pub(super) fn repo(run: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    objects(run, None, args, input)
}

pub(super) fn objects(
    run: &Path,
    scratch: Option<&Path>,
    args: &[&str],
    input: &[u8],
) -> Result<Vec<u8>> {
    let db = store(run);
    private_git(&db)?;
    let mut cmd = git(&db);
    if let Some(dir) = scratch {
        // Git freshens existing loose objects even in an alternate store
        // when writing. Only the read-only diff may see retained objects.
        cmd.env("GIT_OBJECT_DIRECTORY", dir);
        if args.contains(&"diff") {
            cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "objects");
        }
    }
    execute(cmd.arg("--git-dir=.").args(args), input)
}

pub(super) fn check_id(id: &str) -> Result<()> {
    if id.len() != 40 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error("invalid snapshot object id"));
    }
    Ok(())
}

pub(super) fn id(bytes: Vec<u8>) -> Result<String> {
    let val = String::from_utf8(bytes).map_err(error)?.trim().to_owned();
    check_id(&val)?;
    Ok(val)
}

pub(super) fn private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(dir).map_err(error)
}

pub(super) fn init(dir: &Path, bare: bool) -> Result<()> {
    private_dir(dir)?;
    let mut cmd = git(dir);
    cmd.args(["init", "-q", "--template=", "--object-format=sha1"]);
    if bare {
        cmd.arg("--bare");
    }
    execute(&mut cmd, &[])?;
    Ok(())
}

pub(super) fn seed(run: &Path, work: &Path, tree: &str) -> Result<()> {
    // Only the selected tree enters the agent's repository. No alternates,
    // remotes, hooks, user configuration or hard links to the original.
    check_id(tree)?;
    let db = store(run);
    private_git(&db)?;
    // Stream directly into a pack. Avoid assembling the whole workspace in
    // memory, or asking Git to find deltas between unrelated large files.
    let mut pack = git(&db)
        .args([
            "--git-dir=.",
            "pack-objects",
            "--window=0",
            "--stdout",
            "--revs",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let result = (|| {
        writeln!(pack.stdin.take().unwrap(), "{tree}").map_err(error)?;
        let output = git(work)
            .args(["index-pack", "--stdin"])
            .stdin(pack.stdout.take().unwrap())
            .output()
            .map_err(error)?;
        if !output.status.success() {
            return Err(error(format!(
                "cannot import snapshot: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = pack.kill();
    }
    let status = pack.wait().map_err(error)?;
    result?;
    if !status.success() {
        return Err(error("cannot pack snapshot"));
    }
    let commit = id(execute(
        git(work).args(["commit-tree", tree, "-m", "DFL workspace snapshot"]),
        &[],
    )?)?;
    execute(git(work).args(["update-ref", "HEAD", &commit]), &[])?;
    execute(git(work).args(["read-tree", tree]), &[])?;
    if !exists(&db.join("dfl-prefix")) {
        // For the agent's Git commands only. Snapshots use the saved rules.
        copy_rule(&db.join("info/exclude"), &work.join(".git/info/exclude"))?;
    }
    Ok(())
}

pub(super) fn check_path(name: &str) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    if lower
        .split('/')
        .any(|p| matches!(p, "" | "." | ".." | ".git" | "git~1"))
        || Path::new(&lower).starts_with(".dfl/runs")
    {
        return Err(error(format!("unsafe snapshot path {name:?}")));
    }
    Ok(())
}

pub(super) fn check_checkout(root: &Path, isolated: bool) -> Result<PathBuf> {
    let raw = execute(
        git(root).args(["rev-parse", "--is-inside-work-tree", "--show-toplevel"]),
        &[],
    )?;
    let top = raw
        .strip_prefix(b"true\n")
        .and_then(|v| v.strip_suffix(b"\n"))
        .ok_or_else(|| error("isolation requires a Git working tree"))?;
    let top = Path::new(std::ffi::OsStr::from_bytes(top));
    if !root.starts_with(top) || (isolated && top != root) {
        return Err(error("missing or redirected Git working tree"));
    }
    Ok(top.to_owned())
}

// Even if the workspace's Git directory goes missing, Git must never
// discover the original checkout by walking up through .dfl/runs.
pub(super) fn private_git(db: &Path) -> Result<()> {
    for path in [db.to_owned(), db.join("objects"), db.join("refs")] {
        directory(&path)?;
    }
    let info = db.join("info");
    if exists(&info) {
        directory(&info)?;
    }
    for field in ["config", "HEAD"] {
        if !fs::symlink_metadata(db.join(field)).is_ok_and(|m| m.is_file()) {
            return Err(error(format!("missing or unsafe private Git {field}")));
        }
    }
    if exists(&db.join("commondir")) || exists(&db.join("objects/info/alternates")) {
        return Err(error("redirected private Git repository"));
    }
    Ok(())
}

// Transfer only Git's normalized boolean, never the source config file.
fn copy_ignore_case(source: &Path, run: &Path) -> Result<()> {
    let raw = execute(
        git(source).args([
            "config",
            "--bool",
            "--default",
            "false",
            "--get",
            "core.ignoreCase",
        ]),
        &[],
    )?;
    let value = match raw.as_slice() {
        b"true\n" => "true",
        b"false\n" => "false",
        _ => return Err(error("invalid Git core.ignoreCase value")),
    };
    repo(run, &["config", "core.ignoreCase", value], &[])?;
    Ok(())
}

// Do not follow symlinks in the workspace (.gitignore) or private store.
fn copy_rule(from: &Path, to: &Path) -> Result<()> {
    match fs::symlink_metadata(from) {
        Ok(meta) if meta.is_file() => {
            fs::create_dir_all(to.parent().unwrap()).map_err(error)?;
            create(to, &fs::read(from).map_err(error)?)
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(error(e)),
    }
}

// Git follows links for info/exclude and core.excludesFile. Resolve them
// only at launch and retain regular file contents, never the link itself.
fn copy_source_rule(from: &Path, to: &Path) -> Result<()> {
    match from.canonicalize() {
        Ok(path) => copy_rule(&path, to),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(error(e)),
    }
}

// An ignored .gitignore still controls other untracked paths. Only look in
// baseline directories, never inside excluded subtrees or nested run data.
fn copy_ignored_rules(run: &Path, source: &Path, tree: &str) -> Result<()> {
    let files = tree_entries(run, tree, true)?;
    let dirs = files.iter().filter(|(_, entry)| entry.mode == "040000");
    let saved = store(run).join("dfl-rules");
    for dir in std::iter::once("").chain(dirs.map(|(name, _)| name.as_str())) {
        let rule = if dir.is_empty() {
            ".gitignore".to_owned()
        } else {
            format!("{dir}/.gitignore")
        };
        if !files.contains_key(&rule) {
            parents(source, &rule)?;
            copy_rule(&source.join(&rule), &saved.join(&rule))?;
        }
    }
    Ok(())
}

// Git reads an absent .gitignore from the index only for skip-worktree
// entries. A normal working-tree deletion must not revive the staged rules.
fn save_sparse_rule(root: &Path, name: &Path, to: &Path) -> Result<()> {
    let raw = execute(
        git(root)
            .args([
                "--literal-pathspecs",
                "ls-files",
                "-t",
                "--stage",
                "-z",
                "--",
            ])
            .arg(name),
        &[],
    )?;
    if raw.starts_with(b"S 100") {
        let hash = raw
            .split(|&b| b == b' ')
            .nth(2)
            .ok_or_else(|| error("invalid Git ignore entry"))?;
        let bytes = execute(
            git(root)
                .args(["cat-file", "blob"])
                .arg(OsStr::from_bytes(hash)),
            &[],
        )?;
        fs::create_dir_all(to.parent().unwrap()).map_err(error)?;
        create(to, &bytes)?;
    }
    Ok(())
}

fn deleted_paths(run: &Path) -> Result<String> {
    let path = store(run).join("dfl-deleted");
    if !exists(&path) {
        return Ok(String::new());
    }
    if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        return Err(error("unsafe Git deleted paths"));
    }
    let paths = fs::read_to_string(path).map_err(error)?;
    for name in paths.split_terminator('\0') {
        check_path(name)?;
    }
    Ok(paths)
}

fn default_excludes() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("git/ignore"))
}

pub(super) fn save_excludes(
    run: &Path,
    top: &Path,
    root: &Path,
    tree: &str,
    deleted: &str,
    configured: Option<&Path>,
) -> Result<()> {
    // Linked worktrees share info/exclude with the main checkout.
    let raw = execute(
        git(top).args(["rev-parse", "--git-path", "info/exclude"]),
        &[],
    )?;
    let path = raw
        .strip_suffix(b"\n")
        .ok_or_else(|| error("invalid Git exclude path"))?;
    let db = store(run);
    // Tracked paths missing at launch have no entry in the baseline tree.
    if !deleted.is_empty() {
        create(&db.join("dfl-deleted"), deleted.as_bytes())?;
    }
    copy_ignore_case(top, run)?;
    copy_source_rule(
        &top.join(std::ffi::OsStr::from_bytes(path)),
        &db.join("info/exclude"),
    )?;
    let saved = db.join("dfl-excludes");
    if let Some(path) = configured.map(Path::to_owned).or_else(default_excludes) {
        copy_source_rule(&top.join(path), &saved)?;
    }
    // Freeze absence too: neither later Git config nor a newly created
    // default ignore file should change the launch rules.
    if !exists(&saved) {
        create(&saved, b"")?;
    }
    copy_ignored_rules(run, root, tree)?;
    for name in deleted.split_terminator('\0') {
        if Path::new(name).ends_with(".gitignore") {
            save_sparse_rule(root, Path::new(name), &db.join("dfl-rules").join(name))?;
        }
    }
    let prefix = root.strip_prefix(top).map_err(error)?;
    let mut dir = top.to_owned();
    for (i, part) in prefix.iter().enumerate() {
        let rule = dir.join(".gitignore");
        let target = db.join(format!("dfl-ignore-{i}"));
        if exists(&rule) {
            copy_rule(&rule, &target)?;
        } else {
            save_sparse_rule(top, rule.strip_prefix(top).map_err(error)?, &target)?;
        }
        dir.push(part);
    }
    // Global patterns can be anchored even without local rule files.
    if root != top {
        create(&db.join("dfl-prefix"), prefix.as_os_str().as_bytes())?;
    }
    Ok(())
}

fn nested_prefix(run: &Path) -> Result<Option<PathBuf>> {
    let file = store(run).join("dfl-prefix");
    if !exists(&file) {
        return Ok(None);
    }
    if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
        return Err(error("unsafe Git workspace prefix"));
    }
    let raw = fs::read(file).map_err(error)?;
    let prefix = Path::new(std::ffi::OsStr::from_bytes(&raw));
    if raw.is_empty() || prefix.is_absolute() || !original(run)?.ends_with(prefix) {
        return Err(error("invalid Git workspace prefix"));
    }
    Ok(Some(prefix.to_owned()))
}

pub(super) fn excludes(root: &Path, run: Option<&Path>) -> Result<Option<PathBuf>> {
    if let Some(run) = run {
        let saved = store(run).join("dfl-excludes");
        if exists(&saved) {
            if !fs::symlink_metadata(&saved).is_ok_and(|meta| meta.is_file()) {
                return Err(error("unsafe Git excludes file"));
            }
            return Ok(Some(saved));
        }
    }
    // Read only the effective path, never hooks, filters or fsmonitor settings.
    let mut config = git(root);
    for key in [
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
    ] {
        config.env_remove(key);
        if let Some(value) = std::env::var_os(key) {
            config.env(key, value);
        }
    }
    let out = config
        .args(["config", "-z", "--path", "--get", "core.excludesFile"])
        .output()
        .map_err(error)?;
    if out.status.success() {
        let path = out
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(|| error("invalid Git excludes path"))?;
        Ok(Some(PathBuf::from(std::ffi::OsStr::from_bytes(path))))
    } else if out.status.code() == Some(1) {
        Ok(None)
    } else {
        Err(error("cannot determine Git excludes path"))
    }
}

// Keep workspace exclusions separate from validation of artifacts and stored trees.
pub(super) const RUN_EXCLUDES: [&str; 2] = [
    ":(exclude,icase,glob)**/.dfl/runs",
    ":(exclude,icase,glob)**/.dfl/runs/**",
];

pub(super) fn is_run_path(name: &str) -> bool {
    run_path_bytes(name.as_bytes())
}

fn run_path_bytes(name: &[u8]) -> bool {
    let parts = name.split(|&b| b == b'/');
    parts.clone().zip(parts.skip(1)).any(|(parent, child)| {
        parent.eq_ignore_ascii_case(b".dfl") && child.eq_ignore_ascii_case(b"runs")
    })
}

// Git lists sub/state/runs by its physical path when sub/.dfl links to
// state. Check each potential runs directory once, including when Git ignores
// the link. Supported relative links cannot leave their parent directory.
pub(super) fn run_aliases<'a>(
    root: &Path,
    names: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<PathBuf> {
    let mut candidates = BTreeSet::new();
    for name in names {
        for dir in Path::new(name).ancestors() {
            if dir
                .file_name()
                .is_some_and(|part| part.eq_ignore_ascii_case("runs"))
            {
                candidates.insert(dir);
            }
        }
    }
    candidates.retain(|name| {
        let parent = name.parent().unwrap();
        let target = root.join(parent);
        parent.ancestors().any(|ancestor| {
            let link = root.join(ancestor).join(".dfl");
            link.is_symlink() && link.canonicalize().is_ok_and(|path| path == target)
        })
    });
    candidates.into_iter().map(Path::to_owned).collect()
}

// Let Git interpret anchored patterns, wildcards and negations at their
// original depths. check-ignore needs only the rule files, not file contents.
fn filter_ignored(
    run: &Path,
    root: &Path,
    prefix: &Path,
    option: Option<&std::ffi::OsStr>,
    candidates: &mut BTreeMap<Vec<u8>, bool>,
) -> Result<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    let view = temporary(run);
    private_dir(&view)?;
    let result = (|| {
        let db = store(run);
        let mut work = view.clone();
        for (i, part) in prefix.iter().enumerate() {
            copy_rule(
                &db.join(format!("dfl-ignore-{i}")),
                &work.join(".gitignore"),
            )?;
            work.push(part);
            private_dir(&work)?;
        }
        // Use repository-relative paths, with ./ to protect leading colons
        // from being interpreted as Git pathspec magic.
        let mut base = b"./".to_vec();
        if !prefix.as_os_str().is_empty() {
            base.extend_from_slice(prefix.as_os_str().as_bytes());
            base.push(b'/');
        }
        let saved = db.join("dfl-rules");
        let has_saved = exists(&saved);
        if has_saved {
            directory(&saved)?;
        }
        let mut dirs = BTreeSet::new();
        let mut failed_rules = BTreeMap::new();
        let mut input = Vec::new();
        for name in candidates.keys() {
            // Keep joins inside the rule view. Snapshot-specific name checks
            // apply only after Git has removed ignored files and directories.
            let relative = name.strip_suffix(b"/").unwrap_or(name);
            if relative
                .split(|&b| b == b'/')
                .any(|p| matches!(p, b"" | b"." | b".."))
            {
                return Err(error(format!("unsafe snapshot path {name:?}")));
            }
            let path = Path::new(OsStr::from_bytes(name));
            let dir = if name.ends_with(b"/") {
                fs::create_dir_all(work.join(path)).map_err(error)?;
                path
            } else {
                path.parent().unwrap()
            };
            for parent in dir.ancestors() {
                if !dirs.insert(parent) {
                    break;
                }
                let rule = parent.join(".gitignore");
                let current = root.join(&rule);
                if has_saved && !exists(&current) {
                    if blocked_by_file(&saved, &rule)? {
                        continue;
                    }
                    copy_rule(&saved.join(&rule), &work.join(rule))?;
                } else if let Err(err) = copy_rule(&current, &work.join(rule)) {
                    // Git never consults rules below an excluded directory.
                    // Check the directory itself, not the rule file, which
                    // may be ignored even when its rules are needed.
                    let mut dir = parent.as_os_str().as_bytes().to_vec();
                    if !dir.is_empty() {
                        dir.push(b'/');
                    } else if prefix.as_os_str().is_empty() {
                        return Err(err);
                    }
                    input.extend_from_slice(&base);
                    input.extend_from_slice(&dir);
                    input.push(0);
                    failed_rules.insert(dir, err);
                }
            }
            input.extend_from_slice(&base);
            input.extend_from_slice(name);
            input.push(0);
        }
        let mut cmd = git(&view);
        cmd.env("GIT_DIR", db).env("GIT_WORK_TREE", &view);
        if let Some(value) = option {
            cmd.arg("-c").arg(value);
        }
        // Exit status 1 means no path matched, not a Git failure.
        let raw = execute_with_status(
            cmd.args(["check-ignore", "--no-index", "--verbose", "--stdin", "-z"]),
            &input,
            true,
        )?;
        // Each record is source, line number, pattern and the original path
        // bytes. A matching negation keeps the path.
        let mut fields = raw.split(|&byte| byte == 0);
        while let Some(pattern) = fields.nth(2) {
            let name = fields
                .next()
                .ok_or_else(|| error("invalid Git ignore record"))?;
            if !pattern.starts_with(b"!") {
                let relative = name
                    .strip_prefix(base.as_slice())
                    .ok_or_else(|| error("unexpected Git ignore path"))?;
                candidates.remove(relative);
                failed_rules.remove(relative);
            }
        }
        if let Some(err) = failed_rules.into_values().next() {
            return Err(err);
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(view);
    result
}

pub(super) fn names(
    run: &Path,
    root: &Path,
    directories: bool,
    mut files: BTreeSet<String>,
    private: bool,
    configured: Option<&Path>,
) -> Result<BTreeSet<String>> {
    // Exclude the verified physical runs directory before Git lists the
    // private store, even when it appears as state/runs rather than .dfl/runs.
    let linked_runs = run
        .parent()
        .and_then(|path| path.strip_prefix(root).ok())
        .filter(|path| !path.as_os_str().is_empty() && *path != Path::new(".dfl/runs"));
    let run = private.then_some(run);
    let option = configured.map(|path| {
        let mut value = std::ffi::OsString::from("core.excludesFile=");
        value.push(path);
        value
    });
    let omitted_rules = run.is_some_and(|run| exists(&store(run).join("dfl-rules")));
    let view = match run {
        Some(run) => nested_prefix(run)?
            .or_else(|| omitted_rules.then(PathBuf::new))
            .map(|prefix| (run, prefix)),
        None => None,
    };
    let list = |flags: &[&str], pattern: &str| {
        let mut cmd = git(root);
        if let Some(value) = &option {
            cmd.arg("-c").arg(value);
        }
        if let Some(run) = run {
            // Use the same saved case setting as check-ignore, but keep
            // the agent's current index and edits to .gitignore.
            cmd.env("GIT_DIR", store(run))
                .env("GIT_WORK_TREE", root)
                .env("GIT_INDEX_FILE", root.join(".git/index"));
        }
        cmd.args(["ls-files", "--others", "-z"]);
        if view.is_none() {
            cmd.arg("--exclude-standard");
        } else if !omitted_rules {
            // A saved descendant .gitignore can negate a visible parent
            // rule. In that case defer all filtering to the complete view.
            cmd.arg("--exclude-per-directory=.gitignore");
        }
        cmd.args(flags).args(["--", pattern]).args(RUN_EXCLUDES);
        if let Some(path) = linked_runs {
            let mut exclude = std::ffi::OsString::from(":(exclude,literal)");
            exclude.push(path);
            cmd.arg(exclude);
        }
        execute(&mut cmd, &[])
    };
    // Only --directory may supply a trailing slash. Keep file records
    // (including embedded repositories) subject to the full path check.
    let mut untracked = BTreeMap::new();
    let flags: &[&str] = if view.is_some() {
        &["--cached", "-t"]
    } else {
        &["--cached"]
    };
    let raw = list(flags, ".")?;
    for record in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        // Only '?' records from ls-files -t are subject to ignore rules.
        let (other, name) = if view.is_some() {
            let [tag, b' ', name @ ..] = record else {
                return Err(error("invalid Git file record"));
            };
            (*tag == b'?', name)
        } else {
            (false, record)
        };
        if !run_path_bytes(name) {
            if other {
                untracked.insert(name.to_vec(), false);
            } else {
                let name = std::str::from_utf8(name).map_err(error)?;
                check_path(name)?;
                files.insert(name.to_owned());
            }
        }
    }
    if directories {
        // --directory collapses each untracked subtree to its outermost
        // directory. Advance the minimum match depth to see inside it.
        for depth in 1.. {
            let pattern = format!(":(glob){}**", "*/".repeat(depth));
            let raw = list(&["--directory"], &pattern)?;
            let mut deeper = false;
            for name in raw.split(|&b| b == 0) {
                if let Some(dir) = name.strip_suffix(b"/") {
                    if run_path_bytes(dir) {
                        continue;
                    }
                    if dir.split(|&b| b == b'/').count() >= depth {
                        deeper = true;
                    }
                    untracked.entry(name.to_owned()).or_insert(true);
                }
            }
            if !deeper {
                break;
            }
        }
    }
    if let Some((run, prefix)) = view {
        filter_ignored(run, root, &prefix, option.as_deref(), &mut untracked)?;
    }
    for (name, directory) in untracked {
        let name = String::from_utf8(name).map_err(error)?;
        check_path(if directory {
            name.strip_suffix('/').unwrap()
        } else {
            &name
        })?;
        files.insert(name);
    }
    if let Some(run) = run {
        for name in deleted_paths(run)?.split_terminator('\0') {
            if is_run_path(name) || files.contains(name) {
                continue;
            }
            // A regular file in place of a directory leaves its former
            // children absent. The file itself follows normal ignore rules.
            if blocked_by_file(root, name)? {
                continue;
            }
            // A new directory at the old path is not a restored file.
            match fs::symlink_metadata(root.join(name)) {
                Ok(meta) if meta.is_dir() => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(error(e)),
                Ok(_) => files.insert(name.to_owned()),
            };
        }
    }
    let aliases = run_aliases(root, files.iter().map(String::as_str));
    files.retain(|name| !aliases.iter().any(|dir| Path::new(name).starts_with(dir)));
    Ok(files)
}

// A deleted directory may now be a symlink. Never follow it while looking
// for a formerly tracked child, and never write through one during apply.
pub(super) fn parents(root: &Path, name: &str) -> Result<()> {
    if blocked_by_file(root, name)? {
        return Err(error(format!("unsafe parent of {name:?}")));
    }
    Ok(())
}

fn blocked_by_file(root: &Path, name: impl AsRef<Path>) -> Result<bool> {
    let mut path = root.to_owned();
    let name = name.as_ref();
    for part in name.parent().unwrap().iter() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !exists(&path.join(".git")) => (),
            Ok(m) if m.is_file() => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            _ => return Err(error(format!("unsafe parent of {name:?}"))),
        }
    }
    Ok(false)
}

pub(super) fn mode(meta: &fs::Metadata) -> &'static str {
    if meta.mode() & 0o100 != 0 {
        "100755"
    } else {
        "100644"
    }
}

static NEXT: AtomicU64 = AtomicU64::new(0);
pub(super) fn temporary(run: &Path) -> PathBuf {
    run.join(format!(
        ".snapshot-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn check_target(name: &str, target: &Path) -> Result<()> {
    if target.is_absolute()
        || target
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(error(format!("unsafe symlink target for {name:?}")));
    }
    Ok(())
}

// A Git index cannot represent an empty directory. Build real trees
// bottom-up instead, batching all directories of a depth in one command.
#[derive(Default)]
pub(super) struct Trees(BTreeMap<usize, BTreeMap<String, String>>);

impl Trees {
    fn directory(&mut self, dir: &str) -> &mut String {
        self.0
            .entry(Path::new(dir).components().count())
            .or_default()
            .entry(dir.into())
            .or_default()
    }

    pub(super) fn insert(&mut self, path: &str, mode: &str, kind: &str, hash: &str) {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        self.directory(parent)
            .push_str(&format!("{mode} {kind} {hash}\t{name}\0"));
    }

    pub(super) fn write(mut self, run: &Path, scratch: Option<&Path>) -> Result<String> {
        self.directory("");
        while let Some((_, level)) = self.0.pop_last() {
            let mut input = String::new();
            for children in level.values() {
                input.push_str(children);
                input.push('\0');
            }
            let mut args = vec!["mktree", "--batch", "-z"];
            if scratch.is_some() {
                // Unchanged blobs stay in the retained store until diff.
                args.push("--missing");
            }
            let output = objects(run, scratch, &args, input.as_bytes())?;
            let mut hashes = std::str::from_utf8(&output).map_err(error)?.lines();
            for dir in level.keys() {
                let hash = hashes
                    .next()
                    .ok_or_else(|| error("missing directory hash"))?;
                check_id(hash)?;
                if dir.is_empty() {
                    return Ok(hash.into());
                }
                self.insert(dir, "040000", "tree", hash);
            }
        }
        Err(error("missing workspace tree"))
    }
}

pub(super) fn save(
    run: &Path,
    root: &Path,
    files: BTreeSet<String>,
    scratch: Option<&Path>,
) -> Result<String> {
    save_with_deleted(run, root, files, scratch).map(|(tree, _)| tree)
}

pub(super) fn save_with_deleted(
    run: &Path,
    root: &Path,
    files: BTreeSet<String>,
    scratch: Option<&Path>,
) -> Result<(String, String)> {
    // Plumbing, not `git add`: capture the working bytes without invoking
    // filters, interpreting attributes, or refreshing the user's index.
    let db = store(run);
    private_git(&db)?;
    // Git writes loose objects below a two-digit fanout directory, and
    // creates a lock beside each ref. Reject redirected write locations.
    for subdir in ["refs/dfl", "logs", "logs/refs", "logs/refs/dfl"] {
        let path = db.join(subdir);
        if exists(&path) {
            directory(&path)?;
        }
    }
    for entry in fs::read_dir(db.join("objects")).map_err(error)? {
        let entry = entry.map_err(error)?;
        if entry.file_type().map_err(error)?.is_symlink() {
            return Err(error("redirected private Git object directory"));
        }
    }
    let mut regular = Vec::new();
    let mut paths = String::new();
    let mut trees = Trees::default();
    let mut deleted = String::new();
    for name in files {
        if let Some(dir) = name.strip_suffix('/') {
            parents(root, dir)?;
            directory(&root.join(dir))?;
            trees.directory(dir);
            continue;
        }
        parents(root, &name)?;
        let path = root.join(&name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                deleted.push_str(&name);
                deleted.push('\0');
                // The index still lists deleted files, hiding their empty
                // parent directories from ls-files --others --directory.
                let mut ancestor = name.as_str();
                while let Some((parent, _)) = ancestor.rsplit_once('/') {
                    if root.join(parent).is_dir() {
                        trees.directory(parent);
                        break;
                    }
                    ancestor = parent;
                }
                continue;
            }
            Err(e) => return Err(error(e)),
        };
        if meta.is_symlink() {
            let target = fs::read_link(path).map_err(error)?;
            check_target(&name, &target)?;
            let hash = id(objects(
                run,
                scratch,
                &["hash-object", "-w", "--stdin"],
                target.as_os_str().as_bytes(),
            )?)?;
            trees.insert(&name, "120000", "blob", &hash);
        } else if meta.is_file() {
            let raw = path
                .to_str()
                .ok_or_else(|| error("non-UTF-8 workspace path"))?;
            paths.push_str(&format!(
                "\"{}\"\n",
                raw.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
            ));
            regular.push((mode(&meta), name));
        } else {
            return Err(error(format!("unsupported file or submodule {name:?}")));
        }
    }
    let write = ["hash-object", "-w", "--no-filters", "--stdin-paths"];
    let hash_only = ["hash-object", "--no-filters", "--stdin-paths"];
    let args: &[&str] = if scratch.is_some() {
        &hash_only
    } else {
        &write
    };
    let raw = objects(run, scratch, args, paths.as_bytes())?;
    let mut hashes = std::str::from_utf8(&raw).map_err(error)?.lines();
    let mut missing = String::new();
    let mut pending = Vec::new();
    let mut names = paths.lines();
    for (mode, name) in regular {
        let hash = hashes.next().ok_or_else(|| error("missing file hash"))?;
        check_id(hash)?;
        if scratch.is_some() {
            let path = names.next().ok_or_else(|| error("missing file path"))?;
            if !db
                .join("objects")
                .join(&hash[..2])
                .join(&hash[2..])
                .is_file()
            {
                missing.push_str(path);
                missing.push('\n');
                pending.push((mode, name));
                continue;
            }
        }
        trees.insert(&name, mode, "blob", hash);
    }
    if hashes.next().is_some() {
        return Err(error("unexpected file hash"));
    }
    if !missing.is_empty() {
        // A live file can change after the probe. Reference only the blob Git wrote.
        let raw = objects(run, scratch, &write, missing.as_bytes())?;
        let mut hashes = std::str::from_utf8(&raw).map_err(error)?.lines();
        for (mode, name) in pending {
            let hash = hashes.next().ok_or_else(|| error("missing file hash"))?;
            check_id(hash)?;
            trees.insert(&name, mode, "blob", hash);
        }
        if hashes.next().is_some() {
            return Err(error("unexpected file hash"));
        }
    }
    let tree = trees.write(run, scratch)?;
    if scratch.is_none() {
        repo(
            run,
            &["update-ref", &format!("refs/dfl/{tree}"), &tree],
            &[],
        )?;
    }
    Ok((tree, deleted))
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub mode: String,
    pub hash: String,
}

pub(super) fn entries(run: &Path, tree: &str) -> Result<BTreeMap<String, Entry>> {
    tree_entries(run, tree, false)
}

fn tree_entries(run: &Path, tree: &str, dirs: bool) -> Result<BTreeMap<String, Entry>> {
    check_id(tree)?;
    let flags = if dirs { "-rtz" } else { "-rz" };
    let raw = repo(run, &["ls-tree", flags, tree], &[])?;
    let mut files = BTreeMap::new();
    for line in std::str::from_utf8(&raw)
        .map_err(error)?
        .split_terminator('\0')
    {
        let (header, name) = line
            .split_once('\t')
            .ok_or_else(|| error("invalid tree record"))?;
        let (mode, hash) = if let Some(hash) = header.strip_prefix("040000 tree ") {
            ("040000", hash)
        } else {
            let (mode, hash) = header
                .split_once(" blob ")
                .ok_or_else(|| error("invalid tree entry"))?;
            if !matches!(mode, "100644" | "100755" | "120000") {
                return Err(error("invalid snapshot mode"));
            }
            (mode, hash)
        };
        check_path(name)?;
        check_id(hash)?;
        files.insert(
            name.to_owned(),
            Entry {
                mode: mode.into(),
                hash: hash.into(),
            },
        );
    }
    Ok(files)
}

pub(super) fn blobs<'a>(
    run: &Path,
    files: impl Iterator<Item = &'a Entry>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let hashes: BTreeSet<_> = files.map(|e| e.hash.as_str()).collect();
    let input: String = hashes.iter().map(|hash| format!("{hash}\n")).collect();
    let raw = repo(run, &["cat-file", "--batch"], input.as_bytes())?;
    let mut data = &raw[..];
    let mut blobs = BTreeMap::new();
    for hash in hashes {
        let bad = || error("invalid or missing snapshot blob");
        let end = data.iter().position(|b| *b == b'\n').ok_or_else(bad)?;
        let len: usize = std::str::from_utf8(&data[..end])
            .map_err(error)?
            .strip_prefix(&format!("{hash} blob "))
            .ok_or_else(bad)?
            .parse()
            .map_err(error)?;
        data = &data[end + 1..];
        if data.get(len) != Some(&b'\n') {
            return Err(bad());
        }
        blobs.insert(hash.to_owned(), data[..len].to_vec());
        data = &data[len + 1..];
    }
    Ok(blobs)
}

pub(super) fn restore(run: &Path, root: &Path, tree: &str) -> Result<()> {
    let files = tree_entries(run, tree, true)?;
    restore_files(
        run,
        None,
        files.into_iter().map(|(name, entry)| (root, name, entry)),
    )
}

pub(super) fn export_changes(
    run: &Path,
    scratch: &Path,
    raw: &[u8],
    snapshot: &DiffSnapshot,
) -> Result<()> {
    // With renames disabled each raw record has one NUL-delimited path.
    let mut records = std::str::from_utf8(raw)
        .map_err(error)?
        .split_terminator('\0');
    let mut files = Vec::new();
    while let Some(header) = records.next() {
        let bad = || error("invalid snapshot diff record");
        let mut fields = header.strip_prefix(':').ok_or_else(bad)?.split(' ');
        let old_mode = fields.next().ok_or_else(bad)?;
        let new_mode = fields.next().ok_or_else(bad)?;
        let name = records.next().ok_or_else(bad)?;
        check_path(name)?;
        for (root, mode) in [(&snapshot.before, old_mode), (&snapshot.after, new_mode)] {
            let hash = fields.next().ok_or_else(bad)?;
            check_id(hash)?;
            if mode == "000000" {
                continue;
            }
            if !matches!(mode, "100644" | "100755" | "120000") {
                return Err(bad());
            }
            files.push((
                root.as_path(),
                name.to_owned(),
                Entry {
                    mode: mode.into(),
                    hash: hash.into(),
                },
            ));
        }
    }
    restore_files(run, Some(scratch), files)
}

fn restore_files<'a>(
    run: &Path,
    scratch: Option<&Path>,
    files: impl IntoIterator<Item = (&'a Path, String, Entry)>,
) -> Result<()> {
    let mut cmd = git(&store(run));
    if let Some(dir) = scratch {
        // Read both live and retained blobs without writing to either store.
        cmd.env("GIT_OBJECT_DIRECTORY", dir)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "objects");
    }
    let mut child = cmd
        .args(["--git-dir=.", "cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let result = (|| {
        let mut input = child.stdin.take().unwrap();
        let mut data = io::BufReader::new(child.stdout.take().unwrap());
        for (root, name, entry) in files {
            parents(root, &name)?;
            let path = root.join(&name);
            if scratch.is_some() {
                // The export contains changed leaves only, not tree entries.
                fs::create_dir_all(path.parent().unwrap()).map_err(error)?;
            }
            if entry.mode == "040000" {
                private_dir(&path)?;
                continue;
            }
            writeln!(input, "{}", entry.hash).map_err(error)?;
            let mut header = String::new();
            data.read_line(&mut header).map_err(error)?;
            let bad = || error("invalid or missing snapshot blob");
            let len: u64 = header
                .trim_end()
                .strip_prefix(&format!("{} blob ", entry.hash))
                .ok_or_else(bad)?
                .parse()
                .map_err(error)?;
            let mut bytes = data.by_ref().take(len);
            // An external viewer must see the link text, never a live link.
            if entry.mode == "120000" && scratch.is_none() {
                if len > 65536 {
                    return Err(bad());
                }
                let mut buf = Vec::new();
                bytes.read_to_end(&mut buf).map_err(error)?;
                let target = Path::new(std::ffi::OsStr::from_bytes(&buf));
                check_target(&name, target)?;
                symlink(target, path).map_err(error)?;
            } else {
                // Git records executability, not who may read the file. Keep
                // restored workspace files private from creation.
                let mut file = OpenOptions::new()
                    .mode(if entry.mode == "100755" { 0o700 } else { 0o600 })
                    .create_new(true)
                    .write(true)
                    .open(path)
                    .map_err(error)?;
                if io::copy(&mut bytes, &mut file).map_err(error)? != len {
                    return Err(bad());
                }
                if scratch.is_none() {
                    file.sync_all().map_err(error)?;
                }
            }
            let mut end = [0];
            data.read_exact(&mut end).map_err(error)?;
            if end != *b"\n" {
                return Err(bad());
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(error)?;
    result?;
    if !status.success() {
        return Err(error("cannot restore snapshot"));
    }
    Ok(())
}

#[test]
fn ignore_matching_preserves_path_bytes() {
    // Feed the actual Git matcher raw names even on filesystems that only
    // permit UTF-8. Two different names must not collide via lossy decoding.
    let run = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
    private_dir(&run).unwrap();
    init(&store(&run), true).unwrap();
    create(
        &store(&run).join("dfl-ignore-0"),
        b"/app/cache/\n/app/bad-\xff\n",
    )
    .unwrap();
    let mut candidates = BTreeMap::from([
        (b"cache/bad-\xff".to_vec(), false),
        (b"bad-\xff".to_vec(), false),
        (b"bad-\xfe".to_vec(), false),
    ]);
    filter_ignored(&run, &run, Path::new("app"), None, &mut candidates).unwrap();
    assert_eq!(candidates, BTreeMap::from([(b"bad-\xfe".to_vec(), false)]));
    fs::remove_dir_all(run).unwrap();
}

#[test]
fn scratch_reuses_retained_blobs_without_touching_them() {
    let run = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
    private_dir(&run).unwrap();
    init(&store(&run), true).unwrap();
    let scratch = run.join("scratch");
    private_dir(&scratch).unwrap();
    fs::write(run.join("b"), "retained").unwrap();
    let base = save(&run, &run, BTreeSet::from(["b".into()]), None).unwrap();
    let hash = &entries(&run, &base).unwrap()["b"].hash;
    let blob = Path::new(&hash[..2]).join(&hash[2..]);
    let retained = store(&run).join("objects").join(&blob);
    let modified = || fs::metadata(&retained).unwrap().modified().unwrap();
    let before = modified();
    fs::write(run.join("a"), "first").unwrap();
    fs::write(run.join("c"), "last").unwrap();
    let files = BTreeSet::from(["a".into(), "b".into(), "c".into()]);
    let tree = save(&run, &run, files.clone(), Some(&scratch)).unwrap();
    assert_eq!(modified(), before);
    assert!(!scratch.join(blob).exists());
    assert_eq!(tree, save(&run, &run, files, None).unwrap());
    fs::remove_dir_all(run).unwrap();
}

#[test]
fn checkout_restores_owner_only_files_and_executables() {
    let root = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
    init(&root, false).unwrap();
    let run = root.join(".dfl/runs/test");
    fs::create_dir_all(&run).unwrap();
    let files = [("secret", 0o600), ("script", 0o700)];
    for (name, mode) in files {
        let path = root.join(name);
        fs::write(&path, "private").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    start(&run, &root, true).unwrap();
    for (name, mode) in files {
        assert_eq!(
            fs::metadata(run.join("workspace").join(name))
                .unwrap()
                .mode()
                & 0o777,
            mode
        );
    }
    fs::remove_dir_all(root).unwrap();
}
