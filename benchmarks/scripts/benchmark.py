#!/usr/bin/env python3
"""Compare direct and DFL coding runs. Without --plan this spends real tokens."""

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import signal
import subprocess
import tempfile
import time

from report import render
from verify import FIXTURE, verify
import verify_feature

ROOT = Path(__file__).resolve().parents[1]
VARIANTS = ('pi', 'pi+dfl', 'codex', 'codex+dfl')
FEATURE_VARIANTS = VARIANTS + ('pi+lite', 'codex+lite')
FIELDS = ('input_tokens', 'output_tokens', 'cache_read_tokens', 'total_tokens', 'cost')
DIRECT = """
Run `python3 -m unittest discover -s tests` first and after each repair.
Stop when tests pass or after three repair attempts. Report the final test result.
"""


FEATURE_DIRECT = """
Analyze the project and plan the changes, implement them, run
`python3 -m unittest discover -s tests`, then review your changes against the
requirements. Fix test failures or review findings and repeat, up to three
implementation attempts. Do not delegate. Report tests and review outcome.
"""


def command(variant, model, root, task='bugfix', codex_yolo=False):
    prompt = (ROOT / f'prompts/{task}.md').read_text(encoding='utf-8')
    direct = prompt + (FEATURE_DIRECT if task == 'feature' else DIRECT)
    if variant == 'pi':
        return ['pi', '--mode', 'json', '--model', model, '--no-session', '-p', '--', direct]
    if variant == 'codex':
        flags = ['--yolo'] if codex_yolo else []
        return ['codex', 'exec', *flags, '--json', '--ephemeral', '--skip-git-repo-check',
                '--model', model, direct]
    adapter = variant.split('+')[0]
    config = root / 'init.dfl'
    model_id = json.dumps(model)
    flags = ' :flags ("--yolo")' if adapter == 'codex' and codex_yolo else ''
    config.write_text(f'(dfl 1)\n(set :adapter "{adapter}" :agent-vars (model "fast"))\n'
                      f'(adapter {adapter}{flags} :models ((fast {model_id}) (smart {model_id})))\n',
                      encoding='utf-8')
    workflow = 'feature-lite' if variant.endswith('+lite') else task
    return ['dfl', 'run', str(ROOT / f'workflows/{workflow}.dfl'), '--config', str(config),
            '--adapter', adapter, f'--{adapter}-command', adapter,
            '--prompt', prompt, '--no-isolate', '--output', 'jsonl',
            '--log-dir', str(root / 'logs')]


def events(data):
    for line in data.split(b'\n'):
        if line.strip():
            event = json.loads(line)
            if not isinstance(event, dict) or 'type' not in event:
                raise ValueError('invalid event')
            yield event


def pi_models(stream):
    for event in stream:
        if event['type'] == 'turn_end':
            message = event['message']
            if message.get('model'):
                provider = message.get('provider')
                yield (provider + '/' if provider else '') + message['model']


def measure(variant, data, root):
    stream = list(events(data))
    usage = []
    models = set()
    calls = 1
    if variant.endswith(('+dfl', '+lite')):
        calls = sum(e['type'] == 'step_start' for e in stream)
        complete = any(e['type'] == 'done' and e['status'] == 'ok' for e in stream)
        for e in stream:
            if e['type'] == 'stats' and e['total_tokens'] > 0:
                usage.append([e[k] for k in FIELDS])
        # Public stats may include only a subset of attempts. Cross-check raw logs.
        attempts = []
        for path in (root / 'logs').glob('*/*-agent.jsonl'):
            if path.resolve().is_relative_to(root) and path.is_file():
                try:
                    attempt, _ = measure(variant.split('+')[0], path.read_bytes(), root)
                except (KeyError, ValueError, TypeError):
                    continue
                if attempt['observed_model']:
                    models.add(attempt['observed_model'])
                if attempt['total_tokens']:
                    attempts.append(attempt)
        if (len(attempts) != calls or len(usage) != 1 or
                sum(a['total_tokens'] for a in attempts) != usage[0][3]):
            usage.clear()
        elif any(a['cost'] is None for a in attempts):
            usage[0][4] = None
    elif variant == 'pi':
        models.update(pi_models(stream))
        complete = bool(stream and stream[0]['type'] == 'session' and
                        stream[-1]['type'] == 'agent_settled' and stream[-1]['aborted'] is False)
        for e in stream:
            if e['type'] != 'turn_end':
                continue
            message = e['message']
            if message.get('stopReason') in ('error', 'aborted'):
                complete = False
            if not message.get('usage'):
                usage.clear()
                break
            u = message['usage']
            counts = [u['input'], u['output'], u.get('cacheRead', 0)]
            total = u.get('totalTokens', sum(counts) + u.get('cacheWrite', 0))
            usage.append([*counts, total, (u.get('cost') or {}).get('total')])
    else:
        complete = False
        for e in stream:
            if e['type'] == 'turn.completed':
                complete = True
                if e.get('model'):
                    models.add(e['model'])
                u = e.get('usage')
                if not u:
                    usage.clear()
                    break
                cached = u.get('cached_input_tokens', 0)
                usage.append([u['input_tokens'] - cached, u['output_tokens'], cached,
                              u['input_tokens'] + u['output_tokens'], None])
            elif e['type'] == 'turn.failed':
                complete = False
    metrics = dict.fromkeys(FIELDS)
    for key, column in zip(FIELDS, zip(*usage)):
        if None not in column:
            metrics[key] = sum(column)
    return dict(metrics, calls=calls, observed_model=', '.join(sorted(models)) or None), complete


def execute(cmd, workspace, timeout):
    with subprocess.Popen(cmd, cwd=workspace, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, start_new_session=True) as process:
        try:
            data, _ = process.communicate(timeout=timeout)
            return process.returncode, data
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
            # Let DFL cancel agents in its child process groups before escalating.
            for sig in (signal.SIGTERM, signal.SIGKILL):
                try:
                    os.killpg(process.pid, sig)
                except ProcessLookupError:
                    break
                try:
                    process.communicate(timeout=10)
                    break
                except subprocess.TimeoutExpired:
                    continue
            process.wait()
            if isinstance(exc, KeyboardInterrupt):
                raise
            return None, b''


def run(variant, model, timeout, task='bugfix', codex_yolo=False):
    fixture, grade = ((verify_feature.FIXTURE, verify_feature.verify) if task == 'feature'
                      else (FIXTURE, verify))
    with tempfile.TemporaryDirectory(prefix='dfl-bench-') as tmp:
        root = Path(tmp).resolve()
        workspace = shutil.copytree(fixture, root / 'task', ignore=shutil.ignore_patterns('__pycache__'))
        cmd = command(variant, model, root, task, codex_yolo)
        start = time.monotonic()
        code, data = execute(cmd, workspace, timeout)
        seconds = round(time.monotonic() - start, 3)
        errors = []
        try:
            metrics, complete = measure(variant, data, root)
        except (ValueError, KeyError, TypeError, OSError):
            metrics = dict.fromkeys((*FIELDS, 'observed_model', 'calls'))
            complete = False
        if code is None:
            errors.append('timeout')
        elif code:
            errors.append(f'exit {code}')
        elif not complete:
            errors.append('invalid or incomplete event stream')
        errors.extend(grade(workspace))
        return dict(metrics, variant=variant, model=model, seconds=seconds,
                    success=not errors, errors=errors)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--task', choices=['bugfix', 'feature'], default='bugfix')
    parser.add_argument('--codex-yolo', action='store_true',
                        help='DANGER: disable approvals and sandboxing for both Codex variants')
    parser.add_argument('--repeat', type=int, default=3)
    parser.add_argument('--seed', type=int, default=42)
    parser.add_argument('--timeout', type=int, default=300, help='seconds per run')
    parser.add_argument('--pi-model', required=True, help='exact provider/model ID')
    parser.add_argument('--codex-model', required=True, help='exact model ID')
    parser.add_argument('--plan', action='store_true', help='print schedule without running anything')
    args = parser.parse_args()
    if args.repeat < 1 or args.timeout < 1:
        parser.error('repeat and timeout must be positive')
    models = {'pi': args.pi_model, 'codex': args.codex_model}
    if any(not m or m.startswith('-') or not m.isprintable() or ' ' in m for m in models.values()):
        parser.error('specify exact model IDs without spaces')
    rng = random.Random(args.seed)
    variants = FEATURE_VARIANTS if args.task == 'feature' else VARIANTS
    schedule = [(i + 1, v) for i in range(args.repeat) for v in rng.sample(variants, len(variants))]
    if not args.plan:
        for name in ('pi', 'codex', 'dfl', 'python3'):
            if not shutil.which(name):
                parser.error(f'{name} not found on PATH')
        results = ROOT / 'results'
        results.mkdir(exist_ok=True)
        out = Path(tempfile.mkdtemp(prefix=time.strftime('%Y%m%d-%H%M%S-'), dir=results))
        print(out, flush=True)
    rows = []
    for index, (block, variant) in enumerate(schedule, 1):
        model = models[variant.split('+')[0]]
        yolo = args.codex_yolo and variant.startswith('codex')
        mode = ' --yolo' if yolo else ''
        print(f'[{index}/{len(schedule)}] {args.task} {variant}{mode} requested={model}', flush=True)
        if args.plan:
            continue
        row = run(variant, model, args.timeout, args.task, yolo)
        row.update(block=block, seed=args.seed, timeout=args.timeout, task=args.task, yolo=yolo)
        rows.append(row)
        with (out / 'runs.jsonl').open('a', encoding='utf-8') as f:
            print(json.dumps(row), file=f)
        print(f"  observed={row['observed_model'] or 'unknown'} {row['seconds']}s "
              f"tokens={row['total_tokens']} {'; '.join(row['errors']) or 'PASS'}", flush=True)
        (out / 'report.md').write_text(render(rows), encoding='utf-8')
    if rows:
        print(render(rows))
        if any(not r['success'] or r['total_tokens'] is None for r in rows):
            raise SystemExit(1)


if __name__ == '__main__':
    main()
