//! Session supervision (SPEC §2 `bridge-session`, §3, §4.2).
//!
//! One session per `(workspace_root, server_id)`, at most
//! `MAX_SESSIONS` per bridge. The bridge owns every child end to
//! end: absolute-path spawn through `setpriv --pdeathsig SIGKILL`
//! (the estate precedent from periscope `0ec568e`), a scrubbed
//! environment, a reaper thread, bounded stderr ring, state-based
//! readiness (fixed sleeps are banned as a readiness mechanism), and
//! a shutdown path that leaves no orphans behind.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::config::{Config, Readiness, ServerEntry, sha256_hex};
use crate::edits::FileEdits;
use crate::errors::{BridgeError, BridgeResult, io_error};
use crate::lsp::{LspMessage, read_message, write_message};
use crate::shaping::{Diagnostic, DiagnosticChannel, diagnostics_from_lsp};

/// Maximum concurrent sessions per bridge process (SPEC §3.2).
pub const MAX_SESSIONS: usize = 4;
/// Stderr ring capacity per child in bytes (SPEC §3.7).
pub const STDERR_RING_BYTES: usize = 256 * 1024;
/// Version-probe output cap and deadline.
pub const VERSION_PROBE_MAX_BYTES: usize = 64 * 1024;
/// Version-probe deadline in milliseconds.
pub const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;
/// Diagnostics settle poll interval (SPEC §6: two polls this far
/// apart with a stable diagnostics generation means settled).
pub const SETTLE_POLL_MS: u64 = 250;
/// While diagnostics evidence is outstanding, the bridge
/// re-asserts the saved state of its open documents at most this
/// often (D-408). A `didSave` that lands before a save-driven
/// server has finished initializing its backend is silently
/// dropped by that server (measured against bacon-ls 0.31: a save
/// received ~1 ms before its "backend detected" log line produced
/// no publish, ever), so the single save at open time is a race.
/// Re-asserting until evidence arrives — bounded by the ready
/// deadline that already governs the settle wait — turns that
/// race into a certainty without widening any deadline: the first
/// re-assertion lands seconds after open, long past any measured
/// backend initialization, and the wait still ends the moment
/// evidence lands or the deadline expires.
///
/// The re-assertion fires only while no server work is in flight.
/// A save-driven producer that restarts its run on every `didSave`
/// (rust-analyzer's flycheck, measured live 2026-12-29) is
/// livelocked by the cadence itself whenever one run outlasts it:
/// each re-assertion cancels the run the previous save started,
/// so no publish ever lands (151 restarts, zero publishes, in one
/// 300 s window on a 72-member tree; the same wait on a small
/// tree passes only because its run finishes inside the first
/// window). While progress tokens are open, the wait defers the
/// re-assertion a settle poll at a time and looks again — a
/// server that began work did not drop the save, and re-asserting
/// can only restart its run. When a run drains without producing
/// evidence, no work is in flight and the re-assertions resume
/// on this cadence, so the dropped-save rescue above is
/// unchanged for the case it exists for.
pub const DID_SAVE_RETRY_MS: u64 = 2_000;
/// Readiness poll interval in milliseconds.
pub const READY_POLL_MS: u64 = 100;
/// Per-attempt timeout for the first-response readiness probe:
/// one real request gets at most this long to answer before the
/// attempt counts as not-ready and the poll loop tries again
/// (the ready deadline still governs the whole wait).
pub const FIRST_RESPONSE_PROBE_TIMEOUT_MS: u64 = 5_000;
/// Bounds on the first-response probe-file search: directory
/// depth and total entries scanned under the workspace root.
/// The search is bounded work like everything else in the
/// bridge; a workspace whose probe file hides past the bounds
/// fails readiness loudly rather than scanning forever.
pub const PROBE_SCAN_MAX_DEPTH: usize = 8;
/// Entry bound companion to `PROBE_SCAN_MAX_DEPTH`.
pub const PROBE_SCAN_MAX_ENTRIES: usize = 4096;
/// Extra wait, beyond the supervisor's own grace, for the EOF
/// escalation in `Session::shutdown` to take the tree down before
/// the bridge falls back to killing the supervisor alone.
pub const EOF_ESCALATION_SLACK_MS: u64 = 1_000;
/// Cap on the advisory drain in `Session::diagnostics_context`:
/// long enough for a publish provoked by the sync that precedes it
/// to be consumed by the reader thread, short enough to never park
/// a code-action call on a silent server.
pub const CONTEXT_DRAIN_MAX_MS: u64 = 2_000;
/// Absolute path of the pdeathsig wrapper (util-linux).
pub const SETPRIV_PATH: &str = "/usr/bin/setpriv";

/// Session lifecycle phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Spawned and initialized; readiness predicate not yet held.
    Starting,
    /// Readiness predicate holds; tools may proceed.
    Ready,
    /// Child died or traffic turned malformed; detail is preserved
    /// for every later caller (no silent respawn, SPEC §3.4).
    Dead(String),
}

/// One open document's sync state (SPEC §3.5).
#[derive(Debug, Clone)]
struct OpenDocument {
    version: i64,
    content_hash: String,
    size: u64,
}

/// Gate-log capacity per session (P5 item 2): decisions are
/// metadata, but the log is still bounded like everything else in
/// the bridge; the oldest entries drop first.
pub const GATE_LOG_MAX: usize = 256;

/// One recorded gate decision (transcript metadata only).
#[derive(Debug, Clone)]
pub struct GateLogEntry {
    /// The mutation tool the decision concerned.
    pub tool: String,
    /// `"allow"` or `"deny"`.
    pub decision: String,
    /// The decide() reason, verbatim.
    pub reason: String,
}

/// The lookup state of one action handle (P5 item 3).
#[derive(Debug, Clone)]
pub enum ActionHandleLookup {
    /// Exists, unused, applicable.
    Valid(StoredAction),
    /// Exists, but its single use is spent.
    Used,
    /// No such handle in this session.
    Missing,
}

/// One minted action handle's stored state (P5 item 3): the shaped
/// edit set a `code_actions` listing offered, the listing-time
/// SHA-256 of every target file (`None` where the target did not
/// exist at listing), and the single-use flag. Handles live and
/// die with their session; nothing here is ever rendered into a
/// listing result beyond the opaque id.
#[derive(Debug, Clone)]
pub struct StoredAction {
    /// The shaped edit set to apply.
    pub edits: Vec<FileEdits>,
    /// (absolute uri, listing-time hash) per target file.
    pub file_hashes: Vec<(String, Option<String>)>,
    /// Set when the handle's one use is spent (spent even when the
    /// applier then refuses: a consumed handle never retries).
    pub used: bool,
}

#[derive(Debug)]
struct Inner {
    phase: Phase,
    /// This session's workspace root as a `file://` URI, for
    /// rebasing root-relative diagnostic URIs at publish time
    /// (see `rebase_workspace_uri`).
    workspace_root_uri: String,
    diagnostics: BTreeMap<String, Vec<Diagnostic>>,
    diagnostics_generation: u64,
    progress_tokens: HashSet<String>,
    server_status_quiescent: Option<bool>,
    /// Whether any load activity has ever been observed. Quiescence
    /// before any activity is not quiescence — it is a server that
    /// has not started loading yet (the readiness race both studied
    /// bridges lose).
    saw_activity: bool,
    documents: HashMap<String, OpenDocument>,
    /// Settle evidence (P4 item 2): one session-wide event sequence,
    /// stamped when the bridge actually sends a document sync and
    /// when an evidence-bearing notification arrives, so "a publish
    /// exists that postdates the last sync" is a comparison instead
    /// of a guess about server timing.
    event_seq: u64,
    doc_sync_seq: HashMap<String, u64>,
    doc_publish_seq: HashMap<String, u64>,
    last_publish_seq: u64,
    last_sync_seq: u64,
    last_progress_end_seq: u64,
    last_quiescent_seq: u64,
    /// Set when a diagnostics settle has completed on one of its
    /// designed answer paths (post-sync evidence, the opted-in
    /// silence contract, an advertised pull channel, or the
    /// vacuous no-documents case after a workspace presentation).
    /// The tools layer's quiescence marker counts this as the
    /// server having demonstrably answered: the settle predicate's
    /// own evidence classes are the quiescence evidence for
    /// servers that never emit `serverStatus` or `$/progress`
    /// signals (bacon-ls under its Bacon backend is the measured
    /// case — it publishes per presented document and nothing
    /// else, so the marker could never clear for it before).
    diagnostics_settled: bool,
    /// Wall-clock stamp of the most recent CONTENT sync
    /// (didOpen/didChange/didClose: a presentation of bytes the
    /// server must analyze). didSave re-assertions deliberately
    /// do not stamp it — they present the same bytes again, and
    /// the settle wait's silence window (see
    /// `Session::wait_diagnostics_settled`) is measured from the
    /// presentation that created the analysis obligation, never
    /// from the bridge's own retries of that presentation.
    last_content_sync_at: Option<Instant>,
    progress_completed: u64,
    /// The server's advertised capabilities, captured verbatim from
    /// the `initialize` result (P3). Feature support is read from
    /// this, never probed by trial request: an unadvertised feature
    /// is a typed `UnsupportedMethod`, not a server error.
    server_capabilities: serde_json::Value,
    /// The most recent first-response probe outcome, in words: what
    /// the probe tried and what the server did with it. Recorded on
    /// every attempt so a `ServerNotReady` failure names the
    /// evidence instead of only the elapsed window.
    probe_outcome: Option<String>,
    /// Action handles minted by `code_actions` for the gated apply
    /// (P5 item 3), keyed by their opaque id.
    action_handles: HashMap<String, StoredAction>,
    /// Handle id sequence (per session; ids are opaque counters,
    /// never encodings of the edit they name).
    next_handle_seq: u64,
    /// Gate decisions recorded for the transcript (P5 item 2):
    /// metadata only — tool, outcome, reason. No edit bodies, no
    /// file contents, ever.
    gate_log: Vec<GateLogEntry>,
    stderr_ring: VecDeque<u8>,
    exit_status: Option<String>,
    protocol_violations: u64,
    last_violation: Option<String>,
    started_ms: u128,
}

/// Shared mutable session state, touched by the reader thread, the
/// reaper thread, and tool calls.
#[derive(Debug)]
pub struct SessionState {
    inner: Mutex<Inner>,
    /// Set by the reaper thread once the child has been reaped.
    reaped: AtomicBool,
}

impl SessionState {
    fn new(started_ms: u128, workspace_root_uri: String) -> SessionState {
        SessionState {
            inner: Mutex::new(Inner {
                phase: Phase::Starting,
                workspace_root_uri,
                diagnostics: BTreeMap::new(),
                diagnostics_generation: 0,
                progress_tokens: HashSet::new(),
                server_status_quiescent: None,
                saw_activity: false,
                documents: HashMap::new(),
                event_seq: 0,
                doc_sync_seq: HashMap::new(),
                doc_publish_seq: HashMap::new(),
                last_publish_seq: 0,
                last_sync_seq: 0,
                last_progress_end_seq: 0,
                last_quiescent_seq: 0,
                diagnostics_settled: false,
                last_content_sync_at: None,
                progress_completed: 0,
                server_capabilities: serde_json::Value::Null,
                probe_outcome: None,
                action_handles: HashMap::new(),
                next_handle_seq: 0,
                gate_log: Vec::new(),
                stderr_ring: VecDeque::new(),
                exit_status: None,
                protocol_violations: 0,
                last_violation: None,
                started_ms,
            }),
            reaped: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Mark the session dead; the first detail wins so callers see
    /// the root cause, not a downstream symptom.
    fn mark_dead(&self, detail: String) {
        let mut inner = self.lock();
        if !matches!(inner.phase, Phase::Dead(_)) {
            inner.phase = Phase::Dead(detail);
        }
    }

    /// Stamp a document-sync event: the bridge is about to send a
    /// didOpen/didChange/didClose/didSave for `uri` (P4 item 2). Only
    /// actual sends are stamped; an unchanged-content re-sync sends
    /// nothing and stamps nothing.
    fn note_sync(&self, uri: &str) {
        let mut inner = self.lock();
        inner.event_seq += 1;
        let seq = inner.event_seq;
        inner.doc_sync_seq.insert(uri.to_string(), seq);
        inner.last_sync_seq = seq;
    }

    /// Stamp a content sync (didOpen/didChange/didClose): the
    /// sequence stamp every sync gets, plus the wall-clock stamp
    /// the settle wait's silence window is measured from.
    fn note_content_sync(&self, uri: &str) {
        self.note_sync(uri);
        self.lock().last_content_sync_at = Some(Instant::now());
    }

    fn record_violation(&self, what: String) {
        let mut inner = self.lock();
        inner.protocol_violations += 1;
        inner.last_violation = Some(what);
    }

    fn phase(&self) -> Phase {
        self.lock().phase.clone()
    }
}

/// A live (or dead-but-recorded) language-server session.
pub struct Session {
    /// Canonical workspace root this session is bound to.
    pub workspace_root: PathBuf,
    /// The config entry this session was built from.
    pub entry: ServerEntry,
    /// Actual probed version string (transcript, SPEC §4.2).
    pub actual_version: String,
    state: Arc<SessionState>,
    /// The supervisor's stdin. `None` after `close_stdin`: closing
    /// it is the supervisor's EOF shutdown trigger (P4 item 1).
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Child>>,
    pending: Arc<PendingMap>,
    /// Ids of requests this session minted and later retired
    /// on timeout (wave-3 cure, 2026-12-01): a response for a
    /// retired id is a late answer to a real request, and the
    /// reader drops it; a response for an id the bridge never
    /// minted remains malformed traffic and kills the session
    /// (§9.6). Bounded — see `retire_id`.
    retired: Arc<Mutex<std::collections::HashSet<i64>>>,
    next_id: AtomicI64,
    start_instant: Instant,
    bridge_started: Instant,
}

impl Session {
    /// Probe the binary's version, spawn the child, run the
    /// initialize handshake, and return a Starting session.
    /// Readiness is *not* awaited here; see `ensure_ready`.
    fn start(
        bridge_started: Instant,
        entry: &ServerEntry,
        workspace_root: &Path,
        config: &Config,
    ) -> BridgeResult<Session> {
        let actual_version = probe_version(entry)?;
        if actual_version != entry.expect_version {
            return Err(BridgeError::ServerVersionMismatch {
                server: entry.id.clone(),
                expected: entry.expect_version.clone(),
                actual: actual_version,
            });
        }
        let (mut child, pid) = spawn_child(entry, workspace_root, config.shutdown_grace_ms)?;
        let stdin = child.stdin.take().ok_or_else(|| BridgeError::Io {
            detail: "child stdin was not piped".to_string(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| BridgeError::Io {
            detail: "child stdout was not piped".to_string(),
        })?;
        let stderr = child.stderr.take().ok_or_else(|| BridgeError::Io {
            detail: "child stderr was not piped".to_string(),
        })?;
        let _ = pid;
        let state = Arc::new(SessionState::new(
            bridge_started.elapsed().as_millis(),
            crate::shaping::path_to_uri(workspace_root),
        ));
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let child = Arc::new(Mutex::new(child));
        let pending: Arc<PendingMap> = Arc::new(Mutex::new(HashMap::new()));
        let retired: Arc<Mutex<std::collections::HashSet<i64>>> =
            Arc::new(Mutex::new(std::collections::HashSet::new()));
        spawn_stderr_drain(stderr, Arc::clone(&state));
        spawn_reaper(Arc::clone(&child), Arc::clone(&state), entry.id.clone());
        let session = Session {
            workspace_root: workspace_root.to_path_buf(),
            entry: entry.clone(),
            actual_version,
            state: Arc::clone(&state),
            stdin: Arc::clone(&stdin),
            child,
            pending: Arc::clone(&pending),
            retired: Arc::clone(&retired),
            next_id: AtomicI64::new(1),
            start_instant: Instant::now(),
            bridge_started,
        };
        spawn_reader(
            stdout,
            entry.clone(),
            Arc::clone(&state),
            Arc::clone(&stdin),
            Arc::clone(&pending),
            Arc::clone(&retired),
        );
        session.initialize(config)?;
        Ok(session)
    }

    fn initialize(&self, config: &Config) -> BridgeResult<()> {
        let root_uri = crate::shaping::path_to_uri(&self.workspace_root);
        let name = self
            .workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut params = serde_json::json!({
            "processId": null,
            "rootUri": root_uri,
            "workspaceFolders": [{"uri": root_uri, "name": name}],
            "capabilities": {
                "textDocument": {
                    "synchronization": {"didSave": true},
                    "publishDiagnostics": {"relatedInformation": false},
                    "diagnostic": {"dynamicRegistration": false},
                    "hover": {"contentFormat": ["markdown", "plaintext"]},
                    "definition": {},
                    "declaration": {},
                    "references": {},
                    "typeDefinition": {},
                    "implementation": {},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                    "rename": {"prepareSupport": true},
                    "codeAction": {
                        "dynamicRegistration": false,
                        "codeActionLiteralSupport": {"codeActionKind": {"valueSet": [
                            "", "quickfix", "refactor", "refactor.extract",
                            "refactor.inline", "refactor.rewrite", "source",
                            "source.organizeImports"
                        ]}}
                    }
                },
                "workspace": {"symbol": {}},
                "window": {"workDoneProgress": true},
                "experimental": {"serverStatusNotification": true}
            },
            "clientInfo": {"name": "theodolite", "version": env!("CARGO_PKG_VERSION")},
            "trace": "off"
        });
        if self.entry.send_root_path {
            // Legacy-root opt-in (stanza `send_root_path`): the
            // deprecated `rootPath` param, the filesystem path
            // behind `rootUri`. Only opted-in stanzas send it;
            // gdshader-lsp reads its project root from this
            // field alone (SHADER-ADDENDUM item 4).
            params["rootPath"] =
                serde_json::json!(self.workspace_root.to_string_lossy().into_owned());
        }
        if let Some(options) = &self.entry.initialization_options {
            params["initializationOptions"] = options.clone();
        }
        let initialize_result = self.request("initialize", params, config.request_timeout_ms)?;
        if let Some(capabilities) = initialize_result.get("capabilities") {
            self.state.lock().server_capabilities = capabilities.clone();
        }
        // The `initialized` notification is best-effort at start: if
        // the child died immediately after answering initialize
        // (truncated/garbage fixtures do exactly this), the write
        // fails — but the session must still be recorded, in its
        // Dead state, so callers get the typed death and the
        // transcript exists. The reader/reaper owns the death record;
        // swallowing this one write error loses nothing.
        let _ = self.notify("initialized", serde_json::json!({}));
        if self.entry.readiness == Readiness::Immediate {
            let mut inner = self.state.lock();
            if matches!(inner.phase, Phase::Starting) {
                inner.phase = Phase::Ready;
            }
        }
        Ok(())
    }

    /// Wait until the readiness predicate holds, the session dies, or
    /// the ready deadline passes (SPEC §3.3). State-based: polls held
    /// state, never sleeps *as* the readiness mechanism.
    pub fn ensure_ready(&self, config: &Config) -> BridgeResult<()> {
        let deadline = Instant::now() + Duration::from_millis(config.ready_timeout_ms);
        loop {
            match self.state.phase() {
                Phase::Ready => return Ok(()),
                Phase::Dead(detail) => {
                    return Err(BridgeError::ServerDied {
                        server: self.entry.id.clone(),
                        detail,
                    });
                }
                Phase::Starting => {}
            }
            if self.entry.readiness == Readiness::Quiescent && self.quiescence_holds() {
                // Probe: a successful workspace/symbol answer proves
                // the server computes, not merely idles.
                if self
                    .request("workspace/symbol", serde_json::json!({"query": ""}), 5_000)
                    .is_ok()
                {
                    self.state.lock().phase = Phase::Ready;
                    return Ok(());
                }
            }
            if self.entry.readiness == Readiness::FirstResponse {
                // One real answered request proves the server
                // computes; background churn is not consulted at
                // all, so a server that never goes quiescent is
                // not held hostage by its own indexing.
                if Instant::now() < deadline && self.first_response_probe() {
                    self.state.lock().phase = Phase::Ready;
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                let mut detail = format!(
                    "readiness predicate {:?} did not hold within {} ms",
                    self.entry.readiness, config.ready_timeout_ms
                );
                if self.entry.readiness == Readiness::FirstResponse
                    && let Some(outcome) = self.state.lock().probe_outcome.clone()
                {
                    detail.push_str(&format!("; last probe: {outcome}"));
                }
                return Err(BridgeError::ServerNotReady {
                    server: self.entry.id.clone(),
                    detail,
                });
            }
            std::thread::sleep(Duration::from_millis(READY_POLL_MS));
        }
    }

    /// One first-response probe attempt: pick the probe file, sync
    /// it, and ask the server one real question about it. Returns
    /// true only on a successful (non-error) answer — an error
    /// response, a timeout, and a missing probe surface all count
    /// as not-ready, never as ready. Every outcome is recorded so
    /// the eventual `ServerNotReady` (if any) names the evidence.
    ///
    /// The probe method is read from the advertised capabilities,
    /// never probed by trial: `documentSymbol` where advertised,
    /// else `hover`. A server advertising neither cannot satisfy
    /// this predicate, and the recorded outcome says exactly that.
    fn first_response_probe(&self) -> bool {
        let (method, with_position) = if self.capability_advertised("documentSymbolProvider") {
            ("textDocument/documentSymbol", false)
        } else if self.capability_advertised("hoverProvider") {
            ("textDocument/hover", true)
        } else {
            self.record_probe_outcome(
                "server advertises neither documentSymbolProvider nor hoverProvider; \
                     no probe request exists to try",
            );
            return false;
        };
        let Some(path) = self.find_probe_file() else {
            self.record_probe_outcome(
                "no file with a served extension exists under the workspace root",
            );
            return false;
        };
        let (uri, _version) = match self.sync_file(&path) {
            Ok(pair) => pair,
            Err(error) => {
                self.record_probe_outcome(&format!(
                    "probe file {} could not be synced: {error}",
                    path.display()
                ));
                return false;
            }
        };
        let mut params = serde_json::json!({"textDocument": {"uri": uri}});
        if with_position {
            params["position"] = serde_json::json!({"line": 0, "character": 0});
        }
        // The attempt timeout is the fixed probe cap, NOT the time
        // remaining to the ready deadline (the quiescent probe
        // above makes the same choice). Clamping an attempt to a
        // shrinking remainder manufactures timed-out requests;
        // an attempt runs to its own cap, and a late answer to a
        // timed-out attempt is dropped by the reader via the
        // retired-id set (wave-3 cure, 2026-12-01 — before it,
        // such an answer landed as unknown-id traffic and killed
        // the session, which is what a slow first-response
        // server like Julia did on its first real request).
        match self.request(method, params, FIRST_RESPONSE_PROBE_TIMEOUT_MS) {
            Ok(_) => {
                self.record_probe_outcome(&format!("{method} on {} answered", path.display()));
                true
            }
            Err(error) => {
                self.record_probe_outcome(&format!("{method} on {}: {error}", path.display()));
                false
            }
        }
    }

    fn record_probe_outcome(&self, outcome: &str) {
        self.state.lock().probe_outcome = Some(outcome.to_string());
    }

    /// Find the probe file for first-response readiness: the first
    /// file under the workspace root whose extension this entry
    /// serves (suffix-aware: a compound claimed extension matches
    /// a compound file name, per `config::claimed_extension`). The walk is deterministic (directory entries are
    /// sorted before use, so a fixed tree always yields the same
    /// file), skips dot-named entries, and is bounded by
    /// `PROBE_SCAN_MAX_DEPTH` / `PROBE_SCAN_MAX_ENTRIES`.
    fn find_probe_file(&self) -> Option<PathBuf> {
        let mut stack: Vec<(PathBuf, usize)> = vec![(self.workspace_root.clone(), 0)];
        let mut scanned: usize = 0;
        while let Some((dir, depth)) = stack.pop() {
            let mut entries: Vec<PathBuf> = Vec::new();
            let read = std::fs::read_dir(&dir).ok()?;
            for entry in read {
                let Ok(entry) = entry else { continue };
                entries.push(entry.path());
            }
            entries.sort();
            let mut subdirs: Vec<PathBuf> = Vec::new();
            for path in entries {
                scanned += 1;
                if scanned > PROBE_SCAN_MAX_ENTRIES {
                    return None;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if path.is_dir() {
                    if depth < PROBE_SCAN_MAX_DEPTH {
                        subdirs.push(path);
                    }
                } else if self.entry.extensions.iter().any(|claimed| {
                    claimed
                        == &crate::config::claimed_extension(
                            &path,
                            &self.entry.extensions.iter().map(String::as_str).collect(),
                        )
                }) {
                    return Some(path);
                }
            }
            // Push reversed so the lexicographically first subdir
            // is popped first: a depth-first walk in name order.
            for subdir in subdirs.into_iter().rev() {
                stack.push((subdir, depth + 1));
            }
        }
        None
    }

    fn quiescence_holds(&self) -> bool {
        let inner = self.state.lock();
        inner.progress_tokens.is_empty()
            && inner.server_status_quiescent != Some(false)
            && (inner.saw_activity || inner.server_status_quiescent == Some(true))
    }

    /// Whether the server has ever reported quiescence evidence in
    /// this session: a completed `$/progress` cycle, a
    /// `serverStatus` quiescent=true report (the notification
    /// handler stamps `last_quiescent_seq` only on the true edge),
    /// or a diagnostics settle completed on one of its designed
    /// answer paths (stamped by `wait_diagnostics_settled` — the
    /// settle predicate's evidence classes are the only answer
    /// signals a per-document push publisher ever sends).
    /// Slice 0 (SPEC §3): under `immediate` readiness a tool result
    /// served while this is false may predate workspace load, so
    /// the tools layer marks it `possibly_incomplete` — an empty
    /// answer must never again be indistinguishable from a true
    /// empty (the Love Dolls shape).
    pub fn quiescence_ever_reported(&self) -> bool {
        let inner = self.state.lock();
        inner.last_quiescent_seq > 0 || inner.last_progress_end_seq > 0 || inner.diagnostics_settled
    }

    /// Send one request and wait for its response with a deadline.
    /// A server error is preserved verbatim as `ServerError`.
    pub fn request(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout_ms: u64,
    ) -> BridgeResult<serde_json::Value> {
        if let Phase::Dead(detail) = self.state.phase() {
            return Err(BridgeError::ServerDied {
                server: self.entry.id.clone(),
                detail,
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, sender);
        let frame = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        });
        if let Err(error) = self.send_frame(&frame) {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            return Err(error);
        }
        // Wait in slices, re-checking the phase: if the reader
        // thread records the death after this call registered (the
        // registration can race the reader's fail-all drain), the
        // call must still resolve as ServerDied instead of hanging
        // until the request deadline.
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.retire_id(id);
                return Err(BridgeError::ServerTimeout {
                    server: self.entry.id.clone(),
                    detail: format!("request {method} exceeded {timeout_ms} ms"),
                });
            }
            let slice = remaining.min(Duration::from_millis(100));
            match receiver.recv_timeout(slice) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Phase::Dead(detail) = self.state.phase() {
                        self.pending
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&id);
                        return Err(BridgeError::ServerDied {
                            server: self.entry.id.clone(),
                            detail,
                        });
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(BridgeError::ServerDied {
                        server: self.entry.id.clone(),
                        detail: match self.state.phase() {
                            Phase::Dead(detail) => detail,
                            _ => "reader thread ended without a response".to_string(),
                        },
                    });
                }
            }
        }
    }

    /// Retire a timed-out request's id (wave-3 cure,
    /// 2026-12-01): the server may still answer it, and that
    /// late answer must be droppable by the reader instead of
    /// reading as unknown-id traffic. Before this cure, a
    /// first-response server slower than the 5 s probe cap on
    /// its first real request (Julia, measured: probe answered
    /// at ~49 s) poisoned its own session — the probe timed
    /// out, the late answer landed as "response with unknown
    /// id", and the session died as malformed traffic. The
    /// set is bounded; past the cap it clears (a session
    /// retiring thousands of ids is pathological in its own
    /// right, and very old ids re-arm the fatal path rather
    /// than growing memory without bound).
    fn retire_id(&self, id: i64) {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
        let mut retired = self.retired.lock().unwrap_or_else(|p| p.into_inner());
        if retired.len() >= 4096 {
            retired.clear();
        }
        retired.insert(id);
    }

    /// Send one notification; write failures surface as typed errors.
    pub fn notify(&self, method: &str, params: serde_json::Value) -> BridgeResult<()> {
        let frame = serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.send_frame(&frame)
    }

    /// Write one frame to the child's stdin. A write failure racing
    /// the child's death is reported as the death (the root cause),
    /// not as a bare pipe error: the reaper/reader gets a short,
    /// bounded window to record the death first.
    fn send_frame(&self, frame: &serde_json::Value) -> BridgeResult<()> {
        let outcome = {
            let mut guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
            match guard.as_mut() {
                Some(writer) => write_message(writer, &self.entry.id, frame),
                None => Err(BridgeError::Io {
                    detail: "session stdin is closed (shutdown in progress)".to_string(),
                }),
            }
        };
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => {
                for _ in 0..50 {
                    if let Phase::Dead(detail) = self.state.phase() {
                        return Err(BridgeError::ServerDied {
                            server: self.entry.id.clone(),
                            detail,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error)
            }
        }
    }

    /// Sync one file from disk into the session (SPEC §3.5): stat +
    /// hash check, `didOpen` on first touch (followed by a
    /// `didSave` when the server advertised save support, since the
    /// presented bytes are on-disk — i.e. saved — state), full-text
    /// `didChange` when the bytes changed, `didClose` when the file
    /// vanished. Returns the document URI and its current version.
    pub fn sync_file(&self, absolute_path: &Path) -> BridgeResult<(String, i64)> {
        let uri = crate::shaping::path_to_uri(absolute_path);
        let metadata = std::fs::metadata(absolute_path);
        let key = uri.clone();
        if metadata.is_err() {
            let was_open = self.state.lock().documents.remove(&key).is_some();
            if was_open {
                self.state.note_content_sync(&uri);
                self.notify(
                    "textDocument/didClose",
                    serde_json::json!({"textDocument": {"uri": uri}}),
                )?;
            }
            return Err(BridgeError::InvalidArgument {
                detail: format!("file {} does not exist", absolute_path.display()),
            });
        }
        let content =
            std::fs::read(absolute_path).map_err(|e| io_error("reading document for sync", e))?;
        let hash = sha256_hex(&content);
        let size = content.len() as u64;
        let existing = self.state.lock().documents.get(&key).cloned();
        match existing {
            Some(doc) if doc.content_hash == hash && doc.size == size => Ok((uri, doc.version)),
            Some(doc) => {
                let version = doc.version + 1;
                let text = String::from_utf8_lossy(&content).into_owned();
                self.state.note_content_sync(&uri);
                self.notify(
                    "textDocument/didChange",
                    serde_json::json!({
                        "textDocument": {"uri": uri, "version": version},
                        "contentChanges": [{"text": text}]
                    }),
                )?;
                self.state.lock().documents.insert(
                    key,
                    OpenDocument {
                        version,
                        content_hash: hash,
                        size,
                    },
                );
                // Editor-faithful save (D-408), the change leg: the
                // same reasoning as the didOpen path below — the
                // bridge presents on-disk state, so a document it
                // has just synced from disk is in the saved state.
                // Save-driven producers refresh their publish only
                // on didSave (rust-analyzer's flycheck, measured
                // live 2026-12-29: a didChange alone is answered
                // with 15 s of silence, a didSave with a clearing
                // publish inside a second); without this leg an
                // edit leaves their published set superseded
                // indefinitely.
                self.notify_did_save(&uri, Some(&text))?;
                Ok((uri, version))
            }
            None => {
                // Suffix-aware derivation (wave-3 cure,
                // 2026-12-01): the language-id key is the longest
                // dotted suffix of the file name this entry's
                // `language_ids` carries — `schema.pg.hcl` keys
                // `pg.hcl` for the Atlas stanza — falling back to
                // the final extension, which is the key every
                // single-component claim used before.
                let extension = crate::config::claimed_extension(
                    absolute_path,
                    &self.entry.language_ids.keys().map(String::as_str).collect(),
                );
                let language_id = self
                    .entry
                    .language_ids
                    .get(&extension)
                    .cloned()
                    .ok_or_else(|| BridgeError::InvalidArgument {
                        detail: format!(
                            "server {} has no language id for extension {extension:?}",
                            self.entry.id
                        ),
                    })?;
                let text = String::from_utf8_lossy(&content).into_owned();
                self.state.note_content_sync(&uri);
                self.notify(
                    "textDocument/didOpen",
                    serde_json::json!({
                        "textDocument": {
                            "uri": uri, "languageId": language_id, "version": 1, "text": text
                        }
                    }),
                )?;
                self.state.lock().documents.insert(
                    key,
                    OpenDocument {
                        version: 1,
                        content_hash: hash,
                        size,
                    },
                );
                // Editor-faithful save (D-408): the bridge presents
                // on-disk state, so a document it has just opened
                // from disk is in the saved state an editor would
                // report with `didSave`. Servers that publish only
                // on save (current bacon-ls under its Bacon backend
                // is the measured case) otherwise stay silent for
                // the opened document forever.
                self.notify_did_save(&uri, Some(&text))?;
                Ok((uri, 1))
            }
        }
    }

    /// Diagnostics for the whole workspace, or one file when
    /// `only_uri` is given, from the push accumulation. Waits for the
    /// settle predicate first (SPEC section 6 as revisited by P4
    /// item 2): stability AND post-sync evidence — see
    /// `wait_diagnostics_settled`. The unscoped form first presents
    /// the workspace's documents (`sync_workspace_documents`):
    /// without a presentation, a per-document push publisher has
    /// nothing to publish about, and the settle predicate's
    /// vacuous branch would serve the empty accumulation as if it
    /// were the workspace's answer.
    pub fn diagnostics(
        &self,
        config: &Config,
        only_uri: Option<&str>,
    ) -> BridgeResult<Vec<Diagnostic>> {
        if only_uri.is_none() {
            self.sync_workspace_documents()?;
        }
        self.wait_diagnostics_settled(config, only_uri)?;
        Ok(self.collect_diagnostics(only_uri))
    }

    /// Present every workspace document this entry serves to the
    /// server: a bounded, deterministic walk in the
    /// `find_probe_file` discipline — directory entries sorted
    /// before use, dot-named entries skipped, bounded by
    /// `PROBE_SCAN_MAX_DEPTH` / `PROBE_SCAN_MAX_ENTRIES` —
    /// syncing each file whose name matches a claimed extension.
    /// Sync is idempotent (an unchanged open document is not
    /// re-presented), so a repeat unscoped call costs a walk, not
    /// a re-analysis. One file's sync failure does not sink the
    /// walk — the remaining files are still presented, and the
    /// settle wait fails loudly if no evidence arrives for what
    /// was presented — unless every matched file failed, in which
    /// case the first failure is the call's error: a workspace
    /// whose documents all refuse presentation has no answer to
    /// serve, vacuous or otherwise.
    fn sync_workspace_documents(&self) -> BridgeResult<()> {
        let mut stack: Vec<(PathBuf, usize)> = vec![(self.workspace_root.clone(), 0)];
        let mut scanned: usize = 0;
        let mut presented: usize = 0;
        let mut first_error: Option<BridgeError> = None;
        while let Some((dir, depth)) = stack.pop() {
            let mut entries: Vec<PathBuf> = Vec::new();
            let Ok(read) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in read {
                let Ok(entry) = entry else { continue };
                entries.push(entry.path());
            }
            entries.sort();
            let mut subdirs: Vec<PathBuf> = Vec::new();
            for path in entries {
                scanned += 1;
                if scanned > PROBE_SCAN_MAX_ENTRIES {
                    return Ok(());
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if path.is_dir() {
                    if depth < PROBE_SCAN_MAX_DEPTH {
                        subdirs.push(path);
                    }
                } else if self.entry.extensions.iter().any(|claimed| {
                    claimed
                        == &crate::config::claimed_extension(
                            &path,
                            &self.entry.extensions.iter().map(String::as_str).collect(),
                        )
                }) {
                    match self.sync_file(&path) {
                        Ok(_) => presented += 1,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
            }
            // Push reversed so the lexicographically first subdir
            // is popped first: a depth-first walk in name order.
            for subdir in subdirs.into_iter().rev() {
                stack.push((subdir, depth + 1));
            }
        }
        if presented == 0
            && let Some(error) = first_error
        {
            return Err(error);
        }
        Ok(())
    }

    /// The push accumulation for an advisory consumer that feeds it
    /// back to the server itself (the code-action request context).
    /// NOT the settling read: the full evidence predicate would
    /// park this for a whole ready timeout — and fail the call — on
    /// any server whose evidence arrives late or never, where v1
    /// served the call fine (P4 item 2 judgment call). Instead this
    /// waits only for reader-thread catch-up: the diagnostics
    /// generation stable across two polls, bounded by
    /// CONTEXT_DRAIN_MAX_MS, and it never fails — a server that
    /// stays silent yields the (empty) accumulation as it stands,
    /// which the server itself can only improve on.
    pub fn diagnostics_context(&self, only_uri: Option<&str>) -> Vec<Diagnostic> {
        let deadline = Instant::now() + Duration::from_millis(CONTEXT_DRAIN_MAX_MS);
        let mut last_generation: Option<u64> = None;
        loop {
            if matches!(self.state.phase(), Phase::Dead(_)) {
                break;
            }
            let generation = self.state.lock().diagnostics_generation;
            if last_generation == Some(generation) {
                break;
            }
            last_generation = Some(generation);
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(SETTLE_POLL_MS));
        }
        self.collect_diagnostics(only_uri)
    }

    fn collect_diagnostics(&self, only_uri: Option<&str>) -> Vec<Diagnostic> {
        let inner = self.state.lock();
        let mut collected: Vec<Diagnostic> = Vec::new();
        for (uri, diagnostics) in inner.diagnostics.iter() {
            if only_uri.is_some_and(|only| uri != only) {
                continue;
            }
            collected.extend(diagnostics.iter().cloned());
        }
        collected
    }

    /// Whether the server advertised a capability in its
    /// `initialize` result. Boolean `false` and absence both mean
    /// unadvertised; an options object or `true` means advertised.
    pub fn capability_advertised(&self, capability: &str) -> bool {
        match self.state.lock().server_capabilities.get(capability) {
            Some(serde_json::Value::Bool(flag)) => *flag,
            Some(serde_json::Value::Null) | None => false,
            Some(_) => true,
        }
    }

    /// Whether the server offers pull diagnostics
    /// (`textDocument/diagnostic`, advertised as `diagnosticProvider`).
    pub fn supports_pull_diagnostics(&self) -> bool {
        self.capability_advertised("diagnosticProvider")
    }

    /// The server's advertised save support, read from the captured
    /// `textDocumentSync` capability — never probed by trial.
    /// Returns `Some(include_text)` when the server advertises save
    /// notifications, `None` when it does not. The advertised forms
    /// (LSP `TextDocumentSyncOptions.save`) are: a boolean (`true`
    /// advertises save without text), or a `SaveOptions` object
    /// (advertises save; its `includeText` flag, defaulting to
    /// `false`, says whether the notification must carry the
    /// document text). A bare sync-kind number, a missing options
    /// object, `save: false`, and a missing `save` field all
    /// advertise no save support.
    pub fn save_include_text(&self) -> Option<bool> {
        let capabilities = self.state.lock().server_capabilities.clone();
        let sync = capabilities.get("textDocumentSync")?;
        let save = sync.get("save")?;
        match save {
            serde_json::Value::Bool(true) => Some(false),
            serde_json::Value::Bool(false) | serde_json::Value::Null => None,
            serde_json::Value::Object(_) => Some(
                save.get("includeText")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            ),
            _ => None,
        }
    }

    /// Send one `textDocument/didSave` for `uri`, but only when the
    /// server advertised save support (see `save_include_text`) —
    /// an unadvertised notification is never sent. `text_hint`
    /// supplies the document text when the caller already holds it
    /// (the `didOpen` path in `sync_file`); without a hint, a
    /// server whose `SaveOptions` ask for the text gets it read
    /// back from disk, which is the state the save asserts. A
    /// server that did not ask for text never receives any.
    fn notify_did_save(&self, uri: &str, text_hint: Option<&str>) -> BridgeResult<()> {
        let Some(include_text) = self.save_include_text() else {
            return Ok(());
        };
        self.state.note_sync(uri);
        let mut params = serde_json::json!({"textDocument": {"uri": uri}});
        if include_text {
            let text = match text_hint {
                Some(text) => Some(text.to_string()),
                None => crate::shaping::uri_to_path(uri)
                    .ok()
                    .and_then(|path| std::fs::read_to_string(path).ok()),
            };
            if let Some(text) = text {
                params["text"] = serde_json::Value::String(text);
            }
        }
        self.notify("textDocument/didSave", params)
    }

    /// Re-assert the saved state of the open documents in scope
    /// (all of them, or only `only_uri`) for the settle wait's
    /// evidence-driven retry (see `DID_SAVE_RETRY_MS`). Errors are
    /// the caller's problem on its next poll — the settle loop
    /// re-checks the phase and the deadline every iteration, so a
    /// failed re-assertion here loses nothing.
    fn resave_open_documents(&self, only_uri: Option<&str>) {
        if self.save_include_text().is_none() {
            return;
        }
        for uri in self.open_document_uris() {
            if only_uri.is_some_and(|only| uri != only) {
                continue;
            }
            let _ = self.notify_did_save(&uri, None);
        }
    }

    /// Mint an action handle for one listed code action's shaped
    /// edit set (P5 item 3). The id is an opaque per-session
    /// counter; the edit set and its listing-time file hashes stay
    /// server-side and are never rendered into the listing.
    pub fn mint_action_handle(
        &self,
        edits: Vec<FileEdits>,
        file_hashes: Vec<(String, Option<String>)>,
    ) -> String {
        let mut inner = self.state.lock();
        inner.next_handle_seq += 1;
        let id = format!("act-{}", inner.next_handle_seq);
        inner.action_handles.insert(
            id.clone(),
            StoredAction {
                edits,
                file_hashes,
                used: false,
            },
        );
        id
    }

    /// Look up a handle without consuming it.
    pub fn action_handle_lookup(&self, id: &str) -> ActionHandleLookup {
        let inner = self.state.lock();
        match inner.action_handles.get(id) {
            None => ActionHandleLookup::Missing,
            Some(action) if action.used => ActionHandleLookup::Used,
            Some(action) => ActionHandleLookup::Valid(action.clone()),
        }
    }

    /// Spend a handle's single use. Called only after the gate
    /// allows the apply; the use stays spent even if the applier
    /// then refuses (a consumed handle never retries blindly).
    pub fn consume_action_handle(&self, id: &str) {
        let mut inner = self.state.lock();
        if let Some(action) = inner.action_handles.get_mut(id) {
            action.used = true;
        }
    }

    /// Record one gate decision in the session transcript's gate
    /// log (P5 item 2). Metadata only: tool, outcome, reason.
    pub fn record_gate_decision(&self, tool: &str, decision: &str, reason: &str) {
        let mut inner = self.state.lock();
        if inner.gate_log.len() >= GATE_LOG_MAX {
            inner.gate_log.remove(0);
        }
        inner.gate_log.push(GateLogEntry {
            tool: tool.to_string(),
            decision: decision.to_string(),
            reason: reason.to_string(),
        });
    }

    /// Whether the server's advertised rename provider declares
    /// `prepareSupport` (it answers `textDocument/prepareRename`).
    /// Read from the captured capabilities, never probed.
    pub fn rename_prepare_supported(&self) -> bool {
        self.state
            .lock()
            .server_capabilities
            .get("renameProvider")
            .and_then(|provider| provider.get("prepareSupport"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// URIs of the documents the bridge currently has open, sorted
    /// for deterministic iteration (pull scope, P3).
    pub fn open_document_uris(&self) -> Vec<String> {
        let inner = self.state.lock();
        let mut uris: Vec<String> = inner.documents.keys().cloned().collect();
        uris.sort();
        uris
    }

    /// Pull diagnostics for one document (`textDocument/diagnostic`).
    /// Only call when `supports_pull_diagnostics` holds. The bridge
    /// keeps no `resultId`, so every pull asks for a full report; an
    /// `unchanged` report (which a conforming server only sends
    /// against a `previousResultId` the bridge never supplied)
    /// normalizes to an empty set.
    pub fn pull_diagnostics(&self, config: &Config, uri: &str) -> BridgeResult<Vec<Diagnostic>> {
        let raw = self.request(
            "textDocument/diagnostic",
            serde_json::json!({"textDocument": {"uri": uri}}),
            config.request_timeout_ms,
        )?;
        if raw.get("kind").and_then(serde_json::Value::as_str) == Some("unchanged") {
            return Ok(Vec::new());
        }
        let items = raw
            .get("items")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(diagnostics_from_lsp(uri, &items, DiagnosticChannel::Pull))
    }

    /// The settle predicate (SPEC section 6, revisited in P4
    /// item 2). The v1 predicate — no in-flight progress and a
    /// diagnostics generation stable across two polls — fired at
    /// generation 0 for lua-language-server, whose first real
    /// publish lands ~1.6 s after didOpen (P2-REPORT Finding 3;
    /// timings measured again for P4). Stability alone cannot
    /// distinguish "the server has answered" from "the server has
    /// not answered yet", so the predicate is now stability AND
    /// evidence, where evidence is protocol-shaped only (no server
    /// names anywhere in this file's logic):
    ///
    /// - a `publishDiagnostics` for the scoped document (or any
    ///   document, unscoped) that postdates that document's last
    ///   sync, or
    /// - a `$/progress` completion that postdates the last sync, or
    /// - a `serverStatus` quiescent=true report that postdates the
    ///   last sync and follows observed activity, or
    /// - an advertised pull channel (`diagnosticProvider`): the
    ///   caller's synchronous pull immediately after this wait IS
    ///   the evidence channel for such servers (rust-analyzer
    ///   publishes nothing at all for a clean file), and the wait
    ///   then only drains in-flight push traffic.
    ///
    /// Scoped reads narrow this list (root-cause cure, 2026-12-29):
    /// a scoped answer collects one document's set, and the last
    /// three branches prove only that the server is alive, not
    /// that it has spoken for that document since its last sync.
    /// A producer whose progress completes before its publish
    /// lands was read as a confident empty set, and a save-driven
    /// producer's superseded set was read as current (rust-analyzer
    /// flycheck after an edit). So for a scoped read, once the
    /// document HAS been published for, only a publish postdating
    /// its last sync is evidence; the liveness branches settle
    /// unscoped reads only. A document never published for keeps
    /// the pull branch: the synchronous pull is the whole answer
    /// and the push side holds nothing stale for it.
    ///
    /// The vacuous case: no document was ever synced in this
    /// session, so no publish is owed and stability alone settles.
    /// The unscoped `diagnostics` read presents the workspace's
    /// documents before waiting, so for that read the vacuous
    /// case means the workspace holds no presentable documents
    /// for this server — a true empty, not an unasked question.
    /// A server offering none of these surfaces never settles and
    /// the call fails with the typed `ServerNotReady` at the ready
    /// deadline — a loud error in place of a confident empty set.
    ///
    /// The one scoped exception is a stanza opt-in
    /// (`no_publish_means_empty_ms`, config.rs): a server whose
    /// contract is "publishes only non-empty diagnostic sets,
    /// promptly" (nil, measured 2026-11-15/16 — a clean file gets
    /// no `publishDiagnostics` at all, so the evidence above can
    /// never exist for exactly the files whose answer is empty).
    /// For an opted-in server only, a full window of silence
    /// after the last content sync — nothing in flight, the
    /// diagnostics generation stable across two polls — settles
    /// the wait, and the accumulated set (empty for a clean file)
    /// is the answer. The window runs from the last CONTENT sync:
    /// the bridge's own didSave re-assertions below present the
    /// same bytes again and must not restart it, or the window
    /// could never elapse. Servers without the opt-in never take
    /// this branch: their silence still fails `ServerNotReady`,
    /// and a publish that arrives inside the window is ordinary
    /// evidence and wins over the silence branch, which is only
    /// consulted while no evidence exists.
    fn wait_diagnostics_settled(
        &self,
        config: &Config,
        only_uri: Option<&str>,
    ) -> BridgeResult<()> {
        let deadline = Instant::now() + Duration::from_millis(config.ready_timeout_ms);
        let pull_advertised = self.supports_pull_diagnostics();
        let silence_window = self
            .entry
            .no_publish_means_empty_ms
            .map(Duration::from_millis);
        let mut last_generation: Option<u64> = None;
        let mut next_resave = Instant::now() + Duration::from_millis(DID_SAVE_RETRY_MS);
        loop {
            if let Phase::Dead(detail) = self.state.phase() {
                return Err(BridgeError::ServerDied {
                    server: self.entry.id.clone(),
                    detail,
                });
            }
            let (generation, in_flight, evidence, last_content_sync_at) = {
                let inner = self.state.lock();
                (
                    inner.diagnostics_generation,
                    inner.progress_tokens.len(),
                    settle_evidence(&inner, only_uri, pull_advertised),
                    inner.last_content_sync_at,
                )
            };
            if in_flight == 0 && last_generation == Some(generation) && evidence {
                // The server has demonstrably answered (see the
                // predicate docs): stamp the session evidence the
                // quiescence marker reads, so a result served from
                // this settle is not marked as possibly predating
                // the answer it was just settled on.
                self.state.lock().diagnostics_settled = true;
                return Ok(());
            }
            if !evidence
                && in_flight == 0
                && last_generation == Some(generation)
                && let Some(window) = silence_window
                && let Some(synced_at) = last_content_sync_at
                && synced_at.elapsed() >= window
            {
                // The opted-in server's empty set, reported as
                // silence (see the predicate docs above). The
                // accumulation the caller collects next is the
                // answer; for a clean file it is empty. The
                // opted-in silence contract is itself the server's
                // answer, so it stamps the same session evidence.
                self.state.lock().diagnostics_settled = true;
                return Ok(());
            }
            last_generation = Some(generation);
            if !evidence && Instant::now() >= next_resave {
                if in_flight > 0 {
                    // A server with work in flight did not drop
                    // the save — it is mid-run on it, and a
                    // re-assertion can only restart that run (the
                    // flycheck livelock; see DID_SAVE_RETRY_MS).
                    // Defer by one settle poll and look again.
                    // When the run drains, either its publish is
                    // the evidence above or in_flight returns to
                    // 0 and the re-assertions below resume.
                    next_resave = Instant::now() + Duration::from_millis(SETTLE_POLL_MS);
                } else {
                    // The save at open time may have landed before a
                    // save-driven server finished initializing and been
                    // dropped (see DID_SAVE_RETRY_MS): re-assert the
                    // saved state and keep waiting on the same
                    // deadline. Evidence is checked before this runs
                    // every iteration, so a publish provoked by an
                    // earlier save is never stamped over.
                    self.resave_open_documents(only_uri);
                    next_resave = Instant::now() + Duration::from_millis(DID_SAVE_RETRY_MS);
                }
            }
            if Instant::now() >= deadline {
                let detail = if evidence {
                    "diagnostics generation did not stabilize within the ready deadline".to_string()
                } else {
                    "no diagnostics evidence arrived after the last document sync \
                     within the ready deadline"
                        .to_string()
                };
                return Err(BridgeError::ServerNotReady {
                    server: self.entry.id.clone(),
                    detail,
                });
            }
            std::thread::sleep(Duration::from_millis(SETTLE_POLL_MS));
        }
    }

    /// The session transcript (SPEC §4.2): everything an agent needs
    /// to name exactly what produced a result.
    pub fn transcript(&self, config: &Config) -> serde_json::Value {
        let inner = self.state.lock();
        let phase = match &inner.phase {
            Phase::Starting => "starting",
            Phase::Ready => "ready",
            Phase::Dead(_) => "dead",
        };
        let mut value = serde_json::json!({
            "server": self.entry.id,
            "binary": self.entry.binary.to_string_lossy(),
            "actual_version": self.actual_version,
            "expected_version": self.entry.expect_version,
            "workspace": self.workspace_root.to_string_lossy(),
            "bridge_version": env!("CARGO_PKG_VERSION"),
            "toolchain_pin": crate::TOOLCHAIN_PIN,
            "config_hash": config.config_hash,
            "phase": phase,
            "session_started_ms": inner.started_ms,
            "session_age_ms": self.start_instant.elapsed().as_millis(),
            "open_documents": inner.documents.len(),
            "progress_cycles_completed": inner.progress_completed,
            "protocol_violations": inner.protocol_violations,
            "mutation": config.mutation.as_str(),
            "mutation_allowlist_size": config.mutation_allowlist.len(),
            "gate_decisions": inner.gate_log.iter().map(|entry| serde_json::json!({
                "tool": entry.tool, "decision": entry.decision, "reason": entry.reason
            })).collect::<Vec<_>>(),
        });
        if let Phase::Dead(detail) = &inner.phase {
            value["dead_detail"] = serde_json::Value::String(detail.clone());
        }
        if let Some(status) = &inner.exit_status {
            value["exit_status"] = serde_json::Value::String(status.clone());
        }
        if let Some(violation) = &inner.last_violation {
            value["last_violation"] = serde_json::Value::String(violation.clone());
        }
        if matches!(inner.phase, Phase::Dead(_)) && !inner.stderr_ring.is_empty() {
            let tail: Vec<u8> = inner.stderr_ring.iter().copied().collect();
            value["stderr_tail"] =
                serde_json::Value::String(String::from_utf8_lossy(&tail).into_owned());
        }
        value
    }

    /// Tree-root pid and liveness for `session_status`. Since P4
    /// the pid is the session SUPERVISOR's — the owned root of the
    /// server tree — not the language server's own pid.
    pub fn pid_and_liveness(&self) -> (u32, bool) {
        let guard = self.child.lock().unwrap_or_else(|p| p.into_inner());
        (guard.id(), !self.state.reaped.load(Ordering::SeqCst))
    }

    /// Close the supervisor's stdin. Dropping the handle sends EOF
    /// down the pipe; the supervisor treats EOF as a shutdown
    /// trigger and kills the whole tree once its own grace expires
    /// (P4 item 1).
    fn close_stdin(&self) {
        let mut guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }

    /// Graceful shutdown (SPEC §3.6): LSP `shutdown` + `exit` with a
    /// grace window; if the tree survives that, close stdin so the
    /// supervisor escalates to a whole-tree kill after its grace;
    /// `Child::kill` on the supervisor remains only as the last
    /// resort for a wedged supervisor (documented residue class in
    /// the README's section 3.6 statement).
    pub fn shutdown(&self, grace_ms: u64) {
        if !self.state.reaped.load(Ordering::SeqCst) {
            let _ = self.request("shutdown", serde_json::Value::Null, grace_ms);
            let _ = self.notify("exit", serde_json::Value::Null);
            let deadline = Instant::now() + Duration::from_millis(grace_ms);
            while !self.state.reaped.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if !self.state.reaped.load(Ordering::SeqCst) {
            self.close_stdin();
            let deadline =
                Instant::now() + Duration::from_millis(grace_ms + EOF_ESCALATION_SLACK_MS);
            while !self.state.reaped.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if !self.state.reaped.load(Ordering::SeqCst) {
            let mut guard = self.child.lock().unwrap_or_else(|p| p.into_inner());
            let _ = guard.kill();
        }
    }

    /// Session start instant on the bridge's monotonic clock.
    pub fn bridge_started(&self) -> Instant {
        self.bridge_started
    }
}

/// The evidence half of the settle predicate (P4 item 2), computed
/// under the state lock. See `Session::wait_diagnostics_settled` for
/// the reasoning per branch.
fn settle_evidence(inner: &Inner, only_uri: Option<&str>, pull_advertised: bool) -> bool {
    if inner.last_sync_seq == 0 {
        // Nothing was ever presented to the server, so no publish
        // is owed and the evidence requirement is vacuous.
        return true;
    }
    match only_uri {
        Some(uri) => {
            // A scoped read collects one document's set, so only
            // that document's publish currency proves the push
            // channel has answered for the current bytes. Liveness
            // evidence — a completed progress window, quiescence,
            // a merely advertised pull channel — proves the server
            // is alive, not that it has spoken for this document:
            // a producer whose progress completes before its
            // publish lands would otherwise be read as a confident
            // empty set, and a save-driven producer's superseded
            // set as current (both shapes measured live,
            // 2026-12-29).
            let synced = inner.doc_sync_seq.get(uri).copied().unwrap_or(0);
            if let Some(published) = inner.doc_publish_seq.get(uri).copied() {
                return published > synced;
            }
            // The document has never been published for. A pull
            // channel answers synchronously at collect time and
            // the push side holds nothing for the document, so
            // nothing stale can be merged into the answer; a
            // push-only server's silence settles only through its
            // opted-in silence window (the caller's other branch),
            // never through liveness here.
            pull_advertised
        }
        None => {
            if pull_advertised {
                return true;
            }
            if inner.last_progress_end_seq > inner.last_sync_seq {
                return true;
            }
            if inner.saw_activity && inner.last_quiescent_seq > inner.last_sync_seq {
                return true;
            }
            inner.last_publish_seq > inner.last_sync_seq
        }
    }
}

/// Owns all sessions for one bridge process.
pub struct SessionManager {
    config: Arc<Config>,
    sessions: Mutex<HashMap<(PathBuf, String), Arc<Session>>>,
    started: Instant,
    /// The connected client's identity: the `clientInfo.name` from
    /// the MCP `initialize` handshake (P5 item 2). The bridge
    /// serves one client per process; `None` until a handshake
    /// names one, and a handshake without `clientInfo` leaves it
    /// `None` — under the gated mutation posture that means no
    /// mutation tools, fail closed. This is a routing label the
    /// client asserts about itself inside the MCP host's process
    /// boundary (SPEC §8's auth model), not an authentication.
    client_identity: Mutex<Option<String>>,
    /// The checker manager: a sibling registry beside the session
    /// map. Checker runs are one-shot and keep no `Session`
    /// (checker design §10.1).
    checkers: crate::checker::CheckerManager,
    /// The bridge-expansion arm managers (formatter, DAP, SCIP):
    /// sibling one-shot registries on the checker pattern.
    formatters: crate::formatter::FormatterManager,
    daps: crate::dap::DapManager,
    scips: crate::scip::ScipManager,
}

impl SessionManager {
    /// Create an empty manager bound to a validated config.
    pub fn new(config: Arc<Config>) -> SessionManager {
        let checkers = crate::checker::CheckerManager::new(&config.config_hash);
        SessionManager {
            config,
            sessions: Mutex::new(HashMap::new()),
            started: Instant::now(),
            client_identity: Mutex::new(None),
            checkers,
            formatters: crate::formatter::FormatterManager::new(),
            daps: crate::dap::DapManager::new(),
            scips: crate::scip::ScipManager::new(),
        }
    }

    /// The bound config.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The checker manager serving this bridge process.
    pub fn checkers(&self) -> &crate::checker::CheckerManager {
        &self.checkers
    }

    /// The formatter manager serving this bridge process.
    pub fn formatters(&self) -> &crate::formatter::FormatterManager {
        &self.formatters
    }

    /// The DAP manager serving this bridge process.
    pub fn daps(&self) -> &crate::dap::DapManager {
        &self.daps
    }

    /// The SCIP manager serving this bridge process.
    pub fn scips(&self) -> &crate::scip::ScipManager {
        &self.scips
    }

    /// Record the client identity from the MCP handshake. An empty
    /// or whitespace name is no identity at all (fail closed).
    pub fn set_client_identity(&self, name: Option<String>) {
        let cleaned = name.filter(|value| !value.trim().is_empty());
        *self
            .client_identity
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = cleaned;
    }

    /// The connected client's asserted identity, if any.
    pub fn client_identity(&self) -> Option<String> {
        self.client_identity
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Get the live session for a key, starting it on first use. A
    /// recorded dead session is returned as-is (no silent respawn;
    /// `session_restart` is the only respawn path, SPEC §3.4).
    pub fn get_or_start(
        &self,
        workspace_root: &Path,
        server_id: &str,
    ) -> BridgeResult<Arc<Session>> {
        let entry = self
            .config
            .server_by_id(server_id)
            .ok_or_else(|| BridgeError::InvalidArgument {
                detail: format!("no configured server with id {server_id:?}"),
            })?
            .clone();
        let key = (workspace_root.to_path_buf(), server_id.to_string());
        {
            let guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = guard.get(&key) {
                return Ok(Arc::clone(existing));
            }
            if guard.len() >= MAX_SESSIONS {
                return Err(BridgeError::SessionLimit {
                    detail: format!(
                        "a fifth distinct (workspace, server) key exceeds MAX_SESSIONS = \
                         {MAX_SESSIONS}; no session is evicted silently"
                    ),
                });
            }
        }
        let session = Session::start(self.started, &entry, workspace_root, &self.config)?;
        let session = Arc::new(session);
        let mut guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(key, Arc::clone(&session));
        Ok(session)
    }

    /// Every live session, sorted by (server, workspace) for a
    /// deterministic board rendering. Peek-only: enumerating the
    /// board never starts a session (the MCP Apps render bound).
    pub fn live_sessions(&self) -> Vec<(PathBuf, String, Arc<Session>)> {
        let guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<(PathBuf, String, Arc<Session>)> = guard
            .iter()
            .map(|((workspace, server), session)| {
                (workspace.clone(), server.clone(), Arc::clone(session))
            })
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Look up a session without starting it (for `session_status`
    /// on a never-started key).
    pub fn peek(&self, workspace_root: &Path, server_id: &str) -> Option<Arc<Session>> {
        let guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .get(&(workspace_root.to_path_buf(), server_id.to_string()))
            .cloned()
    }

    /// Tear down and restart one session (SPEC §6 `session_restart`).
    pub fn restart(&self, workspace_root: &Path, server_id: &str) -> BridgeResult<Arc<Session>> {
        let key = (workspace_root.to_path_buf(), server_id.to_string());
        let old = {
            let mut guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            guard.remove(&key)
        };
        if let Some(old) = old {
            old.shutdown(self.config.shutdown_grace_ms);
        }
        self.get_or_start(workspace_root, server_id)
    }

    /// Shut down every session; called on transport EOF/signals.
    pub fn shutdown_all(&self) {
        let sessions: Vec<Arc<Session>> = {
            let mut guard = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            guard.drain().map(|(_, session)| session).collect()
        };
        for session in sessions {
            session.shutdown(self.config.shutdown_grace_ms);
        }
    }
}

/// Validate and canonicalize a workspace argument: absolute path,
/// existing directory. Relative paths are `InvalidArgument`, never
/// silently resolved against an ambient cwd (SPEC §6 conventions).
pub fn validate_workspace(raw: &str) -> BridgeResult<PathBuf> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(BridgeError::InvalidArgument {
            detail: format!("workspace {raw:?} must be an absolute path"),
        });
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| io_error("canonicalizing workspace", e))?;
    if !canonical.is_dir() {
        return Err(BridgeError::InvalidArgument {
            detail: format!("workspace {raw:?} is not a directory"),
        });
    }
    Ok(canonical)
}

/// Resolve a tool's file argument inside a workspace. Accepts an
/// absolute path or a workspace-relative path; the canonicalized
/// result must stay inside the canonical workspace root, so `../`,
/// absolute outsiders, and symlinks pointing out are all
/// `WorkspaceEscape` (SPEC §9.9).
pub fn resolve_within(workspace_root: &Path, raw: &str) -> BridgeResult<PathBuf> {
    if raw.is_empty() {
        return Err(BridgeError::InvalidArgument {
            detail: "path argument must not be empty".to_string(),
        });
    }
    let candidate = {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            // Reject textual traversal before canonicalization too, so
            // an encoded `..` can never be legitimized by a symlink.
            if raw.split('/').any(|part| part == "..") {
                return Err(BridgeError::WorkspaceEscape {
                    detail: format!("path {raw:?} contains a `..` component"),
                });
            }
            path
        } else {
            if PathBuf::from(raw)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(BridgeError::WorkspaceEscape {
                    detail: format!("path {raw:?} contains a `..` component"),
                });
            }
            workspace_root.join(path)
        }
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|_| BridgeError::InvalidArgument {
            detail: format!("path {raw:?} does not exist inside the workspace"),
        })?;
    if !canonical.starts_with(workspace_root) {
        return Err(BridgeError::WorkspaceEscape {
            detail: format!("path {raw:?} resolves outside the workspace"),
        });
    }
    Ok(canonical)
}

/// Why a version probe failed, before the caller maps the
/// failure to its own public error type: sessions render these as
/// `ServerNotReady`/`Io` exactly as they always have; the checker
/// manager renders them as `CheckerUnavailable`. The detail
/// strings are the historical ones, so both mappings produce
/// identical text for identical conditions.
#[derive(Debug)]
pub(crate) enum VersionProbeFailure {
    /// Spawn, wait, or read I/O failure; carries the full detail
    /// text (`"<context>: <source error>"`).
    Io(String),
    /// The probe exceeded its deadline and was killed.
    Timeout,
    /// The probe exited non-zero; carries the status string.
    NonZeroExit(String),
    /// The probe's output crossed the byte cap.
    OutputTooLarge,
}

/// Run `<binary> <probe argv>` with a scrubbed environment, a
/// deadline, and a bounded output. The actual version string is
/// the trimmed stdout, falling back to the trimmed stderr when
/// stdout is empty: several real servers (serve-d is one) print
/// their version text on stderr only (SPEC §4.1). This is the one
/// probe implementation for the whole bridge — servers and
/// checkers pin their tools by the identical code path and
/// semantics (checker design §10.1).
///
/// The probe runs under the scrubbed base environment (HOME plus
/// a fixed PATH) with the entry's own `env` map applied over it,
/// in the same order `spawn_child` applies it — a stanza that
/// isolates its install through env (ruby-lsp's GEM_HOME /
/// GEM_PATH pin) is probed against that install, not against
/// whatever the ambient resolution finds (wave-3 cure,
/// 2026-12-01: the cleared-environment probe resolved the
/// system ruby-lsp gem and measured it instead of the stanza's
/// isolated install — same version that day, wrong artefact).
pub(crate) fn run_version_probe(
    binary: &Path,
    version_probe: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> Result<String, VersionProbeFailure> {
    let mut command = Command::new(binary);
    command.args(version_probe);
    command.env_clear();
    if let Ok(home) = std::env::var("HOME") {
        command.env("HOME", home);
    }
    command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    for (name, value) in env {
        command.env(name, value);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| VersionProbeFailure::Io(format!("spawning version probe: {e}")))?;
    let deadline = Instant::now() + Duration::from_millis(VERSION_PROBE_TIMEOUT_MS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    return Err(VersionProbeFailure::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                return Err(VersionProbeFailure::Io(format!(
                    "waiting on version probe: {e}"
                )));
            }
        }
    };
    if !status.success() {
        return Err(VersionProbeFailure::NonZeroExit(format!("{status}")));
    }
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut limited = Read::take(&mut stdout, (VERSION_PROBE_MAX_BYTES + 1) as u64);
        limited
            .read_to_end(&mut output)
            .map_err(|e| VersionProbeFailure::Io(format!("reading version probe output: {e}")))?;
    }
    if output.len() > VERSION_PROBE_MAX_BYTES {
        return Err(VersionProbeFailure::OutputTooLarge);
    }
    if String::from_utf8_lossy(&output).trim().is_empty() {
        // The serve-d case: the version text exists, but on stderr.
        // The probe's contract is the version text the binary
        // prints, not the stream it prints it on; stdout stays
        // authoritative whenever it carries anything.
        let mut err_output = Vec::new();
        if let Some(mut stderr) = child.stderr.take() {
            let mut limited = Read::take(&mut stderr, (VERSION_PROBE_MAX_BYTES + 1) as u64);
            limited.read_to_end(&mut err_output).map_err(|e| {
                VersionProbeFailure::Io(format!("reading version probe stderr: {e}"))
            })?;
        }
        if err_output.len() > VERSION_PROBE_MAX_BYTES {
            return Err(VersionProbeFailure::OutputTooLarge);
        }
        if !String::from_utf8_lossy(&err_output).trim().is_empty() {
            output = err_output;
        }
    }
    Ok(String::from_utf8_lossy(&output).trim().to_string())
}

/// Probe a server's version, mapping probe failures to the
/// session error surface exactly as before the extraction.
fn probe_version(entry: &ServerEntry) -> BridgeResult<String> {
    run_version_probe(&entry.binary, &entry.version_probe, &entry.env).map_err(|failure| {
        match failure {
            VersionProbeFailure::Io(detail) => BridgeError::Io { detail },
            VersionProbeFailure::Timeout => BridgeError::ServerNotReady {
                server: entry.id.clone(),
                detail: "version probe exceeded its deadline".to_string(),
            },
            VersionProbeFailure::NonZeroExit(status) => BridgeError::ServerNotReady {
                server: entry.id.clone(),
                detail: format!("version probe exited with {status}"),
            },
            VersionProbeFailure::OutputTooLarge => BridgeError::ServerNotReady {
                server: entry.id.clone(),
                detail: "version probe output exceeds its byte cap".to_string(),
            },
        }
    })
}

/// Spawn one session's process tree under the estate's
/// orphan-proof discipline (SPEC §3.1 as extended by §3.6/P4): the
/// bridge re-executes itself in supervisor mode
/// (`crate::supervisor`) as the direct child, in a fresh process
/// group led by the supervisor, and the supervisor spawns the server
/// — still wrapped in `setpriv --pdeathsig SIGKILL`, now binding the
/// server to the supervisor — inside that group. The returned pid is
/// the SUPERVISOR's: it is the owned root of the tree, and
/// session_status reports it as such. The server inherits the
/// scrubbed environment unchanged through the supervisor.
fn spawn_child(
    entry: &ServerEntry,
    workspace_root: &Path,
    shutdown_grace_ms: u64,
) -> BridgeResult<(Child, u32)> {
    let exe = std::env::current_exe()
        .map_err(|e| io_error("resolving the bridge executable for supervision", e))?;
    let bridge_start = crate::supervisor::self_starttime_ticks().unwrap_or(0);
    let mut command = Command::new(&exe);
    command
        .arg(crate::supervisor::SUPERVISE_FLAG)
        .arg("--bridge-pid")
        .arg(std::process::id().to_string())
        .arg("--bridge-start")
        .arg(bridge_start.to_string())
        .arg("--grace-ms")
        .arg(shutdown_grace_ms.to_string())
        .arg("--")
        .arg(SETPRIV_PATH)
        .arg("--pdeathsig")
        .arg("SIGKILL")
        .arg("--")
        .arg(&entry.binary)
        .args(&entry.args);
    command.current_dir(workspace_root);
    command.env_clear();
    if let Ok(home) = std::env::var("HOME") {
        command.env("HOME", home);
    }
    // Fixed PATH; a config entry may override it explicitly through
    // its env map (data, recorded in the transcript's config hash).
    command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    command.env("LANG", "C.UTF-8");
    command.env("LC_ALL", "C.UTF-8");
    for (name, value) in &entry.env {
        command.env(name, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.process_group(0);
    let child = command
        .spawn()
        .map_err(|e| io_error("spawning session supervisor", e))?;
    let pid = child.id();
    Ok((child, pid))
}

fn spawn_stderr_drain(mut stderr: impl Read + Send + 'static, state: Arc<SessionState>) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let mut inner = state.lock();
                    for byte in &chunk[..count] {
                        if inner.stderr_ring.len() >= STDERR_RING_BYTES {
                            inner.stderr_ring.pop_front();
                        }
                        inner.stderr_ring.push_back(*byte);
                    }
                }
            }
        }
    });
}

fn spawn_reaper(child: Arc<Mutex<Child>>, state: Arc<SessionState>, server: String) {
    std::thread::spawn(move || {
        loop {
            let status = {
                let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
                guard.try_wait()
            };
            match status {
                Ok(Some(exit)) => {
                    state.lock().exit_status = Some(exit.to_string());
                    state.mark_dead(format!("child exited with {exit}"));
                    state.reaped.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(error) => {
                    state.mark_dead(format!("reaper failed for {server}: {error}"));
                    state.reaped.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
    });
}

/// The reader thread: sole consumer of the child's stdout. Routes
/// responses to pending callers, accumulates notifications, and
/// answers server->client requests under the bridge's rules.
#[allow(clippy::too_many_arguments)]
fn spawn_reader(
    mut stdout: impl Read + Send + 'static,
    entry: ServerEntry,
    state: Arc<SessionState>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Arc<PendingMap>,
    retired: Arc<Mutex<std::collections::HashSet<i64>>>,
) {
    std::thread::spawn(move || {
        loop {
            match read_message(&mut stdout, &entry.id) {
                Ok(Some(LspMessage::Response { id, result })) => {
                    let sender = pending
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                    match sender {
                        Some(sender) => {
                            let mapped =
                                result.map_err(|(rpc_code, message)| BridgeError::ServerError {
                                    server: entry.id.clone(),
                                    rpc_code,
                                    message,
                                });
                            let _ = sender.send(mapped);
                        }
                        None => {
                            // A late answer to a request the
                            // bridge minted and retired on
                            // timeout is dropped: the request
                            // was real, only slow (wave-3 cure,
                            // 2026-12-01 — see `retire_id`).
                            let was_retired = retired
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(&id);
                            if was_retired {
                                continue;
                            }
                            // A response id the bridge never minted:
                            // protocol state is unrecoverable (§9.6).
                            let error = BridgeError::MalformedServerTraffic {
                                server: entry.id.clone(),
                                detail: format!("response with unknown id {id}"),
                            };
                            fail_all_pending(&pending, &error);
                            state.mark_dead(error.to_string());
                            break;
                        }
                    }
                }
                Ok(Some(LspMessage::Notification { method, params })) => {
                    handle_notification(&state, &method, &params);
                }
                Ok(Some(LspMessage::Request { id, method, params })) => {
                    handle_server_request(&entry, &state, &stdin, id, &method, &params);
                }
                Ok(None) => {
                    let error = BridgeError::ServerDied {
                        server: entry.id.clone(),
                        detail: "server closed its stdout (EOF)".to_string(),
                    };
                    fail_all_pending(&pending, &error);
                    state.mark_dead(error.to_string());
                    break;
                }
                Err(error) => {
                    fail_all_pending(&pending, &error);
                    state.mark_dead(error.to_string());
                    break;
                }
            }
        }
    });
}

/// Pending-request table shared by a session and its reader thread.
pub type PendingMap = Mutex<HashMap<i64, mpsc::Sender<BridgeResult<serde_json::Value>>>>;

fn fail_all_pending(pending: &Arc<PendingMap>, error: &BridgeError) {
    let senders: Vec<mpsc::Sender<BridgeResult<serde_json::Value>>> = {
        let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
        guard.drain().map(|(_, sender)| sender).collect()
    };
    for sender in senders {
        let _ = sender.send(Err(error.clone()));
    }
}

/// Rebase a root-relative `file://` URI onto the session's
/// workspace root: `file:///src/lib.rs` with root
/// `file:///work/src` becomes `file:///work/src/src/lib.rs`,
/// but only when that file actually exists — a diagnostic for a
/// genuinely external path (a stdlib source, a dependency's
/// checkout) keeps its URI, because the joined candidate does
/// not exist. URIs already under the root, non-file URIs, and
/// undecodable URIs pass through unchanged.
fn rebase_workspace_uri(root_uri: &str, uri: &str) -> String {
    if uri == root_uri || uri.starts_with(&format!("{root_uri}/")) {
        return uri.to_string();
    }
    let (Ok(path), Ok(root_path)) = (
        crate::shaping::uri_to_path(uri),
        crate::shaping::uri_to_path(root_uri),
    ) else {
        return uri.to_string();
    };
    let relative = path.strip_prefix("/").unwrap_or(&path);
    let candidate = root_path.join(relative);
    if candidate.is_file() {
        crate::shaping::path_to_uri(&candidate)
    } else {
        uri.to_string()
    }
}

fn handle_notification(state: &Arc<SessionState>, method: &str, params: &serde_json::Value) {
    match method {
        "textDocument/publishDiagnostics" => {
            let raw_uri = params
                .get("uri")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            // bacon-ls's Bacon backend publishes diagnostics under
            // root-relative URIs (`file:///src/lib.rs` for a file
            // at <root>/src/lib.rs — the locations data carries
            // workspace-relative paths and the server joins them
            // to nothing). Keyed verbatim, those diagnostics never
            // match the document's real URI: scoped reads and any
            // per-file consumer see a silent zero while the error
            // sits in the accumulation under a wrong key (the
            // M-10-class lumen defect, reproduced 2026-12-28 with
            // a planted E0308 in a lumen copy). Rebase onto the
            // session's workspace root when the rebased file
            // exists; leave every other URI untouched.
            let root_uri = state.lock().workspace_root_uri.clone();
            let rebased = rebase_workspace_uri(&root_uri, raw_uri);
            let uri: &str = &rebased;
            let items = params
                .get("diagnostics")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let normalized = diagnostics_from_lsp(uri, &items, DiagnosticChannel::Push);
            let mut inner = state.lock();
            inner.diagnostics.insert(uri.to_string(), normalized);
            inner.diagnostics_generation += 1;
            inner.event_seq += 1;
            let seq = inner.event_seq;
            inner.doc_publish_seq.insert(uri.to_string(), seq);
            inner.last_publish_seq = seq;
        }
        "$/progress" => {
            let token = params
                .get("token")
                .map(|t| match t {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let kind = params
                .get("value")
                .and_then(|v| v.get("kind"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let mut inner = state.lock();
            match kind.as_str() {
                "begin" => {
                    inner.saw_activity = true;
                    inner.progress_tokens.insert(token);
                }
                "end" => {
                    inner.progress_tokens.remove(&token);
                    inner.event_seq += 1;
                    inner.last_progress_end_seq = inner.event_seq;
                    inner.progress_completed += 1;
                }
                _ => {}
            }
        }
        "experimental/serverStatus" => {
            if let Some(quiescent) = params.get("quiescent").and_then(serde_json::Value::as_bool) {
                let mut inner = state.lock();
                inner.server_status_quiescent = Some(quiescent);
                if quiescent {
                    inner.event_seq += 1;
                    inner.last_quiescent_seq = inner.event_seq;
                } else {
                    inner.saw_activity = true;
                }
            }
        }
        _ => {}
    }
}

fn handle_server_request(
    entry: &ServerEntry,
    state: &Arc<SessionState>,
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    id: serde_json::Value,
    method: &str,
    params: &serde_json::Value,
) {
    let reply: serde_json::Value = match method {
        // SPEC §8: always a typed refusal. A server that pushes edits
        // is logged as a protocol violation in the transcript.
        "workspace/applyEdit" => {
            state.record_violation(
                "server pushed workspace/applyEdit; refused (SPEC section 8)".to_string(),
            );
            serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32001, "message": "workspace/applyEdit is refused by the bridge"}
            })
        }
        "workspace/configuration" => {
            let count = params
                .get("items")
                .and_then(serde_json::Value::as_array)
                .map_or(1, Vec::len);
            let value = entry.settings.clone().unwrap_or_else(|| {
                state.record_violation(
                    "workspace/configuration requested but no settings are declared".to_string(),
                );
                serde_json::Value::Null
            });
            let results: Vec<serde_json::Value> = (0..count).map(|_| value.clone()).collect();
            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": results})
        }
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create" => {
            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": null})
        }
        other => {
            state.record_violation(format!("server requested undeclared method {other}"));
            serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("method not supported by the bridge: {other}")}
            })
        }
    };
    let mut guard = stdin.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(writer) = guard.as_mut() {
        let _ = write_message(writer, &entry.id, &reply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wave-3 regression (2026-12-01): the version probe must
    /// run under the entry's own env map, applied over the
    /// scrubbed base — the defect shape was ruby-lsp, whose
    /// stanza isolates its install via GEM_HOME/GEM_PATH while
    /// the cleared-environment probe resolved (and measured) the
    /// system gem instead. The probe double answers `--version`
    /// from an env var only the stanza map carries.
    #[test]
    fn version_probe_applies_entry_env() {
        let dir = std::env::temp_dir().join(format!("theodolite-probe-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("probe-double.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'probe-%s\\n' \"${THEODOLITE_PROBE_MARKER:-unset}\"\n",
        )
        .expect("write probe double");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod probe double");
        }
        let args = vec!["--version".to_string()];
        let mut env = std::collections::BTreeMap::new();
        env.insert("THEODOLITE_PROBE_MARKER".to_string(), "stanza".to_string());
        let with_env = run_version_probe(&script, &args, &env).expect("probe with env");
        assert_eq!(with_env, "probe-stanza");
        let without_env = run_version_probe(&script, &args, &std::collections::BTreeMap::new())
            .expect("probe without env");
        assert_eq!(without_env, "probe-unset");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
