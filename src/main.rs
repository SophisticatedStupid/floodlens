
use serde_json::{json, Value};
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
            println!("{}", json!({
                "error": format!("Invalid JSON request: {error}")
            }));
            return;
        }
    };

    let kind = request["kind"].as_str().unwrap_or("");
    let id = request["id"].as_str().unwrap_or("");

    if kind != "command" || id != "status" {
        println!("{}", json!({
            "error": format!(
                "Unsupported FloodLens request: kind={kind}, id={id}"
            )
        }));
        return;
    }

    // Ask RustGIS to display a visible status-bar notification.
    println!("{}", json!({
        "call": {
            "op": "host.notify",
            "params": {
                "text": "FloodLens is running successfully!"
            }
        }
    }));

    if let Err(error) = io::stdout().flush() {
        eprintln!("Failed to flush notification request: {error}");
        std::process::exit(1);
    }

    // RustGIS replies to the host request on stdin.
    let host_reply = match lines.next() {
        Some(Ok(line)) => line,
        Some(Err(error)) => {
            println!("{}", json!({
                "error": format!("Failed to read host reply: {error}")
            }));
            return;
        }
        None => {
            println!("{}", json!({
                "error": "RustGIS did not reply to the notification request."
            }));
            return;
        }
    };

    let reply: Value = match serde_json::from_str(&host_reply) {
        Ok(value) => value,
        Err(error) => {
            println!("{}", json!({
                "error": format!("Invalid host reply: {error}")
            }));
            return;
        }
    };

    if let Some(error) = reply.get("error") {
        println!("{}", json!({
            "error": format!("RustGIS notification failed: {error}")
        }));
        return;
    }

    println!("{}", json!({
        "ok": {
            "message": "FloodLens is running.",
            "version": env!("CARGO_PKG_VERSION")
        }
    }));
}
