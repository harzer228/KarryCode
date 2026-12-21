# KarryCode tools and terminal QA, 21 December 2026

The two Windows smoke reports were reproduced with synthetic projects, disposable profiles and loopback fixtures. Each row describes the reported symptom and the result of a focused check. No report text, workstation paths, keys or chat history are needed to repeat these checks.

## Terminal and permissions

| Reported behavior | Result |
| --- | --- |
| Every MCP invocation opened an approval dialog | The default follows the access mode. Ask prompts each time. Approve for me remembers each server and tool within the chat. Full Access skips call prompts. Trust all requires a separate warning and leaves project startup and image consent intact. |
| A slash command appeared in the message queue | Opened the theme and settings menus during a held reply. The mock provider received one request and no command text. Confirmation, replacement and retraction of a queued draft have separate coverage. |
| The indicator appeared frozen during quiet periods | Timed redraws continued during an idle model request, a silent PowerShell command and two delayed MCP calls. The activity row is transient. |
| A collapsed group printed long yellow commands | Failed commands retain a short reason. Expanding Details reveals the command and output. Command events are associated with their operation and actual exit status. |
| Completed task labels were clipped | A completed Cyrillic fixture exposed both ends of a long title without user input. A unit test checks pauses, combining characters, full-width characters and labels that already fit. |

## Windows isolation and project tools

| Reported behavior | Result |
| --- | --- |
| Shell and file tools appeared to address unrelated folders | A staged PowerShell write was visible to a subsequent read. The drive test covers project paths, a nested working directory, spaces, Cyrillic, a protected file, creation and deletion. The host retained its original contents before review. |
| Missing executable extensions and command interpreter | A fresh shell resolves the system command processor and extension list. A native command executed inside AppContainer. A legacy OEM output fixture returned readable Cyrillic. |
| Node.js, npm and Python failed to start | A standard-user test executed a project script with Node.js, checked the npm CLI and ran Python against the isolated project. Runtime copies use private temporary storage. The test excluded the host secret fixture. |
| Failed writes vanished | A successful write followed by a change and exit code 5 left the successful content intact. The failed tool result identified the discarded changes. A fresh call resets the environment and working directory. |
| Deletion failed in a writable copy | The fallback is limited to a single regular staged file with an explicit forced removal. Reparse points and directories are excluded. Constrained Language can still prohibit this operation. Use a reviewed delete in `apply_changes` in that case. |
| Git and task detection returned no project information | An initialized repository with synthetic Rust, Node.js and Python manifests returned Git status and a task list. Git for Windows can fail to open `/dev/null` in AppContainer. Use the dedicated Git tools. |
| An external MCP shell rejected PowerShell syntax | The external server selects its interpreter. The built-in shell describes its own PowerShell version to the model. |
| A process could not connect to a loopback preview | Isolation still blocks shell networking. The browser test uses the supported preview path. Direct execution requires a separate decision. |
| Large text files hit a 64 KiB limit | Plain directory search and a regex on a single file found line 9001 in a UTF-8 BOM fixture. Automatic read returned a first page and offset 200. The attachment limit remains independent. |
| A dependent batch failed at the second change | A copy, move and create sequence passed as one reversible operation. Concurrent edit and partial failure tests preserved the original files. Creating a file over an existing destination still requires an explicit edit. |
| A missing excerpt produced an ambiguous error | The edit path distinguishes no match, multiple matches and identical replacement text. |
| Preview required a root index | Explicit HTML and SVG entries served adjacent assets. The default remains `index.html`. Favicon requests without an icon receive an empty response. |
| A screenshot appeared to return metadata only | A synthetic HTTP request contained one image block on the next turn. Protocol serialization covers Chat Completions, Responses and Anthropic Messages. This checks transport and does not measure a model's visual interpretation. |

## Results on Windows x64

- Formatting, Clippy with warnings denied, the locked release build and the default Rust suite passed. The suite ran 315 unit tests and one integration test.
- Of ten opt-in Rust tests, eight passed in a separate run. Real input in two desktop windows and the public search service were excluded from this run.
- Both Windows PowerShell 5.1 and a temporary PowerShell 7.4.13 installation passed the project path and deletion check. The runtime fixture used Node.js 24, npm 11 and Python 3.14.
- All 20 cases in the ConPTY regression run passed. A separate mouse regression passed at 86 and 138 columns. The extended MCP test confirmed that Esc sent cancellation for the pending request ID.
- The full terminal driver passed seven picker sizes and nine scenarios. During an idle model response it observed 31 changes and ten spinner glyphs in three seconds. A separate Windows Terminal check exercised the theme menu and observed ten glyphs. Width coverage was measured in ConPTY.
- The plugin driver passed JavaScript and TypeScript import, version changes, recovery, rollback, the unmodified context-mode 2.2.22 package and a loopback npm registry fixture.

## Reproduction

Use the standard checks in [AGENTS.md](../AGENTS.md) from a non-elevated Windows account. Run the release ConPTY drivers with temporary profiles. The following focused checks require locally installed runtimes.

```powershell
cargo test --locked powershell_project_paths_are_virtual_and_native_commands_resolve
cargo test --locked installed_runtimes_execute_inside_project_shell -- --ignored --test-threads=1
python -B -u benchmarks/tui_regressions.py --exe target/release/karrycode.exe
python -B -u benchmarks/tui_scenarios.py --exe target/release/karrycode.exe --case all
```

Run the first command in separate processes with Windows PowerShell 5.1 and with PowerShell 7 available. The runtime check expects Node.js with its bundled npm installation and CPython with its standard library. See [Windows integration checks](karrycode-windows-qa-2026-12-20.md) for plugin and desktop procedures.
