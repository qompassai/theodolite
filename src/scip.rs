//! The SCIP arm (bridge-expansion design): `scip_index` runs
//! the stanza's indexer command at the discovered project root
//! and reads the produced index; `scip_query` answers symbol
//! lookups from the parsed index the same bridge process holds.
//! The index is read by a small hand-rolled protobuf wire
//! reader in this module — no new dependency, and no shelling
//! out to a `scip` CLI the config never named. Field numbers
//! follow the SCIP schema (Index.documents = 2;
//! Document.relative_path = 1, occurrences = 2, symbols = 3;
//! Occurrence.range = 1, symbol = 2, symbol_roles = 3;
//! SymbolInformation.symbol = 1) and are verified against real
//! indexer output in the arm's planted-control gate. Anything
//! malformed is `ArmOutputInvalid` — the reader never guesses.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::ScipEntry;
use crate::errors::{BridgeError, BridgeResult};
use crate::formatter::{ArmRecords, discover_root, pin_version, tail};

/// Poll interval for the runner.
const POLL: Duration = Duration::from_millis(10);
/// Grace for reaping a killed child.
const KILL_REAP_GRACE: Duration = Duration::from_millis(2_000);
/// Combined stdout+stderr capture bound for the indexer's log.
const LOG_CAP_BYTES: usize = 1_048_576;
/// Definition sites one query reports at most.
const MAX_QUERY_DEFINITIONS: usize = 512;
/// The SCIP `SymbolRole` bit for a definition occurrence.
const ROLE_DEFINITION: i64 = 0x1;

/// One occurrence of a symbol in one document.
struct Occurrence {
    start_line: i64,
    start_col: i64,
    symbol: String,
    roles: i64,
}

/// One document of a parsed index.
struct ParsedDocument {
    relative_path: String,
    occurrences: Vec<Occurrence>,
    symbols: Vec<String>,
}

/// A parsed SCIP index, held by the manager for queries.
struct ParsedIndex {
    documents: Vec<ParsedDocument>,
}

/// The counts `scip_index` reports.
pub struct IndexOutcome {
    /// The pinned indexer version the probe actually read.
    pub version: String,
    /// Wall-clock duration of the run.
    pub duration_ms: u64,
    /// The project root the indexer ran at.
    pub project_root: PathBuf,
    /// Documents in the produced index.
    pub documents: usize,
    /// Symbol informations across all documents.
    pub symbols: usize,
    /// Occurrences across all documents.
    pub occurrences: usize,
}

/// One symbol match for `scip_query`.
pub struct SymbolMatch {
    /// The full SCIP symbol string.
    pub symbol: String,
    /// Definition sites: (document path, 0-based line, 0-based
    /// character).
    pub definitions: Vec<(String, u64, u64)>,
}

/// The SCIP manager: version pins, run records, and the parsed
/// indexes this process has produced (queries answer from
/// these, never from a stale file read).
pub struct ScipManager {
    versions: Mutex<HashMap<String, String>>,
    records: ArmRecords,
    indexes: Mutex<HashMap<(String, PathBuf), Arc<ParsedIndex>>>,
    run_counter: AtomicU64,
}

impl ScipManager {
    /// Create an empty manager.
    pub fn new() -> ScipManager {
        ScipManager {
            versions: Mutex::new(HashMap::new()),
            records: ArmRecords::new(),
            indexes: Mutex::new(HashMap::new()),
            run_counter: AtomicU64::new(0),
        }
    }

    /// The pinned version (once probed) and this workspace's run
    /// records for one indexer.
    pub fn status_snapshot(&self, id: &str, workspace: &Path) -> (Option<String>, Vec<Value>) {
        (
            self.versions.lock().unwrap().get(id).cloned(),
            self.records.snapshot(id, workspace),
        )
    }

    /// Run the indexer for the project containing `from_path`
    /// (or the workspace root itself), then parse and hold the
    /// produced index.
    pub fn index(
        &self,
        entry: &ScipEntry,
        workspace: &Path,
        from_path: &Path,
    ) -> BridgeResult<IndexOutcome> {
        let version = pin_version(
            &self.versions,
            "scip",
            &entry.id,
            &entry.binary,
            &entry.version_probe,
            &entry.expect_version,
            &entry.env,
        )?;
        let run_id = self.run_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let started = Instant::now();
        let project_root = discover_root(&entry.root_markers, workspace, from_path);
        let result = self.execute(entry, &project_root, &version);
        self.records.push(
            &entry.id,
            workspace,
            serde_json::json!({
                "run_id": run_id,
                "state": if result.is_ok() { "completed" } else { "failed" },
                "tool_version_actual": version,
                "duration_ms": started.elapsed().as_millis() as u64,
            }),
        );
        result
    }

    fn execute(
        &self,
        entry: &ScipEntry,
        project_root: &Path,
        version: &str,
    ) -> BridgeResult<IndexOutcome> {
        let started = Instant::now();
        let substitute = |element: &str| -> String {
            if element == "{project_root}" {
                project_root.to_string_lossy().into_owned()
            } else {
                element.to_string()
            }
        };
        let argv: Vec<String> = entry.command[1..].iter().map(|e| substitute(e)).collect();
        let mut command = Command::new(&entry.binary);
        command
            .args(&argv)
            .current_dir(project_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();
        if let Some(home) = std::env::var_os("HOME") {
            command.env("HOME", home);
        }
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        command.env("LANG", "C.UTF-8");
        command.env("LC_ALL", "C.UTF-8");
        for (key, value) in &entry.env {
            command.env(key, value);
        }
        let mut child = command.spawn().map_err(|e| BridgeError::ArmUnavailable {
            arm: "scip",
            id: entry.id.clone(),
            detail: format!("spawning indexer {}: {e}", entry.binary.display()),
        })?;
        let child_pid = child.id();
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let total = Arc::new(AtomicUsize::new(0));
        let overflow = Arc::new(AtomicBool::new(false));
        let out_thread = drain_stream(
            child.stdout.take(),
            captured.clone(),
            total.clone(),
            overflow.clone(),
        );
        let err_thread = drain_stream(
            child.stderr.take(),
            captured.clone(),
            total.clone(),
            overflow.clone(),
        );
        let deadline = started + Duration::from_millis(entry.timeout_ms);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        kill_and_reap(&mut child, child_pid);
                        let _ = out_thread.join();
                        let _ = err_thread.join();
                        return Err(BridgeError::ArmTimeout {
                            arm: "scip",
                            id: entry.id.clone(),
                            timeout_ms: entry.timeout_ms,
                        });
                    }
                    std::thread::sleep(POLL);
                }
                Err(e) => {
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(crate::errors::io_error(
                        "waiting on the indexer process",
                        e,
                    ));
                }
            }
        };
        let _ = out_thread.join();
        let _ = err_thread.join();
        let duration_ms = started.elapsed().as_millis() as u64;
        let Some(exit_code) = status.code() else {
            return Err(BridgeError::ArmFailed {
                arm: "scip",
                id: entry.id.clone(),
                detail: format!("indexer process died by signal ({status})"),
            });
        };
        if !entry.exit_codes.contains(&exit_code) {
            let log = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
            return Err(BridgeError::ArmFailed {
                arm: "scip",
                id: entry.id.clone(),
                detail: format!(
                    "indexer exited {exit_code}, outside the stanza's exit_codes {:?}; \
                     output tail: {}",
                    entry.exit_codes,
                    tail(&log, 500)
                ),
            });
        }
        let index_path = project_root.join(&entry.index_file);
        let metadata = std::fs::metadata(&index_path).map_err(|e| {
            BridgeError::ArmOutputInvalid {
                arm: "scip",
                id: entry.id.clone(),
                detail: format!(
                    "indexer exited {exit_code} but {} cannot be stat'ed: {e}",
                    index_path.display()
                ),
            }
        })?;
        if metadata.len() > entry.max_index_bytes {
            return Err(BridgeError::ArmOutputTooLarge {
                arm: "scip",
                id: entry.id.clone(),
                detail: format!(
                    "index is {} bytes, over the max_index_bytes limit of {}",
                    metadata.len(),
                    entry.max_index_bytes
                ),
            });
        }
        let bytes = std::fs::read(&index_path).map_err(|e| {
            crate::errors::io_error("reading the produced index", e)
        })?;
        let parsed = parse_index(&entry.id, &bytes)?;
        let documents = parsed.documents.len();
        let symbols = parsed.documents.iter().map(|d| d.symbols.len()).sum();
        let occurrences = parsed
            .documents
            .iter()
            .map(|d| d.occurrences.len())
            .sum();
        self.indexes.lock().unwrap().insert(
            (entry.id.clone(), project_root.to_path_buf()),
            Arc::new(parsed),
        );
        Ok(IndexOutcome {
            version: version.to_string(),
            duration_ms,
            project_root: project_root.to_path_buf(),
            documents,
            symbols,
            occurrences,
        })
    }

    /// Answer a symbol lookup from the index this process holds
    /// for the project containing `from_path`.
    pub fn query(
        &self,
        entry: &ScipEntry,
        workspace: &Path,
        from_path: &Path,
        needle: &str,
    ) -> BridgeResult<(PathBuf, Vec<SymbolMatch>, bool)> {
        let project_root = discover_root(&entry.root_markers, workspace, from_path);
        let index = self
            .indexes
            .lock()
            .unwrap()
            .get(&(entry.id.clone(), project_root.clone()))
            .cloned()
            .ok_or_else(|| BridgeError::InvalidArgument {
                detail: format!(
                    "no index for {:?} at {} in this bridge process; run scip_index first",
                    entry.id,
                    project_root.display()
                ),
            })?;
        // Candidate symbols: every symbol string (from symbol
        // informations and from occurrences) containing the
        // needle. Definition sites are then gathered across all
        // documents — a symbol is defined where its definition
        // occurrence lives, not where it was declared.
        let mut candidates: Vec<String> = Vec::new();
        for document in &index.documents {
            for symbol in &document.symbols {
                if symbol.contains(needle) && !candidates.contains(symbol) {
                    candidates.push(symbol.clone());
                }
            }
            for occurrence in &document.occurrences {
                if occurrence.symbol.contains(needle) && !candidates.contains(&occurrence.symbol)
                {
                    candidates.push(occurrence.symbol.clone());
                }
            }
        }
        candidates.sort();
        let mut matches: Vec<SymbolMatch> = Vec::new();
        let mut total_definitions = 0usize;
        let mut truncated = false;
        for symbol in candidates {
            let mut definitions: Vec<(String, u64, u64)> = Vec::new();
            for document in &index.documents {
                for occurrence in &document.occurrences {
                    if occurrence.symbol == symbol
                        && occurrence.roles & ROLE_DEFINITION != 0
                        && occurrence.start_line >= 0
                        && occurrence.start_col >= 0
                    {
                        definitions.push((
                            document.relative_path.clone(),
                            occurrence.start_line as u64,
                            occurrence.start_col as u64,
                        ));
                    }
                }
            }
            definitions.sort();
            definitions.dedup();
            total_definitions += definitions.len();
            if total_definitions > MAX_QUERY_DEFINITIONS {
                truncated = true;
                break;
            }
            if !definitions.is_empty() {
                matches.push(SymbolMatch {
                    symbol,
                    definitions,
                });
            }
        }
        Ok((project_root, matches, truncated))
    }
}

/// Drain one child stream into the shared log sink under the cap.
fn drain_stream(
    stream: Option<impl Read + Send + 'static>,
    sink: Arc<Mutex<Vec<u8>>>,
    total: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut stream) = stream else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let seen = total.fetch_add(n, Ordering::SeqCst) + n;
                    if seen > LOG_CAP_BYTES {
                        overflow.store(true, Ordering::SeqCst);
                    } else {
                        sink.lock().unwrap().extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    })
}

/// Kill a child by its recorded PID and reap it within grace.
fn kill_and_reap(child: &mut std::process::Child, pid: u32) {
    debug_assert_eq!(child.id(), pid);
    let _ = child.kill();
    let deadline = Instant::now() + KILL_REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(POLL);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The protobuf wire reader: just enough of the format to walk
// Index → Document → Occurrence / SymbolInformation.
// ---------------------------------------------------------------------------

struct Wire<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Wire<'a> {
    fn new(buf: &'a [u8]) -> Wire<'a> {
        Wire { buf, pos: 0 }
    }

    fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value: u64 = 0;
        let mut shift = 0;
        loop {
            let byte = *self.buf.get(self.pos)?;
            self.pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
    }

    fn tag(&mut self) -> Option<(u64, u64)> {
        let value = self.varint()?;
        Some((value >> 3, value & 7))
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let slice = self.buf.get(self.pos..self.pos + count)?;
        self.pos += count;
        Some(slice)
    }

    fn length_delimited(&mut self) -> Option<&'a [u8]> {
        let length = self.varint()? as usize;
        self.take(length)
    }

    fn skip(&mut self, wire_type: u64) -> Option<()> {
        match wire_type {
            0 => {
                self.varint()?;
            }
            1 => {
                self.take(8)?;
            }
            2 => {
                self.length_delimited()?;
            }
            5 => {
                self.take(4)?;
            }
            _ => return None,
        }
        Some(())
    }
}

fn invalid(id: &str, detail: String) -> BridgeError {
    BridgeError::ArmOutputInvalid {
        arm: "scip",
        id: id.to_string(),
        detail,
    }
}

/// Parse a whole `index.scip` payload.
fn parse_index(id: &str, bytes: &[u8]) -> BridgeResult<ParsedIndex> {
    let mut wire = Wire::new(bytes);
    let mut documents = Vec::new();
    while !wire.done() {
        let (field, wire_type) = wire
            .tag()
            .ok_or_else(|| invalid(id, "truncated tag in Index".to_string()))?;
        match (field, wire_type) {
            (2, 2) => {
                let payload = wire
                    .length_delimited()
                    .ok_or_else(|| invalid(id, "truncated Document".to_string()))?;
                documents.push(parse_document(id, payload)?);
            }
            _ => {
                wire.skip(wire_type)
                    .ok_or_else(|| invalid(id, "unskippable field in Index".to_string()))?;
            }
        }
    }
    Ok(ParsedIndex { documents })
}

fn parse_document(id: &str, bytes: &[u8]) -> BridgeResult<ParsedDocument> {
    let mut wire = Wire::new(bytes);
    let mut document = ParsedDocument {
        relative_path: String::new(),
        occurrences: Vec::new(),
        symbols: Vec::new(),
    };
    while !wire.done() {
        let (field, wire_type) = wire
            .tag()
            .ok_or_else(|| invalid(id, "truncated tag in Document".to_string()))?;
        match (field, wire_type) {
            (1, 2) => {
                let raw = wire
                    .length_delimited()
                    .ok_or_else(|| invalid(id, "truncated relative_path".to_string()))?;
                document.relative_path = String::from_utf8_lossy(raw).into_owned();
            }
            (2, 2) => {
                let payload = wire
                    .length_delimited()
                    .ok_or_else(|| invalid(id, "truncated Occurrence".to_string()))?;
                document.occurrences.push(parse_occurrence(id, payload)?);
            }
            (3, 2) => {
                let payload = wire.length_delimited().ok_or_else(|| {
                    invalid(id, "truncated SymbolInformation".to_string())
                })?;
                document.symbols.push(parse_symbol_information(id, payload)?);
            }
            _ => {
                wire.skip(wire_type)
                    .ok_or_else(|| invalid(id, "unskippable field in Document".to_string()))?;
            }
        }
    }
    Ok(document)
}

fn parse_occurrence(id: &str, bytes: &[u8]) -> BridgeResult<Occurrence> {
    let mut wire = Wire::new(bytes);
    let mut range: Vec<i64> = Vec::new();
    let mut symbol = String::new();
    let mut roles: i64 = 0;
    while !wire.done() {
        let (field, wire_type) = wire
            .tag()
            .ok_or_else(|| invalid(id, "truncated tag in Occurrence".to_string()))?;
        match (field, wire_type) {
            (1, 2) => {
                // Packed repeated int32.
                let payload = wire
                    .length_delimited()
                    .ok_or_else(|| invalid(id, "truncated Occurrence.range".to_string()))?;
                let mut inner = Wire::new(payload);
                while !inner.done() {
                    let value = inner
                        .varint()
                        .ok_or_else(|| invalid(id, "truncated range varint".to_string()))?;
                    range.push(value as u32 as i32 as i64);
                }
            }
            (1, 0) => {
                let value = wire
                    .varint()
                    .ok_or_else(|| invalid(id, "truncated range value".to_string()))?;
                range.push(value as u32 as i32 as i64);
            }
            (2, 2) => {
                let raw = wire
                    .length_delimited()
                    .ok_or_else(|| invalid(id, "truncated Occurrence.symbol".to_string()))?;
                symbol = String::from_utf8_lossy(raw).into_owned();
            }
            (3, 0) => {
                let value = wire
                    .varint()
                    .ok_or_else(|| invalid(id, "truncated symbol_roles".to_string()))?;
                roles = value as u32 as i32 as i64;
            }
            _ => {
                wire.skip(wire_type).ok_or_else(|| {
                    invalid(id, "unskippable field in Occurrence".to_string())
                })?;
            }
        }
    }
    if range.len() < 2 {
        return Err(invalid(
            id,
            "Occurrence.range carries fewer than two values".to_string(),
        ));
    }
    Ok(Occurrence {
        start_line: range[0],
        start_col: range[1],
        symbol,
        roles,
    })
}

fn parse_symbol_information(id: &str, bytes: &[u8]) -> BridgeResult<String> {
    let mut wire = Wire::new(bytes);
    let mut symbol = String::new();
    while !wire.done() {
        let (field, wire_type) = wire.tag().ok_or_else(|| {
            invalid(id, "truncated tag in SymbolInformation".to_string())
        })?;
        match (field, wire_type) {
            (1, 2) => {
                let raw = wire.length_delimited().ok_or_else(|| {
                    invalid(id, "truncated SymbolInformation.symbol".to_string())
                })?;
                symbol = String::from_utf8_lossy(raw).into_owned();
            }
            _ => {
                wire.skip(wire_type).ok_or_else(|| {
                    invalid(id, "unskippable field in SymbolInformation".to_string())
                })?;
            }
        }
    }
    Ok(symbol)
}

/// Test-only access to the index parser (the planted-control
/// unit tests build a wire payload with the encoder below).
#[cfg(test)]
pub(crate) fn parse_index_for_test(id: &str, bytes: &[u8]) -> BridgeResult<(usize, usize, usize)> {
    let parsed = parse_index(id, bytes)?;
    Ok((
        parsed.documents.len(),
        parsed.documents.iter().map(|d| d.symbols.len()).sum(),
        parsed.documents.iter().map(|d| d.occurrences.len()).sum(),
    ))
}
