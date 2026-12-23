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
    def __init__(self, *args, term="xterm"):
        self.args = args
        self.output = b""
        self.pid, self.fd = pty.fork()
        if not self.pid:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
            env = dict(PATH="/usr/bin:/bin", HOME=os.getcwd(), TERM=term, NO_COLOR="1")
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


def statuses(run):
    events = map(json.loads, (run / "journal.jsonl").read_text().splitlines())
    return [event["status"] for event in events if event["type"] == "status"]


def snapshot():
    return {p: (p.stat().st_mtime_ns, p.read_bytes()) for p in Path.cwd().rglob("*") if p.is_file()}


if len(sys.argv) != 2 or any(Path.cwd().iterdir()):
    sys.exit("Expected a dfl binary argument and an empty test directory")

Path("init.dfl").write_text("(dfl 1)\n")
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
    tty.send(b"\x1b")
    tty.expect("Paused", "Enter")
    run, = (work / ".dfl/runs").iterdir()
    assert statuses(run)[-1] == "interrupted"
    tty.send(b"\r")
    tty.expect("Completed", "Ctrl+C exit")
    tty.exit()
assert statuses(run)[-1] == "done"
assert (work / "trace").read_text().splitlines() == ["once", "attempt", "attempt"]

Path("retry.dfl").write_text('''(dfl 1)
(bash "echo once >> trace")
(bash "echo attempt >> trace; if mkdir first; then exit 7; fi")
''')
with Session("run", "retry.dfl", "--config", "init.dfl") as tty:
    tty.expect("Failed", "Enter")
    tty.send(b"\r")
    tty.expect("Completed", "Ctrl+C exit")
    tty.exit()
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
# reading the foreground session's keys or opening its own completion prompt.
Path("inner.dfl").write_text('(dfl 1)\n(log "inner-result")\n')
Path("outer.dfl").write_text('(dfl 1)\n(agent nested :prompt "test")\n(run nested)\n')
command = f"{shlex.quote(sys.argv[1])} run inner.dfl --config init.dfl && touch returned"
with Session("run", "outer.dfl", "--config", "init.dfl", "--agent-command", command) as tty:
    tty.wait(Path("returned").exists, "nested run to exit without input")
    tty.expect("Completed", "Ctrl+C exit")
    tty.exit()

with Session("run", "inner.dfl", "--config", "init.dfl", term="dumb") as tty:
    tty.expect("inner-result")
    tty.finish()
    assert b"Ctrl+C exit" not in tty.output
with Session("run", "inner.dfl", "--config", "init.dfl", "--output", "jsonl") as tty:
    tty.expect('"done"')
    tty.finish()
    assert [json.loads(line)["type"] for line in tty.output.splitlines()][-1] == "done"

# The oldest session is reachable only through its locator. No workflow,
# configuration, or writable journal should be needed to inspect it.
source.unlink()
Path("init.dfl").unlink()
before = snapshot()
with Session("resume", run.name) as tty:
    tty.expect("Read only", "Ctrl+C exit", "archived-result", "question: findme by input",
               "topic: another term", "same as output", "┌", "┘")
    assert tty.output.count(b"archived-result") == 1
    assert b"**archived-result**" not in tty.output
    tty.exit()
assert snapshot() == before
with Session("resume") as tty:
    tty.expect("Resume", "history.dfl", "findme by input", run.name, "cancel.dfl")
    tty.send(b"/another term\r")
    tty.expect("Read only", "Ctrl+C exit", "archived-result")
    tty.exit()
assert snapshot() == before
