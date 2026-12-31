//! Immutable program inputs. Logical paths stay in the journal; no user path
//! component is ever used to construct a storage path.
use super::*;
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

    pub(crate) fn snapshot_script(&self, path: &Path) -> Result<PathBuf> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = self
            .lookup(&inner, path)
            .ok_or_else(|| failure(path, "missing script"))?;
        snapshot.read(self.dir.canonical())?;
        Ok(snapshot.path(self.dir.canonical()))
    }

    pub(crate) fn freeze_source(&self, path: &Path, target: &Path, bytes: &[u8]) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let run = self.dir.canonical();
        if let Some(previous) = self.lookup(&inner, path) {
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
            copy: inner.snapshots.len() as u64,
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
        self.append_line(&format!(
            r#"{{"type":"source","path":{},"target":{},"fingerprint":{},"copy":{},"executable":{}}}"#,
            json_string(&path.to_string_lossy()), json_string(&target.to_string_lossy()),
            json_string(&snapshot.fingerprint), snapshot.copy, executable,
        ))?;
        inner.snapshots.insert(path.to_owned(), snapshot);
        Ok(())
    }

    /// Only copy inputs visible at the selected checkpoint, never later children.
    pub(crate) fn inherit_snapshots(&self, parent: &Journal) -> Result<()> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for snapshot in inner.snapshots.values() {
            snapshot.write(
                self.dir.canonical(),
                &snapshot.read(parent.dir.canonical())?,
            )?;
        }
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
