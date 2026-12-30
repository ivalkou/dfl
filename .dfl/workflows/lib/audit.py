"""Render verified JSON as Markdown; publish only after DFL validation."""

import fcntl
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from collections import deque
from datetime import date
from pathlib import Path

LEVELS = ('Критические', 'Высокие', 'Средние', 'Низкие', 'Незначительные')
FIELDS = {
    'description': 'Описание', 'expected': 'Ожидаемое поведение',
    'actual': 'Фактическое поведение', 'evidence': 'Доказательство',
    'impact': 'Последствия',
}


def unique_fields(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError('Duplicate JSON field')
    return obj


def validate_item(item, keys, i):
    if not isinstance(item, dict) or item.keys() != keys:
        raise ValueError(f'Item {i}: incorrect field names')
    for key, value in item.items():
        if not isinstance(value, str) or not value.isprintable() or not value.strip():
            raise ValueError(f'Item {i}: missing or multiline {key}')
        if key not in ('location', 'severity', 'id', 'status') and (
            not re.search('[А-Яа-яЁё]', value) or
            re.search(r'\b(TODO|TBD|FIXME)\b|\{\{|^\s*(нет данных|заглушка)\s*$', value, re.I)
        ):
            raise ValueError(f'Item {i}: expected Russian text without placeholders in {key}')
    name, _, line = item['location'].rpartition(':')
    path = Path(name)
    if (not re.fullmatch('[1-9][0-9]*', line) or path.is_absolute()
            or '..' in path.parts or Path.cwd() not in path.resolve().parents
            or not path.is_file()):
        raise ValueError(f'Item {i}: expected an existing project file:line')
    with path.open('rb') as source:
        if not any(n == int(line) for n, _ in enumerate(source, 1)):
            raise ValueError(f'Item {i}: line outside file')


def parse(raw, empty):
    items = json.loads(raw, object_pairs_hook=unique_fields)
    if not isinstance(items, list) or (not items) != empty:
        raise ValueError('Expected an array, empty only for NONE')
    groups = [[] for _ in LEVELS]
    keys = {'severity', 'location', 'title', 'category', *FIELDS}
    for i, item in enumerate(items, 1):
        validate_item(item, keys, i)
        if not re.fullmatch('P[0-4]', item['severity']):
            raise ValueError(f'Item {i}: invalid severity')
        groups[int(item['severity'][1])].append(item)
    return groups


def records(text):
    """Parse an audit without requiring historical source locations to still exist."""
    lines = deque(line for line in text.splitlines() if line)

    def take(pattern):
        match = re.fullmatch(pattern, lines.popleft() if lines else '')
        if not match:
            raise ValueError(f'Malformed audit: expected {pattern}')
        return match

    take('# Аудит проекта DFL')
    take('## Сводка')
    date.fromisoformat(take(r'- Дата: (\d{4}-\d{2}-\d{2})')[1])
    take(r'- Git HEAD \(проверено рабочее дерево\): [0-9a-f]{40}(?:[0-9a-f]{24})?')
    total = int(take('- Всего проблем: (0|[1-9][0-9]*)')[1])
    counts = [int(take(f'- P{i}: (0|[1-9][0-9]*)')[1]) for i in range(len(LEVELS))]
    if sum(counts) != total:
        raise ValueError('Audit counts do not add up')
    result = {}
    for i, count in enumerate(counts):
        take(f'## P{i} — {LEVELS[i]}')
        if not count:
            take(r'Проблем не обнаружено\.')
        for _ in range(count):
            header = take(r'### (DFL-(?!000\b)(?:[0-9]{3}|[1-9][0-9]{3,})) — (.*\S.*)')
            key = header[1]
            if key in result:
                raise ValueError(f'Duplicate audit ID: {key}')
            take(f'- Критичность: P{i}')
            category = take(r'- Категория: (.*\S.*)')[1]
            location = take(r'- Файл: `(.+:[1-9][0-9]*)`')[1]
            item = dict(id=key, severity=f'P{i}', title=header[2], category=category,
                        location=location, status='OPEN', reopens=0)
            # Legacy reports go directly from the location to the description.
            if lines and lines[0].startswith('- Статус:'):
                status = take(r'- Статус: (OPEN|RESOLVED|REOPENED)')[1]
                count = int(take(r'- Повторных открытий: (0|[1-9][0-9]*)')[1])
                if (status == 'OPEN' and count) or (status == 'REOPENED' and not count):
                    raise ValueError(f'Invalid reopen count: {key}')
                item.update(status=status, reopens=count)
                if status != 'OPEN' or (lines and lines[0].startswith('- Проверка:')):
                    check = take(r'- Проверка: ([1-9][0-9]*) — `(.+?:[1-9][0-9]*)` — (.*\S.*)')
                    item.update(checks=int(check[1]), check_location=check[2], check_evidence=check[3])
            for field in ('location', 'check_location'):
                if field in item:
                    path = Path(item[field].rsplit(':', 1)[0])
                    if path.is_absolute() or '..' in path.parts or not path.parts:
                        raise ValueError(f'Invalid historical location: {item[field]}')
            for field, label in FIELDS.items():
                take(re.escape(f'**{label}**'))
                item[field] = take(r'(?!### DFL-).*\S.*')[0]
            result[key] = item
    if lines:
        raise ValueError('Unexpected trailing audit content')
    return result


def render(groups):
    commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
    lines = ['# Аудит проекта DFL', '', '## Сводка', '', f'- Дата: {date.today()}',
             f'- Git HEAD (проверено рабочее дерево): {commit}',
             f'- Всего проблем: {sum(map(len, groups))}']
    lines.extend(f'- P{i}: {len(group)}' for i, group in enumerate(groups))
    number = max((int(item['id'][4:]) for group in groups for item in group
                  if 'id' in item), default=0)
    for i, group in enumerate(groups):
        lines.extend(['', f'## P{i} — {LEVELS[i]}', ''])
        if not group:
            lines.append('Проблем не обнаружено.')
        for item in group:
            key = item.get('id')
            if key is None:
                number += 1
                key = f'DFL-{number:03}'
            lines.extend([f"### {key} — {item['title']}", '',
                          f'- Критичность: P{i}', f"- Категория: {item['category']}",
                          f"- Файл: `{item['location']}`",
                          f"- Статус: {item['status']}",
                          f"- Повторных открытий: {item['reopens']}"])
            if 'check_location' in item:
                lines.append(f"- Проверка: {item['checks']} — `{item['check_location']}` — {item['check_evidence']}")
            for key, label in FIELDS.items():
                lines.extend(['', f'**{label}**', '', item[key]])
            lines.append('')
    return '\n'.join(lines).rstrip() + '\n'


REPORTS = Path('.dfl/reports')
HISTORY = 'audit-history.md'
LATEST = 'audit.md'


def read(path):
    if path.is_symlink() or (path.exists() and not path.is_file()):
        raise ValueError(f'Expected regular file: {path}')
    return path.read_bytes().decode('utf-8') if path.exists() else None


def write(path, text):
    if path.is_symlink():
        raise ValueError(f'Refusing symlink: {path}')
    with tempfile.NamedTemporaryFile(dir=path.parent, mode='w', encoding='utf-8', delete=False) as out:
        out.write(text)
    os.replace(out.name, path)


def digest(*texts):
    return hashlib.sha256(json.dumps(texts, ensure_ascii=False).encode()).hexdigest()


def baseline():
    history, latest = read(REPORTS / HISTORY), read(REPORTS / LATEST)
    return digest(history, latest), history if history is not None else latest


def identity(item):
    path = Path(item['location'].rsplit(':', 1)[0])
    # The same symptom can have independent causes in one file. Compare
    # evidence too; the verifier handles paraphrases and code relocation.
    def normalized(field):
        return ' '.join(item[field].casefold().split()).rstrip('.!?')
    return path, normalized('title'), normalized('evidence')


def recheck(previous, raw):
    checks = json.loads(raw or '[]', object_pairs_hook=unique_fields)
    if not isinstance(checks, list):
        raise ValueError('Expected an array of rechecks')
    remaining = set(previous)
    reopened = set()
    for i, check in enumerate(checks, 1):
        validate_item(check, {'id', 'status', 'location', 'evidence'}, i)
        key = check['id']
        if key not in remaining or check['status'] not in ('OPEN', 'RESOLVED'):
            raise ValueError(f'Unknown or repeated ID or invalid verdict: {key}')
        remaining.remove(key)
        item = previous[key]
        if check['status'] == 'RESOLVED':
            item['status'] = 'RESOLVED'
        elif item['status'] == 'RESOLVED':
            item['status'] = 'REOPENED'
            item['reopens'] += 1
            reopened.add(key)
        item.update(checks=item.get('checks', 0) + 1, check_location=check['location'],
                    check_evidence=check['evidence'])
    if remaining:
        raise ValueError('Missing rechecks: ' + ', '.join(sorted(remaining)))
    return reopened


def incremental(previous, groups, reopened):
    history = [[] for _ in LEVELS]
    fresh = [[] for _ in LEVELS]
    seen = set()
    number = max((int(key[4:]) for key in previous), default=0)
    for item in previous.values():
        i = int(item['severity'][1])
        history[i].append(item)
        if item['id'] in reopened:
            fresh[i].append(item)
        seen.add(identity(item))
    for i, group in enumerate(groups):
        for item in group:
            key = identity(item)
            if key in seen:
                continue
            seen.add(key)
            number += 1
            new = dict(item, id=f'DFL-{number:03}', status='OPEN', reopens=0)
            fresh[i].append(new)
            history[i].append(new)
    return render(history), render(fresh)


def publish(artifacts):
    REPORTS.mkdir(parents=True, exist_ok=True)
    lock = os.open(REPORTS, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        version, _ = baseline()
        history, latest = read(artifacts / HISTORY), read(artifacts / LATEST)
        if not history or not latest or read(artifacts / 'audit-stage') != digest(version, history, latest):
            raise ValueError('Stale audit or changed drafts; rerun the audit')
        # Commit history first so an interrupted publication never loses assigned IDs.
        write(REPORTS / HISTORY, history)
        write(REPORTS / LATEST, latest)
        for name in (HISTORY, LATEST, 'audit-stage'):
            (artifacts / name).unlink()
    finally:
        os.close(lock)


def main():
    artifacts = Path(os.environ['DFL_ARTIFACTS_DIR'])
    for directory in (REPORTS.parent, REPORTS, artifacts):
        if directory.is_symlink():
            raise ValueError(f'Refusing symlink: {directory}')
    if sys.argv[1] == 'publish':
        publish(artifacts)
        return
    version, text = baseline()
    previous = records(text) if text is not None else {}
    if sys.argv[1] == 'snapshot':
        write(artifacts / 'known-audit.md', text if text is not None else 'No known findings.\n')
        print(version)
    elif sys.argv[1] == 'render':
        if os.environ.get('BASELINE', version) != version:
            raise ValueError('Audit changed during review; rerun the audit')
        reopened = recheck(previous, os.environ.get('RECHECKS', ''))
        try:
            groups = parse(os.environ['FINDINGS'], os.environ['VERIFIED'].strip() == 'NONE')
        except ValueError as error:
            print(error)
            return
        history, latest = incremental(previous, groups, reopened)
        records(history)
        records(latest)
        write(artifacts / HISTORY, history)
        write(artifacts / LATEST, latest)
        write(artifacts / 'audit-stage', digest(version, history, latest))
        print('OK')
    else:
        sys.exit('Expected snapshot, render or publish')


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError) as error:
        sys.exit(str(error))
