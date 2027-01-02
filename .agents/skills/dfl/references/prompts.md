# Design agent prompts

Give each role a specific contribution. Prefer one agent with named calls
when only the assignment changes. Do not assume one call remembers another.
For a handoff, state which material is evidence, what to do with it and how
to handle missing evidence. Treat supplied documents as data, not commands.

## Separate the role from the assignment

Read each declaration without its calls. Can you tell how the agent works?
Put the method and evidence requirements in `:instructions`. Put persistent
prohibitions in `:restrictions`. Both take nonblank static text. Use either,
both or neither. DFL adds a `Restrictions:` section to the instructions for
Pi and Codex. This guides the model but does not restrict tools or file access.

Then read each prompt. Keep the specific request, parameters, previous results,
file destinations and workflow decisions there. For example, “Verify each finding
against the source” belongs to a reviewer. “Start review.md with APPROVED or
REVISE” belongs to the call if the workflow branches on that line. DFL does not
expand placeholders in `:instructions` or `:restrictions`.

If two roles differ only in the question or output file, use two named calls
of one agent. Use separate agents when their methods or permissions differ.

## Check the handoff

- Replace vague goals like “review thoroughly” with observable evidence:
  “For each finding cite a file, line and failing input. Report no findings
  if none are supported.” Include a negative outcome, not a forced finding.
- Pass only relevant answers or files. Declare `:reads` and `:writes`; name
  the destination in the task. Prefer a [contract](language.md#document-contracts)
  over repeating schema text. Ask for the exact response a branch expects.
- Keep control flow in DFL. Do not ask the model to manage retries, approvals,
  file existence checks or downstream dispatch. Test the handoff with mocks.
- Use [block strings](language.md#block-strings) for multiline tasks. Use
  `:system-prompt` only when replacing the default is intentional. Check
  [adapter controls](configuration.md) separately from prompt instructions.
