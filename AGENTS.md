# AGENTS.md — theodolite

## What this repo is

A headless, deterministic LSP bridge MCP server
(`ai.qompass/theodolite`, IDEA-0092): pinned language-server sessions
exposed as bounded read tools for editor-free contexts — primo
workers, gates, sandbox agents.

Theodolite is the complement of periscope (IDEA-0013): periscope
answers through the human's live Neovim; theodolite owns its own
pinned server sessions and never touches an editor.

Design authority: `~/workspace/lsp-mcp-study-20261025/SPEC.md`.
Build record: `BUILD-REPORT.md`. Consumer charter (routing vs
periscope / SCIP / phlow checks, client setup, mutation posture):
`docs/CHARTER.md`. Licence: Apache-2.0. Version in `Cargo.toml` and
`server.json`: 0.3.0.

## Surface

Read class (v1 + P3 read-class completion). Tools: `session_status`,
`diagnostics` (push accumulation merged with pull where the server
advertises it, per-diagnostic channel provenance), `hover`,
`definition`, `declaration`, `type_definition`, `implementation`,
`references`, `document_symbols`, `workspace_symbols`,
`code_actions` (listing only — payloads never returned, never
executed), `rename_preview`, `session_restart`.

There is no generic any-LSP-method tool, no `edit_file`, no
formatting tool, and no `workspace/executeCommand` passthrough — the
surface stays a closed list by construction. Note the agent card
also describes two mutation tools registered only for clients the
mutation gate admits; see `.well-known/agent-card.json`.

Servers are config data, not code: bacon-ls (diagnostics owner),
rust-analyzer (semantics), lua-language-server (second proof
server), serve-d (D; config entry and unit coverage landed,
live-session parity passed 2026-10-26 — see the README's serve-d
capability notes for its readiness and `--require` rules).

## Layout

- `src/` — the server; binaries `theodolite` (`src/main.rs`) and
  `theodolite-fake-lsp` (`src/bin/fake_lsp.rs`).
- `tests/`, `tools/`, `bin/`, `docs/` (only `CHARTER.md` in the
  evidence pack), `server.json`, `bridge.toml.example`.
- Root records: `BUILD-REPORT.md`, `P2-REPORT.md`, `COMPLIANCE.md`,
  `EXECUTION.md`, `CHANGELOG.md`.

## Build / run entry points (evidence: Cargo.toml, flake.nix)

Single Rust package (edition 2024), framing on the official Rust
MCP SDK `rmcp =3.8.0` (fleet pin — one rmcp version across every
estate server; bumps are single fleet events).

From `flake.nix`:

- `nix build` — sandboxed package build (crane; no network at build
  time, all inputs pinned in `flake.lock`)
- `nix flake check` — the package build (its check phase runs the
  test suite where doCheck is set)
- `nix develop` — dev shell with the pinned toolchain

Cargo remains the fast dev loop on the host. Toolchain is also
pinned by `rust-toolchain.toml`.

## Agent memory and skills

- Repo memory, if present, lives under `.agents/memory/`; check it
  before starting.
- Skills slots, if present, are `.claude/skills/` for Claude Code;
  the evidence pack lists no skills entries for this repo.
