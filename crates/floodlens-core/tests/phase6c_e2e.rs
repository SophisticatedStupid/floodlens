use geo_types::{LineString, Polygon};
use geopackage::core::types::GeometryType;
use geopackage::{GeoPackage, GeometrySpec, NewFeature, TableSchemaBuilder};
use geotiff_reader::{GeoTiffFile, transform::GeoTransform};
use geotiff_writer::GeoTiffBuilder;
use ndarray::Array2;
use serde_json::{Value, json};
use shapefile::dbase::{Record, TableWriterBuilder};
use shapefile::{Point as ShpPoint, Polygon as ShpPolygon, PolygonRing, Writer};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use std::time::{SystemTime, UNIX_EPOCH};

const WIDTH: u32 = 4;
const HEIGHT: u32 = 4;
const NODATA: f32 = -9999.0;

#[test]
fn phase6c_known_answer_pipeline_through_production_protocol() {
    let guard = TempDirGuard::new();
    let root = guard.path.clone();
    fs::create_dir_all(&root).unwrap();
    let reference = root.join("reference grid Ω.tif");
    let source_a = root.join("criterion A Ω.tif");
    let source_b = root.join("criterion B Ω.tif");
    let prepared_a = root.join("prepared A.tif");
    let prepared_b = root.join("prepared B.tif");
    let masked_a = root.join("masked A.tif");
    let masked_b = root.join("masked B.tif");
    let aoi = root.join("analysis area.geojson");
    let overlay = root.join("continuous susceptibility.tif");
    let classified = root.join("classified susceptibility.tif");
    let report = root.join("reproducible report.json");

    write_raster(&reference, vec![0.0; 16], None);
    write_raster(
        &source_a,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
    );
    write_raster(
        &source_b,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
    );
    fs::write(
        &aoi,
        r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[2,0],[2,4],[0,4],[0,0]]]}}]}"#,
    )
    .unwrap();

    let status = run_status();
    assert_eq!(status["ok"]["message"], "FloodLens core is running.");

    let inspection = run_command(json!({
        "kind":"command","id":"inspect_rasters","params":{"raster_a":reference,"raster_b":source_a}
    }));
    assert_eq!(
        inspection["ok"]["validation"]["crs_equivalence"]["status"],
        "pass"
    );
    assert_eq!(
        inspection["ok"]["validation"]["identical_grid_alignment"]["status"],
        "pass"
    );

    let preparation = run_command(json!({
        "kind":"command","id":"prepare_rasters","params":{
            "reference_path":reference,"extent_policy":"reference_grid","inputs":[
                {"path":source_a,"destination":prepared_a,"data_kind":"continuous","resampling":"nearest"},
                {"path":source_b,"destination":prepared_b,"data_kind":"continuous","resampling":"nearest"}
            ]
        }
    }));
    assert_eq!(preparation["ok"]["status"], "success");
    assert_transform(&GeoTiffFile::open(&prepared_a).unwrap());
    assert_transform(&GeoTiffFile::open(&prepared_b).unwrap());

    let masking = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":aoi,"format":"geojson","crs_epsg":4326,"feature_policy":"all"},
            "inputs":[{"path":prepared_a,"destination":masked_a},{"path":prepared_b,"destination":masked_b}]
        }
    }));
    assert_eq!(masking["ok"]["status"], "success");
    assert_eq!(
        masking["ok"]["operations"][0]["processing_decisions"]["coverage"],
        "partial"
    );
    assert_eq!(
        masking["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        8
    );
    assert_transform(&GeoTiffFile::open(&masked_a).unwrap());
    assert_transform(&GeoTiffFile::open(&masked_b).unwrap());

    let ahp = run_command(json!({
        "kind":"command","id":"ahp_weights","params":{
            "criteria":[
                {"id":"criterion_a","display_name":"Criterion A","matrix_position":0},
                {"id":"criterion_b","display_name":"Criterion B","matrix_position":1}
            ],
            "matrix":[[1.0,1.0],[1.0,1.0]],
            "consistency_policy":"reject","allow_undefined_consistency":true
        }
    }));
    assert_close(
        ahp["ok"]["weights"][0]["weight"].as_f64().unwrap(),
        0.5,
        1e-12,
    );
    assert_close(
        ahp["ok"]["weights"][1]["weight"].as_f64().unwrap(),
        0.5,
        1e-12,
    );
    assert_close(ahp["ok"]["lambda_max"].as_f64().unwrap(), 2.0, 1e-12);
    assert_close(ahp["ok"]["consistency_index"].as_f64().unwrap(), 0.0, 1e-12);
    assert!(ahp["ok"]["consistency_ratio"].is_null());

    let provenance = json!({"pipeline":"phase6c-known-answer","ahp":ahp["ok"].clone(),"aoi_policy":"all","cell_selection":"center"});
    let overlay_result = run_command(json!({
        "kind":"command","id":"weighted_overlay","params":{
            "reference_path":reference,"output_path":overlay,"output_nodata":-9999.0,
            "ahp":{"criteria":[
                {"id":"criterion_a","display_name":"Criterion A","matrix_position":0},
                {"id":"criterion_b","display_name":"Criterion B","matrix_position":1}
            ],"matrix":[[1.0,1.0],[1.0,1.0]],"consistency_policy":"reject","allow_undefined_consistency":true},
            "criteria":[
                {"id":"criterion_a","display_name":"Criterion A","raster_path":masked_a,"matrix_position":0,"standardization":{"method":"min_max","min":1.0,"max":16.0,"direction":"higher_is_more_susceptible"}},
                {"id":"criterion_b","display_name":"Criterion B","raster_path":masked_b,"matrix_position":1,"standardization":{"method":"min_max","min":1.0,"max":16.0,"direction":"higher_is_more_susceptible"}}
            ]
        }
    }));
    assert_eq!(overlay_result["ok"]["status"], "success");
    assert_eq!(overlay_result["ok"]["processing_summary"]["valid_cells"], 8);

    let overlay_file = GeoTiffFile::open(&overlay).unwrap();
    assert_eq!(overlay_file.width(), WIDTH);
    assert_eq!(overlay_file.height(), HEIGHT);
    assert_eq!(overlay_file.epsg(), Some(4326));
    assert_eq!(overlay_file.nodata(), Some("-9999"));
    assert_transform(&overlay_file);
    let overlay_metadata = run_command(json!({
        "kind":"command","id":"inspect_rasters","params":{"raster_a":reference,"raster_b":overlay}
    }));
    assert_eq!(
        overlay_metadata["ok"]["rasters"]["b"]["data_types"][0],
        "Float64"
    );
    let overlay_values: Vec<f64> = overlay_file
        .read_band::<f64>(0)
        .unwrap()
        .iter()
        .copied()
        .collect();
    for row in 0..4 {
        for column in 0..4 {
            let index = row * 4 + column;
            if column < 2 {
                let raw = (index + 1) as f64;
                assert_close(overlay_values[index], (raw - 1.0) / 15.0, 1e-12);
            } else {
                assert_eq!(overlay_values[index], -9999.0);
            }
        }
    }

    let classification = run_command(json!({
        "kind":"command","id":"classify_susceptibility","params":{
            "input_path":overlay,"output_path":classified,"report_path":report,
            "method":"equal_interval","class_count":2,"output_nodata":0,
            "provenance":provenance
        }
    }));
    assert_eq!(classification["ok"]["outputs"]["report"]["written"], true);
    assert_eq!(
        classification["ok"]["classification"]["ranges"][0]["cell_count"],
        4
    );
    assert_eq!(
        classification["ok"]["classification"]["ranges"][1]["cell_count"],
        4
    );
    assert_eq!(classification["ok"]["nodata"]["input_nodata_cells"], 8);
    assert_eq!(
        classification["ok"]["provenance"]["pipeline"],
        "phase6c-known-answer"
    );

    let classified_file = GeoTiffFile::open(&classified).unwrap();
    assert_eq!(classified_file.width(), WIDTH);
    assert_eq!(classified_file.height(), HEIGHT);
    assert_eq!(classified_file.epsg(), Some(4326));
    assert_eq!(classified_file.nodata(), Some("0"));
    assert_transform(&classified_file);
    let classified_metadata = run_command(json!({
        "kind":"command","id":"inspect_rasters","params":{"raster_a":reference,"raster_b":classified}
    }));
    assert_eq!(
        classified_metadata["ok"]["rasters"]["b"]["data_types"][0],
        "UInt8"
    );
    assert_eq!(
        classified_file
            .read_band::<u8>(0)
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![1, 1, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 2, 2, 0, 0]
    );

    let saved_report: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(saved_report["outputs"]["report"]["written"], true);
    assert_eq!(
        saved_report["outputs"]["classified_raster"]["metadata"]["readable"],
        true
    );
}

#[test]
fn phase6c_protocol_and_failure_cases_are_structured() {
    let guard = TempDirGuard::new();
    let root = guard.path.clone();
    fs::create_dir_all(&root).unwrap();
    let raw = run_process(executable_path(), b"{not-json}\n");
    assert!(
        raw.status.success(),
        "malformed request stderr: {}",
        String::from_utf8_lossy(&raw.stderr)
    );
    assert!(
        parse_first_json(&raw.stdout)["error"]
            .as_str()
            .unwrap()
            .contains("Invalid JSON")
    );

    let unknown = run_command(json!({"kind":"command","id":"unknown_command","params":{}}));
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("Unsupported FloodLens request")
    );

    let input = root.join("all nodata input.tif");
    write_raster(&input, vec![NODATA; 16], Some(NODATA));
    let all_nodata = run_command(json!({
        "kind":"command","id":"classify_susceptibility","params":{
            "input_path":input,"output_path":root.join("all nodata output.tif"),"report_path":root.join("all nodata report.json"),"method":"equal_interval","class_count":2
        }
    }));
    assert_eq!(all_nodata["error"]["code"], "no_valid_pixels");

    let report_directory = root.join("report directory");
    fs::create_dir_all(&report_directory).unwrap();
    let valid_input = root.join("valid input.tif");
    write_raster(
        &valid_input,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
    );
    let partial_output = root.join("partial output.tif");
    let report_failure = run_command(json!({
        "kind":"command","id":"classify_susceptibility","params":{
            "input_path":valid_input,"output_path":partial_output,"report_path":report_directory,"method":"equal_interval","class_count":2,"overwrite":true
        }
    }));
    assert_eq!(report_failure["error"]["code"], "report_write_failed");
    assert_eq!(report_failure["error"]["classified_output_written"], true);
    assert!(
        partial_output.exists(),
        "report failure should identify the already-written classified output"
    );
}

#[test]
fn phase6d_aoi_holes_multipolygons_overlap_and_nodata() {
    let guard = TempDirGuard::new();
    let root = guard.path.clone();
    fs::create_dir_all(&root).unwrap();
    let reference = root.join("aoi adversarial reference.tif");
    let source = root.join("aoi adversarial source.tif");
    write_raster(&reference, vec![0.0; 16], None);
    write_raster(
        &source,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
    );

    let hole = root.join("hole.geojson");
    fs::write(&hole, r#"{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]],[[1,1],[3,1],[3,3],[1,3],[1,1]]]}}"#).unwrap();
    let hole_output = root.join("hole output.tif");
    let hole_result = run_mask(&reference, &source, &hole, &hole_output, "all");
    assert_eq!(
        hole_result["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        12
    );
    assert_eq!(
        read_u8_or_f32_mask(&hole_output),
        vec![
            1.0_f32,
            2.0,
            3.0,
            4.0,
            5.0,
            -9999.0_f32,
            -9999.0,
            8.0,
            9.0,
            -9999.0,
            -9999.0,
            12.0,
            13.0,
            14.0,
            15.0,
            16.0
        ]
    );

    let multipolygon = root.join("multipolygon.geojson");
    fs::write(&multipolygon, r#"{"type":"Feature","geometry":{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,1],[0,0]]],[[[3,3],[4,3],[4,4],[3,4],[3,3]]]]}}"#).unwrap();
    let multipolygon_output = root.join("multipolygon output.tif");
    let multipolygon_result = run_mask(
        &reference,
        &source,
        &multipolygon,
        &multipolygon_output,
        "all",
    );
    assert_eq!(
        multipolygon_result["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        2
    );
    assert_eq!(
        read_u8_or_f32_mask(&multipolygon_output),
        vec![
            -9999.0_f32,
            -9999.0,
            -9999.0,
            4.0,
            -9999.0,
            -9999.0,
            -9999.0,
            -9999.0,
            -9999.0,
            -9999.0,
            -9999.0,
            -9999.0,
            13.0,
            -9999.0,
            -9999.0,
            -9999.0
        ]
    );

    let outside = root.join("outside.geojson");
    fs::write(&outside, r#"{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[10,10],[11,10],[11,11],[10,11],[10,10]]]}}"#).unwrap();
    let outside_output = root.join("outside output.tif");
    let outside_result = run_mask(&reference, &source, &outside, &outside_output, "all");
    assert_eq!(
        outside_result["ok"]["operations"][0]["processing_decisions"]["coverage"],
        "none"
    );
    assert!(
        read_u8_or_f32_mask(&outside_output)
            .iter()
            .all(|value| *value == -9999.0)
    );

    let full = root.join("full.geojson");
    fs::write(&full, r#"{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]]]}}"#).unwrap();
    let nodata_source = root.join("source with internal nodata.tif");
    let mut values = (1..=16).map(|value| value as f32).collect::<Vec<_>>();
    values[5] = NODATA;
    write_raster(&nodata_source, values, Some(NODATA));
    let full_output = root.join("full output.tif");
    let full_result = run_mask(&reference, &nodata_source, &full, &full_output, "all");
    assert_eq!(
        full_result["ok"]["operations"][0]["processing_decisions"]["coverage"],
        "full"
    );
    assert_eq!(read_u8_or_f32_mask(&full_output)[5], -9999.0);
}

#[test]
fn phase6e_real_shapefile_and_geopackage_aoi_masks() {
    let guard = TempDirGuard::new();
    let root = guard.path.clone();
    fs::create_dir_all(&root).unwrap();
    let reference = root.join("real format reference.tif");
    let source = root.join("real format source.tif");
    write_raster(&reference, vec![0.0; 16], None);
    write_raster(
        &source,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
    );

    let shapefile_path = root.join("polygon aoi.shp");
    write_shapefile_fixture(&shapefile_path);
    let shapefile_output = root.join("shapefile mask.tif");
    let shapefile_result = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":shapefile_path,"format":"shapefile","feature_policy":"all"},
            "inputs":[{"path":source,"destination":shapefile_output}]
        }
    }));
    assert_eq!(shapefile_result["ok"]["status"], "success");
    assert_eq!(
        shapefile_result["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        8
    );
    assert_eq!(
        read_u8_or_f32_mask(&shapefile_output),
        expected_left_half_mask()
    );
    assert_transform(&GeoTiffFile::open(&shapefile_output).unwrap());

    let geopackage_path = root.join("polygon aoi.gpkg");
    write_geopackage_fixture(&geopackage_path);
    let geopackage_output = root.join("geopackage mask.tif");
    let geopackage_result = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":geopackage_path,"format":"geopackage","layer":"aoi","feature_policy":"all"},
            "inputs":[{"path":source,"destination":geopackage_output}]
        }
    }));
    assert_eq!(geopackage_result["ok"]["status"], "success");
    assert_eq!(
        geopackage_result["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        8
    );
    assert_eq!(
        read_u8_or_f32_mask(&geopackage_output),
        expected_left_half_mask()
    );
    assert_transform(&GeoTiffFile::open(&geopackage_output).unwrap());

    let missing_layer = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":geopackage_path,"format":"geopackage","layer":"missing","feature_policy":"all"},
            "inputs":[{"path":source,"destination":root.join("missing layer output.tif")}]
        }
    }));
    assert_eq!(missing_layer["error"]["code"], "layer_unreadable");

    let incomplete_shapefile = root.join("missing sidecar.shp");
    fs::write(&incomplete_shapefile, b"not a complete shapefile").unwrap();
    let incomplete = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":incomplete_shapefile,"format":"shapefile","feature_policy":"all"},
            "inputs":[{"path":source,"destination":root.join("incomplete output.tif")}]
        }
    }));
    assert_eq!(incomplete["error"]["code"], "incomplete_shapefile");

    let invalid_geopackage = root.join("invalid.gpkg");
    fs::write(&invalid_geopackage, b"not a geopackage").unwrap();
    let invalid = run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":invalid_geopackage,"format":"geopackage","layer":"aoi","feature_policy":"all"},
            "inputs":[{"path":source,"destination":root.join("invalid output.tif")}]
        }
    }));
    assert_eq!(invalid["error"]["code"], "geopackage_unreadable");
}

#[test]
fn phase6e_rotated_affine_mask_uses_full_pixel_center_transform() {
    let guard = TempDirGuard::new();
    let root = guard.path.clone();
    fs::create_dir_all(&root).unwrap();
    let reference = root.join("rotated reference.tif");
    let source = root.join("rotated source.tif");
    let transform = GeoTransform {
        origin_x: 0.0,
        pixel_width: 1.0,
        skew_x: 0.5,
        origin_y: 4.0,
        skew_y: 0.25,
        pixel_height: -1.0,
    };
    write_raster_with_transform(&reference, vec![0.0; 16], None, transform);
    write_raster_with_transform(
        &source,
        (1..=16).map(|value| value as f32).collect(),
        Some(NODATA),
        transform,
    );
    let aoi = root.join("rotated aoi.geojson");
    fs::write(&aoi, r#"{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[1,1],[2,1],[2,3],[1,3],[1,1]]]}}"#).unwrap();
    let output = root.join("rotated mask.tif");
    let result = run_mask(&reference, &source, &aoi, &output, "all");
    assert_eq!(
        result["ok"]["operations"][0]["processing_decisions"]["selected_cell_count"],
        2
    );
    let file = GeoTiffFile::open(&output).unwrap();
    let observed = file
        .read_band::<f32>(0)
        .unwrap()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    let mut expected = vec![NODATA; 16];
    expected[4] = 5.0;
    expected[8] = 9.0;
    assert_eq!(observed, expected);
    let observed_transform = file.transform().unwrap();
    assert_eq!(
        [
            observed_transform.origin_x,
            observed_transform.pixel_width,
            observed_transform.skew_x,
            observed_transform.origin_y,
            observed_transform.skew_y,
            observed_transform.pixel_height
        ],
        [0.0, 1.0, 0.5, 4.0, 0.25, -1.0]
    );
}

#[test]
#[ignore = "explicit scaling campaign; run with cargo test --test phase6c_e2e phase6e_scaling_smoke -- --ignored --nocapture"]
fn phase6e_scaling_smoke() {
    for size in [256u32, 1024u32] {
        let guard = TempDirGuard::new();
        let root = guard.path.clone();
        fs::create_dir_all(&root).unwrap();
        let reference = root.join(format!("reference {size}.tif"));
        let source = root.join(format!("source {size}.tif"));
        let prepared = root.join(format!("prepared {size}.tif"));
        let masked = root.join(format!("masked {size}.tif"));
        let overlay = root.join(format!("overlay {size}.tif"));
        let classified = root.join(format!("classified {size}.tif"));
        let report = root.join(format!("report {size}.json"));
        let aoi = root.join(format!("aoi {size}.geojson"));
        let values = vec![1.0f32; size as usize * size as usize];
        let generation_start = Instant::now();
        write_sized_raster(&reference, size, vec![0.0; values.len()], None);
        write_sized_raster(&source, size, values, Some(NODATA));
        fs::write(&aoi, format!(r#"{{"type":"Feature","geometry":{{"type":"Polygon","coordinates":[[[0,0],[{size},0],[{size},{size}],[0,{size}],[0,0]]]}}}}"#)).unwrap();
        let generation_ms = generation_start.elapsed().as_millis();
        let processing_start = Instant::now();
        run_command(
            json!({"kind":"command","id":"inspect_rasters","params":{"raster_a":reference,"raster_b":source}}),
        );
        run_command(
            json!({"kind":"command","id":"prepare_rasters","params":{"reference_path":reference,"inputs":[{"path":source,"destination":prepared,"data_kind":"continuous","resampling":"nearest"}]}}),
        );
        run_command(
            json!({"kind":"command","id":"mask_rasters","params":{"reference_path":reference,"aoi":{"path":aoi,"format":"geojson","crs_epsg":4326,"feature_policy":"all"},"inputs":[{"path":prepared,"destination":masked}]}}),
        );
        run_command(
            json!({"kind":"command","id":"weighted_overlay","params":{"reference_path":reference,"output_path":overlay,"output_nodata":-9999.0,"ahp":{"criteria":[{"id":"c","display_name":"C","matrix_position":0}],"matrix":[[1.0]],"consistency_policy":"reject","allow_undefined_consistency":true},"criteria":[{"id":"c","display_name":"C","raster_path":masked,"matrix_position":0,"standardization":{"method":"min_max","min":0.0,"max":1.0,"direction":"higher_is_more_susceptible"}}]}}),
        );
        run_command(
            json!({"kind":"command","id":"classify_susceptibility","params":{"input_path":overlay,"output_path":classified,"report_path":report,"method":"equal_interval","class_count":2,"output_nodata":0}}),
        );
        let processing_ms = processing_start.elapsed().as_millis();
        let output = GeoTiffFile::open(&classified).unwrap();
        let valid_count = output
            .read_band::<u8>(0)
            .unwrap()
            .iter()
            .filter(|value| **value != 0)
            .count();
        println!(
            "phase6e_scaling size={size} generation_ms={generation_ms} processing_ms={processing_ms} valid_cells={valid_count}"
        );
        assert_eq!(output.width(), size);
        assert_eq!(output.height(), size);
    }
}

fn write_shapefile_fixture(path: &Path) {
    let polygon = ShpPolygon::new(PolygonRing::Outer(vec![
        ShpPoint::new(0.0, 0.0),
        ShpPoint::new(2.0, 0.0),
        ShpPoint::new(2.0, 4.0),
        ShpPoint::new(0.0, 4.0),
        ShpPoint::new(0.0, 0.0),
    ]));
    {
        let mut writer = Writer::from_path(path, TableWriterBuilder::new()).unwrap();
        writer
            .write_shape_and_record(&polygon, &Record::default())
            .unwrap();
    }
    fs::write(
        path.with_extension("prj"),
        r#"GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]]"#,
    )
    .unwrap();
}

fn write_geopackage_fixture(path: &Path) {
    let package = GeoPackage::create(path).unwrap();
    package.add_epsg_srs(4326).unwrap();
    let layer = package
        .create_layer(
            &TableSchemaBuilder::new("aoi")
                .geometry(GeometrySpec::new(GeometryType::Polygon, 4326)),
        )
        .unwrap();
    let polygon = Polygon::new(
        LineString::from(vec![
            (0.0, 0.0),
            (2.0, 0.0),
            (2.0, 4.0),
            (0.0, 4.0),
            (0.0, 0.0),
        ]),
        vec![],
    );
    layer
        .write_all(vec![NewFeature::new(polygon, vec![])], 0)
        .unwrap();
}

fn run_mask(
    reference: &Path,
    source: &Path,
    aoi: &Path,
    destination: &Path,
    policy: &str,
) -> Value {
    run_command(json!({
        "kind":"command","id":"mask_rasters","params":{
            "reference_path":reference,"cell_selection":"center",
            "aoi":{"path":aoi,"format":"geojson","crs_epsg":4326,"feature_policy":policy},
            "inputs":[{"path":source,"destination":destination}]
        }
    }))
}

fn read_u8_or_f32_mask(path: &Path) -> Vec<f32> {
    let file = GeoTiffFile::open(path).unwrap();
    file.read_band::<f32>(0).unwrap().iter().copied().collect()
}

fn expected_left_half_mask() -> Vec<f32> {
    vec![
        1.0, 2.0, -9999.0, -9999.0, 5.0, 6.0, -9999.0, -9999.0, 9.0, 10.0, -9999.0, -9999.0, 13.0,
        14.0, -9999.0, -9999.0,
    ]
}

fn write_sized_raster(path: &Path, size: u32, values: Vec<f32>, nodata: Option<f32>) {
    let transform = GeoTransform {
        origin_x: 0.0,
        pixel_width: 1.0,
        skew_x: 0.0,
        origin_y: size as f64,
        skew_y: 0.0,
        pixel_height: -1.0,
    };
    let array = ndarray::Array2::from_shape_vec((size as usize, size as usize), values).unwrap();
    let mut builder = GeoTiffBuilder::new(size, size)
        .epsg(4326)
        .transformation_matrix(transform.to_transformation_matrix());
    if let Some(nodata) = nodata {
        builder = builder.nodata(&nodata.to_string());
    }
    builder.write_2d(path, array.view()).unwrap();
}

fn run_status() -> Value {
    let executable = executable_path();
    let output = run_process(executable, b"{\"kind\":\"command\",\"id\":\"status\"}\n");
    assert!(
        output.status.success(),
        "status stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The core CLI answers status itself, with no host request (it has no host).
    let lines: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "status must answer in one line");
    lines[0].clone()
}

fn run_command(request: Value) -> Value {
    let executable = executable_path();
    let input = format!("{}\n", serde_json::to_string(&request).unwrap());
    let output = run_process(executable, input.as_bytes());
    assert!(
        output.status.success(),
        "request={input}\nstderr={}\nstdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    parse_first_json(&output.stdout)
}

fn executable_path() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_floodlens_core")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/floodlens_core.exe")
        })
}

fn parse_first_json(output: &[u8]) -> Value {
    let line = String::from_utf8_lossy(output)
        .lines()
        .next()
        .unwrap()
        .to_owned();
    serde_json::from_str(&line).unwrap()
}

fn run_process(executable: PathBuf, input: &[u8]) -> std::process::Output {
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn write_raster(path: &Path, values: Vec<f32>, nodata: Option<f32>) {
    write_raster_with_transform(
        path,
        values,
        nodata,
        GeoTransform {
            origin_x: 0.0,
            pixel_width: 1.0,
            skew_x: 0.0,
            origin_y: 4.0,
            skew_y: 0.0,
            pixel_height: -1.0,
        },
    );
}

fn write_raster_with_transform(
    path: &Path,
    values: Vec<f32>,
    nodata: Option<f32>,
    transform: GeoTransform,
) {
    let array = Array2::from_shape_vec((4, 4), values).unwrap();
    let mut builder = GeoTiffBuilder::new(4, 4)
        .epsg(4326)
        .transformation_matrix(transform.to_transformation_matrix());
    if let Some(nodata) = nodata {
        builder = builder.nodata(&nodata.to_string());
    }
    builder.write_2d(path, array.view()).unwrap();
}

fn assert_close(left: f64, right: f64, tolerance: f64) {
    assert!(
        (left - right).abs() <= tolerance,
        "left={left}, right={right}"
    );
}

fn assert_transform(file: &GeoTiffFile) {
    let transform = file.transform().unwrap();
    assert_eq!(
        [
            transform.origin_x,
            transform.pixel_width,
            transform.skew_x,
            transform.origin_y,
            transform.skew_y,
            transform.pixel_height,
        ],
        [0.0, 1.0, 0.0, 4.0, 0.0, -1.0]
    );
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new() -> Self {
        Self { path: test_root() }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn test_root() -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "floodlens phase6c Ω {} {}",
        std::process::id(),
        timestamp
    ))
}
