//! Phase 8A adversarial audit harness (audit-only; production code is untouched).
//!
//! Each test records the *current observed* behaviour of commit 073e633. Where the
//! observed behaviour is a defect, the test asserts the defective pattern and also
//! asserts that the correct/expected result does not hold, so the evidence is explicit
//! and a future repair will make the audit test fail (a deliberate tripwire).
//!
//! Run with:
//!   cargo test --test phase8a_adversarial -- --nocapture --test-threads=1

use floodlens_core::{
    ahp_weights, classify_susceptibility, inspect_rasters, mask_rasters, prepare_rasters,
    weighted_overlay,
};
use geotiff_reader::GeoTiffFile;
use geotiff_reader::transform::GeoTransform;
use geotiff_writer::{CrsInfo, GeoTiffBuilder, HorizontalCrs};
use ndarray::Array2;
use serde_json::{Value, json};
use shapefile::dbase::{Record, TableWriterBuilder};
use shapefile::{Point as ShpPoint, Polygon as ShpPolygon, PolygonRing, Writer};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NODATA_F32: f32 = -9999.0;

// ---------------------------------------------------------------------------
// harness
// ---------------------------------------------------------------------------

struct AuditDir {
    path: PathBuf,
}

impl AuditDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "floodlens-phase8a-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for AuditDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug)]
struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
    timed_out: bool,
}

impl Run {
    fn lines(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
            .collect()
    }

    fn first(&self) -> Value {
        self.lines().into_iter().next().unwrap_or(Value::Null)
    }
}

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_floodlens_core"))
}

fn run_with(request: &Value, reply: Option<&str>, timeout: Duration) -> Run {
    let mut child = Command::new(exe())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn floodlens_core");
    let mut stdin = Some(child.stdin.take().expect("stdin"));
    {
        let pipe = stdin.as_mut().unwrap();
        writeln!(pipe, "{}", serde_json::to_string(request).unwrap()).unwrap();
        if let Some(reply) = reply {
            writeln!(pipe, "{reply}").unwrap();
        }
        pipe.flush().unwrap();
    }
    if reply.is_some() {
        // Closing stdin lets the child finish reading; required for non-status paths.
        stdin.take();
    }
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                timed_out = true;
                child.kill().ok();
                child.wait().ok();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    drop(stdin);
    let output = child.wait_with_output().expect("wait_with_output");
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
        timed_out,
    }
}

fn run(request: &Value) -> Run {
    run_with(request, None, Duration::from_secs(30))
}

// ---------------------------------------------------------------------------
// raster helpers
// ---------------------------------------------------------------------------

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

fn crs4326(citation: Option<&str>) -> CrsInfo {
    CrsInfo {
        model_type: 2,
        raster_type: 1,
        horizontal: Some(HorizontalCrs {
            projected_epsg: None,
            geodetic_epsg: Some(4326),
            projection_citation: None,
            geodetic_citation: citation.map(str::to_owned),
        }),
        vertical: None,
    }
}

fn builder(
    width: u32,
    height: u32,
    transform: Option<GeoTransform>,
    crs: Option<CrsInfo>,
    nodata: Option<&str>,
) -> GeoTiffBuilder {
    let mut builder = GeoTiffBuilder::new(width, height);
    if let Some(crs) = crs {
        builder = builder.crs(crs);
    }
    if let Some(transform) = transform {
        builder = builder.transformation_matrix(transform.to_transformation_matrix());
    }
    if let Some(nodata) = nodata {
        builder = builder.nodata(nodata);
    }
    builder
}

fn write_f32(
    path: &Path,
    values: &[f32],
    width: usize,
    height: usize,
    transform: Option<GeoTransform>,
    crs: Option<CrsInfo>,
    nodata: Option<&str>,
) {
    let array = Array2::from_shape_vec((height, width), values.to_vec()).unwrap();
    builder(width as u32, height as u32, transform, crs, nodata)
        .write_2d(path, array.view())
        .unwrap();
}

fn write_u8(
    path: &Path,
    values: &[u8],
    width: usize,
    height: usize,
    transform: Option<GeoTransform>,
    crs: Option<CrsInfo>,
    nodata: Option<&str>,
) {
    let array = Array2::from_shape_vec((height, width), values.to_vec()).unwrap();
    builder(width as u32, height as u32, transform, crs, nodata)
        .write_2d(path, array.view())
        .unwrap();
}

fn write_i16(
    path: &Path,
    values: &[i16],
    width: usize,
    height: usize,
    transform: Option<GeoTransform>,
    crs: Option<CrsInfo>,
    nodata: Option<&str>,
) {
    let array = Array2::from_shape_vec((height, width), values.to_vec()).unwrap();
    builder(width as u32, height as u32, transform, crs, nodata)
        .write_2d(path, array.view())
        .unwrap();
}

fn band_f32(path: &Path) -> Vec<f32> {
    GeoTiffFile::open(path)
        .unwrap()
        .read_band::<f32>(0)
        .unwrap()
        .iter()
        .copied()
        .collect()
}

fn band_u8(path: &Path) -> Vec<u8> {
    GeoTiffFile::open(path)
        .unwrap()
        .read_band::<u8>(0)
        .unwrap()
        .iter()
        .copied()
        .collect()
}

fn doubles(values: &[f64]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn shorts(values: &[u16]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Baseline little-endian TIFF writer that can deliberately omit or misdeclare
/// georeferencing metadata (the production writer refuses such files).
fn write_plain_tiff(
    path: &Path,
    width: u16,
    height: u16,
    values: &[u8],
    transform: Option<(f64, f64)>,
    epsg: Option<u16>,
    nodata: Option<&str>,
) {
    assert_eq!(values.len(), width as usize * height as usize);
    let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (256, 3, 1, width.to_le_bytes().to_vec()),
        (257, 3, 1, height.to_le_bytes().to_vec()),
        (258, 3, 1, 8u16.to_le_bytes().to_vec()),
        (259, 3, 1, 1u16.to_le_bytes().to_vec()),
        (262, 3, 1, 1u16.to_le_bytes().to_vec()),
        (273, 4, 1, 0u32.to_le_bytes().to_vec()),
        (277, 3, 1, 1u16.to_le_bytes().to_vec()),
        (278, 4, 1, (height as u32).to_le_bytes().to_vec()),
        (279, 4, 1, (values.len() as u32).to_le_bytes().to_vec()),
        (284, 3, 1, 1u16.to_le_bytes().to_vec()),
        (339, 3, 1, 1u16.to_le_bytes().to_vec()),
    ];
    if let Some((origin_x, origin_y)) = transform {
        entries.push((33550, 12, 3, doubles(&[1.0, 1.0, 0.0])));
        entries.push((
            33922,
            12,
            6,
            doubles(&[0.0, 0.0, 0.0, origin_x, origin_y, 0.0]),
        ));
    }
    if let Some(epsg) = epsg {
        entries.push((
            34735,
            3,
            12,
            shorts(&[1, 1, 0, 2, 1024, 0, 1, 2, 2048, 0, 1, epsg]),
        ));
    }
    if let Some(nodata) = nodata {
        entries.push((
            42113,
            2,
            (nodata.len() + 1) as u32,
            format!("{nodata}\0").into_bytes(),
        ));
    }
    entries.sort_by_key(|entry| entry.0);
    let data_offset = 8 + 2 + entries.len() * 12 + 4;
    let mut output = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut external: Vec<u8> = Vec::new();
    for (tag, kind, count, bytes) in &entries {
        output.extend_from_slice(&tag.to_le_bytes());
        output.extend_from_slice(&kind.to_le_bytes());
        output.extend_from_slice(&count.to_le_bytes());
        if bytes.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..bytes.len()].copy_from_slice(bytes);
            output.extend_from_slice(&inline);
        } else {
            let offset = data_offset + external.len();
            output.extend_from_slice(&(offset as u32).to_le_bytes());
            external.extend_from_slice(bytes);
            if external.len() % 2 != 0 {
                external.push(0);
            }
        }
    }
    output.extend_from_slice(&0u32.to_le_bytes());
    output.extend_from_slice(&external);
    let image_offset = data_offset + external.len();
    let position = 8 + 2 + entries.iter().position(|entry| entry.0 == 273).unwrap() * 12 + 8;
    output[position..position + 4].copy_from_slice(&(image_offset as u32).to_le_bytes());
    output.extend_from_slice(values);
    fs::write(path, output).unwrap();
}

fn write_geojson(path: &Path, geometry: Value) -> PathBuf {
    fs::write(path, geometry.to_string()).unwrap();
    path.to_path_buf()
}

fn full_grid_geojson(path: &Path) -> PathBuf {
    write_geojson(
        path,
        json!({
            "type": "Polygon",
            "coordinates": [[[0,0],[4,0],[4,4],[0,4],[0,0]]]
        }),
    )
}

fn left_half_geojson(path: &Path) -> PathBuf {
    write_geojson(
        path,
        json!({
            "type": "Polygon",
            "coordinates": [[[0,0],[2,0],[2,4],[0,4],[0,0]]]
        }),
    )
}

fn aoi(path: &Path) -> Value {
    json!({ "path": path, "format": "geojson", "crs_epsg": 4326, "feature_policy": "all" })
}

fn write_shapefile(prefix: &Path, prj: &str) {
    let polygon = ShpPolygon::new(PolygonRing::Outer(vec![
        ShpPoint::new(0.0, 0.0),
        ShpPoint::new(2.0, 0.0),
        ShpPoint::new(2.0, 4.0),
        ShpPoint::new(0.0, 4.0),
        ShpPoint::new(0.0, 0.0),
    ]));
    {
        let mut writer = Writer::from_path(prefix, TableWriterBuilder::new()).unwrap();
        writer
            .write_shape_and_record(&polygon, &Record::default())
            .unwrap();
    }
    fs::write(prefix.with_extension("prj"), prj).unwrap();
}

fn summarize(result: &Result<Value, Value>) -> String {
    match result {
        Ok(value) => format!(
            "ok status={} error={}",
            value["status"],
            if value["operations"][0]["error"].is_null() {
                "none".to_string()
            } else {
                value["operations"][0]["error"]["code"].to_string()
            }
        ),
        Err(error) => format!("err code={} message={}", error["code"], error["message"]),
    }
}

// ---------------------------------------------------------------------------
// Finding 1 - bilinear resampling edge loss
// ---------------------------------------------------------------------------

#[test]
fn finding1_bilinear_identity_grid_loses_last_row_and_column() {
    let dir = AuditDir::new("f1-identity");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &source,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    let result = prepare_rasters(&json!({
        "reference_path": source,
        "extent_policy": "reference_grid",
        "inputs": [{
            "path": source,
            "destination": destination,
            "data_kind": "continuous",
            "resampling": "bilinear"
        }]
    }));
    println!("EVIDENCE finding1 identity: {}", summarize(&result));
    let report = result.expect("identity-grid bilinear preparation should complete");
    assert_eq!(report["status"], "success");
    assert_eq!(report["operations"][0]["status"], "prepared");

    let output = band_f32(&destination);
    println!("EVIDENCE finding1 identity output grid:");
    for row in 0..4 {
        println!("  {:?}", &output[row * 4..row * 4 + 4]);
    }

    // Observed (defective): every pixel whose bilinear stencil needs a neighbour to
    // the right or below the source extent becomes NoData, including exact centres.
    assert_eq!(output[3], NODATA_F32, "last column, first row");
    assert_eq!(output[12], NODATA_F32, "first column, last row");
    assert_eq!(output[15], NODATA_F32, "bottom-right pixel");
    assert_eq!(output[7], NODATA_F32, "last column, interior row");
    // Correct expectation for an identity grid: the values are preserved.
    assert_ne!(output[3], 4.0);
    assert_ne!(output[12], 13.0);
    assert_ne!(output[15], 16.0);
    // Interior pixels are correct, so the defect is confined to the far edges.
    assert_eq!(output[0], 1.0);
    assert_eq!(output[5], 6.0);
    assert_eq!(output[10], 11.0);
}

#[test]
fn finding1_bilinear_without_source_nodata_fails_the_operation() {
    let dir = AuditDir::new("f1-nonodata");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &source,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );

    let result = prepare_rasters(&json!({
        "reference_path": source,
        "inputs": [{
            "path": source,
            "destination": destination,
            "data_kind": "continuous",
            "resampling": "bilinear"
        }]
    }));
    println!("EVIDENCE finding1 no-nodata: {}", summarize(&result));
    let report = result.expect("request is accepted");
    assert_eq!(report["status"], "partial_failure");
    assert_eq!(
        report["operations"][0]["error"]["code"],
        "source_coverage_missing"
    );
    assert!(
        !destination.exists(),
        "failed preparation must not leave an output"
    );
}

#[test]
fn finding1_bilinear_fractional_sampling_interior_is_correct_but_edges_are_not() {
    let dir = AuditDir::new("f1-fractional");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &source,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    // Reference shifted half a pixel right and up: centres land on source pixel
    // boundaries (x = 1,2,3,4; y = 3,2,1,0), producing genuine interpolation.
    let shifted = GeoTransform {
        origin_x: 0.5,
        pixel_width: 1.0,
        skew_x: 0.0,
        origin_y: 3.5,
        skew_y: 0.0,
        pixel_height: -1.0,
    };
    write_f32(
        &reference,
        &vec![0.0; 16],
        4,
        4,
        Some(shifted),
        Some(crs4326(None)),
        None,
    );

    let result = prepare_rasters(&json!({
        "reference_path": reference,
        "inputs": [{
            "path": source,
            "destination": destination,
            "data_kind": "continuous",
            "resampling": "bilinear"
        }]
    }));
    println!("EVIDENCE finding1 fractional: {}", summarize(&result));
    result.expect("shifted-grid bilinear preparation should complete");
    let output = band_f32(&destination);
    println!("EVIDENCE finding1 fractional output grid:");
    for row in 0..4 {
        println!("  {:?}", &output[row * 4..row * 4 + 4]);
    }
    // Interior interpolation is mathematically correct: average of 1,2,5,6.
    assert_eq!(output[0], 3.5, "interpolated interior pixel");
    assert_eq!(output[5], 8.5, "interpolated interior pixel");
    // The far column/row is outside the source extent: legitimately NoData.
    assert_eq!(output[3], NODATA_F32);
    // ...but a pixel whose stencil merely touches the source edge also dies.
    println!(
        "EVIDENCE finding1 fractional last-column row1 (needs no right neighbour when dx=0): {}",
        output[7]
    );
}

// ---------------------------------------------------------------------------
// Finding 2 - classification without georeferencing
// ---------------------------------------------------------------------------

#[test]
fn finding2_classify_without_transform_panics() {
    let dir = AuditDir::new("f2-notransform");
    let input = dir.path.join("plain.tif");
    let output = dir.path.join("classified.tif");
    let report = dir.path.join("report.json");
    // A CRS GeoKey is present but no ModelPixelScale/Tiepoint/Transformation tags.
    // (A file with no GeoTIFF metadata at all is rejected by the reader earlier; see the
    // structured-rejection test below.)
    write_plain_tiff(&input, 2, 2, &[1, 2, 2, 3], None, Some(4326), None);
    let inspection = inspect_rasters(input.to_str().unwrap(), input.to_str().unwrap());
    println!(
        "EVIDENCE finding2 crafted raster transform={} crs_present={} readable={}",
        inspection["rasters"]["a"]["transform"],
        inspection["rasters"]["a"]["crs"]["present"],
        inspection["rasters"]["a"]["readable"]
    );
    assert!(inspection["rasters"]["a"]["transform"].is_null());
    assert_eq!(inspection["rasters"]["a"]["crs"]["present"], true);

    let run = run(&json!({
        "kind": "command",
        "id": "classify_susceptibility",
        "params": {
            "input_path": input,
            "output_path": output,
            "report_path": report,
            "method": "equal_interval",
            "class_count": 2
        }
    }));
    println!(
        "EVIDENCE finding2 no-transform: exit={:?} timed_out={} stdout={:?} stderr={:?}",
        run.code,
        run.timed_out,
        run.stdout.trim(),
        run.stderr.trim()
    );
    assert!(!run.timed_out);
    assert_eq!(
        run.code,
        Some(101),
        "Rust panic exit code; stdout={:?}",
        run.stdout
    );
    assert!(
        run.stdout.trim().is_empty(),
        "a panic produces no structured response"
    );
    assert!(
        run.stderr.contains("panicked"),
        "stderr should contain the panic message, got: {}",
        run.stderr
    );
    assert!(!output.exists());
    assert!(!report.exists());
}

#[test]
fn finding2_tiff_without_any_geotiff_metadata_is_a_structured_error() {
    let dir = AuditDir::new("f2-plain");
    let input = dir.path.join("baseline.tif");
    // Baseline TIFF only: no 33550/33922/34264/34735 tags at all.
    write_plain_tiff(&input, 2, 2, &[1, 2, 2, 3], None, None, None);
    let inspection = inspect_rasters(input.to_str().unwrap(), input.to_str().unwrap());
    println!(
        "EVIDENCE finding2 baseline TIFF: readable={} transform={} crs_present={} error={}",
        inspection["rasters"]["a"]["readable"],
        inspection["rasters"]["a"]["transform"],
        inspection["rasters"]["a"]["crs"]["present"],
        inspection["rasters"]["a"]["error"]["code"]
    );
    assert_eq!(inspection["rasters"]["a"]["readable"], false);
    assert_eq!(
        inspection["rasters"]["a"]["error"]["code"],
        "file_unreadable_or_malformed"
    );

    let run = run(&json!({
        "kind": "command",
        "id": "classify_susceptibility",
        "params": {
            "input_path": input,
            "output_path": dir.path.join("out.tif"),
            "report_path": dir.path.join("out.json"),
            "method": "equal_interval",
            "class_count": 2
        }
    }));
    println!(
        "EVIDENCE finding2 baseline classify: exit={:?} stdout={}",
        run.code,
        run.stdout.trim()
    );
    assert_eq!(run.code, Some(0));
    assert_eq!(run.first()["error"]["code"], "file_unreadable_or_malformed");
}

#[test]
fn finding2_classify_accepts_missing_crs_but_panics_when_transform_is_also_missing() {
    let dir = AuditDir::new("f2-crs");
    // Transform present, CRS absent: accepted end-to-end.
    let input = dir.path.join("no-crs.tif");
    let output = dir.path.join("classified.tif");
    let report = dir.path.join("report.json");
    write_u8(
        &input,
        &[1, 2, 2, 3],
        2,
        2,
        Some(grid_transform()),
        None,
        None,
    );
    let result = classify_susceptibility(&json!({
        "input_path": input,
        "output_path": output,
        "report_path": report,
        "method": "equal_interval",
        "class_count": 2
    }));
    println!(
        "EVIDENCE finding2 no-crs library call: {}",
        summarize(&result)
    );
    let report_value = result.expect("classification without CRS is accepted");
    assert_eq!(report_value["outputs"]["report"]["written"], true);
    let written = GeoTiffFile::open(&output).unwrap();
    assert_eq!(written.epsg(), None, "output has no CRS");

    // CRS present, transform missing: reaches the unwrap and panics (dedicated test).
    // With both metadata kinds missing, the reader rejects the file before classification.
    let both = dir.path.join("plain.tif");
    write_plain_tiff(&both, 2, 2, &[1, 2, 2, 3], None, None, None);
    let run = run(&json!({
        "kind": "command",
        "id": "classify_susceptibility",
        "params": {
            "input_path": both,
            "output_path": dir.path.join("both-output.tif"),
            "report_path": dir.path.join("both-report.json"),
            "method": "equal_interval",
            "class_count": 2
        }
    }));
    println!(
        "EVIDENCE finding2 both-missing: exit={:?} stdout={} ",
        run.code,
        run.stdout.trim()
    );
    assert_eq!(run.code, Some(0));
    assert_eq!(run.first()["error"]["code"], "file_unreadable_or_malformed");
}

#[test]
fn finding2_classify_georeferenced_raster_still_works() {
    let dir = AuditDir::new("f2-normal");
    let input = dir.path.join("normal.tif");
    let output = dir.path.join("classified.tif");
    let report = dir.path.join("report.json");
    write_u8(
        &input,
        &[1, 2, 2, 3],
        2,
        2,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );
    let result = classify_susceptibility(&json!({
        "input_path": input,
        "output_path": output,
        "report_path": report,
        "method": "equal_interval",
        "class_count": 2
    }));
    println!("EVIDENCE finding2 normal: {}", summarize(&result));
    assert!(result.is_ok());
    assert!(output.exists());
}

// ---------------------------------------------------------------------------
// Finding 3 - batch collision
// ---------------------------------------------------------------------------

#[test]
fn finding3_first_operation_can_no_longer_destroy_the_second_operations_source() {
    let dir = AuditDir::new("f3-collision");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let third = dir.path.join("third.tif");
    let first_values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    let second_values: Vec<f32> = (101..=116).map(|value| value as f32).collect();
    write_f32(
        &reference,
        &vec![0.0; 16],
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );
    write_f32(
        &first,
        &first_values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    write_f32(
        &second,
        &second_values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    let result = prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": second, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": third, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));
    // Phase 8A observed this batch succeed and destroy the second input. Phase 8B
    // validates the whole batch before the first write, so it is rejected.
    let error = result.expect_err("the batch must be rejected before any write");
    println!(
        "EVIDENCE finding3 collision rejected: code={}",
        error["code"]
    );
    assert_eq!(error["code"], "destination_is_batch_input");
    assert_eq!(
        band_f32(&second),
        second_values,
        "the later operation's input must be untouched"
    );
    assert!(!third.exists(), "no partial output may be written");
}

#[test]
fn finding3_batch_guard_rejects_existing_destination_without_overwrite() {
    let dir = AuditDir::new("f3-guard");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    write_f32(
        &reference,
        &vec![0.0; 16],
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    // overwrite=false: existing destination is rejected up front. Phase 8B keeps
    // this per-operation guard and adds batch-wide validation before the first write.
    let blocked = prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": false,
        "inputs": [
            { "path": first, "destination": second, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));
    println!("EVIDENCE finding3 overwrite=false: {}", summarize(&blocked));
    assert_eq!(blocked.unwrap_err()["code"], "destination_exists");
    assert_eq!(band_f32(&second)[0], 101.0, "input survived");
}

#[test]
fn finding3_duplicate_destinations_are_rejected() {
    let dir = AuditDir::new("f3-duplicate");
    let reference = dir.path.join("reference.tif");
    let first = dir.path.join("first.tif");
    let second = dir.path.join("second.tif");
    let destination = dir.path.join("shared.tif");
    write_f32(
        &reference,
        &vec![0.0; 16],
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );
    write_f32(
        &first,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    write_f32(
        &second,
        &(101..=116).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    let result = prepare_rasters(&json!({
        "reference_path": reference,
        "overwrite": true,
        "inputs": [
            { "path": first, "destination": destination, "data_kind": "continuous", "resampling": "nearest" },
            { "path": second, "destination": destination, "data_kind": "continuous", "resampling": "nearest" }
        ]
    }));
    // Phase 8A observed only the second write survive while both operations
    // claimed success. Phase 8B rejects duplicate destinations before any write.
    let error = result.expect_err("duplicate destinations must be rejected");
    println!(
        "EVIDENCE finding3 duplicate destination rejected: code={}",
        error["code"]
    );
    assert_eq!(error["code"], "duplicate_destination");
    assert!(!destination.exists(), "no partial output may be written");
}

// ---------------------------------------------------------------------------
// Finding 4 - CRS equivalence inconsistency
// ---------------------------------------------------------------------------

fn citation_pair(dir: &AuditDir) -> (PathBuf, PathBuf) {
    let a = dir.path.join("citation-a.tif");
    let b = dir.path.join("citation-b.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &a,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(Some("WGS 84"))),
        Some("-9999"),
    );
    write_f32(
        &b,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(Some("WGS 84 / alternate citation"))),
        Some("-9999"),
    );
    (a, b)
}

#[test]
fn finding4_same_epsg_different_citation_is_inconsistent_across_commands() {
    let dir = AuditDir::new("f4-citation");
    let (a, b) = citation_pair(&dir);
    let crs_a = format!("{:?}", GeoTiffFile::open(&a).unwrap().crs());
    let crs_b = format!("{:?}", GeoTiffFile::open(&b).unwrap().crs());
    println!("EVIDENCE finding4 crs_a={crs_a}");
    println!("EVIDENCE finding4 crs_b={crs_b}");
    assert_ne!(
        crs_a, crs_b,
        "the fixture must actually carry different citation metadata"
    );
    assert_eq!(GeoTiffFile::open(&a).unwrap().epsg(), Some(4326));
    assert_eq!(GeoTiffFile::open(&b).unwrap().epsg(), Some(4326));

    let inspection = inspect_rasters(a.to_str().unwrap(), b.to_str().unwrap());
    println!(
        "EVIDENCE finding4 inspect crs_equivalence={}",
        inspection["validation"]["crs_equivalence"]["status"]
    );
    assert_eq!(
        inspection["validation"]["crs_equivalence"]["status"],
        "fail"
    );

    let prepared = prepare_rasters(&json!({
        "reference_path": a,
        "inputs": [{
            "path": b,
            "destination": dir.path.join("prepared.tif"),
            "data_kind": "continuous",
            "resampling": "nearest"
        }]
    }));
    println!("EVIDENCE finding4 prepare: {}", summarize(&prepared));
    let prepared = prepared.expect("request accepted");
    assert_eq!(prepared["operations"][0]["error"]["code"], "crs_mismatch");

    // The AOI path uses EPSG equality and therefore treats the same pair as compatible.
    let geometry = full_grid_geojson(&dir.path.join("aoi.geojson"));
    let masked = mask_rasters(&json!({
        "reference_path": a,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": b, "destination": dir.path.join("masked.tif") }]
    }));
    println!("EVIDENCE finding4 mask: {}", summarize(&masked));
    let masked = masked.expect("mask request accepted");
    assert_eq!(masked["status"], "success");
    assert_eq!(masked["operations"][0]["status"], "masked");

    let overlay = weighted_overlay(&json!({
        "reference_path": a,
        "output_path": dir.path.join("overlay.tif"),
        "output_nodata": -9999.0,
        "ahp": {
            "criteria": [{ "id": "c", "display_name": "C", "matrix_position": 0 }],
            "matrix": [[1.0]],
            "consistency_policy": "reject",
            "allow_undefined_consistency": true
        },
        "criteria": [{
            "id": "c",
            "display_name": "C",
            "raster_path": b,
            "matrix_position": 0,
            "standardization": {
                "method": "min_max",
                "min": 0.0,
                "max": 16.0,
                "direction": "higher_is_more_susceptible"
            }
        }]
    }));
    println!("EVIDENCE finding4 overlay: {}", summarize(&overlay));
    assert!(overlay.is_ok());
}

#[test]
fn finding4_prepare_output_metadata_roundtrip_with_citations() {
    let dir = AuditDir::new("f4-roundtrip");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &source,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(Some("WGS 84"))),
        Some("-9999"),
    );
    let result = prepare_rasters(&json!({
        "reference_path": source,
        "inputs": [{
            "path": source,
            "destination": destination,
            "data_kind": "continuous",
            "resampling": "nearest"
        }]
    }));
    println!("EVIDENCE finding4 roundtrip: {}", summarize(&result));
    let report = result.expect("request accepted");
    println!(
        "EVIDENCE finding4 roundtrip status={} error={}",
        report["status"], report["operations"][0]["error"]["code"]
    );
    // Record whichever behaviour occurs; the report explains the implication.
    if report["status"] == "success" {
        let written = format!("{:?}", GeoTiffFile::open(&destination).unwrap().crs());
        println!("EVIDENCE finding4 roundtrip output crs={written}");
        assert_eq!(written, format!("{:?}", crs4326(Some("WGS 84"))));
    } else {
        assert_eq!(
            report["operations"][0]["error"]["code"],
            "output_verification_failed"
        );
    }
}

#[test]
fn finding4_missing_crs_is_unknown_and_rejected() {
    let dir = AuditDir::new("f4-missing");
    let a = dir.path.join("a.tif");
    let b = dir.path.join("b.tif");
    let values: Vec<f32> = (1..=16).map(|v| v as f32).collect();
    for path in [&a, &b] {
        write_f32(
            path,
            &values,
            4,
            4,
            Some(grid_transform()),
            None,
            Some("-9999"),
        );
    }
    let inspection = inspect_rasters(a.to_str().unwrap(), b.to_str().unwrap());
    println!(
        "EVIDENCE finding4 missing CRS: presence={} equivalence={} overlap={}",
        inspection["rasters"]["a"]["crs"]["present"],
        inspection["validation"]["crs_equivalence"]["status"],
        inspection["validation"]["spatial_overlap"]["status"]
    );
    assert_eq!(
        inspection["validation"]["crs_equivalence"]["status"],
        "unknown"
    );
    assert_eq!(
        inspection["validation"]["spatial_overlap"]["status"],
        "unknown"
    );

    let prepared = prepare_rasters(&json!({
        "reference_path": a,
        "inputs": [{ "path": b, "destination": dir.path.join("out.tif"), "data_kind": "continuous", "resampling": "nearest" }]
    }))
    .unwrap_err();
    assert_eq!(prepared["code"], "reference_crs_missing");

    let geometry = full_grid_geojson(&dir.path.join("aoi.geojson"));
    let masked = mask_rasters(&json!({
        "reference_path": a,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": b, "destination": dir.path.join("masked.tif") }]
    }))
    .unwrap_err();
    assert_eq!(masked["code"], "reference_crs_missing_or_unidentified");
}

#[test]
fn finding4_different_epsg_is_rejected_everywhere() {
    let dir = AuditDir::new("f4-epsg");
    let a = dir.path.join("a.tif");
    let b = dir.path.join("b.tif");
    let values: Vec<f32> = (1..=16).map(|v| v as f32).collect();
    write_f32(
        &a,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    let projected = CrsInfo {
        model_type: 1,
        raster_type: 1,
        horizontal: Some(HorizontalCrs {
            projected_epsg: Some(32633),
            geodetic_epsg: Some(4326),
            projection_citation: None,
            geodetic_citation: None,
        }),
        vertical: None,
    };
    write_f32(
        &b,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(projected),
        Some("-9999"),
    );
    let inspection = inspect_rasters(a.to_str().unwrap(), b.to_str().unwrap());
    assert_eq!(
        inspection["validation"]["crs_equivalence"]["status"],
        "fail"
    );
    let prepared = prepare_rasters(&json!({
        "reference_path": a,
        "inputs": [{ "path": b, "destination": dir.path.join("out.tif"), "data_kind": "continuous", "resampling": "nearest" }]
    }))
    .unwrap();
    assert_eq!(prepared["operations"][0]["error"]["code"], "crs_mismatch");
}

// ---------------------------------------------------------------------------
// Finding 5 - projected shapefile .prj
// ---------------------------------------------------------------------------

const WKT1_PROJECTED: &str = concat!(
    "PROJCS[\"WGS 84 / UTM zone 33N\",",
    "GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS 84\",6378137,298.257223563,",
    "AUTHORITY[\"EPSG\",\"7030\"]],AUTHORITY[\"EPSG\",\"6326\"]],",
    "PRIMEM[\"Greenwich\",0,AUTHORITY[\"EPSG\",\"8901\"]],",
    "UNIT[\"degree\",0.0174532925199433,AUTHORITY[\"EPSG\",\"9122\"]],",
    "AUTHORITY[\"EPSG\",\"4326\"]],",
    "PROJECTION[\"Transverse_Mercator\"],PARAMETER[\"latitude_of_origin\",0],",
    "PARAMETER[\"central_meridian\",15],PARAMETER[\"scale_factor\",0.9996],",
    "PARAMETER[\"false_easting\",500000],PARAMETER[\"false_northing\",0],",
    "UNIT[\"metre\",1,AUTHORITY[\"EPSG\",\"9001\"]],",
    "AUTHORITY[\"EPSG\",\"32633\"]]"
);

const WKT2_PROJECTED: &str = concat!(
    "PROJCRS[\"WGS 84 / UTM zone 33N\",",
    "BASEGEOGCRS[\"WGS 84\",ID[\"EPSG\",4326]],",
    "CONVERSION[\"UTM zone 33N\",METHOD[\"Transverse Mercator\",ID[\"EPSG\",9807]]],",
    "CS[Cartesian,2],ID[\"EPSG\",32633]]"
);

const WKT_GEOGRAPHIC_ONLY: &str = "GEOGCS[\"WGS 84\",AUTHORITY[\"EPSG\",\"4326\"]]";

const WKT_NO_AUTHORITY: &str = "GEOGCS[\"WGS 84\"]";

fn mask_with_shapefile(
    dir: &AuditDir,
    prj: &str,
    label: &str,
    extra: Value,
) -> Result<Value, Value> {
    let reference = dir.path.join(format!("{label}-reference.tif"));
    let source = dir.path.join(format!("{label}-source.tif"));
    let shape = dir.path.join(format!("{label}.shp"));
    let destination = dir.path.join(format!("{label}-masked.tif"));
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(
        &reference,
        &vec![0.0; 16],
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        None,
    );
    write_f32(
        &source,
        &values,
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    write_shapefile(&shape, prj);
    let mut aoi_value = json!({
        "path": shape,
        "format": "shapefile",
        "feature_policy": "all"
    });
    if let Some(object) = extra.as_object() {
        for (key, value) in object {
            aoi_value[key] = value.clone();
        }
    }
    mask_rasters(&json!({
        "reference_path": reference,
        "cell_selection": "center",
        "aoi": aoi_value,
        "inputs": [{ "path": source, "destination": destination }]
    }))
}

#[test]
fn finding5_projected_shapefile_prj_is_rejected() {
    let dir = AuditDir::new("f5-projected");
    for (label, prj) in [
        ("wkt1", WKT1_PROJECTED),
        ("wkt2", WKT2_PROJECTED),
        ("geographic", WKT_GEOGRAPHIC_ONLY),
        ("missing", WKT_NO_AUTHORITY),
    ] {
        let result = mask_with_shapefile(&dir, prj, label, json!({}));
        println!("EVIDENCE finding5 {label}: {}", summarize(&result));
        match label {
            "geographic" => {
                let report = result.expect("geographic WKT should be accepted");
                assert_eq!(report["status"], "success");
                assert_eq!(
                    report["operations"][0]["processing_decisions"]["selected_cell_count"],
                    8
                );
            }
            "wkt1" | "wkt2" => {
                let error = result.expect_err("projected WKT is currently rejected");
                assert_eq!(error["code"], "aoi_crs_missing_or_unidentified");
            }
            "missing" => {
                let error = result.expect_err("missing authority is rejected");
                assert_eq!(error["code"], "aoi_crs_missing_or_unidentified");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn finding5_request_crs_is_ignored_for_shapefiles() {
    let dir = AuditDir::new("f5-override");
    let result = mask_with_shapefile(
        &dir,
        WKT_GEOGRAPHIC_ONLY,
        "override",
        json!({ "crs_epsg": 3857 }),
    );
    println!(
        "EVIDENCE finding5 crs_epsg=3857 with 4326 prj: {}",
        summarize(&result)
    );
    let report = result.expect("request is accepted");
    // The explicit request CRS is silently ignored; the .prj wins.
    assert_eq!(report["status"], "success");
    assert_eq!(report["aoi"]["crs"]["epsg"], 4326);
}

// ---------------------------------------------------------------------------
// Finding 6 - NoData representability
// ---------------------------------------------------------------------------

#[test]
fn finding6_nodata_can_disagree_with_written_pixels() {
    let dir = AuditDir::new("f6-nodata");
    let geometry = left_half_geojson(&dir.path.join("left.geojson"));
    // (a) A crafted UInt8 raster declaring NoData -9999: the request is accepted and
    // processing reaches the write, where the writer rejects the unrepresentable tag.
    let crafted = dir.path.join("crafted-negative.tif");
    let crafted_out = dir.path.join("crafted-negative-out.tif");
    write_plain_tiff(
        &crafted,
        4,
        4,
        &(1..=16).collect::<Vec<u8>>(),
        Some((0.0, 4.0)),
        Some(4326),
        Some("-9999"),
    );
    let inspection = inspect_rasters(crafted.to_str().unwrap(), crafted.to_str().unwrap());
    println!(
        "EVIDENCE finding6 crafted u8 -9999: readable={} data_type={} nodata={}",
        inspection["rasters"]["a"]["readable"],
        inspection["rasters"]["a"]["data_types"][0],
        inspection["rasters"]["a"]["nodata"][0]["value"]["raw"]
    );
    let result = mask_rasters(&json!({
        "reference_path": crafted,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": crafted, "destination": crafted_out }]
    }));
    println!("EVIDENCE finding6 u8 -9999 mask: {}", summarize(&result));
    let report = result.expect("mask reports per-operation failures");
    assert_eq!(report["status"], "partial_failure");
    let error = &report["operations"][0]["error"];
    assert_eq!(error["code"], "output_write_failed");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not representable"),
        "unexpected message: {}",
        error["message"]
    );
    let leftover = fs::metadata(&crafted_out)
        .map(|meta| meta.len())
        .unwrap_or(0);
    println!("EVIDENCE finding6 rejected write leftover_bytes={leftover}");
    assert!(
        GeoTiffFile::open(&crafted_out).is_err(),
        "a rejected write must not leave a readable raster behind"
    );

    // (b) Fractional and out-of-range sentinels for UInt8 are likewise rejected.
    for (label, nodata) in [("fractional", "0.5"), ("out-of-range", "300")] {
        let source = dir.path.join(format!("u8-{label}.tif"));
        let destination = dir.path.join(format!("u8-{label}-out.tif"));
        write_plain_tiff(
            &source,
            4,
            4,
            &(1..=16).collect::<Vec<u8>>(),
            Some((0.0, 4.0)),
            Some(4326),
            Some(nodata),
        );
        let result = mask_rasters(&json!({
            "reference_path": source,
            "aoi": aoi(&geometry),
            "inputs": [{ "path": source, "destination": destination }]
        }));
        println!("EVIDENCE finding6 u8 {nodata} mask: {}", summarize(&result));
        let report = result.expect("mask reports per-operation failures");
        assert_eq!(report["status"], "partial_failure");
        assert_eq!(
            report["operations"][0]["error"]["code"],
            "output_write_failed"
        );
    }

    // (c) A representable sentinel (255) is written consistently.
    let maxed = dir.path.join("u8-max.tif");
    let maxed_out = dir.path.join("u8-max-out.tif");
    write_u8(
        &maxed,
        &(1..=16).collect::<Vec<u8>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("255"),
    );
    let result = mask_rasters(&json!({
        "reference_path": maxed,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": maxed, "destination": maxed_out }]
    }));
    let report = result.expect("representable NoData is accepted");
    assert_eq!(report["status"], "success");
    let output = GeoTiffFile::open(&maxed_out).unwrap();
    let pixels = band_u8(&maxed_out);
    println!(
        "EVIDENCE finding6 u8 255: nodata_tag={:?} masked_pixel={}",
        output.nodata(),
        pixels[2]
    );
    assert_eq!(output.nodata(), Some("255"));
    assert_eq!(pixels[2], 255);

    // Int16 and Float32 keep the sentinel exactly.
    let int16 = dir.path.join("int16.tif");
    let int16_out = dir.path.join("int16-masked.tif");
    write_i16(
        &int16,
        &(1..=16).collect::<Vec<i16>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    let result = mask_rasters(&json!({
        "reference_path": int16,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": int16, "destination": int16_out }]
    }));
    assert!(result.is_ok());
    let int16_values = GeoTiffFile::open(&int16_out)
        .unwrap()
        .read_band::<i16>(0)
        .unwrap()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    println!("EVIDENCE finding6 int16 masked_pixel={}", int16_values[2]);
    assert_eq!(int16_values[2], -9999);

    let float32 = dir.path.join("float32.tif");
    let float32_out = dir.path.join("float32-masked.tif");
    write_f32(
        &float32,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );
    let result = mask_rasters(&json!({
        "reference_path": float32,
        "aoi": aoi(&geometry),
        "inputs": [{ "path": float32, "destination": float32_out }]
    }));
    assert!(result.is_ok());
    println!(
        "EVIDENCE finding6 float32 masked_pixel={}",
        band_f32(&float32_out)[2]
    );
    assert_eq!(band_f32(&float32_out)[2], NODATA_F32);
}

// ---------------------------------------------------------------------------
// Finding 7 - memory model fixtures (run explicitly, ignored by default)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "generates large synthetic rasters for the Phase 8A memory benchmark"]
fn finding7_generate_scaling_fixtures() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/phase8a-data");
    fs::create_dir_all(&root).unwrap();
    for size in [1024usize, 2048usize, 4096usize] {
        let case = root.join(format!("size-{size}"));
        fs::create_dir_all(&case).unwrap();
        let reference = case.join("reference.tif");
        let source = case.join("source.tif");
        let destination = case.join("prepared.tif");
        if !reference.exists() {
            let values = vec![0.0f32; size * size];
            write_f32(
                &reference,
                &values,
                size,
                size,
                Some(GeoTransform {
                    origin_x: 0.0,
                    pixel_width: 1.0,
                    skew_x: 0.0,
                    origin_y: size as f64,
                    skew_y: 0.0,
                    pixel_height: -1.0,
                }),
                Some(crs4326(None)),
                None,
            );
        }
        if !source.exists() {
            let values = vec![1.0f32; size * size];
            write_f32(
                &source,
                &values,
                size,
                size,
                Some(GeoTransform {
                    origin_x: 0.0,
                    pixel_width: 1.0,
                    skew_x: 0.0,
                    origin_y: size as f64,
                    skew_y: 0.0,
                    pixel_height: -1.0,
                }),
                Some(crs4326(None)),
                Some("-9999"),
            );
        }
        let request = json!({
            "kind": "command",
            "id": "prepare_rasters",
            "params": {
                "reference_path": reference,
                "inputs": [{
                    "path": source,
                    "destination": destination,
                    "data_kind": "continuous",
                    "resampling": "nearest"
                }],
                "overwrite": true
            }
        });
        fs::write(
            case.join("prepare-request.json"),
            serde_json::to_string(&request).unwrap(),
        )
        .unwrap();
        let inspect_request = json!({
            "kind": "command",
            "id": "inspect_rasters",
            "params": { "raster_a": reference, "raster_b": source }
        });
        fs::write(
            case.join("inspect-request.json"),
            serde_json::to_string(&inspect_request).unwrap(),
        )
        .unwrap();
        let aoi_path = case.join("full.geojson");
        if !aoi_path.exists() {
            fs::write(
                &aoi_path,
                format!(
                    r#"{{"type":"Polygon","coordinates":[[[0,0],[{size},0],[{size},{size}],[0,{size}],[0,0]]]}}"#
                ),
            )
            .unwrap();
        }
        let mask_request = json!({
            "kind": "command",
            "id": "mask_rasters",
            "params": {
                "reference_path": reference,
                "cell_selection": "center",
                "aoi": { "path": aoi_path, "format": "geojson", "crs_epsg": 4326, "feature_policy": "all" },
                "inputs": [{ "path": source, "destination": case.join("masked.tif") }],
                "overwrite": true
            }
        });
        fs::write(
            case.join("mask-request.json"),
            serde_json::to_string(&mask_request).unwrap(),
        )
        .unwrap();
        let overlay_request = json!({
            "kind": "command",
            "id": "weighted_overlay",
            "params": {
                "reference_path": reference,
                "output_path": case.join("overlay.tif"),
                "output_nodata": -9999.0,
                "ahp": {
                    "criteria": [{ "id": "c", "display_name": "C", "matrix_position": 0 }],
                    "matrix": [[1.0]],
                    "consistency_policy": "reject",
                    "allow_undefined_consistency": true
                },
                "criteria": [{
                    "id": "c",
                    "display_name": "C",
                    "raster_path": source,
                    "matrix_position": 0,
                    "standardization": {
                        "method": "min_max",
                        "min": 0.0,
                        "max": 1.0,
                        "direction": "higher_is_more_susceptible"
                    }
                }],
                "overwrite": true
            }
        });
        fs::write(
            case.join("overlay-request.json"),
            serde_json::to_string(&overlay_request).unwrap(),
        )
        .unwrap();
        let classify_request = json!({
            "kind": "command",
            "id": "classify_susceptibility",
            "params": {
                "input_path": source,
                "output_path": case.join("classified.tif"),
                "report_path": case.join("classified.json"),
                "method": "equal_interval",
                "class_count": 2,
                "overwrite": true
            }
        });
        fs::write(
            case.join("classify-request.json"),
            serde_json::to_string(&classify_request).unwrap(),
        )
        .unwrap();
        println!(
            "EVIDENCE finding7 fixtures size={size} dir={}",
            case.display()
        );
    }
}

// ---------------------------------------------------------------------------
// Finding 8 - AHP consistency screening
// ---------------------------------------------------------------------------

fn ahp_request(
    ids: &[&str],
    matrix: Vec<Vec<f64>>,
    policy: &str,
    allow_undefined: Option<bool>,
) -> Value {
    let criteria: Vec<Value> = ids
        .iter()
        .enumerate()
        .map(|(position, id)| {
            json!({ "id": id, "display_name": id.to_uppercase(), "matrix_position": position })
        })
        .collect();
    let mut request = json!({
        "criteria": criteria,
        "matrix": matrix,
        "consistency_policy": policy
    });
    if let Some(allow) = allow_undefined {
        request["allow_undefined_consistency"] = Value::Bool(allow);
    }
    request
}

fn ones(n: usize) -> Vec<Vec<f64>> {
    vec![vec![1.0; n]; n]
}

/// Maximally inconsistent reciprocal matrix: 9 above the diagonal, 1/9 below.
fn cyclic(n: usize) -> Vec<Vec<f64>> {
    (0..n)
        .map(|row| {
            (0..n)
                .map(|column| {
                    if row == column {
                        1.0
                    } else if row < column {
                        9.0
                    } else {
                        1.0 / 9.0
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
fn finding8_reject_policy_does_not_reject_undefined_consistency() {
    // n = 2: the random index is zero, so consistency is reported as undefined.
    let couple = ahp_request(&["a", "b"], ones(2), "reject", None);
    let report = ahp_weights(&couple).expect("2x2 accepted");
    println!(
        "EVIDENCE finding8 n=2: cr={} status={}",
        report["consistency_ratio"], report["consistency_status"]
    );
    assert_eq!(report["consistency_status"], "undefined_random_index_zero");

    // n = 3 and n = 10: CR is defined and a consistent matrix passes.
    for n in [3usize, 10usize] {
        let ids: Vec<String> = (0..n).map(|index| format!("c{index}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let report = ahp_weights(&ahp_request(&refs, ones(n), "reject", None))
            .expect("consistent matrix accepted");
        println!(
            "EVIDENCE finding8 n={n} consistent: cr={} status={}",
            report["consistency_ratio"], report["consistency_status"]
        );
        assert_eq!(report["consistency_status"], "pass");
        assert!(
            report["consistency_ratio"].as_f64().unwrap().abs() < 1e-12,
            "CR should be zero within numerical noise, got {}",
            report["consistency_ratio"]
        );
    }

    // n = 10 with a maximally inconsistent reciprocal matrix: rejected.
    let ids: Vec<String> = (0..10).map(|index| format!("c{index}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let error = ahp_weights(&ahp_request(&refs, cyclic(10), "reject", None))
        .expect_err("inconsistent 10x10 rejected");
    println!(
        "EVIDENCE finding8 n=10 cyclic: err code={} cr={}",
        error["code"], error["ahp"]["consistency_ratio"]
    );
    assert_eq!(error["code"], "inconsistent_matrix");
    assert!(error["ahp"]["consistency_ratio"].as_f64().unwrap() >= 0.10);

    // n = 11: the RI table ends at 10, so CR is undefined and "reject" is bypassed,
    // even for an equally inconsistent matrix and regardless of acknowledgement.
    let ids: Vec<String> = (0..11).map(|index| format!("c{index}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    for allow in [None, Some(true), Some(false)] {
        let report = ahp_weights(&ahp_request(&refs, cyclic(11), "reject", allow))
            .expect("undefined consistency is accepted");
        println!(
            "EVIDENCE finding8 n=11 cyclic allow={allow:?}: cr={} status={} policy={} first_weights={:?}",
            report["consistency_ratio"],
            report["consistency_status"],
            report["consistency_policy"],
            report["weights"]
                .as_array()
                .unwrap()
                .iter()
                .map(|weight| weight["weight"].as_f64().unwrap())
                .take(3)
                .collect::<Vec<_>>()
        );
        assert!(report["consistency_ratio"].is_null());
        assert_eq!(
            report["consistency_status"],
            "undefined_random_index_unavailable"
        );
        assert_eq!(report["consistency_policy"], "reject");
    }
}

#[test]
fn finding8_out_of_scale_reciprocal_matrix_is_accepted() {
    let request = ahp_request(
        &["a", "b"],
        vec![vec![1.0, 1000.0], vec![0.001, 1.0]],
        "reject",
        None,
    );
    let report = ahp_weights(&request).expect("out-of-scale matrix is accepted");
    println!(
        "EVIDENCE finding8 1:1000 matrix: weights=[{}] cr={} status={}",
        report["weights"][0]["weight"], report["consistency_ratio"], report["consistency_status"]
    );
    let weights: Vec<f64> = report["weights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|weight| weight["weight"].as_f64().unwrap())
        .collect();
    assert!(weights[0] > 0.999 && weights[1] < 0.001);
    assert!(report["consistency_ratio"].is_null());
    // AHP's ratio scale does not include 1000: accepted without a warning.
    assert!(report["warnings"].is_null());
}

// ---------------------------------------------------------------------------
// Finding 9 - protocol behaviour
// ---------------------------------------------------------------------------

#[test]
fn finding9_request_id_is_not_echoed_and_shapes_differ() {
    let dir = AuditDir::new("f9-shapes");
    let raster = dir.path.join("raster.tif");
    write_f32(
        &raster,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    let identified = run(&json!({
        "kind": "command",
        "id": "inspect_rasters",
        "request_id": "audit-request-1",
        "params": { "raster_a": raster, "raster_b": raster }
    }));
    let identified_json = identified.first();
    println!(
        "EVIDENCE finding9 identified response keys={:?}",
        identified_json
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>())
    );
    assert!(identified_json.get("id").is_none());
    assert!(identified_json.get("request_id").is_none());

    let unknown = run(&json!({ "kind": "command", "id": "unknown_command", "params": {} }));
    let unknown_json = unknown.first();
    println!("EVIDENCE finding9 unknown command: {unknown_json}");
    assert!(unknown_json["error"].is_string());
    assert_eq!(unknown.code, Some(0));

    let missing_params = run(&json!({
        "kind": "command",
        "id": "inspect_rasters",
        "params": {}
    }));
    let missing_json = missing_params.first();
    println!("EVIDENCE finding9 missing params: {missing_json}");
    assert!(missing_json["error"].is_object());
    assert_eq!(missing_json["error"]["code"], "invalid_request");
    assert_eq!(missing_params.code, Some(0));

    let malformed = run(&json!({}));
    let malformed_json = malformed.first();
    println!("EVIDENCE finding9 empty request: {malformed_json}");
    assert!(malformed_json["error"].is_string());
    assert_eq!(malformed.code, Some(0));
}

#[test]
fn finding9_status_blocks_without_a_host_reply() {
    let request = json!({ "kind": "command", "id": "status" });
    let started = Instant::now();
    let run = run_with(&request, None, Duration::from_millis(1500));
    println!(
        "EVIDENCE finding9 status no-reply: timed_out={} elapsed_ms={} stdout_lines={} exit={:?}",
        run.timed_out,
        started.elapsed().as_millis(),
        run.lines().len(),
        run.code
    );
    assert!(
        run.timed_out,
        "status must block waiting for the host reply"
    );
    let lines = run.lines();
    assert_eq!(lines[0]["call"]["op"], "host.notify");

    // With a reply it completes and emits a second line.
    let with_reply = run_with(&request, Some("{\"ok\":true}"), Duration::from_secs(5));
    println!(
        "EVIDENCE finding9 status with reply: timed_out={} lines={} second={}",
        with_reply.timed_out,
        with_reply.lines().len(),
        with_reply.lines().get(1).cloned().unwrap_or(Value::Null)
    );
    assert!(!with_reply.timed_out);
    assert_eq!(with_reply.code, Some(0));
    assert_eq!(with_reply.lines().len(), 2);
}

#[test]
fn finding9_only_one_request_per_process_and_errors_exit_zero() {
    let dir = AuditDir::new("f9-single");
    let input = dir.path.join("input.tif");
    let first_output = dir.path.join("first.tif");
    let first_report = dir.path.join("first.json");
    let second_output = dir.path.join("second.tif");
    let second_report = dir.path.join("second.json");
    write_f32(
        &input,
        &(1..=16).map(|v| v as f32).collect::<Vec<_>>(),
        4,
        4,
        Some(grid_transform()),
        Some(crs4326(None)),
        Some("-9999"),
    );

    // Two requests on stdin; only the first is processed.
    let mut child = Command::new(exe())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::to_string(&json!({
            "kind": "command",
            "id": "classify_susceptibility",
            "params": {
                "input_path": input, "output_path": first_output, "report_path": first_report,
                "method": "equal_interval", "class_count": 2
            }
        }))
        .unwrap()
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::to_string(&json!({
            "kind": "command",
            "id": "classify_susceptibility",
            "params": {
                "input_path": input, "output_path": second_output, "report_path": second_report,
                "method": "equal_interval", "class_count": 2
            }
        }))
        .unwrap()
    )
    .unwrap();
    stdin.flush().unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    println!(
        "EVIDENCE finding9 two requests: exit={:?} stdout_lines={} first_exists={} second_exists={}",
        output.status.code(),
        stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        first_output.exists(),
        second_output.exists()
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        1
    );
    assert!(first_output.exists());
    assert!(!second_output.exists());

    // A failing command still exits zero.
    let failure = run(&json!({
        "kind": "command",
        "id": "classify_susceptibility",
        "params": {
            "input_path": dir.path.join("missing.tif"),
            "output_path": dir.path.join("missing-out.tif"),
            "report_path": dir.path.join("missing-report.json"),
            "method": "equal_interval",
            "class_count": 2
        }
    }));
    println!(
        "EVIDENCE finding9 failing command: exit={:?} error_code={}",
        failure.code,
        failure.first()["error"]["code"]
    );
    assert_eq!(failure.code, Some(0));
    assert_eq!(failure.first()["error"]["code"], "file_missing");
}

// ---------------------------------------------------------------------------
// Finding 10 - manifest permissions and platform executable
// ---------------------------------------------------------------------------

#[test]
fn finding10_manifest_permissions_and_platform_paths() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let plugin_dir = root.join("plugin");
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("plugin.json")).unwrap()).unwrap();
    let windows_entry = manifest["run"]["windows"][0].as_str().unwrap();
    let default_entry = manifest["run"]["default"][0].as_str().unwrap();
    let windows_path = plugin_dir.join(windows_entry);
    let default_path = plugin_dir.join(default_entry);
    let permissions = manifest["permissions"].as_array().unwrap();
    let main_source = fs::read_to_string(root.join("src/main.rs")).unwrap();
    let mentions_notify = main_source.contains("host.notify");

    println!(
        "EVIDENCE finding10 permissions={} windows_entry={} exists={} default_entry={} exists={} status_uses_host_notify={}",
        permissions.len(),
        windows_entry,
        windows_path.exists(),
        default_entry,
        default_path.exists(),
        mentions_notify
    );
    assert!(permissions.is_empty());
    assert_eq!(windows_entry, "bin/floodlens_core.exe");
    assert!(windows_path.exists());
    assert_eq!(default_entry, "bin/floodlens_core");
    assert!(
        !default_path.exists(),
        "non-Windows launch entry has no corresponding file in the package"
    );
    assert!(mentions_notify);

    // The packaged Windows executable still runs the protocol.
    let mut child = Command::new(&windows_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{}", json!({ "kind": "command", "id": "status" })).unwrap();
        writeln!(stdin, "{}", json!({ "ok": true })).unwrap();
        stdin.flush().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    println!(
        "EVIDENCE finding10 packaged exe: exit={:?} lines={}",
        output.status.code(),
        stdout.lines().count()
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout.lines().count(), 2);
}
