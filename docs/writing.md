# Write and test workflows

[DFL](../README.md) · [Language reference](language.md) · [Runtime reference](runtime.md)

For a first workflow, start with the [CLI example](#example-add-a-cli-command-test-it-and-review-the-diff).
To try DFL without a model, jump to [workflow tests](#test-workflows-without-agents).

See [Why DFL?](../README.md#why-dfl) for how workflows complement agent skills.

## Example: add a CLI command, test it and review the diff

Suppose you maintain a Rust CLI and want to add a `count-lines` command.
A coding agent changes the CLI and adds a regression test. DFL runs
`cargo test` and gives a second agent the test log and the diff. **The workflow succeeds only if
the tests pass and the reviewer approves the same attempt.** It allows up to
three attempts.

Save this as `feature.dfl` in a clean Git checkout of your Rust project.
The example assumes that `src/main.rs` and `tests/program.rs` are tracked.
If your paths differ, update `:reads`, `:writes` and `git diff` below.

```scheme
;; Set a default task so the workflow also runs without command-line parameters.
(dfl 1
  :params ((task
             :default
               "Add count-lines FILE. Print the number of lines in a UTF-8 \
                file, including a final line without a newline. Test empty \
                files and files with and without a trailing newline.")))

;; The developer edits the CLI and integration tests in the working tree.
;; The test log and review are absent on the first attempt.
(agent developer
  :model (worker "medium")
  :tools ("read" "edit" "write")
  :instructions "Keep the patch focused. DFL runs the tests."
  :restrictions "Do not commit.")

;; The reviewer gets the actual patch and test log, not the developer's summary.
(agent reviewer
  :model (smart "high")
  :tools ("read")
  :restrictions "Do not edit files.")

;; Check both results after each attempt. Stop after three unsuccessful passes.
(until
  (and (equal? (output "tests") "PASS") (equal? (output "reviewer") "APPROVED"))
  :max 3
  :on-limit
    (fail
      "Tests or review still failing. Inspect the working tree and test log.")

  ;; 1. Implement the feature or address the previous review.
  (run developer
    """
    {{task}}
    Add an integration test.
    On retries:
      - Fix the failures in tests.log.
      - Address this review: {{output?:reviewer}}
    """
    :reads ("Cargo.toml"
            "src/main.rs"
            "tests/program.rs"
            (optional (artifact "tests.log")))
    :writes ("src/main.rs" "tests/program.rs"))

  ;; 2. Capture the patch against HEAD, including changes from earlier attempts.
  (shell
    "git diff HEAD -- src/main.rs tests/program.rs > \
     \"$DFL_ARTIFACTS_DIR/changes.diff\"")

  ;; 3. Keep the full log as a file. Return PASS or FAIL so a failed test
  ;;    triggers another iteration instead of aborting the workflow.
  (shell tests
    """
    if cargo test > "$DFL_ARTIFACTS_DIR/tests.log" 2>&1; then
      echo PASS
    else
      echo FAIL
    fi
    """
    :timeout "5m")

  ;; 4. Review this attempt. Feedback goes back to the developer on the next pass.
  (run reviewer
    """
    Task: {{task}}
    Check changes.diff and tests.log. Verify the behavior and regression test.
    Reply with exactly APPROVED or list specific fixes.
    """
    :reads ((artifact "changes.diff") (artifact "tests.log"))))

;; 5. Leave the patch uncommitted for a human to inspect.
(log "Tests passed and review approved. Inspect the patch with git diff HEAD.")
```

The [block strings](language.md#block-strings) above keep line breaks
and relative indentation. The closing `"""` sets the indentation to remove.
Backslashes are literal, so you can quote shell variables directly.

After [installation](installation.md), format and validate the workflow. Run it in a
disposable branch or worktree. It **modifies source files** and runs tests.
DFL does not roll back changes if an attempt fails.

```sh
dfl fmt feature.dfl
dfl check feature.dfl --adapter pi
dfl view feature.dfl
dfl run feature.dfl --adapter pi
git diff HEAD
```

For Codex, use `--adapter codex` in both `check` and `run`.
**Only Pi enforces the tool lists.**
The `worker` and `smart` profiles come from [your configuration](../examples/init.dfl).
If your list has only `fast` and `smart`, omit the developer's `:model` line
or choose an existing profile. Without a model list, DFL warns and uses the
adapter's default model.

## Test workflows without agents

Use `dfl test` to check how a workflow handles success, retries and failure.
Each case starts in a fresh temporary workspace. DFL runs the workflow logic
but uses mock results for agents and gates. It does not load `init.dfl` or
start agents. By default, shell commands and scripts are mocked too.

Try the [review loop](../examples/recipes/review-feature/feature-with-review.dfl) from the repository root:

```sh
dfl check examples/recipes/review-feature/feature.test.dfl
dfl test examples/recipes/review-feature/feature.test.dfl
```

`dfl check` validates the [suite](../examples/recipes/review-feature/feature.test.dfl) and loads the
workflow. Only `dfl test` runs the cases. The first case checks that the coder
revises the code after a rejection and the workflow returns the revised code:

```scheme
(dfl 1 :type test)

(test
  "return the revised code after approval"
  :workflow "feature-with-review.dfl"
  :params ((task "Implement double(n)."))
  (mock planner :output "Double positive and negative numbers.")
  (mock
    coder
    :outputs ("def double(n): return n" "def double(n): return 2 * n"))
  (mock reviewer :outputs ("REVISE" "APPROVED"))
  (expect :status success)
  (expect :order (planner coder reviewer coder reviewer))
  (expect :calls reviewer 2)
  (expect :return "def double(n): return 2 * n"))
```

The second case checks that the workflow stops after three rejections.
Use `:outputs` for a sequence and `:output` for a reply that repeats. A missing
mock or an exhausted sequence fails the case.

For more control, see the [step tests](../examples/steps.test.dfl). They
use `mock-run` to replace only the final draft, `mock-file` to skip one
child workflow, and `mock-gate` to reject a proposal. `:responses` lets two
calls to the same shell mock write different files. An `:env` expectation
checks that the rejection comment reached the cleanup command.

Run `dfl test examples/steps.test.dfl` to try the mocked cases. The last two
cases use `:integration #t`. Adding `--integration` runs them as well, including
the explicitly allowed script and shell commands. Inspect the sources first:
the temporary workspace is not a sandbox.

For your own project, put suites in `.dfl/tests/` and workflows in `.dfl/workflows/`.
Run `dfl test` from the project root to discover suites recursively. Use
`dfl test --scope user` for `~/.dfl/tests/` or `dfl test --scope all` for both.
If DFL finds no suites, it reports that and exits successfully.

DFL looks for the workflow beside the suite first, then in the project's
workflow directory, then in `~/.dfl/workflows/`. User suites skip the project
directory. See [test suites](language.md#test-suites) and [six worked
examples](../examples/tests/) for fixtures, Bash errors and parallel branches.

## Reuse an agent

Use `agent` to describe **how the agent works**. For rules that apply to every
assignment, put what to do in `:instructions` and what to avoid in `:restrictions`.
You can use either option alone. Neither option restricts access to files or tools.

Use [run](language.md#run) to say **what to do this time** and specify
the inputs and expected files.
Give each call a name before the agent to keep its answer separate:

```scheme
(dfl 1)

(agent reviewer
  :tools ("read")
  :instructions "Cite a file and line for each finding."
  :restrictions "Do not edit files.")

(parallel
  (run api reviewer "Check the public API for breaking changes.")

  (run tests reviewer "Identify gaps in test coverage."))

(return (concat (output "api") "\n" (output "tests")))
```

Both calls use `reviewer`. Without an explicit name, a call replaces the
agent's previous answer on success. Explicit names must be unique across
`run`, `shell`, `run-script` and `run-file` and cannot match agent names. To migrate older
files, move the `:prompt` value (without the keyword), `:reads` and `:writes`
from each declaration to its calls. The old syntax is no longer accepted.

## Share agents between workflows

Use [include](language.md#libraries-and-include) to reuse declarations,
not to run another workflow. In [this example](../examples/learn/composition/include.dfl),
`(include (team #"lib/team.dfl"))` imports `team.writer` and
`team.qa.reviewer`. The [team library](../examples/learn/composition/lib/team.dfl) imports the
reviewer with the prefix `qa`. Its [instructions](../examples/learn/composition/lib/quality/reviewer.md)
load from a file next to the declaring library, not from the workspace.
The writer drafts a pull request, the reviewer checks it against the same
Git diff, and the writer returns corrected Markdown. Nothing is posted.
The patch may contain private data. Inspect the diff before sharing it with
an adapter. Untracked files are not included.

```sh
dfl check examples/learn/composition/lib/team.dfl
dfl check examples/learn/composition/include.dfl
# From a checkout with tracked changes against HEAD:
dfl exec examples/learn/composition/include.dfl --no-isolate --param task="Explain the CLI changes"
```

Start a library with `(dfl 1 :type library)`. It can contain `agent`, `spec` and
`include` declarations but no steps. The launch picker skips libraries and
[workflows with `:hidden #t`](../examples/learn/composition/include-hidden.dfl). You can still
run a hidden workflow by path or call it with `run-file`.

## Check a Markdown handoff

Bind a [document contract](language.md#document-contracts) to a file or
artifact. DFL adds the rules to the task and checks the result before the next
step. This example allows one correction in the same Pi or Codex conversation:

```scheme
(dfl 1)

(spec summary
  :format markdown
  :title "Summary"
  :sections ((section "Key points" :min-items 2)))

(agent writer)

(run writer
  "Summarize notes.md."
  :reads ("notes.md")
  :writes ((file "summary.md" :spec summary))
  :retries 1)
```

To check an existing file without a model, replace the agent and call with
`(validate summary "summary.md")`. DFL checks the title, sections and items,
not the accuracy of the summary. `dfl check` checks the workflow, not the file.
See the [shared review contracts](../examples/README.md#check-a-review).

## Check a JSON handoff

For structured data, put the [JSON schema](language.md#json-schemas) in a
resource file. Use the same bindings and correction budget as for Markdown:

```scheme
(dfl 1)
(spec review :format json :schema #"schemas/review.schema.json")
(agent reviewer)
(run reviewer "Review patch.diff and write review.json without code fences."
  :reads ("patch.diff")
  :writes ((file "review.json" :spec review))
  :retries 1)
```

`dfl check` checks the schema. To check the document without running the
agent, replace the agent and call with `(validate review "review.json")`.

## Format DFL files

[`dfl fmt`](runtime.md#dfl-fmt) formats files in place without running
steps. It uses two spaces per level and targets 80 columns by default.
It keeps comments and string values and sorts items inside each `include`.
Use `dfl check` separately to validate each file and its imports.

Run these examples from the DFL checkout:

```sh
dfl fmt examples/fix.dfl examples/init.dfl          # Edit both files
dfl fmt --check examples/fix.dfl examples/init.dfl  # Fail if either needs formatting
dfl fmt --stdout examples/fix.dfl          # Preview one file
dfl fmt --stdin < examples/fix.dfl         # Read stdin and write stdout
```

Formatting `examples/init.dfl` does not select it as the startup config.
Use `dfl fmt --config examples/init.dfl examples/fix.dfl` to apply its settings.
To target 100 columns by default, add `(set :format-width 100)` to your
[startup config](runtime.md#config-lookup-and-precedence).
For example, `dfl fmt --width 100 examples/fix.dfl` skips settings even if you
supply `--config`. Editor rulers are independent.

## What to try next

| If you want to… | Start here |
| --- | --- |
| Get a project introduction from README.md | [First agent call](../examples/hello.dfl) |
| Check a pull request draft with a shared reviewer | [Nested imports](../examples/learn/composition/include.dfl) |
| Pass inputs and reuse answers | [Parameters](../examples/learn/basics/params.dfl) · [Agent outputs](../examples/learn/agents/agent-output.dfl) |
| Run a command and use its output | [Shell steps](../examples/learn/basics/shell.dfl) · [Script files](../examples/learn/composition/run-script.dfl) |
| Run independent tasks together | [Parallel branches](../examples/learn/parallel/agents.dfl) |
| Repeat work until a reviewer approves it | [Feature with review](../examples/recipes/review-feature/feature-with-review.dfl) |
| Call another workflow | [Parent and child workflows](../examples/learn/composition/run-file.dfl) |

Browse the [example guide](../examples/README.md) for commands, inputs and results. Read a workflow before running it: shell
commands and agents can change files. A separate workspace is not a sandbox.
