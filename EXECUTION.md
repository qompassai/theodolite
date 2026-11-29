# Theodolite next-10 — EXECUTION record

**Commission:** Owner ruling 2026-11-28 06:17 PT — PLAN.md adopted AS
RANKED. Build order per plan §2 sequencing note: **set 4 (Slint)
first**, then 1, 2, 3, 5, 6, 7, 8, 9, 10. Companion work (§4):
re-probe sweep for the verdict-stale five (GDShader first) and the
shader-ls ownership-comment fix, scheduled where the plan implies
(§4 says the ownership fix "rides set 5's lane"; the sweep was
recommended "alongside set 1").

**Repo discipline:** primo mirror `~/.GH/Qompass/theodolite`, local
branch `pax/theodolite-next10-20261128` (single programme branch —
batches 4/5 landed per-batch; one commit per set keeps the programme
reviewable as a stack). NO push. Fixture-and-live land in one act per
set (plan §4 fixture-sync discipline): edit live
`~/.local/share/theodolite/bridge.toml` (backup first), gate against
the live config, then sync live → `tests/fixtures/deployed-bridge.toml`,
re-pin `tests/unit.rs` counts from the *parsed* shape, `cargo test`,
commit.

**Branch choice recorded:** single branch `pax/theodolite-next10-20261128`,
one commit per set.

## Status ledger

| # | Set | Status | Gate evidence | Commit |
|---|-----|--------|---------------|--------|
| 4 | Slint re-pin 1.14.1 → 1.19.1 | **PASS — complete** | Cured protocol, torogao-mobile wt: baseline 1 (new sev-3 hint @ app.slint:92), planted 3 sev-1 parse errors at planted lines, clean control 1, restored 1; pin readback expected==actual==`slint-lsp 1.19.1`, 0 violations; raw-LSP differential old 0 vs new 1 on app.slint | f7f101f |
| 1 | Nix deepened (nixd + statix + deadnix) | **PASS — complete** (one leg HELD-UNTESTED, see notes) | Gate A live config: statix baseline 0 → planted W12 @ URI line → restored 0; deadnix baseline 0 → planted 2 (unused pattern + binding) → restored 0; nixd local definition → binding line, pin readback exact; nil ownership intact (syntax witness 1 / clean 0). Gate B: raw-LSP nixd definition on services.openssh.enable → sshd.nix:235 == nix-eval ground truth, hover full; through-bridge optionInfo > 120 s cap at 100 s + 170 s warm-ups while raw answers in ~60 s — HELD-UNTESTED (bridge↔nixd interaction). Nil comparison through bridge: 0 locations. Drift repair: nil binary /usr/bin/nil gone → ~/.cargo/bin/nil (route was dead at spawn) | 827c508 |
| C | Re-probe sweep (GDShader first) — companion, alongside set 1 | **COMPLETE — 5 of 5** | GDShader: fix VERIFIED in fresh-open shape (clean 0; planted 1; pin exact) + limitation (no mid-session revalidation). Ren'Py PASS. RON: diagnostics HOLLOW for syntax errors (pin exact). serve-d PASS (definition correct; first-sync evidence once exceeded the 300 s ready deadline — cold-start caveat). rust-analyzer PASS (definition correct, pin exact; closing status showed 2 protocol violations, observed not root-caused). | — |
| 2 | Lua luacheck checker | **PASS — complete, with a premise correction** | Live-config gate: clean 0 → planted hazard exactly W113+W211 → vim-global control 0 (rc applied) → restored 0. **Correction to the plan's gate premise:** LuaLS does NOT read the hazard clean — it flags the call site as undefined-global (+ unused-local note) in default config, and Diver's lua_ls.lua keeps undefined-global at Error severity. The checker's distinct value is the exact signature pair under the estate .luacheckrc (the fingerprint the AGENTS.md hazard rule names) + rc governance. Plan text left as adopted; this entry is the Rule-13 correction. | a659f47 |
| 3 | Python typed (basedpyright + ruff) | **PASS — complete** | basedpyright: clean 0 → planted 4 (type-assignment, undefined name, unused import, knock-on) → restored 0, pin exact; jedi on same file 0. ruff-check: clean 0 → F401+F821 → syntax 2 ERRORs → restored 0. **Promotion decision (named, not taken):** basedpyright stays diagnostics_owner=false; promotion to owner is an Owner-visible decision after a soak comparing jedi vs basedpyright on real estate Python (phlow tree) — the gate contrast (4 vs 0) is the opening evidence. **RULED + LANDED 2026-11-28 08:47 PT** (Owner: "Promote basedpyright to owner") — commit 01692af, see the post-programme section below. | 10ae3bf |
| 5 | Build-lint checkers (cmakelint + checkmake) + shader-ls ownership fix (companion rides here) | **PASS — complete** (cmakelint-check later promoted to diagnostics owner — Owner ruling 2026-11-28 08:48 PT, commit fb9fbef, see the set 5 promotion section below) | cmakelint-check (pin readback `cmakelint-check 1.0.0` / `cmakelint 1.4.3`): clean 0 → planted mixed-case command 1 (`Do not mix upper and lower case commands [readability/mixedcase]`) → CMakeLists.txt claim 1 → restored 0; out-of-scope sacrificial 0. checkmake-check: clean 0 → planted 2 (minphony: targets "all" and "clean" must be declared PHONY) → restored 0. Companion shader-ls ownership-comment fix: verified already-satisfied in the deployed config (the stanza comment already records the hlsl claim moved to slangd 2026-11-24 and shader-ls keeping the ShaderLab surface) — no edit needed. Row reconciled 2026-11-29 (see Reconciliation note). | 5ffa80c |
| 6 | GitHub Actions actionlint checker | **PASS — complete** | clean 0 → planted undefined-function 1 ERROR → restored 0; out-of-scope control (same content, wrong dir) 0 both times — path scope proven in both directions. | 2de21eb |
| 7 | HTML validator checker (vnu vs Tidy bake-off) | **PASS — complete** | vnu wins the bake-off. vnu-check (pin readback `vnu-check 1.0.0` / vnu `26.11.28`): clean 0 → planted 8 (incl. sev-1 duplicate-ID and stray `</p>` end-tag errors) → restored 0; fresh-file trigger control 0. Row reconciled 2026-11-29 (see Reconciliation note). | b685881 |
| 8 | CUDA clangd CUDA-mode route | **PASS — complete** | Second clangd stanza in CUDA mode (`clangd-cuda` server): clean 0 → planted 1 sev-1 (`Use of undeclared identifier 'bogus_value'`) → restored 0; fresh-file trigger control 0. Gate phases carried the bridge's `possibly_incomplete = server_not_quiescent` flag (counts as published; the same standing flag appears in set 10's gate). Row reconciled 2026-11-29 (see Reconciliation note). | 47406fd |
| 9 | Svelte language server | **PASS — complete** | npm-installed 0.18.6 into the theodolite share dir + probe wrapper: clean 0 → planted undefined markup name 2 → restored 0, pin exact, 0 violations. | 02b5dde |
| 10 | XML lemminx | **PASS — complete** | Shipped stanza: baseline 1 (lemminx's standing no-grammar hint, severity 4) → planted malformed 2 (hint + severity-1 error) → restored 1; pin exact. Association through the bridge via gate-local config: schema-invalid publishes the schema error, schema-valid publishes 0. | 6aa1f83 |
| 11 | RON syntax checker (ron-check) — post-programme commission 2026-11-28 08:40 PT | **PASS — complete** | Live-config gate through the bridge: clean 0 → planted unclosed delimiter 1 sev-1 (`ron ExpectedComma` @1:24), bad literal 1 (`ExpectedFloat` @1:5), trailing garbage 1 (`TrailingCharacters` @1:7) → restored 0; extension-scope control (identical bad bytes under a .txt name) 0 both directions; ron-lsp owner unregressed (clean 0; planted still 0 — the hollow standing is unchanged on the owner route, the checker supplies the signal). Pin readback expected==actual==`ron-check 1.0.0` / `ron 0.12.3`. Probe: ron-check-probe 1.0.0 on the ron crate =0.12.3 (source `tools/ron-check-probe` in-repo, lock committed; binary installed to `~/.local/share/theodolite/ron-check/`), wrapper bin/ron-check in the lemminx shape. Full `cargo test` green (10 suites) at the set commit; live config byte-identical to the repo fixture after sync. Deployed shape: **43 servers / 11 checkers**. | 3d70057 |

## Notes

- Checker implementation route (bridge law): the bridge implements
  exactly one checker parser profile, `glslang-validator-1`. New
  checkers follow the batch-5 ShaderLab precedent — a wrapper in
  `bin/` (repo) installed to `~/.local/share/theodolite/bin/` that
  translates the tool's output into the glslang info-log grammar.
  No bridge Rust changes are needed for checker sets.
- Primo discipline: CPU only, no nvidia-smi probes.

## Programme outcome (2026-11-28)

All ten adopted sets landed and gated on branch
`pax/theodolite-next10-20261128` (commits f7f101f, 827c508,
a659f47, 10ae3bf, 5ffa80c, 2de21eb, b685881, 47406fd, 02b5dde,
6aa1f83), plus both companion items (re-probe sweep complete;
shader-ls comment fix verified already-satisfied). Deployed
shape: **43 servers / 10 checkers** (programme start: 38 / 2).
Full `cargo test` green at every set commit (10 suites).
Nothing pushed — pushes return to the Owner per his call.

Open items carried forward (named, not silently dropped):
- nixd options capability through the bridge: HELD-UNTESTED
  (bridge 120 s cap vs nixd optionInfo; raw proof stands).
- basedpyright ownership promotion: named decision, Owner's.
  **RULED + LANDED 2026-11-28 08:47 PT** — basedpyright is now
  Python diagnostics owner (jedi demoted, features kept); commit
  01692af (local, not pushed) — see the post-programme section
  below.
- cmakelint-check ownership promotion (neocmakelsp flag flip):
  named decision, Owner's. **RULED + LANDED 2026-11-28 08:48 PT**
  — cmakelint-check is now cmake/txt diagnostics owner
  (neocmakelsp demoted, symbols/hover kept); commit fb9fbef
  (local, not pushed) — see the post-programme section below.
- RON diagnostics hollow for syntax errors: no checker in the
  adopted 10; candidate for a future set. **CLOSED 2026-11-28 by
  set 11** (Owner commission 08:40 PT): ron-check checker on the
  ron crate parser, commit 3d70057 (local, not pushed) — see the
  ledger row above. The owner route (ron-lsp) remains hollow;
  the syntax signal is served by ron-check under cross-check
  authority. Named follow-up, not built: typed deserialization
  checking (parse against a target type) as an opt-in second
  mode, if a future need names it.
- rust-analyzer session showed 2 protocol violations in the
  sweep (semantics correct); not root-caused.
- serve-d first-sync evidence can exceed the bridge ready
  deadline on cold start (300 s observed once).

## Push — 2026-11-28 08:34 PT (Owner authorization: "Push the next-10 branch")

- Route: plain SSH `git push` from primo mirror `~/.GH/Qompass/theodolite`.
- Old state: branch absent on origin. New remote head: `6aa1f837e0e5a252fce43905ddfb968fc532455e` (branch `pax/theodolite-next10-20261128`, created).
- Tree verification: remote tip tree `f65ffd526b173e2d4e63a298368dd0f324037bd3` == local tip tree, confirmed by independent `ls-remote` + `fetch` read-back (FETCH_HEAD tree).
- Main unmoved: remote `refs/heads/main` = `a6e93543346bf4b819ed718361cfdaaecf96e5a6` before == after. Branch push only; no merge, no force.

## Set 11 — RON syntax checker (2026-11-28, post-programme)

Owner commission 2026-11-28 08:40 PT ("Commission the ron-check
set"), closing the carried-forward gap above. One local commit
**3d70057** on `pax/theodolite-next10-20261128` (on top of the
pushed tip 6aa1f83); **NOT pushed** — the push returns to the
Owner per his call, as with the programme sets. Gate evidence in
the ledger row; gate driver + stanza copy kept on primo at
`~/.local/share/pax/theodolite-set11/` (gate.py, stanza.toml).
Typed deserialization checking was scoped out of the set and is
recorded as a named follow-up in the closure note above.

## Set 3 promotion — basedpyright ownership (2026-11-28, post-programme)

Owner ruling 2026-11-28 08:47 PT ("Promote basedpyright to
owner"), executing the named decision recorded at set 3's landing.
One local commit **01692af** on `pax/theodolite-next10-20261128`
(on top of set 11's 3d70057); **NOT pushed**. Fixture-only change:
basedpyright `diagnostics_owner` false → true,
jedi-language-server true → false, stanza comments updated
(jedi's stanza otherwise untouched — it keeps its language
features).

Gate (live bridge session against the deployed config; baseline
captured pre-flip in the driver's --observe mode, then asserted
post-flip; driver + workspace kept on primo at
`~/.local/share/pax/theodolite-py-promotion/gate.py`,
`/tmp/pyprom-ws`): planted file carrying the set-3 four defect
classes (unused import, type-assignment `Literal[42]` →
`Literal['fast']`, knock-on assignment → `int`, undefined name)
publishes exactly **4** via basedpyright — pre-flip the result
carried a `diagnostics_owner` redirection field, post-flip it
carries none (it is the owner). Jedi on the same file publishes
**0** and its set now carries the redirection (no longer owner).
Ownership exclusivity verified by count: owner set 4 + jedi 0 =
4, no duplicates within the owner set. Attribution witness:
ruff-check (cross-check) still publishes its own 2 (F401 + F821)
on the planted file, and its extension-scoped
`diagnostics_owner` field flips jedi-language-server →
**basedpyright**. Clean file via basedpyright: 0. Jedi feature
spot-check: definition on a call site resolves to the def line
(defs.py line 1) — unregressed.

Full `cargo test` green at the commit (10 suites, 144 tests);
live config byte-identical to `tests/fixtures/deployed-bridge.toml`
after sync (`cmp` clean). Deployed shape unchanged: **43 servers
/ 11 checkers** (no unit.rs re-pin needed — the shape test pins
counts and checker ids only). One bridge quirk recorded for
honesty: the server-route redirection field names the *first*
other owner in config order (it read `bacon-ls` both before and
after the flip), so ownership attribution was proven on the
owner's own field absence + the checker's extension-scoped
lookup, not on that field's value.

## Set 5 promotion — cmakelint-check ownership (2026-11-28, post-programme)

Owner ruling 2026-11-28 08:48 PT ("Promote cmakelint-check to
owner"), executing the named follow-up recorded at set 5's
landing. One local commit **fb9fbef** on
`pax/theodolite-next10-20261128` (on top of the set 3 promotion,
01692af); **NOT pushed**. Fixture-only change, shape mirroring
the set 3 promotion in the same act: cmakelint-check
`authority` cross-check → owner, neocmakelsp
`diagnostics_owner` true → false, the checker's stanza comment
rewritten to record the promotion (neocmakelsp's stanza
otherwise untouched — it keeps its symbols/hover surface).

Gate (live bridge session against the deployed config; baseline
captured pre-flip in the driver's --observe mode, then asserted
post-flip; driver + workspace kept on primo at
`~/.local/share/pax/theodolite-cmake-promotion/gate.py`,
`/tmp/cmake-prom-ws`): planted file carrying set 5's witness
defect (mixed-case `SET(FOO bar)`) publishes exactly **1** via
cmakelint-check (`Do not mix upper and lower case commands
[readability/mixedcase]` @3:1) — pre-flip the result carried
authority `cross-check` and `diagnostics_owner` neocmakelsp,
post-flip authority `owner` and `diagnostics_owner`
**cmakelint-check** (the checker envelope is extension-scoped
and self-naming, checker design §3.5). The txt claim publishes
the same 1 on `CMakeLists.txt`. neocmakelsp on the same planted
file publishes **0** (its standing FAIL diagnostics control,
COVERAGE.md CMake row). Ownership exclusivity verified by
count: checker set 1 + server set 0 = 1, no duplicates within
the owner set, union across routes equals the checker count —
no double-publish. Clean file via cmakelint-check: 0; restored
file: 0. Pin readback exact after runs
(`tool_version_actual` == `expect_version` ==
`cmakelint-check 1.0.0` / `cmakelint 1.4.3`). neocmakelsp
feature spot-check: document symbols on the witness return 2
(`project: demo`, `set: FOO`) — non-diagnostic surface
unregressed.

Full `cargo test` green at the commit (10 suites, 144 tests);
live config byte-identical to `tests/fixtures/deployed-bridge.toml`
after sync (`cmp` clean). Deployed shape unchanged: **43 servers
/ 11 checkers** (no unit.rs re-pin needed — the shape test pins
counts and checker ids only). The same bridge quirk as the set 3
promotion applies, sharper here: neocmakelsp's own diagnostics
result now carries the SPEC §7.2 redirection field naming
`bacon-ls` — the server-side lookup names the first other owner
*server* in config order and no server owns cmake after this
flip, so CMake ownership attribution rests on the checker
envelope (authority + self-named `diagnostics_owner`), not on
that field's value.

## Increment push — 2026-11-28 09:04 PT (Owner ruling)

The three post-programme commits were pushed to `pax/theodolite-next10-20261128` by plain SSH fast-forward (no force): 6aa1f83 → **fb9fbef** — 3d70057 (set 11 ron-check), 01692af (basedpyright promotion), fb9fbef (cmakelint-check promotion). Tree verified byte-identical by independent read-back: remote tip tree `47777ef769fd327c7c42f55e0108610732a9c159` == local tip tree. Remote main unmoved at a6e9354 before == after.

## Reconciliation — 2026-11-29 (Owner ruling 06:38 PT)

The ledger rows for sets 5, 7, and 8 still read "pending" although
all three sets landed and gated on 2026-11-28 (commits 5ffa80c,
b685881, 47406fd — the Programme outcome section below the ledger
already listed them; only the rows were stale). Rows corrected
2026-11-29 against primary evidence, not memory:

- Set commits verified as ancestors of the branch tip fb9fbef.
- Gate JSONs re-read on primo
  (`~/.local/share/pax/theodolite-next10-20261128/logs/`:
  build-gate.json, vnu-gate.json, cuda-gate.json) — the counts and
  pin readbacks in the corrected rows are the gate files' own.
- Mechanical census at branch tip: `tests/fixtures/deployed-bridge.toml`
  carries **43 `[[server]]` stanzas and 11 `[[checker]]` stanzas**
  (checker ids: glslang-vulkan-crosscheck, shaderlab-hlsl-check,
  statix-check, deadnix-check, luacheck-check, ruff-check,
  cmakelint-check, checkmake-check, actionlint-check, vnu-check,
  ron-check), matching the `tests/unit.rs` shape pin (43 servers,
  the same 11 checker ids; its comment records set 5
  +cmakelint-check/+checkmake-check, set 7 +vnu-check, set 8
  +clangd-cuda). Live `~/.local/share/theodolite/bridge.toml`
  byte-identical to the fixture (`cmp` clean).

With the record reconciled, the branch merges to main and pushes
under the same 2026-11-29 ruling; the merge/push outcome is
recorded in the addendum that follows this note.

## Merge + push — 2026-11-29 (under the 06:38 PT ruling)

- Reconciliation committed on the branch as **26470a7** (docs only:
  this file, newly tracked in the repo at its root).
- Remote main had not moved (a6e9354, an ancestor of the branch),
  so the merge was a clean fast-forward — no rebase, no force:
  main a6e9354 → 26470a7.
- Verification on main: full `cargo test` green (10 suites,
  144 tests, 0 failures). One transient failure on the first run —
  `oversize_output_is_killed_at_the_cap` hit ETXTBSY ("Text file
  busy") spawning its fixture binary mid-build; passed 3/3 in
  isolation and in the clean full re-run. Census re-checked on
  main: 43 servers / 11 checkers.
- Pushed by plain SSH fast-forward (no force): `main` and
  `pax/theodolite-next10-20261128` both a6e9354/fb9fbef → 26470a7.
  Read-back via `ls-remote`: remote main ==
  remote branch == local == `26470a7a44ddf0abf4cbe4e01a2355f52c8b2c9d`.

## Next-ten-20261129 programme (2026-11-29) — diver-interplay commission

**Commission:** Owner ruling 2026-11-29 07:40 PT — wire the ten sets
of ~/workspace/theodolite-next-ten-20261129.md, each following the
interplay of tooling Neovim/diver already uses for that
language/tool; divergences judged improvements are NOT implemented
— they go to ~/workspace/theodolite-next-ten-20261129/
IMPROVEMENT-WALK.md and the conforming form is wired (or the set
held). Branch `pax/theodolite-next-ten-20261129`, one commit per
set, NO push. Phase 1 census: DIVER-INTERPLAY.md (same workspace
dir) — diver live config ~/.config/nvim; verdicts: 6 CONFORMS,
Markdown + Salesforce DIVERGE in part, GDScript DIVERGES outright.

**Landed (8 checkers; deployed shape 43 servers / 19 checkers):**

| Set | Checker | Gate (live bridge, planted control) | Commit |
|-----|---------|-------------------------------------|--------|
| 1 (checker half) | markdownlint-cli2-check 1.0.0 / cli2 0.24.2 | clean 0 -> planted MD012/MD009 3 -> restored 0 | 36cc747 |
| 2 | shellcheck-check 1.0.0 / ShellCheck 0.11.0 | clean 0 -> planted SC2164 1 (warning) -> restored 0 | 6c76b8e |
| 3 | staticcheck-check 1.0.0 / staticcheck 2026.2.2, Go 1.27.4 | clean 0 -> planted SA5009 1 -> restored 0 | 72c2dc6 |
| 4 | biome-check 1.0.0 / Biome 2.6.8 | clean 0 -> planted noVar+noDoubleEquals 2 -> restored 0 | 69fa43b |
| 5 | clang-tidy-check 1.0.0 / LLVM 23.1.5 (= clangd pin) | clean 0 -> planted owning-memory 2 -> no-db control 0 -> restored 0 | c556cea |
| 7 | yamllint-check 1.0.0 / yamllint 1.38.0 | clean 0 -> planted colons 1 -> workflow file: yamllint 0 / actionlint 3 -> restored 0 | b4864bf |
| 8 | ktlint-check 1.0.0 / ktlint 1.8.0 | clean 0 -> planted indent 1 (warning) -> restored 0 | 34751f6 |
| 10 | buf-check 1.0.0 / buf 1.75.0 | clean 0 -> planted FIELD_LOWER_SNAKE_CASE 1 -> restored 0 | 61780f9 |

Full `cargo test` at programme end: 10 suites / 144 tests, all
green. Live config byte-identical to the fixture at every set
commit. Gate driver: ~/.local/share/pax/theodolite-next-ten-20261129/gate.py.

**Held for the walk (IMPROVEMENT-WALK.md):**
- Set 1 server half (marksman): Diver has marksman_ls configured
  but commented out of its enable list (W-1).
- Set 6 (Salesforce Code Analyzer): Diver's only instantiation
  is manual-only and unassigned to any filetype; the bridge admits
  exactly one checker trigger (on-sync), so no conforming form
  exists in bridge v1 (W-2).
- Set 9 (GDScript): name collision — Diver's gdlint is
  graydwarf/godot-gdscript-linter via headless Godot; the proposed
  gdtoolkit gdlint is a different tool (W-3). gdtoolkit 4.5.0 was
  installed into ~/.local/share/theodolite/gdtoolkit-venv during
  evaluation and remains available if W-3 is ruled (a).

**Traps pre-checked before wrapping (all named in the analysis):**
staticcheck/Go pairing probed live (U1000 + SA5009 plants);
clang-tidy scoped to compile_commands.json-listed files only,
version matched to clangd 23.1.5; buf v2 config read by buf
1.75.0, PACKAGE_DIRECTORY_MATCH behaviour observed and left to
project config; markdownlint/yamllint estate rulesets NOT
invented (Diver posture: project config or defaults; W-5);
ktlint lint/reporter mode only (no -F); Biome bump = re-gate,
schema skew 2.5.3/2.5.14/2.6.8 recorded (W-4).

**Tool installs (user-local, no system packages):** ShellCheck
0.11.0 official release tarball and @biomejs/biome 2.6.8 (npm)
under ~/.local/share/theodolite/ (Diver's own install routes
use the same sources); gdtoolkit 4.5.0 in a venv (held set).

**W-1 addendum (2026-11-29) — marksman server: RULED + LANDED.**
Owner ruling 2026-11-29 08:16 PT: adopt marksman in theodolite
(diagnostics off, soak first), over the walk's held state.
Deployed shape now **44 servers / 19 checkers**; commit 0546529.
Stanza: `marksman` via bin/marksman-lsp probe wrapper (Arch
marksman 20260208-4; probe answers from the binary's own
--version, "2026-02-08-dirty"); languages markdown; extensions
md/mdx; diagnostics_owner = **false** — markdownlint-cli2-check
keeps .md diagnostics ownership; marksman serves references /
definition / hover / symbols by name. Settings mirror Diver's
marksman_ls verbatim (see config law below).

Gate (live bridge, ~/.local/share/pax/theodolite-next-ten-20261129/
gate-w1.py; workspace /tmp/nextten-ws-w1, git-initialised):
C1 planted broken link (source.md -> missing-doc.md) surfaced
by marksman diagnostics-by-name, count 1 — TRIPPED; C2
references on the planted heading returned the planted link
location (source.md line 2) — TRIPPED; C3 definition on the
planted link landed on the planted heading (target.md line 4)
— TRIPPED; C4 markdownlint-cli2-check on the same lint-clean
file stayed 0 — ownership unchanged. Full `cargo test`:
10 suites / 144 tests green; fmt clean; clippy clean.

**Investigation (Owner addendum, 2026-11-29 08:18 PT — the
disable may have had a forgotten cause):**
- *History.* marksman stood enabled in Diver from 2025-11-29
  ('marksman', renamed 'marksman_ls' 2025-12-06) through the
  2026-01-18 snapshot; the commented form predates the oldest
  surviving live-config backup (2026-10-06) and the 2026-09-25
  audit-fix state. No commit message, CHANGELOG entry, code
  comment, or daily log anywhere records a reason — no
  rendering problem, no noise complaint, no overlap finding.
  All three Markdown LSPs (marksman, markdownoxide, rumdl)
  sit commented together: a no-Markdown-LSP editor posture,
  not a marksman defect record. The only estate text weighing
  marksman is the 2026-11-27 programme deferral (PLAN.md
  SS3): its link/reference diagnostics "don't serve the
  bridge's code-validation purpose" and the deferral trigger
  — *measured* record-link rot — was unmet. A priority call,
  since revisited by the Owner with the feature-graph
  benefit as the grounds.
- *Overlap (measured, driver measure_marksman.py).* Same 202
  files of the prima-canonical-base-20261124 record tree
  (copied .md-only with a .marksman.toml root marker — see
  root law): marksman **1** diagnostic total (stage5-hairgeom
  README: "Ambiguous link to document 'CREDITS.md'", code 1,
  severity 2 — a true finding; a link-graph class no Diver
  linter checks); markdownlint-cli2 with the estate ruleset
  **4,917** findings on the same files (MD060 4,038, MD013
  646, MD032 65, ...), all style class, **0** in the flagged
  file. Overlap: zero by kind and by position. The unique
  channel's noise on record prose is 1 in 202 files — record
  links are in fact nearly clean, agreeing with the 2026-11-27
  "rot unmet" note. Diver's other Markdown linters (rumdl,
  alex, cspell, panache, write_good) check style/prose, none
  validates cross-file link targets.
- *Index pre-check.* Diver tree (3,031 .md, .git root):
  workspace/symbol answer stable in 2.51 s, peak RSS 152.5 MB,
  CPU 3.49 s. Not pathological; whole-corpus roots claimable.
- *Root law (measured).* Without .git / .marksman.toml / .hg
  / .svn at the root, marksman builds no workspace graph at
  all (probe fixture: 0 symbols, 0 diagnostics; with the
  marker: full behaviour). The prima tree as it sits on disk
  carries no marker — a session rooted there gets a
  standalone-document server until a marker exists.
- *Config law (measured).* This build never sends
  workspace/configuration requests and shows no observable
  reaction to didChangeConfiguration; it pushes diagnostics
  without advertising a diagnosticProvider. Diver's settings
  (diagnostics level 'information', ignored
  frontmatter-missing, core include/exclude) therefore never
  reach it — severities are marksman's own per-kind defaults
  (wiki-link break = Error, file-link break / ambiguity =
  Warning in probes). Operative config = root .marksman.toml
  + defaults. The stanza still declares Diver's settings
  verbatim: the bridge errors if a server requests
  configuration with none declared, and a future build may
  ask. This is the concrete reason diagnostics-off at the
  bridge (diagnostics_owner = false) is the right mitigation
  and a settings-level mitigation would not have been.
- *Rendering.* Marksman advertises codeLens and
  semanticTokens providers — editor display surfaces — but
  the bridge exposes no code-lens or semantic-token tool, so
  neither touches anything in theodolite. In Diver its
  diagnostics would have rendered (diver shows signs from
  WARN up; marksman's Warning-class findings qualify) — an
  editor-side consideration for the separate Diver
  enablement question, not for this wiring.

**Soak criteria (promotion is a later ruling):** sampled
references/definition answers on a real corpus web agree with
grep ground truth; no marksman-attributable session failures;
then decide diagnostics ownership (the basedpyright pattern)
and Diver-side enablement separately. Gate drivers and
measurement scripts: ~/.local/share/pax/theodolite-next-ten-20261129/
(gate-w1.py, measure_marksman.py).
