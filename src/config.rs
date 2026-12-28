//! Bridge configuration: data, not code (SPEC §5).
//!
//! Servers are declared in one TOML file. The bridge refuses to start
//! on an invalid file with a typed `ConfigInvalid` error. Adding a
//! server is adding an entry; the binary contains no per-server code
//! beyond the named readiness predicates.
//!
//! Judgment call (BUILD-REPORT): the SPEC's illustrative shape lists
//! parallel `languages`/`extensions` arrays, which cannot say which
//! language id belongs to which extension. This implementation keeps
//! those fields and adds one explicit map, `language_ids`
//! (extension -> language id), which is the routing authority. When a
//! server entry omits `language_ids`, the bridge derives it only when
//! the two arrays have equal length (positional pairing); otherwise
//! the config is invalid. Nothing is ever hardcoded in the binary.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::errors::{BridgeError, BridgeResult};

/// Default per-request timeout when the config omits it (SPEC §3.7).
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 60_000;
/// Default readiness timeout when the config omits it (SPEC §3.3).
pub const DEFAULT_READY_TIMEOUT_MS: u64 = 30_000;
/// Default shutdown grace when the config omits it (SPEC §3.6).
pub const DEFAULT_SHUTDOWN_GRACE_MS: u64 = 2_000;

/// Lower bound for a server's `no_publish_means_empty_ms` opt-in:
/// below one settle poll (250 ms) the window cannot be told apart
/// from "no publish yet", so the config refuses it instead of
/// letting it silently mean something else.
pub const NO_PUBLISH_MEANS_EMPTY_MS_MIN: u64 = 250;
/// Upper bound for the same opt-in: the window is a bounded wait
/// inside the ready deadline, not a second deadline. Two minutes
/// is far past the measured publish latency of every server whose
/// contract is "publishes promptly or never".
pub const NO_PUBLISH_MEANS_EMPTY_MS_MAX: u64 = 120_000;

/// Readiness predicate named by a server entry (SPEC §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// Ready as soon as the initialize handshake completes.
    Immediate,
    /// Ready when no `$/progress` work is in flight and a probe
    /// request succeeds (rust-analyzer's shape).
    Quiescent,
    /// Ready when the initialize handshake has completed and one
    /// real request against a probe file from the workspace —
    /// `textDocument/documentSymbol`, or `textDocument/hover`
    /// where symbols are not advertised — succeeds. For servers
    /// that compute immediately but never go quiescent, because
    /// their startup indexing churn outlives every readiness
    /// window (serve-d's shape).
    FirstResponse,
}

impl Readiness {
    fn parse(raw: &str) -> BridgeResult<Readiness> {
        match raw {
            "immediate" => Ok(Readiness::Immediate),
            "quiescent" => Ok(Readiness::Quiescent),
            "first-response" => Ok(Readiness::FirstResponse),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!("unknown readiness predicate {other:?}"),
            }),
        }
    }
}

/// One declared language server, fully resolved and validated.
#[derive(Debug, Clone)]
pub struct ServerEntry {
    /// Routing key used by tools (SPEC §5).
    pub id: String,
    /// Absolute path to the server binary; never PATH-resolved.
    pub binary: PathBuf,
    /// Extra argv for the server process (config data, may be empty).
    pub args: Vec<String>,
    /// argv appended to the binary to probe its version.
    pub version_probe: Vec<String>,
    /// Exact version string the probe must return (after trimming).
    pub expect_version: String,
    /// Languages this entry serves (declarative; SPEC §5 shape).
    pub languages: Vec<String>,
    /// File extensions this entry serves (no leading dot).
    pub extensions: Vec<String>,
    /// Extension -> language id, the didOpen authority (SPEC §3.5).
    pub language_ids: BTreeMap<String, String>,
    /// Relative names marking a project root for this entry's
    /// claim (next20-20261201 rank 20 cure). When non-empty, the
    /// entry claims a file only when one of these markers exists
    /// in the file's directory or an ancestor of it, within the
    /// bounded walk `Config::server_for_path` performs; marker
    /// contents are never read — presence only (the checker
    /// design §2.3 discipline, carried to servers). Empty (the
    /// default, and every pre-cure stanza) is the unscoped claim:
    /// those entries behave exactly as before this field existed.
    pub root_markers: Vec<String>,
    /// Named readiness predicate.
    pub readiness: Readiness,
    /// Explicit environment allowlist additions for the child.
    pub env: BTreeMap<String, String>,
    /// `initializationOptions` passed verbatim in `initialize`.
    pub initialization_options: Option<serde_json::Value>,
    /// Settings answered to `workspace/configuration` requests.
    pub settings: Option<serde_json::Value>,
    /// Whether this entry owns workspace diagnostics for parity
    /// purposes (bacon-ls in the v1 set).
    pub diagnostics_owner: bool,
    /// Opt-in legacy initialize shape: when true, the session's
    /// `initialize` params also carry `rootPath` beside `rootUri`
    /// and `workspaceFolders`, for servers that read their project
    /// root only from that deprecated field (gdshader-lsp; the
    /// rootPath lane's field, mirrored here so the two branches'
    /// config shapes compose). Default off.
    pub send_root_path: bool,
    /// Opt-in silence semantics for this server's diagnostics
    /// channel: the server publishes `publishDiagnostics` only
    /// for non-empty sets, so once this many milliseconds have
    /// passed since the last content sync with no diagnostics
    /// evidence, an absent publish IS the empty set (the nil
    /// shape, measured 2026-11-15/16: a clean file gets no
    /// notification at all, ever). `None` (the default) keeps the
    /// evidence-only settle predicate: silence is a typed
    /// `ServerNotReady` at the ready deadline, never a zero.
    pub no_publish_means_empty_ms: Option<u64>,
}

/// Mutation posture (SPEC §6): a configuration state, never a
/// runtime prompt. `Off` registers no mutation tools at all;
/// `Gated` registers them for allowlisted client identities only,
/// behind the decide()-class gate (`crate::gate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationPosture {
    /// No mutation tools, for any client.
    Off,
    /// Mutation tools for allowlisted identities, gate-decided
    /// again at every apply.
    Gated,
}

impl MutationPosture {
    /// The config-file / transcript string for this posture.
    pub fn as_str(&self) -> &'static str {
        match self {
            MutationPosture::Off => "off",
            MutationPosture::Gated => "gated",
        }
    }
}

/// Checker debounce bound (checker design §2.2): the coalescing
/// window for repeated changed-hash requests for one document.
pub const CHECKER_DEBOUNCE_MS_MAX: u64 = 5_000;
/// Checker per-run deadline bounds (design §2.2).
pub const CHECKER_TIMEOUT_MS_MIN: u64 = 100;
/// Checker per-run deadline bounds (design §2.2).
pub const CHECKER_TIMEOUT_MS_MAX: u64 = 120_000;
/// Checker input refusal bounds (design §2.2).
pub const CHECKER_MAX_INPUT_BYTES_MIN: u64 = 65_536;
/// Checker input refusal bounds (design §2.2).
pub const CHECKER_MAX_INPUT_BYTES_MAX: u64 = 16_777_216;
/// Checker combined capture bounds (design §2.2).
pub const CHECKER_MAX_OUTPUT_BYTES_MIN: u64 = 65_536;
/// Checker combined capture bounds (design §2.2).
pub const CHECKER_MAX_OUTPUT_BYTES_MAX: u64 = 4_194_304;
/// Checker diagnostic-count bound ceiling (design §2.2).
pub const CHECKER_MAX_DIAGNOSTICS_MAX: usize = 512;

/// Ancestor bound for the server marker walk
/// (`Config::server_for_path`): at most this many directories —
/// the file's own directory first — are examined for a root
/// marker, so the walk always terminates quickly and never
/// scans a whole filesystem.
pub const SERVER_ROOT_MARKER_MAX_ANCESTORS: usize = 32;

/// Defaults for a checker entry's bounded fields, matching the
/// design §2.1 example stanza. The bounds are refusal limits, not
/// tuning knobs; an entry may narrow them within their ranges.
pub const DEFAULT_CHECKER_DEBOUNCE_MS: u64 = 250;
/// See `DEFAULT_CHECKER_DEBOUNCE_MS`.
pub const DEFAULT_CHECKER_TIMEOUT_MS: u64 = 15_000;
/// See `DEFAULT_CHECKER_DEBOUNCE_MS`.
pub const DEFAULT_CHECKER_MAX_INPUT_BYTES: u64 = 4_194_304;
/// See `DEFAULT_CHECKER_DEBOUNCE_MS`.
pub const DEFAULT_CHECKER_MAX_OUTPUT_BYTES: u64 = 1_048_576;
/// See `DEFAULT_CHECKER_DEBOUNCE_MS`.
pub const DEFAULT_CHECKER_MAX_DIAGNOSTICS: usize = 512;

/// A checker parser profile implemented in the bridge (design
/// §2.2). A closed, versioned set: config names a profile, it never
/// supplies a parser or a regex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckerParser {
    /// The `glslang-validator-1` profile (design §5): glslang's
    /// stdin info-log grammar, depfile handling, byte→UTF-16
    /// column conversion.
    GlslangValidator1,
    /// The `gcc-1` linter profile (bridge-expansion design):
    /// line-oriented `path:line[:col][: severity]: message`
    /// output (the flake8 / mypy shape), parsed natively by
    /// `crate::linter`. Linter-arm stanzas only.
    Gcc1,
    /// The `lint-json-1` linter profile (bridge-expansion
    /// design): a JSON array of flat diagnostic objects whose
    /// field names the stanza names in its `json_*` fields,
    /// parsed natively by `crate::linter`. Config names fields,
    /// never a parser or a regex. Linter-arm stanzas only.
    LintJson1,
}

impl CheckerParser {
    fn parse(raw: &str) -> BridgeResult<CheckerParser> {
        match raw {
            "glslang-validator-1" => Ok(CheckerParser::GlslangValidator1),
            "gcc-1" => Ok(CheckerParser::Gcc1),
            "lint-json-1" => Ok(CheckerParser::LintJson1),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!("unknown checker parser {other:?}"),
            }),
        }
    }

    /// The config-file string for this profile.
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckerParser::GlslangValidator1 => "glslang-validator-1",
            CheckerParser::Gcc1 => "gcc-1",
            CheckerParser::LintJson1 => "lint-json-1",
        }
    }
}

/// Which one-shot diagnostics stanza kind an entry came from:
/// a `[[checker]]` (glslang-profile route) or a `[[linter]]`
/// (native linter profiles). Both land in `Config::checkers`
/// and are served by the checker machinery; the kind word is
/// what `session_status` and refusal messages report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckerKind {
    /// A `[[checker]]` stanza.
    Checker,
    /// A `[[linter]]` stanza.
    Linter,
}

impl CheckerKind {
    /// The status-envelope / message word for this kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckerKind::Checker => "checker",
            CheckerKind::Linter => "linter",
        }
    }
}

/// Which captured stream a linter profile parses (diver's own
/// linter definitions carry the same stream distinction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintStream {
    /// Parse stdout only.
    Stdout,
    /// Parse stderr only.
    Stderr,
    /// Parse stdout lines followed by stderr lines (`gcc-1`
    /// only; a JSON document cannot be split across streams).
    Both,
}

impl LintStream {
    fn parse(raw: &str) -> BridgeResult<LintStream> {
        match raw {
            "stdout" => Ok(LintStream::Stdout),
            "stderr" => Ok(LintStream::Stderr),
            "both" => Ok(LintStream::Both),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "unknown linter stream {other:?} (expected \"stdout\", \"stderr\" or \"both\")"
                ),
            }),
        }
    }

    /// The config-file string for this stream.
    pub fn as_str(&self) -> &'static str {
        match self {
            LintStream::Stdout => "stdout",
            LintStream::Stderr => "stderr",
            LintStream::Both => "both",
        }
    }
}

/// The field-name mapping a `lint-json-1` stanza declares: which
/// JSON object keys carry the line, column, severity, message
/// and code of one diagnostic. Data only — the parser is the
/// profile's, in `crate::linter`.
#[derive(Debug, Clone)]
pub struct LintJsonKeys {
    /// Key whose value is the diagnostics array, when the tool
    /// wraps it in an object (e.g. bandit's `results`); `None`
    /// when the document is the array itself.
    pub root: Option<String>,
    /// Key of the 1-based line number (required).
    pub line: String,
    /// Key of the 1-based column number; absent → column 1.
    pub column: Option<String>,
    /// The base of the column key's values: 1 (the default —
    /// pylint, vint, cfn-lint) or 0 (bandit's `col_offset`).
    /// Config data, because the tools genuinely differ.
    pub column_base: u64,
    /// Key of the severity value; absent → every diagnostic is
    /// a warning (severity 2).
    pub severity: Option<String>,
    /// Severity value → LSP severity (1..=4) mapping for string
    /// severities. A numeric severity is used as-is (1..=4).
    /// An unmapped string severity is an output-invalid run,
    /// never a guess.
    pub severity_map: BTreeMap<String, u64>,
    /// Key of the message text (required).
    pub message: String,
    /// Key of the item's file path, when the stanza names one:
    /// every item's value must then name the target document
    /// (the strict target-only contract), exactly as in gcc-1.
    pub path: Option<String>,
    /// Key of the diagnostic code; absent → empty code.
    pub code: Option<String>,
}

/// A checker's diagnostics authority (design §4.1). There is no
/// default: an entry that omits it does not parse, because the
/// ownership posture must never be ambiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckerAuthority {
    /// The gate diagnostics source for its extensions; refused
    /// when an owner server or another owner checker claims one.
    Owner,
    /// May overlap an LSP owner; runs only when explicitly named,
    /// never merged with the owner's set.
    CrossCheck,
}

impl CheckerAuthority {
    fn parse(raw: &str) -> BridgeResult<CheckerAuthority> {
        match raw {
            "owner" => Ok(CheckerAuthority::Owner),
            "cross-check" => Ok(CheckerAuthority::CrossCheck),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "unknown checker authority {other:?} (expected \"owner\" or \"cross-check\")"
                ),
            }),
        }
    }

    /// The config-file / result-envelope string for this authority.
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckerAuthority::Owner => "owner",
            CheckerAuthority::CrossCheck => "cross-check",
        }
    }
}

/// When a checker runs (design §3.1). v1 admits exactly one value:
/// the bridge learns about a document when a tool call syncs it,
/// so "on open" and "on change" are the same observable event and
/// there is no distinct on-save trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckerTrigger {
    /// Run when a `diagnostics` call presents a new content hash.
    OnSync,
}

impl CheckerTrigger {
    fn parse(raw: &str) -> BridgeResult<CheckerTrigger> {
        match raw {
            "on-sync" => Ok(CheckerTrigger::OnSync),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!("unknown checker trigger {other:?}; v1 admits exactly \"on-sync\""),
            }),
        }
    }

    /// The config-file string for this trigger.
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckerTrigger::OnSync => "on-sync",
        }
    }
}

/// One declared checker, fully resolved and validated (design §2).
/// A checker is not an LSP server: no initialize, capabilities,
/// readiness predicate, or document sync — the bridge runs the
/// tool synchronously against the exact bytes it just hashed.
#[derive(Debug, Clone)]
pub struct CheckerEntry {
    /// Routing key; shares one namespace with server ids, and is
    /// the explicit `server` argument value that selects this
    /// checker in the `diagnostics` tool.
    pub id: String,
    /// Whether this entry came from a `[[checker]]` or a
    /// `[[linter]]` stanza.
    pub kind: CheckerKind,
    /// Exit codes the run may end with and still be parsed
    /// (diver's linter definitions pin the same sets). Empty
    /// (every `[[checker]]` stanza) defers to the parser
    /// profile, as before this field existed.
    pub exit_codes: Vec<i32>,
    /// Which captured stream a linter profile parses; unused by
    /// the glslang profile.
    pub stream: LintStream,
    /// Field-name mapping for the `lint-json-1` profile;
    /// `Some` exactly when `parser` is `LintJson1`.
    pub json_keys: Option<LintJsonKeys>,
    /// The parser profile implemented in the bridge.
    pub parser: CheckerParser,
    /// Absolute path to the checker binary; never PATH-resolved.
    /// Must be the file `command[0]` names.
    pub binary: PathBuf,
    /// argv appended to the binary to probe its version.
    pub version_probe: Vec<String>,
    /// Exact version string the probe must return (after trimming).
    pub expect_version: String,
    /// Languages this entry serves (declarative, as for servers).
    pub languages: Vec<String>,
    /// File extensions this entry claims (no leading dot).
    pub extensions: Vec<String>,
    /// Extension -> language id, resolved as for servers.
    pub language_ids: BTreeMap<String, String>,
    /// Extension -> shader stage (parser-profile data; the glslang
    /// profile requires it for every claimed extension except bare
    /// `glsl`, whose stage comes from a compound suffix).
    pub stage_by_extension: BTreeMap<String, String>,
    /// Diagnostics authority: owner or cross-check.
    pub authority: CheckerAuthority,
    /// Run trigger; v1 admits `on-sync` only.
    pub trigger: CheckerTrigger,
    /// Coalescing window for changed-hash requests, milliseconds.
    pub debounce_ms: u64,
    /// Hard per-run deadline, milliseconds; expiry kills the child
    /// by PID and discards its output.
    pub timeout_ms: u64,
    /// Input refusal bound, checked before spawn.
    pub max_input_bytes: u64,
    /// Combined stdout+stderr capture bound.
    pub max_output_bytes: u64,
    /// Diagnostic-count bound; crossing it is a typed failure,
    /// never a truncated set.
    pub max_diagnostics: usize,
    /// Relative names marking a project root (design §2.3). Marker
    /// contents are never read in v1.
    pub root_markers: Vec<String>,
    /// The argv vector, executed directly — never through a shell.
    /// Placeholders are substituted as whole argv elements.
    pub command: Vec<String>,
    /// Explicit environment allowlist additions for the child.
    pub env: BTreeMap<String, String>,
}

/// The whole validated bridge configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Declared servers, in file order (routing scans all entries).
    pub servers: Vec<ServerEntry>,
    /// Declared checkers, in file order. Checkers never participate
    /// in extension-only routing; they answer only when named.
    /// `[[linter]]` stanzas land here too (kind `Linter`).
    pub checkers: Vec<CheckerEntry>,
    /// Declared formatters, in file order (bridge-expansion arm).
    pub formatters: Vec<FormatterEntry>,
    /// Declared DAP adapters, in file order (bridge-expansion arm).
    pub daps: Vec<DapEntry>,
    /// Declared SCIP indexers, in file order (bridge-expansion arm).
    pub scips: Vec<ScipEntry>,
    /// Per-request timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Readiness timeout in milliseconds.
    pub ready_timeout_ms: u64,
    /// Shutdown grace in milliseconds.
    pub shutdown_grace_ms: u64,
    /// SHA-256 of the config file bytes, for session transcripts.
    pub config_hash: String,
    /// Mutation posture, validated as one unambiguous state: an
    /// allowlist without the gated posture, or the gated posture
    /// without a non-empty allowlist, refuses to start (P5 item 2).
    pub mutation: MutationPosture,
    /// Client identities (`clientInfo.name` values) allowed the
    /// mutation class under the gated posture. Empty when off.
    pub mutation_allowlist: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    request_timeout_ms: Option<u64>,
    ready_timeout_ms: Option<u64>,
    shutdown_grace_ms: Option<u64>,
    mutation: Option<String>,
    mutation_allowlist: Option<Vec<String>>,
    server: Vec<RawServer>,
    #[serde(default)]
    checker: Vec<RawChecker>,
    #[serde(default)]
    linter: Vec<RawLinter>,
    #[serde(default)]
    formatter: Vec<RawFormatter>,
    #[serde(default)]
    dap: Vec<RawDap>,
    #[serde(default)]
    scip: Vec<RawScip>,
}

/// One `[[linter]]` stanza as written. A linter is a checker-
/// machinery entry with a native parser profile: authority is
/// always cross-check (advisory beside the LSP owner) and the
/// trigger always on-sync, so neither is a stanza field.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLinter {
    id: String,
    parser: String,
    binary: String,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    #[serde(default)]
    language_ids: BTreeMap<String, String>,
    #[serde(default = "default_linter_stream")]
    stream: String,
    #[serde(default = "default_linter_exit_codes")]
    exit_codes: Vec<i32>,
    json_root: Option<String>,
    json_line: Option<String>,
    json_column: Option<String>,
    json_column_base: Option<u64>,
    json_severity: Option<String>,
    #[serde(default)]
    json_severity_map: BTreeMap<String, u64>,
    json_message: Option<String>,
    json_code: Option<String>,
    json_path: Option<String>,
    debounce_ms: Option<u64>,
    timeout_ms: Option<u64>,
    max_input_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_diagnostics: Option<usize>,
    #[serde(default)]
    root_markers: Vec<String>,
    command: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_linter_stream() -> String {
    "stdout".to_string()
}

fn default_linter_exit_codes() -> Vec<i32> {
    vec![0, 1]
}

/// One `[[formatter]]` stanza as written (bridge-expansion
/// design): a one-shot tool that takes a document's bytes and
/// returns the formatted document as data.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFormatter {
    id: String,
    binary: String,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    /// "stdin" (bytes on stdin, result on stdout) or "tempfile"
    /// (bridge-written temp copy, formatted by the tool).
    mode: String,
    /// Tempfile mode only: where the result is read — "stdout"
    /// or "file" (the temp copy, after the run).
    output: Option<String>,
    command: Vec<String>,
    #[serde(default = "default_formatter_exit_codes")]
    exit_codes: Vec<i32>,
    #[serde(default)]
    allow_empty: bool,
    timeout_ms: Option<u64>,
    max_input_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    #[serde(default)]
    root_markers: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_formatter_exit_codes() -> Vec<i32> {
    vec![0]
}

/// One `[[dap]]` stanza as written (bridge-expansion design):
/// a debug adapter the bridge drives through one bounded
/// scripted run (`dap_run`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDap {
    id: String,
    binary: String,
    #[serde(default)]
    args: Vec<String>,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    /// "stdio" (adapter speaks DAP on its stdio) or "tcp"
    /// (adapter listens; its `args` carry `{port}`).
    #[serde(default = "default_dap_transport")]
    transport: String,
    timeout_ms: Option<u64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_dap_transport() -> String {
    "stdio".to_string()
}

/// One `[[scip]]` stanza as written (bridge-expansion design):
/// an indexer command run at a project root, producing the
/// `index.scip` the bridge then answers queries from.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScip {
    id: String,
    binary: String,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    command: Vec<String>,
    #[serde(default = "default_scip_exit_codes")]
    exit_codes: Vec<i32>,
    /// Name of the index file the indexer writes at the
    /// project root.
    #[serde(default = "default_scip_index_file")]
    index_file: String,
    root_markers: Vec<String>,
    timeout_ms: Option<u64>,
    max_index_bytes: Option<u64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_scip_exit_codes() -> Vec<i32> {
    vec![0]
}

fn default_scip_index_file() -> String {
    "index.scip".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChecker {
    id: String,
    parser: String,
    binary: String,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    #[serde(default)]
    language_ids: BTreeMap<String, String>,
    #[serde(default)]
    stage_by_extension: BTreeMap<String, String>,
    // No default on purpose (design §2.2): an omitted authority
    // fails the TOML parse, which `Config::load` surfaces as
    // ConfigInvalid — the ownership posture is never ambiguous.
    authority: String,
    trigger: String,
    debounce_ms: Option<u64>,
    timeout_ms: Option<u64>,
    max_input_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_diagnostics: Option<usize>,
    root_markers: Vec<String>,
    command: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServer {
    id: String,
    binary: String,
    #[serde(default)]
    args: Vec<String>,
    version_probe: Vec<String>,
    expect_version: String,
    #[serde(default)]
    languages: Vec<String>,
    extensions: Vec<String>,
    #[serde(default)]
    language_ids: BTreeMap<String, String>,
    #[serde(default)]
    root_markers: Vec<String>,
    readiness: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    initialization_options: Option<serde_json::Value>,
    settings: Option<serde_json::Value>,
    #[serde(default)]
    diagnostics_owner: bool,
    #[serde(default)]
    send_root_path: bool,
    no_publish_means_empty_ms: Option<u64>,
}

impl Config {
    /// Load and validate a config file. Every violation is a loud,
    /// typed `ConfigInvalid` error (SPEC §5, §9 gate 5).
    pub fn load(path: &Path) -> BridgeResult<Config> {
        let bytes =
            std::fs::read(path).map_err(|e| crate::errors::io_error("reading config file", e))?;
        let text = String::from_utf8(bytes.clone()).map_err(|_| BridgeError::ConfigInvalid {
            detail: "config file is not valid UTF-8".to_string(),
        })?;
        let hash = {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            hex_encode(&hasher.finalize())
        };
        let raw: RawConfig = toml::from_str(&text).map_err(|e| BridgeError::ConfigInvalid {
            detail: format!("TOML parse failure: {e}"),
        })?;
        Config::validate(raw, hash)
    }

    fn validate(raw: RawConfig, config_hash: String) -> BridgeResult<Config> {
        // The mutation posture is validated as ONE state, never as
        // two knobs that can half-agree (P5 item 2): unknown values,
        // gated-without-an-allowlist, and an-allowlist-while-off
        // are all startup refusals with typed reasons.
        let posture_raw = raw.mutation.as_deref().unwrap_or("off");
        let mutation = match posture_raw {
            "off" => MutationPosture::Off,
            "gated" => MutationPosture::Gated,
            other => {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "unknown mutation posture {other:?} (expected \"off\" or \"gated\")"
                    ),
                });
            }
        };
        let mutation_allowlist = match (mutation, &raw.mutation_allowlist) {
            (MutationPosture::Off, Some(_)) => {
                return Err(BridgeError::ConfigInvalid {
                    detail: "mutation_allowlist is present while mutation posture is \"off\"; \
                             an allowlist without the gated posture is an ambiguous posture"
                        .to_string(),
                });
            }
            (MutationPosture::Off, None) => Vec::new(),
            (MutationPosture::Gated, Some(list))
                if !list.is_empty() && list.iter().all(|name| !name.trim().is_empty()) =>
            {
                list.clone()
            }
            (MutationPosture::Gated, _) => {
                return Err(BridgeError::ConfigInvalid {
                    detail: "mutation posture \"gated\" requires a non-empty \
                             mutation_allowlist of client identity names"
                        .to_string(),
                });
            }
        };
        if raw.server.is_empty() {
            return Err(BridgeError::ConfigInvalid {
                detail: "config declares no servers".to_string(),
            });
        }
        let mut seen_ids: Vec<&str> = Vec::new();
        let mut servers = Vec::new();
        for entry in &raw.server {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!("duplicate server id {:?}", entry.id),
                });
            }
            seen_ids.push(entry.id.as_str());
            servers.push(validate_server(entry)?);
        }
        // Server and checker ids share one namespace (design §4.1):
        // a caller naming an id must never face an ambiguity about
        // which kind of route answers.
        let mut checkers = Vec::new();
        for entry in &raw.checker {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "duplicate id {:?} across the server/checker namespace",
                        entry.id
                    ),
                });
            }
            seen_ids.push(entry.id.as_str());
            checkers.push(validate_checker(entry)?);
        }
        // Linters share the checker vec and namespace (design:
        // they are the checker machinery with native profiles).
        for entry in &raw.linter {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "duplicate id {:?} across the shared stanza namespace",
                        entry.id
                    ),
                });
            }
            seen_ids.push(entry.id.as_str());
            checkers.push(validate_linter(entry)?);
        }
        validate_checker_ownership(&servers, &checkers)?;
        let mut formatters = Vec::new();
        for entry in &raw.formatter {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "duplicate id {:?} across the shared stanza namespace",
                        entry.id
                    ),
                });
            }
            seen_ids.push(entry.id.as_str());
            formatters.push(validate_formatter(entry)?);
        }
        let mut daps = Vec::new();
        for entry in &raw.dap {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "duplicate id {:?} across the shared stanza namespace",
                        entry.id
                    ),
                });
            }
            seen_ids.push(entry.id.as_str());
            daps.push(validate_dap(entry)?);
        }
        let mut scips = Vec::new();
        for entry in &raw.scip {
            if seen_ids.contains(&entry.id.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "duplicate id {:?} across the shared stanza namespace",
                        entry.id
                    ),
                });
            }
            seen_ids.push(entry.id.as_str());
            scips.push(validate_scip(entry)?);
        }
        let ready_timeout_ms = raw.ready_timeout_ms.unwrap_or(DEFAULT_READY_TIMEOUT_MS);
        for entry in &servers {
            if let Some(window) = entry.no_publish_means_empty_ms
                && window >= ready_timeout_ms
            {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "server {:?}: no_publish_means_empty_ms {window} must be below \
                         ready_timeout_ms {ready_timeout_ms}; the ready deadline would \
                         expire first and the opt-in could never fire",
                        entry.id
                    ),
                });
            }
        }
        Ok(Config {
            servers,
            checkers,
            formatters,
            daps,
            scips,
            request_timeout_ms: raw.request_timeout_ms.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS),
            ready_timeout_ms,
            shutdown_grace_ms: raw.shutdown_grace_ms.unwrap_or(DEFAULT_SHUTDOWN_GRACE_MS),
            config_hash,
            mutation,
            mutation_allowlist,
        })
    }

    /// Find a server entry by its routing id.
    pub fn server_by_id(&self, id: &str) -> Option<&ServerEntry> {
        self.servers.iter().find(|entry| entry.id == id)
    }

    /// Find a checker entry by its routing id. Checkers share the
    /// server id namespace and are reachable only by this explicit
    /// name — never through extension routing (design §4.1).
    pub fn checker_by_id(&self, id: &str) -> Option<&CheckerEntry> {
        self.checkers.iter().find(|entry| entry.id == id)
    }

    /// Find a formatter entry by its routing id.
    pub fn formatter_by_id(&self, id: &str) -> Option<&FormatterEntry> {
        self.formatters.iter().find(|entry| entry.id == id)
    }

    /// Find a DAP adapter entry by its routing id.
    pub fn dap_by_id(&self, id: &str) -> Option<&DapEntry> {
        self.daps.iter().find(|entry| entry.id == id)
    }

    /// Find a SCIP indexer entry by its routing id.
    pub fn scip_by_id(&self, id: &str) -> Option<&ScipEntry> {
        self.scips.iter().find(|entry| entry.id == id)
    }

    /// Resolve the formatter for a file extension, under the same
    /// rules as `server_for_extension`: absence and ambiguity are
    /// both errors — there is no default formatter.
    pub fn formatter_for_extension(&self, extension: &str) -> BridgeResult<&FormatterEntry> {
        let mut matches = self
            .formatters
            .iter()
            .filter(|entry| entry.extensions.iter().any(|ext| ext == extension));
        match (matches.next(), matches.next()) {
            (Some(entry), None) => Ok(entry),
            (None, _) => Err(BridgeError::InvalidArgument {
                detail: format!("no configured formatter serves extension {extension:?}"),
            }),
            (Some(_), Some(_)) => Err(BridgeError::InvalidArgument {
                detail: format!(
                    "extension {extension:?} is claimed by more than one formatter; name a \
                     formatter explicitly"
                ),
            }),
        }
    }

    /// Resolve the server for a file extension. Ambiguity and absence
    /// are both errors — there is no default server (SPEC §5).
    pub fn server_for_extension(&self, extension: &str) -> BridgeResult<&ServerEntry> {
        let mut matches = self
            .servers
            .iter()
            .filter(|entry| entry.extensions.iter().any(|ext| ext == extension));
        match (matches.next(), matches.next()) {
            (Some(entry), None) => Ok(entry),
            (None, _) => Err(BridgeError::InvalidArgument {
                detail: format!("no configured server serves extension {extension:?}"),
            }),
            (Some(_), Some(_)) => Err(BridgeError::InvalidArgument {
                detail: format!(
                    "extension {extension:?} is claimed by more than one server; name a server \
                     explicitly"
                ),
            }),
        }
    }

    /// Resolve the server for a file path: extension routing
    /// refined by project scope (next20-20261201 rank 20 cure).
    /// The extension key is the suffix-aware
    /// `server_extension_key`, so compound claimed extensions
    /// (`pg.hcl`) route as claimed.
    /// A server whose stanza declares `root_markers` claims the
    /// file only when a marker is present in the file's
    /// directory or an ancestor of it (bounded walk,
    /// `SERVER_ROOT_MARKER_MAX_ANCESTORS`); when exactly one
    /// scoped claimant's marker is present it wins over the
    /// unscoped claimants of the same extension — that is the
    /// dbt shape: a `.sql` file inside a dbt project is dbt-ls's,
    /// and the same file outside one is not. When no scoped
    /// claimant matches, only the unscoped claimants compete,
    /// under exactly `server_for_extension`'s rules (absence and
    /// ambiguity are the same errors), so a config in which no
    /// stanza declares markers resolves every path identically
    /// to before this method existed. More than one matching
    /// scoped claimant is the same ambiguity error — scope
    /// narrows a claim, it never silently picks between two
    /// scoped claims.
    pub fn server_for_path(&self, path: &Path) -> BridgeResult<&ServerEntry> {
        let extension = self.server_extension_key(path);
        let mut scoped = self.servers.iter().filter(|entry| {
            !entry.root_markers.is_empty()
                && entry.extensions.iter().any(|ext| ext == &extension)
                && root_marker_present(entry, path)
        });
        match (scoped.next(), scoped.next()) {
            (Some(entry), None) => Ok(entry),
            (Some(_), Some(_)) => Err(BridgeError::InvalidArgument {
                detail: format!(
                    "extension {extension:?} is claimed by more than one project-scoped \
                     server for {}; name a server explicitly",
                    path.display()
                ),
            }),
            (None, _) => {
                let mut unscoped = self.servers.iter().filter(|entry| {
                    entry.root_markers.is_empty()
                        && entry.extensions.iter().any(|ext| ext == &extension)
                });
                match (unscoped.next(), unscoped.next()) {
                    (Some(entry), None) => Ok(entry),
                    (None, _) => Err(BridgeError::InvalidArgument {
                        detail: format!("no configured server serves extension {extension:?}"),
                    }),
                    (Some(_), Some(_)) => Err(BridgeError::InvalidArgument {
                        detail: format!(
                            "extension {extension:?} is claimed by more than one server; \
                             name a server explicitly"
                        ),
                    }),
                }
            }
        }
    }

    /// The extension key routing uses for `path`: the longest
    /// dotted suffix of the file name that any configured server
    /// claims as an extension, falling back to the final
    /// extension when no claimed suffix matches (wave-3 cure,
    /// 2026-12-01). Final-extension derivation made a claimed
    /// compound extension unreachable — a file named
    /// `schema.pg.hcl` derived `hcl`, which the Atlas stanza
    /// deliberately does not claim (its bare-`hcl` key would
    /// launder silence: Atlas validates only under its dialect
    /// language ids), so Atlas could not open its own claimed
    /// files even by explicit server id. Suffix-aware derivation
    /// resolves `pg.hcl` for that name, `hcl` for a plain
    /// `schema.hcl`, and exactly the old key for every name whose
    /// claimed extensions are all single-component.
    pub fn server_extension_key(&self, path: &Path) -> String {
        let claimed: std::collections::BTreeSet<&str> = self
            .servers
            .iter()
            .flat_map(|entry| entry.extensions.iter().map(String::as_str))
            .collect();
        claimed_extension(path, &claimed)
    }

    /// The diagnostics owner for one extension, excluding the
    /// server being asked: the first configured server that both
    /// claims `extension` and is marked `diagnostics_owner`
    /// (wave-3 cure, 2026-12-01). Owner labels are scoped to the
    /// extension actually served — the previous selection took
    /// the first owner in the whole config, so a non-owner
    /// response for one language could name an unrelated
    /// language's owner (a sqls response labelled bacon-ls).
    /// `None` — rather than a wrong name — when no server owns
    /// the extension.
    pub fn diagnostics_owner_for(&self, extension: &str, exclude_id: &str) -> Option<&ServerEntry> {
        self.servers.iter().find(|entry| {
            entry.diagnostics_owner
                && entry.id != exclude_id
                && entry.extensions.iter().any(|ext| ext == extension)
        })
    }
}

/// The longest dotted suffix of `path`'s file name present in
/// `claimed`, longest first (`schema.pg.hcl` tries `pg.hcl`
/// before `hcl`); the final extension when no claimed suffix
/// matches, and an empty string when the name has no extension.
/// A bare claimed name (`pg.hcl` as a whole file name) is a
/// stem plus extension, not a compound extension, and derives
/// `hcl` — compound claims match compound file names.
pub fn claimed_extension(path: &Path, claimed: &std::collections::BTreeSet<&str>) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut suffix_start = 0;
    while let Some(dot) = name[suffix_start..].find('.') {
        let candidate = &name[suffix_start + dot + 1..];
        if claimed.contains(candidate) {
            return candidate.to_string();
        }
        suffix_start += dot + 1;
    }
    path.extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether any of `entry`'s root markers exists in the
/// directory containing `path` or an ancestor of it, walking
/// at most `SERVER_ROOT_MARKER_MAX_ANCESTORS` directories.
/// Presence only — marker contents are never read.
fn root_marker_present(entry: &ServerEntry, path: &Path) -> bool {
    let mut dir = path.parent();
    for _ in 0..SERVER_ROOT_MARKER_MAX_ANCESTORS {
        let Some(current) = dir else { return false };
        if entry
            .root_markers
            .iter()
            .any(|marker| current.join(marker).exists())
        {
            return true;
        }
        dir = current.parent();
    }
    false
}

/// Validate one entry's root markers (checker design §2.3,
/// carried to servers by the next20 rank 20 cure): each marker
/// is a non-empty relative name without `..`, so a marker can
/// only ever name something inside a directory on the walk —
/// never an absolute path or an escape above it. `owner` is
/// the stanza-kind word ("server" / "checker") in the error.
fn validate_root_markers(owner: &str, id: &str, markers: &[String]) -> BridgeResult<()> {
    for marker in markers {
        let marker_path = Path::new(marker);
        if marker.is_empty()
            || marker_path.is_absolute()
            || marker_path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "{owner} {id:?}: root marker {marker:?} must be a non-empty relative name \
                     without `..`"
                ),
            });
        }
    }
    Ok(())
}

fn validate_server(raw: &RawServer) -> BridgeResult<ServerEntry> {
    let binary = PathBuf::from(&raw.binary);
    if !binary.is_absolute() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("server {:?}: binary path must be absolute", raw.id),
        });
    }
    if raw.version_probe.is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("server {:?}: version_probe must not be empty", raw.id),
        });
    }
    if raw.expect_version.trim().is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("server {:?}: expect_version must not be empty", raw.id),
        });
    }
    if raw.extensions.is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("server {:?}: extensions must not be empty", raw.id),
        });
    }
    validate_root_markers("server", &raw.id, &raw.root_markers)?;
    if let Some(window) = raw.no_publish_means_empty_ms
        && !(NO_PUBLISH_MEANS_EMPTY_MS_MIN..=NO_PUBLISH_MEANS_EMPTY_MS_MAX).contains(&window)
    {
        return Err(BridgeError::ConfigInvalid {
            detail: format!(
                "server {:?}: no_publish_means_empty_ms {window} is outside the supported \
                 range {NO_PUBLISH_MEANS_EMPTY_MS_MIN}..={NO_PUBLISH_MEANS_EMPTY_MS_MAX}",
                raw.id
            ),
        });
    }
    let language_ids = resolve_language_ids(raw)?;
    Ok(ServerEntry {
        id: raw.id.clone(),
        binary,
        args: raw.args.clone(),
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        language_ids,
        root_markers: raw.root_markers.clone(),
        readiness: Readiness::parse(&raw.readiness)?,
        env: raw.env.clone(),
        initialization_options: raw.initialization_options.clone(),
        settings: raw.settings.clone(),
        diagnostics_owner: raw.diagnostics_owner,
        send_root_path: raw.send_root_path,
        no_publish_means_empty_ms: raw.no_publish_means_empty_ms,
    })
}

/// Placeholders admitted in a checker `command` (design §2.2).
/// Substitution is whole-element only: an element containing a
/// brace must be exactly one of these strings, so a filename with
/// spaces or shell metacharacters stays one inert argument.
pub const CHECKER_PLACEHOLDERS: [&str; 7] = [
    "{path}",
    "{relpath}",
    "{stage}",
    "{file_dir}",
    "{project_root}",
    "{output}",
    "{depfile}",
];

fn validate_checker(raw: &RawChecker) -> BridgeResult<CheckerEntry> {
    let invalid = |detail: String| BridgeError::ConfigInvalid { detail };
    let binary = PathBuf::from(&raw.binary);
    if !binary.is_absolute() {
        return Err(invalid(format!(
            "checker {:?}: binary path must be absolute",
            raw.id
        )));
    }
    if raw.version_probe.is_empty() {
        return Err(invalid(format!(
            "checker {:?}: version_probe must not be empty",
            raw.id
        )));
    }
    if raw.expect_version.trim().is_empty() {
        return Err(invalid(format!(
            "checker {:?}: expect_version must not be empty",
            raw.id
        )));
    }
    if raw.extensions.is_empty() {
        return Err(invalid(format!(
            "checker {:?}: extensions must not be empty",
            raw.id
        )));
    }
    let parser = CheckerParser::parse(&raw.parser)?;
    let authority = CheckerAuthority::parse(&raw.authority)?;
    let trigger = CheckerTrigger::parse(&raw.trigger)?;
    let debounce_ms = raw.debounce_ms.unwrap_or(DEFAULT_CHECKER_DEBOUNCE_MS);
    if debounce_ms > CHECKER_DEBOUNCE_MS_MAX {
        return Err(invalid(format!(
            "checker {:?}: debounce_ms {debounce_ms} exceeds the maximum {CHECKER_DEBOUNCE_MS_MAX}",
            raw.id
        )));
    }
    let timeout_ms = raw.timeout_ms.unwrap_or(DEFAULT_CHECKER_TIMEOUT_MS);
    if !(CHECKER_TIMEOUT_MS_MIN..=CHECKER_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        return Err(invalid(format!(
            "checker {:?}: timeout_ms {timeout_ms} is outside the supported range \
             {CHECKER_TIMEOUT_MS_MIN}..={CHECKER_TIMEOUT_MS_MAX}",
            raw.id
        )));
    }
    let max_input_bytes = raw
        .max_input_bytes
        .unwrap_or(DEFAULT_CHECKER_MAX_INPUT_BYTES);
    if !(CHECKER_MAX_INPUT_BYTES_MIN..=CHECKER_MAX_INPUT_BYTES_MAX).contains(&max_input_bytes) {
        return Err(invalid(format!(
            "checker {:?}: max_input_bytes {max_input_bytes} is outside the supported range \
             {CHECKER_MAX_INPUT_BYTES_MIN}..={CHECKER_MAX_INPUT_BYTES_MAX}",
            raw.id
        )));
    }
    let max_output_bytes = raw
        .max_output_bytes
        .unwrap_or(DEFAULT_CHECKER_MAX_OUTPUT_BYTES);
    if !(CHECKER_MAX_OUTPUT_BYTES_MIN..=CHECKER_MAX_OUTPUT_BYTES_MAX).contains(&max_output_bytes) {
        return Err(invalid(format!(
            "checker {:?}: max_output_bytes {max_output_bytes} is outside the supported range \
             {CHECKER_MAX_OUTPUT_BYTES_MIN}..={CHECKER_MAX_OUTPUT_BYTES_MAX}",
            raw.id
        )));
    }
    let max_diagnostics = raw
        .max_diagnostics
        .unwrap_or(DEFAULT_CHECKER_MAX_DIAGNOSTICS);
    if max_diagnostics == 0 || max_diagnostics > CHECKER_MAX_DIAGNOSTICS_MAX {
        return Err(invalid(format!(
            "checker {:?}: max_diagnostics {max_diagnostics} is outside the supported range \
             1..={CHECKER_MAX_DIAGNOSTICS_MAX}",
            raw.id
        )));
    }
    if raw.root_markers.is_empty() {
        return Err(invalid(format!(
            "checker {:?}: root_markers must not be empty",
            raw.id
        )));
    }
    validate_root_markers("checker", &raw.id, &raw.root_markers)?;
    if raw.command.is_empty() {
        return Err(invalid(format!(
            "checker {:?}: command must not be empty",
            raw.id
        )));
    }
    if raw.command[0] != raw.binary {
        return Err(invalid(format!(
            "checker {:?}: command[0] {:?} must name the same file as binary {:?}; the \
             probed binary and the run binary are one tool",
            raw.id, raw.command[0], raw.binary
        )));
    }
    // Placeholder discipline: whole-element substitution only, no
    // unknown placeholders, and the per-run temp placeholders at
    // most once each (two runs' outputs must never share a path
    // inside one invocation). One profile exception, driven by
    // the tool's own argv grammar: glslangValidator rejects a
    // split `-I` (`-I<dir>` must be one element — its own error
    // text says so), so the glslang profile admits exactly the
    // two glued include forms. The substituted value still lands
    // as exactly one argv element; the discipline's purpose —
    // no value is ever split or smeared across elements — holds.
    let mut seen_output = false;
    let mut seen_depfile = false;
    for element in &raw.command {
        if !element.contains('{') && !element.contains('}') {
            continue;
        }
        let glued_include = parser == CheckerParser::GlslangValidator1
            && (element == "-I{file_dir}" || element == "-I{project_root}");
        if !glued_include && !CHECKER_PLACEHOLDERS.contains(&element.as_str()) {
            return Err(invalid(format!(
                "checker {:?}: command element {element:?} is not a whole-element known \
                 placeholder (one of {})",
                raw.id,
                CHECKER_PLACEHOLDERS.join(", ")
            )));
        }
        match element.as_str() {
            "{output}" => {
                if seen_output {
                    return Err(invalid(format!(
                        "checker {:?}: duplicate {{output}} in command",
                        raw.id
                    )));
                }
                seen_output = true;
            }
            "{depfile}" => {
                if seen_depfile {
                    return Err(invalid(format!(
                        "checker {:?}: duplicate {{depfile}} in command",
                        raw.id
                    )));
                }
                seen_depfile = true;
            }
            _ => {}
        }
    }
    let language_ids = resolve_language_ids_for(
        "checker",
        &raw.id,
        &raw.languages,
        &raw.extensions,
        &raw.language_ids,
    )?;
    let entry = CheckerEntry {
        id: raw.id.clone(),
        kind: CheckerKind::Checker,
        exit_codes: Vec::new(),
        stream: LintStream::Stdout,
        json_keys: None,
        parser,
        binary,
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        language_ids,
        stage_by_extension: raw.stage_by_extension.clone(),
        authority,
        trigger,
        debounce_ms,
        timeout_ms,
        max_input_bytes,
        max_output_bytes,
        max_diagnostics,
        root_markers: raw.root_markers.clone(),
        command: raw.command.clone(),
        env: raw.env.clone(),
    };
    // Parser-profile command/stage contracts (design §2.2): the
    // profile module owns what its tool's argv must and must not
    // contain.
    match entry.parser {
        CheckerParser::GlslangValidator1 => crate::checker_glslang::validate_config(&entry)?,
        CheckerParser::Gcc1 | CheckerParser::LintJson1 => {
            crate::linter::validate_config(&entry)?
        }
    }
    Ok(entry)
}

/// Ownership is per extension and is settled here, at load time —
/// never negotiated at call time (design §4.1). An owner checker
/// may not claim an extension a diagnostics-owner server claims,
/// and two owner checkers may not claim the same extension. A
/// cross-check checker may overlap anything; it is reachable only
/// by explicit id and is never a gate source.
fn validate_checker_ownership(
    servers: &[ServerEntry],
    checkers: &[CheckerEntry],
) -> BridgeResult<()> {
    let mut owner_claims: Vec<(&str, &str)> = Vec::new(); // (extension, claimant id)
    for checker in checkers {
        if checker.authority != CheckerAuthority::Owner {
            continue;
        }
        for extension in &checker.extensions {
            if let Some(server) = servers
                .iter()
                .find(|s| s.diagnostics_owner && s.extensions.iter().any(|e| e == extension))
            {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "checker {:?}: authority \"owner\" claims extension {extension:?}, \
                         which server {:?} already owns for gate diagnostics",
                        checker.id, server.id
                    ),
                });
            }
            if let Some((_, claimant)) = owner_claims
                .iter()
                .find(|(claimed, _)| claimed == &extension.as_str())
            {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "checker {:?}: authority \"owner\" claims extension {extension:?}, \
                         already claimed by owner checker {claimant:?}",
                        checker.id
                    ),
                });
            }
            owner_claims.push((extension.as_str(), checker.id.as_str()));
        }
    }
    Ok(())
}

fn resolve_language_ids(raw: &RawServer) -> BridgeResult<BTreeMap<String, String>> {
    resolve_language_ids_for(
        "server",
        &raw.id,
        &raw.languages,
        &raw.extensions,
        &raw.language_ids,
    )
}

/// The one language-id resolution rule, shared by server and
/// checker entries: an explicit `language_ids` map covering every
/// declared extension wins; otherwise positional pairing of equal-
/// length `languages`/`extensions` arrays; otherwise invalid.
fn resolve_language_ids_for(
    kind: &str,
    id: &str,
    languages: &[String],
    extensions: &[String],
    language_ids: &BTreeMap<String, String>,
) -> BridgeResult<BTreeMap<String, String>> {
    if !language_ids.is_empty() {
        for extension in extensions {
            if !language_ids.contains_key(extension) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "{kind} {id:?}: language_ids has no entry for extension {extension:?}"
                    ),
                });
            }
        }
        return Ok(language_ids.clone());
    }
    if languages.len() == extensions.len() && !languages.is_empty() {
        let mut map = BTreeMap::new();
        for (extension, language) in extensions.iter().zip(languages.iter()) {
            map.insert(extension.clone(), language.clone());
        }
        return Ok(map);
    }
    Err(BridgeError::ConfigInvalid {
        detail: format!(
            "{kind} {id:?}: declare language_ids (extension -> language id); positional pairing \
             needs languages and extensions of equal length"
        ),
    })
}

/// Lowercase hex encoding for digests (transcripts, document hashes).
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// SHA-256 hex digest of an in-memory byte string.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

// ---------------------------------------------------------------------------
// Bridge-expansion arms (2026-12-28): formatter, DAP, SCIP entry
// types and the `[[linter]]` validator. Same discipline as the
// server/checker validators: absolute pinned binaries, exact
// version strings, bounded fields refused outside their ranges,
// whole-element placeholders only.
// ---------------------------------------------------------------------------

/// Formatter per-run deadline bounds.
pub const FORMATTER_TIMEOUT_MS_MIN: u64 = 100;
/// Formatter per-run deadline bounds.
pub const FORMATTER_TIMEOUT_MS_MAX: u64 = 120_000;
/// Formatter input/output refusal bound ceiling.
pub const FORMATTER_MAX_BYTES_MAX: u64 = 16_777_216;
/// Formatter bound floor (defaults match the checker arm's).
pub const FORMATTER_MAX_BYTES_MIN: u64 = 65_536;
/// Default formatter per-run deadline.
pub const DEFAULT_FORMATTER_TIMEOUT_MS: u64 = 15_000;
/// Default formatter input bound.
pub const DEFAULT_FORMATTER_MAX_INPUT_BYTES: u64 = 4_194_304;
/// Default formatter output bound.
pub const DEFAULT_FORMATTER_MAX_OUTPUT_BYTES: u64 = 4_194_304;

/// How a formatter consumes the document (diver's formatter
/// definitions carry the same two modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatterMode {
    /// Bytes on stdin; the formatted document is stdout.
    Stdin,
    /// The bridge writes a temp copy; the tool formats it.
    Tempfile,
}

impl FormatterMode {
    fn parse(raw: &str) -> BridgeResult<FormatterMode> {
        match raw {
            "stdin" => Ok(FormatterMode::Stdin),
            "tempfile" => Ok(FormatterMode::Tempfile),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "unknown formatter mode {other:?} (expected \"stdin\" or \"tempfile\")"
                ),
            }),
        }
    }

    /// The config-file string for this mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            FormatterMode::Stdin => "stdin",
            FormatterMode::Tempfile => "tempfile",
        }
    }
}

/// Where a tempfile-mode formatter's result is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatterOutput {
    /// The tool prints the formatted document on stdout.
    Stdout,
    /// The tool rewrites the temp copy; the bridge reads it back.
    File,
}

impl FormatterOutput {
    fn parse(raw: &str) -> BridgeResult<FormatterOutput> {
        match raw {
            "stdout" => Ok(FormatterOutput::Stdout),
            "file" => Ok(FormatterOutput::File),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "unknown formatter output {other:?} (expected \"stdout\" or \"file\")"
                ),
            }),
        }
    }

    /// The config-file string for this output.
    pub fn as_str(&self) -> &'static str {
        match self {
            FormatterOutput::Stdout => "stdout",
            FormatterOutput::File => "file",
        }
    }
}

/// One declared formatter, fully resolved and validated.
#[derive(Debug, Clone)]
pub struct FormatterEntry {
    /// Routing key; shares the one stanza namespace.
    pub id: String,
    /// Absolute path to the formatter binary; never PATH-resolved.
    /// Must be the file `command[0]` names.
    pub binary: PathBuf,
    /// argv appended to the binary to probe its version.
    pub version_probe: Vec<String>,
    /// Exact version string the probe must return (after trimming).
    pub expect_version: String,
    /// Languages this entry serves (declarative).
    pub languages: Vec<String>,
    /// File extensions this entry claims (no leading dot).
    pub extensions: Vec<String>,
    /// How the document reaches the tool.
    pub mode: FormatterMode,
    /// Where the result is read (tempfile mode; stdin mode is
    /// always stdout).
    pub output: FormatterOutput,
    /// The argv vector, executed directly — never through a shell.
    pub command: Vec<String>,
    /// Exit codes that still yield a result (diver's pinned sets).
    pub exit_codes: Vec<i32>,
    /// Whether an empty result is a valid answer for this tool.
    pub allow_empty: bool,
    /// Hard per-run deadline, milliseconds.
    pub timeout_ms: u64,
    /// Input refusal bound, checked before spawn.
    pub max_input_bytes: u64,
    /// Output capture bound; crossing it kills the run whole.
    pub max_output_bytes: u64,
    /// Relative names marking a project root (presence only).
    pub root_markers: Vec<String>,
    /// Explicit environment allowlist additions for the child.
    pub env: BTreeMap<String, String>,
}

/// Placeholders admitted in a formatter `command`. Whole-element
/// only, as for checkers.
pub const FORMATTER_PLACEHOLDERS: [&str; 4] =
    ["{path}", "{file_dir}", "{project_root}", "{ext}"];

/// DAP per-run deadline bounds: a debug run is a session-shaped
/// wait, so its ceiling is higher than a one-shot tool's.
pub const DAP_TIMEOUT_MS_MIN: u64 = 1_000;
/// DAP per-run deadline bounds.
pub const DAP_TIMEOUT_MS_MAX: u64 = 300_000;
/// Default DAP per-run deadline.
pub const DEFAULT_DAP_TIMEOUT_MS: u64 = 60_000;

/// How the bridge reaches a debug adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DapTransport {
    /// The adapter speaks DAP over its own stdio.
    Stdio,
    /// The adapter listens on TCP; the bridge allocates a port,
    /// substitutes `{port}` in `args`, spawns, and connects.
    Tcp,
}

impl DapTransport {
    fn parse(raw: &str) -> BridgeResult<DapTransport> {
        match raw {
            "stdio" => Ok(DapTransport::Stdio),
            "tcp" => Ok(DapTransport::Tcp),
            other => Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "unknown dap transport {other:?} (expected \"stdio\" or \"tcp\")"
                ),
            }),
        }
    }

    /// The config-file string for this transport.
    pub fn as_str(&self) -> &'static str {
        match self {
            DapTransport::Stdio => "stdio",
            DapTransport::Tcp => "tcp",
        }
    }
}

/// One declared debug adapter, fully resolved and validated.
#[derive(Debug, Clone)]
pub struct DapEntry {
    /// Routing key; shares the one stanza namespace.
    pub id: String,
    /// Absolute path to the adapter binary; never PATH-resolved.
    pub binary: PathBuf,
    /// argv for the adapter process (may carry `{port}` exactly
    /// when the transport is TCP).
    pub args: Vec<String>,
    /// argv appended to the binary to probe its version.
    pub version_probe: Vec<String>,
    /// Exact version string the probe must return (after trimming).
    pub expect_version: String,
    /// Languages this entry serves (declarative).
    pub languages: Vec<String>,
    /// File extensions this entry claims (declarative; DAP runs
    /// name their adapter explicitly).
    pub extensions: Vec<String>,
    /// How the bridge reaches the adapter.
    pub transport: DapTransport,
    /// Hard deadline for one scripted run, milliseconds.
    pub timeout_ms: u64,
    /// Explicit environment allowlist additions for the child.
    pub env: BTreeMap<String, String>,
}

/// SCIP per-run deadline bounds: indexing a workspace is the
/// slowest one-shot the bridge runs.
pub const SCIP_TIMEOUT_MS_MIN: u64 = 100;
/// SCIP per-run deadline bounds.
pub const SCIP_TIMEOUT_MS_MAX: u64 = 900_000;
/// Default SCIP per-run deadline.
pub const DEFAULT_SCIP_TIMEOUT_MS: u64 = 300_000;
/// SCIP index-size bound range.
pub const SCIP_MAX_INDEX_BYTES_MIN: u64 = 1_048_576;
/// SCIP index-size bound range.
pub const SCIP_MAX_INDEX_BYTES_MAX: u64 = 536_870_912;
/// Default SCIP index-size bound.
pub const DEFAULT_SCIP_MAX_INDEX_BYTES: u64 = 268_435_456;

/// One declared SCIP indexer, fully resolved and validated.
#[derive(Debug, Clone)]
pub struct ScipEntry {
    /// Routing key; shares the one stanza namespace.
    pub id: String,
    /// Absolute path to the indexer binary; never PATH-resolved.
    /// Must be the file `command[0]` names.
    pub binary: PathBuf,
    /// argv appended to the binary to probe its version.
    pub version_probe: Vec<String>,
    /// Exact version string the probe must return (after trimming).
    pub expect_version: String,
    /// Languages this entry serves (declarative).
    pub languages: Vec<String>,
    /// File extensions (diver filetypes' extensions) this entry
    /// claims (declarative; index runs name their indexer).
    pub extensions: Vec<String>,
    /// The argv vector, executed directly at the project root.
    pub command: Vec<String>,
    /// Exit codes that still yield an index.
    pub exit_codes: Vec<i32>,
    /// Name of the index file written at the project root.
    pub index_file: String,
    /// Relative names marking a project root (presence only).
    pub root_markers: Vec<String>,
    /// Hard per-run deadline, milliseconds.
    pub timeout_ms: u64,
    /// Index refusal bound, checked before the index is read.
    pub max_index_bytes: u64,
    /// Explicit environment allowlist additions for the child.
    pub env: BTreeMap<String, String>,
}

/// The pinned-binary checks every arm shares: absolute path,
/// non-empty probe, non-empty expected version.
fn validate_pin(kind: &str, id: &str, binary: &str, probe: &[String], expect: &str) -> BridgeResult<PathBuf> {
    let path = PathBuf::from(binary);
    if !path.is_absolute() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("{kind} {id:?}: binary path must be absolute"),
        });
    }
    if probe.is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("{kind} {id:?}: version_probe must not be empty"),
        });
    }
    if expect.trim().is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("{kind} {id:?}: expect_version must not be empty"),
        });
    }
    Ok(path)
}

/// Exit-code set checks every one-shot arm shares: non-empty,
/// each a plausible process exit code.
fn validate_exit_codes(kind: &str, id: &str, codes: &[i32]) -> BridgeResult<()> {
    if codes.is_empty() {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("{kind} {id:?}: exit_codes must not be empty"),
        });
    }
    if codes.iter().any(|code| !(0..=255).contains(code)) {
        return Err(BridgeError::ConfigInvalid {
            detail: format!("{kind} {id:?}: exit_codes entries must be in 0..=255"),
        });
    }
    Ok(())
}

/// Whole-element placeholder discipline for an arm's command:
/// any element containing a brace must be exactly one admitted
/// placeholder, and the per-run placeholders at most once each.
fn validate_placeholders(
    kind: &str,
    id: &str,
    command: &[String],
    admitted: &[&str],
    once_only: &[&str],
) -> BridgeResult<()> {
    let mut seen: Vec<&str> = Vec::new();
    for element in command {
        if !element.contains('{') && !element.contains('}') {
            continue;
        }
        if !admitted.contains(&element.as_str()) {
            return Err(BridgeError::ConfigInvalid {
                detail: format!(
                    "{kind} {id:?}: command element {element:?} is not a whole-element \
                     known placeholder (one of {})",
                    admitted.join(", ")
                ),
            });
        }
        if once_only.contains(&element.as_str()) {
            if seen.contains(&element.as_str()) {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!("{kind} {id:?}: duplicate {element} in command"),
                });
            }
            seen.push(element.as_str());
        }
    }
    Ok(())
}

fn validate_linter(raw: &RawLinter) -> BridgeResult<CheckerEntry> {
    let invalid = |detail: String| BridgeError::ConfigInvalid { detail };
    let binary = validate_pin("linter", &raw.id, &raw.binary, &raw.version_probe, &raw.expect_version)?;
    if raw.extensions.is_empty() {
        return Err(invalid(format!(
            "linter {:?}: extensions must not be empty",
            raw.id
        )));
    }
    let parser = CheckerParser::parse(&raw.parser)?;
    if parser == CheckerParser::GlslangValidator1 {
        return Err(invalid(format!(
            "linter {:?}: parser \"glslang-validator-1\" belongs to [[checker]] stanzas; \
             a linter names \"gcc-1\" or \"lint-json-1\"",
            raw.id
        )));
    }
    let stream = LintStream::parse(&raw.stream)?;
    let json_keys = match parser {
        CheckerParser::LintJson1 => {
            if stream == LintStream::Both {
                return Err(invalid(format!(
                    "linter {:?}: lint-json-1 parses one stream; \"both\" cannot carry \
                     one JSON document",
                    raw.id
                )));
            }
            let line = raw.json_line.clone().ok_or_else(|| {
                invalid(format!(
                    "linter {:?}: lint-json-1 requires json_line (the line-number key)",
                    raw.id
                ))
            })?;
            let message = raw.json_message.clone().ok_or_else(|| {
                invalid(format!(
                    "linter {:?}: lint-json-1 requires json_message (the message key)",
                    raw.id
                ))
            })?;
            for (value, key) in raw.json_severity_map.values().zip(raw.json_severity_map.keys()) {
                if !(1..=4).contains(value) {
                    return Err(invalid(format!(
                        "linter {:?}: json_severity_map value for {key:?} is {value}, \
                         outside the LSP severity range 1..=4",
                        raw.id
                    )));
                }
            }
            let column_base = raw.json_column_base.unwrap_or(1);
            if column_base > 1 {
                return Err(invalid(format!(
                    "linter {:?}: json_column_base {column_base} is neither 0 nor 1",
                    raw.id
                )));
            }
            Some(LintJsonKeys {
                root: raw.json_root.clone(),
                line,
                column: raw.json_column.clone(),
                column_base,
                severity: raw.json_severity.clone(),
                severity_map: raw.json_severity_map.clone(),
                message,
                code: raw.json_code.clone(),
                path: raw.json_path.clone(),
            })
        }
        _ => {
            if raw.json_root.is_some()
                || raw.json_line.is_some()
                || raw.json_column.is_some()
                || raw.json_column_base.is_some()
                || raw.json_severity.is_some()
                || !raw.json_severity_map.is_empty()
                || raw.json_message.is_some()
                || raw.json_code.is_some()
                || raw.json_path.is_some()
            {
                return Err(invalid(format!(
                    "linter {:?}: json_* fields belong to the lint-json-1 profile only",
                    raw.id
                )));
            }
            None
        }
    };
    validate_exit_codes("linter", &raw.id, &raw.exit_codes)?;
    let debounce_ms = raw.debounce_ms.unwrap_or(DEFAULT_CHECKER_DEBOUNCE_MS);
    if debounce_ms > CHECKER_DEBOUNCE_MS_MAX {
        return Err(invalid(format!(
            "linter {:?}: debounce_ms {debounce_ms} exceeds the maximum {CHECKER_DEBOUNCE_MS_MAX}",
            raw.id
        )));
    }
    let timeout_ms = raw.timeout_ms.unwrap_or(DEFAULT_CHECKER_TIMEOUT_MS);
    if !(CHECKER_TIMEOUT_MS_MIN..=CHECKER_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        return Err(invalid(format!(
            "linter {:?}: timeout_ms {timeout_ms} is outside the supported range \
             {CHECKER_TIMEOUT_MS_MIN}..={CHECKER_TIMEOUT_MS_MAX}",
            raw.id
        )));
    }
    let max_input_bytes = raw.max_input_bytes.unwrap_or(DEFAULT_CHECKER_MAX_INPUT_BYTES);
    if !(CHECKER_MAX_INPUT_BYTES_MIN..=CHECKER_MAX_INPUT_BYTES_MAX).contains(&max_input_bytes) {
        return Err(invalid(format!(
            "linter {:?}: max_input_bytes {max_input_bytes} is outside the supported range",
            raw.id
        )));
    }
    let max_output_bytes = raw.max_output_bytes.unwrap_or(DEFAULT_CHECKER_MAX_OUTPUT_BYTES);
    if !(CHECKER_MAX_OUTPUT_BYTES_MIN..=CHECKER_MAX_OUTPUT_BYTES_MAX).contains(&max_output_bytes) {
        return Err(invalid(format!(
            "linter {:?}: max_output_bytes {max_output_bytes} is outside the supported range",
            raw.id
        )));
    }
    let max_diagnostics = raw.max_diagnostics.unwrap_or(DEFAULT_CHECKER_MAX_DIAGNOSTICS);
    if max_diagnostics == 0 || max_diagnostics > CHECKER_MAX_DIAGNOSTICS_MAX {
        return Err(invalid(format!(
            "linter {:?}: max_diagnostics {max_diagnostics} is outside the supported \
             range 1..={CHECKER_MAX_DIAGNOSTICS_MAX}",
            raw.id
        )));
    }
    validate_root_markers("linter", &raw.id, &raw.root_markers)?;
    if raw.command.is_empty() {
        return Err(invalid(format!(
            "linter {:?}: command must not be empty",
            raw.id
        )));
    }
    if raw.command[0] != raw.binary {
        return Err(invalid(format!(
            "linter {:?}: command[0] {:?} must name the same file as binary {:?}",
            raw.id, raw.command[0], raw.binary
        )));
    }
    // The linter profiles have no depfile/stage machinery: the
    // placeholders that exist only for it are refused here
    // rather than silently substituted with empty strings.
    for element in &raw.command {
        if matches!(element.as_str(), "{output}" | "{depfile}" | "{stage}") {
            return Err(invalid(format!(
                "linter {:?}: command element {element:?} belongs to the glslang \
                 profile's machinery; linter profiles do not substitute it",
                raw.id
            )));
        }
    }
    validate_placeholders("linter", &raw.id, &raw.command, &CHECKER_PLACEHOLDERS, &[])?;
    let language_ids = resolve_language_ids_for(
        "linter",
        &raw.id,
        &raw.languages,
        &raw.extensions,
        &raw.language_ids,
    )?;
    Ok(CheckerEntry {
        id: raw.id.clone(),
        kind: CheckerKind::Linter,
        exit_codes: raw.exit_codes.clone(),
        stream,
        json_keys,
        parser,
        binary,
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        language_ids,
        stage_by_extension: BTreeMap::new(),
        authority: CheckerAuthority::CrossCheck,
        trigger: CheckerTrigger::OnSync,
        debounce_ms,
        timeout_ms,
        max_input_bytes,
        max_output_bytes,
        max_diagnostics,
        root_markers: raw.root_markers.clone(),
        command: raw.command.clone(),
        env: raw.env.clone(),
    })
}

fn validate_formatter(raw: &RawFormatter) -> BridgeResult<FormatterEntry> {
    let invalid = |detail: String| BridgeError::ConfigInvalid { detail };
    let binary = validate_pin("formatter", &raw.id, &raw.binary, &raw.version_probe, &raw.expect_version)?;
    if raw.extensions.is_empty() {
        return Err(invalid(format!(
            "formatter {:?}: extensions must not be empty",
            raw.id
        )));
    }
    let mode = FormatterMode::parse(&raw.mode)?;
    let output = match (mode, &raw.output) {
        (FormatterMode::Stdin, None) => FormatterOutput::Stdout,
        (FormatterMode::Stdin, Some(raw_output)) => {
            let parsed = FormatterOutput::parse(raw_output)?;
            if parsed != FormatterOutput::Stdout {
                return Err(invalid(format!(
                    "formatter {:?}: stdin mode reads its result from stdout; \
                     output = \"file\" needs tempfile mode",
                    raw.id
                )));
            }
            parsed
        }
        (FormatterMode::Tempfile, None) => FormatterOutput::Stdout,
        (FormatterMode::Tempfile, Some(raw_output)) => FormatterOutput::parse(raw_output)?,
    };
    validate_exit_codes("formatter", &raw.id, &raw.exit_codes)?;
    let timeout_ms = raw.timeout_ms.unwrap_or(DEFAULT_FORMATTER_TIMEOUT_MS);
    if !(FORMATTER_TIMEOUT_MS_MIN..=FORMATTER_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        return Err(invalid(format!(
            "formatter {:?}: timeout_ms {timeout_ms} is outside the supported range \
             {FORMATTER_TIMEOUT_MS_MIN}..={FORMATTER_TIMEOUT_MS_MAX}",
            raw.id
        )));
    }
    let max_input_bytes = raw.max_input_bytes.unwrap_or(DEFAULT_FORMATTER_MAX_INPUT_BYTES);
    if !(FORMATTER_MAX_BYTES_MIN..=FORMATTER_MAX_BYTES_MAX).contains(&max_input_bytes) {
        return Err(invalid(format!(
            "formatter {:?}: max_input_bytes {max_input_bytes} is outside the supported range",
            raw.id
        )));
    }
    let max_output_bytes = raw.max_output_bytes.unwrap_or(DEFAULT_FORMATTER_MAX_OUTPUT_BYTES);
    if !(FORMATTER_MAX_BYTES_MIN..=FORMATTER_MAX_BYTES_MAX).contains(&max_output_bytes) {
        return Err(invalid(format!(
            "formatter {:?}: max_output_bytes {max_output_bytes} is outside the supported range",
            raw.id
        )));
    }
    validate_root_markers("formatter", &raw.id, &raw.root_markers)?;
    if raw.command.is_empty() {
        return Err(invalid(format!(
            "formatter {:?}: command must not be empty",
            raw.id
        )));
    }
    if raw.command[0] != raw.binary {
        return Err(invalid(format!(
            "formatter {:?}: command[0] {:?} must name the same file as binary {:?}",
            raw.id, raw.command[0], raw.binary
        )));
    }
    validate_formatter_command(&raw.id, &raw.command)?;
    Ok(FormatterEntry {
        id: raw.id.clone(),
        binary,
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        mode,
        output,
        command: raw.command.clone(),
        exit_codes: raw.exit_codes.clone(),
        allow_empty: raw.allow_empty,
        timeout_ms,
        max_input_bytes,
        max_output_bytes,
        root_markers: raw.root_markers.clone(),
        env: raw.env.clone(),
    })
}

fn validate_dap(raw: &RawDap) -> BridgeResult<DapEntry> {
    let invalid = |detail: String| BridgeError::ConfigInvalid { detail };
    let binary = validate_pin("dap", &raw.id, &raw.binary, &raw.version_probe, &raw.expect_version)?;
    let transport = DapTransport::parse(&raw.transport)?;
    let has_port = raw.args.iter().any(|arg| arg == "{port}");
    match transport {
        DapTransport::Tcp if !has_port => {
            return Err(invalid(format!(
                "dap {:?}: transport \"tcp\" requires a \"{{port}}\" element in args — \
                 the bridge allocates the port, the adapter must be told it",
                raw.id
            )));
        }
        DapTransport::Stdio if has_port => {
            return Err(invalid(format!(
                "dap {:?}: \"{{port}}\" in args requires transport \"tcp\"",
                raw.id
            )));
        }
        _ => {}
    }
    for arg in &raw.args {
        if arg.contains('{') && arg != "{port}" {
            return Err(invalid(format!(
                "dap {:?}: args element {arg:?} is not a whole-element known placeholder \
                 (only \"{{port}}\")",
                raw.id
            )));
        }
    }
    let timeout_ms = raw.timeout_ms.unwrap_or(DEFAULT_DAP_TIMEOUT_MS);
    if !(DAP_TIMEOUT_MS_MIN..=DAP_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        return Err(invalid(format!(
            "dap {:?}: timeout_ms {timeout_ms} is outside the supported range \
             {DAP_TIMEOUT_MS_MIN}..={DAP_TIMEOUT_MS_MAX}",
            raw.id
        )));
    }
    Ok(DapEntry {
        id: raw.id.clone(),
        binary,
        args: raw.args.clone(),
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        transport,
        timeout_ms,
        env: raw.env.clone(),
    })
}

fn validate_scip(raw: &RawScip) -> BridgeResult<ScipEntry> {
    let invalid = |detail: String| BridgeError::ConfigInvalid { detail };
    let binary = validate_pin("scip", &raw.id, &raw.binary, &raw.version_probe, &raw.expect_version)?;
    validate_exit_codes("scip", &raw.id, &raw.exit_codes)?;
    if raw.root_markers.is_empty() {
        return Err(invalid(format!(
            "scip {:?}: root_markers must not be empty — an indexer runs at a \
             discovered project root, never at a guessed one",
            raw.id
        )));
    }
    validate_root_markers("scip", &raw.id, &raw.root_markers)?;
    let index_path = Path::new(&raw.index_file);
    if raw.index_file.is_empty()
        || index_path.is_absolute()
        || index_path.components().count() != 1
        || index_path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(invalid(format!(
            "scip {:?}: index_file {:?} must be a plain relative file name",
            raw.id, raw.index_file
        )));
    }
    let timeout_ms = raw.timeout_ms.unwrap_or(DEFAULT_SCIP_TIMEOUT_MS);
    if !(SCIP_TIMEOUT_MS_MIN..=SCIP_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        return Err(invalid(format!(
            "scip {:?}: timeout_ms {timeout_ms} is outside the supported range \
             {SCIP_TIMEOUT_MS_MIN}..={SCIP_TIMEOUT_MS_MAX}",
            raw.id
        )));
    }
    let max_index_bytes = raw.max_index_bytes.unwrap_or(DEFAULT_SCIP_MAX_INDEX_BYTES);
    if !(SCIP_MAX_INDEX_BYTES_MIN..=SCIP_MAX_INDEX_BYTES_MAX).contains(&max_index_bytes) {
        return Err(invalid(format!(
            "scip {:?}: max_index_bytes {max_index_bytes} is outside the supported range",
            raw.id
        )));
    }
    if raw.command.is_empty() {
        return Err(invalid(format!(
            "scip {:?}: command must not be empty",
            raw.id
        )));
    }
    if raw.command[0] != raw.binary {
        return Err(invalid(format!(
            "scip {:?}: command[0] {:?} must name the same file as binary {:?}",
            raw.id, raw.command[0], raw.binary
        )));
    }
    validate_placeholders("scip", &raw.id, &raw.command, &["{project_root}"], &["{project_root}"])?;
    Ok(ScipEntry {
        id: raw.id.clone(),
        binary,
        version_probe: raw.version_probe.clone(),
        expect_version: raw.expect_version.clone(),
        languages: raw.languages.clone(),
        extensions: raw.extensions.clone(),
        command: raw.command.clone(),
        exit_codes: raw.exit_codes.clone(),
        index_file: raw.index_file.clone(),
        root_markers: raw.root_markers.clone(),
        timeout_ms,
        max_index_bytes,
        env: raw.env.clone(),
    })
}

/// Formatter command placeholder discipline: whole-element
/// placeholders, plus the glued-suffix form (`--assume-filename=
/// {path}` without the space — clang-format's shape, and the
/// glslang profile's `-I{file_dir}` precedent): an element may
/// END with one admitted placeholder when its prefix is
/// brace-free. `{path}` (either form) at most once.
fn validate_formatter_command(id: &str, command: &[String]) -> BridgeResult<()> {
    let mut path_seen = false;
    for element in command {
        if !element.contains('{') && !element.contains('}') {
            continue;
        }
        if FORMATTER_PLACEHOLDERS.contains(&element.as_str()) {
            if element == "{path}" {
                if path_seen {
                    return Err(BridgeError::ConfigInvalid {
                        detail: format!("formatter {id:?}: duplicate {{path}} in command"),
                    });
                }
                path_seen = true;
            }
            continue;
        }
        let mut glued: Option<&str> = None;
        for placeholder in FORMATTER_PLACEHOLDERS {
            if let Some(prefix) = element.strip_suffix(placeholder) {
                if !prefix.is_empty() && !prefix.contains('{') && !prefix.contains('}') {
                    glued = Some(placeholder);
                }
            }
        }
        match glued {
            Some("{path}") => {
                if path_seen {
                    return Err(BridgeError::ConfigInvalid {
                        detail: format!("formatter {id:?}: duplicate {{path}} in command"),
                    });
                }
                path_seen = true;
            }
            Some(_) => {}
            None => {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "formatter {id:?}: command element {element:?} is not a \
                         whole-element or glued-suffix placeholder (one of {})",
                        FORMATTER_PLACEHOLDERS.join(", ")
                    ),
                });
            }
        }
    }
    Ok(())
}
