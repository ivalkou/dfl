"""Exercise the Cargo test binary with a real controlling terminal."""

import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import signal
import struct
import subprocess
import sys
import termios
import time


class Session:
    def __init__(self, *args, term="xterm", colors=False, editor=None, tmpdir=None, extra_env=None):
        self.args = args
        self.output = b""
        self.pid, self.fd = pty.fork()
        if not self.pid:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
            env = dict(PATH="/usr/bin:/bin", HOME=os.getcwd(), TERM=term, NO_COLOR="1")
            # Never trigger real desktop alerts from PTY tests.
            if extra_env is None:
                env["CI"] = "1"
            env.update(extra_env or {})
            if tmpdir:
                env["TMPDIR"] = str(tmpdir.resolve())
            if colors:
                del env["NO_COLOR"]
            if editor:
                env["EDITOR"] = editor
            # Keep the slave open to check restoration before PTY hangup. Caught
            # signals reset to default on exec, so only this observer ignores them.
            for sig in (signal.SIGINT, signal.SIGTERM):
                signal.signal(sig, lambda *_: None)
            saved = termios.tcgetattr(0)
            saved[6][termios.VMIN], saved[6][termios.VTIME] = 3, 2
            termios.tcsetattr(0, termios.TCSANOW, saved)
            before = termios.tcgetattr(0)
            code = subprocess.call([sys.argv[1], *args], env=env)
            after = termios.tcgetattr(0)
            # Darwin sets PENDIN when canonical processing resumes.
            after[3] &= ~getattr(termios, "PENDIN", 0)
            before[3] &= ~getattr(termios, "PENDIN", 0)
            assert after == before, "terminal settings not restored"
            os._exit(code if code >= 0 else 255)

    def __enter__(self):
        return self

    def __exit__(self, error, *_):
        if error:
            print(self.args, self.output[-4000:], file=sys.stderr)
        if self.pid:
            os.killpg(self.pid, signal.SIGKILL)
        os.close(self.fd)
        if self.pid:
            os.waitpid(self.pid, 0)

    def wait(self, condition, description):
        deadline = time.monotonic() + 8
        while not condition():
            assert time.monotonic() < deadline, f"timeout waiting for {description}"
            if select.select([self.fd], [], [], 0.05)[0]:
                try:
                    chunk = os.read(self.fd, 65536)
                except OSError as exc:
                    if exc.errno != errno.EIO:  # Linux PTY hangup
                        raise
                    chunk = b""
                if not chunk:
                    break
                self.output += chunk
        assert condition(), f"terminal closed before {description}"

    def expect(self, *words):
        def visible():
            text = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", self.output).lower()
            # Ignore ASCII case in labels, but match typed Cyrillic exactly.
            return all(word.encode().lower() in text for word in words)

        self.wait(visible, words)

    def send(self, keys):
        self.output = b""
        os.write(self.fd, keys)

    def exit(self, key=b"\x03", code=0):
        if code == 0:
            assert b"[Enter] exit" not in self.output
            self.send(b"\r")  # Enter must leave completed results open.
        # An automatic exit must not pass just because the prompt was printed.
        time.sleep(0.15)
        self.assert_running()
        self.send(key)
        self.finish(code)

    def close_result(self, code=0):
        self.expect("[r] retry" if code == 1 else "[r] rerun", "[q] exit")
        self.assert_running()
        os.write(self.fd, b"q")
        self.finish(code)
        assert b"\x1b[?1049l" in self.output
        tail = self.output.rsplit(b"\x1b[?1049l", 1)[1]
        assert re.search(rb"dfl resume [0-9-]+", tail)
        assert tail.count(b"Adapter") == 1 and b"Artifacts" in tail and b"Logs" in tail, tail
        assert (b"read only" in tail) == (code == 0)

    def finish(self, code=0):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.pid = None
                # The last OSC title reset may still be queued after process exit.
                while select.select([self.fd], [], [], 0)[0]:
                    try:
                        chunk = os.read(self.fd, 65536)
                    except OSError as exc:
                        if exc.errno == errno.EIO:
                            break
                        raise
                    if not chunk:
                        break
                    self.output += chunk
                assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == code, status
                return
            # Darwin can wait for the PTY output queue to drain on close.
            if select.select([self.fd], [], [], 0.02)[0]:
                try:
                    self.output += os.read(self.fd, 65536)
                except OSError as exc:
                    if exc.errno != errno.EIO:
                        raise
        raise AssertionError("session did not exit")

    def assert_running(self):
        pid, status = os.waitpid(self.pid, os.WNOHANG)
        if pid:
            self.pid = None
            raise AssertionError(f"session exited before keypress: {status}")


def titles(tty):
    return [s.decode() for s in re.findall(rb"\x1b\]2;(.*?)\x1b\\", tty.output)]


def statuses(run):
    events = map(json.loads, (run / "journal.jsonl").read_text().splitlines())
    return [event["status"] for event in events if event["type"] == "status"]


def snapshot():
    return {p: (p.stat().st_mtime_ns, p.read_bytes()) for p in Path.cwd().rglob("*") if p.is_file()}


if len(sys.argv) != 2 or any(Path.cwd().iterdir()):
    sys.exit("Expected a dfl binary argument and an empty test directory")

Path("init.dfl").write_text("(dfl 1)\n")
Path("answer.dfl").write_text('(dfl 1) (return "yes")')
Path("answer.test.dfl").write_text('''(dfl 1 :type test)
(test "right" :workflow "answer.dfl" (expect :return "yes"))
(test "wrong" :workflow "answer.dfl" (expect :return "no"))
''')
with Session("test", "answer.test.dfl", colors=True) as tty:
    tty.finish(1)
    assert b"\x1b[1;32mPASS\x1b[0m  right" in tty.output
    assert b"\x1b[1;31mFAIL\x1b[0m  wrong" in tty.output
    assert b"\x1b[32m1 passed\x1b[0m, \x1b[1;31m1 failed\x1b[0m" in tty.output
for options in ({}, {"term": "dumb", "colors": True}):
    with Session("test", "answer.test.dfl", **options) as tty:
        tty.finish(1)
        assert b"\x1b" not in tty.output and b"1 passed, 1 failed" in tty.output
Path("answer.dfl").unlink()
Path("answer.test.dfl").unlink()

work = Path("sub")
work.mkdir()
source = Path("history.dfl")
source.write_text('''(dfl 1 :workspace "sub" :params ((question) (topic)))
(log "First result")
(shell "echo once >> trace")
(shell "echo attempt >> trace; if mkdir first; then sleep 30; fi")
(shell analyst "printf '%s' '| Name | Value |
|---|---|
| **archived-result** | 42 |'")
(return (output "analyst"))
''')
with Session("run", source.name, "--config", "init.dfl", "--param", "question=findme by input",
             "--param", "topic=another term",
             editor="/bin/sh -c 'echo edited-artifact > \"$1\"' editor") as tty:
    tty.wait((work / "first").exists, "active Bash step")
    tty.wait(lambda: titles(tty) == ["dfl - history"], "running title")
    tty.expect("▶ [1] Workflow", "[2] Result", "[3] Changes", "[v] Graph", "[f] follow",
               "echo attempt", "step 2  shell", "[Space] fold")
    tty.send(b"v")
    tty.expect("[v] Tree", "[←/→] pan")
    tty.send(b"\r")
    tty.expect("Details", "command:", "[Esc] back")
    tty.send(b"\x1b")
    tty.expect("Graph", "[Ctrl+C] interrupt")
    assert b"Paused" not in tty.output
    tty.send(b"\t")
    tty.expect("Result", "Partial", "First result", "▶ [2] Result", "step 2  shell", "[↑/↓] scroll")
    assert b"activity" not in tty.output.lower()
    tty.send(b"\r")
    tty.expect("Details", "[Esc] back", "echo attempt")
    tty.send(b"\x1b")
    tty.expect("Result", "Partial")
    # A mode shortcut outside Workflow must not change its saved view.
    tty.send(b"v\t")
    tty.expect("▶ [3] Changes", "All changes")
    tty.send(b"\t")
    tty.expect("▶ [4] Artifacts")
    # Cycling through the other tabs must preserve the Workflow mode.
    tty.send(b"\t")
    tty.expect("▶ [1] Workflow", "[v] Tree", "[←/→] pan")
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 8, 44, 0, 0))
    tty.send(b"f")
    tty.expect("Graph", "[f] follow")
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
    tty.send(b"\x03")
    tty.expect("Interrupted", "Graph", "[r] resume")
    assert titles(tty)[-1] == "dfl - history [interrupted]"
    run, = (work / ".dfl/runs").iterdir()
    assert statuses(run)[-1] == "interrupted"
    artifact = run / "artifacts" / "review.txt"
    artifact.write_text("initial-artifact")
    tty.send(b"4")
    tty.expect("▶ [4] Artifacts", "initial-artifact", "[e] editor")
    tty.send(b"\r")
    tty.expect("initial-artifact", "Scroll")
    tty.send(b"e")
    tty.expect("edited-artifact")
    assert artifact.read_text().strip() == "edited-artifact"
    tty.send(b"1")
    tty.expect("▶ [1] Workflow")
    tty.send(b"\t")
    tty.expect("Result", "[r] resume")
    tty.send(b"p\r")
    tty.expect("Details", "[Esc] back", "[r] resume")
    tty.send(b"\x1b")
    tty.expect("Result", "▶ [2] Result", "[↑/↓] scroll")
    tty.send(b"\x1b[Z")
    tty.expect("▶ [1] Workflow", "[v] Tree", "[←/→] pan")
    tty.send(b"r")
    tty.wait(lambda: "dfl - history" in titles(tty), "resumed title")
    tty.expect("Completed", "Graph", "Activity")
    assert b"\x1b[?1049l" not in tty.output
    tty.close_result()
    assert f"dfl resume {run.name}".encode() in tty.output.rsplit(b"\x1b[?1049l", 1)[1]
    assert titles(tty)[-1] == ""
assert statuses(run)[-1] == "done"
assert (work / "trace").read_text().splitlines() == ["once", "attempt", "attempt"]

Path("retry.dfl").write_text('''(dfl 1 :params ((task :default "Review API")))
(shell "echo once >> trace")
(shell "echo attempt >> trace; if mkdir first; then exit 7; fi")
''')
with Session("run", "retry.dfl", "--config", "init.dfl") as tty:
    tty.expect("Failed", "Tree", "stats")
    tty.expect("Workflow failed", "Press [2] to view result", "● Result")
    assert titles(tty)[-1] == "dfl - retry [failed]"
    tty.send(b"2")
    tty.expect("Result", "dfl resume")
    tty.close_result(1)
    assert b"[Enter] retry" not in tty.output
    assert titles(tty)[-1] == ""
failed, = (p for p in Path(".dfl/runs").iterdir() if p.is_dir())
assert statuses(failed)[-1] == "failed"
with Session("resume", failed.name) as tty:
    tty.close_result()
    assert "dfl - retry" in titles(tty)
assert statuses(failed)[-1] == "done"
assert Path("trace").read_text().splitlines() == ["once", "attempt", "attempt"]

# Retry keeps one journal across failures. Only unfinished branches run again.
Path("retry-child.dfl").write_text('''(dfl 1)
(parallel (shell saved "echo once >> saved.calls; printf kept")
          (shell "echo attempt >> left.calls; test -f allow-left"))
(return (output "saved"))
''')
Path("retry-parent.dfl").write_text('''(dfl 1)
(parallel (run-file child "retry-child.dfl")
          (shell "echo attempt >> right.calls; test -f allow-right"))
(shell "echo {{output:child}} > kept.txt")
''')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "retry-parent.dfl", "--config", "init.dfl") as tty:
    tty.expect("Failed", "[r] retry", "[Ctrl+R] rerun")
    retry_run, = set(Path(".dfl/runs").iterdir()) - prior
    tty.send(b"\x12")
    tty.expect("Start a new run?")
    tty.send(b"\x1b")
    tty.expect("[r] retry")
    Path("allow-right").touch()
    tty.send(b"2")
    tty.expect("▶ [2] Result", "[r] retry")
    tty.send(b"r")
    tty.expect("Failed", "[r] retry", "▶ [2] Result")
    tty.send(b"1")
    tty.expect("▶ [1] Workflow", "restored")
    assert b"\x1b[?1049l" not in tty.output
    Path("allow-left").touch()
    tty.send(b"r")
    tty.expect("Completed", "restored", "[r] rerun")
    assert b"\x1b[?1049l" not in tty.output
    tty.close_result()
assert set(Path(".dfl/runs").iterdir()) - prior == {retry_run}
assert statuses(retry_run)[-1] == "done"
assert Path("saved.calls").read_text() == "once\n"
assert Path("left.calls").read_text() == "attempt\n" * 3
assert Path("right.calls").read_text() == "attempt\n" * 2
assert Path("kept.txt").read_text() == "kept\n"

Path("cancel.dfl").write_text('(dfl 1)\n(shell "touch started; sleep 30")\n')
for stop in ("running", "signal"):
    previous = set(Path(".dfl/runs").iterdir())
    with Session("run", "cancel.dfl", "--config", "init.dfl") as tty:
        started = Path("started")
        tty.wait(started.exists, "active Bash step")
        started.unlink()
        if stop == "signal":
            for _ in range(2):
                tty.send(b"ordinary keys\r")
                tty.expect("Details", "[Ctrl+C] interrupt")
                tty.send(b"\x03")
                tty.expect("Interrupted", "Details", "[r] resume")
                tty.send(b"r")
                tty.expect("Details", "[Ctrl+C] interrupt")
                tty.send(b"\x1b")
                tty.expect("Tree", "[Ctrl+C] interrupt")
                tty.wait(started.exists, "resumed Bash step")
                started.unlink()
            tty.send(b"ordinary keys")
            os.killpg(tty.pid, signal.SIGTERM)
            tty.finish(130)
        else:
            tty.send(b"\x03")
            tty.expect("Interrupted", "■ Workflow interrupted", "[r] resume", "[Ctrl+R] rerun", "● Result")
            assert titles(tty)[-1] == "dfl - cancel [interrupted]"
            assert b"error:" not in tty.output
            tty.exit(b"\x03", 130)
            assert b"dfl resume " in tty.output.rsplit(b"\x1b[?1049l", 1)[1]
    cancelled, = set(Path(".dfl/runs").iterdir()) - previous
    assert statuses(cancelled)[-1] == "interrupted"

# The former pause key is ignored during execution.
Path("stable.dfl").write_text('(dfl 1) (shell "touch pending; while ! test -f release; do sleep 0.05; done")')
with Session("run", "stable.dfl", "--config", "init.dfl") as tty:
    tty.wait(Path("pending").exists, "step awaiting release")
    tty.send(b"p\t\r")
    tty.expect("Details", "[Ctrl+C] interrupt", "touch pending")
    Path("release").touch()
    tty.expect("Completed", "[r] rerun")
    assert b"Details" in tty.output.split(b"Completed")[-1]
    tty.send(b"p\r\x1b")
    tty.expect("Completed", "Result", "▶ [2] Result", "[↑/↓] scroll")
    tty.send(b"\x1b[Z")
    tty.expect("▶ [1] Workflow", "[v] Graph", "[Space] fold")
    tty.send(b"\x1b\r")
    tty.expect("Details", "[Esc] back")
    tty.close_result()

# The selected control step reports actual decisions, not the last child's log.
Path("choices.dfl").write_text('''(dfl 1)
(if #f (log "unused") (log "chosen"))
(until #f :max 2 :on-limit (log "limit") (log "tick"))
''')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "choices.dfl", "--config", "init.dfl") as tty:
    tty.expect("Completed", "Tree")
    tty.send(b"\x1b[A" * 8 + b"\rl")
    tty.expect("Details", "Activity", "if #f → else")
    tty.send(b"\x1b")
    tty.expect("Tree", "if #f → else")
    tty.send(b"\x1b[B" * 3)
    tty.expect("Iteration 1/2: #f → repeat", "Iteration 2/2: #f → on-limit")
    tty.send(b"2")
    tty.expect("Result", "▶ [2] Result", "artifacts", "[↑/↓] scroll")
    assert b"activity" not in tty.output.lower() and b"Iteration 2/2" not in tty.output
    tty.close_result()
choice_run, = set(Path(".dfl/runs").iterdir()) - prior
with Session("resume", choice_run.name) as tty:
    tty.expect("Read only", "▶ [1] Workflow", "Activity")
    tty.send(b"\r")
    tty.expect("Details", "[l] expand", "if #f")
    tty.send(b"\x1b")
    tty.expect("Tree")
    tty.send(b"\x1b[B" * 3)
    tty.expect("Iteration 1: #f")
    tty.exit()

# Stop in iteration two before revisiting the last step. Only the current
# iteration's completed prefix should reappear as restored on resume.
Path("iterations.dfl").write_text('''(dfl 1)
(until (exists? "loop-release") :max 5
  (shell stamp "if test -f loop-trace; then echo second-stamp; else echo first-stamp; fi")
  (shell "if test -f loop-trace; then touch loop-waiting; until test -f loop-release; do (( SECONDS < 30 )) || exit 1; sleep 0.05; done; fi")
  (shell later "echo {{output:stamp}} >> loop-trace"))
''')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "iterations.dfl", "--config", "init.dfl") as tty:
    waiting = Path("loop-waiting")
    tty.wait(waiting.exists, "second iteration")
    tty.expect("▶ [1] Workflow", "2/5", "[Ctrl+C] interrupt")
    # Resize after the child's initial PTY setup so Graph also shows the loop header.
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 72, 160, 0, 0))
    tty.send("м".encode())
    tty.expect("[v] Tree", "2/5", "○ shell later")
    tty.send("М".encode())
    tty.expect("[v] Graph", "2/5", "○ shell later")
    tty.send(b"\x1b[B\r")
    tty.expect("Details", "shell later", "Not visited")
    tty.send(b"\x1b")
    tty.expect("Tree", "[Ctrl+C] interrupt")
    tty.send(b"\x03")
    tty.expect("Interrupted", "[r] resume")
    waiting.unlink()
    tty.send(b"r")
    tty.wait(waiting.exists, "resumed second iteration")
    tty.send(b"V")
    tty.expect("[v] Tree", "2/5", "✓ restored shell stamp", "○ shell later")
    Path("loop-release").touch()
    tty.expect("Completed", "[r] rerun")
    tty.close_result()
assert Path("loop-trace").read_text().splitlines() == ["first-stamp", "second-stamp"]
loop_run, = set(Path(".dfl/runs").iterdir()) - prior
with Session("resume", loop_run.name) as tty:
    tty.expect("Read only", "Recorded steps", "first-stamp")
    tty.send(b"\x1b[B" * 4)  # Two more shell steps and the first condition precede stamp #2.
    tty.expect("second-stamp")
    tty.exit()

# An interrupt ends the attempt, not the dashboard. Rerun never resumes it.
Path("stop.dfl").write_text('(dfl 1) (shell "echo before >> count") (shell "if mkdir stopping; then sleep 30; fi")')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "stop.dfl", "--config", "init.dfl") as tty:
    tty.wait(Path("stopping").exists, "interruptible step")
    tty.send(b"\x03")
    tty.expect("Interrupted", "[r] resume", "[Ctrl+R] rerun")
    tty.send(b"\x12")
    tty.expect("Start a new run?", "[Enter] start")
    tty.send(b"\r")
    tty.expect("Completed")
    tty.close_result()
assert Path("count").read_text().splitlines() == ["before", "before"]
assert sorted(statuses(p)[-1] for p in set(Path(".dfl/runs").iterdir()) - prior) == ["done", "interrupted"]

# Rebuild the table from Markdown, not from already wrapped screen rows.
Path("table.dfl").write_text('(dfl 1) (return "Component | Description\n--- | ---\nFrontend | A long description for the result panel")')
with Session("run", "table.dfl", "--config", "init.dfl") as tty:
    tty.expect("Completed", "[r] rerun")
    tty.send(b"2")
    tty.expect("┌───────────┬", "result panel")
    for cols, expected in [
        (26, "Component: Frontend"),
        (36, "┌" + "─" * 11 + "┬" + "─" * 17 + "┐"),
        (160, "A long description for the result panel"),
    ]:
        tty.output = b""
        fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, cols, 0, 0))
        tty.expect(expected)
    tty.close_result()

# A repeat starts over in a fresh run; editing never changes the old journal.
# Native dispatch is avoided even on a developer desktop.
Path("notify.dfl").write_text('(dfl 1) (gate review "Private question") (log "approved")')
Path("notify-init.dfl").write_text('(dfl 1) (set :notifications terminal :bell #t)')
with Session("run", "notify.dfl", "--config", "notify-init.dfl", extra_env={"TERM_PROGRAM": "iTerm.app", "CI": "false"}) as tty:
    tty.expect("Private question")
    assert tty.output.count(b"\x07") == 1
    assert tty.output.count(b"\x1b]9;") == 1
    assert "DFL · notify: Approval required\x1b\\".encode() in tty.output
    tty.send(b"a")
    tty.close_result()
    assert tty.output.count(b"\x07") == 1
    assert tty.output.count(b"\x1b]9;") == 1
    assert "DFL · notify: Completed\x1b\\".encode() in tty.output
Path("notify-init.dfl").write_text('(dfl 1) (set :notifications off :bell #t)')
Path("notify.dfl").write_text('(dfl 1) (fail "private")')
with Session("run", "notify.dfl", "--config", "notify-init.dfl", extra_env={"TERM_PROGRAM": "WezTerm"}) as tty:
    tty.close_result(1)
    assert tty.output.count(b"\x07") == 1 and b"\x1b]777;" not in tty.output

# One foreground record, including the gate handoff and dashboard exit.
Path("orca.dfl").write_text('(dfl 1) (gate review "Private question") (log "approved")')
pane = {"ORCA_PANE_KEY": "test-pane", "ORCA_AGENT_PANE": "1"}
Path("keys.dfl").write_text('(dfl 1) (shell "sleep 30")')
with Session("run", "keys.dfl", "--config", "init.dfl", extra_env=pane) as tty:
    tty.expect("Ctrl+C", "shell", "Tree")
    # The tree can show the shell before Orca receives its activity title.
    tty.wait(lambda: "DFL · keys · shell" in titles(tty), "shell activity title")
    assert b"\x1b[>1u" in tty.output
    tty.send(b"\r")
    tty.expect("[Esc] back")
    reports = []
    for key in (b"\x1b[27u", b"\x1b", b"\x1b"):
        tty.send(key)
        tty.expect("7501;state=working:app=dfl:msg=")
        if not reports:
            tty.expect("[Enter] details")
        reports.append(re.search(rb"7501;state=working:app=dfl:msg=([^\x1b]+)", tty.output)[1])
        assert b"state=idle" not in tty.output and b"\x1b[<u" not in tty.output
        assert not titles(tty)
    assert reports[0] != reports[1] and reports[1] != reports[2]
    tty.send(b"\x1b[99;5u")
    tty.expect("Workflow interrupted", "[r] resume")
    assert b"\x1b[<u" in tty.output and b"state=idle" in tty.output
    tty.send(b"q")
    tty.finish(130)
with Session("run", "orca.dfl", "--config", "init.dfl", extra_env=pane) as tty:
    tty.expect("Private question", "Approval required")
    assert b"\x07" not in tty.output
    assert tty.output.count(b"\x1b[22;2t") == 1
    assert b"7501;state=working:app=dfl:" in tty.output
    assert b"7501;state=blocked:kind=permission:app=dfl:" in tty.output
    assert titles(tty)[-1] == "DFL · orca · Approval required"
    tty.send(b"a")
    tty.close_result()
    assert b"7501;state=working:app=dfl:" in tty.output
    assert b"7501;state=done:app=dfl:" in tty.output
    assert titles(tty)[-1] == "DFL · orca · Completed"
    assert b"\x1b[22;2t" not in tty.output and tty.output.count(b"\x1b[23;2t") == 1
with Session("run", "orca.dfl", "--config", "init.dfl", extra_env=dict(pane, CODEX_THREAD_ID="parent")) as tty:
    tty.expect("Private question")
    assert not titles(tty) and b"\x1b]7501;" not in tty.output
    tty.send(b"q")
    tty.finish(3)

Path("again.dfl").write_text('(dfl 1 :params ((task)))\n(shell "echo {{task}} >> attempts")\n')
previous = set(Path(".dfl/runs").iterdir())
with Session("run", "again.dfl", "--config", "init.dfl", "--param", "task=first") as tty:
    tty.expect("Completed", "Tree", "[r] rerun", "Activity", "shell", "● Result")
    assert b"1 steps" not in tty.output
    tty.send(b"2")
    tty.expect("Result", "▶ [2] Result", "Workflow completed", "[↑/↓] scroll")
    assert "● Result".encode() not in tty.output
    tty.send(b"1v")
    tty.expect("▶ [1] Workflow", "╭", "[←/→] pan")
    assert "● Result".encode() not in tty.output
    tty.send(b"\x1b\t")
    tty.expect("▶ [2] Result", "[↑/↓] scroll")
    tty.send(b"1")
    tty.expect("▶ [1] Workflow", "[v] Tree", "[←/→] pan")
    tty.send(b"v")
    tty.expect("[v] Graph", "[Space] fold")
    tty.send(b"\r")
    tty.expect("Details", "[Esc] back")
    tty.send(b"\x1b")
    tty.expect("Tree", "[r] rerun", "Activity", "echo {{task}}")
    tty.send("К".encode())  # Russian R opens the menu, but stays literal in the field.
    tty.expect("Rerun workflow", "again", "Parameters", "Edit", "▶ task", "first", "╭", "[Ctrl+U] clear")
    tty.send("\x15КйФ.ё".encode())
    tty.expect("КйФ.ё")
    tty.send(b"\x15second\r")
    tty.expect("Start a new run?", "Confirm", "second", "[Enter] start", "new run ID")
    assert Path("attempts").read_text() == "first\n"
    tty.send(b"\r")
    tty.expect("Completed", "[r] rerun", "● Result")
    assert [t for t in titles(tty) if t] == ["dfl - again", "dfl - again [completed]"]
    tty.send(b"r")
    tty.expect("second")
    tty.send(b"\x1b")
    tty.close_result()
assert Path("attempts").read_text().splitlines() == ["first", "second"]
assert len(set(Path(".dfl/runs").iterdir()) - previous) == 2

with Session("run", "again.dfl", "--config", "init.dfl") as tty:
    tty.finish(1)
    assert b"missing required" in tty.output and b"[r] rerun" not in tty.output
with Session("run", "again.dfl", "--config", "init.dfl", "--param", "task=last") as tty:
    tty.expect("Completed", "[r] rerun")
    previous = set(Path(".dfl/runs").iterdir())
    Path("again.dfl").write_text('(dfl 1 :log-dir "fresh-logs") (log "changed")')
    tty.send(b"r\r")
    tty.expect("Start a new run?")
    tty.send(b"\r")
    tty.expect("Completed", "changed", "[r] rerun")
    tty.close_result()
    fresh, = set(Path(".dfl/runs").iterdir()) - previous
    assert (Path("fresh-logs") / fresh.name / "run.jsonl").is_file()
assert Path("attempts").read_text().splitlines() == ["first", "second", "last"]

# Rerun retains the launch-time override or fallback when a header changes.
Path("log-config.dfl").write_text('(dfl 1) (set :log-dir "fallback-logs")')
for extra, expected in [((), "fallback-logs"), (("--log-dir", "cli-logs"), "cli-logs")]:
    Path("logs.dfl").write_text('(dfl 1 :log-dir "old-logs") (log "before")')
    with Session("run", "logs.dfl", "--config", "log-config.dfl", *extra) as tty:
        tty.expect("Completed", "[r] rerun")
        previous = set(Path(".dfl/runs").iterdir())
        header = ':log-dir "overridden-logs"' if extra else ''
        Path("logs.dfl").write_text(f'(dfl 1 {header}) (log "after")')
        tty.send(b"r")
        tty.expect("Start a new run?")
        tty.send(b"\r")
        tty.expect("Completed", "after", "[r] rerun")
        tty.close_result()
        fresh, = set(Path(".dfl/runs").iterdir()) - previous
        assert (Path(expected) / fresh.name / "run.jsonl").is_file()

# A new header cannot silently switch the confirmed execution mode.
Path("mode.dfl").write_text('(dfl 1) (log "direct")')
with Session("run", "mode.dfl", "--config", "init.dfl") as tty:
    tty.expect("Completed", "[r] rerun")
    previous = set(Path(".dfl/runs").iterdir())
    Path("mode.dfl").write_text('(dfl 1 :isolate #t) (log "private")')
    tty.send(b"r")
    tty.expect("Start a new run?")
    tty.send(b"\r")
    tty.finish(1)
    assert b"requires isolated execution" in tty.output
    assert set(Path(".dfl/runs").iterdir()) == previous

# A completed selection cannot become permission to restart unfinished work.
with Session("resume") as tty:
    tty.expect("Resume sessions", "[/] search")
    assert titles(tty)[-1] == "DFL · Resume"
    tty.send("ёЙкФ.".encode())
    tty.expect("Search: ЙкФ.", "[Esc] clear")
    tty.send(b"\x1b")
    tty.expect("[/] search")
    tty.send(b"/findme")
    tty.expect("Search: findme", "history.dfl", "done", run.name)
    journal = run / "journal.jsonl"
    original = journal.read_bytes()
    journal.write_bytes(original + b'{"type":"status","status":"interrupted"}\n')
    before = snapshot()
    tty.send(b"\r")
    tty.expect("completed session changed")
    tty.finish(1)
    assert snapshot() == before
    journal.write_bytes(original)

# Expanded Details shows the latest events. Up reviews history; Down returns to the end.
Path("scroll.dfl").write_text('(dfl 1) (until #f :max 16 :on-limit (log "limit") (log "tick"))')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "scroll.dfl", "--config", "init.dfl") as tty:
    tty.expect("Completed", "Tree")
    tty.send(b"\x1b[A" * 4 + b"v")
    tty.expect("Graph", "Iteration 16/16: #f → on-limit")
    assert b"[a]" not in tty.output and b"a activity" not in tty.output
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 16, 160, 0, 0))
    tty.send(b"a\rl")
    tty.expect("Details", "Iteration 16/16", "[Esc] back")
    assert b"Iteration 1/16" not in tty.output
    tty.send(b"\x1b[A" * 50)
    tty.expect("Loop body and condition", "Iteration 1/16")
    tty.send(b"\x1b[B" * 50)
    tty.expect("Iteration 16/16")
    tty.send(b"\x1b")
    tty.expect("Activity", "▶ [1] Workflow", "Iteration 16/16: #f → on-limit", "[←/→] pan")
    tty.send(b"\t")
    tty.expect("Result", "▶ [2] Result", "[↑/↓] scroll")
    assert b"activity" not in tty.output.lower()
    tty.send(b"a\x1b\x1b[Z")
    tty.expect("[v] Tree", "▶ [1] Workflow", "Activity", "[←/→] pan")
    tty.close_result()
scroll_run, = set(Path(".dfl/runs").iterdir()) - prior
with Session("resume", scroll_run.name) as tty:
    tty.expect("Read only", "▶ [1] Workflow", "Activity")
    tty.send(b"a2")
    tty.expect("▶ [2] Result", "[↑/↓] scroll")
    assert b"activity" not in tty.output.lower()
    assert b"[a]" not in tty.output
    tty.exit()

# Foreground runs offer a decision at each gate round without an opt-in flag.
Path("draft.md").write_text("First draft preview\n")
Path("review.dfl").write_text('''(dfl 1)
(gate editorial "Check the draft." :reads ("draft.md")
  :on-revise (shell "echo revised: $NOTE > draft.md" :env (("NOTE" "{{output:editorial}}"))))
(shell "touch approved")
''')
gate_actions = ("[a] Approve", "[r] Reject", "[q] Suspend")
comment = "ЙкФс.ё Add café details"
with Session("run", "review.dfl", "--config", "init.dfl") as tty:
    tty.expect("editorial", "First draft preview", "[c] Request changes", "Direct workspace", "Rejection does not undo edits", *gate_actions)
    assert b"[a] Approve" in tty.output
    tty.send("С".encode())
    tty.expect("Review comment:", "[Enter] submit")
    tty.send(comment[:-2].encode() + b"s\x1b[Dl\r")  # Insert before the final 's'.
    tty.expect("editorial", f"revised: {comment}", "[c] Request changes", *gate_actions)
    assert Path("draft.md").read_text() == f"revised: {comment}\n"
    assert not Path("approved").exists()
    tty.send("ф".encode())
    tty.expect("Completed")
    tty.close_result()
assert Path("approved").exists()

# Suspend without deciding, then answer the same request from a fresh terminal.
Path("publish.dfl").write_text('''(dfl 1)
(gate publication "Check the release." :reads ("draft.md"))
(shell "touch published")
''')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "publish.dfl", "--config", "init.dfl") as tty:
    tty.expect("publication", f"revised: {comment}", *gate_actions)
    assert b"[c] request changes" not in tty.output.lower()
    tty.send(b"Q")
    tty.finish(3)
    tail = tty.output.rsplit(b"\x1b[?1049l", 1)[1]
    assert b"publish.dfl" in tail and b"waiting" in tail and b"dfl gate " in tail, tail
pending_run, = set(Path(".dfl/runs").iterdir()) - prior
assert statuses(pending_run)[-1] == "waiting"
with Session("gate", colors=True) as tty:
    tty.expect("Pending gates", "publication", pending_run.name, "[Enter] review")
    assert b"\x1b[?1049h" in tty.output
    tty.output = b""
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 35, 0, 0))
    tty.expect("[↑/↓]", "[Enter] review", "[/]", "[q] quit")
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
    tty.expect(pending_run.name)
    tty.send(".йКё/".encode())
    tty.expect("No matching gates", "йКё/", "[Esc] clear")
    tty.send(b"\x1b")
    tty.expect("publication", "[Enter] review")
    tty.send(b"\r")
    tty.expect("publication", "Check the release.", *gate_actions)
    tty.send("Й".encode())
    tty.finish(3)
    assert b"\x1b[?1049l" in tty.output
    assert b"Review suspended" in tty.output
with Session("gate", pending_run.name) as tty:
    tty.expect("publication", f"revised: {comment}", *gate_actions)
    assert b"[c] request changes" not in tty.output.lower()
    tty.send("к".encode())
    tty.expect("Rejection reason")
    tty.send(b"\r")
    tty.finish(4)
assert statuses(pending_run)[-1] == "rejected"
assert not Path("published").exists()

# A direct run can enter review and resume through an internal .dfl link.
linked = Path("linked-workspace")
(linked / "state").mkdir(parents=True)
(linked / ".dfl").symlink_to("state", target_is_directory=True)
(linked / "draft.md").write_text("Linked draft preview\n")
with Session("run", "publish.dfl", "--workspace", str(linked), "--config", "init.dfl") as tty:
    tty.expect("publication", "Direct workspace", "Linked draft preview", *gate_actions)
    tty.send(b"Q")
    tty.finish(3)
linked_run, = (linked / "state/runs").iterdir()
assert statuses(linked_run)[-1] == "waiting"
assert not (linked / "published").exists()
with Session("gate", linked_run.name, "--workspace", str(linked)) as tty:
    tty.expect("publication", "Linked draft preview", *gate_actions)
    tty.send(b"A")
    tty.expect("Completed")
    tty.close_result()
assert statuses(linked_run)[-1] == "done"
assert (linked / "published").is_file()

# Interactive editing refreshes, never approves. Explicit actions and JSONL
# remain noninteractive even on a controlling terminal.
Path("editing.dfl").write_text('''(dfl 1)
(gate editing "Check draft." :reads ("draft.md" "notes.md") :writes ("draft.md"))
(gate final-check "Final check.")
''')
Path("notes.md").write_text("First line of notes\n" + "note\n" * 34 + "Last line of notes\n")
Path("editor.sh").write_text('printf "Edited draft\\n" > "$1"\n')
prior = set(Path(".dfl/runs").iterdir())
with Session("run", "editing.dfl", "--output", "jsonl", "--config", "init.dfl") as tty:
    tty.finish(3)
    assert b'[a] Approve' not in tty.output
    assert b'"type":"gate_pending"' in tty.output
edit_run, = set(Path(".dfl/runs").iterdir()) - prior
with Session("resume", edit_run.name, editor="sh editor.sh", extra_env={"SSH_TTY": "test"}) as tty:
    tty.expect("[e] Edit", "1/2", *gate_actions)
    tty.send("В".encode())
    tty.expect(str(Path("draft.md").resolve()), "[d] hide details")
    tty.send(b"D")
    tty.expect("[d] details")
    tty.send(b"\t")
    tty.expect("2/2", "First line of notes", "read only")
    assert b"Last line of notes" not in tty.output
    tty.send(b"\x1b[B" * 10)
    tty.expect("Last line of notes")
    # Refresh the second file in place, keeping the scrolled viewport.
    Path("notes.md").write_text(Path("notes.md").read_text().replace("Last line of notes", "Updated last line"))
    tty.send("а".encode())
    tty.expect("Updated last line", "request")
    assert b"\x1b[?1049" not in tty.output and b"\x1b[2J" not in tty.output
    assert b"First line of notes" not in tty.output
    tty.send(b"\x1b[D")
    tty.expect("1/2", "[e] Edit")
    tty.send("у".encode())
    tty.expect("Edited draft", *gate_actions)
    # One handoff to the external editor; no intermediate workflow dashboard.
    assert tty.output.count(b"\x1b[?1049l") == 1
    assert tty.output.count(b"\x1b[?1049h") == 1
    Path("draft.md").write_text("Edited outside DFL\n")
    tty.send(b"a")
    tty.expect("refresh the request", "Edited outside DFL", *gate_actions)
    assert b"\x07" not in tty.output
    tty.send(b"f")
    tty.expect("request")
    assert b"\x1b[?1049" not in tty.output and b"\x1b[2J" not in tty.output
    tty.send(b"\x1b")
    tty.finish(3)
with Session("gate", edit_run.name, "approve") as tty:
    tty.finish(3)
    assert b'final-check' in tty.output and b'[a] Approve' not in tty.output

# A nested run in the adapter's background process group must finish without
# reading the foreground session's keys.
Path("inner.dfl").write_text('(dfl 1)\n(log "inner-result")\n')
Path("outer.dfl").write_text('(dfl 1)\n(agent nested)\n(run nested "test")\n')
command = f"{shlex.quote(sys.argv[1])} run inner.dfl --config init.dfl && touch returned"
with Session("run", "outer.dfl", "--config", "init.dfl", "--agent-command", command) as tty:
    tty.wait(Path("returned").exists, "nested run to exit without input")
    tty.expect("inner-result")
    tty.close_result()

with Session("run", "inner.dfl", "--config", "init.dfl", term="dumb") as tty:
    tty.expect("inner-result")
    tty.finish()
    assert b"[Ctrl+C] exit" not in tty.output
with Session("run", "inner.dfl", "--config", "init.dfl", "--output", "jsonl") as tty:
    tty.expect('"done"')
    tty.finish()
    assert [json.loads(line)["type"] for line in tty.output.splitlines()][-1] == "done"

def tree_link(prefix, selected=False):
    marker = "▶ " if selected else "  "
    background = "\x1b[48;5;236m" if selected else ""
    return f"{marker}\x1b[2m{prefix}\x1b[0m{background}".encode()


# The longest detail is 162 cells, so panning the 158-cell viewport clips
# four cells from the left, between the two glyphs of the selected branch.
Path("links.dfl").write_text(f'''(dfl 1)
(seq (shell build "{'x' * 144}") (shell check "true"))
(log "end")
''')
with Session("view", "links.dfl", colors=True) as tty:
    tty.expect("Graph", "[v] Tree")
    tty.send(b"v")
    tty.expect("Tree", "[v] Graph", "shell build")
    label = b"\x1b[35m[-] shell build\x1b[0m"
    assert tree_link("│  ├─ ") + label in tty.output
    assert tree_link("│  └─ ") + b"\x1b[35m[-] shell check" in tty.output
    assert "\x1b[2m│  │".encode() in tty.output
    tty.send(b"\x1b[B" * 2)
    tty.expect("▶ │  ├─ [-] shell build")
    assert tree_link("│  ├─ ", selected=True) + label in tty.output
    tty.send(b"\x1b[C")
    tty.expect("▶ ─ [-] shell build")
    assert tree_link("─ ", selected=True) + label in tty.output
    tty.send(b"q")
    tty.finish()


# The two streams share the same colored step labels. Only the compact
# terminal view shortens tool errors, not the trace or verbose output.
Path("parallel.dfl").write_text('''(dfl 1)
(agent left)
(agent right)
(parallel (run left "test") (run right "test"))
''')
message = "building\nERROR[E01]: mismatch\nlocation: " + "x" * 240 + "\nextra detail\nlast detail"
events = [
    {"type": "session", "version": 3, "id": "test", "timestamp": "2024-01-01T00:00:00Z", "cwd": "/tmp"},
    {"type": "tool_execution_start", "toolName": "bash", "toolCallId": "1", "args": {"command": "compile"}},
    {"type": "tool_execution_end", "toolName": "bash", "toolCallId": "1", "isError": True,
     "result": {"content": [{"type": "text", "text": message}]}},
    {"type": "agent_settled", "aborted": False},
]
for agent, target in [("left", "alpha"), ("right", "beta")]:
    events[1]["args"]["command"] = f"compile-{target}"
    Path(f"start-{agent}").write_text("".join(json.dumps(event) + "\n" for event in events[:2]))
Path("events").write_text("".join(json.dumps(event) + "\n" for event in events[2:]))
stub = Path("fake-pi")
stub.write_text('''#!/bin/sh
cat "start-$DFL_AGENT_NAME"
i=0
until test -f release-tools; do
    i=$((i + 1)); test "$i" -lt 600 || exit 1
    sleep 0.05
done
cat events
''')
stub.chmod(0o700)
args = ("run", "parallel.dfl", "--config", "init.dfl", "--adapter", "pi", "--pi-command", "./fake-pi")
prior = set(Path(".dfl/runs").iterdir())
with Session(*args, colors=True) as tty:
    tty.expect("Tree", "left", "right")
    # Use the same subdued selection as dfl view, including on running steps.
    tty.wait(lambda: re.search(rb"\x1b\[48;5;236m\x1b\[1;36m[^\x1b]*(left|right)", tty.output), "active tree selection")
    assert b"\x1b[1;7;36m" not in tty.output

    def parallel_tool_rows():
        # Read the latest complete updates below stats, not the selected Activity pane.
        rows = dict(re.findall(rb"\x1b\[(38|39);1H(.*?)\x1b\[K", tty.output))
        pairs = [(b"left", b"compile-alpha"), (b"right", b"compile-beta")]
        return all(any(row.count(agent) == 1 and tool in row and peer not in row and other not in row
                       for row in rows.values())
                   for (agent, tool), (peer, other) in zip(pairs, reversed(pairs)))

    tty.wait(parallel_tool_rows, "separate running rows with each agent's own tool")
    tree = tty.output
    # Either parallel branch can be the selected running step.
    assert any(tree_link(edge, selected=True) + b"\x1b[1;36m[+] " in tree
               for edge in ("   ├─ ", "   └─ "))
    tty.send(b"v")
    tty.expect("Graph", "[v] Tree", "▶", "[←/→] pan")
    assert b"\x1b[1;7;36m" not in tty.output
    bg = b"\x1b[48;5;236m"
    assert bg + b"\x1b[32m" + "╭".encode() in tty.output
    # The running title is cyan, while both vertical rails retain the step color.
    rail = b"\x1b[32m" + "│".encode() + b"\x1b[0m"
    reset = b"\x1b[0m"
    assert re.search(re.escape(bg + rail + reset + bg + b"\x1b[1;36m" + "▶".encode())
                     + rb"[^\x1b]*(left|right)[^\x1b]*" + re.escape(reset + reset + bg + rail), tty.output)
    Path("release-tools").touch()
    tty.output = tree + tty.output
    tty.expect("Completed", "Graph", "stats", "tokens")
    # The running stats heading sits above both agents on rows 38–39.
    assert re.search(rb"\x1b\[37;1H(?:(?!\x1b\[K).)*?stats", tree)
    completed = tty.output.split(b"Completed")[-1]
    assert b"Graph" in completed and b"Activity" in completed
    assert re.search(rb"\x1b\[37;1H [^ ]*stats", completed)
    assert [t for t in titles(tty) if t] == ["dfl - parallel", "dfl - parallel [completed]"]
    assert re.search(rb"\x1b\[36;1H[^\r\n]*?Workflow completed", completed)
    assert b"\x1b[1;32m" + "●".encode() in completed
    assert b"Press [2] to view result" in completed
    assert b"extra detail" not in tty.output and b"x" * 160 not in tty.output
    tty.send(b"\t")
    tty.expect("Result", "done", "artifacts", "▶ [2] Result", "[↑/↓] scroll")
    result = tty.output
    assert b"Workflow completed" in result and b"Press [2]" not in result
    assert "●".encode() not in result
    assert b"ERROR[E01]" not in result and b"failed" not in result and b"errors" not in result
    tty.send(b"\t")
    tty.expect("▶ [3] Changes", "All changes")
    tty.send(b"\t")
    tty.expect("▶ [4] Artifacts")
    tty.send(b"\t")
    tty.expect("▶ [1] Workflow", "[←/→] pan")
    tty.send(b"v")
    tty.expect("[Space] fold", "left", "right")
    assert any(tree_link(edge, selected=True) + "\x1b[32m[+] ✓ ".encode() in tty.output
               for edge in ("   ├─ ", "   └─ "))
    tty.send(b"\r")
    tty.expect("Details", "[l] expand", "compile", "ERROR[E01]", "3 more lines")
    assert b"extra detail" not in tty.output
    assert b"\x1b[1mbash\x1b[0m" in tty.output
    tty.send(b"l")
    tty.expect("[l] collapse", "ERROR[E01]", "location:", "extra detail", "last detail")
    assert b"\x1b[31mextra detail\x1b[0m" in tty.output
    tty.send(b"\x1b")
    tty.expect("Tree")
    tty.close_result()
    tail = tty.output.rsplit(b"\x1b[?1049l", 1)[1]
    assert b"parallel.dfl" in tail and b"completed" in tail
    assert re.search(rb"Agent +Calls +Time", tail) and b"Cost" not in tail
    assert all(re.search(name + rb" +" + calls + rb" +", tail)
               for name, calls in [(b"left", b"1"), (b"right", b"1"), (b"Total", b"2")]), tail
assert any(b"extra detail" in p.read_bytes() for p in Path(".dfl/runs").glob("*/logs/*-agent.jsonl"))
parallel_run, = set(Path(".dfl/runs").iterdir()) - prior
with Session("resume", parallel_run.name, colors=True) as tty:
    tty.expect("Read only", "Recorded steps", "[q] exit")
    assert tree_link("├─ ", selected=True) + "\x1b[32m✓ ".encode() in tty.output
    assert tree_link("└─ ") + "\x1b[32m✓ ".encode() in tty.output
    tty.send(b"\r")
    tty.expect("Details", "[l] expand", "bash", "compile", "3 more lines")
    assert b"extra detail" not in tty.output
    tty.send("д".encode())
    tty.expect("[l] collapse", "compile", "ERROR[E01]", "extra detail", "last detail")
    tty.send(b"l")
    tty.expect("[l] expand", "compile", "3 more lines")
    assert b"extra detail" not in tty.output
    tty.exit()
with Session(*args, "--verbose") as tty:
    tty.expect("done", "building", "extra detail", "last detail")
    assert b"3 more lines" not in tty.output
    assert b"\x1b[?1049h" not in tty.output and b"[r] rerun" not in tty.output
    tty.finish()

# The same agent corrects one document and exhausts the other call's budget.
# Freeze execution after both calls so we can inspect Result before and after completion.
retry_stub = Path("retry-agent")
retry_stub.write_text(os.environ["DFL_TEST_NATIVE"])
retry_stub.chmod(0o700)
for adapter in ("pi", "codex"):
    Path("corrections.dfl").write_text(f'''(dfl 1)
(spec review :format markdown :title "Decision" :sections ((section "Verdict" :enum ("PASS" "FAIL"))))
(agent writer)
(parallel
  (run accepted writer "Draft" :writes ((file "{adapter}-draft" :spec review)) :retries 2)
  (run rejected writer "Draft" :writes ((file "{adapter}-reject" :spec review)) :retries 1
    :on-fail (log "budget exhausted")))
(shell "touch {adapter}-ready; until test -f {adapter}-release; do sleep 0.05; done" :timeout "20s")
''')
    with Session("run", "corrections.dfl", "--config", "init.dfl", "--adapter", adapter,
                 f"--{adapter}-command", "./retry-agent") as tty:
        tty.wait(Path(f"{adapter}-ready").exists, "both correction loops to finish")
        tty.send(b"2")
        tty.expect("▶ [2] Result", "Partial", "budget exhausted", "answer3", "[↑/↓] scroll")
        partial, tty.output = tty.output, b""
        Path(f"{adapter}-release").touch()
        tty.expect("▶ [2] Result", "Completed", "budget exhausted", "answer3", "[r] rerun")
        assert len(Path(f"{adapter}-reject.ids").read_text().splitlines()) == 2
        for report in (partial, tty.output):
            assert re.findall(rb"result step \d+ writer (\w+)", report) == [b"accepted"]
            assert b"answer1" not in report and b"answer2" not in report
        tty.close_result()

# Even an invalid adapter stream must show stderr once, with a usable path.
stub.write_text("#!/bin/sh\nprintf '%s\\n' one two three four five six seven >&2\nexit 1\n")
with Session("run", "outer.dfl", "--config", "init.dfl", "--pi-command", "./fake-pi") as tty:
    tty.expect("Failed", "Tree")
    tty.send(b"\t")
    tty.expect("dfl resume", "2 more lines", "001-agent.stderr.log")
    assert tty.output.count(b"stderr  step 1  nested  ") == 5
    assert b"nested  two" not in tty.output
    assert str(Path.cwd()).encode() + b"/.dfl/runs/" in tty.output
    tty.close_result(1)

Path("failure.dfl").write_text('(dfl 1)\n(fail "intro\nFatal: problem\nA1\nA2\nA3\nA4\nA5\nA6")\n')
with Session("run", "failure.dfl", "--config", "init.dfl") as tty:
    tty.expect("Failed", "Tree")
    tty.send(b"\t")
    tty.expect("Reason", "intro", "Fatal: problem", "A6")
    tty.close_result(1)
    summary = tty.output.split(b"\x1b[?1049l")[-1]
    assert b"Reason      intro" in summary and b"A6" in summary
    assert b"runtime:" not in summary and b"error:" not in summary
    assert summary.count(b"Fatal: problem") == 1
    failure_id = re.search(rb"dfl resume ([0-9-]+)", tty.output)[1].decode()
with Session("resume", failure_id, "--verbose") as tty:
    tty.expect("Fatal: problem", "intro", "A6")
    tty.finish(1)
    assert tty.output.count(b"Fatal: problem") == 1
    assert b"runtime:" not in tty.output and b"error:" not in tty.output

# The oldest session is reachable only through its locator. No workflow,
# configuration, or writable journal should be needed to inspect it.
source.unlink()
Path("init.dfl").unlink()
before = snapshot()
with Session("resume", run.name) as tty:
    tty.expect("Read only", "▶ [1] Workflow", "Recorded steps", "Activity", "[q] exit")
    assert b"Ctrl+C" not in tty.output
    assert titles(tty)[-1] == "dfl - history"
    tty.send(b"2")
    tty.expect("Read only", "archived-result", "question: findme by input",
               "topic: another term", "same as output", "┌", "┘")
    assert tty.output.count(b"archived-result") == 1
    assert "● Result".encode() not in tty.output and b"Press [2]" not in tty.output
    assert b"**archived-result**" not in tty.output
    assert b"  ok  " not in tty.output and b"activity" not in tty.output.lower()
    assert b"failed" not in tty.output
    for cols, expected in [(24, "Value: 42"), (160, "┘")]:
        tty.output = b""
        fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 80, cols, 0, 0))
        tty.expect(expected)
    tty.send(b"r\x12\r")
    tty.expect("Read only", "Details", "[Esc] back")
    tty.send(b"\x1b")
    tty.expect("Result", "▶ [2] Result", "[↑/↓] scroll")
    tty.send(b"r\t")
    tty.expect("▶ [3] Changes", "All changes")
    tty.send(b"\t")
    tty.expect("▶ [4] Artifacts")
    tty.send(b"\t")
    tty.expect("[v] Graph", "▶ [1] Workflow", "Recorded steps", "[Space] fold")
    assert b"rerun" not in tty.output.lower()
    tty.send(b"v")
    tty.expect("[v] Tree", "╭", "[←/→] pan")
    tty.send(b"\r")
    tty.expect("Details", "[Esc] back")
    tty.send(b"\x1b")
    tty.expect("[v] Tree", "▶ [1] Workflow", "[←/→] pan")
    tty.send(b"\t")
    tty.expect("Result", "archived-result", "▶ [2] Result", "[↑/↓] scroll")
    tty.exit()
assert snapshot() == before
with Session("resume") as tty:
    tty.expect("Resume sessions", "failure.dfl")
    tty.send(b"/another term\r")
    tty.expect("Read only", "▶ [1] Workflow", "Recorded steps", "Activity", "[q] exit")
    assert b"Ctrl+C" not in tty.output
    assert titles(tty)[-1] == "dfl - history"
    tty.send(b"\r")
    tty.expect("Details", "[l] expand", "[Esc] back")
    tty.send(b"2")
    tty.expect("Read only", "▶ [2] Result", "archived-result")
    tty.exit(b"q")
    assert titles(tty)[-1] == ""
assert snapshot() == before

# The harness supplies a disposable cwd. Keep publication away from the earlier
# session fixtures, and use neither the developer's Git config nor their index.
Path("changes").mkdir()
os.chdir("changes")


def git(*args):
    subprocess.run(["git", *args], check=True, env=dict(PATH="/usr/bin:/bin", HOME=os.getcwd()))


def expect_change_row(tty, label, totals):
    # Match the left pane only, not the summary, another row or the patch.
    pattern = re.escape(label.encode()) + rb" +" + re.escape(totals.encode()) + " +│".encode()
    tty.wait(lambda: re.search(pattern, tty.output), (label, totals))


alpha, beta = Path("alpha.txt"), Path("beta.txt")
alpha.write_text("original\n")
Path("init.dfl").write_text("(dfl 1)\n")
Path("edit.dfl").write_text(r'''(dfl 1)
(shell prepare "echo intermediate > alpha.txt; until test -f \"$DFL_TMP_DIR/release\"; do (( SECONDS < 30 )) || exit 1; sleep 0.05; done")
(shell finish "echo published > alpha.txt; echo companion > beta.txt")
''')
git("init", "-q")
git("add", "alpha.txt", "init.dfl", "edit.dfl")
git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "initial")
index = Path(".git/index").read_bytes()
runs = Path(".dfl/runs")
down, left = b"\x1b[B", b"\x1b[D"
with Session("run", "edit.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("[Ctrl+C] interrupt")
    tty.send(b"3")
    tty.expect("▶ [3] Changes", "All changes", "Files", "Diff", "+intermediate")
    assert b"checkpoints" not in tty.output.lower()
    parent, = runs.iterdir()
    tty.send(b"p1")  # Running edits are never publishable from the dashboard.
    tty.expect("▶ [1] Workflow")
    assert b"Apply changes?" not in tty.output
    tty.send(b"3")
    tty.expect("▶ [3] Changes", "+intermediate")
    (parent / "tmp/release").touch()
    tty.expect("Completed", "Private", "+published", "beta.txt")
    tty.expect("[d] Discard", "All changes  ·  2 files  +2 -1")
    expect_change_row(tty, "M alpha.txt", "+1 -1")
    expect_change_row(tty, "A beta.txt", "+1 -0")
    assert alpha.read_text() == "original\n" and not beta.exists()

    # File navigation starts immediately, without a comparison selector.
    tty.send(down)
    tty.expect("+companion")
    tty.send(b"\r")
    tty.expect("[Esc] back", "+companion")
    tty.send(b"p" + left)
    tty.expect("+published")
    assert b"Apply changes?" not in tty.output
    tty.send(b"\x1b")
    tty.expect("Files", "beta.txt")
    tty.send(down)
    tty.expect("+companion")

    # Cancel from the file list, then publish the whole run, not just beta.
    tty.send(b"p")
    tty.expect("Apply changes?", "[Enter] Apply", "[Esc] cancel")
    tty.output = b""
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 24, 0, 0))
    tty.expect("[Enter] Apply", "[Esc]")
    fcntl.ioctl(tty.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
    tty.expect("[Esc] cancel")
    tty.send(b"\x1b")
    tty.expect("Private", "Files")
    assert alpha.read_text() == "original\n" and not beta.exists()
    tty.send(b"discard\r")  # The trailing pasted newline must not confirm discard.
    tty.expect("Discard run data?")
    tty.send(b"\x1b")
    tty.expect("Private", "Files")
    assert (parent / "workspace").is_dir()
    # An unsafe destination still refuses the entire publication.
    alpha.unlink()
    alpha.mkdir()
    tty.send(b"p")
    tty.expect("Apply changes?")
    tty.send(b"\r")
    tty.expect("Apply failed", "conflict", "[Esc] back")
    assert alpha.is_dir() and not beta.exists()
    alpha.rmdir()
    alpha.write_text("original\n")
    tty.send(b"\x1b")
    tty.expect("Private", "Files")
    tty.send("з".encode())  # Russian P
    tty.expect("Apply changes?")
    assert alpha.read_text() == "original\n" and not beta.exists()
    tty.send(b"\r")
    tty.expect("Applied", "[d] Discard", "+companion")
    assert b"[p]" not in tty.output and b"[u]" not in tty.output
    tty.send(b"pufx1")
    tty.expect("▶ [1] Workflow")
    assert b"changes?" not in tty.output and b"Discard run data?" not in tty.output
    assert alpha.read_text() == "published\n" and beta.read_text() == "companion\n"
    assert (parent / "workspace").is_dir()
    assert Path(".git/index").read_bytes() == index
    tty.send(b"q")
    tty.finish()

# A later step can undo an edit. Changes must follow the net run diff.
Path("undo.dfl").write_text(r'''(dfl 1)
(shell add "printf 'one\\ntwo\\nthree\\n' > transient.txt")
(shell undo "until test -f \"$DFL_TMP_DIR/undo\"; do (( SECONDS < 30 )) || exit 1; sleep 0.05; done; rm transient.txt")
(shell idle "until test -f \"$DFL_TMP_DIR/done\"; do (( SECONDS < 30 )) || exit 1; sleep 0.05; done")
''')
prior = set(runs.iterdir())
with Session("run", "undo.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("[Ctrl+C] interrupt")
    tty.send(b"3")
    tty.expect("All changes", "1 file  +3 -0")
    expect_change_row(tty, "A transient.txt", "+3 -0")
    run, = set(runs.iterdir()) - prior
    tty.output = b""
    (run / "tmp/undo").touch()
    tty.expect("All changes  ·  No changes")
    (run / "tmp/done").touch()
    tty.expect("Completed")
    # Force a fresh frame: earlier output cannot satisfy the final assertions.
    tty.send(b"1")
    tty.expect("▶ [1] Workflow")
    tty.send(b"3")
    tty.expect("▶ [3] Changes", "All changes  ·  No changes")
    assert b"A transient.txt" not in tty.output
    tty.send(b"q")
    tty.finish()

# Graph shows run totals only, even when the selected step was skipped.
Path("loop-changes.dfl").write_text(r'''(dfl 1)
(until (exists? (artifact "done")) :max 5
  (if (not (exists? (artifact "seen")))
      (shell once "touch \"$DFL_ARTIFACTS_DIR/seen\"")
      (shell twice "touch \"$DFL_ARTIFACTS_DIR/done\"")))
''')
with Session("run", "loop-changes.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("Completed", "Private", "2/5")
    tty.send(b"\x1b[A" * 4 + down * 2 + b"\r")
    tty.expect("Details", "shell once", "Not visited")
    tty.send(b"\x1b")
    tty.expect("[v] Graph", "Not visited")
    tty.send(b"v")
    tty.expect("[v] Tree", "○ shell once", "Not visited", "Changes: No changes")
    assert b"latest #" not in tty.output and b"selected #" not in tty.output
    tty.send(b"q")
    tty.finish()

# Partial publication disables Retry, including its key binding.
Path("partial.dfl").write_text('''(dfl 1)
(shell "echo once >> partial.txt")
(shell "echo attempt >> partial.txt; exit 1")
''')
with Session("run", "partial.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("Failed", "[r] retry", "Private")
    tty.send(b"r")
    tty.expect("Failed", "[r] retry", "restored")
    tty.send(b"p")
    tty.expect("partial edits")
    tty.send(b"\r")
    tty.expect("Applied", "[Ctrl+R] rerun")
    assert b"[r] retry" not in tty.output
    tty.send(b"r2")
    tty.expect("Result", "[Ctrl+R] rerun")
    assert b"dfl resume" not in tty.output
    tty.send(b"q")
    tty.finish(1)
assert Path("partial.txt").read_text() == "once\nattempt\nattempt\n"

# A completed parent remains inspectable, but no action opens a dialog here.
before = snapshot()
with Session("resume", parent.name) as tty:
    tty.expect("Read only")
    tty.send(b"3")
    tty.expect("All changes", "Files", "+published")
    tty.send(down)
    tty.expect("+companion")
    tty.send(b"pduxf1")
    tty.expect("▶ [1] Workflow")
    assert b"changes?" not in tty.output and b"Discard run data?" not in tty.output
    tty.send(b"q")
    tty.finish()
after = snapshot()
assert after == before, [str(p) for p in set(before) | set(after) if before.get(p) != after.get(p)][:10]

with Session("run", "edit.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("[Ctrl+C] interrupt")
    tty.send(b"3")
    tty.expect("+intermediate")
    tty.send(b"\x03")
    tty.expect("Interrupted", "[r] resume")
    tty.send("в".encode())  # Russian D
    tty.expect("Discard run data?")
    tty.send(b"\r")
    tty.expect("Discarded", "[Ctrl+R] rerun")
    assert b"[r] resume" not in tty.output
    tty.send(b"2")
    tty.expect("Result", "Interrupted")
    assert b"dfl resume" not in tty.output
    tty.send(b"q")
    tty.finish(130)
    assert b"dfl resume" not in tty.output

# Gate approval continues execution. Only P in a stopped dashboard can publish.
before_review = alpha.read_bytes()
Path("gated.dfl").write_text('''(dfl 1)
(shell "echo proposal > alpha.txt")
(gate approval "Review the change." :reads ("alpha.txt"))
(shell "echo accepted > alpha.txt")
''')
prior = set(runs.iterdir())
with Session("run", "gated.dfl", "--config", "init.dfl", "--auto-apply") as tty:
    tty.expect("[a] Approve step", "[3] Changes", "Auto-apply on", "after workflow success")
    tty.send(b"q")
    tty.finish(3)
gated, = set(runs.iterdir()) - prior
with Session("resume", gated.name, "--no-auto-apply") as tty:
    tty.expect("Manual publication", "[a] Approve step")
    tty.send(b"q")
    tty.finish(3)
with Session("resume", gated.name) as tty:
    tty.expect("Manual publication", "[a] Approve step")
    with Session("resume", gated.name, "--auto-apply", "--output", "jsonl") as other:
        other.finish(3)
    tty.send(b"A")
    tty.expect("publication policy changed")
    tty.finish(1)
    assert alpha.read_bytes() == before_review
with Session("resume", gated.name, "--no-auto-apply") as tty:
    tty.expect("Manual publication", "[a] Approve step")
    tty.send(b"3")
    tty.expect("[3] Changes", "Read only", "+proposal", "alpha.txt")
    assert b"Apply to workspace" not in tty.output
    tty.send(b"paduxf3")
    tty.expect("[a] Approve step", "Review the change.")
    assert b"Apply changes?" not in tty.output and b"Discard run data?" not in tty.output
    tty.send(b"A")
    tty.expect("Completed", "[p] Apply to workspace", "Auto-apply off")
    assert (gated / "workspace/alpha.txt").read_text() == "accepted\n"
    assert alpha.read_bytes() == before_review
    tty.send(b"a2")
    tty.expect("[2] Result")
    assert b"Apply changes?" not in tty.output
    tty.send(b"q")
    tty.expect("Unapplied changes")
    tty.send(b"q")
    tty.finish()

# A stopped run must offer publication without a prior visit to Changes.
Path("quick.dfl").write_text('(dfl 1)\n(shell "echo private > quick.txt")\n')
quick = ("run", "quick.dfl", "--config", "init.dfl", "--isolate")
original = Path("quick.txt")
hint = "[p] Apply to workspace"
warning = "Unapplied changes"
previous = set(runs.iterdir())
with Session(*quick) as tty:
    tty.expect("Completed", "▶ [1] Workflow", hint)
    pending, = set(runs.iterdir()) - previous
    private = pending / "workspace/quick.txt"
    tty.send(b"q")
    tty.expect(warning, "[3] Review", "[q] Exit without applying", "[Esc] Back")
    tty.send(b"\x1b")
    tty.expect("▶ [1] Workflow", hint)
    tty.send(b"2")
    tty.expect("▶ [2] Result", "Workflow completed")
    tty.send(b"p")  # The unchanged hint row is not redrawn on tab switches.
    tty.expect("Apply changes?", "[Enter] Apply", "[Esc] cancel")
    tty.send(b"\x1b")
    tty.expect("▶ [2] Result", hint)
    tty.send(b"\x03")
    tty.expect(warning)
    tty.send(b"3")
    tty.expect("▶ [3] Changes", "All changes", "+private")
    tty.send(b"\r")
    tty.expect("[Esc] back", "+private")
    tty.send(b"q")
    tty.expect(warning)
    tty.send(b"q")
    tty.finish()
assert not original.exists() and private.read_text() == "private\n"
assert statuses(pending)[-1] == "done"

previous = set(runs.iterdir())
with Session(*quick) as tty:
    tty.expect("Completed", "▶ [1] Workflow", hint)
    empty, = set(runs.iterdir()) - previous
    tty.send(b"3")
    tty.expect("▶ [3] Changes", "+private")
    tty.send(b"1")
    tty.expect("▶ [1] Workflow", hint)
    # Undo the only edit after review. Exit must not use the cached diff.
    (empty / "workspace/quick.txt").unlink()
    tty.send(b"q")
    tty.finish()
    assert warning.encode() not in tty.output

with Session(*quick) as tty:
    tty.expect("Completed", "▶ [1] Workflow", hint)
    tty.send(b"q")
    tty.expect(warning)
    tty.send("З".encode())
    tty.expect("Apply changes?", "[Enter] Apply", "[Esc] cancel")
    assert not original.exists()
    tty.send(b"\r")
    tty.expect("Applied")
    assert original.read_text() == "private\n"
    tty.send(b"q")
    tty.finish()
    assert warning.encode() not in tty.output
assert Path(".git/index").read_bytes() == index

# A GUI can remain running after a comparison window closes. Reopening
# another file and exiting DFL must not depend on either viewer exiting.
viewer_tmp = Path(".dfl/viewer-test")
viewer_tmp.mkdir()
Path("viewer.dfl").write_text('(dfl 1)\n(shell "echo one > first.txt; echo two > second.txt")\n')
Path("viewer-init.dfl").write_text('(dfl 1)\n(set :diff-command ("sh" "viewer.sh" "{{before}}" "{{after}}"))\n')
Path("viewer.sh").write_text('''set -eu
[ -f "$1" ] && [ ! -s "$1" ] && [ -f "$2" ] || exit 1
printf '%s' "$2" > "$TMPDIR/${2##*/}.path"
for i in $(seq 1 200); do test -e "$TMPDIR/release" && break; sleep 0.1; done
''')
try:
    with Session("run", "viewer.dfl", "--config", "viewer-init.dfl", tmpdir=viewer_tmp) as tty:
        tty.expect("Completed")
        tty.send(b"3")
        tty.expect("[o] Open external", "first.txt", "second.txt")
        tty.send(b"o")
        first = viewer_tmp / "first.txt.path"
        tty.wait(lambda: first.exists() and first.stat().st_size, "first viewer")
        tty.send(down + b"\r")
        tty.expect("[Esc] back", "+two")
        tty.send("Щ".encode())
        second = viewer_tmp / "second.txt.path"
        tty.wait(lambda: second.exists() and second.stat().st_size, "second viewer")
        tty.send(b"q")
        tty.finish()
        assert Path(first.read_text()).read_text() == "one\n"
        assert Path(second.read_text()).read_text() == "two\n"
finally:
    (viewer_tmp / "release").touch()

Path("conflict.dfl").write_text('(dfl 1)\n(shell "echo agent > collision.txt")\n')
with Session("run", "conflict.dfl", "--config", "init.dfl", "--isolate") as tty:
    tty.expect("Completed", "Private")
    Path("collision.txt").write_text("mine\n")
    tty.send(b"3p")
    tty.expect("Apply changes?")
    tty.send(b"\r")
    tty.expect("Published with Git conflicts", "git status", "[Esc] back")
    assert "<<<<<<<" in Path("collision.txt").read_text()
    tty.send(b"\x1b")
    tty.expect("Conflicted", "Files")
    tty.send(b"q")
    tty.finish()
