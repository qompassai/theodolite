# Capability doc — theodolite

- **Server:** theodolite 0.4.0 (`ai.qompass/theodolite`)
- **Implementation:** rmcp
- **Protocol era:** 2026-07-28
- **Transport:** stdio
- **Surface of record:**
  - The installed server at `/opt/theodolite/bin/theodolite` (specs at `/opt/theodolite/specs/`)
  - This repo's source at main tip `878cb86` (the 0.4.0 MCP Apps merge)
- **Evidence rule:** every claim below traces to a live probe of the installed server (2026-12-11) or to source in this tree — file named where it matters.
- **Probe discipline:** the live probe was list/discover only — `server/discover`, `tools/list`, `prompts/list`, `resources/list`, `resources/templates/list`. No pinned session was opened and no checker was run.
- **Scope:** this doc is descriptive and prescriptive only; it changes no code.

---

## Format spec — the fixed section set for every fleet capability doc

- Every fleet MCP server carries one capability doc in its repo's docs, following this exact section set, in this order:
  - **0. Header**
    - Server name, version, registry name, implementation, protocol era, transport
    - The surface of record (installed binary / card / specs) and the date of the probe the doc rests on
    - Example:
    ```markdown
    # Capability doc — theodolite

    - **Server:** theodolite 0.4.0 (`ai.qompass/theodolite`)
    - **Implementation:** rmcp
    - **Protocol era:** 2026-07-28
    - **Transport:** stdio
    - **Surface of record:** the installed server at `/opt/theodolite/bin/theodolite` (probe date 2026-12-11)
    ```
  - **1. Instructions**
    - The server's `instructions` string, drafted to the surveyed pattern (see the fleet instructions survey)
    - First line ≤ 250 chars carrying the key rule (some clients show only the first 250 chars of a deferred server's first line)
    - Call rules paired with skip rules
    - Failure behaviour stated
    - Total ≤ 2,048 chars (the known client truncation ceiling)
    - The doc prints the string verbatim and its two counts
    - Example (excerpt — the string as entered, first and last lines shown):
    ```json
    "instructions": "Use theodolite for language-server answers about a configured workspace — diagnostics, hover, definitions, references, symbols — from its pinned sessions; never invent LSP results, and never read a possibly_incomplete result as a proven empty.\n…\nFailures are typed errors returned as isError text (an {\"error\": {code, message, ...}} object) — ServerNotReady, UnsupportedMethod, ResultTooLarge, WorkspaceEscape, GateDenied, and the Checker* family among them. Read the code by name, fix the arguments or report it; never fabricate a result."
    ```
  - **2. Capability declarations**
    - Field by field, alphabetical (completions, experimental, extensions, logging, prompts, resources, tools)
    - Current declaration (from a live discover/probe or the code)
    - Recommended declaration
    - The behaviour that backs it — or why it stays undeclared
    - No recommended declaration without the behaviour that backs it
    - Example (one field, entered as theodolite enters it):
    ```json
    "resources": {}
    ```
    - Example (the field's doc entry):
    ```markdown
    - **Current:** declared `{}`
    - **Recommended:** keep `{}`
    - **Why:** `list_resources` returns exactly one resource and `read_resource` renders it from live pinned-session state; no `subscribe` (no update notifications exist) and no `listChanged` (the list is static per build).
    ```
  - **3. Per-tool annotations**
    - A table over *every* tool from a live `tools/list`
    - The four hints (readOnly, destructive, idempotent, openWorld)
    - Current value (or "unset → spec default") and recommended value
    - Each justified by what the tool does in code
    - The meaning of each hint, with its spec citation
    - Example (one tool's row, and the profile it comes from):
    ```markdown
    | diagnostics | T | F | T | F | Push diagnostics for the workspace or one file, sorted and byte-bounded, with per-diagnostic channel provenance. |
    ```
    ```json
    "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    ```
  - **4. Completions candidates**
    - Which prompt arguments / resource-template variables should complete, and from which server-held set
    - If no surface exists where completions apply, the doc says so plainly, with the evidence
    - Example (the exchange a candidate would serve):
    ```json
    → { "method": "completion/complete",
        "params": {
          "ref": { "type": "ref/resource", "name": "session-board" },
          "argument": { "name": "server", "value": "rust" } } }

    ← { "result": { "completion": {
          "values": ["rust-analyzer"],
          "total": 1, "hasMore": false } } }
    ```
    - Example (the no-surface verdict, as theodolite's doc states it):
    ```markdown
    - **Verdict: none.** Live probes return `-32601` for `prompts/list` and `resources/templates/list`, and the single resource is a fixed URI with no template variables — there is no argument surface a `completion/complete` handler could serve. (Theodolite's `completion` *tool* is LSP text completion, a different surface entirely — see §4.)
    ```
  - **5. Structured-output candidates**
    - Which tools should declare `outputSchema` and return `structuredContent` (schema shape sketched for the top candidates)
    - Which stay text, and why
    - Example (one candidate's declaration):
    ```json
    "outputSchema": { "type": "object", "properties": { "server": { "type": "string" }, "count": { "type": "integer" }, "diagnostics": { "type": "array" } }, "required": ["server", "count", "diagnostics"] }
    ```
  - **6. Gaps summary**
    - The delta between current and recommended, ordered by value
    - The implementation backlog this doc creates
    - Example (one gap entry):
    ```markdown
    - **1. No `instructions`.**
      - The highest-leverage gap: every client session currently meets theodolite as a bare tool list, and its non-obvious rules (possibly_incomplete, the mutation gate, preview-vs-apply) are exactly what the field exists to carry.
      - Fix: set the §1 string in `get_info`. One string, no surface change.
    ```

---

## 1. Instructions

- **Current state: none.**
  - A live `server/discover` against the installed server returns `supportedVersions`, `capabilities`, and `serverInfo` — no `instructions`.
  - In source, `get_info` (`src/server.rs`, `impl ServerHandler for TheodoliteServer`) builds the result with protocol version, capabilities, and server info only; no instructions are set anywhere in the tree.
- **Counts:** 1,832 chars total; first line 243 chars.
- **Cite:** [MCP schema — `instructions` on the discover/initialize result](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter:**

```json
"instructions": "Use theodolite for language-server answers about a configured workspace — diagnostics, hover, definitions, references, symbols — from its pinned sessions; never invent LSP results, and never read a possibly_incomplete result as a proven empty.\nTheodolite is the unified LSP bridge: it owns pinned language-server sessions for editor-free callers and never touches an editor. Every tool takes an explicit workspace (absolute path) and a configured server id; file paths must stay inside the workspace, and positions are 0-based line and UTF-16 character.\nCall session_status first for a (workspace, server) pair you have not used; use diagnostics for errors and warnings, and the position tools (hover, definition, declaration, type_definition, implementation, references), document_symbols, workspace_symbols, completion, code_actions, and formatting for their named questions.\nIf the question is not about code in a configured workspace, do not call theodolite at all. There is no generic LSP-method tool and no edit_file; do not ask for one.\ncode_actions, formatting, and rename_preview return edits as data and apply nothing. code_action_apply and rename_apply exist only when the mutation gate admits your client (posture gated, client name allowlisted); if they are absent from tools/list, you are preview-only.\nEvery apply is re-decided by the gate at apply time: handles are single-use, and any drift in a target document refuses the write. A GateDenied result is the gate working — read its reason and stop; never route around it.\nFailures are typed errors returned as isError text (an {\"error\": {code, message, ...}} object) — ServerNotReady, UnsupportedMethod, ResultTooLarge, WorkspaceEscape, GateDenied, and the Checker* family among them. Read the code by name, fix the arguments or report it; never fabricate a result."
```

- **Drafting notes** — each forced by the live surface or the source:
  - The brief-level expectation of a `checker_run` tool does not survive contact with the surface: there is no such tool. `checker_run` is a *result field* inside a checker-routed `diagnostics` result (`src/tools.rs`), recording the one-shot checker run behind that answer; checkers also serve `session_status`. The string above never names it as a tool.
  - The gate discipline in the last two paragraphs is `src/gate.rs` verbatim in substance: `decide()` is a pure function checked in blast-radius order (posture, identity, handle, version), registration is not a standing permission, and every apply re-decides.
  - `possibly_incomplete: "server_not_quiescent"` is the bridge's own marker (tool descriptions in `src/tools.rs`): a read-class result served before the pinned server has ever reported quiescence may predate workspace load. It belongs on line one because misreading it as a proven empty is the surface's most consequential caller error.

## 2. Capability declarations

- **Source:** the live `server/discover` result (installed server, 2026-12-11, probed with the primo toolchains config, mutation posture `off`).
- **Current declarations, as returned:**

```json
"capabilities": {
  "extensions": { "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } },
  "resources": {},
  "tools": {}
}
```

- **Net:**
  - The declared set is already honest.
  - The only capability-class gap is not in this object at all — it is the missing `instructions` (§1), which the era carries on the discover result, not inside `capabilities`.

### completions

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - No surface exists for completions to attach to: live `prompts/list` and `resources/templates/list` both answer `-32601` (see §4).
  - Theodolite's `completion` *tool* is LSP text completion at a document position — it is not the MCP `completion/complete` utility, and declaring the capability for it would be a false promise.
  - Declaring it would promise a handler with nothing to complete.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (only if a surface existed — theodolite enters nothing):

```json
"completions": {}
```

### experimental

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server offers no experimental, non-standard capability.
  - Everything it does is in the era's core surface or the one declared extension.
- **Cite:** [MCP schema — `experimental` capability map](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter** (theodolite enters nothing):

```json
"experimental": {}
```

### extensions

- **Current:** `io.modelcontextprotocol/ui` with `mimeTypes: ["text/html;profile=mcp-app"]`
- **Recommended:** keep, unchanged
- **Why:**
  - Backed in code: `src/app.rs` serves the session + diagnostics board as the `ui://theodolite/session-board` resource, rendered at read time from live pinned-session state.
  - The `diagnostics` tool definition carries the `_meta.ui.resourceUri` link — verified live in `tools/list`.
  - Verified live: the resource is in `resources/list` with the declared MIME type.
- **Cite:** [MCP — Extensions overview](https://modelcontextprotocol.io/extensions/overview)
- **What you enter:**

```json
"extensions": { "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } }
```

### logging

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server emits no `notifications/message`; its diagnostics about its own operation go to stderr and to typed tool errors.
  - Logging is also deprecated in the 2026-07-28 era.
  - Nothing to declare.
- **Cite:** [MCP — Logging](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/logging)
- **What you enter** (theodolite enters nothing):

```json
"logging": {}
```

### prompts

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server defines no prompts; live `prompts/list` answers `-32601` ("method not supported by theodolite: prompts/list") rather than an empty list — see gap 4 in §6.
  - Its guidance to callers belongs in `instructions` (§1), not in prompt templates it does not have.
- **Cite:** [MCP — Prompts](https://modelcontextprotocol.io/specification/2026-07-28/server/prompts)
- **What you enter** (theodolite enters nothing):

```json
"prompts": { "listChanged": false }
```

### resources

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: `list_resources` returns exactly one resource (the Apps board, `ui://theodolite/session-board`) and `read_resource` renders it from live pinned-session state (`src/server.rs`); any other URI is a typed refusal.
  - No `subscribe` — no resource-update notifications exist.
  - No `listChanged` — the list is one static entry per build; both flags correctly absent.
- **Cite:** [MCP — Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)
- **What you enter:**

```json
"resources": {}
```

### tools

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: 15 tools served from compiled-in definitions (`tool_definitions()` in `src/tools.rs`), plus the 2 gated mutation tools when `gate::mutation_registered` admits the calling client — the per-client list is computed at `tools/list` time from the request's recorded client identity (`src/server.rs`).
  - No `listChanged` — the tool list cannot change within a build for a given client identity, so the flag's absence is accurate; the gate variation is across clients, not a mid-session change.
- **Cite:** [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter:**

```json
"tools": {}
```

## 3. Per-tool annotations

- **Source:** live `tools/list` against the installed server — **15 tools** under the probed config (mutation posture `off`), and **none carries any annotations at all**.
  - The gated pair (`code_action_apply`, `rename_apply`) is absent from that list by gate design; its rows below are from source (`src/tools.rs` tool definitions), bringing the full surface to **17 tools**.
  - In source, `tool_definitions()` in `src/server.rs` builds each rmcp `Tool` from name, description, and `inputSchema` only — annotations are never set anywhere in the tree.
- **Defaults:** because everything is unset, the spec defaults apply to all 17 tools today: readOnly **F**, destructive **T**, idempotent **F**, openWorld **T** — a profile that describes every pure read on this surface as a destructive open-world write.
- **Cite:** [MCP — Tools (annotations)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter — the read profile** (recommended for the 14 standing reads):

```json
"annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What you enter — the session-restart profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false }
```

- **What you enter — the gated-apply profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false }
```

- **What each hint means** (spec wording, [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)):
  - **`readOnlyHint`** — if true, the tool does not modify its environment.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`destructiveHint`** — if true, the tool may perform destructive updates to its environment; if false, the tool performs only additive updates.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`idempotentHint`** — if true, calling the tool repeatedly with the same arguments will have no additional effect on its environment.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`openWorldHint`** — if true, the tool may interact with an "open world" of external entities; if false, the tool's domain of interaction is closed.
    - The schema's own example: the world of a web search tool is open, whereas that of a memory tool is not.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **Standing caveat (the schema's own note):** all annotation properties are *hints* — they are not guaranteed to faithfully describe tool behaviour, and clients should never make tool-use decisions based on annotations received from untrusted servers.
    - Cite: [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

### Reads (standing, 14)

- **Verdict:** every one is currently unset, so the spec defaults invert reality for all fourteen; the recommended profile is readOnly T / destructive F / idempotent T / openWorld F for each.
- **Why the profile is exact:** each tool asks a pinned language server (or a configured one-shot checker) a question and shapes the answer; none writes a workspace file, and a repeat with the same arguments against the same document state returns the same answer.
- **Two honest nuances, neither of which changes the profile:**
  - A first read against a (workspace, server) pair lazily starts that pinned session — process state, not environment data; the file surface is untouched.
  - A checker-routed `diagnostics` call executes the configured checker command on the document's bytes (bridge-owned temp paths only) — execution in service of a read, with no workspace write.

| Tool | readOnly | destructive | idempotent | openWorld | Justification (from the tool definitions) |
|---|---|---|---|---|---|
| session_status | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Session transcript by peeking (`manager.peek`): pinned binary, actual version, workspace, readiness, open documents; an unstarted session reports `phase: "not_started"` and starts nothing. |
| diagnostics | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Push diagnostics merged with pull where advertised, sorted and byte-bounded, per-diagnostic channel provenance; a checker id routes to the one-shot checker instead. Carries the `_meta.ui` board link (not an annotation concern). |
| hover | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Hover contents at a position (0-based line, UTF-16 character). |
| definition | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Definitions of the symbol at a position, as a sorted location list. |
| declaration | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Declaration as a sorted location list; typed `UnsupportedMethod` when the server does not advertise declaration support. |
| type_definition | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Type definition as a sorted location list; typed `UnsupportedMethod` when unadvertised. |
| implementation | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Implementations as a sorted location list; typed `UnsupportedMethod` when unadvertised. |
| references | unset → **T** | unset → **F** | unset → **T** | unset → **F** | References as a sorted location list; `include_declaration` defaults true. |
| document_symbols | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Flattened document outline sorted by range, under the 1 MiB symbol budget; overflow is a typed `ResultTooLarge` with the true count, never a truncation. |
| workspace_symbols | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Workspace-wide symbol search in the server's own results, same 1 MiB budget discipline; typed `UnsupportedMethod` when unadvertised. |
| code_actions | unset → **T** | unset → **F** | unset → **T** | unset → **F** | LIST only: title, kind, and whether each action carries an edit or a command; the payloads are never returned and never executed. (Listing mints the opaque handles the gated apply later consumes — session-internal state, not an environment change.) |
| completion | unset → **T** | unset → **F** | unset → **T** | unset → **F** | LSP completion items at a position, in the server's own order; returns the text an acceptance *would* insert and inserts nothing. Not the MCP completion utility — see §4. |
| formatting | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Whole-document formatting edits returned as data (range plus replacement text); nothing is applied — applying is the mutation class's business. |
| rename_preview | unset → **T** | unset → **F** | unset → **T** | unset → **F** | Computes a rename's full edit set and renders it as data (`applied` is always false); the preview path holds no applier reference by construction and is not governed by the mutation gate. |

### Session control (standing, 1)

| Tool | readOnly | destructive | idempotent | openWorld | Justification |
|---|---|---|---|---|---|
| session_restart | unset → **F** | unset → **T** | unset → **F** | unset → **F** | The only respawn path: tears down the (workspace, server) session and starts a fresh one (`src/tools.rs`). It writes no files, but it destroys live session state (open documents, accumulated diagnostics, minted handles) — a destructive update to the bridge's environment, so readOnly F and destructive T. Not idempotent: each call tears down and respawns again, a further effect. |

### Gated mutation pair (source-only, 2 — absent from the live list under posture `off`)

- **Registration:** the pair joins `tools/list` only when `gate::mutation_registered` admits the client — config posture `gated` AND the client's declared name on the config `mutation_allowlist` (`src/gate.rs`). For every other client the tools are absent, not merely refused, so their argument shapes cannot even be learned.
- **Apply-time discipline:** registration is not a standing permission. Every apply re-runs `decide()` with the full input set, in blast-radius order — posture, identity, handle state, version state — and the first failure is the answer, rendered as a typed `GateDenied` and recorded in the session transcript.

| Tool | readOnly | destructive | idempotent | openWorld | Justification |
|---|---|---|---|---|---|
| code_action_apply | unset → **F** | unset → **T** | unset → **F** | unset → **F** | Applies ONE action previously listed by `code_actions`, named by its opaque handle only (a caller-supplied edit is refused); writes are boundary-checked and atomic per file, and every target must still hash to its listing-time bytes. Overwrites file content — destructive. Not idempotent: handles are single-use, so a repeat is a `GateDenied`, not a no-op. |
| rename_apply | unset → **F** | unset → **T** | unset → **F** | unset → **F** | Recomputes a rename exactly as `rename_preview` does and applies it through the same gated applier; any drift refuses the whole rename with nothing written. Overwrites file content — destructive. Not idempotent: a repeat recomputes against the renamed tree and does not converge silently. |

- **openWorld F is correct for all 17:** theodolite interacts only with its configured language servers, checkers, and the named workspace — a closed, config-pinned domain, never an open set of external entities.
- **Structural note:** annotations cannot be expressed today at all — `tool_definitions()` in `src/server.rs` copies only name, description, and `inputSchema` out of the definitions in `src/tools.rs`, so the fix needs both the per-tool values in `src/tools.rs` and a pass-through in `src/server.rs`. That is gap 2 in §6.

## 4. Completions candidates

- **Verdict: none — plainly, with the evidence.**
- **Why:**
  - Completions attach to prompt arguments and resource-template variables.
  - Live probes of the installed server answer `prompts/list` and `resources/templates/list` with `-32601` ("method not supported by theodolite: …") — not even empty lists.
  - The single resource is a fixed URI (`ui://theodolite/session-board`) with no template variables.
  - There is no argument surface a `completion/complete` handler could serve, so the `completions` capability stays undeclared (§2).
- **The name collision worth recording:**
  - Theodolite *does* have a `completion` tool — but it is LSP `textDocument/completion` at a document position, served by the pinned language server.
  - It has nothing to do with the MCP `completion/complete` utility, and no capability declaration should be made for it.
- **The near-misses worth recording:**
  - `hover`, `definition`, and the other position tools take `server` and `path` arguments chosen from server-held sets (the configured server ids; the workspace's files), and `workspace_symbols` takes a query — all of which *look* like completion candidates.
  - But completions do not apply to tool arguments — only to prompt arguments and resource-template variables. The task-level statement of this finding: hover/definition arguments are tool args, not completion surfaces.
  - If theodolite ever grows prompts (e.g. a "diagnose" prompt taking a server argument), that argument becomes the first real candidate, completing from the config's server and checker ids.
  - Until then: nothing to build.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (the exchange shape, for when a surface exists — theodolite serves none today):

```json
→ { "method": "completion/complete",
    "params": {
      "ref": { "type": "ref/resource", "name": "session-board" },
      "argument": { "name": "server", "value": "rust" } } }

← { "result": { "completion": {
      "values": ["rust-analyzer"],
      "total": 1, "hasMore": false } } }
```

## 5. Structured-output candidates

- **The finding is the mirror of the usual fleet gap:**
  - **No tool returns `structuredContent`, and none declares an `outputSchema`.**
  - Every payload is already a stable structured value in code — handlers in `src/tools.rs` return `serde_json::Value` — but `call_tool` in `src/server.rs` renders it as canonical text only (object keys sorted recursively, so identical results are byte-identical), a shaping its module header states outright: "same canonical text payloads (sorted keys, no `structuredContent`)".
  - Failures are `isError` text carrying `{"error": {code, message, …}}` from the typed `BridgeError` taxonomy (`src/errors.rs`).
- **Recommendation:** return `structuredContent` alongside the canonical text and declare `outputSchema` — the payload discipline exists; only the wire shape and the declaration are missing. The canonical text should stay: it is the bridge's byte-exact contract (SPEC §4.5 in the source's own terms).
- **Cite:** [MCP — Tools (`outputSchema` / `structuredContent`)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

- **Candidate 1 — diagnostics** (the flagship read; envelope and per-item shape from `src/tools.rs` and `diagnostic_json` in `src/shaping.rs`)
  - Fields observed in the checker-routed envelope: `server`, `diagnostics_source`, `channels`, `count`, `diagnostics`, `authority`, `diagnostics_owner`, `checker_run`; the LSP-routed envelope shares the leading fields and adds `possibly_incomplete` when the marker applies — pin the exact union at implementation time.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "server": { "type": "string" }, "diagnostics_source": { "type": "string" }, "channels": { "type": "array", "items": { "type": "string" } }, "count": { "type": "integer" }, "possibly_incomplete": { "type": "string" }, "diagnostics": { "type": "array", "items": { "type": "object", "properties": { "uri": { "type": "string" }, "range": { "type": "object" }, "severity": {}, "source": { "type": "string" }, "code": { "type": "string" }, "message": { "type": "string" }, "channel": { "type": "string" } } } } }, "required": ["server", "count", "diagnostics"] }
```

- **Candidate 2 — session_status / session_restart** (the transcript is the session's identity card)
  - Shape per `tool_session_status` / `tool_session_restart` in `src/tools.rs`: the transcript carries the pinned binary, actual version, workspace, readiness phase, open documents, and — on a live session — `pid`, `alive`, `client_identity`, and `mutation_registered`; an unstarted session returns the short `{server, workspace, phase: "not_started", bridge_version, config_hash}` form.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "server": { "type": "string" }, "workspace": { "type": "string" }, "phase": { "type": "string" }, "bridge_version": { "type": "string" }, "config_hash": { "type": "string" }, "pid": { "type": "integer" }, "alive": { "type": "boolean" }, "mutation_registered": { "type": "boolean" } }, "required": ["server", "phase"] }
```

- **Candidate 3 — the location-list family** (definition, declaration, type_definition, implementation, references)
  - One shared shape serves all five: a sorted location list shaped by `location_json` in `src/shaping.rs`.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "locations": { "type": "array", "items": { "type": "object", "properties": { "uri": { "type": "string" }, "range": { "type": "object" } } } } } }
```

- **Candidate 4 — rename_preview / rename_apply** (the receipt is the safety evidence)
  - Per-file sorted edit lists with old text and totals (`shape_workspace_edit` in `src/edits.rs`), plus the `applied` flag that distinguishes the pair: always false for the preview, true for a successful apply.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "applied": { "type": "boolean" }, "total_edits": { "type": "integer" }, "files": { "type": "array", "items": { "type": "object" } } }, "required": ["applied"] }
```

- **Candidate 5 — document_symbols / workspace_symbols**
  - Flattened symbol lists under the stated `budget_bytes` (1 MiB) — the budget field belongs in the schema so clients can reason about the `ResultTooLarge` boundary.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "budget_bytes": { "type": "integer" }, "symbols": { "type": "array", "items": { "type": "object", "properties": { "name": { "type": "string" }, "kind": {}, "container": { "type": "string" }, "range": { "type": "object" } } } } } }
```

- **The remaining reads** (hover, code_actions, completion, formatting, code_action_apply):
  - Follow the same pattern at lower urgency — declare once each shape is pinned from its handler's return value.
- **What stays text: error results, deliberately.**
  - A refusal is a typed code with a sentence (`GateDenied`, `ServerNotReady`, `WorkspaceEscape`, the `Checker*` family).
  - The `isError` flag plus the `{"error": {code, …}}` text envelope already carry the machine-readable part; forcing a second schema onto errors would spend the fleet's schema budget where no client needs it.

## 6. Gaps summary — the backlog this doc creates, ordered by value

- **1. No `instructions`.**
  - The highest-leverage gap: every client session currently meets theodolite as a bare tool list, and the non-obvious rules are exactly what the field exists to carry — `possibly_incomplete` is not a proven empty, preview tools apply nothing, the gated pair's absence means preview-only, and a `GateDenied` is the gate working, not an error to route around.
  - Fix: set the §1 string in `get_info` (`src/server.rs`). One string, no surface change.
- **2. No annotations on any of the 17 tools.**
  - Every tool is unset, so the spec defaults (readOnly F / destructive T / idempotent F / openWorld T) present fourteen pure reads, a session restart, and — when the gate registers them — two genuine file-writing applies as one indistinguishable destructive open-world class.
  - The failure direction here is over-caution, not danger: no client can auto-approve the reads, and no client can tell `session_restart` or an apply apart from a `hover`.
  - Fix: the three profiles in §3 — values in `src/tools.rs` definitions plus a pass-through in `src/server.rs`'s `tool_definitions()`, which today copies only name, description, and `inputSchema`.
- **3. `structuredContent` returned by 0 of 17 tools and `outputSchema` declared on 0, while every handler already returns a stable structured `Value`.**
  - The payload discipline exists; the wire shape and the declaration don't — `src/server.rs` renders canonical text only, by stated design.
  - Fix: emit `structuredContent` alongside the canonical text (the text contract stays) and declare `outputSchema`, diagnostics and session_status first (§5).
- **4. `prompts/list` and `resources/templates/list` answer `-32601` instead of empty lists.**
  - The capabilities are honestly undeclared, but a client that probes the lists anyway meets a method-not-supported error where the era's convention is an empty list — the same defect class recorded on other fleet servers.
  - Fix: answer both with empty lists. No capability declaration changes.
- **5. The agent card's invocation points at a config file that does not exist on primo.**
  - `/opt/theodolite/specs/agent-card.json` wires the server as `--config ~/.local/share/theodolite/bridge.toml`; that path is absent on the machine of record, so a client configured from the card alone cannot start the bridge. The live probe for this doc used the primo toolchains config (`~/.work/toolchains/theodolite/bridge.toml`, posture `off`) instead.
  - Fix: regenerate the card against the canonical config home, or land the config at the card's path — an Owner-side placement act, named here, not taken.
- **Everything else probed needs no work:**
  - The capability declarations, including the Apps extension (verified live in both `tools/list` and `resources/list`)
  - The gate itself — registration plus apply-time re-decision is the fleet's model mutation discipline, and this doc recommends no change to it
  - The absence of completions and prompts
  - The canonical-text result contract, which §5 keeps alongside the proposed `structuredContent`
