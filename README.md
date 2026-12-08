# DuckDB - Encodings

This extension allows you to register all encodings available in the [ICU data repository](https://github.com/unicode-org/icu-data/tree/main/charset/data/ucm). It supports a total of 990 different encodings. The names of the encodings match the `<code_set_name>` option in each file.
Stateful encodings (the SO/SI-switched EBCDIC tables such as `ibm-930`/`ibm-939`, and ISO-2022 variants) cannot be decoded with a stateless table lookup and are therefore not registered.
It currently only performs encoding when reading data, converting from `<code_set_name>` to `UTF-8`.

## Usage
To use this extension, you must first install and load it in DuckDB.

```sql
INSTALL encodings;
LOAD encodings;
```

After that, all encodings are initialized in your database instance. To use them, simply refer to the correct encoding.

```sql
FROM read_csv('my_shift_jis.csv', encoding = 'shift_jis')
```

Besides the ICU `<code_set_name>`, every encoding that has a Python codec also accepts the names Python (and therefore tools such as `chardet`) use for it, e.g. `windows-1252`, `ISO-8859-4`, `iso8859-4`, `latin1`, `KOI8-R`, `EUC-KR` or `cp932`. Names are matched case-insensitively. Note that `latin1`/`iso-8859-1` map to the full ISO 8859-1 table (bytes `0x80`-`0x9F` decode to C1 control characters, as in Python), while DuckDB's built-in `latin-1` rejects those bytes.

The full list of accepted names can be queried with `duckdb_encodings()`:

```sql
SELECT name FROM duckdb_encodings() WHERE name LIKE '%1252%';
```

## Building
The extension is written in Rust on top of [duckdb-neo](https://github.com/okruitho/duckdb-rs/tree/neo-to-2.1/crates/duckdb-neo), the Rust wrapper of DuckDB's C API v2, and follows the layout of the [Rust extension template](https://github.com/duckdb/extension-template-rs):

- `crates/core` (`encodings_core`): the conversion tables, decoding and encoding, and the registration of the functions.
- `crates/native` (`encodings`): the loadable extension, a `cdylib` with the DuckDB entrypoint.
- `crates/wasm` (`encodings_wasm`): the same entrypoint as a Wasm `staticlib`.

### Generating Encoding Maps
The conversion tables of all encodings are generated from the Unicode data, which is inlined in the `third_party` folder. They are stored in a single dataset, `crates/core/data/encodings_dataset.bin`, which holds all tables (similar tables are stored once, and all of them are compressed together with ZSTD) and the names they are registered under; `crates/core/data/encodings_dataset.manifest` lists its contents in a readable form. The extension unpacks a table the first time one of its encodings is used. Any changes to these files should be made by modifying the `scripts/converter.py` script, rather than editing the files manually.
If it's necessary to regenerate the dataset (e.g., due to a bug fix in the replacement maps), simply run the following, which needs the `zstandard` Python package or the `zstd` command line tool:
```bash
python scripts/converter.py
```

It is also important to notice that the `scripts/converter.py` script also generates the `test/sql/encodings.test` test file and the CSV files it reads in `data`.

### DuckDB version
The extension needs DuckDB main: `read_csv`, `encode` and `decode` find encodings as scalar functions in the `system.encodings` schema, which is not in a DuckDB release yet. It uses DuckDB's unstable C API, so a build only loads into the DuckDB it was built for, `TARGET_DUCKDB_VERSION` in the `Makefile` (a development build of DuckDB identifies itself by its source id).

The Rust bindings are generated with bindgen (which needs libclang) from the headers of a DuckDB checkout at that commit. `make` uses a `duckdb` checkout inside this repository (where the CI tools put it) if there is one, and `../duckdb` next to it otherwise; set `DUCKDB_SOURCE_DIR` to use another one. Plain `cargo` commands use `../duckdb` (see `.cargo/config.toml`), unless `DUCKDB_INCLUDE_DIR` and `DUCKDB_LIB_DIR` are set. The SQL tests run against its build, in `$(DUCKDB_SOURCE_DIR)/build/reldebug` by default (`DUCKDB_BUILD_DIR`), which needs the `duckdb` shell and the test extension (`make reldebug` in DuckDB builds both).

### Build steps
First set up the Python environment the build scripts use:
```sh
make configure
```
Then build the extension:
```sh
make debug
```
This builds the crates with cargo and appends the extension metadata. The loadable extension is written to `build/debug/encodings.duckdb_extension`; `make release` builds an optimized one in `build/release`. To load it:
```sh
duckdb -unsigned -cmd "LOAD '$PWD/build/debug/encodings.duckdb_extension';"
```

To build for Wasm, run `make wasm_eh`, which needs Emscripten.

## Running the tests
The primary tests of the extension are the SQL tests in `./test/sql`, written as [SQLLogicTests](https://duckdb.org/dev/sqllogictest/intro.html), and there are Rust unit tests for the tables and the codec. To run all of them against the debug or the release build:
```sh
make test_debug
make test_release
```
No Python wheel of DuckDB has the encodings schema yet, so the SQL tests run with DuckDB's own test runner (`scripts/run_sql_tests.py`) instead of the template's Python runner. Arguments to select tests can be passed to it directly, e.g.:
```sh
python3 scripts/run_sql_tests.py --extension build/debug/encodings.duckdb_extension --duckdb-source ../duckdb --duckdb-build ../duckdb/build/reldebug test/sql/shift_jis.test
```

### Installing the deployed binaries
To install your extension binaries from S3, you will need to do two things. Firstly, DuckDB should be launched with the
`allow_unsigned_extensions` option set to true. How to set this will depend on the client you're using. Some examples:

CLI:
```shell
duckdb -unsigned
```

Python:
```python
con = duckdb.connect(':memory:', config={'allow_unsigned_extensions' : 'true'})
```

NodeJS:
```js
db = new duckdb.Database(':memory:', {"allow_unsigned_extensions": "true"});
```

Secondly, you will need to set the repository endpoint in DuckDB to the HTTP url of your bucket + version of the extension
you want to install. To do this run the following SQL query in DuckDB:
```sql
SET custom_extension_repository='bucket.s3.eu-west-1.amazonaws.com/<your_extension_name>/latest';
```
Note that the `/latest` path will allow you to install the latest extension version available for your current version of
DuckDB. To specify a specific version, you can pass the version instead.

After running these steps, you can install and load your extension using the regular INSTALL/LOAD commands in DuckDB:
```sql
INSTALL encodings
LOAD encodings
```
