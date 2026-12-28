# Hermorah

Hermorah is a local-first, model-agnostic AI agent harness written in Rust. It
provides a Ratatui terminal interface and a native GPUI desktop interface, both
driven by the same `AgentRuntime`, permission gate, tools, and session store.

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
the other common tasks.

### Terminal editing, scrolling, and completion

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
- **Esc**: interrupt a running turn; **Ctrl+V**: paste a clipboard attachment;
  **Ctrl+Q** or `/quit`: exit.
- **Up / Down / PageUp / PageDown / mouse wheel**: scroll the transcript. New
  output follows the bottom until you scroll away; **Ctrl+Home / Ctrl+End**
  jump to the top or bottom.
- **Ctrl+O**: collapse or expand all tool calls, including calls created after
  the toggle. **Ctrl+T**: collapse or expand all thinking blocks, including
  blocks created after the toggle. The desktop provides equivalent controls,
  plus native conversation scrolling.

The terminal footer shows an animated loading symbol and `Waiting for model`
while a turn is running. Transient status messages return to the ready status
after three seconds. Violet separator rows distinguish the header and footer
from the conversation and composer in both interfaces.

### Markdown transcript

User and assistant messages are rendered as CommonMark with GitHub-style
tables, task lists, footnotes, and strikethrough. Headings, emphasis, links,
code, lists, quotes, and rules receive distinct terminal styles. The terminal
uses the existing violet accents together with the Apocryphal Archive icon's
mint and gold colors in both light and dark themes. Headings use a darker violet
than the general accent color; tool results remain plain, scrollable text. The desktop uses the same parsed structure with styled GPUI
text runs instead of displaying Markdown delimiters.

### Photos and documents

Press **Ctrl+V** to paste the system clipboard as an attachment. Copied images
are converted to PNG; copied UTF-8 text becomes a plain-text document. If the
clipboard contains a path to an existing photo or document, that file is loaded
instead. Repeat **Ctrl+V** to attach more content before sending the message.
Each pending item appears inline in the composer as an `[image: ...]` or
`[document: ...]` marker. With no text character at the cursor, **Backspace** or
**Delete** removes the most recently added marker and its attachment.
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

## Configuration

Hermorah reads `~/.hermorah/config.yaml` and, for a project session,
`.hermorah/config.yaml`. Set `HERMORAH_HOME` to use a different state directory.
The precedence is **CLI flags → environment → project configuration → user
configuration**.

See [`config.example.yaml`](config.example.yaml) for a complete hosted-provider
example. API keys can be stored directly in YAML with `api_key` or read from
an environment variable named by `api_key_env`.
Supported provider types are `openai`, `anthropic`, and the offline `echo`.
Providers accept either a literal `api_key` or an environment-variable name in
`api_key_env`; a non-empty direct `api_key` takes precedence.

Useful environment overrides include:

- `HERMORAH_MODEL`
- `HERMORAH_SEARCH_URL`
- `HERMORAH_DEFAULT_PERMISSION` (`allow`, `ask`, or `deny`)
- `HERMORAH_THEME` (`dark` or `light`)

`hermorah doctor` checks the selected provider and the configured SearXNG
endpoint. It exits nonzero when a check fails.

## Tools and permissions

The core exposes bounded `read`, `write`, `edit`, `bash`, `glob`, `grep`,
`web_search`, `web_fetch`, and `todo` tools. Project tools require a workspace;
file paths are confined to that workspace, including symlink-aware checks.

Permissions use `deny` → `ask` → `allow` precedence, with a configurable
fallback. Interactive frontends can choose **once**, **always**, or **deny**;
`always` adds a persistent allow rule after confirmation. Non-interactive
callers block unmatched `ask` calls.

Sessions are append-only JSONL records below `~/.hermorah/sessions/`. Empty
sessions are not saved. Use `/resume` in the terminal or the desktop session
sidebar to resume a saved conversation. The complete saved conversation,
including reasoning, attachments, tool calls, and tool results, is restored in
both frontends.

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
