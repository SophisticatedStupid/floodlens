# FloodLens Phase 6D Adversarial Test Report

## Baseline and scope

- Latest commit at start and end: `1d577df` (`Checkpoint: Phase 6B safety fixes`).
- Initial Git status: Phase 6C report and `tests/phase6c_e2e.rs` were uncommitted; no other untracked paths were present.
- No production source changes were made in Phase 6D.
- No commit, reset, rebase, or remote operation was performed.
- Fixtures use isolated temporary directories guarded by `TempDirGuard`.

## Verified and passing

### Existing full workflow

`phase6c_known_answer_pipeline_through_production_protocol` drives the production process through inspection, preparation, masking, AHP, overlay, classification, and report generation.

It explicitly asserts:

- subprocess success status and status handshake;
- Float32 preparation/masking outputs;
- Float64 overlay output;
- UInt8 classified output;
- EPSG:4326;
- NoData `-9999` for source/masked/overlay outputs and `0` for classified output;
- all six affine coefficients `[0, 1, 0, 4, 0, -1]` at every output stage;
- exact overlay pixel values within `1e-12`;
- exact classified mask `[1,1,0,0,1,1,0,0,2,2,0,0,2,2,0,0]`;
- class counts, NoData counts, provenance, and saved-report written status.

### AOI adversarial cases

`phase6d_aoi_holes_multipolygons_overlap_and_nodata` drives `mask_rasters` through the production protocol and asserts complete masks:

- Polygon with an interior hole: 12 selected cells and exact 16-cell output mask.
- Separated MultiPolygon: 2 selected cells and exact 16-cell output mask.
- AOI completely outside raster: coverage `none` and all cells NoData.
- AOI fully covering raster: coverage `full`.
- Source NoData inside a fully selected AOI remains NoData.

### Failure and operational cases

`phase6c_protocol_and_failure_cases_are_structured` asserts:

- malformed JSON returns a structured error;
- unknown command returns a structured error;
- all-NoData classification returns `no_valid_pixels`;
- report-write failure returns `report_write_failed` and identifies the already-written classified output;
- subprocesses exit successfully for these handled protocol-level errors;
- temporary cleanup is performed by the guard.

### Existing regression tests

The 27 unit tests cover:

- AHP normalization, reciprocity, diagonal validation, undefined consistency, and known weights;
- standardization and categorical lookup;
- source/reference/criterion output collisions;
- UInt64 rejection before lossy conversion;
- invalid classification NoData;
- quantile ties and constant values;
- ambiguous/conflicting CRS metadata;
- rotated-transform inspection;
- NoData propagation and overwrite protection.

## Defect found and fixed

No new production defect was found in the Phase 6D adversarial campaign. The adversarial tests exposed no mismatch between the documented AOI center rule and observed masks.

## Failing or blocked

None in the executed suite.

## Not tested or unsupported

- Real Shapefile sidecar fixtures (`.shp/.shx/.dbf/.prj`).
- Real GeoPackage layer fixtures and explicit layer selection.
- Rotated/skewed raster masking through the production protocol; rotated affine handling is covered by existing unit tests, but not this new AOI integration test.
- Large-raster runtime and peak-memory behavior.
- Broad GeoTIFF codec/GDAL interoperability.
- Reprojection and implicit resampling.
- Calibrated flood probability or observed-flood predictive accuracy.
- Physical writer failure injection beyond the reproducible report-directory failure.

## Final command results

- `cargo fmt -- --check`: passed.
- `cargo test`: passed — 27 unit tests and 3 integration tests.
- `cargo check`: passed.
- `cargo build --release`: passed.
- `git diff --check`: passed.

The 4x4 adversarial fixtures are correctness fixtures, not production-scale performance evidence. All verified values are susceptibility indices or classifications; none represents calibrated flood probability.
