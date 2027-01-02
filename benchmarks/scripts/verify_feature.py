"""Grade checkout in disposable subprocesses. This is not an OS sandbox."""

from pathlib import Path
import re
import subprocess
import sys
import tempfile


FIXTURE = Path(__file__).resolve().parents[1] / 'fixtures' / 'feature'
NEW_TEST = Path('tests/test_new.py')


def _inventory(root):
    """Walk real directories only, excluding runtime state from the copy."""
    if root.is_symlink() or not root.is_dir():
        raise ValueError('Expected a real workspace directory')
    paths = {}
    pending = [root]
    while pending:
        for path in pending.pop().iterdir():
            rel = path.relative_to(root)
            if path.is_symlink():
                raise ValueError(f'Unexpected symlink: {rel}')
            if path.is_dir():
                if path.name == '__pycache__' or rel == Path('.dfl'):
                    continue
                paths[rel] = 'directory'
                pending.append(path)
            elif path.is_file():
                paths[rel] = 'file'
            else:
                raise ValueError(f'Expected a regular file: {rel}')
    return paths


def _snapshot(workspace):
    expected = _inventory(FIXTURE)
    expected[NEW_TEST] = 'file'
    actual = _inventory(workspace)
    for rel, kind in expected.items():
        if actual.get(rel) != kind:
            raise ValueError(f'Expected {kind}: {rel}')
    files = {}
    for rel, kind in actual.items():
        editable = rel.parent == Path('orders') and rel.suffix == '.py'
        if rel not in expected and not (editable and kind == 'file'):
            raise ValueError(f'Unexpected path: {rel}')
        if kind == 'file':
            files[rel] = (workspace / rel).read_bytes()
            if not editable and rel != NEW_TEST and files[rel] != (FIXTURE / rel).read_bytes():
                raise ValueError(f'Modified protected file: {rel}')
    return files


# Count actual successes, not skipped tests, expected failures or empty suites.
_NEW_TESTS = """
import sys, unittest
sys.path.insert(0, '.')

class Result(unittest.TestResult):
    passed = 0

    def addSuccess(self, test):
        super().addSuccess(test)
        self.passed += 1

suite = unittest.defaultTestLoader.discover('tests', pattern='test_new.py')
result = Result()
suite.run(result)
if result.wasSuccessful() and result.passed:
    print('passed')
"""

_HIDDEN = """
from copy import deepcopy
from datetime import date
import sys
sys.path.insert(0, '.')
from orders import checkout

today = date(2032, 2, 29)
future = date(2032, 3, 1)
catalog = {
    'Save17': dict(kind='percent', value=17, min_cents=105, expires=today, limit=2),
    'flat': dict(kind='fixed', value=213, min_cents=0, expires=future, limit=4),
    'free': dict(kind='percent', value=100, min_cents=0, expires=future, limit=1),
    'tiny': dict(kind='percent', value=3, min_cents=0, expires=future, limit=1),
    'old': dict(kind='fixed', value=2, min_cents=0, expires=date(2032, 2, 28), limit=1),
}
uses = {'flat': 1, 'other': 3}
kwargs = dict(today=today, catalog=catalog, uses=uses)


def check(amount, code, payable):
    before = deepcopy(catalog)
    counts = uses.copy()
    original = deepcopy(code)
    try:
        result = checkout(amount, code, **kwargs)
    except ValueError:
        assert payable is None
    else:
        assert type(result) is int and result == payable
        if code is not None:
            counts[code] = counts.get(code, 0) + 1
    assert catalog == before and uses == counts and code == original
    assert all(type(count) is int for count in uses.values())


before = deepcopy(kwargs)
assert checkout(subtotal_cents=123, **kwargs) == 123 and kwargs == before
check(0, None, 0)
for invalid in ('unknown', 'save17', ' Save17 ', '', 'old', 0, False, ['flat', 'Save17']):
    check(500, invalid, None)
for invalid in (-1, True, 1.5, '500'):
    check(invalid, 'flat', None)
check(1, 'tiny', 1)
check(104, 'Save17', None)
check(105, 'Save17', 88)  # inclusive minimum and expiry; floor the discount
large = 10**18 + 37
check(large, 'Save17', large - large * 17 // 100)
check(500, 'Save17', None)
check(500, 'flat', 287)
check(11, 'flat', 0)
check(0, 'flat', 0)
check(500, 'flat', None)
check(99, 'free', 0)
uses['free'] = 2
check(99, 'free', None)
print('passed')
"""


def _run(files, *args):
    # Each suite starts from the same bytes, regardless of earlier test side effects.
    with tempfile.TemporaryDirectory() as tmp:
        for rel, data in files.items():
            target = Path(tmp) / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        return subprocess.run(
            [sys.executable, '-E', '-S', '-B', *args], cwd=tmp, timeout=10,
            stdin=subprocess.DEVNULL, capture_output=True,
        )


def verify(workspace: Path) -> list[str]:
    """Return integrity and test failures, or an empty list for a passing feature."""
    try:
        files = _snapshot(workspace)
        errors = []
        visible = _run(files, '-m', 'unittest', 'discover', '-s', 'tests')
        if visible.returncode or not re.search(rb'^Ran [1-9]\d* tests? in ', visible.stderr, re.M):
            errors.append('Visible unittest suite failed')
        for probe, failure in [
            (_NEW_TESTS, 'tests/test_new.py must run at least one passing unittest'),
            (_HIDDEN, 'Hidden checkout cases failed'),
        ]:
            result = _run(files, '-I', '-c', probe)
            if result.returncode or result.stdout.splitlines()[-1:] != [b'passed']:
                errors.append(failure)
        return errors
    except subprocess.TimeoutExpired:
        return ['Test process timed out']
    except (OSError, ValueError) as exc:
        return [str(exc)]
