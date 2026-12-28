# Changelog
## Unreleased

## 0.5.0 - 2026-12-28

- **Bridge expansion: formatter, linter, DAP, and SCIP arms.**
  Four new stanza kinds (`[[formatter]]`, `[[linter]]`, `[[dap]]`,
  `[[scip]]`) registered as config data in the one shared id
  namespace, and four new tools (`format_document`, `dap_run`,
  `scip_index`, `scip_query`) — surface 15 -> 19. Linters desugar
  into the checker machinery (existing `diagnostics` tool,
  cross-check authority) with two new native parser profiles,
  `gcc-1` and `lint-json-1`, beside `glslang-validator-1`.
  Formatters return text as data (the bridge never writes the
  caller's file); DAP runs are bounded scripted runs to the first
  stopped event (launch/attach responses are collected deferred —
  gdb-class adapters answer launch only after configurationDone;
  TCP adapters listen and the bridge connects as client); SCIP
  indexes are parsed by a bounded in-bridge protobuf reader (no
  new dependency). Tool specifics derive from the Owner's diver
  Neovim config; each stanza was admitted to the live config by
  its own same-session planted control (26 formatters by
  byte-parity against the tool's direct run, 6 linters
  clean-plant-clean, 5 DAP adapters stopped at planted
  breakpoints, 5 SCIP indexers with planted symbols found).
  Account: hatch
  `~/workspace/theodolite-bridge-expansion-20261228/ACCOUNT.md`.
- **publishDiagnostics URI rebase.** A server publishing under a
  root-relative `file://` URI (the bacon-ls locations shape) is
  rebased onto the session's workspace root when the rebased
  file exists, so the accumulation keys match the document's
  real URI; external paths keep their URI. (Adjacent to the
  M-10-class lumen zero: reproduced 2026-12-28 — member-crate
  plants in lumen's 34-member workspace never arrive through
  bacon-ls's default job scope at all; see the account.)

- Fleet shape cure (2026-12-11): agent card invocation now names the installed member `/opt/theodolite/bin/theodolite` (was `~/.local/bin/theodolite`). No code change.

## 0.4.0 - 2026-12-09

- **MCP Apps surface (SEP-1865, `io.modelcontextprotocol/ui`).**
  One read-only App: the LSP session + diagnostics board at
  `ui://theodolite/session-board` — pinned language-server
  sessions (phase, alive/dead, expected/actual versions) with
  per-file diagnostics, rendered at read time from live session
  state. The server advertises the extension with
  `mimeTypes: ["text/html;profile=mcp-app"]`, enables resources,
  and links the board from the `diagnostics` tool definition
  (`_meta.ui.resourceUri`). CSP allows no external origins and
  no host permissions are requested. The era guard now forwards
  `resources/list` and shape-validates `resources/read`
  (URI-less reads are refused at the guard with `-32602`).
  Additive only: every tool's text result is byte-identical
  with and without the extension, proven by the two-session
  protocol proof in `tests/apps.rs`.

## 1.1.0 - 2026-11-27

- **Checker v1: `[[checker]]` config kind (Decision 23).** A new
  stanza class beside `[[server]]`: one-shot external checker
  tools whose diagnostics cross-check the owning LSP server
  without displacing it. First profile:
  `glslang-validator-1` — the system `glslangValidator` run
  against Vulkan 1.3 (`authority = "cross-check"`), invoked
  explicitly through the existing `diagnostics` tool by naming
  the checker id; `session_status` on a checker id reports the
  run-record family (last run per document, version transcript,
  config hash) and no fabricated LSP state. Every other tool
  refuses a checker id with a typed error. Config is validated
  at load (unknown fields denied, version pin is an exact
  full-string match, per-stanza input/output/diagnostic bounds),
  runs are bounded (timeout, debounce, per-run temp dirs), and
  the parser has a golden corpus plus an adversarial fake-checker
  test family. Design: theodolite-coverage-20261124
  CHECKER-DESIGN.md. Gates: full suite 144/144 over three
  consecutive runs, clippy `-D warnings` clean, fmt clean; the
  live bridge with the restored stanza answers the checker path
  end-to-end (clean 0, planted GLSL error caught, restored 0).

## 1.0.3 - 2026-11-26

- Patch: add the MCP Registry ownership marker (`mcp-name: ai.qompass/theodolite`) to the README as shipped in the crate package; the 1.0.2 crates.io README lacked it and the Registry rejected the publish. No functional changes.


## 1.0.2 - 2026-11-26

- **GDShader route: legacy `rootPath` opt-in.** gdshader-lsp
  0.1.0 reads its project root only from the deprecated
  `rootPath` initialize param (its `main.rs`) and loads its
  builtin functions only when a root exists; the bridge sent
  the modern shape (`rootUri` / `workspaceFolders`) only, so
  through the bridge every builtin call false-positived
  ("Function 'vec3' does not exist") and the route could not
  be wired (SHADER-ADDENDUM item 4). New per-server stanza
  opt-in `send_root_path` (default off): for an opted-in
  server only, `initialize` also carries `rootPath`, the
  filesystem path behind `rootUri`. Stanzas without the
  opt-in are unchanged — no deprecated field is sent to a
  server that did not ask for it. Gates: config parse
  (opt-in loads, defaults off, non-bool refused), fake-lsp
  `rootpath` mode echoing the received field through
  documentSymbol (opt-in lands verbatim, default absent),
  and the live gdshader gate through the bridge in one
  session — bad 1 ("Expected Semicolon"), good 0 with the
  positive control live in the same session, so the zero is
  verified — with glsld (1 / 0) and Lua (bad 6 / good 0,
  sacrificial first query) regression reads unchanged.

## 1.0.1 — 2026-11-16

- **Nil-route clean-file fix.** The diagnostics settle wait
  required protocol evidence (a publish, a progress completion,
  or a quiescent report) postdating the last document sync —
  but nil publishes `publishDiagnostics` only for non-empty
  sets, so a clean .nix file produced no evidence, ever, and
  the call held to the ready deadline and failed
  `ServerNotReady` instead of returning the empty set. New
  per-server stanza opt-in `no_publish_means_empty_ms`
  (validated 250..=120000, and required to sit below
  `ready_timeout_ms`): for an opted-in server only, a full
  window of silence after the last content sync — nothing in
  flight, diagnostics generation stable across two polls —
  settles the wait with the accumulated (empty) set. The
  window is measured from the last content sync
  (didOpen/didChange/didClose); the bridge's own didSave
  re-assertions do not restart it. Servers without the opt-in
  are unchanged: silence still fails `ServerNotReady`, the
  Rust route's evidence rule is untouched, and a publish
  arriving inside the window still wins.

## 1.0.0 — 2026-11-09

The coverage release. Theodolite's claim is now an in-tree
record (COMPLIANCE.md) measured against the coverage SPEC's
five-part test, and the two bridge behaviours that record
exposed are fixed in the bridge itself.

- **Slice 0 readiness marker.** A read-class result served
  before a server has ever reported quiescence now carries
  `possibly_incomplete: "server_not_quiescent"` — a pre-load
  answer is never indistinguishable from a proven one (the
  Love Dolls failure shape). Applies to diagnostics, hover,
  location results, document/workspace symbols, and code
  actions under immediate readiness.
- **Symbol-result completeness.** `document_symbols` and
  `workspace_symbols` enforce a stated 1 MiB budget
  (`budget_bytes` in every envelope) instead of the general
  64 KiB result budget that made real outlines (a 369-symbol
  Lua file in the estate's own config) unreturnable. Overflow
  past the bound is the typed `ResultTooLarge` carrying the
  true count — results are complete or explicitly bounded,
  never silently truncated.
- **COMPLIANCE.md** (new): per-language coverage verdicts with
  exact server pins, transcripts, and licenses. Covered:
  Rust, Lua, TOML, Python, TypeScript, C#, WGSL, GDScript.
  Partial with named causes: Kotlin (androidTest classpath),
  D (serve-d diagnostics channel), RON (server method
  surface), Ren'Py (evaluation slice; standalone server
  spot-checked, not adopted).
- `bridge.toml.example` documents the Slice 0 rule: pair
  quiescent readiness with a cold-sized ready timeout for
  workspace-loading servers; the marker covers the rest.
- Test suite: 100 tests (suite counts per module in the
  release record), strict clippy clean.

## 0.2.2 — 2026-11

- Answer a modern-version initialize at the era guard.

## 0.2.1 — 2026-11

- Registry server.json for ai.qompass/theodolite; description
  trimmed to the registry limit.
- didSave for save-advertising servers, re-asserted while
  diagnostics evidence is outstanding (D-408).

## 0.2.0 — 2026-10

- rmcp migration: modern protocol era only (2026-07-28);
  dual-era/legacy support dropped (estate D-113).
