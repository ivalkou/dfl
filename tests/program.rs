use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use dfl::ast::AgentSpec;
use dfl::interp::{
    run_program, run_program_from_file, run_program_with_prompt, AgentRunner, RunDirs,
};
use dfl::runner::{DryRunRunner, SubprocessRunner};
use dfl::{parse_program, Result};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("dfl-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockRunner {
    approve_on: Option<usize>,
    reviewer_calls: AtomicUsize,
}

impl MockRunner {
    fn new(approve_on: Option<usize>) -> Self {
        MockRunner {
            approve_on,
            reviewer_calls: AtomicUsize::new(0),
        }
    }
}

impl AgentRunner for MockRunner {
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        match agent.name.as_str() {
            "planner" => {
                fs::write(workspace.join("plan.md"), "# plan\n").expect("write plan");
            }
            "coder" => {
                fs::write(workspace.join("task.md"), "1. do\n").expect("write task");
                fs::create_dir_all(workspace.join("src")).expect("create src");
            }
            "reviewer" => {
                let calls = self.reviewer_calls.fetch_add(1, Ordering::SeqCst) + 1;
                let approved = self.approve_on.map(|n| calls >= n).unwrap_or(false);
                let status = if approved {
                    "STATUS: approved"
                } else {
                    "STATUS: changes-requested"
                };
                fs::write(workspace.join("review.md"), format!("{status}\nnotes\n"))
                    .expect("write review");
            }
            other => panic!("unexpected agent: {other}"),
        }
        Ok(())
    }
}

const LOOP_PROGRAM: &str = r#"
(dfl 1)

(agent planner
  :prompt "plan"
  :writes ("plan.md"))
(agent coder
  :prompt "code"
  :reads ("plan.md")
  :writes ("task.md" "src/"))
(agent reviewer
  :prompt "review"
  :reads ("plan.md" "task.md" "src/")
  :writes ("review.md"))

(run planner)
(until (approved? "review.md")
  :max 5
  (run coder)
  (run reviewer))
"#;

fn assert_described(program: &dfl::ast::Program, file: &str) {
    assert!(
        program
            .name
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty()),
        "{file}: missing non-empty :name"
    );
    assert!(
        program
            .description
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty()),
        "{file}: missing non-empty :description"
    );
}

#[test]
fn example_is_valid() {
    let source = include_str!("../examples/feature-with-review.dfl");
    let program = dfl::check_source(source).expect("example must validate");
    assert_eq!(program.agents.len(), 3);
    assert_described(&program, "feature-with-review.dfl");
    let build = include_str!("../examples/build.dfl");
    let program = dfl::check_source(build).expect("build example must validate");
    assert_described(&program, "build.dfl");
    let hello = include_str!("../examples/hello.dfl");
    let program = dfl::check_source(hello).expect("hello example must validate");
    assert_described(&program, "hello.dfl");
    let options = include_str!("../examples/file-options.dfl");
    let program = dfl::check_source(options).expect("file options example must validate");
    assert_described(&program, "file-options.dfl");
    let control = include_str!("../examples/control-flow.dfl");
    let program = dfl::check_source(control).expect("control flow example must validate");
    assert_described(&program, "control-flow.dfl");
    let external_prompt = include_str!("../examples/external-prompt.dfl");
    let program =
        dfl::check_source(external_prompt).expect("external prompt example must validate");
    assert_described(&program, "external-prompt.dfl");
    let run_file = include_str!("../examples/run-file.dfl");
    let program = dfl::check_source(run_file).expect("run-file example must validate");
    assert_described(&program, "run-file.dfl");
    let params = include_str!("../examples/params.dfl");
    let program = dfl::check_source(params).expect("params example must validate");
    assert_described(&program, "params.dfl");
    let parallel = include_str!("../examples/parallel.dfl");
    let program = dfl::check_source(parallel).expect("parallel example must validate");
    assert_described(&program, "parallel.dfl");
    let init = include_str!("../examples/init.dfl");
    let actions = dfl::config::parse_config(init).expect("init example must parse");
    dfl::config::evaluate(&actions).expect("init example must evaluate");
    let init_pi = include_str!("../examples/init.pi.dfl");
    let actions = dfl::config::parse_config(init_pi).expect("init.pi example must parse");
    dfl::config::evaluate(&actions).expect("init.pi example must evaluate");
}

#[test]
fn until_stops_when_approved() {
    let temp = TempDir::new("approved");
    let program = parse_program(LOOP_PROGRAM).unwrap();
    let mut runner = MockRunner::new(Some(2));
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn until_fails_when_limit_exhausted() {
    let temp = TempDir::new("limit");
    let source = LOOP_PROGRAM.replace(":max 5", ":max 2");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("limit"));
    assert_eq!(runner.reviewer_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn on_limit_runs_instead_of_error() {
    let temp = TempDir::new("on-limit");
    let source = LOOP_PROGRAM.replace(":max 5", ":max 2\n  :on-limit (log \"continue?\")");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls.load(Ordering::SeqCst), 2);
}

struct EmptyRunner;

impl AgentRunner for EmptyRunner {
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Ok(())
    }
}

#[test]
fn missing_declared_output_is_an_error() {
    let temp = TempDir::new("missing-output");
    let source = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ("out.md"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("out.md"));
}

#[test]
fn missing_declared_input_is_an_error() {
    let temp = TempDir::new("missing-input");
    let source = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ("missing.md") :writes ("out.md"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
    assert!(err.message.contains("missing.md"));
}

struct ArtifactRunner {
    run_dirs: Mutex<Option<RunDirs>>,
    calls: AtomicUsize,
}

impl AgentRunner for ArtifactRunner {
    fn configure_run(&self, dirs: &RunDirs) {
        *self.run_dirs.lock().unwrap() = Some(dirs.clone());
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        let dirs = self
            .run_dirs
            .lock()
            .unwrap()
            .clone()
            .expect("run dirs configured");
        match agent.name.as_str() {
            "planner" => {
                fs::write(dirs.artifacts_dir.join("plan.md"), "# plan\n").expect("write plan");
            }
            "coder" => {
                fs::write(dirs.artifacts_dir.join("review.md"), "STATUS: approved\n")
                    .expect("write review");
                fs::write(workspace.join("task.md"), "done\n").expect("write task");
            }
            other => panic!("unexpected agent: {other}"),
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

const ARTIFACT_PROGRAM: &str = r#"
(dfl 1)
(agent planner
  :prompt "plan"
  :writes ((artifact "plan.md")))
(agent coder
  :prompt "code"
  :reads ((artifact "plan.md"))
  :writes ((artifact "review.md") "task.md"))
(run planner)
(until (approved? (artifact "review.md"))
  :max 2
  (run coder))
"#;

#[test]
fn artifacts_are_run_scoped() {
    let temp = TempDir::new("artifacts");
    let program = parse_program(ARTIFACT_PROGRAM).unwrap();
    let mut first = ArtifactRunner {
        run_dirs: Mutex::new(None),
        calls: AtomicUsize::new(0),
    };
    run_program(&program, &temp.path, &mut first).unwrap();
    let first_dirs = first
        .run_dirs
        .lock()
        .unwrap()
        .clone()
        .expect("configured first");
    assert_eq!(first.calls.load(Ordering::SeqCst), 2);
    assert!(first_dirs.artifacts_dir.join("plan.md").exists());
    assert!(first_dirs.artifacts_dir.join("review.md").exists());
    assert!(temp.path.join("task.md").exists());
    assert_eq!(
        first_dirs.run_dir.parent().unwrap(),
        temp.path.join(".dfl/runs")
    );

    let mut second = ArtifactRunner {
        run_dirs: Mutex::new(None),
        calls: AtomicUsize::new(0),
    };
    run_program(&program, &temp.path, &mut second).unwrap();
    let second_dirs = second
        .run_dirs
        .lock()
        .unwrap()
        .clone()
        .expect("configured second");
    assert_ne!(first_dirs.run_dir, second_dirs.run_dir);
    assert!(first_dirs.artifacts_dir.join("review.md").exists());
    assert!(second_dirs.artifacts_dir.join("review.md").exists());
}

#[test]
fn stale_artifacts_do_not_satisfy_checks() {
    let temp = TempDir::new("stale-artifacts");
    fs::create_dir_all(temp.path.join(".dfl/artifacts")).unwrap();
    fs::write(
        temp.path.join(".dfl/artifacts/review.md"),
        "STATUS: approved\n",
    )
    .unwrap();
    fs::create_dir_all(temp.path.join(".dfl/runs/old/artifacts")).unwrap();
    fs::write(
        temp.path.join(".dfl/runs/old/artifacts/review.md"),
        "STATUS: approved\n",
    )
    .unwrap();

    let read_source = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ((artifact "review.md")))
        (run a)
    "#;
    let program = parse_program(read_source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
    assert!(err.message.contains("review.md"));

    let write_source = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ((artifact "review.md")))
        (run a)
    "#;
    let program = parse_program(write_source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("did not create declared output"));
    assert!(err.message.contains("review.md"));
}

#[test]
fn default_logs_live_inside_run_dir() {
    let temp = TempDir::new("default-logs");
    let source = r#"
        (dfl 1)
        (agent a
          :instructions "Follow the rules."
          :model ("provider/model" "high")
          :prompt "x"
          :writes ("out.md" "logdir.txt" "mode.txt" "instructions.txt" "model.txt" "thinking.txt"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let command = concat!(
        "printf ok > out.md; ",
        "printf '%s\\n' \"$DFL_LOG_DIR\" > logdir.txt; ",
        "printf '%s\\n' \"$DFL_MODE\" > mode.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_INSTRUCTIONS\" > instructions.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_MODEL\" > model.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_THINKING\" > thinking.txt"
    );
    let mut runner = SubprocessRunner::new(Some(command.into()), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    let run_dir = fs::read_dir(temp.path.join(".dfl/runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let logs_dir = run_dir.join("logs");
    assert!(logs_dir.join("run.jsonl").is_file());
    assert!(!temp.path.join(".dfl/logs").exists());
    let env_log_dir = fs::read_to_string(temp.path.join("logdir.txt")).unwrap();
    assert_eq!(Path::new(env_log_dir.trim()), logs_dir);
    assert_eq!(
        fs::read_to_string(temp.path.join("mode.txt"))
            .unwrap()
            .trim(),
        "agent"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("instructions.txt"))
            .unwrap()
            .trim(),
        "Follow the rules."
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("model.txt"))
            .unwrap()
            .trim(),
        "provider/model"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("thinking.txt"))
            .unwrap()
            .trim(),
        "high"
    );
    let run_json = fs::read_to_string(logs_dir.join("run.jsonl")).unwrap();
    assert!(run_json.contains("\"instructions\":\"Follow the rules.\""));
    assert!(run_json.contains("\"model\":\"provider/model\",\"thinking\":\"high\""));
}

#[test]
fn instructions_are_validated() {
    let empty = "(dfl 1)\n(agent a :prompt \"x\" :instructions \" \")\n(run a)\n";
    assert!(dfl::check_source(empty).is_err());
    let wrong_type = "(dfl 1)\n(agent a :prompt \"x\" :instructions #t)\n(run a)\n";
    assert!(parse_program(wrong_type).is_err());
    let program = parse_program(
        "(dfl 1)\n(agent a :prompt \"x\" :instructions \"Role\" :model (\"m\" \"max\"))\n(run a)\n",
    )
    .unwrap();
    assert_eq!(program.agents[0].instructions.as_deref(), Some("Role"));
    assert_eq!(
        program.agents[0].model.as_ref().map(|m| m.name.as_str()),
        Some("m")
    );
    assert_eq!(
        program.agents[0]
            .model
            .as_ref()
            .and_then(|m| m.thinking.as_deref()),
        Some("max")
    );

    for bad in [
        "(dfl 1)\n(agent a :prompt \"x\" :model \" \")\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :model (\"m\" \"ultra\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :model (\"m\" \"high\" \"extra\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :model ())\n(run a)\n",
    ] {
        assert!(dfl::check_source(bad).is_err(), "source: {bad}");
    }
    let wrong_type = "(dfl 1)\n(agent a :prompt \"x\" :model 3)\n(run a)\n";
    assert!(parse_program(wrong_type).is_err());
}

#[test]
fn generate_uses_the_same_agent_command_in_meta_mode() {
    let temp = TempDir::new("meta-mode");
    let source = r#"
        (dfl 1)
        (generate "run.dfl" "make a workflow")
    "#;
    let program = parse_program(source).unwrap();
    let command = "printf '(dfl 1)\n(log \"generated\")\n' > \"$DFL_META_TARGET\"; printf '%s\n' \"$DFL_MODE\" > meta_mode.txt; printf '%s\n' \"$DFL_META_PROMPT\" > meta_prompt.txt";
    let mut runner = SubprocessRunner::new(Some(command.into()), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(temp.path.join("run.dfl").is_file());
    assert_eq!(
        fs::read_to_string(temp.path.join("meta_mode.txt"))
            .unwrap()
            .trim(),
        "meta"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("meta_prompt.txt"))
            .unwrap()
            .trim(),
        "make a workflow"
    );
}

#[test]
fn artifact_paths_must_be_safe() {
    let bad_reads = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ((artifact "../review.md")))
        (run a)
    "#;
    assert!(dfl::check_source(bad_reads).is_err());
    let bad_expr = r#"
        (dfl 1)
        (if (exists? (artifact "/tmp/x"))
          (log "x"))
    "#;
    assert!(dfl::check_source(bad_expr).is_err());
    let bad_arity = r#"
        (dfl 1)
        (if (exists? (artifact "a" "b"))
          (log "x"))
    "#;
    assert!(dfl::check_source(bad_arity).is_err());
}

struct PromptRunner {
    dirs: Mutex<Option<RunDirs>>,
    prompts: Mutex<Vec<String>>,
}

impl AgentRunner for PromptRunner {
    fn configure_run(&self, dirs: &RunDirs) {
        *self.dirs.lock().unwrap() = Some(dirs.clone());
    }

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        let dirs = self
            .dirs
            .lock()
            .unwrap()
            .clone()
            .expect("run dirs configured");
        self.prompts.lock().unwrap().push(agent.prompt.clone());
        match agent.name.as_str() {
            "setup" => {
                fs::write(dirs.artifacts_dir.join("in.md"), "input\n").expect("write input");
            }
            "worker" => {
                fs::write(dirs.artifacts_dir.join("out.md"), "output\n").expect("write output");
            }
            other => panic!("unexpected agent: {other}"),
        }
        Ok(())
    }
}

#[test]
fn external_prompt_expands_in_agents_and_run_file() {
    let temp = TempDir::new("run-file");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
(dfl 1)
(agent worker
  :prompt "Child: {{prompt}}"
  :reads ((artifact "in.md"))
  :writes ((artifact "out.md")))
(run worker)
"#,
    )
    .unwrap();
    let source = r#"
(dfl 1)
(agent setup
  :prompt "setup"
  :writes ((artifact "in.md")))
(run setup)
(run-file "child.dfl" "do {{prompt}}")
"#;
    let program = parse_program(source).unwrap();
    let mut runner = PromptRunner {
        dirs: Mutex::new(None),
        prompts: Mutex::new(Vec::new()),
    };
    run_program_with_prompt(&program, &temp.path, &mut runner, Some("parent-task")).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec!["setup", "Child: do parent-task"]
    );
    let dirs = runner.dirs.lock().unwrap().clone().expect("configured");
    assert!(dirs.artifacts_dir.join("out.md").exists());
}

#[test]
fn missing_external_prompt_is_an_error() {
    let temp = TempDir::new("missing-prompt");
    let source = r#"
        (dfl 1)
        (agent a :prompt "Task: {{prompt}}")
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("external prompt"));
}

#[test]
fn run_file_rejects_bad_paths_and_cycles() {
    let bad_escape = r#"
        (dfl 1)
        (run-file "../other.dfl" "x")
    "#;
    assert!(dfl::check_source(bad_escape).is_err());
    let bad_ext = r#"
        (dfl 1)
        (run-file "other.txt" "x")
    "#;
    assert!(dfl::check_source(bad_ext).is_err());

    let temp = TempDir::new("run-file-cycle");
    fs::write(
        temp.path.join("cycle.dfl"),
        "(dfl 1)
(run-file \"cycle.dfl\" \"x\")
",
    )
    .unwrap();
    let source = fs::read_to_string(temp.path.join("cycle.dfl")).unwrap();
    let program = parse_program(&source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("recursive inclusion"));
}

struct ActionRunner {
    calls: AtomicUsize,
}

impl AgentRunner for ActionRunner {
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn root_self_include_is_rejected_before_reexecution() {
    let temp = TempDir::new("root-cycle");
    let source = r#"
        (dfl 1)
        (agent step :prompt "x")
        (run step)
        (run-file "root.dfl" "x")
    "#;
    let root = temp.path.join("root.dfl");
    fs::write(&root, source).unwrap();
    let program = parse_program(source).unwrap();
    let mut runner = ActionRunner {
        calls: AtomicUsize::new(0),
    };
    let err = run_program_from_file(&program, &temp.path, &mut runner, None, &root).unwrap_err();
    assert!(err.message.contains("recursive inclusion"));
    assert_eq!(runner.calls.load(Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[test]
fn symlink_escapes_are_rejected() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("symlink-escape");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "secret\n").unwrap();
    fs::write(outside.join("evil.dfl"), "(dfl 1)\n(log \"evil\")\n").unwrap();
    symlink(&outside, work.join("link")).unwrap();
    symlink(outside.join("evil.dfl"), work.join("alias.dfl")).unwrap();

    let predicate = r#"
        (dfl 1)
        (if (contains? "link/secret.md" "secret")
          (log "leak"))
    "#;
    let program = parse_program(predicate).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    let write_escape = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ("link/out.md"))
        (run a)
    "#;
    let program = parse_program(write_escape).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    let file_escape = r#"
        (dfl 1)
        (run-file "alias.dfl")
    "#;
    let program = parse_program(file_escape).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    let workspace_escape = r#"
        (dfl 1)
        (agent a :prompt "x" :workspace "link")
        (run a)
    "#;
    let program = parse_program(workspace_escape).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    let generate_escape = r#"
        (dfl 1)
        (generate "link/out.dfl" "x")
    "#;
    let program = parse_program(generate_escape).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    struct SymlinkArtifactRunner {
        dirs: Mutex<Option<RunDirs>>,
        target: PathBuf,
    }
    impl AgentRunner for SymlinkArtifactRunner {
        fn configure_run(&self, dirs: &RunDirs) {
            *self.dirs.lock().unwrap() = Some(dirs.clone());
        }
        fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
            let dirs = self.dirs.lock().unwrap().clone().expect("run dirs");
            std::os::unix::fs::symlink(&self.target, dirs.artifacts_dir.join("out.md"))
                .expect("create artifact symlink");
            Ok(())
        }
    }
    fs::write(outside.join("stolen.md"), "x").unwrap();
    let artifact_escape = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ((artifact "out.md")))
        (run a)
    "#;
    let program = parse_program(artifact_escape).unwrap();
    let mut runner = SymlinkArtifactRunner {
        dirs: Mutex::new(None),
        target: outside.join("stolen.md"),
    };
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );

    let run_root = temp.path.join("work2");
    let outside2 = temp.path.join("outside2");
    fs::create_dir_all(&run_root).unwrap();
    fs::create_dir_all(&outside2).unwrap();
    symlink(&outside2, run_root.join(".dfl")).unwrap();
    let run_dir_escape = "(dfl 1)\n(log \"x\")\n";
    let program = parse_program(run_dir_escape).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &run_root, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );
    assert_eq!(fs::read_dir(&outside2).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn default_log_symlink_escape_is_rejected() {
    let temp = TempDir::new("default-log-symlink");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let run_id = runner.run_id().expect("runner id").to_string();
    let run_dir = work.join(".dfl/runs").join(&run_id);
    fs::create_dir_all(&run_dir).unwrap();
    std::os::unix::fs::symlink(&outside, run_dir.join("logs")).unwrap();
    let program = parse_program("(dfl 1)\n(log \"x\")\n").unwrap();
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn file_log_run_dir_symlink_escape_is_rejected() {
    let temp = TempDir::new("file-log-run-dir-symlink");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    let root = work.join("logs");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let mut runner = SubprocessRunner::new(None, Some(root.clone())).confine_log_to(work.clone());
    let run_id = runner.run_id().expect("runner id").to_string();
    std::os::unix::fs::symlink(&outside, root.join(&run_id)).unwrap();
    let program = parse_program("(dfl 1)\n(log \"x\")\n").unwrap();
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(
        err.message.contains("outside"),
        "unexpected: {}",
        err.message
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn default_log_file_symlinks_are_rejected() {
    let cases: [(&str, Option<&str>, &str); 3] = [
        ("run.jsonl", None, "(dfl 1)\n(log \"x\")\n"),
        (
            "001-agent.jsonl",
            Some("true"),
            "(dfl 1)\n(agent a :prompt \"x\")\n(run a)\n",
        ),
        (
            "001-agent.stderr.log",
            Some("true"),
            "(dfl 1)\n(agent a :prompt \"x\")\n(run a)\n",
        ),
    ];
    for (index, (log_file, command, source)) in cases.into_iter().enumerate() {
        let temp = TempDir::new(&format!("log-file-symlink-{index}"));
        let work = temp.path.join("work");
        let outside = temp.path.join("outside");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let target = outside.join("target.txt");
        fs::write(&target, "safe").unwrap();
        let mut runner = SubprocessRunner::new(command.map(str::to_string), None);
        let run_id = runner.run_id().expect("runner id").to_string();
        let logs_dir = work.join(".dfl/runs").join(&run_id).join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        std::os::unix::fs::symlink(&target, logs_dir.join(log_file)).unwrap();
        let program = parse_program(source).unwrap();
        let err = run_program(&program, &work, &mut runner).unwrap_err();
        assert!(
            err.message.contains("failed to create log"),
            "case {log_file}: unexpected {}",
            err.message
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "safe");
    }
}

#[cfg(unix)]
#[test]
fn file_log_symlink_escape_is_rejected() {
    let temp = TempDir::new("file-log-symlink");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, work.join("logs")).unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("filelog.dfl");
    fs::write(&program, "(dfl 1 :log-dir \"logs\")\n(log \"x\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--workspace")
        .arg(&work)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("outside"), "unexpected stderr: {stderr}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn tilde_paths_are_rejected() {
    for source in [
        r#"(dfl 1)
            (agent a :prompt "x" :reads ("~/in.md"))
            (run a)"#,
        r#"(dfl 1)
            (agent a :prompt "x" :writes ((artifact "~/out.md")))
            (run a)"#,
        r#"(dfl 1)
            (if (exists? (artifact "~/x"))
              (log "x"))"#,
        r#"(dfl 1 :workspace "~/work")
            (log "x")"#,
    ] {
        assert!(dfl::check_source(source).is_err(), "source: {source}");
    }

    let source = "(dfl 1)\n(if (exists? \"~/x\") (log \"x\"))\n";
    let temp = TempDir::new("tilde-runtime");
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("relative"),
        "unexpected: {}",
        err.message
    );
}

#[test]
fn run_log_starts_before_statements_and_prestep_failures() {
    let temp = TempDir::new("log-start");
    let program = parse_program("(dfl 1)\n(log \"only\")\n").unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    let run_dir = fs::read_dir(temp.path.join(".dfl/runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(log.contains("\"type\":\"run_start\""));

    let temp_fail = TempDir::new("log-start-fail");
    let source = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ("missing.md"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let err = run_program(&program, &temp_fail.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
    let run_dir = fs::read_dir(temp_fail.path.join(".dfl/runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(log.contains("\"type\":\"run_start\""));
    assert!(!log.contains("step_start"));
}

#[test]
fn run_file_depth_limit_is_enforced() {
    let temp = TempDir::new("run-file-depth");
    for i in 0..=16 {
        let content = if i == 16 {
            "(dfl 1)\n(log \"deep\")\n".to_string()
        } else {
            format!("(dfl 1)\n(run-file \"d{}.dfl\" \"x\")\n", i + 1)
        };
        fs::write(temp.path.join(format!("d{i}.dfl")), content).unwrap();
    }
    let root_path = temp.path.join("d0.dfl");
    let source = fs::read_to_string(&root_path).unwrap();
    let program = parse_program(&source).unwrap();
    let mut runner = EmptyRunner;
    run_program_from_file(&program, &temp.path, &mut runner, None, &root_path).unwrap();

    fs::write(temp.path.join("d17.dfl"), "(dfl 1)\n(log \"too deep\")\n").unwrap();
    fs::write(
        temp.path.join("d16.dfl"),
        "(dfl 1)\n(run-file \"d17.dfl\" \"x\")\n",
    )
    .unwrap();
    let err =
        run_program_from_file(&program, &temp.path, &mut runner, None, &root_path).unwrap_err();
    assert!(err.message.contains("nesting depth limit"));
}

#[test]
fn relative_workspace_artifact_predicates_work() {
    let cwd = std::env::current_dir().unwrap();
    let rel = PathBuf::from(format!(
        "target/dfl-test-relative-{}-artifacts",
        std::process::id()
    ));
    let abs = cwd.join(&rel);
    let _ = fs::remove_dir_all(&abs);
    fs::create_dir_all(&abs).unwrap();
    let source = r#"
        (dfl 1)
        (agent coder
          :prompt "x"
          :writes ((artifact "review.md")))
        (run coder)
        (until (approved? (artifact "review.md"))
          :max 1
          (log "check"))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = ArtifactRunner {
        run_dirs: Mutex::new(None),
        calls: AtomicUsize::new(0),
    };
    let result = run_program(&program, &rel, &mut runner);
    let _ = fs::remove_dir_all(&abs);
    result.unwrap();
}

#[test]
fn predicates_support_or_string_append_and_short_circuit() {
    let temp = TempDir::new("predicates");
    fs::write(temp.path.join("public.md"), "STATUS: approved\nnotes\n").unwrap();
    let source = r#"
        (dfl 1)
        (agent trap :prompt "x" :writes ("never.md"))
        (if (and #t (contains? "public.md" (string-append "STAT" "US")))
          (log "ok")
          (run trap))
        (if (or (exists? "missing.md") (approved? "public.md"))
          (log "ok")
          (run trap))
        (if (not (or #f (exists? "missing.md")))
          (log "ok")
          (run trap))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[test]
fn dry_run_checks_reads_but_not_writes() {
    let temp = TempDir::new("dry-run");
    let source = r#"
        (dfl 1)
        (agent a
          :prompt "x"
          :writes ("out.md"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = DryRunRunner::default();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(!temp.path.join("out.md").exists());

    let missing_read = r#"
        (dfl 1)
        (agent a
          :prompt "x"
          :reads ("missing.md")
          :writes ("out.md"))
        (run a)
    "#;
    let program = parse_program(missing_read).unwrap();
    let mut runner = DryRunRunner::default();
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
}

#[cfg(unix)]
fn write_executable(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(path, content).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
#[test]
fn native_pi_adapter_runs_agent_and_meta() {
    let temp = TempDir::new("native-pi");
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
{
  printf 'MODE=%s\n' "$DFL_MODE"
  printf 'ARGS=%s\n' "$*"
} >> "__ARGS__"
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
if [ "$DFL_MODE" = "meta" ]; then
  printf '(dfl 1)\n(log "generated")\n' > "$DFL_META_TARGET"
else
  printf ok > out.md
fi
printf '%s\n' '{"type":"tool_execution_end","toolName":"read","isError":false}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("__ARGS__", &args_file.display().to_string());
    write_executable(&stub, &script);

    let agent_program = parse_program(
        r#"
            (dfl 1)
            (agent worker
              :instructions "You are a careful worker."
              :model ("provider/model" "high")
              :prompt "do task"
              :tools ("read" "write")
              :writes ("out.md"))
            (run worker)
        "#,
    )
    .unwrap();
    let tokens = vec![stub.display().to_string()];
    let mut runner = SubprocessRunner::pi(tokens.clone(), None).unwrap();
    run_program(&agent_program, &temp.path, &mut runner).unwrap();
    assert!(temp.path.join("out.md").exists());
    let args = fs::read_to_string(&args_file).unwrap();
    assert!(args.contains("MODE=agent"));
    assert!(args.contains("--mode json --no-session"));
    assert!(args.contains("--append-system-prompt"));
    assert!(args.contains("You are a careful worker."));
    assert!(args.contains("--tools read,write"));
    assert!(args.contains("--no-mcp"));
    assert!(args.contains("--model provider/model"));
    assert!(args.contains("--thinking high"));
    assert!(args.contains("do task"));

    let meta_program = parse_program(
        r#"
            (dfl 1)
            (generate "run.dfl" "{{prompt}}")
        "#,
    )
    .unwrap();
    let mut meta_runner = SubprocessRunner::pi(tokens, None).unwrap();
    run_program_with_prompt(&meta_program, &temp.path, &mut meta_runner, Some("")).unwrap();
    assert!(temp.path.join("run.dfl").exists());
    let args = fs::read_to_string(&args_file).unwrap();
    assert!(args.contains("MODE=meta"));
    assert!(args.contains("--tools read,write,edit,grep,find,ls"));
    assert!(args
        .contains("--no-mcp --no-skills --no-context-files --no-extensions --no-prompt-templates"));
    assert!(args.contains("DFL Meta-Agent"));
    assert!(args.contains("DFL Language Specification"));
    assert!(args.contains("Task:"));

    let logs_root = temp.path.join(".dfl/runs");
    let run_dir = fs::read_dir(&logs_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("logs/001-agent.jsonl").is_file())
        .expect("agent step log");
    let step_log = fs::read_to_string(run_dir.join("logs/001-agent.jsonl")).unwrap();
    assert!(step_log.contains("message_end"));
}

#[cfg(unix)]
#[test]
fn cli_pi_adapter_and_pi_command_override() {
    let temp = TempDir::new("cli-pi-adapter");
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' "$*" >> "__ARGS__"
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
printf ok > out.md
"#
    .replace("__ARGS__", &args_file.display().to_string());
    write_executable(&stub, &script);
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent writer
              :prompt "x"
              :writes ("out.md"))
            (run writer)
        "#,
    )
    .unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"false\")\n",
    )
    .unwrap();
    let logs = temp.path.join("logs");

    let cli_override = format!("{} --offline", stub.display());
    let env_override = format!("{} --no-approve", stub.display());
    let run = |extra_args: &[&str], env_pi: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
        command
            .arg("run")
            .arg(&program)
            .arg("--config")
            .arg(&config)
            .arg("--workspace")
            .arg(&temp.path)
            .arg("--log-dir")
            .arg(&logs);
        for arg in extra_args {
            command.arg(arg);
        }
        command
            .env_remove("DFL_ADAPTER")
            .env_remove("DFL_AGENT_CMD")
            .env_remove("DFL_LOG_DIR")
            .env_remove("PI_BIN")
            .env_remove("DFL_PI_CMD");
        if let Some(value) = env_pi {
            command.env("DFL_PI_CMD", value);
        }
        command.output().unwrap()
    };

    let output = run(&["--pi-command", &cli_override], Some(&env_override));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(&args_file).unwrap();
    assert!(args.contains("--offline"));
    assert!(!args.contains("--no-approve"));

    let _ = fs::remove_file(temp.path.join("out.md"));
    let output = run(&[], Some(&env_override));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(&args_file).unwrap();
    assert!(args.contains("--no-approve"));

    let fallback_config = temp.path.join("fallback.dfl");
    fs::write(&fallback_config, "(dfl 1)\n(set :adapter \"pi\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&fallback_config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--log-dir")
        .arg(&logs)
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_AGENT_CMD")
        .env_remove("DFL_LOG_DIR")
        .env_remove("DFL_PI_CMD")
        .env("PI_BIN", &stub)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_rejects_unknown_adapter() {
    let temp = TempDir::new("unknown-adapter");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :adapter \"bogus\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(log \"x\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .env_remove("DFL_ADAPTER")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown agent adapter 'bogus'"),
        "unexpected stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn agent_vars_config_defaults_merge_and_inherit_run_file() {
    let temp = TempDir::new("agent-vars-config");
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
if [ "$DFL_MODE" = "meta" ]; then
  printf 'meta|' >> "__ARGS__"
  printf '%s' "$*" | tr '\n' ' ' >> "__ARGS__"
  printf '\n' >> "__ARGS__"
  printf '(dfl 1)\n(log "generated")\n' > "$DFL_META_TARGET"
  printf '%s\n' '{"type":"agent_settled","aborted":false}'
  exit 0
fi
printf '%s|' "$DFL_AGENT_NAME" >> "__ARGS__"
printf '%s' "$*" | tr '\n' ' ' >> "__ARGS__"
printf '\n' >> "__ARGS__"
printf ok > a.md
printf ok > b.md
printf ok > c.md
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("__ARGS__", &args_file.display().to_string());
    write_executable(&stub, &script);
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        format!(
            "(dfl 1)\n(set :adapter \"pi\" :pi-command \"{}\" :pi-flags (\"--no-approve\"))\n(set :models (global \"global/model\"))\n(set :models (large \"provider/large\" \"high\"))\n(set :agent-vars (model \"global\" thinking \"low\"))\n(set :meta-vars (model \"large\" thinking \"low\"))\n",
            stub.display()
        ),
    )
    .unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent a :prompt "x" :writes ("a.md"))
            (agent b :prompt "y" :model ("large" "max") :writes ("b.md"))
            (agent c :prompt "z" :model "large" :writes ("c.md"))
            (run a)
            (run b)
            (run c)
        "#,
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(
        &parent,
        "(dfl 1)\n(run-file \"child.dfl\" \"x\")\n(generate \"meta.dfl\" \"make\")\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&parent)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--log-dir")
        .arg(temp.path.join("logs"))
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_PI_CMD")
        .env_remove("PI_BIN")
        .env_remove("DFL_AGENT_CMD")
        .env_remove("DFL_LOG_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(&args_file).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines.len(), 4, "args: {args}");
    assert!(lines[0].starts_with("a|"));
    assert!(lines[0].contains("--no-approve"));
    assert!(lines[0].contains("--model global/model"));
    assert!(lines[0].contains("--thinking low"));
    assert!(lines[1].starts_with("b|"));
    assert!(lines[1].contains("--no-approve"));
    assert!(lines[1].contains("--model provider/large"));
    assert!(lines[1].contains("--thinking max"));
    assert!(lines[2].starts_with("c|"));
    assert!(lines[2].contains("--no-approve"));
    assert!(lines[2].contains("--model provider/large"));
    assert!(lines[2].contains("--thinking high"));
    assert!(lines[3].starts_with("meta|"));
    assert!(lines[3].contains("--no-approve"));
    assert!(lines[3].contains("--model provider/large"));
    assert!(lines[3].contains("--thinking low"));
    assert!(temp.path.join("meta.dfl").is_file());

    assert!(
        dfl::config::parse_config("(dfl 1)\n(set :agent-vars (thinking \"ultra\"))\n").is_err()
    );
    assert!(dfl::config::parse_config("(dfl 1)\n(set :models (bad \"m\" \"ultra\"))\n").is_err());
    let actions = dfl::config::parse_config(
        "(dfl 1)\n(set :models (default \"m\") :agent-vars (model \"missing\"))\n",
    )
    .unwrap();
    assert!(dfl::config::evaluate(&actions).is_err());
}

#[cfg(unix)]
#[test]
fn unknown_model_profile_is_rejected() {
    let temp = TempDir::new("unknown-model-profile");
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :models (default \"provider/model\"))\n",
    )
    .unwrap();
    let program = temp.path.join("program.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :prompt \"x\" :model (\"missing\" \"high\"))\n(run a)\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown model profile 'missing'"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn context_and_tool_controls_map_to_pi_args() {
    let temp = TempDir::new("pi-context-tools");
    fs::create_dir_all(temp.path.join("skill-a")).unwrap();
    fs::create_dir_all(temp.path.join("skill-b")).unwrap();
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s:%s%s%s|' "$DFL_AGENT_NAME" "$DFL_AGENT_TOOLS_SET" "$DFL_AGENT_MCP_SET" "$DFL_AGENT_SKILLS_SET" >> "__ARGS__"
printf '%s' "$*" | tr '\n' ' ' >> "__ARGS__"
printf '\n' >> "__ARGS__"
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("__ARGS__", &args_file.display().to_string());
    write_executable(&stub, &script);
    let program = parse_program(
        r#"
            (dfl 1)
            (agent full
              :system-prompt "SYS"
              :instructions "INS"
              :tools ("read" "grep")
              :exclude-tools ("bash" "mcp__*")
              :mcp ("docs")
              :skills ("skill-a" "skill-b")
              :pi-flags ("--no-approve" "--offline")
              :prompt "task")
            (agent plain :prompt "plain")
            (agent none
              :tools ()
              :mcp ()
              :skills ()
              :prompt "none")
            (agent mcp_only :mcp ("docs") :prompt "mcp")
            (agent mcp_hyphen :mcp ("my-server") :prompt "mcp-hyphen")
            (run full)
            (run plain)
            (run none)
            (run mcp_only)
            (run mcp_hyphen)
        "#,
    )
    .unwrap();
    let tokens = vec![stub.display().to_string()];
    let mut runner = SubprocessRunner::pi(tokens, None).unwrap();
    run_program(&program, &temp.path, &mut runner).unwrap();
    let args = fs::read_to_string(&args_file).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines.len(), 5, "args: {args}");
    let full = lines[0];
    assert!(full.starts_with("full:111|"));
    assert!(full.contains("--no-approve --offline"));
    assert!(full.contains("--system-prompt SYS"));
    assert!(full.contains("--append-system-prompt INS"));
    assert!(full.contains("--tools read,grep,codemode,tool_search,mcp__docs__*"));
    assert!(full.contains("--exclude-tools bash,mcp__*"));
    assert!(full.contains("--no-skills"));
    assert!(full.contains(&format!("--skill {}", temp.path.join("skill-a").display())));
    assert!(full.contains(&format!("--skill {}", temp.path.join("skill-b").display())));
    assert!(!full.contains("--no-mcp"));

    let plain = lines[1];
    assert!(plain.starts_with("plain:000|"));
    assert!(plain.contains("--no-mcp"));
    assert!(!plain.contains("--no-tools"));
    assert!(!plain.contains("--no-skills"));

    let none = lines[2];
    assert!(none.starts_with("none:111|"));
    assert!(none.contains("--no-tools"));
    assert!(none.contains("--no-mcp"));
    assert!(none.contains("--no-skills"));
    assert!(!none.contains("--tools "));

    let mcp_only = lines[3];
    assert!(mcp_only.starts_with("mcp_only:010|"));
    assert!(mcp_only.contains("--tools read,bash,edit,write,codemode,tool_search,mcp__docs__*"));
    assert!(!mcp_only.contains("--no-mcp"));
    assert!(!mcp_only.contains("--no-skills"));

    let mcp_hyphen = lines[4];
    assert!(mcp_hyphen.starts_with("mcp_hyphen:010|"));
    assert!(mcp_hyphen.contains("mcp__my_server__*"));
    assert!(!mcp_hyphen.contains("mcp__my-server__*"));
    let run_log = temp
        .path
        .join(".dfl/runs")
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path().join("logs/run.jsonl"))
        .find(|path| path.is_file())
        .expect("run log");
    let run_json = fs::read_to_string(run_log).unwrap();
    assert!(run_json.contains("\"tools\":null"), "run.jsonl: {run_json}");
    assert!(run_json.contains("\"tools\":[]"), "run.jsonl: {run_json}");
    assert!(run_json.contains("\"mcp\":null"), "run.jsonl: {run_json}");
    assert!(run_json.contains("\"mcp\":[]"), "run.jsonl: {run_json}");
    assert!(
        run_json.contains("\"skills\":null"),
        "run.jsonl: {run_json}"
    );
    assert!(run_json.contains("\"skills\":[]"), "run.jsonl: {run_json}");
}

#[test]
fn context_and_tool_options_are_validated() {
    for bad in [
        "(dfl 1)\n(agent a :prompt \"x\" :system-prompt \" \")\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp (\"bad name\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp (\"mcp*\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp (\"my-server\" \"my_server\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :tools () :mcp (\"docs\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp () :tools (\"mcp__docs__*\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :tools (\"+codemode\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :exclude-tools (\"-write\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp (\"docs\") :pi-flags (\"--no-extensions\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :skills (\"../secret\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"--mode\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"--list-models\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"--skill\" \"x\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"--provider\"))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :exclude-tools (\"\"))\n(run a)\n",
    ] {
        assert!(dfl::check_source(bad).is_err(), "source: {bad}");
    }
    for bad_type in [
        "(dfl 1)\n(agent a :prompt \"x\" :tools \"read\")\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :mcp #t)\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :skills (\"a\" 3))\n(run a)\n",
        "(dfl 1)\n(agent a :prompt \"x\" :pi-flags (\"--x\" 3))\n(run a)\n",
    ] {
        assert!(parse_program(bad_type).is_err(), "source: {bad_type}");
    }
}

#[test]
fn missing_skill_path_is_reported() {
    let temp = TempDir::new("missing-skill");
    let program =
        parse_program("(dfl 1)\n(agent a :prompt \"x\" :skills (\"missing-skill\"))\n(run a)\n")
            .unwrap();
    let mut runner = dfl::interp::NoopRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message
            .contains("skill path 'missing-skill' does not exist"),
        "error: {}",
        err.message
    );
}

#[cfg(unix)]
#[test]
fn pi_adapter_rejects_invalid_jsonl() {
    let temp = TempDir::new("pi-jsonl");
    let stub = temp.path.join("fake-pi");
    let program = parse_program("(dfl 1)\n(agent a :prompt \"x\")\n(run a)\n").unwrap();

    let session = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
"#;
    let cases: Vec<(String, &str)> = vec![
        ("#!/bin/sh\nexit 0\n".to_string(), "no JSONL events"),
        (
            "#!/bin/sh\nprintf 'not-json\\n'\n".to_string(),
            "invalid JSONL record at line 1",
        ),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"session\",\"version\":03}}'\n"
            ),
            "invalid JSONL record at line 2",
        ),
        (session.to_string(), "no terminal agent_settled event"),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"agent_end\",\"messages\":[],\"willRetry\":false}}'\n"
            ),
            "no terminal agent_settled event",
        ),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":true}}'\n"
            ),
            "aborted",
        ),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\nprintf '%s\\n' '{{\"type\":\"agent_start\"}}'\n"
            ),
            "record after agent_settled",
        ),
        (
            format!(
                "{session}printf '%s' '{{\"type\":\"agent_settled\",\"aborted\":false}}'"
            ),
            "does not end with LF",
        ),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":\"no\"}}'\n"
            ),
            "no boolean aborted",
        ),
        (
            format!(
                "{session}printf '%s\\n' '{{\"type\":\"agent_settled\"}}'\n"
            ),
            "no boolean aborted",
        ),
    ];
    for (script, expected) in cases {
        write_executable(&stub, &script);
        let mut runner = SubprocessRunner::pi(vec![stub.display().to_string()], None).unwrap();
        let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
        assert!(err.message.contains(expected), "error: {}", err.message);
    }
}

#[cfg(unix)]
#[test]
fn dry_run_validates_pi_command() {
    let temp = TempDir::new("dry-run-pi-command");
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(log \"x\")\n").unwrap();
    for (command, expected) in [
        ("pi 'unterminated", "unterminated"),
        ("pi --help", "unsupported pi flag '--help'"),
        ("pi --list-models", "unsupported pi flag '--list-models'"),
    ] {
        let config = temp.path.join("init.dfl");
        fs::write(
            &config,
            format!("(dfl 1)\n(set :adapter \"pi\" :pi-command \"{command}\")\n"),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg("run")
            .arg(&program)
            .arg("--config")
            .arg(&config)
            .arg("--dry-run")
            .env_remove("DFL_ADAPTER")
            .env_remove("DFL_PI_CMD")
            .env_remove("PI_BIN")
            .output()
            .unwrap();
        assert!(!output.status.success(), "command: {command}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "stderr: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn dry_run_renders_effective_pi_argv() {
    let temp = TempDir::new("dry-run-argv");
    fs::create_dir_all(temp.path.join("skill-a")).unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent a
              :system-prompt "SYS"
              :instructions "INS"
              :mcp ("docs")
              :skills ("skill-a")
              :pi-flags ("--no-approve")
              :model ("provider/model" "high")
              :prompt "do")
            (run a)
            (generate "out.dfl" "make")
        "#,
    )
    .unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --offline\")\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--dry-run")
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_PI_CMD")
        .env_remove("PI_BIN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected_agent = format!(
        "pi argv: pi --offline --no-approve --mode json --no-session --system-prompt <elided> --append-system-prompt <elided> --tools read,bash,edit,write,codemode,tool_search,mcp__docs__* --no-skills --skill {} --model provider/model --thinking high -- <prompt>",
        temp.path.join("skill-a").display()
    );
    assert!(stdout.contains(&expected_agent), "stdout: {stdout}");
    let agent_argv = stdout
        .lines()
        .find(|line| line.contains("--system-prompt <elided>"))
        .expect("agent argv line");
    assert!(!agent_argv.contains("SYS"), "argv: {agent_argv}");
    assert!(!agent_argv.contains("INS"), "argv: {agent_argv}");
    assert!(
        stdout.contains(
            "pi argv: pi --offline --mode json --no-session --tools read,write,edit,grep,find,ls --no-mcp --no-skills --no-context-files --no-extensions --no-prompt-templates --append-system-prompt <elided> --append-system-prompt <elided> -- <prompt>"
        ),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn provider_flag_requires_model_in_dry_run() {
    let temp = TempDir::new("provider-model");
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a :prompt \"do\")\n(run a)\n").unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --provider anthropic\")\n",
    )
    .unwrap();
    let run = |config: &Path| {
        Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg("run")
            .arg(&program)
            .arg("--config")
            .arg(config)
            .arg("--workspace")
            .arg(&temp.path)
            .arg("--dry-run")
            .env_remove("DFL_ADAPTER")
            .env_remove("DFL_PI_CMD")
            .env_remove("PI_BIN")
            .output()
            .unwrap()
    };
    let output = run(&config);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--provider requires a model"),
        "stderr: {stderr}"
    );

    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --provider anthropic\" :agent-vars (model \"claude\"))\n",
    )
    .unwrap();
    let output = run(&config);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "pi argv: pi --provider anthropic --mode json --no-session --no-mcp --model claude -- <prompt>"
        ),
        "stdout: {stdout}"
    );

    // No provider flag: a system prompt literally equal to "--provider" is not a flag.
    fs::write(
        &program,
        "(dfl 1)\n(agent a :system-prompt \"--provider\" :prompt \"do\")\n(run a)\n",
    )
    .unwrap();
    fs::write(&config, "(dfl 1)\n(set :adapter \"pi\")\n").unwrap();
    let output = run(&config);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Meta path also requires a model when --provider is configured.
    let meta_program = temp.path.join("meta-task.dfl");
    fs::write(&meta_program, "(dfl 1)\n(generate \"out.dfl\" \"make\")\n").unwrap();
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --provider anthropic\")\n",
    )
    .unwrap();
    let meta_run = |config: &Path| {
        Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg("run")
            .arg(&meta_program)
            .arg("--config")
            .arg(config)
            .arg("--workspace")
            .arg(&temp.path)
            .arg("--dry-run")
            .env_remove("DFL_ADAPTER")
            .env_remove("DFL_PI_CMD")
            .env_remove("PI_BIN")
            .output()
            .unwrap()
    };
    let output = meta_run(&config);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("meta-agent: --provider requires a model"),
        "stderr: {stderr}"
    );
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --provider anthropic\" :meta-vars (model \"claude\"))\n",
    )
    .unwrap();
    let output = meta_run(&config);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--provider anthropic") && stdout.contains("--model claude"),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn mcp_with_no_extensions_is_rejected() {
    let temp = TempDir::new("mcp-no-extensions");
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :mcp (\"docs\") :prompt \"do\")\n(run a)\n",
    )
    .unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-flags (\"--no-extensions\"))\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--dry-run")
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_PI_CMD")
        .env_remove("PI_BIN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("MCP cannot be combined with --no-extensions/-ne"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn cli_flags_env_and_config_precedence() {
    let temp = TempDir::new("cli-precedence");
    let config_ws = temp.path.join("config-ws");
    let cli_ws = temp.path.join("cli-ws");
    fs::create_dir_all(&config_ws).unwrap();
    fs::create_dir_all(&cli_ws).unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        format!(
            "(dfl 1)\n(set :workspace \"{}\" :agent-command \"false\" :log-dir \"config-logs\")\n",
            config_ws.display()
        ),
    )
    .unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent writer
              :prompt "Task: {{prompt}}"
              :writes ("out.md" "prompt.txt"))
            (run writer)
        "#,
    )
    .unwrap();
    let cli_logs = temp.path.join("cli-logs");
    let env_logs = temp.path.join("env-logs");
    let command = "printf ok > out.md; printf '%s\\n' \"$DFL_AGENT_PROMPT\" > prompt.txt";
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&cli_ws)
        .arg("--agent-command")
        .arg(command)
        .arg("--log-dir")
        .arg(&cli_logs)
        .arg("--prompt")
        .arg("CLI TASK")
        .env("DFL_AGENT_CMD", "false")
        .env("DFL_LOG_DIR", &env_logs)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(cli_ws.join("out.md").exists());
    assert!(cli_ws.join("prompt.txt").exists());
    assert!(!config_ws.join("out.md").exists());
    assert!(cli_logs.is_dir());
    assert!(!env_logs.exists());
    assert!(
        String::from_utf8_lossy(&fs::read(cli_ws.join("prompt.txt")).unwrap())
            .contains("Task: CLI TASK")
    );

    // Config workspace and command, overridden by DFL_AGENT_CMD/DFL_LOG_DIR.
    let config_fallback = temp.path.join("init-fallback.dfl");
    fs::write(
        &config_fallback,
        format!(
            "(dfl 1)\n(set :workspace \"{}\" :agent-command \"false\" :log-dir \"config-logs\")\n",
            config_ws.display()
        ),
    )
    .unwrap();
    let fallback_program = temp.path.join("fallback.dfl");
    fs::write(
        &fallback_program,
        r#"
            (dfl 1)
            (agent writer
              :prompt "x"
              :writes ("env.txt"))
            (run writer)
        "#,
    )
    .unwrap();
    let fallback_logs = temp.path.join("fallback-logs");
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&fallback_program)
        .arg("--config")
        .arg(&config_fallback)
        .env("DFL_AGENT_CMD", "printf env > env.txt")
        .env("DFL_LOG_DIR", &fallback_logs)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(config_ws.join("env.txt").exists());
    assert!(fallback_logs.is_dir());
}

const BUILD_PROGRAM: &str = r#"
(dfl 1)

(generate "run.dfl" "generate a process")
"#;

struct MetaRunner {
    content: Option<&'static str>,
}

impl AgentRunner for MetaRunner {
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Err(dfl::Error::runtime("unexpected regular agent", None))
    }

    fn run_meta(
        &self,
        target: &str,
        _prompt: &str,
        workspace: &Path,
        _vars: &dfl::ast::AgentVars,
    ) -> Result<()> {
        if let Some(content) = self.content {
            let full = workspace.join(target);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(full, content).expect("write generated file");
        }
        Ok(())
    }
}

#[test]
fn generated_file_cannot_reference_unknown_model_profile() {
    let temp = TempDir::new("generated-model-profile");
    let source = "(dfl 1)\n(generate \"run.dfl\" \"make\")\n";
    let program = parse_program(source).unwrap();
    let mut runner = MetaRunner {
        content: Some("(dfl 1)\n(agent a :prompt \"x\" :model \"missing\")\n(run a)\n"),
    };
    let mut models = std::collections::BTreeMap::new();
    models.insert(
        "default".to_string(),
        dfl::ast::ModelProfile {
            model: "provider/model".to_string(),
            thinking: None,
        },
    );
    let defaults = dfl::ast::AgentVars::default();
    let source_file = temp.path.join("parent.dfl");
    fs::write(&source_file, source).unwrap();
    let err = dfl::interp::run_program_from_file_with_config(
        &program,
        &temp.path,
        &mut runner,
        None,
        &source_file,
        &models,
        &defaults,
        &defaults,
    )
    .unwrap_err();
    assert!(
        err.message.contains("unknown model profile 'missing'"),
        "error: {}",
        err.message
    );
}

const GENERATED_VALID: &str = r#"
(dfl 1)
(agent planner :prompt "plan" :writes ("plan.md"))
(run planner)
"#;

#[test]
fn generate_writes_and_validates_dfl() {
    let temp = TempDir::new("generate-ok");
    let program = parse_program(BUILD_PROGRAM).unwrap();
    let mut runner = MetaRunner {
        content: Some(GENERATED_VALID),
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(temp.path.join("run.dfl").exists());
}

#[test]
fn generate_rejects_invalid_dfl() {
    let temp = TempDir::new("generate-invalid");
    let program = parse_program(BUILD_PROGRAM).unwrap();
    let mut runner = MetaRunner {
        content: Some("(dfl 1)\n(run missing)\n"),
    };
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("validation"));
}

#[test]
fn generate_requires_output_file() {
    let temp = TempDir::new("generate-missing");
    let program = parse_program(BUILD_PROGRAM).unwrap();
    let mut runner = MetaRunner { content: None };
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("did not create"));
}

#[test]
fn ask_human_is_rejected() {
    let source = r#"
        (dfl 1)
        (ask-human "continue?")
    "#;
    let err = parse_program(source).unwrap_err();
    assert!(err.message.contains("unknown form"));
}

struct WorkspaceRunner {
    seen: Mutex<Vec<PathBuf>>,
}

impl AgentRunner for WorkspaceRunner {
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        self.seen.lock().unwrap().push(workspace.to_path_buf());
        let filename = if agent.name == "a" {
            "out.txt"
        } else {
            "other.txt"
        };
        fs::write(workspace.join(filename), "ok").expect("write output");
        Ok(())
    }
}

#[test]
fn workspaces_can_be_overridden_for_file_and_agent() {
    let temp = TempDir::new("workspaces");
    fs::create_dir_all(temp.path.join("work").join("agent")).unwrap();
    let source = r#"
        (dfl 1 :workspace "work")
        (agent a
          :prompt "x"
          :workspace "agent"
          :writes ("out.txt"))
        (agent b
          :prompt "y"
          :writes ("other.txt"))
        (run a)
        (run b)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = WorkspaceRunner {
        seen: Mutex::new(Vec::new()),
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    let seen = runner.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], temp.path.join("work").join("agent"));
    assert_eq!(seen[1], temp.path.join("work"));
    assert!(temp
        .path
        .join("work")
        .join("agent")
        .join("out.txt")
        .exists());
    assert!(temp.path.join("work").join("other.txt").exists());
}

#[test]
fn missing_agent_workspace_is_an_error() {
    let temp = TempDir::new("workspace-missing");
    fs::create_dir_all(temp.path.join("work")).unwrap();
    let source = r#"
        (dfl 1 :workspace "work")
        (agent a
          :prompt "x"
          :workspace "missing"
          :writes ("out.txt"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = WorkspaceRunner {
        seen: Mutex::new(Vec::new()),
    };
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("working directory"));
}

#[test]
fn workspace_paths_must_stay_inside_base() {
    let bad_file = r#"
        (dfl 1 :workspace "../escape")
        (log "x")
    "#;
    assert!(dfl::check_source(bad_file).is_err());
    let bad_agent = r#"
        (dfl 1)
        (agent a :prompt "x" :workspace "/tmp" :writes ("o.txt"))
        (run a)
    "#;
    assert!(dfl::check_source(bad_agent).is_err());
}

#[test]
fn log_dir_overrides_parse_and_validate() {
    let source = r#"
        (dfl 1 :log-dir "file-logs")
        (log "x")
    "#;
    let program = parse_program(source).unwrap();
    assert_eq!(program.log_dir.as_deref(), Some("file-logs"));
    dfl::check_source(source).unwrap();

    let bad_file = r#"
        (dfl 1 :log-dir "../logs")
        (log "x")
    "#;
    assert!(dfl::check_source(bad_file).is_err());
}

#[test]
fn generate_rejects_non_dfl_target() {
    let source = r#"
        (dfl 1)
        (generate "run.txt" "prompt")
    "#;
    assert!(dfl::check_source(source).is_err());
}

struct RecordingRunner {
    calls: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
    fail_on: Option<&'static str>,
    dry_run: bool,
}

impl RecordingRunner {
    fn new(fail_on: Option<&'static str>, dry_run: bool) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
            fail_on,
            dry_run,
        }
    }
}

impl AgentRunner for RecordingRunner {
    fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        self.calls.lock().unwrap().push(agent.name.clone());
        self.prompts.lock().unwrap().push(agent.prompt.clone());
        if self.fail_on == Some(agent.name.as_str()) {
            return Err(dfl::Error::runtime(format!("boom: {}", agent.name), None));
        }
        Ok(())
    }

    fn run_meta(
        &self,
        target: &str,
        prompt: &str,
        workspace: &Path,
        _vars: &dfl::ast::AgentVars,
    ) -> Result<()> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        fs::write(workspace.join(target), "(dfl 1)\n(log \"generated\")\n")
            .expect("write generated file");
        Ok(())
    }
}

#[test]
fn named_params_expand_in_agents_and_run_file() {
    let temp = TempDir::new("params");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
(dfl 1)
(agent worker :prompt "service={{service}} env={{env}}")
(run worker)
"#,
    )
    .unwrap();
    let source = r#"
(dfl 1)
(run-file "child.dfl" :service "{{service}}" :env "prod")
"#;
    let program = parse_program(source).unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("service".to_string(), "api".to_string());
    let mut runner = RecordingRunner::new(None, true);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec!["service=api env=prod"]
    );
}

#[test]
fn named_params_are_not_expanded_recursively() {
    let temp = TempDir::new("params-non-recursive");
    let source = r#"
        (dfl 1)
        (agent worker :prompt "value={{service}}")
        (run worker)
    "#;
    let program = parse_program(source).unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("service".to_string(), "{{env}}".to_string());
    params.insert("env".to_string(), "prod".to_string());
    let mut runner = RecordingRunner::new(None, true);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["value={{env}}"]);
}

#[test]
fn missing_named_param_is_an_error() {
    let temp = TempDir::new("params-missing");
    let source = r#"
        (dfl 1)
        (agent a :prompt "Task: {{missing}}")
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = RecordingRunner::new(None, true);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("parameter 'missing'"),
        "{}",
        err.message
    );
}

#[test]
fn run_file_params_and_on_fail_options_are_validated() {
    let duplicate = "(dfl 1)\n(run-file \"x.dfl\" :service \"a\" :service \"b\")\n";
    let err = dfl::check_source(duplicate).unwrap_err();
    assert!(err.message.contains("duplicate parameter"));

    let invalid_name = "(dfl 1)\n(run-file \"x.dfl\" :bad.name \"a\")\n";
    let err = dfl::check_source(invalid_name).unwrap_err();
    assert!(err.message.contains("invalid parameter name"));

    let missing_value = "(dfl 1)\n(run-file \"x.dfl\" :service)\n";
    let err = dfl::check_source(missing_value).unwrap_err();
    assert!(err.message.contains("has no value"));

    let unknown_run_key = r#"
        (dfl 1)
        (agent a :prompt "x")
        (run a :bogus (log "x"))
    "#;
    let err = dfl::check_source(unknown_run_key).unwrap_err();
    assert!(err.message.contains("unknown key"));

    let duplicate_on_fail = r#"
        (dfl 1)
        (agent a :prompt "x")
        (run a :on-fail (log "x") :on-fail (log "y"))
    "#;
    let err = dfl::check_source(duplicate_on_fail).unwrap_err();
    assert!(err.message.contains("duplicate :on-fail"));

    let bad_fallback = r#"
        (dfl 1)
        (agent a :prompt "x")
        (run a :on-fail (run missing))
    "#;
    let err = dfl::check_source(bad_fallback).unwrap_err();
    assert!(err.message.contains("not declared"));
}

#[test]
fn on_fail_runs_fallback_and_continues() {
    let temp = TempDir::new("on-fail");
    let source = r#"
        (dfl 1)
        (agent fail :prompt "x")
        (agent ok :prompt "y")
        (run fail :on-fail (log "recovered"))
        (run ok)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = RecordingRunner::new(Some("fail"), true);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(*runner.calls.lock().unwrap(), vec!["fail", "ok"]);
}

#[test]
fn on_fail_catches_missing_declared_output() {
    let temp = TempDir::new("on-fail-output");
    let source = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ("out.md"))
        (run a :on-fail (log "missing output handled"))
        (log "continued")
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[test]
fn on_fail_fallback_failure_is_propagated() {
    let temp = TempDir::new("on-fail-fallback");
    let source = r#"
        (dfl 1)
        (agent fail :prompt "x")
        (run fail :on-fail (run fail))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = RecordingRunner::new(Some("fail"), true);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("boom: fail"), "{}", err.message);
}

#[test]
fn on_fail_works_for_generate_and_run_file() {
    let temp = TempDir::new("on-fail-forms");
    let source = r#"
        (dfl 1)
        (generate "run.dfl" "make" :on-fail (log "generate failed"))
        (run-file "missing.dfl" :on-fail (log "run-file failed"))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = MetaRunner { content: None };
    run_program(&program, &temp.path, &mut runner).unwrap();
}

struct ParallelRunner {
    active: AtomicUsize,
    max_active: AtomicUsize,
    started: AtomicUsize,
    finished: AtomicUsize,
    fail_on: &'static [&'static str],
    fast_agent: Option<&'static str>,
}

impl AgentRunner for ParallelRunner {
    fn is_dry_run(&self) -> bool {
        true
    }

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let delay = if self.fast_agent == Some(agent.name.as_str()) {
            10
        } else {
            120
        };
        std::thread::sleep(Duration::from_millis(delay));
        self.active.fetch_sub(1, Ordering::SeqCst);
        self.finished.fetch_add(1, Ordering::SeqCst);
        if self.fail_on.contains(&agent.name.as_str()) {
            return Err(dfl::Error::runtime(format!("boom: {}", agent.name), None));
        }
        Ok(())
    }
}

#[test]
fn parallel_runs_branches_concurrently() {
    let temp = TempDir::new("parallel");
    let source = r#"
        (dfl 1)
        (agent a :prompt "x")
        (agent b :prompt "y")
        (agent c :prompt "z")
        (parallel (run a) (run b) (run c))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = ParallelRunner {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
        started: AtomicUsize::new(0),
        finished: AtomicUsize::new(0),
        fail_on: &[],
        fast_agent: None,
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.started.load(Ordering::SeqCst), 3);
    assert_eq!(runner.finished.load(Ordering::SeqCst), 3);
    assert_eq!(runner.active.load(Ordering::SeqCst), 0);
    assert!(
        runner.max_active.load(Ordering::SeqCst) >= 2,
        "parallel branches did not overlap"
    );
}

#[test]
fn parallel_waits_for_all_branches_and_reports_error() {
    let temp = TempDir::new("parallel-error");
    let source = r#"
        (dfl 1)
        (agent bad :prompt "x")
        (agent good :prompt "y")
        (parallel (run bad) (run good))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = ParallelRunner {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
        started: AtomicUsize::new(0),
        finished: AtomicUsize::new(0),
        fail_on: &["bad"],
        fast_agent: None,
    };
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("boom: bad"), "{}", err.message);
    assert_eq!(runner.started.load(Ordering::SeqCst), 2);
    assert_eq!(runner.finished.load(Ordering::SeqCst), 2);
    assert_eq!(runner.active.load(Ordering::SeqCst), 0);
}

#[test]
fn parallel_reports_first_error_in_source_order() {
    let temp = TempDir::new("parallel-error-order");
    let source = r#"
        (dfl 1)
        (agent first_bad :prompt "x")
        (agent second_bad :prompt "y")
        (parallel (run first_bad) (run second_bad))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = ParallelRunner {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
        started: AtomicUsize::new(0),
        finished: AtomicUsize::new(0),
        fail_on: &["first_bad", "second_bad"],
        fast_agent: Some("second_bad"),
    };
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("boom: first_bad"), "{}", err.message);
    assert_eq!(runner.finished.load(Ordering::SeqCst), 2);
    assert_eq!(runner.active.load(Ordering::SeqCst), 0);
}

#[test]
fn read_file_and_string_predicates_work() {
    let temp = TempDir::new("read-file");
    fs::write(temp.path.join("kind.md"), "BUG\n").unwrap();
    let source = r#"
        (dfl 1)
        (agent trap :prompt "x" :writes ("never.md"))
        (if (string=? (read-file "kind.md") "BUG\n") (log "equal") (run trap))
        (if (starts-with? (read-file "kind.md") "BU") (log "prefix") (run trap))
        (if (string-contains? (read-file "kind.md") "UG") (log "sub") (run trap))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[test]
fn read_file_missing_or_escaping_is_an_error() {
    let temp = TempDir::new("read-file-error");
    let missing = "(dfl 1)\n(if (string=? (read-file \"missing.md\") \"x\") (log \"x\"))\n";
    let program = parse_program(missing).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("read-file"), "{}", err.message);

    let escaping = "(dfl 1)\n(if (string=? (read-file \"../x\") \"y\") (log \"x\"))\n";
    let program = parse_program(escaping).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains(".."), "{}", err.message);
}

#[test]
fn read_file_and_string_predicates_are_validated() {
    let bad_type = "(dfl 1)\n(if (string=? \"a\" #t) (log \"x\"))\n";
    let err = dfl::check_source(bad_type).unwrap_err();
    assert!(err.message.contains("wrong argument type"));

    let bad_arity = "(dfl 1)\n(if (starts-with? \"a\") (log \"x\"))\n";
    let err = dfl::check_source(bad_arity).unwrap_err();
    assert!(err.message.contains("expects 2 argument"));

    let bad_condition = "(dfl 1)\n(if (read-file \"a\") (log \"x\"))\n";
    let err = dfl::check_source(bad_condition).unwrap_err();
    assert!(err.message.contains("boolean"));
}

#[test]
fn cli_param_flag_expands_placeholders() {
    let temp = TempDir::new("cli-param");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("param.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :prompt \"Task: {{task}}\")\n(run a)\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--dry-run")
        .arg("--param")
        .arg("task=hello")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("prompt: Task: hello"), "stdout: {stdout}");

    let conflict = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--dry-run")
        .arg("--prompt")
        .arg("one")
        .arg("--param")
        .arg("prompt=two")
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    assert!(stderr.contains("duplicate parameter 'prompt'"), "{stderr}");
}

#[test]
fn named_params_expand_in_generate_prompt() {
    let temp = TempDir::new("params-generate");
    let source = r#"
        (dfl 1)
        (generate "run.dfl" "Make {{service}} in {{env}}")
    "#;
    let program = parse_program(source).unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("service".to_string(), "api".to_string());
    params.insert("env".to_string(), "prod".to_string());
    let mut runner = RecordingRunner::new(None, false);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["Make api in prod"]);
    assert!(temp.path.join("run.dfl").exists());
}

#[test]
fn run_file_params_handle_empty_equals_and_errors() {
    let temp = TempDir::new("params-edge");
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent worker :prompt \"s=[{{service}}] t={{token}}\")\n(run worker)\n",
    )
    .unwrap();
    let source = "(dfl 1)\n(run-file \"child.dfl\" :service \"\" :token \"a=b\")\n";
    let program = parse_program(source).unwrap();
    let mut runner = RecordingRunner::new(None, true);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["s=[] t=a=b"]);

    let missing = "(dfl 1)\n(run-file \"child.dfl\" :service \"{{missing}}\")\n";
    let program = parse_program(missing).unwrap();
    let mut runner = RecordingRunner::new(None, true);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("parameter 'missing'"),
        "{}",
        err.message
    );
    assert!(
        err.message
            .contains("run-file 'child.dfl': parameter :service:"),
        "{}",
        err.message
    );

    let duplicate = "(dfl 1)\n(run-file \"child.dfl\" \"x\" :prompt \"y\")\n";
    let err = dfl::check_source(duplicate).unwrap_err();
    assert!(err.message.contains("duplicate parameter :prompt"));

    let reserved = "(dfl 1)\n(run-file \"child.dfl\" :on-fail \"x\")\n";
    let err = dfl::check_source(reserved).unwrap_err();
    assert!(err.message.contains("reserved"), "{}", err.message);
}

#[test]
fn read_file_accepts_artifact_paths() {
    let temp = TempDir::new("read-file-artifact");
    let source = r##"
        (dfl 1)
        (agent planner :prompt "plan" :writes ((artifact "plan.md")))
        (agent trap :prompt "x" :writes ("never.md"))
        (run planner)
        (if (string=? (read-file (artifact "plan.md")) "# plan\n")
          (log "ok")
          (run trap))
    "##;
    let program = parse_program(source).unwrap();
    let mut runner = ArtifactRunner {
        run_dirs: Mutex::new(None),
        calls: AtomicUsize::new(0),
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[cfg(unix)]
#[test]
fn read_file_rejects_symlink_escape() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("read-file-symlink");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "secret\n").unwrap();
    symlink(outside.join("secret.md"), work.join("leak.md")).unwrap();
    let source = "(dfl 1)\n(if (string=? (read-file \"leak.md\") \"secret\\n\") (log \"x\"))\n";
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(err.message.contains("outside"), "{}", err.message);
}

#[cfg(unix)]
#[test]
fn subprocess_runner_handles_parallel_steps_and_logs() {
    let temp = TempDir::new("parallel-subprocess");
    let source = r#"
        (dfl 1)
        (agent a :prompt "a" :writes ("a.out"))
        (agent b :prompt "b" :writes ("b.out"))
        (parallel (run a) (run b))
    "#;
    let program = parse_program(source).unwrap();
    let command = "sleep 0.05; : > \"$DFL_AGENT_NAME.out\"".to_string();
    let mut runner = SubprocessRunner::new(Some(command), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(temp.path.join("a.out").exists());
    assert!(temp.path.join("b.out").exists());

    let runs_dir = temp.path.join(".dfl").join("runs");
    let run_dirs: Vec<PathBuf> = fs::read_dir(&runs_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(run_dirs.len(), 1);
    let logs = run_dirs[0].join("logs");
    let run_log = fs::read_to_string(logs.join("run.jsonl")).unwrap();
    let lines: Vec<&str> = run_log.lines().collect();
    assert!(lines
        .iter()
        .all(|line| line.starts_with('{') && line.ends_with('}')));
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("\"type\":\"run_start\""))
            .count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("\"type\":\"step_start\""))
            .count(),
        2
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("\"type\":\"step_end\""))
            .count(),
        2
    );
    let mut step_logs: Vec<String> = fs::read_dir(&logs)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".jsonl") && name != "run.jsonl")
        .collect();
    step_logs.sort();
    assert_eq!(step_logs, vec!["001-agent.jsonl", "002-agent.jsonl"]);
}

#[test]
fn cli_param_flag_validates_names_and_duplicates() {
    let temp = TempDir::new("cli-param-errors");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("param.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :prompt \"Value: {{a}}\")\n(run a)\n",
    )
    .unwrap();
    let run = |extra: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
        command
            .arg("run")
            .arg(&program)
            .arg("--config")
            .arg(&config)
            .arg("--workspace")
            .arg(&temp.path)
            .arg("--dry-run");
        for arg in extra {
            command.arg(arg);
        }
        command.output().unwrap()
    };

    let output = run(&["--param", "a=1=2"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("prompt: Value: 1=2"), "stdout: {stdout}");

    let output = run(&["--param", "bad.name=x"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid --param name"), "{stderr}");

    let output = run(&["--param", "on-fail=x"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("reserved"), "{stderr}");

    let output = run(&["--param", "a=1", "--param", "a=2"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("duplicate --param 'a'"), "{stderr}");
}

#[test]
fn optional_reads_allow_missing_files() {
    let temp = TempDir::new("optional-reads");
    let source = r#"
        (dfl 1)
        (agent a
          :prompt "x"
          :reads ("present.md" (optional "review.md") (optional (artifact "review.md"))))
        (run a)
    "#;
    fs::write(temp.path.join("present.md"), "ok\n").unwrap();
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();

    fs::write(temp.path.join("review.md"), "reviewed\n").unwrap();
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[test]
fn optional_reads_are_validated_and_writes_reject_optional() {
    let bad_escape = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ((optional "../escape")))
        (run a)
    "#;
    let err = dfl::check_source(bad_escape).unwrap_err();
    assert!(err.message.contains(".."), "{}", err.message);

    let bad_write = r#"
        (dfl 1)
        (agent a :prompt "x" :writes ((optional "out.md")))
        (run a)
    "#;
    let err = dfl::check_source(bad_write).unwrap_err();
    assert!(
        err.message.contains("only allowed in :reads"),
        "{}",
        err.message
    );

    for bad in [
        r#"(dfl 1)
           (agent a :prompt "x" :reads ((optional)))
           (run a)"#,
        r#"(dfl 1)
           (agent a :prompt "x" :reads ((optional "a" "b")))
           (run a)"#,
        r#"(dfl 1)
           (agent a :prompt "x" :reads ((optional (optional "a"))))
           (run a)"#,
        r#"(dfl 1)
           (agent a :prompt "x" :reads ((optional 1)))
           (run a)"#,
    ] {
        assert!(dfl::check_source(bad).is_err(), "should reject: {bad}");
    }
}

#[cfg(unix)]
#[test]
fn optional_reads_are_omitted_from_resolved_agent_reads_until_present() {
    let temp = TempDir::new("optional-reads-env");
    fs::write(temp.path.join("present.md"), "ok\n").unwrap();
    let source = r#"
        (dfl 1)
        (agent a
          :prompt "x"
          :reads ("present.md" (optional "review.md"))
          :writes ("out.txt"))
        (run a)
    "#;
    let command = "printf '%s' \"$DFL_AGENT_READS\" > reads.txt; : > out.txt".to_string();

    let program = parse_program(source).unwrap();
    let mut runner = SubprocessRunner::new(Some(command.clone()), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    let reads = fs::read_to_string(temp.path.join("reads.txt")).unwrap();
    let lines: Vec<&str> = reads.lines().collect();
    assert_eq!(lines.len(), 1, "reads: {reads:?}");
    assert!(lines[0].ends_with("present.md"), "reads: {reads:?}");

    fs::write(temp.path.join("review.md"), "reviewed\n").unwrap();
    let program = parse_program(source).unwrap();
    let mut runner = SubprocessRunner::new(Some(command), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    let reads = fs::read_to_string(temp.path.join("reads.txt")).unwrap();
    let lines: Vec<&str> = reads.lines().collect();
    assert_eq!(lines.len(), 2, "reads: {reads:?}");
    assert!(
        lines.iter().any(|line| line.ends_with("present.md")),
        "reads: {reads:?}"
    );
    assert!(
        lines.iter().any(|line| line.ends_with("review.md")),
        "reads: {reads:?}"
    );
}

#[cfg(unix)]
#[test]
fn existing_optional_artifact_is_passed_to_runner_and_logged() {
    let temp = TempDir::new("optional-artifact-env");
    let source = r#"
        (dfl 1)
        (agent setup :prompt "s" :writes ((artifact "review.md")))
        (agent coder :prompt "c" :reads ((optional (artifact "review.md"))) :writes ("out.txt"))
        (run setup)
        (run coder)
    "#;
    let command = "if [ \"$DFL_AGENT_NAME\" = setup ]; then : > \"$DFL_ARTIFACTS_DIR/review.md\"; else printf '%s' \"$DFL_AGENT_READS\" > reads.txt; : > out.txt; fi".to_string();
    let program = parse_program(source).unwrap();
    let mut runner = SubprocessRunner::new(Some(command), None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    let reads = fs::read_to_string(temp.path.join("reads.txt")).unwrap();
    assert!(reads.ends_with("review.md"), "reads: {reads:?}");

    let runs_dir = temp.path.join(".dfl").join("runs");
    let run_dir = fs::read_dir(&runs_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let run_log = fs::read_to_string(run_dir.join("logs").join("run.jsonl")).unwrap();
    let coder_line = run_log
        .lines()
        .find(|line| line.contains("\"agent\":\"coder\""))
        .expect("coder step_start line");
    assert!(coder_line.contains("review.md"), "line: {coder_line}");
}

#[cfg(unix)]
#[test]
fn optional_reads_reject_symlink_escapes() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("optional-symlink");
    let work = temp.path.join("work");
    let outside = temp.path.join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "secret\n").unwrap();
    symlink(outside.join("secret.md"), work.join("leak.md")).unwrap();
    let source = r#"
        (dfl 1)
        (agent a :prompt "x" :reads ((optional "leak.md")))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(err.message.contains("outside"), "{}", err.message);

    struct SymlinkOptionalArtifactRunner {
        dirs: Mutex<Option<RunDirs>>,
        target: PathBuf,
    }
    impl AgentRunner for SymlinkOptionalArtifactRunner {
        fn configure_run(&self, dirs: &RunDirs) {
            *self.dirs.lock().unwrap() = Some(dirs.clone());
        }
        fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
            if agent.name == "setup" {
                let dirs = self.dirs.lock().unwrap().clone().expect("run dirs");
                symlink(&self.target, dirs.artifacts_dir.join("leak.md"))
                    .expect("create artifact symlink");
            }
            Ok(())
        }
    }
    let artifact_source = r#"
        (dfl 1)
        (agent setup :prompt "s")
        (agent coder :prompt "c" :reads ((optional (artifact "leak.md"))))
        (run setup)
        (run coder)
    "#;
    let program = parse_program(artifact_source).unwrap();
    let mut runner = SymlinkOptionalArtifactRunner {
        dirs: Mutex::new(None),
        target: outside.join("secret.md"),
    };
    let err = run_program(&program, &work, &mut runner).unwrap_err();
    assert!(err.message.contains("outside"), "{}", err.message);
}

#[test]
fn header_metadata_and_param_contract_are_parsed_and_validated() {
    let source = r#"
(dfl 1
  :name "report"
  :description "Builds a report."
  :author "team"
  :params (
    (service :description "Service name")
    (env :default "dev" :description "Environment")))
(agent worker
  :prompt "{{service}} in {{env}}"
  :writes ("out.txt"))
(run worker)
"#;
    let program = dfl::check_source(source).expect("metadata and params must validate");
    assert_eq!(program.name.as_deref(), Some("report"));
    assert_eq!(program.description.as_deref(), Some("Builds a report."));
    assert_eq!(program.author.as_deref(), Some("team"));
    let params = program.params.as_ref().expect("params declared");
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].name, "service");
    assert!(params[0].default.is_none());
    assert_eq!(params[0].description.as_deref(), Some("Service name"));
    assert_eq!(params[1].name, "env");
    assert_eq!(params[1].default.as_deref(), Some("dev"));

    // Invalid placeholder names remain literal text even with a contract.
    dfl::check_source(
        r#"
(dfl 1 :params ((a)))
(agent worker :prompt "keep {{not valid}} literal and {{a}}{{a}} and {{unclosed {{a}}")
(run worker)
"#,
    )
    .expect("invalid placeholder name is not a placeholder");
}

#[test]
fn invalid_header_metadata_and_param_contracts_are_rejected() {
    let cases = [
        ("(dfl 1 :bogus \"x\")\n(log \"x\")\n", "unknown key :bogus"),
        (
            "(dfl 1 :name \"a\" :name \"b\")\n(log \"x\")\n",
            "duplicate key :name",
        ),
        (
            "(dfl 1 :name \"   \")\n(log \"x\")\n",
            ":name must not be empty",
        ),
        (
            "(dfl 1 :description \"\")\n(log \"x\")\n",
            ":description must not be empty",
        ),
        (
            "(dfl 1 :author \" \")\n(log \"x\")\n",
            ":author must not be empty",
        ),
        (
            "(dfl 1 :params ((a) (a)))\n(log \"x\")\n",
            "duplicate parameter 'a'",
        ),
        (
            "(dfl 1 :params ((bad.name)))\n(log \"x\")\n",
            "invalid parameter name 'bad.name'",
        ),
        (
            "(dfl 1 :params ((on-fail)))\n(log \"x\")\n",
            "invalid parameter name 'on-fail'",
        ),
        (
            "(dfl 1 :params ((a :bogus \"x\")))\n(log \"x\")\n",
            "unknown key :bogus",
        ),
        (
            "(dfl 1 :params ((a :default \"x\" :default \"y\")))\n(log \"x\")\n",
            "duplicate key :default",
        ),
        (
            "(dfl 1 :params ((a :description \"\")))\n(log \"x\")\n",
            ":description must not be empty",
        ),
        ("(dfl 1 :params (()))\n(log \"x\")\n", "dfl :params entry"),
        (
            "(dfl 1 :params ((a)))\n(agent w :prompt \"{{b}}\")\n(run w)\n",
            "placeholder {{b}} is not declared",
        ),
        (
            "(dfl 1 :params ((a)))\n(generate \"out.dfl\" \"{{b}}\")\n",
            "placeholder {{b}} is not declared",
        ),
        (
            "(dfl 1 :params ((a)))\n(run-file \"x.dfl\" :task \"{{b}}\")\n",
            "placeholder {{b}} is not declared",
        ),
        (
            "(dfl 1 :params ())\n(agent w :prompt \"{{a}}\")\n(run w)\n",
            "placeholder {{a}} is not declared",
        ),
    ];
    for (source, expected) in cases {
        let err = match dfl::check_source(source) {
            Ok(_) => panic!("expected error for: {source}"),
            Err(err) => err,
        };
        assert!(
            err.message.contains(expected),
            "source: {source}\nexpected: {expected}\ngot: {}",
            err.message
        );
    }
}

#[test]
fn declared_params_are_checked_and_defaults_applied_before_steps() {
    let temp = TempDir::new("param-contract");
    let source = r#"
(dfl 1
  :name "contract"
  :params (
    (service :description "Service")
    (env :default "dev" :description "Environment")))
(agent worker :prompt "service={{service}} env={{env}}")
(run worker)
"#;
    let program = parse_program(source).unwrap();

    let mut runner = RecordingRunner::new(None, true);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message
            .contains("missing required workflow parameter(s): service"),
        "{}",
        err.message
    );
    assert!(runner.calls.lock().unwrap().is_empty());
    assert!(!temp.path.join(".dfl").exists());

    let mut params = dfl::ast::Params::new();
    params.insert("service".to_string(), "api".to_string());
    params.insert("extra".to_string(), "x".to_string());
    let mut runner = RecordingRunner::new(None, true);
    let err = dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params)
        .unwrap_err();
    assert!(
        err.message.contains("unknown workflow parameter 'extra'"),
        "{}",
        err.message
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    let mut params = dfl::ast::Params::new();
    params.insert("service".to_string(), "api".to_string());
    let mut runner = RecordingRunner::new(None, true);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["service=api env=dev"]);

    params.insert("env".to_string(), "prod".to_string());
    let mut runner = RecordingRunner::new(None, true);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec!["service=api env=prod"]
    );

    let empty_contract =
        parse_program("(dfl 1 :params ())\n(agent worker :prompt \"static\")\n(run worker)")
            .unwrap();
    let mut runner = RecordingRunner::new(None, true);
    let err =
        run_program_with_prompt(&empty_contract, &temp.path, &mut runner, Some("x")).unwrap_err();
    assert!(
        err.message.contains("unknown workflow parameter 'prompt'"),
        "{}",
        err.message
    );
}

#[test]
fn run_file_checks_child_param_contract_before_body() {
    let temp = TempDir::new("run-file-contract");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
(dfl 1
  :params (
    (service :description "Service")
    (owner :description "Owner")
    (env :default "dev" :description "Environment")))
(agent worker :prompt "service={{service}} owner={{owner}} env={{env}}")
(run worker)
"#,
    )
    .unwrap();

    let missing_child = r#"
(dfl 1
  :params ((task)))
(run-file "child.dfl" :service "{{task}}")
"#;
    let program = parse_program(missing_child).unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("task".to_string(), "api".to_string());
    let mut runner = RecordingRunner::new(None, true);
    let err = dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params)
        .unwrap_err();
    assert!(
        err.message
            .contains("run-file 'child.dfl': missing required workflow parameter(s): owner"),
        "{}",
        err.message
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    let unknown_child = r#"
(dfl 1
  :params ((task)))
(run-file "child.dfl" :service "{{task}}" :bogus "x")
"#;
    let program = parse_program(unknown_child).unwrap();
    let mut runner = RecordingRunner::new(None, true);
    let err = dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params)
        .unwrap_err();
    assert!(
        err.message
            .contains("run-file 'child.dfl': unknown workflow parameter 'bogus'"),
        "{}",
        err.message
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    let default_child = r#"
(dfl 1
  :params ((task)))
(run-file "child.dfl" :service "{{task}}" :owner "team")
"#;
    let program = parse_program(default_child).unwrap();
    let mut runner = RecordingRunner::new(None, true);
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec!["service=api owner=team env=dev"]
    );
}

#[test]
fn cli_info_prints_metadata_and_declared_params() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/params.dfl");
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("info")
        .arg(&path)
        .env("DFL_CONFIG", "definitely/missing/config.dfl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("name: service-report"), "stdout: {stdout}");
    assert!(
        stdout.contains("description: Готовит отчёт по сервису в выбранном окружении."),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("author: dfl-examples"), "stdout: {stdout}");
    assert!(stdout.contains("params:"), "stdout: {stdout}");
    assert!(
        stdout.contains("service  required  Имя сервиса"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("env  default=\"dev\"  Окружение: dev или prod"),
        "stdout: {stdout}"
    );

    let temp = TempDir::new("info-legacy");
    let legacy = temp.path.join("legacy.dfl");
    fs::write(&legacy, "(dfl 1)\n(log \"x\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("info")
        .arg(&legacy)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("params: (not declared)"),
        "stdout: {stdout}"
    );

    let quoted = temp.path.join("quoted.dfl");
    fs::write(
        &quoted,
        "(dfl 1 :params ((a :default \"q\\\"x\\n\")))\n(log \"x\")\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("info")
        .arg(&quoted)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("a  default=\"q\\\"x\\n\""),
        "stdout: {stdout}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("info")
        .arg(&path)
        .arg("--param")
        .arg("service=api")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("info accepts only a DFL file"),
        "stderr: {stderr}"
    );
}

#[test]
fn cli_check_validates_workflows_and_configs() {
    let temp = TempDir::new("check-configs");
    let empty_config = temp.path.join("empty.dfl");
    fs::write(&empty_config, "(dfl 1)\n").unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(examples.join("init.pi.dfl"))
        .arg("--config")
        .arg(&empty_config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("OK:") && stdout.contains("(config)"),
        "{stdout}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(examples.join("params.dfl"))
        .arg("--config")
        .arg(&empty_config)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("agents 1, statements 1"), "{stdout}");

    let bad_config = temp.path.join("bad-init.dfl");
    fs::write(&bad_config, "(dfl 1)\n(set :bogus \"x\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(&bad_config)
        .arg("--config")
        .arg(&empty_config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown key :bogus"), "{stderr}");
}
