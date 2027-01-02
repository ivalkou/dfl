# Test workflow behavior

For each consequential decision, name the input, expected outcome and work
that must **not** happen. Start with one successful path and one meaningful
failure. Add cases for the risks present, not every possible combination:

| Feature | Cases worth keeping |
| --- | --- |
| Inputs and branching | Missing required file, optional input absent, unknown value, skipped producer |
| Handoffs | Empty output, wrong destination, child failure or missing return |
| Contracts | Invalid input blocks launch; invalid write corrected or budget exhausted |
| Loops | Empty list, malformed list, last allowed success, limit reached |
| Gates | Approval, revision then approval, rejection with no downstream work, choices |
| Commands | Arguments with spaces, error handler, failure without publication of output |
| Parallel work | Distinct outputs, failing branch prevents downstream work; avoid timing assertions |

Assert the returned value or final file, not just a successful status. Mock
external operations instead of reimplementing workflow logic in a test script.
See the [complete suite example](language.md#test-suites).

For the [opening example](authoring.md#start-a-workflow) saved as `brief.dfl`,
put this suite beside it. The error assertion distinguishes the intended
failure from an unrelated setup problem.

```scheme
(dfl 1 :type test)
(test "stop before editing when drafting fails"
  :workflow "brief.dfl"
  :params ((topic "Tides"))
  (mock writer :error "draft unavailable")
  (expect :error "draft unavailable")
  (expect :calls editor 0))
```

## Build and run the suite

- Save a [test suite](language.md#test-suites) beside the workflow or in the
  corresponding `.dfl/tests/` directory. Start with
  `(dfl 1 :type test)`. Give each case a unique name and a relative `:workflow`.
- Prepare inputs with `fixture`. Use `mock` for an agent, `mock-shell` for
  shell steps and `mock-script` for scripts. `mock-run` takes precedence for a
  named run without changing agent counts or order. Use `"run:draft"` to check
  just the alias. Children run with the case's mocks unless you replace one
  with `(mock-file "plan.dfl" :output "...")`; count `"run-file:plan.dfl"`.
- Drive loops with `:outputs` or use `:responses` for per-call `:output` and
  `:writes` or `:error`. Missing or exhausted required mocks always fail.
  For gates use `(mock-gate review :decision reject :comment "Wait")` with
  `(expect :status rejected)`, or a sequence of `revise` with a comment then
  `approve`. Count `"gate:review"` to check rounds. Mock choice approval with
  `(mock-gate checks :decision approve :select (unit docs) :custom "Check links")`
  when the gate permits both multiple answers and custom text.
- Include at least one `expect` per case. Check zero calls for a skipped branch
  or an error substring for an expected failure. Use `:args`, `:env` and
  `:prompt-contains` to match any call. Check final files with `:file`,
  `:file-contains`, `:artifact` or `:artifact-contains`. Use `:exists` or
  `:absent` with a case-base path or an artifact locator.
- Bare `dfl test` runs project suites. Use `--scope user` or `--scope all` for
  user suites or both. DFL looks beside the suite, then in project and user
  workflow directories. User suites skip the project directory. Check counts:
  no suites also gives exit status zero.
- Format and check the suite, then run `dfl test FILE`. Report case failures
  separately from syntax errors. Mocks do not verify adapter behavior.
- Ordinary runs skip `:integration #t` cases. Only those cases may use
  `(real-script build)` or `(real-shell check)`; omit a name to allow unnamed
  steps of that kind. `--integration` includes ordinary cases too. Get approval
  and review trusted workflows and scripts first. The temporary workspace is
  not a sandbox. Never enable real commands to work around missing mocks.
