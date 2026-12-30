"""Final repair actions: python3 -B .dfl/tests/test_final_repair.py (no Git or adapters)."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

with patch.object(sys, 'path', [str(Path(__file__).resolve().parents[1] / 'workflows/lib'), *sys.path]):
    import fix


class FinalRepairTest(unittest.TestCase):
    def action(self, name, **env):
        output = StringIO()
        with patch.dict(os.environ, env, clear=True), redirect_stdout(output):
            fix.main(name)
        return output.getvalue().strip()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        artifacts = Path(temp.name) / 'runs/current/artifacts'
        artifacts.mkdir(parents=True)
        source = Path(temp.name) / 'audit.md'
        source.write_text('fixture')
        self.report = artifacts / 'fix-result.md'
        self.pending = artifacts / 'repairs.pending'
        self.approved = artifacts / 'repairs.json'
        self.findings = {key: dict(location=f'{key}.rs:1', severity='P1')
                         for key in ('DFL-001', 'DFL-002')}
        self.files = {'DFL-001.rs': 'original', 'obsolete.rs': 'old', 'shared.rs': 'before'}
        for mock in (patch.object(fix, 'paths', return_value=(source, artifacts)),
                     patch.object(fix.audit, 'records', return_value=self.findings),
                     patch.object(fix, 'workspace', return_value=self.files)):
            mock.start()
            self.addCleanup(mock.stop)
        tasks = [dict(ids=[key], depends=[], title='Ошибка', cause='Причина',
                      solution='Решение', acceptance='Условие') for key in self.findings]
        self.assertEqual(self.action('init'), 'READY')
        self.assertEqual(self.action('plan', PLAN=json.dumps(dict(tasks=tasks, excluded=[]))), 'OK')
        self.assertEqual(self.action('next'), 'TASK')
        self.files['shared.rs'] = 'intermediate'
        self.assertEqual(self.action('complete', REVIEW='PASS: Неверный индекс | Индекс исправлен',
                                     ACCEPTANCE='PASS: Проверено'), 'PASS')
        self.assertEqual(self.action('next'), 'TASK')
        self.action('skip', REASON='STOP:build')
        self.assertEqual(self.action('next'), 'DONE')
        self.files['shared.rs'] = 'final'
        self.files['new.rs'] = 'added'
        del self.files['obsolete.rs']

    def test_pass_reports_final_changes_and_approves_only_completed_repairs(self):
        self.assertEqual(self.action('result', FINAL='PASS: Проверены оба пути.',
                                     CHANGES='Удалён\n  старый код.'), 'PASS')
        text = self.report.read_text()
        self.assertIn('Выполнено задач: 1. Не решено: 1.', text)
        self.assertIn('Последняя корректировка: Удалён старый код.', text)
        self.assertIn('Изменённые файлы: new.rs, obsolete.rs, shared.rs', text)
        self.assertIn('Проверены оба пути.', text)
        self.assertNotIn('PASS:', text)
        self.assertFalse(self.approved.exists())
        expected = [{'issues': {'DFL-001': fix.audit.digest(self.findings['DFL-001'])},
                     'files': {'DFL-001.rs': 'original', 'shared.rs': 'final',
                               'new.rs': 'added', 'obsolete.rs': None}}]
        self.assertEqual(json.loads(self.pending.read_text()), expected)
        self.action('approved')
        self.assertEqual(json.loads(self.approved.read_text()), expected)
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-002'})
        self.files['obsolete.rs'] = 'restored'
        self.assertEqual(fix.pending(self.approved.parent, self.findings), self.findings)

    def test_round_replay_preserves_objections_and_file_deltas(self):
        def record(prior, reason):
            return self.action('guard', PRIOR_ROUND=prior, REASON=reason,
                               INITIAL='REVISE: ошибка', CORRECTION='Исправлено')
        self.assertEqual(record('', ''), '1')
        self.assertEqual(record('', ''), '1')
        self.files['shared.rs'] = 'updated'
        self.assertEqual(record('1', 'REVISE: индекс'), '2')
        self.assertEqual(record('2', 'BUILD: failed'), '3')
        rounds = json.loads((self.report.parent / 'final-rounds.json').read_text())
        self.assertEqual([r['reason'] for r in rounds],
                         ['REVISE: ошибка', 'REVISE: индекс', 'BUILD: failed'])
        self.assertEqual(rounds[1]['files'], {'shared.rs': 'updated'})
        self.assertEqual(rounds[2]['files'], {})

    def test_approval_rejects_drift_in_final_correction(self):
        self.assertEqual(self.action('result', FINAL='PASS: Проверено'), 'PASS')
        self.files['new.rs'] = 'changed during review'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('approved')
        self.assertFalse(self.approved.exists())

    def test_invalid_and_revise_verdicts_do_not_stage_success(self):
        self.assertIn('Expected PASS: or REVISE:', self.action('result', FINAL='PASS:'))
        self.assertEqual(self.action('result', FINAL='REVISE: Исправьте индекс.'), 'REVISE')
        self.assertFalse(self.report.exists())
        self.assertFalse(self.pending.exists())
        self.assertFalse(self.approved.exists())

    def test_failure_retains_diagnostic_and_changes_without_receipts(self):
        failure = 'BUILD: тест не пройден\nerror: missing field'
        self.action('failed', FAILURE=failure, CHANGES='Удалён старый код.')
        text = self.report.read_text()
        self.assertIn('Итоговая проверка не пройдена.', text)
        self.assertNotIn('Проверки пройдены.', text)
        self.assertIn('Последняя корректировка: Удалён старый код.', text)
        self.assertIn('Изменённые файлы: new.rs, obsolete.rs, shared.rs', text)
        self.assertIn(failure, text)
        self.assertFalse(self.pending.exists())
        self.assertFalse(self.approved.exists())


if __name__ == '__main__':
    unittest.main()
