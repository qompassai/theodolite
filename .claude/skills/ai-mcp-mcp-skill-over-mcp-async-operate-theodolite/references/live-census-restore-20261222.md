# Theodolite — binary-restore census, 2026-12-22 (evening)

Supersedes the displacement-damage paragraph of
`live-census-20261222.md` (the restore it pointed at as future
work is this census). Full record: hatch
`~/workspace/theodolite-binary-restore-20261222/RECORD.md`;
lane seat with transcripts and per-group reports: primo
`~/.local/share/pax/theodolite-binary-restore-20261222/`.

## State after the restore

- Live primo `~/.local/share/theodolite/bridge.toml` sha256
  `582f2489…`, byte-identical to the repo fixture
  `tests/fixtures/deployed-bridge.toml` (fixture == live).
  Repo commit `9d24294` on branch
  `pax/theodolite-python-languages-20261222` (local, unpushed).
- Census of the restored config: 124 distinct referenced
  binary paths, 54 missing at lane start — **all 54 restored
  to an existing, executable binary at the stanza pin**
  (52 pins matched verbatim at install; the exceptions and
  cures are listed below).
- `cargo test --no-fail-fast` on the synced tree: **152
  passed / 0 failed** (the glslang 16.7 warning-seed failure
  carried in the earlier census is cured — seed re-derived,
  `tests/fixtures/checker/warn2_167.frag`).

## Control outcomes (M-10 shape, through the bridge)

- **Proven (planted error caught + clean control, one
  session or the recorded sessions form):** taplo,
  crates-lsp, glsld, gdshader-lsp, neocmakelsp, protols,
  ruby-lsp, typescript-language-server,
  vscode-css-language-server, vscode-json-language-server,
  bash-language-server, yaml-language-server,
  astro-language-server, awk-language-server,
  dockerfile-language-server, intelephense,
  mdx-language-server, graphql-lsp, prisma-language-server,
  kotlin-language-server, texlab, terraform-ls (first-call
  ServerNotReady on schema preload; planted/restored pair
  in-session), tinymist, regal, atlas-ls,
  postgres-language-server, systemd-lsp, just-lsp, qlue-ls,
  dart-lsp, slangd, dbt-ls, apex-language-server,
  lwc-language-server, soql-language-server,
  agentscript-language-server, julia-lsp, sourcekit-lsp,
  renpy-language-server, gdscript (after re-pin),
  wgsl-analyzer (after repoint), csharp-language-server
  (sessions form), ltex-ls-plus (after the readiness cure),
  mojo-lsp-server (0/1/0; its first-ever control — the
  first attempt's base used `fn`, removed in Mojo 1.3,
  which the server itself flagged).
  Checkers proven standalone against their stanza command
  arrays: gdlint-check, sf-code-analyzer-check,
  firestore-rules-check.
- **Restored, no diagnostics exist to plant (upstream
  design; stanza records it):** vscode-html-language-server,
  air, sqls, shader-ls, autotools-language-server (a
  30-line TreeSitter server with no diagnostic logic; its
  stanza's `diagnostics_owner = true` is unsupported by the
  tool — flagged in the restore record, value unchanged).
- **Restored, control BLOCKED with named unblocks:**
  vue-language-server (no diagnostics evidence through the
  bridge for a bare .vue file, with or without the tsdk
  option; unblock: real Vue project gate workspace or
  bridge pull-diagnostics support), elixir-lsp (raw LSP
  publishes the planted pair after build; the bridge reads
  the first empty publish; unblock: bridge settle semantics
  that wait out the build), nginx-language-server (server
  initializes, publishes nothing for a broken conf raw or
  through the bridge; validation trigger undetermined).

## Config cures carried by the restore

- wgsl-analyzer: binary `/usr/bin/…` → `~/.cargo/bin/…`
  (pin matched verbatim there).
- csharp-language-server: SofusA wrapper (release
  5.4.0-2.26060.1; `--version` prints the pinned
  `csharp-language-server 0.7.1`) installed to
  `~/.local/share/theodolite/csharp-ls/`; env DOTNET_ROOT
  cured from the lost user SDK to `/usr/share/dotnet`.
  Change-sync re-diagnosis exceeds the bridge's 300 s
  request timeout (measured ServerTimeout); the gate passed
  in sessions form (CS1002 at the planted location).
- protols: exact-pin 0.13.1 cargo root at
  `~/.local/share/theodolite/protols/`; stanza repointed
  from `/usr/bin/protols`.
- vscode trio: pins 1.136.0 (a VS Code release number) →
  `4.10.0`, the restored vscode-langservers-extracted
  package version the wrappers answer verbatim.
- gdscript: pin 4.7.2 → installed Godot
  `4.8.stable.arch_linux.6b1d9928d`, after a raw route
  proof through the wrapper; bridge gate then PASS 0/3/0.
- ltex-ls-plus: `readiness` first-response → `immediate`
  plus `no_publish_means_empty_ms = 120000`. First-response
  is unsatisfiable for this server (it advertises neither
  documentSymbolProvider nor hoverProvider, so the probe
  has no request to try — the earlier "minutes-slow server"
  reading was each call burning the 300 s ready deadline).
  Gate: PASS 0/1/0 in ~10 s after the cure.
- Wrappers for all restored routes banked in repo `bin/`
  (36 new) so the live tree is no longer their only home.
