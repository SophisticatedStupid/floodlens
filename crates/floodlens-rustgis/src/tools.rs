//! Maps each RustGIS tool's flat parameters onto a `floodlens_core` request, and its report
//! onto tables and messages, the only results a RustGIS tool can return. Raster outputs are
//! GeoTIFF files written where the user chose; the messages name them.

use crate::{progress, text};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// How many raster slots the batch tools offer (`input1` … `input8`).
pub const RASTER_SLOTS: usize = 8;

// ---------------------------------------------------------------------------------------------
// Parameter helpers
// ---------------------------------------------------------------------------------------------

fn s<'a>(p: &'a Value, key: &str) -> &'a str {
    p[key].as_str().map(str::trim).unwrap_or_default()
}

fn required<'a>(p: &'a Value, key: &str, label: &str) -> Result<&'a str, String> {
    let value = s(p, key);
    if value.is_empty() {
        Err(format!("{label} is required."))
    } else {
        Ok(value)
    }
}

/// A number parameter, which may arrive as a JSON number or as text.
fn num(p: &Value, key: &str, default: f64) -> Result<f64, String> {
    match &p[key] {
        Value::Null => Ok(default),
        Value::Number(n) => n.as_f64().ok_or_else(|| format!("{key} is not a number.")),
        Value::String(t) if t.trim().is_empty() => Ok(default),
        Value::String(t) => text::number(t),
        _ => Err(format!("{key} is not a number.")),
    }
}

fn flag(p: &Value, key: &str, default: bool) -> bool {
    match &p[key] {
        Value::Bool(b) => *b,
        Value::String(t) => matches!(t.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"),
        _ => default,
    }
}

/// The lower-case, space-free form of a choice, so `"Equal interval"` matches `equalinterval`.
fn choice(p: &Value, key: &str, default: &str) -> String {
    let value = s(p, key);
    let value = if value.is_empty() { default } else { value };
    value.to_ascii_lowercase().replace([' ', '_', '-'], "")
}

/// The filled raster slots `input1` … `input8`, in order.
fn raster_slots(p: &Value) -> Vec<PathBuf> {
    (1..=RASTER_SLOTS)
        .map(|i| s(p, &format!("input{i}")))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "raster".into())
}

/// `folder/<stem><suffix>.tif` for each input.
fn destinations(inputs: &[PathBuf], folder: &Path, suffix: &str) -> Vec<PathBuf> {
    inputs
        .iter()
        .map(|input| folder.join(format!("{}{suffix}.tif", stem(input))))
        .collect()
}

/// A `floodlens_core` error object as one line of text.
fn core_error(error: &Value) -> String {
    let message = error["message"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| error.to_string());
    let mut line = match error["code"].as_str() {
        Some(code) => format!("{message} ({code})"),
        None => message,
    };
    if let Some(cr) = error["ahp"]["consistency_ratio"].as_f64() {
        line.push_str(&format!(" Consistency ratio: {cr:.4}."));
    }
    if error["output_may_exist"] == true
        && let Some(path) = error["output"].as_str()
    {
        line.push_str(&format!(" A partial output may exist at {path}."));
    }
    line
}

// ---------------------------------------------------------------------------------------------
// Result helpers
// ---------------------------------------------------------------------------------------------

/// A table result: a FeatureCollection whose features have no geometry.
fn table(name: &str, rows: Vec<Map<String, Value>>) -> Value {
    let features: Vec<Value> = rows
        .into_iter()
        .map(|row| json!({"type": "Feature", "geometry": null, "properties": row}))
        .collect();
    json!({"name": name, "geojson": {"type": "FeatureCollection", "features": features}})
}

fn row(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn result(tables: Vec<Value>, messages: Vec<String>) -> Value {
    json!({"tables": tables, "messages": messages})
}

fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The operations table of `prepare_rasters` / `mask_rasters`; fails the run when any
/// operation failed, naming each failure and each output that was written.
fn batch_result(report: &Value, done: &str, title: &str, verb: &str) -> Result<Value, String> {
    let operations = report["operations"].as_array().cloned().unwrap_or_default();
    let mut rows = Vec::new();
    let mut written = Vec::new();
    let mut failures = Vec::new();
    for op in &operations {
        let ok = op["status"] == done;
        let input = display(&op["input"]);
        let output = display(&op["destination"]);
        let detail = if ok {
            let coverage = &op["processing_decisions"]["coverage"];
            if coverage.is_null() {
                String::new()
            } else {
                format!("AOI coverage: {}", display(coverage))
            }
        } else {
            core_error(&op["error"])
        };
        if ok {
            written.push(output.clone());
        } else {
            failures.push(format!("{input}: {detail}"));
        }
        rows.push(row(&[
            ("input", json!(input)),
            ("output", json!(output)),
            ("status", op["status"].clone()),
            ("detail", json!(detail)),
        ]));
    }
    if !failures.is_empty() {
        let mut message = format!(
            "{} of {} rasters failed: {}",
            failures.len(),
            operations.len(),
            failures.join("; ")
        );
        if !written.is_empty() {
            message.push_str(&format!(". Written: {}", written.join(", ")));
        }
        return Err(message);
    }
    let mut messages = vec![format!(
        "{verb} {} raster(s) to the reference grid.",
        written.len()
    )];
    messages.extend(written.iter().map(|path| format!("Wrote {path}")));
    Ok(result(vec![table(title, rows)], messages))
}

// ---------------------------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------------------------

pub fn inspect(p: &Value) -> Result<Value, String> {
    let a = required(p, "rasterA", "Raster A")?;
    let b = required(p, "rasterB", "Raster B")?;
    progress("Reading GeoTIFF metadata");
    let report = floodlens_core::inspect_rasters(a, b);
    let validation = &report["validation"];
    let checks = [
        ("files_readable", "Files readable"),
        ("crs_equivalence", "Same CRS"),
        ("spatial_overlap", "Footprints overlap"),
        ("identical_grid_alignment", "Identical grid"),
        (
            "preliminary_overlay_compatibility",
            "Ready for weighted overlay",
        ),
    ];
    let rows = checks
        .iter()
        .map(|(key, label)| {
            row(&[
                ("check", json!(label)),
                ("status", validation[key]["status"].clone()),
                ("detail", validation[key]["reason"].clone()),
            ])
        })
        .collect();
    let status = |key: &str| display(&validation[key]["status"]);
    let summary = format!(
        "{} vs {}: CRS {}, overlap {}, grid {}, overlay-ready {}.",
        stem(Path::new(a)),
        stem(Path::new(b)),
        status("crs_equivalence"),
        status("spatial_overlap"),
        status("identical_grid_alignment"),
        status("preliminary_overlay_compatibility"),
    );
    Ok(result(
        vec![table("FloodLens raster compatibility", rows)],
        vec![summary],
    ))
}

pub fn prepare(p: &Value) -> Result<Value, String> {
    let reference = required(p, "reference", "Reference raster")?;
    let inputs = raster_slots(p);
    if inputs.is_empty() {
        return Err("Choose at least one raster to align (Raster 1).".into());
    }
    let folder = PathBuf::from(required(p, "outputFolder", "Output folder")?);
    let suffix = s(p, "suffix");
    let suffix = if suffix.is_empty() {
        "_aligned"
    } else {
        suffix
    };
    let data_kind = match choice(p, "dataKind", "continuous").as_str() {
        "categorical" => "categorical",
        _ => "continuous",
    };
    let resampling = match choice(
        p,
        "resampling",
        if data_kind == "categorical" {
            "nearest"
        } else {
            "bilinear"
        },
    )
    .as_str()
    {
        "nearest" => "nearest",
        "bilinear" => "bilinear",
        other => {
            return Err(format!(
                "Unknown resampling '{other}'; use Nearest or Bilinear."
            ));
        }
    };
    if data_kind == "categorical" && resampling == "bilinear" {
        return Err(
            "Categorical rasters must use Nearest resampling: Bilinear would invent class values."
                .into(),
        );
    }
    let operations: Vec<Value> = inputs
        .iter()
        .zip(destinations(&inputs, &folder, suffix))
        .map(|(input, destination)| {
            json!({"path": input, "destination": destination, "data_kind": data_kind, "resampling": resampling})
        })
        .collect();
    progress(&format!(
        "Aligning {} raster(s) to the reference grid",
        operations.len()
    ));
    let report = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "extent_policy": "reference_grid",
        "overwrite": flag(p, "overwrite", false),
        "inputs": operations,
    }))
    .map_err(|e| core_error(&e))?;
    batch_result(&report, "prepared", "FloodLens prepared rasters", "Aligned")
}

pub fn mask(p: &Value, layers: &Value) -> Result<Value, String> {
    let reference = required(p, "reference", "Reference raster")?;
    let aoi_name = required(p, "aoi", "AOI layer")?;
    let collection = layers
        .get(aoi_name)
        .ok_or_else(|| format!("RustGIS did not send the AOI layer '{aoi_name}'."))?;
    let inputs = raster_slots(p);
    if inputs.is_empty() {
        return Err("Choose at least one raster to mask (Raster 1).".into());
    }
    let folder = PathBuf::from(required(p, "outputFolder", "Output folder")?);
    let suffix = s(p, "suffix");
    let suffix = if suffix.is_empty() { "_masked" } else { suffix };

    // The AOI parameter asks for the layer's own CRS. RustGIS names it in a `crs` member,
    // except for longitude/latitude (WGS 84), which it sends without one.
    let crs_name = collection["crs"]["properties"]["name"]
        .as_str()
        .unwrap_or_default();
    if crs_name.eq_ignore_ascii_case("engineering") {
        return Err("The AOI layer is a local engineering drawing with no place on the globe; it can't mask a georeferenced raster.".into());
    }
    let mut aoi = json!({"feature_policy": "all", "format": "geojson"});
    if crs_name.is_empty() {
        aoi["crs_epsg"] = json!(4326);
    }
    let aoi_file = TempFile::new("aoi", "geojson");
    std::fs::write(&aoi_file.0, collection.to_string())
        .map_err(|error| format!("FloodLens could not stage the AOI layer: {error}"))?;
    aoi["path"] = json!(aoi_file.0);

    let operations: Vec<Value> = inputs
        .iter()
        .zip(destinations(&inputs, &folder, suffix))
        .map(|(input, destination)| json!({"path": input, "destination": destination}))
        .collect();
    progress(&format!(
        "Masking {} raster(s) by '{aoi_name}'",
        operations.len()
    ));
    let report = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "cell_selection": "center",
        "overwrite": flag(p, "overwrite", false),
        "aoi": aoi,
        "inputs": operations,
    }))
    .map_err(|e| {
        let mut message = core_error(&e);
        if e["code"] == "aoi_crs_mismatch" {
            message.push_str(" Reproject the AOI layer to the raster's CRS first.");
        }
        message
    })?;
    batch_result(&report, "masked", "FloodLens masked rasters", "Masked")
}

/// The `floodlens_core` AHP request for these criterion names and matrix text.
fn ahp_request(names: &[String], matrix_text: &str, policy: &str) -> Result<Value, String> {
    let matrix = text::matrix(matrix_text)?;
    if matrix.len() != names.len() {
        return Err(format!(
            "The matrix is {0} × {0} but there are {1} criteria; it needs one row and column per criterion, in order.",
            matrix.len(),
            names.len()
        ));
    }
    let criteria: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(i, name)| json!({"id": format!("c{}", i + 1), "display_name": name, "matrix_position": i}))
        .collect();
    Ok(json!({
        "criteria": criteria,
        "matrix": matrix,
        "consistency_policy": policy,
        // Consistency is undefined, not violated, for one or two criteria (Saaty's RI is 0).
        "allow_undefined_consistency": names.len() <= 2,
    }))
}

fn policy(p: &Value) -> &'static str {
    if choice(p, "consistency", "reject") == "warn" {
        "warn"
    } else {
        "reject"
    }
}

fn ahp_messages(report: &Value) -> Vec<String> {
    let f = |key: &str| {
        report[key]
            .as_f64()
            .map_or_else(|| "undefined".to_string(), |v| format!("{v:.4}"))
    };
    let mut messages = vec![format!(
        "AHP (Saaty 1980): λmax {}, CI {}, CR {} ({}; guideline CR < 0.10).",
        f("lambda_max"),
        f("consistency_index"),
        f("consistency_ratio"),
        display(&report["consistency_status"]),
    )];
    if report["consistency_ratio"]
        .as_f64()
        .is_some_and(|cr| cr >= 0.10)
    {
        messages.push(
            "Warning: the matrix is inconsistent (CR ≥ 0.10); review the pairwise judgements."
                .into(),
        );
    }
    messages
}

pub fn ahp(p: &Value) -> Result<Value, String> {
    let names = text::names(required(p, "criteria", "Criteria")?);
    let request = ahp_request(&names, required(p, "matrix", "Pairwise matrix")?, policy(p))?;
    let report = floodlens_core::ahp_weights(&request).map_err(|e| core_error(&e))?;
    let mut weights: Vec<(String, f64)> = report["weights"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            (
                display(&w["display_name"]),
                w["weight"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    let mut ranked = weights.clone();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rows = weights
        .drain(..)
        .map(|(name, weight)| {
            let rank = ranked
                .iter()
                .position(|(n, _)| *n == name)
                .map_or(0, |r| r + 1);
            row(&[
                ("criterion", json!(name)),
                ("weight", json!(weight)),
                ("rank", json!(rank)),
            ])
        })
        .collect();
    Ok(result(
        vec![table("FloodLens AHP weights", rows)],
        ahp_messages(&report),
    ))
}

pub fn overlay(p: &Value) -> Result<Value, String> {
    let reference = required(p, "reference", "Reference raster")?;
    let rasters = raster_slots(p);
    if rasters.is_empty() {
        return Err("Choose at least one criterion raster (Raster 1).".into());
    }
    let mut names = text::names(s(p, "names"));
    if names.is_empty() {
        names = rasters.iter().map(|r| stem(r)).collect();
    } else if names.len() != rasters.len() {
        return Err(format!(
            "There are {} names for {} rasters; give one name per raster, or none.",
            names.len(),
            rasters.len()
        ));
    }
    let rules = text::rules(
        required(p, "standardization", "Standardization rules")?,
        rasters.len(),
    )?;
    let ahp = ahp_request(&names, required(p, "matrix", "Pairwise matrix")?, policy(p))?;
    let output = required(p, "output", "Output raster")?;
    let output_nodata = num(p, "outputNodata", -9999.0)?;
    let criteria: Vec<Value> = rasters
        .iter()
        .zip(&names)
        .zip(rules)
        .enumerate()
        .map(|(i, ((raster, name), rule))| {
            json!({"id": format!("c{}", i + 1), "display_name": name, "raster_path": raster, "matrix_position": i, "standardization": rule})
        })
        .collect();
    progress(&format!("Overlaying {} criteria", criteria.len()));
    let report = floodlens_core::weighted_overlay(&json!({
        "reference_path": reference,
        "output_path": output,
        "overwrite": flag(p, "overwrite", false),
        "nodata_policy": "all_required",
        "output_nodata": output_nodata,
        "criteria": criteria,
        "ahp": ahp,
    }))
    .map_err(|e| core_error(&e))?;
    let rows = report["ahp"]["weights"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            row(&[
                ("criterion", w["display_name"].clone()),
                ("weight", w["weight"].clone()),
            ])
        })
        .collect();
    let summary = &report["processing_summary"];
    let mut messages = ahp_messages(&report["ahp"]);
    messages.push(format!(
        "Susceptibility index: {} valid cells, {} NoData cells, range {} to {}.",
        display(&summary["valid_cells"]),
        display(&summary["nodata_cells"]),
        display(&summary["minimum"]),
        display(&summary["maximum"]),
    ));
    messages.push(format!("Wrote {output}"));
    Ok(result(
        vec![table("FloodLens overlay weights", rows)],
        messages,
    ))
}

pub fn classify(p: &Value) -> Result<Value, String> {
    let input = required(p, "input", "Susceptibility index raster")?;
    let output = required(p, "output", "Output classified raster")?;
    let report_path = match s(p, "report") {
        "" => Path::new(output).with_extension("json"),
        path => PathBuf::from(path),
    };
    let method = match choice(p, "method", "quantile").as_str() {
        "quantile" => "quantile",
        "equalinterval" => "equal_interval",
        "explicitthresholds" | "thresholds" => "explicit_thresholds",
        other => return Err(format!("Unknown classification method '{other}'.")),
    };
    let mut request = json!({
        "input_path": input,
        "output_path": output,
        "report_path": report_path,
        "overwrite": flag(p, "overwrite", false),
        "method": method,
    });
    if method == "explicit_thresholds" {
        let thresholds = text::numbers(required(p, "thresholds", "Thresholds")?)?;
        request["thresholds"] = json!(thresholds);
    } else {
        let classes = num(p, "classes", 5.0)?;
        if classes < 1.0 || classes.fract() != 0.0 || classes > 255.0 {
            return Err("Number of classes must be a whole number from 1 to 255.".into());
        }
        request["class_count"] = json!(classes as u64);
    }
    let labels = text::names(s(p, "labels"));
    if !labels.is_empty() {
        request["class_labels"] = json!(labels);
    }
    progress("Classifying the susceptibility index");
    let report = floodlens_core::classify_susceptibility(&request).map_err(|e| core_error(&e))?;
    let rows = report["classification"]["ranges"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            row(&[
                ("class", r["class"].clone()),
                ("label", r["label"].clone()),
                ("lower", r["lower_inclusive"].clone()),
                ("upper", r["upper"].clone()),
                ("cells", r["cell_count"].clone()),
            ])
        })
        .collect();
    let mut messages = vec![format!(
        "{} classes by {}; thresholds belong to the higher class.",
        display(&report["classification"]["generated_class_count"]),
        method.replace('_', " "),
    )];
    if let Some(empty) = report["classification"]["empty_classes"]
        .as_array()
        .filter(|e| !e.is_empty())
    {
        messages.push(format!(
            "Empty classes: {}.",
            empty.iter().map(display).collect::<Vec<_>>().join(", ")
        ));
    }
    messages.push(
        "Classes partition a susceptibility index; they are not a calibrated flood probability."
            .into(),
    );
    messages.push(format!("Wrote {output}"));
    messages.push(format!("Wrote {}", report_path.display()));
    Ok(result(
        vec![table("FloodLens susceptibility classes", rows)],
        messages,
    ))
}

/// A file in the temporary folder, removed when dropped.
struct TempFile(PathBuf);

impl TempFile {
    fn new(label: &str, extension: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        TempFile(std::env::temp_dir().join(format!(
            "floodlens-{label}-{}-{nanos}.{extension}",
            std::process::id()
        )))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle;

    #[test]
    fn errors_are_plain_text() {
        let e = core_error(&json!({"code": "destination_exists", "message": "It exists."}));
        assert_eq!(e, "It exists. (destination_exists)");
    }

    #[test]
    fn ahp_tool_returns_weights_table() {
        let out = ahp(&json!({"criteria": "Slope, Rainfall, Distance", "matrix": "1 3 5; 1/3 1 3; 1/5 1/3 1"})).unwrap();
        let features = out["tables"][0]["geojson"]["features"].as_array().unwrap();
        assert_eq!(features.len(), 3);
        assert_eq!(features[0]["properties"]["criterion"], "Slope");
        assert_eq!(features[0]["properties"]["rank"], 1);
        let sum: f64 = features
            .iter()
            .map(|f| f["properties"]["weight"].as_f64().unwrap())
            .sum();
        assert!((sum - 1.0).abs() < 1e-9);
        assert!(features[0]["geometry"].is_null());
    }

    #[test]
    fn ahp_tool_rejects_inconsistent_matrix_by_default() {
        let p = json!({"criteria": "a,b,c", "matrix": "1 9 1/9; 1/9 1 9; 9 1/9 1"});
        assert!(ahp(&p).unwrap_err().contains("inconsistent_matrix"));
        let mut warn = p.clone();
        warn["consistency"] = json!("Warn");
        let out = ahp(&warn).unwrap();
        assert!(
            out["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m.as_str().unwrap().contains("inconsistent"))
        );
    }

    #[test]
    fn ahp_tool_checks_matrix_size() {
        let e = ahp(&json!({"criteria": "a,b,c", "matrix": "1 2; 1/2 1"})).unwrap_err();
        assert!(e.contains("one row and column per criterion"), "{e}");
    }

    #[test]
    fn only_tools_are_served() {
        let e = handle(&json!({"abi": 1, "kind": "command", "id": "status", "params": {}}))
            .unwrap_err();
        assert!(e.contains("tools only"));
        let e = handle(&json!({"abi": 1, "kind": "tool", "id": "nope", "params": {}})).unwrap_err();
        assert!(e.contains("no tool 'nope'"));
    }

    #[test]
    fn categorical_bilinear_is_refused() {
        let p = json!({"reference": "r.tif", "input1": "a.tif", "outputFolder": ".", "dataKind": "Categorical", "resampling": "Bilinear"});
        assert!(prepare(&p).unwrap_err().contains("Nearest"));
    }

    #[test]
    fn destinations_use_suffix_in_folder() {
        let d = destinations(
            &[PathBuf::from("x/slope.tif")],
            Path::new("out"),
            "_aligned",
        );
        assert_eq!(d[0], Path::new("out").join("slope_aligned.tif"));
    }
}
