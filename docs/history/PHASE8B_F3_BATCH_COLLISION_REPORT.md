# FloodLens Phase 8B — F3 Batch Destination Collision Protection

**Date:** 2026-11-04
**Repository:** FloodLens for RustGIS
**Branch:** `master`
**Base commit:** `073e63368cd70898dc4da1a858fa14098454beb7`
**Scope:** F3 only, from `PHASE8A_ADVERSARIAL_AUDIT_REPORT.md`. No other Phase 8A finding was addressed. Nothing was committed or pushed.

---

## 1. Summary

Batch raster operations (`prepare_rasters` and `mask_rasters`) validated each destination only against its own input and the shared reference. Execution is sequential, so operation *N* could overwrite a file that operation *N+1* had not read yet, and two operations could silently write the same destination. The audit reproduced this for `prepare_rasters`; this phase independently reproduced the same defect for `mask_rasters`, then fixed both.

The repair adds one preflight pass over the whole batch, before any write, using a stronger shared path-identity function. The new regression suite contains 17 tests; 10 of the original 15 failed before the fix, and the final state is 17/17 passing with the full suite green.

**Verdicts:**

| Claim | Result |
|---|---|
| A prepare destination can destroy a later operation's input | Reproduced before the fix; now rejected |
| Duplicate prepare destinations silently keep the last write | Reproduced; now rejected |
| `mask_rasters` has the same batch-wide vulnerability | **Independently reproduced and fixed** |
| Case-only destination differences alias on Windows | Reproduced; now rejected |
| `..` through a non-existent directory aliases on Windows | Reproduced; now rejected |
| Trailing-space/dot destination aliases on Windows | Reproduced; now rejected |
| A valid, non-colliding batch still succeeds | Verified for both commands |

---

## 2. Root cause

**Files:** `src/lib.rs`

- `prepare_rasters` (`src/lib.rs:36`) parsed operations one at a time. `parse_preparation_operation` (`src/lib.rs:218`) compared a destination only with **its own** input (`destination_is_source`) and checked `destination.exists() && !overwrite`. The batch loop then compared each destination only with the reference (`destination_is_reference`). No check compared a destination with another operation's input or destination.
- `mask_rasters` (`src/lib.rs:645`) had the same shape at `src/lib.rs:690–697`: `same_path(input, destination) || same_path(reference, destination)`, then `destination_exists`. No batch-wide inventory.
- Execution then loaded each input at write time, inside the results loop. Once operation 1 wrote to operation 2's input, operation 2 read the already-replaced file and reported success.

The existing `same_path` (`src/lib.rs:260` before the change) already handled ordinary absolute/relative paths, case-insensitivity on Windows and canonicalization, but two Windows alias classes escaped it:

1. `missing\..\second.tif` — `canonicalize` fails when `missing` does not exist, and the fallback kept the raw parent containing `..`. Windows itself resolves `..` lexically and writes to `second.tif`. Confirmed on this machine: writing `missing\..\target.txt` overwrote `target.txt` with `missing` absent.
2. `second.tif ` / `second.tif.` — Win32 drops trailing spaces and dots, so these name the same file. For an existing target `canonicalize` resolves them, but for a destination that does not exist yet the fallback preserved the suffix, so two destinations differing only by a trailing dot compared as distinct while writing one file.
3. A less severe gap: the fallback for a non-existent file did not lexically resolve `.`/`..` before appending the file name, so paths could compare differently than the OS resolves them.

---

## 3. Production changes

### 3.1 Path identity (`src/lib.rs:280–350`)

`lexical_normalize` (new, `src/lib.rs:280`) resolves components without touching the filesystem:

- drops `.`;
- resolves `..` by popping a preceding normal component, never above the root;
- preserves the prefix and root (`C:\`, UNC, verbatim);
- on Windows, and only for non-verbatim paths, trims trailing spaces and dots from each normal component, because Win32 does. Verbatim (`\\?\`, `\\?\UNC\`, `\\?\C:`, `\\.\`) paths are exempt and stay literal. `is_verbatim_path` (`src/lib.rs:266`) detects them.

`path_identity` (new, `src/lib.rs:319`) produces the comparison key:

1. make the path absolute against the process working directory;
2. apply `lexical_normalize`;
3. `std::fs::canonicalize` the result when it exists (resolves symlinks, 8.3 short names and real on-disk casing);
4. otherwise canonicalize its parent and append the file name (handles a destination that does not exist yet but whose directory does);
5. otherwise keep the lexical form;
6. on Windows, lowercase the result (Unicode `to_lowercase`, replacing the previous ASCII-only fold) so comparison is case-insensitive.

`same_path` is now `path_identity(a) == path_identity(b)`. This strengthens every existing guard that uses it (prepare, mask, overlay, classify) without changing any other behavior: it only makes two paths that the OS treats as one compare equal. No dependency was added.

### 3.2 Batch preflight (`src/lib.rs:352–405`)

`validate_batch_destinations(reference, operations)` receives every `(input, destination)` pair and rejects the request before the first write.

Called from:

- `prepare_rasters`, after all operations are parsed and immediately before the results loop (`src/lib.rs:85–90`);
- `mask_rasters`, after all inputs are parsed and immediately before the results loop (`src/lib.rs:825`).

No filesystem writes occur earlier in either command: the reference raster and AOI are opened read-only, and the per-operation checks only stat paths. When preflight fails, the function returns `Err` and no destination has been created, truncated or modified.

---

## 4. Exact preflight rules

Checked in this order; first failure wins.

| # | Rule | Error code |
|---|---|---|
| 1 | Two operations name the same destination (by `path_identity`) | `duplicate_destination` |
| 2 | A destination is the reference raster | `destination_is_reference` |
| 3 | A destination is an existing directory | `destination_is_directory` |
| 4 | A destination is any operation's input, including a later operation's | `destination_is_batch_input` |

Rules that already existed and still run earlier, per operation, during parsing:

| Rule | Error code |
|---|---|
| Destination equals the operation's own input | `destination_is_source` (prepare) / `destination_is_source_or_reference` (mask) |
| Destination equals the reference | `destination_is_reference` (prepare) / `destination_is_source_or_reference` (mask) |
| Destination exists and `overwrite=false` | `destination_exists` |

Messages name both operation numbers and the path, for example:

```text
Operation 1 destination C:\data\second.tif is the input of operation 2;
batch outputs are checked before any write.
```

Redundant checks are intentional: the helper validates rule 2 even though the per-operation loop already does, so the preflight is complete if that loop is ever reordered.

`destination_is_directory` is the only new policy beyond collisions. It implements rule 5 ("otherwise unsafe"): writing a raster over an existing directory can only fail at the writer, and rejecting it up front keeps the preflight's all-or-nothing property. With `overwrite=false` the earlier `destination_exists` code still wins, preserving prior behavior.

**Reference and input inventory:** the reference is the request's `reference_path`; inputs are every `params.inputs[].path`; destinations are every `params.inputs[].destination`. Mask and prepare share the helper; each supplies its own pair list.

---

## 5. Regression tests

**New file:** `tests/phase8b_f3_batch_collision.rs` — 17 tests, all using unique `%TEMP%` directories with `Drop` cleanup and real Float32 GeoTIFF fixtures.

| Test | Purpose |
|---|---|
| `prepare_rejects_destination_equal_to_another_operations_input` | `first→second, second→third`: `destination_is_batch_input`; `second` byte-identical; `third` absent |
| `prepare_rejects_duplicate_destinations` | Two operations, one destination: `duplicate_destination`; no output |
| `prepare_rejects_destination_equal_to_reference` | `destination_is_reference`; reference unchanged |
| `prepare_rejects_existing_destination_without_overwrite` | `destination_exists`; input preserved |
| `prepare_rejects_destination_directory_with_overwrite` | `overwrite=true` + existing directory: `destination_is_directory` |
| `prepare_accepts_valid_batch_with_distinct_destinations` | Two inputs, two destinations: both `prepared`, values 1…16 and 101…116 |
| `prepare_failed_preflight_leaves_every_file_byte_identical` | Snapshots every file and directory entry before the request; compares after |
| `prepare_relative_and_absolute_paths_are_compared_by_identity` | Child process with `cwd` = fixture dir; relative destination vs absolute later input → rejected |
| `prepare_case_only_destination_collision_is_rejected` (Windows) | `SECOND.TIF` vs `second.tif` → rejected; input unchanged |
| `prepare_rejects_destination_with_a_trailing_space_alias` (Windows) | `second.tif ` aliases the later input → rejected; input unchanged |
| `prepare_rejects_duplicate_destinations_differing_by_a_trailing_dot` (Windows) | `shared.tif` vs `shared.tif.` → `duplicate_destination`; no output |
| `prepare_rejects_destination_escaping_through_a_missing_directory` (Windows) | `missing\..\second.tif` → rejected; input unchanged |
| `mask_rejects_destination_equal_to_another_operations_input` | Same collision through `mask_rasters` → rejected; input unchanged |
| `mask_rejects_duplicate_destinations` | `duplicate_destination`; no output |
| `mask_rejects_destination_equal_to_reference` | `destination_is_source_or_reference`; reference unchanged |
| `mask_accepts_valid_batch_with_distinct_destinations` | Two sources, two destinations: both `masked`, left half selected, right half NoData |
| `mask_failed_preflight_leaves_every_file_byte_identical` | Snapshot comparison for the mask path |

All four Windows-only tests are `#[cfg(windows)]`; the rest run on any platform.

### Phase 8A tests updated

The three F3 tests in `tests/phase8a_adversarial.rs` asserted the defect (successful batches and destroyed inputs). After the fix they asserted behavior that can no longer occur, so they were **strengthened, not weakened, deleted or ignored**: each now asserts the rejection, the preserved input and the absence of partial outputs.

| Phase 8A name | Phase 8B name |
|---|---|
| `finding3_first_operation_can_destroy_the_second_operations_source` | `finding3_first_operation_can_no_longer_destroy_the_second_operations_source` |
| `finding3_batch_guard_only_protects_the_current_operations_input` | `finding3_batch_guard_rejects_existing_destination_without_overwrite` |
| `finding3_duplicate_destinations_silently_discard_the_first_result` | `finding3_duplicate_destinations_are_rejected` |

Counts are unchanged (23 active, 1 ignored in that file). The Phase 8A report itself was not modified; its evidence remains the historical record.

---

## 6. Reproduction evidence (before the fix)

The new suite was written first and run against unmodified production code.

**Prepare** (matches the Phase 8A audit):

```text
collision:            status "success"; both operations "prepared"
                      second[0]=1, third[0]=1; original 101…116 destroyed
duplicate:            status "success"; both "prepared"; shared[0]=101
case-only alias:      batch accepted (test expecting rejection failed)
missing\..\ alias:    batch accepted (test expecting rejection failed)
directory destination: partial failure at write, after the batch had started
```

**Mask** (independently reproduced in this phase; the audit had not executed it):

```text
cross-input collision: status "success"; both operations "masked";
                       second and third both written
duplicate destination: status "success"; both operations "masked";
                       both wrote shared.tif
```

**Red run result:** 15 tests, 5 passed, 10 failed — exactly the collision, duplicate, directory, case, alias and snapshot tests. The five passing tests were the reference rejection, the existing-destination rejection and the two valid-batch controls.

**Second red run (after adding the trailing-dot test):** 16 passed, 1 failed — `prepare_rejects_duplicate_destinations_differing_by_a_trailing_dot` was accepted because both destinations were non-existent and the fallback kept the dot. This drove the Windows trailing-character normalization.

**Green run:** 17/17 pass.

---

## 7. Validation

All commands run from the repository root with the existing toolchain (rustc/cargo 1.99.1, Windows 11 10.0.26300).

```text
$ cargo fmt -- --check
exit 0

$ cargo check --offline
Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.78s
exit 0

$ cargo test --offline
  unittests src/lib.rs                 27 passed; 0 failed; 0 ignored
  tests/phase6c_e2e.rs                  5 passed; 0 failed; 1 ignored
  tests/phase6e_scaling.rs              0 passed; 0 failed; 1 ignored
  tests/phase8a_adversarial.rs         23 passed; 0 failed; 1 ignored
  tests/phase8b_f3_batch_collision.rs  17 passed; 0 failed; 0 ignored
  Doc-tests                             0 passed; 0 failed; 0 ignored
exit 0

$ cargo test --offline --test phase8a_adversarial -- --nocapture --test-threads=1
test result: ok. 23 passed; 0 failed; 1 ignored

$ cargo test --offline --test phase8b_f3_batch_collision
test result: ok. 17 passed; 0 failed; 0 ignored

$ git diff --check
exit 0
```

**Totals:** 72 tests passed, 2 ignored (both pre-existing/resource tests), 0 failed. No test was skipped, ignored, or weakened to obtain this result.

---

## 8. Path aliasing limitations

Handled by `path_identity`:

- Relative vs absolute paths (against the process working directory).
- `.` and `..`, including through directories that do not exist (Windows resolves these lexically; now matched).
- Case-only differences on Windows, via Unicode lowercase. NTFS uses its own upcase table, so a locale-specific fold could theoretically differ; the comparison is deliberately conservative (false equality rejects a batch, false inequality is the risk, documented below).
- Trailing spaces and dots per component on Windows, for non-verbatim paths.
- Symlinks and junctions, for existing files and existing parent directories, via `canonicalize`.
- 8.3 short names of existing files and directories, via `canonicalize`.
- Mixed separators and repeated separators, via `Path::components`.
- UNC and verbatim prefixes, preserved through normalization.

**Not handled (documented, not silently assumed):**

1. **Hard links.** Two names for one file have different canonical paths; `canonicalize` does not unify them. Stable `std` exposes no portable file-index/volume API, and adding a crate for this was out of scope. A batch whose destination is a hard link to another operation's input is not detected. A conservative rejection is impossible without file identity, so this remains a known gap.
2. **Drive-relative paths** (`C:foo`). These are resolved by Windows against the current directory *on that drive*, not the process working directory. The helper treats them as relative to the process cwd. Rare in plugin requests; documented.
3. **Reserved device names** (`NUL`, `CON`, `COM1`…). A destination such as `NUL` is not a collision with any raster, but it also is not a normal file; the preflight does not special-case device names.
4. **Alternate data streams** (`file.tif:stream`) are distinct files, not aliases, and are treated as such.
5. **TOCTOU.** Validation and writing are separate steps. Another process could replace a path between them (for example, swap a destination for a symlink to an input). Closing that would require opening handles once and writing through them; out of scope for this repair.

---

## 9. Remaining risks

- **Non-collision partial writes remain possible.** A destination whose parent directory does not exist, or a writer-level failure (see F6), can still fail after earlier operations have written their outputs. Preflight guarantees no write *because of a collision*; it does not make the batch transactional for unrelated failures.
- **`same_path` is shared.** Strengthening it also affects overlay/classify guards, but only in the direction of treating aliases as equal. No behavior was relaxed.
- **Windows-only coverage for the OS-specific aliases.** The case, trailing-character, verbatim and `..`-through-missing-directory semantics are tested on Windows only; the generic relative/absolute identity test runs everywhere. This matches the shipped platform (the package contains a Windows executable only; see F10).
- **F1, F2, F4, F5, F6, F7, F8, F9/N1 and F10 remain open** by instruction. In particular the error envelope (N1) is unchanged, so new preflight failures are returned as `{"error": {"code": …}}` like the other command errors.

---

## 10. Files changed

**Production (1 file):**

- `src/lib.rs`
  - import `Component`;
  - new `is_verbatim_path` (Windows), `lexical_normalize`, `path_identity`;
  - `same_path` now delegates to `path_identity`;
  - new `validate_batch_destinations`;
  - calls in `prepare_rasters` and `mask_rasters`.

**Tests (2 files):**

- `tests/phase8b_f3_batch_collision.rs` — new, 17 tests.
- `tests/phase8a_adversarial.rs` — the three F3 tests updated and renamed; no coverage removed.

**Reports (1 file):**

- `PHASE8B_F3_BATCH_COLLISION_REPORT.md` — this report.

No manifest, binary, dependency, packaging, protocol or unrelated production code was changed. Nothing was staged, committed or pushed.

---

## 11. Final Git state

```text
$ git status --short --branch
## master
 M src/lib.rs
?? PHASE8A_ADVERSARIAL_AUDIT_REPORT.md
?? tests/phase8a_adversarial.rs
?? tests/phase8b_f3_batch_collision.rs
?? PHASE8B_F3_BATCH_COLLISION_REPORT.md

$ git diff --stat
 src/lib.rs | 168 ++++++++++++++++++++++++++++++++++++++++++++++++++++---------
 1 file changed, 143 insertions(+), 25 deletions(-)

$ git diff --check
(no output, exit 0)
```

`PHASE8A_ADVERSARIAL_AUDIT_REPORT.md` and `tests/phase8a_adversarial.rs` were already untracked from Phase 8A; the latter carries this phase's three test updates. `src/lib.rs` is the only tracked file modified. The two new Phase 8B files are untracked.
