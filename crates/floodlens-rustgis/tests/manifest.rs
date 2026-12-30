//! Checks `plugin/plugin.json` against what RustGIS requires (docs/plugins.md) and against the
//! tools this adapter serves. Phase 8A Finding 10 was a manifest pointing at a file the package
//! didn't contain; `scripts/package.py` keeps only the `run` entries whose binary it packaged.

use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;

fn manifest() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugin/plugin.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn is_id(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[test]
fn manifest_is_a_process_plugin_with_file_permission() {
    let m = manifest();
    assert!(is_id(m["id"].as_str().unwrap()));
    assert_eq!(m["runtime"], "process");
    assert!(
        m.get("entry").is_none(),
        "process plugins use run, not entry"
    );
    assert_eq!(m["permissions"], serde_json::json!(["files"]));
    assert_eq!(
        m["version"],
        env!("CARGO_PKG_VERSION"),
        "manifest and crate versions must match"
    );
    for platform in ["windows", "linux", "macos"] {
        let entry = m["run"][platform][0].as_str().unwrap();
        assert!(
            entry.starts_with(&format!("bin/{platform}/floodlens")),
            "{entry}"
        );
    }
    assert!(
        m["run"].get("default").is_none(),
        "every platform is named; no default fallback"
    );
}

#[test]
fn tools_match_the_adapter_and_follow_parameter_rules() {
    let m = manifest();
    let tools = m["tools"].as_array().unwrap();
    let ids: Vec<&str> = tools.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "inspect-rasters",
            "prepare-rasters",
            "mask-rasters",
            "ahp-weights",
            "weighted-overlay",
            "classify-susceptibility"
        ]
    );
    let kinds: HashSet<&str> = [
        "layer",
        "vectorLayer",
        "polygonLayer",
        "pointLayer",
        "lineLayer",
        "field",
        "numericField",
        "number",
        "text",
        "choice",
        "bool",
        "file",
        "folder",
    ]
    .into_iter()
    .collect();
    for tool in tools {
        assert!(is_id(tool["id"].as_str().unwrap()));
        assert_eq!(tool["toolbox"], "FloodLens");
        let params = tool["params"].as_array().unwrap();
        assert!(params.len() <= 64);
        let mut names = HashSet::new();
        for p in params {
            let name = p["name"].as_str().unwrap();
            assert!(names.insert(name), "duplicate parameter {name}");
            assert!(name.starts_with(|c: char| c.is_ascii_lowercase()));
            assert!(
                name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{name}"
            );
            let kind = p["kind"].as_str().unwrap();
            assert!(kinds.contains(kind), "{name}: unknown kind {kind}");
            if kind == "choice" {
                let choices = p["choices"].as_array().unwrap();
                assert!((1..=64).contains(&choices.len()));
                if let Some(default) = p.get("default") {
                    assert!(choices.contains(default), "{name}: default not a choice");
                }
            }
            if let Some(ext) = p["extensions"].as_array() {
                assert!(ext.len() <= 16);
                assert!(ext.iter().all(|e| {
                    e.as_str()
                        .unwrap()
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric())
                }));
            }
        }
    }
}
