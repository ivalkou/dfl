"""Final repair actions: python3 -B .dfl/tests/scripts/test_final_repair.py (no Git or adapters)."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

with patch.object(sys, 'path', [str(Path(__file__).resolve().parents[2] / 'workflows/lib/scripts'), *sys.path]):
    import fix


class FinalRepairTest(unittest.TestCase):
    def action(self, name, **env):
        if name == 'result' and 'REVIEWED_WORKSPACE' not in env:
            env['REVIEWED_WORKSPACE'] = self.action('fingerprint')
        output = StringIO()
        with patch.dict(os.environ, env, clear=True), redirect_stdout(output):
            fix.main(name)
        return output.getvalue().strip()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        artifacts = Path(temp.name) / 'runs/current/artifacts'
        artifacts.mkdir(parents=True)
        source = Path(temp.name) / fix.audit.LATEST
        source.write_text('fixture')
        self.report = artifacts / 'fix-result.md'
        self.pending = artifacts / 'repairs.pending'
        self.approved = artifacts / 'repairs.json'
        self.findings = {key: dict(location=f'{key}.rs:1', severity='P1', status='OPEN', reopens=0)
                         for key in ('DFL-001', 'DFL-002')}
        self.files = {'DFL-001.rs': 'original', 'obsolete.rs': 'old', 'shared.rs': 'before'}
        for mock in (patch.object(fix, 'paths', return_value=(source.parent, artifacts)),
                     patch.object(fix.audit, 'records', return_value=self.findings),
                     patch.object(fix, 'workspace', return_value=self.files)):
            mock.start()
            self.addCleanup(mock.stop)
        tasks = [dict(ids=[key], depends=[], title='Ошибка', cause='Причина',
                      solution='Решение', acceptance='Условие') for key in self.findings]
        self.assertEqual(self.action('init'), 'READY')
        self.assertEqual(self.action('plan', PLAN=json.dumps(dict(tasks=tasks, excluded=[]))), 'OK')
        self.assertEqual(json.loads(self.action('tasks')), ['DFL-001', 'DFL-002'])
        with self.assertRaisesRegex(ValueError, 'Unexpected repair task'):
            self.action('prepare', TASK_ID='DFL-002')
        self.assertEqual(self.action('prepare', TASK_ID='DFL-001'), 'TASK')
        self.files['shared.rs'] = 'intermediate'
        self.assertEqual(self.action('complete', REVIEW='PASS: Неверный индекс | Индекс исправлен',
                                     ACCEPTANCE='PASS: Проверено'), 'PASS')
        self.assertEqual(self.action('prepare', TASK_ID='DFL-002'), 'TASK')
        self.action('skip', REASON='STOP:build')
        self.assertEqual(json.loads(self.action('tasks')), [])
        self.action('baseline')
        self.action('automatic')
        self.files['shared.rs'] = 'final'
        self.files['new.rs'] = 'added'
        del self.files['obsolete.rs']

    def test_blocked_task_replay_does_not_advance_progress_twice(self):
        progress = self.report.with_name('progress.json')
        plan = json.loads(progress.read_text())['plan']
        plan['tasks'][1]['depends'] = ['DFL-001']
        self.action('plan', PLAN=json.dumps(plan))
        self.action('prepare', TASK_ID='DFL-001')
        self.action('skip', REASON='STOP:build')
        with self.assertRaisesRegex(ValueError, 'Unfinished repair tasks'):
            self.action('baseline')
        for _ in range(2):
            self.assertEqual(self.action('prepare', TASK_ID='DFL-002'), 'BLOCKED')
        self.assertEqual(len(json.loads(progress.read_text())['completed']), 2)
        self.action('baseline')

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
        legacy = dict(location='DFL-001.rs:1', severity='P1')
        expected = [{'issues': {'DFL-001': fix.audit.digest(legacy)},
                     'files': {'DFL-001.rs': 'original', 'shared.rs': 'final',
                               'new.rs': 'added', 'obsolete.rs': None}}]
        self.assertEqual(json.loads(self.pending.read_text()), expected)
        self.action('approved')
        self.assertEqual(json.loads(self.approved.read_text()), expected)
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-002'})
        self.files['obsolete.rs'] = 'restored'
        self.assertEqual(fix.pending(self.approved.parent, self.findings), self.findings)

    def test_snapshot_preserves_surrogate_escaped_link_targets(self):
        self.files['link'] = 'link:пример/\udcff'
        self.action('automatic')
        data = (self.report.parent / 'automatic-before.json').read_text(encoding='utf-8')
        self.assertIn('пример', data)
        self.assertEqual(json.loads(data), self.files)

    def test_json_artifacts_are_readable_even_when_approving_legacy_receipts(self):
        self.files['пример.rs'] = 'added'
        self.action('result', FINAL='PASS: Проверено')
        entries = json.loads(self.pending.read_text(encoding='utf-8'))
        self.pending.write_text(json.dumps(entries, sort_keys=True), encoding='utf-8')
        self.action('approved')
        self.assertEqual(json.loads(self.approved.read_bytes()), entries)
        for path in self.approved.parent.glob('*.json'):
            with self.subTest(artifact=path.name):
                text = path.read_text(encoding='utf-8')
                self.assertEqual(text, json.dumps(json.loads(text), ensure_ascii=False, indent=2) + '\n')

    def test_open_rechecks_supersede_legacy_and_previous_receipts(self):
        item = self.findings['DFL-001']
        legacy = fix.audit.digest(dict(location=item['location'], severity=item['severity']))
        self.approved.write_text(json.dumps([{'issues': {'DFL-001': legacy},
                                              'files': {'DFL-001.rs': 'original'}}]))
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-002'})
        item.update(checks=1, check_location=item['location'], check_evidence='Ошибка повторяется.')
        self.assertEqual(fix.pending(self.approved.parent, self.findings), self.findings)

        self.action('result', FINAL='PASS: Проверено')
        self.action('approved')
        item['check_evidence'] = 'Ошибка всё ещё воспроизводится.'
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-002'})
        item['checks'] += 1
        self.assertEqual(fix.pending(self.approved.parent, self.findings), self.findings)

    def test_receipt_only_covers_the_current_reopening(self):
        item = self.findings['DFL-001']
        item.update(status='REOPENED', reopens=1, checks=2, check_location='moved.rs:4',
                    check_evidence='Ошибка повторяется.')
        self.files['moved.rs'] = 'fixed'
        self.action('result', FINAL='PASS: Проверено')
        self.action('approved')
        receipt, = json.loads(self.approved.read_text())
        self.assertEqual(receipt['files']['moved.rs'], 'fixed')
        item['check_evidence'] = 'Ошибка всё ещё воспроизводится.'
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-002'})
        item['reopens'] = 2
        self.assertEqual(fix.pending(self.approved.parent, self.findings), self.findings)

    def test_round_replay_preserves_objections_and_file_deltas(self):
        def record(prior, reason):
            return self.action('guard', PRIOR_ROUND=prior, REASON=reason,
                               INITIAL='REVISE: ошибка', CORRECTION='Исправлено')
        self.assertEqual(record('', ''), '1')
        self.assertEqual(record('', ''), '1')
        self.files['verified.rs'] = 'formatting'
        self.action('automatic')
        self.files['shared.rs'] = 'updated'
        self.assertEqual(record('1', 'REVISE: индекс'), '2')
        self.action('automatic')
        self.assertEqual(record('2', 'BUILD: failed'), '3')
        rounds = json.loads((self.report.parent / 'final-rounds.json').read_text())
        self.assertEqual([r['reason'] for r in rounds],
                         ['REVISE: ошибка', 'REVISE: индекс', 'BUILD: failed'])
        self.assertEqual(rounds[0]['files'], {'new.rs': 'added', 'obsolete.rs': None, 'shared.rs': 'final'})
        self.assertEqual(rounds[1]['files'], {'shared.rs': 'updated'})
        self.assertEqual(rounds[2]['files'], {})

    def test_invalid_decision_keeps_review_and_mixed_revision_cleans_feedback(self):
        guidance = self.report.parent / 'decisions.md'
        original = guidance.read_text()
        self.action('result', FINAL='PASS: Проверено')
        summary = self.report.read_text()
        pending = self.pending.read_text()
        self.assertEqual(self.action('decide', FEEDBACK='ignore DFL-001\ndefer DFL-999'), 'INVALID')
        self.assertIn('DFL-999', self.report.read_text())
        self.assertEqual(guidance.read_text(), original)
        self.assertEqual(self.pending.read_text(), pending)
        comment = 'ignore DFL-001 Out of scope\nCheck dependent tests.'
        self.assertEqual(self.action('decide', FEEDBACK=comment), 'OK')
        self.assertEqual(self.report.read_text(), summary)
        self.assertIn('DFL-001', guidance.read_text())
        self.assertEqual(self.action('feedback'), 'Check dependent tests.')

    def test_command_only_revision_runs_review_without_credit_for_removed_fix(self):
        self.action('result', FINAL='PASS: Проверено')
        self.assertEqual(self.action('decide', FEEDBACK='defer DFL-001'), 'OK')
        feedback = self.action('feedback')
        self.assertIn('decisions.md', feedback)
        self.action('revise', FEEDBACK=feedback)
        self.assertFalse(self.pending.exists())
        self.files.update({'shared.rs': 'before', 'obsolete.rs': 'old'})
        del self.files['new.rs']
        self.assertEqual(self.action('result', FINAL='PASS: Изменения отменены.',
                                     FEEDBACK=feedback), 'PASS')
        self.assertEqual(json.loads(self.pending.read_text()), [])
        self.assertNotIn(feedback, self.report.read_text())
        self.assertIn('DFL-001', self.report.read_text())

    def test_revision_invalidates_previous_pass_even_if_verification_fails(self):
        self.action('result', FINAL='PASS: Проверено')
        self.assertTrue(self.pending.exists())
        self.action('revise', FEEDBACK='Check boundary inputs')
        self.action('revise', FEEDBACK='Check boundary inputs')  # Replay before journaling.
        self.assertEqual(json.loads((self.report.parent / 'user-feedback.json').read_text()),
                         ['Check boundary inputs'])
        self.action('failed', FEEDBACK='Check boundary inputs', FAILURE='BUILD: test failed')
        self.assertIn('Check boundary inputs', self.report.read_text())
        self.assertNotIn('Проверки пройдены.', self.report.read_text())
        self.assertFalse(self.pending.exists())
        with self.assertRaisesRegex(ValueError, 'repairs.pending'):
            self.action('approved')
        self.assertFalse(self.approved.exists())

    def test_empty_receipts_still_require_the_exact_reviewed_workspace(self):
        progress = self.report.parent / 'progress.json'
        state = json.loads(progress.read_text())
        state['completed'][0] = dict(ids=['DFL-001'], changed=[], skipped='Ошибка')
        progress.write_text(json.dumps(state))
        self.action('result', FINAL='PASS: Проверено')
        self.assertEqual(json.loads(self.pending.read_text()), [])
        self.files['unrelated.rs'] = 'unreviewed'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('approved')
        self.assertFalse(self.approved.exists())
        del self.files['unrelated.rs']
        self.action('approved')
        self.assertEqual(json.loads(self.approved.read_text()), [])

    def test_no_tasks_with_final_edits_reports_changes(self):
        plan = dict(tasks=[], excluded=[])
        self.assertIn('Изменений нет.', fix.result_text(plan, [], [], 'Проверено'))
        text = fix.result_text(plan, [], ['new.rs'], 'Проверено')
        self.assertNotIn('Изменений нет.', text)
        self.assertIn('Изменённые файлы: new.rs', text)

    def test_resumed_result_rejects_edits_after_analyst_pass(self):
        saved = dict(REVIEWED_WORKSPACE=self.action('fingerprint'), FINAL='PASS: Проверено')
        self.files['unrelated.rs'] = 'edited while interrupted'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('result', **saved)
        self.assertFalse(self.report.exists())
        self.assertFalse(self.pending.exists())
        self.assertFalse((self.report.parent / 'final-pass.json').exists())
        del self.files['unrelated.rs']
        self.assertEqual(self.action('result', **saved), 'PASS')

    def test_approval_rejects_drift_in_final_correction(self):
        self.assertEqual(self.action('result', FINAL='PASS: Проверено'), 'PASS')
        self.files['new.rs'] = 'changed during review'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('approved')
        self.assertFalse(self.approved.exists())

    def test_invalid_and_revise_verdicts_do_not_stage_success(self):
        self.assertIn('Expected PASS: or REVISE:', self.action('result', FINAL='PASS:'))
        for payload in ('Исправьте DFL-001.', '{}', '[]', '{"DFL-002":"Пропущено."}',
                        '{"DFL-999":"Неизвестно."}', '{"DFL-001":null}',
                        '{"DFL-001":"Ошибка.","DFL-001":"Повтор."}'):
            with self.subTest(payload=payload):
                self.assertIn('Expected', self.action('result', FINAL='REVISE: ' + payload))
        final = 'REVISE: ' + json.dumps({'DFL-001': 'Исправьте индекс.'})
        self.assertEqual(self.action('result', FINAL=final), 'REVISE')
        with self.assertRaisesRegex(ValueError, 'Unexpected final repair round'):
            self.action('result', FINAL=final, FINAL_ROUND='3')
        self.assertFalse(self.report.exists())
        self.assertFalse(self.pending.exists())
        self.assertFalse(self.approved.exists())

    def test_suppressed_id_cannot_be_charged_to_an_active_repair(self):
        self.action('result', FINAL='PASS: Проверено')
        self.assertEqual(self.action('decide', FEEDBACK='ignore DFL-001'), 'OK')
        self.action('revise', FEEDBACK=self.action('feedback'))
        result = self.action('result', FINAL='REVISE: {"DFL-001":"Ошибка."}')
        self.assertIn('Not an active completed ID', result)
        self.assertFalse(self.pending.exists())

    def test_general_revise_with_no_active_ids_can_be_corrected(self):
        self.action('result', FINAL='PASS: Проверено')
        self.assertEqual(self.action('decide', FEEDBACK='ignore DFL-001'), 'OK')
        self.action('revise', FEEDBACK=self.action('feedback'))
        final = 'REVISE: {"GENERAL":"Не удалена правка исключённой задачи."}'
        self.assertEqual(self.action('result', FINAL=final), 'REVISE')
        self.assertFalse(self.pending.exists())
        self.assertEqual(self.action('result', FINAL='PASS: Правка удалена.'), 'PASS')
        self.assertEqual(json.loads(self.pending.read_text()), [])

    def test_approved_objection_blocks_only_older_receipts_for_same_digest(self):
        older = self.approved.parents[2] / 'zzz/artifacts/repairs.json'
        older.parent.mkdir(parents=True)
        issues = {key: fix.issue_digest(item) for key, item in self.findings.items()}
        older.write_text(json.dumps([dict(issues=issues, files={'shared.rs': 'final'})]))
        os.utime(older, ns=(1, 1))
        for prior in ('', '1', '2'):
            self.action('guard', PRIOR_ROUND=prior, REASON='Ошибка', CORRECTION='Попытка')
        self.action('result', FINAL='REVISE: {"DFL-001":"Нет проверки."}', FINAL_ROUND='3')
        self.assertFalse(fix.pending(self.approved.parent, self.findings))
        self.action('approved')
        self.assertEqual(json.loads(self.approved.read_text()), [])
        self.assertEqual(set(fix.pending(self.approved.parent, self.findings)), {'DFL-001'})
        newer = self.approved.parents[2] / 'aaa/artifacts/repairs.json'
        newer.parent.mkdir(parents=True)
        newer.write_bytes(older.read_bytes())
        later = self.approved.stat().st_mtime_ns + 2_000_000_000
        os.utime(newer, ns=(later, later))
        self.assertFalse(fix.pending(self.approved.parent, self.findings))

    def test_exhausted_review_checks_workspace_and_pending_receipts_even_when_empty(self):
        for prior in ('', '1', '2'):
            self.action('guard', PRIOR_ROUND=prior, REASON='Ошибка', CORRECTION='Попытка')
        env = dict(FINAL='REVISE: {"DFL-001":"Неверный индекс."}', FINAL_ROUND='3',
                   REVIEWED_WORKSPACE=self.action('fingerprint'))
        self.files['other.rs'] = 'edited'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('result', **env)
        del self.files['other.rs']
        self.assertEqual(self.action('result', **env), 'REVISE')
        self.assertIn('Выполнено задач: 0. Не решено: 2.', self.report.read_text())
        self.assertIn('Не решено (DFL-001): Неверный индекс.', self.report.read_text())
        self.assertEqual(json.loads(self.pending.read_text()), [])
        self.files['other.rs'] = 'edited'
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('approved')
        del self.files['other.rs']
        self.pending.write_text('[{}]')
        with self.assertRaisesRegex(ValueError, 'Files changed during review'):
            self.action('approved')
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
