//! The formatter arm (bridge-expansion design): one-shot direct
//! execs in the checker runner's discipline — scrubbed
//! environment, writer/drain threads under byte caps, deadline
//! kills by PID, version pinning through the one probe
//! implementation — returning the formatted document as data.
//! The bridge never writes the caller's file: `format_document`
//! hands back text plus both hashes, and applying it is the
//! caller's act. Two modes, both from diver's formatter
//! definitions: `stdin` (bytes in, formatted text on stdout) and
//! `tempfile` (the bridge writes a temp copy, the tool formats
//! it, the result is stdout or the rewritten copy).

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{FormatterEntry, FormatterMode, FormatterOutput, sha256_hex};
use crate::errors::{BridgeError, BridgeResult};
use crate::session::{VersionProbeFailure, run_version_probe};

/// Poll interval for the runner, matching the checker arm's.
const POLL: Duration = Duration::from_millis(10);
/// Grace for reaping a killed child.
const KILL_REAP_GRACE: Duration = Duration::from_millis(2_000);

/// Pin an arm entry's version through the shared probe, with a
/// per-manager cache. The one probe implementation serves every
/// arm; only the error type differs (the `Arm*` family here, the
/// checker family in the checker manager). Probe failures are
/// not cached.
pub(crate) fn pin_version(
    cache: &Mutex<HashMap<String, String>>,
    arm: &'static str,
    id: &str,
    binary: &Path,
    version_probe: &[String],
    expect_version: &str,
    env: &BTreeMap<String, String>,
) -> BridgeResult<String> {
    if let Some(version) = cache.lock().unwrap().get(id) {
        return Ok(version.clone());
    }
    let actual = run_version_probe(binary, version_probe, env).map_err(|failure| {
        let detail = match failure {
            VersionProbeFailure::Io(detail) => detail,
            VersionProbeFailure::Timeout => "version probe exceeded its deadline".to_string(),
            VersionProbeFailure::NonZeroExit(status) => {
                format!("version probe exited with {status}")
            }
            VersionProbeFailure::OutputTooLarge => {
                "version probe output exceeds its byte cap".to_string()
            }
        };
        BridgeError::ArmUnavailable {
            arm,
            id: id.to_string(),
            detail,
        }
    })?;
    if actual != expect_version {
        return Err(BridgeError::ArmVersionMismatch {
            arm,
            id: id.to_string(),
            expected: expect_version.to_string(),
            actual,
        });
    }
    cache
        .lock()
        .unwrap()
        .insert(id.to_string(), actual.clone());
    Ok(actual)
}

/// Run records an arm manager keeps for `session_status`: the
/// transcript of what actually ran, newest last, bounded.
pub(crate) struct ArmRecords {
    entries: Mutex<Vec<(String, PathBuf, Value)>>,
}

impl ArmRecords {
    pub(crate) fn new() -> ArmRecords {
        ArmRecords {
            entries: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn push(&self, id: &str, workspace: &Path, record: Value) {
        let mut entries = self.entries.lock().unwrap();
        entries.push((id.to_string(), workspace.to_path_buf(), record));
        if entries.len() > 128 {
            let excess = entries.len() - 128;
            entries.drain(..excess);
        }
    }

    pub(crate) fn snapshot(&self, id: &str, workspace: &Path) -> Vec<Value> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(entry_id, root, _)| entry_id == id && root == workspace)
            .map(|(_, _, record)| record.clone())
            .collect()
    }
}

/// The project-root walk, shared shape with the checker arm's
/// (which is typed to `CheckerEntry`): walk up from the file's
/// directory to the workspace root; the first directory holding
/// any marker wins; otherwise the workspace root.
pub(crate) fn discover_root(markers: &[String], workspace: &Path, target: &Path) -> PathBuf {
    let mut dir = target.parent().map(Path::to_path_buf);
    while let Some(current) = dir {
        if markers.iter().any(|marker| current.join(marker).exists()) {
            return current;
        }
        if current == workspace || !current.starts_with(workspace) {
            return workspace.to_path_buf();
        }
        dir = current.parent().map(Path::to_path_buf);
    }
    workspace.to_path_buf()
}

/// One completed formatter run's result.
pub struct FormatOutcome {
    /// The formatted document.
    pub text: String,
    /// Whether the output differs from the input bytes.
    pub changed: bool,
    /// The tool's exit code (always in the stanza's set).
    pub exit_code: i32,
    /// The pinned tool version the probe actually read.
    pub version: String,
    /// Wall-clock duration of the run.
    pub duration_ms: u64,
}

/// The formatter manager: version pins plus run records. Runs
/// are stateless one-shots; there is no per-document state.
pub struct FormatterManager {
    versions: Mutex<HashMap<String, String>>,
    records: ArmRecords,
    run_counter: AtomicU64,
}

impl FormatterManager {
    /// Create an empty manager.
    pub fn new() -> FormatterManager {
        FormatterManager {
            versions: Mutex::new(HashMap::new()),
            records: ArmRecords::new(),
            run_counter: AtomicU64::new(0),
        }
    }

    /// The pinned version (once probed) and this workspace's run
    /// records for one formatter.
    pub fn status_snapshot(&self, id: &str, workspace: &Path) -> (Option<String>, Vec<Value>) {
        (
            self.versions.lock().unwrap().get(id).cloned(),
            self.records.snapshot(id, workspace),
        )
    }

    /// Format one document's exact bytes with one formatter.
    pub fn format(
        &self,
        entry: &FormatterEntry,
        workspace: &Path,
        target: &Path,
        bytes: &[u8],
    ) -> BridgeResult<FormatOutcome> {
        if bytes.len() as u64 > entry.max_input_bytes {
            return Err(BridgeError::ArmInputTooLarge {
                arm: "formatter",
                id: entry.id.clone(),
                size: bytes.len() as u64,
                limit: entry.max_input_bytes,
            });
        }
        let version = pin_version(
            &self.versions,
            "formatter",
            &entry.id,
            &entry.binary,
            &entry.version_probe,
            &entry.expect_version,
            &entry.env,
        )?;
        let run_id = self.run_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let started = Instant::now();
        let result = self.execute(entry, workspace, target, bytes, &version);
        let duration_ms = started.elapsed().as_millis() as u64;
        let (state, exit_code) = match &result {
            Ok(outcome) => ("completed", Some(outcome.exit_code)),
            Err(_) => ("failed", None),
        };
        self.records.push(
            &entry.id,
            workspace,
            serde_json::json!({
                "run_id": run_id,
                "state": state,
                "exit_code": exit_code,
                "input_sha256": sha256_hex(bytes),
                "tool_version_actual": version,
                "duration_ms": duration_ms,
            }),
        );
        result
    }

    fn execute(
        &self,
        entry: &FormatterEntry,
        workspace: &Path,
        target: &Path,
        bytes: &[u8],
        version: &str,
    ) -> BridgeResult<FormatOutcome> {
        let project_root = discover_root(&entry.root_markers, workspace, target);
        // Tempfile mode works on a bridge-owned copy; the caller's
        // file is never the tool's target.
        static RUN_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
        let temp_dir = std::env::temp_dir().join(format!(
            "theodolite-formatter-run-{}-{}",
            std::process::id(),
            RUN_DIR_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let finish = |result: BridgeResult<FormatOutcome>| {
            let _ = std::fs::remove_dir_all(&temp_dir);
            result
        };
        let effective_path: PathBuf = match entry.mode {
            FormatterMode::Stdin => target.to_path_buf(),
            FormatterMode::Tempfile => {
                std::fs::create_dir_all(&temp_dir).map_err(|e| {
                    crate::errors::io_error("creating the formatter run directory", e)
                })?;
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "document".to_string());
                let copy = temp_dir.join(name);
                std::fs::write(&copy, bytes).map_err(|e| {
                    crate::errors::io_error("writing the formatter temp copy", e)
                })?;
                copy
            }
        };
        let ext = target
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path_text = effective_path.to_string_lossy().into_owned();
        let file_dir = effective_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let root_text = project_root.to_string_lossy().into_owned();
        let substitute = |element: &str| -> String {
            for (placeholder, value) in [
                ("{path}", path_text.as_str()),
                ("{file_dir}", file_dir.as_str()),
                ("{project_root}", root_text.as_str()),
                ("{ext}", ext.as_str()),
            ] {
                if element == placeholder {
                    return value.to_string();
                }
                if let Some(prefix) = element.strip_suffix(placeholder) {
                    if !prefix.is_empty() && !prefix.contains('{') && !prefix.contains('}') {
                        return format!("{prefix}{value}");
                    }
                }
            }
            element.to_string()
        };
        let argv: Vec<String> = entry.command[1..].iter().map(|e| substitute(e)).collect();
        let mut command = Command::new(&entry.binary);
        command
            .args(&argv)
            .current_dir(&project_root)
            .stdin(Stdio::piped())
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
        let started = Instant::now();
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                return finish(Err(BridgeError::ArmUnavailable {
                    arm: "formatter",
                    id: entry.id.clone(),
                    detail: format!("spawning formatter {}: {e}", entry.binary.display()),
                }));
            }
        };
        let child_pid = child.id();
        let mut stdin = child.stdin.take().expect("formatter stdin is piped");
        let input: Vec<u8> = match entry.mode {
            FormatterMode::Stdin => bytes.to_vec(),
            FormatterMode::Tempfile => Vec::new(),
        };
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
            let _ = stdin.flush();
        });
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let captured_err = Arc::new(Mutex::new(Vec::<u8>::new()));
        let total = Arc::new(AtomicUsize::new(0));
        let overflow = Arc::new(AtomicBool::new(false));
        let cap = entry.max_output_bytes as usize;
        let out_thread = drain_stream(
            child.stdout.take(),
            captured.clone(),
            total.clone(),
            overflow.clone(),
            cap,
        );
        let err_thread = drain_stream(
            child.stderr.take(),
            captured_err.clone(),
            total.clone(),
            overflow.clone(),
            cap,
        );
        let deadline = started + Duration::from_millis(entry.timeout_ms);
        let status = loop {
            if overflow.load(Ordering::SeqCst) {
                kill_and_reap(&mut child, child_pid);
                let _ = writer.join();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return finish(Err(BridgeError::ArmOutputTooLarge {
                    arm: "formatter",
                    id: entry.id.clone(),
                    detail: format!(
                        "formatter output exceeded the max_output_bytes limit of {}; \
                         the run was killed at the cap",
                        entry.max_output_bytes
                    ),
                }));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        kill_and_reap(&mut child, child_pid);
                        let _ = writer.join();
                        let _ = out_thread.join();
                        let _ = err_thread.join();
                        return finish(Err(BridgeError::ArmTimeout {
                            arm: "formatter",
                            id: entry.id.clone(),
                            timeout_ms: entry.timeout_ms,
                        }));
                    }
                    std::thread::sleep(POLL);
                }
                Err(e) => {
                    let _ = writer.join();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return finish(Err(crate::errors::io_error(
                        "waiting on the formatter process",
                        e,
                    )));
                }
            }
        };
        let _ = writer.join();
        let _ = out_thread.join();
        let _ = err_thread.join();
        let duration_ms = started.elapsed().as_millis() as u64;
        let Some(exit_code) = status.code() else {
            return finish(Err(BridgeError::ArmFailed {
                arm: "formatter",
                id: entry.id.clone(),
                detail: format!("formatter process died by signal ({status})"),
            }));
        };
        let stderr_text = String::from_utf8_lossy(&captured_err.lock().unwrap()).into_owned();
        if !entry.exit_codes.contains(&exit_code) {
            return finish(Err(BridgeError::ArmFailed {
                arm: "formatter",
                id: entry.id.clone(),
                detail: format!(
                    "formatter exited {exit_code}, outside the stanza's exit_codes {:?}; \
                     stderr tail: {}",
                    entry.exit_codes,
                    tail(&stderr_text, 500)
                ),
            }));
        }
        let output_bytes: Vec<u8> = match (entry.mode, entry.output) {
            (_, FormatterOutput::Stdout) | (FormatterMode::Stdin, _) => {
                captured.lock().unwrap().clone()
            }
            (FormatterMode::Tempfile, FormatterOutput::File) => {
                let metadata = std::fs::metadata(&effective_path).map_err(|e| {
                    crate::errors::io_error("statting the formatted temp copy", e)
                })?;
                if metadata.len() > entry.max_output_bytes {
                    return finish(Err(BridgeError::ArmOutputTooLarge {
                        arm: "formatter",
                        id: entry.id.clone(),
                        detail: format!(
                            "formatted file is {} bytes, over the max_output_bytes \
                             limit of {}",
                            metadata.len(),
                            entry.max_output_bytes
                        ),
                    }));
                }
                std::fs::read(&effective_path).map_err(|e| {
                    crate::errors::io_error("reading the formatted temp copy", e)
                })?
            }
        };
        let text = String::from_utf8(output_bytes).map_err(|_| BridgeError::ArmOutputInvalid {
            arm: "formatter",
            id: entry.id.clone(),
            detail: "formatter output is not valid UTF-8".to_string(),
        })?;
        if text.is_empty() && !bytes.is_empty() && !entry.allow_empty {
            return finish(Err(BridgeError::ArmOutputInvalid {
                arm: "formatter",
                id: entry.id.clone(),
                detail: "formatter returned empty output for non-empty input; the \
                         stanza does not declare allow_empty"
                    .to_string(),
            }));
        }
        let changed = text.as_bytes() != bytes;
        finish(Ok(FormatOutcome {
            text,
            changed,
            exit_code,
            version: version.to_string(),
            duration_ms,
        }))
    }
}

/// Drain one child stream into `sink` under the run's combined
/// output cap (the checker arm's discipline, duplicated because
/// that copy is private to its module).
fn drain_stream(
    stream: Option<impl Read + Send + 'static>,
    sink: Arc<Mutex<Vec<u8>>>,
    total: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
    cap: usize,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut stream) = stream else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let seen = total.fetch_add(n, Ordering::SeqCst) + n;
                    if seen > cap {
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

/// The last `max` characters of a text, for failure details.
pub(crate) fn tail(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    chars[chars.len() - max..].iter().collect()
}
