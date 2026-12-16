<p align="center">
  <img src="public/logo.svg" alt="pumr logo" width="96" height="96" />
</p>

<h1 align="center">pumr</h1>

<p align="center">
  <strong>An agentic coding harness for your desktop.</strong><br />
  Local-first, provider-agnostic: OpenRouter, Anthropic, OpenAI, Gemini and 190+ more
  providers from models.dev, or a local model server.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" alt="Platform" />
  <img src="https://img.shields.io/badge/Angular%2022%20%2B%20Tauri%20v2-f59e0b" alt="Built with Angular 22 and Tauri v2" />
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="pumr: a finished agent turn with its tool calls, the diff of a changed file and an @ mention in the composer" />
</p>

pumr connects LLMs to your codebase from a native desktop window. It runs the agent
loop, tool calls and secrets in Rust, keeps API keys in the OS keychain, and stores
sessions in SQLite. No project files leave the machine except the requests you approve.

## Features

### Agent and chat

![A prompt fanning out into reasoning, read, grep, edit and bash steps, with a sub-agent branch and a live cost meter](docs/features/banner-agent-chat.svg)

<table>
<tr>
<td width="42%" valign="top">
  <img src="docs/features/agent-chat.png" alt="A running turn: expanded reasoning, read, grep and edit tool calls, and the Stop and Queue buttons" />
</td>
<td valign="top">

- Multi-tab sessions grouped by project, with persistent history and archive/delete.
- Streaming responses, collapsible reasoning ("thinking") and a live agent status.
- Sub-agents: delegated tasks show up as their own sessions you can open and follow.
- Per-message and per-session cost, budget with remaining balance, cache-hit rate.
- Prompt queueing and reverting: drop later messages, restore files, resend a prompt.
- Export a chat's debug log as Markdown, with OS and app versions, every step, errors and
  permission decisions, to hand to an AI agent. A model you pick can anonymize it first.

</td>
</tr>
</table>

### Tools and permissions

![Commands passing a permission shield: safe ones run, git push asks with numbered choices, rm -rf is blocked](docs/features/banner-tools-permissions.svg)

<table>
<tr>
<td valign="top">

- A real tool loop in Rust: `read`, `write`, `edit`, `glob`, `grep`, `ls`, `bash`,
  `bash_output`, `webfetch`, `websearch`, `screenshot`, plus MCP tools.
- `read` also opens what is not plain text: a picture (png, jpg, gif, webp), which a
  model with vision then sees, the text of a PDF by page range, and a Jupyter notebook
  as its cells with what they printed. Any other binary file is named instead of read.
- The loop checks the agent's work as it goes: an edit answers with the lines around
  the change, a long build or test run can be waited for instead of run twice, and an
  agent that wants to finish with code it never ran anything against is asked once to
  run one of the project's checks. `screenshot` renders a page of the running app and
  shows the picture in the chat, so interface changes can be judged right there.
- Non-dangerous commands inside the project just run. When a prompt does appear it
  shows the command, why it asks and numbered choices, like Claude Code: yes; yes
  and don't ask again for `git push *` (this chat, or always); no. The scope can be
  changed under Customize. One grant auto-approves every queued request it covers,
  one deny clears the queue. A prompt nobody answers stays open until someone does;
  after ten minutes the waiting turn no longer keeps the computer awake.
- Dangerous commands and sensitive files (`.env`, keys, databases) get extra checks,
  especially outside the project. Inline code (`bash -c`, `node -e`), package
  downloads (`npx`) and hosts that `curl`, `git` or `ssh` contact always ask; network
  commands follow the same website allow/deny list as the web tools. On macOS the
  sandbox can take inline node and python code over instead (see below). `open` and
  `xdg-open` hand what they are given to another app, outside all of this: a web link
  follows the website list like any network command, a file or an app asks.
- MCP tools run inside their server, outside these checks, so every call asks. "Don't
  ask again" remembers one tool of one server, whatever its arguments, for the chat or
  always. A server whose configuration changed asks again, and the settings list what
  is always allowed.
- Strict, Balanced and Autonomous presets pick what runs without asking, and the
  debugger's Permissions view records every decision and why it was made.
- Tools are sandboxed to the active project and the folders you allow. A prompt about
  reading or listing a folder opens it for reading only, so letting the agent look at
  where your JDKs are installed does not let it change one; a folder is opened for
  changes when a change asks for it. Settings → Workspace lists both kinds.
- Behind the rules, the operating system confines every command and whatever it starts
  (`sandbox-exec` on macOS, Landlock on Linux 5.19 and newer; Windows has no equivalent).
  A command writes only to the project, your extra folders, temp folders and the caches of
  build tools, and cannot read the folders that hold keys (`~/.ssh`, `~/.aws`, …); git, ssh
  and the cloud tools keep the ones they work with. So a `make test` whose script deletes
  files outside the project is stopped even though the rules let it run. Nor does a
  command get into pumr's own data folder, which holds the chats of every project, the
  settings and the snapshots: a script in one project does not read the chats about
  another. That folder stays closed whatever folders you allow, except for the skills you
  installed, whose scripts the agent runs, and a command you do want in there has to run
  outside the sandbox. (Landlock can only allow, so on Linux a project or an allowed
  folder that contains pumr's data folder opens it.) On macOS a
  command also starts no other app: what `open` asks the system to launch would run
  outside the sandbox, so `open` works only as a command of its own, where the rules
  judge it, and an `open` inside a script or a build tool starts nothing. On macOS a second
  mode also closes the network, except for this machine and for commands whose hosts you
  allowed. A command the sandbox stops can ask to run outside it, which asks you every
  time, and Settings → Sandbox lists the folders and the commands that run outside it
  (tools with a sandbox of their own, such as browser tests, fail inside this one).
- A one-off script cannot be read like a command, and no saved rule covers it. So on
  macOS, while all commands inside the project run unasked, inline node or python code
  (`node -e`, `python3 -c`) and scripts fed to them through a heredoc do not ask either:
  they run in a tighter sandbox that reaches only this machine, writes only to the
  project, your extra folders and temp folders, starts no apps, reaches no other
  program and cannot change git hooks or `.git/config`. The same goes for a command
  whose arguments are only known when it runs. Code that names a file outside the
  project, a sensitive file or another host asks as before, and a script the tight
  sandbox stops can ask for the prompt and run normally. Settings → Sandbox turns this
  off; on Linux and Windows inline code keeps asking, and the agent is told to write a
  script file instead.
- Hooks are commands of yours that pumr runs at fixed moments, whatever the model
  remembers: before a tool call (to refuse it), after one (to format the edited file or
  report on it) and when the agent wants to finish (to send it back to work once). A hook
  reads the call as JSON on standard input, with the field names Claude Code uses, and
  answers with its exit code: 0 goes on, 2 hands what it printed to the agent. For
  example `prettier --write "$PUMR_FILE"` after every `edit|write` of `*.ts`, or
  `pnpm lint >&2 || exit 2` at the end of a turn. Hooks live in pumr's settings, for all
  projects or one, never in the repository, and cost no tokens unless one speaks.
- Commands run with the variables your shell profile exports, also when pumr was opened
  from the Dock or a launcher, so a skill that reads `$MY_CREDENTIALS/token` finds it as
  it does in your terminal.
- A project can have variables of its own (the pencil next to it in the sidebar): one
  `NAME=value` per line, such as `JAVA_HOME` and a `PATH` that starts with its `bin`.
  Every command and hook of that project starts with them, the rules read command lines
  with them, and the agent is told that they are set. A project that needs JDK 11 on a
  machine that defaults to another one then needs no prefix on every command.
- A command that changes `PATH` is judged by the folders it adds. One the agent cannot
  change runs unasked; one it can change (a folder of the project or one allowed for
  changes) asks, because a file there would run in place of a program. The prompt names
  the folder, and "don't ask again" trusts that folder on `PATH`, for the chat or always,
  rather than one command line. The settings list the trusted folders to take one back.
- A command that uses a key, token or credential file asks every time, and no command
  rule changes that. What can be remembered is the folder: "don't ask again" releases the
  sensitive files directly in it for commands, for the chat or always, and the settings
  list the folders to take one back.
- Long-running commands move to the background and can be stopped from the header.
- A command you have to run yourself, because it needs `sudo` or a password or you denied
  it to the agent, comes as a code block of its own. Every block of shell commands in the
  chat has a Run button next to Copy: it runs the block in the terminal dock, in the
  terminal on show while that waits at its prompt, and in a new one while a program runs
  there.

</td>
<td width="42%" valign="top">
  <img src="docs/features/tools-permissions.png" alt="A permission prompt for git push with the reason, a Network risk badge and numbered choices to allow once, for this chat or always" />
</td>
</tr>
</table>

### Diffs, history and context

![A diff card, a timeline of prompt snapshots with a restore arrow, @ mention chips and stacked AGENTS.md rules](docs/features/banner-diffs-history.svg)

![Side-by-side diff of an edited file, opened from the changed files list](docs/features/diffs-history.png)

- A shadow git repository snapshots every prompt — your real `.git` is never touched.
- Changed files show `+additions -deletions` and open a Monaco diff (inline or side-by-side).
- `@` mentions in the composer add files, directories, websites, skills or MCP tools
  as structured context for the next message. `@` followed by the start of a name lists
  the matching files and folders straight away; the letters only have to appear in order,
  so `@ces` finds `composer-editor.service.ts`.
- `Ctrl+Space` completes the word at the cursor with the project's files, folders and the
  classes, functions and other names its code defines, read from the source files of
  TypeScript, JavaScript, Rust, Python, Go, the JVM languages, C#, Swift, C, C++ and Ruby.
- Typing `/` in the composer lists its commands. `/btw` asks a quick side question about
  the session or anything else, also while the agent works; the answer appears below the
  chat box and never becomes part of the session. `/model`, `/mode`, `/effort` and
  `/provider` list their choices, picked with the arrow keys or by typing a few letters. `/revert`
  goes back to your last prompt after a confirmation. Each of your prompts is a command
  too: `/code-review src/auth` sends the Code Review prompt along with what follows it.
- `AGENTS.md` files (global, project, nested) are merged into the system prompt, and the
  right panel shows which rules apply and where they came from.

### System prompts and modes

![Prompt layers (base, security, testing, your prompts, mode prompt) feeding a custom mode that picks prompts, MCP servers and skills, chosen per session](docs/features/banner-prompts-modes.svg)

![The System prompts panel with built-in and custom prompts, next to the Modes panel editing a custom Payments review mode](docs/features/prompts-modes.png)

- Edit the base system prompt in Settings (with a reset to default) and switch the built-in
  Security, Testing and Software architecture prompts on or off.
- Write your own prompts in the right panel: name them, edit them and call them from the
  composer with a slash and their name. `/code-review` applies the built-in Code Review
  prompt to that one message; they are no longer part of every session's system prompt.
- Five prompts are built in, to call, edit or reset: UI/UX Designing, Code Review,
  Documentation Writer, Bugfix and Test Writer. `/test-writer` writes unit, integration or
  end-to-end tests, at the level you name or else the lowest one that shows the behavior.
- Modes decide what the agent sees. Each mode has its own system prompt and picks which of
  your prompts, MCP servers and skills it loads, whether the activated global prompts and
  project rules (`AGENTS.md`) apply, and whether it may only plan instead of editing files.
- Built-in modes: Coding (everything activated), Planning (plans with you, cannot write or
  edit files and runs only commands that read), Verification (runs the build and tests and
  reports PASS/FAIL/BLOCKED without changing code) and Nacked (base prompt only, for speed). Edit or reset them, or add your own.
- Pick a mode per session in the composer or with `/mode`; new sessions start in the default
  mode. `⌘⇧P` (`Ctrl+Shift+P` on Linux and Windows, configurable) switches to the next mode
  in the order of the mode picker, and from the last back to the first. The
  debugger shows how the system prompt was put together: base, global prompts and mode prompt.
- Memory: pumr remembers how you like to work. When a message shows a lasting preference
  ("ask me for every finding whether to fix it"), the agent proposes it, and once its answer
  is there a card asks whether to remember it; "Remember that ..." works too. Nothing is
  saved without your yes. It asks at most once per chat and once a day, less often after each
  no, and "Don't ask again" stops the suggestions. What is remembered goes to the agent in
  every chat and project, and Settings lists it to edit, add to or switch off.

### Providers and models

![A hub of your keys connected to OpenRouter, Anthropic, OpenAI, Gemini, xAI, Mistral, DeepSeek, Groq, Ollama, LM Studio and models.dev](docs/features/banner-providers-models.svg)

<table>
<tr>
<td width="42%" valign="top">
  <img src="docs/features/providers-models.png" alt="The model picker grouped by provider, with a filter per provider, context size, capabilities and prices per 1M tokens" />
</td>
<td valign="top">

- OpenRouter catalog with per-model endpoints: provider, uptime, tokens/sec, latency,
  and prices per 1M tokens. Providers that your OpenRouter privacy settings, provider
  lists or guardrails rule out are shown as blocked and cannot be picked.
- Direct providers with your own key: Anthropic (Messages API, with adaptive thinking and
  prompt caching), OpenAI, Google Gemini, xAI, Mistral, DeepSeek and Groq built in, local
  Ollama and LM Studio servers, and every OpenAI- or Anthropic-compatible provider in
  [models.dev](https://models.dev) (the catalog opencode uses): Together, Fireworks,
  DeepInfra, Cerebras, Hugging Face, Moonshot, Z.AI, MiniMax, Alibaba, Vercel AI Gateway,
  OpenCode Zen and many more. The catalog is cached and refreshed daily; prices, context
  windows and capabilities of direct models come from it (or the OpenRouter catalog).
- The model picker groups models by provider, with a filter per provider, and the
  composer always shows which provider the selected model runs on.
- Pick model, reasoning effort and provider routing per session; mark favorites.
- Vision and PDF attachments, including an image annotator for screenshots.

</td>
</tr>
</table>

### Integrations

![Config sources from Claude, Cursor, VS Code, Codex, opencode, Gemini CLI and Windsurf feeding discovered skills and MCP servers](docs/features/banner-integrations.svg)

![MCP settings listing servers detected in Claude Code, Cursor and Codex configs, each with its own switch](docs/features/integrations.png)

- Skills auto-discovery from standard locations (`~/.claude/skills`, `~/.config/opencode/skill`,
  `~/.agents/skills`, …), from the `skills` folder of plugins opencode loads from a local
  path, plus custom folders. A collection may group its skills in folders
  of their own. Loading a skill gives the agent its `SKILL.md` and names the files next to
  it, which the agent reads when the instructions call for them, without a prompt.
- MCP server discovery and connection (local `stdio` and remote streamable HTTP), with
  configs parsed from Claude, Cursor, Windsurf, VS Code, Codex, opencode, Gemini CLI and more.
- Skill marketplaces and the official MCP registry, treated as untrusted input: pumr
  shows metadata and copies files, but never runs code or edits agent config for you.

### Look and feel

![App windows in four themes, language chips and a sound wave](docs/features/banner-look-and-feel.svg)

![The same session in the Midnight, Daylight, Rosé Pine and Catppuccin Latte themes](docs/features/look-and-feel.png)

- 14 built-in themes (dark and light) plus a custom palette, glass panels, background
  images and notification sounds.
- Fully localised UI, available in 24 languages.
- Summon the window to the screen you are working on with a system-wide shortcut, or
  from the command line.

#### Summoning the window from the command line

`pumr --toggle` does what the window shortcut does: it brings a running pumr to the
front, or hides or minimizes it when it is the window in use, and starts pumr when it is
not running. `--open`, `--minimize` and `--hide` do one of these only.

Wayland desktops (COSMIC, GNOME, KDE Plasma, Sway, Hyprland) do not let apps grab keys
system-wide, so pumr's own shortcut does not work there. Add a custom shortcut
in the desktop's keyboard settings that runs the command instead. Settings → Window in
pumr shows the command for your install, such as the path of the AppImage, ready to copy.

## How it works

<p align="center">
  <img src="docs/puma-sit.svg" alt="pumr mascot" width="120" />
</p>

- The agent loop, provider calls and secrets live in Rust and never in the webview.
- API keys are stored with the `keyring` crate (macOS Keychain, Windows Credential
  Manager, Secret Service on Linux).
- Reverts and diffs use a per-project shadow git repo, so your own history stays intact.

The frontend is Angular 22 (zoneless, signals, standalone components) with Tailwind v4;
the backend is a Tauri v2 Rust core.

## Roadmap

- **Context and integrations:** smart project context, opencode agent import.
- **Polish:** OpenAI Responses API models (`-pro`, codex), Bedrock/Vertex, context-window management,
  packaging and signing.

---

## Development

### Requirements

- Node.js 24.15+ (24.x) or 26+ and pnpm 12
- Rust 1.94+ (stable) via [rustup](https://rustup.rs)
- Platform toolchain for Tauri v2 (on macOS: Xcode Command Line Tools)
- Linux AppImage builds bundle the GStreamer plugins WebKitGTK needs for sounds:
  install `gstreamer1.0-plugins-base`, `gstreamer1.0-plugins-good` and `gstreamer1.0-alsa`
  (see `src-tauri/appimage/gstreamer-plugins.txt`)

### Getting started

```bash
pnpm install
pnpm dev        # Angular dev server + Tauri window
```

First launch: open **Settings → Providers** and connect at least one provider: paste its
API key (stored in the OS keychain) or turn on a local server. Set an optional budget and
the default system prompt, then add a project folder and start a session.

### Scripts

```bash
pnpm dev        # run the app in development
pnpm bundle     # production bundle
pnpm test       # frontend tests (Vitest)
pnpm docs:screenshots   # regenerate the README screenshots in docs/
pnpm docs:banners       # regenerate the README feature banners
cargo test --manifest-path src-tauri/Cargo.toml   # Rust backend
```

### Project layout

```
src/                     Angular 22 (zoneless, signals, standalone components)
  app/core/              typed IPC wrappers, workspace/session/settings/model stores
  app/components/        sidebar, chat, composer, right panel, diff, permissions, settings
  public/i18n/           locale files (en.json is the reference)

src-tauri/src/           Rust core
  providers/             routes each model to its provider and key (`openai:gpt-5` ids go direct)
  providers/catalog      the providers: built-in ones with their quirks, plus models.dev's
  providers/models_dev   loads and caches the models.dev catalog
  providers/openrouter   model + endpoint APIs, usage/cost accounting
  providers/anthropic    Claude via the Messages API: models, thinking, caching, pricing
  providers/compat       OpenAI-compatible APIs (OpenAI, Gemini, xAI, Mistral, DeepSeek, Groq, local)
  providers/chat_completions  shared Chat Completions streaming and retries
  agent.rs               multi-iteration tool loop
  tools.rs               read/write/edit/glob/grep/ls/bash with permission gates
  read_formats.rs        what read makes of pictures, PDFs and notebooks
  permissions.rs         command glob rules, danger list, path and sensitivity checks
  sandbox.rs             the OS sandbox around commands: Seatbelt profile, Landlock rules
  hooks.rs               the user's commands before and after tool calls and at turn end
  memory.rs              remembered preferences: the remember tool and how often it may ask
  git.rs                 shadow git repo: snapshots, diffs, restore, branch info
  symbols.rs             the classes and functions a project defines, for completion
  processes.rs           background process registry
  broker.rs              permission request/response plumbing
  db.rs                  SQLite schema and queries (projects, sessions, messages, costs)
  config.rs              settings.json + OS keychain
  commands.rs            Tauri IPC surface
  control.rs             `pumr --toggle` and friends: hands window actions to the running pumr

src-tauri/appimage/      AppImage build for CI: linuxdeploy GTK and GStreamer plugins (native
                         Wayland, no bundled libwayland), the GStreamer plugins bundled for
                         sounds, verify.sh to check the result
```

Licensed under Apache-2.0.
