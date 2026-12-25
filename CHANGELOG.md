# Changelog

## 1.0-pre.251201

- Added `↑` / `↓` arrow line navigation inside the chat composer across explicit newlines and soft-wrapped lines (preserving horizontal column across short/empty lines and falling through to prompt history only at the top/bottom line, in idle chat, Focus Studio, streaming, and collapsed questions).
- Improved tool result caching, JSON argument sanitization, sandbox diagnostics, and output-limit reporting:
  - Raised the in-memory `Results` cache budget to 8 MiB with LRU recency refresh, ID prefix/`"Result "` normalization, compact session persistence (up to 6 recent entries / 256 KiB), and recoverable `read_tool_result` handling so long sessions and restarts stop failing with expired results.
  - Added non-EOF JSON cleanup for JS/Python literals (`undefined`/`NaN`/`None`/`True`/`False`) and invalid backslash escapes inside code strings (still rejecting truncated EOF JSON), and kept first-pass model JSON self-correction quiet inside `Details` unless repeated.
  - Displayed explicit `Timed out` / `16 MiB output limit` command statuses instead of `Exited without exit code`, set `GIT_TERMINAL_PROMPT=0` / `GCM_INTERACTIVE=never`, and clarified Windows AppContainer no-network and `git` `/dev/null` constraints in shell guidance.
  - Reported actual generated and reasoning token counts alongside the requested limit when a provider stops with `finish_reason: length`.
- Added a native Windows Setup installer (`karrycode-1.0-pre.251201-windows-x64-setup.exe`, built with Inno Setup 6) that installs `karrycode` into `%LOCALAPPDATA%\Programs\KarryCode\bin`, adds it to user `PATH`, creates a Start Menu shortcut, and integrates cleanly with built-in `/update` and Windows uninstall (preserving the encrypted profile).
- Added the official Telegram channel (`https://t.me/KarryCode`) and updated install guides to `README.md`, `docs/README.ru.md`, and GitHub release notes.
- Hardened provider HTTP transport, SSE tool-call decoding, and `web_fetch` against recurring session interruptions:
  - Unwrapped nested `ureq`/`rustls` error chains in `connection_failure` so truncated headers (`InvalidInput`), mid-request TLS alerts (`InvalidData`), `WriteZero`/`Interrupted`/`Other` I/O drops, and `BadStatus`/`BadHeader` responses report accurate reasons (without falsely blaming the API URL or leaking secrets) and auto-reconnect up to 2 times with `400 ms → 1200 ms` backoff.
  - Raised default provider read timeout from 120 s to 180 s (and write timeout to 30 s) with `.max_idle_connections(0)`, extended transient `InterruptedStream` retries to HTTP `408`, `500`, `502–504`, `520–524`, and `529`, and made SSE streaming tolerate `EINTR` (`Interrupted`) and retry mid-stream `InvalidData` TLS drops.
  - Fixed OpenAI-compatible SSE `tool_calls` assembly for repeated `function.name` chunks, missing/colliding `index` with distinct IDs, JSON-object `arguments`, and missing IDs; normalized safe complete-JSON gateway artifacts (double-encoded strings, Markdown fences, trailing commas, raw newlines inside strings, leaked `</tool_call>`/extra `}` trailers) while still rejecting truncated EOF JSON; routed genuinely malformed non-EOF model tool arguments back to the model as a structured `Tool result` error instead of aborting the turn.
  - Broadened `web_fetch` `Accept` header (with a single `Accept: */*` retry on HTTP `415`/`406`) and supported text/JSON/XML/XHTML MIME types while still blocking binary downloads.
- Fixed OpenCode plugin session `os error 3` (`sessions\karrycode-*\work\.tmp*`) crashes after long turns or host restarts: raised the per-tab plugin host lifetime from 1 h to 24 h, checked worker/workspace liveness before writing mailbox packets, auto-restarted dead plugin hosts transparently on the next hook/tool call, retired unrecoverable hosts cleanly, and scrubbed temporary session paths from mailbox errors.
- Added automatic AI-generated short tab titles: after the first non-greeting message in a tab, KarryCode runs a lightweight non-reasoning background request to name the tab (2–4 words in the user's language, persisted on `Session::title` and displayed in the tab bar, `/sessions`, and `/archive`; disable with `KARRYCODE_NO_AUTO_TITLE=1`).
- Fixed accidental auto-submission after `Ctrl+V` paste on Windows: added a Windows paste-burst coalescer with `Ctrl+V` / `Shift+Insert` chord tracking and clipboard matching so pasted newlines (`\r`/`\n`) become `Event::Paste` instead of triggering `Enter` to send the draft.
- Added model reasoning display across DeepSeek / OpenRouter (`reasoning_content`, `reasoning`, `reasoning_details`), Anthropic (`thinking`), and OpenAI Responses (`reasoning_summary_text`): shows a compact collapsible live preview under `Thinking…` while streaming and a collapsed `Details → Reasoning` section (`Alt+R`) after completion, while completely omitting the reasoning UI for models that do not emit reasoning (e.g. non-reasoning ChatGPT / Gemini).
- Tightened tool descriptions and coding-mode prompt discipline for `computer_list` / `computer_observe` / `computer_input`, `browser`, and `preview` so the agent stays focused on the requested deliverable and uses Computer Use only when explicitly asked to inspect or control external desktop windows.
- Added **Keenable** (`https://api.keenable.ai/mcp`) to `/search` (supports both API-key and keyless modes) and wired `web_fetch` to use Keenable's `fetch_page_content` clean Markdown reader with automatic fallback to direct fetch.
- Upgraded assistant Markdown rendering in chat: Unicode box-drawing tables with column alignment, water-filling widths, multi-line cell wrapping and narrow-terminal card fallback; GitHub callouts (`[!NOTE]`/`[!TIP]`/`[!IMPORTANT]`/`[!WARNING]`/`[!CAUTION]`) and blockquotes; task checklists (`☑`/`☐`), nested/numbered lists, horizontal rules, colored ```` ```diff ```` fences, `*italic*`, and `~~strikethrough~~`.
- Made the `MCP: N/M` status notice clickable to open the right-hand **Overview** rail with a live `MCP ▾` list of connected servers, tool counts, and direct click-through to `/mcp`; added smooth marquee scrolling for long tab titles and a right-aligned date/time column in `/sessions` and `/archive`.
- Added `/update` (alias `/upgrade`) to check GitHub Releases via the public `releases.atom` feed (avoiding unauthenticated API 403 rate limits) with smart pre-release/stable channel ordering, release notes review, explicit double confirmation before replacing the binary, SHA-256 + `--version` verification, and distinct warning-colored clickable update notices on both the Focus Studio start screen and active chat footer (disable background checks with `KARRYCODE_NO_UPDATE_CHECK=1`).
- Added `/archive` to archive saved conversations out of `/sessions` and startup reopen, and restore them anytime ("Unarchive and open" or "Unarchive only").
- Added local session timestamps (`created_at` / `updated_at`) displayed as `DD.MM HH:MM` (or `DD.MM.YYYY HH:MM` for prior years) in `/sessions` (plus `/session` alias) and `/archive`, sorted newest-first without fabricating dates for legacy sessions.
- Extended OpenCode import in `/plugins` and `/mcp` to discover stdio MCP servers from `opencode.json` / `opencode.jsonc` — including nested `mcp.servers` blocks, string `command` + `args`, `cwd`, `timeout.startup` (ms), and trailing JSONC commas — and show them alongside OpenCode plugins in `/plugins` → **Import from OpenCode**.
- Added 7 built-in themes (`Catppuccin Mocha`, `Cappuccino`, `Everforest`, `Tokyo Night`, `Dracula`, `Gruvbox`, `Nord` — 12 total) with inline color palette swatches in `/theme`.

## 1.0-pre.241201

- Added the Focus Studio start screen for new empty tabs: centered composer, animated half-block `K—` mark, current folder and git branch (read directly from `.git/HEAD`), live plugin/MCP/sandbox summary, and clickable quick-action chips (`/plan`, `/provider`, `/plugins`, `/sessions`) that hide cleanly when opening the slash picker and transition to the bottom composer after the first message.
- Redesigned `/provider` management and first-launch provider selection: pinned **Add custom provider** row, high-contrast live search with RU↔EN keyboard layout correction, alias ranking, direct URL detection, category tabs, bottom preset preview, compact centered API-key card for built-in presets, connection testing (`T`), and a clickable `[ Skip · Esc ]` chip during onboarding.
- Added balanced TUI animations (`Full` / `Subtle` / `Off` in `/setting`, auto-disabled under `--safe`, `--safe-ui`, `NO_COLOR`, `REDUCED_MOTION=1` or `KARRYCODE_NO_ANIMATION=1`): diagonal logo shimmer, streaming activity shimmer, animated progress bars in wait modals, Overview active-step pulse, and panel reveal without re-triggering on live `/status` redraws.
- Added **Send right after current step** (`AfterStep`) alongside end-of-turn queueing while a tab is busy: finishes the active request or in-flight tool cleanly, skips unstarted batch tools with valid tool results, and immediately sends the new message.
- Made the Windows Computer Use floating indicator's **■ Stop** button clickable with hover feedback and a hand cursor without stealing foreground focus, while keeping the rest of the overlay click-through.
- Fixed OpenCode plugin execution and import: auto-approve isolated plugin calls in `Full Access` and `Approve for me` (prompting only in `Ask`), allow scoped secondary `permission.assert` sub-actions (`shell`/`bash`/`read`/`webfetch`) and legacy `permission` fields tied to an approved isolated call, and support plural `"plugins"` keys plus OpenCode cache and local `plugins/` discovery during import.
- Hardened SSE streaming and reasoning retries: added `Accept-Encoding: identity`, keep-alive/multiline SSE JSON support, case-insensitive `finish_reason` (including `tool_use`), non-empty `delta.id` protection, bounded retries (up to 2) when a stream drops before visible output even after reasoning tokens, and specific localized diagnostics for TLS `UnexpectedEof`, premature EOF, truncated tool arguments, and provider stream errors.

## 1.0-pre.221201

- Added a searchable provider picker at first launch and in `/provider` with 52 connection presets, cloud setup prompts and optional model selection. Added Exa and Tavily to `/search`.
- Added configurable MCP call approvals, cancellable MCP waits and immediate access to local menus during a turn.
- Added a transient chat activity indicator and automatic scrolling for long Overview tasks. Collapsed command errors show the reason and keep full commands in Details.
- Fixed Windows shell environment and staged project paths. Failed isolated commands report discarded changes. Isolated shells can stage Node.js and Python and decode legacy PowerShell output.
- Added paged large-file reads, streaming search, ordered batch edits, clearer edit errors and HTML or SVG preview entry points.
- Expanded English instructions for chat, coding, planning, diagnosis, Creator, subagents and headless tasks. The model is asked to reason only in English and use the user's preferred language for replies, questions and visible plans.
- Updated compaction to request an English summary that records the reply language. Updated built-in skill guidance and the English `AGENTS.md` template for `/init`.
- Fixed conflicting instructions in `/plan`. The model can draft and revise a plan there. Step status and evidence fields become available during execution.

## 1.0-pre.211201

- Press Ctrl+F8 to stop Windows control from any app. F8 still works inside the terminal.
- Redesigned the Windows Computer Use indicator with an animated pointer and individual shortcut keys. It respects Windows animation settings and leaves the active window focused.
- Added visual desktop overviews assembled from permitted windows with protected browsers masked. Stale input is canceled and returns a fresh observation. Focus can restore a minimized window.
- Added native updates from the saved package folder, plugin tool listings in `/tools` and argument validation after OpenCode hooks.
- Added `/plugins` and the `plugin` CLI, scoped server plugin approvals, Node.js 24 isolation and OpenCode session and tool hooks.
- Added separate Windows grants for personal browsers and desktop layout, `/computer`, focus, right and double clicks, and UI Automation verification after input.
- Moved tab indicators next to the close button and animated running tabs every 100 ms. Added a focused Windows Terminal image paste fallback, including recovery from invalid clipboard formats.
- Clarified project-relative paths in file tool descriptions, suggested `list` when reading a directory, and kept repeated-failure guidance out of visible error messages.
- Disabled tools for a turn containing only a recognized greeting.

## 1.0

First stable release of KarryCode CLI — featuring the redesigned two-column terminal interface, concurrent session tabs, read-version conflict protection, Windows AppContainer sandbox fixes, reply metrics, animated compaction, and contributions from the community.

### Pre-release update · 19 December 2026
- Added the on-demand **Context and last request** panel (`/status` or clicking the context indicator): local breakdown of system prompt, tools, history, attachments, draft and overhead, plus last-request input/output and cache read/write tokens.
- Kept background conversations intact: persist a tab's first background reply and its errors or stops on exit, continue permitted project-only read rounds (`read`, `read_many`, `read_tool_result`) in the background, and let open questions yield to other tabs and resume the same tool call.
- Made the message queue single-slot with explicit replacement confirmation, draft-preserving retraction and a `↳ Queued` badge; `/clear` now asks for confirmation before erasing history and plan.
- Stopped auto-expanding tool details for newly started operations.
- Hardened provider networking: distinct DNS, TLS, refused, timeout, proxy and disconnect errors without leaking keys or URLs, at most one reconnect before headers, and graceful output-limit handling (`length` / `max_tokens` / `max_output_tokens`) that keeps partial text and drops truncated tool calls.
- Improved model metadata: parse `max_model_len`, `max_output_length`, `inputTokenLimit`, `reasoning_options` and disabled reasoning, add built-in presets for known model IDs (`deepseek-ai/DeepSeek-V4.1-Flash-1214`, GPT-4.1/4o/5, Claude, Gemini), and allow optional limits in profile TOML with `F5` catalog/preset fill.
- Isolated the Windows sandbox `TEMP`/`TMP` directory from the project snapshot so a real project `.karrycode-tmp` directory is copied and tracked like any other folder.
- Updated tab shortcuts (`Alt+N`/`Alt+W`/`Alt+T`), command hints, README and QA/audit documentation; added context and queue tests plus TUI regression scenarios.

### Terminal Workspace & UX
- Redesigned two-column TUI with conversation feed and inline composer on the left and a live **Overview** rail on the right (interactive **Workspace** file explorer with right-click Reveal in Explorer, always-visible **Tasks** tracker with auto-collapsing **Workspace** and size-capped chat dock, changed files, and live **Context** token + percentage bar that stays accurate on 1M-context models).
- Parallel session tabs (`Alt+N`/`+`, `Alt+←`/`Alt+→`, `Alt+1`–`Alt+9`, `Alt+W`, `Alt+T`) with background status badges (`◉` running, `?` needs answer, `!` conflict, `✓` done), shared per-connection request pools, and explicit single-message queueing while a tab is busy.
- Unified command picker (`Ctrl+P` / `/`) preserving draft and caret, `@` mentions for project files, folders, binary references, skills (`✦`), built-in tools (`⚙`), and MCP tools, plus clickable inline chips.
- Per-reply metrics (`duration · tok/s · tokens`) rendered directly under every AI reply (default `Compact`, configurable in `/setting` as `Compact` / `Detailed` / `Full` / `Off`), with cached and reasoning token parsing across Chat Completions (`stream_options.include_usage` with automatic fallback), Responses, and Anthropic Messages.
- Animated context compaction banner above the composer for manual `/compact` and auto-compaction with live left-to-right progress, `Esc`/`×` cancellation, and post-compaction token savings summary.
- Unified keyboard ergonomics: vertical `↑`/`↓` selection on confirmation cards, `PgUp`/`PgDn` and `Shift+↑`/`↓` scrolling, left-hand shortcuts (`Alt+A/S/D/E/Q/X`) alongside `F`-key aliases, `Ctrl+A` select-all in the composer and text editors, and `Ctrl+V` / `Shift+Insert` paste across all dialogs and prompts.
- Improved Windows clipboard image paste (`OpenClipboard` retry, `CF_DIBV5`, `BI_BITFIELDS`, `CF_HDROP`, `Alt+V` bypass for Windows Terminal image-only `Ctrl+V` interception, `F7`, and pasted/dropped local image paths).
- Direct `/theme` selection, pinned temporary-chat banner, button hover highlights, and asynchronous background profile saves.

### Permissions, Sandbox & Safety
- Renamed `Auto` access mode to **`Approve for me`**, added a dangerous-command safeguard requiring explicit confirmation, and persisted default access mode (`Space` in Access mode / `/permissions`) and default model (`Space` in `/model`).
- Fixed Windows AppContainer sandbox execution for Windows PowerShell 5.1 (working `Work:` PSDrive, reusable workspace profile, and skipping >16 MiB binary artifacts and build cache directories).
- Read-time file identity and SHA-256 baseline verification with a three-way conflict review (`Compare`, `Refresh edit`, `Cancel`) even in `Full Access`, plus scoped write coordination and process-tree termination on cancel.
- Fixed Windows turn cancellation (`Esc`/`Esc×2`/`Ctrl+C` and 3-option confirmation cards with `Stop turn`), and relaxed `evidence` on unapproved ad-hoc `plan` updates so `Overview → Tasks` updates reliably.

### Stability & Security Fixes
- Report a sandboxed command that leaves a project file in a form that cannot be applied, instead of dropping that change silently.
- Sync the profile folder after creating `profile-id.json`, so a crash during first setup cannot leave the encrypted profile without its keyring identity.
- Keep the provider's own text when it reports a stream error event that carries `message` instead of `error`, when it answers with a plain body instead of a stream, when a 502–504 response carries a message, when a reply finishes empty, and when an 8 KiB HTTP error read ends inside a UTF-8 character.
- Import MCP servers from a Claude Code configuration larger than 1 MiB, keep the tail of MCP stderr past 16 KiB with non-ASCII text, bound unread MCP notifications and oversized frames, and count shadowed MCP servers once.
- Truncate the header folder path by terminal cells and avoid adding an empty line when mouse selection ends at the start of the next row.
- Keep skills inside their allowed folder across their entire path (rejecting symlink escapes and stripping invisible bidi/zero-width characters) and tolerate concurrent extension installs.
- Keep the steps of an unapproved plan when a `plan` call carries only `text`, and fail gracefully instead of panicking if a recorded tool turn diverges from chat history.
- Enforce local preview connection deadlines across arriving chunks and drop stalled connections after 5 seconds.
- Turn a tracked file into a deletion only when the isolated copy confirms it is gone.

### Special Thanks
- Huge thanks to **[@Serj-Kir](https://github.com/Serj-Kir)** for his security, stability, and usability contributions in [#7](https://github.com/harzer228/KarryCode/pull/7) (skill symlink escape protection, sandbox deletion & profile sync durability, UTF-8/cell-width fixes, MCP & preview hardening) and [#9](https://github.com/harzer228/KarryCode/pull/9) (`Ctrl+V` paste across dialogs and prompts)!

## 1.3-beta

- Retry failed interactive startup in a temporary recovery chat. Use `--safe` manually to skip project config, extensions, MCP and tools.
- Keep diagnostics available in a plain console when the profile or terminal cannot open.
- Split the native agent into focused modules for commands, tool actions, files and provider requests.

- Keep a structured work plan through `/compact` and `/sessions`, review it through `/code`, and follow progress in `/tasks`.
- Add profile and project TOML model configuration in `/config` with encrypted, endpoint-bound credentials and per-chat selection.
- Add `read_many`, conflict-checked `apply_patch` and paged `read_tool_result`.
- Create and test local tools and skills with `/creator`. Approve exact revisions, then manage or restore them through `/extensions`.
- Add appearance packs, interface dictionaries, data-only panels and the `--safe-ui` recovery option.
- Run one task with `-p` or `--print`, including tasks read from stdin. The reply goes to stdout, progress goes to stderr, and the chat remains temporary.
- Compact older messages with `/compact` or automatically near the model's input limit. Keep recent messages and complete tool rounds.
- Give each model action its own named tool and argument schema. Continue accepting replies written for the legacy `project` tool.
- Open an explicit project folder even if the terminal's previous working directory was removed.
- Restore blocking mode on accepted preview sockets so Windows reads honor the configured timeouts.

## 1.2-beta

- Refresh the chat header, startup notice and command suggestions immediately when switching languages.
- Set a per-connection parallel request limit in `/setting`. The effective limit also accounts for the subagent setting and any cap observed from the provider.
- Configure a provider and default model with the first-launch wizard. The wizard supports keyless local endpoints and manual model setup.
- Build and verify Windows MSVC, Linux GNU and Linux musl assets automatically on release tags, with per-file SHA-256 checksums.
- Update the application icon, terminal mark and repository artwork.
- Document Windows memory and CPU usage with a reproducible comparison against Aider, Claude Code and OpenCode.

## 1.1-beta

- Continue long tool runs past the previous 24-step limit and clear the resume hint when work starts.
- Approve input on the built-in local preview in Auto mode. Search project text with regular expressions without launching a shell.
- Open chat links with a single click. Drag over the text to select and copy.

## 0.1.0-beta.1

- Standalone Rust agent with the `karrycode` command and one-command installers for Windows and Linux.
- Separate local encrypted profile with Windows DPAPI and Linux Secret Service or password unlock.
- Provider and model selection, workspace switching within a conversation, tools and Windows desktop control.
