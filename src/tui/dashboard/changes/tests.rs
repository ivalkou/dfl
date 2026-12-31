use super::*;

const DIFF: &str = "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+first\ndiff --git a/b b/b\nnew file mode 100644\n@@ -0,0 +1 @@\n+second\n";

fn sample(diff: &str) -> Observation {
    Observation {
        steps: vec![(0, "root".into()), (1, "root/6:stmt:0".into())],
        patch: Arc::new(Patch::parse(diff.into())),
    }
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
    c.accept(Range::All, sample(DIFF));
    c
}

// A layout can take another tick if a stale worker was finishing. No Git
// observation should be necessary to switch files, resize or enter full view.
fn rendered(c: &mut Changes, height: usize, width: usize) -> String {
    let pane = Live::recorded(&[]);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        c.refresh(width, false);
        assert!(c.pending.is_none());
        let rows = c.lines(height, width, &pane);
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
fn graph_checkpoint_matches_only_the_selected_execution() {
    let mut c = screen();
    let first = "root/6:stmt:0/6:iter:1/6:stmt:0";
    let second = "root/6:stmt:0/6:iter:2/6:stmt:0";
    c.data.steps[1].1 = first.into();
    for selected in [None, Some(second)] {
        let summary = c.summary(selected);
        assert!(summary.contains("latest #1") && !summary.contains("selected #"));
    }
    c.data.steps.push((2, second.into()));
    assert!(c.summary(Some(second)).contains("selected #2"));
    assert!(c.summary(Some(first)).contains("selected #1"));
}

#[test]
fn checkpoint_navigation_includes_initial_and_rejects_stale_data() {
    let mut c = screen();
    assert!(c.summary(Some("root/6:stmt:0")).contains("selected #1"));
    let all = rendered(&mut c, 14, 88);
    for label in [
        "CHECKPOINTS",
        "All changes",
        "#0 Initial",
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
    c.key(&Key::Down);
    let live = c.lines(12, 72, &Live::recorded(&[])).join("\n");
    assert!(live.contains("Live since #1") && !live.contains("+first"));
    assert_eq!(c.selected_checkpoint(), None);
    c.key(&Key::Down);
    assert_eq!(c.selected_checkpoint(), Some(0));
    c.key(&Key::Enter);
    assert_eq!(c.selected_checkpoint(), Some(0));
    c.key(&Key::Esc);
    c.key(&Key::Down);
    assert_eq!(c.selected_checkpoint(), Some(1));
    c.accept(c.range, sample(DIFF));
    assert!(rendered(&mut c, 12, 80).contains("#0 → #1"));
    c.key(&Key::Up);
    c.accept(c.range, sample(""));
    let initial = rendered(&mut c, 12, 80);
    assert!(
        initial.contains("Initial snapshot") && initial.contains("+2") && initial.contains("-1")
    );
    c.key(&Key::Right);
    c.key(&Key::Enter);
    assert!(!c.fullscreen());
    c.key(&Key::Left);
    assert!(c.hints().contains("checkpoint"));
}

#[test]
fn unselected_checkpoint_failure_is_cached_without_replacing_the_view() {
    // The selected patch is available, but the new checkpoint has no journal.
    let mut c = Changes {
        run: Some(PathBuf::from(file!())),
        publication: Some("pending"),
        range: Range::Step(1),
        next: Some(Instant::now()),
        ..Default::default()
    };
    c.accept(c.range, sample(DIFF));
    c.key(&Key::Enter);
    c.key(&Key::Down);
    c.key(&Key::Enter);
    c.key(&Key::Down);
    let patch = c.data.patch.clone();
    let mut update = Observation {
        steps: c.data.steps.clone(),
        patch: patch.clone(),
    };
    update.steps.push((2, "root/6:stmt:1".into()));
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(c.range), rx));
    tx.send(update).unwrap();
    c.refresh(80, false);
    assert!(c.pending.is_none());
    assert!(c.waiting() || c.totals.contains_key(&2));
    assert!(rendered(&mut c, 4, 80).contains("+second"));
    assert!(Arc::ptr_eq(&patch, &c.data.patch));
    assert_eq!(c.selected_checkpoint(), Some(1));
    assert!(c.fullscreen());
    assert_eq!((c.file, c.scroll), (1, 1));
    c.key(&Key::Esc);
    let text = rendered(&mut c, 16, 80);
    let failed = text.lines().find(|line| line.contains("#2 ")).unwrap();
    let counts = failed.split('│').next().unwrap();
    assert!(
        counts.contains("Unavailable") && !counts.contains("+0"),
        "{text}"
    );
    assert!(c.totals.contains_key(&2));
    assert!(!c.totals.contains_key(&0));
    c.refresh(80, false);
    assert!(!c.waiting());
}

#[test]
fn late_failure_does_not_replace_a_successful_empty_checkpoint() {
    let mut c = screen();
    let (tx, rx) = mpsc::channel();
    c.counting = Some((1, rx));
    c.last_queued = 1;
    let checkpoint = |c: &mut Changes| {
        c.lines(14, 80, &Live::recorded(&[]))
            .into_iter()
            .find_map(|line| {
                let (left, _) = line.split_once('│')?;
                left.contains("#1 ").then(|| left.to_owned())
            })
            .unwrap()
    };
    assert!(checkpoint(&mut c).contains('…'));
    c.range = Range::Step(1);
    c.accept(c.range, sample(""));
    tx.send(Totals::Unavailable).unwrap();
    c.refresh(80, false);
    assert!(matches!(c.totals.get(&1), Some(Totals::Empty)));
    let row = checkpoint(&mut c);
    assert!(row.contains("No changes"), "{row}");
    assert!(!row.contains("+0") && !row.contains("-0"), "{row}");
    assert!(!row.contains('…') && !row.contains("Unavailable"), "{row}");
}

#[test]
fn empty_comparisons_show_no_changes_in_the_heading() {
    let mut c = screen();
    for (range, label) in [
        (Range::All, "All changes"),
        (Range::Live, "Live since #1"),
        (Range::Step(0), "#0 Initial"),
        (Range::Step(1), "#0 → #1"),
    ] {
        c.range = range;
        c.accept(range, sample(""));
        let heading = c.lines(1, 80, &Live::recorded(&[])).join("\n");
        assert!(
            heading.contains(&format!("{label}  ·  No changes")),
            "{heading}"
        );
        assert!(!heading.contains("0 files") && !heading.contains("+0 -0"));
    }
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
        c.accept(Range::All, sample(diff));
        assert!(!c.all_empty(), "{diff}");
        assert_eq!(c.all_summary(), Some(summary));
        assert!(c.summary(None).contains(summary));
        c.range = Range::Step(1);
        c.accept(c.range, sample(diff));
        let text = rendered(&mut c, 14, 88);
        assert!(text.lines().next().unwrap().contains(summary), "{text}");
        assert!(text.contains(preview), "{text}");
        let checkpoint = text
            .lines()
            .filter_map(|line| line.split_once('│').map(|(left, _)| left))
            .find(|left| left.contains("#1 "))
            .unwrap();
        let (_, counts) = summary.split_once("  ").unwrap();
        for count in counts.split_whitespace() {
            assert!(checkpoint.contains(count), "{text}");
        }
    }
}

#[test]
fn exit_check_requires_both_empty_diff_and_empty_file_list() {
    let mut c = screen();
    c.accept(Range::All, sample("unindexed diff\n"));
    assert!(!c.all_empty());
    assert_ne!(c.all_summary(), Some("No changes"));
    let text = c.lines(14, 88, &Live::recorded(&[])).join("\n");
    assert!(
        text.contains("Diff unavailable") && !text.contains("No changes"),
        "{text}"
    );

    let mut patch = Patch::parse(DIFF.into());
    patch.raw.clear();
    c.data.patch = Arc::new(patch);
    assert!(!c.all_empty());
}

#[test]
fn background_totals_leave_the_selected_diff_slot_free_and_stop_on_discard() {
    let mut c = screen();
    c.refresh(80, false);
    assert!(c.pending.is_none());
    assert!(c.waiting() || c.totals.contains_key(&1));
    c.key(&Key::Down);
    c.refresh(80, false);
    assert!(matches!(
        c.pending,
        Some((Request::Changes(Range::Live), _))
    ));
    c.publication = Some("discarded");
    c.refresh(80, false);
    assert!(!c.waiting());
    assert!(!rendered(&mut c, 14, 80).contains("#1"));
}

#[test]
fn direct_observation_never_schedules_checkpoint_comparisons() {
    // Even a synthetic observation with steps must not start a worker.
    let (tx, rx) = mpsc::channel();
    let mut c = Changes {
        run: Some(PathBuf::from(file!())),
        next: Some(Instant::now()),
        pending: Some((Request::Changes(Range::All), rx)),
        ..Default::default()
    };
    tx.send(sample(DIFF)).unwrap();
    c.refresh(80, false);
    assert!(!c.waiting());
    assert!(c.totals.is_empty());
}

#[test]
fn direct_files_resize_and_switch_while_layout_is_pending() {
    let mut c = screen();
    c.publication = None;
    assert!(c.hints().contains("file"));
    let pane = Live::recorded(&[]);
    c.lines(20, 120, &pane);
    assert!(c.waiting());
    c.key(&Key::Down);
    let narrow = rendered(&mut c, 12, 36);
    assert!(
        narrow.contains("+second") && !narrow.contains("+first") && !narrow.contains("CHECKPOINTS")
    );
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
    c.accept(
        Range::All,
        sample(&format!(
            "diff --git a/0 b/0\n@@ -1 +1 @@\n+inserted\n{DIFF}"
        )),
    );
    assert_eq!(c.file, 2);
    assert!(rendered(&mut c, 14, 80).contains("+second"));
    for size in 1..=8 {
        rendered(&mut c, size, size);
    }
}

#[test]
fn loading_another_range_does_not_replace_the_current_comparison() {
    let mut c = screen();
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(Range::Live), rx));
    c.refresh(80, false);
    assert!(c.waiting());
    tx.send(sample("")).unwrap();
    c.refresh(50, false);
    assert!(!c.waiting());
    assert!(c.summary(None).contains("2 files"));
}

#[test]
fn completion_hides_totals_until_a_post_invalidation_scan_finishes() {
    let mut c = screen();
    assert!(c.all_summary().unwrap().contains("2 files"));
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(c.range), rx));
    c.invalidate();
    assert_eq!(c.all_summary(), None);
    assert!(c.summary(None).is_empty());
    tx.send(sample(DIFF)).unwrap();
    c.refresh(80, false);
    assert!(c.pending.is_some());
    assert_eq!(c.all_summary(), None);
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(c.range), rx));
    tx.send(sample("")).unwrap();
    c.refresh(80, false);
    assert_eq!(c.all_summary(), Some("No changes"));
    assert!(c.all_empty());
}

#[test]
fn graph_observation_does_not_replace_fullscreen_changes() {
    for range in [Range::All, Range::Live, Range::Step(1)] {
        let mut c = screen();
        c.range = range;
        c.accept(range, sample(DIFF));
        c.key(&Key::Enter);
        c.key(&Key::Down);
        c.key(&Key::Enter);
        c.key(&Key::Down);
        let patch = c.data.patch.clone();
        c.invalidate();
        let (tx, rx) = mpsc::channel();
        c.pending = Some((Request::Graph, rx));
        c.next = Some(Instant::now());
        tx.send(sample("")).unwrap();
        c.refresh(0, false);
        assert!(c.summary(None).contains("Changes: No changes"));
        assert!(c.all_empty());
        assert!(Arc::ptr_eq(&patch, &c.data.patch));
        assert!(c.displayed == Some(range) && c.range == range);
        assert!(c.fullscreen());
        assert_eq!((c.file, c.scroll), (1, 1));
        c.invalidate();
        let (tx, rx) = mpsc::channel();
        c.pending = Some((Request::Changes(range), rx));
        c.next = Some(Instant::now());
        tx.send(sample(DIFF)).unwrap();
        assert!(rendered(&mut c, 4, 80).contains("+second"));
        assert_eq!((c.file, c.scroll), (1, 1));
    }
}

#[test]
fn resize_keeps_the_top_source_line_even_when_a_layout_is_superseded() {
    let mut c = screen();
    c.accept(c.range, sample("diff --git a/a b/a\n@@ -1 +1 @@\n+abcdefghijklmnopqrstuvwxyz0123456789\n+anchor\n+after\n+end\n"));
    c.key(&Key::Enter);
    c.key(&Key::Enter);
    rendered(&mut c, 4, 80);
    c.key(&Key::Down);
    c.key(&Key::Down);
    c.lines(4, 28, &Live::recorded(&[]));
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
    c.publication = Some("applied");
    assert_ne!(c.publication_label().unwrap(), pending);
    c.publication = Some("pending");
    c.auto_apply = Some(false);
    assert_ne!(c.publication_label().unwrap(), pending);
    c.publication = Some("discarded");
    c.refresh(80, false);
    assert!(!c.waiting());
    assert!(!rendered(&mut c, 14, 80).contains("+first"));
}

#[test]
fn unavailable_workspace_is_not_an_empty_patch() {
    let observation = Observation::read(Path::new(""), false, Range::All, None);
    assert_eq!(observation.patch.summary, "Diff unavailable");
    assert!(observation.patch.error.is_some());
    let mut c = screen();
    c.accept(Range::All, observation);
    assert!(!c.all_empty());
    assert_eq!(c.all_summary(), None);
    assert!(c.summary(None).contains("Changes: Diff unavailable"));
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
