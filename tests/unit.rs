//! Library-level gates: config validation, bounded framing, and
//! canonical shaping. Split between validation and adversarial
//! cases; the classification of every test is listed in
//! BUILD-REPORT.md.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use theodolite::config::{Config, MutationPosture, Readiness, claimed_extension};
use theodolite::errors::BridgeError;
use theodolite::gate::{GateDecision, HandleState, VersionState, decide};
use theodolite::lsp::{LspMessage, read_message, write_message};
use theodolite::session::resolve_within;
use theodolite::shaping::{
    Diagnostic, DiagnosticChannel, Location, Position, Range, enforce_budget, merge_diagnostics,
    relativize_uri, sort_diagnostics, sort_locations, uri_to_path,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("theodolite-unit-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_config(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("bridge.toml");
    std::fs::write(&path, body).expect("write config");
    path
}

const VALID_SERVER: &str = r#"
[[server]]
id = "fake"
binary = "/bin/true"
version_probe = ["--version"]
expect_version = "true 1.0"
languages = ["rust"]
extensions = ["rs"]
readiness = "immediate"
"#;

/// The serve-d registry entry from `bridge.toml.example`, verbatim
/// in shape: both D extensions share the one LSP language id, and
/// readiness is the first-response predicate (serve-d's workspace
/// indexing never goes quiescent inside the readiness window;
/// the first real answered request is its readiness evidence).
const SERVED_SERVER: &str = r#"
[[server]]
id = "serve-d"
binary = "/usr/bin/serve-d"
version_probe = ["--version"]
expect_version = "serve-d 0.7.6"
languages = ["d"]
extensions = ["d", "di"]
language_ids = { d = "d", di = "d" }
readiness = "first-response"
env = { PATH = "/usr/local/bin:/usr/bin:/bin" }
"#;

// --- Validation ----------------------------------------------------

#[test]
fn config_valid_loads_with_positional_language_pairing() {
    let dir = temp_dir("cfg-ok");
    let path = write_config(&dir, VALID_SERVER);
    let config = Config::load(&path).expect("valid config loads");
    assert_eq!(config.servers.len(), 1);
    assert_eq!(
        config.servers[0].language_ids.get("rs").map(String::as_str),
        Some("rust")
    );
    assert_eq!(config.config_hash.len(), 64);
    assert_eq!(config.mutation, MutationPosture::Off);
    assert!(config.mutation_allowlist.is_empty());
}

#[test]
fn config_serve_d_entry_loads() {
    let dir = temp_dir("cfg-served");
    let path = write_config(&dir, SERVED_SERVER);
    let config = Config::load(&path).expect("serve-d entry loads");
    assert_eq!(config.servers.len(), 1);
    let server = &config.servers[0];
    assert_eq!(server.id, "serve-d");
    assert_eq!(server.args, Vec::<String>::new());
    assert_eq!(server.language_ids.get("d").map(String::as_str), Some("d"));
    assert_eq!(server.language_ids.get("di").map(String::as_str), Some("d"));
    assert_eq!(server.readiness, Readiness::FirstResponse);
    assert!(!server.diagnostics_owner);
}

#[test]
fn config_first_response_readiness_loads() {
    let dir = temp_dir("cfg-first-response");
    let body = VALID_SERVER.replace("immediate", "first-response");
    let config = Config::load(&write_config(&dir, &body)).expect("first-response config loads");
    assert_eq!(config.servers[0].readiness, Readiness::FirstResponse);
}

#[test]
fn config_no_publish_means_empty_loads_and_defaults_to_none() {
    let dir = temp_dir("cfg-silence");
    // The key lands inside the server stanza (it is the file's
    // last table), opting that one server in to silence
    // semantics with a 5 s window.
    let body = format!("{VALID_SERVER}no_publish_means_empty_ms = 5000\n");
    let config = Config::load(&write_config(&dir, &body)).expect("silence opt-in loads");
    assert_eq!(config.servers[0].no_publish_means_empty_ms, Some(5000));
    // Absent the key the opt-in is off: silence stays an error,
    // never a default.
    let config = Config::load(&write_config(&dir, VALID_SERVER)).expect("default loads");
    assert_eq!(config.servers[0].no_publish_means_empty_ms, None);
}

#[test]
fn config_send_root_path_loads_and_defaults_to_false() {
    let dir = temp_dir("cfg-rootpath");
    // The key lands inside the server stanza (it is the file's
    // last table), opting that one server in to the legacy
    // rootPath initialize field.
    let body = format!("{VALID_SERVER}send_root_path = true\n");
    let config = Config::load(&write_config(&dir, &body)).expect("root-path opt-in loads");
    assert!(config.servers[0].send_root_path);
    // Absent the key the opt-in is off: the bridge sends the
    // modern initialize shape only, never a deprecated field
    // by default.
    let config = Config::load(&write_config(&dir, VALID_SERVER)).expect("default loads");
    assert!(!config.servers[0].send_root_path);
}

#[test]
fn config_gated_with_allowlist_loads() {
    let dir = temp_dir("cfg-gated");
    let body =
        format!("mutation = \"gated\"\nmutation_allowlist = [\"alice\", \"bob\"]\n{VALID_SERVER}");
    let config = Config::load(&write_config(&dir, &body)).expect("gated config loads");
    assert_eq!(config.mutation, MutationPosture::Gated);
    assert_eq!(config.mutation_allowlist, vec!["alice", "bob"]);
}

#[test]
fn gate_decide_allows_the_full_pass() {
    let allowlist = vec!["alice".to_string()];
    // The apply shape: valid handle, current versions.
    assert_eq!(
        decide(
            MutationPosture::Gated,
            Some("alice"),
            &allowlist,
            HandleState::Valid,
            VersionState::Current
        ),
        GateDecision::Allow
    );
    // The registration shape: no handle, no version state.
    assert_eq!(
        decide(
            MutationPosture::Gated,
            Some("alice"),
            &allowlist,
            HandleState::NotApplicable,
            VersionState::NotApplicable
        ),
        GateDecision::Allow
    );
}

#[test]
fn framing_roundtrip_classifies_all_three_shapes() {
    let mut buffer: Vec<u8> = Vec::new();
    write_message(
        &mut buffer,
        "srv",
        &serde_json::json!({"jsonrpc": "2.0", "id": 7, "result": {"ok": true}}),
    )
    .expect("write response");
    write_message(
        &mut buffer,
        "srv",
        &serde_json::json!({"jsonrpc": "2.0", "method": "m/n", "params": {}}),
    )
    .expect("write notification");
    write_message(
        &mut buffer,
        "srv",
        &serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "m/r", "params": {}}),
    )
    .expect("write request");
    let mut cursor = Cursor::new(buffer);
    match read_message(&mut cursor, "srv")
        .expect("read response")
        .expect("frame")
    {
        LspMessage::Response { id, result } => {
            assert_eq!(id, 7);
            assert!(result.is_ok());
        }
        other => panic!("expected response, got {other:?}"),
    }
    match read_message(&mut cursor, "srv")
        .expect("read notification")
        .expect("frame")
    {
        LspMessage::Notification { method, .. } => assert_eq!(method, "m/n"),
        other => panic!("expected notification, got {other:?}"),
    }
    match read_message(&mut cursor, "srv")
        .expect("read request")
        .expect("frame")
    {
        LspMessage::Request { method, .. } => assert_eq!(method, "m/r"),
        other => panic!("expected request, got {other:?}"),
    }
}

#[test]
fn shaping_sorts_canonically_and_dedups_locations() {
    let range = |line: u64| Range {
        start: Position { line, character: 0 },
        end: Position { line, character: 3 },
    };
    let mut diagnostics = vec![
        Diagnostic {
            uri: "file:///b.rs".into(),
            range: range(1),
            severity: 1,
            source: "clippy".into(),
            code: "x".into(),
            message: "m".into(),
            channel: DiagnosticChannel::Push,
        },
        Diagnostic {
            uri: "file:///a.rs".into(),
            range: range(9),
            severity: 2,
            source: "clippy".into(),
            code: "x".into(),
            message: "m".into(),
            channel: DiagnosticChannel::Push,
        },
        Diagnostic {
            uri: "file:///a.rs".into(),
            range: range(2),
            severity: 2,
            source: "clippy".into(),
            code: "x".into(),
            message: "m".into(),
            channel: DiagnosticChannel::Push,
        },
    ];
    sort_diagnostics(&mut diagnostics);
    assert_eq!(diagnostics[0].uri, "file:///a.rs");
    assert_eq!(diagnostics[0].range.start.line, 2);
    assert_eq!(diagnostics[2].uri, "file:///b.rs");

    let mut locations = vec![
        Location {
            uri: "file:///a.rs".into(),
            range: range(5),
        },
        Location {
            uri: "file:///a.rs".into(),
            range: range(5),
        },
        Location {
            uri: "file:///a.rs".into(),
            range: range(1),
        },
    ];
    sort_locations(&mut locations);
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[0].range.start.line, 1);
}

#[test]
fn merge_diagnostics_dedups_and_marks_provenance() {
    let diagnostic = |line: u64, message: &str, channel: DiagnosticChannel| Diagnostic {
        uri: "file:///a.rs".into(),
        range: Range {
            start: Position { line, character: 0 },
            end: Position { line, character: 3 },
        },
        severity: 1,
        source: "clippy".into(),
        code: "x".into(),
        message: message.into(),
        channel,
    };
    let push = vec![
        diagnostic(1, "shared", DiagnosticChannel::Push),
        diagnostic(4, "push only", DiagnosticChannel::Push),
    ];
    let pull = vec![
        diagnostic(1, "shared", DiagnosticChannel::Pull),
        diagnostic(7, "pull only", DiagnosticChannel::Pull),
    ];
    let merged = merge_diagnostics(push, pull);
    assert_eq!(merged.len(), 3);
    let channels: Vec<&str> = merged.iter().map(|d| d.channel.as_str()).collect();
    assert_eq!(channels, vec!["push+pull", "push", "pull"]);
    // Same-channel duplicates also collapse.
    let again = merge_diagnostics(
        vec![diagnostic(1, "shared", DiagnosticChannel::Push)],
        vec![diagnostic(1, "shared", DiagnosticChannel::Push)],
    );
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].channel, DiagnosticChannel::Push);
}

#[test]
fn uri_codec_roundtrips_and_relativizes() {
    let path = uri_to_path("file:///tmp/some%20dir/a.rs").expect("decode");
    assert_eq!(path, PathBuf::from("/tmp/some dir/a.rs"));
    let root = PathBuf::from("/tmp/some dir");
    let relative = relativize_uri("file:///tmp/some%20dir/a.rs", &root).expect("relativize");
    assert_eq!(relative, "file:///a.rs");
}

// --- Adversarial ---------------------------------------------------

#[test]
fn config_violations_are_typed_config_invalid() {
    let dir = temp_dir("cfg-bad");
    // Relative binary path.
    let bad = VALID_SERVER.replace("/bin/true", "relative/true");
    let error = Config::load(&write_config(&dir, &bad)).expect_err("relative binary refused");
    assert_eq!(error.code(), "ConfigInvalid");
    // Duplicate server id.
    let dup = format!("{VALID_SERVER}\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &dup)).expect_err("duplicate id refused");
    assert_eq!(error.code(), "ConfigInvalid");
    // Gated posture without an allowlist: an ambiguous posture,
    // refused at startup, never silently defaulted.
    let gated = format!("mutation = \"gated\"\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &gated)).expect_err("gated without allowlist");
    assert_eq!(error.code(), "ConfigInvalid");
    // Unknown readiness predicate.
    let readiness = VALID_SERVER.replace("immediate", "whenever");
    let error = Config::load(&write_config(&dir, &readiness)).expect_err("bad readiness");
    assert_eq!(error.code(), "ConfigInvalid");
}

#[test]
fn config_no_publish_means_empty_out_of_bounds_is_refused() {
    let dir = temp_dir("cfg-silence-bad");
    // Below the floor: indistinguishable from "no publish yet".
    let body = format!("{VALID_SERVER}no_publish_means_empty_ms = 100\n");
    let error = Config::load(&write_config(&dir, &body)).expect_err("sub-floor window refused");
    assert_eq!(error.code(), "ConfigInvalid");
    // Above the ceiling: a second deadline, not a bounded wait.
    let body = format!("{VALID_SERVER}no_publish_means_empty_ms = 120001\n");
    let error = Config::load(&write_config(&dir, &body)).expect_err("over-ceiling refused");
    assert_eq!(error.code(), "ConfigInvalid");
    // At or past the ready deadline: the ready deadline would
    // expire first, so the opt-in could never fire — a config
    // that silently does nothing is refused, not carried.
    let body = format!("ready_timeout_ms = 3000\n{VALID_SERVER}no_publish_means_empty_ms = 5000\n");
    let error = Config::load(&write_config(&dir, &body)).expect_err("window past deadline");
    assert_eq!(error.code(), "ConfigInvalid");
}

#[test]
fn config_send_root_path_non_bool_is_refused() {
    let dir = temp_dir("cfg-rootpath-bad");
    // A string is not a boolean opt-in: the parse refusal
    // surfaces as the typed ConfigInvalid, never a silently
    // defaulted false.
    let body = format!("{VALID_SERVER}send_root_path = \"yes\"\n");
    let error = Config::load(&write_config(&dir, &body)).expect_err("non-bool opt-in refused");
    assert_eq!(error.code(), "ConfigInvalid");
}

#[test]
fn config_serve_d_entry_missing_extension_language_id_is_refused() {
    let dir = temp_dir("cfg-served-bad");
    // The `.di` extension declared without a language id: the
    // bridge would have no didOpen authority for interface files.
    let bad = SERVED_SERVER.replace(
        "language_ids = { d = \"d\", di = \"d\" }",
        "language_ids = { d = \"d\" }",
    );
    let error =
        Config::load(&write_config(&dir, &bad)).expect_err("missing di language id refused");
    assert_eq!(error.code(), "ConfigInvalid");
    // The positional-pairing fallback cannot rescue two extensions
    // against one language either.
    let bad = SERVED_SERVER.replace("language_ids = { d = \"d\", di = \"d\" }\n", "");
    let error = Config::load(&write_config(&dir, &bad)).expect_err("unpaired extensions refused");
    assert_eq!(error.code(), "ConfigInvalid");
}

#[test]
fn config_mutation_posture_ambiguity_is_refused() {
    let dir = temp_dir("cfg-posture");
    // An allowlist while the posture is off.
    let body = format!("mutation_allowlist = [\"alice\"]\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &body)).expect_err("allowlist while off");
    assert_eq!(error.code(), "ConfigInvalid");
    // Gated with an explicitly empty allowlist.
    let body = format!("mutation = \"gated\"\nmutation_allowlist = []\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &body)).expect_err("gated with empty list");
    assert_eq!(error.code(), "ConfigInvalid");
    // Gated with a blank identity name.
    let body = format!("mutation = \"gated\"\nmutation_allowlist = [\"  \"]\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &body)).expect_err("gated with blank name");
    assert_eq!(error.code(), "ConfigInvalid");
    // An unknown posture string.
    let body = format!("mutation = \"sometimes\"\n{VALID_SERVER}");
    let error = Config::load(&write_config(&dir, &body)).expect_err("unknown posture");
    assert_eq!(error.code(), "ConfigInvalid");
}

#[test]
fn gate_decide_denies_each_check_independently() {
    let allowlist = vec!["alice".to_string()];
    let cases: Vec<(GateDecision, &str)> = vec![
        (
            decide(
                MutationPosture::Off,
                Some("alice"),
                &allowlist,
                HandleState::Valid,
                VersionState::Current,
            ),
            "posture is off",
        ),
        (
            decide(
                MutationPosture::Gated,
                None,
                &allowlist,
                HandleState::Valid,
                VersionState::Current,
            ),
            "no client identity",
        ),
        (
            decide(
                MutationPosture::Gated,
                Some("mallory"),
                &allowlist,
                HandleState::Valid,
                VersionState::Current,
            ),
            "not on the mutation allowlist",
        ),
        (
            decide(
                MutationPosture::Gated,
                Some("alice"),
                &allowlist,
                HandleState::Missing,
                VersionState::Current,
            ),
            "unknown action handle",
        ),
        (
            decide(
                MutationPosture::Gated,
                Some("alice"),
                &allowlist,
                HandleState::Used,
                VersionState::Current,
            ),
            "single-use",
        ),
        (
            decide(
                MutationPosture::Gated,
                Some("alice"),
                &allowlist,
                HandleState::WrongSession,
                VersionState::Current,
            ),
            "different session",
        ),
        (
            decide(
                MutationPosture::Gated,
                Some("alice"),
                &allowlist,
                HandleState::Valid,
                VersionState::Drifted,
            ),
            "changed since",
        ),
    ];
    for (decision, needle) in cases {
        match decision {
            GateDecision::Deny(reason) => {
                assert!(
                    reason.contains(needle),
                    "reason {reason:?} lacks {needle:?}"
                )
            }
            GateDecision::Allow => panic!("expected a denial mentioning {needle:?}"),
        }
    }
}

#[test]
fn framing_rejects_oversized_negative_and_garbage_before_allocation() {
    // Oversized: only the header exists in the stream. If the reader
    // tried to allocate or read the body first, the error would be a
    // truncation error instead of the cap error.
    let mut cursor = Cursor::new(b"Content-Length: 99999999\r\n\r\n".to_vec());
    let error = read_message(&mut cursor, "srv").expect_err("oversized refused");
    assert_eq!(error.code(), "MalformedServerTraffic");
    assert!(error.to_string().contains("MAX_FRAME_BYTES"), "{error}");

    let mut cursor = Cursor::new(b"Content-Length: -5\r\n\r\n".to_vec());
    let error = read_message(&mut cursor, "srv").expect_err("negative refused");
    assert_eq!(error.code(), "MalformedServerTraffic");

    let body = b"not json";
    let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    frame.extend_from_slice(body);
    let mut cursor = Cursor::new(frame);
    let error = read_message(&mut cursor, "srv").expect_err("garbage refused");
    assert_eq!(error.code(), "MalformedServerTraffic");
}

#[test]
fn budget_overflow_is_typed_with_true_item_count() {
    let big = serde_json::json!({"items": "x".repeat(5000)});
    let error = enforce_budget(&big, 42, 1024).expect_err("over budget");
    match error {
        BridgeError::ResultTooLarge {
            items,
            budget_bytes,
        } => {
            assert_eq!(items, 42);
            assert_eq!(budget_bytes, 1024);
        }
        other => panic!("expected ResultTooLarge, got {other:?}"),
    }
}

#[test]
fn path_escapes_are_refused_in_all_forms() {
    let dir = temp_dir("escape");
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).expect("mkdir ws");
    std::fs::write(workspace.join("inside.rs"), "fn main() {}\n").expect("write inside");
    let outside = dir.join("outside.rs");
    std::fs::write(&outside, "fn secret() {}\n").expect("write outside");
    let root = workspace.canonicalize().expect("canonical ws");

    // Textual traversal.
    let error = resolve_within(&root, "../outside.rs").expect_err("dotdot refused");
    assert_eq!(error.code(), "WorkspaceEscape");
    // Absolute path outside the workspace.
    let error =
        resolve_within(&root, outside.to_str().expect("utf8")).expect_err("absolute refused");
    assert_eq!(error.code(), "WorkspaceEscape");
    // Symlink inside the workspace pointing out.
    std::os::unix::fs::symlink(&outside, workspace.join("link.rs")).expect("symlink");
    let error = resolve_within(&root, "link.rs").expect_err("symlink escape refused");
    assert_eq!(error.code(), "WorkspaceEscape");
    // Non-file URI scheme.
    let error = uri_to_path("https://example.com/a.rs").expect_err("scheme refused");
    assert_eq!(error.code(), "WorkspaceEscape");
    // A URI outside the workspace cannot be relativized into a result.
    let error = relativize_uri("file:///etc/passwd", &root).expect_err("outside uri refused");
    assert_eq!(error.code(), "WorkspaceEscape");
    // The legitimate inside path resolves.
    let ok = resolve_within(&root, "inside.rs").expect("inside resolves");
    assert!(ok.ends_with("inside.rs"));
}

#[test]
fn supervisor_stat_parse_reads_pgrp_and_starttime() {
    // Field layout after the comm: state ppid pgrp session tty_nr
    // tpgid flags ... starttime is overall field 22 (index 19 of
    // the post-comm tail). Fixtures counted token by token.
    let line = "1659452 (head) R 1441586 1659452 1659452 0 -1 4194304 426 140 0 0 0 0 0 0 20 0 1 0 119799232 2785280";
    assert_eq!(
        theodolite::supervisor::parse_stat(line),
        Some((1659452, 119799232))
    );
    // A comm containing spaces and parentheses must not shift the
    // fields: parsing starts after the LAST closing paren.
    let weird = "42 (weird ) name (x) S 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 777 0";
    assert_eq!(theodolite::supervisor::parse_stat(weird), Some((42, 777)));
    // Adversarial: truncated and garbage lines parse to None, never
    // a panic or a wrong group.
    assert_eq!(theodolite::supervisor::parse_stat("42 (x) S 1"), None);
    assert_eq!(theodolite::supervisor::parse_stat(""), None);
    assert_eq!(theodolite::supervisor::parse_stat("no parens at all"), None);
    assert_eq!(
        theodolite::supervisor::parse_stat("1 (x) S a b c 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0"),
        None
    );
}

// --- Checker stanzas: config validation (design §9.1.1, §9.2.8) ---

use theodolite::checker_glslang::{
    ParseInput, derive_stage, output_named_sources, parse_depfile, parse_run,
};

/// A GLSL-owning server stanza (glsld's shape): the diagnostics
/// owner for the GLSL extensions, against which checker ownership
/// is validated.
const GLSLD_SERVER: &str = r#"
[[server]]
id = "glsld"
binary = "/bin/true"
version_probe = ["--version"]
expect_version = "true 1.0"
languages = ["glsl"]
extensions = ["frag", "vert", "geom", "comp", "tesc", "tese", "glsl"]
language_ids = { frag = "glsl", vert = "glsl", geom = "glsl", comp = "glsl", tesc = "glsl", tese = "glsl", glsl = "glsl" }
readiness = "immediate"
diagnostics_owner = true
"#;

/// The design §2.1 cross-check stanza, with /bin/true standing in
/// for the tool binary (config load validates shape, not tools).
const VALID_CHECKER: &str = r#"
[[checker]]
id = "glslang-vulkan-crosscheck"
parser = "glslang-validator-1"
binary = "/bin/true"
version_probe = ["--version"]
expect_version = "true 1.0"
languages = ["glsl"]
extensions = ["frag", "vert", "geom", "comp", "tesc", "tese", "glsl"]
language_ids = { frag = "glsl", vert = "glsl", geom = "glsl", comp = "glsl", tesc = "glsl", tese = "glsl", glsl = "glsl" }
stage_by_extension = { frag = "frag", vert = "vert", geom = "geom", comp = "comp", tesc = "tesc", tese = "tese" }
authority = "cross-check"
trigger = "on-sync"
root_markers = [".git", "shaders.toml"]
command = ["/bin/true", "-V", "--target-env", "vulkan1.3", "--error-column", "--stdin", "-S", "{stage}", "-I{file_dir}", "-I{project_root}", "--depfile", "{depfile}", "-o", "{output}"]
env = { PATH = "/usr/local/bin:/usr/bin:/bin" }
"#;

fn load_config(tag: &str, body: &str) -> Result<Config, BridgeError> {
    let dir = temp_dir(tag);
    let path = write_config(&dir, body);
    Config::load(&path)
}

fn assert_config_invalid(tag: &str, body: &str) {
    match load_config(tag, body) {
        Err(BridgeError::ConfigInvalid { .. }) => {}
        Err(other) => panic!("{tag}: expected ConfigInvalid, got {other:?}"),
        Ok(_) => panic!("{tag}: expected ConfigInvalid, config loaded"),
    }
}

#[test]
fn checker_crosscheck_stanza_loads_and_server_routing_is_unchanged() {
    let body = format!("{GLSLD_SERVER}{VALID_CHECKER}");
    let config = load_config("cfg-checker-ok", &body).expect("cross-check stanza loads");
    assert_eq!(config.checkers.len(), 1);
    let entry = config
        .checker_by_id("glslang-vulkan-crosscheck")
        .expect("checker resolves by id");
    assert_eq!(entry.authority.as_str(), "cross-check");
    // Extension routing still considers servers only (§4.1): the
    // checker is reachable solely by explicit id.
    assert_eq!(
        config.server_for_extension("frag").expect("frag routes").id,
        "glsld"
    );
    assert!(config.server_by_id("glslang-vulkan-crosscheck").is_none());
}

#[test]
fn checker_owner_overlapping_an_lsp_owner_is_rejected() {
    let body = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("cross-check", "owner")
    );
    assert_config_invalid("cfg-checker-owner-overlap", &body);
}

#[test]
fn checker_owner_on_an_unclaimed_extension_loads() {
    let owner = r#"
[[checker]]
id = "mesh-owner"
parser = "glslang-validator-1"
binary = "/bin/true"
version_probe = ["--version"]
expect_version = "true 1.0"
languages = ["glsl"]
extensions = ["mesh"]
language_ids = { mesh = "glsl" }
stage_by_extension = { mesh = "mesh" }
authority = "owner"
trigger = "on-sync"
root_markers = [".git"]
command = ["/bin/true", "-V", "--error-column", "--stdin", "-S", "{stage}", "-I{file_dir}", "-I{project_root}", "--depfile", "{depfile}", "-o", "{output}"]
"#;
    let body = format!("{GLSLD_SERVER}{owner}");
    let config = load_config("cfg-checker-owner-free", &body).expect("owner on free extension");
    assert_eq!(config.checkers.len(), 1);
}

#[test]
fn checker_two_owners_on_one_extension_are_rejected() {
    let one = VALID_CHECKER
        .replace("glslang-vulkan-crosscheck", "owner-one")
        .replace("cross-check", "owner")
        .replace(
            "extensions = [\"frag\", \"vert\", \"geom\", \"comp\", \"tesc\", \"tese\", \"glsl\"]",
            "extensions = [\"mesh\"]",
        )
        .replace(
            "language_ids = { frag = \"glsl\", vert = \"glsl\", geom = \"glsl\", comp = \"glsl\", tesc = \"glsl\", tese = \"glsl\", glsl = \"glsl\" }",
            "language_ids = { mesh = \"glsl\" }",
        )
        .replace(
            "stage_by_extension = { frag = \"frag\", vert = \"vert\", geom = \"geom\", comp = \"comp\", tesc = \"tesc\", tese = \"tese\" }",
            "stage_by_extension = { mesh = \"mesh\" }",
        );
    let two = one.replace("owner-one", "owner-two");
    let body = format!("{GLSLD_SERVER}{one}{two}");
    assert_config_invalid("cfg-checker-two-owners", &body);
}

#[test]
fn checker_id_colliding_with_a_server_id_is_rejected() {
    let body = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("glslang-vulkan-crosscheck", "glsld")
    );
    assert_config_invalid("cfg-checker-id-collision", &body);
}

#[test]
fn checker_missing_authority_is_rejected() {
    let body = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("authority = \"cross-check\"\n", "")
    );
    assert_config_invalid("cfg-checker-no-authority", &body);
}

#[test]
fn checker_unknown_parser_and_trigger_are_rejected() {
    let bad_parser = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("glslang-validator-1", "regex-1")
    );
    assert_config_invalid("cfg-checker-bad-parser", &bad_parser);
    let bad_trigger = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("on-sync", "on-save")
    );
    assert_config_invalid("cfg-checker-bad-trigger", &bad_trigger);
}

#[test]
fn checker_command_contract_violations_are_rejected() {
    // command[0] must be the probed binary.
    let mismatch = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("command = [\"/bin/true\"", "command = [\"/bin/false\"")
    );
    assert_config_invalid("cfg-checker-cmd-mismatch", &mismatch);
    // Placeholders substitute whole elements only.
    let embedded = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("\"{stage}\"", "\"--stage={stage}\"")
    );
    assert_config_invalid("cfg-checker-cmd-embedded", &embedded);
    // Unknown placeholders are refused.
    let unknown = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("\"{stage}\"", "\"{bogus}\"")
    );
    assert_config_invalid("cfg-checker-cmd-unknown", &unknown);
    // The glslang profile requires --error-column.
    let no_column = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("\"--error-column\", ", "")
    );
    assert_config_invalid("cfg-checker-cmd-nocolumn", &no_column);
    // Suppression flags are refused by the profile.
    let quiet = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("\"-V\", ", "\"-V\", \"--quiet\", ")
    );
    assert_config_invalid("cfg-checker-cmd-quiet", &quiet);
    // The per-run output placeholder appears at most once.
    let dup_output = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace(
            "\"-o\", \"{output}\"",
            "\"-o\", \"{output}\", \"-o\", \"{output}\""
        )
    );
    assert_config_invalid("cfg-checker-cmd-dupout", &dup_output);
    // Every claimed extension but bare glsl needs a stage.
    let no_stage = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace(", tese = \"tese\" }", " }")
    );
    assert_config_invalid("cfg-checker-cmd-nostage", &no_stage);
    // A split `-I` is refused at load: this glslang build takes
    // the include directory glued only, and a split form would
    // otherwise fail every run with a command-line error.
    let split_include = format!(
        "{GLSLD_SERVER}{}",
        VALID_CHECKER.replace("\"-I{file_dir}\"", "\"-I\", \"{file_dir}\"")
    );
    assert_config_invalid("cfg-checker-cmd-spliti", &split_include);
}

#[test]
fn checker_bound_and_marker_violations_are_rejected() {
    let cases: Vec<(String, String)> = vec![
        (
            "debounce".to_string(),
            VALID_CHECKER.replace(
                "trigger = \"on-sync\"",
                "trigger = \"on-sync\"\ndebounce_ms = 5001",
            ),
        ),
        (
            "timeout".to_string(),
            VALID_CHECKER.replace(
                "trigger = \"on-sync\"",
                "trigger = \"on-sync\"\ntimeout_ms = 99",
            ),
        ),
        (
            "input".to_string(),
            VALID_CHECKER.replace(
                "trigger = \"on-sync\"",
                "trigger = \"on-sync\"\nmax_input_bytes = 65535",
            ),
        ),
        (
            "diagnostics".to_string(),
            VALID_CHECKER.replace(
                "trigger = \"on-sync\"",
                "trigger = \"on-sync\"\nmax_diagnostics = 0",
            ),
        ),
        (
            "markers-empty".to_string(),
            VALID_CHECKER.replace(
                "root_markers = [\".git\", \"shaders.toml\"]",
                "root_markers = []",
            ),
        ),
        (
            "markers-escape".to_string(),
            VALID_CHECKER.replace(
                "root_markers = [\".git\", \"shaders.toml\"]",
                "root_markers = [\"../up\"]",
            ),
        ),
        (
            "binary-relative".to_string(),
            VALID_CHECKER.replace("binary = \"/bin/true\"", "binary = \"bin/true\""),
        ),
    ];
    for (tag, stanza) in cases {
        let body = format!("{GLSLD_SERVER}{stanza}");
        assert_config_invalid(&format!("cfg-checker-bad-{tag}"), &body);
    }
}

/// The acceptance gate from the gdshader coordination update: the
/// CURRENT deployed bridge.toml shape — 44 server stanzas and the
/// 11 checker stanzas, with `send_root_path = true` on gdshader-lsp
/// and apex-language-server — must load. (Shape re-pinned at the
/// batch-5 repo sync, 2026-11-28; re-pinned again at next-10 set 1
/// the same day: +nixd server, +statix-check/+deadnix-check
/// checkers, nil binary path repaired; at set 2:
/// +luacheck-check checker; and at set 3: +basedpyright
/// server, +ruff-check checker; and at set 5:
/// +cmakelint-check/+checkmake-check checkers;
/// and at set 6: +actionlint-check checker;
/// and at set 7: +vnu-check checker;
/// and at set 8: +clangd-cuda server;
/// and at set 9: +svelte-language-server server;
/// and at set 10: +lemminx server;
/// and at set 11: +ron-check checker;
/// and at next-ten-20261129 set 1: +markdownlint-cli2-check checker;
/// and at next-ten-20261129 set 2: +shellcheck-check checker;
/// and at next-ten-20261129 sets 3/4/5/7/8/10: +staticcheck-check,
/// +biome-check, +clang-tidy-check, +yamllint-check, +ktlint-check,
/// +buf-check checkers. Sets 6 (Salesforce) and 9 (GDScript) held
/// for the improvement walk -- see EXECUTION-20261129 note;
/// and at improvement-walk W-1 (Owner ruling 2026-11-29):
/// +marksman server, diagnostics_owner = false;
/// and at next-languages-20261129 fixture re-pin
/// (2026-11-29): +gdlint-check, +sf-code-analyzer-check,
/// +firestore-rules-check checkers -- the local-only
/// tooling-ten landings synced from the live config
/// (44 servers / 22 checkers);
/// and at next-languages-20261129 set 3: +systemd-lsp server;
/// and at next-languages-20261129 set 2: +fish-language-server server;
/// and at next-languages-20261129 set 5: +ols server;
/// and at next-languages-20261129 set 7: +texlab server;
/// and at next-languages-20261129 set 1: +powershell-editor-services server;
/// and at next-languages-20261129 set 8: +postgres-language-server server;
/// and at next-languages-20261129 set 9: +asm-lsp server;
/// and at next-languages-20261129 set 6: +jdtls server;
/// and at next-languages-20261129 set 4: +metals server;
/// and at next-languages-20261129 set 10: +just-lsp server;
/// and at next-languages-20261130 set 11: +dart-lsp server;
/// and at next20-20261201 rank 4: +dockerfile-language-server server;
/// and at next20-20261201 rank 6: +intelephense server;
/// and at next20-20261201 rank 9: +terraform-ls server;
/// and at theodolite-next20-20261201 rank 5: +elixir-lsp server;
/// and at next20-20261201 rank 18: +nginx-language-server server;
/// and at next20-20261201 rank 17: +tinymist server;
/// and at next20-20261201 rank 19: +regal server;
/// and at next20-20261201 rank 16: +mdx-language-server server;
/// and at next20-20261201 rank 13: +air server;
/// and at next20-20261201 rank 15: +vue-language-server server;
/// and at next20-20261201 rank 8: +sourcekit-lsp server;
/// and at theodolite-next20-20261201 rank 2: +prisma-language-server server;
/// and at next20-20261201 rank 3: +graphql-lsp server;
/// and at next20-20261201 rank 12: +atlas-ls server;
/// and at next20-20261201 rank 1: +sqls server;
/// and at theodolite-next20-20261201 rank 10: +cypher-language-server server;
/// and at next20-20261201 rank 7: +ruby-lsp server;
/// and at next20-20261201 rank 14: +julia-lsp server;
/// and at theodolite-next20-20261201 rank 20 cure: +dbt-ls server;
/// and at theodolite-next20-20261201 rank 11: +qlue-ls server;
/// and at theodolite-python-tooling-20261222 (Owner commission
/// 2026-12-22, config restored from this fixture after the
/// salvo-templates displacement): +ty, +pyrefly, +ruff servers
/// (Python to the diver spec);
/// and at the same commission, 20 new languages: +nil server
/// (Nix; nixd/statix-check/deadnix-check re-pinned), +ltex-ls-plus
/// server (Markdown; marksman no_publish_means_empty cure),
/// +haskell-language-server, +elp, +perlnavigator, +clojure-lsp,
/// +crystalline, +fortls, +solc, +svls, +veridian, +ocamllsp,
/// +fsautocomplete, +janet-lsp, +matlab-lsp, +puppet-lsp,
/// +jinja-lsp, +fennel-ls, +elm-language-server, +nls servers;
/// and at the same commission, alternates for blocked slots:
/// +rescript-lsp, +templ, +jsonnet-ls, +qmlls, +vim-lsp servers
/// (103 servers total).)
#[test]
fn deployed_bridge_toml_shape_loads() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/deployed-bridge.toml");
    let config = Config::load(&path).expect("deployed bridge.toml shape loads");
    assert_eq!(config.servers.len(), 113);
    let checker_ids: Vec<&str> = config.checkers.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        checker_ids,
        [
            "glslang-vulkan-crosscheck",
            "shaderlab-hlsl-check",
            "statix-check",
            "deadnix-check",
            "luacheck-check",
            "ruff-check",
            "cmakelint-check",
            "checkmake-check",
            "actionlint-check",
            "vnu-check",
            "ron-check",
            "markdownlint-cli2-check",
            "shellcheck-check",
            "staticcheck-check",
            "biome-check",
            "clang-tidy-check",
            "yamllint-check",
            "ktlint-check",
            "buf-check",
            "gdlint-check",
            "sf-code-analyzer-check",
            "firestore-rules-check",
            // Bridge-expansion linters (2026-12-28): [[linter]]
            // stanzas validate into the checker machinery, so
            // they appear in this list after the 22 checkers.
            "pycodestyle",
            "mypy",
            "pylint",
            "bandit",
            "vint",
            "cython-lint",
        ]
    );
    // Bridge-expansion arms (2026-12-28), each stanza admitted
    // by its own live planted-control gate.
    assert_eq!(config.formatters.len(), 27);
    assert_eq!(config.daps.len(), 6);
    assert_eq!(config.scips.len(), 5);
    let gdshader = config
        .server_by_id("gdshader-lsp")
        .expect("gdshader stanza present");
    assert!(gdshader.send_root_path);
    assert_eq!(
        config.servers.iter().filter(|s| s.send_root_path).count(),
        2
    );
    // W-1 (Owner ruling 2026-11-29): marksman is present as the
    // Markdown feature server and must NOT own diagnostics --
    // no server owns .md diagnostics; markdownlint-cli2-check
    // is the .md/.mdx cross-check checker (authority wording
    // corrected wave-3, 2026-12-01: the earlier phrasing here
    // and in two stanza headers called the checker the .md
    // diagnostics "owner", conflating the owner and
    // cross-check authority classes).
    let marksman = config
        .server_by_id("marksman")
        .expect("marksman stanza present");
    assert!(!marksman.diagnostics_owner);
    assert_eq!(marksman.extensions, ["md", "mdx"]);
    // Set 7 (next-languages-20261129): texlab owns .tex
    // diagnostics; bib is deliberately NOT claimed (a
    // standalone clean .bib carries an "Unused entry" hint,
    // so it has no clean baseline to gate).
    let texlab = config
        .server_by_id("texlab")
        .expect("texlab stanza present");
    assert!(texlab.diagnostics_owner);
    assert_eq!(texlab.extensions, ["tex"]);
    assert_eq!(texlab.expect_version, "texlab 5.26.0");
    // Set 1 (next-languages-20261129): PowerShellEditorServices
    // owns .ps1/.psm1/.psd1 diagnostics (parser + PSScriptAnalyzer
    // classes); undefined command/variable reads publish nothing
    // under this server and are deliberately not claimed.
    let pses = config
        .server_by_id("powershell-editor-services")
        .expect("powershell-editor-services stanza present");
    assert!(pses.diagnostics_owner);
    assert_eq!(pses.extensions, ["ps1", "psm1", "psd1"]);
    assert_eq!(pses.expect_version, "PowerShellEditorServices 4.7.0");
    // Set 8 (next-languages-20261129): postgres-language-server
    // owns .sql diagnostics for the connection-free parse class
    // only; an unknown-table reference publishes nothing without
    // a database connection and is deliberately not claimed.
    let pgls = config
        .server_by_id("postgres-language-server")
        .expect("postgres-language-server stanza present");
    assert!(pgls.diagnostics_owner);
    assert_eq!(pgls.extensions, ["sql"]);
    assert_eq!(pgls.expect_version, "Version: 0.28.2");
    // Set 9 (next-languages-20261129): asm-lsp owns .s/.S
    // diagnostics for the x86-64 GAS class only; the .asm
    // extension (no clean NASM baseline under the GAS default
    // config) and other instruction sets are deliberately not
    // claimed.
    let asmls = config
        .server_by_id("asm-lsp")
        .expect("asm-lsp stanza present");
    assert!(asmls.diagnostics_owner);
    assert_eq!(asmls.extensions, ["s", "S"]);
    assert_eq!(asmls.expect_version, "0.10.1");
    // Set 6 (next-languages-20261129): jdtls owns .java
    // diagnostics (compile class, build-file-less single-file
    // projects via the invisible project). The pin is the
    // server's own first-response serverInfo string, answered
    // by the wrapper -- jdtls has no --version exit path, and
    // its 1.62.0 bundles require JDK 25 (see stanza header).
    let jdtls = config.server_by_id("jdtls").expect("jdtls stanza present");
    assert!(jdtls.diagnostics_owner);
    assert_eq!(jdtls.extensions, ["java"]);
    assert_eq!(
        jdtls.expect_version,
        "JDT Language Server (Standard) 1.62.0-SNAPSHOT"
    );

    // Set 4 (next-languages-20261129): metals owns .scala
    // diagnostics (compile class, gated on a scala-cli build
    // marker; see stanza header). The pin is the stable
    // identity line of the server's own --version output,
    // extracted by the wrapper at probe time -- the full
    // output is multi-line and unstable offline. The route
    // is offline-by-construction (COURSIER_MODE=offline in
    // the stanza env and the wrapper; pre-check proven under
    // bwrap --unshare-net, see stanza header).
    let metals = config
        .server_by_id("metals")
        .expect("metals stanza present");
    assert!(metals.diagnostics_owner);
    assert_eq!(metals.extensions, ["scala"]);
    assert_eq!(metals.expect_version, "metals 1.6.9");
    // Set 10 (next-languages-20261129): just-lsp owns .just
    // diagnostics (undefined-identifier + syntax-error classes,
    // measured at the gate). Routing is by extension only, so
    // a bare justfile/Justfile cannot route (the Make/CMake
    // bare-name gap) and is deliberately not claimed.
    let justls = config
        .server_by_id("just-lsp")
        .expect("just-lsp stanza present");
    assert!(justls.diagnostics_owner);
    assert_eq!(justls.extensions, ["just"]);
    assert_eq!(justls.expect_version, "just-lsp 0.12.0");
    // Set 11 (next-languages-20261130, post-programme):
    // dart-lsp owns .dart diagnostics (invalid_assignment
    // class, measured at the gate). The pin is the SDK
    // binary's full verbatim `dart --version` line. An
    // unopened clean file publishes nothing under this
    // server, so the stanza carries the
    // no_publish_means_empty_ms opt-in (see stanza header).
    let dartls = config
        .server_by_id("dart-lsp")
        .expect("dart-lsp stanza present");
    assert!(dartls.diagnostics_owner);
    assert_eq!(dartls.extensions, ["dart"]);
    assert_eq!(
        dartls.expect_version,
        "Dart SDK version: 3.14.1 (stable) (Tue Nov 17 00:01:24 2026 -0800) on \"linux_x64\""
    );
    // Rank 4 (next20-20261201): dockerfile-language-server
    // owns .dockerfile diagnostics (code 38 /
    // dockerfile-utils class, measured at the gate). The
    // pin is the wrapper's verbatim probe line (the server
    // has no --version exit path). A clean opened file
    // publishes an empty list under this server, so the
    // stanza carries no no_publish_means_empty_ms opt-in
    // (see stanza header). Bare `Dockerfile` basenames are
    // NOT claimed: bridge routing is extension-only.
    let dockerfilels = config
        .server_by_id("dockerfile-language-server")
        .expect("dockerfile-language-server stanza present");
    assert!(dockerfilels.diagnostics_owner);
    assert_eq!(dockerfilels.extensions, ["dockerfile"]);
    assert_eq!(
        dockerfilels.expect_version,
        "dockerfile-language-server 0.15.0"
    );
    // Rank 6 (next20-20261201): intelephense owns .php
    // diagnostics (P1010 undefined-function + P1008
    // undefined-variable classes, measured at the gate).
    // The pin is the wrapper's verbatim probe line, answered
    // from the installed npm package version (the server has
    // no --version exit path). A clean opened file publishes
    // an explicit empty array under this server, so the
    // stanza carries no no_publish_means_empty_ms opt-in
    // (see stanza header).
    let intelephense = config
        .server_by_id("intelephense")
        .expect("intelephense stanza present");
    assert!(intelephense.diagnostics_owner);
    assert_eq!(intelephense.extensions, ["php"]);
    assert_eq!(intelephense.expect_version, "intelephense 1.18.5");
    // Rank 9 (next20-20261201): terraform-ls owns
    // .tf diagnostics (the "Unexpected attribute" /
    // "No declaration found" classes, source "Terraform",
    // no code field, measured at the gate on .tf).
    // .tfvars/.hcl are claimed for routing and open under
    // this server, but planted errors there published
    // NOTHING in the recorded controls -- re-measured
    // firsthand in the wave-3 cure (2026-12-01): a planted
    // .tf error published while .tfvars and .hcl stayed
    // silent through 40 s windows, in and out of a valid
    // module. Diagnostics ownership in the measured sense
    // is the .tf publish; see stanza header. The pin is
    // the binary's verbatim `terraform-ls --version`
    // output. A clean .tf publishes an explicit empty
    // list under this server, so the stanza carries no
    // no_publish_means_empty_ms opt-in.
    let terraformls = config
        .server_by_id("terraform-ls")
        .expect("terraform-ls stanza present");
    assert!(terraformls.diagnostics_owner);
    assert_eq!(terraformls.extensions, ["tf", "tfvars", "hcl"]);
    assert_eq!(terraformls.expect_version, "0.39.1");
    // Rank 5 (theodolite-next20-20261201): elixir-lsp owns
    // .ex diagnostics (source "Elixir", no code field;
    // CompileError + undefined-variable class, measured at
    // the gate). .exs is claimed and opens under the same
    // language id, but the diagnostics claim is the .ex
    // class: the recorded measurement — re-run firsthand
    // in the wave-3 cure (2026-12-01) — shows the same
    // planted undefined-variable error publishing in a
    // project .ex file and publishing only EMPTY sets in
    // a .exs script (scripts are not compiled as project
    // modules; see stanza header). The pin is the wrapper's probe answer: the
    // server has no --version exit path, so the wrapper
    // answers with the pinned release identity (ols
    // precedent), which matches the server's initialize
    // serverInfo version.
    let elixirls = config
        .server_by_id("elixir-lsp")
        .expect("elixir-lsp stanza present");
    assert!(elixirls.diagnostics_owner);
    assert_eq!(elixirls.extensions, ["ex", "exs"]);
    assert_eq!(elixirls.expect_version, "elixir-ls 0.31.1");
    // Rank 18 (next20-20261201): nginx-language-server owns
    // NO .conf diagnostics (measured: the 0.9.0 package has
    // no diagnostics code; planted unknown-directive and
    // syntax-error fixtures published nothing) -- the stanza
    // serves hover/completion only, diagnostics_owner false
    // (vscode-html precedent). The pin is the venv binary's
    // verbatim `--version` output. "conf" is a generic
    // extension claimed honestly (see stanza header): the
    // bridge routes by extension only and nothing else
    // claims it.
    let nginxls = config
        .server_by_id("nginx-language-server")
        .expect("nginx-language-server stanza present");
    assert!(!nginxls.diagnostics_owner);
    assert_eq!(nginxls.extensions, ["conf"]);
    assert_eq!(nginxls.expect_version, "0.9.0");
    // Rank 17 (next20-20261201): tinymist owns .typ
    // diagnostics (unknown-variable class, source "typst",
    // no code field, measured at the gate). The pin is the
    // binary's full verbatim multi-line `tinymist
    // --version` output. An opened clean file publishes
    // nothing under this server, so the stanza carries the
    // no_publish_means_empty_ms opt-in (see stanza header).
    let tinymist = config
        .server_by_id("tinymist")
        .expect("tinymist stanza present");
    assert!(tinymist.diagnostics_owner);
    assert_eq!(tinymist.extensions, ["typ"]);
    assert_eq!(
        tinymist.expect_version,
        "tinymist \nBuild Timestamp:     2026-11-03T06:19:51.256320801Z\nBuild Git Describe:  VERGEN_IDEMPOTENT_OUTPUT\nCommit SHA:          VERGEN_IDEMPOTENT_OUTPUT\nCommit Date:         None\nCommit Branch:       None\nCargo Target Triple: x86_64-unknown-linux-gnu\nTypst Version:       0.15.1\nTypst Source:        git+https://github.com/Myriad-Dreamin/typst.git?tag=tinymist/v0.15.1#59b5999da8e74e74583069408d2564fc1f9bc973"
    );
    // Rank 19 (next20-20261201): regal owns .rego
    // diagnostics (both parse-class rego-parse-error /
    // regal/parse and lint-class defer-assignment /
    // regal/performance, measured at the gate). The pin
    // is the wrapper's single line: regal has no
    // --version flag and `regal version` prints a
    // seven-line build-metadata block, so the wrapper
    // answers the probe with the pinned line (see stanza
    // header). A clean file publishes an empty list, so
    // no no_publish_means_empty_ms opt-in is carried.
    let regal = config.server_by_id("regal").expect("regal stanza present");
    assert!(regal.diagnostics_owner);
    assert_eq!(regal.extensions, ["rego"]);
    assert_eq!(regal.expect_version, "regal 0.43.0");
    // Rank 16 (next20-20261201): mdx-language-server owns
    // .mdx diagnostics (micromark-extension-mdx-expression
    // class, measured at the gate). The pin is the probe
    // wrapper's verbatim line (the bin has no --version exit
    // path). An opened clean file publishes an empty array
    // under this server, so the stanza carries no
    // no_publish_means_empty_ms opt-in (see stanza header).
    // .md is NOT claimed -- marksman keeps it.
    let mdxls = config
        .server_by_id("mdx-language-server")
        .expect("mdx-language-server stanza present");
    assert!(mdxls.diagnostics_owner);
    assert_eq!(mdxls.extensions, ["mdx"]);
    assert_eq!(mdxls.expect_version, "mdx-language-server 0.6.4");
    // Rank 13 (next20-20261201): air is the R feature
    // (formatting) server and must NOT own diagnostics --
    // measured: this build's LSP publishes no diagnostics
    // at all (formatting-only; see stanza header). Both
    // extension cases are claimed (.R/.r) because bridge
    // routing is a case-sensitive exact match.
    let air = config.server_by_id("air").expect("air stanza present");
    assert!(!air.diagnostics_owner);
    assert_eq!(air.extensions, ["R", "r"]);
    assert_eq!(air.expect_version, "air 0.13.0");
    // Rank 15 (next20-20261201): vue-language-server owns
    // .vue diagnostics for the measured template class
    // (code 24, source "vue", via the null-answering
    // tsserver proxy wrapper; script TS diagnostics are
    // the named hybrid remainder -- see stanza header).
    // The pin is the real bin's verbatim `--version`.
    let vuels = config
        .server_by_id("vue-language-server")
        .expect("vue-language-server stanza present");
    assert!(vuels.diagnostics_owner);
    assert_eq!(vuels.extensions, ["vue"]);
    assert_eq!(vuels.expect_version, "3.3.14");
    // Rank 8 (next20-20261201): sourcekit-lsp owns .swift
    // diagnostics (SourceKit source, no code field,
    // measured at the gate). The pin is the wrapper's
    // probe answer: the verbatim first line of the Swift
    // 6.4.3 toolchain's `swift --version` (the server
    // itself has no --version exit path; see stanza
    // header). A clean file publishes an empty array, so
    // the stanza carries no no_publish_means_empty_ms.
    let skls = config
        .server_by_id("sourcekit-lsp")
        .expect("sourcekit-lsp stanza present");
    assert!(skls.diagnostics_owner);
    assert_eq!(skls.extensions, ["swift"]);
    assert_eq!(
        skls.expect_version,
        "Swift version 6.4.3 (swift-6.4.3-RELEASE)"
    );
    // Rank 2 (theodolite-next20-20261201): prisma-language-server
    // owns .prisma diagnostics (source "Prisma", no code field,
    // measured at the gate). The pin is the wrapper-answered
    // probe line (the server has no --version exit path; see
    // stanza header). A clean file publishes an empty
    // diagnostics array explicitly, so the stanza carries no
    // no_publish_means_empty_ms opt-in.
    let prismals = config
        .server_by_id("prisma-language-server")
        .expect("prisma-language-server stanza present");
    assert!(prismals.diagnostics_owner);
    assert_eq!(prismals.extensions, ["prisma"]);
    assert_eq!(prismals.expect_version, "prisma-language-server 31.13.0");
    // Rank 3 (next20-20261201): graphql-lsp owns
    // .graphql/.gql diagnostics (GraphQL: Validation class,
    // measured at the gate against a fixture schema). The
    // pin is the npm bin's verbatim `--version` output. A
    // clean opened file publishes an explicit empty array
    // under this server, so the stanza carries no
    // no_publish_means_empty_ms opt-in (see stanza header).
    let graphqlls = config
        .server_by_id("graphql-lsp")
        .expect("graphql-lsp stanza present");
    assert!(graphqlls.diagnostics_owner);
    assert_eq!(graphqlls.extensions, ["graphql", "gql"]);
    assert_eq!(graphqlls.expect_version, "4.0.1");
    // Rank 12 (next20-20261201): atlas-ls owns the suffixed
    // Atlas schema extensions (planted invalid-attribute
    // diagnostic, source "AtlasHCL", no code field, measured
    // at the gate). The pin is the binary's verbatim
    // two-line `atlas version` output. Plain .hcl is
    // deliberately NOT claimed (terraform-ls owns it).
    // Suffix delivery was the named bridge remainder at
    // landing; the wave-3 cure (2026-12-01) made derivation
    // suffix-aware, and the routing assertions at the end of
    // this test pin it (see stanza header).
    let atlasls = config
        .server_by_id("atlas-ls")
        .expect("atlas-ls stanza present");
    assert!(atlasls.diagnostics_owner);
    assert_eq!(
        atlasls.extensions,
        [
            "pg.hcl",
            "my.hcl",
            "lt.hcl",
            "sqlite.hcl",
            "ch.hcl",
            "clickhouse.hcl",
            "ms.hcl",
            "rs.hcl",
            "redshift.hcl"
        ]
    );
    assert_eq!(
        atlasls.expect_version,
        "atlas version v1.4.0\nhttps://github.com/ariga/atlas/releases/tag/v1.4.0"
    );
    // Rank 1 (next20-20261201): sqls is the dialect feature
    // server beside postgres-language-server -- same sql
    // extension, addressed by explicit name (the bridge's
    // pair shape), diagnostics_owner = false: sqls v0.2.48
    // publishes no diagnostics at all, and .sql gate
    // diagnostics stay with postgres (asserted unchanged
    // above). The pin is the binary's own verbatim
    // `sqls --version` line. No no_publish_means_empty_ms:
    // sqls's silence is no diagnostics channel, not an
    // empty set (see stanza header).
    let sqls = config.server_by_id("sqls").expect("sqls stanza present");
    assert!(!sqls.diagnostics_owner);
    assert_eq!(sqls.extensions, ["sql"]);
    assert_eq!(
        sqls.expect_version,
        "sqls version Version:0.2.48, Revision:7fcf633"
    );
    assert_eq!(sqls.no_publish_means_empty_ms, None);
    // Positive control, both directions, at config level:
    // the PostgreSQL owner still resolves by id with its
    // ownership intact, sqls resolves by id for dialect
    // work, and bare extension routing for sql refuses to
    // guess between the two -- it names the explicit-name
    // rule, which is the split's routing contract.
    assert!(pgls.diagnostics_owner);
    match config.server_for_extension("sql") {
        Err(error) => {
            assert!(
                format!("{error}").contains("name a server"),
                "sql ambiguity error names the explicit-name rule: {error}"
            );
        }
        Ok(entry) => panic!(
            "sql extension routing must not silently pick one dialect server, got {}",
            entry.id
        ),
    }
    // Rank 10 (theodolite-next20-20261201): cypher-language-server
    // owns .cypher diagnostics (the planted malformed-MATCH
    // syntax class, measured at the gate; this server emits
    // no diagnostic code/source). The pin is the wrapper's
    // verbatim --version line (the stock server has no
    // version exit path). Only the cypher extension is
    // claimed -- cql is a different language (see stanza
    // header).
    let cypherls = config
        .server_by_id("cypher-language-server")
        .expect("cypher-language-server stanza present");
    assert!(cypherls.diagnostics_owner);
    assert_eq!(cypherls.extensions, ["cypher"]);
    assert_eq!(
        cypherls.expect_version,
        "cypher-language-server 2.0.0-next.40"
    );
    // Rank 7 (next20-20261201): ruby-lsp owns .rb
    // diagnostics (Prism syntax class, measured at the gate
    // through the pull channel -- this server's diagnostics
    // are pull-only). The pin is the installed binstub's
    // verbatim `ruby-lsp --version` output, the version
    // number only. A clean opened file answers the pull with
    // an explicit empty full report, so the stanza carries
    // no no_publish_means_empty_ms opt-in (see stanza
    // header).
    let rubyls = config
        .server_by_id("ruby-lsp")
        .expect("ruby-lsp stanza present");
    assert!(rubyls.diagnostics_owner);
    assert_eq!(rubyls.extensions, ["rb"]);
    assert_eq!(rubyls.expect_version, "0.26.11");
    // Rank 14 (next20-20261201): julia-lsp owns .jl
    // diagnostics (syntax_errors class, source
    // JuliaSyntax.jl, measured at the gate). The pin is
    // the pinned runtime's verbatim `julia --version`
    // line, answered by the wrapper. The server publishes
    // empty diagnostics explicitly for clean files, so
    // the stanza carries NO no_publish_means_empty_ms
    // opt-in (see stanza header).
    let julials = config
        .server_by_id("julia-lsp")
        .expect("julia-lsp stanza present");
    assert!(julials.diagnostics_owner);
    assert_eq!(julials.extensions, ["jl"]);
    assert_eq!(julials.expect_version, "julia version 1.13.4");
    // Rank 20 cure (theodolite-next20-20261201): dbt-ls is
    // the fleet's first project-scoped server claim. Its
    // only claimable keys (extension sql, language id sql)
    // are identical to postgres's, so the stanza scopes the
    // claim with root_markers = ["dbt_project.yml"] — the
    // ServerEntry field this cure added. Measured at the
    // gate (raw LSP + live bridge): inside a dbt project it
    // publishes the unknown-ref class connection-free;
    // outside a project it publishes nothing, and path
    // routing must not hand it the file (asserted below).
    // diagnostics_owner stays false: .sql gate diagnostics
    // remain postgres-language-server's parse class.
    let dbtls = config
        .server_by_id("dbt-ls")
        .expect("dbt-ls stanza present");
    assert!(!dbtls.diagnostics_owner);
    assert_eq!(dbtls.extensions, ["sql"]);
    assert_eq!(
        dbtls.language_ids.get("sql").map(String::as_str),
        Some("sql")
    );
    assert_eq!(dbtls.root_markers, ["dbt_project.yml"]);
    assert_eq!(dbtls.args, ["--schema-sources", "config,catalog"]);
    assert_eq!(dbtls.expect_version, "dbt-ls 0.4.4");
    // It is the only scoped stanza in the deployed shape:
    // every other server's claim is unscoped, exactly as
    // before the field existed.
    assert_eq!(
        config
            .servers
            .iter()
            .filter(|entry| !entry.root_markers.is_empty())
            .count(),
        1
    );
    // Positive controls, both directions, at routing level:
    // a .sql file under a directory carrying dbt_project.yml
    // routes to dbt-ls; the same file outside a project does
    // NOT route to dbt-ls — it falls back to the unscoped
    // sql claimants, whose postgres/sqls ambiguity still
    // refuses bare routing and names the explicit-name rule.
    let project = temp_dir("cfg-dbt-project");
    std::fs::write(project.join("dbt_project.yml"), "name: fixture\n").expect("write marker");
    let models = project.join("models");
    std::fs::create_dir_all(&models).expect("create models dir");
    let in_project = models.join("model.sql");
    std::fs::write(&in_project, "select 1\n").expect("write model");
    assert_eq!(
        config
            .server_for_path(&in_project)
            .expect("in-project sql routes")
            .id,
        "dbt-ls"
    );
    let outside = temp_dir("cfg-dbt-outside");
    let out_file = outside.join("model.sql");
    std::fs::write(&out_file, "select 1\n").expect("write outside model");
    match config.server_for_path(&out_file) {
        Err(error) => {
            assert!(
                format!("{error}").contains("name a server"),
                "outside-project sql keeps the ambiguity refusal: {error}"
            );
        }
        Ok(entry) => panic!(
            "outside-project sql must not route to a scoped or guessed server, got {}",
            entry.id
        ),
    }
    // Planted regression control: an unscoped single claimant
    // resolves through server_for_path exactly as it did
    // through server_for_extension before the cure.
    let jl_file = outside.join("x.jl");
    std::fs::write(&jl_file, "x = 1\n").expect("write jl file");
    assert_eq!(
        config.server_for_path(&jl_file).expect("jl routes").id,
        "julia-lsp"
    );
    // Wave-3 parity block (2026-12-01): the next-20 routes'
    // FULL stanza shape, asserted exactly — binary, args,
    // languages, language_ids, readiness — plus the env and
    // initialization_options that carry behaviour. The
    // pre-cure shape assertions covered only id, extensions,
    // expect_version and the owner bit per route, so a wrong
    // language-id value, a dropped TSDK, or a changed Atlas
    // argv would have escaped this test entirely (wave-3
    // finding: parity fixtures partial).
    let lang_ids = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let check_shape = |id: &str,
                       binary: &str,
                       args: &[&str],
                       languages: &[&str],
                       ids: &[(&str, &str)],
                       readiness: Readiness| {
        let entry = config
            .server_by_id(id)
            .unwrap_or_else(|| panic!("{id} stanza present"));
        assert_eq!(entry.binary.to_string_lossy(), binary, "{id} binary");
        assert_eq!(
            entry.args.iter().map(String::as_str).collect::<Vec<_>>(),
            args,
            "{id} args"
        );
        assert_eq!(
            entry
                .languages
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            languages,
            "{id} languages"
        );
        assert_eq!(entry.language_ids, lang_ids(ids), "{id} language_ids");
        assert_eq!(entry.readiness, readiness, "{id} readiness");
    };
    let home = "/home/phaedrus/.local/share/theodolite";
    check_shape(
        "sqls",
        &format!("{home}/sqls/sqls"),
        &[],
        &["sql"],
        &[("sql", "sql")],
        Readiness::Immediate,
    );
    check_shape(
        "prisma-language-server",
        &format!("{home}/bin/prisma-lsp"),
        &[],
        &["prisma"],
        &[("prisma", "prisma")],
        Readiness::Immediate,
    );
    check_shape(
        "graphql-lsp",
        &format!("{home}/graphql-lsp/node_modules/.bin/graphql-lsp"),
        &["server", "-m", "stream"],
        &["graphql"],
        &[("graphql", "graphql"), ("gql", "graphql")],
        Readiness::Immediate,
    );
    check_shape(
        "dockerfile-language-server",
        &format!("{home}/bin/dockerfile-lsp"),
        &[],
        &["dockerfile"],
        &[("dockerfile", "dockerfile")],
        Readiness::Immediate,
    );
    check_shape(
        "elixir-lsp",
        &format!("{home}/bin/elixir-lsp"),
        &[],
        &["elixir"],
        &[("ex", "elixir"), ("exs", "elixir")],
        Readiness::FirstResponse,
    );
    check_shape(
        "intelephense",
        &format!("{home}/bin/intelephense-lsp"),
        &[],
        &["php"],
        &[("php", "php")],
        Readiness::Immediate,
    );
    check_shape(
        "ruby-lsp",
        &format!("{home}/ruby-lsp/bin/ruby-lsp"),
        &[],
        &["ruby"],
        &[("rb", "ruby")],
        Readiness::Immediate,
    );
    check_shape(
        "sourcekit-lsp",
        &format!("{home}/bin/sourcekit-lsp"),
        &[],
        &["swift"],
        &[("swift", "swift")],
        Readiness::Immediate,
    );
    check_shape(
        "terraform-ls",
        &format!("{home}/terraform-ls/terraform-ls"),
        &["serve"],
        &["terraform", "hcl"],
        &[
            ("tf", "terraform"),
            ("tfvars", "terraform-vars"),
            ("hcl", "terraform"),
        ],
        Readiness::Immediate,
    );
    check_shape(
        "cypher-language-server",
        &format!("{home}/bin/cypher-lsp"),
        &[],
        &["cypher"],
        &[("cypher", "cypher")],
        Readiness::Immediate,
    );
    check_shape(
        "atlas-ls",
        &format!("{home}/atlas/atlas"),
        &["tool", "lsp", "--stdio"],
        &[
            "atlas-schema-postgresql",
            "atlas-schema-mysql",
            "atlas-schema-sqlite",
            "atlas-schema-clickhouse",
            "atlas-schema-mssql",
            "atlas-schema-redshift",
        ],
        &[
            ("pg.hcl", "atlas-schema-postgresql"),
            ("my.hcl", "atlas-schema-mysql"),
            ("lt.hcl", "atlas-schema-sqlite"),
            ("sqlite.hcl", "atlas-schema-sqlite"),
            ("ch.hcl", "atlas-schema-clickhouse"),
            ("clickhouse.hcl", "atlas-schema-clickhouse"),
            ("ms.hcl", "atlas-schema-mssql"),
            ("rs.hcl", "atlas-schema-redshift"),
            ("redshift.hcl", "atlas-schema-redshift"),
        ],
        Readiness::Immediate,
    );
    check_shape(
        "air",
        &format!("{home}/air/air"),
        &["language-server"],
        &["r"],
        &[("R", "r"), ("r", "r")],
        Readiness::Immediate,
    );
    check_shape(
        "julia-lsp",
        &format!("{home}/bin/julia-lsp"),
        &[],
        &["julia"],
        &[("jl", "julia")],
        Readiness::FirstResponse,
    );
    check_shape(
        "vue-language-server",
        &format!("{home}/bin/vue-lsp"),
        &[],
        &["vue"],
        &[("vue", "vue")],
        Readiness::Immediate,
    );
    check_shape(
        "mdx-language-server",
        &format!("{home}/bin/mdx-lsp"),
        &[],
        &["mdx"],
        &[("mdx", "mdx")],
        Readiness::Immediate,
    );
    check_shape(
        "tinymist",
        &format!("{home}/tinymist/tinymist"),
        &["lsp"],
        &["typst"],
        &[("typ", "typst")],
        Readiness::Immediate,
    );
    check_shape(
        "nginx-language-server",
        &format!("{home}/nginx-language-server/bin/nginx-language-server"),
        &[],
        &["nginx"],
        &[("conf", "nginx")],
        Readiness::Immediate,
    );
    check_shape(
        "regal",
        &format!("{home}/bin/regal-lsp"),
        &["language-server"],
        &["rego"],
        &[("rego", "rego")],
        Readiness::Immediate,
    );
    check_shape(
        "dbt-ls",
        &format!("{home}/bin/dbt-lsp"),
        &["--schema-sources", "config,catalog"],
        &["sql"],
        &[("sql", "sql")],
        Readiness::FirstResponse,
    );
    // Rank 11 (theodolite-next20-20261201, landed 2026-12-02
    // after the Owner's install ruling): qlue-ls claims .rq
    // ONLY — Turtle is measured unsupported in 3.13.1 (the
    // server parses every document as a SPARQL query), so
    // no ttl extension or language id is asserted here.
    check_shape(
        "qlue-ls",
        &format!("{home}/qlue-ls/bin/qlue-ls"),
        &["server"],
        &["sparql"],
        &[("rq", "sparql")],
        Readiness::Immediate,
    );
    // Env / init-options that carry behaviour: ruby's gem
    // isolation (the stanza measures only its own install),
    // sourcekit's toolchain PATH, and the MDX TSDK pointer.
    let rubyls = config
        .server_by_id("ruby-lsp")
        .expect("ruby-lsp stanza present");
    assert_eq!(
        rubyls.env.get("GEM_HOME").map(String::as_str),
        Some("/home/phaedrus/.local/share/theodolite/ruby-lsp")
    );
    assert_eq!(
        rubyls.env.get("GEM_PATH").map(String::as_str),
        Some("/home/phaedrus/.local/share/theodolite/ruby-lsp")
    );
    let sourcekitls = config
        .server_by_id("sourcekit-lsp")
        .expect("sourcekit-lsp stanza present");
    assert_eq!(
        sourcekitls.env.get("PATH").map(String::as_str),
        Some(
            "/home/phaedrus/.local/share/theodolite/swift/swift-6.4.3-RELEASE-ubuntu24.04/usr/bin:/usr/local/bin:/usr/bin:/bin"
        )
    );
    let mdxls = config
        .server_by_id("mdx-language-server")
        .expect("mdx-language-server stanza present");
    assert_eq!(
        mdxls
            .initialization_options
            .as_ref()
            .and_then(|opts| opts["typescript"]["tsdk"].as_str()),
        Some("/usr/lib/node_modules/typescript/lib")
    );
    // Wave-3 deadline floor (2026-12-01): the per-request
    // timeout governs `initialize` itself, and the Julia
    // stanza's slowest recorded initialize is 190 s — the
    // fixture's request deadline must clear it, with the
    // measurement named so the bound is evidence, not taste.
    assert!(
        config.request_timeout_ms > 190_000,
        "request_timeout_ms {} must clear Julia's recorded 190 s initialize",
        config.request_timeout_ms
    );
    // Wave-3 owner scoping (2026-12-01): the owner named for
    // a non-owner response is the owner OF THE EXTENSION
    // SERVED — for sql asked of sqls that is
    // postgres-language-server, never the config's first
    // owner overall (bacon-ls, the pre-cure answer); an
    // extension with no owner yields None, not a wrong name.
    assert_eq!(
        config
            .diagnostics_owner_for("sql", "sqls")
            .map(|entry| entry.id.as_str()),
        Some("postgres-language-server")
    );
    assert_eq!(
        config
            .diagnostics_owner_for("rs", "rust-analyzer")
            .map(|entry| entry.id.as_str()),
        Some("bacon-ls")
    );
    assert!(
        config
            .diagnostics_owner_for("conf", "nginx-language-server")
            .is_none()
    );
    assert!(config.diagnostics_owner_for("jl", "julia-lsp").is_none());
    // Wave-3 suffix routing (2026-12-01): a compound claimed
    // extension routes to its claimant; the unsuffixed name
    // still routes by its final extension.
    assert_eq!(
        config
            .server_for_path(Path::new("/w/schema.pg.hcl"))
            .expect("suffixed schema routes")
            .id,
        "atlas-ls"
    );
    assert_eq!(
        config
            .server_for_path(Path::new("/w/schema.hcl"))
            .expect("plain hcl routes")
            .id,
        "terraform-ls"
    );
    assert_eq!(
        config.server_extension_key(Path::new("/w/schema.pg.hcl")),
        "pg.hcl"
    );
    assert_eq!(
        config.server_extension_key(Path::new("/w/schema.hcl")),
        "hcl"
    );
}

#[test]
fn claimed_extension_prefers_the_longest_claimed_suffix() {
    // The derivation contract in isolation (wave-3 cure):
    // longest claimed dotted suffix wins; the final extension
    // is the fallback; a bare compound name is stem+extension,
    // not a compound claim.
    let claimed: std::collections::BTreeSet<&str> = ["pg.hcl", "hcl", "rs"].into_iter().collect();
    assert_eq!(
        claimed_extension(Path::new("/w/schema.pg.hcl"), &claimed),
        "pg.hcl"
    );
    assert_eq!(
        claimed_extension(Path::new("/w/schema.hcl"), &claimed),
        "hcl"
    );
    assert_eq!(claimed_extension(Path::new("/w/main.rs"), &claimed), "rs");
    assert_eq!(
        claimed_extension(Path::new("/w/pg.hcl"), &claimed),
        "hcl",
        "a file named exactly pg.hcl is stem pg + extension hcl"
    );
    let hcl_only: std::collections::BTreeSet<&str> = ["hcl"].into_iter().collect();
    assert_eq!(
        claimed_extension(Path::new("/w/schema.pg.hcl"), &hcl_only),
        "hcl"
    );
    let none: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    assert_eq!(claimed_extension(Path::new("/w/main.rs"), &none), "rs");
    assert_eq!(claimed_extension(Path::new("/w/README"), &none), "");
}

// --- Server root markers (next20-20261201 rank 20 cure) -----------

const SCOPED_SERVER: &str = r#"
[[server]]
id = "scoped-fake"
binary = "/bin/true"
version_probe = ["--version"]
expect_version = "true 1.0"
languages = ["rust"]
extensions = ["rs"]
root_markers = ["dbt_project.yml"]
readiness = "immediate"
"#;

#[test]
fn config_server_root_markers_default_empty_and_load_when_declared() {
    // Absent the key, the claim is unscoped: the entry parses
    // with an empty marker list and behaves as before the
    // field existed.
    let dir = temp_dir("cfg-scope-default");
    let config = Config::load(&write_config(&dir, VALID_SERVER)).expect("default loads");
    assert!(config.servers[0].root_markers.is_empty());
    // Declared, the markers land on the entry verbatim.
    let dir = temp_dir("cfg-scope-declared");
    let config = Config::load(&write_config(&dir, SCOPED_SERVER)).expect("scoped loads");
    assert_eq!(config.servers[0].root_markers, ["dbt_project.yml"]);
}

#[test]
fn config_server_root_marker_escapes_are_rejected() {
    // A marker is a name inside a directory on the walk:
    // absolute paths and `..` escapes are config refusals,
    // never silently-scoped claims (the checker rule, carried
    // to servers unchanged).
    for marker in ["/abs/dbt_project.yml", "../dbt_project.yml", ""] {
        let body = SCOPED_SERVER.replace("dbt_project.yml", marker);
        assert_config_invalid("cfg-scope-escape", &body);
    }
}

#[test]
fn server_for_path_scoped_claim_wins_only_inside_its_project() {
    // One unscoped claimant (VALID_SERVER) and one scoped
    // claimant (SCOPED_SERVER) over the same extension.
    let dir = temp_dir("cfg-scope-route");
    let body = format!("{VALID_SERVER}{SCOPED_SERVER}");
    let config = Config::load(&write_config(&dir, &body)).expect("pair loads");
    // Inside the project the scoped claim wins.
    let project = temp_dir("cfg-scope-proj");
    std::fs::write(project.join("dbt_project.yml"), "name: fixture\n").expect("write marker");
    let nested = project.join("models").join("deep");
    std::fs::create_dir_all(&nested).expect("create nested dirs");
    let inside = nested.join("x.rs");
    std::fs::write(&inside, "fn main() {}\n").expect("write inside file");
    assert_eq!(
        config.server_for_path(&inside).expect("inside routes").id,
        "scoped-fake"
    );
    // Outside it, the scoped claim does not exist and the
    // unscoped claimant resolves exactly as extension routing
    // always has.
    let outside = temp_dir("cfg-scope-out");
    let out_file = outside.join("x.rs");
    std::fs::write(&out_file, "fn main() {}\n").expect("write outside file");
    assert_eq!(
        config
            .server_for_path(&out_file)
            .expect("outside routes")
            .id,
        "fake"
    );
    // Extension-only routing itself is untouched by the cure:
    // it still sees both claimants and refuses to guess.
    match config.server_for_extension("rs") {
        Err(error) => assert!(
            format!("{error}").contains("name a server"),
            "extension ambiguity refusal unchanged: {error}"
        ),
        Ok(entry) => panic!("extension routing must stay ambiguous, got {}", entry.id),
    }
}

// --- Checker parser goldens (design §9.1.2/9.1.4, §9.2.4, §9.2.6) ---

const BAD_FRAG: &[u8] = include_bytes!("fixtures/checker/vulkan-bad.frag");
const WARN_FRAG: &[u8] = include_bytes!("fixtures/checker/warn_ext.frag");
const UNICODE_FRAG: &[u8] = include_bytes!("fixtures/checker/unicode-bad.frag");
const NOMAIN_FRAG: &[u8] = include_bytes!("fixtures/checker/no-main.frag");

/// The stdin-mode info log for the defective seed, captured on
/// primo (checker design Appendix A.1, the `--error-column` run):
/// framing line, two positioned errors, the aggregate line.
fn bad_stderr() -> String {
    concat!(
        "stdin\n",
        "ERROR: stdin:7:28: 'missing_alpha' : undeclared identifier",
        " ",
        "\n",
        "ERROR: stdin:7:41: '' : compilation terminated",
        " ",
        "\n",
        "ERROR: 2 compilation errors.  No code generated.\n",
    )
    .to_string()
}

fn parse(
    target_bytes: &[u8],
    exit_code: i32,
    stderr: &str,
) -> Result<Vec<Diagnostic>, BridgeError> {
    parse_run(&ParseInput {
        checker_id: "test-checker",
        target_uri: "file:///ws/target.frag",
        target_bytes,
        sources: &[],
        exit_code,
        stderr,
        max_diagnostics: 512,
    })
}

#[test]
fn parser_golden_defective_seed_yields_exactly_two_diagnostics() {
    let diagnostics = parse(BAD_FRAG, 2, &bad_stderr()).expect("golden parse");
    assert_eq!(diagnostics.len(), 2);
    let first = &diagnostics[0];
    assert_eq!(first.uri, "file:///ws/target.frag");
    assert_eq!(first.range.start.line, 6);
    assert_eq!(first.range.start.character, 27);
    assert_eq!(first.range.end.line, 6);
    assert_eq!(first.range.end.character, 40);
    assert_eq!(first.severity, 1);
    assert_eq!(first.source, "glslangValidator");
    assert_eq!(first.channel, DiagnosticChannel::Checker);
    assert_eq!(
        first.message,
        concat!("'missing_alpha' : undeclared identifier", " ")
    );
    let second = &diagnostics[1];
    assert_eq!(second.range.start.line, 6);
    assert_eq!(second.range.start.character, 40);
    assert_eq!(second.range.end.character, 40);
    assert_eq!(second.severity, 1);
}

#[test]
fn parser_warning_seed_maps_both_warnings_at_severity_2() {
    let stderr = concat!(
        "stdin\n",
        "WARNING: stdin:3:8: extension GL_ARB_separate_shader_objects is being used for location\n",
        "WARNING: stdin:3:31: extension GL_ARB_separate_shader_objects is being used for location qualifier on output\n",
    );
    let diagnostics = parse(WARN_FRAG, 0, stderr).expect("warning parse");
    assert_eq!(diagnostics.len(), 2);
    assert!(diagnostics.iter().all(|d| d.severity == 2));
    assert_eq!(diagnostics[0].range.start.line, 2);
    assert_eq!(diagnostics[0].range.start.character, 7);
    assert_eq!(diagnostics[1].range.start.character, 30);
}

#[test]
fn parser_link_failure_is_one_file_level_diagnostic() {
    let stderr = "stdin\nERROR: Linking fragment stage: Missing entry point: Each stage requires one entry point\n";
    let diagnostics = parse(NOMAIN_FRAG, 3, stderr).expect("link parse");
    assert_eq!(diagnostics.len(), 1);
    let only = &diagnostics[0];
    assert_eq!(only.range.start.line, 0);
    assert_eq!(only.range.start.character, 0);
    assert_eq!(only.range.end.character, 0);
    assert_eq!(only.severity, 1);
    assert_eq!(
        only.message,
        "Linking fragment stage: Missing entry point: Each stage requires one entry point"
    );
}

#[test]
fn parser_unicode_columns_convert_bytes_to_utf16() {
    // Captured primo run (Appendix A.5): byte column 35 is the
    // token start; the line's é (2 bytes) and 😀 (4 bytes, 2
    // UTF-16 units) put the UTF-16 column at 31.
    let stderr = concat!(
        "stdin\n",
        "ERROR: stdin:4:35: 'missing_value' : undeclared identifier",
        " ",
        "\n",
        "ERROR: stdin:4:48: '' : compilation terminated",
        " ",
        "\n",
        "ERROR: 2 compilation errors.  No code generated.\n",
    );
    let diagnostics = parse(UNICODE_FRAG, 2, stderr).expect("unicode parse");
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].range.start.line, 3);
    assert_eq!(diagnostics[0].range.start.character, 31);
    assert_eq!(diagnostics[0].range.end.character, 44);
    assert_eq!(diagnostics[1].range.start.character, 44);
    assert_eq!(diagnostics[1].range.end.character, 44);
}

#[test]
fn parser_mid_codepoint_column_is_invalid() {
    // Byte column 11 lands inside the 😀 (bytes 10..13 of line 4).
    let stderr = "stdin\nERROR: stdin:4:11: 'x' : undeclared identifier \n";
    match parse(UNICODE_FRAG, 2, stderr) {
        Err(BridgeError::CheckerOutputInvalid { .. }) => {}
        other => panic!("expected CheckerOutputInvalid, got {other:?}"),
    }
}

#[test]
fn parser_malformed_output_family_is_invalid() {
    // A positioned line without a column.
    let no_column = concat!(
        "stdin\n",
        "ERROR: stdin:7: 'missing_alpha' : undeclared identifier",
        " ",
        "\n",
        "ERROR: 2 compilation errors.  No code generated.\n",
    );
    assert!(matches!(
        parse(BAD_FRAG, 2, no_column),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    // An unknown severity token.
    let unknown_severity = "stdin\nNOTICE: stdin:1:1: 'x' : hi\n";
    assert!(matches!(
        parse(BAD_FRAG, 0, unknown_severity),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    // An aggregate count that disagrees with the positioned errors.
    let mismatch = bad_stderr().replace("2 compilation errors", "3 compilation errors");
    assert!(matches!(
        parse(BAD_FRAG, 2, &mismatch),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    // Exit 0 together with an ERROR line.
    assert!(matches!(
        parse(BAD_FRAG, 0, &bad_stderr()),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    // A line of no known class at all.
    let junk = "stdin\nsomething else entirely\n";
    assert!(matches!(
        parse(BAD_FRAG, 0, junk),
        Err(BridgeError::CheckerOutputInvalid { .. })
    ));
    // Exit 2 with no mappable diagnostic is a failure, not a set.
    assert!(matches!(
        parse(BAD_FRAG, 2, "stdin\n"),
        Err(BridgeError::CheckerFailed { .. })
    ));
}

#[test]
fn stage_derivation_compound_suffix_map_and_refusal() {
    let body = format!("{GLSLD_SERVER}{VALID_CHECKER}");
    let config = load_config("cfg-stage", &body).expect("config loads");
    let entry = config.checker_by_id("glslang-vulkan-crosscheck").unwrap();
    assert_eq!(
        derive_stage(entry, Path::new("/ws/x.frag")).unwrap(),
        "frag"
    );
    assert_eq!(
        derive_stage(entry, Path::new("/ws/x.comp")).unwrap(),
        "comp"
    );
    assert_eq!(
        derive_stage(entry, Path::new("/ws/x.frag.glsl")).unwrap(),
        "frag"
    );
    assert!(matches!(
        derive_stage(entry, Path::new("/ws/x.glsl")),
        Err(BridgeError::CheckerStageUnknown { .. })
    ));
}

#[test]
fn output_named_sources_finds_absolute_positioned_tokens() {
    // The failed-include shape measured on primo: no depfile is
    // written, and the header is named only in the log itself.
    let stderr = concat!(
        "stdin\n",
        "ERROR: /ws/inc/common.glsl:1:35: 'nope_undeclared' : undeclared identifier",
        " ",
        "\n",
        "ERROR: stdin:4:6: '' : compilation terminated",
        " ",
        "\n",
    );
    assert_eq!(
        output_named_sources(stderr),
        vec![PathBuf::from("/ws/inc/common.glsl")]
    );
    assert!(output_named_sources("stdin\n").is_empty());
}

#[test]
fn depfile_parsing_drops_stdin_and_keeps_absolute_paths() {
    let deps = parse_depfile("/tmp/out.spv: stdin /ws/inc/common.glsl /ws/inc/other.glsl\n");
    assert_eq!(
        deps,
        vec![
            PathBuf::from("/ws/inc/common.glsl"),
            PathBuf::from("/ws/inc/other.glsl")
        ]
    );
}
