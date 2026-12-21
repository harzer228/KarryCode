# KarryCode Windows QA, 20–21 December 2026

The [21 December tools and terminal follow-up](karrycode-tools-qa-2026-12-21.md) covers the later changes to MCP approvals, live commands, PowerShell and file tools.

Windows x64, standard user, Rust 1.100.0 and Node.js 24.20.0. The initial executable reported KarryCode CLI 1.0. The dated preview uses KarryCode CLI 1.0-pre.211201.
The model fixtures used temporary profiles, synthetic credentials and a server on `127.0.0.1`.

## Initial build and terminal checks

| Check | Result |
| --- | --- |
| Formatting, Clippy with warnings denied and locked release build | Passed |
| Default Rust suite | 306 unit tests and one integration test passed. Cargo skipped nine opt-in tests. |
| Opt-in Rust tests | All nine passed in separate runs. Four covered AppContainer file isolation, desktop observation, server plugin recovery and the original context-mode package. One exercised real input in two disposable windows. Four covered Chromium, starter projects, a missing Python DLL and live Mwmbl search. |
| ConPTY regressions | 16 passed. Two tabs animated at once, kept their close buttons in place and completed in reverse order. A greeting omitted tools for one turn. Invalid paths and directory reads produced distinct, grouped errors. |
| ConPTY scenarios | Seven picker sizes from 40×14 to 140×36 and nine other scenarios passed. Widths of 99 and 100 columns exercised both sides of the Overview threshold. The tab lifetime check ran 20 cycles of ten tabs. |

## Interactive Windows checks

The desktop runs used automated input in an idle, unlocked Windows session. Test windows and the area selected for capture contained synthetic content.

- **Windows Terminal.** Win+Shift+S opened Snipping Tool. Pressing Ctrl+V once in the focused terminal inserted one image at the caret between two characters. A second intentional paste worked. An image added to the next draft during streaming remained there after the reply. Terminal settings were unchanged.
- **Pane focus.** After the live run, a regression test exercised an additional focus guard. Following a focus loss, mouse motion, a buffered paste and a key release could not reactivate the fallback in an inactive pane. This sequence used simulated terminal events.
- **Computer Use.** Two disposable editor windows exercised focus switching, UI Automation, JPEG capture, double and right clicks, keyboard shortcuts and Cyrillic text. The test read back the entered text. Moving the window or changing focus invalidated the previous observation before input.
- **Desktop overview.** The compositor drew permitted windows and masked a fixture marked as a personal browser. The test checked the protected region and exclusion of browser details. The overview includes virtual screen bounds and monitor rectangles. The run did not exercise a physical multi-monitor setup.
- **Computer Use indicator.** Rendered the panel at 100%, 125%, 150% and 200% scale. The test checked transparent corners, opaque labels and motion confined to the pointer area. The interactive observation test checked that the topmost window appeared with click-through and no-activation styles and left focus unchanged.
- **Emergency stop.** The initial two-window test sent the original shortcut through Windows input. The preview uses Ctrl+F8. Its observation fixture checks registration and release of that chord, then verifies that a hotkey message stops observation and revokes chat grants.

## Plugins

- The unmodified context-mode 2.2.22 folder loaded inside AppContainer. Tool registration, prompt and context hooks, tool hooks, session events, compaction, SQLite file creation and an index/search round trip passed.
- The release CLI installed, listed, checked, disabled, enabled and removed the package. A loopback model request included the plugin tools and context. Starting the same profile with `--safe` excluded both.
- The `/plugins` menu updated a native package from its saved folder and imported only the selected entry from a test OpenCode configuration. The release checks also exercised `/tools`, a local TypeScript update and rollback of both package types.
- A local npm registry served a pinned package with a failing postinstall script. Installation with scripts disabled, server tool discovery and removal succeeded.

These checks cover the [supported server hooks](extensions.md#opencode). They do not establish compatibility with GUI or TUI plugins or the full OpenCode SDK.

## Repeating the checks

Run the four standard Cargo commands and both release terminal drivers in [AGENTS.md](../AGENTS.md). Use a standard user session and set `KARRY_TEST_CONTEXT_MODE` to an unmodified local context-mode 2.2.22 package directory. The observation test needs an interactive desktop.

```powershell
cargo test --locked --bin karrycode -- --ignored --test-threads=1 context_mode_original_package server_plugin_isolation_and_recovery platform_sandbox_can_write_to_stage_and_cannot_read_the_host_fixture observes_a_synthetic_window
python -B -u benchmarks/plugin_scenarios.py --exe target/release/karrycode.exe
```

The following group requires Chromium, Python, Cargo, Node.js and access to the public Mwmbl search API.

```powershell
cargo test --locked --bin karrycode -- --ignored --test-threads=1 browser_checks_a_local_project_and_returns_an_image starters_pass_their_real_test_commands missing_python_dll_is_reported_without_a_system_dialog live_mwmbl_search_returns_public_results
```

Run the input test alone on an unlocked, idle test desktop. It moves the pointer, changes focus and sends real keystrokes to disposable windows.

```powershell
cargo test --locked --bin karrycode controls_two_synthetic_windows -- --ignored --test-threads=1
```
