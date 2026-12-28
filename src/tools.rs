//! MCP tool definitions and result shaping (SPEC §2 `bridge-tools`,
//! §6). The surface is the v1 set (`session_status`, `diagnostics`,
//! `hover`, `definition`, `references`, `document_symbols`,
//! `session_restart`) plus the P3 read-class completion (pull
//! diagnostics merged into `diagnostics`; the definition family
//! `declaration` / `type_definition` / `implementation`;
//! `workspace_symbols`; `code_actions` as a listing only) plus the
//! wave-3 authoring reads (`completion`, `formatting` — named
//! tools for the two LSP requests several landed stanzas
//! advertise but no tool could reach: Air's formatting is its
//! only feature, and sqls / Cypher / nginx completion was
//! measured at the gate and then unreachable through the bridge)
//! plus the P5 staged mutation class:
//!
//! - `rename_preview` — preview-class: it computes a rename's full
//!   edit set and renders it as data, and applies NOTHING. SPEC §6
//!   classifies the preview as the read-side rename tool ("this is
//!   the only rename tool in v1" meant the *unapplied* one), so it
//!   is registered by default and the mutation gate below does NOT
//!   govern it. The distinction is enforced by construction: the
//!   preview path holds no applier reference.
//! - `code_action_apply` / `rename_apply` — the mutation class
//!   proper: registered only under the decide()-class gate
//!   (`crate::gate`), absent from `tools/list` otherwise.
//!
//! There is no generic any-LSP-method tool (SPEC §8) and no
//! `edit_file`, ever.

use std::sync::Arc;

use crate::config::{CheckerAuthority, CheckerEntry, Config, Readiness, sha256_hex};
use crate::edits::{FileEdits, render_file_list, shape_workspace_edit, total_edits};
use crate::errors::{BridgeError, BridgeResult, io_error};
use crate::session::{Session, SessionManager, resolve_within, validate_workspace};
use crate::shaping::{
    Diagnostic, Location, MAX_RESULT_BYTES, MAX_SYMBOL_RESULT_BYTES, Position, Range,
    diagnostic_json, diagnostic_to_lsp, enforce_budget, location_json, merge_diagnostics,
    parse_range, path_to_uri, range_json, relativize_uri, sort_diagnostics, sort_locations,
    uri_to_path,
};

/// Tool names registered unconditionally (read class plus the
/// preview-class `rename_preview`), in registration order. The
/// mutation-class names are separate: they join this list only
/// when the gate registers them for the connected client (P5
/// item 2, `registered_tool_names`).
pub const TOOL_NAMES: [&str; 19] = [
    "session_status",
    "diagnostics",
    "hover",
    "definition",
    "declaration",
    "type_definition",
    "implementation",
    "references",
    "document_symbols",
    "workspace_symbols",
    "code_actions",
    "completion",
    "formatting",
    "rename_preview",
    "format_document",
    "dap_run",
    "scip_index",
    "scip_query",
    "session_restart",
];

/// The mutation-class tool names, in registration order. They are
/// registered only when the gate offers them to the connected
/// client (`crate::gate::mutation_registered`); everywhere else
/// they are absent, and a call to one is `UnsupportedMethod`
/// exactly like a call to a tool that does not exist.
pub const MUTATION_TOOL_NAMES: [&str; 2] = ["code_action_apply", "rename_apply"];

/// The full registration list for one connection: the standing
/// names plus, when the gate registers them, the mutation class.
pub fn registered_tool_names(config: &Config, client_identity: Option<&str>) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = TOOL_NAMES.to_vec();
    if crate::gate::mutation_registered(config, client_identity) {
        names.extend(MUTATION_TOOL_NAMES);
    }
    names
}

/// JSON schemas for `tools/list`. Every tool names its workspace
/// explicitly and (except `session_status` on unstarted sessions)
/// syncs the file it names before asking the server anything. The
/// mutation-class schemas are appended only when the gate
/// registers them for this client (P5 item 2).
pub fn tool_definitions(config: &Config, client_identity: Option<&str>) -> serde_json::Value {
    let workspace = serde_json::json!({
        "type": "string", "description": "Absolute path of the workspace root."
    });
    let server = serde_json::json!({
        "type": "string", "description": "Configured server id (config routing key)."
    });
    let path = serde_json::json!({
        "type": "string",
        "description": "File path, absolute or workspace-relative; must stay inside the workspace."
    });
    let position_props = |with_include: bool| {
        let mut props = serde_json::json!({
            "workspace": workspace, "server": server, "path": path,
            "line": {"type": "integer", "minimum": 0},
            "character": {"type": "integer", "minimum": 0}
        });
        if with_include {
            props["include_declaration"] = serde_json::json!({
                "type": "boolean", "default": true,
                "description": "Include the declaration in reference results."
            });
        }
        props
    };
    let tool = |name: &str, description: &str, properties: serde_json::Value, required: &[&str]| {
        serde_json::json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false
            }
        })
    };
    let mut tools = vec![
        tool(
            "session_status",
            "Session transcript: pinned binary, actual version, workspace, readiness, open documents.",
            serde_json::json!({"workspace": workspace, "server": server}),
            &["workspace", "server"],
        ),
        tool(
            "diagnostics",
            "Push diagnostics for the workspace, or one file when `path` is given. Sorted, byte-bounded. \
             Read-class results served under immediate readiness before the server has ever reported \
             quiescence carry possibly_incomplete: \"server_not_quiescent\" — such a result may predate \
             workspace load and must not be read as a proven empty.",
            serde_json::json!({
                "workspace": workspace, "server": server,
                "path": {"type": "string", "description": "Optional single file to scope to."}
            }),
            &["workspace", "server"],
        ),
        tool(
            "hover",
            "Hover contents at a position (0-based line, UTF-16 character).",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "definition",
            "Definitions of the symbol at a position, as a sorted location list.",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "declaration",
            "Declaration of the symbol at a position, as a sorted location list. \
             Typed UnsupportedMethod when the server does not advertise declaration support.",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "type_definition",
            "Type definition of the symbol at a position, as a sorted location list. \
             Typed UnsupportedMethod when the server does not advertise type-definition support.",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "implementation",
            "Implementations of the symbol at a position, as a sorted location list. \
             Typed UnsupportedMethod when the server does not advertise implementation support.",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "references",
            "References to the symbol at a position, as a sorted location list.",
            position_props(true),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "document_symbols",
            "Flattened document outline: name, kind, container, ranges, sorted by range. \
             A count of 0 served before the server has ever reported quiescence is marked \
             possibly_incomplete: \"server_not_quiescent\", never a bare empty. Symbol \
             results carry a 1 MiB budget, stated as budget_bytes in the result; overflow \
             past it is a typed ResultTooLarge with the true count.",
            serde_json::json!({"workspace": workspace, "server": server, "path": path}),
            &["workspace", "server", "path"],
        ),
        tool(
            "workspace_symbols",
            "Workspace-wide symbol search. Results are the server's own (no client-side \
             name filtering), sorted per the canonical symbol key, bounded by the 1 MiB \
             symbol budget (stated as budget_bytes in the result): overflow is a typed \
             ResultTooLarge carrying the true count. Typed UnsupportedMethod when the \
             server does not advertise workspace-symbol support.",
            serde_json::json!({
                "workspace": workspace, "server": server,
                "query": {"type": "string", "description": "Query string passed to the server verbatim; may be empty."}
            }),
            &["workspace", "server", "query"],
        ),
        tool(
            "code_actions",
            "LIST the code actions a server offers for a range: title, kind, and whether \
             each carries an edit or a command. The edit/command payloads are never \
             returned and never executed — this listing is the read half the gated \
             mutation class will one day consume. Typed UnsupportedMethod when the \
             server does not advertise code-action support; an empty list is a valid, \
             distinct answer.",
            serde_json::json!({
                "workspace": workspace, "server": server, "path": path,
                "line": {"type": "integer", "minimum": 0},
                "character": {"type": "integer", "minimum": 0},
                "end_line": {"type": "integer", "minimum": 0,
                    "description": "Range end line; defaults to `line` (a point range)."},
                "end_character": {"type": "integer", "minimum": 0,
                    "description": "Range end character; defaults to `character`."}
            }),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "completion",
            "Completion items at a position, in the server's own order (ranking is the \
             server's content): label, kind, detail, and the text an acceptance would \
             insert. Typed UnsupportedMethod when the server does not advertise \
             completion support — several landed servers (sqls, Cypher, nginx) expose \
             their surface only here.",
            position_props(false),
            &["workspace", "server", "path", "line", "character"],
        ),
        tool(
            "formatting",
            "The server's whole-document formatting edits for one file, as data: \
             range plus replacement text per edit. Nothing is applied — applying an \
             edit is the mutation class's business, and this tool's result is its \
             input. Typed UnsupportedMethod when the server does not advertise \
             formatting support. For formatter-only servers (Air) this is the \
             server's whole surface.",
            serde_json::json!({
                "workspace": workspace, "server": server, "path": path,
                "tab_size": {"type": "integer", "minimum": 1,
                    "description": "Tab size passed to the server; defaults to 2."},
                "insert_spaces": {"type": "boolean",
                    "description": "Whether formatting inserts spaces; defaults to true."}
            }),
            &["workspace", "server", "path"],
        ),
        tool(
            "rename_preview",
            "Compute a rename's full edit set and render it as data: per-file sorted edit \
             lists with old text, and totals. Applies NOTHING (applied is always false); \
             this preview class is registered by default and is not governed by the \
             mutation gate. When the server advertises prepareRename support its answer \
             is honored: a position it reports as not renameable returns renameable=false \
             instead of an edit set. Typed UnsupportedMethod when the server does not \
             advertise rename support.",
            serde_json::json!({
                "workspace": workspace, "server": server, "path": path,
                "line": {"type": "integer", "minimum": 0},
                "character": {"type": "integer", "minimum": 0},
                "new_name": {"type": "string", "description": "The symbol's new name."}
            }),
            &[
                "workspace",
                "server",
                "path",
                "line",
                "character",
                "new_name",
            ],
        ),
        tool(
            "session_restart",
            "The only respawn path: tears down the (workspace, server) session and starts a fresh one.",
            serde_json::json!({"workspace": workspace, "server": server}),
            &["workspace", "server"],
        ),
        tool(
            "format_document",
            "Format one document with a configured formatter entry (bridge-expansion \
             arm). The formatted text comes back as data with both hashes and a \
             `changed` flag; the bridge never writes the caller's file. Name the \
             formatter by `server`, or omit it to resolve by file extension.",
            serde_json::json!({
                "workspace": workspace,
                "server": {"type": "string", "description": "Configured formatter id; omit to resolve by the file's extension."},
                "path": path
            }),
            &["workspace", "path"],
        ),
        tool(
            "dap_run",
            "One bounded, scripted debug run on a configured DAP adapter \
             (bridge-expansion arm): initialize, launch/attach the given \
             configuration (diver's configuration shape), set the given \
             breakpoints, complete configuration, and report the first stop — \
             reason, top frame, and the top frame's first-scope variables — as \
             data. Not an interactive session: no stepping.",
            serde_json::json!({
                "workspace": workspace,
                "server": server,
                "configuration": {"type": "object", "description": "The launch/attach configuration object; its `request` field must be \"launch\" or \"attach\"."},
                "breakpoints": {"type": "array", "description": "Optional: [{path, lines}] with 1-based lines, set before configuration completes.", "items": {"type": "object", "properties": {"path": path, "lines": {"type": "array", "items": {"type": "integer", "minimum": 1}}}, "required": ["path", "lines"], "additionalProperties": false}}
            }),
            &["workspace", "server", "configuration"],
        ),
        tool(
            "scip_index",
            "Run a configured SCIP indexer at the project root discovered from \
             `path` (or the workspace) and report the produced index's counts \
             (bridge-expansion arm). The parsed index is held by the bridge \
             process for `scip_query`.",
            serde_json::json!({"workspace": workspace, "server": server, "path": path}),
            &["workspace", "server"],
        ),
        tool(
            "scip_query",
            "Look up symbols containing the given substring in the index this \
             bridge process produced with `scip_index`, returning each matching \
             symbol's definition sites (bridge-expansion arm).",
            serde_json::json!({
                "workspace": workspace,
                "server": server,
                "path": path,
                "symbol": {"type": "string", "description": "Substring matched against full SCIP symbol strings."}
            }),
            &["workspace", "server", "symbol"],
        ),
    ];
    if crate::gate::mutation_registered(config, client_identity) {
        tools.push(tool(
            "code_action_apply",
            "Apply ONE code action previously listed by `code_actions` in this session, \
             named by its opaque handle only (a caller-supplied edit is refused). \
             Gate-decided at apply time: the handle must be valid and single-use, and \
             every target document must still hash to its listing-time bytes. Writes \
             are boundary-checked and atomic per file. Registered only under the \
             mutation gate for allowlisted clients.",
            serde_json::json!({
                "workspace": workspace, "server": server,
                "handle": {"type": "string", "description": "Opaque handle minted by a code_actions listing in this session."}
            }),
            &["workspace", "server", "handle"],
        ));
        tools.push(tool(
            "rename_apply",
            "Recompute a rename (exactly as `rename_preview` computes it) and APPLY it \
             through the same gated applier: every target is re-validated against its \
             compute-time state, boundary-checked, and written atomically per file; \
             any drift refuses the whole rename with nothing written. The result \
             carries applied=true, unlike the preview's applied=false. Registered \
             only under the mutation gate for allowlisted clients.",
            serde_json::json!({
                "workspace": workspace, "server": server, "path": path,
                "line": {"type": "integer", "minimum": 0},
                "character": {"type": "integer", "minimum": 0},
                "new_name": {"type": "string", "description": "The symbol's new name."}
            }),
            &[
                "workspace",
                "server",
                "path",
                "line",
                "character",
                "new_name",
            ],
        ));
    }
    serde_json::Value::Array(tools)
}

/// Dispatch one `tools/call`. The return value is the canonical
/// result JSON; all failures are typed `BridgeError`s.
pub fn call_tool(
    manager: &SessionManager,
    name: &str,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    // Checker ids serve `diagnostics` and `session_status` only
    // (checker design §3.5): every other tool refuses them with a
    // typed error, before any session machinery is touched.
    if !matches!(name, "diagnostics" | "session_status")
        && let Some(id) = arguments.get("server").and_then(|v| v.as_str())
        && manager.config().checker_by_id(id).is_some()
    {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "checker {id:?} serves diagnostics only; tool {name:?} is not available \
                 for checker entries"
            ),
        });
    }
    // Bridge-expansion arm ids serve only their own tools (plus
    // `session_status`), on the checker preamble's pattern.
    if name != "session_status"
        && let Some(id) = arguments.get("server").and_then(|v| v.as_str())
    {
        let config = manager.config();
        if config.formatter_by_id(id).is_some() && name != "format_document" {
            return Err(BridgeError::UnsupportedMethod {
                detail: format!(
                    "formatter {id:?} serves format_document only; tool {name:?} is \
                     not available for formatter entries"
                ),
            });
        }
        if config.dap_by_id(id).is_some() && name != "dap_run" {
            return Err(BridgeError::UnsupportedMethod {
                detail: format!(
                    "dap adapter {id:?} serves dap_run only; tool {name:?} is not \
                     available for dap entries"
                ),
            });
        }
        if config.scip_by_id(id).is_some() && !matches!(name, "scip_index" | "scip_query") {
            return Err(BridgeError::UnsupportedMethod {
                detail: format!(
                    "scip indexer {id:?} serves scip_index and scip_query only; tool \
                     {name:?} is not available for scip entries"
                ),
            });
        }
    }
    match name {
        "session_status" => tool_session_status(manager, arguments),
        "diagnostics" => tool_diagnostics(manager, arguments),
        "hover" => tool_hover(manager, arguments),
        "definition" => tool_definition(manager, arguments),
        "declaration" => definition_family_tool(manager, arguments, FamilyMember::Declaration),
        "type_definition" => {
            definition_family_tool(manager, arguments, FamilyMember::TypeDefinition)
        }
        "implementation" => {
            definition_family_tool(manager, arguments, FamilyMember::Implementation)
        }
        "references" => tool_references(manager, arguments),
        "document_symbols" => tool_document_symbols(manager, arguments),
        "workspace_symbols" => tool_workspace_symbols(manager, arguments),
        "code_actions" => tool_code_actions(manager, arguments),
        "completion" => tool_completion(manager, arguments),
        "formatting" => tool_formatting(manager, arguments),
        "rename_preview" => tool_rename_preview(manager, arguments),
        "code_action_apply" => {
            // The mutation class exists for a client only when the
            // gate registered it (tools/list and dispatch read the
            // same decision, so they can never disagree).
            if !crate::gate::mutation_registered(
                manager.config(),
                manager.client_identity().as_deref(),
            ) {
                return Err(BridgeError::UnsupportedMethod {
                    detail: "tool \"code_action_apply\" is not registered for this client \
                             (mutation gate)"
                        .to_string(),
                });
            }
            tool_code_action_apply(manager, arguments)
        }
        "rename_apply" => {
            if !crate::gate::mutation_registered(
                manager.config(),
                manager.client_identity().as_deref(),
            ) {
                return Err(BridgeError::UnsupportedMethod {
                    detail: "tool \"rename_apply\" is not registered for this client \
                             (mutation gate)"
                        .to_string(),
                });
            }
            tool_rename_apply(manager, arguments)
        }
        "format_document" => tool_format_document(manager, arguments),
        "dap_run" => tool_dap_run(manager, arguments),
        "scip_index" => tool_scip_index(manager, arguments),
        "scip_query" => tool_scip_query(manager, arguments),
        "session_restart" => tool_session_restart(manager, arguments),
        other => Err(BridgeError::UnsupportedMethod {
            detail: format!("no tool named {other:?} is registered"),
        }),
    }
}

fn require_string(arguments: &serde_json::Value, field: &str) -> BridgeResult<String> {
    arguments
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: format!("argument {field:?} must be a string"),
        })
}

fn require_u64(arguments: &serde_json::Value, field: &str) -> BridgeResult<u64> {
    arguments
        .get(field)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: format!("argument {field:?} must be a non-negative integer"),
        })
}

/// Slice 0 distinguishability marker (SPEC §3; plan decision Q6:
/// an additive payload field, never a new error class). Under
/// `immediate` readiness, a result served while the server has
/// never reported quiescence may predate workspace load, so the
/// envelope carries `possibly_incomplete: "server_not_quiescent"`.
/// Failure paths are unchanged, and consumers may ignore the
/// field safely.
fn mark_possibly_incomplete(session: &Session, result: &mut serde_json::Value) {
    if session.entry.readiness == Readiness::Immediate && !session.quiescence_ever_reported() {
        result["possibly_incomplete"] =
            serde_json::Value::String("server_not_quiescent".to_string());
    }
}

fn session_for(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<(Arc<Session>, String)> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let server_id = require_string(arguments, "server")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let session = manager.get_or_start(&workspace, &server_id)?;
    Ok((session, server_id))
}

/// Resolve the position-bearing arguments shared by hover /
/// definition / references: validate, sync the file, and return the
/// session plus the LSP position params.
fn position_params(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<(Arc<Session>, serde_json::Value)> {
    let (session, _) = session_for(manager, arguments)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    session.ensure_ready(manager.config())?;
    let (uri, _version) = session.sync_file(&absolute)?;
    let line = require_u64(arguments, "line")?;
    let character = require_u64(arguments, "character")?;
    Ok((
        session,
        serde_json::json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character}
        }),
    ))
}

/// `rename_apply` (P5 item 4): recompute exactly as the preview
/// computes, then apply — under the same gate and through the
/// same applier as `code_action_apply`. Before computing, the
/// bridge snapshots the hash of every document it tracks for the
/// session (all open documents plus the named file); if any of
/// them changed by the time the edit set exists, the rename is
/// refused whole — a write is never based on a set computed
/// against state that has already moved. The result mirrors the
/// preview's shape and adds `applied: true` plus per-file
/// written counts, so the two tools' results can never be
/// confused.
fn tool_rename_apply(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, _) = session_for(manager, arguments)?;
    session.ensure_ready(manager.config())?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    let mut tracked = session.open_document_uris();
    let primary_uri = crate::shaping::path_to_uri(&absolute);
    if !tracked.contains(&primary_uri) {
        tracked.push(primary_uri);
    }
    let before: Vec<(String, Option<String>)> = tracked
        .iter()
        .map(|uri| (uri.clone(), hash_of_uri(uri)))
        .collect();
    let computation = compute_rename(manager, arguments)?;
    let session = computation.session;
    let files = match computation.outcome {
        RenameOutcome::NotRenameable => {
            return Ok(serde_json::json!({
                "applied": false,
                "renameable": false,
                "reason": "the server reported this position is not renameable \
                           (prepareRename returned null)",
                "new_name": computation.new_name,
                "files": [],
                "total_files": 0,
                "total_edits": 0
            }));
        }
        RenameOutcome::Edits(files) => files,
    };
    let drifted = before
        .iter()
        .any(|(uri, expected)| &hash_of_uri(uri) != expected);
    let decision = crate::gate::decide(
        manager.config().mutation,
        manager.client_identity().as_deref(),
        &manager.config().mutation_allowlist,
        crate::gate::HandleState::NotApplicable,
        if drifted {
            crate::gate::VersionState::Drifted
        } else {
            crate::gate::VersionState::Current
        },
    );
    let (outcome, reason) = match &decision {
        crate::gate::GateDecision::Allow => ("allow", decision.reason()),
        crate::gate::GateDecision::Deny(reason) => ("deny", reason.clone()),
    };
    session.record_gate_decision("rename_apply", outcome, &reason);
    if let crate::gate::GateDecision::Deny(reason) = decision {
        return Err(BridgeError::GateDenied { detail: reason });
    }
    let applied = crate::edits::apply_workspace_edit(&session.workspace_root, &files)?;
    for file in &applied {
        // Same post-apply re-sync contract as code_action_apply.
        if let Ok(path) = crate::shaping::uri_to_path(&file.uri) {
            let _ = session.sync_file(&path);
        }
    }
    let counts: std::collections::HashMap<&str, usize> = applied
        .iter()
        .map(|file| (file.uri.as_str(), file.edits_applied))
        .collect();
    let mut rendered: Vec<serde_json::Value> = Vec::with_capacity(files.len());
    for file in &files {
        rendered.push(serde_json::json!({
            "uri": crate::shaping::relativize_uri(&file.uri, &session.workspace_root)?,
            "edits": file.edits.len(),
            "edits_applied": counts.get(file.uri.as_str()).copied().unwrap_or(0),
        }));
    }
    let total_edits = crate::edits::total_edits(&files);
    let result = serde_json::json!({
        "applied": true,
        "renameable": true,
        "new_name": computation.new_name,
        "files": rendered,
        "total_files": files.len(),
        "total_edits": total_edits
    });
    enforce_budget(&result, total_edits, MAX_RESULT_BYTES)?;
    Ok(result)
}

/// The `session_status` shape for a checker id (checker design
/// §3.5): the run-record family — last run per document, the
/// version transcript, the config hash — and no fabricated LSP
/// phase or capabilities. A checker that has never run reports
/// `not_started` with an empty run list.
fn checker_status_json(
    manager: &SessionManager,
    entry: &CheckerEntry,
    workspace: &std::path::Path,
) -> serde_json::Value {
    let (version, runs) = manager.checkers().status_snapshot(&entry.id, workspace);
    let runs_json: Vec<serde_json::Value> = runs.iter().map(|record| record.to_json()).collect();
    serde_json::json!({
        "server": entry.id,
        "kind": entry.kind.as_str(),
        "workspace": workspace.to_string_lossy(),
        "phase": if runs.is_empty() { "not_started" } else { "ran" },
        "bridge_version": env!("CARGO_PKG_VERSION"),
        "config_hash": manager.config().config_hash,
        "checker": {
            "parser": entry.parser.as_str(),
            "authority": entry.authority.as_str(),
            "binary": entry.binary.to_string_lossy(),
            "expect_version": entry.expect_version,
            "tool_version_actual": version,
        },
        "runs": runs_json,
    })
}

/// The `diagnostics` tool for a checker id (checker design §3):
/// one document per call — a checker run is per-document by
/// construction. The file's current bytes are read under the
/// stanza's input bound, hashed, and handed to the checker
/// manager; the result keeps the standard diagnostics envelope
/// and adds the authority, the real diagnostics owner, and the
/// run record.
fn tool_checker_diagnostics(
    manager: &SessionManager,
    arguments: &serde_json::Value,
    entry: &CheckerEntry,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let raw_path = match arguments.get("path") {
        Some(path_value) => path_value
            .as_str()
            .ok_or_else(|| BridgeError::InvalidArgument {
                detail: "argument \"path\" must be a string".to_string(),
            })?,
        None => {
            return Err(BridgeError::InvalidArgument {
                detail: "checker diagnostics requires a \"path\" argument: a checker \
                         run is per-document"
                    .to_string(),
            });
        }
    };
    let absolute = resolve_within(&workspace, raw_path)?;
    // Refuse oversize input before reading it whole, and again on
    // the bytes actually read (the file may have grown between).
    let metadata =
        std::fs::metadata(&absolute).map_err(|e| io_error("statting the checker target", e))?;
    if metadata.len() > entry.max_input_bytes {
        return Err(BridgeError::CheckerInputTooLarge {
            checker: entry.id.clone(),
            size: metadata.len(),
            limit: entry.max_input_bytes,
        });
    }
    let bytes = std::fs::read(&absolute).map_err(|e| io_error("reading the checker target", e))?;
    if bytes.len() as u64 > entry.max_input_bytes {
        return Err(BridgeError::CheckerInputTooLarge {
            checker: entry.id.clone(),
            size: bytes.len() as u64,
            limit: entry.max_input_bytes,
        });
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err(BridgeError::CheckerInputInvalid {
            checker: entry.id.clone(),
            detail: format!("{} is not valid UTF-8", absolute.display()),
        });
    }
    let (diagnostics, record) = manager
        .checkers()
        .diagnostics(entry, &workspace, &absolute, &bytes)?;
    let mut shaped: Vec<Diagnostic> = Vec::with_capacity(diagnostics.len());
    for mut diagnostic in diagnostics {
        diagnostic.uri = relativize_uri(&diagnostic.uri, &workspace)?;
        shaped.push(diagnostic);
    }
    sort_diagnostics(&mut shaped);
    let items: Vec<serde_json::Value> = shaped.iter().map(diagnostic_json).collect();
    // The diagnostics owner this result relates to (checker
    // design §3.5): an owner checker is its own owner; a
    // cross-check names the LSP server that owns the target's
    // extension, falling back to the checker's own id when no
    // owner server claims it.
    let diagnostics_owner = match entry.authority {
        CheckerAuthority::Owner => entry.id.clone(),
        CheckerAuthority::CrossCheck => {
            let extension = manager.config().server_extension_key(&absolute);
            manager
                .config()
                .servers
                .iter()
                .find(|server| server.diagnostics_owner && server.extensions.contains(&extension))
                .map(|server| server.id.clone())
                .unwrap_or_else(|| entry.id.clone())
        }
    };
    let result = serde_json::json!({
        "server": entry.id,
        "diagnostics_source": entry.id,
        "channels": ["checker"],
        "count": items.len(),
        "diagnostics": items,
        "authority": entry.authority.as_str(),
        "diagnostics_owner": diagnostics_owner,
        "checker_run": record.to_json(),
    });
    enforce_budget(&result, shaped.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

fn tool_session_status(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let server_id = require_string(arguments, "server")?;
    let workspace = validate_workspace(&workspace_raw)?;
    if manager.config().server_by_id(&server_id).is_none() {
        if let Some(entry) = manager.config().checker_by_id(&server_id) {
            return Ok(checker_status_json(manager, entry, &workspace));
        }
        if let Some(entry) = manager.config().formatter_by_id(&server_id) {
            let (version, runs) = manager.formatters().status_snapshot(&entry.id, &workspace);
            return Ok(arm_status_json(
                manager,
                "formatter",
                &entry.id,
                &workspace,
                version,
                runs,
                serde_json::json!({
                    "mode": entry.mode.as_str(),
                    "binary": entry.binary.to_string_lossy(),
                    "expect_version": entry.expect_version,
                }),
            ));
        }
        if let Some(entry) = manager.config().dap_by_id(&server_id) {
            let (version, runs) = manager.daps().status_snapshot(&entry.id, &workspace);
            return Ok(arm_status_json(
                manager,
                "dap",
                &entry.id,
                &workspace,
                version,
                runs,
                serde_json::json!({
                    "transport": entry.transport.as_str(),
                    "binary": entry.binary.to_string_lossy(),
                    "expect_version": entry.expect_version,
                }),
            ));
        }
        if let Some(entry) = manager.config().scip_by_id(&server_id) {
            let (version, runs) = manager.scips().status_snapshot(&entry.id, &workspace);
            return Ok(arm_status_json(
                manager,
                "scip",
                &entry.id,
                &workspace,
                version,
                runs,
                serde_json::json!({
                    "index_file": entry.index_file,
                    "binary": entry.binary.to_string_lossy(),
                    "expect_version": entry.expect_version,
                }),
            ));
        }
        return Err(BridgeError::InvalidArgument {
            detail: format!("no configured server with id {server_id:?}"),
        });
    }
    match manager.peek(&workspace, &server_id) {
        Some(session) => {
            let (pid, alive) = session.pid_and_liveness();
            let mut transcript = session.transcript(manager.config());
            transcript["pid"] = serde_json::Value::Number(pid.into());
            transcript["alive"] = serde_json::Value::Bool(alive);
            transcript["client_identity"] = manager
                .client_identity()
                .map_or(serde_json::Value::Null, serde_json::Value::String);
            transcript["mutation_registered"] =
                serde_json::Value::Bool(crate::gate::mutation_registered(
                    manager.config(),
                    manager.client_identity().as_deref(),
                ));
            Ok(transcript)
        }
        None => Ok(serde_json::json!({
            "server": server_id,
            "workspace": workspace.to_string_lossy(),
            "phase": "not_started",
            "bridge_version": env!("CARGO_PKG_VERSION"),
            "config_hash": manager.config().config_hash,
        })),
    }
}

fn tool_diagnostics(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    // A checker id routes to the checker manager, never to a
    // session (checker design §3.5).
    let server_id = require_string(arguments, "server")?;
    if let Some(entry) = manager.config().checker_by_id(&server_id).cloned() {
        return tool_checker_diagnostics(manager, arguments, &entry);
    }
    let (session, server_id) = session_for(manager, arguments)?;
    session.ensure_ready(manager.config())?;
    let mut scoped_extension: Option<String> = None;
    let only_uri = match arguments.get("path") {
        Some(path_value) => {
            let raw = path_value
                .as_str()
                .ok_or_else(|| BridgeError::InvalidArgument {
                    detail: "argument \"path\" must be a string".to_string(),
                })?;
            let absolute = resolve_within(&session.workspace_root, raw)?;
            scoped_extension = Some(manager.config().server_extension_key(&absolute));
            let (uri, _) = session.sync_file(&absolute)?;
            Some(uri)
        }
        None => None,
    };
    let mut diagnostics = session.diagnostics(manager.config(), only_uri.as_deref())?;
    // P3 item 1: when the server advertises pull diagnostics, merge
    // the pull set with the accumulated push set. The merge is
    // protocol-shaped (advertisement-driven), never server-shaped:
    // servers without `diagnosticProvider` behave exactly as v1.
    // The pull scope is the `path`-scoped document, or — unscoped —
    // every document the push set names plus every document the
    // bridge has open.
    let mut channels: Vec<&str> = vec!["push"];
    if session.supports_pull_diagnostics() {
        let scope_uris: Vec<String> = match &only_uri {
            Some(uri) => vec![uri.clone()],
            None => {
                let mut uris: Vec<String> = diagnostics
                    .iter()
                    .map(|diagnostic| diagnostic.uri.clone())
                    .chain(session.open_document_uris())
                    .collect();
                uris.sort();
                uris.dedup();
                uris
            }
        };
        let mut pulled: Vec<Diagnostic> = Vec::new();
        for uri in &scope_uris {
            // A pull needs the document open. Sync it in when it is a
            // real file inside this workspace; a push URI that names
            // no syncable file keeps its push entries and is simply
            // not pulled (its push set above is unaffected).
            let synced = match uri_to_path(uri) {
                Ok(path) if path.starts_with(&session.workspace_root) => {
                    session.sync_file(&path).is_ok()
                }
                _ => false,
            };
            if !synced {
                continue;
            }
            pulled.extend(session.pull_diagnostics(manager.config(), uri)?);
        }
        diagnostics = merge_diagnostics(diagnostics, pulled);
        channels.push("pull");
        channels.sort_unstable();
    }
    // Relativize URIs into the workspace-relative result form; a URI
    // outside the workspace in a result is a WorkspaceEscape (§9.9).
    let mut shaped: Vec<Diagnostic> = Vec::with_capacity(diagnostics.len());
    for mut diagnostic in diagnostics.drain(..) {
        diagnostic.uri = relativize_uri(&diagnostic.uri, &session.workspace_root)?;
        shaped.push(diagnostic);
    }
    sort_diagnostics(&mut shaped);
    let items: Vec<serde_json::Value> = shaped.iter().map(diagnostic_json).collect();
    // Per SPEC §7.2: when the asked server is not the workspace's
    // diagnostics owner and an owner is configured, say so in
    // metadata instead of silently substituting the owner's set.
    // The owner named is scoped to the extension actually served
    // (wave-3 cure, 2026-12-01): the path's extension key when a
    // path scopes the call, else any of the asked server's own
    // claimed extensions. The previous selection took the first
    // owner in the whole config regardless of extension, so a
    // sqls response named bacon-ls — the Rust owner — as the
    // "owner" of SQL diagnostics. When no server owns the scoped
    // extension the fields are omitted: no label, not a wrong
    // one. (The data itself was never affected; only this label.)
    let mut result = serde_json::json!({
        "server": server_id,
        "diagnostics_source": server_id,
        "channels": channels,
        "count": items.len(),
        "diagnostics": items,
    });
    if !session.entry.diagnostics_owner {
        let owner = match &scoped_extension {
            Some(extension) => manager
                .config()
                .diagnostics_owner_for(extension, &server_id),
            None => session.entry.extensions.iter().find_map(|extension| {
                manager
                    .config()
                    .diagnostics_owner_for(extension, &server_id)
            }),
        };
        if let Some(owner) = owner {
            result["diagnostics_owner"] = serde_json::Value::String(owner.id.clone());
            result["note"] = serde_json::Value::String(format!(
                "diagnostics shown are {}'s own push set; {} owns gate diagnostics for this estate",
                server_id, owner.id
            ));
        }
    }
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, shaped.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

fn tool_hover(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, params) = position_params(manager, arguments)?;
    let config: &Config = manager.config();
    let raw = session.request("textDocument/hover", params, config.request_timeout_ms)?;
    if raw.is_null() {
        let mut result = serde_json::json!({"contents": null, "range": null});
        mark_possibly_incomplete(&session, &mut result);
        return Ok(result);
    }
    // Hover markup is preserved verbatim (SPEC §6); only the range
    // is normalized into the canonical range shape.
    let range = raw.get("range").map(|r| range_json(parse_range(r)));
    let mut result = serde_json::json!({
        "contents": raw.get("contents").cloned().unwrap_or(serde_json::Value::Null),
        "range": range.unwrap_or(serde_json::Value::Null),
    });
    mark_possibly_incomplete(&session, &mut result);
    Ok(result)
}

/// `completion` (wave-3 addition, 2026-12-01): the server's
/// completion items at a position. Several landed stanzas
/// advertise completion as part of their claimed surface (sqls,
/// Cypher, nginx) and no tool could reach it — the claim was
/// measured at each gate by raw LSP and then stranded. Items
/// keep the server's order: ranking is the server's content,
/// not an outline to canonicalize. The result names the text an
/// acceptance would insert (`insertText`, else the item's
/// `textEdit` replacement, else the label itself).
fn tool_completion(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, params) = position_params(manager, arguments)?;
    if !session.capability_advertised("completionProvider") {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise completionProvider; textDocument/completion is \
                 unavailable, not empty",
                session.entry.id
            ),
        });
    }
    let raw = session.request(
        "textDocument/completion",
        params,
        manager.config().request_timeout_ms,
    )?;
    let raw_items: Vec<serde_json::Value> = if let Some(items) = raw.as_array() {
        items.clone()
    } else if let Some(items) = raw.get("items").and_then(serde_json::Value::as_array) {
        items.clone()
    } else {
        Vec::new()
    };
    let items: Vec<serde_json::Value> = raw_items
        .iter()
        .map(|item| {
            let label = item
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let insert_text = item
                .get("insertText")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    item.get("textEdit")
                        .and_then(|edit| edit.get("newText"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| label.clone());
            serde_json::json!({
                "label": label,
                "kind": item.get("kind").cloned().unwrap_or(serde_json::Value::Null),
                "detail": item.get("detail").cloned().unwrap_or(serde_json::Value::Null),
                "insert_text": insert_text,
            })
        })
        .collect();
    let mut result = serde_json::json!({
        "count": items.len(),
        "budget_bytes": MAX_RESULT_BYTES,
        "items": items,
    });
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, raw_items.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

/// `formatting` (wave-3 addition, 2026-12-01): the server's
/// whole-document formatting edits for one file, returned as
/// data and applied by NOTHING — the read half of formatting,
/// exactly as `code_actions` is the read half of the mutation
/// class. This is formatter-only servers' whole surface (Air's
/// stanza claims formatting and nothing else; without this tool
/// the route existed on paper only).
fn tool_formatting(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, _) = session_for(manager, arguments)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    session.ensure_ready(manager.config())?;
    if !session.capability_advertised("documentFormattingProvider") {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise documentFormattingProvider; \
                 textDocument/formatting is unavailable, not empty",
                session.entry.id
            ),
        });
    }
    let (uri, _) = session.sync_file(&absolute)?;
    let tab_size = arguments
        .get("tab_size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(2);
    let insert_spaces = arguments
        .get("insert_spaces")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let raw = session.request(
        "textDocument/formatting",
        serde_json::json!({
            "textDocument": {"uri": uri},
            "options": {"tabSize": tab_size, "insertSpaces": insert_spaces}
        }),
        manager.config().request_timeout_ms,
    )?;
    let raw_edits: Vec<serde_json::Value> = raw.as_array().cloned().unwrap_or_default();
    let edits: Vec<serde_json::Value> = raw_edits
        .iter()
        .map(|edit| {
            serde_json::json!({
                "range": edit
                    .get("range")
                    .map(|r| range_json(parse_range(r)))
                    .unwrap_or(serde_json::Value::Null),
                "new_text": edit
                    .get("newText")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            })
        })
        .collect();
    let relative_uri = relativize_uri(&path_to_uri(&absolute), &session.workspace_root)?;
    let mut result = serde_json::json!({
        "uri": relative_uri,
        "count": edits.len(),
        "budget_bytes": MAX_RESULT_BYTES,
        "edits": edits,
    });
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, raw_edits.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

/// Normalize an LSP location-ish result (`Location | Location[] |
/// LocationLink[] | null`) into sorted bridge locations.
fn shape_locations(session: &Session, raw: &serde_json::Value) -> BridgeResult<Vec<Location>> {
    let mut entries: Vec<&serde_json::Value> = Vec::new();
    match raw {
        serde_json::Value::Null => {}
        serde_json::Value::Array(items) => entries.extend(items.iter()),
        single => entries.push(single),
    }
    let mut locations: Vec<Location> = Vec::with_capacity(entries.len());
    for entry in entries {
        // LocationLink carries targetUri/targetSelectionRange.
        let (uri_raw, range_value) = if let Some(target) = entry.get("targetUri") {
            (
                target.as_str().unwrap_or_default(),
                entry
                    .get("targetSelectionRange")
                    .or_else(|| entry.get("targetRange"))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            )
        } else {
            (
                entry
                    .get("uri")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
                entry
                    .get("range")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            )
        };
        if uri_raw.is_empty() {
            continue;
        }
        let uri = relativize_uri(uri_raw, &session.workspace_root)?;
        locations.push(Location {
            uri,
            range: parse_range(&range_value),
        });
    }
    sort_locations(&mut locations);
    Ok(locations)
}

fn shape_location_result(
    session: &Session,
    raw: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let locations = shape_locations(session, raw)?;
    let items: Vec<serde_json::Value> = locations.iter().map(location_json).collect();
    let mut result = serde_json::json!({"count": items.len(), "locations": items});
    mark_possibly_incomplete(session, &mut result);
    enforce_budget(&result, locations.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

fn tool_definition(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, params) = position_params(manager, arguments)?;
    let raw = session.request(
        "textDocument/definition",
        params,
        manager.config().request_timeout_ms,
    )?;
    shape_location_result(&session, &raw)
}

/// The definition family beyond `definition` itself (SPEC §6:
/// separate tools, not merged). Each member shares `definition`'s
/// shaping exactly and is gated on the server's advertised provider:
/// an unadvertised member is a typed `UnsupportedMethod`, never a
/// silent empty list (an empty list from an advertising server is a
/// real answer and stays one).
#[derive(Debug, Clone, Copy)]
enum FamilyMember {
    Declaration,
    TypeDefinition,
    Implementation,
}

impl FamilyMember {
    fn method(&self) -> &'static str {
        match self {
            FamilyMember::Declaration => "textDocument/declaration",
            FamilyMember::TypeDefinition => "textDocument/typeDefinition",
            FamilyMember::Implementation => "textDocument/implementation",
        }
    }

    fn capability(&self) -> &'static str {
        match self {
            FamilyMember::Declaration => "declarationProvider",
            FamilyMember::TypeDefinition => "typeDefinitionProvider",
            FamilyMember::Implementation => "implementationProvider",
        }
    }
}

fn definition_family_tool(
    manager: &SessionManager,
    arguments: &serde_json::Value,
    member: FamilyMember,
) -> BridgeResult<serde_json::Value> {
    let (session, params) = position_params(manager, arguments)?;
    if !session.capability_advertised(member.capability()) {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise {}; {} is unavailable, not empty",
                session.entry.id,
                member.capability(),
                member.method()
            ),
        });
    }
    let raw = session.request(member.method(), params, manager.config().request_timeout_ms)?;
    shape_location_result(&session, &raw)
}

fn tool_references(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, mut params) = position_params(manager, arguments)?;
    let include_declaration = arguments
        .get("include_declaration")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    params["context"] = serde_json::json!({"includeDeclaration": include_declaration});
    let raw = session.request(
        "textDocument/references",
        params,
        manager.config().request_timeout_ms,
    )?;
    shape_location_result(&session, &raw)
}

/// One flattened document symbol (SPEC §6: name, kind, container,
/// range, selection range).
#[derive(Debug)]
struct FlatSymbol {
    name: String,
    kind: u64,
    container: String,
    range: crate::shaping::Range,
    selection_range: crate::shaping::Range,
}

fn flatten_symbols(value: &serde_json::Value, container: &str, out: &mut Vec<FlatSymbol>) {
    let Some(items) = value.as_array() else {
        return;
    };
    for item in items {
        // Hierarchical DocumentSymbol shape.
        if item.get("name").is_some() && item.get("range").is_some() {
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(FlatSymbol {
                name: name.clone(),
                kind: item
                    .get("kind")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                container: container.to_string(),
                range: parse_range(item.get("range").unwrap_or(&serde_json::Value::Null)),
                selection_range: parse_range(
                    item.get("selectionRange")
                        .unwrap_or(&serde_json::Value::Null),
                ),
            });
            if let Some(children) = item.get("children") {
                flatten_symbols(children, &name, out);
            }
            continue;
        }
        // Flat SymbolInformation shape.
        if let Some(location) = item.get("location") {
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let range = parse_range(location.get("range").unwrap_or(&serde_json::Value::Null));
            out.push(FlatSymbol {
                name,
                kind: item
                    .get("kind")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                container: item
                    .get("containerName")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                range,
                selection_range: range,
            });
        }
    }
}

fn tool_document_symbols(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, _) = session_for(manager, arguments)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    session.ensure_ready(manager.config())?;
    let (uri, _) = session.sync_file(&absolute)?;
    let raw = session.request(
        "textDocument/documentSymbol",
        serde_json::json!({"textDocument": {"uri": uri}}),
        manager.config().request_timeout_ms,
    )?;
    let mut flat: Vec<FlatSymbol> = Vec::new();
    flatten_symbols(&raw, "", &mut flat);
    flat.sort_by(|a, b| {
        a.range
            .cmp(&b.range)
            .then(a.name.cmp(&b.name))
            .then(a.kind.cmp(&b.kind))
    });
    let items: Vec<serde_json::Value> = flat
        .iter()
        .map(|symbol| {
            serde_json::json!({
                "name": symbol.name,
                "kind": symbol.kind,
                "container": symbol.container,
                "range": range_json(symbol.range),
                "selection_range": range_json(symbol.selection_range),
            })
        })
        .collect();
    let relative_uri = relativize_uri(&path_to_uri(&absolute), &session.workspace_root)?;
    let mut result = serde_json::json!({
        "uri": relative_uri,
        "count": items.len(),
        "budget_bytes": MAX_SYMBOL_RESULT_BYTES,
        "symbols": items,
    });
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, flat.len(), MAX_SYMBOL_RESULT_BYTES)?;
    Ok(result)
}

/// One workspace symbol, flattened from either the
/// `SymbolInformation` or the `WorkspaceSymbol` wire shape.
#[derive(Debug)]
struct WorkspaceSymbol {
    name: String,
    kind: u64,
    container: String,
    uri: String,
    range: crate::shaping::Range,
}

fn tool_workspace_symbols(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, _) = session_for(manager, arguments)?;
    let query = require_string(arguments, "query")?;
    session.ensure_ready(manager.config())?;
    if !session.capability_advertised("workspaceSymbolProvider") {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise workspaceSymbolProvider; workspace/symbol is \
                 unavailable, not empty",
                session.entry.id
            ),
        });
    }
    let raw = session.request(
        "workspace/symbol",
        serde_json::json!({"query": query}),
        manager.config().request_timeout_ms,
    )?;
    let mut symbols: Vec<WorkspaceSymbol> = Vec::new();
    if let Some(items) = raw.as_array() {
        for item in items {
            let Some(location) = item.get("location") else {
                continue;
            };
            let uri_raw = location
                .get("uri")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if uri_raw.is_empty() {
                continue;
            }
            symbols.push(WorkspaceSymbol {
                name: item
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                kind: item
                    .get("kind")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                container: item
                    .get("containerName")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                uri: relativize_uri(uri_raw, &session.workspace_root)?,
                range: parse_range(location.get("range").unwrap_or(&serde_json::Value::Null)),
            });
        }
    }
    // SPEC §4.3 symbol key: (uri, range, name, kind).
    symbols.sort_by(|a, b| {
        a.uri
            .cmp(&b.uri)
            .then(a.range.cmp(&b.range))
            .then(a.name.cmp(&b.name))
            .then(a.kind.cmp(&b.kind))
            .then(a.container.cmp(&b.container))
    });
    symbols.dedup_by(|next, kept| {
        next.uri == kept.uri
            && next.range == kept.range
            && next.name == kept.name
            && next.kind == kept.kind
            && next.container == kept.container
    });
    let items: Vec<serde_json::Value> = symbols
        .iter()
        .map(|symbol| {
            serde_json::json!({
                "name": symbol.name,
                "kind": symbol.kind,
                "container": symbol.container,
                "uri": symbol.uri,
                "range": range_json(symbol.range),
            })
        })
        .collect();
    let mut result = serde_json::json!({
        "count": items.len(),
        "budget_bytes": MAX_SYMBOL_RESULT_BYTES,
        "symbols": items,
    });
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, symbols.len(), MAX_SYMBOL_RESULT_BYTES)?;
    Ok(result)
}

/// One listed code action (P3 item 4): the offer's identity and
/// payload *presence* — never the payload. Presence is what P5's
/// gated apply will need to mint handles against; content stays in
/// the server until then.
#[derive(Debug, PartialEq, Eq)]
struct ActionSummary {
    title: String,
    kind: String,
    has_edit: bool,
    has_command: bool,
}

/// A listed action plus its retained edit payload (P5 item 3).
/// The payload is held ONLY so a handle can be minted against it
/// when the mutation gate registers the apply for this client; it
/// is never rendered into a result.
#[derive(Debug)]
struct ListedAction {
    summary: ActionSummary,
    edit: Option<serde_json::Value>,
}

/// The current SHA-256 of one URI's target (`None` where it
/// cannot be read — a missing target at snapshot time that has
/// since appeared is drift, as is any content change).
fn hash_of_uri(uri: &str) -> Option<String> {
    crate::shaping::uri_to_path(uri)
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| crate::config::sha256_hex(&bytes))
}

/// SHA-256 of every target file in a shaped edit set, as of right
/// now. The listing-time snapshot a handle is validated against
/// at apply time.
fn snapshot_file_hashes(files: &[FileEdits]) -> Vec<(String, Option<String>)> {
    files
        .iter()
        .map(|file| (file.uri.clone(), hash_of_uri(&file.uri)))
        .collect()
}

/// Whether every snapshotted target still hashes to its snapshot
/// value. A file missing at snapshot time that has since appeared
/// (or vice versa) is drift, as is any content change.
fn file_hashes_current(file_hashes: &[(String, Option<String>)]) -> bool {
    file_hashes
        .iter()
        .all(|(uri, expected)| &hash_of_uri(uri) == expected)
}

fn tool_code_actions(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let (session, _) = session_for(manager, arguments)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    session.ensure_ready(manager.config())?;
    if !session.capability_advertised("codeActionProvider") {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise codeActionProvider; code actions are \
                 unavailable, not empty",
                session.entry.id
            ),
        });
    }
    let (uri, _) = session.sync_file(&absolute)?;
    let line = require_u64(arguments, "line")?;
    let character = require_u64(arguments, "character")?;
    let end_line = arguments
        .get("end_line")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(line);
    let end_character = arguments
        .get("end_character")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(character);
    let range = Range {
        start: Position { line, character },
        end: Position {
            line: end_line,
            character: end_character,
        },
    };
    if range.end < range.start {
        return Err(BridgeError::InvalidArgument {
            detail: "range end precedes range start".to_string(),
        });
    }
    // The protocol's context: the file's diagnostics overlapping the
    // range, in wire shape. Servers key quickfix offers off these
    // (a type error's fix exists only relative to its diagnostic),
    // so they are part of the request, not an embellishment. This is
    // the bounded-drain context read, not the settling read (P4
    // item 2): the server already holds its own newest diagnostics
    // state, and parking this request behind the strict evidence
    // predicate would stall — and at the deadline, fail — code
    // actions on any server whose evidence arrives late or never.
    let context_diagnostics: Vec<serde_json::Value> = session
        .diagnostics_context(Some(&uri))
        .iter()
        .filter(|diagnostic| ranges_overlap(diagnostic.range, range))
        .map(diagnostic_to_lsp)
        .collect();
    let raw = session.request(
        "textDocument/codeAction",
        serde_json::json!({
            "textDocument": {"uri": uri},
            "range": range_json(range),
            "context": {"diagnostics": context_diagnostics}
        }),
        manager.config().request_timeout_ms,
    )?;
    let mut actions: Vec<ListedAction> = Vec::new();
    if let Some(entries) = raw.as_array() {
        for entry in entries {
            actions.push(summarize_action(entry));
        }
    }
    actions.sort_by(|a, b| {
        a.summary
            .title
            .cmp(&b.summary.title)
            .then(a.summary.kind.cmp(&b.summary.kind))
            .then(a.summary.has_edit.cmp(&b.summary.has_edit))
            .then(a.summary.has_command.cmp(&b.summary.has_command))
    });
    actions.dedup_by(|next, kept| next.summary == kept.summary);
    // Handle minting (P5 item 3) happens only when the mutation
    // gate registers the apply class for THIS client; under any
    // other posture the listing is byte-identical to P3's. An edit
    // that fails shaping mints no handle — the action is listed
    // but not applicable, never silently applicable.
    let handles: Vec<Option<String>> =
        if crate::gate::mutation_registered(manager.config(), manager.client_identity().as_deref())
        {
            actions
                .iter()
                .map(|action| {
                    if !action.summary.has_edit {
                        return None;
                    }
                    let raw_edit = action.edit.as_ref()?;
                    let files = crate::edits::shape_workspace_edit(raw_edit).ok()?;
                    if files.is_empty() {
                        return None;
                    }
                    let file_hashes = snapshot_file_hashes(&files);
                    Some(session.mint_action_handle(files, file_hashes))
                })
                .collect()
        } else {
            vec![None; actions.len()]
        };
    let items: Vec<serde_json::Value> = actions
        .iter()
        .zip(handles.iter())
        .map(|(action, handle)| {
            let mut item = serde_json::json!({
                "title": action.summary.title,
                "kind": action.summary.kind,
                "has_edit": action.summary.has_edit,
                "has_command": action.summary.has_command,
            });
            if let Some(handle) = handle {
                item["handle"] = serde_json::Value::String(handle.clone());
            }
            item
        })
        .collect();
    let mut result = serde_json::json!({"count": items.len(), "actions": items});
    mark_possibly_incomplete(&session, &mut result);
    enforce_budget(&result, actions.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

/// `code_action_apply` (P5 item 3): apply ONE listed action by its
/// opaque handle. The gate decides first — posture, identity,
/// handle state, version state — and every decision is recorded
/// in the session transcript. An allowed apply consumes the
/// handle before writing (a spent handle never retries), writes
/// through the single applier, and re-syncs the touched files.
fn tool_code_action_apply(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    if let Some(object) = arguments.as_object() {
        for key in object.keys() {
            if !matches!(key.as_str(), "workspace" | "server" | "handle") {
                return Err(BridgeError::InvalidArgument {
                    detail: format!(
                        "code_action_apply takes a handle only; argument {key:?} is refused \
                         (caller-supplied edit data is never applied)"
                    ),
                });
            }
        }
    }
    let (session, _) = session_for(manager, arguments)?;
    session.ensure_ready(manager.config())?;
    let handle = require_string(arguments, "handle")?;
    let (handle_state, stored) = match session.action_handle_lookup(&handle) {
        crate::session::ActionHandleLookup::Valid(stored) => {
            (crate::gate::HandleState::Valid, Some(stored))
        }
        crate::session::ActionHandleLookup::Used => (crate::gate::HandleState::Used, None),
        crate::session::ActionHandleLookup::Missing => (crate::gate::HandleState::Missing, None),
    };
    let version_state = match &stored {
        Some(action) if file_hashes_current(&action.file_hashes) => {
            crate::gate::VersionState::Current
        }
        Some(_) => crate::gate::VersionState::Drifted,
        None => crate::gate::VersionState::NotApplicable,
    };
    let decision = crate::gate::decide(
        manager.config().mutation,
        manager.client_identity().as_deref(),
        &manager.config().mutation_allowlist,
        handle_state,
        version_state,
    );
    let (outcome, reason) = match &decision {
        crate::gate::GateDecision::Allow => ("allow", decision.reason()),
        crate::gate::GateDecision::Deny(reason) => ("deny", reason.clone()),
    };
    session.record_gate_decision("code_action_apply", outcome, &reason);
    if let crate::gate::GateDecision::Deny(reason) = decision {
        return Err(BridgeError::GateDenied { detail: reason });
    }
    let stored = stored.expect("an allowed decision implies a valid stored action");
    session.consume_action_handle(&handle);
    let applied = crate::edits::apply_workspace_edit(&session.workspace_root, &stored.edits)?;
    for file in &applied {
        // Re-sync what we just wrote so the server's view matches
        // the disk. A file that vanished between write and sync
        // (an external race) is left for the next call's sync to
        // report; the write itself already succeeded and is what
        // this result attests.
        if let Ok(path) = crate::shaping::uri_to_path(&file.uri) {
            let _ = session.sync_file(&path);
        }
    }
    let total_edits: usize = applied.iter().map(|file| file.edits_applied).sum();
    let mut files: Vec<serde_json::Value> = Vec::with_capacity(applied.len());
    for file in &applied {
        files.push(serde_json::json!({
            "uri": crate::shaping::relativize_uri(&file.uri, &session.workspace_root)?,
            "edits_applied": file.edits_applied,
        }));
    }
    let result = serde_json::json!({
        "applied": true,
        "handle": handle,
        "files": files,
        "total_edits": total_edits,
    });
    enforce_budget(&result, total_edits, MAX_RESULT_BYTES)?;
    Ok(result)
}

/// Whether two ranges overlap; a point range overlaps a diagnostic
/// that touches the point (inclusive on both ends, since a caret
/// sits *between* characters and servers expect the diagnostics at
/// the caret to be in context).
fn ranges_overlap(a: Range, b: Range) -> bool {
    if a.start == a.end || b.start == b.end {
        let (point, span) = if a.start == a.end { (a, b) } else { (b, a) };
        return span.start <= point.start && point.start <= span.end;
    }
    a.start < b.end && b.start < a.end
}

/// Reduce one wire code-action entry (a `CodeAction` or a bare
/// `Command`) to its listing summary. The edit and command values
/// are inspected for presence only and dropped here — this is the
/// single place payloads could leak, and they do not leave it.
fn summarize_action(entry: &serde_json::Value) -> ListedAction {
    let title = entry
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    // A bare Command carries `command` as a string and has no kind
    // or edit of its own: command-carrying entries never mint a
    // handle (applying one would mean executing a server command).
    if entry
        .get("command")
        .is_some_and(serde_json::Value::is_string)
    {
        return ListedAction {
            summary: ActionSummary {
                title,
                kind: String::new(),
                has_edit: false,
                has_command: true,
            },
            edit: None,
        };
    }
    ListedAction {
        summary: ActionSummary {
            title,
            kind: entry
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            has_edit: entry.get("edit").is_some_and(|edit| !edit.is_null()),
            has_command: entry.get("command").is_some_and(|cmd| !cmd.is_null()),
        },
        // Retained (never rendered) solely so the gated apply can
        // mint a handle against it.
        edit: entry.get("edit").filter(|edit| !edit.is_null()).cloned(),
    }
}

/// The outcome of computing a rename against a live session:
/// either the server's prepare step refused the position (a real
/// answer, carried as data), or the shaped edit set.
enum RenameOutcome {
    NotRenameable,
    Edits(Vec<FileEdits>),
}

/// One computed rename, shared verbatim by `rename_preview`
/// (item 1) and `rename_apply` (item 4) so the applied set is
/// always the set the preview path would have rendered.
struct RenameComputation {
    session: Arc<Session>,
    new_name: String,
    outcome: RenameOutcome,
}

/// Compute a rename: sync the document, honor `prepareRename`
/// when the server advertises prepare support, then shape the
/// `textDocument/rename` WorkspaceEdit. Support is read from the
/// captured initialize capabilities (P3 discipline), never probed
/// by trial request. This function performs no writes.
fn compute_rename(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<RenameComputation> {
    let (session, _) = session_for(manager, arguments)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&session.workspace_root, &raw_path)?;
    let new_name = require_string(arguments, "new_name")?;
    if new_name.is_empty() {
        return Err(BridgeError::InvalidArgument {
            detail: "argument \"new_name\" must not be empty".to_string(),
        });
    }
    session.ensure_ready(manager.config())?;
    if !session.capability_advertised("renameProvider") {
        return Err(BridgeError::UnsupportedMethod {
            detail: format!(
                "server {} does not advertise renameProvider; rename is unavailable, \
                 not empty",
                session.entry.id
            ),
        });
    }
    let (uri, _version) = session.sync_file(&absolute)?;
    let line = require_u64(arguments, "line")?;
    let character = require_u64(arguments, "character")?;
    let position = serde_json::json!({
        "textDocument": {"uri": uri},
        "position": {"line": line, "character": character}
    });
    if session.rename_prepare_supported() {
        let prepared = session.request(
            "textDocument/prepareRename",
            position.clone(),
            manager.config().request_timeout_ms,
        )?;
        if prepared.is_null() {
            return Ok(RenameComputation {
                session,
                new_name,
                outcome: RenameOutcome::NotRenameable,
            });
        }
    }
    let mut rename_params = position;
    rename_params["newName"] = serde_json::Value::String(new_name.clone());
    let raw = session.request(
        "textDocument/rename",
        rename_params,
        manager.config().request_timeout_ms,
    )?;
    let files = shape_workspace_edit(&raw)?;
    Ok(RenameComputation {
        session,
        new_name,
        outcome: RenameOutcome::Edits(files),
    })
}

fn tool_rename_preview(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let computation = compute_rename(manager, arguments)?;
    match computation.outcome {
        RenameOutcome::NotRenameable => Ok(serde_json::json!({
            "applied": false,
            "renameable": false,
            "reason": "the server reported this position is not renameable \
                       (prepareRename returned null)",
            "new_name": computation.new_name,
            "files": [],
            "total_files": 0,
            "total_edits": 0,
        })),
        RenameOutcome::Edits(files) => {
            let rendered = render_file_list(&computation.session.workspace_root, &files)?;
            let result = serde_json::json!({
                "applied": false,
                "renameable": true,
                "new_name": computation.new_name,
                "files": rendered,
                "total_files": files.len(),
                "total_edits": total_edits(&files),
            });
            enforce_budget(&result, total_edits(&files), MAX_RESULT_BYTES)?;
            Ok(result)
        }
    }
}

fn tool_session_restart(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let server_id = require_string(arguments, "server")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let session = manager.restart(&workspace, &server_id)?;
    let (pid, alive) = session.pid_and_liveness();
    let mut transcript = session.transcript(manager.config());
    transcript["pid"] = serde_json::Value::Number(pid.into());
    transcript["alive"] = serde_json::Value::Bool(alive);
    transcript["restarted"] = serde_json::Value::Bool(true);
    Ok(transcript)
}

/// The `session_status` shape for a bridge-expansion arm id: the
/// checker shape's transcript discipline — pinned version,
/// config hash, run records, no fabricated LSP phase — with the
/// arm's own detail object under its kind key.
fn arm_status_json(
    manager: &SessionManager,
    kind: &str,
    id: &str,
    workspace: &std::path::Path,
    version: Option<String>,
    runs: Vec<serde_json::Value>,
    detail: serde_json::Value,
) -> serde_json::Value {
    let mut detail = detail;
    detail["tool_version_actual"] =
        version.map_or(serde_json::Value::Null, serde_json::Value::String);
    let mut object = serde_json::Map::new();
    object.insert("server".to_string(), serde_json::json!(id));
    object.insert("kind".to_string(), serde_json::json!(kind));
    object.insert(
        "workspace".to_string(),
        serde_json::json!(workspace.to_string_lossy()),
    );
    object.insert(
        "phase".to_string(),
        serde_json::json!(if runs.is_empty() { "not_started" } else { "ran" }),
    );
    object.insert(
        "bridge_version".to_string(),
        serde_json::json!(env!("CARGO_PKG_VERSION")),
    );
    object.insert(
        "config_hash".to_string(),
        serde_json::json!(manager.config().config_hash),
    );
    object.insert(kind.to_string(), detail);
    object.insert("runs".to_string(), serde_json::Value::Array(runs));
    serde_json::Value::Object(object)
}

/// The `format_document` tool (formatter arm): read the file
/// under the stanza's input bound, run the formatter, and return
/// the formatted text as data. The bridge never writes the
/// caller's file.
fn tool_format_document(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let raw_path = require_string(arguments, "path")?;
    let absolute = resolve_within(&workspace, &raw_path)?;
    let entry = match arguments.get("server").and_then(|v| v.as_str()) {
        Some(id) => manager
            .config()
            .formatter_by_id(id)
            .cloned()
            .ok_or_else(|| BridgeError::InvalidArgument {
                detail: format!("no configured formatter with id {id:?}"),
            })?,
        None => {
            let extension = absolute
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("");
            manager.config().formatter_for_extension(extension)?.clone()
        }
    };
    let metadata =
        std::fs::metadata(&absolute).map_err(|e| io_error("statting the format target", e))?;
    if metadata.len() > entry.max_input_bytes {
        return Err(BridgeError::ArmInputTooLarge {
            arm: "formatter",
            id: entry.id.clone(),
            size: metadata.len(),
            limit: entry.max_input_bytes,
        });
    }
    let bytes =
        std::fs::read(&absolute).map_err(|e| io_error("reading the format target", e))?;
    if bytes.len() as u64 > entry.max_input_bytes {
        return Err(BridgeError::ArmInputTooLarge {
            arm: "formatter",
            id: entry.id.clone(),
            size: bytes.len() as u64,
            limit: entry.max_input_bytes,
        });
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err(BridgeError::InvalidArgument {
            detail: format!("{} is not valid UTF-8", absolute.display()),
        });
    }
    let outcome = manager.formatters().format(&entry, &workspace, &absolute, &bytes)?;
    let output_sha256 = sha256_hex(outcome.text.as_bytes());
    let result = serde_json::json!({
        "server": entry.id,
        "changed": outcome.changed,
        "text": outcome.text,
        "input_sha256": sha256_hex(&bytes),
        "output_sha256": output_sha256,
        "exit_code": outcome.exit_code,
        "tool_version_actual": outcome.version,
        "duration_ms": outcome.duration_ms,
        "mode": entry.mode.as_str(),
    });
    enforce_budget(&result, 1, entry.max_output_bytes as usize + 65_536)?;
    Ok(result)
}

/// The `dap_run` tool (DAP arm): one bounded scripted run. The
/// configuration is the caller's object, in diver's shape; the
/// bridge adds nothing to it and invents nothing in the result.
fn tool_dap_run(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let server_id = require_string(arguments, "server")?;
    let entry = manager
        .config()
        .dap_by_id(&server_id)
        .cloned()
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: format!("no configured dap adapter with id {server_id:?}"),
        })?;
    let configuration = arguments
        .get("configuration")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: "argument \"configuration\" must be an object".to_string(),
        })?;
    let mut breakpoints: Vec<(std::path::PathBuf, Vec<u64>)> = Vec::new();
    if let Some(raw_breakpoints) = arguments.get("breakpoints") {
        let list = raw_breakpoints.as_array().ok_or_else(|| {
            BridgeError::InvalidArgument {
                detail: "argument \"breakpoints\" must be an array".to_string(),
            }
        })?;
        for item in list {
            let path_raw = item.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                BridgeError::InvalidArgument {
                    detail: "each breakpoint entry needs a string \"path\"".to_string(),
                }
            })?;
            let absolute = resolve_within(&workspace, path_raw)?;
            let raw_lines = item
                .get("lines")
                .and_then(|v| v.as_array())
                .ok_or_else(|| BridgeError::InvalidArgument {
                    detail: "each breakpoint entry needs a \"lines\" array".to_string(),
                })?;
            let mut lines = Vec::new();
            for raw_line in raw_lines {
                let line = raw_line.as_u64().ok_or_else(|| {
                    BridgeError::InvalidArgument {
                        detail: "breakpoint lines must be non-negative integers"
                            .to_string(),
                    }
                })?;
                if line == 0 {
                    return Err(BridgeError::InvalidArgument {
                        detail: "breakpoint lines are 1-based; 0 is not a line"
                            .to_string(),
                    });
                }
                lines.push(line);
            }
            breakpoints.push((absolute, lines));
        }
    }
    let outcome = manager
        .daps()
        .run(&entry, &workspace, &configuration, &breakpoints)?;
    let frame = outcome.frame.as_ref().map(|frame| {
        serde_json::json!({
            "id": frame.id,
            "name": frame.name,
            "source": frame.source_path,
            "line": frame.line,
            "column": frame.column,
        })
    });
    let variables: Vec<serde_json::Value> = outcome
        .variables
        .iter()
        .map(|variable| {
            serde_json::json!({
                "name": variable.name,
                "value": variable.value,
                "type": variable.type_name,
            })
        })
        .collect();
    let result = serde_json::json!({
        "server": entry.id,
        "stopped": {
            "reason": outcome.stopped_reason,
            "thread_id": outcome.thread_id,
            "frame": frame,
            "variables": variables,
        },
        "events": outcome.events,
        "tool_version_actual": outcome.version,
        "duration_ms": outcome.duration_ms,
    });
    enforce_budget(&result, outcome.variables.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}

/// The `scip_index` tool (SCIP arm): run the indexer and report
/// the produced index's counts.
fn tool_scip_index(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let server_id = require_string(arguments, "server")?;
    let entry = manager
        .config()
        .scip_by_id(&server_id)
        .cloned()
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: format!("no configured scip indexer with id {server_id:?}"),
        })?;
    let from_path = match arguments.get("path") {
        Some(path_value) => {
            let raw = path_value.as_str().ok_or_else(|| {
                BridgeError::InvalidArgument {
                    detail: "argument \"path\" must be a string".to_string(),
                }
            })?;
            resolve_within(&workspace, raw)?
        }
        None => workspace.clone(),
    };
    let outcome = manager.scips().index(&entry, &workspace, &from_path)?;
    let result = serde_json::json!({
        "server": entry.id,
        "project_root": outcome.project_root.to_string_lossy(),
        "index_file": entry.index_file,
        "documents": outcome.documents,
        "symbols": outcome.symbols,
        "occurrences": outcome.occurrences,
        "tool_version_actual": outcome.version,
        "duration_ms": outcome.duration_ms,
    });
    enforce_budget(&result, outcome.documents, MAX_RESULT_BYTES)?;
    Ok(result)
}

/// The `scip_query` tool (SCIP arm): symbol substring lookup
/// over the index this process produced.
fn tool_scip_query(
    manager: &SessionManager,
    arguments: &serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let workspace_raw = require_string(arguments, "workspace")?;
    let workspace = validate_workspace(&workspace_raw)?;
    let server_id = require_string(arguments, "server")?;
    let entry = manager
        .config()
        .scip_by_id(&server_id)
        .cloned()
        .ok_or_else(|| BridgeError::InvalidArgument {
            detail: format!("no configured scip indexer with id {server_id:?}"),
        })?;
    let needle = require_string(arguments, "symbol")?;
    if needle.is_empty() {
        return Err(BridgeError::InvalidArgument {
            detail: "argument \"symbol\" must not be empty".to_string(),
        });
    }
    let from_path = match arguments.get("path") {
        Some(path_value) => {
            let raw = path_value.as_str().ok_or_else(|| {
                BridgeError::InvalidArgument {
                    detail: "argument \"path\" must be a string".to_string(),
                }
            })?;
            resolve_within(&workspace, raw)?
        }
        None => workspace.clone(),
    };
    let (project_root, matches, truncated) =
        manager.scips().query(&entry, &workspace, &from_path, &needle)?;
    let rendered: Vec<serde_json::Value> = matches
        .iter()
        .map(|matched| {
            serde_json::json!({
                "symbol": matched.symbol,
                "definitions": matched.definitions.iter().map(|(path, line, character)| {
                    serde_json::json!({"path": path, "line": line, "character": character})
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let result = serde_json::json!({
        "server": entry.id,
        "project_root": project_root.to_string_lossy(),
        "query": needle,
        "count": rendered.len(),
        "matches": rendered,
        "truncated": truncated,
    });
    enforce_budget(&result, rendered.len(), MAX_RESULT_BYTES)?;
    Ok(result)
}
