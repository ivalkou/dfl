"""Run with python3 -B .dfl/tests/scripts/test_snapshot.py. Only temporary fixtures are changed."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

LIB = Path(__file__).resolve().parents[2] / 'workflows/lib/scripts'
SCRIPT = LIB / 'task-snapshot.py'


class SnapshotTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.run_dir = self.root / '.dfl/runs/test'
        self.work = self.run_dir / 'workspace'
        self.artifacts = self.run_dir / 'artifacts'
        self.tmp = self.run_dir / 'tmp'
        for path in (self.work, self.artifacts, self.tmp, self.root / '.dfl/reports'):
            path.mkdir(parents=True)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
        self.env.update(DFL_RUN_DIR=str(self.run_dir), DFL_ARTIFACTS_DIR=str(self.artifacts),
                        GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
        self.command('git', 'init', '-q', cwd=self.root)
        self.command('git', 'init', '-q')
        self.original = self.root / 'file'
        self.original.write_text('original')
        self.file = self.work / 'file'
        self.file.write_text('old')
        self.rules = self.work / '.gitignore'
        self.rules.write_text('ignored\n')
        self.command('git', 'add', '.')
        self.file.write_text('approved edit')
        self.file.chmod(0o751)
        self.extra = self.work / 'dir/approved'
        self.extra.parent.mkdir()
        self.extra.write_bytes(b'\x00\xff')
        self.task = self.artifacts / 'current-task.md'
        self.task.write_text('task 2')
        self.before = self.artifacts / 'before.json'
        self.before.write_text(self.workspace())
        self.snapshot('save')

    def command(self, *args, cwd=None):
        return subprocess.check_output(args, cwd=cwd or self.work, env=self.env, text=True)

    def workspace(self):
        return self.command(sys.executable, '-B', '-c',
                            'import sys,json; sys.path.insert(0,sys.argv[1]); import fix; '
                            'print(json.dumps(fix.workspace(),sort_keys=True))', LIB)

    def snapshot(self, action, success=True, cwd=None):
        result = subprocess.run([sys.executable, '-B', SCRIPT, action], cwd=cwd or self.work,
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        self.assertEqual(self.original.read_text(), 'original')

    def test_restore_and_replay(self):
        self.snapshot('save')
        index = self.work / '.git/index'
        original_index = index.read_bytes()
        self.extra.unlink()
        self.extra.parent.rmdir()
        self.file.chmod(0o600)
        self.file.write_text('rejected edit')
        (self.work / 'added').write_text('remove')
        (self.work / 'ignored').write_text('remove')
        self.rules.write_text('added\n')
        self.snapshot('save', False)
        self.snapshot('restore')
        self.assertEqual(self.workspace(), self.before.read_text())
        self.assertEqual(self.file.stat().st_mode & 0o777, 0o751)
        self.assertEqual(self.extra.read_bytes(), b'\x00\xff')
        self.assertFalse((self.work / 'added').exists())
        self.assertFalse((self.work / 'ignored').exists())
        self.file.unlink()  # Simulate resuming with only some paths already restored.
        self.snapshot('restore')
        self.snapshot('restore')
        self.assertEqual(self.workspace(), self.before.read_text())
        self.assertEqual(index.read_bytes(), original_index)

    def test_restore_preexisting_ignored_file(self):
        ignored = self.work / 'ignored'
        ignored.write_text('before')
        self.snapshot('save')
        ignored.write_text('after')
        self.snapshot('restore')
        self.assertEqual(ignored.read_text(), 'before')

    def test_new_ignore_rule_and_mode_only_change(self):
        self.file.chmod(0o640)
        (self.extra.parent / '.gitignore').write_text('hidden\n')
        hidden = self.extra.parent / 'hidden'
        hidden.write_text('addition')
        self.snapshot('restore')
        self.assertFalse(hidden.exists())
        self.assertEqual(self.file.stat().st_mode & 0o777, 0o751)
        self.assertEqual(self.workspace(), self.before.read_text())

    def test_directory_collision_does_not_remove_contents(self):
        self.file.unlink()
        self.file.mkdir()
        nested = self.file / 'keep'
        nested.write_text('do not remove')
        self.snapshot('restore', False)
        self.assertEqual(nested.read_text(), 'do not remove')

    def test_changed_task_baseline_or_backup(self):
        self.file.write_text('unchanged on failure')
        for path in (self.task, self.before, next(self.tmp.iterdir())):
            saved = path.read_bytes()
            path.write_bytes(saved + b' ')
            self.snapshot('restore', False)
            self.assertEqual(self.file.read_text(), 'unchanged on failure')
            path.write_bytes(saved)

    def test_unsafe_targets(self):
        self.file.write_text('unchanged on failure')
        self.extra.unlink()
        self.extra.parent.rmdir()
        self.extra.parent.symlink_to(self.root)
        self.snapshot('restore', False)
        self.assertFalse((self.root / 'approved').exists())
        self.extra.parent.unlink()
        added = self.work / 'unsafe'
        added.symlink_to(self.original)
        self.snapshot('restore', False)
        added.unlink()
        os.mkfifo(added)
        self.snapshot('restore', False)
        self.assertEqual(self.file.read_text(), 'unchanged on failure')

    def test_no_checkout_or_redirected_backup(self):
        self.snapshot('restore', False, cwd=self.root)
        backup, = self.tmp.iterdir()
        backup.unlink()
        backup.symlink_to(self.original)
        self.snapshot('save', False)
        self.snapshot('restore', False)
        backup.unlink()
        self.tmp.rmdir()
        self.tmp.symlink_to(self.root)
        self.snapshot('save', False)
        self.tmp.unlink()
        self.tmp.mkdir()
        (self.work / '.git').rename(self.tmp / 'git')
        self.snapshot('save', False)

    def test_metadata_and_traversal(self):
        for name in ('../outside', '.GiT/config', '.dfl/runs/id', str(self.original)):
            self.before.write_text(json.dumps({name: 'bad'}))
            self.snapshot('restore', False)
        (self.work / '.dfl/runs').mkdir(parents=True)
        (self.work / '.dfl/runs/id').write_text('metadata')
        self.before.write_text(self.workspace())
        self.snapshot('save', False)


if __name__ == '__main__':
    unittest.main()
