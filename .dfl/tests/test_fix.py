"""Run with python3 -B .dfl/tests/test_fix.py. Only temporary Git fixtures are edited."""

import json
from pathlib import Path
import unittest

import test_audit as audit


# Implement only the JSONL records used by the two DFL adapters.
MOCK = '''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
if 'mcp' in sys.argv:
    print('[]')
    sys.exit()
prompt = os.environ['DFL_AGENT_PROMPT']
answer = 'PASS: Проверено на примере.'
if os.environ['DFL_AGENT_NAME'] == 'reporter':
    answer = Path('fixture.json').read_text()
elif 'Review the combined result' in prompt and 'Previous format error: Expected' not in prompt:
    answer = 'PASS:'
elif '"tasks":[' in prompt:
    tasks = [dict(ids=[key], title='Задача', cause='Причина', solution='Решение',
                  acceptance='Условие') for key in ['DFL-001', 'DFL-002']]
    if 'Previous validation error: Missing IDs' not in prompt:
        tasks.pop()
    answer = json.dumps(dict(tasks=tasks, excluded=[]))
elif 'Implement only' in prompt:
    with open('changes.txt', 'a') as out:
        print('edit', file=out)
elif 'Review the current implementation' in prompt:
    answer = 'PASS: Цикл завершался после первой строки. | Чтение продолжается до конца файла.'
    if Path('changes.txt').read_text().count('edit') == 1:
        answer = 'REVISE: Исправьте ошибку.'
if '--output-last-message' in sys.argv:
    sys.stdin.read()
    Path(sys.argv[sys.argv.index('--output-last-message') + 1]).write_text(answer)
    print(json.dumps(dict(type='thread.started', thread_id='mock')))
    print(json.dumps(dict(type='turn.started')))
    print(json.dumps(dict(type='turn.completed', usage=dict(input_tokens=1, cached_input_tokens=0, output_tokens=1))))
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
        self.audit = ['run', audit.LIB.parent / 'audit.dfl', *options, '--no-isolate']
        self.cli(*self.audit, code=0)
        self.start = ['run', audit.LIB.parent / 'fix.dfl', *options, '--no-auto-apply']

    def cli(self, *args, code=3):
        res = self.command('dfl', *args, '--output', 'jsonl', check=False)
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
        self.assertIn('### DFL-001 — Задача', summary)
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
            self.command('dfl', 'apply', original)
            self.cli(*self.start, '--isolate', code=0)
            self.command('dfl', 'rollback', original)
            self.cli(*self.start, '--isolate')
            self.gate('reject', code=4)

    def test_pi(self):
        self.exercise('pi')

    def test_codex(self):
        self.exercise('codex')

    def test_direct_refused_and_rejection_does_not_publish(self):
        self.prepare('pi')
        self.cli(*self.start, '--no-isolate', code=1)
        self.cli(*self.start, '--isolate')
        self.gate('reject', code=4)
        self.assertFalse((self.root / 'changes.txt').exists())


if __name__ == '__main__':
    unittest.main()
