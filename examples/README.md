# DFL examples

Start in the DFL checkout. Each file has a command and comments explaining the important steps. `dfl exec` prints the returned value. Use `dfl run` instead for progress, logs and resumable runs. Pass `--workspace /path/to/project` to work on another checkout. DFL creates a run directory even for examples that do not edit project files.

## Test workflows with mocks

Run `(cd examples/tests && dfl test)`. The [test examples](tests/)
pair each workflow with a commented suite. No agents or shell commands run.

## Try without a model

```sh
dfl exec examples/bash.dfl --param path=src
dfl exec examples/param-fail.dfl --param scope=staged
dfl exec examples/control-flow.dfl --workspace /path/to/js-project
```

- [Git history](bash.dfl) returns the last five commits for a literal path, including paths with spaces. It does not interpret the path as shell code.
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

The first declaration imports `team.writer` and `team.qa.reviewer`. The second gives the reviewer its inner `qa` prefix. Its [instructions](lib/quality/reviewer.md) live beside [the agent](lib/quality/agents.dfl). The [hidden compatibility check](include-hidden.dfl) imports the same reviewer directly as `qa.reviewer`.

`include` paths start beside the **source file**. `run-file` paths start in the **workspace**. To see the difference, run the [parent workflow](run-file.dfl) from this repository root:

```sh
dfl exec examples/run-file.dfl --prompt 'Support JSON output for dfl info'
```

The parent passes a change plan from one child to another and returns both the plan and the compatibility review. The hidden child can also run by path.

## Choose a focused example

The examples below use Pi or Codex. Instructions describe expected behavior; they do not enforce permissions. Review the adapter settings first. For the DFL-specific examples keep this checkout as the workspace.

| File | Input and result |
| --- | --- |
| [hello.dfl](hello.dfl) | Read the project's `README.md` and suggest a first command. |
| [agent-context.dfl](agent-context.dfl) | Extract a manual installation checklist from DFL's README with explicit tool and discovery settings. |
| [agent-output.dfl](agent-output.dfl) | Turn `--param 'report=…'` or a sample incident into a reproducible issue. No handoff files. |
| [external-prompt.dfl](external-prompt.dfl) | Use `--prompt '…'` to request a change plan grounded in DFL sources and tests. |
| [file-options.dfl](file-options.dfl) | Audit the starter descriptions. The workflow enters `examples/` and the agent enters `workflows/`. |
| [params.dfl](params.dfl) | Provide `--param service=api` and optionally `--param env=prod` for a deployment handoff based on repository evidence, not live service data. |
| [parallel.dfl](parallel.dfl) | Get separate recovery and privacy checklists from `docs/runtime.md`. |
| [fix.dfl](fix.dfl) | Run in a Rust Git repository with failing tests. The developer gets the reviewer’s feedback on each retry. On `APPROVED`, the workflow returns the developer’s latest summary. It fails after three rounds without approval. |
| [feature-with-review.dfl](feature-with-review.dfl) | Get a Python function and tests after at most three static review attempts. Inspect the result before running it. |
| [dynamic-workflow.dfl](dynamic-workflow.dfl) | Generate and validate a draft with `skill:dfl` and `dfl` on PATH. The result is a path. Review the file before any execution. |
| [init.dfl](init.dfl) | Sample configuration, not a workflow. Try `dfl check examples/hello.dfl --config examples/init.dfl`. |

Use `dfl check FILE` for static validation. `--dry-run` follows control flow without producing artifacts or real verdicts. It works for `dfl run examples/hello.dfl --dry-run` but can stop at a missing artifact or a review limit in multi-step workflows.

## Use the four starters in your project

[Install the directory](../AI_INSTALL.md#install-the-starter-workflows) including [lib/patch.dfl](workflows/lib/patch.dfl). Run `dfl run` in the project root. [Research](workflows/research.dfl) and [review](workflows/review-changes.dfl) request no project edits. [Feature implementation](workflows/implement-feature.dfl) and [bug fixing](workflows/fix-bug.dfl) share developer and reviewer definitions and can edit files. Start with a clean branch. Only pass trusted Bash commands to `check`. Inspect the resulting diff even if a run fails.
