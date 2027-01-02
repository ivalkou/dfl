"""Offline regression tests. Never invoke an agent or workflow."""

import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import benchmark as b
import charts


def stream(*records):
    return b'\n'.join(json.dumps(r).encode() for r in records)


PI = stream({'type': 'session'}, {'type': 'turn_end', 'message': {
    'provider': 'p', 'model': 'm', 'usage': {'input': 6, 'output': 2, 'cacheRead': 4,
                                            'cacheWrite': 1, 'cost': {'total': 0.1}}}},
    {'type': 'agent_settled', 'aborted': False})
CODEX = stream({'type': 'turn.completed', 'usage': {
    'input_tokens': 10, 'cached_input_tokens': 4, 'output_tokens': 3, 'reasoning_output_tokens': 2}})


class Benchmark(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()

    def test_commands(self):
        for variant in b.VARIANTS:
            cmd = b.command(variant, 'example-id', self.root)
            if variant.endswith('+dfl'):
                cfg = cmd[cmd.index('--config') + 1]
                self.assertIn('"example-id"', Path(cfg).read_text())
                subprocess.run(['dfl', 'check', cmd[2], '--config', cfg,
                                '--adapter', variant.split('+')[0]], check=True)
            else:
                self.assertEqual(cmd[cmd.index('--model') + 1], 'example-id')

    def test_feature_permissions(self):
        for variant in b.FEATURE_VARIANTS:
            for opt_in in (False, True):
                cmd = b.command(variant, 'example-id', self.root, 'feature', opt_in)
                self.assertIn('tests/test_new.py', ' '.join(cmd))
                enabled = '--yolo' in cmd
                if '+' in variant:
                    cfg = self.root / 'init.dfl'
                    enabled = '--yolo' in cfg.read_text()
                    name = 'feature-lite.dfl' if variant.endswith('+lite') else 'feature.dfl'
                    self.assertEqual(Path(cmd[2]).name, name)
                    subprocess.run(['dfl', 'check', cmd[2], '--config', cfg,
                                    '--adapter', variant.split('+')[0]], check=True)
                self.assertEqual(enabled, opt_in and variant.startswith('codex'))

    def test_feature_grading(self):
        task = shutil.copytree(b.verify_feature.FIXTURE, self.root / 'task')
        self.assertIn('tests/test_new.py', b.verify_feature.verify(task)[0])
        (task / 'tests/test_new.py').write_text('')
        errors = b.verify_feature.verify(task)
        self.assertIn('Hidden checkout cases failed', errors)
        self.assertTrue(any('passing unittest' in e for e in errors))
        (task / 'README.md').write_text('')
        self.assertIn('Modified protected file', b.verify_feature.verify(task)[0])

    def test_usage(self):
        for adapter, data in [('pi', PI), ('codex', CODEX)]:
            row, ok = b.measure(adapter, data, self.root)
            self.assertTrue(ok)
            self.assertEqual(row['input_tokens'], 6)
            self.assertEqual(row['total_tokens'], 13)
            self.assertEqual(row['observed_model'], 'p/m' if adapter == 'pi' else None)
            logs = self.root / 'logs/run'
            logs.mkdir(parents=True, exist_ok=True)
            (logs / '002-agent.jsonl').write_bytes(data)
            stats = stream({'type': 'step_start'}, dict(row, type='stats'),
                           {'type': 'done', 'status': 'ok'})
            measured, ok = b.measure(adapter + '+dfl', stats, self.root)
            self.assertTrue(ok)
            self.assertEqual(measured, row)
            self.assertEqual(b.measure(adapter + '+lite', stats, self.root), (row, True))
            partial = stream({'type': 'step_start'}) + b'\n' + stats
            self.assertIsNone(b.measure(adapter + '+dfl', partial, self.root)[0]['total_tokens'])

    def test_failure_and_missing_usage(self):
        self.assertFalse(b.measure('pi', PI.replace(b'false', b'true'), self.root)[1])
        self.assertFalse(b.measure('codex', stream({'type': 'turn.failed'}), self.root)[1])
        row, _ = b.measure('codex', stream({'type': 'turn.completed'}), self.root)
        self.assertIsNone(row['total_tokens'])

    def test_report(self):
        row = dict(variant='pi', model='m', observed_model='p/m', seconds=1,
                   total_tokens=100, success=True)
        other = dict(row, variant='pi+dfl', total_tokens=50)
        self.assertIn('-50.0%', b.render([row, other]))
        report = b.render([row, other, dict(other, variant='pi+lite', total_tokens=80)])
        self.assertIn('-20.0%', report)
        self.assertIn('-50.0%', report)
        self.assertIn('Inconsistent model', b.render([row, dict(other, observed_model='a, p/m')]))
        self.assertIn('Requested only', b.render([row, dict(other, observed_model=None)]))
        self.assertIn('150.00', b.render([row, dict(row, success=False, total_tokens=50)]))

    def test_chart_inputs(self):
        rows = [dict(variant=v, model='m', task='feature', success=True, block=i,
                     seconds=5, total_tokens=10, yolo=True)
                for v in ('codex', 'codex+dfl', 'codex+lite') for i in range(3)]
        path = self.root / 'samples.jsonl'

        def load(**changes):
            path.write_bytes(stream(*rows[:-1], dict(rows[-1], **changes)))
            return charts.load(path, 'feature', ['codex'], charts.FEATURE)

        self.assertIn('Feature Codex', load())
        for change in (dict(block=1), dict(success=False), dict(model='n'), dict(yolo=False)):
            with self.assertRaises(ValueError):
                load(**change)
        for change in (dict(task='bugfix'), dict(yolo=False)):
            with self.assertRaises(ValueError):
                b.render(rows + [dict(rows[-1], **change)])

    def test_grading(self):
        task = shutil.copytree(b.FIXTURE, self.root / 'task')
        self.assertIn('Visible unittest suite failed', b.verify(task))
        impl = task / 'availability.py'
        impl.write_text(impl.read_text().replace('left < start', 'right <= start')
                        .replace('cursor = right', 'cursor = max(cursor, right)')
                        .replace('end - cursor > ', 'end - cursor >= '))
        self.assertEqual(b.verify(task), [])
        (task / 'tests/test_availability.py').write_text('')
        self.assertIn('Modified protected file', b.verify(task)[0])


if __name__ == '__main__':
    unittest.main()
