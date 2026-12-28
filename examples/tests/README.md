# Test a DFL project without an LLM

This directory is a project. Its `.dfl/tests/` suites refer to files in
`.dfl/workflows/` by name. No copies or `../` paths are necessary.

From the repository root:

```sh
cd examples/tests
dfl test
dfl test .dfl/tests/review.test.dfl
```

The first command after `cd` runs all 16 cases. The second runs the three
review cases. Use `dfl test --scope user` for `~/.dfl/tests/` or
`dfl test --scope all` for both projects and user suites.

| Workflow | Test suite | What to look for |
| --- | --- | --- |
| [Route an issue](.dfl/workflows/route.dfl) | [route.test.dfl](.dfl/tests/route.test.dfl) | Override a default, skip a branch and reject invalid input. |
| [Review a release note](.dfl/workflows/review.dfl) | [review.test.dfl](.dfl/tests/review.test.dfl) | Compare a repeated reply with a sequence of replies. Check the retry limit. |
| [Summarize a patch](.dfl/workflows/patch.dfl) | [patch.test.dfl](.dfl/tests/patch.test.dfl) | Mock Git output and check the error handler. |
| [Review a draft file](.dfl/workflows/handoff.dfl) | [handoff.test.dfl](.dfl/tests/handoff.test.dfl) | Supply an input file, check an artifact and simulate missing files. |
| [Compare two reviews](.dfl/workflows/parallel.dfl) | [parallel.test.dfl](.dfl/tests/parallel.test.dfl) | Call one agent twice and combine the two named results. |
| [Run a helper script](.dfl/workflows/script.dfl) | [script.test.dfl](.dfl/tests/script.test.dfl) | Mock `run-script`, check the `"run-script:<name>"` call key and trigger `:on-fail`. |

Each test starts in an empty temporary workspace. DFL runs the workflow logic,
but mocks replace agents, Shell commands and script steps. Parallel branches run in source order during tests. A missing mock fails the test if the workflow reaches it.

**Try a failing assertion:** In a copy of the project, change the first
`(expect :calls writer 1)` in `.dfl/tests/review.test.dfl` to
`(expect :calls writer 2)`. Run the copied suite. The first case should fail
and report the actual count. The other two cases should still pass.

See the [test syntax reference](../../docs/language.md#test-suites). The
`dfl exec` comments in the workflow files show how to run them **without
mocks**. Those commands can start real agents or run shell commands and
scripts.
