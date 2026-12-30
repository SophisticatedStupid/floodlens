use geotiff_reader::GeoTiffFile;
use geotiff_reader::transform::GeoTransform;
use geotiff_writer::{CrsInfo, GeoTiffBuilder, HorizontalCrs};
use ndarray::Array2;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn crs4326() -> CrsInfo {
    CrsInfo {
        model_type: 2,
        raster_type: 1,
        horizontal: Some(HorizontalCrs {
            projected_epsg: None,
            geodetic_epsg: Some(4326),
            projection_citation: None,
            geodetic_citation: None,
        }),
        vertical: None,
    }
}

fn grid_transform() -> GeoTransform {
    GeoTransform {
        origin_x: 0.0,
        pixel_width: 1.0,
        skew_x: 0.0,
        origin_y: 4.0,
        skew_y: 0.0,
        pixel_height: -1.0,
    }
}

fn write_f32(path: &Path, values: &[f32], nodata: Option<&str>) {
    let array = Array2::from_shape_vec((4, 4), values.to_vec()).unwrap();
    let mut builder = GeoTiffBuilder::new(4, 4)
        .crs(crs4326())
        .transformation_matrix(grid_transform().to_transformation_matrix());
    if let Some(nodata) = nodata {
        builder = builder.nodata(nodata);
    }
    builder.write_2d(path, array.view()).unwrap();
}

fn band(path: &Path) -> Vec<f32> {
    GeoTiffFile::open(path)
        .unwrap()
        .read_band::<f32>(0)
        .unwrap()
        .iter()
        .copied()
        .collect()
}

fn aoi(dir: &Path) -> Value {
    let path = dir.join("aoi.geojson");
    fs::write(
        &path,
        r#"{"type":"Polygon","coordinates":[[[0,0],[2,0],[2,4],[0,4],[0,0]]]}"#,
    )
    .unwrap();
    json!({ "path": path, "format": "geojson", "crs_epsg": 4326, "feature_policy": "all" })
}

fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = if entry.path().is_file() {
                fs::read(entry.path()).unwrap()
            } else {
                Vec::new()
            };
            (name, bytes)
        })
        .collect()
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "floodlens-phase8b-f3-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_floodlens_core"))
}

fn run_in(dir: &Path, request: &Value) -> (std::process::Output, Value) {
    let mut child = Command::new(binary())
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        use std::io::Write;
        writeln!(stdin, "{}", serde_json::to_string(request).unwrap()).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let response = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or(Value::Null);
    (output, response)
}

#[test]
fn prepare_rejects_destination_equal_to_another_operations_input() {
    let dir = TempDir::new("prepare-cross-input");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": second, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    let error = result.expect_err("a destination that is a later input must be rejected");
    assert_eq!(error["code"], "destination_is_batch_input");
    assert_eq!(
        fs::read(&second).unwrap(),
        before,
        "input must be untouched"
    );
    assert_eq!(
        band(&second),
        (101..=116).map(|v| v as f32).collect::<Vec<_>>()
    );
    assert!(
        !third.exists(),
        "no output may be created after failed preflight"
    );
}

#[test]
fn prepare_rejects_duplicate_destinations() {
    let dir = TempDir::new("prepare-duplicate");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let shared = dir.path.join("shared.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": shared, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": shared, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    let error = result.expect_err("two operations writing one destination must be rejected");
    assert_eq!(error["code"], "duplicate_destination");
    assert!(
        !shared.exists(),
        "no output may be created after failed preflight"
    );
}

#[test]
fn prepare_rejects_destination_equal_to_reference() {
    let dir = TempDir::new("prepare-reference");
    let reference = dir.path.join("reference.tif");
    let source = dir.path.join("source.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &source,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&reference).unwrap();

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": source, "destination": reference, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    let error = result.expect_err("a destination that is the reference must be rejected");
    assert_eq!(error["code"], "destination_is_reference");
    assert_eq!(fs::read(&reference).unwrap(), before);
}

#[test]
fn prepare_rejects_existing_destination_without_overwrite() {
    let dir = TempDir::new("prepare-existing");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": false,
        "inputs": [
            { "path": first, "destination": second, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    let error = result.expect_err("an existing destination without overwrite must be rejected");
    assert_eq!(error["code"], "destination_exists");
    assert_eq!(fs::read(&second).unwrap(), before);
}

#[test]
fn prepare_rejects_destination_directory_with_overwrite() {
    let dir = TempDir::new("prepare-directory");
    let reference = dir.path.join("reference.tif");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("output-dir");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &source,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    fs::create_dir_all(&destination).unwrap();

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": source, "destination": destination, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    let error = result.expect_err("a directory destination must be rejected");
    assert_eq!(error["code"], "destination_is_directory");
    assert!(destination.is_dir());
}

#[test]
fn prepare_accepts_valid_batch_with_distinct_destinations() {
    let dir = TempDir::new("prepare-valid");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let first_out = dir.path.join("first-out.tif");
    let second_out = dir.path.join("second-out.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );

    let report = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": first_out, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": second_out, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }))
    .expect("a non-colliding batch must still be accepted");

    assert_eq!(report["status"], "success");
    assert_eq!(report["operations"][0]["status"], "prepared");
    assert_eq!(report["operations"][1]["status"], "prepared");
    assert_eq!(
        band(&first_out),
        (1..=16).map(|v| v as f32).collect::<Vec<_>>()
    );
    assert_eq!(
        band(&second_out),
        (101..=116).map(|v| v as f32).collect::<Vec<_>>()
    );
}

#[test]
fn prepare_failed_preflight_leaves_every_file_byte_identical() {
    let dir = TempDir::new("prepare-snapshot");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &third,
        &(201..=216).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = snapshot(&dir.path);

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": second, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "destination_is_batch_input");
    assert_eq!(
        snapshot(&dir.path),
        before,
        "failed preflight must not touch any file"
    );
}

#[test]
fn prepare_relative_and_absolute_paths_are_compared_by_identity() {
    let dir = TempDir::new("prepare-relative");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    // The child resolves relative paths against its working directory, so the
    // relative destination "second.tif" and the absolute second input are one file.
    let (output, response) = run_in(
        &dir.path,
        &json!({
            "kind": "command",
            "id": "prepare_rasters",
            "params": {
                "reference_path": reference,
                "overwrite": true,
                "inputs": [
                    { "path": "first.tif", "destination": "second.tif", "data_kind": "continuous", "resampling": "nearest" },
                    { "path": second, "destination": "third.tif", "data_kind": "continuous", "resampling": "nearest" }
                ]
            }
        }),
    );

    assert!(output.status.success());
    assert_eq!(response["error"]["code"], "destination_is_batch_input");
    assert_eq!(fs::read(&second).unwrap(), before);
    assert!(!dir.path.join("third.tif").exists());
}

#[cfg(windows)]
#[test]
fn prepare_case_only_destination_collision_is_rejected() {
    let dir = TempDir::new("prepare-case");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": dir.path.join("SECOND.TIF"), "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "destination_is_batch_input");
    assert_eq!(fs::read(&second).unwrap(), before);
    assert!(!third.exists());
}

#[cfg(windows)]
#[test]
fn prepare_rejects_destination_with_a_trailing_space_alias() {
    let dir = TempDir::new("prepare-trailing-space");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    // Win32 drops the trailing space, so this destination is second.tif.
    let mut aliased = second.clone().into_os_string();
    aliased.push(" ");
    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": PathBuf::from(aliased), "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "destination_is_batch_input");
    assert_eq!(fs::read(&second).unwrap(), before);
    assert!(!third.exists());
}

#[cfg(windows)]
#[test]
fn prepare_rejects_duplicate_destinations_differing_by_a_trailing_dot() {
    let dir = TempDir::new("prepare-trailing-dot");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let shared = dir.path.join("shared.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );

    let mut aliased = shared.clone().into_os_string();
    aliased.push(".");
    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": shared, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": PathBuf::from(aliased), "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "duplicate_destination");
    assert!(!dir.path.join("shared.tif").exists());
}

#[cfg(windows)]
#[test]
fn prepare_rejects_destination_escaping_through_a_missing_directory() {
    let dir = TempDir::new("prepare-escape");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    // Windows resolves `missing\..\second.tif` lexically to second.tif even
    // though `missing` does not exist.
    let result = floodlens_core::prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            {
                "path": first,
                "destination": dir.path.join("missing").join("..").join("second.tif"),
                "data_kind": "continuous",
                "resampling": "nearest"
            },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "destination_is_batch_input");
    assert_eq!(fs::read(&second).unwrap(), before);
    assert!(!third.exists());
}

#[test]
fn mask_rejects_destination_equal_to_another_operations_input() {
    let dir = TempDir::new("mask-cross-input");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&second).unwrap();

    let result = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "aoi": aoi(&dir.path),
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": second },
            { "path": second, "destination": third }
        ]
    }));

    let error = result.expect_err("a mask destination that is a later input must be rejected");
    assert_eq!(error["code"], "destination_is_batch_input");
    assert_eq!(fs::read(&second).unwrap(), before);
    assert!(!third.exists());
}

#[test]
fn mask_rejects_duplicate_destinations() {
    let dir = TempDir::new("mask-duplicate");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let shared = dir.path.join("shared.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );

    let result = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "aoi": aoi(&dir.path),
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": shared },
            { "path": second, "destination": shared }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "duplicate_destination");
    assert!(!shared.exists());
}

#[test]
fn mask_rejects_destination_equal_to_reference() {
    let dir = TempDir::new("mask-reference");
    let reference = dir.path.join("reference.tif");
    let source = dir.path.join("source.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &source,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let before = fs::read(&reference).unwrap();

    let result = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "aoi": aoi(&dir.path),
        "overwrite": true,
        "inputs": [{ "path": source, "destination": reference }]
    }));

    assert_eq!(
        result.unwrap_err()["code"],
        "destination_is_source_or_reference"
    );
    assert_eq!(fs::read(&reference).unwrap(), before);
}

#[test]
fn mask_accepts_valid_batch_with_distinct_destinations() {
    let dir = TempDir::new("mask-valid");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let first_out = dir.path.join("first-out.tif");
    let second_out = dir.path.join("second-out.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );

    let report = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "aoi": aoi(&dir.path),
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": first_out },
            { "path": second, "destination": second_out }
        ]
    }))
    .expect("a non-colliding mask batch must still be accepted");

    assert_eq!(report["status"], "success");
    assert_eq!(report["operations"][0]["status"], "masked");
    assert_eq!(report["operations"][1]["status"], "masked");
    // Left half selected; right half becomes NoData.
    let first_values = band(&first_out);
    assert_eq!(first_values[0], 1.0);
    assert_eq!(first_values[2], -9999.0);
    let second_values = band(&second_out);
    assert_eq!(second_values[0], 101.0);
    assert_eq!(second_values[2], -9999.0);
}

#[test]
fn mask_failed_preflight_leaves_every_file_byte_identical() {
    let dir = TempDir::new("mask-snapshot");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    write_f32(&reference, &[0.0; 16], None);
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    write_f32(
        &third,
        &(201..=216).map(|v| v as f32).collect::<Vec<_>>(),
        Some("-9999"),
    );
    let aoi_value = aoi(&dir.path);
    let before = snapshot(&dir.path);

    let result = floodlens_core::mask_rasters(&json!({
        "reference_path": reference,
        "aoi": aoi_value,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": second },
            { "path": second, "destination": third }
        ]
    }));

    assert_eq!(result.unwrap_err()["code"], "destination_is_batch_input");
    assert_eq!(
        snapshot(&dir.path),
        before,
        "failed preflight must not touch any file"
    );
}
