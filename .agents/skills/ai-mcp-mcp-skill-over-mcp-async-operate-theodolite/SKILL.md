---
name: ai-mcp-mcp-skill-over-mcp-async-operate-theodolite
description: >-
  Use theodolite, the estate's headless LSP bridge MCP — 19 tools over
  pinned LSP sessions at 0.5.0 (the 15 read tools session_status,
  diagnostics, hover, definition, declaration, type_definition,
  implementation, references, document_symbols, workspace_symbols,
  completion, formatting, code_actions listing-only, rename_preview,
  session_restart, plus the bridge-expansion format_document, dap_run,
  scip_index, scip_query), plus two apply tools under the mutation
  gate (deployed bridge.toml: mutation = "off" — read-only by config, not by
  construction). The deployed config is the estate config at
  `~/.local/share/theodolite/bridge.toml` (census 2026-12-31:
  113 servers / 22 checkers / 27 formatters / 6 linters / 6 DAP /
  5 SCIP, 111 languages; not the repo fixture, 103 / 22). Use when
  a lane needs
  LSP diagnostics or semantics without an editor, when choosing theodolite vs
  periscope, or when a zero-diagnostics result must be verified. Trigger
  keywords: theodolite, bridge.toml, mutation gate.
compatibility: Requires theodolite installed on primo (/opt/theodolite/bin/theodolite) with the deployed estate bridge.toml and the pinned LSP servers for the languages in the task.
metadata:
  evidence:
    strength: self-reported
    supporting-families: 0
    maturity: unrated
  origin_lane: qompass
  content_label: sfw
---

# Theodolite — headless LSP bridge

Source of record: primo `~/.GH/Qompass/theodolite` (checkout
on branch `pax/theodolite-python-languages-20261222` @
`9d24294`, verified 2026-12-31; `server.json` and the agent
card dirty in the working tree). Install of record: primo
`/opt/theodolite/bin/theodolite`, version **0.5.0** —
`/opt/theodolite/specs/server.json`,
`/opt/theodolite/specs/agent-card.json` and live
`server/discover` + `initialize` probes (serverInfo
{name: "theodolite", version: "0.5.0"}, 2026-12-31) agree.
Binary sha256 `4d16508e…`, dated 2026-12-30. The specs'
generated-from stamp (gunsmith 0.16.0, sourceCommit
`3abe508`, 2026-12-28) predates that binary landing, so the
live probe is the deciding evidence. The tree `Cargo.toml`
in that checkout still reads 0.3.0: the crate manifest was
not restamped when 0.4.0 landed, so cite 0.5.0 from the
specs/probe, never from the manifest. Census:
`~/workspace/mcp-conformance-20261019/SERVERS.md` §theodolite.
Charter in tree: `docs/CHARTER.md` (routing vs periscope / SCIP /
phlow checks). Where this skill and the tree disagree, the tree wins.
Full census: `references/live-census-20261219.md`.

## Posture — read-only by deployed config, not by construction

- **19 tools** (live probe of the deployed config,
  2026-12-31, `tools/list` under `mutation = "off"`): the
  **15 read tools** `session_status`, `diagnostics`, `hover`,
  `definition`, `declaration`, `type_definition`,
  `implementation`, `references`, `document_symbols`,
  `workspace_symbols`, `completion`, `formatting`,
  `code_actions`, `rename_preview`, `session_restart`.
  There is **no** generic LSP-method tool, no `edit_file`,
  no `workspace/executeCommand` passthrough. `code_actions`
  lists only — payloads are never returned and never
  executed. `rename_preview` previews; it never applies.
  `formatting` returns edits; it does not write files.
- **Four bridge-expansion tools** are also registered at
  0.5.0: `format_document` (formatted text returned as data
  with both hashes and a `changed` flag; the bridge never
  writes the caller's file), `dap_run` (one bounded, scripted
  debug run on a configured DAP adapter — first stop reported
  as data; not an interactive session, no stepping),
  `scip_index` (runs a configured SCIP indexer; the parsed
  index is held by the bridge process) and `scip_query`
  (symbol lookup in that index, definition sites returned).
- **Two apply tools exist in the tree** — `code_action_apply`
  and `rename_apply` (CHARTER.md, README.md) — registered
  only under the mutation gate: `mutation = "off"` (the
  default) registers none; `mutation = "gated"` with a
  non-empty `mutation_allowlist` registers them for named
  clients only. The deployed primo bridge.toml carries
  `mutation = "off"`, so the surface lanes actually get is
  read-only **by that config line** — check it as part of
  any gate; a config change, not a code change, is what
  would open the apply surface.
- An MCP Apps surface rides along at 0.5.0 (live
  `resources/list`, 2026-12-31):
  `ui://theodolite/session-board` (SEP-1865) renders the
  pinned sessions and per-file diagnostics for hosts that
  support it; all tool text results are unchanged by it.
- Theodolite owns its own pinned server sessions and never
  touches an editor. Periscope is the opposite (answers through
  the human's live Neovim). Need the human's actual editor
  state → periscope. Need editor-free, reproducible gates →
  theodolite.
- Launch: `theodolite --config <bridge.toml>`; servers are
  config data, not code. **Deployment history (Rule 13):** the
  full estate config was displaced on primo
  `~/.local/share/theodolite/bridge.toml` by a salvo-templates
  lane's minimal Rust-only file (one bacon-ls stanza,
  2026-12-12; preserved 2026-12-22 as
  `bridge.toml.bak-20261222-minimal-rustonly`) and **restored
  2026-12-22** from the repo fixture under the Owner's
  Python-tooling commission, then extended in the same
  commission. The deployed config then equalled the repo
  fixture (`tests/fixtures/deployed-bridge.toml` in primo
  `~/.GH/Qompass/theodolite`). **Refresh 2026-12-31:** it no
  longer does — the live config has expanded past the fixture
  (live sha256 `e9a2e8c6…`, parsed 113 servers / 22 checkers /
  27 formatters / 6 linters / 6 DAP / 5 SCIP, 111 languages;
  fixture sha256 `582f2489…`, parsed 103 servers / 22
  checkers). The live config is the config of record; do not
  cite fixture == live. **Displacement damage:** 54 of the 99
  binaries the restored config references were lost with the
  displaced install tree and do not exist on primo; the
  config is restored to record but those routes stay dead
  until their binaries are reinstalled (census + per-server
  control results: hatch
  `~/workspace/theodolite-python-tooling-20261222/RECORD.md`).
  **Damage cured the same evening (2026-12-22):** all 54
  binaries reinstalled at their stanza pins and re-proven
  route by route (planted-error gates through the bridge;
  three routes blocked on bridge evidence semantics with
  named unblocks, five servers own no diagnostics by
  upstream design). Live config == fixture at sha256
  `582f2489…`, repo commit `9d24294`; census:
  `references/live-census-restore-20261222.md`, record:
  hatch `~/workspace/theodolite-binary-restore-20261222/RECORD.md`.
- **Python coverage (diver spec, 2026-12-22):** diver's
  enabled Python LSPs are the requirement — `basedpyright`
  (owner; 1.40.2 via `uv tool install basedpyright`), `ty`
  (`ty server`, 0.0.7), `pyrefly` (`pyrefly lsp`, 0.45.2 —
  its stanza must carry `settings = { pyrefly =
  { displayTypeErrors = "force-on" } }` or it publishes no
  type errors), `ruff` (`ruff server --preview`), the
  `ruff-check` checker, and `jedi-language-server` kept as
  the non-owner fallback route (diver no longer enables
  jedi; disposition + reasoning in the record §1.6). All six
  routes passed M-10 planted controls 2026-12-22, as did the
  bacon-ls Rust route after the restore.
- **20 new languages (2026-12-22, Owner-ranked):** Nix (nil,
  nixd, statix-check, deadnix-check) and Markdown (marksman,
  markdownlint-cli2-check, ltex-ls-plus) first by ruling,
  then Haskell, Erlang, Perl, Clojure, Gleam, Crystal,
  Fortran, Solidity, SystemVerilog, OCaml, F#, Janet,
  MATLAB, Puppet, Jinja, Fennel, Elm, Nickel — each gated
  by a same-session planted control through the bridge;
  blocked slots and alternates are accounted in the record
  Part 2, not silently dropped.

## The zero-diagnostics trap (estate-proven, do not relearn)

- Theodolite speaks MCP on stdio, not LSP — a raw LSP client
  gets silence (its `initialize` never answers). FC-5,
  2026-12-18, was this trap. Drive diagnostics gates via MCP
  `tools/call diagnostics` against
  `/opt/theodolite/bin/theodolite` with config
  `~/.local/share/theodolite/bridge.toml` (the
  `theodolite_check.py` pattern), always with a same-session
  planted-E0308 positive control **and** a known-clean control
  file, so a zero is a verified zero.
- A zero count is VERIFIED only with a same-session-shape
  positive control: plant a known error (e.g. E0308), see it
  reported, restore byte-identical, see zero again. A clean
  result without its control is UNVERIFIED, not PASS
  (verifier clause).
- Rust route: ~~the locations file must exist and be current
  **when the session starts** — mid-session creation is not
  picked up. Producer first (`bacon --headless -j bacon-ls` or
  editor bacon), then theodolite.~~ **Superseded 2026-12-18:**
  the current stack (theodolite 0.5.0 + bacon-ls 0.32.0) needs
  no `.bacon-locations` producer pre-step — the Nov-era
  producer-first rule is obsolete (diagnosis 2026-12-18: the
  passing MCP sessions ran with no locations file present).
  **Scope correction 2026-12-19 (GQ-16 evaluation, Rule 13):**
  that supersession overgeneralized. It holds only where a
  bacon producer run has already completed for the workspace
  (producer history: a settled `.bacon-locations` at session
  start, or a warm backend from an earlier session — the
  passing sessions the diagnosis rested on all had one). For
  a workspace with **no producer history — every fresh
  worktree** — ~~producer-first is **reinstated**: run
  `bacon --headless -j bacon-ls` to build-finished in the
  worktree BEFORE the first theodolite session there.~~ A first
  session's own background bacon recreating the file
  mid-session does not make that session's reads live
  (Battery E behaviour, `REVIEW.md` in
  `~/workspace/theodolite-rust-route-review-20261110/`), and
  the bridge config's `readiness = "immediate"` means the
  bridge never waits for the backend. Evidence: the four
  HELD-UNTESTED zeros of 2026-12-19 (avatar-transfer lumen +
  torogao, sprite-motion lumen fold, ardor sprite panel) are
  all no-producer-history workspaces — and all four are also
  large full-workspace branch worktrees, while the same day's
  passing gates (Dayzuke standalone crate, Dayzuke
  lumen-main, fathom sealed-archive seat) were small crates
  or mirror checkouts; workspace shape and producer history
  are the two variables the evidence separates on, and the
  owed reproduction lane varies scale directly. Full
  evaluation: hatch
  `~/workspace/night-20261219/sections/GQ16-17.md` §GQ-16.
  **Struck as a cure 2026-12-20 (M-10 reproduction, Rule 13):**
  the producer-first reinstatement above does not survive the
  settling reproduction. Producer history — of the root
  workspace, of the subject's own workspace, settled before
  the session, or landed mid-session — never made a session
  report a diagnostic the producer demonstrably produced
  (arms i-c/i-t: a settled, grep-verified control-containing
  export on disk; a fresh session still read 0 in ~0.5 s; in
  the no-producer arms the in-session backend never started a
  cargo job at all). The loss sits in the bridge/session leg,
  not in producer history, export timing, target warmth, or
  the wrapper pin. Full record: the M-10 addendum in hatch
  `~/workspace/night-20261219/sections/GQ16-17.md`.
- **Interim law (2026-12-20, until the bridge defect is
  isolated and cured):** a theodolite zero is **UNTESTED**,
  not evidence of zero diagnostics. No lane may cite a
  theodolite zero as a gate pass unless the same session first
  registered a planted control (control reported → restored
  byte-identical → zero). Until the bridge/session defect is
  isolated and cured, the verification of record for Rust
  work is the cargo gate set (build / test / clippy, as the
  commission specifies); theodolite output is advisory only.
  bacon-ls ≥0.23 engages its
  Bacon backend only via `initialization_options
  { useBaconBackend = true }`; single-line `line_format` only.
  Full record: `~/workspace/theodolite-rust-route-review-20261110/REVIEW.md`.
- `session_status` printing `not_started` is not a failure signal.
- Treesitter/LSP caches lag buffer edits: after a rewrite,
  verify extracted ranges against fresh parses before trusting
  positions (AGENTS.md treesitter staleness note).

## Gates

- Before citing diagnostics in a gate: the same session must
  first have registered a planted control (interim law,
  above) — a zero from a session that never registered its
  control is HELD-UNTESTED, never a pass — plus
  `session_status` recorded, config path
  named, and the deployed config's `mutation = "off"` line
  confirmed when the gate's claim depends on the read-only
  posture. Record gates TRIPPED / HELD-UNTESTED / NOT RUN.
- Suite counts are version-stamped, never floated: the
  0.3.0-era figures (152/0 in a programme brief at the old
  main pin; SERVERS.md's 0.2.1 cut was 91/0) do not describe
  the 0.5.0 binary — re-measure before quoting any count
  against it.

## Bloch

SFW mechanism only; this server and skill are qompassai-side.

## Guardrails

- Preconditions: the deployed config is the live estate config at `~/.local/share/theodolite/bridge.toml` (the config of record; no longer byte-identical to the repo fixture) and the session for the target language is up — session_status is the first call when server or checker state is in question; a zero-diagnostics result is verified, never taken at face value.
- Forbidden: calling an apply-class tool while the deployed mutation gate is off and reporting it as applied — the deployed bridge is read-only by config (mutation = "off"); routing editor-interactive work through theodolite that belongs to periscope; inventing a tool, argument, or schema — call shapes come from the server's live registry.
- Stop conditions: the pinned server for a language fails to start, or diagnostics and the session state disagree — stop and name it; a silent zero is a finding, not a pass.
- Owner-escalation acts: flipping the mutation gate, and changing the deployed bridge.toml server or checker set, are Owner acts, never lane acts.

## Outputs

- Artefacts: the theodolite readings — diagnostics, hover, definition and reference results, document and workspace symbols, completion and code-action listings, and rename previews, each naming its pinned session.
- Homes: the calling lane's record home; this skill writes nothing of its own — apply-class results exist only under a separately authorized mutation gate.
- Formats: the theodolite tools' own result shapes, with diagnostics quoted exactly as returned.
- Verification: a zero-diagnostics claim reconciles against session_status and the checker roster for that language before it is reported.
- Failure output: the bridge's refusal verbatim, naming the session or language it failed on.
