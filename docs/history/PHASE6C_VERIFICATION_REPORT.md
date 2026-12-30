# FloodLens Phase 6C Verification Report

## Baseline

- Starting commit: `1d577df` (`Checkpoint: Phase 6B safety fixes`).
- The working tree was clean before the Phase 6C harness/report changes.
- Protocol: one JSON request per process invocation; `status` performs the existing `host.notify` host-reply handshake.
- Fixtures are created under a unique temporary directory containing spaces and Unicode. Cleanup is guarded by `TempDirGuard` in [tests/phase6c_e2e.rs](./tests/phase6c_e2e.rs).

## Commands and outcomes

| Command | Result |
| --- | --- |
| `cargo fmt -- --check` | Pass |
| `cargo test` | Pass: 27 unit tests, 2 integration tests, 0 failures |
| `cargo check` | Pass |
| `cargo build --release` | Pass |
| `git diff --check` | Pass |
| Bundled `status` smoke test | Pass: host notification and final status response |
| Bundled classification missing-input smoke test | Pass: structured `file_missing` error |

No runtime or memory benchmark was collected. The 4x4 fixtures are correctness fixtures, not performance evidence.

## Deterministic known-answer workflow

Fixtures:

- Four-by-four Float32 GeoTIFFs.
- CRS: EPSG:4326.
- Full affine transform: `[0, 1, 0, 4, 0, -1]`.
- Criterion values: row-major `1..16`.
- Source NoData: `-9999`.
- AOI: GeoJSON rectangle `x=0..2`, `y=0..4`, with explicit EPSG:4326.
- Cell-center rule: centers at `x=0.5` and `x=1.5` are inside; centers at `x=2.5` and `x=3.5` are outside.

Expected versus observed:

| Stage | Expected | Observed |
| --- | --- | --- |
| Inspection | CRS/grid equivalent, 4x4 dimensions | Matched |
| Preparation | Same dimensions, CRS, transform, Float32 output | Matched |
| AOI mask | 8 selected cells, 8 NoData cells | Matched |
| AHP | Equal weights `0.5, 0.5`; `lambda_max=2`; `CI=0`; CR undefined for `n=2` | Matched; explicit acknowledgement supplied |
| Overlay | Valid cells `(raw-1)/15`; outside AOI `-9999` | Matched within `1e-12` |
| Classification | Equal interval, 2 classes; class counts 4 and 4; NoData count 8 | Matched |
| Report | Written status, output metadata, provenance, class counts | Matched |

Every preparation, masking, overlay, and classified output was explicitly checked against `[0, 1, 0, 4, 0, -1]` using all six coefficients exposed by `GeoTiffFile::transform()`.

| Output | Data type | CRS | NoData | Observed transform |
| --- | --- | --- | --- | --- |
| Prepared A/B | Float32 | EPSG:4326 | -9999 | `[0, 1, 0, 4, 0, -1]` |
| Masked A/B | Float32 | EPSG:4326 | -9999 | `[0, 1, 0, 4, 0, -1]` |
| Continuous overlay | Float64 | EPSG:4326 | -9999 | `[0, 1, 0, 4, 0, -1]` |
| Classified output | UInt8 | EPSG:4326 | 0 | `[0, 1, 0, 4, 0, -1]` |

The classified pixel assertion is exactly:

```text
[1, 1, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 2, 2, 0, 0]
```

## Regression coverage mapping

| Claim | Test and evidence | Type |
| --- | --- | --- |
| Source/reference/criterion output collisions | `output_paths_cannot_match_reference_or_overlay_criterion`; `classification_explicit_thresholds_and_overwrite_protection` | Unit |
| UInt64 exactness rejection | `uint64_processing_is_rejected_before_lossy_conversion` | Unit |
| Invalid classification NoData | `invalid_classification_nodata_is_not_replaced_with_zero` | Unit |
| Undefined AHP consistency acknowledgement | `undefined_consistency_requires_overlay_acknowledgement`; `ahp_rejects_non_reciprocal_and_reports_undefined_one_criterion` | Unit |
| Ambiguous/conflicting CRS metadata | `ambiguous_and_conflicting_aoi_crs_are_rejected` | Unit |
| Quantile ties | `classification_quantile_ties_and_constant_values_are_reported` | Unit |
| Constant raster | `classification_quantile_ties_and_constant_values_are_reported` | Unit |
| All-NoData raster | `phase6c_protocol_and_failure_cases_are_structured` | Integration |
| Malformed JSON | `phase6c_protocol_and_failure_cases_are_structured` | Integration |
| Unknown command | `phase6c_protocol_and_failure_cases_are_structured` | Integration |
| Paths with spaces and Unicode | `phase6c_known_answer_pipeline_through_production_protocol` | Integration |
| AOI boundary-center behavior | `phase6c_known_answer_pipeline_through_production_protocol`; `mask_uses_cell_centers_and_preserves_source_nodata` | Unit + integration |
| Preparation/masking/overlay/classification transforms | Explicit six-coefficient assertions in `phase6c_known_answer_pipeline_through_production_protocol` | Integration |
| NoData propagation | `weighted_overlay_propagates_required_nodata`; classification and end-to-end pixel assertions | Unit + integration |
| Report contents and written status | Saved-report assertions in `phase6c_known_answer_pipeline_through_production_protocol` | Integration |
| Report-write failure and partial output | `phase6c_protocol_and_failure_cases_are_structured` | Integration |
| Shapefile AOI | No matching test | Not tested |
| GeoPackage AOI | No matching test | Not tested |
| Physical writer-failure injection beyond the report-directory failure | No matching test | Not tested |

## Limitations and interpretation

- Real-world flood calibration and predictive accuracy were not tested.
- Large-raster performance and peak memory were not measured.
- Comprehensive GDAL interoperability across codecs and CRS variants was not tested.
- Shapefile and GeoPackage end-to-end fixtures were not included in this campaign.
- Reprojection, implicit resampling, classification calibration, and susceptibility-probability interpretation remain unsupported or unverified.
- The verified products are susceptibility indices and categories only; they do not establish observed flood risk or calibrated flood probability.
