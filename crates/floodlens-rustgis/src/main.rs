//! RustGIS process-plugin adapter for `floodlens_core`.
//!
//! RustGIS starts this program once per tool run and speaks the JSON-line protocol described
//! in RustGIS `docs/plugins.md` ("Process plugins › The protocol"): one request line on
//! standard input, then `{"progress": …}` / `{"log": …}` lines and a final `{"ok": value}` or
//! `{"error": "text"}` on standard output. Tools can't make host requests, so this program
//! never writes `{"call": …}`.

mod text;
mod tools;

use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

fn main() {
    let reply = match read_request() {
        Ok(request) => handle(&request),
        Err(error) => Err(error),
    };
    let line = match reply {
        Ok(value) => json!({ "ok": value }),
        Err(message) => json!({ "error": message }),
    };
    emit(&line);
}

fn read_request() -> Result<Value, String> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| format!("FloodLens could not read the request: {error}"))?;
    if line.trim().is_empty() {
        return Err("FloodLens received no request.".into());
    }
    serde_json::from_str(&line).map_err(|error| format!("FloodLens received invalid JSON: {error}"))
}

/// Dispatches one request. Public to the crate so the tests can drive it without a process.
pub(crate) fn handle(request: &Value) -> Result<Value, String> {
    let kind = request["kind"].as_str().unwrap_or_default();
    let id = request["id"].as_str().unwrap_or_default();
    if kind != "tool" {
        return Err(format!(
            "FloodLens has no {kind} '{id}'; it provides geoprocessing tools only."
        ));
    }
    let params = &request["params"];
    let layers = &request["layers"];
    match id {
        "inspect-rasters" => tools::inspect(params),
        "prepare-rasters" => tools::prepare(params),
        "mask-rasters" => tools::mask(params, layers),
        "ahp-weights" => tools::ahp(params),
        "weighted-overlay" => tools::overlay(params),
        "classify-susceptibility" => tools::classify(params),
        other => Err(format!("FloodLens has no tool '{other}'.")),
    }
}

/// Writes one protocol line and flushes it, so RustGIS shows progress while the tool runs.
pub(crate) fn emit(line: &Value) {
    let mut out = io::stdout().lock();
    // A closed pipe means RustGIS stopped the run; there is no one left to tell.
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Reports what the tool is doing now (shown while it runs, not kept in its messages).
pub(crate) fn progress(text: &str) {
    if cfg!(test) {
        return;
    }
    emit(&json!({ "progress": text }));
}
