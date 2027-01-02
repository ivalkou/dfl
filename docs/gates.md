# External decisions with gates

A [`gate`](language.md#gate) pauses a workflow for a decision from a person
or an external system. A release workflow might wait for a deployment window,
a support workflow for customer confirmation, or a development workflow for
someone to review a proposal. DFL saves the request. No process needs to stay
connected while the decision is pending.

The example below uses document review. A gate does not require a document.

## Try a review without an agent

From the repository root, run the [CSV proposal demo](../examples/learn/gates/revision.dfl).
It uses Bash and needs no model or API key.

```sh
dfl run examples/learn/gates/revision.dfl --no-isolate
```

In a foreground terminal, `dfl run` and `dfl resume` open the review screen
at a gate.

![The review gate shows the CSV export proposal and actions to approve, request changes or reject.](assets/gate.png)

Try one revision before approving:

1. Read the proposal. Scroll with `[↑/↓]`. If there are several documents,
   switch with `[←/→]` or `[Tab]`. Press `[d]` to see paths and document requirements.
2. Press `[c]`, type `Include a UTF-8 example.` and press `[Enter]`. The workflow
   handles your feedback and opens a new review round. This action is available
   only when the gate defines `:on-revise`.
3. Inspect the revision. Press `[e]` to edit a writable document in your editor.
   DFL refreshes the request when you return. If you edit elsewhere, press `[f]`
   and review the updated material before approving.
4. Press `[a]` to approve and continue, or `[r]` to reject with an optional reason.
   Rejection ends the run with exit code `4`. It does not undo edits.

Letter commands work in either case on English and Russian layouts. For
example, `a`, `A`, `ф` and `Ф` all approve. In a comment or search field,
DFL keeps the characters you type.

## Choose an answer

Run `dfl run examples/learn/gates/choice.dfl` to try a [choice gate](language.md#gate-choices).
Use `[↑/↓]` to move and `[Enter]` to confirm. Recommendations are preselected,
not submitted. For [multiple answers](../examples/learn/gates/multiple.dfl), toggle
items with `[Space]` before confirming. Press `[Space]` on **Other** to enter
[multiline text](../examples/learn/gates/custom.dfl). In the field, `[Enter]` inserts
a newline. Press `[Tab]` to keep the draft, then `[Enter]` to confirm.
If [choices come from JSON](../examples/learn/gates/dynamic.dfl), `[f]` reloads the list.
You can still reject or, if offered, request changes instead of answering.

For automation, read `choices.items` in the pending request. Use IDs, not
labels. For example, if `choices.multiple` and `choices.custom` are both
true and the list includes `unit` and `docs`, you can run:

```sh
dfl gate ID approve --select unit --select docs --custom "Check links" --request RID
```

A choice answer replaces the approval comment. To simulate answers without
opening a real request, run `dfl test examples/learn/gates/choices.test.dfl`.

## Decide later

Press `[q]` or `[Esc]` to leave the request pending (exit `3`). Run `dfl gate` to
open **Pending gates**. Search with `[/]`, select with `[↑/↓]` and press `[Enter]`
to open a request. Press `[q]` or `[Esc]` to close the inbox.

If you know the run ID, use `dfl gate ID` or `dfl resume ID`. Neither command
approves the request for you.

## Approval and publication

**Approval continues the workflow.** The header tells you where edits live
and when they reach the original workspace:

| Mode | What happens to edits |
| --- | --- |
| Direct workspace | Edits are already in the original workspace. |
| Isolated · Manual publication | Edits stay private. After success, press `[p]` in the dashboard and confirm, or run `dfl apply ID`. |
| Isolated · Auto-apply on | DFL publishes edits only after the whole workflow succeeds. |

Press `[3]` to inspect the read-only workspace diff. Use `[↑/↓]` to select a
file and `[Enter]` to open it. Scroll the full diff with `[↑/↓]`
and return to review with `[Esc]` or `[3]`. Press `[4]` to browse **Artifacts**.
Run artifacts such as the demo proposal are not part of the workspace diff.

Do not use `dfl apply ID` to answer a pending request. [Applying partial
changes](runtime.md#recover-or-publish-isolated-work) prevents resume.

## Review from CI or another client

Without a terminal or with `--output jsonl`, DFL exits `3` at a pending gate
instead of prompting. Read `run_id` and `request_id` from `gate_pending`.
Pass the request ID with the decision so a stale response cannot approve a
new revision. A refresh or revision gives you a new request ID.

See the [noninteractive example](../examples/README.md#try-a-gate-without-an-agent)
for a complete revision cycle and the [CLI reference](runtime.md#dfl-gate)
for commands and events.
