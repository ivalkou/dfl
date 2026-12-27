use super::*;

const DIFF: &str = "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+first\ndiff --git a/b b/b\nnew file mode 100644\n@@ -0,0 +1 @@\n+second\n";

fn sample(diff: &str) -> Observation {
    Observation {
        steps: vec![(0, "root".into()), (1, "root/6:stmt:0".into())],
        patch: Arc::new(Patch::parse(diff.into())),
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
fn checkpoint_navigation_includes_initial_and_rejects_stale_data() {
    let mut c = screen();
    assert!(c.summary("root/stmt:0").contains("selected #1"));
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
    assert!(c.summary("").contains("2 files"));
}

#[test]
fn completion_hides_totals_until_a_post_invalidation_scan_finishes() {
    let mut c = screen();
    assert!(c.all_summary().unwrap().contains("2 files"));
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(c.range), rx));
    c.invalidate();
    assert_eq!(c.all_summary(), None);
    assert!(c.summary("").is_empty());
    tx.send(sample(DIFF)).unwrap();
    c.refresh(80, false);
    assert!(c.pending.is_some());
    assert_eq!(c.all_summary(), None);
    let (tx, rx) = mpsc::channel();
    c.pending = Some((Request::Changes(c.range), rx));
    tx.send(sample("")).unwrap();
    c.refresh(80, false);
    assert_eq!(c.all_summary(), Some("0 files  +0 -0"));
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
        assert!(c.summary("").contains("0 files"));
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
}
