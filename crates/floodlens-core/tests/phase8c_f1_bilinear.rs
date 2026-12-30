//! Phase 8C F1 regression harness: bilinear resampling edge loss.
//!
//! The audited defect (Phase 8A, Finding 1) was that `sample_bilinear` required all
//! four stencil neighbours to be readable even when a neighbour's interpolation
//! weight was exactly zero. On an identity grid the last row and column therefore
//! became NoData, and a source without a numeric NoData value failed the whole
//! operation.
//!
//! Run with:
//!   cargo test --test phase8c_f1_bilinear -- --nocapture --test-threads=1

use floodlens_core::prepare_rasters;
use geotiff_reader::GeoTiffFile;
use geotiff_reader::transform::GeoTransform;
use geotiff_writer::{CrsInfo, GeoTiffBuilder, HorizontalCrs};
use ndarray::Array2;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const NODATA_F32: f32 = -9999.0;

// ---------------------------------------------------------------------------
// harness
// ---------------------------------------------------------------------------

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "floodlens-phase8c-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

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

/// North-up affine transform; pixel centres sit at half-integer pixel coordinates.
fn transform(origin_x: f64, origin_y: f64, pixel_width: f64, pixel_height: f64) -> GeoTransform {
    GeoTransform {
        origin_x,
        pixel_width,
        skew_x: 0.0,
        origin_y,
        skew_y: 0.0,
        pixel_height,
    }
}

/// Identity grid for a `height`-row raster: rows run downwards from `origin_y`.
fn identity_transform(height: usize) -> GeoTransform {
    transform(0.0, height as f64, 1.0, -1.0)
}

fn write_f32(
    path: &Path,
    values: &[f32],
    width: usize,
    height: usize,
    transform: GeoTransform,
    nodata: Option<&str>,
) {
    let array = Array2::from_shape_vec((height, width), values.to_vec()).unwrap();
    let mut builder = GeoTiffBuilder::new(width as u32, height as u32)
        .crs(crs4326())
        .transformation_matrix(transform.to_transformation_matrix());
    if let Some(nodata) = nodata {
        builder = builder.nodata(nodata);
    }
    builder.write_2d(path, array.view()).unwrap();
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

fn prepare_bilinear(reference: &Path, source: &Path, destination: &Path) -> Value {
    prepare_rasters(&json!({
        "reference_path": reference,
        "inputs": [{
            "path": source,
            "destination": destination,
            "data_kind": "continuous",
            "resampling": "bilinear"
        }]
    }))
    .expect("request is accepted")
}

fn print_grid(label: &str, values: &[f32], width: usize) {
    println!("{label}:");
    for row in values.chunks(width) {
        println!("  {row:?}");
    }
}

// ---------------------------------------------------------------------------
// coordinate convention
// ---------------------------------------------------------------------------

#[test]
fn f1_coordinate_convention_roundtrips_pixel_centres() {
    // `geo_to_pixel` returns corner-based pixel coordinates: pixel (column, row)
    // spans [column, column + 1] x [row, row + 1], so its centre is at
    // (+0.5, +0.5). `sample_bilinear` converts to index space by subtracting 0.5.
    let mut worst_error: f64 = 0.0;
    for (label, grid) in [
        ("identity", identity_transform(4)),
        (
            "large projected origin",
            transform(500_000.0, 4_100_000.0, 10.0, -10.0),
        ),
    ] {
        for row in 0..4 {
            for column in 0..4 {
                let centre_column = column as f64 + 0.5;
                let centre_row = row as f64 + 0.5;
                let (x, y) = grid.pixel_to_geo(centre_column, centre_row);
                let Some((back_column, back_row)) = grid.geo_to_pixel(x, y) else {
                    panic!("geo_to_pixel failed")
                };
                let error = (back_column - centre_column)
                    .abs()
                    .max((back_row - centre_row).abs());
                worst_error = worst_error.max(error);
                println!(
                    "EVIDENCE convention {label} centre ({column},{row}) -> geo ({x},{y}) -> pixel ({back_column},{back_row}) error={error:e}"
                );
            }
        }
    }
    // The snap tolerance used by `sample_bilinear` must exceed this round-trip
    // error, otherwise exact pixel centres can be mistaken for fractional samples.
    println!("EVIDENCE convention worst round-trip error={worst_error:e}");
    assert!(
        worst_error <= 1e-9,
        "transform round-trip error {worst_error:e} exceeds the interpolation tolerance"
    );
}

// ---------------------------------------------------------------------------
// identity grids: exact pixel centres, first/last rows and columns
// ---------------------------------------------------------------------------

#[test]
fn f1_identity_grid_preserves_all_pixels() {
    let dir = TestDir::new("f1-identity");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));

    let report = prepare_bilinear(&source, &source, &destination);
    println!("EVIDENCE f1 identity report: {report}");
    assert_eq!(report["status"], "success");
    assert_eq!(report["operations"][0]["status"], "prepared");

    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 identity input", &values, 4);
    print_grid("EVIDENCE f1 identity output", &output, 4);
    for (index, expected) in values.iter().enumerate() {
        assert_eq!(
            output[index],
            *expected,
            "identity-grid pixel {index} ({}, {}) must be preserved",
            index % 4,
            index / 4
        );
    }
}

#[test]
fn f1_zero_weight_out_of_bounds_neighbour_is_ignored() {
    let dir = TestDir::new("f1-zero-oob");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));

    prepare_bilinear(&source, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 zero-weight out-of-bounds output", &output, 4);
    // Exact centres: the neighbour to the right and/or below has zero weight, so
    // its absence must not invalidate the sample.
    for column in 0..4 {
        assert_eq!(
            output[3 * 4 + column],
            values[3 * 4 + column],
            "last-row pixel ({column}, 3) must survive a zero-weight neighbour"
        );
    }
    for row in 0..4 {
        assert_eq!(
            output[row * 4 + 3],
            values[row * 4 + 3],
            "last-column pixel (3, {row}) must survive a zero-weight neighbour"
        );
    }
}

#[test]
fn f1_larger_identity_grid_preserves_all_pixels() {
    let dir = TestDir::new("f1-large-identity");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (0..35).map(|value| value as f32 * 0.5 - 4.0).collect();
    write_f32(&source, &values, 7, 5, identity_transform(5), Some("-9999"));

    let report = prepare_bilinear(&source, &source, &destination);
    println!("EVIDENCE f1 large identity report: {report}");
    assert_eq!(report["status"], "success");

    let output = band_f32(&destination);
    assert_eq!(
        output, values,
        "7x5 identity grid must be preserved exactly"
    );
}

#[test]
fn f1_identity_grid_without_source_nodata_succeeds() {
    let dir = TestDir::new("f1-identity-nonodata");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), None);

    let report = prepare_bilinear(&source, &source, &destination);
    println!("EVIDENCE f1 identity without NoData report: {report}");
    assert_eq!(
        report["status"], "success",
        "a fully covered identity grid needs no NoData value to complete"
    );

    let output = band_f32(&destination);
    assert_eq!(
        output, values,
        "every identity-grid pixel is covered by real source data"
    );
}

// ---------------------------------------------------------------------------
// fractional sampling
// ---------------------------------------------------------------------------

#[test]
fn f1_fractional_interior_matches_weighted_mean() {
    let dir = TestDir::new("f1-fractional");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    // Reference shifted half a pixel right and up: centres land on source pixel
    // boundaries, so dx = dy = 0.5 and every interior sample is a true 4-way mean.
    write_f32(
        &reference,
        &[0.0; 16],
        4,
        4,
        transform(0.5, 3.5, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 fractional output", &output, 4);
    // mean(1,2,5,6), mean(2,3,6,7), ...
    assert_eq!(output[0], 3.5);
    assert_eq!(output[1], 4.5);
    assert_eq!(output[2], 5.5);
    assert_eq!(output[5], 8.5);
    assert_eq!(output[10], 13.5);
}

#[test]
fn f1_fractional_edge_follows_strict_stencil_policy() {
    let dir = TestDir::new("f1-fractional-edge");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    write_f32(
        &reference,
        &[0.0; 16],
        4,
        4,
        transform(0.5, 3.5, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 fractional edge output", &output, 4);
    // The far column and row request half of their weight from one pixel past the
    // source extent. The established policy is that any non-zero-weight neighbour
    // must be valid, so these samples stay NoData rather than being renormalised.
    for row in 0..4 {
        assert_eq!(
            output[row * 4 + 3],
            NODATA_F32,
            "far column, row {row}: 0.5 weight lies outside the source"
        );
    }
    for column in 0..4 {
        assert_eq!(
            output[3 * 4 + column],
            NODATA_F32,
            "far row, column {column}: 0.5 weight lies outside the source"
        );
    }
}

// ---------------------------------------------------------------------------
// NoData policy
// ---------------------------------------------------------------------------

#[test]
fn f1_zero_weight_nodata_neighbour_does_not_invalidate() {
    let dir = TestDir::new("f1-zero-nodata");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    let mut values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    // NoData immediately to the right of (0,0) and immediately below it. Both
    // neighbours have zero interpolation weight for the exact-centre sample.
    values[1] = NODATA_F32;
    values[4] = NODATA_F32;
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));

    let report = prepare_bilinear(&source, &source, &destination);
    println!("EVIDENCE f1 zero-weight NoData report: {report}");
    assert_eq!(report["status"], "success");

    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 zero-weight NoData output", &output, 4);
    assert_eq!(
        output[0], 1.0,
        "a NoData neighbour with zero weight must not invalidate the sample"
    );
    assert_eq!(
        output[1], NODATA_F32,
        "the NoData pixel itself stays NoData"
    );
    assert_eq!(
        output[4], NODATA_F32,
        "the NoData pixel itself stays NoData"
    );
    assert_eq!(output[5], 6.0, "unaffected exact-centre sample");
}

#[test]
fn f1_nonzero_weight_nodata_neighbour_follows_policy() {
    let dir = TestDir::new("f1-weighted-nodata");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let mut values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    // Pixel (1,0) contributes a quarter of the weight to output pixel (0,0).
    values[1] = NODATA_F32;
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    write_f32(
        &reference,
        &[0.0; 16],
        4,
        4,
        transform(0.5, 3.5, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 non-zero-weight NoData output", &output, 4);
    assert_eq!(
        output[0], NODATA_F32,
        "a non-zero-weight NoData neighbour keeps the established invalidating policy"
    );
    assert_eq!(output[1], NODATA_F32);
    assert_eq!(
        output[5], 8.5,
        "neighbourhoods without NoData still interpolate normally"
    );
}

#[test]
fn f1_all_nodata_source_remains_invalid() {
    let dir = TestDir::new("f1-all-nodata");
    let source = dir.path.join("source.tif");
    let destination = dir.path.join("prepared.tif");
    write_f32(
        &source,
        &[NODATA_F32; 16],
        4,
        4,
        identity_transform(4),
        Some("-9999"),
    );

    let report = prepare_bilinear(&source, &source, &destination);
    println!("EVIDENCE f1 all-NoData report: {report}");
    assert_eq!(report["status"], "success");
    let output = band_f32(&destination);
    assert_eq!(
        output,
        vec![NODATA_F32; 16],
        "a fully NoData source neighbourhood stays invalid"
    );
}

// ---------------------------------------------------------------------------
// genuine out-of-coverage samples
// ---------------------------------------------------------------------------

#[test]
fn f1_genuinely_out_of_coverage_sample_is_nodata() {
    let dir = TestDir::new("f1-out-of-coverage");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    // A 5x5 reference aligned to the source origin: its last column and row have
    // no source pixel at all.
    write_f32(
        &reference,
        &[0.0; 25],
        5,
        5,
        // Same top-left corner as the source (y = 4), one cell larger each way.
        transform(0.0, 4.0, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 out-of-coverage output", &output, 5);
    assert_eq!(output[0], 1.0);
    assert_eq!(output[2 * 5], 9.0, "row 2, column 0");
    for row in 0..5 {
        assert_eq!(
            output[row * 5 + 4],
            NODATA_F32,
            "column 4 has no source pixel (row {row})"
        );
    }
    for column in 0..5 {
        assert_eq!(
            output[4 * 5 + column],
            NODATA_F32,
            "row 4 has no source pixel (column {column})"
        );
    }
}

#[test]
fn f1_out_of_coverage_without_nodata_still_fails() {
    let dir = TestDir::new("f1-out-of-coverage-nonodata");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), None);
    write_f32(&reference, &[0.0; 25], 5, 5, identity_transform(5), None);

    let report = prepare_bilinear(&reference, &source, &destination);
    println!("EVIDENCE f1 out-of-coverage without NoData report: {report}");
    assert_eq!(report["status"], "partial_failure");
    assert_eq!(
        report["operations"][0]["error"]["code"], "source_coverage_missing",
        "genuinely uncovered samples must still be reported, not invented"
    );
    assert!(
        !destination.exists(),
        "failed preparation must not leave an output"
    );
}

// ---------------------------------------------------------------------------
// floating-point boundary tolerance
// ---------------------------------------------------------------------------

#[test]
fn f1_near_centre_offset_within_tolerance_preserves_identity() {
    let dir = TestDir::new("f1-near-centre");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    // Round-off-sized offsets on both axes: 1e-13 of a pixel. Without a tolerance
    // the outermost centres would fetch a zero-ish-weight neighbour and lose the
    // last row and column again.
    write_f32(
        &reference,
        &[0.0; 16],
        4,
        4,
        transform(1e-13, 4.0 + 1e-13, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 near-centre output", &output, 4);
    assert_eq!(
        output, values,
        "sub-tolerance round-off must not create coverage loss"
    );
}

#[test]
fn f1_offset_above_tolerance_is_not_snapped() {
    let dir = TestDir::new("f1-above-tolerance");
    let source = dir.path.join("source.tif");
    let reference = dir.path.join("reference.tif");
    let destination = dir.path.join("prepared.tif");
    let values: Vec<f32> = (1..=16).map(|value| value as f32).collect();
    write_f32(&source, &values, 4, 4, identity_transform(4), Some("-9999"));
    // 1e-6 of a pixel is above the snap tolerance and is a genuine fractional
    // position, so interpolation must really happen.
    write_f32(
        &reference,
        &[0.0; 16],
        4,
        4,
        transform(1e-6, 4.0, 1.0, -1.0),
        None,
    );

    prepare_bilinear(&reference, &source, &destination);
    let output = band_f32(&destination);
    print_grid("EVIDENCE f1 above-tolerance output", &output, 4);
    // Row 0, column 2 samples 1e-6 of a pixel towards column 3 (values 3 and 4).
    let expected = 3.0 + 1e-6;
    assert!(
        (output[2] - expected).abs() < 1e-5,
        "interior sample must interpolate, got {} expected ~{expected}",
        output[2]
    );
    assert!(
        (output[2] - 3.0).abs() > 1e-7,
        "the offset must not be silently snapped away"
    );
    // The far column needs a tiny but non-zero weight from outside the source.
    assert_eq!(
        output[3], NODATA_F32,
        "a real (above-tolerance) out-of-bounds contribution stays invalid"
    );
}
