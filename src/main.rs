use floodlens_core::{
    ahp_weights, classify_susceptibility, inspect_rasters, mask_rasters, prepare_rasters,
    weighted_overlay,
};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

fn main() {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();

    let request_line = match lines.next() {
        Some(Ok(line)) => line,
        Some(Err(error)) => {
            eprintln!("Failed to read request: {error}");
            std::process::exit(1);
        }
        None => {
            eprintln!("No request received.");
            std::process::exit(1);
        }
    };

    let request: Value = match serde_json::from_str(&request_line) {
        Ok(value) => value,
        Err(error) => {
            println!(
                "{}",
                json!({
                    "error": format!("Invalid JSON request: {error}")
                })
            );
            return;
        }
    };

    let kind = request["kind"].as_str().unwrap_or("");
    let id = request["id"].as_str().unwrap_or("");

    if kind == "command" && id == "inspect_rasters" {
        let path_a = match request["params"]["raster_a"].as_str() {
            Some(path) if !path.is_empty() => path,
            _ => {
                println!(
                    "{}",
                    json!({
                        "error": {
                            "code": "invalid_request",
                            "message": "inspect_rasters requires a non-empty params.raster_a string."
                        }
                    })
                );
                return;
            }
        };
        let path_b = match request["params"]["raster_b"].as_str() {
            Some(path) if !path.is_empty() => path,
            _ => {
                println!(
                    "{}",
                    json!({
                        "error": {
                            "code": "invalid_request",
                            "message": "inspect_rasters requires a non-empty params.raster_b string."
                        }
                    })
                );
                return;
            }
        };
        println!("{}", json!({ "ok": inspect_rasters(path_a, path_b) }));
        return;
    }

    if kind == "command" && id == "prepare_rasters" {
        match prepare_rasters(&request["params"]) {
            Ok(report) => println!("{}", json!({ "ok": report })),
            Err(error) => println!("{}", json!({ "error": error })),
        }
        return;
    }

    if kind == "command" && id == "mask_rasters" {
        match mask_rasters(&request["params"]) {
            Ok(report) => println!("{}", json!({ "ok": report })),
            Err(error) => println!("{}", json!({ "error": error })),
        }
        return;
    }

    if kind == "command" && id == "ahp_weights" {
        match ahp_weights(&request["params"]) {
            Ok(report) => println!("{}", json!({ "ok": report })),
            Err(error) => println!("{}", json!({ "error": error })),
        }
        return;
    }

    if kind == "command" && id == "weighted_overlay" {
        match weighted_overlay(&request["params"]) {
            Ok(report) => println!("{}", json!({ "ok": report })),
            Err(error) => println!("{}", json!({ "error": error })),
        }
        return;
    }

    if kind == "command" && id == "classify_susceptibility" {
        match classify_susceptibility(&request["params"]) {
            Ok(report) => println!("{}", json!({ "ok": report })),
            Err(error) => println!("{}", json!({ "error": error })),
        }
        return;
    }

    if kind != "command" || id != "status" {
        println!(
            "{}",
            json!({
                "error": format!(
                    "Unsupported FloodLens request: kind={kind}, id={id}"
                )
            })
        );
        return;
    }

    // Ask RustGIS to display a visible status-bar notification.
    println!(
        "{}",
        json!({
            "call": {
                "op": "host.notify",
                "params": {
                    "text": "FloodLens is running successfully!"
                }
            }
        })
    );

    if let Err(error) = io::stdout().flush() {
        eprintln!("Failed to flush notification request: {error}");
        std::process::exit(1);
    }

    // RustGIS replies to the host request on stdin.
    let host_reply = match lines.next() {
        Some(Ok(line)) => line,
        Some(Err(error)) => {
            println!(
                "{}",
                json!({
                    "error": format!("Failed to read host reply: {error}")
                })
            );
            return;
        }
        None => {
            println!(
                "{}",
                json!({
                    "error": "RustGIS did not reply to the notification request."
                })
            );
            return;
        }
    };

    let reply: Value = match serde_json::from_str(&host_reply) {
        Ok(value) => value,
        Err(error) => {
            println!(
                "{}",
                json!({
                    "error": format!("Invalid host reply: {error}")
                })
            );
            return;
        }
    };

    if let Some(error) = reply.get("error") {
        println!(
            "{}",
            json!({
                "error": format!("RustGIS notification failed: {error}")
            })
        );
        return;
    }

    println!(
        "{}",
        json!({
            "ok": {
                "message": "FloodLens is running.",
                "version": env!("CARGO_PKG_VERSION")
            }
        })
    );
}
