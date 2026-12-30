//! End-to-end gates: the real bridge binary over MCP stdio, driven
//! against the scripted fake language server (SPEC §9 gates 2–11 in
//! miniature) plus one real rust-analyzer smoke. The parity gate
//! against bacon-ls lives in `tests/parity.rs` and skips loudly
//! where bacon-ls is unavailable.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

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
        "theodolite-it-{tag}-{}-{}",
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

/// Write a bridge config naming one fake server in `mode`.
fn write_fake_config(
    dir: &Path,
    mode: &str,
    extra_top: &str,
    extra_env: &[(&str, &str)],
) -> PathBuf {
    write_fake_config_version(dir, mode, extra_top, extra_env, FAKE_VERSION)
}

fn write_fake_config_version(
    dir: &Path,
    mode: &str,
    extra_top: &str,
    extra_env: &[(&str, &str)],
    expect_version: &str,
) -> PathBuf {
    let env_entries: Vec<String> = extra_env
        .iter()
        .map(|(k, v)| format!("{k} = \"{v}\""))
        .collect();
    let body = format!(
        "{extra_top}\n[[server]]\nid = \"fake\"\nbinary = \"{}\"\nargs = [\"--mode\", \"{mode}\"]\n\
         version_probe = [\"--version\"]\nexpect_version = \"{expect_version}\"\n\
         languages = [\"rust\"]\nextensions = [\"rs\"]\nlanguage_ids = {{ rs = \"rust\" }}\n\
         readiness = \"immediate\"\nenv = {{ {} }}\n",
        fake_bin(),
        env_entries.join(", ")
    );
    let path = dir.join(format!("bridge-{mode}.toml"));
    std::fs::write(&path, body).expect("write config");
    path
}

/// Write a bridge config naming one fake server in `mode`, with
/// the readiness predicate named instead of the default
/// `immediate`.
fn write_fake_config_readiness(
    dir: &Path,
    mode: &str,
    readiness: &str,
    extra_top: &str,
    extra_env: &[(&str, &str)],
) -> PathBuf {
    let path = write_fake_config(dir, mode, extra_top, extra_env);
    let body = std::fs::read_to_string(&path).expect("read generated config");
    let replaced = body.replace(
        "readiness = \"immediate\"",
        &format!("readiness = \"{readiness}\""),
    );
    assert_ne!(body, replaced, "generated config carries no immediate line");
    std::fs::write(&path, replaced).expect("rewrite config");
    path
}

/// Write a bridge config naming one fake server in `mode`, with
/// the legacy-root opt-in line added inside the stanza (the
/// readiness helper's string-surgery idiom).
fn write_fake_config_root_path(dir: &Path, mode: &str) -> PathBuf {
    let path = write_fake_config(dir, mode, "", &[]);
    let body = std::fs::read_to_string(&path).expect("read generated config");
    let replaced = body.replace(
        "readiness = \"immediate\"",
        "readiness = \"immediate\"\nsend_root_path = true",
    );
    assert_ne!(body, replaced, "generated config carries no immediate line");
    std::fs::write(&path, replaced).expect("rewrite config");
    path
}

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    client: Option<String>,
}

impl Bridge {
    fn spawn(config: &Path) -> Bridge {
        Bridge::spawn_as(config, None)
    }

    /// The modern-era per-request metadata (2026-07-28): protocol
    /// version, capabilities, and — when `client` is given — the
    /// client identity (`clientInfo.name`) the mutation gate
    /// decides on (P5 item 2). Since the WS2 W4 migration the era
    /// has no handshake; identity rides in `_meta` on every frame.
    fn meta(&self) -> serde_json::Value {
        let mut meta = serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        if let Some(name) = &self.client {
            meta["io.modelcontextprotocol/clientInfo"] =
                serde_json::json!({"name": name, "version": "test"});
        }
        meta
    }

    /// Spawn and open the modern-era session with `server/discover`,
    /// asserting a client identity (`clientInfo.name`) when `client`
    /// is given. The mutation gate decides on exactly this identity
    /// (P5 item 2).
    fn spawn_as(config: &Path, client: Option<&str>) -> Bridge {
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
            client: client.map(str::to_string),
        };
        let meta = bridge.meta();
        let response = bridge.request("server/discover", serde_json::json!({"_meta": meta}));
        assert_eq!(
            response["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "theodolite"
        );
        assert_eq!(
            response["result"]["supportedVersions"],
            serde_json::json!(["2026-07-28"])
        );
        bridge
    }

    fn send(&mut self, value: &serde_json::Value) {
        let line = value.to_string();
        self.stdin.write_all(line.as_bytes()).expect("write frame");
        self.stdin.write_all(b"\n").expect("write newline");
        self.stdin.flush().expect("flush");
    }

    fn recv(&mut self) -> serde_json::Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read frame");
        assert!(read > 0, "bridge closed stdout unexpectedly");
        serde_json::from_str(&line).expect("bridge frame is JSON")
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.next_id += 1;
        let id = self.next_id;
        // Every modern request carries `_meta` (2026-07-28); the
        // discover call in spawn_as passes its own, ready-made.
        let mut params = params;
        if params.get("_meta").is_none() {
            params["_meta"] = self.meta();
        }
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }));
        loop {
            let frame = self.recv();
            if frame.get("id").and_then(serde_json::Value::as_i64) == Some(id) {
                return frame;
            }
        }
    }

    /// Call a tool; returns (is_error, parsed result-text JSON).
    fn call_tool(&mut self, name: &str, arguments: serde_json::Value) -> (bool, serde_json::Value) {
        let frame = self.request(
            "tools/call",
            serde_json::json!({"name": name, "arguments": arguments}),
        );
        let result = &frame["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        let parsed: serde_json::Value = serde_json::from_str(text).expect("tool text is JSON");
        (is_error, parsed)
    }

    fn error_code(parsed: &serde_json::Value) -> String {
        parsed["error"]["code"]
            .as_str()
            .unwrap_or_default()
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

fn hover_args(ws: &Path) -> serde_json::Value {
    serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake",
        "path": "main.rs", "line": 0, "character": 3
    })
}

// --- Validation --------------------------------------------------------

#[test]
fn hover_returns_verbatim_contents() {
    let dir = temp_dir("hover");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["contents"]["kind"], "markdown");
    assert_eq!(result["contents"]["value"], "fake hover for `foo`");
    assert_eq!(result["range"]["start"]["line"], 0);
    bridge.shutdown();
}

#[test]
fn definition_results_are_sorted() {
    let dir = temp_dir("definition");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("definition", hover_args(&ws));
    assert!(!is_error, "{result}");
    // The fake returns other.rs before lib.rs; the bridge must sort.
    assert_eq!(result["count"], 2);
    assert_eq!(result["locations"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(result["locations"][1]["uri"], "file:///src/other.rs");
    bridge.shutdown();
}

#[test]
fn references_sorted_with_declaration_default() {
    let dir = temp_dir("references");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("references", hover_args(&ws));
    assert!(!is_error, "{result}");
    let lines: Vec<u64> = result["locations"]
        .as_array()
        .expect("locations array")
        .iter()
        .map(|loc| loc["range"]["start"]["line"].as_u64().unwrap_or(0))
        .collect();
    assert_eq!(lines, vec![3, 7, 9]);
    bridge.shutdown();
}

#[test]
fn document_symbols_flattened_sorted_with_containers() {
    let dir = temp_dir("symbols");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 3);
    let names: Vec<&str> = result["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .map(|s| s["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names, vec!["aaa_first", "outer_fn", "inner_value"]);
    assert_eq!(result["symbols"][2]["container"], "outer_fn");
    assert_eq!(result["uri"], "file:///main.rs");
    bridge.shutdown();
}

#[test]
fn send_root_path_opt_in_reaches_initialize() {
    // Validation (the gdshader shape, SHADER-ADDENDUM item 4):
    // an opted-in stanza's server receives the deprecated
    // rootPath initialize param, carrying the workspace root as
    // a filesystem path. The fake echoes what arrived as its
    // one symbol name.
    let dir = temp_dir("rootpath-on");
    let ws = make_workspace(&dir);
    let config = write_fake_config_root_path(&dir, "rootpath");
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(
        result["symbols"][0]["name"],
        serde_json::json!(ws.to_string_lossy().into_owned()),
        "{result}"
    );
    bridge.shutdown();
}

#[test]
fn send_root_path_absent_by_default() {
    // Adversarial: without the opt-in the bridge sends the
    // modern initialize shape only — no rootPath reaches the
    // server, so the echo is the absent marker, never a path.
    let dir = temp_dir("rootpath-off");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rootpath", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(result["symbols"][0]["name"], "rootpath-absent", "{result}");
    bridge.shutdown();
}

#[test]
fn document_symbols_pre_quiescence_marked_never_bare() {
    // Slice 0 adversarial (the Love Dolls shape): the server
    // answers before its workspace has loaded and never reports
    // quiescence. The empty outline must carry the marker, and
    // hover is marked too — an unmarked empty would be a failed
    // gate, not a pass.
    let dir = temp_dir("prequiescent");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "prequiescent", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 0, "{result}");
    assert_eq!(
        result["possibly_incomplete"], "server_not_quiescent",
        "{result}"
    );
    let (is_error, hover) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error, "{hover}");
    assert_eq!(
        hover["possibly_incomplete"], "server_not_quiescent",
        "{hover}"
    );
    bridge.shutdown();
}

#[test]
fn document_symbols_marker_clears_when_quiescence_lands() {
    // Slice 0 validation: the same empty answer is marked while
    // the load is in flight; once the server completes the load
    // (progress end + quiescent report, in wire order ahead of
    // the answer), the true symbols arrive unmarked.
    let dir = temp_dir("latequiescent");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "latequiescent", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let args = serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
    });
    let (is_error, first) = bridge.call_tool("document_symbols", args.clone());
    assert!(!is_error, "{first}");
    assert_eq!(first["count"], 0, "{first}");
    assert_eq!(
        first["possibly_incomplete"], "server_not_quiescent",
        "{first}"
    );
    let (is_error, second) = bridge.call_tool("document_symbols", args);
    assert!(!is_error, "{second}");
    assert_eq!(second["count"], 3, "{second}");
    assert!(second.get("possibly_incomplete").is_none(), "{second}");
    bridge.shutdown();
}

#[test]
fn diagnostics_waits_for_second_wave_and_sorts() {
    let dir = temp_dir("diagnostics");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // Sync the file first so the fake publishes its two waves.
    let _ = bridge.call_tool("hover", hover_args(&ws));
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 2, "{result}");
    // Sorted by range: the wave-2 error (line 1) precedes line 4.
    assert_eq!(result["diagnostics"][0]["message"], "second wave error");
    assert_eq!(result["diagnostics"][0]["source"], "clippy");
    assert_eq!(result["diagnostics"][1]["message"], "first wave warning");
    assert_eq!(result["diagnostics"][0]["uri"], "file:///main.rs");
    bridge.shutdown();
}

#[test]
fn diagnostics_unscoped_presents_the_workspace() {
    // Regression (theodolite-bridge-fix, 2026-12-12): the fake's
    // "normal" mode publishes only for documents it is given, the
    // bacon-ls shape. An unscoped diagnostics call on a fresh
    // session presented nothing, so the settle predicate's
    // vacuous branch served the empty accumulation forever —
    // every lane that asked the workspace question got count 0
    // with the quiescence flag on. The bridge must present the
    // workspace's documents itself: no hover sync first here.
    let dir = temp_dir("unscoped-presents");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let args = serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"});
    let (is_error, result) = bridge.call_tool("diagnostics", args.clone());
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 2, "{result}");
    assert_eq!(result["diagnostics"][0]["message"], "second wave error");
    assert_eq!(result["diagnostics"][1]["message"], "first wave warning");
    // The settle completed on the publish evidence, so the result
    // is a proven answer, not a flagged one.
    assert!(result.get("possibly_incomplete").is_none(), "{result}");
    // Presentation is idempotent: a repeat unscoped call serves
    // the same accumulation without re-presentation churn.
    let (is_error, again) = bridge.call_tool("diagnostics", args);
    assert!(!is_error, "{again}");
    assert_eq!(again["count"], 2, "{again}");
    bridge.shutdown();
}

#[test]
fn pull_diagnostics_merge_with_push_provenance() {
    let dir = temp_dir("pull-merge");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "pull", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // Open the file so the fake pushes its push half.
    let _ = bridge.call_tool("hover", hover_args(&ws));
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    // 2 pushed + 2 pulled − 1 duplicate = 3 merged entries.
    assert_eq!(result["count"], 3, "{result}");
    let channels: Vec<&str> = result["channels"]
        .as_array()
        .expect("channels array")
        .iter()
        .map(|c| c.as_str().unwrap_or(""))
        .collect();
    assert_eq!(channels, vec!["pull", "push"]);
    let by_message = |message: &str| {
        result["diagnostics"]
            .as_array()
            .expect("diagnostics array")
            .iter()
            .find(|d| d["message"] == message)
            .unwrap_or_else(|| panic!("diagnostic {message:?} missing from {result}"))
            .clone()
    };
    // Sorted by range line: shared (1) < push only (4) < pull only (7).
    let lines: Vec<u64> = result["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .map(|d| d["range"]["start"]["line"].as_u64().unwrap_or(99))
        .collect();
    assert_eq!(lines, vec![1, 4, 7]);
    assert_eq!(by_message("in both channels")["channel"], "push+pull");
    assert_eq!(by_message("push only warning")["channel"], "push");
    assert_eq!(by_message("pull only error")["channel"], "pull");
    bridge.shutdown();
}

#[test]
fn session_status_reports_the_pinned_transcript() {
    let dir = temp_dir("status");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let _ = bridge.call_tool("hover", hover_args(&ws));
    let (is_error, result) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["actual_version"], FAKE_VERSION);
    assert_eq!(result["expected_version"], FAKE_VERSION);
    assert_eq!(result["phase"], "ready");
    assert_eq!(result["alive"], true);
    assert_eq!(result["open_documents"], 1);
    assert_eq!(result["config_hash"].as_str().map(str::len), Some(64));
    assert_eq!(result["toolchain_pin"], "nightly-2026-09-25");
    bridge.shutdown();
}

#[test]
fn double_run_is_byte_identical() {
    let run = |tag: &str| -> (String, String) {
        let dir = temp_dir(tag);
        let ws = make_workspace(&dir);
        let config = write_fake_config(&dir, "normal", "", &[]);
        let mut bridge = Bridge::spawn(&config);
        let (_, hover) = bridge.call_tool("hover", hover_args(&ws));
        let frame = bridge.request(
            "tools/call",
            serde_json::json!({
                "name": "diagnostics",
                "arguments": {"workspace": ws.to_string_lossy(), "server": "fake"}
            }),
        );
        let diagnostics_text = frame["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let frame = bridge.request(
            "tools/call",
            serde_json::json!({"name": "definition", "arguments": hover_args(&ws)}),
        );
        let definition_text = frame["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let _ = hover;
        bridge.shutdown();
        (diagnostics_text, definition_text)
    };
    let (diag_a, def_a) = run("det-a");
    let (diag_b, def_b) = run("det-b");
    assert_eq!(diag_a, diag_b, "diagnostics differ across cold runs");
    assert_eq!(def_a, def_b, "definitions differ across cold runs");
}

#[test]
fn definition_family_tools_shape_and_sort() {
    let dir = temp_dir("family");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // declaration: the fake answers a bare Location object.
    let (is_error, result) = bridge.call_tool("declaration", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1);
    assert_eq!(result["locations"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(result["locations"][0]["range"]["start"]["line"], 1);
    // type_definition: the fake answers a LocationLink; the shaped
    // range is the target *selection* range (line 2, chars 4..9),
    // not the broader target range.
    let (is_error, result) = bridge.call_tool("type_definition", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1);
    assert_eq!(result["locations"][0]["range"]["start"]["line"], 2);
    assert_eq!(result["locations"][0]["range"]["start"]["character"], 4);
    assert_eq!(result["locations"][0]["range"]["end"]["character"], 9);
    // implementation: scrambled order is canonicalized.
    let (is_error, result) = bridge.call_tool("implementation", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 2);
    assert_eq!(result["locations"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(result["locations"][1]["uri"], "file:///src/other.rs");
    bridge.shutdown();
}

#[test]
fn workspace_symbols_are_sorted_across_files() {
    let dir = temp_dir("workspace-symbols");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "workspace_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "query": "alpha"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 3);
    // The fake scrambles (other.rs first); the bridge sorts by the
    // SPEC §4.3 symbol key (uri, range, name, kind).
    let names: Vec<&str> = result["symbols"]
        .as_array()
        .expect("symbols array")
        .iter()
        .map(|s| s["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names, vec!["alpha_fn", "alpha_type", "beta_fn"]);
    assert_eq!(result["symbols"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(result["symbols"][0]["container"], "mod_a");
    assert_eq!(result["symbols"][2]["uri"], "file:///src/other.rs");
    bridge.shutdown();
}

#[test]
fn code_actions_lists_titles_kinds_and_payload_presence() {
    let dir = temp_dir("code-actions");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("code_actions", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 4, "{result}");
    // Sorted by title; presence flags per entry shape: CodeAction
    // with both payloads, command-only CodeAction, bare Command,
    // and a payload-free suggestion.
    let actions = result["actions"].as_array().expect("actions array");
    let titles: Vec<&str> = actions
        .iter()
        .map(|a| a["title"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        titles,
        vec![
            "Alphabet fix",
            "Fix the thing",
            "Legacy command",
            "Zulu refactor"
        ]
    );
    let by_title = |title: &str| {
        actions
            .iter()
            .find(|a| a["title"] == title)
            .unwrap_or_else(|| panic!("action {title:?} missing"))
            .clone()
    };
    assert_eq!(by_title("Fix the thing")["kind"], "quickfix");
    assert_eq!(by_title("Fix the thing")["has_edit"], true);
    assert_eq!(by_title("Fix the thing")["has_command"], true);
    assert_eq!(by_title("Alphabet fix")["has_edit"], false);
    assert_eq!(by_title("Alphabet fix")["has_command"], true);
    assert_eq!(by_title("Legacy command")["kind"], "");
    assert_eq!(by_title("Legacy command")["has_command"], true);
    assert_eq!(by_title("Zulu refactor")["has_edit"], false);
    assert_eq!(by_title("Zulu refactor")["has_command"], false);
    bridge.shutdown();
}

fn rename_args(ws: &Path, new_name: &str) -> serde_json::Value {
    serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake",
        "path": "main.rs", "line": 0, "character": 4, "new_name": new_name
    })
}

/// A deterministic digest of every file under `root` (relative
/// path + contents), for the writes-nothing proofs.
fn tree_digest(root: &Path) -> String {
    fn walk(dir: &Path, root: &Path, entries: &mut Vec<(String, Vec<u8>)>) {
        let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect();
        names.sort();
        for path in names {
            if path.is_dir() {
                walk(&path, root, entries);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("inside root")
                    .to_string_lossy()
                    .into_owned();
                entries.push((relative, std::fs::read(&path).expect("read file")));
            }
        }
    }
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    let mut material = Vec::new();
    for (relative, bytes) in &entries {
        material.extend_from_slice(relative.as_bytes());
        material.push(0);
        material.extend_from_slice(bytes);
        material.push(0);
    }
    theodolite::config::sha256_hex(&material)
}

#[test]
fn rename_preview_shapes_sorts_and_renders_old_text() {
    let dir = temp_dir("rename-preview");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("rename_preview", rename_args(&ws, "bar"));
    assert!(!is_error, "{result}");
    assert_eq!(result["applied"], false);
    assert_eq!(result["renameable"], true);
    assert_eq!(result["total_files"], 3);
    assert_eq!(result["total_edits"], 4);
    // Files sorted by URI; the fake scrambled both file and edit
    // order, so this ordering is the bridge's shaping.
    let files = result["files"].as_array().expect("files array");
    assert_eq!(files[0]["uri"], "file:///main.rs");
    assert_eq!(files[1]["uri"], "file:///src/lib.rs");
    assert_eq!(files[2]["uri"], "file:///src/other.rs");
    let main_edits = files[0]["edits"].as_array().expect("main edits");
    assert_eq!(main_edits.len(), 2);
    assert_eq!(main_edits[0]["range"]["start"]["line"], 0);
    assert_eq!(main_edits[0]["old_text"], "foo");
    assert_eq!(main_edits[0]["new_text"], "bar");
    assert_eq!(main_edits[1]["range"]["start"]["line"], 5);
    assert_eq!(main_edits[1]["old_text"], "foo");
    // Targets that do not exist on disk render old_text as null,
    // never as invented text.
    assert_eq!(files[1]["edits"][0]["old_text"], serde_json::Value::Null);
    bridge.shutdown();
}

#[test]
fn rename_preview_not_renameable_is_an_answer_not_an_error() {
    let dir = temp_dir("rename-not-renameable");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let mut arguments = rename_args(&ws, "bar");
    arguments["line"] = serde_json::json!(99);
    let (is_error, result) = bridge.call_tool("rename_preview", arguments);
    assert!(!is_error, "{result}");
    assert_eq!(result["applied"], false);
    assert_eq!(result["renameable"], false);
    assert_eq!(result["total_edits"], 0);
    bridge.shutdown();
}

#[test]
fn rename_preview_accepts_the_document_changes_shape() {
    let dir = temp_dir("rename-docchanges");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("rename_preview", rename_args(&ws, "docchanges"));
    assert!(!is_error, "{result}");
    assert_eq!(result["total_files"], 1);
    assert_eq!(result["total_edits"], 1);
    assert_eq!(result["files"][0]["uri"], "file:///main.rs");
    assert_eq!(result["files"][0]["edits"][0]["new_text"], "docchanges");
    assert_eq!(result["files"][0]["edits"][0]["old_text"], "foo");
    bridge.shutdown();
}

#[test]
fn session_restart_returns_a_fresh_transcript() {
    let dir = temp_dir("restart-ok");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let _ = bridge.call_tool("hover", hover_args(&ws));
    let (is_error, result) = bridge.call_tool(
        "session_restart",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["restarted"], true);
    assert_eq!(result["open_documents"], 0);
    let (is_error, _) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error);
    bridge.shutdown();
}

#[test]
fn rust_analyzer_real_server_smoke() {
    let Some((binary, version)) = find_rust_analyzer() else {
        eprintln!(
            "SKIP rust_analyzer_real_server_smoke: no rust-analyzer binary found \
             (checked $THEODOLITE_RA, rustup toolchains, ~/.cargo/bin)"
        );
        return;
    };
    let dir = temp_dir("ra");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rust-workspace");
    let ws = dir.join("ws");
    copy_tree(&fixture, &ws);
    let ws = ws.canonicalize().expect("canonical ws");
    let config_body = format!(
        "ready_timeout_ms = 180000\n[[server]]\nid = \"rust-analyzer\"\nbinary = \"{binary}\"\n\
         version_probe = [\"--version\"]\nexpect_version = \"{version}\"\n\
         languages = [\"rust\"]\nextensions = [\"rs\"]\nlanguage_ids = {{ rs = \"rust\" }}\n\
         readiness = \"quiescent\"\n\
         env = {{ PATH = \"{}:/usr/local/bin:/usr/bin:/bin\" }}\n",
        std::env::var("HOME").unwrap_or_default() + "/.cargo/bin"
    );
    let config = dir.join("ra.toml");
    std::fs::write(&config, config_body).expect("write ra config");
    let mut bridge = Bridge::spawn(&config);
    let position = serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "rust-analyzer",
        "path": "src/lib.rs", "line": 6, "character": 6
    });
    let (is_error, hover) = bridge.call_tool("hover", position.clone());
    assert!(!is_error, "hover failed: {hover}");
    assert!(
        hover["contents"] != serde_json::Value::Null,
        "hover was null: {hover}"
    );
    let (is_error, definition) = bridge.call_tool("definition", position);
    assert!(!is_error, "definition failed: {definition}");
    assert_eq!(definition["count"], 1, "{definition}");
    assert_eq!(definition["locations"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(definition["locations"][0]["range"]["start"]["line"], 1);
    bridge.shutdown();
}

fn find_rust_analyzer() -> Option<(String, String)> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("THEODOLITE_RA") {
        candidates.push(PathBuf::from(explicit));
    }
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(
            PathBuf::from(&home)
                .join(".rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/rust-analyzer"),
        );
        candidates.push(PathBuf::from(&home).join(".cargo/bin/rust-analyzer"));
    }
    for candidate in candidates {
        if !candidate.exists() {
            continue;
        }
        // A rustup proxy fails under the bridge's scrubbed env; the
        // probe here uses the ambient env only to learn the version
        // string — a proxy would then mismatch at bridge runtime and
        // the smoke would fail loudly, which is the honest outcome.
        // Prefer candidates whose scrubbed-env probe also succeeds.
        let scrubbed = Command::new(&candidate)
            .arg("--version")
            .env_clear()
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .output();
        if let Ok(output) = scrubbed
            && output.status.success()
        {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Some((candidate.to_string_lossy().into_owned(), version));
        }
    }
    None
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir copy target");
    for entry in std::fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("fixture entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

// --- Adversarial -------------------------------------------------------

#[test]
fn oversized_frame_is_rejected_as_malformed() {
    let dir = temp_dir("oversized");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "oversized", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    // In-flight callers get the malformed error itself; a caller
    // arriving after the death is recorded gets ServerDied carrying
    // the same detail. Both are typed; neither hangs.
    let code = Bridge::error_code(&result);
    assert!(
        code == "MalformedServerTraffic" || code == "ServerDied",
        "unexpected code {code}: {result}"
    );
    let (_, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert_eq!(status["phase"], "dead", "{status}");
    let detail = status["dead_detail"].as_str().unwrap_or("");
    assert!(detail.contains("MAX_FRAME_BYTES"), "detail: {detail}");
    bridge.shutdown();
}

#[test]
fn garbage_frame_marks_the_session_dead() {
    let dir = temp_dir("garbage");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "garbage", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    let code = Bridge::error_code(&result);
    assert!(
        code == "MalformedServerTraffic" || code == "ServerDied",
        "unexpected code {code}: {result}"
    );
    let (_, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert_eq!(status["phase"], "dead", "{status}");
    bridge.shutdown();
}

#[test]
fn truncated_frame_marks_the_session_dead() {
    let dir = temp_dir("truncated");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "truncated", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    let code = Bridge::error_code(&result);
    assert!(
        code == "MalformedServerTraffic" || code == "ServerDied",
        "unexpected code {code}: {result}"
    );
    bridge.shutdown();
}

#[test]
fn unknown_response_id_kills_the_session() {
    let dir = temp_dir("unknown-id");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "unknown-id", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    let code = Bridge::error_code(&result);
    assert!(
        code == "MalformedServerTraffic" || code == "ServerDied",
        "unexpected code {code}: {result}"
    );
    let (_, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert_eq!(status["phase"], "dead", "{status}");
    let detail = status["dead_detail"].as_str().unwrap_or("");
    assert!(detail.contains("unknown id 9999"), "detail: {detail}");
    bridge.shutdown();
}

#[test]
fn crash_mid_request_then_dead_then_restart_recovers() {
    let dir = temp_dir("crash");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "crash", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerDied");
    // No silent respawn: the next call gets ServerDied too.
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerDied");
    // The explicit restart is the only respawn path.
    let (is_error, result) = bridge.call_tool(
        "session_restart",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["restarted"], true);
    bridge.shutdown();
}

#[test]
fn slow_server_request_times_out_with_typed_error() {
    let dir = temp_dir("slow");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "slow", "request_timeout_ms = 1500", &[]);
    let mut bridge = Bridge::spawn(&config);
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerTimeout");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "timeout path must be bounded"
    );
    bridge.shutdown();
}

#[test]
fn oversized_references_yield_result_too_large_with_true_count() {
    let dir = temp_dir("bigrefs");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "bigrefs", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("references", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ResultTooLarge");
    assert_eq!(result["error"]["items"], 1500);
    assert_eq!(result["error"]["budget_bytes"], 65_536);
    bridge.shutdown();
}

#[test]
fn workspace_escape_arguments_are_refused() {
    let dir = temp_dir("escape-args");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    for bad_path in ["../outside.rs", "/etc/passwd", "main.rs/../../etc/passwd"] {
        let (is_error, result) = bridge.call_tool(
            "hover",
            serde_json::json!({
                "workspace": ws.to_string_lossy(), "server": "fake",
                "path": bad_path, "line": 0, "character": 0
            }),
        );
        assert!(is_error, "path {bad_path} was not refused: {result}");
        assert_eq!(
            Bridge::error_code(&result),
            "WorkspaceEscape",
            "path {bad_path}"
        );
    }
    bridge.shutdown();
}

#[test]
fn mutation_tools_are_absent_and_unregistered() {
    let dir = temp_dir("gate-posture");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let frame = bridge.request("tools/list", serde_json::json!({}));
    let names: Vec<&str> = frame["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        names,
        vec![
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
            "session_restart",
            "format_document",
            "dap_run",
            "scip_index",
            "scip_query"
        ]
    );
    for forbidden in [
        "code_action_apply",
        "rename_apply",
        "rename_symbol",
        "edit_file",
    ] {
        let (is_error, result) = bridge.call_tool(forbidden, hover_args(&ws));
        assert!(is_error, "{forbidden} unexpectedly succeeded");
        assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    }
    bridge.shutdown();
}

#[test]
fn apply_edit_push_is_refused_and_logged() {
    let dir = temp_dir("applyedit");
    let ws = make_workspace(&dir);
    let state_file = dir.join("fake-state.log");
    let config = write_fake_config(
        &dir,
        "applyedit",
        "",
        &[("FAKE_LSP_STATE_FILE", state_file.to_str().expect("utf8"))],
    );
    let mut bridge = Bridge::spawn(&config);
    let _ = bridge.call_tool("hover", hover_args(&ws));
    // The fake logs the bridge's refusal asynchronously; poll briefly.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut logged = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&state_file) {
            logged = text;
            if logged.contains("applyedit_response") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        logged.contains("applyedit_response error:-32001"),
        "fake never logged a refusal; state file: {logged:?}"
    );
    let (_, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(
        status["protocol_violations"].as_u64().unwrap_or(0) >= 1,
        "violation not recorded in transcript: {status}"
    );
    bridge.shutdown();
}

#[test]
fn fifth_session_key_is_a_loud_error_not_an_eviction() {
    let dir = temp_dir("session-limit");
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let mut workspaces: Vec<PathBuf> = Vec::new();
    for index in 0..5 {
        let sub = dir.join(format!("case-{index}"));
        std::fs::create_dir_all(&sub).expect("mkdir case");
        workspaces.push(make_workspace(&sub));
    }
    for ws in &workspaces[..4] {
        let (is_error, result) = bridge.call_tool("hover", hover_args(ws));
        assert!(!is_error, "{result}");
    }
    let (is_error, result) = bridge.call_tool("hover", hover_args(&workspaces[4]));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "SessionLimit");
    bridge.shutdown();
}

#[test]
fn workspace_symbols_over_budget_reports_true_count() {
    let dir = temp_dir("workspace-symbols-budget");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "workspace_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "query": "huge"
        }),
    );
    assert!(is_error, "{result}");
    // Typed overflow with the true count — not a truncated list.
    // The budget named is the 1 MiB symbol budget (B2), not the
    // general 64 KiB result budget.
    assert_eq!(Bridge::error_code(&result), "ResultTooLarge");
    assert_eq!(result["error"]["items"], 10_000);
    assert_eq!(result["error"]["budget_bytes"], 1_048_576);
    assert!(result.get("symbols").is_none(), "partial payload leaked");
    bridge.shutdown();
}

#[test]
fn workspace_symbols_many_returns_completely_with_stated_bound() {
    // B2 validation: 1 500 workspace symbols overflowed the old
    // 64 KiB budget; under the symbol budget they return whole,
    // with the bound stated in the envelope.
    let dir = temp_dir("workspace-symbols-many");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "workspace_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "query": "many"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1500, "{result}");
    assert_eq!(result["budget_bytes"], 1_048_576, "{result}");
    bridge.shutdown();
}

#[test]
fn document_symbols_large_outline_returns_completely_with_stated_bound() {
    // B2 validation (the Diver client.lua shape): a 600-symbol
    // outline exceeds the general 64 KiB budget and was refused
    // whole before B2; under the symbol budget it returns
    // complete, bound stated in the envelope.
    let dir = temp_dir("symbols-big");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "bigsymbols", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 600, "{result}");
    assert_eq!(result["budget_bytes"], 1_048_576, "{result}");
    assert_eq!(result["symbols"][0]["name"], "sym_0");
    assert_eq!(result["symbols"][599]["name"], "sym_599");
    bridge.shutdown();
}

#[test]
fn document_symbols_huge_outline_is_typed_overflow_with_symbol_budget() {
    // B2 adversarial: past even the symbol budget, the answer is
    // the typed refusal carrying the true count and the symbol
    // budget — never a silently truncated outline.
    let dir = temp_dir("symbols-huge");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "hugesymbols", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ResultTooLarge");
    assert_eq!(result["error"]["items"], 10_000);
    assert_eq!(result["error"]["budget_bytes"], 1_048_576);
    assert!(result.get("symbols").is_none(), "partial payload leaked");
    bridge.shutdown();
}

#[test]
fn code_actions_payloads_never_reach_the_result() {
    let dir = temp_dir("code-actions-secrecy");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let frame = bridge.request(
        "tools/call",
        serde_json::json!({"name": "code_actions", "arguments": hover_args(&ws)}),
    );
    let text = frame["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    // Neither the edit body, the command id, nor the command's
    // arguments may appear anywhere in the rendered result.
    for marker in [
        "PAYLOAD-MARKER-EDIT",
        "PAYLOAD-MARKER-COMMAND",
        "secret.command.id",
        "legacy.cmd",
        "newText",
    ] {
        assert!(!text.contains(marker), "payload marker {marker:?} leaked");
    }
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("result JSON");
    for action in parsed["actions"].as_array().expect("actions array") {
        let keys: Vec<&str> = action
            .as_object()
            .expect("action object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec!["has_command", "has_edit", "kind", "title"],
            "action keys drifted: {keys:?}"
        );
    }
    bridge.shutdown();
}

#[test]
fn code_actions_empty_is_distinct_from_unsupported() {
    let dir = temp_dir("code-actions-empty");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // Line 99 is the fake's no-actions region: a valid empty list.
    let (is_error, result) = bridge.call_tool(
        "code_actions",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake",
            "path": "main.rs", "line": 99, "character": 0
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 0);
    bridge.shutdown();
    // A server that does not advertise the provider gets the typed
    // unsupported error instead — the two answers never blur.
    let dir = temp_dir("code-actions-unsupported");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("code_actions", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    bridge.shutdown();
}

#[test]
fn workspace_symbols_unsupported_is_typed() {
    let dir = temp_dir("workspace-symbols-unsupported");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "workspace_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "query": ""
        }),
    );
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    bridge.shutdown();
}

#[test]
fn definition_family_unsupported_is_typed_not_empty() {
    let dir = temp_dir("family-unsupported");
    let ws = make_workspace(&dir);
    // The normal fake advertises no providers at all.
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    for tool in ["declaration", "type_definition", "implementation"] {
        let (is_error, result) = bridge.call_tool(tool, hover_args(&ws));
        assert!(is_error, "{tool} unexpectedly succeeded: {result}");
        assert_eq!(
            Bridge::error_code(&result),
            "UnsupportedMethod",
            "{tool}: {result}"
        );
    }
    bridge.shutdown();
}

fn listed_tool_names(bridge: &mut Bridge) -> Vec<String> {
    let frame = bridge.request("tools/list", serde_json::json!({}));
    frame["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn mutation_tools_register_only_for_an_allowlisted_identity() {
    let dir = temp_dir("gate-registration");
    let ws = make_workspace(&dir);
    let config = write_fake_config(
        &dir,
        "rich",
        "mutation = \"gated\"\nmutation_allowlist = [\"alice\"]",
        &[],
    );
    // No handshake identity at all: fail closed, no mutation tools.
    let mut bridge = Bridge::spawn(&config);
    let names = listed_tool_names(&mut bridge);
    assert_eq!(names.len(), 19, "{names:?}");
    assert!(!names.iter().any(|n| n == "code_action_apply"));
    let (is_error, result) = bridge.call_tool(
        "code_action_apply",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "handle": "act-1"
        }),
    );
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    bridge.shutdown();
    // A named but non-allowlisted client: same absence.
    let mut bridge = Bridge::spawn_as(&config, Some("mallory"));
    let names = listed_tool_names(&mut bridge);
    assert_eq!(names.len(), 19, "{names:?}");
    bridge.shutdown();
    // The allowlisted client: both mutation tools register, and the
    // session transcript records the registration decision inputs.
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let names = listed_tool_names(&mut bridge);
    assert_eq!(names.len(), 21, "{names:?}");
    assert!(names.iter().any(|n| n == "code_action_apply"));
    assert!(names.iter().any(|n| n == "rename_apply"));
    let _ = bridge.call_tool("hover", hover_args(&ws));
    let (is_error, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{status}");
    assert_eq!(status["client_identity"], "alice");
    assert_eq!(status["mutation_registered"], true);
    assert_eq!(status["mutation"], "gated");
    bridge.shutdown();
}

#[test]
fn ambiguous_mutation_config_refuses_to_start() {
    let dir = temp_dir("gate-config-refusal");
    let _ = make_workspace(&dir);
    for (tag, extra_top) in [
        ("gated-no-list", "mutation = \"gated\""),
        ("list-while-off", "mutation_allowlist = [\"alice\"]"),
    ] {
        let config = write_fake_config(&dir, "normal", extra_top, &[]);
        let mut child = Command::new(bridge_bin())
            .arg("--config")
            .arg(&config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn bridge");
        drop(child.stdin.take());
        let output = child.wait_with_output().expect("bridge exits");
        assert!(
            !output.status.success(),
            "{tag}: bridge started on an ambiguous posture"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("ConfigInvalid"),
            "{tag}: stderr lacks the typed refusal: {stderr}"
        );
    }
}

const GATED_TOP: &str = "mutation = \"gated\"\nmutation_allowlist = [\"alice\"]";

/// A workspace whose `src/lib.rs` is the fake's code-action edit
/// target: `pub fn lib_thing() {}` puts bytes 4..6 ("fn") inside
/// the fixture edit's range.
fn make_apply_workspace(dir: &Path) -> PathBuf {
    let root = make_workspace(dir);
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(root.join("src/lib.rs"), "pub fn lib_thing() {}\n").expect("write lib.rs");
    root
}

fn actions_args(ws: &Path, line: u64) -> serde_json::Value {
    serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs",
        "line": line, "character": 0, "end_line": line, "end_character": 0
    })
}

fn listed_handle(result: &serde_json::Value, title: &str) -> String {
    result["actions"]
        .as_array()
        .expect("actions array")
        .iter()
        .find(|action| action["title"] == title)
        .and_then(|action| action["handle"].as_str())
        .unwrap_or_else(|| panic!("no handle minted for {title:?} in {result}"))
        .to_string()
}

fn apply_args(ws: &Path, handle: &str) -> serde_json::Value {
    serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "handle": handle
    })
}

#[test]
fn code_action_apply_applies_the_listed_edit() {
    let dir = temp_dir("apply-basic");
    let ws = make_apply_workspace(&dir);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let (is_error, result) = bridge.call_tool("code_actions", actions_args(&ws, 0));
    assert!(!is_error, "{result}");
    // The gated listing mints handles but STILL carries no payload.
    let text = result.to_string();
    assert!(!text.contains("PAYLOAD-MARKER-EDIT"), "{text}");
    assert!(!text.contains("newText"), "{text}");
    // Command-carrying actions mint no handle.
    let bare = result["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["title"] == "Legacy command")
        .expect("bare command listed");
    assert!(bare.get("handle").is_none(), "{bare}");
    let handle = listed_handle(&result, "Fix the thing");
    assert!(handle.starts_with("act-"), "{handle}");
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(!is_error, "{result}");
    assert_eq!(result["applied"], true);
    assert_eq!(result["total_edits"], 1);
    assert_eq!(result["files"][0]["uri"], "file:///src/lib.rs");
    assert_eq!(result["files"][0]["edits_applied"], 1);
    let content = std::fs::read_to_string(ws.join("src/lib.rs")).expect("read applied lib.rs");
    assert!(content.contains("PAYLOAD-MARKER-EDIT"), "{content}");
    assert!(content.contains("lib_thing"), "{content}");
    // The decision is in the transcript, metadata only.
    let (is_error, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{status}");
    let logged = status["gate_decisions"]
        .as_array()
        .expect("gate log array")
        .iter()
        .any(|entry| entry["tool"] == "code_action_apply" && entry["decision"] == "allow");
    assert!(logged, "{status}");
    bridge.shutdown();
}

#[test]
fn code_action_apply_refuses_forged_replayed_and_hand_edits() {
    let dir = temp_dir("apply-forgery");
    let ws = make_apply_workspace(&dir);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let (_, result) = bridge.call_tool("code_actions", actions_args(&ws, 0));
    let handle = listed_handle(&result, "Fix the thing");
    // A forged handle: typed GateDenied, logged.
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, "act-999"));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "GateDenied", "{result}");
    // A caller-supplied edit riding alongside the real handle:
    // refused as an argument error before anything is decided.
    let mut args = apply_args(&ws, &handle);
    args["edit"] = serde_json::json!({"changes": {}});
    let (is_error, result) = bridge.call_tool("code_action_apply", args);
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "InvalidArgument", "{result}");
    // The real apply succeeds exactly once...
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(!is_error, "{result}");
    // ...and its replay is a typed GateDenied (single-use).
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "GateDenied", "{result}");
    let text = result.to_string();
    assert!(text.contains("single-use"), "{text}");
    bridge.shutdown();
}

#[test]
fn code_action_apply_refuses_a_stale_handle_after_drift() {
    let dir = temp_dir("apply-stale");
    let ws = make_apply_workspace(&dir);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let (_, result) = bridge.call_tool("code_actions", actions_args(&ws, 0));
    let handle = listed_handle(&result, "Fix the thing");
    // The target changes between listing and apply.
    std::fs::write(ws.join("src/lib.rs"), "pub fn drifted() {}\n").expect("drift lib.rs");
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "GateDenied", "{result}");
    let text = result.to_string();
    assert!(text.contains("changed since"), "{text}");
    // Nothing was written by the bridge: the file is the drift.
    let content = std::fs::read_to_string(ws.join("src/lib.rs")).expect("read lib.rs");
    assert_eq!(content, "pub fn drifted() {}\n");
    bridge.shutdown();
}

#[test]
fn code_action_apply_refuses_escaping_and_overlapping_edit_sets() {
    let dir = temp_dir("apply-hostile");
    let ws = make_apply_workspace(&dir);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let passwd_before = std::fs::read("/etc/passwd").expect("read /etc/passwd");
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    // Escaping edit set: refused at the boundary, nothing written.
    let (_, result) = bridge.call_tool("code_actions", actions_args(&ws, 42));
    let handle = listed_handle(&result, "Escape fix");
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "WorkspaceEscape", "{result}");
    assert_eq!(
        std::fs::read("/etc/passwd").expect("re-read"),
        passwd_before
    );
    // Overlapping edits: refused whole, target untouched.
    let (_, result) = bridge.call_tool("code_actions", actions_args(&ws, 43));
    let handle = listed_handle(&result, "Overlap fix");
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws, &handle));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "InvalidArgument", "{result}");
    let content = std::fs::read_to_string(ws.join("src/lib.rs")).expect("read lib.rs");
    assert_eq!(content, "pub fn lib_thing() {}\n");
    bridge.shutdown();
}

#[test]
fn code_action_handles_are_session_scoped() {
    let dir = temp_dir("apply-cross-session");
    let ws_one = make_apply_workspace(&dir.join("one"));
    let ws_two = make_apply_workspace(&dir.join("two"));
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let (_, result) = bridge.call_tool("code_actions", actions_args(&ws_one, 0));
    let handle = listed_handle(&result, "Fix the thing");
    // The handle exists only in session one's store; naming
    // session two's workspace is a typed GateDenied (missing).
    let (is_error, result) = bridge.call_tool("code_action_apply", apply_args(&ws_two, &handle));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "GateDenied", "{result}");
    let content = std::fs::read_to_string(ws_two.join("src/lib.rs")).expect("read two lib.rs");
    assert_eq!(content, "pub fn lib_thing() {}\n");
    bridge.shutdown();
}

/// Give the fake workspace real rename targets matching the
/// fixture edit ranges: `src/lib.rs` line 2 starts with `foo`,
/// `src/other.rs` line 5 starts with `foo`.
fn make_rename_targets(ws: &Path) {
    std::fs::create_dir_all(ws.join("src")).expect("mkdir src");
    std::fs::write(ws.join("src/lib.rs"), "aaa\nbbb\nfoo();\n").expect("write lib.rs");
    std::fs::write(ws.join("src/other.rs"), "l0\nl1\nl2\nl3\nl4\nfoo();\n")
        .expect("write other.rs");
}

#[test]
fn rename_apply_applies_the_previewed_set() {
    let dir = temp_dir("rename-apply-basic");
    let ws = make_workspace(&dir);
    make_rename_targets(&ws);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let (is_error, preview) = bridge.call_tool("rename_preview", rename_args(&ws, "bar"));
    assert!(!is_error, "{preview}");
    let (is_error, result) = bridge.call_tool("rename_apply", rename_args(&ws, "bar"));
    assert!(!is_error, "{result}");
    assert_eq!(result["applied"], true);
    assert_eq!(result["renameable"], true);
    // The applied set is exactly the previewed set.
    let preview_uris: Vec<&str> = preview["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["uri"].as_str().unwrap())
        .collect();
    let applied_uris: Vec<&str> = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["uri"].as_str().unwrap())
        .collect();
    assert_eq!(preview_uris, applied_uris);
    assert_eq!(result["total_edits"], preview["total_edits"]);
    for file in result["files"].as_array().unwrap() {
        assert_eq!(file["edits"], file["edits_applied"], "{file}");
    }
    // Contents on disk carry the rename at every fixture site.
    let main = std::fs::read_to_string(ws.join("main.rs")).expect("read main.rs");
    assert!(main.contains("fn bar()"), "{main}");
    assert!(main.contains("let value = bar();"), "{main}");
    let lib = std::fs::read_to_string(ws.join("src/lib.rs")).expect("read lib.rs");
    assert!(lib.contains("bar();"), "{lib}");
    let other = std::fs::read_to_string(ws.join("src/other.rs")).expect("read other.rs");
    assert!(other.contains("bar();"), "{other}");
    bridge.shutdown();
}

#[test]
fn rename_apply_refuses_when_a_target_drifts_mid_compute() {
    let dir = temp_dir("rename-apply-drift");
    let ws = make_workspace(&dir);
    make_rename_targets(&ws);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    // The fake's "drift" hook rewrites main.rs on disk while the
    // rename is being computed; the gate must refuse the whole
    // rename and write nothing anywhere.
    let (is_error, result) = bridge.call_tool("rename_apply", rename_args(&ws, "drift"));
    assert!(is_error);
    assert_eq!(Bridge::error_code(&result), "GateDenied", "{result}");
    let main = std::fs::read_to_string(ws.join("main.rs")).expect("read main.rs");
    assert_eq!(main, "drifted under the bridge\n");
    let lib = std::fs::read_to_string(ws.join("src/lib.rs")).expect("read lib.rs");
    assert_eq!(lib, "aaa\nbbb\nfoo();\n");
    let other = std::fs::read_to_string(ws.join("src/other.rs")).expect("read other.rs");
    assert_eq!(other, "l0\nl1\nl2\nl3\nl4\nfoo();\n");
    bridge.shutdown();
}

#[test]
fn rename_apply_refuses_escaping_fileop_and_overlapping_sets() {
    let dir = temp_dir("rename-apply-hostile");
    let ws = make_workspace(&dir);
    make_rename_targets(&ws);
    let config = write_fake_config(&dir, "rich", GATED_TOP, &[]);
    let mut bridge = Bridge::spawn_as(&config, Some("alice"));
    let before = std::fs::read_to_string(ws.join("main.rs")).expect("read main.rs");
    for (new_name, code) in [
        ("escape", "WorkspaceEscape"),
        ("fileops", "UnsupportedMethod"),
        ("overlap", "InvalidArgument"),
    ] {
        let (is_error, result) = bridge.call_tool("rename_apply", rename_args(&ws, new_name));
        assert!(is_error, "{new_name}: {result}");
        assert_eq!(Bridge::error_code(&result), code, "{new_name}: {result}");
        let after = std::fs::read_to_string(ws.join("main.rs")).expect("re-read main.rs");
        assert_eq!(after, before, "{new_name} wrote into main.rs");
    }
    bridge.shutdown();
}

#[test]
fn rename_preview_writes_nothing_even_for_hostile_edit_sets() {
    let dir = temp_dir("rename-no-writes");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let before = tree_digest(&ws);
    // A normal preview, a documentChanges preview, and two refused
    // previews: none of them may touch the tree.
    let (is_error, _) = bridge.call_tool("rename_preview", rename_args(&ws, "bar"));
    assert!(!is_error);
    let (is_error, _) = bridge.call_tool("rename_preview", rename_args(&ws, "docchanges"));
    assert!(!is_error);
    let (is_error, _) = bridge.call_tool("rename_preview", rename_args(&ws, "fileops"));
    assert!(is_error);
    let (is_error, _) = bridge.call_tool("rename_preview", rename_args(&ws, "huge"));
    assert!(is_error);
    assert_eq!(tree_digest(&ws), before, "a preview wrote to the tree");
    bridge.shutdown();
}

#[test]
fn rename_preview_unsupported_is_typed_not_empty() {
    let dir = temp_dir("rename-unsupported");
    let ws = make_workspace(&dir);
    // The normal fake advertises no renameProvider.
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("rename_preview", rename_args(&ws, "bar"));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    bridge.shutdown();
}

#[test]
fn rename_preview_file_operation_is_a_typed_refusal() {
    let dir = temp_dir("rename-fileops");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("rename_preview", rename_args(&ws, "fileops"));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "UnsupportedMethod");
    let detail = result["error"]["message"].as_str().unwrap_or("");
    assert!(detail.contains("file rename operation"), "{result}");
    bridge.shutdown();
}

#[test]
fn rename_preview_huge_edit_set_is_result_too_large() {
    let dir = temp_dir("rename-huge");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "rich", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("rename_preview", rename_args(&ws, "huge"));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ResultTooLarge");
    assert_eq!(result["error"]["items"], 1500);
    bridge.shutdown();
}

#[test]
fn version_on_stderr_is_accepted_via_fallback() {
    // The serve-d shape (parity finding, 2026-10-26): the binary
    // prints its version on stderr and nothing on stdout. The
    // probe compares the version text the binary prints, so the
    // session must start and report the pinned transcript.
    let dir = temp_dir("version-stderr");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "stderrver", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error, "{result}");
    let (is_error, result) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["actual_version"], FAKE_VERSION);
    assert_eq!(result["phase"], "ready");
    bridge.shutdown();
}

#[test]
fn version_mismatch_is_refused_before_any_session() {
    let dir = temp_dir("version");
    let ws = make_workspace(&dir);
    let config = write_fake_config_version(&dir, "normal", "", &[], "theodolite-fake-lsp 9.9.9");
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerVersionMismatch");
    bridge.shutdown();
}

#[test]
fn orphan_gate_no_survivors_after_bridge_sigkill() {
    let dir = temp_dir("orphan");
    let ws = make_workspace(&dir);
    let pid_file = dir.join("fake.pid");
    let config = write_fake_config(
        &dir,
        "normal",
        "",
        &[("FAKE_LSP_PID_FILE", pid_file.to_str().expect("utf8"))],
    );
    let mut bridge = Bridge::spawn(&config);
    let (is_error, _) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error);
    // Wait for the fake to record its pid, then SIGKILL the bridge.
    let deadline = Instant::now() + Duration::from_secs(5);
    let fake_pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "fake never wrote its pid file");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        Path::new(&format!("/proc/{fake_pid}")).exists(),
        "fake server is not running before the kill"
    );
    bridge.child.kill().expect("SIGKILL the bridge");
    let _ = bridge.child.wait();
    // The pdeathsig discipline must take the fake down with it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Path::new(&format!("/proc/{fake_pid}")).exists() {
        assert!(
            Instant::now() < deadline,
            "fake server (pid {fake_pid}) survived the bridge's SIGKILL by >5 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

// --- P4: process-tree ownership and the settle revisit -----------------

fn wait_pid_file(path: &Path, label: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "{label} never wrote its pid file"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn assert_pid_gone(pid: u32, label: &str) {
    // Poll-based: an already-dead pid is success, not a failed
    // precondition — the tree kill may legitimately complete before
    // the first check runs.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            Instant::now() < deadline,
            "{label} (pid {pid}) survived by >5 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn assert_pid_running(pid: u32, label: &str) {
    assert!(
        Path::new(&format!("/proc/{pid}")).exists(),
        "{label} (pid {pid}) is not running"
    );
}

/// Spawn a bridge over a `daemon`-mode fake, start the session, and
/// return (bridge, fake pid, daemon pid, supervisor pid).
fn daemon_tree(tag: &str) -> (Bridge, PathBuf, u32, u32, u32) {
    let dir = temp_dir(tag);
    let ws = make_workspace(&dir);
    let fake_pid_file = dir.join("fake.pid");
    let daemon_pid_file = dir.join("daemon.pid");
    let config = write_fake_config(
        &dir,
        "daemon",
        "",
        &[
            ("FAKE_LSP_PID_FILE", fake_pid_file.to_str().expect("utf8")),
            (
                "FAKE_LSP_DAEMON_PID_FILE",
                daemon_pid_file.to_str().expect("utf8"),
            ),
        ],
    );
    let mut bridge = Bridge::spawn(&config);
    let (is_error, _) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error);
    let fake_pid = wait_pid_file(&fake_pid_file, "fake server");
    let daemon_pid = wait_pid_file(&daemon_pid_file, "leaked daemon");
    let (is_error, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{status}");
    let supervisor_pid = status["pid"].as_u64().expect("supervisor pid") as u32;
    assert_ne!(supervisor_pid, fake_pid, "status pid must be the tree root");
    // The whole tree is alive before any kill: supervisor, server,
    // and the leaked daemon all exist right now.
    assert_pid_running(supervisor_pid, "supervisor");
    assert_pid_running(fake_pid, "fake server");
    assert_pid_running(daemon_pid, "leaked daemon");
    (bridge, ws, fake_pid, daemon_pid, supervisor_pid)
}

#[test]
fn tree_gate_restart_kills_server_and_leaked_daemon() {
    let (mut bridge, ws, fake_pid, daemon_pid, _supervisor) = daemon_tree("tree-restart");
    let (is_error, result) = bridge.call_tool(
        "session_restart",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake"}),
    );
    assert!(!is_error, "{result}");
    // The old tree is gone entirely — server AND the daemon it
    // leaked into the session's process group.
    assert_pid_gone(fake_pid, "old fake server");
    assert_pid_gone(daemon_pid, "old leaked daemon");
    // And the fresh session works.
    let (is_error, _) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error);
    bridge.shutdown();
}

#[test]
fn tree_gate_bridge_eof_kills_the_whole_tree() {
    let (bridge, _ws, fake_pid, daemon_pid, supervisor_pid) = daemon_tree("tree-eof");
    bridge.shutdown();
    assert_pid_gone(supervisor_pid, "supervisor");
    assert_pid_gone(fake_pid, "fake server");
    assert_pid_gone(daemon_pid, "leaked daemon");
}

#[test]
fn tree_gate_bridge_sigkill_kills_the_whole_tree() {
    let (mut bridge, _ws, fake_pid, daemon_pid, supervisor_pid) = daemon_tree("tree-sigkill");
    bridge.child.kill().expect("SIGKILL the bridge");
    let _ = bridge.child.wait();
    // No LSP shutdown can run after SIGKILL: the supervisor's
    // bridge-liveness poll is the guarantee, and it must reap the
    // server and the leaked daemon, then exit itself.
    assert_pid_gone(daemon_pid, "leaked daemon");
    assert_pid_gone(fake_pid, "fake server");
    assert_pid_gone(supervisor_pid, "supervisor");
}

#[test]
fn tree_gate_bridge_sigterm_kills_the_whole_tree() {
    let (mut bridge, _ws, fake_pid, daemon_pid, supervisor_pid) = daemon_tree("tree-sigterm");
    let bridge_pid = bridge.child.id();
    let status = Command::new("/bin/kill")
        .arg("-TERM")
        .arg("--")
        .arg(bridge_pid.to_string())
        .status()
        .expect("send SIGTERM to the bridge");
    assert!(status.success());
    let _ = bridge.child.wait();
    assert_pid_gone(daemon_pid, "leaked daemon");
    assert_pid_gone(fake_pid, "fake server");
    assert_pid_gone(supervisor_pid, "supervisor");
}

#[test]
fn diagnostics_waits_for_the_late_first_publish() {
    let dir = temp_dir("late-publish");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "late-publish", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // No warm-up call: the diagnostics call itself syncs the file,
    // and the fake publishes ~3 s after didOpen (the P2 Finding 3
    // shape). The v1 predicate settled at generation 0 in ~0.5 s
    // and returned an empty set; the evidence predicate must wait
    // for the publish and return it.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(
        result["diagnostics"][0]["message"],
        "late arrival diagnostic"
    );
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "diagnostics returned after {elapsed:?}; it did not wait for the publish"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_scoped_progress_evidence_does_not_settle_before_the_publish() {
    let dir = temp_dir("progress-late");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "progress-late", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // The fake completes its $/progress window immediately and
    // publishes ~3 s after didOpen (the silent-zero shape measured
    // live 2026-12-29). Liveness evidence alone settled the scoped
    // read in ~0.5 s with a confident empty set; the cured
    // predicate waits for the scoped document's publish.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(result["diagnostics"][0]["code"], "late_code", "{result}");
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "diagnostics returned after {elapsed:?}; it settled on progress evidence"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_pull_stale_refreshes_after_the_save_driven_republish() {
    let dir = temp_dir("pull-stale");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "pull-stale", "ready_timeout_ms = 30000\n", &[]);
    let mut bridge = Bridge::spawn(&config);
    let args = serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
    });
    let (is_error, first) = bridge.call_tool("diagnostics", args.clone());
    assert!(!is_error, "{first}");
    assert_eq!(first["count"], 1, "{first}");
    assert_eq!(first["diagnostics"][0]["code"], "stale_code", "{first}");
    // The edit alone refreshes nothing in the fake's store (the
    // rust-analyzer flycheck shape, measured live 2026-12-29): only
    // the didSave the bridge asserts after the didChange drives
    // the republication, ~2 s later. Before the cure the second
    // call answered the superseded set at once; the cured bridge
    // waits for the republish and answers the fresh set only.
    std::fs::write(
        ws.join("main.rs"),
        "fn main() { let x: i32 = 2; }\n",
    )
    .expect("rewrite fixture");
    let started = Instant::now();
    let (is_error, second) = bridge.call_tool("diagnostics", args);
    let elapsed = started.elapsed();
    assert!(!is_error, "{second}");
    assert_eq!(second["count"], 1, "{second}");
    assert_eq!(second["diagnostics"][0]["code"], "fresh_code", "{second}");
    assert!(
        elapsed >= Duration::from_millis(1_500),
        "diagnostics returned after {elapsed:?}; it did not wait for the republish"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_save_restart_run_completes_when_saves_stop_restarting_it() {
    let dir = temp_dir("save-restart");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "save-restart", "ready_timeout_ms = 30000\n", &[]);
    let mut bridge = Bridge::spawn(&config);
    let args = serde_json::json!({
        "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
    });
    let (is_error, first) = bridge.call_tool("diagnostics", args.clone());
    assert!(!is_error, "{first}");
    assert_eq!(first["count"], 1, "{first}");
    assert_eq!(first["diagnostics"][0]["code"], "stale_code", "{first}");
    // The edit's save starts the fake's ~4 s check run. A bridge
    // that re-asserts didSave on its 2 s cadence restarts the run
    // with every assertion — the scale livelock measured live
    // 2026-12-29 (rust-analyzer flycheck on the 72-member lumen
    // tree: 151 restarts, zero publishes in one 300 s window) —
    // and this wait starves to ServerNotReady at the ready
    // deadline. The cured bridge defers the re-assertion while
    // the run's progress token is open; the first run completes,
    // publishes the fresh set, and the call answers it.
    std::fs::write(ws.join("main.rs"), "fn main() { let x: i32 = 2; }\n").expect("rewrite fixture");
    let started = Instant::now();
    let (is_error, second) = bridge.call_tool("diagnostics", args);
    let elapsed = started.elapsed();
    assert!(!is_error, "{second}");
    assert_eq!(second["count"], 1, "{second}");
    assert_eq!(second["diagnostics"][0]["code"], "fresh_code", "{second}");
    assert!(
        elapsed >= Duration::from_millis(3_500),
        "diagnostics returned after {elapsed:?}; it did not wait out the check run"
    );
    assert!(
        elapsed < Duration::from_secs(25),
        "diagnostics took {elapsed:?}; the run starved toward the ready deadline"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_without_any_evidence_hits_the_ready_deadline() {
    let dir = temp_dir("never-publish");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "never-publish", "ready_timeout_ms = 3000", &[]);
    let mut bridge = Bridge::spawn(&config);
    // The fake answers requests but offers no diagnostics surface
    // at all: no publish, no progress, no status, no pull provider.
    // The call must fail loudly with the typed not-ready at the
    // configured deadline — not return a confident empty set, and
    // not hang past the deadline either.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerNotReady", "{result}");
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "diagnostics failed after {elapsed:?}; it did not wait out the deadline"
    );
    assert!(
        elapsed < Duration::from_secs(25),
        "diagnostics hung past the ready deadline ({elapsed:?})"
    );
    bridge.shutdown();
}

/// Write a bridge config like `write_fake_config`, with the
/// server stanza's `no_publish_means_empty_ms` opt-in appended
/// (the stanza is the generated file's last table, so a trailing
/// key lands inside it).
fn write_fake_config_silence(dir: &Path, mode: &str, extra_top: &str, window_ms: u64) -> PathBuf {
    let path = write_fake_config(dir, mode, extra_top, &[]);
    let body = std::fs::read_to_string(&path).expect("read generated config");
    std::fs::write(
        &path,
        format!("{body}no_publish_means_empty_ms = {window_ms}\n"),
    )
    .expect("append silence opt-in");
    path
}

#[test]
fn diagnostics_silence_means_empty_for_an_opted_in_server() {
    let dir = temp_dir("never-publish-silence");
    let ws = make_workspace(&dir);
    let config = write_fake_config_silence(&dir, "never-publish", "ready_timeout_ms = 30000", 1000);
    let mut bridge = Bridge::spawn(&config);
    // The same silent fake as the ready-deadline test above, but
    // the stanza opts in to silence semantics with a 1 s window:
    // the call must succeed with an empty set once the window has
    // run — not fail at the ready deadline, and not return before
    // the window (a return inside it could not yet distinguish
    // "empty" from "not yet published").
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 0, "{result}");
    assert!(
        elapsed >= Duration::from_millis(900),
        "diagnostics returned after {elapsed:?}, before the silence window ran"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "diagnostics took {elapsed:?}; the window did not bound the wait"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_evidence_inside_the_window_still_wins() {
    let dir = temp_dir("late-publish-silence");
    let ws = make_workspace(&dir);
    let config = write_fake_config_silence(&dir, "late-publish", "ready_timeout_ms = 30000", 8000);
    let mut bridge = Bridge::spawn(&config);
    // The fake publishes ~3 s after didOpen, inside the 8 s
    // silence window: the publish is evidence and must be what
    // the call returns. The silence branch is only consulted
    // while no evidence exists; it never pre-empts a publish
    // that arrives inside the window.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(
        result["diagnostics"][0]["message"],
        "late arrival diagnostic"
    );
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "diagnostics returned after {elapsed:?}; it did not wait for the publish"
    );
    bridge.shutdown();
}

#[test]
fn diagnostics_silence_window_closing_first_returns_the_empty_set() {
    let dir = temp_dir("late-publish-preempted");
    let ws = make_workspace(&dir);
    let config = write_fake_config_silence(&dir, "late-publish", "ready_timeout_ms = 30000", 500);
    let mut bridge = Bridge::spawn(&config);
    // The opt-in's contract, pinned: a publish that lands AFTER
    // the window is indistinguishable from silence, so the
    // empty set stands. Opting a server in asserts it publishes
    // promptly or never (nil's measured shape); a slow publisher
    // must not be opted in.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    let elapsed = started.elapsed();
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 0, "{result}");
    assert!(
        elapsed < Duration::from_millis(2_500),
        "diagnostics took {elapsed:?}; it waited for the late publish despite the window"
    );
    bridge.shutdown();
}

// --- First-response readiness ------------------------------------------

#[test]
fn first_response_readiness_serves_under_progress_churn() {
    let dir = temp_dir("first-response-churn");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(&dir, "churn", "first-response", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // The fake's progress window never closes, so quiescence can
    // never hold; first-response must serve anyway, because the
    // server demonstrably computes (its documentSymbol answers).
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 3);
    let names: Vec<&str> = result["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .map(|s| s["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names, vec!["aaa_first", "outer_fn", "inner_value"]);
    bridge.shutdown();
}

#[test]
fn first_response_readiness_falls_back_to_hover() {
    let dir = temp_dir("first-response-hover");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(&dir, "hoveronly", "first-response", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    // The fake advertises hover only and refuses documentSymbol
    // outright; readiness can only have been established through
    // the hover probe.
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(!is_error, "{result}");
    assert_eq!(result["contents"]["value"], "fake hover for `foo`");
    bridge.shutdown();
}

#[test]
fn first_response_readiness_refuses_a_server_that_never_answers() {
    let dir = temp_dir("first-response-slow");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(
        &dir,
        "slow",
        "first-response",
        "ready_timeout_ms = 3000",
        &[],
    );
    let mut bridge = Bridge::spawn(&config);
    // The fake completes the handshake and then never answers
    // anything: the probe must not mistake a live handshake for
    // readiness, and the failure must arrive at the deadline.
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    let elapsed = started.elapsed();
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerNotReady", "{result}");
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "refused after {elapsed:?}; it did not wait out the deadline"
    );
    assert!(
        elapsed < Duration::from_secs(25),
        "hung past the ready deadline ({elapsed:?})"
    );
    bridge.shutdown();
}

#[test]
fn first_response_readiness_refuses_error_answers() {
    let dir = temp_dir("first-response-errprobe");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(
        &dir,
        "errprobe",
        "first-response",
        "ready_timeout_ms = 3000",
        &[],
    );
    let mut bridge = Bridge::spawn(&config);
    // The fake answers every probe promptly — with an error. An
    // answer is not a success: readiness must never latch, and
    // the refusal must carry the probe's own evidence.
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerNotReady", "{result}");
    let message = result["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("still indexing"),
        "refusal does not name the probe evidence: {message}"
    );
    bridge.shutdown();
}

#[test]
fn first_response_readiness_refuses_without_a_probe_capability() {
    let dir = temp_dir("first-response-nocap");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(
        &dir,
        "normal",
        "first-response",
        "ready_timeout_ms = 2000",
        &[],
    );
    let mut bridge = Bridge::spawn(&config);
    // The fake advertises neither documentSymbol nor hover, so no
    // probe request exists: the entry's chosen predicate cannot
    // be satisfied and must fail loudly, never silently degrade
    // to a weaker predicate.
    let (is_error, result) = bridge.call_tool("hover", hover_args(&ws));
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerNotReady", "{result}");
    let message = result["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("documentSymbolProvider"),
        "refusal does not name the missing capability: {message}"
    );
    bridge.shutdown();
}

#[test]
fn progress_churn_still_fails_quiescent_readiness() {
    let dir = temp_dir("churn-quiescent");
    let ws = make_workspace(&dir);
    let config =
        write_fake_config_readiness(&dir, "churn", "quiescent", "ready_timeout_ms = 2000", &[]);
    let mut bridge = Bridge::spawn(&config);
    // The same churning fake under the quiescent predicate must
    // still fail: first-response was added as an opt-in, and the
    // default predicate was not weakened to accommodate it.
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(is_error, "{result}");
    assert_eq!(Bridge::error_code(&result), "ServerNotReady", "{result}");
    bridge.shutdown();
}

/// Checker end-to-end (checker design §10.2 rung 4): a checker id
/// through the real MCP surface — diagnostics answers with the
/// checker envelope, session_status reports the run-record
/// family, and a non-diagnostics tool refuses the id with the
/// typed UnsupportedMethod code.
#[test]
fn checker_id_end_to_end_over_mcp() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("mcp-checker");
    let script = dir.join("fake-checker.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-checker 1.0\"; exit 0; fi\n\
         cat > /dev/null\n\
         dep=\"\"; prev=\"\"; for a in \"$@\"; do if [ \"$prev\" = \"--depfile\" ]; then dep=\"$a\"; fi; prev=\"$a\"; done\n\
         printf 'out: stdin\\n' > \"$dep\"\nexit 0\n",
    )
    .expect("write fake checker");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake checker");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::write(ws.join("a.frag"), "void main() {}\n").expect("write shader");
    let stanza = format!(
        "\n[[checker]]\nid = \"fake-checker\"\nparser = \"glslang-validator-1\"\n\
         binary = \"{script}\"\nversion_probe = [\"--version\"]\n\
         expect_version = \"fake-checker 1.0\"\nlanguages = [\"glsl\"]\n\
         extensions = [\"frag\", \"glsl\"]\n\
         language_ids = {{ frag = \"glsl\", glsl = \"glsl\" }}\n\
         stage_by_extension = {{ frag = \"frag\" }}\nauthority = \"cross-check\"\n\
         trigger = \"on-sync\"\nroot_markers = [\".git\"]\n\
         command = [\"{script}\", \"-V\", \"--error-column\", \"--stdin\", \"-S\", \"{{stage}}\", \
         \"-I{{file_dir}}\", \"-I{{project_root}}\", \"--depfile\", \"{{depfile}}\", \"-o\", \"{{output}}\"]\n",
        script = script.display()
    );
    let config = write_fake_config(&dir, "clean", &stanza, &[]);
    let mut bridge = Bridge::spawn(&config);
    let ws_str = ws.to_string_lossy().into_owned();

    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({"server": "fake-checker", "workspace": ws_str, "path": "a.frag"}),
    );
    assert!(!is_error, "checker diagnostics: {result}");
    assert_eq!(result["channels"], serde_json::json!(["checker"]));
    assert_eq!(result["authority"], "cross-check");
    assert_eq!(result["count"], 0);
    assert_eq!(result["checker_run"]["state"], "completed");
    assert_eq!(result["checker_run"]["exit_code"], 0);

    let (is_error, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"server": "fake-checker", "workspace": ws_str}),
    );
    assert!(!is_error, "checker session_status: {status}");
    assert_eq!(status["kind"], "checker");
    assert_eq!(status["checker"]["parser"], "glslang-validator-1");
    assert_eq!(status["runs"].as_array().map(Vec::len), Some(1));

    let (is_error, refused) = bridge.call_tool(
        "hover",
        serde_json::json!({
            "server": "fake-checker",
            "workspace": ws_str,
            "path": "a.frag",
            "line": 0,
            "character": 0
        }),
    );
    assert!(is_error, "hover with a checker id must fail: {refused}");
    assert_eq!(Bridge::error_code(&refused), "UnsupportedMethod");
    bridge.shutdown();
}

#[test]
fn diagnostics_owner_is_scoped_to_the_extension_served() {
    // Wave-3 regression (2026-12-01): a non-owner diagnostics
    // response named the first diagnostics owner in the whole
    // config, whatever extension was served — on the deployed
    // fixture a sqls response named bacon-ls, the Rust owner.
    // Here the config's first owner serves .rs; the asked
    // server serves .zz beside a different .zz owner, and the
    // label must name the .zz owner.
    let dir = temp_dir("owner-scope");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("probe.zz"), "zz\n").expect("write zz probe");
    let stanza = |id: &str, ext: &str, lang: &str, owner: bool| {
        format!(
            "[[server]]\nid = \"{id}\"\nbinary = \"{}\"\nargs = [\"--mode\", \"normal\"]\n\
             version_probe = [\"--version\"]\nexpect_version = \"{FAKE_VERSION}\"\n\
             languages = [\"{lang}\"]\nextensions = [\"{ext}\"]\n\
             language_ids = {{ {ext} = \"{lang}\" }}\nreadiness = \"immediate\"\n{}\
             env = {{}}\n",
            fake_bin(),
            if owner {
                "diagnostics_owner = true\n"
            } else {
                ""
            },
        )
    };
    let body = format!(
        "{}{}{}",
        stanza("owner-first", "rs", "rust", true),
        stanza("owner-zz", "zz", "zzlang", true),
        stanza("plain-third", "zz", "zzlang", false),
    );
    let config = dir.join("bridge-owner-scope.toml");
    std::fs::write(&config, body).expect("write owner-scope config");
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "plain-third", "path": "probe.zz"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["diagnostics_owner"], "owner-zz", "{result}");
    bridge.shutdown();
}

#[test]
fn completion_and_formatting_reach_the_server() {
    // Wave-3 addition (2026-12-01): the two authoring reads.
    // Against the authoring fake both return the server's
    // shaped answers; against a server that advertises
    // neither provider both refuse typed UnsupportedMethod —
    // unavailable, never a silent empty.
    let dir = temp_dir("authoring");
    let ws = make_workspace(&dir);
    let config = write_fake_config(&dir, "authoring", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "completion",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs",
            "line": 0, "character": 1
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 2, "{result}");
    assert_eq!(result["items"][0]["label"], "SELECT");
    assert_eq!(result["items"][0]["insert_text"], "SELECT");
    assert_eq!(result["items"][1]["insert_text"], "frobnicate()");
    let (is_error, result) = bridge.call_tool(
        "formatting",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 1, "{result}");
    assert_eq!(result["edits"][0]["new_text"], "formatted");
    bridge.shutdown();
    let config = write_fake_config(&dir, "normal", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, refused) = bridge.call_tool(
        "completion",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs",
            "line": 0, "character": 1
        }),
    );
    assert!(
        is_error,
        "completion without the provider must fail: {refused}"
    );
    assert_eq!(Bridge::error_code(&refused), "UnsupportedMethod");
    let (is_error, refused) = bridge.call_tool(
        "formatting",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(
        is_error,
        "formatting without the provider must fail: {refused}"
    );
    assert_eq!(Bridge::error_code(&refused), "UnsupportedMethod");
    bridge.shutdown();
}

#[test]
fn late_answer_to_a_retired_probe_does_not_kill_the_session() {
    // Wave-3 regression (2026-12-01): a first-response server
    // whose first real request outlives the 5 s probe cap
    // (Julia's shape: first documentSymbol answered at ~49 s)
    // poisoned its own session — the probe retired on timeout,
    // the late answer landed as "response with unknown id",
    // and the reader killed the session as malformed traffic.
    // The lateanswer fake answers its first documentSymbol at
    // 6.5 s and the rest at once: the session must survive the
    // late answer, reach readiness on the probe retry, and
    // serve the call. (A never-minted id stays fatal — the
    // unknown-id mode's gates cover that side.)
    let dir = temp_dir("lateanswer");
    let ws = make_workspace(&dir);
    let config = write_fake_config_readiness(&dir, "lateanswer", "first-response", "", &[]);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "document_symbols",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake", "path": "main.rs"
        }),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["count"], 3, "{result}");
    bridge.shutdown();
}
