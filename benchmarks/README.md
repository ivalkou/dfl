# Coding benchmarks

Compare Pi and Codex directly and through DFL on a calendar bugfix or a checkout feature.
The Python 3.10+ standard-library runner is independent of DFL. Use macOS or
Linux with `python3`, `dfl`, `pi` and `codex` on PATH. Authenticate both agents.

**Real runs spend tokens and execute generated Python with your permissions.**
Use a disposable, independently isolated environment with no unrelated data or
credentials. Temporary directories, Python isolated mode and prompts are not
sandboxes. Check that both Codex exec and app-server allow workspace edits
without interaction. DFL declines approval requests. The runner never enables
`--yolo` by default. Stop and investigate permission
failures before interpreting timing data.

From the repository root, replace the example IDs with exact available IDs:

```sh
python3 benchmarks/scripts/benchmark.py --task bugfix --repeat 3 \
  --pi-model PROVIDER/MODEL_ID --codex-model MODEL_ID --plan
```

Choose `--task feature` for checkout instead of `--task bugfix`. Remove `--plan`
to launch 12 bugfix trials or 18 feature trials. **Danger:** `--codex-yolo`
disables approvals and sandboxing for all Codex variants for that invocation.
Use only in an independently isolated environment. Global settings stay unchanged.
`--seed 42` controls the order within each block of four or six trials. `--timeout 300` is the per-trial execution limit in
seconds, before cancellation cleanup. Each trial starts a fresh session in a
new fixture copy. DFL uses a temporary config with both required profiles set
to the same ID, not your personal `init.dfl`. Agent-native settings still apply.
Use matching reasoning, permissions, tools and provider settings in each pair.
Provider caches are not cleared. Direct Codex uses `exec`; DFL uses app-server.

For the bugfix task, direct agents are prompted to test before and after each fix and stop after
three attempts. The workflow runs those tests itself and enforces a three-call
limit. A direct agent's internal retries are not independently enforceable.
The independent grader checks protected files, repeats five visible tests and
checks seven hidden cases on a clean copy. Only a completed command and passing
grader count as success. A fast failure is not a speedup.

## Charts

All 30 runs shown passed the task checks. Each bar averages three runs with
GPT-6.3 Astra requested. All Codex runs shown used `--yolo`; six earlier
bugfix trials with default permissions failed.

![Feature Lite took 10.3% less time with Pi and 16.5% less with Codex than direct runs. Full took longer with both.](charts/benchmark-time.svg)

![Feature Lite used 32.7% fewer tokens with Pi but 1.2% more with Codex. Totals include cache reads.](charts/benchmark-tokens.svg)

## Bugfix results

**2 January 2027** · DFL 0.10.0 · Pi 1.12.0 · Codex CLI 0.180.0

Each cell shows **wall time in seconds / total tokens**. Each row represents
three independent attempts at the same task, not three different tasks.

| Variant | Run 1 | Run 2 | Run 3 | Passed |
| :--- | ---: | ---: | ---: | ---: |
| Pi | 17.526 / 28,894 | 16.860 / 29,042 | 19.517 / 29,038 | 3/3 |
| Pi + DFL | 15.169 / 18,201 | 13.045 / 18,241 | 13.034 / 18,238 | 3/3 |
| Codex (`--yolo`) | 19.317 / 50,839 | 17.212 / 51,159 | 18.982 / 50,918 | 3/3 |
| Codex + DFL (`--yolo`) | 13.893 / 52,261 | 13.347 / 38,893 | 16.033 / 38,956 | 3/3 |

**Time fell in all six paired comparisons.** Token use fell in five of six.
In the first Codex pair, DFL used 1,422 more tokens even though it finished
5.4 seconds sooner. With only three pairs per agent, these results describe
this fixture, not typical savings across projects.

**Tokens and cost.** Pi's mean cache reads fell from 22,395 to 11,659 tokens,
while uncached input rose from 6,257 to 6,300. Its mean reported cost fell
from $0.0726 to $0.0658 (−9.4%), less than the 37.1% drop in total tokens.
Codex did not report cost. Pi confirmed `openai-codex/gpt-6.3-astra`; Codex
was asked for `gpt-6.3-astra` but did not confirm the resolved model.

**Permissions.** In the original block, both Codex variants failed grading
on every run. Direct Codex averaged 27.74 s and 92,813 tokens (0/3); Codex
with DFL averaged 42.61 s and 137,032 tokens (0/3). The cause was not recorded.
We repeated the entire Codex comparison separately with `--yolo` on both sides,
disabling approvals and sandboxing. The [charts](#charts)
use that second block for Codex and the original block for Pi. The runner
does **not** enable `--yolo` by default.

## Feature results

**2 January 2027** · Same tool versions and model settings as the bugfix task.
All Codex variants used `--codex-yolo`. Pi confirmed the requested model;
Codex did not report the resolved ID.

The [assignment](fixtures/feature/README.md) adds coupon redemption to an order
module. The [shared prompt](prompts/feature.md) requires new tests. We reran
all three strategies in random order within each of three blocks. Only this
18-run series is used for the feature charts.

- **Direct:** one agent plans, implements, runs tests and reviews its work.
- **[DFL Lite](workflows/feature-lite.dfl):** one agent plans, implements and
  reviews its work. DFL runs tests and retries only on failure.
- **[DFL Full](workflows/feature.dfl):** separate sessions plan, implement and
  review. DFL runs tests and retries on failure or review rejection.

Both workflows allow three attempts. Neither needed a retry.

| Variant | Run 1 · s / tokens | Run 2 · s / tokens | Run 3 · s / tokens | Passed |
| :--- | ---: | ---: | ---: | ---: |
| Pi | 45.614 / 52,997 | 45.938 / 52,091 | 48.674 / 53,237 | 3/3 |
| Pi + Lite | 41.320 / 35,570 | 44.529 / 35,720 | 39.932 / 35,223 | 3/3 |
| Pi + Full | 74.816 / 72,465 | 71.850 / 73,383 | 82.123 / 80,893 | 3/3 |
| Codex | 42.236 / 70,547 | 38.420 / 71,217 | 44.584 / 70,551 | 3/3 |
| Codex + Lite | 34.444 / 71,889 | 34.635 / 71,082 | 35.553 / 71,894 | 3/3 |
| Codex + Full | 63.743 / 151,732 | 59.364 / 140,154 | 69.487 / 151,380 | 3/3 |

**Lite took less time than Direct in all six pairs.** Pi's mean reported cost
was $0.150 for Direct, $0.133 for Lite and $0.314 for Full. With Codex, Lite
used 850 more tokens on average than Direct: cache reads increased by 1,225
while uncached input and output together fell by 375.

<details>
<summary>Earlier 12-run pilot: Direct vs Full, before adding Lite</summary>


| Variant | Run 1 · s / tokens | Run 2 · s / tokens | Run 3 · s / tokens | Passed |
| :--- | ---: | ---: | ---: | ---: |
| Pi | 48.046 / 52,865 | 46.842 / 59,088 | 43.496 / 52,094 | 3/3 |
| Pi + DFL | 72.622 / 79,114 | 71.627 / 75,041 | 71.449 / 70,542 | 3/3 |
| Codex | 41.035 / 71,560 | 36.333 / 56,203 | 47.862 / 72,152 | 3/3 |
| Codex + DFL | 62.857 / 151,766 | 62.728 / 152,639 | 66.935 / 152,058 | 3/3 |

**All six pairs took longer and used more tokens with three sessions.** Pi's
mean reported cost rose from $0.159 to $0.312 (+96.2%). For Codex, cache reads
rose from 58,216 to 133,972 tokens per run; cost was unavailable.

</details>

The grader checks protected files, visible tests, at least one passing new
unittest and hidden checkout cases. It does not score test coverage, review
quality or maintainability. These results compare ways to organize work,
not the runtime overhead of DFL alone. Because the task and workflow both
changed from the bugfix experiment, the difference cannot be attributed to
project complexity alone.

## Regenerate the charts

Pass the Pi and Codex bugfix files (the same file twice for a combined run),
then the six-variant feature file. The README charts require three passing trials
per variant, matched blocks and models, and Codex runs marked `yolo: true`.
Use the full report below for failed trials or different permissions.

```sh
python3 benchmarks/scripts/charts.py PI_BUGFIX.jsonl CODEX_BUGFIX.jsonl FEATURE.jsonl benchmarks/charts
```

## Results

The runner prints the output directory under `benchmarks/results/`, appends
`runs.jsonl` and updates `report.md` after each trial. Exit 1 indicates at least
one failed trial or missing total. Regenerate a report without agent calls:

```sh
python3 benchmarks/scripts/report.py benchmarks/results/RUN_DIRECTORY/runs.jsonl
```

- Requested model is passed to both paths. Observed IDs come from assistant
  events, including Pi's temporary DFL logs. Codex may not report the resolved
  model. `Requested only` does not confirm the backend model. Mixed or mismatched
  IDs suppress comparisons. Raw streams and prompts are not saved in results.
- Wall time includes startup, tool calls and orchestration, not fixture setup or
  grading. Calls count agent invocations, not model turns. Compare within each
  adapter. Three blocks are a smoke test, not evidence of general efficiency.
- Input excludes cache reads. Total includes cache reads and any Pi cache writes;
  reasoning is not added twice. DFL totals are checked against attempt logs.
  Missing usage (including timeouts) is unknown, not zero. Cost is reported only
  when available. Negative time or token deltas mean lower use with DFL.
- Offline checks: `python3 benchmarks/scripts/test_benchmark.py` runs synthetic
  event, grading, reporting and configuration checks. It does not launch agents.
