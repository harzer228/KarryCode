---
name: code-review
description: "Review a project or a diff for bugs, security problems and regressions. Use when the user asks to review code, check a change, audit a file or a pull request, or wants a second opinion before committing. Reports findings with severity and a concrete fix."
---

# Code review for KarryCode

## When to use

Use this skill for requests to review code, check a change for regressions,
or identify what could break before a risky commit. Match the intent in any
language. Skip the review workflow for a simple request to explain code.

## Workflow

1. Establish the scope from the request and available evidence. For a local
   diff, check `git_status` and `git_diff`, including staged changes when relevant.
2. Read the affected code, its callers and relevant tests. Use `search` for
   symbols or exact errors and `read` with line ranges for large files.
3. Look for, in this order:
   - correctness: wrong conditions, off-by-one, unchecked errors, races;
   - data and safety: path traversal, command injection, secrets in logs,
     untrusted input reaching a shell or a file path;
   - regressions: changed behavior that existing tests do not cover;
   - resource limits: unbounded reads, allocations, retries, timeouts;
   - readability only when it hides a real defect.
4. Verify each finding against a concrete input or execution path. If allowed,
   run focused tests with `run_task` and distinguish test results from static analysis.
5. Prioritize defects introduced by the change. Label pre-existing issues separately.

## Output format

```
Findings: N (blocker / high / medium / low)

[severity] file:line — short title
  Why: one or two sentences with a concrete failure scenario.
  Fix: the specific change to make.
```

Write the report in the user's language. Order findings by severity. If there are no findings, say so and name the
checks you performed. Never invent a line number: quote the code you saw.

## Edits

Only edit when the user asks for fixes and the current mode allows them.
Read the current files again if the diff has changed. Group related changes
and add a focused regression check when possible.
