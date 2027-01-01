use super::*;
use crate::tui::dashboard::Operation;

const DIFF: &str = "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+first\ndiff --git a/b b/b\nnew file mode 100644\n@@ -0,0 +1 @@\n+second\n";

fn sample(diff: &str) -> Arc<Patch> {
    Arc::new(Patch::parse(diff.into()))
}

#[test]
fn gate_fullscreen_keeps_navigation_keys_on_narrow_screens() {
    let mut changes = screen();
    changes.focus = Focus::Diff;
    for width in 24..=90 {
        let rows = changes.review_hints(width);
        assert!(rows.len() <= 3 && rows.iter().all(|s| console::visible_width(s) <= width));
        let text = rows.join(" ");
        for key in [
            "[3]/[Esc]",
            "[↑/↓]",
            "[Space]/[Backspace]",
            "[←/→]",
            "[Enter]",
        ] {
            assert!(text.contains(key), "{width}: {text}");
        }
    }
}

fn screen() -> Changes {
    let mut c = Changes {
        run: Some("test".into()),
        publication: Some("pending"),
        next: Some(Instant::now()),
        ..Default::default()
    };
    c.accept(sample(DIFF));
    c
}

// A layout can take another tick if a stale worker was finishing. No Git
// observation should be necessary to switch files, resize or enter full view.
fn rendered(c: &mut Changes, height: usize, width: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        c.refresh(width, false);
        assert!(c.pending.is_none());
        let rows = c.lines(height, width);
        assert!(rows.len() <= height);
        assert!(rows.iter().all(|l| console::visible_width(l) <= width));
        if !c.waiting() {
            return rows.join("\n");
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn isolated_changes_start_on_files_and_always_show_run_totals() {
    let mut c = screen();
    assert_eq!(c.summary(), "  ·  Changes: 2 files  +2 -1");
    let all = rendered(&mut c, 14, 88);
    for label in [
        "All changes",
        "FILES",
        "M a",
        "+1",
        "-1",
        "A b",
        "-0",
        "DIFF",
        "+first",
    ] {
        assert!(all.contains(label), "{all}");
    }
    assert!(!all.contains("CHECKPOINTS"));
    c.key(&Key::Down);
    let second = rendered(&mut c, 12, 72);
    assert!(second.contains("+second") && !second.contains("+first"));
    c.key(&Key::Enter);
    assert!(c.fullscreen());
    assert!(rendered(&mut c, 12, 72).contains("All changes  ·  2 files  +2 -1"));
    c.accept(sample(""));
    assert!(!c.fullscreen());
    let heading = c.lines(1, 80).join("\n");
    assert!(heading.contains("All changes  ·  No changes"), "{heading}");
    assert!(!heading.contains("0 files") && !heading.contains("+0 -0"));
}

#[test]
fn changes_with_zero_line_counts_remain_visible() {
    for (diff, summary, preview) in [
        (
            "diff --git a/img b/img\nBinary files a/img and b/img differ\n",
            "1 file  +0 -0",
            "Binary files",
        ),
        (
            "diff --git a/run b/run\nold mode 100644\nnew mode 100755\n",
            "1 file  +0 -0",
            "new mode 100755",
        ),
        // With --no-renames, moving an empty file is a deletion and an addition.
        (
            concat!(
                "diff --git a/old b/old\ndeleted file mode 100644\n",
                "diff --git a/new b/new\nnew file mode 100644\n",
            ),
            "2 files  +0 -0",
            "A new",
        ),
        (
            "diff --git a/a b/a\n@@ -0,0 +1 @@\n+only\n",
            "1 file  +1 -0",
            "+only",
        ),
        (
            "diff --git a/a b/a\n@@ -1 +0,0 @@\n-only\n",
            "1 file  +0 -1",
            "-only",
        ),
    ] {
        let mut c = screen();
        c.accept(sample(diff));
        assert!(!c.all_empty(), "{diff}");
        assert_eq!(c.all_summary(), Some(summary));
        assert!(c.summary().contains(summary));
        let text = rendered(&mut c, 14, 88);
        assert!(text.lines().next().unwrap().contains(summary), "{text}");
        assert!(text.contains(preview), "{text}");
    }
}

#[test]
fn exit_check_requires_both_empty_diff_and_empty_file_list() {
    let mut c = screen();
    c.accept(sample("unindexed diff\n"));
    assert!(!c.all_empty());
    assert_ne!(c.all_summary(), Some("No changes"));
    let text = c.lines(14, 88).join("\n");
    assert!(
        text.contains("Diff unavailable") && !text.contains("No changes"),
        "{text}"
    );

    let mut patch = Patch::parse(DIFF.into());
    patch.raw.clear();
    c.patch = Arc::new(patch);
    assert!(!c.all_empty());
}

#[test]
fn direct_files_resize_and_switch_while_layout_is_pending() {
    let mut c = screen();
    c.publication = None;
    assert!(c.hints().contains("file"));
    c.lines(20, 120);
    assert!(c.waiting());
    c.key(&Key::Down);
    let narrow = rendered(&mut c, 12, 36);
    assert!(narrow.contains("+second") && !narrow.contains("+first"));
    c.key(&Key::Enter);
    assert!(c.fullscreen());
    c.key(&Key::Left);
    assert!(rendered(&mut c, 4, 76).contains("-old"));
    c.key(&Key::Char(' '));
    assert_eq!(c.scroll, 2);
    assert!(rendered(&mut c, 4, 76).contains("+first"));
    c.key(&Key::Backspace);
    assert_eq!(c.scroll, 0);
    c.key(&Key::Right);
    assert!(rendered(&mut c, 8, 80).contains("+second"));
    c.key(&Key::Esc);
    assert!(!c.fullscreen());
    c.accept(sample(&format!(
        "diff --git a/0 b/0\n@@ -1 +1 @@\n+inserted\n{DIFF}"
    )));
    assert_eq!(c.file, 2);
    assert!(rendered(&mut c, 14, 80).contains("+second"));
    for size in 1..=8 {
        rendered(&mut c, size, size);
    }
}

#[test]
fn completion_hides_totals_until_a_post_invalidation_scan_finishes() {
    let mut c = screen();
    assert!(c.all_summary().unwrap().contains("2 files"));
    let (tx, rx) = mpsc::channel();
    c.pending = Some(rx);
    c.invalidate();
    assert_eq!(c.all_summary(), None);
    assert!(c.summary().is_empty());
    tx.send(sample(DIFF)).unwrap();
    c.refresh(80, false);
    assert!(c.pending.is_some());
    assert_eq!(c.all_summary(), None);
    let (tx, rx) = mpsc::channel();
    c.pending = Some(rx);
    tx.send(sample("")).unwrap();
    c.refresh(80, false);
    assert_eq!(c.all_summary(), Some("No changes"));
    assert!(c.all_empty());
}

#[test]
fn graph_and_changes_share_the_patch_and_preserve_file_selection() {
    let mut c = screen();
    c.key(&Key::Down);
    c.key(&Key::Enter);
    c.key(&Key::Down);
    let (tx, rx) = mpsc::channel();
    c.pending = Some(rx);
    tx.send(sample(DIFF)).unwrap();
    c.refresh(0, false);
    assert_eq!(c.summary(), "  ·  Changes: 2 files  +2 -1");
    assert!(rendered(&mut c, 4, 80).contains("+second"));
    assert!(c.fullscreen());
    assert_eq!((c.file, c.scroll), (1, 1));
}

#[test]
fn resize_keeps_the_top_source_line_even_when_a_layout_is_superseded() {
    let mut c = screen();
    c.accept(sample("diff --git a/a b/a\n@@ -1 +1 @@\n+abcdefghijklmnopqrstuvwxyz0123456789\n+anchor\n+after\n+end\n"));
    c.key(&Key::Enter);
    rendered(&mut c, 4, 80);
    c.key(&Key::Down);
    c.key(&Key::Down);
    c.lines(4, 28);
    assert!(c.waiting());
    for width in [16, 80] {
        let text = rendered(&mut c, 4, width);
        assert!(text.lines().nth(2).unwrap().contains("+anchor"), "{text}");
    }
}

#[test]
fn publication_is_independent_of_diff_and_policy() {
    let mut c = screen();
    c.auto_apply = Some(true);
    let pending = c.publication_label().unwrap();
    assert!(matches!(
        Operation::available(&c).as_slice(),
        [Operation::Apply, Operation::Discard]
    ));
    for status in ["applied", "rolled_back", "conflicted"] {
        c.publication = Some(status);
        assert_ne!(c.publication_label().unwrap(), pending);
        assert!(matches!(
            Operation::available(&c).as_slice(),
            [Operation::Discard]
        ));
    }
    c.publication = Some("pending");
    c.auto_apply = Some(false);
    assert_ne!(c.publication_label().unwrap(), pending);
    c.publication = Some("discarded");
    assert!(Operation::available(&c).is_empty());
    c.refresh(80, false);
    assert!(!c.waiting());
    assert!(!rendered(&mut c, 14, 80).contains("+first"));
}

#[test]
fn unavailable_workspace_is_not_an_empty_patch() {
    let patch = read_patch(Path::new(""), Arc::default());
    assert_eq!(patch.summary, "Diff unavailable");
    assert!(patch.error.is_some());
    let mut c = screen();
    c.accept(patch);
    assert!(!c.all_empty());
    assert_eq!(c.all_summary(), None);
    assert!(c.summary().contains("Changes: Diff unavailable"));
    let text = rendered(&mut c, 14, 88);
    assert!(
        text.lines().next().unwrap().contains("Diff unavailable"),
        "{text}"
    );
    assert!(
        text.contains("Unavailable") && !text.contains("No changes"),
        "{text}"
    );
}
