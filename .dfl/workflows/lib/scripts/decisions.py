"""Gate decisions, keyed by report family and stable audit finding ID."""

import fcntl
import hashlib
import json
import os
import re
import stat
import tempfile
from contextlib import contextmanager
from copy import deepcopy
from pathlib import Path


_ID = re.compile(r'DFL-(?!000$)(?:[0-9]{3}|[1-9][0-9]{3,})')
_RECHECK = {'status', 'checks', 'reopens', 'check_location', 'check_evidence'}


def scope(filename):
    if (not isinstance(filename, str) or '..' in filename
            or not re.fullmatch(r'[A-Za-z0-9_-][A-Za-z0-9_.-]*\.md', filename)):
        raise ValueError('Expected a plain .md report filename')
    return 'audit.md' if filename == 'audit-history.md' else filename


def _fingerprint(item):
    original = {key: value for key, value in item.items() if key not in _RECHECK}
    return hashlib.sha256(json.dumps(original, sort_keys=True).encode()).hexdigest()


def _validate_record(key, record, *, command=False):
    fields = {'action', 'reason'} if command else {'action', 'reason', 'fingerprint'}
    actions = ('ignore', 'defer', 'unignore') if command else ('ignore', 'defer')
    if (not isinstance(key, str) or not _ID.fullmatch(key)
            or not isinstance(record, dict) or record.keys() != fields
            or record['action'] not in actions
            or not isinstance(record['reason'], str) or not record['reason'].isprintable()):
        raise ValueError(f'Invalid decision for {key}')
    if not command and (not isinstance(record['fingerprint'], str)
                        or not re.fullmatch('[a-f0-9]{64}', record['fingerprint'])):
        raise ValueError(f'Invalid decision fingerprint for {key}')


def _validate(registry):
    if not isinstance(registry, dict):
        raise ValueError('Expected an object in ignored.json')
    for name, entries in registry.items():
        if scope(name) != name or not isinstance(entries, dict):
            raise ValueError(f'Invalid decision scope: {name}')
        for key, record in entries.items():
            _validate_record(key, record)


def active(registry, filename, findings):
    _validate(registry)
    return {key: record.copy() for key, record in registry.get(scope(filename), {}).items()
            if key in findings and record['fingerprint'] == _fingerprint(findings[key])}


def parse(text, findings):
    """Consume only standalone ACTION ID [reason] lines; keep other feedback."""
    commands = {}
    remaining = []
    for line in text.splitlines(keepends=True):
        line_text = line.strip()
        if not re.match(r'(?:ignore|defer|unignore)\b', line_text, re.I | re.ASCII):
            remaining.append(line)
            continue
        parts = line_text.split(None, 2)
        if len(parts) < 2:
            raise ValueError(f'Missing finding ID: {line_text}')
        key = parts[1].upper()
        if not _ID.fullmatch(key) or key not in findings:
            raise ValueError(f'Unknown or invalid finding ID: {key}')
        if key in commands:
            raise ValueError(f'Duplicate decision for {key}')
        command = dict(action=parts[0].lower(), reason=parts[2] if len(parts) == 3 else '')
        _validate_record(key, command, command=True)
        commands[key] = command
    return commands, ''.join(remaining).strip()


def update(registry, filename, findings, commands):
    _validate(registry)
    name = scope(filename)
    result = deepcopy(registry)
    entries = result.setdefault(name, {})
    for key, command in commands.items():
        _validate_record(key, command, command=True)
        if key not in findings:
            raise ValueError(f'Unknown finding ID: {key}')
        fingerprint = _fingerprint(findings[key])
        if command['action'] == 'unignore':
            if entries.get(key, {}).get('fingerprint') != fingerprint:
                raise ValueError(f'No active decision for {key}')
            del entries[key]
        else:
            entries[key] = dict(command, fingerprint=fingerprint)
    if not entries:
        del result[name]
    return result


def expire(registry, filename):
    _validate(registry)
    name = scope(filename)
    result = deepcopy(registry)
    entries = result.pop(name, {})
    kept = {key: record for key, record in entries.items() if record['action'] != 'defer'}
    if kept:
        result[name] = kept
    return result


def _path(reports):
    reports = Path(reports)
    for directory in (reports.parent, reports):
        if directory.is_symlink():
            raise ValueError(f'Refusing symlink: {directory}')
    return reports / 'ignored.json'


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError('Duplicate JSON field in ignored.json')
    return result


def load(reports):
    path = _path(reports)
    if path.is_symlink() or (path.exists() and not path.is_file()):
        raise ValueError(f'Expected regular file: {path}')
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return {}
    with os.fdopen(fd, 'r', encoding='utf-8') as source:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError(f'Expected regular file: {path}')
        registry = json.load(source, object_pairs_hook=_unique)
    _validate(registry)
    return registry


@contextmanager
def lock(reports):
    directory = _path(reports).parent
    directory.mkdir(parents=True, exist_ok=True)
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def save(reports, expected, updated):
    """Compare and replace the whole registry under the caller's directory lock."""
    _validate(expected)
    _validate(updated)
    current = load(reports)
    if current == updated:
        return
    if current != expected:
        raise ValueError('Stale decisions: ignored.json changed; retry with a fresh snapshot')
    path = _path(reports)
    out = tempfile.NamedTemporaryFile(dir=path.parent, mode='w', encoding='utf-8', delete=False)
    try:
        with out:
            json.dump(updated, out, ensure_ascii=False, indent=2, sort_keys=True)
            out.write('\n')
        os.replace(out.name, path)
    finally:
        Path(out.name).unlink(missing_ok=True)
