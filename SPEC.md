# Hermorah — Rust AI agent harness

> **Status:** v1 implementation specification. The current Rust implementation
> includes the shared agent runtime, providers, bounded tools, permission gates,
> JSONL sessions, attachments, Agent Skills, MCP tools, Ratatui terminal UI,
> GPUI desktop shell, diagnostics, headless/RPC/SDK invocation, account and
> package management, compaction, background tasks, checkpoints, lifecycle hooks,
> and the selected **Apocryphal Archive** artwork. This supersedes the AxolCode
> v0.2 prototype description in this directory. Research and API details were
> checked on **2026-12-29**.

## 1. Product definition

Hermorah is a **model-agnostic, local-first AI agent harness written in Rust**.
It provides an interactive terminal interface, a native desktop interface, a
persistent agent runtime, and tools for coding, research, writing, and general
terminal work. The same agent core must serve both interfaces; the desktop is not
a separate copy of the business logic.

The name and visual language are inspired by **Hermaeus Mora**, Skyrim's
**Daedric Prince of Forbidden Knowledge**. Hermorah is the product name inspired
by that figure (the canonical Skyrim spelling is Hermaeus Mora). That inspiration
supplies a name and an arcane visual motif, not a demonic personality. Hermorah
should sound like a clear, capable, helpful AI assistant.

Target platforms are Linux, macOS, and Windows. The TUI uses a Rust terminal UI
library; the desktop uses **GPUI** and `gpui_platform`. GPUI is a Rust GPU UI
framework from the Zed team, is Apache-2.0 licensed, and is currently pre-1.0,
so its crate versions must be pinned and upgraded together deliberately.

## 2. CLI contract

The three requested invocation forms have deliberately different behavior:

| Invocation | Frontend | Workspace behavior |
|---|---|---|
| `hermorah` | Terminal UI | Starts **general chat**. No project is adopted automatically; project file/shell tools remain unavailable until a workspace is selected. |
| `hermorah .` | Terminal UI | Starts a project session rooted at the canonicalized current directory. Project instructions, configuration overrides, and workspace-scoped tools are active. |
| `hermorah desktop` | Native GPUI desktop | Opens the desktop shell with a workspace picker and the most recent workspace available. |

An explicit path may also be supported as `hermorah [PATH]`. `desktop` is a
reserved subcommand; use `hermorah ./desktop` when the project directory itself
is named `desktop`.

Additional options should include `--dir`, `--model`, `--config`, and
`hermorah doctor`. All forms load the same YAML configuration and use the same
runtime. Command-line options apply only to the new session without silently
rewriting the user's configuration.

## 3. Architecture

```text
CLI / workspace resolver
        │
        ▼
Config + session store + permission policy
        │
        ▼
Shared AgentRuntime
  provider stream → normalized tool calls → permission gate → tools → results
        │                         │
        ├── event stream ────────┼──► Terminal UI (Ratatui)
        ├── event stream ────────┼──► GPUI desktop
        ├── event stream ────────┼──► headless output / newline-JSON RPC
        └── background/checkpoint/hook events ─► the same persistent journal
```

A small Cargo package can start with these modules:

- `src/main.rs`: `clap` argument parsing and frontend dispatch.
- `src/provider.rs`: provider normalization and streaming response parsing.
- `src/tools.rs`: bounded file, shell, search, and todo tools.
- `src/permissions.rs`: workspace confinement and permission rules.
- `src/session.rs`: append-only JSONL session storage.
- `src/config.rs`: YAML configuration and validation.
- `src/runtime.rs`: the shared agent loop.
- `src/attachments.rs`: bounded attachment loading and provider-ready encoding.
- `src/skills.rs`: Agent Skill discovery and lazy instruction loading.
- `src/mcp.rs`: stdio and streamable-HTTP MCP tool connections.
- `src/markdown.rs`: frontend-independent CommonMark/GFM parsing and styled lines.
- `src/invocation.rs`: headless output and newline-JSON RPC commands.
- `src/sdk.rs` and `sdk/`: Rust, Node/Bun, and Python wrappers around the shared runtime/RPC.
- `src/management.rs`: session, package, provider/account, MCP, and worktree management.
- `src/background.rs`: supervised shell tasks with stable IDs and typed events.
- `src/checkpoints.rs`: byte-preserving file-edit snapshots and restoration.
- `src/hooks.rs`, `src/memory.rs`, and `src/sandbox.rs`: lifecycle hooks, local context, and sandbox policy.
- `src/tui.rs`: terminal rendering, cursor editing, attachments, history, search, and command completion.
- `src/desktop.rs`: GPUI views, window state, desktop actions, and matching composer behavior.

The core must not depend on either UI crate. Useful dependencies are `clap`,
`tokio`, `reqwest`, `serde`, `serde_yaml`, `thiserror`, `uuid`, `ratatui`, `gpui`,
and `gpui_platform`; `pulldown-cmark` provides the shared Markdown parser. Versions
are selected during scaffolding, not assumed to be stable API contracts.

The runtime emits typed events such as `message_delta`, `thinking_delta`,
`tool_started`, `tool_finished`, `permission_requested`, and `turn_finished`. Both frontends
render those events and send the same user actions back to the core. Cancellation,
retries, output limits, and session recording live in the core.

## 4. Agent loop, tools, and persistence

The loop is:

1. Assemble system instructions, workspace context, and conversation history.
2. Stream from the configured provider and normalize its tool calls.
3. Run the shared permission gate before each tool call. Following Pi's
   `tool_call` extension hook, the gate may allow the call, block it with a
   reason, or request confirmation from the active frontend.
4. Execute approved tools and feed results back to the model.
5. Repeat until the model produces a final answer or the turn is cancelled.

The v1 tool set is intentionally small:

| Tool | Purpose |
|---|---|
| `read`, `write`, `edit` | Workspace file inspection and exact-text edits; show a diff before approval. |
| `bash` | One command per call, with a timeout and bounded output. |
| `glob`, `grep` | Bounded file search within the workspace. |
| `web_search`, `web_fetch` | SearXNG search and bounded readable-text fetching. |
| `todo` | A visible checklist for multi-step research and coding tasks. |
| `background` | Start a supervised shell task with a stable ID and streamed output events. |
| `skill_list`, `skill_read` | Discover installed Agent Skills and load full instructions lazily. |
| `mcp__server__tool` | Execute namespaced tools from configured stdio or streamable-HTTP MCP servers. |

File and clipboard attachments are limited to 4 MiB. The terminal's **Ctrl+V**
pastes clipboard images as PNG, clipboard text as a plain-text document, and a
clipboard path to an existing file as that attachment in either frontend. The composer displays
each pending item inline as an `[image: ...]` or `[document: ...]` marker. When
there is no text character at the cursor, Backspace or Delete removes the most
recent marker and its attachment. Images and binary documents use base64, while
UTF-8 documents retain text. Attachments are persisted with their message and
serialized using provider-specific multimodal content.

Agent Skills follow the `SKILL.md` directory convention. Project, user, state,
and Pi-compatible roots are searched recursively, and YAML frontmatter supplies
the routing description. Only metadata enters the system prompt; `skill_read`
loads the full instructions when the model invokes a skill. MCP configuration
supports stdio `command`/`args` and HTTP `url`/`headers`, environment expansion,
enabled flags, and timeouts. MCP tools are namespaced as
`mcp__<server>__<tool>` and use the same permission gate as built-in tools.
Optional planning disables MCP calls because their write behavior is not
annotated.

Providers support streaming and tool calling. The initial providers are an
OpenAI-compatible `/v1/chat/completions` backend and an Anthropic-style
`/v1/messages` backend; capability checks prevent unsupported model claims.
API keys can be supplied directly with `api_key` or through an environment
variable named by `api_key_env`. A non-empty direct `api_key` takes precedence;
environment variables remain preferable for hosted credentials.

Sessions are append-only, versioned JSONL files under the user state directory.
They record the workspace, model, messages, tool results, and permission changes
so a session can be resumed without losing its history. Empty sessions are not saved.
Resuming restores the complete saved conversation in both the terminal and
desktop frontends; scrolling and collapsing remain available for the full history.

## 5. Pi-style permissions

Hermorah follows Pi's permission-gate model and adds explicit policy modes for
`manual`, `accept-edits`, `plan`, `auto`, `dont-ask`, and `bypass`. In the checked Pi source, a
`tool_call` extension handler can inspect or mutate a call and return
`{ block: true, reason }`; Pi's examples include a dangerous-command gate and a
separate read-only plan-mode extension. Pi's older documentation also describes
its default as YOLO-like, with no permission prompt for every file operation or
command.

The shared runtime therefore has one permission gate around every tool call:

1. Apply workspace and path-confinement checks.
2. Evaluate configured `deny`, `ask`, and `allow` rules. Deny wins, then ask,
   then allow; if no rule matches, the configured fallback applies.
3. If the decision is ask, emit `permission_requested` and wait for the active
   frontend. If the decision is allow, execute the call. If the decision is
   deny, return a blocked result with a useful reason.
4. A frontend may approve **once**, **always**, or **deny** the call. An
   **always** decision writes a rule only after the user confirms persistence.

The `allow`/`ask`/`deny` lists are Hermorah's way to express that gate; they are
not presented as a Pi-wide settings schema. The default fallback is `allow`,
giving Pi-like YOLO behavior without requiring a prompt for every tool. An
`ask` fallback asks for every unmatched call, and non-interactive callers block
an unmatched ask by default. Tool annotations (read-only, destructive, and
open-world hints) can help choose which calls need confirmation; they are hints,
not a security boundary.

Rule specifiers include `Bash(git *)`, `Edit(src/**)`, `Read(...)`, `Write(...)`,
and `WebFetch(...)`. Permission checks must canonicalize paths and prevent symlink
escapes from the workspace. A blocked tool receives an error result explaining
why it was blocked, so the model can recover instead of hanging. Optional
read-only planning is implemented by disabling write tools and allowlisting
read-only bash commands in the gate, not by claiming that Pi has a built-in
permission mode. Workspace checks and explicit deny rules remain enforced even
when the fallback is allow.

## 6. YAML configuration and SearXNG

The default user configuration is `~/.hermorah/config.yaml`; sessions, history,
and logs live below `~/.hermorah/`. A project may optionally provide
`.hermorah/config.yaml`. Precedence is **CLI flags → environment → project
configuration → user configuration**.

A representative configuration is:

```yaml
version: 1
model: hosted/primary

providers:
  hosted:
    type: openai
    base_url: https://api.example.com/v1
    api_key_env: EXAMPLE_API_KEY
    models:
      - id: primary
        context: 128000
        max_output: 8192

search:
  provider: searxng
  base_url: http://localhost:8080
  timeout_seconds: 10
  max_results: 8
  safesearch: 1

permissions:
  default: allow
  allow:
    - "Bash(git status)"
    - "Bash(cargo test*)"
    - "Edit(src/**)"
  ask: []
  deny:
    - "Bash(rm -rf *)"

agent:
  max_turns: 50
  output_char_limit: 30000

ui:
  theme: dark
```

Configuration is validated at startup with useful errors for unknown fields,
invalid URLs, missing environment variables, and invalid permission decisions.

SearXNG searches use `GET {base_url}/search?q=...&format=json`. The query
parameter is `q`; optional parameters can include `categories`, `language`,
`pageno`, `time_range`, and `safesearch`. SearXNG only returns JSON when the
instance has enabled that format—an unset format can return **403 Forbidden**.
Hermorah must surface that error with a configuration hint rather than silently
parsing an HTML error page. Results are bounded by `search.max_results`, and
requests have a timeout.

## 7. User interfaces

### Terminal UI

The TUI provides a compact header with model and workspace, a streaming
conversation, a multiline composer, completion hints, status, and permission
prompts. It uses the terminal emulator's own background instead of painting a
separate RGB canvas; the light/dark configuration controls foreground styling.
User and assistant messages use CommonMark/GFM parsing for headings, emphasis,
links, code, lists, task lists, tables, quotes, footnotes, and rules. Terminal
styles combine violet accents with the Apocryphal Archive icon's mint and gold
colors in both themes. Markdown headings use a dedicated darker violet rather
than the brighter general accent. Arrow keys, page keys, mouse-wheel events, and Ctrl+Home/End scroll the wrapped
transcript; new output follows the bottom until the user scrolls away. Ctrl+O
collapses or expands all tool calls, while Ctrl+T collapses or expands all
thinking blocks. Both settings apply to blocks created after the toggle as well
as existing blocks. The
unframed layout follows the quiet, chat-first styling of Pi and Claude Code.
Slash commands include `/new`, `/resume`, `/permissions`, `/permission`, `/model`,
`/compact`, `/skills`, `/mcp`, `/workspace`, `/add-dir`, `/tree`, `/fork`, `/clone`,
`/name`, `/export`, `/import`, `/delete`, `/task`, `/tasks`, `/attach`, `/stop`,
`/checkpoints`, `/restore`, `/checkpoint-cleanup`, `/worktree`, `/edit`, `/reload`,
`/hotkeys`, `/help`, `/doctor`, and `/quit`. `Ctrl+V` pastes a clipboard
attachment, while `Ctrl+Q` or `/quit` exits and `Esc` interrupts a running turn.
Both frontends offer the
same **once**, **always**, and **deny** choices in permission prompts. Violet
separator rows distinguish the header and footer from the conversation and
composer. While a terminal turn is running, an animated spinner and the readable
status `Waiting for model` appear in the footer. Transient status messages
return to the appropriate ready, waiting, permission, or session status after
three seconds.

### Desktop UI

The desktop resembles **Claude Desktop** in information layout, not in copied
branding. Reference screenshots show a quiet sidebar with sessions grouped by
folder, a mostly unframed conversation, and a rounded composer with controls
underneath. Hermorah uses that structure with a session sidebar grouped by
workspace, a central conversation, and a prominent composer with model and
workspace details below it. A transparent 8 px outer margin and explicit 16 px
rounded clipping contain full-width child panels, with rounded sidebar/titlebar
elements and a matching native client-corner hint. A custom client-side titlebar
provides dragging, double-click zoom, minimize, maximize, close, and a right-click
window menu. Violet accents remain part of Hermorah's own visual identity. The
conversation supports native vertical scrolling and clickable controls for
collapsing or expanding all tool calls and all thinking blocks, including new
entries. User and assistant Markdown is rendered with styled GPUI text runs,
including emphasis, links, code, headings, and lists, with darker heading
colors in both themes. The interface supports
streaming answers, tool details, diffs, permission dialogs,
settings, and keyboard/mouse interaction through native GPUI views. The
titlebar and status area have violet separator rows, and a running turn displays
a loading symbol with the readable status `Waiting for model`. Its transient
status messages also expire after three seconds. The desktop composer accepts
`/quit` and `/worktree list|add PATH [BRANCH]|remove PATH`; worktree creation
uses the same management implementation and shared runtime as the terminal.
Desktop keyboard controls include **Ctrl+Q**, **Ctrl+O**, **Ctrl+T**, **Ctrl+V**,
and the configurable keybinding actions.

Both interfaces use the same permission decisions and session events. Neither
UI executes tools independently of the core.

The `desktop` Cargo feature is enabled by default, so the normal build produces
one binary containing both the terminal and desktop frontends. The `desktop-x11`
feature additionally enables GPUI's X11 backend for Linux users who need it.
Linux X11 builds require the native `libxkbcommon-x11` development library; if
the linker cannot find `-lxkbcommon-x11`, install the corresponding development
package or add its library directory to `LIBRARY_PATH`.

## 8. Brand, voice, and logo designs

### Voice rules

Hermorah is a name, not a demand for a fantasy character voice. The system prompt
should say, in substance:

> You are Hermorah, a helpful AI coding and research assistant. Be clear,
> concise, and practical. Do not role-play Hermaeus Mora or adopt a demonic or
> archaic fantasy persona.

Use ordinary, direct language such as “I’ll inspect the project, make the smallest
change, and run the tests.” Avoid forced phrases such as “Hark!”, “Vermis”,
“thou shalt”, and demonic warnings unless an error actually needs one.

### Logo concepts

The icons now follow the supplied Hermaeus Mora reference: a black organic
mass, many small eyes, curling tentacles, a glowing cyan center, and dark
library edges. The **Apocryphal Archive** is the selected primary mark; the
other designs remain alternatives. The assistant itself remains non-demonic.

![Hermorah daedric icon concepts](assets/icons/icon-sheet.png)

| Concept | Visual idea | Best use |
|---|---|---|
| **Daedric Mass** | An irregular black many-eyed organism with radial tentacles and a glowing cyan eye; dark book-like edges suggest Apocrypha. | Alternative concept; organic and grotesque rather than cleanly geometric. |
| **Apocryphal Archive** | A many-eyed creature emerging from an open ancient book, with a cyan eye and dark olive pages. | **Selected primary mark** for Hermorah; a grotesque, book-centered option for general chat and documentation. |
| **Daedric Orbit** | A ring of eyes around a black organism with radial tentacles and a cyan center. | Alternative concept for the desktop shell. |

The individual editable wordmark assets are:

- [Arcane Prism](assets/hermorah-prism.svg)
- [Open Spellbook](assets/hermorah-spellbook.svg)
- [Orbit](assets/hermorah-orbit.svg)

Square application icons and PNG exports are available in `assets/icons/`:

- [Apocryphal Archive — primary app icon](assets/icons/hermorah-app-icon.svg)
- [Daedric Mass — alternative](assets/icons/hermorah-prism.svg)
- [Daedric Orbit — alternative](assets/icons/hermorah-orbit.svg)
- [Monochrome Apocryphal Archive mark](assets/icons/hermorah-spellbook-monochrome.svg)
- [Favicon](assets/icons/hermorah-favicon.svg)
- [Icon sheet preview](assets/icons/icon-sheet.png)

The recommended TUI fallback is a text mark such as `✦ hermorah`; the desktop can
use the selected SVG at small and large sizes. The **Apocryphal Archive** is the
selected primary mark; the other concepts remain alternatives. The icon artwork
uses literal daedric imagery, but the assistant does not adopt Hermaeus Mora's
personality or dialogue. The final release should test the selected mark at
16 px and in light/dark themes.

## 9. Implementation plan

| Phase | Deliverable and exit criteria |
|---|---|
| **0 — common contracts** | Define the shared runtime, typed event stream, session journal, permission policy, workspace confinement, and frontend-independent presentation model. |
| **1 — invocation surfaces** | Preserve `hermorah`, `hermorah .`, and `hermorah desktop`; add headless output, newline-JSON RPC, and Rust/Node/Python SDK wrappers. Keep protocol output on stdout and diagnostics on stderr. |
| **2 — configuration, security, and memory** | Add permission modes, persistent approvals, additional workspaces, local instructions/memory, lifecycle hooks, sandbox policy, package/provider/MCP/account management, and atomic configuration saves. |
| **3 — sessions and context** | Support names, trees, forks/clones, JSONL/HTML import/export, provider-backed compaction, complete message restoration, file-edit checkpoints, and legacy JSONL compatibility. |
| **4 — execution environments** | Add supervised background shell tasks, captured output, cancellation with explicit `Stopped` status, and shared runtime integration for model and terminal invocation. |
| **5 — interactive parity** | Add composer undo, history, queued prompts, transcript search, external editing, configurable keybindings, plain-text accessibility mode, and desktop attachment parity while preserving existing scrolling, Markdown, themes, collapsing, and status behavior. |
| **6 — validation and documentation** | Validate formatting, Clippy, tests, builds, terminal/desktop smoke tests, sample configuration, and migration behavior. Native X11 checks require the system `libxkbcommon-x11` development library. |

Core phases 0–5 are implemented in the working tree. Optional later parity work
can include Pi's built-in `codemode` and `tool_search` extensions, SSH execution,
subagents, and fuller OAuth flows without changing the CLI contract.

## 10. Research references

- Pi: [official site](https://pi.dev/) and [source repository](https://github.com/earendil-works/pi), including its [`tool_call` permission-gate API](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md#tool-call-events), [`permission-gate.ts`](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/examples/extensions/permission-gate.ts), [`plan-mode`](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/examples/extensions/plan-mode/README.md), and security documentation.
- GPUI: [getting started](https://gpui.rs/get-started) and [repository](https://github.com/zed-industries/gpui).
- Claude Desktop: [official desktop documentation](https://code.claude.com/docs/en/desktop), used as a layout reference rather than a source of copied artwork.
- SearXNG: [Search API documentation](https://docs.searxng.org/dev/search_api.html).
- Skyrim lore: [UESP — Hermaeus Mora](https://en.uesp.net/wiki/Skyrim:Hermaeus_Mora)
  and [UESP — Apocrypha](https://en.uesp.net/wiki/Skyrim:Apocrypha). UESP describes
  Hermaeus Mora as the Daedric prince of knowledge and Apocrypha as an endless
  library containing all forbidden knowledge.

The implementation uses that lore as naming and visual inspiration; it does not
depend on reproducing any Skyrim dialogue or character behavior.
