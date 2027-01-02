# Teach DFL through small diffs

After creating, editing or explaining DFL, default to **1–3 short `diff` snippets** in the answer. Explain each in the user's language. Keep DFL keywords literal and workflow prompts and comments in English. Skip the lesson if the user wants only the result.

- Pick one useful [language rule](language.md) per snippet. Show the real lines that changed, not a whole file. For a new file, show just the relevant additions.
- Explain what changes at runtime and why it matters here. Do not expose private prompts or sensitive values. If no safe actual diff exists, clearly label a sanitized example or a proposed change. Never invent an earlier version, an edit or a test result.
- Keep proposals separate from completed work. Teaching does not authorize file changes or execution.

**Illustrative example, not an applied edit** (assumes `writer` is declared):

```diff
-(run writer "Summarize notes.md.")
+(run writer "Summarize notes.md." :reads ("notes.md"))
```

Mentioning the file tells the agent what to read. Declaring `:reads` also makes DFL check that the file exists before starting the agent.
