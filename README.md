# Hermorah

Hermorah is a local-first, model-agnostic AI agent harness written in Rust. It
provides a Ratatui terminal interface and a native GPUI desktop interface, both
driven by the same `AgentRuntime`, permission gate, tools, and session store.
Headless execution, newline-JSON RPC, SDK wrappers, background tasks, and the
management commands use that same runtime rather than maintaining separate
tool loops.

The name and artwork are inspired by Skyrim's Hermaeus Mora, the Daedric Prince
of Forbidden Knowledge. Hermorah itself is a practical assistant, not a
role-played character.

## Quick start

Build one binary containing both frontends, then run either interface:

```bash
make build
make run       # terminal UI
make desktop   # native desktop UI
```

A fresh installation uses the offline `echo/demo` provider, so the terminal is
usable without an API key. To work in a project, start from its directory:

```bash
cargo run -- .
```

General chat does not adopt the current directory automatically. In the terminal,
select a project with `/workspace /path/to/project`, or return to general chat
with `/workspace general`.

Other invocation forms are:

```bash
cargo run -- /path/to/project
cargo run -- --dir /path/to/project --model echo/demo
cargo run -- doctor
cargo run -- desktop
```

The desktop uses a custom client-side titlebar with drag, double-click zoom,
minimize, maximize, close, and right-click window-menu controls.

`desktop` is a reserved command. Use `./desktop` when the project directory is
named `desktop`.

The default desktop feature uses GPUI's Wayland backend. For an X11 desktop,
enable the additional `desktop-x11` feature:

```bash
cargo run --features desktop-x11 -- desktop
```

Linux desktop builds require GPUI's native development libraries. In particular,
an X11 build needs the `libxkbcommon-x11` linker library, not just its runtime
`libxkbcommon-x11.so.0` file. On Fedora, install the development packages with:

```bash
sudo dnf install libxkbcommon-devel libxkbcommon-x11-devel
```

On Debian or Ubuntu, the corresponding packages are `libxkbcommon-dev` and
`libxkbcommon-x11-dev`. If a library is installed in a non-system location, add
its library directory to `LIBRARY_PATH` before building.

### Make targets

The [`Makefile`](Makefile) provides the same commands without typing Cargo
arguments:

```bash
make build        # one debug binary with terminal and desktop UIs
make run          # terminal UI
make desktop      # native desktop UI
make release      # optimized binary with both UIs
make check        # formatting, Clippy, tests, and desktop checks
```

Use `make doctor`, `make test`, `make fmt`, `make clean`, or `make install` for
the other common tasks. The X11 check requires the native library described
above; the default Wayland build does not require it.

## Terminal editing, scrolling, and completion

The composer has a real cursor and supports:

- **Tab / Shift+Tab**: cycle command completions; `/model ` also completes models.
- **Ctrl+Left / Ctrl+Right**: move to the previous or next word.
- **Shift+Left / Shift+Right**: select one character.
- **Ctrl+Shift+Left / Ctrl+Shift+Right**: select the previous or next word.
- **Left / Right / Home / End**: move by character or line.
- **Backspace / Delete**: delete the selection, or delete before or at the cursor.
  With no text character at the cursor, they remove the latest attachment marker.
- **Typing with a selection**: replace the selected text.
- **Ctrl+A / Ctrl+E**: jump to the start or end.
- **Ctrl+W / Ctrl+U / Ctrl+K**: delete the previous word, text before the cursor,
  or text after the cursor.
- **Ctrl+Z**: restore the previous composer text.
- **Ctrl+P / Ctrl+N**: move backward or forward through prompt history.
- **Ctrl+R**: search the transcript; type a query, press Enter, or Esc to cancel.
- **Esc**: interrupt a running turn; **Ctrl+V**: paste a clipboard attachment;
  **Ctrl+Q** or `/quit`: exit.
- **Up / Down / PageUp / PageDown / mouse wheel**: scroll the transcript. New
  output follows the bottom until you scroll away; **Ctrl+Home / Ctrl+End**
  jump to the top or bottom.
- **Ctrl+O**: collapse or expand all tool calls, including calls created after
  the toggle. **Ctrl+T**: independently collapse or expand all thinking blocks.

Messages entered while a turn is running are queued and start after the current
turn finishes. `/edit` opens the composer in `$EDITOR` (default `vi`), and
`/reload` reloads configuration, skills, hooks, and MCP servers. `/hotkeys`
prints the shortcut summary.

The terminal footer shows an animated loading symbol and `Waiting for model`
while a turn is running. Transient status messages return to the appropriate
ready, waiting, permission, workspace, or session status after three seconds.
Violet separator rows distinguish the header and footer from the conversation
and composer in both interfaces.

The desktop composer provides the same queued messages, prompt history, undo,
transcript search, external editor (**Ctrl+E**), and clipboard attachments
(**Ctrl+V**). It also accepts **Ctrl+Q**, **Ctrl+O**, **Ctrl+T**, and `/quit`.
Its native conversation view supports scrolling and independent tool/thinking
collapse controls. The desktop `/worktree list|add PATH [BRANCH]|remove PATH`
command uses the same management implementation as the terminal and switches
to a newly added worktree through a fresh shared runtime.

## Markdown and accessibility

User and assistant messages are rendered as CommonMark with GitHub-style
tables, task lists, footnotes, and strikethrough. Headings, emphasis, links,
code, lists, quotes, and rules receive distinct terminal styles. The terminal
uses the existing violet accents together with the Apocryphal Archive icon's
mint and gold colors in both light and dark themes. Headings use a darker violet
than the general accent color; tool results remain plain, scrollable text. The
desktop uses the same parsed structure with styled GPUI text runs.

Set `ui.plain_text: true` to use plain message bodies in either frontend without
changing the session data or provider behavior. Light and dark themes remain
available through `ui.theme`.

## Photos and documents

Press **Ctrl+V** to paste the system clipboard as an attachment in either
frontend. Copied images are converted to PNG; copied UTF-8 text becomes a
plain-text document. If the clipboard contains a path to an existing photo or
document, that file is loaded instead. Repeat **Ctrl+V** to attach more content
before sending the message. Each pending item appears inline in the composer as
an `[image: ...]` or `[document: ...]` marker. With no text character at the
cursor, **Backspace** or **Delete** removes the most recently added marker and
its attachment.

Attachments are limited to 4 MiB each, are stored with the session message, and
are serialized as image/document content for providers that support them. UTF-8
documents are sent as text; images and binary documents are base64 encoded.

## Skills and MCP

Agent Skills are directories containing `SKILL.md`. Hermorah discovers them in
`~/.hermorah/skills/`, `~/.agents/skills/`, `~/.pi/agent/skills/`, and the
corresponding project `.hermorah/skills/`, `.pi/skills/`, and `.agents/skills/`
locations. The system prompt advertises each skill's name, description, and
path; the `skill_read` tool loads its full instructions on demand. Use `/skills`
in the terminal to inspect the registry.

MCP servers can be declared in `config.yaml` under `mcp.servers`. A stdio server
uses `command`, `args`, optional `env`, `cwd`, `enabled`, and `timeout_seconds`;
a streamable HTTP server uses `url`, optional `headers`, and the same timeout
settings. Environment values such as `${DOCS_TOKEN}` are expanded. MCP tools
are exposed as `mcp__<server>__<tool>` and pass through the same permission gate
as built-in tools. A failed server does not prevent other tools from running.

```yaml
mcp:
  servers:
    filesystem:
      command: npx
      args: ["-y", "@modelcontextprotocol/server-filesystem", "."]
    docs:
      url: https://example.com/mcp
      headers:
        Authorization: "Bearer ${DOCS_TOKEN}"
```

Use `/mcp` in the terminal to refresh and inspect server connections.

## Configuration and account profiles

Hermorah reads `~/.hermorah/config.yaml` and, for a project session,
`.hermorah/config.yaml`. Set `HERMORAH_HOME` to use a different state directory.
The precedence is **CLI flags → environment → project configuration → user
configuration**.

See [`config.example.yaml`](config.example.yaml) for a complete hosted-provider
example. API keys can be stored directly in YAML with `api_key` or read from
an environment variable named by `api_key_env`. Supported provider types are
`openai`, `anthropic`, and the offline `echo`. A non-empty direct `api_key`
takes precedence over the environment fallback.

Useful environment overrides include:

- `HERMORAH_MODEL`
- `HERMORAH_SEARCH_URL`
- `HERMORAH_DEFAULT_PERMISSION` (`allow`, `ask`, or `deny`)
- `HERMORAH_THEME` (`dark` or `light`)

`hermorah doctor` checks the selected provider and the configured SearXNG
endpoint. It exits nonzero when a check fails.

Named account profiles are managed separately from provider definitions:

```bash
hermorah auth login work hosted env:EXAMPLE_API_KEY hosted/primary
hermorah auth list
hermorah auth use work
hermorah auth logout work
```

A profile stores the provider name, credential, optional environment variable,
and model. Selecting a profile applies those values through the existing
validated, atomic configuration writer. Literal keys remain supported, but
environment variables are preferable for hosted credentials.

Optional UI action bindings use key names such as `ctrl+x`, `f2`, or `enter`:

```yaml
ui:
  theme: dark
  plain_text: false
  keybindings:
    undo: ctrl+z
    search: ctrl+r
    editor: ctrl+e
```

The actions are `quit`, `paste`, `undo`, `history_previous`, `history_next`,
`search`, `editor`, `toggle_tools`, and `toggle_thinking`. Default bindings stay
active when no custom binding is supplied.

## Tools, permissions, memory, hooks, and sandboxing

The core exposes bounded `read`, `write`, `edit`, `bash`, `glob`, `grep`,
`web_search`, `web_fetch`, `todo`, and `background` tools. Project tools require
a workspace; file paths are confined to the primary and additional workspace
roots, including symlink-aware checks.

Permissions use `deny` → `ask` → `allow` precedence, with a configurable
fallback. Interactive frontends can choose **once**, **always**, or **deny**;
`always` adds a persistent allow rule after confirmation. Non-interactive
callers block unmatched `ask` calls unless `--yes` or an RPC permission driver
approves them. Permission modes include `manual`, `accept-edits`, `plan`,
`auto`, `dont-ask`, and `bypass`; deny rules still win.

Local instructions are discovered from `AGENTS.md`, `CLAUDE.md`, and project
`.hermorah/rules` files. Optional automatic memory is enabled with `memory` and
reads Markdown notes from the configured directory.

Hooks are discovered from `~/.hermorah/hooks.yaml` and project
`.hermorah/hooks.yaml`. A hook entry has an `event` (`tool`, `session`, or
`stop`), a `command` or `url`, a timeout, and an explicit `trusted` flag. Hook
outcomes can allow, deny, transform arguments, or emit an informational
message. Tool hooks run before the permission gate; lifecycle hooks use the
same runtime event path.

The optional sandbox policy supports `bwrap`, `docker`, `seatbelt`, `wsl2`, and
`none` backend names. It can disable network tools and constrain writable and
read-only paths. Sandbox authorization is applied before tool execution.

## Headless, RPC, and SDKs

Run one non-interactive turn with text, JSON, or newline-delimited event output:

```bash
hermorah --print "Summarize this project" --output text
hermorah --print "Hello" --output json --yes
hermorah --print "Hello" --output stream-json
```

Per-invocation options include `--model`, `--dir`, `--add-dir`, `--attach`,
`--session`, `--permission`, `--allow-tool`, `--exclude-tool`, `--yes`,
`--max-turns`, `--output-char-limit`, and `--system-prompt`. Protocol output
stays on stdout; diagnostics and errors go to stderr.

For RPC, start `hermorah --rpc` and write newline-delimited JSON commands to
stdin. Commands include `prompt`, `cancel`, `permission`, `ping`, and `quit`;
events are emitted on stdout with optional command IDs. Attachments can be
supplied as paths in a prompt command. For example:

```json
{"type":"prompt","id":"p1","prompt":"Hello","attachments":[]}
{"type":"permission","request_id":1,"response":"once"}
{"type":"ping","id":"c1"}
{"type":"quit"}
```

Rust embedders can use `hermorah::sdk::AgentSession`. The thin Node/Bun and
Python wrappers in [`sdk/`](sdk/) wrap the existing RPC process rather than
duplicating the agent loop:

```js
import { HermorahSession } from "./sdk/node.mjs";
const session = new HermorahSession();
session.prompt("Hello");
console.log(await session.nextEvent());
session.close();
```

```python
from sdk.python import HermorahSession
session = HermorahSession()
session.prompt("Hello")
print(session.next_event())
session.close()
```

## Sessions, compaction, checkpoints, and background work

Sessions are append-only JSONL records below `~/.hermorah/sessions/`. Empty
sessions are not saved. Use `/resume` in the terminal or the desktop session
sidebar to resume a saved conversation. The complete saved conversation,
including reasoning, attachments, tool calls, and tool results, is restored in
both frontends. Older JSONL session files remain readable.

Terminal session commands include `/new`, `/resume`, `/tree`, `/fork`, `/clone`,
`/name`, `/export`, `/import`, and `/delete`. The equivalent management surface
is available as:

```bash
hermorah sessions list
hermorah sessions show SESSION_ID
hermorah sessions rename SESSION_ID NAME
hermorah sessions fork SESSION_ID [BRANCH]
hermorah sessions clone SESSION_ID
hermorah sessions delete SESSION_ID
hermorah sessions export SESSION_ID [jsonl|html] [FILE]
hermorah sessions import FILE [ID]
hermorah sessions tree
```

`/compact` asks the configured provider for a summary and appends an explicit
compaction record. The visible history becomes a system summary plus retained
recent messages; the append-only journal is not silently trimmed.

File edits create byte-preserving checkpoints. Use `/checkpoints`, `/restore
CHECKPOINT_ID`, and `/checkpoint-cleanup [DAYS] [MAX_FILES]` to inspect and
restore them. Restoration is confined to current workspace roots.

Background shell tasks use stable IDs and typed events. Use `/task COMMAND`,
`/tasks`, `/attach TASK_ID`, and `/stop TASK_ID` in the terminal. The model can
also invoke the `background` tool. Task output is captured and bounded by the
same runtime infrastructure as other tool output.

Additional directories can be added with `--add-dir` or the terminal `/add-dir
PATH` command. `/permission` changes the live permission mode.

## Packages, providers, MCP, and worktrees

Reserved management commands are dispatched without selecting a project from
their path argument:

```bash
hermorah packages list
hermorah packages install NAME SOURCE
hermorah packages remove NAME
hermorah packages update NAME

hermorah providers list
hermorah providers check
hermorah providers login PROVIDER KEY
hermorah providers logout PROVIDER
hermorah providers use PROVIDER/MODEL

hermorah mcp list
hermorah mcp add NAME COMMAND [ARGS...]
hermorah mcp add-http NAME URL
hermorah mcp remove NAME
hermorah mcp enable NAME
hermorah mcp disable NAME
hermorah mcp login NAME TOKEN
hermorah mcp logout NAME

hermorah worktree list
hermorah worktree add PATH [BRANCH]
hermorah worktree remove PATH
```

Package state remains local in `~/.hermorah/packages.yaml`. Provider and MCP
changes use the same atomic configuration writer as interactive permission
updates. The terminal `/worktree` command creates a Git worktree and starts a
new runtime in that workspace.

## Development

```bash
make check
# or run the individual Cargo commands:
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --features desktop-x11 --all-targets
```

The desktop feature pins GPUI `0.3.0`; upgrade GPUI and `gpui_platform`
together because the crate is pre-1.0.

Editable brand assets and PNG exports are in [`assets/`](assets/). The selected
primary mark is **Apocryphal Archive**; see [`SPEC.md`](SPEC.md) for the design
and implementation specification.
