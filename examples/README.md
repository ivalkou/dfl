# DFL examples

Start in the DFL checkout. Each file has a command and comments explaining the important steps. `dfl exec` prints the returned value and still writes logs. Use `dfl run` instead for progress and resumable runs. Pass `--workspace /path/to/project` to work on another checkout. DFL creates a run directory even for examples that do not edit project files.

[Patch checks](param-fail.dfl) and [Review local changes](workflows/review-changes.dfl)
require direct execution (`:isolate #f`) to compare the original Git index
and working tree. [Git history](shell.dfl) also requires direct execution:
an isolated snapshot has no parent commits, so `git log` cannot show the
project's history. If your configuration enables isolation, pass `--no-isolate`
to `dfl run` or `dfl exec`.

## Test workflows with mocks

Run `(cd examples/tests && dfl test)`. The [test examples](tests/)
pair each workflow with a commented suite. No agents, shell commands or
scripts are executed. The 16 cases cover agents, shell and script steps,
mocks, failure handling, parameters and artifacts.

Run `dfl test examples/steps.test.dfl` for [named runs, child calls and
gate decisions](steps.test.dfl). The last two cases are skipped by default.
Review [the script workflow](run-script.dfl), [line counter](scripts/count-lines.sh)
and [gate demo](gate-demo.dfl) before adding `--integration`. This runs all
cases, including a real script and real shell commands. The temporary
workspace is not a sandbox.

## Try without a model

```sh
dfl run examples/for-in.dfl
dfl exec examples/shell.dfl --param path=src
dfl exec examples/run-script.dfl --param path=README.md
dfl exec examples/param-fail.dfl --param scope=staged
dfl exec examples/control-flow.dfl --workspace /path/to/js-project
```

- [Git history](shell.dfl) returns the last five commits for a literal path, including paths with spaces. It does not interpret the path as shell code.
- [Helper scripts](run-script.dfl) needs no model, but it executes scripts.
  It first runs the bundled resource `#"scripts/count-lines.sh"`, then runs
  `examples/scripts/count-lines.sh` from the selected workspace. **Review the
  workspace file before running the example and proceed only if you trust it.**
  With `--workspace`, that file may differ from the bundled script. Finally,
  the workflow creates `echo.sh` in the run's artifacts and runs it with Bash
  via `:interpreter`. It passes arguments through `:args`, sets environment
  values through `:env` and demonstrates a timeout. With `--param path=-`,
  the bundled line counter reads the workspace file named `-`, not standard
  input. It returns zero for empty or whitespace-only files. A read error in
  the resource script triggers `:on-fail` instead of returning a count.
- [Patch checks](param-fail.dfl) runs `git diff --check` on `staged` or `unstaged` lines. Try `scope=both` to see a validation failure.
- [Lockfile selection](control-flow.dfl) recommends an install command for npm, pnpm or Yarn. It never runs the command. Multiple recognized lockfiles stop the workflow.

## Check a review

[Validate an existing review](validate-review.dfl) without a model. Save this
as `review.md` in a scratch workspace:

```markdown
# Review
## Verdict
FAIL
## Findings
The brief gives no acceptance criteria.
```

```sh
dfl exec examples/validate-review.dfl --workspace /path/to/scratch
```

`FAIL` passes the [contract](lib/documents.dfl); `FAIL.` does not. This checks
structure, not approval. To [generate a review](document-contracts.dfl), put
`brief.md` in the workspace and run the following command. The agents need
permission to write the requirements artifact and replace `review.md`.
The reviewer has up to two correction turns in the same conversation.

```sh
dfl run examples/document-contracts.dfl --adapter pi --workspace /path/to/scratch
```

## Try a gate without an agent

[gate-demo.dfl](gate-demo.dfl) generates a CSV export proposal with Bash. No
model, credentials or input files are needed. From the repository root:

```sh
dfl view examples/gate-demo.dfl --output tree
dfl run examples/gate-demo.dfl --no-isolate
```

Follow the [interactive review guide](../docs/gates.md) to request a revision,
edit the proposal and approve it or leave the decision for later.

For a separate noninteractive run, use JSONL and explicit actions:

```sh
dfl run examples/gate-demo.dfl --no-isolate --output jsonl
# Exit 3 is expected. Substitute the run_id and request_id from gate_pending.
dfl gate ID --output jsonl
dfl gate ID revise "Include a UTF-8 example." --request RID
# Exit 3 again. Read the updated proposal and use the NEW request_id.
dfl gate ID --output jsonl
dfl gate ID approve --request NEW_RID
```

Open `.dfl/runs/ID/artifacts/proposal.md` to see the appended feedback.
`result.txt` appears beside it only after a decision: `APPROVED` on success
or `REJECTED` if you start a fresh run and use `dfl gate ID reject "Out of scope."`
(exit 4). To test manual edits, change the proposal, try approval with the old
request, then use `dfl gate ID refresh` and review again. Approval still requires
nonempty `Why` and `Impact` sections. `dfl resume ID` alone cannot approve.

## Review a proposal

[gate.dfl](gate.dfl) pauses before accepting a proposal. In a scratch
workspace, create `proposal.md` with `# Proposal`, then `## Why` and
`## Impact` in that order, each with a paragraph. From the repository root:

```sh
dfl run examples/gate.dfl --workspace /path/to/scratch --output jsonl
# Exit 3: replace ID and RID with the run and request IDs from gate_pending.
dfl gate ID --workspace /path/to/scratch --output jsonl
dfl gate ID approve --request RID --workspace /path/to/scratch
```

Only approve after reviewing the file. If you edit it, use `refresh` first
and inspect the new request. Instead of approval, `revise "Explain downtime"`
starts the editor agent and opens a new round, or `reject` ends the run
(exit `4`). See the [CLI protocol](../docs/runtime.md#dfl-gate).

## Reuse a reviewer with `include`

[Draft a pull request](include.dfl) takes one snapshot of tracked changes against HEAD, has a writer draft the description, then asks a reviewer to find unsupported claims. The writer returns revised Markdown, not a published PR. A clean checkout returns before any agent call. Check the diff for secrets before using a model.

```sh
dfl check examples/include.dfl
dfl exec examples/include.dfl --param 'task=Explain the CLI changes'
```

```scheme
;; examples/include.dfl
(include (team #"lib/team.dfl"))

;; examples/lib/team.dfl
(include (qa #"quality/agents.dfl"))
```

The first declaration imports `team.writer` and `team.qa.reviewer`. The second gives the reviewer its inner `qa` prefix. Its [instructions](lib/quality/reviewer.md) use `#"reviewer.md"` beside [the agent](lib/quality/agents.dfl). The [hidden compatibility check](include-hidden.dfl) imports the same reviewer directly as `qa.reviewer`.

The `#"lib/team.dfl"` resource starts beside the **declaring file**,
`examples/include.dfl`. A plain `(include "lib/team.dfl")` would instead
look under the **program workspace**. For static imports, `dfl check` uses
`--workspace` as the base (default: launch directory) and applies the workflow
header's `:workspace` relative to that base.

To compare workspace and resource paths in `run-file`, run the
[parent workflow](run-file.dfl) from this repository root:

```sh
dfl exec examples/run-file.dfl --prompt 'Support JSON output for dfl info'
```

The first child uses the workspace path `examples/external-prompt.dfl`; the
second uses `#"include-hidden.dfl"` beside the parent. The parent passes a
change plan from one child to another and returns both the plan and the
compatibility review. The hidden child can also run by path.

## Choose a focused example

The examples below use Pi or Codex. Instructions describe expected behavior; they do not enforce permissions. Review the adapter settings first. For the DFL-specific examples keep this checkout as the workspace.

| File | Input and result |
| --- | --- |
| [hello.dfl](hello.dfl) | Read the project's `README.md` and suggest a first command. |
| [agent-context.dfl](agent-context.dfl) | Extract a manual installation checklist from DFL's README with explicit tool, discovery, Pi flag and Codex flag settings. |
| [agent-output.dfl](agent-output.dfl) | Turn `--param 'report=…'` or a sample incident into a reproducible issue. No handoff files. |
| [external-prompt.dfl](external-prompt.dfl) | Use `--prompt '…'` to request a change plan grounded in DFL sources and tests. |
| [file-options.dfl](file-options.dfl) | Audit the starter descriptions. The workflow enters `examples/`, the agent enters `workflows/` with excluded tools, and logs go to `.dfl/file-logs`. |
| [params.dfl](params.dfl) | Provide `--param service=api` and optionally `--param env=prod` for a deployment handoff based on repository evidence, not live service data. |
| [parallel.dfl](parallel.dfl) | Get separate recovery and privacy checklists from `docs/runtime.md`. |
| [fix.dfl](fix.dfl) | Run in a Rust Git repository with failing tests. The developer gets the reviewer’s feedback on each retry. On `APPROVED`, the workflow returns the developer’s latest summary. It fails after three rounds without approval. |
| [feature-with-review.dfl](feature-with-review.dfl) | Get a Python function and tests after at most three static review attempts. Inspect the result before running it. |
| [dynamic-workflow.dfl](dynamic-workflow.dfl) | Generate and validate a draft with `skill:dfl` and `dfl` on PATH. If interrupted after generation, `dfl resume` rechecks the saved answer and reuses `draft.dfl` only if it is a byte-identical regular file, not a symlink. Review the returned file before running it. |
| [init.dfl](init.dfl) | Sample configuration, not a workflow. Try `dfl check examples/hello.dfl --config examples/init.dfl`. |

## Language coverage

| Capability | Example |
| --- | --- |
| Header metadata, parameters and a validation failure | [params.dfl](params.dfl) |
| Hidden workflow and resource agent text | [include-hidden.dfl](include-hidden.dfl), [lib/quality/agents.dfl](lib/quality/agents.dfl) |
| Header `:workspace` and `:log-dir`, agent `:workspace`, `:exclude-tools` | [file-options.dfl](file-options.dfl) |
| `:system-prompt`, empty `:skills` and `:mcp`, `:pi-flags`, `:codex-flags` | [agent-context.dfl](agent-context.dfl) |
| Model profiles with thinking levels | [fix.dfl](fix.dfl), [init.dfl](init.dfl) |
| Nested `include` and re-exported agents | [include.dfl](include.dfl), [lib/team.dfl](lib/team.dfl) |
| Workspace and resource locators in `run-file` | [run-file.dfl](run-file.dfl) |
| Resource, workspace and artifact locators in `run-script` | [run-script.dfl](run-script.dfl) |
| Parameters, templates, block strings and nested outputs | [agent-output.dfl](agent-output.dfl) |
| `shell`, `:env`, `:timeout`, `:on-fail` | [shell.dfl](shell.dfl) |
| `if`, `not`, `and`, `or`, `exists?`, `contains?`, `read-file` | [control-flow.dfl](control-flow.dfl) |
| `fail` and parameter validation | [param-fail.dfl](param-fail.dfl), [params.dfl](params.dfl) |
| `for-in`, JSON input, nested literal lists and `:parallel` | [for-in.dfl](for-in.dfl) |
| `parallel`, named calls and `concat` | [parallel.dfl](parallel.dfl) |
| `seq`, `until`, `:max`, `:on-limit` and `{{output?:...}}` | [feature-with-review.dfl](feature-with-review.dfl), [fix.dfl](fix.dfl) |
| `log`, `return` and child results | [workflows/review-changes.dfl](workflows/review-changes.dfl), [run-file.dfl](run-file.dfl) |
| `gate`, `:on-revise` and `:on-reject` | [gate.dfl](gate.dfl) |
| `spec`, `validate`, `:retries`, `file` and `artifact` contract bindings | [document-contracts.dfl](document-contracts.dfl), [validate-review.dfl](validate-review.dfl) |
| Test suites with mocks, fixtures, expectations and opt-in real commands | [feature.test.dfl](feature.test.dfl), [steps.test.dfl](steps.test.dfl), [tests/](tests/) |
| Configuration keys and adapter sections | [init.dfl](init.dfl) |
| Starter workflows with artifacts, optional reads and contracts | [workflows/](workflows/) |

Use `dfl check FILE` for static validation. `--dry-run` follows control flow without producing artifacts or real verdicts. It works for `dfl run examples/hello.dfl --dry-run` but can stop at a missing artifact or a review limit in multi-step workflows.

## Use the four starters in your project

[Install the directory](../AI_INSTALL.md#install-the-starter-workflows) including [lib/patch.dfl](workflows/lib/patch.dfl). Run `dfl run` in the project root. [Research](workflows/research.dfl) and [review](workflows/review-changes.dfl) request no project edits. [Feature implementation](workflows/implement-feature.dfl) and [bug fixing](workflows/fix-bug.dfl) share developer and reviewer definitions and can edit files. Start with a clean branch. Only pass trusted shell commands to `check`. Inspect the resulting diff even if a run fails.
