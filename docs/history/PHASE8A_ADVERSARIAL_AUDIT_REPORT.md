# FloodLens Phase 8A — Adversarial Correctness Audit and Independent Defect Reproduction

**Audit date:** 2026-11-04
**Repository:** FloodLens for RustGIS
**Branch:** `master`
**Commit:** `073e63368cd70898dc4da1a858fa14098454beb7` (`Checkpoint: Phase 7D host verification blocked`)
**Scope:** independent reproduction of ten externally reported defects, using the real library and the real executable. Audit and reproduction only; production code was not repaired.

---

## 1. Executive summary

All ten external findings were investigated with executed tests, not by reading source alone. Twenty-three new tests (plus one ignored fixture generator) reproduce each claim against the production library and the production binary, with every subprocess bounded and every temporary directory cleaned up.

**Verdict counts (one primary classification per finding):**

| Primary classification | Count | Findings |
|---|---|---|
| CONFIRMED | 6 | F1, F3, F4, F5, F7, F8 |
| PARTIALLY CONFIRMED | 4 | F2, F6, F9, F10 |
| NOT REPRODUCED | 0 | — (one sub-claim not reproduced, inside F6) |
| FALSE POSITIVE | 0 | — (two sub-claims disproved, inside F9 and F10) |
| DESIGN TRADE-OFF | 0 | — (three sub-claims are defensible design, inside F9/F8) |
| HOST-DEPENDENT | 0 | — (one sub-claim depends on host parsing, inside F9) |
| NOT VERIFIED | 0 | — |

**One additional defect was found that is not in the external list:** every command-level error is emitted as `{"error": {"code": …, "message": …}}`, but the documented process protocol allows only `{"error": "text"}` as the final line. The host logs and skips non-protocol lines, so a host-conforming parser may never see these errors at all. Classified separately as **N1** (High).

**Highest-impact confirmed defects:**

1. **F1** — bilinear resampling on an identical source/reference grid converts the entire last row and column to NoData, even where interpolation weight is exactly zero; without a source NoData value the whole operation fails. Confirmed with pixel values.
2. **F3** — a batch can overwrite a raster that a later operation in the same batch still needs; both operations then report success and the second result is computed from the first result. Duplicate destinations silently keep only the last write.
3. **F5** — a normal projected Shapefile `.prj` (UTM, WKT1 or WKT2) is rejected as “no unambiguous EPSG authority”, because the extractor refuses any text containing more than one EPSG identifier. Only geographic WKT works today.
4. **F2** — a raster with a CRS GeoKey but no affine transform reaches `source.transform.unwrap()` in classification, panics, exits 101, and prints nothing on stdout.
5. **F4** — the same EPSG:4326 with differing *citation text* is reported as `crs_mismatch` by `prepare_rasters` while `mask_rasters` and `weighted_overlay` accept it, and `inspect_rasters` disagrees with both.

The conservative design of the codebase holds up well: no silent reprojection, NoData is never invented, overwrite is opt-in, and most failures are structured. The confirmed defects are edge cases and cross-command inconsistencies in otherwise careful code, with one protocol-level contract violation.

**Production changes: none.** `git diff` is empty; the working tree contains only the new test file and this report (both untracked).

---

## 2. Repository and toolchain state

Verified before testing and re-verified after the final run:

```text
$ git rev-parse HEAD
073e63368cd70898dc4da1a858fa14098454beb7
$ git log --oneline -1
073e633 Checkpoint: Phase 7D host verification blocked
$ git status --short --branch
## master
?? tests/phase8a_adversarial.rs
?? PHASE8A_ADVERSARIAL_AUDIT_REPORT.md
```

- Commit `073e633` exists in history and is the checked-out `HEAD`.
- `git diff --check` → exit 0 (no whitespace errors, no tracked-file changes).
- No tracked file was modified, added, or removed. `plugin/plugin.json` and `plugin/bin/floodlens_core.exe` are untouched.

**Toolchain and host:**

| Item | Value |
|---|---|
| rustc | 1.99.1 (58cf8f9c3 2026-10-13) |
| cargo | 1.99.1 (5f94df478 2026-08-27) |
| OS | Microsoft Windows 11 Pro, 10.0.26300 |
| CPU / RAM | Intel i5-1135G7, 4 cores / 8 threads, 31.7 GB |
| Packaged executable | `plugin/bin/floodlens_core.exe`, 5,309,440 bytes, SHA-256 `0DC93C9CAF8FA910448F6C5C3847F1BD9E7E2FF317A25E68DA9968FDAC828924` |
| Release executable | `target/release/floodlens_core.exe`, identical SHA-256 |

The packaged executable and the locally built release binary are byte-identical, so the memory benchmark exercises exactly the shipped artifact.

**Existing coverage relevant to the findings** (27 unit tests, 5 active e2e tests, 2 ignored scaling tests):

- F1: `preparation_supports_bilinear_for_float_continuous_data` (`src/lib.rs:2962`) asserts only `shape() == [2, 2]`; it never inspects a value. Edge pixels are untested.
- F2: all classification fixtures are georeferenced; no missing-transform case exists.
- F3: guards are tested only for a single operation vs its own input/reference; no cross-operation collision test.
- F4: `preparation_rejects_crs_mismatch_and_unsupported_bilinear` (`src/lib.rs:2915`) compares EPSG 4326 vs 32646; no citation-only difference, no cross-command comparison.
- F5: the only Shapefile fixture (`tests/phase6c_e2e.rs:589`) writes a geographic `GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]]` `.prj`; projected `.prj` is untested.
- F6: masking tests use Float32 NoData; no integer NoData representability case.
- F7: both scaling tests are `#[ignore]`d and assert values/timing only, never memory.
- F8: AHP tests use 1×1, 3×3 and out-of-scale matrices; no n > 10 case.
- F9: `phase6c_protocol_and_failure_cases_are_structured` (`tests/phase6c_e2e.rs:227`) asserts malformed JSON, unknown command and missing input produce *some* error, and codifies the object-shaped envelope at lines 264–274 (`error["code"] == "no_valid_pixels"`). No request-ID, multi-line, or no-reply case.
- F10: `PHASE7B_PACKAGING_REPORT.md` already recorded that `bin/floodlens_core` (the `default` entry) is absent; Phase 7D recorded that no host schema was available.

---

## 3. Test methodology

**New file:** `tests/phase8a_adversarial.rs` (24 tests: 23 active, 1 ignored fixture generator).

- Fixtures are written with the project’s own pinned `geotiff-writer` / `geotiff-reader` crates. Malformed-metadata cases use a small hand-written baseline-TIFF encoder inside the test file (`write_plain_tiff`), so no production code or fixture asset is needed.
- Shapefile AOIs are written with the project’s `shapefile` crate; the `.prj` is a literal WKT string per case.
- Every fixture lives under a unique `%TEMP%\floodlens-phase8a-<label>-<pid>-<nanos>` directory removed by `Drop`.
- Subprocess tests use `run_with(request, reply, timeout)`: stdin is kept open unless a host reply is supplied, the child is polled every 20 ms, killed at the deadline, then reaped with `wait_with_output`. The no-reply status case uses a 1.5 s bound; all other runs use 30 s. No child is left running.
- Library-level calls are used where the behavior is inside a command; subprocess calls are used where the question is about the wire protocol, exit status, or panic.
- Pixel values are read back from the produced GeoTIFF and asserted, not just output dimensions.
- Memory measurement: a PowerShell harness starts the release binary with a redirected stdin/stdout, writes the real request JSON, and samples `PeakWorkingSet64` every 10 ms until exit. Three runs per command per size. This measures **peak working set**, not private bytes, and misses peaks in processes shorter than ~300 ms (noted where relevant). 1024², 2048² and 4096² were measured; no 10 000² run was attempted.
- All Cargo commands ran with `--offline`.

Limitations recorded up front:

- No live RustGIS host was available (Phase 7D remains blocked). Host-behavior conclusions come from the authoritative RustGIS plugin documentation, not from an observed host.
- The measurement harness cannot separate the reader’s internal buffers from the plugin’s own `Vec<f64>` allocations; the memory model combines code tracing with measured totals.

---

## 4. Ten-finding reproduction matrix

| # | External claim (abridged) | Primary classification | Severity | Tests |
|---|---|---|---|---|
| F1 | Bilinear drops last row/column on identity grid | **CONFIRMED** | High | `finding1_*` (3) |
| F2 | Classification panics without transform/CRS | **PARTIALLY CONFIRMED** | High | `finding2_*` (4) |
| F3 | Batch output overwrites a later input; duplicate destinations collide | **CONFIRMED** | High | `finding3_*` (3) |
| F4 | CRS equivalence decided inconsistently across commands | **CONFIRMED** | Medium-High | `finding4_*` (4) |
| F5 | Projected Shapefile EPSG extraction rejects normal WKT | **CONFIRMED** | High | `finding5_*` (2) |
| F6 | NoData cast without representability check | **PARTIALLY CONFIRMED** | Low-Medium | `finding6_*` (1) |
| F7 | Whole-raster `Vec<f64>` copies; excessive memory | **CONFIRMED** (scaling risk) | Medium | measurement campaign + code trace |
| F8 | Undefined consistency accepted under `reject` for n > 10 | **CONFIRMED** (narrower) | Medium-High | `finding8_*` (2) |
| F9 | IDs not echoed; shapes differ; status blocks; one request; exit 0 | **PARTIALLY CONFIRMED** | High (envelope) / Low (rest) | `finding9_*` (3) |
| F10 | No permissions but calls `host.notify`; wrong executable path | **PARTIALLY CONFIRMED** | Medium (packaging) | `finding10_*` (1) |

Sub-claim verdicts inside the four partially confirmed findings:

| Sub-claim | Verdict |
|---|---|
| F2: accepts no-transform raster and panics | Reproduced (CRS present, transform absent) |
| F2: accepts raster with no CRS at all | Reproduced; accepted, output has no CRS (no panic) |
| F2: completely ungeoreferenced TIFF reaches the panic | **Not reproduced** — the reader rejects it first |
| F6: written pixels and NoData metadata disagree | **Not reproduced** — the writer refuses the tag |
| F6: NoData cast is unchecked at input, error is late/misleading | Reproduced |
| F9: request IDs not echoed | **False positive** — not part of the protocol |
| F9: response shapes differ | Reproduced — object `error` violates documented grammar (**N1**) |
| F9: status blocks without a reply | Reproduced while stdin is open; host-dependent beyond that |
| F9: only one request per process | **False positive** — documented one-process-per-call |
| F9: errors exit 0 | Design, not a defect; exit status is not the protocol’s error channel |
| F10: no permissions while calling `host.notify` | **False positive** — `notify` is not permission-gated |
| F10: `default` path missing from package | Reproduced — macOS/Linux cannot launch |

---

## 5. Detailed evidence for every finding

### Finding 1 — Bilinear resampling edge loss

**External claim.** `sample_bilinear` requires all four neighbouring pixels even when interpolation weights make one or more unnecessary; the last row and column can become NoData even when source and destination grids are identical.

**Actual source location.** `src/lib.rs:507–519` (`sample_bilinear`), `src/lib.rs:521–533` (`sample_index` bounds check), `src/lib.rs:440–500` (`prepare_one`), `src/lib.rs:117–123` (bilinear requires a float source).

**Procedure.**
1. Write a 4×4 Float32 raster with values 1…16, identity affine transform, EPSG:4326, NoData `-9999`.
2. Use the same file as `reference_path` and as the single input with `resampling: "bilinear"`; read back all 16 output pixels.
3. Repeat with the same raster and **no** NoData metadata.
4. Write a second 4×4 reference shifted half a pixel right/up so sample centres land on integer source coordinates, and inspect an interpolated interior pixel and the far edge.

**Expected.** On an identity grid, every output pixel equals its source value (weight of each missing neighbour is exactly 0). Only samples genuinely outside source coverage become NoData.

**Actual.**

```text
identity grid output (Float32, NoData -9999):
  [1.0,   2.0,   3.0,   -9999.0]
  [5.0,   6.0,   7.0,   -9999.0]
  [9.0,  10.0,  11.0,   -9999.0]
  [-9999.0, -9999.0, -9999.0, -9999.0]

fractional (half-pixel shifted) output:
  [3.5,  4.5,  5.5,  -9999.0]
  [7.5,  8.5,  9.5,  -9999.0]
  [11.5, 12.5, 13.5, -9999.0]
  [-9999.0, -9999.0, -9999.0, -9999.0]

same raster without NoData:
  {"status": "partial_failure",
   "error": {"code": "source_coverage_missing", ...}}
  no output file written
```

For the 4×4 identity case, `column = 3.5 - 0.5 = 3.0`, so `column0 = 3`, `dx = 0.0`; the stencil still fetches `column0 + 1 = 4`, which is out of bounds, and the whole pixel becomes `None`. The same applies to the last row. Seven of sixteen pixels (the entire last column, last row, and the corner) are destroyed. On the fractional grid the interpolation maths is correct (`3.5` = mean of 1, 2, 5, 6; `8.5` = mean of 5, 6, 9, 10), and the far column/row is defensibly NoData because those centres sit on or beyond the source extent (x = 4.0). The defect is specifically stencil completeness at the far edge with a zero-weight neighbour.

**Classification.** **CONFIRMED.**

**Severity.** High. Any bilinear prepare with an output grid equal to the source grid silently replaces its last row/column with NoData; if the source has no numeric NoData, the operation fails wholesale with `source_coverage_missing`. Continuous Float32/Float64 data is the only allowed bilinear input, so the affected class is the intended use case.

**Recommended next action (Phase 8B).** Clamp the neighbour index to `width-1` / `height-1`, or skip/renormalize zero-weight corners; add a regression test asserting all 16 identity values, plus a shifted-grid interior value, plus the no-NoData path.

---

### Finding 2 — Classification panic on missing georeferencing

**External claim.** `classify_susceptibility` may accept a raster without an affine transform or CRS and eventually panic at an `unwrap()`.

**Actual source location.** `src/lib.rs:1593–1720` (validation: data type and NoData only), `src/lib.rs:1929–1946` (`write_classified_output`), panic at `src/lib.rs:1937:49` (`source.transform.unwrap()`).

**Procedure.** Four fixtures, each classified through the real binary with `equal_interval`, `class_count: 2`:

| Fixture | Metadata | Result |
|---|---|---|
| A | CRS GeoKey 4326, **no** ModelPixelScale/Tiepoint/Transformation | panic |
| B | Baseline TIFF, no GeoTIFF tags at all | structured error, exit 0 |
| C | Transform, **no** CRS | accepted; output has no CRS |
| D | Transform + CRS | works |

**Expected.** A structured error (for example `input_transform_missing`), consistent with every other command; no panic; CRS policy consistent across commands.

**Actual.**

```text
A: inspect → readable=true, crs.present=true, transform=null
   classify → exit 101, stdout empty, stderr:
   thread 'main' (3600) panicked at src\lib.rs:1937:49:
   called `Option::unwrap()` on a `None` value
   no output raster, no report

B: inspect → readable=false, error=file_unreadable_or_malformed
   classify → exit 0, {"error":{"code":"file_unreadable_or_malformed", ...}}

C: classify → ok; output raster written; GeoTiffFile::epsg() == None

D: classify → ok
```

The completely ungeoreferenced TIFF never reaches the unwrap: `GeoTiffFile::open` rejects it earlier because GeoTIFF metadata is missing. The reachable panic requires a file that carries a CRS GeoKey but no transform tags — a real-world possibility for a partially georeferenced or hand-assembled GeoTIFF.

**Classification.** **PARTIALLY CONFIRMED.** The panic is real and reachable, but only in the CRS-present/transform-absent case; the claim’s broader “raster without an affine transform or CRS” is not reachable end-to-end because the reader rejects a fully ungeoreferenced file first.

**Severity.** High. A crash produces no protocol line at all; the host sees a process that exited 101 with empty stdout rather than a FloodLens error. Separately, classification is the only command that accepts a missing CRS, so its output policy differs from prepare/mask/overlay.

**Recommended next action.** Validate `transform.is_some()` and the CRS policy before reading values, return structured codes (`input_transform_missing`, `input_crs_missing`), and add a test for both.

---

### Finding 3 — Batch output/input collision

**External claim.** A batch can overwrite an input needed by a later operation, and duplicate destinations may silently discard earlier results.

**Actual source location.** `src/lib.rs:36–140` (`prepare_rasters` batch loop), `src/lib.rs:218–252` (`parse_preparation_operation`: guards only vs the operation’s own input and vs the reference), `src/lib.rs:645–700` (`mask_rasters` has the same single-operation guard shape at lines 690–697).

**Procedure.**
1. Reference 4×4 zeros; `first` = 1…16; `second` = 101…116. One request with `overwrite: true`:
   `[{path: first, destination: second}, {path: second, destination: third}]`.
   Read back `second` and `third`.
2. Same batch with `overwrite: false`.
3. Two operations writing to the same `shared.tif` with `overwrite: true`; read back the surviving values.

**Expected.** Reject a batch whose destination is any input or destination of the batch (or at minimum compute all results before writing). Duplicate destinations should be an error, not a silent last-writer-wins.

**Actual.**

```text
collision: status "success"; both operations "prepared"
  second[0]=1    second[15]=16      ← original 101…116 destroyed
  third[0]=1     third[15]=16       ← computed from the overwritten second

overwrite=false: {"code":"destination_exists"}; second still 101…116

duplicate destinations: status "success"; both "prepared"
  shared[0]=101  shared[15]=116     ← only the second result survives
```

**Classification.** **CONFIRMED.**

**Severity.** High. Silent corruption of a user’s raster and a false success report; with `overwrite: false` the same request is rejected, so the safety depends on a flag that here enables destroying a future input.

**Recommended next action.** Validate the whole batch before executing: collect inputs and destinations, reject duplicates and any destination equal to any operation’s input or the reference. Apply the same rule to `mask_rasters`, which shares the guard shape (code observation; only `prepare_rasters` was executed in this audit).

---

### Finding 4 — CRS equivalence inconsistency

**External claim.** Different operations compare CRS by different mechanisms and can treat semantically equivalent definitions as unequal.

**Actual source location.**
- `prepare_rasters`: `source.crs != reference.crs` (`src/lib.rs:109`) — full `CrsInfo` struct equality, including `projection_citation` / `geodetic_citation` strings.
- `inspect_rasters`: `"definition"` is `format!("{:?}", crs_kind())` (`src/lib.rs:387`, `2437–2455`), compared as a string in `compare_crs` (`src/lib.rs:2544–2562`).
- `mask_rasters` / `weighted_overlay`: `verified_epsg()` integer equality (`src/lib.rs:696–740`, `989–1000`).

**Procedure.** Two Float32 rasters, same 4×4 grid, same EPSG:4326, differing only in the geodetic citation text (`"WGS 84"` vs `"WGS 84 / alternate citation"`):
1. `inspect_rasters(a, b)` → `crs_equivalence`.
2. `prepare_rasters` with `a` as reference and `b` as input.
3. `mask_rasters` with `a` as reference and `b` as input, using a full-grid GeoJSON AOI.
4. `weighted_overlay` with `a` as reference and `b` as criterion.

Also: identical citations round-trip through prepare; different EPSG (4326 vs 32633) through inspect and prepare; missing CRS through inspect, prepare and mask.

**Expected.** One semantic rule for “same CRS” shared by every command; citation strings alone must not cause `crs_mismatch`.

**Actual.**

```text
crs_a = CrsInfo { .., horizontal: HorizontalCrs { geodetic_epsg: 4326,
          geodetic_citation: Some("WGS 84") } }
crs_b = CrsInfo { .., horizontal: HorizontalCrs { geodetic_epsg: 4326,
          geodetic_citation: Some("WGS 84 / alternate citation") } }

inspect_rasters      → crs_equivalence = "fail"
prepare_rasters      → status "partial_failure", code "crs_mismatch"
mask_rasters         → status "success", operation "masked"
weighted_overlay     → ok
identical citations  → prepare success, output preserves the citation
different EPSG       → inspect "fail"; prepare "crs_mismatch"
missing CRS          → inspect "unknown"/"unknown";
                       prepare "reference_crs_missing";
                       mask "reference_crs_missing_or_unidentified"
```

A raster pair that one command declares incompatible, two other commands process without comment. `inspect` additionally bases its decision on a debug-formatted enum rather than on the EPSG code, so two rasters whose `CrsKind`s differ only in citation produce the same `fail` verdict regardless of EPSG.

Different WKT representations of one CRS are not representable in GeoTIFF GeoKeys (the crate’s CRS model carries EPSG integers and citation strings only); the vector-WKT analogue is covered under F5.

**Classification.** **CONFIRMED.**

**Severity.** Medium-High. Legitimate “prepare to my own grid” workflows can be blocked by metadata cosmetics, and the three-way disagreement makes the compatibility report untrustworthy.

**Recommended next action.** One `crs_equivalent` helper: compare `CrsKind` and EPSG when both sides carry an authority code; fall back to full struct equality only when no EPSG is available. Use it in prepare, inspect, mask and overlay; add a test that asserts the same verdict from all four.

---

### Finding 5 — Projected Shapefile EPSG extraction

**External claim.** `extract_epsg_from_text` rejects normal WKT containing multiple EPSG authority identifiers (a geographic CRS and a projected CRS).

**Actual source location.** `src/lib.rs:2339–2366` (`extract_epsg_from_text`: counts every `EPSG` occurrence and returns `Some` only when exactly one was found), used by the Shapefile `.prj` loader.

**Procedure.** A 4×4 reference and source in EPSG:4326, and a Shapefile polygon covering the left half. `.prj` variants:

| Case | Content | Matches of `EPSG` |
|---|---|---|
| WKT1 UTM 33N | `PROJCS[…GEOGCS[…AUTHORITY[EPSG,4326]…]…AUTHORITY[EPSG,32633]]` | 7 |
| WKT2 | `PROJCRS[…BASEGEOGCRS[…ID[EPSG,4326]]…ID[EPSG,32633]]` | 2 |
| Geographic only | `GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]]` | 1 |
| No authority | `GEOGCS["WGS 84"]` | 0 |

Also: the geographic `.prj` with `aoi.crs_epsg: 3857` in the request.

**Expected.** WKT1/WKT2 projected CRS resolve to EPSG:32633 (then fail with `aoi_crs_mismatch` against the 4326 reference, which is correct); geographic resolves to 4326 and masks.

**Actual.**

```text
wkt1       → error "aoi_crs_missing_or_unidentified"
             ("The Shapefile .prj does not contain an unambiguous EPSG authority identifier.")
wkt2       → same error
geographic → success, selected_cell_count = 8
missing    → same error
crs_epsg=3857 with a 4326 .prj → success, aoi.crs.epsg = 4326
```

A projected AOI therefore cannot be used at all — not because reprojection is unimplemented (that would be a clean `aoi_crs_mismatch`), but because its CRS cannot even be identified. The explicit request CRS is silently ignored for Shapefiles, while a conflicting CRS in GeoJSON is rejected.

**Classification.** **CONFIRMED.**

**Severity.** High for usability. UTM is the normal CRS for flood-analysis rasters, so AOI masking is effectively limited to geographic data.

**Recommended next action.** Parse the outermost authority (WKT1 `PROJCS`/`PROJCRS` `AUTHORITY`/`ID`) instead of counting occurrences; reject only when no outer authority exists or when it conflicts with an inner projected authority. Decide and document whether `crs_epsg` may override a `.prj`, and reject conflicts rather than ignoring them.

---

### Finding 6 — NoData representability

**External claim.** NoData values may be cast into an output pixel type without checking whether they are representable, so pixels and metadata can disagree.

**Actual source location.** `src/lib.rs:419–425` (`nodata_value = raw.parse::<f64>()` with no range/integrality check), `src/lib.rs:550–565` (unchecked `*value as T` cast in `write_output`), writer-side rejection surfaced as `output_write_failed` in `prepare_one` / `mask_rasters`.

**Procedure.** A crafted UInt8 GeoTIFF carrying NoData `-9999` (and separately `0.5`, `300`), masked with a half-grid AOI; UInt8 with `255`; Int16 with `-9999`; Float32 with `-9999`. Pixel value and stored NoData tag are read back from every successful output.

**Expected (claim).** A written raster whose pixels and NoData metadata disagree.

**Actual.**

```text
u8 -9999: inspect readable=true, type UInt8, nodata "-9999"
          mask → status "partial_failure", code "output_write_failed",
                 message contains "not representable as u8"
                 leftover file: 0 bytes, not a readable GeoTIFF
u8 0.5   → same code
u8 300   → same code
u8 255   → success; nodata tag "255"; masked pixel 255   (consistent)
int16 -9999 → success; masked pixel -9999               (exact)
float32 -9999 → success; masked pixel -9999             (exact)
```

The input is accepted and the job runs to the write, where the pinned writer refuses the tag. No pixel/metadata disagreement was observed, so the corruption stated in the claim was **not reproduced**. What is reproduced is the missing input validation: the failure arrives late, under the code `output_write_failed` (which suggests an I/O problem), and leaves a zero-byte destination behind.

**Classification.** **PARTIALLY CONFIRMED.** Latent unchecked cast and late, misleading error confirmed; actual metadata/pixel disagreement not reproduced.

**Severity.** Low-Medium. No corruption, but a confusing error and an orphan file; the outcome depends on the writer’s validation remaining in place.

**Recommended next action.** Validate at load: integral types must have an integral sentinel inside the type’s range; return `unsupported_nodata` before processing. Delete partial output on write failure, or set `output_may_exist` consistently.

---

### Finding 7 — Memory scaling

**External claim.** Full rasters are decoded into multiple `Vec<f64>` allocations, creating potentially excessive memory use.

**Allocation trace (source, not measurement).**

| Stage | Allocation | Bytes/pixel |
|---|---|---|
| `read_values` (`src/lib.rs:416–438`) | `read_band::<T>` native buffer, then `Vec<f64>` | native (1–8) + 8 |
| prepare reference | full `Vec<f64>`, although only grid metadata is used | +8 |
| prepare source | full `Vec<f64>` | +8 |
| `prepare_one` output | `Vec<f64>` result | +8 |
| `write_output` | cast `Vec<T>` (f32 for Float32), moved into `Array2` | +4 |
| mask | `source.values.clone()` before masking | +8 |
| overlay, k criteria | one `Vec<f64>` per criterion + output + `values.to_vec()` in `write_float_output` | +8k + 24 |
| classify | source + `valid_values` + `Vec<u8>` output + `to_vec()` | +18 (quantile: +8 sorted copy) |

Reference rasters are fully decoded even by `prepare_rasters`, which only needs their dimensions, CRS and transform.

**Measured peak working set** (release binary, hash-identical to the packaged executable; three runs each; MiB):

| Grid | Pixels | prepare | mask | overlay (1 criterion) | classify |
|---|---|---|---|---|---|
| 1024² | 1,048,576 | 44.7 / 44.7 / 33.5 † | 44.3 / 44.8 / 29.7 † | 49.8 / 51.8 / 51.7 | 28.6 / 14.4 / 27.0 † |
| 2048² | 4,194,304 | 155.7 / 155.8 / 155.7 | 155.9 / 155.9 / 155.9 | 177.8 / 177.8 / 177.8 | 95.7 / 87.7 / 95.2 |
| 4096² | 16,777,216 | 593.8 / 593.8 / 593.8 | 594.0 / 593.9 / 594.0 | 669.9 / 669.9 / 669.9 | 360.8 / 361.7 / 360.7 |

† 1024² processes finish in ~100 ms, so 10 ms sampling misses the true peak; treat those figures as lower bounds. The 2048² and 4096² figures are stable to ±0.1 MiB.

**Wall time** (ms, same runs): 4096² prepare 1339–1605, mask 1070–1129, overlay 1575–1826, classify 582–594; 2048² prepare 366–482, mask 323–400, overlay 534–687, classify 217–246.

**Derived model (measured, then linear fit on 2048²/4096²):**

- prepare/mask ≈ **34.6 MiB per megapixel + 11 MiB** (≈ 37 B/px at 4096²)
- overlay with 1 criterion ≈ **39.1 MiB/Mpx + 14 MiB** (≈ 42 B/px); each extra criterion adds ~7.6 MiB/Mpx (8 B/px)
- classify ≈ **21.1 MiB/Mpx + 7 MiB** (≈ 22.5 B/px); quantile adds ~7.6 MiB/Mpx

**Extrapolation, not measurement.** At 10 000² (100 Mpx): prepare ≈ 3.5 GB, mask ≈ 3.5 GB, overlay with one criterion ≈ 3.9 GB, overlay with four criteria ≈ 6.2 GB, classify ≈ 2.1 GB (quantile ≈ 3.1 GB). Nothing in the code rejects a large raster or streams rows; the only bound is available RAM and the allocation failure that follows.

**Classification.** **CONFIRMED** as a scaling risk. There is no guard, and every stage holds whole-raster `f64` buffers.

**Severity.** Medium. Not a correctness defect at the tested sizes, but a 10 000² overlay on an 8 GB laptop would exhaust memory, and the failure would be an allocation abort rather than a structured error.

**Recommended next action.** Add an explicit cell-count limit with an actionable error; avoid decoding the reference band; process mask/overlay/classify in row blocks; consider f32 accumulation where the accuracy budget allows.

---

### Finding 8 — AHP consistency screening

**External claim.** For matrices larger than ten, an unavailable random index may result in undefined consistency being treated as acceptable, even under a reject policy.

**Actual source location.** `src/lib.rs:1309–1313` (`ahp_random_index`: table 1…10, `None` beyond), `src/lib.rs:1264–1278` (`inconsistent = false` in both undefined branches), `src/lib.rs:848–858` (`ahp_weights` rejects only when `inconsistent` is true), `src/lib.rs:893–903` (overlay applies an additional `allow_undefined_consistency` rule).

**Procedure.** Valid Saaty-style consistent matrices at n = 2, 3, 10 and 11; a cyclic (deliberately inconsistent) 10×10 and 11×11; `consistency_policy: "reject"` with `allow_undefined_consistency` absent, `true`, and `false`; the reciprocal out-of-scale matrix `[[1,1000],[0.001,1]]`.

**Expected.** Under `reject`, a matrix whose consistency cannot be verified must not be accepted silently.

**Actual.**

```text
n=2  consistent  → cr=null, status "undefined_random_index_zero", accepted
n=3  consistent  → cr=0.0,  status "pass", accepted
n=10 consistent  → cr=-1.324650886950224e-16, status "pass", accepted
n=10 cyclic      → error "inconsistent_matrix", cr=0.5217341298233399
n=11 cyclic, reject, allow=None  → accepted; cr=null;
                   status "undefined_random_index_unavailable";
                   first weights [0.333, 0.224, 0.150]
n=11 cyclic, reject, allow=true  → identical, accepted
n=11 cyclic, reject, allow=false → identical, accepted
[[1,1000],[0.001,1]] → accepted; weight 0.999000999…; cr=null;
                   status "undefined_random_index_zero"
```

So the reject policy screens n ≤ 10 (the 10×10 cyclic case is caught at CR 0.522) but is bypassed for n > 10 regardless of the allow flag. `ahp_weights` ignores `allow_undefined_consistency` entirely, while `weighted_overlay` refuses an undefined CR unless it is explicitly `true` — the same matrix is treated differently by the two commands.

**Classification.** **CONFIRMED** (narrower: requires n > 10 or an RI-unavailable size).

**Severity.** Medium-High for methodological integrity: a user who selects “reject” reasonably believes consistency was screened.

**Recommended next action.** Treat undefined consistency as failure under `reject` unless `allow_undefined_consistency: true`, in `ahp_weights` as well as overlay; validate the Saaty 1–9 scale separately (methodological gap, not part of this implementation claim); clamp the tiny negative CR (`-1.3e-16`) to zero for display.

The n = 2 case is mathematically defensible: every 2×2 reciprocal matrix is consistent, so CR is identically zero. The out-of-scale 1:1000 case is a scale-validation gap rather than a consistency bug.

---

### Finding 9 — Plugin protocol consistency

**External claim.** Request IDs are parsed but not echoed; response shapes differ; status may wait indefinitely for a second input line; only one request is processed; error paths exit zero.

**Actual source location.** `src/main.rs:8–201`: one request line read, `id` parsed at line 39 and never written back, command errors printed as `json!({ "error": error })` where `error` is an object, protocol errors as string `error`, `status` blocks on `lines.next()` (line 138) with no timeout.

**Authoritative contract.** RustGIS `docs/plugins.md`, “Process plugins → The protocol”:

- Each command or tool call starts the program **once**.
- The program writes `{"call": …}`, `{"log": …}`, `{"progress": …}` lines and **last** `{"ok": value}` or `{"error": "text"}`.
- “Output lines that aren’t protocol messages are logged and skipped”.
- RustGIS closes the program’s input after the result; a command is stopped after 2 minutes.

There is no request-ID echo and no multi-request mode in the contract, so those two claims are not defects.

**Procedure and actual results.**

| Case | stdout | exit |
|---|---|---|
| Request with `request_id: "audit-request-1"` | `{"ok":{…}}` — neither `id` nor `request_id` echoed | 0 |
| Empty JSON object, no `kind`/`id` | `{"error":"Unsupported FloodLens request: kind=, id="}` | 0 |
| Valid `status` + host reply | `{"call":{"op":"host.notify",…}}` then `{"ok":{"message":"FloodLens is running.","version":"0.1.0"}}` | 0 |
| `status`, stdin held open, no reply | only the `call` line; still running at 1.5 s → killed | killed (test) |
| `status`, stdin closed | `call` line, then `{"error":"RustGIS did not reply to the notification request."}` | 0 |
| Malformed JSON | `{"error":"Invalid JSON request: …"}` | 0 |
| Unknown command | `{"error":"Unsupported FloodLens request: kind=command, id=unknown_command"}` | 0 |
| Two request lines in one process | one response only (second line ignored) | 0 |
| Missing-file command | `{"error":{"code":"file_missing","message":…}}` | 0 |

**Sub-claim verdicts.**

1. **IDs not echoed — FALSE POSITIVE.** The documented request carries an `id` so the program can dispatch; the reply is positional. No correlation field exists in the protocol.
2. **Response shapes differ — CONFIRMED as a contract violation (N1).** The documented grammar admits only a string value for `error`. Every command-level failure (inspect, prepare, mask, AHP, overlay, classify) emits an object (`{"error":{"code":…,"message":…}}`), which by the documented rule is a non-protocol line: logged and skipped. The host would then see the program exit without a result instead of showing the plugin’s error. Protocol-level failures (malformed JSON, unknown request, host-reply errors) emit the documented string form, so the two shapes really do coexist. Whether the host implementation is lenient is not observable without the host (see §10), but the shipped form is not the documented one.
3. **Status blocks — PARTIALLY CONFIRMED.** It blocks indefinitely while stdin stays open; with EOF it returns a conforming string error and exits 0. The documented host replies and stops a command after 2 minutes, so “indefinitely” is not reachable in a conforming host, but the plugin has no self-timeout and a non-responding host costs the full 2 minutes.
4. **One request per process — FALSE POSITIVE.** One process per call is the documented model; ignoring a second line is correct.
5. **Errors exit 0 — DESIGN, not a defect.** The protocol carries the result on stdout; exit status is not an error channel. The real exit-status anomaly is the panic path (F2), which exits 101 and emits nothing.

**Classification.** **PARTIALLY CONFIRMED.** One genuine high-severity defect (the error envelope), one host-dependent blocking concern, two false positives and one design choice.

**Severity.** High for N1; Low for the rest.

**Recommended next action.** Emit `{"error": "<message>"}` (optionally `"CODE: message"`) on every failure path; consider a bounded wait for the host reply; leave IDs and single-request behavior as they are. Note that existing e2e assertions (`tests/phase6c_e2e.rs:264–274`) encode the object shape and must be updated with the fix.

---

### Finding 10 — Manifest permissions and platform executable path

**External claim.** The manifest declares no permissions while `status` invokes `host.notify`; the manifest points to `bin/floodlens_core` while the package contains `floodlens_core.exe`.

**Actual source location.** `plugin/plugin.json` (`runtime: "process"`, `run.windows`, `run.default`, `permissions: []`), `src/main.rs:127–137` (`host.notify` request).

**Authoritative contract.** RustGIS `docs/plugins.md`:

- `permissions` may contain only `edit`, `files`, `network`; empty by default. `host.notify` appears in the host-request table with no permission annotation, and the Safety section lists permissions only for project edits, file access and network access.
- `run` may name a program per platform (`windows`, `macos`, `linux`, and `default` when the platform has no entry).
- A process plugin is not sandboxed; permissions decide which host requests are answered, not what the program may do.

**Procedure and actual results.**

```text
permissions = []                       → host.notify is not a permission-gated request
run.windows = ["bin/floodlens_core.exe"] → file exists (5,309,440 bytes)
run.default = ["bin/floodlens_core"]     → file does NOT exist in the package
package contents                        → plugin.json + bin/floodlens_core.exe only
packaged exe, status with reply         → exit 0, 2 protocol lines
```

**Sub-claim verdicts.**

1. **No permissions while calling `host.notify` — FALSE POSITIVE.** `notify` needs no permission; an empty `permissions` array is correct and minimal.
2. **`default` executable path — PARTIALLY CONFIRMED.** On Windows the `windows` entry resolves and the packaged program runs. On macOS/Linux the `default` entry resolves to `bin/floodlens_core`, which the package does not contain, so launch fails. Docs describe `run` as allowing per-platform programs; this package is Windows-only in practice. Phase 7B already recorded the missing file but assumed host semantics that are now confirmed.
3. **Manifest/package inconsistency — CONFIRMED as a cross-platform packaging gap, not a Windows defect.** No `.rgplugin` archive and no release workflow exist in the repository, so a macOS/Linux build is not produced anywhere.

**Classification.** **PARTIALLY CONFIRMED.**

**Severity.** Medium (portability); none on Windows.

**Recommended next action.** Either ship a Windows-only `run` block (remove `default`) and state the platform support, or add macOS/Linux builds and matching `run` entries; add a packaging check that every declared entry exists in the package.

---

## 6. New tests added and their purpose

`tests/phase8a_adversarial.rs` — 23 active tests, 1 ignored generator.

| Test | Purpose |
|---|---|
| `finding1_bilinear_identity_grid_loses_last_row_and_column` | Identity-grid bilinear; asserts exact NoData at last column/row/corner and correct interior values |
| `finding1_bilinear_without_source_nodata_fails_the_operation` | Same grid without NoData; asserts `source_coverage_missing` and no output file |
| `finding1_bilinear_fractional_sampling_interior_is_correct_but_edges_are_not` | Genuine interpolation (3.5, 8.5) vs far-edge NoData |
| `finding2_classify_without_transform_panics` | CRS-only GeoTIFF; asserts exit 101, empty stdout, panic in stderr, no artifacts |
| `finding2_tiff_without_any_geotiff_metadata_is_a_structured_error` | Fully ungeoreferenced TIFF is rejected by the reader, not the classifier |
| `finding2_classify_accepts_missing_crs_but_panics_when_transform_is_also_missing` | Transform-only raster accepted with no CRS; both-missing structured error |
| `finding2_classify_georeferenced_raster_still_works` | Control: normal classification unaffected |
| `finding3_first_operation_can_destroy_the_second_operations_source` | Batch overwrites a later input; both report success |
| `finding3_batch_guard_only_protects_the_current_operations_input` | `overwrite: false` rejects the same batch; input survives |
| `finding3_duplicate_destinations_silently_discard_the_first_result` | Duplicate destinations; only the second write survives |
| `finding4_same_epsg_different_citation_is_inconsistent_across_commands` | Same EPSG, different citation: inspect/prepare fail, mask/overlay succeed |
| `finding4_prepare_output_metadata_roundtrip_with_citations` | Identical citation round-trips through prepare |
| `finding4_missing_crs_is_unknown_and_rejected` | Missing CRS: inspect unknown, prepare/mask structured rejection |
| `finding4_different_epsg_is_rejected_everywhere` | EPSG 4326 vs 32633 |
| `finding5_projected_shapefile_prj_is_rejected` | WKT1/WKT2 projected, geographic, no-authority `.prj` cases with real masking |
| `finding5_request_crs_is_ignored_for_shapefiles` | `crs_epsg: 3857` against a 4326 `.prj` |
| `finding6_nodata_can_disagree_with_written_pixels` | UInt8 −9999 / 0.5 / 300, UInt8 255, Int16, Float32; pixel and tag readback |
| `finding7_generate_scaling_fixtures` (`#[ignore]`) | Generates 1024²/2048²/4096² request fixtures under `target/phase8a-data` |
| `finding8_reject_policy_does_not_reject_undefined_consistency` | n = 2/3/10/11 consistent and cyclic; allow flag combinations |
| `finding8_out_of_scale_reciprocal_matrix_is_accepted` | `[[1,1000],[0.001,1]]` |
| `finding9_request_id_is_not_echoed_and_shapes_differ` | ID echo, error-shape comparison, unknown/missing params |
| `finding9_status_blocks_without_a_host_reply` | Bounded 1.5 s wait, kill, cleanup; with-reply control |
| `finding9_only_one_request_per_process_and_errors_exit_zero` | Two request lines, failing command exit status |
| `finding10_manifest_permissions_and_platform_paths` | Manifest parse, entry existence, notify usage, packaged-exe run |

Shared helpers (test-only): `AuditDir` (unique temp dir, `Drop` cleanup), `run_with` (bounded subprocess with optional host reply), `write_plain_tiff` (minimal baseline TIFF encoder for malformed metadata), `write_shapefile`, and typed raster writers/readers.

No production code, manifest, binary, or existing test was modified to make any case pass.

---

## 7. Test execution results

All commands run from the repository root, offline, on the stated toolchain.

```text
$ cargo fmt -- --check
exit 0

$ cargo check --offline
Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.25s
exit 0

$ cargo test --offline
     Running unittests src/lib.rs        27 passed; 0 failed; 0 ignored
     Running tests/phase6c_e2e.rs         5 passed; 0 failed; 1 ignored
     Running tests/phase6e_scaling.rs     0 passed; 0 failed; 1 ignored
     Running tests/phase8a_adversarial.rs 23 passed; 0 failed; 1 ignored
     Doc-tests                            0 passed; 0 failed; 0 ignored
exit 0

$ cargo test --offline --test phase8a_adversarial -- --nocapture --test-threads=1
test result: ok. 23 passed; 0 failed; 1 ignored; finished in 1.59s
59 EVIDENCE lines written to target/phase8a/audit-final.txt
exit 0

$ git diff --check
exit 0
```

Totals: **55 tests passed, 2 ignored (both pre-existing/resource tests), 0 failed.** No test was skipped, weakened, or marked ignored to obtain this result.

The memory campaign is reproducible with the ignored generator plus the harness:

```sh
cargo test --offline --test phase8a_adversarial finding7_generate_scaling_fixtures -- --ignored --nocapture
powershell -NoProfile -ExecutionPolicy Bypass -File target/phase8a/measure.ps1 \
  -Binary "$(pwd)/target/release/floodlens_core.exe" \
  -RequestPath "$(pwd)/target/phase8a-data/size-4096/prepare-request.json"
```

(The generator writes only synthetic zero/one rasters under `target/`, outside version control.)

---

## 8. Confirmed defects ranked by severity

| Rank | ID | Defect | Impact | Fix size |
|---|---|---|---|---|
| 1 | F1 | Bilinear fetches zero-weight neighbour past the edge | Silent NoData on last row/column of every identity-grid bilinear prepare; whole-job failure without NoData | Small |
| 2 | F3 | Batch destinations are not checked against the batch’s other inputs | Silent destruction of an input a later operation reads; false success | Small |
| 3 | F5 | `.prj` extractor requires exactly one EPSG occurrence | Normal projected Shapefile AOIs unusable | Small-Medium |
| 4 | N1 | `error` value is an object, not the protocol’s string | Host may skip the line and report no result instead of the plugin’s error | Small (plus test updates) |
| 5 | F2 | Classification unwraps a missing transform | Panic, exit 101, empty stdout, no structured error | Small |
| 6 | F4 | Three CRS-equivalence rules | Same-EPSG prepare blocked by citation text; commands disagree | Medium |
| 7 | F8 | Undefined consistency counts as consistent under `reject` | Unverified AHP weights accepted for n > 10 | Small |
| 8 | F7 | Whole-raster f64 buffers, no size guard | ~3.5–4 GB at 10 000² (one criterion); ~6 GB with four | Medium-Large |
| 9 | F6 | NoData representability checked only at write | Late, misleading `output_write_failed`; zero-byte artifact | Small |
| 10 | F10 | `run.default` names a file absent from the package | macOS/Linux launch failure; no archive or CI to produce them | Small-Medium |

No defect in this set silently changes the *values* of a normal successful computation without an accompanying signal except F1 and F3; those two are the priority.

---

## 9. False positives and design trade-offs

**False positives (disproved by the documented contract):**

- *Request IDs not echoed.* The protocol is positional and starts one process per call; there is no correlation field to echo.
- *Only one request per process.* Documented model; a second line is correctly ignored.
- *No permissions while calling `host.notify`.* `notify` is not one of the three permission-gated capabilities (`edit`, `files`, `network`); an empty permission list is correct.

**Design trade-offs (deliberate and defensible, with consequences):**

- *Conservative refusals.* No reprojection, no CRS relabelling, no invented NoData, overwrite opt-in, full affine-transform comparison including skew. These produce clear refusals where a looser tool would guess. The cost is that some legitimate requests fail (see F4/F5) and that genuine mistakes surface as policy errors rather than best-effort output.
- *Error exit code 0.* The documented protocol carries the result on stdout; exit status is not the error channel. The panic path (exit 101, no stdout) is the real anomaly.
- *AHP 2×2 undefined CR.* Every 2×2 reciprocal matrix is consistent, so `undefined_random_index_zero` with acceptance is mathematically sound; the defect is only the RI-unavailable branch (n > 10).
- *No Saaty 1–9 scale validation.* Out-of-scale matrices such as 1:1000 are accepted. This is a methodological policy gap, distinct from the consistency-screening defect; it should be decided explicitly (reject, warn, or document) rather than inferred from the claim.
- *Status waits for a host reply.* Asking the host to confirm `host.notify` is a legitimate design; only the lack of a local timeout is questionable.

**One thing the audit did not treat as a defect:** `inspect_rasters` writes `"definition": "Horizontal"` (a debug-formatted `CrsKind`). It is an opaque display token and does not claim to be a CRS definition; the problem is that other code compares it (F4), not that it exists.

---

## 10. Host-dependent questions

No live host was available (Phase 7D remains blocked); these questions cannot be settled from this workspace:

1. **How the host parses an `error` value that is an object.** The documentation says non-protocol lines are logged and skipped, which implies the object form yields “no result”. Whether the parser is lenient enough to accept an object and display `.message` is unknown.
2. **What the host reports for exit 101 with empty stdout.** Crash message, timeout, or silence — unknown; all three are worse than a structured error.
3. **How the 2-minute command timeout interacts with `status`.** The docs say a command is stopped after 2 minutes; whether the wait is reported as a timeout to the user is unknown.
4. **Whether plugin installation validates that every `run` entry exists on the current platform.** If it does, F10 fails at install time; if not, at launch.
5. **Whether `default` is consulted before or after a missing platform-specific entry.** Docs describe `default` as the fallback when the platform has no entry, which means a Windows-only package still points macOS/Linux at a nonexistent binary.

Answers require the host parser or a live run; neither exists in this checkout.

---

## 11. Recommended repair sequence for Phase 8B

Each step names the regression test that should accompany it. Fixes are ordered so that user-data safety precedes compatibility.

**P0 — data safety and protocol (before any new feature):**

1. **F3** — pre-validate the whole batch: duplicate destinations, and any destination that equals any operation’s input or the reference. Test: extend `finding3_first_operation_can_destroy_the_second_operations_source` to expect rejection.
2. **F1** — clamp or skip zero-weight stencil corners. Test: identity grid returns 1…16 exactly; shifted grid keeps 3.5/8.5; no-NoData path succeeds.
3. **N1/F9** — emit `{"error": "<message>"}` on every failure; update `tests/phase6c_e2e.rs` assertions that currently expect `error.code`. Test: every error path is a string-valued `error` and is the last line.
4. **F2** — validate transform and CRS before loading values; structured codes. Test: CRS-without-transform returns an error, exit 0, no artifacts.

**P1 — CRS compatibility:**

5. **F5** — resolve the outermost WKT authority instead of counting EPSG occurrences; decide the `crs_epsg` override rule and reject conflicts. Test: WKT1/WKT2 UTM resolves to 32633 and yields `aoi_crs_mismatch` against 4326; geographic still masks.
6. **F4** — one `crs_equivalent` helper used by inspect, prepare, mask, overlay; compare EPSG before citation. Test: citation-only difference gives the same verdict in all four commands.

**P2 — methodological and input validation:**

7. **F8** — undefined consistency fails under `reject` unless `allow_undefined_consistency: true`, in `ahp_weights` too. Test: n = 11 cyclic rejected by default, accepted only with the explicit flag; overlay unchanged.
8. **F6** — validate NoData representability at load (`unsupported_nodata`), remove partial outputs on write failure. Test: UInt8 −9999/0.5/300 rejected before processing; no leftover file.

**P3 — scale and packaging:**

9. **F7** — explicit cell-count limit with an actionable error; then row-block processing and no reference-band decode. Test: an over-limit request fails with a structured code; measured peak stays within the documented budget at 4096².
10. **F10** — either declare Windows-only `run` (remove `default`) and document it, or add macOS/Linux builds plus entries; add a packaging check that every declared entry exists. Test: manifest entries resolve in the built package.

**After each step:** rerun the full suite, the explicit Phase 8A file, and the memory harness; keep the Phase 8A tests as the regression baseline, converting the “observed defect” assertions into “expected correct behavior” assertions as each defect is fixed.

---

## 12. Production-file statement

**No production file was modified.**

- `src/lib.rs`, `src/main.rs`, `Cargo.toml`, `Cargo.lock`: unmodified.
- `plugin/plugin.json`, `plugin/bin/floodlens_core.exe`: unmodified.
- Existing tests (`src/lib.rs` test module, `tests/phase6c_e2e.rs`, `tests/phase6e_scaling.rs`): unmodified.
- Existing phase reports: unmodified.
- Nothing was committed, staged, or pushed.

Final Git state:

```text
$ git status --short --branch
## master
?? PHASE8A_ADVERSARIAL_AUDIT_REPORT.md
?? tests/phase8a_adversarial.rs

$ git rev-parse HEAD
073e63368cd70898dc4da1a858fa14098454beb7
```

The two untracked files are this report and the isolated audit test file, both permitted by the audit rules. Temporary fixtures and the evidence log live under `target/` and are not tracked.
