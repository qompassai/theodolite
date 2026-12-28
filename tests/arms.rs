//! Bridge-expansion arm gates (2026-12-28): the formatter,
//! linter, DAP, and SCIP arms against scripted doubles and fake
//! tool scripts, on theodolite's law — every "works" claim here
//! carries a same-session planted control (a planted
//! misformatted file, a planted violation, a planted breakpoint,
//! a planted symbol), and half the suite is adversarial
//! (missing binary, version mismatch, malformed config, garbage
//! output, timeouts — refused by name, never a hang or a panic).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use theodolite::config::Config;
use theodolite::errors::BridgeError;

const FAKE_VERSION: &str = "theodolite-fake-lsp 1.0.0";

fn bridge_bin() -> &'static str {
    env!("CARGO_BIN_EXE_theodolite")
}

fn fake_bin() -> &'static str {
    env!("CARGO_BIN_EXE_theodolite-fake-lsp")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "theodolite-arms-{tag}-{}-{}",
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
    std::fs::write(ws.join("Cargo.toml"), "[package]\n").expect("write marker");
    ws.canonicalize().expect("canonical ws")
}

/// One minimal fake LSP server stanza, so arm configs satisfy
/// the same load path as production configs.
fn server_stanza() -> String {
    format!(
        "[[server]]\nid = \"fake\"\nbinary = \"{}\"\nargs = [\"--mode\", \"normal\"]\n\
         version_probe = [\"--version\"]\nexpect_version = \"{FAKE_VERSION}\"\n\
         languages = [\"rust\"]\nextensions = [\"rs\"]\nlanguage_ids = {{ rs = \"rust\" }}\n\
         readiness = \"immediate\"\nenv = {{ }}\n",
        fake_bin()
    )
}

fn write_config(dir: &Path, extra: &str) -> PathBuf {
    let path = dir.join("bridge.toml");
    std::fs::write(&path, format!("{}\n{extra}", server_stanza())).expect("write config");
    path
}

fn load_config(dir: &Path, extra: &str) -> Result<Config, BridgeError> {
    Config::load(&write_config(dir, extra))
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod script");
    path
}

// ---------------------------------------------------------------------------
// Config validation
// ---------------------------------------------------------------------------

fn formatter_stanza(script: &Path) -> String {
    format!(
        "[[formatter]]\nid = \"fake-fmt\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
         expect_version = \"fake-fmt 1.0.0\"\nlanguages = [\"text\"]\nextensions = [\"txt\"]\n\
         mode = \"stdin\"\ncommand = [\"{0}\"]\nroot_markers = [\"Cargo.toml\"]\n",
        script.display()
    )
}

#[test]
fn formatter_stanza_loads_and_routes_by_extension() {
    let dir = temp_dir("fmt-load");
    let script = write_script(&dir, "fmt.sh", "#!/bin/sh\nexit 0\n");
    let config = load_config(&dir, &formatter_stanza(&script)).expect("formatter config loads");
    assert_eq!(config.formatters.len(), 1);
    let entry = config
        .formatter_for_extension("txt")
        .expect("extension routes");
    assert_eq!(entry.id, "fake-fmt");
    assert!(config.formatter_for_extension("md").is_err());
}

#[test]
fn linter_stanza_lands_in_checkers_as_linter_kind() {
    let dir = temp_dir("lint-load");
    let script = write_script(&dir, "lint.sh", "#!/bin/sh\nexit 0\n");
    let config = load_config(
        &dir,
        &format!(
            "[[linter]]\nid = \"fake-lint\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"fake-lint 2.0.0\"\nlanguages = [\"python\"]\n\
             extensions = [\"py\"]\nparser = \"gcc-1\"\ncommand = [\"{0}\", \"{{path}}\"]\n\
             root_markers = [\"Cargo.toml\"]\n",
            script.display()
        ),
    )
    .expect("linter config loads");
    let entry = config.checker_by_id("fake-lint").expect("linter is a checker entry");
    assert!(matches!(
        entry.kind,
        theodolite::config::CheckerKind::Linter
    ));
    assert!(matches!(
        entry.parser,
        theodolite::config::CheckerParser::Gcc1
    ));
}

#[test]
fn linter_refuses_glslang_parser() {
    let dir = temp_dir("lint-glslang");
    let script = write_script(&dir, "lint.sh", "#!/bin/sh\nexit 0\n");
    let result = load_config(
        &dir,
        &format!(
            "[[linter]]\nid = \"fake-lint\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"x\"\nlanguages = [\"python\"]\nextensions = [\"py\"]\n\
             parser = \"glslang-validator-1\"\ncommand = [\"{0}\"]\n\
             root_markers = [\"Cargo.toml\"]\n",
            script.display()
        ),
    );
    assert!(matches!(result, Err(BridgeError::ConfigInvalid { .. })));
}

#[test]
fn lint_json_requires_field_mapping() {
    let dir = temp_dir("lint-json-missing");
    let script = write_script(&dir, "lint.sh", "#!/bin/sh\nexit 0\n");
    let result = load_config(
        &dir,
        &format!(
            "[[linter]]\nid = \"fake-lint\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"x\"\nlanguages = [\"python\"]\nextensions = [\"py\"]\n\
             parser = \"lint-json-1\"\ncommand = [\"{0}\"]\nroot_markers = [\"Cargo.toml\"]\n",
            script.display()
        ),
    );
    assert!(matches!(result, Err(BridgeError::ConfigInvalid { .. })));
}

#[test]
fn dap_tcp_requires_port_and_stdio_refuses_it() {
    let dir = temp_dir("dap-port");
    let base = format!(
        "id = \"fake-dap\"\nbinary = \"{}\"\nversion_probe = [\"--version\"]\n\
         expect_version = \"{FAKE_VERSION}\"\nlanguages = [\"go\"]\nextensions = [\"go\"]\n",
        fake_bin()
    );
    let tcp_no_port = load_config(
        &dir,
        &format!("[[dap]]\n{base}transport = \"tcp\"\nargs = [\"dap\", \"--listen=:0\"]\n"),
    );
    assert!(matches!(
        tcp_no_port,
        Err(BridgeError::ConfigInvalid { .. })
    ));
    let stdio_with_port = load_config(
        &dir,
        &format!("[[dap]]\n{base}args = [\"--port\", \"{{port}}\"]\n"),
    );
    assert!(matches!(
        stdio_with_port,
        Err(BridgeError::ConfigInvalid { .. })
    ));
    let tcp_with_port = load_config(
        &dir,
        &format!("[[dap]]\n{base}transport = \"tcp\"\nargs = [\"dap\", \"--listen=:{{port}}\"]\n"),
    );
    // `--listen=:{port}` is a glued element: refused — {port}
    // must be a whole element.
    assert!(matches!(
        tcp_with_port,
        Err(BridgeError::ConfigInvalid { .. })
    ));
    let tcp_whole = load_config(
        &dir,
        &format!("[[dap]]\n{base}transport = \"tcp\"\nargs = [\"dap\", \"--headless\", \"--listen\", \"127.0.0.1:{{port}}\"]\n"),
    );
    assert!(matches!(tcp_whole, Err(BridgeError::ConfigInvalid { .. })));
    let tcp_exact = load_config(
        &dir,
        &format!("[[dap]]\n{base}transport = \"tcp\"\nargs = [\"dap\", \"{{port}}\"]\n"),
    );
    assert!(tcp_exact.is_ok());
}

#[test]
fn scip_requires_root_markers_and_plain_index_file() {
    let dir = temp_dir("scip-validate");
    let script = write_script(&dir, "scip.sh", "#!/bin/sh\nexit 0\n");
    let no_markers = load_config(
        &dir,
        &format!(
            "[[scip]]\nid = \"fake-scip\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"x\"\nlanguages = [\"typescript\"]\nextensions = [\"ts\"]\n\
             command = [\"{0}\"]\nroot_markers = []\n",
            script.display()
        ),
    );
    assert!(matches!(
        no_markers,
        Err(BridgeError::ConfigInvalid { .. })
    ));
    let bad_index = load_config(
        &dir,
        &format!(
            "[[scip]]\nid = \"fake-scip\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"x\"\nlanguages = [\"typescript\"]\nextensions = [\"ts\"]\n\
             command = [\"{0}\"]\nroot_markers = [\"Cargo.toml\"]\n\
             index_file = \"sub/index.scip\"\n",
            script.display()
        ),
    );
    assert!(matches!(bad_index, Err(BridgeError::ConfigInvalid { .. })));
}

#[test]
fn duplicate_id_across_kinds_refused() {
    let dir = temp_dir("dup-id");
    let script = write_script(&dir, "fmt.sh", "#!/bin/sh\nexit 0\n");
    // The formatter takes the fake server's own id.
    let stanza = formatter_stanza(&script).replace("fake-fmt", "fake");
    let result = load_config(&dir, &stanza);
    assert!(matches!(result, Err(BridgeError::ConfigInvalid { .. })));
}

#[test]
fn formatter_glued_placeholder_admitted_bad_refused() {
    let dir = temp_dir("fmt-glued");
    let script = write_script(&dir, "fmt.sh", "#!/bin/sh\nexit 0\n");
    let glued = formatter_stanza(&script).replace(
        &format!("command = [\"{}\"]", script.display()),
        &format!(
            "command = [\"{}\", \"--assume-filename={{path}}\"]",
            script.display()
        ),
    );
    assert!(load_config(&dir, &glued).is_ok());
    let bad = formatter_stanza(&script).replace(
        &format!("command = [\"{}\"]", script.display()),
        &format!(
            "command = [\"{}\", \"{{bogus}}\"]",
            script.display()
        ),
    );
    assert!(matches!(
        load_config(&dir, &bad),
        Err(BridgeError::ConfigInvalid { .. })
    ));
}

#[test]
fn arm_stanza_unknown_field_refused() {
    let dir = temp_dir("fmt-unknown");
    let script = write_script(&dir, "fmt.sh", "#!/bin/sh\nexit 0\n");
    let stanza = format!("{}surprise = true\n", formatter_stanza(&script));
    assert!(matches!(
        load_config(&dir, &stanza),
        Err(BridgeError::ConfigInvalid { .. })
    ));
}

// ---------------------------------------------------------------------------
// Linter parser profiles (unit level, planted output)
// ---------------------------------------------------------------------------

fn linter_entry(dir: &Path, extra_fields: &str, parser: &str) -> theodolite::config::CheckerEntry {
    let script = write_script(dir, "lint.sh", "#!/bin/sh\nexit 0\n");
    let config = load_config(
        dir,
        &format!(
            "[[linter]]\nid = \"fake-lint\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
             expect_version = \"fake-lint 2.0.0\"\nlanguages = [\"python\"]\n\
             extensions = [\"py\"]\nparser = \"{parser}\"\ncommand = [\"{0}\", \"{{path}}\"]\n\
             root_markers = [\"Cargo.toml\"]\n{extra_fields}",
            script.display()
        ),
    )
    .expect("linter config loads");
    config.checker_by_id("fake-lint").expect("entry").clone()
}

#[test]
fn gcc_profile_parses_planted_violation() {
    let dir = temp_dir("gcc-parse");
    let ws = make_workspace(&dir);
    let target = ws.join("mod.py");
    let bytes = b"x = 1\nlonger_line_here = 2\nz = 3\n";
    std::fs::write(&target, bytes).expect("write target");
    let entry = linter_entry(&dir, "", "gcc-1");
    let stdout = format!(
        "{}:2:5: error: E501 planted violation\n",
        target.display()
    );
    let diagnostics = theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, &stdout, "")
        .expect("gcc output parses");
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.range.start.line, 1);
    assert_eq!(diagnostic.range.start.character, 4);
    assert_eq!(diagnostic.severity, 1);
    assert!(diagnostic.message.contains("E501 planted violation"));
}

#[test]
fn gcc_profile_refuses_other_file_and_garbage() {
    let dir = temp_dir("gcc-refuse");
    let ws = make_workspace(&dir);
    let target = ws.join("mod.py");
    let bytes = b"x = 1\ny = 2\n";
    std::fs::write(&target, bytes).expect("write target");
    let entry = linter_entry(&dir, "", "gcc-1");
    let other = "/elsewhere/other.py:1:1: error: not the target\n";
    assert!(matches!(
        theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, other, ""),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    let garbage = "this is not a diagnostic line\n";
    assert!(matches!(
        theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, garbage, ""),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
}

#[test]
fn json_profile_parses_pylint_shape() {
    let dir = temp_dir("json-pylint");
    let ws = make_workspace(&dir);
    let target = ws.join("mod.py");
    let bytes = b"a = 1\nb = 2\nc = 3\nd = 4\n";
    std::fs::write(&target, bytes).expect("write target");
    let entry = linter_entry(
        &dir,
        "json_line = \"line\"\njson_column = \"column\"\njson_severity = \"type\"\n\
         json_message = \"message\"\njson_code = \"symbol\"\n\
         json_severity_map = { error = 1, warning = 2, convention = 4 }\n",
        "lint-json-1",
    );
    let stdout = r#"[{"line": 3, "column": 5, "type": "error", "symbol": "syntax-error", "message": "planted json violation"}]"#;
    let diagnostics = theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, stdout, "")
        .expect("json output parses");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].range.start.line, 2);
    assert_eq!(diagnostics[0].range.start.character, 4);
    assert_eq!(diagnostics[0].severity, 1);
    assert_eq!(diagnostics[0].code, "syntax-error");
}

#[test]
fn json_profile_refuses_unmapped_severity() {
    let dir = temp_dir("json-sev");
    let ws = make_workspace(&dir);
    let target = ws.join("mod.py");
    let bytes = b"a = 1\n";
    std::fs::write(&target, bytes).expect("write target");
    let entry = linter_entry(
        &dir,
        "json_line = \"line\"\njson_severity = \"type\"\njson_message = \"message\"\n\
         json_severity_map = { error = 1 }\n",
        "lint-json-1",
    );
    let stdout = r#"[{"line": 1, "type": "mystery", "message": "x"}]"#;
    assert!(matches!(
        theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, stdout, ""),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
}

#[test]
fn json_profile_bandit_shape_root_and_zero_based_column() {
    let dir = temp_dir("json-bandit");
    let ws = make_workspace(&dir);
    let target = ws.join("mod.py");
    let bytes = b"a = 1\nb = 2\n";
    std::fs::write(&target, bytes).expect("write target");
    let entry = linter_entry(
        &dir,
        "json_root = \"results\"\njson_line = \"line_number\"\njson_column = \"col_offset\"\n\
         json_column_base = 0\njson_severity = \"issue_severity\"\n\
         json_message = \"issue_text\"\njson_code = \"test_id\"\n\
         json_severity_map = { HIGH = 1, MEDIUM = 2, LOW = 3 }\n",
        "lint-json-1",
    );
    let stdout = r#"{"results": [{"line_number": 2, "col_offset": 0, "issue_severity": "HIGH", "issue_text": "planted bandit finding", "test_id": "B404"}]}"#;
    let diagnostics = theodolite::linter::parse(&entry, &ws, &ws, &target, bytes, stdout, "")
        .expect("bandit output parses");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].range.start.line, 1);
    assert_eq!(diagnostics[0].range.start.character, 0);
    assert_eq!(diagnostics[0].severity, 1);
    assert_eq!(diagnostics[0].code, "B404");
}

// ---------------------------------------------------------------------------
// SCIP wire reader + manager (planted index)
// ---------------------------------------------------------------------------

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn field_bytes(field: u64, payload: &[u8], out: &mut Vec<u8>) {
    varint((field << 3) | 2, out);
    varint(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

fn field_varint(field: u64, value: u64, out: &mut Vec<u8>) {
    varint(field << 3, out);
    varint(value, out);
}

/// A one-document index whose planted symbol is defined at
/// 0-based line 4, column 2 of `src/planted.ts`.
fn planted_index_bytes() -> Vec<u8> {
    let symbol = "scip-typescript npm planted 1.0.0 `src/planted.ts`/planted_function().";
    let mut range_payload = Vec::new();
    for value in [4u64, 2, 4, 18] {
        varint(value, &mut range_payload);
    }
    let mut occurrence = Vec::new();
    field_bytes(1, &range_payload, &mut occurrence);
    field_bytes(2, symbol.as_bytes(), &mut occurrence);
    field_varint(3, 1, &mut occurrence);
    let mut symbol_info = Vec::new();
    field_bytes(1, symbol.as_bytes(), &mut symbol_info);
    let mut document = Vec::new();
    field_bytes(1, b"src/planted.ts", &mut document);
    field_bytes(2, &occurrence, &mut document);
    field_bytes(3, &symbol_info, &mut document);
    let mut index = Vec::new();
    field_bytes(2, &document, &mut index);
    index
}

fn scip_stanza(script: &Path, fixture: &Path) -> String {
    format!(
        "[[scip]]\nid = \"fake-scip\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
         expect_version = \"fake-scip 3.0.0\"\nlanguages = [\"typescript\"]\n\
         extensions = [\"ts\"]\ncommand = [\"{0}\"]\nroot_markers = [\"Cargo.toml\"]\n\
         env = {{ FAKE_SCIP_FIXTURE = \"{1}\" }}\n",
        script.display(),
        fixture.display()
    )
}

#[test]
fn scip_index_and_query_find_planted_symbol() {
    let dir = temp_dir("scip-planted");
    let ws = make_workspace(&dir);
    let fixture = dir.join("fixture.scip");
    std::fs::write(&fixture, planted_index_bytes()).expect("write fixture index");
    let script = write_script(
        &dir,
        "scip.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-scip 3.0.0\"; exit 0; fi\n\
         cp \"$FAKE_SCIP_FIXTURE\" ./index.scip\n",
    );
    let config = load_config(&dir, &scip_stanza(&script, &fixture)).expect("scip config loads");
    let entry = config.scip_by_id("fake-scip").expect("entry");
    let manager = theodolite::scip::ScipManager::new();
    let outcome = manager
        .index(entry, &ws, &ws)
        .expect("indexer run produces an index");
    assert_eq!(outcome.documents, 1);
    assert_eq!(outcome.symbols, 1);
    assert_eq!(outcome.occurrences, 1);
    let (_, matches, truncated) = manager
        .query(entry, &ws, &ws, "planted_function")
        .expect("query answers");
    assert!(!truncated);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].definitions.len(), 1);
    assert_eq!(
        matches[0].definitions[0],
        ("src/planted.ts".to_string(), 4, 2)
    );
}

#[test]
fn scip_index_refuses_garbage_index() {
    let dir = temp_dir("scip-garbage");
    let ws = make_workspace(&dir);
    let fixture = dir.join("fixture.scip");
    std::fs::write(&fixture, b"\xff\xff\xff not protobuf").expect("write garbage");
    let script = write_script(
        &dir,
        "scip.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-scip 3.0.0\"; exit 0; fi\n\
         cp \"$FAKE_SCIP_FIXTURE\" ./index.scip\n",
    );
    let config = load_config(&dir, &scip_stanza(&script, &fixture)).expect("scip config loads");
    let entry = config.scip_by_id("fake-scip").expect("entry");
    let manager = theodolite::scip::ScipManager::new();
    assert!(matches!(
        manager.index(entry, &ws, &ws),
        Err(BridgeError::ArmOutputInvalid { arm: "scip", .. })
    ));
}

// ---------------------------------------------------------------------------
// MCP integration (the real bridge binary over stdio)
// ---------------------------------------------------------------------------

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Bridge {
    fn spawn(config: &Path) -> Bridge {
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
        };
        let meta = serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let response = bridge.request(
            "server/discover",
            serde_json::json!({"_meta": meta}),
        );
        assert_eq!(
            response["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "theodolite"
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
        let mut params = params;
        if params.get("_meta").is_none() {
            params["_meta"] = serde_json::json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            });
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

    fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> (bool, serde_json::Value) {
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

fn error_code(parsed: &serde_json::Value) -> String {
    parsed["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

const SORT_FMT_SCRIPT: &str = "#!/bin/sh\n\
    if [ \"$1\" = \"--version\" ]; then echo \"fake-fmt 1.0.0\"; exit 0; fi\n\
    exec sort\n";

#[test]
fn tools_list_has_nineteen_names() {
    let dir = temp_dir("tools-list");
    let config = write_config(&dir, "");
    let mut bridge = Bridge::spawn(&config);
    let frame = bridge.request("tools/list", serde_json::json!({}));
    let tools = frame["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names.len(), 19, "tool surface is 15 + 4 arm tools: {names:?}");
    for expected in ["format_document", "dap_run", "scip_index", "scip_query"] {
        assert!(names.contains(&expected), "missing {expected}");
    }
    bridge.shutdown();
}

#[test]
fn format_document_reformats_planted_file() {
    let dir = temp_dir("fmt-run");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("data.txt"), "b\na\nc\n").expect("write planted file");
    let script = write_script(&dir, "fmt.sh", SORT_FMT_SCRIPT);
    let config = write_config(&dir, &formatter_stanza(&script));
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "format_document",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-fmt", "path": "data.txt"
        }),
    );
    assert!(!is_error, "format failed: {result}");
    assert_eq!(result["text"], "a\nb\nc\n");
    assert_eq!(result["changed"], true);
    assert_eq!(result["tool_version_actual"], "fake-fmt 1.0.0");
    // Extension routing (no server named) resolves the same entry.
    let (is_error, result) = bridge.call_tool(
        "format_document",
        serde_json::json!({"workspace": ws.to_string_lossy(), "path": "data.txt"}),
    );
    assert!(!is_error, "extension-routed format failed: {result}");
    assert_eq!(result["server"], "fake-fmt");
    // session_status reports the arm kind and the run.
    let (is_error, status) = bridge.call_tool(
        "session_status",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake-fmt"}),
    );
    assert!(!is_error);
    assert_eq!(status["kind"], "formatter");
    assert_eq!(status["phase"], "ran");
    bridge.shutdown();
}

#[test]
fn format_document_missing_binary_and_version_mismatch() {
    let dir = temp_dir("fmt-unavailable");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("data.txt"), "b\na\n").expect("write planted file");
    let missing = formatter_stanza(Path::new("/nonexistent/fmt-binary"));
    let config = write_config(&dir, &missing);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "format_document",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-fmt", "path": "data.txt"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "ArmUnavailable");
    bridge.shutdown();

    let dir = temp_dir("fmt-mismatch");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("data.txt"), "b\na\n").expect("write planted file");
    let script = write_script(
        &dir,
        "fmt.sh",
        "#!/bin/sh\necho \"fake-fmt 9.9.9\"\n",
    );
    let config = write_config(&dir, &formatter_stanza(&script));
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "format_document",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-fmt", "path": "data.txt"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "ArmVersionMismatch");
    bridge.shutdown();
}

#[test]
fn format_document_timeout_is_arm_timeout() {
    let dir = temp_dir("fmt-timeout");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("data.txt"), "b\na\n").expect("write planted file");
    let script = write_script(
        &dir,
        "fmt.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-fmt 1.0.0\"; exit 0; fi\n\
         exec sleep 30\n",
    );
    let stanza = format!("{}timeout_ms = 100\n", formatter_stanza(&script));
    let config = write_config(&dir, &stanza);
    let mut bridge = Bridge::spawn(&config);
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "format_document",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-fmt", "path": "data.txt"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "ArmTimeout");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "timeout path must not wait on the tool"
    );
    bridge.shutdown();
}

const GCC_LINT_SCRIPT: &str = "#!/bin/sh\n\
    if [ \"$1\" = \"--version\" ]; then echo \"fake-lint 2.0.0\"; exit 0; fi\n\
    printf '%s:2:5: error: E501 planted violation\\n' \"$1\"\n\
    exit 1\n";

fn linter_stanza(script: &Path) -> String {
    format!(
        "[[linter]]\nid = \"fake-lint\"\nbinary = \"{0}\"\nversion_probe = [\"--version\"]\n\
         expect_version = \"fake-lint 2.0.0\"\nlanguages = [\"python\"]\n\
         extensions = [\"py\"]\nparser = \"gcc-1\"\ncommand = [\"{0}\", \"{{path}}\"]\n\
         exit_codes = [0, 1]\nroot_markers = [\"Cargo.toml\"]\n",
        script.display()
    )
}

#[test]
fn linter_diagnostics_flag_planted_violation() {
    let dir = temp_dir("lint-run");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("mod.py"), "x = 1\nlonger_line_here = 2\nz = 3\n")
        .expect("write planted file");
    let script = write_script(&dir, "lint.sh", GCC_LINT_SCRIPT);
    let config = write_config(&dir, &linter_stanza(&script));
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-lint", "path": "mod.py"
        }),
    );
    assert!(!is_error, "diagnostics failed: {result}");
    assert_eq!(result["count"], 1);
    assert_eq!(result["channels"], serde_json::json!(["checker"]));
    let diagnostic = &result["diagnostics"][0];
    assert_eq!(diagnostic["range"]["start"]["line"], 1);
    assert_eq!(diagnostic["range"]["start"]["character"], 4);
    assert_eq!(diagnostic["severity"], 1);
    assert!(
        diagnostic["message"]
            .as_str()
            .unwrap_or("")
            .contains("E501 planted violation")
    );
    bridge.shutdown();
}

#[test]
fn linter_diagnostics_other_file_output_invalid() {
    let dir = temp_dir("lint-other");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("mod.py"), "x = 1\ny = 2\n").expect("write planted file");
    let script = write_script(
        &dir,
        "lint.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-lint 2.0.0\"; exit 0; fi\n\
         printf '/elsewhere/other.py:1:1: error: not the target\\n'\nexit 1\n",
    );
    let config = write_config(&dir, &linter_stanza(&script));
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-lint", "path": "mod.py"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "CheckerOutputInvalid");
    bridge.shutdown();
}

fn dap_stanza(args: &str, extra: &str) -> String {
    format!(
        "[[dap]]\nid = \"fake-dap\"\nbinary = \"{}\"\nargs = [{args}]\n\
         version_probe = [\"--version\"]\nexpect_version = \"{FAKE_VERSION}\"\n\
         languages = [\"c\"]\nextensions = [\"c\"]\n{extra}",
        fake_bin()
    )
}

#[test]
fn dap_run_stops_at_planted_breakpoint() {
    let dir = temp_dir("dap-run");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("target.c"), "int main(void) { return 42; }\n")
        .expect("write target");
    let config = write_config(&dir, &dap_stanza("\"--dap\"", ""));
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "dap_run",
        serde_json::json!({
            "workspace": ws.to_string_lossy(),
            "server": "fake-dap",
            "configuration": {"request": "launch", "program": "target"},
            "breakpoints": [{"path": "target.c", "lines": [7]}],
        }),
    );
    assert!(!is_error, "dap run failed: {result}");
    assert_eq!(result["stopped"]["reason"], "breakpoint");
    assert_eq!(result["stopped"]["frame"]["name"], "planted_main");
    assert_eq!(result["stopped"]["frame"]["line"], 7);
    let variables = result["stopped"]["variables"]
        .as_array()
        .expect("variables array");
    assert_eq!(variables.len(), 1);
    assert_eq!(variables[0]["name"], "planted_value");
    assert_eq!(variables[0]["value"], "42");
    bridge.shutdown();
}

#[test]
fn dap_run_deferred_launch_response_still_stops() {
    let dir = temp_dir("dap-deferred");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("target.c"), "int main(void) { return 42; }
")
        .expect("write target");
    let config = write_config(
        &dir,
        &dap_stanza("\"--dap\", \"--mode\", \"dap-deferred\"", ""),
    );
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "dap_run",
        serde_json::json!({
            "workspace": ws.to_string_lossy(),
            "server": "fake-dap",
            "configuration": {"request": "launch", "program": "target"},
            "breakpoints": [{"path": "target.c", "lines": [7]}],
        }),
    );
    assert!(!is_error, "deferred dap run failed: {result}");
    assert_eq!(result["stopped"]["frame"]["name"], "planted_main");
    assert_eq!(result["stopped"]["frame"]["line"], 7);
    bridge.shutdown();
}

#[test]
fn dap_run_never_stops_times_out() {
    let dir = temp_dir("dap-timeout");
    let ws = make_workspace(&dir);
    let config = write_config(
        &dir,
        &dap_stanza("\"--dap\", \"--mode\", \"dap-never-stops\"", "timeout_ms = 1000\n"),
    );
    let mut bridge = Bridge::spawn(&config);
    let started = Instant::now();
    let (is_error, result) = bridge.call_tool(
        "dap_run",
        serde_json::json!({
            "workspace": ws.to_string_lossy(),
            "server": "fake-dap",
            "configuration": {"request": "launch", "program": "target"},
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "ArmTimeout");
    assert!(started.elapsed() < Duration::from_secs(15));
    bridge.shutdown();
}

#[test]
fn dap_run_garbage_adapter_is_refused() {
    let dir = temp_dir("dap-garbage");
    let ws = make_workspace(&dir);
    let config = write_config(
        &dir,
        &dap_stanza("\"--dap\", \"--mode\", \"dap-garbage\"", "timeout_ms = 5000\n"),
    );
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "dap_run",
        serde_json::json!({
            "workspace": ws.to_string_lossy(),
            "server": "fake-dap",
            "configuration": {"request": "launch", "program": "target"},
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "ArmOutputInvalid");
    bridge.shutdown();
}

#[test]
fn scip_index_and_query_over_mcp() {
    let dir = temp_dir("scip-mcp");
    let ws = make_workspace(&dir);
    let fixture = dir.join("fixture.scip");
    std::fs::write(&fixture, planted_index_bytes()).expect("write fixture index");
    let script = write_script(
        &dir,
        "scip.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"fake-scip 3.0.0\"; exit 0; fi\n\
         cp \"$FAKE_SCIP_FIXTURE\" ./index.scip\n",
    );
    let config = write_config(&dir, &scip_stanza(&script, &fixture));
    let mut bridge = Bridge::spawn(&config);
    // Query before any index in this process: refused by name.
    let (is_error, result) = bridge.call_tool(
        "scip_query",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-scip",
            "symbol": "planted_function"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "InvalidArgument");
    let (is_error, result) = bridge.call_tool(
        "scip_index",
        serde_json::json!({"workspace": ws.to_string_lossy(), "server": "fake-scip"}),
    );
    assert!(!is_error, "scip_index failed: {result}");
    assert_eq!(result["documents"], 1);
    assert_eq!(result["occurrences"], 1);
    let (is_error, result) = bridge.call_tool(
        "scip_query",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-scip",
            "symbol": "planted_function"
        }),
    );
    assert!(!is_error, "scip_query failed: {result}");
    assert_eq!(result["count"], 1);
    let definition = &result["matches"][0]["definitions"][0];
    assert_eq!(definition["path"], "src/planted.ts");
    assert_eq!(definition["line"], 4);
    assert_eq!(definition["character"], 2);
    bridge.shutdown();
}

#[test]
fn arm_ids_refuse_foreign_tools() {
    let dir = temp_dir("arm-refuse");
    let ws = make_workspace(&dir);
    std::fs::write(ws.join("data.txt"), "b\na\n").expect("write file");
    let script = write_script(&dir, "fmt.sh", SORT_FMT_SCRIPT);
    let extra = format!(
        "{}{}",
        formatter_stanza(&script),
        dap_stanza("\"--dap\"", "")
    );
    let config = write_config(&dir, &extra);
    let mut bridge = Bridge::spawn(&config);
    let (is_error, result) = bridge.call_tool(
        "hover",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-fmt",
            "path": "data.txt", "line": 0, "character": 0
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "UnsupportedMethod");
    let (is_error, result) = bridge.call_tool(
        "diagnostics",
        serde_json::json!({
            "workspace": ws.to_string_lossy(), "server": "fake-dap", "path": "data.txt"
        }),
    );
    assert!(is_error);
    assert_eq!(error_code(&result), "UnsupportedMethod");
    bridge.shutdown();
}
