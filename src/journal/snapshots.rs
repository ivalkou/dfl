//! Immutable program inputs. Logical paths stay in the journal; no user path
//! component is ever used to construct a persistent storage path.
use super::*;
mod tree;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) target: PathBuf,
    pub(super) fingerprint: String,
    copy: u64,
    executable: bool,
}

fn failure(path: &Path, e: impl std::fmt::Display) -> Error {
    Error::runtime(format!("source snapshot '{}': {e}", path.display()), None)
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::ffi::{c_char, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn access(path: *const c_char, mode: i32) -> i32;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // X_OK checks the caller's permissions, not just the presence of any x bit.
    unsafe { access(path.as_ptr(), 1) == 0 }
}

impl Snapshot {
    pub(super) fn parse(
        value: &Json,
        target: Option<PathBuf>,
        fingerprint: String,
    ) -> std::result::Result<Self, &'static str> {
        Ok(Self {
            target: target.ok_or("missing snapshot target")?,
            fingerprint,
            copy: value
                .get("copy")
                .and_then(Json::as_u64)
                .ok_or("invalid snapshot number")?,
            executable: value
                .get("executable")
                .and_then(Json::as_bool)
                .ok_or("invalid snapshot permissions")?,
        })
    }

    fn path(&self, run: &Path) -> PathBuf {
        run.join("sources").join(self.copy.to_string())
    }

    pub(super) fn read(&self, run: &Path) -> Result<Vec<u8>> {
        let path = self.path(run);
        let dir = PinnedDir::for_file(&path, "source snapshot")?;
        if dir.canonical() != run.join("sources") {
            return Err(failure(&path, "directory redirected"));
        }
        let metadata = dir.check_file(&path)?;
        #[cfg(unix)]
        if (metadata.permissions().mode() & 0o111 != 0) != self.executable {
            return Err(failure(&path, "executable permission changed"));
        }
        let bytes = fs::read(&path).map_err(|e| failure(&path, e))?;
        if fingerprint_bytes(&bytes) != self.fingerprint {
            return Err(failure(&path, "journal fingerprint mismatch"));
        }
        Ok(bytes)
    }

    fn write(&self, run: &Path, bytes: &[u8]) -> Result<()> {
        let dir = run.join("sources");
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(failure(&dir, e)),
            _ => {}
        }
        if dir.canonicalize().ok().as_ref() != Some(&dir) {
            return Err(failure(&dir, "directory redirected"));
        }
        let path = self.path(run);
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        options.mode(if self.executable { 0o500 } else { 0o400 });
        options
            .create_new(true)
            .write(true)
            .open(&path)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            })
            .map_err(|e| failure(&path, e))
    }
}

// Give each invocation its own tree: neither cached bytecode nor files
// created by an earlier call can affect the next one.
pub(crate) struct ScriptSnapshot {
    pub(crate) path: PathBuf,
    tree: Option<PathBuf>,
}

impl Drop for ScriptSnapshot {
    fn drop(&mut self) {
        if let Some(tree) = &self.tree {
            let _ = fs::remove_dir_all(tree);
        }
    }
}

impl JournalInner {
    pub(super) fn snapshot_count(&self) -> usize {
        self.snapshots.len() + self.script_files.len()
    }

    pub(super) fn all_snapshots(&self) -> impl Iterator<Item = &Snapshot> {
        self.snapshots.values().chain(self.script_files.values())
    }

    pub(super) fn restore_tree(
        &mut self,
        anchor: u64,
        depth: u64,
        files: HashSet<u64>,
    ) -> std::result::Result<(), ()> {
        let entry = self
            .snapshots
            .values()
            .find(|s| s.copy == anchor)
            .ok_or(())?;
        let root = entry
            .target
            .ancestors()
            .nth(usize::try_from(depth).map_err(|_| ())?)
            .ok_or(())?;
        if depth == 0
            || self
                .all_snapshots()
                .filter(|s| files.contains(&s.copy))
                .count()
                != files.len()
            || self.trees.iter().any(|(dir, _)| dir == root)
        {
            return Err(());
        }
        self.trees.push((root.to_owned(), files));
        Ok(())
    }
}

impl Journal {
    pub fn has_snapshots(&self) -> bool {
        !self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshots
            .is_empty()
    }

    // Static dependencies were loaded before checkout. A child in the private
    // workspace must see those same inputs, not the current checkout contents.
    fn lookup(&self, inner: &JournalInner, path: &Path) -> Option<Snapshot> {
        let find = |key: &Path| {
            inner
                .snapshots
                .get(key)
                .or_else(|| inner.snapshots.values().find(|s| s.target == key))
                .cloned()
        };
        if let Some(snapshot) = find(path) {
            return Some(snapshot);
        }
        if !self.isolated {
            return None;
        }
        let private = self.dir.canonical().join("workspace");
        let rel = path.strip_prefix(&private).ok()?;
        let original = &self.meta.program_workspace;
        let mut snapshot = find(&original.join(rel))?;
        snapshot.target = private.join(snapshot.target.strip_prefix(original).ok()?);
        Some(snapshot)
    }

    pub(crate) fn snapshot_source(&self, path: &Path) -> Result<Option<(PathBuf, Vec<u8>)>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(snapshot) = self.lookup(&inner, path) else {
            return Ok(None);
        };
        let bytes = snapshot.read(self.dir.canonical())?;
        Ok(Some((snapshot.target, bytes)))
    }

    pub(super) fn freeze_script_dir(&self, script: &Path) -> Result<()> {
        let Some(dir) = script.parent() else {
            return Ok(());
        };
        // The loader selected a separate script directory. It can also be the
        // header workspace if tree::files will skip the physical run directory.
        let run = self.dir.canonical();
        let workspace = &self.meta.program_workspace;
        let script_workspace =
            dir == workspace && run == dir.join(".dfl/runs").join(&self.meta.run_id);
        if self.meta.base_workspace.starts_with(dir)
            || self.meta.root.starts_with(dir)
            || (!script_workspace && (workspace.starts_with(dir) || run.starts_with(dir)))
        {
            return Ok(());
        }
        self.freeze_tree(dir, script)
    }

    pub(super) fn freeze_tree(&self, root: &Path, entry: &Path) -> Result<()> {
        // A standalone script can share the workspace with generated children.
        // Its directory scan must not bind their sources or cover their own trees.
        let script_workspace =
            |dir: &Path| dir == self.meta.program_workspace && !self.meta.root.starts_with(dir);
        let covered = |inner: &JournalInner| {
            inner.trees.iter().any(|(base, _)| {
                root == base || (root.starts_with(base) && !script_workspace(base))
            })
        };
        if covered(&self.inner.lock().unwrap_or_else(|e| e.into_inner())) {
            return Ok(());
        }
        let tree_only = script_workspace(root);
        let paths = tree::files(root)?;
        for path in &paths {
            if self.snapshot_source(path)?.is_none() {
                let bytes = tree::read(path)?;
                self.save_source(path, path, &bytes, tree_only)?;
            }
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if covered(&inner) {
            return Ok(());
        }
        let copy = |path: &Path| {
            self.lookup(&inner, path)
                .map(|s| s.copy)
                .or_else(|| inner.script_files.get(path).map(|s| s.copy))
                .ok_or_else(|| failure(path, "missing tree member"))
        };
        let anchor = copy(entry)?;
        let files = paths.iter().map(|p| copy(p)).collect::<Result<Vec<_>>>()?;
        if !files.contains(&anchor) {
            return Err(failure(entry, "entry missing from source tree"));
        }
        let depth = entry
            .strip_prefix(root)
            .map_err(|e| failure(entry, e))?
            .components()
            .count();
        self.append_line(&format!(
            r#"{{"type":"source_tree","anchor":{anchor},"depth":{depth},"files":{files:?}}}"#
        ))?;
        inner
            .trees
            .push((root.to_owned(), files.into_iter().collect()));
        Ok(())
    }

    pub(crate) fn snapshot_script(&self, path: &Path) -> Result<ScriptSnapshot> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = self
            .lookup(&inner, path)
            .ok_or_else(|| failure(path, "missing script"))?;
        let run = self.dir.canonical();
        snapshot.read(run)?;

        // A dynamic child can mix newly captured private files with sources
        // already saved from the original checkout. Compare in one namespace.
        let private = run.join("workspace");
        let logical = |target: &Path| {
            if self.isolated {
                if let Ok(rel) = target.strip_prefix(&private) {
                    return self.meta.program_workspace.join(rel);
                }
            }
            target.to_owned()
        };
        let original = logical(&snapshot.target);
        let (base, ids) = if let Some((root, ids)) = inner
            .trees
            .iter()
            .find(|(_, ids)| ids.contains(&snapshot.copy))
        {
            (logical(root), ids)
        } else if let Some(ids) = inner.legacy_bundles.get(&snapshot.copy) {
            (
                original
                    .parent()
                    .ok_or_else(|| failure(path, "missing script directory"))?
                    .to_owned(),
                ids,
            )
        } else {
            return Ok(ScriptSnapshot {
                path: snapshot.path(run),
                tree: None,
            });
        };
        let files: BTreeMap<_, _> = inner
            .all_snapshots()
            .filter(|s| ids.contains(&s.copy))
            .filter_map(|s| Some((logical(&s.target).strip_prefix(&base).ok()?.to_owned(), s)))
            .collect();
        if files.len() != ids.len() {
            return Err(failure(path, "incomplete source tree"));
        }
        let tree = run
            .join("sources")
            .join(format!("tree-{}", crate::interp::new_run_id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&tree).map_err(|e| failure(&tree, e))?;
        let script = ScriptSnapshot {
            path: tree.join(original.strip_prefix(&base).map_err(|e| failure(path, e))?),
            tree: Some(tree.clone()),
        };
        for (rel, file) in &files {
            if !rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err(failure(rel, "invalid source tree path"));
            }
            let dest = tree.join(rel);
            let bytes = file.read(run)?;
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            options.mode(if file.executable { 0o500 } else { 0o400 });
            fs::create_dir_all(dest.parent().unwrap())
                .and_then(|_| options.create_new(true).write(true).open(&dest))
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|e| failure(&dest, e))?;
        }
        Ok(script)
    }

    pub(crate) fn freeze_source(&self, path: &Path, target: &Path, bytes: &[u8]) -> Result<()> {
        self.save_source(path, target, bytes, false)
    }

    fn save_source(&self, path: &Path, target: &Path, bytes: &[u8], tree_only: bool) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let run = self.dir.canonical();
        let previous = if tree_only {
            inner.script_files.get(path).cloned()
        } else {
            self.lookup(&inner, path)
        };
        if let Some(previous) = previous {
            if previous.target != target || previous.read(run)? != bytes {
                return Err(failure(path, "conflicting source versions"));
            }
            return Ok(());
        }
        if source_target(path)? != target {
            return Err(failure(path, "canonical target changed during load"));
        }
        let executable = if let Some(previous) = self.lookup(&inner, target) {
            if previous.target != target || previous.read(run)? != bytes {
                return Err(failure(
                    path,
                    "conflicting versions of the same source target",
                ));
            }
            previous.executable
        } else {
            #[cfg(unix)]
            {
                executable(target)
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        let mut snapshot = Snapshot {
            target: target.to_owned(),
            fingerprint: fingerprint_bytes(bytes),
            copy: inner.snapshot_count() as u64,
            executable,
        };
        // A crash between writing a blob and appending its record can leave an orphan.
        while snapshot
            .path(run)
            .try_exists()
            .map_err(|e| failure(run, e))?
        {
            snapshot.copy += 1;
        }
        snapshot.write(run, bytes)?;
        let (kind, index) = if tree_only {
            ("script_file", &mut inner.script_files)
        } else {
            ("source", &mut inner.snapshots)
        };
        self.append_line(&format!(
            r#"{{"type":"{kind}","path":{},"target":{},"fingerprint":{},"copy":{},"executable":{}}}"#,
            json_string(&path.to_string_lossy()), json_string(&target.to_string_lossy()),
            json_string(&snapshot.fingerprint), snapshot.copy, executable,
        ))?;
        index.insert(path.to_owned(), snapshot);
        Ok(())
    }

    pub fn restore_program(&self) -> Result<crate::ast::Program> {
        let meta = &self.meta;
        let source = if let Some((_, bytes)) = self.snapshot_source(&meta.root)? {
            String::from_utf8(bytes).map_err(|e| failure(&meta.root, e))?
        } else {
            fs::read_to_string(&meta.root).map_err(|e| {
                Error::runtime(
                    format!("failed to read '{}': {e}", meta.root.display()),
                    None,
                )
            })?
        };
        crate::loader::load_tracked(
            &source,
            Some(&meta.root),
            Some(&meta.base_workspace),
            Some(meta.codex_tokens.is_some()),
            self.has_snapshots().then_some(self),
        )
    }
}
