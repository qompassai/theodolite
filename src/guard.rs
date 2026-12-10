//! Era guard: the byte-level front door of the server.
//!
//! rmcp's service layer enforces the modern era at the message level
//! (discover negotiation, per-request `_meta` validation) once the
//! handler pins `supported_protocol_versions` to 2026-07-28 — but it
//! silently drops lines it cannot parse, and it will still *answer*
//! an `initialize` request (with the unsupported-version refusal)
//! only by failing the whole serve. This guard sits in front of the
//! SDK on stdio and owns the framing contract, reproducing the
//! hand-rolled baseline's exact shapes wherever the baseline had one:
//!
//! - malformed JSON → `-32700` with the baseline's message
//!   (`parse error: {serde detail}`, id null); oversized line →
//!   `-32700` with the baseline's message naming its own cap (the
//!   baseline's 2 MiB frame bound is this bridge's SPEC bound, kept
//!   — not the fleet's 4 MiB default; itemized in the WS2 W4 gate
//!   report), remainder drained; the server stays alive throughout
//! - non-object request → `-32600` (the fleet framing contract —
//!   the baseline dropped those silently; itemized in the gate
//!   report)
//! - `initialize` at the modern version → answered here with the
//!   success result (the SDK has no `initialize` handling in this
//!   era); the handshake's client identity and capabilities are
//!   recorded and stamped as `_meta` onto the connection's later
//!   meta-less forwarded frames, so a legacy-shape client session
//!   works whole. `initialize` at any other version → the designed
//!   modern-only refusal, `-32022` naming the requested and
//!   supported versions; the connection and the process stay up,
//!   so a probe can continue with modern frames
//! - unknown methods → `-32601` with the baseline's exact message
//!   (`method not supported by theodolite: {method}`); only
//!   `server/discover`, `ping`, `tools/list`, `tools/call`,
//!   `resources/list`, and shape-validated `resources/read`
//!   frames are forwarded (the two resource methods arrived with
//!   the MCP Apps surface, SEP-1865: the session board is a
//!   `ui://` resource; before it, the guard answered both with
//!   `-32601` and no resource could ever reach the SDK)
//! - notifications (no `id`) are dropped silently, exactly as the
//!   baseline dropped them — unexecuted in both
//!
//! Forwarded frames pass through except for shape normalization
//! that reproduces the baseline's handler-level degradation inside
//! the SDK's typed envelope: a missing/non-object `params` becomes
//! `{}`, a missing/non-string tool `name` becomes `""` (the
//! baseline's dispatch then answers its `UnsupportedMethod`
//! payload, as it did), and a non-object `arguments` becomes `{}`
//! (the baseline read no fields from a non-object arguments value —
//! this is also exactly what a client encoding empty arguments as
//! `[]` meets).

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, Stdin, Stdout,
    WriteHalf,
};
use tokio::sync::Mutex;

/// The one protocol version this server speaks.
pub const MODERN_VERSION: &str = "2026-07-28";
/// Maximum bytes in one JSON-RPC line: the baseline's MCP frame
/// cap (SPEC bound for this bridge), kept verbatim.
pub const MAX_LINE_BYTES: usize = 2 * 1024 * 1024;

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;

/// Stdout shared by the guard (its own error frames) and the pump
/// (SDK responses); one line is written per lock, never interleaved.
pub type SharedStdout = Arc<Mutex<Stdout>>;

/// Response-ordering state shared by the guard and the pump: the
/// ids of forwarded requests whose SDK response has not yet been
/// written to stdout. The baseline answered strictly in request
/// order; the guard therefore never writes one of its own frames
/// while an earlier forwarded request is unanswered (without this,
/// a guard frame — answered instantly — overtakes the SDK's first
/// response, which pays the service bootstrap latency). This is
/// the WS2 Wave 1 ordering fix, carried in from the start.
pub struct Ordering {
    outstanding: Mutex<Vec<Value>>,
    drained: tokio::sync::Notify,
}

impl Ordering {
    pub fn new() -> Arc<Self> {
        Arc::new(Ordering {
            outstanding: Mutex::new(Vec::new()),
            drained: tokio::sync::Notify::new(),
        })
    }

    async fn track(&self, id: Value) {
        self.outstanding.lock().await.push(id);
    }

    async fn complete(&self, id: &Value) {
        {
            let mut queue = self.outstanding.lock().await;
            if let Some(pos) = queue.iter().position(|q| q == id) {
                queue.remove(pos);
            }
        }
        self.drained.notify_waiters();
    }

    /// Wait until no forwarded request is unanswered. Bounded: if
    /// the SDK died mid-request its response will never come, and
    /// the guard must go on answering framing errors regardless.
    async fn wait_drained(&self) {
        let deadline = std::time::Duration::from_secs(5);
        let _ = tokio::time::timeout(deadline, async {
            loop {
                let notified = self.drained.notified();
                if self.outstanding.lock().await.is_empty() {
                    return;
                }
                notified.await;
            }
        })
        .await;
    }
}

fn error_frame(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The designed refusal of legacy-era contact (CHECKLIST 1.8 shape:
/// the SDK's own `unsupported_protocol_version` payload).
fn unsupported_version_frame(id: Value, requested: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": UNSUPPORTED_PROTOCOL_VERSION,
            "message": "Unsupported protocol version",
            "data": {"requested": requested, "supported": [MODERN_VERSION]}
        }
    })
}

/// The version an `initialize` asks for: `params.protocolVersion`
/// in the legacy shape; a frame that carries the version only in
/// its `_meta` is read from there. Anything else is `Null` (the
/// refusal then names `null` as the requested version — what the
/// client actually sent).
fn requested_version(params: Option<&Value>) -> Value {
    let Some(params) = params.filter(|p| p.is_object()) else {
        return Value::Null;
    };
    if let Some(version) = params.get("protocolVersion") {
        return version.clone();
    }
    if let Some(version) = params
        .get("_meta")
        .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
    {
        return version.clone();
    }
    Value::Null
}

/// The success answer to a modern-version `initialize`: the same
/// identity the handler reports (era, name, crate version) and the
/// same capabilities shape `server/discover` advertises (tools +
/// resources, with the MCP Apps extension — the literals here are
/// `crate::app`'s `UI_EXTENSION_ID` / `APP_MIME_TYPE`, duplicated
/// because the guard is the byte-level front door and stays
/// dependency-light; the unit test below pins them to the app
/// module's values). Kept beside the refusal so the two answers
/// can never disagree about the era: both are built from
/// [`MODERN_VERSION`].
fn initialize_result_frame(id: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": MODERN_VERSION,
            "capabilities": {
                "tools": {},
                "resources": {},
                "extensions": {
                    "io.modelcontextprotocol/ui": {
                        "mimeTypes": ["text/html;profile=mcp-app"]
                    }
                }
            },
            "serverInfo": {"name": "theodolite", "version": env!("CARGO_PKG_VERSION")}
        }
    })
}

/// The `_meta` template of a handshaken session: the negotiated
/// era plus the handshake's client identity and capabilities, in
/// the modern per-request keys. Stamped onto the connection's
/// later meta-less forwarded frames (see [`stamp_meta`]).
fn handshake_meta(params: Option<&Value>) -> Value {
    let mut meta = json!({"io.modelcontextprotocol/protocolVersion": MODERN_VERSION});
    let params = params.filter(|p| p.is_object());
    if let Some(info) = params
        .and_then(|p| p.get("clientInfo"))
        .filter(|info| info.is_object())
    {
        meta["io.modelcontextprotocol/clientInfo"] = info.clone();
    }
    let capabilities = params
        .and_then(|p| p.get("capabilities"))
        .filter(|caps| caps.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    meta["io.modelcontextprotocol/clientCapabilities"] = capabilities;
    meta
}

/// Stamp the handshaken session's `_meta` onto a forwarded frame
/// that carries none. Legacy-shape clients never send `_meta`;
/// without the stamp their post-handshake requests meet the SDK's
/// metadata gate (`-32602`) and the handler never sees the client
/// identity the mutation gate decides on. A frame carrying its
/// own `_meta` passes untouched — modern-native clients are
/// unaffected, handshake or not.
fn stamp_meta(mut value: Value, handshake: &Option<Value>) -> Value {
    let Some(meta) = handshake else {
        return value;
    };
    let params = params_map(&mut value);
    if params.get("_meta").is_none() {
        params.insert("_meta".to_string(), meta.clone());
    }
    value
}

/// What the guard does with one inbound line.
#[derive(Debug, PartialEq)]
enum Action {
    /// Forward this (possibly shape-normalized) frame to the SDK.
    Forward(Value),
    /// Answer it here; the SDK never sees it.
    Respond(Value),
    /// Drop silently (blank line, notification).
    Drop,
}

/// Classify one line. Pure: unit-tested without any transport.
fn classify(line: &[u8], handshake: &mut Option<Value>) -> Action {
    let text = String::from_utf8_lossy(line);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Action::Drop;
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(error) => {
            return Action::Respond(error_frame(
                Value::Null,
                PARSE_ERROR,
                &format!("parse error: {error}"),
            ));
        }
    };
    let Some(object) = value.as_object() else {
        return Action::Respond(error_frame(
            Value::Null,
            INVALID_REQUEST,
            "request must be a JSON object",
        ));
    };
    // No `id` key: a notification. Dropped silently — and never
    // executed, exactly as the baseline dropped it.
    if !object.contains_key("id") {
        return Action::Drop;
    }
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => {
            let requested = requested_version(object.get("params"));
            if requested.as_str() == Some(MODERN_VERSION) {
                // The modern era gives the SDK no `initialize`
                // handling; the guard answers it here and records
                // the session's meta template for later frames.
                *handshake = Some(handshake_meta(object.get("params")));
                Action::Respond(initialize_result_frame(id))
            } else {
                Action::Respond(unsupported_version_frame(id, requested))
            }
        }
        "server/discover" | "ping" | "tools/list" | "resources/list" => {
            Action::Forward(stamp_meta(normalize_params(value), handshake))
        }
        "tools/call" => Action::Forward(stamp_meta(normalize_call(value), handshake)),
        "resources/read" => match validate_read(&value) {
            Ok(()) => Action::Forward(stamp_meta(value, handshake)),
            Err(message) => Action::Respond(error_frame(id, INVALID_PARAMS, message)),
        },
        other => Action::Respond(error_frame(
            id,
            METHOD_NOT_FOUND,
            &format!("method not supported by theodolite: {other}"),
        )),
    }
}

/// The baseline ignored `params` on discover/list/ping entirely; a
/// missing or non-object value is normalized to `{}` so the SDK's
/// typed envelope always parses.
fn normalize_params(mut value: Value) -> Value {
    let object = value.as_object_mut().expect("classified object");
    match object.get("params") {
        Some(p) if p.is_object() => {}
        _ => {
            object.insert("params".to_string(), json!({}));
        }
    }
    value
}

/// Ensure `params` exists as an object and return the frame's
/// params map for further normalization.
fn params_map(value: &mut Value) -> &mut serde_json::Map<String, Value> {
    let object = value.as_object_mut().expect("classified object");
    match object.get("params") {
        Some(p) if p.is_object() => {}
        _ => {
            object.insert("params".to_string(), json!({}));
        }
    }
    object
        .get_mut("params")
        .and_then(Value::as_object_mut)
        .expect("params normalized to an object")
}

/// Shape-check a `resources/read` frame (the MCP Apps enabling
/// fix, SEP-1865): a read without a string `uri` is refused here
/// with `-32602` and the message `resources/read requires a uri`,
/// the way the pilot's guard refuses it — a well-shaped read is
/// forwarded to the handler, which owns the unknown-URI refusal.
fn validate_read(value: &Value) -> Result<(), &'static str> {
    match value
        .get("params")
        .filter(|params| params.is_object())
        .and_then(|params| params.get("uri"))
    {
        Some(Value::String(uri)) if !uri.is_empty() => Ok(()),
        _ => Err("resources/read requires a uri"),
    }
}

/// Reproduce the baseline's `tools/call` degradation: params/name/
/// arguments shapes it absorbed in the handler are normalized here
/// so the SDK's typed request parses and the handler answers
/// exactly as the baseline did.
fn normalize_call(mut value: Value) -> Value {
    let params = params_map(&mut value);
    match params.get("name") {
        Some(n) if n.is_string() => {}
        _ => {
            params.insert("name".to_string(), Value::String(String::new()));
        }
    }
    if let Some(arguments) = params.get("arguments")
        && !arguments.is_object()
    {
        params.insert("arguments".to_string(), json!({}));
    }
    value
}

async fn write_frame(stdout: &SharedStdout, frame: &Value) {
    let mut line = serde_json::to_string(frame).unwrap_or_default();
    line.push('\n');
    let mut out = stdout.lock().await;
    let _ = out.write_all(line.as_bytes()).await;
    let _ = out.flush().await;
}

async fn write_bytes(stdout: &SharedStdout, bytes: &[u8]) {
    let mut out = stdout.lock().await;
    let _ = out.write_all(bytes).await;
    let _ = out.flush().await;
}

/// One inbound line, bounded: the error trips when the content
/// (excluding the newline) reaches [`MAX_LINE_BYTES`]; an oversized
/// line's remainder is drained.
enum LineOutcome {
    Line(Vec<u8>),
    Oversized,
    Eof,
}

async fn next_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<LineOutcome> {
    let mut out: Vec<u8> = Vec::new();
    let mut content_len = 0usize;
    let mut oversized = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if oversized {
                LineOutcome::Oversized
            } else if out.is_empty() && content_len == 0 {
                LineOutcome::Eof
            } else {
                LineOutcome::Line(out)
            });
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                content_len += pos;
                if content_len >= MAX_LINE_BYTES {
                    oversized = true;
                }
                if !oversized {
                    out.extend_from_slice(&chunk[..pos]);
                }
                reader.consume(pos + 1);
                return Ok(if oversized {
                    LineOutcome::Oversized
                } else {
                    LineOutcome::Line(out)
                });
            }
            None => {
                let len = chunk.len();
                content_len += len;
                if content_len >= MAX_LINE_BYTES {
                    oversized = true;
                    out.clear();
                } else {
                    out.extend_from_slice(chunk);
                }
                reader.consume(len);
            }
        }
    }
}

/// Run the guard until stdin reaches EOF, then shut the duplex
/// write side down: a split write half signals end-of-input to the
/// SDK service only through an explicit shutdown, never by being
/// dropped (both halves share ownership of the stream).
pub async fn run(
    stdin: Stdin,
    mut to_server: WriteHalf<DuplexStream>,
    stdout: SharedStdout,
    ordering: Arc<Ordering>,
) -> std::io::Result<()> {
    let result = forward_loop(stdin, &mut to_server, &stdout, &ordering).await;
    let _ = to_server.shutdown().await;
    result
}

async fn forward_loop(
    stdin: Stdin,
    to_server: &mut WriteHalf<DuplexStream>,
    stdout: &SharedStdout,
    ordering: &Ordering,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stdin);
    let mut handshake: Option<Value> = None;
    loop {
        match next_line(&mut reader).await? {
            LineOutcome::Eof => return Ok(()),
            LineOutcome::Oversized => {
                ordering.wait_drained().await;
                write_frame(
                    stdout,
                    &error_frame(
                        Value::Null,
                        PARSE_ERROR,
                        &format!("frame exceeds the {MAX_LINE_BYTES}-byte MCP cap"),
                    ),
                )
                .await;
            }
            LineOutcome::Line(bytes) => match classify(&bytes, &mut handshake) {
                Action::Drop => {}
                Action::Respond(frame) => {
                    ordering.wait_drained().await;
                    write_frame(stdout, &frame).await;
                }
                Action::Forward(frame) => {
                    if let Some(id) = frame.get("id").cloned() {
                        ordering.track(id).await;
                    }
                    let mut line = serde_json::to_string(&frame).unwrap_or_default();
                    line.push('\n');
                    to_server.write_all(line.as_bytes()).await?;
                    to_server.flush().await?;
                }
            },
        }
    }
}

/// Copy SDK responses from the duplex to stdout, one line at a time,
/// marking each answered request id complete for the guard's
/// ordering wait.
pub async fn pump(
    mut from_server: ReadHalf<DuplexStream>,
    stdout: SharedStdout,
    ordering: Arc<Ordering>,
) {
    let mut reader = BufReader::new(&mut from_server);
    let mut line: Vec<u8> = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                write_bytes(&stdout, &line).await;
                if let Ok(frame) = serde_json::from_slice::<Value>(&line)
                    && let Some(id) = frame.get("id")
                {
                    ordering.complete(id).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify_str(s: &str) -> Action {
        classify(s.as_bytes(), &mut None)
    }

    #[test]
    fn blank_lines_and_notifications_drop() {
        assert_eq!(classify_str("  \n"), Action::Drop);
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"),
            Action::Drop
        );
        // Even a notification-shaped initialize is a notification.
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{}}"),
            Action::Drop
        );
        // A notification-shaped tools/call drops unexecuted, as
        // the baseline dropped it.
        assert_eq!(
            classify_str(
                "{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"diagnostics\"}}"
            ),
            Action::Drop
        );
    }

    #[test]
    fn framing_errors_match_the_baseline() {
        match classify_str("this is not json") {
            Action::Respond(f) => {
                assert_eq!(f["error"]["code"], PARSE_ERROR);
                assert_eq!(f["id"], Value::Null);
                // The baseline's message carries the serde detail.
                let message = f["error"]["message"].as_str().expect("message");
                assert!(message.starts_with("parse error: "), "{message}");
            }
            other => panic!("expected respond, got {other:?}"),
        }
        match classify_str("[1,2,3]") {
            Action::Respond(f) => assert_eq!(f["error"]["code"], INVALID_REQUEST),
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn initialize_is_refused_with_supported_versions() {
        let frame = "{\"id\":7,\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}";
        match classify_str(frame) {
            Action::Respond(f) => {
                assert_eq!(f["id"], 7);
                assert_eq!(f["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
                assert_eq!(f["error"]["data"]["requested"], "2024-11-05");
                assert_eq!(f["error"]["data"]["supported"], json!(["2026-07-28"]));
            }
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn modern_initialize_is_answered_and_stamps_the_session() {
        let mut handshake = None;
        let init = "{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2026-07-28\",\"capabilities\":{\"roots\":{}},\"clientInfo\":{\"name\":\"stock-probe\",\"version\":\"1\"}}}";
        match classify(init.as_bytes(), &mut handshake) {
            Action::Respond(f) => {
                assert_eq!(f["result"]["protocolVersion"], "2026-07-28");
                assert_eq!(f["result"]["capabilities"]["tools"], json!({}));
                assert_eq!(f["result"]["capabilities"]["resources"], json!({}));
                assert_eq!(
                    f["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/ui"]["mimeTypes"],
                    json!(["text/html;profile=mcp-app"])
                );
                assert_eq!(f["result"]["serverInfo"]["name"], "theodolite");
                assert_eq!(
                    f["result"]["serverInfo"]["version"],
                    env!("CARGO_PKG_VERSION")
                );
            }
            other => panic!("expected respond, got {other:?}"),
        }
        assert!(handshake.is_some());
        // A later meta-less tools/list forwards WITH the negotiated
        // meta: the era, the handshake's identity, its capabilities.
        match classify(
            "{\"id\":2,\"jsonrpc\":\"2.0\",\"method\":\"tools/list\",\"params\":{}}".as_bytes(),
            &mut handshake,
        ) {
            Action::Forward(f) => {
                let meta = &f["params"]["_meta"];
                assert_eq!(
                    meta["io.modelcontextprotocol/protocolVersion"],
                    "2026-07-28"
                );
                assert_eq!(
                    meta["io.modelcontextprotocol/clientInfo"]["name"],
                    "stock-probe"
                );
                assert_eq!(
                    meta["io.modelcontextprotocol/clientCapabilities"],
                    json!({"roots": {}})
                );
            }
            other => panic!("expected forward, got {other:?}"),
        }
        // A frame carrying its own `_meta` passes untouched.
        match classify(
            "{\"id\":3,\"jsonrpc\":\"2.0\",\"method\":\"tools/list\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\"}}}".as_bytes(),
            &mut handshake,
        ) {
            Action::Forward(f) => {
                assert_eq!(
                    f["params"]["_meta"],
                    json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"})
                );
            }
            other => panic!("expected forward, got {other:?}"),
        }
    }

    #[test]
    fn legacy_initialize_records_no_handshake() {
        let mut handshake = None;
        let init = "{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\"}}";
        match classify(init.as_bytes(), &mut handshake) {
            Action::Respond(f) => {
                assert_eq!(f["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
                assert_eq!(f["error"]["data"]["requested"], "2025-03-26");
                assert_eq!(f["error"]["data"]["supported"], json!(["2026-07-28"]));
            }
            other => panic!("expected respond, got {other:?}"),
        }
        assert!(handshake.is_none());
        // A meta-less list forwards unstamped; the SDK's metadata
        // gate answers it, exactly as designed for non-handshaken
        // contact.
        match classify(
            "{\"id\":2,\"jsonrpc\":\"2.0\",\"method\":\"tools/list\",\"params\":{}}".as_bytes(),
            &mut handshake,
        ) {
            Action::Forward(f) => assert!(f["params"].get("_meta").is_none()),
            other => panic!("expected forward, got {other:?}"),
        }
    }

    #[test]
    fn unknown_methods_use_the_baselines_message() {
        match classify_str("{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"prompts/list\"}") {
            Action::Respond(f) => {
                assert_eq!(f["error"]["code"], METHOD_NOT_FOUND);
                assert_eq!(
                    f["error"]["message"],
                    "method not supported by theodolite: prompts/list"
                );
            }
            other => panic!("expected respond, got {other:?}"),
        }
        // A frame with an id but no method: the baseline answered
        // with the empty method name interpolated.
        match classify_str("{\"id\":2,\"jsonrpc\":\"2.0\"}") {
            Action::Respond(f) => {
                assert_eq!(
                    f["error"]["message"],
                    "method not supported by theodolite: "
                );
            }
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn malformed_calls_normalize_to_baseline_degradation() {
        // No params at all: name becomes "" (the baseline dispatch
        // then answers its UnsupportedMethod payload).
        match classify_str("{\"id\":1,\"method\":\"tools/call\"}") {
            Action::Forward(f) => assert_eq!(f["params"]["name"], ""),
            other => panic!("expected forward, got {other:?}"),
        }
        // Empty-arguments encodings ([] is what the WS0 Lua clients
        // send for an empty table) normalize to {}.
        for frame in [
            "{\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"diagnostics\",\"arguments\":[]}}",
            "{\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"diagnostics\",\"arguments\":\"nope\"}}",
        ] {
            match classify_str(frame) {
                Action::Forward(f) => assert_eq!(f["params"]["arguments"], json!({})),
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        // A non-string name becomes "".
        match classify_str("{\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":42}}") {
            Action::Forward(f) => assert_eq!(f["params"]["name"], ""),
            other => panic!("expected forward, got {other:?}"),
        }
    }

    #[test]
    fn valid_modern_frames_forward() {
        for frame in [
            "{\"id\":1,\"method\":\"server/discover\",\"params\":{\"_meta\":{}}}",
            "{\"id\":2,\"method\":\"tools/list\",\"params\":{\"_meta\":{}}}",
            "{\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"diagnostics\",\"arguments\":{},\"_meta\":{}}}",
            "{\"id\":4,\"method\":\"ping\"}",
        ] {
            match classify_str(frame) {
                Action::Forward(_) => {}
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        // Non-object params on tools/list normalize to {}.
        match classify_str("{\"id\":9,\"method\":\"tools/list\",\"params\":\"x\"}") {
            Action::Forward(f) => assert_eq!(f["params"], json!({})),
            other => panic!("expected forward, got {other:?}"),
        }
    }

    #[test]
    fn resources_frames_forward_and_reads_are_shape_validated() {
        // resources/list forwards (params normalized like the
        // other list methods).
        match classify_str("{\"id\":5,\"method\":\"resources/list\",\"params\":{}}") {
            Action::Forward(_) => {}
            other => panic!("expected forward, got {other:?}"),
        }
        // A well-shaped resources/read forwards untouched.
        match classify_str(
            "{\"id\":6,\"method\":\"resources/read\",\"params\":{\"uri\":\"ui://theodolite/session-board\"}}",
        ) {
            Action::Forward(f) => {
                assert_eq!(f["params"]["uri"], "ui://theodolite/session-board")
            }
            other => panic!("expected forward, got {other:?}"),
        }
        // Missing params, empty params, and a non-string uri are
        // all refused at the guard with the pilot's exact shape.
        for frame in [
            "{\"id\":7,\"method\":\"resources/read\",\"params\":{}}",
            "{\"id\":8,\"method\":\"resources/read\"}",
            "{\"id\":9,\"method\":\"resources/read\",\"params\":{\"uri\":7}}",
            "{\"id\":10,\"method\":\"resources/read\",\"params\":{\"uri\":\"\"}}",
        ] {
            match classify_str(frame) {
                Action::Respond(f) => {
                    assert_eq!(f["error"]["code"], INVALID_PARAMS);
                    assert_eq!(f["error"]["message"], "resources/read requires a uri");
                }
                other => panic!("expected respond for {frame}, got {other:?}"),
            }
        }
    }

    #[test]
    fn guard_apps_literals_match_the_app_module() {
        assert_eq!(crate::app::UI_EXTENSION_ID, "io.modelcontextprotocol/ui");
        assert_eq!(crate::app::APP_MIME_TYPE, "text/html;profile=mcp-app");
    }
}
