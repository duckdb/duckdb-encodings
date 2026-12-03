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
};

use crate::dataset::Dataset;
use crate::functions::function_name;

/// A row of `duckdb_encodings()`.
#[derive(Clone, Debug)]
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

struct DuckDBEncodings {
    rows: Vec<EncodingRow>,
}

impl DuckDBEncodings {
    fn new(dataset: &Dataset) -> Self {
        let mut rows: Vec<EncodingRow> = dataset
            .names
            .iter()
            .map(|name| {
                let table = &dataset.tables[name.table];
                EncodingRow {
                    name: function_name(&name.name),
                    max_input_bytes: table.lookup_bytes() as i64,
                    max_output_bytes: table.max_output_bytes() as i64,
                    map_size: table.map_size() as i64,
                }
            })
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
        DuckDBEncodings { rows }
    }
}

impl TableFunctionCallbacks for DuckDBEncodings {
    type BindData = Vec<EncodingRow>;

    fn bind(
        &self,
        context: &Context,
        _arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        bind_handle.add_result_column("name", &String::logical_type(context)?)?;
        for column in ["max_input_bytes", "max_output_bytes", "map_size"] {
            bind_handle.add_result_column(column, &i64::logical_type(context)?)?;
        }
        Ok(self.rows.clone())
    }
}

/// Emits the rows of the bind data, a chunk at a time.
struct EncodingsScan;

impl DataSourceCallbacks for EncodingsScan {
    type BindData = Vec<EncodingRow>;
    /// The number of rows emitted so far
    type GlobalState = Mutex<usize>;
    type LocalState = ();

    fn exec(
        &self,
        _context: &Context,
        rows: &Self::BindData,
        _local_state: Option<&mut ()>,
        offset: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        _exec_info: ExecInfo<'_>,
    ) -> Result<()> {
        let mut offset = offset
            .ok_or_else(|| Error::invalid_input("the scan state is missing"))?
            .lock()
            .map_err(|_| Error::invalid_input("the scan state is poisoned"))?;
        let count = (rows.len() - *offset).min(output.capacity()?);
        let rows = &rows[*offset..*offset + count];
        *offset += count;

        let [name, max_input_bytes, max_output_bytes, map_size] =
            output.get_vector_array_mut([0, 1, 2, 3])?;
        let mut name = name.cast::<String>()?;
        name.set_size(count)?;
        let mut writer = name.writer()?;
        for (index, row) in rows.iter().enumerate() {
            writer.set(index, &row.name)?;
        }
        for (vector, value) in [
            (
                max_input_bytes,
                (|row: &EncodingRow| row.max_input_bytes) as fn(&EncodingRow) -> i64,
            ),
            (max_output_bytes, |row| row.max_output_bytes),
            (map_size, |row| row.map_size),
        ] {
            let mut vector = vector.cast::<i64>()?;
            vector.set_size(count)?;
            let mut writer = vector.writer()?;
            for (index, row) in rows.iter().enumerate() {
                writer.set(index, &value(row))?;
            }
        }
        Ok(())
    }
}

impl DataSourceInitGlobalCallbacks for EncodingsScan {
    fn init_global(
        &self,
        _context: &Context,
        _rows: &Self::BindData,
        _info: InitGlobalInfo<'_>,
    ) -> Result<Mutex<usize>> {
        Ok(Mutex::new(0))
    }
}

pub fn register(extension: &Extension, dataset: &Dataset) -> Result<()> {
    TableFunctionBuilder::new(
        "duckdb_encodings",
        SignatureBuilder::new(),
        DuckDBEncodings::new(dataset),
        DataSourceBuilder::new(EncodingsScan).with_init_global(),
    )
    .register(extension)
}
