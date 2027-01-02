# Develop DFL

[DFL](../README.md) · [Language reference](language.md) · [Runtime reference](runtime.md)

## Check the project workflows

Run `dfl test` from this checkout to test all project workflows with mocks
and fixtures. Run `(cd examples/tests && dfl test)` for the example project.

- [Check documentation copies](../.dfl/workflows/check-docs.dfl): `dfl exec .dfl/workflows/check-docs.dfl` compares both skill references with `docs/` without an agent.
- [Check repository invariants](../.dfl/workflows/check-repo.dfl): `dfl exec .dfl/workflows/check-repo.dfl` runs `make check-repo` without an agent. `make check-versions` runs [scripts/check-versions.sh](../scripts/check-versions.sh); `make check-workflows` runs [scripts/check-workflows.sh](../scripts/check-workflows.sh) to format-check, validate and test every DFL file with the working-tree binary.
- [Review staged changes](../.dfl/workflows/review-staged.dfl): `dfl exec .dfl/workflows/review-staged.dfl` sends the staged Git diff to an agent. Check the patch for secrets first.

## Refresh terminal screenshots and the demo

Run `python3 scripts/capture-docs.py` from the repository root with Git,
Cargo, tmux and Pillow 10.4+ installed. The script uses Menlo on macOS;
set `DFL_DOC_FONT` to a monospaced font file on other systems. It builds
DFL, starts a private tmux server and records the picker, workflow graph,
gate, Changes tab and `fix.gif` under `docs/assets/`. The demo edits a
throwaway Git project using a simulated Pi session. It makes no model calls.
Review the images before committing them. The source image `fix.png` is
maintained separately.

## Verify the build

Run `make` at the repository root to list the targets. `make verify` runs
`make check-workflows`, Rust formatting checks, Clippy and the test suite.
`make check-repo` runs the deterministic version and workflow checks.
Both checks work with the Bash 3.2 shipped with macOS.

`make check-workflows` checks formatting for every DFL file and validates
all examples with both `--adapter pi` and `--adapter codex` using
[examples/init.dfl](../examples/init.dfl). Neither agent is launched.
If `find` or `sort` fails, the script stops rather than checking a partial
file list. It uses `dfl test` to discover
suites under `.dfl/tests/` by [header or suffix](runtime.md#dfl-test).
Outside that directory, it runs each `*.test.dfl` separately, including the
examples. Both modes skip integration cases. All checks exclude `.dfl/runs/`
directories at any depth.

Keep the [examples index](../examples/README.md) current. The check requires
an inline Markdown link to each `.dfl` file directly in `examples/` or under
`learn/`, `recipes/` and `workflows/`, excluding `lib/` directories. The
[test project](../examples/tests/) has its own index. Local links in the main
index must resolve, including links to scripts, schemas and other resources.

The tests check that the CLI, authoring skill and VS Code extension share
the version in `Cargo.toml`.
After editing the language or runtime reference in `docs/`, run `make sync-docs`
before verification. It overwrites the two bundled skill copies. See [AGENTS.md](../AGENTS.md#development-rules)
for installation overrides and the equivalent Cargo commands.

### Test the starter workflows with real shell steps

To test [Implement a feature](../examples/workflows/implement-feature.dfl) and
[Investigate and fix a bug](../examples/workflows/fix-bug.dfl), run this command
from the repository root on Unix with Cargo, Bash and `sh` installed:

```sh
cargo test --test program patch_workflows_
```

These [integration tests](../tests/program.rs) use temporary workspaces and
local scripts via `--agent-command`. No model credentials are needed. The
starters are separate from the review loop in the
[workflow testing guide](writing.md#test-workflows-without-agents).

Two tests run `dfl exec` with a preset check exit status for each attempt.
They verify that the check passes and the reviewer approves **on the same
attempt**. They also cover the retry limit and blocked, invalid or missing
reviews.
