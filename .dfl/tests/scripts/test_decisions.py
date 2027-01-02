"""Run with python3 -B .dfl/tests/scripts/test_decisions.py."""
import fcntl
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'workflows/lib/scripts'))
import decisions


LATEST = 'audit.md'
HISTORY = 'audit-history.md'
CUSTOM = 'another.md'
FINDINGS = {key: dict(id=key, title='Issue', location='src/lib.rs:1', evidence='Original',
                      status='OPEN', reopens=0) for key in ('DFL-001', 'DFL-1000')}


def apply(registry, text, filename=LATEST):
    commands, _ = decisions.parse(text, FINDINGS)
    return decisions.update(registry, filename, FINDINGS, commands)


class Decisions(unittest.TestCase):
    def test_commands_and_feedback(self):
        commands, rest = decisions.parse(
            'Please ignore DFL-001 in this example.\n  IgNoRe dFl-001  Не требуется  \n'
            'DEFER\tDFL-1000\nMore feedback.', FINDINGS)
        self.assertEqual(rest, 'Please ignore DFL-001 in this example.\nMore feedback.')
        self.assertEqual(commands, {'DFL-001': {'action': 'ignore', 'reason': 'Не требуется'},
                                    'DFL-1000': {'action': 'defer', 'reason': ''}})

    def test_reject_invalid_or_duplicate_commands(self):
        for text in ('ignore', 'defer 1', 'unignore DFL-000', 'ignore DFL-002',
                     'ignore DFL-001,DFL-1000', 'defer DFL-001\nunignore dfl-001'):
            with self.subTest(text=text), self.assertRaises(ValueError):
                decisions.parse(text, FINDINGS)
        with self.assertRaises(ValueError):
            apply({}, 'unignore DFL-001')

    def test_scoped_updates_and_expiration(self):
        original = apply({}, 'ignore DFL-001 why\ndefer DFL-1000 later')
        self.assertEqual(decisions.active(original, CUSTOM, FINDINGS), {})
        both = apply(original, 'defer DFL-001', CUSTOM)
        expired = decisions.expire(both, HISTORY)
        self.assertEqual(set(decisions.active(expired, LATEST, FINDINGS)), {'DFL-001'})
        self.assertEqual(decisions.active(expired, CUSTOM, FINDINGS)['DFL-001']['action'], 'defer')
        self.assertEqual(apply(both, 'unignore DFL-1000', HISTORY), expired)
        self.assertEqual(apply(both, 'unignore DFL-001', CUSTOM), original)
        self.assertEqual(set(decisions.active(original, HISTORY, FINDINGS)), set(FINDINGS))
        self.assertEqual(decisions.expire(expired, CUSTOM), apply({}, 'ignore DFL-001 why'))
        self.assertEqual(apply(original, 'unignore DFL-001\nunignore DFL-1000'), {})

    def test_rechecks_preserve_identity_but_reused_ids_do_not(self):
        registry = apply({}, 'ignore DFL-001')
        item = dict(FINDINGS['DFL-001'], checks=2, check_location='new:1',
                    check_evidence='New', status='REOPENED', reopens=1)
        findings = {'DFL-001': item}
        self.assertIn('DFL-001', decisions.active(registry, HISTORY, findings))
        item['evidence'] = 'Different cause'
        self.assertEqual(decisions.active(registry, HISTORY, findings), {})
        self.assertEqual(decisions.active(registry, HISTORY, {}), {})


class Storage(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.reports = Path(root.name) / '.dfl/reports'
        self.path = self.reports / 'ignored.json'
        self.saved = apply({}, 'ignore DFL-001 reason')

    def test_cas_and_idempotent_replay(self):
        self.assertEqual(decisions.load(self.reports), {})
        with decisions.lock(self.reports):
            decisions.save(self.reports, {}, {})
            self.assertFalse(self.path.exists())
            decisions.save(self.reports, {}, self.saved)
        with decisions.lock(self.reports):
            with patch.object(os, 'replace', side_effect=AssertionError):
                decisions.save(self.reports, {}, self.saved)
            with self.assertRaisesRegex(ValueError, 'Stale'):
                decisions.save(self.reports, {}, apply({}, 'defer DFL-001', CUSTOM))
            self.assertEqual(decisions.load(self.reports), self.saved)
            decisions.save(self.reports, self.saved, {})
        self.assertEqual(decisions.load(self.reports), {})

    def test_directory_lock_released_after_exception(self):
        with self.assertRaisesRegex(ValueError, 'abort'):
            with decisions.lock(self.reports):
                fd = os.open(self.reports, os.O_RDONLY | os.O_DIRECTORY)
                self.addCleanup(os.close, fd)
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                raise ValueError('abort')
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_failed_replace_preserves_registry_and_cleans_up(self):
        with decisions.lock(self.reports):
            decisions.save(self.reports, {}, self.saved)
            with patch.object(os, 'replace', side_effect=OSError), self.assertRaises(OSError):
                decisions.save(self.reports, self.saved, {})
            self.assertEqual(decisions.load(self.reports), self.saved)
            self.assertEqual(list(self.reports.iterdir()), [self.path])

    def test_malformed_registry_never_overwritten(self):
        valid = json.dumps(self.saved)
        with decisions.lock(self.reports):
            for raw in ('{', '[]', '{"audit.md":{},"audit.md":{}}', '{"../bad.md":{}}',
                        valid.replace('ignore', 'unignore'), valid.replace('reason', 'bad'),
                        valid.replace('DFL-001', 'DFL-000'), valid.replace('fingerprint": "', 'fingerprint": "!')):
                self.path.write_text(raw)
                with self.subTest(raw=raw), self.assertRaises(ValueError):
                    decisions.save(self.reports, {}, self.saved)
                self.assertEqual(self.path.read_text(), raw)

    def test_refuse_symlinks_and_fifo(self):
        self.reports.mkdir(parents=True)
        self.path.symlink_to('missing')
        with decisions.lock(self.reports), self.assertRaises(ValueError):
            decisions.save(self.reports, {}, self.saved)
        self.assertTrue(self.path.is_symlink())
        self.path.unlink()
        os.mkfifo(self.path)
        with self.assertRaises(ValueError):
            decisions.load(self.reports)
        alias = self.reports.with_name('alias')
        alias.symlink_to(self.reports)
        with self.assertRaises(ValueError), decisions.lock(alias):
            self.fail('Accepted a symlinked reports directory')


if __name__ == '__main__':
    unittest.main()
