//! theodolite-fake-lsp — a scripted LSP test double (SPEC §9.4).
//!
//! Not a product binary: a deterministic fake language server the
//! test suite drives the bridge against. Behavior is selected with
//! `--mode`; `--version` answers the bridge's version probe.
//!
//! Modes: `normal` (correct answers in deliberately scrambled
//! order, two diagnostics waves), `bigrefs` (references past the
//! result budget), `crash` (dies on the first hover request),
//! `slow` (never answers after initialize), `oversized` (declares a
//! Content-Length past the frame cap), `garbage` (frames non-JSON),
//! `truncated` (short body then EOF), `unknown-id` (sends a response
//! with an id the bridge never minted), `applyedit` (pushes a
//! `workspace/applyEdit` request after didOpen and logs the bridge's
//! refusal to `$FAKE_LSP_STATE_FILE`), `pull` (advertises
//! `diagnosticProvider`; pushes a two-item set on didOpen and answers
//! `textDocument/diagnostic` with one duplicate of a pushed item and
//! one pull-only item, for the P3 merge gate), `rich` (advertises
//! the definition-family, workspace-symbol, and code-action
//! providers with scripted answers, for the P3 read-class gates),
//! `authoring` (advertises completion + document formatting with
//! scripted answers, for the wave-3 authoring-read gates),
//! `lateanswer` (advertises documentSymbol but answers the first
//! documentSymbol after 6.5 s — past the bridge's 5 s
//! first-response probe cap, so the answer lands after its
//! request was retired; later requests answer at once, for the
//! wave-3 retired-id gate),
//! `daemon` (on didOpen, leaks a long-lived grandchild into its own
//! process group and writes its pid to `$FAKE_LSP_DAEMON_PID_FILE`;
//! answers requests normally otherwise — for the P4 tree-ownership
//! gates), `late-publish` (on didOpen, waits ~3 s, then publishes
//! exactly one diagnostics set — the P2 Finding 3 shape, for the P4
//! settle gates), `progress-late` (on didOpen, completes a
//! `$/progress` window at once, waits ~3 s, then publishes one
//! diagnostics set — the silent-zero shape: liveness evidence is
//! complete before the publish lands, for the root-cause cure
//! gates), `pull-stale` (advertises `diagnosticProvider` and save
//! support; pushes a `stale_code` set on didOpen and answers pulls
//! from the same store; a didChange alone changes nothing, but a
//! didSave ~2 s later republishes a `fresh_code` set and the store
//! follows — the save-driven producer shape, rust-analyzer
//! flycheck as measured live 2026-12-29, for the root-cause cure
//! gates), `save-restart` (advertises `diagnosticProvider` and
//! save support and pushes a `stale_code` set on didOpen, like
//! `pull-stale`; each didSave with a change pending opens a
//! `$/progress` window and starts a ~4 s check run, and a didSave
//! that lands while a run is open ends that run's token and
//! restarts the run — the flycheck restart shape measured live
//! 2026-12-29; only a run left undisturbed for the full ~4 s
//! publishes the `fresh_code` set and ends its token, for the
//! scale-cure gates), `never-publish` (answers requests but never
//! publishes, progresses, or advertises anything — the settle
//! deadline case), `stderrver` (answers requests normally, but
//! prints its `--version` text on stderr only — the serve-d
//! shape, for the version-probe stream-fallback gate),
//! `churn` (advertises documentSymbol and answers requests
//! normally, but opens a `$/progress` window at initialize that
//! never ends, so quiescence never holds — the serve-d indexing
//! shape, for the first-response readiness gates), `hoveronly`
//! (advertises hover only and errors documentSymbol — the
//! first-response probe must fall back to hover), `errprobe`
//! (advertises documentSymbol but answers it with an error
//! forever — an answered-with-error server is not a ready
//! server), `prequiescent` (advertises documentSymbol + hover,
//! answers documentSymbol with an empty set and hover with a
//! fixed body, and never sends any quiescence evidence — the
//! Love Dolls pre-load shape, for the Slice 0 marker gates),
//! `latequiescent` (opens a `$/progress` window at initialize,
//! answers the first documentSymbol with an empty set, then —
//! before answering the second — closes the window and reports
//! `experimental/serverStatus` quiescent, after which the
//! standard symbol set is served — the load-completes shape,
//! for the marker's clearing gate), `bigsymbols` / `hugesymbols`
//! (flat document-symbol outlines of 600 / 10 000 entries — the
//! symbol-budget sizes for the B2 gates; the workspace-symbol
//! queries `many` / `huge` answer the same two sizes),
//! `rootpath` (records the initialize `rootPath` param and
//! answers documentSymbol with one symbol naming what arrived
//! — the value verbatim, or `rootpath-absent` when the field
//! was not sent — for the legacy-root opt-in gates). The
//! `rich` mode also serves rename:
//! `prepareRename` (null at line 99 — not renameable) and `rename`
//! with scripted edit sets keyed by the requested new name
//! (`docchanges` = the documentChanges wire shape, `fileops` = a
//! file rename operation, `huge` = 1 500 edits past the result
//! budget, `escape` = an edit targeting /etc/passwd, `overlap` =
//! two overlapping edits, `drift` = rewrites the target file on
//! disk mid-request before answering — for the P5 gates).
//!
//! `$FAKE_LSP_PID_FILE`, when set, receives the fake's pid at start.

#![forbid(unsafe_code)]

use std::io::Write;

use theodolite::lsp::{LspMessage, read_message, write_message};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args
        .windows(2)
        .find(|pair| pair[0] == "--mode")
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| "normal".to_string());
    if args.iter().any(|arg| arg == "--version") {
        // Mode `stderrver` is the serve-d shape: the version text
        // exists but is printed on stderr, stdout stays empty.
        if mode == "stderrver" {
            eprintln!("theodolite-fake-lsp 1.0.0");
        } else {
            println!("theodolite-fake-lsp 1.0.0");
        }
        return;
    }
    if let Ok(pid_file) = std::env::var("FAKE_LSP_PID_FILE") {
        let _ = std::fs::write(&pid_file, std::process::id().to_string());
    }
    if args.iter().any(|arg| arg == "--dap") {
        serve_dap(&mode);
        return;
    }
    serve(&mode);
}

struct Fake {
    mode: String,
    root_uri: String,
    root_path: Option<String>,
    opened_uri: Option<String>,
    diagnostics_sent: bool,
    symbol_requests: u32,
    late_answered: bool,
    changed_pending: bool,
    fresh_published: bool,
    save_run_token: Option<String>,
    save_run_deadline: Option<std::time::Instant>,
    save_run_count: u64,
}

fn serve(mode: &str) {
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin);
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    let mut fake = Fake {
        mode: mode.to_string(),
        root_uri: String::new(),
        root_path: None,
        opened_uri: None,
        diagnostics_sent: false,
        symbol_requests: 0,
        late_answered: false,
        changed_pending: false,
        fresh_published: false,
        save_run_token: None,
        save_run_deadline: None,
        save_run_count: 0,
    };
    // Reads run on their own thread so the main loop can also wake
    // on the save-restart run deadline (see `complete_save_run`):
    // a check run completes ~4 s after its save with no further
    // client traffic, so a purely message-driven loop could never
    // observe its completion.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        loop {
            match read_message(&mut reader, "fake-lsp") {
                Ok(Some(message)) => {
                    if sender.send(message).is_err() {
                        return;
                    }
                }
                _ => return, // EOF or unreadable client traffic: exit quietly
            }
        }
    });
    loop {
        let message = match fake.save_run_deadline {
            Some(deadline) => match receiver
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Ok(message) => Some(message),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    fake.complete_save_run(&mut writer);
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
            },
            None => receiver.recv().ok(),
        };
        let Some(message) = message else {
            return; // Reader thread ended (EOF): exit quietly
        };
        match message {
            LspMessage::Request { id, method, params } => {
                if !fake.handle_request(&mut writer, id, &method, &params) {
                    return;
                }
            }
            LspMessage::Notification { method, params } => {
                if method == "exit" {
                    return;
                }
                if method == "textDocument/didOpen" {
                    fake.handle_did_open(&mut writer, &params);
                }
                if method == "textDocument/didChange" {
                    fake.handle_did_change();
                }
                if method == "textDocument/didSave" {
                    fake.handle_did_save(&mut writer);
                }
            }
            LspMessage::Response { result, .. } => {
                // Only applyedit mode sends requests; the bridge's
                // answer to ours lands here and is logged.
                if fake.mode == "applyedit" {
                    let rendered = match &result {
                        Ok(value) => format!("ok:{value}"),
                        Err((code, message)) => format!("error:{code}:{message}"),
                    };
                    log_state(&format!("applyedit_response {rendered}"));
                }
            }
        }
    }
}

impl Fake {
    /// Returns false when the process should exit.
    fn handle_request(
        &mut self,
        writer: &mut impl Write,
        id: serde_json::Value,
        method: &str,
        params: &serde_json::Value,
    ) -> bool {
        if self.mode == "slow" && method != "initialize" {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        if self.mode == "crash" && method == "textDocument/hover" {
            std::process::exit(2);
        }
        if self.mode == "hoveronly" && method == "textDocument/documentSymbol" {
            // Symbols are not this server's surface: the request
            // itself is refused, so a bridge that probes symbols
            // despite the capability set can never go ready here.
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "fake has no symbols"}
                }),
            );
            return true;
        }
        if self.mode == "errprobe" && method == "textDocument/documentSymbol" {
            // Perpetually mid-index: the request is answered, but
            // with an error — an answer is not a success.
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32803, "message": "still indexing"}
                }),
            );
            return true;
        }
        if self.mode == "rootpath" && method == "textDocument/documentSymbol" {
            // Echo what initialize carried: the received rootPath
            // verbatim, or the absent marker. The bridge's
            // document_symbols gate asserts on this one name.
            let root = self.root_uri.clone();
            let name = self
                .root_path
                .clone()
                .unwrap_or_else(|| "rootpath-absent".to_string());
            respond(
                writer,
                id,
                serde_json::json!([{
                    "name": name,
                    "kind": 6,
                    "location": {
                        "uri": format!("{root}/main.rs"),
                        "range": range(0, 0, 0, 7)
                    },
                    "containerName": "rootpath"
                }]),
            );
            return true;
        }
        if (self.mode == "bigsymbols" || self.mode == "hugesymbols")
            && method == "textDocument/documentSymbol"
        {
            // Flat SymbolInformation outlines at two sizes:
            // `bigsymbols` = 600 entries (past the general
            // 64 KiB budget, inside the 1 MiB symbol budget);
            // `hugesymbols` = 10 000 (past both).
            let count: u64 = if self.mode == "hugesymbols" {
                10_000
            } else {
                600
            };
            let root = self.root_uri.clone();
            let items: Vec<serde_json::Value> = (0..count)
                .map(|line| {
                    serde_json::json!({
                        "name": format!("sym_{line}"),
                        "kind": 6,
                        "location": {
                            "uri": format!("{root}/main.rs"),
                            "range": range(line, 0, line, 7)
                        },
                        "containerName": "big"
                    })
                })
                .collect();
            respond(writer, id, serde_json::Value::Array(items));
            return true;
        }
        if self.mode == "prequiescent" && method == "textDocument/documentSymbol" {
            // The Love Dolls shape: the server answers, but its
            // workspace has not loaded, so the outline is empty —
            // and no quiescence evidence ever arrives to say so.
            respond(writer, id, serde_json::json!([]));
            return true;
        }
        if self.mode == "prequiescent" && method == "textDocument/hover" {
            respond(
                writer,
                id,
                serde_json::json!({"contents": "prequiescent hover", "range": null}),
            );
            return true;
        }
        if self.mode == "latequiescent" && method == "textDocument/documentSymbol" {
            self.symbol_requests += 1;
            if self.symbol_requests == 1 {
                // Still loading: an empty outline, no quiescence
                // evidence yet.
                respond(writer, id, serde_json::json!([]));
                return true;
            }
            if self.symbol_requests == 2 {
                // The load completes BEFORE this answer is written:
                // the progress window closes and the server reports
                // quiescent, in wire order ahead of the response,
                // so the bridge's reader has recorded both by the
                // time the request resolves.
                let _ = write_message(
                    writer,
                    "fake-lsp",
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "$/progress",
                        "params": {
                            "token": "latequiescent-load",
                            "value": {"kind": "end"}
                        }
                    }),
                );
                let _ = write_message(
                    writer,
                    "fake-lsp",
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "experimental/serverStatus",
                        "params": {"quiescent": true}
                    }),
                );
            }
            // Requests from the second on fall through to the
            // standard symbol answer below.
        }
        match method {
            "initialize" => {
                self.root_uri = params
                    .get("rootUri")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.root_path = params
                    .get("rootPath")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                let capabilities = match self.mode.as_str() {
                    "pull" => serde_json::json!({
                        "diagnosticProvider": {
                            "interFileDependencies": false,
                            "workspaceDiagnostics": false
                        }
                    }),
                    "pull-stale" | "save-restart" => serde_json::json!({
                        "textDocumentSync": {
                            "openClose": true,
                            "change": 1,
                            "save": {}
                        },
                        "diagnosticProvider": {
                            "interFileDependencies": false,
                            "workspaceDiagnostics": false
                        }
                    }),
                    "rich" => serde_json::json!({
                        "declarationProvider": true,
                        "typeDefinitionProvider": true,
                        "implementationProvider": true,
                        "workspaceSymbolProvider": true,
                        "codeActionProvider": true,
                        "renameProvider": {"prepareSupport": true}
                    }),
                    "churn" | "errprobe" => serde_json::json!({
                        "documentSymbolProvider": true
                    }),
                    "authoring" => serde_json::json!({
                        "completionProvider": {"triggerCharacters": ["."]},
                        "documentFormattingProvider": true
                    }),
                    "lateanswer" => serde_json::json!({
                        "documentSymbolProvider": true
                    }),
                    "prequiescent" | "latequiescent" => serde_json::json!({
                        "documentSymbolProvider": true,
                        "hoverProvider": true
                    }),
                    "rootpath" => serde_json::json!({
                        "documentSymbolProvider": true
                    }),
                    "hoveronly" => serde_json::json!({
                        "hoverProvider": true
                    }),
                    _ => serde_json::json!({}),
                };
                respond(
                    writer,
                    id,
                    serde_json::json!({
                        "capabilities": capabilities,
                        "serverInfo": {"name": "theodolite-fake-lsp", "version": "1.0.0"}
                    }),
                );
                match self.mode.as_str() {
                    "churn" => {
                        // A progress window that opens and never
                        // closes: work is perpetually in flight, so
                        // a quiescence predicate can never hold,
                        // while ordinary requests answer fine.
                        let _ = write_message(
                            writer,
                            "fake-lsp",
                            &serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "$/progress",
                                "params": {
                                    "token": "churn-forever",
                                    "value": {"kind": "begin", "title": "indexing"}
                                }
                            }),
                        );
                    }
                    "latequiescent" => {
                        // A progress window that opens at load and
                        // closes when the second documentSymbol
                        // arrives (handled in the request intercept
                        // above): load activity exists, but no
                        // quiescence evidence until it completes.
                        let _ = write_message(
                            writer,
                            "fake-lsp",
                            &serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "$/progress",
                                "params": {
                                    "token": "latequiescent-load",
                                    "value": {"kind": "begin", "title": "loading workspace"}
                                }
                            }),
                        );
                    }
                    "oversized" => {
                        // A header declaring a body past the frame
                        // cap, then nothing: the bridge must reject
                        // it before allocating.
                        let _ = writer.write_all(b"Content-Length: 99999999\r\n\r\n");
                        let _ = writer.flush();
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        return false;
                    }
                    "garbage" => {
                        let body = b"this is not json at all";
                        let header = format!("Content-Length: {}\r\n\r\n", body.len());
                        let _ = writer.write_all(header.as_bytes());
                        let _ = writer.write_all(body);
                        let _ = writer.flush();
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        return false;
                    }
                    "truncated" => {
                        let _ = writer.write_all(b"Content-Length: 100\r\n\r\n{\"jsonrpc\"");
                        let _ = writer.flush();
                        return false;
                    }
                    "unknown-id" => {
                        let _ = write_message(
                            writer,
                            "fake-lsp",
                            &serde_json::json!({"jsonrpc": "2.0", "id": 9999, "result": null}),
                        );
                    }
                    _ => {}
                }
                true
            }
            "shutdown" => {
                respond(writer, id, serde_json::Value::Null);
                true
            }
            "textDocument/diagnostic" => {
                if self.mode == "pull-stale" || self.mode == "save-restart" {
                    // The pull reads the same store the push channel
                    // publishes from: stale until the save-driven
                    // republication replaces it.
                    let item = if self.fresh_published {
                        serde_json::json!({
                            "range": range(1, 0, 1, 5),
                            "severity": 1,
                            "source": "checksave",
                            "code": "fresh_code",
                            "message": "current diagnostic"
                        })
                    } else {
                        serde_json::json!({
                            "range": range(1, 0, 1, 5),
                            "severity": 1,
                            "source": "checksave",
                            "code": "stale_code",
                            "message": "superseded diagnostic"
                        })
                    };
                    respond(
                        writer,
                        id,
                        serde_json::json!({"kind": "full", "items": [item]}),
                    );
                    return true;
                }
                // Pull mode: a full report with one item identical to
                // a pushed item (same range/severity/source/code/
                // message) and one pull-only item.
                respond(
                    writer,
                    id,
                    serde_json::json!({
                        "kind": "full",
                        "items": [
                            {
                                "range": range(1, 0, 1, 5),
                                "severity": 1,
                                "source": "clippy",
                                "code": "shared_code",
                                "message": "in both channels"
                            },
                            {
                                "range": range(7, 0, 7, 3),
                                "severity": 1,
                                "source": "rustc",
                                "code": "pull_only",
                                "message": "pull only error"
                            }
                        ]
                    }),
                );
                true
            }
            "textDocument/completion" => {
                // Authoring mode (wave-3): a CompletionList whose
                // items exercise both insert-text shapes — a bare
                // `insertText` and a `textEdit` replacement.
                respond(
                    writer,
                    id,
                    serde_json::json!({
                        "isIncomplete": false,
                        "items": [
                            {"label": "SELECT", "kind": 14, "detail": "keyword",
                             "insertText": "SELECT"},
                            {"label": "frobnicate", "kind": 3, "detail": "function",
                             "textEdit": {"newText": "frobnicate()"}}
                        ]
                    }),
                );
                true
            }
            "textDocument/formatting" => {
                // Authoring mode (wave-3): one whole-document
                // replacement edit.
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {"range": range(0, 0, 0, 7), "newText": "formatted"}
                    ]),
                );
                true
            }
            "textDocument/hover" => {
                respond(
                    writer,
                    id,
                    serde_json::json!({
                        "contents": {"kind": "markdown", "value": "fake hover for `foo`"},
                        "range": {
                            "start": {"line": 0, "character": 0},
                            "end": {"line": 0, "character": 3}
                        }
                    }),
                );
                true
            }
            "textDocument/definition" => {
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {"uri": format!("{root}/src/other.rs"), "range": range(5, 0, 5, 3)},
                        {"uri": format!("{root}/src/lib.rs"), "range": range(2, 0, 2, 3)}
                    ]),
                );
                true
            }
            "textDocument/declaration" => {
                // Single Location object (not an array): the bridge
                // must normalize all three LSP result shapes.
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!({
                        "uri": format!("{root}/src/lib.rs"), "range": range(1, 0, 1, 3)
                    }),
                );
                true
            }
            "textDocument/typeDefinition" => {
                // LocationLink shape: the bridge must land on
                // targetSelectionRange, not targetRange.
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!([{
                        "originSelectionRange": range(6, 6, 6, 10),
                        "targetUri": format!("{root}/src/lib.rs"),
                        "targetRange": range(2, 0, 4, 1),
                        "targetSelectionRange": range(2, 4, 2, 9)
                    }]),
                );
                true
            }
            "textDocument/implementation" => {
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {"uri": format!("{root}/src/other.rs"), "range": range(5, 0, 5, 3)},
                        {"uri": format!("{root}/src/lib.rs"), "range": range(3, 0, 3, 3)}
                    ]),
                );
                true
            }
            "textDocument/references" => {
                if self.mode == "bigrefs" {
                    let root = self.root_uri.clone();
                    let many: Vec<serde_json::Value> = (0..1500u64)
                        .map(|line| {
                            serde_json::json!({
                                "uri": format!("{root}/src/lib.rs"),
                                "range": range(line, 0, line, 3)
                            })
                        })
                        .collect();
                    respond(writer, id, serde_json::Value::Array(many));
                    return true;
                }
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {"uri": format!("{root}/src/lib.rs"), "range": range(9, 1, 9, 4)},
                        {"uri": format!("{root}/src/lib.rs"), "range": range(3, 1, 3, 4)},
                        {"uri": format!("{root}/src/lib.rs"), "range": range(7, 1, 7, 4)}
                    ]),
                );
                true
            }
            "workspace/symbol" => {
                let query = params
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let root = self.root_uri.clone();
                if query == "many" || query == "huge" {
                    // Budget stress, two sizes: `many` = 1 500
                    // symbols (past the general 64 KiB budget,
                    // inside the 1 MiB symbol budget — served
                    // whole); `huge` = 10 000 (past even the
                    // symbol budget — a typed overflow).
                    let count: u64 = if query == "huge" { 10_000 } else { 1_500 };
                    let many: Vec<serde_json::Value> = (0..count)
                        .map(|line| {
                            serde_json::json!({
                                "name": format!("symbol_{line}"),
                                "kind": 6,
                                "location": {
                                    "uri": format!("{root}/src/lib.rs"),
                                    "range": range(line, 0, line, 7)
                                },
                                "containerName": "stress"
                            })
                        })
                        .collect();
                    respond(writer, id, serde_json::Value::Array(many));
                    return true;
                }
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {
                            "name": "beta_fn", "kind": 12,
                            "location": {
                                "uri": format!("{root}/src/other.rs"),
                                "range": range(3, 0, 3, 7)
                            },
                            "containerName": ""
                        },
                        {
                            "name": "alpha_fn", "kind": 12,
                            "location": {
                                "uri": format!("{root}/src/lib.rs"),
                                "range": range(1, 0, 1, 8)
                            },
                            "containerName": "mod_a"
                        },
                        {
                            "name": "alpha_type", "kind": 5,
                            "location": {
                                "uri": format!("{root}/src/lib.rs"),
                                "range": range(9, 0, 9, 10)
                            },
                            "containerName": ""
                        }
                    ]),
                );
                true
            }
            "textDocument/codeAction" => {
                let start_line = params
                    .get("range")
                    .and_then(|r| r.get("start"))
                    .and_then(|s| s.get("line"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                if start_line == 99 {
                    // A region with no actions: a valid empty list.
                    respond(writer, id, serde_json::json!([]));
                    return true;
                }
                if start_line == 42 {
                    // An edit set escaping the workspace (P5 item 3
                    // boundary gate).
                    respond(
                        writer,
                        id,
                        serde_json::json!([{
                            "title": "Escape fix",
                            "kind": "quickfix",
                            "edit": {"changes": {"file:///etc/passwd": [{
                                "range": range(0, 0, 0, 1),
                                "newText": "x"
                            }]}}
                        }]),
                    );
                    return true;
                }
                if start_line == 43 {
                    // Two overlapping edits on one file (P5 item 3
                    // applier gate).
                    let root = self.root_uri.clone();
                    respond(
                        writer,
                        id,
                        serde_json::json!([{
                            "title": "Overlap fix",
                            "kind": "quickfix",
                            "edit": {"changes": {format!("{root}/src/lib.rs"): [
                                {"range": range(0, 0, 0, 3), "newText": "aaa"},
                                {"range": range(0, 1, 0, 2), "newText": "b"}
                            ]}}
                        }]),
                    );
                    return true;
                }
                let root = self.root_uri.clone();
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {"title": "Zulu refactor", "kind": "refactor.extract"},
                        {
                            "title": "Fix the thing",
                            "kind": "quickfix",
                            "edit": {"changes": {format!("{root}/src/lib.rs"): [{
                                "range": range(0, 4, 0, 6),
                                "newText": "PAYLOAD-MARKER-EDIT"
                            }]}},
                            "command": {
                                "title": "apply",
                                "command": "secret.command.id",
                                "arguments": ["PAYLOAD-MARKER-COMMAND"]
                            }
                        },
                        {
                            "title": "Legacy command",
                            "command": "legacy.cmd",
                            "arguments": []
                        },
                        {
                            "title": "Alphabet fix",
                            "kind": "source.fixAll",
                            "command": {"title": "c", "command": "fix.all"}
                        }
                    ]),
                );
                true
            }
            "textDocument/prepareRename" => {
                let line = params
                    .get("position")
                    .and_then(|p| p.get("line"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let character = params
                    .get("position")
                    .and_then(|p| p.get("character"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                if line == 99 {
                    // Not renameable: a null result is the answer.
                    respond(writer, id, serde_json::Value::Null);
                    return true;
                }
                respond(writer, id, range(line, character, line, character + 3));
                true
            }
            "textDocument/rename" => {
                let new_name = params
                    .get("newName")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let root = self.root_uri.clone();
                let target_uri = params
                    .get("textDocument")
                    .and_then(|doc| doc.get("uri"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if new_name == "drift" {
                    // Rewrite the target file on disk BEFORE
                    // answering: a version gate comparing pre- and
                    // post-compute hashes must catch this.
                    if let Some(path) = target_uri.strip_prefix("file://") {
                        let _ = std::fs::write(path, "drifted under the bridge\n");
                    }
                }
                let edit = |r: serde_json::Value, text: &str| serde_json::json!({"range": r, "newText": text});
                let result = match new_name.as_str() {
                    "huge" => {
                        let many: Vec<serde_json::Value> = (0..1500u64)
                            .map(|line| edit(range(line, 0, line, 3), "x"))
                            .collect();
                        serde_json::json!({"changes": {format!("{root}/main.rs"): many}})
                    }
                    "fileops" => serde_json::json!({
                        "documentChanges": [{
                            "kind": "rename",
                            "oldUri": format!("{root}/main.rs"),
                            "newUri": format!("{root}/renamed.rs"),
                            "options": {"overwrite": false}
                        }]
                    }),
                    "docchanges" => serde_json::json!({
                        "documentChanges": [{
                            "textDocument": {"uri": format!("{root}/main.rs"), "version": 1},
                            "edits": [edit(range(0, 3, 0, 6), "docchanges")]
                        }]
                    }),
                    "escape" => serde_json::json!({
                        "changes": {"file:///etc/passwd": [edit(range(0, 0, 0, 3), "x")]}
                    }),
                    "overlap" => serde_json::json!({
                        "changes": {format!("{root}/main.rs"): [
                            edit(range(0, 0, 0, 3), "aaa"),
                            edit(range(0, 1, 0, 2), "b")
                        ]}
                    }),
                    _ => serde_json::json!({
                        "changes": {
                            format!("{root}/src/other.rs"): [
                                edit(range(5, 0, 5, 3), &new_name)
                            ],
                            format!("{root}/main.rs"): [
                                edit(range(5, 16, 5, 19), &new_name),
                                edit(range(0, 3, 0, 6), &new_name)
                            ],
                            format!("{root}/src/lib.rs"): [
                                edit(range(2, 0, 2, 3), &new_name)
                            ]
                        }
                    }),
                };
                respond(writer, id, result);
                true
            }
            "textDocument/documentSymbol" => {
                if self.mode == "lateanswer" && !self.late_answered {
                    // Wave-3 shape: the first real request is
                    // answered AFTER the bridge's first-response
                    // probe cap (5 s) has retired it — the late
                    // answer must be dropped by the reader, not
                    // read as unknown-id traffic. Later requests
                    // answer at once, so readiness can still hold
                    // on a retry.
                    self.late_answered = true;
                    std::thread::sleep(std::time::Duration::from_millis(6_500));
                }
                respond(
                    writer,
                    id,
                    serde_json::json!([
                        {
                            "name": "outer_fn", "kind": 12,
                            "range": range(0, 0, 10, 1),
                            "selectionRange": range(0, 3, 0, 11),
                            "children": [{
                                "name": "inner_value", "kind": 13,
                                "range": range(2, 4, 2, 15),
                                "selectionRange": range(2, 8, 2, 19)
                            }]
                        },
                        {
                            "name": "aaa_first", "kind": 12,
                            "range": range(0, 0, 0, 20),
                            "selectionRange": range(0, 3, 0, 12)
                        }
                    ]),
                );
                true
            }
            _ => {
                let _ = write_message(
                    writer,
                    "fake-lsp",
                    &serde_json::json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": format!("fake has no {method}")}
                    }),
                );
                true
            }
        }
    }

    fn handle_did_open(&mut self, writer: &mut impl Write, params: &serde_json::Value) {
        let uri = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.opened_uri = Some(uri.clone());
        if self.mode == "daemon" {
            if self.diagnostics_sent {
                return;
            }
            self.diagnostics_sent = true;
            // Leak a daemon grandchild: spawned into this process's
            // group, never waited on, outliving the fake unless the
            // session's owner reaps the whole tree (P4 item 1).
            let spawned = std::process::Command::new("/bin/sleep")
                .arg("3600")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            if let (Ok(child), Ok(pid_file)) = (spawned, std::env::var("FAKE_LSP_DAEMON_PID_FILE"))
            {
                let _ = std::fs::write(&pid_file, child.id().to_string());
            }
            return;
        }
        if self.mode == "progress-late" {
            if self.diagnostics_sent {
                return;
            }
            self.diagnostics_sent = true;
            // The silent-zero shape: the progress window opens and
            // closes immediately, so every liveness branch of a
            // settle predicate holds, while the publish is still
            // seconds away. A predicate that accepts liveness in
            // place of per-document publish currency answers 0.
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "$/progress",
                    "params": {
                        "token": "progress-late",
                        "value": {"kind": "begin", "title": "checking"}
                    }
                }),
            );
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "$/progress",
                    "params": {
                        "token": "progress-late",
                        "value": {"kind": "end"}
                    }
                }),
            );
            std::thread::sleep(std::time::Duration::from_millis(3_000));
            let diagnostics = vec![serde_json::json!({
                "range": range(2, 0, 2, 7),
                "severity": 1,
                "source": "latecheck",
                "code": "late_code",
                "message": "late arrival diagnostic"
            })];
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": diagnostics}
                }),
            );
            return;
        }
        if self.mode == "pull-stale" || self.mode == "save-restart" {
            if self.diagnostics_sent {
                return;
            }
            self.diagnostics_sent = true;
            // The store's opening set: pushed now, and what a pull
            // answers until the save-driven republication.
            let diagnostics = vec![serde_json::json!({
                "range": range(1, 0, 1, 5),
                "severity": 1,
                "source": "checksave",
                "code": "stale_code",
                "message": "superseded diagnostic"
            })];
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": diagnostics}
                }),
            );
            return;
        }
        if self.mode == "late-publish" {
            if self.diagnostics_sent {
                return;
            }
            self.diagnostics_sent = true;
            // P2 Finding 3's shape: the first publish lands seconds
            // after didOpen. A settle predicate that only watches
            // stability returns an empty set long before this.
            std::thread::sleep(std::time::Duration::from_millis(3_000));
            let diagnostics = vec![serde_json::json!({
                "range": range(2, 0, 2, 7),
                "severity": 1,
                "source": "latecheck",
                "code": "late_code",
                "message": "late arrival diagnostic"
            })];
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": diagnostics}
                }),
            );
            return;
        }
        if self.mode == "applyedit" {
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0", "id": 42, "method": "workspace/applyEdit",
                    "params": {"edit": {"changes": {}}}
                }),
            );
            return;
        }
        if self.mode == "pull" {
            if self.diagnostics_sent {
                return;
            }
            self.diagnostics_sent = true;
            // The push half of the pull-merge fixture: one item the
            // pull report repeats verbatim, one push-only item.
            let diagnostics = vec![
                serde_json::json!({
                    "range": range(1, 0, 1, 5),
                    "severity": 1,
                    "source": "clippy",
                    "code": "shared_code",
                    "message": "in both channels"
                }),
                serde_json::json!({
                    "range": range(4, 2, 4, 9),
                    "severity": 2,
                    "source": "clippy",
                    "code": "push_only",
                    "message": "push only warning"
                }),
            ];
            let _ = write_message(
                writer,
                "fake-lsp",
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": diagnostics}
                }),
            );
            return;
        }
        if self.mode != "normal" || self.diagnostics_sent {
            return;
        }
        self.diagnostics_sent = true;
        // Wave 1, then wave 2 after a pause: the bridge's settle
        // predicate must wait for the second generation.
        notify_diagnostics(writer, &uri, false);
        std::thread::sleep(std::time::Duration::from_millis(350));
        notify_diagnostics(writer, &uri, true);
    }

    fn handle_did_change(&mut self) {
        // pull-stale / save-restart: a change alone refreshes
        // nothing. The producer's store (and therefore its pull
        // answers and its push accumulation) keeps the superseded
        // set until a save drives the recheck — the rust-analyzer
        // flycheck shape.
        if (self.mode == "pull-stale" || self.mode == "save-restart")
            && self.diagnostics_sent
            && !self.fresh_published
        {
            self.changed_pending = true;
        }
    }

    fn handle_did_save(&mut self, writer: &mut impl Write) {
        if self.mode == "save-restart" {
            self.handle_save_restart_save(writer);
            return;
        }
        // pull-stale: the save drives the recheck. ~2 s later the
        // fresh set replaces the store and is republished; a
        // change that is never saved is never republished.
        if self.mode != "pull-stale" || !self.changed_pending || self.fresh_published {
            return;
        }
        self.changed_pending = false;
        self.fresh_published = true;
        std::thread::sleep(std::time::Duration::from_millis(2_000));
        let Some(uri) = self.opened_uri.clone() else {
            return;
        };
        let diagnostics = vec![serde_json::json!({
            "range": range(1, 0, 1, 5),
            "severity": 1,
            "source": "checksave",
            "code": "fresh_code",
            "message": "current diagnostic"
        })];
        let _ = write_message(
            writer,
            "fake-lsp",
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": uri, "diagnostics": diagnostics}
            }),
        );
    }

    /// save-restart: a save with a change pending starts a check
    /// run — a `$/progress` window opens and the run completes
    /// `SAVE_RESTART_RUN_MS` later (see `complete_save_run`). A
    /// save that lands while a run is open ends that run's token
    /// and restarts the run from zero: rust-analyzer cancels and
    /// restarts flycheck on every didSave (measured live
    /// 2026-12-29 — 151 restarts, zero publishes, in one 300 s
    /// window on a 72-member tree). A save with no change pending
    /// and no run open — the bridge's open-time save assertion —
    /// starts nothing.
    fn handle_save_restart_save(&mut self, writer: &mut impl Write) {
        if self.fresh_published {
            return;
        }
        if self.save_run_token.is_none() && !self.changed_pending {
            return;
        }
        if let Some(token) = self.save_run_token.take() {
            // The superseded run's token ends as its replacement
            // begins (RA ends each superseded run's token as it
            // restarts).
            notify_progress(writer, &token, false);
        }
        self.changed_pending = false;
        self.save_run_count += 1;
        let token = format!("save-restart-{}", self.save_run_count);
        notify_progress(writer, &token, true);
        self.save_run_token = Some(token);
        self.save_run_deadline =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(SAVE_RESTART_RUN_MS));
    }

    /// The save-restart run's deadline elapsed undisturbed (the
    /// serve loop calls this on its receive timeout): the fresh
    /// set replaces the store and is published, and the run's
    /// progress token ends.
    fn complete_save_run(&mut self, writer: &mut impl Write) {
        let Some(token) = self.save_run_token.take() else {
            return;
        };
        self.save_run_deadline = None;
        self.fresh_published = true;
        let Some(uri) = self.opened_uri.clone() else {
            return;
        };
        let diagnostics = vec![serde_json::json!({
            "range": range(1, 0, 1, 5),
            "severity": 1,
            "source": "checksave",
            "code": "fresh_code",
            "message": "current diagnostic"
        })];
        let _ = write_message(
            writer,
            "fake-lsp",
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": uri, "diagnostics": diagnostics}
            }),
        );
        notify_progress(writer, &token, false);
    }
}

/// How long a save-restart check run takes once started: longer
/// than the bridge's 2 s didSave re-assertion cadence, so a bridge
/// that re-asserts on cadence restarts the run forever and it
/// never publishes — the scale livelock, in fixture form.
const SAVE_RESTART_RUN_MS: u64 = 4_000;

fn notify_progress(writer: &mut impl Write, token: &str, begin: bool) {
    let value = if begin {
        serde_json::json!({"kind": "begin", "title": "checking"})
    } else {
        serde_json::json!({"kind": "end"})
    };
    let _ = write_message(
        writer,
        "fake-lsp",
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "$/progress",
            "params": {"token": token, "value": value}
        }),
    );
}

fn notify_diagnostics(writer: &mut impl Write, uri: &str, second_wave: bool) {
    let mut diagnostics = vec![serde_json::json!({
        "range": range(4, 2, 4, 9),
        "severity": 2,
        "source": "clippy",
        "code": "clippy::all",
        "message": "first wave warning"
    })];
    if second_wave {
        diagnostics.push(serde_json::json!({
            "range": range(1, 0, 1, 5),
            "severity": 1,
            "source": "clippy",
            "code": "dead_code",
            "message": "second wave error"
        }));
    }
    let _ = write_message(
        writer,
        "fake-lsp",
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": uri, "diagnostics": diagnostics}
        }),
    );
}

fn respond(writer: &mut impl Write, id: serde_json::Value, result: serde_json::Value) {
    let _ = write_message(
        writer,
        "fake-lsp",
        &serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
    );
}

fn range(start_line: u64, start_char: u64, end_line: u64, end_char: u64) -> serde_json::Value {
    serde_json::json!({
        "start": {"line": start_line, "character": start_char},
        "end": {"line": end_line, "character": end_char}
    })
}

fn log_state(line: &str) {
    if let Ok(path) = std::env::var("FAKE_LSP_STATE_FILE")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

// ---------------------------------------------------------------------------
// The DAP double (bridge-expansion arm tests): the same binary
// with `--dap` speaks the Debug Adapter Protocol instead of
// LSP. Modes: `normal` (full scripted-run shape: initialize,
// launch, setBreakpoints, configurationDone, then a stopped
// event at the planted breakpoint, with a planted local),
// `dap-never-stops` (configuration completes; no stopped event
// ever arrives), `dap-garbage` (the first frame is not JSON),
// `dap-deferred` (the launch response is held until after
// configurationDone — gdb's real shape).
// ---------------------------------------------------------------------------

fn dap_write(writer: &mut impl Write, value: &serde_json::Value) {
    let body = value.to_string();
    let _ = write!(writer, "Content-Length: {}\r\n\r\n", body.len());
    let _ = writer.write_all(body.as_bytes());
    let _ = writer.flush();
}

fn dap_read(reader: &mut impl std::io::BufRead) -> Option<serde_json::Value> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).ok()?;
        if read == 0 {
            return None;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = content_length?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn serve_dap(mode: &str) {
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin);
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    if mode == "dap-garbage" {
        let _ = writer.write_all(b"Content-Length: 7\r\n\r\nnotjson");
        let _ = writer.flush();
        std::thread::sleep(std::time::Duration::from_millis(200));
        return;
    }
    let mut seq: u64 = 0;
    let mut deferred_launch: Option<(u64, String)> = None;
    let mut breakpoint_line: u64 = 1;
    let mut breakpoint_path = String::new();
    loop {
        let Some(message) = dap_read(&mut reader) else {
            return;
        };
        if message.get("type").and_then(|v| v.as_str()) != Some("request") {
            continue;
        }
        let request_seq = message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let command = message
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let arguments = message.get("arguments").cloned().unwrap_or_default();
        match command.as_str() {
            "initialize" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "initialize",
                        "body": {"supportsConfigurationDoneRequest": true},
                    }),
                );
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "event",
                        "event": "initialized",
                        "body": {},
                    }),
                );
            }
            "launch" | "attach" => {
                if mode == "dap-deferred" {
                    // gdb's shape: no launch response until after
                    // configurationDone has been answered.
                    deferred_launch = Some((request_seq, command.clone()));
                } else {
                    seq += 1;
                    dap_write(
                        &mut writer,
                        &serde_json::json!({
                            "seq": seq,
                            "type": "response",
                            "request_seq": request_seq,
                            "success": true,
                            "command": command,
                            "body": {},
                        }),
                    );
                }
            }
            "setBreakpoints" => {
                breakpoint_path = arguments["source"]["path"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if let Some(first) = arguments["breakpoints"]
                    .as_array()
                    .and_then(|list| list.first())
                {
                    breakpoint_line = first["line"].as_u64().unwrap_or(1);
                }
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "setBreakpoints",
                        "body": {
                            "breakpoints": [{"verified": true, "line": breakpoint_line}]
                        },
                    }),
                );
            }
            "configurationDone" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "configurationDone",
                        "body": {},
                    }),
                );
                if let Some((launch_seq, launch_command)) = deferred_launch.take() {
                    seq += 1;
                    dap_write(
                        &mut writer,
                        &serde_json::json!({
                            "seq": seq,
                            "type": "response",
                            "request_seq": launch_seq,
                            "success": true,
                            "command": launch_command,
                            "body": {},
                        }),
                    );
                }
                if mode != "dap-never-stops" {
                    seq += 1;
                    dap_write(
                        &mut writer,
                        &serde_json::json!({
                            "seq": seq,
                            "type": "event",
                            "event": "stopped",
                            "body": {
                                "reason": "breakpoint",
                                "threadId": 1,
                                "allThreadsStopped": true,
                            },
                        }),
                    );
                }
            }
            "threads" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "threads",
                        "body": {"threads": [{"id": 1, "name": "main"}]},
                    }),
                );
            }
            "stackTrace" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "stackTrace",
                        "body": {
                            "stackFrames": [{
                                "id": 1000,
                                "name": "planted_main",
                                "source": {"name": "target.c", "path": breakpoint_path},
                                "line": breakpoint_line,
                                "column": 1,
                            }],
                            "totalFrames": 1,
                        },
                    }),
                );
            }
            "scopes" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "scopes",
                        "body": {
                            "scopes": [{
                                "name": "Locals",
                                "variablesReference": 2000,
                                "expensive": false,
                            }]
                        },
                    }),
                );
            }
            "variables" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "variables",
                        "body": {
                            "variables": [{
                                "name": "planted_value",
                                "value": "42",
                                "type": "int",
                                "variablesReference": 0,
                            }]
                        },
                    }),
                );
            }
            "disconnect" => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": true,
                        "command": "disconnect",
                        "body": {},
                    }),
                );
                return;
            }
            _ => {
                seq += 1;
                dap_write(
                    &mut writer,
                    &serde_json::json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": false,
                        "command": command,
                        "message": "fake dap: unsupported command",
                    }),
                );
            }
        }
    }
}
