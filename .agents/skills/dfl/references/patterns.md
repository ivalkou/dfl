# Native DFL workflow patterns

Save each example as a separate `.dfl` file. The last pattern names two
files to save together. Examples need no input files, scripts or parameters.
Use Pi or Codex for agent answers. Test ideas below use [mock suites](language.md#test-suites),
not live agents. `dfl check` validates declarations, not generated content.

## 1. Sequential handoff

**Use** when the next call needs the previous answer. **Avoid** splitting
one assignment into calls that add no new information or checks.

```scheme
(dfl 1)
(agent writer)
(run draft writer "Explain why ice floats in three sentences.")
(run short writer "Condense this to one sentence: {{output:draft}}")
(return (output "short"))
```

**Pitfall:** Reusing an agent does not carry conversation history. Pass the
answer explicitly. **Test:** Mock an empty `draft`; `short` must not start.

## 2. Parallel review

**Use** for independent checks of the same material. **Avoid** when one
reviewer needs another's findings. This example also demonstrates pattern 3.

```scheme
(dfl 1)
(agent reviewer :instructions "Quote the claim behind each concern.")
(agent editor)
(run proposal editor "Propose a password reset flow in three steps.")
(parallel
  (run safety reviewer "Check for account takeover: {{output:proposal}}")
  (run access reviewer "Check accessibility: {{output:proposal}}"))
(run summary editor "Prioritize these findings: {{output:safety}} / {{output:access}}")
(return (output "summary"))
```

**Pitfall:** Branches share files. Keep reviews in answers or give each a
separate destination. **Test:** Fail one review; `summary` must not run.

## 3. Fan-out / fan-in

**Use** the preceding `parallel` and `summary` when a fixed set of answers
must feed one decision. **Avoid** a fixed branch per item for a variable
list; see pattern 10.

**Pitfall:** Siblings cannot read each other's new outputs. Give each call a
unique key and read both after the join. **Test:** Mock distinct findings
with `mock-run`; expect both keys and exactly one `summary` call.

## 4. Plan then execute

**Use** when an agent must discover the tasks. **Avoid** a planning call
when a literal list already describes the work.

```scheme
(dfl 1)
(agent planner)
(agent tutor)
(run planner "Return only a JSON array of two short questions about tides.")
(for-in question (output "planner")
  (run tutor "Answer in one sentence: {{question}}"))
```

**Pitfall:** DFL checks the entire array for strings, not the requested
count or meaning. Read each answer in the step results; this example does
not return a combined report. **Test:** `[]` makes no calls; `["Why?",1]` fails before
the first answer. A fenced JSON response also fails.

## 5. Generate and validate

**Use** a contracted `:writes` when downstream work requires a document
shape. **Avoid** treating a passing structure check as fact-checking.
This example includes one correction (pattern 7).

```scheme
(dfl 1)
(spec note
  :format markdown
  :title "Packing"
  :sections ((section "Essentials" :min-items 2)))
(agent writer)
(run writer "Write a day hike checklist to the packing.md artifact."
  :writes ((artifact "packing.md" :spec note))
  :retries 1)
(return (read-file (artifact "packing.md")))
```

**Pitfall:** A plain `:writes` path checks existence only. For an existing
file use `validate` instead. **Test:** Supply a matching title and section
with two bullets; expect success on the first call.

## 6. Review and revise

**Use** when a qualitative verdict determines whether to rewrite.
**Avoid** a reviewer for rules a document contract can check.

```scheme
(dfl 1)
(agent writer)
(agent critic)
(until (equal? (output "critic") "PASS")
  :max 3
  :on-limit (fail "No accepted draft after three reviews")
  (run writer "Explain tides to a child. Draft: {{output?:writer}} Feedback: {{output?:critic}}")
  (run critic "Reply only PASS if clear and accurate, else give fixes: {{output:writer}}"))
(return (output "writer"))
```

**Pitfall:** `until` checks after the body. The first draft has no prior
feedback, and `PASS.` is not `PASS`. **Test:** Mock fixes then `PASS` and
expect the second draft. Three negative reviews must fail.

## 7. Bounded correction

**Use** `:retries 1` as in pattern 5 to repair missing or invalid contracted
outputs in the same conversation. **Avoid** it for adapter errors or a new
reviewer's opinion; use pattern 6 for a fresh evaluation.

**Pitfall:** The budget counts extra turns, not total attempts. Edits are not
rolled back. **Test:** Mock one bullet then two; expect two calls and the
corrected file. Two invalid files exhaust the budget.

## 8. Human gate

**Use** when a person must authorize the next step. **Avoid** gates inside
parallel work or for decisions a deterministic expression can make.

```scheme
(dfl 1)
(agent writer)
(run outline writer "Outline a two-minute welcome speech.")
(gate approval "Use this outline for the speech? {{output:outline}}")
(run speech writer "Write the speech from this outline: {{output:outline}}")
(return (output "speech"))
```

**Pitfall:** Approval continues execution, not publication. Rejection does
not undo edits. **Test:** Mock approval and expect one `speech` call; mock
rejection and expect `rejected` with no speech.

## 9. Conditional routing

**Use** `if` for explicit alternatives. **Avoid** silently mapping unknown
input to a valid action.

```scheme
(dfl 1 :params ((format :default "short" :description "short or long")))
(if (equal? (param "format") "short")
    (return "Ice floats because it is less dense than water.")
    (if (equal? (param "format") "long")
        (return "Freezing creates an open crystal structure. Density falls, so ice floats.")
        (fail "Expected short or long")))
```

**Pitfall:** String equality is exact. **Test:** Check the default, `long`
and an unsupported value such as `LONG`.

## 10. Batch processing

**Use** `for-in :parallel N` to cap concurrent independent items. **Avoid**
concurrency when an iteration depends on the preceding result.

```scheme
(dfl 1)
(agent tutor)
(for-in term ("mass" "weight" "density")
  :parallel 2
  (run tutor "Define {{term}} in one sentence starting with '{{term}}:'.")
  (if (not (starts-with? (output "tutor") (concat (param "term") ":")))
      (fail "Missing term label")))
```

**Pitfall:** A loop does not collect answers. Consume each inside the body;
the last update in input order wins after the loop. **Test:** Provide three
correctly labeled answers in input order and expect three calls, not two.

## 11. Research synthesis

**Use** when a conclusion needs traceable evidence. **Avoid** asking for a
consensus when the sources measure different things.

```scheme
(dfl 1)
(agent analyst :instructions "Use only supplied evidence. Keep source IDs.")
(run evidence analyst "Extract rates: [A] 9 of 10 passed. [B] 70 of 100 passed.")
(run report analyst "Compare rates, cite IDs and flag uncertainty: {{output:evidence}}")
(return (output "report"))
```

**Pitfall:** An extraction can lose denominators. **Test:** Mock unequal
sample sizes and check the handoff. Inspect real reports separately for
correct attribution; mocked answers do not establish factual accuracy.

## 12. Reusable components

**Use** a library for shared agents or specs. **Avoid** putting steps in a
library; use `run-file` for an executable child with its own outputs.

`team.dfl`:

```scheme
(dfl 1 :type library)
(agent editor :instructions "Use active voice and preserve all names.")
```

`rewrite.dfl` (beside `team.dfl`):

```scheme
(dfl 1)
(include (team #"team.dfl"))
(run team.editor "Rewrite: The report was signed by Sam.")
(return (output "team.editor"))
```

**Pitfall:** The prefix belongs to the agent name and default output key.
**Test:** Mock `team.editor` and expect its answer. Check that removing the
prefix from the call produces a validation error.
