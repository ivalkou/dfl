use std::fs;
use std::path::{Path, PathBuf};

use dfl::ast::AgentSpec;
use dfl::interp::{run_process, AgentRunner};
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
    fn run(&mut self, _process: &str, agent: &AgentSpec, workspace: &Path) -> Result<()> {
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

const LOOP_PROCESS: &str = r#"
(dfl 1)

(process "loop"
  (agent planner
    :prompt "plan"
    :writes ("plan.md"))
  (agent coder
    :prompt "code"
    :reads ("plan.md" "review.md")
    :writes ("task.md" "src/"))
  (agent reviewer
    :prompt "review"
    :reads ("plan.md" "task.md" "src/")
    :writes ("review.md"))

  (run planner)
  (until (approved? "review.md")
    :max 5
    (run coder)
    (run reviewer)))
"#;

#[test]
fn example_is_valid() {
    let source = include_str!("../examples/feature-with-review.dfl");
    let program = dfl::check_source(source).expect("example must validate");
    assert_eq!(program.processes.len(), 1);
    let build = include_str!("../examples/build.dfl");
    dfl::check_source(build).expect("build example must validate");
    let hello = include_str!("../examples/hello.dfl");
    dfl::check_source(hello).expect("hello example must validate");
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
    let program = parse_program(LOOP_PROCESS).unwrap();
    let mut runner = MockRunner::new(Some(2));
    run_process(&program, None, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls, 2);
}

#[test]
fn until_fails_when_limit_exhausted() {
    let temp = TempDir::new("limit");
    let source = LOOP_PROCESS.replace(":max 5", ":max 2");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    let err = run_process(&program, None, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("лимит"));
    assert_eq!(runner.reviewer_calls, 2);
}

#[test]
fn on_limit_runs_instead_of_error() {
    let temp = TempDir::new("on-limit");
    let source = LOOP_PROCESS.replace(":max 5", ":max 2\n    :on-limit (log \"continue?\")");
    let program = parse_program(&source).unwrap();
    let mut runner = MockRunner::new(None);
    run_process(&program, None, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls, 2);
}

struct EmptyRunner;

impl AgentRunner for EmptyRunner {
    fn run(&mut self, _process: &str, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Ok(())
    }
}

#[test]
fn missing_declared_output_is_an_error() {
    let temp = TempDir::new("missing-output");
    let source = r#"
        (dfl 1)
        (process "p"
          (agent a :prompt "x" :writes ("out.md"))
          (run a))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_process(&program, None, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("out.md"));
}

const BUILD_PROCESS: &str = r#"
(dfl 1)

(process "build"
  (generate "run.dfl" "сгенерируй процесс"))
"#;

struct MetaRunner {
    content: Option<&'static str>,
}

impl AgentRunner for MetaRunner {
    fn run(&mut self, _process: &str, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Err(dfl::Error::runtime("обычный агент не ожидался", None))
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
(process "generated"
  (agent planner :prompt "plan" :writes ("plan.md"))
  (run planner))
"#;

#[test]
fn generate_writes_and_validates_dfl() {
    let temp = TempDir::new("generate-ok");
    let program = parse_program(BUILD_PROCESS).unwrap();
    let mut runner = MetaRunner {
        content: Some(GENERATED_VALID),
    };
    run_process(&program, None, &temp.path, &mut runner).unwrap();
    assert!(temp.path.join("run.dfl").exists());
}

#[test]
fn generate_rejects_invalid_dfl() {
    let temp = TempDir::new("generate-invalid");
    let program = parse_program(BUILD_PROCESS).unwrap();
    let mut runner = MetaRunner {
        content: Some("(dfl 1)\n(process \"x\" (run missing))\n"),
    };
    let err = run_process(&program, None, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("валидацию"));
}

#[test]
fn generate_requires_output_file() {
    let temp = TempDir::new("generate-missing");
    let program = parse_program(BUILD_PROCESS).unwrap();
    let mut runner = MetaRunner { content: None };
    let err = run_process(&program, None, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("не создал"));
}

#[test]
fn ask_human_is_rejected() {
    let source = r#"
        (dfl 1)
        (process "p"
          (ask-human "continue?"))
    "#;
    let err = parse_program(source).unwrap_err();
    assert!(err.message.contains("неизвестная форма"));
}

#[test]
fn generate_rejects_non_dfl_target() {
    let source = r#"
        (dfl 1)
        (process "build"
          (generate "run.txt" "prompt"))
    "#;
    assert!(dfl::check_source(source).is_err());
}
