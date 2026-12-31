//! Read-only guards for publication in the original checkout. Never use
//! the private snapshot store's object IDs to reason about user history.
use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

fn conflict(reason: impl std::fmt::Display) -> Error {
    error(format!("Git conflict: {reason}"))
}

fn query(root: &Path, args: &[&str], paths: &[String]) -> Result<std::process::Output> {
    let mut cmd = git(root);
    cmd.env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .arg("--literal-pathspecs")
        .args(args);
    if !paths.is_empty() {
        cmd.arg("--").args(paths);
    }
    let out = cmd.output().map_err(conflict)?;
    if !out.status.success() && out.status.code() != Some(1) {
        return Err(conflict(format!(
            "{} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out)
}

fn read(root: &Path, args: &[&str], paths: &[String]) -> Result<Vec<u8>> {
    let out = query(root, args, paths)?;
    if !out.status.success() {
        return Err(conflict(format!("{} failed", args[0])));
    }
    Ok(out.stdout)
}

// Keep the guard one ASCII token even for non-UTF-8 refs and arbitrary
// filenames, without relying on Git's configurable path quoting.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

pub(super) fn initial(root: &Path) -> Result<String> {
    let directory_id = |option: &str| {
        let raw = read(root, &["rev-parse", option], &[])?;
        let path = raw
            .strip_suffix(b"\n")
            .ok_or_else(|| conflict("invalid Git directory"))?;
        let path = root
            .join(OsStr::from_bytes(path))
            .canonicalize()
            .map_err(conflict)?;
        identity(&path).map_err(conflict)
    };
    // Linked worktrees have a shared repository but distinct HEADs and indexes.
    let repo = directory_id("--git-common-dir")?;
    let worktree = directory_id("--absolute-git-dir")?;
    let prefix = read(root, &["rev-parse", "--show-prefix"], &[])?;
    let branch = query(root, &["symbolic-ref", "-q", "HEAD"], &[])?;
    let branch = if branch.status.success() {
        hex(&branch.stdout)
    } else {
        "detached".to_owned()
    };
    Ok(format!("v1:{repo}:{worktree}:{}:{branch}", hex(&prefix)))
}

// Display only: never substitute the current checkout for missing historical data.
pub(super) fn saved_branch(initial: &str) -> Option<String> {
    let (identity, encoded) = initial.strip_prefix("v1:")?.rsplit_once(':')?;
    if identity.split(':').count() != 5 {
        return None;
    }
    if encoded == "detached" {
        return Some("detached".into());
    }
    if encoded.len() % 2 != 0 || !encoded.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let reference = bytes.strip_suffix(b"\n")?.strip_prefix(b"refs/heads/")?;
    let branch = String::from_utf8_lossy(reference);
    (!branch.is_empty() && !branch.contains(char::is_control)).then(|| branch.into_owned())
}

fn head(root: &Path) -> Result<String> {
    let out = query(root, &["rev-parse", "--verify", "-q", "HEAD"], &[])?;
    if !out.status.success() {
        // Only a symbolic HEAD can be unborn.
        read(root, &["symbolic-ref", "-q", "HEAD"], &[])?;
        return Ok("unborn".to_owned());
    }
    Ok(String::from_utf8(out.stdout)
        .map_err(conflict)?
        .trim()
        .to_owned())
}

fn index(root: &Path, paths: &[String]) -> Result<String> {
    let mut entries = Vec::new();
    // Bound argv size and never pass an empty pathspec (which means all files).
    for batch in paths.chunks(32) {
        let raw = read(root, &["ls-files", "--stage", "-v", "-z", "--debug"], batch)?;
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let invalid = || conflict("invalid Git index entry");
            let end = rest.iter().position(|&b| b == 0).ok_or_else(invalid)?;
            let (entry, debug) = rest.split_at(end + 1);
            // Git prints five stat lines after each NUL-terminated entry.
            // Keep only CE_INTENT_TO_ADD: its blob is also the empty blob,
            // and refreshing the index can change stat data without staging.
            let mut lines = debug.splitn(6, |&b| b == b'\n');
            let flags = lines
                .nth(4)
                .and_then(|line| std::str::from_utf8(line).ok())
                .and_then(|line| line.rsplit_once("\tflags: "))
                .and_then(|(_, bits)| u32::from_str_radix(bits, 16).ok())
                .ok_or_else(invalid)?;
            if flags & (1 << 29) != 0 {
                entries.push(b'I');
            }
            entries.extend_from_slice(entry);
            rest = lines.next().ok_or_else(invalid)?;
        }
    }
    Ok(hex(&entries))
}

pub(super) fn capture(root: &Path, expected: &str, paths: &[String]) -> Result<String> {
    if initial(root)? != expected {
        return Err(conflict("repository or branch changed"));
    }
    Ok(format!(
        "{expected}/{}/{}",
        head(root)?,
        index(root, paths)?
    ))
}

pub(super) fn verify(root: &Path, saved: &str, paths: &[String]) -> Result<()> {
    let invalid = || conflict("invalid publication guard");
    let (expected, rest) = saved.split_once('/').ok_or_else(invalid)?;
    let (old, staged) = rest.split_once('/').ok_or_else(invalid)?;
    if initial(root)? != expected {
        return Err(conflict("repository or branch changed"));
    }
    if index(root, paths)? != staged {
        return Err(conflict("index changed on a published path"));
    }
    let current = head(root)?;
    if current == old {
        return Ok(());
    }
    let range = if old == "unborn" {
        current
    } else {
        if !matches!(old.len(), 40 | 64) || !old.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        if current == "unborn"
            || !query(root, &["merge-base", "--is-ancestor", old, &current], &[])?
                .status
                .success()
        {
            return Err(conflict("published HEAD is no longer an ancestor"));
        }
        format!("{old}..{current}")
    };
    // Walk every side of merges, compare merges against each parent, and
    // include root commits for an initially unborn branch. A tip-to-tip diff
    // would miss a change followed by a revert.
    for batch in paths.chunks(32) {
        let touched = read(
            root,
            &[
                "log",
                "--full-history",
                "-m",
                "--root",
                "--format=",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-show-signature",
                "--ignore-submodules=none",
                &range,
            ],
            batch,
        )?;
        if !touched.is_empty() {
            return Err(conflict("intervening commit touched a published path"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) {
        let output = git(root).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repository(test: impl FnOnce(&Path)) {
        let dir = temporary(&std::env::temp_dir());
        init(&dir, false).unwrap();
        let root = dir.canonicalize().unwrap();
        run(&root, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        test(&root);
        fs::remove_dir_all(dir).unwrap();
    }

    fn commit(root: &Path, name: &str, value: &str) {
        fs::write(root.join(name), value).unwrap();
        run(root, &["--literal-pathspecs", "add", "--", name]);
        run(root, &["commit", "-qm", "test"]);
    }

    #[test]
    fn unborn_literal_paths_and_scoped_index() {
        repository(|root| {
            let sub = root.join("sub");
            fs::create_dir(&sub).unwrap();
            let paths = ["*".to_owned()];
            let start = initial(&sub).unwrap();
            let saved = capture(&sub, &start, &paths).unwrap();
            verify(&sub, &saved, &paths).unwrap();
            commit(&sub, "other", "unrelated");
            assert_eq!(initial(&sub).unwrap(), start);
            fs::write(sub.join("other"), "staged").unwrap();
            run(&sub, &["add", "other"]);
            let index = root.join(".git/index");
            let before = fs::read(&index).unwrap();
            verify(&sub, &saved, &paths).unwrap();
            assert_eq!(before, fs::read(index).unwrap());
            fs::write(sub.join("*"), "published").unwrap();
            run(&sub, &["--literal-pathspecs", "add", "*"]);
            assert!(verify(&sub, &saved, &paths)
                .unwrap_err()
                .message
                .contains("index"));
        });
    }

    #[test]
    fn intent_to_add_is_not_a_staged_empty_file() {
        repository(|root| {
            let paths = ["empty".to_owned()];
            let start = initial(root).unwrap();
            fs::write(root.join("empty"), "").unwrap();
            run(root, &["add", "-N", "empty"]);
            let intent = capture(root, &start, &paths).unwrap();
            run(root, &["add", "empty"]);
            assert!(verify(root, &intent, &paths)
                .unwrap_err()
                .message
                .contains("index changed"));

            let staged = capture(root, &start, &paths).unwrap();
            fs::remove_file(root.join("empty")).unwrap();
            fs::write(root.join("empty"), "").unwrap();
            run(root, &["update-index", "--refresh"]);
            fs::write(root.join("other"), "").unwrap();
            run(root, &["add", "-N", "other"]);
            verify(root, &staged, &paths).unwrap();

            run(root, &["rm", "--cached", "empty"]);
            run(root, &["add", "-N", "empty"]);
            verify(root, &intent, &paths).unwrap();
            assert!(verify(root, &staged, &paths)
                .unwrap_err()
                .message
                .contains("index changed"));
        });
    }

    #[test]
    fn unborn_history_includes_root_and_empty_publications_ignore_all_paths() {
        repository(|root| {
            let start = initial(root).unwrap();
            let paths = ["file".to_owned()];
            let saved = capture(root, &start, &paths).unwrap();
            let empty = capture(root, &start, &[]).unwrap();
            commit(root, "file", "first");
            run(root, &["rm", "file"]);
            run(root, &["commit", "-qm", "delete"]);
            verify(root, &empty, &[]).unwrap();
            assert!(verify(root, &saved, &paths)
                .unwrap_err()
                .message
                .contains("intervening commit"));
        });
    }

    #[test]
    fn saved_branch_rejects_malformed_guards() {
        let prefix = "v1:1:2:3:4:0a:";
        for malformed in [
            "v2:1:2:3:4:0a:detached",
            "v1:detached",
            "v1:1:2:3:4:0a:abc",
            "v1:1:2:3:4:0a:zz",
        ] {
            assert_eq!(saved_branch(malformed), None);
        }
        for reference in [
            "refs/tags/x\n",
            "refs/heads/\n",
            "refs/heads/x",
            "refs/heads/x\ny\n",
        ] {
            assert_eq!(
                saved_branch(&format!("{prefix}{}", hex(reference.as_bytes()))),
                None
            );
        }
    }

    #[test]
    fn saved_branch_ignores_legacy_oversized_and_symlink_markers() {
        repository(|root| {
            let path = root.join("isolated");
            let lookup = || super::super::saved_branch(root);
            fs::write(&path, "legacy identity").unwrap();
            assert_eq!(lookup(), None);
            let guard = initial(root).unwrap();
            fs::write(&path, format!("{}\n{guard}", "x".repeat(65536))).unwrap();
            assert_eq!(lookup(), None);
            fs::write(&path, format!("identity\n{guard}")).unwrap();
            assert_eq!(lookup().as_deref(), Some("trunk"));
            let target = root.join("target");
            fs::rename(&path, &target).unwrap();
            symlink(target, path).unwrap();
            assert_eq!(lookup(), None);
        });
    }

    #[test]
    fn branch_detached_and_rewritten_history() {
        repository(|root| {
            let paths = ["file".to_owned()];
            commit(root, "file", "base");
            let start = initial(root).unwrap();
            let saved = capture(root, &start, &paths).unwrap();
            run(root, &["checkout", "-qb", "other"]);
            assert_eq!(
                saved_branch(&initial(root).unwrap()).as_deref(),
                Some("other")
            );
            assert!(capture(root, &start, &paths).is_err());
            assert!(verify(root, &saved, &paths).is_err());
            run(root, &["checkout", "-q", "--detach"]);
            assert!(verify(root, &saved, &paths).is_err());
            let detached = initial(root).unwrap();
            assert_eq!(saved_branch(&detached).as_deref(), Some("detached"));
            let first = capture(root, &detached, &paths).unwrap();
            commit(root, "unrelated", "second");
            verify(root, &first, &paths).unwrap();
            let second = capture(root, &detached, &paths).unwrap();
            run(root, &["checkout", "-q", "HEAD^"]);
            assert!(verify(root, &second, &paths)
                .unwrap_err()
                .message
                .contains("ancestor"));
        });
    }

    #[test]
    fn merge_does_not_hide_reverted_changes() {
        repository(|root| {
            let paths = ["file".to_owned()];
            commit(root, "file", "base");
            let saved = capture(root, &initial(root).unwrap(), &paths).unwrap();
            run(root, &["checkout", "-qb", "side"]);
            commit(root, "file", "different");
            commit(root, "file", "base");
            run(root, &["checkout", "-q", "trunk"]);
            commit(root, "unrelated", "other");
            verify(root, &saved, &paths).unwrap();
            run(root, &["merge", "-q", "--no-edit", "side"]);
            assert!(verify(root, &saved, &paths)
                .unwrap_err()
                .message
                .contains("intervening commit"));
        });
    }
}
