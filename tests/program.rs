use std::fs;
use std::path::{Path, PathBuf};

use dfl::ast::AgentSpec;
use dfl::interp::{run_program, run_program_with_prompt, AgentRunner, RunDirs};
use dfl::runner::SubprocessRunner;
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
    reviewer_calls: usize,
}

impl MockRunner {
    fn new(approve_on: Option<usize>) -> Self {
        MockRunner {
            approve_on,
            reviewer_calls: 0,
        }
    }
}

impl AgentRunner for MockRunner {
    fn run(&mut self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        match agent.name.as_str() {
            "planner" => {
                fs::write(workspace.join("plan.md"), "# plan\n").expect("write plan");
            }
            "coder" => {
                fs::write(workspace.join("task.md"), "1. do\n").expect("write task");
                fs::create_dir_all(workspace.join("src")).expect("create src");
            }
            "reviewer" => {
                self.reviewer_calls += 1;
                let approved = self
                    .approve_on
                    .map(|n| self.reviewer_calls >= n)
                    .unwrap_or(false);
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

#[test]
fn example_is_valid() {
    let source = include_str!("../examples/feature-with-review.dfl");
    let program = dfl::check_source(source).expect("example must validate");
    assert_eq!(program.agents.len(), 3);
    let build = include_str!("../examples/build.dfl");
    dfl::check_source(build).expect("build example must validate");
    let hello = include_str!("../examples/hello.dfl");
    dfl::check_source(hello).expect("hello example must validate");
    let options = include_str!("../examples/file-options.dfl");
    dfl::check_source(options).expect("file options example must validate");
    let control = include_str!("../examples/control-flow.dfl");
    dfl::check_source(control).expect("control flow example must validate");
    let external_prompt = include_str!("../examples/external-prompt.dfl");
    dfl::check_source(external_prompt).expect("external prompt example must validate");
    let run_file = include_str!("../examples/run-file.dfl");
    dfl::check_source(run_file).expect("run-file example must validate");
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
    assert_eq!(runner.reviewer_calls, 2);
}

#[test]
fn until_fails_when_limit_exhausted() {
    let temp = TempDir::new("limit");
    let source = LOOP_PROGRAM.replace(":max 5", ":max 2");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("limit"));
    assert_eq!(runner.reviewer_calls, 2);
}

#[test]
fn on_limit_runs_instead_of_error() {
    let temp = TempDir::new("on-limit");
    let source = LOOP_PROGRAM.replace(":max 5", ":max 2\n  :on-limit (log \"continue?\")");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls, 2);
}

struct EmptyRunner;

impl AgentRunner for EmptyRunner {
    fn run(&mut self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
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
    run_dirs: Option<RunDirs>,
    calls: usize,
}

impl AgentRunner for ArtifactRunner {
    fn configure_run(&mut self, dirs: &RunDirs) {
        self.run_dirs = Some(dirs.clone());
    }

    fn run(&mut self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        let dirs = self.run_dirs.as_ref().expect("run dirs configured");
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
        self.calls += 1;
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
        run_dirs: None,
        calls: 0,
    };
    run_program(&program, &temp.path, &mut first).unwrap();
    let first_dirs = first.run_dirs.clone().expect("configured first");
    assert_eq!(first.calls, 2);
    assert!(first_dirs.artifacts_dir.join("plan.md").exists());
    assert!(first_dirs.artifacts_dir.join("review.md").exists());
    assert!(temp.path.join("task.md").exists());
    assert_eq!(
        first_dirs.run_dir.parent().unwrap(),
        temp.path.join(".dfl/runs")
    );

    let mut second = ArtifactRunner {
        run_dirs: None,
        calls: 0,
    };
    run_program(&program, &temp.path, &mut second).unwrap();
    let second_dirs = second.run_dirs.clone().expect("configured second");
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
          :prompt "x"
          :writes ("out.md" "logdir.txt" "mode.txt" "instructions.txt"))
        (run a)
    "#;
    let program = parse_program(source).unwrap();
    let command = concat!(
        "printf ok > out.md; ",
        "printf '%s\\n' \"$DFL_LOG_DIR\" > logdir.txt; ",
        "printf '%s\\n' \"$DFL_MODE\" > mode.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_INSTRUCTIONS\" > instructions.txt"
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
    let run_json = fs::read_to_string(logs_dir.join("run.jsonl")).unwrap();
    assert!(run_json.contains("\"instructions\":\"Follow the rules.\""));
}

#[test]
fn instructions_are_validated() {
    let empty = "(dfl 1)\n(agent a :prompt \"x\" :instructions \" \")\n(run a)\n";
    assert!(dfl::check_source(empty).is_err());
    let wrong_type = "(dfl 1)\n(agent a :prompt \"x\" :instructions #t)\n(run a)\n";
    assert!(parse_program(wrong_type).is_err());
    let program =
        parse_program("(dfl 1)\n(agent a :prompt \"x\" :instructions \"Role\")\n(run a)\n")
            .unwrap();
    assert_eq!(program.agents[0].instructions.as_deref(), Some("Role"));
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
    dirs: Option<RunDirs>,
    prompts: Vec<String>,
}

impl AgentRunner for PromptRunner {
    fn configure_run(&mut self, dirs: &RunDirs) {
        self.dirs = Some(dirs.clone());
    }

    fn run(&mut self, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        let dirs = self.dirs.as_ref().expect("run dirs configured");
        self.prompts.push(agent.prompt.clone());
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
        dirs: None,
        prompts: Vec::new(),
    };
    run_program_with_prompt(&program, &temp.path, &mut runner, Some("parent-task")).unwrap();
    assert_eq!(runner.prompts, vec!["setup", "Child: do parent-task"]);
    let dirs = runner.dirs.expect("configured");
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

const BUILD_PROGRAM: &str = r#"
(dfl 1)

(generate "run.dfl" "generate a process")
"#;

struct MetaRunner {
    content: Option<&'static str>,
}

impl AgentRunner for MetaRunner {
    fn run(&mut self, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Err(dfl::Error::runtime("unexpected regular agent", None))
    }

    fn run_meta(&mut self, target: &str, _prompt: &str, workspace: &Path) -> Result<()> {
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
    seen: Vec<PathBuf>,
}

impl AgentRunner for WorkspaceRunner {
    fn run(&mut self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        self.seen.push(workspace.to_path_buf());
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
    let mut runner = WorkspaceRunner { seen: Vec::new() };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.seen.len(), 2);
    assert_eq!(runner.seen[0], temp.path.join("work").join("agent"));
    assert_eq!(runner.seen[1], temp.path.join("work"));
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
    let mut runner = WorkspaceRunner { seen: Vec::new() };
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
