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
    def __init__(self, *args, term="xterm", colors=False):
        self.args = args
        self.output = b""
        self.pid, self.fd = pty.fork()
        if not self.pid:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
            env = dict(PATH="/usr/bin:/bin", HOME=os.getcwd(), TERM=term, NO_COLOR="1")
            if colors:
                del env["NO_COLOR"]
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
            return all(word.lower().encode() in text for word in words)

        self.wait(visible, words)

    def send(self, keys):
        self.output = b""
        os.write(self.fd, keys)

    def exit(self, key=b"\x03", code=0):
        if code == 0:
            assert b"Enter exit" not in self.output
            self.send(b"\r")  # Enter must leave completed results open.
        # An automatic exit must not pass just because the prompt was printed.
        time.sleep(0.15)
        self.assert_running()
        self.send(key)
        self.finish(code)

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
(bash "echo once >> trace")
(bash "echo attempt >> trace; if mkdir first; then sleep 30; fi")
(bash analyst "printf '%s' '| Name | Value |
|---|---|
| **archived-result** | 42 |'")
(return (output "analyst"))
''')
with Session("run", source.name, "--config", "init.dfl", "--param", "question=findme by input",
             "--param", "topic=another term") as tty:
    tty.wait((work / "first").exists, "active Bash step")
    tty.wait(lambda: titles(tty) == ["dfl - history"], "running title")
    tty.send(b"\x1b")
    tty.expect("Paused", "Enter")
    assert titles(tty)[-1] == "dfl - history [paused]"
    run, = (work / ".dfl/runs").iterdir()
    assert statuses(run)[-1] == "interrupted"
    tty.send(b"\r")
    tty.wait(lambda: "dfl - history" in titles(tty), "resumed title")
    tty.finish()
    assert titles(tty)[-1] == ""
assert statuses(run)[-1] == "done"
assert (work / "trace").read_text().splitlines() == ["once", "attempt", "attempt"]

Path("retry.dfl").write_text('''(dfl 1 :params ((task :default "Review API")))
(bash "echo once >> trace")
(bash "echo attempt >> trace; if mkdir first; then exit 7; fi")
''')
with Session("run", "retry.dfl", "--config", "init.dfl") as tty:
    tty.expect("failed", "dfl resume")
    tty.finish(1)
    assert "dfl - retry" in titles(tty)
    assert b"Enter retry" not in tty.output
    assert titles(tty)[-1] == ""
failed, = (p for p in Path(".dfl/runs").iterdir() if p.is_dir())
assert statuses(failed)[-1] == "failed"
with Session("resume", failed.name) as tty:
    tty.finish()
    assert "dfl - retry" in titles(tty)
assert statuses(failed)[-1] == "done"
assert Path("trace").read_text().splitlines() == ["once", "attempt", "attempt"]

Path("cancel.dfl").write_text('(dfl 1)\n(bash "touch started; sleep 30")\n')
for stop in ("running", "paused", "signal"):
    previous = set(Path(".dfl/runs").iterdir())
    with Session("run", "cancel.dfl", "--config", "init.dfl") as tty:
        started = Path("started")
        tty.wait(started.exists, "active Bash step")
        started.unlink()
        if stop == "signal":
            for _ in range(2):
                tty.send(b"ordinary input\x1b")
                tty.expect("Paused", "Enter")
                tty.send(b"\r")
                tty.wait(started.exists, "resumed Bash step")
                started.unlink()
            tty.send(b"ordinary input")
            os.killpg(tty.pid, signal.SIGTERM)
            tty.finish(130)
        else:
            if stop == "paused":
                tty.send(b"\x1b")
                tty.expect("Paused", "Enter")
            tty.exit(b"\x03", 130)
    cancelled, = set(Path(".dfl/runs").iterdir()) - previous
    assert statuses(cancelled)[-1] == "interrupted"

# A completed selection cannot become permission to restart unfinished work.
with Session("resume") as tty:
    tty.expect("Resume", "history.dfl")
    assert titles(tty)[-1] == "DFL · Resume"
    tty.send(b"/findme")
    tty.expect("Search: findme", "done", run.name)
    journal = run / "journal.jsonl"
    original = journal.read_bytes()
    meta = original.splitlines()[0]
    journal.write_bytes(meta + b'\n{"type":"status","status":"interrupted"}\n')
    before = snapshot()
    tty.send(b"\r")
    tty.expect("completed session changed")
    tty.finish(1)
    assert snapshot() == before
    journal.write_bytes(original)

# A nested run in the adapter's background process group must finish without
# reading the foreground session's keys.
Path("inner.dfl").write_text('(dfl 1)\n(log "inner-result")\n')
Path("outer.dfl").write_text('(dfl 1)\n(agent nested)\n(run nested "test")\n')
command = f"{shlex.quote(sys.argv[1])} run inner.dfl --config init.dfl && touch returned"
with Session("run", "outer.dfl", "--config", "init.dfl", "--agent-command", command) as tty:
    tty.wait(Path("returned").exists, "nested run to exit without input")
    tty.finish()

with Session("run", "inner.dfl", "--config", "init.dfl", term="dumb") as tty:
    tty.expect("inner-result")
    tty.finish()
    assert b"Ctrl+C exit" not in tty.output
with Session("run", "inner.dfl", "--config", "init.dfl", "--output", "jsonl") as tty:
    tty.expect('"done"')
    tty.finish()
    assert [json.loads(line)["type"] for line in tty.output.splitlines()][-1] == "done"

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
Path("events").write_text("".join(json.dumps(event) + "\n" for event in events))
stub = Path("fake-pi")
stub.write_text("#!/bin/sh\nsleep 0.2\ncat events\n")
stub.chmod(0o700)
args = ("run", "parallel.dfl", "--config", "init.dfl", "--adapter", "pi", "--pi-command", "./fake-pi")
with Session(*args, colors=True) as tty:
    tty.expect("done", "ERROR[E01]", "location:", "5 lines", "3 more lines")
    assert [t for t in titles(tty) if t] == ["dfl - parallel"]
    assert b"extra detail" not in tty.output and b"x" * 160 not in tty.output
    assert re.search(rb"\x1b\[1;3[56]m\[step [12] (left|right)\]", tty.output)
    assert b"\x1b[1;36m1 " in tty.output and b"\x1b[1;35m2 " in tty.output
    tty.finish()
assert any(b"extra detail" in p.read_bytes() for p in Path(".dfl/runs").glob("*/logs/*-agent.jsonl"))
with Session(*args, "--verbose") as tty:
    tty.expect("done", "building", "extra detail", "last detail")
    assert b"3 more lines" not in tty.output
    tty.finish()

# Even an invalid adapter stream must show stderr once, with a usable path.
stub.write_text("#!/bin/sh\nprintf '%s\\n' one two three four five six seven >&2\nexit 1\n")
with Session("run", "outer.dfl", "--config", "init.dfl", "--pi-command", "./fake-pi") as tty:
    tty.expect("dfl resume", "2 more lines", "001-agent.stderr.log")
    assert tty.output.count(b"stderr  step 1  nested  ") == 5
    assert b"nested  two" not in tty.output
    assert str(Path.cwd()).encode() + b"/.dfl/runs/" in tty.output
    tty.finish(1)

Path("failure.dfl").write_text('(dfl 1)\n(fail "intro\nFatal: problem\nA1\nA2\nA3\nA4\nA5\nA6")\n')
with Session("run", "failure.dfl", "--config", "init.dfl") as tty:
    tty.expect("Fatal: problem", "A4", "3 more lines")
    tty.finish(1)
    assert b"A5" not in tty.output and b"intro" not in tty.output
    assert tty.output.count(b"Fatal: problem") == 1
    failure_id = re.search(rb"dfl resume ([0-9-]+)", tty.output)[1].decode()
with Session("resume", failure_id, "--verbose") as tty:
    tty.expect("Fatal: problem", "intro", "A6")
    tty.finish(1)

# The oldest session is reachable only through its locator. No workflow,
# configuration, or writable journal should be needed to inspect it.
source.unlink()
Path("init.dfl").unlink()
before = snapshot()
with Session("resume", run.name) as tty:
    tty.expect("Read only", "Ctrl+C exit", "archived-result", "question: findme by input",
               "topic: another term", "same as output", "┌", "┘")
    assert titles(tty)[-1] == "dfl - history"
    assert tty.output.count(b"archived-result") == 1
    assert b"**archived-result**" not in tty.output
    tty.exit()
assert snapshot() == before
with Session("resume") as tty:
    tty.expect("Resume sessions", "cancel.dfl")
    tty.send(b"/another term\r")
    tty.expect("Read only", "Ctrl+C exit", "archived-result")
    assert titles(tty)[-1] == "dfl - history"
    tty.exit()
    assert titles(tty)[-1] == ""
assert snapshot() == before
