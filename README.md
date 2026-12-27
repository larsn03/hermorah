# Hermorah

Hermorah is a local-first, model-agnostic AI agent harness written in Rust. It
provides a Ratatui terminal interface and a native GPUI desktop interface, both
driven by the same `AgentRuntime`, permission gate, tools, and session store.

The name and artwork are inspired by Skyrim's Hermaeus Mora, the Daedric Prince
of Forbidden Knowledge. Hermorah itself is a practical assistant, not a
role-played character.

## Quick start

```bash
cargo run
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
cargo run --features desktop -- desktop
```

`desktop` is a reserved command. Use `./desktop` when the project directory is
named `desktop`.

## Configuration

Hermorah reads `~/.hermorah/config.yaml` and, for a project session,
`.hermorah/config.yaml`. Set `HERMORAH_HOME` to use a different state directory.
The precedence is **CLI flags → environment → project configuration → user
configuration**.

See [`config.example.yaml`](config.example.yaml) for a complete hosted-provider
example. API keys are read from environment variables, not stored in YAML.
Supported provider types are `openai`, `anthropic`, and the offline `echo`.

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
sidebar to resume a saved conversation.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets
cargo test
cargo check --features desktop --all-targets
```

The desktop feature pins GPUI `0.3.0`; upgrade GPUI and `gpui_platform`
together because the crate is pre-1.0.

Editable brand assets and PNG exports are in [`assets/`](assets/). The selected
primary mark is **Apocryphal Archive**; see [`SPEC.md`](SPEC.md) for the design
and implementation specification.
