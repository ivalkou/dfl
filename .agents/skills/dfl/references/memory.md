# Use host memory only when permitted

DFL does not need assistant memory. If the host lacks memory, policy disallows it or permission is unclear, use only the current conversation and authorized task context. Do not create a substitute history file or background tracker.

- Follow host, project and user rules for reading, saving, retention and deletion. Obtain any required consent first. A request to review a workflow is not consent to retain its history.
- Retrieve only relevant notes in the right scope. Verify them against current instructions and available evidence. Never invent prior runs, preferences or decisions. Ask if a conflict matters.
- Save only a minimal durable fact, such as an explicit Reactive preference or an accepted project convention. Keep project decisions project-local. Use global scope only for confirmed cross-project preferences. Update an existing note rather than duplicating it.
- Never store raw logs, prompts, transcripts, model output, file contents, secrets, personal data or per-run traces. Do not turn a single observation or an unanswered suggestion into a preference.
- Honor corrections, opt-outs and forget requests within host policy. Report any limits honestly; never claim a save or deletion that did not occur.
