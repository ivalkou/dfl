"""Run with python3 -B .dfl/tests/scripts/test_fix.py. Only temporary Git fixtures are edited."""

import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

import test_audit as audit
import decisions
import fix


# Implement only the JSONL records used by the two DFL adapters.
MOCK = '''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
if 'mcp' in sys.argv:
    print('[]')
    sys.exit()
prompt = os.environ['DFL_AGENT_PROMPT']
answer = 'PASS: Проверено на примере.'
artifacts = Path(os.environ['DFL_ARTIFACTS_DIR'])
combined = 'Previous format error:' in prompt and 'User feedback:' in prompt
if 'User feedback: round-' in prompt:
    artifacts = Path(os.environ['DFL_ARTIFACTS_DIR'])
    request = prompt.split('User feedback: ')[1].splitlines()[0]
    assert 'user-feedback.json' in prompt and 'superseded' in prompt and 'decisions.md' in prompt
    assert json.loads((artifacts / 'user-feedback.json').read_text()) == [
        f'round-{i}' for i in range(1, int(request.split('-')[1]) + 1)]
    with (artifacts / 'calls.log').open('a') as log:
        print(os.environ['DFL_AGENT_NAME'], file=log)
if os.environ['DFL_AGENT_NAME'] == 'reporter':
    answer = Path('fixture.json').read_text()
elif 'Recheck history:' in prompt:
    resolved = 'manual fix' in Path('source.txt').read_text()
    answer = json.dumps([dict(id=key, status='RESOLVED' if resolved else 'OPEN', location='source.txt:2',
                              evidence='Прочитаны обе строки.' if resolved else 'Цикл заканчивается после первого чтения.')
                         for key in ['DFL-001', 'DFL-002']])
elif "Address the user's requested changes" in prompt:
    assert os.environ['DFL_AGENT_NAME'] == 'engineer'
    assert not Path(os.environ['DFL_ARTIFACTS_DIR'], 'repairs.pending').exists()
    if 'User feedback: round-' in prompt:
        Path(request + '.txt').write_text('draft')
        Path(request + '-user.txt').write_text('user only')
        answer = 'Добавлен файл: ' + request
    else:
        assert 'decisions.md' in prompt and 'DFL-001' in (artifacts / 'decisions.md').read_text()
        assert 'User feedback: ignore ' not in prompt
        answer = 'Проверены решения пользователя.'
elif 'User feedback: round-' in prompt:
    path = Path(request + '.txt')
    if combined:
        assert os.environ['DFL_AGENT_NAME'] == 'analyst'
        answer = ('REVISE: {"GENERAL":"Исправьте черновик."}' if path.read_text() == 'draft'
                  else 'PASS: Проверен файл ' + request)
    else:
        assert 'Correct only outstanding final review defects' in prompt
        assert ('Исправьте черновик.' in prompt or 'BUILD: Verification failed:' in prompt)
        path.write_text('final')
        answer = 'Исправлен файл ' + request
elif 'Correct only outstanding final review defects' in prompt:
    Path('final.txt').write_text('corrected')
    answer = 'Исправлена итоговая ошибка.'
elif combined and Path('case-final').exists() and not Path('final.txt').exists():
    answer = 'REVISE: {"DFL-001":"Исправьте итоговую ошибку."}'
elif combined and Path('case-general').exists():
    answer = 'REVISE: {"GENERAL":"Остались посторонние правки.","DFL-001":"Нет теста."}'
elif combined and Path('case-partial').exists():
    rounds = json.loads((artifacts / 'final-rounds.json').read_text())
    answer = ('REVISE: {"DFL-002":"В отличие от DFL-001, отсутствует тест."}' if len(rounds) == 3
              else 'REVISE: {"DFL-001":"Ошибка разбора."}')
elif combined and 'Previous format error: Expected' not in prompt:
    answer = 'PASS:'
elif '"tasks":[' in prompt:
    tasks = [dict(ids=[key], depends=[], title='Задача', cause='Причина', solution='Решение',
                  acceptance='Условие') for key in ['DFL-001', 'DFL-002']]
    if Path('case-mixed').exists():
        ids = [key for key in ['DFL-001', 'DFL-002'] if key in (artifacts / 'audit.md').read_text()]
        tasks = [dict(tasks[0], ids=ids)]
    if Path('case-skip').exists():
        tasks[1]['depends'] = ['DFL-001']
        tasks.append(dict(tasks[0], ids=['DFL-003']))
    if 'Previous validation error: Missing IDs' not in prompt:
        tasks.pop()
    answer = json.dumps(dict(tasks=tasks, excluded=[]))
elif 'Three reviews failed' in prompt:
    assert os.environ['DFL_AGENT_NAME'] == 'analyst'
    assert 'attempts.json' in prompt and 'architecture' in prompt
    assert len(json.loads((artifacts / 'attempts.json').read_text())['attempts']) == 3
    answer = 'Измените подход.'
elif 'Implement only' in prompt:
    if Path('case-skip').exists():
        assert 'attempts.json' in prompt
        log = json.loads((artifacts / 'attempts.json').read_text())
        if 'DFL-001' in log['issues']:
            if not log['attempts']:
                (artifacts / 'first-attempt.json').write_text(json.dumps(log))
            answer = 'Попытка ' + str(len(log['attempts']) + 1)
    with open('changes.txt', 'a') as out:
        print('edit', file=out)
elif 'Review the current implementation' in prompt:
    answer = 'PASS: Цикл завершался после первой строки. | Чтение продолжается до конца файла.'
    if Path('case-skip').exists():
        log = json.loads((artifacts / 'attempts.json').read_text())
        if 'DFL-001' in log['issues'] and (not log['previous'] or not log['attempts']):
            errors = ['Чтение', 'Запись', 'Закрытие', 'Поиск', 'Сортировка', 'Удаление']
            answer = 'REVISE: ' + errors[len(log['attempts'])]
    elif Path('changes.txt').read_text().count('edit') == 1:
        answer = 'REVISE: Исправьте ошибку.'
if 'app-server' in sys.argv:
    def respond(method, result):
        request = json.loads(input())
        assert request['method'] == method
        print(json.dumps(dict(id=request['id'], result=result)), flush=True)

    thread = '00000000-0000-4000-8000-000000000001'
    respond('initialize', {})
    assert json.loads(input())['method'] == 'initialized'
    respond('thread/start', dict(thread=dict(id=thread)))
    respond('turn/start', dict(turn=dict(id='t', status='inProgress')))
    item = dict(id='a', type='agentMessage', text=answer)
    print(json.dumps(dict(method='item/completed', params=dict(threadId=thread, turnId='t', item=item))))
    turn = dict(id='t', status='completed')
    print(json.dumps(dict(method='turn/completed', params=dict(threadId=thread, turn=turn))), flush=True)
else:
    print(json.dumps(dict(type='session', version=3, id='mock', cwd=os.getcwd())))
    msg = dict(role='assistant', content=[dict(type='text', text=answer)], stopReason='stop')
    print(json.dumps(dict(type='message_end', message=msg)))
    print(json.dumps(dict(type='agent_end', messages=[msg], willRetry=False)))
    print(json.dumps(dict(type='agent_settled', aborted=False)))
'''


class FixTest(unittest.TestCase):
    setUp = audit.AuditTest.setUp
    command = audit.AuditTest.command

    def prepare(self, adapter):
        mock = self.root / 'mock'
        mock.write_text(MOCK)
        mock.chmod(0o755)
        self.env['CODEX_HOME'] = str(self.root / 'codex-home')
        Path(self.env['CODEX_HOME']).mkdir()
        (self.root / 'init.dfl').write_text('(dfl 1)\n')
        (self.root / '.gitignore').write_text('.dfl/reports/\n.dfl/runs/\ntarget/\n')
        (self.root / 'AGENTS.md').write_text('Test fixture.')
        (self.root / 'Cargo.toml').write_text('[package]\nname="demo"\nversion="0.1.0"\n')
        (self.root / 'src').mkdir()
        (self.root / 'src/main.rs').write_text('fn main() {}\n')
        (self.root / 'Makefile').write_text('verify:\n\t@test -f changes.txt\n')
        for name in ['tests', 'examples', 'editors', 'docs']:
            (self.root / name).mkdir()
        for name in ['language.md', 'runtime.md']:
            (self.root / 'docs' / name).write_text('Test fixture.')
        other = dict(audit.FINDING, title='Сбой при закрытии файла')
        (self.root / 'fixture.json').write_text(json.dumps([audit.FINDING, other]))
        options = ['--config', 'init.dfl', '--adapter', adapter, f'--{adapter}-command', mock]
        self.audit = ['run', audit.WORKFLOWS / 'audit.dfl', *options, '--no-isolate']
        self.cli(*self.audit, code=0)
        self.start = ['run', audit.WORKFLOWS / 'fix.dfl', *options, '--no-auto-apply']

    def cli(self, *args, code=3):
        res = self.command('dfl', *args, '--output', 'jsonl', check=False)
        if list(args) == self.audit and code == 0:
            self.assertEqual(res.returncode, 3, (res.stdout + res.stderr)[-1800:])
            request, = [e for e in map(json.loads, res.stdout.splitlines()) if e['type'] == 'gate_pending']
            self.assertEqual(request['gate'], 'review')
            return self.cli('gate', request['run_id'], 'approve', '--request', request['request_id'], code=0)
        self.assertEqual(res.returncode, code, (res.stdout + res.stderr)[-1800:])
        if code == 3:
            request, = [e for e in map(json.loads, res.stdout.splitlines())
                        if e['type'] == 'gate_pending']
            self.run_dir = self.root / '.dfl/runs' / request['run_id']
            self.assertEqual(request['gate'], 'finish')
            self.rid = request['request_id']

    def gate(self, *action, code=3):
        self.cli('gate', self.run_dir.name, *action, '--request', self.rid, code=code)

    def exercise(self, adapter):
        self.prepare(adapter)
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        self.assertEqual((artifacts / 'audit.md').read_bytes(), self.report.read_bytes())
        self.assertEqual((self.run_dir / 'workspace/changes.txt').read_text().count('edit'), 3)
        summary = (artifacts / 'fix-result.md').read_text()
        self.assertIn('Выполнено задач: 2', summary)
        self.assertIn('### DFL-001 — ' + audit.FINDING['title'], summary)
        self.assertIn('- Причина: Цикл завершался после первой строки.', summary)
        self.assertIn('- Решение: Чтение продолжается до конца файла.', summary)
        self.assertNotIn('PASS:', summary)
        self.assertNotIn('Критерии приёмки', summary)
        self.gate('approve', code=0)
        self.assertFalse((self.root / 'changes.txt').exists())
        if adapter == 'pi':
            original = self.run_dir.name
            self.cli(*self.audit, code=0)
            self.assertIn('Всего проблем: 0', self.report.read_text())
            self.assertEqual(self.history.read_text().count('- Статус: OPEN'), 2)
            self.command('dfl', 'apply', original)
            # The intervening OPEN recheck supersedes the original receipts
            # even after publication makes their file hashes match.
            self.cli(*self.start, '--isolate')
            self.assertEqual((self.run_dir / 'artifacts/audit.md').read_bytes(), self.history.read_bytes())
            self.gate('reject', code=4)
            # Manually remove the published repair and check the queue again.
            (self.root / 'changes.txt').unlink()
            self.cli(*self.start, '--isolate')
            self.assertEqual((self.run_dir / 'artifacts/audit.md').read_bytes(), self.history.read_bytes())
            self.gate('reject', code=4)

    def test_manual_resolution_and_reopening_with_matching_published_files(self):
        self.prepare('pi')
        source = self.root / 'source.txt'
        original = source.read_bytes()
        start = [*self.start, '--isolate']
        self.cli(*start)
        self.gate('approve', code=0)
        self.command('dfl', 'apply', self.run_dir.name)
        self.cli(*start, code=0)

        # Changing a cited file invalidates the receipts. Only the audit's
        # resolution should keep these findings out of the repair queue.
        source.write_text('first\nmanual fix\n')
        self.cli(*self.audit, code=0)
        self.assertEqual(self.history.read_text().count('- Статус: RESOLVED'), 2)
        self.cli(*start, code=0)

        # Restore the exact post-image covered by the original receipts.
        source.write_bytes(original)
        self.cli(*self.audit, code=0)
        self.cli(*start)
        snapshot = (self.run_dir / 'artifacts/audit.md').read_text()
        self.assertEqual(snapshot.count('- Статус: REOPENED'), 2)
        self.assertEqual(snapshot.count('- Повторных открытий: 1'), 2)
        self.gate('reject', code=4)

    def test_prompt_selects_report_through_approval_and_publication(self):
        self.prepare('pi')
        selected = self.report.with_name('tui-audit.md')
        text = self.report.read_text().replace(audit.FINDING['title'], 'Ошибка интерфейса')
        selected.write_text(text)
        self.assertNotEqual(text, self.history.read_text())
        self.assertNotEqual(text, self.report.read_text())
        reports = {path: path.read_bytes() for path in (selected, self.history, self.report)}
        start = [*self.start, '--isolate', '--prompt', selected.name]
        self.cli(*start)
        artifacts = self.run_dir / 'artifacts'
        self.assertEqual((artifacts / 'audit.md').read_text(), text)
        self.assertIn('Выполнено задач: 2', (artifacts / 'fix-result.md').read_text())
        self.gate('approve', code=0)
        self.command('dfl', 'apply', self.run_dir.name)
        self.cli(*start, code=0)
        for path, original in reports.items():
            self.assertEqual(path.read_bytes(), original)

    def test_changed_selected_report_blocks_approval(self):
        self.prepare('pi')
        selected = self.report.with_name('tui-audit.md')
        selected.write_bytes(self.report.read_bytes())
        self.cli(*self.start, '--isolate', '--prompt', selected.name)
        selected.write_text(selected.read_text().replace(audit.FINDING['title'], 'Ошибка интерфейса'))
        self.gate('approve', code=1)
        self.assertFalse((self.run_dir / 'artifacts/repairs.json').exists())

    def test_prompt_rejects_invalid_reports_without_falling_back(self):
        self.prepare('pi')
        reports = self.report.parent
        valid = self.report.read_bytes()
        (reports.parent / 'outside.md').write_bytes(valid)
        (reports / 'sub').mkdir()
        (reports / 'sub/nested.md').write_bytes(valid)
        (reports / 'link.md').symlink_to(self.report.name)
        (reports / 'folder.md').mkdir()
        (reports / 'wrong.txt').write_bytes(valid)
        (reports / 'malformed.md').write_text('# Not a standard audit\n')
        (reports / 'invalid.md').write_bytes(b'\xff')
        for name in ('../outside.md', 'sub/nested.md', str(self.report), 'link.md',
                     'folder.md', 'wrong.txt', 'missing.md', 'malformed.md', 'invalid.md'):
            with self.subTest(name=name):
                self.cli(*self.start, '--isolate', '--prompt', name, code=1)

    def test_final_correction_reaches_gate_and_receipts(self):
        self.prepare('pi')
        (self.root / 'case-final').touch()
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        rounds = json.loads((artifacts / 'final-rounds.json').read_text())
        self.assertEqual(len(rounds), 1)
        self.assertEqual(list(rounds[0]['files']), ['final.txt'])
        self.assertIn('Исправлена итоговая ошибка.', (artifacts / 'fix-result.md').read_text())
        self.assertFalse((artifacts / 'repairs.json').exists())
        self.gate('approve', code=0)
        self.assertIn('final.txt', json.loads((artifacts / 'repairs.json').read_text())[0]['files'])

    def test_general_revise_exhaustion_blocks_partial_approval(self):
        self.prepare('pi')
        (self.root / 'case-general').touch()
        self.cli(*self.start, '--isolate', code=1)
        result, = (self.root / '.dfl/runs').glob('*/artifacts/fix-result.md')
        self.assertIn('Остались посторонние правки.', result.read_text())
        self.assertEqual(len(json.loads((result.parent / 'final-rounds.json').read_text())), 3)
        self.assertFalse((result.parent / 'repairs.pending').exists())
        self.assertFalse((result.parent / 'repairs.json').exists())

    def test_final_revise_keeps_edits_and_retries_only_last_unresolved_id(self):
        self.prepare('pi')
        (self.root / 'case-partial').touch()
        (self.root / 'case-mixed').touch()
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        self.assertEqual(len(json.loads((artifacts / 'final-rounds.json').read_text())), 3)
        self.assertEqual((self.run_dir / 'workspace/final.txt').read_text(), 'corrected')
        summary = (artifacts / 'fix-result.md').read_text()
        self.assertIn('Выполнено задач: 0. Не решено: 1.', summary)
        self.assertIn('Не решено (DFL-002): В отличие от DFL-001, отсутствует тест.', summary)
        self.assertNotIn('Ошибка разбора', summary)
        self.assertNotIn('Проверки пройдены.', summary)
        self.assertFalse((artifacts / 'repairs.json').exists())
        self.gate('approve', code=0)
        receipt, = json.loads((artifacts / 'repairs.json').read_text())
        self.assertEqual(list(receipt['issues']), ['DFL-001'])
        self.command('dfl', 'apply', self.run_dir.name)
        (self.root / 'case-partial').unlink()
        self.cli(*self.start, '--isolate')
        snapshot = (self.run_dir / 'artifacts/audit.md').read_text()
        self.assertEqual(list(audit.records(snapshot)), ['DFL-002'])
        self.gate('reject', code=4)

    def test_feedback_after_exhaustion_can_resolve_the_previous_objection(self):
        self.prepare('pi')
        (self.root / 'case-partial').touch()
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        self.assertIn('Выполнено задач: 1. Не решено: 1.', (artifacts / 'fix-result.md').read_text())
        self.gate('revise', 'round-1')
        self.assertEqual(len(json.loads((artifacts / 'final-rounds.json').read_text())), 1)
        self.assertIn('Выполнено задач: 2. Не решено: 0.', (artifacts / 'fix-result.md').read_text())
        self.gate('approve', code=0)
        self.assertEqual(len(json.loads((artifacts / 'repairs.json').read_text())), 2)

    def test_four_user_revisions_get_fresh_reviews_and_cumulative_receipts(self):
        self.prepare('pi')
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        for number in range(1, 5):
            previous = self.rid
            request = f'round-{number}'
            self.gate('revise', request)
            self.assertNotEqual(self.rid, previous)
            self.assertFalse((artifacts / 'repairs.json').exists())
            summary = (artifacts / 'fix-result.md').read_text()
            self.assertIn('Запрос пользователя: ' + request, summary)
            self.assertIn('Исправлен файл ' + request, summary)
            self.assertIn('Проверен файл ' + request, summary)
            correction, = json.loads((artifacts / 'final-rounds.json').read_text())
            self.assertEqual(correction['correction'], 'Исправлен файл ' + request)
            self.assertEqual(list(correction['files']), [request + '.txt'])
            self.assertEqual((artifacts / 'calls.log').read_text().splitlines(),
                             ['engineer', 'analyst', 'engineer', 'analyst'] * number)
        pending = (artifacts / 'repairs.pending').read_bytes()
        self.gate('approve', code=0)
        self.assertEqual((artifacts / 'repairs.json').read_bytes(), pending)
        receipts = json.loads(pending)
        self.assertEqual(len(receipts), 2)
        for receipt in receipts:
            for i in range(1, 5):
                self.assertIn(f'round-{i}.txt', receipt['files'])
                self.assertIn(f'round-{i}-user.txt', receipt['files'])
        self.command('dfl', 'apply', self.run_dir.name)
        self.cli(*self.start, '--isolate', code=0)

    def test_gate_rejects_resolved_and_receipted_findings(self):
        self.prepare('pi')
        (self.root / 'case-mixed').touch()
        report = self.history.read_text()
        first, second = audit.records(report).values()
        first.update(status='RESOLVED', checks=1, check_location='source.txt:1',
                     check_evidence='Исправлено вручную.')
        third = dict(second, id='DFL-003', title='Уже опубликовано')
        groups = [[] for _ in fix.audit.LEVELS]
        groups[2] = [first, second, third]
        self.history.write_text(fix.audit.render(groups, report))
        folder = self.root / '.dfl/runs/old/artifacts'
        folder.mkdir(parents=True)
        (folder / 'repairs.json').write_text(json.dumps([
            dict(files={'deleted.txt': None}, issues={'DFL-003': fix.issue_digest(third)})]))
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        summary = artifacts / 'fix-result.md'
        reviewed = summary.read_text()
        self.assertEqual(list(audit.records((artifacts / 'audit.md').read_text())), ['DFL-002'])
        for key in ('DFL-001', 'DFL-003'):
            self.gate('revise', f'ignore DFL-002\ndefer {key}')
            self.assertIn(key, summary.read_text().split('## Что изменилось')[0])
            self.assertEqual(summary.read_text().count('Ошибка в решениях'), 1)
            self.assertFalse((artifacts / 'user-feedback.json').exists())
        self.gate('approve', code=0)
        self.assertEqual(summary.read_text(), reviewed)
        self.assertFalse(decisions.load(self.report.parent))

    def test_mixed_task_decisions_are_staged_until_approval(self):
        self.prepare('pi')
        (self.root / 'case-mixed').touch()
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        guidance = artifacts / 'decisions.md'
        initial = guidance.read_text()
        summary = artifacts / 'fix-result.md'
        self.assertIn('DFL-001 — ' + audit.FINDING['title'], summary.read_text())
        self.assertIn('DFL-002 — Сбой при закрытии файла', summary.read_text())
        self.gate('revise', 'ignore DFL-001\ndefer DFL-999\nround-1')
        self.assertIn('DFL-999', summary.read_text())
        self.assertEqual(guidance.read_text(), initial)
        self.assertFalse((artifacts / 'user-feedback.json').exists())
        self.gate('revise', 'ignore DFL-001 Не требуется\nround-1')
        self.assertIn('DFL-001: ignore', guidance.read_text())
        self.assertIn('Не требуется', summary.read_text())
        self.assertNotIn('DFL-999', summary.read_text())
        self.assertIn('### DFL-002 — Сбой при закрытии файла', summary.read_text())
        self.assertIn('DFL-001 — ' + audit.FINDING['title'], summary.read_text())
        self.assertNotIn('Цикл завершался', summary.read_text())
        self.assertNotIn('Чтение продолжается', summary.read_text())
        self.assertFalse(decisions.load(self.report.parent))
        self.gate('revise', 'defer DFL-001 До выпуска')
        self.assertIn('До выпуска', summary.read_text())
        self.assertFalse(decisions.load(self.report.parent))
        self.gate('approve', code=0)
        receipt, = json.loads((artifacts / 'repairs.json').read_text())
        self.assertEqual(list(receipt['issues']), ['DFL-002'])
        registry = decisions.load(self.report.parent)
        self.assertEqual(registry['audit.md']['DFL-001']['action'], 'defer')
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        self.assertNotIn('DFL-001', (artifacts / 'audit.md').read_text())
        self.gate('revise', 'unignore DFL-001')
        self.assertIn('следующем запуске', (artifacts / 'fix-result.md').read_text())
        self.assertEqual(decisions.load(self.report.parent), registry)
        self.gate('approve', code=0)
        self.assertFalse(decisions.load(self.report.parent))
        self.cli(*self.start, '--isolate')
        self.assertIn('DFL-001', (self.run_dir / 'artifacts/audit.md').read_text())
        self.gate('revise', 'ignore DFL-001\ndefer DFL-002')
        self.assertEqual(json.loads((self.run_dir / 'artifacts/repairs.pending').read_text()), [])
        self.assertIn('Нет задач для исправления', (self.run_dir / 'artifacts/fix-result.md').read_text())
        self.gate('reject', code=4)
        self.assertFalse(decisions.load(self.report.parent))

    def test_approval_rejects_concurrent_decisions_without_receipts(self):
        self.prepare('pi')
        self.cli(*self.start, '--isolate')
        self.gate('revise', 'ignore DFL-001')
        items = audit.records(self.history.read_text())
        edits, _ = decisions.parse('defer DFL-002', items)
        concurrent = decisions.update({}, self.history.name, items, edits)
        with decisions.lock(self.report.parent):
            decisions.save(self.report.parent, {}, concurrent)
        self.gate('approve', code=1)
        self.assertEqual(decisions.load(self.report.parent), concurrent)
        self.assertFalse((self.run_dir / 'artifacts/repairs.json').exists())

    def test_revision_build_exhaustion_does_not_reopen_gate_or_stage_receipts(self):
        self.prepare('pi')
        (self.root / 'Makefile').write_text('verify:\n\t@test ! -f round-1.txt\n')
        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        self.gate('revise', 'round-1', code=1)
        self.assertEqual((artifacts / 'calls.log').read_text().splitlines(), ['engineer'] * 4)
        rounds = json.loads((artifacts / 'final-rounds.json').read_text())
        self.assertEqual([list(r['files']) for r in rounds], [['round-1.txt'], [], []])
        for entry in rounds:
            self.assertIn('BUILD: Verification failed:', entry['reason'])
        self.assertIn('BUILD: Verification failed:', (artifacts / 'fix-result.md').read_text())
        self.assertFalse((artifacts / 'repairs.pending').exists())
        self.assertFalse((artifacts / 'repairs.json').exists())

    def test_pi(self):
        self.exercise('pi')

    def test_independent_budgets_and_repeated_diagnostics(self):
        previous = ''
        for attempt in range(1, 6):
            for failure in (f'BUILD: test parser ... FAILED\n{attempt}s', 'Review: REVISE: Ошибка.'):
                previous = self.command(sys.executable, audit.LIB / 'fix.py', 'retry',
                                        PREVIOUS=previous, FAILURE=failure).stdout.strip()
                self.assertTrue(previous.startswith('RETHINK:' if attempt == 3 else 'RETRY:'))
        for error, kind in [('BUILD: failed', 'build'), ('REVISE: failed', 'review')]:
            self.assertEqual(self.command(sys.executable, audit.LIB / 'fix.py', 'retry',
                                          PREVIOUS=previous, FAILURE=error).stdout.strip(), 'STOP:' + kind)

    def test_distinct_builds_do_not_trigger_review_rethink(self):
        previous = ''
        for index, name in enumerate(('read', 'write', 'close', 'seek', 'open'), 1):
            previous = fix.retry(previous, f'BUILD: failed\ntest {name} ... FAILED')
            self.assertTrue(previous.startswith('RETRY:'))
            previous = fix.retry(previous, f'Review: REVISE: {name}')
            self.assertTrue(previous.startswith('RETHINK:' if index == 3 else 'RETRY:'))
        self.assertEqual(fix.retry(previous, 'BUILD: another'), 'STOP:build')
        self.assertEqual(fix.retry(previous, 'Review: REVISE: another'), 'STOP:review')

    def test_build_attempt_replay_and_invalid_history(self):
        run = self.root / '.dfl/runs/first'
        artifacts = run / 'artifacts'
        artifacts.mkdir(parents=True)
        (run / 'workspace').mkdir()
        self.assertEqual(audit.AuditTest.render(self, [audit.FINDING]), 'OK')
        self.report.parent.mkdir(exist_ok=True)
        self.report.write_bytes(self.draft.read_bytes())

        def action(name, **env):
            return self.command(sys.executable, audit.LIB / 'fix.py', name, DFL_RUN_DIR=str(run),
                                DFL_ARTIFACTS_DIR=str(artifacts), **env).stdout.strip()

        task = dict(ids=['DFL-001'], depends=[], title='Ошибка', cause='Причина',
                    solution='Решение', acceptance='Условие')
        with patch.object(self, 'root', run / 'workspace'):
            self.command('git', 'init', '-q')
            self.assertEqual(action('init'), 'READY')
            self.assertEqual(action('plan', PLAN=json.dumps(dict(tasks=[task], excluded=[]))), 'OK')
            self.assertEqual(json.loads(action('tasks')), ['DFL-001'])
            self.assertEqual(action('prepare', TASK_ID='DFL-001'), 'TASK')
            budget = ''
            for i, error in enumerate(('read', 'write', 'close', 'seek', 'open', 'flush')):
                failure = f'BUILD: failed\ntest {error} ... FAILED'
                budget = fix.retry(budget, failure)
                env = dict(PRIOR_ATTEMPT=str(i) if i else '', IMPLEMENTATION=error,
                           FAILURE=failure, STRATEGY='', BUDGET=budget)
                for _ in range(2):
                    self.assertEqual(action('attempt', **env), str(i + 1))
        archive, = artifacts.glob('repair-history-*.json')
        data = json.loads(archive.read_text())
        self.assertEqual(data['reason'], 'STOP:build')
        self.assertEqual(len(data['attempts']), 6)
        report, issues = data['report'], data['issues']
        other = run.parent / 'second/artifacts'
        other.mkdir(parents=True)
        self.assertIsNone(fix.previous_history(artifacts, report, issues))
        self.assertEqual(fix.previous_history(other, report, issues)['attempts'], data['attempts'])
        archive.write_text('{')
        self.assertIsNone(fix.previous_history(other, report, issues))
        del data['digest']
        self.assertNotIn('checkpoint', data)
        for checkpoint in (None, 42):
            legacy = dict(data, checkpoint=checkpoint)
            legacy['digest'] = fix.audit.digest(legacy)
            archive.write_text(json.dumps(legacy))
            self.assertEqual(fix.previous_history(other, report, issues), data)
        for change in (dict(report='other.md'), dict(issues={'DFL-001': 'stale'}),
                       dict(run_id='other'), dict(reason='STOP:review'), dict(checkpoint=-1),
                       dict(checkpoint=True), dict(attempts=data['attempts'][:-1]),
                       dict(reason='STOP:review', attempts=[dict(a, verdict='PASS') for a in data['attempts']]),
                       dict(digest='damaged')):
            with self.subTest(change=change):
                invalid = dict(data, **change)
                invalid.setdefault('digest', fix.audit.digest(invalid))
                archive.write_text(json.dumps(invalid))
                self.assertIsNone(fix.previous_history(other, report, issues))

    def test_exhaustion_restores_then_skips_dependents(self):
        self.prepare('pi')
        (self.root / 'case-skip').touch()
        (self.root / 'Makefile').write_text('verify:\n\t@test -f src/main.rs\n')
        (self.root / 'fixture.json').write_text(json.dumps([dict(audit.FINDING, title='Третья ошибка')]))
        self.cli(*self.audit, code=0)
        self.cli(*self.start, '--isolate')
        self.assertEqual((self.run_dir / 'workspace/changes.txt').read_text(), 'edit\n')
        artifacts = self.run_dir / 'artifacts'
        report = (artifacts / 'fix-result.md').read_text()
        self.assertIn('Выполнено задач: 1. Не решено: 2.', report)
        self.assertIn('Исчерпаны попытки пройти ревью', report)
        self.assertIn('Не выполнены зависимости: DFL-001', report)
        self.gate('approve', code=0)
        entries = json.loads((artifacts / 'repairs.json').read_text())
        self.assertEqual([list(entry['issues']) for entry in entries], [['DFL-003']])

        archive, = artifacts.glob('repair-history-*.json')
        data = json.loads(archive.read_text())
        self.assertEqual(data.pop('digest'), fix.audit.digest(data))
        self.assertEqual(data['run_id'], self.run_dir.name)
        self.assertEqual(data['reason'], 'STOP:review')
        self.assertEqual(list(data['issues']), ['DFL-001'])
        attempts = data['attempts']
        self.assertEqual([a['implementation'] for a in attempts], [f'Попытка {i}' for i in range(1, 7)])
        self.assertEqual(len({a['verdict'] for a in attempts}), 6)
        self.assertEqual([a['strategy'] for a in attempts], [''] * 3 + ['Измените подход.'] * 3)
        self.assertNotIn('checkpoint', data)
        self.assertNotIn('контрольная точка', report)
        self.assertIn(f'История: {archive.name}. Запуск {self.run_dir.name}.', report)

        self.cli(*self.start, '--isolate')
        artifacts = self.run_dir / 'artifacts'
        first = json.loads((artifacts / 'first-attempt.json').read_text())
        self.assertEqual(first, dict(issues=data['issues'], previous=data, attempts=[]))
        self.assertEqual((self.run_dir / 'workspace/changes.txt').read_text(), 'edit\n' * 4)
        self.assertIsNone(json.loads((artifacts / 'attempts.json').read_text())['previous'])
        self.assertFalse(list(artifacts.glob('repair-history-*.json')))
        self.gate('reject', code=4)

    def test_codex(self):
        self.exercise('codex')

    def test_direct_refused_and_rejection_does_not_publish(self):
        self.prepare('pi')
        self.cli(*self.start, '--no-isolate', code=1)
        self.history.unlink()
        self.cli(*self.start)
        self.assertEqual((self.run_dir / 'artifacts/audit.md').read_bytes(), self.report.read_bytes())
        self.gate('reject', code=4)
        self.assertFalse((self.root / 'changes.txt').exists())


if __name__ == '__main__':
    unittest.main()
