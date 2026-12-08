//! `duckdb_encodings()`: lists every encoding name `read_csv`, `encode` and `decode` accept.

use std::sync::Mutex;

use duckdb_neo::{
    DuckDBType, Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    data_source::{
        DataSourceBuilder, DataSourceCallbacks, DataSourceInitGlobalCallbacks, ExecInfo,
        InitGlobalInfo,
    },
    error::Error,
    extension::Extension,
    signature::SignatureBuilder,
    table_function::{BindFunctionHandle, TableFunctionBuilder, TableFunctionCallbacks},
    vector::{Unknown, Vector, WritableNativeElement},
};

use crate::dataset::{Dataset, EncodingName, EncodingTable};

/// A row of `duckdb_encodings()`.
#[derive(Debug)]
struct EncodingRow {
    /// The encoding name, as accepted by `read_csv(encoding := ...)`
    name: String,
    /// The longest byte sequence that encodes a single character
    max_input_bytes: i64,
    /// The longest UTF-8 output produced for one byte sequence of the encoding
    max_output_bytes: i64,
    /// The number of byte sequences in the conversion table (0 for DuckDB's built-in decoders)
    map_size: i64,
}

impl From<(&EncodingName, &EncodingTable)> for EncodingRow {
    fn from((name, table): (&EncodingName, &EncodingTable)) -> Self {
        EncodingRow {
            name: name.name.to_lowercase(),
            max_input_bytes: table.lookup_bytes as i64,
            max_output_bytes: table.max_output_bytes as i64,
            map_size: table.map_size as i64,
        }
    }
}

/// Declares the columns; the rows come from [`EncodingsScan`].
struct DuckDBEncodings;

/// Emits the rows, a chunk at a time.
struct EncodingsScan {
    rows: Vec<EncodingRow>,
}

impl EncodingsScan {
    fn new(dataset: &Dataset) -> Self {
        let mut rows: Vec<EncodingRow> = dataset
            .names
            .iter()
            .map(|name| EncodingRow::from((name, &dataset.tables[name.table])))
            .collect();
        // The encodings DuckDB provides itself, which have no conversion table
        for (name, max_input_bytes, max_output_bytes) in
            [("utf-8", 1, 1), ("latin-1", 1, 2), ("utf-16", 4, 2)]
        {
            rows.push(EncodingRow {
                name: name.to_owned(),
                max_input_bytes,
                max_output_bytes,
                map_size: 0,
            });
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        EncodingsScan { rows }
    }
}

impl TableFunctionCallbacks for DuckDBEncodings {
    type BindData = ();

    fn bind(
        &self,
        context: &Context,
        _arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<()> {
        bind_handle.add_result_column("name", &String::logical_type(context)?)?;
        for column in ["max_input_bytes", "max_output_bytes", "map_size"] {
            bind_handle.add_result_column(column, &i64::logical_type(context)?)?;
        }
        Ok(())
    }
}

impl DataSourceCallbacks for EncodingsScan {
    type BindData = ();
    /// The number of rows emitted so far
    type GlobalState = Mutex<usize>;
    type LocalState = ();

    fn exec(
        &self,
        _context: &Context,
        _bind_data: &(),
        _local_state: Option<&mut ()>,
        offset: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        _exec_info: ExecInfo<'_>,
    ) -> Result<()> {
        let mut offset = offset
            .ok_or_else(missing_state)?
            .lock()
            .map_err(|_| poisoned_state())?;

        let count = (self.rows.len() - *offset).min(output.capacity()?);
        let rows = &self.rows[*offset..*offset + count];
        *offset += count;

        let [name, max_input_bytes, max_output_bytes, map_size] =
            output.get_vector_array_mut([0, 1, 2, 3])?;

        write_column::<String>(name, rows, |row| &row.name)?;
        write_column::<i64>(max_input_bytes, rows, |row| &row.max_input_bytes)?;
        write_column::<i64>(max_output_bytes, rows, |row| &row.max_output_bytes)?;
        write_column::<i64>(map_size, rows, |row| &row.map_size)
    }
}

#[cold]
fn missing_state() -> Error {
    Error::invalid_input("the scan state is missing")
}

#[cold]
fn poisoned_state() -> Error {
    Error::invalid_input("the scan state is poisoned")
}

fn write_column<T: WritableNativeElement>(
    vector: Vector<'_, Unknown>,
    rows: &[EncodingRow],
    value: impl Fn(&EncodingRow) -> &T::Write,
) -> Result<()> {
    let mut vector = vector.cast::<T>()?;
    vector.set_size(rows.len())?;
    let mut writer = vector.writer()?;
    for (index, row) in rows.iter().enumerate() {
        writer.set(index, value(row))?;
    }
    Ok(())
}

impl DataSourceInitGlobalCallbacks for EncodingsScan {
    fn init_global(
        &self,
        _context: &Context,
        _bind_data: &(),
        _info: InitGlobalInfo<'_>,
    ) -> Result<Mutex<usize>> {
        Ok(Mutex::new(0))
    }
}

pub fn register(extension: &Extension, dataset: &Dataset) -> Result<()> {
    TableFunctionBuilder::new(
        "duckdb_encodings",
        SignatureBuilder::new(),
        DuckDBEncodings,
        DataSourceBuilder::new(EncodingsScan::new(dataset)).with_init_global(),
    )
    .register(extension)
}
