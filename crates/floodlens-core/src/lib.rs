use geo::{Area, Contains, Validation};
use geo_types::{Geometry, Point, Polygon};
use geojson::{GeoJson, GeometryValue};
use geopackage::GeoPackage;
use geotiff_reader::{GeoTiffFile, transform::GeoTransform};
use geotiff_writer::GeoTiffBuilder;
use ndarray::Array2;
use serde_json::{Value, json};
use shapefile::Shape;
use std::path::{Component, Path, PathBuf};

pub const ABSOLUTE_TOLERANCE: f64 = 1e-9;
pub const RELATIVE_TOLERANCE: f64 = 1e-12;

pub fn add(left: u64, right: u64) -> u64 {
    left + right
}

pub fn inspect_rasters(path_a: &str, path_b: &str) -> Value {
    let raster_a = inspect_one(Path::new(path_a));
    let raster_b = inspect_one(Path::new(path_b));
    let validation = validate_pair(&raster_a, &raster_b);

    json!({
        "command": "inspect_rasters",
        "tolerances": {
            "absolute": ABSOLUTE_TOLERANCE,
            "relative": RELATIVE_TOLERANCE,
            "formula": "abs(a-b) <= absolute + relative * max(abs(a), abs(b))"
        },
        "rasters": { "a": raster_a, "b": raster_b },
        "validation": validation
    })
}

pub fn prepare_rasters(params: &Value) -> Result<Value, Value> {
    let reference_path = required_string(params, "reference_path")?;
    let extent_policy = params["extent_policy"].as_str().unwrap_or("reference_grid");
    if extent_policy != "reference_grid" {
        return Err(operation_error(
            "unsupported_extent_policy",
            "Only extent_policy=reference_grid is supported; the reference grid is never silently expanded.",
        ));
    }
    let overwrite = params["overwrite"].as_bool().unwrap_or(false);
    let inputs = params["inputs"].as_array().ok_or_else(|| {
        operation_error(
            "invalid_request",
            "prepare_rasters requires a non-empty params.inputs array.",
        )
    })?;
    if inputs.is_empty() {
        return Err(operation_error(
            "invalid_request",
            "prepare_rasters requires at least one input raster.",
        ));
    }

    let reference = load_preparation_source(Path::new(reference_path)).map_err(|error| {
        operation_error(error.code, format!("Reference raster: {}", error.message))
    })?;
    if reference.crs.is_none() {
        return Err(operation_error(
            "reference_crs_missing",
            "The reference raster has no verified CRS; reprojection or alignment cannot be established.",
        ));
    }
    if reference.transform.is_none() {
        return Err(operation_error(
            "reference_transform_missing",
            "The reference raster has no complete affine transform.",
        ));
    }

    let mut operations = Vec::with_capacity(inputs.len());
    for input in inputs {
        let operation = parse_preparation_operation(input, overwrite)?;
        if same_path(Path::new(reference_path), &operation.destination) {
            return Err(operation_error(
                "destination_is_reference",
                "Preparation outputs must not overwrite the reference raster.",
            ));
        }
        operations.push(operation);
    }
    let batch_paths: Vec<(PathBuf, PathBuf)> = operations
        .iter()
        .map(|operation| (operation.input.clone(), operation.destination.clone()))
        .collect();
    validate_batch_destinations(Path::new(reference_path), &batch_paths)?;

    let mut results = Vec::with_capacity(operations.len());
    for operation in operations {
        let source = match load_preparation_source(&operation.input) {
            Ok(source) => source,
            Err(error) => {
                results.push(json!({
                    "status": "fail",
                    "input": operation.input,
                    "destination": operation.destination,
                    "error": { "code": error.code, "message": error.message }
                }));
                continue;
            }
        };
        if source.crs.is_none() {
            results.push(failed_preparation(
                &operation,
                "source_crs_missing",
                "The source raster has no verified CRS; it will not be relabeled or treated as WGS84.",
            ));
            continue;
        }
        if !same_crs(&source, &reference) {
            results.push(failed_preparation(
                &operation,
                "crs_mismatch",
                "Source and reference CRS definitions differ. Reprojection is not implemented, so no transformation is attempted.",
            ));
            continue;
        }
        if operation.resampling == "bilinear" && !source.data_type.is_float() {
            results.push(failed_preparation(
                &operation,
                "unsupported_resampling",
                "Bilinear resampling is supported only for Float32 and Float64 source rasters.",
            ));
            continue;
        }
        if operation.data_kind == "categorical" && operation.resampling != "nearest" {
            results.push(failed_preparation(
                &operation,
                "unsupported_resampling",
                "Categorical rasters support nearest-neighbor resampling only.",
            ));
            continue;
        }
        if let Some(error) = prepare_one(&source, &reference, &operation) {
            results.push(json!({
                "status": "fail",
                "input": operation.input,
                "destination": operation.destination,
                "output_may_exist": matches!(error.code, "output_write_failed" | "output_verification_failed"),
                "resampling": operation.resampling,
                "error": { "code": error.code, "message": error.message }
            }));
            continue;
        }
        let output = inspect_one(&operation.destination);
        results.push(json!({
            "status": "prepared",
            "input": operation.input,
            "destination": operation.destination,
            "grid": {
                "width": reference.width,
                "height": reference.height,
                "crs": reference.crs_value,
                "transform": reference.transform_array
            },
            "extent_policy": "reference_grid",
            "extent": reference.file.geo_bounds(),
            "resampling": operation.resampling,
            "data_kind": operation.data_kind,
            "processing_decisions": {
                "reprojected": false,
                "reference_grid_preserved": true,
                "source_preserved": true,
                "nodata_policy": "source NoData is propagated; uncovered target pixels require source NoData and remain NoData",
                "output_metadata": output
            }
        }));
    }

    Ok(json!({
        "command": "prepare_rasters",
        "status": if results.iter().all(|result| result["status"] == "prepared") { "success" } else { "partial_failure" },
        "reference": {
            "path": reference_path,
            "width": reference.width,
            "height": reference.height,
            "crs": reference.crs_value,
            "transform": reference.transform_array,
            "extent": reference.file.geo_bounds()
        },
        "extent_policy": "reference_grid",
        "reprojection": "unsupported",
        "operations": results
    }))
}

fn required_string<'a>(params: &'a Value, key: &str) -> Result<&'a str, Value> {
    match params[key].as_str() {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(operation_error(
            "invalid_request",
            format!("The request requires a non-empty {key} string."),
        )),
    }
}

fn operation_error(code: &str, message: impl Into<String>) -> Value {
    json!({ "code": code, "message": message.into() })
}

fn failed_preparation(operation: &PreparationOperation, code: &str, message: &str) -> Value {
    json!({
        "status": "fail",
        "input": operation.input,
        "destination": operation.destination,
        "resampling": operation.resampling,
        "error": { "code": code, "message": message }
    })
}

#[derive(Debug)]
struct PreparationOperation {
    input: PathBuf,
    destination: PathBuf,
    data_kind: String,
    resampling: String,
}

fn parse_preparation_operation(
    value: &Value,
    overwrite: bool,
) -> Result<PreparationOperation, Value> {
    let input = required_string(value, "path")?;
    let destination = required_string(value, "destination")?;
    let data_kind = required_string(value, "data_kind")?;
    let resampling = required_string(value, "resampling")?.to_ascii_lowercase();
    if !matches!(data_kind, "categorical" | "continuous") {
        return Err(operation_error(
            "invalid_data_kind",
            "data_kind must be categorical or continuous.",
        ));
    }
    if !matches!(resampling.as_str(), "nearest" | "bilinear") {
        return Err(operation_error(
            "unsupported_resampling",
            "Supported resampling methods are nearest and bilinear.",
        ));
    }
    let input = PathBuf::from(input);
    let destination = PathBuf::from(destination);
    if same_path(&input, &destination) {
        return Err(operation_error(
            "destination_is_source",
            "Generated outputs must not overwrite an input raster.",
        ));
    }
    if destination.exists() && !overwrite {
        return Err(operation_error(
            "destination_exists",
            "The destination exists; set overwrite=true explicitly to replace it.",
        ));
    }
    Ok(PreparationOperation {
        input,
        destination,
        data_kind: data_kind.to_owned(),
        resampling,
    })
}

#[cfg(windows)]
fn is_verbatim_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(
                prefix.kind(),
                std::path::Prefix::Verbatim(_)
                    | std::path::Prefix::VerbatimUNC(_, _)
                    | std::path::Prefix::VerbatimDisk(_)
                    | std::path::Prefix::DeviceNS(_)
            )
    )
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    // Win32 drops trailing spaces and dots from ordinary path components; a
    // destination such as `out.tif.` is the same file as `out.tif`. Verbatim
    // paths are exempt, so their names stay literal.
    #[cfg(windows)]
    let trim_trailing = !is_verbatim_path(path);
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.has_root() {
                    normalized.push(component.as_os_str());
                }
            }
            #[cfg(windows)]
            Component::Normal(part) if trim_trailing => {
                let part = part.to_string_lossy();
                let trimmed = part.trim_end_matches([' ', '.']);
                if !trimmed.is_empty() {
                    normalized.push(trimmed);
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

// A comparable identity for a path: absolute, lexically normalized (so `.` and
// `..` are resolved even through directories that do not exist), then resolved
// against the filesystem where possible so symlinks and short names compare the
// same for files that do not exist yet. Windows paths compare case-insensitively.
fn path_identity(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let lexical = lexical_normalize(&absolute);
    let resolved = match std::fs::canonicalize(&lexical) {
        Ok(canonical) => canonical,
        Err(_) => match (lexical.parent(), lexical.file_name()) {
            (Some(parent), Some(name)) => std::fs::canonicalize(parent)
                .map(|canonical_parent| canonical_parent.join(name))
                .unwrap_or_else(|_| lexical.clone()),
            _ => lexical.clone(),
        },
    };
    #[cfg(windows)]
    {
        resolved.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        resolved.to_string_lossy().into_owned()
    }
}

fn same_path(first: &Path, second: &Path) -> bool {
    path_identity(first) == path_identity(second)
}

// Validates every destination in a batch before the first write. A destination
// must not be the reference, must not be any operation's input, must not be
// repeated in the batch, and must not be an existing directory.
fn validate_batch_destinations(
    reference: &Path,
    operations: &[(PathBuf, PathBuf)],
) -> Result<(), Value> {
    for (index, (_, destination)) in operations.iter().enumerate() {
        for (other_index, (_, other_destination)) in operations.iter().enumerate().skip(index + 1) {
            if same_path(destination, other_destination) {
                return Err(operation_error(
                    "duplicate_destination",
                    format!(
                        "Operations {} and {} write to the same destination: {}",
                        index + 1,
                        other_index + 1,
                        destination.display()
                    ),
                ));
            }
        }
    }

    for (index, (_, destination)) in operations.iter().enumerate() {
        if same_path(reference, destination) {
            return Err(operation_error(
                "destination_is_reference",
                "Batch outputs must not overwrite the reference raster.",
            ));
        }
        if destination.is_dir() {
            return Err(operation_error(
                "destination_is_directory",
                format!(
                    "Operation {} destination {} is an existing directory; it cannot be replaced by a raster.",
                    index + 1,
                    destination.display()
                ),
            ));
        }
        for (other_index, (input, _)) in operations.iter().enumerate() {
            if same_path(destination, input) {
                return Err(operation_error(
                    "destination_is_batch_input",
                    format!(
                        "Operation {} destination {} is the input of operation {}; batch outputs are checked before any write.",
                        index + 1,
                        destination.display(),
                        other_index + 1
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct PreparationError {
    code: &'static str,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparationDataType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
}

impl PreparationDataType {
    fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    /// Whether an integer type holds `value` exactly (floats hold every parsed value).
    fn holds(self, value: f64) -> bool {
        let (min, max) = match self {
            Self::U8 => (0.0, f64::from(u8::MAX)),
            Self::I8 => (f64::from(i8::MIN), f64::from(i8::MAX)),
            Self::U16 => (0.0, f64::from(u16::MAX)),
            Self::I16 => (f64::from(i16::MIN), f64::from(i16::MAX)),
            Self::U32 => (0.0, f64::from(u32::MAX)),
            Self::I32 => (f64::from(i32::MIN), f64::from(i32::MAX)),
            // 2^64 and -2^63 are exact in f64; values past 2^53 are already rounded by parse.
            Self::U64 => (0.0, 18_446_744_073_709_551_615.0),
            Self::I64 => (-9_223_372_036_854_775_808.0, 9_223_372_036_854_775_807.0),
            Self::F32 | Self::F64 => return true,
        };
        value.fract() == 0.0 && value >= min && value <= max
    }
}

struct PreparationSource {
    file: GeoTiffFile,
    width: u32,
    height: u32,
    data_type: PreparationDataType,
    values: Vec<f64>,
    nodata_raw: Option<String>,
    nodata_value: Option<f64>,
    crs: Option<geotiff_reader::crs::CrsInfo>,
    crs_value: Value,
    transform: Option<GeoTransform>,
    transform_array: Option<[f64; 6]>,
}

fn load_preparation_source(path: &Path) -> Result<PreparationSource, PreparationError> {
    if !path.exists() {
        return Err(PreparationError {
            code: "file_missing",
            message: "The file does not exist.".into(),
        });
    }
    let file = GeoTiffFile::open(path).map_err(|error| PreparationError {
        code: "file_unreadable_or_malformed",
        message: error.to_string(),
    })?;
    if file.band_count() != 1 {
        return Err(PreparationError {
            code: "unsupported_band_count",
            message: "Preparation currently requires exactly one raster band per input.".into(),
        });
    }
    let ifd = file
        .tiff()
        .ifd(file.base_ifd_index())
        .map_err(|error| PreparationError {
            code: "metadata_unreadable",
            message: error.to_string(),
        })?;
    let bits = ifd.bits_per_sample().map_err(|error| PreparationError {
        code: "metadata_invalid",
        message: error.to_string(),
    })?;
    let formats = ifd.sample_format().map_err(|error| PreparationError {
        code: "metadata_invalid",
        message: error.to_string(),
    })?;
    let type_name = per_band_types(&bits, &formats, 1).map_err(|message| PreparationError {
        code: "unsupported_data_type",
        message,
    })?[0]
        .clone();
    let data_type = parse_preparation_type(&type_name).ok_or_else(|| PreparationError {
        code: "unsupported_data_type",
        message: format!("The source data type {type_name} is not supported for preparation."),
    })?;
    // Phase 8A F7: every raster is held whole as f64 (8 bytes a cell, several at once in an
    // overlay), so a size past the budget is refused before it is read.
    let cells = u64::from(file.width()) * u64::from(file.height());
    let budget = max_cells();
    if cells > budget {
        return Err(PreparationError {
            code: "raster_too_large",
            message: format!(
                "The raster has {cells} cells ({} x {}), more than the {budget}-cell budget (about {} MB a raster in memory). Clip it to the area of interest or coarsen it first, or raise FLOODLENS_MAX_CELLS if the machine has the memory.",
                file.width(),
                file.height(),
                budget * 8 / 1_000_000
            ),
        });
    }
    let values = read_values(&file, data_type).map_err(|message| PreparationError {
        code: "raster_data_unreadable",
        message,
    })?;
    let nodata_raw = file.nodata().map(str::to_owned);
    let nodata_value = nodata_raw
        .as_deref()
        .and_then(|value| value.trim().parse::<f64>().ok());
    // Phase 8A F6: an integer raster's NoData must be a whole number its type can hold, or
    // no output could carry it; refuse it here rather than failing late at the write.
    if let Some(nodata) = nodata_value
        && !data_type.holds(nodata)
    {
        return Err(PreparationError {
            code: "unsupported_nodata",
            message: format!(
                "The NoData value {nodata} is not representable in the raster's {} type.",
                preparation_type_name(data_type)
            ),
        });
    }
    let crs = (file.crs().crs_kind() != geotiff_reader::crs::CrsKind::Unspecified)
        .then(|| file.crs().clone());
    let transform = file.transform().copied();
    Ok(PreparationSource {
        width: file.width(),
        height: file.height(),
        crs_value: json!({
            "present": crs.is_some(),
            "epsg": file.epsg(),
            "definition": crs.as_ref().map(|value| format!("{:?}", value.crs_kind()))
        }),
        transform_array: transform.as_ref().map(transform_array),
        file,
        data_type,
        values,
        nodata_raw,
        nodata_value,
        crs,
        transform,
    })
}

/// The default largest raster, in cells, that is read into memory: 5,000 x 5,000.
pub const DEFAULT_MAX_CELLS: u64 = 25_000_000;

/// The cell budget: `FLOODLENS_MAX_CELLS` when it is a positive whole number, else the default.
fn max_cells() -> u64 {
    std::env::var("FLOODLENS_MAX_CELLS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_CELLS)
}

fn parse_preparation_type(name: &str) -> Option<PreparationDataType> {
    Some(match name {
        "UInt8" => PreparationDataType::U8,
        "Int8" => PreparationDataType::I8,
        "UInt16" => PreparationDataType::U16,
        "Int16" => PreparationDataType::I16,
        "UInt32" => PreparationDataType::U32,
        "Int32" => PreparationDataType::I32,
        "UInt64" => PreparationDataType::U64,
        "Int64" => PreparationDataType::I64,
        "Float32" => PreparationDataType::F32,
        "Float64" => PreparationDataType::F64,
        _ => return None,
    })
}

fn read_values(file: &GeoTiffFile, data_type: PreparationDataType) -> Result<Vec<f64>, String> {
    macro_rules! read {
        ($type:ty) => {{
            let data = file
                .read_band::<$type>(0)
                .map_err(|error| error.to_string())?;
            Ok(data.iter().map(|value| *value as f64).collect())
        }};
    }
    match data_type {
        PreparationDataType::U8 => read!(u8),
        PreparationDataType::I8 => read!(i8),
        PreparationDataType::U16 => read!(u16),
        PreparationDataType::I16 => read!(i16),
        PreparationDataType::U32 => read!(u32),
        PreparationDataType::I32 => read!(i32),
        PreparationDataType::U64 | PreparationDataType::I64 => Err(
            "UInt64 and Int64 raster samples are rejected because this processing path uses f64 and cannot preserve all integer values exactly.".into(),
        ),
        PreparationDataType::F32 => read!(f32),
        PreparationDataType::F64 => read!(f64),
    }
}

fn prepare_one(
    source: &PreparationSource,
    reference: &PreparationSource,
    operation: &PreparationOperation,
) -> Option<PreparationError> {
    let Some(reference_transform) = reference.transform else {
        return Some(PreparationError {
            code: "reference_transform_missing",
            message: "The reference transform is unavailable.".into(),
        });
    };
    let Some(source_transform) = source.transform else {
        return Some(PreparationError {
            code: "source_transform_missing",
            message: "The source transform is unavailable.".into(),
        });
    };
    let mut output = Vec::with_capacity((reference.width as usize) * (reference.height as usize));
    for row in 0..reference.height as usize {
        for column in 0..reference.width as usize {
            let map = reference_transform.pixel_to_geo(column as f64 + 0.5, row as f64 + 0.5);
            let source_pixel = source_transform.geo_to_pixel(map.0, map.1);
            let value = source_pixel.and_then(|pixel| {
                if operation.resampling == "nearest" {
                    sample_nearest(source, pixel.0, pixel.1)
                } else {
                    sample_bilinear(source, pixel.0, pixel.1)
                }
            });
            match value {
                Some(value) => output.push(value),
                None => match source.nodata_value {
                    Some(nodata) => output.push(nodata),
                    None => {
                        return Some(PreparationError {
                            code: "source_coverage_missing",
                            message: "The reference grid requests pixels outside source coverage, but the source has no numeric NoData value to preserve them safely.".into(),
                        });
                    }
                },
            }
        }
    }
    if let Err(message) = write_output(source, reference, &operation.destination, &output) {
        // A failed write leaves no partial file behind (Phase 8A F6).
        let _ = std::fs::remove_file(&operation.destination);
        return Some(PreparationError {
            code: "output_write_failed",
            message,
        });
    }
    if let Err(message) = verify_output_metadata(
        &operation.destination,
        reference,
        preparation_type_name(source.data_type),
        source.nodata_raw.as_deref(),
    ) {
        return Some(PreparationError {
            code: "output_verification_failed",
            message,
        });
    }
    None
}

fn sample_nearest(source: &PreparationSource, column: f64, row: f64) -> Option<f64> {
    let column = (column - 0.5).round() as isize;
    let row = (row - 0.5).round() as isize;
    sample_index(source, column, row)
}

fn sample_bilinear(source: &PreparationSource, column: f64, row: f64) -> Option<f64> {
    let column = column - 0.5;
    let row = row - 0.5;
    let (column0, dx) = stencil_axis(column);
    let (row0, dy) = stencil_axis(row);
    // Only neighbours with a positive weight are read (Phase 8A F1): on an identity grid the
    // last column and row have a zero-weight neighbour past the edge, which must not turn the
    // sample into NoData. A positive-weight neighbour that is outside or NoData still does.
    let corners = [
        (column0, row0, (1.0 - dx) * (1.0 - dy)),
        (column0 + 1, row0, dx * (1.0 - dy)),
        (column0, row0 + 1, (1.0 - dx) * dy),
        (column0 + 1, row0 + 1, dx * dy),
    ];
    let mut sum = 0.0;
    for (c, r, weight) in corners {
        if weight > 0.0 {
            sum += sample_index(source, c, r)? * weight;
        }
    }
    Some(sum)
}

/// The stencil's first index on one axis and the fractional weight of the second, with
/// fractions within `ABSOLUTE_TOLERANCE` of a whole pixel snapped to it, so floating-point
/// noise in the transforms doesn't give a vanishing weight to a neighbour past the edge.
fn stencil_axis(position: f64) -> (isize, f64) {
    let nearest = position.round();
    if (position - nearest).abs() <= ABSOLUTE_TOLERANCE {
        return (nearest as isize, 0.0);
    }
    let first = position.floor();
    (first as isize, position - first)
}

fn sample_index(source: &PreparationSource, column: isize, row: isize) -> Option<f64> {
    if column < 0 || row < 0 || column >= source.width as isize || row >= source.height as isize {
        return None;
    }
    let value = source.values[row as usize * source.width as usize + column as usize];
    if source.nodata_value.is_some_and(|nodata| {
        (nodata.is_nan() && value.is_nan()) || (!nodata.is_nan() && value == nodata)
    }) {
        None
    } else {
        Some(value)
    }
}

fn write_output(
    source: &PreparationSource,
    reference: &PreparationSource,
    destination: &Path,
    values: &[f64],
) -> Result<(), String> {
    let mut builder = GeoTiffBuilder::new(reference.width, reference.height)
        .crs(reference.file.crs().clone())
        .transformation_matrix(reference_transform_matrix(
            reference
                .transform
                .ok_or("The reference transform is unavailable.")?,
        ));
    if let Some(nodata) = source.nodata_raw.as_deref() {
        builder = builder.nodata(nodata);
    }
    let shape = (reference.height as usize, reference.width as usize);
    macro_rules! write {
        ($type:ty) => {{
            let cast = values
                .iter()
                .map(|value| *value as $type)
                .collect::<Vec<_>>();
            let array = Array2::from_shape_vec(shape, cast).map_err(|error| error.to_string())?;
            builder
                .write_2d(destination, array.view())
                .map_err(|error| error.to_string())
        }};
    }
    match source.data_type {
        PreparationDataType::U8 => write!(u8),
        PreparationDataType::I8 => write!(i8),
        PreparationDataType::U16 => write!(u16),
        PreparationDataType::I16 => write!(i16),
        PreparationDataType::U32 => write!(u32),
        PreparationDataType::I32 => write!(i32),
        PreparationDataType::U64 => write!(u64),
        PreparationDataType::I64 => write!(i64),
        PreparationDataType::F32 => write!(f32),
        PreparationDataType::F64 => write!(f64),
    }
}

fn reference_transform_matrix(transform: GeoTransform) -> [f64; 16] {
    transform.to_transformation_matrix()
}

fn preparation_type_name(data_type: PreparationDataType) -> &'static str {
    match data_type {
        PreparationDataType::U8 => "UInt8",
        PreparationDataType::I8 => "Int8",
        PreparationDataType::U16 => "UInt16",
        PreparationDataType::I16 => "Int16",
        PreparationDataType::U32 => "UInt32",
        PreparationDataType::I32 => "Int32",
        PreparationDataType::U64 => "UInt64",
        PreparationDataType::I64 => "Int64",
        PreparationDataType::F32 => "Float32",
        PreparationDataType::F64 => "Float64",
    }
}

fn verify_output_metadata(
    path: &Path,
    reference: &PreparationSource,
    expected_type: &str,
    expected_nodata: Option<&str>,
) -> Result<Value, String> {
    let metadata = inspect_one(path);
    if metadata["readable"] != true {
        return Err(format!(
            "Output {} could not be reopened as a readable GeoTIFF.",
            path.display()
        ));
    }
    if metadata["width"] != reference.width || metadata["height"] != reference.height {
        return Err("Output dimensions do not match the reference grid.".into());
    }
    if metadata["transform"] != json!(reference.transform_array) {
        return Err("Output affine transform does not match the reference grid.".into());
    }
    if metadata["crs"]["present"] != reference.crs_value["present"]
        || metadata["crs"]["epsg"] != reference.crs_value["epsg"]
        || metadata["crs"]["definition"] != reference.crs_value["definition"]
    {
        return Err("Output CRS metadata does not match the reference grid.".into());
    }
    if metadata["data_types"]
        .as_array()
        .and_then(|types| types.first())
        .and_then(Value::as_str)
        != Some(expected_type)
    {
        return Err(format!(
            "Output data type does not match the expected {expected_type} type."
        ));
    }
    let output_nodata = &metadata["nodata"][0]["value"];
    match expected_nodata {
        Some(expected) => {
            if output_nodata["present"] != true || output_nodata["raw"] != expected {
                return Err(
                    "Output NoData metadata does not match the requested NoData value.".into(),
                );
            }
        }
        None if output_nodata["present"] == true => {
            return Err("Output unexpectedly contains NoData metadata.".into());
        }
        None => {}
    }
    Ok(metadata)
}

pub fn mask_rasters(params: &Value) -> Result<Value, Value> {
    let reference_path = required_string(params, "reference_path")?;
    if params["cell_selection"].as_str().unwrap_or("center") != "center" {
        return Err(operation_error(
            "unsupported_cell_selection",
            "Only cell_selection=center is implemented. Cell centers on AOI boundaries are treated as outside.",
        ));
    }
    let overwrite = params["overwrite"].as_bool().unwrap_or(false);
    let input_values = params["inputs"].as_array().ok_or_else(|| {
        operation_error(
            "invalid_request",
            "mask_rasters requires a non-empty params.inputs array.",
        )
    })?;
    if input_values.is_empty() {
        return Err(operation_error(
            "invalid_request",
            "mask_rasters requires at least one input raster.",
        ));
    }
    let reference = load_preparation_source(Path::new(reference_path)).map_err(|error| {
        operation_error(error.code, format!("Reference raster: {}", error.message))
    })?;
    let reference_epsg = verified_epsg(&reference).ok_or_else(|| {
        operation_error(
            "reference_crs_missing_or_unidentified",
            "The reference raster must have a verified EPSG CRS for AOI masking.",
        )
    })?;
    let aoi = load_aoi(&params["aoi"])?;
    if aoi.epsg != reference_epsg {
        return Err(operation_error(
            "aoi_crs_mismatch",
            format!(
                "AOI CRS EPSG:{} differs from reference raster EPSG:{}; reprojection is not implemented.",
                aoi.epsg, reference_epsg
            ),
        ));
    }

    let mut operations = Vec::with_capacity(input_values.len());
    for input in input_values {
        let input_path = required_string(input, "path")?;
        let destination = required_string(input, "destination")?;
        let input_path = PathBuf::from(input_path);
        let destination = PathBuf::from(destination);
        if same_path(&input_path, &destination)
            || same_path(Path::new(reference_path), &destination)
        {
            return Err(operation_error(
                "destination_is_source_or_reference",
                "Mask outputs must not overwrite an input or the reference raster.",
            ));
        }
        if destination.exists() && !overwrite {
            return Err(operation_error(
                "destination_exists",
                "The destination exists; set overwrite=true explicitly to replace it.",
            ));
        }
        operations.push((input_path, destination));
    }
    validate_batch_destinations(Path::new(reference_path), &operations)?;

    let mut results = Vec::with_capacity(operations.len());
    for (input, destination) in operations {
        let source = match load_preparation_source(&input) {
            Ok(source) => source,
            Err(error) => {
                results.push(json!({
                    "status": "fail",
                    "input": input,
                    "destination": destination,
                    "error": { "code": error.code, "message": error.message }
                }));
                continue;
            }
        };
        let Some(source_epsg) = verified_epsg(&source) else {
            results.push(mask_failure(
                &input,
                &destination,
                "source_crs_missing_or_unidentified",
                "The source raster has no verified EPSG CRS.",
            ));
            continue;
        };
        if source_epsg != reference_epsg || !same_crs(&source, &reference) {
            results.push(mask_failure(
                &input,
                &destination,
                "source_crs_mismatch",
                "The source raster CRS differs from the reference CRS; no reprojection is attempted.",
            ));
            continue;
        }
        if !same_grid(&source, &reference) {
            results.push(mask_failure(
                &input,
                &destination,
                "source_grid_mismatch",
                "Masking requires the source raster to already match the reference dimensions and all six affine-transform coefficients.",
            ));
            continue;
        }
        let Some(transform) = reference.transform else {
            results.push(mask_failure(
                &input,
                &destination,
                "reference_transform_missing",
                "The reference raster has no complete affine transform.",
            ));
            continue;
        };
        let mut values = source.values.clone();
        let mut selected_cells = 0usize;
        let mut masked_cells = 0usize;
        for row in 0..reference.height as usize {
            for column in 0..reference.width as usize {
                let map = transform.pixel_to_geo(column as f64 + 0.5, row as f64 + 0.5);
                if aoi.contains(map.0, map.1) {
                    selected_cells += 1;
                } else {
                    masked_cells += 1;
                    if let Some(nodata) = source.nodata_value {
                        values[row * reference.width as usize + column] = nodata;
                    }
                }
            }
        }
        if masked_cells > 0 && source.nodata_value.is_none() {
            results.push(mask_failure(
                &input,
                &destination,
                "source_nodata_missing_or_non_numeric",
                "Outside-AOI cells require a verified numeric source NoData value; no value is invented.",
            ));
            continue;
        }
        if let Err(error) = write_output(&source, &reference, &destination, &values) {
            let _ = std::fs::remove_file(&destination);
            results.push(mask_failure(
                &input,
                &destination,
                "output_write_failed",
                &error,
            ));
            continue;
        }
        if let Err(error) = verify_output_metadata(
            &destination,
            &reference,
            preparation_type_name(source.data_type),
            source.nodata_raw.as_deref(),
        ) {
            results.push(json!({
                "status": "fail",
                "input": input,
                "destination": destination,
                "output_may_exist": true,
                "error": { "code": "output_verification_failed", "message": error }
            }));
            continue;
        }
        results.push(json!({
            "status": "masked",
            "input": input,
            "destination": destination,
            "grid": {
                "width": reference.width,
                "height": reference.height,
                "transform": reference.transform_array,
                "crs": reference.crs_value
            },
            "aoi": aoi.report,
            "processing_decisions": {
                "cell_selection": "center",
                "boundary_centers": "outside",
                "outside_aoi": "source numeric NoData",
                "inside_aoi_nodata": "preserved",
                "reprojected": false,
                "source_preserved": true,
                "selected_cell_count": selected_cells,
                "masked_cell_count": masked_cells,
                "coverage": if selected_cells == 0 { "none" } else if masked_cells == 0 { "full" } else { "partial" }
            }
        }));
    }
    Ok(json!({
        "command": "mask_rasters",
        "status": if results.iter().all(|result| result["status"] == "masked") { "success" } else { "partial_failure" },
        "reference": {
            "path": reference_path,
            "width": reference.width,
            "height": reference.height,
            "transform": reference.transform_array,
            "crs": reference.crs_value,
            "extent": reference.file.geo_bounds()
        },
        "aoi": aoi.report,
        "operations": results
    }))
}

pub fn ahp_weights(params: &Value) -> Result<Value, Value> {
    let (report, inconsistent) = calculate_ahp(params)?;
    let policy = params["consistency_policy"].as_str().unwrap_or("reject");
    // Phase 8A F8: past n = 10 Saaty's random index is unavailable, so consistency can't be
    // verified. Under "reject" that is refused unless explicitly acknowledged, as in overlay.
    if report["consistency_status"] == "undefined_random_index_unavailable"
        && policy == "reject"
        && params["allow_undefined_consistency"] != Value::Bool(true)
    {
        return Err(json!({
            "code": "undefined_consistency_ratio",
            "message": "The consistency ratio is undefined for more than 10 criteria (no Saaty random index); set allow_undefined_consistency=true, or use consistency_policy=warn, to accept unverified weights.",
            "ahp": report
        }));
    }
    if inconsistent && policy == "reject" {
        return Err(json!({
            "code": "inconsistent_matrix",
            "message": "The consistency ratio is not below the 0.10 screening guideline.",
            "ahp": report
        }));
    }
    Ok(report)
}

pub fn weighted_overlay(params: &Value) -> Result<Value, Value> {
    let reference_path = required_string(params, "reference_path")?;
    let output_path = required_string(params, "output_path")?;
    let overwrite = params["overwrite"].as_bool().unwrap_or(false);
    let nodata_policy = params["nodata_policy"].as_str().unwrap_or("all_required");
    if nodata_policy != "all_required" {
        return Err(operation_error(
            "unsupported_nodata_policy",
            "Only nodata_policy=all_required is supported; NoData is never renormalized or replaced with zero.",
        ));
    }
    let output_nodata = params["output_nodata"].as_f64().ok_or_else(|| {
        operation_error(
            "invalid_output_nodata",
            "weighted_overlay requires a finite numeric output_nodata value.",
        )
    })?;
    if !output_nodata.is_finite() {
        return Err(operation_error(
            "invalid_output_nodata",
            "output_nodata must be finite.",
        ));
    }
    if (0.0..=1.0).contains(&output_nodata) {
        return Err(operation_error(
            "invalid_output_nodata",
            "output_nodata must not overlap the valid standardized susceptibility score range [0,1].",
        ));
    }
    let criteria = parse_overlay_criteria(&params["criteria"])?;
    let (ahp_report, inconsistent) = calculate_ahp(&params["ahp"])?;
    if ahp_report["consistency_ratio"].is_null()
        && params["ahp"]["allow_undefined_consistency"] != Value::Bool(true)
    {
        return Err(json!({
            "code": "undefined_consistency_ratio",
            "message": "Weighted overlay requires ahp.allow_undefined_consistency=true when the consistency ratio is undefined.",
            "ahp": ahp_report
        }));
    }
    if inconsistent
        && params["ahp"]["consistency_policy"]
            .as_str()
            .unwrap_or("reject")
            == "reject"
    {
        return Err(json!({
            "code": "inconsistent_matrix",
            "message": "The AHP consistency ratio is not below the 0.10 screening guideline.",
            "ahp": ahp_report
        }));
    }
    let ahp_criteria = parse_ahp_criteria(&params["ahp"]["criteria"])?;
    validate_overlay_criteria(&criteria, &ahp_criteria)?;

    let reference = load_preparation_source(Path::new(reference_path)).map_err(|error| {
        operation_error(error.code, format!("Reference raster: {}", error.message))
    })?;
    if verified_epsg(&reference).is_none() || reference.transform.is_none() {
        return Err(operation_error(
            "reference_grid_metadata_missing",
            "The reference raster must have a verified CRS and complete affine transform.",
        ));
    }
    let destination = PathBuf::from(output_path);
    if same_path(Path::new(reference_path), &destination) {
        return Err(operation_error(
            "destination_is_reference",
            "The overlay output must not overwrite the reference raster.",
        ));
    }
    if criteria
        .iter()
        .any(|criterion| same_path(&criterion.raster_path, &destination))
    {
        return Err(operation_error(
            "destination_is_criterion",
            "The overlay output must not overwrite a criterion raster.",
        ));
    }
    if destination.exists() && !overwrite {
        return Err(operation_error(
            "destination_exists",
            "The destination exists; set overwrite=true explicitly to replace it.",
        ));
    }

    let weights = ahp_weights_by_id(&ahp_report);
    let mut sources = Vec::with_capacity(criteria.len());
    for criterion in &criteria {
        let source = load_preparation_source(&criterion.raster_path).map_err(|error| {
            operation_error(
                error.code,
                format!("Criterion {}: {}", criterion.id, error.message),
            )
        })?;
        if !matches!(
            source.data_type,
            PreparationDataType::U8
                | PreparationDataType::I8
                | PreparationDataType::U16
                | PreparationDataType::I16
                | PreparationDataType::U32
                | PreparationDataType::I32
                | PreparationDataType::F32
                | PreparationDataType::F64
        ) {
            return Err(operation_error(
                "unsupported_data_type",
                format!(
                    "Criterion {} uses an integer type not safely supported by Float64 overlay accumulation.",
                    criterion.id
                ),
            ));
        }
        if source.nodata_raw.is_some() && source.nodata_value.is_none() {
            return Err(operation_error(
                "unsupported_nodata",
                format!(
                    "Criterion {} has a non-numeric NoData value that cannot be preserved by this overlay.",
                    criterion.id
                ),
            ));
        }
        if verified_epsg(&source).is_none()
            || !same_crs(&source, &reference)
            || !same_grid(&source, &reference)
        {
            return Err(operation_error(
                "criterion_grid_incompatible",
                format!(
                    "Criterion {} does not match the reference CRS, dimensions, or complete affine transform. Prepare it explicitly before overlay.",
                    criterion.id
                ),
            ));
        }
        sources.push(source);
    }

    let mut output_values = vec![output_nodata; reference.values.len()];
    let mut valid_cells = 0usize;
    let mut nodata_cells = 0usize;
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    for index in 0..output_values.len() {
        let mut score = 0.0;
        let mut missing = false;
        for (criterion, source) in criteria.iter().zip(sources.iter()) {
            let raw = source.values[index];
            if source_value_is_nodata(source, raw) {
                missing = true;
                break;
            }
            let standardized =
                standardize_value(raw, &criterion.standardization).map_err(|message| {
                    operation_error(
                        "standardization_failed",
                        format!("Criterion {} at pixel {}: {}", criterion.id, index, message),
                    )
                })?;
            let weighted = standardized * weights[&criterion.id];
            if !standardized.is_finite() || !weighted.is_finite() {
                return Err(operation_error(
                    "non_finite_overlay_value",
                    format!(
                        "Criterion {} produced a non-finite standardized or weighted value.",
                        criterion.id
                    ),
                ));
            }
            score += weighted;
        }
        if missing {
            nodata_cells += 1;
        } else {
            if !score.is_finite() {
                return Err(operation_error(
                    "non_finite_overlay_value",
                    "The overlay accumulation became non-finite.",
                ));
            }
            output_values[index] = score;
            valid_cells += 1;
            minimum = minimum.min(score);
            maximum = maximum.max(score);
        }
    }
    write_float_output(&reference, &destination, &output_values, output_nodata)
        .map_err(|message| operation_error("output_write_failed", message))?;
    let output_nodata_text = output_nodata.to_string();
    let output_metadata = verify_output_metadata(
        &destination,
        &reference,
        "Float64",
        Some(&output_nodata_text),
    )
    .map_err(|message| {
        json!({
            "code": "output_verification_failed",
            "message": message,
            "output_may_exist": true,
            "output": destination
        })
    })?;
    Ok(json!({
        "command": "weighted_overlay",
        "status": "success",
        "output": {
            "path": destination,
            "metadata": output_metadata
        },
        "reference_grid": {
            "width": reference.width,
            "height": reference.height,
            "transform": reference.transform_array,
            "crs": reference.crs_value,
            "extent": reference.file.geo_bounds()
        },
        "ahp": ahp_report,
        "criteria": criteria.iter().map(|criterion| criterion.report()).collect::<Vec<_>>(),
        "nodata_policy": "all_required",
        "output_nodata": output_nodata,
        "processing_summary": {
            "valid_cells": valid_cells,
            "nodata_cells": nodata_cells,
            "minimum": if valid_cells == 0 { Value::Null } else { json!(minimum) },
            "maximum": if valid_cells == 0 { Value::Null } else { json!(maximum) },
            "classification": false,
            "reprojected": false,
            "resampled": false
        }
    }))
}

#[derive(Clone)]
struct AhpCriterion {
    id: String,
    display_name: String,
    matrix_position: usize,
}

fn parse_ahp_criteria(value: &Value) -> Result<Vec<AhpCriterion>, Value> {
    let values = value
        .as_array()
        .ok_or_else(|| operation_error("invalid_criteria", "AHP criteria must be an array."))?;
    let mut criteria = Vec::with_capacity(values.len());
    let mut ids = std::collections::HashSet::new();
    for criterion in values {
        let id = required_string(criterion, "id")?.to_owned();
        let display_name = required_string(criterion, "display_name")?.to_owned();
        let matrix_position = criterion["matrix_position"]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| {
                operation_error(
                    "invalid_matrix_position",
                    format!("Criterion {id} requires a non-negative matrix_position."),
                )
            })?;
        if !ids.insert(id.clone()) {
            return Err(operation_error(
                "duplicate_criterion_id",
                format!("Criterion identifier {id} is duplicated."),
            ));
        }
        criteria.push(AhpCriterion {
            id,
            display_name,
            matrix_position,
        });
    }
    Ok(criteria)
}

fn calculate_ahp(params: &Value) -> Result<(Value, bool), Value> {
    let consistency_policy = params["consistency_policy"].as_str().unwrap_or("reject");
    if !matches!(consistency_policy, "reject" | "warn") {
        return Err(operation_error(
            "invalid_consistency_policy",
            "consistency_policy must be reject or warn.",
        ));
    }
    let criteria = parse_ahp_criteria(&params["criteria"])?;
    let matrix = params["matrix"].as_array().ok_or_else(|| {
        operation_error(
            "invalid_matrix",
            "AHP matrix must be a square numeric array.",
        )
    })?;
    let n = criteria.len();
    if n == 0
        || matrix.len() != n
        || criteria
            .iter()
            .map(|criterion| criterion.matrix_position)
            .collect::<std::collections::HashSet<_>>()
            .len()
            != n
        || criteria
            .iter()
            .any(|criterion| criterion.matrix_position >= n)
    {
        return Err(operation_error(
            "invalid_matrix_dimensions",
            "The AHP matrix and criterion positions must define the same non-empty square dimension.",
        ));
    }
    let mut values = vec![vec![0.0; n]; n];
    for (row, source_row) in matrix.iter().enumerate() {
        let source_row = source_row.as_array().ok_or_else(|| {
            operation_error("invalid_matrix", "Every AHP matrix row must be an array.")
        })?;
        if source_row.len() != n {
            return Err(operation_error(
                "invalid_matrix_dimensions",
                "The AHP matrix must be square.",
            ));
        }
        for (column, value) in source_row.iter().enumerate() {
            let value = value.as_f64().ok_or_else(|| {
                operation_error(
                    "invalid_matrix_entry",
                    "Every AHP matrix entry must be numeric.",
                )
            })?;
            if !value.is_finite() || value <= 0.0 {
                return Err(operation_error(
                    "invalid_matrix_entry",
                    "AHP matrix entries must be positive and finite.",
                ));
            }
            values[row][column] = value;
        }
    }
    for index in 0..n {
        if !close(values[index][index], 1.0) {
            return Err(operation_error(
                "invalid_matrix_diagonal",
                "Every AHP matrix diagonal entry must equal 1 within tolerance.",
            ));
        }
        for other in index + 1..n {
            if !close(values[index][other], 1.0 / values[other][index]) {
                return Err(operation_error(
                    "invalid_matrix_reciprocity",
                    format!(
                        "AHP entries ({index},{other}) and ({other},{index}) are not reciprocal within tolerance."
                    ),
                ));
            }
        }
    }
    let mut weights = vec![1.0 / n as f64; n];
    let mut converged = false;
    for _ in 0..10_000 {
        let mut next = vec![0.0; n];
        for row in 0..n {
            next[row] = values[row]
                .iter()
                .zip(weights.iter())
                .map(|(left, right)| left * right)
                .sum();
        }
        let total: f64 = next.iter().sum();
        if !total.is_finite() || total <= 0.0 {
            return Err(operation_error(
                "ahp_numerical_failure",
                "AHP power iteration produced a non-finite or non-positive normalization.",
            ));
        }
        for value in &mut next {
            *value /= total;
        }
        let difference: f64 = next
            .iter()
            .zip(weights.iter())
            .map(|(left, right)| (left - right).abs())
            .sum();
        weights = next;
        if difference <= 1e-12 {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(operation_error(
            "ahp_numerical_failure",
            "AHP power iteration did not converge within 10,000 iterations.",
        ));
    }
    let mut aw = vec![0.0; n];
    for row in 0..n {
        aw[row] = values[row]
            .iter()
            .zip(weights.iter())
            .map(|(left, right)| left * right)
            .sum();
    }
    let lambda_max = aw
        .iter()
        .zip(weights.iter())
        .map(|(left, right)| left / right)
        .sum::<f64>()
        / n as f64;
    let (ci, cr, consistency_status, inconsistent) = if n == 1 {
        (Some(0.0), None, "undefined_one_criterion", false)
    } else if let Some(random_index) = ahp_random_index(n) {
        let ci = (lambda_max - n as f64) / (n as f64 - 1.0);
        if random_index == 0.0 {
            (Some(ci), None, "undefined_random_index_zero", false)
        } else {
            let cr = ci / random_index;
            (
                Some(ci),
                Some(cr),
                if cr < 0.10 { "pass" } else { "inconsistent" },
                cr >= 0.10,
            )
        }
    } else {
        (None, None, "undefined_random_index_unavailable", false)
    };
    let mut ordered = criteria.clone();
    ordered.sort_by_key(|criterion| criterion.matrix_position);
    let weights_report: Vec<Value> = ordered
        .iter()
        .map(|criterion| {
            json!({
                "id": criterion.id,
                "display_name": criterion.display_name,
                "matrix_position": criterion.matrix_position,
                "weight": weights[criterion.matrix_position]
            })
        })
        .collect();
    Ok((
        json!({
            "criteria_count": n,
            "weights": weights_report,
            "lambda_max": lambda_max,
            "consistency_index": ci,
            "consistency_ratio": cr,
            "random_index_table": "Saaty RI: n=1 0.00, n=2 0.00, n=3 0.58, n=4 0.90, n=5 1.12, n=6 1.24, n=7 1.32, n=8 1.41, n=9 1.45, n=10 1.49",
            "consistency_status": consistency_status,
            "screening_guideline": "CR < 0.10",
            "consistency_policy": params["consistency_policy"].as_str().unwrap_or("reject")
        }),
        inconsistent,
    ))
}

fn ahp_random_index(n: usize) -> Option<f64> {
    [0.0, 0.0, 0.58, 0.90, 1.12, 1.24, 1.32, 1.41, 1.45, 1.49]
        .get(n - 1)
        .copied()
}

struct OverlayCriterion {
    id: String,
    display_name: String,
    raster_path: PathBuf,
    matrix_position: usize,
    standardization: Standardization,
}

impl OverlayCriterion {
    fn report(&self) -> Value {
        json!({
            "id": self.id,
            "display_name": self.display_name,
            "raster_path": self.raster_path,
            "matrix_position": self.matrix_position,
            "standardization": self.standardization.report()
        })
    }
}

enum Standardization {
    MinMax {
        min: f64,
        max: f64,
        reverse: bool,
        clamp: bool,
    },
    Categorical {
        table: Vec<(f64, f64)>,
    },
}

impl Standardization {
    fn report(&self) -> Value {
        match self {
            Self::MinMax {
                min,
                max,
                reverse,
                clamp,
            } => json!({"method":"min_max","min":min,"max":max,"reverse":reverse,"clamp":clamp}),
            Self::Categorical { table } => {
                json!({"method":"categorical","scores":table.iter().map(|(value,score)| json!({"value":value,"score":score})).collect::<Vec<_>>()})
            }
        }
    }
}

fn parse_overlay_criteria(value: &Value) -> Result<Vec<OverlayCriterion>, Value> {
    let values = value
        .as_array()
        .ok_or_else(|| operation_error("invalid_criteria", "Overlay criteria must be an array."))?;
    if values.is_empty() {
        return Err(operation_error(
            "missing_criteria",
            "At least one overlay criterion is required.",
        ));
    }
    let mut criteria = Vec::with_capacity(values.len());
    let mut ids = std::collections::HashSet::new();
    for value in values {
        let id = required_string(value, "id")?.to_owned();
        if !ids.insert(id.clone()) {
            return Err(operation_error(
                "duplicate_criterion_id",
                format!("Criterion identifier {id} is duplicated."),
            ));
        }
        let display_name = required_string(value, "display_name")?.to_owned();
        let raster_path = PathBuf::from(required_string(value, "raster_path")?);
        let matrix_position = value["matrix_position"]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| {
                operation_error(
                    "invalid_matrix_position",
                    format!("Criterion {id} requires matrix_position."),
                )
            })?;
        let standardization = parse_standardization(&value["standardization"], &id)?;
        criteria.push(OverlayCriterion {
            id,
            display_name,
            raster_path,
            matrix_position,
            standardization,
        });
    }
    Ok(criteria)
}

fn parse_standardization(value: &Value, criterion_id: &str) -> Result<Standardization, Value> {
    let method = required_string(value, "method")?;
    match method {
        "min_max" => {
            let min = value["min"].as_f64().ok_or_else(|| {
                operation_error(
                    "invalid_standardization",
                    format!("Criterion {criterion_id} requires numeric min."),
                )
            })?;
            let max = value["max"].as_f64().ok_or_else(|| {
                operation_error(
                    "invalid_standardization",
                    format!("Criterion {criterion_id} requires numeric max."),
                )
            })?;
            if !min.is_finite() || !max.is_finite() || max <= min {
                return Err(operation_error(
                    "invalid_standardization",
                    format!("Criterion {criterion_id} requires finite max > min."),
                ));
            }
            let direction = required_string(value, "direction")?;
            let reverse = match direction {
                "higher_is_more_susceptible" => false,
                "lower_is_more_susceptible" => true,
                _ => {
                    return Err(operation_error(
                        "invalid_direction",
                        "direction must explicitly identify higher or lower susceptibility.",
                    ));
                }
            };
            Ok(Standardization::MinMax {
                min,
                max,
                reverse,
                clamp: value["clamp"].as_bool().unwrap_or(false),
            })
        }
        "categorical" => {
            let scores = value["scores"].as_array().ok_or_else(|| {
                operation_error(
                    "invalid_standardization",
                    format!("Criterion {criterion_id} requires a scores array."),
                )
            })?;
            let mut table = Vec::with_capacity(scores.len());
            for score in scores {
                let raw = score["value"].as_f64().ok_or_else(|| {
                    operation_error(
                        "invalid_standardization",
                        "Categorical values must be numeric.",
                    )
                })?;
                let standardized = score["score"].as_f64().ok_or_else(|| {
                    operation_error(
                        "invalid_standardization",
                        "Categorical scores must be numeric.",
                    )
                })?;
                if !raw.is_finite()
                    || !standardized.is_finite()
                    || !(0.0..=1.0).contains(&standardized)
                    || table.iter().any(|(value, _)| *value == raw)
                {
                    return Err(operation_error(
                        "invalid_standardization",
                        "Categorical mappings must have finite unique values and scores in [0,1].",
                    ));
                }
                table.push((raw, standardized));
            }
            if table.is_empty() {
                return Err(operation_error(
                    "invalid_standardization",
                    "Categorical score mappings cannot be empty.",
                ));
            }
            Ok(Standardization::Categorical { table })
        }
        _ => Err(operation_error(
            "unsupported_standardization",
            "Supported standardization methods are min_max and categorical.",
        )),
    }
}

fn validate_overlay_criteria(
    criteria: &[OverlayCriterion],
    ahp: &[AhpCriterion],
) -> Result<(), Value> {
    if criteria.len() != ahp.len() {
        return Err(operation_error(
            "criterion_set_mismatch",
            "Overlay criteria and AHP criteria must contain the same identifiers.",
        ));
    }
    for criterion in criteria {
        let Some(ahp_criterion) = ahp.iter().find(|value| value.id == criterion.id) else {
            return Err(operation_error(
                "criterion_set_mismatch",
                format!(
                    "Criterion {} is missing from the AHP criteria.",
                    criterion.id
                ),
            ));
        };
        if criterion.matrix_position != ahp_criterion.matrix_position {
            return Err(operation_error(
                "matrix_position_mismatch",
                format!(
                    "Criterion {} has different matrix positions in overlay and AHP configuration.",
                    criterion.id
                ),
            ));
        }
    }
    Ok(())
}

fn ahp_weights_by_id(report: &Value) -> std::collections::HashMap<String, f64> {
    report["weights"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|value| Some((value["id"].as_str()?.to_owned(), value["weight"].as_f64()?)))
        .collect()
}

fn standardize_value(value: f64, standardization: &Standardization) -> Result<f64, String> {
    if !value.is_finite() {
        return Err("raw value is not finite".into());
    }
    match standardization {
        Standardization::MinMax {
            min,
            max,
            reverse,
            clamp,
        } => {
            if !*clamp && (value < *min || value > *max) {
                return Err(format!(
                    "raw value {value} is outside the declared [{min}, {max}] range"
                ));
            }
            let normalized = ((value - min) / (max - min)).clamp(0.0, 1.0);
            Ok(if *reverse {
                1.0 - normalized
            } else {
                normalized
            })
        }
        Standardization::Categorical { table } => table
            .iter()
            .find(|(raw, _)| *raw == value)
            .map(|(_, score)| *score)
            .ok_or_else(|| format!("no categorical score is defined for raw value {value}")),
    }
}

fn source_value_is_nodata(source: &PreparationSource, value: f64) -> bool {
    source.nodata_value.is_some_and(|nodata| {
        (nodata.is_nan() && value.is_nan()) || (!nodata.is_nan() && value == nodata)
    })
}

fn write_float_output(
    reference: &PreparationSource,
    destination: &Path,
    values: &[f64],
    nodata: f64,
) -> Result<(), String> {
    let builder = GeoTiffBuilder::new(reference.width, reference.height)
        .crs(reference.file.crs().clone())
        .transformation_matrix(
            reference
                .transform
                .ok_or("The reference transform is unavailable.")?
                .to_transformation_matrix(),
        )
        .nodata(&nodata.to_string());
    let array = Array2::from_shape_vec(
        (reference.height as usize, reference.width as usize),
        values.to_vec(),
    )
    .map_err(|error| error.to_string())?;
    builder
        .write_2d(destination, array.view())
        .map_err(|error| error.to_string())
}

pub fn classify_susceptibility(params: &Value) -> Result<Value, Value> {
    let input_path = PathBuf::from(required_string(params, "input_path")?);
    let output_path = PathBuf::from(required_string(params, "output_path")?);
    let report_path = PathBuf::from(required_string(params, "report_path")?);
    let overwrite = params["overwrite"].as_bool().unwrap_or(false);
    if same_path(&input_path, &output_path)
        || same_path(&input_path, &report_path)
        || same_path(&output_path, &report_path)
    {
        return Err(operation_error(
            "destination_is_input_or_duplicate",
            "Input, classified output, and report paths must be distinct.",
        ));
    }
    if (output_path.exists() || report_path.exists()) && !overwrite {
        return Err(operation_error(
            "destination_exists",
            "An output or report destination exists; set overwrite=true explicitly to replace it.",
        ));
    }
    let source = load_preparation_source(&input_path).map_err(|error| {
        operation_error(
            error.code,
            format!("Susceptibility input: {}", error.message),
        )
    })?;
    // Phase 8A F2: the classified raster is written on the input's grid, so its transform and
    // CRS must be known before any value is read; neither is invented.
    if source.transform.is_none() {
        return Err(operation_error(
            "input_transform_missing",
            "The susceptibility raster has no complete affine transform; the classified raster could not be placed.",
        ));
    }
    if source.crs.is_none() {
        return Err(operation_error(
            "input_crs_missing",
            "The susceptibility raster has no verified CRS; it will not be relabeled or treated as WGS84.",
        ));
    }
    if !matches!(
        source.data_type,
        PreparationDataType::U8
            | PreparationDataType::I8
            | PreparationDataType::U16
            | PreparationDataType::I16
            | PreparationDataType::U32
            | PreparationDataType::I32
            | PreparationDataType::F32
            | PreparationDataType::F64
    ) {
        return Err(operation_error(
            "unsupported_data_type",
            "Classification supports UInt8/16/32, Int8/16/32, Float32, and Float64 susceptibility rasters.",
        ));
    }
    if source.nodata_raw.is_some() && source.nodata_value.is_none() {
        return Err(operation_error(
            "unsupported_nodata",
            "The susceptibility raster has a non-numeric NoData value that cannot be preserved.",
        ));
    }
    let mut valid_values = Vec::new();
    let mut input_nodata_count = 0usize;
    for value in &source.values {
        if source_value_is_nodata(&source, *value) {
            input_nodata_count += 1;
        } else if !value.is_finite() {
            return Err(operation_error(
                "non_finite_valid_value",
                "A valid susceptibility pixel is non-finite; it cannot be classified.",
            ));
        } else {
            valid_values.push(*value);
        }
    }
    if valid_values.is_empty() {
        return Err(operation_error(
            "no_valid_pixels",
            "The susceptibility raster contains no valid finite pixels to classify.",
        ));
    }
    let method = required_string(params, "method")?;
    let classification = build_classification(method, params, &valid_values)?;
    let output_nodata = match params.get("output_nodata") {
        None => 0,
        Some(value) => value.as_u64().ok_or_else(|| {
            operation_error(
                "invalid_output_nodata",
                "output_nodata must be a non-negative integer representable by UInt8.",
            )
        })?,
    };
    if output_nodata > u8::MAX as u64
        || (1..=classification.class_count as u64).contains(&output_nodata)
    {
        return Err(operation_error(
            "invalid_output_nodata",
            "Classified output NoData must fit UInt8 and cannot collide with a valid class identifier.",
        ));
    }
    let labels = parse_class_labels(
        params["class_labels"].as_array(),
        classification.class_count,
    )?;
    let mut classified = vec![output_nodata as u8; source.values.len()];
    let mut class_counts = vec![0usize; classification.class_count];
    for (index, value) in source.values.iter().enumerate() {
        if source_value_is_nodata(&source, *value) {
            continue;
        }
        let class = class_for_value(*value, &classification.thresholds);
        classified[index] = class as u8;
        class_counts[class - 1] += 1;
    }
    write_classified_output(&source, &output_path, &classified, output_nodata as u8)
        .map_err(|message| operation_error("output_write_failed", message))?;
    let output_nodata_text = output_nodata.to_string();
    let output_metadata = verify_output_metadata(
        &output_path,
        &source,
        "UInt8",
        Some(&output_nodata_text),
    )
    .map_err(|message| json!({"code":"output_verification_failed","message":message,"output_may_exist":true,"output":output_path}))?;
    let mut ranges = Vec::with_capacity(classification.class_count);
    let mut lower = classification.minimum;
    for (index, upper) in classification
        .thresholds
        .iter()
        .copied()
        .chain(std::iter::once(classification.maximum))
        .enumerate()
    {
        ranges.push(json!({"class":index+1,"label":labels[index],"lower_inclusive":lower,"upper":upper,"upper_inclusive":index+1==classification.class_count,"cell_count":class_counts[index]}));
        lower = upper;
    }
    let empty_classes: Vec<usize> = class_counts
        .iter()
        .enumerate()
        .filter_map(|(index, count)| (*count == 0).then_some(index + 1))
        .collect();
    let mut report = json!({
        "floodlens_version": env!("CARGO_PKG_VERSION"),
        "analysis": "susceptibility_index_classification",
        "input": {"path":input_path,"metadata":inspect_one(&input_path)},
        "reference_grid": {"width":source.width,"height":source.height,"transform":source.transform_array,"crs":source.crs_value,"extent":source.file.geo_bounds()},
        "classification": {"method":method,"requested_class_count":classification.requested_class_count,"generated_class_count":classification.class_count,"nonempty_class_count":class_counts.iter().filter(|count| **count>0).count(),"thresholds":classification.thresholds,"boundary_convention":"threshold values belong to the higher class; intervals are lower-inclusive and upper-exclusive except the final class","class_one_interpretation":"lowest susceptibility-index interval","highest_class_interpretation":"highest susceptibility-index interval","labels":labels,"ranges":ranges,"empty_classes":empty_classes},
        "nodata": {"input_nodata_cells":input_nodata_count,"output_sentinel":output_nodata,"output_type":"UInt8","policy":"input NoData remains output NoData; NoData is not a valid class"},
        "outputs": {"classified_raster":{"path":output_path,"metadata":output_metadata},"report":{"path":report_path}},
        "provenance":if params["provenance"].is_null() { Value::Null } else { params["provenance"].clone() },
        "warnings":["Classification partitions a susceptibility index; it does not establish observed flood risk or calibrated flood probability."],
        "limitations":["Classification operates on supplied raster values and does not perform calibration or scientific validation."]
    });
    report["outputs"]["report"]["written"] = Value::Bool(true);
    let serialized = serde_json::to_string_pretty(&report)
        .map_err(|error| operation_error("report_serialization_failed", error.to_string()))?;
    std::fs::write(&report_path, serialized).map_err(|error| json!({"code":"report_write_failed","message":error.to_string(),"classified_output_written":true,"classified_output":output_path}))?;
    Ok(report)
}

struct Classification {
    minimum: f64,
    maximum: f64,
    thresholds: Vec<f64>,
    requested_class_count: usize,
    class_count: usize,
}

fn build_classification(
    method: &str,
    params: &Value,
    values: &[f64],
) -> Result<Classification, Value> {
    let minimum = values.iter().copied().fold(f64::INFINITY, f64::min);
    let maximum = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    match method {
        "equal_interval" => {
            let requested = positive_class_count(params["class_count"].as_u64())?;
            let (minimum, maximum) = if let Some(bounds) = params["bounds"].as_object() {
                let lower = bounds.get("min").and_then(Value::as_f64).ok_or_else(|| {
                    operation_error(
                        "invalid_bounds",
                        "Equal-interval bounds require numeric min and max.",
                    )
                })?;
                let upper = bounds.get("max").and_then(Value::as_f64).ok_or_else(|| {
                    operation_error(
                        "invalid_bounds",
                        "Equal-interval bounds require numeric min and max.",
                    )
                })?;
                if !lower.is_finite()
                    || !upper.is_finite()
                    || upper < lower
                    || lower > minimum
                    || upper < maximum
                {
                    return Err(operation_error(
                        "invalid_bounds",
                        "Explicit bounds must be finite, ordered, and encompass observed values.",
                    ));
                }
                (lower, upper)
            } else {
                (minimum, maximum)
            };
            if minimum == maximum {
                return Ok(Classification {
                    minimum,
                    maximum,
                    thresholds: Vec::new(),
                    requested_class_count: requested,
                    class_count: 1,
                });
            }
            let width = (maximum - minimum) / requested as f64;
            Ok(Classification {
                minimum,
                maximum,
                thresholds: (1..requested)
                    .map(|index| minimum + width * index as f64)
                    .collect(),
                requested_class_count: requested,
                class_count: requested,
            })
        }
        "quantile" => {
            let requested = positive_class_count(params["class_count"].as_u64())?;
            let mut sorted = values.to_vec();
            sorted.sort_by(|left, right| {
                left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
            });
            let mut thresholds = Vec::new();
            for index in 1..requested {
                let rank =
                    ((index as f64 * sorted.len() as f64) / requested as f64).ceil() as usize;
                let selected = sorted[rank.saturating_sub(1).min(sorted.len() - 1)];
                if thresholds.last().copied() != Some(selected) {
                    thresholds.push(selected);
                }
            }
            Ok(Classification {
                minimum,
                maximum,
                class_count: thresholds.len() + 1,
                requested_class_count: requested,
                thresholds,
            })
        }
        "explicit_thresholds" => {
            let input = params["thresholds"].as_array().ok_or_else(|| {
                operation_error(
                    "invalid_thresholds",
                    "explicit_thresholds requires a thresholds array.",
                )
            })?;
            let mut thresholds = Vec::with_capacity(input.len());
            for value in input {
                let value = value.as_f64().ok_or_else(|| {
                    operation_error("invalid_thresholds", "Thresholds must be numeric.")
                })?;
                if !value.is_finite()
                    || thresholds
                        .last()
                        .is_some_and(|previous: &f64| value <= *previous)
                    || value <= minimum
                    || value >= maximum
                {
                    return Err(operation_error(
                        "invalid_thresholds",
                        "Thresholds must be finite, strictly increasing, and strictly inside the observed range.",
                    ));
                }
                thresholds.push(value);
            }
            Ok(Classification {
                minimum,
                maximum,
                requested_class_count: thresholds.len() + 1,
                class_count: thresholds.len() + 1,
                thresholds,
            })
        }
        _ => Err(operation_error(
            "unsupported_classification_method",
            "Supported methods are equal_interval, quantile, and explicit_thresholds.",
        )),
    }
}

fn positive_class_count(value: Option<u64>) -> Result<usize, Value> {
    let value = value
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| {
            operation_error(
                "invalid_class_count",
                "class_count must be a positive integer.",
            )
        })?;
    if value == 0 || value > 254 {
        return Err(operation_error(
            "invalid_class_count",
            "class_count must be between 1 and 254 for UInt8 class output with NoData sentinel 0.",
        ));
    }
    Ok(value)
}

fn parse_class_labels(
    value: Option<&Vec<Value>>,
    class_count: usize,
) -> Result<Vec<String>, Value> {
    let labels = if let Some(values) = value {
        if values.len() != class_count {
            return Err(operation_error(
                "invalid_class_labels",
                "class_labels length must match the generated class count.",
            ));
        }
        values
            .iter()
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    operation_error("invalid_class_labels", "class_labels must contain strings.")
                })
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        (1..=class_count)
            .map(|index| format!("Class {index}"))
            .collect()
    };
    if labels.iter().any(|label| label.is_empty()) {
        return Err(operation_error(
            "invalid_class_labels",
            "Class labels cannot be empty.",
        ));
    }
    Ok(labels)
}

fn class_for_value(value: f64, thresholds: &[f64]) -> usize {
    thresholds
        .iter()
        .take_while(|threshold| value >= **threshold)
        .count()
        + 1
}

fn write_classified_output(
    source: &PreparationSource,
    destination: &Path,
    values: &[u8],
    nodata: u8,
) -> Result<(), String> {
    let builder = GeoTiffBuilder::new(source.width, source.height)
        .crs(source.file.crs().clone())
        .transformation_matrix(
            source
                .transform
                .ok_or("The input transform is unavailable.")?
                .to_transformation_matrix(),
        )
        .nodata(&nodata.to_string());
    let array = Array2::from_shape_vec(
        (source.height as usize, source.width as usize),
        values.to_vec(),
    )
    .map_err(|error| error.to_string())?;
    builder
        .write_2d(destination, array.view())
        .map_err(|error| error.to_string())
}

fn mask_failure(input: &Path, destination: &Path, code: &str, message: &str) -> Value {
    json!({
        "status": "fail",
        "input": input,
        "destination": destination,
        "error": { "code": code, "message": message }
    })
}

/// The one rule for "same CRS" shared by every operation (Phase 8A F4). Two CRSs with an EPSG
/// code are the same when their model type (projected, geographic, geocentric), primary EPSG
/// code and vertical EPSG code agree; citation text is description, not identity. A CRS
/// without an EPSG code is compared in full. `None` means no CRS.
pub fn crs_identity(crs: &geotiff_reader::crs::CrsInfo) -> Option<String> {
    if crs.crs_kind() == geotiff_reader::crs::CrsKind::Unspecified {
        return None;
    }
    Some(match crs.epsg() {
        Some(epsg) => format!(
            "model={} epsg={} vertical={:?}",
            crs.model_type,
            epsg,
            crs.vertical_epsg()
        ),
        None => format!("{:?}", crs.crs_kind()),
    })
}

fn same_crs(first: &PreparationSource, second: &PreparationSource) -> bool {
    let identity = |source: &PreparationSource| source.crs.as_ref().and_then(crs_identity);
    matches!((identity(first), identity(second)), (Some(a), Some(b)) if a == b)
}

fn verified_epsg(source: &PreparationSource) -> Option<i32> {
    source.file.epsg().and_then(|epsg| i32::try_from(epsg).ok())
}

fn same_grid(first: &PreparationSource, second: &PreparationSource) -> bool {
    first.width == second.width
        && first.height == second.height
        && first.transform.zip(second.transform).is_some_and(|(a, b)| {
            transform_array(&a)
                .iter()
                .zip(transform_array(&b).iter())
                .all(|(left, right)| close(*left, *right))
        })
}

#[derive(Debug)]
struct AoiData {
    polygons: Vec<Polygon<f64>>,
    epsg: i32,
    report: Value,
}

impl AoiData {
    fn contains(&self, x: f64, y: f64) -> bool {
        let point = Point::new(x, y);
        self.polygons.iter().any(|polygon| polygon.contains(&point))
    }
}

fn load_aoi(value: &Value) -> Result<AoiData, Value> {
    let path = required_string(value, "path")?;
    let feature_policy = required_string(value, "feature_policy")?;
    if !matches!(feature_policy, "all" | "single") {
        return Err(operation_error(
            "invalid_feature_policy",
            "aoi.feature_policy must be all or single; features are never silently discarded.",
        ));
    }
    let path = PathBuf::from(path);
    let format = value["format"]
        .as_str()
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.to_ascii_lowercase())
        })
        .ok_or_else(|| {
            operation_error(
                "unsupported_vector_format",
                "AOI format could not be determined.",
            )
        })?;
    let (geometries, epsg, source_report) = match format.as_str() {
        "geojson" | "json" => load_geojson_aoi(&path, value),
        "shp" | "shapefile" => load_shapefile_aoi(&path, value),
        "gpkg" | "geopackage" => load_geopackage_aoi(&path, value),
        _ => Err(operation_error(
            "unsupported_vector_format",
            "Supported AOI formats are GeoJSON, Shapefile, and GeoPackage.",
        )),
    }?;
    let selected =
        select_aoi_features(geometries, feature_policy, value["feature_index"].as_u64())?;
    let mut polygons = Vec::new();
    for geometry in selected.iter() {
        if !geometry.is_valid() {
            return Err(operation_error(
                "aoi_invalid_geometry",
                "The AOI contains an invalid polygon or multipolygon; no geometry repair is attempted.",
            ));
        }
        append_polygons(geometry, &mut polygons)?;
    }
    if polygons.is_empty() {
        return Err(operation_error(
            "aoi_empty",
            "The selected AOI contains no polygons.",
        ));
    }
    for polygon in &polygons {
        if !polygon.is_valid() {
            return Err(operation_error(
                "aoi_invalid_geometry",
                "The AOI contains an invalid polygon; no geometry repair is attempted.",
            ));
        }
        if !polygon.unsigned_area().is_finite() || polygon.unsigned_area() <= 0.0 {
            return Err(operation_error(
                "aoi_invalid_geometry",
                "The AOI contains a polygon with no positive finite area.",
            ));
        }
    }
    let report = json!({
        "format": source_report["format"],
        "path": path,
        "crs": { "epsg": epsg, "verified": true },
        "feature_policy": feature_policy,
        "feature_count": selected.len(),
        "polygon_count": polygons.len(),
        "geometry_semantics": "features are evaluated as an explicit set-union for masking; no source feature is silently discarded",
        "source": source_report
    });
    Ok(AoiData {
        polygons,
        epsg,
        report,
    })
}

fn select_aoi_features(
    geometries: Vec<Geometry<f64>>,
    policy: &str,
    feature_index: Option<u64>,
) -> Result<Vec<Geometry<f64>>, Value> {
    if geometries.is_empty() {
        return Err(operation_error(
            "aoi_empty",
            "The AOI source contains no features.",
        ));
    }
    match policy {
        "all" if feature_index.is_some() => Err(operation_error(
            "invalid_feature_selection",
            "feature_index cannot be combined with feature_policy=all.",
        )),
        "all" => Ok(geometries),
        "single" => {
            let index = feature_index.ok_or_else(|| {
                operation_error(
                    "invalid_feature_selection",
                    "feature_policy=single requires a zero-based feature_index.",
                )
            })? as usize;
            geometries
                .into_iter()
                .nth(index)
                .map(|geometry| vec![geometry])
                .ok_or_else(|| {
                    operation_error(
                        "feature_index_out_of_range",
                        "The AOI feature_index is out of range.",
                    )
                })
        }
        _ => unreachable!(),
    }
}

fn append_polygons(geometry: &Geometry<f64>, output: &mut Vec<Polygon<f64>>) -> Result<(), Value> {
    match geometry {
        Geometry::Polygon(polygon) => output.push(polygon.clone()),
        Geometry::MultiPolygon(multi_polygon) => output.extend(multi_polygon.0.clone()),
        _ => {
            return Err(operation_error(
                "unsupported_geometry_type",
                "Only Polygon and MultiPolygon AOI geometries are supported.",
            ));
        }
    }
    Ok(())
}

fn load_geojson_aoi(path: &Path, spec: &Value) -> Result<(Vec<Geometry<f64>>, i32, Value), Value> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| operation_error("file_unreadable", error.to_string()))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|error| operation_error("malformed_geojson", error.to_string()))?;
    let explicit_epsg = spec["crs_epsg"]
        .as_i64()
        .and_then(|value| i32::try_from(value).ok());
    let embedded_epsg = extract_epsg_from_json(&raw["crs"]);
    if let (Some(explicit), Some(embedded)) = (explicit_epsg, embedded_epsg)
        && explicit != embedded
    {
        return Err(operation_error(
            "conflicting_crs_metadata",
            format!(
                "GeoJSON request CRS EPSG:{explicit} conflicts with embedded CRS EPSG:{embedded}."
            ),
        ));
    }
    let epsg = explicit_epsg
        .or(embedded_epsg)
        .ok_or_else(|| operation_error("aoi_crs_missing_or_unidentified", "GeoJSON has no explicit CRS identifier; WGS84 is not assumed. Supply aoi.crs_epsg only when it is explicitly known."))?;
    let parsed: GeoJson = text
        .parse::<GeoJson>()
        .map_err(|error| operation_error("malformed_geojson", error.to_string()))?;
    let mut geometries = Vec::new();
    match parsed {
        GeoJson::FeatureCollection(collection) => {
            for feature in collection.features {
                let geometry = feature.geometry.ok_or_else(|| {
                    operation_error("aoi_missing_geometry", "A GeoJSON feature has no geometry.")
                })?;
                geometries.push(geojson_geometry(geometry)?);
            }
        }
        GeoJson::Feature(feature) => {
            let geometry = feature.geometry.ok_or_else(|| {
                operation_error(
                    "aoi_missing_geometry",
                    "The GeoJSON feature has no geometry.",
                )
            })?;
            geometries.push(geojson_geometry(geometry)?);
        }
        GeoJson::Geometry(geometry) => geometries.push(geojson_geometry(geometry)?),
    }
    Ok((
        geometries,
        epsg,
        json!({ "format": "geojson", "crs_source": if explicit_epsg.is_some() && embedded_epsg.is_some() { "request_and_file" } else if explicit_epsg.is_some() { "request" } else { "file" } }),
    ))
}

fn geojson_geometry(geometry: geojson::Geometry) -> Result<Geometry<f64>, Value> {
    if !matches!(
        geometry.value,
        GeometryValue::Polygon { .. } | GeometryValue::MultiPolygon { .. }
    ) {
        return Err(operation_error(
            "unsupported_geometry_type",
            "GeoJSON AOI geometry must be Polygon or MultiPolygon.",
        ));
    }
    geometry.try_into().map_err(|error| {
        operation_error(
            "malformed_geometry",
            format!("GeoJSON geometry conversion failed: {error}"),
        )
    })
}

fn load_shapefile_aoi(
    path: &Path,
    spec: &Value,
) -> Result<(Vec<Geometry<f64>>, i32, Value), Value> {
    let shp = path.with_extension("shp");
    let shx = path.with_extension("shx");
    let dbf = path.with_extension("dbf");
    let prj = path.with_extension("prj");
    for (extension, required) in [
        (".shp", &shp),
        (".shx", &shx),
        (".dbf", &dbf),
        (".prj", &prj),
    ] {
        if !required.exists() {
            return Err(operation_error(
                "incomplete_shapefile",
                format!("Required Shapefile companion {extension} is missing."),
            ));
        }
    }
    let wkt = std::fs::read_to_string(&prj)
        .map_err(|error| operation_error("crs_unreadable", error.to_string()))?;
    // Phase 8A F5: the CRS is the authority of the outermost WKT node (the projected CRS of a
    // PROJCS / PROJCRS), not the only EPSG code in the text, which a projected CRS never has.
    let prj_epsg = wkt_outer_epsg(&wkt);
    let explicit_epsg = spec["crs_epsg"]
        .as_i64()
        .and_then(|value| i32::try_from(value).ok());
    let (epsg, crs_source) = match (prj_epsg, explicit_epsg) {
        (Some(prj), Some(explicit)) if prj != explicit => {
            return Err(operation_error(
                "conflicting_crs_metadata",
                format!(
                    "Request CRS EPSG:{explicit} conflicts with the Shapefile .prj CRS EPSG:{prj}."
                ),
            ));
        }
        (Some(prj), _) => (prj, ".prj"),
        // A .prj without an authority (ESRI WKT has none) is identified only by an explicit,
        // known request CRS; it is never guessed from the WKT names.
        (None, Some(explicit)) => (explicit, "request crs_epsg"),
        (None, None) => {
            return Err(operation_error(
                "aoi_crs_missing_or_unidentified",
                "The Shapefile .prj has no EPSG authority for its CRS. Supply aoi.crs_epsg only when it is explicitly known.",
            ));
        }
    };
    let shapes = shapefile::read_shapes(&shp)
        .map_err(|error| operation_error("malformed_shapefile", error.to_string()))?;
    let mut geometries = Vec::new();
    for shape in shapes {
        if !matches!(
            shape,
            Shape::Polygon(_) | Shape::PolygonM(_) | Shape::PolygonZ(_)
        ) {
            return Err(operation_error(
                "unsupported_geometry_type",
                "The Shapefile contains a non-polygon shape.",
            ));
        }
        let geometry: Geometry<f64> = shape.try_into().map_err(|error| {
            operation_error(
                "malformed_geometry",
                format!("Shapefile polygon conversion failed: {error}"),
            )
        })?;
        geometries.push(geometry);
    }
    Ok((
        geometries,
        epsg,
        json!({ "format": "shapefile", "crs_source": crs_source }),
    ))
}

fn load_geopackage_aoi(
    path: &Path,
    spec: &Value,
) -> Result<(Vec<Geometry<f64>>, i32, Value), Value> {
    if !path.exists() {
        return Err(operation_error(
            "file_missing",
            "The GeoPackage file does not exist.",
        ));
    }
    let gpkg = GeoPackage::open_read_only(path)
        .map_err(|error| operation_error("geopackage_unreadable", error.to_string()))?;
    let layer_name = if let Some(name) = spec["layer"].as_str() {
        name.to_owned()
    } else {
        let layers = gpkg
            .layers()
            .map_err(|error| operation_error("geopackage_layer_error", error.to_string()))?;
        if layers.len() != 1 {
            return Err(operation_error(
                "layer_required",
                "GeoPackage AOI input requires layer when the file does not contain exactly one feature layer.",
            ));
        }
        layers[0].table_name().to_owned()
    };
    let layer = gpkg
        .layer(&layer_name)
        .map_err(|error| operation_error("layer_unreadable", error.to_string()))?;
    let geometry_column = layer.geometry_column().ok_or_else(|| {
        operation_error(
            "missing_geometry_column",
            "The selected GeoPackage layer has no geometry column.",
        )
    })?;
    let srs = gpkg
        .srs(geometry_column.srs_id)
        .map_err(|error| operation_error("crs_unreadable", error.to_string()))?
        .ok_or_else(|| {
            operation_error(
                "aoi_crs_missing_or_unidentified",
                "The GeoPackage layer CRS is not registered.",
            )
        })?;
    let epsg = (srs.organization.eq_ignore_ascii_case("EPSG") && srs.organization_coordsys_id > 0)
        .then_some(srs.organization_coordsys_id)
        .ok_or_else(|| {
            operation_error(
                "aoi_crs_missing_or_unidentified",
                "The GeoPackage layer CRS is not an identified EPSG CRS.",
            )
        })?;
    let mut geometries = Vec::new();
    for feature in layer
        .features()
        .map_err(|error| operation_error("layer_read_error", error.to_string()))?
    {
        let feature =
            feature.map_err(|error| operation_error("layer_read_error", error.to_string()))?;
        let geometry = feature
            .geometry()
            .map_err(|error| operation_error("malformed_geometry", error.to_string()))?
            .and_then(|geometry| geometry.to_geo())
            .ok_or_else(|| {
                operation_error(
                    "aoi_missing_geometry",
                    "A GeoPackage feature has no convertible geometry.",
                )
            })?;
        geometries.push(geometry);
    }
    Ok((
        geometries,
        epsg,
        json!({ "format": "geopackage", "layer": layer_name, "crs_source": "gpkg_spatial_ref_sys" }),
    ))
}

fn extract_epsg_from_json(value: &Value) -> Option<i32> {
    if let Some(text) = value.as_str() {
        return extract_epsg_from_text(text);
    }
    value.get("properties").and_then(|properties| {
        ["name", "href", "type"].iter().find_map(|key| {
            properties
                .get(*key)
                .and_then(Value::as_str)
                .and_then(extract_epsg_from_text)
        })
    })
}

/// The EPSG code of a WKT CRS: the `AUTHORITY["EPSG", …]` (WKT1) or `ID["EPSG", …]` (WKT2)
/// that is a direct child of the outermost node. Nested authorities (the base geographic CRS,
/// datum, units) are skipped. Text that isn't WKT falls back to `extract_epsg_from_text`.
fn wkt_outer_epsg(wkt: &str) -> Option<i32> {
    let text = wkt.trim();
    if !text.contains(['[', '(']) {
        return extract_epsg_from_text(text);
    }
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_quote = false;
    let mut keyword_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if in_quote {
            if c == b'"' {
                in_quote = false;
            }
        } else if c == b'"' {
            in_quote = true;
        } else if c == b'[' || c == b'(' {
            let keyword = text[keyword_start..i].trim().to_ascii_uppercase();
            depth += 1;
            if depth == 2 && (keyword == "AUTHORITY" || keyword == "ID") {
                let close = text[i + 1..].find([']', ')'])? + i + 1;
                let mut parts = text[i + 1..close]
                    .split(',')
                    .map(|part| part.trim().trim_matches('"').trim());
                let authority = parts.next()?;
                let code = parts.next()?;
                if authority.eq_ignore_ascii_case("EPSG") {
                    return code.parse().ok();
                }
            }
            keyword_start = i + 1;
        } else if c == b']' || c == b')' {
            depth = depth.saturating_sub(1);
            keyword_start = i + 1;
        } else if c == b',' {
            keyword_start = i + 1;
        }
        i += 1;
    }
    None
}

fn extract_epsg_from_text(text: &str) -> Option<i32> {
    let upper = text.to_ascii_uppercase();
    let mut found = None;
    let mut matches = 0usize;
    let mut offset = 0usize;
    while let Some(position) = upper[offset..].find("EPSG") {
        let start = offset + position + 4;
        let after = &upper[start..];
        let digits = after.trim_start_matches(|character: char| !character.is_ascii_digit());
        let count = digits.chars().take_while(char::is_ascii_digit).count();
        if count > 0 {
            found = digits[..count].parse::<i32>().ok();
            matches += 1;
        }
        let consumed = start + count;
        if consumed <= offset {
            break;
        }
        offset = consumed;
        if offset >= upper.len() {
            break;
        }
    }
    if matches == 1 { found } else { None }
}

fn inspect_one(path: &Path) -> Value {
    if !path.exists() {
        return json!({
            "path": path,
            "readable": false,
            "error": { "code": "file_missing", "message": "The file does not exist." }
        });
    }

    let file = match GeoTiffFile::open(path) {
        Ok(file) => file,
        Err(error) => {
            let message = error.to_string();
            let code = if message.to_ascii_lowercase().contains("not geotiff") {
                "unsupported_format"
            } else {
                "file_unreadable_or_malformed"
            };
            return json!({
                "path": path,
                "readable": false,
                "error": { "code": code, "message": message }
            });
        }
    };

    let base_ifd = match file.tiff().ifd(file.base_ifd_index()) {
        Ok(ifd) => ifd,
        Err(error) => {
            return json!({
                "path": path,
                "readable": false,
                "error": {
                    "code": "metadata_unreadable",
                    "message": error.to_string()
                }
            });
        }
    };

    let bits = match base_ifd.bits_per_sample() {
        Ok(bits) => bits,
        Err(error) => return metadata_error(path, error.to_string()),
    };
    let formats = match base_ifd.sample_format() {
        Ok(formats) => formats,
        Err(error) => return metadata_error(path, error.to_string()),
    };
    let band_count = file.band_count() as usize;
    let data_types = match per_band_types(&bits, &formats, band_count) {
        Ok(types) => types,
        Err(message) => return metadata_error(path, message),
    };
    let transform = file.transform().map(transform_array);
    let footprint = file
        .transform()
        .map(|transform| footprint_corners(transform, file.width(), file.height()));
    let crs_present = file.crs().crs_kind() != geotiff_reader::crs::CrsKind::Unspecified;
    let nodata = file.nodata().map(|raw| {
        let numeric = raw.parse::<f64>().ok();
        json!({
            "present": true,
            "scope": "dataset",
            "raw": raw,
            "value": numeric
        })
    });
    let per_band_nodata: Vec<Value> = (0..band_count)
        .map(|band| {
            json!({
                "band": band + 1,
                "value": nodata.clone().unwrap_or_else(|| json!({
                    "present": false,
                    "scope": "dataset"
                }))
            })
        })
        .collect();

    json!({
        "path": path,
        "readable": true,
        "width": file.width(),
        "height": file.height(),
        "band_count": file.band_count(),
        "data_types": data_types,
        "crs": {
            "present": crs_present,
            "epsg": file.epsg(),
            "definition": crs_present.then(|| format!("{:?}", file.crs().crs_kind())),
            "identity": crs_identity(file.crs()),
            "raster_type": file.crs().raster_type
        },
        "transform": transform,
        "footprint": footprint,
        "bounds": file.geo_bounds(),
        "nodata": per_band_nodata
    })
}

fn metadata_error(path: &Path, message: String) -> Value {
    json!({
        "path": path,
        "readable": false,
        "error": { "code": "metadata_invalid", "message": message }
    })
}

fn per_band_types(bits: &[u16], formats: &[u16], bands: usize) -> Result<Vec<String>, String> {
    if bands == 0 {
        return Err("The raster declares zero bands.".into());
    }
    if bits.len() != 1 && bits.len() != bands {
        return Err("BitsPerSample does not match the band count.".into());
    }
    if formats.len() != 1 && formats.len() != bands {
        return Err("SampleFormat does not match the band count.".into());
    }
    (0..bands)
        .map(|index| {
            let bit_depth = bits[if bits.len() == 1 { 0 } else { index }];
            let sample_format = formats[if formats.len() == 1 { 0 } else { index }];
            let kind = match sample_format {
                1 => "UInt",
                2 => "Int",
                3 => "Float",
                other => return Err(format!("Unsupported SampleFormat {other}.")),
            };
            Ok(format!("{kind}{bit_depth}"))
        })
        .collect()
}

fn transform_array(transform: &GeoTransform) -> [f64; 6] {
    [
        transform.origin_x,
        transform.pixel_width,
        transform.skew_x,
        transform.origin_y,
        transform.skew_y,
        transform.pixel_height,
    ]
}

fn footprint_corners(transform: &GeoTransform, width: u32, height: u32) -> [[f64; 2]; 4] {
    [
        point(transform, 0.0, 0.0),
        point(transform, width as f64, 0.0),
        point(transform, width as f64, height as f64),
        point(transform, 0.0, height as f64),
    ]
}

fn point(transform: &GeoTransform, column: f64, row: f64) -> [f64; 2] {
    let (x, y) = transform.pixel_to_geo(column, row);
    [x, y]
}

fn validate_pair(a: &Value, b: &Value) -> Value {
    let readable = outcome(
        Some(readable(a) && readable(b)),
        if readable(a) && readable(b) {
            "Both GeoTIFF files were opened and their required metadata was decoded."
        } else {
            "At least one file could not be read or its metadata is invalid."
        },
    );
    let crs = compare_crs(a, b);
    let overlap = compare_overlap(a, b, &crs);
    let alignment = compare_alignment(a, b, &crs);
    let overlay = compare_overlay(a, b, &readable, &crs, &overlap, &alignment);
    json!({
        "files_readable": readable,
        "crs_equivalence": crs,
        "spatial_overlap": overlap,
        "identical_grid_alignment": alignment,
        "preliminary_overlay_compatibility": overlay
    })
}

fn compare_crs(a: &Value, b: &Value) -> Value {
    if !readable(a) || !readable(b) {
        return outcome(
            None,
            "CRS equivalence cannot be checked until both files are readable.",
        );
    }
    let a_present = a["crs"]["present"] == true;
    let b_present = b["crs"]["present"] == true;
    match (a_present, b_present) {
        (false, _) | (_, false) => outcome(None, "A missing CRS is unknown; WGS84 is not assumed."),
        (true, true) if a["crs"]["identity"] == b["crs"]["identity"] => outcome(
            Some(true),
            "The CRSs are equivalent: same model type and EPSG codes (citation text is not compared).",
        ),
        _ => outcome(Some(false), "The CRSs differ in model type or EPSG code."),
    }
}

fn compare_overlap(a: &Value, b: &Value, crs: &Value) -> Value {
    if crs["status"] != "pass" {
        return outcome(
            None,
            "Spatial overlap requires equivalent, present CRS definitions.",
        );
    }
    let Some(a_points) = corners(a) else {
        return outcome(None, "Raster A has no usable affine transform.");
    };
    let Some(b_points) = corners(b) else {
        return outcome(None, "Raster B has no usable affine transform.");
    };
    if polygons_overlap(&a_points, &b_points) {
        outcome(
            Some(true),
            "The transformed raster footprints overlap with positive area.",
        )
    } else {
        outcome(
            Some(false),
            "The transformed raster footprints do not overlap.",
        )
    }
}

fn compare_alignment(a: &Value, b: &Value, crs: &Value) -> Value {
    if !readable(a) || !readable(b) {
        return outcome(
            None,
            "Grid alignment cannot be checked until both files are readable.",
        );
    }
    if crs["status"] != "pass" {
        return outcome(None, "Grid alignment requires equivalent CRS definitions.");
    }
    if a["width"] != b["width"] || a["height"] != b["height"] {
        return outcome(Some(false), "Raster dimensions differ.");
    }
    let (Some(a_transform), Some(b_transform)) = (transform(a), transform(b)) else {
        return outcome(
            None,
            "Both rasters must provide complete affine transforms.",
        );
    };
    if a_transform.len() != 6 || b_transform.len() != 6 {
        return outcome(
            None,
            "Both rasters must provide all six affine-transform coefficients.",
        );
    }
    if a_transform
        .iter()
        .zip(b_transform.iter())
        .all(|(left, right)| close(*left, *right))
    {
        outcome(
            Some(true),
            "All six affine-transform coefficients match within tolerance.",
        )
    } else {
        outcome(
            Some(false),
            "At least one affine-transform coefficient differs, including possible rotation terms.",
        )
    }
}

fn compare_overlay(
    a: &Value,
    b: &Value,
    readable_outcome: &Value,
    crs: &Value,
    overlap: &Value,
    alignment: &Value,
) -> Value {
    if readable_outcome["status"] != "pass"
        || crs["status"] != "pass"
        || overlap["status"] != "pass"
        || alignment["status"] != "pass"
    {
        return outcome(
            None,
            "Metadata-only overlay compatibility is not established; no resampling, reprojection, or scientific suitability is claimed.",
        );
    }
    if a["band_count"] != 1 || b["band_count"] != 1 {
        return outcome(
            Some(false),
            "This command does not select bands; preliminary compatibility requires one band per raster.",
        );
    }
    outcome(
        Some(true),
        "Raster metadata is structurally compatible for a future overlay step; scientific suitability is not assessed.",
    )
}

fn outcome(status: Option<bool>, reason: &str) -> Value {
    json!({
        "status": match status {
            Some(true) => "pass",
            Some(false) => "fail",
            None => "unknown",
        },
        "reason": reason
    })
}

fn readable(value: &Value) -> bool {
    value["readable"] == true
}

fn transform(value: &Value) -> Option<Vec<f64>> {
    value["transform"]
        .as_array()
        .map(|values| values.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
}

fn corners(value: &Value) -> Option<[[f64; 2]; 4]> {
    let values = value["footprint"].as_array()?;
    if values.len() != 4 {
        return None;
    }
    let mut points = [[0.0; 2]; 4];
    for (index, value) in values.iter().enumerate() {
        let point = value.as_array()?;
        points[index] = [point.first()?.as_f64()?, point.get(1)?.as_f64()?];
    }
    Some(points)
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() <= ABSOLUTE_TOLERANCE + RELATIVE_TOLERANCE * left.abs().max(right.abs())
}

fn polygons_overlap(first: &[[f64; 2]; 4], second: &[[f64; 2]; 4]) -> bool {
    for polygon in [first, second] {
        for edge in polygon
            .windows(2)
            .chain(std::iter::once(&[polygon[3], polygon[0]][..]))
        {
            let axis = [-(edge[1][1] - edge[0][1]), edge[1][0] - edge[0][0]];
            let first_projection = project(first, axis);
            let second_projection = project(second, axis);
            let tolerance = ABSOLUTE_TOLERANCE
                + RELATIVE_TOLERANCE * first_projection.1.abs().max(second_projection.1.abs());
            if first_projection.1 <= second_projection.0 + tolerance
                || second_projection.1 <= first_projection.0 + tolerance
            {
                return false;
            }
        }
    }
    true
}

fn project(polygon: &[[f64; 2]; 4], axis: [f64; 2]) -> (f64, f64) {
    polygon
        .iter()
        .map(|point| point[0] * axis[0] + point[1] * axis[1])
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), value| {
            (min.min(value), max.max(value))
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn wkt_outer_epsg_takes_the_outermost_authority() {
        let wkt1 = r#"PROJCS["WGS 84 / UTM zone 33N",GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563,AUTHORITY["EPSG","7030"]],AUTHORITY["EPSG","6326"]],PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],AUTHORITY["EPSG","4326"]],PROJECTION["Transverse_Mercator"],PARAMETER["central_meridian",15],UNIT["metre",1,AUTHORITY["EPSG","9001"]],AXIS["Easting",EAST],AUTHORITY["EPSG","32633"]]"#;
        assert_eq!(wkt_outer_epsg(wkt1), Some(32633));
        let wkt2 = r#"PROJCRS["WGS 84 / UTM zone 33N",BASEGEOGCRS["WGS 84",DATUM["World Geodetic System 1984",ELLIPSOID["WGS 84",6378137,298.257223563]],ID["EPSG",4326]],CONVERSION["UTM zone 33N",METHOD["Transverse Mercator",ID["EPSG",9807]]],ID["EPSG",32633]]"#;
        assert_eq!(wkt_outer_epsg(wkt2), Some(32633));
        assert_eq!(
            wkt_outer_epsg(r#"GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]]"#),
            Some(4326)
        );
        assert_eq!(wkt_outer_epsg(r#"GEOGCS["WGS 84"]"#), None);
        assert_eq!(
            wkt_outer_epsg(
                r#"PROJCS["WGS_1984_UTM_Zone_33N",GEOGCS["GCS_WGS_1984",AUTHORITY["EPSG","4326"]]]"#
            ),
            None,
            "a nested authority is not the projected CRS"
        );
        assert_eq!(
            wkt_outer_epsg(r#"GEOGCS["a, \"b\" [c]",AUTHORITY["EPSG","4326"]]"#),
            Some(4326),
            "brackets in names are skipped"
        );
        assert_eq!(wkt_outer_epsg("EPSG:3857"), Some(3857));
    }

    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn it_works() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn compares_full_affine_transform_including_rotation() {
        let a = json!({
            "readable": true, "width": 2, "height": 2,
            "crs": {"present": true, "definition": "same", "identity": "same"},
            "transform": [0.0, 1.0, 0.1, 2.0, 0.0, -1.0],
            "footprint": [[0.0, 2.0], [2.0, 2.0], [2.2, 0.0], [0.2, 0.0]]
        });
        let b = json!({
            "readable": true, "width": 2, "height": 2,
            "crs": {"present": true, "definition": "same", "identity": "same"},
            "transform": [0.0, 1.0, 0.0, 2.0, 0.0, -1.0],
            "footprint": [[0.0, 2.0], [2.0, 2.0], [2.0, 0.0], [0.0, 0.0]]
        });
        assert_eq!(
            compare_alignment(&a, &b, &json!({"status":"pass"}))["status"],
            "fail"
        );
    }

    #[test]
    fn missing_crs_is_unknown() {
        let a = json!({"readable":true,"crs":{"present":false}});
        let b = json!({"readable":true,"crs":{"present":true,"definition":"x","identity":"x"}});
        assert_eq!(compare_crs(&a, &b)["status"], "unknown");
    }

    #[test]
    fn missing_file_is_structured_and_comparisons_are_unknown() {
        let report = inspect_rasters("does-not-exist-a.tif", "does-not-exist-b.tif");
        assert_eq!(report["rasters"]["a"]["error"]["code"], "file_missing");
        assert_eq!(report["validation"]["spatial_overlap"]["status"], "unknown");
    }

    #[test]
    fn malformed_file_is_structured() {
        let path = temporary_path("malformed");
        fs::write(&path, b"not a TIFF").unwrap();
        let report = inspect_rasters(path.to_str().unwrap(), path.to_str().unwrap());
        assert_eq!(report["rasters"]["a"]["readable"], false);
        assert!(
            report["rasters"]["a"]["error"]["code"]
                .as_str()
                .unwrap()
                .contains("unreadable")
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn synthetic_matching_grids_report_metadata_and_nodata() {
        let a = write_fixture("matching-a", 0.0, 2.0, 0.0, 0.0, Some("-9999"));
        let b = write_fixture("matching-b", 0.0, 2.0, 0.0, 0.0, None);
        let report = inspect_rasters(a.to_str().unwrap(), b.to_str().unwrap());
        assert_eq!(report["rasters"]["a"]["readable"], true);
        assert_eq!(report["rasters"]["a"]["data_types"][0], "UInt8");
        assert_eq!(
            report["rasters"]["a"]["nodata"][0]["value"]["present"],
            true
        );
        assert_eq!(
            report["rasters"]["b"]["nodata"][0]["value"]["present"],
            false
        );
        assert_eq!(report["validation"]["crs_equivalence"]["status"], "pass");
        assert_eq!(report["validation"]["spatial_overlap"]["status"], "pass");
        assert_eq!(
            report["validation"]["identical_grid_alignment"]["status"],
            "pass"
        );
        cleanup(&[a.as_path(), b.as_path()]);
    }

    #[test]
    fn synthetic_shifted_and_non_overlapping_grids_are_distinguished() {
        let shifted = write_fixture("shifted", 1.0, 2.0, 0.0, 0.0, None);
        let far = write_fixture("far", 10.0, 2.0, 0.0, 0.0, None);
        let reference = write_fixture("reference", 0.0, 2.0, 0.0, 0.0, None);
        let shifted_report =
            inspect_rasters(reference.to_str().unwrap(), shifted.to_str().unwrap());
        assert_eq!(
            shifted_report["validation"]["spatial_overlap"]["status"],
            "pass"
        );
        assert_eq!(
            shifted_report["validation"]["identical_grid_alignment"]["status"],
            "fail"
        );
        let far_report = inspect_rasters(reference.to_str().unwrap(), far.to_str().unwrap());
        assert_eq!(
            far_report["validation"]["spatial_overlap"]["status"],
            "fail"
        );
        cleanup(&[shifted.as_path(), far.as_path(), reference.as_path()]);
    }

    #[test]
    fn synthetic_different_crs_and_missing_crs_are_not_equivalent() {
        let projected = write_fixture_with_crs("projected", 0.0, 2.0, 32646, None);
        let geographic = write_fixture_with_crs("geographic", 0.0, 2.0, 4326, None);
        let missing = write_fixture_no_crs("missing-crs", 0.0, 2.0, None);
        let different = inspect_rasters(projected.to_str().unwrap(), geographic.to_str().unwrap());
        assert_eq!(different["validation"]["crs_equivalence"]["status"], "fail");
        assert_eq!(
            different["validation"]["spatial_overlap"]["status"],
            "unknown"
        );
        let absent = inspect_rasters(projected.to_str().unwrap(), missing.to_str().unwrap());
        assert_eq!(absent["validation"]["crs_equivalence"]["status"], "unknown");
        cleanup(&[projected.as_path(), geographic.as_path(), missing.as_path()]);
    }

    #[test]
    fn synthetic_rotated_transform_is_reported_in_full() {
        let path = write_fixture("rotated", 0.0, 1.0, 0.25, 0.0, None);
        let report = inspect_rasters(path.to_str().unwrap(), path.to_str().unwrap());
        assert_eq!(report["rasters"]["a"]["transform"][2], 0.25);
        assert_eq!(
            report["rasters"]["a"]["footprint"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        cleanup(&[path.as_path()]);
    }

    #[test]
    fn preparation_writes_reference_grid_without_overwriting_source() {
        let source = write_fixture("prepare-source", 0.0, 2.0, 0.0, 2.0, Some("255"));
        let result = prepare_rasters(&json!({
            "reference_path": source,
            "extent_policy": "reference_grid",
            "inputs": [{
                "path": source,
                "destination": source,
                "data_kind": "categorical",
                "resampling": "nearest"
            }]
        }));
        assert!(result.is_err());
        assert_eq!(result.unwrap_err()["code"], "destination_is_source");
        cleanup(&[source.as_path()]);

        let source = write_fixture("prepare-source-valid", 0.0, 2.0, 0.0, 2.0, Some("0"));
        let destination = temporary_path("prepare-output-valid");
        let result = prepare_rasters(&json!({
            "reference_path": source,
            "extent_policy": "reference_grid",
            "inputs": [{
                "path": source,
                "destination": destination,
                "data_kind": "categorical",
                "resampling": "nearest"
            }]
        }))
        .unwrap();
        assert_eq!(result["status"], "success");
        assert_eq!(result["operations"][0]["status"], "prepared");
        let output = GeoTiffFile::open(&destination).unwrap();
        assert_eq!(output.width(), 2);
        assert_eq!(output.height(), 2);
        assert_eq!(output.epsg(), Some(4326));
        assert_eq!(
            output
                .read_band::<u8>(0)
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        cleanup(&[source.as_path(), destination.as_path()]);
    }

    #[test]
    fn preparation_rejects_crs_mismatch_and_unsupported_bilinear() {
        let reference = write_fixture_with_crs("prepare-reference", 0.0, 2.0, 4326, None);
        let different_crs = write_fixture_with_crs("prepare-different-crs", 0.0, 2.0, 32646, None);
        let destination = temporary_path("prepare-crs-output");
        let result = prepare_rasters(&json!({
            "reference_path": reference,
            "inputs": [{"path": different_crs, "destination": destination, "data_kind": "continuous", "resampling": "nearest"}]
        })).unwrap();
        assert_eq!(result["operations"][0]["error"]["code"], "crs_mismatch");
        cleanup(&[
            reference.as_path(),
            different_crs.as_path(),
            destination.as_path(),
        ]);

        let reference = write_fixture("prepare-reference-bilinear", 0.0, 2.0, 0.0, 2.0, None);
        let source = write_fixture("prepare-source-bilinear", 0.0, 2.0, 0.0, 2.0, None);
        let destination = temporary_path("prepare-bilinear-output");
        let result = prepare_rasters(&json!({
            "reference_path": reference,
            "inputs": [{"path": source, "destination": destination, "data_kind": "categorical", "resampling": "bilinear"}]
        })).unwrap();
        assert_eq!(
            result["operations"][0]["error"]["code"],
            "unsupported_resampling"
        );
        cleanup(&[reference.as_path(), source.as_path(), destination.as_path()]);
    }

    #[test]
    fn preparation_rejects_uncovered_reference_without_nodata() {
        let reference = write_fixture("prepare-reference-coverage", 0.0, 1.0, 0.0, 2.0, None);
        let source = write_fixture("prepare-source-coverage", 1.0, 1.0, 0.0, 2.0, None);
        let destination = temporary_path("prepare-coverage-output");
        let result = prepare_rasters(&json!({
            "reference_path": reference,
            "inputs": [{"path": source, "destination": destination, "data_kind": "continuous", "resampling": "nearest"}]
        })).unwrap();
        assert_eq!(
            result["operations"][0]["error"]["code"],
            "source_coverage_missing"
        );
        assert!(!destination.exists());
        cleanup(&[reference.as_path(), source.as_path(), destination.as_path()]);
    }

    #[test]
    fn preparation_supports_bilinear_for_float_continuous_data() {
        let source = write_float_fixture("prepare-float-source", 0.0, 1.0, 2.0);
        let reference = write_float_fixture("prepare-float-reference", 0.25, 0.5, 1.75);
        let destination = temporary_path("prepare-float-output");
        let result = prepare_rasters(&json!({
            "reference_path": reference,
            "inputs": [{"path": source, "destination": destination, "data_kind": "continuous", "resampling": "bilinear"}]
        })).unwrap();
        assert_eq!(result["status"], "success");
        let output = GeoTiffFile::open(&destination).unwrap();
        assert_eq!(output.read_band::<f32>(0).unwrap().shape(), &[2, 2]);
        cleanup(&[source.as_path(), reference.as_path(), destination.as_path()]);
    }

    #[test]
    fn ahp_known_matrix_returns_normalized_weights_and_consistency() {
        let report = ahp_weights(&json!({
            "criteria": [
                {"id":"a","display_name":"A","matrix_position":0},
                {"id":"b","display_name":"B","matrix_position":1},
                {"id":"c","display_name":"C","matrix_position":2}
            ],
            "matrix": [[1.0, 1.0/3.0, 3.0], [3.0, 1.0, 5.0], [1.0/3.0, 1.0/5.0, 1.0]],
            "consistency_policy": "reject"
        }))
        .unwrap();
        let weights = report["weights"].as_array().unwrap();
        assert!((weights[0]["weight"].as_f64().unwrap() - 0.2583).abs() < 0.002);
        assert!((weights[1]["weight"].as_f64().unwrap() - 0.6370).abs() < 0.002);
        assert!(
            (weights
                .iter()
                .map(|value| value["weight"].as_f64().unwrap())
                .sum::<f64>()
                - 1.0)
                .abs()
                < 1e-12
        );
        assert_eq!(report["consistency_status"], "pass");
        assert!(report["consistency_ratio"].as_f64().unwrap() < 0.10);
    }

    #[test]
    fn ahp_rejects_non_reciprocal_and_reports_undefined_one_criterion() {
        let error = ahp_weights(&json!({
            "criteria": [{"id":"a","display_name":"A","matrix_position":0},{"id":"b","display_name":"B","matrix_position":1}],
            "matrix": [[1.0, 2.0], [2.0, 1.0]],
            "consistency_policy": "reject"
        })).unwrap_err();
        assert_eq!(error["code"], "invalid_matrix_reciprocity");
        let report = ahp_weights(&json!({
            "criteria": [{"id":"a","display_name":"A","matrix_position":0}],
            "matrix": [[1.0]],
            "consistency_policy": "reject"
        }))
        .unwrap();
        assert_eq!(report["consistency_status"], "undefined_one_criterion");
        assert!(report["consistency_ratio"].is_null());
    }

    #[test]
    fn standardization_methods_are_explicit_and_bounded() {
        let min_max = Standardization::MinMax {
            min: 0.0,
            max: 10.0,
            reverse: false,
            clamp: false,
        };
        assert_eq!(standardize_value(5.0, &min_max).unwrap(), 0.5);
        assert!(standardize_value(11.0, &min_max).is_err());
        let categorical = Standardization::Categorical {
            table: vec![(1.0, 0.0), (2.0, 1.0)],
        };
        assert_eq!(standardize_value(2.0, &categorical).unwrap(), 1.0);
        assert!(standardize_value(3.0, &categorical).is_err());
    }

    #[test]
    fn weighted_overlay_propagates_required_nodata() {
        let reference = write_float_fixture_with_values(
            "overlay-reference",
            0.0,
            1.0,
            2.0,
            None,
            vec![0.0, 10.0, 20.0, 30.0],
        );
        let source_a = write_float_fixture_with_values(
            "overlay-a",
            0.0,
            1.0,
            2.0,
            Some("-9999"),
            vec![0.0, -9999.0, 20.0, 30.0],
        );
        let source_b = write_float_fixture_with_values(
            "overlay-b",
            0.0,
            1.0,
            2.0,
            None,
            vec![0.0, 10.0, 20.0, 30.0],
        );
        let destination = temporary_path("overlay-output");
        let result = weighted_overlay(&json!({
            "reference_path": reference,
            "output_path": destination,
            "output_nodata": -9999.0,
            "nodata_policy": "all_required",
            "ahp": {
                "criteria": [{"id":"a","display_name":"A","matrix_position":0},{"id":"b","display_name":"B","matrix_position":1}],
                "matrix": [[1.0,1.0],[1.0,1.0]],
                "consistency_policy": "reject",
                "allow_undefined_consistency": true
            },
            "criteria": [
                {"id":"a","display_name":"A","raster_path":source_a,"matrix_position":0,"standardization":{"method":"min_max","min":0.0,"max":30.0,"direction":"higher_is_more_susceptible"}},
                {"id":"b","display_name":"B","raster_path":source_b,"matrix_position":1,"standardization":{"method":"min_max","min":0.0,"max":30.0,"direction":"higher_is_more_susceptible"}}
            ]
        })).unwrap();
        assert_eq!(result["processing_summary"]["nodata_cells"], 1);
        let output = GeoTiffFile::open(&destination).unwrap();
        assert_eq!(output.nodata(), Some("-9999"));
        assert_eq!(output.read_band::<f64>(0).unwrap()[[0, 1]], -9999.0);
        cleanup(&[
            reference.as_path(),
            source_a.as_path(),
            source_b.as_path(),
            destination.as_path(),
        ]);
    }

    #[test]
    fn classification_equal_interval_writes_report_and_preserves_nodata() {
        let input = write_float_fixture_with_values(
            "classify-input",
            0.0,
            1.0,
            2.0,
            Some("-9999"),
            vec![-9999.0, 10.0, 20.0, 30.0],
        );
        let output = temporary_path("classify-output");
        let report = temporary_path("classify-report");
        let result = classify_susceptibility(&json!({
            "input_path": input,
            "output_path": output,
            "report_path": report,
            "method": "equal_interval",
            "class_count": 2
        }))
        .unwrap();
        assert_eq!(result["classification"]["ranges"][0]["cell_count"], 1);
        assert_eq!(result["classification"]["ranges"][1]["cell_count"], 2);
        assert_eq!(result["nodata"]["input_nodata_cells"], 1);
        assert!(report.exists());
        let classified = GeoTiffFile::open(&output).unwrap();
        assert_eq!(classified.nodata(), Some("0"));
        assert_eq!(
            classified
                .read_band::<u8>(0)
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 2]
        );
        cleanup(&[input.as_path(), output.as_path(), report.as_path()]);
    }

    #[test]
    fn classification_quantile_ties_and_constant_values_are_reported() {
        let quantile =
            build_classification("quantile", &json!({"class_count":4}), &[0.0, 0.0, 0.0, 1.0])
                .unwrap();
        assert_eq!(quantile.requested_class_count, 4);
        assert_eq!(quantile.class_count, 2);
        assert_eq!(class_for_value(0.0, &quantile.thresholds), 2);
        let constant =
            build_classification("equal_interval", &json!({"class_count":4}), &[5.0, 5.0]).unwrap();
        assert_eq!(constant.class_count, 1);
        assert!(constant.thresholds.is_empty());
    }

    #[test]
    fn classification_explicit_thresholds_and_overwrite_protection() {
        let classification = build_classification(
            "explicit_thresholds",
            &json!({"thresholds":[10.0,20.0]}),
            &[0.0, 10.0, 20.0, 30.0],
        )
        .unwrap();
        assert_eq!(classification.class_count, 3);
        assert_eq!(class_for_value(10.0, &classification.thresholds), 2);
        assert!(
            build_classification(
                "explicit_thresholds",
                &json!({"thresholds":[20.0,10.0]}),
                &[0.0, 10.0, 20.0, 30.0]
            )
            .is_err()
        );

        let input = write_float_fixture("classify-overwrite-input", 0.0, 1.0, 2.0);
        let output = temporary_path("classify-overwrite-output");
        let report = temporary_path("classify-overwrite-report");
        let params = json!({"input_path":input,"output_path":output,"report_path":report,"method":"equal_interval","class_count":2});
        classify_susceptibility(&params).unwrap();
        assert_eq!(
            classify_susceptibility(&params).unwrap_err()["code"],
            "destination_exists"
        );
        cleanup(&[input.as_path(), output.as_path(), report.as_path()]);
    }

    #[test]
    fn output_paths_cannot_match_reference_or_overlay_criterion() {
        let reference = write_float_fixture("protected-reference", 0.0, 1.0, 2.0);
        let source = write_float_fixture("protected-source", 0.0, 1.0, 2.0);
        let preparation_error = prepare_rasters(&json!({
            "reference_path": reference,
            "inputs": [{"path": source, "destination": reference, "data_kind":"continuous", "resampling":"nearest"}],
            "overwrite": true
        })).unwrap_err();
        assert_eq!(preparation_error["code"], "destination_is_reference");

        let overlay_error = weighted_overlay(&json!({
            "reference_path": reference,
            "output_path": source,
            "output_nodata": -9999.0,
            "ahp": {"criteria":[{"id":"a","display_name":"A","matrix_position":0}],"matrix":[[1.0]],"consistency_policy":"reject","allow_undefined_consistency":true},
            "criteria": [{"id":"a","display_name":"A","raster_path":source,"matrix_position":0,"standardization":{"method":"min_max","min":0.0,"max":30.0,"direction":"higher_is_more_susceptible"}}]
        })).unwrap_err();
        assert_eq!(overlay_error["code"], "destination_is_criterion");
        cleanup(&[reference.as_path(), source.as_path()]);
    }

    #[test]
    fn uint64_processing_is_rejected_before_lossy_conversion() {
        let path = temporary_path("uint64-source");
        let data = Array2::from_shape_vec((1, 1), vec![9_007_199_254_740_993u64]).unwrap();
        GeoTiffBuilder::new(1, 1)
            .epsg(4326)
            .pixel_scale(1.0, 1.0)
            .origin(0.0, 1.0)
            .write_2d(&path, data.view())
            .unwrap();
        let file = GeoTiffFile::open(&path).unwrap();
        assert!(read_values(&file, PreparationDataType::U64).is_err());
        cleanup(&[path.as_path()]);
    }

    #[test]
    fn invalid_classification_nodata_is_not_replaced_with_zero() {
        let input = write_float_fixture("invalid-class-nodata", 0.0, 1.0, 2.0);
        let error = classify_susceptibility(&json!({
            "input_path": input,
            "output_path": temporary_path("invalid-class-output"),
            "report_path": temporary_path("invalid-class-report"),
            "method": "equal_interval",
            "class_count": 2,
            "output_nodata": -1
        }))
        .unwrap_err();
        assert_eq!(error["code"], "invalid_output_nodata");
        cleanup(&[input.as_path()]);
    }

    #[test]
    fn undefined_consistency_requires_overlay_acknowledgement() {
        let reference = write_float_fixture("undefined-cr-reference", 0.0, 1.0, 2.0);
        let source = write_float_fixture("undefined-cr-source", 0.0, 1.0, 2.0);
        let error = weighted_overlay(&json!({
            "reference_path": reference,
            "output_path": temporary_path("undefined-cr-output"),
            "output_nodata": -9999.0,
            "ahp": {"criteria":[{"id":"a","display_name":"A","matrix_position":0}],"matrix":[[1.0]],"consistency_policy":"reject"},
            "criteria": [{"id":"a","display_name":"A","raster_path":source,"matrix_position":0,"standardization":{"method":"min_max","min":0.0,"max":30.0,"direction":"higher_is_more_susceptible"}}]
        })).unwrap_err();
        assert_eq!(error["code"], "undefined_consistency_ratio");
        cleanup(&[reference.as_path(), source.as_path()]);
    }

    #[test]
    fn ambiguous_and_conflicting_aoi_crs_are_rejected() {
        assert_eq!(
            extract_epsg_from_text("AUTHORITY[\"EPSG\",\"4326\"] AUTHORITY[\"EPSG\",\"3857\"]"),
            None
        );
        let path = temporary_path("conflicting-aoi");
        fs::write(&path, r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]],"crs":{"type":"name","properties":{"name":"EPSG:4326"}}}"#).unwrap();
        let error = load_aoi(
            &json!({"path":path,"format":"geojson","crs_epsg":3857,"feature_policy":"all"}),
        )
        .unwrap_err();
        assert_eq!(error["code"], "conflicting_crs_metadata");
        cleanup(&[path.as_path()]);
    }

    #[test]
    fn mask_uses_cell_centers_and_preserves_source_nodata() {
        let source = write_fixture("mask-source", 0.0, 2.0, 0.0, 2.0, Some("0"));
        let aoi_path = temporary_path("mask-aoi");
        fs::write(
            &aoi_path,
            r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[2,0],[2,2],[0,2],[0,0]]]}}]}"#,
        )
        .unwrap();
        let destination = temporary_path("mask-output");
        let result = mask_rasters(&json!({
            "reference_path": source,
            "cell_selection": "center",
            "aoi": {"path": aoi_path, "format": "geojson", "crs_epsg": 4326, "feature_policy": "all"},
            "inputs": [{"path": source, "destination": destination}]
        }))
        .unwrap();
        assert_eq!(result["status"], "success");
        let output = GeoTiffFile::open(&destination).unwrap();
        assert_eq!(output.nodata(), Some("0"));
        assert_eq!(
            output
                .read_band::<u8>(0)
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![1, 0, 3, 0]
        );
        cleanup(&[source.as_path(), aoi_path.as_path(), destination.as_path()]);
    }

    #[test]
    fn mask_rejects_missing_aoi_crs_and_invalid_geometry() {
        let source = write_fixture("mask-crs-source", 0.0, 2.0, 0.0, 2.0, Some("255"));
        let aoi_path = temporary_path("mask-missing-crs");
        fs::write(
            &aoi_path,
            r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]] }"#,
        )
        .unwrap();
        let result = mask_rasters(&json!({
            "reference_path": source,
            "aoi": {"path": aoi_path, "format": "geojson", "feature_policy": "all"},
            "inputs": [{"path": source, "destination": temporary_path("mask-missing-crs-output")}]
        }));
        assert_eq!(
            result.unwrap_err()["code"],
            "aoi_crs_missing_or_unidentified"
        );
        cleanup(&[source.as_path(), aoi_path.as_path()]);

        let source = write_fixture("mask-invalid-source", 0.0, 2.0, 0.0, 2.0, Some("255"));
        let aoi_path = temporary_path("mask-invalid");
        fs::write(
            &aoi_path,
            r#"{"type":"Polygon","coordinates":[[[0,0],[2,2],[2,0],[0,2],[0,0]]] ,"crs":{"type":"name","properties":{"name":"EPSG:4326"}}}"#,
        )
        .unwrap();
        let result = mask_rasters(&json!({
            "reference_path": source,
            "aoi": {"path": aoi_path, "format": "geojson", "feature_policy": "all"},
            "inputs": [{"path": source, "destination": temporary_path("mask-invalid-output")}]
        }));
        assert_eq!(result.unwrap_err()["code"], "aoi_invalid_geometry");
        cleanup(&[source.as_path(), aoi_path.as_path()]);
    }

    fn write_fixture(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        skew_x: f64,
        origin_y: f64,
        nodata: Option<&str>,
    ) -> std::path::PathBuf {
        write_fixture_inner(
            name,
            origin_x,
            pixel_width,
            skew_x,
            origin_y,
            Some(4326),
            nodata,
        )
    }

    fn write_fixture_with_crs(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        epsg: u16,
        nodata: Option<&str>,
    ) -> std::path::PathBuf {
        write_fixture_inner(name, origin_x, pixel_width, 0.0, 2.0, Some(epsg), nodata)
    }

    fn write_fixture_no_crs(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        nodata: Option<&str>,
    ) -> std::path::PathBuf {
        write_fixture_inner(name, origin_x, pixel_width, 0.0, 2.0, None, nodata)
    }

    fn write_fixture_inner(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        skew_x: f64,
        origin_y: f64,
        epsg: Option<u16>,
        nodata: Option<&str>,
    ) -> std::path::PathBuf {
        let mut entries = vec![
            entry(256, 4, 1, u32_bytes(2)),
            entry(257, 4, 1, u32_bytes(2)),
            entry(258, 3, 1, u16_bytes(8)),
            entry(259, 3, 1, u16_bytes(1)),
            entry(273, 4, 1, u32_bytes(0)),
            entry(277, 3, 1, u16_bytes(1)),
            entry(278, 4, 1, u32_bytes(2)),
            entry(279, 4, 1, u32_bytes(4)),
            entry(33550, 12, 3, doubles_bytes(&[pixel_width, 1.0, 0.0])),
            entry(
                33922,
                12,
                6,
                doubles_bytes(&[0.0, 0.0, 0.0, origin_x, origin_y, 0.0]),
            ),
        ];
        if skew_x != 0.0 {
            entries.retain(|item| item.0 != 33550 && item.0 != 33922);
            entries.push(entry(
                34264,
                12,
                16,
                doubles_bytes(&[
                    pixel_width,
                    skew_x,
                    0.0,
                    origin_x,
                    0.0,
                    -1.0,
                    0.0,
                    origin_y,
                    0.0,
                    0.0,
                    1.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    1.0,
                ]),
            ));
        }
        if let Some(epsg) = epsg {
            entries.push(entry(
                34735,
                3,
                12,
                shorts_bytes(&[1, 1, 0, 2, 1024, 0, 1, 2, 2048, 0, 1, epsg]),
            ));
        }
        if let Some(nodata) = nodata {
            entries.push(entry(
                42113,
                2,
                (nodata.len() + 1) as u32,
                format!("{nodata}\0").into_bytes(),
            ));
        }
        entries.sort_by_key(|item| item.0);
        let data_offset = 8 + 2 + entries.len() * 12 + 4;
        let mut output = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut external = Vec::new();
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
        let image_offset_bytes = (image_offset as u32).to_le_bytes();
        let strip_offset_position =
            8 + 2 + entries.iter().position(|item| item.0 == 273).unwrap() * 12 + 8;
        output[strip_offset_position..strip_offset_position + 4]
            .copy_from_slice(&image_offset_bytes);
        output.extend_from_slice(&[1, 2, 3, 4]);
        let path = temporary_path(name);
        fs::write(&path, output).unwrap();
        path
    }

    fn write_float_fixture(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        origin_y: f64,
    ) -> std::path::PathBuf {
        write_float_fixture_with_values(
            name,
            origin_x,
            pixel_width,
            origin_y,
            None,
            vec![0.0, 10.0, 20.0, 30.0],
        )
    }

    fn write_float_fixture_with_values(
        name: &str,
        origin_x: f64,
        pixel_width: f64,
        origin_y: f64,
        nodata: Option<&str>,
        values: Vec<f32>,
    ) -> std::path::PathBuf {
        let path = temporary_path(name);
        let transform = GeoTransform {
            origin_x,
            pixel_width,
            skew_x: 0.0,
            origin_y,
            skew_y: 0.0,
            pixel_height: -pixel_width,
        };
        let data = Array2::from_shape_vec((2, 2), values).unwrap();
        let mut builder = GeoTiffBuilder::new(2, 2)
            .epsg(4326)
            .transformation_matrix(transform.to_transformation_matrix());
        if let Some(nodata) = nodata {
            builder = builder.nodata(nodata);
        }
        builder.write_2d(&path, data.view()).unwrap();
        path
    }

    type Entry = (u16, u16, u32, Vec<u8>);
    fn entry(tag: u16, kind: u16, count: u32, bytes: Vec<u8>) -> Entry {
        (tag, kind, count, bytes)
    }
    fn u16_bytes(value: u16) -> Vec<u8> {
        value.to_le_bytes().to_vec()
    }
    fn u32_bytes(value: u32) -> Vec<u8> {
        value.to_le_bytes().to_vec()
    }
    fn shorts_bytes(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn doubles_bytes(values: &[f64]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn cleanup(paths: &[&std::path::Path]) {
        for path in paths {
            let _ = fs::remove_file(path);
        }
    }

    fn temporary_path(name: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("floodlens-{name}-{stamp}.tif"))
    }
}
