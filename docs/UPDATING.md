# Extension updating
The extension is pinned to one DuckDB build, since it uses DuckDB's unstable C API, and to one revision of duckdb-neo.
To move to a newer DuckDB:

- Pick the DuckDB commit, and check out DuckDB at that commit where the build finds it (see the README).
- Set `TARGET_DUCKDB_VERSION` in the `Makefile` to its short source id (what `SELECT source_id FROM pragma_version()`
  reports), or to the release tag once the extension targets a DuckDB release.
- Set the same commit in `duckdb_version` in `.github/workflows/MainDistributionPipeline.yml` and in the DuckDB
  checkout of `.github/workflows/CI.yml`.
- Update the `duckdb-neo` revision in `Cargo.toml` to one that supports that DuckDB, and run `cargo update -p duckdb-neo`.
- `extension-ci-tools` should be set to the branch corresponding to the DuckDB release line, and `ci_tools_version` and
  the workflow ref in `MainDistributionPipeline.yml` to the same branch.

# API changes
The extension only uses DuckDB's C API v2, through duckdb-neo. That API is not stable yet: when DuckDB changes it,
duckdb-neo follows, and the extension may need changes to build against the new duckdb-neo.
