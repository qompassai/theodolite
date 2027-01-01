# Theodolite — live census of record, 2026-12-19 (GQ-05 refresh)

Every load-bearing fact in SKILL.md traces to one of these
artefacts, read live on primo via read-only commands
(`~/workspace/bin/primo-ssh`) in the refresh act. Nothing here
comes from the pre-refresh skill or from memory.

## Artefacts read

1. **primo `/opt/theodolite/` layout** — `bin/theodolite`
   plus predecessors (`.bak-20261212-pre-bridgefix`,
   `.bak-20261213-refresh`, `.bak-20261215-xdg`) and
   `bin/theodolite-fake-lsp` with its own backups;
   `specs/{agent-card.json,server.json}` plus backups;
   `config/` and `tools/` empty.

2. **primo `/opt/theodolite/specs/server.json`** — name
   `ai.qompass/theodolite`, version **0.4.0**, package
   `theodolite` 0.4.0; versionNote: "0.4.0: MCP Apps surface
   lands (SEP-1865) — one ui:// session + diagnostics board
   rendered at read time from live pinned-session state";
   description names `ui://theodolite/session-board`;
   generatedFrom gunsmith 0.7.0, 2026-12-15, sourceCommit
   `d8262e8`.

3. **primo `/opt/theodolite/specs/agent-card.json`** —
   invocation `/opt/theodolite/bin/theodolite --config
   /home/phaedrus/.local/share/theodolite/bridge.toml`,
   stdio, rmcp, protocolEra 2026-07-28; 15 tools listed;
   description states the two mutation tools
   (`code_action_apply`, `rename_apply`) are "registered
   only for clients the mutation gate admits".

4. **Live stdio probe of `/opt/theodolite/bin/theodolite
   --config ~/.local/share/theodolite/bridge.toml`**
   (2026-12-19, short-lived, exited after the probe):
   `initialize` at protocol 2026-07-28 → serverInfo
   `{name: "theodolite", version: "0.4.0"}`, capabilities
   declare the MCP Apps extension
   (`io.modelcontextprotocol/ui`, mimeTypes
   `["text/html;profile=mcp-app"]`), resources and tools;
   `tools/list` → **15 tools**: session_status, diagnostics,
   hover, definition, declaration, type_definition,
   implementation, references, document_symbols,
   workspace_symbols, code_actions, completion, formatting,
   rename_preview, session_restart. No apply tool is
   registered under the deployed config — the read-only
   surface is exactly what `mutation = "off"` predicts.

5. **Deployed config** primo
   `~/.local/share/theodolite/bridge.toml` — header:
   "Theodolite bridge config for the salvo-templates lane
   (2026-12-12). Minimal Rust-only deployment: bacon-ls as
   diagnostics owner… Values probed on primo 2026-12-12."
   Body: `mutation = "off"`, `ready_timeout_ms = 300000`,
   exactly one `[[server]]`: id `bacon-ls`, binary
   `~/.cargo/bin/bacon-ls`, `expect_version = "0.32.0"`,
   languages `["rust"]`, `readiness = "immediate"`,
   `diagnostics_owner = true`, initialization_options
   `{ useBaconBackend = true }`.

6. **primo mirror `~/.GH/Qompass/theodolite`** — checkout on
   branch `pax/theodolite-godot-resource-20261204` @
   `d8262e8` (2026-12-13), `server.json` + agent card dirty;
   tree `Cargo.toml` version **0.3.0** (manifest not
   restamped at the 0.4.0 landing), tree `server.json`
   0.4.0 / 0.4.0. `docs/CHARTER.md` lines 119–127 and
   `README.md` lines 78–111: `code_action_apply` and
   `rename_apply` exist, registered only under the mutation
   gate (`off` = none registered; `gated` + non-empty
   `mutation_allowlist` = named clients only).

## Before → after (skill claims)

- Version: 0.3.0 @ main `55e9906d` "verified 2026-12-02" →
  **0.4.0** from /opt server.json + live serverInfo probe;
  checkout branch/commit named; Cargo.toml 0.3.0 lag flagged.
- Posture: "13 closed read tools, no apply ever, by
  construction; no formatting tool" → **15 read tools
  named** (incl. completion, declaration, formatting,
  implementation, type_definition); apply tools named as
  existing-but-gated; read-only restated as resting on the
  deployed `mutation = "off"` line, checked per gate.
- Servers: "bacon-ls, rust-analyzer, lua-language-server,
  serve-d" as the launch set → capability vs deployment
  split: deployed bridge.toml is Rust-only, one server.
- Added: the 0.4.0 MCP Apps surface
  (`ui://theodolite/session-board`), which the skill never
  mentioned.
- Retained verbatim in substance (SOUND per L11): the
  positive-control / HELD-UNTESTED gate discipline, and the
  2026-12-19 GQ-16 scope correction on the producer-first
  supersession (with the workspace-shape variable now named
  alongside producer history).
