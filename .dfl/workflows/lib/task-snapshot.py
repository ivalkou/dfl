"""Save or restore one repair task's regular files in a private DFL checkout."""

import sys
sys.dont_write_bytecode = True

import base64
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile

import fix
from fix import require


def regular(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
            f'Expected private regular file: {path}')
    return info.st_mode


def check_path(name):
    parts = name.lower().split('/')
    require(not any(p in ('', '.', '..', '.git', 'git~1') for p in parts)
            and parts[:2] != ['.dfl', 'runs'] and '\\' not in name and '\0' not in name,
            f'Unsafe path: {name!r}')
    path = Path(name)
    for parent in reversed(path.parents):
        if not os.path.lexists(parent):
            return
        require(not parent.is_symlink() and parent.is_dir() and not parent.samefile('.git'),
                f'Unsafe directory: {parent}')
    if os.path.lexists(path):
        regular(path)


def checkout():
    # Never let Git fall back to the original repository or an inherited index.
    for key in list(os.environ):
        if key.startswith('GIT_'):
            del os.environ[key]
    for path in map(Path, ('.git', '.git/objects', '.git/refs')):
        require(not path.is_symlink() and path.is_dir(), f'Unsafe private Git directory: {path}')
    for path in map(Path, ('.git/config', '.git/HEAD', '.git/index')):
        if path.name != 'index' or os.path.lexists(path):
            regular(path)
    require(not os.path.lexists('.git/commondir'), 'Redirected Git directory')
    os.environ.update(GIT_CEILING_DIRECTORIES=str(Path.cwd().parent), GIT_OPTIONAL_LOCKS='0',
                      GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='core.fsmonitor', GIT_CONFIG_VALUE_0='false')
    top = subprocess.check_output(['git', 'rev-parse', '--show-toplevel'])
    require(top == os.fsencode(Path.cwd()) + b'\n', 'Expected private Git checkout')


def check_tree(directory):
    # Git omits special files (including FIFOs). Reject them and symlinked
    # ancestors before fix.workspace reads any paths from the index.
    for path in directory.iterdir():
        if path == Path('.git'):
            continue
        require(path.name.lower() not in ('.git', 'git~1') and str(path).lower() != '.dfl/runs',
                f'Unsafe metadata path: {path}')
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode):
            yield from check_tree(path)
        else:
            require(stat.S_ISREG(mode), f'Unsafe workspace file: {path}')
            yield str(path)


def workspace():
    # Include ignored files too: a task can add or modify ignore rules.
    result = {}
    for name in check_tree(Path('.')):
        check_path(name)
        path = Path(name)
        result[name] = f'{path.stat().st_mode & 0o111}:{digest(path.read_bytes())}'
    return result


def digest(data):
    return hashlib.sha256(data).hexdigest()


def restore(backup, binding, before, actual):
    checksum, payload = fix.read(backup).split('\n', 1)
    require(checksum == digest(binding + payload.encode()), 'Damaged or mismatched task snapshot')
    files, baseline = json.loads(payload, object_pairs_hook=fix.unique_fields)
    require(isinstance(files, dict) and files.keys() == baseline.keys()
            and before.items() <= baseline.items(), 'Incomplete task snapshot')
    # Validate the entire backup before modifying even one file.
    for name, (mode, encoded) in files.items():
        check_path(name)
        data = base64.b64decode(encoded, validate=True)
        require(type(mode) is int and 0 <= mode <= 0o777
                and f'{mode & 0o111}:{digest(data)}' == baseline[name], f'Invalid backup: {name}')
        files[name] = mode, data

    for name, (mode, data) in files.items():
        path = Path(name)
        if actual.get(name) == baseline[name] and stat.S_IMODE(regular(path)) == mode:
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        # Interrupted writes leave scratch files outside the checkout, never partial targets.
        with tempfile.NamedTemporaryFile(dir=backup.parent, delete=False) as out:
            out.write(data)
        os.chmod(out.name, mode)
        os.replace(out.name, path)

    for name in actual.keys() - baseline.keys():
        Path(name).unlink()
    require(workspace() == baseline and fix.workspace() == before,
            'Workspace differs from task baseline after restore')


def main(action):
    _, artifacts = fix.paths()
    checkout()
    tmp = artifacts.parent / 'tmp'
    require(not tmp.is_symlink() and tmp.is_dir(), 'Expected private run tmp directory')
    backup = tmp / 'task-snapshot.json'
    if os.path.lexists(backup):
        regular(backup)
    task = fix.read(artifacts / 'current-task.md')
    text = fix.read(artifacts / 'before.json')
    before = json.loads(text, object_pairs_hook=fix.unique_fields)
    require(task.strip() and isinstance(before, dict), 'Invalid task baseline')
    for name in before:
        check_path(name)
    binding = digest(json.dumps([task, text]).encode()).encode()
    actual = workspace()
    if action == 'restore':
        restore(backup, binding, before, actual)
    else:
        require(fix.workspace() == before, 'Workspace changed before task snapshot')
        files = {}
        for name in actual:
            path = Path(name)
            mode = stat.S_IMODE(regular(path))
            data = path.read_bytes()
            require(mode <= 0o777 and f'{mode & 0o111}:{digest(data)}' == actual[name],
                    f'Unsafe or changed file: {name}')
            files[name] = mode, base64.b64encode(data).decode()
        payload = json.dumps([files, actual])
        fix.write(backup, digest(binding + payload.encode()) + '\n' + payload)


if __name__ == '__main__':
    try:
        require(sys.argv[1:] in (['save'], ['restore']), 'Expected save or restore')
        main(sys.argv[1])
    except (OSError, ValueError, LookupError, TypeError, RecursionError, subprocess.CalledProcessError) as error:
        sys.exit(f'Task snapshot: {error}')
