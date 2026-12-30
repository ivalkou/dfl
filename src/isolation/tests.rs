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
        fs::write(home.0.join("private-ignore"), "private/\n*.secret\n").unwrap();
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
    fs::write(root.join("tracked"), "conflict").unwrap();
    assert!(apply(&run).unwrap_err().message.contains("conflict"));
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
