//! The DAP arm (bridge-expansion design): a bounded, scripted
//! debug run — the DAP analogue of a checker run, not an
//! interactive session. One `dap_run` spawns the adapter,
//! initializes, launches or attaches the caller's configuration
//! (diver's configuration shape), sets the caller's breakpoints,
//! completes configuration, waits for the first `stopped` event,
//! reads the stopped state (threads, top frame, scopes,
//! variables) as data, and disconnects with
//! `terminateDebuggee: true`. Interactive stepping is out of
//! scope by design and named so in the account.
//!
//! Transport: stdio, or TCP for server-type adapters (diver's
//! `dlv` shape) — the bridge binds an ephemeral localhost port,
//! substitutes `{port}`, spawns, and connects. Framing is the
//! DAP base protocol (`Content-Length` headers, 16 MiB frame
//! cap, as for LSP). Adapter→client requests are answered
//! `success: false` from a closed set — a scripted run services
//! no reverse requests. Frames are parsed on a reader thread and
//! the orchestration waits with the run's single deadline, so a
//! silent or hung adapter is a typed timeout, never a hang.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{DapEntry, DapTransport};
use crate::errors::{BridgeError, BridgeResult};
use crate::formatter::{ArmRecords, pin_version};

/// Frame cap, matching the LSP arm's.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// How many variables one run reports at most.
const MAX_VARIABLES: usize = 256;
/// Stack frames requested for the stopped thread.
const STACK_LEVELS: u64 = 20;

/// One stopped frame, as data.
pub struct DapFrame {
    /// The adapter's frame id.
    pub id: u64,
    /// The frame's display name (function).
    pub name: String,
    /// Source path, when the adapter names one.
    pub source_path: Option<String>,
    /// 1-based line, as the adapter reports it.
    pub line: u64,
    /// 1-based column, as the adapter reports it.
    pub column: u64,
}

/// One variable in the top frame's first scope, as data.
pub struct DapVariable {
    /// Variable name.
    pub name: String,
    /// Rendered value.
    pub value: String,
    /// Type, when the adapter reports one.
    pub type_name: Option<String>,
}

/// One completed scripted run's stopped state.
pub struct DapOutcome {
    /// The pinned adapter version the probe actually read.
    pub version: String,
    /// Wall-clock duration of the run.
    pub duration_ms: u64,
    /// The `stopped` event's reason (e.g. `breakpoint`).
    pub stopped_reason: String,
    /// The stopped thread's id.
    pub thread_id: Option<u64>,
    /// The top stack frame, when the adapter reports one.
    pub frame: Option<DapFrame>,
    /// Variables of the top frame's first scope.
    pub variables: Vec<DapVariable>,
    /// Event names in arrival order (the run's transcript).
    pub events: Vec<String>,
}

/// Why a protocol read failed, before mapping to the arm errors.
enum ProtoError {
    /// The adapter closed the connection.
    Eof,
    /// Bytes that are not the DAP base protocol.
    Invalid(String),
    /// The run's deadline passed.
    Timeout,
}

/// The DAP manager: version pins plus run records.
pub struct DapManager {
    versions: Mutex<HashMap<String, String>>,
    records: ArmRecords,
    run_counter: AtomicU64,
}

impl DapManager {
    /// Create an empty manager.
    pub fn new() -> DapManager {
        DapManager {
            versions: Mutex::new(HashMap::new()),
            records: ArmRecords::new(),
            run_counter: AtomicU64::new(0),
        }
    }

    /// The pinned version (once probed) and this workspace's run
    /// records for one adapter.
    pub fn status_snapshot(&self, id: &str, workspace: &Path) -> (Option<String>, Vec<Value>) {
        (
            self.versions.lock().unwrap().get(id).cloned(),
            self.records.snapshot(id, workspace),
        )
    }

    /// Run one scripted debug session to its first stop.
    /// `breakpoints` pairs source paths with 1-based lines.
    pub fn run(
        &self,
        entry: &DapEntry,
        workspace: &Path,
        configuration: &Value,
        breakpoints: &[(PathBuf, Vec<u64>)],
    ) -> BridgeResult<DapOutcome> {
        let version = pin_version(
            &self.versions,
            "dap",
            &entry.id,
            &entry.binary,
            &entry.version_probe,
            &entry.expect_version,
            &entry.env,
        )?;
        let run_id = self.run_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let started = Instant::now();
        let result = run_session(entry, workspace, configuration, breakpoints, &version);
        let duration_ms = started.elapsed().as_millis() as u64;
        self.records.push(
            &entry.id,
            workspace,
            json!({
                "run_id": run_id,
                "state": if result.is_ok() { "completed" } else { "failed" },
                "tool_version_actual": version,
                "duration_ms": duration_ms,
            }),
        );
        result
    }
}

fn arm_invalid(entry: &DapEntry, detail: String) -> BridgeError {
    BridgeError::ArmOutputInvalid {
        arm: "dap",
        id: entry.id.clone(),
        detail,
    }
}

fn arm_failed(entry: &DapEntry, detail: String) -> BridgeError {
    BridgeError::ArmFailed {
        arm: "dap",
        id: entry.id.clone(),
        detail,
    }
}

/// Read DAP frames off `reader` and forward them over the
/// channel; a parse failure forwards one terminal `Invalid`.
fn spawn_frame_reader(
    reader: impl Read + Send + 'static,
) -> mpsc::Receiver<Result<Value, ProtoError>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffered = BufReader::new(reader);
        loop {
            match read_frame(&mut buffered) {
                Ok(Some(value)) => {
                    if tx.send(Ok(value)).is_err() {
                        return;
                    }
                }
                Ok(None) => {
                    let _ = tx.send(Err(ProtoError::Eof));
                    return;
                }
                Err(detail) => {
                    let _ = tx.send(Err(ProtoError::Invalid(detail)));
                    return;
                }
            }
        }
    });
    rx
}

/// Read one `Content-Length`-framed message. `Ok(None)` is a
/// clean EOF at a frame boundary.
fn read_frame(reader: &mut impl BufRead) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("reading a DAP header: {e}"))?;
        if read == 0 {
            return Ok(None);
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
    let length = content_length.ok_or("DAP frame without a Content-Length header")?;
    if length > MAX_FRAME_BYTES {
        return Err(format!(
            "DAP frame of {length} bytes exceeds the {MAX_FRAME_BYTES}-byte cap"
        ));
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .map_err(|e| format!("reading a DAP frame body: {e}"))?;
    let value: Value =
        serde_json::from_slice(&body).map_err(|e| format!("DAP frame is not JSON: {e}"))?;
    Ok(Some(value))
}

/// The scripted client: one writer, one frame channel, a buffer
/// of events seen while waiting for responses.
struct Client {
    writer: Box<dyn Write + Send>,
    frames: mpsc::Receiver<Result<Value, ProtoError>>,
    seq: u64,
    events: Vec<(String, Value)>,
    event_names: Vec<String>,
    /// Requests sent without awaiting their response (the
    /// launch/attach class: gdb-class adapters answer launch only
    /// after configurationDone). Responses are captured as they
    /// pass in `next_message` and checked by `await_deferred`.
    deferred_pending: Vec<u64>,
    deferred_done: HashMap<u64, (bool, Value, String)>,
}

impl Client {
    fn send(&mut self, value: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(value).map_err(|e| format!("encoding DAP: {e}"))?;
        write!(self.writer, "Content-Length: {}\r\n\r\n", body.len())
            .map_err(|e| format!("writing a DAP header: {e}"))?;
        self.writer
            .write_all(&body)
            .map_err(|e| format!("writing a DAP frame: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("flushing DAP output: {e}"))
    }

    /// Receive the next message before `deadline`, recording
    /// events as they pass.
    fn next_message(&mut self, deadline: Instant) -> Result<Value, ProtoError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ProtoError::Timeout);
        }
        match self.frames.recv_timeout(remaining) {
            Ok(Ok(value)) => {
                if value.get("type").and_then(Value::as_str) == Some("response") {
                    if let Some(request_seq) =
                        value.get("request_seq").and_then(Value::as_u64)
                    {
                        if let Some(index) =
                            self.deferred_pending.iter().position(|s| *s == request_seq)
                        {
                            self.deferred_pending.remove(index);
                            let success =
                                value.get("success").and_then(Value::as_bool) == Some(true);
                            let detail = value
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("adapter refused the request")
                                .to_string();
                            let body =
                                value.get("body").cloned().unwrap_or(Value::Null);
                            self.deferred_done.insert(request_seq, (success, body, detail));
                        }
                    }
                }
                if value.get("type").and_then(Value::as_str) == Some("event") {
                    let name = value
                        .get("event")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.event_names.push(name.clone());
                    self.events
                        .push((name, value.get("body").cloned().unwrap_or(Value::Null)));
                }
                Ok(value)
            }
            Ok(Err(error)) => Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ProtoError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProtoError::Eof),
        }
    }

    /// Send one request and wait for its response, answering
    /// adapter→client requests from the closed refusal set and
    /// buffering events meanwhile. Returns the response body.
    fn request(
        &mut self,
        entry: &DapEntry,
        command: &str,
        arguments: Value,
        deadline: Instant,
    ) -> BridgeResult<Value> {
        self.seq += 1;
        let seq = self.seq;
        self.send(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }))
        .map_err(|detail| arm_failed(entry, detail))?;
        loop {
            let message = self.next_message(deadline).map_err(|e| match e {
                ProtoError::Timeout => BridgeError::ArmTimeout {
                    arm: "dap",
                    id: entry.id.clone(),
                    timeout_ms: entry.timeout_ms,
                },
                ProtoError::Eof => arm_failed(
                    entry,
                    format!("adapter closed the connection during {command:?}"),
                ),
                ProtoError::Invalid(detail) => arm_invalid(entry, detail),
            })?;
            match message.get("type").and_then(Value::as_str) {
                Some("response") => {
                    if message.get("request_seq").and_then(Value::as_u64) == Some(seq) {
                        if message.get("success").and_then(Value::as_bool) == Some(true) {
                            return Ok(message
                                .get("body")
                                .cloned()
                                .unwrap_or(Value::Null));
                        }
                        let detail = message
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("adapter refused the request")
                            .to_string();
                        return Err(arm_failed(
                            entry,
                            format!("{command} request failed: {detail}"),
                        ));
                    }
                }
                Some("request") => {
                    // Adapter→client reverse requests: the closed
                    // set — a scripted run services none of them.
                    let their_seq = message.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    let their_command = message
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.seq += 1;
                    let _ = self.send(&json!({
                        "seq": self.seq,
                        "type": "response",
                        "request_seq": their_seq,
                        "success": false,
                        "command": their_command,
                        "message": "theodolite's scripted DAP runs service no reverse requests",
                    }));
                }
                _ => {}
            }
        }
    }

    /// Send one request without awaiting its response, for the
    /// adapters that defer the launch/attach response until
    /// after configurationDone. Returns the request's seq.
    fn send_deferred(
        &mut self,
        entry: &DapEntry,
        command: &str,
        arguments: Value,
    ) -> BridgeResult<u64> {
        self.seq += 1;
        let seq = self.seq;
        self.send(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }))
        .map_err(|detail| arm_failed(entry, detail))?;
        self.deferred_pending.push(seq);
        Ok(seq)
    }

    /// Collect a deferred request's response, consuming messages
    /// (events stay buffered) until it arrives or the deadline
    /// passes. A failure response fails the run by name.
    fn await_deferred(
        &mut self,
        entry: &DapEntry,
        command: &str,
        seq: u64,
        deadline: Instant,
    ) -> BridgeResult<Value> {
        loop {
            if let Some((success, body, detail)) = self.deferred_done.remove(&seq) {
                if success {
                    return Ok(body);
                }
                return Err(arm_failed(
                    entry,
                    format!("{command} request failed: {detail}"),
                ));
            }
            self.next_message(deadline).map_err(|e| match e {
                ProtoError::Timeout => BridgeError::ArmTimeout {
                    arm: "dap",
                    id: entry.id.clone(),
                    timeout_ms: entry.timeout_ms,
                },
                ProtoError::Eof => arm_failed(
                    entry,
                    format!("adapter closed the connection during {command:?}"),
                ),
                ProtoError::Invalid(detail) => arm_invalid(entry, detail),
            })?;
        }
    }

    /// Wait for one event by name (buffered events count).
    fn wait_event(
        &mut self,
        entry: &DapEntry,
        name: &str,
        deadline: Instant,
    ) -> BridgeResult<Value> {
        if let Some(index) = self.events.iter().position(|(seen, _)| seen == name) {
            let (_, body) = self.events.remove(index);
            return Ok(body);
        }
        loop {
            let before = self.events.len();
            let message = self.next_message(deadline).map_err(|e| match e {
                ProtoError::Timeout => BridgeError::ArmTimeout {
                    arm: "dap",
                    id: entry.id.clone(),
                    timeout_ms: entry.timeout_ms,
                },
                ProtoError::Eof => arm_failed(
                    entry,
                    format!("adapter closed the connection before a {name:?} event"),
                ),
                ProtoError::Invalid(detail) => arm_invalid(entry, detail),
            })?;
            let _ = message;
            if self.events.len() > before {
                if let Some(index) = self.events.iter().position(|(seen, _)| seen == name) {
                    let (_, body) = self.events.remove(index);
                    return Ok(body);
                }
            }
        }
    }
}

/// The whole scripted run, from spawn to disconnect.
fn run_session(
    entry: &DapEntry,
    workspace: &Path,
    configuration: &Value,
    breakpoints: &[(PathBuf, Vec<u64>)],
    version: &str,
) -> BridgeResult<DapOutcome> {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(entry.timeout_ms);
    let request_kind = configuration
        .get("request")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if request_kind != "launch" && request_kind != "attach" {
        return Err(BridgeError::InvalidArgument {
            detail: format!(
                "dap configuration's \"request\" must be \"launch\" or \"attach\", \
                 got {request_kind:?}"
            ),
        });
    }
    // Spawn per transport, ending with a connected channel.
    let mut child: Option<std::process::Child>;
    let (frames, writer): (mpsc::Receiver<Result<Value, ProtoError>>, Box<dyn Write + Send>) =
        match entry.transport {
            DapTransport::Stdio => {
                let mut command = Command::new(&entry.binary);
                command
                    .args(&entry.args)
                    .current_dir(workspace)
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
                let mut spawned = command.spawn().map_err(|e| {
                    BridgeError::ArmUnavailable {
                        arm: "dap",
                        id: entry.id.clone(),
                        detail: format!(
                            "spawning adapter {}: {e}",
                            entry.binary.display()
                        ),
                    }
                })?;
                let stdout = spawned.stdout.take().expect("adapter stdout is piped");
                let stdin = spawned.stdin.take().expect("adapter stdin is piped");
                if let Some(stderr) = spawned.stderr.take() {
                    drain_sink(stderr);
                }
                child = Some(spawned);
                (spawn_frame_reader(stdout), Box::new(stdin))
            }
            DapTransport::Tcp => {
                // Server-type adapters (codelldb, dlv dap) LISTEN
                // on the port they are given; the bridge is the
                // client. Pick a free port by binding and closing
                // (the standard small race), spawn the adapter
                // with `{port}` substituted, then connect until
                // the adapter is listening or the deadline passes.
                // (The first cut had the bridge listening and the
                // adapter connecting — backwards, proven by both
                // TCP adapters timing out while the stdio three
                // passed, 2026-12-28.)
                let port = {
                    let probe = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| {
                        crate::errors::io_error("reserving an adapter port", e)
                    })?;
                    let port = probe
                        .local_addr()
                        .map_err(|e| crate::errors::io_error("reading the reserved port", e))?
                        .port();
                    drop(probe);
                    port
                };
                let args: Vec<String> = entry
                    .args
                    .iter()
                    .map(|arg| {
                        if arg == "{port}" {
                            port.to_string()
                        } else {
                            arg.clone()
                        }
                    })
                    .collect();
                let mut command = Command::new(&entry.binary);
                command
                    .args(&args)
                    .current_dir(workspace)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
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
                let mut spawned = command.spawn().map_err(|e| {
                    BridgeError::ArmUnavailable {
                        arm: "dap",
                        id: entry.id.clone(),
                        detail: format!(
                            "spawning adapter {}: {e}",
                            entry.binary.display()
                        ),
                    }
                })?;
                if let Some(stderr) = spawned.stderr.take() {
                    drain_sink(stderr);
                }
                let stream = loop {
                    match std::net::TcpStream::connect(("127.0.0.1", port)) {
                        Ok(stream) => break stream,
                        Err(_) => {
                            if Instant::now() >= deadline {
                                let _ = spawned.kill();
                                let _ = spawned.wait();
                                return Err(BridgeError::ArmTimeout {
                                    arm: "dap",
                                    id: entry.id.clone(),
                                    timeout_ms: entry.timeout_ms,
                                });
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                };
                let read_half = stream
                    .try_clone()
                    .map_err(|e| crate::errors::io_error("cloning the adapter socket", e))?;
                child = Some(spawned);
                (spawn_frame_reader(read_half), Box::new(stream))
            }
        };
    let mut client = Client {
        writer,
        frames,
        seq: 0,
        events: Vec::new(),
        event_names: Vec::new(),
        deferred_pending: Vec::new(),
        deferred_done: HashMap::new(),
    };
    let outcome = run_protocol(&mut client, entry, configuration, &request_kind, breakpoints, deadline);
    // Disconnect is best-effort and brief; the run's result is
    // already decided either way.
    let _ = client.request(
        entry,
        "disconnect",
        json!({"terminateDebuggee": true}),
        Instant::now() + Duration::from_millis(500),
    );
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let outcome = outcome?;
    Ok(DapOutcome {
        version: version.to_string(),
        duration_ms: started.elapsed().as_millis() as u64,
        stopped_reason: outcome.0,
        thread_id: outcome.1,
        frame: outcome.2,
        variables: outcome.3,
        events: client.event_names,
    })
}

/// Drain an adapter's stderr into a capped sink so a chatty
/// adapter never blocks on a full pipe.
fn drain_sink(mut stream: impl Read + Send + 'static) {
    std::thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = stream.read_to_end(&mut sink);
    });
}

/// initialize → launch/attach → setBreakpoints →
/// configurationDone → stopped → threads/stackTrace/scopes/
/// variables. Returns (reason, thread, frame, variables).
#[allow(clippy::too_many_arguments)]
fn run_protocol(
    client: &mut Client,
    entry: &DapEntry,
    configuration: &Value,
    request_kind: &str,
    breakpoints: &[(PathBuf, Vec<u64>)],
    deadline: Instant,
) -> BridgeResult<(String, Option<u64>, Option<DapFrame>, Vec<DapVariable>)> {
    client.request(
        entry,
        "initialize",
        json!({
            "adapterID": entry.id,
            "clientID": "theodolite",
            "clientName": "theodolite",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "pathFormat": "path",
            "supportsVariableType": true,
        }),
        deadline,
    )?;
    // Launch/attach is sent deferred: gdb-class adapters do not
    // answer it until after configurationDone (proven against
    // gdb 18.1 by a hand-rolled probe, 2026-12-28), so awaiting
    // it here deadlocks the run against its own deadline.
    let launch_seq =
        client.send_deferred(entry, request_kind, configuration.clone())?;
    for (source, lines) in breakpoints {
        let requested: Vec<Value> = lines.iter().map(|line| json!({"line": line})).collect();
        client.request(
            entry,
            "setBreakpoints",
            json!({
                "source": {"path": source.to_string_lossy()},
                "breakpoints": requested,
            }),
            deadline,
        )?;
    }
    client.request(entry, "configurationDone", json!({}), deadline)?;
    client.await_deferred(entry, request_kind, launch_seq, deadline)?;
    let stopped = client.wait_event(entry, "stopped", deadline)?;
    let reason = stopped
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let mut thread_id = stopped.get("threadId").and_then(Value::as_u64);
    if thread_id.is_none() {
        let threads = client.request(entry, "threads", json!({}), deadline)?;
        thread_id = threads
            .get("threads")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_u64);
    }
    let mut frame: Option<DapFrame> = None;
    let mut variables: Vec<DapVariable> = Vec::new();
    if let Some(thread) = thread_id {
        let trace = client.request(
            entry,
            "stackTrace",
            json!({"threadId": thread, "startFrame": 0, "levels": STACK_LEVELS}),
            deadline,
        )?;
        if let Some(top) = trace
            .get("stackFrames")
            .and_then(Value::as_array)
            .and_then(|frames| frames.first())
        {
            let frame_id = top.get("id").and_then(Value::as_u64).unwrap_or(0);
            frame = Some(DapFrame {
                id: frame_id,
                name: top
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                source_path: top
                    .get("source")
                    .and_then(|source| source.get("path"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                line: top.get("line").and_then(Value::as_u64).unwrap_or(0),
                column: top.get("column").and_then(Value::as_u64).unwrap_or(0),
            });
            let scopes = client.request(
                entry,
                "scopes",
                json!({"frameId": frame_id}),
                deadline,
            )?;
            if let Some(reference) = scopes
                .get("scopes")
                .and_then(Value::as_array)
                .and_then(|list| list.first())
                .and_then(|scope| scope.get("variablesReference"))
                .and_then(Value::as_u64)
            {
                if reference > 0 {
                    let vars = client.request(
                        entry,
                        "variables",
                        json!({"variablesReference": reference}),
                        deadline,
                    )?;
                    if let Some(list) = vars.get("variables").and_then(Value::as_array) {
                        for var in list.iter().take(MAX_VARIABLES) {
                            variables.push(DapVariable {
                                name: var
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                value: var
                                    .get("value")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                type_name: var
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            });
                        }
                    }
                }
            }
        }
    }
    Ok((reason, thread_id, frame, variables))
}
