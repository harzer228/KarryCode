---
name: debug-project
description: "Diagnose a failing build, test, command or runtime behavior in the current project. Use when the user pastes an error, a stack trace, a failing test name, or says the project does not start, builds or behaves incorrectly. Finds the cause from files and evidence before proposing a fix."
---

# Debug a KarryCode project

## Rules

- Evidence first. A hypothesis is not a cause until a file, a log or a command
  result supports it.
- In `/diagnose`, use read-only inspection. Explain how to verify the fix
  in `/code` if it requires edits or commands.
- Never claim that a command ran or a test passed without its output.

## Workflow

1. Establish the expected result, actual symptom and shortest known reproduction.
2. Use `inspect_project` to locate the package. Trace the first relevant error
   with `search` and `read`. For a running web app, check the browser snapshot
   and console when available.
3. Identify the observation that distinguishes plausible causes. If evidence
   is missing, name the exact file, input or command output needed.
4. Propose the smallest fix. If asked to implement it and permitted to do so,
   reproduce the failure, fix it and rerun the same check with `run_task`
   or another available tool.
5. Check a nearby boundary case and report any remaining uncertainty.

## Output format

Write in the user's language. Give the symptom, the confirmed cause or current
hypothesis, evidence with a file location or observed output, and the proposed
or applied fix. Distinguish checks you ran from the next suggested check.
