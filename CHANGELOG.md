# Changelog

## 0.2.0 — 2026-12-24

### Added

- Define [Markdown document contracts](docs/language.md#document-contracts)
  with `spec` in workflows or shared libraries. Check the title, section
  order, required content, list sizes and allowed values. Use `:instructions`
  for guidance that DFL does not verify.
- Bind a contract to a file or artifact in `:reads` or `:writes`. DFL adds
  the rules to the agent's task, checks inputs before launch and checks
  outputs before publishing the result. Use `validate` to check an existing
  document without starting an agent.
- Set `:retries` on `run` to let Pi or Codex correct invalid outputs in the
  [same conversation](docs/runtime.md#correction-sessions). Each correction
  receives the validation errors. Resume preserves the remaining budget and
  rejects missing or inconsistent session history.
- Added contract diagnostics to `run.jsonl`, editor highlighting, authoring
  guidance and [examples](examples/README.md).

### Compatibility

Keep `(dfl 1)`. Existing workflows need no changes. Retries default to zero.
External agent commands receive contract instructions in `DFL_AGENT_PROMPT`
but do not support automatic corrections.
