# Review a DFL workflow

Review without editing or executing the workflow. Identify the exact file,
configuration, workspace and intended adapters. Follow includes, resources,
children and scripts within scope. Use `dfl info FILE` for inputs and
`dfl view FILE --output tree` for structure. Flag unknown dynamic dependencies.

Trace one successful path and one failing path from input to deliverable:

- **Data:** Does every required output exist on every reaching path? Check
  empty loops, optional reads, failed producers, stale files, repeated aliases,
  child returns and agent versus program workspaces. Does the consumer check
  the same contract? A valid report can still contain a negative verdict.
- **Control:** Check loop termination, correction budgets, swallowed failures,
  parallel writes and child gates. Check the user sees the actual material
  before approving. Could resuming repeat an irreversible operation?
- **DFL first:** Identify scripts, shell logic or model calls duplicating native
  forms. Suggest a replacement only if it preserves behavior and error handling.
  For example, `exists?` does not prove a path is a regular file. Do not
  replace a JSON parser with substring matching.
- **Permissions:** Check unintended publication, untrusted template values in
  commands, unsafe script origins, sensitive data in logs or source snapshots,
  and adapter-specific controls. Instructions and file declarations are not
  access controls. See [configuration](configuration.md).
- **Quality:** Check that roles add distinct value, prompts specify evidence,
  tests assert outcomes and skipped steps, and the design avoids redundant
  model calls. Distinguish correctness problems from optional optimizations.

Run [read-only checks](authoring.md#validate-changes) and relevant ordinary
mock suites. Report findings in severity order: file and line, triggering
input, consequence, minimal fix and a regression test. If none, state what
was checked and what remains unverified. Never pass off a proposal as an edit.
