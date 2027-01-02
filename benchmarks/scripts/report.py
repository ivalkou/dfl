#!/usr/bin/env python3
"""Render benchmark runs.jsonl as Markdown without running benchmarks."""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path
from statistics import mean, median, stdev


NA = "—"


def line(*cells):
    return "| " + " | ".join(str(c).replace("|", r"\|").replace("\n", " ") for c in cells) + " |"


def table(title, *headers):
    return [f"## {title}", "", line(*headers), line(*(["---"] * len(headers)))]


def values(group, key):
    return [r[key] for r in group if r.get(key) is not None]


def average(group, key):
    data = values(group, key)
    return mean(data) if data and len(data) == len(group) else None


def per_success(group):
    tokens = values(group, "total_tokens")
    successes = sum(r["success"] for r in group)
    if successes and len(tokens) == len(group):
        return sum(tokens) / successes
    return None


def number(value, digits=2):
    return NA if value is None else f"{value:.{digits}f}"


def change(before, after):
    if not before or after is None:
        return NA
    return f"{after / before - 1:+.1%}"


def comparable(rows, model):
    observed = {r.get("observed_model") for r in rows}
    # Accept both the requested ID and its provider-qualified spelling.
    qualified = observed - {model, None}
    return len(qualified) <= 1 and all(m and ',' not in m and m.endswith("/" + model) for m in qualified)


def render(rows: list[dict]) -> str:
    groups = defaultdict(list)
    settings = defaultdict(set)
    for row in rows:
        adapter = row['variant'].split('+')[0]
        settings[adapter].add((row.get('task'), row.get('yolo', False)))
        groups[row["variant"], row["model"]].append(row)
    if any(len(s) != 1 for s in settings.values()) or len({r.get('task') for r in rows}) > 1:
        raise ValueError('Report one task and one permission mode per adapter at a time')
    if not groups:
        return "# Benchmark report\n\nNo runs.\n"

    summary = table("Runs", "Variant", "Requested model", "Observed model (runs)",
                    "Success", "Tokens / successful task")
    stats = table("Distributions", "Variant", "Requested model", "Metric", "Known",
                  "Mean", "Median", "Min", "Max", "Sample stdev")
    breakdown = table("Means per run", "Variant", "Requested model", "Calls",
                      "Uncached input", "Output", "Cache read", "Cost")
    for (variant, model), group in sorted(groups.items()):
        n = len(group)
        seen = Counter(r.get("observed_model") or "unknown" for r in group)
        observed = ", ".join(f"{m} ({count})" for m, count in sorted(seen.items()))
        successes = sum(r["success"] for r in group)
        summary.append(line(variant, model, observed, f"{successes}/{n}", number(per_success(group))))
        for key, label in [("seconds", "Seconds"), ("total_tokens", "Total tokens")]:
            data = values(group, key)
            metrics = [number(fn(data)) if data else NA for fn in (mean, median, min, max)]
            stats.append(line(variant, model, label, f"{len(data)}/{n}", *metrics,
                              number(stdev(data)) if len(data) > 1 else NA))
        fields = ("calls", "input_tokens", "output_tokens", "cache_read_tokens", "cost")
        breakdown.append(line(variant, model, *(number(average(group, k), 6 if k == "cost" else 2)
                                                for k in fields)))

    impact = table("DFL impact vs direct", "Adapter", "Requested model", "Pair",
                   "Success rate", "Mean seconds", "Mean tokens", "Tokens / success", "Mean cost")
    pairs = {(v, m) for v, m in groups if '+' in v}
    pairs.update((v + '+dfl', m) for v, m in groups if '+' not in v and (v + '+lite', m) not in groups)
    for adapter, model in sorted(pairs):
        direct = groups.get((adapter.split('+')[0], model), [])
        dfl = groups.get((adapter, model), [])
        def blocks(group):
            return Counter((r.get('seed'), r.get('block')) for r in group)

        if not direct or blocks(direct) != blocks(dfl):
            impact.append(line(adapter, model, "Missing or unequal runs", *([NA] * 5)))
        elif not comparable(direct + dfl, model):
            impact.append(line(adapter, model, "Inconsistent model", *([NA] * 5)))
        else:
            def delta(key):
                return change(average(direct, key), average(dfl, key))

            pp = 100 * (average(dfl, "success") - average(direct, "success"))
            basis = 'Requested only' if any(not r['observed_model'] for r in direct + dfl) else 'Matched'
            impact.append(line(adapter, model, basis, f"{pp:+.1f} pp", delta("seconds"),
                               delta("total_tokens"), change(per_success(direct), per_success(dfl)),
                               delta("cost")))

    intro = ["# Benchmark report", "",
             "Failures count toward usage, including total tokens divided by successful tasks. "
             "Distributions use known values only. Other metrics require complete data. "
             "— means unavailable or undefined."]
    return "\n\n".join("\n".join(section) for section in (intro, summary, stats, breakdown, impact)) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", type=Path)
    args = parser.parse_args()
    rows = []
    try:
        with args.runs.open(encoding="utf-8") as source:
            for i, text in enumerate(source, 1):
                if text.strip():
                    try:
                        rows.append(json.loads(text))
                    except json.JSONDecodeError as exc:
                        parser.error(f"{args.runs}:{i}: {exc.msg}")
    except OSError as exc:
        parser.error(str(exc))
    try:
        print(render(rows), end="")
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
