//! Writes a small synthetic flood-susceptibility dataset for trying the tools:
//!
//!     cargo run -p floodlens_core --example demo_data -- <folder>
//!
//! All rasters are in WGS 84 / UTM zone 46N (EPSG:32646) on a 60 x 40 grid of 30 m cells,
//! except `rainfall_coarse.tif` (90 m cells, offset), which needs FloodLens: Prepare Rasters.
//! `aoi.geojson` is a polygon in the same CRS. The values are invented, not real data.

use geotiff_reader::transform::GeoTransform;
use geotiff_writer::{CrsInfo, GeoTiffBuilder, HorizontalCrs};
use ndarray::Array2;
use std::path::Path;

const W: usize = 60;
const H: usize = 40;
const X0: f64 = 500_000.0;
const Y0: f64 = 2_600_000.0;

fn utm46() -> CrsInfo {
    CrsInfo {
        model_type: 1,
        raster_type: 1,
        horizontal: Some(HorizontalCrs {
            projected_epsg: Some(32646),
            geodetic_epsg: Some(4326),
            projection_citation: Some("WGS 84 / UTM zone 46N".into()),
            geodetic_citation: None,
        }),
        vertical: None,
    }
}

fn transform(x0: f64, y0: f64, cell: f64) -> GeoTransform {
    GeoTransform {
        origin_x: x0,
        pixel_width: cell,
        skew_x: 0.0,
        origin_y: y0,
        skew_y: 0.0,
        pixel_height: -cell,
    }
}

fn f32_raster(
    dir: &Path,
    name: &str,
    w: usize,
    h: usize,
    t: GeoTransform,
    f: impl Fn(usize, usize) -> f32,
) {
    let data = Array2::from_shape_fn((h, w), |(r, c)| f(r, c));
    GeoTiffBuilder::new(w as u32, h as u32)
        .crs(utm46())
        .transformation_matrix(t.to_transformation_matrix())
        .nodata("-9999")
        .write_2d(dir.join(name), data.view())
        .expect("write raster");
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: demo_data <folder>");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).expect("create folder");
    let grid = transform(X0, Y0, 30.0);
    // A river runs north-south near column 15; land rises to the east.
    let river = |c: usize| ((c as f64 - 15.0).abs() * 30.0) as f32;
    f32_raster(dir, "slope.tif", W, H, grid, |r, c| {
        (c as f32 * 0.5 + (r % 7) as f32 * 0.3).min(30.0)
    });
    f32_raster(dir, "dist_river.tif", W, H, grid, |_, c| river(c));
    f32_raster(dir, "elevation.tif", W, H, grid, |r, c| {
        5.0 + c as f32 * 1.5 + r as f32 * 0.2
    });
    // Rainfall on a coarser, shifted grid that still covers the reference grid.
    f32_raster(
        dir,
        "rainfall_coarse.tif",
        22,
        15,
        transform(X0 - 45.0, Y0 + 45.0, 90.0),
        |r, c| 1800.0 + r as f32 * 40.0 + c as f32 * 10.0,
    );
    let land = Array2::from_shape_fn((H, W), |(_, c)| {
        if c < 20 {
            1u8
        } else if c < 40 {
            2
        } else {
            3
        }
    });
    GeoTiffBuilder::new(W as u32, H as u32)
        .crs(utm46())
        .transformation_matrix(grid.to_transformation_matrix())
        .nodata("255")
        .write_2d(dir.join("landcover.tif"), land.view())
        .expect("write landcover");
    let (x1, y1) = (X0 + 30.0 * 5.0, Y0 - 30.0 * 5.0);
    let (x2, y2) = (X0 + 30.0 * 50.0, Y0 - 30.0 * 35.0);
    let aoi = format!(
        r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:32646"}}}},"features":[{{"type":"Feature","properties":{{"name":"Study area"}},"geometry":{{"type":"Polygon","coordinates":[[[{x1},{y1}],[{x2},{y1}],[{x2},{y2}],[{x1},{y2}],[{x1},{y1}]]]}}}}]}}"#
    );
    std::fs::write(dir.join("aoi.geojson"), aoi).expect("write aoi");
    println!("Wrote the FloodLens demo dataset to {}", dir.display());
}
