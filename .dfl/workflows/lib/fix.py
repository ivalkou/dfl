"""Validate a DFL audit and track a sequential repair plan in run artifacts."""

import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
import audit
from audit import write
STATUSES = {'RESOLVED': 'Уже исправлено', 'DUPLICATE': 'Дубликат',
            'INVALID': 'Не подтверждено', 'DEFERRED': 'Отложено'}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def paths():
    run = Path(os.environ['DFL_RUN_DIR'])
    artifacts = Path(os.environ['DFL_ARTIFACTS_DIR'])
    require(run.is_absolute() and run.parent.name == 'runs' and run.parent.parent.name == '.dfl'
            and artifacts == run / 'artifacts', 'Expected DFL run and artifact directories')
    reports = run.parent.parent / 'reports'
    for directory in (run.parent.parent, run.parent, run, artifacts, run / 'workspace', reports):
        require(not directory.is_symlink() and directory.is_dir(), f'Expected directory: {directory}')
    require(Path.cwd() == (run / 'workspace').resolve(), 'Run this workflow with --isolate')
    history = reports / audit.HISTORY
    return history if history.exists() or history.is_symlink() else reports / audit.LATEST, artifacts


def read(path):
    require(not path.is_symlink() and path.is_file(), f'Expected regular file: {path}')
    return path.read_bytes().decode('utf-8')


def workspace():
    # Compare actual file contents, not commit IDs: DFL creates a private Git history.
    files = subprocess.check_output(['git', 'ls-files', '-z', '--cached', '--others',
                                     '--exclude-standard']).decode().split('\0')
    result = {}
    for name in filter(None, files):
        path = Path(name)
        if path.is_symlink():
            result[name] = 'link:' + os.readlink(path)
        elif path.is_file():
            result[name] = f'{path.stat().st_mode & 0o111}:' + hashlib.sha256(path.read_bytes()).hexdigest()
    return result


def pending(artifacts, findings):
    # Approval is not publication. A receipt only matches if its post-image is
    # present in this checkout, including any deletions. Recheck on drift.
    actual = workspace()
    remaining = findings.copy()
    for run in artifacts.parent.parent.iterdir():
        folder = run / 'artifacts'
        receipt = folder / 'repairs.json'
        if run.is_symlink() or folder.is_symlink() or not receipt.is_file():
            continue
        for entry in json.loads(read(receipt)):
            files = entry['files']
            if files and all(actual.get(name) == value for name, value in files.items()):
                for key, fingerprint in entry['issues'].items():
                    if key in remaining and audit.digest(remaining[key]) == fingerprint:
                        del remaining[key]
    return remaining


def receipts(completed, findings):
    after = workspace()
    entries = []
    for record in completed:
        names = set(record['changed'])
        if not names:
            continue
        names.update(findings[key]['location'].rsplit(':', 1)[0] for key in record['ids'])
        entries.append({'issues': {key: audit.digest(findings[key]) for key in record['ids']},
                        'files': {name: after.get(name) for name in sorted(names)}})
    return json.dumps(entries, sort_keys=True)


def russian(value, field):
    require(isinstance(value, str) and value.isprintable() and re.search('[А-Яа-яЁё]', value),
            f'Expected single-line Russian text in {field}')


def unique_fields(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'Duplicate JSON field')
    return obj


def retry(previous, failure):
    # The journal supplies the previous result. A replay cannot charge twice.
    state = json.loads(previous.split(':', 1)[1]) if previous else {
        'build': 0, 'review': 0, 'errors': {}}
    kind = 'build' if failure.startswith('BUILD:') else 'review'
    if state[kind] >= 5:
        return 'STOP:' + kind
    state[kind] += 1
    # Prefer the failing test or compiler diagnostic over timings and totals.
    text = failure
    if kind == 'build':
        match = re.search(r"(?m)^test \S+ \.\.\. FAILED$|^thread '[^']+'|^error(?:\[\w+\])?: .+", failure)
        if match:
            text = match[0]
    else:
        rejected = [line for line in failure.splitlines() if 'REVISE:' in line]
        if rejected:
            text = '\n'.join(rejected)
    normalized = re.sub(r'\b\d+(?:\.\d+)?s?\b', '#', ' '.join(text.lower().split()))
    key = audit.digest(kind, normalized)
    count = state['errors'].get(key, 0) + 1
    state['errors'][key] = count
    return ('RETHINK:' if count == 3 else 'RETRY:') + json.dumps(state)


def validate(plan, ids):
    require(isinstance(plan, dict) and plan.keys() == {'tasks', 'excluded'}
            and isinstance(plan['tasks'], list) and isinstance(plan['excluded'], list),
            'Expected an object with tasks and excluded arrays')
    require(len(plan['tasks']) <= 100, 'Maximum 100 tasks')
    remaining = ids.copy()

    def claim(key):
        require(isinstance(key, str) and key in remaining, f'Unknown or repeated ID: {str(key)[:32]}')
        remaining.remove(key)

    for i, task in enumerate(plan['tasks'], 1):
        fields = ('title', 'cause', 'solution', 'acceptance')
        require(isinstance(task, dict) and task.keys() == {'ids', 'depends', *fields}
                and isinstance(task['ids'], list) and task['ids'], f'Invalid task {i} fields or IDs')
        require(isinstance(task['depends'], list) and all(
            isinstance(key, str) and key in ids and key not in remaining for key in task['depends']),
            f'Task {i}: dependencies must be IDs from earlier tasks')
        for key in task['ids']:
            claim(key)
        for field in fields:
            russian(task[field], f'task {i} {field}')
    for item in plan['excluded']:
        require(isinstance(item, dict) and item.keys() == {'id', 'status', 'reason'}
                and isinstance(item['status'], str) and item['status'] in STATUSES,
                'Invalid exclusion fields or status')
        claim(item['id'])
        russian(item['reason'], item['id'])
    if remaining:
        raise ValueError('Missing IDs: ' + ', '.join(sorted(remaining)[:10]))


def task_text(index, task):
    return (f"### {index + 1}. {task['title']}\n\n"
            f"- Проблемы: {', '.join(task['ids'])}\n- Зависимости: {', '.join(task['depends']) or 'нет'}\n"
            f"- Причина: {task['cause']}\n"
            f"- Решение: {task['solution']}\n- Критерии приёмки: {task['acceptance']}")


def current(index, task):
    return '# Задача DFL\n\n## Требования\n\n' + task_text(index, task) + '\n'


def exclusions(plan):
    return '\n'.join(f"- {e['id']} — {STATUSES[e['status']]} ({e['status']}): {e['reason']}"
                     for e in plan['excluded']) or 'Исключений нет.'


def plan_text(plan, digest):
    tasks = '\n\n'.join(task_text(i, task) for i, task in enumerate(plan['tasks']))
    return (f'# План исправлений DFL\n\nАудит SHA-256: `{digest}`\n\n## Задачи\n\n'
            f"{tasks or 'Нет задач для исправления.'}\n\n## Исключения\n\n{exclusions(plan)}\n")


def verdict(text):
    require(isinstance(text, str) and text.startswith('PASS:')
            and re.search('[А-Яа-яЁё]', text), 'Expected PASS followed by Russian details')
    return ' '.join(text.split())


def result_text(plan, completed):
    skipped = sum('skipped' in record for record in completed)
    lines = ['# Результаты исправления DFL', '',
             f"Выполнено задач: {len(completed) - skipped}. Не решено: {skipped}. "
             f"Вне плана: {len(plan['excluded'])}. Проверки пройдены.",
             '', '## Что изменилось', '']
    for task, record in zip(plan['tasks'], completed):
        if 'skipped' in record:
            lines.extend([f"### {', '.join(record['ids'])} — {task['title']}", '',
                          f"- Не решено: {record['skipped']}", ''])
            continue
        cause, solution = record['review'][5:].strip().split(' | ')
        lines.extend([f"### {', '.join(record['ids'])} — {task['title']}", '',
                      f'- Причина: {cause}', f'- Решение: {solution}', ''])
    if not completed:
        lines.append('Изменений нет.')
    return '\n'.join(lines) + '\n'


def main(action):
    if action == 'retry':
        print(retry(os.environ['PREVIOUS'], os.environ['FAILURE']))
        return
    original, artifacts = paths()
    snapshot = artifacts / 'audit.md'
    report = read(original)
    findings = audit.records(report)
    source = artifacts / 'audit-source.sha256'
    if action == 'init':
        todo = pending(artifacts, findings)
        groups = [[] for _ in audit.LEVELS]
        for item in todo.values():
            groups[int(item['severity'][1])].append(item)
        text = report if todo == findings else audit.render(groups)
        write(snapshot, text)
        write(source, audit.digest(report, text))
        print('READY' if todo else 'EMPTY')
        return
    text = read(snapshot)
    require(read(source) == audit.digest(report, text), 'Audit changed since initialization')
    ids = set(audit.records(text))
    digest = hashlib.sha256(text.encode()).hexdigest()
    draft = artifacts / 'fix-plan.md'
    progress = artifacts / 'progress.json'
    active = artifacts / 'current-task.md'

    def save(state):
        write(progress, json.dumps(state, ensure_ascii=False, indent=2) + '\n')

    if action == 'plan':
        try:
            plan = json.loads(os.environ.get('PLAN', ''), object_pairs_hook=unique_fields)
            validate(plan, ids)
        except ValueError as error:
            print(error)
            return
        write(draft, plan_text(plan, digest))
        save({'audit_sha256': digest, 'plan': plan, 'completed': []})
        print('OK')
        return

    state = json.loads(read(progress), object_pairs_hook=unique_fields)
    require(state['audit_sha256'] == digest, 'Audit fingerprint mismatch')
    plan, completed = state['plan'], state['completed']
    validate(plan, ids)
    require(read(draft) == plan_text(plan, digest), 'Plan does not match progress')
    tasks = plan['tasks']
    n = len(completed)
    require(isinstance(completed, list) and n <= len(tasks), 'Invalid completion count')
    unresolved = set()
    for i, record in enumerate(completed):
        require(record['ids'] == tasks[i]['ids'], 'Completed task IDs do not match plan')
        if 'skipped' in record:
            require(not record['changed'], 'Skipped task cannot publish changes')
            unresolved.update(record['ids'])
            continue
        verdict(record['review'])
        verdict(record['acceptance'])

    if action == 'next':
        if n == len(tasks):
            print('DONE')
        else:
            write(active, current(n, tasks[n]))
            blocked = unresolved.intersection(tasks[n]['depends'])
            if blocked:
                reason = 'Не выполнены зависимости: ' + ', '.join(sorted(blocked))
                completed.append({'ids': tasks[n]['ids'], 'changed': [], 'skipped': reason})
                save(state)
                print('BLOCKED')
            else:
                write(artifacts / 'before.json', json.dumps(workspace()))
                print('TASK')
        return

    # A replay after the atomic progress write still sees the previous task.
    previous = False
    if active.exists() or active.is_symlink() or n or action in ('complete', 'skip'):
        text = read(active)
        previous = n > 0 and text == current(n - 1, tasks[n - 1])
        require((previous and (action in ('complete', 'skip') or n == len(tasks)))
                or (n < len(tasks) and text == current(n, tasks[n])),
                'Current task does not match progress')
    if action == 'skip':
        if not previous:
            require(workspace() == json.loads(read(artifacts / 'before.json')),
                    'Verification changed the restored workspace')
            reason = {'STOP:build': 'Исчерпаны попытки исправить сборку или тесты.',
                      'STOP:review': 'Исчерпаны попытки пройти ревью.'}[os.environ['REASON']]
            completed.append({'ids': tasks[n]['ids'], 'changed': [], 'skipped': reason})
            save(state)
    elif action == 'complete':
        if not previous:
            try:
                review = verdict(os.environ['REVIEW'])
                parts = review[5:].strip().split(' | ')
                require(len(parts) == 2, 'Expected PASS: cause | solution')
                for part in parts:
                    russian(part, 'cause or solution')
                    require(len(part) <= 320, 'Use at most 320 characters per field')
                acceptance = verdict(os.environ['ACCEPTANCE'])
            except ValueError as error:
                print(error)
                return
            before = json.loads(read(artifacts / 'before.json'))
            after = workspace()
            changed = sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))
            completed.append({'ids': tasks[n]['ids'], 'review': review,
                              'acceptance': acceptance, 'changed': changed})
            save(state)
        print('PASS')
    elif action == 'result':
        require(n == len(tasks), 'Unfinished repair tasks')
        try:
            verdict(os.environ['FINAL'])
        except ValueError as error:
            print(error)
            return
        write(artifacts / 'fix-result.md', result_text(plan, completed))
        write(artifacts / 'repairs.pending', receipts(completed, findings))
        print('PASS')
    elif action == 'approved':
        require(n == len(tasks), 'Unfinished repair tasks')
        expected = read(artifacts / 'repairs.pending')
        require(expected == receipts(completed, findings), 'Files changed during review')
        write(artifacts / 'repairs.json', expected)
    elif action != 'guard':
        raise ValueError('Expected init, plan, next, retry, skip, complete, result, approved or guard')


if __name__ == '__main__':
    try:
        main(sys.argv[1])
    except (OSError, ValueError, LookupError, TypeError, RecursionError) as error:
        sys.exit(f'Fix workflow: {error}')
