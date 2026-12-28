//! The native linter parser profiles (bridge-expansion design):
//! `gcc-1` and `lint-json-1`, implemented in the bridge so a
//! `[[linter]]` stanza needs no wrapper script. Both profiles
//! share the checker arm's discipline: a run whose output does
//! not match the profile's grammar is discarded whole as
//! `CheckerOutputInvalid` — never approximated, never partially
//! served — and every diagnostic must name the target document
//! (by the path the stanza's command was given, the workspace-
//! relative path, the bare file name, or the stdin tokens
//! `stdin` / `-`); a diagnostic naming any other file invalidates
//! the run, exactly as an unknown source does in the glslang
//! profile. Positions are 1-based in both grammars and are
//! converted to the bridge's 0-based ranges with byte→UTF-16
//! column conversion against the target's exact bytes.

use std::path::Path;

use serde_json::Value;

use crate::config::{CheckerEntry, CheckerParser, LintStream};
use crate::errors::{BridgeError, BridgeResult};
use crate::shaping::{Diagnostic, DiagnosticChannel, Position, Range, path_to_uri};

/// Config-time contract for the linter profiles, called from
/// `config::validate_checker` (a `[[checker]]` stanza may also
/// name these profiles; the same contracts apply).
pub fn validate_config(entry: &CheckerEntry) -> BridgeResult<()> {
    match entry.parser {
        CheckerParser::Gcc1 => {
            if entry.json_keys.is_some() {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "entry {:?}: json_* fields belong to the lint-json-1 profile only",
                        entry.id
                    ),
                });
            }
            Ok(())
        }
        CheckerParser::LintJson1 => {
            if entry.json_keys.is_none() {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "entry {:?}: lint-json-1 requires its json_* field mapping",
                        entry.id
                    ),
                });
            }
            if entry.stream == LintStream::Both {
                return Err(BridgeError::ConfigInvalid {
                    detail: format!(
                        "entry {:?}: lint-json-1 parses one stream; \"both\" cannot \\
                         carry one JSON document",
                        entry.id
                    ),
                });
            }
            Ok(())
        }
        CheckerParser::GlslangValidator1 => Ok(()),
    }
}

/// Parse one linter run's captured output into diagnostics.
/// `stdout`/`stderr` are the run's full captured streams; the
/// stanza's `stream` field selects which the profile reads.
pub fn parse(
    entry: &CheckerEntry,
    workspace: &Path,
    project_root: &Path,
    target: &Path,
    target_bytes: &[u8],
    stdout: &str,
    stderr: &str,
) -> BridgeResult<Vec<Diagnostic>> {
    let text: String = match entry.stream {
        LintStream::Stdout => stdout.to_string(),
        LintStream::Stderr => stderr.to_string(),
        LintStream::Both => format!("{stdout}{stderr}"),
    };
    let diagnostics = match entry.parser {
        CheckerParser::Gcc1 => parse_gcc(entry, project_root, target, target_bytes, &text)?,
        CheckerParser::LintJson1 => {
            parse_json(entry, project_root, target, target_bytes, &text)?
        }
        CheckerParser::GlslangValidator1 => {
            return Err(BridgeError::CheckerOutputInvalid {
                checker: entry.id.clone(),
                detail: "glslang profile reached the linter parser".to_string(),
            });
        }
    };
    let _ = workspace;
    if diagnostics.len() > entry.max_diagnostics {
        return Err(BridgeError::CheckerOutputTooLarge {
            checker: entry.id.clone(),
            detail: format!(
                "linter produced {} diagnostics, over the max_diagnostics bound of {}",
                diagnostics.len(),
                entry.max_diagnostics
            ),
        });
    }
    Ok(diagnostics)
}

/// The path spellings a diagnostic may use for the target: the
/// absolute path, the project-root-relative path, the bare file
/// name, and the stdin tokens. Anything else is another file.
fn target_tokens(project_root: &Path, target: &Path) -> Vec<String> {
    let mut tokens = vec![
        target.to_string_lossy().into_owned(),
        "stdin".to_string(),
        "-".to_string(),
    ];
    if let Ok(rel) = target.strip_prefix(project_root) {
        tokens.push(rel.to_string_lossy().into_owned());
    }
    if let Some(name) = target.file_name() {
        tokens.push(name.to_string_lossy().into_owned());
    }
    tokens
}

fn invalid(entry: &CheckerEntry, detail: String) -> BridgeError {
    BridgeError::CheckerOutputInvalid {
        checker: entry.id.clone(),
        detail,
    }
}

/// Convert a 1-based (line, byte-column) position in the target
/// document to the bridge's 0-based UTF-16 position. A line or
/// column outside the document invalidates the run.
fn convert_position(
    entry: &CheckerEntry,
    target_bytes: &[u8],
    line_1based: u64,
    byte_col_1based: u64,
) -> BridgeResult<Position> {
    if line_1based == 0 || byte_col_1based == 0 {
        return Err(invalid(
            entry,
            format!("position {line_1based}:{byte_col_1based} is not 1-based"),
        ));
    }
    let text = std::str::from_utf8(target_bytes).map_err(|_| {
        invalid(entry, "target document is not valid UTF-8".to_string())
    })?;
    let line_text = text
        .lines()
        .nth((line_1based - 1) as usize)
        .ok_or_else(|| {
            invalid(
                entry,
                format!("line {line_1based} is outside the target document"),
            )
        })?;
    let byte_idx = (byte_col_1based - 1) as usize;
    if byte_idx > line_text.len() {
        return Err(invalid(
            entry,
            format!(
                "column {byte_col_1based} is outside line {line_1based} of the target"
            ),
        ));
    }
    let prefix = &line_text.as_bytes()[..byte_idx];
    let prefix_text = std::str::from_utf8(prefix).map_err(|_| {
        invalid(
            entry,
            format!("column {byte_col_1based} splits a UTF-8 codepoint"),
        )
    })?;
    let utf16_col: u64 = prefix_text.chars().map(|c| c.len_utf16() as u64).sum();
    Ok(Position {
        line: line_1based - 1,
        character: utf16_col,
    })
}

fn make_diagnostic(
    entry: &CheckerEntry,
    target: &Path,
    target_bytes: &[u8],
    line_1based: u64,
    byte_col_1based: u64,
    severity: u64,
    code: String,
    message: String,
) -> BridgeResult<Diagnostic> {
    let start = convert_position(entry, target_bytes, line_1based, byte_col_1based)?;
    Ok(Diagnostic {
        uri: path_to_uri(target),
        range: Range {
            start,
            end: Position {
                line: start.line,
                character: start.character + 1,
            },
        },
        severity,
        source: entry.id.clone(),
        code,
        message,
        channel: DiagnosticChannel::Checker,
    })
}

/// Severity words the `gcc-1` profile admits, with their LSP
/// severities. A line whose remainder starts with none of these
/// is a warning (the profile's documented default).
const GCC_SEVERITIES: [(&str, u64); 6] = [
    ("fatal error", 1),
    ("error", 1),
    ("warning", 2),
    ("note", 3),
    ("info", 3),
    ("style", 4),
];

fn parse_gcc(
    entry: &CheckerEntry,
    project_root: &Path,
    target: &Path,
    target_bytes: &[u8],
    text: &str,
) -> BridgeResult<Vec<Diagnostic>> {
    let tokens = target_tokens(project_root, target);
    let mut diagnostics = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let Some((path, line_no, col_no, rest)) = split_gcc_line(line) else {
            return Err(invalid(
                entry,
                format!("line does not match the gcc-1 grammar: {line:?}"),
            ));
        };
        let normalized = path.strip_prefix("./").unwrap_or(path);
        if !tokens.iter().any(|token| token == normalized) {
            return Err(invalid(
                entry,
                format!(
                    "diagnostic names {path:?}, which is not the target document; \\
                     the gcc-1 profile serves the target only"
                ),
            ));
        }
        let (severity, message) = split_severity(rest);
        diagnostics.push(make_diagnostic(
            entry,
            target,
            target_bytes,
            line_no,
            col_no.unwrap_or(1),
            severity,
            String::new(),
            message,
        )?);
    }
    Ok(diagnostics)
}

/// Split `path:line[:col]: rest` at the FIRST colon whose
/// following field is a line number — paths may themselves
/// contain colons, so the scan is positional, not a naive split.
fn split_gcc_line(line: &str) -> Option<(&str, u64, Option<u64>, &str)> {
    let bytes = line.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b':' {
            let after = &line[idx + 1..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && after[digits.len()..].starts_with(':') {
                let line_no: u64 = digits.parse().ok()?;
                let mut rest = &after[digits.len() + 1..];
                // Optional `:col` field.
                let col_digits: String =
                    rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                let mut col_no = None;
                if !col_digits.is_empty() && rest[col_digits.len()..].starts_with(':') {
                    col_no = col_digits.parse::<u64>().ok();
                    rest = &rest[col_digits.len() + 1..];
                }
                return Some((&line[..idx], line_no, col_no, rest));
            }
        }
        idx += 1;
    }
    None
}

/// Split an optional leading severity word off a gcc-1 message.
fn split_severity(rest: &str) -> (u64, String) {
    let trimmed = rest.trim_start();
    for (word, severity) in GCC_SEVERITIES {
        if let Some(after) = trimmed.strip_prefix(word) {
            let after = after.strip_prefix(':').unwrap_or(after);
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                return (severity, after.trim().to_string());
            }
        }
    }
    (2, trimmed.to_string())
}

fn parse_json(
    entry: &CheckerEntry,
    project_root: &Path,
    target: &Path,
    target_bytes: &[u8],
    text: &str,
) -> BridgeResult<Vec<Diagnostic>> {
    let keys = entry.json_keys.as_ref().ok_or_else(|| {
        invalid(entry, "lint-json-1 entry carries no field mapping".to_string())
    })?;
    let document: Value = serde_json::from_str(text.trim()).map_err(|e| {
        invalid(entry, format!("output is not one JSON document: {e}"))
    })?;
    let items = match &keys.root {
        Some(root) => document
            .get(root)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                invalid(
                    entry,
                    format!("JSON root key {root:?} is absent or not an array"),
                )
            })?,
        None => document.as_array().ok_or_else(|| {
            invalid(entry, "JSON document is not an array".to_string())
        })?,
    };
    let tokens = target_tokens(project_root, target);
    let mut diagnostics = Vec::new();
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            invalid(entry, "diagnostic item is not a JSON object".to_string())
        })?;
        if let Some(path_key) = &keys.path {
            let named = object
                .get(path_key)
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    invalid(
                        entry,
                        format!(
                            "diagnostic item lacks a string {path_key:?} path key"
                        ),
                    )
                })?;
            let normalized = named.strip_prefix("./").unwrap_or(named);
            if !tokens.iter().any(|token| token == normalized) {
                return Err(invalid(
                    entry,
                    format!(
                        "diagnostic names {named:?}, which is not the target \
                         document; the lint-json-1 profile serves the target only"
                    ),
                ));
            }
        }
        let line = object
            .get(&keys.line)
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                invalid(
                    entry,
                    format!("diagnostic item lacks a numeric {:?} line key", keys.line),
                )
            })?;
        let column = match &keys.column {
            Some(column_key) => match object.get(column_key) {
                Some(value) => value.as_u64().ok_or_else(|| {
                    invalid(
                        entry,
                        format!("diagnostic item's {column_key:?} is not a number"),
                    )
                })?,
                None => keys.column_base,
            },
            None => 1,
        };
        let byte_col = column + (1 - keys.column_base.min(1));
        let severity = match &keys.severity {
            Some(severity_key) => match object.get(severity_key) {
                Some(Value::String(word)) => keys
                    .severity_map
                    .get(word)
                    .copied()
                    .ok_or_else(|| {
                        invalid(
                            entry,
                            format!(
                                "severity value {word:?} is not in the stanza's \\
                                 json_severity_map"
                            ),
                        )
                    })?,
                Some(Value::Number(number)) => number
                    .as_u64()
                    .filter(|value| (1..=4).contains(value))
                    .ok_or_else(|| {
                        invalid(entry, "numeric severity is outside 1..=4".to_string())
                    })?,
                Some(_) => {
                    return Err(invalid(
                        entry,
                        "severity value is neither a string nor a number".to_string(),
                    ));
                }
                None => 2,
            },
            None => 2,
        };
        let message = object
            .get(&keys.message)
            .and_then(Value::as_str)
            .ok_or_else(|| {
                invalid(
                    entry,
                    format!(
                        "diagnostic item lacks a string {:?} message key",
                        keys.message
                    ),
                )
            })?
            .to_string();
        let code = match &keys.code {
            Some(code_key) => match object.get(code_key) {
                Some(Value::String(word)) => word.clone(),
                Some(Value::Number(number)) => number.to_string(),
                Some(_) => {
                    return Err(invalid(
                        entry,
                        "code value is neither a string nor a number".to_string(),
                    ));
                }
                None => String::new(),
            },
            None => String::new(),
        };
        diagnostics.push(make_diagnostic(
            entry,
            target,
            target_bytes,
            line,
            byte_col,
            severity,
            code,
            message,
        )?);
    }
    Ok(diagnostics)
}
