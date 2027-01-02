use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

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
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let pid = std::process::id();
        let path = loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("dfl-test-{pid}-{id}-{name}"));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("failed to create temp dir {}: {err}", path.display()),
            }
        };
        TempDir {
            path: path.canonicalize().expect("resolve temporary workspace"),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn temp_dirs_with_the_same_name_are_isolated() {
    let first = TempDir::new("same-name");
    let marker = first.path.join("marker");
    fs::write(&marker, "first").unwrap();

    let second = TempDir::new("same-name");
    assert_ne!(first.path, second.path);
    assert!(!second.path.join("marker").exists());
    fs::write(second.path.join("marker"), "second").unwrap();
    let second_path = second.path.clone();
    drop(second);

    assert!(!second_path.exists());
    assert_eq!(fs::read_to_string(marker).unwrap(), "first");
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
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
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
        Ok(None)
    }
}

const LOOP_PROGRAM: &str = r#"
(dfl 1)

(agent planner)
(agent coder)
(agent reviewer)

(run planner "plan"
  :writes ("plan.md"))
(until (and (exists? "review.md")
              (starts-with? (read-file "review.md") "STATUS: approved"))
  :max 5
  (run coder "code"
  :reads ("plan.md")
  :writes ("task.md" "src/"))
  (run reviewer "review"
  :reads ("plan.md" "task.md" "src/")
  :writes ("review.md")))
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

fn run_with_config(
    program: &dfl::ast::Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    config_source: &str,
) -> Result<()> {
    let actions = dfl::config::parse_config(config_source).unwrap();
    let config = dfl::config::evaluate(&actions).unwrap();
    let source = workspace.join(".test-program.dfl");
    fs::write(&source, "").unwrap();
    dfl::interp::run_program_from_file_with_config(
        program,
        workspace,
        runner,
        None,
        &source,
        &config.models,
        &config.agent_vars,
    )
}

fn doctor(dir: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dfl"));
    cmd.arg("doctor")
        .current_dir(&dir.path)
        .env_clear()
        .env("HOME", &dir.path)
        .env("PATH", &dir.path);
    cmd
}

#[test]
fn doctor_is_static_and_distinguishes_active_and_inactive_commands() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("doctor-static");
    let proxy = dir.path.join("proxy");
    fs::write(&proxy, "#!/bin/sh\n: > invoked\n").unwrap();
    fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.path.join("blocked"), "not executable").unwrap();
    fs::write(
        dir.path.join("init.dfl"),
        r#"(dfl 1)
        (adapter pi :command "missing" :models ((fast "a") (smart "c")))
        (adapter codex :command "blocked")
        (set :agent-vars (model "smart" thinking "high"))"#,
    )
    .unwrap();
    let mut cmd = doctor(&dir);
    cmd.env("DFL_CONFIG", "init.dfl")
        .env("DFL_PI_CMD", "proxy --offline")
        .env("DFL_ADAPTER", "codex")
        .args(["--output", "jsonl"]);
    let failed = cmd.output().unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let output = cmd.args(["--adapter", "pi"]).output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("--offline"));
    let events: Vec<_> = text
        .lines()
        .map(|line| dfl::json::parse_json_line(line).unwrap())
        .collect();
    let summary = events.last().unwrap();
    assert_eq!(summary.get("type").unwrap().as_str(), Some("summary"));
    assert_eq!(summary.get("errors").unwrap().as_u64(), Some(0));
    assert_eq!(summary.get("warnings").unwrap().as_u64(), Some(2));
    assert!(events.iter().any(|e| e
        .get("message")
        .unwrap()
        .as_str()
        .unwrap()
        .ends_with("/proxy")));
    assert!(text.contains(r#""message":"fast, smart""#), "{text}");
    assert!(!dir.path.join("invoked").exists());
    assert!(!dir.path.join(".dfl").exists());
}

#[test]
fn doctor_defaults_and_external_command_are_read_only() {
    let dir = TempDir::new("doctor-external");
    let output = doctor(&dir)
        .env("PATH", "/bin")
        .env("DFL_AGENT_CMD", "echo private-token > invoked")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        !text.contains('\x1b'),
        "piped doctor output must not use ANSI"
    );
    assert!(text.contains("built-in defaults"));
    assert!(text.contains("external (sh)"));
    assert!(text.contains("DFL_AGENT_CMD"));
    assert!(!text.contains("private-token"));
    assert!(!text.contains("codex"));
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0);
}

#[test]
fn doctor_distinguishes_unset_and_empty_path() {
    let dir = TempDir::new("doctor-path");
    let mut cmd = doctor(&dir);
    cmd.env_remove("PATH").env("DFL_AGENT_CMD", "exit 1");
    assert!(cmd.output().unwrap().status.success());
    assert_eq!(cmd.env("PATH", "").output().unwrap().status.code(), Some(1));
}

#[test]
fn doctor_reports_independent_failures_and_redacts_config_errors() {
    let dir = TempDir::new("doctor-invalid");
    fs::write(dir.path.join("bad.dfl"), "(dfl 1) (set :private-token 0)").unwrap();
    for config in ["missing.dfl", "bad.dfl"] {
        let output = doctor(&dir)
            .args([
                "--config",
                config,
                "--workspace",
                "missing",
                "--output",
                "jsonl",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(config));
        assert!(text.contains("\"errors\":2"), "{text}");
        assert!(!text.contains("private-token"));
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn doctor_resolves_workspace_and_rejects_bad_defaults_and_flags() {
    let dir = TempDir::new("doctor-workspace");
    fs::create_dir(dir.path.join("project")).unwrap();
    fs::write(dir.path.join("project/logs"), "file").unwrap();
    fs::write(
        dir.path.join("init.dfl"),
        r#"(dfl 1)
        (set :log-dir "logs") (set :pi-command "/bin/sh")
        (set :models ((fast "a") (smart "c")))
        (set :agent-vars (model "default"))"#,
    )
    .unwrap();
    let output = doctor(&dir)
        .args(["--workspace", "project", "--config", "init.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Unknown default profile"));
    assert!(text.contains("project/logs"));
    assert!(text.contains("project workflows"));
    assert!(!text.contains("project/.dfl/workflows"));
    assert!(text.contains("Errors: 2"), "{text}");
    for arg in ["file.dfl", "--verbose", "--dry-run", "--probe"] {
        let output = doctor(&dir).arg(arg).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn global_context_is_opt_in_reversible_and_conflict_safe() {
    let home = TempDir::new("context");
    let bin = home.path.join("context");
    assert!(Command::new("rustc")
        .args(["--edition", "2021", "scripts/context.rs", "-o"])
        .arg(&bin)
        .status()
        .unwrap()
        .success());
    let pi = home.path.join(".pi/agent/AGENTS.md");
    let codex = home.path.join("custom codex/AGENTS.md");
    let run = |action: &str, agent: &str, success: bool| {
        let output = Command::new(&bin)
            .env("HOME", &home.path)
            .env_remove("PI_CODING_AGENT_DIR")
            .env("CODEX_HOME", codex.parent().unwrap())
            .env("AGENT", agent)
            .arg(action)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
    };
    fs::create_dir_all(pi.parent().unwrap()).unwrap();
    let original = "# Local rules\r\nKeep this line";
    fs::write(&pi, original).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o600)).unwrap();
    run("install-context", "unknown", false);
    run("install-context", "pi", true);
    assert!(!codex.exists());
    let managed = fs::read_to_string(&pi).unwrap();
    assert!(managed.starts_with(original));
    assert_eq!(pi.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert!(managed.contains(include_str!(
        "../.agents/skills/dfl/assets/global-instructions.md"
    )));
    run("install-context", "all", true);
    assert_eq!(fs::read_to_string(&pi).unwrap(), managed);
    let clean = fs::read_to_string(&codex).unwrap();
    let edited = clean.replace("DFL automation", "Local automation");
    for conflict in [edited, clean.repeat(2), "<!-- dfl:begin -->".into()] {
        fs::write(&codex, &conflict).unwrap();
        run("install-context", "all", false);
        run("uninstall-context", "all", false);
        assert_eq!(fs::read_to_string(&codex).unwrap(), conflict);
        assert_eq!(fs::read_to_string(&pi).unwrap(), managed);
    }
    fs::write(&codex, clean).unwrap();
    fs::write(&pi, format!("{managed}\nNew rules\n")).unwrap();
    run("uninstall-context", "all", true);
    run("uninstall-context", "all", true);
    assert_eq!(
        fs::read_to_string(&pi).unwrap(),
        format!("{original}\nNew rules\n")
    );
    assert!(!codex.exists());
    let overrides = codex.with_file_name("AGENTS.override.md");
    fs::write(&overrides, "override").unwrap();
    run("install-context", "all", false);
    assert!(!codex.exists());
    assert_eq!(
        fs::read_to_string(&pi).unwrap(),
        format!("{original}\nNew rules\n")
    );
    fs::remove_file(overrides).unwrap();
    fs::write(
        &codex,
        include_str!("../.agents/skills/dfl/assets/global-instructions.md"),
    )
    .unwrap();
    run("install-context", "codex", true);
    assert_eq!(
        fs::read_to_string(&codex)
            .unwrap()
            .matches("# DFL automation suggestions")
            .count(),
        1
    );
    run("uninstall-context", "codex", true);
    std::os::unix::fs::symlink(&pi, &codex).unwrap();
    run("install-context", "codex", false);
    assert!(codex.is_symlink());
    let alias = home.path.join("redirect");
    std::os::unix::fs::symlink(&home.path, &alias).unwrap();
    let output = Command::new(&bin)
        .env("AGENT", "pi")
        .env("PI_CODING_AGENT_DIR", alias.join("agent"))
        .arg("install-context")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!home.path.join("agent").exists());
}

#[test]
fn bundled_versions_match_cargo() {
    let version = env!("CARGO_PKG_VERSION");
    let skill = include_str!("../.agents/skills/dfl/SKILL.md");
    let metadata = skill
        .lines()
        .skip(1)
        .take_while(|line| *line != "---")
        .skip_while(|line| *line != "metadata:")
        .skip(1)
        .take_while(|line| line.starts_with(' '));
    let versions: Vec<_> = metadata
        .filter_map(|line| line.trim().strip_prefix("version:"))
        .map(|value| value.trim().trim_matches('"'))
        .collect();
    assert_eq!(
        versions,
        [version],
        "SKILL.md metadata.version must match Cargo.toml"
    );

    let extension = dfl::json::parse_json_line(include_str!("../editors/vscode/package.json"))
        .expect("invalid VS Code package.json");
    assert_eq!(
        extension.get("version").and_then(|v| v.as_str()),
        Some(version),
        "VS Code package.json version must match Cargo.toml"
    );
}

const EDITOR_TEMPLATE_TEXT: &str = concat!(
    "before{{output:q{a.x}}{{output?:q{a.x}}after ",
    "{{task_id}}/{{output:draft-1}} and {{output?:qa.review}} ",
    "{{output:q}a.x!}} {{output:`q.x}} {{output:q.#t}} {{output:12.x}} ",
    "{{output?:q.}} {{output:q.a b}} {{output:q{a}} {{q.x}} {{on-fail}} ",
    "{{output:q.a\u{a0}b}} {{output?:q\u{2003}a.x}} {{output:q.a\u{3000}b}} ",
    "{{output:on-fail}} {{output:-2.x}} {{output?:qa.-3}} {{output:.x}} ",
    "{{output:qa..review}}.tail}} {{output?:team.qa.x}} ",
    "{{output:q.{{prompt}}tail}} {{{output:q{a.x}} {{{output?:q{a.x}} {{{task_id}} ",
    r"{{{{output:qa.pair}} {{output:q.a\\nb}} ",
    r"{{output:q.a\nb}} {{output:q.a\tb}} {{output?:q\ra.x}}"
);
const EDITOR_TEMPLATE_MATCHES: &[&str] = &[
    "{{output:q{a.x}}",
    "{{output?:q{a.x}}",
    "{{task_id}}",
    "{{output:draft-1}}",
    "{{output?:qa.review}}",
    "{{output:q}a.x!}}",
    "{{output:qa..review}}",
    "{{output?:team.qa.x}}",
    "{{prompt}}",
    "{{output:qa.pair}}",
    r"{{output:q.a\\nb}}",
];

fn editor_template_case(block: bool) -> (String, Vec<&'static str>) {
    let mut sample = EDITOR_TEMPLATE_TEXT.to_owned();
    let mut expected = EDITOR_TEMPLATE_MATCHES.to_vec();
    if block {
        sample.push_str(r#" {{output:q.a"b}}{{output?:q"a.x}} {{output:q."b}} {{output?:"q.x}}"#);
        expected.extend([
            r"{{output:q.a\nb}}",
            r"{{output:q.a\tb}}",
            r"{{output?:q\ra.x}}",
            r#"{{output:q.a"b}}"#,
            r#"{{output?:q"a.x}}"#,
        ]);
    } else {
        sample
            .push_str(r#" {{output:q.a\"b}}{{output?:q\"a.x}} {{output:q.\"b}} {{output?:\"q.x}}"#);
        expected.extend([r#"{{output:q.a\"b}}"#, r#"{{output?:q\"a.x}}"#]);
    }
    (sample, expected)
}

#[test]
fn vscode_highlights_only_valid_templates_in_strings_and_blocks() {
    let grammar = dfl::json::parse_json_line(include_str!(
        "../editors/vscode/syntaxes/dfl.tmLanguage.json"
    ))
    .unwrap();
    let root = grammar.get("patterns").unwrap().as_array().unwrap();
    let repo = grammar.get("repository").unwrap();
    for (region, rule) in [("string", "template"), ("block", "block-template")] {
        let patterns = repo
            .get(region)
            .unwrap()
            .get("patterns")
            .unwrap()
            .as_array()
            .unwrap();
        let include = format!("#{rule}");
        // In (agent {{output:q{a.x}}) the name is a symbol, not a template.
        assert!(
            !root
                .iter()
                .any(|p| p.get("include").and_then(|v| v.as_str()) == Some(include.as_str())),
            "{include} must not match outside strings"
        );
        assert!(
            patterns
                .iter()
                .any(|p| p.get("include").and_then(|v| v.as_str()) == Some(include.as_str())),
            "{region}"
        );
        let pattern = repo
            .get(rule)
            .unwrap()
            .get("match")
            .unwrap()
            .as_str()
            .unwrap();
        let (sample, expected) = editor_template_case(region == "block");
        // Ruby's Onigmo supports the Oniguruma syntax used by TextMate.
        let result = Command::new("ruby")
            .args([
                "--disable-gems",
                "-EUTF-8",
                "-e",
                r#"ARGV[1].scan(Regexp.new(ARGV[0])) { puts Regexp.last_match[0] }"#,
            ])
            .args([pattern, &sample])
            .output();
        let output = match result {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping TextMate regex coverage: ruby not found");
                continue;
            }
            other => other.unwrap(),
        };
        assert!(output.status.success(), "{output:?}");
        let matches = String::from_utf8(output.stdout).unwrap();
        assert_eq!(matches.lines().collect::<Vec<_>>(), expected, "{region}");
    }
}

const EDITOR_SYMBOL_SAMPLE: &str = r##"(dfl 1)
(agent a"b)
(run a"b "plain")
(run draft a"b """
raw
""")
(run-script #"task.sh") ; "comment
(log "after")"##;

#[test]
fn vscode_keeps_embedded_quotes_in_agent_symbols() {
    // Apply the root rules in grammar order. The sample has no nested escapes or templates.
    let result = Command::new("ruby")
        .args(["--disable-gems", "-EUTF-8", "-rjson", "-e"])
        .arg(
            r##"
grammar = JSON.parse(File.read(ARGV[0]))
rules = grammar.fetch('patterns').map do |entry|
  key = entry.fetch('include')[1..-1]
  rule = grammar.fetch('repository').fetch(key)
  [key, Regexp.new(rule['match'] || rule.fetch('begin')), rule['end']]
end
text = ARGV[1]
pos = 0
while pos < text.size
  if text[pos] =~ /\s/
    pos += 1
    next
  end
  match = nil
  key, _, stop = rules.find do |_, pattern, _|
    match = pattern.match(text, pos)
    match && match.begin(0) == pos
  end
  abort "unmatched token at #{pos}" unless key
  finish = match.end(0)
  if stop
    closing = Regexp.new(stop).match(text, finish) or abort "unclosed #{key} at #{pos}"
    finish = closing.end(0)
  end
  abort "empty token at #{pos}" unless finish > pos
  puts "#{key}:#{key == 'named-run' ? match[3] : text[pos...finish]}" unless key == 'punctuation'
  pos = finish
end
"##,
        )
        .args([
            "editors/vscode/syntaxes/dfl.tmLanguage.json",
            EDITOR_SYMBOL_SAMPLE,
        ])
        .output();
    let output = match result {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping TextMate regex coverage: ruby not found");
            return;
        }
        other => other.unwrap(),
    };
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        r##"form:dfl
number:1
form:agent
symbol:a"b
form:run
symbol:a"b
string:"plain"
named-run:a"b
block:"""
raw
"""
form:run-script
resource:#"task.sh"
comment:; "comment
form:log
string:"after"
"##
    );
}

#[cfg(unix)]
fn nvim_syntax_output(source: &str, samples: &[(&str, &str)]) -> Option<String> {
    let temp = TempDir::new("nvim-syntax");
    let script = temp.path.join("syntax.vim");
    let actual = temp.path.join("matches");
    fs::write(&script, source).unwrap();
    for editor in ["nvim", "vim"] {
        let result = Command::new(editor)
            .args(["-u", "NONE", "-i", "NONE", "-n", "-es", "-S"])
            .arg(&script)
            .envs(samples.iter().copied())
            .env("MATCHES", &actual)
            .output();
        let output = match result {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            other => other.unwrap(),
        };
        assert!(output.status.success(), "{editor}: {output:?}");
        return Some(fs::read_to_string(&actual).unwrap());
    }
    eprintln!("skipping Neovim syntax coverage: neither nvim nor vim found");
    None
}

#[cfg(unix)]
#[test]
fn nvim_keeps_embedded_quotes_in_agent_symbols() {
    let script = r##"
call setline(1, split($SYMBOL_SAMPLE, "\n"))
source editors/nvim/syntax/dfl.vim
function! Check(lnum, token, expected)
  let start = stridx(getline(a:lnum), a:token) + 1
  call assert_true(start > 0, a:token)
  for col in range(start, start + strlen(a:token) - 1)
    let group = synIDattr(synID(a:lnum, col, 1), 'name')
    let where = printf('%d:%d %s', a:lnum, col, a:token)
    if empty(a:expected)
      call assert_notmatch('^dfl\(String\|Block\|Resource\)', group, where)
    else
      call assert_equal(a:expected, group, where)
    endif
  endfor
endfunction
for lnum in [2, 3, 4]
  call Check(lnum, 'a"b', '')
endfor
call Check(3, 'run', 'dflForm')
call Check(3, '"plain"', 'dflString')
call Check(4, 'run', 'dflForm')
call Check(5, 'raw', 'dflBlock')
call Check(7, 'run-script', 'dflForm')
call Check(7, '#"task.sh"', 'dflResource')
call Check(7, '; "comment', 'dflComment')
call Check(8, 'log', 'dflForm')
call Check(8, '"after"', 'dflString')
call writefile(v:errors, $MATCHES)
qa!
"##;
    if let Some(errors) = nvim_syntax_output(script, &[("SYMBOL_SAMPLE", EDITOR_SYMBOL_SAMPLE)]) {
        assert!(errors.is_empty(), "{errors}");
    }
}

#[cfg(unix)]
#[test]
fn nvim_highlights_only_valid_templates_in_strings_and_blocks() {
    let script = r#"
set encoding=utf-8
call setline(1, ['"' . $STRING_SAMPLE . '"', '"""', $BLOCK_SAMPLE, '"""'])
source editors/nvim/syntax/dfl.vim
let matches = []
for lnum in [1, 3]
  let highlighted = ''
  for col in range(1, strlen(getline(lnum)))
    if synIDattr(synID(lnum, col, 1), 'name') ==# 'dflTemplate'
      let highlighted .= getline(lnum)[col - 1]
    endif
  endfor
  call add(matches, highlighted)
endfor
call writefile(matches, $MATCHES)
qa!
"#;
    let (string, string_matches) = editor_template_case(false);
    let (block, block_matches) = editor_template_case(true);
    if let Some(actual) = nvim_syntax_output(
        script,
        &[("STRING_SAMPLE", &string), ("BLOCK_SAMPLE", &block)],
    ) {
        assert_eq!(
            actual,
            format!("{}\n{}\n", string_matches.concat(), block_matches.concat())
        );
    }
}

#[cfg(unix)]
#[test]
fn check_workflows_preserves_arguments_and_failures_without_mapfile() {
    // Exercise PATH's Bash and the system Bash (3.2 on macOS). On newer
    // shells, disable the array readers missing from 3.2 as well.
    for bash in ["bash", "/bin/bash"] {
        let temp = TempDir::new("check-workflows");
        let root = &temp.path;
        let script = "scripts/check-workflows.sh";
        fs::create_dir(root.join("scripts")).unwrap();
        fs::copy(script, root.join(script)).unwrap();
        fs::write(
            root.join("bash-env"),
            "enable -n mapfile readarray 2>/dev/null || :\nPATH=\"$PWD:$PATH\"\n",
        )
        .unwrap();
        write_executable(
            &root.join("cargo"),
            r#"#!/bin/sh
printf '%s|' "$@" >> calls
printf '\n' >> calls
if [ "$4" = "$FAIL_STAGE" ]; then exit 23; fi
"#,
        );
        let run = |fail: &str, code: i32, expected: &[&str]| {
            fs::write(root.join("calls"), "").unwrap();
            let output = Command::new(bash)
                .arg(script)
                .current_dir(root)
                .env("BASH_ENV", root.join("bash-env"))
                .env("FAIL_STAGE", fail)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(code), "{bash}: {output:?}");
            let calls = fs::read_to_string(root.join("calls")).unwrap();
            assert_eq!(calls.lines().collect::<Vec<_>>(), expected, "{bash}");
            output
        };

        for dir in [".git", "target", ".dfl/runs", "nested/.dfl/runs"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("ignored.test.dfl"), "").unwrap();
        }
        let empty = run("", 1, &[]);
        assert!(String::from_utf8_lossy(&empty.stderr).contains("No DFL files found."));

        fs::write(root.join("z flow.dfl"), "").unwrap();
        let check_flow = "run|--quiet|--|check|./z flow.dfl|--config|examples/init.dfl|";
        let no_suites = run(
            "",
            0,
            &[
                "run|--quiet|--|fmt|--config|examples/init.dfl|--check|./z flow.dfl|",
                check_flow,
            ],
        );
        assert!(String::from_utf8_lossy(&no_suites.stdout).contains("0 test suites passed."));

        fs::write(root.join("b.test.dfl"), "").unwrap();
        fs::write(root.join("a suite.test.dfl"), "").unwrap();
        let calls = [
            "run|--quiet|--|fmt|--config|examples/init.dfl|--check|./a suite.test.dfl|./b.test.dfl|./z flow.dfl|",
            "run|--quiet|--|check|./a suite.test.dfl|--config|examples/init.dfl|",
            "run|--quiet|--|check|./b.test.dfl|--config|examples/init.dfl|",
            check_flow,
            "run|--quiet|--|test|./a suite.test.dfl|",
            "run|--quiet|--|test|./b.test.dfl|",
        ];
        run("", 0, &calls);
        for (stage, count) in [("fmt", 1), ("check", 2), ("test", 5)] {
            run(stage, 23, &calls[..count]);
        }

        // A partial file list must not reach Cargo even if it contains valid paths.
        for tool in ["find", "sort"] {
            let path = root.join(tool);
            write_executable(&path, "#!/bin/sh\nprintf './b.test.dfl\\n'\nexit 24\n");
            run("", 24, &[]);
            fs::remove_file(path).unwrap();
        }
    }
}

fn write_header_suite(root: &Path) {
    let nested = root.join(".dfl/tests/z");
    let old_run = nested.join(".dfl/runs/old");
    fs::create_dir_all(&old_run).unwrap();
    fs::write(old_run.join("ignored.test.dfl"), "(").unwrap();
    for (file, source) in [
        (
            "flow.dfl",
            r#";; A workflow beside the suite, not a test file.
(dfl 1 :name "Answer" :description "Return a fixed answer.")
(return "ok")"#,
        ),
        (
            "cases.dfl",
            r#";; Discover this suite by its header alone.
(dfl 1 :type test)
(test "header only" :workflow "flow.dfl" (expect :return "ok"))"#,
        ),
    ] {
        fs::write(
            nested.join(file),
            dfl::format::format_source(source).unwrap(),
        )
        .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn check_workflows_runs_project_and_example_suites_once_without_integration() {
    let temp = TempDir::new("check-workflows-discovery");
    let root = &temp.path;
    write_header_suite(root);
    let script = "scripts/check-workflows.sh";
    fs::create_dir(root.join("scripts")).unwrap();
    fs::copy(script, root.join(script)).unwrap();
    // Forward cargo run --quiet -- to the binary built for this test.
    write_executable(
        &root.join("cargo"),
        "#!/bin/sh\nshift 3\nexec \"$DFL_BIN\" \"$@\"\n",
    );
    let nested = root.join(".dfl/tests/z");
    let examples = root.join("examples");
    fs::create_dir(&examples).unwrap();
    fs::copy(nested.join("flow.dfl"), examples.join("flow.dfl")).unwrap();
    for (file, source) in [
        (examples.join("init.dfl"), "(dfl 1) (set :format-width 80)"),
        (
            nested.join("named.test.dfl"),
            r#"(dfl 1 :type test)
(test "project suffix" :workflow "flow.dfl" (expect :return "ok"))"#,
        ),
        (
            examples.join("demo.test.dfl"),
            r#"(dfl 1 :type test)
(test "example" :workflow "flow.dfl" (expect :return "ok"))
(test "integration" :workflow "flow.dfl" :integration #t (expect :return "wrong"))"#,
        ),
    ] {
        fs::write(file, dfl::format::format_source(source).unwrap()).unwrap();
    }
    let run = || {
        Command::new("/bin/bash")
            .arg(script)
            .current_dir(root)
            .env_clear()
            .env("HOME", root.join("home"))
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("DFL_BIN", env!("CARGO_BIN_EXE_dfl"))
            .output()
            .unwrap()
    };
    let index = examples.join("README.md");
    let valid = "[Config](init.dfl) [Flow](flow.dfl) [Tests](demo.test.dfl)";
    fs::write(&index, valid).unwrap();
    let output = run();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for marker in [
        ".dfl/tests/z/cases.dfl  tests 1",
        "PASS  header only",
        "PASS  project suffix",
        "PASS  example",
        "SKIP  integration (requires --integration)",
    ] {
        assert_eq!(stdout.matches(marker).count(), 1, "{marker}: {stdout}");
    }

    for (markdown, message) in [
        (
            valid.replace("[Flow](flow.dfl)", ""),
            "missing link to flow.dfl",
        ),
        (
            format!("{valid} [Schema](missing.json)"),
            "broken local link",
        ),
    ] {
        fs::write(&index, markdown).unwrap();
        let output = run();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{output:?}"
        );
    }
    fs::write(index, valid).unwrap();

    // This passes workflow validation but the suffix requires a suite.
    fs::copy(nested.join("flow.dfl"), nested.join("bad.test.dfl")).unwrap();
    let output = run();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("bad.test.dfl"),
        "{output:?}"
    );
}

#[cfg(unix)]
#[test]
fn vscode_upgrade_only_replaces_links_to_this_checkout() {
    use std::os::unix::fs::symlink;
    if Command::new("make").arg("--version").output().is_err() {
        return;
    }
    let temp = TempDir::new("vscode-upgrade");
    let root = temp.path.join("custom extensions");
    fs::create_dir(&root).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("editors/vscode");
    let link = root.join(concat!("dfl.dfl-", env!("CARGO_PKG_VERSION")));
    let old = root.join("dfl.dfl-0.0.1");
    let other = root.join("dfl.dfl-0.0.2");
    let custom = root.join("dfl.dfl-local");
    symlink(&src, &old).unwrap();
    symlink(&src, &custom).unwrap();
    symlink(&temp.path, &other).unwrap();
    symlink(&temp.path, &link).unwrap();

    // Another installation uses the same basename as our old link.
    let foreign_root = temp.path.join("other extensions");
    let foreign = foreign_root.join("dfl.dfl-0.0.1");
    fs::create_dir_all(&foreign).unwrap();
    // Resolving '..' before following the symlink would select the foreign directory.
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    let alias = foreign_root.join("alias");
    symlink(&child, &alias).unwrap();
    let selected = alias.join("..");
    let entry = |version: &str, path: &Path, relative: &Path| {
        format!(
            r#"{{"identifier":{{"id":"dfl.dfl"}},"version":"{version}","location":{{"$mid":1,"path":"{}","scheme":"file"}},"relativeLocation":"{}"}}"#,
            path.display(),
            relative.file_name().unwrap().to_str().unwrap()
        )
    };
    let registry = root.join("extensions.json");
    let entries = |version: &str, owned: &Path| {
        let items = [
            entry("0.0.2", &other, &other),
            entry(version, owned, owned),
            entry("0.0.1", &foreign, &foreign),
            entry("0.0.1", &custom, &custom),
            // The absolute and relative locations disagree.
            entry("0.0.1", &old, &other),
            r#"{"identifier":{"id":"dfl.dfl"},"version":"0.0.1","relativeLocation":"dfl.dfl-0.0.1"}"#.to_owned(),
            r#"{"identifier":{"id":"dfl.dfl"},"version":"0.0.1"}"#.to_owned(),
        ];
        format!("[{}]", items.join(","))
    };
    let initial = entries("0.0.1", &old);
    fs::write(&registry, &initial).unwrap();
    let install = || {
        let mut command = Command::new("make");
        command
            .arg("install-vscode")
            .arg(format!("VSCODE_EXTENSIONS={}", selected.display()));
        command
    };
    assert!(!install().output().unwrap().status.success());
    assert_eq!(fs::read_link(&link).unwrap(), temp.path);
    assert!(old.is_symlink());
    assert_eq!(fs::read_to_string(&registry).unwrap(), initial);
    fs::remove_file(&link).unwrap();

    // Limit only the recipe's PATH so make can still be found on the host.
    let bin = temp.path.join("bin");
    fs::create_dir(&bin).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    for tool in ["awk", "mkdir", "ln", "grep", "rm"] {
        let executable = std::env::split_paths(&path)
            .map(|dir| dir.join(tool))
            .find(|file| file.is_file())
            .unwrap();
        symlink(executable.canonicalize().unwrap(), bin.join(tool)).unwrap();
    }
    let check_links = || {
        assert_eq!(fs::read_link(&link).unwrap(), src);
        assert_eq!(fs::read_link(&other).unwrap(), temp.path);
        assert_eq!(fs::read_link(&custom).unwrap(), src);
    };
    for _ in 0..2 {
        let output = install()
            .arg(format!("PATH={}", bin.display()))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        check_links();
        assert_eq!(fs::read_to_string(&registry).unwrap(), initial);
        assert_eq!(fs::read_link(&old).unwrap(), src);
        let warning = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        assert!(
            warning.contains("python")
                && (warning.contains("registry") || warning.contains("extensions.json")),
            "{output:?}"
        );
    }

    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping VS Code registry migration: python3 not found");
        return;
    }
    let expected = entries(env!("CARGO_PKG_VERSION"), &link);
    let expected = dfl::json::parse_json_line(&expected).unwrap();
    for _ in 0..2 {
        let output = install().output().unwrap();
        assert!(output.status.success(), "{output:?}");
        check_links();
        assert!(!old.is_symlink());
        let actual = fs::read_to_string(&registry).unwrap();
        assert_eq!(dfl::json::parse_json_line(&actual).unwrap(), expected);
    }
}

#[test]
fn version_prints_package_version_without_loading_config() {
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .env("DFL_CONFIG", "missing-config.dfl")
        .arg("version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        concat!("dfl ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn version_rejects_extra_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .args(["version", "file.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("takes no arguments"));
}

#[test]
fn bundled_examples_are_formatted_valid_and_documented() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = repo.join("examples");
    let fixture = TempDir::new("bundled-header-suite");
    write_header_suite(&fixture.path);
    let mut dirs = vec![
        root.clone(),
        fixture.path.join(".dfl/tests"),
        repo.join(".dfl/tests"),
        repo.join(".dfl/workflows"),
    ];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                if path.ends_with(".dfl/runs") {
                    continue;
                }
                dirs.push(path);
                continue;
            }
            if !path.extension().is_some_and(|ext| ext == "dfl") {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            let label = path.display().to_string();
            let formatted =
                dfl::format::format_source(&source).unwrap_or_else(|err| panic!("{label}: {err}"));
            assert_eq!(source, formatted, "run dfl fmt {label}");
            assert!(
                source.lines().any(|line| line.starts_with(";; ")),
                "{label}: missing guidance"
            );
            if path == root.join("init.dfl") {
                continue;
            }
            if label.ends_with(".test.dfl") || dfl::suite::is_suite(&source) {
                let temp = TempDir::new("bundled-suite");
                for action in ["check", "test"] {
                    let output = suite_cli(&temp).arg(action).arg(&path).output().unwrap();
                    assert!(output.status.success(), "{action} {label}: {output:?}");
                }
                continue;
            }
            for codex in [false, true] {
                let program = dfl::check_source_at(&source, &path, codex)
                    .unwrap_or_else(|err| panic!("{label}: {err}"));
                if !program.library {
                    assert_described(&program, &label);
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn dynamic_workflow_resumes_draft_without_rerunning_the_generator() {
    use run_isolation::{jsonl, read};
    use std::os::unix::fs::symlink;

    let example =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/recipes/generate-workflow.dfl");
    let source = r#"(dfl   1) (shell "touch executed") (return "$(touch expanded)")"#;
    let formatted = dfl::format::format_source(source).unwrap();
    for stage in ["write", "fmt", "check", "info"] {
        let temp = TempDir::new("resume-draft");
        let root = &temp.path;
        let skill = root.join(".agents/skills/dfl");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: dfl\ndescription: test\n---\n",
        )
        .unwrap();
        write_executable(
            &root.join("fake-pi"),
            &r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> calls
printf '%s\n' '{"type":"session","id":"test"}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":SOURCE}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
            .replace("SOURCE", &dfl::report::json_string(source)),
        );
        // Pause at a real CLI boundary, before fmt or after a successful static check.
        write_executable(
            &root.join("dfl"),
            r#"#!/bin/sh
set -e
pause() {
  cp "$1" snapshot
  touch ready
  exec sleep 20
}
case "$1" in
  fmt|check|info) ;;
  *) touch unexpected; exit 1 ;;
esac
for file in "$@"; do [ ! -f "$file" ] || break; done
if [ "$1" = fmt ]; then
  printf '%s/%s\n' "$(cd "$(dirname "$file")" && pwd -P)" "$(basename "$file")" >> drafts
  if [ "$STOP_AFTER" = write ]; then pause "$file"; fi
fi
"$REAL_DFL" "$@"
if [ "$STOP_AFTER" = "$1" ]; then pause "$file"; fi
"#,
        );
        let command = || {
            let mut cmd = suite_cli(&temp);
            cmd.env("PATH", format!("{}:/usr/bin:/bin", root.display()))
                .env("REAL_DFL", env!("CARGO_BIN_EXE_dfl"));
            cmd
        };
        let mut child = command()
            .arg("run")
            .arg(&example)
            .args(["--pi-command", "fake-pi"])
            .env("STOP_AFTER", stage)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let ready = root.join("ready");
        assert!(
            wait_for(Duration::from_secs(10), || ready.exists()
                || child.try_wait().unwrap().is_some())
                && ready.exists(),
            "did not reach {stage}"
        );
        let run = only_run_dir(root);
        let draft = run.join("artifacts/draft.dfl");
        let published_early = draft.exists();
        assert!(Command::new("kill")
            .arg("-INT")
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success());
        assert_eq!(child.wait().unwrap().code(), Some(130), "{stage}");
        let snapshot = read(root.join("snapshot"));
        if stage == "write" {
            assert_eq!(snapshot.trim_end(), source);
        } else {
            assert_eq!(snapshot, formatted, "{stage}");
        }

        let resume = |code| jsonl(command().arg("resume").arg(run.file_name().unwrap()), code);
        if stage == "info" {
            // A foreign file and even a link to identical bytes must be refused.
            fs::write(&draft, "unrelated").unwrap();
            resume(1);
            assert_eq!(read(&draft), "unrelated");
            fs::remove_file(&draft).unwrap();
            let target = draft.with_file_name("target.dfl");
            fs::write(&target, &formatted).unwrap();
            symlink(&target, &draft).unwrap();
            resume(1);
            assert_eq!(fs::read_link(&draft).unwrap(), target);
            assert_eq!(read(&target), formatted);
            // Simulate publication just before the shell completion was journaled.
            fs::remove_file(&draft).unwrap();
            fs::rename(target, &draft).unwrap();
        }
        let events = resume(0);
        assert_eq!(
            events_of(&events, "return")[0].str_field("text"),
            draft.to_str().unwrap()
        );
        assert!(!published_early, "draft published before {stage} completed");
        if stage == "write" {
            let paths = read(root.join("drafts"));
            let drafts: Vec<_> = paths.lines().map(Path::new).collect();
            assert_eq!(drafts.len(), 2);
            assert_ne!(drafts[0], drafts[1]);
            assert!(drafts.iter().all(|p| p.starts_with(run.join("artifacts"))));
        }
        assert!(draft.symlink_metadata().unwrap().is_file());
        assert_eq!(read(&draft), formatted);
        assert_eq!(read(root.join("calls")), "generator\n");
        for marker in ["executed", "expanded", "unexpected"] {
            assert!(!root.join(marker).exists(), "{stage}: {marker}");
        }
    }
}

#[test]
fn jsonl_stdout_emission_is_centralized() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let allowed = [
        src.join("backend.rs"),
        src.join("tui/console.rs"),
        src.join("report.rs"),
    ];
    let mut dirs = vec![src];
    let mut violations = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs")
                || allowed.contains(&path)
            {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            if source.contains("stdout_jsonl(") {
                violations.push(path.display().to_string());
            }
        }
    }
    violations.sort();
    assert!(
        violations.is_empty(),
        "direct stdout_jsonl calls outside src/backend.rs, src/tui/console.rs and src/report.rs: {}",
        violations.join(", ")
    );
}

#[test]
fn live_console_calls_stay_in_tui() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let allowed_files = [
        "tui/console.rs",
        "main.rs",
        "tui/dashboard.rs",
        "tui/artifacts.rs",
        "tui/terminal.rs",
        "tui/history.rs",
    ];
    let allowed_dirs = ["tui/console/", "tui/dashboard/", "tui/gate/", "tui/view/"];
    let forbidden = [
        "console::live_",
        "console::start_activity",
        "console::register_activity",
        "console::external(",
        "console::defer(",
        "console::set_status_footer(",
        "console::set_status_usage(",
        "console::clear_status_footer(",
    ];
    let mut dirs = vec![src.clone()];
    let mut violations = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if allowed_files.contains(&rel.as_str())
                || allowed_dirs.iter().any(|prefix| rel.starts_with(prefix))
            {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            if forbidden.iter().any(|needle| source.contains(needle)) {
                violations.push(path.display().to_string());
            }
        }
    }
    violations.sort();
    assert!(
        violations.is_empty(),
        "direct live console calls outside src/tui/console.rs and TUI modules: {}",
        violations.join(", ")
    );
}

#[test]
fn library_console_free() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let lib_source = fs::read_to_string(src.join("lib.rs")).unwrap();
    let lib_declares_console = lib_source.lines().any(|line| {
        let trimmed = line.trim_start();
        !trimmed.starts_with("//") && trimmed.contains("console")
    });
    assert!(
        !lib_declares_console,
        "src/lib.rs must not declare the binary console module"
    );
    let allowed_files = [
        "tui.rs",
        "tui/console.rs",
        "tui/dashboard.rs",
        "tui/artifacts.rs",
        "tui/view.rs",
        "tui/history.rs",
        "tui/gate.rs",
        "tui/terminal.rs",
        "tui/launch.rs",
        "tui/workflow_picker.rs",
        "main.rs",
        "doctor.rs",
        "help.rs",
        "fmt_cli.rs",
        "backend.rs",
    ];
    let allowed_dirs = ["tui/console/", "tui/dashboard/", "tui/gate/", "tui/view/"];
    let mut dirs = vec![src.clone()];
    let mut violations = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if allowed_files.contains(&rel.as_str())
                || allowed_dirs.iter().any(|prefix| rel.starts_with(prefix))
            {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            let mentions_console = source.lines().any(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("//") && line.contains("console")
            });
            let direct_print = source.contains("println!")
                || source.contains("eprintln!")
                || source.contains("print!(");
            if mentions_console || direct_print {
                violations.push(path.display().to_string());
            }
        }
    }
    violations.sort();
    assert!(
        violations.is_empty(),
        "console references or direct printing in library modules: {}",
        violations.join(", ")
    );
}

#[test]
fn text_module_is_stateless() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    let mut dirs = vec![src.join("text")];
    let text_rs = src.join("text.rs");
    if text_rs.is_file() {
        files.push(text_rs);
    }
    while let Some(dir) = dirs.pop() {
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    assert!(!files.is_empty(), "text module source not found");
    let forbidden = [
        "console::",
        "crate::console",
        "progress",
        "live_",
        "std::env",
        "std::io",
        "std::fs",
        "fs::",
        "File",
        "Atomic",
        "Mutex",
        "OnceLock",
        "OnceCell",
        "thread_local!",
        "Write",
        "writeln!",
        "write_all",
        "println!",
        "eprintln!",
        "stdout",
        "stderr",
        "use crate::{",
    ];
    let mut violations = Vec::new();
    for path in &files {
        let source = fs::read_to_string(path).unwrap();
        for needle in forbidden {
            if source.contains(needle) {
                violations.push(format!("{}: {needle}", path.display()));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "text module must remain stateless: {}",
        violations.join(", ")
    );
}

#[test]
fn style_module_is_presentational() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    let mut dirs = vec![src.join("style")];
    let style_rs = src.join("style.rs");
    if style_rs.is_file() {
        files.push(style_rs);
    }
    while let Some(dir) = dirs.pop() {
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    assert!(!files.is_empty(), "style module source not found");
    let forbidden = [
        "console::",
        "crate::console",
        "progress",
        "live_",
        "std::fs",
        "fs::",
        "Mutex",
        "STDOUT_STATE",
        "write_stdout",
        "write_all",
        "Write",
        "writeln!",
        "stdout_line",
        "stderr_line",
        "println!",
        "eprintln!",
        "use crate::{",
    ];
    let mut violations = Vec::new();
    for path in &files {
        let source = fs::read_to_string(path).unwrap();
        for needle in forbidden {
            if source.contains(needle) {
                violations.push(format!("{}: {needle}", path.display()));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "style module must remain presentational: {}",
        violations.join(", ")
    );
}

fn suite_cli(temp: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
    command
        .current_dir(&temp.path)
        .env_clear()
        .env("HOME", &temp.path);
    command
}

#[test]
fn cli_test_bundled_steps_example_in_both_modes() {
    let temp = TempDir::new("suite-steps");
    let suite = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/steps.test.dfl");
    for (integration, passed) in [(false, 3), (true, 5)] {
        let mut cmd = suite_cli(&temp);
        cmd.arg("test").arg(&suite);
        if integration {
            cmd.arg("--integration");
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("{passed} passed, 0 failed"))
        );
    }
}

#[test]
fn cli_test_runs_isolated_cases_without_config_agents_or_shell() {
    let temp = TempDir::new("suite-isolation");
    let dir = temp.path.join("cases");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("seed"), "not a fixture").unwrap();
    fs::write(
        dir.join("flow.dfl"),
        r#"(dfl 1 :params ((topic :default "default")))
(agent writer :model smart)
(if (exists? "result") (fail "leaked result"))
(if (not (exists? "seed")) (return (param "topic")))
(run draft writer "Write {{topic}}" :reads ("seed") :writes ("result" (artifact "note")))
(shell check "touch $MARKER")
(shell "touch $MARKER")
(return (concat (param "topic") (read-file "seed") (read-file "result")
                (output "draft") (output "check")))"#,
    )
    .unwrap();
    fs::write(
        dir.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "write" :workflow "flow.dfl" :params ((topic "A"))
  (fixture "seed" "B")
  (mock writer :output "D" :writes (("result" "C") ((artifact "note") "draft\n")))
  (mock-shell check :output "E" :writes (((artifact "report") "ok")))
  (mock-shell :output "")
  (expect :calls writer 1)
  (expect :order (writer "shell:check" shell))
  (expect :return "ABCDE")
  (expect :artifact "note" "draft\n")
  (expect :artifact "report" "ok"))
(test "clean" :workflow "flow.dfl"
  (expect :calls writer 0)
  (expect :return "default"))"#,
    )
    .unwrap();
    fs::write(temp.path.join("broken.dfl"), "(").unwrap();
    let marker = temp.path.join("spawned");
    let output = suite_cli(&temp)
        .args(["test", "cases/suite.dfl"])
        .env("DFL_CONFIG", temp.path.join("broken.dfl"))
        .env("MARKER", &marker)
        .env("DFL_AGENT_CMD", "touch $MARKER")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("unknown model profile"));
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in ["PASS  write", "PASS  clean", "2 passed, 0 failed"] {
        assert!(stdout.lines().any(|s| s == line), "{stdout}");
    }
    assert!(!marker.exists());
    assert_eq!(
        fs::read_to_string(dir.join("seed")).unwrap(),
        "not a fixture"
    );
    for base in [&dir, &temp.path] {
        for path in ["result", ".dfl"] {
            assert!(!base.join(path).exists());
        }
    }
}

#[test]
fn cli_test_distinguishes_mock_errors_from_missing_or_exhausted_mocks() {
    let temp = TempDir::new("suite-errors");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(agent worker)
(run worker "first" :on-fail (return "caught"))
(run worker "again" :on-fail (return "caught"))
(shell gate "exit 1" :on-fail (return "caught"))
(return "ok")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "missing agent" :workflow "flow.dfl" (expect :return "caught"))
(test "exhausted" :workflow "flow.dfl"
  (mock worker :outputs ("once")) (expect :return "caught"))
(test "missing shell" :workflow "flow.dfl"
  (mock worker :output "repeat") (expect :return "caught"))
(test "wrong return" :workflow "flow.dfl"
  (mock worker :error "unavailable") (expect :return "ok"))
(test "agent error" :workflow "flow.dfl"
  (mock worker :error "unavailable") (expect :return "caught") (expect :calls worker 1))
(test "shell error" :workflow "flow.dfl"
  (mock worker :output "repeat") (mock-shell gate :error "rejected")
  (expect :order (worker worker "shell:gate")) (expect :return "caught"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in [
        "FAIL  missing agent",
        "FAIL  exhausted",
        "FAIL  missing shell",
        "FAIL  wrong return",
        "PASS  agent error",
        "PASS  shell error",
        "2 passed, 4 failed",
    ] {
        assert!(stdout.contains(line), "{stdout}");
    }
}

#[test]
fn cli_test_keeps_agents_and_bash_separate_and_orders_parallel_mocks() {
    let temp = TempDir::new("suite-keys");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(agent bash :skills ("skill:absent"))
(parallel (run first bash "one") (run second bash "two"))
(shell "exit 1")
(return (concat (output "first") (output "second")))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "missing shell" :workflow "flow.dfl"
  (mock bash :output "a") (expect :status success))
(test "missing agent" :workflow "flow.dfl"
  (mock-shell :output "b") (expect :status success))
(test "both" :workflow "flow.dfl"
  (mock bash :outputs ("a" "b")) (mock-shell :output "")
  (expect :order (bash bash shell)) (expect :return "ab"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("PASS  both"), "{stdout}");
    assert!(stdout.contains("1 passed, 2 failed"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("missing mock for 'bash'"), "{stderr}");
    assert!(stderr.contains("missing mock for 'shell'"), "{stderr}");
}

#[test]
fn cli_test_for_in_consumes_parallel_mocks_in_input_order_from_one_output_snapshot() {
    let temp = TempDir::new("suite-for-in");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(agent planner)
(agent worker)
(agent audit)
(run plan planner "List tasks")
(run worker "Seed")
(for-in task (output "plan") :parallel 2
  (run worker "{{task}} from {{output:worker}}")
  (run audit "{{task}} got {{output:worker}}"))
(return (output "worker"))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "ordered iterations" :workflow "flow.dfl"
  (mock-run plan :output "[\"A\",\"B\",\"C\"]")
  (mock worker :outputs ("seed" "one" "two" "three"))
  (mock audit :output "ok")
  (expect :order (planner worker worker audit worker audit worker audit))
  (expect :prompt-contains worker "C from seed")
  (expect :prompt-contains audit "A got one")
  (expect :prompt-contains audit "B got two")
  (expect :prompt-contains audit "C got three")
  (expect :return "three"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("PASS  ordered iterations"));
}

#[test]
fn cli_test_resolves_workspace_includes_and_script_mocks() {
    let temp = TempDir::new("suite-workspace-include");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1 :workspace "sub")
(include "lib.dfl")
(run a "go")
(run-script build "build.sh")
(return (concat (output "a") (output "build")))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r##"(dfl 1 :type test)
(test "workspace include and script" :workflow "flow.dfl"
  (fixture "sub/lib.dfl" "(dfl 1 :type library) (agent a)")
  (fixture "sub/build.sh" "#!/bin/sh\necho build")
  (mock a :output "agent")
  (mock-script build :output "script")
  (expect :calls "run-script:build" 1)
  (expect :return "agentscript"))
(test "mock-bash is rejected" :workflow "flow.dfl" (mock-bash :output "x"))"##,
    )
    .unwrap();
    let check = suite_cli(&temp)
        .args(["check", "suite.dfl"])
        .output()
        .unwrap();
    assert!(!check.status.success(), "{check:?}");
    fs::write(
        temp.path.join("suite.dfl"),
        r##"(dfl 1 :type test)
(test "workspace include and script" :workflow "flow.dfl"
  (fixture "sub/lib.dfl" "(dfl 1 :type library) (agent a)")
  (fixture "sub/build.sh" "#!/bin/sh\necho build")
  (mock a :output "agent")
  (mock-script build :output "script")
  (expect :calls "run-script:build" 1)
  (expect :return "agentscript"))"##,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("PASS  workspace include and script"),
        "{stdout}"
    );
}

#[test]
fn cli_test_named_mocks_preserve_agent_history_and_check_expanded_calls_and_files() {
    let temp = TempDir::new("suite-call-details");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1 :workspace "sub" :params ((topic :default "two words")))
(agent writer)
(run draft writer "Draft {{topic}}")
(run final writer "Edit {{output:draft}}")
(run writer "Last")
(run-script "helper.sh" :args ("{{topic}}" "one") :env (("MODE" "{{output:final}}")))
(run-script "helper.sh" :args ("two") :env (("MODE" "later")) :on-fail (return "caught"))
(fail "expected the second script to fail")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "details" :workflow "flow.dfl"
  (fixture "sub/helper.sh" "exit 1")
  (mock writer :responses ((:output "first") (:output "last")))
  (mock-run final :responses ((:output "edited" :writes (("out" "done\n")))))
  (mock-script :responses ((:output "ok" :writes (((artifact "note") "ready!")))
                           (:error "busy")))
  (expect :return "caught")
  (expect :order (writer writer writer run-script run-script))
  (expect :calls writer 3)
  (expect :calls "run:draft" 1)
  (expect :calls "run:final" 1)
  (expect :prompt-contains writer "Draft two words")
  (expect :prompt-contains "run:final" "Edit first")
  (expect :args run-script ("two words" "one"))
  (expect :env run-script "MODE" "edited")
  (expect :args run-script ("two"))
  (expect :env run-script "MODE" "later")
  (expect :file "sub/out" "done\n")
  (expect :file-contains "sub/out" "on")
  (expect :exists "sub/out")
  (expect :absent "out")
  (expect :exists (artifact "note"))
  (expect :artifact-contains "note" "ead")
  (expect :absent (artifact "out")))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn cli_test_keeps_run_prefixed_agent_keys_distinct_from_valid_run_aliases() {
    let temp = TempDir::new("suite-run-keys");
    fs::write(
        temp.path.join("agent.dfl"),
        r#"(dfl 1) (agent run:1) (run run:1 "go")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("collision.dfl"),
        r#"(dfl 1)
(agent run:draft)
(agent writer)
(run run:draft "first")
(run draft writer "second")
(return (output "draft"))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "literal key" :workflow "agent.dfl"
  (mock run:1 :output "ok")
  (expect :calls run:1 1)
  (expect :order (run:1))
  (expect :calls "agent:run:1" 1))
(test "wrong zero" :workflow "agent.dfl"
  (mock run:1 :output "ok")
  (expect :calls run:1 0))
(test "alias collision" :workflow "collision.dfl"
  (mock run:draft :output "agent")
  (mock writer :error "expected the named mock")
  (mock-run draft :outputs ("named"))
  (expect :calls "agent:run:draft" 1)
  (expect :calls "run:draft" 1)
  (expect :calls writer 1)
  (expect :order ("agent:run:draft" "run:draft"))
  (expect :return "named"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in [
        "PASS  literal key",
        "FAIL  wrong zero",
        "PASS  alias collision",
    ] {
        assert!(stdout.contains(line), "{stdout}");
    }
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("calls to 'run:1': expected 0, got 1"),
        "{stderr}"
    );
}

#[test]
fn cli_test_checks_transparent_children_against_the_simulated_root_mode() {
    let temp = TempDir::new("suite-isolation");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1 :isolate #t) (run-file "child.dfl")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "incompatible child" :workflow "flow.dfl"
  (fixture "child.dfl" "(dfl 1 :isolate #f) (return)")
  (expect :error ":isolate #f requires direct execution"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn cli_test_counts_transparent_children_and_stubs_by_path_not_output_name() {
    let temp = TempDir::new("suite-child");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(run-file first "child.dfl")
(run-file second "child.dfl" :on-fail (return (output "first")))
(return (concat (output "first") (output "second")))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "transparent" :workflow "flow.dfl"
  (fixture "child.dfl" "(dfl 1) (agent a) (run a \"go\") (return (output \"a\"))")
  (mock a :outputs ("A" "B"))
  (expect :calls "run-file:child.dfl" 2)
  (expect :order (a a)) (expect :return "AB"))
(test "stub" :workflow "flow.dfl"
  (mock-file "child.dfl" :responses ((:output "stub" :writes (("receipt" "ok")))
                                     (:error "unavailable")))
  (expect :calls "run-file:child.dfl" 2)
  (expect :file "receipt" "ok") (expect :return "stub"))
(test "exhausted" :workflow "flow.dfl"
  (mock-file "child.dfl" :responses ((:output "stub")))
  (expect :return "stub"))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in ["PASS  transparent", "PASS  stub", "FAIL  exhausted"] {
        assert!(stdout.contains(line), "{stdout}");
    }
}

#[test]
fn cli_test_gate_rounds_forward_comments_and_distinguish_rejection_from_failure() {
    let temp = TempDir::new("suite-gates");
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(gate review "Check it"
  :on-revise (shell "exit 1" :env (("NOTE" "{{output:review}}")))
  :on-reject (shell declined "exit 1" :env (("NOTE" "{{output:review}}"))))
(shell "exit 1" :env (("NOTE" "{{output?:review}}")))
(return "approved")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "revise" :workflow "flow.dfl"
  (mock-gate review :responses ((:decision revise :comment "fix it") (:decision approve)))
  (mock-shell :responses ((:output "" :writes (("draft" "v2"))) (:output "")))
  (expect :calls "gate:review" 2)
  (expect :order ("gate:review" shell "gate:review" shell))
  (expect :env shell "NOTE" "fix it") (expect :env shell "NOTE" "")
  (expect :file "draft" "v2") (expect :return "approved"))
(test "reject" :workflow "flow.dfl"
  (mock-gate review :decision reject :comment "stop")
  (mock-shell declined :output "")
  (expect :status rejected) (expect :calls shell 0)
  (expect :env "shell:declined" "NOTE" "stop"))
(test "not failure" :workflow "flow.dfl"
  (mock-gate review :decision reject :comment "stop")
  (mock-shell declined :output "") (expect :status failure))
(test "missing" :workflow "flow.dfl" (expect :status failure))
(test "exhausted" :workflow "flow.dfl"
  (mock-gate review :responses ((:decision revise :comment "again")))
  (mock-shell :output "") (expect :status failure))"#,
    )
    .unwrap();
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in [
        "PASS  revise",
        "PASS  reject",
        "FAIL  not failure",
        "FAIL  missing",
        "FAIL  exhausted",
    ] {
        assert!(stdout.contains(line), "{stdout}");
    }
}

#[test]
fn cli_test_integration_requires_explicit_permission_for_each_real_command() {
    let temp = TempDir::new("suite-real");
    fs::write(temp.path.join("broken.dfl"), "(").unwrap();
    fs::write(
        temp.path.join("denied.dfl"),
        r#"(dfl 1) (shell build "exit 1")"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("flow.dfl"),
        r#"(dfl 1)
(agent a)
(run a "go")
(shell build "printf built > result")
(run-script "helper.sh" :interpreter "bash" :args ("two words") :env (("MODE" "ok")))
(shell "printf unwanted > leak")
(run-script other "other.sh" :interpreter "bash")
(return (output "a"))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("suite.dfl"),
        r#"(dfl 1 :type test)
(test "ordinary" :workflow "flow.dfl"
  (mock a :error "offline") (expect :error "offline"))
(test "allowed" :workflow "flow.dfl" :integration #t
  (fixture "helper.sh" "printf ':%s:%s' \"$MODE\" \"$1\" >> result")
  (fixture "other.sh" "printf unwanted > leak")
  (mock a :output "mocked") (real-shell build) (real-script)
  (mock-shell :output "") (mock-script other :output "")
  (expect :file "result" "built:ok:two words") (expect :absent "leak")
  (expect :return "mocked"))
(test "not allowed" :workflow "denied.dfl" :integration #t
  (real-shell) (expect :status failure))"#,
    )
    .unwrap();
    let run = |extra: &[&str]| {
        suite_cli(&temp)
            .args(["test", "suite.dfl"])
            .args(extra)
            .env("DFL_CONFIG", temp.path.join("broken.dfl"))
            .env("DFL_AGENT_CMD", "exit 1")
            .output()
            .unwrap()
    };
    let ordinary = run(&[]);
    assert!(ordinary.status.success(), "{ordinary:?}");
    let stdout = String::from_utf8(ordinary.stdout).unwrap();
    assert!(stdout.contains("PASS  ordinary"), "{stdout}");
    assert!(!stdout.contains("PASS  allowed"), "{stdout}");
    let both = run(&["--integration"]);
    assert_eq!(both.status.code(), Some(1), "{both:?}");
    let stdout = String::from_utf8(both.stdout).unwrap();
    for line in ["PASS  ordinary", "PASS  allowed", "FAIL  not allowed"] {
        assert!(stdout.contains(line), "{stdout}");
    }
    assert!(!temp.path.join("result").exists());
    assert!(!temp.path.join("leak").exists());
}

#[test]
fn cli_test_checks_each_expectation_and_continues_after_failures() {
    let temp = TempDir::new("suite-expect");
    fs::write(
        temp.path.join("flow.dfl"),
        "(dfl 1) (agent a) (run a \"go\") (fail \"bad input\")",
    )
    .unwrap();
    let mut suite = String::from("(dfl 1 :type test)\n");
    for (name, expectations) in [
        ("status", "(expect :status success)"),
        ("default", "(expect :calls a 1)"),
        ("message", "(expect :error \"different\")"),
        ("count", "(expect :status failure) (expect :calls a 2)"),
        ("order", "(expect :status failure) (expect :order (a a))"),
        (
            "artifact",
            "(expect :status failure) (expect :artifact \"x\" \"wrong\")",
        ),
        ("expected", "(expect :error \"bad inp\")"),
        (
            "prompt",
            r#"(expect :status failure) (expect :prompt-contains a "wrong")"#,
        ),
        (
            "args",
            r#"(expect :status failure) (expect :args run-script ())"#,
        ),
        (
            "env",
            r#"(expect :status failure) (expect :env shell "K" "")"#,
        ),
        (
            "file",
            r#"(expect :status failure) (expect :file "f" "tex")"#,
        ),
        (
            "substring",
            r#"(expect :status failure) (expect :file-contains "f" "wrong")"#,
        ),
        (
            "artifact substring",
            r#"(expect :status failure) (expect :artifact-contains "x" "wrong")"#,
        ),
        ("exists", r#"(expect :status failure) (expect :exists "x")"#),
        (
            "absent",
            r#"(expect :status failure) (expect :absent (artifact "x"))"#,
        ),
    ] {
        suite.push_str(&format!(
            r#"(test "{name}" :workflow "flow.dfl"
  (mock a :output "ok" :writes (((artifact "x") "text") ("f" "text")))
  {expectations})
"#
        ));
    }
    fs::write(temp.path.join("suite.dfl"), suite).unwrap();
    let check = suite_cli(&temp)
        .args(["check", "suite.dfl"])
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    let output = suite_cli(&temp)
        .args(["test", "suite.dfl"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("PASS  expected"), "{stdout}");
    assert!(stdout.contains("1 passed, 14 failed"), "{stdout}");
}

#[test]
fn cli_test_discovers_project_suites_in_path_order_and_combines_results() {
    let temp = TempDir::new("project-tests");
    let root = temp.path.join(".dfl/tests");
    let nested = root.join("z");
    let run = || suite_cli(&temp).arg("test").output().unwrap();
    let assert_empty = || {
        let output = run();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"No test suites found in .dfl/tests/\n");
        assert!(output.stderr.is_empty());
    };
    assert_empty();
    fs::create_dir_all(&nested).unwrap();
    assert_empty();
    let flow = r#"(dfl 1) (return "ok")"#;
    for dir in [&root, &nested] {
        fs::write(dir.join("flow.dfl"), flow).unwrap();
    }
    let suite = r#"(dfl 1 :type test) (test "answer" :workflow "flow.dfl" (expect :return "ok"))"#;
    fs::write(temp.path.join("ignored.test.dfl"), "(").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, nested.join("cycle")).unwrap();
        std::os::unix::fs::symlink(
            temp.path.join("ignored.test.dfl"),
            root.join("link.test.dfl"),
        )
        .unwrap();
    }
    assert_empty();
    fs::write(nested.join("cases.dfl"), suite).unwrap();
    fs::write(root.join("a.test.dfl"), suite).unwrap();
    let output = run();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(),
        ".dfl/tests/a.test.dfl\nPASS  answer\n.dfl/tests/z/cases.dfl\nPASS  answer\n2 passed, 0 failed\n");
    fs::write(root.join("a.test.dfl"), suite.replace("ok", "wrong")).unwrap();
    fs::write(root.join("bad.test.dfl"), flow).unwrap();
    let output = run();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("1 passed, 1 failed, 1 invalid"), "{stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("bad.test.dfl"));
}

#[test]
fn cli_run_named_workflows_resolve_from_launch_directory_and_home() {
    let temp = TempDir::new("run-name");
    let home = temp.path.join("home");
    let project = temp.path.join(".dfl/workflows");
    let user = home.join(".dfl/workflows");
    let workspace = temp.path.join("work");
    for dir in [&project, &user, &workspace.join(".dfl/workflows")] {
        fs::create_dir_all(dir).unwrap();
    }
    for (path, marker) in [
        (project.join("local.dfl"), "project-only"),
        (user.join("shared.dfl"), "user-only"),
        (project.join("same.dfl"), "project-choice"),
        (user.join("same.dfl"), "user-choice"),
        (workspace.join(".dfl/workflows/local.dfl"), "wrong-root"),
        (temp.path.join("same.dfl"), "explicit-file"),
        (temp.path.join("work/local.dfl"), "explicit-path"),
        (temp.path.join("local"), "extensionless-path"),
    ] {
        fs::write(path, format!(r#"(dfl 1) (log "{marker}")"#)).unwrap();
    }
    fs::write(
        user.join("internal.dfl"),
        r#"(dfl 1 :hidden #t :name "Display title") (log "hidden-workflow")"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        suite_cli(&temp)
            .env("HOME", &home)
            .arg("run")
            .args(args)
            .args(["--workspace", "work", "--output", "jsonl"])
            .output()
            .unwrap()
    };
    for (args, marker) in [
        (&["local"][..], "project-only"),
        (&["shared"], "user-only"),
        (&["internal"], "hidden-workflow"),
        (&["same", "--scope", "project"], "project-choice"),
        (&["same", "--scope", "user"], "user-choice"),
        (&["same.dfl"], "explicit-file"),
        (&["./same.dfl"], "explicit-file"),
        (&["work/local.dfl"], "explicit-path"),
        (&["./local"], "extensionless-path"),
    ] {
        let output = run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(&format!(r#""message":"{marker}""#)),
            "{args:?}: {stdout}"
        );
    }

    let conflict = run(&["same"]);
    assert!(!conflict.status.success(), "{conflict:?}");
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    for hint in ["same", "--scope project", "--scope user"] {
        assert!(stderr.contains(hint), "{stderr}");
    }
    assert!(conflict.stdout.is_empty(), "{conflict:?}");
}

#[test]
fn cli_run_named_workflows_reject_missing_names_and_invalid_scopes() {
    let temp = TempDir::new("run-name-errors");
    let home = temp.path.join("home");
    let project = temp.path.join(".dfl/workflows");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(home.join(".dfl/workflows")).unwrap();
    let workflow = r#"(dfl 1) (log "must-not-run")"#;
    fs::write(
        project.join("local.dfl"),
        r#"(dfl 1 :name "alias") (log "must-not-run")"#,
    )
    .unwrap();
    fs::write(
        project.join("library.dfl"),
        "(dfl 1 :type library) (agent a)",
    )
    .unwrap();
    fs::write(home.join(".dfl/workflows/shared.dfl"), workflow).unwrap();
    fs::write(temp.path.join("file.dfl"), workflow).unwrap();
    for args in [
        &["missing"][..],
        &["alias"],
        &["library"],
        &["local.dfl"],
        &["./local"],
        &["local", "--scope", "user"],
        &["shared", "--scope", "project"],
        &["local", "--scope"],
        &["local", "--scope", "all"],
        &["local", "--scope", "global"],
        &["local", "--scope", "project", "--scope", "project"],
        &["file.dfl", "--scope", "project"],
        &["./file.dfl", "--scope", "user"],
        &["--scope", "project"],
    ] {
        let output = suite_cli(&temp)
            .env("HOME", &home)
            .arg("run")
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(!output.stderr.is_empty(), "{args:?}: {output:?}");
    }
    assert!(!temp.path.join(".dfl/runs").exists());
}

#[test]
fn cli_test_scopes_select_suites_and_resolve_workflows_by_origin() {
    let temp = TempDir::new("suite-scopes");
    let home = temp.path.join("home");
    let run = |args: &[&str]| {
        suite_cli(&temp)
            .env("HOME", &home)
            .args(args)
            .output()
            .unwrap()
    };
    for (base, origin) in [(&temp.path, "project"), (&home, "user")] {
        let tests = base.join(".dfl/tests/nested");
        let workflows = base.join(".dfl/workflows/lib");
        fs::create_dir_all(&tests).unwrap();
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("same.dfl"),
            format!(r#"(dfl 1) (return "{origin}")"#),
        )
        .unwrap();
        fs::write(
            tests.join("same.test.dfl"),
            format!(
                r#"(dfl 1 :type test)
(test "{origin}" :workflow "lib/same.dfl" (expect :return "{origin}"))"#
            ),
        )
        .unwrap();
    }
    let project = temp.path.join(".dfl");
    fs::write(
        home.join(".dfl/workflows/shared.dfl"),
        r#"(dfl 1) (return "shared")"#,
    )
    .unwrap();
    fs::write(
        project.join("workflows/local.dfl"),
        r#"(dfl 1) (return "shadow")"#,
    )
    .unwrap();
    fs::write(
        project.join("tests/local.dfl"),
        r#"(dfl 1) (return "local")"#,
    )
    .unwrap();
    fs::write(
        project.join("tests/extra.test.dfl"),
        r#"(dfl 1 :type test)
(test "fallback" :workflow "shared.dfl" (expect :return "shared"))
(test "local" :workflow "local.dfl" (expect :return "local"))"#,
    )
    .unwrap();
    for (args, count) in [
        (&["test"][..], 3),
        (&["test", "--scope", "project"], 3),
        (&["test", "--scope", "user"], 1),
        (&["test", "--scope", "all"], 4),
        (&["test", "home/.dfl/tests/nested/same.test.dfl"], 1),
    ] {
        let output = run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(&format!("{count} passed, 0 failed")),
            "{text}"
        );
        assert_eq!(text.contains("PASS  user"), count != 3);
    }
    let user_file = "home/.dfl/tests/nested/same.test.dfl";
    assert!(run(&["check", user_file]).status.success());
    fs::remove_file(home.join(".dfl/workflows/lib/same.dfl")).unwrap();
    for action in ["check", "test"] {
        assert!(
            !run(&[action, user_file]).status.success(),
            "must not use project workflow"
        );
    }
    #[cfg(unix)]
    {
        let target = project.join("workflows/lib/same.dfl");
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(project.join("tests/local.dfl"), target).unwrap();
        let out = run(&["check", ".dfl/tests/nested/same.test.dfl"]);
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("outside"),
            "{out:?}"
        );
    }
}

#[test]
fn cli_test_rejects_bad_arguments_invalid_suites_and_unsafe_paths() {
    let temp = TempDir::new("suite-validation");
    let dir = temp.path.join("cases");
    fs::create_dir(&dir).unwrap();
    let workflow = "(dfl 1) (agent a) (return \"ok\")";
    fs::write(dir.join("flow.dfl"), workflow).unwrap();
    fs::write(temp.path.join("outside.dfl"), workflow).unwrap();
    let suite = dir.join("suite.dfl");
    let valid = r#"(test "one" :workflow "flow.dfl" (expect :status success))"#;
    fs::write(&suite, format!("(dfl 1 :type test) {valid}")).unwrap();
    for args in [
        &["test", "cases/flow.dfl"][..],
        &["test", "missing.test.dfl"],
        &["test", "--scope"],
        &["test", "--scope", "global"],
        &["test", "--scope", "all", "cases/suite.dfl"],
        &["test", "cases/suite.dfl", "extra"],
        &["test", "cases/suite.dfl", "--dry-run"],
        &["run", "cases/suite.dfl", "--dry-run"],
    ] {
        let output = suite_cli(&temp).args(args).output().unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
    }
    let mut invalid = vec![
        String::new(),
        format!("{valid} {valid}"),
        valid.replace("flow.dfl", "../outside.dfl"),
        valid.replace("flow.dfl", &dir.join("flow.dfl").to_string_lossy()),
        valid.replace("(expect :status success)", ""),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.dfl", dir.join("link.dfl")).unwrap();
        invalid.push(valid.replace("flow.dfl", "link.dfl"));
    }
    for form in [
        r#"(mock a :output "a" :error "b")"#,
        r#"(mock a :output "a") (mock a :output "b")"#,
        r#"(mock-shell :outputs ())"#,
        r#"(mock-shell :responses ())"#,
        r#"(mock-script :responses ((:output "a" :error "b")))"#,
        r#"(mock-run draft :responses ((:output "a")) :output "b")"#,
        r#"(mock-file "child.dfl" :responses ((:output "" :writes (("../x" "bad")))))"#,
        r#"(mock-gate review :decision maybe)"#,
        r#"(mock-gate review :responses ((:decision revise :comment " ") (:decision approve)))"#,
        r#"(mock-gate review :responses ((:output "approve")))"#,
        r#"(mock-gate review :decision approve :responses ((:decision reject)))"#,
        "(real-shell)",
        "(real-script build)",
        ":integration false (real-shell)",
        ":integration #f (real-script)",
        r#":integration #t (real-shell check) (mock-shell check :output "ok")"#,
        r#":integration #t (mock-script :output "ok") (real-script)"#,
        r#"(expect :args run-script ("ok" 1))"#,
        r#"(expect :env shell "NAME")"#,
        r#"(expect :prompt-contains a #t)"#,
        r#"(expect :file "../escape" "bad")"#,
        r#"(expect :file-contains "/absolute" "bad")"#,
        r#"(expect :artifact-contains "../escape" "bad")"#,
        r#"(expect :exists (artifact "../escape"))"#,
        r#"(expect :absent "../escape")"#,
        r#"(mock-shell on-fail :output "ok")"#,
        r#"(fixture "../escape" "bad")"#,
        r#"(mock a :output "ok" :writes (("../escape" "bad")))"#,
        r#"(expect :artifact "../escape" "bad")"#,
        "(expect :calls a -1)",
        "(expect :unknown a)",
    ] {
        invalid.push(format!(
            r#"(test "bad" :workflow "flow.dfl" {form} (expect :status success))"#
        ));
    }
    for body in invalid {
        fs::write(&suite, format!("(dfl 1 :type test) {body}")).unwrap();
        for action in ["check", "test"] {
            let output = suite_cli(&temp).arg(action).arg(&suite).output().unwrap();
            assert!(!output.status.success(), "{action} {body}: {output:?}");
        }
    }
}

#[test]
fn example_config_profiles_are_optional() {
    let init = include_str!("../examples/init.dfl");
    let actions = dfl::config::parse_config(init).expect("init example must parse");
    let defaults = dfl::config::evaluate(&actions).expect("init example must evaluate");
    for name in ["pi", "codex"] {
        assert!(defaults.for_adapter(name).models.is_empty());
    }
    let mut enabled = String::from("(dfl 1)\n");
    for block in init
        .split("\n\n")
        .filter(|block| block.contains(";; (adapter "))
    {
        let lines = block
            .lines()
            .skip_while(|line| !line.starts_with(";; (adapter "));
        for line in lines {
            enabled.push_str(line.strip_prefix(";; ").unwrap());
            enabled.push('\n');
        }
    }
    let actions = dfl::config::parse_config(&enabled).unwrap();
    let config = dfl::config::evaluate(&actions).unwrap();
    for name in ["pi", "codex"] {
        let selected = config.for_adapter(name);
        selected.validate_agent_vars().unwrap();
        for profile in ["fast", "smart"] {
            assert!(
                selected.models.contains_key(profile),
                "missing {name} profile {profile}"
            );
        }
    }
    assert!(defaults.codex_flags().is_empty());
    assert_eq!(config.codex_flags(), &["--no-subagents"]);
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
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        Ok(None)
    }
}

#[test]
fn missing_declared_output_is_an_error() {
    let temp = TempDir::new("missing-output");
    let source = r#"
        (dfl 1)
        (agent a)
        (run a "x" :writes ("out.md"))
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
        (agent a)
        (run a "x" :reads ("missing.md") :writes ("out.md"))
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

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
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
        Ok(None)
    }
}

const ARTIFACT_PROGRAM: &str = r#"
(dfl 1)
(agent planner)
(agent coder)
(run planner "plan"
  :writes ((artifact "plan.md")))
(until (and (exists? (artifact "review.md"))
              (starts-with? (read-file (artifact "review.md")) "STATUS: approved"))
  :max 2
  (run coder "code"
  :reads ((artifact "plan.md"))
  :writes ((artifact "review.md") "task.md")))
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
        (agent a)
        (run a "x" :reads ((artifact "review.md")))
    "#;
    let program = parse_program(read_source).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
    assert!(err.message.contains("review.md"));

    let write_source = r#"
        (dfl 1)
        (agent a)
        (run a "x" :writes ((artifact "review.md")))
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
          :restrictions "Do not push."
          :instructions "Follow the rules."
          :model ("default" "high"))
        (run a "x"
          :writes ("out.md" "logdir.txt" "mode.txt" "instructions.txt" "model.txt" "thinking.txt"))
    "#;
    let program = parse_program(source).unwrap();
    let command = concat!(
        "printf ok > out.md; ",
        "printf '%s\\n' \"$DFL_RUN_LOGS_DIR\" > logdir.txt; ",
        "printf '%s\\n' \"${DFL_MODE-unset}\" > mode.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_INSTRUCTIONS\" > instructions.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_MODEL\" > model.txt; ",
        "printf '%s\\n' \"$DFL_AGENT_THINKING\" > thinking.txt"
    );
    let mut runner = SubprocessRunner::new(Some(command.into()), None);
    let config = "(dfl 1)\n(set :models ((fast \"provider/fast\" \"low\") (default \"provider/model\" \"medium\") (smart \"provider/smart\" \"high\")))\n";
    run_with_config(&program, &temp.path, &mut runner, config).unwrap();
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
        "unset"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("instructions.txt"))
            .unwrap()
            .trim(),
        "Follow the rules.\n\nRestrictions:\nDo not push."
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
    assert!(
        run_json.contains(r#""instructions":"Follow the rules.\n\nRestrictions:\nDo not push.""#)
    );
    assert!(run_json.contains("\"model\":\"provider/model\",\"thinking\":\"high\""));
}

#[cfg(unix)]
#[test]
fn nested_dfl_run_does_not_inherit_parent_log_dir() {
    let temp = TempDir::new("nested-log-dir");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(log \"nested child\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(
        &parent,
        "(dfl 1)\n(agent worker)\n(run worker \"x\" :writes (\"out.txt\"))\n",
    )
    .unwrap();
    let nested = format!(
        "{} run child.dfl --config {} && printf ok > out.txt",
        shell_path(Path::new(env!("CARGO_BIN_EXE_dfl"))),
        shell_path(&config)
    );
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&parent)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--config")
        .arg(&config)
        .arg("--agent-command")
        .arg(&nested)
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_PI_CMD")
        .env_remove("DFL_AGENT_CMD")
        .env_remove("DFL_LOG_DIR")
        .env_remove("PI_BIN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(temp.path.join("out.txt").exists());

    let runs: Vec<PathBuf> = fs::read_dir(temp.path.join(".dfl/runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(runs.len(), 2, "expected parent and child runs: {runs:?}");
    for run in &runs {
        let logs = run.join("logs");
        assert!(
            logs.join("run.jsonl").is_file(),
            "missing run log in {}",
            logs.display()
        );
        for entry in fs::read_dir(&logs).unwrap() {
            let entry = entry.unwrap();
            assert!(
                !entry.path().is_dir(),
                "nested log directory inside {}: {}",
                logs.display(),
                entry.path().display()
            );
        }
    }
}

#[test]
fn restrictions_require_nonblank_literal_text() {
    for value in [r#""""#, r#"" \t\n""#, "#t", "()"] {
        let source = format!(r#"(dfl 1) (agent a :restrictions {value}) (run a "x")"#);
        let err = dfl::check_source(&source).unwrap_err();
        assert!(err.message.contains(":restrictions"), "{err:?}");
    }
}

#[test]
fn instructions_are_validated() {
    let empty = "(dfl 1)\n(agent a :instructions \" \")\n(run a \"x\")\n";
    assert!(dfl::check_source(empty).is_err());
    let wrong_type = "(dfl 1)\n(agent a :instructions #t)\n(run a \"x\")\n";
    assert!(parse_program(wrong_type).is_err());
    let program = parse_program(
        "(dfl 1)\n(agent a :instructions \"Role\" :model (\"m\" \"max\"))\n(run a \"x\")\n",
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
        "(dfl 1)\n(agent a :model \" \")\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :model (\"m\" \"ultra\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :model (\"m\" \"high\" \"extra\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :model ())\n(run a \"x\")\n",
    ] {
        assert!(dfl::check_source(bad).is_err(), "source: {bad}");
    }
    let wrong_type = "(dfl 1)\n(agent a :model 3)\n(run a \"x\")\n";
    assert!(parse_program(wrong_type).is_err());
}

#[test]
fn generate_form_is_rejected() {
    let source = r#"
        (dfl 1)
        (generate "run.dfl" "make a workflow")
    "#;
    let err = parse_program(source).unwrap_err();
    assert!(
        err.message.contains("unknown form 'generate'"),
        "error: {}",
        err.message
    );
}

#[test]
fn artifact_paths_must_be_safe() {
    let bad_reads = r#"
        (dfl 1)
        (agent a)
        (run a "x" :reads ((artifact "../review.md")))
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

    for path in [r"dir/..\\review.md", r"dir\\../review.md"] {
        let source = format!(r#"(dfl 1) (return (artifact "{path}"))"#);
        let err = dfl::check_source(&source).unwrap_err();
        assert!(
            err.message.contains("must not contain '..'"),
            "{path}: {err}"
        );
    }
    dfl::check_source(r#"(dfl 1) (return (artifact "dir/review..draft\\notes.md"))"#).unwrap();
}

#[test]
fn computed_paths_reject_parent_components_between_mixed_separators() {
    let temp = TempDir::new("mixed-path-separators");
    for expr in [
        r#"(concat "dir/" ".." "\\file")"#,
        r#"(concat "dir\\" ".." "/file")"#,
    ] {
        let source = format!(r#"(dfl 1) (if (exists? {expr}) (log "found"))"#);
        let program = dfl::check_source(&source).unwrap();
        let err = run_program(&program, &temp.path, &mut EmptyRunner).unwrap_err();
        assert!(
            err.message.contains("must not contain '..'"),
            "{expr}: {err}"
        );
    }
}

struct PromptRunner {
    dirs: Mutex<Option<RunDirs>>,
    prompts: Mutex<Vec<String>>,
}

impl AgentRunner for PromptRunner {
    fn configure_run(&self, dirs: &RunDirs) {
        *self.dirs.lock().unwrap() = Some(dirs.clone());
    }

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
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
        Ok(None)
    }
}

#[test]
fn external_prompt_expands_in_agents_and_run_file() {
    let temp = TempDir::new("run-file");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
(dfl 1)
(agent worker)
(run worker "Child: {{prompt}}"
  :reads ((artifact "in.md"))
  :writes ((artifact "out.md")))
"#,
    )
    .unwrap();
    let source = r#"
(dfl 1)
(agent setup)
(run setup "setup"
  :writes ((artifact "in.md")))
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
        (agent a)
        (run a "Task: {{prompt}}")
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
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
}

#[test]
fn root_self_include_is_rejected_before_reexecution() {
    let temp = TempDir::new("root-cycle");
    let source = r#"
        (dfl 1)
        (agent step)
        (run step "x")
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

    fs::create_dir(work.join("data")).unwrap();
    fs::write(work.join("data/input.md"), "input").unwrap();
    symlink("data", work.join("internal")).unwrap();
    symlink(work.join("internal"), work.join("safe-chain")).unwrap();
    symlink(work.join("data"), outside.join("back")).unwrap();
    symlink(outside.join("back"), work.join("chain")).unwrap();
    symlink("link/back", work.join("nested")).unwrap();
    let program = parse_program(
        r#"(dfl 1)
        (if (not (exists? "internal/input.md")) (fail "missing input"))
        (if (exists? "internal/future/out.md") (fail "unexpected output"))
        (if (not (exists? "safe-chain/input.md")) (fail "missing chained input"))
        (if (exists? "safe-chain/future/out.md") (fail "unexpected chained output"))"#,
    )
    .unwrap();
    run_program(&program, &work, &mut EmptyRunner).unwrap();

    // Each path returns to data, sometimes entirely within one declared component.
    for prefix in ["link/back", "chain", "nested"] {
        for suffix in ["input.md", "future/out.md"] {
            let source = format!(r#"(dfl 1) (if (exists? "{prefix}/{suffix}") (log "found"))"#);
            let program = parse_program(&source).unwrap();
            let err = run_program(&program, &work, &mut EmptyRunner).unwrap_err();
            assert!(err.message.contains("outside"), "{prefix}/{suffix}: {err}");
        }
    }

    symlink("missing", work.join("dangling")).unwrap();
    symlink("cycle", work.join("cycle")).unwrap();
    for path in ["dangling/out.md", "cycle/out.md"] {
        let source = format!(r#"(dfl 1) (if (exists? "{path}") (log "found"))"#);
        let program = parse_program(&source).unwrap();
        let err = run_program(&program, &work, &mut EmptyRunner).unwrap_err();
        assert!(err.message.contains(path), "{err}");
    }

    let predicate = r#"
        (dfl 1)
        (if (starts-with? (read-file "link/secret.md") "secret")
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
        (agent a)
        (run a "x" :writes ("link/out.md"))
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
        (agent a :workspace "link")
        (run a "x")
    "#;
    let program = parse_program(workspace_escape).unwrap();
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
        fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
            let dirs = self.dirs.lock().unwrap().clone().expect("run dirs");
            std::os::unix::fs::symlink(&self.target, dirs.artifacts_dir.join("out.md"))
                .expect("create artifact symlink");
            Ok(None)
        }
    }
    fs::write(outside.join("stolen.md"), "x").unwrap();
    let artifact_escape = r#"
        (dfl 1)
        (agent a)
        (run a "x" :writes ((artifact "out.md")))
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
            "(dfl 1)\n(agent a)\n(run a \"x\")\n",
        ),
        (
            "001-agent.stderr.log",
            Some("true"),
            "(dfl 1)\n(agent a)\n(run a \"x\")\n",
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
fn run_log_rechecks_destination_after_shell_step() {
    let temp = TempDir::new("run-log-reopen");
    let work = temp.path.join("work");
    fs::create_dir(&work).unwrap();
    let target = temp.path.join("target");
    fs::write(&target, "safe").unwrap();
    let program = parse_program(
        r#"(dfl 1)
(shell """
  mv "$DFL_RUN_LOG" original && ln -s "$PWD/../target" "$DFL_RUN_LOG"
  """)
(shell "touch continued")"#,
    )
    .unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let result = run_program(&program, &work, &mut runner);
    assert!(work.join("original").is_file());
    assert_eq!(fs::read_to_string(target).unwrap(), "safe");
    let err = result.unwrap_err();
    assert!(err.message.contains("run.jsonl"), "{err}");
    assert!(!work.join("continued").exists());
}

#[cfg(unix)]
#[test]
fn cli_resume_rejects_retargeted_external_log_root() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("resume-log-root");
    let work = temp.path.join("work");
    let logs = temp.path.join("logs");
    let alias = temp.path.join("alias");
    let outside = temp.path.join("outside");
    fs::create_dir(&work).unwrap();
    fs::create_dir(&logs).unwrap();
    symlink(&logs, &alias).unwrap();
    let config = temp.path.join("init.dfl");
    let program = temp.path.join("task.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        &program,
        "(dfl 1)\n(shell \"test -f ready && touch continued\")\n",
    )
    .unwrap();
    let first = cli_run(&program, &work, Some(&alias), &config)
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let run = only_run_dir(&work);
    let id = run.file_name().unwrap().to_str().unwrap();
    let original = logs.join(id).join("run.jsonl");
    let before = fs::read_to_string(&original).unwrap();
    fs::write(work.join("ready"), "").unwrap();

    fs::create_dir_all(outside.join(id)).unwrap();
    let target = outside.join(id).join("run.jsonl");
    fs::write(&target, "safe").unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&outside, &alias).unwrap();
    let rejected = cli_resume(id, &work).output().unwrap();
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success());
    assert!(
        stderr.contains("log directory") && stderr.contains("original target"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "safe");
    assert_eq!(fs::read_dir(outside.join(id)).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(&original).unwrap(), before);
    assert!(!work.join("continued").exists());

    fs::remove_file(&alias).unwrap();
    symlink("logs", &alias).unwrap();
    let resumed = cli_resume(id, &work).output().unwrap();
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(work.join("continued").is_file());
    let after = fs::read_to_string(original).unwrap();
    assert!(after.starts_with(&before));
    assert!(after.contains("\"type\":\"run_resume\""));
}

#[cfg(unix)]
#[test]
fn cli_resume_rejects_redirecting_per_run_logs_within_the_allowed_root() {
    for mode in ["external", "header", "default"] {
        let temp = TempDir::new(&format!("resume-log-dir-{mode}"));
        let work = temp.path.join("work");
        fs::create_dir(&work).unwrap();
        let config = temp.path.join("init.dfl");
        let program = temp.path.join("task.dfl");
        let external = temp.path.join("logs");
        let header = if mode == "header" {
            r#"(dfl 1 :log-dir "logs")"#
        } else {
            "(dfl 1)"
        };
        fs::write(&config, "(dfl 1)\n").unwrap();
        fs::write(
            &program,
            format!("{header}\n(shell \"test -f ready && touch continued\")\n"),
        )
        .unwrap();
        let override_dir = (mode == "external").then_some(external.as_path());
        let first = cli_run(&program, &work, override_dir, &config)
            .output()
            .unwrap();
        assert_eq!(first.status.code(), Some(1));
        let run = only_run_dir(&work);
        let id = run.file_name().unwrap().to_str().unwrap();
        let logs = match mode {
            "external" => external.join(id),
            "header" => work.join("logs").join(id),
            _ => run.join("logs"),
        };
        let other = logs.with_file_name("other-run");
        fs::create_dir(&other).unwrap();
        let target = other.join("run.jsonl");
        fs::write(&target, "safe").unwrap();
        let saved = logs.with_file_name("original");
        fs::rename(&logs, &saved).unwrap();
        std::os::unix::fs::symlink("other-run", &logs).unwrap();
        fs::write(work.join("ready"), "").unwrap();

        let rejected = cli_resume(id, &work).output().unwrap();
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert_eq!(fs::read_to_string(&target).unwrap(), "safe", "{mode}");
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1, "{mode}");
        assert!(!work.join("continued").exists(), "{mode}");
        assert!(!rejected.status.success(), "{mode}");
        assert!(
            stderr.contains("log directory") && stderr.contains("original target"),
            "{mode}: {stderr}"
        );

        fs::remove_file(&logs).unwrap();
        fs::rename(saved, logs).unwrap();
        let resumed = cli_resume(id, &work).output().unwrap();
        assert!(resumed.status.success(), "{mode}: {resumed:?}");
        assert!(work.join("continued").is_file());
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
        .env_remove("DFL_LOG_DIR")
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
            (agent a)
            (run a "x" :reads ("~/in.md"))"#,
        r#"(dfl 1)
            (agent a)
            (run a "x" :writes ((artifact "~/out.md")))"#,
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
        (agent a)
        (run a "x" :reads ("missing.md"))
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
        (agent coder)
        (run coder "x"
          :writes ((artifact "review.md")))
        (until (and (exists? (artifact "review.md"))
                    (starts-with? (read-file (artifact "review.md")) "STATUS: approved"))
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

#[cfg(unix)]
#[test]
fn standalone_artifact_expressions_reject_unsafe_links() {
    use std::os::unix::fs::symlink;

    struct Setup;
    impl AgentRunner for Setup {
        fn run_id(&self) -> Option<&str> {
            Some("test")
        }

        fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
            let base = workspace.join(".dfl/runs/test/artifacts");
            if agent.name == "redirect" {
                fs::rename(&base, base.with_file_name("moved")).unwrap();
                symlink("moved", &base).unwrap();
            } else {
                let tmp = base.with_file_name("tmp");
                symlink(&tmp, base.join("outside")).unwrap();
                symlink(&base, tmp.join("back")).unwrap();
                symlink("missing", base.join("dangling")).unwrap();
            }
            Ok(None)
        }
    }

    for (agent, expr) in [
        ("links", r#"(artifact "outside")"#),
        // The final directory is inside artifacts, but the first link leaves it.
        ("links", r#"(concat "path=" (artifact "outside/back"))"#),
        ("links", r#"(artifact "dangling")"#),
        (
            "links",
            r#"(concat "path=" (artifact "dangling/future.md"))"#,
        ),
        ("redirect", r#"(artifact "future.md")"#),
    ] {
        let temp = TempDir::new("standalone-artifact-links");
        let source = format!(
            r#"(dfl 1)
            (agent {agent})
            (run {agent} "Set up links")
            (return {expr})"#
        );
        let program = parse_program(&source).unwrap();
        let err = run_program(&program, &temp.path, &mut Setup).expect_err(expr);
        assert_eq!(err.phase, dfl::error::Phase::Runtime, "{expr}: {err}");
        assert_eq!(
            err.span.unwrap().line,
            source.lines().count(),
            "{expr}: {err}"
        );
    }
}

#[cfg(unix)]
#[test]
fn standalone_artifact_expressions_preserve_existing_and_future_paths() {
    let temp = TempDir::new("standalone-artifact-paths");
    fs::create_dir(temp.path.join("state")).unwrap();
    std::os::unix::fs::symlink("state", temp.path.join(".dfl")).unwrap();
    let source = r#"(dfl 1)
        (agent planner)
        (run planner "Create plan.md")
        (return (concat (artifact "plan.md") "|" (artifact "future/final draft.md")))"#;
    let file = temp.path.join("task.dfl");
    fs::write(&file, source).unwrap();
    let mut runner = ArtifactRunner {
        run_dirs: Mutex::new(None),
        calls: AtomicUsize::new(0),
    };
    let output = dfl::interp::run_program_from_file_with_config_and_params_captured(
        &parse_program(source).unwrap(),
        &temp.path,
        &mut runner,
        &Default::default(),
        &file,
        &Default::default(),
        &Default::default(),
    )
    .unwrap()
    .unwrap();
    let base = only_run_dir(&temp.path).join("artifacts");
    let plan = base.join("plan.md");
    let future = base.join("future/final draft.md");
    assert!(plan.is_file());
    assert!(!future.exists());
    assert_eq!(output, format!("{}|{}", plan.display(), future.display()));
}

#[cfg(unix)]
#[test]
fn artifact_predicates_reject_a_redirected_run_artifacts_directory() {
    use std::os::unix::fs::symlink;

    struct Redirect;
    impl AgentRunner for Redirect {
        fn run_id(&self) -> Option<&str> {
            Some("test")
        }

        fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
            let base = workspace.join(".dfl/runs/test/artifacts");
            if agent.name == "prepare" {
                fs::write(base.join("doc"), "ready").unwrap();
                return Ok(Some(base.display().to_string()));
            }
            // Keep the file readable and inside the run, but change the base target.
            fs::rename(&base, base.with_file_name("moved")).unwrap();
            symlink("moved", &base).unwrap();
            Ok(None)
        }
    }

    for predicate in [
        r#"(exists? (artifact "doc"))"#,
        r#"(equal? (read-file (artifact "doc")) "ready")"#,
        r#"(exists? (concat (output "prepare") "/doc"))"#,
        r#"(equal? (read-file (concat (output "prepare") "/doc")) "ready")"#,
    ] {
        let temp = TempDir::new("artifact-predicate-redirect");
        fs::create_dir(temp.path.join("state")).unwrap();
        symlink("state", temp.path.join(".dfl")).unwrap();
        let source = format!(
            r#"(dfl 1)
            (agent prepare)
            (agent redirect)
            (run prepare "Create the artifact")
            (if (not {predicate}) (fail "Expected the original artifact"))
            (run redirect "Redirect the artifact directory")
            (if {predicate} (log "Unexpected access"))"#
        );
        let program = parse_program(&source).unwrap();
        let err = run_program(&program, &temp.path, &mut Redirect).expect_err(predicate);
        assert_eq!(err.phase, dfl::error::Phase::Runtime, "{predicate}: {err}");
        assert_eq!(
            err.span.unwrap().line,
            source.lines().count(),
            "{predicate}: {err}"
        );
    }
}

#[test]
fn predicates_support_or_concat_and_short_circuit() {
    let temp = TempDir::new("predicates");
    fs::write(temp.path.join("public.md"), "STATUS: approved\nnotes\n").unwrap();
    let source = r#"
        (dfl 1)
        (agent trap)
        (if (and #t (contains? (read-file "public.md") (concat "STAT" "US")))
          (log "ok")
          (run trap "x" :writes ("never.md")))
        (if (or (exists? "missing.md")
                (starts-with? (read-file "public.md") "STATUS: approved"))
          (log "ok")
          (run trap "x" :writes ("never.md")))
        (if (equal? (exists? "public.md") #t)
          (log "ok")
          (run trap "x" :writes ("never.md")))
        (if (not (or #f (exists? "missing.md")))
          (log "ok")
          (run trap "x" :writes ("never.md")))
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
        (agent a)
        (run a "x"
          :writes ("out.md"))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = DryRunRunner::default();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(!temp.path.join("out.md").exists());

    let missing_read = r#"
        (dfl 1)
        (agent a)
        (run a "x"
          :reads ("missing.md")
          :writes ("out.md"))
    "#;
    let program = parse_program(missing_read).unwrap();
    let mut runner = DryRunRunner::default();
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("declared input"));
}

#[cfg(unix)]
fn shell_path(path: &Path) -> String {
    dfl::runner::shell_quote(path.to_str().unwrap())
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
fn cli_run(program: &Path, workspace: &Path, log_dir: Option<&Path>, config: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
    command
        .arg("run")
        .arg(program)
        .arg("--workspace")
        .arg(workspace)
        .arg("--config")
        .arg(config);
    if let Some(log_dir) = log_dir {
        command.arg("--log-dir").arg(log_dir);
    }
    for key in [
        "DFL_ADAPTER",
        "DFL_PI_CMD",
        "DFL_CODEX_CMD",
        "DFL_AGENT_CMD",
        "DFL_LOG_DIR",
        "PI_BIN",
    ] {
        command.env_remove(key);
    }
    command
}

#[cfg(unix)]
const ADAPTER_CONFIG: &str = r#"(dfl 1)
(set :adapter "codex")
(adapter pi :command "subpi"
  :models ((fast "pi-fast") (default "pi-default") (smart "pi-smart" "low")))
(adapter codex :command "subcodex" :flags ("--yolo")
  :models ((fast "cx-fast") (default "cx-default") (smart "cx-smart" "high")))
"#;

#[cfg(unix)]
#[test]
fn adapter_selection_switches_commands_and_profiles_in_dry_run() {
    let temp = TempDir::new("adapter-dry-run");
    let config = temp.path.join("init.dfl");
    let program = temp.path.join("task.dfl");
    fs::write(&config, ADAPTER_CONFIG).unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(agent worker :model smart :tools ("read") :exclude-tools ("bash")
  :pi-flags ("--offline"))
(run worker "task")"#,
    )
    .unwrap();
    let dry_run = |args: &[&str], env_cmd: Option<&str>| {
        let mut command = cli_run(&program, &temp.path, None, &config);
        if let Some(cmd) = env_cmd {
            command.env("DFL_CODEX_CMD", cmd);
        }
        let output = command.arg("--dry-run").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let pi = dry_run(&["--adapter", "pi"], None);
    for arg in [
        "subpi --offline",
        "--tools read",
        "--exclude-tools bash",
        "--model pi-smart --thinking low",
    ] {
        assert!(pi.contains(arg), "missing {arg}: {pi}");
    }
    assert!(!pi.contains("--yolo"), "{pi}");
    let configured = dry_run(&[], None);
    let from_env = dry_run(&[], Some("env-codex"));
    fs::write(
        &config,
        ADAPTER_CONFIG.replace(":adapter \"codex\"", ":adapter \"pi\""),
    )
    .unwrap();
    for (stdout, expected) in [
        (configured, "subcodex"),
        (from_env, "env-codex"),
        (
            dry_run(
                &["--adapter", "codex", "--codex-command", "cli-codex"],
                Some("env-codex"),
            ),
            "cli-codex",
        ),
    ] {
        let argv = stdout
            .lines()
            .find(|line| line.contains(&format!("{expected} app-server --stdio")))
            .unwrap_or_else(|| panic!("missing {expected} argv: {stdout}"));
        assert!(stdout.contains("codex flags: --yolo"), "{stdout}");
        assert!(stdout.contains("model: cx-smart"), "{stdout}");
        assert!(stdout.contains("thinking: high"), "{stdout}");
        assert!(
            !argv.contains("--yolo") && !argv.contains("--model"),
            "{argv}"
        );
        for ignored in ["--offline", "--tools", "--exclude-tools"] {
            assert!(!argv.contains(ignored), "{argv}");
        }
    }
}

#[cfg(unix)]
#[test]
fn adapters_select_models_only_from_explicit_references() {
    let temp = TempDir::new("adapter-optional-default");
    let config = temp.path.join("init.dfl");
    let program = temp.path.join("task.dfl");
    for adapter in ["pi", "codex"] {
        let dry_run = |profiles: &str, global: &str, agent: &str| {
            fs::write(
                &config,
                format!(r#"(dfl 1) (adapter {adapter} :models ((fast "f") (smart "s") {profiles})) {global}"#),
            )
            .unwrap();
            fs::write(
                &program,
                format!(r#"(dfl 1) (agent a {agent}) (run a "task")"#),
            )
            .unwrap();
            cli_run(&program, &temp.path, None, &config)
                .args(["--adapter", adapter, "--dry-run"])
                .output()
                .unwrap()
        };
        let default = r#"(default "custom-model" "high")"#;
        for profiles in ["", default] {
            let output = dry_run(profiles, "", "");
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8(output.stdout).unwrap();
            let command = if adapter == "pi" {
                "pi --mode json"
            } else {
                "codex app-server --stdio"
            };
            assert!(text.contains(command), "{text}");
            assert!(
                !text.contains("--model") && !text.contains("model:"),
                "{text}"
            );
        }
        let global = r#"(set :agent-vars (model "default"))"#;
        for (vars, agent) in [(global, ""), ("", ":model default")] {
            let output = dry_run(default, vars, agent);
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(text.contains("model: custom-model"), "{text}");
            assert_eq!(
                text.contains("--model custom-model"),
                adapter == "pi",
                "{text}"
            );

            let output = dry_run("", vars, agent);
            assert!(!output.status.success(), "{output:?}");
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains("unknown model profile 'default'"), "{error}");
            assert!(error.contains("available profiles: fast, smart"), "{error}");
        }
    }
}

#[cfg(unix)]
#[test]
fn adapter_sections_allow_omitted_options_and_legacy_pi_config() {
    let temp = TempDir::new("adapter-options");
    let config = temp.path.join("init.dfl");
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1) (agent a) (run a \"task\")").unwrap();
    fs::write(&config, "(dfl 1) (adapter pi) (adapter codex)").unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .args(["--adapter", "codex", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("codex app-server --stdio"), "{stdout}");
    assert!(!stdout.contains("--yolo"), "{stdout}");
    assert!(!stdout.contains("--model"), "{stdout}");

    fs::write(
        &config,
        r#"(dfl 1)
(set :pi-command "legacy-pi" :models ((fast "f") (default "legacy-model") (smart "s")))
(adapter codex :command "subcodex")"#,
    )
    .unwrap();
    fs::write(
        &program,
        r#"(dfl 1) (agent a :model default) (run a "task")"#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("legacy-pi --mode json"), "{stdout}");
    assert!(stdout.contains("--model legacy-model"), "{stdout}");
}

// Share the stdio handshake with mixed Pi/Codex fixtures, including the PTY stub.
#[cfg(unix)]
macro_rules! codex_stub {
    ($body:literal) => {
        concat!(r#"#!/bin/sh
set -eu
start_turn() {
  IFS= read -r init
  case "$init" in *'"method":"initialize"'*) ;; *) exit 21;; esac
  echo '{"id":1,"result":{}}'
  IFS= read -r ready
  case "$ready" in *'"method":"initialized"'*) ;; *) exit 22;; esac
  IFS= read -r thread
  case "$thread" in
    *'"method":"thread/start"'*'"ephemeral":'"$1"*)
      id=${2:-$(printf '00000000-0000-4000-8000-%012d' "$$")} ;;
    *'"method":"thread/resume"'*)
      [ "$1" = false ]
      rest=${thread#*'"threadId":"'}
      id=${rest%%'"'*}
      [ -n "$id" ] ;;
    *) exit 23;;
  esac
  printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id"
  IFS= read -r turn
  case "$turn" in *'"method":"turn/start"'*'"threadId":"'"$id"'"'*) ;; *) exit 24;; esac
  echo '{"id":3,"result":{"turn":{"id":"t","status":"inProgress"}}}'
}
finish_turn() {
  printf '{"method":"item/completed","params":{"threadId":"%s","turnId":"t","item":{"id":"a","type":"agentMessage","text":"%s"}}}\n' "$id" "$1"
  printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"%s","turnId":"t","tokenUsage":{"total":{"inputTokens":%s,"cachedInputTokens":%s,"outputTokens":%s}}}}\n' "$id" "${2:-1}" "${3:-0}" "${4:-1}"
  printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"t","status":"completed"}}}\n' "$id"
  if IFS= read -r extra; then exit 25; fi
}
fail_turn() {
  printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"t","status":"failed"}}}\n' "$id"
  exit 7
}
"#, $body)
    };
}

#[cfg(unix)]
fn codex_workflow(workspace: &Path) -> Command {
    codex_program(
        workspace,
        r#"(dfl 1)
(agent writer :model smart :tools ("read") :exclude-tools ("bash")
  :pi-flags ("--offline"))
(agent reviewer :model smart :tools ())
(run writer "write")
(run reviewer "review {{output:writer}}")"#,
    )
}

#[cfg(unix)]
fn codex_program(workspace: &Path, source: &str) -> Command {
    codex_program_with_script(
        workspace,
        source,
        codex_stub!(
            r#"
if [ "$*" = 'mcp list --json' ]; then
    if [ -f pause-discovery ]; then
        echo "$$" > discovery.pid
        exec sleep 30
    fi
    if [ -f inventory.json ]; then exec cat inventory.json; fi
    printf '%s\n' '[{"name":"not-requested","enabled":true}]'
    exit 0
fi
touch server-started
[ "$*" = 'app-server --stdio -c mcp_servers.not-requested.enabled=false' ]
start_turn true
case "$thread" in
  *'"model":"cx-smart"'*'"model_reasoning_effort":"high"'*'"approvalPolicy":"never","sandbox":"danger-full-access"'*) ;;
  *) exit 13;;
esac
case "$turn" in *'"text":"You are DFL agent '*'\n\n'"$DFL_AGENT_PROMPT"'"}]}}') ;; *) exit 16;; esac
printf '%s|%s\n' "$DFL_AGENT_NAME" "$DFL_AGENT_PROMPT" >> calls.log
if [ "$DFL_AGENT_NAME" = reviewer ] && [ -f fail-review ]; then
    printf '%s\n' 'review failed' >&2
    fail_turn
fi
finish_turn 'final answer' 100 30 20
"#
        ),
    )
}

#[cfg(unix)]
fn codex_program_with_script(workspace: &Path, source: &str, script: &str) -> Command {
    let config = workspace.join("init.dfl");
    let program = workspace.join("task.dfl");
    fs::write(&config, ADAPTER_CONFIG).unwrap();
    fs::write(&program, source).unwrap();
    write_executable(&workspace.join("subcodex"), script);
    let home = workspace.join("codex-home");
    fs::create_dir_all(&home).unwrap();
    let mut command = cli_run(&program, workspace, None, &config);
    command.env("CODEX_HOME", home);
    command.env("PATH", format!("{}:/usr/bin:/bin", workspace.display()));
    command
}

#[cfg(unix)]
#[test]
fn codex_combines_literal_restrictions_once_per_call() {
    let temp = TempDir::new("codex-restrictions");
    let output = codex_program_with_script(
        &temp.path,
        r#"(dfl 1 :params ())
(agent reviewer :instructions "Check facts." :restrictions "Do not edit {{file}}.")
(run reviewer "first")
(run reviewer "second")"#,
        codex_stub!(
            r#"
if [ "$*" = 'mcp list --json' ]; then echo '[]'; exit 0; fi
[ "$*" = 'app-server --stdio' ]
start_turn true
printf '%s\n' "$thread" >> instructions.log
printf '%s\n' "$id" >> ids
finish_turn done
"#
        ),
    )
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = fs::read_to_string(temp.path.join("instructions.log")).unwrap();
    let requests = parse_jsonl_stdout(&log);
    assert_eq!(requests.len(), 2);
    for request in requests {
        let params = request.get("params").unwrap();
        assert!(params.get("threadId").is_none());
        assert_eq!(
            params.str_field("developerInstructions"),
            "Check facts.\n\nRestrictions:\nDo not edit {{file}}."
        );
    }
    let ids = fs::read_to_string(temp.path.join("ids")).unwrap();
    assert_ne!(ids.lines().next(), ids.lines().nth(1));
}

#[cfg(unix)]
#[test]
fn codex_app_server_hands_off_output_and_records_jsonl_and_usage() {
    let temp = TempDir::new("codex-output");
    let output = codex_workflow(&temp.path)
        .args(["--output", "jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(temp.path.join("calls.log")).unwrap(),
        "writer|write\nreviewer|review final answer\n"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let stats = events
        .iter()
        .find(|event| event.kind() == "stats")
        .unwrap_or_else(|| panic!("missing stats: {stdout}"));
    assert_eq!(stats.u64_field("turns"), 2);
    assert_eq!(stats.u64_field("cache_read_tokens"), 60);
    assert_eq!(stats.u64_field("output_tokens"), 40);
    assert_eq!(stats.u64_field("total_tokens"), 240);
    let logs = only_run_dir(&temp.path).join("logs");
    for log in ["001-agent.jsonl", "002-agent.jsonl"] {
        let raw = fs::read_to_string(logs.join(log)).unwrap();
        assert_eq!(
            event_types(&parse_jsonl_stdout(&raw)),
            [
                "thread.started",
                "turn.started",
                "item.completed",
                "turn.completed"
            ]
        );
    }
}

#[cfg(unix)]
#[test]
fn codex_compact_aliases_preserve_commands_in_jsonl_and_expanded_details() {
    let temp = TempDir::new("codex-activity");
    let output = codex_program_with_script(
        &temp.path,
        "(dfl 1) (agent writer :model smart) (run writer \"read\")",
        codex_stub!(r#"
if [ "$*" = 'mcp list --json' ]; then echo '[]'; exit 0; fi
start_turn true
for phase in started completed; do
  printf '{"method":"item/%s","params":{"threadId":"%s","turnId":"t","item":{"id":"c","type":"commandExecution","command":"cat notes.md","commandActions":[{"type":"read","name":"notes.md","path":"notes.md","command":"private-action-command"}],"exitCode":0}}}\n' "$phase" "$id"
done
finish_turn done
"#),
    ).args(["--output", "jsonl"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let tool = events.iter().find(|event| event.kind() == "tool").unwrap();
    assert_eq!(tool.str_field("tool"), "bash");
    assert_eq!(tool.str_field("detail"), "\"cat notes.md\"");
    let log = fs::read_to_string(only_run_dir(&temp.path).join("logs/001-agent.jsonl")).unwrap();
    assert!(log.contains("command_action"));
    assert!(!log.contains("private-action-command"));
    for expanded in [false, true] {
        let mut replay = dfl::adapters::pi::ToolReplay::default();
        let (_, block) = log
            .lines()
            .find_map(|line| replay.event(&dfl::json::parse_json_line(line).unwrap(), expanded))
            .unwrap();
        assert_eq!(block.contains("cat notes.md"), expanded, "{block}");
        assert_eq!(block.contains("bash"), expanded, "{block}");
        assert_eq!(block.contains("read"), !expanded, "{block}");
        assert!(block.contains("notes.md"), "{block}");
    }
}

#[cfg(unix)]
#[test]
fn codex_checks_combined_usage_and_preserves_execution_errors() {
    for (tokens, exit, expected_error) in [
        (1, 0, None),
        (2, 0, Some("overflow")),
        (2, 7, Some("exited with an error")),
    ] {
        let temp = TempDir::new("codex-usage-limit");
        let output = codex_program_with_script(
            &temp.path,
            r#"(dfl 1)
(agent first)
(agent second)
(run first "one")
(run second "two")"#,
            codex_stub!(
                r#"
if [ "$*" = 'mcp list --json' ]; then echo '[]'; exit 0; fi
start_turn true
if [ "$DFL_AGENT_NAME" = first ]; then
  finish_turn done 18446744073709551614 0 0
else
  finish_turn done 0 0 "$SECOND_TOKENS"
  exit "$SECOND_EXIT"
fi
"#
            ),
        )
        .env("SECOND_TOKENS", tokens.to_string())
        .env("SECOND_EXIT", exit.to_string())
        .args(["--output", "jsonl"])
        .output()
        .unwrap();
        assert_eq!(
            output.status.success(),
            expected_error.is_none(),
            "{output:?}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("panicked"),
            "{output:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let events = parse_jsonl_stdout(&stdout);
        let done = events.last().unwrap();
        assert_eq!(done.kind(), "done", "{stdout}");
        if let Some(error) = expected_error {
            assert_eq!(done.str_field("status"), "failed");
            assert!(done.str_field("error").contains(error), "{stdout}");
            assert_eq!(done.u64_field("failed"), 1);
        }
        let stats = events_of(&events, "stats");
        assert_eq!(stats.len(), 1, "{stdout}");
        let log = fs::read_to_string(only_run_dir(&temp.path).join("logs/run.jsonl")).unwrap();
        let history = parse_jsonl_stdout(&log);
        let ends = events_of(&history, "step_end");
        assert_eq!(ends.len(), 2);
        assert!(ends[0].get("stats_rejected").is_none());
        assert_eq!(
            ends[1].get("stats_rejected").and_then(TestJson::as_bool),
            expected_error.map(|_| true),
            "{log}"
        );
        let accepted = u64::from(expected_error.is_none());
        assert_eq!(stats[0].u64_field("turns"), 1 + accepted);
        assert_eq!(stats[0].u64_field("output_tokens"), accepted);
        // TestJson stores numbers as f64, which cannot distinguish MAX from MAX - 1.
        let total = u64::MAX - 1 + accepted;
        assert!(
            stdout.contains(&format!(r#""total_tokens":{total},"#)),
            "{stdout}"
        );
    }
}

#[cfg(unix)]
#[test]
fn codex_failure_and_resume_preserve_adapter_flags_profiles_and_output() {
    let temp = TempDir::new("codex-resume");
    let fail = temp.path.join("fail-review");
    fs::write(&fail, "").unwrap();
    let first = codex_workflow(&temp.path).output().unwrap();
    assert!(!first.status.success());
    let run = only_run_dir(&temp.path);
    let stderr = fs::read_to_string(run.join("logs/002-agent.stderr.log")).unwrap();
    assert!(stderr.contains("review failed"), "{stderr}");
    fs::remove_file(fail).unwrap();
    fs::remove_file(temp.path.join("init.dfl")).unwrap();
    let resumed = cli_resume(run.file_name().unwrap().to_str().unwrap(), &temp.path)
        .env("CODEX_HOME", temp.path.join("codex-home"))
        .env("PATH", format!("{}:/usr/bin:/bin", temp.path.display()))
        .env("DFL_ADAPTER", "pi")
        .env("DFL_CODEX_CMD", "missing-codex")
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(
        fs::read_to_string(temp.path.join("calls.log")).unwrap(),
        "writer|write\nreviewer|review final answer\nreviewer|review final answer\n"
    );
}

#[cfg(unix)]
#[test]
fn codex_interrupt_during_mcp_discovery_bypasses_on_fail_and_resumes() {
    let temp = TempDir::new("codex-interrupt");
    let pause = temp.path.join("pause-discovery");
    fs::write(&pause, "").unwrap();
    let mut child = codex_program(
        &temp.path,
        r#"(dfl 1)
(agent writer :model smart)
(run writer "write" :on-fail (shell "touch recovered"))"#,
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let discovery = temp.path.join("discovery.pid");
    assert!(wait_for(Duration::from_secs(5), || {
        fs::read_to_string(&discovery).is_ok_and(|s| !s.is_empty())
    }));
    let pid = fs::read_to_string(discovery)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());
    if !wait_for(Duration::from_secs(8), || {
        child.try_wait().unwrap().is_some()
    }) {
        let _ = child.kill();
        panic!("dfl did not exit after SIGINT during MCP discovery");
    }
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert!(!pid_is_alive(pid));
    assert!(!temp.path.join("server-started").exists());
    let run = only_run_dir(&temp.path);
    let journal = fs::read_to_string(run.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"interrupted\""), "{journal}");

    fs::remove_file(pause).unwrap();
    let resumed = cli_resume(run.file_name().unwrap().to_str().unwrap(), &temp.path)
        .env("CODEX_HOME", temp.path.join("codex-home"))
        .env("PATH", format!("{}:/usr/bin:/bin", temp.path.display()))
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(!temp.path.join("recovered").exists());
    assert_eq!(
        fs::read_to_string(temp.path.join("calls.log")).unwrap(),
        "writer|write\n"
    );
}

#[cfg(unix)]
#[test]
fn codex_rechecks_step_logs_after_mcp_discovery_before_truncating() {
    for suffix in ["jsonl", "stderr.log"] {
        let temp = TempDir::new("codex-log-reopen");
        let work = temp.path.join("work");
        fs::create_dir(&work).unwrap();
        let target = temp.path.join("target");
        fs::write(&target, "safe").unwrap();
        let output = codex_program_with_script(
            &work,
            r#"(dfl 1) (agent writer) (run writer "write")"#,
            r#"#!/bin/sh
set -eu
if [ "$*" = 'mcp list --json' ]; then
    log="${DFL_STEP_LOG%.jsonl}.$LOG_SUFFIX"
    rm "$log"
    ln -s "$PWD/../target" "$log"
    echo '[]'
    exit 0
fi
touch server-started
"#,
        )
        .env("LOG_SUFFIX", suffix)
        .output()
        .unwrap();
        let name = format!("001-agent.{suffix}");
        assert!(only_run_dir(&work).join("logs").join(&name).is_symlink());
        assert_eq!(fs::read_to_string(target).unwrap(), "safe", "{name}");
        assert!(!work.join("server-started").exists());
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&name), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn codex_rejects_log_directory_redirected_during_mcp_discovery() {
    let temp = TempDir::new("codex-log-directory");
    let work = temp.path.join("work");
    fs::create_dir(&work).unwrap();
    let names = ["001-agent.jsonl", "001-agent.stderr.log", "run.jsonl"];
    for name in names {
        fs::write(temp.path.join(name), "safe").unwrap();
    }
    let output = codex_program_with_script(
        &work,
        r#"(dfl 1) (agent writer) (run writer "write")"#,
        r#"#!/bin/sh
set -eu
if [ "$*" = 'mcp list --json' ]; then
    mv "$DFL_RUN_LOGS_DIR" original
    ln -s "$PWD/.." "$DFL_RUN_LOGS_DIR"
    echo '[]'
    exit 0
fi
touch server-started
"#,
    )
    .output()
    .unwrap();
    assert!(only_run_dir(&work).join("logs").is_symlink());
    assert!(!output.status.success());
    assert!(!work.join("server-started").exists());
    for name in names {
        assert_eq!(
            fs::read_to_string(temp.path.join(name)).unwrap(),
            "safe",
            "{name}"
        );
    }
}

#[cfg(unix)]
#[test]
fn codex_rejects_malformed_mcp_inventory_without_logging_credentials() {
    for inventory in [
        r#"[{"token":"credential-marker""#,
        r#"[{"name":"docs","enabled":"true","token":"credential-marker"}]"#,
    ] {
        let temp = TempDir::new("codex-invalid-inventory");
        fs::write(temp.path.join("inventory.json"), inventory).unwrap();
        let output = codex_workflow(&temp.path).output().unwrap();
        assert!(!output.status.success());
        assert!(!temp.path.join("server-started").exists());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("invalid Codex MCP"), "{stderr}");
        assert!(!stderr.contains("credential-marker"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("credential-marker"));
        let run = only_run_dir(&temp.path);
        let logs = fs::read_dir(run.join("logs"))
            .unwrap()
            .map(|entry| entry.unwrap().path());
        for path in logs.chain(std::iter::once(run.join("journal.jsonl"))) {
            let data = fs::read_to_string(&path).unwrap();
            assert!(!data.contains("credential-marker"), "leak in {path:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn both_adapters_reject_missing_skill_paths() {
    let temp = TempDir::new("missing-skill-path");
    let mut command = codex_program(
        &temp.path,
        r#"(dfl 1) (agent a :skills ("missing/path")) (run a "task")"#,
    );
    command.arg("--dry-run");
    for adapter in ["pi", "codex"] {
        let output = command.env("DFL_ADAPTER", adapter).output().unwrap();
        assert!(!output.status.success(), "{adapter}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("skill path 'missing/path' does not exist"),
            "{adapter}: {output:?}"
        );
    }
}

#[cfg(unix)]
const RECORD_CODEX: &str = codex_stub!(
    r#"
case " $* " in
    *' mcp list '*) phase=mcp ;;
    *' app-server --stdio '*) phase=server ;;
    *) exit 11 ;;
esac
prefix=$DFL_AGENT_NAME.$phase
printf '%s\n' "$@" > "$prefix.args"
printf '%s' "$CODEX_HOME" > "$prefix.home"
if [ -f "$CODEX_HOME/config.toml" ]; then
    cp "$CODEX_HOME/config.toml" "$prefix.config"
fi
for arg in "$@"; do
    [ "$arg" != --profile ] || exit 12
done
for profile in "$CODEX_HOME"/*.config.toml; do
    [ ! -e "$profile" ] || exit 13
done
if [ "$phase" = mcp ]; then
    printf '[]\n'
    exit 0
fi
start_turn true
printf '%s\n' "$turn" > "$prefix.stdin"
if [ "$DFL_AGENT_NAME" = "${DFL_TEST_FAIL_AGENT:-}" ]; then fail_turn; fi
finish_turn done
"#
);

#[cfg(unix)]
#[test]
fn codex_rejects_non_utf8_skill_before_discovery_even_in_dry_run() {
    let temp = TempDir::new("codex-invalid-skill");
    fs::write(temp.path.join("bad.md"), [0xff]).unwrap();
    let mut command = codex_program_with_script(
        &temp.path,
        r#"(dfl 1) (agent a :skills ("bad.md")) (run a "task")"#,
        RECORD_CODEX,
    );
    for dry_run in [false, true] {
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot read skill file")
                && stderr.contains("bad.md")
                && stderr.contains("UTF-8"),
            "{stderr}"
        );
        assert!(!temp.path.join("a.mcp.args").exists());
        assert!(!temp.path.join("a.server.args").exists());
    }
}

#[cfg(unix)]
#[test]
fn codex_explicit_skills_disable_discovery_and_select_skill_in_prompt() {
    let temp = TempDir::new("codex-skills");
    let skill = temp.path.join("skills/foo");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: 'review'\ndescription: >-\n  Review the \"diff\"\n  for errors.\nmetadata:\n  description: unrelated\n---\nPRIVATE BODY",
    )
    .unwrap();
    let skill = skill.canonicalize().unwrap();
    for (dir, metadata) in [
        (
            "other-dir",
            "name: editor # unrelated\ndescription: 'Edit the author''s work.' # unrelated",
        ),
        ("ignored", "name: ignored\ndescription: unrelated"),
    ] {
        let path = temp.path.join(".agents/skills").join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("SKILL.md"),
            format!("---\n{metadata}\n---\nPRIVATE BODY"),
        )
        .unwrap();
    }
    fs::write(temp.path.join("plain.md"), "description: PRIVATE BODY").unwrap();
    let mut command = codex_program_with_script(
        &temp.path,
        r#"(dfl 1)
(agent empty :skills ())
(agent selected :skills ("skills/foo" "skill:editor" "plain.md"))
(agent automatic)
(run empty "task") (run selected "task") (run automatic "task")"#,
        RECORD_CODEX,
    );
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    for agent in ["empty", "selected", "automatic"] {
        let args = fs::read_to_string(temp.path.join(format!("{agent}.server.args"))).unwrap();
        let stdin = fs::read_to_string(temp.path.join(format!("{agent}.server.stdin"))).unwrap();
        for setting in [
            "skills.include_instructions=false",
            "skills.bundled.enabled=false",
        ] {
            assert_eq!(
                args.contains(&format!("-c\n{setting}\n")),
                agent != "automatic",
                "{agent}: {args}"
            );
        }
        let turn = dfl::json::parse_json_line(&stdin).unwrap();
        let input = turn
            .get("params")
            .unwrap()
            .get("input")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(input.len(), 1);
        assert_eq!(input[0].get("type").unwrap().as_str(), Some("text"));
        let text = input[0].get("text").unwrap().as_str().unwrap();
        assert!(
            !text.contains("PRIVATE BODY") && !text.contains("unrelated"),
            "{text}"
        );
        if agent != "selected" {
            assert!(
                !text.contains("catalog") && !text.contains("SKILL.md"),
                "{text}"
            );
            continue;
        }
        assert!(text.contains("only when relevant") && text.contains("task"));
        let catalog = dfl::json::parse_json_line(text.lines().nth(1).unwrap()).unwrap();
        let entries = catalog.as_array().unwrap();
        assert_eq!(entries.len(), 3);
        for (entry, (name, description, file)) in entries.iter().zip([
            (
                "review",
                "Review the \"diff\" for errors.",
                "skills/foo/SKILL.md",
            ),
            (
                "editor",
                "Edit the author's work.",
                ".agents/skills/other-dir/SKILL.md",
            ),
            ("plain", "", "plain.md"),
        ]) {
            assert_eq!(entry.get("name").unwrap().as_str(), Some(name));
            assert_eq!(
                entry.get("description").unwrap().as_str(),
                Some(description)
            );
            assert_eq!(
                entry.get("location").unwrap().as_str(),
                temp.path.join(file).canonicalize().unwrap().to_str()
            );
        }
    }
    let dry = command.arg("--dry-run").output().unwrap();
    assert!(dry.status.success(), "{dry:?}");
    let stdout = String::from_utf8_lossy(&dry.stdout);
    let skills: Vec<_> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("skills:"))
        .collect();
    assert_eq!(skills.len(), 2, "{stdout}");
    assert_eq!(skills[0], "skills: (none)");
    assert!(skills[1].contains(skill.to_str().unwrap()), "{stdout}");
    assert!(!skills[1].contains("ignored"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn agent_codex_flags_apply_only_to_codex_app_server() {
    let temp = TempDir::new("agent-codex-flags");
    let mut command = codex_program_with_script(
        &temp.path,
        r#"(dfl 1)
(agent a :codex-flags ("--no-subagents" "--strict-config"))
(run a "task")"#,
        RECORD_CODEX,
    );
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let args = fs::read_to_string(temp.path.join("a.server.args")).unwrap();
    assert!(
        args.contains("-c\nfeatures.multi_agent=false\n-c\nfeatures.multi_agent_v2=false\n"),
        "{args}"
    );
    assert!(args.lines().any(|arg| arg == "--strict-config"), "{args}");
    assert_eq!(
        fs::read_to_string(temp.path.join("a.mcp.args")).unwrap(),
        "mcp\nlist\n--json\n"
    );
    let pi = command
        .args(["--adapter", "pi", "--dry-run"])
        .output()
        .unwrap();
    assert!(pi.status.success(), "{pi:?}");
    let stdout = String::from_utf8_lossy(&pi.stdout);
    let argv = stdout
        .lines()
        .find(|line| line.contains("pi argv:"))
        .unwrap();
    for flag in ["--no-subagents", "--strict-config", "features.multi_agent"] {
        assert!(!argv.contains(flag), "{argv}");
    }
}

#[test]
fn agent_codex_flags_reject_adapter_owned_and_conflicting_flags() {
    for (flags, expected) in [
        (r#""--yolo""#, "--yolo"),
        (r#""--model" "other""#, "--model"),
        (r#""--subagents" "--no-subagents""#, "conflict"),
    ] {
        let source = format!(r#"(dfl 1) (agent a :codex-flags ({flags})) (run a "task")"#);
        let error = parse_program(&source).unwrap_err().to_string();
        assert!(error.contains(expected), "{flags}: {error}");
    }
}

#[cfg(unix)]
#[test]
fn codex_preserves_file_login_home_and_cleans_up_temporary_homes() {
    for authenticated in [false, true] {
        for fail in [false, true] {
            let temp = TempDir::new("codex-isolation");
            let mut command = codex_program_with_script(
                &temp.path,
                r#"(dfl 1)
(agent writer)
(agent reviewer)
(run writer "write") (run reviewer "review")"#,
                RECORD_CODEX,
            );
            let home = temp.path.join("codex-home").canonicalize().unwrap();
            command.env("CODEX_HOME", &home);
            let config = "model = \"fixture\"\n";
            fs::write(home.join("config.toml"), config).unwrap();
            if authenticated {
                fs::write(home.join("auth.json"), "{}").unwrap();
            }
            if fail {
                command.env("DFL_TEST_FAIL_AGENT", "reviewer");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.success(), !fail, "{output:?}");
            let mut identities = Vec::new();
            for agent in ["writer", "reviewer"] {
                let mut phases = Vec::new();
                for phase in ["mcp", "server"] {
                    let read = |key| {
                        fs::read_to_string(temp.path.join(format!("{agent}.{phase}.{key}")))
                            .unwrap()
                    };
                    let child = PathBuf::from(read("home"));
                    let args = read("args");
                    assert!(!args.contains("--profile"), "{args}");
                    assert_eq!(read("config"), config);
                    if authenticated {
                        assert_eq!(child, home);
                    } else {
                        assert_ne!(child, home);
                        assert!(!child.exists(), "leaked {child:?}");
                    }
                    phases.push(child);
                }
                assert_eq!(phases[0], phases[1]);
                identities.push(phases.remove(0));
            }
            assert_eq!(identities[0] == identities[1], authenticated);
            assert_eq!(
                fs::read_to_string(home.join("config.toml")).unwrap(),
                config
            );
            if authenticated {
                assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "{}");
            }
            assert_eq!(
                fs::read_dir(&home).unwrap().count(),
                if authenticated { 2 } else { 1 }
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn codex_ignores_pi_tool_conflicts_but_pi_rejects_them() {
    let temp = TempDir::new("codex-tool-conflicts");
    let mut command = codex_program(
        &temp.path,
        r#"(dfl 1)
(agent writer :model smart :tools () :mcp ("docs") :pi-flags ("--no-extensions"))
(run writer "write")"#,
    );
    fs::write(
        temp.path.join("inventory.json"),
        r#"[{"name":"docs","enabled":true},{"name":"not-requested","enabled":true}]"#,
    )
    .unwrap();
    let pi = command.env("DFL_ADAPTER", "pi").output().unwrap();
    assert!(!pi.status.success());
    let stderr = String::from_utf8_lossy(&pi.stderr);
    assert!(
        stderr.contains(":tools () conflicts with non-empty :mcp"),
        "{stderr}"
    );
    let codex = command.args(["--adapter", "codex"]).output().unwrap();
    assert!(codex.status.success(), "{codex:?}");
    assert_eq!(
        fs::read_to_string(temp.path.join("calls.log")).unwrap(),
        "writer|write\n"
    );
}

#[cfg(unix)]
fn named_parallel_fixture(workspace: &Path) {
    fs::create_dir(workspace.join("codex-home")).unwrap();
    fs::write(workspace.join("init.dfl"), "(dfl 1)\n").unwrap();
    fs::write(
        workspace.join("task.dfl"),
        r#"(dfl 1)
(agent reviewer)
(parallel
  (run check-facts reviewer "facts" :writes ("facts"))
  (run check-style reviewer "style" :writes ("style")))
(run reviewer "{{output:check-facts}}-{{output:check-style}}" :reads ("facts" "style") :writes ("facts-style"))
(return (output "reviewer"))"#,
    )
    .unwrap();
    write_executable(
        &workspace.join("fake-agent"),
        codex_stub!(
            r#"
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
if [ "$1" = app-server ]; then start_turn true; fi
[ "$DFL_AGENT_NAME" = reviewer ]
[ "$DFL_AGENT_WRITES" = "$PWD/$DFL_AGENT_PROMPT" ]
case "$DFL_AGENT_PROMPT" in
  facts|style) [ -z "$DFL_AGENT_READS" ] ;;
  facts-style) [ "$DFL_AGENT_READS" = "$PWD/facts
$PWD/style" ] ;;
  *) exit 1 ;;
esac
# Finish step 2 first, whichever branch was scheduled first.
if [ "$DFL_STEP" = 1 ]; then
  n=0
  until grep -q '"type":"step_end"' "$DFL_RUN_LOG"; do
    n=$((n + 1)); [ "$n" -lt 500 ] || exit 9
    sleep 0.01
  done
fi
printf '%s' "$DFL_AGENT_PROMPT" > "$DFL_AGENT_WRITES"
if [ "$1" = app-server ]; then
  finish_turn "$DFL_AGENT_PROMPT"
  exit 0
fi
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$DFL_AGENT_PROMPT"
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
        ),
    );
}

#[cfg(unix)]
#[test]
fn named_parallel_runs_keep_identity_and_separate_outputs() {
    for adapter in ["pi", "codex"] {
        let temp = TempDir::new("named-parallel");
        named_parallel_fixture(&temp.path);
        let mut command = cli_run(
            &temp.path.join("task.dfl"),
            &temp.path,
            None,
            &temp.path.join("init.dfl"),
        );
        command
            .env("CODEX_HOME", temp.path.join("codex-home"))
            .args(["--adapter", adapter, &format!("--{adapter}-command")])
            .arg(temp.path.join("fake-agent"));
        let output = command.output().unwrap();
        assert!(output.status.success(), "{adapter}: {output:?}");
        assert_eq!(
            fs::read_to_string(temp.path.join("facts-style")).unwrap(),
            "facts-style"
        );
        let plain = String::from_utf8_lossy(&output.stdout);
        assert!(!plain.contains("◆ result"), "{adapter}: {plain}");
        for (text, label) in [
            ("facts", "reviewer check-facts"),
            ("style", "reviewer check-style"),
            ("facts-style", "reviewer"),
        ] {
            assert!(
                plain.contains(&format!(" {label}:\n    {text}\n")),
                "{adapter}: {plain}"
            );
        }

        let output = command.args(["--output", "jsonl"]).output().unwrap();
        assert!(output.status.success(), "{adapter}: {output:?}");
        let events = parse_jsonl_stdout(&String::from_utf8_lossy(&output.stdout));
        let finals = events_of(&events, "agent_final");
        assert_eq!(finals.len(), 3, "{adapter}: {events:?}");
        for (name, text) in [
            ("check-facts", "facts"),
            ("check-style", "style"),
            ("reviewer", "facts-style"),
        ] {
            let answer = finals.iter().find(|e| e.str_field("text") == text).unwrap();
            assert_eq!(answer.str_field("agent"), "reviewer");
            for kind in ["step_start", "step_end", "trace"] {
                let event = events_of(&events, kind)
                    .into_iter()
                    .find(|e| e.u64_field("step") == answer.u64_field("step"))
                    .unwrap();
                assert_eq!(event.str_field("agent"), "reviewer");
                if kind != "trace" {
                    assert_eq!(event.str_field("name"), name);
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn native_pi_adapter_runs_agent() {
    let temp = TempDir::new("native-pi");
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
{
  printf 'ARGS=%s\n' "$*"
} >> "__ARGS__"
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf ok > out.md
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
              :restrictions "Do not push."
              :model ("default" "high")
              :tools ("read" "write"))
            (run worker "do task"
              :writes ("out.md"))
        "#,
    )
    .unwrap();
    let tokens = vec![stub.display().to_string()];
    let mut runner = SubprocessRunner::pi(tokens, None).unwrap();
    let config = "(dfl 1)\n(set :models ((fast \"provider/fast\" \"low\") (default \"provider/model\" \"medium\") (smart \"provider/smart\" \"high\")))\n";
    run_with_config(&agent_program, &temp.path, &mut runner, config).unwrap();
    assert!(temp.path.join("out.md").exists());
    let args = fs::read_to_string(&args_file).unwrap();
    assert!(args.contains("--mode json --no-session"));
    assert!(args.contains("--append-system-prompt"));
    assert!(args.contains(
        "--append-system-prompt You are a careful worker.\n\nRestrictions:\nDo not push."
    ));
    assert!(args.contains("--tools read,write"));
    assert!(args.contains("--no-mcp"));
    assert!(args.contains("--model provider/model"));
    assert!(args.contains("--thinking high"));
    assert!(args.contains("do task"));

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
            (agent writer)
            (run writer "x"
              :writes ("out.md"))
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
    fs::write(&fallback_config, "(dfl 1)\n").unwrap();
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
fn explicit_adapter_overrides_agent_command() {
    let temp = TempDir::new("adapter-precedence");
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
        "(dfl 1)\n(agent writer)\n(run writer \"x\" :writes (\"out.md\"))\n",
    )
    .unwrap();

    // Explicit config :adapter wins over CLI --agent-command.
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        format!(
            "(dfl 1)\n(set :adapter \"pi\" :pi-command \"{}\")\n",
            stub.display()
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--agent-command")
        .arg("false")
        .env_remove("DFL_ADAPTER")
        .env_remove("DFL_PI_CMD")
        .env_remove("DFL_AGENT_CMD")
        .env_remove("PI_BIN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(args_file.is_file());

    // Env DFL_ADAPTER=pi wins over config :agent-command.
    let _ = fs::remove_file(&args_file);
    let _ = fs::remove_file(temp.path.join("out.md"));
    let config = temp.path.join("agent-command.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-command \"false\")\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .env("DFL_ADAPTER", "pi")
        .env("PI_BIN", &stub)
        .env_remove("DFL_PI_CMD")
        .env_remove("DFL_AGENT_CMD")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(args_file.is_file());
}

#[cfg(unix)]
#[test]
fn agent_vars_config_defaults_merge_and_inherit_run_file() {
    let temp = TempDir::new("agent-vars-config");
    let args_file = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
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
            "(dfl 1)\n(set :adapter \"pi\" :pi-command \"{}\" :pi-flags (\"--no-approve\"))\n(set :models ((fast \"fast/model\") (default \"default/model\") (smart \"smart/model\") (global \"global/model\") (large \"provider/large\" \"high\")))\n(set :agent-vars (model \"global\" thinking \"low\"))\n",
            stub.display()
        ),
    )
    .unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent a)
            (agent b :model ("large" "max"))
            (agent c :model "large")
            (run a "x" :writes ("a.md"))
            (run b "y" :writes ("b.md"))
            (run c "z" :writes ("c.md"))
        "#,
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file \"child.dfl\" \"x\")\n").unwrap();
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
    assert_eq!(lines.len(), 3, "args: {args}");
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

    assert!(
        dfl::config::parse_config("(dfl 1)\n(set :agent-vars (thinking \"ultra\"))\n").is_err()
    );
    assert!(dfl::config::parse_config(
        "(dfl 1)\n(set :models ((fast \"f\") (default \"m\" \"ultra\") (smart \"s\")))\n"
    )
    .is_err());
    let actions = dfl::config::parse_config(
        "(dfl 1)\n(set :models ((fast \"f\") (default \"m\") (smart \"s\")) :agent-vars (model \"missing\"))\n",
    )
    .unwrap();
    assert!(dfl::config::evaluate(&actions)
        .unwrap()
        .for_adapter("pi")
        .validate_agent_vars()
        .is_err());
}

#[cfg(unix)]
#[test]
fn unknown_model_profile_is_rejected() {
    let temp = TempDir::new("unknown-model-profile");
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :models ((fast \"provider/fast\") (default \"provider/model\") (smart \"provider/smart\")))\n",
    )
    .unwrap();
    let program = temp.path.join("program.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :model (\"missing\" \"high\"))\n(run a \"x\")\n",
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
fn model_reference_without_models_warns_and_falls_back() {
    let temp = TempDir::new("model-without-config");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("program.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :model (\"fast\" \"high\"))\n(run a \"x\")\n",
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
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("--model"), "stdout: {stdout}");
    assert!(stdout.contains("--thinking high"), "stdout: {stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: agent 'a': unknown model profile 'fast'; no :models configured"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("the adapter's default model"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn agent_vars_model_without_models_warns_and_falls_back() {
    let temp = TempDir::new("agent-vars-without-config");
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :agent-vars (model \"default\" thinking \"high\"))\n",
    )
    .unwrap();
    let program = temp.path.join("program.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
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
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("--model"), "stdout: {stdout}");
    assert!(stdout.contains("--thinking high"), "stdout: {stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "warning: :agent-vars: unknown model profile 'default'; no :models configured"
        ),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn cli_check_reports_model_profile_warnings_and_errors() {
    let temp = TempDir::new("check-model-profiles");
    let empty_config = temp.path.join("empty.dfl");
    fs::write(&empty_config, "(dfl 1)\n").unwrap();
    let open_program = temp.path.join("open.dfl");
    fs::write(
        &open_program,
        "(dfl 1)\n(agent a :model \"missing\")\n(run a \"x\")\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(&open_program)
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
        stdout.contains("agents 1  statements 1"),
        "stdout: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .contains("warning: agent 'a': unknown model profile 'missing'; no :models configured"),
        "stderr: {stderr}"
    );

    let open_cfg = temp.path.join("open-init.dfl");
    fs::write(
        &open_cfg,
        "(dfl 1)\n(set :agent-vars (model \"default\"))\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(&open_cfg)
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
    assert!(stdout.contains("config  forms 1"), "stdout: {stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "warning: :agent-vars: unknown model profile 'default'; no :models configured"
        ),
        "stderr: {stderr}"
    );

    let strict_config = temp.path.join("strict.dfl");
    fs::write(
        &strict_config,
        "(dfl 1)\n(set :models ((fast \"f\") (default \"d\") (smart \"s\")))\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(&open_program)
        .arg("--config")
        .arg(&strict_config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("agent 'a': unknown model profile 'missing'")
            && stderr.contains("available profiles: default, fast, smart"),
        "stderr: {stderr}"
    );
}

#[test]
fn cli_check_uses_selected_profiles_for_resource_children_only() {
    let temp = TempDir::new("check-child-profiles");
    fs::write(
        temp.path.join("init.dfl"),
        r#"(dfl 1)
(adapter pi :models ((fast "f") (default "d") (smart "s")))
(adapter codex :models ((fast "f") (default "d") (smart "s") (review "r")))"#,
    )
    .unwrap();
    fs::write(
        temp.path.join("root.dfl"),
        r##"(dfl 1)
(agent a :model smart)
(run-file #"child.dfl")
(run-file "dynamic.dfl")
(run-file (artifact "generated.dfl"))"##,
    )
    .unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent a :model review)\n(run a \"Check\")",
    )
    .unwrap();
    fs::write(
        temp.path.join("dynamic.dfl"),
        "(dfl 1)\n(agent b :model missing)\n(run b \"Check\")",
    )
    .unwrap();
    let check = |adapter: &str| {
        suite_cli(&temp)
            .args([
                "check",
                "root.dfl",
                "--config",
                "init.dfl",
                "--adapter",
                adapter,
            ])
            .output()
            .unwrap()
    };
    let pi = check("pi");
    assert!(!pi.status.success(), "{pi:?}");
    let stderr = String::from_utf8_lossy(&pi.stderr);
    assert!(stderr.contains("child.dfl:2:"), "{stderr}");
    assert!(
        stderr.contains("agent 'a': unknown model profile 'review'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("available profiles: default, fast, smart"),
        "{stderr}"
    );

    let codex = check("codex");
    assert!(codex.status.success(), "{codex:?}");
    assert!(
        String::from_utf8_lossy(&codex.stdout).contains("agents 1  statements 3"),
        "{codex:?}"
    );
    assert!(
        !String::from_utf8_lossy(&codex.stderr).contains("unknown model profile"),
        "{codex:?}"
    );
}

#[test]
fn cli_check_reports_transitive_child_import_profiles_once() {
    let temp = TempDir::new("check-transitive-profiles");
    fs::write(
        temp.path.join("root.dfl"),
        r##"(dfl 1) (run-file #"middle.dfl")"##,
    )
    .unwrap();
    fs::write(
        temp.path.join("middle.dfl"),
        r##"(dfl 1) (run-file #"leaf.dfl") (run-file #"leaf.dfl")"##,
    )
    .unwrap();
    fs::write(
        temp.path.join("leaf.dfl"),
        r##"(dfl 1)
(include (qa #"team.dfl"))
(return)"##,
    )
    .unwrap();
    fs::write(
        temp.path.join("team.dfl"),
        "(dfl 1 :type library)\n(agent reviewer :model missing)",
    )
    .unwrap();
    fs::write(
        temp.path.join("strict.dfl"),
        r#"(dfl 1) (set :models ((fast "f") (default "d") (smart "s")))"#,
    )
    .unwrap();
    let strict = suite_cli(&temp)
        .args(["check", "root.dfl", "--config", "strict.dfl"])
        .output()
        .unwrap();
    assert!(!strict.status.success(), "{strict:?}");
    let stderr = String::from_utf8_lossy(&strict.stderr);
    let diagnostic = "agent 'qa.reviewer': unknown model profile 'missing'";
    assert!(stderr.contains(diagnostic), "{stderr}");
    assert!(
        stderr.contains("leaf.dfl:2:") && stderr.contains("team.dfl:2:"),
        "{stderr}"
    );

    let open = suite_cli(&temp)
        .args(["check", "root.dfl"])
        .output()
        .unwrap();
    assert!(open.status.success(), "{open:?}");
    let stderr = String::from_utf8_lossy(&open.stderr);
    assert_eq!(stderr.matches("warning:").count(), 1, "{stderr}");
    assert!(
        stderr.contains(diagnostic) && stderr.contains("no :models configured"),
        "{stderr}"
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
              :pi-flags ("--no-approve" "--offline"))
            (agent plain)
            (agent none
              :tools ()
              :mcp ()
              :skills ())
            (agent mcp_only :mcp ("docs"))
            (agent mcp_hyphen :mcp ("my-server"))
            (run full "task")
            (run plain "plain")
            (run none "none")
            (run mcp_only "mcp")
            (run mcp_hyphen "mcp-hyphen")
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
        "(dfl 1)\n(agent a :system-prompt \" \")\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp (\"bad name\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp (\"mcp*\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp (\"my-server\" \"my_server\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :tools () :mcp (\"docs\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp () :tools (\"mcp__docs__*\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :tools (\"+codemode\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :exclude-tools (\"-write\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp (\"docs\") :pi-flags (\"--no-extensions\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :skills (\"../secret\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"--mode\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"--list-models\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"--skill\" \"x\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"--provider\"))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :exclude-tools (\"\"))\n(run a \"x\")\n",
    ] {
        assert!(dfl::check_source(bad).is_err(), "source: {bad}");
    }
    for bad_type in [
        "(dfl 1)\n(agent a :tools \"read\")\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :mcp #t)\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :skills (\"a\" 3))\n(run a \"x\")\n",
        "(dfl 1)\n(agent a :pi-flags (\"--x\" 3))\n(run a \"x\")\n",
    ] {
        assert!(parse_program(bad_type).is_err(), "source: {bad_type}");
    }
}

#[test]
fn missing_skill_path_is_reported() {
    let temp = TempDir::new("missing-skill");
    let program =
        parse_program("(dfl 1)\n(agent a :skills (\"missing-skill\"))\n(run a \"x\")\n").unwrap();
    let mut runner = dfl::interp::NoopRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message
            .contains("skill path 'missing-skill' does not exist"),
        "error: {}",
        err.message
    );
}

#[test]
fn skill_name_validation_accepts_reference_and_escaped_path() {
    for good in [
        r#":skills ("skill:dfl")"#,
        r#":skills ("skill:my-skill-1")"#,
        r#":skills ("./skill:foo")"#,
        r#":skills ("skills/writer")"#,
    ] {
        let source = format!("(dfl 1)\n(agent a {good})\n(run a \"x\")\n");
        dfl::check_source(&source).unwrap_or_else(|err| panic!("{good}: {}", err.message));
    }
    for bad in [
        "skill:".to_string(),
        "skill:Bad".to_string(),
        "skill:-x".to_string(),
        "skill:x-".to_string(),
        "skill:a--b".to_string(),
        format!("skill:{}", "a".repeat(65)),
    ] {
        let source = format!("(dfl 1)\n(agent a :skills (\"{bad}\"))\n(run a \"x\")\n");
        let err = dfl::check_source(&source).unwrap_err();
        assert!(
            err.message.contains("invalid skill name"),
            "{bad}: {}",
            err.message
        );
    }
}

#[cfg(unix)]
#[test]
fn skill_names_and_escaped_paths_resolve_for_pi_adapter() {
    let temp = TempDir::new("skill-name-resolve");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::create_dir_all(temp.path.join(".agents/skills/not-the-dir")).unwrap();
    fs::write(
        temp.path.join(".agents/skills/not-the-dir/SKILL.md"),
        "---\nname: \"reviewer\"\ndescription: test skill\n---\n",
    )
    .unwrap();
    fs::create_dir_all(temp.path.join("skill:foo")).unwrap();
    let log = temp.path.join("args.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf 'ARGS|%s\n' "$*" >> "__LOG__"
printf 'SKILLS|%s\n' "$(printf '%s' "$DFL_AGENT_SKILLS" | tr '\n' ',')" >> "__LOG__"
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("__LOG__", &log.display().to_string());
    write_executable(&stub, &script);
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent a :skills ("skill:reviewer" "./skill:foo"))
(run a "x")
"#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--pi-command")
        .arg(&stub)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected_skill = fs::canonicalize(temp.path.join(".agents/skills/not-the-dir")).unwrap();
    let expected_path = fs::canonicalize(temp.path.join("skill:foo")).unwrap();
    let log_text = fs::read_to_string(&log).unwrap();
    let args_line = log_text
        .lines()
        .find(|line| line.starts_with("ARGS|"))
        .expect("args line");
    assert!(
        args_line.contains(&format!(
            "--no-skills --skill {} --skill {}",
            expected_skill.display(),
            expected_path.display()
        )),
        "args: {args_line}"
    );
    let skills_line = log_text
        .lines()
        .find(|line| line.starts_with("SKILLS|"))
        .expect("skills line");
    assert!(
        skills_line.contains(&format!("{},", expected_skill.display())),
        "skills: {skills_line}"
    );
    assert!(
        skills_line.contains(&expected_path.display().to_string()),
        "skills: {skills_line}"
    );
    assert!(
        !skills_line.contains("skill:foo,"),
        "path must not leak as a name: {skills_line}"
    );
}

#[cfg(unix)]
#[test]
fn skill_name_resolves_from_home_root() {
    let temp = TempDir::new("skill-name-home");
    let workspace = temp.path.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let home = temp.path.join("home");
    fs::create_dir_all(home.join(".agents/skills/global-dir")).unwrap();
    fs::write(
        home.join(".agents/skills/global-dir/SKILL.md"),
        "---\nname: global-skill\ndescription: global test skill\n---\n",
    )
    .unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :skills (\"skill:global-skill\"))\n(run a \"x\")\n",
    )
    .unwrap();
    let output = cli_run(&program, &workspace, None, &config)
        .env("HOME", &home)
        .arg("--dry-run")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&output.stdout));
    let dry_runs = events_of(&events, "dry_run");
    assert_eq!(dry_runs.len(), 1);
    let expected = fs::canonicalize(home.join(".agents/skills/global-dir")).unwrap();
    let skills: Vec<&str> = dry_runs[0]
        .get("skills")
        .and_then(TestJson::as_array)
        .expect("skills array")
        .iter()
        .map(|value| value.as_str().expect("skill path"))
        .collect();
    assert_eq!(skills, vec![expected.display().to_string().as_str()]);
    let argv: Vec<&str> = dry_runs[0]
        .get("argv")
        .and_then(TestJson::as_array)
        .expect("argv array")
        .iter()
        .map(|value| value.as_str().expect("argv token"))
        .collect();
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--skill", expected.display().to_string().as_str()]),
        "argv: {argv:?}"
    );
}

#[cfg(unix)]
#[test]
fn unterminated_skill_header_neither_shadows_home_nor_duplicates_local_skill() {
    let temp = TempDir::new("skill-name-unterminated");
    let workspace = temp.path.join("workspace");
    let home = temp.path.join("home");
    let incomplete = workspace.join(".agents/skills/incomplete");
    fs::create_dir_all(&incomplete).unwrap();
    let header = "---\nname: review\ndescription: Review files\n";
    fs::write(incomplete.join("SKILL.md"), header).unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :skills (\"skill:review\"))\n(run a \"x\")\n",
    )
    .unwrap();

    for expected in [
        home.join(".agents/skills/global"),
        workspace.join(".agents/skills/local"),
    ] {
        fs::create_dir_all(&expected).unwrap();
        fs::write(expected.join("SKILL.md"), format!("{header}---\n")).unwrap();
        for adapter in ["pi", "codex"] {
            let output = cli_run(&program, &workspace, None, &config)
                .env("HOME", &home)
                .args(["--adapter", adapter, "--dry-run", "--output", "jsonl"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{adapter}: {output:?}");
            let events = parse_jsonl_stdout(&String::from_utf8_lossy(&output.stdout));
            let dry_runs = events_of(&events, "dry_run");
            assert_eq!(dry_runs.len(), 1);
            assert_eq!(
                dry_runs[0].get("skills"),
                Some(&TestJson::Array(vec![TestJson::String(
                    expected.display().to_string()
                )])),
                "{adapter}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn skill_name_errors_are_reported_before_agent_run() {
    let temp = TempDir::new("skill-name-errors");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let empty_home = temp.path.join("empty-home");
    fs::create_dir_all(&empty_home).unwrap();
    let workspace = temp.path.join("workspace");
    fs::create_dir_all(workspace.join("skill:foo")).unwrap();
    let incomplete = workspace.join(".agents/skills/incomplete");
    fs::create_dir_all(&incomplete).unwrap();
    fs::write(incomplete.join("SKILL.md"), "---\nname: foo\n").unwrap();

    let missing = temp.path.join("missing.dfl");
    fs::write(
        &missing,
        "(dfl 1)\n(agent a :skills (\"skill:foo\"))\n(run a \"x\")\n",
    )
    .unwrap();
    let output = cli_run(&missing, &workspace, None, &config)
        .env("HOME", &empty_home)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("skill 'foo' was not found"),
        "stderr: {stderr}"
    );

    fs::create_dir_all(workspace.join(".agents/skills/one")).unwrap();
    fs::create_dir_all(workspace.join(".agents/skills/two")).unwrap();
    for dir in ["one", "two"] {
        fs::write(
            workspace.join(format!(".agents/skills/{dir}/SKILL.md")),
            "---\nname: duplicate\ndescription: test\n---\n",
        )
        .unwrap();
    }
    let duplicate = temp.path.join("duplicate.dfl");
    fs::write(
        &duplicate,
        "(dfl 1)\n(agent a :skills (\"skill:duplicate\"))\n(run a \"x\")\n",
    )
    .unwrap();
    let output = cli_run(&duplicate, &workspace, None, &config)
        .env("HOME", &empty_home)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("skill 'duplicate' is ambiguous"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn pi_adapter_rejects_invalid_jsonl() {
    let temp = TempDir::new("pi-jsonl");
    let stub = temp.path.join("fake-pi");
    let program = parse_program("(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();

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
              :model ("default" "high"))
            (run a "do")
        "#,
    )
    .unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --offline\")\n(set :models ((fast \"f\" \"low\") (default \"provider/model\" \"medium\") (smart \"s\" \"high\")))\n",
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
}

#[cfg(unix)]
#[test]
fn provider_flag_requires_model_in_dry_run() {
    let temp = TempDir::new("provider-model");
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"do\")\n").unwrap();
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
        "(dfl 1)\n(set :adapter \"pi\" :pi-command \"pi --provider anthropic\")\n(set :models ((fast \"f\") (default \"claude\") (smart \"s\")))\n(set :agent-vars (model \"default\"))\n",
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
        "(dfl 1)\n(agent a :system-prompt \"--provider\")\n(run a \"do\")\n",
    )
    .unwrap();
    fs::write(&config, "(dfl 1)\n(set :adapter \"pi\")\n").unwrap();
    let output = run(&config);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn mcp_with_no_extensions_is_rejected() {
    let temp = TempDir::new("mcp-no-extensions");
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a :mcp (\"docs\"))\n(run a \"do\")\n",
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
fn assert_ignores_inherited_adapter(test: &str) {
    let temp = TempDir::new(&format!("inherited-adapter-{test}"));
    let called = temp.path.join("adapter-called");
    let stub = temp.path.join("unexpected-adapter");
    write_executable(
        &stub,
        &format!("#!/bin/sh\n: > {}\nexit 1\n", shell_path(&called)),
    );

    // Set the CLI's parent environment without affecting other tests.
    for adapter in ["pi", "codex"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env("DFL_ADAPTER", adapter)
            .env("DFL_PI_CMD", shell_path(&stub))
            .env("DFL_CODEX_CMD", &stub)
            .env("CODEX_HOME", &temp.path)
            .output()
            .unwrap();
        assert!(
            !called.exists(),
            "{test}: unexpected adapter call: {adapter}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{test} with DFL_ADAPTER={adapter}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_precedence_test_ignores_inherited_adapter() {
    assert_ignores_inherited_adapter("cli_flags_env_and_config_precedence");
}

#[cfg(unix)]
#[test]
fn cli_resume_hint_test_ignores_inherited_adapter() {
    assert_ignores_inherited_adapter("cli_failed_run_shows_resume_command_only_when_needed");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_parallel_pi_tools_test_ignores_inherited_adapter() {
    assert_ignores_inherited_adapter("cli_parallel_pi_tools_live_blocks_stay_grouped_in_pty");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_long_bash_input_test_ignores_inherited_adapter() {
    assert_ignores_inherited_adapter("cli_long_bash_input_wraps_in_pty");
}

#[cfg(unix)]
#[test]
fn cli_flags_env_and_config_precedence() {
    let temp = TempDir::new("cli-precedence");
    let cli_ws = temp.path.join("cli-ws");
    fs::create_dir_all(&cli_ws).unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(
        &config,
        "(dfl 1)\n(set :agent-command \"false\" :log-dir \"config-logs\")\n",
    )
    .unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent writer)
            (run writer "Task: {{prompt}}"
              :writes ("out.md" "prompt.txt"))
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
        .env_remove("DFL_ADAPTER")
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
    assert!(cli_logs.is_dir());
    assert!(!env_logs.exists());
    assert!(
        String::from_utf8_lossy(&fs::read(cli_ws.join("prompt.txt")).unwrap())
            .contains("Task: CLI TASK")
    );

    // File workspace and config command, overridden by DFL_AGENT_CMD/DFL_LOG_DIR.
    let config_ws = temp.path.join("config-ws");
    fs::create_dir_all(&config_ws).unwrap();
    let config_fallback = temp.path.join("init-fallback.dfl");
    fs::write(
        &config_fallback,
        "(dfl 1)\n(set :agent-command \"false\" :log-dir \"config-logs\")\n",
    )
    .unwrap();
    let fallback_program = temp.path.join("fallback.dfl");
    fs::write(
        &fallback_program,
        r#"
            (dfl 1 :workspace "config-ws")
            (agent writer)
            (run writer "x"
              :writes ("env.txt"))
        "#,
    )
    .unwrap();
    let fallback_logs = temp.path.join("fallback-logs");
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .current_dir(&temp.path)
        .arg("run")
        .arg(&fallback_program)
        .arg("--config")
        .arg(&config_fallback)
        .env_remove("DFL_ADAPTER")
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

#[test]
fn language_spec_documents_empty_model_without_profiles() {
    let fallback = include_str!("../docs/language.md")
        .split("\n\n")
        .find(|paragraph| {
            paragraph.starts_with("- ")
                && paragraph.contains("`:models`")
                && paragraph.contains("`DFL_AGENT_MODEL`")
        })
        .expect("missing fallback for unconfigured model profiles");
    assert!(
        fallback.contains("empty") && !fallback.contains("`DFL_AGENT_MODEL` is unset"),
        "DFL_AGENT_MODEL must be set to an empty string, not unset: {fallback}"
    );
    assert!(
        fallback.contains("`--model`") && fallback.contains("thinking"),
        "document the omitted --model flag and preserved thinking level: {fallback}"
    );
}

#[test]
fn skill_language_reference_matches_spec() {
    let spec = include_str!("../docs/language.md");
    let reference = include_str!("../.agents/skills/dfl/references/language.md");
    assert_eq!(
        reference, spec,
        "update .agents/skills/dfl/references/language.md from docs/language.md"
    );
}

#[test]
fn interactive_view_guides_name_the_graph_tree_shortcut() {
    for path in [
        "editors/nvim/README.md",
        "editors/vscode/README.md",
        "editors/emacs/dfl-mode.el",
        "examples/learn/parallel/agents.dfl",
    ] {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
        let words: Vec<_> = text
            .lines()
            .skip_while(|line| !line.contains("dfl view ") || line.contains("--output"))
            .take_while(|line| !line.trim().is_empty() && !line.contains("--output"))
            .flat_map(|line| line.split(|c: char| !c.is_ascii_alphanumeric()))
            .collect();
        assert!(
            words.contains(&"v") && words.contains(&"Graph") && words.contains(&"Tree"),
            "{path}: document v to switch between Graph and Tree in interactive dfl view"
        );
        assert!(!words.contains(&"Tab"), "{path}: stale dfl view Tab hint");
    }
}

#[test]
fn development_guide_selects_starter_workflow_tests() {
    let section = include_str!("../docs/development.md")
        .split("\n### ")
        .find(|section| section.contains("implement-feature.dfl"))
        .expect("missing starter workflow section");
    let args = section
        .lines()
        .find_map(|line| line.strip_prefix("cargo test "))
        .expect("missing starter workflow test command");
    let args = args.strip_prefix("--test program ").unwrap_or(args);
    // Ask libtest for the actual matches without running Cargo or the workflows.
    let mut list = Command::new(std::env::current_exe().unwrap());
    list.arg("--list");
    for arg in args.split_whitespace().filter(|arg| *arg != "--") {
        assert!(!arg.starts_with('-') || matches!(arg, "--skip" | "--exact"));
        list.arg(arg);
    }
    let output = list.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let names = String::from_utf8(output.stdout).unwrap();
    for required in [
        "patch_workflows_require_both_gates_on_the_same_attempt",
        "patch_workflows_stop_on_blocked_invalid_or_missing_review",
    ] {
        assert!(
            names
                .lines()
                .any(|line| line.strip_suffix(": test") == Some(required)),
            "{args} did not select {required}"
        );
    }
    assert!(section.contains("fix-bug.dfl"), "both starters are tested");
}

#[test]
fn runtime_flag_table_documents_check_workspace_for_imports() {
    let mut lines = include_str!("../docs/runtime.md").lines();
    let check = lines
        .find(|line| line.starts_with("| Flag / value |"))
        .expect("missing flag applicability table")
        .split('|')
        .position(|cell| cell.trim() == "`check`")
        .expect("missing check column");
    let usage = lines
        .take_while(|line| line.starts_with('|'))
        .find(|line| line.starts_with("| `--workspace <dir>` |"))
        .and_then(|row| row.split('|').nth(check))
        .expect("missing --workspace entry for check")
        .to_ascii_lowercase();
    assert!(
        usage.contains("include") || usage.contains("import"),
        "check uses --workspace for static imports, got: {usage}"
    );
}

#[test]
fn skill_runtime_reference_matches_spec() {
    assert_eq!(
        include_str!("../.agents/skills/dfl/references/runtime.md"),
        include_str!("../docs/runtime.md"),
        "update .agents/skills/dfl/references/runtime.md from docs/runtime.md"
    );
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
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        self.seen.lock().unwrap().push(workspace.to_path_buf());
        let filename = if agent.name == "a" {
            "out.txt"
        } else {
            "other.txt"
        };
        fs::write(workspace.join(filename), "ok").expect("write output");
        Ok(None)
    }
}

#[test]
fn workspaces_can_be_overridden_for_file_and_agent() {
    let temp = TempDir::new("workspaces");
    fs::create_dir_all(temp.path.join("work").join("agent")).unwrap();
    let source = r#"
        (dfl 1 :workspace "work")
        (agent a
          :workspace "agent")
        (agent b)
        (run a "x"
          :writes ("out.txt"))
        (run b "y"
          :writes ("other.txt"))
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
          :workspace "missing")
        (run a "x"
          :writes ("out.txt"))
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
        (agent a :workspace "/tmp")
        (run a "x" :writes ("o.txt"))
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

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        self.calls.lock().unwrap().push(agent.name.clone());
        self.prompts.lock().unwrap().push(agent.prompt.clone());
        if self.fail_on == Some(agent.name.as_str()) {
            return Err(dfl::Error::runtime(format!("boom: {}", agent.name), None));
        }
        Ok(None)
    }
}

#[test]
fn for_in_validates_the_entire_json_array_before_dispatch() {
    let temp = TempDir::new("for-in-json");
    let program = dfl::check_source(
        r#"(dfl 1)
        (agent worker)
        (for-in task (read-file "tasks.json") :parallel 3 (run worker "item:{{task}}"))"#,
    )
    .unwrap();
    let mut runner = RecordingRunner::new(None, false);
    for invalid in [
        r#""A""#,
        r#"{"task":"A"}"#,
        r#"["A",null]"#,
        r#"["A",1]"#,
        r#"["A",true]"#,
        r#"["A",["B"]]"#,
        r#"["A",]"#,
        r#"["A"] []"#,
        r#"["A","\uD800"]"#,
    ] {
        fs::write(temp.path.join("tasks.json"), invalid).unwrap();
        let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
        assert_eq!(err.phase, dfl::error::Phase::Runtime, "{invalid}: {err}");
        assert!(runner.calls.lock().unwrap().is_empty(), "{invalid}");
    }
    fs::write(temp.path.join("tasks.json"), " []\n").unwrap();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[test]
fn for_in_binds_nested_params_and_passes_values_explicitly_to_children() {
    let temp = TempDir::new("for-in-params");
    fs::write(
        temp.path.join("child.dfl"),
        r#"(dfl 1 :params ((value) (task :default "child")))
        (return (concat (param "task") ":" (param "value")))"#,
    )
    .unwrap();
    let program = dfl::check_source(
        r#"(dfl 1 :params ((prefix :default "P")))
        (agent worker)
        (for-in task () (fail "empty literal ran"))
        (for-in task ("A" "B" "A")
          (for-in part ("x" "y") :parallel 1
            (run-file result "child.dfl" :value "{{task}}-{{part}}")
            (if (not (equal? (output "result")
                     (concat "child:" (param "task") "-" (param "part"))))
              (fail "incorrect child scope"))
            (run worker "{{prefix}} {{output:result}}"))
          (run worker "end {{task}}"))"#,
    )
    .unwrap();
    let mut runner = RecordingRunner::new(None, false);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        [
            "P child:A-x",
            "P child:A-y",
            "end A",
            "P child:B-x",
            "P child:B-y",
            "end B",
            "P child:A-x",
            "P child:A-y",
            "end A",
        ]
    );
}

#[test]
fn for_in_rejects_invalid_sources_limits_and_parallel_control_flow() {
    for statement in [
        r#"(for-in x ("a" 2) (log "bad"))"#,
        r#"(for-in x (equal? "a" "b") (log "bad"))"#,
        r#"(for-in x ("a") :parallel 0 (log "bad"))"#,
        r#"(for-in x ("a") :parallel "2" (log "bad"))"#,
        r#"(for-in x ("a"))"#,
        r#"(for-in x ("a") :parallel 2 (if #f (gate review "bad")))"#,
        r#"(for-in x ("a") :parallel 2 (for-in y ("b") (return "bad")))"#,
        r#"(parallel (for-in x ("a") :parallel 1 (gate review "bad")))"#,
        r#"(parallel (for-in x ("a") (return "bad")))"#,
    ] {
        assert!(
            dfl::check_source(&format!("(dfl 1) {statement}")).is_err(),
            "{statement}"
        );
    }
}

#[test]
fn named_params_expand_in_agents_and_run_file() {
    let temp = TempDir::new("params");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
(dfl 1)
(agent worker)
(run worker "service={{service}} env={{env}}")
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
fn blank_expanded_prompts_and_commands_fail_before_dispatch_even_in_dry_runs() {
    struct NoDispatch(bool);
    impl AgentRunner for NoDispatch {
        fn is_dry_run(&self) -> bool {
            self.0
        }
        fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
            panic!("unexpected agent prompt: {:?}", agent.prompt)
        }
        fn run_bash(&self, bash: &dfl::interp::BashRequest<'_>) -> Result<Option<Vec<u8>>> {
            panic!("unexpected shell command: {:?}", bash.command)
        }
    }

    let temp = TempDir::new("blank-expanded-steps");
    for template in ["{{empty}}", "{{spaces}}", "{{output?:worker}}"] {
        for (step, field) in [
            (format!(r#"(run worker "{template}")"#), "prompt"),
            (
                format!(r#"(run worker "{template}" :writes ((file "doc" :spec s)))"#),
                "prompt",
            ),
            (format!(r#"(shell "{template}")"#), "command"),
        ] {
            let program = dfl::check_source(&format!(
                r#"(dfl 1 :params ((empty :default "") (spaces :default " \t\n")))
                   (spec s :format markdown :title "Title" :sections ((section "Goal")))
                   (agent worker)
                   {step}"#
            ))
            .unwrap();
            for dry_run in [false, true] {
                let err = run_program(&program, &temp.path, &mut NoDispatch(dry_run)).unwrap_err();
                assert_eq!(err.phase, dfl::error::Phase::Runtime);
                assert_eq!(err.span, Some(program.body[0].span));
                assert!(err.message.contains(field), "{step}: {err}");
                assert!(
                    err.message.contains("blank") || err.message.contains("empty"),
                    "{step}: {err}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn empty_substitutions_remain_valid_in_nonblank_steps_env_and_script_args() {
    let temp = TempDir::new("empty-substitutions");
    fs::write(temp.path.join("args.sh"), r#"printf '%s:[%s]' "$#" "$1""#).unwrap();
    let program = dfl::check_source(
        r#"(dfl 1 :params ((empty :default "")))
           (agent worker)
           (shell seen "printf '{{empty}}[%s]' \"${VALUE-unset}\"" :env (("VALUE" "{{empty}}")))
           (run-script args "args.sh" :interpreter "/bin/sh" :args ("{{empty}}"))
           (run worker "{{empty}}shell={{output:seen}} script={{output:args}}{{output?:worker}}")"#,
    )
    .unwrap();
    let mut runner = RecordingRunner::new(None, false);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), ["shell=[] script=1:[]"]);
}

#[test]
fn named_params_are_not_expanded_recursively() {
    let temp = TempDir::new("params-non-recursive");
    let source = r#"
        (dfl 1)
        (agent worker)
        (run worker "value={{service}}")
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
        (agent a)
        (run a "Task: {{missing}}")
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
        (agent a)
        (run a "x" :bogus (log "x"))
    "#;
    let err = dfl::check_source(unknown_run_key).unwrap_err();
    assert!(err.message.contains("unknown key"));

    let duplicate_on_fail = r#"
        (dfl 1)
        (agent a)
        (run a "x" :on-fail (log "x") :on-fail (log "y"))
    "#;
    let err = dfl::check_source(duplicate_on_fail).unwrap_err();
    assert!(err.message.contains("duplicate :on-fail"));

    let bad_fallback = r#"
        (dfl 1)
        (agent a)
        (run a "x" :on-fail (run missing "fallback"))
    "#;
    let err = dfl::check_source(bad_fallback).unwrap_err();
    assert!(err.message.contains("not declared"));
}

#[test]
fn on_fail_runs_fallback_and_continues() {
    let temp = TempDir::new("on-fail");
    let source = r#"
        (dfl 1)
        (agent fail)
        (agent ok)
        (run fail "x" :on-fail (log "recovered"))
        (run ok "y")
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
        (agent a)
        (run a "x" :writes ("out.md") :on-fail (log "missing output handled"))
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
        (agent fail)
        (run fail "x" :on-fail (run fail "x"))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = RecordingRunner::new(Some("fail"), true);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("boom: fail"), "{}", err.message);
}

#[test]
fn on_fail_works_for_run_file() {
    let temp = TempDir::new("on-fail-run-file");
    let source = r#"
        (dfl 1)
        (run-file "missing.dfl" :on-fail (log "run-file failed"))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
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

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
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
        Ok(None)
    }
}

#[test]
fn parallel_runs_branches_concurrently() {
    let temp = TempDir::new("parallel");
    let source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (agent c)
        (parallel (run a "x") (run b "y") (run c "z"))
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
        (agent bad)
        (agent good)
        (parallel (run bad "x") (run good "y"))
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
        (agent first_bad)
        (agent second_bad)
        (parallel (run first_bad "x") (run second_bad "y"))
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
        (agent trap)
        (if (equal? (read-file "kind.md") "BUG\n") (log "equal") (run trap "x" :writes ("never.md")))
        (if (equal? (exists? "kind.md") #t) (log "equal-bool") (run trap "x" :writes ("never.md")))
        (if (starts-with? (read-file "kind.md") "BU") (log "prefix") (run trap "x" :writes ("never.md")))
        (if (contains? (read-file "kind.md") "UG") (log "sub") (run trap "x" :writes ("never.md")))
    "#;
    let program = parse_program(source).unwrap();
    let mut runner = EmptyRunner;
    run_program(&program, &temp.path, &mut runner).unwrap();
}

#[test]
fn read_file_missing_or_escaping_is_an_error() {
    let temp = TempDir::new("read-file-error");
    let missing = "(dfl 1)\n(if (equal? (read-file \"missing.md\") \"x\") (log \"x\"))\n";
    let program = parse_program(missing).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("read-file"), "{}", err.message);

    let escaping = "(dfl 1)\n(if (equal? (read-file \"../x\") \"y\") (log \"x\"))\n";
    let program = parse_program(escaping).unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains(".."), "{}", err.message);
}

#[test]
fn read_file_and_string_predicates_are_validated() {
    let bad_type = "(dfl 1)\n(if (equal? \"a\" #t) (log \"x\"))\n";
    let err = dfl::check_source(bad_type).unwrap_err();
    assert!(err.message.contains("same type"), "{}", err.message);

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
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"Task: {{task}}\")\n").unwrap();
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
fn cli_prompt_accepts_one_value_and_rejects_duplicates_before_execution() {
    let temp = TempDir::new("cli-prompt-duplicates");
    fs::write(temp.path.join("init.dfl"), "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("prompt.dfl"),
        "(dfl 1)\n(agent a)\n(run a \"Value: [{{prompt}}]\")\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dfl"))
            .current_dir(&temp.path)
            .env_clear()
            .args(["run", "prompt.dfl", "--config", "init.dfl", "--dry-run"])
            .args(args)
            .output()
            .unwrap()
    };

    for args in [
        ["--prompt", "one", "--prompt", "one"],
        ["--prompt", "one", "--prompt", "two"],
        ["--prompt", "", "--prompt", "two"],
        ["--prompt", "one", "--prompt", ""],
        ["--prompt", "", "--prompt", ""],
        ["--prompt", "one", "--param", "prompt="],
        ["--param", "prompt=", "--prompt", "one"],
    ] {
        let output = run(&args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            stderr.contains("duplicate") && stderr.contains("prompt"),
            "{args:?}: {stderr}"
        );
        assert!(!temp.path.join(".dfl/runs").exists(), "{args:?}");
    }

    for value in ["one", ""] {
        let output = run(&["--prompt", value]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(&format!("prompt: Value: [{value}]")),
            "{stdout}"
        );
    }
}

#[test]
fn run_file_params_handle_empty_equals_and_errors() {
    let temp = TempDir::new("params-edge");
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent worker)\n(run worker \"s=[{{service}}] t={{token}}\")\n",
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
        (agent planner)
        (agent trap)
        (run planner "plan" :writes ((artifact "plan.md")))
        (if (equal? (read-file (artifact "plan.md")) "# plan\n")
          (log "ok")
          (run trap "x" :writes ("never.md")))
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
    let source = "(dfl 1)\n(if (equal? (read-file \"leak.md\") \"secret\\n\") (log \"x\"))\n";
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
        (agent a)
        (agent b)
        (parallel (run a "a" :writes ("a.out")) (run b "b" :writes ("b.out")))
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
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"Value: {{a}}\")\n").unwrap();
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
        (agent a)
        (run a "x"
          :reads ("present.md" (optional "review.md") (optional (artifact "review.md"))))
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
        (agent a)
        (run a "x" :reads ((optional "../escape")))
    "#;
    let err = dfl::check_source(bad_escape).unwrap_err();
    assert!(err.message.contains(".."), "{}", err.message);

    let bad_write = r#"
        (dfl 1)
        (agent a)
        (run a "x" :writes ((optional "out.md")))
    "#;
    let err = dfl::check_source(bad_write).unwrap_err();
    assert!(
        err.message.contains("only allowed in :reads"),
        "{}",
        err.message
    );

    for bad in [
        r#"(dfl 1)
           (agent a)
           (run a "x" :reads ((optional)))"#,
        r#"(dfl 1)
           (agent a)
           (run a "x" :reads ((optional "a" "b")))"#,
        r#"(dfl 1)
           (agent a)
           (run a "x" :reads ((optional (optional "a"))))"#,
        r#"(dfl 1)
           (agent a)
           (run a "x" :reads ((optional 1)))"#,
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
        (agent a)
        (run a "x"
          :reads ("present.md" (optional "review.md"))
          :writes ("out.txt"))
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
        (agent setup)
        (agent coder)
        (run setup "s" :writes ((artifact "review.md")))
        (run coder "c" :reads ((optional (artifact "review.md"))) :writes ("out.txt"))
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
        (agent a)
        (run a "x" :reads ((optional "leak.md")))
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
        fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
            if agent.name == "setup" {
                let dirs = self.dirs.lock().unwrap().clone().expect("run dirs");
                symlink(&self.target, dirs.artifacts_dir.join("leak.md"))
                    .expect("create artifact symlink");
            }
            Ok(None)
        }
    }
    let artifact_source = r#"
        (dfl 1)
        (agent setup)
        (agent coder)
        (run setup "s")
        (run coder "c" :reads ((optional (artifact "leak.md"))))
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
(agent worker)
(run worker "{{service}} in {{env}}"
  :writes ("out.txt"))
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
(agent worker)
(run worker "keep {{not valid}} literal and {{a}}{{a}} and {{unclosed {{a}}")
"#,
    )
    .expect("invalid placeholder name is not a placeholder");
}

#[test]
fn isolation_header_is_an_optional_workflow_boolean() {
    let temp = TempDir::new("isolation-header");
    let config = temp.path.join("init.dfl");
    let file = temp.path.join("source.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    for (header, body, valid) in [
        ("", "(return)", true),
        (":isolate #t", "(return)", true),
        (":type workflow :isolate #f", "(return)", true),
        (":isolate 1", "(return)", false),
        (":isolate \"#t\"", "(return)", false),
        (":isolate #f :isolate #t", "(return)", false),
        (":type library :isolate #f", "(agent a)", false),
        (
            ":type test :isolate #t",
            r#"(test "case" :workflow "task.dfl" (expect :return "ok"))"#,
            false,
        ),
    ] {
        fs::write(&file, format!("(dfl 1 {header})\n{body}")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg("check")
            .arg(&file)
            .arg("--config")
            .arg(&config)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), valid, "{header}: {out:?}");
    }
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
            "(dfl 1 :params ((a)))\n(agent w)\n(run w \"{{b}}\")\n",
            "placeholder {{b}} is not declared",
        ),
        (
            "(dfl 1 :params ((a)))\n(run-file \"x.dfl\" :task \"{{b}}\")\n",
            "placeholder {{b}} is not declared",
        ),
        (
            "(dfl 1 :params ())\n(agent w)\n(run w \"{{a}}\")\n",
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
(agent worker)
(run worker "service={{service}} env={{env}}")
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
        parse_program("(dfl 1 :params ())\n(agent worker)\n(run worker \"static\")").unwrap();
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
(agent worker)
(run worker "service={{service}} owner={{owner}} env={{env}}")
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
fn cli_verbose_flag_applicability() {
    let temp = TempDir::new("verbose-flags");
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(log \"x\")\n").unwrap();
    for command in ["check", "info"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg(command)
            .arg(&program)
            .arg("--verbose")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{command}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).is_empty(),
            "{command} stdout must stay empty"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--verbose is only supported by run and resume")
                && stderr.contains(command),
            "{command} stderr: {stderr}"
        );
    }
}

#[test]
fn prefixed_symbol_outputs_expand_required_and_optional_templates() {
    struct Echo;
    impl AgentRunner for Echo {
        fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
            match agent.name.as_str() {
                "q{a.x" => assert_eq!(agent.prompt, "first:{{output:`q.x}}"),
                "reader" => assert_eq!(agent.prompt, "answer/answer"),
                _ => panic!("unexpected agent"),
            }
            Ok(Some("answer".into()))
        }
    }
    let temp = TempDir::new("qualified-symbol");
    fs::write(temp.path.join("a.dfl"), "(dfl 1 :type library) (agent x)").unwrap();
    let check = |steps: &str| {
        dfl::check_source_at(
            &format!(r#"(dfl 1) (include (q{{a #"a.dfl")) (agent reader) {steps}"#),
            &temp.path.join("main.dfl"),
            false,
        )
    };
    assert!(check(r#"(run reader "{{output:q{a.x}}")"#).is_err());
    let program = check(
        r#"(run q{a.x "first:{{output:`q.x}}") (run reader "{{output:q{a.x}}/{{output?:q{a.x}}")"#,
    )
    .unwrap();
    run_program_with_prompt(&program, &temp.path, &mut Echo, None).unwrap();
}

fn pathless_include_workspace(name: &str) -> TempDir {
    // Keep :workspace relative without changing the process-wide working directory.
    let path = PathBuf::from(format!(".dfl-test-{}-{name}", std::process::id()));
    fs::create_dir(&path).unwrap();
    TempDir { path }
}

fn check_pathless_includes(dir: &TempDir, imports: &str) -> [Result<dfl::ast::Program>; 2] {
    let source = format!(
        r#"(dfl 1 :workspace "{}") (include {imports}) (run a "test")"#,
        dir.path.display()
    );
    [
        dfl::check_source(&source),
        dfl::check_source_for_adapter(&source, true),
    ]
}

#[test]
fn pathless_sources_import_libraries_but_not_workflows() {
    let dir = pathless_include_workspace("include-type");
    fs::write(dir.path.join("lib.dfl"), "(dfl 1 :type library) (agent a)").unwrap();
    fs::write(dir.path.join("flow.dfl"), "(dfl 1) (agent a) (return)").unwrap();
    for result in check_pathless_includes(&dir, r#""lib.dfl""#) {
        assert_eq!(result.unwrap().agents[0].name, "a");
    }
    for result in check_pathless_includes(&dir, r#""flow.dfl""#) {
        let err = result.unwrap_err();
        assert!(
            err.message.contains("include requires a :type library"),
            "{err}"
        );
    }
}

#[test]
fn pathless_sources_count_the_first_include_even_for_cached_libraries() {
    let dir = pathless_include_workspace("include-depth");
    for i in 1..=16 {
        fs::write(
            dir.path.join(format!("{i}.dfl")),
            format!(r#"(dfl 1 :type library) (include "{}.dfl")"#, i + 1),
        )
        .unwrap();
    }
    fs::write(dir.path.join("17.dfl"), "(dfl 1 :type library) (agent a)").unwrap();
    for result in check_pathless_includes(&dir, r#""2.dfl""#) {
        result.unwrap();
    }

    // A run-file edge must not consume any of the child's 16 include edges.
    fs::write(
        dir.path.join("child.dfl"),
        r#"(dfl 1) (include "2.dfl") (run a "test")"#,
    )
    .unwrap();
    dfl::check_source_at_workspace(
        r#"(dfl 1) (run-file #"child.dfl")"#,
        &dir.path.join("main.dfl"),
        &dir.path,
        false,
    )
    .unwrap();

    for imports in [r#""1.dfl""#, r#""2.dfl" "1.dfl""#] {
        for result in check_pathless_includes(&dir, imports) {
            let err = result.unwrap_err();
            assert!(err.message.contains("include depth exceeds 16"), "{err}");
        }
    }
}

#[test]
fn include_picker_and_execution_targets() {
    let temp = TempDir::new("include-picker");
    let dir = temp.path.join("flows");
    fs::create_dir(&dir).unwrap();
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    let library = dir.join("agents.dfl");
    let hidden = dir.join("internal.dfl");
    let visible = dir.join("main.dfl");
    fs::write(&library, "(dfl 1 :type library) (agent reviewer)").unwrap();
    fs::write(
        &hidden,
        r#"(dfl 1 :hidden #t) (include (qa #"agents.dfl")) (return "ok")"#,
    )
    .unwrap();
    fs::write(&visible, r#"(dfl 1) (run-file "internal.dfl")"#).unwrap();
    let scan = dfl::workflows::scan_workflow_dirs(std::slice::from_ref(&dir));
    assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
    assert_eq!(scan.candidates.len(), 1);
    assert_eq!(scan.candidates[0].path, visible);
    for (path, field) in [
        (&library, "type: library"),
        (&hidden, "hidden: #t"),
        (&visible, "hidden: #f"),
    ] {
        let info = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg("info")
            .arg(path)
            .output()
            .unwrap();
        assert!(
            info.status.success() && String::from_utf8_lossy(&info.stdout).contains(field),
            "{info:?}"
        );
    }
    let run = |path| cli_run(path, &dir, None, &config).output().unwrap();
    for path in [&hidden, &visible] {
        let result = run(path);
        assert!(result.status.success(), "{result:?}");
    }
    fs::write(&visible, r#"(dfl 1) (run-file "agents.dfl")"#).unwrap();
    for path in [&library, &visible] {
        let result = run(path);
        assert!(
            !result.status.success()
                && String::from_utf8_lossy(&result.stderr).contains("cannot execute a library"),
            "{result:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn failed_child_validation_keeps_the_first_loaded_import() {
    let temp = TempDir::new("invalid-child-import");
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("main.dfl");
    let library = root.join("agents.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(&program, r#"(dfl 1) (run-file "child.dfl")"#).unwrap();
    fs::write(
        root.join("child.dfl"),
        r#"(dfl 1) (include #"agents.dfl") (run missing "Test")"#,
    )
    .unwrap();
    fs::write(&library, "(dfl 1 :type library) (agent other)").unwrap();
    let result = cli_run(&program, root, None, &config)
        .args(["--agent-command", "true"])
        .output()
        .unwrap();
    assert!(
        !result.status.success() && String::from_utf8_lossy(&result.stderr).contains("missing"),
        "{result:?}"
    );
    let dir = only_run_dir(root);
    fs::write(&library, "(dfl 1 :type library) (agent missing)").unwrap();
    let result = cli_resume(dir.file_name().unwrap().to_str().unwrap(), root)
        .output()
        .unwrap();
    assert!(
        !result.status.success() && String::from_utf8_lossy(&result.stderr).contains("missing"),
        "{result:?}"
    );
}

#[cfg(unix)]
#[test]
fn include_resources_follow_declarations_and_survive_deletion_on_resume() {
    let temp = TempDir::new("include-resume");
    let root = &temp.path;
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    let lib = root.join("lib");
    fs::create_dir(&lib).unwrap();
    let program = root.join("main.dfl");
    fs::write(&program, r#"(dfl 1) (run-file "child.dfl")"#).unwrap();
    fs::write(root.join("child.dfl"),r#"(dfl 1 :hidden #t) (include (team #"lib/team.dfl")) (run review team.qa.reviewer "Check")"#).unwrap();
    fs::write(
        lib.join("team.dfl"),
        r#"(dfl 1 :type library) (include (qa #"quality.dfl"))"#,
    )
    .unwrap();
    let source =
        r#"(dfl 1 :type library) (agent reviewer :instructions (concat "Review: " #"rules.md"))"#;
    let quality = lib.join("quality.dfl");
    let rules = lib.join("rules.md");
    fs::write(&quality, source).unwrap();
    fs::write(&rules, "rules").unwrap();
    let stub = root.join("agent.sh");
    write_executable(
        &stub,
        r#"#!/bin/sh
printf '%s:%s\n' "$DFL_AGENT_NAME" "$DFL_AGENT_INSTRUCTIONS" >> calls
[ -f allow ]
"#,
    );
    let first = cli_run(&program, root, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let calls = || fs::read_to_string(root.join("calls")).unwrap();
    let expected = "team.qa.reviewer:Review: rules\n";
    assert_eq!(calls(), expected);
    let run_dir = only_run_dir(root);
    let id = run_dir.file_name().unwrap().to_str().unwrap();
    fs::write(root.join("allow"), "").unwrap();
    fs::remove_dir_all(&lib).unwrap();
    fs::remove_file(root.join("child.dfl")).unwrap();
    let result = cli_resume(id, root).output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(calls(), expected.repeat(2));
}

#[test]
fn cli_info_prints_metadata_and_declared_params() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/learn/basics/params.dfl");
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
        stdout.contains("description: Prepare a service report for the selected environment."),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("author: dfl-examples"), "stdout: {stdout}");
    assert!(stdout.contains("params:"), "stdout: {stdout}");
    assert!(
        stdout.contains("service  required  Service name"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("env  default=\"dev\"  Environment: dev or prod"),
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

fn fmt_command(dir: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
    command
        .arg("fmt")
        .current_dir(&dir.path)
        .env_remove("DFL_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", &dir.path)
        .env("DFL_ADAPTER", "invalid");
    command
}

#[test]
fn cli_fmt_check_and_write_multiple_files_without_execution() {
    let dir = TempDir::new("fmt-files");
    let names = ["job.dfl", "init.dfl"];
    let inputs = [
        "(dfl    1)(shell \"touch ran\")",
        "(dfl   1)(set :unknown  \"not evaluated\")",
    ];
    for (name, source) in names.into_iter().zip(inputs) {
        fs::write(dir.path.join(name), source).unwrap();
    }
    let check = || {
        fmt_command(&dir)
            .arg("--check")
            .args(names)
            .output()
            .unwrap()
    };
    let diff = check();
    assert_eq!(diff.status.code(), Some(1));
    assert!(diff.stdout.is_empty());
    for (name, source) in names.into_iter().zip(inputs) {
        assert!(String::from_utf8_lossy(&diff.stderr).contains(name));
        assert_eq!(fs::read_to_string(dir.path.join(name)).unwrap(), source);
    }
    let write = fmt_command(&dir)
        .args(names)
        .arg("./job.dfl")
        .output()
        .unwrap();
    assert!(write.status.success(), "{write:?}");
    assert!(write.stdout.is_empty());
    for (name, source) in names.into_iter().zip(inputs) {
        assert_eq!(
            fs::read_to_string(dir.path.join(name)).unwrap(),
            dfl::format::format_source(source).unwrap()
        );
    }
    assert!(check().status.success());
    assert!(!dir.path.join(".dfl").exists());
    assert!(!dir.path.join("ran").exists());
}

#[test]
fn cli_fmt_streams_only_formatted_source() {
    let dir = TempDir::new("fmt-streams");
    let path = dir.path.join("job.dfl");
    let source = format!(
        "(dfl  1); note\n(log  \"\"\"\n  {}\n    next\n  \"\"\")",
        "x".repeat(500)
    );
    fs::write(&path, &source).unwrap();
    let stdout = fmt_command(&dir)
        .arg("--stdout")
        .arg(&path)
        .output()
        .unwrap();
    let stdin = fmt_command(&dir)
        .arg("--stdin")
        .stdin(fs::File::open(&path).unwrap())
        .output()
        .unwrap();
    let expected = dfl::format::format_source(&source).unwrap();
    for output in [stdout, stdin] {
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout, expected.as_bytes());
    }
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn cli_fmt_width_agrees_across_modes_and_skips_config_when_explicit() {
    let dir = TempDir::new("fmt-width");
    let path = dir.path.join("job");
    let block = format!(
        "(log\n  \"\"\"\n  {}end\n    next\n  \"\"\")",
        "word ".repeat(25)
    );
    let wide = format!(
        "(dfl 1)\n\n(log \"{}end\")\n\n{block}\n",
        "word ".repeat(15)
    );
    let narrow = dfl::format::format_source(&wide).unwrap();
    assert!(narrow.contains(" \\\n"));
    assert!(narrow.contains(&block));
    fs::write(dir.path.join("init"), "(dfl 1)(set :format-width 100)").unwrap();
    fs::write(dir.path.join("bad"), "(dfl 1)(set :format-width 0)").unwrap();
    for (args, input, expected) in [
        (&["--config", "init"][..], &narrow, &wide),
        (&["--width", "100"], &narrow, &wide),
        (&["--width", "80", "--width", "100"], &narrow, &wide),
        (&["--config", "bad", "--config", "init"], &narrow, &wide),
        (&["--config", "bad", "--width", "80"], &wide, &narrow),
        (&["--width", "100", "--config", "missing"], &narrow, &wide),
    ] {
        fs::write(&path, input).unwrap();
        let command = || {
            let mut cmd = fmt_command(&dir);
            cmd.env("DFL_CONFIG", "bad").args(args);
            cmd
        };
        let check = || command().args(["--check", "job"]).output().unwrap();
        assert_eq!(check().status.code(), Some(1));
        for output in [
            command().args(["--stdout", "job"]).output().unwrap(),
            command()
                .arg("--stdin")
                .stdin(fs::File::open(&path).unwrap())
                .output()
                .unwrap(),
        ] {
            assert!(output.status.success(), "{args:?}: {output:?}");
            assert_eq!(output.stdout, expected.as_bytes());
        }
        assert_eq!(&fs::read_to_string(&path).unwrap(), input);
        for _ in 0..2 {
            let output = command().arg("job").output().unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            assert_eq!(&fs::read_to_string(&path).unwrap(), expected);
            assert!(check().status.success());
        }
    }
}

fn assert_fmt_rejects_config_in_every_mode(config: &str, env_adapter: &str, diagnostic: &str) {
    let dir = TempDir::new("fmt-invalid-config");
    let path = dir.path.join("job");
    let source = "(dfl   1)";
    fs::write(&path, source).unwrap();
    fs::write(dir.path.join("init"), config).unwrap();
    for args in [
        &["job"][..],
        &["--check", "job"],
        &["--stdout", "job"],
        &["--stdin"],
    ] {
        let output = fmt_command(&dir)
            .env("DFL_ADAPTER", env_adapter)
            .args(["--config", "init"])
            .args(args)
            .stdin(fs::File::open(&path).unwrap())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{args:?}: {output:?}"
        );
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source, "{args:?}");
    }
}

#[test]
fn cli_fmt_rejects_unknown_config_adapter_before_formatting_in_every_mode() {
    assert_fmt_rejects_config_in_every_mode(
        r#"(dfl 1)(set :adapter "bogus")"#,
        "pi",
        "unknown agent adapter 'bogus'",
    );
}

#[test]
fn cli_fmt_validates_agent_vars_against_only_the_configured_adapter() {
    let dir = TempDir::new("fmt-agent-vars");
    fs::write(dir.path.join("job"), "(dfl   1)").unwrap();
    let profiles = r#"
        (adapter pi :models ((fast "f") (smart "s") (draft "d")))
        (adapter codex :models ((fast "f") (smart "s") (review "r")))"#;
    for (selection, env_adapter, valid, invalid) in [
        ("", "codex", "draft", "review"),
        (r#"(set :adapter "codex")"#, "pi", "review", "draft"),
    ] {
        let config = |model: &str, models: &str| {
            format!(r#"(dfl 1){selection}(set :agent-vars (model "{model}")){models}"#)
        };
        let bad = config(invalid, profiles);
        assert_fmt_rejects_config_in_every_mode(
            &bad,
            env_adapter,
            &format!(":agent-vars references unknown model profile '{invalid}'"),
        );
        for (settings, args) in [
            (config(valid, profiles), &[][..]),
            (config(invalid, ""), &[]),
            (bad, &["--width", "80"]),
        ] {
            fs::write(dir.path.join("init"), &settings).unwrap();
            let output = fmt_command(&dir)
                .env("DFL_ADAPTER", env_adapter)
                .args(["--config", "init", "--stdout", "job"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{settings} {args:?}: {output:?}");
            assert_eq!(output.stdout, b"(dfl 1)\n");
        }
    }
}

#[test]
fn cli_fmt_accepts_known_config_adapters_and_skips_validation_with_width() {
    let dir = TempDir::new("fmt-config-adapter");
    fs::write(dir.path.join("job"), "(dfl   1)").unwrap();
    for (adapter, args) in [
        ("pi", &[][..]),
        ("codex", &[]),
        ("bogus", &["--width", "80"]),
    ] {
        fs::write(
            dir.path.join("init"),
            format!("(dfl 1)(set :adapter \"{adapter}\")"),
        )
        .unwrap();
        let output = fmt_command(&dir)
            .args(["--config", "init", "--stdout", "job"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{adapter}: {output:?}");
        assert_eq!(output.stdout, b"(dfl 1)\n");
    }
}

#[test]
fn cli_fmt_width_settings_precedence_and_default() {
    let dir = TempDir::new("fmt-settings");
    let wide = format!("(log \"{}end\")\n", "word ".repeat(15));
    let narrow = dfl::format::format_source(&wide).unwrap();
    assert_ne!(wide, narrow);
    fs::write(dir.path.join("job"), &wide).unwrap();
    let verify = |cmd: &mut Command, expected: &str| {
        let output = cmd.args(["--stdout", "job"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
    };
    verify(&mut fmt_command(&dir), &narrow);
    let tiny = fmt_command(&dir)
        .args(["--width", "1", "--stdout", "job"])
        .output()
        .unwrap();
    assert!(tiny.status.success(), "{tiny:?}");
    assert_ne!(tiny.stdout, narrow.as_bytes());
    for (name, width) in [
        (".config/dfl/init.dfl", 100),
        ("xdg/dfl/init.dfl", 80),
        ("env", 100),
        ("explicit", 80),
    ] {
        let path = dir.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            format!("(dfl 1)(set :format-width 40)(set :format-width {width})"),
        )
        .unwrap();
    }
    verify(&mut fmt_command(&dir), &wide);
    let mut cmd = fmt_command(&dir);
    cmd.env("XDG_CONFIG_HOME", dir.path.join("xdg"));
    verify(&mut cmd, &narrow);
    verify(
        fmt_command(&dir)
            .env("XDG_CONFIG_HOME", dir.path.join("xdg"))
            .env("DFL_CONFIG", "env"),
        &wide,
    );
    verify(
        fmt_command(&dir)
            .env("DFL_CONFIG", "env")
            .args(["--config", "explicit"]),
        &narrow,
    );
}

#[test]
fn cli_fmt_rejects_width_and_settings_errors_before_writing() {
    let dir = TempDir::new("fmt-width-errors");
    let source = "(dfl   1)";
    let path = dir.path.join("job");
    fs::write(&path, source).unwrap();
    let reject = |cmd: &mut Command| {
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{cmd:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    };
    for option in ["--config", "--width"] {
        reject(fmt_command(&dir).args(["job", option]));
    }
    reject(fmt_command(&dir).args(["--config", "missing", "job"]));
    reject(fmt_command(&dir).env("DFL_CONFIG", "missing").arg("job"));
    for value in ["0", "-1", "1.5", "abc", "18446744073709551616"] {
        reject(fmt_command(&dir).args(["--width", value, "job"]));
    }
    for value in ["0", "-1", "\"100\"", "#t"] {
        fs::write(
            dir.path.join("bad"),
            format!("(dfl 1)(set :format-width {value})"),
        )
        .unwrap();
        reject(fmt_command(&dir).args(["--config", "bad", "job"]));
    }
}

#[test]
fn cli_fmt_rejects_bad_arguments_and_syntax_before_writing() {
    let dir = TempDir::new("fmt-errors");
    let source = "(dfl   1)";
    let broken = "(log \"\"\"\nmissing delimiter";
    fs::write(dir.path.join("a"), source).unwrap();
    fs::write(dir.path.join("b"), broken).unwrap();
    for args in [
        &[][..],
        &["--check"],
        &["--stdout"],
        &["--stdout", "a", "a"],
        &["--stdin", "a"],
        &["--stdin", "--check"],
        &["--check", "--stdout", "a"],
        &["--check", "--check", "a"],
        &["--dry-run", "a"],
        &["a", "missing"],
        &["a", "b"],
        &["--stdout", "b"],
        &["--stdin"],
    ] {
        let output = fmt_command(&dir)
            .args(args)
            .stdin(fs::File::open(dir.path.join("b")).unwrap())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    assert_eq!(fs::read_to_string(dir.path.join("a")).unwrap(), source);
    assert_eq!(fs::read_to_string(dir.path.join("b")).unwrap(), broken);
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn cli_fmt_preserves_permissions_and_refuses_unsafe_replacements() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = TempDir::new("fmt-safe");
    let path = dir.path.join("job");
    let source = "(dfl    1)";
    fs::write(&path, source).unwrap();
    symlink(&path, dir.path.join("link")).unwrap();
    fs::hard_link(&path, dir.path.join("hard")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["link", "hard", "."] {
        assert!(!fmt_command(&dir)
            .arg(name)
            .output()
            .unwrap()
            .status
            .success());
    }
    assert!(dir.path.join("link").is_symlink());
    fs::remove_file(dir.path.join("hard")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let run = || fmt_command(&dir).arg("job").output().unwrap();
    assert!(!run().status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(run().status.success());
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 2);
}

#[test]
fn cli_check_validates_workflows_and_configs() {
    let temp = TempDir::new("check-configs");
    let empty_config = temp.path.join("empty.dfl");
    fs::write(&empty_config, "(dfl 1)\n").unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");

    let name = "init.dfl";
    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(examples.join(name))
        .arg("--config")
        .arg(&empty_config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{name}: stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ok ") && stdout.contains("  config  forms "),
        "{name}: {stdout}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(examples.join("learn/basics/params.dfl"))
        .arg("--config")
        .arg(&empty_config)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("agents 1  statements 4"), "{stdout}");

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

#[cfg(unix)]
#[test]
fn cli_reports_step_lifecycle_and_run_summary() {
    let temp = TempDir::new("console-lifecycle");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent writer)
            (run writer "x" :writes ("out.md"))
        "#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("printf ok > out.md")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("run "), "stdout: {stdout}");
    assert!(
        stdout.contains(&format!(
            "> step 1  writer  workspace {}",
            temp.path.display()
        )),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("ok step 1  writer  "), "stdout: {stdout}");
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 1  ok 1  failed 0  "),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("stats      "), "stdout: {stdout}");
    let logs_root = fs::read_dir(&logs).unwrap().next().unwrap().unwrap().path();
    let run_json = fs::read_to_string(logs_root.join("run.jsonl")).unwrap();
    assert_eq!(run_json.matches("\"type\":\"run_start\"").count(), 1);
    assert_eq!(run_json.matches("\"type\":\"step_start\"").count(), 1);
    assert_eq!(run_json.matches("\"type\":\"step_end\"").count(), 1);
    assert!(run_json.contains("\"step\":1"));
    assert!(
        stdout.contains(&format!("logs       {}", logs_root.display())),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("artifacts  "), "stdout: {stdout}");
}

#[cfg(unix)]
#[test]
fn cli_reports_failed_steps_and_done_summary() {
    let temp = TempDir::new("console-failed");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let logs = temp.path.join("logs");

    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("exit 3")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("> step 1  a  workspace"), "{stdout}");
    assert!(stdout.contains("failed step 1  a  "), "{stdout}");
    assert!(
        stdout.contains("done failed  run ") && stdout.contains("  steps 1  ok 0  failed 1  "),
        "{stdout}"
    );
    assert!(
        stdout.contains("  logs       ") && stdout.contains("  artifacts  "),
        "{stdout}"
    );
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.starts_with("error:"))
            .count(),
        1,
        "stderr: {stderr}"
    );
    assert!(stderr.contains("exited with an error"), "stderr: {stderr}");

    let pre_step = temp.path.join("pre-step.dfl");
    fs::write(
        &pre_step,
        "(dfl 1)\n(agent a)\n(run a \"x\" :reads (\"missing.md\"))\n",
    )
    .unwrap();
    let pre_logs = temp.path.join("pre-logs");
    let output = cli_run(&pre_step, &temp.path, Some(&pre_logs), &config)
        .arg("--agent-command")
        .arg(":")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("> step 1"), "{stdout}");
    assert!(
        stdout.contains("done failed  run ") && stdout.contains("  steps 0  ok 0  failed 0  "),
        "{stdout}"
    );

    let fallback = temp.path.join("fallback.dfl");
    fs::write(
        &fallback,
        "(dfl 1)\n(agent a)\n(run a \"x\" :on-fail (log \"recovered\"))\n",
    )
    .unwrap();
    let fallback_logs = temp.path.join("fallback-logs");
    let output = cli_run(&fallback, &temp.path, Some(&fallback_logs), &config)
        .arg("--agent-command")
        .arg("exit 1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("failed step 1  a  "), "{stdout}");
    assert!(stdout.contains("* recovered"), "{stdout}");
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 1  ok 0  failed 1  "),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn dry_run_reports_step_numbers_preserving_fields() {
    let temp = TempDir::new("dry-run-steps");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent a)
            (agent b)
            (run a "first")
            (run b "second")
        "#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("> dry-run  step 1  a  ")),
        "stdout: {stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("> dry-run  step 2  b  ")),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("  pi argv: pi "), "stdout: {stdout}");
    assert!(stdout.contains("  prompt: first"), "stdout: {stdout}");
    assert!(stdout.contains("  prompt: second"), "stdout: {stdout}");
}

#[cfg(unix)]
#[test]
fn dry_run_skips_failed_step_number_before_next_visible_step() {
    let temp = TempDir::new("dry-run-on-fail-steps");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :pi-flags (\"--no-extensions\"))\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent bad :mcp ("docs"))
            (agent good)
            (run bad "bad" :on-fail (log "ignored"))
            (run good "good")
        "#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("* ignored"), "stdout: {stdout}");
    assert!(!stdout.contains("  bad  "), "stdout: {stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("> dry-run  step 1  good  ")),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn pi_adapter_does_not_wait_for_background_stdout_holder() {
    let temp = TempDir::new("pi-background-stdout");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let session = r#"{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}"#;
    let settled = r#"{"type":"agent_settled","aborted":false}"#;
    let stub = temp.path.join("fake-pi");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{session}'\n\
         printf '%s\\n' '{settled}'\n\
         sleep 3 &\n"
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let mut child = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("dfl hung waiting for background process holding pi stdout");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "stderr: {stderr}");
    assert!(stdout.contains("ok step 1  a  "), "stdout: {stdout}");
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 1  ok 1  failed 0  "),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn cli_reports_run_stats_for_pi_adapter() {
    let temp = TempDir::new("console-stats");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_end","toolName":"read","isError":false}'
printf '%s\n' '{"type":"tool_execution_end","toolName":"bash","isError":true}'
printf '%s\n' '{"type":"turn_end","message":{"role":"assistant","usage":{"input":1000,"output":200,"cacheRead":300,"cacheWrite":0,"totalTokens":1500,"cost":{"total":0.0123}}}}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 1  ok 1  failed 0  "),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains(
            "stats      tools 2  errors 1  turns 1  tokens 1.5k (in 1k, out 200, cache 300)  cost $0.012"
        ),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn cli_tool_events_include_indented_detail_and_jsonl_field() {
    let temp = TempDir::new("tool-detail");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    let workspace = fs::canonicalize(&temp.path).unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"read","args":{"path":"@WORKSPACE@/src/lib.rs"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"read","isError":false}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c2","toolName":"bash","args":{"command":"cargo test\n  --all-targets"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c2","toolName":"bash","isError":false}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c3","toolName":"edit","args":{"path":"@WORKSPACE@/src/lib.rs","edits":[{},{}]}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c3","toolName":"edit","isError":true}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("@WORKSPACE@", &workspace.display().to_string());
    write_executable(&stub, &script);

    let logs = temp.path.join("logs-text");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("  > read src/lib.rs\n"), "stdout: {stdout}");
    assert!(
        stdout.contains("  ok read src/lib.rs\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("  ok bash cargo test --all-targets\n"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("  x edit src/lib.rs\n"), "stdout: {stdout}");

    let logs_jsonl = temp.path.join("logs-jsonl");
    let output = cli_run(&program, &temp.path, Some(&logs_jsonl), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let tools = events_of(&events, "tool");
    assert_eq!(tools.len(), 3, "stdout: {stdout}");
    assert_eq!(tools[0].str_field("detail"), "src/lib.rs");
    assert_eq!(tools[1].str_field("detail"), "\"cargo test --all-targets\"");
    assert_eq!(tools[2].str_field("detail"), "src/lib.rs (2 edits)");
    assert!(!tools[2].bool_field("ok"));
}

#[cfg(unix)]
#[test]
fn cli_tool_output_caps_lines_and_verbose_expands() {
    let temp = TempDir::new("tool-output-verbose");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"echo ok"}}'
printf '%s\n' '{"type":"tool_execution_update","toolCallId":"c1","toolName":"bash","partialResult":{"content":[{"type":"text","text":"partial"}]}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);

    let logs = temp.path.join("logs-text");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("  ok bash echo ok\n"), "stdout: {stdout}");
    for line in ["l1", "l4", "l5", "l10", "omitted"] {
        assert!(!stdout.contains(line), "stdout: {stdout}");
    }

    let verbose_logs = temp.path.join("logs-verbose");
    let output = cli_run(&program, &temp.path, Some(&verbose_logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--verbose")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("    l4\n    l5\n    l6\n    l7\n    l8\n    l9\n    l10\n"),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("omitted"), "stdout: {stdout}");
}

#[cfg(unix)]
#[test]
fn cli_tool_calls_render_pi_style() {
    let temp = TempDir::new("tool-calls-pi-style");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    let workspace = fs::canonicalize(&temp.path).unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"read","args":{"path":"@WORKSPACE@/src/lib.rs","offset":5,"limit":10}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"read","isError":false}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c2","toolName":"edit","args":{"path":"@WORKSPACE@/src/lib.rs","edits":[{"oldText":"old","newText":"new"}]}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c2","toolName":"edit","isError":false,"result":{"content":[{"type":"text","text":"Successfully replaced 1 block(s)."}]}}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c3","toolName":"write","args":{"path":"@WORKSPACE@/out.md","content":"a\nb"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c3","toolName":"write","isError":false,"result":{"content":[{"type":"text","text":"Successfully wrote file"}]}}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c4","toolName":"grep","args":{"pattern":"fn main","path":"@WORKSPACE@/src"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c4","toolName":"grep","isError":false}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c5","toolName":"mcp__docs__search","args":{"query":"q"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c5","toolName":"mcp__docs__search","isError":false}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("@WORKSPACE@", &workspace.display().to_string());
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("  ok read src/lib.rs:5-14\n"), "{stdout}");
    assert!(stdout.contains("  ok edit src/lib.rs  +1 -1\n"), "{stdout}");
    assert!(stdout.contains("  ok write out.md\n"), "{stdout}");
    assert!(stdout.contains("  ok grep /fn main/ in src\n"), "{stdout}");
    assert!(
        stdout.contains("  ok mcp__docs__search query=\"q\"\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("Successfully"), "{stdout}");
    assert!(!stdout.contains("    - old"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_parallel_steps_have_distinct_numbers() {
    let temp = TempDir::new("console-parallel");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent a)
            (agent b)
            (parallel (run a "x") (run b "y"))
        "#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("sleep 0.03")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut pairs: Vec<(String, String)> = stdout
        .lines()
        .filter(|line| line.trim_start().starts_with("> step "))
        .map(|line| {
            let mut parts = line.split_whitespace();
            parts.next();
            parts.next();
            let step = parts.next().unwrap().to_string();
            let agent = parts.next().unwrap().to_string();
            (step, agent)
        })
        .collect();
    pairs.sort();
    assert_eq!(pairs.len(), 2, "stdout: {stdout}");
    let mut steps: Vec<&str> = pairs.iter().map(|(step, _)| step.as_str()).collect();
    steps.sort();
    assert_eq!(steps, vec!["1", "2"], "stdout: {stdout}");
    let mut agents: Vec<&str> = pairs.iter().map(|(_, agent)| agent.as_str()).collect();
    agents.sort();
    assert_eq!(agents, vec!["a", "b"], "stdout: {stdout}");
    for (step, agent) in &pairs {
        assert!(
            stdout.contains(&format!("ok step {step}  {agent}  ")),
            "missing end for step {step} agent {agent}: {stdout}"
        );
    }
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 2  ok 2  failed 0  "),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn pi_adapter_streams_tools_and_attributes_output() {
    let temp = TempDir::new("pi-stream");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent worker)
            (run worker "x" :writes ("out.md"))
        "#,
    )
    .unwrap();
    let session = r#"{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}"#;
    let tool = r#"{"type":"tool_execution_end","toolName":"read","isError":false}"#;
    let message = r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"line1\nline2"}]}}"#;
    let settled = r#"{"type":"agent_settled","aborted":false}"#;
    let events = format!("{session}\n{tool}\n{message}\n{settled}\n");
    let release = temp.path.join("release");
    let stub = temp.path.join("fake-pi");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{session}'\n\
         printf '%s\\n' '{tool}'\n\
         printf 'err1\\n' >&2\n\
         printf 'err2\\n' >&2\n\
         printf 'err3\\n' >&2\n\
         printf 'err4\\n' >&2\n\
         printf 'err5\\n' >&2\n\
         printf 'err6\\n' >&2\n\
         while [ ! -f '{release}' ]; do sleep 0.05; done\n\
         printf '%s\\n' '{message}'\n\
         printf '%s\\n' '{settled}'\n\
         printf ok > out.md\n",
        release = release.display()
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let mut child = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let line = line.unwrap();
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut lines = Vec::new();
    let mut saw_tool_before_exit = false;
    loop {
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(line) => {
                if line.trim_start().starts_with("ok read") {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "tool event appeared only after pi exited"
                    );
                    fs::write(&release, "go").unwrap();
                    saw_tool_before_exit = true;
                }
                lines.push(line);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for dfl output"),
        }
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert!(status.success());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(saw_tool_before_exit);
    let combined = lines.join("\n");
    assert_eq!(
        combined
            .lines()
            .filter(|line| line.trim_start().starts_with("ok read"))
            .count(),
        1,
        "stdout: {combined}"
    );
    assert!(
        combined.contains("> step 1  worker  workspace "),
        "stdout: {combined}"
    );
    assert!(
        combined.contains("  result step 1 worker:\n    line1\n    line2"),
        "stdout: {combined}"
    );
    assert!(combined.contains("  trace  "), "stdout: {combined}");
    assert!(
        combined.contains("done ok  run ") && combined.contains("  steps 1  ok 1  failed 0  "),
        "{combined}"
    );
    assert!(stderr.contains("stderr  step 1  worker  err6"), "{stderr}");
    assert!(
        !stderr.contains("err1"),
        "stderr tail should have last 5 lines: {stderr}"
    );
    let run_dir = fs::read_dir(&logs).unwrap().next().unwrap().unwrap().path();
    let step_log = run_dir.join("001-agent.jsonl");
    assert_eq!(fs::read(&step_log).unwrap(), events.as_bytes());

    let verbose_logs = temp.path.join("logs-verbose");
    let verbose_output = cli_run(&program, &temp.path, Some(&verbose_logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--verbose")
        .output()
        .unwrap();
    assert!(
        verbose_output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&verbose_output.stderr)
    );
    let verbose_stderr = String::from_utf8_lossy(&verbose_output.stderr);
    assert!(verbose_stderr.contains("err1"), "{verbose_stderr}");
    assert!(verbose_stderr.contains("err6"), "{verbose_stderr}");
}

#[cfg(unix)]
#[test]
fn pi_adapter_keeps_summary_on_nonzero_exit_and_hides_it_on_invalid_stream() {
    let temp = TempDir::new("pi-errors");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let session = r#"{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}"#;
    let tool = r#"{"type":"tool_execution_end","toolName":"read","isError":false}"#;
    let message = r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"bye"}]}}"#;
    let settled = r#"{"type":"agent_settled","aborted":false}"#;
    let stub = temp.path.join("fake-pi");
    write_executable(
        &stub,
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' '{session}'\n\
             printf '%s\\n' '{tool}'\n\
             printf '%s\\n' '{message}'\n\
             printf '%s\\n' '{settled}'\n\
             exit 7\n"
        ),
    );
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("  ok read"), "{stdout}");
    assert!(stdout.contains("  result step 1 a:\n    bye"), "{stdout}");
    assert!(stdout.contains("  trace  "), "{stdout}");
    assert!(stdout.contains("failed step 1  a  "), "{stdout}");
    assert!(
        stdout.contains("done failed  run ") && stdout.contains("  steps 1  ok 0  failed 1  "),
        "{stdout}"
    );
    assert!(
        stdout.contains("stats      tools 1  errors 0  turns 0  tokens 0"),
        "{stdout}"
    );
    assert!(stderr.contains("exited with an error"), "{stderr}");

    let invalid = temp.path.join("fake-pi-invalid");
    write_executable(
        &invalid,
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' '{session}'\n\
             printf '%s\\n' '{tool}'\n\
             printf 'not-json\\n'\n"
        ),
    );
    let invalid_logs = temp.path.join("invalid-logs");
    let output = cli_run(&program, &temp.path, Some(&invalid_logs), &config)
        .arg("--pi-command")
        .arg(invalid.display().to_string())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("  ok read"), "{stdout}");
    assert!(!stdout.contains("  trace  "), "{stdout}");
    assert!(!stdout.contains("result step "), "{stdout}");
    assert!(stdout.contains("failed step 1  a  "), "{stdout}");
    assert!(
        stdout.contains("done failed  run ") && stdout.contains("  steps 1  ok 0  failed 1  "),
        "{stdout}"
    );
    assert!(
        stderr.contains("invalid JSONL record at line 3"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn cli_reports_run_file_depth_and_single_done_summary() {
    let temp = TempDir::new("console-run-file");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent a)
            (run a "x")
            (until (exists? "never") :max 2 :on-limit (log "limit") (log "tick"))
        "#,
    )
    .unwrap();
    fs::write(
        temp.path.join("mid.dfl"),
        "(dfl 1)\n(run-file \"child.dfl\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file \"mid.dfl\")\n").unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&parent, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "-> run-file mid.dfl  depth 1"),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line == "  -> run-file child.dfl  depth 2"),
        "{stdout}"
    );
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.trim_start().starts_with("-> run-file "))
            .count(),
        2,
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("    > step 1  a  workspace ")),
        "{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "    ~ until 1/2"),
        "{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "    ~ until 2/2"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("      * tick").count(), 2, "{stdout}");
    assert!(stdout.lines().any(|line| line == "    * limit"), "{stdout}");
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 1  ok 1  failed 0  "),
        "{stdout}"
    );
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.contains("done ok  run "))
            .count(),
        1,
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn cli_jsonl_events_are_unaffected_by_verbose() {
    let temp = TempDir::new("jsonl-verbose-invariance");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    let long_command = "x".repeat(120);
    let stub = temp.path.join("fake-pi");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' '{{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}}'
printf '%s\n' '{{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{{"command":"{long_command}"}}}}'
printf '%s\n' '{{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false}}'
printf '%s\n' '{{"type":"tool_execution_start","toolCallId":"c2","toolName":"custom","args":{{"payload":"private-payload-marker"}}}}'
printf '%s\n' '{{"type":"tool_execution_end","toolCallId":"c2","toolName":"custom","isError":false}}'
printf '%s\n' '{{"type":"tool_execution_start","toolCallId":"c3","toolName":"custom","args":{{"payload":"private-payload-marker","query":"DFL output"}}}}'
printf '%s\n' '{{"type":"tool_execution_end","toolCallId":"c3","toolName":"custom","isError":false}}'
printf '%s\n' '{{"type":"tool_execution_start","toolCallId":"c4","toolName":"custom","args":{{"path":"./src/lib.rs"}}}}'
printf '%s\n' '{{"type":"tool_execution_end","toolCallId":"c4","toolName":"custom","isError":false}}'
printf 'err1\n' >&2
printf 'err2\n' >&2
printf 'err3\n' >&2
printf 'err4\n' >&2
printf 'err5\n' >&2
printf 'err6\n' >&2
printf 'err7\n' >&2
printf '%s\n' '{{"type":"agent_settled","aborted":false}}'
"#
    );
    write_executable(&stub, &script);

    let mut details = Vec::new();
    for (suffix, verbose) in [("plain", false), ("verbose", true)] {
        let logs = temp.path.join(format!("logs-{suffix}"));
        let mut command = cli_run(&program, &temp.path, Some(&logs), &config);
        command
            .arg("--pi-command")
            .arg(stub.display().to_string())
            .arg("--output")
            .arg("jsonl");
        if verbose {
            command.arg("--verbose");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let events = parse_jsonl_stdout(&stdout);
        let tools = events_of(&events, "tool");
        assert_eq!(tools.len(), 4, "stdout: {stdout}");
        assert_eq!(tools[1].str_field("tool"), "custom");
        assert!(tools[1].null_field("detail"), "{suffix}: {:?}", tools[1]);
        assert!(!format!("{tools:?}").contains("private-payload-marker"));
        assert_eq!(tools[2].str_field("detail"), "\"DFL output\"");
        assert_eq!(tools[3].str_field("detail"), "src/lib.rs");
        let detail = tools[0].str_field("detail");
        assert!(detail.ends_with("…\""), "detail: {detail}");
        assert!(detail.chars().count() < 100, "detail: {detail}");
        details.push(detail.to_string());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("err7"), "{suffix} stderr: {stderr}");
        assert!(!stderr.contains("err1"), "{suffix} stderr: {stderr}");
        assert!(!stderr.contains("err2"), "{suffix} stderr: {stderr}");
    }
    assert_eq!(details[0], details[1]);
}

#[cfg(unix)]
#[test]
fn cli_dry_run_nested_agents_are_indented() {
    let temp = TempDir::new("dry-run-nested");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent a)\n(run a \"x\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file \"child.dfl\")\n").unwrap();
    let output = cli_run(&parent, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "-> run-file child.dfl  depth 1"),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("  > dry-run  step 1  a  workspace ")),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("    pi argv: pi ")),
        "{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "    prompt: x"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn parallel_pi_usage_overflow_keeps_one_complete_attempt() {
    let temp = TempDir::new("parallel-pi-usage-limit");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent a)
(agent b)
(parallel (run a "one") (run b "two"))"#,
    )
    .unwrap();
    let stub = temp.path.join("fake-pi");
    // Each attempt reports 2^63 tokens, independent of completion order.
    write_executable(
        &stub,
        r#"#!/bin/sh
printf '%s\n' '{"type":"session"}'
printf '%s\n' '{"type":"turn_end","message":{"usage":{"input":1,"cacheWrite":9223372036854775807,"cost":{"total":0.25}}}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#,
    );
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--pi-command")
        .arg(&stub)
        .args(["--output", "jsonl"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("panicked"),
        "{output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let done = events.last().unwrap();
    assert_eq!(done.kind(), "done", "{stdout}");
    assert_eq!(done.str_field("status"), "failed");
    assert!(done.str_field("error").contains("overflow"), "{stdout}");
    assert_eq!(done.u64_field("steps"), 2);
    let stats = events_of(&events, "stats");
    assert_eq!(stats.len(), 1, "{stdout}");
    assert_eq!(stats[0].u64_field("turns"), 1);
    assert_eq!(stats[0].u64_field("input_tokens"), 1);
    assert_eq!(stats[0].u64_field("total_tokens"), 1 << 63);
    assert_eq!(stats[0].f64_field("cost"), 0.25);
}

#[cfg(unix)]
#[test]
fn cli_parallel_pi_tools_are_tagged_with_step_and_agent() {
    let temp = TempDir::new("pi-parallel-tags");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a)\n(agent b)\n(parallel (run a \"x\") (run b \"y\"))\n",
    )
    .unwrap();
    let release = temp.path.join("release");
    let stub = temp.path.join("fake-pi");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' '{{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}}'
while [ ! -f '{release}' ]; do sleep 0.02; done
printf '%s\n' '{{"type":"tool_execution_end","toolName":"read","isError":false}}'
sleep 0.2
printf '%s\n' '{{"type":"agent_settled","aborted":false}}'
"#,
        release = release.display()
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let mut child = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let line = line.unwrap();
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut lines = Vec::new();
    let mut started = 0usize;
    loop {
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(line) => {
                if line.trim_start().starts_with("> step ") {
                    started += 1;
                    if started == 2 {
                        std::thread::sleep(Duration::from_millis(50));
                        fs::write(&release, "go").unwrap();
                    }
                }
                lines.push(line);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for dfl output"),
        }
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert!(status.success());
    let combined = lines.join("\n");
    let pairs: Vec<(String, String)> = lines
        .iter()
        .filter(|line| line.trim_start().starts_with("> step "))
        .map(|line| {
            let mut parts = line.split_whitespace();
            parts.next();
            parts.next();
            let step = parts.next().unwrap().to_string();
            let agent = parts.next().unwrap().to_string();
            (step, agent)
        })
        .collect();
    assert_eq!(pairs.len(), 2, "{combined}");
    for (step, agent) in pairs {
        assert!(
            combined.contains(&format!("[step {step} {agent}]  read")),
            "missing parallel tag for step {step} agent {agent}: {combined}"
        );
    }
}

#[cfg(all(
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
))]
#[test]
fn cli_interactive_sessions_in_pty() {
    let temp = TempDir::new("tty-sessions");
    let result = Command::new("python3")
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/tty_sessions.py"
        ))
        .arg(env!("CARGO_BIN_EXE_dfl"))
        .env("DFL_TEST_NATIVE", document_contracts::NATIVE)
        .current_dir(&temp.path)
        .output();
    let output = match result {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping PTY coverage: python3 not found");
            return;
        }
        other => other.unwrap(),
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cli_parallel_pi_tools_live_blocks_stay_grouped_in_pty() {
    if Command::new("script").arg("--version").output().is_err() {
        return;
    }
    let temp = TempDir::new("pi-parallel-live-grouping");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent w)\n(run w \"x\")\n").unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"echo first"}}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c2","toolName":"bash","args":{"command":"echo second"}}'
printf '%s\n' '{"type":"tool_execution_update","toolCallId":"c1","toolName":"bash","partialResult":{"content":[{"type":"text","text":"first partial"}]}}'
printf '%s\n' '{"type":"tool_execution_update","toolCallId":"c2","toolName":"bash","partialResult":{"content":[{"type":"text","text":"second partial"}]}}'
sleep 0.2
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c2","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"second out"}]}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"first out"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);
    let command =
        "stty cols 80 rows 24; exec </dev/null \"$DFL_BIN\" run task.dfl --config init.dfl --adapter pi --pi-command ./fake-pi";
    let output = Command::new("script")
        .arg("-qefc")
        .arg(command)
        .arg("/dev/null")
        .current_dir(&temp.path)
        .env("DFL_BIN", env!("CARGO_BIN_EXE_dfl"))
        .env("TERM", "xterm-256color")
        .env("SHELL", "/bin/sh")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let raw = raw.replace('\r', "");
    assert!(
        raw.contains("  ▸ bash echo first"),
        "missing active first call: {raw:?}"
    );
    assert!(
        raw.contains("  ▸ bash echo second"),
        "missing active second call: {raw:?}"
    );
    assert!(
        raw.contains("  ✓ bash echo first"),
        "missing completed first call: {raw:?}"
    );
    assert!(
        raw.contains("  ✓ bash echo second"),
        "missing completed second call: {raw:?}"
    );
    assert!(
        raw.find("  ✓ bash echo second").unwrap() < raw.find("  ✓ bash echo first").unwrap(),
        "completed parallel calls should print in completion order: {raw:?}"
    );
    assert!(
        !raw.contains("first partial"),
        "live partial leaked: {raw:?}"
    );
    assert!(
        !raw.contains("second partial"),
        "live partial leaked: {raw:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cli_long_bash_input_wraps_in_pty() {
    if Command::new("script").arg("--version").output().is_err() {
        return;
    }
    let temp = TempDir::new("pi-long-bash-input-wrap");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent w)\n(run w \"x\")\n").unwrap();
    let command = format!("echo {}", "x".repeat(140));
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"@COMMAND@"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"ok"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#
    .replace("@COMMAND@", &command);
    write_executable(&stub, &script);
    let script_command =
        "stty cols 80 rows 24; exec </dev/null \"$DFL_BIN\" run task.dfl --config init.dfl --adapter pi --pi-command ./fake-pi";
    let output = Command::new("script")
        .arg("-qefc")
        .arg(script_command)
        .arg("/dev/null")
        .current_dir(&temp.path)
        .env("DFL_BIN", env!("CARGO_BIN_EXE_dfl"))
        .env("TERM", "xterm-256color")
        .env("SHELL", "/bin/sh")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .replace('\r', "");
    let expected = format!("  ✓ bash echo {}\n  {}\n", "x".repeat(66), "x".repeat(74));
    assert!(raw.contains(&expected), "missing wrapped input: {raw:?}");
    assert!(!raw.contains("x…"), "long input was truncated: {raw:?}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn final_response_in_pty(workspace: &Path, adapter: &str) -> String {
    let command = format!(
        r#"stty cols 80 rows 24; exec </dev/null "$DFL_BIN" run task.dfl --config init.dfl --adapter {adapter} --{adapter}-command ./fake-agent"#
    );
    let mut script = Command::new("script");
    #[cfg(target_os = "linux")]
    script.args(["-qefc", &command, "/dev/null"]);
    #[cfg(target_os = "macos")]
    script.args(["-q", "/dev/null", "/bin/sh", "-c", &command]);
    let output = script
        .current_dir(workspace)
        .env("DFL_BIN", env!("CARGO_BIN_EXE_dfl"))
        .env_remove("DFL_LOG_DIR")
        .env("CODEX_HOME", workspace.join("codex-home"))
        .env("TERM", "xterm-256color")
        .env("SHELL", "/bin/sh")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{adapter}: {output:?}");
    String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .replace('\r', "")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn named_parallel_final_headers_follow_their_answers_in_pty() {
    #[cfg(target_os = "linux")]
    if Command::new("script").arg("--version").output().is_err() {
        return;
    }
    for adapter in ["pi", "codex"] {
        let temp = TempDir::new("named-parallel-final");
        named_parallel_fixture(&temp.path);
        let raw = final_response_in_pty(&temp.path, adapter);
        let history = parse_jsonl_stdout(
            &fs::read_to_string(only_run_dir(&temp.path).join("logs/run.jsonl")).unwrap(),
        );
        let starts = events_of(&history, "step_start");
        let blocks: Vec<_> = raw.split("  ◆ result step ").skip(1).collect();
        assert_eq!(blocks.len(), 3, "{adapter}: {raw:?}");
        for (step, block) in [2, 1, 3].into_iter().zip(blocks) {
            let start = starts.iter().find(|e| e.u64_field("step") == step).unwrap();
            assert_eq!(start.str_field("agent"), "reviewer");
            let text = start.str_field("prompt");
            let (name, label) = match text {
                "facts" => ("check-facts", "reviewer check-facts"),
                "style" => ("check-style", "reviewer check-style"),
                "facts-style" => ("reviewer", "reviewer"),
                _ => panic!("unexpected prompt: {text}"),
            };
            assert_eq!(start.str_field("name"), name);
            assert!(
                block.starts_with(&format!("{step} {label}\n    {text}\n")),
                "{adapter}: {raw:?}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cli_final_response_wraps_words_in_pty() {
    if Command::new("script").arg("--version").output().is_err() {
        return;
    }
    let temp = TempDir::new("pi-final-wrap");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent w)\n(run w \"x\")\n(return (concat \"**Result**\\n\" (output \"w\")))\n",
    )
    .unwrap();
    let final_text = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four";
    let stub = temp.path.join("fake-agent");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' '{{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}}'
printf '%s\n' '{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"{final_text}"}}]}}}}'
printf '%s\n' '{{"type":"agent_settled","aborted":false}}'
"#
    );
    write_executable(&stub, &script);
    let raw = final_response_in_pty(&temp.path, "pi");
    let header = "  ◆ result step 1 w\n";
    let start = raw
        .find(header)
        .map(|index| index + header.len())
        .unwrap_or_else(|| panic!("missing decorated result header: {raw:?}"));
    let rest = &raw[start..];
    let end = rest
        .find("  trace  ")
        .unwrap_or_else(|| panic!("missing trace line: {raw:?}"));
    let body: Vec<&str> = rest[..end]
        .lines()
        .filter(|line| line.starts_with("    "))
        .collect();
    assert!(body.len() >= 2, "final response was not wrapped: {raw:?}");
    for line in &body {
        assert!(!line.contains('\x1b'), "ansi in body: {line:?}");
        assert!(line.chars().count() <= 80, "line too wide: {line:?}");
        assert!(!line.contains('…'), "final text was truncated: {line:?}");
    }
    let joined = body
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(joined, final_text, "words were split or lost: {raw:?}");
    let (_, returned) = raw
        .split_once("  ↩ return\n    Result\n")
        .unwrap_or_else(|| panic!("missing Markdown return: {raw:?}"));
    let lines: Vec<_> = returned
        .lines()
        .take_while(|line| line.starts_with("    "))
        .collect();
    assert!(lines.iter().all(|line| line.chars().count() <= 80));
    assert_eq!(
        lines
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" "),
        final_text
    );
}

#[cfg(unix)]
#[test]
fn cli_resume_verbose_shows_full_tool_output() {
    let temp = TempDir::new("resume-verbose");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent w)\n(run w \"x\" :writes (\"out.txt\"))\n",
    )
    .unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"echo ok"}}'
printf '%s\n' '{"type":"tool_execution_update","toolCallId":"c1","toolName":"bash","partialResult":{"content":[{"type":"text","text":"partial"}]}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
if [ -f allow ]; then printf ok > out.txt; else exit 1; fi
"#;
    write_executable(&stub, script);
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path)
        .arg("--verbose")
        .output()
        .unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(stdout.contains("resume "), "{stdout}");
    assert!(stdout.contains("    l6\n    l7\n"), "{stdout}");
    assert!(!stdout.contains("more lines"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_failed_run_shows_resume_command_only_when_needed() {
    let temp = TempDir::new("resume-hint");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();

    let ok_output = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(":")
        .output()
        .unwrap();
    assert!(ok_output.status.success());
    let ok_stdout = String::from_utf8_lossy(&ok_output.stdout);
    assert!(!ok_stdout.contains("dfl resume "), "{ok_stdout}");

    let space_dir = temp.path.join("work space");
    fs::create_dir_all(&space_dir).unwrap();
    let from_cwd = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--agent-command")
        .arg("exit 3")
        .current_dir(&space_dir)
        .env_remove("DFL_ADAPTER")
        .output()
        .unwrap();
    assert!(!from_cwd.status.success());
    let stdout = String::from_utf8_lossy(&from_cwd.stdout);
    let resume_line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("resume"))
        .unwrap_or_else(|| panic!("missing resume line: {stdout}"));
    assert!(resume_line.contains("dfl resume "), "{resume_line}");
    assert!(!resume_line.contains("--workspace"), "{resume_line}");

    let from_elsewhere = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .arg("--agent-command")
        .arg("exit 3")
        .arg("--workspace")
        .arg(&space_dir)
        .current_dir(&temp.path)
        .env_remove("DFL_ADAPTER")
        .output()
        .unwrap();
    assert!(!from_elsewhere.status.success());
    let stdout = String::from_utf8_lossy(&from_elsewhere.stdout);
    let resume_line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("resume"))
        .unwrap_or_else(|| panic!("missing resume line: {stdout}"));
    assert!(resume_line.contains("--workspace '"), "{resume_line}");
    assert!(resume_line.contains("work space'"), "{resume_line}");
}

#[cfg(unix)]
#[test]
fn cli_until_reports_iterations_until_condition() {
    let temp = TempDir::new("console-until");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent a)
            (until (exists? "go") :max 3 (run a "x"))
        "#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("if [ -f count ]; then touch go; else touch count; fi")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("~ until 1/3"), "{stdout}");
    assert!(stdout.contains("~ until 2/3"), "{stdout}");
    assert!(!stdout.contains("~ until 3/3"), "{stdout}");
    assert!(
        stdout.contains("done ok  run ") && stdout.contains("  steps 2  ok 2  failed 0  "),
        "{stdout}"
    );
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq)]
enum TestJson {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<TestJson>),
    Object(Vec<(String, TestJson)>),
}

#[cfg(unix)]
impl TestJson {
    fn parse(line: &str) -> TestJson {
        let mut parser = TestJsonParser {
            bytes: line.as_bytes(),
            pos: 0,
        };
        parser.skip_ws();
        let value = parser
            .value()
            .unwrap_or_else(|err| panic!("invalid JSON line {line:?}: {err}"));
        parser.skip_ws();
        assert!(
            parser.pos == parser.bytes.len(),
            "trailing data in JSON line: {line:?}"
        );
        value
    }

    fn get(&self, key: &str) -> Option<&TestJson> {
        match self {
            TestJson::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            TestJson::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            TestJson::Bool(value) => Some(*value),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            TestJson::Number(value) => Some(*value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[TestJson]> {
        match self {
            TestJson::Array(values) => Some(values),
            _ => None,
        }
    }

    fn kind(&self) -> &str {
        self.get("type")
            .and_then(TestJson::as_str)
            .unwrap_or_else(|| panic!("event without string type: {self:?}"))
    }

    fn str_field(&self, key: &str) -> &str {
        self.get(key)
            .and_then(TestJson::as_str)
            .unwrap_or_else(|| panic!("event '{}' missing string '{key}': {self:?}", self.kind()))
    }

    fn bool_field(&self, key: &str) -> bool {
        self.get(key)
            .and_then(TestJson::as_bool)
            .unwrap_or_else(|| panic!("event '{}' missing bool '{key}': {self:?}", self.kind()))
    }

    fn u64_field(&self, key: &str) -> u64 {
        let value = self
            .get(key)
            .and_then(TestJson::as_f64)
            .unwrap_or_else(|| panic!("event '{}' missing number '{key}': {self:?}", self.kind()));
        assert!(
            value >= 0.0 && value.fract() == 0.0,
            "event '{}' field '{key}' is not a non-negative integer: {value}",
            self.kind()
        );
        value as u64
    }

    fn f64_field(&self, key: &str) -> f64 {
        self.get(key)
            .and_then(TestJson::as_f64)
            .unwrap_or_else(|| panic!("event '{}' missing number '{key}': {self:?}", self.kind()))
    }

    fn null_field(&self, key: &str) -> bool {
        let value = self
            .get(key)
            .unwrap_or_else(|| panic!("event '{}' missing field '{key}': {self:?}", self.kind()));
        matches!(value, TestJson::Null)
    }

    fn array_field(&self, key: &str) -> &[TestJson] {
        self.get(key)
            .and_then(TestJson::as_array)
            .unwrap_or_else(|| panic!("event '{}' missing array '{key}': {self:?}", self.kind()))
    }

    fn str_array_field(&self, key: &str) -> Vec<&str> {
        self.array_field(key)
            .iter()
            .map(|item| {
                item.as_str().unwrap_or_else(|| {
                    panic!("event '{}' array '{key}' has non-string item", self.kind())
                })
            })
            .collect()
    }
}

#[cfg(unix)]
struct TestJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[cfg(unix)]
impl TestJsonParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> std::result::Result<(), &'static str> {
        if self.next() == Some(byte) {
            Ok(())
        } else {
            Err("unexpected byte")
        }
    }

    fn value(&mut self) -> std::result::Result<TestJson, &'static str> {
        self.skip_ws();
        match self.peek().ok_or("unexpected end of input")? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(TestJson::String),
            b't' => {
                self.literal("true")?;
                Ok(TestJson::Bool(true))
            }
            b'f' => {
                self.literal("false")?;
                Ok(TestJson::Bool(false))
            }
            b'n' => {
                self.literal("null")?;
                Ok(TestJson::Null)
            }
            b'-' | b'0'..=b'9' => self.number().map(TestJson::Number),
            _ => Err("unexpected token"),
        }
    }

    fn literal(&mut self, text: &str) -> std::result::Result<(), &'static str> {
        for byte in text.bytes() {
            self.expect(byte)?;
        }
        Ok(())
    }

    fn number(&mut self) -> std::result::Result<f64, &'static str> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("leading zero in number");
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid number"),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err("invalid fraction");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp {
                return Err("invalid exponent");
            }
        }
        let text =
            std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "invalid number")?;
        text.parse::<f64>().map_err(|_| "invalid number")
    }

    fn object(&mut self) -> std::result::Result<TestJson, &'static str> {
        self.expect(b'{')?;
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(TestJson::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.next().ok_or("unexpected end of object")? {
                b',' => continue,
                b'}' => return Ok(TestJson::Object(entries)),
                _ => return Err("expected ',' or '}'"),
            }
        }
    }

    fn array(&mut self) -> std::result::Result<TestJson, &'static str> {
        self.expect(b'[')?;
        self.skip_ws();
        let mut values = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(TestJson::Array(values));
        }
        loop {
            values.push(self.value()?);
            self.skip_ws();
            match self.next().ok_or("unexpected end of array")? {
                b',' => continue,
                b']' => return Ok(TestJson::Array(values)),
                _ => return Err("expected ',' or ']'"),
            }
        }
    }

    fn string(&mut self) -> std::result::Result<String, &'static str> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.next().ok_or("unterminated string")? {
                b'"' => return Ok(out),
                b'\\' => match self.next().ok_or("unterminated escape")? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            self.expect(b'\\')?;
                            self.expect(b'u')?;
                            let low = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid surrogate pair");
                            }
                            let combined =
                                0x10000 + (((code - 0xD800) as u32) << 10) + (low - 0xDC00) as u32;
                            out.push(char::from_u32(combined).ok_or("invalid codepoint")?);
                        } else {
                            out.push(char::from_u32(code as u32).ok_or("invalid codepoint")?);
                        }
                    }
                    _ => return Err("invalid escape"),
                },
                byte => {
                    if byte < 0x20 {
                        return Err("literal control character in string");
                    }
                    let start = self.pos - 1;
                    let rest =
                        std::str::from_utf8(&self.bytes[start..]).map_err(|_| "invalid utf8")?;
                    let ch = rest.chars().next().ok_or("invalid utf8")?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
    }

    fn hex4(&mut self) -> std::result::Result<u16, &'static str> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.next().ok_or("unterminated unicode escape")?;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err("invalid hex digit"),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }
}

#[cfg(unix)]
fn parse_jsonl_stdout(stdout: &str) -> Vec<TestJson> {
    let mut events = Vec::new();
    for line in stdout.lines() {
        assert!(!line.is_empty(), "blank line in JSONL stdout: {stdout:?}");
        let value = TestJson::parse(line);
        assert!(
            matches!(value, TestJson::Object(_)),
            "JSONL line is not an object: {line:?}"
        );
        events.push(value);
    }
    events
}

#[cfg(unix)]
fn event_types(events: &[TestJson]) -> Vec<&str> {
    events.iter().map(TestJson::kind).collect()
}

#[cfg(unix)]
fn events_of<'a>(events: &'a [TestJson], kind: &str) -> Vec<&'a TestJson> {
    events.iter().filter(|event| event.kind() == kind).collect()
}

#[cfg(unix)]
#[test]
fn cli_output_rejects_invalid_and_non_run_usage() {
    let temp = TempDir::new("output-cli-errors");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();

    let missing = cli_run(&program, &temp.path, None, &config)
        .arg("--output")
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stdout).is_empty());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("flag --output requires a value"),
        "{stderr}"
    );

    let bogus = cli_run(&program, &temp.path, None, &config)
        .arg("--output")
        .arg("bogus")
        .output()
        .unwrap();
    assert!(!bogus.status.success());
    assert!(String::from_utf8_lossy(&bogus.stdout).is_empty());
    let stderr = String::from_utf8_lossy(&bogus.stderr);
    assert!(stderr.contains("unknown output format 'bogus'"), "{stderr}");
    assert!(stderr.contains("text, jsonl"), "{stderr}");

    for command in ["check", "info"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg(command)
            .arg(&program)
            .arg("--output")
            .arg("jsonl")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{command}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--output is only supported by the run command")
                && stderr.contains(command),
            "{command} stderr: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_reports_successful_pi_run() {
    let temp = TempDir::new("jsonl-pi-success");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_end","toolName":"read","isError":false}'
printf '%s\n' '{"type":"turn_end","message":{"role":"assistant","usage":{"input":1000,"output":200,"cacheRead":300,"cacheWrite":0,"totalTokens":1500,"cost":{"total":0.0123}}}}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("[dfl]"), "{stdout}");
    assert!(!stdout.contains("[pi]"), "{stdout}");
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec![
            "run_start",
            "step_start",
            "tool",
            "agent_final",
            "trace",
            "step_end",
            "stats",
            "done"
        ],
        "stdout: {stdout}"
    );
    assert_eq!(events[1].str_field("step_id"), "root/stmt:0");
    assert_eq!(events[5].str_field("step_id"), "root/stmt:0");
    let run_id = events[0].str_field("run_id");
    assert!(!run_id.is_empty());
    for event in &events {
        assert_eq!(event.str_field("run_id"), run_id, "event: {event:?}");
    }
    let workspace = fs::canonicalize(&temp.path).unwrap().display().to_string();
    let run_start = &events[0];
    assert!(run_start
        .str_field("logs")
        .contains(&logs.display().to_string()));
    assert!(run_start.str_field("artifacts").ends_with("artifacts"));
    assert_eq!(run_start.str_field("workspace"), workspace);

    let step_start = &events[1];
    assert_eq!(step_start.u64_field("step"), 1);
    assert_eq!(step_start.str_field("agent"), "worker");
    assert_eq!(step_start.str_field("workspace"), workspace);
    assert!(step_start.null_field("model"));
    assert!(step_start.null_field("thinking"));

    let tool = &events[2];
    assert_eq!(tool.u64_field("step"), 1);
    assert_eq!(tool.str_field("agent"), "worker");
    assert_eq!(tool.str_field("tool"), "read");
    assert!(tool.bool_field("ok"));
    assert!(tool.null_field("detail"));

    let final_event = &events[3];
    assert_eq!(final_event.u64_field("step"), 1);
    assert_eq!(final_event.str_field("agent"), "worker");
    assert_eq!(final_event.str_field("text"), "done");

    let trace = &events[4];
    assert_eq!(trace.u64_field("step"), 1);
    assert_eq!(trace.str_field("agent"), "worker");
    assert!(trace.str_field("step_log").ends_with("001-agent.jsonl"));

    let step_end = &events[5];
    assert_eq!(step_end.u64_field("step"), 1);
    assert_eq!(step_end.str_field("agent"), "worker");
    assert!(step_end.bool_field("ok"));
    assert!(step_end.u64_field("duration_ms") < u64::MAX);
    assert!(step_end.null_field("error"));

    let stats = &events[6];
    assert_eq!(stats.u64_field("tools"), 1);
    assert_eq!(stats.u64_field("tool_errors"), 0);
    assert_eq!(stats.u64_field("turns"), 1);
    assert_eq!(stats.u64_field("input_tokens"), 1000);
    assert_eq!(stats.u64_field("output_tokens"), 200);
    assert_eq!(stats.u64_field("cache_read_tokens"), 300);
    assert_eq!(stats.u64_field("total_tokens"), 1500);
    assert!(stats.bool_field("cost_reported"));
    assert!((stats.f64_field("cost") - 0.0123).abs() < 1e-9);

    let done = &events[7];
    assert_eq!(done.str_field("status"), "ok");
    assert_eq!(done.u64_field("steps"), 1);
    assert_eq!(done.u64_field("ok"), 1);
    assert_eq!(done.u64_field("failed"), 0);
    assert!(done.u64_field("duration_ms") < u64::MAX);
    assert!(done.str_field("logs").contains(&logs.display().to_string()));
    assert!(done.str_field("artifacts").ends_with("artifacts"));
    assert!(done.null_field("error"));
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_escapes_agent_text() {
    let temp = TempDir::new("jsonl-pi-escape");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"quote:\" slash:\\ newline:\n tab:\t ctrl:\u0001 unicode:résumé"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(events.len(), stdout.lines().count());
    let finals = events_of(&events, "agent_final");
    assert_eq!(finals.len(), 1, "stdout: {stdout}");
    let expected = "quote:\" slash:\\ newline:\n tab:\t ctrl:\u{0001} unicode:résumé";
    assert_eq!(finals[0].str_field("text"), expected);
    assert!(stdout.contains("\\n"), "{stdout}");
    assert!(stdout.contains("\\u0001"), "{stdout}");
    assert_eq!(events.last().unwrap().kind(), "done");
}

#[cfg(unix)]
#[test]
fn final_markdown_stays_raw_in_pipes_and_jsonl() {
    let temp = TempDir::new("final-markdown-contract");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let markdown = "# Heading\n**bold** `code`\n- item\n```\nlet x = 1;\n```";
    let json_text = markdown.replace('\n', "\\n");
    let stub = temp.path.join("fake-pi");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{{\"type\":\"session\",\"version\":3}}'\n\
         printf '%s\\n' '{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{json_text}\"}}]}}}}'\n\
         printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n"
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected_block = "  result step 1 a:\n    # Heading\n    **bold** `code`\n    - item\n    ```\n    let x = 1;\n    ```";
    assert!(stdout.contains(expected_block), "{stdout}");
    assert!(!stdout.contains('\x1b'), "{stdout}");
    assert!(!stdout.contains("◆ result"), "{stdout}");

    let jsonl_logs = temp.path.join("jsonl-logs");
    let jsonl_output = cli_run(&program, &temp.path, Some(&jsonl_logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        jsonl_output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&jsonl_output.stderr)
    );
    let jsonl_stdout = String::from_utf8_lossy(&jsonl_output.stdout);
    assert!(!jsonl_stdout.contains('\x1b'), "{jsonl_stdout}");
    assert!(!jsonl_stdout.contains("◆ result"), "{jsonl_stdout}");
    let events = parse_jsonl_stdout(&jsonl_stdout);
    assert_eq!(events.len(), jsonl_stdout.lines().count());
    let finals = events_of(&events, "agent_final");
    assert_eq!(finals.len(), 1, "stdout: {jsonl_stdout}");
    assert_eq!(finals[0].u64_field("step"), 1);
    assert_eq!(finals[0].str_field("agent"), "a");
    assert_eq!(finals[0].str_field("text"), markdown);
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_reports_step_failure_and_early_errors() {
    let temp = TempDir::new("jsonl-failure");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("exit 3")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec!["run_start", "step_start", "step_end", "done"],
        "stdout: {stdout}"
    );
    let step_end = events_of(&events, "step_end")[0];
    assert!(!step_end.bool_field("ok"));
    assert_eq!(step_end.u64_field("step"), 1);
    assert_eq!(step_end.str_field("agent"), "a");
    assert!(step_end.str_field("error").contains("exited with an error"));
    let done = events.last().unwrap();
    assert_eq!(done.kind(), "done");
    assert_eq!(done.str_field("status"), "failed");
    assert!(done.str_field("error").contains("exited with an error"));
    assert_eq!(done.u64_field("steps"), 1);
    assert_eq!(done.u64_field("ok"), 0);
    assert_eq!(done.u64_field("failed"), 1);
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.starts_with("error:"))
            .count(),
        1,
        "stderr: {stderr}"
    );
    assert!(stderr.contains("exited with an error"), "{stderr}");

    let missing_param = temp.path.join("param.dfl");
    fs::write(
        &missing_param,
        "(dfl 1 :params ((need)))\n(agent a)\n(run a \"{{need}}\")\n",
    )
    .unwrap();
    let output = cli_run(
        &missing_param,
        &temp.path,
        Some(&temp.path.join("logs2")),
        &config,
    )
    .arg("--agent-command")
    .arg(":")
    .arg("--output")
    .arg("jsonl")
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing required workflow parameter"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_redirects_external_agent_stdout() {
    let temp = TempDir::new("jsonl-external-stdout");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let command = "printf agent-out; printf agent-err >&2";
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(command)
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec!["run_start", "step_start", "step_end", "done"]
    );
    assert!(!stdout.contains("agent-out"), "{stdout}");
    assert!(stderr.contains("agent-out"), "{stderr}");
    assert!(stderr.contains("agent-err"), "{stderr}");

    let text_output = cli_run(
        &program,
        &temp.path,
        Some(&temp.path.join("text-logs")),
        &config,
    )
    .arg("--agent-command")
    .arg(command)
    .arg("--output")
    .arg("text")
    .output()
    .unwrap();
    assert!(text_output.status.success());
    let stdout = String::from_utf8_lossy(&text_output.stdout);
    assert!(stdout.contains("agent-out"), "{stdout}");
    assert!(stdout.contains("run "), "{stdout}");
    assert!(stdout.contains("  logs  "), "{stdout}");
    assert!(!stdout.contains("\"type\":\"run_start\""), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_text_mode_pipes_do_not_emit_title_osc() {
    let temp = TempDir::new("text-title-osc");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let output = cli_run(&program, &temp.path, Some(&temp.path.join("logs")), &config)
        .arg("--agent-command")
        .arg("printf agent-out; printf agent-err >&2")
        .arg("--output")
        .arg("text")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("agent-out"), "{stdout}");
    assert!(!stdout.contains("\x1b]"), "{stdout}");
    assert!(!stderr.contains("\x1b]"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn cli_jsonl_mode_pipes_do_not_emit_title_osc() {
    let temp = TempDir::new("jsonl-title-osc");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let output = cli_run(&program, &temp.path, Some(&temp.path.join("logs")), &config)
        .arg("--agent-command")
        .arg(":")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("\x1b]"), "{stdout}");
    assert!(!stderr.contains("\x1b]"), "{stderr}");
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec!["run_start", "step_start", "step_end", "done"]
    );
}

#[cfg(unix)]
#[test]
fn dry_run_pipes_do_not_emit_title_osc() {
    let temp = TempDir::new("dry-run-title-osc");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("\x1b]"), "{stdout}");
    assert!(!stderr.contains("\x1b]"), "{stderr}");
    assert!(stdout.contains("dry-run"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_reports_log_until_and_run_file_events() {
    let temp = TempDir::new("jsonl-run-file");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent a)
            (run a "x")
            (log "tick")
            (log "tick")
            (until (exists? "never") :max 2 :on-limit (log "limit") (log "loop"))
        "#,
    )
    .unwrap();
    fs::write(
        temp.path.join("mid.dfl"),
        "(dfl 1)\n(run-file \"child.dfl\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file \"mid.dfl\")\n").unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&parent, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(events_of(&events, "run_start").len(), 1);
    let done = events.last().unwrap();
    assert_eq!(done.kind(), "done");
    assert_eq!(done.str_field("status"), "ok");
    assert_eq!(done.u64_field("steps"), 1);
    assert_eq!(events_of(&events, "done").len(), 1);
    let run_id = events[0].str_field("run_id");
    for event in &events {
        assert_eq!(event.str_field("run_id"), run_id, "event: {event:?}");
    }
    let run_files = events_of(&events, "run_file");
    assert_eq!(run_files.len(), 2, "stdout: {stdout}");
    assert_eq!(run_files[0].str_field("target"), "mid.dfl");
    assert_eq!(run_files[0].u64_field("depth"), 1);
    assert_eq!(run_files[1].str_field("target"), "child.dfl");
    assert_eq!(run_files[1].u64_field("depth"), 2);
    let untils = events_of(&events, "until");
    assert_eq!(untils.len(), 2);
    assert_eq!(untils[0].u64_field("iteration"), 1);
    assert_eq!(untils[0].u64_field("max"), 2);
    assert_eq!(untils[1].u64_field("iteration"), 2);
    assert_eq!(untils[1].u64_field("max"), 2);
    let logs_events = events_of(&events, "log");
    let messages: Vec<&str> = logs_events
        .iter()
        .map(|event| event.str_field("message"))
        .collect();
    assert_eq!(messages.iter().filter(|msg| **msg == "tick").count(), 2);
    assert_eq!(messages.iter().filter(|msg| **msg == "loop").count(), 2);
    assert_eq!(messages.iter().filter(|msg| **msg == "limit").count(), 1);
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_parallel_events_are_valid() {
    let temp = TempDir::new("jsonl-parallel");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent a)
            (agent b)
            (parallel (run a "x") (run b "y"))
        "#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("sleep 0.03")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let starts = events_of(&events, "step_start");
    let ends = events_of(&events, "step_end");
    assert_eq!(starts.len(), 2, "stdout: {stdout}");
    assert_eq!(ends.len(), 2, "stdout: {stdout}");
    let mut pairs: Vec<(u64, String)> = starts
        .iter()
        .map(|event| {
            (
                event.u64_field("step"),
                event.str_field("agent").to_string(),
            )
        })
        .collect();
    pairs.sort();
    let mut steps: Vec<u64> = pairs.iter().map(|(step, _)| *step).collect();
    let mut agents: Vec<&str> = pairs.iter().map(|(_, agent)| agent.as_str()).collect();
    steps.sort();
    agents.sort();
    assert_eq!(steps, vec![1, 2]);
    assert_eq!(agents, vec!["a", "b"]);
    for (step, agent) in &pairs {
        let end = ends
            .iter()
            .find(|event| event.u64_field("step") == *step && event.str_field("agent") == agent)
            .unwrap_or_else(|| panic!("missing step_end for {step} {agent}: {stdout}"));
        assert!(end.bool_field("ok"));
    }
    let done = events.last().unwrap();
    assert_eq!(done.kind(), "done");
    assert_eq!(done.str_field("status"), "ok");
    assert_eq!(done.u64_field("steps"), 2);
    assert_eq!(done.u64_field("ok"), 2);
    assert_eq!(done.u64_field("failed"), 0);
    let run_id = events[0].str_field("run_id");
    for event in &events {
        assert_eq!(event.str_field("run_id"), run_id, "event: {event:?}");
    }
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_dry_run_emits_structured_events() {
    let temp = TempDir::new("jsonl-dry-run");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(temp.path.join("in.md"), "input\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (agent minimal)
            (agent full
              :system-prompt "sys prompt"
              :restrictions "Do not edit {{file}}."
              :tools ()
              :exclude-tools ("bash")
              :mcp ()
              :skills ()
              :pi-flags ("--offline"))
            (run minimal "line one
line two")
            (log "dry log")
            (run full "full prompt
second line"
              :reads ("in.md")
              :writes ("out.md"))
        "#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("[dry-run]"), "{stdout}");
    assert!(!stdout.contains("[dfl]"), "{stdout}");
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec!["dry_run", "log", "dry_run"],
        "stdout: {stdout}"
    );
    for kind in ["run_start", "step_start", "step_end", "stats", "done"] {
        assert!(events_of(&events, kind).is_empty(), "unexpected {kind}");
    }
    let workspace = fs::canonicalize(&temp.path).unwrap().display().to_string();
    let minimal = &events[0];
    assert_eq!(minimal.u64_field("step"), 1);
    assert_eq!(minimal.str_field("agent"), "minimal");
    assert_eq!(minimal.str_field("workspace"), workspace);
    let argv = minimal.str_array_field("argv");
    assert_eq!(argv.first().copied(), Some("pi"));
    assert!(argv.contains(&"--mode"));
    assert!(argv.contains(&"--no-session"));
    assert!(minimal.str_array_field("reads").is_empty());
    assert!(minimal.str_array_field("writes").is_empty());
    assert!(minimal.null_field("system_prompt"));
    assert!(minimal.null_field("instructions"));
    assert!(minimal.null_field("model"));
    assert!(minimal.null_field("thinking"));
    assert!(minimal.null_field("tools"));
    assert!(minimal.str_array_field("exclude_tools").is_empty());
    assert!(minimal.null_field("mcp"));
    assert!(minimal.null_field("skills"));
    assert!(minimal.str_array_field("pi_flags").is_empty());
    assert_eq!(minimal.str_field("prompt"), "line one\nline two");

    let log_event = &events[1];
    assert_eq!(log_event.str_field("message"), "dry log");
    assert!(!log_event.str_field("run_id").is_empty());

    let full = &events[2];
    assert_eq!(full.u64_field("step"), 2);
    assert_eq!(full.str_field("agent"), "full");
    let argv = full.str_array_field("argv");
    assert!(argv.contains(&"--offline"), "argv: {argv:?}");
    assert_eq!(full.str_array_field("reads"), vec!["in.md"]);
    assert_eq!(full.str_array_field("writes"), vec!["out.md"]);
    assert_eq!(full.str_field("system_prompt"), "sys prompt");
    assert_eq!(
        full.str_field("instructions"),
        "Restrictions:\nDo not edit {{file}}."
    );
    assert!(full.null_field("model"));
    assert!(full.null_field("thinking"));
    assert!(full.str_array_field("tools").is_empty());
    assert_eq!(full.str_array_field("exclude_tools"), vec!["bash"]);
    assert!(full.str_array_field("mcp").is_empty());
    assert!(full.str_array_field("skills").is_empty());
    assert_eq!(full.str_array_field("pi_flags"), vec!["--offline"]);
    assert_eq!(full.str_field("prompt"), "full prompt\nsecond line");

    let text_default = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    let text_explicit = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .arg("--output")
        .arg("text")
        .output()
        .unwrap();
    assert!(text_default.status.success());
    assert!(text_explicit.status.success());
    assert_eq!(text_default.stdout, text_explicit.stdout);
    let text = String::from_utf8_lossy(&text_default.stdout);
    assert!(text.contains("> dry-run  step 1  minimal  "), "{text}");
    assert!(text.contains("* dry log"), "{text}");
    assert!(text.contains("prompt: line one"), "{text}");
    assert!(text.contains("prompt: full prompt"), "{text}");
    assert!(text.contains("--system-prompt <elided>"), "{text}");
    assert!(!text.contains("second line"), "{text}");

    let text_verbose_output = cli_run(&program, &temp.path, None, &config)
        .arg("--dry-run")
        .arg("--verbose")
        .output()
        .unwrap();
    assert!(
        text_verbose_output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&text_verbose_output.stderr)
    );
    let verbose = String::from_utf8_lossy(&text_verbose_output.stdout);
    assert!(
        verbose.contains("  prompt:\n    line one\n    line two"),
        "{verbose}"
    );
    assert!(
        verbose.contains("  prompt:\n    full prompt\n    second line"),
        "{verbose}"
    );
    assert!(
        verbose.contains("--system-prompt \"sys prompt\""),
        "{verbose}"
    );
    assert!(
        verbose.contains(r#"--append-system-prompt "Restrictions:\nDo not edit {{file}}.""#),
        "{verbose}"
    );
    assert!(!verbose.contains("<elided>"), "{verbose}");
}

#[cfg(unix)]
#[test]
fn cli_output_jsonl_streams_events_before_completion() {
    let temp = TempDir::new("jsonl-stream");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(agent a)\n(run a \"x\")\n").unwrap();
    let session = r#"{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}"#;
    let tool = r#"{"type":"tool_execution_end","toolName":"read","isError":false}"#;
    let message = r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}"#;
    let settled = r#"{"type":"agent_settled","aborted":false}"#;
    let release = temp.path.join("release");
    let stub = temp.path.join("fake-pi");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{session}'\n\
         printf '%s\\n' '{tool}'\n\
         while [ ! -f '{release}' ]; do sleep 0.05; done\n\
         printf '%s\\n' '{message}'\n\
         printf '%s\\n' '{settled}'\n",
        release = release.display()
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let mut child = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .arg("--output")
        .arg("jsonl")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let line = line.unwrap();
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut lines = Vec::new();
    let mut saw_tool_before_exit = false;
    loop {
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(line) => {
                let event = TestJson::parse(&line);
                if event.kind() == "tool" && event.str_field("tool") == "read" {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "JSONL tool event appeared only after pi exited"
                    );
                    fs::write(&release, "go").unwrap();
                    saw_tool_before_exit = true;
                }
                lines.push(line);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for dfl output"),
        }
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "stderr: {stderr}");
    assert!(saw_tool_before_exit);
    let combined = lines.join("\n");
    let events = parse_jsonl_stdout(&combined);
    assert_eq!(events_of(&events, "tool").len(), 1);
    assert_eq!(events_of(&events, "tool")[0].str_field("agent"), "a");
    assert_eq!(events.last().unwrap().kind(), "done");
    assert_eq!(events.last().unwrap().str_field("status"), "ok");
}

#[test]
fn cli_view_shows_all_paths_without_execution_or_configuration() {
    let t = TempDir::new("view-flow");
    fs::create_dir(t.path.join("sub")).unwrap();
    fs::write(
        t.path.join("sub/child.dfl"),
        r#"(dfl 1) (return "child result")"#,
    )
    .unwrap();
    fs::write(
        t.path.join("main.dfl"),
        r#"(dfl 1 :workspace "sub")
        (agent a :model ("smart" "high") :tools () :mcp ("docs"))
        (parallel (run draft a "Write {{prompt}}" :reads ("missing") :writes ((artifact "plan")))
                  (shell build "touch launched" :timeout "4s" :on-fail (log "fallback")))
        (until (exists? "done") :max 2 :on-limit (fail "timeout") (log "body"))
        (if (equal? (output "draft") "ok") (run-file "child.dfl") (return "other"))
        (run-file "generated.dfl")"#,
    )
    .unwrap();
    for mode in [None, Some("tree"), Some("graph")] {
        let graph = mode == Some("graph");
        let mut cmd = suite_cli(&t);
        cmd.args(["view", "main.dfl"])
            .env("DFL_CONFIG", "missing.dfl");
        if let Some(mode) = mode {
            cmd.args(["--output", mode]);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let s = String::from_utf8(out.stdout).unwrap();
        for part in [
            "parallel",
            "run draft · a",
            "model: smart high",
            "{{prompt}}",
            "reads: missing",
            "artifact",
            "shell build",
            "touch launched",
            "timeout: 4s",
            "on-fail",
            "fallback",
            "max 2",
            "on-limit",
            "exists?",
            "then",
            "else",
            "child result",
            "other",
            "not expanded",
        ] {
            assert!(s.contains(part), "missing {part}: {s}");
        }
        assert!(!s.contains('\x1b'));
        assert!(!s.contains("[-]") && !s.contains("[+]"));
        assert_eq!(s.contains('╭'), graph);
        assert_eq!(s.contains("├─"), !graph);
        if graph {
            assert!(s.contains('▼') && s.contains('▲') && s.contains('┴') && s.contains('┬'));
            assert!(s.find("body").unwrap() < s.find("exists?").unwrap());
        }
        assert!(!t.path.join("sub/launched").exists());
        assert!(!t.path.join("sub/.dfl").exists());
    }
}

#[test]
fn cli_view_json_exports_structured_sources_and_no_runtime_values() {
    let t = TempDir::new("view-json");
    fs::write(
        t.path.join("rules.md"),
        "First line\nSecond line: \"quoted\".",
    )
    .unwrap();
    fs::write(
        t.path.join("lib.dfl"),
        r#"(dfl 1 :type library)
(agent writer :instructions #"rules.md" :tools () :model ("smart" "high"))
(spec report :format markdown :title "Report" :sections ((section "Results" :min-items 1)))"#,
    )
    .unwrap();
    fs::write(t.path.join("main.dfl"),r#"(dfl 1 :params ((topic :default "α")))
(include (team #"lib.dfl"))
(agent local)
(run draft team.writer "Line one\n{{topic}}" :reads ((optional "missing")) :writes ((artifact "report" :spec team.report)) :retries 1)
(validate team.report (artifact "report") :on-fail (fail "bad report"))
(if (equal? (output "draft") (param "topic")) (shell "touch launched" :env (("X" "{{topic}}"))) (return "other"))
(run-file "missing.dfl")
(run-file "main.dfl")"#).unwrap();
    let out = suite_cli(&t)
        .args(["view", "main.dfl", "--output", "json"])
        .env("DFL_CONFIG", "missing")
        .env("X", "private-value")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(
        !text.contains("private-value")
            && !text.contains('\x1b')
            && !t.path.join("launched").exists()
            && !t.path.join(".dfl").exists()
    );
    let doc = TestJson::parse(&text);
    let schema = TestJson::parse(include_str!("../schemas/view-v1.schema.json"));
    let workflow = schema.get("$defs").unwrap().get("workflow").unwrap();
    for key in workflow.str_array_field("required") {
        assert!(
            doc.get(key).is_some(),
            "missing required export field {key}"
        );
    }
    let properties = workflow.get("properties").unwrap();
    for key in ["schema_version", "dfl_version"] {
        assert_eq!(
            doc.u64_field(key),
            properties.get(key).unwrap().u64_field("const")
        );
    }
    assert_eq!(doc.u64_field("schema_version"), 1);
    assert_eq!(doc.u64_field("dfl_version"), 1);
    let schema_text = include_str!("../schemas/view-v1.schema.json");
    assert!(schema_text.contains("\"const\": \"shell\""));
    assert!(schema_text.contains("\"const\": \"run-script\""));
    assert!(!schema_text.contains("\"const\": \"bash\""));
    assert_eq!(doc.array_field("params")[0].str_field("default"), "α");
    let agents = doc.array_field("agents");
    let writer = agents
        .iter()
        .find(|a| a.str_field("name") == "team.writer")
        .unwrap();
    assert_eq!(
        writer.str_field("instructions"),
        "First line\nSecond line: \"quoted\"."
    );
    assert_eq!(writer.get("model").unwrap().str_field("profile"), "smart");
    assert!(writer.array_field("tools").is_empty() && agents.iter().any(|a| a.null_field("tools")));
    for decl in [writer, &doc.array_field("specs")[0]] {
        assert!(decl
            .get("source")
            .unwrap()
            .str_field("file")
            .ends_with("/lib.dfl"));
    }
    let steps = doc.array_field("steps");
    let location = steps[0].get("source").unwrap();
    assert_eq!(location.str_field("file"), doc.str_field("file"));
    assert_eq!(
        (location.u64_field("line"), location.u64_field("column")),
        (4, 1)
    );
    assert_eq!(steps[0].str_field("prompt"), "Line one\n{{topic}}");
    assert!(steps[0].array_field("reads")[0].bool_field("optional"));
    assert_eq!(
        steps[0].array_field("writes")[0].str_field("spec"),
        "team.report"
    );
    assert_eq!(steps[1].get("on_fail").unwrap().str_field("type"), "fail");
    let args = steps[2].get("condition").unwrap().array_field("args");
    assert_eq!(args[0].str_field("name"), "draft");
    assert_eq!(args[1].str_field("type"), "param");
    assert_eq!(
        steps[2].get("then").unwrap().array_field("env")[0].str_field("value"),
        "{{topic}}"
    );
    for call in &steps[3..] {
        assert!(call.null_field("workflow") && !call.str_field("diagnostic").is_empty());
    }
}

#[cfg(unix)]
#[test]
fn cli_view_keeps_resource_child_errors_local_to_the_call() {
    let t = TempDir::new("view-resource-errors");
    let src = t.path.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(t.path.join("outside.dfl"), r#"(dfl 1) (log "private")"#).unwrap();
    fs::write(src.join("bad.dfl"), r#"(dfl 1) (run unknown "task")"#).unwrap();
    fs::write(
        src.join("sub/child.dfl"),
        r#"(dfl 1) (run-file #"../main.dfl") (log "child tail")"#,
    )
    .unwrap();
    fs::write(
        src.join("main.dfl"),
        r#"(dfl 1)
        (run-file #"bad.dfl")
        (run-file #"missing.dfl")
        (run-file #"../outside.dfl")
        (run-file #"sub/child.dfl")
        (log "root tail")"#,
    )
    .unwrap();

    let view = |mode: &str| {
        let out = suite_cli(&t)
            .args(["view", "src/main.dfl", "--output", mode])
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let tree = view("tree");
    let mut diagnostics = tree.lines().filter(|line| line.contains("not expanded"));
    assert!(
        tree.contains("child tail") && tree.contains("root tail"),
        "{tree}"
    );
    let doc = TestJson::parse(&view("json"));
    let steps = doc.array_field("steps");
    assert_eq!(steps[4].str_field("message"), "root tail");
    assert!(steps[3].null_field("diagnostic"));
    let child = steps[3].get("workflow").unwrap().array_field("steps");
    assert_eq!(child[1].str_field("message"), "child tail");
    for (call, target, reason) in [
        (&steps[0], "bad.dfl", "not declared"),
        (&steps[1], "missing.dfl", "missing.dfl"),
        (&steps[2], "../outside.dfl", "outside the source root"),
        (&child[0], "../main.dfl", "recursive"),
    ] {
        assert_eq!(call.str_field("target"), target);
        assert!(call.null_field("workflow"), "{call:?}");
        assert!(call.str_field("diagnostic").contains(reason), "{call:?}");
        assert!(diagnostics.next().unwrap().contains(reason), "{tree}");
    }
    assert!(diagnostics.next().is_none(), "{tree}");

    let check = suite_cli(&t)
        .args(["check", "src/main.dfl"])
        .output()
        .unwrap();
    assert!(
        !check.status.success() && String::from_utf8_lossy(&check.stderr).contains("not declared"),
        "{check:?}"
    );
    let root = suite_cli(&t)
        .args(["view", "src/bad.dfl", "--output", "json"])
        .output()
        .unwrap();
    assert!(
        !root.status.success() && root.stdout.is_empty() && !root.stderr.is_empty(),
        "{root:?}"
    );
}

#[cfg(unix)]
#[test]
fn cli_view_preserves_parallel_context_only_for_the_affected_resource_call() {
    let t = TempDir::new("view-resource-parallel");
    fs::write(
        t.path.join("gate.dfl"),
        r#"(dfl 1) (gate review "Inspect")"#,
    )
    .unwrap();
    fs::write(
        t.path.join("main.dfl"),
        r#"(dfl 1)
        (parallel (run-file #"gate.dfl" :on-fail (log "fallback")))
        (run-file #"gate.dfl")"#,
    )
    .unwrap();
    let view = |mode: &str| {
        let out = suite_cli(&t)
            .args(["view", "main.dfl", "--output", mode])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let tree = view("tree");
    assert!(
        tree.contains("gate is not allowed inside parallel"),
        "{tree}"
    );
    assert!(
        tree.contains("fallback") && tree.contains("gate review"),
        "{tree}"
    );
    let doc = TestJson::parse(&view("json"));
    let steps = doc.array_field("steps");
    let call = &steps[0].array_field("steps")[0];
    assert!(call.null_field("workflow"));
    assert!(call
        .str_field("diagnostic")
        .contains("gate is not allowed inside parallel"));
    assert_eq!(
        call.get("on_fail").unwrap().str_field("message"),
        "fallback"
    );
    assert!(steps[1].null_field("diagnostic"));
    assert_eq!(
        steps[1].get("workflow").unwrap().array_field("steps")[0].str_field("type"),
        "gate"
    );
}

#[cfg(unix)]
#[test]
fn cli_view_inherits_isolation_only_along_the_current_call_chain() {
    let t = TempDir::new("view-isolation");
    for (file, source) in [
        (
            "main.dfl",
            r#"(dfl 1) (run-file #"isolated.dfl") (run-file "direct.dfl")"#,
        ),
        (
            "isolated.dfl",
            r#"(dfl 1 :isolate #t) (run-file #"middle.dfl")"#,
        ),
        (
            "direct.dfl",
            r#"(dfl 1 :isolate #f) (run-file "middle.dfl")"#,
        ),
        (
            "middle.dfl",
            r#"(dfl 1) (run-file #"off.dfl") (run-file "on.dfl")"#,
        ),
        ("off.dfl", r#"(dfl 1 :isolate #f) (log "direct body")"#),
        ("on.dfl", r#"(dfl 1 :isolate #t) (log "isolated body")"#),
    ] {
        fs::write(t.path.join(file), source).unwrap();
    }
    let view = |mode: &str| {
        let out = suite_cli(&t)
            .args(["view", "main.dfl", "--output", mode])
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for mode in ["tree", "graph"] {
        let text = view(mode);
        assert_eq!(text.matches("not expanded").count(), 2, "{text}");
        assert_eq!(text.matches("conflicts").count(), 2, "{text}");
        let (isolated, direct) = text.split_once("direct.dfl").unwrap();
        assert!(
            isolated.contains("isolated body") && !isolated.contains("direct body"),
            "{text}"
        );
        assert!(
            direct.contains("direct body") && !direct.contains("isolated body"),
            "{text}"
        );
    }

    fn expanded_steps(call: &TestJson) -> &[TestJson] {
        assert!(call.null_field("diagnostic"), "{call:?}");
        call.get("workflow").unwrap().array_field("steps")
    }
    let doc = TestJson::parse(&view("json"));
    let branches = doc.array_field("steps");
    for (branch, rejected, reason, body) in [
        (
            &branches[0],
            0,
            ":isolate #f conflicts with caller's :isolate #t",
            "isolated body",
        ),
        (
            &branches[1],
            1,
            ":isolate #t conflicts with caller's :isolate #f",
            "direct body",
        ),
    ] {
        let calls = expanded_steps(&expanded_steps(branch)[0]);
        let conflict = &calls[rejected];
        assert!(conflict.null_field("workflow"), "{conflict:?}");
        assert!(
            conflict.str_field("diagnostic").contains(reason),
            "{conflict:?}"
        );
        assert_eq!(
            expanded_steps(&calls[1 - rejected])[0].str_field("message"),
            body
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_view_limits_resource_expansion_at_the_offending_call() {
    let t = TempDir::new("view-resource-depth");
    let limit = dfl::interp::MAX_RUN_FILE_DEPTH;
    for depth in 0..=limit {
        fs::write(
            t.path.join(format!("{depth}.dfl")),
            format!(r#"(dfl 1) (run-file #"{}.dfl")"#, depth + 1),
        )
        .unwrap();
    }
    fs::write(
        t.path.join(format!("{}.dfl", limit + 1)),
        "(dfl 1) (return)",
    )
    .unwrap();
    let out = suite_cli(&t)
        .args(["view", "0.dfl", "--output", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let doc = TestJson::parse(&String::from_utf8(out.stdout).unwrap());
    let mut call = &doc.array_field("steps")[0];
    for _ in 0..limit {
        assert!(call.null_field("diagnostic"), "{call:?}");
        call = &call.get("workflow").unwrap().array_field("steps")[0];
    }
    assert!(
        call.null_field("workflow") && !call.str_field("diagnostic").is_empty(),
        "{call:?}"
    );
}

#[test]
fn view_json_reference_lists_gate_fields() {
    let row = include_str!("../docs/runtime.md")
        .lines()
        .find(|line| line.starts_with("| `gate` |"))
        .expect("missing gate in the view JSON step table");
    for key in [
        "name",
        "instructions",
        "reads",
        "writes",
        "on_revise",
        "on_reject",
    ] {
        assert!(row.contains(&format!("`{key}`")), "missing {key} in {row}");
    }
}

#[cfg(unix)]
#[test]
fn cli_view_gate_exports_match_v1_schema() {
    // Only the schema keywords reached by these fixtures. DFL document contracts
    // do not support the preview schema's recursive references or alternatives.
    fn accepts(defs: &TestJson, schema: &TestJson, value: &TestJson) -> bool {
        use TestJson::*;
        let Object(rules) = schema else {
            panic!("expected a schema object: {schema:?}");
        };
        let check = |rule: &TestJson| accepts(defs, rule, value);
        rules.iter().all(|(key, rule)| match key.as_str() {
            "$schema" | "$defs" | "title" | "description" => true,
            "$ref" => {
                let name = rule.as_str().unwrap().strip_prefix("#/$defs/").unwrap();
                check(defs.get(name).unwrap())
            }
            "oneOf" => rule.as_array().unwrap().iter().filter(|s| check(s)).count() == 1,
            "anyOf" => rule.as_array().unwrap().iter().any(check),
            "const" => value == rule,
            "enum" => rule.as_array().unwrap().contains(value),
            "type" => {
                let kind = match value {
                    Null => "null",
                    Bool(_) => "boolean",
                    Number(n) if n.fract() == 0.0 => "integer",
                    Number(_) => "number",
                    String(_) => "string",
                    Array(_) => "array",
                    Object(_) => "object",
                };
                rule.as_str() == Some(kind)
                    || rule
                        .as_array()
                        .is_some_and(|types| types.iter().any(|t| t.as_str() == Some(kind)))
            }
            "required" => schema
                .str_array_field(key)
                .into_iter()
                .all(|k| value.get(k).is_some()),
            "properties" => {
                let Object(fields) = rule else {
                    panic!("invalid properties")
                };
                fields
                    .iter()
                    .all(|(k, s)| value.get(k).map_or(true, |v| accepts(defs, s, v)))
            }
            "items" => value.as_array().map_or(true, |items| {
                items.iter().all(|item| accepts(defs, rule, item))
            }),
            "minimum" => value.as_f64().map_or(true, |n| n >= rule.as_f64().unwrap()),
            "minLength" => value.as_str().map_or(true, |s| {
                s.chars().count() >= schema.u64_field(key) as usize
            }),
            _ => panic!("unexpected preview schema keyword: {key}"),
        })
    }

    let t = TempDir::new("view-gate-schema");
    let export = |path: &Path| {
        let out = suite_cli(&t)
            .arg("view")
            .arg(path)
            .args(["--output", "json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        TestJson::parse(std::str::from_utf8(&out.stdout).unwrap())
    };
    let demo =
        export(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/learn/gates/revision.dfl"));
    let file = t.path.join("gates.dfl");
    fs::write(
        &file,
        r#"(dfl 1)
(gate review "Inspect" :reads ("draft.md") :writes ((artifact "report.md"))
  :on-revise (log "revise") :on-reject (fail "rejected"))
(gate final "Confirm")"#,
    )
    .unwrap();
    let doc = export(&file);
    let schema = TestJson::parse(include_str!("../schemas/view-v1.schema.json"));
    let defs = schema.get("$defs").unwrap();
    for workflow in [&demo, &doc] {
        assert_eq!(workflow.u64_field("schema_version"), 1);
        assert!(workflow
            .array_field("steps")
            .iter()
            .any(|s| s.kind() == "gate"));
        assert!(
            accepts(defs, &schema, workflow),
            "invalid v1 export: {workflow:?}"
        );
    }
    let steps = doc.array_field("steps");
    let gate = &steps[0];
    assert_eq!(gate.str_field("name"), "review");
    assert_eq!(gate.str_field("instructions"), "Inspect");
    assert_eq!(gate.array_field("reads")[0].str_field("path"), "draft.md");
    assert_eq!(gate.array_field("writes")[0].str_field("path"), "report.md");
    for (key, kind) in [("on_revise", "log"), ("on_reject", "fail")] {
        assert_eq!(gate.get(key).unwrap().kind(), kind);
        assert!(steps[1].null_field(key));
    }

    let step = defs.get("step").unwrap();
    assert!(accepts(defs, step, gate));
    for key in [
        "type",
        "name",
        "instructions",
        "reads",
        "writes",
        "on_revise",
        "on_reject",
    ] {
        let TestJson::Object(mut missing) = gate.clone() else {
            unreachable!()
        };
        missing.retain(|(k, _)| k != key);
        let bad_values: &[&str] = match key {
            "on_revise" | "on_reject" => &["false", "{}"],
            "reads" | "writes" => &["null", "[null]"],
            _ => &["null"],
        };
        for bad in bad_values {
            let mut fields = missing.clone();
            fields.push((key.into(), TestJson::parse(bad)));
            assert!(
                !accepts(defs, step, &TestJson::Object(fields)),
                "accepted {key}: {bad}"
            );
        }
        assert!(
            !accepts(defs, step, &TestJson::Object(missing)),
            "accepted missing {key}"
        );
    }
}

#[test]
fn cli_view_step_ids_match_jsonl_across_iterations_and_children() {
    let t = TempDir::new("view-ids");
    fs::create_dir(t.path.join("sub")).unwrap();
    fs::write(
        t.path.join("sub/child.dfl"),
        r#"(dfl 1) (parallel (shell "true") (log "note"))"#,
    )
    .unwrap();
    fs::write(
        t.path.join("main.dfl"),
        r#"(dfl 1) (until #f :max 2 :on-limit (log "end") (run-file "sub/child.dfl"))"#,
    )
    .unwrap();
    let preview = suite_cli(&t)
        .args(["view", "--output", "json", "main.dfl"])
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    let doc = TestJson::parse(&String::from_utf8(preview.stdout).unwrap());
    let call = &doc.array_field("steps")[0].array_field("steps")[0];
    let child = call.get("workflow").unwrap();
    let id = child.array_field("steps")[0].array_field("steps")[0].str_field("step_id");
    assert_eq!(id, "root/stmt:0/stmt:0/child/stmt:0/branch:0");
    let out = suite_cli(&t)
        .args(["run", "main.dfl", "--output", "jsonl"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let events = parse_jsonl_stdout(&String::from_utf8(out.stdout).unwrap());
    let steps: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.str_field("type"), "bash_start" | "bash_end"))
        .collect();
    assert_eq!(steps.len(), 4);
    assert!(steps.iter().all(|e| e.str_field("step_id") == id));
    assert_ne!(steps[0].u64_field("step"), steps[2].u64_field("step"));
}

#[test]
fn cli_view_json_rejects_invalid_modes_and_never_prompts() {
    let t = TempDir::new("view-mode");
    fs::write(
        t.path.join("bad.dfl"),
        "(dfl 1) (include #\"\x1b[31m.dfl\") (log \"x\")",
    )
    .unwrap();
    fs::write(t.path.join("ok.dfl"), "(dfl 1) (log \"ok\")").unwrap();
    for args in [
        &["--output", "json"][..],
        &["--output", "tree"],
        &["--output", "graph"],
        &["ok.dfl", "--graph"],
        &["ok.dfl", "--output", "text"],
        &["ok.dfl", "--output", "jsonl"],
        &["ok.dfl", "--output"],
        &["ok.dfl", "--output", "tree", "--output", "json"],
        &["bad.dfl", "--output", "json"],
    ] {
        let out = suite_cli(&t).arg("view").args(args).output().unwrap();
        assert!(
            !out.status.success()
                && out.stdout.is_empty()
                && !out.stderr.is_empty()
                && !out.stderr.contains(&27),
            "{args:?}: {out:?}"
        );
    }
}

#[test]
fn cli_view_rejects_bad_input_and_bounds_child_expansion() {
    let t = TempDir::new("view-input");
    fs::write(t.path.join("lib.dfl"), "(dfl 1 :type library) (agent a)").unwrap();
    fs::write(t.path.join("bad.dfl"), "(dfl 1) (run unknown \"task\")").unwrap();
    for args in [
        &["view"][..],
        &["view", "lib.dfl"],
        &["view", "bad.dfl"],
        &["view", "--dry-run"],
        &["view", "a", "b"],
    ] {
        let out = suite_cli(&t).args(args).output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    }
    fs::write(
        t.path.join("self.dfl"),
        "(dfl 1) (log \"\x1b[31mred\") (run-file \"self.dfl\")",
    )
    .unwrap();
    let out = suite_cli(&t).args(["view", "self.dfl"]).output().unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success() && s.contains("recursive") && !s.contains('\x1b'),
        "{s}"
    );
}

#[test]
fn cli_help_lists_commands_and_supports_each_topic_without_config() {
    let temp = TempDir::new("cli-help");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dfl"))
            .args(args)
            .env("DFL_CONFIG", temp.path.join("missing.dfl"))
            .output()
            .unwrap()
    };
    let help = |args: &[&str]| {
        let result = run(args);
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{args:?}: {result:?}"
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let overview = help(&[]);
    assert!(overview.starts_with(concat!(
        "DFL ",
        env!("CARGO_PKG_VERSION"),
        " — Dark Factory Language\n"
    )));
    for flag in ["help", "-h", "--help"] {
        assert_eq!(overview, help(&[flag]));
    }
    for command in [
        "run", "exec", "resume", "test", "fmt", "info", "view", "check", "doctor", "version",
        "help",
    ] {
        assert!(overview
            .lines()
            .any(|line| line.starts_with(&format!("  {command} "))));
        let page = help(&["help", command]);
        assert!(page.starts_with(&format!("Usage: dfl {command}")));
        assert_eq!(page, help(&[command, "--help"]));
        assert_eq!(page, help(&[command, "-h"]));
    }
    let view = help(&["help", "view"]);
    assert!(view.contains("--output tree|graph|json") && !view.contains("--graph"));
    assert_eq!(help(&["run", "--dry-run", "-h"]), help(&["help", "run"]));
    for args in [
        &["help", "unknown"][..],
        &["help", "run", "extra"],
        &["run", "--prompt", "--help"],
    ] {
        let result = run(args);
        assert_eq!(result.status.code(), Some(1), "{args:?}");
        assert!(result.stdout.is_empty() && !result.stderr.is_empty());
    }
}

#[test]
fn cli_run_without_file_requires_tty_and_keeps_usage() {
    let temp = TempDir::new("run-without-file");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let input = temp.path.join("stdin.txt");
    fs::write(&input, "1\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("run")
        .arg("--config")
        .arg(&config)
        .arg("--workspace")
        .arg(&temp.path)
        .arg("--output")
        .arg("jsonl")
        .stdin(Stdio::from(fs::File::open(&input).unwrap()))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).is_empty(),
        "stdout must stay empty: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("interactive workflow selection requires stdin and stderr to be terminals"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("dfl run <file.dfl>"), "stderr: {stderr}");

    for command in ["check", "info"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
            .arg(command)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("DFL file (.dfl) was not specified"),
            "{command} stderr: {stderr}"
        );
    }

    let help = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .args(["help", "run"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("dfl run"));
    assert!(stdout.contains("dfl run [<file.dfl>]"), "stdout: {stdout}");
    assert!(stdout.contains(".dfl/workflows"), "stdout: {stdout}");
    assert!(stdout.contains("~/.dfl/workflows"), "stdout: {stdout}");
    assert!(stdout.contains("{{name}}"), "stdout: {stdout}");
    assert!(
        stdout.contains("run-file parameter values"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("NNN-agent.jsonl"), "stdout: {stdout}");
}

struct TextOutputRunner {
    prompts: Mutex<Vec<(String, String)>>,
}

impl TextOutputRunner {
    fn new() -> Self {
        Self {
            prompts: Mutex::new(Vec::new()),
        }
    }
}

impl AgentRunner for TextOutputRunner {
    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        self.prompts
            .lock()
            .unwrap()
            .push((agent.name.clone(), agent.prompt.clone()));
        let output = match agent.name.as_str() {
            "writer" => "hello output",
            "reviewer" => "STATUS: approved\nlooks good",
            "fixer" => "fixed",
            "reporter" => "report",
            "a" => "parent output",
            "b" => "child output",
            other => panic!("unexpected agent: {other}"),
        };
        Ok(Some(output.to_string()))
    }
}

#[test]
fn agent_outputs_pass_between_agents_without_files() {
    let temp = TempDir::new("agent-output-transfer");
    let source = r#"
        (dfl 1)
        (agent writer
          :tools ())
        (agent reviewer
          :tools ())
        (agent fixer
          :tools ())
        (agent reporter
          :tools ())
        (run writer "write {{output?:fixer}}")
        (run reviewer "review:\n{{output:writer}}\nprev:\n{{output?:fixer}}")
        (run fixer "fix:\n{{output:reviewer}}")
        (run reporter "report:\n{{output:writer}}\n---\n{{output:reviewer}}\n---\n{{output:fixer}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    let prompts = runner.prompts.lock().unwrap();
    assert_eq!(prompts[0].0, "writer");
    assert_eq!(prompts[0].1, "write ");
    assert_eq!(prompts[1].0, "reviewer");
    assert_eq!(prompts[1].1, "review:\nhello output\nprev:\n");
    assert_eq!(prompts[2].0, "fixer");
    assert_eq!(prompts[2].1, "fix:\nSTATUS: approved\nlooks good");
    assert_eq!(prompts[3].0, "reporter");
    assert_eq!(
        prompts[3].1,
        "report:\nhello output\n---\nSTATUS: approved\nlooks good\n---\nfixed"
    );
}

struct LoopOutputRunner {
    prompts: Mutex<Vec<(String, String)>>,
    reviewer_calls: AtomicUsize,
    approve_on: usize,
}

impl AgentRunner for LoopOutputRunner {
    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        self.prompts
            .lock()
            .unwrap()
            .push((agent.name.clone(), agent.prompt.clone()));
        let output = match agent.name.as_str() {
            "reviewer" => {
                let calls = self.reviewer_calls.fetch_add(1, Ordering::SeqCst) + 1;
                if calls >= self.approve_on {
                    "STATUS: approved\ndone"
                } else {
                    "STATUS: changes-requested\nfix it"
                }
            }
            "fixer" => "fixed it",
            other => panic!("unexpected agent: {other}"),
        };
        Ok(Some(output.to_string()))
    }
}

#[test]
fn agent_output_condition_drives_until_loop() {
    let temp = TempDir::new("agent-output-loop");
    let source = r#"
        (dfl 1)
        (agent reviewer
          :tools ())
        (agent fixer
          :tools ())
        (until (starts-with? (output "reviewer") "STATUS: approved")
          :max 3
          (run reviewer "review {{output?:fixer}}")
          (if (not (starts-with? (output "reviewer") "STATUS: approved"))
            (run fixer "fix {{output:reviewer}}")))
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = LoopOutputRunner {
        prompts: Mutex::new(Vec::new()),
        reviewer_calls: AtomicUsize::new(0),
        approve_on: 2,
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.reviewer_calls.load(Ordering::SeqCst), 2);
    let prompts = runner.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert_eq!(prompts[0], ("reviewer".into(), "review ".into()));
    assert_eq!(
        prompts[1],
        (
            "fixer".into(),
            "fix STATUS: changes-requested\nfix it".into()
        )
    );
    assert_eq!(prompts[2], ("reviewer".into(), "review fixed it".into()));
}

struct SequenceOutputRunner {
    prompts: Mutex<Vec<String>>,
    a_calls: AtomicUsize,
    fail_second: bool,
}

impl SequenceOutputRunner {
    fn new(fail_second: bool) -> Self {
        Self {
            prompts: Mutex::new(Vec::new()),
            a_calls: AtomicUsize::new(0),
            fail_second,
        }
    }
}

impl AgentRunner for SequenceOutputRunner {
    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        match agent.name.as_str() {
            "a" => {
                let call = self.a_calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_second && call == 1 {
                    Err(dfl::Error::runtime("boom", None))
                } else if call == 0 {
                    Ok(Some("one".to_string()))
                } else {
                    Ok(Some("two".to_string()))
                }
            }
            "b" => {
                self.prompts.lock().unwrap().push(agent.prompt.clone());
                Ok(Some("b output".to_string()))
            }
            other => panic!("unexpected agent: {other}"),
        }
    }
}

#[test]
fn agent_output_overwrites_on_success_and_survives_failed_rerun() {
    let temp = TempDir::new("agent-output-overwrite");
    let overwrite_source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (run a "a")
        (run a "a")
        (run b "use {{output:a}}")
    "#;
    let program = dfl::check_source(overwrite_source).unwrap();
    let mut runner = SequenceOutputRunner::new(false);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["use two"]);

    let failure_source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (run a "a")
        (run a "a" :on-fail (log "caught"))
        (run b "use {{output:a}}")
    "#;
    let program = dfl::check_source(failure_source).unwrap();
    let mut runner = SequenceOutputRunner::new(true);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["use one"]);
}

#[test]
fn empty_agent_output_is_an_error_only_when_used() {
    let temp = TempDir::new("agent-output-empty");
    let unused_source = r#"
        (dfl 1)
        (agent a)
        (run a "x")
    "#;
    let program = dfl::check_source(unused_source).unwrap();
    let mut runner = RecordingRunner::new(None, false);
    run_program(&program, &temp.path, &mut runner).unwrap();

    let optional_source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (run a "x")
        (run b "before{{output?:a}}after")
    "#;
    let program = dfl::check_source(optional_source).unwrap();
    let mut runner = RecordingRunner::new(None, false);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec!["x".to_string(), "beforeafter".to_string()]
    );

    let required_source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (run a "x")
        (run b "use {{output:a}}")
    "#;
    let program = dfl::check_source(required_source).unwrap();
    let mut runner = RecordingRunner::new(None, false);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("no output yet"), "{}", err.message);

    let expression_source = r#"
        (dfl 1)
        (agent a)
        (run a "x")
        (if (starts-with? (output "a") "x") (log "yes"))
    "#;
    let program = dfl::check_source(expression_source).unwrap();
    let mut runner = RecordingRunner::new(None, false);
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("has not produced output"),
        "{}",
        err.message
    );
}

#[test]
fn run_file_receives_parent_output_as_parameter() {
    let temp = TempDir::new("agent-output-run-file");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent b)
            (run b "child: {{value}}")
        "#,
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (agent a)
        (run a "parent")
        (run-file "child.dfl" :value "{{output:a}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    let prompts = runner.prompts.lock().unwrap();
    assert_eq!(prompts[0], ("a".into(), "parent".into()));
    assert_eq!(prompts[1], ("b".into(), "child: parent output".into()));
}

#[cfg(unix)]
#[test]
fn pi_agent_output_is_captured_and_passed_to_next_prompt() {
    let temp = TempDir::new("pi-agent-output");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
(dfl 1)
(agent writer :tools ())
(agent critic :tools ())
(run writer "Writer task")
(run critic "Critic got:\n{{output:writer}}")
"#,
    )
    .unwrap();
    let prompt_log = temp.path.join("prompts.log");
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_PROMPT" >> '@LOG@'
case "$DFL_AGENT_NAME" in
writer)
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello"},{"type":"text","text":"world"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
;;
critic)
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"critique"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
;;
esac
"#
    .replace("@LOG@", &prompt_log.display().to_string());
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prompts = fs::read_to_string(&prompt_log).unwrap();
    assert!(prompts.contains("Writer task"), "prompts: {prompts}");
    assert!(
        prompts.contains("Critic got:\nhello\nworld"),
        "prompts: {prompts}"
    );
}

#[cfg(unix)]
#[test]
fn cli_output_reference_with_external_command_is_an_error() {
    let temp = TempDir::new("external-output");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
(dfl 1)
(agent a)
(agent b)
(run a "first")
(run b "second {{output:a}}")
"#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg("true")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no output yet"), "stderr: {stderr}");
}

#[cfg(unix)]
#[test]
fn cli_dry_run_renders_output_placeholders() {
    let temp = TempDir::new("dry-run-output");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
(dfl 1)
(agent writer)
(agent critic)
(run writer "Writer task")
(if (starts-with? (output "writer") "STATUS: approved") (log "yes"))
(run critic "Critic got {{output:writer}}\nmore")
"#,
    )
    .unwrap();
    let logs = temp.path.join("logs");
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("prompt: Critic got <output:writer>"),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn bash_captures_stdout_env_and_reuses_output_without_files() {
    let temp = TempDir::new("bash-basic");
    let program = dfl::check_source(
        r#"
        (dfl 1 :params ((who :default "world")))
        (shell greet "printf 'hello %s\n\n' \"$WHO\"; printf 'warn' >&2"
          :env (("WHO" "{{who}}")))
        (shell "printf '%s' \"$PREV\" > got.txt"
          :env (("PREV" "{{output:greet}}")))
        (shell "printf '%s' \"{{who}}\" > param.txt")
        (shell "printf '%s' \"$DFL_WORKSPACE\" > workspace.txt")
        (if (equal? (output "greet") "hello world")
          (shell "echo ok > ok.txt")
          (shell "echo bad > bad.txt"))
        "#,
    )
    .unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        fs::read_to_string(temp.path.join("got.txt")).unwrap(),
        "hello world"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("param.txt")).unwrap(),
        "world"
    );
    let workspace = fs::canonicalize(&temp.path).unwrap();
    assert_eq!(
        fs::read_to_string(temp.path.join("workspace.txt")).unwrap(),
        workspace.display().to_string()
    );
    assert!(temp.path.join("ok.txt").exists());
    assert!(!temp.path.join("bad.txt").exists());

    let run_dir = only_run_dir(&temp.path);
    let logs = run_dir.join("logs");
    assert_eq!(
        fs::read_to_string(logs.join("001-bash.stdout.log")).unwrap(),
        "hello world\n\n"
    );
    assert_eq!(
        fs::read_to_string(logs.join("001-bash.stderr.log")).unwrap(),
        "warn"
    );
    let run_log = fs::read_to_string(logs.join("run.jsonl")).unwrap();
    assert!(run_log.contains("\"kind\":\"bash\""), "{run_log}");
    assert!(run_log.contains("\"name\":\"greet\""), "{run_log}");
    assert!(run_log.contains("\"exit_code\":0"), "{run_log}");
    assert!(run_log.contains("\"WHO\":\"world\""), "{run_log}");
}

#[cfg(unix)]
#[test]
fn cli_named_commands_reject_replaced_stdout_logs_before_publishing_output() {
    let temp = TempDir::new("replaced-command-stdout");
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(root.join("replacement"), "foreign-stdout").unwrap();
    fs::write(
        root.join("swap.sh"),
        r#"set -e
mv "$DFL_STEP_LOG" original-script
ln -s "$PWD/replacement" "$DFL_STEP_LOG"
printf script"#,
    )
    .unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(shell first """
  set -e
  mv "$DFL_STEP_LOG" original-shell
  cp replacement "$DFL_STEP_LOG"
  printf shell
  """ :on-fail (log "shell capture rejected"))
(run-script second "swap.sh" :interpreter "/bin/sh" :on-fail (log "script capture rejected"))
(shell "printf '%s|%s' \"$FIRST\" \"$SECOND\" > observed"
  :env (("FIRST" "{{output?:first}}") ("SECOND" "{{output?:second}}")))"#,
    )
    .unwrap();
    let output = cli_run(&program, root, None, &config).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    for kind in ["shell", "script"] {
        let original = root.join(format!("original-{kind}"));
        assert_eq!(fs::read_to_string(original).unwrap(), kind);
    }
    let run = only_run_dir(root);
    let journal = fs::read_to_string(run.join("journal.jsonl")).unwrap();
    assert!(!journal.contains("foreign-stdout"), "{journal}");
    assert_eq!(fs::read_to_string(root.join("observed")).unwrap(), "|");
    let history = parse_jsonl_stdout(&fs::read_to_string(run.join("logs/run.jsonl")).unwrap());
    let ends = events_of(&history, "step_end");
    for end in &ends[..2] {
        assert_eq!(end.u64_field("exit_code"), 0);
        assert!(!end.bool_field("ok"), "{end:?}");
    }
}

#[cfg(unix)]
#[test]
fn cli_named_commands_normalize_only_captured_stdout_and_keep_raw_attempt_logs() {
    let temp = TempDir::new("command-stdout-bytes");
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(root.join("print.sh"), r#"printf "$1""#).unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(shell first "printf 'one \\r\\n\\r'")
(run-script second "print.sh" :interpreter "/bin/sh" :args ("two\\r\\n\\n"))
(run-script empty "print.sh" :interpreter "/bin/sh" :args (""))
(run-script bad "print.sh" :interpreter "/bin/sh" :args ("\\377"))"#,
    )
    .unwrap();
    let output = cli_run(&program, root, None, &config).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("run-script 'bad': stdout is not valid UTF-8"),
        "{stderr}"
    );
    let run = only_run_dir(root);
    let journal = parse_jsonl_stdout(&fs::read_to_string(run.join("journal.jsonl")).unwrap());
    let leaves = events_of(&journal, "leaf");
    assert_eq!(leaves.len(), 3);
    assert_eq!(leaves[0].str_field("output"), "one ");
    assert_eq!(leaves[1].str_field("output"), "two");
    assert!(leaves[2].null_field("output"));
    for (attempt, raw) in [
        ("001-bash", b"one \r\n\r".as_slice()),
        ("002-script", b"two\r\n\n"),
        ("003-script", b""),
        ("004-script", b"\xff"),
    ] {
        let log = run.join(format!("logs/{attempt}.stdout.log"));
        assert_eq!(fs::read(log).unwrap(), raw, "{attempt}");
    }
}

#[cfg(unix)]
#[test]
fn bash_failure_on_fail_empty_output_and_invalid_utf8() {
    let temp = TempDir::new("bash-failures");
    let program = dfl::check_source(
        r#"
        (dfl 1)
        (shell failed "printf partial; echo boom >&2; exit 7"
          :on-fail (shell "printf recovered > recovered.txt"))
        (shell empty "printf '  \n'")
        (shell "printf '%s' \"{{output?:empty}}\" > optional.txt")
        "#,
    )
    .unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        fs::read_to_string(temp.path.join("recovered.txt")).unwrap(),
        "recovered"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("optional.txt")).unwrap(),
        ""
    );
    let run_dir = only_run_dir(&temp.path);
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(run_log.contains("\"ok\":false"), "{run_log}");
    assert!(run_log.contains("\"exit_code\":7"), "{run_log}");
    assert!(run_log.contains("exited with an error"), "{run_log}");
    assert!(run_log.contains("\"ok\":true"), "{run_log}");
    assert_eq!(
        fs::read_to_string(run_dir.join("logs/001-bash.stderr.log")).unwrap(),
        "boom\n"
    );

    let temp_err = TempDir::new("bash-nonzero");
    let program = dfl::check_source("(dfl 1)\n(shell \"exit 9\")\n").unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let err = run_program(&program, &temp_err.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("shell exited with an error"),
        "{}",
        err.message
    );

    let temp_required = TempDir::new("bash-empty-required");
    let program = dfl::check_source(
        "(dfl 1)\n(shell empty \"printf '  \\n'\")\n(shell \"printf '%s' \\\"{{output:empty}}\\\"\")\n",
    )
    .unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let err = run_program(&program, &temp_required.path, &mut runner).unwrap_err();
    assert!(err.message.contains("no output yet"), "{}", err.message);

    let temp_utf8 = TempDir::new("bash-utf8");
    let program = dfl::check_source("(dfl 1)\n(shell bad \"printf '\\\\377'\")\n").unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    let err = run_program(&program, &temp_utf8.path, &mut runner).unwrap_err();
    assert!(err.message.contains("not valid UTF-8"), "{}", err.message);
}

#[cfg(unix)]
#[test]
fn cli_bash_timeout_config_and_per_step_override() {
    let temp = TempDir::new("bash-timeout");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :bash-timeout \"1s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(shell slow \"sleep 30\")\n").unwrap();
    let (output, elapsed) = command_with_deadline(
        cli_run(&program, &temp.path, None, &config),
        Duration::from_secs(6),
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("shell 'slow' timed out after 1s"),
        "stderr: {stderr}"
    );
    assert!(elapsed < Duration::from_secs(4), "elapsed: {elapsed:?}");
    let run_dir = only_run_dir(&temp.path);
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"bash_timeout_secs\":1"), "{journal}");
    assert!(journal.contains("\"agent_timeout_secs\":1800"), "{journal}");
    assert!(journal.contains("\"status\":\"failed\""), "{journal}");

    let temp_step = TempDir::new("bash-step-timeout");
    let config = temp_step.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :bash-timeout \"10m\")\n").unwrap();
    let program = temp_step.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(shell slow \"sleep 30\" :timeout \"1s\")\n",
    )
    .unwrap();
    let (output, elapsed) = command_with_deadline(
        cli_run(&program, &temp_step.path, None, &config),
        Duration::from_secs(6),
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("shell 'slow' timed out after 1s"),
        "stderr: {stderr}"
    );
    assert!(elapsed < Duration::from_secs(4), "elapsed: {elapsed:?}");
    let journal = fs::read_to_string(only_run_dir(&temp_step.path).join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"bash_timeout_secs\":600"), "{journal}");
}

#[test]
fn dry_run_and_noop_runners_do_not_execute_bash_shells() {
    let temp = TempDir::new("bash-dry-runner-safety");
    let program = dfl::check_source("(dfl 1)\n(shell \"echo bad > side.txt\")\n").unwrap();
    let mut counting = dfl::interp::CountingRunner::default();
    run_program(&program, &temp.path, &mut counting).unwrap();
    assert!(!temp.path.join("side.txt").exists());
    let mut noop = dfl::interp::NoopRunner;
    run_program(&program, &temp.path, &mut noop).unwrap();
    assert!(!temp.path.join("side.txt").exists());
}

#[cfg(unix)]
#[test]
fn named_bash_empty_stdout_clears_previous_output() {
    let temp = TempDir::new("bash-empty-clears");
    let program = dfl::check_source(
        r#"
        (dfl 1)
        (until (starts-with? (read-file "n") "2")
          :max 3
          (shell value "n=$(cat n 2>/dev/null || echo 0); n=$((n+1)); echo $n > n; if [ \"$n\" = 1 ]; then printf old; fi")
          (shell "printf '%s\\n' \"{{output?:value}}\" >> seen.txt"))
        "#,
    )
    .unwrap();
    let mut runner = SubprocessRunner::new(None, None);
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        fs::read_to_string(temp.path.join("seen.txt")).unwrap(),
        "old\n\n"
    );
}

#[cfg(unix)]
#[test]
fn cli_bash_jsonl_and_dry_run_events() {
    let temp = TempDir::new("bash-jsonl");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :bash-timeout \"42s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
        (dfl 1 :params ((who :default "world")))
        (shell greet "printf 'hello {{who}}'" :env (("WHO" "{{who}}")) :timeout "7s")
        (shell "printf '%s' \"{{output:greet}}\" > got.txt")
        "#,
    )
    .unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(
        event_types(&events),
        vec![
            "run_start",
            "bash_start",
            "bash_end",
            "bash_start",
            "bash_end",
            "done"
        ],
        "stdout: {stdout}"
    );
    let first_start = &events[1];
    assert_eq!(first_start.u64_field("step"), 1);
    assert_eq!(first_start.str_field("name"), "greet");
    assert_eq!(first_start.str_field("command"), "printf 'hello world'");
    assert_eq!(first_start.u64_field("timeout_secs"), 7);
    let first_end = &events[2];
    assert_eq!(first_end.u64_field("step"), 1);
    assert!(first_end.bool_field("ok"));
    assert_eq!(first_end.u64_field("exit_code"), 0);
    let done = events.last().unwrap();
    assert_eq!(done.str_field("status"), "ok");
    assert_eq!(done.u64_field("steps"), 2);
    assert_eq!(done.u64_field("ok"), 2);
    assert_eq!(
        fs::read_to_string(temp.path.join("got.txt")).unwrap(),
        "hello world"
    );

    let temp_dry = TempDir::new("bash-dry");
    let config = temp_dry.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :bash-timeout \"42s\")\n").unwrap();
    let program = temp_dry.path.join("task.dfl");
    fs::write(
        &program,
        r#"
        (dfl 1 :params ((who :default "world")))
        (shell greet "printf 'hello {{who}}'" :env (("WHO" "{{who}}")) :timeout "7s")
        (shell "printf '%s' \"{{output:greet}}\" > got.txt")
        "#,
    )
    .unwrap();
    let output = cli_run(&program, &temp_dry.path, None, &config)
        .arg("--dry-run")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(event_types(&events), vec!["dry_run_shell", "dry_run_shell"]);
    let first = &events[0];
    assert_eq!(first.u64_field("step"), 1);
    assert_eq!(first.str_field("name"), "greet");
    assert_eq!(first.str_field("command"), "printf 'hello world'");
    assert_eq!(first.u64_field("timeout_secs"), 7);
    let env = first.array_field("env");
    assert_eq!(env.len(), 1);
    let pair = env[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("WHO"));
    assert_eq!(pair[1].as_str(), Some("world"));
    let second = &events[1];
    assert_eq!(second.u64_field("step"), 2);
    assert!(second.null_field("name"));
    assert!(second.str_field("command").contains("<output:greet>"));
    assert_eq!(second.u64_field("timeout_secs"), 42);
    assert!(!temp_dry.path.join("got.txt").exists());
    let run_dir = only_run_dir(&temp_dry.path);
    assert!(!run_dir.join("logs").exists());
    assert!(!run_dir.join("journal.jsonl").exists());

    // Text dry-run shows the effective timeout and expanded command.
    let temp_text = TempDir::new("bash-dry-text");
    let config = temp_text.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :bash-timeout \"42s\")\n").unwrap();
    let program = temp_text.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(shell \"echo hi\")\n").unwrap();
    let output = cli_run(&program, &temp_text.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("dry-run  step 1  shell"), "{stdout}");
    assert!(stdout.contains("timeout: 42s"), "{stdout}");
    assert!(stdout.contains("command: echo hi"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_resume_skips_completed_bash_and_restores_its_output() {
    let temp = TempDir::new("bash-resume");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
        (dfl 1)
        (shell count "n=$(cat count 2>/dev/null || echo 0); n=$((n+1)); echo $n > count; printf 'v%s' \"$n\"")
        (agent gate)
        (run gate "gate")
        (shell "printf '%s' \"{{output:count}}\" > final.txt")
        "#,
    )
    .unwrap();
    let stub = temp.path.join("gate.sh");
    write_executable(
        &stub,
        "#!/bin/sh\nif [ -f passed ]; then exit 0; else touch passed; exit 1; fi\n",
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(stderr.contains("exited with an error"), "stderr: {stderr}");
    assert_eq!(
        fs::read_to_string(temp.path.join("count")).unwrap().trim(),
        "1"
    );
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"failed\""), "{journal}");
    assert!(journal.contains("\"output\":\"v1\""), "{journal}");

    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("count")).unwrap().trim(),
        "1"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("final.txt")).unwrap(),
        "v1"
    );
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"done\""), "{journal}");
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(run_log.contains("\"type\":\"run_resume\""), "{run_log}");
    // The completed first bash step was skipped; only the final bash step logged again.
    let bash_stdout_logs = fs::read_dir(run_dir.join("logs"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .ends_with("-bash.stdout.log")
        })
        .count();
    assert_eq!(bash_stdout_logs, 2);
}

#[cfg(unix)]
#[test]
fn bundled_line_counter_treats_a_lone_dash_as_a_file_name() {
    let temp = TempDir::new("count-lines-dash");
    let root = &temp.path;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let examples = examples.join("learn/composition");
    fs::create_dir_all(root.join("examples/learn/composition/scripts")).unwrap();
    fs::copy(
        examples.join("scripts/count-lines.sh"),
        root.join("examples/learn/composition/scripts/count-lines.sh"),
    )
    .unwrap();
    fs::write(root.join("-"), "one\n \t\ntwo\n").unwrap();

    let output = cli_exec(&examples.join("run-script.dfl"), root, &config)
        .args(["--param", "path=-"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "resource: 2 nonblank lines\nworkspace: 2 nonblank lines\nartifact: -\n"
    );
}

#[cfg(unix)]
#[test]
fn bundled_line_counter_returns_zero_for_empty_and_whitespace_only_files() {
    let temp = TempDir::new("count-lines-zero");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/learn/composition/scripts/count-lines.sh");
    let input = temp.path.join("notes.txt");
    for contents in ["", "  \n\t\n \t \n"] {
        fs::write(&input, contents).unwrap();
        let output = Command::new(&script)
            .env("LABEL", "notes")
            .arg(&input)
            .output()
            .unwrap();
        assert!(output.status.success(), "{contents:?}: {output:?}");
        assert_eq!(output.stdout, b"notes: 0 nonblank lines\n", "{contents:?}");
    }
}

#[cfg(unix)]
#[test]
fn bundled_line_counter_propagates_read_errors_to_on_fail() {
    let temp = TempDir::new("count-lines-error");
    let root = &temp.path;
    let program =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/learn/composition/run-script.dfl");
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(root.join("notes.txt"), "one\n").unwrap();
    // Simulate a read error after a partial count, even when running as root.
    write_executable(
        &root.join("grep"),
        "#!/bin/sh\necho 1\necho 'read error' >&2\nexit 2\n",
    );
    let output = cli_exec(&program, root, &config)
        .args(["--param", "path=notes.txt"])
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Cannot count lines with the resource script."),
        "{stderr}"
    );
    let logs = only_run_dir(root).join("logs");
    let events = parse_jsonl_stdout(&fs::read_to_string(logs.join("run.jsonl")).unwrap());
    assert_eq!(events_of(&events, "step_end")[0].u64_field("exit_code"), 2);
    assert!(fs::read(logs.join("001-script.stdout.log"))
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[test]
fn cli_run_script_executes_locators_options_and_failures() {
    let temp = TempDir::new("run-script");
    let root = &temp.path;
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::create_dir(root.join("scripts")).unwrap();
    write_executable(
        &root.join("scripts/direct.sh"),
        "#!/bin/sh\nprintf '%s|%s|%s' \"$PREFIX\" \"$1\" \"$2\"\n",
    );
    fs::write(
        root.join("scripts/interpreted.sh"),
        "printf '%s|%s|%s' \"$EXTRA\" \"$1\" \"$2\"\nprintf '%s' \"$DFL_WORKSPACE\" > script-workspace.txt\n",
    )
    .unwrap();
    write_executable(
        &root.join("artifact-script.sh"),
        "#!/bin/sh\nprintf 'art|%s|%s' \"$1\" \"$2\"\n",
    );
    write_executable(
        &root.join("scripts/fail.sh"),
        "#!/bin/sh\nprintf 'boom' >&2\nprintf partial\nexit 7\n",
    );
    write_executable(
        &root.join("scripts/empty.sh"),
        "#!/bin/sh\nprintf '  \\n'\n",
    );
    let program = root.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1 :params ((who :default "world")))
(run-script direct #"scripts/direct.sh" :args ("{{who}}" "a b") :env (("PREFIX" "hi")))
(run-script interpreted "scripts/interpreted.sh" :interpreter "/bin/sh"
  :args ("{{output:direct}}" "x y") :env (("EXTRA" "{{who}}")) :timeout "5s")
(shell "cp artifact-script.sh \"$DFL_ARTIFACTS_DIR/run.sh\"")
(run-script artifact (artifact "run.sh") :interpreter "/bin/sh" :args ("one" "two words"))
(run-script failed #"scripts/fail.sh" :on-fail (shell "printf recovered > recovered.txt"))
(run-script empty #"scripts/empty.sh")
(shell "printf '%s' \"{{output?:empty}}\" > optional.txt")
(return (concat (output "direct") "||" (output "interpreted") "||" (output "artifact")))
"#,
    )
    .unwrap();
    let output = cli_exec(&program, root, &config).output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "hi|world|a b||world|hi|world|a b|x y||art|one|two words\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("script-workspace.txt")).unwrap(),
        root.display().to_string()
    );
    assert_eq!(
        fs::read_to_string(root.join("recovered.txt")).unwrap(),
        "recovered"
    );
    assert_eq!(fs::read_to_string(root.join("optional.txt")).unwrap(), "");
    let run_dir = only_run_dir(root);
    let logs = run_dir.join("logs");
    assert_eq!(
        fs::read_to_string(logs.join("001-script.stdout.log")).unwrap(),
        "hi|world|a b"
    );
    let run_log = fs::read_to_string(logs.join("run.jsonl")).unwrap();
    assert!(run_log.contains("\"kind\":\"script\""), "{run_log}");
    assert!(run_log.contains("\"name\":\"failed\""), "{run_log}");
    assert!(
        run_log.contains("run-script 'failed' exited with an error"),
        "{run_log}"
    );
    let events = parse_jsonl_stdout(&run_log);
    assert_eq!(
        events_of(&events, "step_start")
            .iter()
            .filter(|event| event.str_field("kind") == "script")
            .count(),
        5
    );
    assert_eq!(
        events_of(&events, "step_end")
            .iter()
            .filter(|event| event.str_field("kind") == "script")
            .count(),
        5
    );
    let failed_logs: Vec<String> = fs::read_dir(&logs)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .ends_with("-script.stderr.log")
        })
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter(|text| text == "boom")
        .collect();
    assert_eq!(failed_logs.len(), 1);

    let dry = TempDir::new("run-script-dry");
    let dry_config = dry.path.join("init.dfl");
    fs::write(&dry_config, "(dfl 1)\n(set :bash-timeout \"42s\")\n").unwrap();
    fs::create_dir(dry.path.join("scripts")).unwrap();
    write_executable(
        &dry.path.join("scripts/dry.sh"),
        "#!/bin/sh\ntouch dry-ran\nprintf '%s' \"$1\"\n",
    );
    let dry_program = dry.path.join("task.dfl");
    fs::write(
        &dry_program,
        r#"(dfl 1 :params ((who :default "world")))
(run-script greet #"scripts/dry.sh" :interpreter "/bin/sh"
  :args ("{{who}}" "a b") :env (("WHO" "{{who}}")) :timeout "7s")
(run-script "scripts/dry.sh")
"#,
    )
    .unwrap();
    let output = cli_run(&dry_program, &dry.path, None, &dry_config)
        .args(["--dry-run", "--output", "jsonl"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        event_types(&events),
        vec!["dry_run_script", "dry_run_script"]
    );
    let first = &events[0];
    assert_eq!(first.u64_field("step"), 1);
    assert_eq!(first.str_field("name"), "greet");
    assert_eq!(first.str_field("interpreter"), "/bin/sh");
    assert_eq!(first.u64_field("timeout_secs"), 7);
    assert!(first.str_field("script").ends_with("scripts/dry.sh"));
    let args: Vec<_> = first
        .array_field("args")
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert_eq!(args, vec!["world", "a b"]);
    let env = first.array_field("env");
    assert_eq!(env.len(), 1);
    let pair = env[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("WHO"));
    assert_eq!(pair[1].as_str(), Some("world"));
    let second = &events[1];
    assert_eq!(second.u64_field("step"), 2);
    assert!(second.null_field("name"));
    assert!(second.null_field("interpreter"));
    assert_eq!(second.u64_field("timeout_secs"), 42);
    assert!(second.array_field("args").is_empty());
    assert!(!dry.path.join("dry-ran").exists());
    let run_dir = only_run_dir(&dry.path);
    assert!(!run_dir.join("logs").exists());
    assert!(!run_dir.join("journal.jsonl").exists());
}

#[cfg(unix)]
fn failed_run_after_script_links(root: &Path) -> PathBuf {
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(root.join("first.sh"), b"printf s >> calls\n# \xff\n").unwrap();
    std::os::unix::fs::symlink("first.sh", root.join("alias.sh")).unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(shell "cp first.sh \"$DFL_ARTIFACTS_DIR/\" && ln -s first.sh \"$DFL_ARTIFACTS_DIR/alias.sh\"")
(run-script "alias.sh" :interpreter "/bin/sh")
(run-script (artifact "alias.sh") :interpreter "/bin/sh")
(shell "printf n >> calls; test -f allow")
"#,
    )
    .unwrap();
    let first = cli_run(&program, root, None, &config).output().unwrap();
    assert!(!first.status.success(), "{first:?}");
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ssn");
    fs::write(root.join("allow"), "").unwrap();
    only_run_dir(root)
}

#[cfg(unix)]
#[test]
fn cli_resume_checks_workspace_and_artifact_script_links_before_retry() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("resume-script-links");
    let root = &temp.path;
    let run = failed_run_after_script_links(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    let assert_blocked = |reason: &str| {
        let result = cli_resume(id, root).output().unwrap();
        assert!(
            !result.status.success() && String::from_utf8_lossy(&result.stderr).contains(reason),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ssn");
    };
    for dir in [root.as_path(), &run.join("artifacts")] {
        let link = dir.join("alias.sh");
        let original = dir.join("first.sh");
        let copy = dir.join("second.sh");
        fs::copy(&original, &copy).unwrap();
        fs::remove_file(&link).unwrap();
        symlink("second.sh", &link).unwrap();
        assert_blocked("canonical target mismatch");
        fs::remove_file(&link).unwrap();
        symlink("first.sh", &link).unwrap();

        fs::write(&original, b"printf s >> calls\n# \xfe\n").unwrap();
        assert_blocked("fingerprint mismatch");
        fs::copy(&copy, &original).unwrap();
    }
    let resumed = cli_resume(id, root).output().unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ssnn");
}

#[cfg(unix)]
#[test]
fn cli_resume_accepts_legacy_canonical_script_records() {
    let temp = TempDir::new("resume-script-legacy");
    let root = &temp.path;
    let run = failed_run_after_script_links(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    // Older runs stored the canonical script path as both path and target.
    let journal = run.join("journal.jsonl");
    let records = fs::read_to_string(&journal).unwrap();
    fs::write(&journal, records.replace("/alias.sh\"", "/first.sh\"")).unwrap();

    let original = root.join("first.sh");
    let bytes = fs::read(&original).unwrap();
    fs::write(&original, "changed").unwrap();
    let blocked = cli_resume(id, root).output().unwrap();
    assert!(
        !blocked.status.success()
            && String::from_utf8_lossy(&blocked.stderr).contains("fingerprint mismatch"),
        "{blocked:?}"
    );
    fs::write(&original, bytes).unwrap();
    let resumed = cli_resume(id, root).output().unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ssnn");
}

#[cfg(unix)]
#[test]
fn cli_locators_cover_includes_run_file_and_agent_text() {
    let temp = TempDir::new("locators-agent's workspace");
    let root = &temp.path;
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    for dir in ["shared", "other", "nested"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("child-ws.dfl"), "(dfl 1)\n(return \"ws\")\n").unwrap();
    fs::write(
        root.join("nested/child-res.dfl"),
        "(dfl 1 :params ((value)))\n(return (concat \"res:\" (param \"value\")))\n",
    )
    .unwrap();
    fs::write(
        root.join("artifact-child.dfl"),
        "(dfl 1 :params ((value)))\n(return (concat \"art:\" (param \"value\")))\n",
    )
    .unwrap();
    fs::write(
        root.join("shared/worker.dfl"),
        "(dfl 1 :type library)\n(agent worker :instructions #\"rules.md\")\n",
    )
    .unwrap();
    fs::write(root.join("shared/rules.md"), "worker rules").unwrap();
    fs::write(
        root.join("other/helper.dfl"),
        "(dfl 1 :type library)\n(agent helper :instructions #\"guide.md\")\n",
    )
    .unwrap();
    fs::write(root.join("other/guide.md"), "helper guide").unwrap();
    let program = root.join("main.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(include "shared/worker.dfl" #"other/helper.dfl")
(shell "cp artifact-child.dfl \"$DFL_ARTIFACTS_DIR/child.dfl\"")
(run-file ws "child-ws.dfl")
(run-file res #"nested/child-res.dfl" :value "{{output:ws}}")
(run-file art (artifact "child.dfl") :value "{{output:res}}")
(run worker "go")
(run helper "go")
(return (concat (output "ws") "|" (output "res") "|" (output "art")))
"#,
    )
    .unwrap();
    let stub = root.join("agent.sh");
    write_executable(
        &stub,
        r#"#!/bin/sh
printf '%s=%s\n' "$DFL_AGENT_NAME" "$DFL_AGENT_INSTRUCTIONS" >> agents.txt
"#,
    );
    let output = cli_exec(&program, root, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "ws|res:ws|art:res:ws\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("agents.txt")).unwrap(),
        "worker=worker rules\nhelper=helper guide\n"
    );
    let check = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(&program)
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[cfg(unix)]
#[test]
fn run_program_preserves_the_resource_root_from_check_source_at() {
    let temp = TempDir::new("api-resource-root");
    let flows = temp.path.join("flows");
    let work = temp.path.join("work");
    fs::create_dir(&flows).unwrap();
    fs::create_dir(&work).unwrap();
    write_executable(&flows.join("step.sh"), "#!/bin/sh\ntouch script-ran\n");
    fs::write(
        flows.join("child.dfl"),
        "(dfl 1)\n(shell \"touch child-ran\")\n",
    )
    .unwrap();

    for (form, file, marker) in [
        ("run-script", "step.sh", "script-ran"),
        ("run-file", "child.dfl", "child-ran"),
    ] {
        let source = format!("(dfl 1)\n({form} #\"{file}\")\n");
        let main = flows.join("main.dfl");
        fs::write(&main, &source).unwrap();
        let program = dfl::check_source_at(&source, &main, false).unwrap();
        let mut runner = SubprocessRunner::new(None, None);
        run_program(&program, &work, &mut runner).unwrap();
        assert!(work.join(marker).is_file(), "{form}");

        // A wider execution workspace must not widen the loaded resource root.
        let target = flows.join(file);
        let outside = temp.path.join(file);
        fs::rename(&target, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &target).unwrap();
        let mut runner = SubprocessRunner::new(None, None);
        let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
        assert!(err.message.contains("outside the source root"), "{err}");
        assert!(!temp.path.join(marker).exists(), "{form}: resource ran");
    }
}

#[cfg(unix)]
#[test]
fn resource_recheck_rejects_an_intermediate_escape_after_loading() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("resource-recheck");
    let flows = temp.path.join("flows");
    fs::create_dir_all(flows.join("dir/back")).unwrap();
    fs::write(flows.join("dir/back/child.dfl"), "(dfl 1) (return)").unwrap();
    let source = r#"(dfl 1) (run-file #"dir/back/child.dfl")"#;
    let program = dfl::check_source_at(source, &flows.join("main.dfl"), false).unwrap();

    fs::rename(flows.join("dir"), flows.join("saved")).unwrap();
    symlink("..", flows.join("dir")).unwrap();
    symlink("flows/saved/back", temp.path.join("back")).unwrap();
    let err = run_program(&program, &temp.path, &mut EmptyRunner).unwrap_err();
    assert!(err.message.contains("outside the source root"), "{err}");
}

#[cfg(unix)]
#[test]
fn cli_resource_locators_work_outside_workspace_and_reject_escapes() {
    let temp = TempDir::new("resource-root");
    let root = &temp.path;
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::write(
        root.join("lib/helper.dfl"),
        "(dfl 1 :type library)\n(agent helper :instructions #\"rules.md\")\n",
    )
    .unwrap();
    fs::write(root.join("lib/rules.md"), "src rules").unwrap();
    write_executable(
        &root.join("scripts/print.sh"),
        "#!/bin/sh\nprintf 'from-src:%s' \"$1\"\n",
    );
    let program = root.join("main.dfl");
    fs::write(
        &program,
        r#"(dfl 1 :workspace "work")
(include #"lib/helper.dfl")
(run helper "go")
(run-script output #"scripts/print.sh" :args ("ok"))
(return (output "output"))
"#,
    )
    .unwrap();
    let stub = root.join("agent.sh");
    write_executable(
        &stub,
        "#!/bin/sh\nprintf '%s' \"$DFL_AGENT_INSTRUCTIONS\" > seen-instructions.txt\n",
    );
    let output = cli_exec(&program, root, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from-src:ok\n");
    assert_eq!(
        fs::read_to_string(work.join("seen-instructions.txt")).unwrap(),
        "src rules"
    );

    let src = root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(root.join("outside.txt"), "outside").unwrap();
    fs::write(
        src.join("bad-agent.dfl"),
        "(dfl 1)\n(agent a :instructions #\"../outside.txt\")\n(return)\n",
    )
    .unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(src.join("bad-agent.dfl"))
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!check.status.success(), "{check:?}");
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("outside the source root"), "{stderr}");

    fs::write(
        root.join("outside-lib.dfl"),
        "(dfl 1 :type library)\n(agent x)\n",
    )
    .unwrap();
    fs::write(
        src.join("bad-include.dfl"),
        "(dfl 1)\n(include #\"../outside-lib.dfl\")\n(return)\n",
    )
    .unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(src.join("bad-include.dfl"))
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!check.status.success(), "{check:?}");
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("outside the source root"), "{stderr}");

    fs::write(root.join("outside.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(
        src.join("bad-script.dfl"),
        "(dfl 1)\n(run-script #\"../outside.sh\")\n",
    )
    .unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("check")
        .arg(src.join("bad-script.dfl"))
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!check.status.success(), "{check:?}");
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("outside the source root"), "{stderr}");

    write_executable(&src.join("step.sh"), "#!/bin/sh\ntouch script-ran\n");
    fs::write(
        src.join("child.dfl"),
        "(dfl 1)\n(shell \"touch child-ran\")\n",
    )
    .unwrap();
    let valid = src.join("valid.dfl");
    fs::write(
        &valid,
        "(dfl 1)\n(run-script #\"step.sh\")\n(run-file #\"child.dfl\")\n",
    )
    .unwrap();
    let repo = run_isolation::repo("external-resources");
    let output = cli_exec(&valid, &work, &config).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let output = cli_run(&valid, &repo.path, None, &config)
        .arg("--isolate")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let isolated = only_run_dir(&repo.path).join("workspace");
    for marker in ["script-ran", "child-ran"] {
        assert!(work.join(marker).is_file());
        assert!(isolated.join(marker).is_file());
        assert!(!repo.path.join(marker).exists());
    }

    for (form, file, marker) in [
        ("run-script", "step.sh", "script-ran"),
        ("run-file", "child.dfl", "child-ran"),
    ] {
        for isolate in [false, true] {
            let temp = if isolate {
                run_isolation::repo("retarget-resource")
            } else {
                TempDir::new("retarget-resource")
            };
            let base = &temp.path;
            let flows = base.join("flows");
            fs::create_dir(&flows).unwrap();
            // The replacement is valid but must not run, even before a restart.
            fs::copy(src.join(file), flows.join(file)).unwrap();
            if form == "run-script" {
                write_executable(&flows.join("other"), "#!/bin/sh\ntouch replaced\n");
            } else {
                fs::write(flows.join("other"), r#"(dfl 1) (shell "touch replaced")"#).unwrap();
            }
            let program = flows.join("main.dfl");
            fs::write(
                &program,
                format!(
                    r#"(dfl 1)
(parallel (seq
  (shell "ln -sf other flows/{file}")
  ({form} #"{file}")))
"#
                ),
            )
            .unwrap();
            let (output, execution) = if isolate {
                let output = cli_run(&program, base, None, &config)
                    .arg("--isolate")
                    .output()
                    .unwrap();
                (output, only_run_dir(base).join("workspace"))
            } else {
                (
                    cli_run(&program, base, None, &config).output().unwrap(),
                    base.clone(),
                )
            };
            let case = format!("{form}, isolate={isolate}");
            assert!(
                execution.join("flows").join(file).is_symlink(),
                "{case}: {output:?}"
            );
            assert!(output.status.success(), "{case}: {output:?}");
            assert!(execution.join(marker).exists(), "{case}: {output:?}");
            assert!(!execution.join("replaced").exists(), "{case}");
        }
    }
}

#[cfg(unix)]
fn cli_resume(run_id: &str, workspace: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
    command
        .arg("resume")
        .arg(run_id)
        .arg("--workspace")
        .arg(workspace);
    for key in [
        "DFL_CONFIG",
        "DFL_ADAPTER",
        "DFL_PI_CMD",
        "DFL_AGENT_CMD",
        "DFL_LOG_DIR",
        "PI_BIN",
    ] {
        command.env_remove(key);
    }
    command
}

#[cfg(unix)]
fn wait_for<F: FnMut() -> bool>(timeout: Duration, mut condition: F) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[cfg(unix)]
fn only_run_dir(workspace: &Path) -> PathBuf {
    let runs: Vec<PathBuf> = fs::read_dir(workspace.join(".dfl/runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run directory: {runs:?}");
    runs.into_iter().next().unwrap()
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let proc_stat = format!("/proc/{pid}/stat");
    match fs::read_to_string(&proc_stat) {
        Ok(stat) => {
            let Some(rest) = stat.rsplit(')').next() else {
                return true;
            };
            let state = rest.trim_start().chars().next();
            !matches!(state, Some('Z') | Some('X'))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
    }
}

#[cfg(unix)]
fn command_with_deadline(
    mut command: Command,
    deadline: Duration,
) -> (std::process::Output, Duration) {
    let started = Instant::now();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn command");
    loop {
        match child.try_wait().unwrap() {
            Some(_) => break,
            None if started.elapsed() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("command did not finish within {deadline:?}");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let output = child.wait_with_output().expect("collect command output");
    (output, started.elapsed())
}

#[cfg(unix)]
#[test]
fn cli_agent_timeout_kills_external_process_group() {
    let temp = TempDir::new("agent-timeout-external");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"1s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent worker)
(run worker "x")
"#,
    )
    .unwrap();
    let parent_pid = temp.path.join("parent.pid");
    let child_pid = temp.path.join("child.pid");
    let stub = temp.path.join("slow-agent");
    let script = format!(
        r#"#!/bin/sh
echo $$ > {parent}
trap '' TERM
(sleep 30) &
child=$!
echo "$child" > {child}
wait "$child"
"#,
        parent = shell_path(&parent_pid),
        child = shell_path(&child_pid)
    );
    write_executable(&stub, &script);

    let started = Instant::now();
    let output = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("agent 'worker' timed out after 1s"),
        "stderr: {stderr}"
    );
    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(8), "elapsed: {elapsed:?}");

    let run_dir = only_run_dir(&temp.path);
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"failed\""), "{journal}");
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(run_log.contains("\"type\":\"step_end\""), "{run_log}");
    assert!(run_log.contains("\"ok\":false"), "{run_log}");
    assert!(
        run_log.contains("agent 'worker' timed out after 1s"),
        "{run_log}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("failed"), "stdout: {stdout}");

    let parent: u32 = fs::read_to_string(&parent_pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let child: u32 = fs::read_to_string(&child_pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for pid in [parent, child] {
        assert!(
            wait_for(Duration::from_secs(3), || !pid_is_alive(pid)),
            "process {pid} is still alive"
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_agent_timeout_pi_adapter_preserves_partial_logs_and_cleans_group() {
    let temp = TempDir::new("agent-timeout-pi");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"1s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent worker)
(run worker "x")
"#,
    )
    .unwrap();
    let parent_pid = temp.path.join("pi.pid");
    let child_pid = temp.path.join("pi-child.pid");
    let stub = temp.path.join("fake-pi");
    let script = format!(
        r#"#!/bin/sh
echo $$ > "{parent}"
printf '%s\n' '{{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}}'
printf '%s\n' '{{"type":"tool_execution_end","toolName":"read","isError":false}}'
printf '{{"type":"message'
trap '' TERM
(sleep 30) &
child=$!
echo "$child" > "{child}"
wait "$child"
"#,
        parent = parent_pid.display(),
        child = child_pid.display()
    );
    write_executable(&stub, &script);
    let logs = temp.path.join("logs");

    let started = Instant::now();
    let output = cli_run(&program, &temp.path, Some(&logs), &config)
        .arg("--pi-command")
        .arg(&stub)
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("agent 'worker' timed out after 1s"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("does not end with LF"), "stderr: {stderr}");
    assert!(!stderr.contains("agent_settled"), "stderr: {stderr}");
    assert!(!stderr.contains("no JSONL events"), "stderr: {stderr}");
    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(8), "elapsed: {elapsed:?}");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_jsonl_stdout(&stdout);
    let step_ends = events_of(&events, "step_end");
    assert_eq!(step_ends.len(), 1);
    assert!(!step_ends[0].bool_field("ok"));
    assert!(step_ends[0]
        .str_field("error")
        .contains("agent 'worker' timed out after 1s"));
    let done = events.last().expect("done event");
    assert_eq!(done.kind(), "done");
    assert_eq!(done.str_field("status"), "failed");
    assert!(done
        .str_field("error")
        .contains("agent 'worker' timed out after 1s"));
    assert!(events_of(&events, "agent_final").is_empty());

    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let step_log = logs.join(&run_id).join("001-agent.jsonl");
    let step_text = fs::read_to_string(&step_log).unwrap();
    assert!(step_text.contains("\"type\":\"session\""), "{step_text}");
    assert!(step_text.contains("\"type\":\"message"), "{step_text}");
    assert!(logs.join(&run_id).join("001-agent.stderr.log").is_file());
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"failed\""), "{journal}");

    let parent: u32 = fs::read_to_string(&parent_pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let child: u32 = fs::read_to_string(&child_pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for pid in [parent, child] {
        assert!(
            wait_for(Duration::from_secs(3), || !pid_is_alive(pid)),
            "process {pid} is still alive"
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_interrupt_preserves_pi_capture_tail() {
    assert_interrupted_capture(
        "pi",
        "{\"type\":\"session\",\"version\":3}\n",
        r#"{"type":"tool_execution_end","toolName":"read","isError":false}"#,
    );
}

#[cfg(unix)]
#[test]
fn cli_interrupt_preserves_codex_normalized_log_without_raw_capture_tail() {
    assert_interrupted_capture(
        "codex",
        "{\"type\":\"thread.started\",\"thread_id\":\"test\"}\n{\"type\":\"turn.started\"}\n",
        r#"{"method":"item/completed","params":{"threadId":"test","turnId":"t","item":{"id":"a","type":"commandExecution","exitCode":0}}}"#,
    );
}

#[cfg(unix)]
fn assert_interrupted_capture(adapter: &str, prefix: &str, tool: &str) {
    let temp = TempDir::new(&format!("interrupt-capture-{adapter}"));
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(&program, "(dfl 1)\n(agent worker)\n(run worker \"x\")\n").unwrap();
    // Only after cancellation, write a tool event and an unfinished record
    // spanning more than one capture buffer. Only Pi keeps the raw wire.
    let tail = format!("{tool}\n{{\"type\":\"{}", "x".repeat(9000));
    let stub = root.join("stub");
    write_executable(
        &stub,
        codex_stub!(
            r#"
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
if [ "$1" = app-server ]; then
  start_turn true test
  echo $$ > group.pid
  IFS= read -r interrupt
  printf '%s' "$TEST_TAIL"
  printf '%s\n' "$interrupt" > interrupt.json
  exit 0
fi
set +e
sleep 30 &
sleeper=$!
trap 'wait "$sleeper"; printf "%s" "$TEST_TAIL"; exit 0' TERM
echo $$ > group.pid
printf '%s' "$TEST_PREFIX"
wait "$sleeper"
"#
        ),
    );
    let mut child = cli_run(&program, root, None, &config)
        .args(["--output", "jsonl", "--adapter", adapter])
        .arg(format!("--{adapter}-command"))
        .arg(stub)
        .env("CODEX_HOME", root)
        .env("TEST_PREFIX", prefix)
        .env("TEST_TAIL", &tail)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid_file = root.join("group.pid");
    assert!(wait_for(Duration::from_secs(5), || pid_file.exists()));
    let run = only_run_dir(root);
    let logs = run.join("logs");
    let step = logs.join("001-agent.jsonl");
    assert!(wait_for(Duration::from_secs(5), || {
        fs::read_to_string(&step).is_ok_and(|text| text == prefix)
    }));
    let group = fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());
    if !wait_for(Duration::from_secs(8), || {
        child.try_wait().unwrap().is_some()
    }) {
        dfl::cancel::terminate_process_group(group, true);
        let _ = child.kill();
        let _ = child.wait();
        panic!("dfl did not exit after SIGINT during {adapter} execution");
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert!(!dfl::cancel::process_group_alive(group));
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        events_of(&events, "done")[0].str_field("status"),
        "interrupted"
    );
    assert!(events_of(&events, "tool").is_empty());
    assert!(events_of(&events, "agent_final").is_empty());
    assert_eq!(events_of(&events, "stats")[0].u64_field("tools"), 0);
    let journal = fs::read_to_string(run.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"interrupted\""), "{journal}");
    assert!(!fs::read_dir(logs).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".stdout.capture")));
    let raw = fs::read(step).unwrap();
    if adapter == "codex" {
        let interrupt = fs::read_to_string(root.join("interrupt.json")).unwrap();
        let requests = parse_jsonl_stdout(&interrupt);
        assert_eq!(requests[0].str_field("method"), "turn/interrupt");
        let params = requests[0].get("params").unwrap();
        assert_eq!(params.str_field("threadId"), "test");
        assert_eq!(params.str_field("turnId"), "t");
        assert_eq!(raw, prefix.as_bytes());
    } else {
        assert_eq!(raw, format!("{prefix}{tail}").as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn cli_agent_timeout_allows_fast_steps() {
    let temp = TempDir::new("agent-timeout-fast");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"1s\")\n").unwrap();

    let external_program = temp.path.join("external.dfl");
    fs::write(
        &external_program,
        r#"(dfl 1)
(agent writer)
(run writer "x" :writes ("external.txt"))
"#,
    )
    .unwrap();
    let stub = temp.path.join("fast-agent");
    write_executable(&stub, "#!/bin/sh\nprintf ok > external.txt\n");
    let output = cli_run(&external_program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("external.txt")).unwrap(),
        "ok"
    );

    let pi_program = temp.path.join("pi.dfl");
    fs::write(
        &pi_program,
        r#"(dfl 1)
(agent writer)
(run writer "x" :writes ("pi.txt"))
"#,
    )
    .unwrap();
    let pi_stub = temp.path.join("fast-pi");
    write_executable(
        &pi_stub,
        r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf ok > pi.txt
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#,
    );
    let output = cli_run(&pi_program, &temp.path, None, &config)
        .arg("--pi-command")
        .arg(format!("\"{}\"", pi_stub.display()))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(temp.path.join("pi.txt")).unwrap(), "ok");
}

#[cfg(unix)]
#[test]
fn cli_resume_preserves_original_agent_timeout() {
    let temp = TempDir::new("agent-timeout-resume");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"1s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent worker)
(run worker "x")
"#,
    )
    .unwrap();
    let stub = temp.path.join("sleep-agent");
    write_executable(&stub, "#!/bin/sh\nsleep 30\n");

    let first_command = {
        let mut command = cli_run(&program, &temp.path, None, &config);
        command.arg("--agent-command").arg(shell_path(&stub));
        command
    };
    let (first, first_elapsed) = command_with_deadline(first_command, Duration::from_secs(6));
    assert_eq!(first.status.code(), Some(1));
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        first_stderr.contains("agent 'worker' timed out after 1s"),
        "stderr: {first_stderr}"
    );
    assert!(
        first_elapsed >= Duration::from_millis(900) && first_elapsed < Duration::from_secs(4),
        "elapsed: {first_elapsed:?}"
    );
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"agent_timeout_secs\":1"), "{journal}");

    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"30m\")\n").unwrap();
    let resumed_command = cli_resume(&run_id, &temp.path);
    let (resumed, resumed_elapsed) = command_with_deadline(resumed_command, Duration::from_secs(6));
    assert_eq!(resumed.status.code(), Some(1));
    let resumed_stderr = String::from_utf8_lossy(&resumed.stderr);
    assert!(
        resumed_stderr.contains("agent 'worker' timed out after 1s"),
        "stderr: {resumed_stderr}"
    );
    assert!(
        resumed_elapsed >= Duration::from_millis(800) && resumed_elapsed < Duration::from_secs(4),
        "elapsed: {resumed_elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn cli_agent_timeout_is_per_invocation_in_parallel_and_seq() {
    let temp = TempDir::new("agent-timeout-per-invocation");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n(set :agent-timeout \"1s\")\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent slow)
(agent quick)
(agent after)
(parallel
  (run slow "s" :on-fail (log "slow timed out"))
  (run quick "q" :writes ("quick.txt")))
(run after "a" :writes ("after.txt"))
"#,
    )
    .unwrap();
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        r#"#!/bin/sh
case "$DFL_AGENT_NAME" in
  slow) sleep 30 ;;
  quick) printf quick > quick.txt ;;
  after) printf after > after.txt ;;
esac
"#,
    );
    let command = {
        let mut command = cli_run(&program, &temp.path, None, &config);
        command.arg("--agent-command").arg(shell_path(&stub));
        command
    };
    let (output, elapsed) = command_with_deadline(command, Duration::from_secs(8));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    assert_eq!(
        fs::read_to_string(temp.path.join("quick.txt")).unwrap(),
        "quick"
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("after.txt")).unwrap(),
        "after"
    );
    let run_dir = only_run_dir(&temp.path);
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(
        run_log.contains("agent 'slow' timed out after 1s"),
        "{run_log}"
    );
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"done\""), "{journal}");
}

#[cfg(unix)]
#[test]
fn cli_resume_rejects_redirected_journal_before_repair_or_lock_with_separate_logs() {
    for external in [true, false] {
        let temp = TempDir::new("resume-journal-redirect");
        let work = temp.path.join("work");
        fs::create_dir(&work).unwrap();
        let config = temp.path.join("init.dfl");
        let file = temp.path.join("workflow.dfl");
        fs::write(&config, "(dfl 1)\n").unwrap();
        fs::write(
            &file,
            "(dfl 1 :log-dir \"logs\")\n(shell \"test -f ready\")\n",
        )
        .unwrap();
        let logs = if external { &temp.path } else { &work }.join("logs");
        let first = cli_run(&file, &work, external.then_some(logs.as_path()), &config)
            .output()
            .unwrap();
        assert_eq!(first.status.code(), Some(1));
        let run = only_run_dir(&work);
        let id = run.file_name().unwrap().to_str().unwrap();
        let log = logs.join(id).join("run.jsonl");
        let before = fs::read(&log).unwrap();
        let copy = work.join("copy").join(id);
        fs::create_dir_all(&copy).unwrap();
        let mut bytes = fs::read(run.join("journal.jsonl")).unwrap();
        bytes.push(b'{');
        fs::write(copy.join("journal.jsonl"), &bytes).unwrap();
        fs::write(copy.join(".lock"), "unchanged").unwrap();
        fs::rename(&run, work.join("original")).unwrap();
        std::os::unix::fs::symlink(&copy, &run).unwrap();
        fs::write(work.join("ready"), "").unwrap();

        let result = cli_resume(id, &work).output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(
            stderr.contains("journal directory") && stderr.contains("original target"),
            "{stderr}"
        );
        assert_eq!(fs::read(copy.join("journal.jsonl")).unwrap(), bytes);
        assert_eq!(fs::read_to_string(copy.join(".lock")).unwrap(), "unchanged");
        assert_eq!(fs::read(log).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn cli_resume_rejects_invalid_journal_versions_before_retrying() {
    let temp = TempDir::new("resume-meta");
    let root = &temp.path;
    let config = root.join("init.dfl");
    let file = root.join("workflow.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        &file,
        "(dfl 1)\n(shell \"test -f ready && touch retried\")\n",
    )
    .unwrap();
    let first = cli_run(&file, root, None, &config).output().unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let run = only_run_dir(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    let journal = run.join("journal.jsonl");
    let original = fs::read_to_string(&journal).unwrap();
    fs::write(root.join("ready"), "").unwrap();

    for field in [
        r#""version":1.5,"#,
        r#""version":-1,"#,
        r#""version":"1","#,
        "",
        r#""version":2,"#,
    ] {
        let invalid = original.replacen(r#""version":1,"#, field, 1);
        fs::write(&journal, &invalid).unwrap();
        let result = cli_resume(id, root).output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && stderr.contains("version"),
            "{field:?}: {result:?}"
        );
        assert!(!root.join("retried").exists());
        assert_eq!(fs::read_to_string(&journal).unwrap(), invalid);
    }

    let legacy = original.replacen(r#","codex_tokens":null"#, "", 1);
    assert_ne!(legacy, original);
    fs::write(&journal, legacy).unwrap();
    let resumed = cli_resume(id, root).output().unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(root.join("retried").is_file());
}

#[cfg(unix)]
#[test]
fn cli_resume_rejects_misplaced_journal_before_repair_or_lock() {
    let temp = TempDir::new("misplaced");
    let config = temp.path.join("init.dfl");
    let file = temp.path.join("workflow.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(&file, "(dfl 1)\n(fail \"stop\")\n").unwrap();
    assert!(!cli_run(&file, &temp.path, None, &config)
        .output()
        .unwrap()
        .status
        .success());
    let original = only_run_dir(&temp.path);
    let id = original.file_name().unwrap().to_str().unwrap();
    let other = temp.path.join("other");
    let copy = other.join(".dfl/runs").join(id);
    fs::create_dir_all(&copy).unwrap();
    let mut bytes = fs::read(original.join("journal.jsonl")).unwrap();
    bytes.push(b'{');
    fs::write(copy.join("journal.jsonl"), &bytes).unwrap();
    fs::write(original.join(".lock"), "unchanged").unwrap();
    let result = cli_resume(id, &other).output().unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(copy.join("journal.jsonl")).unwrap(), bytes);
    assert!(!copy.join(".lock").exists());
    assert_eq!(
        fs::read_to_string(original.join(".lock")).unwrap(),
        "unchanged"
    );
}

#[test]
fn cli_resume_skips_completed_steps_and_retries_failed_step() {
    let temp = TempDir::new("resume-failed-step-agent's workspace");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent one)
(agent two)
(run one "one" :writes ("one.txt"))
(run two "two" :reads ("one.txt") :writes ("two.txt"))
"#,
    )
    .unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
if [ "$DFL_AGENT_NAME" = one ]; then
  printf one > one.txt
else
  if [ -f allow ]; then printf two > two.txt; else exit 4; fi
fi
"#,
            shell_path(&calls)
        ),
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"failed\""), "{journal}");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "one\ntwo\n");

    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path)
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    let events = parse_jsonl_stdout(&stdout);
    assert_eq!(events[0].str_field("type"), "run_resume");
    assert_eq!(events[0].str_field("run_id"), run_id);
    assert_eq!(events.last().unwrap().str_field("type"), "done");
    assert_eq!(events.last().unwrap().str_field("status"), "ok");
    // Step 1 was skipped; the retried step keeps its logical number 2.
    let starts: Vec<u64> = events
        .iter()
        .filter(|event| event.str_field("type") == "step_start")
        .map(|event| event.u64_field("step"))
        .collect();
    assert_eq!(starts, vec![2]);

    let calls_text = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        calls_text.lines().collect::<Vec<_>>(),
        vec!["one", "two", "two"]
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("two.txt")).unwrap(),
        "two"
    );
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(run_log.contains("\"type\":\"run_resume\""), "{run_log}");
    assert!(run_log.contains("\"step\":2"), "{run_log}");
    assert!(run_dir.join("logs/002-agent.jsonl").is_file());
    assert!(run_dir.join("logs/003-agent.jsonl").is_file());
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"done\""), "{journal}");

    let again = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already completed"));
}

#[cfg(unix)]
fn check_resume_run_log_tail(case: &str, tail: &[u8]) {
    let temp = TempDir::new(&format!("resume-run-log-{case}"));
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(shell "true")
(shell "test -f ready")"#,
    )
    .unwrap();
    let first = cli_run(&program, root, None, &config).output().unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let run = only_run_dir(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    let log = run.join("logs/run.jsonl");
    let original = fs::read_to_string(&log).unwrap();
    // Keep the second step_start as the last complete event, without its LF.
    let (prefix, _) = original.rsplit_once("\n{\"type\":\"step_end\",").unwrap();
    fs::write(&log, [prefix.as_bytes(), tail].concat()).unwrap();
    // Attempt 3 was reserved but never created a file or a complete event.
    fs::write(run.join(".log-attempts"), [0; 3]).unwrap();
    fs::write(root.join("ready"), "").unwrap();

    let resumed = cli_resume(id, root).output().unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    let repaired = fs::read_to_string(&log).unwrap();
    assert!(repaired.starts_with(&format!("{prefix}\n")), "{repaired}");
    let events = parse_jsonl_stdout(&repaired);
    let resume = &events[prefix.lines().count()];
    assert_eq!(resume.kind(), "run_resume");
    assert_eq!(resume.str_field("run_id"), id);
    let starts = events_of(&events, "step_start");
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[1].u64_field("step"), 2);
    assert_eq!(starts[2].u64_field("step"), 2);
    assert_eq!(
        starts[2].str_field("step_addr"),
        starts[1].str_field("step_addr")
    );
    let retry_log = run.join("logs/004-bash.stdout.log");
    assert_eq!(Path::new(starts[2].str_field("step_log")), retry_log);
    assert!(retry_log.is_file());
}

#[cfg(unix)]
#[test]
fn cli_resume_removes_incomplete_json_from_run_log() {
    check_resume_run_log_tail("json", b"\n{\"type\":\"step_end\",\"step\":");
}

#[cfg(unix)]
#[test]
fn cli_resume_recovers_step_numbers_before_split_utf8_in_run_log() {
    check_resume_run_log_tail("utf8", b"\n{\"type\":\"step_end\",\"error\":\"\xe2\x82");
}

#[cfg(unix)]
#[test]
fn cli_resume_separates_complete_run_log_event_without_final_lf() {
    check_resume_run_log_tail("no-lf", b"");
}

#[cfg(unix)]
#[test]
fn cli_resume_keeps_the_iteration_and_handler_step_after_missing_output() {
    let temp = TempDir::new("resume-missing-output-step");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent bad)
(agent repair)
(agent after)
(until (exists? "done") :max 2
  (run bad "try" :on-fail (run repair "fix" :writes ("fixed"))))
(run after "finish")
"#,
    )
    .unwrap();
    let agent = r#"printf '%s %s %s\n' "$DFL_AGENT_NAME" "$DFL_STEP" "${DFL_STEP_LOG##*/}" >> calls
case "$DFL_AGENT_NAME" in
  bad) rm -f fixed; exit 1 ;;
  repair)
    if [ ! -f seen ]; then touch seen fixed
    elif [ -f allow ]; then touch done fixed
    fi ;;
esac"#;
    let first = cli_run(&program, &temp.path, None, &config)
        .args(["--agent-command", agent])
        .output()
        .unwrap();
    let run_dir = only_run_dir(&temp.path);
    let id = run_dir.file_name().unwrap().to_str().unwrap();
    let retry = cli_resume(id, &temp.path).output().unwrap();
    for result in [&first, &retry] {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("did not create declared output"));
    }
    let text = String::from_utf8_lossy(&retry.stdout);
    assert!(text.contains("> step 4  repair  "), "{text}");
    assert!(text.contains("ok step 4  repair  "), "{text}");

    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(id, &temp.path)
        .args(["--output", "jsonl"])
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&resumed.stdout));
    for kind in ["step_start", "step_end"] {
        let steps: Vec<_> = events_of(&events, kind)
            .iter()
            .map(|e| (e.str_field("agent"), e.u64_field("step")))
            .collect();
        assert_eq!(steps, [("repair", 4), ("after", 5)]);
    }
    assert_eq!(
        fs::read_to_string(temp.path.join("calls")).unwrap(),
        "bad 1 001-agent.jsonl\nrepair 2 002-agent.jsonl\n\
         bad 3 003-agent.jsonl\nrepair 4 004-agent.jsonl\n\
         repair 4 005-agent.jsonl\nrepair 4 006-agent.jsonl\nafter 5 007-agent.jsonl\n"
    );
    let logs = run_dir.join("logs");
    let history = parse_jsonl_stdout(&fs::read_to_string(logs.join("run.jsonl")).unwrap());
    for kind in ["step_start", "step_end"] {
        let attempts = events_of(&history, kind);
        let steps: Vec<_> = attempts.iter().map(|e| e.u64_field("step")).collect();
        assert_eq!(steps, [1, 2, 3, 4, 4, 4, 5]);
        for (index, event) in attempts.iter().enumerate() {
            let path = logs.join(format!("{:03}-agent.jsonl", index + 1));
            assert_eq!(Path::new(event.str_field("step_log")), path);
            assert!(path.is_file());
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_resume_assigns_new_shell_and_script_steps_in_the_next_iteration() {
    let temp = TempDir::new("resume-command-steps");
    let root = &temp.path;
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(
        &program,
        r#"(dfl 1)
(until (exists? "done") :max 2
  (shell "echo shell $DFL_STEP >> calls; test -f allow-shell")
  (run-script "try.sh" :interpreter "/bin/sh"))"#,
    )
    .unwrap();
    fs::write(
        root.join("try.sh"),
        r#"echo script "$DFL_STEP" >> calls
[ -f allow-script ] || exit 1
if [ -f seen ]; then touch done; else touch seen; fi"#,
    )
    .unwrap();
    let first = cli_run(&program, root, None, &config).output().unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let run = only_run_dir(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    fs::write(root.join("allow-shell"), "").unwrap();
    let retry = cli_resume(id, root).output().unwrap();
    assert_eq!(retry.status.code(), Some(1), "{retry:?}");
    fs::write(root.join("allow-script"), "").unwrap();
    let resumed = cli_resume(id, root).output().unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "shell 1\nshell 1\nscript 2\nscript 2\nshell 3\nscript 4\n"
    );
    let history = parse_jsonl_stdout(&fs::read_to_string(run.join("logs/run.jsonl")).unwrap());
    let starts = events_of(&history, "step_start");
    assert_eq!(starts.len(), 6);
    for (first, retry, next) in [(0, 1, 4), (2, 3, 5)] {
        let addr = starts[first].str_field("step_addr");
        assert_eq!(addr, starts[retry].str_field("step_addr"));
        assert_eq!(
            starts[first].str_field("step_id"),
            starts[next].str_field("step_id")
        );
        assert_ne!(addr, starts[next].str_field("step_addr"));
    }
}

#[cfg(unix)]
#[test]
fn cli_resume_retains_the_lower_parallel_step_in_either_completion_order() {
    for last in [1, 2] {
        let temp = TempDir::new("resume-parallel-step");
        let config = temp.path.join("init.dfl");
        fs::write(&config, "(dfl 1)\n").unwrap();
        let program = temp.path.join("task.dfl");
        fs::write(
            &program,
            r#"(dfl 1)
(agent left)
(agent right)
(agent after)
(parallel (run left "left") (run right "right"))
(run after "finish")
"#,
        )
        .unwrap();
        // Fail step 1 regardless of thread scheduling. Wait for the sibling's
        // recorded end, not a fixed delay, to exercise both completion orders.
        let agent = r#"echo "$DFL_AGENT_NAME" >> "step-$DFL_STEP"
if [ -f allow ]; then exit 0; fi
if [ "$DFL_STEP" = "$LAST_STEP" ]; then
  n=0
  until grep -q '"type":"step_end"' "$DFL_RUN_LOG"; do
    n=$((n + 1)); [ "$n" -lt 500 ] || exit 9
    sleep 0.01
  done
fi
[ "$DFL_STEP" = 2 ]"#;
        let first = cli_run(&program, &temp.path, None, &config)
            .args(["--agent-command", agent, "--output", "jsonl"])
            .env("LAST_STEP", last.to_string())
            .output()
            .unwrap();
        assert_eq!(first.status.code(), Some(1), "{first:?}");
        let run_dir = only_run_dir(&temp.path);
        let history =
            parse_jsonl_stdout(&fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap());
        let ends = events_of(&history, "step_end");
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[1].u64_field("step"), last);
        for end in ends {
            assert_eq!(end.bool_field("ok"), end.u64_field("step") == 2);
        }
        let failed = fs::read_to_string(temp.path.join("step-1")).unwrap();
        let completed = fs::read_to_string(temp.path.join("step-2")).unwrap();
        assert_ne!(failed, completed);

        fs::write(temp.path.join("allow"), "").unwrap();
        let id = run_dir.file_name().unwrap().to_str().unwrap();
        let resumed = cli_resume(id, &temp.path)
            .args(["--output", "jsonl"])
            .output()
            .unwrap();
        assert!(resumed.status.success(), "{resumed:?}");
        let events = parse_jsonl_stdout(&String::from_utf8_lossy(&resumed.stdout));
        let starts: Vec<_> = events_of(&events, "step_start")
            .iter()
            .map(|e| (e.str_field("agent"), e.u64_field("step")))
            .collect();
        assert_eq!(starts, [(failed.trim(), 1), ("after", 3)], "last: {last}");
        assert_eq!(
            fs::read_to_string(temp.path.join("step-1")).unwrap(),
            failed.repeat(2)
        );
        assert_eq!(
            fs::read_to_string(temp.path.join("step-2")).unwrap(),
            completed
        );
        assert_eq!(
            fs::read_to_string(temp.path.join("step-3")).unwrap(),
            "after\n"
        );
    }
}

#[cfg(unix)]
fn interrupt_with_failed_step_end(root: &Path, mut cmd: Command) -> Command {
    let child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(wait_for(Duration::from_secs(5), || root
        .join("waiting")
        .exists()));

    // Block the next event append, leaving the resume journal writable.
    let run = only_run_dir(root);
    let log = run.join("logs/run.jsonl");
    let saved = run.join("logs/saved.jsonl");
    fs::rename(&log, &saved).unwrap();
    fs::create_dir(&log).unwrap();
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("run.jsonl"),
        "{out:?}"
    );
    let journal = fs::read_to_string(run.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"interrupted\""), "{journal}");
    assert!(
        !journal
            .lines()
            .any(|line| line.contains("\"type\":\"leaf\"") && line.contains("\"ok\":false")),
        "{journal}"
    );
    fs::remove_dir(&log).unwrap();
    fs::rename(saved, log).unwrap();
    cli_resume(run.file_name().unwrap().to_str().unwrap(), root)
}

#[cfg(unix)]
const LOG_FAILURE_STEPS: [&str; 3] = [
    r#"run worker "work""#,
    r#"shell "exec ./step.sh""#,
    r#"run-script "step.sh""#,
];

#[cfg(unix)]
fn step_end_command(root: &Path, step: &str, handler: &str) -> Command {
    let config = root.join("init.dfl");
    let program = root.join("task.dfl");
    fs::write(&config, "(dfl 1)").unwrap();
    fs::write(
        &program,
        format!("(dfl 1) (agent worker) ({step} {handler})"),
    )
    .unwrap();
    let mut cmd = cli_run(&program, root, None, &config);
    cmd.args(["--agent-command", "exec ./step.sh"]);
    cmd
}

#[cfg(unix)]
#[test]
fn cli_step_end_log_failure_does_not_turn_interrupt_into_handled_failure() {
    for step in LOG_FAILURE_STEPS {
        let temp = TempDir::new("interrupt-step-end");
        let root = &temp.path;
        write_executable(
            &root.join("step.sh"),
            r#"#!/bin/sh
echo primary >>calls
if [ ! -f waiting ]; then touch waiting; exec sleep 15; fi
"#,
        );
        let cmd = step_end_command(root, step, r#":on-fail (shell "echo fallback >>calls")"#);
        let mut resume = interrupt_with_failed_step_end(root, cmd);
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            "primary\n",
            "{step}"
        );
        let out = resume.output().unwrap();
        assert!(out.status.success(), "{step}: {out:?}");
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            "primary\nprimary\n",
            "{step}"
        );
    }
}

#[cfg(unix)]
#[test]
fn cli_step_end_log_failure_still_fails_uninterrupted_steps() {
    for (step, kind) in LOG_FAILURE_STEPS
        .into_iter()
        .zip(["step_end", "bash_end", "script_end"])
    {
        let temp = TempDir::new("failed-step-end");
        let root = &temp.path;
        write_executable(
            &root.join("step.sh"),
            "#!/bin/sh\nmv \"$DFL_RUN_LOG\" \"$DFL_RUN_LOG.saved\" && mkdir \"$DFL_RUN_LOG\"\n",
        );
        let mut cmd = step_end_command(root, step, "");
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{step}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("run.jsonl"),
            "{step}: {out:?}"
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("failed step 1  "), "{step}: {text}");
        assert!(
            text.contains("  steps 1  ok 0  failed 1  "),
            "{step}: {text}"
        );

        if kind == "step_end" {
            let pi = root.join("fake-pi");
            write_executable(
                &pi,
                r#"#!/bin/sh
printf '%s\n' '{"type":"session"}'
printf '%s\n' '{"type":"turn_end","message":{"usage":{"input":17}}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
exec ./step.sh
"#,
            );
            cmd.args(["--adapter", "pi", "--pi-command"]).arg(pi);
        }
        let out = cmd.args(["--output", "jsonl"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{step}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let events = parse_jsonl_stdout(&stdout);
        let ends = events_of(&events, kind);
        assert_eq!(ends.len(), 1, "{step}: {stdout}");
        let end = ends[0];
        assert!(!end.bool_field("ok"), "{step}: {stdout}");
        assert!(
            end.str_field("error").contains("run.jsonl"),
            "{step}: {stdout}"
        );
        if kind == "step_end" {
            let stats = events_of(&events, "stats");
            assert_eq!(stats.len(), 1, "{stdout}");
            assert_eq!(stats[0].u64_field("input_tokens"), 17);
        } else {
            assert_eq!(end.u64_field("exit_code"), 0);
        }
        let done = events.last().unwrap();
        assert_eq!(done.kind(), "done");
        assert_eq!(done.str_field("status"), "failed");
        assert_eq!(done.u64_field("steps"), 1);
        assert_eq!(done.u64_field("ok"), 0);
        assert_eq!(done.u64_field("failed"), 1);
    }
}

#[cfg(unix)]
#[test]
fn cli_resume_after_interrupt_replays_from_interrupted_step() {
    let temp = TempDir::new("resume-interrupt");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent one)
(agent two)
(run one "one" :writes ("one.txt"))
(run two "two" :writes ("two.txt"))
"#,
    )
    .unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
if [ "$DFL_AGENT_NAME" = one ]; then
  printf one > one.txt
else
  if [ -f fast ]; then
    printf two > two.txt
  else
    sleep 30
    printf two > two.txt
  fi
fi
"#,
            shell_path(&calls)
        ),
    );
    let mut child = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(
        wait_for(Duration::from_secs(5), || {
            fs::read_to_string(&calls)
                .map(|text| text.lines().any(|line| line == "two"))
                .unwrap_or(false)
        }),
        "second agent did not start"
    );
    std::thread::sleep(Duration::from_millis(100));
    let kill_output = Command::new("kill")
        .arg("-INT")
        .arg(pid.to_string())
        .output()
        .unwrap();
    assert!(kill_output.status.success());
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            panic!("dfl did not exit after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(130));
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"interrupted\""), "{journal}");
    let run_log = fs::read_to_string(run_dir.join("logs/run.jsonl")).unwrap();
    assert!(run_log.contains("interrupted"), "{run_log}");

    fs::write(temp.path.join("fast"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let calls_text = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        calls_text.lines().collect::<Vec<_>>(),
        vec!["one", "two", "two"]
    );
    assert_eq!(
        fs::read_to_string(temp.path.join("two.txt")).unwrap(),
        "two"
    );
}

#[cfg(unix)]
#[test]
fn for_in_reads_artifact_once_and_carries_sequential_outputs() {
    use run_isolation::{jsonl, read, workflow};

    let temp = TempDir::new("for-in-artifact");
    let root = &temp.path;
    fs::write(root.join("input"), r#"["A","\u0042","A",""]"#).unwrap();
    let mut cmd = workflow(
        root,
        "",
        r#"(shell "cp input \"$DFL_ARTIFACTS_DIR/tasks.json\"")
(for-in task (read-file (artifact "tasks.json"))
  (shell "rm -f \"$DFL_ARTIFACTS_DIR/tasks.json\"")
  (shell chain "printf '%s[%s]' \"$PREV\" \"$ITEM\""
    :env (("PREV" "{{output?:chain}}") ("ITEM" "{{task}}"))))
(shell "printf '%s' '{{output?:chain}}' > result")"#,
    );
    jsonl(&mut cmd, 0);
    assert_eq!(read(root.join("result")), "[A][B][A][]");
}

#[cfg(unix)]
#[test]
fn parallel_for_in_refills_slots_and_restores_indexed_nested_progress_on_resume() {
    use run_isolation::{jsonl, read, workflow};

    let temp = TempDir::new("for-in-resume");
    let root = &temp.path;
    fs::write(root.join("tasks"), r#"["A","B","B","C"]"#).unwrap();
    // A holds one slot until C finishes its work. Both B iterations must run
    // in the other slot, one at a time, before C can start. No batch barrier.
    let mut cmd = workflow(
        root,
        "",
        r#"(for-in task (read-file "tasks") :parallel 2
  (if (equal? (param "task") "A")
    (shell first "printf first; touch ready")
    (shell "until test -f ready; do sleep 0.02; done
            test -z '{{output?:item}}' || exit 1
            mkdir slot || exit 1
            if test '{{task}}' = C; then test \"$(cat B)\" = xyxy || exit 2; fi" :timeout "10s"))
  (for-in part ("x" "y")
    (if (and (equal? (param "task") "A") (equal? (param "part") "y"))
      (shell "until test -f finished; do sleep 0.02; done; test -f retry" :timeout "10s"))
    (shell item "printf '{{part}}' >> {{task}}; printf '{{task}}{{part}}'")
    (shell "test '{{output:item}}' = '{{task}}{{part}}'"))
  (if (not (equal? (param "task") "A"))
    (shell "rmdir slot && if test '{{task}}' = C; then touch finished; fi")))
(shell "printf '%s' '{{output?:first}}:{{output?:item}}' > result")"#,
    );
    jsonl(&mut cmd, 1);
    assert!(root.join("finished").exists());
    assert_eq!(read(root.join("A")), "x");
    assert_eq!(read(root.join("B")), "xyxy");
    assert_eq!(read(root.join("C")), "xy");
    assert!(!root.join("result").exists());
    fs::write(root.join("tasks"), "not JSON anymore").unwrap();
    fs::write(root.join("retry"), "").unwrap();
    let run = only_run_dir(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    jsonl(&mut cli_resume(id, root), 0);
    assert_eq!(read(root.join("A")), "xy");
    assert_eq!(read(root.join("B")), "xyxy");
    assert_eq!(read(root.join("C")), "xy");
    assert_eq!(read(root.join("result")), "first:Cy");
}

#[cfg(unix)]
#[test]
fn parallel_for_in_joins_started_work_stops_refill_and_reports_lowest_error_index() {
    let temp = TempDir::new("for-in-errors");
    let root = &temp.path;
    let output = run_isolation::workflow(
        root,
        "",
        r#"(for-in task ("first" "second" "queued") :parallel 2
  (if (equal? (param "task") "first")
    (seq
      (shell "touch ready; until grep -q '\"exit_code\":42' \"$DFL_RUN_LOG\"; do sleep 0.02; done; touch joined" :timeout "10s")
      (fail "lower index failed last"))
    (if (equal? (param "task") "second")
      (shell "until test -f ready; do sleep 0.02; done; exit 42" :timeout "10s")
      (shell "touch queued"))))"#,
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("lower index failed last"), "{stderr}");
    assert!(root.join("joined").exists());
    assert!(!root.join("queued").exists());
}

#[cfg(unix)]
#[test]
fn parallel_for_in_interrupt_takes_precedence_over_an_earlier_failure() {
    let temp = TempDir::new("for-in-interrupt");
    let root = &temp.path;
    let mut child = run_isolation::workflow(
        root,
        "",
        r#"(for-in task ("error" "blocked" "queued") :parallel 2
  (if (equal? (param "task") "error")
    (shell "until test -f ready; do sleep 0.02; done; exit 42" :timeout "10s")
    (if (equal? (param "task") "blocked")
      (shell "touch ready; sleep 30" :on-fail (shell "touch caught"))
      (shell "touch queued"))))"#,
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let failed = wait_for(Duration::from_secs(10), || {
        root.join("ready").exists()
            && fs::read_to_string(only_run_dir(root).join("logs/run.jsonl"))
                .is_ok_and(|log| log.contains("\"exit_code\":42"))
    });
    let signal = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .output()
        .unwrap();
    if !wait_for(Duration::from_secs(10), || {
        child.try_wait().unwrap().is_some()
    }) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("for-in did not stop after SIGINT");
    }
    assert!(failed, "first iteration never failed");
    assert!(signal.status.success(), "{signal:?}");
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert!(!root.join("caught").exists());
    assert!(!root.join("queued").exists());
    let journal = fs::read_to_string(only_run_dir(root).join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"status\":\"interrupted\""), "{journal}");
}

#[cfg(unix)]
#[test]
fn cli_resume_preserves_if_decisions_and_until_iterations() {
    let temp = TempDir::new("resume-control-flow");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent chosen)
(agent other)
(agent iter)
(agent finish)
(if (exists? "flag")
    (run chosen "c" :writes ("chosen.txt"))
    (run other "o" :writes ("other.txt")))
(until (exists? "done.txt") :max 2
  (run iter "i" :writes ("iter.txt"))
  (run finish "f" :writes ("finish.txt")))
"#,
    )
    .unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
case "$DFL_AGENT_NAME" in
  chosen) printf c > chosen.txt ;;
  other) printf o > other.txt ;;
  iter) printf i > iter.txt ;;
  finish)
    if [ -f allow ]; then printf f > finish.txt; printf done > done.txt
    else exit 5; fi ;;
esac
"#,
            shell_path(&calls)
        ),
    );
    fs::write(temp.path.join("flag"), "").unwrap();
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    fs::remove_file(temp.path.join("flag")).unwrap();
    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let calls_text = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        calls_text.lines().collect::<Vec<_>>(),
        vec!["chosen", "iter", "finish", "finish"]
    );
    assert!(temp.path.join("done.txt").is_file());
    assert!(!temp.path.join("other.txt").exists());
}

#[cfg(unix)]
#[test]
fn cli_resume_skips_completed_run_file_and_parallel_branches() {
    let temp = TempDir::new("resume-run-file-parallel");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"(dfl 1)
(agent c1)
(agent c2)
(run c1 "c1" :writes ("c1.txt"))
(run c2 "c2" :writes ("c2.txt"))
"#,
    )
    .unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent pa)
(agent pb)
(run-file "child.dfl")
(parallel (run pa "pa" :writes ("pa.txt")) (run pb "pb" :writes ("pb.txt")))
"#,
    )
    .unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
case "$DFL_AGENT_NAME" in
  c1) printf c1 > c1.txt ;;
  c2) printf c2 > c2.txt ;;
  pa) printf pa > pa.txt ;;
  pb)
    if [ -f allow ]; then printf pb > pb.txt; else exit 6; fi ;;
esac
"#,
            shell_path(&calls)
        ),
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let calls_text = fs::read_to_string(&calls).unwrap();
    let lines: Vec<&str> = calls_text.lines().collect();
    assert_eq!(lines.iter().filter(|line| **line == "c1").count(), 1);
    assert_eq!(lines.iter().filter(|line| **line == "c2").count(), 1);
    assert_eq!(lines.iter().filter(|line| **line == "pa").count(), 1);
    assert_eq!(lines.iter().filter(|line| **line == "pb").count(), 2);
    assert_eq!(lines.len(), 5, "unexpected calls: {lines:?}");
}

#[cfg(unix)]
#[test]
fn cli_resume_uses_header_workspace_locator_and_original_root_snapshot() {
    let temp = TempDir::new("resume-locator");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let workspace = temp.path.join("sub");
    fs::create_dir_all(&workspace).unwrap();
    let program = temp.path.join("task.dfl");
    let source = "(dfl 1 :workspace \"sub\")\n(agent one)\n(run one \"x\" :writes (\"out.txt\"))\n";
    fs::write(&program, source).unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
if [ -f allow ]; then printf ok > out.txt; else exit 7; fi
"#,
            shell_path(&calls)
        ),
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&workspace);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(temp
        .path
        .join(format!(".dfl/runs/{run_id}.locator"))
        .is_file());

    fs::write(&program, "(dfl 1) (return)").unwrap();
    fs::write(workspace.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(workspace.join("out.txt").is_file());

    let rejected = cli_resume(&run_id, &temp.path)
        .arg("--param")
        .arg("x=y")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("resume accepts only"));
}

#[cfg(unix)]
#[test]
fn cli_resume_does_not_retry_caught_on_fail_step() {
    let temp = TempDir::new("resume-on-fail");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent bad)
(agent fallback)
(agent after)
(run bad "bad" :writes ("bad.txt") :on-fail (run fallback "fb" :writes ("fb.txt")))
(run after "after" :writes ("after.txt"))
"#,
    )
    .unwrap();
    let calls = temp.path.join("calls.log");
    let stub = temp.path.join("agent.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> {}
case "$DFL_AGENT_NAME" in
  bad) exit 1 ;;
  fallback)
    if [ -f allow ]; then printf fb > fb.txt; else exit 2; fi ;;
  after) printf after > after.txt ;;
esac
"#,
            shell_path(&calls)
        ),
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    fs::write(temp.path.join("allow"), "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path)
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed_stdout = String::from_utf8_lossy(&resumed.stdout);
    let events = parse_jsonl_stdout(&resumed_stdout);
    let starts: Vec<u64> = events
        .iter()
        .filter(|event| event.str_field("type") == "step_start")
        .map(|event| event.u64_field("step"))
        .collect();
    assert_eq!(starts, vec![2, 3]);
    let calls_text = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        calls_text.lines().collect::<Vec<_>>(),
        vec!["bad", "fallback", "fallback", "after"]
    );
    assert!(temp.path.join("fb.txt").is_file());
    assert!(temp.path.join("after.txt").is_file());
    assert!(!temp.path.join("bad.txt").exists());
}

#[cfg(unix)]
#[test]
fn cli_resume_restores_agent_outputs_for_later_prompts() {
    let temp = TempDir::new("resume-agent-output");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"(dfl 1)
(agent one :tools ())
(agent two :tools ())
(run draft one "make" :writes ("one.txt"))
(run two "use {{output:draft}}" :writes ("two.txt"))
"#,
    )
    .unwrap();
    let prompts = temp.path.join("prompts.log");
    let stub = temp.path.join("fake-pi");
    let allow = temp.path.join("allow");
    let script = r#"#!/bin/sh
printf '%s|%s\n' "$DFL_AGENT_NAME" "$DFL_AGENT_PROMPT" >> "__PROMPTS__"
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
if [ "$DFL_AGENT_NAME" = one ]; then
  printf one > one.txt
else
  if [ ! -f "__ALLOW__" ]; then exit 1; fi
  printf two > two.txt
fi
"#
    .replace("__PROMPTS__", &prompts.display().to_string())
    .replace("__ALLOW__", &allow.display().to_string());
    write_executable(&stub, &script);
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--pi-command")
        .arg(&stub)
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    fs::write(&allow, "").unwrap();
    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let prompts_text = fs::read_to_string(&prompts).unwrap();
    assert_eq!(
        prompts_text.lines().collect::<Vec<_>>(),
        vec!["one|make", "two|use hello", "two|use hello"]
    );
    assert!(temp.path.join("two.txt").is_file());
}

#[test]
fn run_file_return_value_is_available_to_parent() {
    let temp = TempDir::new("run-file-return-value");
    fs::write(temp.path.join("grand.dfl"), "(dfl 1)\n(return \"deep\")\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent writer)
            (run-file inner "grand.dfl")
            (run writer "write")
            (return (concat "[" (output "inner") ":" (output "writer") "]"))
        "#,
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "got {{output:result}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    let prompts = runner.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0], ("writer".into(), "write".into()));
    assert_eq!(
        prompts[1],
        ("reporter".into(), "got [deep:hello output]".into())
    );
}

#[test]
fn run_file_early_return_skips_remaining_statements() {
    let temp = TempDir::new("run-file-return-early");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (return "early")
            (agent writer)
            (run writer "never")
        "#,
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "{{output:result}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![("reporter".to_string(), "early".to_string())]
    );
}

#[test]
fn run_file_without_return_is_success_without_output() {
    let temp = TempDir::new("run-file-no-return");
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent writer)\n(run writer \"x\")\n",
    )
    .unwrap();
    let optional = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "pre{{output?:result}}post")
    "#;
    let program = dfl::check_source(optional).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![
            ("writer".to_string(), "x".to_string()),
            ("reporter".to_string(), "prepost".to_string())
        ]
    );

    let required = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "{{output:result}}")
    "#;
    let program = dfl::check_source(required).unwrap();
    let mut runner = TextOutputRunner::new();
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("no output yet"), "{}", err.message);

    fs::write(temp.path.join("child.dfl"), "(dfl 1)\n(return \"   \")\n").unwrap();
    let program = dfl::check_source(optional).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![("reporter".to_string(), "prepost".to_string())]
    );
}

#[test]
fn return_template_error_points_to_the_nested_artifact() {
    let source = r#"
        (dfl 1 :params ((topic)))
        (return (concat (param "topic") (read-file (artifact "{{topic}}.md"))))
    "#;
    let err = dfl::check_source(source).unwrap_err();
    assert_eq!(err.phase, dfl::Phase::Validate);
    assert!(
        err.message.contains("return: templates are not expanded"),
        "{err}"
    );
    let span = err.span.unwrap();
    assert_eq!(
        &source[span.start..span.end],
        r#"(artifact "{{topic}}.md")"#
    );
}

#[test]
fn return_accepts_literal_artifact_paths_and_explicit_references() {
    dfl::check_source(
        r#"
            (dfl 1 :params ((topic)))
            (agent writer)
            (run writer "write")
            (if (exists? (artifact "{{topic}}.md")) (return (artifact "report.md")))
            (return (concat (artifact "{{not a name}}-{{open.md")
                            (param "topic") (output "writer")))
        "#,
    )
    .unwrap();
}

#[test]
fn run_file_return_expression_reads_file() {
    let temp = TempDir::new("run-file-return-read-file");
    fs::write(temp.path.join("data.txt"), "file content\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(return (read-file \"data.txt\"))\n",
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "{{output:result}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![("reporter".to_string(), "file content\n".to_string())]
    );
}

struct ReturnLoopRunner {
    calls: AtomicUsize,
    prompts: Mutex<Vec<String>>,
    remove_second: bool,
}

impl AgentRunner for ReturnLoopRunner {
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        match agent.name.as_str() {
            "a" => {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    fs::write(workspace.join("val.txt"), "first").unwrap();
                } else if self.remove_second {
                    let _ = fs::remove_file(workspace.join("val.txt"));
                } else {
                    fs::write(workspace.join("val.txt"), "").unwrap();
                }
                Ok(None)
            }
            "b" => {
                self.prompts.lock().unwrap().push(agent.prompt.clone());
                Ok(None)
            }
            other => panic!("unexpected agent: {other}"),
        }
    }
}

#[test]
fn run_file_empty_return_removes_previous_output() {
    let temp = TempDir::new("run-file-return-empty-clears");
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent a)\n(run a \"x\")\n(return (read-file \"val.txt\"))\n",
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (until (exists? "never") :max 2 :on-limit (log "limit")
          (run-file result "child.dfl"))
        (agent b)
        (run b "x{{output?:result}}y")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = ReturnLoopRunner {
        calls: AtomicUsize::new(0),
        prompts: Mutex::new(Vec::new()),
        remove_second: false,
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["xy".to_string()]);
}

#[test]
fn failed_run_file_preserves_previous_output() {
    let temp = TempDir::new("run-file-return-failure-preserves");
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(agent a)\n(run a \"x\")\n(return (read-file \"val.txt\"))\n",
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (until (exists? "never") :max 2 :on-limit (log "limit")
          (run-file result "child.dfl" :on-fail (log "caught"))
          (shell seen "printf '%s' '[{{output?:result}}]'"))
        (agent b)
        (run b "{{output:seen}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = ReturnLoopRunner {
        calls: AtomicUsize::new(0),
        prompts: Mutex::new(Vec::new()),
        remove_second: true,
    };
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    assert_eq!(*runner.prompts.lock().unwrap(), vec!["[first]".to_string()]);
}

#[cfg(unix)]
#[test]
fn cli_return_console_and_jsonl_output() {
    let temp = TempDir::new("return-console");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(return \"hello world\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file result \"child.dfl\")\n").unwrap();
    let logs = temp.path.join("logs");
    let text = cli_run(&parent, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .output()
        .unwrap();
    assert!(
        text.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "-> run-file result child.dfl  depth 1"),
        "{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "  <- return hello world"),
        "{stdout}"
    );

    let jsonl = cli_run(&parent, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        jsonl.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&jsonl.stderr)
    );
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&jsonl.stdout));
    let run_files = events_of(&events, "run_file");
    assert_eq!(run_files.len(), 1);
    assert_eq!(run_files[0].str_field("name"), "result");
    assert_eq!(run_files[0].str_field("target"), "child.dfl");
    let returns = events_of(&events, "return");
    assert_eq!(returns.len(), 1);
    assert_eq!(returns[0].str_field("text"), "hello world");

    let unnamed = temp.path.join("unnamed.dfl");
    fs::write(&unnamed, "(dfl 1)\n(run-file \"child.dfl\")\n").unwrap();
    let unnamed_jsonl = cli_run(&unnamed, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        unnamed_jsonl.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&unnamed_jsonl.stderr)
    );
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&unnamed_jsonl.stdout));
    let run_files = events_of(&events, "run_file");
    assert_eq!(run_files.len(), 1);
    assert!(matches!(run_files[0].get("name"), Some(TestJson::Null)));
    let returns = events_of(&events, "return");
    assert_eq!(returns.len(), 1);
    assert_eq!(returns[0].str_field("text"), "hello world");

    let long = "é".repeat(200);
    fs::write(
        temp.path.join("child.dfl"),
        format!("(dfl 1)\n(return \"{long}\\n**end**\\t\\0\")\n"),
    )
    .unwrap();
    let plain = cli_run(&parent, &temp.path, Some(&logs), &config)
        .output()
        .unwrap();
    assert!(plain.status.success());
    let stdout = String::from_utf8_lossy(&plain.stdout);
    assert!(
        stdout.contains(&format!("  <- return {long}\\n**end**\\t\\u{{0}}\n")),
        "{stdout}"
    );

    fs::write(temp.path.join("child.dfl"), "(dfl 1)\n(return)\n").unwrap();
    let empty = cli_run(&parent, &temp.path, Some(&logs), &config)
        .arg("--agent-command")
        .arg(":")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(empty.status.success());
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&empty.stdout));
    let returns = events_of(&events, "return");
    assert_eq!(returns.len(), 1);
    assert!(matches!(returns[0].get("text"), Some(TestJson::Null)));
}

#[cfg(unix)]
#[test]
fn cli_resume_restores_named_run_file_return_output() {
    let temp = TempDir::new("resume-run-file-return");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(return \"returned value\")\n",
    )
    .unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        r#"
            (dfl 1)
            (run-file result "child.dfl")
            (agent gate)
            (run gate "gate")
            (shell "printf '%s' \"{{output:result}}\" > final.txt")
        "#,
    )
    .unwrap();
    let stub = temp.path.join("gate.sh");
    write_executable(
        &stub,
        "#!/bin/sh\nif [ -f passed ]; then exit 0; else touch passed; exit 1; fi\n",
    );
    let first = cli_run(&program, &temp.path, None, &config)
        .arg("--agent-command")
        .arg(shell_path(&stub))
        .output()
        .unwrap();
    assert!(!first.status.success());
    let run_dir = only_run_dir(&temp.path);
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let journal = fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    assert!(
        journal.contains("\"output\":\"returned value\""),
        "{journal}"
    );

    let resumed = cli_resume(&run_id, &temp.path).output().unwrap();
    assert!(
        resumed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(!stdout.contains("-> run-file"), "{stdout}");
    assert!(!stdout.contains("<- return"), "{stdout}");
    assert_eq!(
        fs::read_to_string(temp.path.join("final.txt")).unwrap(),
        "returned value"
    );
}

#[test]
fn return_inside_until_stops_loop_and_program() {
    let temp = TempDir::new("return-until");
    let source = r#"
        (dfl 1)
        (agent a)
        (agent b)
        (until (exists? "never") :max 3 :on-limit (log "limit")
          (run a "a")
          (return "done"))
        (run b "b")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![("a".to_string(), "a".to_string())]
    );
}

#[cfg(unix)]
#[test]
fn return_in_on_fail_fallback_returns_to_parent() {
    let temp = TempDir::new("return-on-fail");
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (shell "false" :on-fail (return "fallback"))
            (agent writer)
            (run writer "never")
        "#,
    )
    .unwrap();
    let source = r#"
        (dfl 1)
        (run-file result "child.dfl")
        (agent reporter)
        (run reporter "{{output:result}}")
    "#;
    let program = dfl::check_source(source).unwrap();
    let mut runner = TextOutputRunner::new();
    run_program(&program, &temp.path, &mut runner).unwrap();
    assert_eq!(
        *runner.prompts.lock().unwrap(),
        vec![("reporter".to_string(), "fallback".to_string())]
    );
}

#[cfg(unix)]
#[test]
fn dry_run_returns_placeholder_and_stops_program() {
    let temp = TempDir::new("dry-run-return");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    fs::write(
        temp.path.join("child.dfl"),
        r#"
            (dfl 1)
            (agent a)
            (run a "x")
            (return (output "a"))
            (agent b)
            (run b "never")
        "#,
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file result \"child.dfl\")\n").unwrap();
    let text = cli_run(&parent, &temp.path, None, &config)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(
        text.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("-> run-file result child.dfl  depth 1"),
        "{stdout}"
    );
    assert!(stdout.contains("<- return <output:a>"), "{stdout}");
    assert!(!stdout.contains("  b  "), "{stdout}");
    assert!(!stdout.contains("never"), "{stdout}");

    let jsonl = cli_run(&parent, &temp.path, None, &config)
        .arg("--dry-run")
        .arg("--output")
        .arg("jsonl")
        .output()
        .unwrap();
    assert!(
        jsonl.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&jsonl.stderr)
    );
    let events = parse_jsonl_stdout(&String::from_utf8_lossy(&jsonl.stdout));
    let run_files = events_of(&events, "run_file");
    assert_eq!(run_files.len(), 1);
    assert_eq!(run_files[0].str_field("name"), "result");
    let returns = events_of(&events, "return");
    assert_eq!(returns.len(), 1);
    assert_eq!(returns[0].str_field("text"), "<output:a>");
    let dry_runs = events_of(&events, "dry_run");
    assert_eq!(dry_runs.len(), 1);
    assert_eq!(dry_runs[0].str_field("agent"), "a");
}

#[test]
fn param_expression_reads_defaults_and_provided_values() {
    let temp = TempDir::new("param-expression");
    let program = parse_program(
        r#"
        (dfl 1 :params ((mode :default "fast") (target)))
        (if (equal? (param "mode") "fast")
          (log "default mode")
          (fail "expected default mode"))
        (if (starts-with? (param "target") "api-")
          (log "target ok")
          (fail "bad target"))
        "#,
    )
    .unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("target".to_string(), "api-v1".to_string());
    let mut runner = EmptyRunner;
    dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params).unwrap();

    params.insert("mode".to_string(), "slow".to_string());
    let err = dfl::interp::run_program_with_params(&program, &temp.path, &mut runner, &params)
        .unwrap_err();
    assert_eq!(err.message, "expected default mode");
}

#[test]
fn param_expression_open_mode_and_missing_values() {
    let temp = TempDir::new("param-open");
    let missing =
        parse_program("(dfl 1)\n(if (equal? (param \"missing\") \"x\") (log \"yes\"))\n").unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&missing, &temp.path, &mut runner).unwrap_err();
    assert!(
        err.message.contains("was not provided") && err.message.contains("missing"),
        "{}",
        err.message
    );

    let prompt =
        parse_program("(dfl 1)\n(if (equal? (param \"prompt\") \"x\") (log \"yes\"))\n").unwrap();
    let err = run_program(&prompt, &temp.path, &mut runner).unwrap_err();
    assert!(err.message.contains("--prompt"), "{}", err.message);

    let ok = parse_program(
        r#"
        (dfl 1)
        (if (equal? (param "mode") "fast")
          (log "ok")
          (fail "bad mode"))
        "#,
    )
    .unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("mode".to_string(), "fast".to_string());
    dfl::interp::run_program_with_params(&ok, &temp.path, &mut runner, &params).unwrap();
}

#[test]
fn fail_aborts_and_propagates_from_child_run_file() {
    let temp = TempDir::new("fail-runtime");
    let program =
        parse_program("(dfl 1)\n(log \"before\")\n(fail \"stop here\")\n(log \"after\")\n")
            .unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&program, &temp.path, &mut runner).unwrap_err();
    assert_eq!(err.message, "stop here");

    fs::write(
        temp.path.join("child.dfl"),
        "(dfl 1)\n(fail \"child refused\")\n",
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(
        &parent,
        "(dfl 1)\n(run-file \"child.dfl\" :on-fail (log \"caught child\"))\n(log \"continued\")\n",
    )
    .unwrap();
    let parent_program = parse_program(&fs::read_to_string(&parent).unwrap()).unwrap();
    run_program_from_file(&parent_program, &temp.path, &mut runner, None, &parent).unwrap();

    fs::write(&parent, "(dfl 1)\n(run-file \"child.dfl\")\n").unwrap();
    let parent_program = parse_program(&fs::read_to_string(&parent).unwrap()).unwrap();
    let err =
        run_program_from_file(&parent_program, &temp.path, &mut runner, None, &parent).unwrap_err();
    assert!(err.message.contains("child refused"), "{}", err.message);
}

#[test]
fn fail_message_is_literal_and_dry_run_fails_when_reached() {
    let temp = TempDir::new("fail-literal");
    let literal = dfl::check_source("(dfl 1 :params ())\n(fail \"literal {{name}}\")\n").unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&literal, &temp.path, &mut runner).unwrap_err();
    assert_eq!(err.message, "literal {{name}}");

    let dry =
        dfl::check_source("(dfl 1)\n(if (exists? \"absent\") (log \"x\") (fail \"dry stop\"))\n")
            .unwrap();
    let mut dry_runner = DryRunRunner::default();
    let err = run_program(&dry, &temp.path, &mut dry_runner).unwrap_err();
    assert_eq!(err.message, "dry stop");
}

#[test]
fn cli_fail_reports_explicit_message() {
    let temp = TempDir::new("cli-fail");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(&program, "(dfl 1)\n(fail \"explicit stop\")\n").unwrap();
    let output = cli_run(&program, &temp.path, None, &config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("explicit stop"), "stderr: {stderr}");
}

#[test]
fn param_expression_supports_empty_values_and_child_scopes() {
    let temp = TempDir::new("param-empty-child");
    let empty = dfl::check_source(
        r#"
        (dfl 1 :params ((empty)))
        (if (equal? (param "empty") "")
          (log "empty ok")
          (fail "not empty"))
        "#,
    )
    .unwrap();
    let mut params = dfl::ast::Params::new();
    params.insert("empty".to_string(), String::new());
    let mut runner = EmptyRunner;
    dfl::interp::run_program_with_params(&empty, &temp.path, &mut runner, &params).unwrap();

    fs::write(
        temp.path.join("child.dfl"),
        r#"
        (dfl 1 :params ((mode :default "child-default")))
        (if (equal? (param "mode") "from-parent")
          (return (concat "child:" (param "mode")))
          (fail "wrong child param"))
        "#,
    )
    .unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(
        &parent,
        r#"
        (dfl 1)
        (run-file result "child.dfl" :mode "from-parent")
        (if (equal? (output "result") "child:from-parent")
          (log "child ok")
          (fail "bad child output"))
        "#,
    )
    .unwrap();
    let parent_program = parse_program(&fs::read_to_string(&parent).unwrap()).unwrap();
    run_program_from_file(&parent_program, &temp.path, &mut runner, None, &parent).unwrap();
}

#[test]
fn fail_in_parallel_and_in_on_fail_fallback_is_fatal() {
    let temp = TempDir::new("fail-parallel-fallback");
    let parallel = dfl::check_source(
        r#"
        (dfl 1)
        (parallel (fail "branch stop") (log "other branch"))
        "#,
    )
    .unwrap();
    let mut runner = EmptyRunner;
    let err = run_program(&parallel, &temp.path, &mut runner).unwrap_err();
    assert_eq!(err.message, "branch stop");

    let fallback = dfl::check_source(
        r#"
        (dfl 1)
        (agent a)
        (run a "x" :writes ("out.md") :on-fail (fail "fallback stop"))
        "#,
    )
    .unwrap();
    let err = run_program(&fallback, &temp.path, &mut runner).unwrap_err();
    assert_eq!(err.message, "fallback stop");
}

#[cfg(unix)]
fn cli_exec(program: &Path, workspace: &Path, config: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dfl"));
    command
        .arg("exec")
        .arg(program)
        .arg("--workspace")
        .arg(workspace)
        .arg("--config")
        .arg(config);
    for key in [
        "DFL_ADAPTER",
        "DFL_PI_CMD",
        "DFL_AGENT_CMD",
        "DFL_LOG_DIR",
        "PI_BIN",
    ] {
        command.env_remove(key);
    }
    command
}

#[cfg(unix)]
// Run the shipped workflows, including their Bash gates. Each row supplies the
// check exit status and the independent review for one complete attempt.
fn run_patch_workflows(name: &str, attempts: &[(i32, &str)], expected_error: Option<&str>) {
    for workflow in ["implement-feature.dfl", "fix-bug.dfl"] {
        run_patch_workflow(workflow, name, attempts, expected_error);
    }
}

#[cfg(unix)]
fn run_patch_workflow(
    workflow: &str,
    name: &str,
    attempts: &[(i32, &str)],
    expected_error: Option<&str>,
) {
    let name = format!("{workflow}-{name}");
    let temp = TempDir::new(&name);
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let round = "developer\ncheck\nreviewer\n";
    let (request, calls) = match workflow {
        "implement-feature.dfl" => (
            "task=Test the workflow",
            format!("researcher\nplanner\n{round}").repeat(attempts.len()),
        ),
        "fix-bug.dfl" => (
            "bug=Test the workflow",
            format!("investigator\n{}", round.repeat(attempts.len())),
        ),
        _ => unreachable!(),
    };
    let workflow = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/workflows")
        .join(workflow);
    for (i, (status, verdict)) in attempts.iter().enumerate() {
        fs::write(
            temp.path.join(format!("attempt-{i}")),
            format!("{status} {verdict}\n"),
        )
        .unwrap();
    }
    fs::write(temp.path.join("attempt"), "0\n").unwrap();
    fs::write(
        temp.path.join("check.sh"),
        r#"set -eu
read -r n < attempt
echo check >> calls
read -r status verdict < "attempt-$n"
if [ "$status" = 0 ]; then result=PASS; else result=FAIL; fi
echo "$verdict $result" > verdict
echo "$((n + 1))" > attempt
exit "$status"
"#,
    )
    .unwrap();
    let agent = r#"set -eu
echo "$DFL_AGENT_NAME" >> calls
case "$DFL_AGENT_NAME" in
    investigator) echo CONFIRMED > "$DFL_AGENT_WRITES" ;;
    researcher|planner|developer) echo "$DFL_AGENT_NAME" > "$DFL_AGENT_WRITES" ;;
    reviewer)
        read -r verdict result < verdict
        case "$DFL_AGENT_PROMPT" in *"Result: $result"*) ;; *) exit 1 ;; esac
        case "$verdict" in
            MISSING) exit 0 ;;
            UNMARKED) echo APPROVED > "$DFL_AGENT_WRITES" ;;
            *) printf '%s' "$DFL_STEP_LOG" > review-log
               printf '%s\nReview attempt: %s\n' "$verdict" "$DFL_STEP_LOG" > "$DFL_AGENT_WRITES" ;;
        esac ;;
    *) exit 1 ;;
esac"#;
    let output = cli_exec(&workflow, &temp.path, &config)
        .args(["--param", request, "--param", "check=sh check.sh"])
        .arg("--agent-command")
        .arg(agent)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if let Some(message) = expected_error {
        assert_eq!(output.status.code(), Some(1), "{name}: {stderr}");
        assert!(stderr.contains(message), "{name}: {stderr}");
        assert!(output.stdout.is_empty(), "{name}: {:?}", output.stdout);
    } else {
        assert!(output.status.success(), "{name}: {stderr}");
        let log = fs::read_to_string(temp.path.join("review-log")).unwrap();
        let expected = format!("APPROVED\nReview attempt: {log}\n");
        assert_eq!(output.stdout, expected.as_bytes(), "{name}");
    }
    assert_eq!(
        fs::read_to_string(temp.path.join("calls")).unwrap(),
        calls,
        "{name}: {stderr}"
    );
}

#[test]
fn patch_workflows_require_both_gates_on_the_same_attempt() {
    run_patch_workflows("first", &[(0, "APPROVED")], None);
    run_patch_workflows(
        "retry",
        &[(1, "APPROVED"), (0, "REVISE"), (0, "APPROVED")],
        None,
    );
    run_patch_workflows(
        "limit",
        &[(0, "REVISE"); 3],
        Some("Three attempts exhausted"),
    );
}

#[test]
fn patch_workflows_stop_on_blocked_invalid_or_missing_review() {
    run_patch_workflows("blocked", &[(0, "BLOCKED")], Some("Verification blocked"));
    run_patch_workflows("invalid", &[(0, "UNKNOWN")], Some("Invalid review verdict"));
    run_patch_workflows(
        "unmarked",
        &[(0, "UNMARKED")],
        Some("Missing or stale review attempt"),
    );
    // The previous approval must not survive a missing review on the retry.
    run_patch_workflows(
        "missing",
        &[(1, "APPROVED"), (0, "MISSING")],
        Some("did not create declared output"),
    );
}

#[cfg(unix)]
fn resume_patch_review(workflow: &str, request: &str, fresh: bool) {
    use run_isolation::{jsonl, read, repo};

    let temp = repo(&format!("resume-{workflow}-{fresh}"));
    let root = &temp.path;
    let config = root.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/workflows")
        .join(workflow);
    // The logical step can repeat on resume, but each invocation gets its own log.
    let agent = r#"set -eu
case "$DFL_AGENT_NAME" in
    investigator) echo CONFIRMED > "$DFL_AGENT_WRITES" ;;
    researcher|planner) echo "$DFL_AGENT_NAME" > "$DFL_AGENT_WRITES" ;;
    developer) echo patch >> result; echo changes > "$DFL_AGENT_WRITES" ;;
    reviewer)
        if [ "$TEST_REVIEW" = missing ]; then exit 0; fi
        printf 'APPROVED\nReview attempt: %s\n' "$DFL_STEP_LOG" > "$DFL_ARTIFACTS_DIR/review.md"
        if [ "$TEST_REVIEW" = interrupt ]; then
            touch "$TEST_READY"
            exec sleep 20
        fi ;;
    *) exit 1 ;;
esac"#;
    let ready = root.join("review-ready");
    let mut child = cli_run(&source, root, None, &config)
        .args([
            "--auto-apply",
            "--param",
            request,
            "--param",
            "check=echo checked >> result",
        ])
        .arg("--agent-command")
        .arg(agent)
        .env("TEST_REVIEW", "interrupt")
        .env("TEST_READY", &ready)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || ready.exists()),
        "{workflow}"
    );
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());
    assert_eq!(child.wait().unwrap().code(), Some(130), "{workflow}");
    let run = only_run_dir(root);
    let review = run.join("artifacts/review.md");
    let interrupted = read(&review);
    assert!(interrupted.starts_with("APPROVED\n"));
    assert!(!root.join("result").exists());

    // Log retention must not let a resumed reviewer reuse the interrupted approval.
    let marker = "APPROVED\nReview attempt: ";
    let log = Path::new(interrupted.strip_prefix(marker).unwrap().trim_end());
    if fresh {
        fs::remove_dir_all(run.join("logs")).unwrap();
    } else {
        fs::remove_file(log).unwrap();
        fs::remove_file(log.with_extension("stderr.log")).unwrap();
        fs::remove_file(run.join("logs/run.jsonl")).unwrap();
    }

    let mut resume = cli_resume(run.file_name().unwrap().to_str().unwrap(), root);
    resume.env("TEST_REVIEW", if fresh { "fresh" } else { "missing" });
    let events = jsonl(&mut resume, if fresh { 0 } else { 1 });
    let agents = events_of(&events, "step_start");
    assert_eq!(agents.len(), 1, "{workflow}");
    assert_eq!(agents[0].str_field("agent"), "reviewer");
    assert_eq!(read(run.join("workspace/result")), "patch\nchecked\n");
    if fresh {
        let previous = log.file_name().unwrap().to_str().unwrap();
        let (prefix, _) = previous.split_once('-').unwrap();
        let number = prefix.parse::<usize>().unwrap();
        let next = log.with_file_name(format!("{:03}-agent.jsonl", number + 1));
        assert_eq!(read(&review), format!("{marker}{}\n", next.display()));
        assert_eq!(events_of(&events, "apply_done").len(), 1);
        assert_eq!(read(root.join("result")), "patch\nchecked\n");
    } else {
        assert_eq!(events_of(&events, "done")[0].str_field("status"), "failed");
        assert!(events_of(&events, "apply_start").is_empty());
        assert!(!root.join("result").exists());
    }
}

#[cfg(unix)]
#[test]
fn feature_resume_requires_a_new_review_before_auto_apply() {
    for fresh in [false, true] {
        resume_patch_review("implement-feature.dfl", "task=Test the feature", fresh);
    }
}

#[cfg(unix)]
#[test]
fn bug_fix_resume_requires_a_new_review_before_auto_apply() {
    for fresh in [false, true] {
        resume_patch_review("fix-bug.dfl", "bug=Test the fix", fresh);
    }
}

#[test]
fn cli_exec_prints_only_return_value() {
    let temp = TempDir::new("exec-return");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(log \"noise\")\n(shell \"echo bash-noise\")\n(return \"script-result\")\n",
    )
    .unwrap();
    let output = cli_exec(&program, &temp.path, &config).output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "script-result\n");
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let runs = temp.path.join(".dfl/runs");
    let run_dirs: Vec<PathBuf> = fs::read_dir(&runs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(run_dirs.len(), 1, "{run_dirs:?}");
    assert!(
        !run_dirs[0].join("journal.jsonl").exists(),
        "exec must not create a resumable journal"
    );
    assert!(!run_dirs[0].join(".lock").exists());
    assert!(
        run_dirs[0].join("logs/run.jsonl").exists(),
        "exec must still write run logs"
    );

    let multiline = temp.path.join("multiline.dfl");
    fs::write(&multiline, "(dfl 1)\n(return \"line1\\nline2\\n\")\n").unwrap();
    let output = cli_exec(&multiline, &temp.path, &config).output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "line1\nline2\n");

    for (name, source) in [
        ("empty-return.dfl", "(dfl 1)\n(return)\n"),
        ("blank-return.dfl", "(dfl 1)\n(return \"   \")\n"),
        ("no-return.dfl", "(dfl 1)\n(log \"only log\")\n"),
    ] {
        let path = temp.path.join(name);
        fs::write(&path, source).unwrap();
        let output = cli_exec(&path, &temp.path, &config).output().unwrap();
        assert!(output.status.success(), "{name}");
        assert!(output.stdout.is_empty(), "{name}: {:?}", output.stdout);
    }

    let child = temp.path.join("child.dfl");
    fs::write(&child, "(dfl 1)\n(return \"child\")\n").unwrap();
    let parent = temp.path.join("parent.dfl");
    fs::write(&parent, "(dfl 1)\n(run-file \"child.dfl\")\n").unwrap();
    let output = cli_exec(&parent, &temp.path, &config).output().unwrap();
    assert!(output.status.success());
    assert!(
        output.stdout.is_empty(),
        "child return must not leak: {:?}",
        output.stdout
    );

    let sub = temp.path.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let nested = temp.path.join("nested.dfl");
    fs::write(&nested, "(dfl 1 :workspace \"sub\")\n(return \"in-sub\")\n").unwrap();
    let output = cli_exec(&nested, &temp.path, &config).output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "in-sub\n");
    let base_runs = temp.path.join(".dfl/runs");
    let has_locator = base_runs.exists()
        && fs::read_dir(&base_runs).unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .to_string_lossy()
                .ends_with(".locator")
        });
    assert!(!has_locator, "exec must not write a run locator");
    let sub_runs: Vec<PathBuf> = fs::read_dir(sub.join(".dfl/runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(sub_runs.len(), 1, "{sub_runs:?}");
    assert!(!sub_runs[0].join("journal.jsonl").exists());
    assert!(!sub_runs[0].join(".lock").exists());
}

#[cfg(unix)]
#[test]
fn cli_exec_keeps_stdout_clean_for_agents_and_errors() {
    let temp = TempDir::new("exec-agent");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent a)\n(run a \"x\")\n(return \"done\")\n",
    )
    .unwrap();
    let output = cli_exec(&program, &temp.path, &config)
        .arg("--agent-command")
        .arg("printf 'agent-noise\\n'")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "done\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("agent-noise"),
        "external agent stdout should be routed to stderr"
    );

    let failing = temp.path.join("fail.dfl");
    fs::write(&failing, "(dfl 1)\n(log \"noise\")\n(fail \"boom\")\n").unwrap();
    let output = cli_exec(&failing, &temp.path, &config).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.lines().filter(|line| *line == "boom").count(),
        1,
        "{stderr}"
    );
    assert!(
        !stderr.contains("runtime:") && !stderr.contains("error:"),
        "{stderr}"
    );

    for (args, expected) in [
        (
            vec!["--dry-run"],
            "--dry-run is not supported by the exec command",
        ),
        (
            vec!["--output", "jsonl"],
            "--output is only supported by the run command, not 'exec'",
        ),
        (
            vec!["--verbose"],
            "--verbose is only supported by run and resume, not 'exec'",
        ),
    ] {
        let mut command = cli_exec(&program, &temp.path, &config);
        command.args(args);
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{stderr}");
    }

    let output = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .arg("exec")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("DFL file (.dfl) was not specified"),
        "{stderr}"
    );

    let help = Command::new(env!("CARGO_BIN_EXE_dfl"))
        .args(["exec", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("dfl exec <file.dfl>"), "{stdout}");
    assert!(stdout.contains("no resumable journal"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn cli_exec_suppresses_pi_console_output() {
    let temp = TempDir::new("exec-pi");
    let config = temp.path.join("init.dfl");
    fs::write(&config, "(dfl 1)\n").unwrap();
    let program = temp.path.join("task.dfl");
    fs::write(
        &program,
        "(dfl 1)\n(agent worker)\n(run worker \"x\")\n(return (concat \"pi:\" (output \"worker\")))\n",
    )
    .unwrap();
    let stub = temp.path.join("fake-pi");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"session","version":3,"id":"test","timestamp":"2024-01-01T00:00:00.000Z","cwd":"/tmp"}'
printf '%s\n' '{"type":"tool_execution_start","toolCallId":"c1","toolName":"read","args":{"path":"in.txt"}}'
printf '%s\n' '{"type":"tool_execution_end","toolCallId":"c1","toolName":"read","isError":false,"result":{"content":[{"type":"text","text":"data"}]}}'
printf '%s\n' '{"type":"turn_end","message":{"role":"assistant","usage":{"input":10,"output":5,"cacheRead":0,"cacheWrite":0,"totalTokens":15}}}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#;
    write_executable(&stub, script);
    let output = cli_exec(&program, &temp.path, &config)
        .arg("--pi-command")
        .arg(stub.display().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "pi:done\n");
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
mod run_isolation {
    use super::*;

    fn success(cmd: &mut Command) -> String {
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{cmd:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    pub(super) fn refused(cmd: &mut Command) {
        let out = cmd.output().unwrap();
        assert!(matches!(out.status.code(), Some(1 | 2)), "{cmd:?}: {out:?}");
        assert!(!out.stderr.is_empty(), "{cmd:?}: {out:?}");
    }

    pub(super) fn git(root: &Path, args: &[&str]) -> String {
        success(
            Command::new("git")
                .current_dir(root)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .env_remove("GIT_OBJECT_DIRECTORY")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args),
        )
    }

    pub(super) fn repo(name: &str) -> TempDir {
        let temp = TempDir::new(name);
        let root = &temp.path;
        git(root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "cache\n").unwrap();
        fs::write(root.join("draft"), "committed\n").unwrap();
        fs::write(root.join("deleted"), "gone\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--no-gpg-sign", "-qm", "base"]);
        fs::write(root.join("draft"), "staged\n").unwrap();
        git(root, &["add", "draft"]);
        fs::write(root.join("draft"), "working\n").unwrap();
        fs::remove_file(root.join("deleted")).unwrap();
        fs::write(root.join("notes"), "untracked\n").unwrap();
        fs::write(root.join("cache"), "ignored\n").unwrap();
        temp
    }

    pub(super) fn workflow(root: &Path, config: &str, steps: &str) -> Command {
        workflow_with_header(root, config, "", steps)
    }

    pub(super) fn workflow_with_header(
        root: &Path,
        config: &str,
        header: &str,
        steps: &str,
    ) -> Command {
        let init = root.join("init.dfl");
        let task = root.join("task.dfl");
        fs::write(&init, format!("(dfl 1)\n{config}\n")).unwrap();
        fs::write(&task, format!("(dfl 1{header})\n{steps}\n")).unwrap();
        cli_run(&task, root, None, &init)
    }

    pub(super) fn action(run: &Path, name: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dfl"));
        cmd.arg(name)
            .arg(run.file_name().unwrap())
            .arg("--workspace")
            .arg(run.ancestors().nth(3).unwrap());
        cmd
    }

    pub(super) fn read(path: impl AsRef<Path>) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn assert_redirected_private_git_stops_execution(name: &str, redirect: &str) {
        let temp = repo(name);
        let root = &temp.path;
        let index = fs::read(root.join(".git/index")).unwrap();
        let steps = format!(
            r#"(shell """
              set -e
              mv .git "$DFL_RUN_DIR/saved.git"
              original="$DFL_RUN_DIR/../../../.git"
              {redirect}
              touch redirected
              """)
            (shell "touch second && git add draft")"#
        );
        let out = workflow(root, "", &steps)
            .arg("--isolate")
            .output()
            .unwrap();
        let work = only_run_dir(root).join("workspace");
        assert!(work.join("redirected").exists(), "{out:?}");
        let second_ran = work.join("second").exists();
        let index_changed = fs::read(root.join(".git/index")).unwrap() != index;
        assert!(
            !second_ran && !index_changed,
            "second shell ran: {second_ran}, original index changed: {index_changed}"
        );
        assert!(!out.status.success(), "{out:?}");
    }

    #[test]
    fn redirected_private_git_symlink_stops_next_shell() {
        assert_redirected_private_git_stops_execution("git-symlink", r#"ln -s "$original" .git"#);
    }

    #[test]
    fn redirected_private_git_gitdir_file_stops_next_shell() {
        assert_redirected_private_git_stops_execution(
            "git-redirect-file",
            r#"printf 'gitdir: %s\n' "$original" >.git"#,
        );
    }

    #[test]
    fn configured_snapshot_shares_dirty_inputs_and_applies_only_safe_changes() {
        let temp = repo("isolation-apply");
        let root = &temp.path;
        let index = git(root, &["ls-files", "--stage"]);
        let mut cmd = workflow(
            root,
            "(set :isolate #t)",
            r#"
(agent editor)
(run editor "Edit the working version" :reads ("notes" "draft") :writes ("draft"))
(shell "grep -q edited draft && cp draft result && rm notes")"#,
        );
        success(cmd.arg("--agent-command").arg(
            r#"
set -e
test ! -e deleted && test ! -e cache && test ! -e .dfl/runs || exit 1
grep -qx working draft
grep -qx untracked notes
echo edited >>draft"#,
        ));
        let run = only_run_dir(root);
        let work = run.join("workspace");
        assert_eq!(read(work.join("result")), "working\nedited\n");
        assert_eq!(read(root.join("draft")), "working\n");
        assert!(!root.join("result").exists());
        let patch = success(&mut action(&run, "diff"));
        assert!(
            patch.contains("+edited") && patch.contains("-untracked") && patch.contains("result"),
            "{patch}"
        );

        // A conflict must not replace the independently staged version of draft.
        fs::write(root.join("draft"), "concurrent edit\n").unwrap();
        refused(&mut action(&run, "apply"));
        assert_eq!(dfl::isolation::publication_status(&run), "pending");
        assert_eq!(git(root, &["ls-files", "--stage"]), index);
        assert_eq!(read(root.join("draft")), "concurrent edit\n");
        assert!(!root.join("result").exists());
        assert_eq!(read(root.join("notes")), "untracked\n");
        fs::write(root.join("draft"), "working\n").unwrap();
        fs::write(root.join("other"), "keep").unwrap();
        success(&mut action(&run, "apply"));
        assert_eq!(read(root.join("draft")), "working\nedited\n");
        assert_eq!(read(root.join("result")), "working\nedited\n");
        assert_eq!(read(root.join("other")), "keep");
        assert!(!root.join("notes").exists());
        assert!(!root.join("deleted").exists());
        assert_eq!(git(root, &["ls-files", "--stage"]), index);
    }

    pub(super) fn jsonl(cmd: &mut Command, code: i32) -> Vec<TestJson> {
        let out = cmd.args(["--output", "jsonl"]).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{cmd:?}: {out:?}");
        parse_jsonl_stdout(std::str::from_utf8(&out.stdout).unwrap())
    }

    #[test]
    fn isolation_header_selects_implicit_mode_and_checks_cli_before_config() {
        let private = " :isolate #t";
        let direct = " :isolate #f";
        let on = "(set :isolate #t)";
        let off = "(set :isolate #f)";
        for (header, config, flags, published) in [
            (private, "", &[][..], false),
            (direct, "", &[], false),
            (private, "", &["--no-auto-apply"], false),
            (private, "(set :auto-apply #f)", &[], false),
            (private, off, &["--isolate"], false),
            (direct, on, &["--no-isolate"], false),
            (private, off, &["--auto-apply"], true),
        ] {
            let temp = repo("header-mode");
            let root = &temp.path;
            let mut cmd = workflow_with_header(root, config, header, r#"(shell "touch result")"#);
            success(cmd.args(flags));
            assert_eq!(
                only_run_dir(root).join("workspace/result").exists(),
                header == private
            );
            assert_eq!(root.join("result").exists(), header == direct || published);
        }
    }

    #[test]
    fn isolation_header_conflicts_stop_before_execution() {
        for (header, config, flags) in [
            (" :isolate #t", "(set :isolate #f)", &[][..]),
            (" :isolate #f", "(set :isolate #t)", &[]),
            (" :isolate #f", "(set :auto-apply #t)", &[]),
            (" :isolate #t", "", &["--no-isolate"]),
            (" :isolate #f", "", &["--isolate"]),
            (" :isolate #f", "", &["--auto-apply"]),
        ] {
            let temp = repo("header-conflict");
            let marker = temp.path.join("started");
            let mut cmd =
                workflow_with_header(&temp.path, config, header, r#"(shell "touch \"$MARKER\"")"#);
            let out = cmd.env("MARKER", &marker).args(flags).output().unwrap();
            assert!(!out.status.success(), "{cmd:?}: {out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(":isolate"),
                "{cmd:?}: {out:?}"
            );
            assert!(!marker.exists(), "{cmd:?}");
        }
    }

    #[test]
    fn isolation_header_cannot_make_exec_isolated() {
        let temp = repo("header-exec");
        let root = &temp.path;
        let exec = || cli_exec(&root.join("task.dfl"), root, &root.join("init.dfl"));
        let steps = r#"(shell "touch result") (return "ok")"#;
        workflow_with_header(root, "", " :isolate #t", steps);
        refused(&mut exec());
        refused(exec().arg("--no-isolate"));
        assert!(!root.join("result").exists());
        workflow_with_header(root, "", " :isolate #f", steps);
        assert_eq!(success(&mut exec()).trim(), "ok");
        assert!(root.join("result").exists());
    }

    #[test]
    fn isolation_header_in_run_file_must_match_inherited_mode() {
        for (flag, matching, conflicting) in
            [("--isolate", "#t", "#f"), ("--no-isolate", "#f", "#t")]
        {
            let temp = repo("header-child");
            let root = &temp.path;
            for (file, mode) in [("first", matching), ("second", conflicting)] {
                fs::write(
                    root.join(format!("{file}.dfl")),
                    format!(r#"(dfl 1 :isolate {mode}) (shell "touch {file}")"#),
                )
                .unwrap();
            }
            let mut cmd = workflow(
                root,
                "",
                r#"(run-file "first.dfl") (run-file "second.dfl")"#,
            );
            let out = cmd.arg(flag).output().unwrap();
            assert!(!out.status.success(), "{out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(":isolate"),
                "{out:?}"
            );
            let private = only_run_dir(root).join("workspace");
            assert_eq!(private.join("first").exists(), flag == "--isolate");
            assert_eq!(root.join("first").exists(), flag == "--no-isolate");
            assert!(!private.join("second").exists());
            assert!(!root.join("second").exists());
        }
    }

    #[test]
    fn automatic_publication_respects_config_and_explicit_overrides() {
        let auto = "(set :auto-apply #t)";
        let direct = "(set :isolate #f)";
        for (name, config, flags, isolated, published) in [
            ("cli", direct, &["--auto-apply"][..], true, true),
            ("config", auto, &[][..], true, true),
            ("keep", auto, &["--isolate"][..], true, true),
            ("manual", auto, &["--no-auto-apply"][..], true, false),
            ("direct", auto, &["--no-isolate"][..], false, false),
        ] {
            let temp = repo(&format!("publication-{name}"));
            let root = &temp.path;
            let mut cmd = workflow(root, config, r#"(shell "echo new > result")"#);
            let events = jsonl(cmd.args(flags), 0);
            let run = only_run_dir(root);
            assert_eq!(run.join("workspace/result").exists(), isolated, "{name}");
            assert_eq!(
                root.join("result").exists(),
                !isolated || published,
                "{name}"
            );
            let kinds = event_types(&events);
            assert!(!kinds.contains(&"checkpoint"), "{kinds:?}");
            for kind in ["apply_start", "apply_done"] {
                assert_eq!(
                    events_of(&events, kind).len(),
                    usize::from(published),
                    "{kinds:?}"
                );
            }
            if published {
                refused(&mut action(&run, "apply"));
                assert_eq!(read(root.join("result")), "new\n");
            }
        }
    }

    #[test]
    fn contradictory_policies_exec_and_dry_run_never_publish() {
        let temp = repo("publication-invalid");
        let root = &temp.path;
        let steps = r#"(shell "touch result") (return "ok")"#;
        for flags in [
            ["--auto-apply", "--no-isolate"],
            ["--no-auto-apply", "--auto-apply"],
            ["--auto-apply", "--auto-apply"],
        ] {
            refused(workflow(root, "", steps).args(flags));
        }
        for config in [
            "(set :isolate #f) (set :auto-apply #t)",
            "(set :auto-apply 1)",
        ] {
            refused(&mut workflow(root, config, steps));
        }
        let mut cmd = workflow(root, "(set :auto-apply #t)", steps);
        let exec = || cli_exec(&root.join("task.dfl"), root, &root.join("init.dfl"));
        refused(&mut exec());
        refused(exec().arg("--auto-apply"));
        let events = jsonl(cmd.arg("--dry-run"), 0);
        assert!(!event_types(&events).contains(&"apply_start"));
        assert!(!root.join("result").exists());
        assert_eq!(success(exec().arg("--no-isolate")).trim(), "ok");
        assert!(root.join("result").exists());
    }

    #[test]
    fn apply_merges_independent_edits_without_changing_the_index_or_launch_diff() {
        for auto in [false, true] {
            let temp = repo("publication-merge");
            let root = &temp.path;
            let file = root.join("story");
            fs::write(&file, "first\nmiddle\nlast\n").unwrap();
            git(root, &["add", "story"]);
            git(
                root,
                &["commit", "--no-gpg-sign", "-qm", "story", "--", "story"],
            );
            let after = "mine\nmiddle\nagent\n";
            // Simulate a concurrent edit while the workflow runs. For manual
            // publication, also commit that edit before applying the run.
            let mut cmd = workflow(
                root,
                "",
                r#"(shell """
              printf 'first\nmiddle\nagent\n' >story
              printf 'mine\nmiddle\nlast\n' >"$DFL_RUN_DIR/../../../story"
              """)"#,
            );
            let index = || fs::read(root.join(".git/index")).unwrap();
            let mut original_index = index();
            if auto {
                success(cmd.arg("--auto-apply"));
            } else {
                success(cmd.arg("--isolate"));
                git(
                    root,
                    &[
                        "commit",
                        "--no-gpg-sign",
                        "-qm",
                        "concurrent",
                        "--",
                        "story",
                    ],
                );
                original_index = index();
                success(&mut action(&only_run_dir(root), "apply"));
            }
            let run = only_run_dir(root);
            assert_eq!(read(&file), after);
            assert_eq!(index(), original_index);
            let patch = success(&mut action(&run, "diff"));
            assert!(
                patch.contains(" first\n")
                    && patch.contains("-last\n")
                    && patch.contains("+agent\n")
                    && !patch.contains("mine"),
                "{patch}"
            );
        }
    }

    fn assert_apply_conflict(events: &[TestJson]) {
        let conflicts = events_of(events, "apply_conflict");
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].str_field("error").contains("conflict"));
        assert!(events_of(events, "apply_done").is_empty());
    }

    #[test]
    fn nested_workspace_conflict_uses_snapshot_and_real_repository_stages() {
        let temp = repo("publication-nested");
        let root = &temp.path;
        let sub = root.join("nested");
        fs::create_dir(&sub).unwrap();
        let file = sub.join("story");
        fs::write(&file, "committed\n").unwrap();
        git(root, &["add", "nested/story"]);
        git(
            root,
            &[
                "commit",
                "--no-gpg-sign",
                "-qm",
                "story",
                "--",
                "nested/story",
            ],
        );
        fs::write(&file, "dirty baseline\n").unwrap();
        success(
            workflow(&sub, "", r#"(shell "echo agent >story; echo clean >zzz")"#).arg("--isolate"),
        );
        let run = only_run_dir(&sub);
        fs::write(&file, "mine\n").unwrap();
        git(root, &["add", "nested/story"]);
        assert_apply_conflict(&jsonl(&mut action(&run, "apply"), 1));
        assert_eq!(read(sub.join("zzz")), "clean\n");
        assert!(read(&file).contains("<<<<<<<"));
        assert_eq!(git(root, &["ls-files", "-u"]).lines().count(), 3);
        assert_eq!(git(root, &["show", ":1:nested/story"]), "dirty baseline\n");
        assert_eq!(git(root, &["show", ":2:nested/story"]), "mine\n");
        assert_eq!(git(root, &["show", ":3:nested/story"]), "agent\n");
        assert_eq!(git(root, &["show", ":draft"]), "staged\n");
        assert_eq!(dfl::isolation::publication_status(&run), "conflicted");
    }

    #[test]
    fn modify_delete_conflicts_keep_the_modified_side_and_only_present_stages() {
        let temp = repo("publication-delete");
        let root = &temp.path;
        for path in ["ours", "theirs"] {
            fs::write(root.join(path), "base\n").unwrap();
        }
        git(root, &["add", "ours", "theirs"]);
        git(
            root,
            &[
                "commit",
                "--no-gpg-sign",
                "-qm",
                "both",
                "--",
                "ours",
                "theirs",
            ],
        );
        success(workflow(root, "", r#"(shell "rm ours; echo agent >theirs")"#).arg("--isolate"));
        let run = only_run_dir(root);
        fs::write(root.join("ours"), "mine\n").unwrap();
        fs::remove_file(root.join("theirs")).unwrap();
        assert_apply_conflict(&jsonl(&mut action(&run, "apply"), 1));
        assert_eq!(read(root.join("ours")), "mine\n");
        assert_eq!(read(root.join("theirs")), "agent\n");
        assert_eq!(git(root, &["ls-files", "-u"]).lines().count(), 4);
        assert_eq!(git(root, &["show", ":1:ours"]), "base\n");
        assert_eq!(git(root, &["show", ":2:ours"]), "mine\n");
        assert_eq!(git(root, &["show", ":1:theirs"]), "base\n");
        assert_eq!(git(root, &["show", ":3:theirs"]), "agent\n");
    }

    #[test]
    fn auto_apply_protects_staged_only_content_and_allows_retry_after_refusal() {
        let temp = repo("publication-staged");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"(shell """
              echo clean >aaa
              echo agent >draft
              echo mine >"$DFL_RUN_DIR/../../../draft"
              """)"#,
        );
        let events = jsonl(cmd.arg("--auto-apply"), 1);
        assert_eq!(events_of(&events, "done")[0].str_field("status"), "ok");
        let run = only_run_dir(root);
        assert_eq!(dfl::isolation::publication_status(&run), "pending");
        assert!(!root.join("aaa").exists());
        assert_eq!(read(root.join("draft")), "mine\n");
        assert_eq!(git(root, &["show", ":draft"]), "staged\n");
        fs::write(root.join("draft"), "working\n").unwrap();
        success(&mut action(&run, "apply"));
        assert_eq!(read(root.join("aaa")), "clean\n");
        assert_eq!(read(root.join("draft")), "agent\n");
        assert_eq!(git(root, &["show", ":draft"]), "staged\n");
    }

    #[test]
    fn auto_apply_add_add_publishes_clean_files_and_leaves_resolution_to_git() {
        let temp = repo("publication-conflict");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"(shell """
              echo changed >draft
              echo new >result
              echo mine >"$DFL_RUN_DIR/../../../result"
              """)"#,
        );
        let events = jsonl(cmd.arg("--auto-apply"), 1);
        assert_eq!(events_of(&events, "done")[0].str_field("status"), "ok");
        assert_apply_conflict(&events);
        let run = only_run_dir(root);
        assert!(read(run.join("journal.jsonl")).contains("\"status\":\"done\""));
        assert_eq!(read(root.join("draft")), "changed\n");
        assert_eq!(git(root, &["show", ":draft"]), "staged\n");
        let markers = read(root.join("result"));
        assert!(
            markers.contains("<<<<<<<") && markers.contains(">>>>>>>"),
            "{markers}"
        );
        assert_eq!(git(root, &["ls-files", "-u"]).lines().count(), 2);
        assert_eq!(git(root, &["show", ":2:result"]), "mine\n");
        assert_eq!(git(root, &["show", ":3:result"]), "new\n");
        assert_eq!(dfl::isolation::publication_status(&run), "conflicted");
        fs::write(root.join("result"), "resolved\n").unwrap();
        git(root, &["add", "result"]);
        assert!(git(root, &["ls-files", "-u"]).is_empty());
        refused(action(&run, "apply").arg("--continue"));
        refused(&mut action(&run, "apply"));
        assert_eq!(dfl::isolation::publication_status(&run), "conflicted");
        assert_eq!(git(root, &["show", ":result"]), "resolved\n");
        assert_eq!(read(root.join("draft")), "changed\n");
    }

    #[test]
    fn failed_execution_defers_publication_and_resume_persists_overrides() {
        for (initial, overrides, publish) in [
            ("--auto-apply", &[][..], true),
            ("--auto-apply", &["--no-auto-apply"][..], false),
            ("--isolate", &["--auto-apply"][..], true),
        ] {
            let temp = repo("publication-resume");
            let root = &temp.path;
            let mut cmd = workflow(
                root,
                "",
                r#"(shell "echo attempt >> result; test $(wc -l < result) -eq 3")"#,
            );
            let failed = jsonl(cmd.arg(initial), 1);
            assert!(!event_types(&failed).contains(&"apply_start"));
            assert!(!root.join("result").exists());
            let run = only_run_dir(root);
            refused(action(&run, "resume").args(overrides));
            assert!(!root.join("result").exists());
            success(&mut action(&run, "resume"));
            assert_eq!(
                read(run.join("workspace/result")),
                "attempt\nattempt\nattempt\n"
            );
            assert_eq!(root.join("result").exists(), publish);
        }
        let temp = repo("publication-direct-resume");
        refused(&mut workflow(
            &temp.path,
            "",
            r#"(shell "test -f ready || { touch ready; exit 1; }")"#,
        ));
        let run = only_run_dir(&temp.path);
        refused(action(&run, "resume").arg("--auto-apply"));
        success(&mut action(&run, "resume"));
    }

    #[test]
    fn manual_apply_is_one_shot_but_diff_tracks_later_private_edits() {
        let temp = repo("publication-once");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "echo new >draft; echo same >skipped")"#);
        success(cmd.arg("--isolate"));
        let run = only_run_dir(root);
        fs::write(root.join("skipped"), "same\n").unwrap();
        success(action(&run, "apply").args(["--output", "text"]));
        assert_eq!(read(root.join("draft")), "new\n");
        assert_eq!(read(root.join("skipped")), "same\n");
        fs::write(run.join("workspace/draft"), "later").unwrap();
        fs::write(run.join("workspace/other"), "private").unwrap();
        fs::write(root.join("skipped"), "mine").unwrap();
        git(root, &["add", "skipped"]);
        git(
            root,
            &[
                "commit",
                "--no-gpg-sign",
                "-qm",
                "unrelated",
                "--",
                "skipped",
            ],
        );
        let head = git(root, &["rev-parse", "HEAD"]);
        let index = git(root, &["ls-files", "--stage"]);
        let patch = success(&mut action(&run, "diff"));
        assert!(
            patch.contains("-working\n+later\n")
                && patch.contains("+same\n")
                && patch.contains("+private\n")
                && !patch.contains("+new\n"),
            "{patch}"
        );
        refused(&mut action(&run, "apply"));
        assert_eq!(dfl::isolation::publication_status(&run), "applied");
        assert_eq!(read(root.join("draft")), "new\n");
        assert_eq!(read(root.join("skipped")), "mine");
        assert!(!root.join("other").exists());
        assert_eq!(git(root, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(root, &["ls-files", "--stage"]), index);
    }

    #[test]
    fn removed_publication_commands_and_diff_ranges_are_rejected() {
        let temp = repo("removed-publication-commands");
        let root = &temp.path;
        success(workflow(root, "", r#"(shell "echo written >result")"#).arg("--auto-apply"));
        let run = only_run_dir(root);
        for (command, args, rejected) in [
            ("fork", &["--from", "0"][..], "unknown command 'fork'"),
            ("rollback", &[], "unknown command 'rollback'"),
            ("reapply", &[], "unknown command 'reapply'"),
            ("diff", &["--step", "1"], "--step"),
            ("diff", &["--applied"], "--applied"),
        ] {
            let out = action(&run, command).args(args).output().unwrap();
            assert!(!out.status.success(), "{command} {args:?}: {out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(rejected),
                "{out:?}"
            );
        }
        assert_eq!(only_run_dir(root), run);
        assert_eq!(read(root.join("result")), "written\n");
    }

    #[test]
    fn discard_does_not_change_publication() {
        for flag in ["--isolate", "--auto-apply"] {
            let temp = repo("publication-discard");
            let root = &temp.path;
            success(workflow(root, "", r#"(shell "echo written >result")"#).arg(flag));
            let run = only_run_dir(root);
            let log = read(run.join("logs/run.jsonl"));
            assert_eq!(
                event_types(&jsonl(&mut action(&run, "discard"), 0)),
                ["discard"]
            );
            assert!(!run.join("workspace").exists());
            assert!(read(run.join("logs/run.jsonl")).starts_with(&log));
            assert_eq!(root.join("result").exists(), flag == "--auto-apply");
            refused(&mut action(&run, "apply"));
            refused(&mut action(&run, "workspace"));
        }
    }

    #[test]
    fn direct_run_through_an_internal_dfl_link_shows_only_changes_since_launch() {
        let temp = repo("direct-linked-state");
        let root = &temp.path;
        fs::create_dir(root.join("state")).unwrap();
        std::os::unix::fs::symlink("state", root.join(".dfl")).unwrap();
        success(&mut workflow(
            root,
            "",
            r#"(shell "echo revised > draft && echo visible > state/neighbor")"#,
        ));
        let run = only_run_dir(root);
        let workspace = success(&mut action(&run, "workspace"));
        assert_eq!(Path::new(workspace.trim()), root);
        let patch = success(&mut action(&run, "diff"));
        assert!(patch.contains("-working\n+revised\n"), "{patch}");
        assert!(patch.contains("+visible\n"), "{patch}");
        assert_eq!(
            patch
                .lines()
                .filter(|line| line.starts_with("diff --git "))
                .collect::<Vec<_>>(),
            [
                "diff --git a/draft b/draft",
                "diff --git a/state/neighbor b/state/neighbor"
            ]
        );
        // Live Changes receives the lexical run path, unlike CLI lookup.
        assert_eq!(dfl::isolation::diff(&run).unwrap(), patch);
        let baseline = read(run.join("baseline"));
        let files = git(
            &run.join("snapshots.git"),
            &["--git-dir=.", "ls-tree", "-r", "--name-only", &baseline],
        );
        assert!(!files.contains("state/runs/"), "{files}");
    }

    #[test]
    fn direct_history_uses_the_project_above_a_nested_dfl_target() {
        let temp = repo("direct-history-linked-state");
        let root = temp.path.join("project");
        fs::create_dir_all(root.join("admin/state")).unwrap();
        std::os::unix::fs::symlink("admin/state", root.join(".dfl")).unwrap();
        success(&mut workflow(
            &root,
            "",
            r#"(shell "echo revised > draft")"#,
        ));
        let run = only_run_dir(&root);
        let physical = run.canonicalize().unwrap();
        assert_eq!(physical.parent().unwrap(), root.join("admin/state/runs"));
        let (location, branch) = dfl::runner::run_location(&physical, false, false);
        assert!(location.ends_with("/project"), "{location}");
        assert_eq!(branch, None);
        assert_eq!(dfl::runner::run_location(&run, false, true).0, location);
    }

    #[test]
    fn direct_observation_rejects_an_alias_id_and_escape_from_the_program_workspace() {
        use std::os::unix::fs::symlink;
        let temp = repo("direct-observation-ownership");
        let root = temp.path.join("project");
        fs::create_dir(&root).unwrap();
        success(&mut workflow(
            &root,
            "",
            r#"(shell "echo changed > draft")"#,
        ));
        let run = only_run_dir(&root);
        let alias = run.with_file_name("alias");
        symlink(run.file_name().unwrap(), &alias).unwrap();
        for name in ["workspace", "diff"] {
            refused(&mut action(&alias, name));
        }
        assert!(dfl::isolation::diff(&alias).is_err());

        // The parent can locate the run, but does not own it.
        fs::rename(root.join(".dfl"), temp.path.join(".dfl")).unwrap();
        symlink("../.dfl", root.join(".dfl")).unwrap();
        let moved = run.canonicalize().unwrap();
        for name in ["workspace", "diff"] {
            refused(&mut action(&run, name));
            refused(&mut action(&moved, name));
        }
        assert!(dfl::isolation::diff(&run).is_err());
    }

    #[test]
    fn direct_observation_rejects_a_link_that_leaves_and_reenters_the_workspace() {
        use std::os::unix::fs::symlink;
        let temp = repo("direct-link-reentry");
        let root = &temp.path;
        let outside = TempDir::new("direct-link-outside");
        // Keep Git's own symlink checks from masking an ownership failure.
        fs::write(root.join(".gitignore"), "cache\n/.dfl\n").unwrap();
        fs::create_dir(root.join("state")).unwrap();
        symlink("state", root.join(".dfl")).unwrap();
        success(&mut workflow(root, "", r#"(shell "echo revised > draft")"#));
        let run = only_run_dir(root);
        let original = run.canonicalize().unwrap();
        assert!(dfl::isolation::diff(&run).unwrap().contains("+revised"));

        symlink(root.join("state"), outside.path.join("back")).unwrap();
        fs::remove_file(root.join(".dfl")).unwrap();
        symlink(outside.path.join("back"), root.join(".dfl")).unwrap();
        assert_eq!(run.canonicalize().unwrap(), original);
        for name in ["workspace", "diff"] {
            refused(&mut action(&run, name));
        }
        assert!(dfl::isolation::diff(&run).is_err());
        assert!(dfl::isolation::diff(&original).is_err());
        assert!(dfl::runner::run_location(&original, false, false)
            .0
            .is_empty());
    }

    #[test]
    fn isolated_observation_rejects_an_internal_dfl_redirect() {
        let temp = repo("isolated-observation-redirect");
        let root = &temp.path;
        success(workflow(root, "", r#"(shell "echo revised > draft")"#).arg("--isolate"));
        let run = only_run_dir(root);
        fs::rename(root.join(".dfl"), root.join("state")).unwrap();
        std::os::unix::fs::symlink("state", root.join(".dfl")).unwrap();
        for name in ["workspace", "diff"] {
            refused(&mut action(&run, name));
        }
        assert!(dfl::isolation::diff(&run).is_err());
    }

    #[test]
    fn live_diff_and_interrupted_resume_use_the_selected_workspace() {
        for (name, config, flags, isolated) in [
            ("default", "", &[][..], false),
            ("off", "(set :isolate #t)", &["--no-isolate"][..], false),
            ("on", "(set :isolate #f)", &["--isolate"][..], true),
        ] {
            let temp = repo(&format!("isolation-live-{name}"));
            let root = &temp.path;
            let mut cmd = workflow(
                root,
                config,
                r#"
(shell "echo started >> draft")
(shell """
  if test -f progress; then
    echo resumed >>progress
  else
    echo partial >progress
    touch "$DFL_TMP_DIR/ready"
    sleep 20
  fi
  """)"#,
            );
            let mut child = cmd
                .args(flags)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let runs = root.join(".dfl/runs");
            assert!(wait_for(Duration::from_secs(10), || {
                fs::read_dir(&runs).is_ok_and(|mut dirs| {
                    dirs.any(|d| d.unwrap().path().join("tmp/ready").exists())
                })
            }));
            let run = only_run_dir(root);
            let work = if isolated {
                run.join("workspace")
            } else {
                root.clone()
            };
            let actual = success(&mut action(&run, "workspace"));
            assert_eq!(Path::new(actual.trim()), work);
            let patch = success(&mut action(&run, "diff"));
            assert!(
                patch.contains("+partial") && patch.contains("+started"),
                "{patch}"
            );
            assert!(
                !patch.contains("committed") && !patch.contains(".dfl/runs"),
                "{patch}"
            );
            assert_eq!(root.join("progress").exists(), !isolated);
            if isolated {
                refused(&mut action(&run, "discard"));
            }
            success(Command::new("kill").arg("-INT").arg(child.id().to_string()));
            assert_eq!(child.wait().unwrap().code(), Some(130));
            fs::write(root.join("init.dfl"), "not valid config").unwrap();
            success(&mut action(&run, "resume"));
            assert_eq!(read(work.join("progress")), "partial\nresumed\n");
            assert_eq!(read(work.join("draft")), "working\nstarted\n");
            if !isolated {
                refused(&mut action(&run, "discard"));
                refused(&mut action(&run, "apply"));
                assert_eq!(read(root.join("draft")), "working\nstarted\n");
            }
        }
    }

    #[test]
    fn direct_git_examples_reject_isolation_before_invoking_git() {
        let temp = TempDir::new("direct-git-examples");
        let root = &temp.path;
        let config = root.join("init.dfl");
        let marker = root.join("git-called");
        write_executable(&root.join("git"), "#!/bin/sh\n: > \"$MARKER\"\nexit 1\n");
        for (file, settings, flags) in [
            ("workflows/review-changes.dfl", "", &["--isolate"][..]),
            ("recipes/check-patch.dfl", "", &["--isolate"]),
            ("learn/composition/include.dfl", "", &["--isolate"]),
            ("learn/basics/shell.dfl", "", &["--isolate"]),
            ("learn/basics/shell.dfl", "(set :isolate #t)", &[]),
        ] {
            fs::write(&config, format!("(dfl 1)\n{settings}\n")).unwrap();
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("examples")
                .join(file);
            let out = cli_run(&source, root, None, &config)
                .args(flags)
                .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
                .env("MARKER", &marker)
                .output()
                .unwrap();
            assert!(!marker.exists(), "{file}: Git ran before rejection");
            assert!(!out.status.success(), "{file}: {out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr)
                    .contains(":isolate #f requires direct execution"),
                "{file}: {out:?}"
            );
        }
    }

    #[test]
    fn shell_example_returns_project_history_for_a_path_with_spaces() {
        let temp = repo("shell-history");
        let root = &temp.path;
        let path = "release notes.txt";
        for subject in ["Add notes", "Update notes"] {
            fs::write(root.join(path), subject).unwrap();
            git(root, &["add", path]);
            git(
                root,
                &["commit", "--no-gpg-sign", "-qm", subject, "--", path],
            );
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/learn/basics/shell.dfl");
        let config = root.join("init.dfl");
        for (settings, flags) in [("", &[][..]), ("(set :isolate #t)", &["--no-isolate"])] {
            fs::write(&config, format!("(dfl 1)\n{settings}\n")).unwrap();
            let mut run = cli_run(&source, root, None, &config);
            let mut exec = cli_exec(&source, root, &config);
            for cmd in [&mut run, &mut exec] {
                cmd.env_clear()
                    .env("HOME", root)
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .args(flags)
                    .arg("--param")
                    .arg(format!("path={path}"));
            }
            let events = jsonl(&mut run, 0);
            let history = events_of(&events, "return")[0].str_field("text");
            let lines = history.lines().collect::<Vec<_>>();
            assert_eq!(lines.len(), 2, "{history}");
            assert!(lines[0].ends_with(" Update notes"), "{history}");
            assert!(lines[1].ends_with(" Add notes"), "{history}");
            assert_eq!(success(&mut exec), format!("{history}\n"));
        }
    }

    #[test]
    fn param_fail_checks_only_the_selected_git_diff() {
        let temp = repo("param-fail-scope");
        let root = &temp.path;
        let config = root.join("init.dfl");
        fs::write(&config, "(dfl 1)\n").unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/recipes/check-patch.dfl");
        let check = |scope: &str| {
            let mut cmd = cli_exec(&source, root, &config);
            cmd.env_clear()
                .env("HOME", root)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .arg("--param")
                .arg(format!("scope={scope}"));
            cmd
        };
        for (index, worktree, bad, clean) in [
            ("bad \n", "clean\n", "staged", "unstaged"),
            ("clean\n", "bad \n", "unstaged", "staged"),
        ] {
            fs::write(root.join("draft"), index).unwrap();
            git(root, &["add", "draft"]);
            fs::write(root.join("draft"), worktree).unwrap();
            let out = check(bad).output().unwrap();
            assert!(!out.status.success(), "{bad}: {out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("shell exited with an error"),
                "{bad}: {out:?}"
            );
            assert_eq!(
                success(&mut check(clean)),
                format!("Git whitespace check passed: {clean}\n")
            );
        }
    }

    #[test]
    fn review_changes_skips_current_run_logs_but_reviews_neighboring_files() {
        let temp = TempDir::new("review-changes-logs");
        let config = temp.path.join("init.dfl");
        fs::write(&config, "(dfl 1)\n").unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/workflows/review-changes.dfl");
        let stub = temp.path.join("fake-pi");
        write_executable(
            &stub,
            r#"#!/bin/sh
printf '%s\n' "$DFL_AGENT_NAME" >> "$DFL_ARTIFACTS_DIR/calls"
echo '{"type":"session","id":"test"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"reviewed"}]}}'
echo '{"type":"agent_settled","aborted":false}'
"#,
        );

        for (case, neighbor) in [
            ("default", None),
            ("index", Some("notes.md")),
            ("external", None),
            ("internal", None),
            ("neighbor", Some("run logs [local]/notes.md")),
            ("linked", None),
            ("linked-neighbor", Some("state [local]/notes.md")),
            ("runs-root", None),
            ("runs-root-neighbor", Some("notes.md")),
        ] {
            let root = temp.path.join(case);
            fs::create_dir(&root).unwrap();
            git(&root, &["init", "-q"]);
            if case.starts_with("linked") {
                fs::create_dir(root.join("state [local]")).unwrap();
                std::os::unix::fs::symlink("state [local]", root.join(".dfl")).unwrap();
                git(&root, &["add", "-f", ".dfl"]);
            } else if case.starts_with("runs-root") {
                fs::create_dir(root.join(".dfl")).unwrap();
                std::os::unix::fs::symlink("..", root.join(".dfl/runs")).unwrap();
                git(&root, &["add", "-f", ".dfl/runs"]);
            }
            git(
                &root,
                &["commit", "--allow-empty", "--no-gpg-sign", "-qm", "base"],
            );
            let mut cmd = cli_exec(&source, &root, &config);
            cmd.env_clear()
                .env("HOME", &temp.path)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .arg("--pi-command")
                .arg(format!("\"{}\"", stub.display()));
            if case == "external" {
                cmd.arg("--log-dir").arg(temp.path.join("external logs"));
            } else if matches!(case, "internal" | "neighbor" | "linked-neighbor") {
                cmd.arg("--log-dir").arg(root.join("run logs [local]"));
            }
            if case == "index" {
                fs::write(root.join("draft"), "staged\n").unwrap();
                git(&root, &["add", "draft"]);
                fs::write(root.join("draft"), "working\n").unwrap();
            }
            if let Some(file) = neighbor {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "user change\n").unwrap();
            }

            let result = success(&mut cmd);
            let artifacts = if case.starts_with("runs-root") {
                // The runs directory also contains .git and .dfl.
                fs::read_dir(&root)
                    .unwrap()
                    .map(|entry| entry.unwrap().path().join("artifacts"))
                    .find(|path| path.is_dir())
                    .unwrap()
            } else {
                only_run_dir(&root).join("artifacts")
            };
            let calls = artifacts.join("calls");
            let files = read(artifacts.join("new-files.txt"));
            if case == "index" {
                let staged = read(artifacts.join("staged.diff"));
                let unstaged = read(artifacts.join("unstaged.diff"));
                assert!(staged.contains("+staged\n"), "{staged}");
                assert!(unstaged.contains("-staged\n+working\n"), "{unstaged}");
            }
            if let Some(file) = neighbor {
                assert_eq!(files, format!("{file}\n"));
                assert_eq!(read(calls), "reviewer\n");
                assert_eq!(result, "reviewed\n");
            } else {
                assert!(files.is_empty(), "{case}: {files}");
                assert!(!calls.exists(), "{case}: unexpected agent call");
                assert_eq!(result, "No local changes to review.\n", "{case}");
            }
        }
    }

    #[test]
    fn isolated_patch_workflows_pass_check_results_to_the_reviewer() {
        for (workflow, request, check, result) in [
            (
                "implement-feature.dfl",
                "task=Feature",
                "check=true",
                "PASS",
            ),
            ("fix-bug.dfl", "bug=Bug", "check=", "SKIPPED"),
        ] {
            let temp = repo(&format!("isolated-{workflow}"));
            let root = &temp.path;
            let config = root.join("init.dfl");
            fs::write(&config, "(dfl 1)\n").unwrap();
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("examples/workflows")
                .join(workflow);
            let agent = r#"set -eu
case "$DFL_AGENT_NAME" in
    investigator) echo CONFIRMED > "$DFL_AGENT_WRITES" ;;
    researcher|planner|developer) echo "$DFL_AGENT_NAME" > "$DFL_AGENT_WRITES" ;;
    reviewer)
        case "$DFL_AGENT_PROMPT" in *"Result: $EXPECTED_CHECK"*) ;; *) exit 1 ;; esac
        printf 'APPROVED\nReview attempt: %s\n' "$DFL_STEP_LOG" > "$DFL_AGENT_WRITES" ;;
    *) exit 1 ;;
esac"#;
            success(
                cli_run(&source, root, None, &config)
                    .args(["--isolate", "--param", request, "--param", check])
                    .arg("--agent-command")
                    .arg(agent)
                    .env("EXPECTED_CHECK", result),
            );
        }
    }

    #[test]
    fn isolated_resume_replays_outputs_and_skips_completed_parallel_steps_without_checkpoints() {
        let temp = repo("isolation-resume-outputs");
        let root = &temp.path;
        fs::write(root.join("child.dfl"), r#"(dfl 1) (return "child")"#).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"
(shell token """
  set -e
  echo prefix >>"$DFL_TMP_DIR/effects"
  cp notes seed
  cp seed "$DFL_ARTIFACTS_DIR/input"
  echo initial >prefix
  printf saved
  """)
(run-file answer "child.dfl")
(parallel (shell "cat seed >> left") (shell "cat seed >> right"))
(shell """
  set -e
  test -f progress || { touch progress; exit 1; }
  cmp left right
  cmp seed "$DFL_ARTIFACTS_DIR/input"
  echo {{output:token}}-{{output:answer}} >result
  echo changed >seed
  echo changed >"$DFL_ARTIFACTS_DIR/input"
  """)"#,
        );
        let mut events = jsonl(cmd.arg("--isolate"), 1);
        let run = only_run_dir(root);
        fs::write(root.join("notes"), "later").unwrap();
        events.extend(jsonl(&mut action(&run, "resume"), 0));
        assert!(!event_types(&events).contains(&"checkpoint"));
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        assert!(!event_types(&journal).contains(&"checkpoint"));
        for record in journal {
            let TestJson::Object(fields) = record else {
                panic!("expected a journal object")
            };
            for (key, _) in fields {
                assert!(key != "checkpoint" && !key.ends_with("_tree"), "{key}");
            }
        }
        assert_eq!(read(run.join("tmp/effects")), "prefix\n");
        assert_eq!(read(run.join("workspace/left")), "untracked\n");
        assert_eq!(read(run.join("workspace/result")), "saved-child\n");
        assert_eq!(read(root.join("notes")), "later");
        let patch = success(&mut action(&run, "diff"));
        for change in ["+initial", "+changed", "b/left", "b/right", "+saved-child"] {
            assert!(patch.contains(change), "{patch}");
        }
    }

    #[test]
    fn isolated_resume_preserves_returned_paths_with_spaces() {
        let temp = repo("isolation-resume-paths");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (return (artifact "final draft.md"))"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"
(run-file answer "child.dfl")
(parallel
  (shell work "echo \"$DFL_WORKSPACE/work draft.md\"")
  (shell scratch "echo \"$DFL_TMP_DIR/tmp draft.md\""))
(shell """
  set -e
  test -f ready || { touch ready; exit 1; }
  printf written > "$ANSWER"
  printf written > "$WORK"
  printf written > "$SCRATCH"
  """
  :env (("ANSWER" "{{output:answer}}")
        ("WORK" "{{output:work}}")
        ("SCRATCH" "{{output:scratch}}")))"#,
        );
        refused(cmd.arg("--isolate"));
        let run = only_run_dir(root);
        let paths = [
            "artifacts/final draft.md",
            "workspace/work draft.md",
            "tmp/tmp draft.md",
        ];
        for path in paths {
            assert!(!run.join(path).exists(), "{path}");
        }
        success(&mut action(&run, "resume"));
        for path in paths {
            assert_eq!(read(run.join(path)), "written", "{path}");
        }
    }

    #[test]
    fn unavailable_snapshot_never_falls_back_to_original_workspace() {
        let temp = TempDir::new("isolation-no-git");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "touch unexpected")"#);
        refused(cmd.arg("--isolate"));
        assert!(!root.join("unexpected").exists());

        let temp = repo("isolation-missing-workspace");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "touch partial; exit 1")"#);
        refused(cmd.arg("--isolate"));
        let run = only_run_dir(root);
        assert!(run.join("workspace/partial").exists());
        fs::remove_dir_all(run.join("workspace")).unwrap();
        refused(&mut action(&run, "workspace"));
        refused(&mut action(&run, "resume"));
        assert!(!root.join("partial").exists());
    }
}

#[cfg(unix)]
mod gates {
    use super::run_isolation::{
        action, git, jsonl, read, refused, repo, workflow, workflow_with_header,
    };
    use super::*;

    fn gate(root: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dfl"));
        cmd.arg("gate").args(args).arg("--workspace").arg(root);
        cmd
    }

    fn pending(events: &[TestJson]) -> &TestJson {
        let requests = events_of(events, "gate_pending");
        assert_eq!(requests.len(), 1, "{events:?}");
        assert!(!requests[0].str_field("request_id").is_empty());
        requests[0]
    }

    fn decide(root: &Path, request: &TestJson, action: &str) -> Command {
        gate(
            root,
            &[
                request.str_field("run_id"),
                action,
                "--request",
                request.str_field("request_id"),
            ],
        )
    }

    #[test]
    fn notifications_are_saved_before_resume_and_gate_without_reloading_config() {
        let temp = TempDir::new("saved-notifications");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "(set :notifications terminal :bell #f)",
            r#"(shell "test -f ready") (gate review "Continue?")"#,
        );
        refused(&mut cmd);
        let run = only_run_dir(root);
        let journal = read(run.join("journal.jsonl"));
        let meta = journal.lines().next().unwrap();
        assert!(meta.contains(r#""notifications":"terminal""#), "{meta}");
        assert!(meta.contains(r#""bell":false"#), "{meta}");

        let init = root.join("init.dfl");
        fs::write(&init, "(dfl 1) (set :notifications invalid)").unwrap();
        fs::write(root.join("ready"), "").unwrap();
        let events = jsonl(action(&run, "resume").env("DFL_CONFIG", &init), 3);
        jsonl(
            decide(root, pending(&events), "approve").env("DFL_CONFIG", &init),
            0,
        );
    }

    #[test]
    fn for_in_resumes_each_gate_with_its_local_binding_and_propagates_return() {
        let temp = TempDir::new("for-in-gates");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"(for-in task ("A" "B" "C") :parallel 1
  (shell "printf '{{task}}' >> history")
  (gate review "Review {{task}}")
  (if (equal? (param "task") "B") (return (param "task"))))
(fail "return did not exit the workflow")"#,
        );
        let first = jsonl(&mut cmd, 3);
        assert_eq!(read(root.join("history")), "A");
        let second = jsonl(&mut decide(root, pending(&first), "approve"), 3);
        assert_eq!(read(root.join("history")), "AB");
        assert_ne!(
            pending(&first).str_field("request_id"),
            pending(&second).str_field("request_id")
        );
        let done = jsonl(&mut decide(root, pending(&second), "approve"), 0);
        assert_eq!(events_of(&done, "return")[0].str_field("text"), "B");
        assert_eq!(read(root.join("history")), "AB");
    }

    #[test]
    fn parallel_for_in_rejects_child_gates_before_child_side_effects() {
        let temp = TempDir::new("for-in-child-gate");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (shell "touch entered") (if #f (gate review "Inspect"))"#,
        )
        .unwrap();
        let output = workflow(
            root,
            "",
            r#"(for-in task ("A") :parallel 3 (run-file "child.dfl"))"#,
        )
        .output()
        .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("gate") && stderr.contains("parallel"),
            "{stderr}"
        );
        assert!(!root.join("entered").exists());
    }

    #[test]
    fn gate_uses_static_source_snapshots_but_resolves_plain_scripts_at_execution() {
        for mode in ["--no-isolate", "--isolate"] {
            let temp = repo("static-sources");
            let root = &temp.path;
            fs::write(
                root.join("library.dfl"),
                r#"(dfl 1 :type library) (agent writer :instructions #"rules")"#,
            )
            .unwrap();
            fs::write(root.join("rules"), "original").unwrap();
            fs::write(root.join("child.dfl"), r#"(dfl 1) (run-script #"step.sh")"#).unwrap();
            write_executable(
                &root.join("step.sh"),
                "#!/bin/sh\nprintf bundled >> calls\n",
            );
            fs::write(root.join("live.sh"), "exit 1").unwrap();
            let mut cmd = workflow(
                root,
                "",
                r#"(include "library.dfl")
(gate review "Continue?")
(run writer "Record instructions.")
(run-file #"child.dfl")
(run-script "live.sh" :interpreter "/bin/sh")
(run-script (artifact "live.sh") :interpreter "/bin/sh")"#,
            );
            let events = jsonl(
                cmd.args([
                    mode,
                    "--agent-command",
                    r#"printf '%s' "$DFL_AGENT_INSTRUCTIONS" > calls"#,
                ]),
                3,
            );
            let run = only_run_dir(root);
            let work = if mode == "--isolate" {
                run.join("workspace")
            } else {
                root.clone()
            };
            for name in ["task.dfl", "library.dfl", "rules", "child.dfl", "step.sh"] {
                fs::remove_file(work.join(name)).unwrap();
                if work != *root {
                    fs::remove_file(root.join(name)).unwrap();
                }
            }
            fs::write(work.join("live.sh"), "printf workspace >> calls").unwrap();
            fs::write(run.join("artifacts/live.sh"), "printf artifact >> calls").unwrap();
            jsonl(&mut decide(root, pending(&events), "approve"), 0);
            assert_eq!(read(work.join("calls")), "originalbundledworkspaceartifact");
        }
    }

    fn python3_available() -> bool {
        match Command::new("python3").arg("--version").output() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping Python resource coverage: python3 not found");
                false
            }
            result => result.unwrap().status.success(),
        }
    }

    #[test]
    fn gate_resumes_resource_python_script_with_original_modules_and_packages() {
        if !python3_available() {
            return;
        }
        for mode in ["--no-isolate", "--isolate"] {
            let temp = repo("python-sources");
            let root = &temp.path;
            let lib = root.join("lib");
            fs::create_dir_all(lib.join("rules/nested")).unwrap();
            fs::write(
                lib.join("fix.py"),
                "import audit\nfrom pathlib import Path\nPath('result').write_text(audit.answer)\n",
            )
            .unwrap();
            fs::write(
                lib.join("audit.py"),
                "import decisions\nfrom rules.nested import suffix\nanswer = decisions.value + suffix\n",
            )
            .unwrap();
            fs::write(lib.join("decisions.py"), "value = 'original'\n").unwrap();
            fs::write(lib.join("rules/__init__.py"), "prefix = ':'\n").unwrap();
            fs::write(
                lib.join("rules/nested/__init__.py"),
                "from .. import prefix\nfrom .label import text\nsuffix = prefix + text\n",
            )
            .unwrap();
            fs::write(lib.join("rules/nested/label.py"), "text = 'approved'\n").unwrap();
            let mut cmd = workflow(
                root,
                "",
                r#"(gate review "Continue?")
(run-script #"lib/fix.py" :interpreter "python3")"#,
            );
            let events = jsonl(cmd.arg(mode), 3);
            let work = if mode == "--isolate" {
                only_run_dir(root).join("workspace")
            } else {
                root.clone()
            };
            let change_modules = |dir: &Path| {
                let lib = dir.join("lib");
                fs::write(lib.join("decisions.py"), "value = 'changed'\n").unwrap();
                fs::remove_file(lib.join("audit.py")).unwrap();
                fs::remove_dir_all(lib.join("rules")).unwrap();
            };
            change_modules(root);
            if work != *root {
                change_modules(&work);
            }
            jsonl(&mut decide(root, pending(&events), "approve"), 0);
            assert_eq!(read(work.join("result")), "original:approved");
        }
    }

    fn source_copies(run: &Path) -> Vec<Vec<u8>> {
        fs::read_dir(run.join("sources"))
            .unwrap()
            .map(|entry| fs::read(entry.unwrap().path()).unwrap())
            .collect()
    }

    #[test]
    fn resource_script_keeps_siblings_when_its_directory_is_the_program_workspace() {
        for mode in ["--no-isolate", "--isolate"] {
            let temp = repo("script-workspace");
            let root = &temp.path;
            let lib = root.join("lib");
            for skipped in [".dfl/runs", "node_modules", ".venv", "__pycache__"] {
                fs::create_dir_all(lib.join(skipped)).unwrap();
                fs::write(lib.join(skipped).join("ignored"), "excluded").unwrap();
            }
            fs::write(lib.join("input"), "original").unwrap();
            std::os::unix::fs::symlink("input", lib.join("link")).unwrap();
            fs::write(
                lib.join("task.sh"),
                r#"set -eu
here=$(dirname "$0")
test ! -L "$here/link"
test ! -e "$here/link"
cat "$here/input" >> result
"#,
            )
            .unwrap();
            let mut cmd = workflow_with_header(
                root,
                "",
                r#" :workspace "lib""#,
                r#"(run-script #"lib/task.sh" :interpreter "/bin/sh")
(gate review "Continue?")
(run-script #"lib/task.sh" :interpreter "/bin/sh")"#,
            );
            let events = jsonl(cmd.arg(mode), 3);
            let run = only_run_dir(&lib);
            let copies = source_copies(&run);
            assert_eq!(copies.len(), 3, "{mode}: only workflow, script and input");
            assert!(copies.iter().any(|bytes| bytes == b"original"));
            let work = if mode == "--isolate" {
                run.join("workspace")
            } else {
                lib.clone()
            };
            assert_eq!(read(work.join("result")), "original");
            for name in ["task.sh", "input"] {
                fs::remove_file(lib.join(name)).unwrap();
                if work != lib {
                    fs::remove_file(work.join(name)).unwrap();
                }
            }
            jsonl(&mut decide(root, pending(&events), "approve"), 0);
            assert_eq!(read(work.join("result")), "originaloriginal");
        }
    }

    #[test]
    fn script_workspace_tree_does_not_freeze_a_child_before_first_load() {
        for mode in ["--no-isolate", "--isolate"] {
            let temp = repo("script-workspace-child");
            let root = &temp.path;
            let lib = root.join("lib");
            fs::create_dir_all(lib.join("nested")).unwrap();
            fs::write(lib.join("child.dfl"), r#"(dfl 1) (fail "stale child")"#).unwrap();
            fs::write(lib.join("nested/step.sh"), "exit 1").unwrap();
            fs::write(lib.join("nested/data"), "original").unwrap();
            fs::write(
                lib.join("task.sh"),
                r#"set -eu
printf '%s' '(dfl 1) (run-script #"nested/step.sh" :interpreter "/bin/sh")' > child.dfl
printf '%s' 'cat "$(dirname "$0")/data" >> result' > nested/step.sh
printf updated > nested/data
cat "$(dirname "$0")/nested/data" >> result
"#,
            )
            .unwrap();
            let mut cmd = workflow_with_header(
                root,
                "",
                r#" :workspace "lib""#,
                r#"(run-script #"lib/task.sh" :interpreter "/bin/sh")
(run-file "child.dfl")
(gate review "Continue?")
(run-file "child.dfl")"#,
            );
            let events = jsonl(cmd.arg(mode), 3);
            let work = if mode == "--isolate" {
                only_run_dir(&lib).join("workspace")
            } else {
                lib
            };
            assert_eq!(read(work.join("result")), "originalupdated", "{mode}");
            fs::remove_file(work.join("child.dfl")).unwrap();
            fs::remove_dir_all(work.join("nested")).unwrap();
            jsonl(&mut decide(root, pending(&events), "approve"), 0);
            assert_eq!(
                read(work.join("result")),
                "originalupdatedupdated",
                "{mode}"
            );
        }
    }

    #[test]
    fn script_workspace_does_not_capture_redirected_run_storage() {
        let temp = TempDir::new("script-workspace-linked-state");
        let root = &temp.path;
        let lib = root.join("lib");
        fs::create_dir_all(lib.join("state/runs")).unwrap();
        std::os::unix::fs::symlink("state", lib.join(".dfl")).unwrap();
        fs::write(lib.join("state/runs/private"), "previous run").unwrap();
        fs::write(lib.join("task.sh"), "exit 0").unwrap();
        let mut cmd = workflow_with_header(
            root,
            "",
            r#" :workspace "lib""#,
            r#"(run-script #"lib/task.sh" :interpreter "/bin/sh")"#,
        );
        jsonl(cmd.arg("--no-isolate"), 0);
        let copies = source_copies(&only_run_dir(&lib));
        assert_eq!(copies.len(), 2, "only workflow and script");
    }

    #[test]
    fn gate_resumes_nested_workflow_with_the_complete_workflows_tree() {
        for mode in ["--no-isolate", "--isolate"] {
            let temp = repo("workflow-tree");
            let root = &temp.path;
            // Keep the fixture (including its fake .git) out of the Git checkout.
            fs::write(root.join(".gitignore"), "/.dfl/workflows/\n").unwrap();
            let tree = root.join(".dfl/workflows");
            let sub = tree.join("sub");
            fs::create_dir_all(&sub).unwrap();
            fs::create_dir(tree.join("data")).unwrap();
            let init = root.join("init.dfl");
            fs::write(&init, "(dfl 1)\n").unwrap();
            let task = sub.join("task.dfl");
            fs::write(
                &task,
                r#"(dfl 1)
(gate review "Continue?")
(run-script #"step.sh" :interpreter "/bin/bash")"#,
            )
            .unwrap();
            fs::write(
                sub.join("step.sh"),
                r#"set -eu
here=$(dirname "$0")
source "$here/helper.sh"
for skipped in .git .venv node_modules __pycache__ file-link dir-link; do
    [[ ! -e "$here/../$skipped" && ! -L "$here/../$skipped" ]]
done
emit "$here/../data/input.bin" > result
"#,
            )
            .unwrap();
            fs::write(sub.join("helper.sh"), "emit() { cat \"$1\"; }\n").unwrap();
            fs::write(tree.join("data/input.bin"), b"\x00\xffinput").unwrap();
            fs::write(tree.join("unused.txt"), "unused text").unwrap();
            fs::write(tree.join("data/unused.bin"), b"\xff\x00unused").unwrap();
            for name in [".git", ".venv", "node_modules", "__pycache__"] {
                fs::create_dir(tree.join(name)).unwrap();
                fs::write(tree.join(name).join("ignored"), "excluded content").unwrap();
            }
            std::os::unix::fs::symlink("unused.txt", tree.join("file-link")).unwrap();
            std::os::unix::fs::symlink("data", tree.join("dir-link")).unwrap();

            let events = jsonl(cli_run(&task, root, None, &init).arg(mode), 3);
            let run = only_run_dir(root);
            let copies = source_copies(&run);
            assert!(copies.iter().any(|bytes| bytes == b"unused text"));
            assert!(copies.iter().any(|bytes| bytes == b"\xff\x00unused"));
            assert!(!copies.iter().any(|bytes| bytes == b"excluded content"));

            fs::remove_dir_all(tree).unwrap();
            let work = if mode == "--isolate" {
                let work = run.join("workspace");
                let private_tree = work.join(".dfl/workflows");
                if private_tree.exists() {
                    fs::remove_dir_all(private_tree).unwrap();
                }
                work
            } else {
                root.clone()
            };
            jsonl(&mut decide(root, pending(&events), "approve"), 0);
            assert_eq!(fs::read(work.join("result")).unwrap(), b"\x00\xffinput");
        }
    }

    #[test]
    fn standalone_workflow_does_not_snapshot_unrelated_project_files() {
        let temp = repo("standalone-sources");
        let root = &temp.path;
        fs::write(root.join("unrelated.bin"), b"\xff\x00private").unwrap();
        fs::write(root.join("task.sh"), "exit 0").unwrap();
        fs::create_dir_all(root.join(".private/bin")).unwrap();
        fs::write(root.join(".private/bin/secret"), "never copy").unwrap();
        fs::write(root.join(".private/bin/step.sh"), "exit 1").unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(gate review "Continue?")
(run-script #"task.sh" :interpreter "/bin/bash")
(run-script #".private/bin/step.sh" :interpreter "/bin/bash")"#,
        );
        jsonl(cmd.arg("--no-isolate"), 3);
        let copies = source_copies(&only_run_dir(root));
        assert_eq!(copies.len(), 3);
        assert!(copies.contains(&fs::read(root.join("task.dfl")).unwrap()));
        assert!(copies.iter().any(|bytes| bytes == b"exit 0"));
        assert!(copies.iter().any(|bytes| bytes == b"exit 1"));
    }

    #[test]
    fn resource_python_script_does_not_bundle_escaping_module_symlink() {
        if !python3_available() {
            return;
        }
        let temp = repo("python-escape");
        let outside = TempDir::new("outside-python");
        let root = &temp.path;
        fs::create_dir(root.join("lib")).unwrap();
        let target = outside.path.join("secret.py");
        fs::write(&target, "value = 'outside'\n").unwrap();
        std::os::unix::fs::symlink(target, root.join("lib/secret.py")).unwrap();
        fs::write(
            root.join("lib/fix.py"),
            r#"from pathlib import Path
secret = Path(__file__).with_name('secret.py')
if secret.exists() or secret.is_symlink():
    raise RuntimeError('escaping module was bundled')
"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(run-script #"lib/fix.py" :interpreter "python3")"#,
        );
        jsonl(cmd.arg("--no-isolate"), 0);
    }

    #[test]
    fn dynamic_children_and_dependencies_are_frozen_at_first_load() {
        for mode in ["--no-isolate", "--isolate"] {
            for locator in [r#""child.dfl""#, r#"(artifact "child.dfl")"#] {
                let temp = repo("dynamic-sources");
                let root = &temp.path;
                let mut cmd = workflow(
                    root,
                    "",
                    &format!(
                        r#"(gate start "Provide the child.")
(run-file {locator})
(run-file {locator})"#
                    ),
                );
                let events = jsonl(cmd.arg(mode), 3);
                let run = only_run_dir(root);
                let work = if mode == "--isolate" {
                    run.join("workspace")
                } else {
                    root.clone()
                };
                let base = if locator.starts_with('(') {
                    run.join("artifacts")
                } else {
                    work.clone()
                };
                fs::write(
                    base.join("child.dfl"),
                    r#"(dfl 1)
(include #"lib.dfl")
(shell "test -f ready")
(run-script #"nested.sh" :interpreter "/bin/sh")"#,
                )
                .unwrap();
                fs::write(base.join("lib.dfl"), "(dfl 1 :type library) (agent a)").unwrap();
                fs::write(base.join("nested.sh"), "printf original >> calls").unwrap();
                jsonl(&mut decide(root, pending(&events), "approve"), 1);
                fs::write(base.join("child.dfl"), "(dfl 1) (return)").unwrap();
                fs::remove_file(base.join("lib.dfl")).unwrap();
                fs::write(base.join("nested.sh"), "printf changed >> calls").unwrap();
                fs::write(work.join("ready"), "").unwrap();
                jsonl(&mut action(&run, "resume"), 0);
                assert_eq!(
                    read(work.join("calls")),
                    "originaloriginal",
                    "{mode} {locator}"
                );
            }
        }
    }

    #[test]
    fn incomplete_snapshot_cannot_be_mistaken_for_a_legacy_run() {
        let temp = TempDir::new("incomplete-root-snapshot");
        let root = &temp.path;
        jsonl(&mut workflow(root, "", r#"(shell "touch unexpected")"#), 0);
        let run = only_run_dir(root);
        let journal = run.join("journal.jsonl");
        let records = read(&journal);
        fs::write(&journal, format!("{}\n", records.lines().next().unwrap())).unwrap();
        fs::remove_file(root.join("unexpected")).unwrap();
        jsonl(&mut action(&run, "resume"), 1);
        assert!(!root.join("unexpected").exists());
    }

    #[test]
    fn dynamic_child_alias_reuses_the_original_target_bytes() {
        let temp = TempDir::new("dynamic-alias");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (shell "printf original >> calls")"#,
        )
        .unwrap();
        std::os::unix::fs::symlink("child.dfl", root.join("alias.dfl")).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(run-file "child.dfl")
(shell "echo changed > child.dfl")
(run-file "alias.dfl")"#,
        );
        jsonl(&mut cmd, 0);
        assert_eq!(read(root.join("calls")), "originaloriginal");
    }

    #[test]
    fn resume_requires_an_exact_unsigned_integer_sources_ready_count() {
        let temp = TempDir::new("sources-ready-count");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "test -f ready && touch continued")"#);
        jsonl(&mut cmd, 1);
        let run = only_run_dir(root);
        let journal = run.join("journal.jsonl");
        let records = read(&journal);
        let valid = r#"{"type":"sources_ready","count":1}"#;
        assert!(records.lines().any(|line| line == valid));
        fs::write(root.join("ready"), "").unwrap();

        for invalid in [
            r#"{"type":"sources_ready","count":1.5}"#,
            r#"{"type":"sources_ready","count":1.0}"#,
            r#"{"type":"sources_ready","count":-1}"#,
            r#"{"type":"sources_ready","count":"1"}"#,
            r#"{"type":"sources_ready"}"#,
            r#"{"type":"sources_ready","count":2}"#,
        ] {
            fs::write(&journal, records.replace(valid, invalid)).unwrap();
            let out = action(&run, "resume").output().unwrap();
            assert_eq!(out.status.code(), Some(1), "{invalid}: {out:?}");
            assert!(!root.join("continued").exists(), "{invalid}");
        }

        fs::write(&journal, records).unwrap();
        jsonl(&mut action(&run, "resume"), 0);
        assert!(root.join("continued").exists());
    }

    #[test]
    fn missing_source_record_blocks_resume_even_when_original_exists() {
        for dynamic in [false, true] {
            let temp = TempDir::new("missing-static-source");
            let root = &temp.path;
            let script = root.join("step.sh");
            fs::write(&script, "printf original > calls").unwrap();
            let body = r#"(shell "test -f ready")
(run-script #"step.sh" :interpreter "/bin/sh")"#;
            fs::write(root.join("child.dfl"), format!("(dfl 1) {body}")).unwrap();
            let mut cmd = workflow(
                root,
                "",
                if dynamic {
                    r#"(run-file "child.dfl")"#
                } else {
                    body
                },
            );
            jsonl(&mut cmd, 1);
            let run = only_run_dir(root);
            let journal = run.join("journal.jsonl");
            let records = read(&journal);
            let mut lines: Vec<_> = records.split_inclusive('\n').collect();
            let before = lines.len();
            lines.retain(|line| {
                !(line.contains(r#""type":"source""#) && line.contains("/step.sh\""))
            });
            assert_eq!(lines.len(), before - 1);
            fs::write(journal, lines.concat()).unwrap();
            fs::write(script, "printf changed > calls").unwrap();
            fs::write(root.join("ready"), "").unwrap();
            jsonl(&mut action(&run, "resume"), 1);
            assert!(!root.join("calls").exists());
        }
    }

    #[test]
    fn symlinked_header_workspace_resumes_with_saved_workspace_include() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("workspace-link-source");
        let root = &temp.path;
        let work = root.join("real");
        fs::create_dir(&work).unwrap();
        symlink("real", root.join("alias")).unwrap();
        let library = work.join("library.dfl");
        symlink("original.dfl", &library).unwrap();
        fs::write(
            &library,
            r#"(dfl 1 :type library) (agent writer :instructions "original")"#,
        )
        .unwrap();
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (include "library.dfl") (run writer "Record instructions.")"#,
        )
        .unwrap();
        let mut cmd = workflow_with_header(
            root,
            "",
            r#" :workspace "alias""#,
            r#"(shell "test -f ready")
(run-file #"child.dfl")"#,
        );
        jsonl(
            cmd.args([
                "--agent-command",
                r#"printf '%s' "$DFL_AGENT_INSTRUCTIONS" > calls"#,
            ]),
            1,
        );
        let run = only_run_dir(&work);
        fs::remove_file(library).unwrap();
        fs::write(
            work.join("library.dfl"),
            r#"(dfl 1 :type library) (agent writer :instructions "changed")"#,
        )
        .unwrap();
        fs::write(work.join("ready"), "").unwrap();
        jsonl(
            &mut cli_resume(run.file_name().unwrap().to_str().unwrap(), root),
            0,
        );
        assert_eq!(read(work.join("calls")), "original");
    }

    #[test]
    fn dynamic_child_reuses_original_script_bytes_through_second_symlink() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("script-source-alias");
        let root = &temp.path;
        let script = root.join("step.sh");
        fs::write(&script, "printf original >> calls").unwrap();
        symlink("step.sh", root.join("first.sh")).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(shell "test -f ready")
(run-script #"first.sh" :interpreter "/bin/sh")
(run-file "child.dfl")"#,
        );
        jsonl(&mut cmd, 1);
        let run = only_run_dir(root);
        fs::write(script, "printf changed >> calls").unwrap();
        symlink("step.sh", root.join("second.sh")).unwrap();
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (run-script #"second.sh" :interpreter "/bin/sh")"#,
        )
        .unwrap();
        fs::write(root.join("ready"), "").unwrap();
        jsonl(&mut action(&run, "resume"), 0);
        assert_eq!(read(root.join("calls")), "originaloriginal");
    }

    #[test]
    fn symlinked_sources_directory_blocks_resume_even_with_intact_copies() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("sources-directory-link");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "test -f ready && touch continued")"#);
        jsonl(&mut cmd, 1);
        let run = only_run_dir(root);
        let sources = run.join("sources");
        let moved = root.join("moved-sources");
        fs::rename(&sources, &moved).unwrap();
        symlink(moved, sources).unwrap();
        fs::write(root.join("ready"), "").unwrap();
        jsonl(&mut action(&run, "resume"), 1);
        assert!(!root.join("continued").exists());
    }

    #[test]
    fn corrupt_source_snapshot_blocks_resume_without_falling_back_to_original() {
        let temp = TempDir::new("corrupt-source");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(shell "test -f ready && touch continued")"#);
        jsonl(&mut cmd, 1);
        let run = only_run_dir(root);
        let original = read(root.join("task.dfl"));
        let snapshot = fs::read_dir(run.join("sources"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| entry.file_type().unwrap().is_file() && read(entry.path()) == original)
            .unwrap()
            .path();
        fs::remove_file(&snapshot).unwrap();
        fs::write(&snapshot, r#"(dfl 1) (shell "touch corrupted")"#).unwrap();
        fs::write(root.join("ready"), "").unwrap();
        jsonl(&mut action(&run, "resume"), 1);
        assert!(!root.join("continued").exists());
        assert!(!root.join("corrupted").exists());
    }

    #[test]
    fn isolated_gate_resumes_when_both_workspaces_lose_the_original_sources() {
        let temp = repo("isolated-gate-sources");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (shell "touch continued")"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(shell "rm task.dfl child.dfl")
(gate review "Continue?")
(run-file #"child.dfl")"#,
        );
        let events = jsonl(cmd.arg("--isolate"), 3);
        let run = only_run_dir(root);
        fs::remove_file(root.join("task.dfl")).unwrap();
        fs::remove_file(root.join("child.dfl")).unwrap();
        assert!(!run.join("workspace/continued").exists());
        jsonl(&mut decide(root, pending(&events), "approve"), 0);
        assert!(run.join("workspace/continued").is_file());
    }

    #[test]
    fn isolated_gate_comments_preserve_paths_and_prose_across_pauses() {
        let temp = repo("isolation-gate-comments");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"
(gate work "Choose a workspace file.")
(gate result "Choose an artifact.")
(gate scratch "Choose a scratch file.")
(gate external "Choose an external file.")
(gate prose "Add a note.")
(gate multiline "Add details.")
(gate empty "Approve without a comment.")
(shell "echo original > 'work draft.md'")
(shell """
  set -e
  printf written > "$WORK"
  printf written > "$RESULT"
  printf written > "$SCRATCH"
  """
  :env (("WORK" "{{output:work}}")
        ("RESULT" "{{output:result}}")
        ("SCRATCH" "{{output:scratch}}")))"#,
        );
        let mut events = jsonl(cmd.arg("--isolate"), 3);
        let run = only_run_dir(root);
        let paths = [
            "workspace/work draft.md",
            "artifacts/final draft.md",
            "tmp/tmp draft.md",
        ];
        let mut comments = paths
            .map(|path| run.join(path).display().to_string())
            .to_vec();
        comments.extend([
            format!("{}-other/artifacts/result", run.display()),
            format!("See {}/workspace/work draft.md", run.display()),
            format!("{}/artifacts/result\nMore text", run.display()),
        ]);
        for comment in &comments {
            events = jsonl(decide(root, pending(&events), "approve").arg(comment), 3);
        }
        jsonl(&mut decide(root, pending(&events), "approve"), 0);
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        let decisions = events_of(&journal, "gate_decision");
        assert_eq!(decisions.len(), 7);
        assert_eq!(decisions[6].get("comment"), Some(&TestJson::Null));
        for (decision, expected) in decisions.iter().zip(comments) {
            assert_eq!(decision.str_field("comment"), expected);
        }
        for path in paths {
            assert_eq!(read(run.join(path)), "written", "{path}");
        }
    }

    #[test]
    fn direct_gate_can_be_listed_inspected_and_approved_through_an_internal_dfl_link() {
        let temp = TempDir::new("gate-internal-link");
        let root = &temp.path;
        fs::create_dir(root.join("state")).unwrap();
        std::os::unix::fs::symlink("state", root.join(".dfl")).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(gate review "Review.") (shell "echo approved >> history")"#,
        );
        let started = jsonl(&mut cmd, 3);
        let request = pending(&started);
        let id = request.str_field("run_id");
        for args in [&[][..], &[id][..]] {
            let events = jsonl(&mut gate(root, args), 0);
            let inspected = pending(&events);
            assert_eq!(inspected.str_field("run_id"), id);
            assert_eq!(
                inspected.str_field("request_id"),
                request.str_field("request_id")
            );
        }
        assert!(!root.join("history").exists());
        let done = jsonl(&mut decide(root, request, "approve"), 0);
        assert_eq!(events_of(&done, "gate_resolved").len(), 1);
        assert_eq!(read(root.join("history")), "approved\n");
    }

    #[test]
    fn gate_rejects_an_alias_id_and_a_run_moved_outside_its_workspace() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new("gate-ownership");
        let root = temp.path.join("project");
        fs::create_dir(&root).unwrap();
        let mut cmd = workflow(&root, "", r#"(gate review "Review.")"#);
        let started = jsonl(&mut cmd, 3);
        let request = pending(&started);
        let id = request.str_field("run_id");
        symlink(id, root.join(".dfl/runs/alias")).unwrap();
        jsonl(&mut gate(&root, &["alias"]), 1);
        jsonl(&mut gate(&root, &["alias", "approve"]), 1);

        // The parent can locate the run, but it is outside the recorded workspace.
        fs::rename(root.join(".dfl"), temp.path.join(".dfl")).unwrap();
        symlink("../.dfl", root.join(".dfl")).unwrap();
        for base in [&root, &temp.path] {
            jsonl(&mut gate(base, &[id]), 1);
            jsonl(&mut decide(base, request, "approve"), 1);
        }
    }

    #[test]
    fn isolated_gate_rejects_even_an_internal_dfl_redirect() {
        let temp = repo("gate-isolated-link");
        let root = &temp.path;
        let mut cmd = workflow(root, "", r#"(gate review "Review.")"#);
        let started = jsonl(cmd.arg("--isolate"), 3);
        let request = pending(&started);
        fs::rename(root.join(".dfl"), root.join("state")).unwrap();
        std::os::unix::fs::symlink("state", root.join(".dfl")).unwrap();
        jsonl(&mut gate(root, &[request.str_field("run_id")]), 1);
        jsonl(&mut decide(root, request, "approve"), 1);
    }

    #[test]
    fn selected_is_false_for_a_skipped_gate_and_true_for_the_chosen_id() {
        let temp = TempDir::new("gate-conditional-selection");
        let root = &temp.path;
        let steps = r#"
(if (exists? "ask") (gate checks "Choose checks." :choices ((unit "Unit"))))
(if (selected? "checks" "unit") (return "selected") (return "skipped"))"#;
        let skipped = jsonl(&mut workflow(root, "", steps), 0);
        assert_eq!(
            events_of(&skipped, "return")[0].str_field("text"),
            "skipped"
        );

        fs::write(root.join("ask"), "").unwrap();
        let started = jsonl(&mut workflow(root, "", steps), 3);
        let done = jsonl(
            decide(root, pending(&started), "approve").args(["--select", "unit"]),
            0,
        );
        assert_eq!(events_of(&done, "return")[0].str_field("text"), "selected");
    }

    #[test]
    fn gate_choices_restore_exact_selections_and_output_after_another_pause() {
        let temp = TempDir::new("gate-choices-resume");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"
(gate checks "Choose checks."
  :choices ((unit "Unit") (units "Units") (docs "Docs") (lint "Lint"))
  :multiple #t :custom #t)
(gate review "Continue?")
(if (and (selected? "checks" "units") (selected? "checks" "docs")
         (not (selected? "checks" "unit")) (not (selected? "checks" "lint")))
  (shell "printf '%s' \"$ANSWER\" > answer" :env (("ANSWER" "{{output:checks}}"))))"#,
        );
        let started = jsonl(&mut cmd, 3);
        let paused = jsonl(
            decide(root, pending(&started), "approve")
                .args(["--select", "docs", "--select", "units", "--custom", "lint"]),
            3,
        );
        let review = pending(&paused);
        assert_eq!(review.str_field("gate"), "review");
        let journal = parse_jsonl_stdout(&read(only_run_dir(root).join("journal.jsonl")));
        let decisions = events_of(&journal, "gate_decision");
        assert_eq!(decisions.len(), 1);
        let mut ids = decisions[0].str_array_field("selected");
        ids.sort_unstable();
        assert_eq!(ids, ["docs", "units"]);
        assert_eq!(decisions[0].str_field("custom"), "lint");
        jsonl(&mut decide(root, review, "approve"), 0);
        assert_eq!(read(root.join("answer")), "units\ndocs\nlint");
    }

    #[test]
    fn gate_choices_refresh_reloads_dynamic_source_and_invalidates_old_answers() {
        let temp = TempDir::new("gate-choices-refresh");
        let root = &temp.path;
        let source = root.join("checks.json");
        fs::write(&source, r#"[{"id":"unit","label":"Unit"}]"#).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"
(gate checks "Choose checks." :choices "checks.json")
(if (selected? "checks" "docs") (shell "touch approved"))"#,
        );
        let started = jsonl(&mut cmd, 3);
        let first = pending(&started);
        let choices = first.get("choices").unwrap();
        assert_eq!(choices.array_field("items")[0].str_field("id"), "unit");
        fs::write(&source, r#"[{"id":"docs","label":"Docs"}]"#).unwrap();
        jsonl(decide(root, first, "approve").args(["--select", "unit"]), 1);
        let refreshed = jsonl(&mut decide(root, first, "refresh"), 3);
        let current = pending(&refreshed);
        assert_ne!(
            first.str_field("request_id"),
            current.str_field("request_id")
        );
        let choices = current.get("choices").unwrap();
        assert_eq!(choices.array_field("items")[0].str_field("id"), "docs");
        jsonl(decide(root, first, "approve").args(["--select", "docs"]), 1);
        jsonl(
            decide(root, current, "approve").args(["--select", "unit"]),
            1,
        );
        assert!(!root.join("approved").exists());
        jsonl(
            decide(root, current, "approve").args(["--select", "docs"]),
            0,
        );
        assert!(root.join("approved").exists());
    }

    #[test]
    fn gate_choices_invalid_answers_leave_the_same_request_pending() {
        let temp = TempDir::new("gate-choices-invalid");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"
(gate checks "Choose checks." :choices ((unit "Unit") (docs "Docs"))
  :multiple #t :custom #t)
(gate target "Choose one." :choices ((dev "Development") (prod "Production")))"#,
        );
        let started = jsonl(&mut cmd, 3);
        let checks = pending(&started);
        for args in [
            &[][..],
            &["--select", "unit", "--select", "unit"],
            &["--select", "unit", "--select", "unknown"],
            &["--custom", " \t "],
            &["comment"],
        ] {
            jsonl(decide(root, checks, "approve").args(args), 1);
        }
        jsonl(decide(root, checks, "reject").args(["--select", "unit"]), 1);
        let paused = jsonl(
            decide(root, checks, "approve").args(["--custom", "lint"]),
            3,
        );
        let target = pending(&paused);
        jsonl(decide(root, target, "approve").args(["--custom", "dev"]), 1);
        jsonl(
            decide(root, target, "approve").args(["--select", "dev", "--select", "prod"]),
            1,
        );
        jsonl(decide(root, target, "approve").args(["--select", "dev"]), 0);
        let journal = parse_jsonl_stdout(&read(only_run_dir(root).join("journal.jsonl")));
        assert_eq!(events_of(&journal, "gate_decision").len(), 2);
    }

    #[test]
    fn revisions_require_fresh_decisions_and_clear_previous_feedback_on_approval() {
        let temp = TempDir::new("gate-revisions");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"
(shell "echo draft >> history")
(gate review "Review the draft." :reads ("history")
  :on-revise (shell "echo \"$NOTE\" >> history" :env (("NOTE" "{{output:review}}"))))
(shell "echo approved:$NOTE >> history" :env (("NOTE" "{{output?:review}}")))"#,
        );
        let started = jsonl(&mut cmd, 3);
        let first = pending(&started);
        let id = first.str_field("run_id");
        assert_eq!(first.str_field("gate"), "review");
        assert_eq!(first.u64_field("round"), 1);
        let listed = gate(root, &[]).output().unwrap();
        assert!(listed.status.success(), "{listed:?}");
        assert!(String::from_utf8_lossy(&listed.stdout).contains(id));
        let inspected = jsonl(&mut gate(root, &[id]), 0);
        assert_eq!(
            pending(&inspected).str_field("request_id"),
            first.str_field("request_id")
        );
        jsonl(&mut cli_resume(id, root), 3);
        assert_eq!(read(root.join("history")), "draft\n");

        jsonl(decide(root, first, "revise").arg("   "), 1);
        let revised = jsonl(decide(root, first, "revise").arg("Add tests"), 3);
        assert_eq!(events_of(&revised, "gate_resolved").len(), 1);
        let second = pending(&revised);
        assert_eq!(second.u64_field("round"), 2);
        assert_ne!(
            first.str_field("request_id"),
            second.str_field("request_id")
        );
        jsonl(&mut decide(root, first, "approve"), 1);
        let feedback = root.join("feedback.txt");
        fs::write(&feedback, "Add docs\nInclude examples").unwrap();
        let revised = jsonl(
            decide(root, second, "revise").arg("--file").arg(feedback),
            3,
        );
        let third = pending(&revised);
        assert_eq!(third.u64_field("round"), 3);
        assert_ne!(
            second.str_field("request_id"),
            third.str_field("request_id")
        );
        let done = jsonl(&mut decide(root, third, "approve"), 0);
        assert_eq!(events_of(&done, "gate_resolved").len(), 1);
        assert!(events_of(&done, "gate_pending").is_empty());
        jsonl(&mut decide(root, third, "approve"), 1);
        let listed = gate(root, &[]).output().unwrap();
        assert!(listed.status.success(), "{listed:?}");
        assert!(!String::from_utf8_lossy(&listed.stdout).contains(id));
        assert_eq!(
            read(root.join("history")),
            "draft\nAdd tests\nAdd docs\nInclude examples\napproved:\n"
        );
    }

    #[test]
    fn contracts_check_reads_before_waiting_and_writes_only_on_approval() {
        let temp = TempDir::new("gate-contracts");
        let root = &temp.path;
        let mut cmd = workflow(
            root,
            "",
            r#"
(spec draft :format markdown :title "Draft" :sections ((section "Why" :nonempty #t)))
(spec final :format markdown :title "Final" :sections ((section "Scope" :nonempty #t)))
(gate edit "Finalize scope."
  :reads ((file "plan" :spec draft))
  :writes ((file "plan" :spec final) (artifact "signature" :spec final)))
(shell "touch implemented")"#,
        );
        let plan = root.join("plan");
        fs::write(&plan, "invalid").unwrap();
        assert!(events_of(&jsonl(&mut cmd, 1), "gate_pending").is_empty());
        fs::write(&plan, "# Draft\n## Why\nNeeded\n").unwrap();
        let started = jsonl(&mut cmd, 3);
        let original = pending(&started);
        let id = original.str_field("run_id");
        let signature = root.join(".dfl/runs").join(id).join("artifacts/signature");
        let valid = "# Final\n## Scope\nTests\n";
        fs::write(&plan, valid).unwrap();
        fs::write(&signature, valid).unwrap();
        // Both outputs pass, but the reviewed input has changed.
        jsonl(&mut decide(root, original, "approve"), 1);
        let refreshed = jsonl(&mut decide(root, original, "refresh"), 3);
        let current = pending(&refreshed);
        assert_ne!(
            original.str_field("request_id"),
            current.str_field("request_id")
        );
        jsonl(&mut decide(root, original, "approve"), 1);
        fs::remove_file(&signature).unwrap();
        jsonl(&mut decide(root, current, "approve"), 1);
        fs::write(&signature, "# Final\n## Scope\n").unwrap();
        jsonl(&mut decide(root, current, "approve"), 1);
        assert!(!root.join("implemented").exists());
        fs::write(&signature, valid).unwrap();
        jsonl(&mut decide(root, current, "approve"), 0);
        assert!(root.join("implemented").exists());
    }

    #[test]
    fn child_gate_preparation_errors_run_parent_fallback_before_any_request() {
        for gate in [
            r#"(gate review "Review." :reads ("missing"))"#,
            r#"(gate review "Review." :reads ((file "plan" :spec draft)))"#,
            r#"(gate review "Review {{prompt}}.")"#,
        ] {
            let temp = TempDir::new("gate-child-preparation");
            let root = &temp.path;
            fs::write(root.join("plan"), "# Draft\n## Why\n").unwrap();
            fs::write(
                root.join("child.dfl"),
                format!(
                    r#"(dfl 1)
(spec draft :format markdown :title "Draft" :sections ((section "Why" :nonempty #t)))
(log "entered child")
{gate}
(log "passed gate")"#
                ),
            )
            .unwrap();
            let mut cmd = workflow(
                root,
                "",
                r#"(run-file "child.dfl" :on-fail (log "caught"))
(log "continued")"#,
            );
            let events = jsonl(&mut cmd, 0);
            assert!(events_of(&events, "gate_pending").is_empty(), "{gate}");
            let messages: Vec<_> = events_of(&events, "log")
                .into_iter()
                .map(|event| event.str_field("message"))
                .collect();
            assert_eq!(messages, ["entered child", "caught", "continued"], "{gate}");
        }
    }

    #[test]
    fn open_child_gate_errors_leave_request_pending_without_parent_fallback() {
        let temp = TempDir::new("gate-child-pending");
        let root = &temp.path;
        fs::write(root.join("plan"), "draft").unwrap();
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1) (gate review "Review." :reads ("plan") :writes ("signature"))"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(run-file "child.dfl" :on-fail (shell "touch caught"))
(shell "touch continued")"#,
        );
        let start = jsonl(&mut cmd, 3);
        let request = pending(&start);
        jsonl(&mut decide(root, request, "approve"), 1);
        fs::remove_file(root.join("plan")).unwrap();
        jsonl(&mut decide(root, request, "refresh"), 1);
        jsonl(&mut decide(root, request, "reject"), 4);
        assert!(!root.join("caught").exists());
        assert!(!root.join("continued").exists());
    }

    #[test]
    fn nested_gate_suspends_parent_and_restores_outputs_across_iterations() {
        let temp = TempDir::new("gate-child");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1)
(if #t (seq (gate review "Review child.") (return (output "review"))))"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"
(gate review "Review parent.")
(until (contains? (read-file "history") "parent:stop") :max 2
  (run-file result "child.dfl" :on-fail (shell "touch caught"))
  (shell "echo $PARENT:$CHILD >> history"
    :env (("PARENT" "{{output:review}}") ("CHILD" "{{output?:result}}"))))"#,
        );
        let start = jsonl(&mut cmd, 3);
        let first = jsonl(decide(root, pending(&start), "approve").arg("parent"), 3);
        assert!(!root.join("history").exists());
        let second = jsonl(decide(root, pending(&first), "approve").arg("again"), 3);
        assert_eq!(read(root.join("history")), "parent:again\n");
        jsonl(&mut decide(root, pending(&first), "reject"), 1);
        jsonl(decide(root, pending(&second), "approve").arg("stop"), 0);
        assert_eq!(read(root.join("history")), "parent:again\nparent:stop\n");
        assert!(!root.join("caught").exists());
    }

    #[test]
    fn gate_rechecks_live_review_materials_but_uses_the_original_child_snapshot() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new("gate-retarget");
        let root = &temp.path;
        fs::write(
            root.join("review.dfl"),
            r#"(dfl 1) (gate review "Check." :writes ("out")) (shell "touch reviewed")"#,
        )
        .unwrap();
        fs::write(root.join("skip.dfl"), r#"(dfl 1) (shell "touch skipped")"#).unwrap();
        symlink("review.dfl", root.join("child.dfl")).unwrap();
        symlink("review.dfl", root.join("out")).unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(run-file "child.dfl" :on-fail (log "caught")) (shell "touch continued")"#,
        );
        let events = jsonl(&mut cmd, 3);
        let request = pending(&events);
        fs::remove_file(root.join("out")).unwrap();
        symlink("skip.dfl", root.join("out")).unwrap();
        jsonl(&mut decide(root, request, "approve"), 1);
        assert!(!root.join("continued").exists());
        fs::remove_file(root.join("out")).unwrap();
        symlink("review.dfl", root.join("out")).unwrap();
        fs::remove_file(root.join("child.dfl")).unwrap();
        symlink("skip.dfl", root.join("child.dfl")).unwrap();
        fs::remove_file(root.join("task.dfl")).unwrap();
        jsonl(&mut decide(root, request, "approve"), 0);
        assert!(!root.join("skipped").exists());
        assert!(root.join("reviewed").exists());
        assert!(root.join("continued").exists());
    }

    #[test]
    fn rejection_survives_cleanup_failure_and_never_falls_through_to_parent() {
        let temp = TempDir::new("gate-reject");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            r#"(dfl 1 :workspace "cleanup-dir")
(gate review "Review." :writes ("missing")
  :on-reject (seq
    (shell "echo $NOTE >> cleanup" :env (("NOTE" "{{output:review}}")))
    (shell "test -f ready")))
(shell "touch continued")"#,
        )
        .unwrap();
        let mut cmd = workflow(
            root,
            "",
            r#"(run-file "child.dfl" :on-fail (shell "touch caught"))
(shell "touch implemented")"#,
        );
        let dir = root.join("cleanup-dir");
        fs::create_dir(&dir).unwrap();
        let start = jsonl(&mut cmd, 3);
        let request = pending(&start);
        jsonl(decide(root, request, "revise").arg("No handler"), 1);
        let failed = jsonl(decide(root, request, "reject").arg("Declined"), 1);
        assert_eq!(events_of(&failed, "gate_resolved").len(), 1);
        assert!(!root.join("caught").exists());
        assert_eq!(read(dir.join("cleanup")), "Declined\n");
        fs::rename(&dir, root.join("away")).unwrap();
        jsonl(&mut cli_resume(request.str_field("run_id"), root), 1);
        fs::rename(root.join("away"), &dir).unwrap();
        fs::write(dir.join("ready"), "").unwrap();
        let resumed = jsonl(&mut cli_resume(request.str_field("run_id"), root), 4);
        assert!(events_of(&resumed, "gate_pending").is_empty());
        assert!(events_of(&resumed, "gate_resolved").is_empty());
        assert_eq!(read(dir.join("cleanup")), "Declined\n");
        assert!(!dir.join("continued").exists());
        for path in ["continued", "caught", "implemented"] {
            assert!(!root.join(path).exists(), "{path}");
        }
    }

    const INTERRUPTIBLE_GATE: &str = r#"(gate review "Review."
  :on-revise (seq
    (shell "echo started >> history")
    (shell "if ! test -f retry; then touch retry; sleep 30; fi")
    (shell "echo $NOTE >> history" :env (("NOTE" "{{output:review}}")))))"#;

    #[test]
    fn interrupted_revision_resumes_handler_without_requesting_another_decision() {
        let temp = TempDir::new("gate-interrupt");
        let root = &temp.path;
        assert_revision_resumes(root, workflow(root, "", INTERRUPTIBLE_GATE));
    }

    #[test]
    fn interrupted_child_gate_revision_bypasses_parent_fallback_and_resumes() {
        let temp = TempDir::new("gate-child-interrupt");
        let root = &temp.path;
        fs::write(
            root.join("child.dfl"),
            format!("(dfl 1)\n{INTERRUPTIBLE_GATE}"),
        )
        .unwrap();
        let cmd = workflow(
            root,
            "",
            r#"(run-file "child.dfl" :on-fail (shell "touch caught"))
(shell "touch continued")"#,
        );
        assert_revision_resumes(root, cmd);
        assert!(!root.join("caught").exists());
        assert!(root.join("continued").exists());
    }

    fn assert_revision_resumes(root: &Path, mut cmd: Command) {
        let started = jsonl(&mut cmd, 3);
        let first = pending(&started);
        let mut child = decide(root, first, "revise")
            .arg("Feedback")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_for(Duration::from_secs(5), || root
            .join("retry")
            .exists()));
        assert!(Command::new("kill")
            .arg("-INT")
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success());
        assert_eq!(child.wait().unwrap().code(), Some(130));
        assert!(!root.join("caught").exists());
        assert!(!root.join("continued").exists());
        let resumed = jsonl(&mut cli_resume(first.str_field("run_id"), root), 3);
        assert!(events_of(&resumed, "gate_resolved").is_empty());
        let next = pending(&resumed);
        assert_ne!(next.str_field("request_id"), first.str_field("request_id"));
        assert_eq!(next.u64_field("round"), 2);
        assert!(!root.join("continued").exists());
        jsonl(&mut decide(root, next, "approve"), 0);
        assert_eq!(read(root.join("history")), "started\nFeedback\n");
    }

    #[test]
    fn gate_rejects_required_and_optional_directories_in_real_and_dry_runs() {
        for input in [r#""draft""#, r#"(optional "draft")"#] {
            for dry in [false, true] {
                let temp = TempDir::new("gate-directory-input");
                let root = &temp.path;
                fs::create_dir(root.join("draft")).unwrap();
                let step = format!(r#"(gate review "Review." :reads ({input}))"#);
                let mut cmd = workflow(root, "", &step);
                if dry {
                    cmd.arg("--dry-run");
                }
                let out = cmd.args(["--output", "jsonl"]).output().unwrap();
                assert_eq!(out.status.code(), Some(1), "{step}, dry={dry}: {out:?}");
                let error = String::from_utf8_lossy(&out.stderr);
                assert!(
                    error.contains("draft") && error.contains("regular file"),
                    "{error}"
                );
                let events = parse_jsonl_stdout(std::str::from_utf8(&out.stdout).unwrap());
                assert!(events_of(&events, "gate_pending").is_empty());
                if dry {
                    assert!(events_of(&events, "gate").is_empty());
                    assert!(!only_run_dir(root).join("journal.jsonl").exists());
                }
            }
        }
    }

    #[test]
    fn gate_accepts_regular_and_absent_optional_inputs_without_requiring_outputs() {
        let temp = TempDir::new("gate-file-input");
        let root = &temp.path;
        fs::write(root.join("draft"), "Ready").unwrap();
        let step = r#"(gate review "Review."
  :reads ("draft" (optional "notes"))
  :writes ("decision" (artifact "signature")))"#;
        let dry = jsonl(workflow(root, "", step).arg("--dry-run"), 0);
        assert_eq!(event_types(&dry), vec!["gate"]);
        let run = only_run_dir(root);
        assert!(!run.join("journal.jsonl").exists());
        assert!(!run.join("artifacts/signature").exists());
        assert!(!root.join("decision").exists());
        assert!(!root.join("notes").exists());

        let started = jsonl(&mut workflow(root, "", step), 3);
        assert_eq!(pending(&started).str_field("gate"), "review");
    }

    #[test]
    fn gates_require_resumable_sequential_execution_and_dry_run_never_waits() {
        let temp = TempDir::new("gate-modes");
        let root = &temp.path;
        let step = r#"(gate review "Review.")"#;
        let mut cmd = workflow(root, "", step);
        let dry = jsonl(cmd.arg("--dry-run"), 0);
        assert!(events_of(&dry, "gate_pending").is_empty());
        let exec = cli_exec(&root.join("task.dfl"), root, &root.join("init.dfl"))
            .output()
            .unwrap();
        assert_eq!(exec.status.code(), Some(1), "{exec:?}");
        assert!(dfl::check_source(&format!("(dfl 1) (parallel {step} (log \"other\"))")).is_err());
        for (setup, target) in [
            ("", r#""child.dfl""#),
            (
                r#"(shell "cp child.dfl review.dfl \"$DFL_ARTIFACTS_DIR/\"")"#,
                r#"(artifact "child.dfl")"#,
            ),
        ] {
            let temp = TempDir::new("gate-dynamic-child");
            let root = &temp.path;
            fs::write(root.join("review.dfl"), format!("(dfl 1) {step}")).unwrap();
            let nested = r##"(run-file #"review.dfl")"##;
            let parallel = format!(r#"{setup} (parallel (run-file {target}) (log "other"))"#);
            for tail in [step, nested] {
                for body in [tail.to_owned(), format!("(if #f {tail})")] {
                    fs::write(
                        root.join("child.dfl"),
                        format!(r#"(dfl 1) (shell "touch started") {body}"#),
                    )
                    .unwrap();
                    let events = jsonl(&mut workflow(root, "", &parallel), 1);
                    assert!(!root.join("started").exists(), "{target}: {body}");
                    assert!(events_of(&events, "gate_pending").is_empty());
                    let error = events_of(&events, "done")[0].str_field("error");
                    assert!(
                        error.contains("gate is not allowed inside parallel"),
                        "{error}"
                    );
                }
            }

            fs::write(root.join("child.dfl"), format!("(dfl 1) {nested}")).unwrap();
            let sequential = format!(r#"{setup} (parallel (log "other")) (run-file {target})"#);
            let events = jsonl(&mut workflow(root, "", &sequential), 3);
            assert_eq!(pending(&events).str_field("gate"), "review");
        }
    }

    #[test]
    fn legacy_marker_cannot_authorize_manual_or_automatic_publication() {
        for auto in [false, true] {
            let temp = repo("legacy-publication");
            let root = &temp.path;
            let mut cmd = workflow(
                root,
                "",
                r#"(shell "echo agent >draft; echo private >result")
(gate review "Review.")"#,
            );
            let start = jsonl(cmd.arg("--auto-apply"), 3);
            let run = only_run_dir(root);
            let marker = run.join("isolated");
            let saved = read(&marker);
            fs::write(&marker, saved.split_once('\n').unwrap().0).unwrap();
            git(root, &["checkout", "-qb", "other-branch"]);
            // An add/add conflict would publish both the clean edit and index stages.
            fs::write(root.join("result"), "mine\n").unwrap();
            let index = fs::read(root.join(".git/index")).unwrap();

            let events = if auto {
                let events = jsonl(&mut decide(root, pending(&start), "approve"), 1);
                assert_eq!(events_of(&events, "done")[0].str_field("status"), "ok");
                events
            } else {
                jsonl(&mut action(&run, "apply"), 1)
            };
            assert_eq!(events_of(&events, "apply_start").len(), 1);
            assert_eq!(dfl::isolation::publication_status(&run), "pending");
            assert_eq!(read(root.join("draft")), "working\n");
            assert_eq!(read(root.join("result")), "mine\n");
            assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
            assert_eq!(read(run.join("workspace/result")), "private\n");
        }
    }

    #[test]
    fn manual_partial_apply_requires_the_launch_branch_and_does_not_approve_a_gate() {
        let temp = repo("partial-apply");
        let root = &temp.path;
        let branch = git(root, &["symbolic-ref", "--short", "HEAD"]);
        let mut cmd = workflow(
            root,
            "",
            r#"(shell "echo partial >result")
(gate review "Review.")
(shell "echo approved >>result")"#,
        );
        let start = jsonl(cmd.arg("--auto-apply"), 3);
        let run = only_run_dir(root);
        git(root, &["checkout", "-qb", "other-branch"]);
        refused(&mut action(&run, "apply"));
        assert!(!root.join("result").exists());
        assert_eq!(dfl::isolation::publication_status(&run), "pending");
        git(root, &["checkout", "-q", branch.trim()]);
        jsonl(&mut action(&run, "apply"), 0);
        assert_eq!(read(root.join("result")), "partial\n");
        refused(&mut action(&run, "resume"));
        refused(&mut decide(root, pending(&start), "approve"));
        refused(&mut action(&run, "apply"));
        assert_eq!(read(run.join("workspace/result")), "partial\n");
        assert_eq!(read(root.join("result")), "partial\n");
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        assert!(events_of(&journal, "gate_decision").is_empty());
    }

    #[test]
    fn auto_apply_waits_for_approval_and_never_publishes_rejection_cleanup() {
        for (decision, code) in [("approve", 0), ("reject", 4)] {
            let temp = repo("gate-publication");
            let root = &temp.path;
            let mut cmd = workflow(
                root,
                "(set :auto-apply #t)",
                r#"(shell "echo private > result")
(gate review "Review." :on-reject (shell "echo rejected >> result"))
(shell "echo approved >> result")"#,
            );
            let start = jsonl(&mut cmd, 3);
            let private = only_run_dir(root).join("workspace/result");
            assert_eq!(read(&private), "private\n");
            assert!(!root.join("result").exists());
            assert!(events_of(&start, "apply_start").is_empty());
            let end = jsonl(&mut decide(root, pending(&start), decision), code);
            if decision == "reject" {
                assert_eq!(read(private), "private\nrejected\n");
                assert!(!root.join("result").exists());
                assert!(events_of(&end, "apply_start").is_empty());
            } else {
                assert_eq!(read(root.join("result")), "private\napproved\n");
            }
        }
    }
}

#[cfg(unix)]
mod document_contracts {
    use super::run_isolation::{action, read, repo};
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    const REVIEW: &str = r#"(spec review :format markdown :title "Decision"
  :sections ((section "Verdict" :enum ("PASS" "FAIL") :instructions "Literal {{prompt}}")
             (section "Notes" :required #f :min-items 2)))"#;
    const VALID: &str = "# Decision\n## Verdict\nFAIL\n";

    fn workflow(root: &Path, source: &str) -> Command {
        let config = root.join("init.dfl");
        let program = root.join("task.dfl");
        fs::write(&config, "(dfl 1)").unwrap();
        fs::write(&program, source).unwrap();
        cli_run(&program, root, None, &config)
    }

    fn success(cmd: &mut Command) -> String {
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn events(root: &Path) -> Vec<TestJson> {
        parse_jsonl_stdout(&fs::read_to_string(only_run_dir(root).join("logs/run.jsonl")).unwrap())
    }

    #[test]
    fn json_contract_resource_is_library_relative_literal_and_frozen_on_resume() {
        let temp = TempDir::new("json-contract-import");
        let root = &temp.path;
        let lib = root.join("lib");
        fs::create_dir(&lib).unwrap();
        fs::write(
            lib.join("review.dfl"),
            r#"(dfl 1 :type library)
(spec review :format json :schema #"review.json")"#,
        )
        .unwrap();
        let schema = r#"{
  "description": "Literal {{prompt}} and {{output:missing}}",
  "type": "boolean"
}"#;
        let path = lib.join("review.json");
        fs::write(&path, schema).unwrap();
        let mut cmd = workflow(
            root,
            r#"(dfl 1)
(include (team #"lib/review.dfl"))
(agent writer)
(run writer "Draft {{prompt}}" :writes ((file "review.json" :spec team.review)))
(validate team.review "final.json")"#,
        );
        let view = success(suite_cli(&temp).args(["view", "task.dfl", "--output", "json"]));
        let doc = TestJson::parse(&view);
        let spec = &doc.array_field("specs")[0];
        assert_eq!(spec.str_field("name"), "team.review");
        assert_eq!(spec.str_field("format"), "json");
        assert_eq!(spec.str_field("schema"), schema);

        let first = cmd
            .args([
                "--prompt",
                "now",
                "--agent-command",
                r#"printf '%s' "$DFL_AGENT_PROMPT" >prompt && printf true >review.json"#,
            ])
            .output()
            .unwrap();
        assert!(!first.status.success(), "{first:?}");
        assert!(
            String::from_utf8_lossy(&first.stderr).contains("final.json"),
            "{first:?}"
        );
        let prompt = fs::read_to_string(root.join("prompt")).unwrap();
        assert!(
            prompt.starts_with("Draft now") && prompt.contains(schema),
            "{prompt}"
        );

        let run = only_run_dir(root);
        let id = run.file_name().unwrap().to_str().unwrap();
        fs::write(root.join("final.json"), "false").unwrap();
        fs::write(&path, r#"{"type":"string"}"#).unwrap();
        success(&mut cli_resume(id, root));
    }

    #[test]
    fn json_contract_inline_strings_and_blocks_validate_with_json_pointers() {
        let temp = TempDir::new("json-contract-inline");
        let mut cmd = workflow(
            &temp.path,
            r#"(dfl 1)
(spec object :format json :schema "{\"type\":\"object\"}")
(spec report :format json :schema """
  {
    "properties": {"a/b~c": {"items": {"type": "integer"}}}
  }
  """)
(validate object "data.json")
(validate report "data.json")"#,
        );
        success(suite_cli(&temp).args(["check", "task.dfl"]));
        let data = temp.path.join("data.json");
        fs::write(&data, r#"{"a/b~c":[1,false]}"#).unwrap();
        let bad = cmd.output().unwrap();
        let err = String::from_utf8_lossy(&bad.stderr);
        assert!(
            !bad.status.success() && err.contains("/a~1b~0c/1"),
            "{bad:?}"
        );
        fs::write(&data, r#"{"a/b~c":[1,2]}"#).unwrap();
        success(&mut cmd);
    }

    #[test]
    fn json_contract_check_identifies_missing_schema_resource() {
        let temp = TempDir::new("json-contract-missing-resource");
        fs::write(
            temp.path.join("task.dfl"),
            r#"(dfl 1)
(spec invoice :format json
  :schema #"missing.json")
(return)"#,
        )
        .unwrap();
        let out = suite_cli(&temp)
            .args(["check", "task.dfl"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        for field in [
            "3:11: validate:",
            "task.dfl:3:11:",
            "spec 'invoice'",
            ":schema",
            "missing.json",
            "cannot be resolved",
        ] {
            assert!(err.contains(field), "missing {field:?} in {err}");
        }
    }

    #[test]
    fn json_contract_check_keeps_include_chain_for_non_utf8_schema_resource() {
        let temp = TempDir::new("json-contract-invalid-resource");
        fs::write(
            temp.path.join("task.dfl"),
            "(dfl 1)\n(include #\"bundle.dfl\")\n(return)",
        )
        .unwrap();
        fs::write(
            temp.path.join("bundle.dfl"),
            "(dfl 1 :type library)\n(include #\"rules.dfl\")",
        )
        .unwrap();
        fs::write(
            temp.path.join("rules.dfl"),
            r#"(dfl 1 :type library)
(spec receipt :format json
  :schema #"broken.json")"#,
        )
        .unwrap();
        fs::write(temp.path.join("broken.json"), [0xff]).unwrap();
        let out = suite_cli(&temp)
            .args(["check", "task.dfl"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        for field in [
            "2:10: validate:",
            "task.dfl:2:10: include ",
            "bundle.dfl:2:10: include ",
            "rules.dfl:3:11:",
            "spec 'receipt'",
            ":schema",
            "broken.json",
            "cannot read UTF-8 file",
        ] {
            assert!(err.contains(field), "missing {field:?} in {err}");
        }
    }

    #[test]
    fn json_contract_check_rejects_mixed_options_and_invalid_schemas() {
        let temp = TempDir::new("json-contract-check");
        for (options, expected) in [
            (":format json", "missing :schema"),
            (
                r#":format json :schema "{}" :title "T""#,
                ":format markdown",
            ),
            (
                r#":format json :schema "{}" :sections ()"#,
                ":format markdown",
            ),
            (r#":format markdown :schema "{}""#, ":format json"),
            (
                r#":format json :schema "{}" :extra #t"#,
                "unknown key :extra",
            ),
            (
                r#":format json :schema "{}" :schema "{}""#,
                "duplicate key :schema",
            ),
            (
                r#":format json :schema "{\"typo\":true}""#,
                "unsupported JSON Schema keyword",
            ),
            (
                r#":format json :schema "{\"type\":\"null\",\"type\":\"null\"}""#,
                "duplicate object key",
            ),
        ] {
            let src = format!("(dfl 1 :type library) (spec unused {options})");
            fs::write(temp.path.join("bad.dfl"), &src).unwrap();
            let out = suite_cli(&temp)
                .args(["check", "bad.dfl"])
                .output()
                .unwrap();
            assert!(
                !out.status.success() && String::from_utf8_lossy(&out.stderr).contains(expected),
                "{src}: {out:?}"
            );
        }
    }

    #[test]
    fn invalid_contracts_fail_at_load_time() {
        for rule in [
            ":required 1",
            ":nonempty #f :min-items 1",
            ":enum ()",
            ":enum (\"A\" \"A\")",
            ":enum (\"# Heading\")",
            ":enum (\"~~~lang\")",
            ":min-items 0",
            ":instructions \" \\t\"",
            ":instructions \"x\\0\"",
            ":unknown #t",
            ":required #t :required #f",
        ] {
            let src = format!(
                r#"(dfl 1 :type library)
(spec unused :format markdown :title "T" :sections ((section "H" {rule})))"#
            );
            let err = parse_program(&src).unwrap_err();
            assert!(err.span.is_some(), "{src}");
        }
        for step in [
            r#"(validate review (optional "x"))"#,
            r#"(validate review (artifact "x" :spec review))"#,
            r#"(run review "x" :reads ((file "x")))"#,
            r#"(run review "x" :reads ((optional (file "x" :spec unknown))))"#,
            r#"(run review "x" :writes ((optional (artifact "x" :spec review))))"#,
            r#"(run review "x" :writes ((file "../x" :spec review)))"#,
            r#"(run review "x" :writes ("x") :retries 0)"#,
            r#"(run review "x" :writes ((file "x" :spec review)) :retries -1)"#,
            r#"(run review "x" :writes ((file "x" :spec review)) :retries 1 :retries 1)"#,
            r#"(return (artifact "x" :spec review))"#,
        ] {
            let src = format!("(dfl 1) {REVIEW} (agent review) (if #f {step})");
            assert!(dfl::check_source(&src).is_err(), "{src}");
        }
    }

    #[test]
    fn imported_contracts_reach_external_prompt_and_validate_in_the_right_workspace() {
        let temp = TempDir::new("contract-import");
        let root = &temp.path;
        let library = format!("(dfl 1 :type library) {REVIEW}");
        fs::write(root.join("docs.dfl"), &library).unwrap();
        fs::write(
            root.join("team.dfl"),
            r#"(dfl 1 :type library) (include (docs #"docs.dfl"))"#,
        )
        .unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("decision"), VALID).unwrap();
        let mut cmd = workflow(
            root,
            r#"(dfl 1)
(include (team #"team.dfl") (team #"team.dfl"))
(agent review :workspace "sub" :instructions "Keep this")
(run review "Draft {{prompt}}"
  :reads ((optional (file "decision" :spec team.docs.review)))
  :writes ((file "decision" :spec team.docs.review) (file "decision" :spec team.docs.review)
           (artifact "copy" :spec team.docs.review)))
(validate team.docs.review (artifact "copy"))
(validate team.docs.review "decision")"#,
        );
        cmd.args([
            "--prompt",
            "now",
            "--agent-command",
            r#"set -eu
[ -z "$DFL_AGENT_READS" ] && [ "$DFL_AGENT_INSTRUCTIONS" = 'Keep this' ] || exit 1
printf '%s' "$DFL_AGENT_PROMPT" >prompt
printf '# Decision\n## Verdict\nPASS\n' >decision
cp decision "$DFL_ARTIFACTS_DIR/copy""#,
        ]);
        success(&mut cmd);
        let prompt = fs::read_to_string(root.join("sub/prompt")).unwrap();
        assert!(prompt.starts_with("Draft now"));
        for expected in [
            "absent",
            "Decision",
            "Verdict",
            "Notes",
            "optional",
            "2",
            "Literal {{prompt}}",
        ] {
            assert!(prompt.contains(expected), "{prompt}");
        }
        assert_eq!(prompt.matches("team.docs.review").count(), 3);
        assert_eq!(
            prompt
                .matches(root.join("sub/decision").to_str().unwrap())
                .count(),
            2
        );
        assert!(prompt.contains(only_run_dir(root).join("artifacts/copy").to_str().unwrap()));
        let log = events(root);
        assert_eq!(events_of(&log, "step_start")[0].str_field("prompt"), prompt);
        fs::write(root.join("sub/decision"), "incorrect").unwrap();
        fs::remove_file(root.join("sub/prompt")).unwrap();
        assert!(!cmd.output().unwrap().status.success());
        assert!(!root.join("sub/prompt").exists());
        fs::write(root.join("other.dfl"), library).unwrap();
        fs::write(
            root.join("second.dfl"),
            r#"(dfl 1 :type library) (include (docs #"other.dfl"))"#,
        )
        .unwrap();
        let collision = r#"(dfl 1) (include (team #"team.dfl") (team #"second.dfl")) (return)"#;
        assert!(!workflow(root, collision)
            .arg("--dry-run")
            .output()
            .unwrap()
            .status
            .success());
    }

    #[test]
    fn failures_are_logged_in_order_and_preserve_the_previous_output() {
        let temp = TempDir::new("contract-log");
        let root = &temp.path;
        let source = format!(
            r#"(dfl 1) {REVIEW} (agent review)
(run review "original")
(run review "rewrite" :writes ((file "bad" :spec review) (artifact "missing" :spec review))
  :on-fail (shell "echo handled >>calls"))
(validate review "bad" :on-fail (shell "echo invalid >>calls"))
(run review "skip" :reads ((optional (file "dir" :spec review)) (file "binary" :spec review))
  :on-fail (shell "echo skipped >>calls"))
(shell "echo {{{{output:review}}}} >>calls")"#
        );
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("binary"), [255]).unwrap();
        let pi = root.join("pi");
        write_executable(
            &pi,
            r#"#!/bin/sh
printf '%s\n' '{"type":"session"}'
answer=previous
if [ "$DFL_AGENT_PROMPT" != original ]; then
  printf '# Decision\n## Verdict\nsecret-content\n' >bad
  answer=unpublished
fi
printf '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$answer"
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#,
        );
        success(workflow(root, &source).arg("--pi-command").arg(pi));
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            "handled\ninvalid\nskipped\nprevious\n"
        );
        let log = events(root);
        let errors = events_of(&log, "contract_error");
        assert_eq!(errors.len(), 5);
        for (error, (phase, file)) in errors.iter().zip([
            ("write", "bad"),
            ("write", "missing"),
            ("validate", "bad"),
            ("read", "dir"),
            ("read", "binary"),
        ]) {
            assert_eq!(error.str_field("phase"), phase);
            assert!(error.str_field("path").ends_with(file));
            assert_eq!(error.str_field("spec"), "review");
            assert!(error.str_field("source").ends_with("task.dfl"));
            assert!(error.u64_field("source_line") > 0);
            assert!(!error.str_field("message").contains("secret-content"));
            assert!(!error.str_field("rule").is_empty());
        }
        assert_eq!(errors[0].u64_field("line"), 3);
        assert!(errors[1].null_field("line"));
    }

    #[test]
    fn aliases_cannot_conflict_or_make_a_required_read_optional() {
        let temp = TempDir::new("contract-alias");
        let root = &temp.path;
        fs::write(
            root.join("lib.dfl"),
            format!("(dfl 1 :type library) {REVIEW}"),
        )
        .unwrap();
        let source = r#"(dfl 1) (include (a #"lib.dfl") (b #"lib.dfl")) (agent writer)
(run writer "Draft" :writes ((file "out" :spec a.review) (file "alias" :spec b.review)))"#;
        let path = root.join("task.dfl");
        assert!(dfl::check_source_at(&source.replace("alias", "out"), &path, false).is_err());
        dfl::check_source_at(source, &path, false).unwrap();
        fs::write(root.join("out"), VALID).unwrap();
        std::os::unix::fs::symlink("out", root.join("alias")).unwrap();
        let blocked = |src| {
            let out = workflow(root, src)
                .args(["--agent-command", "touch launched"])
                .output()
                .unwrap();
            assert!(!out.status.success());
            assert!(!root.join("launched").exists());
        };
        blocked(source);
        blocked(&format!(
            r#"(dfl 1) {REVIEW} (agent writer)
(run writer "Read" :reads ((optional (file "missing" :spec review)) "missing"))"#
        ));
    }

    #[test]
    fn dry_run_checks_inputs_and_capabilities_but_does_not_create_outputs() {
        let temp = TempDir::new("contract-dry");
        let root = &temp.path;
        let mut cmd = native(root, "pi", RETRY);
        cmd.args(["--dry-run", "--output", "jsonl"]);
        let log = parse_jsonl_stdout(&success(&mut cmd));
        let preview = events_of(&log, "dry_run")[0];
        assert_eq!(preview.u64_field("retries"), 2);
        assert!(preview.str_field("prompt").contains("Literal {{prompt}}"));
        assert!(!root.join("out").exists() && !root.join("out.ids").exists());
        let source = format!("(dfl 1) {REVIEW} (agent writer) {RETRY}");
        for dry in [false, true] {
            let mut external = workflow(root, &source);
            external.args(["--agent-command", "touch launched"]);
            if dry {
                external.arg("--dry-run");
            }
            let out = external.output().unwrap();
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains(":retries"));
            assert!(!root.join("launched").exists());
        }
        fs::write(root.join("input"), "bad").unwrap();
        assert!(!cmd.output().unwrap().status.success());
        let validate = format!("(dfl 1) {REVIEW} (validate review \"input\")");
        assert!(!workflow(root, &validate)
            .arg("--dry-run")
            .output()
            .unwrap()
            .status
            .success());
    }

    // Use one trace per destination. New conversations get process-specific IDs.
    pub(super) const NATIVE: &str = codex_stub!(
        r#"
if [ "$1" = mcp ]; then echo '[]'; exit; fi
file=$DFL_AGENT_WRITES
echo launched >>"$file.launches"
if [ "$1" = app-server ]; then
  start_turn false
  if [ -f "$file.ids" ]; then
    case "$thread" in *'"method":"thread/resume"'*) ;; *) exit 26;; esac
  else
    case "$thread" in *'"method":"thread/start"'*) ;; *) exit 27;; esac
  fi
  prompt=${turn#*'"type":"text","text":"'}
  prompt=${prompt%'"}]}}'}
  expected=$(printf '%s.\n' "$DFL_AGENT_PROMPT" | sed 's/\\/\\\\/g; s/"/\\"/g' | awk 'NR > 1 {printf "\\n"} {printf "%s", $0}')
  expected=${expected%.}
  mkdir -p "$CODEX_HOME/sessions/2026/01/01"
  history="$CODEX_HOME/sessions/2026/01/01/rollout-now-$id.jsonl"
  [ -f "$history" ] || printf '{"type":"session_meta","payload":{"id":"%s","cwd":"%s"}}\n' "$id" "$PWD" >"$history"
  printf '%s' "$CODEX_HOME" >"$file.home"
else
  id=$(printf '00000000-0000-4000-8000-%012d' "$$")
  expected=$(printf '%s' "$DFL_AGENT_PROMPT")
  while [ "$1" != --session ]; do shift; done
  history=$2
  while [ "$1" != -- ]; do shift; done
  prompt=$(printf '%s' "$2")
  if [ -f "$history" ]; then id=$(head -1 "$history" | cut -d '"' -f8)
  else printf '{"type":"session","id":"%s","cwd":"%s"}\n' "$id" "$PWD" >"$history"; fi
fi
printf '%s\n' "$id" >>"$file.ids"
printf '%s' "$history" >"$file.history"
n=$(wc -l <"$file.ids" | tr -d ' ')
case "$prompt" in *"$expected") ;; *) exit 10;; esac
if [ "$n" -gt 1 ]; then [ "$prompt" = "$expected" ]; fi
printf '%s' "$DFL_AGENT_PROMPT" >"$file.prompt$n"
if [ -f pause ] && [ "$n" = 2 ]; then touch waiting; exec sleep 15; fi
if [ -f break-input ]; then rm input; fi
if [ -f escape ]; then ln -s "$(cat escape)" "$file"; fi
if [ -f adapter-error ]; then exit 7; fi
if [ "$n" = 2 ] || [ -f invalid ]; then printf '# Decision\n## Verdict\nwrong\n' >"$file"
elif [ "$n" -ge 3 ]; then printf '# Decision\n## Verdict\nFAIL\n' >"$file"; fi
if [ "$1" = app-server ]; then
  printf '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"task%s"}]}}\n' "$n" >>"$history"
  printf '{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer%s"}]}}\n' "$n" >>"$history"
  finish_turn "answer$n"
else
  printf '{"type":"message","message":{"role":"user","content":[{"type":"text","text":"task%s"}]}}\n' "$n" >>"$history"
  printf '{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"answer%s"}]}}\n' "$n" >>"$history"
  printf '{"type":"session","id":"%s"}\n' "$id"
  printf '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"answer%s"}]}}\n' "$n"
  printf '%s\n' '{"type":"agent_settled","aborted":false}'
fi
"#
    );

    fn native(root: &Path, adapter: &str, steps: &str) -> Command {
        let stub = root.join("stub");
        write_executable(&stub, NATIVE);
        fs::write(root.join("input"), VALID).unwrap();
        let mut cmd = workflow(root, &format!("(dfl 1) {REVIEW} (agent writer)\n{steps}"));
        cmd.env("CODEX_HOME", root)
            .args(["--adapter", adapter])
            .arg(format!("--{adapter}-command"))
            .arg(stub);
        cmd
    }

    const RETRY: &str = r#"(run writer "Initial assignment" :reads ((file "input" :spec review))
  :writes ((file "out" :spec review)) :retries 2)"#;

    #[test]
    fn codex_skill_catalog_is_not_repeated_in_corrections() {
        let temp = TempDir::new("codex-skill-corrections");
        fs::write(
            temp.path.join("notes.md"),
            "---\ndescription: Help with notes\n---\nBody",
        )
        .unwrap();
        let steps = format!(
            r#"(agent editor :skills ("notes.md")) {}"#,
            RETRY.replace("run writer", "run editor")
        );
        // The native stub requires correction turns to contain exactly the correction prompt.
        success(&mut native(&temp.path, "codex", &steps));
        assert_eq!(
            fs::read_to_string(temp.path.join("out.ids"))
                .unwrap()
                .lines()
                .count(),
            3
        );
    }

    #[test]
    fn correction_attempts_remain_in_streamed_output_and_logs() {
        for adapter in ["pi", "codex"] {
            for format in ["text", "jsonl"] {
                let temp = TempDir::new(&format!("contract-stream-{adapter}-{format}"));
                let stdout = success(native(&temp.path, adapter, RETRY).args(["--output", format]));
                let expected = ["answer1", "answer2", "answer3"];
                if format == "jsonl" {
                    let stream = parse_jsonl_stdout(&stdout);
                    let answers: Vec<_> = events_of(&stream, "agent_final")
                        .into_iter()
                        .map(|event| event.str_field("text"))
                        .collect();
                    assert_eq!(answers, expected);
                    assert_eq!(events_of(&stream, "trace").len(), 3);
                    // The first two documents fail validation after successful processes.
                    let ends = events_of(&stream, "step_end");
                    assert_eq!(ends.len(), 3);
                    for end in ends {
                        assert!(end.bool_field("ok") && end.null_field("error"), "{stdout}");
                    }
                    let done = stream.last().unwrap();
                    assert_eq!(done.kind(), "done");
                    assert_eq!(done.u64_field("ok"), 3);
                    assert_eq!(done.u64_field("failed"), 0);
                } else {
                    for answer in expected {
                        assert_eq!(stdout.matches(answer).count(), 1, "{stdout}");
                    }
                }
                let log = events(&temp.path);
                assert_eq!(events_of(&log, "step_start").len(), 3);
                assert_eq!(events_of(&log, "contract_error").len(), 2);
            }
        }
    }

    #[test]
    fn parallel_corrections_use_separate_conversations_and_publish_only_final_answers() {
        for adapter in ["pi", "codex"] {
            let temp = TempDir::new(&format!("contract-parallel-{adapter}"));
            let root = &temp.path;
            let steps = r#"(parallel
  (run a writer "Initial assignment" :writes ((file "left" :spec review)) :retries 2)
  (run b writer "Initial assignment" :writes ((file "right" :spec review)) :retries 2))
(shell "echo {{output:a}}:{{output:b}} >published")"#;
            success(&mut native(root, adapter, steps));
            assert_eq!(
                fs::read_to_string(root.join("published")).unwrap(),
                "answer3:answer3\n"
            );
            let mut ids = Vec::new();
            for file in ["left", "right"] {
                let read = |suffix: &str| {
                    fs::read_to_string(root.join(format!("{file}.{suffix}"))).unwrap()
                };
                let trace = read("ids");
                let id = trace.lines().next().unwrap();
                assert_eq!(trace.lines().collect::<Vec<_>>(), [id; 3]);
                ids.push(id.to_owned());
                assert!(!Path::new(&read("history")).exists());
                let initial = read("prompt1");
                assert!(initial.starts_with("Initial assignment"));
                assert!(initial.contains("Literal {{prompt}}") && initial.contains("Decision"));
                assert!(initial.contains(root.join(file).to_str().unwrap()));
                let first = read("prompt2");
                let second = read("prompt3");
                assert_ne!(first, second);
                for feedback in [first, second] {
                    assert!(feedback.contains(file) && feedback.contains("review"));
                    assert!(
                        !feedback.contains("Initial assignment") && !feedback.contains("Literal")
                    );
                }
            }
            assert_ne!(ids[0], ids[1]);
            assert_eq!(events_of(&events(root), "contract_error").len(), 4);
        }
    }

    #[test]
    fn retries_stop_at_budget_or_on_noncorrectable_errors() {
        let outside = TempDir::new("contract-outside");
        let target = outside.path.join("other");
        fs::write(&target, VALID).unwrap();
        for (marker, attempts, phases) in [
            ("invalid", 3, vec!["write"; 3]),
            ("adapter-error", 1, vec![]),
            ("escape", 1, vec!["write"]),
            ("break-input", 1, vec!["write", "read"]),
        ] {
            let temp = TempDir::new(&format!("contract-{marker}"));
            let root = &temp.path;
            fs::write(root.join(marker), target.to_str().unwrap()).unwrap();
            let steps = RETRY.replace(
                ":retries 2)",
                r#":retries 2 :on-fail (shell "echo handled >>calls"))"#,
            );
            success(&mut native(root, "pi", &steps));
            assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "handled\n");
            assert_eq!(
                fs::read_to_string(root.join("out.ids"))
                    .unwrap()
                    .lines()
                    .count(),
                attempts
            );
            let log = events(root);
            let errors = events_of(&log, "contract_error");
            assert_eq!(
                errors
                    .iter()
                    .map(|e| e.str_field("phase"))
                    .collect::<Vec<_>>(),
                phases
            );
            if marker == "escape" {
                assert_eq!(errors[0].str_field("rule"), "path");
            }
        }
    }

    #[test]
    fn codex_interrupt_during_app_server_timeout_preserves_correction() {
        check_codex_correction_timeout("app-server", true);
    }

    #[test]
    fn codex_interrupt_during_mcp_timeout_preserves_correction() {
        check_codex_correction_timeout("mcp", true);
    }

    #[test]
    fn codex_correction_timeout_without_interrupt_remains_a_failure() {
        for phase in ["app-server", "mcp"] {
            check_codex_correction_timeout(phase, false);
        }
    }

    fn check_codex_correction_timeout(phase: &str, interrupt: bool) {
        let temp = TempDir::new(&format!("codex-timeout-{phase}-{interrupt}"));
        let root = &temp.path;
        let mut cmd = native(root, "codex", RETRY);
        fs::write(
            root.join("init.dfl"),
            "(dfl 1)\n(set :agent-timeout \"1s\")\n",
        )
        .unwrap();
        fs::rename(root.join("stub"), root.join("native")).unwrap();
        // Stall only the first correction. Signal DFL from the TERM handler so
        // the deadline has already expired and group cleanup is in progress.
        write_executable(
            &root.join("stub"),
            codex_stub!(
                r#"
if [ ! -f out.ids ] || [ "$1" != "${DFL_TEST_TIMEOUT_PHASE:-}" ]; then exec ./native "$@"; fi
if [ "$1" = app-server ]; then
  start_turn false
  [ "$id" = "$(cat out.ids)" ]
fi
printf '%s' "$DFL_AGENT_PROMPT" > interrupted.prompt
sleep 30 &
sleeper=$!
trap 'echo $$ > stopped.pid; if [ "$DFL_TEST_INTERRUPT" = true ]; then kill -INT "$PPID"; fi; wait "$sleeper" || :; exit 0' TERM
wait "$sleeper"
"#
            ),
        );
        cmd.env("DFL_TEST_TIMEOUT_PHASE", phase)
            .env("DFL_TEST_INTERRUPT", interrupt.to_string());
        let (out, _) = command_with_deadline(cmd, Duration::from_secs(8));
        let group = read(root.join("stopped.pid")).trim().parse().unwrap();
        assert!(!dfl::cancel::process_group_alive(group));
        let run = only_run_dir(root);
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        let status = events_of(&journal, "status")
            .last()
            .unwrap()
            .str_field("status");
        if !interrupt {
            assert_eq!(out.status.code(), Some(1), "{phase}: {out:?}");
            assert_eq!(status, "failed");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("agent 'writer' timed out after 1s")
            );
            return;
        }

        assert_eq!(out.status.code(), Some(130), "{phase}: {out:?}");
        assert_eq!(status, "interrupted");
        assert!(events_of(&journal, "leaf").is_empty());
        let retries = events_of(&journal, "retry");
        assert_eq!(retries.len(), 2);
        assert_eq!(retries[1].u64_field("remaining"), 1);
        let id = read(root.join("out.ids"));
        let session = Path::new(retries[1].str_field("session_dir"));
        assert_eq!(read(session.join("session.id")), id.trim());
        assert!(Path::new(&read(root.join("out.history"))).is_file());

        // The replay still fails validation, leaving exactly one more correction.
        success(action(&run, "resume").env("CODEX_HOME", root));
        assert_eq!(
            read(root.join("out.prompt2")),
            read(root.join("interrupted.prompt"))
        );
        assert_eq!(read(root.join("out.ids")), id.repeat(3));
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        let retries = events_of(&journal, "retry");
        assert_eq!(retries.len(), 3);
        assert_eq!(retries[2].u64_field("remaining"), 0);
    }

    #[test]
    fn interrupted_correction_keeps_session_and_budget_when_step_end_logging_fails() {
        for adapter in ["pi", "codex"] {
            let temp = TempDir::new(&format!("contract-step-end-{adapter}"));
            let root = &temp.path;
            fs::write(root.join("pause"), "").unwrap();
            let mut resume = interrupt_with_failed_step_end(root, native(root, adapter, RETRY));
            let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
            assert!(Path::new(&read("out.history")).is_file());

            // Exhaust the budget: replay the interrupted correction, then allow exactly one more.
            fs::write(root.join("invalid"), "").unwrap();
            let out = resume.env("CODEX_HOME", root).output().unwrap();
            assert_eq!(out.status.code(), Some(1), "{adapter}: {out:?}");
            assert_eq!(read("out.prompt2"), read("out.prompt3"));
            let ids = read("out.ids");
            assert_eq!(
                ids.lines().collect::<Vec<_>>(),
                [ids.lines().next().unwrap(); 4]
            );
            assert_eq!(events_of(&events(root), "contract_error").len(), 3);
        }
    }

    fn interrupt_isolated_correction(root: &Path, adapter: &str) -> (PathBuf, PathBuf) {
        fs::write(root.join("pause"), "").unwrap();
        let mut child = native(root, adapter, RETRY)
            .arg("--isolate")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let runs = root.join(".dfl/runs");
        assert!(wait_for(Duration::from_secs(10), || {
            fs::read_dir(&runs).is_ok_and(|mut dirs| {
                dirs.any(|d| d.unwrap().path().join("workspace/waiting").exists())
            })
        }));
        success(Command::new("kill").arg("-INT").arg(child.id().to_string()));
        assert_eq!(child.wait().unwrap().code(), Some(130));

        let run = only_run_dir(root);
        let journal = parse_jsonl_stdout(&read(run.join("journal.jsonl")));
        let retries = events_of(&journal, "retry");
        assert_eq!(retries.len(), 2);
        let session = PathBuf::from(retries[1].str_field("session_dir"));
        assert_eq!(session.parent(), Some(run.as_path()));
        assert!(session.join("session.id").is_file());
        (run, session)
    }

    fn check_discard_correction(adapter: &str) {
        let temp = repo(&format!("discard-correction-{adapter}"));
        let (run, session) = interrupt_isolated_correction(&temp.path, adapter);
        let history = PathBuf::from(read(run.join("workspace/out.history")));
        assert!(history.starts_with(&session) && history.is_file());
        let journal = read(run.join("journal.jsonl"));
        let log = read(run.join("logs/run.jsonl"));
        let unrelated = run.join(".session-1-2-3");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&unrelated)
            .unwrap();
        fs::write(unrelated.join("keep"), "unrelated").unwrap();

        success(&mut action(&run, "discard"));
        assert!(!session.exists(), "{adapter}: {}", session.display());
        assert_eq!(read(unrelated.join("keep")), "unrelated");
        // A completed discard must not authorize deletion at a reused path.
        fs::rename(&unrelated, &session).unwrap();
        success(&mut action(&run, "discard"));
        assert_eq!(read(session.join("keep")), "unrelated");
        assert!(read(run.join("journal.jsonl")).starts_with(&journal));
        assert!(read(run.join("logs/run.jsonl")).starts_with(&log));
    }

    #[test]
    fn discard_removes_interrupted_pi_correction() {
        check_discard_correction("pi");
    }

    #[test]
    fn discard_removes_interrupted_codex_correction() {
        check_discard_correction("codex");
    }

    #[test]
    fn discard_preserves_original_codex_home_and_rollout() {
        let temp = repo("discard-codex-login");
        fs::write(temp.path.join("auth.json"), "{}").unwrap();
        let (run, session) = interrupt_isolated_correction(&temp.path, "codex");
        assert_eq!(
            PathBuf::from(read(run.join("workspace/out.home"))),
            temp.path
        );
        let history = PathBuf::from(read(run.join("workspace/out.history")));
        let rollout = read(&history);
        success(&mut action(&run, "discard"));
        assert_eq!(read(temp.path.join("auth.json")), "{}");
        assert_eq!(read(history), rollout);
        assert!(!session.exists());
    }

    #[test]
    fn discard_resumes_session_cleanup_after_workspace_removal() {
        let temp = repo("discard-correction-recovery");
        let (run, session) = interrupt_isolated_correction(&temp.path, "pi");
        // Reproduce a pending discard after the first Git directory was removed.
        let marker = read(run.join("isolated"));
        let header = marker.lines().next().unwrap();
        let db = fs::metadata(run.join("snapshots.git")).unwrap();
        let pending = format!("{header} {}:{}", db.dev(), db.ino());
        fs::write(run.join("discarded"), pending).unwrap();
        fs::remove_dir_all(run.join("workspace")).unwrap();
        success(&mut action(&run, "discard"));
        assert!(!session.exists());
        assert!(!run.join("snapshots.git").exists());
        assert!(read(run.join("discarded")).is_empty());
    }

    #[test]
    fn discard_does_not_remove_a_substituted_session_directory() {
        let temp = repo("discard-correction-substitution");
        let (run, session) = interrupt_isolated_correction(&temp.path, "pi");
        let saved = run.join("saved");
        fs::rename(&session, &saved).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&session).unwrap();
        fs::copy(saved.join("session.id"), session.join("session.id")).unwrap();
        fs::write(session.join("keep"), "replacement").unwrap();
        let out = action(&run, "discard").output().unwrap();
        assert!(matches!(out.status.code(), Some(0 | 1)), "{out:?}");
        assert_eq!(read(session.join("keep")), "replacement");
        assert!(saved.join("session.id").is_file());
    }

    #[test]
    fn interrupted_correction_replays_only_with_the_verified_session() {
        for adapter in ["pi", "codex"] {
            for case in ["intact", "missing", "substituted", "truncated"] {
                interrupt_and_resume(adapter, case);
            }
        }
        interrupt_and_resume("codex", "config");
    }

    fn interrupt_and_resume(adapter: &str, case: &str) {
        let temp = TempDir::new(&format!("contract-interrupt-{adapter}-{case}"));
        let root = &temp.path;
        fs::write(root.join("checked"), VALID).unwrap();
        fs::write(root.join("pause"), "").unwrap();
        let steps = format!("(validate review \"checked\")\n{RETRY}");
        let mut child = native(root, adapter, &steps)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_for(Duration::from_secs(5), || root
            .join("waiting")
            .exists()));
        assert!(Command::new("kill")
            .arg("-INT")
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success());
        assert_eq!(child.wait().unwrap().code(), Some(130));
        let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
        let history = read("out.history");
        assert!(Path::new(&history).is_file());
        fs::remove_file(root.join("checked")).unwrap();
        let path = Path::new(&history);
        match case {
            "intact" => (),
            "missing" => fs::remove_file(path).unwrap(),
            "substituted" => {
                let home = if adapter == "codex" {
                    read("out.home")
                } else {
                    history.clone()
                };
                let marker = Path::new(&home).parent().unwrap().join("session.id");
                let id = fs::read_to_string(&marker).unwrap();
                assert_eq!(id, read("out.ids").lines().next().unwrap());
                let other = "11111111-1111-4111-8111-111111111111";
                fs::write(marker, other).unwrap();
                let contents = fs::read_to_string(path).unwrap().replace(&id, other);
                fs::write(path, contents).unwrap();
                if adapter == "codex" {
                    fs::rename(path, history.replace(&id, other)).unwrap();
                }
            }
            "truncated" => {
                // Leave a valid header and user message, but no assistant reply.
                let contents = fs::read_to_string(path).unwrap();
                let (prefix, _) = contents.trim_end().rsplit_once('\n').unwrap();
                fs::write(path, format!("{prefix}\n")).unwrap();
            }
            "config" => {
                let config = Path::new(&read("out.home")).join("config.toml");
                fs::write(config, "model = \"different\"\n").unwrap();
            }
            _ => unreachable!(),
        }
        let run = only_run_dir(root);
        let mut resume = cli_resume(run.file_name().unwrap().to_str().unwrap(), root);
        resume.env("CODEX_HOME", root);
        if case != "intact" {
            for attempt in 1..=2 {
                let out = resume.output().unwrap();
                assert!(!out.status.success());
                assert!(
                    String::from_utf8_lossy(&out.stderr).contains("session"),
                    "{adapter} {case} resume {attempt}: {out:?}"
                );
                assert_eq!(
                    read("out.launches").lines().count(),
                    2,
                    "{adapter} {case} resume {attempt}"
                );
            }
        } else {
            success(&mut resume);
            assert_eq!(read("out.prompt2"), read("out.prompt3"));
            let trace = read("out.ids");
            assert_eq!(
                trace.lines().collect::<Vec<_>>(),
                [trace.lines().next().unwrap(); 3]
            );
            assert!(!Path::new(&history).exists());
        }
    }
}
