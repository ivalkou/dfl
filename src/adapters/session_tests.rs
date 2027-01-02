use super::*;
use crate::report::OutputFormat;
use std::os::unix::fs::PermissionsExt;

// Model the native CLI boundaries without running either installed adapter.
const NATIVE: &str = r#"#!/bin/sh
set -eu
# Check every launch, including MCP discovery and correction attempts.
[ -z "${ORCA_PANE_KEY+x}${ORCA_AGENT_PANE+x}${ORCA_AGENT_LAUNCH+x}${ORCA_AGENT_LAUNCH_TOKEN+x}" ]
[ -z "${ORCA_AGENT_HOOK_PORT+x}${ORCA_AGENT_HOOK_TOKEN+x}${ORCA_AGENT_HOOK_ENDPOINT+x}" ]
[ -z "${ORCA_PI_STATUS_OWNED+x}${ORCA_PI_TITLE_MARKER_OWNED+x}${ORCA_STRUCTURED_SESSION+x}" ]
[ "$ORCA_CLI_BIN_DIR:$ORCA_WORKSPACE_ID:$ORCA_WORKTREE_ID:$OTHER_HOOK" = cli:workspace:tree:enabled ]
[ "$1" != --profile ] || exit 12
if [ -f auth.json ]; then
    [ "$CODEX_HOME" = "$PWD" ]
    [ ! -e config.toml ]
    [ ! -e session/home ]
fi
if [ "$1" = mcp ]; then echo mcp >>discovery; echo '[]'; exit; fi
printf 'turn\n' >>calls
case "$*" in *--no-session*|*--ephemeral*|*--last*) exit 12;; esac
if [ "$1" = app-server ]; then
    id=01234567-abcd-efab-9876-123456789abc
    dir="$CODEX_HOME/sessions/2026/01/01"
    mkdir -p "$dir"
    file="$dir/rollout-now-$id.jsonl"
    IFS= read -r line; echo '{"id":1,"result":{}}'
    IFS= read -r line; IFS= read -r request
    printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id"
    IFS= read -r input
    usage() {
        printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"%s","turnId":"%s","tokenUsage":{"total":{"inputTokens":%s,"outputTokens":%s}}}}\n' "$id" "$@"
    }
    if [ -f history ]; then
        echo "$request" | grep -q 'thread/resume'
        echo "$request" | grep -q "$id"
        echo "$input" | grep -q '"text":"feedback only"'
        usage old 50 3
        printf '%s\n' '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"feedback only"}]}}' >>"$file"
        [ ! -f interrupt ] || exit 9
        if grep -q '"text":"second"' "$file"; then
            usage second 60 6
            usage second 60 6
            turn=third
        else
            turn=second
        fi
        printf '%s\n' '{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second"}]}}' >>"$file"
    else
        turn=old
        echo "$request" | grep -q 'thread/start'
        echo "$request" | grep -q '"ephemeral":false'
        echo "$input" | grep -q 'initial task'
        printf '{"type":"session_meta","payload":{"id":"%s","cwd":"%s"}}\n' "$id" "$PWD" >"$file"
        printf '%s\n' '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"initial task"}]}}' \
            '{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}}' >>"$file"
    fi
    printf '{"id":3,"result":{"turn":{"id":"%s"}}}\n' "$turn"
    case "$turn" in
        old) usage old 50 3 ;;
        second) usage second 60 6 ;;
        third) usage third 75 10 ;;
    esac
    printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"%s","status":"completed"}}}\n' "$id" "$turn"
else
    while [ "$1" != --session ]; do shift; done
    file=$2
    while [ "$1" != -- ]; do shift; done
    if [ -f history ]; then
        [ "$2" = 'feedback only' ]
        printf '%s\n' '{"type":"message","message":{"role":"user","content":"feedback only"}}' >>"$file"
        [ ! -f interrupt ] || exit 9
        printf '%s\n' '{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"second"}]}}' >>"$file"
    else
        echo "$2" | grep -q 'initial task'
        printf '{"type":"session","id":"pi-id","cwd":"%s"}\n' "$PWD" >"$file"
        printf '%s\n' '{"type":"message","message":{"role":"user","content":"initial task"}}' \
            '{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"answer"}]}}' >>"$file"
    fi
    printf '%s\n' '{"type":"session","id":"pi-id"}' '{"type":"agent_settled","aborted":false}'
fi
if [ -f history ]; then [ "$(cat history)" = "$file" ]; else echo "$file" >history; fi
"#;

fn exercise(adapter: &str) {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("dfl-{adapter}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let bin = root.join("fake");
    fs::write(&bin, NATIVE).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let dirs = RunDirs {
        workspace: root.clone(),
        run_dir: root.clone(),
        artifacts_dir: root.clone(),
        tmp_dir: root.clone(),
    };
    if adapter == "file-login" {
        fs::write(root.join("auth.json"), "{}").unwrap();
    }
    let session = root.join("session");
    fs::create_dir(&session).unwrap();
    let mut agent = crate::parser::parse_program(r#"(dfl 1) (agent test) (run test "task")"#)
        .unwrap()
        .agents
        .remove(0);
    agent.prompt = "initial task".into();
    agent.retries = 2;
    agent.session_dir = Some(session.clone());
    let run = |agent: &AgentSpec| {
        let tokens = vec![bin.display().to_string()];
        let log = root.join("events");
        let stderr = root.join("stderr");
        fs::write(&log, "").unwrap();
        fs::write(&stderr, "").unwrap();
        macro_rules! invoke {
            ($cli:expr) => {
                $cli.run_agent(
                    1,
                    agent,
                    &[],
                    &[],
                    &root,
                    &dirs,
                    &[
                        ("CODEX_HOME".into(), root.display().to_string()),
                        ("ORCA_PANE_KEY".into(), "parent".into()),
                        ("ORCA_AGENT_PANE".into(), "1".into()),
                        ("ORCA_AGENT_LAUNCH".into(), "1".into()),
                        ("ORCA_AGENT_LAUNCH_TOKEN".into(), "launch".into()),
                        ("ORCA_AGENT_HOOK_PORT".into(), "1234".into()),
                        ("ORCA_AGENT_HOOK_TOKEN".into(), "token".into()),
                        ("ORCA_AGENT_HOOK_ENDPOINT".into(), "endpoint".into()),
                        ("ORCA_PI_STATUS_OWNED".into(), "1".into()),
                        ("ORCA_PI_TITLE_MARKER_OWNED".into(), "1".into()),
                        ("ORCA_STRUCTURED_SESSION".into(), "1".into()),
                        ("ORCA_CLI_BIN_DIR".into(), "cli".into()),
                        ("ORCA_WORKSPACE_ID".into(), "workspace".into()),
                        ("ORCA_WORKTREE_ID".into(), "tree".into()),
                        ("OTHER_HOOK".into(), "enabled".into()),
                    ],
                    &log,
                    &stderr,
                    "test",
                    OutputFormat::Exec,
                    false,
                    Duration::from_secs(5),
                    &mut PiStats::default(),
                    None,
                )
            };
        }
        if adapter == "pi" {
            invoke!(pi::PiAdapter::new(tokens).unwrap())
        } else {
            invoke!(codex::CodexAdapter::new(tokens).unwrap())
        }
    };
    let started = session.join("started");
    fs::write(&started, "").unwrap();
    assert!(run(&agent).unwrap_err().message.contains("session"));
    assert!(!root.join("calls").exists());
    assert!(!root.join("discovery").exists());
    fs::remove_file(&started).unwrap();
    run(&agent).unwrap();
    assert!(started.is_file());
    let file = fs::read_to_string(root.join("history")).unwrap();
    let file = file.trim();
    let initial = fs::read_to_string(file).unwrap();
    let lines: Vec<_> = initial.lines().collect();
    let [header, user, assistant] = lines[..] else {
        panic!("unexpected history")
    };
    // An interrupted initial turn can be verified and reopened before its answer.
    let interrupted = format!("{header}\n{user}\n");
    fs::write(file, &interrupted).unwrap();
    let partial = root.join("partial");
    fs::create_dir(&partial).unwrap();
    agent.session_dir = Some(partial);
    let id = fs::read_to_string(session.join("session.id")).unwrap();
    Session::open(&agent)
        .unwrap()
        .unwrap()
        .finish(
            Some(&id),
            &root,
            adapter == "pi",
            false,
            |_| Ok(file.into()),
        )
        .unwrap();
    let mut reopened = Session::open(&agent).unwrap().unwrap();
    reopened
        .verify(Path::new(file), &id, &root, adapter == "pi", false)
        .unwrap();
    assert!(reopened
        .verify(Path::new(file), &id, &root, adapter == "pi", true)
        .is_err());
    agent.session_dir = Some(session.clone());
    fs::write(file, &initial).unwrap();
    agent.prompt = "feedback only".into();
    agent.correction = true;
    run(&agent).unwrap();
    if adapter != "pi" {
        let log = fs::read_to_string(root.join("events")).unwrap();
        assert!(log.contains(r#""input_tokens":10,"cached_input_tokens":0,"output_tokens":3"#));
    }
    let history = fs::read_to_string(file).unwrap();
    if adapter == "file-login" {
        // A pre-app-server retry marker must not cause a profile write or removal.
        fs::write(root.join("dfl-123-old.config.toml"), "user profile").unwrap();
        fs::write(
            session.join("codex-config"),
            format!("dfl-123-old\n{}", root.display()),
        )
        .unwrap();
    }
    fs::write(root.join("interrupt"), "").unwrap();
    assert!(run(&agent).is_err());
    fs::remove_file(root.join("interrupt")).unwrap();
    let pending = fs::read_to_string(file).unwrap();
    assert!(pending.len() > history.len());
    for invalid in [
        initial.clone(), // Same ID and first answer, but the first correction vanished.
        pending.replace("second", "edited"), // Same length, different answer.
        format!("{header}\n{{}}\n"),
        interrupted,
        format!("{header}\n{assistant}\n"),
        format!("{header}\n{assistant}\n{user}\n"),
        history.replace("answer", " "),
        format!("{history}{{"),
    ] {
        fs::write(file, invalid).unwrap();
        assert!(run(&agent).unwrap_err().message.contains("session"));
    }
    fs::write(file, &pending).unwrap();
    let pin = session.join("history.pin");
    let saved = fs::read(&pin).unwrap();
    fs::remove_file(&pin).unwrap();
    assert!(run(&agent).unwrap_err().message.contains("session"));
    fs::write(pin, saved).unwrap();
    run(&agent).unwrap();
    if adapter != "pi" {
        let log = fs::read_to_string(root.join("events")).unwrap();
        assert_eq!(log.matches(r#""usage""#).count(), 1);
        assert!(log.contains(r#""input_tokens":15,"cached_input_tokens":0,"output_tokens":4"#));
        let original = root.join("config.toml");
        fs::write(&original, "changed").unwrap();
        assert!(run(&agent).unwrap_err().message.contains("session"));
        if adapter == "codex" {
            let copy = session.join("home/config.toml");
            fs::write(&copy, "changed").unwrap();
            assert!(run(&agent).unwrap_err().message.contains("session"));
            fs::remove_file(&original).unwrap();
            assert!(run(&agent).unwrap_err().message.contains("session"));
            fs::write(&copy, "").unwrap();
        } else {
            fs::remove_file(&original).unwrap();
        }
        assert_eq!(
            fs::read_to_string(root.join("discovery")).unwrap(),
            "mcp\nmcp\nmcp\nmcp\n"
        );
    }
    fs::remove_file(file).unwrap();
    assert!(run(&agent).unwrap_err().message.contains("session"));
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "turn\nturn\nturn\nturn\n"
    );
    if adapter == "file-login" {
        assert_eq!(fs::read_to_string(root.join("auth.json")).unwrap(), "{}");
        assert_eq!(
            fs::read_to_string(root.join("dfl-123-old.config.toml")).unwrap(),
            "user profile"
        );
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn pi_reopens_only_the_saved_session() {
    exercise("pi");
}

#[test]
fn codex_resumes_in_the_same_temporary_home() {
    exercise("codex");
}

#[test]
fn codex_resumes_in_original_home_without_a_profile() {
    exercise("file-login");
}
