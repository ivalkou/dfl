use super::*;
mod index;
mod merge;
use merge::Conflict;

// Callers already hold the run lock. Nested workspaces have different run
// directories but can write the same files in a single Git worktree.
fn lock(run: &Path) -> Result<File> {
    use std::os::unix::ffi::OsStrExt;
    let root = original(run)?;
    if !isolated(run) {
        return Err(error("requires an isolated run"));
    }
    let output = git(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(error)?;
    let top = output
        .stdout
        .strip_suffix(b"\n")
        .filter(|s| output.status.success() && !s.is_empty())
        .ok_or_else(|| error("cannot determine Git worktree root"))?;
    let top = fs::canonicalize(std::ffi::OsStr::from_bytes(top)).map_err(error)?;
    if !root.starts_with(&top) {
        return Err(error("redirected Git working tree"));
    }
    let file = File::open(top).map_err(error)?;
    if !crate::cancel::try_lock_exclusive(&file).map_err(error)? {
        return Err(error("project publication is locked by another operation"));
    }
    recover(run)?;
    Ok(file)
}

pub fn recover_publication(run: &Path) -> Result<()> {
    if isolated(run) && exists(&run.join(STAGE)) {
        let _lock = lock(run)?;
    }
    Ok(())
}

pub fn discard(run: &Path) -> Result<()> {
    let _lock = lock(run)?;
    let discarded = run.join("discarded");
    if !exists(&discarded) {
        begin_discard(run)?;
    }
    // Deletion can stop halfway through either Git directory. At this point
    // their contents are no longer reliable; check both identities instead.
    permissions(&discarded)?;
    let record = fs::read_to_string(&discarded).map_err(error)?;
    let invalid = || error("missing or mismatched discard metadata");
    if record.is_empty() {
        // A completed (or legacy) marker never authorizes another deletion.
        if exists(&run.join("workspace")) || exists(&store(run)) {
            return Err(invalid());
        }
        return Ok(());
    }
    let (header, db_id) = record.rsplit_once(' ').ok_or_else(invalid)?;
    let (root_id, rest) = header.split_once(' ').ok_or_else(invalid)?;
    let (work_id, base) = rest.split_once(' ').ok_or_else(invalid)?;
    if marker(run)?.lines().next() != Some(header)
        || root_id != identity(original(run)?)?
        || base != baseline(run)?
    {
        return Err(invalid());
    }
    let targets = [(run.join("workspace"), work_id), (store(run), db_id)];
    for (path, expected) in &targets {
        if exists(path) && identity(path)? != *expected {
            return Err(invalid());
        }
    }
    sync_dir(run)?;
    for (path, expected) in targets {
        if exists(&path) {
            if identity(&path)? != expected {
                return Err(invalid());
            }
            fs::remove_dir_all(path).map_err(error)?;
        }
    }
    sync_dir(run)?;
    // Retire the identities: a later directory may reuse a deleted inode.
    let done = temporary(run);
    create(&done, b"")?;
    fs::rename(done, discarded).map_err(error)?;
    sync_dir(run)
}

fn begin_discard(run: &Path) -> Result<()> {
    let work = workspace(run)?;
    let record = format!(
        "{} {} {} {}",
        identity(original(run)?)?,
        identity(&work)?,
        baseline(run)?,
        identity(&store(run))?
    );
    // Make the complete record visible atomically, before deleting anything.
    let temp = temporary(run);
    create(&temp, record.as_bytes())?;
    let result = fs::hard_link(&temp, run.join("discarded")).map_err(error);
    fs::remove_file(temp).map_err(error)?;
    result
}

// A single, immutable hard link commits the entire transition. The numbered
// records alternate apply/rollback; an interrupted cleanup cannot change the
// last committed operation. The original, unguarded 'applied' marker remains
// readable but is never sufficient evidence for rollback.
const HISTORY: &str = "publication";
const STAGE: &str = "apply.pending";

fn generation(run: &Path) -> Result<usize> {
    let history = run.join(HISTORY);
    if !exists(&history) {
        return Ok(0);
    }
    directory(&history)?;
    let mut count = 0;
    let mut max = 0;
    for item in fs::read_dir(history).map_err(error)? {
        let item = item.map_err(error)?;
        let n: usize = item.file_name().to_string_lossy().parse().map_err(error)?;
        if n == 0
            || item.file_name() != n.to_string().as_str()
            || !item.file_type().map_err(error)?.is_file()
        {
            return Err(error("invalid publication history"));
        }
        max = max.max(n);
        count += 1;
    }
    if max != count {
        return Err(error("incomplete publication history"));
    }
    Ok(count)
}

pub fn publication_status(run: &Path) -> &'static str {
    if exists(&run.join("discarded")) {
        return "discarded";
    }
    if exists(&run.join("conflicted")) {
        return "conflicted";
    }
    if exists(&run.join("applied")) {
        return "applied";
    }
    match generation(run) {
        Ok(0) => "pending",
        Ok(n) if n % 2 == 0 => "rolled_back",
        _ => "applied",
    }
}

struct Record {
    number: usize,
    manifest: String,
    guard: String,
}

impl Record {
    fn path(run: &Path, number: usize) -> PathBuf {
        run.join(HISTORY).join(number.to_string())
    }

    fn write(&self, dir: &Path) -> Result<()> {
        let data = format!(
            "{} {} {}\n{}{}",
            self.number,
            self.manifest.len(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(error)?
                .as_millis(),
            self.manifest,
            self.guard
        );
        create(&dir.join("record"), data.as_bytes())
    }

    fn read(path: &Path) -> Result<Self> {
        permissions(path)?;
        let text = fs::read_to_string(path).map_err(error)?;
        let invalid = || error("invalid publication record");
        let (header, data) = text.split_once('\n').ok_or_else(invalid)?;
        let (n, len) = header.split_once(' ').ok_or_else(invalid)?;
        let number = n.parse().map_err(error)?;
        let len = len
            .split(' ')
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(error)?;
        if number == 0 || !data.is_char_boundary(len) {
            return Err(invalid());
        }
        let (manifest, guard) = data.split_at(len);
        Ok(Self {
            number,
            manifest: manifest.into(),
            guard: guard.into(),
        })
    }

    fn committed(run: &Path, number: usize) -> Result<Self> {
        if number == 0 || exists(&run.join("applied")) {
            return Err(error("no reversible publication for this run"));
        }
        let record = Self::read(&Self::path(run, number))?;
        if record.number != number {
            return Err(error("mismatched publication record"));
        }
        Ok(record)
    }
}

pub fn applied_diff(run: &Path) -> Result<String> {
    original(run)?;
    if exists(&run.join("discarded")) {
        return Err(error("isolated workspace was discarded"));
    }
    let record = Record::committed(run, generation(run)?)?;
    let plan = load(run, &record.manifest)?;
    let (_, a, b) = trees(&record.manifest)?;
    let mut patch = String::new();
    // Use literal paths (including any leading ':' or wildcard), and never
    // pass an empty list: that would include all the skipped edits.
    for chunk in plan.paths().chunks(64) {
        patch.push_str(&patch_paths(run, a, b, None, PatchScope::Applied(chunk))?);
    }
    Ok(patch)
}

fn conflict(name: &str) -> Error {
    error(format!(
        "publication conflict: {name:?} differs from the expected snapshot"
    ))
}

fn verify(
    path: &Path,
    name: &str,
    old: Option<&Entry>,
    data: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    match (fs::symlink_metadata(path), old) {
        (Err(e), None) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        (Ok(m), Some(before))
            if m.is_file()
                && mode(&m) == before.mode
                && fs::read(path).map_err(error)? == data[&before.hash] =>
        {
            Ok(())
        }
        _ => Err(conflict(name)),
    }
}

struct Change {
    name: String,
    old: Option<Entry>,
    new: Option<Entry>,
    skip: bool,
    old_mode: u32,
    new_mode: u32,
}

impl Change {
    fn check_regular(&self) -> Result<()> {
        if self.old.iter().chain(&self.new).any(|e| e.mode == "120000") {
            return Err(error(format!(
                "cannot apply symlink change {:?}",
                self.name
            )));
        }
        Ok(())
    }
}

struct Plan {
    changes: Vec<Change>,
    data: BTreeMap<String, Vec<u8>>,
    conflicts: Vec<Conflict>,
}

fn plan(run: &Path, base: &str, tree: &str) -> Result<Plan> {
    let before = entries(run, base)?;
    let after = entries(run, tree)?;
    let mut changes = Vec::new();
    for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let old = before.get(name);
        let new = after.get(name);
        if old == new {
            continue;
        }
        changes.push(Change {
            name: name.clone(),
            old: old.cloned(),
            new: new.cloned(),
            skip: false,
            old_mode: 0,
            new_mode: 0,
        });
    }
    let data = blobs(run, changes.iter().flat_map(|c| c.old.iter().chain(&c.new)))?;
    Ok(Plan {
        changes,
        data,
        conflicts: Vec::new(),
    })
}

fn permissions(path: &Path) -> Result<u32> {
    let meta = fs::symlink_metadata(path).map_err(error)?;
    if !meta.is_file() {
        return Err(error(format!("unsafe apply file '{}'", path.display())));
    }
    Ok(meta.mode() & 0o7777)
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir).and_then(|f| f.sync_all()).map_err(error)
}

fn prepare(run: &Path, root: &Path) -> Result<Plan> {
    let tree = live(run, true)?;
    let base = baseline(run)?;
    let mut plan = plan(run, &base, &tree)?;
    let work = workspace(run)?;
    let mut before = Trees::default();
    let mut after = Trees::default();
    let mut modes = String::new();
    let names = plan.changes.iter().map(|c| c.name.as_str());
    let mut aliases = run_aliases(&work, names.clone());
    aliases.extend(run_aliases(root, names));
    for c in &mut plan.changes {
        // Missing run data from an older baseline is not a deletion.
        if is_run_path(&c.name)
            || aliases
                .iter()
                .any(|dir| Path::new(&c.name).starts_with(dir))
        {
            c.skip = true;
            continue;
        }
        c.check_regular()?;
        parents(root, &c.name).map_err(|_| conflict(&c.name))?;
        let dest = root.join(&c.name);
        if verify(&dest, &c.name, c.new.as_ref(), &plan.data).is_ok() {
            c.skip = true;
            continue;
        }
        if verify(&dest, &c.name, c.old.as_ref(), &plan.data).is_err() {
            if let Some(sides) = merge::reconcile(run, &dest, c, &mut plan.data)? {
                plan.conflicts.push(sides);
            }
            if c.old == c.new {
                c.skip = true;
                continue;
            }
        }
        if let Some(entry) = &c.old {
            before.insert(&c.name, &entry.mode, "blob", &entry.hash);
            c.old_mode = permissions(&dest)?;
        }
        if let Some(entry) = &c.new {
            after.insert(&c.name, &entry.mode, "blob", &entry.hash);
            // Git tracks only owner execute. Preserve all ordinary destination
            // permissions unless the snapshot explicitly changes executability.
            c.new_mode = match &c.old {
                None => {
                    parents(&work, &c.name)?;
                    permissions(&work.join(&c.name))? & 0o777
                }
                Some(old) if old.mode == entry.mode => c.old_mode & 0o777,
                Some(_) if entry.mode == "100755" => {
                    (c.old_mode & 0o666) | ((c.old_mode & 0o444) >> 2)
                }
                Some(_) => c.old_mode & 0o666,
            };
        }
        modes.push_str(&format!("{} {}\n", c.old_mode, c.new_mode));
    }
    // Freeze the actual delta, not the isolated edits. This keeps local edits
    // out of rollback, reapply, crash recovery and diff --applied.
    let manifest = format!(
        "delta {base} {} {}\n{modes}",
        before.write(run, None)?,
        after.write(run, None)?
    );
    plan.changes.retain(|c| !c.skip);
    let guard = guard::capture(root, &initial_guard(run)?, &plan.paths())?;
    stage(
        run,
        &plan,
        &Record {
            number: 1,
            manifest,
            guard,
        },
    )?;
    Ok(plan)
}

// A later transition always starts from the actual publication, not from
// the current workspace, which may have changed since the first apply.
fn prepare_next(run: &Path, root: &Path, number: usize) -> Result<Plan> {
    let mut record = Record::committed(run, number)?;
    let mut plan = load(run, &record.manifest)?;
    if number % 2 == 1 {
        plan.reverse();
    }
    let paths = plan.paths();
    let next_guard = guard::capture(root, &initial_guard(run)?, &paths)?;
    guard::verify(root, &record.guard, &paths)?;
    plan.preflight(root)?;
    record.number += 1;
    record.guard = next_guard;
    stage(run, &plan, &record)?;
    Ok(plan)
}

fn stage(run: &Path, plan: &Plan, record: &Record) -> Result<()> {
    if !exists(&run.join(HISTORY)) {
        private_dir(&run.join(HISTORY))?;
    }
    directory(&run.join(HISTORY))?;
    let temp = temporary(run);
    private_dir(&temp)?;
    let result = (|| {
        for (i, c) in plan.changes.iter().enumerate() {
            if let Some(entry) = &c.new {
                let new = temp.join(format!("new{i}"));
                create(&new, &plan.data[&entry.hash])?;
                let file = File::open(&new).map_err(error)?;
                file.set_permissions(fs::Permissions::from_mode(c.new_mode))
                    .map_err(error)?;
                file.sync_all().map_err(error)?;
            }
        }
        if !plan.conflicts.is_empty() {
            index::prepare(original(run)?, &temp, &plan.conflicts, &plan.data)?;
        }
        record.write(&temp)?;
        sync_dir(&temp)?;
        // Staging may take time. Recheck the checkout and all destinations
        // before installing the recovery record and moving any originals.
        let root = original(run)?;
        guard::verify(root, &record.guard, &plan.paths())?;
        plan.preflight(root)?;
        fs::rename(&temp, run.join(STAGE)).map_err(error)?;
        sync_dir(run)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(temp);
    }
    result
}

// Legacy records compare the launch tree directly to the private result.
fn trees(text: &str) -> Result<(&str, &str, &str)> {
    let invalid = || error("invalid apply manifest");
    let header = text.lines().next().ok_or_else(invalid)?;
    if let Some(delta) = header.strip_prefix("delta ") {
        let (origin, pair) = delta.split_once(' ').ok_or_else(invalid)?;
        let (before, after) = pair.split_once(' ').ok_or_else(invalid)?;
        Ok((origin, before, after))
    } else {
        let (base, tree) = header.split_once(' ').ok_or_else(invalid)?;
        Ok((base, base, tree))
    }
}

fn load(run: &Path, text: &str) -> Result<Plan> {
    let mut lines = text.lines().skip(1);
    let invalid = || error("invalid apply manifest");
    let (origin, base, tree) = trees(text)?;
    if origin != baseline(run)? {
        return Err(invalid());
    }
    let mut plan = plan(run, base, tree)?;
    for c in &mut plan.changes {
        let line = lines.next().ok_or_else(invalid)?;
        if line == "skip" {
            c.skip = true;
            continue;
        }
        c.check_regular()?;
        let (old, new) = line.split_once(' ').ok_or_else(invalid)?;
        c.old_mode = old.parse().map_err(|_| invalid())?;
        c.new_mode = new.parse().map_err(|_| invalid())?;
        if c.old_mode > 0o7777 || c.new_mode > 0o777 {
            return Err(invalid());
        }
    }
    plan.changes.retain(|c| !c.skip);
    if lines.next().is_some() {
        return Err(invalid());
    }
    Ok(plan)
}

fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let a = fs::symlink_metadata(a).map_err(error)?;
    let b = fs::symlink_metadata(b).map_err(error)?;
    Ok(a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino())
}

impl Plan {
    fn paths(&self) -> Vec<String> {
        self.changes.iter().map(|c| c.name.clone()).collect()
    }

    fn reverse(&mut self) {
        for c in &mut self.changes {
            std::mem::swap(&mut c.old, &mut c.new);
            std::mem::swap(&mut c.old_mode, &mut c.new_mode);
        }
    }

    fn preflight(&self, root: &Path) -> Result<()> {
        for c in &self.changes {
            parents(root, &c.name).map_err(|_| conflict(&c.name))?;
            let dest = root.join(&c.name);
            if c.old.is_some() {
                self.verify_backup(c, &dest)?;
            } else {
                verify(&dest, &c.name, None, &self.data)?;
            }
        }
        Ok(())
    }

    fn verify_backup(&self, c: &Change, backup: &Path) -> Result<()> {
        if permissions(backup).ok() != Some(c.old_mode) {
            return Err(conflict(&c.name));
        }
        verify(backup, &c.name, c.old.as_ref(), &self.data)
    }

    fn verify_new(&self, c: &Change, path: &Path, staged: &Path) -> Result<()> {
        if !same_file(path, staged)? || permissions(path)? != c.new_mode {
            return Err(conflict(&c.name));
        }
        // The staging link shares the inode, so only the retained blob is
        // independent evidence of what we actually published.
        verify(path, &c.name, c.new.as_ref(), &self.data)
    }

    fn undo(
        &self,
        root: &Path,
        stage: &Path,
        i: usize,
        c: &Change,
        check_only: bool,
    ) -> Result<()> {
        let backup = stage.join(format!("old{i}"));
        let new = stage.join(format!("new{i}"));
        let removed = stage.join(format!("removed{i}"));
        let dest = root.join(&c.name);
        if c.old.is_some() && !exists(&backup) {
            return Ok(()); // Never reached this move.
        }
        parents(root, &c.name)?;
        if c.old.is_some() {
            // parents() allows missing directories for new files, but restoring
            // a backup needs an existing parent before any undo starts.
            directory(dest.parent().unwrap()).map_err(|_| conflict(&c.name))?;
            self.verify_backup(c, &backup)?;
        }
        if exists(&removed) {
            // A previous rollback stopped between moving and checking.
            self.verify_new(c, &removed, &new)?;
        }
        if exists(&dest) {
            if c.old.is_some() && same_file(&dest, &backup)? {
                return Ok(()); // Already restored.
            }
            if c.new.is_none() || exists(&removed) {
                return Err(conflict(&c.name));
            }
            if c.old.is_none() && !same_file(&dest, &new)? {
                return Ok(()); // A concurrent creation, not our link.
            }
            self.verify_new(c, &dest, &new)?;
            if check_only {
                return Ok(());
            }
            // Don't unlink by name after a racy check. Quarantine the actual
            // inode and put it back without clobbering a concurrent creation.
            fs::rename(&dest, &removed).map_err(error)?;
            if let Err(e) = self.verify_new(c, &removed, &new) {
                fs::hard_link(&removed, &dest).map_err(error)?;
                return Err(e);
            }
        }
        if check_only {
            return Ok(());
        }
        if c.old.is_some() {
            fs::hard_link(&backup, &dest).map_err(error)?;
        }
        if c.old.is_some() || exists(&removed) {
            sync_dir(dest.parent().unwrap())?;
        }
        Ok(())
    }
}

// Atomically retire the manifest before removing its files. A second
// interruption must never leave a partially deleted transaction to replay.
fn retire(run: &Path) -> Result<()> {
    let garbage = temporary(run);
    fs::rename(run.join(STAGE), &garbage).map_err(error)?;
    sync_dir(run)?;
    if let Err(e) = fs::remove_dir_all(&garbage) {
        warn(&format!(
            "cannot remove retired publication files at '{}': {e}",
            garbage.display()
        ));
    }
    Ok(())
}

fn undo_transaction(run: &Path, root: &Path, plan: &Plan) -> Result<()> {
    let stage = run.join(STAGE);
    for (i, c) in plan.changes.iter().enumerate() {
        plan.undo(root, &stage, i, c, true)?;
    }
    for (i, c) in plan.changes.iter().enumerate().rev() {
        plan.undo(root, &stage, i, c, false)?;
    }
    retire(run)
}

fn recover(run: &Path) -> Result<()> {
    let stage = run.join(STAGE);
    if !exists(&stage) {
        return Ok(());
    }
    directory(&stage)?;
    let root = original(run)?;
    let number = generation(run)?;
    let path = stage.join("record");
    let plan = if exists(&path) {
        let record = Record::read(&path)?;
        if record.number == number && same_file(&path, &Record::path(run, number))? {
            // Commit precedes cleanup. Never reverse a committed operation.
            sync_dir(&run.join(HISTORY))?;
            return retire(run);
        }
        if record.number != number + 1 {
            return Err(error("mismatched publication record; backups retained"));
        }
        workspace(run)?;
        if exists(&stage.join("index.new")) || exists(&stage.join("index.commit")) {
            let committed = run.join("conflicted");
            if exists(&committed) {
                if !same_file(&path, &committed)? {
                    return Err(error("mismatched conflict record; backups retained"));
                }
                return retire(run);
            }
            if guard::initial(root)? != initial_guard(run)? {
                return Err(error(
                    "repository or branch changed during conflict publication",
                ));
            }
            if index::installed(root, &stage)? {
                fs::hard_link(&path, committed).map_err(error)?;
                sync_dir(run)?;
                return retire(run);
            }
        }
        let mut plan = load(run, &record.manifest)?;
        if record.number % 2 == 0 {
            plan.reverse();
        }
        guard::verify(root, &record.guard, &plan.paths())?;
        plan
    } else {
        // Recover an interrupted apply produced by the previous format.
        if number != 0 {
            return Err(error("missing publication record; backups retained"));
        }
        if exists(&run.join("applied")) {
            if !same_file(&stage.join("commit"), &run.join("applied"))? {
                return Err(error("mismatched apply commit marker; backups retained"));
            }
            return retire(run);
        }
        workspace(run)?;
        check_checkout(root, false)?;
        let manifest = stage.join("manifest");
        permissions(&manifest)?;
        load(run, &fs::read_to_string(manifest).map_err(error)?)?
    };
    undo_transaction(run, root, &plan).map_err(|e| {
        error(format!(
            "{e}; recovery incomplete, backups retained at '{}'",
            stage.display()
        ))
    })
}

pub fn apply(run: &Path) -> Result<()> {
    publish(run, false)
}

pub fn rollback(run: &Path) -> Result<()> {
    publish(run, true)
}

fn publish(run: &Path, reverse: bool) -> Result<()> {
    let _lock = lock(run)?;
    let root = original(run)?;
    workspace(run)?;
    let number = generation(run)?;
    if exists(&run.join("conflicted")) {
        return Err(error(
            "changes already published with conflicts; resolve them in Git",
        ));
    }
    if exists(&run.join("applied")) || reverse != (number % 2 == 1) {
        return Err(error(if reverse {
            "no reversible publication for this run"
        } else {
            "isolated changes were already applied"
        }));
    }
    let top = check_checkout(root, false)?;
    let unmerged = git::execute(git(&top).args(["ls-files", "--unmerged", "-z"]), &[])?;
    if !unmerged.is_empty() {
        return Err(error("resolve existing Git conflicts before publication"));
    }
    let plan = if number == 0 {
        prepare(run, root)?
    } else {
        prepare_next(run, root, number)?
    };
    let stage = run.join(STAGE);
    let marker = stage.join("record");
    let record = Record::read(&marker)?;
    let result = (|| {
        for (i, c) in plan.changes.iter().enumerate() {
            let dest = root.join(&c.name);
            let backup = stage.join(format!("old{i}"));
            parents(root, &c.name)?;
            if c.old.is_some() {
                fs::rename(&dest, &backup).map_err(error)?;
                sync_dir(&stage)?;
                sync_dir(dest.parent().unwrap())?;
                plan.verify_backup(c, &backup)?;
            } else {
                fs::create_dir_all(dest.parent().unwrap()).map_err(error)?;
                parents(root, &c.name)?;
            }
            if c.new.is_some() {
                fs::hard_link(stage.join(format!("new{i}")), &dest).map_err(error)?;
            }
        }
        for (i, c) in plan.changes.iter().enumerate() {
            parents(root, &c.name)?;
            let dest = root.join(&c.name);
            if c.new.is_some() {
                plan.verify_new(c, &dest, &stage.join(format!("new{i}")))?;
            } else {
                verify(&dest, &c.name, None, &plan.data)?;
            }
            if c.old.is_some() {
                plan.verify_backup(c, &stage.join(format!("old{i}")))?;
            }
            sync_dir(dest.parent().unwrap())?;
        }
        sync_dir(&stage)?;
        guard::verify(root, &record.guard, &plan.paths())?;
        if !plan.conflicts.is_empty() {
            // Some conflicts (binary, modify/delete) leave ours untouched.
            for sides in &plan.conflicts {
                if !plan.changes.iter().any(|c| c.name == sides.name) {
                    parents(root, &sides.name)?;
                    verify(
                        &root.join(&sides.name),
                        &sides.name,
                        sides.ours.as_ref(),
                        &plan.data,
                    )?;
                }
            }
            return index::install(root, &stage);
        }
        fs::hard_link(&marker, Record::path(run, record.number)).map_err(error)
    })();
    if let Err(failure) = result {
        recover(run).map_err(|e| error(format!("{failure}; {e}")))?;
        return Err(failure);
    }
    if !plan.conflicts.is_empty() {
        // The index decision is durable. Never undo published files even if
        // recording the terminal status fails.
        fs::hard_link(&marker, run.join("conflicted")).map_err(error)?;
        sync_dir(run)?;
        retire(run)?;
        return Err(error(format!(
            "published with Git conflicts ({}); use git status and resolve with git add or git rm",
            plan.conflicts.len()
        )));
    }
    finish_publication(run);
    Ok(())
}

fn finish_publication(run: &Path) {
    // The history link is the commit point. If syncing fails, retain the
    // pending record and backups for the next recovery attempt.
    if let Err(e) = sync_dir(&run.join(HISTORY)).and_then(|_| retire(run)) {
        warn(&format!(
            "publication committed, but sync or cleanup failed for '{}': {e}",
            run.display()
        ));
    }
}

fn warn(message: &str) {
    crate::report::stderr_line(&crate::report::stderr_warning_line(message));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Project(PathBuf);

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture() -> (Project, PathBuf, PathBuf) {
        let root = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
        init(&root, false).unwrap();
        let run = root.join(".dfl/runs/test");
        fs::create_dir_all(&run).unwrap();
        fs::write(root.join("file"), "original").unwrap();
        start(&run, &root, true).unwrap();
        let work = workspace(&run).unwrap();
        fs::write(work.join("file"), "published").unwrap();
        (Project(root), run, work)
    }

    #[test]
    fn matching_edits_keep_the_user_inode() {
        let (p, run, work) = fixture();
        let dest = p.0.join("file");
        fs::write(&dest, "published").unwrap();
        fs::write(work.join("other"), "new").unwrap();
        let ino = fs::metadata(&dest).unwrap().ino();
        apply(&run).unwrap();
        assert_eq!(fs::metadata(&dest).unwrap().ino(), ino);
        assert_eq!(fs::read(p.0.join("other")).unwrap(), b"new");
    }

    #[test]
    fn manually_restoring_one_published_file_blocks_the_entire_rollback() {
        let (p, run, work) = fixture();
        fs::write(work.join("extra"), "created").unwrap();
        apply(&run).unwrap();
        let path = p.0.join("file");
        let extra = p.0.join("extra");
        assert_eq!(fs::read(&path).unwrap(), b"published");
        fs::write(&path, "original").unwrap();
        let ino = fs::metadata(&path).unwrap().ino();
        let extra_ino = fs::metadata(&extra).unwrap().ino();

        assert!(rollback(&run).unwrap_err().message.contains("conflict"));
        assert_eq!(fs::metadata(&path).unwrap().ino(), ino);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::metadata(&extra).unwrap().ino(), extra_ino);
        assert_eq!(fs::read(&extra).unwrap(), b"created");
        assert_eq!(publication_status(&run), "applied");

        fs::write(&path, "published").unwrap();
        rollback(&run).unwrap();
        assert!(!extra.exists());
        apply(&run).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"published");
    }

    #[test]
    fn new_files_keep_private_permissions() {
        let (p, run, work) = fixture();
        for (name, mode) in [("secret", 0o600), ("script", 0o700)] {
            fs::write(work.join(name), "private").unwrap();
            fs::set_permissions(work.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        apply(&run).unwrap();
        assert_eq!(permissions(&p.0.join("secret")).unwrap(), 0o600);
        assert_eq!(permissions(&p.0.join("script")).unwrap(), 0o700);
    }

    #[test]
    fn rollback_refuses_in_place_content_and_permission_changes() {
        let (p, run, _) = fixture();
        let plan = prepare(&run, &p.0).unwrap();
        let stage = run.join(STAGE);
        let dest = p.0.join("file");
        fs::rename(&dest, stage.join("old0")).unwrap();
        fs::hard_link(stage.join("new0"), &dest).unwrap();
        fs::write(&dest, "user edit").unwrap();
        assert!(undo_transaction(&run, &p.0, &plan).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"user edit");
        fs::write(&dest, "published").unwrap();
        let changed = plan.changes[0].new_mode ^ 0o040;
        fs::set_permissions(&dest, fs::Permissions::from_mode(changed)).unwrap();
        assert!(discard(&run).is_err());
        assert_eq!(permissions(&dest).unwrap(), changed);
        assert_eq!(fs::read(stage.join("old0")).unwrap(), b"original");
        assert!(!run.join("discarded").exists());
    }

    #[test]
    fn discard_recovers_interrupted_moves_and_rollback_from_retained_tree() {
        let (p, run, work) = fixture();
        fs::write(work.join("added"), "new").unwrap();
        prepare(&run, &p.0).unwrap();
        let stage = run.join(STAGE);
        fs::hard_link(stage.join("new0"), p.0.join("added")).unwrap();
        fs::rename(p.0.join("file"), stage.join("old1")).unwrap();
        fs::write(work.join("added"), "later").unwrap();
        fs::write(p.0.join("file"), "concurrent").unwrap();
        assert!(discard(&run).is_err());
        assert_eq!(fs::read(p.0.join("file")).unwrap(), b"concurrent");
        assert!(p.0.join("added").exists());
        assert!(!stage.join("removed0").exists());
        fs::remove_file(p.0.join("file")).unwrap();
        discard(&run).unwrap();
        assert_eq!(fs::read(p.0.join("file")).unwrap(), b"original");
        assert!(!stage.exists());
    }

    #[test]
    fn interrupted_rollback_restores_the_published_state_then_retries() {
        let (p, run, work) = fixture();
        let dest = p.0.join("file");
        apply(&run).unwrap();
        prepare_next(&run, &p.0, 1).unwrap();
        let stage = run.join(STAGE);
        fs::rename(&dest, stage.join("old0")).unwrap();
        fs::hard_link(stage.join("new0"), &dest).unwrap();
        fs::write(work.join("file"), "later").unwrap();
        recover_publication(&run).unwrap();
        assert_eq!(publication_status(&run), "applied");
        assert_eq!(fs::read(&dest).unwrap(), b"published");
        assert!(!stage.exists());
        rollback(&run).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        assert_eq!(publication_status(&run), "rolled_back");
        assert!(ensure_pending(&run).is_err());
        apply(&run).unwrap();
        assert_eq!(generation(&run).unwrap(), 3);
        assert_eq!(fs::read(&dest).unwrap(), b"published");
        assert_eq!(fs::read(work.join("file")).unwrap(), b"later");
    }

    #[test]
    fn old_markers_do_not_authorize_unguarded_rollback() {
        let (p, run, _) = fixture();
        let old = marker(&run).unwrap();
        fs::write(run.join("isolated"), old.lines().next().unwrap()).unwrap();
        workspace(&run).unwrap();
        create(&run.join("applied"), b"").unwrap();
        assert_eq!(publication_status(&run), "applied");
        assert!(rollback(&run).is_err());
        assert!(applied_diff(&run).is_err());
        assert_eq!(fs::read(p.0.join("file")).unwrap(), b"original");
        discard(&run).unwrap();
    }

    #[test]
    fn project_lock_excludes_overlapping_workspaces() {
        let (p, run, _) = fixture();
        let sub = p.0.join("sub");
        let other = sub.join(".dfl/runs/other");
        fs::create_dir_all(&other).unwrap();
        start(&other, &sub, true).unwrap();
        let _lock = lock(&run).unwrap();
        assert!(apply(&other).unwrap_err().message.contains("locked"));
        assert!(discard(&other).unwrap_err().message.contains("locked"));
        assert!(!other.join(HISTORY).exists());
    }

    #[test]
    fn missing_backup_parent_blocks_all_recovery_moves() {
        let (p, run, work) = fixture();
        fs::write(work.join("z"), "new").unwrap();
        let mut plan = prepare(&run, &p.0).unwrap();
        let stage = run.join(STAGE);
        plan.changes[0].name = "missing/file".to_owned();
        fs::rename(p.0.join("file"), stage.join("old0")).unwrap();
        fs::hard_link(stage.join("new1"), p.0.join("z")).unwrap();
        assert!(undo_transaction(&run, &p.0, &plan).is_err());
        assert_eq!(fs::read(p.0.join("z")).unwrap(), b"new");
        assert!(!stage.join("removed1").exists());
        assert_eq!(fs::read(stage.join("old0")).unwrap(), b"original");
    }

    #[test]
    fn discard_rechecks_both_identities_before_resuming_deletion() {
        let (_p, run, work) = fixture();
        begin_discard(&run).unwrap();
        let db = store(&run);
        for path in [&db, &work] {
            let saved = run.join("saved");
            fs::rename(path, &saved).unwrap();
            fs::create_dir(path).unwrap();
            fs::write(path.join("keep"), "user data").unwrap();
            assert!(discard(&run).is_err());
            assert!(work.exists() && db.exists());
            assert_eq!(fs::read(path.join("keep")).unwrap(), b"user data");
            fs::remove_dir_all(path).unwrap();
            fs::rename(saved, path).unwrap();
        }
        fs::remove_dir_all(&work).unwrap();
        fs::remove_file(db.join("HEAD")).unwrap();
        discard(&run).unwrap();
        assert!(!db.exists());
        discard(&run).unwrap();
        assert_eq!(publication_status(&run), "discarded");
        fs::create_dir(&work).unwrap();
        assert!(discard(&run).is_err());
        assert!(work.is_dir());
    }

    #[test]
    fn retry_after_commit_only_cleans_up() {
        let (p, run, _) = fixture();
        prepare(&run, &p.0).unwrap();
        let stage = run.join(STAGE);
        let dest = p.0.join("file");
        fs::rename(&dest, stage.join("old0")).unwrap();
        fs::hard_link(stage.join("new0"), &dest).unwrap();
        fs::hard_link(stage.join("record"), Record::path(&run, 1)).unwrap();
        // Simulate a failure opening the history directory for sync. The
        // committed result must survive, with its recovery record intact.
        fs::rename(run.join(HISTORY), run.join("offline")).unwrap();
        finish_publication(&run);
        assert!(stage.join("record").exists());
        fs::rename(run.join("offline"), run.join(HISTORY)).unwrap();
        assert!(apply(&run).unwrap_err().message.contains("already applied"));
        assert_eq!(fs::read(&dest).unwrap(), b"published");
        assert!(!stage.exists());
    }
}
