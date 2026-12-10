//! The MCP Apps surface's protocol proof (SEP-1865).
//!
//! A scripted client drives the real binary over stdio through
//! two sessions against the scripted fake language server:
//! - Session A declares `io.modelcontextprotocol/ui` in its
//!   client capabilities: discover must advertise the extension
//!   back, the session board must be listable and readable as a
//!   `ui://` resource with the Apps MIME type and live data, and
//!   `diagnostics` must carry the `_meta.ui.resourceUri` link on
//!   its tools/list DEFINITION.
//! - Session B withholds the extension: `diagnostics` must still
//!   return the complete result as ordinary text, BYTE-IDENTICAL
//!   to session A's — the App is an enhancement, never the only
//!   path.
//!
//! Plus adversarial reads: an unknown `ui://` URI is a typed
//! refusal, and a URI-less `resources/read` is refused at the
//! guard. (The markup-payload case is a unit test in
//! `src/app.rs`: a payload carrying `</script>` cannot close the
//! board's embedded JSON block.)

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use theodolite::app;

const FAKE_VERSION: &str = "theodolite-fake-lsp 1.0.0";
const FIXTURE_MAIN: &str = include_str!("fixtures/fake-workspace/main.rs");

fn bridge_bin() -> &'static str {
    env!("CARGO_BIN_EXE_theodolite")
}

fn fake_bin() -> &'static str {
    env!("CARGO_BIN_EXE_theodolite-fake-lsp")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "theodolite-apps-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn make_workspace(dir: &Path) -> PathBuf {
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::write(ws.join("main.rs"), FIXTURE_MAIN).expect("write fixture");
    ws.canonicalize().expect("canonical ws")
}

fn write_fake_config(dir: &Path) -> PathBuf {
    let body = format!(
        "\n[[server]]\nid = \"fake\"\nbinary = \"{}\"\nargs = [\"--mode\", \"normal\"]\n\
         version_probe = [\"--version\"]\nexpect_version = \"{FAKE_VERSION}\"\n\
         languages = [\"rust\"]\nextensions = [\"rs\"]\nlanguage_ids = {{ rs = \"rust\" }}\n\
         readiness = \"immediate\"\nenv = {{ }}\n",
        fake_bin()
    );
    let path = dir.join("bridge.toml");
    std::fs::write(&path, body).expect("write config");
    path
}

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    ui_caps: bool,
}

impl Bridge {
    /// Spawn and open the modern-era session with
    /// `server/discover`. With `ui_caps`, the client declares the
    /// Apps extension in its capabilities; without, it withholds
    /// it entirely — the single variable the degradation
    /// comparison isolates.
    fn spawn(config: &Path, ui_caps: bool) -> (Bridge, Value) {
        let mut child = Command::new(bridge_bin())
            .arg("--config")
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn bridge");
        let stdin = child.stdin.take().expect("bridge stdin");
        let stdout = BufReader::new(child.stdout.take().expect("bridge stdout"));
        let mut bridge = Bridge {
            child,
            stdin,
            stdout,
            next_id: 0,
            ui_caps,
        };
        let meta = bridge.meta();
        let response = bridge.request("server/discover", json!({"_meta": meta}));
        assert_eq!(
            response["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "theodolite"
        );
        (bridge, response["result"].clone())
    }

    fn meta(&self) -> Value {
        let capabilities = if self.ui_caps {
            json!({"io.modelcontextprotocol/ui": {"mimeTypes": ["text/html;profile=mcp-app"]}})
        } else {
            json!({})
        };
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "apps-test", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": capabilities
        })
    }

    fn send(&mut self, value: &Value) {
        let line = value.to_string();
        self.stdin.write_all(line.as_bytes()).expect("write frame");
        self.stdin.write_all(b"\n").expect("write newline");
        self.stdin.flush().expect("flush");
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read frame");
        assert!(read > 0, "bridge closed stdout unexpectedly");
        serde_json::from_str(&line).expect("bridge frame is JSON")
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut params = params;
        if params.get("_meta").is_none() {
            params["_meta"] = self.meta();
        }
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }));
        loop {
            let frame = self.recv();
            if frame.get("id").and_then(Value::as_i64) == Some(id) {
                return frame;
            }
        }
    }

    /// Call a tool; returns the RAW result text (the degradation
    /// comparison is byte-level, not value-level).
    fn call_tool_text(&mut self, name: &str, arguments: Value) -> String {
        let frame = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &frame["result"];
        assert_ne!(
            result["isError"].as_bool(),
            Some(true),
            "{name} errored: {frame}"
        );
        result["content"][0]["text"]
            .as_str()
            .expect("text content")
            .to_string()
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        panic!("bridge did not exit within 20 s of transport EOF");
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => panic!("waiting on bridge: {error}"),
            }
        }
    }
}

fn diagnostics_args(ws: &Path) -> Value {
    json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
    })
}

// ---------- validation half ----------

#[test]
fn board_resource_carries_the_apps_shape_over_the_wire() {
    // Unit-level half of the shape proof lives in src/app.rs;
    // this asserts the constructors the handler serves.
    let resource = app::board_resource();
    assert_eq!(resource.uri, app::BOARD_URI);
    assert_eq!(resource.mime_type.as_deref(), Some(app::APP_MIME_TYPE));
}

#[test]
fn apps_session_negotiates_fetches_and_falls_back() {
    let dir = temp_dir("proto");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir);

    // Session A — the client declares the Apps extension.
    let (mut a, discovered) = Bridge::spawn(&config, true);
    let extensions = &discovered["capabilities"]["extensions"];
    assert_eq!(
        extensions["io.modelcontextprotocol/ui"]["mimeTypes"],
        json!(["text/html;profile=mcp-app"]),
        "discover advertises the Apps extension: {discovered}"
    );
    assert!(
        discovered["capabilities"]["resources"].is_object(),
        "resources capability advertised: {discovered}"
    );
    assert!(
        discovered["capabilities"]["tools"].is_object(),
        "tools capability kept: {discovered}"
    );

    // Start the fake session and settle its diagnostics through
    // the backing tool, exactly as a client would.
    let text_a = a.call_tool_text("diagnostics", diagnostics_args(&ws));
    let parsed_a: Value = serde_json::from_str(&text_a).expect("diagnostics text is JSON");
    assert_eq!(parsed_a["server"], "fake");
    assert!(
        parsed_a["count"].as_u64().unwrap_or(0) >= 1,
        "fake diagnostics present: {parsed_a}"
    );

    let frame = a.request("resources/list", json!({}));
    let resources = frame["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert_eq!(resources.len(), 1, "exactly the board resource");
    let resource = &resources[0];
    assert_eq!(resource["uri"], app::BOARD_URI);
    assert_eq!(resource["mimeType"], app::APP_MIME_TYPE);
    assert_eq!(
        resource["_meta"]["ui"]["csp"]["connectDomains"],
        json!([]),
        "resource _meta.ui carries the no-external-origins CSP"
    );
    assert_eq!(resource["_meta"]["ui"]["csp"]["resourceDomains"], json!([]));
    assert_eq!(resource["_meta"]["ui"]["permissions"], json!({}));

    let frame = a.request("resources/read", json!({"uri": app::BOARD_URI}));
    let contents = frame["result"]["contents"]
        .as_array()
        .expect("contents array");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["mimeType"], app::APP_MIME_TYPE);
    let html = contents[0]["text"].as_str().expect("html text");
    assert!(html.contains("LSP sessions"), "board title present");
    assert!(
        html.contains("\"server\":\"fake\""),
        "board renders the live session: {html:.200}"
    );
    assert!(
        html.contains("first wave warning"),
        "board renders live diagnostics from the session"
    );
    assert!(html.contains("id=\"board-data\""), "payload block present");

    let frame = a.request("tools/list", json!({}));
    let tools = frame["result"]["tools"].as_array().expect("tools array");
    let diagnostics_tool = tools
        .iter()
        .find(|t| t["name"] == "diagnostics")
        .expect("diagnostics served");
    assert_eq!(
        diagnostics_tool["_meta"]["ui"]["resourceUri"],
        app::BOARD_URI,
        "the backing tool's DEFINITION links its App resource"
    );
    a.shutdown();

    // Session B — the client withholds the extension entirely.
    let (mut b, _) = Bridge::spawn(&config, false);
    let text_b = b.call_tool_text("diagnostics", diagnostics_args(&ws));
    assert_eq!(
        text_a, text_b,
        "the diagnostics text is BYTE-IDENTICAL with and without the extension"
    );
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- adversarial half ----------

#[test]
fn unknown_resource_read_is_a_typed_refusal() {
    let dir = temp_dir("refusal");
    let _ws = make_workspace(&dir);
    let config = write_fake_config(&dir);
    let (mut s, _) = Bridge::spawn(&config, false);
    let frame = s.request("resources/read", json!({"uri": "ui://theodolite/nope"}));
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "invalid params: {frame}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("ui://theodolite/nope"),
        "message names the URI: {frame}"
    );
    s.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_without_uri_is_refused_at_the_guard() {
    let dir = temp_dir("guard");
    let _ws = make_workspace(&dir);
    let config = write_fake_config(&dir);
    let (mut s, _) = Bridge::spawn(&config, false);
    let frame = s.request("resources/read", json!({}));
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "guard params error: {frame}");
    assert_eq!(error["message"], "resources/read requires a uri");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
