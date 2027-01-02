# DFL examples

**[Learn](learn/)** · [Recipes](#recipes) · [Installable workflows](#use-the-four-starters-in-your-project) · [Testing](#test-workflows-with-mocks) · [Language index](#language-coverage)

Start in the DFL checkout. These first three commands need no AI credentials:

```sh
dfl exec examples/learn/basics/return.dfl                 # Hello, DFL!
dfl exec examples/learn/control-flow/if.dfl --param style=short  # Hi!
dfl run examples/learn/gates/choice.dfl                   # Pick Brief → Highlights only
```

`dfl exec` prints the result. `dfl run` shows progress and supports resume.
Both create run logs. Pass `--workspace /path/to/project` to change the workspace.

## Learn step by step

| Try | What to look for | Requires |
| --- | --- | --- |
| [Return](learn/basics/return.dfl) → [Failure](learn/basics/failure.dfl) | Compare a returned string with an intentional nonzero exit. | DFL |
| [Branch](learn/control-flow/if.dfl) → [Loop](learn/control-flow/for-in.dfl) | Change a parameter, then see how `return` stops at the first match. | DFL |
| [Retry](learn/control-flow/until.dfl) · [Two tests](learn/control-flow/until.test.dfl) | The second attempt returns `xx`. Mock a stuck producer to hit the limit. | Bash for the workflow only |
| [Parallel commands](learn/parallel/shell.dfl) → [Nested loops](learn/control-flow/nested-loops.dfl) | View two independent branches, then check files two at a time. | Bash |
| [One choice](learn/gates/choice.dfl) · [Multiple](learn/gates/multiple.dfl) · [Free text](learn/gates/custom.dfl) | Compare selecting an ID with entering the same text. | Terminal |
| [Private draft](learn/execution/isolated.dfl) | Review a change before deciding whether to publish it. | Bash, Git |
| [First agent](hello.dfl) → [Handoff](learn/agents/handoff.dfl) · [Tests](learn/agents/handoff.test.dfl) | Pass a reply as text and a draft as a validated artifact. | Pi or Codex for real calls |
| [Dynamic choices](learn/gates/dynamic.dfl) · [Gate tests](learn/gates/choices.test.dfl) | Have an agent propose options, or mock the whole exchange. | Pi or Codex for real calls |

Use `dfl view examples/learn/parallel/shell.dfl --output graph` to see the branches
without executing either command. For agent examples, review permissions first:
Codex does not enforce `:tools` or `:exclude-tools`. Prompts are not access controls.

## Recipes

- **Check a patch** with [Git](recipes/check-patch.dfl), or [choose an install command](recipes/choose-install.dfl) from lockfiles. Try the [lockfile fixtures](recipes/choose-install.test.dfl) without a JS checkout.
- **Draft a PR** with a [shared reviewer](#reuse-a-reviewer-with-include) or [check a review](#check-a-review) against a contract.
- **Review a feature** with a [bounded retry loop](recipes/review-feature/feature-with-review.dfl) or its [mock suite](recipes/review-feature/feature.test.dfl). Compare [fix.dfl](fix.dfl), which edits a Rust project and relies on a reviewer verdict, with [fix-bug](workflows/fix-bug.dfl), which also supports a check command.
- **Generate a workflow** as a [draft](recipes/generate-workflow.dfl). Inspect the source before running it.

[Patch checks](recipes/check-patch.dfl), [PR drafts](learn/composition/include.dfl)
and [Review local changes](workflows/review-changes.dfl)
require direct execution (`:isolate #f`) to compare the original Git index
and working tree. [Git history](learn/basics/shell.dfl) also requires direct execution:
an isolated snapshot has no parent commits, so `git log` cannot show the
project's history. If your configuration enables isolation, pass `--no-isolate`
to `dfl run` or `dfl exec`.

## Review a private change

Use a clean Git checkout without `draft.txt`. Run `dfl run examples/learn/execution/isolated.dfl --no-auto-apply`.
The private copy now contains `draft.txt`; the original does not. Replace `ID`
with the run ID and inspect `dfl diff ID`. Choose **one**: `dfl apply ID` to
publish the reviewed change, or `dfl discard ID` to remove the private copy.
Neither action is required to finish the example.

## Test workflows with mocks

Start with `dfl test examples/learn/control-flow/until.test.dfl` for a successful
retry and a failure at the attempt limit. The [research suite](research.test.dfl)
shows how to test a starter without installing it.

Run `(cd examples/tests && dfl test)`. The [test examples](tests/)
pair each workflow with a commented suite. No agents, shell commands or
scripts are executed. The 16 cases cover agents, shell and script steps,
mocks, failure handling, parameters and artifacts.

Run `dfl test examples/steps.test.dfl` for [named runs, child calls and
gate decisions](steps.test.dfl). The last two cases are skipped by default.
Review [the script workflow](learn/composition/run-script.dfl), [line counter](learn/composition/scripts/count-lines.sh)
and [gate demo](learn/gates/revision.dfl) before adding `--integration`. This runs all
cases, including a real script and real shell commands. The temporary
workspace is not a sandbox.

## Try without a model

```sh
dfl run examples/learn/control-flow/nested-loops.dfl
dfl exec examples/learn/basics/shell.dfl --param path=src
dfl exec examples/learn/composition/run-script.dfl --param path=README.md
dfl exec examples/recipes/check-patch.dfl --param scope=staged
dfl exec examples/recipes/choose-install.dfl --workspace /path/to/js-project
```

- [Git history](learn/basics/shell.dfl) returns the last five commits for a literal path, including paths with spaces. It does not interpret the path as shell code.
- [Helper scripts](learn/composition/run-script.dfl) needs no model, but it executes scripts.
  It first runs the bundled resource `#"scripts/count-lines.sh"`, then runs
  `examples/learn/composition/scripts/count-lines.sh` from the selected workspace. **Review the
  workspace file before running the example and proceed only if you trust it.**
  With `--workspace`, that file may differ from the bundled script. Finally,
  the workflow creates `echo.sh` in the run's artifacts and runs it with Bash
  via `:interpreter`. It passes arguments through `:args`, sets environment
  values through `:env` and demonstrates a timeout. With `--param path=-`,
  the bundled line counter reads the workspace file named `-`, not standard
  input. It returns zero for empty or whitespace-only files. A read error in
  the resource script triggers `:on-fail` instead of returning a count.
- [Patch checks](recipes/check-patch.dfl) runs `git diff --check` on `staged` or `unstaged` lines. Try `scope=both` to see a validation failure.
- [Lockfile selection](recipes/choose-install.dfl) recommends an install command for npm, pnpm or Yarn. It never runs the command. Multiple recognized lockfiles stop the workflow.

## Check a review

[Validate an existing review](learn/contracts/validate-review.dfl) without a model. Save this
as `review.md` in a scratch workspace:

```markdown
# Review
## Verdict
FAIL
## Findings
The brief gives no acceptance criteria.
```

```sh
dfl exec examples/learn/contracts/validate-review.dfl --workspace /path/to/scratch
```

`FAIL` passes the [contract](learn/contracts/lib/documents.dfl); `FAIL.` does not. This checks
structure, not approval. To [generate a review](learn/contracts/markdown.dfl), put
`brief.md` in the workspace and run the following command. The agents need
permission to write the requirements artifact and replace `review.md`.
The reviewer has up to two correction turns in the same conversation.

```sh
dfl run examples/learn/contracts/markdown.dfl --adapter pi --workspace /path/to/scratch
```

For structured output, use the same `brief.md` with [JSON review](learn/contracts/json.dfl).
It writes `review.json` and checks the [schema](learn/contracts/schemas/review.schema.json)
before the editor reads it. Run the [mock suite](learn/contracts/json.test.dfl)
to compare a successful correction with a second invalid response.

## Try a gate without an agent

[learn/gates/revision.dfl](learn/gates/revision.dfl) generates a CSV export proposal with Bash. No
model, credentials or input files are needed. From the repository root:

```sh
dfl view examples/learn/gates/revision.dfl --output tree
dfl run examples/learn/gates/revision.dfl --no-isolate
```

Follow the [interactive review guide](../docs/gates.md) to request a revision,
edit the proposal and approve it or leave the decision for later.

For a separate noninteractive run, use JSONL and explicit actions:

```sh
dfl run examples/learn/gates/revision.dfl --no-isolate --output jsonl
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

[learn/gates/approval.dfl](learn/gates/approval.dfl) pauses before accepting a proposal. In a scratch
workspace, create `proposal.md` with `# Proposal`, then `## Why` and
`## Impact` in that order, each with a paragraph. From the repository root:

```sh
dfl run examples/learn/gates/approval.dfl --workspace /path/to/scratch --output jsonl
# Exit 3: replace ID and RID with the run and request IDs from gate_pending.
dfl gate ID --workspace /path/to/scratch --output jsonl
dfl gate ID approve --request RID --workspace /path/to/scratch
```

Only approve after reviewing the file. If you edit it, use `refresh` first
and inspect the new request. Instead of approval, `revise "Explain downtime"`
starts the editor agent and opens a new round, or `reject` ends the run
(exit `4`). See the [CLI protocol](../docs/runtime.md#dfl-gate).

## Reuse a reviewer with `include`

[Draft a pull request](learn/composition/include.dfl) takes one snapshot of tracked changes against HEAD, has a writer draft the description, then asks a reviewer to find unsupported claims. The writer returns revised Markdown, not a published PR. A clean checkout returns before any agent call. Check the diff for secrets before using a model.

```sh
dfl check examples/learn/composition/include.dfl
dfl exec examples/learn/composition/include.dfl --no-isolate --param 'task=Explain the CLI changes'
```

```scheme
;; examples/learn/composition/include.dfl
(include (team #"lib/team.dfl"))

;; examples/learn/composition/lib/team.dfl
(include (qa #"quality/agents.dfl"))
```

The first declaration imports `team.writer` and `team.qa.reviewer`. The second gives the reviewer its inner `qa` prefix. Its [instructions](learn/composition/lib/quality/reviewer.md) use `#"reviewer.md"` beside [the agent](learn/composition/lib/quality/agents.dfl). The [hidden compatibility check](learn/composition/include-hidden.dfl) imports the same reviewer directly as `qa.reviewer`.

The `#"lib/team.dfl"` resource starts beside the **declaring file**,
`examples/learn/composition/include.dfl`. A plain `(include "lib/team.dfl")` would instead
look under the **program workspace**. For static imports, `dfl check` uses
`--workspace` as the base (default: launch directory) and applies the workflow
header's `:workspace` relative to that base.

To compare workspace and resource paths in `run-file`, run the
[parent workflow](learn/composition/run-file.dfl) from this repository root:

```sh
dfl exec examples/learn/composition/run-file.dfl --prompt 'Support JSON output for dfl info'
```

The first child uses the workspace path `examples/learn/agents/external-prompt.dfl`; the
second uses `#"include-hidden.dfl"` beside the parent. The parent passes a
change plan from one child to another and returns both the plan and the
compatibility review. The hidden child can also run by path.

## Choose a focused example

The examples below use Pi or Codex. Instructions describe expected behavior; they do not enforce permissions. Review the adapter settings first. For the DFL-specific examples keep this checkout as the workspace.

| File | Input and result |
| --- | --- |
| [hello.dfl](hello.dfl) | Read the project's `README.md` and suggest a first command. |
| [learn/agents/agent-context.dfl](learn/agents/agent-context.dfl) | Extract a manual installation checklist from DFL's README with explicit tool, discovery, Pi flag and Codex flag settings. |
| [learn/agents/agent-output.dfl](learn/agents/agent-output.dfl) | Turn `--param 'report=…'` or a sample incident into a reproducible issue. No handoff files. |
| [learn/agents/external-prompt.dfl](learn/agents/external-prompt.dfl) | Use `--prompt '…'` to request a change plan grounded in DFL sources and tests. |
| [learn/execution/file-options.dfl](learn/execution/file-options.dfl) | Audit the starter descriptions. The workflow enters `examples/`, the agent enters `workflows/` with excluded tools, and logs go to `.dfl/file-logs`. |
| [learn/basics/params.dfl](learn/basics/params.dfl) | Provide `--param service=api` and optionally `--param env=prod` for a deployment handoff based on repository evidence, not live service data. |
| [learn/parallel/agents.dfl](learn/parallel/agents.dfl) | Get separate recovery and privacy checklists from `docs/runtime.md`. |
| [fix.dfl](fix.dfl) | Run in a Rust Git repository with failing tests. The developer gets the reviewer’s feedback on each retry. On `APPROVED`, the workflow returns the developer’s latest summary. It fails after three rounds without approval. |
| [recipes/review-feature/feature-with-review.dfl](recipes/review-feature/feature-with-review.dfl) | Get a Python function and tests after at most three static review attempts. Inspect the result before running it. |
| [recipes/generate-workflow.dfl](recipes/generate-workflow.dfl) | Generate and validate a draft with `skill:dfl` and `dfl` on PATH. If interrupted after generation, `dfl resume` rechecks the saved answer and reuses `draft.dfl` only if it is a byte-identical regular file, not a symlink. Review the returned file before running it. |
| [init.dfl](init.dfl) | Sample configuration, not a workflow. Try `dfl check examples/hello.dfl --config examples/init.dfl`. |

## Language coverage

| Capability | Example |
| --- | --- |
| Header metadata, parameters and a validation failure | [learn/basics/params.dfl](learn/basics/params.dfl) |
| Hidden workflow and resource agent text | [learn/composition/include-hidden.dfl](learn/composition/include-hidden.dfl), [learn/composition/lib/quality/agents.dfl](learn/composition/lib/quality/agents.dfl) |
| Header `:workspace` and `:log-dir`, agent `:workspace`, `:exclude-tools` | [learn/execution/file-options.dfl](learn/execution/file-options.dfl) |
| `:system-prompt`, empty `:skills` and `:mcp`, `:pi-flags`, `:codex-flags` | [learn/agents/agent-context.dfl](learn/agents/agent-context.dfl) |
| Model profiles with thinking levels | [fix.dfl](fix.dfl), [init.dfl](init.dfl) |
| Nested `include` and re-exported agents | [learn/composition/include.dfl](learn/composition/include.dfl), [learn/composition/lib/team.dfl](learn/composition/lib/team.dfl) |
| Workspace and resource locators in `run-file` | [learn/composition/run-file.dfl](learn/composition/run-file.dfl) |
| Resource, workspace and artifact locators in `run-script` | [learn/composition/run-script.dfl](learn/composition/run-script.dfl) |
| Parameters, templates, block strings and nested outputs | [learn/agents/agent-output.dfl](learn/agents/agent-output.dfl) |
| `shell`, `:env`, `:timeout`, `:on-fail` | [learn/basics/shell.dfl](learn/basics/shell.dfl) |
| `if`, `not`, `and`, `or`, `exists?`, `contains?`, `read-file` | [recipes/choose-install.dfl](recipes/choose-install.dfl) |
| `fail` and parameter validation | [recipes/check-patch.dfl](recipes/check-patch.dfl), [learn/basics/params.dfl](learn/basics/params.dfl) |
| `for-in`, JSON input, nested literal lists and `:parallel` | [learn/control-flow/nested-loops.dfl](learn/control-flow/nested-loops.dfl) |
| `parallel`, named calls and `concat` | [learn/parallel/agents.dfl](learn/parallel/agents.dfl) |
| `seq`, `until`, `:max`, `:on-limit` and `{{output?:...}}` | [recipes/review-feature/feature-with-review.dfl](recipes/review-feature/feature-with-review.dfl), [fix.dfl](fix.dfl) |
| `log`, `return` and child results | [workflows/review-changes.dfl](workflows/review-changes.dfl), [learn/composition/run-file.dfl](learn/composition/run-file.dfl) |
| `:isolate` and manual publication | [Private draft](learn/execution/isolated.dfl) |
| `:choices`, `selected?`, `:multiple`, `:custom`, `mock-gate` | [Choice](learn/gates/choice.dfl), [multiple](learn/gates/multiple.dfl), [custom](learn/gates/custom.dfl), [tests](learn/gates/choices.test.dfl) |
| JSON `:schema` from a file or inline | [Review](learn/contracts/json.dfl), [dynamic choices](learn/gates/dynamic.dfl) |
| `gate`, `:on-revise` and `:on-reject` | [learn/gates/approval.dfl](learn/gates/approval.dfl) |
| `spec`, `validate`, `:retries`, `file` and `artifact` contract bindings | [learn/contracts/markdown.dfl](learn/contracts/markdown.dfl), [learn/contracts/validate-review.dfl](learn/contracts/validate-review.dfl) |
| Test suites with mocks, fixtures, expectations and opt-in real commands | [recipes/review-feature/feature.test.dfl](recipes/review-feature/feature.test.dfl), [steps.test.dfl](steps.test.dfl), [tests/](tests/) |
| Configuration keys and adapter sections | [init.dfl](init.dfl) |
| Starter workflows with artifacts, optional reads and contracts | [workflows/](workflows/) |

Use `dfl check FILE` for static validation. `--dry-run` follows control flow without producing artifacts or real verdicts. It works for `dfl run examples/hello.dfl --dry-run` but can stop at a missing artifact or a review limit in multi-step workflows.

## Use the four starters in your project

[Install the directory](../AI_INSTALL.md#install-the-starter-workflows) including [lib/patch.dfl](workflows/lib/patch.dfl). Run `dfl run` in the project root. [Research](workflows/research.dfl) and [review](workflows/review-changes.dfl) request no project edits. [Feature implementation](workflows/implement-feature.dfl) and [bug fixing](workflows/fix-bug.dfl) share developer and reviewer definitions and can edit files. Start with a clean branch. Only pass trusted shell commands to `check`. Inspect the resulting diff even if a run fails.
