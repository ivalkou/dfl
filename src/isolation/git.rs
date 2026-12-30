use super::*;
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

fn execute(cmd: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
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
    if !out.status.success() {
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

fn id(bytes: Vec<u8>) -> Result<String> {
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

pub(super) fn copy_store(parent: &Path, run: &Path) -> Result<()> {
    private_dir(&store(run))?;
    execute(
        git(run)
            .args(["clone", "--mirror", "--no-hardlinks", "--template=", "--"])
            .arg(store(parent))
            .arg(store(run)),
        &[],
    )?;
    repo(run, &["config", "--remove-section", "remote.origin"], &[])?;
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

pub(super) fn check_checkout(root: &Path, isolated: bool) -> Result<()> {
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
    Ok(())
}

// Even if the workspace's Git directory goes missing, Git must never
// discover the original checkout by walking up through .dfl/runs.
pub(super) fn private_git(db: &Path) -> Result<()> {
    for path in [db.to_owned(), db.join("objects"), db.join("refs")] {
        directory(&path)?;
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

// Read just the effective excludes path with the user's configuration.
// Keep hooks, filters, fsmonitor and other settings out of snapshot commands.
fn excludes(root: &Path) -> Result<Option<std::ffi::OsString>> {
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
        let mut option = std::ffi::OsString::from("core.excludesFile=");
        option.push(std::ffi::OsStr::from_bytes(path));
        Ok(Some(option))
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
    let parts = name.split('/');
    parts.clone().zip(parts.skip(1)).any(|(parent, child)| {
        parent.eq_ignore_ascii_case(".dfl") && child.eq_ignore_ascii_case("runs")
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

pub(super) fn names(
    root: &Path,
    directories: bool,
    mut files: BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let option = excludes(root)?;
    let list = |flag: &str, pattern: &str| {
        let mut cmd = git(root);
        if let Some(value) = &option {
            cmd.arg("-c").arg(value);
        }
        execute(
            cmd.args([
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                flag,
                "--",
                pattern,
            ])
            .args(RUN_EXCLUDES),
            &[],
        )
    };
    let raw = list("--cached", ".")?;
    for name in std::str::from_utf8(&raw)
        .map_err(error)?
        .split_terminator('\0')
    {
        if !is_run_path(name) {
            check_path(name)?;
            files.insert(name.to_owned());
        }
    }
    if directories {
        // --directory collapses each untracked subtree to its outermost
        // directory. Advance the minimum match depth to see inside it.
        for depth in 1.. {
            let pattern = format!(":(glob){}**", "*/".repeat(depth));
            let raw = list("--directory", &pattern)?;
            let mut deeper = false;
            for name in std::str::from_utf8(&raw)
                .map_err(error)?
                .split_terminator('\0')
            {
                if let Some(dir) = name.strip_suffix('/') {
                    if is_run_path(dir) {
                        continue;
                    }
                    check_path(dir)?;
                    if dir.split('/').count() >= depth {
                        deeper = true;
                    }
                    files.insert(name.to_owned());
                }
            }
            if !deeper {
                break;
            }
        }
    }
    let aliases = run_aliases(root, files.iter().map(String::as_str));
    files.retain(|name| !aliases.iter().any(|dir| Path::new(name).starts_with(dir)));
    Ok(files)
}

// A deleted directory may now be a symlink. Never follow it while looking
// for a formerly tracked child, and never write through one during apply.
pub(super) fn parents(root: &Path, name: &str) -> Result<()> {
    let mut path = root.to_owned();
    for part in Path::new(name).parent().unwrap().iter() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !exists(&path.join(".git")) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            _ => return Err(error(format!("unsafe parent of {name:?}"))),
        }
    }
    Ok(())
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
struct Trees(BTreeMap<usize, BTreeMap<String, String>>);

impl Trees {
    fn directory(&mut self, dir: &str) -> &mut String {
        self.0
            .entry(Path::new(dir).components().count())
            .or_default()
            .entry(dir.into())
            .or_default()
    }

    fn insert(&mut self, path: &str, mode: &str, kind: &str, hash: &str) {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        self.directory(parent)
            .push_str(&format!("{mode} {kind} {hash}\t{name}\0"));
    }

    fn write(mut self, run: &Path, scratch: Option<&Path>) -> Result<String> {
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
    Ok(tree)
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
    let db = store(run);
    let mut child = git(&db)
        .args(["--git-dir=.", "cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let result = (|| {
        let mut input = child.stdin.take().unwrap();
        let mut data = io::BufReader::new(child.stdout.take().unwrap());
        for (name, entry) in files {
            parents(root, &name)?;
            let path = root.join(&name);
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
            if entry.mode == "120000" {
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
                // restored workspace and artifact contents private from creation.
                let mut file = OpenOptions::new()
                    .mode(if entry.mode == "100755" { 0o700 } else { 0o600 })
                    .create_new(true)
                    .write(true)
                    .open(path)
                    .map_err(error)?;
                if io::copy(&mut bytes, &mut file).map_err(error)? != len {
                    return Err(bad());
                }
                file.sync_all().map_err(error)?;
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
fn fork_restores_owner_only_files_and_executables() {
    let root = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
    init(&root, false).unwrap();
    let parent = root.join(".dfl/runs/parent");
    let fork = root.join(".dfl/runs/fork");
    fs::create_dir_all(parent.join("artifacts")).unwrap();
    fs::create_dir(&fork).unwrap();
    start(&parent, &root, true).unwrap();
    let files = [("workspace/secret", 0o600), ("artifacts/script", 0o700)];
    for (name, mode) in files {
        let path = parent.join(name);
        fs::write(&path, "private").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let (work, artifacts) = snapshot(&parent).unwrap();
    branch(&parent, &fork, &work, &artifacts).unwrap();
    for (name, mode) in files {
        assert_eq!(fs::metadata(fork.join(name)).unwrap().mode() & 0o777, mode);
    }
    fs::remove_dir_all(root).unwrap();
}
