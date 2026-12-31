//! Prepare a replacement index privately. Persist the commit decision before
//! renaming Git's lock so later index updates cannot obscure publication.
use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

fn index_path(top: &Path) -> Result<PathBuf> {
    // A linked worktree has a gitfile and its own index, not the common one.
    let meta = fs::symlink_metadata(top.join(".git")).map_err(error)?;
    if !meta.is_dir() && !meta.is_file() {
        return Err(error("unsafe Git directory"));
    }
    let raw = git::execute(git(top).args(["rev-parse", "--absolute-git-dir"]), &[])?;
    let dir = Path::new(OsStr::from_bytes(
        raw.strip_suffix(b"\n")
            .ok_or_else(|| error("invalid Git directory"))?,
    ));
    directory(dir)?;
    Ok(dir.join("index"))
}

fn contents(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => fs::read(path).map(Some).map_err(error),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(error(format!("unsafe Git index '{}'", path.display()))),
    }
}

fn unchanged(index: &Path, stage: &Path) -> Result<()> {
    if contents(index)? != contents(&stage.join("index.old"))? {
        return Err(error("Git index changed during publication"));
    }
    Ok(())
}

fn hash(top: &Path, bytes: &[u8]) -> Result<String> {
    let out = git::execute(git(top).args(["hash-object", "-w", "--stdin"]), bytes)?;
    let id = String::from_utf8(out).map_err(error)?.trim().to_owned();
    if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error("invalid Git blob id"));
    }
    Ok(id)
}

// Read from the copy, including paths outside a nested workspace. Never let
// update-index replace a directory by a file or silently drop a parent file.
fn check_entries(
    mut raw: &[u8],
    paths: &BTreeMap<PathBuf, &Conflict>,
) -> Result<BTreeMap<PathBuf, Entry>> {
    let parents: BTreeSet<_> = paths.keys().flat_map(|p| p.ancestors().skip(1)).collect();
    if parents.iter().any(|p| paths.contains_key(*p)) {
        return Err(error("overlapping Git conflict paths"));
    }
    let mut entries = BTreeMap::new();
    let invalid = || error("invalid Git index entry");
    while !raw.is_empty() {
        let end = raw.iter().position(|&b| b == 0).ok_or_else(invalid)?;
        let record = &raw[..end];
        let tab = record
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(invalid)?;
        let path = Path::new(OsStr::from_bytes(&record[tab + 1..]));
        let header = std::str::from_utf8(&record[..tab]).map_err(error)?;
        if !header.ends_with(" 0") {
            return Err(error("Git index already contains unmerged entries"));
        }
        // As in guard::index, --debug distinguishes intent-to-add from a
        // staged empty file. -v also exposes skip-worktree and assume-unchanged.
        let mut lines = raw[end + 1..].splitn(6, |&b| b == b'\n');
        let stat = lines.nth(4).ok_or_else(invalid)?;
        raw = lines.next().ok_or_else(invalid)?;
        if paths.contains_key(path) {
            let flags = std::str::from_utf8(stat)
                .map_err(error)?
                .rsplit_once("\tflags: ")
                .and_then(|(_, s)| u32::from_str_radix(s, 16).ok())
                .ok_or_else(invalid)?;
            let (tag, entry) = header.split_once(' ').ok_or_else(invalid)?;
            let (mode, id) = entry
                .strip_suffix(" 0")
                .and_then(|s| s.split_once(' '))
                .ok_or_else(invalid)?;
            if tag != "H" || flags & (1 << 29) != 0 || !matches!(mode, "100644" | "100755") {
                return Err(error(format!(
                    "unsupported Git index entry '{}'",
                    path.display()
                )));
            }
            entries.insert(
                path.to_owned(),
                Entry {
                    mode: mode.into(),
                    hash: id.into(),
                },
            );
        } else if parents.contains(path) || path.ancestors().skip(1).any(|p| paths.contains_key(p))
        {
            return Err(error(format!(
                "Git index file/directory conflict at '{}'",
                path.display()
            )));
        }
    }
    Ok(entries)
}

pub(super) fn prepare(
    root: &Path,
    stage: &Path,
    conflicts: &[Conflict],
    data: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    directory(stage)?;
    let top = check_checkout(root, false)?;
    let index = index_path(&top)?;
    if fs::metadata(stage).map_err(error)?.dev()
        != fs::metadata(index.parent().unwrap()).map_err(error)?.dev()
    {
        return Err(error(
            "Git index and publication stage must be on the same filesystem",
        ));
    }
    let new = stage.join("index.new");
    let old = stage.join("index.old");
    if exists(&new) || exists(&old) {
        return Err(error("Git index transaction already prepared"));
    }
    if let Some(bytes) = contents(&index)? {
        create(&old, &bytes)?;
        create(&new, &bytes)?;
    }
    let prefix = root.strip_prefix(&top).map_err(error)?;
    let mut paths = BTreeMap::new();
    for c in conflicts {
        check_path(&c.name)?;
        parents(root, &c.name)?;
        let dest = root.join(&c.name);
        if exists(&dest) && !fs::symlink_metadata(dest).map_err(error)?.is_file() {
            return Err(error(format!("unsafe conflict path {:?}", c.name)));
        }
        if paths.insert(prefix.join(&c.name), c).is_some() {
            return Err(error("duplicate Git conflict path"));
        }
    }
    let run = |args: &[&str], input: &[u8]| {
        git::execute(
            git(&top)
                .env("GIT_INDEX_FILE", &new)
                .args(["-c", "core.splitIndex=false"])
                .args(args),
            input,
        )
    };
    let raw = run(&["ls-files", "--stage", "-v", "-z", "--debug"], &[])?;
    let entries = check_entries(&raw, &paths)?;
    let diff = run(
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "-z",
            "--",
        ],
        &[],
    )?;
    let staged: BTreeSet<_> = diff.split(|&b| b == 0).collect();
    let mut input = Vec::new();
    for (path, c) in paths {
        let name = path.as_os_str().as_bytes();
        let start = input.len();
        let indexed = entries.get(&path);
        let mut preserved = indexed.is_none() && c.ours.is_none();
        for (number, entry) in [(1, &c.base), (2, &c.ours), (3, &c.theirs)] {
            let Some(entry) = entry else { continue };
            if !matches!(entry.mode.as_str(), "100644" | "100755") {
                return Err(error(format!("unsupported conflict mode for {:?}", c.name)));
            }
            let bytes = data
                .get(&entry.hash)
                .ok_or_else(|| error("missing conflict blob"))?;
            let id = hash(&top, bytes)?;
            if input.len() == start {
                write!(input, "0 {}\t", "0".repeat(id.len())).map_err(error)?;
                input.extend_from_slice(name);
                input.push(0);
            }
            write!(input, "{} {id} {number}\t", entry.mode).map_err(error)?;
            input.extend_from_slice(name);
            input.push(0);
            preserved |= indexed.is_some_and(|e| e.mode == entry.mode && e.hash == id);
        }
        if staged.contains(name) && !preserved {
            return Err(error(format!(
                "Git index has staged changes at {:?}",
                c.name
            )));
        }
        if input.len() == start {
            return Err(error("missing Git conflict stages"));
        }
    }
    run(&["update-index", "-z", "--index-info"], &input)?;
    File::open(new).and_then(|f| f.sync_all()).map_err(error)
}

fn unlock(lock: &Path, new: &Path) -> Result<()> {
    if exists(lock) && same_file(lock, new)? {
        fs::remove_file(lock).map_err(error)?;
    }
    Ok(())
}

fn transaction(root: &Path, stage: &Path) -> Result<(PathBuf, PathBuf)> {
    directory(stage)?;
    let new = stage.join("index.new");
    if !fs::symlink_metadata(&new).map_err(error)?.is_file() {
        return Err(error("unsafe replacement Git index"));
    }
    Ok((index_path(&check_checkout(root, false)?)?, new))
}

pub(super) fn install(root: &Path, stage: &Path) -> Result<()> {
    let (index, new) = transaction(root, stage)?;
    let lock = index.with_extension("lock");
    fs::hard_link(&new, &lock).map_err(|e| error(format!("cannot lock Git index: {e}")))?;
    let decision = unchanged(&index, stage).and_then(|_| {
        if !same_file(&lock, &new)? {
            return Err(error("Git index lock changed during publication"));
        }
        sync_dir(lock.parent().unwrap())?;
        fs::hard_link(stage.join("record"), stage.join("index.commit")).map_err(error)
    });
    if let Err(e) = decision {
        unlock(&lock, &new)?;
        return Err(e);
    }
    // From here on, leave the lock for recovery on any failure.
    finish(stage, &index, &lock, &new)
}

fn finish(stage: &Path, index: &Path, lock: &Path, new: &Path) -> Result<()> {
    sync_dir(stage)?;
    if !same_file(lock, new)? {
        return Err(error("Git index lock changed during publication"));
    }
    fs::rename(lock, index).map_err(error)?;
    sync_dir(index.parent().unwrap())
}

pub(super) fn installed(root: &Path, stage: &Path) -> Result<bool> {
    let (index, new) = transaction(root, stage)?;
    let lock = index.with_extension("lock");
    let decision = stage.join("index.commit");
    if !exists(&decision) {
        unlock(&lock, &new)?;
        return Ok(false);
    }
    if !same_file(&decision, &stage.join("record"))? {
        return Err(error("mismatched Git index commit marker"));
    }
    if exists(&lock) && same_file(&lock, &new)? {
        unchanged(&index, stage)?;
        finish(stage, &index, &lock, &new)?;
    } else {
        // Git may already have replaced the published index or taken its own lock.
        sync_dir(index.parent().unwrap())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_obeys_the_decision_even_after_git_replaces_the_index() {
        let root = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
        init(&root, false).unwrap();
        let stage = root.join("stage");
        private_dir(&stage).unwrap();
        let index = index_path(&root).unwrap();
        let lock = index.with_extension("lock");
        let new = stage.join("index.new");
        let record = stage.join("record");
        let decision = stage.join("index.commit");
        create(&record, b"record").unwrap();
        create(&new, b"replacement").unwrap();
        create(&stage.join("index.old"), b"original").unwrap();
        fs::write(&index, b"changed").unwrap();
        fs::hard_link(&new, &lock).unwrap();
        assert!(!installed(&root, &stage).unwrap());
        assert!(!lock.exists());

        fs::hard_link(&new, &lock).unwrap();
        create(&decision, b"record").unwrap();
        assert!(installed(&root, &stage).is_err());
        fs::remove_file(&decision).unwrap();
        fs::hard_link(&record, &decision).unwrap();
        assert!(installed(&root, &stage).is_err());
        assert!(same_file(&new, &lock).unwrap());
        fs::write(&index, b"original").unwrap();
        assert!(installed(&root, &stage).unwrap());
        assert!(same_file(&new, &index).unwrap());

        create(&lock, b"later update").unwrap();
        fs::rename(&lock, &index).unwrap();
        assert!(installed(&root, &stage).unwrap());
        create(&lock, b"other owner").unwrap();
        assert!(installed(&root, &stage).unwrap());
        assert_eq!(fs::read(index).unwrap(), b"later update");
        assert_eq!(fs::read(lock).unwrap(), b"other owner");
        fs::remove_dir_all(root).unwrap();
    }
}
