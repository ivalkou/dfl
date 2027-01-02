# Design from the desired outcome

Start with a concrete example: what does the user supply, what should be true
at the end, and what must never happen? Inspect relevant existing workflows
and project conventions first. Ask only questions that change the design.

1. **Define success.** Name required parameters, workspace inputs, returned
   text, durable files and an observable acceptance check. Separate a valid
   document from a favorable decision. Identify who can authorize side effects.
2. **Sketch the shortest path.** For each step name its inputs, output and
   failure behavior. Remove handoffs that add neither evidence nor judgment.
   Compare [patterns](patterns.md) only where there is a real choice.
3. **Choose the mechanism.** Use DFL for decisions, repetition and validation.
   Use agents for judgment, synthesis or implementation. Call existing commands
   for external work, not for routing. If DFL cannot express a transformation,
   isolate just that transformation and document the gap. For instance, a
   helper might extract strings from nested JSON; `for-in` schedules the work.
4. **Map dependencies.** Pass short answers explicitly, use contracted
   artifacts for structured handoffs and ordinary paths for deliverables.
   Parallelize only independent work with disjoint writes. Account for empty
   lists and missing outputs. Use a library to share definitions and a child
   to reuse a process. Avoid introducing either for a single trivial call.
5. **Bound failure.** Decide which failures stop, which merit correction and
   what happens when the budget runs out. Keep human decisions outside parallel
   work. Check whether retrying a partial step could repeat an external action.
6. **Plan verification.** Pick the target adapters, direct or isolated mode
   requirements, and [tests](testing.md) for success and the riskiest failure.
   Leave publication to the operator. Do not prescribe a mode without a reason.

For a consequential choice, show the user a short flow, the trade-off and a
recommendation. For example: “Review → gate → edit prevents edits before
approval. Review → edit → gate lets you inspect the result but does not undo
edits on rejection.” Resolve that choice before writing. A design request
alone does not authorize implementation.
