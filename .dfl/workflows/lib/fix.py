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
from audit import unique_fields, write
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
    return reports, artifacts


def default_report(reports):
    history = reports / audit.HISTORY
    return audit.HISTORY if history.exists() or history.is_symlink() else audit.LATEST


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


def issue_digest(item):
    # Preserve pre-lifecycle receipts until the first recheck. Every new
    # verdict supersedes earlier repairs, even if it confirms the same defect.
    ignored = {'check_evidence', 'check_location'} if 'checks' in item else {'status', 'reopens'}
    return audit.digest({k: v for k, v in item.items() if k not in ignored})


def pending(artifacts, findings):
    # Approval is not publication. A receipt only matches if its post-image is
    # present in this checkout, including any deletions. Recheck on drift.
    remaining = {k: item for k, item in findings.items() if item['status'] != 'RESOLVED'}
    if not remaining:
        return remaining
    actual = workspace()
    for run in artifacts.parent.parent.iterdir():
        folder = run / 'artifacts'
        receipt = folder / 'repairs.json'
        if run.is_symlink() or folder.is_symlink() or not receipt.is_file():
            continue
        for entry in json.loads(read(receipt)):
            files = entry['files']
            if files and all(actual.get(name) == value for name, value in files.items()):
                for key, fingerprint in entry['issues'].items():
                    if key in remaining and issue_digest(remaining[key]) == fingerprint:
                        del remaining[key]
    return remaining


def changed_paths(before, after):
    return sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))


def receipts(completed, findings, after, final_paths):
    entries = []
    for record in completed:
        names = set(record['changed'])
        if 'skipped' in record or not (names or final_paths):
            continue
        # Combined corrections can affect any completed repair, never a skipped one.
        names.update(final_paths)
        names.update(findings[key]['location'].rsplit(':', 1)[0] for key in record['ids'])
        names.update(findings[key]['check_location'].rsplit(':', 1)[0] for key in record['ids']
                     if 'check_location' in findings[key])
        entries.append({'issues': {key: issue_digest(findings[key]) for key in record['ids']},
                        'files': {name: after.get(name) for name in sorted(names)}})
    return json.dumps(entries, sort_keys=True)


def russian(value, field):
    require(isinstance(value, str) and value.isprintable() and re.search('[А-Яа-яЁё]', value),
            f'Expected single-line Russian text in {field}')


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


def result_text(plan, completed, final_paths, evidence, failed=False):
    skipped = sum('skipped' in record for record in completed)
    lines = ['# Результаты исправления DFL', '',
             f"Выполнено задач: {len(completed) - skipped}. Не решено: {skipped}. "
             f"Вне плана: {len(plan['excluded'])}. "
             + ('Итоговая проверка не пройдена.' if failed else 'Проверки пройдены.'),
             '', '## Что изменилось', '']
    for task, record in zip(plan['tasks'], completed):
        if 'skipped' in record:
            lines.extend([f"### {', '.join(record['ids'])} — {task['title']}", '',
                          f"- Не решено: {record['skipped']}", ''])
            continue
        cause, solution = record['review'][5:].strip().split(' | ')
        lines.extend([f"### {', '.join(record['ids'])} — {task['title']}", '',
                      f'- Причина: {cause}', f'- Решение: {solution}', ''])
    if not completed and not final_paths:
        lines.append('Изменений нет.')
    lines.extend(['', '### Итоговая проверка', ''])
    if feedback := os.environ.get('FEEDBACK', '').strip():
        lines.extend(['Запрос пользователя: ' + ' '.join(feedback.split()), ''])
    if changes := os.environ.get('CHANGES', '').strip():
        lines.extend(['Последняя корректировка: ' + ' '.join(changes.split()), ''])
    if final_paths:
        lines.extend(['Изменённые файлы: ' + ', '.join(final_paths), ''])
    lines.append(evidence)
    return '\n'.join(lines) + '\n'


def main(action):
    if action == 'fingerprint':
        print(audit.digest(sorted(workspace().items())))
        return
    if action == 'retry':
        print(retry(os.environ['PREVIOUS'], os.environ['FAILURE']))
        return
    reports, artifacts = paths()
    snapshot = artifacts / 'audit.md'
    source = artifacts / 'audit-source.sha256'
    prompt = os.environ.get('FIX_REPORT', '') if action == 'init' else ''
    initialize = action == 'init' and not (source.exists() or source.is_symlink())
    if initialize:
        name = prompt or default_report(reports)
    else:
        # Old runs stored a bare digest and used the default report lookup.
        expected, separator, name = read(source).partition('  ')
        if not separator:
            name = default_report(reports)
        require(not prompt or prompt == name, 'Audit selection changed since initialization')
    require(re.fullmatch(r'[A-Za-z0-9_-][A-Za-z0-9_.-]*\.md', name) and '..' not in name,
            'Expected a plain .md filename in .dfl/reports')
    report = read(reports / name)
    findings = audit.records(report)
    if initialize:
        todo = pending(artifacts, findings)
        groups = [[] for _ in audit.LEVELS]
        for item in todo.values():
            groups[int(item['severity'][1])].append(item)
        text = report if todo == findings else audit.render(groups)
        write(snapshot, text)
        write(source, f'{audit.digest(name, report, text)}  {name}')
        print('READY' if todo else 'EMPTY')
        return
    text = read(snapshot)
    fingerprint = audit.digest(name, report, text) if separator else audit.digest(report, text)
    require(expected == fingerprint, 'Audit changed since initialization')
    ids = set(audit.records(text))
    if action == 'init':  # Replay after the checksum was saved but before journaling.
        print('READY' if ids else 'EMPTY')
        return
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

    baseline = artifacts / 'final-before.json'
    history = artifacts / 'final-rounds.json'
    automatic = artifacts / 'automatic-before.json'
    passed = artifacts / 'final-pass.json'
    feedback = artifacts / 'user-feedback.json'
    if action == 'revise':
        require(n == len(tasks), 'Unfinished repair tasks')
        # Invalidate the previous pass before editing. Keep the original baseline
        # so receipts cover the cumulative result across all user decisions.
        (artifacts / 'repairs.pending').unlink(missing_ok=True)
        # Replay from the last PASS, not the in-progress request list.
        requests = json.loads(read(passed))['requests'] + [os.environ['FEEDBACK']]
        write(feedback, json.dumps(requests, ensure_ascii=False, indent=2))
        write(history, '[]')
        return
    if action == 'automatic':
        require(n == len(tasks), 'Unfinished repair tasks')
        write(automatic, json.dumps(workspace()))
        return
    if action == 'guard' and 'CORRECTION' in os.environ:
        require(n == len(tasks), 'Unfinished repair tasks')
        # A resumed guard may have written its entry before the journal was updated.
        index = int(os.environ['PRIOR_ROUND'] or 0)
        rounds = json.loads(read(history))[:index]
        require(len(rounds) == index < 3, 'Unexpected final repair round')
        after = workspace()
        previous = json.loads(read(automatic))
        changes = {key: after.get(key) for key in changed_paths(previous, after)}
        rounds.append(dict(reason=os.environ['REASON'] or os.environ['INITIAL'],
                           correction=os.environ['CORRECTION'], files=changes))
        write(history, json.dumps(rounds, ensure_ascii=False, indent=2))
        print(len(rounds))
        return
    if action == 'next':
        if n == len(tasks):
            write(baseline, json.dumps(workspace()))
            write(history, '[]')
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
            changed = changed_paths(before, after)
            completed.append({'ids': tasks[n]['ids'], 'review': review,
                              'acceptance': acceptance, 'changed': changed})
            save(state)
        print('PASS')
    elif action in ('result', 'failed', 'approved'):
        require(n == len(tasks), 'Unfinished repair tasks')
        if action == 'result':
            final = os.environ['FINAL']
            if not final.startswith(('PASS:', 'REVISE:')) or not re.search('[А-Яа-яЁё]', final):
                print('Expected PASS: or REVISE: followed by Russian details')
                return
            if final.startswith('REVISE:'):
                print('REVISE')
                return
        after = workspace()
        final_paths = changed_paths(json.loads(read(baseline)), after)
        result = artifacts / 'fix-result.md'
        if action == 'failed':
            write(result, result_text(plan, completed, final_paths, os.environ['FAILURE'], failed=True))
            return
        expected = receipts(completed, findings, after, final_paths)
        pending_file = artifacts / 'repairs.pending'
        fingerprint = audit.digest(sorted(after.items()))
        if action == 'approved':
            require(read(pending_file) == expected and json.loads(read(passed))['workspace'] == fingerprint,
                    'Files changed during review')
            write(artifacts / 'repairs.json', expected)
        else:
            require(os.environ.get('REVIEWED_WORKSPACE') == fingerprint, 'Files changed during review')
            write(result, result_text(plan, completed, final_paths, verdict(final)[5:].strip()))
            requests = json.loads(read(feedback)) if os.environ.get('FEEDBACK') else []
            write(passed, json.dumps(dict(workspace=fingerprint, requests=requests), ensure_ascii=False))
            write(pending_file, expected)
            print('PASS')
    elif action != 'guard':
        raise ValueError('Expected init, plan, next, retry, skip, complete, revise, automatic, fingerprint, result, failed, approved or guard')


if __name__ == '__main__':
    try:
        main(sys.argv[1])
    except (OSError, ValueError, LookupError, TypeError, RecursionError) as error:
        sys.exit(f'Fix workflow: {error}')
