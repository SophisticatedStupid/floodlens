use geotiff_reader::transform::GeoTransform;
use geotiff_writer::GeoTiffBuilder;
use ndarray::Array2;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[test]
#[ignore = "resource smoke test; run explicitly with --ignored"]
fn phase6e_scaling_smoke_256_and_1024() {
    let root = TempDirGuard::new();
    for size in [256u32, 1024u32] {
        let case = root.path.join(format!("size-{size}"));
        fs::create_dir_all(&case).unwrap();
        let reference = case.join("reference.tif");
        let source = case.join("source.tif");
        let masked = case.join("masked.tif");
        let overlay = case.join("overlay.tif");
        let classified = case.join("classified.tif");
        let report = case.join("report.json");
        let aoi = case.join("aoi.geojson");
        let values = vec![1.0f32; (size as usize) * (size as usize)];

        let generation_start = Instant::now();
        write_raster(&reference, size, vec![0.0; values.len()], None);
        write_raster(&source, size, values, Some(-9999.0));
        fs::write(&aoi, format!(r#"{{"type":"Polygon","coordinates":[[[0,0],[{size},0],[{size},{size}],[0,{size}],[0,0]]]}}"#)).unwrap();
        let generation_ms = generation_start.elapsed().as_millis();

        let inspection_ms = timed_command(
            json!({"kind":"command","id":"inspect_rasters","params":{"raster_a":reference,"raster_b":source}}),
            "inspection",
        );
        let masking_ms = timed_command(
            json!({"kind":"command","id":"mask_rasters","params":{"reference_path":reference,"cell_selection":"center","aoi":{"path":aoi,"format":"geojson","crs_epsg":4326,"feature_policy":"all"},"inputs":[{"path":source,"destination":masked}]}}),
            "masking",
        );
        let overlay_ms = timed_command(
            json!({"kind":"command","id":"weighted_overlay","params":{"reference_path":reference,"output_path":overlay,"output_nodata":-9999.0,"ahp":{"criteria":[{"id":"criterion","display_name":"Criterion","matrix_position":0}],"matrix":[[1.0]],"consistency_policy":"reject","allow_undefined_consistency":true},"criteria":[{"id":"criterion","display_name":"Criterion","raster_path":masked,"matrix_position":0,"standardization":{"method":"min_max","min":0.0,"max":1.0,"direction":"higher_is_more_susceptible"}}]}}),
            "overlay",
        );
        let classification_ms = timed_command(
            json!({"kind":"command","id":"classify_susceptibility","params":{"input_path":overlay,"output_path":classified,"report_path":report,"method":"equal_interval","class_count":2,"output_nodata":0}}),
            "classification",
        );

        let output = geotiff_reader::GeoTiffFile::open(&classified).unwrap();
        assert_eq!((output.width(), output.height()), (size, size));
        let values = output.read_band::<u8>(0).unwrap();
        assert_eq!(
            values.iter().filter(|value| **value == 1).count(),
            (size as usize) * (size as usize)
        );
        let checksum: u64 = values.iter().map(|value| u64::from(*value)).sum();
        eprintln!(
            "size={size} generation_ms={generation_ms} inspection_ms={inspection_ms} masking_ms={masking_ms} overlay_ms={overlay_ms} classification_ms={classification_ms} valid_cells={} checksum={checksum}",
            values.len()
        );
    }
}

fn timed_command(request: Value, label: &str) -> u128 {
    let input = format!("{}\n", serde_json::to_string(&request).unwrap());
    let start = Instant::now();
    let mut child = Command::new(executable_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let elapsed = start.elapsed().as_millis();
    assert!(
        output.status.success(),
        "{label} request={input} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_str(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert!(response.get("ok").is_some(), "{label} response={response}");
    elapsed
}

fn write_raster(path: &Path, size: u32, values: Vec<f32>, nodata: Option<f32>) {
    let transform = GeoTransform {
        origin_x: 0.0,
        pixel_width: 1.0,
        skew_x: 0.0,
        origin_y: size as f64,
        skew_y: 0.0,
        pixel_height: -1.0,
    };
    let data = Array2::from_shape_vec((size as usize, size as usize), values).unwrap();
    let mut builder = GeoTiffBuilder::new(size, size)
        .epsg(4326)
        .transformation_matrix(transform.to_transformation_matrix());
    if let Some(nodata) = nodata {
        builder = builder.nodata(&nodata.to_string());
    }
    builder.write_2d(path, data.view()).unwrap();
}

fn executable_path() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_floodlens_core")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/floodlens_core.exe")
        })
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new() -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "floodlens phase6e scaling {} {timestamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
