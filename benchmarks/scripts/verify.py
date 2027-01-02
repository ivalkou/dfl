"""Grade a bugfix workspace. Child processes isolate imports, not OS access."""

import json
import pathlib
import subprocess
import sys
import tempfile


FIXTURE = pathlib.Path(__file__).resolve().parents[1] / "fixtures" / "bugfix"
EDITABLE = "availability.py"
VISIBLE_TEST = pathlib.Path("tests/test_availability.py")


def _integrity(workspace):
    errors = []
    tests = workspace / "tests"
    if workspace.is_symlink() or tests.is_symlink() or not tests.is_dir():
        return ["Expected a workspace with a real tests directory"]
    expected = {pathlib.Path(EDITABLE), pathlib.Path("README.md"), VISIBLE_TEST}
    for rel in sorted(expected):
        path = workspace / rel
        if path.is_symlink() or not path.is_file():
            errors.append(f"Expected a regular file: {rel}")
        elif rel.name != EDITABLE and path.read_bytes() != (FIXTURE / rel).read_bytes():
            errors.append(f"Modified protected file: {rel}")

    for directory in (workspace, tests):
        for path in directory.iterdir():
            rel = path.relative_to(workspace)
            if rel in expected or rel.as_posix() in {"tests", ".git", ".dfl"}:
                continue
            if path.name == "__pycache__" and not path.is_symlink() and path.is_dir():
                continue
            errors.append(f"Unexpected path: {rel}")
    return errors


# Compare the child's complete output in the parent, including a result for each
# case, so an early successful exit cannot count as passing the hidden tests.
_HIDDEN = [
    ((100, 160, [(70, 120), (150, 200)], 20), [(120, 150)]),
    ((5, 65, [(0, 100)], 1), []),
    ((0, 100, [(50, 60), (5, 85), (10, 20)], 5), [(0, 5), (85, 100)]),
    ((10, 40, [], 30), [(10, 40)]),
    ((0, 75, [(15, 25), (40, 60)], 15), [(0, 15), (25, 40), (60, 75)]),
    ((20, 90, [(90, 110), (1, 20), (35, 50), (50, 70), (25, 40)], 6), [(70, 90)]),
    ((0, 10, [(3, 7)], 4), []),
]

_PROBE = """
import json, sys
sys.path.insert(0, '.')
from availability import free_slots
for start, end, intervals, minimum in json.load(sys.stdin):
    busy = list(map(tuple, intervals))
    before = busy.copy()
    result = free_slots(start, end, busy, minimum)
    if busy != before:
        raise ValueError('busy was modified')
    print(repr(result))
"""


def verify(workspace: pathlib.Path) -> list[str]:
    """Return integrity and test failures, or an empty list for a passing fix."""
    try:
        errors = _integrity(workspace)
        if errors:
            return errors
        # Never import from the workspace or use its bytecode caches.
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / EDITABLE).write_bytes((workspace / EDITABLE).read_bytes())
            (root / "tests").mkdir()
            (root / VISIBLE_TEST).write_bytes((FIXTURE / VISIBLE_TEST).read_bytes())
            python = [sys.executable, "-I", "-S", "-B", "-c"]
            visible = subprocess.run(
                python + [
                    "import sys, unittest; sys.path.insert(0, '.'); unittest.main(module=None)",
                    "discover", "-s", "tests",
                ],
                cwd=root, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=10,
            )
            if visible.returncode:
                errors.append("Visible unittest suite failed")
            hidden = subprocess.run(
                python + [_PROBE], cwd=root, capture_output=True, timeout=10,
                input=json.dumps([args for args, _ in _HIDDEN]).encode(),
            )
            results = hidden.stdout.splitlines()
            if hidden.returncode or len(results) != len(_HIDDEN):
                errors.append("Hidden tests did not complete successfully")
            else:
                for i, (_, expected) in enumerate(_HIDDEN):
                    if results[i] != repr(expected).encode():
                        errors.append(f"Hidden case {i + 1} failed")
        errors.extend(_integrity(workspace))
        return errors
    except subprocess.TimeoutExpired:
        return ["Test process timed out"]
    except OSError as exc:
        return [f"Verification failed: {exc}"]
