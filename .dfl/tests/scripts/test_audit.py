"""Run with python3 -B .dfl/tests/scripts/test_audit.py. Requires Git and dfl, no agents."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


WORKFLOWS = Path(__file__).resolve().parents[2] / 'workflows'
LIB = WORKFLOWS / 'lib/scripts'
sys.path.insert(0, str(LIB))
import audit
from audit import records
import decisions

FINDING = {
    'severity': 'P2', 'title': 'Пропущена строка', 'category': 'Чтение',
    'location': 'source.txt:2', 'description': 'Чтение завершается раньше.',
    'expected': 'Обе строки прочитаны.', 'actual': 'Прочитана одна строка.',
    'evidence': 'Цикл заканчивается после первого чтения.',
    'impact': 'Отчёт неполный.',
}


def verdict(key='DFL-001', status='OPEN'):
    evidence = ('Цикл читает обе строки.' if status == 'RESOLVED'
                else 'После первой строки цикл завершается.')
    return dict(id=key, status=status, location='source.txt:1', evidence=evidence)


class AuditTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.draft = self.root / 'artifacts' / 'audit.md'
        self.draft.parent.mkdir()
        self.report = self.root / '.dfl' / 'reports' / 'audit.md'
        self.history = self.report.with_name('audit-history.md')
        self.staged = self.draft.with_name('audit-history.md')
        self.summary = self.draft.with_name('audit-review.md')
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('DFL_', 'GIT_'))}
        self.env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
                        DFL_ARTIFACTS_DIR=str(self.draft.parent))
        for name in ('BASELINE', 'RECHECKS'):
            self.env.pop(name, None)
        (self.root / 'source.txt').write_text('first\nsecond\n', encoding='utf-8')
        # Only git rev-parse HEAD is needed, as in the DFL integration fixture.
        git = self.root / '.git'
        (git / 'objects').mkdir(parents=True)
        (git / 'refs').mkdir()
        (git / 'HEAD').write_text('1234567890' * 4 + '\n')

    def command(self, *args, check=True, **env):
        return subprocess.run(args, cwd=self.root, env={**self.env, **env},
                              capture_output=True, text=True, check=check)

    def render(self, items, verified='confirmed', checks=()):
        return self.command(sys.executable, LIB / 'audit.py', 'render', RECHECKS=json.dumps(checks),
                            FINDINGS=json.dumps(items), VERIFIED=verified).stdout.strip()

    def validate(self, valid=True):
        shutil.copy(LIB.parent / 'audit-spec.dfl', self.root)
        (self.root / 'init.dfl').write_text('(dfl 1)\n')
        (self.root / 'validate.dfl').write_text(
            '(dfl 1)\n(include #"audit-spec.dfl")\n'
            '(validate audit-report "artifacts/audit.md")\n'
            '(validate audit-report "artifacts/audit-history.md")\n'
            '(validate audit-review "artifacts/audit-review.md")\n')
        result = self.command('dfl', 'run', 'validate.dfl', '--config', 'init.dfl',
                              '--no-isolate', check=False)
        self.assertEqual(result.returncode == 0, valid, result.stdout + result.stderr)

    def revise(self, feedback):
        self.command(sys.executable, LIB / 'audit.py', 'revise', FEEDBACK=feedback)
        return self.summary.read_text()

    def test_review_is_staged_and_rejects_entire_invalid_batch(self):
        self.assertEqual(self.render([FINDING, dict(FINDING, title='Сбой записи')]), 'OK')
        self.revise('ignore DFL-001 ошибочное срабатывание')
        for feedback in ['skip DFL-002', 'ignore DFL-099', 'unignore DFL-002',
                         'defer DFL-002\nignore DFL-002', 'defer DFL-002\ninvalid']:
            summary = self.revise(feedback)
            self.assertIn('Ошибка:', summary)
            self.assertIn('Причина: ошибочное срабатывание', summary)
            self.assertEqual(list(records(self.draft.read_text())), ['DFL-002'])
        self.assertNotIn('Ошибка:', self.revise('unignore DFL-001'))
        self.assertEqual(list(records(self.draft.read_text())), ['DFL-001', 'DFL-002'])
        self.assertFalse(self.report.parent.exists())
        self.validate()

    def test_ignore_survives_dedup_and_defer_expires_only_on_approval(self):
        script = LIB / 'audit.py'
        self.assertEqual(self.render([FINDING, dict(FINDING, title='Сбой записи')]), 'OK')
        summary = self.revise('ignore DFL-001 не ошибка\ndefer DFL-002 до релиза')
        self.assertIn('Причина: не ошибка', summary.split('## Исключённые')[1])
        self.assertIn('Причина: до релиза', summary.split('## Отложенные')[1])
        self.validate()
        self.command(sys.executable, script, 'publish')
        self.assertFalse(records(self.report.read_text()))
        self.assertEqual(len(records(self.history.read_text())), 2)
        registry = decisions.load(self.report.parent)
        before = dict(registry, **{'custom.md': {'DFL-002': registry['audit.md']['DFL-002']}})
        with decisions.lock(self.report.parent):
            decisions.save(self.report.parent, registry, before)
        self.command(sys.executable, script, 'snapshot')
        self.assertIn('DFL-001', (self.draft.parent / 'known-audit.md').read_text())
        targets = records((self.draft.parent / 'recheck-audit.md').read_text())
        self.assertEqual(list(targets), ['DFL-002'])
        new = dict(FINDING, title='Новая проблема')
        self.assertEqual(self.render([FINDING, new], checks=[verdict('DFL-002')]), 'OK')
        self.assertEqual(list(records(self.draft.read_text())), ['DFL-003'])
        active, ignored = self.summary.read_text().split('## Исключённые')
        self.assertIn('DFL-002 · P2', active)
        self.assertIn('DFL-003 · P2', active)
        self.assertIn('Причина: до релиза', active)
        self.assertIn('DFL-001 · P2', ignored)
        self.assertEqual(decisions.load(self.report.parent), before)
        self.command(sys.executable, script, 'publish')
        history = records(self.history.read_text())
        self.assertNotIn('checks', history['DFL-001'])
        self.assertEqual(history['DFL-002']['checks'], 1)
        current = decisions.active(decisions.load(self.report.parent), self.history.name, history)
        self.assertEqual(list(current), ['DFL-001'])
        self.assertEqual(self.render([], 'NONE', [verdict('DFL-002'), verdict('DFL-003')]), 'OK')
        self.revise('unignore DFL-001')
        self.command(sys.executable, script, 'publish')
        self.assertFalse(decisions.load(self.report.parent))

    def test_replay_after_each_publication_write(self):
        self.assertEqual(self.render([FINDING, dict(FINDING, title='Сбой записи')]), 'OK')
        self.revise('defer DFL-002 позже\nignore DFL-001 ошибка')
        reports = self.report.parent
        # A matching history without its decisions is not a valid write prefix.
        reports.mkdir(parents=True)
        self.history.write_bytes(self.staged.read_bytes())
        failed = self.command(sys.executable, LIB / 'audit.py', 'publish', check=False)
        self.assertIn('Stale audit', failed.stderr)
        self.assertFalse(decisions.load(reports))
        self.history.unlink()
        real_write = audit.write
        for stop in (self.history, self.report):
            def interrupt(path, text):
                if path == stop:
                    raise InterruptedError
                real_write(path, text)

            with patch.object(audit, 'REPORTS', reports), patch.object(audit, 'write', interrupt):
                with self.assertRaises(InterruptedError):
                    audit.publish(self.draft.parent)
            active = decisions.active(decisions.load(reports), self.history.name,
                                      records(self.staged.read_text()))
            self.assertEqual(set(active), {'DFL-001', 'DFL-002'})
            self.assertEqual(self.history.exists(), stop == self.report)
            self.assertFalse(self.report.exists())

        self.report.write_text('concurrent change')
        failed = self.command(sys.executable, LIB / 'audit.py', 'publish', check=False)
        self.assertIn('Stale audit', failed.stderr)
        self.assertEqual(self.report.read_text(), 'concurrent change')
        self.report.unlink()
        for _ in range(2):
            self.command(sys.executable, LIB / 'audit.py', 'publish')
            self.assertEqual(self.history.read_bytes(), self.staged.read_bytes())
            self.assertEqual(self.report.read_bytes(), self.draft.read_bytes())
            self.assertFalse(records(self.report.read_text()))

    def test_changed_decisions_or_review_block_publication(self):
        script = LIB / 'audit.py'
        self.assertEqual(self.render([FINDING]), 'OK')
        summary = self.summary.read_text()
        self.summary.write_text('changed')
        self.assertNotEqual(self.command(sys.executable, script, 'publish', check=False).returncode, 0)
        self.summary.write_text(summary)
        registry = decisions.update({}, self.history.name, records(self.staged.read_text()),
                                    {'DFL-001': dict(action='ignore', reason='other')})
        with decisions.lock(self.report.parent):
            decisions.save(self.report.parent, {}, registry)
        self.assertNotEqual(self.command(sys.executable, script, 'publish', check=False).returncode, 0)
        self.assertFalse(self.history.exists())
        self.assertEqual(decisions.load(self.report.parent), registry)

    def test_group_order_numbering_and_publication(self):
        urgent = dict(FINDING, severity='P0', title='Потеря данных')
        self.assertEqual(self.render([FINDING, urgent]), 'OK')
        text = self.draft.read_text(encoding='utf-8')
        self.assertIn(self.command('git', 'rev-parse', 'HEAD').stdout.strip(), text)
        self.assertIn('- Всего проблем: 2', text)
        self.assertIn('- P2: 1', text)
        self.assertIn('`source.txt:2`', text)
        self.assertLess(text.index('DFL-001 — Потеря данных'),
                        text.index('DFL-002 — Пропущена строка'))
        self.assertFalse(self.report.exists())
        self.validate()
        self.command(sys.executable, LIB / 'audit.py', 'publish')
        self.assertEqual(self.report.read_text(encoding='utf-8'), text)
        self.assertEqual(self.draft.read_text(), text)
        summary = self.summary.read_text()
        self.assertIn('Новых: 2', summary)
        for field in ('expected', 'actual', 'evidence'):
            self.assertIn(FINDING[field], summary)

    def test_empty_report_and_markdown_contract(self):
        self.assertEqual(self.render([], 'NONE'), 'OK')
        text = self.draft.read_text(encoding='utf-8')
        self.assertIn('- Всего проблем: 0', text)
        self.assertEqual(text.count('Проблем не обнаружено.'), 5)
        self.validate()
        self.draft.write_text(text.split('## P4')[0], encoding='utf-8')
        self.validate(valid=False)

    def test_migration_dedup_and_stable_ids(self):
        self.assertEqual(self.render([FINDING]), 'OK')
        self.report.parent.mkdir(parents=True)
        legacy = self.draft.read_text().replace('DFL-001', 'DFL-012').replace(
            '- Статус: OPEN\n- Повторных открытий: 0\n', '')
        self.assertNotIn('- Статус:', legacy)
        original = dict(FINDING, id='DFL-012', status='OPEN', reopens=0)
        self.assertEqual(records(legacy), {'DFL-012': original})
        self.report.write_text(legacy)
        snapshot = self.command(sys.executable, LIB / 'audit.py', 'snapshot')
        self.assertEqual((self.draft.parent / 'known-audit.md').read_text(), legacy)
        self.env['BASELINE'] = snapshot.stdout.strip()
        duplicate = dict(FINDING, severity='P0', location='./source.txt:1',
                         title='  ПРОПУЩЕНА   строка!')
        distinct = dict(FINDING, severity='P1', title='Повреждение файла')
        check = verdict('DFL-012')
        self.assertEqual(self.render([duplicate, distinct, distinct], checks=[check]), 'OK')
        new = dict(distinct, id='DFL-013', status='OPEN', reopens=0)
        self.assertEqual(records(self.draft.read_text()), {'DFL-013': new})
        history = records(self.staged.read_text())
        self.assertEqual(list(history), ['DFL-013', 'DFL-012'])
        self.assertEqual(history['DFL-013'], new)
        self.assertEqual(history['DFL-012'], dict(original, checks=1, check_location=check['location'],
                                                 check_evidence=check['evidence']))
        self.validate()
        self.command(sys.executable, LIB / 'audit.py', 'publish')
        del self.env['BASELINE']
        checks = [check, verdict('DFL-013')]
        history['DFL-013'].update(check_location=checks[1]['location'],
                                  check_evidence=checks[1]['evidence'])
        for items, verified in [([duplicate], 'confirmed'), ([], 'NONE')]:
            self.assertEqual(self.render(items, verified, checks), 'OK')
            self.command(sys.executable, LIB / 'audit.py', 'publish')
            self.assertEqual(records(self.report.read_text()), {})
            for item in history.values():
                item['checks'] = item.get('checks', 0) + 1
            self.assertEqual(records(self.history.read_text()), history)
        self.assertEqual(self.render([dict(FINDING, title='Сбой записи')], checks=checks), 'OK')
        self.assertEqual(list(records(self.draft.read_text())), ['DFL-014'])

    def test_old_history_takes_precedence_over_empty_latest(self):
        self.assertEqual(self.render([FINDING]), 'OK')
        legacy = self.staged.read_text().replace('- Статус: OPEN\n- Повторных открытий: 0\n', '')
        self.assertEqual(self.render([], 'NONE'), 'OK')
        self.command(sys.executable, LIB / 'audit.py', 'publish')
        self.history.write_text(legacy)
        self.command(sys.executable, LIB / 'audit.py', 'snapshot')
        self.assertEqual((self.draft.parent / 'known-audit.md').read_text(), legacy)
        result = self.command(sys.executable, LIB / 'audit.py', 'render', check=False,
                              FINDINGS='[]', VERIFIED='NONE')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('Missing rechecks: DFL-001', result.stderr)
        self.assertEqual(self.render([], 'NONE', [verdict(status='RESOLVED')]), 'OK')
        item = records(self.staged.read_text())['DFL-001']
        self.assertEqual(item['status'], 'RESOLVED')
        self.assertIs(type(item['checks']), int)
        self.assertEqual(item['checks'], 1)
        self.assertEqual(records(self.draft.read_text()), {})

    def test_manual_resolution_and_recurring_regression(self):
        self.assertEqual(self.render([FINDING]), 'OK')
        self.command(sys.executable, LIB / 'audit.py', 'publish')
        # No fix workflow or receipt. The original source line no longer exists.
        (self.root / 'source.txt').write_text('first and second\n')
        for checks, (status, expected, count, fresh) in enumerate([
            ('RESOLVED', 'RESOLVED', 0, False),
            ('RESOLVED', 'RESOLVED', 0, False),
            ('OPEN', 'REOPENED', 1, True),
            ('OPEN', 'REOPENED', 1, False),
            ('RESOLVED', 'RESOLVED', 1, False),
            ('OPEN', 'REOPENED', 2, True),
        ], start=1):
            with self.subTest(status=status, count=count, fresh=fresh, checks=checks):
                check = verdict(status=status)
                self.assertEqual(self.render([], 'NONE', [check]), 'OK')
                summary = self.summary.read_text()
                self.assertIn('Новых: 0', summary)
                self.assertIn(f'Повторно открытых: {int(fresh)}', summary)
                self.assertIn(f"Решённых за всё время: {int(status == 'RESOLVED')}", summary)
                if status == 'OPEN':
                    self.assertIn(check['evidence'], summary)
                self.validate()
                self.command(sys.executable, LIB / 'audit.py', 'publish')
                item = dict(FINDING, id='DFL-001', status=expected, reopens=count, checks=checks,
                            check_location='source.txt:1', check_evidence=check['evidence'])
                self.assertEqual(records(self.history.read_text()), {'DFL-001': item})
                self.assertEqual(records(self.report.read_text()), {'DFL-001': item} if fresh else {})

    def test_missing_or_invalid_rechecks_abort_without_staging(self):
        self.assertEqual(self.render([FINDING, dict(FINDING, title='Другая ошибка')]), 'OK')
        self.command(sys.executable, LIB / 'audit.py', 'publish')
        before = self.history.read_bytes()
        for path in self.draft.parent.iterdir():
            path.unlink()  # A new run starts with empty artifacts.
        first, second = verdict(), verdict('DFL-002')
        for checks, error in [
            ([], 'Missing rechecks: DFL-001, DFL-002'),
            ([first], 'Missing rechecks: DFL-002'),
            ({}, 'Expected an array'),
            ([first, first], 'repeated ID'),
            ([first, verdict('DFL-003')], 'Unknown'),
            ([first, dict(second, status='REOPENED')], 'invalid verdict'),
            ([first, dict(second, location='source.txt:3')], 'line outside file'),
            ([first, dict(second, evidence='TODO')], 'expected Russian'),
            ([first, dict(second, reopens='1')], 'incorrect field names'),
        ]:
            with self.subTest(checks=checks):
                result = self.command(sys.executable, LIB / 'audit.py', 'render', check=False,
                                      FINDINGS='[]', VERIFIED='NONE', RECHECKS=json.dumps(checks))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)
                self.assertEqual(self.history.read_bytes(), before)
                self.assertEqual(self.report.read_bytes(), before)
                for path in (self.draft, self.staged, self.draft.parent / 'audit-stage'):
                    self.assertFalse(path.exists())

    def test_same_title_different_cause(self):
        other = dict(FINDING, location='source.txt:1', evidence='Заголовок пропускается дважды.')
        self.assertEqual(self.render([FINDING, other, other]), 'OK')
        self.assertEqual(list(records(self.draft.read_text())), ['DFL-001', 'DFL-002'])

    def test_malformed_history_rejected_without_source_lookup(self):
        self.assertEqual(self.render([FINDING, dict(FINDING, title='Другая ошибка')]), 'OK')
        text = self.staged.read_text()
        self.assertEqual(len(records(text.replace('source.txt:2', 'deleted.txt:99'))), 2)
        self.history.parent.mkdir(parents=True)
        for bad in [text.replace('DFL-002', 'DFL-001'), text.replace('DFL-001', 'DFL-000'),
                    text.replace('проблем: 2', 'проблем: 1'), text.replace('- P2: 2', '- P2: 3'),
                    text.replace('Критичность: P2', 'Критичность: P4'),
                    text.replace('OPEN', 'CLOSED'), text.replace('OPEN', 'REOPENED'),
                    text.replace('OPEN', 'RESOLVED'),  # Missing check evidence.
                    text.replace('открытий: 0', 'открытий: 1'), text + 'extra', '']:
            with self.assertRaises(ValueError):
                records(bad)
            self.history.write_text(bad)
            self.assertNotEqual(self.command(sys.executable, LIB / 'audit.py', 'snapshot',
                                             check=False).returncode, 0)

    def test_stale_review_and_competing_publishers(self):
        script = LIB / 'audit.py'
        self.env['BASELINE'] = self.command(sys.executable, script, 'snapshot').stdout.strip()
        self.assertEqual(self.render([FINDING]), 'OK')
        other = self.root / 'other'
        other.mkdir()
        self.command(sys.executable, script, 'render', DFL_ARTIFACTS_DIR=str(other),
                     VERIFIED='confirmed', FINDINGS=json.dumps([dict(FINDING, title='Сбой записи')]))
        self.command(sys.executable, script, 'publish', DFL_ARTIFACTS_DIR=str(other))
        before = self.history.read_bytes()
        for action in ('render', 'publish'):
            result = self.command(sys.executable, script, action, check=False,
                                  VERIFIED='NONE', FINDINGS='[]')
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(self.history.read_bytes(), before)
            self.assertEqual(self.report.read_bytes(), before)

    def test_validation_failure_and_symlinks_preserve_reports(self):
        script = LIB / 'audit.py'
        self.assertEqual(self.render([FINDING]), 'OK')
        self.command(sys.executable, script, 'publish')
        before = self.history.read_bytes()
        self.assertEqual(self.render([], 'NONE', [verdict()]), 'OK')
        self.staged.write_text('broken')
        self.validate(valid=False)
        self.assertNotEqual(self.command(sys.executable, script, 'publish', check=False).returncode, 0)
        self.assertEqual(self.render([], 'NONE', [verdict()]), 'OK')
        for path in (self.staged, self.draft, self.history, self.report):
            backup = path.with_suffix('.backup')
            path.rename(backup)
            path.symlink_to(backup)
            self.assertNotEqual(self.command(sys.executable, script, 'publish', check=False).returncode, 0)
            self.assertTrue(path.is_symlink())
            path.unlink()
            backup.rename(path)
        self.assertEqual(self.history.read_bytes(), before)
        self.assertEqual(self.report.read_bytes(), before)

    def test_invalid_input_preserves_draft(self):
        self.draft.write_text('previous')
        self.assertIn('incorrect field names', self.render([{}]))
        for items, verified in [([], 'confirmed'), ([FINDING], 'NONE'), ({}, 'confirmed')]:
            with self.subTest(items=items, verified=verified):
                self.assertIn('Expected an array', self.render(items, verified))
        for field, value, error in [
            ('severity', 'P5', 'invalid severity'),
            ('description', 'English only', 'expected Russian'),
            ('title', 'Ошибка TODO', 'without placeholders'),
            ('impact', 'Две\nстроки', 'multiline'),
            ('evidence', None, 'missing'),
            ('location', 'missing.txt:1', 'existing project file'),
            ('location', 'artifacts/../source.txt:1', 'existing project file'),
            ('location', 'source.txt:0', 'existing project file'),
            ('location', 'source.txt:3', 'line outside file'),
        ]:
            with self.subTest(field=field, value=value):
                self.assertIn(error, self.render([{**FINDING, field: value}]))
        self.assertEqual(self.draft.read_text(), 'previous')


if __name__ == '__main__':
    unittest.main()
