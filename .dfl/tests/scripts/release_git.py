"""Exercise release recovery against a disposable local remote, never GitHub."""

import os
import sys
import tempfile
import unittest
from datetime import date
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'workflows' / 'scripts'))
import release


class ReleaseTest(unittest.TestCase):
    def test_retry_after_push(self):
        git = release.git
        with tempfile.TemporaryDirectory() as tmp:
            with patch.dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
                            DFL_ARTIFACTS_DIR=tmp):
                original = Path.cwd()
                try:
                    os.chdir(tmp)
                    git('init', '--bare', 'remote')
                    git('init', '-b', 'dev', 'work')
                    os.chdir('work')
                    git('config', 'user.name', 'Test')
                    git('config', 'user.email', 'test@example.org')
                    git('remote', 'add', 'origin', '../remote')
                    self.exercise(Path(tmp) / 'notes.md')
                finally:
                    os.chdir(original)

    def exercise(self, notes):
        git = release.git
        for name, content in {
            'Cargo.toml': '[package]\nname = "dfl"\nversion = "0.1.0"',
            'Cargo.lock': '[[package]]\nname = "dfl"\nversion = "0.1.0"',
            '.agents/skills/dfl/SKILL.md': 'metadata:\n  version: "0.1.0"',
            'editors/vscode/package.json': '  "version": "0.1.0"',
        }.items():
            path = Path(name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content + '\n')
        log = Path('CHANGELOG.md')
        log.write_text('## Unreleased\n\n- Update\n\n## History\n')
        git('add', '.')
        git('commit', '-m', 'Initial')
        git('branch', 'master')
        git('push', 'origin', 'master', 'dev')
        base = git('rev-parse', 'HEAD')
        baseline = ' '.join([base] * 3)
        log.write_text(f'## Unreleased\n\n## 0.2.0 — {date.today()}\n\n- Update\n\n## History\n')
        for name in release.files._FIELDS:
            path = Path(name)
            path.write_text(path.read_text().replace('0.1.0', '0.2.0'))
        approved = release.main('prepare', '0.2.0', baseline)
        notes.write_text('Release notes')
        args = ('publish', '0.2.0', baseline, approved, str(notes))

        def remote(tag):
            refs = git('ls-remote', '--refs', 'origin').splitlines()
            return {ref: oid for oid, ref in map(str.split, refs)}

        with patch.object(release, 'remote', remote), patch.object(release, 'gh') as gh:
            content = log.read_text()
            log.write_text(content + 'unreviewed')
            with self.assertRaisesRegex(ValueError, 'after verification'):
                release.main(*args)
            self.assertEqual(git('rev-parse', 'HEAD'), base)
            log.write_text(content)
            gh.side_effect = ['', ValueError('offline'), '', 'published', 'false', 'published']
            with self.assertRaisesRegex(ValueError, 'offline'):
                release.main(*args)
            head = git('rev-parse', 'HEAD')
            self.assertEqual(git('rev-parse', 'master'), head)
            self.assertEqual(git('rev-parse', 'v0.2.0^{}'), head)
            self.assertEqual(remote(None)[release.MASTER], head)
            self.assertEqual(release.main(*args), 'published')
            self.assertEqual(release.main(*args), 'published')
            self.assertEqual(git('rev-parse', 'HEAD'), head)


if __name__ == '__main__':
    unittest.main()
