#!/usr/bin/env python3
"""Draw README comparison charts from three complete, passing benchmark datasets."""

import argparse
import json
import math
from pathlib import Path
from statistics import mean

from report import comparable


BUGFIX = {'': 'Direct', '+dfl': 'DFL'}
FEATURE = {'': 'Direct', '+lite': 'DFL Lite', '+dfl': 'DFL Full'}
COLORS = {'Direct': '#64748b', 'DFL': '#2563eb', 'DFL Lite': '#008578', 'DFL Full': '#2563eb'}


def load(path, task, adapters, variants):
    samples = {adapter + suffix: [] for adapter in adapters for suffix in variants}
    with path.open(encoding='utf-8') as stream:
        for line_no, line in enumerate(stream, 1):
            if not line.strip():
                continue
            source = f'{path}:{line_no}'
            try:
                row = json.loads(line)
            except json.JSONDecodeError as error:
                raise ValueError(f'{source}: {error.msg}') from error
            if not isinstance(row, dict) or not isinstance(row.get('variant'), str):
                raise ValueError(f'{source}: missing or invalid variant')
            variant = row['variant']
            if variant not in samples:  # Bugfix files also contain the other adapter.
                continue
            if row.get('task', task) != task:
                raise ValueError(f'{source}: expected {task} task')
            for key in ('seconds', 'total_tokens'):
                value = row.get(key)
                if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
                    raise ValueError(f'{source}: missing or invalid {key} for {variant}')
            samples[variant].append(row)

    groups = {}
    for adapter in adapters:
        group = groups[f'{task.title()} {adapter.title()}'] = {}
        direct = samples[adapter]
        if not direct:
            raise ValueError(f'{path}: missing direct runs for {adapter}')
        model = direct[0].get('model')
        blocks = {(r.get('seed'), r.get('block')) for r in direct}
        for suffix, label in variants.items():
            variant = adapter + suffix
            rows = samples[variant]
            if len(rows) != 3:
                raise ValueError(f'{path}: expected exactly 3 runs for {variant}, got {len(rows)}')
            if not all(r.get('success') is True for r in rows):
                raise ValueError(f'{path}: {variant} has failed trials; report failures separately')
            if any(r.get('yolo', False) != (adapter == 'codex') for r in rows):
                raise ValueError(f'{path}: unexpected permissions for {variant}')
            if len(blocks) != 3 or {(r.get('seed'), r.get('block')) for r in rows} != blocks:
                raise ValueError(f'{path}: duplicate or mismatched blocks for {variant}')
            if not model or any(r.get('model') != model for r in rows) or not comparable(direct + rows, model):
                raise ValueError(f'{path}: inconsistent models for {variant}')
            group[label] = {key: mean(row[key] for row in rows) for key in ('seconds', 'total_tokens')}
            if not suffix and min(group[label].values()) == 0:
                raise ValueError(f'{path}: {variant} needs positive direct means for percentages')
    return groups


def render(groups, metric, title):
    maximum = max(values[metric] for group in groups.values() for values in group.values())
    rows = []
    y = 93
    for name, group in groups.items():
        baseline = group['Direct'][metric]
        for label, values in group.items():
            value = values[metric]
            amount = f'{value:,.1f} s' if metric == 'seconds' else f'{value:,.0f}'
            delta = (value - baseline) / baseline * 100
            change = '—' if label == 'Direct' else f'{delta:+,.1f}%'
            rows.append((name, label, y, value / maximum, amount, change, delta))
            y += 30
        y += 14

    # Keep both numeric columns outside the plot, even for large regressions.
    left, plot = 254, 348
    amount_x = left + plot + 20 + max(86, 11 * max(len(row[4]) for row in rows))
    delta_x = amount_x + 24 + max(92, 11 * max(len(row[5]) for row in rows))
    width, height = delta_x + 24, y - 14
    description = ' '.join(f'{name}, {label}: {amount}' +
                           ('.' if label == 'Direct' else f' ({change} vs direct).')
                           for name, label, _, _, amount, change, _ in rows)
    svg = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
           f'viewBox="0 0 {width} {height}" role="img" aria-labelledby="title desc">',
           f'<title id="title">{title} — lower is better</title>',
           f'<desc id="desc">Means of three runs. {description}</desc>',
           f'<rect width="100%" height="100%" rx="14" fill="#ffffff"/>',
           '<g font-family="-apple-system, BlinkMacSystemFont, Segoe UI, sans-serif" '
           'style="font-variant-numeric:tabular-nums">']

    def text(x, y, content, size=15, color='#17263b', weight=500, anchor='start'):
        svg.append(f'<text x="{x}" y="{y}" font-size="{size}" fill="{color}" '
                   f'font-weight="{weight}" text-anchor="{anchor}">{content}</text>')

    text(24, 35, title, 23, weight=700)
    text(delta_x, 34, '3 runs per variant · lower is better',
         14, '#475569', anchor='end')
    for x, heading, anchor in [(24, 'TASK / AGENT', 'start'), (158, 'VARIANT', 'start'),
                               (amount_x, 'MEAN', 'end'), (delta_x, 'VS DIRECT', 'end')]:
        text(x, 65, heading, 12, '#52647a', 700, anchor)

    for name, label, y, ratio, amount, change, delta in rows:
        if label == 'Direct':
            svg.append(f'<path d="M24 {y - 20}H{delta_x}" stroke="#dde4ed"/>')
            text(24, y + 6, name, 15, weight=700)
        text(158, y + 6, label)
        for length, color in [(plot, '#edf1f7'), (plot * ratio, COLORS[label])]:
            svg.append(f'<rect x="{left}" y="{y - 7}" width="{length:.3f}" height="14" '
                       f'rx="3" fill="{color}"/>')
        text(amount_x, y + 6, amount, 16, weight=600, anchor='end')
        color = '#b42318' if delta > 0 else '#08745b' if delta < 0 else '#52647a'
        text(delta_x, y + 6, change, 16, color, 700, 'end')
    return '\n'.join(svg + ['</g>', '</svg>', ''])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('bugfix', type=Path, help='bugfix runs.jsonl for Pi')
    parser.add_argument('codex_yolo', type=Path, help='bugfix runs.jsonl for Codex with --yolo')
    parser.add_argument('feature', type=Path, help='feature runs.jsonl for Pi and Codex')
    parser.add_argument('output', type=Path, help='output directory')
    args = parser.parse_args()
    try:
        groups = load(args.bugfix, 'bugfix', ['pi'], BUGFIX)
        groups.update(load(args.codex_yolo, 'bugfix', ['codex'], BUGFIX))
        groups.update(load(args.feature, 'feature', ['pi', 'codex'], FEATURE))
        args.output.mkdir(parents=True, exist_ok=True)
        for filename, metric, title in [('benchmark-time.svg', 'seconds', 'Elapsed time'),
                                        ('benchmark-tokens.svg', 'total_tokens', 'Total tokens')]:
            (args.output / filename).write_text(render(groups, metric, title), encoding='utf-8')
    except (OSError, ValueError, OverflowError) as error:
        parser.error(str(error))


if __name__ == '__main__':
    main()
