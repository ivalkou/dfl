"""Capture the real DFL terminal UI with tmux and Pillow, without model calls."""

import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / 'docs/assets'


def fake_pi():
    def emit(kind, **fields):
        print(json.dumps(dict(type=kind, **fields)), flush=True)

    def tool(name, args, result):
        call = dict(toolCallId=name, toolName=name)
        emit('tool_execution_start', **call, args=args)
        marker = Path(sys.argv[2]) / (os.environ['DFL_AGENT_NAME'] + '-' + name)
        marker.touch()
        for _ in range(300):
            if not marker.exists():
                break
            time.sleep(.05)
        else:
            raise TimeoutError(marker)
        emit('tool_execution_end', **call, isError=False,
             result={'content': [{'type': 'text', 'text': result}]})

    emit('session', id='demo', version=3, cwd=os.getcwd(), timestamp='2026-01-01T00:00:00Z')
    src = Path('src/lib.rs')
    if os.environ['DFL_AGENT_NAME'] == 'developer':
        tool('read', {'path': str(src)}, src.read_text())
        tool('edit', {'path': str(src), 'edits': [{'oldText': 'price + discount',
                                                   'newText': 'price - discount'}]}, 'Edited src/lib.rs')
        src.write_text(src.read_text().replace('price + discount', 'price - discount'))
        tool('bash', {'command': 'cargo test'}, 'test discounted_price ... ok')
        answer = 'Fixed the total by subtracting the discount from the price.'
    else:
        tool('bash', {'command': 'git diff'}, subprocess.check_output(['git', 'diff'], text=True))
        tool('read', {'path': str(src)}, src.read_text())
        answer = 'APPROVED'
    message = {'role': 'assistant', 'content': [{'type': 'text', 'text': answer}],
               'usage': {'input': 820, 'output': 95, 'totalTokens': 915}}
    emit('message_end', message=message)
    emit('turn_end', message=message)
    emit('agent_settled', aborted=False)


# tmux capture-pane -e emits SGR color changes, not terminal cursor movements.
COLORS = ['#101522', '#ff7885', '#61e6ae', '#ffcb79', '#85acff', '#d2a3ff', '#6ee2fa', '#e3ebf7']


def color(index):
    if index < 16:
        return '#94a6c1' if index == 8 else COLORS[index % 8]
    if index >= 232:
        return (8 + 10 * (index - 232),) * 3
    return tuple([0, 95, 135, 175, 215, 255][(index - 16) // n % 6] for n in (36, 6, 1))


# Draw box segments to the cell edges, independent of the font's line spacing.
BOX = dict(zip('─│┌┐└┘├┤┬┴┼╭╮╰╯',
               ['lr', 'ud', 'rd', 'ld', 'ru', 'lu', 'urd', 'uld', 'lrd', 'lru', 'lrud',
                'rd', 'ld', 'ru', 'lu']))


def render(text, width, rows, font):
    cell, line, pad = round(font.getlength('M')), 31, 22
    image = Image.new('RGB', (width * cell + 2 * pad, rows * line + 2 * pad), COLORS[0])
    draw = ImageDraw.Draw(image)
    fg, bg, reverse, dim = COLORS[7], COLORS[0], False, False
    for y, row in enumerate(text.splitlines()[:rows]):
        x = pad
        top = pad + y * line
        for part in re.split(r'(\x1b\[[0-9;]*m)', row):
            if part.startswith('\x1b'):
                params = iter(int(v or 0) for v in part[2:-1].split(';'))
                for n in params:
                    if n == 0:
                        fg, bg, reverse, dim = COLORS[7], COLORS[0], False, False
                    elif n in (2, 22):
                        dim = n == 2
                    elif n in (7, 27):
                        reverse = n == 7
                    elif n in (38, 48):
                        c = color(next(params)) if next(params) == 5 else tuple(next(params) for _ in range(3))
                        if n == 38:
                            fg = c
                        else:
                            bg = c
                    elif 30 <= n <= 37 or 90 <= n <= 97 or n == 39:
                        fg = COLORS[7] if n == 39 else color(n - (30 if n < 90 else 82))
                    elif 40 <= n <= 47 or 100 <= n <= 107 or n == 49:
                        bg = COLORS[0] if n == 49 else color(n - (40 if n < 100 else 92))
                continue
            ink, paper = (bg, fg) if reverse else (fg, bg)
            if dim and ink == COLORS[7]:
                ink = '#94a6c1'
            for char in part:
                draw.rectangle((x, top, x + cell - 1, top + line - 1), fill=paper)
                if char in BOX:
                    cx, cy = x + cell // 2, top + line // 2
                    edges = {'l': (x, cy, cx + 1, cy + 1),
                             'r': (cx, cy, x + cell - 1, cy + 1),
                             'u': (cx, top, cx + 1, cy + 1),
                             'd': (cx, cy, cx + 1, top + line - 1)}
                    for direction in BOX[char]:
                        draw.rectangle(edges[direction], fill=ink)
                # Menlo lacks the Braille glyphs used for the activity spinner.
                elif '\u2800' <= char <= '\u283f':
                    for bit in range(6):
                        if ord(char) & (1 << bit):
                            draw.circle((x + 3 + 7 * (bit // 3), top + 8 + 6 * (bit % 3)), 2, ink)
                else:
                    draw.text((x, top), char, fill=ink, font=font)
                x += cell
    return image


def capture(home, binary):
    project = home / 'price'
    project.mkdir()
    env = dict(HOME=str(home), PATH=os.environ['PATH'], LANG='en_US.UTF-8', SHELL='/bin/sh')
    font = ImageFont.truetype(os.environ.get('DFL_DOC_FONT', '/System/Library/Fonts/Menlo.ttc'), 22)
    shutil.copytree(ROOT / 'examples/workflows', home / '.dfl/workflows')
    (home / 'init.dfl').write_text('(dfl 1)\n(set :notifications off :bell #f)\n'
                                  '(adapter pi :models ((fast "demo-fast") (smart "demo-smart")))\n')
    (project / 'examples').mkdir()
    shutil.copy(ROOT / 'examples/fix.dfl', project / 'examples')
    stub = home / 'pi-demo'
    stub.write_text('#!/bin/sh\nexec ' + shlex.join([sys.executable, str(Path(__file__).resolve()), '--stub', str(home)]) + '\n')
    stub.chmod(0o700)
    (project / 'src').mkdir()
    (project / 'src/lib.rs').write_text('''pub fn total(price: u32, discount: u32) -> u32 {
    price + discount
}

#[test]
fn discounted_price() {
    assert_eq!(total(100, 20), 80);
}
''')
    (project / 'Cargo.toml').write_text('[package]\nname = "price"\nversion = "0.1.0"\nedition = "2021"\n')
    for args in [['init', '-q', '-b', 'main'], ['add', '.'], ['-c', 'user.name=Demo', '-c',
                 'user.email=demo@example.org', 'commit', '-qm', 'Price calculator']]:
        subprocess.run(['git', *args], cwd=project, env=env, check=True)

    def tmux(*args, check=True):
        return subprocess.run(['tmux', '-S', str(home / 'socket'), '-f', '/dev/null', *args],
                              cwd=project, env=env, check=check, capture_output=True, text=True).stdout

    def wait_for(condition):
        for _ in range(100):
            if condition():
                time.sleep(.3)
                return
            time.sleep(.1)
        raise RuntimeError(tmux('capture-pane', '-p'))

    def start(width, rows, expected, *command):
        tmux('new-session', '-d', '-x', str(width), '-y', str(rows), '-s', 'demo',
             binary, *command)
        wait_for(lambda: expected in tmux('capture-pane', '-p'))

    def shot(width, rows):
        text = tmux('capture-pane', '-ep')
        if not text.strip():
            raise RuntimeError(tmux('list-panes', '-F', '#{pane_current_command} #{pane_pid}'))
        return render(text, width, rows, font)

    config = ['--config', str(home / 'init.dfl'), '--adapter', 'pi', '--pi-command', str(stub)]
    try:
        start(96, 16, 'Research a codebase', 'run', *config)
        shot(96, 16).save(home / 'picker.png')
        tmux('kill-session')
        start(56, 54, 'return (output', 'view', 'examples/fix.dfl')
        if '╰─ repeat' not in tmux('capture-pane', '-p'):
            raise RuntimeError('The graph is missing the left edge of the review loop')
        shot(56, 54).save(home / 'fix-graph.png')
        tmux('kill-session')
        start(104, 26, 'Add CSV export', 'run', str(ROOT / 'examples/learn/gates/revision.dfl'), '--no-isolate', *config)
        shot(104, 26).save(home / 'gate.png')
        tmux('kill-session')
        start(104, 32, 'Fix and review', 'run', 'examples/fix.dfl', '--isolate', '--no-auto-apply', *config)
        screens, delays = [], []

        def record(delay, key=None):
            if key:
                tmux('send-keys', key)
                time.sleep(.2)
            if key == '3':
                wait_for(lambda: 'price - discount' in tmux('capture-pane', '-p'))
                shot(104, 32).save(home / 'changes.png')
            for _ in range(delay // 200):
                screen = tmux('capture-pane', '-ep')
                if screens and screen == screens[-1]:
                    delays[-1] += 200
                else:
                    screens.append(screen)
                    delays.append(200)
                time.sleep(.2)

        for event, scenes in [
            ('developer-read', [(1800, None), (2600, 'v')]),
            ('developer-edit', [(1200, 'v'), (2200, 'Enter')]),
            ('developer-bash', [(1800, None)]),
            ('reviewer-bash', [(2200, 'Escape')]),
            ('reviewer-read', [(1800, None), (3400, '3')]),
        ]:
            marker = home / event
            wait_for(marker.exists)
            for delay, key in scenes:
                record(delay, key)
            marker.unlink()
        wait_for(lambda: 'rerun' in tmux('capture-pane', '-p'))
        record(2000, '1')
        record(3800, '2')
        if 'subtracting the discount' not in tmux('capture-pane', '-p'):
            raise RuntimeError(tmux('capture-pane', '-p'))
        frames = [render(screen, 104, 32, font).quantize(128) for screen in screens]
        frames[0].save(home / 'fix.gif', save_all=True, append_images=frames[1:], duration=delays, loop=0)
        for path in [*home.glob('*.png'), home / 'fix.gif']:
            shutil.copyfile(path, ASSETS / path.name)
    finally:
        tmux('kill-server', check=False)


if __name__ == '__main__':
    if '--stub' in sys.argv:
        fake_pi()
    else:
        build = subprocess.check_output(['cargo', 'build', '--bin', 'dfl',
                                         '--message-format=json-render-diagnostics'], cwd=ROOT)
        binary = next(item['executable'] for item in map(json.loads, build.splitlines())
                      if item.get('executable') and item['target']['name'] == 'dfl')
        with tempfile.TemporaryDirectory(dir='/tmp', prefix='dfl-') as tmp:
            capture(Path(tmp).resolve(), binary)
