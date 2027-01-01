use super::*;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::time::{Duration, SystemTime};

const MARKER: &str = ".dfl-diff-v1";
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct DiffSnapshot {
    root: Option<PathBuf>,
    pub before: PathBuf,
    pub after: PathBuf,
}

impl DiffSnapshot {
    /// Leave the files for a detached viewer after a successful launch.
    pub fn persist(mut self) {
        self.root = None;
    }
}

impl Drop for DiffSnapshot {
    fn drop(&mut self) {
        if let Some(root) = &self.root {
            let _ = fs::remove_dir_all(root);
        }
    }
}

fn owner() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: POSIX geteuid takes no arguments and cannot fail.
    unsafe { geteuid() }
}

fn private(meta: &fs::Metadata) -> bool {
    meta.is_dir() && meta.uid() == owner() && meta.mode() & 0o777 == 0o700
}

fn snapshot_dir(temp: &Path, now: SystemTime) -> Result<PathBuf> {
    let temp = temp.canonicalize().map_err(error)?;
    let meta = fs::metadata(&temp).map_err(error)?;
    // Shared temporary directories must prevent replacement of our directory.
    if (meta.uid() != owner() && meta.uid() != 0)
        || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
    {
        return Err(error("unsafe temporary directory for external diff"));
    }
    let base = temp.join(format!("dfl-diff-{}", owner()));
    match fs::DirBuilder::new().mode(0o700).create(&base) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(error(e)),
        _ => (),
    }
    if !private(&fs::symlink_metadata(&base).map_err(error)?) {
        return Err(error("unsafe external diff directory"));
    }
    for entry in fs::read_dir(&base).map_err(error)?.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some((pid, index)) = name
            .to_str()
            .and_then(|s| s.strip_prefix(".snapshot-")?.split_once('-'))
        else {
            continue;
        };
        if pid.parse::<u32>().is_err() || index.parse::<u64>().is_err() {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if private(&meta)
            && meta
                .modified()
                .is_ok_and(|time| now.duration_since(time).is_ok_and(|age| age > RETENTION))
            && path
                .join(MARKER)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.uid() == owner() && m.len() == 0)
        {
            let _ = fs::remove_dir_all(path);
        }
    }
    // A previous process with the same PID may still have retained snapshots.
    loop {
        let root = temporary(&base);
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return Ok(root),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(error(e)),
        }
    }
}

#[test]
fn external_diff_prunes_only_stale_private_snapshots() {
    let temp = temporary(&std::env::temp_dir());
    private_dir(&temp).unwrap();
    let root = snapshot_dir(&temp, SystemTime::now()).unwrap();
    let base = root.parent().unwrap();
    let unmarked = temporary(base);
    private_dir(&unmarked).unwrap();
    let linked = temporary(base);
    symlink(&root, &linked).unwrap();
    let fake = temporary(base);
    private_dir(&fake).unwrap();
    symlink(temp.join("other"), fake.join(MARKER)).unwrap();
    empty_file(&temp.join("other")).unwrap();
    empty_file(&root.join(MARKER)).unwrap();
    let modified = root.metadata().unwrap().modified().unwrap();
    snapshot_dir(&temp, modified + RETENTION).unwrap();
    assert!(root.is_dir());
    snapshot_dir(&temp, modified + RETENTION + Duration::from_secs(1)).unwrap();
    assert!(!exists(&root));
    assert!(unmarked.is_dir());
    assert!(linked.is_symlink());
    assert!(fake.is_dir());
    fs::remove_dir_all(base).unwrap();
    symlink(&temp, base).unwrap();
    assert!(snapshot_dir(&temp, SystemTime::now()).is_err());
    fs::remove_dir_all(&temp).unwrap();
}

fn empty_file(path: &Path) -> Result<()> {
    OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(error)?;
    Ok(())
}

pub fn external_diff(run: &Path, selected: &str) -> Result<DiffSnapshot> {
    compare(run, &["--raw", "--no-abbrev", "-z"], |run, scratch, raw| {
        // With renames disabled each raw record has one NUL-delimited path.
        let mut records = std::str::from_utf8(raw)
            .map_err(error)?
            .split_terminator('\0');
        let bad = || error("invalid snapshot diff record");
        while let Some(header) = records.next() {
            let name = records.next().ok_or_else(bad)?;
            if name != selected {
                continue;
            }
            check_path(name)?;
            let basename = name.rsplit('/').next().unwrap();
            let mut fields = header.strip_prefix(':').ok_or_else(bad)?.split(' ');
            let old = fields.next().ok_or_else(bad)?;
            let new = fields.next().ok_or_else(bad)?;
            let root = snapshot_dir(&std::env::temp_dir(), SystemTime::now())?;
            let before = root.join("before");
            let after = root.join("after");
            let snapshot = DiffSnapshot {
                before: before.join(basename),
                after: after.join(basename),
                root: Some(root.clone()),
            };
            empty_file(&root.join(MARKER))?;
            let mut files = Vec::new();
            for (dir, mode) in [(&before, old), (&after, new)] {
                private_dir(dir)?;
                let hash = fields.next().ok_or_else(bad)?;
                check_id(hash)?;
                if mode == "000000" {
                    empty_file(&dir.join(basename))?;
                    continue;
                }
                if !matches!(mode, "100644" | "100755" | "120000") {
                    return Err(bad());
                }
                files.push((
                    dir.as_path(),
                    basename.to_owned(),
                    Entry {
                        mode: mode.into(),
                        hash: hash.into(),
                    },
                ));
            }
            restore_files(run, Some(scratch), files)?;
            return Ok(snapshot);
        }
        Err(error(format!(
            "selected path is no longer changed: {selected:?}"
        )))
    })
}
