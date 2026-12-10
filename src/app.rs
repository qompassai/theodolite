//! The MCP Apps surface (SEP-1865, `io.modelcontextprotocol/ui`).
//!
//! One read-only App: the LSP session + diagnostics board. The
//! server advertises the Apps extension in its capabilities,
//! declares the board as an ordinary `ui://` resource carrying
//! the Apps MIME type, and links it from `diagnostics` via the
//! tool's `_meta.ui.resourceUri`. The HTML is a single
//! self-contained file (no external origins — the resource's
//! `_meta.ui.csp` allows none) rendered from a live snapshot of
//! the pinned-session state taken at read time; when a host's
//! bridge answers, the page can refresh itself by calling
//! `session_status` / `diagnostics` through the host.
//!
//! Graceful degradation is structural, not a fallback path:
//! `diagnostics` (and every other tool) keeps returning its
//! complete result as ordinary text whether or not the client
//! declared the extension. The App is an enhancement for hosts
//! that render it, never the only path to the data.
//!
//! Render bound (the pilot's `live: false` equivalent): a
//! resource read NEVER starts a session and never waits for
//! diagnostics to settle. It peeks at the sessions that already
//! exist, reads each one's push-diagnostics accumulation through
//! the bounded advisory drain (`Session::diagnostics_context`),
//! and reports configured-but-unstarted servers as
//! `not_started`. Pull diagnostics are not fetched on a read.

use std::collections::BTreeMap;

use rmcp::model::{MetaObject, Resource};
use serde_json::{Map, Value, json};

use crate::session::SessionManager;
use crate::shaping::{diagnostic_json, relativize_uri, sort_diagnostics};

/// The Apps extension identifier (SEP-1865).
pub const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// The one Apps resource this server serves.
pub const BOARD_URI: &str = "ui://theodolite/session-board";

/// The Apps profile MIME type the board is served as.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// The settings object advertised for the extension: the MIME
/// types this server can serve as Apps.
pub fn extension_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "mimeTypes".to_string(),
        json!(["text/html;profile=mcp-app"]),
    );
    settings
}

/// The resource-level `_meta` for the board: the Apps `ui`
/// object. The page is fully self-contained, so the CSP allows
/// no external origins of any kind and no host permissions are
/// requested.
pub fn resource_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert(
        "ui".to_string(),
        json!({
            "csp": {
                "connectDomains": [],
                "resourceDomains": [],
                "frameDomains": [],
                "baseUriDomains": [],
            },
            "permissions": {},
        }),
    );
    meta
}

/// The tool-level `_meta` linking a tool to its App resource.
pub fn tool_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert("ui".to_string(), json!({"resourceUri": BOARD_URI}));
    meta
}

/// The board as a listable resource.
pub fn board_resource() -> Resource {
    let mut resource = Resource::new(BOARD_URI, "session-board");
    resource.title = Some("LSP session + diagnostics board".to_string());
    resource.description = Some(
        "Theodolite's pinned language-server sessions rendered as an MCP App: \
         every configured server with its session phase (alive/dead, versions), \
         and per-file diagnostics from the live sessions. The same state is \
         available as ordinary text from the session_status and diagnostics tools."
            .to_string(),
    );
    resource.mime_type = Some(APP_MIME_TYPE.to_string());
    resource.meta = Some(resource_ui_meta());
    resource
}

/// Snapshot the board's payload from live state at read time.
///
/// One row per (configured server, workspace) pair that has a
/// session, plus one `not_started` row per configured server
/// with no session in any workspace. Diagnostics are the live
/// sessions' push accumulation, shaped exactly as the
/// `diagnostics` tool shapes them (relativized, sorted), grouped
/// by file in the page.
pub fn board_snapshot(manager: &SessionManager) -> Value {
    let config = manager.config();
    let live = manager.live_sessions();
    let mut sessions: Vec<Value> = Vec::new();
    let mut diagnostics: Vec<Value> = Vec::new();
    let mut started_servers: Vec<&str> = Vec::new();

    for (workspace, server_id, session) in &live {
        started_servers.push(server_id.as_str());
        let (pid, alive) = session.pid_and_liveness();
        let mut row = session.transcript(config);
        row["pid"] = json!(pid);
        row["alive"] = json!(alive);
        // The transcript's timing fields are per-call noise on a
        // board; the board's facts are phase, versions, and
        // documents. (The session_status tool keeps them.)
        if let Some(object) = row.as_object_mut() {
            object.remove("session_age_ms");
            object.remove("session_started_ms");
        }
        sessions.push(row);

        let mut shaped = session.diagnostics_context(None);
        for diagnostic in &mut shaped {
            if let Ok(relative) = relativize_uri(&diagnostic.uri, workspace) {
                diagnostic.uri = relative;
            }
        }
        sort_diagnostics(&mut shaped);
        for diagnostic in &shaped {
            let mut item = diagnostic_json(diagnostic);
            item["server"] = json!(server_id);
            item["workspace"] = json!(workspace.to_string_lossy());
            diagnostics.push(item);
        }
    }

    for entry in &config.servers {
        if !started_servers.contains(&entry.id.as_str()) {
            sessions.push(json!({
                "server": entry.id,
                "binary": entry.binary.to_string_lossy(),
                "expected_version": entry.expect_version,
                "actual_version": Value::Null,
                "phase": "not_started",
                "alive": false,
                "open_documents": 0,
            }));
        }
    }
    for entry in &config.checkers {
        sessions.push(json!({
            "server": entry.id,
            "kind": "checker",
            "binary": entry.binary.to_string_lossy(),
            "expected_version": entry.expect_version,
            "actual_version": Value::Null,
            "phase": "not_started",
            "alive": false,
            "open_documents": 0,
        }));
    }

    let alive_count = sessions
        .iter()
        .filter(|row| row["alive"].as_bool() == Some(true))
        .count();
    let dead_count = sessions.iter().filter(|row| row["phase"] == "dead").count();
    // Per-file rollup, computed here so the page (and any other
    // consumer of the payload) groups identically.
    let mut by_file: BTreeMap<String, usize> = BTreeMap::new();
    for item in &diagnostics {
        if let Some(uri) = item["uri"].as_str() {
            *by_file.entry(uri.to_string()).or_default() += 1;
        }
    }
    let files: Vec<Value> = by_file
        .into_iter()
        .map(|(uri, count)| json!({"uri": uri, "count": count}))
        .collect();

    json!({
        "sessions": sessions,
        "diagnostics": diagnostics,
        "files": files,
        "counts": {
            "sessions": sessions.len(),
            "alive": alive_count,
            "dead": dead_count,
            "diagnostics": diagnostics.len(),
            "files": files.len(),
        },
        "generated_by": "theodolite session-board (MCP Apps)",
    })
}

/// Render the board HTML from a live snapshot taken now.
pub fn render_board(manager: &SessionManager) -> String {
    embed_payload(&board_snapshot(manager))
}

/// Embed a JSON payload in the page. The payload rides in a
/// `application/json` script block; `<` is escaped so a server
/// id, file name, or diagnostic message can never close the
/// block early.
fn embed_payload(payload: &Value) -> String {
    let raw = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let safe = raw.replace('<', "\\u003c");
    PAGE.replace("__BOARD_PAYLOAD__", &safe)
}

const PAGE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Theodolite — LSP sessions + diagnostics</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 1rem; color: #1a1a1a; }
  h1 { font-size: 1.15rem; margin: 0 0 .25rem; }
  .sub { color: #555; font-size: .85rem; margin-bottom: .75rem; }
  .chips { display: flex; flex-wrap: wrap; gap: .4rem; margin-bottom: .9rem; }
  .chip { border: 1px solid #bbb; border-radius: 999px; padding: .15rem .6rem; font-size: .8rem; }
  table { border-collapse: collapse; width: 100%; font-size: .85rem; }
  th, td { border-bottom: 1px solid #ddd; text-align: left; padding: .3rem .45rem; vertical-align: top; }
  .phase-ready { color: #146c2e; }
  .phase-dead { color: #b3261e; }
  .phase-not_started, .phase-starting { color: #9a6a00; }
  .sev-1 { color: #b3261e; }
  .sev-2 { color: #9a6a00; }
  h2 { font-size: 1rem; margin: 1.1rem 0 .4rem; }
  .diag li { margin-bottom: .25rem; font-size: .85rem; }
  .empty { color: #146c2e; font-size: .85rem; }
  .where { color: #666; font-size: .78rem; }
</style>
</head>
<body>
<h1>LSP sessions + diagnostics</h1>
<div class="sub" id="sub">Loading board…</div>
<div class="chips" id="chips"></div>
<table>
  <thead><tr><th>Server</th><th>Phase</th><th>Alive</th><th>Expected</th><th>Actual</th><th>Open docs</th><th>Workspace</th></tr></thead>
  <tbody id="sessions"></tbody>
</table>
<h2>Diagnostics by file</h2>
<div id="diagnostics"></div>
<script type="application/json" id="board-data">__BOARD_PAYLOAD__</script>
<script>
"use strict";
function esc(s) {
  return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
    return {"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c];
  });
}
function render(payload) {
  var counts = payload.counts || {};
  document.getElementById("sub").textContent =
    (counts.sessions || 0) + " sessions · " + (counts.alive || 0) + " alive · " +
    (counts.dead || 0) + " dead · " + (counts.diagnostics || 0) +
    " diagnostics in " + (counts.files || 0) + " files";
  var chips = document.getElementById("chips");
  chips.innerHTML = "";
  ["sessions", "alive", "dead", "diagnostics", "files"].forEach(function (k) {
    var span = document.createElement("span");
    span.className = "chip";
    span.textContent = k + ": " + (counts[k] || 0);
    chips.appendChild(span);
  });
  var tbody = document.getElementById("sessions");
  tbody.innerHTML = "";
  (payload.sessions || []).forEach(function (s) {
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(s.server) + (s.kind ? ' <span class="where">' + esc(s.kind) + "</span>" : "") + "</td>" +
      '<td class="phase-' + esc(s.phase) + '">' + esc(s.phase) + "</td>" +
      "<td>" + (s.alive ? "yes" : "no") + "</td>" +
      "<td>" + esc(s.expected_version || "") + "</td>" +
      "<td>" + esc(s.actual_version || "") + "</td>" +
      "<td>" + (s.open_documents == null ? "" : esc(s.open_documents)) + "</td>" +
      "<td>" + esc(s.workspace || "") + "</td>";
    tbody.appendChild(tr);
  });
  var box = document.getElementById("diagnostics");
  var diags = payload.diagnostics || [];
  if (!diags.length) {
    box.innerHTML = '<div class="empty">No diagnostics in any live session.</div>';
  } else {
    var byFile = {};
    diags.forEach(function (d) { (byFile[d.uri] = byFile[d.uri] || []).push(d); });
    box.innerHTML = "";
    Object.keys(byFile).sort().forEach(function (uri) {
      var h = document.createElement("h2");
      h.textContent = uri + " (" + byFile[uri].length + ")";
      box.appendChild(h);
      var ul = document.createElement("ul");
      ul.className = "diag";
      byFile[uri].forEach(function (d) {
        var li = document.createElement("li");
        var r = (d.range && d.range.start) || {};
        li.innerHTML =
          '<span class="sev-' + esc(d.severity) + '">sev ' + esc(d.severity) + "</span> " +
          esc(d.message) +
          ' <span class="where">' + esc(d.source || "") +
          (d.code ? " · " + esc(d.code) : "") +
          " · line " + esc((r.line || 0) + 1) +
          " · " + esc(d.channel || "") +
          " · " + esc(d.server || "") + "</span>";
        ul.appendChild(li);
      });
      box.appendChild(ul);
    });
  }
}
var initial = JSON.parse(document.getElementById("board-data").textContent);
render(initial);
// MCP Apps bridge (SEP-1865): when a host renders this page, it
// answers ui/initialize over postMessage; the app may then ask
// the host to re-run session_status / diagnostics for each live
// session and re-render from the fresh results. If no host
// answers, the embedded snapshot above stands — degradation is
// the default.
(function () {
  if (window.parent === window) return;
  var nextId = 1;
  var pending = {};
  window.addEventListener("message", function (ev) {
    var msg = ev.data;
    if (!msg || msg.jsonrpc !== "2.0") return;
    if (msg.id != null && pending[msg.id]) {
      var done = pending[msg.id];
      delete pending[msg.id];
      done(msg.result);
    } else if (msg.method === "ui/notifications/tool-result") {
      var content = (msg.params && msg.params.content) || [];
      for (var i = 0; i < content.length; i++) {
        if (content[i].type === "text") {
          try {
            var parsed = JSON.parse(content[i].text);
            if (parsed && parsed.diagnostics && parsed.server) {
              // A diagnostics result refreshes that server's slice.
              var kept = (initial.diagnostics || []).filter(function (d) {
                return d.server !== parsed.server;
              });
              parsed.diagnostics.forEach(function (d) { d.server = parsed.server; kept.push(d); });
              initial.diagnostics = kept;
              render(initial);
            }
          } catch (e) { /* keep the embedded snapshot */ }
        }
      }
    }
  });
  function send(method, params) {
    return new Promise(function (resolve) {
      var id = nextId++;
      pending[id] = resolve;
      window.parent.postMessage({jsonrpc: "2.0", id: id, method: method, params: params}, "*");
    });
  }
  send("ui/initialize", {
    protocolVersion: "2026-01-26",
    appInfo: {name: "theodolite-session-board", version: "1"},
    appCapabilities: {}
  }).then(function () {
    var live = (initial.sessions || []).filter(function (s) { return s.workspace && s.phase !== "not_started"; });
    return Promise.all(live.map(function (s) {
      return send("tools/call", {name: "diagnostics", arguments: {workspace: s.workspace, server: s.server}});
    }));
  }).then(function (results) {
    (results || []).forEach(function (result) {
      var content = (result && result.content) || [];
      for (var i = 0; i < content.length; i++) {
        if (content[i].type === "text") {
          try {
            var parsed = JSON.parse(content[i].text);
            if (parsed && parsed.diagnostics && parsed.server) {
              var kept = (initial.diagnostics || []).filter(function (d) { return d.server !== parsed.server; });
              parsed.diagnostics.forEach(function (d) { d.server = parsed.server; kept.push(d); });
              initial.diagnostics = kept;
            }
          } catch (e) { /* keep the embedded snapshot */ }
        }
      }
    });
    render(initial);
  }).catch(function () { /* embedded snapshot stands */ });
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_cannot_close_the_script_block() {
        let payload = json!({"x": "</script><script>alert(1)</script>"});
        let page = embed_payload(&payload);
        // The only literal closing script tags are the template's own two.
        assert_eq!(page.matches("</script>").count(), 2);
        assert!(page.contains("\\u003c/script>"));
    }

    #[test]
    fn board_resource_carries_the_apps_shape() {
        let resource = board_resource();
        assert_eq!(resource.uri, BOARD_URI);
        assert_eq!(resource.mime_type.as_deref(), Some(APP_MIME_TYPE));
        let meta = resource.meta.expect("resource _meta");
        let ui = meta.get("ui").expect("ui object");
        assert_eq!(ui["csp"]["connectDomains"], json!([]));
        assert_eq!(ui["csp"]["resourceDomains"], json!([]));
        assert_eq!(ui["csp"]["frameDomains"], json!([]));
        assert_eq!(ui["csp"]["baseUriDomains"], json!([]));
        assert_eq!(ui["permissions"], json!({}));
    }

    #[test]
    fn extension_settings_name_the_apps_mime_type() {
        let settings = extension_settings();
        assert_eq!(settings["mimeTypes"], json!([APP_MIME_TYPE]));
    }
}
