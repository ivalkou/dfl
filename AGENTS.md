# DFL project rules

DFL (Dark Factory Language) is a minimal S-expression DSL for agent workflows.
The runtime and CLI use the Rust standard library only.

## Sources of truth

Consult the relevant contract before changing behavior. Correct the original
and its tests together; link to the contract instead of copying option lists,
defaults or CLI syntax into this file.

| Changing | Read first |
| --- | --- |
| Parser, validation, execution | [Language specification](docs/language.md#find-a-form), [grammar](docs/language.md#grammar) and [test suites](docs/language.md#test-suites) |
| CLI, configuration, defaults | [CLI](docs/runtime.md#cli) and [config lookup and precedence](docs/runtime.md#config-lookup-and-precedence) |
| Dashboard, gates, recovery | [Interactive sessions](docs/runtime.md#interactive-sessions), [gate](docs/runtime.md#dfl-gate) and [resume](docs/runtime.md#dfl-resume) |
| Workspace and publication | [Paths](docs/language.md#paths-and-workspaces), [isolation](docs/runtime.md#run-isolation) and [publication](docs/runtime.md#recover-or-publish-isolated-work) |
| Logs, snapshots, machine output | [Path and log resolution](docs/runtime.md#path-and-log-resolution) and [JSONL events](docs/runtime.md#jsonl-events) |
| Agents and adapters | [Agent declarations](docs/language.md#agent-declarations), [environment](docs/runtime.md#agent-environment), [Pi](docs/runtime.md#built-in-pi-adapter) and [Codex](docs/runtime.md#built-in-codex-adapter) |

## Core invariants

- Keep the language minimal and closed. Check existing forms first. Do not
  add forms, keys, functions, dependencies or abstraction layers without a
  clear need and an explicit request. Reject unknown forms and expressions.
  No user-defined functions, macros or `eval`.
- One source file describes one workflow, library or test suite. Do not
  restore `process`, `--process` or `:process`. Workflow authoring belongs to
  the external [DFL skill](.agents/skills/dfl/SKILL.md), not a built-in
  meta-agent or `generate` form.
- Use English for project instructions, documentation, examples, script
  prompts, source comments and all CLI, diagnostic, log and dry-run text.
- Use `gate`, not `ask-human`. Persist the request and release the lock.
  Only the foreground CLI prompts. Approval continues execution; it does not
  itself publish. Rejection does not undo edits. Show execution mode and
  publication policy. Keep **[3] Changes** read-only and **[4] Artifacts**
  editable only for declared writable files at gates. Never offer Apply or
  Discard during gate review.
- Keep execution and publication separate. Preserve a single launch baseline,
  explicit publication policy, one-time three-way apply and Git conflict
  state. Never republish a run. External diff viewers get disposable copies,
  never live files. Isolation is not a sandbox.
- Check canonical path containment, including symlinks. Keep credentials out
  of source snapshots and logs. Treat journals, agent output and private
  correction sessions as sensitive.
- Preserve replay semantics. Resume and Retry use recorded settings, saved
  sources and completed steps; Rerun starts fresh. Interrupted work can run
  again. Preserve deterministic parallel output order and loop progress by
  input index. Keep older journals recoverable.
- Implement built-in adapters in `src/adapters/` in Rust, without shell
  wrappers or external crates. Preserve shared behavior and document adapter
  differences. Do not choose a model on the adapter's behalf. Never enable
  Codex `--yolo` without explicit consent. Never copy authentication files
  into a temporary `CODEX_HOME`. Keep live previews separate from final
  answers and never log raw reasoning.
- Keep checks and mock tests free of real agent calls. Real commands in test
  suites require explicit integration opt-in and trusted code. Temporary
  workspaces are not sandboxes.

## Development rules

1. Route errors through `src/error.rs` using `Error` with a phase and `Span`.
   Add positive and negative tests for behavior changes. Put unit tests in
   the affected modules and integration tests in `tests/program.rs`.
2. For language, CLI or configuration changes, review both specifications,
   `README.md`, `AI_INSTALL.md`, the practical guides in `docs/`, examples,
   `SKILL.md`, all affected [skill guides](.agents/skills/dfl/references/),
   editor integrations and tests in the same change. Update each affected
   surface. Keep keywords aligned in `editors/emacs/dfl-mode.el`,
   `editors/nvim/` and `editors/vscode/`.
3. Keep standalone scripts in `scripts/` subdirectories, separate from `.dfl`
   files. After editing workflows, libraries, suites or config, run `dfl fmt FILE...`,
   then `dfl check FILE` separately for each. For read-only review use
   `dfl fmt --check FILE...`. Preserve comments, parsed values and formatter
   idempotence. See the [formatter contract](docs/runtime.md#dfl-fmt).
4. Edit `docs/language.md` and `docs/runtime.md` as originals. Check both
   copies in `.agents/skills/dfl/references/` for independent edits and
   reconcile them **before** `make sync-docs`, which overwrites both copies.
5. Run `cargo fmt`, then `make verify` from the repository root. Without Make,
   run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
   `cargo test`. Fix failures and repeat before pushing. Use Cargo for
   individual builds and tests and `cargo run -- doctor` for the working tree.
   See [development checks](docs/development.md).
6. After verification use `make install` for the CLI and skill, or
   `make install-cli` for CLI-only updates. Verify the installed binary with
   `dfl version` at the intended prefix. Review skipped paths; never replace
   a user copy or redirect a link without permission. Install starter
   workflows only on request. Follow [installation checks](AI_INSTALL.md)
   for custom prefixes, editor support and conflicts.

## Versioning and releases

- For an explicitly requested release, follow the [release workflow](docs/development.md#release-from-dev). Stop at its gate for explicit publication approval. Never infer approval from a request to prepare a release.
- Follow the [versioning policy](CHANGELOG.md#versioning-policy). Record
  user-visible changes under `Unreleased` in the same change. Do not bump
  versions, create a release commit, tag or push during ordinary development.
  A request to commit or push is not a release request.
- When preparing a release, choose one bump for all changes since the last
  release. Explain incompatibilities and migration. Confirm the target before
  a breaking release or the first stable release.
- Set the package version in `Cargo.toml` and let Cargo refresh `Cargo.lock`.
  Match `metadata.version` in `.agents/skills/dfl/SKILL.md` and `version` in
  `editors/vscode/package.json` on every release. Do not hardcode versions in
  install paths or change the lockfile format, Rust requirement, language
  header or journal version just to match the package version.
- Move released entries under `## X.Y.Z — YYYY-MM-DD` using the release date.
  Leave an empty `## Unreleased` above it. Run the development checks and
  verify installed paths and bundled versions. Only tag on request, using
  `vX.Y.Z` on the release commit. Never move a published tag or reuse a
  released version number.
