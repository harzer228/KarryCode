<p align="center">
  <img src=".github/media/banner.png" alt="KarryCode CLI" width="800">
</p>

<p align="center">
  <strong>A Rust coding agent for your terminal.</strong><br>
  Connect your model, review changes, and preview your work.
</p>

<p align="center">
  <a href="https://github.com/harzer228/KarryCode/releases/latest"><img alt="Latest GitHub release" src="https://img.shields.io/github/v/release/harzer228/KarryCode?color=76a987"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-76a987"></a>
  <a href="#requirements"><img alt="Windows and Linux x64" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20x64-39443f"></a>
  <a href="https://github.com/harzer228/KarryCode/actions/workflows/ci.yml"><img alt="CI status" src="https://github.com/harzer228/KarryCode/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://t.me/KarryCode"><img alt="Telegram @KarryCode" src="https://img.shields.io/badge/Telegram-@KarryCode-26A5E4?logo=telegram&logoColor=white"></a>
</p>

<p align="center"><strong>English</strong> · <a href="docs/README.ru.md">Русский</a> · <a href="https://t.me/KarryCode">Telegram @KarryCode</a> · <a href="#windows-resource-use">Benchmark</a></p>

> [!TIP]
> **Official Telegram channel — [@KarryCode](https://t.me/KarryCode)**
>
> Release announcements, new feature previews, workflow tips, and direct feedback on KarryCode CLI.

## Quick demo

[![KarryCode demo showing installation, project selection, and a site preview](.github/media/demo.gif)](https://harzer228.github.io/KarryCode/demo/)

The demo shows a PowerShell install, `/cd`, model selection, and a local site preview. It uses a test model and compresses waiting time. [Play with sound](https://harzer228.github.io/KarryCode/demo/) · [Смотреть на русском](https://harzer228.github.io/KarryCode/demo/ru.html)
(Video is current as of KarryCode 1.3-beta.)

## Install the 1.0-pre.271201 preview

**Windows x64 — Installer (recommended)**

Download and run [`karrycode-1.0-pre.271201-windows-x64-setup.exe`](https://github.com/harzer228/KarryCode/releases/download/v1.0-pre.271201/karrycode-1.0-pre.271201-windows-x64-setup.exe). It installs `karrycode` into `%LOCALAPPDATA%\Programs\KarryCode\bin`, adds it to your user `PATH`, and creates a Start Menu shortcut (no administrator privileges required; compatible with built-in `/update`).

**Windows x64 — PowerShell** (Windows PowerShell 5.1 or PowerShell 7)

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/harzer228/KarryCode/v1.0-pre.271201/install.ps1))) -Version v1.0-pre.271201
karrycode
```

**Linux x64** (Ubuntu or Arch)

```sh
curl -fsSL https://raw.githubusercontent.com/harzer228/KarryCode/v1.0-pre.271201/install.sh | sh -s -- --version v1.0-pre.271201
~/.local/bin/karrycode
```

**Cargo** (build from a GitHub release tag with Rust 1.100.0)

```sh
cargo install --git https://github.com/harzer228/KarryCode --tag v1.0-pre.271201 --locked
```

The scripts verify the downloaded file against the release's SHA-256 manifest. These commands pin this preview. Omit the version argument from the installer script to follow stable releases. Windows adds `karrycode` to your user PATH. On Linux, add `~/.local/bin` to your PATH if you want to use the shorter command. [All downloads and checksums](https://github.com/harzer228/KarryCode/releases/tag/v1.0-pre.271201)

## Development build

From a checkout of `main`, build with `cargo build --locked`. The executable is under `target/debug/`. [Changes in 1.0](CHANGELOG.md#10)

## Start a project

1. Run `karrycode` from a project folder or pass its path as the first argument. Empty tabs open with the Focus Studio start screen showing the animated `K—` mark, current folder and git branch, active environment summary, and quick-action chips (`/plan`, `/provider`, `/plugins`, `/sessions`). Use `/cd` to switch folders in the same conversation.
2. Choose a provider and a default model in the setup wizard. If the catalog is unavailable, enter the model ID and press `F5` to fill missing settings. You can also configure them later in `/provider` and `/model`.
3. Ask for a change, review the proposed actions, and open the preview link for a static web project.

### Connect a provider

On first launch or in `/provider` → **Add provider**, type a name, alias or host to filter the 52 built-in connections for 44 providers. Try `Kimi`, `GLM` or `Command Code`. Check the URL and protocol, then enter your key. Use **Custom provider** for a different endpoint. Switching the URL or protocol clears the key field. You can save the connection alone or add a model from its catalog or by ID.

- Ollama, LM Studio, vLLM and llama.cpp start in **No key** mode. Type a key if your server requires one.
- For Claude on CommandCode, choose **Anthropic Messages** before entering the key. Use separate connections for different protocols.
- Use the deployment name as the model ID for Azure OpenAI. For Modal, paste the deployment URL with or without `/v1`. For AWS Bedrock, use the region, a Bedrock API key and a manual model ID. Vertex AI uses a project ID, region and manually renewed OAuth token.

Configure search separately in `/search` (also available in `/plan` mode). The two-column `/search` menu displays the currently active search provider and on/off status right in the header and list; choose Mwmbl, SearXNG, Brave Search, Exa, Tavily or Keenable (with an API key or keyless). Read-only `web_search` (when enabled) and `web_fetch` are available during planning as well as coding.

| Command | What it does |
| --- | --- |
| `/permissions` | Manage chat mode and action approvals |
| `/plan`, `/code`, `/tasks` | Prepare and approve a plan, then track steps and verification |
| `/compact` | Summarize older messages to free context |
| `/config` | Review profile and project model configuration |
| `/plugins` | Install, check or roll back OpenCode plugins, import OpenCode MCP servers, or manage KarryCode packages |
| `/computer` | Inspect, pause, resume or revoke Windows control for this chat |
| `/update` | Check GitHub Releases and install a SHA-256 verified update |
| `/creator`, `/extensions` | Build, test, review and manage local extensions |
| `/theme`, `/panels` | Switch among 12 built-in themes, appearance packs and custom panels |
| `/setting` | Change language, theme, animations (`Full`/`Subtle`/`Off`), reply metrics (`Compact`/`Detailed`/`Full`/`Off`), sandbox internet, direct shell access (`Off`/`Ask`/`Allow`), always-allowed dangerous command patterns, desktop access, subagent limit and parallel requests per connection |
| `/skills` and `/mcp` | Discover skills and manage MCP servers |
| `/temporary`, `/overview`, `/header` | Toggle temporary chat, Overview rail, or compact header |
| `/undo`, `/cd`, `/sessions`, `/fork`, `/archive` | Revert the latest change batch, switch project folders, open the left Sessions drawer (`/session`), fork a conversation into a new tab, or archive/unarchive chats |
| `/help` | List chat commands and key bindings |

### Interactive workspace, tabs, and shortcuts

The interactive TUI uses a unified two-column workspace: conversation feed and composer on the left, live **Overview** rail (Workspace file explorer, active tasks, changed files, and Context bar) on the right when the terminal is at least 100 columns wide (scaling cleanly on wide/fullscreen terminals alongside an adaptive 3-tier Focus Studio start screen with a scaled 24×12 `K—` mark, taller composer, and extra quick-action chips).

- **Grouped & multi-select questions:** When the AI asks clarifying questions (`ask_user`), the panel dynamically expands to fit full multi-line wrapped questions, option descriptions, and readable wrapped tabs (scrolling smoothly inside the panel on short terminals). Questions with `multi_select` render interactive `[×]`/`[ ]` checkboxes (`Space`, `1`–`9`, or click to toggle, `Enter` / `Next` to continue, plus optional custom text).

- **Commands, inline `/plan`, paste chips, and mentions:** Press `Ctrl+P`, type `/` on an empty prompt, or type `/` after a space in existing text to search commands without losing your draft; recognized `/command` tokens are highlighted in your theme's accent color both in the composer and sent history, and adding `/plan` or `/code` to a message switches modes and sends the task in one step. The composer wraps whole words cleanly (`↑`/`↓` navigates lines). Type `@` to attach project files, folders, skills (`✦`), built-in tools (`⚙`), or MCP tools as inline chips; click a paste chip's body to expand small pastes (≤ 80 lines / 8 KiB) directly into the composer (or preview larger pastes), and click `×` to remove a chip.
- **Workspace explorer, Tasks, and Diff viewer:** Always-visible **Tasks** progress tracker in **Overview** automatically collapses a large **Workspace** file tree when tasks need room (or renders a compact `Tasks` dock in chat when `Workspace` is expanded or `Overview` is hidden). Click any file under **Changes** in Overview to open the colorized interactive diff viewer (with line numbers, `@@` hunks, `+`/`-` highlights, and keyboard/mouse file switching). Expand folders, click `+` or a file to attach it to the chat (text, folders, images, or binary file references), and right-click any entry to open it in the system file explorer.
- **Rich Markdown chat replies & chronological steps.** Multi-step tool turns keep each intermediate AI note separated with its own inline `Details` block right where it ran. Assistant replies render Unicode box-drawing tables with clear row borders (auto-fitted and wrapped with column alignment), GitHub callouts (`> [!NOTE]` / `> [!TIP]` / `> [!WARNING]` / `> [!CAUTION]`) and blockquotes, task checklists (`☑`/`☐`), nested and numbered lists, horizontal rules, diff-highlighted code blocks, `*italic*`, and `~~strikethrough~~`.
- **Message actions, hover hint, sent paste expand, editing, deletion, and `/fork`:** Hovering over your own message highlights the block and shows a `RMB · actions` hint; right-clicking any user message in the chat feed (or pressing `↑` when the composer is empty) — even while the AI is generating — opens the message actions menu: **Edit message** opens a standalone multi-line editor (`Enter` stops active generation, truncates that turn and subsequent replies, and resends; `Esc` cancels without touching the chat), **Delete message** cancels generation and removes the prompt and all subsequent AI replies, **Fork (`/fork`)** clones the branch through that turn's reply into a new tab, and **Copy to composer** reuses the text without altering history. Sent large pastes (`[Pasted ~N lines]`) can be expanded and collapsed inline directly in the chat feed (`› Expand` / `⌄ Collapse paste`). Run `/fork` (alias `/branch`) directly to fork the entire conversation.
- **Sessions drawer, per-session project folders, live streaming commands, archive and parallel tabs.** Press `Ctrl+←` from anywhere in the composer, `←` at position 0, or run `/session` / `/sessions` — even while the AI is generating — to smoothly slide open the left-hand **Sessions** drawer with live animated busy spinners (automatically sliding the right **Overview** rail closed and restoring it on `Esc`/`→` while keeping your draft and live stream intact). Sessions default to the current project folder with a clickable / `Tab` **All projects (+N)** toggle showing `[Folder]` badges; opening any session or switching tabs automatically switches to that session's saved project directory (with workspace resource pooling and per-tab render caching for instant tab switches). Opening `Reasoning` or other live modals during a turn keeps the chat stream and timers updating live behind the panel, and `/new`, `/temporary`, `/fork`, `/archive`, `/model default`, `/tools`, `/agents`, `/config`, `/update`, and `/skills` also work mid-turn. Open tabs with `Alt+N` (or `+`), switch with `Alt+Left`/`Alt+Right` or `Alt+1`–`Alt+9`, close with `Alt+W`, and restore closed tabs with `Alt+T`. After your first substantive message, KarryCode automatically generates a short AI tab title in the background (saved with the session; set `KARRYCODE_NO_AUTO_TITLE=1` to disable). Archive or restore conversations anytime in `/archive` (also supporting the all-projects filter). Active and background tabs show an animated `⠋` while working, `?` for a decision, `!` for a version conflict and `✓` when done. You can switch away from a question and return to finish it. Permitted project reads can continue in the background. Use `/clear` to clear the conversation and plan after confirmation.
- **Built-in updates and themes.** When a newer release is available for your channel (pre-release or stable), KarryCode highlights a clickable `/update` notice on both the start screen and active chat footer; `/update` verifies SHA-256 and `--version` before replacing the binary (set `KARRYCODE_NO_UPDATE_CHECK=1` to skip background checks). `/theme` includes 12 built-in themes with inline color previews (Neutral, KarryCode Sage, Claude Code Inspired, Midnight, High Contrast, Catppuccin Mocha, Cappuccino, Everforest, Tokyo Night, Dracula, Gruvbox, and Nord).
- **Next message.** Press `Enter` during a reply to queue one message. Replacing it requires confirmation. Click the queue banner to bring it back above any newer text in the editor. If a reply finishes in another tab, `↳ Queued` means the next message will be sent when you return to that tab.
- **Context and last request.** Click the context indicator or use `/status` for a local breakdown of the system prompt, tools, history, attachments, draft and overhead. Even an empty chat includes instructions and tool definitions. `≈` marks an estimate. Cache reads and writes refer to the last model request and are already included in its input. `—` means the provider supplied no value. Press `Esc` to return to your draft.
- **Views, metrics, and controls:** Every AI reply displays a compact metrics footer (`duration · tok/s · tokens`, customizable in `/setting`), models that emit reasoning show a compact live preview while thinking and a collapsible `Details → Reasoning` section (`Ctrl+R` or double-click any line of the reasoning block, omitted cleanly for non-reasoning models), and `/compact` shows a live animated progress banner above the composer. The built-in cancellable `wait` tool lets the AI pause (`1–300 s`) with a live countdown while keeping the UI responsive (`Esc` / `Ctrl+C` / `Delete` interrupts early so the AI can continue immediately). Use left-hand shortcuts with `F`-key aliases: `Alt+D` (`F2`) details, `Alt+E` (`F3`) tools, `Ctrl+R` reasoning, `Alt+S` (`F4`) Overview/Feed, `Alt+A` (`F6`) Access mode (`Ask` / `Approve for me` / `Full Access`, press `Space` to set the default), `Space` in `/model` for default model, `Esc` twice to stop a turn, `Ctrl+A` to select all text, and `Ctrl+V` / `Alt+V` / `Shift+Insert` / `F7` to paste text in dialogs and text/images in the chat composer on Windows without auto-submitting pasted newlines.
- **Conflict safety and process boundaries:** Edits check read-time file identity and SHA-256 versions before writing and present a three-way conflict review (`Compare`, `Refresh edit`, `Cancel`) rather than silently overwriting — even in `Full Access`. Write coordination and direct-process leases apply within a single KarryCode instance; external editors and separate KarryCode processes are not locked by the coordinator.
- **Legacy command aliases:** Previous slash names (such as `/providers`, `/models`, `/settings`, `/mode`, `/browser`, `/tools`) continue to work alongside the unified command catalog.

### Working during a turn

The chat shows a temporary activity line while the model is thinking or a command or MCP tool is running. It never enters the transcript. Long task names scroll automatically in Overview. Open `/theme`, `/settings`, `/help`, `/status` or `/overview` while waiting. A command that needs an idle session waits separately from your queued message.

In `/settings`, MCP approval follows the permission mode by default. `Ask` prompts every time, `Approve for me` remembers each approved server and tool within this chat, and `Full Access` allows calls to connected servers. **Trust all automatically** skips call prompts in every chat, even in `Ask`. Enable it only if you trust every connected server to receive arguments and run code as your user. Project server startup and forwarding images still require separate approval.

### Shell and file tools

`Full Access` keeps command isolation by default. In `/setting`, you can toggle **Sandbox internet** (outbound network inside AppContainer / Bubblewrap while preserving filesystem isolation) and **Direct shell access** (`Sandbox only` / `Ask` / `Allowed`) for commands that pass `direct: true` (such as `npm install`, `vite`, `Playwright`, or `git`). Each shell starts with a fresh environment. Set `path` relative to the project. PowerShell cmdlets work on an isolated copy. If the project shares a volume with the copy, the prompt can show a temporary drive such as `W:`. KarryCode translates literal project paths for common cmdlets. Prefer relative paths in variables, native programs and .NET calls. An MCP server may use a different shell, including Bash on Windows.

On Windows, call installed runtimes by name. When the installation layout is supported, KarryCode stages Node.js, its bundled npm CLI and the Python interpreter with its standard library in private scratch space. AppContainer can still restrict programs and system devices. Use `git_status` and `git_diff` to inspect the repository.

Successful staged text edits go through the normal conflict and approval checks. A failed isolated command discards its changes. Check the tool result for the exit status and affected paths. A direct run requires explicit consent via confirmation or `/setting` and can change host files immediately.

`read` pages through large files with zero-based `offset`. `search` scans text independently of the 64 KiB attachment limit. `apply_changes` can use intermediate files within one batch. `preview` serves the full project root (default `entry` is `index.html`, with subdirectory `/dir/` index fallback, modern web MIME types, and `Cache-Control: no-store`). `browser` supports responsive viewport `resize` and JS `eval` alongside `snapshot`, `console`, and `screenshot`.

### Context and model tools

If interactive startup fails, KarryCode retries once in recovery mode when it can open the profile. You can also run `karrycode --safe` directly. It opens a temporary Chat only session with the saved default model and built-in UI. It skips TOML overrides, project instructions, extensions and MCP startup. The recovery session leaves saved chat history and snapshots untouched. If the profile cannot be unlocked or the terminal cannot draw the UI, a plain console displays the error and the profile path.

`/compact` asks the active model to summarize older messages. KarryCode can also attempt compaction automatically at about 85% of the estimated input limit or when a request already exceeds its budget. It replaces the older portion of the chat with a summary and keeps recent messages, preserving complete tool-call rounds. A saved chat then stores the compacted history.

The work plan stores a goal, constraints, acceptance criteria and step status separately from the conversation. It survives `/compact` and `/sessions`. `/cd` marks project steps for another check. `read_many` reads several files or ranges, `apply_patch` reviews a batch of unified diffs under the usual permission rules, and `read_tool_result` pages through a recent large result.

To give the agent standing preferences for project work, add a UTF-8 `agent-instructions.md` of up to 16 KiB alongside `models.toml`. KarryCode includes this text in project-work requests to the selected provider.

KarryCode writes its built-in instructions in English and asks the model to reason privately in English only. The CLI cannot enforce the language of a model's internal reasoning. Replies, questions and visible plans use your language unless you request another. Internal summaries record that preference so it survives `/compact`.

`/init` generates new `AGENTS.md` files in English. KarryCode leaves existing files, custom instructions, user messages and quoted code in their original language.

### Model configuration

When adding a provider (or pressing `R` in `/provider` to sync), KarryCode automatically imports all valid models from the provider's `/models` catalog; unwanted entries can be removed anytime with `Del` in `/model`. Inside `/model`, provider groups can be collapsed/expanded (`Enter`, `Space`, `←`/`→`, or click — persisted across restarts) and filtered live with `/` or `Ctrl+F` (with RU↔EN layout correction and auto-expanding matches).

In the model editor, `F5` keeps your entries, checks the server catalog, uses a [built-in preset](src/native/models/presets.rs), and falls back to a 24 h cached [models.dev](https://models.dev) lookup (`KARRYCODE_NO_MODELS_DEV=1` to disable) for missing fields. Supported exact IDs include `deepseek-v4.1-flash`, `deepseek-v4.1-flash-fast`, `gpt-4.1-mini`, `gpt-5`, `claude-sonnet-4-6` and `gemini-2.5-flash`. Leaving **Max output** blank (`auto`) omits `max_tokens`/`max_output_tokens` on OpenAI Chat/Responses so the model can use its full native maximum (and sends a headroom-bounded cap on Anthropic Messages). Check limits against your deployment before saving. To refresh a saved limit, clear that field first. For a known ID, you can also omit token limits in the profile TOML. Enter limits explicitly for unknown models.

Open `/config` to find `models.toml` in the profile directory, usually `%LOCALAPPDATA%/KarryCode` on Windows and `$XDG_DATA_HOME/karrycode` or `~/.local/share/karrycode` on Linux. The CLI can initialize this file from existing connections and models. It keeps credentials in the encrypted profile and uses the same settings in `/provider` and `/model`.

An example for a local OpenAI-compatible server listening on port 11434. Replace `local-model-id` with an installed model.

```toml
version = 1

[default]
provider = "local"
model = "local-model-id"

[providers.local]
name = "Local server"
url = "http://127.0.0.1:11434/v1"
protocol = "chat_completions"  # also responses or anthropic_messages
auth = "none"                  # use "profile" for a key set in /provider

[[models]]
provider = "local"
id = "local-model-id"
context = 32768
output = 4096
reasoning = "default"
```

In a project, put `version = 1`, `provider = "local"` and `model = "local-model-id"` in `.karrycode/models.toml`. Add optional limits and reasoning, then review the file through `/config`. Explicit chat selection takes precedence over the approved project file, then the profile default. `/model default` returns the conversation to that fallback order. Changes take effect on the next message. Editing an endpoint or protocol requires authorization for the new connection.

### Creator

Use `/plugins` or `karrycode plugin add ./plugin.ts`. Pin npm packages to an exact version. Use Update in the same menu for native packages. Review the diff before approving the new revision. The registered plugin tools appear in `/tools` and chat suggestions. JS and TS plugins need Node.js 24 and OS isolation. Approved plugins receive task text and tool results. See the [API support and limits](docs/extensions.md#opencode).

In Windows Terminal (including direct launches without `WT_SESSION`) the `Ctrl+V` / `Ctrl+Shift+V` fallback runs in the focused composer and recovers focus after `Win+Shift+S` / `Win+V` overlays. KarryCode tries `PNG`, `image/png`, `JFIF`, `DIBV5`, `DIB`, `.bmp` and copied files (including mixed image + URL clipboards). `Alt+V` and `F7` remain available. Each turn includes current local date, time, weekday, UTC offset, and session event context. Standalone greetings such as “Hello!” use a single turn without tools.

Open `/creator` and describe a tool, skill, theme or panel. KarryCode can prepare a draft package and execute fixture tests after you preview the code. Installation shows the revision, diff, file access and scope. An installed tool is available on the next model call in the chat. Manage or restore approved revisions in `/extensions`. Use `karrycode --safe-ui` to recover the built-in layout and language. [Extension guide and translation-check example](docs/extensions.md)

## Scripts and CI

Use `-p` or `--print` to run one task in a fresh temporary chat. Pass `-` as the task to read it from stdin.

```sh
karrycode path/to/project -p "Add a test for the date parser"
karrycode -p - < task.md
```

PowerShell 7 can pipe a task from a UTF-8 file.

```powershell
Get-Content -Raw task.md | karrycode -p -
```

Set up the profile first. The run uses the approved project model or profile default and Approve for me rules. Progress and errors go to stderr, the final reply goes to stdout, and a completed reply returns exit code 0. Actions requiring confirmation are declined. Sandboxed commands, reversible project edits and eligible approved extensions may run automatically. The temporary chat and its plan stay in memory. `/skill <name> <task>` is available as a task. Menu commands require the interactive console.

On Windows, run under the account that owns the DPAPI profile. On Linux, use an available Secret Service keyring for unattended runs. Password-protected profiles require a terminal to unlock, and recovery from an unreadable snapshot requires interactive approval.

## Requirements

| Platform | Supported tools |
| --- | --- |
| Windows 11 x64 | CLI, browser tools, desktop control |
| Ubuntu and Arch Linux x64 | CLI and browser tools |

Browser automation uses an installed Chromium-based browser. With a cloud model, you need internet access and provider credentials. With a local model, start a compatible server separately, such as Ollama. KarryCode supports OpenAI Chat Completions, OpenAI Responses and Anthropic Messages. It is the standalone terminal agent in the [CarryCode ecosystem](https://github.com/harzer228/CarryCode).

## Tool comparison

Features depend on the platform and client. The Windows benchmark below measures resource use and time to the first interactive prompt.

| Criterion | KarryCode | Claude Code | Aider | Cline |
| --- | --- | --- | --- | --- |
| Implementation and startup | Native Rust executable | Distributed CLI | Python package | TypeScript CLI source and packaged binaries |
| Own or local models | Custom endpoints and compatible local servers | Gateways and compatible local servers such as Ollama | Custom providers and local servers such as Ollama | Custom providers and local models |
| Built-in live preview | Loopback server for static sites and optional Chromium tools | Dev-server preview in Claude Code Desktop | Browser UI for interacting with Aider. Project preview unverified | Browser tools for testing. Integrated CLI preview server unverified |
| Desktop control | Windows | Documented macOS computer use | Unverified | CLI desktop control unverified |
| Key storage | Encrypted local profile with OS-backed unlock or password | macOS Keychain or a permissions-protected credentials file | Environment variables, `.env`, or configuration files | Local secrets file with restricted permissions. CLI encryption unverified |

- [Claude Code gateways](https://code.claude.com/docs/en/llm-gateway) · [Ollama integration](https://github.com/ollama/ollama/blob/main/docs/integrations/claude-code.mdx) · [Desktop preview](https://code.claude.com/docs/en/desktop#preview-your-app) · [Computer use](https://code.claude.com/docs/en/computer-use) · [Authentication](https://code.claude.com/docs/en/authentication)
- [Aider package](https://github.com/Aider-AI/aider/blob/main/pyproject.toml) · [Local models](https://aider.chat/docs/llms/ollama.html) · [Browser UI](https://aider.chat/docs/usage/browser.html) · [API keys](https://aider.chat/docs/config/api-keys.html)
- [Cline CLI](https://github.com/cline/cline/blob/main/apps/cli/README.md) · [Local models](https://docs.cline.bot/running-models-locally/overview) · [Browser tools](https://cline.bot/install) · [Secret storage](https://github.com/cline/cline/blob/main/.clinerules/storage.md#storage-architecture)

## Windows resource use

**KarryCode used 14.1 MiB of RAM while streaming**, the lowest working set among the four CLIs in this test. Saving the encrypted conversation briefly raised its working set to about 270 MiB before it returned to about 14.3 MiB.

| CLI | Idle RAM, MiB | Streaming peak, MiB | Full-turn peak, MiB | Streaming CPU |
| --- | ---: | ---: | ---: | ---: |
| **KarryCode (1.2-beta development build)** | **12.3** | **14.1** | **270.2** | **0.075%** |
| Aider 0.86.2 | 200.2 | 248.2 | 248.4 | 0.387% |
| Claude Code 2.1.328 | 233.8 | 284.3 | 284.3 | 0.248% |
| OpenCode 2.2.5 | 414.7 | 523.0 | 523.0 | 0.326% |

Each value is the median of three runs on Windows 11 with an Intel Core i3-10105F. Every CLI streamed the same reply from a loopback test API. CPU percentages are relative to all eight logical CPUs. [Method, raw runs and reproduction](benchmarks/windows.md)

## Security & Privacy

- **Provider traffic.** KarryCode sends model requests to the connection you selected. Requests can contain the prompt, conversation context, attachments and tool results. The API key authenticates with that connection. Catalog requests go to the same provider.
- **Context compaction.** Automatic compaction and `/compact` send excerpts from the older conversation, including shortened tool results, to the active model to generate the summary.
- **Search, browser and MCP.** Web search sends your query to the search service selected in `/search`. Browser tools connect to the pages they open. Approved MCP servers can make their own requests. The built-in static preview listens on loopback.
- **Local credentials.** Keys and chat history live in an age-encrypted profile. The editable model file contains endpoints and limits. Windows uses DPAPI for the current user. Linux uses Secret Service when available or a profile password. While unlocked, the profile uses a protected local working directory.
- **Extensions.** Approvals bind a package's exact content and scope. Rhai code runs in a separate worker and receives JSON and explicitly listed files. External engines require AppContainer or Bubblewrap. Proposed writes use project permissions and conflict checks.
- **Desktop access.** Enable Windows control in `/setting`. Ask and Approve for me request ordinary application access once per chat. Full Access grants it automatically. Personal browsers and the desktop overview each require a separate reason and consent in every mode. Vision models receive a composite of permitted windows across monitors. Protected browser windows are masked. Stale input is canceled and returns an updated observation. Switching tabs suspends control. Manage grants with `/computer`.
- **Computer Use indicator.** A panel at the top of the screen shows the emergency shortcut. It lets clicks through and leaves focus in your app. The pointer on the panel stays still when Windows animations are off. Stop with `F8` or `Ctrl+F8` while control is active.

## Community & Updates

| Channel | What you'll find |
| --- | --- |
| **[Telegram · @KarryCode](https://t.me/KarryCode)** | Release announcements, feature previews, tips, and direct feedback |
| **[GitHub Releases](https://github.com/harzer228/KarryCode/releases)** | Windows Setup installer, portable binaries, and SHA-256 checksums |
| **[GitHub Issues](https://github.com/harzer228/KarryCode/issues)** | Bug reports and feature requests |

## Contributors

Special thanks to **[@Serj-Kir](https://github.com/Serj-Kir)** for his security, stability, and dialog paste contributions ([#7](https://github.com/harzer228/KarryCode/pull/7), [#9](https://github.com/harzer228/KarryCode/pull/9)) that helped shape KarryCode 1.0!

## Uninstall

On Windows, remove **KarryCode CLI** from **Settings → Apps → Installed apps** (if installed with the Windows Setup installer) or run:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/harzer228/KarryCode/main/install.ps1))) -Uninstall
```

On Linux, run:

```sh
curl -fsSL https://raw.githubusercontent.com/harzer228/KarryCode/v1.0-pre.271201/install.sh | sh -s -- --uninstall
```

Uninstalling keeps the encrypted profile for a later install.

[Telegram](https://t.me/KarryCode) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)
