//! Phase 9 regression tests for the remaining Phase 8A findings fixed in the RustGIS
//! plugin port: F7 (memory budget).

use floodlens_core::{DEFAULT_MAX_CELLS, prepare_rasters};
use geotiff_reader::transform::GeoTransform;
use geotiff_writer::{CrsInfo, GeoTiffBuilder, HorizontalCrs};
use ndarray::Array2;
use serde_json::json;
use std::path::PathBuf;

fn scratch(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "floodlens-phase9-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_u8(path: &PathBuf, width: usize, height: usize) {
    let crs = CrsInfo {
        model_type: 2,
        raster_type: 1,
        horizontal: Some(HorizontalCrs {
            projected_epsg: None,
            geodetic_epsg: Some(4326),
            projection_citation: None,
            geodetic_citation: None,
        }),
        vertical: None,
    };
    let transform = GeoTransform {
        origin_x: 0.0,
        pixel_width: 0.001,
        skew_x: 0.0,
        origin_y: 5.0,
        skew_y: 0.0,
        pixel_height: -0.001,
    };
    GeoTiffBuilder::new(width as u32, height as u32)
        .crs(crs)
        .transformation_matrix(transform.to_transformation_matrix())
        .nodata("255")
        .write_2d(path, Array2::<u8>::zeros((height, width)).view())
        .unwrap();
}

#[test]
fn f7_raster_past_the_cell_budget_is_refused_before_reading() {
    let dir = scratch("f7");
    let big = dir.join("big.tif");
    // One row more than the default 5,000 x 5,000 budget.
    write_u8(&big, 5_000, 5_001);
    const { assert!(5_000 * 5_001 > DEFAULT_MAX_CELLS) };
    let result = prepare_rasters(&json!({
        "reference_path": big,
        "inputs": [{"path": big, "destination": dir.join("out.tif"), "data_kind": "categorical", "resampling": "nearest"}]
    }));
    let error = result.expect_err("an over-budget reference is refused");
    assert!(
        error["message"].as_str().unwrap().contains("cell budget"),
        "{error}"
    );
    assert_eq!(error["code"], "raster_too_large");
    assert!(!dir.join("out.tif").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
