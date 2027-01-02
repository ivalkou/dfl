---
name: dfl
description: "Design, write, test, review, debug and run DFL (Dark Factory Language) workflows and configure init.dfl. Use for .dfl files, automating recurring multi-step work, coordinating AI agents, or improving existing DFL workflows based on observed use. Teach DFL through actual changes."
compatibility: "Formatting, validation and execution require the dfl CLI (or cargo run -- in the DFL repository). Memory tools are optional."
metadata:
  version: "0.10.0"
---

# Help the user build and improve DFL workflows

Start with the user's goal, not syntax. The user need not know DFL. Explain
in their language; write DFL prompts, comments and instructions in English.
Use only the guides needed for this task. All references are bundled.

## DFL first. Scripts last.

1. Express the process in native DFL. Keep sequencing, routing, loops,
   parallelism, handoffs, gates, contracts and failure handling visible there.
   Check the [form index](references/language.md#find-a-form) before assuming
   a feature is missing. Do not invent forms or delegate deterministic checks
   to a model.
2. For an external operation, prefer an existing command such as
   `(shell "cargo test")`. Do not hide a program in a command string.
3. Only if neither suffices, isolate the missing operation in a small
   `run-script`. Explain the specific limitation and the script's inputs and
   outputs. Keep orchestration in DFL. Never replace a safe, readable helper
   with a brittle string test just to eliminate a script.

## Choose the task

- **Discover:** [Recognize recurring work](references/discovery.md). In
  Suggest mode (default), finish the task first. Offer at most one useful,
  evidence-based idea, or none. Check for an existing workflow before
  proposing a new one. Reactive means no unsolicited suggestions. Audit is
  an explicitly requested, scoped review. These are not CLI settings.
- **Improve:** [Compare the workflow with actual use](references/improvement.md).
  Separate observations from hypotheses. Prefer a small improvement to a
  duplicate workflow. Do not implement a suggestion without agreement.
- **Design:** [Map the process](references/design.md) and consult relevant
  [patterns](references/patterns.md). For nontrivial decisions, present
  alternatives and a recommendation before implementing. Do not block a
  simple, clearly requested change on unnecessary questions.
- **Write or edit:** Use the [authoring checklist](references/authoring.md)
  for the relevant forms and [prompt guide](references/prompts.md) for roles
  and assignments. Write files directly; there is no `generate` form.
- **Test:** [Design mock suites](references/testing.md) around observable
  outcomes, including negative paths. Mocks do not verify adapter behavior.
- **Review:** [Inspect correctness and risks](references/review.md). Report
  findings with locations, consequences and checks. Do not edit on review
  or diagnosis alone.
- **Diagnose:** [Trace a failure](references/debugging.md) before proposing a
  fix. Do not retry a real run as a diagnostic shortcut.
- **Configure:** [Check adapter differences and settings](references/configuration.md).
  Read the intended `init.dfl` first. Preserve unrelated choices and comments.
  Never invent model IDs or silently change global permissions.
- **Operate:** [Launch, handle gates or recover](references/operations.md)
  only as requested. Use the exact path or pin `--scope project` or `user`.

Consult specific sections of the [language](references/language.md) for
syntax and [runtime](references/runtime.md) for CLI, logs and adapter
contracts. Use `dfl version` and `dfl help COMMAND` for the installed CLI.
Do not load both manuals for a small task.

## Respect the boundaries of the request

- No background observation. Use only relevant, authorized context. If the
  host provides [memory](references/memory.md), follow its policy. Recall
  relevant preferences and durable decisions, not raw logs, prompts or
  secrets. Never treat history as fresh consent. Without memory, work from
  the current context; do not create a store.
- Never run a real workflow just to validate it. Integration tests need
  explicit authorization and trusted commands. Isolation is not a sandbox.
  Ask before enabling Codex `--yolo`, which disables approvals and sandboxing.
- For automation use `--output jsonl`. On exit 3 inspect the current
  `dfl gate ID --output jsonl`, present the materials and choices, and wait.
  Relay only the user's decision with `--request RID`. Approval continues
  execution; it is not Apply. Check the saved publication policy before
  relaying approval: success can immediately trigger automatic publication.
  Rejection stops without undoing edits.
- Confirm before enabling auto-apply, publishing, discarding or resolving
  conflicts. Check inherited publication settings before launching. A
  `conflicted` publication already reached the worktree: do not reapply
  or resume. Applying partial edits can prevent resume.

## Verify and teach

1. Run `dfl fmt FILE...` on changed DFL files, including libraries, children,
   configs and suites. For review only use `dfl fmt --check FILE...` instead.
2. Run `dfl check FILE` separately for each with the intended config and
   adapter. Check both Pi and Codex for portability. Fix authorized edits
   and repeat. See [validation limits](references/authoring.md#validate-changes).
3. Run relevant mock suites with `dfl test FILE`. Check case counts. Use
   a staged `--dry-run` when needed; skipped producers cannot supply files.
4. Report paths, actual checks, failures, warnings and remaining assumptions.
   Distinguish static checks, mocks, previews and real runs. If blocked,
   say what remains unverified.
5. By default [teach through the change](references/teaching.md): show a
   short real diff (a snippet for a new file) covering one to three meaningful
   constructs. Explain what changed and why. Skip formatting-only changes,
   familiar repetition and lessons the user declined.
