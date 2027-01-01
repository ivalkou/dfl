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
import decisions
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
    require(Path.cwd() == (run / 'workspace').resolve(), 'Expected the isolated workspace root')
    return reports, artifacts


def default_report(reports):
    history = reports / audit.HISTORY
    return audit.HISTORY if history.exists() or history.is_symlink() else audit.LATEST


def read(path):
    require(not path.is_symlink() and path.is_file(), f'Expected regular file: {path}')
    return path.read_bytes().decode('utf-8')


def json_text(value, *, sort_keys=False):
    text = json.dumps(value, ensure_ascii=False, indent=2, sort_keys=sort_keys)
    # Symlink targets may contain surrogate-escaped bytes from os.readlink().
    return text.encode('utf-8', 'backslashreplace').decode('utf-8') + '\n'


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
    approvals = []
    for run in artifacts.parent.parent.iterdir():
        folder = run / 'artifacts'
        receipt = folder / 'repairs.json'
        if not run.is_symlink() and not folder.is_symlink() and receipt.is_file():
            approvals.append((receipt.stat().st_mtime_ns, receipt))
    # An approved objection invalidates older post-images for this digest only.
    blocked = set()
    for _, receipt in sorted(approvals, reverse=True):
        unresolved = receipt.with_name('repairs-unresolved.json')
        if unresolved.exists() or unresolved.is_symlink():
            blocked.update(json.loads(read(unresolved)).items())
        for entry in json.loads(read(receipt)):
            files = entry['files']
            if files and all(actual.get(name) == value for name, value in files.items()):
                for key, fingerprint in entry['issues'].items():
                    if (key in remaining and (key, fingerprint) not in blocked
                            and issue_digest(remaining[key]) == fingerprint):
                        del remaining[key]
    return remaining


def changed_paths(before, after):
    return sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))


def receipts(completed, findings, after, final_paths, omitted=()):
    entries = []
    for record in completed:
        names = set(record['changed'])
        ids = [key for key in record['ids'] if key not in omitted]
        if not ids or 'skipped' in record or not (names or final_paths):
            continue
        # Combined corrections can affect any completed repair, never a skipped one.
        names.update(final_paths)
        names.update(findings[key]['location'].rsplit(':', 1)[0] for key in ids)
        names.update(findings[key]['check_location'].rsplit(':', 1)[0] for key in ids
                     if 'check_location' in findings[key])
        entries.append({'issues': {key: issue_digest(findings[key]) for key in ids},
                        'files': {name: after.get(name) for name in sorted(names)}})
    return entries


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
    rethink = count == 3 or (kind == 'review' and state['review'] == 3)
    return ('RETHINK:' if rethink else 'RETRY:') + json.dumps(state)


def budget_checkpoint(run, reason, expected=None):
    # This checkpoint contains the failed workspace. Forking it replays the
    # final history write before restoration, not the failed repair.
    journal = run / 'journal.jsonl'
    if not journal.exists():
        return None
    require(not journal.is_symlink() and journal.is_file(), 'Unsafe run journal')
    checkpoint = None
    with journal.open(encoding='utf-8') as stream:
        for line in stream:
            record = json.loads(line)
            if (isinstance(record, dict) and record.get('type') == 'leaf'
                    and record.get('output') == reason and record.get('ok') is True
                    and type(record.get('checkpoint')) is int):
                checkpoint = record['checkpoint']
                if checkpoint == expected:
                    return checkpoint
    return checkpoint


def history_path(artifacts, report, issues):
    key = audit.digest(report, sorted(issues.items()))
    return artifacts / f'repair-history-{key}.json'


def exhausted(data, run_id, report, issues):
    if not isinstance(data, dict):
        return False
    checksum = data.pop('digest', None)
    if (data.keys() != {'report', 'issues', 'run_id', 'checkpoint', 'attempts', 'reason'}
            or data['report'] != report or data['issues'] != issues or data['run_id'] != run_id
            or not re.fullmatch(r'[A-Za-z0-9_-]+', run_id) or checksum != audit.digest(data)
            or not isinstance(data['attempts'], list) or not 6 <= len(data['attempts']) <= 11):
        return False
    checkpoint = data['checkpoint']
    if checkpoint is not None and (type(checkpoint) is not int or checkpoint < 0):
        return False
    budget = ''
    for attempt in data['attempts']:
        if (not isinstance(attempt, dict) or attempt.keys() != {'implementation', 'verdict', 'strategy'}
                or not all(isinstance(v, str) for v in attempt.values()) or budget.startswith('STOP:')):
            return False
        failure = attempt['verdict'].strip()
        if not failure or failure == 'PASS' or failure.startswith('PASS:'):
            return False
        budget = retry(budget, failure)
    return budget.startswith('STOP:') and budget == data['reason']


def previous_history(artifacts, report, issues):
    # Import one matching exhausted task, never its inherited history or budget.
    latest, result = -1, None
    filename = history_path(artifacts, report, issues).name
    for run in artifacts.parent.parent.iterdir():
        folder = run / 'artifacts'
        if run == artifacts.parent or run.is_symlink() or folder.is_symlink():
            continue
        path = folder / filename
        try:
            if path.is_symlink() or not path.is_file():
                continue
            info = path.stat()
            if info.st_nlink != 1 or info.st_size > 4 * 1024 * 1024 or info.st_mtime_ns <= latest:
                continue
            data = json.loads(read(path), object_pairs_hook=unique_fields)
            if not exhausted(data, run.name, report, issues):
                continue
            checkpoint = data['checkpoint']
            if checkpoint is not None and budget_checkpoint(run, data['reason'], checkpoint) != checkpoint:
                continue
            latest, result = info.st_mtime_ns, data
        except (OSError, ValueError, RecursionError):
            # Unrelated, corrupt or inaccessible run artifacts must not block a repair.
            continue
    return result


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


DECISIONS_ONLY = 'Apply the decisions in decisions.md.'


def instructions(actions):
    lines = ['# Current user decisions', '',
             'These decisions override the original plan and prior feedback. Do not repair any listed ID.',
             'Undo edits specific to these findings from this run only. Preserve unrelated work and',
             'shared changes required by other repairs. Verify that no suppressed fixes remain.',
             'Unignore restores eligibility for the next run only.', '']
    lines.extend(f"- {key}: {item['action']}" for key, item in sorted(actions.items()))
    return '\n'.join(lines) + '\n'


def review_issues(issues, completed, actions, *, allow_general=False):
    active = {key for record in completed if 'skipped' not in record
              for key in record['ids'] if key not in actions}
    if allow_general:
        active.add('GENERAL')
    require(isinstance(issues, dict) and issues, 'Expected a nonempty reason object')
    for key, reason in issues.items():
        require(key in active, f'Not an active completed ID: {key[:32]}')
        russian(reason, key)
    return issues


def result_text(plan, completed, final_paths, evidence, failed=False, actions=None, findings=None,
                issues=None):
    actions = actions or {}
    issues = issues or {}

    def label(key):
        title = (findings or {}).get(key, {}).get('title')
        return f'{key} — {title}' if title else key

    included = [(record, [key for key in record['ids'] if key not in actions])
                for record in completed]
    included = [entry for entry in included if entry[1]]
    excluded = [item for item in plan['excluded'] if item['id'] not in actions]
    unresolved = sum('skipped' in record or any(key in issues for key in ids)
                     for record, ids in included)
    status = 'Итоговая проверка не пройдена.' if failed else 'Проверки пройдены.'
    if issues:
        status = (f'Сборка и тесты пройдены. После трёх раундов ревью осталось замечаний: {len(issues)}. '
                  'Правки сохранены. Нерешённые замечания вернутся при следующем запуске.')
    lines = ['# Результаты исправления DFL', '',
             f"Выполнено задач: {len(included) - unresolved}. Не решено: {unresolved}. "
             f"Вне плана: {len(excluded)}. {status}",
             '', '## Что изменилось', '']
    if actions:
        labels = {'ignore': 'Игнорировать', 'defer': 'Отложить',
                  'unignore': 'Вернуть на рассмотрение при следующем запуске'}
        lines.extend(['### Решения пользователя', ''])
        for key, item in sorted(actions.items()):
            reason = item['reason'] or 'причина не указана'
            lines.append(f"- {label(key)} — {labels[item['action']]}: {reason}")
        lines.append('')
    if excluded:
        lines.extend(['### Вне плана', ''])
        for item in excluded:
            lines.append(f"- {label(item['id'])} — {STATUSES[item['status']]}: {item['reason']}")
        lines.append('')
    for record, ids in included:
        lines.extend([f'### {label(ids[0])}', ''])
        lines.extend(f'- {label(key)}' for key in ids[1:])
        if 'skipped' in record:
            lines.extend([f"- Не решено: {record['skipped']}", ''])
        elif any(key in issues for key in ids):
            for key in ids:
                if key in issues:
                    lines.append(f'- Не решено ({key}): {issues[key]}')
                else:
                    lines.append(f'- {key}: замечаний по итогам ревью нет.')
            lines.append('')
        elif ids != record['ids']:
            # The original review described the entire task, not the retained subset.
            lines.extend(['Состав задачи изменён. См. итоговую проверку и изменения файлов.', ''])
        else:
            cause, solution = record['review'][5:].strip().split(' | ')
            lines.extend([f'- Причина: {cause}', f'- Решение: {solution}', ''])
    if not completed and not final_paths:
        lines.append('Изменений нет.')
    elif not included:
        lines.append('Нет задач для исправления после отбора.')
    lines.extend(['', '### Итоговая проверка', ''])
    if (feedback := os.environ.get('FEEDBACK', '').strip()) and feedback != DECISIONS_ONLY:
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
    original = artifacts / 'decisions-before.json'
    staged = artifacts / 'decisions.json'
    guidance = artifacts / 'decisions.md'
    if initialize:
        registry = decisions.load(reports)
        suppressed = decisions.active(registry, name, findings)
        todo = pending(artifacts, {k: v for k, v in findings.items() if k not in suppressed})
        groups = [[] for _ in audit.LEVELS]
        for item in todo.values():
            groups[int(item['severity'][1])].append(item)
        text = report if todo == findings else audit.render(groups)
        write(snapshot, text)
        write(original, json_text(registry))
        write(staged, json_text(dict(commands={}, feedback='')))
        write(guidance, instructions(suppressed))
        write(source, f'{audit.digest(name, report, text, registry)}  {name}')
        print('READY' if todo else 'EMPTY')
        return
    text = read(snapshot)
    if original.exists() or original.is_symlink():
        registry = json.loads(read(original), object_pairs_hook=unique_fields)
        fingerprint = audit.digest(name, report, text, registry)
    else:
        # Pre-decision runs have no registry snapshot. Approval still checks
        # that no decisions have been published since their initialization.
        registry = {}
        fingerprint = audit.digest(name, report, text) if separator else audit.digest(report, text)
    require(expected == fingerprint, 'Audit changed since initialization')
    suppressed = decisions.active(registry, name, findings)
    ids = set(audit.records(text))
    if action == 'init':  # Replay after the checksum was saved but before journaling.
        print('READY' if ids else 'EMPTY')
        return
    digest = hashlib.sha256(text.encode()).hexdigest()
    draft = artifacts / 'fix-plan.md'
    progress = artifacts / 'progress.json'
    active = artifacts / 'current-task.md'

    def save(state):
        write(progress, json_text(state))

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
    result = artifacts / 'fix-result.md'
    eligible = {key: findings[key] for key in ids | suppressed.keys()}
    if action == 'decide':
        # Rebuild from the last reviewed state even if interrupted between writes.
        require(n == len(tasks), 'Unfinished repair tasks')
        previous = json.loads(read(passed))
        summary = previous.get('summary') or read(result)
        try:
            edits, remaining = decisions.parse(os.environ['FEEDBACK'], eligible)
            decisions.update(previous.get('registry', {}), name, eligible, edits)
        except ValueError as error:
            title, body = summary.split('\n', 1)
            write(result, f'{title}\n\n**Ошибка в решениях:** {error}. Запрос не применён. '
                          f'Исправьте ввод или утвердите прежний выбор.\n{body}')
            print('INVALID')
            return
        commands = {**previous.get('commands', {}), **edits}
        write(staged, json_text(dict(commands=commands, feedback=remaining or DECISIONS_ONLY)))
        write(guidance, instructions({**suppressed, **commands}))
        write(result, summary)
        print('OK')
        return
    if action in ('feedback', 'result', 'failed', 'approved'):
        require(n == len(tasks), 'Unfinished repair tasks')
        if not original.exists() and not staged.exists():
            write(guidance, instructions({}))
            write(staged, json_text(dict(commands={}, feedback='')))
        request = json.loads(read(staged), object_pairs_hook=unique_fields)
        commands = request['commands']
        require(commands.keys() <= eligible.keys(), 'Ineligible finding in staged decisions')
        # Undoing a decision made in this run is a registry no-op, but still
        # excludes the finding from the current plan and its receipts.
        changes = {key: item for key, item in commands.items()
                   if item['action'] != 'unignore' or key in suppressed}
        updated = decisions.update(registry, name, eligible, changes)
        actions = {**suppressed, **commands}
        require(read(guidance) == instructions(actions), 'Decision instructions changed')
        if action == 'feedback':
            print(request['feedback'])
            return
    if action == 'revise':
        require(n == len(tasks), 'Unfinished repair tasks')
        # Invalidate the previous pass before editing. Keep the original baseline
        # so receipts cover the cumulative result across all user decisions.
        (artifacts / 'repairs.pending').unlink(missing_ok=True)
        # Replay from the last reviewed result, including partial results.
        requests = json.loads(read(passed))['requests'] + [os.environ['FEEDBACK']]
        write(feedback, json_text(requests))
        write(history, json_text([]))
        return
    if action == 'automatic':
        require(n == len(tasks), 'Unfinished repair tasks')
        write(automatic, json_text(workspace()))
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
        write(history, json_text(rounds))
        print(len(rounds))
        return
    attempts = artifacts / 'attempts.json'
    if n < len(tasks):
        issues = {key: issue_digest(findings[key]) for key in tasks[n]['ids']}
    if action == 'next':
        if n == len(tasks):
            write(baseline, json_text(workspace()))
            write(history, json_text([]))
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
                write(artifacts / 'before.json', json_text(workspace()))
                prior = previous_history(artifacts, name, issues)
                write(attempts, json_text(dict(issues=issues, previous=prior, attempts=[])))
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
    if action == 'attempt':
        require(n < len(tasks), 'No active repair task')
        log = json.loads(read(attempts), object_pairs_hook=unique_fields)
        # The journal supplies the last committed index, even on a replay after either write.
        index = int(os.environ['PRIOR_ATTEMPT'] or 0)
        entries = log['attempts']
        require(log['issues'] == issues and 0 <= index < 11 and len(entries) in (index, index + 1),
                'Unexpected repair attempt')
        entries[index:] = [dict(implementation=os.environ['IMPLEMENTATION'],
                                verdict=os.environ['FAILURE'], strategy=os.environ['STRATEGY'])]
        write(attempts, json_text(log))
        budget = os.environ['BUDGET']
        if budget.startswith('STOP:'):
            run = artifacts.parent
            data = dict(report=name, issues=issues, run_id=run.name, checkpoint=budget_checkpoint(run, budget),
                        attempts=entries, reason=budget)
            data['digest'] = audit.digest(data)
            write(history_path(artifacts, name, issues), json_text(data))
        print(len(entries))
    elif action == 'skip':
        if not previous:
            require(workspace() == json.loads(read(artifacts / 'before.json')),
                    'Verification changed the restored workspace')
            reason = {'STOP:build': 'Исчерпаны попытки исправить сборку или тесты.',
                      'STOP:review': 'Исчерпаны попытки пройти ревью.'}[os.environ['REASON']]
            archive = history_path(artifacts, name, issues)
            if archive.exists():
                saved = json.loads(read(archive), object_pairs_hook=unique_fields)
                reason += f' История: {archive.name}.'
                if saved['checkpoint'] is not None:
                    reason += f" Запуск {saved['run_id']}, контрольная точка {saved['checkpoint']} до отката."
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
        issues = {}
        if action == 'result':
            final = os.environ['FINAL']
            if not (final.startswith('REVISE:') or
                    (final.startswith('PASS:') and re.search('[А-Яа-яЁё]', final))):
                print('Expected PASS: or REVISE: followed by Russian details')
                return
            if final.startswith('REVISE:'):
                try:
                    issues = review_issues(json.loads(final[7:], object_pairs_hook=unique_fields),
                                           completed, actions, allow_general=True)
                except ValueError as error:
                    print(f'Expected REVISE: {{"active ID or GENERAL":"Russian reason"}}: {error}')
                    return
                if os.environ.get('FINAL_ROUND') != '3':
                    print('REVISE')
                    return
                rounds = json.loads(read(history))
                require(isinstance(rounds, list) and len(rounds) == 3, 'Unexpected final repair round')
                if 'GENERAL' in issues:
                    print('BLOCKED')
                    return
        elif action == 'approved':
            reviewed = json.loads(read(passed), object_pairs_hook=unique_fields)
            if 'unresolved' in reviewed:
                issues = review_issues(reviewed['unresolved'], completed, actions)
        after = workspace()
        final_paths = changed_paths(json.loads(read(baseline)), after)
        if action == 'failed':
            write(result, result_text(plan, completed, final_paths, os.environ['FAILURE'],
                                      failed=True, actions=actions, findings=findings))
            return
        entries = receipts(completed, findings, after, final_paths, actions.keys() | issues.keys())
        expected = json_text(entries, sort_keys=True)
        pending_file = artifacts / 'repairs.pending'
        fingerprint = audit.digest(sorted(after.items()))
        if action == 'approved':
            # Older gates staged compact, ASCII-escaped receipts.
            pending_text = read(pending_file)
            require((pending_text == expected or pending_text == json.dumps(entries, sort_keys=True))
                    and reviewed['workspace'] == fingerprint
                    and reviewed.get('commands', {}) == commands and reviewed.get('registry', {}) == updated,
                    'Files changed during review')
            with decisions.lock(reports):
                require(read(reports / name) == report, 'Audit changed during approval')
                decisions.save(reports, registry, updated)
                if issues:
                    digests = {key: issue_digest(findings[key]) for key in issues}
                    write(artifacts / 'repairs-unresolved.json', json_text(digests))
                # Publish the approval marker last, even for an empty receipt list.
                write(artifacts / 'repairs.json', expected)
            if 'summary' in reviewed:
                write(result, reviewed['summary'])
        else:
            require(os.environ.get('REVIEWED_WORKSPACE') == fingerprint, 'Files changed during review')
            evidence = ('REVISE: см. нерешённые замечания выше.' if issues
                        else verdict(final)[5:].strip())
            summary = result_text(plan, completed, final_paths, evidence,
                                  actions=actions, findings=findings, issues=issues)
            write(result, summary)
            requests = json.loads(read(feedback)) if os.environ.get('FEEDBACK') else []
            reviewed = dict(workspace=fingerprint, requests=requests, summary=summary,
                            commands=commands, registry=updated)
            if issues:
                reviewed['unresolved'] = issues
            write(passed, json_text(reviewed))
            write(pending_file, expected)
            print('REVISE' if issues else 'PASS')
    elif action != 'guard':
        raise ValueError('Expected init, plan, next, retry, attempt, skip, complete, decide, feedback, revise, automatic, fingerprint, result, failed, approved or guard')


if __name__ == '__main__':
    try:
        main(sys.argv[1])
    except (OSError, ValueError, LookupError, TypeError, RecursionError) as error:
        sys.exit(f'Fix workflow: {error}')
