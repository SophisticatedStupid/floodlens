# FloodLens

Flood susceptibility mapping as a [RustGIS](https://github.com/opengeos/RustGIS) process plugin:
check and align criterion rasters, mask them by an area of interest, weight them with the
Analytic Hierarchy Process (AHP, Saaty 1980), overlay them into a continuous susceptibility index
and classify it.

The analysis lives in a host-independent library, so the same code and tests can back other
hosts (a QGIS Processing provider is planned).

**Install:** download `floodlens-<version>.rgplugin` from the
[latest release](https://github.com/SophisticatedStupid/floodlens/releases/latest) and install it
with **Plugins › Plugin Manager › Settings › Install From File…** (RustGIS 0.14.0 or later).

| Crate | What it is |
|---|---|
| [`crates/floodlens-core`](crates/floodlens-core) | The analysis library, plus a `floodlens_core` command line (one JSON request in, one JSON report out) for hosts other than RustGIS. |
| [`crates/floodlens-rustgis`](crates/floodlens-rustgis) | The RustGIS adapter: speaks the RustGIS process-plugin protocol and maps each tool's parameters onto the library. |
| [`plugin/plugin.json`](plugin/plugin.json) | The RustGIS plugin manifest. |

## Tools

All six appear in the RustGIS Tools pane under **FloodLens**, and run from the command line,
Python and the AI assistant like any geoprocessing tool (`plugin:floodlens/<id>`).

| Tool | Id | Result |
|---|---|---|
| Inspect Raster Compatibility | `inspect-rasters` | A table: same CRS, footprint overlap (Separating Axis Theorem), identical grid, overlay readiness. |
| Prepare Rasters | `prepare-rasters` | Up to 8 rasters aligned to a reference grid (Nearest or Bilinear), written as `<name>_aligned.tif`. Never reprojects. |
| Mask Rasters by AOI | `mask-rasters` | Up to 8 aligned rasters with cells outside a polygon layer set to NoData (cell-centre rule), written as `<name>_masked.tif`. |
| Calculate AHP Weights | `ahp-weights` | A weights table and λmax, CI and CR. A matrix with CR ≥ 0.10 is rejected unless *Warn* is chosen. |
| Weighted Overlay | `weighted-overlay` | A susceptibility index GeoTIFF in 0–1 from up to 8 standardized criteria and AHP weights. NoData in any criterion stays NoData. |
| Classify Susceptibility | `classify-susceptibility` | A UInt8 class GeoTIFF (Quantile, Equal interval or Explicit thresholds) and a JSON report. |

RustGIS tools return tables and messages; raster results are GeoTIFFs written where you choose,
and the messages name each file. Add them to the map with **Add Data**.

### Text parameters

- **Pairwise matrix**: one row per criterion, in order; rows separated by `;` or new lines,
  entries by spaces or commas; fractions allowed: `1 3 5; 1/3 1 3; 1/5 1/3 1`. A JSON array of
  numbers also works.
- **Standardization rules** (Weighted Overlay): one per criterion raster, in order, separated by
  `;`:
  - `minmax MIN MAX higher` or `minmax MIN MAX lower`, optionally followed by `clamp`. `higher`
    means higher raw values are more susceptible. Values outside the range fail the run unless
    `clamp` is given.
  - `categorical 1=1, 2=0.6, 3=0.2`: a score in 0–1 for every class value.
- **Criteria**, **names**, **labels**, **thresholds**: separated by commas.

## What FloodLens refuses rather than guesses

- **No reprojection.** Every raster must be in the reference raster's CRS, and the AOI layer too.
  "Same CRS" means the same model type and EPSG codes; citation text is ignored.
- **No invented NoData.** A raster that needs NoData (uncovered cells, masked cells) must declare
  a numeric NoData its data type can hold.
- **No silent overwrite.** An existing output is refused unless *Replace existing outputs* is
  ticked, and an output may never be one of the run's inputs.
- **No unverifiable consistency.** Past 10 criteria Saaty's random index is unavailable; under
  *Reject* that is refused.
- **Bounded memory.** Rasters are held in memory, so one larger than 25 million cells
  (5,000 × 5,000) is refused. Set `FLOODLENS_MAX_CELLS` to raise the limit on a machine with the
  memory.

The index ranks relative susceptibility from the weights and rules you give it. It is not a
calibrated flood probability.

## Build, test and install

Requires Rust 1.88 or later (edition 2024).

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p floodlens-rustgis
python scripts/package.py          # dist/floodlens-<version>.rgplugin
python scripts/package.py --dev    # copy the binary into plugin/bin/ for a folder install
```

Install the package with **Plugins › Plugin Manager › Settings › Install From File…**, or
`rustgis-cli plugins install dist/floodlens-0.2.0.rgplugin`. For development,
`rustgis-cli plugins install ./plugin` runs the folder in place.

A local build packages only the platform it was built on, and its manifest lists only that
platform. The [releases](https://github.com/SophisticatedStupid/floodlens/releases) carry one
package with Windows, Linux and macOS (universal) binaries, built by
[.github/workflows/release.yml](.github/workflows/release.yml) for each `v*` tag.

FloodLens is a process plugin, so it runs in the desktop app and on the command line,
not in the web app.

### Try it

```sh
cargo run -p floodlens_core --example demo_data -- demo
```

writes four criterion rasters, a coarser rainfall raster to align and a polygon AOI (all
invented, in EPSG:32646) to `demo/`.

## History

The reports in [docs/history](docs/history/) record the prototype's verification and audit. The Phase 8A findings are
fixed: F1 (bilinear edge), F2 (missing transform), F3 (batch collisions), F4 (one CRS rule),
F5 (projected `.prj`), F6 (NoData representability), F8 (undefined consistency), N1/F9 (RustGIS
errors are text), F10 (run entries match the package); F7 has a cell budget, while block-wise
processing is still to come. The tests named after each finding assert the fixed behaviour.

## License

MIT. See [LICENSE](LICENSE).
