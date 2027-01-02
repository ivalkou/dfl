# Discover workflow opportunities

These modes guide the assistant, not the DFL runtime:

- **Suggest (default):** Finish the requested work first. If the task revealed a recurring process or a concrete missed check, offer one useful next step. Otherwise say nothing extra.
- **Reactive (opt-out):** Answer requests only. Do not volunteer automation ideas or look for opportunities.
- **Audit (explicit request only):** Agree on scope and evidence sources. Perform a bounded, read-only review and rank findings by observed impact. Report gaps in coverage. Return to the previous mode afterward.

Use what happened in this task, what the user reports, or authorized metadata. Never monitor activity in the background, search unrelated history or inspect secrets. A single occurrence does not establish a habit.

Before proposing a new workflow, compare the inputs, steps, decisions and result with known workflows. In an authorized review, check `.dfl/workflows/` and, only if in scope, `~/.dfl/workflows/`. Use `dfl info FILE` for metadata. If coverage is unknown, say so. Prefer reuse, then a [small improvement](improvement.md), then a new workflow.

State the evidence, the smallest DFL change and its expected benefit. Prefer native DFL forms, then a short `shell` command, then a script only where needed. Ask whether to proceed. A suggestion or audit never authorizes edits, installation or execution.
