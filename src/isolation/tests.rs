use super::*;

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let root = temporary(&fs::canonicalize(std::env::temp_dir()).unwrap());
        init(&root, false).unwrap();
        Self(root)
    }
    fn run(&self, id: &str) -> PathBuf {
        let dir = self.0.join(".dfl/runs").join(id);
        fs::create_dir_all(dir.join("artifacts")).unwrap();
        dir
    }
    fn git(&self, args: &[&str]) {
        let out = git(&self.0).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn global_excludes_are_used_without_importing_user_commands() {
    // Avoid mutating HOME in the multithreaded test runner.
    if std::env::var_os("DFL_EXCLUDES_TEST_CHILD").is_none() {
        let home = Project::new();
        fs::write(
            home.0.join(".gitconfig"),
            "[core]\n excludesFile = ~/private-ignore\n fsmonitor = touch unsafe\n",
        )
        .unwrap();
        fs::write(
            home.0.join("private-ignore"),
            "private/\n*.secret\n/app/*.token\n/root.only\n",
        )
        .unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "isolation::tests::global_excludes_are_used_without_importing_user_commands",
            ])
            .env("DFL_EXCLUDES_TEST_CHILD", "1")
            .env("HOME", &home.0)
            .env_remove("GIT_CONFIG_GLOBAL")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let p = Project::new();
    let run = p.run("global");
    fs::write(p.0.join("tracked.secret"), "tracked").unwrap();
    p.git(&["add", "-f", "tracked.secret"]);
    fs::write(p.0.join("untracked.secret"), "skip").unwrap();
    fs::create_dir_all(p.0.join("private/empty")).unwrap();
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(work.join("tracked.secret").is_file());
    assert!(!work.join("untracked.secret").exists());
    assert!(!work.join("private").exists());
    assert!(!p.0.join("unsafe").exists());
    fs::write(work.join("other.secret"), "skip").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());

    // No local rules: global patterns still start at the repository root.
    let repo = Project::new();
    let app = Project(repo.0.join("app"));
    let run = app.run("global");
    assert!(!repo.0.join(".git/info/exclude").exists());
    assert!(!repo.0.join(".gitignore").exists());
    start(&run, &app.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::write(work.join("private.token"), "skip").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    assert_eq!(tree, baseline(&run).unwrap());
    let fork = app.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("private.token").exists());
    fs::write(child.join("private.token"), "skip").unwrap();
    fs::write(child.join("root.only"), "keep").unwrap();
    apply(&fork).unwrap();
    assert!(!app.0.join("private.token").exists());
    assert_eq!(fs::read(app.0.join("root.only")).unwrap(), b"keep");
}

#[test]
fn snapshots_and_forks_freeze_default_excludes_even_when_missing() {
    if std::env::var_os("DFL_DEFAULT_EXCLUDES_CHILD").is_none() {
        let home = Project::new();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "isolation::tests::snapshots_and_forks_freeze_default_excludes_even_when_missing",
            ])
            .env("DFL_DEFAULT_EXCLUDES_CHILD", "1")
            .env("HOME", &home.0)
            .env("XDG_CONFIG_HOME", home.0.join("xdg"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let rules = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("git/ignore");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    for present in [true, false] {
        let p = Project::new();
        let run = p.run("source");
        if present {
            create(&rules, b"*.secret\n").unwrap();
        }
        start(&run, &p.0, true).unwrap();
        let work = Project(workspace(&run).unwrap());
        if present {
            work.git(&["config", "core.excludesFile", "/dev/null"]);
        } else {
            create(&rules, b"*.secret\n").unwrap();
        }
        fs::write(work.0.join("first.secret"), "first").unwrap();
        assert_eq!(diff(&run, None).unwrap().is_empty(), present);
        let (tree, artifacts) = snapshot(&run).unwrap();
        assert_eq!(tree == baseline(&run).unwrap(), present);
        fs::remove_file(&rules).unwrap();

        let fork = p.run("fork");
        branch(&run, &fork, &tree, &artifacts).unwrap();
        let child = Project(workspace(&fork).unwrap());
        assert_eq!(child.0.join("first.secret").exists(), !present);
        fs::write(child.0.join(".git/override"), "*.txt\n").unwrap();
        child.git(&["config", "core.excludesFile", ".git/override"]);
        fs::write(child.0.join("second.secret"), "second").unwrap();
        fs::write(child.0.join("keep.txt"), "keep").unwrap();
        apply(&fork).unwrap();
        assert_eq!(p.0.join("second.secret").exists(), !present);
        assert_eq!(fs::read(p.0.join("keep.txt")).unwrap(), b"keep");
    }
}

#[test]
fn ignored_gitignore_files_still_control_new_paths_in_snapshots_and_forks() {
    let p = Project::new();
    fs::create_dir_all(p.0.join(".git/info")).unwrap();
    fs::write(p.0.join(".git/info/exclude"), ".gitignore\n*.local\n").unwrap();
    fs::write(p.0.join(".gitignore"), "!keep.local\n!next.local\n").unwrap();
    fs::create_dir(p.0.join("sub")).unwrap();
    fs::write(
        p.0.join("sub/.gitignore"),
        "keep.local\n!allowed.local\n!extra.tmp\n",
    )
    .unwrap();
    fs::write(p.0.join("sub/file"), "existing").unwrap();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(!work.join(".gitignore").exists());
    assert!(!work.join("sub/.gitignore").exists());
    for name in [
        "keep.local",
        "skip.local",
        "sub/keep.local",
        "sub/allowed.local",
    ] {
        fs::write(work.join(name), "new").unwrap();
    }
    let patch = diff(&run, None).unwrap();
    let (tree, artifacts) = snapshot(&run).unwrap();
    let files = entries(&run, &tree).unwrap();
    for name in ["keep.local", "sub/allowed.local"] {
        assert!(patch.contains(name) && files.contains_key(name), "{name}");
    }
    for name in [
        "skip.local",
        "sub/keep.local",
        ".gitignore",
        "sub/.gitignore",
    ] {
        assert!(!patch.contains(name) && !files.contains_key(name), "{name}");
    }
    let fork = p.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join(".gitignore").exists());
    fs::write(child.join("next.local"), "next").unwrap();
    fs::write(child.join("sub/keep.local"), "ignored").unwrap();
    assert!(diff(&fork, None).unwrap().contains("next.local"));
    // A private rule replaces the saved one at the same depth, but a
    // saved descendant can still override it.
    fs::write(child.join(".gitignore"), "!other.local\n*.tmp\n").unwrap();
    fs::write(child.join("other.local"), "other").unwrap();
    fs::write(child.join("sub/extra.tmp"), "allowed").unwrap();
    fs::write(child.join("skip.tmp"), "ignored").unwrap();
    apply(&fork).unwrap();
    assert_eq!(fs::read(p.0.join("keep.local")).unwrap(), b"new");
    assert_eq!(fs::read(p.0.join("sub/allowed.local")).unwrap(), b"new");
    assert_eq!(fs::read(p.0.join("other.local")).unwrap(), b"other");
    assert!(!p.0.join("next.local").exists());
    assert!(!p.0.join("sub/keep.local").exists());
    assert!(!p.0.join("skip.tmp").exists());
    assert_eq!(fs::read(p.0.join("sub/extra.tmp")).unwrap(), b"allowed");
    assert_eq!(
        fs::read(p.0.join(".gitignore")).unwrap(),
        b"!keep.local\n!next.local\n"
    );
}

#[test]
fn unreadable_rules_are_irrelevant_only_below_excluded_directories() {
    let p = Project::new();
    fs::write(p.0.join(".gitignore"), ".gitignore\n/cache/\n").unwrap();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::create_dir_all(work.join("cache/sub")).unwrap();
    fs::write(work.join("cache/sub/file"), "cached").unwrap();
    let rule = work.join("cache/sub/.gitignore");
    fs::write(&rule, "file\n").unwrap();
    fs::set_permissions(&rule, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&rule).is_ok() {
        return; // Privileged users can bypass mode bits.
    }
    let (tree, _) = snapshot(&run).unwrap();
    assert!(!entries(&run, &tree).unwrap().contains_key("cache/sub/file"));
    assert!(!diff(&run, None).unwrap().contains("cache/sub/file"));
    fs::rename(work.join("cache"), work.join("visible")).unwrap();
    assert!(snapshot(&run).is_err());
}

#[test]
fn snapshots_and_forks_reject_redirected_store_info() {
    let p = Project::new();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let (tree, artifacts) = snapshot(&run).unwrap();
    let info = store(&run).join("info");
    if info.exists() {
        fs::remove_dir_all(&info).unwrap();
    }
    let outside = p.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("exclude"), "hidden\n").unwrap();
    symlink(outside, &info).unwrap();
    let fork = p.run("fork");
    for err in [
        snapshot(&run).unwrap_err(),
        branch(&run, &fork, &tree, &artifacts).unwrap_err(),
    ] {
        assert!(err.to_string().contains("snapshots.git/info"));
    }
}

#[test]
fn isolation_preserves_ignore_case_in_snapshots_and_forks() {
    let p = Project::new();
    p.git(&["config", "core.ignoreCase", "true"]);
    check_local_excludes(
        &p,
        &p,
        "*.local\n!keep.local\n",
        &["REPORT.LOCAL"],
        &["KEEP.LOCAL"],
    );
}

#[test]
fn isolation_preserves_repository_excludes_at_the_git_root() {
    let p = Project::new();
    fs::write(p.0.join(".gitignore"), "!workspace.local\n").unwrap();
    check_local_excludes(
        &p,
        &p,
        "/*.local\n!/allowed.local\n",
        &["hidden.local"],
        &["allowed.local", "workspace.local"],
    );
}

#[test]
fn isolation_follows_the_source_info_exclude_link_only_at_launch() {
    let p = Project::new();
    let info = p.0.join(".git/info");
    fs::create_dir_all(&info).unwrap();
    let link = info.join("exclude");
    symlink("../local-rules", &link).unwrap();
    check_local_excludes(
        &p,
        &p,
        "/*.local\n!/allowed.local\n",
        &["hidden.local"],
        &["allowed.local"],
    );
    assert_eq!(fs::read_link(link).unwrap(), Path::new("../local-rules"));
    let copy = p.0.join(".dfl/runs/fork/workspace/.git/info/exclude");
    assert!(fs::symlink_metadata(copy).unwrap().is_file());
}

#[test]
fn nested_forks_keep_repository_configured_excludes_at_their_original_priority() {
    let repo = Project::new();
    let app = Project(repo.0.join("app"));
    let run = app.run("source");
    repo.git(&["config", "core.excludesFile", ".git/local-rules"]);
    let rules = repo.0.join(".git/local-rules");
    fs::write(&rules, "/app/*.local\n!/app/allowed.local\n/root-only\n").unwrap();
    fs::create_dir_all(repo.0.join(".git/info")).unwrap();
    fs::write(repo.0.join(".git/info/exclude"), "!/app/override.local\n").unwrap();
    fs::write(app.0.join("existing.local"), "private").unwrap();
    start(&run, &app.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(!work.join("existing.local").exists());
    fs::remove_file(rules).unwrap();
    fs::write(work.join("hidden.local"), "private").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    assert_eq!(tree, baseline(&run).unwrap());

    let fork = app.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("hidden.local").exists());
    fs::write(child.join("hidden.local"), "private").unwrap();
    let allowed = ["allowed.local", "override.local", "root-only"];
    for name in allowed {
        fs::write(child.join(name), "keep").unwrap();
    }
    apply(&fork).unwrap();
    assert!(!app.0.join("hidden.local").exists());
    for name in allowed {
        assert_eq!(fs::read(app.0.join(name)).unwrap(), b"keep");
    }
}

#[test]
fn root_forks_use_launch_excludes_even_if_the_agent_removes_or_replaces_them() {
    let p = Project::new();
    let run = p.run("source");
    fs::create_dir_all(p.0.join(".git/info")).unwrap();
    fs::write(p.0.join(".git/info/exclude"), "*.local\n!keep.local\n").unwrap();
    fs::write(p.0.join("deleted.local"), "tracked").unwrap();
    p.git(&["add", "-f", "deleted.local"]);
    fs::remove_file(p.0.join("deleted.local")).unwrap();
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::remove_file(work.join(".git/info/exclude")).unwrap();
    fs::write(work.join("private.local"), "ignored").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    assert_eq!(tree, baseline(&run).unwrap());

    let fork = p.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("private.local").exists());
    assert!(!child.join("deleted.local").exists());
    fs::write(child.join(".git/info/exclude"), "keep.local\n").unwrap();
    fs::write(child.join("private.local"), "ignored").unwrap();
    fs::write(child.join("keep.local"), "allowed").unwrap();
    fs::write(child.join("deleted.local"), "restored").unwrap();
    let patch = diff(&fork, None).unwrap();
    assert!(!patch.contains("private.local"));
    assert!(patch.contains("keep.local"));
    assert!(patch.contains("deleted.local"));
    apply(&fork).unwrap();
    assert!(!p.0.join("private.local").exists());
    assert_eq!(fs::read(p.0.join("keep.local")).unwrap(), b"allowed");
    assert_eq!(fs::read(p.0.join("deleted.local")).unwrap(), b"restored");
}

#[test]
fn ignored_file_in_place_of_a_missing_tracked_parent_is_not_a_restoration() {
    let p = Project::new();
    fs::create_dir_all(p.0.join(".git/info")).unwrap();
    fs::write(p.0.join(".git/info/exclude"), "/out\n").unwrap();
    fs::create_dir(p.0.join("out")).unwrap();
    fs::write(p.0.join("out/file"), "tracked").unwrap();
    p.git(&["add", "-f", "out/file"]);
    fs::remove_dir_all(p.0.join("out")).unwrap();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::write(work.join("out"), "ignored").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    assert_eq!(tree, baseline(&run).unwrap());

    let fork = p.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("out").exists());
    symlink(".git", child.join("out")).unwrap();
    assert!(snapshot(&fork)
        .unwrap_err()
        .message
        .contains("unsafe parent"));
    fs::remove_file(child.join("out")).unwrap();
    fs::create_dir(child.join("out")).unwrap();
    fs::write(child.join("out/file"), "restored").unwrap();
    assert!(diff(&fork, None).unwrap().contains("out/file"));
    apply(&fork).unwrap();
    assert_eq!(fs::read(p.0.join("out/file")).unwrap(), b"restored");
}

#[test]
fn isolation_respects_ancestor_ignore_scope_and_precedence_in_subdirectories() {
    let p = Project::new();
    let app = Project(p.0.join("packages/app"));
    fs::create_dir_all(&app.0).unwrap();
    p.git(&["config", "core.ignoreCase", "true"]);
    fs::write(
        p.0.join(".gitignore"),
        "/packages/*/*.outer\n!/packages/app/allowed.local\n/root-only\n",
    )
    .unwrap();
    fs::write(
        p.0.join("packages/.gitignore"),
        "/app/*.inner\n!/app/allowed.outer\n",
    )
    .unwrap();
    fs::write(app.0.join(".gitignore"), "!workspace.inner\n").unwrap();
    check_local_excludes(
        &p,
        &app,
        "/packages/app/*.local\n!/packages/app/hidden.outer\n",
        &[
            "hidden.local",
            "hidden.outer",
            "hidden.inner",
            "REPORT.OUTER",
        ],
        &[
            "allowed.local",
            "allowed.outer",
            "workspace.inner",
            "root-only",
        ],
    );
}

fn check_local_excludes(
    repo: &Project,
    project: &Project,
    exclude: &str,
    ignored: &[&str],
    allowed: &[&str],
) {
    let db = repo.0.join(".git");
    fs::create_dir_all(db.join("info")).unwrap();
    fs::write(db.join("info/exclude"), exclude).unwrap();
    fs::write(project.0.join("tracked.local"), "original").unwrap();
    fs::write(project.0.join("restored.local"), "staged").unwrap();
    project.git(&["add", "-f", "tracked.local", "restored.local"]);
    fs::remove_file(project.0.join("restored.local")).unwrap();
    repo.git(&["config", "alias.private-command", "!echo original-only"]);
    let metadata =
        || ["index", "HEAD", "config", "info/exclude"].map(|name| fs::read(db.join(name)).unwrap());
    let before = metadata();

    let run = project.run("source");
    start(&run, &project.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(!work.join("restored.local").exists());
    let visible = || {
        allowed
            .iter()
            .copied()
            .chain(["tracked.local", "restored.local"])
    };
    for name in visible() {
        fs::write(work.join(name), "changed").unwrap();
    }
    for name in ignored {
        fs::write(work.join(name), "private").unwrap();
    }
    let patch = diff(&run, None).unwrap();
    let (tree, artifacts) = snapshot(&run).unwrap();
    let files = entries(&run, &tree).unwrap();
    for &name in ignored {
        assert!(!patch.contains(name), "{name}: {patch}");
        assert!(!files.contains_key(name), "{name}");
    }
    for name in visible() {
        assert!(patch.contains(name), "{name}: {patch}");
        assert!(files.contains_key(name), "{name}");
    }

    let fork = project.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    for root in [&work, &child] {
        let config = fs::read_to_string(root.join(".git/config")).unwrap();
        assert!(!config.contains("original-only"));
    }
    for name in ignored {
        assert!(!child.join(name).exists(), "{name}");
        fs::write(child.join(name), "private again").unwrap();
    }
    assert_eq!(diff(&fork, None).unwrap(), patch);
    assert_eq!(snapshot(&fork).unwrap(), (tree, artifacts));
    apply(&fork).unwrap();
    for name in ignored {
        assert!(!project.0.join(name).exists(), "{name}");
    }
    for name in visible() {
        assert_eq!(
            fs::read(project.0.join(name)).unwrap(),
            b"changed",
            "{name}"
        );
    }
    assert_eq!(metadata(), before);
}

#[test]
fn ancestor_exclusions_filter_untracked_paths_before_snapshot_name_checks() {
    let repo = Project::new();
    let app = Project(repo.0.join("app"));
    let run = app.run("source");
    fs::write(repo.0.join(".gitignore"), "/app/cache/\n!/app/git~1\n").unwrap();
    start(&run, &app.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::create_dir_all(work.join("cache/empty/git~1")).unwrap();
    fs::write(work.join("cache/git~1"), "ignored").unwrap();
    use std::os::unix::ffi::OsStrExt;
    let invalid = std::ffi::OsStr::from_bytes(b"bad-\xff");
    // APFS rejects invalid UTF-8 before Git can list it. Exercise the same
    // raw records directly in git::ignore_matching_preserves_path_bytes.
    let byte_names = match fs::write(work.join("cache").join(invalid), "ignored") {
        Ok(()) => true,
        #[cfg(target_os = "macos")]
        Err(e) if e.raw_os_error() == Some(92) => false, // EILSEQ
        Err(e) => panic!("cannot create invalid UTF-8 test file: {e}"),
    };
    if byte_names {
        fs::create_dir(work.join("cache/empty").join(invalid)).unwrap();
    }
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    assert_eq!(tree, baseline(&run).unwrap());

    let fork = app.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("cache").exists());
    fs::write(child.join("git~1"), "unsafe").unwrap();
    assert!(diff(&fork, None)
        .unwrap_err()
        .message
        .contains("unsafe snapshot path"));
    fs::remove_file(child.join("git~1")).unwrap();
    fs::create_dir(child.join("git~1")).unwrap();
    assert!(snapshot(&fork)
        .unwrap_err()
        .message
        .contains("unsafe snapshot path"));
    fs::remove_dir(child.join("git~1")).unwrap();
    fs::create_dir(child.join("cache")).unwrap();
    fs::write(child.join("cache/git~1"), "ignored again").unwrap();
    if byte_names {
        fs::write(child.join("cache").join(invalid), "ignored again").unwrap();
        fs::write(child.join(invalid), "visible").unwrap();
        assert!(snapshot(&fork).is_err());
        fs::remove_file(child.join(invalid)).unwrap();
    }
    assert_eq!(snapshot(&fork).unwrap(), (tree, artifacts));
    fs::write(child.join("result"), "publish").unwrap();
    apply(&fork).unwrap();
    assert!(!app.0.join("cache").exists());
    assert_eq!(fs::read(app.0.join("result")).unwrap(), b"publish");
}

#[test]
fn sparse_parent_can_exclude_the_workspace_itself() {
    let repo = Project::new();
    let app = Project(repo.0.join("app"));
    let run = app.run("source");
    fs::write(repo.0.join(".gitignore"), "/app/\n").unwrap();
    fs::write(app.0.join(".gitignore"), "!private\n").unwrap();
    repo.git(&["add", "-f", ".gitignore", "app/.gitignore"]);
    repo.git(&["update-index", "--skip-worktree", ".gitignore"]);
    fs::remove_file(repo.0.join(".gitignore")).unwrap();
    start(&run, &app.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(work.join(".gitignore").is_file());
    fs::write(work.join("private"), "ignored").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    let fork = app.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("private").exists());
    fs::write(child.join("private"), "ignored again").unwrap();
    assert_eq!(snapshot(&fork).unwrap(), (tree, artifacts));
}

#[test]
fn sparse_ignore_rules_and_missing_tracked_paths_survive_forks() {
    let repo = Project::new();
    let project = Project(repo.0.join("packages/app"));
    let run = project.run("source");
    fs::write(repo.0.join(".gitignore"), "/packages/app/*.local\n").unwrap();
    fs::write(repo.0.join("packages/.gitignore"), "app/visible\n").unwrap();
    fs::write(project.0.join(".gitignore"), "!keep.local\n*.tmp\n").unwrap();
    fs::write(project.0.join("tracked.local"), "staged").unwrap();
    repo.git(&["add", "-f", "packages/.gitignore"]);
    fs::remove_file(repo.0.join("packages/.gitignore")).unwrap();
    for name in [
        ".gitignore",
        "packages/app/.gitignore",
        "packages/app/tracked.local",
    ] {
        repo.git(&["add", "-f", name]);
        repo.git(&["update-index", "--skip-worktree", name]);
        fs::remove_file(repo.0.join(name)).unwrap();
    }
    let index = fs::read(repo.0.join(".git/index")).unwrap();
    start(&run, &project.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert!(!work.join(".gitignore").exists());
    assert!(!work.join("tracked.local").exists());
    for name in ["new.local", "keep.local", "new.tmp", "visible"] {
        fs::write(work.join(name), "new").unwrap();
    }
    let patch = diff(&run, None).unwrap();
    assert!(!patch.contains("new.local"), "{patch}");
    assert!(!patch.contains("new.tmp"), "{patch}");
    let (tree, artifacts) = snapshot(&run).unwrap();
    let fork = project.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("new.local").exists());
    assert!(!child.join("new.tmp").exists());
    assert!(!child.join(".gitignore").exists());
    fs::write(child.join("fork.local"), "ignored").unwrap();
    fs::write(child.join("fork.tmp"), "ignored").unwrap();
    fs::write(child.join("tracked.local"), "restored").unwrap();
    let patch = diff(&fork, None).unwrap();
    assert!(patch.contains("tracked.local"), "{patch}");
    assert!(!patch.contains("fork.local"), "{patch}");
    assert!(!patch.contains("fork.tmp"), "{patch}");
    apply(&fork).unwrap();
    assert!(!project.0.join("fork.local").exists());
    assert_eq!(
        fs::read(project.0.join("tracked.local")).unwrap(),
        b"restored"
    );
    for name in ["visible", "keep.local"] {
        assert_eq!(fs::read(project.0.join(name)).unwrap(), b"new");
    }
    assert_eq!(fs::read(repo.0.join(".git/index")).unwrap(), index);
}

#[test]
fn nested_forks_keep_launch_rules_but_read_private_ignore_edits() {
    let repo = Project::new();
    let app = Project(repo.0.join("app"));
    let run = app.run("source");
    let rules = repo.0.join(".gitignore");
    fs::write(&rules, "/app/cache/\n/app/**/*.local\n").unwrap();
    start(&run, &app.0, true).unwrap();
    fs::remove_file(rules).unwrap();

    let work = Project(workspace(&run).unwrap());
    fs::create_dir_all(work.0.join("cache/empty")).unwrap();
    fs::write(work.0.join("cache/log"), "ignored").unwrap();
    fs::write(work.0.join("forced.local"), "tracked").unwrap();
    work.git(&["add", "-f", "forced.local"]);
    let (tree, artifacts) = snapshot(&run).unwrap();
    let fork = app.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    let child = workspace(&fork).unwrap();
    assert!(!child.join("cache").exists());
    assert!(child.join("forced.local").is_file());
    fs::create_dir(child.join("sub")).unwrap();
    fs::write(child.join("sub/.gitignore"), "!keep.local\n").unwrap();
    fs::write(child.join("sub/keep.local"), "allowed").unwrap();
    fs::write(child.join("sub/skip.local"), "ignored").unwrap();
    let patch = diff(&fork, None).unwrap();
    assert!(patch.contains("sub/keep.local"));
    assert!(!patch.contains("sub/skip.local"));
}

#[test]
fn empty_directories_survive_checkout_and_independent_forks() {
    let p = Project::new();
    let root = p.0.join("project");
    fs::create_dir_all(root.join("tracked/empty")).unwrap();
    fs::create_dir_all(root.join("new/deep/empty")).unwrap();
    fs::create_dir_all(root.join("tracked/deleted")).unwrap();
    fs::create_dir_all(root.join("new/ignored/child")).unwrap();
    fs::write(root.join("tracked/file"), "file").unwrap();
    fs::write(root.join("tracked/deleted/file"), "deleted").unwrap();
    p.git(&["add", "project/tracked"]);
    fs::remove_file(root.join("tracked/deleted/file")).unwrap();
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    let project = Project(root);
    let run = project.run("dirs");
    start(&run, &project.0, true).unwrap();
    let work = workspace(&run).unwrap();
    for path in ["tracked/empty", "new/deep/empty", "tracked/deleted"] {
        assert!(work.join(path).is_dir(), "{path}");
    }
    assert!(!work.join("new/ignored").exists());
    let before = snapshot(&run).unwrap();
    fs::create_dir_all(work.join("another/empty")).unwrap();
    fs::create_dir_all(run.join("artifacts/another/empty")).unwrap();
    fs::remove_dir(work.join("tracked/empty")).unwrap();
    let after = snapshot(&run).unwrap();
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
    let next = project.run("fork");
    branch(&run, &next, &after.0, &after.1).unwrap();
    assert!(next.join("artifacts/another/empty").is_dir());
    assert!(next.join("workspace/another/empty").is_dir());
    assert!(!next.join("workspace/tracked/empty").exists());
    assert_eq!(snapshot(&next).unwrap(), after);
}

#[test]
fn checkpoints_reject_unrestorable_links_at_capture() {
    let p = Project::new();
    let run = p.run("symlinks");
    symlink("file", p.0.join("link")).unwrap();
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    assert_eq!(fs::read_link(work.join("link")).unwrap(), Path::new("file"));
    for path in [work.join("bad"), run.join("artifacts/bad")] {
        for target in ["../file", "/tmp/file"] {
            symlink(target, &path).unwrap();
            assert!(snapshot(&run)
                .unwrap_err()
                .message
                .contains("unsafe symlink"));
            fs::remove_file(&path).unwrap();
        }
    }
}

#[test]
fn live_diff_does_not_accumulate_private_objects() {
    let p = Project::new();
    let run = p.run("diff");
    start(&run, &p.0, true).unwrap();
    let count = || repo(&run, &["count-objects", "-v"], &[]).unwrap();
    let before = count();
    for text in ["one", "two"] {
        fs::write(run.join("workspace/new"), text).unwrap();
        assert!(diff(&run, None).unwrap().contains(text));
        assert_eq!(count(), before);
    }
}

const RUN_DIRS: [&str; 2] = [".dfl/runs", "packages/app/.dfl/runs"];

fn write_run_data(root: &Path) {
    for dir in RUN_DIRS {
        let path = root.join(dir).join("other");
        fs::create_dir_all(path.join("empty")).unwrap();
        fs::write(path.join("tracked"), "private").unwrap();
        fs::write(path.join("untracked"), "private").unwrap();
        assert!(git(root)
            .args(["add", "-f", "--"])
            .arg(path.join("tracked"))
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn checkout_excludes_run_directories_but_keeps_similar_paths() {
    let p = Project::new();
    write_run_data(&p.0);
    let keep = [
        "packages/app/.dfl/workflows/main.dfl",
        "packages/app/.dfl/tests/main.dfl",
        "packages/app/.dfl/runs-backup/file",
        "packages/app/other.dfl/runs/file",
        "packages/app/.dfl/cache/runs/file",
    ];
    for name in keep {
        let path = p.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "keep").unwrap();
    }
    let run = p.run("checkout");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    for dir in RUN_DIRS {
        assert!(!work.join(dir).exists(), "{dir}");
    }
    for name in keep {
        assert_eq!(fs::read(work.join(name)).unwrap(), b"keep", "{name}");
    }
}

#[test]
fn nested_dfl_link_excludes_physical_run_data_only() {
    let p = Project::new();
    let sub = p.0.join("sub");
    fs::create_dir_all(sub.join("state/runs/old/empty")).unwrap();
    symlink("state", sub.join(".dfl")).unwrap();
    fs::write(sub.join("state/runs/old/log"), "private").unwrap();
    p.git(&["add", "-f", "sub/state/runs/old/log"]);
    fs::write(sub.join("state/keep"), "keep").unwrap();
    fs::create_dir_all(sub.join("other/runs")).unwrap();
    fs::write(sub.join("other/runs/file"), "keep").unwrap();

    let run = p.run("linked");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap().join("sub");
    assert!(!work.join("state/runs").exists());
    assert_eq!(fs::read(work.join(".dfl/keep")).unwrap(), b"keep");
    assert_eq!(fs::read(work.join("other/runs/file")).unwrap(), b"keep");

    fs::create_dir_all(work.join(".dfl/runs/new")).unwrap();
    fs::write(work.join(".dfl/runs/new/log"), "private").unwrap();
    assert!(diff(&run, None).unwrap().is_empty());
    let (tree, artifacts) = snapshot(&run).unwrap();
    let fork = p.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    assert!(!fork.join("workspace/sub/state/runs").exists());
    fs::write(work.join("result"), "publish").unwrap();
    apply(&run).unwrap();
    assert_eq!(fs::read(sub.join("result")).unwrap(), b"publish");
    assert!(!sub.join("state/runs/new").exists());
    assert_eq!(
        fs::read(sub.join("state/runs/old/log")).unwrap(),
        b"private"
    );
}

#[test]
fn new_run_data_stays_out_of_checkpoints_diff_and_publication() {
    let p = Project::new();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    write_run_data(&work);
    assert!(diff(&run, None).unwrap().is_empty());

    let artifact = "artifacts/packages/app/.dfl/runs/report";
    fs::create_dir_all(run.join(artifact).parent().unwrap()).unwrap();
    fs::write(run.join(artifact), "user data").unwrap();
    let (tree, artifacts) = snapshot(&run).unwrap();
    let fork = p.run("fork");
    branch(&run, &fork, &tree, &artifacts).unwrap();
    for dir in RUN_DIRS {
        assert!(!fork.join("workspace").join(dir).exists(), "{dir}");
    }
    assert_eq!(fs::read(fork.join(artifact)).unwrap(), b"user data");

    fs::write(work.join("result"), "publish").unwrap();
    apply(&run).unwrap();
    assert_eq!(fs::read(p.0.join("result")).unwrap(), b"publish");
    for dir in RUN_DIRS {
        assert!(!p.0.join(dir).join("other").exists(), "{dir}");
    }
}

#[test]
fn legacy_run_data_is_not_recaptured_or_published_as_a_deletion() {
    let p = Project::new();
    let run = p.run("legacy");
    let name = "sub/.dfl/runs/old/log";
    let log = p.0.join(name);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "private").unwrap();
    let linked = "other/state/runs/old/log";
    fs::create_dir_all(p.0.join(linked).parent().unwrap()).unwrap();
    symlink("state", p.0.join("other/.dfl")).unwrap();
    fs::write(p.0.join(linked), "private").unwrap();
    // Build a baseline as it was saved before nested exclusions.
    init(&store(&run), true).unwrap();
    let files = BTreeSet::from([name.into(), linked.into(), "other/.dfl".into()]);
    let base = save(&run, &p.0, files, None).unwrap();
    create(&run.join("baseline"), base.as_bytes()).unwrap();
    checkout(&run, &base, &guard::initial(&p.0).unwrap()).unwrap();

    let work = workspace(&run).unwrap();
    fs::write(work.join(name), "changed").unwrap();
    let (tree, _) = snapshot(&run).unwrap();
    let files = entries(&run, &tree).unwrap();
    assert!(!files.contains_key(name));
    assert!(!files.contains_key(linked));
    assert!(diff(&run, None).unwrap().is_empty());
    assert!(diff(&run, Some((&base, &tree))).unwrap().is_empty());
    fs::write(work.join("result"), "publish").unwrap();
    apply(&run).unwrap();
    assert_eq!(fs::read(&log).unwrap(), b"private");
    assert_eq!(fs::read(p.0.join(linked)).unwrap(), b"private");
    assert!(applied_diff(&run).unwrap().contains("+publish"));
    rollback(&run).unwrap();
    assert!(!p.0.join("result").exists());
    assert_eq!(fs::read(&log).unwrap(), b"private");
}

#[test]
fn dirty_working_bytes_and_index_are_independent() {
    let p = Project::new();
    let root = &p.0;
    fs::write(root.join("tracked"), "staged").unwrap();
    fs::write(root.join("deleted"), "remove").unwrap();
    p.git(&["add", "tracked", "deleted"]);
    let index = fs::read(root.join(".git/index")).unwrap();
    fs::remove_file(root.join("deleted")).unwrap();
    fs::write(root.join("tracked"), "modified\r\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored\n").unwrap();
    fs::write(root.join("ignored"), "skip").unwrap();
    fs::write(root.join(".gitattributes"), "tracked text filter=evil\n").unwrap();
    p.git(&["config", "filter.evil.clean", "touch bad; cat"]);
    p.git(&["config", "core.fsmonitor", "touch bad"]);
    fs::write(root.join("a\n\"b"), [0, 1, 2]).unwrap();
    let run = p.run("dirty");
    start(&run, root, true).unwrap();
    let work = workspace(&run).unwrap();
    assert_eq!(fs::read(work.join("tracked")).unwrap(), b"modified\r\n");
    assert_eq!(fs::read(work.join("a\n\"b")).unwrap(), [0, 1, 2]);
    for path in ["deleted", "ignored", ".dfl/runs", "bad"] {
        assert!(!work.join(path).exists());
    }
    assert!(!root.join("bad").exists());
    assert!(diff(&run, None).unwrap().is_empty());
    fs::write(work.join("tracked"), "agent").unwrap();
    fs::write(work.join("new"), "new").unwrap();
    fs::remove_file(work.join("a\n\"b")).unwrap();
    fs::write(root.join("other"), "user").unwrap();
    // A real merge conflict would overwrite the staged-only version.
    fs::write(root.join("tracked"), "conflict").unwrap();
    assert!(apply(&run).is_err());
    assert_eq!(publication_status(&run), "pending");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(root.join("tracked")).unwrap(), b"conflict");
    assert!(!root.join("new").exists());
    assert!(root.join("a\n\"b").exists());
    fs::write(root.join("tracked"), "modified\r\n").unwrap();
    apply(&run).unwrap();
    assert_eq!(fs::read(root.join("tracked")).unwrap(), b"agent");
    assert_eq!(fs::read(root.join("other")).unwrap(), b"user");
    assert!(!root.join("a\n\"b").exists());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(ensure_pending(&run).is_err());
    let patch = applied_diff(&run).unwrap();
    assert!(patch.contains("+agent"));
    rollback(&run).unwrap();
    assert_eq!(applied_diff(&run).unwrap(), patch);
    assert_eq!(fs::read(root.join("tracked")).unwrap(), b"modified\r\n");
    assert_eq!(fs::read(root.join("a\n\"b")).unwrap(), [0, 1, 2]);
    assert!(!root.join("new").exists());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

fn assert_stage(p: &Project, object: &str, expected: &[u8]) {
    let out = git(&p.0)
        .args(["cat-file", "blob", object])
        .output()
        .unwrap();
    assert!(out.status.success(), "missing Git stage {object}");
    assert_eq!(out.stdout, expected, "Git stage {object}");
}

#[test]
fn binary_conflict_keeps_ours_and_records_all_git_stages() {
    let p = Project::new();
    let run = p.run("binary");
    let file = p.0.join("data");
    fs::write(&file, b"base\0\xff").unwrap();
    start(&run, &p.0, true).unwrap();
    fs::write(&file, b"ours\0\xfe").unwrap();
    fs::write(workspace(&run).unwrap().join("data"), b"theirs\0\xfd").unwrap();

    assert!(apply(&run).unwrap_err().message.contains("conflict"));
    assert_eq!(publication_status(&run), "conflicted");
    assert_eq!(fs::read(file).unwrap(), b"ours\0\xfe");
    assert_stage(&p, ":1:data", b"base\0\xff");
    assert_stage(&p, ":2:data", b"ours\0\xfe");
    assert_stage(&p, ":3:data", b"theirs\0\xfd");
}

#[test]
fn staged_launch_base_is_preserved_in_conflict_stage_one() {
    let p = Project::new();
    let run = p.run("staged-base");
    let file = p.0.join("story");
    fs::write(&file, "staged\n").unwrap();
    p.git(&["add", "story"]);
    start(&run, &p.0, true).unwrap();
    fs::write(&file, "mine\n").unwrap();
    fs::write(workspace(&run).unwrap().join("story"), "agent\n").unwrap();

    assert!(apply(&run).unwrap_err().message.contains("conflict"));
    assert_eq!(publication_status(&run), "conflicted");
    assert_eq!(
        fs::read(file).unwrap(),
        b"<<<<<<< ours\nmine\n=======\nagent\n>>>>>>> theirs\n"
    );
    assert_stage(&p, ":1:story", b"staged\n");
    assert_stage(&p, ":2:story", b"mine\n");
    assert_stage(&p, ":3:story", b"agent\n");
}

#[test]
fn add_add_with_one_empty_file_marks_both_conflict_directions() {
    for (ours, theirs) in [("", "agent\n"), ("mine\n", "")] {
        let p = Project::new();
        let run = p.run("add-add");
        start(&run, &p.0, true).unwrap();
        let file = p.0.join("added");
        fs::write(&file, ours).unwrap();
        fs::write(workspace(&run).unwrap().join("added"), theirs).unwrap();

        assert!(apply(&run).unwrap_err().message.contains("conflict"));
        assert_eq!(publication_status(&run), "conflicted");
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            format!("<<<<<<< ours\n{ours}=======\n{theirs}>>>>>>> theirs\n")
        );
        assert_stage(&p, ":2:added", ours.as_bytes());
        assert_stage(&p, ":3:added", theirs.as_bytes());
    }
}

#[test]
fn existing_unmerged_index_blocks_an_unrelated_publication_before_writes() {
    let p = Project::new();
    let root = &p.0;
    let first = p.run("first");
    let other = p.run("other");
    start(&first, root, true).unwrap();
    start(&other, root, true).unwrap();
    fs::write(workspace(&first).unwrap().join("collision"), "agent\n").unwrap();
    fs::write(workspace(&other).unwrap().join("clean"), "new\n").unwrap();
    fs::write(root.join("collision"), "mine\n").unwrap();
    assert!(apply(&first).unwrap_err().message.contains("conflict"));
    assert_eq!(publication_status(&first), "conflicted");
    assert!(ensure_pending(&first).is_err());
    let index = fs::read(root.join(".git/index")).unwrap();
    let markers = fs::read(root.join("collision")).unwrap();
    assert!(apply(&other).is_err());
    assert_eq!(publication_status(&other), "pending");
    assert!(!root.join("clean").exists());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(root.join("collision")).unwrap(), markers);
    fs::write(root.join("collision"), "resolved\n").unwrap();
    p.git(&["add", "collision"]);
    apply(&other).unwrap();
    assert_eq!(fs::read(root.join("clean")).unwrap(), b"new\n");
}

#[test]
fn reapply_does_not_merge_new_independent_edits() {
    let p = Project::new();
    let run = p.run("reapply");
    let file = p.0.join("story");
    fs::write(&file, "first\nmiddle\nlast\n").unwrap();
    start(&run, &p.0, true).unwrap();
    fs::write(
        workspace(&run).unwrap().join("story"),
        "first\nmiddle\nagent\n",
    )
    .unwrap();
    apply(&run).unwrap();
    rollback(&run).unwrap();
    fs::write(&file, "mine\nmiddle\nlast\n").unwrap();
    assert!(apply(&run).unwrap_err().message.contains("conflict"));
    assert_eq!(publication_status(&run), "rolled_back");
    assert_eq!(fs::read(&file).unwrap(), b"mine\nmiddle\nlast\n");
}

#[test]
fn content_only_publication_preserves_exact_permissions() {
    let p = Project::new();
    let run = p.run("permissions");
    let files = [
        ("owner-exec", 0o744),
        ("shared", 0o750),
        ("private", 0o700),
        ("data", 0o640),
        ("group-exec", 0o650),
    ];
    for (name, mode) in files {
        fs::write(p.0.join(name), "old").unwrap();
        fs::set_permissions(p.0.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    for (name, _) in files {
        fs::write(work.join(name), "new").unwrap();
    }
    let check = |contents: &str| {
        for (name, mode) in files {
            let path = p.0.join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), contents, "{name}");
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o7777, mode, "{name}");
        }
    };
    apply(&run).unwrap();
    check("new");
    rollback(&run).unwrap();
    check("old");

    // Git cannot see a change to just the group execute bit.
    let path = p.0.join("owner-exec");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o754)).unwrap();
    assert!(apply(&run).unwrap_err().message.contains("conflict"));
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o754);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o744)).unwrap();
    check("old");
    apply(&run).unwrap();
    check("new");
}

#[test]
fn publication_honors_executable_changes_and_new_file_permissions() {
    let p = Project::new();
    let run = p.run("executable");
    let changes = [("enable", 0o640, 0o750), ("disable", 0o750, 0o640)];
    for (name, before, _) in changes {
        fs::write(p.0.join(name), "unchanged").unwrap();
        fs::set_permissions(p.0.join(name), fs::Permissions::from_mode(before)).unwrap();
    }
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    for (name, _, after) in changes {
        fs::set_permissions(work.join(name), fs::Permissions::from_mode(after)).unwrap();
    }
    fs::write(work.join("added"), "new").unwrap();
    fs::set_permissions(work.join("added"), fs::Permissions::from_mode(0o744)).unwrap();
    let mode = |name: &str| fs::metadata(p.0.join(name)).unwrap().mode() & 0o7777;
    let check_published = || {
        for (name, _, after) in changes {
            assert_eq!(mode(name), after, "{name}");
        }
        assert_eq!(mode("added"), 0o744);
    };
    apply(&run).unwrap();
    check_published();
    rollback(&run).unwrap();
    for (name, before, _) in changes {
        assert_eq!(mode(name), before, "{name}");
    }
    assert!(!p.0.join("added").exists());
    apply(&run).unwrap();
    check_published();
}

#[test]
fn rollback_preflights_every_path_and_excludes_skipped_edits() {
    let p = Project::new();
    let run = p.run("roundtrip");
    let root = &p.0;
    fs::write(root.join("z"), "old").unwrap();
    fs::set_permissions(root.join("z"), fs::Permissions::from_mode(0o640)).unwrap();
    start(&run, root, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::write(work.join("z"), "new").unwrap();
    fs::write(work.join("*"), "first").unwrap();
    fs::write(work.join("skip"), "matching").unwrap();
    fs::write(root.join("skip"), "matching").unwrap();
    let (a, b) = snapshot(&run).unwrap();
    apply(&run).unwrap();
    let patch = applied_diff(&run).unwrap();
    assert!(patch.contains("+first") && !patch.contains("matching"));
    fs::write(root.join("skip"), "user").unwrap();
    p.git(&["add", "skip"]);
    let inode = fs::metadata(root.join("*")).unwrap().ino();
    fs::set_permissions(root.join("z"), fs::Permissions::from_mode(0o600)).unwrap();
    assert!(rollback(&run).unwrap_err().message.contains("conflict"));
    assert_eq!(fs::metadata(root.join("*")).unwrap().ino(), inode);
    assert!(!run.join("apply.pending").exists());
    fs::set_permissions(root.join("z"), fs::Permissions::from_mode(0o640)).unwrap();
    rollback(&run).unwrap();
    assert!(!root.join("*").exists());
    assert_eq!(fs::read(root.join("z")).unwrap(), b"old");
    assert_eq!(fs::read(root.join("skip")).unwrap(), b"user");
    let child = p.run("child");
    branch(&run, &child, &a, &b).unwrap();
    assert_eq!(snapshot(&child).unwrap(), (a, b));
    discard(&run).unwrap();
    assert_eq!(publication_status(&run), "discarded");
}

#[test]
fn fork_restores_selected_files_and_keeps_original_baseline() {
    let p = Project::new();
    let run = p.run("source");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::write(work.join("file"), "first").unwrap();
    fs::write(run.join("artifacts/file"), "artifact").unwrap();
    let (a, b) = snapshot(&run).unwrap();
    fs::write(work.join("file"), "later").unwrap();
    let next = p.run("fork");
    branch(&run, &next, &a, &b).unwrap();
    assert_eq!(fs::read(next.join("artifacts/file")).unwrap(), b"artifact");
    assert!(diff(&run, Some((&a, ""))).unwrap().contains("+later"));
    discard(&run).unwrap();
    assert!(workspace(&run).is_err());
    assert!(diff(&next, None).unwrap().contains("+first"));
    assert_eq!(snapshot(&next).unwrap(), (a, b));
}

#[test]
fn symlinks_and_replaced_workspace_are_not_publication_targets() {
    let p = Project::new();
    let run = p.run("unsafe");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    fs::create_dir(work.join("dir")).unwrap();
    fs::write(work.join("dir/output"), "danger").unwrap();
    symlink(".git", p.0.join("dir")).unwrap();
    assert!(apply(&run).is_err());
    assert!(!p.0.join(".git/output").exists());
    fs::rename(&work, run.join("old")).unwrap();
    symlink(&p.0, &work).unwrap();
    assert!(discard(&run).is_err());
    assert!(p.0.join(".git").is_dir());
    fs::remove_file(&work).unwrap();
    init(&work, false).unwrap();
    assert!(discard(&run).is_err());
    assert!(work.is_dir());
}

#[test]
fn ordinary_subdirectory_diff_and_non_git_fallback() {
    let p = Project::new();
    let sub = Project(p.0.join("sub"));
    let run = sub.run("ordinary");
    start(&run, &sub.0, false).unwrap();
    fs::write(sub.0.join("new"), "visible").unwrap();
    fs::write(p.0.join("outside"), "hidden").unwrap();
    let patch = diff(&run, None).unwrap();
    assert!(patch.contains("+visible") && !patch.contains("hidden"));
    assert!(discard(&run).is_err());
    fs::remove_dir_all(p.0.join(".git")).unwrap();
    let run = p.run("plain");
    start(&run, &p.0, false).unwrap();
    assert_eq!(workspace(&run).unwrap(), p.0);
    assert!(diff(&run, None).is_err());
    let failed = p.run("isolated");
    assert!(start(&failed, &p.0, true).is_err());
    assert!(workspace(&failed).is_err());
}

#[test]
fn private_git_hooks_and_redirects_cannot_reach_the_original() {
    let p = Project::new();
    let run = p.run("private");
    start(&run, &p.0, true).unwrap();
    let work = workspace(&run).unwrap();
    let db = store(&run);
    fs::create_dir_all(db.join("hooks")).unwrap();
    let hook = db.join("hooks/reference-transaction");
    fs::write(&hook, "#!/bin/sh\ntouch hook-ran\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(work.join("new"), "agent").unwrap();
    snapshot(&run).unwrap();
    assert!(!db.join("hook-ran").exists());
    fs::rename(db.join("objects"), db.join("old")).unwrap();
    symlink(p.0.join(".git/objects"), db.join("objects")).unwrap();
    assert!(snapshot(&run).is_err());
    assert!(apply(&run).is_err());
    assert!(!p.0.join("new").exists());
    fs::remove_file(db.join("objects")).unwrap();
    fs::rename(db.join("old"), db.join("objects")).unwrap();
    fs::write(work.join(".git/HEAD"), "corrupt").unwrap();
    assert!(ensure_pending(&run).is_err());
}
