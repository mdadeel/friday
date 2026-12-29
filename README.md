# EDITH

A local-first AI assistant platform written in Rust.

EDITH (this repository is named `friday`) is a workspace of 15 crates implementing an agent runtime and the systems around it: an event bus, SQLite storage, tool execution, MCP integration, memory, voice, search, an HTTP API (`axum`), and a desktop shell — shipped as a background daemon and a CLI.

> **Status:** early development. Interfaces and behavior change frequently.

## Workspace layout

| Crate | Area |
|---|---|
| `crates/edith-core` | Core types and traits |
| `crates/edith-events` | Event bus |
| `crates/edith-storage` | SQLite-backed persistence |
| `crates/edith-models` | Model-provider adapters (Ollama, mock) and provider registry |
| `crates/edith-agent` | Agent runtime |
| `crates/edith-router` | Request complexity classification and model-tier routing |
| `crates/edith-tools` | Native tools and the tool policy engine |
| `crates/edith-mcp` | Model Context Protocol client (experimental, not yet wired in) |
| `crates/edith-memory` | Memory subsystem |
| `crates/edith-voice` | Voice I/O |
| `crates/edith-search` | Web search, SSRF-guarded page fetching and evidence extraction |
| `crates/edith-desktop` | System metrics, desktop app discovery/launcher and active-window inspection |
| `crates/edith-api` | HTTP API (axum) |
| `apps/daemon` | Long-running daemon (package `edith-daemon`) |
| `apps/cli` | Command-line client (package `edith-cli`, binary `edith`) |
| `prototype/` | Standalone React/Vite web prototype (all capabilities simulated) |

## Prerequisites

- A stable Rust toolchain (edition 2021).
- Optional: [Ollama](https://ollama.com) on `http://127.0.0.1:11434` for real model answers. Without it the daemon falls back to a mock provider.
- Optional, for the prototype: Node.js 20+ and npm.

## Build

```bash
cargo build --release --locked
```

## Run

```bash
# Daemon (listens on 127.0.0.1:4242 and a Unix socket)
cargo run --release -p edith-daemon

# CLI (binary `edith`); commands: status, tools, memory, apps [query], chat <message>
cargo run --release -p edith-cli -- status
```

## Configuration

The daemon reads the TOML file named by `EDITH_CONFIG`, or `edith.toml` in the
working directory, and otherwise uses built-in defaults. The sections are
`[server]`, `[storage]`, `[models]`, `[security]` and `[voice]`; see
`crates/edith-core/src/config.rs` for every key and default.

- **Auth token.** Every `/v1/*` route except `/v1/health` requires a bearer token.
  When `server.auth_token` is not set, the daemon generates a random token at
  start-up and writes it to a `token` file next to its Unix socket (by default
  under `$XDG_RUNTIME_DIR/edith/`). The CLI reads that same file, or the
  `EDITH_TOKEN` environment variable.
  The sample `edith.toml` in this repository sets a fixed placeholder
  `auth_token`; do not use that value on a machine where untrusted local
  software or web pages could reach the daemon.
- **CLI environment.** `EDITH_API_URL` (default `http://127.0.0.1:4242`),
  `EDITH_TOKEN`, and `EDITH_CONFIG` (to find the token file).
- **Browser access.** CORS is limited to `localhost`, `127.0.0.1` and `[::1]`
  origins, so only locally served pages (such as the prototype dev server) can
  call the API from a browser.
- **Tool policy.** Commands run only by bare program name from the automatic
  allowlist and inside the project root; tools marked "confirmation required"
  (for example `desktop.launch_app`, and therefore `POST /v1/desktop/launch`)
  are refused until an approval flow exists.

## Prototype

`prototype/` is a separate npm project (see [`prototype/README.md`](prototype/README.md)):

```bash
cd prototype
npm ci
npm run dev        # http://localhost:5173
npm test
npm run build
```

## Design documents

`docs/edith/` holds the EDITH 2.0 design and target specifications (start with
[`docs/edith/README.md`](docs/edith/README.md)). They describe the
intended system; some capabilities there, such as the approval flow and MCP
integration, are not implemented yet.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

CI runs the same checks plus the prototype's typecheck, tests and build.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
